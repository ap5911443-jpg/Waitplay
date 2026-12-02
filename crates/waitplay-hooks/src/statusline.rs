//! `waitplay-hook statusline`: Claude Code's status line command. Claude Code pipes a JSON document to stdin each time it redraws the
//! status line (on every reply, and every few seconds while a session is open: the `refreshInterval` the app installs with it); for
//! Claude.ai subscribers it carries `rate_limits` (the 5-hour and 7-day windows). This keeps the latest numbers in a small file the app
//! reads, and prints a short line so the status bar is not left empty. It never fails the agent.
//!
//! A session only knows the numbers of its own last reply, and an idle one hands them over again at every refresh. With several
//! sessions open that must not turn the file back to an older figure, so of two readings of the same window the higher percentage
//! (they only grow until the window resets) and of two windows the later one wins.

use serde_json::{json, Map, Value};
use std::time::Duration;
use waitplay_core::{paths, protocol::now_ms};

const WINDOWS: [&str; 2] = ["five_hour", "seven_day"];

fn reset_secs(w: &Value) -> Option<f64> {
    w.get("resets_at").and_then(Value::as_f64)
}

fn used(w: &Value) -> f64 {
    w.get("used_percentage").or_else(|| w.get("utilization")).and_then(Value::as_f64).unwrap_or(0.0)
}

/// The window to keep out of what the file holds (`old`) and what a session just reported (`new`) at `now_secs`.
fn newer_window(old: Option<&Value>, new: Option<&Value>, now_secs: f64) -> Option<Value> {
    let new = new.filter(|v| v.is_object());
    // a window that has reset since is gone
    let old = old.filter(|v| v.is_object()).filter(|o| reset_secs(o).map_or(false, |t| t > now_secs));
    match (old, new) {
        (o, None) => o.cloned(),
        (None, Some(n)) => Some(n.clone()),
        (Some(o), Some(n)) => match (reset_secs(o), reset_secs(n)) {
            // the session has not heard of the window that began since
            (Some(a), Some(b)) if a > b => Some(o.clone()),
            (Some(a), Some(b)) if a == b && used(o) > used(n) => Some(o.clone()),
            _ => Some(n.clone()),
        },
    }
}

/// The file content to keep, or None when the input carries no usable rate limits (nothing is written then, so an earlier reading
/// is never replaced by "nothing"). `existing` is the file as it is now.
pub fn capture(input: &Value, existing: Option<&Value>, now: i64) -> Option<Value> {
    let limits = input.get("rate_limits")?;
    let has_window = WINDOWS.iter().any(|k| limits.get(k).map_or(false, Value::is_object));
    if !has_window {
        return None;
    }
    let old = existing.and_then(|e| e.get("rateLimits"));
    let mut merged: Map<String, Value> = limits.as_object().cloned().unwrap_or_default();
    for k in WINDOWS {
        match newer_window(old.and_then(|o| o.get(k)), limits.get(k), now as f64 / 1000.0) {
            Some(w) => merged.insert(k.to_string(), w),
            None => merged.remove(k),
        };
    }
    Some(json!({ "capturedAt": now, "rateLimits": merged }))
}

