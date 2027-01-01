//! herdr integration: which account an agent pane runs on, sidebar labels, the tab-bar line,
//! and opening panes on an account.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use crate::health;
use crate::store::{self, Account, Kind};
use crate::usage::{self, Entry};
use crate::util::{die, run, sh_quote, sh_word, short_hostname, var};

pub const PLUGIN_ID: &str = "agent.hacc";

fn herdr() -> PathBuf {
    var("HERDR_BIN_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("herdr"))
}

pub fn herdr_json(args: &[&str]) -> Option<Value> {
    let (ok, out) = run(Command::new(herdr()).args(args), None);
    if !ok {
        return None;
    }
    serde_json::from_slice(&out).ok()
}

/// The environment a process started with (macOS `ps -E`, Linux /proc). Values only matter for
/// our two path variables; nothing here is printed or stored.
pub fn process_env_var(pid: u64, name: &str) -> Option<String> {
    if cfg!(target_os = "linux") {
        let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
        let prefix = format!("{name}=");
        return env
            .split(|&b| b == 0)
            .find_map(|kv| std::str::from_utf8(kv).ok()?.strip_prefix(&prefix).map(String::from));
    }
    let (ok, out) = run(
        Command::new("ps").args(["-E", "-ww", "-o", "command=", "-p", &pid.to_string()]),
        None,
    );
    if !ok {
        return None;
    }
    let line = String::from_utf8_lossy(&out);
    let marker = format!(" {name}=");
    let start = line.find(&marker)? + marker.len();
    // The next variable starts at " UPPER_CASE="; paths with spaces are cut there.
    let rest = &line[start..];
    let end = rest
        .match_indices(' ')
        .find(|(i, _)| {
            let next = &rest[i + 1..];
            next.split_once('=').is_some_and(|(k, _)| {
                !k.is_empty()
                    && k.chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            })
        })
        .map(|(i, _)| i)
        .unwrap_or(rest.trim_end().len());
    Some(rest[..end].to_string())
}

/// A Claude Code or Codex process in the foreground of a pane.
pub struct PaneAgent {
    pub kind: Kind,
    pub pid: u64,
    pub cwd: Option<String>,
    /// The account whose own store it runs on; None for the CLI's own login.
    pub store: Option<Account>,
    argv: Vec<String>,
}

impl PaneAgent {
    /// The flags that start a new agent with what this one, in `pane`, may do without asking
    /// right now. Claude Code's mode can change after it starts (shift+tab), and only its status
    /// line says so at once: the transcript records the mode with the next message.
    fn mode(&self, pane: &str) -> Vec<String> {
        let started = mode_args(self.kind, &self.argv);
        if self.kind != Kind::Claude {
            return started;
        }
        let screen = run(
            Command::new(herdr()).args(["pane", "read", pane, "--source", "visible", "--lines", "200"]),
            None,
        )
        .1;
        match claude_screen_mode(&String::from_utf8_lossy(&screen)) {
            Some(now) => claude_mode_args(&started, now),
            None => started,
        }
    }
}

/// The permission mode on Claude Code's status line, as a `--permission-mode` value.
fn claude_screen_mode(screen: &str) -> Option<&'static str> {
    const LABELS: [(&str, &str); 5] = [
        ("bypass permissions on", "bypassPermissions"),
        ("auto mode on", "auto"),
        ("manual mode on", "manual"),
        ("accept edits on", "acceptEdits"),
        ("plan mode on", "plan"),
    ];
    screen
        .lines()
        .rev()
        .map(str::trim_start)
        // The status line opens with a play or pause mark; conversation text does not.
        .filter(|l| l.starts_with(['\u{23f5}', '\u{23f8}']))
        .find_map(|l| {
            LABELS
                .iter()
                .find(|(label, _)| l.contains(label))
                .map(|(_, mode)| *mode)
        })
}

