// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Codex rollout files: `~/.codex/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl` (the folder is `$CODEX_HOME/sessions`).
//!
//! Codex appends one JSON object per line to its rollout while it works. Port of Open Island's `CodexSessionTracking`:
//! * [`apply_line`] is the reducer (`CodexRolloutReducer`): folds the lines into a [`Snapshot`] (the turn's phase, what it is doing,
//!   the prompts and the last assistant message). Everything Codex writes that Open Island understands is understood here too,
//!   including the rate-limit / quota stops, interrupted turns, approval and question requests, and the injected context blocks of
//!   the desktop app that must never be shown as a prompt.
//! * [`changes`] says what an update means (`CodexRolloutReducer.events`).
//! * [`Discovery`] finds the recent rollouts and folds them incrementally (`CodexRolloutDiscovery`): only the bytes appended since
//!   the last look are parsed, a partial last line is never folded twice, a truncated or rewritten file is parsed again.
//! * [`is_internal_review`] hides Codex's own guardian-review rollouts (`CodexInternalSessionFilter`).
//! * [`archived_session_ids`] / [`reconcile`] end Codex.app threads that were archived or whose transcript is gone
//!   (`CodexArchivedSessionIndex`, `CodexAppSessionReconciler`).
//!
//! Beyond Open Island: the model of the turn comes from the `turn_context` records.

use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use waitplay_core::rfc3339;

/// How long a preview of a command, a prompt or a message is.
pub const PREVIEW_LIMIT: usize = 110;
const STREAM_CHUNK: usize = 64 * 1024;
/// Rollouts of the desktop app grow to tens of megabytes; past this the head is not folded and only the end is (the session's
/// identity comes from the first line).
const FULL_FOLD_LIMIT: u64 = 16 * 1024 * 1024;
const TAIL_FOLD_WINDOW: u64 = 2 * 1024 * 1024;
/// The `session_meta` record is the first line; read at most this much of it.
const META_HEAD_LIMIT: usize = 1024 * 1024;
/// A single record longer than this is skipped (inline images).
const MAX_LINE: usize = 16 * 1024 * 1024;

// ── the reducer ───────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Running,
    WaitingForApproval,
    WaitingForAnswer,
    Completed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub summary: Option<String>,
    pub phase: Phase,
    /// Milliseconds since the epoch of the newest record that carried a time.
    pub updated_at: Option<i64>,
    pub initial_user_prompt: Option<String>,
    pub last_user_prompt: Option<String>,
    pub last_assistant_message: Option<String>,
    pub current_tool: Option<String>,
    pub current_command_preview: Option<String>,
    pub is_completed: bool,
    pub is_interrupted: bool,
    /// The model of the latest turn (`turn_context`).
    pub model: Option<String>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Snapshot {
            summary: None,
            phase: Phase::Running,
            updated_at: None,
            initial_user_prompt: None,
            last_user_prompt: None,
            last_assistant_message: None,
            current_tool: None,
            current_command_preview: None,
            is_completed: false,
            is_interrupted: false,
            model: None,
        }
    }
}

/// Collapses whitespace runs to single spaces and clips to [`PREVIEW_LIMIT`] characters (an ellipsis replaces the last one); `None`
/// for nothing left.
pub fn clipped(value: Option<&str>) -> Option<String> {
    let value = value?;
    let flat = value.replace(['\n', '\t'], " ");
    let collapsed = flat.split(' ').filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() > PREVIEW_LIMIT {
        let head: String = collapsed.chars().take(PREVIEW_LIMIT - 1).collect();
        return Some(format!("{}…", head));
    }
    Some(collapsed)
}

fn json_object(line: &str) -> Option<Map<String, Value>> {
    if line.len() > MAX_LINE {
        return None;
    }
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    }
}

fn text<'a>(o: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    o.get(key).and_then(Value::as_str)
}

fn object<'a>(o: &'a Map<String, Value>, key: &str) -> Option<&'a Map<String, Value>> {
    o.get(key).and_then(Value::as_object)
}

/// Folds one rollout line into the snapshot. Lines that are not JSON objects, and records of types nobody cares about, change nothing.
pub fn apply_line(line: &str, snapshot: &mut Snapshot) {
    let Some(obj) = json_object(line) else { return };
    let timestamp = text(&obj, "timestamp").and_then(rfc3339::parse_ms);
    let empty = Map::new();
    let payload = object(&obj, "payload").unwrap_or(&empty);
    match text(&obj, "type") {
        Some("event_msg") => apply_event_message(payload, timestamp, snapshot),
        Some("response_item") => apply_response_item(payload, timestamp, snapshot),
        Some("turn_context") => {
            if let Some(model) = text(payload, "model").filter(|m| !m.is_empty()) {
                snapshot.model = Some(model.chars().take(80).collect());
            }
        }
        _ => {}
    }
}

/// The snapshot of a whole list of lines.
pub fn snapshot_of<S: AsRef<str>>(lines: &[S]) -> Snapshot {
    let mut s = Snapshot::default();
    for l in lines {
        apply_line(l.as_ref(), &mut s);
    }
    s
}

/// What a step from `old` to `new` means for whoever follows the session.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// The prompts, the last message, the tool or its preview changed.
    Metadata,
    Completed { summary: String, interrupted: bool },
    Activity { summary: String, phase: Phase },
}

fn metadata_of(s: &Snapshot) -> (&Option<String>, &Option<String>, &Option<String>, &Option<String>, &Option<String>) {
    (&s.initial_user_prompt, &s.last_user_prompt, &s.last_assistant_message, &s.current_tool, &s.current_command_preview)
}

pub fn changes(old: Option<&Snapshot>, new: &Snapshot) -> Vec<Change> {
    let mut out = Vec::new();
    if old.map_or(true, |o| metadata_of(o) != metadata_of(new)) {
        out.push(Change::Metadata);
    }
    let old_summary = old.and_then(|o| o.summary.clone());
    let old_phase = old.map(|o| o.phase);
    let old_completed = old.map_or(false, |o| o.is_completed);
    let old_interrupted = old.map_or(false, |o| o.is_interrupted);
    let new_summary = new.summary.clone().or_else(|| old_summary.clone()).unwrap_or_else(|| "Codex updated the current turn.".to_string());
    if new.is_completed {
        if !old_completed || old_summary.as_deref() != Some(new_summary.as_str()) || old_interrupted != new.is_interrupted {
            out.push(Change::Completed { summary: new_summary, interrupted: new.is_interrupted });
        }
    } else if old_summary.as_deref() != Some(new_summary.as_str()) || old_phase != Some(new.phase) {
        out.push(Change::Activity { summary: new_summary, phase: new.phase });
    }
    out
}

fn apply_event_message(payload: &Map<String, Value>, timestamp: Option<i64>, snapshot: &mut Snapshot) {
    match text(payload, "type") {
        Some("task_started") | Some("turn_started") => {
            snapshot.phase = Phase::Running;
            snapshot.is_completed = false;
            snapshot.is_interrupted = false;
            if snapshot.summary.is_none() {
                snapshot.summary = Some("Codex started a new turn.".into());
            }
        }
        Some("user_message") => {
            if let Some(message) = user_prompt_text(text(payload, "message")).filter(|m| !m.is_empty()) {
                apply_user_message(message, timestamp, snapshot);
                return;
            }
        }
        Some("agent_message") => {
            if let Some(message) = clipped(text(payload, "message")).filter(|m| !m.is_empty()) {
                apply_assistant_message(message, timestamp, snapshot);
                return;
            }
        }
        Some("task_complete") | Some("turn_complete") => {
            snapshot.current_tool = None;
            snapshot.current_command_preview = None;
            snapshot.phase = Phase::Completed;
            snapshot.is_completed = true;
            snapshot.is_interrupted = false;
            match text(payload, "last_agent_message").filter(|m| !m.is_empty()) {
                Some(message) => {
                    snapshot.last_assistant_message = Some(message.to_string());
                    snapshot.summary = Some(message.to_string());
                }
                None => {
                    if snapshot.summary.is_none() {
                        snapshot.summary = Some("Codex completed the turn.".into());
                    }
                }
            }
        }
        Some("turn_aborted") => {
            snapshot.current_tool = None;
            snapshot.current_command_preview = None;
            snapshot.phase = Phase::Completed;
            snapshot.is_completed = true;
            snapshot.is_interrupted = true;
            snapshot.summary = Some("Codex turn was interrupted.".into());
        }
        Some("agent_reasoning") | Some("agent_reasoning_raw_content") | Some("agent_reasoning_section_break") => apply_thinking(snapshot),
        Some("exec_command_begin") => apply_tool_activity("exec_command", command_preview_from_value(payload.get("command")), snapshot),
        Some("terminal_interaction") => apply_tool_activity("write_stdin", clipped(text(payload, "stdin")), snapshot),
        Some("exec_command_end") => apply_thinking(snapshot),
        Some("patch_apply_begin") | Some("patch_apply_updated") => apply_tool_activity("apply_patch", changes_preview(payload), snapshot),
        Some("patch_apply_end") => apply_thinking(snapshot),
        Some("mcp_tool_call_begin") => {
            if let Some(tool) = mcp_tool_name(payload) {
                apply_tool_activity(&tool, mcp_tool_preview(payload), snapshot);
            }
        }
        Some("mcp_tool_call_end") | Some("dynamic_tool_call_response") => apply_thinking(snapshot),
        Some("dynamic_tool_call_request") => {
            if let Some(tool) = clipped(text(payload, "tool")) {
                apply_tool_activity(&tool, json_preview(payload.get("arguments")), snapshot);
            }
        }
        Some("web_search_begin") => apply_tool_activity("web_search", None, snapshot),
        Some("web_search_end") => apply_tool_activity("web_search", web_search_preview(payload), snapshot),
        Some("image_generation_begin") => apply_tool_activity("image_generation", None, snapshot),
        Some("image_generation_end") => apply_tool_activity("image_generation", clipped(text(payload, "revised_prompt")), snapshot),
        Some("view_image_tool_call") => apply_tool_activity("view_image", clipped(text(payload, "path")), snapshot),
        Some("plan_update") => apply_tool_activity("update_plan", None, snapshot),
        Some("request_user_input") | Some("elicitation_request") => {
            apply_question_request(clipped(text(payload, "prompt")).or_else(|| clipped(text(payload, "message"))), snapshot)
        }
        Some("exec_approval_request") | Some("apply_patch_approval_request") | Some("request_permissions") => {
            apply_approval_request(clipped(text(payload, "reason")).or_else(|| clipped(text(payload, "message"))), snapshot)
        }
        Some("context_compacted") => apply_thinking(snapshot),
        Some("token_count") => apply_rate_limit_signal(payload, snapshot),
        _ => {}
    }
    if let Some(t) = timestamp {
        snapshot.updated_at = Some(t);
    }
}