/// "Opus · 42% context", from whatever fields are present.
pub fn summary(input: &Value) -> String {
    let model = input
        .get("model")
        .and_then(|m| m.get("display_name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("Claude");
    match input.get("context_window").and_then(|c| c.get("used_percentage")).and_then(Value::as_f64) {
        Some(p) if p.is_finite() => format!("{} \u{b7} {}% context", model, p.round() as i64),
        _ => model.to_string(),
    }
}

pub fn run() {
    let Some(text) = crate::claude::read_stdin_with_timeout(Duration::from_secs(2)) else { return };
    let input: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let file = paths::claude_rate_limits_file();
    let existing: Option<Value> = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok());
    if let Some(keep) = capture(&input, existing.as_ref(), now_ms()) {
        let _ = paths::write_atomic(&file, keep.to_string().as_bytes());
    }
    println!("{}", summary(&input));
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_S: i64 = 1_738_400_000;

    fn limits(five: Option<(f64, i64)>, seven: Option<(f64, i64)>) -> Value {
        let w = |(u, r): (f64, i64)| json!({"used_percentage": u, "resets_at": r});
        let mut l = Map::new();
        if let Some(f) = five {
            l.insert("five_hour".into(), w(f));
        }
        if let Some(s) = seven {
            l.insert("seven_day".into(), w(s));
        }
        json!({ "rate_limits": l })
    }

    #[test]
    fn rate_limits_are_kept_with_the_time_they_were_seen() {
        let input = json!({"model": {"display_name": "Opus"}, "rate_limits": {"five_hour": {"used_percentage": 23.5, "resets_at": 1738425600}, "seven_day": {"used_percentage": 41.2, "resets_at": 1738857600}}});
        let kept = capture(&input, None, 99).unwrap();
        assert_eq!(kept["capturedAt"], 99);
        assert_eq!(kept["rateLimits"]["five_hour"]["used_percentage"], 23.5);
        assert_eq!(kept["rateLimits"]["seven_day"]["resets_at"], 1738857600);
    }

    #[test]
    fn input_without_limits_writes_nothing() {
        assert!(capture(&json!({"model": {"display_name": "Opus"}}), None, 1).is_none());
        assert!(capture(&json!({"rate_limits": {}}), None, 1).is_none());
        assert!(capture(&json!({"rate_limits": null}), None, 1).is_none());
        assert!(capture(&Value::Null, None, 1).is_none());
    }

    #[test]
    fn an_idle_session_handing_over_old_numbers_does_not_turn_the_file_back() {
        let (r5, r7) = (NOW_S + 3_600, NOW_S + 86_400);
        let file = capture(&limits(Some((8.0, r5)), Some((50.0, r7))), None, NOW_S * 1000).unwrap();
        // another session, idle since an earlier reply, reports lower numbers of the same windows
        let kept = capture(&limits(Some((3.0, r5)), Some((50.0, r7))), Some(&file), (NOW_S + 5) * 1000).unwrap();
        assert_eq!(kept["rateLimits"]["five_hour"]["used_percentage"], 8.0);
        assert_eq!(kept["rateLimits"]["seven_day"]["used_percentage"], 50.0);
        assert_eq!(kept["capturedAt"], (NOW_S + 5) * 1000, "it still says a session is reporting");
        // higher numbers are taken
        let kept = capture(&limits(Some((9.0, r5)), Some((51.0, r7))), Some(&kept), (NOW_S + 10) * 1000).unwrap();
        assert_eq!(kept["rateLimits"]["five_hour"]["used_percentage"], 9.0);
        assert_eq!(kept["rateLimits"]["seven_day"]["used_percentage"], 51.0);
    }

    #[test]
    fn a_new_window_replaces_the_old_one_and_an_old_window_never_replaces_a_new_one() {
        let (r5, r7) = (NOW_S + 3_600, NOW_S + 86_400);
        let file = capture(&limits(Some((90.0, r5)), Some((50.0, r7))), None, NOW_S * 1000).unwrap();
        // the next window (it began after the first one reset) is lower and still wins
        let later = NOW_S + 3_700;
        let kept = capture(&limits(Some((2.0, later + 18_000)), Some((52.0, r7))), Some(&file), later * 1000).unwrap();
        assert_eq!(kept["rateLimits"]["five_hour"]["used_percentage"], 2.0);
        // a session that has not noticed yet still sends the old window
        let kept = capture(&limits(Some((90.0, r5)), Some((50.0, r7))), Some(&kept), (later + 5) * 1000).unwrap();
        assert_eq!(kept["rateLimits"]["five_hour"]["used_percentage"], 2.0);
        assert_eq!(kept["rateLimits"]["seven_day"]["used_percentage"], 52.0);
    }

    #[test]
    fn a_window_a_session_does_not_know_is_kept_until_it_has_reset() {
        let (r5, r7) = (NOW_S + 3_600, NOW_S + 86_400);
        let file = capture(&limits(Some((8.0, r5)), Some((50.0, r7))), None, NOW_S * 1000).unwrap();
        // this session only has the weekly window: the 5-hour one stays while it is open
        let kept = capture(&limits(None, Some((50.0, r7))), Some(&file), (NOW_S + 5) * 1000).unwrap();
        assert_eq!(kept["rateLimits"]["five_hour"]["used_percentage"], 8.0);
        // once it has reset it goes, as it does in Claude Code
        let kept = capture(&limits(None, Some((51.0, r7))), Some(&kept), (r5 + 1) * 1000).unwrap();
        assert!(kept["rateLimits"].get("five_hour").is_none());
        assert_eq!(kept["rateLimits"]["seven_day"]["used_percentage"], 51.0);
    }

    #[test]
    fn the_printed_line_degrades_gracefully() {
        assert_eq!(summary(&json!({"model": {"display_name": "Opus"}, "context_window": {"used_percentage": 41.6}})), "Opus \u{b7} 42% context");
        assert_eq!(summary(&json!({"model": {"display_name": "Sonnet"}})), "Sonnet");
        assert_eq!(summary(&Value::Null), "Claude");
    }
}
