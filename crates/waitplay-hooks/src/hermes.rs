// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Hermes Agent's shell hooks: Open Island's `HermesHookPayload` (event names, `extra`, summaries, the clarify / approval cards) and
//! `BridgeServer.handleHermesHook` (what each event does to the session), expressed through the bridge's event kinds and `data` keys.
//!
//! Hermes pipes `{hook_event_name, session_id, cwd, tool_name, tool_input, extra}` to the hook; `extra` holds every other kwarg of
//! the event (`user_message`, `assistant_response`, `model`, `platform`, `child_role`, `command`, `description`, `tool_call_id`, ...).
//! The hook is fire-and-forget: anything written to stdout would be read by Hermes as a directive, so nothing is ever printed.
//!
//! | Hermes event           | Open Island                                    | here                                        |
//! |------------------------|------------------------------------------------|---------------------------------------------|
//! | `on_session_start`     | session created, phase running                 | `task_running` (opens the turn)             |
//! | `pre_api_request`      | metadata (prompt/model) + running              | `task_running` + prompt                     |
//! | `pre_tool_call`        | running; `clarify` is a question card          | `task_running`; `clarify`: `waiting_for_input` |
//! | `pre_approval_request` | approval card, waiting                         | `waiting_for_input`                         |
//! | `post_llm_call`        | metadata + completed (assistant reply)         | `task_completed` + reply                    |
//! | `subagent_stop`        | completed ("Hermes subagent (role) finished")  | `task_completed`                            |
//! | `on_session_end`       | completed only if not completed yet; never a real end (it fires after *every* `run_conversation`) | `task_completed` only while a turn is open |

use crate::agents::Plan;
use serde_json::{json, Map, Value};
use waitplay_core::claude as cc;

/// Open Island's `HermesHookEventName`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    OnSessionStart,
    OnSessionEnd,
    PostLlmCall,
    SubagentStop,
    PreToolCall,
    PreApprovalRequest,
    PreApiRequest,
}

impl Event {
    fn of(data: &Value) -> Option<Event> {
        let name = data.get("hook_event_name").or_else(|| data.get("hookEventName"))?.as_str()?;
        Some(match name {
            "on_session_start" => Event::OnSessionStart,
            "on_session_end" => Event::OnSessionEnd,
            "post_llm_call" => Event::PostLlmCall,
            "subagent_stop" => Event::SubagentStop,
            "pre_tool_call" => Event::PreToolCall,
            "pre_approval_request" => Event::PreApprovalRequest,
            "pre_api_request" => Event::PreApiRequest,
            _ => return None,
        })
    }

    /// The Claude Code hook the bridge's session record (`ClaudeMeta::absorb`) treats this event like: it decides whether a prompt
    /// replaces the last one, and whether the running tool and the subagents are over.
    fn claude_hook(self) -> &'static str {
        match self {
            Event::OnSessionStart => "SessionStart",
            Event::PreApiRequest => "UserPromptSubmit",
            Event::PreToolCall => "PreToolUse",
            Event::PreApprovalRequest => "PermissionRequest",
            // a finished turn (also what a session end means for Hermes, see `on_session_end`)
            Event::PostLlmCall | Event::SubagentStop | Event::OnSessionEnd => "Stop",
        }
    }
}

/// Characters of an assistant reply kept for the completion card (Open Island's `preserveNewlinesFromStart(.., limit: 20000)`).
const REPLY_LIMIT: usize = 20_000;
/// A user message is shown as one clipped line; this is only a bound on what travels to the bridge.
const PROMPT_LIMIT: usize = 2_000;
/// Open Island's `clipped(_, limit: 110)`.
const PREVIEW: usize = cc::PREVIEW_CHARS;

/// A string of the payload's `extra` object (Open Island's `extraValue(forKey:)`).
fn extra_value<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    data.get("extra")?.get(key)?.as_str()
}

