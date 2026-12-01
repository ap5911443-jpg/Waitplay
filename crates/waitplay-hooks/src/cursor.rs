// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! `waitplay-hook cursor` (Open Island's `--source cursor`): the hooks of Cursor's agent, read from `~/.cursor/hooks.json`.
//!
//! Cursor runs the command once per hook event and pipes a JSON payload (`hook_event_name`, `conversation_id`, `generation_id`,
//! `workspace_roots`, ...) to its stdin. Port of `CursorHooks.swift` (payload, directive, convenience properties),
//! `CursorTranscriptReader.swift` and the `handleCursorHook` / `CursorHookDirective` parts of `BridgeServer.swift` and
//! `OpenIslandHooksCLI.swift`:
//!
//! | Cursor event            | bridge event   | what the session says                                     |
//! |-------------------------|----------------|-----------------------------------------------------------|
//! | `beforeSubmitPrompt`    | `task_started` | `Prompt: <prompt>` (the transcript's first prompt if none) |
//! | `beforeShellExecution`  | `task_running` | `Running: <command>`; **blocking**                        |
//! | `beforeMCPExecution`    | `task_running` | `Calling <tool>`; **blocking**                            |
//! | `beforeReadFile`        | `task_running` | `Reading <file>`                                          |
//! | `afterFileEdit`         | `task_running` | `Edited <file>`                                           |
//! | `stop`                  | `task_completed` | `Cursor completed the turn.` / `... encountered an error.` / `... was aborted.` |
//!
//! A blocking hook (Cursor waits for its answer on stdout) always gets one: while a widget listens for approvals the user decides
//! there (allow / deny; "ask in the terminal" or no answer hands the decision back to Cursor with `permission: ask`); otherwise
//! Open Island's `{"continue":true,"permission":"allow"}`. When the bridge cannot be reached nothing is printed and Cursor decides
//! as if there were no hook. The session record (conversation, prompt, current tool, model, transcript) travels in the keys the
//! bridge's `ClaudeMeta` reads, which plays the part of Open Island's `CursorSessionMetadata` merge and `CursorSessionRegistry`.
//!
//! The older positional spelling `waitplay-hook cursor <start|tool|stop|complete> [a] [b]` (hand-written `hooks.json`) is still
//! served by `ide.rs`.

// The payload and its convenience properties mirror Open Island's `CursorHookPayload` whole; the bridge record reads the `data` keys
// of `plan` instead of Open Island's `CursorSessionMetadata`, so some of them (title, jump target, metadata) are only exercised by tests.
#![cfg_attr(not(test), allow(dead_code))]

use crate::agents::{self, Profile};
use crate::common;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::time::Duration;
use waitplay_core::claude as cc;
use waitplay_core::session_state::{CursorSessionMetadata, JumpTarget};
use waitplay_core::{signals, state};

const AGENT: &str = "cursor";

/// How the shared turn marker / heartbeat helpers of `agents.rs` see Cursor (`waitplay-hook cursor beat ...` is its heartbeat).
static PROFILE: Profile = Profile { cmd: AGENT, name: "Cursor", approvals: true, idle_cancels: false, claude_format: false };

/// What `OpenIslandHooksCLI` waits for a blocking hook: a day. The bridge withdraws a request it did not get an answer for after
/// a few minutes, which ends the wait much earlier (`gone`).
const PERMISSION_WAIT: Duration = Duration::from_secs(24 * 60 * 60);
const PERMISSION_POLL: Duration = Duration::from_millis(250);
/// The longest first line of a transcript that is looked at (`CursorTranscriptReader` reads 32 KB).
const TRANSCRIPT_READ: u64 = 32_768;

// ── payload ───────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    BeforeSubmitPrompt,
    BeforeShellExecution,
    BeforeMcpExecution,
    BeforeReadFile,
    AfterFileEdit,
    Stop,
}

