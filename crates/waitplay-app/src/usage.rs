//! Usage limits of Claude Code and Codex (the 5-hour and the 7-day window). Claude Code's live limits are asked from Anthropic (see
//! `claude_oauth`, switched by the setting `claudeLiveUsage`); everything else is read from local files only and no login token is touched.
//!
//! * Claude Code hands its rate limits to its status line command (JSON on stdin, field `rate_limits`). `waitplay-hook statusline`
//!   keeps the latest numbers in `claude-rate-limits.json`; this module installs that command into `~/.claude/settings.json`
//!   (only when the user has no status line of their own, and never over one) with a `refreshInterval`, so Claude Code re-runs it every
//!   few seconds while a session is open and the file's time doubles as a heartbeat, and reads the file.
//! * Codex records `rate_limits` in the `token_count` events of its session logs (`~/.codex/sessions/**/rollout-*.jsonl`).
//!
//! The sources are polled once a second ([`tick`]) and only re-read when their modification time changed; the view says whether a
//! number is live (`stale`) and how old it is (`ago`). The last readings are cached in `usage-cache.json` so Settings can still show
//! them when the source is unavailable.

use crate::claude_oauth;
use serde_json::{json, Map, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};
use waitplay_core::{now_ms, paths};

/// Claude Code re-runs the status line command every this many seconds (`refreshInterval`, minimum 1) while a session is open. Its
/// numbers only change with a reply, but the run keeps `capturedAt` current, which is how "a session is reporting" is told from "the
/// last numbers seen".
pub const STATUSLINE_REFRESH_SECS: u64 = 5;
/// Older than this (several missed runs) a Claude Code reading is no longer live; Codex only writes after a reply, so it is given longer.
const CLAUDE_STALE_MS: i64 = 60_000;
/// A live reading (asked from Anthropic every minute or five) is current for this long after it was taken; it outlasts the longest
/// normal wait between two requests, and a longer silence (token expired, rate limited) makes it stale.
const LIVE_STALE_MS: i64 = 7 * 60_000;
const CODEX_STALE_MS: i64 = 30 * 60_000;
/// The cache file is rewritten for the same numbers at most this often (a heartbeat would rewrite it every few seconds).
const CACHE_REFRESH_MS: i64 = 5 * 60_000;
/// Codex's session folders are listed again after this long, and the newest log is read again after this long once it has changed.
const CODEX_RESCAN: Duration = Duration::from_secs(10);
const CODEX_REREAD: Duration = Duration::from_secs(3);
/// Newest Codex session folders (days) and files looked at, and how much of the end of each file is scanned.
const CODEX_DAYS: usize = 4;
const CODEX_FILES: usize = 40;
const CODEX_TAIL_BYTES: u64 = 1024 * 1024;

// ── readings ────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    /// Percent of the allowance used, 0..=100.
    pub used: f64,
    /// When the window resets, ms since the epoch.
    pub resets_at: Option<i64>,
    /// The length of the window in minutes (Claude Code: 300 and 10080; Codex reports its own, a monthly plan has 43200).
    pub minutes: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Reading {
    pub five_hour: Option<Window>,
    pub seven_day: Option<Window>,
    /// When the numbers were reported, ms since the epoch.
    pub captured_at: Option<i64>,
    pub plan: Option<String>,
}

impl Reading {
    fn has_window(&self) -> bool {
        self.five_hour.is_some() || self.seven_day.is_some()
    }

    fn to_json(&self) -> Value {
        let w = |w: &Option<Window>| w.map(|w| json!({ "used": w.used, "resetsAt": w.resets_at, "minutes": w.minutes }));
        json!({ "fiveHour": w(&self.five_hour), "sevenDay": w(&self.seven_day), "capturedAt": self.captured_at, "plan": self.plan })
    }

    fn from_json(v: &Value) -> Option<Reading> {
        let w = |k: &str| {
            let o = v.get(k)?;
            Some(Window { used: percent(o.get("used")?)?, resets_at: o.get("resetsAt").and_then(Value::as_i64), minutes: o.get("minutes").and_then(Value::as_i64) })
        };
        let r = Reading {
            five_hour: w("fiveHour"),
            seven_day: w("sevenDay"),
            captured_at: v.get("capturedAt").and_then(Value::as_i64),
            plan: v.get("plan").and_then(Value::as_str).map(str::to_string),
        };
        r.has_window().then_some(r)
    }
}

/// A percentage given as a number or a numeric string, kept inside 0..=100.
fn percent(v: &Value) -> Option<f64> {
    let n = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    n.is_finite().then(|| n.clamp(0.0, 100.0))
}

/// Epoch seconds (or milliseconds), as a number or a string, or an RFC 3339 timestamp; as ms.
fn time_ms(v: &Value) -> Option<i64> {
    let from_number = |n: f64| {
        if !n.is_finite() || n <= 0.0 {
            None
        } else if n > 1e11 {
            Some(n as i64)
        } else {
            Some((n * 1000.0) as i64)
        }
    };
    match v {
        Value::Number(n) => from_number(n.as_f64()?),
        Value::String(s) => match s.trim().parse::<f64>() {
            Ok(n) => from_number(n),
            Err(_) => waitplay_core::rfc3339::parse_ms(s.trim()),
        },
        _ => None,
    }
}

// ── Claude Code ─────────────────────────────────────────────────────────────────────────────────────────────────────────

fn claude_window(rate_limits: &Value, key: &str, minutes: i64) -> Option<Window> {
    let w = rate_limits.get(key)?;
    let used = w.get("used_percentage").or_else(|| w.get("utilization")).and_then(percent)?;
    Some(Window { used, resets_at: w.get("resets_at").and_then(time_ms), minutes: Some(minutes) })
}

/// The `rate_limits` object of Claude Code's status line input (`five_hour` and `seven_day`, each with `used_percentage` and
/// `resets_at`).
pub fn parse_claude_rate_limits(rate_limits: &Value, captured_at: Option<i64>) -> Option<Reading> {
    let r = Reading { five_hour: claude_window(rate_limits, "five_hour", 300), seven_day: claude_window(rate_limits, "seven_day", 10_080), captured_at, plan: None };
    r.has_window().then_some(r)
}

/// The file `waitplay-hook statusline` writes: `{"capturedAt": ms, "rateLimits": {...}}`.
pub fn parse_claude_file(text: &str) -> Option<Reading> {
    let v: Value = serde_json::from_str(text).ok()?;
    parse_claude_rate_limits(v.get("rateLimits")?, v.get("capturedAt").and_then(Value::as_i64))
}

// ── Codex ───────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// A window of a given length goes to the 5-hour slot when it is a day or shorter, else to the 7-day slot. Without a length the
/// first window is the short one.
fn codex_slot(minutes: Option<i64>, primary: bool) -> bool {
    match minutes {
        Some(m) => m <= 24 * 60,
        None => primary,
    }
}

/// One line of a Codex session log: the rate limits of a `token_count` event, or None for any other line.
pub fn parse_codex_line(line: &str, fallback_ms: Option<i64>) -> Option<Reading> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("type")?.as_str()? != "event_msg" {
        return None;
    }
    let payload = v.get("payload")?;
    if payload.get("type")?.as_str()? != "token_count" {
        return None;
    }
    let limits = payload.get("rate_limits").filter(|l| l.is_object()).or_else(|| payload.get("info")?.get("rate_limits").filter(|l| l.is_object()))?;
    let seen = v.get("timestamp").and_then(time_ms).or(fallback_ms);
    let mut r = Reading { captured_at: seen, plan: limits.get("plan_type").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string), ..Reading::default() };
    for (key, primary) in [("primary", true), ("secondary", false)] {
        let Some(w) = limits.get(key).filter(|w| w.is_object()) else { continue };
        let Some(used) = w.get("used_percent").and_then(percent) else { continue };
        let resets_at = match w.get("resets_at").and_then(time_ms) {
            Some(t) => Some(t),
            // older logs: seconds from the moment of the event
            None => match (w.get("resets_in_seconds").and_then(Value::as_f64), seen) {
                (Some(s), Some(at)) if s.is_finite() && s >= 0.0 => Some(at + (s * 1000.0) as i64),
                _ => None,
            },
        };
        let minutes = w.get("window_minutes").and_then(Value::as_i64);
        let slot = if codex_slot(minutes, primary) { &mut r.five_hour } else { &mut r.seven_day };
        if slot.is_none() {
            *slot = Some(Window { used, resets_at, minutes });
        }
    }
    r.has_window().then_some(r)
}

/// The newest reading in the text of (the end of) a session log.
pub fn latest_in_log(text: &str, fallback_ms: Option<i64>) -> Option<Reading> {
    text.lines().rev().filter(|l| l.contains("rate_limits")).find_map(|l| parse_codex_line(l, fallback_ms))
}

fn read_tail(path: &Path, max: u64) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    if start == 0 {
        return Some(text);
    }
    // the cut usually lands inside a line: drop it
    text.find('\n').map(|i| text[i + 1..].to_string())
}

fn collect_rollouts(dir: &Path, depth: u32, budget: &mut usize, out: &mut Vec<(PathBuf, SystemTime)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut subs = Vec::new();
    let mut found = false;
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            subs.push(p);
        } else if name.starts_with("rollout-") && name.ends_with(".jsonl") {
            if let Ok(m) = e.metadata().and_then(|m| m.modified()) {
                out.push((p, m));
                found = true;
            }
        }
    }
    if found {
        *budget = budget.saturating_sub(1);
    }
    if depth >= 4 {
        return;
    }
    // folders are named by year, month and day: newest first
    subs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    for s in subs {
        if *budget == 0 {
            break;
        }
        collect_rollouts(&s, depth + 1, budget, out);
    }
}

