//! Usage limits per account, read from the providers' own usage endpoints with the account's
//! current access token. Never renews a token: an expired one waits until the CLI renews it.
//! Readings are cached without secrets and shown from the cache.
//!
//! Robustness rules:
//! - Screens never wait for the network: the tab bar and the pane hook show the cache and leave
//!   due reads to one background `hacc _refresh`.
//! - One read per account at a time (a lock per account); a read that finds the lock taken shows
//!   the cache instead.
//! - A failed read keeps the last numbers. Every failure waits before the next try, twice as long
//!   each time (5 min up to 1 h), and at least as long as a 429's Retry-After.
//! - A limit whose reset time has passed shows 0% until the next read.
//!
//! Both endpoints are undocumented and may change:
//!   Claude: GET https://api.anthropic.com/api/oauth/usage   (needs the user:profile scope)
//!   Codex:  GET https://chatgpt.com/backend-api/wham/usage
//! Tokens go to curl on stdin (`-H @-`), never in arguments.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use crate::store::{self, Account, Kind};
use crate::util::{DirLock, now, read_json, run, write_private};
use crate::{claude, codex};

const CLAUDE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CODEX_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
pub const RATE_LIMITED: &str = "rate limited; retrying later";
/// The provider rejected the token: renewed tokens do not get here, a revoked login does.
pub const SIGNED_OUT: &str = "signed out (401): sign in again";
/// The access token expired while no CLI ran on the account. Nothing is wrong: the CLI renews it
/// on its next run, and the read after that brings fresh numbers.
pub const IDLE: &str = "idle: token expired, usage updates when the CLI next runs on it";
/// Minimum seconds between two reads of one account, unless forced.
pub const FRESH_S: f64 = 600.0;
/// The wait after the first failed read; it doubles with each further failure, up to MAX_WAIT_S.
const FIRST_WAIT_S: f64 = 300.0;
const MAX_WAIT_S: f64 = 3600.0;

#[derive(Clone, Debug, Default)]
pub struct Window {
    pub label: String, // "5h", "wk", or "<n>h"/"<n>d"
    pub percent: Option<f64>,
    pub resets_at: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct Reading {
    pub read_at: Option<f64>,
    pub windows: Vec<Window>,
    pub error: Option<String>,
    pub tried_at: Option<f64>,
    pub retry_after: Option<f64>,
    /// Codex: rate-limit resets the account can still spend.
    pub resets_left: Option<u64>,
    /// Failed reads in a row; sets how long the next try waits.
    pub failures: u32,
}

impl Reading {
    /// Whether a read is allowed now: not while waiting after a failure, and not within
    /// FRESH_S of the last try unless `force`.
    fn due(&self, t: f64, force: bool) -> bool {
        if self.retry_after.is_some_and(|ra| t < ra) {
            return false;
        }
        force || self.tried_at.is_none_or(|tried| t - tried >= FRESH_S)
    }

    /// A limit whose reset time has passed is back at 0%.
    fn settle(mut self, t: f64) -> Reading {
        for w in &mut self.windows {
            if w.resets_at.is_some_and(|at| at <= t) {
                w.percent = Some(0.0);
                w.resets_at = None;
            }
        }
        self
    }
}

/// One row everywhere: a registered account, or a CLI login nobody registered.
#[derive(Clone, Debug)]
pub struct Entry {
    pub kind: Kind,
    pub account: Option<Account>,
    pub email: Option<String>,
    pub plan: Option<String>,
    /// The CLI's own login (unregistered, or adopted while it is still that login).
    pub is_login: bool,
    /// An adopted account whose email is no longer the CLI's login.
    pub stale: bool,
}

impl Entry {
    pub fn key(&self) -> String {
        match &self.account {
            Some(a) => a.id.clone(),
            None => format!("login-{}", self.kind.as_str()),
        }
    }

    /// Whether new shells use it.
    pub fn is_default(&self) -> bool {
        match store::default_for(self.kind) {
            Some(d) => self.account.as_ref().is_some_and(|a| a.id == d.id),
            None => self.is_login,
        }
    }

    /// The name commands take: the account's name, or `login` for a CLI login nobody named.
    pub fn selector(&self) -> &str {
        self.account.as_ref().map_or(store::LOGIN, |a| &a.name)
    }

