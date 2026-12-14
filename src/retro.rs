//! An opt-in record of which account each agent start used and how usage reads went.
//! Off until `hacc retro on`; while off, a command only checks that the switch is absent.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::store::{self, Account, Kind, LOGIN};
use crate::usage::{self, Entry, Reading};
use crate::util::{die, now};

const CAP: u64 = 5 * 1024 * 1024;

fn switch() -> PathBuf {
    store::root().join("retro")
}

fn events() -> PathBuf {
    store::root().join("events.jsonl")
}

fn on() -> bool {
    switch().exists()
}

/// Appends one line. A failure to record never fails the command. The process umask keeps the
/// file private.
fn append(mut event: Value) {
    event["at"] = json!(now() as u64);
    let path = events();
    if fs::metadata(&path).is_ok_and(|m| m.len() > CAP)
        && let Ok(old) = fs::read(&path)
    {
        let half = &old[old.len() / 2..];
        let start = half.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
        let tmp = path.with_extension("jsonl.tmp");
        if fs::write(&tmp, &half[start..]).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
    if let Ok(mut f) = OpenOptions::new().append(true).create(true).open(&path) {
        let _ = f.write_all(format!("{event}\n").as_bytes());
    }
}

fn with_peak(mut event: Value, r: &Reading) -> Value {
    if let Some((window, pct)) = usage::peak(r) {
        event["window"] = json!(window);
        event["pct"] = json!(pct.round() as u64);
    }
    event
}

/// An agent start through `cmd` on `account` (None: the CLI's own login), with the fullest usage
/// window hacc last read for it. `result` is `ok`, `busy` or `failed`.
pub fn start(cmd: &str, kind: Kind, account: Option<&Account>, result: &str) {
    if !on() {
        return;
    }
    let entries = usage::entries();
    let reading = usage::entry_for(&entries, kind, account)
        .map(usage::cached)
        .unwrap_or_default();
    let name = account.map_or(LOGIN, |a| a.name.as_str());
    let event = json!({"cmd": cmd, "kind": kind.as_str(), "account": name, "result": result});
    append(with_peak(event, &reading));
}

/// A usage read that reached the provider.
pub fn read(e: &Entry, r: &Reading) {
    if !on() {
        return;
    }
    let event = json!({
        "cmd": "read", "kind": e.kind.as_str(), "account": e.selector(),
        "result": if r.error.is_none() { "ok" } else { "failed" },
    });
    append(with_peak(event, r));
}

fn load(since: Option<u64>, until: Option<u64>) -> Vec<Value> {
    let text = fs::read_to_string(events()).unwrap_or_default();
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| {
            let at = e["at"].as_u64().unwrap_or(0);
            since.is_none_or(|s| at >= s) && until.is_none_or(|u| at < u)
        })
        .collect()
}

#[derive(Default)]
struct Row {
    starts: u32,
    refused: u32,
    reads: u32,
    failed_reads: u32,
    first: Option<u64>,
    last: Option<u64>,
}

fn render(events: &[Value]) -> String {
    let mut rows: BTreeMap<(String, String), Row> = BTreeMap::new();
    for e in events {
        let text = |k: &str| e[k].as_str().unwrap_or("?").to_string();
        let row = rows.entry((text("kind"), text("account"))).or_default();
        let ok = e["result"] == "ok";
        if e["cmd"] == "read" {
            row.reads += 1;
            row.failed_reads += u32::from(!ok);
        } else {
            row.starts += u32::from(ok);
            row.refused += u32::from(!ok);
        }
        if let Some(pct) = e["pct"].as_u64() {
            row.first.get_or_insert(pct);
            row.last = Some(pct);
        }
    }
    let mut out = format!("{} event(s) recorded\n", events.len());
    if !rows.is_empty() {
        out += "  kind    account               starts  refused  reads  failed  fullest window\n";
    }
    for ((kind, account), r) in rows {
        let span = match (r.first, r.last) {
            (Some(a), Some(b)) if a != b => format!("{a}% -> {b}%"),
            (Some(a), _) => format!("{a}%"),
            _ => "?".into(),
        };
        out += &format!(
            "  {kind:<6}  {account:<20}  {:>6}  {:>7}  {:>5}  {:>6}  {span}\n",
            r.starts, r.refused, r.reads, r.failed_reads
        );
    }
    out
}

/// `hacc retro [on|off] [--since T] [--until T] [--json]`
pub fn cmd(args: &[String]) {
    let mut since = None;
    let mut until = None;
    let mut as_json = false;
    let mut action = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut time = || {
            it.next()
                .and_then(|t| t.parse::<u64>().ok())
                .unwrap_or_else(|| die("a Unix time is needed"))
        };
        match a.as_str() {
            "--json" => as_json = true,
            "--since" => since = Some(time()),
            "--until" => until = Some(time()),
            "on" | "off" if action.is_none() => action = Some(a == "on"),
            _ => die("usage: hacc retro [on|off] [--since T] [--until T] [--json]"),
        }
    }
    match action {
        Some(true) => {
            store::ensure_root();
            crate::util::write_private(&switch(), b"");
        }
        Some(false) => {
            let _ = fs::remove_file(switch());
        }
        None => {}
    }
    let on = on();
    let file = events().display().to_string();
    if action.is_some() {
        if as_json {
            println!("{}", json!({"on": on}));
        } else if on {
            println!("retro is on: hacc records agent starts and usage reads by account name in {file}");
        } else {
            println!("retro is off: hacc records nothing. Earlier records stay in {file}");
        }
        return;
    }
    let events = load(since, until);
    if as_json {
        println!("{}", json!({"on": on, "events": events}));
    } else if !on && events.is_empty() {
        println!("retro is off. hacc retro on turns it on for this machine.");
    } else {
        print!("hacc retro ({}): {}", if on { "on" } else { "off" }, render(&events));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_groups_by_account() {
        let events = [
            json!({"cmd": "env", "kind": "claude", "account": "work", "result": "ok", "pct": 12}),
            json!({"cmd": "switch", "kind": "claude", "account": "work", "result": "busy", "pct": 30}),
            json!({"cmd": "read", "kind": "claude", "account": "work", "result": "failed"}),
            json!({"cmd": "read", "kind": "codex", "account": "login", "result": "ok", "pct": 5}),
        ];
        let out = render(&events);
        assert!(out.starts_with("4 event(s) recorded\n"), "{out}");
        assert!(
            out.contains("  claude  work                       1        1      1       1  12% -> 30%\n"),
            "{out}"
        );
        assert!(
            out.contains("  codex   login                      0        0      1       0  5%\n"),
            "{out}"
        );
    }
}
