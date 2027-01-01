//! `hacc ui`: the accounts box herdr opens as a popup. Plain ANSI on a raw terminal.

use std::io::{Read, Write};

use crate::health;
use crate::herdr;
use crate::remote::{self, Machine};
use crate::store::{self, Kind};
use crate::usage::{self, Entry, Reading};
use crate::util::var;

struct Term {
    saved: libc::termios,
}

impl Term {
    fn raw() -> Option<Term> {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(0, &mut t) } != 0 {
            return None;
        }
        let saved = t;
        unsafe { libc::cfmakeraw(&mut t) };
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
        print!("\x1b[?1049h\x1b[?25l");
        Some(Term { saved })
    }

    fn restore(&self) {
        print!("\x1b[?25h\x1b[?1049l");
        let _ = std::io::stdout().flush();
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.saved) };
    }
}

fn size() -> (usize, usize) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 {
        (ws.ws_col as usize, ws.ws_row as usize)
    } else {
        (96, 24)
    }
}

fn key() -> Vec<u8> {
    let mut b = [0u8; 8];
    let n = std::io::stdin().read(&mut b).unwrap_or(0);
    b[..n].to_vec()
}

fn bar(p: Option<f64>, width: usize) -> String {
    let Some(p) = p else {
        return format!("{:width$}", "", width = width + 5);
    };
    let filled = ((p / 100.0) * width as f64).round().clamp(0.0, width as f64) as usize;
    let color = if p >= 95.0 {
        "31"
    } else if p >= 80.0 {
        "33"
    } else {
        "32"
    };
    format!(
        "\x1b[{color}m{}\x1b[2m{}\x1b[0m {:>3.0}%",
        "█".repeat(filled),
        "░".repeat(width - filled),
        p
    )
}

fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        format!("{s:n$}")
    } else {
        format!("{}…", s.chars().take(n - 1).collect::<String>())
    }
}

/// One account on one machine. `machine` is None for this machine, else an index into the
/// machines.
#[derive(Clone)]
struct Row {
    machine: Option<usize>,
    e: Entry,
    r: Reading,
    default: bool,
}

impl Row {
    fn signed_out(&self) -> bool {
        self.e.stale || self.r.error.as_deref() == Some(usage::SIGNED_OUT)
    }

    /// What tells two accounts with one email apart: the organization (Claude) or plan (Codex).
    fn detail(&self) -> Option<&str> {
        match self.e.kind {
            Kind::Claude => self.e.account.as_ref().and_then(|a| a.org.as_deref()),
            Kind::Codex => self.e.plan.as_deref(),
        }
    }

    /// Whether the two are one account, signed in on two machines or twice on one.
    fn same_account(&self, other: &Row) -> bool {
        let same_mail = match (&self.e.email, &other.e.email) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => false,
        };
        let same_detail = match (self.detail(), other.detail()) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        self.e.kind == other.e.kind && same_mail && same_detail
    }
}

/// What the box shows: every account once, or one machine's accounts.
#[derive(Clone, Copy, PartialEq)]
enum View {
    All,
    Machine(Option<usize>),
}

struct State {
    rows: Vec<Row>,
    /// This machine's name, and the other machines herdr knows with what each last answered.
    host: String,
    machines: Vec<Machine>,
    remote: Vec<Result<Vec<remote::Row>, String>>,
    /// The tabs, and the one in front. One machine alone has a single view and no tabs.
    views: Vec<View>,
    tab: usize,
    at: usize,
    note: String,
    target: Option<String>,
    target_entry: Option<String>,
    panes: std::collections::HashMap<String, usize>,
    /// What is wrong here, shown under the title until it is fixed.
    warnings: Vec<String>,
}

/// "Dec 4" in local time.
pub fn date(secs: u64) -> String {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    const M: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!("{} {}", M[tm.tm_mon.clamp(0, 11) as usize], tm.tm_mday)
}

fn usage_lines(r: &Reading, out: &mut Vec<String>) {
    if r.windows.is_empty() {
        out.push(format!(
            "       \x1b[2m{}\x1b[0m",
            r.error.as_deref().unwrap_or("no usage yet")
        ));
    }
    for x in &r.windows {
        let label = match x.label.as_str() {
            "5h" => "5-hour",
            "wk" => "weekly",
            other => other,
        };
        let reset = x
            .resets_at
            .map(|t| format!("\x1b[2mresets in\x1b[0m {}", usage::until(t)))
            .unwrap_or_default();
        out.push(format!("       {:8} {}   {reset}", label, bar(x.percent, 16)));
    }
}

