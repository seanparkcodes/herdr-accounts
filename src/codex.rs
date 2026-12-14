//! Codex accounts.
//!
//! Codex keeps its login in `$CODEX_HOME/auth.json`, so each account gets a CODEX_HOME of its own
//! and is logged in there once (a fresh home: `codex login` revokes whatever login its home held).
//! Conversations stay in one place: the account's home links `sessions`, `history.jsonl` and the
//! instruction files to the main Codex home, and `hacc resume codex` resumes by session id,
//! since `codex resume --last` only lists sessions of the current account.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use crate::store::{self, Account, Kind};
use crate::util::{b64url_decode, die, home, private_dir, read_json, var, which};

/// Shared with every account's home, so they see the same conversations and instructions.
const SHARED: [&str; 6] = [
    "sessions",
    "archived_sessions",
    "history.jsonl",
    "AGENTS.md",
    "prompts",
    "rules",
];

pub fn bin() -> PathBuf {
    var("HACC_CODEX_BIN")
        .map(PathBuf::from)
        .or_else(|| which("codex"))
        .unwrap_or_else(|| die("codex is not on PATH"))
}

/// The main Codex home: CODEX_HOME unless it is one of ours, else ~/.codex.
pub fn main_home() -> PathBuf {
    match var("CODEX_HOME") {
        Some(h) if store::by_store_dir(&h).is_none() => PathBuf::from(h),
        _ => home().join(".codex"),
    }
}

fn home_of(account: Option<&Account>) -> PathBuf {
    account.and_then(Account::own_store).unwrap_or_else(main_home)
}

pub struct Ident {
    pub email: Option<String>,
    pub plan: Option<String>,
    pub account_id: Option<String>,
    pub access_token: Option<String>,
}

/// Identity and access token from an auth.json (the id_token claims are not secret; the token is).
pub fn read_auth(account: Option<&Account>) -> Option<Ident> {
    read_auth_at(&home_of(account))
}

fn read_auth_at(home: &Path) -> Option<Ident> {
    let j = read_json(&home.join("auth.json"))?;
    let t = &j["tokens"];
    let claims = t["id_token"]
        .as_str()
        .and_then(|s| s.split('.').nth(1))
        .and_then(b64url_decode)
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .unwrap_or_default();
    let auth = &claims["https://api.openai.com/auth"];
    Some(Ident {
        email: claims["email"].as_str().map(String::from),
        plan: auth["chatgpt_plan_type"].as_str().map(String::from),
        account_id: t["account_id"]
            .as_str()
            .or(auth["chatgpt_account_id"].as_str())
            .map(String::from),
        access_token: t["access_token"].as_str().map(String::from),
    })
}

fn link_shared(dir: &Path) {
    let main = main_home();
    let _ = fs::create_dir_all(main.join("sessions"));
    for name in SHARED {
        let target = main.join(name);
        let link = dir.join(name);
        if target.exists() && fs::symlink_metadata(&link).is_err() {
            let _ = symlink(&target, &link);
        }
    }
}

/// Runs `codex login` with `home` as CODEX_HOME (None: the main home) and returns the login.
fn login_into(home: Option<&Path>) -> Option<Ident> {
    let _one_at_a_time = store::login_lock();
    let work = store::root().join("tmp");
    private_dir(&work);
    // In a pseudo-terminal like Claude's, so the URL Codex prints is caught and handed over.
    // The browser login ends on this machine's localhost, which a browser elsewhere cannot reach:
    // for a person on another machine Codex shows a code to enter instead.
    let away = crate::pty::person_is_away();
    let mut args = vec!["login".to_string()];
    if away {
        args.push("--device-auth".into());
    }
    let ok = crate::pty::run_login(crate::pty::Login {
        program: bin(),
        args,
        set_env: vec![(
            "CODEX_HOME".into(),
            home.map(PathBuf::from).unwrap_or_else(main_home).into_os_string(),
        )],
        unset_env: &[],
        work,
        away,
        own_steps: away,
    });
    let ident = match home {
        Some(h) => read_auth_at(h),
        None => read_auth(None),
    };
    let ident = ident?;
    (ok && ident.access_token.is_some()).then_some(ident)
}