fn tool_name(data: &Value) -> Option<&str> {
    data.get("tool_name").and_then(Value::as_str).filter(|t| !t.is_empty())
}

fn workspace(data: &Value) -> String {
    cc::workspace_name(data.get("cwd").and_then(Value::as_str).unwrap_or(""))
}

fn user_message(data: &Value) -> Option<&str> {
    extra_value(data, "user_message").filter(|m| !m.trim().is_empty())
}

fn assistant_response(data: &Value) -> Option<&str> {
    extra_value(data, "assistant_response").filter(|m| !m.trim().is_empty())
}

/// The start of a long text with its newlines, `…` marking the cut: the summary at the top of a reply matters most on the card.
fn from_start(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    let mut head: String = value.chars().take(limit).collect();
    head.push('\u{2026}');
    head
}

// ── the clarify question and the approval card ───────────────────────────────────────────────────────────────────────────

/// One choice of a question; `allows_freeform` marks the synthesized "Other" the user types into.
#[derive(Debug, PartialEq)]
struct QuestionOption {
    label: String,
    description: String,
    allows_freeform: bool,
}

#[derive(Debug, PartialEq)]
struct QuestionItem {
    question: String,
    header: String,
    options: Vec<QuestionOption>,
    multi_select: bool,
}

/// Open Island's `QuestionPrompt` as `hitlQuestionPrompt` builds it.
#[derive(Debug, PartialEq)]
struct QuestionPrompt {
    title: String,
    questions: Vec<QuestionItem>,
}

/// The `clarify` tool's questions (`tool_input.questions[]` with `question`, `header`, `options[].label/description`, `multi_select`).
/// A question without options is dropped, every kept one gets an "Other" to type into; `None` when no question is left or the call
/// is not a `pre_tool_call` of `clarify`.
fn question_prompt(data: &Value) -> Option<QuestionPrompt> {
    if Event::of(data) != Some(Event::PreToolCall) || tool_name(data) != Some("clarify") {
        return None;
    }
    let raw = data.get("tool_input")?.get("questions")?.as_array()?;
    let questions: Vec<QuestionItem> = raw
        .iter()
        .filter_map(|q| {
            let question = q.get("question")?.as_str()?.to_string();
            let mut options: Vec<QuestionOption> = q
                .get("options")?
                .as_array()?
                .iter()
                .filter_map(|o| Some(QuestionOption { label: o.get("label")?.as_str()?.to_string(), description: o.get("description").and_then(Value::as_str).unwrap_or("").to_string(), allows_freeform: false }))
                .collect();
            if options.is_empty() {
                return None;
            }
            options.push(QuestionOption { label: "Other".into(), description: String::new(), allows_freeform: true });
            let flag = |key: &str| q.get(key).and_then(Value::as_bool);
            Some(QuestionItem {
                question,
                header: q.get("header").and_then(Value::as_str).unwrap_or("").to_string(),
                options,
                multi_select: flag("multi_select").or_else(|| flag("multiSelect")).unwrap_or(false),
            })
        })
        .collect();
    if questions.is_empty() {
        return None;
    }
    let title = if questions.len() == 1 { questions[0].question.clone() } else { format!("Hermes has {} questions for you.", questions.len()) };
    Some(QuestionPrompt { title, questions })
}

/// What the card says while Hermes waits on a `clarify` call. Open Island only knows the `questions[]` shape; a plain
/// `{question, choices}` call (the tool's own argument names) and a call with nothing readable still block the turn, so they wait too.
fn clarify_prompt(data: &Value) -> String {
    if let Some(prompt) = question_prompt(data) {
        return clip_text(&prompt.title, 300);
    }
    let asked = data.get("tool_input").and_then(|i| i.get("question")).and_then(Value::as_str).and_then(|q| cc::clipped(q, 300));
    asked.unwrap_or_else(|| "Hermes has a question for you".to_string())
}