/// The first line of an account: pointer, name, tags, and `right` against the right edge.
fn head_line(selected: bool, name: &str, tags: &str, right: &str, w: usize) -> String {
    let pointer = if selected { "\x1b[1;36m▸\x1b[0m" } else { " " };
    let shown = if selected {
        format!("\x1b[1;4m{name}\x1b[0m")
    } else {
        format!("\x1b[1m{name}\x1b[0m")
    };
    let left_len = 4 + name.chars().count() + strip(tags).chars().count();
    let right_len = strip(right).chars().count();
    format!(
        " {pointer}  {shown}{tags}{:pad$}{right}",
        "",
        pad = w.saturating_sub(left_len + right_len + 2).max(2)
    )
}

fn facts_line(facts: &[String], w: usize) -> String {
    format!(
        "     \x1b[2m{}\x1b[0m",
        cut(&facts.join(" · "), w.saturating_sub(6)).trim_end()
    )
}

/// ` K label  K label`: the key help, wrapped to the box.
fn key_help(keys: &[(&str, &str)], w: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut len = 0;
    for (k, label) in keys {
        let add = 3 + k.chars().count() + label.chars().count();
        if len > 0 && len + add > w {
            lines.push(String::new());
            len = 0;
        }
        let line = lines.last_mut().unwrap();
        *line += &format!(
            "{}\x1b[1m{k}\x1b[0m\x1b[2m {label}\x1b[0m",
            if len == 0 { " " } else { "  " }
        );
        len += add;
    }
    lines
}

impl State {
    fn load(&mut self) {
        self.rows = usage::entries()
            .into_iter()
            .map(|e| Row {
                machine: None,
                r: usage::cached(&e),
                default: e.is_default(),
                e,
            })
            .collect();
        let entries: Vec<Entry> = self.rows.iter().map(|row| row.e.clone()).collect();
        self.merge_remote();
        self.target_entry = self
            .target
            .as_deref()
            .and_then(herdr::pane_account)
            .and_then(|(k, a)| usage::entry_for(&entries, k, a.as_ref()).map(Entry::key));
        self.panes = herdr::pane_counts(&entries);
        self.warnings.clear();
        if let Some(agent) = self.target.as_deref().and_then(herdr::pane_agent)
            && health::signed_out(&agent)
        {
            self.warnings.push(format!(
                "⚠ {} in this pane is not signed in. Select an account and press s",
                agent.kind.as_str()
            ));
        }
        if health::keychain_locked() {
            self.warnings
                .push("⚠ the macOS Keychain is locked for this session (hacc doctor tells more)".into());
        }
    }

    /// Puts what the other machines last answered after this machine's rows.
    fn merge_remote(&mut self) {
        self.rows.retain(|row| row.machine.is_none());
        for (i, answer) in self.remote.iter().enumerate() {
            for row in answer.iter().flatten() {
                self.rows.push(Row {
                    machine: Some(i),
                    e: row.entry.clone(),
                    r: row.reading.clone(),
                    default: row.default,
                });
            }
        }
        self.at = self.at.min(self.items().len().saturating_sub(1));
    }

    fn read_machine(&mut self, i: usize, refresh: bool) {
        self.remote[i] = remote::rows(&self.machines[i], refresh);
        self.merge_remote();
    }

    fn view(&self) -> View {
        self.views[self.tab]
    }

    fn places(&self) -> Vec<Option<usize>> {
        std::iter::once(None)
            .chain((0..self.machines.len()).map(Some))
            .collect()
    }

    fn place(&self, machine: Option<usize>) -> &str {
        machine.map_or(self.host.as_str(), |i| self.machines[i].label.as_str())
    }

    /// The accounts of the view in front, each as the rows (indexes) that make it up: one row
    /// in a machine's view, one per sign-in in the view of all machines.
    fn items(&self) -> Vec<Vec<usize>> {
        let mut items: Vec<Vec<usize>> = Vec::new();
        for kind in Kind::ALL {
            for (i, row) in self.rows.iter().enumerate().filter(|(_, r)| r.e.kind == kind) {
                match self.view() {
                    View::Machine(m) if row.machine == m => items.push(vec![i]),
                    View::Machine(_) => {}
                    View::All => {
                        let twin = items
                            .iter()
                            .position(|g| g.iter().all(|&j| self.rows[j].same_account(row)));
                        match twin {
                            Some(g) => items[g].push(i),
                            None => items.push(vec![i]),
                        }
                    }
                }
            }
        }
        items
    }

    fn selected(&self) -> Option<Vec<usize>> {
        self.items().into_iter().nth(self.at)
    }

    /// The account's row on a machine; a named account before a bare CLI login of the same.
    fn member(&self, item: &[usize], place: Option<usize>) -> Option<&Row> {
        let mut on = item.iter().map(|&i| &self.rows[i]).filter(|r| r.machine == place);
        let first = on.next()?;
        if first.e.account.is_some() {
            return Some(first);
        }
        on.find(|r| r.e.account.is_some()).or(Some(first))
    }

