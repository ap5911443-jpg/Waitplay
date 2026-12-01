// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Grok Build hooks. Port of `GrokHooks.swift` (`GrokHookEventName`, the `GrokHookPayload` fields, the wording of `implicitSummary`,
//! `isIdlePromptNotification`, `isGenuineTurnStop`, `isUserInitiatedCancellation`) and of `BridgeServer.handleGrokHook`.
//!
//! Grok registers its hooks with PascalCase names (`SessionStart`) but may send PascalCase or snake_case in the stdin envelope
//! (`session_start`), and the envelope's own keys are camelCase (`sessionId`, `toolName`, `lastAssistantMessage`, ...); both are read.
//! The hook is fire-and-forget (Grok fails open without a decision on stdout), so nothing is ever printed.
//!
//! | Grok event | Open Island | here |
//! |------------|-------------|------|
//! | `SessionStart` | `sessionStarted`, phase completed ("Started/Resumed Grok session") | `session_started` |
//! | `UserPromptSubmit` | `activityUpdated`, running, "Prompt: ..." | `task_started` with the prompt |
//! | `PreToolUse` | `activityUpdated`, running | `task_running` (opens the turn) |
//! | `PostToolUse`, `SubagentStart/Stop`, `PreCompact`, `PostCompact`, `PermissionDenied`, `Notification` | `activityUpdated`, phase kept | [`Plan::Note`]: the words, never the status |
//! | `Notification` `idle_prompt` | `sessionCompleted` unless already completed | [`Plan::Cancel`]: completes a turn that is open |
//! | `PostToolUseFailure` | `activityUpdated`, phase completed | [`Plan::Note`]: the turn goes on until `Stop`, `StopCancelled` or `idle_prompt` |
//! | `StopFailure` | `activityUpdated`, phase completed | `task_failed` |
//! | `Stop` with `reason` `end_turn` or none | `sessionCompleted`, the answer as summary | `task_completed` |
//! | `Stop` with another `reason` (`shutdown`: the observe-only fire at session end) | ignored | [`Plan::Note`] without words: keeps the turn alive only |
//! | `StopCancelled` | `sessionCompleted`, interrupt unless `cancelledBy` is `runtime` | `task_completed` (`isInterrupt` for a user's cancellation) |
//! | `SessionEnd` | `sessionCompleted` as interrupt + session end | `session_ended` |
//!
//! `PostToolUseFailure` differs on purpose: Open Island's row has no turn marker and no completion card, so "completed" there is only
//! a phase; here a completion closes the entertainment window and would do so on every failing tool of a turn that goes on.

use crate::agents::{event_key, get, Plan};
use crate::common;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use waitplay_core::claude::{clipped, string_value, workspace_name, PREVIEW_CHARS};
use waitplay_core::{paths, signals};

/// Open Island's `GrokHookEventName`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    SessionStart,
    SessionEnd,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    Stop,
    StopFailure,
    StopCancelled,
    Notification,
    SubagentStart,
    SubagentStop,
    PreCompact,
    PostCompact,
    PermissionDenied,
}

impl Event {
    /// PascalCase, snake_case and camelCase are one event; `subagent_end` is `SubagentStop`.
    fn parse(normalized: &str) -> Option<Event> {
        Some(match normalized {
            "sessionstart" => Event::SessionStart,
            "sessionend" => Event::SessionEnd,
            "userpromptsubmit" => Event::UserPromptSubmit,
            "pretooluse" => Event::PreToolUse,
            "posttooluse" => Event::PostToolUse,
            "posttoolusefailure" => Event::PostToolUseFailure,
            "stop" => Event::Stop,
            "stopfailure" => Event::StopFailure,
            "stopcancelled" => Event::StopCancelled,
            "notification" => Event::Notification,
            "subagentstart" => Event::SubagentStart,
            "subagentstop" | "subagentend" => Event::SubagentStop,
            "precompact" => Event::PreCompact,
            "postcompact" => Event::PostCompact,
            "permissiondenied" => Event::PermissionDenied,
            _ => return None,
        })
    }