impl Event {
    pub fn parse(name: &str) -> Option<Event> {
        Some(match name {
            "beforeSubmitPrompt" => Event::BeforeSubmitPrompt,
            "beforeShellExecution" => Event::BeforeShellExecution,
            "beforeMCPExecution" => Event::BeforeMcpExecution,
            "beforeReadFile" => Event::BeforeReadFile,
            "afterFileEdit" => Event::AfterFileEdit,
            "stop" => Event::Stop,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Event::BeforeSubmitPrompt => "beforeSubmitPrompt",
            Event::BeforeShellExecution => "beforeShellExecution",
            Event::BeforeMcpExecution => "beforeMCPExecution",
            Event::BeforeReadFile => "beforeReadFile",
            Event::AfterFileEdit => "afterFileEdit",
            Event::Stop => "stop",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEdit {
    pub old_string: String,
    pub new_string: String,
}

/// An attachment of a prompt: Cursor sends objects (`{"type": "rule", "file_path": "CLAUDE.md"}`); a bare string is its path.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Attachment {
    pub kind: Option<String>,
    pub file_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Payload {
    pub event: Event,
    pub conversation_id: String,
    pub generation_id: String,
    pub workspace_roots: Vec<String>,
    pub prompt: Option<String>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub server: Option<String>,
    pub tool_name: Option<String>,
    pub tool_input: Option<String>,
    pub file_path: Option<String>,
    pub edits: Option<Vec<FileEdit>>,
    pub content: Option<String>,
    pub status: Option<String>,
    pub attachments: Option<Vec<Attachment>>,
    pub model: Option<String>,
    pub cursor_version: Option<String>,
    pub transcript_path: Option<String>,
    pub sandbox: Option<bool>,
}

/// A string field; a value of another type reads as absent (Open Island decodes every optional field with `try?`).
fn string_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

impl Payload {
    pub fn new(event: Event, conversation_id: &str, generation_id: &str, workspace_roots: &[&str]) -> Payload {
        Payload {
            event,
            conversation_id: conversation_id.to_string(),
            generation_id: generation_id.to_string(),
            workspace_roots: workspace_roots.iter().map(|r| r.to_string()).collect(),
            prompt: None,
            command: None,
            cwd: None,
            server: None,
            tool_name: None,
            tool_input: None,
            file_path: None,
            edits: None,
            content: None,
            status: None,
            attachments: None,
            model: None,
            cursor_version: None,
            transcript_path: None,
            sandbox: None,
        }
    }

    /// `None` when the event is not one Cursor's hooks define here or the conversation / generation id is missing: the three
    /// required keys of Open Island's decoder.
    pub fn decode(v: &Value) -> Option<Payload> {
        let event = Event::parse(v.get("hook_event_name")?.as_str()?)?;
        let mut p = Payload::new(event, v.get("conversation_id")?.as_str()?, v.get("generation_id")?.as_str()?, &[]);
        p.workspace_roots = v
            .get("workspace_roots")
            .and_then(Value::as_array)
            .and_then(|roots| roots.iter().map(|r| r.as_str().map(str::to_string)).collect::<Option<Vec<_>>>())
            .unwrap_or_default();
        p.prompt = string_of(v, "prompt");
        p.command = string_of(v, "command");
        p.cwd = string_of(v, "cwd");
        p.server = string_of(v, "server");
        p.tool_name = string_of(v, "tool_name");
        // MCP tool input is usually a JSON string; an object is kept as its JSON text so the preview is not lost
        p.tool_input = match v.get("tool_input") {
            Some(Value::String(s)) => Some(s.clone()),
            Some(o @ (Value::Object(_) | Value::Array(_))) => Some(o.to_string()),
            _ => None,
        };
        p.file_path = string_of(v, "file_path");
        p.edits = v.get("edits").and_then(Value::as_array).and_then(|list| {
            list.iter()
                .map(|e| Some(FileEdit { old_string: string_of(e, "old_string")?, new_string: string_of(e, "new_string")? }))
                .collect::<Option<Vec<_>>>()
        });
        p.content = string_of(v, "content");
        p.status = string_of(v, "status");
        p.attachments = v.get("attachments").and_then(Value::as_array).map(|list| {
            list.iter()
                .filter_map(|a| match a {
                    Value::String(path) => Some(Attachment { kind: None, file_path: Some(path.clone()) }),
                    Value::Object(_) => Some(Attachment { kind: string_of(a, "type"), file_path: string_of(a, "file_path") }),
                    _ => None,
                })
                .collect()
        });
        p.model = string_of(v, "model");
        p.cursor_version = string_of(v, "cursor_version");
        p.transcript_path = string_of(v, "transcript_path");
        p.sandbox = v.get("sandbox").and_then(Value::as_bool);
        Some(p)
    }

    // ── convenience properties (`CursorHookPayload` extension) ──

    pub fn primary_workspace_root(&self) -> String {
        self.workspace_roots.first().cloned().or_else(|| self.cwd.clone()).unwrap_or_else(|| "Unknown".to_string())
    }

    pub fn workspace_name(&self) -> String {
        cc::workspace_name(&self.primary_workspace_root())
    }

    pub fn session_title(&self) -> String {
        format!("Cursor \u{00B7} {}", self.workspace_name())
    }

    pub fn session_id(&self) -> &str {
        &self.conversation_id
    }

    pub fn default_jump_target(&self) -> JumpTarget {
        let mut target = JumpTarget::new("Cursor", &self.workspace_name(), &format!("Cursor {}", self.conversation_id.chars().take(8).collect::<String>()));
        target.working_directory = Some(self.primary_workspace_root());
        target
    }

    pub fn default_cursor_metadata(&self) -> CursorSessionMetadata {
        CursorSessionMetadata {
            conversation_id: Some(self.conversation_id.clone()),
            generation_id: Some(self.generation_id.clone()),
            workspace_roots: Some(self.workspace_roots.clone()),
            initial_user_prompt: self.prompt_preview(),
            last_user_prompt: self.prompt_preview(),
            current_tool: self.tool_name.clone(),
            current_tool_input_preview: self.tool_input_preview(),
            current_command_preview: self.command_preview(),
            model: self.model.clone(),
            transcript_path: self.transcript_path.clone(),
            ..CursorSessionMetadata::default()
        }
    }

    pub fn implicit_start_summary(&self) -> String {
        let workspace = self.workspace_name();
        match self.event {
            Event::BeforeSubmitPrompt => format!("Cursor received a new prompt in {}.", workspace),
            Event::BeforeShellExecution => format!("Cursor is preparing a shell command in {}.", workspace),
            Event::BeforeMcpExecution => format!("Cursor is calling {} in {}.", self.tool_name.as_deref().unwrap_or("an MCP tool"), workspace),
            Event::BeforeReadFile => format!("Cursor is reading {} in {}.", self.file_path.as_deref().unwrap_or("a file"), workspace),
            Event::AfterFileEdit => format!("Cursor edited {} in {}.", self.file_path.as_deref().unwrap_or("a file"), workspace),
            Event::Stop => format!("Cursor completed a turn in {}.", workspace),
        }
    }

    pub fn prompt_preview(&self) -> Option<String> {
        self.prompt.as_deref().and_then(|v| clipped(v, 110))
    }

    pub fn tool_input_preview(&self) -> Option<String> {
        self.tool_input.as_deref().and_then(|v| clipped(v, 110))
    }

    pub fn command_preview(&self) -> Option<String> {
        self.command.as_deref().and_then(|v| clipped(v, 110))
    }

    /// Cursor waits for the answer of these on stdout.
    pub fn is_blocking_hook(&self) -> bool {
        matches!(self.event, Event::BeforeShellExecution | Event::BeforeMcpExecution)
    }

    pub fn permission_request_title(&self) -> String {
        match self.event {
            Event::BeforeShellExecution => "Allow shell command".to_string(),
            Event::BeforeMcpExecution => format!("Allow {}", self.tool_name.as_deref().or(self.server.as_deref()).unwrap_or("MCP tool")),
            _ => "Allow Cursor action".to_string(),
        }
    }

    pub fn permission_request_summary(&self) -> String {
        match self.event {
            Event::BeforeShellExecution => self.command.clone().unwrap_or_else(|| "Cursor wants to run a shell command.".to_string()),
            Event::BeforeMcpExecution => {
                let via = self.server.as_deref().map(|s| format!(" via {}", s)).unwrap_or_default();
                format!("Cursor wants to call {}{}.", self.tool_name.as_deref().unwrap_or("an MCP tool"), via)
            }
            _ => "Cursor needs permission to continue.".to_string(),
        }
    }

    pub fn permission_affected_path(&self) -> String {
        self.cwd.clone().unwrap_or_else(|| self.primary_workspace_root())
    }
}

/// One line of at most `limit` characters: runs of blanks collapse, a longer text ends with `…`. `None` for nothing but blanks.
fn clipped(value: &str, limit: usize) -> Option<String> {
    let collapsed = value.replace(['\n', '\t'], " ").split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= limit {
        return Some(collapsed);
    }
    Some(format!("{}\u{2026}", collapsed.chars().take(limit - 1).collect::<String>()))
}

// ── directive ─────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Allow,
    Deny,
    Ask,
}

/// What a blocking hook prints (`CursorHookDirective`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Directive {
    pub continue_: bool,
    pub permission: Permission,
    pub user_message: Option<String>,
    pub agent_message: Option<String>,
}

impl Directive {
    pub fn new(permission: Permission) -> Directive {
        Directive { continue_: true, permission, user_message: None, agent_message: None }
    }

    /// The JSON Cursor reads: `{"continue": true, "permission": "allow"}`, plus the messages when there are any.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("continue".into(), Value::Bool(self.continue_));
        let permission = match self.permission {
            Permission::Allow => "allow",
            Permission::Deny => "deny",
            Permission::Ask => "ask",
        };
        m.insert("permission".into(), json!(permission));
        if let Some(t) = &self.user_message {
            m.insert("userMessage".into(), json!(t));
        }
        if let Some(t) = &self.agent_message {
            m.insert("agentMessage".into(), json!(t));
        }
        Value::Object(m)
    }
}

/// The directive for the widget's answer (`resolvePermission` in `BridgeServer`): allowed, denied with a message for the agent, or
/// back to Cursor's own prompt for "ask in the terminal" and for a request that is gone.
pub fn directive_for(decision: &str) -> Directive {
    match decision {
        "allow" => Directive::new(Permission::Allow),
        "deny" => Directive { agent_message: Some("Denied from Vibe Play.".to_string()), ..Directive::new(Permission::Deny) },
        _ => Directive::new(Permission::Ask),
    }
}

// ── transcript ────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// The prompt a conversation began with, from the first line of Cursor's agent transcript (JSONL). Cursor wraps the user's own words
/// in `<user_query>` when it adds context of its own; those words are what is wanted. `None` when the file or the prompt is missing.
pub fn initial_user_prompt(path: &str, limit: usize) -> Option<String> {
    let mut head = Vec::new();
    std::fs::File::open(path).ok()?.take(TRANSCRIPT_READ).read_to_end(&mut head).ok()?;
    let line = head.split(|b| *b == b'\n').next().filter(|l| !l.is_empty())?;
    let entry: Value = serde_json::from_slice(line).ok()?;
    if entry.get("role")?.as_str()? != "user" {
        return None;
    }
    for block in entry.get("message")?.get("content")?.as_array()? {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(raw) = block.get("text").and_then(Value::as_str).filter(|t| !t.is_empty()) else { continue };
        return clipped(&user_query(raw).unwrap_or_else(|| raw.to_string()), limit);
    }
    None
}

fn user_query(text: &str) -> Option<String> {
    const OPEN: &str = "<user_query>";
    let from = text.find(OPEN)? + OPEN.len();
    let to = from + text[from..].find("</user_query>")?;
    let query = text[from..to].trim();
    (!query.is_empty()).then(|| query.to_string())
}

// ── what a hook tells the bridge ──────────────────────────────────────────────────────────────────────────────────────────

/// A short, stable session id (`cursor-1a2b3c4d5e6f7a8b`): the conversation id keeps its start and its end, like the other agents.
pub fn session_for(conversation_id: &str) -> String {
    let id: String = conversation_id.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    match id.len() {
        0 => format!("{}-session", AGENT),
        1..=16 => format!("{}-{}", AGENT, id),
        n => format!("{}-{}{}", AGENT, &id[..12], &id[n - 4..]),
    }
}

/// The bridge event one payload becomes and what it says (`handleCursorHook`). `fallback_prompt`: the conversation's first prompt
/// when the payload has none (a prompt hook without text; the first event the bridge sees of a conversation).
#[derive(Debug, PartialEq)]
pub struct Planned {
    pub event: &'static str,
    pub data: Map<String, Value>,
}

pub fn plan(p: &Payload, fallback_prompt: Option<&str>) -> Planned {
    let mut d = Map::new();
    let mut put = |key: &str, value: Option<String>| {
        if let Some(v) = value {
            d.insert(key.to_string(), Value::String(v));
        }
    };
    put("transcript", p.transcript_path.clone());
    // the hook the record's bookkeeping reads (`ClaudeMeta::absorb`): a prompt is the user's, a tool's end clears the current tool
    let (event, hook, summary, tool, preview, prompt) = match p.event {
        Event::BeforeSubmitPrompt => {
            let prompt = p.prompt_preview().or_else(|| fallback_prompt.map(str::to_string));
            let summary = prompt.as_ref().map(|t| format!("Prompt: {}", t)).unwrap_or_else(|| p.implicit_start_summary());
            ("task_started", "UserPromptSubmit", summary, None, None, prompt)
        }
        Event::BeforeShellExecution => {
            let summary = p.command_preview().map(|c| format!("Running: {}", c)).unwrap_or_else(|| "Running shell command".to_string());
            ("task_running", "PreToolUse", summary, Some("Shell".to_string()), p.command_preview(), None)
        }
        Event::BeforeMcpExecution => {
            let summary = p.tool_name.as_ref().map(|t| format!("Calling {}", t)).unwrap_or_else(|| "Calling MCP tool".to_string());
            ("task_running", "PreToolUse", summary, Some(p.tool_name.clone().unwrap_or_else(|| "MCP".to_string())), p.tool_input_preview(), None)
        }
        Event::BeforeReadFile => {
            let summary = p.file_path.as_ref().map(|f| format!("Reading {}", f)).unwrap_or_else(|| "Reading a file".to_string());
            ("task_running", "PreToolUse", summary, Some("Read".to_string()), None, None)
        }
        Event::AfterFileEdit => {
            let summary = p.file_path.as_ref().map(|f| format!("Edited {}", f)).unwrap_or_else(|| "Cursor edited a file".to_string());
            ("task_running", "PostToolUse", summary, Some("Edit".to_string()), None, None)
        }
        Event::Stop => {
            let summary = match p.status.as_deref() {
                Some("error") => "Cursor encountered an error.",
                Some("aborted") => "Cursor task was aborted.",
                _ => "Cursor completed the turn.",
            };
            ("task_completed", "Stop", summary.to_string(), None, None, None)
        }
    };
    // an event that is not a prompt only fills in a prompt the record lacks
    put("prompt", prompt.or_else(|| fallback_prompt.map(str::to_string)));
    put("claudeHook", Some(hook.to_string()));
    put("summary", Some(summary));
    put("tool", tool);
    put("toolPreview", preview);
    Planned { event, data: d }
}

fn model_of(p: &Payload) -> Option<Value> {
    p.model.as_deref().filter(|m| !m.trim().is_empty()).map(|m| Value::String(m.chars().take(80).collect()))
}

fn post(p: &Payload, session: &str, event: &str, mut data: Map<String, Value>) {
    let root = p.workspace_roots.first().cloned().or_else(|| p.cwd.clone()).or_else(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned()));
    if let Some(root) = root {
        data.insert("cwd".into(), Value::String(root));
    }
    // Cursor is an editor: no terminal tab to jump to, the jump target is the Cursor window of the workspace
    common::post_event_quiet(&common::event_payload(AGENT, session, event, model_of(p), Some("Cursor"), Some(data)));
}