    /// One row per machine the account is on.
    fn members(&self, item: &[usize]) -> Vec<Row> {
        self.places()
            .into_iter()
            .filter_map(|p| self.member(item, p).cloned())
            .collect()
    }

    /// What is going on with an account on its machine, for the right-hand column.
    fn status(&self, row: &Row) -> String {
        let (e, r) = (&row.e, &row.r);
        if e.stale {
            return "\x1b[33mnot the CLI's login now\x1b[0m".into();
        }
        if r.error.as_deref() == Some(usage::SIGNED_OUT) {
            return "\x1b[31msigned out · l to sign in\x1b[0m".into();
        }
        if r.read_at.is_none() && r.error.is_none() {
            return "\x1b[2mnot checked\x1b[0m".into();
        }
        // The last read failed but older numbers are shown: say how old. An idle account is not
        // a failure, so it gets no warning.
        let old = match (r.error.as_deref(), r.read_at, r.windows.is_empty()) {
            (Some(usage::IDLE), Some(t), false) => format!("\x1b[2midle · {}\x1b[0m · ", usage::ago(t)),
            (Some(_), Some(t), false) => format!("\x1b[33m⚠ {}\x1b[0m · ", usage::ago(t)),
            _ => String::new(),
        };
        if row.machine.is_some() {
            // Panes on another machine are not counted from here.
            return old.trim_end_matches(" · ").to_string();
        }
        match self.panes.get(&e.key()) {
            Some(n) => format!("{old}{n} pane{}", if *n == 1 { "" } else { "s" }),
            None => format!("{old}\x1b[2mno panes\x1b[0m"),
        }
    }

    /// An account in a machine's view.
    fn row_block(&self, row: &Row, selected: bool, w: usize, out: &mut Vec<String>) {
        let (e, r) = (&row.e, &row.r);
        let mut tags = String::new();
        if row.machine.is_none() && self.target_entry.as_deref() == Some(e.key().as_str()) {
            tags += "  \x1b[32m● this pane\x1b[0m";
        }
        if row.default {
            tags += "  \x1b[33m★ default\x1b[0m";
        }
        out.push(head_line(selected, &e.name(), &tags, &self.status(row), w));
        let mut facts: Vec<String> = Vec::new();
        if let Some(m) = e
            .email
            .as_deref()
            .filter(|m| e.account.as_ref().is_some_and(|a| a.name != *m))
        {
            facts.push(m.to_string());
        }
        if let Some(org) = e
            .account
            .as_ref()
            .and_then(|a| a.org.clone())
            .filter(|o| !o.ends_with("'s Organization"))
        {
            facts.push(org);
        }
        if let Some(plan) = &e.plan {
            facts.push(plan.clone());
        }
        if let Some(t) = e.account.as_ref().and_then(|a| a.added_at) {
            facts.push(format!("added {}", date(t)));
        }
        if let Some(n) = r.resets_left.filter(|n| *n > 0) {
            facts.push(format!("{n} limit reset{} left", if n == 1 { "" } else { "s" }));
        }
        out.push(facts_line(&facts, w));
        usage_lines(r, out);
    }

    /// An account in the view of all machines: what it is once, and where it is signed in.
    fn account_block(&self, item: &[usize], selected: bool, w: usize, out: &mut Vec<String>) {
        let members = self.members(item);
        let Some(lead) = members.first() else { return };
        let mut tags = String::new();
        if lead.machine.is_none() && self.target_entry.as_deref() == Some(lead.e.key().as_str()) {
            tags += "  \x1b[32m● this pane\x1b[0m";
        }
        if lead.default {
            tags += "  \x1b[33m★ default\x1b[0m";
        }
        let marks: Vec<String> = self
            .places()
            .into_iter()
            .map(|p| {
                let mark = match (p, self.member(item, p)) {
                    (_, Some(row)) if row.signed_out() => "\x1b[31m⚠\x1b[0m",
                    (_, Some(_)) => "\x1b[32m✓\x1b[0m",
                    (Some(i), None) if self.remote[i].is_err() => "\x1b[33m?\x1b[0m",
                    (_, None) => "\x1b[2m–\x1b[0m",
                };
                format!("{} {mark}", self.place(p))
            })
            .collect();
        let name = lead.e.name();
        out.push(head_line(selected, &name, &tags, &marks.join("   "), w));
        let mut facts: Vec<String> = Vec::new();
        if let Some(m) = lead.e.email.as_deref().filter(|m| !name.ends_with(m)) {
            facts.push(m.to_string());
        }
        let org = members
            .iter()
            .find_map(|m| m.e.account.as_ref().and_then(|a| a.org.clone()));
        facts.extend(org.filter(|o| !o.ends_with("'s Organization")));
        facts.extend(members.iter().find_map(|m| m.e.plan.clone()));
        // Usage belongs to the account, so every machine reads the same numbers: show the newest.
        let reading = members
            .iter()
            .map(|m| &m.r)
            .max_by(|a, b| a.read_at.unwrap_or(0.0).total_cmp(&b.read_at.unwrap_or(0.0)))
            .unwrap_or(&lead.r);
        if let Some(n) = reading.resets_left.filter(|n| *n > 0) {
            facts.push(format!("{n} limit reset{} left", if n == 1 { "" } else { "s" }));
        }
        out.push(facts_line(&facts, w));
        usage_lines(reading, out);
    }