    fn of(data: &Value) -> Option<Event> {
        Event::parse(&event_key(data))
    }

    /// The Claude Code hook the session record (`ClaudeMeta::absorb`) treats this event like: the end of a tool, the end of a turn.
    fn claude_hook(self) -> &'static str {
        match self {
            Event::SessionStart => "SessionStart",
            Event::SessionEnd => "SessionEnd",
            Event::UserPromptSubmit => "UserPromptSubmit",
            Event::PreToolUse => "PreToolUse",
            Event::PostToolUse => "PostToolUse",
            Event::PostToolUseFailure => "PostToolUseFailure",
            Event::Stop | Event::StopCancelled => "Stop",
            Event::StopFailure => "StopFailure",
            Event::Notification => "Notification",
            Event::SubagentStart => "SubagentStart",
            Event::SubagentStop => "SubagentStop",
            Event::PreCompact => "PreCompact",
            Event::PostCompact => "PostCompact",
            Event::PermissionDenied => "PermissionDenied",
        }
    }
}

fn field<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    get(data, key).and_then(Value::as_str)
}

/// `workspaceName`: from `cwd`, `workspaceRoot` when that is empty (and the hook's own folder when the payload names neither).
fn workspace(data: &Value) -> String {
    let named = field(data, "cwd").filter(|c| !c.is_empty()).or_else(|| field(data, "workspace_root").filter(|c| !c.is_empty()));
    let cwd = named.map(str::to_string).or_else(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned()));
    workspace_name(cwd.as_deref().unwrap_or(""))
}

fn preview(data: &Value, key: &str) -> Option<String> {
    clipped(field(data, key)?, PREVIEW_CHARS)
}

/// `isIdlePromptNotification`: Grok fires `idle_prompt` after any turn end followed by sustained idleness; the upstream guide names it
/// as the backstop for turns that reported none of the Stop-family events.
fn is_idle_prompt(data: &Value) -> bool {
    Event::of(data) == Some(Event::Notification) && field(data, "notification_type").map(str::to_lowercase).as_deref() == Some("idle_prompt")
}

/// `isGenuineTurnStop`: `end_turn` is a turn completion; another `reason` (`shutdown`, `channel_closed`) is the observe-only fire at
/// session end; no `reason` (older Grok builds) is a completion (fail open toward visibility).
fn is_genuine_turn_stop(data: &Value) -> bool {
    Event::of(data) == Some(Event::Stop) && field(data, "reason").map_or(true, |r| r == "end_turn")
}

/// `isUserInitiatedCancellation`: `cancelledBy` says who ended the turn; `runtime` is Grok bailing out (`max_turns`, `no_progress`),
/// anything else (Ctrl+C, a declined permission, a missing value) is the user.
fn is_user_initiated_cancellation(data: &Value) -> bool {
    Event::of(data) == Some(Event::StopCancelled) && field(data, "cancelled_by") != Some("runtime")
}

/// `stopCancelledFallbackSummary`, keyed on the upstream `reason` values.
fn stop_cancelled_fallback(data: &Value) -> String {
    let ws = workspace(data);
    match field(data, "reason") {
        Some("user_interrupt") => format!("Grok turn interrupted in {}.", ws),
        Some("permission_rejected") | Some("permission_cancelled") => format!("Grok turn stopped: permission not granted in {}.", ws),
        Some("max_turns") => format!("Grok turn stopped: max turns reached in {}.", ws),
        Some("no_progress") => format!("Grok turn stopped: no progress in {}.", ws),
        _ => format!("Grok turn cancelled in {}.", ws),
    }
}

/// `notificationSummary`.
fn notification_summary(data: &Value) -> String {
    if is_idle_prompt(data) {
        return preview(data, "message").unwrap_or_else(|| format!("Grok is idle in {}.", workspace(data)));
    }
    preview(data, "message").unwrap_or_else(|| "Grok sent a notification.".to_string())
}