fn apply_rate_limit_signal(payload: &Map<String, Value>, snapshot: &mut Snapshot) {
    if snapshot.is_completed {
        return;
    }
    let limits = object(payload, "info").and_then(|i| object(i, "rate_limits")).or_else(|| object(payload, "rate_limits"));
    let Some(limits) = limits else { return };
    if text(limits, "rate_limit_reached_type").is_some_and(|t| !t.is_empty()) {
        mark_rate_limit_reached(snapshot);
        return;
    }
    let Some(primary) = object(limits, "primary") else { return };
    let Some(used) = primary.get("used_percent").and_then(Value::as_f64) else { return };
    if used >= 100.0 && turn_awaiting_agent_response(snapshot) {
        mark_rate_limit_reached(snapshot);
    }
}

fn turn_awaiting_agent_response(snapshot: &Snapshot) -> bool {
    let Some(summary) = snapshot.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) else { return true };
    summary.starts_with("Prompt:") || summary == "Thinking." || summary == "Codex started a new turn."
}

fn mark_rate_limit_reached(snapshot: &mut Snapshot) {
    snapshot.current_tool = None;
    snapshot.current_command_preview = None;
    snapshot.phase = Phase::Completed;
    snapshot.is_completed = true;
    snapshot.is_interrupted = false;
    snapshot.summary = Some("Rate limit reached.".into());
}

fn apply_response_item(payload: &Map<String, Value>, timestamp: Option<i64>, snapshot: &mut Snapshot) {
    match text(payload, "type") {
        Some("message") => {
            let Some(role) = text(payload, "role") else { return };
            match role {
                "user" => {
                    let Some(message) = response_message_text(payload, "input_text", true) else { return };
                    apply_user_message(message, timestamp, snapshot);
                }
                "assistant" => {
                    let Some(message) = response_message_text(payload, "output_text", false) else { return };
                    apply_assistant_message(message, timestamp, snapshot);
                }
                _ => {}
            }
            return;
        }
        Some("reasoning") => apply_thinking(snapshot),
        Some("function_call") | Some("custom_tool_call") => {
            let Some(name) = text(payload, "name").filter(|n| !n.is_empty()) else { return };
            apply_tool_activity(name, command_preview(name, payload), snapshot);
        }
        Some("local_shell_call") => apply_tool_activity("exec_command", local_shell_command_preview(payload), snapshot),
        Some("tool_search_call") => apply_tool_activity("tool_search", tool_search_preview(payload), snapshot),
        Some("web_search_call") => apply_tool_activity("web_search", web_search_preview(payload), snapshot),
        Some("image_generation_call") => apply_tool_activity("image_generation", clipped(text(payload, "revised_prompt")), snapshot),
        Some("compaction") | Some("compaction_summary") | Some("context_compaction") => apply_tool_activity("context_compaction", None, snapshot),
        Some("function_call_output") | Some("custom_tool_call_output") | Some("tool_search_output") => apply_thinking(snapshot),
        _ => return,
    }
    if let Some(t) = timestamp {
        snapshot.updated_at = Some(t);
    }
}

fn apply_tool_activity(tool: &str, preview: Option<String>, snapshot: &mut Snapshot) {
    // After task_complete, trailing tool records can still be flushed into the file. They may refresh the time, but must not reopen
    // the completed turn or replace the final assistant summary.
    if snapshot.is_completed {
        return;
    }
    snapshot.current_tool = Some(tool.to_string());
    snapshot.current_command_preview = preview;
    snapshot.phase = Phase::Running;
    snapshot.is_completed = false;
    snapshot.is_interrupted = false;
    snapshot.summary = Some(format!("Running {}.", display_name(tool)));
}

fn apply_thinking(snapshot: &mut Snapshot) {
    if snapshot.is_completed {
        return;
    }
    snapshot.current_tool = None;
    snapshot.current_command_preview = None;
    snapshot.phase = Phase::Running;
    snapshot.is_completed = false;
    snapshot.is_interrupted = false;
    snapshot.summary = Some("Thinking.".into());
}

fn apply_approval_request(summary: Option<String>, snapshot: &mut Snapshot) {
    if snapshot.is_completed {
        return;
    }
    snapshot.current_tool = None;
    snapshot.current_command_preview = None;
    snapshot.phase = Phase::WaitingForApproval;
    snapshot.is_completed = false;
    snapshot.is_interrupted = false;
    snapshot.summary = Some(summary.unwrap_or_else(|| "Approval needed.".into()));
}

fn apply_question_request(summary: Option<String>, snapshot: &mut Snapshot) {
    if snapshot.is_completed {
        return;
    }
    snapshot.current_tool = None;
    snapshot.current_command_preview = None;
    snapshot.phase = Phase::WaitingForAnswer;
    snapshot.is_completed = false;
    snapshot.is_interrupted = false;
    snapshot.summary = Some(summary.unwrap_or_else(|| "Answer needed.".into()));
}

fn apply_user_message(message: String, timestamp: Option<i64>, snapshot: &mut Snapshot) {
    if snapshot.initial_user_prompt.is_none() {
        snapshot.initial_user_prompt = Some(message.clone());
    }
    snapshot.last_user_prompt = Some(message.clone());
    snapshot.current_tool = None;
    snapshot.current_command_preview = None;
    snapshot.phase = Phase::Running;
    snapshot.is_completed = false;
    snapshot.is_interrupted = false;
    snapshot.summary = Some(format!("Prompt: {}", message));
    if let Some(t) = timestamp {
        snapshot.updated_at = Some(t);
    }
}

fn apply_assistant_message(message: String, timestamp: Option<i64>, snapshot: &mut Snapshot) {
    snapshot.last_assistant_message = Some(message.clone());
    let failure = is_terminal_failure_message(&message);
    snapshot.summary = Some(message);
    if !snapshot.is_completed && failure {
        snapshot.current_tool = None;
        snapshot.current_command_preview = None;
        snapshot.phase = Phase::Completed;
        snapshot.is_completed = true;
        snapshot.is_interrupted = false;
    } else if !snapshot.is_completed {
        // After task_complete the file may still hold trailing response items (the final assistant message). They update the content
        // but must NOT reset the completion: only a new user prompt starts a fresh turn.
        snapshot.current_tool = None;
        snapshot.current_command_preview = None;
        snapshot.phase = Phase::Running;
        snapshot.is_interrupted = false;
    }
    if let Some(t) = timestamp {
        snapshot.updated_at = Some(t);
    }
}

/// Assistant messages that end the turn without a closing `turn_complete`, such as Codex's quota-limit errors.
pub fn is_terminal_failure_message(message: &str) -> bool {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("你已达到使用上限") || trimmed.contains("使用上限") {
        return true;
    }
    let lower = trimmed.to_lowercase();
    ["usage limit", "rate limit", "quota exceeded", "you've reached your", "you have reached your"].iter().any(|p| lower.contains(p))
}

