// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Pi and Oh My Pi. Port of `PiHooks.swift` (`PiAgentVariant`, `PiHookEventName`, the `PiHookPayload` fields, `defaultPiMetadata`,
//! `implicitStartSummary`) and of `BridgeServer.handlePiHook` / `synchronizePiMetadata`.
//!
//! The extension (`pi_extension.ts`) hands every runtime event to `waitplay-hook pi` or `waitplay-hook omp` as one JSON object on
//! stdin: `{hook_event_name, agent, session_id, cwd, model, transcript_path, tool_name, tool_input, prompt, last_assistant_message}`.
//!
//! | Event | Open Island | here |
//! |-------|-------------|------|
//! | `SessionStart` | `sessionStarted`, phase completed | `session_started` |
//! | `Heartbeat` | `sessionHeartbeat` (ignored once the session ended) | `heartbeat`, never changes a status |
//! | `UserPromptSubmit` | metadata, `activityUpdated` running, "Prompt: ..." | `task_started` with the prompt |
//! | `PreToolUse` | metadata, running, "Running <tool>: <input>" | `task_running` (opens the turn), the tool and its input |
//! | `PostToolUse` | metadata (tool cleared), running, "<tool> finished." | `task_running` while a turn is open |
//! | `Stop` | metadata (tool cleared), `sessionCompleted`, the answer as summary | `task_completed` |
//! | `SessionEnd` | metadata, `sessionCompleted` as interrupt + session end | `session_ended` |
//!
//! `PiSessionMetadata` (prompt, answer, current tool and its input, model, transcript) travels as the generic record keys of
//! `agents::meta_for`; `PiSessionMetadata::merged`'s rules (first prompt kept, tool cleared by PostToolUse / Stop / SessionEnd) are
//! those of `ClaudeMeta::absorb`.

use crate::agents::{event_key, get, Plan};
use crate::common;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use waitplay_core::claude::{clipped, workspace_name, PREVIEW_CHARS};
use waitplay_core::{paths, signals};

/// Open Island's `PiHookEventName`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    SessionStart,
    SessionEnd,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    Stop,
    Heartbeat,
}

impl Event {
    fn of(data: &Value) -> Option<Event> {
        Some(match event_key(data).as_str() {
            "sessionstart" => Event::SessionStart,
            "sessionend" => Event::SessionEnd,
            "userpromptsubmit" => Event::UserPromptSubmit,
            "pretooluse" => Event::PreToolUse,
            "posttooluse" => Event::PostToolUse,
            "stop" => Event::Stop,
            "heartbeat" => Event::Heartbeat,
            _ => return None,
        })
    }

    /// The Claude Code hook the session record (`ClaudeMeta::absorb`) treats this event like (a prompt replaces the last one, a finished
    /// tool or turn clears the running tool). A heartbeat says nothing about the conversation.
    fn claude_hook(self) -> Option<&'static str> {
        match self {
            Event::SessionStart => Some("SessionStart"),
            Event::SessionEnd => Some("SessionEnd"),
            Event::UserPromptSubmit => Some("UserPromptSubmit"),
            Event::PreToolUse => Some("PreToolUse"),
            Event::PostToolUse => Some("PostToolUse"),
            Event::Stop => Some("Stop"),
            Event::Heartbeat => None,
        }
    }
}

/// Open Island's `PiAgentVariant` (`pi` / `oh-my-pi`) as the payload's `agent` names it; a payload that names none is the runtime the
/// hook was started for (`waitplay-hook pi` / `waitplay-hook omp`).
fn is_oh_my_pi(cmd: &str, data: &Value) -> bool {
    match field(data, "agent") {
        Some("oh-my-pi") => true,
        Some("pi") => false,
        _ => cmd == "omp",
    }
}

/// `agent.tool.displayName`.
fn display_name(cmd: &str, data: &Value) -> &'static str {
    if is_oh_my_pi(cmd, data) {
        "Oh My Pi"
    } else {
        "Pi"
    }
}

fn field<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    get(data, key).and_then(Value::as_str)
}

/// `workspaceName` (the hook's own folder when the payload names none).
fn workspace(data: &Value) -> String {
    let cwd = field(data, "cwd").filter(|c| !c.is_empty()).map(str::to_string).or_else(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned()));
    workspace_name(cwd.as_deref().unwrap_or(""))
}

