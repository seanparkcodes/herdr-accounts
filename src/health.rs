//! Whether agents really run on the account they should, and why not.
//!
//! A default account reaches a new process only through the shell hook, which a shell can skip
//! (a dotfile that finds hacc through PATH, a herdr server started with a short PATH). A login
//! can sit where the process cannot read it (the macOS Keychain, locked for a session started
//! over ssh). Neither fails loudly: the CLI just runs on its own login, or on none. So the hook
//! checks before an agent starts (`preflight`), hacc marks any agent it sees that is not signed
//! in, and `hacc doctor` lists every cause.

use std::fs;
use std::process::{Command, Stdio};

use crate::herdr::{self, PaneAgent};
use crate::store::{self, Account, Kind};
use crate::usage;
use crate::util::{home, private_dir, run, var};
use crate::{claude, codex};

/// What a pane's sidebar says when its agent is not signed in.
pub const NOT_SIGNED_IN: &str = "not signed in";

/// Whether the login a process on `account` (None: the CLI's own login) uses can be read here.
pub fn login_readable(kind: Kind, account: Option<&Account>) -> bool {
    match kind {
        Kind::Claude => claude::read_oauth(account).is_some(),
        Kind::Codex => codex::read_auth(account).is_some(),
    }
}

/// The default account's name when it keeps a store of its own: a shell that skips the hook
/// runs on something else. An adopted default is the CLI's own login, which needs no hook.
fn default_with_store(kind: Kind) -> Option<String> {
    store::default_for(kind).filter(|a| !a.login).map(|a| a.name)
}

/// Whether the agent cannot sign in: no login for its account can be read where it runs.
pub fn signed_out(agent: &PaneAgent) -> bool {
    !login_readable(agent.kind, agent.store.as_ref())
}

/// An account of `kind` whose login can be read here: the default if it can, else any.
fn usable_account(kind: Kind) -> Option<Account> {
    let ours = store::accounts().into_iter().filter(|a| a.kind == kind);
    store::default_for(kind)
        .into_iter()
        .chain(ours)
        .find(|a| login_readable(kind, Some(a)))
}

/// What a person runs to put the agent in `pane` on an account that can sign in.
fn fix_for(kind: Kind, pane: &str) -> String {
    let k = kind.as_str();
    match usable_account(kind) {
        Some(a) => format!("hacc switch {k} {} --pane {pane}", a.name),
        None => format!("hacc login {k} NAME"),
    }
}

/// Why a claude or codex started in this shell would miss the default, if it would.
pub fn shell_problem() -> Option<String> {
    if var("HACC_HOOK").is_some() {
        return None;
    }
    Kind::ALL.into_iter().find_map(|kind| {
        if var(kind.store_var()).is_some() || var(kind.pane_var()).is_some() {
            return None;
        }
        default_with_store(kind).map(|d| {
            format!(
                "this shell has no hacc hook, so {} here won't use {d}. Run hacc doctor",
                kind.as_str()
            )
        })
    })
}

/// Subcommands that start no agent, so need no login.
const CLAUDE_TOOLS: &[&str] = &[
    "accept-program",
    "agents",
    "attach",
    "auth",
    "auto-mode",
    "config",
    "doctor",
    "gateway",
    "help",
    "import",
    "install",
    "kill",
    "logs",
    "mcp",
    "migrate-installer",
    "plugin",
    "plugins",
    "purge",
    "rm",
    "setup-token",
    "stop",
    "update",
    "upgrade",
];
const CODEX_TOOLS: &[&str] = &[
    "app",
    "app-server",
    "apply",
    "archive",
    "completion",
    "debug",
    "delete",
    "doctor",
    "exec-server",
    "features",
    "help",
    "login",
    "logout",
    "mcp",
    "mcp-server",
    "migrate-nfs-db",
    "migrate-rollouts",
    "plugin",
    "remote-control",
    "sandbox",
    "unarchive",
    "update",
];

