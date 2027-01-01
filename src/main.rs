//! hacc (herdr-accounts): several Claude Code and Codex subscription accounts side by side,
//! per shell or herdr pane, with usage limits on screen.

mod claude;
mod codex;
mod health;
mod herdr;
mod pty;
mod remote;
mod retro;
mod store;
mod ui;
mod usage;
mod util;

use std::os::unix::process::CommandExt;
use std::process::Command;

use store::{Account, Kind, LOGIN};
use util::{die, sh_quote, var};

const USAGE: &str = "\
hacc (herdr-accounts): several Claude Code and Codex accounts side by side

  hacc                                   accounts, usage, and which one this shell uses
  hacc add <claude|codex> [--name N] [--on MACHINE]
                                         log in a new account (prints the login URL)
  hacc adopt <claude|codex> NAME         give the login the CLI already has a name (it stays put)
  hacc login [claude|codex] NAME [--on MACHINE]
                                         sign an account in again (expired or revoked login)
  hacc rename [claude|codex] OLD NEW     change an account's name (alias)
  hacc use [claude|codex] NAME           this shell uses NAME (needs the shell hook)
  hacc use [claude|codex] NAME --default new shells use NAME
  hacc run [claude|codex] NAME [ARGS]    run claude/codex on NAME once, e.g. hacc run work --continue
  hacc resume <claude|codex> [ARGS]      continue the latest conversation here, from any account
  hacc usage [NAME] [--refresh] [--json] usage limits (cached for 10 minutes)
  hacc rm [claude|codex] NAME            remove an account (an adopted one only loses its name)
  hacc pane [claude|codex] NAME          herdr: open a pane on NAME to the right, continuing here
  hacc switch [claude|codex] NAME --pane ID [--force]
                                         herdr: restart the agent in that pane on NAME, same conversation
  hacc ui                                the accounts box (herdr opens it as a popup)
  hacc bar [--icons]                    one status line for herdr's tab bar (--icons: Nerd Font logos)
  hacc init <zsh|bash>                   print the shell hook
  hacc doctor [--fix]                    why an agent could miss its account (--fix: drop an older login copy)
  hacc env <claude|codex> NAME           print the exports that start a new process on NAME
  hacc contract                          print the interface version other tools check
  hacc retro [on|off] [--json]           which account agent starts used; records nothing until on
  hacc login-code                        pass a code from the browser (stdin) to a waiting `hacc add`

A name may be both a claude and a codex account; `hacc use me` then switches both.
○ marks a CLI login that has no name yet. `login` selects the CLI's own login.
--on MACHINE signs in on a machine herdr knows (herdr machine list), with the browser here.";

fn usage_exit() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2)
}

/// The account this shell runs `kind` on, as the hook set it up.
fn shell_account(kind: Kind) -> Option<String> {
    var(&kind.active_var()).or_else(|| {
        var(kind.store_var())
            .and_then(|d| store::by_store_dir(&d))
            .map(|a| a.name)
    })
}

pub fn cmd_list() {
    let entries = usage::entries();
    if entries.is_empty() {
        println!("No accounts and no CLI login found. Add one: hacc add claude");
        return;
    }
    println!("{:6}  {:22}  {:28}  {:6}  USAGE", "KIND", "NAME", "EMAIL", "PLAN");
    for e in &entries {
        let default = e.is_default();
        let here = match shell_account(e.kind) {
            Some(n) => e.account.as_ref().is_some_and(|a| a.name == n),
            None => e.is_login,
        };
        let marks = format!("{}{}", if here { "●" } else { "" }, if default { "★" } else { "" });
        let r = usage::refresh(e, false);
        let mut u = usage::short(&r);
        if let Some(err) = r.error.as_ref().filter(|_| r.windows.is_empty()) {
            u = format!("({err})");
        }
        println!(
            "{:6}  {:22}  {:28}  {:6}  {u}",
            e.kind.as_str(),
            format!("{} {marks}", e.name()),
            e.email.as_deref().unwrap_or(""),
            e.plan.as_deref().unwrap_or("")
        );
    }
    println!("\n● this shell  ★ new shells  ○ no name yet (hacc adopt)");
    if let Some(p) = health::shell_problem() {
        println!("\n⚠ {p}");
    }
    if health::keychain_locked() {
        println!("\n⚠ {}", health::KEYCHAIN_LOCKED);
    }
}