/// Tells the bridge what the event means and keeps the turn marker (and with it the heartbeat) in step. Returns the session id.
fn report(p: &Payload) -> String {
    let session = session_for(&p.conversation_id);
    let mut data_extra = Map::new();
    let fresh = match p.event {
        Event::Stop => {
            agents::finish_turn(&session);
            false
        }
        Event::BeforeSubmitPrompt => {
            let began = agents::begin_turn(&PROFILE, &session);
            data_extra.insert("promptTime".into(), Value::from(began));
            true
        }
        _ if agents::turn_open(&session) => {
            agents::touch_turn(&session);
            false
        }
        // the first event of this conversation that the hook sees: a turn is running that it did not see begin
        _ => {
            agents::begin_turn(&PROFILE, &session);
            true
        }
    };
    let transcript_prompt = if fresh { p.transcript_path.as_deref().and_then(|t| initial_user_prompt(t, 200)) } else { None };
    let planned = plan(p, transcript_prompt.as_deref());
    let mut data = planned.data;
    data.extend(data_extra);
    if fresh {
        if let Some(branch) = p.workspace_roots.first().or(p.cwd.as_ref()).and_then(|c| cc::git_branch(c)) {
            data.insert("branch".into(), Value::String(branch.chars().take(80).collect()));
        }
    }
    post(p, &session, planned.event, data);
    if p.event == Event::Stop {
        signals::write_close_signal(&session);
    }
    session
}

