// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Gemini CLI's hook payload. Port of `GeminiHooks.swift` (the `GeminiHookPayload` fields, the wording of `implicitSummary`, the
//! answer / prompt metadata) and of `BridgeServer.handleGeminiHook`:
//!
//! | `hook_event_name` | Open Island                                              | here                                              |
//! |-------------------|----------------------------------------------------------|---------------------------------------------------|
//! | `SessionStart`    | `sessionStarted`, phase completed                        | `session_started`                                 |
//! | `BeforeAgent`     | `activityUpdated`, phase running, "Prompt: ..."          | `task_started` with the prompt                    |
//! | `AfterAgent`      | `sessionCompleted`, the answer as summary                | `task_completed`                                  |
//! | `SessionEnd`      | `sessionCompleted` as interrupt + session end            | `session_ended`                                   |
//! | `Notification`    | `activityUpdated`, the message as summary, phase kept    | [`Plan::Note`]: the words, never the status       |
//!
//! Gemini's hooks are fire-and-forget (nothing is ever printed on stdout), and Open Island installs exactly these five events, so a
//! permission `Notification` is a line of text and not a "needs you" state: nothing would tell the session when the user answered.
//! The terminal the session runs in (Open Island's `withRuntimeContext`) is found from the hook's environment and the process tree
//! for every agent alike (`common::term_env_value`, `parent_pid_or_self`), not per agent.

use crate::agents::{event_key, get, Plan};
use crate::common;
use serde_json::{json, Map, Value};
use waitplay_core::claude::{clipped, workspace_name, PREVIEW_CHARS};
use waitplay_core::session_state::extract_gemini_completion_body;

const AGENT: &str = "Gemini CLI";

/// How much of an answer is kept for the completion card (`preserveNewlinesClipped(limit: 8000)`): the end, where the answer is.
const BODY_CHARS: usize = 8000;
/// What the session record keeps of the answer (`ClaudeMeta` takes the same).
const MESSAGE_CHARS: usize = 300;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Event {
    SessionStart,
    SessionEnd,
    BeforeAgent,
    AfterAgent,
    Notification,
}

impl Event {
    fn of(data: &Value) -> Option<Event> {
        Some(match event_key(data).as_str() {
            "sessionstart" => Event::SessionStart,
            "sessionend" => Event::SessionEnd,
            "beforeagent" => Event::BeforeAgent,
            "afteragent" => Event::AfterAgent,
            "notification" => Event::Notification,
            _ => return None,
        })
    }

    /// The Claude Code hook this event stands for: `ClaudeMeta` reads the prompt of a `UserPromptSubmit` as the latest one and ends
    /// what a turn had open at a `Stop`.
    fn claude_hook(self) -> &'static str {
        match self {
            Event::SessionStart => "SessionStart",
            Event::SessionEnd => "SessionEnd",
            Event::BeforeAgent => "UserPromptSubmit",
            Event::AfterAgent => "Stop",
            Event::Notification => "Notification",
        }
    }
}

fn field<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    get(data, key).and_then(Value::as_str)
}

/// `workspaceName`: the folder the session works in (the hook's own when the payload names none).
fn workspace(data: &Value) -> String {
    let cwd = field(data, "cwd").filter(|c| !c.is_empty()).map(str::to_string).or_else(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned()));
    workspace_name(cwd.as_deref().unwrap_or(""))
}

/// `promptResponsePreview`.
fn response_preview(data: &Value) -> Option<String> {
    clipped(field(data, "prompt_response")?, PREVIEW_CHARS)
}

/// `notificationSummary`.
fn notification_summary(data: &Value) -> String {
    field(data, "message").and_then(|m| clipped(m, PREVIEW_CHARS)).unwrap_or_else(|| format!("{} sent a notification.", AGENT))
}

/// `implicitSummary`, with the session-end wording `handleGeminiHook` gives a reason.
fn summary(event: Event, data: &Value) -> String {
    let ws = workspace(data);
    match event {
        Event::SessionStart => match field(data, "source").map(str::to_lowercase).as_deref() {
            Some("resume") => format!("Resumed {} session in {}.", AGENT, ws),
            Some("clear") => format!("Cleared {} session in {}.", AGENT, ws),
            _ => format!("Started {} session in {}.", AGENT, ws),
        },
        Event::SessionEnd => match field(data, "reason") {
            Some(reason) => format!("{} session ended: {}.", AGENT, reason),
            None => format!("{} session ended in {}.", AGENT, ws),
        },
        Event::BeforeAgent => match field(data, "prompt").and_then(|p| clipped(p, PREVIEW_CHARS)) {
            Some(p) => format!("Prompt: {}", p),
            None => format!("{} started a new turn in {}.", AGENT, ws),
        },
        Event::AfterAgent => response_preview(data).unwrap_or_else(|| format!("{} completed a turn in {}.", AGENT, ws)),
        Event::Notification => notification_summary(data),
    }
}