/// Flags that start Claude Code in mode `now`, with bypass still one shift+tab away when the
/// `started` flags allowed it.
fn claude_mode_args(started: &[String], now: &str) -> Vec<String> {
    let mut out = Vec::new();
    if started.iter().any(|a| a.contains("dangerously-skip-permissions")) {
        out.push("--allow-dangerously-skip-permissions".to_string());
    }
    out.extend(["--permission-mode".to_string(), now.to_string()]);
    out
}

/// The flags in `argv` that set how much `kind` may do without asking, values included.
fn mode_args(kind: Kind, argv: &[String]) -> Vec<String> {
    let (bare, valued): (&[&str], &[&str]) = match kind {
        Kind::Claude => (
            &["--dangerously-skip-permissions", "--allow-dangerously-skip-permissions"],
            &["--permission-mode"],
        ),
        Kind::Codex => (
            &[
                "--dangerously-bypass-approvals-and-sandbox",
                "--yolo",
                "--dangerously-bypass-hook-trust",
            ],
            &["--ask-for-approval", "-a", "--sandbox", "-s"],
        ),
    };
    let mut out = Vec::new();
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        let flag = arg.split_once('=').map_or(arg.as_str(), |(f, _)| f);
        if bare.contains(&arg.as_str()) || (valued.contains(&flag) && flag != arg) {
            out.push(arg.clone());
        } else if valued.contains(&arg.as_str()) {
            out.push(arg.clone());
            out.extend(args.next().cloned());
        }
    }
    out
}