/// `implicitSummary`.
fn implicit_summary(event: Event, data: &Value) -> String {
    let ws = workspace(data);
    let tool = || field(data, "tool_name").unwrap_or("a tool").to_string();
    match event {
        Event::SessionStart => match field(data, "source").map(str::to_lowercase).as_deref() {
            Some("resume") => format!("Resumed Grok session in {}.", ws),
            _ => format!("Started Grok session in {}.", ws),
        },
        Event::SessionEnd => field(data, "reason").map(|r| format!("Grok session ended: {}.", r)).unwrap_or_else(|| format!("Grok session ended in {}.", ws)),
        Event::UserPromptSubmit => preview(data, "prompt").map(|p| format!("Prompt: {}", p)).unwrap_or_else(|| format!("Grok received a new prompt in {}.", ws)),
        Event::PreToolUse => format!("Grok is preparing {} in {}.", tool(), ws),
        Event::PostToolUse => format!("Grok finished {} in {}.", tool(), ws),
        Event::PostToolUseFailure => field(data, "error").map(|e| format!("Grok tool failed: {}", e)).unwrap_or_else(|| format!("Grok hit a tool error in {}.", ws)),
        Event::Stop => preview(data, "last_assistant_message").unwrap_or_else(|| format!("Grok completed a turn in {}.", ws)),
        Event::StopFailure => field(data, "error").map(|e| format!("Grok turn failed: {}", e)).unwrap_or_else(|| format!("Grok failed to finish a turn in {}.", ws)),
        Event::StopCancelled => preview(data, "last_assistant_message").unwrap_or_else(|| stop_cancelled_fallback(data)),
        Event::Notification => notification_summary(data),
        Event::SubagentStart => field(data, "agent_type").map(|t| format!("Started {} subagent.", t)).unwrap_or_else(|| format!("Started Grok subagent in {}.", ws)),
        Event::SubagentStop => format!("Finished Grok subagent in {}.", ws),
        Event::PreCompact => format!("Grok is compacting the conversation in {}.", ws),
        Event::PostCompact => format!("Grok finished compacting the conversation in {}.", ws),
        Event::PermissionDenied => format!("Grok permission was denied in {}.", ws),
    }
}

/// `toolInputPreview`: the most telling field of an object input, else the whole input as text.
fn tool_input_preview(data: &Value) -> Option<String> {
    let input = get(data, "tool_input")?;
    if let Value::Object(o) = input {
        for key in ["command", "file_path", "target_file", "pattern", "query", "prompt", "description", "url"] {
            if let Some(s) = o.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                return clipped(s, PREVIEW_CHARS);
            }
        }
    }
    clipped(&string_value(input), PREVIEW_CHARS)
}

/// `Some` for every Grok event (an event Open Island does not decode is not Grok's own report and is ignored).
pub fn classify(data: &Value) -> Option<Plan> {
    let Some(event) = Event::of(data) else { return Some(Plan::Ignore) };
    Some(match event {
        Event::SessionStart => Plan::SessionStart,
        Event::UserPromptSubmit => Plan::Start { prompt: common::prompt_100(get(data, "prompt")) },
        Event::PreToolUse => Plan::Working { tool: field(data, "tool_name").filter(|t| !t.trim().is_empty()).map(str::to_string), opens_turn: true },
        // idle_prompt settles a turn that reported none of the Stop-family events; once completed the Stop summary stays
        Event::Notification if is_idle_prompt(data) => Plan::Cancel,
        // PermissionDenied fires for a user's Reject (a StopCancelled with permission_rejected follows) and for a configured policy
        // deny (the model is told the tool was skipped and keeps working): it never settles the turn on its own
        Event::Notification
        | Event::PostToolUse
        | Event::PostToolUseFailure
        | Event::SubagentStart
        | Event::SubagentStop
        | Event::PreCompact
        | Event::PostCompact
        | Event::PermissionDenied => Plan::Note,
        Event::StopFailure => Plan::Fail { error: implicit_summary(event, data) },
        Event::Stop if is_genuine_turn_stop(data) => Plan::Stop,
        Event::Stop => Plan::Note,
        Event::StopCancelled => Plan::Cancel,
        Event::SessionEnd => Plan::End,
    })
}

