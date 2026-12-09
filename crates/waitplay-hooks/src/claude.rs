// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! `waitplay-hook claude-code <start|session_start|tool|tool_done|tool_failed|denied|stop|stop_failure|subagent_start|subagent_stop|compact|notify|permission|end>`:
//! the Claude Code lifecycle hook (port of integrations/claude-code/waitplay-hook.cjs, the one `~/.claude/settings.json` points at;
//! waitplay-hook.js is a generic reference dispatcher that nothing calls). Claude Code pipes the hook JSON to stdin.
//!
//! Every hook event Claude Code has is decoded (`ClaudeHooks.swift` of Open Island): the session start and end, the prompt, the tool
//! before and after (and when it failed), a denied permission, notifications, the end of a turn (and a failed one), subagents,
//! compaction, and the permission request itself. What an event says beyond "the agent is busy" (the prompt, what tool is about, the last
//! answer, the permission mode, subagents, the task list) travels in the event's `data` and is kept by the bridge (`ClaudeMeta`).

use crate::common::{self, obj, or_default, PopRequest};
use serde_json::{json, Map, Value};
use std::io::Read;
use std::sync::mpsc;
use std::sync::LazyLock;
use std::time::Duration;
use waitplay_core::claude as cc;
use waitplay_core::claude_transcript;
use waitplay_core::client::{Choice, PermissionDecision};
use waitplay_core::{protocol::now_ms, signals, state};

pub const AGENT: &str = "claude-code";
pub const SESSION: &str = "claude-code-session";
/// What the hook says when Claude Code did not name the model: nothing (the bridge keeps what it knew, or none).
const DEFAULT_MODEL: &str = "";

/// When this hook process started: what Claude Code asked for, as opposed to when the bridge hears of it. The bridge uses it to tell
/// an event that is late (started before the turn ended) from one that is new.
static HOOK_AT: LazyLock<i64> = LazyLock::new(now_ms);

fn hook_at() -> i64 {
    *HOOK_AT
}

/// What one hook invocation must do. Pure result of the hook name and the stdin JSON; `data` is what goes to the bridge besides the
/// model (the process, terminal and time are added when it is sent).
#[derive(Debug, PartialEq)]
pub enum Action {
    /// A session began (or was resumed): it exists, idle.
    Session { data: Map<String, Value> },
    /// A prompt was submitted: a task starts.
    Start { model: Value, data: Map<String, Value>, transcript: String },
    /// The agent is working: a tool starts or finishes (also: the user approved it), a subagent, compaction.
    Running { model: Value, data: Map<String, Value> },
    /// The turn ended.
    Stop { model: Value, data: Map<String, Value> },
    /// The turn ended with an error.
    Failed { model: Value, data: Map<String, Value> },
    /// The agent needs the user (a permission or a question).
    WaitingForInput { prompt: String, data: Map<String, Value> },
    End,
    Ignore,
}

/// Every hook event name Claude Code has.
pub const HOOK_EVENTS: [&str; 14] = [
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "PermissionDenied",
    "Notification",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
];

/// The hook an argument or an old-style event name stands for.
fn alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "start" | "user_prompt_submit" => "UserPromptSubmit",
        "session_start" => "SessionStart",
        "tool" | "pre_tool_use" => "PreToolUse",
        "tool_done" | "post_tool_use" => "PostToolUse",
        "tool_failed" => "PostToolUseFailure",
        "denied" => "PermissionDenied",
        "stop" => "Stop",
        "stop_failure" => "StopFailure",
        "subagent_start" => "SubagentStart",
        "subagent_stop" => "SubagentStop",
        "compact" => "PreCompact",
        "notify" => "Notification",
        "permission" => "PermissionRequest",
        "end" => "SessionEnd",
        other => return HOOK_EVENTS.iter().copied().find(|h| *h == other),
    })
}

/// Which hook this is: the `start` argument always means a prompt (the first thing the old script tested), then the name in the JSON,
/// then the argument.
pub fn hook_name(event_type: &str, data: &Value) -> Option<&'static str> {
    if event_type == "start" {
        return Some("UserPromptSubmit");
    }
    data.get("hook_event_name").and_then(Value::as_str).and_then(alias).or_else(|| alias(event_type))
}

fn str_of<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    data.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn tool_of(data: &Value) -> Value {
    match data.get("tool_name") {
        Some(v) if common::truthy(v) => v.clone(),
        _ => or_default(data.get("tool"), "Tool"),
    }
}

/// A short stable identity of a tool call (the tool and its input): the permission request and the tool's own events agree on it, so
/// finishing exactly that call withdraws exactly that request.
pub fn call_key(tool: &str, input: Option<&Value>) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    let text = format!("{}\u{0}{}", tool, input.map(|i| i.to_string()).unwrap_or_default());
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", h)
}

fn put(m: &mut Map<String, Value>, key: &str, v: Option<String>) {
    if let Some(v) = v.filter(|v| !v.is_empty()) {
        m.insert(key.into(), Value::String(v));
    }
}

/// What every event of a hook says: which hook, the transcript, the permission mode, the folder.
fn base(hook: &str, data: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("claudeHook".into(), json!(hook));
    put(&mut m, "transcript", str_of(data, "transcript_path").map(|p| p.chars().take(400).collect()));
    put(&mut m, "permissionMode", str_of(data, "permission_mode").map(str::to_string));
    put(&mut m, "cwd", str_of(data, "cwd").map(|c| cc::decode_hex_escaped(c).chars().take(400).collect()));
    m
}

/// The task list entry a `TaskCreate` / `TaskUpdate` tool call stands for (see `ClaudeMeta`). The id a task is created with is made
/// from the tool-use id; once the tool answered, a rename gives it the id Claude Code chose.
fn task_of(tool: &str, input: Option<&Value>, tool_use_id: Option<&str>) -> Option<Value> {
    let input = input?.as_object()?;
    let text = |k: &str| input.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    match tool {
        "TaskCreate" => {
            let title = text("subject").or_else(|| text("description"))?;
            let id = text("id").map(str::to_string).or_else(|| tool_use_id.map(|t| format!("tmp-{}", t)))?;
            Some(json!({ "op": "create", "id": id, "title": title, "status": text("status").unwrap_or("pending") }))
        }
        "TaskUpdate" => {
            let id = text("taskId").or_else(|| text("task_id")).or_else(|| text("id"))?;
            Some(json!({ "op": "update", "id": id, "status": text("status")? }))
        }
        _ => None,
    }
}