/// Splits `[claude|codex] NAME REST...`.
fn kind_and_name(args: &[String]) -> (Option<Kind>, String, &[String]) {
    match (args.first().and_then(|a| Kind::parse(a)), args.get(1)) {
        (Some(k), Some(n)) => (Some(k), n.clone(), &args[2..]),
        _ => (
            None,
            args.first().cloned().unwrap_or_else(|| usage_exit()),
            args.get(1..).unwrap_or(&[]),
        ),
    }
}

fn cmd_adopt(args: &[String]) {
    let (Some(kind), Some(name)) = (args.first().and_then(|k| Kind::parse(k)), args.get(1)) else {
        usage_exit()
    };
    let email = usage::login_email(kind).unwrap_or_else(|| die(format!("{} has no login to adopt", kind.as_str())));
    if let Some(a) = store::adopted(kind, Some(&email)) {
        die(format!(
            "{} login {email} is already called {}; use hacc rename",
            kind.as_str(),
            a.name
        ));
    }
    store::check_new_name(kind, name);
    let plan = usage::entries()
        .into_iter()
        .find(|e| e.kind == kind && e.is_login)
        .and_then(|e| e.plan);
    store::adopt(kind, name, Some(email.clone()), plan);
    herdr::relabel(&usage::entries());
    println!(
        "{} login {email} is now called {name}. Its login stays where {} keeps it.",
        kind.as_str(),
        kind.as_str()
    );
}

/// Takes `--on MACHINE` out of the arguments. With it, the command runs on that machine's hacc
/// and the browser opens here.
fn on_machine(args: &[String]) -> (Vec<String>, Option<remote::Machine>) {
    let Some(at) = args.iter().position(|a| a == "--on") else {
        return (args.to_vec(), None);
    };
    let label = args.get(at + 1).unwrap_or_else(|| usage_exit());
    let machine = remote::find(label)
        .unwrap_or_else(|| die(format!("herdr knows no machine called {label} (herdr machine list)")));
    let mut rest = args.to_vec();
    rest.drain(at..=at + 1);
    (rest, Some(machine))
}

/// Runs `hacc VERB ARGS` as a login on another machine and exits with how it went.
fn login_on(machine: &remote::Machine, verb: &str, args: &[String]) -> ! {
    let mut words = vec![verb];
    words.extend(args.iter().map(String::as_str));
    std::process::exit(i32::from(!remote::login(machine, &words)))
}

fn cmd_add(args: &[String]) {
    let (args, machine) = on_machine(args);
    if let Some(m) = machine {
        login_on(&m, "add", &args);
    }
    let args = &args[..];
    let kind = args
        .first()
        .and_then(|k| Kind::parse(k))
        .unwrap_or_else(|| usage_exit());
    let name = match args.get(1).map(String::as_str) {
        None => None,
        Some("--name") => Some(args.get(2).cloned().unwrap_or_else(|| usage_exit())),
        _ => usage_exit(),
    };
    match kind {
        Kind::Claude => claude::add(name),
        Kind::Codex => codex::add(name),
    }
}

/// Resolves `use` arguments to the kinds and accounts they select (None: the CLI's own login).
fn resolve_use(args: &[String]) -> Vec<(Kind, Option<Account>)> {
    let args: Vec<String> = args.iter().filter(|a| *a != "--default").cloned().collect();
    let (kind, name, _) = kind_and_name(&args);
    if name == LOGIN {
        let kinds = kind.map(|k| vec![k]).unwrap_or(Kind::ALL.to_vec());
        return kinds.into_iter().map(|k| (k, None)).collect();
    }
    let found = store::find_all(kind, &name);
    if found.is_empty() {
        die(format!("no such account: {name} (hacc list)"));
    }
    found.into_iter().map(|a| (a.kind, Some(a))).collect()
}