/// The phrase after "Running" for a tool: `exec_command` is "command", `apply_patch` "patch", ...
pub fn display_name(tool: &str) -> String {
    match tool {
        "exec_command" => "command".into(),
        "apply_patch" => "patch".into(),
        "write_stdin" => "input".into(),
        "web_search" => "web search".into(),
        "tool_search" => "tool search".into(),
        "image_generation" => "image generation".into(),
        "context_compaction" => "context compaction".into(),
        "view_image" => "image".into(),
        "update_plan" => "plan".into(),
        "request_user_input" => "question".into(),
        other => readable_tool_name(other),
    }
}

fn readable_tool_name(tool: &str) -> String {
    let trimmed = tool.trim();
    let readable = trimmed.trim_start_matches('_').replace('_', " ");
    if readable.is_empty() {
        tool.to_string()
    } else {
        readable
    }
}

/// How the tool is named on the island: `display_name` with a capital.
pub fn tool_label(tool: &str) -> String {
    let name = display_name(tool);
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => name,
    }
}

fn decoded_arguments(payload: &Map<String, Value>) -> Option<Map<String, Value>> {
    match payload.get("arguments")? {
        Value::Object(o) => Some(o.clone()),
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Object(o)) => Some(o),
            _ => None,
        },
        _ => None,
    }
}

fn command_preview(tool: &str, payload: &Map<String, Value>) -> Option<String> {
    let args = decoded_arguments(payload)?;
    match tool {
        "exec_command" => clipped(text(&args, "cmd")),
        "write_stdin" => clipped(text(&args, "chars")),
        "view_image" => clipped(text(&args, "path")),
        // the shell tools of other Codex versions carry the command itself
        "shell" | "shell_command" | "container.exec" => command_preview_from_value(args.get("command")),
        _ => None,
    }
}

fn local_shell_command_preview(payload: &Map<String, Value>) -> Option<String> {
    match object(payload, "action") {
        Some(action) => command_preview_from_value(action.get("command")),
        None => command_preview_from_value(payload.get("command")),
    }
}

fn command_preview_from_value(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) => clipped(Some(s)),
        Value::Array(items) => {
            let pieces: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            if pieces.is_empty() {
                return None;
            }
            if pieces.len() >= 3 && pieces[1] == "-lc" {
                return clipped(Some(pieces[2]));
            }
            clipped(Some(&pieces.join(" ")))
        }
        _ => None,
    }
}

fn tool_search_preview(payload: &Map<String, Value>) -> Option<String> {
    clipped(text(payload, "execution")).or_else(|| json_preview(payload.get("arguments")))
}

fn mcp_tool_name(payload: &Map<String, Value>) -> Option<String> {
    clipped(text(object(payload, "invocation")?, "tool"))
}

fn mcp_tool_preview(payload: &Map<String, Value>) -> Option<String> {
    json_preview(object(payload, "invocation")?.get("arguments"))
}

fn web_search_preview(payload: &Map<String, Value>) -> Option<String> {
    if let Some(detail) = object(payload, "action").and_then(web_search_action_detail) {
        return Some(detail);
    }
    clipped(text(payload, "query"))
}

fn web_search_action_detail(action: &Map<String, Value>) -> Option<String> {
    match text(action, "type")? {
        "search" => {
            if let Some(query) = clipped(text(action, "query")) {
                return Some(query);
            }
            let queries = action.get("queries")?.as_array()?;
            let first = clipped(queries.first()?.as_str())?;
            Some(if queries.len() > 1 { format!("{} ...", first) } else { first })
        }
        "open_page" | "openPage" => clipped(text(action, "url")),
        "find_in_page" | "findInPage" => {
            let pattern = clipped(text(action, "pattern"));
            let url = clipped(text(action, "url"));
            match (pattern, url) {
                (Some(p), Some(u)) => Some(format!("'{}' in {}", p, u)),
                (Some(p), None) => Some(p),
                (None, Some(u)) => Some(u),
                (None, None) => None,
            }
        }
        _ => None,
    }
}

fn last_path_component(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let last = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    if last.is_empty() {
        path.to_string()
    } else {
        last.to_string()
    }
}

fn changes_preview(payload: &Map<String, Value>) -> Option<String> {
    let changes = object(payload, "changes").filter(|c| !c.is_empty())?;
    let mut keys: Vec<&String> = changes.keys().collect();
    keys.sort();
    let visible: Vec<String> = keys.iter().take(3).map(|p| last_path_component(p)).collect();
    let suffix = if changes.len() > visible.len() { " ..." } else { "" };
    clipped(Some(&format!("{}{}", visible.join(", "), suffix)))
}

fn json_preview(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) => clipped(Some(s)),
        Value::Number(n) => clipped(Some(&n.to_string())),
        Value::Bool(b) => clipped(Some(&b.to_string())),
        Value::Null => None,
        v => clipped(Some(&v.to_string())),
    }
}

fn response_message_text(payload: &Map<String, Value>, text_type: &str, skips_injected_blocks: bool) -> Option<String> {
    let content = payload.get("content")?.as_array()?;
    let segments: Vec<String> = content
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|item| {
            if text(item, "type") != Some(text_type) {
                return None;
            }
            let t = text(item, "text")?;
            if skips_injected_blocks {
                user_visible_prompt_segment(t)
            } else {
                Some(t.trim().to_string())
            }
        })
        .collect();
    if segments.is_empty() {
        return None;
    }
    clipped(Some(&segments.join(" ")))
}

fn user_prompt_text(t: Option<&str>) -> Option<String> {
    clipped(Some(&user_visible_prompt_segment(t?)?))
}

