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
    /// The account the login belongs to (recent Claude Code versions record it).
    pub account_uuid: Option<String>,
}

/// macOS `security`. HACC_SECURITY_BIN: a stand-in, for the tests.
pub fn security() -> Command {
    Command::new(var("HACC_SECURITY_BIN").unwrap_or_else(|| "/usr/bin/security".into()))
}

fn oauth_of(blob: &Value) -> Option<OAuth> {
    let o = &blob["claudeAiOauth"];
    Some(OAuth {
        access_token: o["accessToken"].as_str()?.to_string(),
        expires_at: o["expiresAt"].as_f64().map(|ms| ms / 1000.0),
        plan: o["subscriptionType"].as_str().map(String::from),
        account_uuid: o["accountUuid"].as_str().map(String::from),
    })
}

fn keychain_oauth(service: &str) -> Option<OAuth> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let (ok, out) = run(
        security().args(["find-generic-password", "-s", service, "-a", &keychain_account(), "-w"]),
        None,
    );
    if !ok {
        return None;
    }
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
    oauth_of(&serde_json::from_slice(&data).ok()?)
}

/// The copy Claude Code itself reads: the Keychain item whenever it can read one, even when the
/// file copy expires later, else the file. Claude writes the Keychain when it can and the file
/// when it cannot, so an account signed in from both kinds of session has both (see `copies`).
fn as_claude_reads(keychain: Option<OAuth>, file: Option<OAuth>) -> Option<OAuth> {
    keychain.or(file)
}

/// Reads an account's current access token (None for the CLI's own login). Never renews it.
pub fn read_oauth(account: Option<&Account>) -> Option<OAuth> {
    let (service, file) = stores(account);
    as_claude_reads(keychain_oauth(&service), read_json(&file).as_ref().and_then(oauth_of))
}

/// When a Keychain item last changed, from the attributes `security` prints without the secret.
fn keychain_modified(attrs: &str) -> Option<f64> {
    let line = attrs.lines().find(|l| l.contains("\"mdat\""))?;
    let stamp = line.rsplit_once("=0x")?.1.split('"').nth(1)?;
    let digits = stamp.get(..14)?;
    let field = |r: std::ops::Range<usize>| digits.get(r)?.parse::<i32>().ok();
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = field(0..4)? - 1900;
    tm.tm_mon = field(4..6)? - 1;
    tm.tm_mday = field(6..8)?;
    tm.tm_hour = field(8..10)?;
    tm.tm_min = field(10..12)?;
    tm.tm_sec = field(12..14)?;
    Some(unsafe { libc::timegm(&mut tm) } as f64)
}

/// Where an account's login is kept, without reading it: when its Keychain item and its file
/// last changed. A locked Keychain still shows its items' dates.
pub struct Copies {
    pub keychain: Option<f64>,
    pub file: Option<f64>,
}

pub fn copies(account: Option<&Account>) -> Copies {
    let (service, file) = stores(account);
    let keychain = cfg!(target_os = "macos")
        .then(|| {
            run(
                security().args(["find-generic-password", "-s", &service, "-a", &keychain_account()]),
                None,
            )
        })
        .filter(|(ok, _)| *ok)
        .and_then(|(_, out)| keychain_modified(&String::from_utf8_lossy(&out)));
    let file = fs::metadata(&file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64());
    Copies { keychain, file }
}

/// Removes one copy of an account's login. Err says why it could not.
pub fn drop_copy(account: Option<&Account>, keychain: bool) -> Result<(), String> {
    let (service, file) = stores(account);
    if !keychain {
        return fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()));
    }
    let (ok, _) = run(
        security().args(["delete-generic-password", "-s", &service, "-a", &keychain_account()]),
        None,
    );
    ok.then_some(())
        .ok_or_else(|| "the Keychain refused; run this in a terminal on the Mac itself".into())
}

fn hex_decode(s: &[u8]) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
        .collect()
}

/// Who a Claude login belongs to, as the shared `oauthAccount` describes an account.
#[derive(Clone, Debug, PartialEq)]
struct Ident {
    uuid: Option<String>,
    email: String,
    org: Option<String>,
}

impl Ident {
    fn from_value(v: &Value) -> Option<Ident> {
        Some(Ident {
            uuid: v["accountUuid"].as_str().map(String::from),
            email: v["emailAddress"].as_str()?.to_string(),
            org: v["organizationName"].as_str().map(String::from),
        })
    }

    fn to_value(&self) -> Value {
        serde_json::json!({"accountUuid": self.uuid, "emailAddress": self.email, "organizationName": self.org})
    }
}

/// What the CLI's own login says about its account.
enum LoginUuid {
    Known(String),
    /// Readable, but written by a Claude Code that did not record the account.
    Unrecorded,
    /// Not readable here (none, or in a locked Keychain).
    Unreadable,
}