pub fn pane_agent(pane: &str) -> Option<PaneAgent> {
    let info = herdr_json(&["pane", "process-info", "--pane", pane])?;
    let procs = info["result"]["process_info"]["foreground_processes"].as_array()?;
    for p in procs {
        let base = |k: &str| {
            p[k].as_str()
                .unwrap_or_default()
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_string()
        };
        let kind = match (base("name").as_str(), base("argv0").as_str()) {
            ("claude" | "claude.exe", _) | (_, "claude") => Kind::Claude,
            ("codex", _) | (_, "codex") => Kind::Codex,
            _ => continue,
        };
        let pid = p["pid"].as_u64()?;
        let store = process_env_var(pid, kind.store_var()).and_then(|d| store::by_store_dir(&d));
        return Some(PaneAgent {
            kind,
            pid,
            cwd: p["cwd"].as_str().map(String::from),
            store,
            argv: p["argv"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default(),
        });
    }
    None
}

/// The agent kind running in `pane` and its account (None: the CLI's own login).
pub fn pane_account(pane: &str) -> Option<(Kind, Option<Account>)> {
    pane_agent(pane).map(|a| (a.kind, a.store))
}

/// Warn at these percentages of the fullest usage window.
const WARN: f64 = 80.0;
const CRIT: f64 = 95.0;

/// Sets the pane's sidebar tokens: `$hacc_host`, `$hacc_kind` and `$hacc_account` always,
/// `$hacc_problem` when its agent is not signed in (its account then reads `⚠ …`),
/// and `$hacc_warn` (80%+) or `$hacc_crit` (95%+) only near a limit, so a config can color them.
fn label_pane(pane: &str, e: &Entry, reading: &usage::Reading, signed_out: bool) {
    let mut args: Vec<String> = ["pane", "report-metadata", pane, "--source", PLUGIN_ID]
        .iter()
        .map(|s| s.to_string())
        .collect();
    // The machine this hacc runs on: herdr's own `machine` token says `Local` for the client's.
    match short_hostname() {
        Some(host) => args.extend(["--token".into(), format!("hacc_host={host}")]),
        None => args.extend(["--clear-token".into(), "hacc_host".into()]),
    }
    // The kind too: herdr's own `agent` token shows a named agent's name instead.
    args.extend([
        "--token".into(),
        format!("hacc_kind={}", e.kind.as_str()),
        "--token".into(),
        if signed_out {
            format!("hacc_account=⚠ {}", e.name())
        } else {
            format!("hacc_account={}", e.name())
        },
    ]);
    if signed_out {
        args.extend(["--token".into(), format!("hacc_problem={}", health::NOT_SIGNED_IN)]);
    } else {
        args.extend(["--clear-token".into(), "hacc_problem".into()]);
    }
    let peak = usage::peak(reading).filter(|(_, p)| *p >= WARN);
    for (token, hit) in [
        ("hacc_warn", peak.as_ref().filter(|(_, p)| *p < CRIT)),
        ("hacc_crit", peak.as_ref().filter(|(_, p)| *p >= CRIT)),
    ] {
        match hit {
            Some((label, p)) => args.extend(["--token".into(), format!("{token}={label} {p:.0}%")]),
            None => args.extend(["--clear-token".into(), token.into()]),
        }
    }
    let _ = run(Command::new(herdr()).args(&args), None);
}

/// Labels the agent in `pane` and returns it with whether it is not signed in.
fn label(pane: &str, entries: &[Entry]) -> Option<(PaneAgent, bool)> {
    let agent = pane_agent(pane)?;
    let signed_out = health::signed_out(&agent);
    match usage::entry_for(entries, agent.kind, agent.store.as_ref()) {
        Some(e) => label_pane(pane, e, &usage::cached(e), signed_out),
        // The CLI's own login, whose owner hacc cannot tell: `○ ?`, not a name it once had.
        None if agent.store.is_none() => {
            let unknown = Entry {
                kind: agent.kind,
                account: None,
                email: None,
                plan: None,
                is_login: true,
                stale: false,
            };
            label_pane(pane, &unknown, &usage::Reading::default(), signed_out);
        }
        None => {}
    }
    Some((agent, signed_out))
}

/// A notification in herdr.
pub fn notify(title: &str, body: &str) {
    let _ = run(
        Command::new(herdr()).args(["notification", "show", title, "--body", body]),
        None,
    );
}

/// `hacc _hook`: herdr calls this when an agent appears in a pane or changes state.
pub fn hook() {
    let ev: Value = var("HERDR_PLUGIN_EVENT_JSON")
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let data = &ev["data"];
    let Some(pane) = data["pane_id"].as_str() else { return };
    if data["agent"].as_str().is_some_and(|a| Kind::parse(a).is_none()) {
        return;
    }
    let entries = usage::entries();
    if let Some((agent, true)) = label(pane, &entries) {
        health::tell_signed_out(pane, &agent, data["agent_status"].as_str());
    }
    // A turn just ended: usage moved, so read it again if it is due (in the background).
    if matches!(data["agent_status"].as_str(), Some("idle" | "done") | None) {
        usage::refresh_in_background(&entries);
    }
}

/// Agent panes running Claude Code or Codex.
pub fn agent_panes() -> Vec<String> {
    let Some(list) = herdr_json(&["pane", "list"]) else {
        return vec![];
    };
    list["result"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["agent"].as_str().and_then(Kind::parse).is_some())
        .filter_map(|p| p["pane_id"].as_str().map(String::from))
        .collect()
}

/// Labels every agent pane already open. The hook only reaches a pane when its agent appears or
/// changes state, so a changed name (adopt, rename, rm) is written here.
pub fn relabel(entries: &[Entry]) {
    for pane in agent_panes() {
        let _ = label(&pane, entries);
    }
}

/// `hacc _sweep`: herdr runs it at startup.
pub fn sweep() {
    let entries = usage::entries();
    relabel(&entries);
    usage::refresh_in_background(&entries);
}

/// How many agent panes run on each entry, by entry key.
pub fn pane_counts(entries: &[Entry]) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for pane in agent_panes() {
        if let Some((kind, store)) = pane_account(&pane)
            && let Some(e) = usage::entry_for(entries, kind, store.as_ref())
        {
            *counts.entry(e.key()).or_insert(0) += 1;
        }
    }
    counts
}