fn cmd_use(args: &[String]) {
    let picks = resolve_use(args);
    if !args.iter().any(|a| a == "--default") {
        die(
            "`hacc use NAME` changes this shell through the shell hook, which is not loaded here.\n  \
             Add this line to ~/.zshenv, or use `hacc use NAME --default` or `hacc run NAME`:\n    \
             [ -x \"$HOME/.local/bin/hacc\" ] && eval \"$(\"$HOME/.local/bin/hacc\" init zsh)\"",
        );
    }
    for (kind, a) in picks {
        store::set_default(kind, a.as_ref().map(|a| a.name.as_str()));
        println!(
            "new shells use {} for {}",
            a.map(|a| a.name).unwrap_or_else(|| LOGIN.into()),
            kind.as_str()
        );
    }
}

/// `hacc _use`: shell code the hook evals to switch this shell.
fn cmd_hook_use(args: &[String]) {
    for (kind, a) in resolve_use(args) {
        let name = a.as_ref().map(|a| a.name.clone()).unwrap_or_else(|| LOGIN.into());
        println!("export {}={}", kind.pane_var(), sh_quote(&name));
        eprintln!(
            "this shell uses {name} for {}. Restart the agent to switch, e.g. claude --continue",
            kind.as_str()
        );
    }
}

/// `hacc env`: exports for the accounts this shell should use. Values are paths and names.
fn cmd_env() {
    for kind in Kind::ALL {
        if let Some(n) = var(kind.pane_var()).filter(|n| n != LOGIN && store::find_kind(kind, n).is_none()) {
            eprintln!(
                "hacc: this shell asks for {} account '{n}', which no longer exists (renamed or removed). \
                 Pick one with hacc use NAME",
                kind.as_str()
            );
            continue;
        }
        match store::selected(kind) {
            Some(a) => {
                match a.own_store() {
                    Some(dir) => println!("export {}={}", kind.store_var(), sh_quote(&dir.display().to_string())),
                    None => println!("unset {}", kind.store_var()),
                }
                println!("export {}={}", kind.active_var(), sh_quote(&a.name));
            }
            None if var(&kind.active_var()).is_some() => println!("unset {} {}", kind.store_var(), kind.active_var()),
            None => {}
        }
    }
}

/// `hacc env KIND NAME`: the lines that make a new process in this shell run on NAME, the same
/// environment `hacc pane` and `hacc switch` start an agent with.
fn cmd_env_for(args: &[String]) {
    let [kind, name] = args else { usage_exit() };
    let Some(kind) = Kind::parse(kind) else { usage_exit() };
    let (kind, account) = pick(Some(kind), name);
    retro::start("env", kind, account.as_ref(), "ok");
    let (clear, set) = store::process_env(kind, account.as_ref());
    println!("unset {}", clear.join(" "));
    for (k, v) in set {
        println!("export {k}={}", sh_quote(&v));
    }
}

/// `@HACC@` becomes this binary's path, so the hook never runs some other `hacc` on PATH.
/// HACC_HOOK tells hacc that this shell has it.
const HOOK: &str = r#"export HACC_HOOK=1
_hacc_env() { eval "$(@HACC@ env)"; }
_hacc_env
hacc() {
  if [ "${1:-}" = use ]; then
    case " $* " in
      *" --default "*) ;;
      *) local code; code="$(@HACC@ _use "${@:2}")" || return; eval "$code"; _hacc_env; return ;;
    esac
  fi
  @HACC@ "$@"; local s=$?; _hacc_env; return $s
}
function claude { @HACC@ _preflight claude "$@"; [ $? = 3 ] && return 3; command claude "$@"; }
function codex { @HACC@ _preflight codex "$@"; [ $? = 3 ] && return 3; command codex "$@"; }
"#;

/// Exit 3 when the agent must not start; anything else lets the hook start it.
fn cmd_preflight(args: &[String]) {
    let Some((kind, rest)) = args.split_first().and_then(|(k, r)| Some((Kind::parse(k)?, r))) else {
        return;
    };
    if let Some(why) = health::preflight(kind, rest) {
        eprintln!("{why}");
        std::process::exit(3);
    }
}

