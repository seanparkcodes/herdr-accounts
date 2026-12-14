//! Claude Code accounts.
//!
//! A Claude process started with CLAUDE_SECURESTORAGE_CONFIG_DIR=<dir> keeps its login in a
//! store of its own (macOS: Keychain item `Claude Code-credentials-<sha256(dir)[:8]>`; elsewhere,
//! or when the Keychain is locked: `<dir>/.credentials.json`), renews it there under locks in
//! <dir>, and shares config and conversations with every other session. So each account gets a
//! directory for good and is logged in there once. Switching is choosing the directory a new
//! process gets; no login is ever copied, so refresh-token rotation cannot log anyone out.
//!
//! One wrinkle: `claude auth login` also writes the new account into the shared config's
//! `oauthAccount`, which names the main login. `add` puts the previous value back.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::pty;
use crate::store::{self, Account, Kind};
use crate::util::{DirLock, die, home, private_dir, read_json, run, sha256_hex, var, which};

pub fn bin() -> PathBuf {
    var("HACC_CLAUDE_BIN")
        .map(PathBuf::from)
        .or_else(|| which("claude"))
        .unwrap_or_else(|| die("claude is not on PATH"))
}

/// Claude's config dir (CLAUDE_CONFIG_DIR or ~/.claude).
fn config_dir() -> PathBuf {
    var("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".claude"))
}

/// The shared config file that holds `oauthAccount`, as Claude Code picks it.
fn identity_file() -> PathBuf {
    let legacy = config_dir().join(".config.json");
    if fs::metadata(&legacy).is_ok_and(|m| m.len() > 0) {
        return legacy;
    }
    match var("CLAUDE_CONFIG_DIR") {
        Some(c) => PathBuf::from(c).join(".claude.json"),
        None => home().join(".claude.json"),
    }
}

fn keychain_account() -> String {
    match var("USER") {
        Some(u) if u.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) => u,
        _ => "claude-code-user".into(),
    }
}

fn service_for(dir: &Path) -> String {
    // Claude hashes the NFC-normalized path. Plain ASCII paths are already NFC.
    let s = dir.to_string_lossy();
    if !s.is_ascii() {
        die(format!("account directories need an ASCII path (set HACC_HOME): {s}"));
    }
    format!("Claude Code-credentials-{}", &sha256_hex(s.as_bytes())[..8])
}

/// Where an account's login lives: (Keychain service, credentials file).
fn stores(account: Option<&Account>) -> (String, PathBuf) {
    match account.and_then(Account::own_store) {
        Some(dir) => (service_for(&dir), dir.join(".credentials.json")),
        None => {
            let service = match var("CLAUDE_CONFIG_DIR") {
                Some(c) => service_for(Path::new(&c)),
                None => "Claude Code-credentials".into(),
            };
            (service, config_dir().join(".credentials.json"))
        }
    }
}

pub struct OAuth {
    pub access_token: String,
    pub expires_at: Option<f64>,
    pub plan: Option<String>,
}

/// Reads an account's current access token (None for the CLI's own login). Never renews it.
pub fn read_oauth(account: Option<&Account>) -> Option<OAuth> {
    let (service, file) = stores(account);
    let mut blob: Option<Value> = None;
    if cfg!(target_os = "macos") {
        let (ok, out) = run(
            Command::new("/usr/bin/security").args([
                "find-generic-password",
                "-s",
                &service,
                "-a",
                &keychain_account(),
                "-w",
            ]),
            None,
        );
        if ok {
            let mut data = out;
            while data.last().is_some_and(|c| c.is_ascii_whitespace()) {
                data.pop();
            }
            // security(1) prints hex when the data is not printable.
            if !data.starts_with(b"{")
                && let Some(bytes) = hex_decode(&data)
            {
                data = bytes;
            }
            blob = serde_json::from_slice(&data).ok();
        }
    }
    let blob = blob.or_else(|| read_json(&file))?;
    let o = &blob["claudeAiOauth"];
    Some(OAuth {
        access_token: o["accessToken"].as_str()?.to_string(),
        expires_at: o["expiresAt"].as_f64().map(|ms| ms / 1000.0),
        plan: o["subscriptionType"].as_str().map(String::from),
    })
}

fn hex_decode(s: &[u8]) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
        .collect()
}

/// Who the CLI's own login is, from the shared config (no secrets read).
pub fn login_identity() -> Option<(String, Option<String>)> {
    let a = read_json(&identity_file())?["oauthAccount"].clone();
    Some((
        a["emailAddress"].as_str()?.to_string(),
        a["organizationName"].as_str().map(String::from),
    ))
}

/// Puts `oauthAccount` back to `before`, under Claude's own lock on that file. Returns what the
/// login had written there (the new account's identity), if anything changed.
fn restore_identity(before: &Option<Value>) -> Option<Value> {
    let path = identity_file();
    let Some(_lock) = DirLock::take(PathBuf::from(format!("{}.lock", path.display())), 10, 30) else {
        eprintln!(
            "hacc: {} stayed locked, so its oauthAccount still names the account just logged in. \
             Run `claude auth login` as your main account to put it back.",
            path.display()
        );
        return None;
    };
    let mut cfg = read_json(&path)?;
    let after = cfg.get("oauthAccount").cloned();
    if after.as_ref() == before.as_ref() {
        return after;
    }
    match before {
        Some(v) => cfg["oauthAccount"] = v.clone(),
        None => {
            cfg.as_object_mut()?.remove("oauthAccount");
        }
    }
    let mode = fs::metadata(&path)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0o600);
    let tmp = path.with_extension(format!("hacc-{}", std::process::id()));
    fs::write(&tmp, serde_json::to_string_pretty(&cfg).ok()?).ok()?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode));
    fs::rename(&tmp, &path).ok()?;
    after
}