pub fn add(name: Option<String>) {
    if let Some(n) = &name {
        store::check_new_name(Kind::Codex, n);
    }
    let (id, dir) = store::new_account_dir();
    // Keep the login in auth.json in this home (not the OS keyring, which is shared).
    fs::write(dir.join("config.toml"), "cli_auth_credentials_store = \"file\"\n")
        .unwrap_or_else(|e| die(e.to_string()));
    println!("Logging in a new Codex account. Sign in to the account you want to add.");
    let Some(ident) = login_into(Some(&dir)) else {
        let _ = fs::remove_dir_all(&dir);
        die("login did not finish; nothing was added");
    };
    let cli_login = read_auth(None).and_then(|i| i.email);
    // One email can hold a personal plan and a seat in a team.
    let same_plan = |a: &Account| a.plan.is_none() || ident.plan.is_none() || a.plan == ident.plan;
    if let Some(twin) = store::duplicate_of(Kind::Codex, ident.email.as_deref(), cli_login.as_deref(), same_plan) {
        let _ = fs::remove_dir_all(&dir);
        die(store::duplicate_message(&twin));
    }
    link_shared(&dir);
    let name = name.unwrap_or_else(|| store::default_name(Kind::Codex, ident.email.as_deref(), &id));
    let acct = Account {
        id,
        kind: Kind::Codex,
        name,
        email: ident.email,
        org: None,
        plan: ident.plan,
        login: false,
        added_at: None,
    };
    acct.save();
    println!("added codex account '{}' ({})", acct.name, acct.label());
}

/// `hacc login NAME`: signs an account in again, in place.
pub fn relogin(a: &mut Account) {
    println!("Signing in codex account '{}' again. Sign in as {}.", a.name, a.label());
    let Some(ident) = login_into(a.own_store().as_deref()) else {
        die("login did not finish; nothing changed")
    };
    if ident.email.is_some() && ident.email != a.email {
        eprintln!(
            "hacc: note: '{}' is now {} (was {})",
            a.name,
            ident.email.as_deref().unwrap_or("?"),
            a.label()
        );
    }
    a.email = ident.email.or(a.email.take());
    a.plan = ident.plan.or(a.plan.take());
    a.save();
    println!("codex account '{}' is signed in", a.name);
}

pub fn remove(a: &Account) {
    let _ = fs::remove_dir_all(a.dir());
}

/// The latest interactive session started in `cwd`, from any account.
pub fn latest_session(cwd: &Path) -> Option<String> {
    let cwd = fs::canonicalize(cwd).ok()?;
    let mut best: Option<(std::time::SystemTime, String)> = None;
    let mut stack = vec![main_home().join("sessions")];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            let Ok(f) = fs::File::open(&p) else { continue };
            let mut first = String::new();
            if std::io::BufRead::read_line(&mut std::io::BufReader::new(f), &mut first).is_err() {
                continue;
            }
            let Ok(j) = serde_json::from_str::<serde_json::Value>(&first) else {
                continue;
            };
            let m = &j["payload"];
            let same = m["cwd"]
                .as_str()
                .and_then(|c| fs::canonicalize(c).ok())
                .is_some_and(|c| c == cwd);
            let interactive = matches!(m["source"].as_str(), None | Some("cli") | Some("vscode"));
            // The id goes into a shell command: hex and dashes only.
            let id = m["id"]
                .as_str()
                .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
            let (Some(id), true, true) = (id, same, interactive) else {
                continue;
            };
            let t = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
                best = Some((t, id.to_string()));
            }
        }
    }
    best.map(|(_, id)| id)
}
