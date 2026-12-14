//! The account registry: one directory per account, holding `account.json` and, for that
//! account's CLI, its own credential store.
//!
//! Layout under the data dir ($HACC_HOME, else $XDG_DATA_HOME/hacc, else ~/.local/share/hacc):
//!   accounts/<id>/account.json   name, kind, email, organization, plan
//!   accounts/<id>/               Claude: CLAUDE_SECURESTORAGE_CONFIG_DIR. Codex: CODEX_HOME
//!   default.json                 {"claude": name, "codex": name}: the account new shells use
//!   usage/<key>.json             last usage reading, no secrets
//!
//! A directory never moves or gets renamed: Claude derives its Keychain item from the path.

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::util::{die, home, now, private_dir, random_hex, read_json, var, write_private};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Claude,
    Codex,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Claude, Kind::Codex];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Claude => "claude",
            Kind::Codex => "codex",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "claude" => Some(Kind::Claude),
            "codex" => Some(Kind::Codex),
            _ => None,
        }
    }

    /// Per-shell override: HACC_CLAUDE / HACC_CODEX hold an account name (not a secret).
    pub fn pane_var(self) -> &'static str {
        match self {
            Kind::Claude => "HACC_CLAUDE",
            Kind::Codex => "HACC_CODEX",
        }
    }

    /// The variable that points the CLI at an account's own store.
    pub fn store_var(self) -> &'static str {
        match self {
            Kind::Claude => "CLAUDE_SECURESTORAGE_CONFIG_DIR",
            Kind::Codex => "CODEX_HOME",
        }
    }

    /// Set by the shell hook to the account this shell runs on.
    pub fn active_var(self) -> String {
        format!("{}_ACTIVE", self.pane_var())
    }
}

/// Selects whatever login the CLI already has, registered or not.
pub const LOGIN: &str = "login";

/// The environment that makes a new process run `kind` on `account` (None: the CLI's own login)
/// whatever it inherited: the variables to clear, then the variables to set.
pub fn process_env(kind: Kind, account: Option<&Account>) -> ([String; 2], Vec<(&'static str, String)>) {
    let mut set = Vec::new();
    if let Some(dir) = account.and_then(Account::own_store) {
        set.push((kind.store_var(), dir.display().to_string()));
    }
    set.push((kind.pane_var(), account.map_or(LOGIN, |a| &a.name).to_string()));
    ([kind.store_var().into(), kind.active_var()], set)
}

#[derive(Clone, Debug)]
pub struct Account {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub email: Option<String>,
    pub org: Option<String>,
    pub plan: Option<String>,
    /// Adopted: a name for the CLI's own login, which stays where the CLI keeps it.
    pub login: bool,
    /// When it was added (seconds since the epoch).
    pub added_at: Option<u64>,
}

impl Account {
    /// The account's own credential store, or None when it is the CLI's own login.
    pub fn own_store(&self) -> Option<PathBuf> {
        (!self.login).then(|| self.dir())
    }

    pub fn dir(&self) -> PathBuf {
        root().join("accounts").join(&self.id)
    }

    /// An adopted name whose email is no longer the CLI's login: launching on it would run on
    /// some other account.
    pub fn is_stale(&self) -> bool {
        self.login && crate::usage::login_email(self.kind) != self.email
    }

    /// Dies if launching on this account would run on another one.
    pub fn check_usable(&self) {
        if self.is_stale() {
            die(format!(
                "{} {} was the login {}, but {} is now logged in to another account. Run hacc login {}",
                self.kind.as_str(),
                self.name,
                self.label(),
                self.kind.as_str(),
                self.name
            ));
        }
    }

    /// Renames the account; it stays the default if it was.
    pub fn rename(&mut self, new: &str) {
        let was_default = default_for(self.kind).is_some_and(|d| d.id == self.id);
        self.name = new.into();
        self.save();
        if was_default {
            set_default(self.kind, Some(new));
        }
    }

    pub fn save(&self) {
        let v = json!({
            "id": self.id, "kind": self.kind.as_str(), "name": self.name,
            "email": self.email, "org": self.org, "plan": self.plan, "login": self.login,
            "added_at": self.added_at.unwrap_or(now() as u64),
            "updated_at": now() as u64,
        });
        write_private(
            &self.dir().join("account.json"),
            serde_json::to_string_pretty(&v).unwrap().as_bytes(),
        );
    }

    fn load(dir: PathBuf) -> Option<Account> {
        let v = read_json(&dir.join("account.json"))?;
        let s = |k: &str| v[k].as_str().map(String::from);
        Some(Account {
            id: dir.file_name()?.to_string_lossy().into_owned(),
            kind: Kind::parse(v["kind"].as_str()?)?,
            name: s("name")?,
            email: s("email"),
            org: s("org"),
            plan: s("plan"),
            login: v["login"].as_bool().unwrap_or(false),
            added_at: v["added_at"].as_u64().or_else(|| {
                let t = fs::metadata(&dir).and_then(|m| m.created()).ok()?;
                Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs())
            }),
        })
    }

    pub fn label(&self) -> String {
        self.email.clone().unwrap_or_else(|| "?".into())
    }
}