/// `hacc bar`: from the cache, one line for herdr's tab bar, Orca style: each account's fullest limit and when
/// it resets. `[claude] me 12% 2d 20h · work fable 81% 4d 3h  [codex] me 55% 36m`: a limit is
/// named only when it is not the 5-hour or weekly one. `icons` puts the Nerd Font logos of Claude
/// and OpenAI where `[claude]` and `[codex]` would be.
pub fn bar(icons: bool) {
    let entries = usage::entries();
    let mut groups = Vec::new();
    for kind in Kind::ALL {
        let items: Vec<String> = entries
            .iter()
            .filter(|e| e.kind == kind && !e.stale)
            .map(|e| {
                let r = usage::cached(e);
                let fullest = r
                    .windows
                    .iter()
                    .filter_map(|w| Some((w, w.percent?)))
                    .max_by(|a, b| a.1.total_cmp(&b.1));
                match fullest {
                    Some((w, pct)) => {
                        let reset = w.resets_at.map(|t| format!(" {}", usage::until(t))).unwrap_or_default();
                        let which = if matches!(w.label.as_str(), "5h" | "wk") {
                            String::new()
                        } else {
                            format!("{} ", w.label)
                        };
                        format!("{} {which}{pct:.0}%{reset}", e.name())
                    }
                    None => format!("{} ?", e.name()),
                }
            })
            .collect();
        if !items.is_empty() {
            // A Nerd Font logo is drawn up to two cells wide over the cell after it, so it gets
            // two spaces to keep a gap before the first name.
            let head = match (icons, kind) {
                (true, Kind::Claude) => "\u{ec82} ".to_string(),
                (true, Kind::Codex) => "\u{ec81} ".to_string(),
                (false, _) => format!("[{}]", kind.as_str()),
            };
            groups.push(format!("{head} {}", items.join(" · ")));
        }
    }
    println!("{}", groups.join("  "));
    // herdr runs this line on a timer with a timeout: never wait for the network here.
    usage::refresh_in_background(&entries);
}

/// `hacc _open`: the action behind a keybinding; opens the accounts popup.
pub fn open_popup() {
    let target = var("HERDR_PLUGIN_CONTEXT_JSON")
        .and_then(|c| serde_json::from_str::<Value>(&c).ok())
        .and_then(|ctx| ctx["focused_pane_id"].as_str().map(String::from))
        .or_else(|| var("HERDR_ACTIVE_PANE_ID"))
        .or_else(|| var("HERDR_PANE_ID"));
    let mut cmd = Command::new(herdr());
    cmd.args([
        "plugin",
        "pane",
        "open",
        "--plugin",
        PLUGIN_ID,
        "--entrypoint",
        "accounts",
    ]);
    if let Some(t) = target {
        cmd.args(["--env", &format!("HACC_TARGET_PANE={t}")]);
    }
    let _ = cmd.status();
}

