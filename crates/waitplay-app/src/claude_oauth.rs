//! Claude Code's live 5-hour and 7-day limits, asked from Anthropic the way Claude Code's own `/usage` does:
//! `GET https://api.anthropic.com/api/oauth/usage` with the sign-in Claude Code keeps on this computer. Unlike the numbers Claude
//! Code hands to its status line (only while a session runs, only after a reply) this is current at any time. It is switched by the
//! setting `claudeLiveUsage`; when that is off nothing in this module touches a credential file or the network.
//!
//! What is read: the access token, its expiry and the plan name from `<claude dir>/.credentials.json` (on macOS first from the Keychain
//! item `Claude Code-credentials`). What is sent: that token to the one URL above, nowhere else. What is kept: the two percentages, their
//! reset times and the plan name, in memory and (with the other usage numbers) in `usage-cache.json`; never the token. The token is
//! never refreshed here (rotating Claude Code's refresh token could sign the user out of Claude Code). When it has expired, Claude Code is
//! asked to renew it itself by running `claude -p "/usage"` (a local command that makes no model request and renews the sign-in as a side
//! effect), at most once per half hour; until the file has a new token the status line's numbers are used.
//!
//! The endpoint rate-limits hard, so there is one request at a time on one background thread, at most one a minute while the notch is on
//! screen or a session runs (one per 5 minutes otherwise), `Retry-After` is honoured and 429/5xx/network errors back off exponentially.

use crate::usage::{parse_claude_rate_limits, Reading};
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use waitplay_core::now_ms;

pub const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const BETA_HEADER: &str = "oauth-2025-04-20";
/// Used for the `User-Agent` when `claude --version` cannot be run.
const FALLBACK_VERSION: &str = "2.1.325";
const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY: u64 = 256 * 1024;

/// One request per minute while the notch is on screen or a Claude Code session is running, one per five minutes otherwise.
pub const ACTIVE_INTERVAL_MS: i64 = 60_000;
pub const IDLE_INTERVAL_MS: i64 = 5 * 60_000;
/// The longest wait that exponential backoff alone produces, and the longest `Retry-After` that is believed.
const BACKOFF_CAP_MS: i64 = 30 * 60_000;
const RETRY_AFTER_CAP_MS: i64 = 60 * 60_000;
/// After a 401/403 the token is not tried again before this (Claude Code has to sign in or refresh first).
const REJECTED_MIN_MS: i64 = 5 * 60_000;
/// Without a usable sign-in the credentials are looked at again after this.
const RECHECK_MS: i64 = 30_000;
/// A token that expires within this is treated as expired.
const EXPIRY_MARGIN_MS: i64 = 30_000;
/// Claude Code is asked to renew an expired token at most this often.
const RENEW_RETRY_MS: i64 = 30 * 60_000;
const RENEW_TIMEOUT: Duration = Duration::from_secs(90);

// ── credentials ─────────────────────────────────────────────────────────────────────────────────────────────────────────

/// Claude Code's sign-in. `Debug` shows everything but the token.
pub struct Credentials {
    access_token: String,
    /// When the token expires, ms since the epoch.
    pub expires_at: Option<i64>,
    /// `pro`, `max`, `team`, ...
    pub subscription: Option<String>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials").field("access_token", &"<redacted>").field("expires_at", &self.expires_at).field("subscription", &self.subscription).finish()
    }
}

impl Credentials {
    #[cfg(any(windows, test))]
    pub fn new(access_token: &str, expires_at: Option<i64>, subscription: Option<&str>) -> Credentials {
        Credentials { access_token: access_token.to_string(), expires_at, subscription: subscription.map(str::to_string) }
    }

    /// The token has expired (or will within a moment).
    pub fn expired(&self, now: i64) -> bool {
        self.expires_at.is_some_and(|e| e <= now + EXPIRY_MARGIN_MS)
    }

    /// "Pro", "Max": the plan as Claude Code names it, capitalised.
    pub fn plan(&self) -> Option<String> {
        let s = self.subscription.as_deref()?.trim();
        let mut c = s.chars();
        let first = c.next()?;
        Some(first.to_uppercase().chain(c).collect())
    }
}