// ── approve from the widget ───────────────────────────────────────────────────────────────────────────────────────────────

fn print_directive(d: &Directive) {
    println!("{}", d.to_json());
}

/// The answer a blocking hook prints. Nothing at all when Vibe Play is off or the bridge cannot be reached (Cursor then decides on
/// its own, as if there were no hook); Open Island's plain `allow` when no widget asks for approvals; the user's choice otherwise.
fn answer(p: &Payload, session: &str) {
    if !state::is_enabled() {
        return;
    }
    // a short probe first: a bridge that is not running must not stall Cursor
    let port = waitplay_core::paths::bridge_port();
    if std::net::TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(150)).is_err() {
        return;
    }
    let (tool, waiting) = match p.event {
        Event::BeforeMcpExecution => {
            let name = p.tool_name.clone().or_else(|| p.server.clone()).unwrap_or_else(|| "MCP tool".to_string());
            let waiting = format!("Cursor needs your permission to call {}", name);
            (name, waiting)
        }
        _ => ("Shell".to_string(), "Cursor needs your permission to run a shell command".to_string()),
    };
    let client = waitplay_core::BridgeClient::new();
    let body = json!({ "sessionId": session, "agent": AGENT, "tool": tool, "summary": p.permission_request_summary() });
    let Ok((id, listening)) = client.create_permission(&body) else { return };
    if !listening {
        print_directive(&Directive::new(Permission::Allow));
        return;
    }
    // Cursor is now waiting for the user: say so (the sound, the notch's "needs you")
    let mut asking = Map::new();
    asking.insert("prompt".into(), Value::String(waiting));
    asking.insert("summary".into(), Value::String(p.permission_request_title()));
    asking.insert("claudeHook".into(), json!("PermissionRequest"));
    post(p, session, "waiting_for_input", asking);
    let began = std::time::Instant::now();
    while began.elapsed() < PERMISSION_WAIT {
        match client.permission_decision(&id) {
            Some(d) if d.decision == "pending" => std::thread::sleep(PERMISSION_POLL),
            Some(d) => {
                print_directive(&directive_for(&d.decision));
                if matches!(d.decision.as_str(), "allow" | "deny") {
                    // Cursor goes on (or was told no): the notch should say so right away
                    let mut after = Map::new();
                    after.insert("tool".into(), Value::String(tool));
                    after.insert("claudeHook".into(), json!("PermissionRequest"));
                    after.insert(
                        "summary".into(),
                        Value::String(if d.decision == "allow" { "Permission approved.".to_string() } else { "Permission denied in Vibe Play.".to_string() }),
                    );
                    post(p, session, "task_running", after);
                }
                return;
            }
            None => return,
        }
    }
    print_directive(&Directive::new(Permission::Ask));
}