/// `event_type` is the CLI argument (`start`, `tool`, ...); `data` is the stdin JSON (an empty object when absent).
pub fn classify(event_type: &str, data: &Value) -> Action {
    let model = || or_default(data.get("model"), DEFAULT_MODEL);
    let Some(hook) = hook_name(event_type, data) else { return Action::Ignore };
    // A subagent runs its own tools and says so (`agent_id`); its parent session already hears of it through SubagentStart and
    // SubagentStop, so the subagent's own events say nothing new.
    if str_of(data, "agent_id").is_some() && !matches!(hook, "SubagentStart" | "SubagentStop" | "PermissionRequest") {
        return Action::Ignore;
    }
    let mut m = base(hook, data);
    let cwd = str_of(data, "cwd").unwrap_or("");
    let workspace = cc::workspace_name(cwd);
    let tool_name = || str_of(data, "tool_name").or_else(|| str_of(data, "tool"));
    let input = data.get("tool_input");
    let tool_use_id = str_of(data, "tool_use_id");
    match hook {
        "UserPromptSubmit" => {
            let prompt = common::prompt_100(data.get("prompt"));
            let preview = str_of(data, "prompt").and_then(|p| cc::clipped(p, cc::PREVIEW_CHARS));
            put(&mut m, "prompt", Some(prompt));
            put(&mut m, "summary", Some(preview.map(|p| format!("Prompt: {}", p)).unwrap_or_else(|| cc::implicit_summary(hook, None, None, &workspace))));
            let transcript = m.get("transcript").and_then(Value::as_str).unwrap_or("").to_string();
            Action::Start { model: model(), data: m, transcript }
        }
        "SessionStart" => {
            let source = str_of(data, "source");
            put(&mut m, "source", source.map(str::to_string));
            put(&mut m, "summary", Some(cc::implicit_summary(hook, source, None, &workspace)));
            if source == Some("compact") {
                // compaction happens inside a turn: the session is not starting over
                m.insert("passive".into(), json!(true));
                return Action::Running { model: model(), data: m };
            }
            Action::Session { data: m }
        }
        "PreToolUse" => {
            let tool = tool_of(data);
            let name = tool.as_str().unwrap_or("Tool").to_string();
            let preview = cc::tool_input_preview(input);
            m.insert("tool".into(), tool);
            put(&mut m, "toolPreview", preview.clone());
            put(&mut m, "summary", Some(match &preview {
                Some(p) => format!("Running {}: {}", name, p),
                None => format!("Running {}", name),
            }));
            m.insert("corr".into(), json!(call_key(&name, input)));
            if let Some(id) = tool_use_id {
                m.insert("toolUseId".into(), json!(id));
                m.insert("dedupe".into(), json!(format!("PreToolUse|{}", id)));
            }
            if name == "Agent" {
                put(&mut m, "subagentHint", input.and_then(|i| i.get("description")).and_then(Value::as_str).map(str::to_string));
            }
            if let Some(task) = task_of(&name, input, tool_use_id) {
                m.insert("task".into(), task);
            }
            Action::Running { model: model(), data: m }
        }
        "PostToolUse" => {
            let tool = tool_of(data);
            let name = tool.as_str().unwrap_or("Tool").to_string();
            let summary = if name == "AskUserQuestion" {
                "Claude captured your answers.".to_string()
            } else {
                match cc::tool_response_preview(data.get("tool_response")) {
                    Some(p) => format!("{} finished: {}", name, p),
                    None => format!("{} finished.", name),
                }
            };
            m.insert("tool".into(), tool);
            put(&mut m, "summary", Some(summary));
            m.insert("corr".into(), json!(call_key(&name, input)));
            if let Some(id) = tool_use_id {
                m.insert("toolUseId".into(), json!(id));
                m.insert("dedupe".into(), json!(format!("PostToolUse|{}", id)));
                // the tool answered: the task it created has the id Claude chose
                if name == "TaskCreate" {
                    if let Some(real) = cc::real_task_id(data.get("tool_response")) {
                        m.insert("task".into(), json!({ "op": "rename", "id": format!("tmp-{}", id), "to": real }));
                    }
                }
            }
            Action::Running { model: model(), data: m }
        }
        "PostToolUseFailure" => {
            let error = str_of(data, "error").map(str::to_string);
            put(&mut m, "summary", Some(error.clone().unwrap_or_else(|| "Claude tool failed.".into())));
            if data.get("is_interrupt").and_then(Value::as_bool) == Some(true) {
                m.insert("isInterrupt".into(), json!(true));
                return Action::Stop { model: model(), data: m };
            }
            if let Some(t) = tool_name() {
                m.insert("tool".into(), json!(t));
                m.insert("corr".into(), json!(call_key(t, input)));
            }
            if let Some(id) = tool_use_id {
                m.insert("dedupe".into(), json!(format!("PostToolUseFailure|{}", id)));
            }
            Action::Running { model: model(), data: m }
        }
        "PermissionDenied" => {
            put(&mut m, "summary", Some(str_of(data, "error").map(str::to_string).unwrap_or_else(|| "Claude permission was denied.".into())));
            // the agent goes on with something else: this alone never starts a task
            m.insert("passive".into(), json!(true));
            Action::Running { model: model(), data: m }
        }
        "Notification" => {
            let msg = data.get("message").and_then(Value::as_str).unwrap_or("");
            // Claude Code says what kind of notification it is: a permission prompt or a question for the user need the user;
            // `idle_prompt` ("waiting for your input") comes after the turn is already over and must not look like an approval.
            let kind = str_of(data, "notification_type").unwrap_or("");
            let lower = msg.to_lowercase();
            let needs_user = !cc::is_idle_notification(Some(kind), str_of(data, "subtype"))
                && match kind {
                    "permission_prompt" | "elicitation_dialog" => true,
                    "" => lower.contains("permission") || lower.contains("approve") || lower.contains("allow"),
                    _ => false,
                };
            if needs_user {
                put(&mut m, "summary", cc::notification_preview(str_of(data, "title"), Some(msg)));
                Action::WaitingForInput { prompt: msg.to_string(), data: m }
            } else {
                Action::Ignore
            }
        }
        "Stop" | "StopFailure" => {
            let last = str_of(data, "last_assistant_message").and_then(|t| cc::clipped(t, 300));
            put(&mut m, "lastMessage", last.clone());
            if data.get("is_interrupt").and_then(Value::as_bool) == Some(true) {
                m.insert("isInterrupt".into(), json!(true));
            }
            if hook == "Stop" {
                put(&mut m, "summary", Some(last.unwrap_or_else(|| "Claude completed the turn.".into())));
                Action::Stop { model: model(), data: m }
            } else {
                let error = str_of(data, "error").or_else(|| str_of(data, "error_details")).map(str::to_string).unwrap_or_else(|| "Claude failed to finish the turn.".into());
                put(&mut m, "error", Some(error.chars().take(300).collect()));
                put(&mut m, "summary", Some(error.chars().take(300).collect()));
                Action::Failed { model: model(), data: m }
            }
        }
        "SubagentStart" | "SubagentStop" => {
            let kind = str_of(data, "agent_type");
            let start = hook == "SubagentStart";
            if let Some(id) = str_of(data, "agent_id") {
                m.insert("subagent".into(), json!({ "action": if start { "start" } else { "stop" }, "id": id, "type": kind }));
            }
            if start {
                put(&mut m, "summary", Some(kind.map(|k| format!("Started {} subagent.", k)).unwrap_or_else(|| "Started Claude subagent.".into())));
            } else {
                let last = str_of(data, "last_assistant_message").and_then(|t| cc::clipped(t, 300));
                put(&mut m, "lastMessage", last.clone());
                put(&mut m, "summary", Some(last.or_else(|| kind.map(|k| format!("Finished {} subagent.", k))).unwrap_or_else(|| "Finished Claude subagent.".into())));
                // a finished subagent is no reason to start a task for a session that has none
                m.insert("passive".into(), json!(true));
            }
            Action::Running { model: model(), data: m }
        }
        "PreCompact" => {
            put(&mut m, "summary", Some("Claude is compacting the conversation.".into()));
            Action::Running { model: model(), data: m }
        }
        "SessionEnd" => Action::End,
        // PermissionRequest has its own flow (`run_permission`)
        _ => Action::Ignore,
    }
}

/// The program Claude Code runs inside when that is not a terminal: the Claude desktop app (its sessions have no terminal at all) or
/// Conductor. `var` reads the environment. Checked before anything else because a terminal's variables leak into these.
pub fn host_label(var: &dyn Fn(&str) -> Option<String>) -> Option<(&'static str, &'static str)> {
    let bundle = var("__CFBundleIdentifier").map(|b| b.to_lowercase());
    if var("CLAUDE_CODE_ENTRYPOINT").as_deref() == Some("claude-desktop") || bundle.as_deref() == Some("com.anthropic.claudefordesktop") {
        return Some(("Claude app", "claude-desktop"));
    }
    let set = |k: &str| var(k).is_some_and(|v| !v.is_empty());
    if set("CONDUCTOR_SESSION_ID") || set("CONDUCTOR_WORKSPACE_ID") || bundle.as_deref() == Some("com.conductor.app") {
        return Some(("Conductor", ""));
    }
    None
}

fn post(session: &str, event: &str, model: Value, data: Option<Map<String, Value>>) {
    // A remote hook runs in the bridge's minimal environment: this process's folder, pid, tty and terminal are the bridge's, not Claude's
    let remote = is_remote();
    // Claude Code runs its hooks in the project folder: that tells the widget which project this session is
    let mut data = data.unwrap_or_default();
    if !remote && !data.contains_key("cwd") {
        if let Ok(dir) = std::env::current_dir() {
            data.insert("cwd".into(), Value::String(dir.to_string_lossy().into_owned()));
        }
    }
    // when the hook was started, so that a late event can be told from a new one
    data.entry("hookAt").or_insert_with(|| Value::from(hook_at()));
    // and which process (and terminal tab) it runs in, so a click in the widget can jump straight back to it
    if !remote && !data.contains_key("pid") {
        let pid = common::parent_pid_or_self();
        data.insert("pid".into(), Value::from(pid));
        if let Some(tty) = common::tty_of(pid) {
            data.insert("tty".into(), Value::String(tty));
        }
    }
    // and which pane/tab/window of which terminal (tmux pane, iTerm2 session, ...), for the exact jump
    if !remote && !data.contains_key("termEnv") {
        if let Some(env) = common::term_env_value(matches!(event, "task_started" | "session_started")) {
            data.insert("termEnv".into(), env);
        }
    }
    // a session of the Claude desktop app or of Conductor has no terminal
    if let Some((label, entrypoint)) = host_label(&|k| std::env::var(k).ok()) {
        data.entry("terminal").or_insert_with(|| json!(label));
        if !entrypoint.is_empty() {
            data.entry("entrypoint").or_insert_with(|| json!(entrypoint));
        }
    }
    common::post_event_quiet(&common::event_payload(AGENT, session, event, Some(model), None, Some(data)));
}

/// One session per Claude Code conversation (the hook JSON carries its `session_id`), so two terminals running Claude Code are
/// tracked independently: one finishing never closes the other's window. Without an id the old shared session is used.
pub fn session_for(data: &Value) -> String {
    let id: String = data
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect();
    if id.is_empty() {
        SESSION.to_string()
    } else {
        format!("claude-code-{}", id)
    }
}

/// Whether this hook runs for another machine's Claude Code (`WAITPLAY_REMOTE=1`, set by the bridge's `/remote/hook`). Its payload is
/// written by whoever holds the remote token: nothing in it may be opened as a path on this machine or start a helper process here.
fn is_remote() -> bool {
    waitplay_core::remote::is_remote_hook()
}

/// A remote payload reduced to what is only ever shown: the transcript path is dropped (it names a file on the other machine, and the
/// hook would otherwise read it here). `cwd` and the tool's `file_path` stay as display strings; nothing opens them (see [`file_reader`]).
pub fn strip_remote_paths(data: &mut Value) {
    if let Some(o) = data.as_object_mut() {
        o.remove("transcript_path");
        o.remove("transcript");
    }
}

/// The reader of the files a diff preview shows: the session's own folder for a local hook, nothing for a remote one.
fn file_reader<'a>(remote: bool, cwd: &'a str) -> Box<dyn Fn(&str) -> Option<String> + 'a> {
    if remote {
        Box::new(|_| None)
    } else {
        Box::new(local_file(cwd))
    }
}

/// The branch a session works on, for the row: where the hook runs. A remote session's folder is on the other machine.
fn with_branch(data: &mut Map<String, Value>, remote: bool) {
    if remote {
        return;
    }
    let cwd = data.get("cwd").and_then(Value::as_str).map(str::to_string).or_else(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned()));
    if let Some(branch) = cwd.and_then(|c| cc::git_branch(&c)) {
        data.insert("branch".into(), Value::String(branch.chars().take(80).collect()));
    }
}