/// The keys the session record learns from the payload (see `agents::meta_for`): the event's `implicitSummary`, the Claude Code hook it
/// stands for and, for a tool, what it is about.
pub fn meta(data: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    let Some(event) = Event::of(data) else { return m };
    // the observe-only Stop of a shutdown says nothing about the session
    if event == Event::Stop && !is_genuine_turn_stop(data) {
        return m;
    }
    m.insert("claudeHook".into(), json!(event.claude_hook()));
    m.insert("summary".into(), json!(implicit_summary(event, data)));
    if event == Event::PreToolUse {
        if let Some(p) = tool_input_preview(data) {
            m.insert("toolPreview".into(), json!(p));
        }
    }
    if is_user_initiated_cancellation(data) {
        m.insert("isInterrupt".into(), json!(true));
    }
    m
}

fn ended_marker(session: &str) -> PathBuf {
    paths::signal_dir().join(format!(".waitplay-ended-{}", signals::signal_file_id(session)))
}

/// `handleGrokHook`: SessionStart always re-opens a session; every other event is ignored once the session has ended, so a late hook
/// cannot rewrite the phase or summary after SessionEnd. The hook process has no session table of its own, so the end is remembered
/// in a marker file next to the other hand-off files.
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
        _ => !marker.exists(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(event: &str, extra: Value) -> Value {
        let mut v = json!({"cwd": "/tmp/worktree", "hookEventName": event, "sessionId": "grok-session-1"});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    }

    fn summary_of(v: &Value) -> String {
        meta(v).get("summary").and_then(Value::as_str).unwrap().to_string()
    }

    /// grokHookPayloadDecodesCamelCaseEnvelope
    #[test]
    fn the_camel_case_envelope_decodes() {
        let v = json!({
            "hookEventName": "pre_tool_use", "sessionId": "grok-session-1", "cwd": "/tmp/worktree", "workspaceRoot": "/tmp/worktree",
            "permissionMode": "default", "toolName": "run_terminal_command", "toolInput": {"command": "npm test"}, "toolUseId": "tool-1",
            "timestamp": "2026-08-01T12:00:00Z"
        });
        assert_eq!(Event::of(&v), Some(Event::PreToolUse));
        assert_eq!(field(&v, "tool_name"), Some("run_terminal_command"));
        assert_eq!(field(&v, "tool_use_id"), Some("tool-1"));
        assert_eq!(workspace(&v), "worktree");
        assert!(implicit_summary(Event::PreToolUse, &v).contains("run_terminal_command"));
        assert_eq!(classify(&v), Some(Plan::Working { tool: Some("run_terminal_command".into()), opens_turn: true }));
        assert_eq!(meta(&v)["toolPreview"], "npm test");
    }

    /// workspaceRootFallbackWhenCwdMissing
    #[test]
    fn workspace_root_stands_in_for_a_missing_cwd() {
        let v = json!({"hookEventName": "SessionStart", "sessionId": "grok-cwd-fallback", "workspaceRoot": "/tmp/from-workspace-root"});
        assert_eq!(workspace(&v), "from-workspace-root");
        assert_eq!(summary_of(&v), "Started Grok session in from-workspace-root.");
        let empty_cwd = json!({"hookEventName": "SessionStart", "sessionId": "s", "cwd": "", "workspaceRoot": "/tmp/from-workspace-root"});
        assert_eq!(workspace(&empty_cwd), "from-workspace-root");
    }

    /// grokHookEventNameAcceptsPascalCaseAndSnakeCase
    #[test]
    fn event_names_accept_pascal_and_snake_case() {
        let cases = [
            ("SessionStart", Event::SessionStart),
            ("session_start", Event::SessionStart),
            ("UserPromptSubmit", Event::UserPromptSubmit),
            ("user_prompt_submit", Event::UserPromptSubmit),
            ("PreToolUse", Event::PreToolUse),
            ("pre_tool_use", Event::PreToolUse),
            ("Stop", Event::Stop),
            ("stop", Event::Stop),
            ("PermissionDenied", Event::PermissionDenied),
            ("permission_denied", Event::PermissionDenied),
            ("PostCompact", Event::PostCompact),
            ("post_compact", Event::PostCompact),
            ("subagent_end", Event::SubagentStop),
            ("StopCancelled", Event::StopCancelled),
            ("stop_cancelled", Event::StopCancelled),
            ("stopCancelled", Event::StopCancelled),
        ];
        for (raw, expected) in cases {
            assert_eq!(Event::of(&json!({ "hookEventName": raw })), Some(expected), "raw {}", raw);
            assert_eq!(Event::of(&json!({ "hook_event_name": raw })), Some(expected), "raw {}", raw);
        }
        assert_eq!(Event::of(&json!({"hookEventName": "Whatever"})), None);
        assert_eq!(classify(&json!({"hookEventName": "Whatever"})), Some(Plan::Ignore));
    }

    /// genuineTurnStopFiltersSessionEndFire
    #[test]
    fn only_an_end_turn_or_a_reasonless_stop_completes() {
        assert!(is_genuine_turn_stop(&payload("Stop", json!({"reason": "end_turn"}))));
        assert!(!is_genuine_turn_stop(&payload("Stop", json!({"reason": "shutdown"}))));
        // no reason: older Grok builds
        assert!(is_genuine_turn_stop(&payload("Stop", json!({}))));
        assert!(!is_genuine_turn_stop(&payload("StopCancelled", json!({}))));
        assert_eq!(classify(&payload("Stop", json!({"reason": "end_turn"}))), Some(Plan::Stop));
        assert_eq!(classify(&payload("Stop", json!({}))), Some(Plan::Stop));
        // the observe-only fire keeps the turn alive and says nothing else
        let shutdown = payload("Stop", json!({"reason": "shutdown", "lastAssistantMessage": "bye"}));
        assert_eq!(classify(&shutdown), Some(Plan::Note));
        assert!(meta(&shutdown).is_empty());
    }

    /// stopCancelledPayloadDecodesCancellationFields
    #[test]
    fn stop_cancelled_carries_its_cancellation_fields() {
        for raw in ["StopCancelled", "stop_cancelled", "stopCancelled"] {
            let v = json!({
                "hookEventName": raw, "sessionId": "grok-cancelled", "cwd": "/tmp/worktree", "reason": "user_interrupt", "cancelledBy": "user",
                "cancelTrigger": "ctrl_c", "reasonDetails": "Interrupted by user", "lastAssistantMessage": "Partial answer.", "promptId": "prompt-7"
            });
            assert_eq!(Event::of(&v), Some(Event::StopCancelled), "raw {}", raw);
            assert_eq!(field(&v, "reason"), Some("user_interrupt"));
            assert_eq!(field(&v, "cancelled_by"), Some("user"));
            assert_eq!(field(&v, "cancel_trigger"), Some("ctrl_c"));
            assert_eq!(field(&v, "reason_details"), Some("Interrupted by user"));
            assert_eq!(field(&v, "prompt_id"), Some("prompt-7"));
            assert_eq!(summary_of(&v), "Partial answer.");
            assert!(!is_genuine_turn_stop(&v));
            assert_eq!(classify(&v), Some(Plan::Cancel));
        }
        let bare = payload("StopCancelled", json!({"reason": "max_turns", "cancelledBy": "runtime"}));
        assert_eq!(summary_of(&bare), "Grok turn stopped: max turns reached in worktree.");
        assert!(!is_user_initiated_cancellation(&bare));
        assert!(!meta(&bare).contains_key("isInterrupt"));

        let interrupted = payload("StopCancelled", json!({"reason": "user_interrupt", "cancelledBy": "user"}));
        assert!(is_user_initiated_cancellation(&interrupted));
        assert_eq!(meta(&interrupted)["isInterrupt"], true);
        assert!(is_user_initiated_cancellation(&payload("StopCancelled", json!({}))));
        assert!(!is_user_initiated_cancellation(&payload("Stop", json!({"reason": "end_turn"}))));
    }

    #[test]
    fn stop_cancelled_fallback_summaries_follow_the_reason() {
        let s = |reason: &str| summary_of(&payload("StopCancelled", json!({ "reason": reason })));
        assert_eq!(s("user_interrupt"), "Grok turn interrupted in worktree.");
        assert_eq!(s("permission_rejected"), "Grok turn stopped: permission not granted in worktree.");
        assert_eq!(s("permission_cancelled"), "Grok turn stopped: permission not granted in worktree.");
        assert_eq!(s("max_turns"), "Grok turn stopped: max turns reached in worktree.");
        assert_eq!(s("no_progress"), "Grok turn stopped: no progress in worktree.");
        assert_eq!(s("unknown"), "Grok turn cancelled in worktree.");
        assert_eq!(summary_of(&payload("StopCancelled", json!({}))), "Grok turn cancelled in worktree.");
    }

    #[test]
    fn every_event_has_its_summary() {
        assert_eq!(summary_of(&payload("SessionStart", json!({"source": "Resume"}))), "Resumed Grok session in worktree.");
        assert_eq!(summary_of(&payload("SessionStart", json!({"source": "startup"}))), "Started Grok session in worktree.");
        assert_eq!(summary_of(&payload("SessionEnd", json!({"reason": "exit"}))), "Grok session ended: exit.");
        assert_eq!(summary_of(&payload("SessionEnd", json!({}))), "Grok session ended in worktree.");
        assert_eq!(summary_of(&payload("UserPromptSubmit", json!({"prompt": "fix\nthe   build"}))), "Prompt: fix the build");
        assert_eq!(summary_of(&payload("UserPromptSubmit", json!({}))), "Grok received a new prompt in worktree.");
        assert_eq!(summary_of(&payload("PreToolUse", json!({}))), "Grok is preparing a tool in worktree.");
        assert_eq!(summary_of(&payload("PostToolUse", json!({"toolName": "edit"}))), "Grok finished edit in worktree.");
        assert_eq!(summary_of(&payload("PostToolUseFailure", json!({"error": "boom"}))), "Grok tool failed: boom");
        assert_eq!(summary_of(&payload("PostToolUseFailure", json!({}))), "Grok hit a tool error in worktree.");
        assert_eq!(summary_of(&payload("Stop", json!({"lastAssistantMessage": "All done."}))), "All done.");
        assert_eq!(summary_of(&payload("Stop", json!({}))), "Grok completed a turn in worktree.");
        assert_eq!(summary_of(&payload("StopFailure", json!({"error": "rate limited"}))), "Grok turn failed: rate limited");
        assert_eq!(summary_of(&payload("StopFailure", json!({}))), "Grok failed to finish a turn in worktree.");
        assert_eq!(summary_of(&payload("SubagentStart", json!({"agentType": "explore"}))), "Started explore subagent.");
        assert_eq!(summary_of(&payload("SubagentStart", json!({}))), "Started Grok subagent in worktree.");
        assert_eq!(summary_of(&payload("SubagentStop", json!({}))), "Finished Grok subagent in worktree.");
        assert_eq!(summary_of(&payload("PreCompact", json!({}))), "Grok is compacting the conversation in worktree.");
        assert_eq!(summary_of(&payload("PostCompact", json!({}))), "Grok finished compacting the conversation in worktree.");
        assert_eq!(summary_of(&payload("PermissionDenied", json!({}))), "Grok permission was denied in worktree.");
    }

    /// idlePromptNotificationSettlesRunningSession / nonIdleNotificationKeepsSessionRunning
    #[test]
    fn idle_prompt_settles_and_other_notifications_only_speak() {
        let idle = payload("Notification", json!({"message": "Grok is waiting for input", "notificationType": "idle_prompt"}));
        assert!(is_idle_prompt(&idle));
        assert_eq!(classify(&idle), Some(Plan::Cancel));
        assert_eq!(summary_of(&idle), "Grok is waiting for input");
        let shouting = payload("Notification", json!({"notificationType": "IDLE_PROMPT"}));
        assert_eq!(classify(&shouting), Some(Plan::Cancel));
        assert_eq!(summary_of(&shouting), "Grok is idle in worktree.");

        let ask = payload("Notification", json!({"message": "Grok needs permission to run npm test", "notificationType": "permission_prompt"}));
        assert!(!is_idle_prompt(&ask));
        assert_eq!(classify(&ask), Some(Plan::Note));
        assert_eq!(summary_of(&ask), "Grok needs permission to run npm test");
        assert_eq!(summary_of(&payload("Notification", json!({}))), "Grok sent a notification.");
    }

    /// permissionDeniedKeepsSessionRunningUntilStopCancelled, postToolUseFailureDoesNotLeaveSessionRunning, stopFailureDoesNotLeaveSessionRunning
    #[test]
    fn events_map_onto_plans() {
        assert_eq!(classify(&payload("SessionStart", json!({}))), Some(Plan::SessionStart));
        assert_eq!(classify(&payload("UserPromptSubmit", json!({"prompt": "do the thing"}))), Some(Plan::Start { prompt: "do the thing".into() }));
        for e in ["PostToolUse", "PostToolUseFailure", "SubagentStart", "SubagentStop", "PreCompact", "PostCompact", "PermissionDenied"] {
            assert_eq!(classify(&payload(e, json!({}))), Some(Plan::Note), "{}", e);
        }
        assert_eq!(classify(&payload("StopFailure", json!({"error": "boom"}))), Some(Plan::Fail { error: "Grok turn failed: boom".into() }));
        assert_eq!(classify(&payload("StopCancelled", json!({}))), Some(Plan::Cancel));
        assert_eq!(classify(&payload("SessionEnd", json!({}))), Some(Plan::End));
    }

    #[test]
    fn the_session_record_reads_the_hook_it_stands_for() {
        let hook = |e: &str| meta(&payload(e, json!({})))["claudeHook"].as_str().unwrap().to_string();
        assert_eq!(hook("Stop"), "Stop");
        assert_eq!(hook("StopCancelled"), "Stop");
        assert_eq!(hook("stop_failure"), "StopFailure");
        assert_eq!(hook("UserPromptSubmit"), "UserPromptSubmit");
        assert_eq!(hook("permission_denied"), "PermissionDenied");
        assert!(meta(&json!({"hookEventName": "Nope"})).is_empty());
    }

    #[test]
    fn a_tool_preview_prefers_the_telling_field() {
        let p = |input: Value| tool_input_preview(&payload("PreToolUse", json!({ "toolInput": input })));
        assert_eq!(p(json!({"file_path": "/a/b.rs", "command": "ls"})).as_deref(), Some("ls"));
        assert_eq!(p(json!({"target_file": "/a/b.rs"})).as_deref(), Some("/a/b.rs"));
        assert_eq!(p(json!({"other": 1})).as_deref(), Some("{other: 1}"));
        assert_eq!(p(json!("plain")).as_deref(), Some("plain"));
        assert_eq!(tool_input_preview(&payload("PreToolUse", json!({}))), None);
    }

    /// lateEventAfterSessionEndDoesNotResurrectSession, grokSessionEndMarksSessionEnded
    #[test]
    fn a_late_hook_cannot_wake_an_ended_session() {
        let session = format!("grok-test-ended-{}", std::process::id());
        let _ = std::fs::remove_file(ended_marker(&session));
        assert!(admit(&session, &Plan::Start { prompt: "x".into() }));
        assert!(admit(&session, &Plan::End));
        assert!(!admit(&session, &Plan::Start { prompt: "late prompt".into() }));
        assert!(!admit(&session, &Plan::Note));
        assert!(!admit(&session, &Plan::Stop));
        // SessionStart always re-opens
        assert!(admit(&session, &Plan::SessionStart));
        assert!(admit(&session, &Plan::Note));
        let _ = std::fs::remove_file(ended_marker(&session));
    }
}