/// The account a name picks (None: the CLI's own login, which needs `claude` or `codex`).
fn pick(kind: Option<Kind>, name: &str) -> (Kind, Option<Account>) {
    if name == LOGIN {
        return (
            kind.unwrap_or_else(|| die("say which login: claude login or codex login")),
            None,
        );
    }
    let a = store::resolve(kind, name);
    a.check_usable();
    (a.kind, Some(a))
}

fn cmd_run(args: &[String]) {
    let (kind, name, rest) = kind_and_name(args);
    let (kind, account) = pick(kind, &name);
    let bin = match kind {
        Kind::Claude => claude::bin(),
        Kind::Codex => codex::bin(),
    };
    retro::start("run", kind, account.as_ref(), "ok");
    let mut cmd = Command::new(bin);
    cmd.args(rest)
        .env(kind.pane_var(), &name)
        .env_remove(kind.active_var())
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN");
    match account.as_ref().and_then(Account::own_store) {
        Some(dir) => cmd.env(kind.store_var(), dir),
        None => cmd.env_remove(kind.store_var()),
    };
    die(cmd.exec().to_string());
}

fn cmd_resume(args: &[String]) {
    let kind = args
        .first()
        .and_then(|k| Kind::parse(k))
        .unwrap_or_else(|| usage_exit());
    let mut cmd = match kind {
        Kind::Claude => {
            let mut c = Command::new(claude::bin());
            c.arg("--continue");
            c
        }
        Kind::Codex => {
            let cwd = std::env::current_dir().unwrap_or_else(|e| die(e.to_string()));
            let id =
                codex::latest_session(&cwd).unwrap_or_else(|| die(format!("no Codex session in {}", cwd.display())));
            let mut c = Command::new(codex::bin());
            c.arg("resume").arg(id);
            c
        }
    };
    cmd.args(&args[1..]);
    if var("HACC_DRY_RUN").is_some() {
        let shown: Vec<String> = std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        println!("{}", shown.join(" "));
        return;
    }
    die(cmd.exec().to_string());
}

fn cmd_usage(args: &[String]) {
    let force = args.iter().any(|a| a == "--refresh");
    let as_json = args.iter().any(|a| a == "--json");
    let name = args.iter().find(|a| !a.starts_with("--"));
    let mut rows = Vec::new();
    for e in usage::entries() {
        if name.is_some_and(|n| e.selector() != n) {
            continue;
        }
        let r = usage::refresh(&e, force);
        if as_json {
            rows.push(usage::json(&e, &r));
            continue;
        }
        let windows: Vec<String> = r
            .windows
            .iter()
            .map(|w| {
                let pct = w.percent.map(|p| format!("{p:.0}%")).unwrap_or_else(|| "?".into());
                match w.resets_at {
                    Some(t) => format!("{} {pct} (resets in {})", w.label, usage::until(t)),
                    None => format!("{} {pct}", w.label),
                }
            })
            .collect();
        let err = r.error.map(|x| format!("  [{x}]")).unwrap_or_default();
        println!("{} {}: {}{err}", e.kind.as_str(), e.name(), windows.join(", "));
    }
    if as_json {
        println!("{}", serde_json::Value::Array(rows));
    }
}

pub fn remove_account(a: &Account) {
    if store::default_for(a.kind).is_some_and(|d| d.id == a.id) {
        store::set_default(a.kind, None);
    }
    match a.kind {
        Kind::Claude => claude::remove(a),
        Kind::Codex => codex::remove(a),
    }
    usage::forget(a);
    herdr::relabel(&usage::entries());
}

fn cmd_rm(args: &[String]) {
    let (kind, name, _) = kind_and_name(args);
    let a = store::resolve(kind, &name);
    remove_account(&a);
    if a.login {
        println!(
            "{} is no longer a name for the {} login; the login itself is untouched",
            a.name,
            a.kind.as_str()
        );
    } else {
        println!(
            "removed {} ({}); its login is deleted from this machine",
            a.name,
            a.label()
        );
    }
}