    /// The body: CLI headings, then each account with its limits beneath it. Returns the lines
    /// and the range of lines belonging to the selected account.
    fn body(&self, w: usize) -> (Vec<String>, std::ops::Range<usize>) {
        let mut out: Vec<String> = Vec::new();
        let mut sel = 0..0;
        let mut kind_shown: Option<Kind> = None;
        if let View::Machine(Some(i)) = self.view()
            && let Err(why) = &self.remote[i]
        {
            out.push(format!(" \x1b[33m{}: {why}\x1b[0m", self.machines[i].label));
        }
        let items = self.items();
        if items.is_empty() && out.is_empty() {
            out.push(" \x1b[2mNo accounts here yet. Press a to add one.\x1b[0m".into());
        }
        for (i, item) in items.iter().enumerate() {
            let kind = self.rows[item[0]].e.kind;
            if kind_shown != Some(kind) {
                if kind_shown.is_some() {
                    out.push(String::new());
                }
                out.push(kind_title(kind, w));
                kind_shown = Some(kind);
            }
            let start = out.len();
            match self.view() {
                View::All => self.account_block(item, i == self.at, w, &mut out),
                View::Machine(_) => self.row_block(&self.rows[item[0]], i == self.at, w, &mut out),
            }
            if i == self.at {
                sel = start..out.len();
            }
        }
        (out, sel)
    }

    /// The top line: the title, and the tabs or this machine's name.
    fn header(&self, w: usize) -> String {
        let updated = self
            .rows
            .iter()
            .filter_map(|row| row.r.read_at)
            .max_by(f64::total_cmp)
            .map(|t| format!("updated {}", usage::ago(t)))
            .unwrap_or_else(|| "not checked yet".into());
        let mut left = String::from(" \x1b[1mAccounts\x1b[0m");
        if self.views.len() == 1 {
            left += &format!(" \x1b[2m·\x1b[0m {}", self.host);
        } else {
            left += "   \x1b[2mMachines:\x1b[0m ";
            for (i, v) in self.views.iter().enumerate() {
                let label = match v {
                    View::All => "All".to_string(),
                    View::Machine(None) => format!("{} · local", self.host),
                    View::Machine(Some(m)) => self.machines[*m].label.clone(),
                };
                left += &if i == self.tab {
                    format!("\x1b[1;7m {label} \x1b[0m ")
                } else {
                    format!("\x1b[2m {label} \x1b[0m ")
                };
            }
        }
        let used = strip(&left).chars().count() + updated.len();
        format!(
            "{left}{:pad$}\x1b[2m{updated}\x1b[0m",
            "",
            pad = w.saturating_sub(used + 1)
        )
    }

    /// The key help for the view in front.
    fn footer(&self, w: usize) -> Vec<String> {
        let tabs = self.views.len() > 1;
        let mut keys: Vec<(&str, &str)> = vec![("↑↓", "move")];
        if tabs {
            keys.push(("Tab", "next machine"));
        }
        let here = !matches!(self.view(), View::Machine(Some(_)));
        if here {
            keys.extend([("⏎", "new pane"), ("s", "switch this pane")]);
        }
        keys.extend(match self.view() {
            View::All => [("l", "sign in"), ("n", "rename"), ("d", "default")],
            View::Machine(_) => [("l", "sign in again"), ("n", "rename"), ("d", "default for new shells")],
        });
        keys.push(("a", "add"));
        if tabs {
            keys.push(("m", "add on another machine"));
        }
        keys.extend([("x", "remove"), ("r", "refresh"), ("q", "close")]);
        let mut lines = key_help(&keys, w);
        if self.view() == View::All {
            lines.push(
                " \x1b[32m✓\x1b[0m\x1b[2m signed in   – not added there (m adds it)   \x1b[0m\x1b[31m⚠\x1b[0m\x1b[2m signed out (l signs in)\x1b[0m"
                    .into(),
            );
        }
        lines
    }