    /// The name people see: the account's name, or `○ email` for an unregistered login.
    pub fn name(&self) -> String {
        match &self.account {
            Some(a) => a.name.clone(),
            None => format!("○ {}", self.email.as_deref().unwrap_or("?")),
        }
    }
}

/// The email of the login the CLI has (not a secret).
pub fn login_email(kind: Kind) -> Option<String> {
    match kind {
        Kind::Claude => claude::login_identity().map(|(email, _)| email),
        Kind::Codex => codex::read_auth(None).and_then(|i| i.email),
    }
}

/// Every account plus each CLI login nobody registered, Claude first.
pub fn entries() -> Vec<Entry> {
    let accounts = store::accounts();
    let mut v = Vec::new();
    for kind in Kind::ALL {
        // Only reads the Keychain for an unnamed Claude login; an adopted one keeps its plan.
        let login_email = login_email(kind);
        let adopted = store::adopted(kind, login_email.as_deref());
        let login_plan = if login_email.is_none() {
            None
        } else {
            match kind {
                Kind::Claude if adopted.is_none() => claude::read_oauth(None).and_then(|o| o.plan),
                Kind::Claude => None,
                Kind::Codex => codex::read_auth(None).and_then(|i| i.plan),
            }
        };
        // The CLI's own login is the same account as one already listed, and new shells do not
        // use it: a second row for it would only read as a duplicate.
        let twin = accounts
            .iter()
            .any(|a| a.kind == kind && !a.login && a.email.is_some() && a.email == login_email);
        let spare = twin && store::default_for(kind).is_some();
        if login_email.is_some() && adopted.is_none() && !spare {
            v.push(Entry {
                kind,
                account: None,
                email: login_email.clone(),
                plan: login_plan.clone(),
                is_login: true,
                stale: false,
            });
        }
        for a in accounts.iter().filter(|a| a.kind == kind) {
            let is_login = adopted.as_ref().is_some_and(|d| d.id == a.id);
            v.push(Entry {
                kind,
                account: Some(a.clone()),
                email: a.email.clone(),
                plan: if is_login {
                    login_plan.clone().or(a.plan.clone())
                } else {
                    a.plan.clone()
                },
                is_login,
                stale: a.login && !is_login,
            });
        }
    }
    v
}

/// The entry a process runs on: `store` is the account whose own store it was pointed at, None
/// for the CLI's own login.
pub fn entry_for<'a>(entries: &'a [Entry], kind: Kind, store: Option<&Account>) -> Option<&'a Entry> {
    entries.iter().find(|e| {
        e.kind == kind
            && match store {
                Some(s) => e.account.as_ref().is_some_and(|a| a.id == s.id),
                None => e.is_login,
            }
    })
}

/// One row of `hacc usage --json`. Times are Unix seconds. The README lists the fields.
pub fn json(e: &Entry, r: &Reading) -> Value {
    let secs = |t: Option<f64>| t.map(|t| t.round() as i64);
    let windows: Vec<Value> = r
        .windows
        .iter()
        .map(|w| json!({"label": w.label, "percent": w.percent, "resets_at": secs(w.resets_at)}))
        .collect();
    json!({
        "kind": e.kind.as_str(),
        "name": e.selector(),
        "default": e.is_default(),
        "windows": windows,
        "read_at": secs(r.read_at),
        "error": r.error,
        "named": e.account.is_some(),
        "email": e.email,
        "plan": e.plan,
        "org": e.account.as_ref().and_then(|a| a.org.clone()),
        "added_at": e.account.as_ref().and_then(|a| a.added_at),
        "adopted": e.account.as_ref().is_some_and(|a| a.login),
        "is_login": e.is_login,
        "stale": e.stale,
        "resets_left": r.resets_left,
    })
}