fn cmd_rename(args: &[String]) {
    let (kind, old, rest) = kind_and_name(args);
    let Some(new) = rest.first() else { usage_exit() };
    let mut a = store::resolve(kind, &old);
    store::check_new_name(a.kind, new);
    a.rename(new);
    herdr::relabel(&usage::entries());
    println!("{} {old} is now called {new}", a.kind.as_str());
}

pub fn relogin(a: &mut Account) {
    match a.kind {
        Kind::Claude => claude::relogin(a),
        Kind::Codex => codex::relogin(a),
    }
    usage::forget(a);
}

fn cmd_login(args: &[String]) {
    let (args, machine) = on_machine(args);
    if let Some(m) = machine {
        login_on(&m, "login", &args);
    }
    let (kind, name, _) = kind_and_name(&args);
    relogin(&mut store::resolve(kind, &name));
}

fn cmd_switch(args: &[String]) {
    let force = args.iter().any(|a| a == "--force");
    let mut pane = var("HACC_TARGET_PANE");
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--force" => {}
            "--pane" => pane = it.next().cloned(),
            _ => rest.push(a.clone()),
        }
    }
    let pane = pane.unwrap_or_else(|| die("which pane? --pane ID"));
    let (kind, name, _) = kind_and_name(&rest);
    let (kind, account) = pick(kind, &name);
    match herdr::switch_pane(&pane, kind, account.as_ref(), force) {
        Ok(msg) => println!("{msg}"),
        Err(herdr::SwitchError::Busy(st)) => die(format!(
            "the agent in {pane} is {st}; switching stops that work. Add --force to do it anyway"
        )),
        Err(herdr::SwitchError::Failed(msg)) => die(msg),
    }
}

fn cmd_pane(args: &[String]) {
    let (kind, name, _) = kind_and_name(args);
    let (kind, account) = pick(kind, &name);
    herdr::open_on(kind, account.as_ref(), None);
}

fn main() {
    unsafe {
        libc::umask(0o077);
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match args.first().map(String::as_str) {
        None | Some("list") | Some("ls") => cmd_list(),
        Some("add") => cmd_add(rest),
        Some("adopt") => cmd_adopt(rest),
        Some("login") => cmd_login(rest),
        Some("use") => cmd_use(rest),
        Some("run") => cmd_run(rest),
        Some("resume") => cmd_resume(rest),
        Some("usage") => cmd_usage(rest),
        Some("rm") => cmd_rm(rest),
        Some("rename") => cmd_rename(rest),
        Some("pane") => cmd_pane(rest),
        Some("switch") => cmd_switch(rest),
        Some("ui") => ui::run(),
        Some("bar") => herdr::bar(rest.iter().any(|a| a == "--icons")),
        Some("env") if rest.is_empty() => cmd_env(),
        Some("env") => cmd_env_for(rest),
        Some("contract") => println!("horch-accounts 1"),
        Some("retro") => retro::cmd(rest),
        Some("doctor") => std::process::exit(i32::from(!health::doctor(rest.iter().any(|a| a == "--fix")))),
        Some("init") => match rest.first().map(String::as_str) {
            Some("zsh" | "bash") => {
                let exe = std::env::current_exe().unwrap_or_else(|e| die(e.to_string()));
                print!("{}", HOOK.replace("@HACC@", &sh_quote(&exe.display().to_string())));
            }
            _ => usage_exit(),
        },
        Some("login-code") => pty::send_code(&store::root().join("tmp")),
        Some("_use") => cmd_hook_use(rest),
        Some("_preflight") => cmd_preflight(rest),
        Some("_hook") => herdr::hook(),
        Some("_sweep") => herdr::sweep(),
        Some("_refresh") => usage::refresh_due(),
        Some("_open") => herdr::open_popup(),
        Some("--version" | "-V") => println!("hacc {}", env!("CARGO_PKG_VERSION")),
        Some("help" | "-h" | "--help") => println!("{USAGE}"),
        _ => usage_exit(),
    }
}