/// `hacc pane`: a new pane to the right of `beside` on `kind`'s account `account` (None: the
/// CLI's own login), continuing the latest conversation in the same directory.
pub fn open_on(kind: Kind, account: Option<&Account>, beside: Option<&str>) {
    let beside = beside
        .map(String::from)
        .or_else(|| var("HERDR_PANE_ID"))
        .unwrap_or_else(|| die("not inside herdr (HERDR_PANE_ID unset)"));
    let cwd = herdr_json(&["pane", "process-info", "--pane", &beside])
        .and_then(|v| {
            v["result"]["process_info"]["foreground_processes"][0]["cwd"]
                .as_str()
                .map(String::from)
        })
        .or_else(|| std::env::current_dir().ok().map(|p| p.display().to_string()))
        .unwrap_or_else(|| ".".into());
    let selector = account.map(|a| a.name.as_str()).unwrap_or(store::LOGIN);
    let pick = format!("{}={selector}", kind.pane_var());
    let mut args: Vec<String> = [
        "pane",
        "split",
        &beside,
        "--direction",
        "right",
        "--cwd",
        &cwd,
        "--env",
        &pick,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // The store variable makes it work even in shells without the hacc hook.
    if let Some(dir) = account.and_then(Account::own_store) {
        args.extend(["--env".into(), format!("{}={}", kind.store_var(), dir.display())]);
    }
    let split = herdr_json(&args.iter().map(String::as_str).collect::<Vec<_>>())
        .unwrap_or_else(|| die("herdr pane split failed"));
    let Some(new) = split["result"]["pane"]["pane_id"].as_str() else {
        die("herdr pane split returned no pane")
    };
    // The new pane's agent may do what the one it was opened from may do.
    let mode: String = pane_agent(&beside)
        .filter(|a| a.kind == kind)
        .map(|a| a.mode(&beside).iter().map(|m| format!(" {}", sh_word(m))).collect())
        .unwrap_or_default();
    let program = match kind {
        Kind::Claude => format!(
            "sh -c {}",
            sh_quote(&format!("claude{mode} --continue || claude{mode}"))
        ),
        Kind::Codex => {
            let exe = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "hacc".into());
            format!(
                "sh -c {}",
                sh_quote(&format!("{} resume codex{mode} || codex{mode}", sh_quote(&exe)))
            )
        }
    };
    if !pane_run(new, &launch(kind, account, &program)) {
        die(format!("could not start {} in {new}", kind.as_str()));
    }
    crate::retro::start("pane", kind, account, "ok");
    println!("{new}: {} on {selector}", kind.as_str());
}

/// The shell command that starts `program` on `account` (None: the CLI's own login) whatever the
/// shell inherited.
fn launch(kind: Kind, account: Option<&Account>, program: &str) -> String {
    let (clear, set) = store::process_env(kind, account);
    let mut cmd = "env".to_string();
    for v in clear {
        cmd += &format!(" -u {v}");
    }
    for (k, v) in set {
        cmd += &format!(" {k}={}", sh_quote(&v));
    }
    format!("{cmd} {program}")
}

fn pane_run(pane: &str, command: &str) -> bool {
    run(Command::new(herdr()).args(["pane", "run", pane, command]), None).0
}

/// Why `switch_pane` did not switch.
pub enum SwitchError {
    /// The agent is mid-turn or waiting on a dialog; switching would stop that work.
    Busy(String),
    Failed(String),
}

fn alive(pid: u64) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// Restarts the agent in `pane` on `account` (None: the CLI's own login) and continues the same
/// conversation. Refuses while the agent is working or blocked unless `force`.
pub fn switch_pane(pane: &str, kind: Kind, account: Option<&Account>, force: bool) -> Result<String, SwitchError> {
    let switched = restart_on(pane, kind, account, force);
    let result = match &switched {
        Ok(_) => "ok",
        Err(SwitchError::Busy(_)) => "busy",
        Err(SwitchError::Failed(_)) => "failed",
    };
    crate::retro::start("switch", kind, account, result);
    switched
}