/// Who the CLI's own login is. `shared` is the shared `oauthAccount`, which names whichever account
/// a Claude process last ran on, an account's own store included. So it counts only when it is the
/// login's account; otherwise the identity last seen for that account (`remembered`) does, or none.
/// A login that cannot be read is not named after an account with a store of its own
/// (`store_uuids`): that name came from one of its processes.
fn pick_identity(
    shared: Option<Ident>,
    login: &LoginUuid,
    remembered: Option<Ident>,
    store_uuids: &[String],
) -> Option<Ident> {
    match login {
        LoginUuid::Known(uuid) => {
            let ours = |i: &Ident| i.uuid.as_deref() == Some(uuid.as_str());
            shared.filter(ours).or(remembered.filter(ours))
        }
        LoginUuid::Unrecorded => shared,
        LoginUuid::Unreadable => {
            let elsewhere = |i: &Ident| i.uuid.as_ref().is_some_and(|u| store_uuids.contains(u));
            shared
                .filter(|s| !elsewhere(s))
                .or(remembered.filter(|r| !elsewhere(r)))
        }
    }
}

/// The CLI login's identity as last confirmed by its own account id (no secrets).
fn remembered_path() -> PathBuf {
    store::root().join("cli-login-claude.json")
}

/// Who the CLI's own login is (no secrets read but the login's account id).
pub fn login_identity() -> Option<(String, Option<String>)> {
    let shared = read_json(&identity_file()).and_then(|c| Ident::from_value(&c["oauthAccount"]));
    let login = match read_oauth(None) {
        None => LoginUuid::Unreadable,
        Some(o) => o.account_uuid.map_or(LoginUuid::Unrecorded, LoginUuid::Known),
    };
    let remembered = read_json(&remembered_path()).and_then(|v| Ident::from_value(&v));
    let store_uuids: Vec<String> = match login {
        LoginUuid::Unreadable => store::accounts()
            .iter()
            .filter(|a| a.kind == Kind::Claude && !a.login)
            .filter_map(|a| read_oauth(Some(a))?.account_uuid)
            .collect(),
        _ => Vec::new(),
    };
    let who = pick_identity(shared, &login, remembered.clone(), &store_uuids)?;
    if matches!(login, LoginUuid::Known(_)) && remembered.as_ref() != Some(&who) {
        store::ensure_root();
        crate::util::write_private(&remembered_path(), who.to_value().to_string().as_bytes());
    }
    Some((who.email, who.org))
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
            security().args(["delete-generic-password", "-s", &service, "-a", &keychain_account()]),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn oauth(token: &str, expires_at: Option<f64>) -> OAuth {
        OAuth {
            access_token: token.into(),
            expires_at,
            plan: None,
            account_uuid: None,
        }
    }

    #[test]
    fn reads_the_copy_claude_reads_the_keychain_one_while_it_can() {
        // Claude Code 2.1 reads the Keychain copy whenever the Keychain is open, even when the
        // file copy expires later, and the file only without a readable Keychain item.
        let pick = |a, b| as_claude_reads(a, b).map(|o| o.access_token);
        assert_eq!(
            pick(Some(oauth("kc", Some(5.0))), Some(oauth("file", Some(9.0)))).as_deref(),
            Some("kc")
        );
        assert_eq!(pick(None, Some(oauth("file", None))).as_deref(), Some("file"));
        assert!(pick(None, None).is_none());
    }

    fn who(uuid: &str, email: &str) -> Ident {
        Ident {
            uuid: Some(uuid.into()),
            email: email.into(),
            org: None,
        }
    }

    #[test]
    fn the_shared_identity_counts_only_when_it_is_the_logins() {
        let shared = Some(who("u-main", "main@x"));
        let got = pick_identity(shared, &LoginUuid::Known("u-main".into()), None, &[]);
        assert_eq!(got.map(|i| i.email).as_deref(), Some("main@x"));
    }

    #[test]
    fn another_accounts_identity_gives_way_to_the_remembered_one() {
        let shared = Some(who("u-work", "work@x"));
        let known = LoginUuid::Known("u-main".into());
        let got = pick_identity(shared.clone(), &known, Some(who("u-main", "main@x")), &[]);
        assert_eq!(got.map(|i| i.email).as_deref(), Some("main@x"));
        assert!(pick_identity(shared, &known, None, &[]).is_none());
    }

    #[test]
    fn an_unreadable_login_is_not_named_after_an_account_with_its_own_store() {
        let shared = Some(who("u-work", "work@x"));
        let stores = ["u-work".to_string()];
        assert!(pick_identity(shared.clone(), &LoginUuid::Unreadable, None, &stores).is_none());
        let got = pick_identity(
            shared.clone(),
            &LoginUuid::Unreadable,
            Some(who("u-main", "main@x")),
            &stores,
        );
        assert_eq!(got.map(|i| i.email).as_deref(), Some("main@x"));
        let got = pick_identity(shared, &LoginUuid::Unreadable, None, &[]);
        assert_eq!(got.map(|i| i.email).as_deref(), Some("work@x"));
    }

    #[test]
    fn a_login_without_an_account_id_trusts_the_shared_identity() {
        let got = pick_identity(Some(who("u-work", "work@x")), &LoginUuid::Unrecorded, None, &[]);
        assert_eq!(got.map(|i| i.email).as_deref(), Some("work@x"));
    }

    #[test]
    fn reads_when_a_keychain_item_last_changed() {
        let attrs = "keychain: \"/x/login.keychain-db\"\n    \"mdat\"<timedate>=0x32  \"20261217102806Z\\000\"\n";
        assert_eq!(keychain_modified(attrs), Some(1797503286.0));
        assert_eq!(keychain_modified("no such line"), None);
    }
}