pub fn root() -> PathBuf {
    if let Some(p) = var("HACC_HOME") {
        return PathBuf::from(p);
    }
    match var("XDG_DATA_HOME") {
        Some(x) => PathBuf::from(x).join("hacc"),
        None => home().join(".local/share/hacc"),
    }
}

pub fn ensure_root() -> PathBuf {
    let r = root();
    for d in [r.clone(), r.join("accounts"), r.join("usage")] {
        private_dir(&d);
    }
    r
}

pub fn accounts() -> Vec<Account> {
    let mut v: Vec<Account> = fs::read_dir(root().join("accounts"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Account::load(e.path()))
        .collect();
    v.sort_by(|a, b| (a.kind.as_str(), &a.name).cmp(&(b.kind.as_str(), &b.name)));
    v
}

pub fn find_kind(kind: Kind, name: &str) -> Option<Account> {
    accounts().into_iter().find(|a| a.kind == kind && a.name == name)
}

/// Every account called `name`, of `kind` if given. Names are unique per CLI, so `me` can be
/// both a Claude and a Codex account.
pub fn find_all(kind: Option<Kind>, name: &str) -> Vec<Account> {
    accounts()
        .into_iter()
        .filter(|a| a.name == name && kind.is_none_or(|k| a.kind == k))
        .collect()
}

/// The one account `[claude|codex] NAME` names.
pub fn resolve(kind: Option<Kind>, name: &str) -> Account {
    let mut v = find_all(kind, name);
    match v.len() {
        0 => die(format!("no such account: {name} (hacc list)")),
        1 => v.remove(0),
        _ => die(format!(
            "both a claude and a codex account are called {name}; say which, e.g. claude {name}"
        )),
    }
}

/// The adopted account for the login `kind` has now, if it was adopted.
pub fn adopted(kind: Kind, email: Option<&str>) -> Option<Account> {
    accounts()
        .into_iter()
        .find(|a| a.kind == kind && a.login && email.is_some() && a.email.as_deref() == email)
}

pub fn valid_name(n: &str) -> bool {
    let mut cs = n.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphanumeric())
        && cs.all(|c| c.is_ascii_alphanumeric() || "._@+-".contains(c))
        && ![LOGIN, "claude", "codex"].contains(&n)
        && n.len() <= 64
}

/// Why `n` cannot name a new `kind` account, if it cannot.
pub fn name_problem(kind: Kind, n: &str) -> Option<String> {
    if !valid_name(n) {
        return Some(format!(
            "names use letters, digits and ._@+- (up to 64; not login, claude or codex): {n}"
        ));
    }
    find_kind(kind, n).map(|_| format!("{} already has an account called '{n}'", kind.as_str()))
}

pub fn check_new_name(kind: Kind, n: &str) {
    if let Some(problem) = name_problem(kind, n) {
        die(problem);
    }
}

/// Names the CLI's current login. Writes only account.json; the login stays where it is.
pub fn adopt(kind: Kind, name: &str, email: Option<String>, plan: Option<String>) -> Account {
    let (id, _) = new_account_dir();
    let a = Account {
        id,
        kind,
        name: name.into(),
        email,
        org: None,
        plan,
        login: true,
        added_at: None,
    };
    a.save();
    a
}