/// The fullest usage window: (label, percent).
pub fn peak(r: &Reading) -> Option<(String, f64)> {
    r.windows
        .iter()
        .filter_map(|w| Some((w.label.clone(), w.percent?)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

fn cache_path(key: &str) -> PathBuf {
    store::root().join("usage").join(format!("{key}.json"))
}

/// Drops an account's cached reading.
pub fn forget(a: &store::Account) {
    let _ = std::fs::remove_file(cache_path(&a.id));
}

pub fn cached(e: &Entry) -> Reading {
    let Some(v) =
        read_json(&cache_path(&e.key())).filter(|v| v["email"].is_null() || v["email"].as_str() == e.email.as_deref())
    else {
        return Reading::default();
    };
    let windows = v["windows"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|w| Window {
                    label: w["label"].as_str().unwrap_or("?").into(),
                    percent: w["percent"].as_f64(),
                    resets_at: w["resets_at"].as_f64(),
                })
                .collect()
        })
        .unwrap_or_default();
    Reading {
        read_at: v["read_at"].as_f64(),
        windows,
        error: v["error"].as_str().map(String::from),
        tried_at: v["tried_at"].as_f64(),
        retry_after: v["retry_after"].as_f64(),
        resets_left: v["resets_left"].as_u64(),
        failures: v["failures"].as_u64().unwrap_or(0) as u32,
    }
    .settle(now())
}

fn save(e: &Entry, r: &Reading) {
    store::ensure_root();
    let windows: Vec<Value> = r
        .windows
        .iter()
        .map(|w| json!({"label": w.label, "percent": w.percent, "resets_at": w.resets_at}))
        .collect();
    let v = json!({"email": e.email, "read_at": r.read_at, "windows": windows, "error": r.error, "tried_at": r.tried_at, "retry_after": r.retry_after, "resets_left": r.resets_left, "failures": r.failures});
    write_private(&cache_path(&e.key()), v.to_string().as_bytes());
}

/// The `exp` claim of a JWT (seconds since the epoch). Reads the payload only; nothing is verified.
fn jwt_exp(token: &str) -> Option<f64> {
    let payload = crate::util::b64url_decode(token.split('.').nth(1)?)?;
    serde_json::from_slice::<Value>(&payload).ok()?["exp"].as_f64()
}

/// A response: HTTP status, JSON body, and the Retry-After seconds if the server sent them.
struct Response {
    code: u16,
    body: Value,
    retry_after: Option<f64>,
}

/// GET with headers on curl's stdin.
fn get(url: &str, headers: &[(&str, &str)]) -> Option<Response> {
    let mut h = String::new();
    for (k, v) in headers {
        h.push_str(&format!("{k}: {v}\n"));
    }
    h.push_str(&format!("User-Agent: hacc/{}\n", env!("CARGO_PKG_VERSION")));
    let (_, out) = run(
        Command::new("curl").args([
            "-s",
            "-m",
            "8",
            "--proto",
            "=https",
            "-w",
            "\n%{http_code} %header{retry-after}",
            "-H",
            "@-",
            url,
        ]),
        Some(h.as_bytes()),
    );
    let text = String::from_utf8_lossy(&out);
    let (body, status) = text.rsplit_once('\n')?;
    let mut status = status.split_whitespace();
    Some(Response {
        code: status.next()?.parse().ok()?,
        retry_after: status.next().and_then(|s| s.parse().ok()),
        body: serde_json::from_str(body).unwrap_or(Value::Null),
    })
}

/// Seconds since the epoch for an RFC 3339 time like 2026-12-07T15:00:00.12+00:00.
pub fn parse_time(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let mut i = 19;
    let mut frac = 0.0;
    if b.get(i) == Some(&b'.') {
        let start = i;
        i += 1;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        frac = s[start..i].parse::<f64>().unwrap_or(0.0);
    }
    let offset = match b.get(i) {
        Some(b'Z') | None => 0,
        Some(sign @ (b'+' | b'-')) => {
            let o = n(i + 1..i + 3)? * 3600 + n(i + 4..i + 6)? * 60;
            if *sign == b'+' { o } else { -o }
        }
        _ => return None,
    };
    // Days from civil (Howard Hinnant's algorithm).
    let (y2, m2) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + h * 3600 + mi * 60 + se - offset) as f64 + frac)
}

/// Claude's limits as the API lists them (`limits`: weekly, model-scoped weekly like Fable, and
/// the 5-hour session when it applies). Older responses only have `five_hour` / `seven_day`.
/// A limit that does not apply comes as null and is left out, not shown as 0%.
fn claude_windows(v: &Value) -> Vec<Window> {
    let time = |o: &Value| o["resets_at"].as_str().and_then(parse_time).or(o["resets_at"].as_f64());
    let mut w = Vec::new();
    if let Some(limits) = v["limits"].as_array() {
        for l in limits {
            let group = l["group"].as_str().unwrap_or("");
            let base = match group {
                "weekly" => "wk".to_string(),
                g if g.contains("five") || g.contains("session") || g.contains("hour") => "5h".to_string(),
                g => g.to_string(),
            };
            let label = match l["scope"]["model"]["display_name"].as_str() {
                Some(m) if group == "weekly" => m.to_lowercase(),
                Some(m) => format!("{base} {}", m.to_lowercase()),
                None => base,
            };
            w.push(Window {
                label,
                percent: l["percent"].as_f64(),
                resets_at: time(l),
            });
        }
    }
    if w.is_empty() {
        for (key, label) in [("five_hour", "5h"), ("seven_day", "wk")] {
            let o = &v[key];
            if o.is_object() {
                let pct = o["utilization"].as_f64().or(o["used_percentage"].as_f64());
                w.push(Window {
                    label: label.into(),
                    percent: pct,
                    resets_at: time(o),
                });
            }
        }
    }
    // 5h first, then weekly, then model limits.
    w.sort_by_key(|x| match x.label.as_str() {
        "5h" => 0,
        "wk" => 1,
        _ => 2,
    });
    w
}