fn restart_on(pane: &str, kind: Kind, account: Option<&Account>, force: bool) -> Result<String, SwitchError> {
    use SwitchError::*;
    let agent = pane_agent(pane).ok_or_else(|| Failed(format!("no claude or codex is running in {pane}")))?;
    if agent.kind != kind {
        return Err(Failed(format!(
            "{pane} runs {}, not {}",
            agent.kind.as_str(),
            kind.as_str()
        )));
    }
    let status = herdr_json(&["pane", "get", pane])
        .and_then(|v| v["result"]["pane"]["agent_status"].as_str().map(String::from))
        .unwrap_or_default();
    if !force && matches!(status.as_str(), "working" | "blocked") {
        return Err(Busy(status));
    }
    let claude_session = (kind == Kind::Claude).then(|| crate::claude::session_of(agent.pid));
    let mode = agent.mode(pane);

    // Quit the agent the way a person would: ctrl+c until it exits.
    for _ in 0..3 {
        if !alive(agent.pid) {
            break;
        }
        for _ in 0..2 {
            let _ = run(Command::new(herdr()).args(["pane", "send-keys", pane, "ctrl+c"]), None);
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        for _ in 0..20 {
            if !alive(agent.pid) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    }
    if alive(agent.pid) {
        return Err(Failed(format!(
            "the agent in {pane} did not quit; quit it yourself and try again"
        )));
    }
    std::thread::sleep(std::time::Duration::from_millis(300));

    let session = match kind {
        Kind::Claude => match claude_session {
            Some(crate::claude::Session::Saved(id)) => format!("--resume {id}"),
            Some(crate::claude::Session::Empty) => String::new(),
            _ => "--continue".into(),
        },
        Kind::Codex => {
            // Codex prints `codex resume <id>` when it exits.
            let printed = run(
                Command::new(herdr()).args(["pane", "read", pane, "--source", "recent-unwrapped", "--lines", "60"]),
                None,
            )
            .1;
            let text = String::from_utf8_lossy(&printed);
            let id = text
                .rfind("codex resume ")
                .map(|at| &text[at + "codex resume ".len()..])
                .map(|rest| {
                    rest.chars()
                        .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
                        .collect::<String>()
                })
                .filter(|id| id.len() >= 32)
                .or_else(|| {
                    agent
                        .cwd
                        .as_deref()
                        .and_then(|c| crate::codex::latest_session(std::path::Path::new(c)))
                });
            match id {
                Some(id) => format!("resume {id}"),
                None => "resume --last".into(),
            }
        }
    };
    // The mode flags go where they were typed: right after the program, before any subcommand.
    let resume = std::iter::once(kind.as_str().to_string())
        .chain(mode.iter().map(|a| sh_word(a)))
        .chain(Some(session).filter(|s| !s.is_empty()))
        .collect::<Vec<_>>()
        .join(" ");
    let selector = account.map(|a| a.name.as_str()).unwrap_or(store::LOGIN);
    if !pane_run(pane, &launch(kind, account, &resume)) {
        return Err(Failed(format!(
            "the agent quit, but {pane} would not take the restart command"
        )));
    }
    Ok(format!("{pane}: {} restarted on {selector}", kind.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(kind: Kind, argv: &[&str]) -> Vec<String> {
        mode_args(kind, &argv.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn mode_args_keeps_only_the_permission_flags() {
        assert_eq!(
            mode(
                Kind::Claude,
                &[
                    "claude",
                    "--model",
                    "opus",
                    "--dangerously-skip-permissions",
                    "--resume",
                    "abc",
                    "fix it"
                ]
            ),
            ["--dangerously-skip-permissions"]
        );
        assert_eq!(
            mode(Kind::Claude, &["claude", "--permission-mode", "plan", "-c"]),
            ["--permission-mode", "plan"]
        );
        assert_eq!(
            mode(
                Kind::Codex,
                &[
                    "codex",
                    "--dangerously-bypass-hook-trust",
                    "-s",
                    "workspace-write",
                    "--ask-for-approval=never",
                    "resume",
                    "abc"
                ]
            ),
            [
                "--dangerously-bypass-hook-trust",
                "-s",
                "workspace-write",
                "--ask-for-approval=never"
            ]
        );
        assert!(mode(Kind::Codex, &["codex", "resume", "--last"]).is_empty());
        assert_eq!(mode(Kind::Codex, &["codex", "--yolo"]), ["--yolo"]);
    }

    #[test]
    fn claude_mode_comes_from_the_status_line() {
        let screen = "  \u{23f5}\u{23f5} bypass permissions on, I said\n> auto mode on\n\n  \u{23f8} manual mode on \u{b7} 3 agents\n";
        assert_eq!(claude_screen_mode(screen), Some("manual"));
        assert_eq!(claude_screen_mode("> plan mode on\n  ? for shortcuts\n"), None);
        assert_eq!(
            claude_mode_args(&["--dangerously-skip-permissions".into()], "auto"),
            ["--allow-dangerously-skip-permissions", "--permission-mode", "auto"]
        );
        assert_eq!(claude_mode_args(&[], "plan"), ["--permission-mode", "plan"]);
    }
}