/// An account that carries only its id: enough to locate its store.
fn bare(id: String) -> Account {
    Account {
        id,
        kind: Kind::Claude,
        name: String::new(),
        email: None,
        org: None,
        plan: None,
        login: false,
        added_at: None,
    }
}

/// Runs `claude auth login` into `store` (None: the CLI's own login). Returns the identity the
/// login wrote and its plan, or None if it did not finish. For an account's own store the shared
/// `oauthAccount` is put back afterwards.
fn login_into(store: Option<&Path>) -> Option<(Value, Option<String>)> {
    let _one_at_a_time = store::login_lock();
    let before = read_json(&identity_file()).and_then(|c| c.get("oauthAccount").cloned());
    let work = store::root().join("tmp");
    private_dir(&work);
    let mut unset = vec![
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ANTHROPIC_API_KEY",
    ];
    let mut set_env = vec![];
    match store {
        Some(dir) => set_env.push((Kind::Claude.store_var().into(), OsString::from(dir))),
        None => unset.push(Kind::Claude.store_var()),
    }
    let ok = pty::run_login(pty::Login {
        program: bin(),
        args: vec!["auth".into(), "login".into()],
        set_env,
        unset_env: &unset,
        work,
        away: pty::person_is_away(),
        own_steps: false,
    });
    let identity = match store {
        Some(_) => restore_identity(&before),
        None => read_json(&identity_file()).and_then(|c| c.get("oauthAccount").cloned()),
    };
    let probe = store.map(|dir| {
        bare(
            dir.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    });
    let creds = read_oauth(probe.as_ref());
    if !ok || creds.is_none() {
        return None;
    }
    Some((identity.unwrap_or(Value::Null), creds.and_then(|c| c.plan)))
}

pub fn add(name: Option<String>) {
    if let Some(n) = &name {
        store::check_new_name(Kind::Claude, n);
    }
    let (id, dir) = store::new_account_dir();
    println!("Logging in a new Claude account. Sign in to the account you want to add.");
    let Some((ident, plan)) = login_into(Some(&dir)) else {
        // The login may have got as far as the Keychain; leave nothing behind.
        remove(&bare(id));
        die("login did not finish; nothing was added");
    };
    let email = ident["emailAddress"].as_str().map(String::from);
    let org = ident["organizationName"].as_str().map(String::from);
    let cli_login = login_identity().map(|(email, _)| email);
    // One email can sit in several organizations; an adopted account records none.
    let same_org = |a: &Account| a.org.is_none() || org.is_none() || a.org == org;
    if let Some(twin) = store::duplicate_of(Kind::Claude, email.as_deref(), cli_login.as_deref(), same_org) {
        remove(&bare(id));
        die(store::duplicate_message(&twin));
    }
    let name = name.unwrap_or_else(|| store::default_name(Kind::Claude, email.as_deref(), &id));
    let acct = Account {
        id,
        kind: Kind::Claude,
        name,
        email,
        org,
        plan,
        login: false,
        added_at: None,
    };
    acct.save();
    println!("added claude account '{}' ({})", acct.name, acct.label());
}

/// `hacc login NAME`: signs an account in again, in place.
pub fn relogin(a: &mut Account) {
    println!(
        "Signing in claude account '{}' again. Sign in as {}.",
        a.name,
        a.label()
    );
    let Some((ident, plan)) = login_into(a.own_store().as_deref()) else {
        die("login did not finish; nothing changed")
    };
    let email = ident["emailAddress"].as_str().map(String::from);
    if email.is_some() && email != a.email {
        eprintln!(
            "hacc: note: '{}' is now {} (was {})",
            a.name,
            email.as_deref().unwrap_or("?"),
            a.label()
        );
    }
    a.email = email.or(a.email.take());
    a.org = ident["organizationName"].as_str().map(String::from).or(a.org.take());
    a.plan = plan.or(a.plan.take());
    a.save();
    println!("claude account '{}' is signed in", a.name);
}

pub fn remove(a: &Account) {
    // An adopted account is only a name: the CLI's own login is never deleted.
    if !a.login && cfg!(target_os = "macos") {
        let (service, _) = stores(Some(a));
        let _ = run(
            Command::new("/usr/bin/security").args([
                "delete-generic-password",
                "-s",
                &service,
                "-a",
                &keychain_account(),
            ]),
            None,
        );
    }
    let _ = fs::remove_dir_all(a.dir());
}

/// What a running Claude process is talking in, from Claude's `sessions/<pid>.json`.
pub enum Session {
    /// A saved conversation to resume.
    Saved(String),
    /// Nothing said yet, so nothing saved: start fresh.
    Empty,
    /// Not known: continue the latest conversation in the directory.
    Unknown,
}

pub fn session_of(pid: u64) -> Session {
    let Some(v) = read_json(&config_dir().join("sessions").join(format!("{pid}.json"))) else {
        return Session::Unknown;
    };
    let Some(id) = v["sessionId"]
        .as_str()
        .filter(|id| id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
    else {
        return Session::Unknown;
    };
    let file = format!("{id}.jsonl");
    let saved = fs::read_dir(config_dir().join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|d| d.path().join(&file).is_file());
    if saved {
        Session::Saved(id.to_string())
    } else {
        Session::Empty
    }
}