/// What the user actually typed in a user message: Codex (and especially the desktop app) wraps prompts in context blocks, attachment
/// lists and plugin lists that are not the prompt.
pub fn user_visible_prompt_segment(t: &str) -> Option<String> {
    let trimmed = t.trim();
    if trimmed.is_empty() {
        return None;
    }
    // the request after the last marker
    let marker = ["## My request for Codex:", "## My request:"].iter().filter_map(|m| trimmed.rfind(m).map(|i| (i, m.len()))).max_by_key(|(i, _)| *i);
    if let Some((i, len)) = marker {
        let request = trimmed[i + len..].trim();
        return if request.is_empty() { None } else { Some(request.to_string()) };
    }
    // Desktop context messages are transport metadata. If a context block and a real prompt share one text item, keep the prompt after it.
    if trimmed.starts_with("<external_codex_apps_") || trimmed.starts_with("<in-app-browser-context") {
        if let Some(open_end) = trimmed.find('>') {
            let tag = trimmed[1..open_end].split_whitespace().next().unwrap_or("");
            if let Some(end) = trimmed.find(&format!("</{}>", tag)) {
                return user_visible_prompt_segment(&trimmed[end + tag.len() + 3..]);
            }
        }
    }
    let reply_tag = "send_user_message_question_reply";
    if trimmed.starts_with(&format!("<{}>", reply_tag)) {
        if let Some(end) = trimmed.find(&format!("</{}>", reply_tag)) {
            let start = reply_tag.len() + 2;
            if start <= end {
                if let Ok(Value::Array(replies)) = serde_json::from_str::<Value>(&trimmed[start..end]) {
                    let answers: Vec<String> = replies
                        .iter()
                        .filter_map(|r| r.get("answer").and_then(Value::as_str))
                        .map(|a| a.trim().to_string())
                        .filter(|a| !a.is_empty())
                        .collect();
                    return if answers.is_empty() { None } else { Some(answers.join("; ")) };
                }
            }
        }
    }
    if is_injected_prompt_block(trimmed) {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn is_injected_prompt_block(t: &str) -> bool {
    let t = t.trim();
    t.starts_with("<recommended_plugins>")
        || t.starts_with("<external_codex_apps_")
        || t.starts_with("<in-app-browser-context")
        || t.starts_with("<send_user_message_question_reply>")
        || t.starts_with("# AGENTS.md instructions")
        || t.starts_with("# Files mentioned by the user:")
        || t.starts_with("# Chrome tabs:")
        || t.starts_with("## Referenced chats with Codex:")
        || t.starts_with("<image name=")
        || t == "</image>"
        || t.starts_with("<environment_context>")
        || t.starts_with("<permissions instructions>")
        || t.starts_with("<collaboration_mode>")
        || t.starts_with("<skills_instructions>")
}

// ── sessions ──────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// The id Vibe Play gives a Codex thread: the same for the hook, the rollout watcher and the notify hook, which is what lets them
/// describe one session together. Codex thread ids are UUIDs.
pub fn session_id_for(thread_id: &str) -> String {
    let id: String = thread_id.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(100).collect();
    if id.is_empty() {
        "codex-session".to_string()
    } else {
        format!("codex-{}", id)
    }
}

/// The thread id inside a session id made by [`session_id_for`]; `None` for the shared `codex-session` and for ids of other origin.
pub fn thread_id_of(session_id: &str) -> Option<&str> {
    session_id.strip_prefix("codex-").filter(|t| !t.is_empty() && *t != "session")
}

/// The first record of a rollout.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionMeta {
    pub session_id: String,
    pub cwd: String,
    pub timestamp: Option<i64>,
    pub is_internal_review: bool,
    pub originator: Option<String>,
}

impl SessionMeta {
    /// The Codex desktop app's own sessions (the CLI's originators are `codex_cli_rs`, `codex-tui`, ...).
    pub fn is_codex_desktop(&self) -> bool {
        self.originator.as_deref().is_some_and(|o| matches!(o.to_lowercase().as_str(), "codex desktop" | "codex_work_desktop"))
    }

    pub fn workspace_name(&self) -> String {
        let w = last_path_component_of_cwd(&self.cwd);
        if w.is_empty() {
            "Workspace".into()
        } else {
            w
        }
    }

    pub fn title(&self) -> String {
        format!("Codex · {}", self.workspace_name())
    }
}

fn last_path_component_of_cwd(cwd: &str) -> String {
    cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

pub fn parse_session_meta(line: &str) -> Option<SessionMeta> {
    let obj = json_object(line)?;
    if text(&obj, "type") != Some("session_meta") {
        return None;
    }
    let empty = Map::new();
    let payload = object(&obj, "payload").unwrap_or(&empty);
    let session_id = text(payload, "id").filter(|s| !s.is_empty())?;
    let cwd = text(payload, "cwd").filter(|s| !s.is_empty())?;
    Some(SessionMeta {
        session_id: session_id.to_string(),
        cwd: cwd.to_string(),
        timestamp: text(payload, "timestamp").or_else(|| text(&obj, "timestamp")).and_then(rfc3339::parse_ms),
        is_internal_review: is_internal_review_metadata(payload),
        originator: text(payload, "originator").map(str::to_string),
    })
}

/// Guardian review rollouts are internal Codex work, not conversations. Matches explicit metadata rather than the word "compact",
/// which is valid user work.
pub fn is_internal_review_metadata(metadata: &Map<String, Value>) -> bool {
    if text(metadata, "thread_source") == Some("guardian_review") {
        return true;
    }
    object(metadata, "source").and_then(|s| object(s, "subagent")).and_then(|s| text(s, "other")) == Some("guardian")
}

fn read_head(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.by_ref().take(limit as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// Whether the rollout at `path` is an internal review. The `session_meta` record is the first line; reads are bounded, and
/// missing, incomplete or unfamiliar metadata keeps the session.
pub fn is_internal_review(path: Option<&Path>) -> bool {
    let Some(path) = path else { return false };
    let Some(data) = read_head(path, 256 * 1024) else { return false };
    let Some(line) = data.split(|b| *b == b'\n').next() else { return false };
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(line) else { return false };
    if text(&obj, "type") != Some("session_meta") {
        return false;
    }
    object(&obj, "payload").is_some_and(is_internal_review_metadata)
}

/// The `session_meta` of a rollout, read from its head.
pub fn read_session_meta(path: &Path) -> Option<SessionMeta> {
    let data = read_head(path, META_HEAD_LIMIT)?;
    let line = data.split(|b| *b == b'\n').next()?;
    parse_session_meta(&String::from_utf8_lossy(line))
}

// ── discovery ─────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// A rollout as the watcher sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub session_id: String,
    pub cwd: String,
    pub title: String,
    pub summary: String,
    pub phase: Phase,
    pub updated_at: i64,
    pub transcript_path: PathBuf,
    pub originator: Option<String>,
    pub is_codex_desktop: bool,
    pub snapshot: Snapshot,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diagnostics {
    pub bytes_read: u64,
    pub parsed_files: usize,
    pub cache_hits: usize,
}

struct ParseState {
    /// The end of the last complete line: the fold below only reflects the bytes up to here.
    consumed_offset: u64,
    snapshot: Snapshot,
    meta: Option<SessionMeta>,
    size: u64,
    modified_at: i64,
    record: Option<Record>,
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub path: PathBuf,
    pub modified_at: i64,
    pub size: u64,
}

pub struct Discovery {
    root: PathBuf,
    max_age_ms: i64,
    max_files: usize,
    states: HashMap<PathBuf, ParseState>,
    pub last: Diagnostics,
}

fn modified_ms(m: &std::fs::Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64)
}

fn collect_candidates(dir: &Path, depth: u32, cutoff_ms: i64, out: &mut Vec<Candidate>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if depth < 6 {
                collect_candidates(&entry.path(), depth + 1, cutoff_ms, out);
            }
        } else if meta.is_file() && name.starts_with("rollout-") && name.ends_with(".jsonl") {
            let modified_at = modified_ms(&meta);
            if modified_at >= cutoff_ms {
                out.push(Candidate { path: entry.path(), modified_at, size: meta.len() });
            }
        }
    }
}

impl Discovery {
    pub fn new(root: PathBuf, max_age_ms: i64, max_files: usize) -> Discovery {
        Discovery { root, max_age_ms, max_files, states: HashMap::new(), last: Diagnostics::default() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The newest rollouts modified within the age limit, newest first.
    pub fn candidates(&self, now_ms: i64) -> Vec<Candidate> {
        let mut out = Vec::new();
        collect_candidates(&self.root, 0, now_ms - self.max_age_ms, &mut out);
        out.sort_by(|a, b| b.modified_at.cmp(&a.modified_at).then_with(|| b.path.file_name().cmp(&a.path.file_name())));
        out.truncate(self.max_files);
        out
    }

    /// The sessions of the recent rollouts, newest first (`discoverRecentSessions`).
    pub fn discover_recent_sessions(&mut self, now_ms: i64) -> Vec<Record> {
        let mut diag = Diagnostics::default();
        let candidates = self.candidates(now_ms);
        // the cache stays bounded by the files of this scan
        let keep: HashSet<&PathBuf> = candidates.iter().map(|c| &c.path).collect();
        self.states.retain(|p, _| keep.contains(p));
        let mut by_id: HashMap<String, Record> = HashMap::new();
        for c in &candidates {
            let Some(record) = self.fold(&c.path, c.modified_at, c.size, &mut diag) else { continue };
            if by_id.get(&record.session_id).is_some_and(|e| e.updated_at >= record.updated_at) {
                continue;
            }
            by_id.insert(record.session_id.clone(), record);
        }
        self.last = diag;
        let mut records: Vec<Record> = by_id.into_values().collect();
        records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.title.cmp(&b.title)));
        records
    }

    /// Looks at one rollout again (a stat, and a fold of the bytes appended since the last look).
    pub fn refresh(&mut self, path: &Path) -> Option<Record> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let mut diag = std::mem::take(&mut self.last);
        let record = self.fold(path, modified_ms(&meta), meta.len(), &mut diag);
        self.last = diag;
        record
    }

    /// Forgets the rollouts that are not in `keep`.
    pub fn retain(&mut self, keep: &HashSet<PathBuf>) {
        self.states.retain(|p, _| keep.contains(p));
    }

    /// Rollouts are append-only folds, so they are parsed incrementally: the accumulated snapshot is cached per file and only the bytes
    /// past `consumed_offset` are reduced. (Re-folding every rollout from byte 0 on each pass pins a core once an active session's
    /// file passes a few tens of megabytes.)
    fn fold(&mut self, path: &Path, modified_at: i64, size: u64, diag: &mut Diagnostics) -> Option<Record> {
        let mut state = self.states.remove(path);
        if let Some(cached) = &state {
            if cached.size == size && cached.modified_at == modified_at {
                diag.cache_hits += 1;
                let record = cached.record.clone();
                self.states.insert(path.to_path_buf(), state.take()?);
                return record;
            }
            // Truncated or rewritten in place: the cached fold no longer matches the bytes on disk. A same-size rewrite has no appended
            // suffix to parse, so its changed modification time must invalidate the snapshot too.
            if size < cached.consumed_offset || (size == cached.size && modified_at != cached.modified_at) {
                state = None;
            }
        }
        let mut file = std::fs::File::open(path).ok()?;
        diag.parsed_files += 1;
        let (mut snapshot, mut meta, mut start) = match state {
            Some(s) => (s.snapshot, s.meta, s.consumed_offset),
            None => (Snapshot::default(), None, 0),
        };
        let mut skip_partial = false;
        if start == 0 && size > FULL_FOLD_LIMIT {
            meta = read_session_meta(path);
            start = size - TAIL_FOLD_WINDOW;
            skip_partial = true;
        }
        if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
            snapshot = Snapshot::default();
            meta = None;
            start = 0;
            skip_partial = false;
        }
        let mut buffer: Vec<u8> = Vec::new();
        let mut bytes_read: u64 = 0;
        let mut chunk = vec![0u8; STREAM_CHUNK];
        loop {
            let n = match file.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buffer.extend_from_slice(&chunk[..n]);
            bytes_read += n as u64;
            diag.bytes_read += n as u64;
            if skip_partial {
                match buffer.iter().position(|b| *b == b'\n') {
                    Some(i) => {
                        start += (i + 1) as u64;
                        bytes_read -= (i + 1) as u64;
                        buffer.drain(..=i);
                        skip_partial = false;
                    }
                    None => {
                        start += buffer.len() as u64;
                        bytes_read = 0;
                        buffer.clear();
                        continue;
                    }
                }
            }
            for line in complete_lines(&mut buffer) {
                apply_line(&line, &mut snapshot);
                if meta.is_none() {
                    meta = parse_session_meta(&line);
                }
            }
        }
        // Only the fold over complete lines is cached; the partial last line is folded into a throwaway copy so it cannot be applied
        // twice once a later append completes it.
        let consumed_offset = start + bytes_read - buffer.len() as u64;
        let mut record_snapshot = snapshot.clone();
        let mut record_meta = meta.clone();
        if !buffer.is_empty() {
            let trailing = String::from_utf8_lossy(&buffer).into_owned();
            apply_line(&trailing, &mut record_snapshot);
            if record_meta.is_none() {
                record_meta = parse_session_meta(&trailing);
            }
        }
        let record = make_record(path, modified_at, &record_snapshot, record_meta.as_ref());
        self.states.insert(path.to_path_buf(), ParseState { consumed_offset, snapshot, meta, size, modified_at, record: record.clone() });
        record
    }
}

