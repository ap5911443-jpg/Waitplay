//! Usage limits of Claude Code and Codex (the 5-hour and the 7-day window), read from local files only. Nothing is requested over
//! the network and no login token is touched.
//!
//! * Claude Code hands its rate limits to its status line command (JSON on stdin, field `rate_limits`). `waitplay-hook statusline`
//!   keeps the latest numbers in `claude-rate-limits.json`; this module installs that command into `~/.claude/settings.json`
//!   (only when the user has no status line of their own, and never over one) and reads the file.
//! * Codex records `rate_limits` in the `token_count` events of its session logs (`~/.codex/sessions/**/rollout-*.jsonl`).
//!
//! The last readings are cached in `usage-cache.json` so Settings can still show them when the source is unavailable.

use serde_json::{json, Map, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};
use waitplay_core::{now_ms, paths};

/// How long a computed view is reused before the files are read again (a refresh from Settings always reads them).
const VIEW_TTL_SECS: u64 = 30;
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
        let w = |w: &Option<Window>| w.map(|w| json!({ "used": w.used, "resetsAt": w.resets_at }));
        json!({ "fiveHour": w(&self.five_hour), "sevenDay": w(&self.seven_day), "capturedAt": self.captured_at, "plan": self.plan })
    }

    fn from_json(v: &Value) -> Option<Reading> {
        let w = |k: &str| {
            let o = v.get(k)?;
            Some(Window { used: percent(o.get("used")?)?, resets_at: o.get("resetsAt").and_then(Value::as_i64) })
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
            Err(_) => parse_rfc3339(s.trim()),
        },
        _ => None,
    }
}

/// `2025-02-01T12:30:00Z`, with optional fraction and `+hh:mm` offset.
fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b't' || b[10] == b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |a: usize, z: usize| s.get(a..z)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut i = 19;
    let mut millis = 0;
    if b[i] == b'.' {
        let start = i + 1;
        i = start;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let digits = &s[start..i];
        if digits.is_empty() {
            return None;
        }
        let first3: String = digits.chars().chain("00".chars()).take(3).collect();
        millis = first3.parse::<i64>().ok()?;
    }
    let offset_min = match s.get(i..)? {
        "Z" | "z" => 0,
        rest if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) && &rest[3..4] == ":" => {
            let m = rest[1..3].parse::<i64>().ok()? * 60 + rest[4..6].parse::<i64>().ok()?;
            if rest.starts_with('-') {
                -m
            } else {
                m
            }
        }
        _ => return None,
    };
    let days = days_from_civil(y, mo, d);
    Some(((days * 24 + h) * 60 + mi - offset_min) * 60_000 + sec * 1000 + millis)
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ── Claude Code ─────────────────────────────────────────────────────────────────────────────────────────────────────────

fn claude_window(rate_limits: &Value, key: &str) -> Option<Window> {
    let w = rate_limits.get(key)?;
    let used = w.get("used_percentage").or_else(|| w.get("utilization")).and_then(percent)?;
    Some(Window { used, resets_at: w.get("resets_at").and_then(time_ms) })
}