/// The JSON Claude Code stores (the file and the Keychain item): `{"claudeAiOauth": {"accessToken", "expiresAt" (ms), "subscriptionType"}}`.
pub fn parse_credentials(text: &str) -> Option<Credentials> {
    let v: Value = serde_json::from_str(text).ok()?;
    let o = v.get("claudeAiOauth")?;
    let token = o.get("accessToken")?.as_str()?.trim();
    // it goes into a header: only plain printable text can
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        return None;
    }
    let expires_at = o.get("expiresAt").and_then(Value::as_f64).filter(|n| n.is_finite() && *n > 0.0).map(|n| if n > 1e11 { n as i64 } else { (n * 1000.0) as i64 });
    let subscription = o.get("subscriptionType").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    Some(Credentials { access_token: token.to_string(), expires_at, subscription })
}

pub fn credentials_file(claude_dir: &Path) -> PathBuf {
    claude_dir.join(".credentials.json")
}

/// Claude Code's sign-in on this computer: the Keychain item on macOS, else `<claude dir>/.credentials.json`. None when there is none.
pub fn read_credentials(claude_dir: &Path) -> Option<Credentials> {
    if cfg!(target_os = "macos") {
        let found = waitplay_core::subprocess::output("security", &["find-generic-password", "-s", KEYCHAIN_SERVICE, "-w"], Duration::from_secs(5));
        if let Some(c) = found.and_then(|t| parse_credentials(&t)) {
            return Some(c);
        }
    }
    parse_credentials(&std::fs::read_to_string(credentials_file(claude_dir)).ok()?)
}

// ── the answer ──────────────────────────────────────────────────────────────────────────────────────────────────────────

/// The body of `/api/oauth/usage`: `five_hour` and `seven_day`, each `{"utilization": 0-100, "resets_at": ISO-8601}`. Anything else in
/// it (per-model windows, extra usage, ...) is ignored, and a window that lacks a usable `utilization` is left out. `utilization` is a
/// percentage, not a fraction (Anthropic reports 35.0 for 35 %), so it is never scaled.
pub fn parse_usage(body: &str, plan: Option<String>, now: i64) -> Option<Reading> {
    let v: Value = serde_json::from_str(body).ok()?;
    let mut r = parse_claude_rate_limits(&v, Some(now))?;
    r.plan = plan;
    Some(r)
}

// ── schedule ────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// The time between two requests when all goes well.
pub fn interval_ms(active: bool) -> i64 {
    if active {
        ACTIVE_INTERVAL_MS
    } else {
        IDLE_INTERVAL_MS
    }
}

/// How long to wait after the `failures`-th failure in a row (1-based): 1, 2, 4, 8, 16 minutes, then 30; never less than the
/// server's `Retry-After` (believed up to an hour).
pub fn failure_delay_ms(failures: u32, retry_after_secs: Option<u64>) -> i64 {
    let backoff = ACTIVE_INTERVAL_MS.saturating_mul(1i64 << failures.saturating_sub(1).min(10)).min(BACKOFF_CAP_MS);
    let asked = retry_after_secs.map_or(0, |s| i64::try_from(s).unwrap_or(i64::MAX).saturating_mul(1000).min(RETRY_AFTER_CAP_MS));
    backoff.max(asked)
}

/// `Retry-After` as a number of seconds (the HTTP-date form is not used by this endpoint and is ignored).
pub fn parse_retry_after(v: &str) -> Option<u64> {
    v.trim().parse::<u64>().ok()
}

// ── the request ─────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq, Eq)]
pub enum FetchError {
    /// An HTTP status other than 2xx and the seconds of `Retry-After`.
    Status(u16, Option<u64>),
    /// The connection failed (the kind only; nothing from the request).
    Transport(String),
    Body,
}

/// What the poller needs from the outside world: the sign-in, the Claude Code version and the one request.
pub trait Io {
    fn credentials(&self, claude_dir: &Path) -> Option<Credentials>;
    fn claude_version(&self) -> String;
    fn fetch(&self, token: &str, version: &str) -> Result<String, FetchError>;
    /// Lets Claude Code renew its own expired sign-in.
    fn renew(&self);
}