/// The newest session logs under `sessions_dir`, newest first.
fn scan_codex(sessions_dir: &Path) -> Vec<(PathBuf, SystemTime)> {
    let mut files = Vec::new();
    let mut budget = CODEX_DAYS;
    collect_rollouts(sessions_dir, 0, &mut budget, &mut files);
    files.sort_by(|a, b| b.1.cmp(&a.1));
    files.truncate(CODEX_FILES);
    files
}

/// The newest rate-limit reading in the tails of the given session logs (newest first).
fn read_codex(files: &[(PathBuf, SystemTime)]) -> Option<Reading> {
    let mut best: Option<Reading> = None;
    let mut hits = 0;
    for (path, modified) in files {
        let fallback = modified.duration_since(SystemTime::UNIX_EPOCH).ok().map(|d| d.as_millis() as i64);
        let Some(r) = read_tail(path, CODEX_TAIL_BYTES).and_then(|t| latest_in_log(&t, fallback)) else { continue };
        if best.as_ref().map_or(true, |b| r.captured_at.unwrap_or(0) > b.captured_at.unwrap_or(0)) {
            best = Some(r);
        }
        // a file written to later can still hold an older reading than the next one: compare a few
        hits += 1;
        if hits >= 3 {
            break;
        }
    }
    best
}

/// Codex's part of the polled state: the logs are listed now and then, and the tail of the newest one is only read when that log
/// (or the list) changed.
#[derive(Default)]
struct CodexState {
    scanned: Option<Instant>,
    newest: Option<(PathBuf, SystemTime)>,
    reading: Option<Reading>,
    loaded: bool,
    /// Tests: read a changed log at once.
    eager: bool,
}

impl CodexState {
    fn poll(&mut self, sessions_dir: &Path, force: bool) {
        let reread = if self.eager { Duration::ZERO } else { CODEX_REREAD };
        let age = self.scanned.map(|t| t.elapsed());
        let due = force || age.map_or(true, |a| a >= CODEX_RESCAN);
        let moved = age.map_or(false, |a| a >= reread) && self.newest.as_ref().map_or(false, |(p, m)| stamp(p).map(|s| s.0) != Some(*m));
        if !(due || moved) {
            return;
        }
        let files = scan_codex(sessions_dir);
        self.scanned = Some(Instant::now());
        let newest = files.first().cloned();
        if self.loaded && !force && newest == self.newest {
            return;
        }
        self.newest = newest;
        self.reading = read_codex(&files);
        self.loaded = true;
    }
}

// ── Claude Code status line (settings.json) ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusLine {
    /// The user has no status line.
    Missing,
    /// Vibe Play's, pointing at the current hook executable, re-run on a timer.
    Ours,
    /// Vibe Play's, pointing at the current hook executable, but without a `refreshInterval` (installed by an earlier version).
    NoRefresh,
    /// Vibe Play's, pointing at another location (the app moved).
    Outdated,
    /// The user's own: never touched.
    Custom(String),
    /// settings.json cannot be read.
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Install {
    /// Written: added, repointed at this executable or given its `refreshInterval`.
    Added,
    Current,
    /// The user has a status line of their own and keeps it.
    KeptCustom,
}

/// Claude Code's `settings.json` in its configuration folder.
pub fn claude_settings_file(claude_dir: &Path) -> PathBuf {
    claude_dir.join("settings.json")
}

/// The command line for Claude Code's shell: double quotes with forward slashes on Windows (Git Bash and cmd accept both), single
/// quotes elsewhere.
fn statusline_command(hook_exe: &Path, windows: bool) -> Result<String, String> {
    let text = hook_exe.to_string_lossy();
    if windows {
        if let Some(c) = text.chars().find(|c| matches!(c, '"' | '$' | '`' | '%' | '!')) {
            return Err(format!("{} contains the character {} that a command line cannot quote; move Vibe Play to another folder", text, c));
        }
        Ok(format!("\"{}\" statusline", text.replace('\\', "/")))
    } else {
        Ok(format!("'{}' statusline", text.replace('\'', "'\\''")))
    }
}

fn wanted_command(hook_exe: &Path) -> Result<String, String> {
    statusline_command(hook_exe, cfg!(windows))
}

fn is_ours(command: &str) -> bool {
    command.contains("waitplay-hook") && command.contains(" statusline")
}

fn read_settings(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(json!({})),
        Ok(text) => serde_json::from_str::<Value>(&text).map_err(|e| format!("{} is not valid JSON ({})", path.display(), e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("cannot read {}: {}", path.display(), e)),
    }
}

fn write_settings(path: &Path, root: &Value) -> Result<(), String> {
    if path.exists() {
        let backup = path.with_extension("json.waitplay-backup");
        if !backup.exists() {
            std::fs::copy(path, &backup).map_err(|e| format!("cannot back up {} to {}: {}", path.display(), backup.display(), e))?;
        }
    }
    let body = serde_json::to_vec_pretty(root).map_err(|e| e.to_string())?;
    paths::write_atomic(path, &body).map_err(|e| format!("cannot write {}: {}", path.display(), e))
}

fn has_refresh(line: &Value) -> bool {
    line.get("refreshInterval").and_then(Value::as_f64).map_or(false, |n| n >= 1.0)
}

pub fn statusline_state(settings: &Path, hook_exe: &Path) -> StatusLine {
    let root = match read_settings(settings) {
        Ok(v) => v,
        Err(e) => return StatusLine::Error(e),
    };
    let Some(line) = root.get("statusLine").filter(|v| !v.is_null()) else { return StatusLine::Missing };
    let command = line.get("command").and_then(Value::as_str).unwrap_or("");
    if !is_ours(command) {
        let shown = if command.is_empty() { line.to_string() } else { command.to_string() };
        return StatusLine::Custom(shown);
    }
    match wanted_command(hook_exe) {
        Ok(w) if w == command => {
            if has_refresh(line) {
                StatusLine::Ours
            } else {
                StatusLine::NoRefresh
            }
        }
        _ => StatusLine::Outdated,
    }
}

/// Adds Vibe Play's status line when there is none, points an earlier one of ours at the current executable and gives it the
/// `refreshInterval` it lacks (a value the user set is kept, and so are the entry's other keys, such as `padding`). A status line of
/// the user's own is never replaced, wrapped or edited; an unreadable settings file is never overwritten.
pub fn statusline_install(settings: &Path, hook_exe: &Path) -> Result<Install, String> {
    let wanted = wanted_command(hook_exe)?;
    let state = statusline_state(settings, hook_exe);
    match &state {
        StatusLine::Ours => return Ok(Install::Current),
        StatusLine::Custom(_) => return Ok(Install::KeptCustom),
        StatusLine::Error(e) => return Err(e.clone()),
        StatusLine::Missing | StatusLine::Outdated | StatusLine::NoRefresh => {}
    }
    let mut root = read_settings(settings)?;
    let obj = root.as_object_mut().ok_or_else(|| format!("{} is not a JSON object", settings.display()))?;
    let mut line = match obj.get("statusLine") {
        Some(Value::Object(o)) if state != StatusLine::Missing => o.clone(),
        _ => Map::new(),
    };
    line.insert("type".into(), json!("command"));
    line.insert("command".into(), json!(wanted));
    if !has_refresh(&Value::Object(line.clone())) {
        line.insert("refreshInterval".into(), json!(STATUSLINE_REFRESH_SECS));
    }
    obj.insert("statusLine".into(), Value::Object(line));
    write_settings(settings, &root)?;
    Ok(Install::Added)
}

/// Removes Vibe Play's status line and nothing else.
pub fn statusline_remove(settings: &Path) -> Result<(), String> {
    if !settings.exists() {
        return Ok(());
    }
    let mut root = read_settings(settings)?;
    let ours = root.get("statusLine").and_then(|l| l.get("command")).and_then(Value::as_str).map_or(false, is_ours);
    if !ours {
        return Ok(());
    }
    if let Some(o) = root.as_object_mut() {
        o.remove("statusLine");
    }
    write_settings(settings, &root)
}

/// Called after Claude Code's hooks were installed: adds the status line too when that is possible. Never an error for the caller.
pub fn on_claude_connected(settings: &Path, hook_exe: &Path) {
    match statusline_install(settings, hook_exe) {
        Ok(Install::Added) => crate::wp_info!("usage: status line connected"),
        Ok(Install::Current) => {}
        Ok(Install::KeptCustom) => crate::wp_info!("usage: Claude Code has its own status line; left alone"),
        Err(e) => crate::wp_warn!("usage: status line not connected: {}", e),
    }
    refresh();
}

/// Called after Claude Code's hooks were removed.
pub fn on_claude_removed(settings: &Path) {
    if let Err(e) = statusline_remove(settings) {
        crate::wp_warn!("usage: status line not removed: {}", e);
    }
    refresh();
}

/// The Usage pane's "Disconnect" (Open Island's `uninstallClaudeUsageBridge`): takes out the status line Vibe Play added. A status line of
/// the user's own is never touched.
pub fn disable_claude() -> Result<(), String> {
    let r = statusline_remove(&claude_settings_file(&Paths::system().claude_dir));
    refresh();
    r
}