/// `completionAssistantMessageText`: the answer's last block of paragraphs without the copy Gemini sometimes appends to it, else the
/// one-line preview.
fn completion_text(data: &Value) -> Option<String> {
    let response = field(data, "prompt_response").filter(|r| !r.is_empty())?;
    let chars = response.chars().count();
    // the newest part of an answer is its end
    let body: String = if chars <= BODY_CHARS { response.to_string() } else { response.chars().skip(chars - BODY_CHARS).collect() };
    let trimmed = body.trim();
    let extracted = if trimmed.is_empty() { None } else { extract_gemini_completion_body(trimmed) };
    let text = extracted.or_else(|| response_preview(data))?;
    Some(text.chars().take(MESSAGE_CHARS).collect())
}

/// `Some` for the five events Open Island decodes; anything else (a tool event, a compaction) goes through the generic classification.
pub fn classify(data: &Value) -> Option<Plan> {
    Some(match Event::of(data)? {
        Event::SessionStart => Plan::SessionStart,
        Event::BeforeAgent => Plan::Start { prompt: common::prompt_100(get(data, "prompt")) },
        Event::AfterAgent => Plan::Stop,
        Event::SessionEnd => Plan::End,
        Event::Notification => Plan::Note,
    })
}

/// What the session record learns from the payload (`defaultGeminiMetadata` and the summary of `handleGeminiHook`).
pub fn meta(data: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    let Some(event) = Event::of(data) else { return m };
    m.insert("claudeHook".into(), json!(event.claude_hook()));
    m.insert("summary".into(), json!(summary(event, data)));
    let mut put = |key: &str, value: Option<String>| {
        if let Some(v) = value.filter(|v| !v.trim().is_empty()) {
            m.insert(key.into(), Value::String(v));
        }
    };
    put("transcript", field(data, "transcript_path").map(str::to_string));
    put("prompt", field(data, "prompt").map(str::to_string));
    put("lastMessage", completion_text(data));
    put("source", field(data, "source").map(str::to_string));
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use waitplay_core::claude::{string_value, ClaudeMeta};
    use waitplay_core::AgentEvent;

    fn payload(event: &str, extra: Value) -> Value {
        let mut v = json!({"cwd": "/tmp/worktree", "hook_event_name": event, "session_id": "gemini-session-1"});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    }

    fn text_of(m: &Map<String, Value>, key: &str) -> Option<String> {
        m.get(key).and_then(Value::as_str).map(str::to_string)
    }

    /// geminiHookPayloadDecodesNotification
    #[test]
    fn a_notification_decodes_into_a_summary_and_rendered_details() {
        let data = json!({
            "cwd": "/tmp/worktree",
            "hook_event_name": "Notification",
            "session_id": "gemini-session-1",
            "message": "Gemini CLI requires permission to continue.",
            "notification_type": "ToolPermission",
            "details": {"tool_name": "run_shell_command", "file_path": "/tmp/worktree/package.json"}
        });
        assert_eq!(Event::of(&data), Some(Event::Notification));
        assert_eq!(notification_summary(&data), "Gemini CLI requires permission to continue.");
        // `renderedDetails`: the details as one line, keys in sorted order, 160 characters at most
        assert_eq!(clipped(&string_value(&data["details"]), 160).as_deref(), Some("{file_path: /tmp/worktree/package.json, tool_name: run_shell_command}"));
        assert_eq!(classify(&data), Some(Plan::Note));
        assert_eq!(text_of(&meta(&data), "summary").as_deref(), Some("Gemini CLI requires permission to continue."));
    }

    #[test]
    fn a_notification_without_a_message_has_a_generic_summary() {
        assert_eq!(notification_summary(&json!({})), "Gemini CLI sent a notification.");
        assert_eq!(notification_summary(&json!({"message": "  \n "})), "Gemini CLI sent a notification.");
        let long = "x".repeat(200);
        let s = notification_summary(&json!({ "message": long }));
        assert_eq!(s.chars().count(), 110);
        assert!(s.ends_with('\u{2026}'));
    }

    /// Open Island registers exactly these five events; any other event is not Gemini's own report.
    #[test]
    fn the_five_events_map_onto_plans() {
        assert_eq!(classify(&payload("SessionStart", json!({"source": "startup"}))), Some(Plan::SessionStart));
        assert_eq!(classify(&payload("SessionStart", json!({"source": "compact"}))), Some(Plan::SessionStart));
        assert_eq!(classify(&payload("BeforeAgent", json!({"prompt": "fix the build"}))), Some(Plan::Start { prompt: "fix the build".into() }));
        assert_eq!(classify(&payload("AfterAgent", json!({"prompt_response": "Done."}))), Some(Plan::Stop));
        assert_eq!(classify(&payload("SessionEnd", json!({"reason": "exit"}))), Some(Plan::End));
        assert_eq!(classify(&payload("Notification", json!({}))), Some(Plan::Note));
        assert_eq!(classify(&payload("BeforeTool", json!({}))), None);
        assert_eq!(classify(&json!({})), None);
        // the prompt that opens a turn is shaped like Claude Code's: its first 100 characters
        let long = "p".repeat(250);
        assert_eq!(classify(&payload("BeforeAgent", json!({ "prompt": long }))), Some(Plan::Start { prompt: "p".repeat(100) }));
    }

    #[test]
    fn summaries_follow_implicit_summary() {
        let s = |event: &str, extra: Value| text_of(&meta(&payload(event, extra)), "summary").unwrap();
        assert_eq!(s("SessionStart", json!({})), "Started Gemini CLI session in worktree.");
        assert_eq!(s("SessionStart", json!({"source": "resume"})), "Resumed Gemini CLI session in worktree.");
        assert_eq!(s("SessionStart", json!({"source": "Clear"})), "Cleared Gemini CLI session in worktree.");
        assert_eq!(s("BeforeAgent", json!({"prompt": "Explain the current repository status."})), "Prompt: Explain the current repository status.");
        assert_eq!(s("BeforeAgent", json!({})), "Gemini CLI started a new turn in worktree.");
        assert_eq!(s("AfterAgent", json!({"prompt_response": "Done."})), "Done.");
        assert_eq!(s("AfterAgent", json!({})), "Gemini CLI completed a turn in worktree.");
        // the end of a session says why when Gemini does
        assert_eq!(s("SessionEnd", json!({"reason": "exit"})), "Gemini CLI session ended: exit.");
        assert_eq!(s("SessionEnd", json!({})), "Gemini CLI session ended in worktree.");
    }

    /// geminiMetadataTracksPromptAndResponse
    #[test]
    fn the_prompt_and_the_answer_reach_the_session_record() {
        let before = meta(&payload("BeforeAgent", json!({"prompt": "Explain the current repository status.", "transcript_path": "/home/me/.gemini/tmp/chat.json"})));
        assert_eq!(text_of(&before, "claudeHook").as_deref(), Some("UserPromptSubmit"));
        assert_eq!(text_of(&before, "prompt").as_deref(), Some("Explain the current repository status."));
        assert_eq!(text_of(&before, "transcript").as_deref(), Some("/home/me/.gemini/tmp/chat.json"));
        let after = meta(&payload("AfterAgent", json!({"prompt_response": "The repository has local Gemini integration changes."})));
        assert_eq!(text_of(&after, "claudeHook").as_deref(), Some("Stop"));
        assert_eq!(text_of(&after, "lastMessage").as_deref(), Some("The repository has local Gemini integration changes."));

        // what the bridge makes of them
        let mut record = ClaudeMeta::default();
        record.absorb(AgentEvent::TaskStarted, &before, 1_000);
        record.absorb(AgentEvent::TaskCompleted, &after, 2_000);
        assert_eq!(record.initial_prompt.as_deref(), Some("Explain the current repository status."));
        assert_eq!(record.last_prompt.as_deref(), Some("Explain the current repository status."));
        assert_eq!(record.last_message.as_deref(), Some("The repository has local Gemini integration changes."));
        assert_eq!(record.summary.as_deref(), Some("The repository has local Gemini integration changes."));
        assert_eq!(record.transcript.as_deref(), Some("/home/me/.gemini/tmp/chat.json"));
    }

    /// geminiMetadataStoresAssistantPreviewInsteadOfFullMultilineResponse: the summary is a one-line preview, the card gets the text.
    #[test]
    fn the_summary_is_a_one_line_preview_of_a_multiline_answer() {
        let response = "Here is the first paragraph of the answer.\n\nHere is the second paragraph with process details that should not be shown in full.\n\nFinal summary line.";
        let m = meta(&payload("AfterAgent", json!({ "prompt_response": response })));
        let summary = text_of(&m, "summary").unwrap();
        assert_eq!(Some(summary.clone()), clipped(response, 110));
        assert_ne!(summary, response);
        assert!(!summary.contains('\n'));
        assert!(summary.ends_with('\u{2026}'));
        // a short answer is whole
        assert_eq!(completion_text(&json!({"prompt_response": "Done."})).as_deref(), Some("Done."));
    }

    /// geminiCompletionMessageUsesLastBodySegmentAndDropsRepeatedTail
    #[test]
    fn the_completion_text_uses_the_last_block_and_drops_the_repeated_tail() {
        let response = "I'll review the integration guide and summarize the migration plan.\n\n \n\n \nThe migration plan has three concrete steps:\n\n1. Update the request validation layer.\n2. Migrate the endpoint signatures to the new types.\n3. Regenerate the API examples for the docs.\n\nThis keeps the rollout incremental and reduces migration risk for the API team.\n\nIn short, the migration should stay incremental so each stage is easy to verify.\n\nhe migration plan has three concrete steps:\n\n1. Update the request validation layer.\n2. Migrate the endpoint signatures to the new types.\n3. Regenerate the API examples for the docs.\n\nThis keeps the rollout incremental and reduces migration risk for the API team.\n\nIn short, the migration should stay incremental so each stage is easy to verify.";
        let body = extract_gemini_completion_body(response).unwrap();
        assert!(body.starts_with("The migration plan has three concrete steps:"));
        assert!(!body.contains("I'll review the integration guide"));
        assert!(!body.contains("\n\nhe migration plan has three concrete steps:"));
        assert_eq!(body.matches("In short, the migration should stay incremental so each stage is easy to verify.").count(), 1);
        // the session record gets it (cut to what it keeps)
        let last = completion_text(&json!({ "prompt_response": response })).unwrap();
        assert!(last.starts_with("The migration plan has three concrete steps:"));
        assert!(last.chars().count() <= MESSAGE_CHARS);
    }

    /// geminiCompletionMessageDropsRepeatedTailAfterWhitespaceNormalization
    #[test]
    fn a_repeated_tail_that_differs_only_in_whitespace_is_dropped() {
        let response = "Updated the API query parameter guide with typed examples:\n- Added the recommended annotated syntax.\n- Added support for repeated query values.\n- Added advanced metadata examples.\n- Updated the snippets for Python 3.10+.\n\nUpdated the API query parameter guide with typed examples:\n- Added the recommended annotated syntax .\n- Added support for repeated query values.\n- Added advanced metadata examples.\n- Updated the snippets for Python 3.10+.";
        let body = extract_gemini_completion_body(response).unwrap();
        assert!(body.starts_with("Updated the API query parameter guide with typed examples:"));
        assert!(!body.contains("Updated the API query parameter guide with typed examples:\n- Added the recommended annotated syntax ."));
        assert_eq!(body.matches("- Updated the snippets for Python 3.10+.").count(), 1);
    }

    /// An answer longer than the body limit keeps its end, where the answer is.
    #[test]
    fn a_very_long_answer_keeps_its_end() {
        let response = format!("{}\n\n\nThe actual answer.", "noise ".repeat(3000));
        assert_eq!(completion_text(&json!({ "prompt_response": response })).as_deref(), Some("The actual answer."));
    }

    #[test]
    fn an_empty_answer_leaves_the_message_alone() {
        assert_eq!(completion_text(&json!({})), None);
        assert_eq!(completion_text(&json!({"prompt_response": ""})), None);
        assert_eq!(completion_text(&json!({"prompt_response": "   \n "})), None);
        let m = meta(&payload("AfterAgent", json!({"prompt_response": ""})));
        assert!(m.get("lastMessage").is_none());
        assert_eq!(text_of(&m, "summary").as_deref(), Some("Gemini CLI completed a turn in worktree."));
    }

    /// geminiNotificationBecomesActivityUpdate + geminiAfterAgentEmitsSessionCompletedWithoutEndingSession: the bridge side is in
    /// `waitplay-bridge` (`non_claude_hooks_*`), here the shape of what is sent.
    #[test]
    fn a_notification_is_passive_text_and_an_answer_is_a_completion() {
        let note = meta(&payload("Notification", json!({"notification_type": "ToolPermission", "message": "Gemini CLI requires permission to run a tool."})));
        assert_eq!(text_of(&note, "claudeHook").as_deref(), Some("Notification"));
        assert_eq!(text_of(&note, "summary").as_deref(), Some("Gemini CLI requires permission to run a tool."));
        assert!(note.get("prompt").is_none() && note.get("lastMessage").is_none());
        assert_eq!(classify(&payload("AfterAgent", json!({"prompt_response": "Done."}))), Some(Plan::Stop));
    }

    #[test]
    fn the_start_source_is_kept() {
        let m = meta(&payload("SessionStart", json!({"source": "resume"})));
        assert_eq!(text_of(&m, "source").as_deref(), Some("resume"));
        assert_eq!(text_of(&m, "claudeHook").as_deref(), Some("SessionStart"));
        assert!(meta(&json!({"hook_event_name": "BeforeTool"})).is_empty());
    }
}