fn clip_text(value: &str, limit: usize) -> String {
    cc::clipped(value, limit).unwrap_or_default()
}

/// Open Island's `hitlPermissionRequest`, flattened to the line the card shows: the title (the description, else "Hermes needs
/// approval") and what is waiting for approval (`extra.command`, `tool_name` as the fallback).
fn approval_prompt(data: &Value) -> String {
    let command = extra_value(data, "command").or_else(|| tool_name(data)).and_then(|c| cc::clipped(c, 240));
    let title = extra_value(data, "description").and_then(|d| cc::clipped(d, 160)).unwrap_or_else(|| "Hermes needs approval".to_string());
    match command {
        Some(c) => format!("{} \u{b7} Command: {}", title, c),
        None => title,
    }
}

// ── summaries ──────────────────────────────────────────────────────────────────────────────────────────────────────────

/// Open Island's `implicitSummary`.
fn implicit_summary(event: Event, data: &Value) -> String {
    let ws = workspace(data);
    match event {
        Event::OnSessionStart => format!("Started Hermes session in {}.", ws),
        Event::OnSessionEnd => format!("Hermes session ended in {}.", ws),
        Event::PostLlmCall => assistant_response(data).and_then(|r| cc::clipped(r, PREVIEW)).unwrap_or_else(|| format!("Hermes completed a turn in {}.", ws)),
        Event::SubagentStop => match extra_value(data, "child_role") {
            Some(role) => format!("Hermes subagent ({}) finished in {}.", role, ws),
            None => format!("Hermes subagent finished in {}.", ws),
        },
        Event::PreToolCall => {
            if question_prompt(data).is_some() {
                format!("Hermes has a question for you in {}.", ws)
            } else {
                format!("Hermes is running {} in {}.", tool_name(data).unwrap_or("a tool"), ws)
            }
        }
        Event::PreApprovalRequest => format!("Hermes is waiting for approval in {}.", ws),
        Event::PreApiRequest => match user_message(data).and_then(|m| cc::clipped(m, PREVIEW)) {
            Some(preview) => format!("Hermes is working on: {}", preview),
            None => format!("Hermes started a turn in {}.", ws),
        },
    }
}

// ── what the bridge is told ─────────────────────────────────────────────────────────────────────────────────────────────

/// `Some` for every Hermes event (an event of a hook a user wrote into the same config, or a newer Hermes one, is ignored).
pub fn classify(data: &Value) -> Option<Plan> {
    let Some(event) = Event::of(data) else { return Some(Plan::Ignore) };
    Some(match event {
        // Hermes fires on_session_start when a session is created, i.e. at the first message: the first turn is starting
        Event::OnSessionStart | Event::PreApiRequest => Plan::Working { tool: None, opens_turn: true },
        Event::PreToolCall if tool_name(data) == Some("clarify") => Plan::Waiting { prompt: clarify_prompt(data) },
        Event::PreToolCall => Plan::Working { tool: tool_name(data).map(str::to_string), opens_turn: true },
        Event::PreApprovalRequest => Plan::Waiting { prompt: approval_prompt(data) },
        Event::PostLlmCall | Event::SubagentStop => Plan::Stop,
        // on_session_end fires at the end of EVERY run_conversation, not only when the session really exits: ending the session
        // here would evict the row and its completion card as soon as they appear. Process monitoring owns the session's life.
        // post_llm_call already completed the turn with the assistant's reply as its summary, and completing it again would replace
        // that reply with a generic line (and pop a second card): only a turn that is still open (interrupted, errored) completes.
        Event::OnSessionEnd => Plan::Cancel,
    })
}