/// The Usage pane's "Enable" button.
pub fn enable_claude() -> Result<Install, String> {
    let exe = paths::sibling_exe("waitplay-hook");
    if !exe.is_file() {
        return Err(format!("waitplay-hook was not found at {}", exe.display()));
    }
    let r = statusline_install(&claude_settings_file(&Paths::system().claude_dir), &exe);
    refresh();
    r
}

// ── cache and view ──────────────────────────────────────────────────────────────────────────────────────────────────────

pub struct Paths {
    #[cfg_attr(not(windows), allow(dead_code))] // read by the Windows rules and the tests
    pub home: PathBuf,
    /// Claude Code's configuration folder (the folder chosen in Settings, else `CLAUDE_CONFIG_DIR`, else `~/.claude`).
    pub claude_dir: PathBuf,
    pub codex_home: PathBuf,
    pub claude_limits: PathBuf,
    pub cache: PathBuf,
    pub hook_exe: PathBuf,
    /// The setting `claudeLiveUsage`: ask Anthropic for Claude Code's live limits.
    pub claude_live: bool,
    /// The notch is shown (the setting `showWidget`): the live limits are then asked every minute instead of every five.
    pub widget_shown: bool,
}

impl Paths {
    pub fn system() -> Paths {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).filter(|h| !h.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let codex_home = std::env::var_os("CODEX_HOME").filter(|h| !h.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".codex"));
        let claude_dir = paths::claude_config_dir_effective(&home);
        let settings = waitplay_core::settings::Settings::load();
        Paths {
            home,
            codex_home,
            claude_dir,
            claude_limits: paths::claude_rate_limits_file(),
            cache: paths::app_support_dir().join("usage-cache.json"),
            hook_exe: paths::sibling_exe("waitplay-hook"),
            claude_live: settings.claude_live_usage,
            widget_shown: settings.show_widget,
        }
    }
}

fn load_cache(path: &Path) -> (Option<Reading>, Option<Reading>) {
    let Ok(text) = std::fs::read_to_string(path) else { return (None, None) };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return (None, None) };
    (v.get("claude").and_then(Reading::from_json), v.get("codex").and_then(Reading::from_json))
}

fn save_cache(path: &Path, claude: &Option<Reading>, codex: &Option<Reading>) {
    let doc = json!({ "claude": claude.as_ref().map(Reading::to_json), "codex": codex.as_ref().map(Reading::to_json) });
    let _ = paths::write_atomic(path, doc.to_string().as_bytes());
}

/// The reading to show and whether it comes from the cache: the newer of what was just read and what was saved.
fn resolve(fresh: Option<Reading>, cached: Option<Reading>) -> Option<(Reading, bool)> {
    match (fresh, cached) {
        (Some(f), Some(c)) => {
            if f.captured_at.unwrap_or(0) >= c.captured_at.unwrap_or(0) {
                Some((f, false))
            } else {
                Some((c, true))
            }
        }
        (Some(f), None) => Some((f, false)),
        (None, Some(c)) => Some((c, true)),
        (None, None) => None,
    }
}

/// Where the numbers shown for Claude Code come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Asked from Anthropic (`claude_oauth`).
    Live,
    /// Handed to the status line by a Claude Code session.
    StatusLine,
    /// The last numbers seen, from `usage-cache.json`.
    Cached,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::Live => "live",
            Source::StatusLine => "statusline",
            Source::Cached => "cached",
        }
    }

    fn stale_after_ms(self) -> i64 {
        match self {
            Source::Live => LIVE_STALE_MS,
            Source::StatusLine | Source::Cached => CLAUDE_STALE_MS,
        }
    }
}

/// The status line's reading (`line`: the reading, whether it came from the cache, and when its numbers were last seen to change: the
/// file's time is a heartbeat that moves every few seconds while a session is open, which says nothing about the numbers) and the live
/// one, merged per window: of two readings of a window the one taken last wins (a live one on a tie), but a window that has already
/// reset never beats one that has not. The result takes its source and time from the 5-hour window (else the 7-day one).
fn merge_claude(line: Option<(Reading, bool, i64)>, live: Option<&Reading>, now: i64) -> Option<(Reading, Source)> {
    let line_source = |cached: bool| if cached { Source::Cached } else { Source::StatusLine };
    let live = live.filter(|r| r.has_window());
    let (s, cached, numbers_at) = match (line, live) {
        (None, None) => return None,
        (Some((r, cached, _)), None) => return Some((r, line_source(cached))),
        (None, Some(l)) => return Some((l.clone(), Source::Live)),
        (Some(line), Some(_)) => line,
    };
    let l = live?;
    let live_at = l.captured_at.unwrap_or(0);
    let rank = |w: &Window, at: i64| (w.resets_at.map_or(true, |r| r > now), at);
    let pick = |from_live: Option<Window>, from_line: Option<Window>| -> Option<(Window, bool)> {
        match (from_live, from_line) {
            (Some(a), Some(b)) => Some(if rank(&a, live_at) >= rank(&b, numbers_at) { (a, true) } else { (b, false) }),
            (Some(a), None) => Some((a, true)),
            (None, Some(b)) => Some((b, false)),
            (None, None) => None,
        }
    };
    let five = pick(l.five_hour, s.five_hour);
    let seven = pick(l.seven_day, s.seven_day);
    let from_live = five.or(seven).map_or(true, |(_, live)| live);
    let merged = Reading {
        five_hour: five.map(|p| p.0),
        seven_day: seven.map(|p| p.0),
        captured_at: if from_live { l.captured_at } else { s.captured_at },
        plan: l.plan.clone().or(s.plan),
    };
    Some((merged, if from_live { Source::Live } else { line_source(cached) }))
}

/// "5h", "7d", "30d": the name of a window of `minutes`.
fn window_label(minutes: i64) -> String {
    if minutes > 0 && minutes % 1440 == 0 {
        format!("{}d", minutes / 1440)
    } else if minutes > 0 && minutes % 60 == 0 {
        format!("{}h", minutes / 60)
    } else {
        format!("{}m", minutes.max(1))
    }
}

/// "just now", "12 min ago", "2 h ago", "3 d ago".
fn ago_label(ms: i64) -> String {
    let m = ms.max(0) / 60_000;
    if m < 1 {
        "just now".to_string()
    } else if m < 60 {
        format!("{} min ago", m)
    } else if m < 24 * 60 {
        format!("{} h ago", m / 60)
    } else {
        format!("{} d ago", m / (24 * 60))
    }
}

/// A reading is live while it is younger than `limit`; one without a time cannot be shown to be.
fn is_stale(captured_at: Option<i64>, now: i64, limit: i64) -> bool {
    captured_at.map_or(true, |c| now - c > limit)
}

/// Per window: `key` (`fiveHour`/`sevenDay`: the slot), `label` and `minutes` (the real length: Codex's monthly plan is "30d"), `used`
/// and `resetsAt` as last reported, and `expired`: the window has reset since, so `used` is out of date (it is 0 now).
fn windows_json(r: &Reading, now: i64) -> Value {
    let one = |key: &str, default_minutes: i64, w: &Option<Window>| {
        let minutes = w.and_then(|w| w.minutes).unwrap_or(default_minutes);
        json!({
            "key": key, "label": window_label(minutes), "minutes": minutes, "used": w.map(|w| w.used), "resetsAt": w.and_then(|w| w.resets_at),
            "expired": w.and_then(|w| w.resets_at).map_or(false, |t| t <= now),
        })
    };
    json!([one("fiveHour", 300, &r.five_hour), one("sevenDay", 10_080, &r.seven_day)])
}

struct Agent<'a> {
    name: &'a str,
    detected: bool,
    reading: Option<(Reading, bool)>,
    /// Why there is no reading.
    reason: Option<String>,
    /// A caveat about the reading that is shown.
    note: Option<String>,
    /// "enable" or "repair": what the Settings button offers.
    action: Option<&'a str>,
    status_line: Option<&'a str>,
    /// How old a reading may be and still be called live.
    stale_after_ms: i64,
    /// Where the reading comes from (Claude Code only).
    source: Option<Source>,
    /// The state of the live request (Claude Code only): `{enabled, state, capturedAt}`.
    live: Option<Value>,
}

/// `stale`: the reading is not live (nothing has reported for a while); `ago` says how old it is ("2 h ago"), `capturedAt` when.
fn agent_json(a: Agent, now: i64) -> Value {
    let (windows, captured, cached, plan) = match &a.reading {
        Some((r, cached)) => (windows_json(r, now), r.captured_at, *cached, r.plan.clone()),
        None => (windows_json(&Reading::default(), now), None, false, None),
    };
    let stale = a.reading.is_some() && is_stale(captured, now, a.stale_after_ms);
    let ago = captured.filter(|_| a.reading.is_some()).map(|c| ago_label(now - c));
    json!({
        "name": a.name, "detected": a.detected, "available": a.reading.is_some(), "windows": windows, "capturedAt": captured,
        "stale": stale, "ago": ago, "cached": cached, "plan": plan, "reason": a.reason, "note": a.note, "action": a.action, "statusLine": a.status_line,
        "source": a.source.map(Source::as_str), "live": a.live,
    })
}

/// A file's modification time and size: what tells that it changed without opening it.
type Stamp = (SystemTime, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()))
}

/// Runs `read` and keeps its result when the file's stamp is not the one it was last read at (or `force`); true when it ran.
fn gated<T>(slot: &mut Option<(Option<Stamp>, T)>, now: Option<Stamp>, force: bool, read: impl FnOnce() -> T) -> bool {
    if !force && slot.as_ref().is_some_and(|(s, _)| *s == now) {
        return false;
    }
    *slot = Some((now, read()));
    true
}