fn codex_windows(v: &Value) -> Vec<Window> {
    let mut w = Vec::new();
    for key in ["primary_window", "secondary_window"] {
        let o = &v["rate_limit"][key];
        if !o.is_object() {
            continue;
        }
        let secs = o["limit_window_seconds"].as_f64().unwrap_or(0.0);
        let label = match secs as u64 {
            18000 => "5h".to_string(),
            604800 => "wk".to_string(),
            s if s >= 86400 => format!("{}d", s / 86400),
            s => format!("{}h", (s / 3600).max(1)),
        };
        w.push(Window {
            label,
            percent: o["used_percent"].as_f64(),
            resets_at: o["reset_at"].as_f64(),
        });
    }
    w
}

/// What one read attempt came to.
enum Outcome {
    Read {
        windows: Vec<Window>,
        resets_left: Option<u64>,
    },
    /// The provider refused or could not be reached; `wait` is a Retry-After it sent.
    Failed { error: String, wait: Option<f64> },
    /// No request was made (no login, expired token): try again at the normal pace.
    Skipped(String),
}

/// One request to the provider for `e`.
fn fetch(e: &Entry, t: f64) -> Outcome {
    use Outcome::*;
    let sent = match e.kind {
        Kind::Claude => match claude::read_oauth(e.account.as_ref()) {
            None => return Skipped("no login found".into()),
            Some(o) if o.expires_at.is_some_and(|x| x < t + 60.0) => {
                return Skipped(IDLE.into());
            }
            Some(o) => get(
                CLAUDE_URL,
                &[
                    ("Authorization", &format!("Bearer {}", o.access_token)),
                    ("anthropic-beta", "oauth-2025-04-20"),
                ],
            ),
        },
        Kind::Codex => match codex::read_auth(e.account.as_ref()) {
            Some(codex::Ident {
                access_token: Some(tok),
                account_id,
                ..
            }) => {
                if jwt_exp(&tok).is_some_and(|x| x < t + 60.0) {
                    return Skipped(IDLE.into());
                }
                let bearer = format!("Bearer {tok}");
                let id = account_id.unwrap_or_default();
                let mut h = vec![("Authorization", bearer.as_str())];
                if !id.is_empty() {
                    h.push(("ChatGPT-Account-Id", id.as_str()));
                }
                get(CODEX_URL, &h)
            }
            _ => return Skipped("no login found".into()),
        },
    };
    let Some(x) = sent else {
        return Failed {
            error: "unreachable".into(),
            wait: None,
        };
    };
    let error = match x.code {
        200 => {
            let windows = match e.kind {
                Kind::Claude => claude_windows(&x.body),
                Kind::Codex => codex_windows(&x.body),
            };
            if windows.is_empty() {
                "the provider sent no limits".to_string()
            } else {
                let resets_left = x.body["rate_limit_reset_credits"]["available_count"].as_u64();
                return Read { windows, resets_left };
            }
        }
        401 => SIGNED_OUT.into(),
        403 => "this login cannot read usage (403)".into(),
        429 => RATE_LIMITED.into(),
        code => format!("HTTP {code}"),
    };
    Failed {
        error,
        wait: x.retry_after,
    }
}

/// Reads usage for `e` if a read is due (or `force`, which still honours a wait after a failure).
/// Returns the reading to show. Never runs two reads of one account at once.
pub fn refresh(e: &Entry, force: bool) -> Reading {
    let t = now();
    if e.stale {
        return Reading {
            error: Some("adopted login is no longer the CLI's login".into()),
            ..Default::default()
        };
    }
    let r = cached(e);
    if !r.due(t, force) {
        return r;
    }
    store::ensure_root();
    let Some(_reading) = DirLock::take(cache_path(&e.key()).with_extension("lock"), 30, 0) else {
        return cached(e);
    };
    // Someone may have finished a read while we took the lock.
    let mut r = cached(e);
    if !r.due(t, force) {
        return r;
    }
    r.tried_at = Some(t);
    r.retry_after = None;
    let outcome = fetch(e, t);
    let reached = !matches!(outcome, Outcome::Skipped(_));
    match outcome {
        Outcome::Read { windows, resets_left } => {
            r.windows = windows;
            r.resets_left = resets_left;
            r.read_at = Some(t);
            r.error = None;
            r.failures = 0;
        }
        Outcome::Failed { error, wait } => {
            r.failures += 1;
            let backoff = (FIRST_WAIT_S * 2f64.powi(r.failures as i32 - 1)).min(MAX_WAIT_S);
            r.retry_after = Some(t + backoff.max(wait.unwrap_or(0.0).min(MAX_WAIT_S)));
            r.error = Some(error);
        }
        Outcome::Skipped(why) => r.error = Some(why),
    }
    save(e, &r);
    if reached {
        crate::retro::read(e, &r);
    }
    r.settle(t)
}