// ── entry point ───────────────────────────────────────────────────────────────────────────────────────────────────────────

/// Is this the positional spelling of the hand-written hooks (`waitplay-hook cursor start`) that `ide.rs` serves?
fn is_positional(args: &[String]) -> bool {
    matches!(args.first().map(String::as_str), Some("start" | "tool" | "stop" | "complete"))
}

pub fn run(args: &[String]) {
    if is_positional(args) {
        return crate::ide::run(&crate::ide::CURSOR, args);
    }
    if args.first().map(String::as_str) == Some("beat") {
        return agents::run_beat(&PROFILE, &args[1..]);
    }
    let Some(input) = agents::read_stdin_with_timeout(Duration::from_millis(1000)) else { return };
    let Some(payload) = Payload::decode(&agents::parse_stdin(&input)) else { return };
    let session = report(&payload);
    if payload.is_blocking_hook() {
        answer(&payload, &session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(json: &str) -> Payload {
        Payload::decode(&serde_json::from_str(json).unwrap()).expect("payload")
    }

    fn temp_file(name: &str, body: Option<&str>) -> std::path::PathBuf {
        let dir = std::env::current_exe().unwrap().parent().unwrap().join(format!("wp-cursor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        match body {
            Some(b) => std::fs::write(&path, b).unwrap(),
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
        path
    }

    #[test]
    fn cursor_hook_payload_decodes_from_json() {
        let p = decode(
            r#"{"hook_event_name":"beforeShellExecution","conversation_id":"conv-123","generation_id":"gen-456","workspace_roots":["/Users/test/project"],"command":"npm test","cwd":"/Users/test/project"}"#,
        );
        assert_eq!(p.event, Event::BeforeShellExecution);
        assert_eq!(p.conversation_id, "conv-123");
        assert_eq!(p.generation_id, "gen-456");
        assert_eq!(p.workspace_roots, vec!["/Users/test/project"]);
        assert_eq!(p.command.as_deref(), Some("npm test"));
        assert_eq!(p.cwd.as_deref(), Some("/Users/test/project"));
        assert_eq!(p.session_id(), "conv-123");
        assert!(p.is_blocking_hook());
    }

    #[test]
    fn cursor_hook_payload_decodes_stop_event() {
        let p = decode(r#"{"hook_event_name":"stop","conversation_id":"conv-789","generation_id":"gen-012","workspace_roots":["/Users/test/project"],"status":"completed"}"#);
        assert_eq!(p.event, Event::Stop);
        assert_eq!(p.status.as_deref(), Some("completed"));
        assert!(!p.is_blocking_hook());
    }

    #[test]
    fn a_payload_without_its_three_required_keys_or_with_an_unknown_event_is_not_decoded() {
        let ok = r#""conversation_id":"c","generation_id":"g""#;
        assert!(Payload::decode(&serde_json::from_str(&format!(r#"{{"hook_event_name":"stop",{}}}"#, ok)).unwrap()).is_some());
        assert!(Payload::decode(&serde_json::from_str(&format!(r#"{{"hook_event_name":"beforeTabFileRead",{}}}"#, ok)).unwrap()).is_none());
        assert!(Payload::decode(&serde_json::from_str(r#"{"hook_event_name":"stop","generation_id":"g"}"#).unwrap()).is_none());
        assert!(Payload::decode(&serde_json::from_str(r#"{"hook_event_name":"stop","conversation_id":"c"}"#).unwrap()).is_none());
        assert!(Payload::decode(&serde_json::from_str(r#"{"conversation_id":"c","generation_id":"g"}"#).unwrap()).is_none());
        // optional fields of the wrong type read as absent
        let p = decode(r#"{"hook_event_name":"stop","conversation_id":"c","generation_id":"g","workspace_roots":"nope","status":3,"sandbox":"yes"}"#);
        assert_eq!((p.workspace_roots.len(), p.status, p.sandbox), (0, None, None));
    }

    #[test]
    fn cursor_hook_directive_encodes_to_json() {
        let d = Directive::new(Permission::Allow).to_json();
        assert_eq!(d["continue"], json!(true));
        assert_eq!(d["permission"], json!("allow"));
        assert_eq!(d.as_object().unwrap().len(), 2, "no messages when there are none");
    }

    #[test]
    fn cursor_hook_directive_deny_encodes_to_json() {
        let d = Directive { agent_message: Some("Denied by Open Island.".into()), ..Directive::new(Permission::Deny) }.to_json();
        assert_eq!(d["permission"], json!("deny"));
        assert_eq!(d["agentMessage"], json!("Denied by Open Island."));
        let d = Directive { user_message: Some("no".into()), ..Directive::new(Permission::Ask) }.to_json();
        assert_eq!((d["permission"].clone(), d["userMessage"].clone()), (json!("ask"), json!("no")));
    }

    #[test]
    fn the_widgets_answer_becomes_the_directive() {
        assert_eq!(directive_for("allow"), Directive::new(Permission::Allow));
        let deny = directive_for("deny");
        assert_eq!((deny.permission, deny.continue_, deny.agent_message.as_deref()), (Permission::Deny, true, Some("Denied from Vibe Play.")));
        for other in ["ask", "gone", "pending", ""] {
            assert_eq!(directive_for(other), Directive::new(Permission::Ask), "{}", other);
        }
    }

    #[test]
    fn cursor_payload_convenience_properties() {
        let mut p = Payload::new(Event::BeforeShellExecution, "conv-test", "gen-test", &["/Users/test/my-project"]);
        p.command = Some("npm run build".into());
        p.cwd = Some("/Users/test/my-project".into());
        assert_eq!(p.workspace_name(), "my-project");
        assert_eq!(p.session_title(), "Cursor \u{00B7} my-project");
        assert_eq!(p.primary_workspace_root(), "/Users/test/my-project");
        assert_eq!(p.permission_request_title(), "Allow shell command");
        assert_eq!(p.permission_request_summary(), "npm run build");
        assert_eq!(p.permission_affected_path(), "/Users/test/my-project");
        let jump = p.default_jump_target();
        assert_eq!(jump.terminal_app, "Cursor");
        assert_eq!(jump.working_directory.as_deref(), Some("/Users/test/my-project"));
        assert_eq!((jump.workspace_name.as_str(), jump.pane_title.as_str()), ("my-project", "Cursor conv-tes"));
        let meta = p.default_cursor_metadata();
        assert_eq!(meta.initial_user_prompt, None);
        assert_eq!(meta.last_user_prompt, None);
        assert_eq!(meta.current_command_preview.as_deref(), Some("npm run build"));
        assert_eq!(meta.workspace_roots, Some(vec!["/Users/test/my-project".to_string()]));
        assert!(!meta.is_empty());
    }

    #[test]
    fn the_workspace_falls_back_to_the_cwd_and_then_to_unknown() {
        let mut p = Payload::new(Event::Stop, "c", "g", &[]);
        assert_eq!(p.primary_workspace_root(), "Unknown");
        p.cwd = Some("/a/b".into());
        assert_eq!(p.primary_workspace_root(), "/a/b");
        assert_eq!(p.permission_affected_path(), "/a/b");
    }

    #[test]
    fn permission_texts_of_a_tool_call() {
        let mut p = Payload::new(Event::BeforeMcpExecution, "c", "g", &["/w"]);
        assert_eq!((p.permission_request_title().as_str(), p.permission_request_summary().as_str()), ("Allow MCP tool", "Cursor wants to call an MCP tool."));
        p.server = Some("github".into());
        assert_eq!(p.permission_request_title(), "Allow github");
        assert_eq!(p.permission_request_summary(), "Cursor wants to call an MCP tool via github.");
        p.tool_name = Some("create_issue".into());
        assert_eq!(p.permission_request_title(), "Allow create_issue");
        assert_eq!(p.permission_request_summary(), "Cursor wants to call create_issue via github.");
        assert!(p.is_blocking_hook());
        let r = Payload::new(Event::BeforeReadFile, "c", "g", &["/w"]);
        assert_eq!((r.permission_request_title().as_str(), r.permission_request_summary().as_str()), ("Allow Cursor action", "Cursor needs permission to continue."));
        assert!(!r.is_blocking_hook());
        let s = Payload::new(Event::BeforeShellExecution, "c", "g", &["/w"]);
        assert_eq!(s.permission_request_summary(), "Cursor wants to run a shell command.");
    }

    #[test]
    fn cursor_hook_payload_decodes_with_object_attachments() {
        let p = decode(
            r#"{
            "hook_event_name": "beforeSubmitPrompt",
            "conversation_id": "conv-attach",
            "generation_id": "gen-attach",
            "workspace_roots": ["/Users/test/project"],
            "prompt": "Fix the bug",
            "attachments": [
                {"type": "rule", "file_path": "CLAUDE.md"},
                {"type": "file", "file_path": "src/main.ts"}
            ],
            "model": "claude-4.6-opus",
            "session_id": "conv-attach",
            "composer_mode": "agent",
            "user_email": "test@example.com"
        }"#,
        );
        assert_eq!(p.event, Event::BeforeSubmitPrompt);
        assert_eq!(p.prompt.as_deref(), Some("Fix the bug"));
        let attachments = p.attachments.as_ref().unwrap();
        assert_eq!(attachments.len(), 2);
        assert_eq!((attachments[0].kind.as_deref(), attachments[0].file_path.as_deref()), (Some("rule"), Some("CLAUDE.md")));
        assert_eq!(p.model.as_deref(), Some("claude-4.6-opus"));
        assert_eq!(p.prompt_preview().as_deref(), Some("Fix the bug"));
    }

    #[test]
    fn string_attachments_edits_and_the_other_fields_decode() {
        let p = decode(
            r#"{"hook_event_name":"afterFileEdit","conversation_id":"c","generation_id":"g","file_path":"a.rs","attachments":["x.md",{"file_path":"y.md"},7],
                "edits":[{"old_string":"a","new_string":"b"}],"content":"body","cursor_version":"1.7","transcript_path":"/t.jsonl","sandbox":true,"server":"s","tool_name":"t","tool_input":{"a":1}}"#,
        );
        assert_eq!(p.attachments, Some(vec![Attachment { kind: None, file_path: Some("x.md".into()) }, Attachment { kind: None, file_path: Some("y.md".into()) }]));
        assert_eq!(p.edits, Some(vec![FileEdit { old_string: "a".into(), new_string: "b".into() }]));
        assert_eq!((p.content.as_deref(), p.cursor_version.as_deref(), p.transcript_path.as_deref(), p.sandbox), (Some("body"), Some("1.7"), Some("/t.jsonl"), Some(true)));
        assert_eq!((p.server.as_deref(), p.tool_name.as_deref(), p.tool_input.as_deref()), (Some("s"), Some("t"), Some(r#"{"a":1}"#)));
        // an edit that lacks a half makes the whole list absent, like a failed `try?`
        let bad = decode(r#"{"hook_event_name":"afterFileEdit","conversation_id":"c","generation_id":"g","edits":[{"old_string":"a"}]}"#);
        assert_eq!(bad.edits, None);
    }

    #[test]
    fn previews_are_one_line_and_clipped() {
        let mut p = Payload::new(Event::BeforeShellExecution, "c", "g", &["/w"]);
        p.command = Some("  echo\t\"a\"\n  b  ".into());
        assert_eq!(p.command_preview().as_deref(), Some("echo \"a\" b"));
        p.command = Some("   \n ".into());
        assert_eq!(p.command_preview(), None);
        p.command = Some("x".repeat(110));
        assert_eq!(p.command_preview().unwrap().chars().count(), 110);
        p.command = Some("x".repeat(111));
        let clipped = p.command_preview().unwrap();
        assert_eq!(clipped.chars().count(), 110);
        assert!(clipped.ends_with('\u{2026}'));
    }

    #[test]
    fn implicit_start_summaries_name_the_event() {
        let mut p = Payload::new(Event::BeforeSubmitPrompt, "c", "g", &["/w/app"]);
        assert_eq!(p.implicit_start_summary(), "Cursor received a new prompt in app.");
        p.event = Event::BeforeShellExecution;
        assert_eq!(p.implicit_start_summary(), "Cursor is preparing a shell command in app.");
        p.event = Event::BeforeMcpExecution;
        assert_eq!(p.implicit_start_summary(), "Cursor is calling an MCP tool in app.");
        p.tool_name = Some("search".into());
        assert_eq!(p.implicit_start_summary(), "Cursor is calling search in app.");
        p.event = Event::BeforeReadFile;
        assert_eq!(p.implicit_start_summary(), "Cursor is reading a file in app.");
        p.file_path = Some("a.rs".into());
        assert_eq!(p.implicit_start_summary(), "Cursor is reading a.rs in app.");
        p.event = Event::AfterFileEdit;
        assert_eq!(p.implicit_start_summary(), "Cursor edited a.rs in app.");
        p.event = Event::Stop;
        assert_eq!(p.implicit_start_summary(), "Cursor completed a turn in app.");
    }

    #[test]
    fn cursor_transcript_reader_extracts_prompt_with_user_query_tag() {
        let entry = "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"<image_files>\\nSome image context\\n</image_files><user_query>\\n修复这个bug\\n</user_query>\"}]}}";
        let path = temp_file("tagged.jsonl", Some(entry));
        assert_eq!(initial_user_prompt(path.to_str().unwrap(), 200).as_deref(), Some("修复这个bug"));
    }

    #[test]
    fn cursor_transcript_reader_extracts_plain_prompt() {
        let entry = r#"{"role":"user","message":{"content":[{"type":"text","text":"Add dark mode support to the settings page"}]}}"#;
        let path = temp_file("plain.jsonl", Some(entry));
        assert_eq!(initial_user_prompt(path.to_str().unwrap(), 200).as_deref(), Some("Add dark mode support to the settings page"));
    }

    #[test]
    fn cursor_transcript_reader_returns_none_for_missing_file() {
        assert_eq!(initial_user_prompt("/nonexistent/path.jsonl", 200), None);
        let path = temp_file("absent.jsonl", None);
        assert_eq!(initial_user_prompt(path.to_str().unwrap(), 200), None);
    }

    #[test]
    fn cursor_transcript_reader_clips_long_prompts() {
        let entry = format!(r#"{{"role":"user","message":{{"content":[{{"type":"text","text":"{}"}}]}}}}"#, "word ".repeat(100));
        let path = temp_file("long.jsonl", Some(&entry));
        let prompt = initial_user_prompt(path.to_str().unwrap(), 200).expect("prompt");
        assert!(prompt.chars().count() <= 201);
        assert!(prompt.ends_with('\u{2026}'));
    }

    #[test]
    fn the_transcript_reader_reads_only_the_first_user_line_and_skips_what_is_no_prompt() {
        let text = "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"image\"},{\"type\":\"text\",\"text\":\"\"},{\"type\":\"text\",\"text\":\"second block\"}]}}\n{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"later line\"}]}}\n";
        assert_eq!(initial_user_prompt(temp_file("multi.jsonl", Some(text)).to_str().unwrap(), 200).as_deref(), Some("second block"));
        let assistant = r#"{"role":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#;
        assert_eq!(initial_user_prompt(temp_file("assistant.jsonl", Some(assistant)).to_str().unwrap(), 200), None);
        assert_eq!(initial_user_prompt(temp_file("garbage.jsonl", Some("not json")).to_str().unwrap(), 200), None);
        assert_eq!(initial_user_prompt(temp_file("empty.jsonl", Some("")).to_str().unwrap(), 200), None);
        // empty query tags fall back to the raw text
        let empty_tags = r#"{"role":"user","message":{"content":[{"type":"text","text":"<user_query> </user_query> rest"}]}}"#;
        assert_eq!(initial_user_prompt(temp_file("tags.jsonl", Some(empty_tags)).to_str().unwrap(), 200).as_deref(), Some("<user_query> </user_query> rest"));
    }

    #[test]
    fn sessions_are_named_after_the_conversation() {
        assert_eq!(session_for("conv-123"), "cursor-conv123");
        assert_eq!(session_for("0a1b2c3d-4e5f-6789-abcd-ef0123456789"), "cursor-0a1b2c3d4e5f6789");
        assert_eq!(session_for(""), "cursor-session");
        assert_eq!(session_for("0a1b2c3d-4e5f-6789-abcd-ef0123456789"), session_for("0a1b2c3d-4e5f-6789-abcd-ef0123456789"));
    }

    fn planned(json: &str, fallback: Option<&str>) -> Planned {
        plan(&decode(json), fallback)
    }

    #[test]
    fn a_prompt_starts_a_task_with_the_prompt() {
        let p = planned(r#"{"hook_event_name":"beforeSubmitPrompt","conversation_id":"c","generation_id":"g","workspace_roots":["/w/app"],"prompt":"Fix\nthe   bug","transcript_path":"/t.jsonl"}"#, None);
        assert_eq!(p.event, "task_started");
        assert_eq!(Value::Object(p.data), json!({"claudeHook":"UserPromptSubmit","prompt":"Fix the bug","summary":"Prompt: Fix the bug","transcript":"/t.jsonl"}));
        // no prompt text: the transcript's first prompt, else the implicit summary
        let p = planned(r#"{"hook_event_name":"beforeSubmitPrompt","conversation_id":"c","generation_id":"g","workspace_roots":["/w/app"]}"#, Some("From transcript"));
        assert_eq!((p.data["prompt"].clone(), p.data["summary"].clone()), (json!("From transcript"), json!("Prompt: From transcript")));
        let p = planned(r#"{"hook_event_name":"beforeSubmitPrompt","conversation_id":"c","generation_id":"g","workspace_roots":["/w/app"]}"#, None);
        assert_eq!((p.data.get("prompt"), p.data["summary"].clone()), (None, json!("Cursor received a new prompt in app.")));
    }

    #[test]
    fn tools_run_with_their_summary_and_preview() {
        let shell = planned(r#"{"hook_event_name":"beforeShellExecution","conversation_id":"c","generation_id":"g","workspace_roots":["/w"],"command":"npm test"}"#, None);
        assert_eq!(shell.event, "task_running");
        assert_eq!(Value::Object(shell.data), json!({"claudeHook":"PreToolUse","summary":"Running: npm test","tool":"Shell","toolPreview":"npm test"}));
        let bare = planned(r#"{"hook_event_name":"beforeShellExecution","conversation_id":"c","generation_id":"g"}"#, None);
        assert_eq!(bare.data["summary"], json!("Running shell command"));
        assert!(bare.data.get("toolPreview").is_none());
        let mcp = planned(r#"{"hook_event_name":"beforeMCPExecution","conversation_id":"c","generation_id":"g","tool_name":"create_issue","tool_input":"{\"title\":\"x\"}"}"#, None);
        assert_eq!(Value::Object(mcp.data), json!({"claudeHook":"PreToolUse","summary":"Calling create_issue","tool":"create_issue","toolPreview":"{\"title\":\"x\"}"}));
        assert_eq!(planned(r#"{"hook_event_name":"beforeMCPExecution","conversation_id":"c","generation_id":"g"}"#, None).data["summary"], json!("Calling MCP tool"));
        let read = planned(r#"{"hook_event_name":"beforeReadFile","conversation_id":"c","generation_id":"g","file_path":"src/a.rs"}"#, None);
        assert_eq!((read.event, read.data["summary"].clone(), read.data["tool"].clone()), ("task_running", json!("Reading src/a.rs"), json!("Read")));
        assert_eq!(planned(r#"{"hook_event_name":"beforeReadFile","conversation_id":"c","generation_id":"g"}"#, None).data["summary"], json!("Reading a file"));
        let edit = planned(r#"{"hook_event_name":"afterFileEdit","conversation_id":"c","generation_id":"g","file_path":"src/a.rs"}"#, None);
        assert_eq!((edit.event, edit.data["summary"].clone(), edit.data["claudeHook"].clone()), ("task_running", json!("Edited src/a.rs"), json!("PostToolUse")));
        assert_eq!(planned(r#"{"hook_event_name":"afterFileEdit","conversation_id":"c","generation_id":"g"}"#, None).data["summary"], json!("Cursor edited a file"));
    }

    #[test]
    fn an_event_in_the_middle_of_a_turn_only_fills_in_a_missing_prompt() {
        let p = planned(r#"{"hook_event_name":"beforeReadFile","conversation_id":"c","generation_id":"g","file_path":"a"}"#, Some("First prompt"));
        assert_eq!(p.data["prompt"], json!("First prompt"));
        assert_eq!(p.data["claudeHook"], json!("PreToolUse"), "so it is not taken for the user's latest prompt");
        assert!(planned(r#"{"hook_event_name":"beforeReadFile","conversation_id":"c","generation_id":"g","file_path":"a"}"#, None).data.get("prompt").is_none());
    }

    #[test]
    fn stop_completes_the_turn_and_says_how_it_ended() {
        for (status, summary) in [(r#""status":"error""#, "Cursor encountered an error."), (r#""status":"aborted""#, "Cursor task was aborted."), (r#""status":"completed""#, "Cursor completed the turn."), (r#""x":1"#, "Cursor completed the turn.")] {
            let p = planned(&format!(r#"{{"hook_event_name":"stop","conversation_id":"c","generation_id":"g",{}}}"#, status), None);
            assert_eq!(p.event, "task_completed");
            assert_eq!((p.data["summary"].clone(), p.data["claudeHook"].clone()), (json!(summary), json!("Stop")));
        }
    }

    #[test]
    fn the_planned_data_is_what_the_bridge_record_reads() {
        // the plan's keys, absorbed by the bridge's record exactly as for the Claude Code family
        let mut meta = cc::ClaudeMeta::default();
        let start = planned(r#"{"hook_event_name":"beforeSubmitPrompt","conversation_id":"c","generation_id":"g","prompt":"Fix it","transcript_path":"/t.jsonl"}"#, None);
        meta.absorb(waitplay_core::AgentEvent::TaskStarted, &start.data, 1_000);
        assert_eq!((meta.initial_prompt.as_deref(), meta.last_prompt.as_deref(), meta.transcript.as_deref()), (Some("Fix it"), Some("Fix it"), Some("/t.jsonl")));
        let run = planned(r#"{"hook_event_name":"beforeShellExecution","conversation_id":"c","generation_id":"g","command":"npm test"}"#, None);
        meta.absorb(waitplay_core::AgentEvent::TaskRunning, &run.data, 1_100);
        assert_eq!((meta.tool_preview.as_deref(), meta.summary.as_deref()), (Some("npm test"), Some("Running: npm test")));
        let done = planned(r#"{"hook_event_name":"stop","conversation_id":"c","generation_id":"g"}"#, None);
        meta.absorb(waitplay_core::AgentEvent::TaskCompleted, &done.data, 1_200);
        assert_eq!((meta.tool_preview, meta.summary.as_deref()), (None, Some("Cursor completed the turn.")));
    }

    #[test]
    fn the_positional_spelling_still_goes_to_the_old_hook() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for word in ["start", "tool", "stop", "complete"] {
            assert!(is_positional(&args(&[word, "x"])), "{}", word);
        }
        assert!(!is_positional(&args(&[])));
        assert!(!is_positional(&args(&["beat", "--session=s"])));
        assert!(!is_positional(&args(&["--source"])));
    }

    #[test]
    fn model_and_events_round_trip() {
        for e in [Event::BeforeSubmitPrompt, Event::BeforeShellExecution, Event::BeforeMcpExecution, Event::BeforeReadFile, Event::AfterFileEdit, Event::Stop] {
            assert_eq!(Event::parse(e.name()), Some(e));
        }
        let mut p = Payload::new(Event::Stop, "c", "g", &[]);
        assert_eq!(model_of(&p), None);
        p.model = Some("claude-4.6-opus".into());
        assert_eq!(model_of(&p), Some(json!("claude-4.6-opus")));
    }
}