    fn draw(&self) {
        let (w, h) = size();
        let w = w.saturating_sub(1);
        let mut o = String::from("\x1b[H\x1b[2J");
        o += &self.header(w);
        o += "\r\n";
        for warning in &self.warnings {
            o += &format!(" \x1b[33m{}\x1b[0m\r\n", cut(warning, w.saturating_sub(1)));
        }
        o += "\r\n";
        let (lines, sel) = self.body(w);
        let help = self.footer(w);
        // The rule, the help, and the line the cursor rests on after the last line break: one
        // line more than the box has would scroll the top line away.
        let footer = 2 + help.len() + usize::from(!self.note.is_empty());
        let room = h.saturating_sub(2 + self.warnings.len() + footer).max(3);
        // Scroll so the selected account is fully visible.
        let mut top = 0;
        if sel.end > room {
            top = sel.end - room;
        }
        if sel.start < top {
            top = sel.start;
        }
        let shown: Vec<&String> = lines.iter().skip(top).take(room).collect();
        for l in &shown {
            o += l;
            o += "\r\n";
        }
        for _ in shown.len()..room {
            o += "\r\n";
        }
        let more = if top > 0 || top + room < lines.len() {
            "  ↕ more"
        } else {
            ""
        };
        o += &format!(
            " \x1b[2m{}{more}\x1b[0m\r\n",
            "─".repeat(w.saturating_sub(2 + more.chars().count()))
        );
        for l in &help {
            o += l;
            o += "\r\n";
        }
        if !self.note.is_empty() {
            // A note longer than the box would wrap and push the top line off screen.
            let plain = strip(&self.note);
            if plain.chars().count() > w.saturating_sub(1) {
                o += &format!(" {}\r\n", cut(&plain, w.saturating_sub(1)));
            } else {
                o += &format!(" {}\r\n", self.note);
            }
        }
        print!("{o}");
        let _ = std::io::stdout().flush();
    }
}

fn kind_title(kind: Kind, w: usize) -> String {
    let title = match kind {
        Kind::Claude => "Claude",
        Kind::Codex => "Codex",
    };
    format!(
        " \x1b[1;36m{title}\x1b[0m \x1b[2m{}\x1b[0m",
        "─".repeat(w.saturating_sub(title.len() + 4))
    )
}

/// Visible text without ANSI styles, for measuring.
fn strip(s: &str) -> String {
    String::from_utf8_lossy(&crate::pty::strip_ansi(s.as_bytes())).into_owned()
}

fn refresh_all(st: &mut State, force: bool) {
    st.note = "reading usage…".into();
    st.draw();
    let mut failed = Vec::new();
    for row in st.rows.iter_mut().filter(|row| row.machine.is_none()) {
        let (e, r) = (&row.e, &mut row.r);
        *r = usage::refresh(e, force);
        if let Some(err) = r.error.as_ref().filter(|x| *x != usage::IDLE) {
            let why = if err == usage::RATE_LIMITED {
                "provider busy, try later"
            } else {
                err
            };
            failed.push(format!("{}: {why}", e.name()));
        }
    }
    for i in 0..st.machines.len() {
        st.note = format!("reading {}…", st.machines[i].label);
        st.draw();
        st.read_machine(i, force);
    }
    st.note = if failed.is_empty() {
        String::new()
    } else {
        format!("\x1b[33m{}\x1b[0m", failed.join(" · "))
    };
}

/// Leaves the box for a line of input or a login, then comes back.
fn outside<T>(term: &Term, f: impl FnOnce() -> T) -> T {
    term.restore();
    // A clean page each time: what an earlier login left there reads as part of this one.
    print!("\x1b[H\x1b[2J\x1b[3J");
    let v = f();
    let _ = Term::raw();
    v
}

fn prompt(text: &str) -> String {
    print!("\r\n{text}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    line.trim().to_string()
}

fn wait_enter() {
    prompt("Press enter to go back.");
}

/// Runs `hacc ARGS` as a process of its own. A command that gives up exits, and herdr closes the
/// popup when the box exits, before anyone has read why.
fn hacc(args: &[&str]) {
    let run = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).status());
    if let Err(e) = run {
        println!("hacc: {e}");
    }
}

/// Asks which of the machines, when there is more than one: one of them, or all. Empty when
/// the answer is neither.
fn choose(st: &State, question: &str, places: &[Option<usize>]) -> Vec<Option<usize>> {
    if places.len() <= 1 {
        return places.to_vec();
    }
    let list: Vec<String> = places
        .iter()
        .enumerate()
        .map(|(n, p)| format!("[{}] {}", n + 1, st.place(*p)))
        .collect();
    let answer = prompt(&format!(
        "{question}\r\n\r\n  {}  [a] all of them\r\n\r\nPick one (anything else cancels): ",
        list.join("  ")
    ));
    if answer == "a" || answer == "all" {
        return places.to_vec();
    }
    let one = answer.parse::<usize>().ok().and_then(|n| places.get(n.checked_sub(1)?));
    one.into_iter().copied().collect()
}