/// The `rate_limits` object of Claude Code's status line input (`five_hour` and `seven_day`, each with `used_percentage` and
/// `resets_at`).
pub fn parse_claude_rate_limits(rate_limits: &Value, captured_at: Option<i64>) -> Option<Reading> {
    let r = Reading { five_hour: claude_window(rate_limits, "five_hour"), seven_day: claude_window(rate_limits, "seven_day"), captured_at, plan: None };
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
        let slot = if codex_slot(w.get("window_minutes").and_then(Value::as_i64), primary) { &mut r.five_hour } else { &mut r.seven_day };
        if slot.is_none() {
            *slot = Some(Window { used, resets_at });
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

/// The newest rate-limit reading in the Codex session logs under `sessions_dir`.
pub fn latest_codex(sessions_dir: &Path) -> Option<Reading> {
    let mut files = Vec::new();
    let mut budget = CODEX_DAYS;
    collect_rollouts(sessions_dir, 0, &mut budget, &mut files);
    files.sort_by(|a, b| b.1.cmp(&a.1));
    files.truncate(CODEX_FILES);
    let mut best: Option<Reading> = None;
    let mut hits = 0;
    for (path, modified) in files {
        let fallback = modified.duration_since(SystemTime::UNIX_EPOCH).ok().map(|d| d.as_millis() as i64);
        let Some(r) = read_tail(&path, CODEX_TAIL_BYTES).and_then(|t| latest_in_log(&t, fallback)) else { continue };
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

// ── Claude Code status line (settings.json) ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusLine {
    /// The user has no status line.
    Missing,
    /// Vibe Play's, pointing at the current hook executable.
    Ours,
    /// Vibe Play's, pointing at another location (the app moved).
    Outdated,
    /// The user's own: never touched.
    Custom(String),
    /// settings.json cannot be read.
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Install {
    Added,
    Current,
    /// The user has a status line of their own and keeps it.
    KeptCustom,
}

pub fn claude_settings_file(home: &Path) -> PathBuf {
    home.join(".claude").join("settings.json")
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
        Ok(w) if w == command => StatusLine::Ours,
        _ => StatusLine::Outdated,
    }
}

/// Adds Vibe Play's status line when there is none, or points an earlier one of ours at the current executable. A status line of
/// the user's own is never replaced, wrapped or edited; an unreadable settings file is never overwritten.
pub fn statusline_install(settings: &Path, hook_exe: &Path) -> Result<Install, String> {
    let wanted = wanted_command(hook_exe)?;
    match statusline_state(settings, hook_exe) {
        StatusLine::Ours => return Ok(Install::Current),
        StatusLine::Custom(_) => return Ok(Install::KeptCustom),
        StatusLine::Error(e) => return Err(e),
        StatusLine::Missing | StatusLine::Outdated => {}
    }
    let mut root = read_settings(settings)?;
    let obj = root.as_object_mut().ok_or_else(|| format!("{} is not a JSON object", settings.display()))?;
    let mut line = Map::new();
    line.insert("type".into(), json!("command"));
    line.insert("command".into(), json!(wanted));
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

/// The Usage pane's "Enable" button.
pub fn enable_claude() -> Result<Install, String> {
    let exe = paths::sibling_exe("waitplay-hook");
    if !exe.is_file() {
        return Err(format!("waitplay-hook was not found at {}", exe.display()));
    }
    let r = statusline_install(&claude_settings_file(&Paths::system().home), &exe);
    refresh();
    r
}

// ── cache and view ──────────────────────────────────────────────────────────────────────────────────────────────────────

pub struct Paths {
    pub home: PathBuf,
    pub codex_home: PathBuf,
    pub claude_limits: PathBuf,
    pub cache: PathBuf,
    pub hook_exe: PathBuf,
}

impl Paths {
    pub fn system() -> Paths {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).filter(|h| !h.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let codex_home = std::env::var_os("CODEX_HOME").filter(|h| !h.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".codex"));
        Paths { home, codex_home, claude_limits: paths::claude_rate_limits_file(), cache: paths::app_support_dir().join("usage-cache.json"), hook_exe: paths::sibling_exe("waitplay-hook") }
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

fn windows_json(r: &Reading, now: i64) -> Value {
    let one = |key: &str, w: &Option<Window>| {
        json!({ "key": key, "used": w.map(|w| w.used), "resetsAt": w.and_then(|w| w.resets_at), "expired": w.and_then(|w| w.resets_at).map_or(false, |t| t <= now) })
    };
    json!([one("fiveHour", &r.five_hour), one("sevenDay", &r.seven_day)])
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
}

fn agent_json(a: Agent, now: i64) -> Value {
    let (windows, captured, cached, plan) = match &a.reading {
        Some((r, cached)) => (windows_json(r, now), r.captured_at, *cached, r.plan.clone()),
        None => (windows_json(&Reading::default(), now), None, false, None),
    };
    json!({
        "name": a.name, "detected": a.detected, "available": a.reading.is_some(), "windows": windows, "capturedAt": captured,
        "cached": cached, "plan": plan, "reason": a.reason, "note": a.note, "action": a.action, "statusLine": a.status_line,
    })
}

/// Reads the sources, updates the cache and describes both agents for the Settings page.
pub fn load_view(p: &Paths, now: i64) -> Value {
    let (cached_claude, cached_codex) = load_cache(&p.cache);

    // Claude Code
    let settings = claude_settings_file(&p.home);
    let line = statusline_state(&settings, &p.hook_exe);
    let claude_detected = p.home.join(".claude").exists();
    let fresh_claude = std::fs::read_to_string(&p.claude_limits).ok().and_then(|t| parse_claude_file(&t));
    let claude = resolve(fresh_claude, cached_claude.clone());
    let (status_line, action): (&str, Option<&str>) = match &line {
        StatusLine::Missing => ("missing", Some("enable")),
        StatusLine::Outdated => ("outdated", Some("repair")),
        StatusLine::Ours => ("ours", None),
        StatusLine::Custom(_) => ("custom", None),
        StatusLine::Error(_) => ("error", None),
    };
    let (reason, note) = match (&claude, &line) {
        (None, _) if !claude_detected => (Some("Claude Code was not found on this PC.".to_string()), None),
        (None, StatusLine::Custom(c)) => {
            let shown: String = c.chars().take(80).collect();
            (Some(format!("Claude Code already uses a status line of your own ({}). Vibe Play does not replace it, so it cannot see the limits.", shown)), None)
        }
        (None, StatusLine::Error(e)) => (Some(format!("Claude Code's settings could not be read: {}", e)), None),
        (None, StatusLine::Missing) => (Some("Not connected yet. Enable it so Claude Code reports its limits to Vibe Play.".to_string()), None),
        (None, StatusLine::Outdated) => (Some("The connection points to an old Vibe Play location. Repair it to read the limits.".to_string()), None),
        (None, StatusLine::Ours) => (
            Some("Waiting for Claude Code. It reports limits after its next reply, only on Claude.ai Pro and Max plans. Restart sessions that were already open.".to_string()),
            None,
        ),
        (Some(_), StatusLine::Custom(_)) => (None, Some("These are the last numbers seen. Your own status line stops them from updating.".to_string())),
        (Some(_), StatusLine::Missing | StatusLine::Outdated) => (None, Some("These are the last numbers seen. Enable the connection to keep them current.".to_string())),
        _ => (None, None),
    };
    let claude_view = agent_json(Agent { name: "Claude Code", detected: claude_detected, reading: claude.clone(), reason, note, action: action.filter(|_| claude_detected), status_line: Some(status_line) }, now);

    // Codex
    let codex_detected = p.codex_home.exists();
    let fresh_codex = latest_codex(&p.codex_home.join("sessions"));
    let codex = resolve(fresh_codex, cached_codex.clone());
    let reason = match (&codex, codex_detected) {
        (Some(_), _) => None,
        (None, false) => Some("Codex was not found on this PC.".to_string()),
        (None, true) => Some("Codex has not recorded its limits yet. It does after a reply, when signed in with a ChatGPT plan.".to_string()),
    };
    let codex_view = agent_json(Agent { name: "Codex", detected: codex_detected, reading: codex.clone(), reason, note: None, action: None, status_line: None }, now);

    // keep what was just learned (a reading that came from the cache is already there)
    let new_claude = claude.as_ref().map(|(r, _)| r.clone());
    let new_codex = codex.as_ref().map(|(r, _)| r.clone());
    if new_claude != cached_claude || new_codex != cached_codex {
        save_cache(&p.cache, &new_claude, &new_codex);
    }

    json!({ "claude": claude_view, "codex": codex_view, "refreshedAt": now })
}

static LAST: Mutex<Option<(Instant, Value)>> = Mutex::new(None);

/// The view for Settings: reuses a recent one so frequent pushes do not touch the disk.
pub fn view() -> Value {
    if let Ok(g) = LAST.lock() {
        if let Some((at, v)) = g.as_ref() {
            if at.elapsed().as_secs() < VIEW_TTL_SECS {
                return v.clone();
            }
        }
    }
    refresh()
}

/// Reads the sources now.
pub fn refresh() -> Value {
    let v = load_view(&Paths::system(), now_ms());
    if let Ok(mut g) = LAST.lock() {
        *g = Some((Instant::now(), v.clone()));
    }
    v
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

    fn token_line(ts: &str, primary: f64, secondary: f64) -> String {
        format!(
            r#"{{"timestamp":"{ts}","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":10}}}},"rate_limits":{{"primary":{{"used_percent":{primary},"window_minutes":300,"resets_at":1738425600}},"secondary":{{"used_percent":{secondary},"window_minutes":10080,"resets_at":1738857600}},"plan_type":"plus"}}}}}}"#
        )
    }

    #[test]
    fn claude_status_line_numbers_are_read() {
        let r = parse_claude_file(CLAUDE_FILE).unwrap();
        assert_eq!(r.five_hour, Some(Window { used: 23.5, resets_at: Some(1_738_425_600_000) }));
        assert_eq!(r.seven_day, Some(Window { used: 41.2, resets_at: Some(1_738_857_600_000) }));
        assert_eq!(r.captured_at, Some(1_738_400_000_000));
    }

    #[test]
    fn claude_one_window_strings_and_iso_times_are_accepted() {
        let v: Value = serde_json::from_str(r#"{"five_hour":{"utilization":"12","resets_at":"2025-02-01T16:00:00Z"}}"#).unwrap();
        let r = parse_claude_rate_limits(&v, None).unwrap();
        assert_eq!(r.five_hour, Some(Window { used: 12.0, resets_at: Some(1_738_425_600_000) }));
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
        assert_eq!(r.five_hour, Some(Window { used: 9.0, resets_at: Some(1_738_425_600_000) }));
        assert_eq!(r.seven_day, Some(Window { used: 33.0, resets_at: Some(1_738_857_600_000) }));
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
        let at = |t| Reading { five_hour: Some(Window { used: t as f64, resets_at: None }), captured_at: Some(t), ..Reading::default() };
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
        let c = Reading { plan: Some("pro".into()), seven_day: Some(Window { used: 1.0, resets_at: None }), ..Reading::default() };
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
        Paths { home: dir.join("home"), codex_home: dir.join("home/.codex"), claude_limits: dir.join("data/claude-rate-limits.json"), cache: dir.join("data/usage-cache.json"), hook_exe: PathBuf::from(EXE) }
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
        std::fs::write(claude_settings_file(&p.home), r#"{"statusLine":{"type":"command","command":"my-line"}}"#).unwrap();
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
}