/// Whether the cache file has to be written for `new`: other numbers than saved, or the same ones long after the saved time.
fn cache_differs(new: &Option<Reading>, old: &Option<Reading>) -> bool {
    match (new, old) {
        (None, None) => false,
        (Some(n), Some(o)) => {
            let same = Reading { captured_at: o.captured_at, ..n.clone() } == *o;
            !same || n.captured_at.unwrap_or(0) - o.captured_at.unwrap_or(0) >= CACHE_REFRESH_MS
        }
        _ => true,
    }
}

/// What was read from the files, each part kept until its file changes.
#[derive(Default)]
struct Sources {
    cache: Option<(Option<Reading>, Option<Reading>)>,
    claude: Option<(Option<Stamp>, Option<Reading>)>,
    line: Option<(Option<Stamp>, StatusLine)>,
    codex: CodexState,
    /// Give a status line of ours that lacks `refreshInterval` the one it needs (the running app; not a one-off read).
    auto_repair: bool,
    /// Claude Code's reading from Anthropic, how the last request went, and when the status line's numbers last changed.
    live: Option<Reading>,
    live_state: claude_oauth::State,
    numbers: Option<(Reading, i64)>,
}

impl Sources {
    /// Looks at the files (a stat each) and reads the ones that changed; `force` reads them all.
    fn poll(&mut self, p: &Paths, force: bool) {
        let settings = claude_settings_file(&p.claude_dir);
        if gated(&mut self.line, stamp(&settings), force, || statusline_state(&settings, &p.hook_exe)) && self.auto_repair && self.line.as_ref().is_some_and(|l| l.1 == StatusLine::NoRefresh) {
            match statusline_install(&settings, &p.hook_exe) {
                Ok(_) => crate::wp_info!("usage: status line now refreshes every {} s", STATUSLINE_REFRESH_SECS),
                Err(e) => crate::wp_warn!("usage: status line not updated: {}", e),
            }
            self.line = Some((stamp(&settings), statusline_state(&settings, &p.hook_exe)));
        }
        if gated(&mut self.claude, stamp(&p.claude_limits), force, || std::fs::read_to_string(&p.claude_limits).ok().and_then(|t| parse_claude_file(&t))) {
            if let Some(r) = self.claude.as_ref().and_then(|c| c.1.as_ref()) {
                let same = self.numbers.as_ref().is_some_and(|(p, _)| p.five_hour == r.five_hour && p.seven_day == r.seven_day);
                if !same {
                    self.numbers = Some((r.clone(), r.captured_at.unwrap_or(0)));
                }
            }
        }
        self.codex.poll(&p.codex_home.join("sessions"), force);
    }

    /// Describes both agents for the Settings page and the island at `now`.
    fn build(&mut self, p: &Paths, now: i64) -> Value {
        let (cached_claude, cached_codex) = self.cache.get_or_insert_with(|| load_cache(&p.cache)).clone();

        // Claude Code
        let line = self.line.as_ref().map_or(StatusLine::Missing, |l| l.1.clone());
        let claude_detected = p.claude_dir.exists();
        let fresh_claude = self.claude.as_ref().and_then(|c| c.1.clone());
        let line_reading = resolve(fresh_claude, cached_claude.clone()).map(|(r, cached)| {
            let at = match &self.numbers {
                Some((n, at)) if !cached && n.five_hour == r.five_hour && n.seven_day == r.seven_day => *at,
                _ => r.captured_at.unwrap_or(0),
            };
            (r, cached, at)
        });
        let claude = merge_claude(line_reading, if p.claude_live { self.live.as_ref() } else { None }, now);
        let (status_line, action): (&str, Option<&str>) = match &line {
            StatusLine::Missing => ("missing", Some("enable")),
            StatusLine::Outdated => ("outdated", Some("repair")),
            StatusLine::Ours => ("ours", None),
            StatusLine::NoRefresh => ("ours", Some("repair")),
            StatusLine::Custom(_) => ("custom", None),
            StatusLine::Error(_) => ("error", None),
        };
        let claude_stale = claude.as_ref().is_some_and(|(r, src)| is_stale(r.captured_at, now, src.stale_after_ms()));
        let (reason, note) = match (&claude, &line) {
            (Some((_, Source::Live)), _) => (None, None),
            (None, _) if !claude_detected => (Some("Claude Code was not found on this PC.".to_string()), None),
            (None, StatusLine::Custom(c)) => {
                let shown: String = c.chars().take(80).collect();
                (Some(format!("Claude Code already uses a status line of your own ({}). Vibe Play does not replace it, so it cannot see the limits.", shown)), None)
            }
            (None, StatusLine::Error(e)) => (Some(format!("Claude Code's settings could not be read: {}", e)), None),
            (None, StatusLine::Missing) => (Some("Not connected yet. Enable it so Claude Code reports its limits to Vibe Play.".to_string()), None),
            (None, StatusLine::Outdated) => (Some("The connection points to an old Vibe Play location. Repair it to read the limits.".to_string()), None),
            (None, StatusLine::Ours | StatusLine::NoRefresh) => (
                Some("Waiting for Claude Code. It reports limits after its next reply, only on Claude.ai Pro and Max plans. Restart sessions that were already open.".to_string()),
                None,
            ),
            (Some(_), StatusLine::Custom(_)) => (None, Some("These are the last numbers seen. Your own status line stops them from updating.".to_string())),
            (Some(_), StatusLine::Missing | StatusLine::Outdated) => (None, Some("These are the last numbers seen. Enable the connection to keep them current.".to_string())),
            (Some(_), StatusLine::Ours | StatusLine::NoRefresh) if claude_stale => (None, Some("No Claude Code session is reporting right now. These are the numbers from its last reply.".to_string())),
            _ => (None, None),
        };
        let live_state = if p.claude_live { self.live_state } else { claude_oauth::State::Off };
        let live_at = self.live.as_ref().filter(|_| p.claude_live).and_then(|r| r.captured_at);
        let claude_view = agent_json(
            Agent {
                name: "Claude Code",
                detected: claude_detected,
                reading: claude.as_ref().map(|(r, s)| (r.clone(), *s == Source::Cached)),
                reason,
                note,
                action: action.filter(|_| claude_detected),
                status_line: Some(status_line),
                stale_after_ms: claude.as_ref().map_or(CLAUDE_STALE_MS, |(_, s)| s.stale_after_ms()),
                source: claude.as_ref().map(|(_, s)| *s),
                live: Some(json!({ "enabled": p.claude_live, "state": live_state.as_str(), "capturedAt": live_at })),
            },
            now,
        );

        // Codex
        let codex_detected = p.codex_home.exists();
        let codex = resolve(self.codex.reading.clone(), cached_codex.clone());
        let reason = match (&codex, codex_detected) {
            (Some(_), _) => None,
            (None, false) => Some("Codex was not found on this PC.".to_string()),
            (None, true) => Some("Codex has not recorded its limits yet. It does after a reply, when signed in with a ChatGPT plan.".to_string()),
        };
        let codex_view = agent_json(Agent { name: "Codex", detected: codex_detected, reading: codex.clone(), reason, note: None, action: None, status_line: None, stale_after_ms: CODEX_STALE_MS, source: None, live: None }, now);

        // keep what was just learned (a reading that came from the cache is already there)
        let new_claude = claude.map(|(r, _)| r);
        let new_codex = codex.map(|(r, _)| r);
        if cache_differs(&new_claude, &cached_claude) || cache_differs(&new_codex, &cached_codex) {
            save_cache(&p.cache, &new_claude, &new_codex);
            self.cache = Some((new_claude, new_codex));
        }

        json!({ "claude": claude_view, "codex": codex_view })
    }
}

/// Reads every source now and describes both agents (`refreshedAt` is the time of the call).
#[cfg(any(windows, test))]
pub fn load_view(p: &Paths, now: i64) -> Value {
    let mut sources = Sources::default();
    sources.poll(p, true);
    let mut v = sources.build(p, now);
    v["refreshedAt"] = json!(now);
    v
}

/// The running app's view of the files: kept between ticks.
struct Live {
    paths: Paths,
    /// Vibe Play's own settings file decides which Claude folder is read, so `paths` is rebuilt when it changes.
    settings_stamp: Option<Stamp>,
    sources: Sources,
    /// The last view, without `refreshedAt` (which changes every call and would make every call look like news).
    view: Option<Value>,
    polled_at: i64,
}

impl Live {
    fn new() -> Live {
        Live { paths: Paths::system(), settings_stamp: stamp(&waitplay_core::settings::Settings::path()), sources: Sources { auto_repair: true, ..Sources::default() }, view: None, polled_at: 0 }
    }

    /// Looks at the sources and rebuilds the view; true when the view is not the one before. `polled_at` (shown as "checked ... ago" in
    /// Settings) moves with a change or a forced read, not with every second, so the page is not rebuilt for nothing.
    fn update(&mut self, force: bool) -> bool {
        let settings_stamp = stamp(&waitplay_core::settings::Settings::path());
        if force || settings_stamp != self.settings_stamp {
            self.settings_stamp = settings_stamp;
            self.paths = Paths::system();
        }
        self.sources.poll(&self.paths, force);
        let now = now_ms();
        // the live limits: the worker is told what to do (nothing, when the setting is off) and what it has found is taken over
        let heartbeat = self.sources.claude.as_ref().and_then(|c| c.1.as_ref()).is_some_and(|r| !is_stale(r.captured_at, now, CLAUDE_STALE_MS));
        claude_oauth::configure(claude_oauth::Config { enabled: self.paths.claude_live, active: self.paths.widget_shown || heartbeat, claude_dir: self.paths.claude_dir.clone() });
        (self.sources.live, self.sources.live_state) = claude_oauth::snapshot();
        let v = self.sources.build(&self.paths, now);
        let changed = self.view.as_ref() != Some(&v);
        if changed {
            self.view = Some(v);
        }
        if changed || force {
            self.polled_at = now;
        }
        changed
    }