pub fn starts_session(kind: Kind, args: &[String]) -> bool {
    let Some(first) = args.first().map(String::as_str) else {
        return true;
    };
    let tools = match kind {
        Kind::Claude => CLAUDE_TOOLS,
        Kind::Codex => CODEX_TOOLS,
    };
    !matches!(first, "-v" | "-V" | "--version" | "-h" | "--help") && !tools.contains(&first)
}

/// A login handed to the CLI in the environment, which it uses instead of any stored one.
fn login_in_env(kind: Kind) -> bool {
    let names: &[&str] = match kind {
        Kind::Claude => &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ],
        Kind::Codex => &["CODEX_API_KEY", "OPENAI_API_KEY"],
    };
    names.iter().any(|n| var(n).is_some())
}

/// Why `kind args` must not start in this shell: it would run without a login it can read, while
/// hacc has accounts for it. The shell hook asks before every `claude` and `codex`.
pub fn preflight(kind: Kind, args: &[String]) -> Option<String> {
    if !starts_session(kind, args) || login_in_env(kind) {
        return None;
    }
    let account = match var(kind.store_var()) {
        Some(dir) => Some(store::by_store_dir(&dir)?),
        None => None,
    };
    if login_readable(kind, account.as_ref()) {
        return None;
    }
    if !store::accounts().iter().any(|a| a.kind == kind) {
        return None;
    }
    let k = kind.as_str();
    let why = if kind == Kind::Claude && keychain_locked() {
        " (the Keychain is locked)"
    } else {
        ""
    };
    let (what, fix) = match &account {
        Some(a) => (
            format!("{}'s login can't be read here{why}", a.name),
            format!("hacc login {k} {}", a.name),
        ),
        None => (
            format!("it has no login here{why}"),
            usable_account(kind).map_or(format!("hacc login {k} NAME"), |a| format!("hacc use {k} {}", a.name)),
        ),
    };
    Some(format!(
        "hacc: {k} did not start: {what}.\n  Fix: {fix}\n  To start it anyway: command {k}"
    ))
}

pub const KEYCHAIN_LOCKED: &str = "the macOS Keychain is locked for this session, so logins kept there \
     cannot be used here. herdr's server started over ssh runs in such a session. Accounts signed in \
     from here are kept in files and still work. To use the Keychain, start herdr's server from the \
     Mac's own session";

/// Whether this process's session cannot open the login Keychain (macOS only). Only "user
/// interaction is not allowed" (36) means that; any other failure, such as no default keychain,
/// says nothing about it. The path comes from the user database, not from HOME.
pub fn keychain_locked() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    let home = unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_dir.is_null() {
            return false;
        }
        std::ffi::CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned()
    };
    claude::security()
        .arg("show-keychain-info")
        .arg(format!("{home}/Library/Keychains/login.keychain-db"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.code() == Some(36))
}

/// Whether a dotfile line loads the hook through a bare `hacc` that PATH has to find.
pub fn hook_line_uses_path(line: &str) -> bool {
    if line.trim_start().starts_with('#') {
        return false;
    }
    line.match_indices("hacc").any(|(i, _)| {
        let after = &line[i + 4..];
        let after = after.strip_prefix(['"', '\'']).unwrap_or(after);
        after.starts_with(" init") && !line[..i].ends_with('/')
    })
}