/// Where the Claude Code CLI is started from: our own data folder. It reads project settings (including hooks) from its working
/// directory, and the app may have been started inside any repository.
fn neutral_dir() -> std::path::PathBuf {
    let dir = waitplay_core::paths::app_support_dir();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub struct SystemIo;

/// "2.1.325" from "2.1.325 (Claude Code)".
fn parse_version(out: &str) -> Option<String> {
    let t = out.split_whitespace().next()?;
    (t.len() <= 24 && t.starts_with(|c: char| c.is_ascii_digit()) && t.bytes().all(|b| b.is_ascii_digit() || b == b'.' || b == b'-' || b.is_ascii_alphabetic())).then(|| t.to_string())
}

impl Io for SystemIo {
    fn credentials(&self, claude_dir: &Path) -> Option<Credentials> {
        read_credentials(claude_dir)
    }

    fn claude_version(&self) -> String {
        let program = if cfg!(windows) { "claude.cmd" } else { "claude" };
        waitplay_core::subprocess::output_in(program, &["--version"], Duration::from_secs(8), &neutral_dir()).and_then(|o| parse_version(&o)).unwrap_or_else(|| FALLBACK_VERSION.to_string())
    }

    fn renew(&self) {
        let program = if cfg!(windows) { "claude.cmd" } else { "claude" };
        if waitplay_core::subprocess::output_in(program, &["-p", "/usage"], RENEW_TIMEOUT, &neutral_dir()).is_none() {
            crate::wp_warn!("usage: asking Claude Code to renew its sign-in failed");
        }
    }

    fn fetch(&self, token: &str, version: &str) -> Result<String, FetchError> {
        let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(5)).timeout(REQUEST_TIMEOUT).redirects(0).build();
        let resp = agent
            .get(USAGE_URL)
            .set("Authorization", &format!("Bearer {}", token))
            .set("anthropic-beta", BETA_HEADER)
            .set("User-Agent", &format!("claude-code/{}", version))
            .set("Content-Type", "application/json")
            .call();
        match resp {
            Ok(r) => {
                let mut body = String::new();
                r.into_reader().take(MAX_BODY).read_to_string(&mut body).map_err(|_| FetchError::Body)?;
                Ok(body)
            }
            Err(ureq::Error::Status(code, r)) => Err(FetchError::Status(code, r.header("retry-after").and_then(parse_retry_after))),
            Err(ureq::Error::Transport(t)) => Err(FetchError::Transport(format!("{:?}", t.kind()))),
        }
    }
}

// ── the poller ──────────────────────────────────────────────────────────────────────────────────────────────────────────

/// How the last attempt went (shown in Settings, never any detail of the sign-in).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum State {
    /// The setting is off.
    #[default]
    Off,
    /// On, no request made yet.
    Waiting,
    Ok,
    /// Claude Code's sign-in was not found.
    NoSignIn,
    /// The token has expired; Claude Code renews it the next time it runs.
    Expired,
    /// 429: asked to slow down.
    Limited,
    /// 401/403.
    Rejected,
    /// Network or server trouble.
    Unavailable,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Off => "off",
            State::Waiting => "waiting",
            State::Ok => "ok",
            State::NoSignIn => "noSignIn",
            State::Expired => "expired",
            State::Limited => "limited",
            State::Rejected => "rejected",
            State::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub enabled: bool,
    /// The notch is on screen or a session is running: poll every minute instead of every five.
    pub active: bool,
    pub claude_dir: PathBuf,
}

#[derive(Default)]
pub struct Poller {
    last_attempt: Option<i64>,
    backoff_until: i64,
    recheck_at: i64,
    renew_at: i64,
    failures: u32,
    version: Option<String>,
    pub reading: Option<Reading>,
    pub state: State,
}