/// Starts one background `hacc _refresh` if any account is due for a read. Returns at once.
pub fn refresh_in_background(entries: &[Entry]) {
    let t = now();
    if !entries.iter().any(|e| !e.stale && cached(e).due(t, false)) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    use std::os::unix::process::CommandExt;
    let _ = Command::new(exe)
        .arg("_refresh")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
}

/// `hacc _refresh`: reads every account that is due, one refresher at a time.
pub fn refresh_due() {
    store::ensure_root();
    let Some(_one) = DirLock::take(store::root().join("usage").join("refresher.lock"), 120, 0) else {
        return;
    };
    for e in entries() {
        refresh(&e, false);
    }
}

/// "5h 12% · wk 40%" (with "?" for missing numbers).
pub fn short(r: &Reading) -> String {
    if r.windows.is_empty() {
        return if r.error.is_some() {
            "usage ?".into()
        } else {
            String::new()
        };
    }
    r.windows
        .iter()
        .map(|w| {
            format!(
                "{} {}",
                w.label,
                w.percent.map(|p| format!("{p:.0}%")).unwrap_or_else(|| "?".into())
            )
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// "3h 20m", "2d 4h".
fn span(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    let (d, h, m) = (s / 86400, s % 86400 / 3600, s % 3600 / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

pub fn until(at: f64) -> String {
    span(at - now())
}

pub fn ago(at: f64) -> String {
    if now() - at < 60.0 {
        "just now".into()
    } else {
        format!("{} ago", span(now() - at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(parse_time("2026-12-07T15:00:00+00:00"), Some(1_796_655_600.0));
        assert_eq!(parse_time("2026-12-07T16:00:00.5+01:00"), Some(1_796_655_600.5));
    }

    #[test]
    fn windows() {
        let c = serde_json::json!({"five_hour": {"utilization": 12.0, "resets_at": "1970-01-01T01:00:00Z"}, "seven_day": {"utilization": 40.0}});
        let w = claude_windows(&c);
        assert_eq!(
            (w[0].label.as_str(), w[0].percent, w[0].resets_at),
            ("5h", Some(12.0), Some(3600.0))
        );
        assert_eq!(w[1].label, "wk");
        let x = serde_json::json!({"rate_limit": {"primary_window": {"used_percent": 3, "limit_window_seconds": 18000, "reset_at": 10},
            "secondary_window": {"used_percent": 50, "limit_window_seconds": 604800}}});
        let w = codex_windows(&x);
        assert_eq!(
            (w[0].label.as_str(), w[1].label.as_str(), w[1].percent),
            ("5h", "wk", Some(50.0))
        );
        let r = Reading {
            windows: w,
            ..Default::default()
        };
        assert_eq!(short(&r), "5h 3% · wk 50%");
    }

    #[test]
    fn claude_limits() {
        let v = serde_json::json!({
            "five_hour": null,
            "seven_day": {"utilization": 15.0},
            "limits": [
                {"kind": "weekly_scoped", "group": "weekly", "percent": 13, "resets_at": "1970-01-01T01:00:00Z",
                 "scope": {"model": {"id": null, "display_name": "Fable"}}},
                {"kind": "weekly_all", "group": "weekly", "percent": 15, "resets_at": "1970-01-01T01:00:00Z", "scope": null}
            ]
        });
        let w = claude_windows(&v);
        let got: Vec<(&str, Option<f64>)> = w.iter().map(|x| (x.label.as_str(), x.percent)).collect();
        assert_eq!(got, vec![("wk", Some(15.0)), ("fable", Some(13.0))]);
        assert_eq!(w[0].resets_at, Some(3600.0));
        // No limits list and a null five_hour: only the weekly window, never a made-up 0%.
        let old = serde_json::json!({"five_hour": null, "seven_day": {"utilization": 12.0}});
        assert_eq!(claude_windows(&old).len(), 1);
    }
}