/// The hook line that works whatever PATH a shell starts with.
fn hook_line(shell: &str) -> String {
    format!(r#"[ -x "$HOME/.local/bin/hacc" ] && eval "$("$HOME/.local/bin/hacc" init {shell})""#)
}

/// (dotfile, line number, shell) for each hook line that depends on PATH. Only the place is
/// kept: a dotfile's lines can hold secrets.
fn path_hook_lines() -> Vec<(&'static str, usize, &'static str)> {
    const FILES: [(&str, &str); 6] = [
        (".zshenv", "zsh"),
        (".zprofile", "zsh"),
        (".zshrc", "zsh"),
        (".bashrc", "bash"),
        (".bash_profile", "bash"),
        (".profile", "bash"),
    ];
    let mut found = Vec::new();
    for (file, shell) in FILES {
        let Ok(text) = fs::read_to_string(home().join(file)) else {
            continue;
        };
        for (n, line) in text.lines().enumerate() {
            if hook_line_uses_path(line) {
                found.push((file, n + 1, shell));
            }
        }
    }
    found
}

/// A `ps` argument line for herdr's server.
fn is_herdr_server(args: &str) -> bool {
    let mut words = args.split_whitespace();
    words.next().is_some_and(|w| w.rsplit('/').next() == Some("herdr")) && words.next() == Some("server")
}

/// How the herdr server was started: over ssh, and whether its PATH finds hacc.
struct Server {
    over_ssh: bool,
    finds_hacc: bool,
}

/// The herdr server this process runs under; None outside herdr.
fn herdr_server() -> Option<Server> {
    let mut pid = std::process::id() as u64;
    for _ in 0..64 {
        let (ok, out) = run(
            Command::new("ps").args(["-o", "ppid=,args=", "-p", &pid.to_string()]),
            None,
        );
        let line = String::from_utf8_lossy(&out).trim().to_string();
        let (ppid, args) = line.split_once(char::is_whitespace).filter(|_| ok)?;
        if is_herdr_server(args.trim()) {
            let path = herdr::process_env_var(pid, "PATH").unwrap_or_default();
            return Some(Server {
                over_ssh: herdr::process_env_var(pid, "SSH_CONNECTION").is_some(),
                finds_hacc: std::env::split_paths(&path).any(|d| d.join("hacc").is_file()),
            });
        }
        pid = ppid.trim().parse().ok().filter(|&p: &u64| p > 1)?;
    }
    None
}

/// Tells the person once per agent that it is not signed in. An agent mid-turn is left for a
/// later event.
pub fn tell_signed_out(pane: &str, agent: &PaneAgent, status: Option<&str>) {
    if matches!(status, Some("working" | "blocked")) {
        return;
    }
    let dir = store::root().join("tmp").join("told");
    private_dir(&dir);
    let marker = dir.join(agent.pid.to_string());
    if marker.exists() {
        return;
    }
    // Markers of agents gone for a day are of no use.
    for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 86_400);
        if old {
            let _ = fs::remove_file(e.path());
        }
    }
    let _ = fs::write(&marker, b"");
    herdr::notify(
        &format!("{} is not signed in ({pane})", agent.kind.as_str()),
        &format!("Fix: {}", fix_for(agent.kind, pane)),
    );
}