impl Poller {
    /// Does whatever is due at `now`; true when `reading` or `state` changed. Disabled: forgets everything and touches nothing.
    pub fn step(&mut self, now: i64, cfg: &Config, io: &dyn Io) -> bool {
        if !cfg.enabled {
            let changed = self.reading.is_some() || self.state != State::Off;
            *self = Poller::default();
            return changed;
        }
        let before = self.state;
        if self.state == State::Off {
            self.state = State::Waiting;
        }
        let due = self.last_attempt.map_or(true, |t| now >= t + interval_ms(cfg.active)) && now >= self.backoff_until && now >= self.recheck_at;
        if !due {
            return self.state != before;
        }
        let creds = match io.credentials(&cfg.claude_dir) {
            Some(c) => c,
            None => {
                self.recheck_at = now + RECHECK_MS;
                self.state = State::NoSignIn;
                return self.state != before;
            }
        };
        let mut creds = creds;
        if creds.expired(now) {
            self.recheck_at = now + RECHECK_MS;
            if now >= self.renew_at {
                self.renew_at = now + RENEW_RETRY_MS;
                io.renew();
                if let Some(c) = io.credentials(&cfg.claude_dir) {
                    creds = c;
                }
            }
            if creds.expired(now) {
                self.state = State::Expired;
                return self.state != before;
            }
        }
        let version = self.version.get_or_insert_with(|| io.claude_version()).clone();
        self.last_attempt = Some(now);
        let result = io.fetch(&creds.access_token, &version).map_err(Some).and_then(|body| parse_usage(&body, creds.plan(), now).ok_or(None));
        match result {
            Ok(reading) => {
                self.failures = 0;
                self.backoff_until = 0;
                self.reading = Some(reading);
                self.state = State::Ok;
            }
            Err(e) => {
                self.failures = self.failures.saturating_add(1);
                let (state, retry_after) = match e {
                    Some(FetchError::Status(429, ra)) => (State::Limited, ra),
                    Some(FetchError::Status(401 | 403, _)) => (State::Rejected, None),
                    Some(FetchError::Status(_, ra)) => (State::Unavailable, ra),
                    Some(FetchError::Transport(_) | FetchError::Body) | None => (State::Unavailable, None),
                };
                let mut delay = failure_delay_ms(self.failures, retry_after);
                if state == State::Rejected {
                    delay = delay.max(REJECTED_MIN_MS);
                }
                self.backoff_until = now + delay;
                self.state = state;
            }
        }
        true
    }
}

// ── the background thread ───────────────────────────────────────────────────────────────────────────────────────────────

struct Shared {
    cfg: Config,
    reading: Option<Reading>,
    state: State,
    started: bool,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared { cfg: Config { enabled: false, active: false, claude_dir: PathBuf::new() }, reading: None, state: State::Off, started: false });

fn shared() -> std::sync::MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells the worker what to do (cheap; called every second). The thread starts with the first call that enables it, and never in tests.
pub fn configure(cfg: Config) {
    let mut s = shared();
    let start = cfg.enabled && !s.started && !cfg!(test);
    s.cfg = cfg;
    if !s.cfg.enabled {
        s.reading = None;
        s.state = State::Off;
    }
    if start {
        s.started = true;
        drop(s);
        if std::thread::Builder::new().name("wp-claude-live".into()).spawn(worker).is_err() {
            shared().started = false;
            crate::wp_warn!("usage: could not start the live Claude limits thread");
        }
    }
}

/// The latest live reading and how the last attempt went.
pub fn snapshot() -> (Option<Reading>, State) {
    let s = shared();
    (s.reading.clone(), s.state)
}