/// The keys the session record learns from the payload (see `agents::meta_for`): Open Island's `defaultHermesMetadata` (prompt, reply,
/// platform) plus the event's summary.
pub fn meta(data: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    let Some(event) = Event::of(data) else { return m };
    m.insert("claudeHook".into(), json!(event.claude_hook()));
    m.insert("summary".into(), json!(implicit_summary(event, data)));
    if let Some(prompt) = user_message(data) {
        m.insert("prompt".into(), json!(prompt.chars().take(PROMPT_LIMIT).collect::<String>()));
    }
    if let Some(reply) = assistant_response(data) {
        m.insert("lastMessage".into(), json!(from_start(reply, REPLY_LIMIT)));
    }
    if let Some(platform) = extra_value(data, "platform").filter(|p| !p.is_empty()) {
        m.insert("source".into(), json!(platform));
    }
    match event {
        Event::PreToolCall if tool_name(data) != Some("clarify") => {
            if let Some(preview) = cc::tool_input_preview(data.get("tool_input")) {
                m.insert("toolPreview".into(), json!(preview));
            }
        }
        Event::PreApprovalRequest => {
            if let Some(command) = extra_value(data, "command").or_else(|| tool_name(data)).and_then(|c| cc::clipped(c, PREVIEW)) {
                m.insert("toolPreview".into(), json!(command));
            }
            if let Some(id) = extra_value(data, "tool_call_id").filter(|i| !i.is_empty()) {
                m.insert("toolUseId".into(), json!(id));
            }
        }
        _ => {}
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(v: Value) -> (Option<Plan>, Map<String, Value>) {
        (classify(&v), meta(&v))
    }

    // Port of HermesHooksTests: payload decoding

    #[test]
    fn decodes_the_canonical_payload() {
        let v = json!({
            "hook_event_name": "post_llm_call", "session_id": "sess-123", "cwd": "/Users/dev/project", "tool_name": null, "tool_input": null,
            "extra": {"user_message": "fix the bug", "assistant_response": "done", "model": "gpt-5", "platform": "tui"}
        });
        assert_eq!(Event::of(&v), Some(Event::PostLlmCall));
        assert_eq!(tool_name(&v), None);
        assert_eq!(user_message(&v), Some("fix the bug"));
        assert_eq!(assistant_response(&v), Some("done"));
        assert_eq!(extra_value(&v, "model"), Some("gpt-5"));
        assert_eq!(extra_value(&v, "platform"), Some("tui"));
        assert_eq!(classify(&v), Some(Plan::Stop));
    }

    #[test]
    fn session_lifecycle_payloads_need_no_extra() {
        let v = json!({"hook_event_name": "on_session_start", "session_id": "s1", "cwd": "/tmp"});
        assert_eq!(Event::of(&v), Some(Event::OnSessionStart));
        assert_eq!(implicit_summary(Event::OnSessionStart, &v), "Started Hermes session in tmp.");
        assert_eq!(classify(&v), Some(Plan::Working { tool: None, opens_turn: true }));
    }

    #[test]
    fn a_missing_session_id_still_gets_one_session_per_agent() {
        // Open Island falls back to "unknown"; the hook runner's `session_for` gives every id-less Hermes payload "hermes-session"
        let v = json!({"hook_event_name": "subagent_stop", "cwd": "/tmp"});
        let profile = crate::agents::profile("hermes").unwrap();
        assert_eq!(crate::agents::session_for(profile, &v), "hermes-session");
        assert_eq!(Event::of(&v), Some(Event::SubagentStop));
    }

    #[test]
    fn events_hermes_adds_later_or_users_hook_are_ignored() {
        assert_eq!(classify(&json!({"hook_event_name": "post_tool_call", "tool_name": "terminal"})), Some(Plan::Ignore));
        assert_eq!(classify(&json!({})), Some(Plan::Ignore));
        assert!(meta(&json!({"hook_event_name": "post_tool_call"})).is_empty());
    }

    // summaries and metadata

    #[test]
    fn post_llm_call_summary_prefers_the_assistant_response() {
        let v = json!({"hook_event_name": "post_llm_call", "session_id": "s1", "cwd": "/work", "extra": {"assistant_response": "Build passed."}});
        assert_eq!(implicit_summary(Event::PostLlmCall, &v), "Build passed.");
        let none = json!({"hook_event_name": "post_llm_call", "cwd": "/work"});
        assert_eq!(implicit_summary(Event::PostLlmCall, &none), "Hermes completed a turn in work.");
        let long = json!({"hook_event_name": "post_llm_call", "cwd": "/work", "extra": {"assistant_response": format!("line one\n{}", "x".repeat(300))}});
        let s = implicit_summary(Event::PostLlmCall, &long);
        assert_eq!(s.chars().count(), PREVIEW);
        assert!(s.starts_with("line one xxx") && s.ends_with('\u{2026}'), "one clipped line");
    }

    #[test]
    fn subagent_stop_summary_includes_the_role() {
        let v = json!({"hook_event_name": "subagent_stop", "session_id": "s1", "cwd": "/work", "extra": {"child_role": "leaf"}});
        assert_eq!(implicit_summary(Event::SubagentStop, &v), "Hermes subagent (leaf) finished in work.");
        assert_eq!(implicit_summary(Event::SubagentStop, &json!({"cwd": "/work"})), "Hermes subagent finished in work.");
        assert_eq!(classify(&v), Some(Plan::Stop));
    }

    #[test]
    fn the_other_summaries() {
        let at = |e| implicit_summary(e, &json!({"cwd": "/work"}));
        assert_eq!(at(Event::OnSessionEnd), "Hermes session ended in work.");
        assert_eq!(at(Event::PreApprovalRequest), "Hermes is waiting for approval in work.");
        assert_eq!(at(Event::PreApiRequest), "Hermes started a turn in work.");
        assert_eq!(at(Event::PreToolCall), "Hermes is running a tool in work.");
        assert_eq!(implicit_summary(Event::PreApiRequest, &json!({"cwd": "/work", "extra": {"user_message": "fix\nthe  bug"}})), "Hermes is working on: fix the bug");
    }

    #[test]
    fn default_metadata_carries_prompts_platform_and_the_reply() {
        let v = json!({"hook_event_name": "post_llm_call", "session_id": "s1", "cwd": "/work", "extra": {"user_message": "hello", "assistant_response": "hi there", "model": "gpt-5", "platform": "tui"}});
        let m = meta(&v);
        assert_eq!(m["prompt"], "hello");
        assert_eq!(m["lastMessage"], "hi there");
        assert_eq!(m["source"], "tui");
        assert_eq!(m["summary"], "hi there");
        assert_eq!(m["claudeHook"], "Stop");
        assert!(!m.is_empty());
    }

    #[test]
    fn a_long_assistant_response_keeps_its_newlines_for_the_completion_card() {
        let long = "PR body line.\n".repeat(1200);
        let m = meta(&json!({"hook_event_name": "post_llm_call", "cwd": "/work", "extra": {"user_message": "ship it", "assistant_response": long}}));
        let body = m["lastMessage"].as_str().unwrap();
        assert!(body.contains("PR body line.") && body.contains('\n'));
        assert!(body.chars().count() > PREVIEW);
    }

    #[test]
    fn an_overlong_response_keeps_its_beginning_not_its_tail() {
        // the completion card shows the start (summary / overview); the cap is 20000 characters
        let prefix = "完成。汇总：这是开头的内容，应该被保留。\n\n";
        let long = format!("{}{}", prefix, "填充内容一行。\n".repeat(3500));
        let m = meta(&json!({"hook_event_name": "post_llm_call", "cwd": "/work", "extra": {"user_message": "ship it", "assistant_response": long}}));
        let body = m["lastMessage"].as_str().unwrap();
        assert!(body.starts_with("完成。汇总") && body.contains("开头的内容"));
        assert!(body.ends_with('\u{2026}'));
        assert_eq!(body.chars().count(), REPLY_LIMIT + 1);
    }

    #[test]
    fn each_event_is_a_claude_hook_the_session_record_understands() {
        let hook = |e: &str| meta(&json!({"hook_event_name": e, "cwd": "/w"}))["claudeHook"].as_str().unwrap().to_string();
        assert_eq!(hook("on_session_start"), "SessionStart");
        assert_eq!(hook("pre_api_request"), "UserPromptSubmit");
        assert_eq!(hook("pre_tool_call"), "PreToolUse");
        assert_eq!(hook("pre_approval_request"), "PermissionRequest");
        assert_eq!(hook("post_llm_call"), "Stop");
        assert_eq!(hook("subagent_stop"), "Stop");
        assert_eq!(hook("on_session_end"), "Stop");
    }

    // handleHermesHook

    #[test]
    fn a_turn_starts_on_session_start_and_on_every_api_request() {
        let (plan, m) = run(json!({"hook_event_name": "pre_api_request", "session_id": "s", "cwd": "/w", "extra": {"user_message": "do it", "model": "glm-5.3", "platform": "tui"}}));
        assert_eq!(plan, Some(Plan::Working { tool: None, opens_turn: true }));
        assert_eq!(m["prompt"], "do it");
        assert_eq!(m["summary"], "Hermes is working on: do it");
        assert!(!m.contains_key("lastMessage"));
    }

    #[test]
    fn on_session_end_only_completes_a_turn_that_is_still_open() {
        // `Plan::Cancel` is "the turn is over, but only worth reporting when one was open": post_llm_call already closed it
        let (plan, m) = run(json!({"hook_event_name": "on_session_end", "session_id": "s", "cwd": "/tmp/e2e", "extra": {"completed": true}}));
        assert_eq!(plan, Some(Plan::Cancel));
        assert_eq!(m["summary"], "Hermes session ended in e2e.");
        assert_ne!(plan, Some(Plan::End), "never a real end: process monitoring owns the session's life");
    }

    #[test]
    fn a_tool_call_names_the_tool_and_what_it_is_about() {
        let (plan, m) = run(json!({"hook_event_name": "pre_tool_call", "session_id": "s", "cwd": "/work", "tool_name": "terminal", "tool_input": {"command": "ls"}}));
        assert_eq!(plan, Some(Plan::Working { tool: Some("terminal".into()), opens_turn: true }));
        assert_eq!(m["summary"], "Hermes is running terminal in work.");
        assert_eq!(m["toolPreview"], "ls");
    }

    // HITL

    #[test]
    fn clarify_becomes_a_question_prompt() {
        let v = json!({
            "hook_event_name": "pre_tool_call", "session_id": "s-hitl", "cwd": "/work", "tool_name": "clarify",
            "tool_input": {"questions": [{"question": "Which deployment target?", "header": "deploy", "options": [
                {"label": "staging", "description": "QA cluster"}, {"label": "prod", "description": "production"}]}]}
        });
        let prompt = question_prompt(&v).unwrap();
        assert_eq!(prompt.title, "Which deployment target?");
        assert_eq!(prompt.questions.len(), 1);
        let options = &prompt.questions[0].options;
        assert_eq!(options.len(), 3, "2 + the synthesized Other");
        assert_eq!(options[2], QuestionOption { label: "Other".into(), description: String::new(), allows_freeform: true });
        assert_eq!(options[0], QuestionOption { label: "staging".into(), description: "QA cluster".into(), allows_freeform: false });
        assert_eq!(prompt.questions[0].header, "deploy");
        assert!(!prompt.questions[0].multi_select);
        let (plan, m) = run(v);
        assert_eq!(plan, Some(Plan::Waiting { prompt: "Which deployment target?".into() }));
        assert_eq!(m["summary"], "Hermes has a question for you in work.");
        assert!(!m.contains_key("toolPreview"));
    }

    #[test]
    fn several_questions_are_counted_and_multi_select_is_read_in_both_spellings() {
        let v = json!({"hook_event_name": "pre_tool_call", "tool_name": "clarify", "tool_input": {"questions": [
            {"question": "A?", "options": [{"label": "a"}], "multi_select": true},
            {"question": "B?", "options": [{"label": "b"}], "multiSelect": true},
            {"question": "C?", "options": []},
            {"question": "D?"},
            {"options": [{"label": "x"}]}
        ]}});
        let prompt = question_prompt(&v).unwrap();
        assert_eq!(prompt.title, "Hermes has 2 questions for you.");
        assert!(prompt.questions.iter().all(|q| q.multi_select));
        assert_eq!(classify(&v), Some(Plan::Waiting { prompt: "Hermes has 2 questions for you.".into() }));
    }

    #[test]
    fn a_clarify_call_in_the_tools_own_shape_or_without_input_still_waits() {
        let plain = json!({"hook_event_name": "pre_tool_call", "tool_name": "clarify", "tool_input": {"question": "Which\ndatabase?", "choices": ["pg", "sqlite"]}});
        assert!(question_prompt(&plain).is_none());
        assert_eq!(classify(&plain), Some(Plan::Waiting { prompt: "Which database?".into() }));
        let bare = json!({"hook_event_name": "pre_tool_call", "tool_name": "clarify", "tool_input": null});
        assert_eq!(classify(&bare), Some(Plan::Waiting { prompt: "Hermes has a question for you".into() }));
        assert_eq!(meta(&bare)["summary"], "Hermes is running clarify in Workspace.");
    }

    #[test]
    fn a_non_clarify_pre_tool_call_is_not_a_question() {
        let v = json!({"hook_event_name": "pre_tool_call", "session_id": "s1", "cwd": "/work", "tool_name": "terminal", "tool_input": {"command": "ls"}});
        assert!(question_prompt(&v).is_none());
        assert_eq!(implicit_summary(Event::PreToolCall, &v), "Hermes is running terminal in work.");
        // the questions of another event are not a clarify call either
        let other = json!({"hook_event_name": "post_llm_call", "tool_name": "clarify", "tool_input": {"questions": [{"question": "q", "options": [{"label": "a"}]}]}});
        assert!(question_prompt(&other).is_none());
    }

    #[test]
    fn pre_approval_request_becomes_an_approval_card() {
        let v = json!({
            "hook_event_name": "pre_approval_request", "session_id": "s-approval", "cwd": "/work", "tool_name": "terminal",
            "extra": {"command": "rm -rf build", "description": "Delete build directory", "tool_call_id": "call-42"}
        });
        assert_eq!(approval_prompt(&v), "Delete build directory \u{b7} Command: rm -rf build");
        let (plan, m) = run(v);
        assert_eq!(plan, Some(Plan::Waiting { prompt: "Delete build directory \u{b7} Command: rm -rf build".into() }));
        assert_eq!(m["summary"], "Hermes is waiting for approval in work.");
        assert_eq!(m["toolPreview"], "rm -rf build");
        assert_eq!(m["toolUseId"], "call-42");
    }

    #[test]
    fn an_approval_without_a_command_falls_back_to_the_tool_then_to_a_generic_line() {
        let tool_only = json!({"hook_event_name": "pre_approval_request", "tool_name": "terminal"});
        assert_eq!(approval_prompt(&tool_only), "Hermes needs approval \u{b7} Command: terminal");
        assert_eq!(approval_prompt(&json!({"hook_event_name": "pre_approval_request"})), "Hermes needs approval");
        let described = json!({"hook_event_name": "pre_approval_request", "extra": {"description": "Run a script"}});
        assert_eq!(approval_prompt(&described), "Run a script");
        let (_, m) = run(json!({"hook_event_name": "pre_approval_request"}));
        assert!(!m.contains_key("toolPreview") && !m.contains_key("toolUseId"));
    }
}