fn complete_lines(buffer: &mut Vec<u8>) -> Vec<String> {
    let mut lines = Vec::new();
    while let Some(i) = buffer.iter().position(|b| *b == b'\n') {
        let line: Vec<u8> = buffer.drain(..=i).collect();
        let line = &line[..line.len() - 1];
        if line.is_empty() {
            continue;
        }
        lines.push(String::from_utf8_lossy(line).into_owned());
    }
    lines
}

fn make_record(path: &Path, modified_at: i64, snapshot: &Snapshot, meta: Option<&SessionMeta>) -> Option<Record> {
    let meta = meta.filter(|m| !m.is_internal_review)?;
    Some(Record {
        session_id: meta.session_id.clone(),
        cwd: meta.cwd.clone(),
        title: meta.title(),
        summary: snapshot.summary.clone().unwrap_or_else(|| format!("Started Codex session in {}.", meta.workspace_name())),
        phase: snapshot.phase,
        updated_at: snapshot.updated_at.or(meta.timestamp).unwrap_or(modified_at),
        transcript_path: path.to_path_buf(),
        originator: meta.originator.clone(),
        is_codex_desktop: meta.is_codex_desktop(),
        snapshot: snapshot.clone(),
    })
}

// ── archived threads and transcripts that went away ─────────────────────────────────────────────────────────────────────

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36 && b.iter().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { *c == b'-' } else { c.is_ascii_hexdigit() })
}

/// The thread id of a rollout file name (`rollout-<time>-<uuid>.jsonl`).
pub fn session_id_from_archived_filename(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    is_uuid(id).then(|| id.to_string())
}

/// Thread ids whose rollouts Codex moved into `archived_sessions/`.
pub fn archived_session_ids(dir: &Path) -> HashSet<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return HashSet::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("rollout-") && name.ends_with(".jsonl") {
                session_id_from_archived_filename(&name)
            } else {
                None
            }
        })
        .collect()
}

/// What to do about a session of the Codex desktop app whose thread was archived or whose transcript vanished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reconcile {
    /// The thread was archived: the session is over.
    Archived,
    /// Running, but its transcript is missing: Codex blocked (on quota) before writing `turn_complete`.
    Stalled,
}

