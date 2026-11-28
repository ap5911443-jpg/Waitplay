//! `waitplay-hook statusline`: Claude Code's status line command. Claude Code pipes a JSON document to stdin each time it redraws the
//! status line; for Claude.ai subscribers it carries `rate_limits` (the 5-hour and 7-day windows). This keeps the latest numbers in
//! a small file the app reads, and prints a short line so the status bar is not left empty. It never fails the agent.

use serde_json::{json, Value};
use std::time::Duration;
use waitplay_core::{paths, protocol::now_ms};

/// The file content to keep, or None when the input carries no usable rate limits (nothing is written then, so an earlier reading
/// is never replaced by "nothing").
pub fn capture(input: &Value, now: i64) -> Option<Value> {
    let limits = input.get("rate_limits")?;
    let has_window = ["five_hour", "seven_day"].iter().any(|k| limits.get(k).map_or(false, Value::is_object));
    has_window.then(|| json!({ "capturedAt": now, "rateLimits": limits }))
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
    if let Some(keep) = capture(&input, now_ms()) {
        let _ = paths::write_atomic(&paths::claude_rate_limits_file(), keep.to_string().as_bytes());
    }
    println!("{}", summary(&input));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limits_are_kept_with_the_time_they_were_seen() {
        let input = json!({"model": {"display_name": "Opus"}, "rate_limits": {"five_hour": {"used_percentage": 23.5, "resets_at": 1738425600}, "seven_day": {"used_percentage": 41.2, "resets_at": 1738857600}}});
        let kept = capture(&input, 99).unwrap();
        assert_eq!(kept["capturedAt"], 99);
        assert_eq!(kept["rateLimits"]["five_hour"]["used_percentage"], 23.5);
    }

    #[test]
    fn input_without_limits_writes_nothing() {
        assert!(capture(&json!({"model": {"display_name": "Opus"}}), 1).is_none());
        assert!(capture(&json!({"rate_limits": {}}), 1).is_none());
        assert!(capture(&json!({"rate_limits": null}), 1).is_none());
        assert!(capture(&Value::Null, 1).is_none());
    }

    #[test]
    fn the_printed_line_degrades_gracefully() {
        assert_eq!(summary(&json!({"model": {"display_name": "Opus"}, "context_window": {"used_percentage": 41.6}})), "Opus \u{b7} 42% context");
        assert_eq!(summary(&json!({"model": {"display_name": "Sonnet"}})), "Sonnet");
        assert_eq!(summary(&Value::Null), "Claude");
    }
}