/// A resumed session reads as its transcript does: the first prompt and the last answer.
fn with_transcript(data: &mut Map<String, Value>, remote: bool) {
    if remote {
        return;
    }
    let Some(path) = data.get("transcript").and_then(Value::as_str).map(str::to_string) else { return };
    if let Some(found) = claude_transcript::parse_session(std::path::Path::new(&path), 0) {
        put(data, "prompt", found.initial_prompt.map(|p| p.chars().take(100).collect()));
        put(data, "lastMessage", found.last_assistant);
    }
}

pub fn execute(action: Action, session: &str) {
    let remote = is_remote();
    match action {
        Action::Session { mut data } => {
            with_branch(&mut data, remote);
            if data.get("source").and_then(Value::as_str) == Some("resume") {
                with_transcript(&mut data, remote);
            }
            post(session, "session_started", Value::String(DEFAULT_MODEL.into()), Some(data));
        }
        Action::Start { model, mut data, transcript } => {
            let prompt_time = now_ms();
            signals::clear_dismissal(session);
            // the heartbeat is a detached local process that watches a local transcript for up to hours: never for a remote hook
            if !remote {
                start_heartbeat(session, prompt_time, &transcript);
            }
            // The companion window takes a moment to appear; start it before the (possibly slow) bridge call.
            if state::is_enabled() && !signals::is_prompt_dismissed(session) {
                common::spawn_app(&PopRequest {
                    session: session.into(),
                    terminal: None,
                    prompt_time: Some(prompt_time),
                    parent_pid: common::parent_pid_or_self(),
                });
            }
            with_branch(&mut data, remote);
            data.insert("model".into(), model.clone());
            data.insert("promptTime".into(), Value::from(prompt_time));
            post(session, "task_started", model, Some(data));
        }
        Action::Running { model, mut data } => {
            data.insert("model".into(), model.clone());
            post(session, "task_running", model, Some(data))
        }
        Action::Stop { model, mut data } => {
            stop_heartbeat(session);
            signals::clear_dismissal(session);
            // Claude Code that does not say what it answered: the transcript does (a local one)
            if !remote && !data.contains_key("lastMessage") {
                if let Some(path) = data.get("transcript").and_then(Value::as_str) {
                    if let Some(found) = claude_transcript::parse_session(std::path::Path::new(path), 0) {
                        put(&mut data, "lastMessage", found.last_assistant.map(|m| m.chars().take(300).collect()));
                    }
                }
            }
            data.insert("model".into(), model.clone());
            post(session, "task_completed", model, Some(data));
            signals::write_close_signal(session);
        }
        Action::Failed { model, mut data } => {
            stop_heartbeat(session);
            signals::clear_dismissal(session);
            data.insert("model".into(), model.clone());
            post(session, "task_failed", model, Some(data));
            signals::write_close_signal(session);
        }
        Action::WaitingForInput { prompt, mut data } => {
            data.insert("prompt".into(), Value::String(prompt));
            post(session, "waiting_for_input", Value::String(DEFAULT_MODEL.into()), Some(data))
        }
        Action::End => {
            stop_heartbeat(session);
            signals::clear_dismissal(session);
            post(session, "session_ended", Value::String(DEFAULT_MODEL.into()), Some(obj(vec![("claudeHook", json!("SessionEnd"))])));
        }
        Action::Ignore => {}
    }
}

/// Parses stdin text: an empty or malformed body is an empty object, anything that is not an object reads as empty too.
pub fn parse_stdin(input: &str) -> Value {
    if input.trim().is_empty() {
        return Value::Object(Map::new());
    }
    match serde_json::from_str::<Value>(input) {
        Ok(v @ Value::Object(_)) => v,
        _ => Value::Object(Map::new()),
    }
}

/// Reads all of stdin, giving up after `limit` (the old hook exited 0 after one second of silence).
pub fn read_stdin_with_timeout(limit: Duration) -> Option<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::stdin().lock().read_to_end(&mut buf);
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
    rx.recv_timeout(limit).ok()
}

// ── heartbeat ───────────────────────────────────────────────────────────────────────────────────────────────────────────
// Claude Code only runs a hook when a tool starts or ends, so a long answer or a long build is silent for minutes. A tiny
// detached helper started with the prompt says "still going" every few seconds until the turn ends, so the bridge's silence
// watchdog never calls a working agent finished. It stops on its own when the turn ends (Stop/SessionEnd remove its token file),
// when the user interrupts (the transcript gets "[Request interrupted by user"), or when the transcript has been silent for
// [`STALL_AFTER`] (a crashed agent), and never runs longer than [`MAX_BEAT`].

const BEAT_EVERY: Duration = Duration::from_secs(5);
const STALL_AFTER: Duration = Duration::from_secs(15 * 60);
const MAX_BEAT: Duration = Duration::from_secs(6 * 3600);
/// Without a transcript nothing can show the agent is alive, so the beat does not run for hours on a guess (as Codex's does not).
const MAX_BEAT_BLIND: Duration = Duration::from_secs(30 * 60);

fn beat_file(session: &str) -> std::path::PathBuf {
    waitplay_core::paths::signal_dir().join(format!(".waitplay-beat-{}.txt", signals::signal_file_id(session)))
}

fn start_heartbeat(session: &str, token: i64, transcript: &str) {
    let dir = waitplay_core::paths::ensure_signal_dir();
    let _ = dir; // the helper's token file lives next to the other signal files
    let _ = waitplay_core::paths::write_atomic(&beat_file(session), token.to_string().as_bytes());
    let Ok(exe) = std::env::current_exe() else { return };
    let offset = if transcript.is_empty() { 0 } else { std::fs::metadata(transcript).map(|m| m.len()).unwrap_or(0) };
    let args = vec![
        "claude-code".to_string(),
        "beat".to_string(),
        format!("--session={}", session),
        format!("--token={}", token),
        format!("--offset={}", offset),
        format!("--transcript={}", transcript),
    ];
    let _ = waitplay_core::process::spawn_detached(&exe, &args);
}

fn stop_heartbeat(session: &str) {
    let _ = std::fs::remove_file(beat_file(session));
}

/// Did the user interrupt this turn? Looks only at what the transcript gained since the prompt (`offset`).
pub fn interrupted_since(transcript: &std::path::Path, offset: u64) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(transcript) else { return false };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return false };
    if len <= offset {
        return false;
    }
    let from = offset.max(len.saturating_sub(256 * 1024));
    if f.seek(SeekFrom::Start(from)).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    let _ = f.take(256 * 1024).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).lines().any(|line| line.contains(INTERRUPT_MARK) && serde_json::from_str::<Value>(line).is_ok_and(|v| is_interrupt_entry(&v)))
}

const INTERRUPT_MARK: &str = "[Request interrupted by user";

/// The entry Claude Code writes when the user interrupts: a user message whose own text starts with the mark. The same words inside a
/// tool's output (the agent reading this very file) are not an interruption.
fn is_interrupt_entry(entry: &Value) -> bool {
    if entry.get("type").and_then(Value::as_str) != Some("user") {
        return false;
    }
    match entry.pointer("/message/content") {
        Some(Value::String(s)) => s.starts_with(INTERRUPT_MARK),
        Some(Value::Array(parts)) => parts.iter().any(|p| p.get("type").and_then(Value::as_str) == Some("text") && p.get("text").and_then(Value::as_str).is_some_and(|t| t.starts_with(INTERRUPT_MARK))),
        _ => false,
    }
}

/// `waitplay-hook claude-code beat --session=ID --token=T [--offset=N] [--transcript=PATH]`
pub fn run_beat(args: &[String]) {
    let arg = |k: &str| args.iter().find_map(|a| a.strip_prefix(&format!("--{}=", k))).map(str::to_string);
    let (Some(session), Some(token)) = (arg("session"), arg("token")) else { return };
    let transcript = arg("transcript").filter(|t| !t.is_empty()).map(std::path::PathBuf::from);
    let offset: u64 = arg("offset").and_then(|o| o.parse().ok()).unwrap_or(0);
    let file = beat_file(&session);
    let began = std::time::Instant::now();
    let mut last_len = transcript.as_ref().and_then(|t| std::fs::metadata(t).ok()).map(|m| m.len()).unwrap_or(0);
    let mut last_activity = began;
    let limit = if transcript.is_some() { MAX_BEAT } else { MAX_BEAT_BLIND };
    while began.elapsed() < limit {
        std::thread::sleep(BEAT_EVERY);
        // a newer prompt, a stop, or the end of the session replaces or removes the token: this turn is over
        if std::fs::read_to_string(&file).map(|t| t.trim() != token).unwrap_or(true) {
            return;
        }
        if let Some(t) = &transcript {
            if let Ok(m) = std::fs::metadata(t) {
                if m.len() != last_len {
                    last_len = m.len();
                    last_activity = std::time::Instant::now();
                }
            }
            if interrupted_since(t, offset) {
                let _ = std::fs::remove_file(&file);
                post(&session, "task_completed", Value::String(DEFAULT_MODEL.into()), Some(obj(vec![("claudeHook", json!("Stop")), ("isInterrupt", json!(true)), ("summary", json!("Interrupted."))])));
                signals::write_close_signal(&session);
                return;
            }
            if last_activity.elapsed() > STALL_AFTER {
                return;
            }
        }
        common::post_event_quiet(&common::event_payload(AGENT, &session, "heartbeat", None, None, None));
    }
}