pub fn reconcile(session_id: &str, running: bool, transcript: Option<&Path>, archived: &HashSet<String>, transcript_exists: &dyn Fn(&Path) -> bool) -> Option<Reconcile> {
    let thread = thread_id_of(session_id).unwrap_or(session_id);
    let in_archive = transcript.is_some_and(|p| {
        let s = p.to_string_lossy().replace('\\', "/");
        s.contains("/.codex/archived_sessions/") || s.contains("/archived_sessions/")
    });
    if archived.contains(thread) || in_archive {
        return Some(Reconcile::Archived);
    }
    if !running {
        return None;
    }
    let path = transcript?;
    if path.as_os_str().is_empty() {
        return None;
    }
    (!transcript_exists(path)).then_some(Reconcile::Stalled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(ts: &str, kind: &str, payload: Value) -> String {
        json!({"timestamp": ts, "type": kind, "payload": payload}).to_string()
    }

    fn meta_line(id: &str, ts: &str, cwd: &str, extra: Value) -> String {
        let mut payload = json!({"id": id, "timestamp": ts, "cwd": cwd});
        if let (Some(p), Some(e)) = (payload.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                p.insert(k.clone(), v.clone());
            }
        }
        json!({"timestamp": ts, "type": "session_meta", "payload": payload}).to_string()
    }

    fn scratch(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!("wp-codex-rollout-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn ms(ts: &str) -> i64 {
        rfc3339::parse_ms(ts).unwrap()
    }

    #[test]
    fn desktop_context_never_becomes_the_prompt_and_question_replies_stay_readable() {
        let context = r#"<external_codex_apps_open_page>{"page_id":null}</external_codex_apps_open_page>"#;
        let reply = r#"<send_user_message_question_reply>[{"questionItemId":"private-id","question":"Which view?","answer":"Board view"}]</send_user_message_question_reply>"#;
        let s = snapshot_of(&[
            line("2026-11-02T01:00:00Z", "response_item", json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": context}, {"type": "input_text", "text": "Build a task board"}]})),
            line("2026-11-02T01:00:01Z", "event_msg", json!({"type": "user_message", "message": context})),
            line("2026-11-02T01:00:02Z", "event_msg", json!({"type": "user_message", "message": reply})),
        ]);
        assert_eq!(s.initial_user_prompt.as_deref(), Some("Build a task board"));
        assert_eq!(s.last_user_prompt.as_deref(), Some("Board view"));
        assert_eq!(user_visible_prompt_segment(&format!("{}\nPlease fix jumping", context)).as_deref(), Some("Please fix jumping"));
        let browser = r#"<in-app-browser-context source="ambient-ui-state">Current tab metadata</in-app-browser-context>"#;
        assert_eq!(user_visible_prompt_segment(browser), None);
        assert_eq!(user_visible_prompt_segment(&format!("{}\nRead this page", browser)).as_deref(), Some("Read this page"));
        assert_eq!(user_visible_prompt_segment("# Files mentioned by the user:\nScreenshot.png\n## My request:\nFix this session title").as_deref(), Some("Fix this session title"));
        assert_eq!(user_visible_prompt_segment("<send_user_message_question_reply>truncated"), None);
        assert!(user_visible_prompt_segment("Explain <external_codex_apps_open_page> in this example").is_some());
        assert_eq!(user_visible_prompt_segment("   "), None);
        assert_eq!(user_visible_prompt_segment("## My request for Codex:\n  "), None);
    }

    #[test]
    fn prompt_command_and_completion_become_changes() {
        let initial = [
            line("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "user_message", "message": "Check the rollout watcher status."})),
            line("2026-04-02T04:03:44.894Z", "response_item", json!({"type": "function_call", "name": "exec_command", "arguments": "{\"cmd\":\"git status -sb\"}"})),
        ];
        let first = snapshot_of(&initial);
        assert_eq!(first.initial_user_prompt.as_deref(), Some("Check the rollout watcher status."));
        assert_eq!(first.current_tool.as_deref(), Some("exec_command"));
        assert_eq!(first.current_command_preview.as_deref(), Some("git status -sb"));
        let ch = changes(None, &first);
        assert!(ch.contains(&Change::Metadata));
        assert!(ch.contains(&Change::Activity { summary: "Running command.".into(), phase: Phase::Running }));

        let mut all = initial.to_vec();
        all.push(line("2026-04-02T04:03:45.000Z", "event_msg", json!({"type": "agent_message", "message": "Inspecting README and current hooks config."})));
        all.push(line("2026-04-02T04:03:46.000Z", "event_msg", json!({"type": "task_complete", "last_agent_message": "Rollout watcher is wired and verified."})));
        let last = snapshot_of(&all);
        assert_eq!(last.phase, Phase::Completed);
        assert_eq!((last.current_tool.clone(), last.current_command_preview.clone()), (None, None));
        let ch = changes(Some(&first), &last);
        assert!(ch.contains(&Change::Completed { summary: "Rollout watcher is wired and verified.".into(), interrupted: false }));
        assert!(ch.contains(&Change::Metadata));
    }

    #[test]
    fn response_items_align_with_codex_statuses() {
        let mut s = Snapshot::default();
        let mut feed = |ts: &str, kind: &str, p: Value| apply_line(&line(ts, kind, p), &mut s);
        feed("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "user_message", "message": "Check the Codex statuses."}));
        feed("2026-04-02T04:03:45.000Z", "response_item", json!({"type": "reasoning", "summary": []}));
        assert_eq!((s.current_tool.clone(), s.summary.as_deref()), (None, Some("Thinking.")));
        let mut feed = |ts: &str, kind: &str, p: Value| apply_line(&line(ts, kind, p), &mut s);
        feed("2026-04-02T04:03:46.000Z", "response_item", json!({"type": "web_search_call", "status": "completed", "action": {"type": "search", "query": "Codex rollout ResponseItem"}}));
        assert_eq!(s.current_tool.as_deref(), Some("web_search"));
        assert_eq!(s.current_command_preview.as_deref(), Some("Codex rollout ResponseItem"));
        assert_eq!(s.summary.as_deref(), Some("Running web search."));
        let mut feed = |ts: &str, kind: &str, p: Value| apply_line(&line(ts, kind, p), &mut s);
        feed("2026-04-02T04:03:47.000Z", "response_item", json!({"type": "function_call_output", "call_id": "call-1", "output": "done"}));
        assert_eq!((s.current_tool.clone(), s.summary.as_deref()), (None, Some("Thinking.")));
        let mut feed = |ts: &str, kind: &str, p: Value| apply_line(&line(ts, kind, p), &mut s);
        feed("2026-04-02T04:03:48.000Z", "response_item", json!({"type": "image_generation_call", "id": "ig-1", "status": "completed", "revised_prompt": "A status diagram", "result": "base64"}));
        assert_eq!(s.current_tool.as_deref(), Some("image_generation"));
        assert_eq!(s.current_command_preview.as_deref(), Some("A status diagram"));
        assert_eq!(s.summary.as_deref(), Some("Running image generation."));
        let mut feed = |ts: &str, kind: &str, p: Value| apply_line(&line(ts, kind, p), &mut s);
        feed("2026-04-02T04:03:49.000Z", "response_item", json!({"type": "local_shell_call", "status": "in_progress", "action": {"type": "exec", "command": ["zsh", "-lc", "swift test --filter CodexSessionTrackingTests"]}}));
        assert_eq!(s.current_tool.as_deref(), Some("exec_command"));
        assert_eq!(s.current_command_preview.as_deref(), Some("swift test --filter CodexSessionTrackingTests"));
        let mut feed = |ts: &str, kind: &str, p: Value| apply_line(&line(ts, kind, p), &mut s);
        feed("2026-04-02T04:03:50.000Z", "response_item", json!({"type": "tool_search_call", "execution": "search docs", "arguments": {"query": "Codex EventMsg"}}));
        assert_eq!(s.current_tool.as_deref(), Some("tool_search"));
        assert_eq!(s.current_command_preview.as_deref(), Some("search docs"));
        assert_eq!(s.summary.as_deref(), Some("Running tool search."));
    }

    #[test]
    fn event_messages_align_with_codex_statuses() {
        let mut s = Snapshot::default();
        let mut step = |p: Value| apply_line(&line("2026-04-02T04:03:44.500Z", "event_msg", p), &mut s);
        step(json!({"type": "exec_command_begin", "command": ["zsh", "-lc", "git status -sb"]}));
        assert_eq!((s.current_tool.as_deref(), s.current_command_preview.as_deref(), s.summary.as_deref()), (Some("exec_command"), Some("git status -sb"), Some("Running command.")));
        let mut step = |p: Value| apply_line(&line("2026-04-02T04:03:45.000Z", "event_msg", p), &mut s);
        step(json!({"type": "exec_command_end", "command": ["zsh", "-lc", "git status -sb"], "stdout": "", "stderr": "", "exit_code": 0, "status": "completed"}));
        assert_eq!((s.current_tool.clone(), s.current_command_preview.clone(), s.summary.as_deref()), (None, None, Some("Thinking.")));
        let mut step = |p: Value| apply_line(&line("2026-04-02T04:03:46.000Z", "event_msg", p), &mut s);
        step(json!({"type": "terminal_interaction", "stdin": "y\n"}));
        assert_eq!((s.current_tool.as_deref(), s.current_command_preview.as_deref(), s.summary.as_deref()), (Some("write_stdin"), Some("y"), Some("Running input.")));
        let mut step = |p: Value| apply_line(&line("2026-04-02T04:03:47.000Z", "event_msg", p), &mut s);
        step(json!({"type": "patch_apply_begin", "changes": {"Sources/OpenIslandCore/CodexSessionTracking.swift": {}}}));
        assert_eq!((s.current_tool.as_deref(), s.current_command_preview.as_deref(), s.summary.as_deref()), (Some("apply_patch"), Some("CodexSessionTracking.swift"), Some("Running patch.")));
        let mut step = |p: Value| apply_line(&line("2026-04-02T04:03:48.000Z", "event_msg", p), &mut s);
        step(json!({"type": "patch_apply_end", "success": true, "changes": {}, "status": "completed"}));
        assert_eq!((s.current_tool.clone(), s.summary.as_deref()), (None, Some("Thinking.")));
        let mut step = |p: Value| apply_line(&line("2026-04-02T04:03:49.000Z", "event_msg", p), &mut s);
        step(json!({"type": "web_search_end", "query": "Codex statuses", "action": {"type": "find_in_page", "pattern": "ResponseItem", "url": "https://github.com/openai/codex"}}));
        assert_eq!(s.current_tool.as_deref(), Some("web_search"));
        assert_eq!(s.current_command_preview.as_deref(), Some("'ResponseItem' in https://github.com/openai/codex"));
    }

    #[test]
    fn a_completed_turn_stays_completed_after_trailing_tool_records() {
        let s = snapshot_of(&[
            line("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "user_message", "message": "Finish this turn."})),
            line("2026-04-02T04:03:45.000Z", "event_msg", json!({"type": "task_complete", "last_agent_message": "Final answer stays visible."})),
            line("2026-04-02T04:03:46.000Z", "event_msg", json!({"type": "exec_command_end", "command": ["zsh", "-lc", "git status -sb"], "exit_code": 0})),
            line("2026-04-02T04:03:47.000Z", "response_item", json!({"type": "function_call_output", "call_id": "call-1", "output": "done"})),
            line("2026-04-02T04:03:48.000Z", "event_msg", json!({"type": "patch_apply_end", "success": true, "changes": {}})),
        ]);
        assert!(s.is_completed && !s.is_interrupted);
        assert_eq!(s.phase, Phase::Completed);
        assert_eq!(s.summary.as_deref(), Some("Final answer stays visible."));
        assert_eq!(s.updated_at, Some(1_775_102_628_000));
    }

    #[test]
    fn an_aborted_turn_is_an_interrupted_completion() {
        let before = snapshot_of(&[line("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "user_message", "message": "Inspect the completion notification behavior."}))]);
        let after = snapshot_of(&[
            line("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "user_message", "message": "Inspect the completion notification behavior."})),
            line("2026-04-02T04:03:45.000Z", "event_msg", json!({"type": "turn_aborted", "reason": "interrupted"})),
        ]);
        assert!(after.is_interrupted && after.phase == Phase::Completed);
        assert!(changes(Some(&before), &after).contains(&Change::Completed { summary: "Codex turn was interrupted.".into(), interrupted: true }));
    }

    #[test]
    fn quota_messages_and_rate_limits_end_the_turn() {
        let before = snapshot_of(&[line("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "agent_reasoning"}))]);
        let after = snapshot_of(&[
            line("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "agent_reasoning"})),
            line("2026-04-02T04:03:45.000Z", "event_msg", json!({"type": "agent_message", "message": "你已达到使用上限。升级套餐或充值额度以继续，或在 15:25 后重试。"})),
        ]);
        assert!(after.is_completed && !after.is_interrupted);
        assert!(changes(Some(&before), &after).iter().any(|c| matches!(c, Change::Completed { summary, .. } if summary.contains("你已达到使用上限"))));
        assert!(is_terminal_failure_message("You've reached your usage limit. Try again later."));
        assert!(!is_terminal_failure_message("I'll inspect the Grafana panel next."));

        let limited = snapshot_of(&[
            line("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "user_message", "message": "Inspect the Grafana panel."})),
            line("2026-04-02T04:03:45.000Z", "event_msg", json!({"type": "token_count", "info": {"rate_limits": {"primary": {"used_percent": 100.0, "window_minutes": 300}}}})),
        ]);
        assert_eq!((limited.phase, limited.summary.as_deref()), (Phase::Completed, Some("Rate limit reached.")));
        // a full window does not end a turn that already got an answer to work on
        let working = snapshot_of(&[
            line("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "user_message", "message": "x"})),
            line("2026-04-02T04:03:44.900Z", "event_msg", json!({"type": "exec_command_begin", "command": ["ls"]})),
            line("2026-04-02T04:03:45.000Z", "event_msg", json!({"type": "token_count", "rate_limits": {"primary": {"used_percent": 100.0}}})),
        ]);
        assert!(!working.is_completed);
        let reached = snapshot_of(&[
            line("2026-04-02T04:03:44.900Z", "event_msg", json!({"type": "exec_command_begin", "command": ["ls"]})),
            line("2026-04-02T04:03:45.000Z", "event_msg", json!({"type": "token_count", "rate_limits": {"rate_limit_reached_type": "primary"}})),
        ]);
        assert!(reached.is_completed);
    }

    #[test]
    fn approval_and_question_requests_wait_for_the_user() {
        let s = snapshot_of(&[
            line("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "user_message", "message": "x"})),
            line("2026-04-02T04:03:45.000Z", "event_msg", json!({"type": "exec_approval_request", "reason": "Run rm -rf build?"})),
        ]);
        assert_eq!((s.phase, s.summary.as_deref()), (Phase::WaitingForApproval, Some("Run rm -rf build?")));
        let q = snapshot_of(&[line("2026-04-02T04:03:45.000Z", "event_msg", json!({"type": "request_user_input"}))]);
        assert_eq!((q.phase, q.summary.as_deref()), (Phase::WaitingForAnswer, Some("Answer needed.")));
        let ch = changes(None, &s);
        assert!(ch.contains(&Change::Activity { summary: "Run rm -rf build?".into(), phase: Phase::WaitingForApproval }));
        // the answer continues the turn
        let mut s2 = s.clone();
        apply_line(&line("2026-04-02T04:03:46.000Z", "event_msg", json!({"type": "exec_command_begin", "command": ["rm", "-rf", "build"]})), &mut s2);
        assert_eq!(s2.phase, Phase::Running);
    }

    #[test]
    fn the_first_prompt_is_kept_and_message_items_skip_injected_blocks() {
        let s = snapshot_of(&[
            line("2026-04-02T04:03:44.500Z", "event_msg", json!({"type": "user_message", "message": "Start with the island hover behavior."})),
            line("2026-04-02T04:05:10.000Z", "event_msg", json!({"type": "user_message", "message": "Now make the overlay height fit the content."})),
        ]);
        assert_eq!(s.initial_user_prompt.as_deref(), Some("Start with the island hover behavior."));
        assert_eq!(s.last_user_prompt.as_deref(), Some("Now make the overlay height fit the content."));

        let s = snapshot_of(&[
            line("2026-04-02T14:37:27.780Z", "response_item", json!({"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "<recommended_plugins>\nHere is a list of plugins that are available but not installed.\n</recommended_plugins>"},
                {"type": "input_text", "text": "# AGENTS.md instructions\n\n<INSTRUCTIONS>\nRepository guide\n</INSTRUCTIONS>"},
                {"type": "input_text", "text": "<environment_context>\n  <cwd>/tmp/repo</cwd>\n</environment_context>"}]})),
            line("2026-04-02T14:37:28.346Z", "response_item", json!({"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "# Chrome tabs:\n- Current URL: https://arxiv.org/html/2603.28052v1\n\n## My request for Codex:\n读一下这篇论文，然后对比一下 autoresearch 的实现。"},
                {"type": "input_text", "text": "<image name=[Image #1] path=\"/tmp/paper.png\">"},
                {"type": "input_text", "text": "</image>"}]})),
            line("2026-04-02T14:37:28.500Z", "event_msg", json!({"type": "user_message", "message": "# Files mentioned by the user:\n\n## paper.png: /tmp/paper.png\n\n## My request for Codex:\n读一下这篇论文，然后对比一下 autoresearch 的实现。"})),
            line("2026-04-02T14:37:34.441Z", "response_item", json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "我先读论文内容。"}]})),
        ]);
        assert_eq!(s.initial_user_prompt.as_deref(), Some("读一下这篇论文，然后对比一下 autoresearch 的实现。"));
        assert_eq!(s.last_user_prompt, s.initial_user_prompt);
        assert_eq!(s.last_assistant_message.as_deref(), Some("我先读论文内容。"));
        assert_eq!(s.summary.as_deref(), Some("我先读论文内容。"));
    }

    #[test]
    fn the_model_comes_from_the_turn_context_and_shell_calls_show_their_command() {
        let s = snapshot_of(&[
            line("2026-04-02T04:03:44.000Z", "turn_context", json!({"model": "gpt-5-codex", "cwd": "/w"})),
            line("2026-04-02T04:03:45.000Z", "response_item", json!({"type": "function_call", "name": "shell", "arguments": "{\"command\":[\"bash\",\"-lc\",\"cargo test\"]}"})),
        ]);
        assert_eq!(s.model.as_deref(), Some("gpt-5-codex"));
        assert_eq!(s.current_command_preview.as_deref(), Some("cargo test"));
        assert_eq!(tool_label("exec_command"), "Command");
        assert_eq!(tool_label("_private_tool"), "Private tool");
    }

    #[test]
    fn previews_are_collapsed_and_clipped() {
        assert_eq!(clipped(Some("  a\n\tb   c ")).as_deref(), Some("a b c"));
        assert_eq!(clipped(Some(" \n ")), None);
        let long = "x".repeat(300);
        let c = clipped(Some(&long)).unwrap();
        assert_eq!(c.chars().count(), PREVIEW_LIMIT);
        assert!(c.ends_with('…'));
    }

    #[test]
    fn archived_file_names_and_reconciliation() {
        assert_eq!(session_id_from_archived_filename("rollout-2026-06-23T14-37-26-019ef332-b281-7292-874f-4cf8787fb4b8.jsonl").as_deref(), Some("019ef332-b281-7292-874f-4cf8787fb4b8"));
        assert_eq!(session_id_from_archived_filename("rollout-2026-08-15T12-00-00-01af0000-b281-7292-874f-4cf8787fb4b8.jsonl").as_deref(), Some("01af0000-b281-7292-874f-4cf8787fb4b8"));
        assert_eq!(session_id_from_archived_filename("rollout-not-a-session.jsonl"), None);
        assert_eq!(session_id_from_archived_filename("rollout-x.txt"), None);

        let exists_no = |_: &Path| false;
        let none = HashSet::new();
        // a running desktop session without a transcript path is left alone
        assert_eq!(reconcile("codex-a", true, None, &none, &exists_no), None);
        // with a transcript that is gone it is stalled; a finished one is not
        let missing = PathBuf::from("/tmp/missing-rollout.jsonl");
        assert_eq!(reconcile("codex-a", true, Some(&missing), &none, &exists_no), Some(Reconcile::Stalled));
        assert_eq!(reconcile("codex-a", false, Some(&missing), &none, &exists_no), None);
        assert_eq!(reconcile("codex-a", true, Some(&missing), &none, &|_| true), None);
        // archived: by id, or by where the transcript lives
        let archived: HashSet<String> = ["abc".to_string()].into_iter().collect();
        assert_eq!(reconcile("codex-abc", false, None, &archived, &exists_no), Some(Reconcile::Archived));
        let in_archive = PathBuf::from("/Users/u/.codex/archived_sessions/rollout-x.jsonl");
        assert_eq!(reconcile("codex-zzz", true, Some(&in_archive), &none, &|_| true), Some(Reconcile::Archived));
    }

    #[test]
    fn session_ids_are_shared_between_hooks_and_the_watcher() {
        assert_eq!(session_id_for("019ef332-b281-7292-874f-4cf8787fb4b8"), "codex-019ef332-b281-7292-874f-4cf8787fb4b8");
        assert_eq!(session_id_for("a/b c"), "codex-abc");
        assert_eq!(session_id_for(""), "codex-session");
        assert_eq!(thread_id_of("codex-abc-1"), Some("abc-1"));
        assert_eq!(thread_id_of("codex-session"), None);
        assert_eq!(thread_id_of("claude-code-x"), None);
    }

    #[test]
    fn only_explicit_internal_review_metadata_is_filtered() {
        let m = |v: Value| v.as_object().unwrap().clone();
        assert!(is_internal_review_metadata(&m(json!({"thread_source": "guardian_review"}))));
        assert!(is_internal_review_metadata(&m(json!({"source": {"subagent": {"other": "guardian"}}}))));
        assert!(!is_internal_review_metadata(&m(json!({"thread_source": "user", "source": "vscode"}))));
        assert!(!is_internal_review_metadata(&m(json!({"source": {"subagent": {"thread_spawn": {"parent_thread_id": "parent"}}}}))));
        assert!(!is_internal_review_metadata(&m(json!({"parent_thread_id": "parent"}))));
        assert!(!is_internal_review_metadata(&m(json!({}))));
    }

    #[test]
    fn internal_reviews_stay_out_of_discovery_while_user_compaction_remains() {
        let root = scratch("filter");
        let variants = [
            ("review", json!({"thread_source": "guardian_review"}), true),
            ("legacy-review", json!({"source": {"subagent": {"other": "guardian"}}}), true),
            ("user", json!({"thread_source": "user", "source": "vscode"}), false),
            ("worker", json!({"source": {"subagent": {"thread_spawn": {"parent_thread_id": "parent"}}}}), false),
        ];
        for (id, extra, hidden) in &variants {
            let mut payload = json!({"id": id, "cwd": "/tmp/project"});
            for (k, v) in extra.as_object().unwrap() {
                payload[k] = v.clone();
            }
            let header = json!({"type": "session_meta", "payload": payload}).to_string();
            let file = root.join(format!("rollout-{}.jsonl", id));
            std::fs::write(&file, format!("{}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"compaction\"}}}}\n", header)).unwrap();
            assert_eq!(is_internal_review(Some(&file)), *hidden, "{}", id);
        }
        let now = waitplay_core::now_ms();
        let mut discovery = Discovery::new(root.clone(), 86_400_000, 40);
        for _ in 0..2 {
            let records = discovery.discover_recent_sessions(now);
            let ids: HashSet<String> = records.iter().map(|r| r.session_id.clone()).collect();
            assert_eq!(ids, ["user", "worker"].iter().map(|s| s.to_string()).collect::<HashSet<_>>());
            assert!(records.iter().all(|r| r.phase == Phase::Running));
        }
        // appending to an ignored rollout must not bring it back
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(root.join("rollout-review.jsonl")).unwrap();
        f.write_all(b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n").unwrap();
        drop(f);
        assert_eq!(discovery.discover_recent_sessions(now).len(), 2);
        // unreadable or incomplete metadata keeps the session
        assert!(!is_internal_review(None));
        assert!(!is_internal_review(Some(Path::new("/nonexistent/rollout.jsonl"))));
        let partial = root.join("partial.jsonl");
        std::fs::write(&partial, "{\"type\":\"session_meta\",\"payload\":").unwrap();
        assert!(!is_internal_review(Some(&partial)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discovery_finds_recent_sessions_and_tells_the_desktop_app_from_the_cli() {
        let root = scratch("discover");
        let day = root.join("2026").join("04").join("02");
        let old = root.join("2026").join("03").join("30");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::create_dir_all(&old).unwrap();
        let recent = [
            meta_line("codex-session-1", "2026-04-02T04:03:44.000Z", "/Users/u/Personal/open-island", json!({})),
            line("2026-04-02T04:03:45.000Z", "response_item", json!({"type": "function_call", "name": "exec_command", "arguments": "{\"cmd\":\"git status -sb\"}"})),
            line("2026-04-02T04:03:45.500Z", "event_msg", json!({"type": "user_message", "message": "Inspect the local rollout files."})),
            line("2026-04-02T04:03:46.000Z", "event_msg", json!({"type": "agent_message", "message": "Inspecting the local rollout files."})),
        ];
        std::fs::write(day.join("rollout-recent.jsonl"), recent.join("\n") + "\n").unwrap();
        std::fs::write(day.join("rollout-desktop.jsonl"), meta_line("desktop-session", "2026-04-02T04:03:44.000Z", "C:\\Users\\u\\desktop-project", json!({"originator": "Codex Desktop", "source": "vscode"})) + "\n").unwrap();
        std::fs::write(day.join("rollout-cli.jsonl"), meta_line("cli-session", "2026-04-02T04:03:45.000Z", "/Users/u/cli-project", json!({"originator": "codex_cli_rs"})) + "\n").unwrap();
        let stale = old.join("rollout-stale.jsonl");
        std::fs::write(&stale, meta_line("codex-session-stale", "2026-03-30T04:03:44.000Z", "/old", json!({})) + "\n").unwrap();
        // the stale rollout is two days older than everything else
        let two_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(172_800);
        std::fs::File::options().write(true).open(&stale).unwrap().set_modified(two_days_ago).unwrap();

        let mut discovery = Discovery::new(root.clone(), 86_400_000, 10);
        let records = discovery.discover_recent_sessions(waitplay_core::now_ms());
        let ids: HashSet<&str> = records.iter().map(|r| r.session_id.as_str()).collect();
        assert_eq!(ids, ["codex-session-1", "desktop-session", "cli-session"].into_iter().collect());
        let first = records.iter().find(|r| r.session_id == "codex-session-1").unwrap();
        assert_eq!(first.title, "Codex · open-island");
        assert_eq!(first.summary, "Inspecting the local rollout files.");
        assert_eq!(first.phase, Phase::Running);
        assert_eq!(first.snapshot.last_user_prompt.as_deref(), Some("Inspect the local rollout files."));
        assert_eq!(first.snapshot.last_assistant_message.as_deref(), Some("Inspecting the local rollout files."));
        assert_eq!(first.snapshot.current_tool, None);
        assert_eq!(first.updated_at, ms("2026-04-02T04:03:46.000Z"));
        let desktop = records.iter().find(|r| r.session_id == "desktop-session").unwrap();
        assert!(desktop.is_codex_desktop);
        assert_eq!(desktop.title, "Codex · desktop-project");
        assert!(!records.iter().find(|r| r.session_id == "cli-session").unwrap().is_codex_desktop);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discovery_folds_only_what_was_appended_and_never_a_partial_line_twice() {
        use std::io::Write;
        let root = scratch("incr");
        let file = root.join("rollout-a.jsonl");
        let head = meta_line("sess", "2026-04-02T04:03:44.000Z", "/w/proj", json!({}));
        let prompt = line("2026-04-02T04:03:45.000Z", "event_msg", json!({"type": "user_message", "message": "Do it"}));
        let begin = line("2026-04-02T04:03:46.000Z", "event_msg", json!({"type": "exec_command_begin", "command": ["ls"]}));
        // the last line has no newline yet, and is cut in the middle
        std::fs::write(&file, format!("{}\n{}\n{}", head, prompt, &begin[..begin.len() / 2])).unwrap();
        let mut d = Discovery::new(root.clone(), 86_400_000, 10);
        let r = d.refresh(&file).unwrap();
        assert_eq!(r.snapshot.last_user_prompt.as_deref(), Some("Do it"));
        assert_eq!(r.snapshot.current_tool, None, "a half line is nothing yet");
        // the rest of the line arrives, then a complete one
        let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        f.write_all(format!("{}\n", &begin[begin.len() / 2..]).as_bytes()).unwrap();
        let done = line("2026-04-02T04:03:47.000Z", "event_msg", json!({"type": "task_complete", "last_agent_message": "Done."}));
        f.write_all(format!("{}\n", done).as_bytes()).unwrap();
        drop(f);
        let before = d.last.bytes_read;
        let r = d.refresh(&file).unwrap();
        assert_eq!(r.phase, Phase::Completed);
        assert_eq!(r.summary, "Done.");
        assert!(d.last.bytes_read - before < (begin.len() + done.len() + 64) as u64 + 64, "only the appended bytes (plus the partial line) were read");
        // untouched: served from the cache
        let hits = d.last.cache_hits;
        d.refresh(&file).unwrap();
        assert_eq!(d.last.cache_hits, hits + 1);
        // truncated and rewritten: parsed again from the start
        std::fs::write(&file, format!("{}\n", head)).unwrap();
        let r = d.refresh(&file).unwrap();
        assert_eq!(r.snapshot.last_user_prompt, None);
        assert_eq!(r.summary, "Started Codex session in proj.");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rollouts_larger_than_a_read_chunk_are_streamed() {
        let root = scratch("stream");
        let file = root.join("rollout-big.jsonl");
        let mut text = meta_line("big", "2026-04-02T04:03:44.000Z", "/w/big", json!({})) + "\n";
        for i in 0..400 {
            text.push_str(&line("2026-04-02T04:03:45.000Z", "response_item", json!({"type": "function_call_output", "call_id": i, "output": "y".repeat(400)})));
            text.push('\n');
        }
        text.push_str(&line("2026-04-02T04:03:46.000Z", "event_msg", json!({"type": "task_complete", "last_agent_message": "Streamed."})));
        text.push('\n');
        assert!(text.len() > 2 * STREAM_CHUNK);
        std::fs::write(&file, text).unwrap();
        let mut d = Discovery::new(root.clone(), 86_400_000, 10);
        let r = d.refresh(&file).unwrap();
        assert_eq!((r.session_id.as_str(), r.summary.as_str(), r.phase), ("big", "Streamed.", Phase::Completed));
        let _ = std::fs::remove_dir_all(&root);
    }
}