/// The account already here for the identity a new login turned out to be. `same_detail` tells
/// apart accounts that share an email (two organizations, two plans). A name for the CLI's login
/// that the CLI has since left (`cli_login` is another email) holds no login, so it does not count.
pub fn duplicate_of(
    kind: Kind,
    email: Option<&str>,
    cli_login: Option<&str>,
    same_detail: impl Fn(&Account) -> bool,
) -> Option<Account> {
    let email = email?;
    accounts().into_iter().find(|a| {
        a.kind == kind && a.email.as_deref() == Some(email) && (!a.login || cli_login == Some(email)) && same_detail(a)
    })
}

/// Why a login that turned out to be `twin` added nothing.
pub fn duplicate_message(twin: &Account) -> String {
    format!(
        "{} is already here as '{}'; nothing was added. To sign it in again: hacc login {} {}",
        twin.label(),
        twin.name,
        twin.kind.as_str(),
        twin.name
    )
}

/// A free default name for a new account: its email, else `<kind>-<id>`.
pub fn default_name(kind: Kind, email: Option<&str>, id: &str) -> String {
    let base = email
        .map(String::from)
        .unwrap_or_else(|| format!("{}-{}", kind.as_str(), &id[..4]));
    if valid_name(&base) && find_kind(kind, &base).is_none() {
        base
    } else {
        format!("{base}-{}", &id[..4])
    }
}

/// Held while a login runs: logins share the URL file, the code fifo and the browser stand-in.
/// A file lock, which the kernel drops with its holder: a login ends by being killed whenever
/// its terminal or herdr popup is closed, and must not keep the next one out.
pub struct LoginLock(#[allow(dead_code)] fs::File);

pub fn login_lock() -> LoginLock {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    ensure_root();
    let tmp = root().join("tmp");
    private_dir(&tmp);
    let path = tmp.join("login.flock");
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .unwrap_or_else(|e| die(format!("{}: {e}", path.display())));
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        die("another hacc login is running; finish it first");
    }
    LoginLock(file)
}

pub fn new_account_dir() -> (String, PathBuf) {
    ensure_root();
    // A login killed part-way (its terminal or popup closed) leaves its empty directory behind.
    // With the lock held no login is using one, and `remove_dir` only takes empty ones.
    {
        let _no_login_running = login_lock();
        for e in fs::read_dir(root().join("accounts")).into_iter().flatten().flatten() {
            let _ = fs::remove_dir(e.path());
        }
    }
    let id = random_hex(6);
    let dir = root().join("accounts").join(&id);
    private_dir(&dir);
    (id, dir)
}

// ---------- which account a shell uses ----------

fn defaults_path() -> PathBuf {
    root().join("default.json")
}

/// The account new shells use for `kind` (None: the CLI's own login).
pub fn default_for(kind: Kind) -> Option<Account> {
    let v = read_json(&defaults_path())?;
    find_kind(kind, v[kind.as_str()].as_str()?)
}

pub fn set_default(kind: Kind, name: Option<&str>) {
    ensure_root();
    let mut v = read_json(&defaults_path()).unwrap_or_else(|| json!({}));
    v[kind.as_str()] = name.map(Value::from).unwrap_or(Value::Null);
    write_private(&defaults_path(), serde_json::to_string_pretty(&v).unwrap().as_bytes());
}

/// The account this process should use for `kind`: HACC_<KIND> if set, else the default.
pub fn selected(kind: Kind) -> Option<Account> {
    match var(kind.pane_var()) {
        Some(n) if n == LOGIN => {
            let email = crate::usage::login_email(kind);
            adopted(kind, email.as_deref())
        }
        Some(n) => find_kind(kind, &n),
        None => default_for(kind),
    }
}

/// The account whose store `dir` is (as a CLI process reports it in its environment).
pub fn by_store_dir(dir: &str) -> Option<Account> {
    let want = fs::canonicalize(dir).ok()?;
    accounts()
        .into_iter()
        .find(|a| !a.login && fs::canonicalize(a.dir()).ok().as_ref() == Some(&want))
}