/// Runs a login (`add …` or `login …`) on each machine in turn, with the browser here, then
/// reads again what the logins changed.
fn sign_in(term: &Term, st: &mut State, places: &[Option<usize>], args_for: impl Fn(Option<usize>) -> Vec<String>) {
    outside(term, || {
        for (n, place) in places.iter().enumerate() {
            if places.len() > 1 {
                println!("\n── {} ({} of {}) ──", st.place(*place), n + 1, places.len());
            }
            let args = args_for(*place);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match place {
                None => hacc(&args),
                Some(i) => {
                    if places.len() == 1 {
                        println!("On {}:", st.machines[*i].label);
                    }
                    remote::login(&st.machines[*i], &args);
                }
            }
        }
        wait_enter();
    });
    if places.contains(&None) {
        st.load();
        // Read the new account's usage now, so it does not sit in the list as unknown.
        refresh_all(st, false);
    }
    for i in places.iter().flatten() {
        st.note = format!("reading {}…", st.machines[*i].label);
        st.draw();
        st.read_machine(*i, true);
    }
    st.note.clear();
}

fn add(term: &Term, st: &mut State) {
    let all = st.places();
    let picked = outside(term, || {
        let places = match st.view() {
            View::Machine(m) => vec![m],
            View::All => choose(st, "Add an account on which machine?", &all),
        };
        if places.is_empty() {
            return None;
        }
        let kind = match prompt("Add which account? [c]laude / co[d]ex / anything else to cancel: ").as_str() {
            "c" | "claude" => "claude",
            "d" | "codex" => "codex",
            _ => return None,
        };
        Some((places, kind))
    });
    if let Some((places, kind)) = picked {
        sign_in(term, st, &places, |_| vec!["add".into(), kind.into()]);
    }
}

/// Adds the selected account on the machines that lack it, by signing in there: a login is
/// never copied from one machine to another.
fn add_elsewhere(term: &Term, st: &mut State, item: &[usize]) {
    // The same account on every machine, whichever view it was picked in.
    let row = &st.rows[item[0]];
    let twins: Vec<usize> = (0..st.rows.len())
        .filter(|&i| st.rows[i].same_account(row) || i == item[0])
        .collect();
    let missing: Vec<Option<usize>> = st
        .places()
        .into_iter()
        .filter(|p| st.member(&twins, *p).is_none())
        .filter(|p| p.is_none_or(|i| st.remote[i].is_ok()))
        .collect();
    if missing.is_empty() {
        st.note = "it is already on every machine that answers".into();
        return;
    }
    let members = st.members(&twins);
    let named = members.iter().find_map(|m| m.e.account.clone());
    let (kind, label) = (row.e.kind.as_str(), row.e.email.clone().unwrap_or_else(|| row.e.name()));
    let question = format!("Add {label} on which machine? You sign in there as {label}.");
    let places = outside(term, || choose(st, &question, &missing));
    if places.is_empty() {
        return;
    }
    sign_in(term, st, &places, |_| {
        let mut args = vec!["add".to_string(), kind.to_string()];
        if let Some(a) = &named {
            args.extend(["--name".to_string(), a.name.clone()]);
        }
        args
    });
}

/// Signs the selected account in again where it is signed out, or where the person says.
fn sign_in_again(term: &Term, st: &mut State, item: &[usize]) {
    let named: Vec<Row> = st.members(item).into_iter().filter(|m| m.e.account.is_some()).collect();
    if named.is_empty() {
        st.note = "name this login first (n), then sign it in again with l".into();
        return;
    }
    let out: Vec<Row> = named.iter().filter(|m| m.signed_out()).cloned().collect();
    let ask = out.is_empty();
    let targets = if ask { named } else { out };
    let mut places: Vec<Option<usize>> = targets.iter().map(|m| m.machine).collect();
    if ask {
        places = outside(term, || choose(st, "Sign in again on which machine?", &places));
    }
    if places.is_empty() {
        return;
    }
    sign_in(term, st, &places, |p| {
        let row = targets.iter().find(|m| m.machine == p).unwrap();
        vec!["login".into(), row.e.kind.as_str().into(), row.e.selector().into()]
    });
}

