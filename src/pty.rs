//! Runs a CLI's browser login in a pseudo-terminal so the person (or an agent relaying for
//! them) gets the full login URL, and a code can be pasted in from outside with `hacc login-code`.
//!
//! The CLI's attempt to open a browser is caught by `open`/`xdg-open` stand-ins that record the
//! URL instead: a login started over ssh or from another user must not open a browser on
//! whoever's screen is in front. Output is shown with anything shaped like a token masked.
//!
//! At a terminal the person may be somewhere text cannot be selected or clicked (a herdr popup),
//! so the URL also goes to the clipboard, Ctrl-O opens the browser on request, and what they type
//! reaches the CLI, which is how a code from the browser gets pasted in.

use std::ffi::{CString, OsString};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::util::die;

#[cfg(all(target_os = "linux", not(target_env = "musl")))]
#[link(name = "util")]
unsafe extern "C" {}

pub fn is_fifo(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.file_type().is_fifo())
}

/// `open` and `xdg-open` stand-ins that append URLs to `record`.
fn url_shim(dir: &Path, record: &Path) -> PathBuf {
    let shim = dir.join("shim");
    let _ = fs::create_dir_all(&shim);
    let script = format!(
        "#!/bin/sh\nfor a in \"$@\"; do case $a in http*) printf '%s\\n' \"$a\" >> {};; esac; done\n",
        crate::util::sh_quote(&record.display().to_string())
    );
    for name in ["open", "xdg-open"] {
        let p = shim.join(name);
        let _ = fs::write(&p, &script);
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o700));
    }
    shim
}

fn token_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-' || c == b'_'
}

/// Masks `sk-ant-…` and similar secret-shaped runs.
pub fn mask(buf: &[u8]) -> Vec<u8> {
    const PREFIXES: [&[u8]; 2] = [b"sk-ant-", b"sk-proj-"];
    let mut out = Vec::with_capacity(buf.len());
    let mut i = 0;
    'outer: while i < buf.len() {
        for p in PREFIXES {
            if buf[i..].starts_with(p) {
                out.extend_from_slice(p);
                out.extend_from_slice(b"<hidden>");
                i += p.len();
                while i < buf.len() && token_char(buf[i]) {
                    i += 1;
                }
                continue 'outer;
            }
        }
        out.push(buf[i]);
        i += 1;
    }
    out
}

