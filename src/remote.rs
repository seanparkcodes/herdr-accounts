//! The accounts of the other machines herdr knows (`herdr machine list`), read and changed by
//! running their own hacc over ssh. Logins are never copied between machines: an account is
//! signed in on each machine, with the browser of the machine the person is at.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::pty;
use crate::store::{Account, Kind};
use crate::usage::{Entry, Reading, Window};
use crate::util::{run, sh_quote};

#[derive(Clone, Debug)]
pub struct Machine {
    pub label: String,
    target: String,
}

/// The saved machines that are switched on. None when this box is itself being looked at from
/// another machine: the person's browser is not here, so there is nothing to relay to.
pub fn machines() -> Vec<Machine> {
    if pty::person_is_away() {
        return Vec::new();
    }
    let list = crate::herdr::herdr_json(&["machine", "list", "--json"]);
    let Some(list) = list.as_ref().and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter(|m| m["enabled"].as_bool() != Some(false))
        .filter_map(|m| {
            Some(Machine {
                label: m["label"].as_str()?.to_string(),
                target: m["target"].as_str()?.to_string(),
            })
        })
        .collect()
}

pub fn find(label: &str) -> Option<Machine> {
    machines().into_iter().find(|m| m.label == label)
}

/// `hacc ARGS` on the machine. `~/.local/bin` is where the plugin links hacc, and a shell that
/// ssh starts for one command often has no such PATH.
fn hacc(m: &Machine, args: &[&str]) -> Command {
    let words: Vec<String> = args.iter().map(|a| sh_quote(a)).collect();
    // HACC_REMOTE_BIN: a build under test, in place of the installed one.
    let bin = crate::util::var("HACC_REMOTE_BIN").unwrap_or_else(|| "hacc".into());
    let script = format!(
        "PATH=\"$HOME/.local/bin:$PATH\" {}=1 exec {} {}",
        pty::RELAY_VAR,
        sh_quote(&bin),
        words.join(" ")
    );
    let mut c = Command::new("ssh");
    c.args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=4", &m.target, "--"])
        .arg(format!("sh -c {}", sh_quote(&script)));
    c
}

/// Runs a short command there; Err carries what it said when it failed.
pub fn command(m: &Machine, args: &[&str]) -> Result<String, String> {
    let mut c = hacc(m, args);
    let out = c.stdin(Stdio::null()).output().map_err(|e| format!("ssh: {e}"))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if out.status.success() {
        return Ok(text(&out.stdout));
    }
    let said = text(&out.stderr);
    Err(said.lines().last().unwrap_or("no answer").to_string())
}

/// The machine's accounts with their usage, as its `hacc usage --json` gives them.
pub fn rows(m: &Machine, refresh: bool) -> Result<Vec<Row>, String> {
    let mut args = vec!["usage", "--json"];
    if refresh {
        args.push("--refresh");
    }
    let (ok, out) = run(hacc(m, &args).stderr(Stdio::null()), None);
    let list: Option<Value> = serde_json::from_slice(&out).ok().filter(|_| ok);
    let Some(list) = list.as_ref().and_then(Value::as_array) else {
        return Err("no answer (is hacc installed there?)".into());
    };
    Ok(list.iter().filter_map(|v| row(m, v)).collect())
}

#[derive(Clone)]
pub struct Row {
    pub entry: Entry,
    pub reading: Reading,
    pub default: bool,
}

fn row(m: &Machine, v: &Value) -> Option<Row> {
    let kind = Kind::parse(v["kind"].as_str()?)?;
    let name = v["name"].as_str()?;
    let text = |k: &str| v[k].as_str().map(String::from);
    // An older hacc there says less: a row called `login` is the CLI's own unnamed login.
    let named = v["named"].as_bool().unwrap_or(name != crate::store::LOGIN);
    let account = named.then(|| Account {
        id: format!("{}/{}/{name}", m.label, kind.as_str()),
        kind,
        name: name.to_string(),
        email: text("email"),
        org: text("org"),
        plan: text("plan"),
        login: v["adopted"].as_bool().unwrap_or(false),
        added_at: v["added_at"].as_u64(),
    });
    let windows = v["windows"].as_array().map(|a| {
        a.iter()
            .map(|w| Window {
                label: w["label"].as_str().unwrap_or("?").into(),
                percent: w["percent"].as_f64(),
                resets_at: w["resets_at"].as_f64(),
            })
            .collect()
    });
    Some(Row {
        entry: Entry {
            kind,
            account,
            email: text("email"),
            plan: text("plan"),
            is_login: v["is_login"].as_bool().unwrap_or(!named),
            stale: v["stale"].as_bool().unwrap_or(false),
        },
        reading: Reading {
            read_at: v["read_at"].as_f64(),
            windows: windows.unwrap_or_default(),
            error: text("error"),
            resets_left: v["resets_left"].as_u64(),
            ..Reading::default()
        },
        default: v["default"].as_bool().unwrap_or(false),
    })
}

/// Runs a login (`add …` or `login …`) on the machine, with this machine's browser. Its hacc
/// prints the sign-in URL on a line of its own; what the person types here goes to it.
pub fn login(m: &Machine, args: &[&str]) -> bool {
    let mut c = hacc(m, args);
    c.stdin(Stdio::inherit()).stdout(Stdio::piped());
    // Ctrl-C ends the ssh, and with it the login there; this process lives to say so.
    let before = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
    unsafe {
        c.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    let child = c.spawn();
    let ok = match child {
        Err(e) => {
            println!("hacc: ssh: {e}");
            false
        }
        Ok(mut child) => {
            let mut out = std::io::stdout();
            for line in BufReader::new(child.stdout.take().unwrap()).lines() {
                let Ok(line) = line else { break };
                match line.strip_prefix(pty::RELAY_URL) {
                    Some(url) => {
                        pty::copy(&mut out, url);
                        let said = if pty::open_browser(url) {
                            "Your browser opened the sign-in page. Its URL is on your clipboard too."
                        } else {
                            "The sign-in URL is on your clipboard. Paste it into your browser."
                        };
                        let _ = writeln!(out, "{said}");
                    }
                    None => {
                        let _ = writeln!(out, "{line}");
                    }
                }
                let _ = out.flush();
            }
            child.wait().is_ok_and(|s| s.success())
        }
    };
    unsafe { libc::signal(libc::SIGINT, before) };
    ok
}