fn worker() {
    let mut poller = Poller::default();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let cfg = shared().cfg.clone();
        let before = poller.state;
        let changed = poller.step(now_ms(), &cfg, &SystemIo);
        if changed {
            let mut s = shared();
            // the setting may have been switched off while a request was out: that answer is dropped
            if s.cfg.enabled {
                s.reading = poller.reading.clone();
                s.state = poller.state;
            }
            if poller.state != before {
                crate::wp_info!("usage: live Claude limits: {}", poller.state.as_str());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const NOW: i64 = 1_796_200_000_000;
    const BODY: &str = r#"{"five_hour":{"utilization":37.0,"resets_at":"2026-12-02T12:00:00.528743+00:00"},"seven_day":{"utilization":12.5,"resets_at":"2026-12-06T07:00:00+00:00"},"seven_day_opus":null,"seven_day_sonnet":{"utilization":3,"resets_at":null},"extra_usage":{"is_enabled":false}}"#;

    #[test]
    fn the_answer_is_read_as_percentages_with_iso_reset_times() {
        let r = parse_usage(BODY, Some("Pro".into()), NOW).unwrap();
        let (five, seven) = (r.five_hour.unwrap(), r.seven_day.unwrap());
        assert_eq!((five.used, five.minutes), (37.0, Some(300)));
        assert_eq!((seven.used, seven.minutes), (12.5, Some(10_080)));
        assert_eq!(five.resets_at, waitplay_core::rfc3339::parse_ms("2026-12-02T12:00:00Z").map(|t| t + 528));
        assert_eq!(seven.resets_at, waitplay_core::rfc3339::parse_ms("2026-12-06T07:00:00Z"));
        assert_eq!((r.captured_at, r.plan.as_deref()), (Some(NOW), Some("Pro")));
    }

    #[test]
    fn small_utilizations_are_percent_not_fractions() {
        // 0.4 means 0.4 %, not 40 %: Anthropic reports percentages
        let r = parse_usage(r#"{"five_hour":{"utilization":0.4,"resets_at":null},"seven_day":{"utilization":1,"resets_at":null}}"#, None, NOW).unwrap();
        assert_eq!((r.five_hour.unwrap().used, r.seven_day.unwrap().used), (0.4, 1.0));
        assert_eq!(r.five_hour.unwrap().resets_at, None);
    }

    #[test]
    fn missing_or_odd_fields_leave_that_window_out() {
        let only_five = parse_usage(r#"{"five_hour":{"utilization":10,"resets_at":"2026-12-02T12:00:00Z"},"seven_day":null}"#, None, NOW).unwrap();
        assert!(only_five.five_hour.is_some() && only_five.seven_day.is_none());
        let no_number = parse_usage(r#"{"five_hour":{"resets_at":"2026-12-02T12:00:00Z"},"seven_day":{"utilization":"x"}}"#, None, NOW);
        assert_eq!(no_number, None);
        let over = parse_usage(r#"{"five_hour":{"utilization":140}}"#, None, NOW).unwrap();
        assert_eq!(over.five_hour.unwrap().used, 100.0);
        assert_eq!(parse_usage("not json", None, NOW), None);
        assert_eq!(parse_usage(r#"{"error":{"type":"rate_limit_error"}}"#, None, NOW), None);
        assert_eq!(parse_usage("[]", None, NOW), None);
    }

    #[test]
    fn credentials_are_parsed_and_never_shown() {
        let c = parse_credentials(r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-SECRETSECRET","refreshToken":"sk-ant-ort01-OTHERSECRET","expiresAt":1796211026607,"subscriptionType":"pro"},"mcpOAuth":{}}"#).unwrap();
        assert_eq!((c.expires_at, c.plan().as_deref()), (Some(1_796_211_026_607), Some("Pro")));
        for shown in [format!("{:?}", c), format!("{:#?}", c)] {
            assert!(!shown.contains("SECRET") && !shown.contains("sk-ant"), "{}", shown);
            assert!(shown.contains("redacted"));
        }
        assert!(parse_credentials(r#"{"claudeAiOauth":{"accessToken":""}}"#).is_none());
        assert!(parse_credentials(r#"{"claudeAiOauth":{"accessToken":"a b"}}"#).is_none());
        assert!(parse_credentials(r#"{"claudeAiOauth":{"accessToken":"line\nbreak"}}"#).is_none());
        assert!(parse_credentials(r#"{"mcpOAuth":{}}"#).is_none());
        assert!(parse_credentials("garbage").is_none());
        assert_eq!(parse_credentials(r#"{"claudeAiOauth":{"accessToken":"t","expiresAt":1796211026}}"#).unwrap().expires_at, Some(1_796_211_026_000), "seconds are told from ms");
    }

    #[test]
    fn a_token_that_expired_or_is_about_to_is_expired() {
        let at = |e: Option<i64>| Credentials::new("t", e, None).expired(NOW);
        assert!(at(Some(NOW - 1)) && at(Some(NOW)) && at(Some(NOW + EXPIRY_MARGIN_MS)));
        assert!(!at(Some(NOW + EXPIRY_MARGIN_MS + 1)));
        assert!(!at(None), "without an expiry the token is tried");
    }

    #[test]
    fn backoff_doubles_to_a_cap_and_honours_retry_after() {
        let minutes = |n: u32| failure_delay_ms(n, None) / 60_000;
        assert_eq!((1..=7).map(minutes).collect::<Vec<_>>(), [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(failure_delay_ms(u32::MAX, None), BACKOFF_CAP_MS);
        assert_eq!(failure_delay_ms(1, Some(300)), 300_000, "Retry-After longer than the backoff wins");
        assert_eq!(failure_delay_ms(3, Some(30)), 240_000, "a shorter one does not shorten the backoff");
        assert_eq!(failure_delay_ms(1, Some(u64::MAX)), RETRY_AFTER_CAP_MS);
        assert_eq!((parse_retry_after(" 120 "), parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), parse_retry_after("-1")), (Some(120), None, None));
        assert_eq!((interval_ms(true), interval_ms(false)), (60_000, 300_000));
    }

    /// A scripted Io: counts what was asked and answers from a queue.
    struct Fake {
        creds: RefCell<Option<Credentials>>,
        answers: RefCell<Vec<Result<String, FetchError>>>,
        reads: Cell<u32>,
        fetches: Cell<u32>,
        tokens: RefCell<Vec<String>>,
        versions: Cell<u32>,
        renews: Cell<u32>,
        /// What the sign-in becomes when Claude Code is asked to renew it.
        after_renew: RefCell<Option<Credentials>>,
    }

    impl Fake {
        fn new(expires_at: Option<i64>, answers: Vec<Result<String, FetchError>>) -> Fake {
            Fake { creds: RefCell::new(Some(Credentials::new("tok", expires_at, Some("max")))), answers: RefCell::new(answers), reads: Cell::new(0), fetches: Cell::new(0), tokens: RefCell::new(vec![]), versions: Cell::new(0), renews: Cell::new(0), after_renew: RefCell::new(None) }
        }
    }

    impl Io for Fake {
        fn credentials(&self, _: &Path) -> Option<Credentials> {
            self.reads.set(self.reads.get() + 1);
            self.creds.borrow().as_ref().map(|c| Credentials::new(&c.access_token, c.expires_at, c.subscription.as_deref()))
        }
        fn claude_version(&self) -> String {
            self.versions.set(self.versions.get() + 1);
            "9.9.9".into()
        }
        fn renew(&self) {
            self.renews.set(self.renews.get() + 1);
            if let Some(c) = self.after_renew.borrow_mut().take() {
                *self.creds.borrow_mut() = Some(c);
            }
        }
        fn fetch(&self, token: &str, _: &str) -> Result<String, FetchError> {
            self.fetches.set(self.fetches.get() + 1);
            self.tokens.borrow_mut().push(token.to_string());
            let mut a = self.answers.borrow_mut();
            if a.is_empty() {
                Ok(BODY.to_string())
            } else {
                a.remove(0)
            }
        }
    }

    fn cfg(enabled: bool, active: bool) -> Config {
        Config { enabled, active, claude_dir: PathBuf::from("claude") }
    }

    #[test]
    fn switched_off_it_reads_no_credentials_and_makes_no_request() {
        let io = Fake::new(Some(NOW + 3_600_000), vec![]);
        let mut p = Poller::default();
        for i in 0..5 {
            assert!(!p.step(NOW + i * 120_000, &cfg(false, true), &io));
        }
        assert_eq!((io.reads.get(), io.fetches.get(), io.versions.get()), (0, 0, 0));
        assert_eq!((p.state, p.reading.is_some()), (State::Off, false));
        // switching it off again drops what it had
        assert!(p.step(NOW, &cfg(true, true), &io));
        assert!(p.reading.is_some());
        assert!(p.step(NOW + 1, &cfg(false, true), &io));
        assert_eq!((p.state, p.reading.is_some()), (State::Off, false));
        assert_eq!(io.fetches.get(), 1);
    }

    #[test]
    fn an_expired_token_is_renewed_by_claude_code_and_used_at_once() {
        let io = Fake::new(Some(NOW - 1), vec![]);
        *io.after_renew.borrow_mut() = Some(Credentials::new("renewed", Some(NOW + 3_600_000), Some("pro")));
        let mut p = Poller::default();
        assert!(p.step(NOW, &cfg(true, true), &io));
        assert_eq!((p.state, io.renews.get(), io.tokens.borrow().clone()), (State::Ok, 1, vec!["renewed".to_string()]));
        // a renewal that changes nothing is not repeated for half an hour
        let stuck = Fake::new(Some(NOW - 1), vec![]);
        let mut q = Poller::default();
        for i in 0..4 {
            q.step(NOW + i * RECHECK_MS, &cfg(true, true), &stuck);
        }
        assert_eq!((q.state, stuck.renews.get()), (State::Expired, 1));
        q.step(NOW + RENEW_RETRY_MS, &cfg(true, true), &stuck);
        assert_eq!(stuck.renews.get(), 2);
    }

    #[test]
    fn an_expired_token_skips_the_request_and_is_looked_at_again_later() {
        let io = Fake::new(Some(NOW - 1), vec![]);
        let mut p = Poller::default();
        assert!(p.step(NOW, &cfg(true, true), &io));
        assert_eq!((p.state, io.fetches.get(), io.reads.get(), io.renews.get()), (State::Expired, 0, 2, 1));
        assert!(!p.step(NOW + 10_000, &cfg(true, true), &io), "not read again at once");
        assert_eq!(io.reads.get(), 2);
        // Claude Code renewed the file
        *io.creds.borrow_mut() = Some(Credentials::new("fresh", Some(NOW + 3_600_000), None));
        assert!(p.step(NOW + RECHECK_MS, &cfg(true, true), &io));
        assert_eq!((p.state, io.fetches.get(), io.tokens.borrow().clone(), io.renews.get()), (State::Ok, 1, vec!["fresh".to_string()], 1));
        // no sign-in at all
        let none = Fake::new(None, vec![]);
        *none.creds.borrow_mut() = None;
        let mut q = Poller::default();
        q.step(NOW, &cfg(true, true), &none);
        assert_eq!((q.state, none.fetches.get()), (State::NoSignIn, 0));
    }

    #[test]
    fn requests_follow_the_interval_and_the_version_is_asked_once() {
        let io = Fake::new(Some(NOW + 3_600_000), vec![]);
        let mut p = Poller::default();
        assert!(p.step(NOW, &cfg(true, true), &io));
        assert!(!p.step(NOW + 59_000, &cfg(true, true), &io));
        assert_eq!(io.fetches.get(), 1);
        assert!(p.step(NOW + 60_000, &cfg(true, true), &io));
        assert_eq!(io.fetches.get(), 2);
        // idle: five minutes
        assert!(!p.step(NOW + 60_000 + 299_000, &cfg(true, false), &io));
        assert!(p.step(NOW + 60_000 + 300_000, &cfg(true, false), &io));
        assert_eq!((io.fetches.get(), io.versions.get()), (3, 1));
        let r = p.reading.as_ref().unwrap();
        assert_eq!((r.plan.as_deref(), r.captured_at), (Some("Max"), Some(NOW + 360_000)));
    }

    #[test]
    fn rate_limits_and_errors_back_off_and_recover() {
        let answers = vec![Err(FetchError::Status(429, Some(240))), Err(FetchError::Status(429, None)), Err(FetchError::Status(503, None)), Err(FetchError::Transport("Io".into()))];
        let io = Fake::new(Some(NOW + 36_000_000), answers);
        let mut p = Poller::default();
        let c = cfg(true, true);
        let mut t = NOW;
        assert!(p.step(t, &c, &io));
        assert_eq!(p.state, State::Limited);
        // Retry-After 240 s beats the one-minute backoff
        assert!(!p.step(t + 239_000, &c, &io));
        assert_eq!(io.fetches.get(), 1);
        t += 240_000;
        assert!(p.step(t, &c, &io));
        // second failure: 2 minutes
        assert!(!p.step(t + 119_000, &c, &io));
        t += 120_000;
        assert!(p.step(t, &c, &io));
        assert_eq!(p.state, State::Unavailable);
        // third: 4 minutes
        assert!(!p.step(t + 239_000, &c, &io));
        t += 240_000;
        assert!(p.step(t, &c, &io));
        assert_eq!((io.fetches.get(), p.reading.is_none()), (4, true));
        // fourth: 8 minutes, then success resets the schedule
        assert!(!p.step(t + 479_000, &c, &io));
        t += 480_000;
        assert!(p.step(t, &c, &io));
        assert_eq!((p.state, io.fetches.get()), (State::Ok, 5));
        assert!(p.step(t + 60_000, &c, &io), "back on the normal minute");
    }

    #[test]
    fn a_rejected_token_waits_five_minutes_and_a_garbled_body_counts_as_a_failure() {
        let io = Fake::new(Some(NOW + 36_000_000), vec![Err(FetchError::Status(401, None)), Ok("{}".into())]);
        let mut p = Poller::default();
        let c = cfg(true, true);
        p.step(NOW, &c, &io);
        assert_eq!(p.state, State::Rejected);
        assert!(!p.step(NOW + 299_000, &c, &io));
        assert!(p.step(NOW + 300_000, &c, &io));
        assert_eq!((p.state, p.reading.is_none()), (State::Unavailable, true));
    }

    #[test]
    fn the_version_comes_from_claude_dash_dash_version() {
        assert_eq!(parse_version("2.1.325 (Claude Code)\n").as_deref(), Some("2.1.325"));
        assert_eq!(parse_version("claude: command not found"), None);
        assert_eq!(parse_version(""), None);
    }
}