// ── approve from the widget ─────────────────────────────────────────────
// Claude Code runs the `PermissionRequest` hook when it is about to ask the user. If this hook prints a decision, Claude uses it and
// does not ask; if it prints nothing, Claude asks as usual. So: post the request to the bridge, wait for the widget's answer, and
// fall through (print nothing) whenever there is no widget listening, the bridge is down, the user chose "ask in the terminal", or
// nobody answered in time. Waiting costs the user nothing they would not have paid anyway, and it never lasts longer than WAIT.
// If the user answers in the terminal instead, Claude Code ends this hook (the bridge notices that it stopped polling and takes the
// card down) or goes on with the tool (the tool's own events take the card down).

const PERMISSION_WAIT: Duration = Duration::from_secs(300);
const PERMISSION_POLL: Duration = Duration::from_millis(250);

/// What the agent wants to do, in a few words for the widget: the shell command, the file, the address, the plan, the question.
pub fn summarize_tool(tool: &str, input: &Value) -> String {
    let str_of = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_string);
    let text = match tool {
        "Bash" => str_of("command"),
        "Edit" | "Write" | "MultiEdit" | "Read" | "NotebookEdit" => str_of("file_path").or_else(|| str_of("notebook_path")),
        "WebFetch" => str_of("url"),
        "WebSearch" => str_of("query"),
        "Glob" | "Grep" => str_of("pattern"),
        "ExitPlanMode" => str_of("plan"),
        "AskUserQuestion" => input.get("questions").and_then(Value::as_array).and_then(|q| q.first()).and_then(|q| q.get("question")).and_then(Value::as_str).map(str::to_string),
        _ => None,
    };
    let text = text.unwrap_or_else(|| if input.is_null() || input.as_object().is_some_and(|o| o.is_empty()) { String::new() } else { input.to_string() });
    text.chars().take(300).collect()
}

const MAX_QUESTIONS: usize = 4;
const MAX_QUESTION_OPTIONS: usize = 6;
const MAX_OPTION_CHARS: usize = 80;

/// The questions of Claude Code's `AskUserQuestion` when the island can show them whole: up to four questions, each with a few short
/// options, single or multiple choice. Anything else (a fifth question, a long label, a question without options) is left to the terminal.
pub fn island_question(tool: &str, input: &Value) -> Option<cc::QuestionPrompt> {
    let prompt = cc::question_prompt(Some(tool), Some(input))?;
    // a question that was dropped for having no options would silently vanish from the island: leave the whole thing to the terminal
    let asked = input.get("questions").and_then(Value::as_array).map_or(0, Vec::len);
    let fits = prompt.questions.len() == asked
        && asked <= MAX_QUESTIONS
        && prompt.questions.iter().all(|q| {
            !q.question.trim().is_empty() && q.options.len() <= MAX_QUESTION_OPTIONS && q.options.iter().all(|o| !o.label.trim().is_empty() && o.label.chars().count() <= MAX_OPTION_CHARS)
        });
    fits.then_some(prompt)
}

/// The line Claude Code reads on stdout for an answer; `None` for "ask in the terminal" and anything unknown. Allowing a question
/// needs the answer to every question: Claude Code takes the answers as the tool's own input, keyed by the question text. Allowing a
/// plain request may carry one of Claude's own suggested rules back (`updatedPermissions`).
pub fn decision_output(tool: &str, input: &Value, decision: &str, choice: &Choice, suggestions: &[cc::PermissionUpdate]) -> Option<String> {
    let decision = match decision {
        "allow" if tool == "AskUserQuestion" => {
            let prompt = island_question(tool, input)?;
            let mut answers: Vec<(String, String)> = Vec::new();
            for q in &prompt.questions {
                let given = choice.answers.iter().find(|(text, _)| *text == q.question).map(|(_, a)| a.clone()).or_else(|| (prompt.questions.len() == 1).then(|| choice.answer.clone()).flatten());
                match given.filter(|a| !a.trim().is_empty()) {
                    Some(a) => answers.push((q.question.clone(), a)),
                    None => return None,
                }
            }
            cc::Decision::Allow { updated_input: Some(cc::merged_question_input(Some(input), &answers)), updated_permissions: Vec::new() }
        }
        "allow" => {
            let updates = match choice.grant.as_deref() {
                _ if !can_grant(tool) => Vec::new(),
                Some("always") => vec![always_update(tool, suggestions).0],
                Some("bypass") => bypass_updates(tool),
                _ => choice.suggestion.and_then(|i| suggestions.get(i)).map(|r| vec![r.raw.clone()]).unwrap_or_default(),
            };
            cc::Decision::Allow { updated_input: None, updated_permissions: updates }
        }
        "deny" if tool == "ExitPlanMode" => cc::Decision::Deny { message: Some("The plan is not approved yet. Stay in plan mode; the user will say what to change.".into()), interrupt: choice.interrupt },
        "deny" => cc::Decision::Deny { message: Some("Denied from Vibe Play.".into()), interrupt: choice.interrupt },
        _ => return None,
    };
    Some(cc::permission_output(&decision))
}

/// What the notch says while the agent waits for the user.
pub fn waiting_prompt(tool: &str) -> String {
    match tool {
        "AskUserQuestion" => "Claude has a question for you".to_string(),
        "ExitPlanMode" => "Claude wants your approval of its plan".to_string(),
        _ => format!("Claude needs your permission to use {}", tool),
    }
}

fn choice_of(d: &PermissionDecision) -> Choice {
    Choice { answer: d.answer.clone(), answers: d.answers.clone(), suggestion: d.suggestion, grant: d.grant.clone(), interrupt: d.interrupt }
}

/// Tools an allowance can be widened for: not a question to answer, and not the plan (approving one plan is not approving the next).
fn can_grant(tool: &str) -> bool {
    !matches!(tool, "AskUserQuestion" | "ExitPlanMode")
}

/// What "Always allow" sends Claude: its own first proposal that adds an allow rule (it knows the right scope, `Bash(npm test:*)` in this
/// project), else a rule for the whole tool for this session, as Open Island does. With the words of its button and, when it is one of
/// the proposals, its index.
pub fn always_update(tool: &str, suggestions: &[cc::PermissionUpdate]) -> (Value, String, Option<usize>) {
    let adds_allow = |s: &cc::PermissionUpdate| s.raw.get("type").and_then(Value::as_str) == Some("addRules") && s.raw.get("behavior").and_then(Value::as_str) == Some("allow");
    match suggestions.iter().enumerate().find(|(_, s)| adds_allow(s)) {
        Some((i, s)) => (s.raw.clone(), s.label.clone(), Some(i)),
        None => (tool_rule(tool), format!("Yes, always allow {} for this session", tool), None),
    }
}

fn tool_rule(tool: &str) -> Value {
    json!({ "type": "addRules", "rules": [{ "toolName": tool }], "behavior": "allow", "destination": "session" })
}

/// What "Bypass" sends Claude: the session's permission mode becomes `bypassPermissions` (Claude Code honours that only when the session
/// was started with bypass available) and, so that it is never worth less than "always allow", the tool is allowed for the session.
pub fn bypass_updates(tool: &str) -> Vec<Value> {
    vec![json!({ "type": "setMode", "mode": "bypassPermissions", "destination": "session" }), tool_rule(tool)]
}

/// A file's text, for the diff of an edit: relative paths are the session's folder's. Not a big file, not a binary one.
fn local_file(cwd: &str) -> impl Fn(&str) -> Option<String> + '_ {
    move |p| {
        let path = std::path::Path::new(p);
        let full = if path.is_absolute() { path.to_path_buf() } else { std::path::Path::new(cwd).join(path) };
        let meta = std::fs::metadata(&full).ok()?;
        if !meta.is_file() || meta.len() > 1_048_576 {
            return None;
        }
        std::fs::read_to_string(full).ok()
    }
}

/// What a plain permission offers beyond allow and deny: the picture of the call, and "always" and "bypass" (not while Claude is
/// planning, where leaving the mode is not the user's to give away from a button).
pub fn add_offers(body: &mut Value, tool: &str, suggestions: &[cc::PermissionUpdate], mode: &str, preview: Option<Value>) {
    if let Some(p) = preview {
        body["preview"] = p;
    }
    if !can_grant(tool) {
        return;
    }
    let (_, label, suggestion) = always_update(tool, suggestions);
    let mut grants = vec![json!({ "id": "always", "label": label, "suggestion": suggestion })];
    if mode != "plan" {
        grants.push(json!({ "id": "bypass", "label": "Allow, and stop asking for the rest of this session" }));
    }
    body["grants"] = Value::Array(grants);
}

/// The body of `POST /permissions` for a request: what the card shows and what the answer can be.
fn request_body(session: &str, tool: &str, input: &Value, summary: &str, prompt: Option<&cc::QuestionPrompt>, suggestions: &[cc::PermissionUpdate]) -> Value {
    let mut body = json!({ "sessionId": session, "agent": AGENT, "tool": tool, "summary": summary, "corr": call_key(tool, Some(input)) });
    if let Some(p) = prompt {
        body["kind"] = Value::String("question".into());
        let questions: Vec<Value> = p
            .questions
            .iter()
            .map(|q| json!({ "question": q.question, "header": q.header, "multiSelect": q.multi_select, "options": q.options.iter().map(|o| json!({ "label": o.label, "description": o.description })).collect::<Vec<_>>() }))
            .collect();
        body["questions"] = Value::Array(questions);
        // the old single-question shape, for a bridge or a widget that has not learned the structured one
        if let [q] = p.questions.as_slice() {
            if !q.multi_select {
                body["question"] = Value::String(q.question.clone());
                body["options"] = json!(q.options.iter().map(|o| o.label.clone()).collect::<Vec<_>>());
            }
        }
    } else if !suggestions.is_empty() {
        body["suggestions"] = json!(suggestions.iter().map(|s| s.label.clone()).collect::<Vec<_>>());
    }
    body
}