    fn out(&self) -> Value {
        let mut v = self.view.clone().unwrap_or(Value::Null);
        v["refreshedAt"] = json!(self.polled_at);
        v
    }
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

fn with_live<R>(f: impl FnOnce(&mut Live) -> R) -> R {
    let mut g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Live::new))
}

/// Once a second: looks at the usage files (a stat each; a file is only read again when it changed) and returns true when what the
/// island or Settings shows changed: new numbers, a window that has reset, a reading that went stale. The caller then draws again.
pub fn tick() -> bool {
    with_live(|l| l.update(false))
}

/// The view for the island and Settings, as of the last [`tick`] (no disk access once there is one).
pub fn view() -> Value {
    with_live(|l| {
        if l.view.is_none() {
            l.update(false);
        }
        l.out()
    })
}

/// Reads the sources now.
pub fn refresh() -> Value {
    with_live(|l| {
        l.update(true);
        l.out()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // next to the test binary, not in TMPDIR: another test in this process rewrites TMPDIR and deletes that folder
        let base = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let p = base.join(format!("wp-usage-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    const CLAUDE_FILE: &str = r#"{"capturedAt":1738400000000,"rateLimits":{"five_hour":{"used_percentage":23.5,"resets_at":1738425600},"seven_day":{"used_percentage":41.2,"resets_at":1738857600}}}"#;

    fn latest_codex(dir: &Path) -> Option<Reading> {
        read_codex(&scan_codex(dir))
    }

    fn set_mtime(path: &Path, t: SystemTime) {
        std::fs::OpenOptions::new().write(true).open(path).unwrap().set_modified(t).unwrap();
    }

    fn token_line(ts: &str, primary: f64, secondary: f64) -> String {
        format!(
            r#"{{"timestamp":"{ts}","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":10}}}},"rate_limits":{{"primary":{{"used_percent":{primary},"window_minutes":300,"resets_at":1738425600}},"secondary":{{"used_percent":{secondary},"window_minutes":10080,"resets_at":1738857600}},"plan_type":"plus"}}}}}}"#
        )
    }

    #[test]
    fn claude_status_line_numbers_are_read() {
        let r = parse_claude_file(CLAUDE_FILE).unwrap();
        assert_eq!(r.five_hour, Some(Window { used: 23.5, resets_at: Some(1_738_425_600_000), minutes: Some(300) }));
        assert_eq!(r.seven_day, Some(Window { used: 41.2, resets_at: Some(1_738_857_600_000), minutes: Some(10_080) }));
        assert_eq!(r.captured_at, Some(1_738_400_000_000));
    }

    #[test]
    fn claude_one_window_strings_and_iso_times_are_accepted() {
        let v: Value = serde_json::from_str(r#"{"five_hour":{"utilization":"12","resets_at":"2025-02-01T16:00:00Z"}}"#).unwrap();
        let r = parse_claude_rate_limits(&v, None).unwrap();
        assert_eq!(r.five_hour, Some(Window { used: 12.0, resets_at: Some(1_738_425_600_000), minutes: Some(300) }));
        assert_eq!(r.seven_day, None);
    }

    #[test]
    fn claude_values_are_clamped_and_garbage_is_not_invented() {
        let v: Value = serde_json::from_str(r#"{"five_hour":{"used_percentage":150},"seven_day":{"used_percentage":"lots"}}"#).unwrap();
        let r = parse_claude_rate_limits(&v, None).unwrap();
        assert_eq!(r.five_hour.unwrap().used, 100.0);
        assert!(r.seven_day.is_none());
        assert!(parse_claude_rate_limits(&json!({}), None).is_none());
        assert!(parse_claude_rate_limits(&json!({"five_hour": {"resets_at": 5}}), None).is_none());
        assert!(parse_claude_file("not json").is_none());
        assert!(parse_claude_file(r#"{"capturedAt":1}"#).is_none());
    }

    #[test]
    fn times_in_every_spelling() {
        assert_eq!(time_ms(&json!(1738425600)), Some(1_738_425_600_000));
        assert_eq!(time_ms(&json!(1738425600000i64)), Some(1_738_425_600_000));
        assert_eq!(time_ms(&json!("1738425600")), Some(1_738_425_600_000));
        assert_eq!(time_ms(&json!("2025-02-01T16:00:00Z")), Some(1_738_425_600_000));
        assert_eq!(time_ms(&json!("2025-02-01T16:00:00.250Z")), Some(1_738_425_600_250));
        assert_eq!(time_ms(&json!("2025-02-01T18:00:00+02:00")), Some(1_738_425_600_000));
        assert_eq!(time_ms(&json!("2025-02-01T11:00:00-05:00")), Some(1_738_425_600_000));
        assert_eq!(time_ms(&json!("yesterday")), None);
        assert_eq!(time_ms(&json!(0)), None);
        assert_eq!(time_ms(&json!(null)), None);
    }

    #[test]
    fn codex_token_count_lines_give_both_windows() {
        let r = parse_codex_line(&token_line("2025-02-01T12:00:00.500Z", 9.0, 33.0), None).unwrap();
        assert_eq!(r.five_hour, Some(Window { used: 9.0, resets_at: Some(1_738_425_600_000), minutes: Some(300) }));
        assert_eq!(r.seven_day, Some(Window { used: 33.0, resets_at: Some(1_738_857_600_000), minutes: Some(10_080) }));
        assert_eq!(r.captured_at, Some(1_738_411_200_500));
        assert_eq!(r.plan.as_deref(), Some("plus"));
    }

    #[test]
    fn codex_weekly_only_plan_lands_in_the_seven_day_slot() {
        let line = r#"{"timestamp":"2025-02-01T12:00:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":60,"window_minutes":10080,"resets_at":1738857600},"secondary":null}}}"#;
        let r = parse_codex_line(line, None).unwrap();
        assert_eq!(r.five_hour, None);
        assert_eq!(r.seven_day.unwrap().used, 60.0);
    }

    #[test]
    fn codex_relative_reset_uses_the_event_time() {
        let line = r#"{"timestamp":"2025-02-01T12:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"rate_limits":{"primary":{"used_percent":5,"window_minutes":300,"resets_in_seconds":600}}}}}"#;
        let r = parse_codex_line(line, None).unwrap();
        assert_eq!(r.five_hour.unwrap().resets_at, Some(1_738_411_200_000 + 600_000));
    }

    #[test]
    fn other_codex_lines_are_ignored() {
        assert!(parse_codex_line(r#"{"type":"event_msg","payload":{"type":"agent_message","message":"hi"}}"#, None).is_none());
        assert!(parse_codex_line(r#"{"type":"response_item","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":1}}}}"#, None).is_none());
        assert!(parse_codex_line(r#"{"type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":null}}"#, None).is_none());
        assert!(parse_codex_line("{broken", None).is_none());
    }

    #[test]
    fn the_newest_reading_in_a_log_wins() {
        let log = [token_line("2025-02-01T10:00:00Z", 1.0, 2.0), r#"{"type":"event_msg","payload":{"type":"agent_message"}}"#.to_string(), token_line("2025-02-01T11:00:00Z", 7.0, 8.0), "{half a line".to_string()].join("\n");
        let r = latest_in_log(&log, None).unwrap();
        assert_eq!(r.five_hour.unwrap().used, 7.0);
        assert!(latest_in_log("nothing here", None).is_none());
    }

    #[test]
    fn codex_logs_are_found_newest_first_and_only_the_tail_is_read() {
        let root = scratch("codex");
        let old = root.join("2025/01/30");
        let new = root.join("2025/02/01");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("rollout-2025-01-30T09-00-00-aaa.jsonl"), token_line("2025-01-30T09:00:00Z", 80.0, 80.0) + "\n").unwrap();
        // a big file whose reading is near the end, with a cut line at the start of the scanned tail
        let mut big = String::new();
        for _ in 0..30_000 {
            big.push_str("{\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_message\",\"message\":\"padding padding padding\"}}\n");
        }
        big.push_str(&token_line("2025-02-01T12:00:00Z", 12.0, 34.0));
        big.push('\n');
        assert!(big.len() as u64 > CODEX_TAIL_BYTES);
        std::fs::write(new.join("rollout-2025-02-01T11-00-00-bbb.jsonl"), big).unwrap();
        std::fs::write(new.join("notes.txt"), "ignored").unwrap();
        let r = latest_codex(&root).unwrap();
        assert_eq!(r.five_hour.unwrap().used, 12.0);
        assert_eq!(r.seven_day.unwrap().used, 34.0);
        assert!(latest_codex(&root.join("missing")).is_none());
    }

    #[test]
    fn a_log_without_limits_falls_back_to_an_older_file() {
        let root = scratch("fallback");
        let d = root.join("2025/02/01");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("rollout-a.jsonl"), token_line("2025-02-01T08:00:00Z", 3.0, 4.0) + "\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(d.join("rollout-b.jsonl"), "{\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_message\"}}\n").unwrap();
        assert_eq!(latest_codex(&root).unwrap().five_hour.unwrap().used, 3.0);
    }

    #[test]
    fn the_newer_reading_wins_and_a_cached_one_is_flagged() {
        let at = |t| Reading { five_hour: Some(Window { used: t as f64, resets_at: None, minutes: None }), captured_at: Some(t), ..Reading::default() };
        assert_eq!(resolve(Some(at(5)), Some(at(3))), Some((at(5), false)));
        assert_eq!(resolve(Some(at(3)), Some(at(5))), Some((at(5), true)));
        assert_eq!(resolve(None, Some(at(3))), Some((at(3), true)));
        assert_eq!(resolve(Some(at(3)), None), Some((at(3), false)));
        assert_eq!(resolve(None, None), None);
    }

    #[test]
    fn readings_survive_the_cache_file() {
        let r = parse_claude_file(CLAUDE_FILE).unwrap();
        assert_eq!(Reading::from_json(&r.to_json()), Some(r));
        let c = Reading { plan: Some("pro".into()), seven_day: Some(Window { used: 1.0, resets_at: None, minutes: Some(10_080) }), ..Reading::default() };
        assert_eq!(Reading::from_json(&c.to_json()), Some(c));
        assert!(Reading::from_json(&json!({"fiveHour": null, "sevenDay": null})).is_none());
    }

    // ── status line settings ────────────────────────────────────────────────────────────────────────────────────────────

    const EXE: &str = "C:/Program Files/WaitPlay/waitplay-hook.exe";

    #[test]
    fn commands_are_quoted_for_the_platform_shell() {
        assert_eq!(statusline_command(Path::new(r"C:\Program Files\WaitPlay\waitplay-hook.exe"), true).unwrap(), r#""C:/Program Files/WaitPlay/waitplay-hook.exe" statusline"#);
        assert_eq!(statusline_command(Path::new("/Applications/Vibe Play.app/Contents/MacOS/waitplay-hook"), false).unwrap(), "'/Applications/Vibe Play.app/Contents/MacOS/waitplay-hook' statusline");
        assert_eq!(statusline_command(Path::new("/tmp/o'neil/waitplay-hook"), false).unwrap(), r"'/tmp/o'\''neil/waitplay-hook' statusline");
        assert!(statusline_command(Path::new(r"C:\a$b\waitplay-hook.exe"), true).is_err());
    }

    #[test]
    fn install_adds_a_status_line_once_and_keeps_the_rest() {
        let dir = scratch("sl-a");
        let f = dir.join("settings.json");
        std::fs::write(&f, r#"{"model":"opus","hooks":{"Stop":[]}}"#).unwrap();
        let exe = Path::new(EXE);
        assert_eq!(statusline_state(&f, exe), StatusLine::Missing);
        assert_eq!(statusline_install(&f, exe), Ok(Install::Added));
        assert_eq!(statusline_install(&f, exe), Ok(Install::Current));
        assert_eq!(statusline_state(&f, exe), StatusLine::Ours);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["model"], "opus");
        assert!(v["hooks"]["Stop"].is_array());
        assert_eq!(v["statusLine"]["type"], "command");
        assert!(dir.join("settings.json.waitplay-backup").exists());
        statusline_remove(&f).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert!(v.get("statusLine").is_none());
        assert_eq!(v["model"], "opus");
    }

    #[test]
    fn a_status_line_of_the_users_is_never_replaced_or_removed() {
        let dir = scratch("sl-b");
        let f = dir.join("settings.json");
        let mine = r#"{"statusLine":{"type":"command","command":"~/bin/my-status.sh"}}"#;
        std::fs::write(&f, mine).unwrap();
        let exe = Path::new(EXE);
        assert_eq!(statusline_state(&f, exe), StatusLine::Custom("~/bin/my-status.sh".into()));
        assert_eq!(statusline_install(&f, exe), Ok(Install::KeptCustom));
        statusline_remove(&f).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), mine);
        assert!(!dir.join("settings.json.waitplay-backup").exists());
    }

    #[test]
    fn a_moved_app_is_repaired_and_a_missing_file_is_created() {
        let dir = scratch("sl-c");
        let f = dir.join("settings.json");
        assert_eq!(statusline_install(&f, Path::new("C:/old/waitplay-hook.exe")), Ok(Install::Added));
        let exe = Path::new(EXE);
        assert_eq!(statusline_state(&f, exe), StatusLine::Outdated);
        assert_eq!(statusline_install(&f, exe), Ok(Install::Added));
        assert_eq!(statusline_state(&f, exe), StatusLine::Ours);
    }

    #[test]
    fn unreadable_settings_are_left_alone() {
        let dir = scratch("sl-d");
        let f = dir.join("settings.json");
        std::fs::write(&f, "{ not json").unwrap();
        let exe = Path::new(EXE);
        assert!(matches!(statusline_state(&f, exe), StatusLine::Error(_)));
        assert!(statusline_install(&f, exe).is_err());
        assert!(statusline_remove(&f).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "{ not json");
    }

    // ── the view ────────────────────────────────────────────────────────────────────────────────────────────────────────

    fn paths_in(dir: &Path) -> Paths {
        Paths {
            home: dir.join("home"),
            codex_home: dir.join("home/.codex"),
            claude_dir: dir.join("home/.claude"),
            claude_limits: dir.join("data/claude-rate-limits.json"),
            cache: dir.join("data/usage-cache.json"),
            hook_exe: PathBuf::from(EXE),
            claude_live: true,
            widget_shown: true,
        }
    }

    #[test]
    fn nothing_installed_says_not_available_with_a_reason() {
        let dir = scratch("v-a");
        let v = load_view(&paths_in(&dir), 1_738_400_000_000);
        for k in ["claude", "codex"] {
            assert_eq!(v[k]["available"], false);
            assert_eq!(v[k]["detected"], false);
            assert!(v[k]["reason"].as_str().unwrap().contains("not found"));
            assert!(v[k]["windows"][0]["used"].is_null());
            assert!(v[k]["windows"][1]["used"].is_null());
        }
        assert!(!paths_in(&dir).cache.exists());
    }

    #[test]
    fn claude_without_a_status_line_offers_to_enable_and_with_a_custom_one_explains() {
        let dir = scratch("v-b");
        let p = paths_in(&dir);
        std::fs::create_dir_all(p.home.join(".claude")).unwrap();
        let v = load_view(&p, 1);
        assert_eq!(v["claude"]["action"], "enable");
        assert_eq!(v["claude"]["statusLine"], "missing");
        std::fs::write(claude_settings_file(&p.claude_dir), r#"{"statusLine":{"type":"command","command":"my-line"}}"#).unwrap();
        let v = load_view(&p, 1);
        assert!(v["claude"]["action"].is_null());
        assert_eq!(v["claude"]["statusLine"], "custom");
        assert!(v["claude"]["reason"].as_str().unwrap().contains("status line of your own"));
    }

    #[test]
    fn readings_are_shown_cached_and_flagged_expired() {
        let dir = scratch("v-c");
        let p = paths_in(&dir);
        std::fs::create_dir_all(p.home.join(".claude")).unwrap();
        std::fs::create_dir_all(p.claude_limits.parent().unwrap()).unwrap();
        std::fs::write(&p.claude_limits, CLAUDE_FILE).unwrap();
        // 5-hour window still open, a minute before its reset; the 7-day one too
        let v = load_view(&p, 1_738_425_540_000);
        assert_eq!(v["claude"]["available"], true);
        assert_eq!(v["claude"]["cached"], false);
        assert_eq!(v["claude"]["windows"][0]["used"], 23.5);
        assert_eq!(v["claude"]["windows"][0]["expired"], false);
        assert_eq!(v["claude"]["windows"][1]["used"], 41.2);
        assert!(p.cache.exists());
        // the source disappears: the last numbers come from the cache, and the window that has reset since is flagged
        std::fs::remove_file(&p.claude_limits).unwrap();
        let v = load_view(&p, 1_738_425_660_000);
        assert_eq!(v["claude"]["available"], true);
        assert_eq!(v["claude"]["cached"], true);
        assert_eq!(v["claude"]["windows"][0]["expired"], true);
        assert_eq!(v["claude"]["windows"][1]["expired"], false);
        assert_eq!(v["claude"]["note"].as_str().unwrap().contains("last numbers"), true);
    }

    // ── live limits from Anthropic ──────────────────────────────────────────────────────────────────────────────────────────

    fn reading(five: f64, seven: f64, reset_ms: i64, at: i64) -> Reading {
        let w = |used: f64, minutes: i64| Some(Window { used, resets_at: Some(reset_ms), minutes: Some(minutes) });
        Reading { five_hour: w(five, 300), seven_day: w(seven, 10_080), captured_at: Some(at), plan: None }
    }

    const T0: i64 = 1_738_400_000_000;
    const RESET: i64 = 1_738_425_600_000;

    #[test]
    fn the_reading_taken_last_wins_per_window_and_a_live_one_wins_a_tie() {
        let line = |r: Reading, at: i64| Some((r, false, at));
        // nothing live: the status line as before; nothing at all: nothing
        let s = reading(10.0, 20.0, RESET, T0);
        assert_eq!(merge_claude(line(s.clone(), T0), None, T0), Some((s.clone(), Source::StatusLine)));
        assert_eq!(merge_claude(Some((s.clone(), true, T0)), None, T0), Some((s.clone(), Source::Cached)));
        assert_eq!(merge_claude(None, None, T0), None);
        let l = reading(30.0, 40.0, RESET, T0 + 1000);
        assert_eq!(merge_claude(None, Some(&l), T0), Some((l.clone(), Source::Live)));
        // the live one is newer
        assert_eq!(merge_claude(line(s.clone(), T0), Some(&l), T0 + 2000), Some((l.clone(), Source::Live)));
        // a reply after the last request: the status line's numbers are newer
        let (r, src) = merge_claude(line(s.clone(), T0 + 5000), Some(&l), T0 + 6000).unwrap();
        assert_eq!((r.five_hour.unwrap().used, r.seven_day.unwrap().used, r.captured_at, src), (10.0, 20.0, Some(T0), Source::StatusLine));
        // a tie goes to the live one
        assert_eq!(merge_claude(line(s.clone(), T0 + 1000), Some(&l), T0 + 2000).unwrap().1, Source::Live);
        // per window: live has the newer 7-day numbers only
        let mut mixed = reading(10.0, 20.0, RESET, T0 + 9000);
        mixed.seven_day = None;
        let (r, src) = merge_claude(line(mixed.clone(), T0 + 9000), Some(&l), T0 + 9500).unwrap();
        assert_eq!((r.five_hour.unwrap().used, r.seven_day.unwrap().used, src), (10.0, 40.0, Source::StatusLine));
        // the plan comes from the live reading
        let mut named = l.clone();
        named.plan = Some("Max".into());
        assert_eq!(merge_claude(line(s.clone(), T0 + 9000), Some(&named), T0 + 9500).unwrap().0.plan.as_deref(), Some("Max"));
        // a live reading without any window is no reading
        assert_eq!(merge_claude(line(s.clone(), T0), Some(&Reading::default()), T0), Some((s, Source::StatusLine)));
    }

    #[test]
    fn a_window_that_has_reset_never_beats_one_that_has_not() {
        let old_window = reading(90.0, 90.0, T0 + 1000, T0 + 500);
        let new_window = reading(2.0, 2.0, RESET, T0);
        // the newer-taken numbers belong to a window that ended: the older reading of the running window is shown
        let (r, src) = merge_claude(Some((new_window.clone(), false, T0)), Some(&old_window), T0 + 2000).unwrap();
        assert_eq!((r.five_hour.unwrap().used, src), (2.0, Source::StatusLine));
        // both ended: the newer one
        let (r, src) = merge_claude(Some((new_window, false, T0)), Some(&old_window), RESET + 1).unwrap();
        assert_eq!((r.five_hour.unwrap().used, src), (90.0, Source::Live));
    }

    #[test]
    fn the_status_line_heartbeat_does_not_make_old_numbers_newer_than_the_live_ones() {
        let dir = scratch("v-live-a");
        let p = paths_in(&dir);
        std::fs::create_dir_all(p.home.join(".claude")).unwrap();
        std::fs::create_dir_all(p.claude_limits.parent().unwrap()).unwrap();
        let file = |at: i64| format!(r#"{{"capturedAt":{at},"rateLimits":{{"five_hour":{{"used_percentage":23.5,"resets_at":1738425600}},"seven_day":{{"used_percentage":41.2,"resets_at":1738857600}}}}}}"#);
        std::fs::write(&p.claude_limits, file(T0)).unwrap();
        let mut s = Sources::default();
        s.poll(&p, true);
        // a session keeps re-running the status line: same numbers, newer time
        std::fs::write(&p.claude_limits, file(T0 + 50_000)).unwrap();
        s.poll(&p, true);
        s.live = Some(reading(55.0, 44.0, RESET, T0 + 20_000));
        s.live_state = claude_oauth::State::Ok;
        let v = s.build(&p, T0 + 51_000);
        assert_eq!((v["claude"]["source"].as_str(), v["claude"]["windows"][0]["used"].as_f64()), (Some("live"), Some(55.0)));
        // new numbers from a reply win again
        std::fs::write(&p.claude_limits, file(T0 + 60_000).replace("23.5", "57.0")).unwrap();
        s.poll(&p, true);
        let v = s.build(&p, T0 + 61_000);
        assert_eq!((v["claude"]["source"].as_str(), v["claude"]["windows"][0]["used"].as_f64()), (Some("statusline"), Some(57.0)));
    }

    #[test]
    fn a_live_reading_is_shown_as_live_and_current_without_any_session() {
        let dir = scratch("v-live-b");
        let p = paths_in(&dir);
        std::fs::create_dir_all(p.home.join(".claude")).unwrap();
        let mut s = Sources::default();
        s.poll(&p, true);
        let mut live = reading(37.0, 12.5, RESET, T0);
        live.plan = Some("Pro".into());
        s.live = Some(live);
        s.live_state = claude_oauth::State::Ok;
        // no status line, no file: the live numbers need neither
        let v = s.build(&p, T0 + 30_000);
        let c = &v["claude"];
        assert_eq!((c["available"].as_bool(), c["source"].as_str(), c["stale"].as_bool(), c["cached"].as_bool(), c["plan"].as_str()), (Some(true), Some("live"), Some(false), Some(false), Some("Pro")));
        assert_eq!((c["ago"].as_str(), c["capturedAt"].as_i64(), c["windows"][0]["used"].as_f64(), c["windows"][1]["used"].as_f64()), (Some("just now"), Some(T0), Some(37.0), Some(12.5)));
        assert!(c["note"].is_null() && c["reason"].is_null());
        assert_eq!((c["live"]["enabled"].as_bool(), c["live"]["state"].as_str(), c["live"]["capturedAt"].as_i64()), (Some(true), Some("ok"), Some(T0)));
        // five minutes on with no new request (rate limited): still live, a few minutes later stale
        assert_eq!(s.build(&p, T0 + 5 * 60_000)["claude"]["stale"], false);
        let late = s.build(&p, T0 + LIVE_STALE_MS + 1);
        assert_eq!((late["claude"]["stale"].as_bool(), late["claude"]["ago"].as_str()), (Some(true), Some("7 min ago")));
        // the window resets by itself
        assert_eq!(s.build(&p, RESET + 1)["claude"]["windows"][0]["expired"], true);
    }

    #[test]
    fn with_the_setting_off_the_live_reading_is_ignored_and_reported_off() {
        let dir = scratch("v-live-c");
        let mut p = paths_in(&dir);
        std::fs::create_dir_all(p.home.join(".claude")).unwrap();
        p.claude_live = false;
        let mut s = Sources::default();
        s.poll(&p, true);
        s.live = Some(reading(37.0, 12.5, RESET, T0));
        s.live_state = claude_oauth::State::Ok;
        let v = s.build(&p, T0);
        assert_eq!((v["claude"]["available"].as_bool(), v["claude"]["live"]["enabled"].as_bool(), v["claude"]["live"]["state"].as_str()), (Some(false), Some(false), Some("off")));
        assert!(v["claude"]["live"]["capturedAt"].is_null() && v["claude"]["source"].is_null());
    }

    #[test]
    fn codex_reading_appears_in_the_view() {
        let dir = scratch("v-d");
        let p = paths_in(&dir);
        let d = p.codex_home.join("sessions/2025/02/01");
        std::fs::create_dir_all(&d).unwrap();
        let v = load_view(&p, 1);
        assert_eq!(v["codex"]["detected"], true);
        assert_eq!(v["codex"]["available"], false);
        assert!(v["codex"]["reason"].as_str().unwrap().contains("not recorded"));
        std::fs::write(d.join("rollout-x.jsonl"), token_line("2025-02-01T12:00:00Z", 9.0, 33.0) + "\n").unwrap();
        let v = load_view(&p, 1);
        assert_eq!(v["codex"]["available"], true);
        assert_eq!(v["codex"]["plan"], "plus");
        assert_eq!(v["codex"]["windows"][0]["used"], 9.0);
        assert_eq!(v["codex"]["windows"][1]["resetsAt"], 1_738_857_600_000i64);
    }

    // ── reset windows, stale readings, polling ──────────────────────────────────────────────────────────────────────────

    #[test]
    fn windows_are_named_by_their_length() {
        assert_eq!(window_label(300), "5h");
        assert_eq!(window_label(10_080), "7d");
        assert_eq!(window_label(43_200), "30d");
        assert_eq!(window_label(1_440), "1d");
        assert_eq!(window_label(90), "90m");
    }

    #[test]
    fn a_monthly_codex_plan_is_not_called_seven_days() {
        let dir = scratch("v-month");
        let p = paths_in(&dir);
        let d = p.codex_home.join("sessions/2025/02/01");
        std::fs::create_dir_all(&d).unwrap();
        let line = r#"{"timestamp":"2025-02-01T12:00:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":77,"window_minutes":43200,"resets_at":1738857600},"secondary":null}}}"#;
        std::fs::write(d.join("rollout-m.jsonl"), format!("{}\n", line)).unwrap();
        let v = load_view(&p, 1_738_411_200_000);
        assert_eq!(v["codex"]["windows"][0]["used"], Value::Null);
        assert_eq!(v["codex"]["windows"][1]["used"], 77.0);
        assert_eq!(v["codex"]["windows"][1]["label"], "30d");
        assert_eq!(v["codex"]["windows"][1]["minutes"], 43_200);
        // a Claude Code window is always 5h / 7d
        assert_eq!(v["claude"]["windows"][0]["label"], "5h");
        assert_eq!(v["claude"]["windows"][1]["label"], "7d");
    }

    #[test]
    fn a_window_that_has_reset_and_an_old_reading_are_reported_as_such() {
        let dir = scratch("v-stale");
        let p = paths_in(&dir);
        std::fs::create_dir_all(p.home.join(".claude")).unwrap();
        std::fs::create_dir_all(p.claude_limits.parent().unwrap()).unwrap();
        std::fs::write(&p.claude_limits, CLAUDE_FILE).unwrap();
        // 30 s after it was written: live, nothing has reset
        let v = load_view(&p, 1_738_400_030_000);
        assert_eq!(v["claude"]["stale"], false);
        assert_eq!(v["claude"]["ago"], "just now");
        assert_eq!(v["claude"]["windows"][0]["expired"], false);
        // a minute: still live; a moment later it is not
        assert_eq!(load_view(&p, 1_738_400_060_000)["claude"]["stale"], false);
        assert_eq!(load_view(&p, 1_738_400_060_001)["claude"]["stale"], true);
        // seven hours later the 5-hour window has reset (its old percentage no longer counts), the weekly one has not
        let v = load_view(&p, 1_738_425_601_000);
        assert_eq!(v["claude"]["stale"], true);
        assert_eq!(v["claude"]["ago"], "7 h ago");
        assert_eq!(v["claude"]["capturedAt"], 1_738_400_000_000i64);
        assert_eq!(v["claude"]["windows"][0]["expired"], true);
        assert_eq!(v["claude"]["windows"][1]["expired"], false);
        assert_eq!(v["claude"]["windows"][1]["used"], 41.2);
        // nothing reports for Codex: not stale before half an hour
        assert_eq!(v["codex"]["stale"], false);
        assert!(v["codex"]["ago"].is_null());
    }

    #[test]
    fn the_view_only_changes_when_something_shown_changes() {
        let dir = scratch("v-same");
        let p = paths_in(&dir);
        std::fs::create_dir_all(p.home.join(".claude")).unwrap();
        std::fs::create_dir_all(p.claude_limits.parent().unwrap()).unwrap();
        std::fs::write(&p.claude_limits, CLAUDE_FILE).unwrap();
        let mut s = Sources::default();
        s.poll(&p, false);
        let t = 1_738_400_010_000;
        let a = s.build(&p, t);
        s.poll(&p, false);
        assert_eq!(a, s.build(&p, t + 1_000), "a second later nothing on show differs");
        assert_ne!(a, s.build(&p, 1_738_400_061_000), "but it goes stale");
    }

    #[test]
    fn the_claude_file_is_only_read_again_when_it_changed() {
        let dir = scratch("p-claude");
        let p = paths_in(&dir);
        std::fs::create_dir_all(p.claude_limits.parent().unwrap()).unwrap();
        std::fs::write(&p.claude_limits, CLAUDE_FILE).unwrap();
        let mtime = std::fs::metadata(&p.claude_limits).unwrap().modified().unwrap();
        let used = |s: &Sources| s.claude.as_ref().unwrap().1.as_ref().unwrap().five_hour.unwrap().used;
        let mut s = Sources::default();
        s.poll(&p, false);
        assert_eq!(used(&s), 23.5);
        // other numbers, same size and time: the file is not opened
        std::fs::write(&p.claude_limits, CLAUDE_FILE.replace("23.5", "99.5")).unwrap();
        set_mtime(&p.claude_limits, mtime);
        s.poll(&p, false);
        assert_eq!(used(&s), 23.5);
        // a later modification time is read
        set_mtime(&p.claude_limits, mtime + Duration::from_secs(2));
        s.poll(&p, false);
        assert_eq!(used(&s), 99.5);
        // a forced poll (Settings' Refresh) always reads
        std::fs::write(&p.claude_limits, CLAUDE_FILE.replace("23.5", "11.5")).unwrap();
        set_mtime(&p.claude_limits, mtime + Duration::from_secs(2));
        s.poll(&p, true);
        assert_eq!(used(&s), 11.5);
        // the file going away is noticed too
        std::fs::remove_file(&p.claude_limits).unwrap();
        s.poll(&p, false);
        assert!(s.claude.as_ref().unwrap().1.is_none());
    }

    #[test]
    fn the_codex_logs_are_only_read_when_the_newest_one_changed() {
        let dir = scratch("p-codex");
        let p = paths_in(&dir);
        let d = p.codex_home.join("sessions/2025/02/01");
        std::fs::create_dir_all(&d).unwrap();
        let log = d.join("rollout-x.jsonl");
        std::fs::write(&log, token_line("2025-02-01T12:00:00Z", 9.0, 33.0) + "\n").unwrap();
        let mtime = std::fs::metadata(&log).unwrap().modified().unwrap();
        let used = |s: &Sources| s.codex.reading.as_ref().unwrap().five_hour.unwrap().used;
        let mut s = Sources::default();
        s.poll(&p, false);
        assert_eq!(used(&s), 9.0);
        // same time: not read
        std::fs::write(&log, token_line("2025-02-01T12:05:00Z", 70.0, 33.0) + "\n").unwrap();
        set_mtime(&log, mtime);
        s.poll(&p, false);
        assert_eq!(used(&s), 9.0);
        // a new time, but a log that is written to all the time is not read more than every few seconds
        set_mtime(&log, mtime + Duration::from_secs(5));
        s.poll(&p, false);
        assert_eq!(used(&s), 9.0);
        s.codex.eager = true;
        s.poll(&p, false);
        assert_eq!(used(&s), 70.0);
    }

    #[test]
    fn the_status_line_gets_a_refresh_interval_and_older_entries_are_repaired() {
        let dir = scratch("sl-r");
        let f = dir.join("settings.json");
        let exe = Path::new(EXE);
        assert_eq!(statusline_install(&f, exe), Ok(Install::Added));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["statusLine"]["refreshInterval"], STATUSLINE_REFRESH_SECS);
        assert_eq!(statusline_state(&f, exe), StatusLine::Ours);

        // an entry an earlier version wrote: ours, without the interval, with a key of the user's
        let command = wanted_command(exe).unwrap();
        std::fs::write(&f, json!({"model": "opus", "statusLine": {"type": "command", "command": command, "padding": 2}}).to_string()).unwrap();
        assert_eq!(statusline_state(&f, exe), StatusLine::NoRefresh);
        assert_eq!(statusline_install(&f, exe), Ok(Install::Added));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["statusLine"]["refreshInterval"], STATUSLINE_REFRESH_SECS);
        assert_eq!(v["statusLine"]["padding"], 2);
        assert_eq!(v["statusLine"]["command"], command.as_str());
        assert_eq!(v["model"], "opus");
        assert_eq!(statusline_install(&f, exe), Ok(Install::Current));

        // an interval the user chose stays
        std::fs::write(&f, json!({"statusLine": {"type": "command", "command": command, "refreshInterval": 30}}).to_string()).unwrap();
        assert_eq!(statusline_state(&f, exe), StatusLine::Ours);
        assert_eq!(statusline_install(&f, exe), Ok(Install::Current));

        // an entry that points elsewhere is repointed and given the interval, keeping its other keys
        std::fs::write(&f, json!({"statusLine": {"type": "command", "command": "\"C:/old/waitplay-hook.exe\" statusline", "padding": 1}}).to_string()).unwrap();
        assert_eq!(statusline_install(&f, exe), Ok(Install::Added));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["statusLine"]["refreshInterval"], STATUSLINE_REFRESH_SECS);
        assert_eq!(v["statusLine"]["padding"], 1);
        assert_eq!(statusline_state(&f, exe), StatusLine::Ours);

        // a status line of the user's own is not given one
        let mine = r#"{"statusLine":{"type":"command","command":"~/bin/my-status.sh"}}"#;
        std::fs::write(&f, mine).unwrap();
        assert_eq!(statusline_install(&f, exe), Ok(Install::KeptCustom));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), mine);
    }

    #[test]
    fn the_running_app_repairs_a_missing_interval_but_never_connects_or_edits_anything_else() {
        let dir = scratch("p-repair");
        let p = paths_in(&dir);
        let settings = claude_settings_file(&p.claude_dir);
        std::fs::create_dir_all(&p.claude_dir).unwrap();
        let command = wanted_command(Path::new(EXE)).unwrap();
        std::fs::write(&settings, json!({"statusLine": {"type": "command", "command": command}}).to_string()).unwrap();
        // a one-off read (Settings) reports it and leaves the file alone
        let v = load_view(&p, 1);
        assert_eq!(v["claude"]["action"], "repair");
        assert_eq!(statusline_state(&settings, Path::new(EXE)), StatusLine::NoRefresh);
        // the running app fixes it
        let mut s = Sources { auto_repair: true, ..Sources::default() };
        s.poll(&p, false);
        assert_eq!(statusline_state(&settings, Path::new(EXE)), StatusLine::Ours);
        assert_eq!(s.line.as_ref().unwrap().1, StatusLine::Ours);
        assert_eq!(s.build(&p, 1)["claude"]["action"], Value::Null);
        // no status line (disconnected on purpose), a user's own and another location are left as they are
        for text in [r#"{"effortLevel":"high"}"#, r#"{"statusLine":{"type":"command","command":"my-line"}}"#, r#"{"statusLine":{"type":"command","command":"\"C:/old/waitplay-hook.exe\" statusline"}}"#] {
            std::fs::write(&settings, text).unwrap();
            let mut s = Sources { auto_repair: true, ..Sources::default() };
            s.poll(&p, false);
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), text);
        }
    }
}