fn tool_name(data: &Value) -> Option<&str> {
    field(data, "tool_name")
}

/// `promptPreview`.
fn prompt_preview(data: &Value) -> Option<String> {
    clipped(field(data, "prompt")?, PREVIEW_CHARS)
}

/// `assistantMessagePreview`.
fn assistant_message_preview(data: &Value) -> Option<String> {
    clipped(field(data, "last_assistant_message")?, PREVIEW_CHARS)
}

/// `toolInputPreview`: the extension sends the tool's arguments as one JSON string.
fn tool_input_preview(data: &Value) -> Option<String> {
    clipped(field(data, "tool_input")?, PREVIEW_CHARS)
}

/// `implicitStartSummary`.
fn implicit_start_summary(event: Event, cmd: &str, data: &Value) -> String {
    let name = display_name(cmd, data);
    let ws = workspace(data);
    match event {
        Event::SessionStart => format!("Started {} session in {}.", name, ws),
        Event::SessionEnd => format!("{} session ended in {}.", name, ws),
        Event::UserPromptSubmit => format!("{} received a new prompt in {}.", name, ws),
        Event::PreToolUse => format!("{} is preparing {} in {}.", name, tool_name(data).unwrap_or("a tool"), ws),
        Event::PostToolUse => format!("{} finished {} in {}.", name, tool_name(data).unwrap_or("a tool"), ws),
        Event::Stop => format!("{} completed a turn in {}.", name, ws),
        Event::Heartbeat => format!("{} session is ready in {}.", name, ws),
    }
}

/// The summary `handlePiHook` gives the event.
fn summary(event: Event, cmd: &str, data: &Value) -> String {
    let name = display_name(cmd, data);
    match event {
        Event::UserPromptSubmit => prompt_preview(data).map(|p| format!("Prompt: {}", p)).unwrap_or_else(|| implicit_start_summary(event, cmd, data)),
        Event::PreToolUse => {
            let running = tool_name(data).map(|t| format!("Running {}", t)).unwrap_or_else(|| format!("Running {} tool", name));
            tool_input_preview(data).map(|p| format!("{}: {}", running, p)).unwrap_or(running)
        }
        Event::PostToolUse => tool_name(data).map(|t| format!("{} finished.", t)).unwrap_or_else(|| format!("{} tool finished.", name)),
        Event::Stop => assistant_message_preview(data).unwrap_or_else(|| format!("{} completed the turn.", name)),
        Event::SessionEnd => format!("{} session ended.", name),
        Event::SessionStart | Event::Heartbeat => implicit_start_summary(event, cmd, data),
    }
}

/// `Some` for every Pi event (an event Open Island does not decode is ignored).
pub fn classify(_cmd: &str, data: &Value) -> Option<Plan> {
    let Some(event) = Event::of(data) else { return Some(Plan::Ignore) };
    Some(match event {
        Event::SessionStart => Plan::SessionStart,
        Event::Heartbeat => Plan::Heartbeat,
        Event::UserPromptSubmit => Plan::Start { prompt: common::prompt_100(get(data, "prompt")) },
        Event::PreToolUse => Plan::Working { tool: tool_name(data).filter(|t| !t.trim().is_empty()).map(str::to_string), opens_turn: true },
        // a tool ends before the turn does (the extension delivers its events in order), so it never starts a turn
        Event::PostToolUse => Plan::Working { tool: tool_name(data).filter(|t| !t.trim().is_empty()).map(str::to_string), opens_turn: false },
        Event::Stop => Plan::Stop,
        Event::SessionEnd => Plan::End,
    })
}

/// The keys the session record learns from the payload (see `agents::meta_for`): `defaultPiMetadata` (prompt, answer, tool input,
/// transcript; the model goes with every event) plus the event's summary.
pub fn meta(cmd: &str, data: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    let Some(event) = Event::of(data) else { return m };
    let Some(hook) = event.claude_hook() else { return m };
    m.insert("claudeHook".into(), json!(hook));
    m.insert("summary".into(), json!(summary(event, cmd, data)));
    let mut put = |key: &str, value: Option<String>| {
        if let Some(v) = value.filter(|v| !v.trim().is_empty()) {
            m.insert(key.into(), Value::String(v));
        }
    };
    put("prompt", prompt_preview(data));
    put("lastMessage", assistant_message_preview(data));
    put("toolPreview", tool_input_preview(data));
    put("transcript", field(data, "transcript_path").map(str::to_string));
    m
}