fn run_permission(data: &Value) {
    if !state::is_enabled() {
        return;
    }
    let session = session_for(data);
    let tool = data.get("tool_name").and_then(Value::as_str).unwrap_or("Tool").to_string();
    let input = data.get("tool_input").cloned().unwrap_or(Value::Null);
    let prompt = island_question(&tool, &input);
    if tool == "AskUserQuestion" && prompt.is_none() {
        return; // more than the island can show: Claude asks in the terminal
    }
    let suggestions = cc::PermissionUpdate::parse_list(data.get("permission_suggestions"));
    let summary = summarize_tool(&tool, &input);
    let client = waitplay_core::BridgeClient::new();
    let mut body = request_body(&session, &tool, &input, &summary, prompt.as_ref(), &suggestions);
    if prompt.is_none() {
        let cwd = data.get("cwd").and_then(Value::as_str).unwrap_or("");
        let mode = data.get("permission_mode").and_then(Value::as_str).unwrap_or("");
        add_offers(&mut body, &tool, &suggestions, mode, waitplay_core::island_model::preview::tool_preview(&tool, &input, &*file_reader(is_remote(), cwd)));
    }
    // a short probe first: a bridge that is not running must not stall Claude Code
    let port = waitplay_core::paths::bridge_port();
    if std::net::TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(150)).is_err() {
        return;
    }
    let Ok((id, listening)) = client.create_permission(&body) else { return };
    if !listening {
        return; // no widget is asking for requests: Claude shows its own prompt at once
    }
    // the agent is now waiting for the user: say so (the sound, the notch's "needs you")
    let mut waiting = base("PermissionRequest", data);
    waiting.insert("prompt".into(), Value::String(waiting_prompt(&tool)));
    waiting.insert("summary".into(), Value::String(cc::permission_request_title(Some(&tool))));
    post(&session, "waiting_for_input", Value::String(DEFAULT_MODEL.into()), Some(waiting));
    let began = std::time::Instant::now();
    while began.elapsed() < PERMISSION_WAIT {
        match client.permission_decision(&id) {
            Some(d) if d.decision == "pending" => std::thread::sleep(PERMISSION_POLL),
            Some(d) => {
                if let Some(out) = decision_output(&tool, &input, &d.decision, &choice_of(&d), &suggestions) {
                    println!("{}", out);
                    // the agent goes on: the notch should say "working" again right away
                    let mut running = Map::new();
                    running.insert("tool".into(), Value::String(tool.clone()));
                    running.insert("corr".into(), Value::String(call_key(&tool, Some(&input))));
                    running.insert("claudeHook".into(), json!("PermissionRequest"));
                    running.insert("summary".into(), Value::String(match (d.decision.as_str(), tool.as_str()) {
                        ("allow", "AskUserQuestion") => "Claude's questions were answered.".to_string(),
                        ("allow", _) => format!("Permission approved for {}.", tool),
                        _ => "Permission denied in Vibe Play.".to_string(),
                    }));
                    post(&session, "task_running", Value::String(DEFAULT_MODEL.into()), Some(running));
                }
                return;
            }
            None => return,
        }
    }
}