/// `hacc doctor [--fix]`: every reason an agent could miss its account. Returns whether all is
/// well (after `--fix`).
pub fn doctor(fix: bool) -> bool {
    let mut problems = 0;
    let mut say = |ok: bool, text: String| {
        problems += usize::from(!ok);
        println!("{} {text}", if ok { "✓" } else { "⚠" });
    };

    match shell_problem() {
        Some(p) => say(false, p),
        None => say(true, "this shell gets the default account".into()),
    }
    for (file, n, shell) in path_hook_lines() {
        say(
            false,
            format!(
                "~/{file}:{n} finds hacc through PATH. A shell that starts without hacc on PATH skips the hook, \
                 and claude or codex there runs on the CLI login; herdr's server started over ssh starts panes \
                 like that. Write this instead:\n    {}",
                hook_line(shell)
            ),
        );
    }
    if let Some(s) = herdr_server() {
        if s.over_ssh {
            say(
                false,
                "herdr's server was started over ssh. Its panes get its short PATH and, on macOS, no Keychain. \
                 Start the server from the machine's own session to avoid both"
                    .into(),
            );
        }
        if !s.finds_hacc {
            say(
                false,
                "herdr's server PATH does not find hacc: in its panes a hook line that relies on PATH is skipped"
                    .into(),
            );
        }
    }
    if keychain_locked() {
        say(false, KEYCHAIN_LOCKED.into());
    }

    let entries = usage::entries();
    for e in &entries {
        let own = e.account.as_ref().filter(|a| !a.login);
        let who = format!("{} {}", e.kind.as_str(), e.name());
        if e.stale {
            say(
                false,
                format!("{who}: no longer the CLI's login. hacc login {}", e.selector()),
            );
            continue;
        }
        if login_readable(e.kind, own) {
            say(true, format!("{who}: signed in"));
        } else {
            say(false, format!("{who}: no login can be read here"));
        }
        if e.kind != Kind::Claude {
            continue;
        }
        let copies = claude::copies(own);
        let (Some(kc), Some(file)) = (copies.keychain, copies.file) else {
            continue;
        };
        let keychain_older = kc < file;
        let older = if keychain_older { "Keychain" } else { "file" };
        let twice = format!(
            "{who}: kept twice, in the Keychain ({}) and in a file ({}); the {older} copy is older. Claude reads \
             the Keychain copy whenever the Keychain is open, so the two drift apart",
            crate::ui::date(kc as u64),
            crate::ui::date(file as u64),
        );
        if !fix {
            say(false, format!("{twice}. hacc doctor --fix removes the older copy"));
            continue;
        }
        match claude::drop_copy(own, keychain_older) {
            Ok(()) => say(true, format!("{who}: removed the older {older} copy")),
            Err(why) => say(false, format!("{twice}. Could not remove it: {why}")),
        }
    }

    for pane in herdr::agent_panes() {
        let Some(agent) = herdr::pane_agent(&pane) else {
            continue;
        };
        if signed_out(&agent) {
            say(
                false,
                format!(
                    "pane {pane}: {} is not signed in. Fix: {}",
                    agent.kind.as_str(),
                    fix_for(agent.kind, &pane)
                ),
            );
        }
    }
    problems == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_invocations_that_start_an_agent_need_a_login() {
        let s = |kind, args: &[&str]| starts_session(kind, &args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        assert!(s(Kind::Claude, &[]));
        assert!(s(Kind::Claude, &["fix the bug"]));
        assert!(s(Kind::Claude, &["-p", "hi"]));
        assert!(s(Kind::Claude, &["--continue"]));
        assert!(!s(Kind::Claude, &["--version"]));
        assert!(!s(Kind::Claude, &["auth", "login"]));
        assert!(!s(Kind::Claude, &["mcp", "list"]));
        assert!(s(Kind::Codex, &["exec", "hi"]));
        assert!(s(Kind::Codex, &["resume", "--last"]));
        assert!(!s(Kind::Codex, &["login"]));
        assert!(!s(Kind::Codex, &["-h"]));
    }

    #[test]
    fn finds_hook_lines_that_need_path() {
        assert!(hook_line_uses_path(
            r#"command -v hacc >/dev/null && eval "$(hacc init zsh)""#
        ));
        assert!(hook_line_uses_path("eval \"$(hacc init bash)\""));
        assert!(!hook_line_uses_path(
            r#"[ -x "$HOME/.local/bin/hacc" ] && eval "$("$HOME/.local/bin/hacc" init zsh)""#
        ));
        assert!(!hook_line_uses_path("eval \"$(/opt/bin/hacc init zsh)\""));
        assert!(!hook_line_uses_path("# hacc init zsh was here once"));
        assert!(!hook_line_uses_path("export PATH=$HOME/.local/bin:$PATH"));
    }

    #[test]
    fn the_suggested_hook_line_passes_its_own_check() {
        assert!(!hook_line_uses_path(&hook_line("zsh")));
    }

    #[test]
    fn tells_herdr_server_from_its_other_processes() {
        assert!(is_herdr_server("/Users/me/.local/bin/herdr server"));
        assert!(!is_herdr_server("/Users/me/.local/bin/herdr remote-client-bridge"));
        assert!(!is_herdr_server("ssh host herdr server"));
    }
}