/// Does one thing to an account on each machine it is on, and says how it went on each.
fn on_each(st: &mut State, what: &str, targets: &[Row], act: impl Fn(&State, &Row) -> Result<String, String>) {
    let mut said: Vec<(Option<usize>, Result<String, String>)> = Vec::new();
    for row in targets {
        st.note = format!("{what}: {}…", st.place(row.machine));
        st.draw();
        said.push((row.machine, act(st, row)));
    }
    st.load();
    for i in targets.iter().filter_map(|r| r.machine) {
        st.read_machine(i, false);
    }
    st.note = match said.as_slice() {
        [(_, Ok(text))] => text.clone(),
        [(p, Err(why))] => format!("\x1b[33m{}: {why}\x1b[0m", st.place(*p)),
        _ => {
            let each: Vec<String> = said
                .iter()
                .map(|(p, r)| match r {
                    Ok(_) => format!("{} \x1b[32m✓\x1b[0m", st.place(*p)),
                    Err(why) => format!("{} \x1b[31m✗ {why}\x1b[0m", st.place(*p)),
                })
                .collect();
            format!("{what}:  {}", each.join("   "))
        }
    };
}

/// A short command on another machine's hacc: the last line it says, or why it failed.
fn there(st: &State, i: usize, args: &[&str]) -> Result<String, String> {
    remote::command(&st.machines[i], args).map(|text| text.lines().last().unwrap_or_default().to_string())
}

fn rename_one(st: &State, row: &Row, new: &str) -> Result<String, String> {
    let kind = row.e.kind;
    match (row.machine, &row.e.account) {
        (Some(i), Some(a)) => there(st, i, &["rename", kind.as_str(), &a.name, new]),
        (Some(i), None) => there(st, i, &["adopt", kind.as_str(), new]),
        (None, Some(a)) if a.name == new => Ok(format!("{new} keeps its name")),
        (None, account) => {
            if let Some(problem) = store::name_problem(kind, new) {
                return Err(problem);
            }
            let said = match account {
                Some(a) => {
                    let old = a.name.clone();
                    a.clone().rename(new);
                    format!("{old} is now called {new}")
                }
                None => {
                    store::adopt(kind, new, row.e.email.clone(), row.e.plan.clone());
                    format!("this {} login is now called {new}", kind.as_str())
                }
            };
            herdr::relabel(&usage::entries());
            Ok(said)
        }
    }
}

fn default_one(st: &State, row: &Row) -> Result<String, String> {
    let kind = row.e.kind;
    match row.machine {
        Some(i) => there(st, i, &["use", kind.as_str(), row.e.selector(), "--default"]),
        None if row.e.stale => Err(format!("{} is not the {} login any more", row.e.name(), kind.as_str())),
        None => {
            store::set_default(kind, row.e.account.as_ref().map(|a| a.name.as_str()));
            Ok(format!("new shells use {} for {}", row.e.name(), kind.as_str()))
        }
    }
}

fn remove_one(st: &State, row: &Row) -> Result<String, String> {
    let Some(a) = &row.e.account else {
        return Err("a login with no name is not removed here".into());
    };
    match row.machine {
        Some(i) => there(st, i, &["rm", row.e.kind.as_str(), &a.name]),
        None => {
            crate::remove_account(a);
            Ok(format!("removed {}", a.name))
        }
    }
}

fn rename(term: &Term, st: &mut State, item: &[usize]) {
    let targets = st.members(item);
    let lead = &targets[0];
    let everywhere = if targets.len() > 1 { " on every machine" } else { "" };
    let question = match &lead.e.account {
        Some(a) => format!(
            "New name for {} {}{everywhere} (empty to cancel): ",
            a.kind.as_str(),
            a.name
        ),
        None => format!(
            "Name for this {} login{everywhere} (empty to cancel): ",
            lead.e.kind.as_str()
        ),
    };
    let new = outside(term, || prompt(&question));
    if new.is_empty() {
        return;
    }
    if !store::valid_name(&new) {
        st.note = format!("names use letters, digits and ._@+- (up to 64; not login, claude or codex): {new}");
        return;
    }
    on_each(st, &format!("renamed to {new}"), &targets, |st, row| {
        rename_one(st, row, &new)
    });
}