/// Drops terminal escape sequences and carriage returns. Cursor-forward becomes spaces.
pub fn strip_ansi(chunk: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(chunk.len());
    let mut i = 0;
    while i < chunk.len() {
        match chunk[i] {
            0x1b if chunk.get(i + 1) == Some(&b'[') => {
                let mut j = i + 2;
                while j < chunk.len() && !(0x40..=0x7e).contains(&chunk[j]) {
                    j += 1;
                }
                if chunk.get(j) == Some(&b'C') {
                    let n = std::str::from_utf8(&chunk[i + 2..j])
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(1);
                    out.extend(std::iter::repeat_n(b' ', n));
                }
                i = j + 1;
            }
            0x1b if chunk.get(i + 1) == Some(&b']') => {
                let mut j = i + 2;
                while j < chunk.len() && chunk[j] != 0x07 && !(chunk[j] == 0x1b && chunk.get(j + 1) == Some(&b'\\')) {
                    j += 1;
                }
                i = j + if chunk.get(j) == Some(&0x1b) { 2 } else { 1 };
            }
            0x1b => i += 2,
            b'\r' | 0x04 => i += 1,
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

/// Targets of OSC 8 hyperlinks: terminal UIs cut long URLs on screen, the link target is whole.
pub fn osc8_urls(raw: &[u8]) -> Vec<String> {
    let mut v = Vec::new();
    let mut i = 0;
    while let Some(off) = find(&raw[i..], b"\x1b]8;") {
        let s = i + off + 4;
        let Some(semi) = raw[s..].iter().position(|&c| c == b';') else {
            break;
        };
        let u = s + semi + 1;
        if let Some(end) = raw[u..].iter().position(|&c| c == 0x07 || c == 0x1b).map(|p| u + p)
            && raw[u..end].starts_with(b"https://")
        {
            v.push(String::from_utf8_lossy(&raw[u..end]).into_owned());
        }
        i = s;
    }
    v
}

/// The first complete `https://` URL in plain output, for a CLI that prints no hyperlink.
pub fn plain_url(text: &[u8]) -> Option<String> {
    let s = find(text, b"https://")?;
    // No whitespace after it yet: the rest of the URL may still be on its way.
    let len = text[s..].iter().position(u8::is_ascii_whitespace)?;
    let url = String::from_utf8_lossy(&text[s..s + len]);
    Some(url.trim_end_matches(['.', ',', ')']).to_string())
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if i <= c.len() {
                T[(n >> shift & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// Puts `text` on the clipboard of whoever is looking at this terminal. OSC 52 travels through
/// herdr and ssh to their terminal; `pbcopy` covers macOS terminals that ignore it.
pub fn copy(out: &mut impl Write, text: &str) {
    let _ = write!(out, "\x1b]52;c;{}\x07", base64(text.as_bytes()));
    if cfg!(target_os = "macos")
        && crate::util::var(NO_DESKTOP_VAR).is_none()
        && let Ok(mut child) = Command::new("/usr/bin/pbcopy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

/// Opens `url` in this machine's browser, with the real opener rather than the stand-in.
pub fn open_browser(url: &str) -> bool {
    if crate::util::var(NO_DESKTOP_VAR).is_some() {
        return false;
    }
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Set by the tests: leave the browser and the system clipboard alone.
const NO_DESKTOP_VAR: &str = "HACC_NO_DESKTOP";

/// Set by another machine's hacc when it runs a login here over ssh.
pub const RELAY_VAR: &str = "HACC_RELAY";
/// What a relayed login prints before the URL the person must visit.
pub const RELAY_URL: &str = "[hacc-url] ";

const CTRL_C: u8 = 0x03;
const CTRL_O: u8 = 0x0f;

/// The person's terminal while a login runs: each key arrives as typed, Ctrl-C included, so it
/// can be passed to the CLI. Put back when dropped.
struct Keys {
    saved: libc::termios,
}

impl Keys {
    /// None unless a person is at both ends (an agent or a pipe relays the URL instead).
    fn take() -> Option<Keys> {
        if unsafe { libc::isatty(0) == 0 || libc::isatty(1) == 0 } {
            return None;
        }
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(0, &mut t) } != 0 {
            return None;
        }
        let saved = t;
        t.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        t.c_cc[libc::VMIN] = 1;
        t.c_cc[libc::VTIME] = 0;
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
        Some(Keys { saved })
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.saved) };
    }
}

pub struct Login<'a> {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub set_env: Vec<(String, OsString)>,
    pub unset_env: &'a [&'a str],
    /// Scratch directory for the URL file, the code fifo and the browser stand-ins.
    pub work: PathBuf,
    /// The person's browser is on another machine (see `person_is_away`).
    pub away: bool,
    /// The CLI prints steps the person must read (a code to enter): show its output as it is.
    pub own_steps: bool,
}

/// Whether the person is looking at this machine from another one: over ssh, or through a
/// `herdr --remote` client, whose panes carry no ssh variables because the herdr server that
/// starts them was not started over ssh. Their browser is then not the one Ctrl-O would open.
pub fn person_is_away() -> bool {
    let var = crate::util::var;
    if var("SSH_CONNECTION").is_some() || var("SSH_TTY").is_some() {
        return true;
    }
    var("HERDR_ENV").is_some()
        && Command::new("ps")
            .args(["-axo", "args="])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).lines().any(is_remote_bridge))
}

/// A `ps` line for the process herdr runs on this machine for a client attached from another.
/// The client's own `ssh … herdr remote-client-bridge` line, on their machine, is not one.
fn is_remote_bridge(args: &str) -> bool {
    let mut words = args.split_whitespace();
    words.next().is_some_and(|w| w.rsplit('/').next() == Some("herdr")) && words.next() == Some("remote-client-bridge")
}

/// Runs the login and returns whether it exited 0.
pub fn run_login(l: Login) -> bool {
    let url_file = l.work.join("login.url");
    let fifo = l.work.join("login.in");
    let _ = fs::remove_file(&url_file);
    let _ = fs::remove_file(&fifo);
    let fifo_c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    if unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) } != 0 {
        die(format!("mkfifo {}", fifo.display()));
    }
    let shim = url_shim(&l.work, &url_file);

    let mut skip: Vec<&str> = vec!["PATH", "BROWSER", "TERM", "COLUMNS"];
    skip.extend_from_slice(l.unset_env);
    let mut envs: Vec<CString> = std::env::vars_os()
        .filter(|(k, _)| {
            !k.to_str()
                .is_some_and(|k| skip.contains(&k) || l.set_env.iter().any(|(s, _)| s == k))
        })
        .map(|(k, v)| CString::new([k.as_bytes(), b"=", v.as_bytes()].concat()).unwrap())
        .collect();
    let path = format!("{}:{}", shim.display(), std::env::var("PATH").unwrap_or_default());
    envs.push(CString::new(format!("PATH={path}")).unwrap());
    envs.push(CString::new(format!("BROWSER={}", shim.join("open").display())).unwrap());
    envs.push(CString::new("TERM=xterm-256color").unwrap());
    envs.push(CString::new("COLUMNS=2000").unwrap());
    for (k, v) in &l.set_env {
        envs.push(CString::new([k.as_bytes(), b"=", v.as_bytes()].concat()).unwrap());
    }
    let mut envp: Vec<*const libc::c_char> = envs.iter().map(|c| c.as_ptr()).collect();
    envp.push(std::ptr::null());
    let prog = CString::new(l.program.as_os_str().as_bytes()).unwrap();
    let cargs: Vec<CString> = l.args.iter().map(|a| CString::new(a.as_str()).unwrap()).collect();
    let mut argv: Vec<*const libc::c_char> = vec![prog.as_ptr()];
    argv.extend(cargs.iter().map(|c| c.as_ptr()));
    argv.push(std::ptr::null());
    let ws = libc::winsize {
        ws_row: 50,
        ws_col: 2000,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    let mut master: libc::c_int = -1;
    let pid = unsafe {
        libc::forkpty(
            &mut master,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &ws as *const _ as *mut _,
        )
    };
    if pid < 0 {
        die("forkpty failed");
    }
    if pid == 0 {
        unsafe {
            libc::execve(prog.as_ptr(), argv.as_ptr(), envp.as_ptr());
            libc::_exit(127);
        }
    }

    let inp = unsafe { libc::open(fifo_c.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
    let send = |bytes: &[u8]| {
        let data: Vec<u8> = bytes.iter().map(|&c| if c == b'\n' { b'\r' } else { c }).collect();
        unsafe { libc::write(master, data.as_ptr().cast(), data.len()) };
    };
    let keys = Keys::take();
    // Another machine's hacc is on the other end of a pipe (see `remote`): it opens the browser
    // there and passes on what the person types.
    let relay = keys.is_none() && crate::util::var(RELAY_VAR).is_some();
    let mut stdin = if keys.is_some() || relay { 0 } else { -1 };
    // For a person, the CLI's own lines about the browser and the URL are held back and replaced
    // by two short ones. They are shown as they are if no URL turns up.
    let mut held: Option<Vec<u8>> = ((keys.is_some() || relay) && !l.own_steps).then(Vec::new);
    let mut opened_at: Option<std::time::Instant> = None;
    let mut guided = false;
    let started = std::time::Instant::now();
    let mut raw: Vec<u8> = Vec::new();
    let mut text: Vec<u8> = Vec::new();
    // What the CLI printed for the person to visit, and what it tried to open in a browser.
    // Claude's differ: the printed one ends on a code and works from any machine.
    let mut printed: Vec<String> = Vec::new();
    let mut opened: Vec<String> = Vec::new();
    let mut told: Vec<String> = Vec::new();
    let mut copied: Option<String> = None;
    let mut interrupts = 0;
    let mut out = std::io::stdout();
    loop {
        let mut fds = [master, inp, stdin].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 1000) };
        if n < 0 {
            continue;
        }
        if fds[0].revents != 0 {
            let mut chunk = [0u8; 65536];
            let r = unsafe { libc::read(master, chunk.as_mut_ptr().cast(), chunk.len()) };
            if r <= 0 {
                break; // EOF or EIO: the child closed the terminal
            }
            let chunk = &chunk[..r as usize];
            raw.extend_from_slice(chunk);
            let shown = strip_ansi(chunk);
            text.extend_from_slice(&shown);
            match &mut held {
                Some(h) => h.extend_from_slice(&shown),
                None => {
                    let _ = out.write_all(&mask(&shown));
                }
            }
        }
        let mut links = osc8_urls(&raw);
        if links.is_empty() {
            links.extend(plain_url(&text));
        }
        for u in links {
            if !printed.contains(&u) {
                printed.push(u);
            }
        }
        if let Ok(s) = fs::read_to_string(&url_file) {
            opened.extend(s.split_whitespace().map(String::from));
            let _ = fs::remove_file(&url_file);
            opened_at.get_or_insert_with(std::time::Instant::now);
        }
        if keys.is_some() {
            let best = printed.first().or(opened.first());
            if let Some(u) = best.filter(|u| copied.as_ref() != Some(*u)) {
                copy(&mut out, u);
                copied = Some(u.clone());
            }
            if copied.is_some() && !guided {
                guided = true;
                let host = crate::util::short_hostname().unwrap_or_else(|| "this machine".into());
                let guide = match (l.own_steps, l.away) {
                    (true, _) => "The link is on your clipboard.   Ctrl-C  cancel".to_string(),
                    (false, true) => format!(
                        "  The sign-in URL is on your clipboard.\n  \
                         1. Paste it into your browser's address bar and approve\n  \
                         2. Paste the code it shows here and press Enter\n\n  \
                         Ctrl-C  cancel      Ctrl-O  open the browser on {host} instead\n\n\
                         Tip: Accounts opened in a Local herdr workspace signs in here with your browser."
                    ),
                    (false, false) => "  Ctrl-O  open the sign-in page in your browser\n  \
                         Ctrl-C  cancel\n\n\
                         The URL is on your clipboard too, to paste into another browser."
                        .to_string(),
                };
                let _ = writeln!(out, "\n{guide}\n");
                // What follows the last line break is the CLI's prompt, still waiting.
                let h = held.take().unwrap_or_default();
                let prompt = h.rsplit(|&c| c == b'\n').next().unwrap_or_default();
                let _ = out.write_all(&mask(prompt));
            } else if held.is_some() && started.elapsed().as_secs() >= 5 {
                let _ = out.write_all(&mask(&held.take().unwrap_or_default()));
            }
        } else if relay {
            // The printed URL is the one that works from another machine. A CLI that only opens
            // a browser gets a moment to print one first.
            let waited = opened_at.is_some_and(|t| t.elapsed().as_secs() >= 2);
            let best = printed.first().or(opened.first().filter(|_| waited));
            if let Some(u) = best.filter(|_| !guided) {
                guided = true;
                held = None;
                let steps = if l.own_steps {
                    "  Enter the code shown here in the browser.\n\n  Ctrl-C  cancel"
                } else {
                    "  1. Approve in the browser\n  \
                     2. Paste the code it shows here and press Enter\n\n  \
                     Ctrl-C  cancel"
                };
                let _ = writeln!(out, "\n{RELAY_URL}{u}\n{steps}\n");
            }
        } else {
            for u in printed.iter().chain(&opened) {
                if !told.contains(u) {
                    let _ = writeln!(
                        out,
                        "\n[hacc] Open this URL in a browser on this machine and approve:\n{u}\n"
                    );
                    told.push(u.clone());
                }
            }
        }
        let _ = out.flush();
        if fds[1].revents & libc::POLLIN != 0 {
            let mut b = [0u8; 4096];
            let r = unsafe { libc::read(inp, b.as_mut_ptr().cast(), b.len()) };
            if r > 0 {
                send(&b[..r as usize]);
            }
        }
        if fds[2].revents != 0 {
            let mut b = [0u8; 4096];
            let r = unsafe { libc::read(0, b.as_mut_ptr().cast(), b.len()) };
            if r <= 0 {
                stdin = -1; // the terminal went away; the login can still finish in the browser
                if relay {
                    // The other machine hung up: nobody is left to finish this login.
                    unsafe { libc::kill(pid, libc::SIGTERM) };
                }
                continue;
            }
            for part in b[..r as usize].split_inclusive(|&c| c == CTRL_O) {
                let (typed, open) = match part.split_last() {
                    Some((&CTRL_O, typed)) => (typed, true),
                    _ => (part, false),
                };
                interrupts += typed.iter().filter(|&&c| c == CTRL_C).count();
                send(typed);
                if open {
                    let note = match opened.last().or(printed.first()) {
                        Some(u) if open_browser(u) => "Browser opened. Finish signing in there.",
                        Some(_) => "Could not open a browser here. Paste the URL into one instead.",
                        None => "No sign-in page yet.",
                    };
                    let _ = writeln!(out, "\n{note}");
                }
            }
            // A CLI that ignores the first Ctrl-C is stopped by the second.
            if interrupts > 1 {
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
            let _ = out.flush();
        }
    }
    drop(keys);
    if !relay {
        let _ = out.write_all(&mask(&held.unwrap_or_default()));
    }
    let mut status = 0;
    unsafe {
        libc::waitpid(pid, &mut status, 0);
        libc::close(inp);
        libc::close(master);
    }
    let _ = fs::remove_file(&fifo);
    let _ = fs::remove_dir_all(l.work.join("shim"));
    println!();
    libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
}

/// `hacc login-code`: passes a code from stdin to the login waiting in `work`.
pub fn send_code(work: &Path) {
    use std::os::unix::fs::OpenOptionsExt;
    let fifo = work.join("login.in");
    // Non-blocking open fails (ENXIO) when no login holds the other end.
    let f = is_fifo(&fifo)
        .then(|| {
            fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
                .ok()
        })
        .flatten();
    let Some(mut f) = f else {
        die("no `hacc add` is waiting for a code")
    };
    let mut code = String::new();
    std::io::stdin()
        .read_line(&mut code)
        .unwrap_or_else(|e| die(e.to_string()));
    let _ = writeln!(f, "{}", code.trim());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_tokens() {
        assert_eq!(mask(b"a sk-ant-oat01-ABC_def-1 b"), b"a sk-ant-<hidden> b".to_vec());
    }

    #[test]
    fn strips_ansi_and_finds_links() {
        assert_eq!(strip_ansi(b"\x1b[1mhi\x1b[0m\x1b[2Cx\r\n"), b"hi  x\n".to_vec());
        let raw = b"\x1b]8;id=1;https://claude.ai/oauth?x=1\x07Open\x1b]8;;\x07";
        assert_eq!(osc8_urls(raw), vec!["https://claude.ai/oauth?x=1".to_string()]);
    }

    #[test]
    fn finds_a_plain_url_once_it_is_whole() {
        assert_eq!(plain_url(b"go to https://auth.example/a?b=1&c"), None);
        assert_eq!(
            plain_url(b"on http://localhost:1455.\nvisit:\n\nhttps://auth.example/a?b=1&c=2\n\nmore"),
            Some("https://auth.example/a?b=1&c=2".to_string())
        );
    }

    #[test]
    fn tells_the_remote_bridge_from_the_ssh_that_starts_it() {
        assert!(is_remote_bridge(
            "/Users/me/.local/bin/herdr remote-client-bridge --idle-timeout-v1"
        ));
        assert!(!is_remote_bridge(
            "ssh -C host exec /Users/me/.local/bin/herdr remote-client-bridge"
        ));
        assert!(!is_remote_bridge("/Users/me/.local/bin/herdr server"));
    }

    #[test]
    fn encodes_base64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }
}