pub fn run(args: &[String]) {
    // when Claude Code asked for this hook, before anything is read or sent
    hook_at();
    if args.first().map(String::as_str) == Some("beat") {
        return run_beat(&args[1..]);
    }
    let event_type = args.first().map(String::as_str).unwrap_or("unknown");
    let Some(input) = read_stdin_with_timeout(Duration::from_millis(1000)) else { return };
    let mut data = parse_stdin(&input);
    if is_remote() {
        strip_remote_paths(&mut data);
    }
    if hook_name(event_type, &data) == Some("PermissionRequest") && event_type != "start" {
        return run_permission(&data);
    }
    execute(classify(event_type, &data), &session_for(&data));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn c(arg: &str, data: Value) -> Action {
        classify(arg, &data)
    }

    const MODEL: &str = "";

    fn data_of(a: &Action) -> &Map<String, Value> {
        match a {
            Action::Session { data } | Action::Start { data, .. } | Action::Running { data, .. } | Action::Stop { data, .. } | Action::Failed { data, .. } | Action::WaitingForInput { data, .. } => data,
            other => panic!("no data in {:?}", other),
        }
    }

    #[test]
    fn the_request_is_summarized_and_the_answer_is_what_claude_reads() {
        assert_eq!(summarize_tool("Bash", &json!({"command": "rm -rf build", "description": "x"})), "rm -rf build");
        assert_eq!(summarize_tool("Edit", &json!({"file_path": "/a/b.rs", "old_string": "x"})), "/a/b.rs");
        assert_eq!(summarize_tool("Other", &json!({"k": 1})), r#"{"k":1}"#);
        assert_eq!(summarize_tool("Bash", &Value::Null), "");
        assert_eq!(summarize_tool("Bash", &json!({"command": "x".repeat(500)})).chars().count(), 300);
        let none = Choice::default();
        let allow: Value = serde_json::from_str(&decision_output("Bash", &Value::Null, "allow", &none, &[]).unwrap()).unwrap();
        assert_eq!(allow["hookSpecificOutput"]["decision"]["behavior"], "allow");
        assert_eq!(allow["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
        assert_eq!((allow["continue"].clone(), allow["suppressOutput"].clone()), (json!(true), json!(true)));
        let deny: Value = serde_json::from_str(&decision_output("Bash", &Value::Null, "deny", &none, &[]).unwrap()).unwrap();
        assert_eq!(deny["hookSpecificOutput"]["decision"], json!({"behavior": "deny", "message": "Denied from Vibe Play."}));
        assert!(decision_output("Bash", &Value::Null, "ask", &none, &[]).is_none() && decision_output("Bash", &Value::Null, "gone", &none, &[]).is_none());
        // "deny and stop"
        let stop: Value = serde_json::from_str(&decision_output("Bash", &Value::Null, "deny", &Choice { interrupt: true, ..Default::default() }, &[]).unwrap()).unwrap();
        assert_eq!(stop["hookSpecificOutput"]["decision"]["interrupt"], true);
    }

    #[test]
    fn an_always_allow_rule_goes_back_to_claude_unchanged() {
        let rule = json!({"type": "addRules", "destination": "session", "behavior": "allow", "rules": [{"toolName": "Bash", "ruleContent": "npm test:*"}]});
        let mode = json!({"type": "setMode", "destination": "session", "mode": "acceptEdits"});
        let list = cc::PermissionUpdate::parse_list(Some(&json!([rule, mode, {"type": "bogus"}])));
        assert_eq!(list.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), ["Yes, allow running npm test:*/ for this session", "Yes, manually approve edits"]);
        assert_eq!(list.len(), 2, "what is not a valid update is not offered");
        let out = |i: usize| -> Value { serde_json::from_str(&decision_output("Bash", &json!({"command": "npm test"}), "allow", &Choice { suggestion: Some(i), ..Default::default() }, &list).unwrap()).unwrap() };
        assert_eq!(out(0)["hookSpecificOutput"]["decision"]["updatedPermissions"], json!([rule]));
        assert_eq!(out(1)["hookSpecificOutput"]["decision"]["updatedPermissions"], json!([mode]));
        assert!(out(9)["hookSpecificOutput"]["decision"].get("updatedPermissions").is_none(), "a suggestion that does not exist is no rule");
        let body = request_body("s", "Bash", &json!({"command": "npm test"}), "npm test", None, &list);
        assert_eq!(body["suggestions"].as_array().unwrap().len(), 2);
        assert_eq!(body["corr"], json!(call_key("Bash", Some(&json!({"command": "npm test"})))));
    }

    fn output(tool: &str, input: &Value, decision: &str, choice: Choice, list: &[cc::PermissionUpdate]) -> Value {
        serde_json::from_str(&decision_output(tool, input, decision, &choice, list).unwrap()).unwrap()
    }

    #[test]
    fn always_allow_prefers_claudes_own_rule_and_falls_back_to_the_whole_tool_for_the_session() {
        let proposed = json!({"type": "addRules", "destination": "localSettings", "behavior": "allow", "rules": [{"toolName": "Bash", "ruleContent": "npm test"}]});
        let mode = json!({"type": "setMode", "destination": "session", "mode": "acceptEdits"});
        let list = cc::PermissionUpdate::parse_list(Some(&json!([mode, proposed])));
        let always = Choice { grant: Some("always".into()), ..Default::default() };
        // Claude's own proposal that adds an allow rule (not the mode change before it) goes back unchanged
        let out = output("Bash", &json!({"command": "npm test"}), "allow", always.clone(), &list);
        assert_eq!(out["hookSpecificOutput"]["decision"], json!({"behavior": "allow", "updatedPermissions": [proposed]}));
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
        // nothing proposed: the whole tool, for this session
        let out = output("Edit", &json!({"file_path": "/a"}), "allow", always.clone(), &[]);
        assert_eq!(out["hookSpecificOutput"]["decision"]["updatedPermissions"], json!([{"type": "addRules", "rules": [{"toolName": "Edit"}], "behavior": "allow", "destination": "session"}]));
        // what is sent is what Claude Code's own update shapes allow
        assert!(cc::PermissionUpdate::parse(&always_update("Edit", &[]).0).is_some());
        // a question or a plan is never widened
        let plan = output("ExitPlanMode", &json!({"plan": "x"}), "allow", always, &[]);
        assert!(plan["hookSpecificOutput"]["decision"].get("updatedPermissions").is_none());
    }

    #[test]
    fn bypass_switches_the_session_to_bypass_permissions_and_allows_the_tool() {
        let out = output("Bash", &json!({"command": "ls"}), "allow", Choice { grant: Some("bypass".into()), ..Default::default() }, &[]);
        let d = &out["hookSpecificOutput"]["decision"];
        assert_eq!(d["behavior"], "allow");
        assert_eq!(d["updatedPermissions"][0], json!({"type": "setMode", "mode": "bypassPermissions", "destination": "session"}));
        assert_eq!(d["updatedPermissions"][1]["rules"], json!([{"toolName": "Bash"}]));
        assert!(bypass_updates("Bash").iter().all(|u| cc::PermissionUpdate::parse(u).is_some()));
        // allow once is plain, deny carries no update and may stop Claude
        let once = output("Bash", &json!({"command": "ls"}), "allow", Choice::default(), &[]);
        assert_eq!(once["hookSpecificOutput"]["decision"], json!({"behavior": "allow"}));
        let deny = output("Bash", &json!({"command": "ls"}), "deny", Choice { grant: Some("bypass".into()), ..Default::default() }, &[]);
        assert_eq!(deny["hookSpecificOutput"]["decision"], json!({"behavior": "deny", "message": "Denied from Vibe Play."}));
        let stop = output("Bash", &json!({"command": "ls"}), "deny", Choice { interrupt: true, ..Default::default() }, &[]);
        assert_eq!(stop["hookSpecificOutput"]["decision"], json!({"behavior": "deny", "message": "Denied from Vibe Play.", "interrupt": true}));
    }

    #[test]
    fn a_permission_offers_the_buttons_claude_can_honour_and_the_picture_of_the_call() {
        let list = cc::PermissionUpdate::parse_list(Some(&json!([{"type": "addRules", "destination": "session", "behavior": "allow", "rules": [{"toolName": "Bash", "ruleContent": "npm test:*"}]}])));
        let input = json!({"command": "npm test", "description": "Run the tests"});
        let mut body = request_body("s", "Bash", &input, "npm test", None, &list);
        add_offers(&mut body, "Bash", &list, "default", waitplay_core::island_model::preview::tool_preview("Bash", &input, &|_| None));
        assert_eq!(body["preview"], json!({"kind": "command", "command": "npm test", "description": "Run the tests"}));
        assert_eq!(body["grants"][0], json!({"id": "always", "label": list[0].label, "suggestion": 0}));
        assert_eq!(body["grants"][1]["id"], "bypass");
        // planning: the mode is not given away from a button
        let mut planning = request_body("s", "Bash", &input, "npm test", None, &[]);
        add_offers(&mut planning, "Bash", &[], "plan", None);
        assert_eq!(planning["grants"].as_array().unwrap().len(), 1);
        assert!(planning.get("preview").is_none());
        // a plan or a question has no grants
        let mut plan = request_body("s", "ExitPlanMode", &json!({"plan": "p"}), "p", None, &[]);
        add_offers(&mut plan, "ExitPlanMode", &[], "plan", waitplay_core::island_model::preview::tool_preview("ExitPlanMode", &json!({"plan": "p"}), &|_| None));
        assert!(plan.get("grants").is_none());
        assert_eq!(plan["preview"]["kind"], "plan");
    }

    #[test]
    fn the_diff_of_an_edit_is_read_from_the_file_on_disk() {
        let dir = std::env::temp_dir().join(format!("wp-diff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let read = local_file(dir.to_str().unwrap());
        // a relative path is the session's folder's
        let v = waitplay_core::island_model::preview::tool_preview("Edit", &json!({"file_path": "a.txt", "old_string": "two", "new_string": "2"}), &read).unwrap();
        assert_eq!(v["files"][0]["lines"][0], json!({"t": "-", "n": 2, "s": "two"}));
        assert!(read("missing.txt").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn ask_input() -> Value {
        json!({ "questions": [{ "question": "Which database?", "header": "DB", "multiSelect": false, "options": [{ "label": "Postgres", "description": "relational" }, { "label": "SQLite", "description": "embedded" }] }] })
    }

    fn many_input() -> Value {
        json!({ "questions": [
            { "question": "Which database?", "header": "DB", "multiSelect": false, "options": [{ "label": "Postgres" }, { "label": "SQLite" }] },
            { "question": "Which extras?", "header": "Extras", "multiSelect": true, "options": [{ "label": "Auth" }, { "label": "Logs" }] },
        ] })
    }

    #[test]
    fn questions_the_island_can_show_whole_are_offered_and_nothing_else_is() {
        let q = island_question("AskUserQuestion", &ask_input()).unwrap();
        assert_eq!(q.questions.len(), 1);
        assert_eq!(q.questions[0].options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Postgres", "SQLite"]);
        assert_eq!(summarize_tool("AskUserQuestion", &ask_input()), "Which database?");
        assert!(island_question("Bash", &ask_input()).is_none());
        let both = island_question("AskUserQuestion", &many_input()).unwrap();
        assert_eq!((both.questions.len(), both.questions[1].multi_select), (2, true), "several questions and several answers are shown too");
        let mut five = ask_input();
        let first = five["questions"][0].clone();
        for i in 0..4 {
            let mut q = first.clone();
            q["question"] = json!(format!("q{}", i));
            five["questions"].as_array_mut().unwrap().push(q);
        }
        assert!(island_question("AskUserQuestion", &five).is_none(), "Claude asks at most four; more is not ours to show");
        let mut long = ask_input();
        long["questions"][0]["options"][0]["label"] = json!("x".repeat(81));
        assert!(island_question("AskUserQuestion", &long).is_none());
        let mut many = ask_input();
        many["questions"][0]["options"] = json!((0..7).map(|i| json!({"label": format!("o{}", i)})).collect::<Vec<_>>());
        assert!(island_question("AskUserQuestion", &many).is_none());
        // a question with no options would vanish from the card: the whole request stays in the terminal
        let mut hollow = many_input();
        hollow["questions"][1]["options"] = json!([]);
        assert!(island_question("AskUserQuestion", &hollow).is_none());
        assert!(island_question("AskUserQuestion", &json!({ "questions": [{ "question": "?", "options": [] }] })).is_none());
        assert!(island_question("AskUserQuestion", &json!({})).is_none());
    }

    #[test]
    fn the_question_request_carries_the_structured_questions_and_the_old_single_shape() {
        let p = island_question("AskUserQuestion", &ask_input()).unwrap();
        let body = request_body("s", "AskUserQuestion", &ask_input(), "Which database?", Some(&p), &[]);
        assert_eq!(body["kind"], "question");
        assert_eq!(body["question"], "Which database?");
        assert_eq!(body["options"], json!(["Postgres", "SQLite"]));
        assert_eq!(body["questions"][0]["options"][0], json!({"label": "Postgres", "description": "relational"}));
        let many = island_question("AskUserQuestion", &many_input()).unwrap();
        let body = request_body("s", "AskUserQuestion", &many_input(), "x", Some(&many), &[]);
        assert!(body.get("question").is_none() && body.get("options").is_none());
        assert_eq!(body["questions"][1]["multiSelect"], true);
    }

    #[test]
    fn the_answers_go_back_to_claude_as_the_answers_to_its_questions() {
        let one = |answer: Option<&str>| Choice { answer: answer.map(str::to_string), ..Default::default() };
        let out: Value = serde_json::from_str(&decision_output("AskUserQuestion", &ask_input(), "allow", &one(Some("SQLite")), &[]).unwrap()).unwrap();
        let decision = &out["hookSpecificOutput"]["decision"];
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
        assert_eq!(decision["behavior"], "allow");
        assert_eq!(decision["updatedInput"]["answers"], json!({ "Which database?": "SQLite" }));
        assert_eq!(decision["updatedInput"]["questions"], ask_input()["questions"], "the question itself is kept");
        assert!(decision_output("AskUserQuestion", &ask_input(), "allow", &one(None), &[]).is_none(), "no answer: the terminal asks");
        assert!(decision_output("AskUserQuestion", &ask_input(), "ask", &one(Some("SQLite")), &[]).is_none());
        // several questions: every one needs its answer, a multiple choice joins its labels, free text is Claude's "Other"
        let answers = |pairs: &[(&str, &str)]| Choice { answers: pairs.iter().map(|(q, a)| (q.to_string(), a.to_string())).collect(), ..Default::default() };
        let full = decision_output("AskUserQuestion", &many_input(), "allow", &answers(&[("Which database?", "my own"), ("Which extras?", "Auth, Logs")]), &[]).unwrap();
        let full: Value = serde_json::from_str(&full).unwrap();
        assert_eq!(full["hookSpecificOutput"]["decision"]["updatedInput"]["answers"], json!({"Which database?": "my own", "Which extras?": "Auth, Logs"}));
        assert!(decision_output("AskUserQuestion", &many_input(), "allow", &answers(&[("Which database?", "x")]), &[]).is_none(), "one answer is not enough for two questions");
        assert!(decision_output("AskUserQuestion", &many_input(), "allow", &one(Some("SQLite")), &[]).is_none(), "the single-answer shortcut is for one question only");
        let denied: Value = serde_json::from_str(&decision_output("AskUserQuestion", &ask_input(), "deny", &one(None), &[]).unwrap()).unwrap();
        assert_eq!(denied["hookSpecificOutput"]["decision"]["behavior"], "deny");
    }

    #[test]
    fn a_plan_is_approved_or_kept_in_planning() {
        let input = json!({ "plan": "1. do it" });
        let none = Choice::default();
        assert_eq!(summarize_tool("ExitPlanMode", &input), "1. do it");
        let ok: Value = serde_json::from_str(&decision_output("ExitPlanMode", &input, "allow", &none, &[]).unwrap()).unwrap();
        assert_eq!(ok["hookSpecificOutput"]["decision"], json!({ "behavior": "allow" }));
        let no: Value = serde_json::from_str(&decision_output("ExitPlanMode", &input, "deny", &none, &[]).unwrap()).unwrap();
        assert_eq!(no["hookSpecificOutput"]["decision"]["behavior"], "deny");
        assert!(no["hookSpecificOutput"]["decision"]["message"].as_str().unwrap().contains("plan"));
        assert_eq!(waiting_prompt("ExitPlanMode"), "Claude wants your approval of its plan");
        assert_eq!(waiting_prompt("AskUserQuestion"), "Claude has a question for you");
        assert_eq!(waiting_prompt("Bash"), "Claude needs your permission to use Bash");
    }

    #[test]
    fn start_from_hook_json_and_from_arg() {
        let long = "x".repeat(150);
        let a = c("start", json!({"hook_event_name": "UserPromptSubmit", "prompt": long, "model": "opus", "permission_mode": "plan", "cwd": "/work/app"}));
        match &a {
            Action::Start { model, data, transcript } => {
                assert_eq!(model, &json!("opus"));
                assert_eq!(transcript, "");
                assert_eq!(data["prompt"], json!("x".repeat(100)), "the first 100 characters, as ever");
                assert_eq!(data["claudeHook"], "UserPromptSubmit");
                assert_eq!(data["permissionMode"], "plan");
                assert_eq!(data["cwd"], "/work/app");
                assert!(data["summary"].as_str().unwrap().starts_with("Prompt: xxx") && data["summary"].as_str().unwrap().chars().count() <= 8 + cc::PREVIEW_CHARS);
            }
            other => panic!("{:?}", other),
        }
        // the CLI argument alone is enough
        let b = c("start", json!({}));
        assert!(matches!(&b, Action::Start { model, .. } if model == &json!(MODEL)));
        assert_eq!(data_of(&b)["summary"], "Claude received a new prompt in Workspace.", "nothing known: still a sentence");
        // hook name alone, whatever the argument is
        assert!(matches!(c("unknown", json!({"hook_event_name": "user_prompt_submit"})), Action::Start { .. }));
        assert!(matches!(c("start", json!({"transcript_path": "C:/t.jsonl"})), Action::Start { transcript, .. } if transcript == "C:/t.jsonl"));
    }

    #[test]
    fn a_session_start_says_how_it_started() {
        let a = c("session_start", json!({"hook_event_name": "SessionStart", "source": "resume", "cwd": "/w/app", "transcript_path": "/t.jsonl"}));
        assert!(matches!(&a, Action::Session { .. }));
        let d = data_of(&a);
        assert_eq!((d["source"].clone(), d["summary"].clone(), d["transcript"].clone()), (json!("resume"), json!("Resumed Claude session in app."), json!("/t.jsonl")));
        assert!(matches!(c("x", json!({"hook_event_name": "SessionStart"})), Action::Session { .. }), "no source: a plain start");
        // compaction is inside a turn: it does not start the session over
        let compact = c("x", json!({"hook_event_name": "SessionStart", "source": "compact", "cwd": "/w/app"}));
        assert!(matches!(&compact, Action::Running { .. }));
        assert_eq!(data_of(&compact)["passive"], true);
        assert_eq!(data_of(&compact)["summary"], "Compacted Claude context in app.");
    }

    #[test]
    fn tool_events_carry_what_the_tool_is_about() {
        let pre = c("tool", json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": "toolu_1", "tool_input": {"command": "npm test", "description": "x"}}));
        assert!(matches!(&pre, Action::Running { model, .. } if model == &json!(MODEL)));
        let d = data_of(&pre);
        assert_eq!((d["tool"].clone(), d["toolPreview"].clone(), d["summary"].clone()), (json!("Bash"), json!("npm test"), json!("Running Bash: npm test")));
        assert_eq!((d["toolUseId"].clone(), d["dedupe"].clone()), (json!("toolu_1"), json!("PreToolUse|toolu_1")));
        assert_eq!(d["corr"], json!(call_key("Bash", Some(&json!({"command": "npm test", "description": "x"})))));
        // fallbacks of the tool name
        assert!(matches!(c("tool", json!({"tool": "Edit"})), Action::Running { data, .. } if data["tool"] == "Edit"));
        assert!(matches!(c("tool", json!({})), Action::Running { data, .. } if data["tool"] == "Tool" && data["summary"] == "Running Tool"));
        let post = c("tool_done", json!({"tool_name": "Read", "tool_input": {"file_path": "/a"}, "tool_response": {"content": "hello"}, "tool_use_id": "toolu_2"}));
        let d = data_of(&post);
        assert_eq!(d["summary"], "Read finished: {content: hello}");
        assert_eq!(d["dedupe"], "PostToolUse|toolu_2");
        assert_eq!(d["corr"], json!(call_key("Read", Some(&json!({"file_path": "/a"})))));
        assert_eq!(data_of(&c("tool_done", json!({"tool_name": "Edit"})))["summary"], "Edit finished.");
        assert_eq!(data_of(&c("tool_done", json!({"tool_name": "AskUserQuestion"})))["summary"], "Claude captured your answers.");
        // the call key is the same for the request and the finished call, and differs between calls
        assert_ne!(call_key("Bash", Some(&json!({"command": "a"}))), call_key("Bash", Some(&json!({"command": "b"}))));
        assert_ne!(call_key("Bash", None), call_key("Edit", None));
    }

    #[test]
    fn a_failed_tool_keeps_working_unless_the_user_interrupted() {
        let failed = c("tool_failed", json!({"hook_event_name": "PostToolUseFailure", "tool_name": "Bash", "error": "exit 1", "tool_use_id": "t"}));
        assert!(matches!(&failed, Action::Running { .. }));
        assert_eq!((data_of(&failed)["summary"].clone(), data_of(&failed)["tool"].clone()), (json!("exit 1"), json!("Bash")));
        assert_eq!(data_of(&c("tool_failed", json!({})))["summary"], "Claude tool failed.");
        let stopped = c("tool_failed", json!({"tool_name": "Bash", "error": "Interrupted", "is_interrupt": true}));
        assert!(matches!(&stopped, Action::Stop { .. }));
        assert_eq!(data_of(&stopped)["isInterrupt"], true);
    }

    #[test]
    fn a_denied_permission_does_not_start_anything() {
        let a = c("denied", json!({"hook_event_name": "PermissionDenied", "tool_name": "Bash"}));
        assert!(matches!(&a, Action::Running { .. }));
        assert_eq!((data_of(&a)["passive"].clone(), data_of(&a)["summary"].clone()), (json!(true), json!("Claude permission was denied.")));
    }

    #[test]
    fn the_end_of_a_turn_says_what_was_answered_or_what_went_wrong() {
        let stop = c("stop", json!({"last_assistant_message": "  All\n tests   pass. "}));
        assert!(matches!(&stop, Action::Stop { model, .. } if model == &json!(MODEL)));
        assert_eq!((data_of(&stop)["lastMessage"].clone(), data_of(&stop)["summary"].clone()), (json!("All tests pass."), json!("All tests pass.")));
        assert!(matches!(c("x", json!({"hook_event_name": "Stop", "model": "m"})), Action::Stop { model, .. } if model == json!("m")));
        assert_eq!(data_of(&c("stop", json!({})))["summary"], "Claude completed the turn.");
        assert_eq!(data_of(&c("stop", json!({"is_interrupt": true})))["isInterrupt"], true);
        let failed = c("stop_failure", json!({"hook_event_name": "StopFailure", "error": "rate_limit"}));
        assert!(matches!(&failed, Action::Failed { .. }));
        assert_eq!((data_of(&failed)["error"].clone(), data_of(&failed)["summary"].clone()), (json!("rate_limit"), json!("rate_limit")));
        assert_eq!(data_of(&c("stop_failure", json!({"error_details": "overloaded"})))["error"], "overloaded");
        assert_eq!(data_of(&c("stop_failure", json!({})))["error"], "Claude failed to finish the turn.");
    }

    #[test]
    fn subagents_are_announced_and_their_own_events_are_not_repeated() {
        let start = c("subagent_start", json!({"hook_event_name": "SubagentStart", "agent_id": "a1", "agent_type": "Explore"}));
        let d = data_of(&start);
        assert_eq!(d["subagent"], json!({"action": "start", "id": "a1", "type": "Explore"}));
        assert_eq!(d["summary"], "Started Explore subagent.");
        assert!(d.get("passive").is_none(), "a subagent starting is work");
        let stop = c("subagent_stop", json!({"agent_id": "a1", "agent_type": "Explore", "last_assistant_message": "Found it."}));
        let d = data_of(&stop);
        assert_eq!((d["subagent"]["action"].clone(), d["passive"].clone(), d["summary"].clone()), (json!("stop"), json!(true), json!("Found it.")));
        assert_eq!(data_of(&c("subagent_stop", json!({"agent_id": "a1", "agent_type": "Plan"})))["summary"], "Finished Plan subagent.");
        // what a subagent does itself is its parent's SubagentStart / SubagentStop, nothing more
        assert_eq!(c("tool", json!({"tool_name": "Read", "agent_id": "a1"})), Action::Ignore);
        assert_eq!(c("stop", json!({"agent_id": "a1"})), Action::Ignore);
    }

    #[test]
    fn the_task_tools_feed_the_task_list_and_the_agent_tool_names_the_subagent() {
        let create = c("tool", json!({"tool_name": "TaskCreate", "tool_use_id": "toolu_9", "tool_input": {"subject": "Write tests", "description": "d"}}));
        assert_eq!(data_of(&create)["task"], json!({"op": "create", "id": "tmp-toolu_9", "title": "Write tests", "status": "pending"}));
        let done = c("tool_done", json!({"tool_name": "TaskCreate", "tool_use_id": "toolu_9", "tool_input": {"subject": "Write tests"}, "tool_response": {"task": {"id": "7"}}}));
        assert_eq!(data_of(&done)["task"], json!({"op": "rename", "id": "tmp-toolu_9", "to": "7"}));
        let update = c("tool", json!({"tool_name": "TaskUpdate", "tool_use_id": "u", "tool_input": {"taskId": "7", "status": "in_progress"}}));
        assert_eq!(data_of(&update)["task"], json!({"op": "update", "id": "7", "status": "in_progress"}));
        assert!(data_of(&c("tool", json!({"tool_name": "TaskUpdate", "tool_input": {"taskId": "7"}}))).get("task").is_none(), "no status, nothing to update");
        assert!(data_of(&c("tool", json!({"tool_name": "TaskCreate", "tool_input": {"subject": "No id"}}))).get("task").is_none(), "no tool-use id and no id: the task cannot be followed");
        let agent = c("tool", json!({"tool_name": "Agent", "tool_input": {"description": "Survey auth", "prompt": "long"}}));
        assert_eq!(data_of(&agent)["subagentHint"], "Survey auth");
    }

    #[test]
    fn notification_types_decide_whether_the_user_is_needed() {
        let w = |ty: &str, msg: &str| c("notify", json!({"notification_type": ty, "message": msg}));
        assert!(matches!(w("permission_prompt", "Claude needs your permission to use Bash"), Action::WaitingForInput { prompt, .. } if prompt == "Claude needs your permission to use Bash"));
        assert!(matches!(w("elicitation_dialog", "Pick one"), Action::WaitingForInput { .. }));
        assert_eq!(w("idle_prompt", "Claude is waiting for your input"), Action::Ignore, "after the turn: not an approval");
        assert_eq!(w("away_summary", "You were away"), Action::Ignore);
        assert_eq!(w("auth_success", "Signed in, please allow"), Action::Ignore);
        // older Claude Code without a type: the words decide, in any case
        assert!(matches!(c("notify", json!({"message": "Claude needs your PERMISSION"})), Action::WaitingForInput { .. }));
        assert!(matches!(c("x", json!({"hook_event_name": "Notification", "message": "please approve"})), Action::WaitingForInput { prompt, .. } if prompt == "please approve"));
        assert_eq!(c("notify", json!({"message": "Claude is waiting for your input"})), Action::Ignore);
        assert_eq!(c("notify", json!({})), Action::Ignore);
        assert_eq!(c("bogus", json!({})), Action::Ignore);
        assert_eq!(c("unknown", json!({})), Action::Ignore);
        assert_eq!(c("end", json!({})), Action::End);
        assert_eq!(c("x", json!({"hook_event_name": "SessionEnd"})), Action::End);
    }

    #[test]
    fn compaction_is_work_and_every_event_has_a_name() {
        assert_eq!(data_of(&c("compact", json!({"hook_event_name": "PreCompact"})))["summary"], "Claude is compacting the conversation.");
        for hook in HOOK_EVENTS {
            assert_eq!(hook_name("whatever", &json!({"hook_event_name": hook})), Some(hook));
        }
        assert_eq!(hook_name("x", &json!({"hook_event_name": "Mystery"})), None);
        assert_eq!(hook_name("stop_failure", &json!({})), Some("StopFailure"));
        // the `start` argument is tested before the hook name, as in the Node script
        assert!(matches!(c("start", json!({"hook_event_name": "Stop"})), Action::Start { .. }));
    }

    #[test]
    fn stdin_parsing_is_forgiving() {
        assert_eq!(parse_stdin(""), json!({}));
        assert_eq!(parse_stdin("{not json"), json!({}));
        assert_eq!(parse_stdin("null"), json!({}));
        assert_eq!(parse_stdin(r#"{"prompt":"hi"}"#), json!({"prompt": "hi"}));
    }

    #[test]
    fn each_conversation_gets_its_own_session() {
        let a = session_for(&json!({"session_id": "9f1c2e7a-4b3d-4a55-8f00-123456789abc"}));
        let b = session_for(&json!({"session_id": "0a0b0c0d-1111-2222-3333-444455556666"}));
        assert_eq!(a, "claude-code-9f1c2e7a4b3d");
        assert_ne!(a, b);
        // the agent name is still recognisable from the id, and the id stays a safe file name
        assert!(a.contains("claude"));
        assert_eq!(waitplay_core::signals::signal_file_id(&a), a);
        // no id, or one with nothing usable: the shared session of old
        assert_eq!(session_for(&json!({})), SESSION);
        assert_eq!(session_for(&json!({"session_id": "../../etc"})), "claude-code-etc");
        assert_eq!(session_for(&json!({"session_id": "---"})), SESSION);
        assert_eq!(session_for(&json!({"session_id": 7})), SESSION);
    }

    #[test]
    fn the_desktop_app_and_conductor_have_no_terminal() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        assert_eq!(host_label(&env(&[("CLAUDE_CODE_ENTRYPOINT", "claude-desktop")])), Some(("Claude app", "claude-desktop")));
        assert_eq!(host_label(&env(&[("__CFBundleIdentifier", "com.anthropic.claudefordesktop")])), Some(("Claude app", "claude-desktop")));
        // a terminal's variable that leaked into the desktop app's subprocess does not make it a terminal
        assert_eq!(host_label(&env(&[("CLAUDE_CODE_ENTRYPOINT", "claude-desktop"), ("TERM_PROGRAM", "ghostty")])), Some(("Claude app", "claude-desktop")));
        assert_eq!(host_label(&env(&[("CONDUCTOR_SESSION_ID", "6f3ff1a1")])), Some(("Conductor", "")));
        assert_eq!(host_label(&env(&[("__CFBundleIdentifier", "com.conductor.app")])), Some(("Conductor", "")));
        assert_eq!(host_label(&env(&[("CONDUCTOR_SESSION_ID", ""), ("CONDUCTOR_WORKSPACE_ID", "")])), None, "empty markers are no markers");
        assert_eq!(host_label(&env(&[("CLAUDE_CODE_ENTRYPOINT", "cli")])), None);
    }

    #[test]
    fn interruption_is_read_only_from_what_the_turn_added() {
        let dir = std::env::temp_dir().join(format!("wp-beat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let t = dir.join("t.jsonl");
        let user = |text: &str| format!("{}\n", json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": text}]}}));
        std::fs::write(&t, user("[Request interrupted by user]")).unwrap(); // an old interruption
        let offset = std::fs::metadata(&t).unwrap().len();
        assert!(!interrupted_since(&t, offset), "history before the prompt does not count");
        std::fs::OpenOptions::new().append(true).open(&t).unwrap().write_all(user("working").as_bytes()).unwrap();
        assert!(!interrupted_since(&t, offset));
        let tool_result = format!("{}\n", json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "content": "const X: &str = \"[Request interrupted by user\";"}]}}));
        std::fs::OpenOptions::new().append(true).open(&t).unwrap().write_all(tool_result.as_bytes()).unwrap();
        assert!(!interrupted_since(&t, offset), "the words inside a tool's output are not an interruption");
        std::fs::OpenOptions::new().append(true).open(&t).unwrap().write_all(user("[Request interrupted by user for tool use]").as_bytes()).unwrap();
        assert!(interrupted_since(&t, offset));
        assert!(!interrupted_since(&dir.join("missing.jsonl"), 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_remote_payload_loses_its_transcript_path_and_keeps_display_strings() {
        let mut data = json!({"hook_event_name": "UserPromptSubmit", "transcript_path": "C:/Users/me/secret.jsonl", "cwd": "/srv/app", "prompt": "hi", "tool_input": {"file_path": "/etc/hosts"}});
        strip_remote_paths(&mut data);
        assert!(data.get("transcript_path").is_none());
        match classify("start", &data) {
            Action::Start { transcript, data, .. } => {
                assert_eq!(transcript, "", "nothing for the heartbeat or the transcript reader to open");
                assert!(!data.contains_key("transcript"));
                assert_eq!(data["cwd"], "/srv/app", "the folder is still shown");
            }
            other => panic!("{:?}", other),
        }
        let mut not_an_object = json!([1]);
        strip_remote_paths(&mut not_an_object);
        assert_eq!(not_an_object, json!([1]));
    }

    #[test]
    fn a_remote_hook_reads_no_local_file_and_no_branch() {
        let dir = std::env::temp_dir().join(format!("wp-remote-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git").join("HEAD"), "ref: refs/heads/secret-branch\n").unwrap();
        std::fs::write(dir.join("a.txt"), "local text").unwrap();
        let cwd = dir.to_string_lossy().into_owned();
        assert_eq!(file_reader(false, &cwd)("a.txt").as_deref(), Some("local text"));
        let abs = dir.join("a.txt").to_string_lossy().into_owned();
        assert_eq!(file_reader(false, &cwd)(&abs).as_deref(), Some("local text"));
        assert_eq!(file_reader(true, &cwd)("a.txt"), None);
        assert_eq!(file_reader(true, &cwd)(&abs), None, "an absolute path from the payload is not read either");
        let mut local = obj(vec![("cwd", json!(cwd))]);
        with_branch(&mut local, false);
        assert_eq!(local["branch"], "secret-branch");
        let mut remote = obj(vec![("cwd", json!(cwd))]);
        with_branch(&mut remote, true);
        assert!(!remote.contains_key("branch"));
        let mut resumed = obj(vec![("transcript", json!(dir.join("a.txt").to_string_lossy()))]);
        with_transcript(&mut resumed, true);
        assert!(!resumed.contains_key("prompt") && !resumed.contains_key("lastMessage"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