fn remove(term: &Term, st: &mut State, item: &[usize]) {
    let named: Vec<Row> = st.members(item).into_iter().filter(|m| m.e.account.is_some()).collect();
    let Some(lead) = named.first() else {
        st.note = "a login with no name is not removed here".into();
        return;
    };
    let name = lead.e.name();
    let targets = if named.len() == 1 {
        let adopted = lead.e.account.as_ref().is_some_and(|a| a.login);
        let what = if adopted {
            "drop the name"
        } else {
            "remove the account and its login"
        };
        let place = if st.views.len() > 1 {
            format!(" on {}", st.place(lead.machine))
        } else {
            String::new()
        };
        st.note = format!("{what} {name}{place}? y/N");
        st.draw();
        if key() != b"y" {
            st.note.clear();
            return;
        }
        named
    } else {
        let places: Vec<Option<usize>> = named.iter().map(|m| m.machine).collect();
        let question = format!("Remove {name} and its login from which machine?");
        let picked = outside(term, || choose(st, &question, &places));
        named.into_iter().filter(|m| picked.contains(&m.machine)).collect()
    };
    if targets.is_empty() {
        st.note.clear();
        return;
    }
    on_each(st, &format!("removed {name}"), &targets, remove_one);
}

fn switch(st: &mut State, e: &Entry) {
    let Some(pane) = st.target.clone() else {
        st.note = "open this box from a pane to switch it".into();
        return;
    };
    let mut force = false;
    loop {
        st.note = "switching…".into();
        st.draw();
        match herdr::switch_pane(&pane, e.kind, e.account.as_ref(), force) {
            Ok(msg) => {
                st.note = msg;
                std::thread::sleep(std::time::Duration::from_millis(800));
                st.load();
                return;
            }
            Err(herdr::SwitchError::Busy(status)) => {
                st.note = format!(
                    "\x1b[33mthe agent is {status}; restarting stops its current work. Switch anyway? y/N\x1b[0m"
                );
                st.draw();
                if key() != b"y" {
                    st.note.clear();
                    return;
                }
                force = true;
            }
            Err(herdr::SwitchError::Failed(msg)) => {
                st.note = msg;
                return;
            }
        }
    }
}

pub fn run() {
    let machines = remote::machines();
    let mut views = vec![View::Machine(None)];
    if !machines.is_empty() {
        views.insert(0, View::All);
        views.extend((0..machines.len()).map(|i| View::Machine(Some(i))));
    }
    let mut st = State {
        rows: vec![],
        host: crate::util::short_hostname().unwrap_or_else(|| "this machine".into()),
        remote: machines.iter().map(|_| Err("not read yet".into())).collect(),
        machines,
        views,
        tab: 0,
        at: 0,
        note: String::new(),
        target: var("HACC_TARGET_PANE"),
        target_entry: None,
        panes: Default::default(),
        warnings: Vec::new(),
    };
    st.load();
    let Some(term) = Term::raw() else {
        crate::cmd_list();
        return;
    };
    st.draw();
    refresh_all(&mut st, false);
    loop {
        st.at = st.at.min(st.items().len().saturating_sub(1));
        st.draw();
        let k = key();
        st.note.clear();
        let item = st.selected();
        // The account as this machine has it: panes are opened and switched here only.
        let here = item.as_ref().and_then(|it| st.member(it, None).cloned());
        match (k.as_slice(), item) {
            (b"q" | b"\x1b" | b"\x03" | b"", _) => break,
            (b"j" | b"\x1b[B", _) => st.at += 1,
            (b"k" | b"\x1b[A", _) => st.at = st.at.saturating_sub(1),
            (b"\t" | b"\x1b[C", _) => {
                st.tab = (st.tab + 1) % st.views.len();
                st.at = 0;
            }
            (b"\x1b[Z" | b"\x1b[D", _) => {
                st.tab = (st.tab + st.views.len() - 1) % st.views.len();
                st.at = 0;
            }
            (b"r", _) => refresh_all(&mut st, true),
            (b"a", _) => add(&term, &mut st),
            (b"m", Some(it)) if st.views.len() > 1 => add_elsewhere(&term, &mut st, &it),
            (b"l", Some(it)) => sign_in_again(&term, &mut st, &it),
            (b"n", Some(it)) => rename(&term, &mut st, &it),
            (b"x", Some(it)) => remove(&term, &mut st, &it),
            (b"d", Some(it)) => {
                let targets = st.members(&it);
                on_each(&mut st, "default", &targets, default_one);
            }
            (b"\r" | b"\n" | b"s", Some(it)) => match here {
                None if st.view() == View::All => st.note = format!("not on {}: m adds it here", st.host),
                None => {
                    st.note = format!(
                        "panes on {} are opened from a workspace there",
                        st.place(st.rows[it[0]].machine)
                    );
                }
                Some(row) if row.e.stale => {
                    st.note = format!(
                        "{} is not the {} login any more; sign it in again with l",
                        row.e.name(),
                        row.e.kind.as_str()
                    );
                }
                Some(row) if k == b"s" => switch(&mut st, &row.e),
                Some(row) => {
                    term.restore();
                    herdr::open_on(row.e.kind, row.e.account.as_ref(), st.target.as_deref());
                    return;
                }
            },
            _ => {}
        }
    }
    term.restore();
}