fn ended_marker(session: &str) -> PathBuf {
    paths::signal_dir().join(format!(".waitplay-pi-ended-{}", signals::signal_file_id(session)))
}

/// `handlePiHook`: a heartbeat of a session that has ended is ignored (a late one must not bring it back). The hook process has no
/// session table of its own, so the end is remembered in a marker file next to the other hand-off files; SessionStart clears it.
pub fn admit(session: &str, plan: &Plan) -> bool {
    let marker = ended_marker(session);
    match plan {
        Plan::SessionStart => {
            let _ = std::fs::remove_file(&marker);
            true
        }
        Plan::End => {
            let _ = paths::write_atomic(&marker, b"1");
            true
        }
        Plan::Heartbeat => !marker.exists(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(event: &str, extra: Value) -> Value {
        let mut v = json!({"hook_event_name": event, "agent": "pi", "session_id": "pi-session-1", "cwd": "/tmp/worktree"});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    }

    fn summary_of(cmd: &str, v: &Value) -> String {
        meta(cmd, v).get("summary").and_then(Value::as_str).unwrap().to_string()
    }

    #[test]
    fn the_variant_comes_from_the_payload_then_from_the_command() {
        assert_eq!(display_name("pi", &json!({"agent": "pi"})), "Pi");
        assert_eq!(display_name("pi", &json!({"agent": "oh-my-pi"})), "Oh My Pi");
        assert_eq!(display_name("omp", &json!({"agent": "oh-my-pi"})), "Oh My Pi");
        assert_eq!(display_name("omp", &json!({})), "Oh My Pi");
        assert_eq!(display_name("pi", &json!({})), "Pi");
    }

    #[test]
    fn events_map_onto_plans() {
        assert_eq!(classify("pi", &payload("SessionStart", json!({}))), Some(Plan::SessionStart));
        assert_eq!(classify("pi", &payload("Heartbeat", json!({}))), Some(Plan::Heartbeat));
        assert_eq!(classify("pi", &payload("UserPromptSubmit", json!({"prompt": "fix the build"}))), Some(Plan::Start { prompt: "fix the build".into() }));
        assert_eq!(classify("pi", &payload("PreToolUse", json!({"tool_name": "bash"}))), Some(Plan::Working { tool: Some("bash".into()), opens_turn: true }));
        assert_eq!(classify("pi", &payload("PostToolUse", json!({"tool_name": "bash"}))), Some(Plan::Working { tool: Some("bash".into()), opens_turn: false }));
        assert_eq!(classify("pi", &payload("Stop", json!({"last_assistant_message": "done"}))), Some(Plan::Stop));
        assert_eq!(classify("omp", &payload("SessionEnd", json!({"agent": "oh-my-pi"}))), Some(Plan::End));
        assert_eq!(classify("pi", &payload("Notification", json!({}))), Some(Plan::Ignore));
    }

    #[test]
    fn summaries_follow_handle_pi_hook() {
        assert_eq!(summary_of("pi", &payload("SessionStart", json!({}))), "Started Pi session in worktree.");
        assert_eq!(summary_of("omp", &payload("SessionStart", json!({"agent": "oh-my-pi"}))), "Started Oh My Pi session in worktree.");
        assert_eq!(summary_of("pi", &payload("UserPromptSubmit", json!({"prompt": "fix\nthe   build"}))), "Prompt: fix the build");
        assert_eq!(summary_of("pi", &payload("UserPromptSubmit", json!({}))), "Pi received a new prompt in worktree.");
        assert_eq!(summary_of("pi", &payload("PreToolUse", json!({"tool_name": "bash", "tool_input": "{\"command\":\"ls\"}"}))), "Running bash: {\"command\":\"ls\"}");
        assert_eq!(summary_of("pi", &payload("PreToolUse", json!({"tool_name": "bash"}))), "Running bash");
        assert_eq!(summary_of("omp", &payload("PreToolUse", json!({"agent": "oh-my-pi"}))), "Running Oh My Pi tool");
        assert_eq!(summary_of("pi", &payload("PostToolUse", json!({"tool_name": "bash"}))), "bash finished.");
        assert_eq!(summary_of("pi", &payload("PostToolUse", json!({}))), "Pi tool finished.");
        assert_eq!(summary_of("pi", &payload("Stop", json!({"last_assistant_message": "All done."}))), "All done.");
        assert_eq!(summary_of("pi", &payload("Stop", json!({}))), "Pi completed the turn.");
        assert_eq!(summary_of("omp", &payload("SessionEnd", json!({"agent": "oh-my-pi"}))), "Oh My Pi session ended.");
    }

    #[test]
    fn the_implicit_summaries_name_the_workspace() {
        let v = payload("Heartbeat", json!({}));
        assert_eq!(implicit_start_summary(Event::Heartbeat, "pi", &v), "Pi session is ready in worktree.");
        assert_eq!(implicit_start_summary(Event::SessionEnd, "pi", &v), "Pi session ended in worktree.");
        assert_eq!(implicit_start_summary(Event::PreToolUse, "pi", &v), "Pi is preparing a tool in worktree.");
        assert_eq!(implicit_start_summary(Event::PostToolUse, "pi", &json!({"tool_name": "edit", "cwd": "/a/b"})), "Pi finished edit in b.");
        assert_eq!(implicit_start_summary(Event::Stop, "pi", &v), "Pi completed a turn in worktree.");
    }

    #[test]
    fn the_record_learns_the_default_pi_metadata() {
        let m = meta(
            "pi",
            &payload(
                "UserPromptSubmit",
                json!({"prompt": "fix the build", "model": "anthropic/claude", "transcript_path": "/tmp/pi/session.jsonl", "last_assistant_message": "earlier answer"}),
            ),
        );
        assert_eq!(m["claudeHook"], "UserPromptSubmit");
        assert_eq!(m["prompt"], "fix the build");
        assert_eq!(m["lastMessage"], "earlier answer");
        assert_eq!(m["transcript"], "/tmp/pi/session.jsonl");

        let tool = meta("pi", &payload("PreToolUse", json!({"tool_name": "bash", "tool_input": "{\"command\":\"ls\"}"})));
        assert_eq!(tool["claudeHook"], "PreToolUse");
        assert_eq!(tool["toolPreview"], "{\"command\":\"ls\"}");
        // the tool is over once a tool, a turn or the session ends
        assert_eq!(meta("pi", &payload("PostToolUse", json!({"tool_name": "bash"})))["claudeHook"], "PostToolUse");
        assert_eq!(meta("pi", &payload("Stop", json!({})))["claudeHook"], "Stop");
        assert_eq!(meta("pi", &payload("SessionEnd", json!({})))["claudeHook"], "SessionEnd");
    }

    #[test]
    fn a_long_answer_is_clipped_to_a_preview() {
        let m = meta("pi", &payload("Stop", json!({"last_assistant_message": "x".repeat(300)})));
        let text = m["lastMessage"].as_str().unwrap();
        assert_eq!(text.chars().count(), PREVIEW_CHARS);
        assert!(text.ends_with('\u{2026}'));
        assert_eq!(m["summary"], m["lastMessage"]);
    }

    #[test]
    fn a_heartbeat_says_nothing_about_the_conversation() {
        assert!(meta("pi", &payload("Heartbeat", json!({"prompt": "late"}))).is_empty());
        assert!(meta("pi", &payload("Unknown", json!({}))).is_empty());
    }

    /// handlePiHook: `.heartbeat` for a session that has ended is acknowledged and nothing else happens
    #[test]
    fn a_heartbeat_cannot_bring_an_ended_session_back() {
        let session = format!("pi-test-ended-{}", std::process::id());
        let _ = std::fs::remove_file(ended_marker(&session));
        assert!(admit(&session, &Plan::Heartbeat));
        assert!(admit(&session, &Plan::End));
        assert!(!admit(&session, &Plan::Heartbeat));
        // every other event is handled as before
        assert!(admit(&session, &Plan::Stop));
        // a new SessionStart brings the session back
        assert!(admit(&session, &Plan::SessionStart));
        assert!(admit(&session, &Plan::Heartbeat));
        let _ = std::fs::remove_file(ended_marker(&session));
    }
}
