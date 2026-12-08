// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! What a Claude Code hook payload means, shared by the hook, the bridge and the app: tool and notification previews, the wording of
//! permission requests, Claude's own permission updates ("always allow ..."), the `AskUserQuestion` tool's questions, the folder and
//! branch a session works in, and the small record of what a session is doing ([`ClaudeMeta`]).
//!
//! Port of `ClaudeHooks.swift` (payload helpers, `ClaudePermissionUpdate`, `ClaudeHookOutputEncoder`), `WorkspaceNameResolver`,
//! `HexEscapedUTF8` and the metadata merging of `BridgeServer.swift`. Everything here is pure (or reads a few small files) and tested.

use crate::protocol::AgentEvent;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::Path;

/// What the installers register in Claude Code's `settings.json`: (hook event, the `waitplay-hook claude-code` argument, tool matcher).
/// Every hook event Open Island registers (`ClaudeHookInstaller.eventSpecs`); the same table on Windows and on macOS.
pub const INSTALL_EVENTS: [(&str, &str, Option<&str>); 14] = [
    ("UserPromptSubmit", "start", None),
    ("SessionStart", "session_start", None),
    ("SessionEnd", "end", None),
    ("Stop", "stop", None),
    ("StopFailure", "stop_failure", None),
    ("SubagentStart", "subagent_start", None),
    ("SubagentStop", "subagent_stop", None),
    ("Notification", "notify", Some("*")),
    ("PreToolUse", "tool", Some("*")),
    ("PermissionRequest", "permission", Some("*")),
    ("PostToolUse", "tool_done", Some("*")),
    ("PostToolUseFailure", "tool_failed", Some("*")),
    ("PermissionDenied", "denied", Some("*")),
    ("PreCompact", "compact", None),
];

/// How long Claude Code lets the `PermissionRequest` hook wait for the user (seconds): a little more than the hook itself waits (300 s),
/// so the hook always gives up first and Claude falls back to its own prompt.
pub const PERMISSION_TIMEOUT_SECS: u32 = 330;

// ───────────────────────────────────────────────────────────────── text previews

/// `value` on one line (all runs of white space become one space) and at most `limit` characters; the cut ends with "…".
/// `None` for an empty text.
pub fn clipped(value: &str, limit: usize) -> Option<String> {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= limit {
        return Some(collapsed);
    }
    let head: String = collapsed.chars().take(limit.saturating_sub(1)).collect();
    Some(format!("{}\u{2026}", head))
}

/// Open Island's `stringValue(for:)`: a JSON value as one line of text, object keys in sorted order.
pub fn string_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(a) => format!("[{}]", a.iter().map(string_value).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            format!("{{{}}}", keys.iter().map(|k| format!("{}: {}", k, string_value(&o[*k]))).collect::<Vec<_>>().join(", "))
        }
    }
}

/// The preview limit Claude's rows use.
pub const PREVIEW_CHARS: usize = 110;

/// What a tool call is about, in a few words: for an object input the most telling field (the command, the file, the pattern, ...),
/// else the whole input as text.
pub fn tool_input_preview(input: Option<&Value>) -> Option<String> {
    let input = input?;
    if let Value::Object(o) = input {
        for key in ["command", "file_path", "pattern", "query", "prompt", "description", "skill", "url"] {
            if let Some(s) = o.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                return clipped(s, PREVIEW_CHARS);
            }
        }
    }
    clipped(&string_value(input), PREVIEW_CHARS)
}

pub fn tool_response_preview(response: Option<&Value>) -> Option<String> {
    clipped(&string_value(response?), PREVIEW_CHARS)
}

/// Title and message of a notification, joined.
pub fn notification_preview(title: Option<&str>, message: Option<&str>) -> Option<String> {
    let parts: Vec<&str> = [title, message].into_iter().flatten().map(str::trim).filter(|s| !s.is_empty()).collect();
    clipped(&parts.join(" \u{b7} "), PREVIEW_CHARS)
}

/// The notifications that only say "I am idle" (they follow a finished turn and must not look like a request).
pub fn is_idle_notification(notification_type: Option<&str>, subtype: Option<&str>) -> bool {
    [notification_type, subtype].into_iter().flatten().map(|s| s.trim().to_lowercase()).any(|s| s == "idle_prompt" || s == "away_summary")
}

// ───────────────────────────────────────────────────────────────── permission requests

pub fn permission_request_title(tool: Option<&str>) -> String {
    match tool {
        Some("ExitPlanMode") => "Exit plan mode".into(),
        Some("AskUserQuestion") => "Answer Claude's questions".into(),
        Some(t) => format!("Allow {}", t),
        None => "Allow Claude tool".into(),
    }
}

/// One line for the card: the plan, the question, the notification, or what the tool wants.
pub fn permission_request_summary(tool: Option<&str>, input: Option<&Value>, notification: Option<&str>) -> String {
    if tool == Some("ExitPlanMode") {
        return "Claude wants to exit plan mode and start implementation.".into();
    }
    if let Some(prompt) = question_prompt(tool, input) {
        return prompt.title;
    }
    if let Some(n) = notification {
        return n.to_string();
    }
    match tool {
        Some(t) => format!("Claude wants to run {}.", t),
        None => "Claude needs permission to continue.".into(),
    }
}

/// The file or folder a request is about: an explicit path field, else the preview, else the working folder.
pub fn permission_affected_path(input: Option<&Value>, cwd: &str) -> String {
    if let Some(Value::Object(o)) = input {
        for key in ["file_path", "path", "notebook_path", "target_file", "working_directory"] {
            if let Some(s) = o.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                return s.to_string();
            }
        }
    }
    tool_input_preview(input).filter(|p| !p.is_empty()).unwrap_or_else(|| cwd.to_string())
}

// ───────────────────────────────────────────────────────────────── permission updates (always-allow rules)

const DESTINATIONS: [&str; 5] = ["userSettings", "projectSettings", "localSettings", "session", "cliArg"];
const MODES: [&str; 6] = ["default", "acceptEdits", "plan", "dontAsk", "bypassPermissions", "auto"];
const BEHAVIORS: [&str; 3] = ["allow", "deny", "ask"];

/// A change to Claude's permissions that Claude proposes along with a request ("always allow `npm test` in this project") and that is
/// handed back, unchanged, when the user accepts it. `raw` is what Claude sent; the other fields are what the button says.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionUpdate {
    pub raw: Value,
    pub label: String,
}

fn action_verb(tool: &str) -> String {
    match tool {
        "Read" => "reading from".into(),
        "Write" | "Edit" => "writing to".into(),
        "Bash" => "running".into(),
        "Glob" | "Grep" => "searching".into(),
        other => other.to_lowercase(),
    }
}

fn shortened_path(rule_content: Option<&str>) -> Option<String> {
    let content = rule_content.filter(|c| !c.is_empty())?;
    let mut path = content.trim_start_matches('/').to_string();
    if let Some(stripped) = path.strip_suffix("/**") {
        path = stripped.to_string();
    }
    (!path.is_empty()).then(|| path + "/")
}

fn scope_label(destination: &str) -> &'static str {
    match destination {
        "projectSettings" => "from this project",
        "userSettings" => "globally",
        "session" => "for this session",
        _ => "",
    }
}

impl PermissionUpdate {
    /// `None` when `raw` is not one of the six update shapes Claude Code defines (a forged or newer shape is never passed back).
    pub fn parse(raw: &Value) -> Option<PermissionUpdate> {
        let o = raw.as_object()?;
        let kind = o.get("type")?.as_str()?;
        let destination = o.get("destination")?.as_str().filter(|d| DESTINATIONS.contains(d))?;
        let rules = || -> Option<Vec<(String, Option<String>)>> {
            o.get("rules")?
                .as_array()?
                .iter()
                .map(|r| {
                    let tool = r.get("toolName")?.as_str()?.to_string();
                    Some((tool, r.get("ruleContent").and_then(Value::as_str).map(str::to_string)))
                })
                .collect()
        };
        let behavior_ok = || o.get("behavior").and_then(Value::as_str).is_some_and(|b| BEHAVIORS.contains(&b));
        let label = match kind {
            "addRules" | "replaceRules" | "removeRules" => {
                let rules = rules()?;
                if !behavior_ok() {
                    return None;
                }
                match kind {
                    "addRules" => match rules.first() {
                        None => "Yes, always allow".to_string(),
                        Some((tool, content)) => {
                            let scope = scope_label(destination);
                            match shortened_path(content.as_deref()) {
                                Some(path) => {
                                    let action = action_verb(tool);
                                    if scope.is_empty() {
                                        format!("Yes, allow {} {}", action, path)
                                    } else {
                                        format!("Yes, allow {} {} {}", action, path, scope)
                                    }
                                }
                                None if scope.is_empty() => format!("Yes, always allow {}", tool),
                                None => format!("Yes, always allow {} {}", tool, scope),
                            }
                        }
                    },
                    "replaceRules" => "Update Rules".to_string(),
                    _ => "Remove Rules".to_string(),
                }
            }
            "setMode" => {
                let mode = o.get("mode")?.as_str().filter(|m| MODES.contains(m))?;
                match mode {
                    "acceptEdits" => "Yes, manually approve edits",
                    "bypassPermissions" | "dontAsk" => "Yes, and bypass permissions",
                    "plan" => "Plan Mode",
                    "default" => "Manual Mode",
                    _ => "Auto Mode",
                }
                .to_string()
            }
            "addDirectories" | "removeDirectories" => {
                if !o.get("directories")?.as_array()?.iter().all(Value::is_string) {
                    return None;
                }
                if kind == "addDirectories" { "Add Directories" } else { "Remove Directories" }.to_string()
            }
            _ => return None,
        };
        Some(PermissionUpdate { raw: raw.clone(), label })
    }

    /// The updates of a hook payload's `permission_suggestions`; entries that are not valid updates are skipped.
    pub fn parse_list(suggestions: Option<&Value>) -> Vec<PermissionUpdate> {
        suggestions.and_then(Value::as_array).map(|a| a.iter().filter_map(PermissionUpdate::parse).collect()).unwrap_or_default()
    }
}

// ───────────────────────────────────────────────────────────────── the answer Claude reads

/// What the hook prints for a `PermissionRequest`.
#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    Allow { updated_input: Option<Value>, updated_permissions: Vec<Value> },
    Deny { message: Option<String>, interrupt: bool },
}

/// `ClaudeHookOutputEncoder` for a permission request: one JSON line, keys sorted.
pub fn permission_output(decision: &Decision) -> String {
    let mut d = Map::new();
    match decision {
        Decision::Allow { updated_input, updated_permissions } => {
            d.insert("behavior".into(), json!("allow"));
            if let Some(i) = updated_input {
                d.insert("updatedInput".into(), i.clone());
            }
            if !updated_permissions.is_empty() {
                d.insert("updatedPermissions".into(), Value::Array(updated_permissions.clone()));
            }
        }
        Decision::Deny { message, interrupt } => {
            d.insert("behavior".into(), json!("deny"));
            if let Some(m) = message {
                d.insert("message".into(), json!(m));
            }
            if *interrupt {
                d.insert("interrupt".into(), json!(true));
            }
        }
    }
    json!({ "continue": true, "suppressOutput": true, "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": Value::Object(d) } }).to_string()
}

// ───────────────────────────────────────────────────────────────── AskUserQuestion

#[derive(Clone, Debug, PartialEq)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuestionItem {
    pub question: String,
    pub header: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuestionPrompt {
    pub title: String,
    pub questions: Vec<QuestionItem>,
}

/// Claude Code's `AskUserQuestion`: its questions with their options. Claude adds "Other" itself (free text), so it is not listed.
/// A question without options is dropped; `None` when none is left.
pub fn question_prompt(tool: Option<&str>, input: Option<&Value>) -> Option<QuestionPrompt> {
    if tool != Some("AskUserQuestion") {
        return None;
    }
    let raw = input?.get("questions")?.as_array()?;
    let questions: Vec<QuestionItem> = raw
        .iter()
        .filter_map(|q| {
            let question = q.get("question")?.as_str()?.to_string();
            let options: Vec<QuestionOption> = q
                .get("options")?
                .as_array()?
                .iter()
                .filter_map(|o| Some(QuestionOption { label: o.get("label")?.as_str()?.to_string(), description: o.get("description").and_then(Value::as_str).unwrap_or("").to_string() }))
                .collect();
            (!options.is_empty()).then(|| QuestionItem {
                question,
                header: q.get("header").and_then(Value::as_str).unwrap_or("").to_string(),
                options,
                multi_select: q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect();
    if questions.is_empty() {
        return None;
    }
    let title = if questions.len() == 1 { questions[0].question.clone() } else { format!("Claude has {} questions for you.", questions.len()) };
    Some(QuestionPrompt { title, questions })
}

/// The tool input with the user's answers added (`answers`: question text to the chosen label, several labels joined by ", ", or
/// free text), which is how Claude Code takes the answers: as the tool's own input.
pub fn merged_question_input(input: Option<&Value>, answers: &[(String, String)]) -> Value {
    let answers: Map<String, Value> = answers.iter().map(|(q, a)| (q.clone(), Value::String(a.clone()))).collect();
    match input {
        Some(Value::Object(o)) => {
            let mut updated = o.clone();
            updated.insert("answers".into(), Value::Object(answers));
            Value::Object(updated)
        }
        _ => json!({ "answers": Value::Object(answers) }),
    }
}

// ───────────────────────────────────────────────────────────────── tasks and subagents

/// The id Claude Code gave a task in the response of its `TaskCreate` tool: `{"task": {"id": "7"}}`, a top-level `taskId`/`task_id`/`id`,
/// or text like "Task #7 created successfully".
pub fn real_task_id(response: Option<&Value>) -> Option<String> {
    let id = match response? {
        Value::Object(o) => {
            let nested = o.get("task").and_then(Value::as_object).and_then(|t| t.get("id").or_else(|| t.get("taskId")));
            match nested {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Number(n)) => n.as_i64().map(|i| i.to_string()).or_else(|| n.as_f64().map(|f| (f as i64).to_string())),
                _ => ["taskId", "task_id", "id"].iter().find_map(|k| o.get(*k).and_then(Value::as_str)).map(str::to_string),
            }
        }
        Value::String(s) => {
            let after = s.split_once("Task #").map(|(_, rest)| rest.split_whitespace().next().unwrap_or("").to_string());
            match after {
                Some(a) if !a.is_empty() => Some(a),
                _ => {
                    let t = s.trim();
                    (!t.is_empty()).then(|| t.to_string())
                }
            }
        }
        _ => None,
    };
    id.filter(|i| !i.is_empty())
}

// ───────────────────────────────────────────────────────────────── folder and branch

/// `\xHH` byte escapes of non-ASCII bytes (some tools print non-ASCII paths that way) turned back into the UTF-8 text they stand for;
/// anything else, and text whose escapes do not form UTF-8, is returned unchanged. ASCII escapes stay as they are: in `C:\build\x64`
/// the `\x64` is a folder name, not the letter `d`.
pub fn decode_hex_escaped(input: &str) -> String {
    let trimmed = strip_bytes_literal(input);
    if !(trimmed.contains("\\x") || trimmed.contains("\\X")) {
        return input.to_string();
    }
    match decode_escapes(trimmed) {
        Some(s) if !s.is_empty() => s,
        _ => input.to_string(),
    }
}

fn strip_bytes_literal(input: &str) -> &str {
    for (open, close) in [("b'", "'"), ("b\"", "\"")] {
        if input.chars().count() >= 3 && input.starts_with(open) && input.ends_with(close) {
            return &input[open.len()..input.len() - close.len()];
        }
    }
    input
}

fn decode_escapes(input: &str) -> Option<String> {
    let b = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let (mut i, mut saw) = (0, false);
    while i < b.len() {
        if b[i] == b'\\' && i + 4 <= b.len() && matches!(b[i + 1], b'x' | b'X') {
            if let Some(byte) = std::str::from_utf8(&b[i + 2..i + 4]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()).filter(|byte| *byte >= 0x80) {
                out.push(byte);
                saw = true;
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    if !saw {
        return None;
    }
    String::from_utf8(out).ok()
}

/// `\` as `/`, `.` and `..` resolved, no trailing slash: enough to find a marker folder or the last component of a working directory.
fn standardized(cwd: &str) -> String {
    let unified = cwd.replace('\\', "/");
    let absolute = unified.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for p in unified.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{}", joined)
    } else {
        joined
    }
}

const WORKTREE_MARKERS: [&str; 2] = ["/.claude/worktrees/", "/.git/worktrees/"];

fn last_component(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// The project a working directory belongs to: its last folder, or for a Claude/git worktree the folder the worktree hangs off.
pub fn workspace_name(cwd: &str) -> String {
    let path = standardized(&decode_hex_escaped(cwd));
    // the marker sits between two folders: look for it with the trailing slash that standardizing removed
    let probe = format!("{}/", path);
    for marker in WORKTREE_MARKERS {
        if let Some(at) = probe.find(marker) {
            let name = decode_hex_escaped(last_component(&path[..at]));
            if !name.is_empty() {
                return name;
            }
        }
    }
    let name = decode_hex_escaped(last_component(&path));
    if name.is_empty() {
        "Workspace".into()
    } else {
        name
    }
}

/// The branch of a Claude worktree, from its folder name (`feat+x` is `feat/x`).
pub fn worktree_branch(cwd: &str) -> Option<String> {
    let path = standardized(cwd);
    let probe = format!("{}/", path);
    for marker in WORKTREE_MARKERS {
        if let Some(at) = probe.find(marker) {
            // only the folder under the marker names the worktree: a session in its subfolder (`.../feat+x/src`) is still on `feat/x`
            let rest = probe[at + marker.len()..].trim_matches('/').split('/').next().unwrap_or("").replace('+', "/");
            return (!rest.is_empty()).then_some(rest);
        }
    }
    None
}

/// The branch checked out in the repository `cwd` belongs to (a worktree path first, else `.git/HEAD`, following a `.git` file's
/// `gitdir:` for worktrees and submodules); `None` for a detached head or no repository.
pub fn git_branch(cwd: &str) -> Option<String> {
    if let Some(b) = worktree_branch(cwd) {
        return Some(b);
    }
    let mut dir = std::path::PathBuf::from(cwd);
    loop {
        let git = dir.join(".git");
        if git.is_dir() {
            return branch_from_head(&git.join("HEAD"));
        }
        if git.is_file() {
            let text = std::fs::read_to_string(&git).ok()?;
            let t = text.trim();
            if t.to_lowercase().starts_with("gitdir:") {
                let raw = t["gitdir:".len()..].trim();
                if !raw.is_empty() {
                    let gd = if Path::new(raw).is_absolute() { std::path::PathBuf::from(raw) } else { dir.join(raw) };
                    return branch_from_head(&gd.join("HEAD"));
                }
            }
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn branch_from_head(head: &Path) -> Option<String> {
    let text = std::fs::read_to_string(head).ok()?;
    let branch = text.trim().strip_prefix("ref: refs/heads/")?;
    (!branch.is_empty()).then(|| branch.to_string())
}

// ───────────────────────────────────────────────────────────────── what a hook event says in words

/// The sentence of a hook event that has nothing better to say (`implicitStartSummary`).
pub fn implicit_summary(hook: &str, source: Option<&str>, tool: Option<&str>, workspace: &str) -> String {
    let t = tool.unwrap_or("a tool");
    match hook {
        "SessionStart" => match source {
            Some("resume") => format!("Resumed Claude session in {}.", workspace),
            Some("clear") => format!("Cleared Claude context in {}.", workspace),
            Some("compact") => format!("Compacted Claude context in {}.", workspace),
            _ => format!("Started Claude session in {}.", workspace),
        },
        "UserPromptSubmit" => format!("Claude received a new prompt in {}.", workspace),
        "PreToolUse" => format!("Claude is preparing {} in {}.", t, workspace),
        "PostToolUse" => format!("Claude finished {} in {}.", t, workspace),
        "PostToolUseFailure" => format!("Claude hit a tool error in {}.", workspace),
        "PermissionRequest" => format!("Claude needs approval in {}.", workspace),
        "PermissionDenied" => format!("Claude permission was denied in {}.", workspace),
        "Notification" => format!("Claude sent a notification in {}.", workspace),
        "Stop" => format!("Claude completed a turn in {}.", workspace),
        "StopFailure" => format!("Claude failed to finish a turn in {}.", workspace),
        "SubagentStart" => format!("Claude started a subagent in {}.", workspace),
        "SubagentStop" => format!("Claude finished a subagent in {}.", workspace),
        "PreCompact" => format!("Claude is compacting the conversation in {}.", workspace),
        _ => format!("Claude session ended in {}.", workspace),
    }
}

// ───────────────────────────────────────────────────────────────── what a session is doing

/// A subagent that is running for a session.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Subagent {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub started_at: i64,
}

/// One entry of the task list Claude keeps with its `TaskCreate` / `TaskUpdate` tools.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Task {
    pub id: String,
    pub title: String,
    /// "pending", "in_progress" or "completed".
    pub status: String,
}

/// What the bridge knows about a Claude Code session beyond its status: the words (prompt, last answer, what it is doing), the mode,
/// the branch, the subagents and tasks that are open. Local only: it never leaves the machine (see `ws::sanitize_session`) and is not
/// written to disk by the bridge.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    /// The latest thing that happened, one line ("Running Bash: npm test", "Read finished: ...").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// What the running tool is about (the command, the file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    /// "claude-desktop" or "cli": where Claude Code runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<Subagent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<Task>,
}

/// A subagent that was started this long ago and never stopped is dropped (its stop hook was lost).
pub const SUBAGENT_STALE_MS: i64 = 3 * 60 * 1000;
/// Tasks kept per session.
pub const MAX_TASKS: usize = 30;
const MAX_SUBAGENTS: usize = 16;
const MAX_TEXT: usize = 300;

fn text(data: &Map<String, Value>, key: &str, max: usize) -> Option<String> {
    data.get(key).and_then(Value::as_str).map(|s| s.chars().take(max).collect::<String>()).filter(|s| !s.trim().is_empty())
}

/// The hook events after which no tool is running any more.
fn ends_tool(hook: &str) -> bool {
    matches!(hook, "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" | "Stop" | "StopFailure" | "SessionEnd")
}

impl ClaudeMeta {
    pub fn is_empty(&self) -> bool {
        *self == ClaudeMeta::default()
    }

    /// Merges what one hook event says (`data` of the event as `waitplay-hook claude-code` writes it; `event` is the bridge event it
    /// became) into the record, like `mergedClaudeMetadata` and the subagent / task bookkeeping of the Open Island bridge.
    pub fn absorb(&mut self, event: AgentEvent, data: &Map<String, Value>, now: i64) {
        let hook = data.get("claudeHook").and_then(Value::as_str).unwrap_or("");
        if let Some(t) = text(data, "transcript", 400) {
            self.transcript = Some(t);
        }
        if let Some(p) = text(data, "prompt", MAX_TEXT) {
            if self.initial_prompt.is_none() {
                self.initial_prompt = Some(p.clone());
            }
            if hook == "UserPromptSubmit" || hook.is_empty() || event == AgentEvent::TaskStarted {
                self.last_prompt = Some(p);
            } else if self.last_prompt.is_none() {
                self.last_prompt = Some(p);
            }
        }
        if let Some(m) = text(data, "lastMessage", MAX_TEXT) {
            self.last_message = Some(m);
        }
        if let Some(s) = text(data, "summary", MAX_TEXT) {
            self.summary = Some(s);
        }
        if let Some(t) = text(data, "toolPreview", 200) {
            self.tool_preview = Some(t);
        } else if ends_tool(hook) {
            self.tool_preview = None;
        }
        for (key, slot) in [("permissionMode", &mut self.permission_mode), ("source", &mut self.source), ("branch", &mut self.branch), ("entrypoint", &mut self.entrypoint)] {
            if let Some(v) = text(data, key, 80) {
                *slot = Some(v);
            }
        }
        // a turn that is over has no subagent left
        if matches!(hook, "Stop" | "StopFailure" | "SessionEnd") {
            self.subagents.clear();
        }
        self.subagents.retain(|s| now - s.started_at <= SUBAGENT_STALE_MS);
        if let Some(sub) = data.get("subagent").and_then(Value::as_object) {
            if let Some(id) = text(sub, "id", 80) {
                self.subagents.retain(|s| s.id != id);
                if sub.get("action").and_then(Value::as_str) == Some("start") && self.subagents.len() < MAX_SUBAGENTS {
                    self.subagents.push(Subagent { id, agent_type: text(sub, "type", 60), description: text(sub, "description", 120), started_at: now });
                }
            }
        }
        if let Some(task) = data.get("task").and_then(Value::as_object) {
            self.apply_task(task);
        }
    }

    fn apply_task(&mut self, task: &Map<String, Value>) {
        let id = text(task, "id", 80);
        let valid = |s: &str| matches!(s, "pending" | "in_progress" | "completed");
        match task.get("op").and_then(Value::as_str) {
            Some("create") => {
                let (Some(id), Some(title)) = (id, text(task, "title", 160)) else { return };
                if self.tasks.iter().any(|t| t.id == id) || self.tasks.len() >= MAX_TASKS {
                    return;
                }
                let status = text(task, "status", 20).filter(|s| valid(s)).unwrap_or_else(|| "pending".into());
                self.tasks.push(Task { id, title, status });
            }
            Some("update") => {
                let (Some(id), Some(status)) = (id, text(task, "status", 20).filter(|s| valid(s))) else { return };
                if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
                    t.status = status;
                }
            }
            // the id a task was given when it was created is replaced by the real one once TaskCreate answered
            Some("rename") => {
                let (Some(from), Some(to)) = (id, text(task, "to", 80)) else { return };
                if self.tasks.iter().any(|t| t.id == to) {
                    return;
                }
                if let Some(t) = self.tasks.iter_mut().find(|t| t.id == from) {
                    t.id = to;
                }
            }
            _ => {}
        }
    }

    /// A subagent finished according to the transcript (see `claude_transcript`): its id goes.
    pub fn finish_subagents(&mut self, ids: &[String]) -> bool {
        let before = self.subagents.len();
        self.subagents.retain(|s| !ids.contains(&s.id));
        before != self.subagents.len()
    }

    /// (done, total) of the task list.
    pub fn task_counts(&self) -> (usize, usize) {
        (self.tasks.iter().filter(|t| t.status == "completed").count(), self.tasks.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn previews_pick_the_telling_field_and_stay_on_one_line() {
        assert_eq!(tool_input_preview(Some(&json!({"command": "npm test\n  --watch", "description": "x"}))).as_deref(), Some("npm test --watch"));
        assert_eq!(tool_input_preview(Some(&json!({"file_path": "/a/b.rs", "pattern": "x"}))).as_deref(), Some("/a/b.rs"));
        assert_eq!(tool_input_preview(Some(&json!({"zzz": 1, "aaa": "b"}))).as_deref(), Some("{aaa: b, zzz: 1}"));
        assert_eq!(tool_input_preview(Some(&json!("plain"))).as_deref(), Some("plain"));
        assert_eq!(tool_input_preview(None), None);
        let long = "y".repeat(200);
        let p = tool_input_preview(Some(&json!({ "command": long }))).unwrap();
        assert_eq!(p.chars().count(), PREVIEW_CHARS);
        assert!(p.ends_with('\u{2026}'));
        assert_eq!(clipped("   \n\t ", 10), None);
        assert_eq!(string_value(&json!([1, "a", null, true])), "[1, a, null, true]");
        assert_eq!(tool_response_preview(Some(&json!({"b": 2, "a": {"c": 1}}))).as_deref(), Some("{a: {c: 1}, b: 2}"));
    }

    #[test]
    fn notifications_join_title_and_message_and_idle_ones_are_recognised() {
        assert_eq!(notification_preview(Some(" Heads up "), Some("Claude needs you")).as_deref(), Some("Heads up \u{b7} Claude needs you"));
        assert_eq!(notification_preview(None, Some("  ")), None);
        assert!(is_idle_notification(Some(" Idle_Prompt "), None));
        assert!(is_idle_notification(None, Some("away_summary")));
        assert!(!is_idle_notification(Some("permission_prompt"), None));
    }

    #[test]
    fn requests_have_their_titles_and_paths() {
        assert_eq!(permission_request_title(Some("ExitPlanMode")), "Exit plan mode");
        assert_eq!(permission_request_title(Some("Bash")), "Allow Bash");
        assert_eq!(permission_request_title(None), "Allow Claude tool");
        assert_eq!(permission_request_summary(Some("ExitPlanMode"), None, None), "Claude wants to exit plan mode and start implementation.");
        assert_eq!(permission_request_summary(Some("Bash"), None, Some("note")), "note");
        assert_eq!(permission_request_summary(Some("Bash"), None, None), "Claude wants to run Bash.");
        assert_eq!(permission_request_summary(None, None, None), "Claude needs permission to continue.");
        assert_eq!(permission_affected_path(Some(&json!({"file_path": "/x/y", "command": "c"})), "/cwd"), "/x/y");
        assert_eq!(permission_affected_path(Some(&json!({"command": "ls"})), "/cwd"), "ls");
        assert_eq!(permission_affected_path(None, "/cwd"), "/cwd");
    }

    #[test]
    fn suggested_rules_get_the_labels_claude_shows() {
        let add = |tool: &str, content: Value, dest: &str| PermissionUpdate::parse(&json!({"type": "addRules", "destination": dest, "behavior": "allow", "rules": [{"toolName": tool, "ruleContent": content}]})).unwrap().label;
        assert_eq!(add("Read", json!("/Users/me/project/**"), "projectSettings"), "Yes, allow reading from Users/me/project/ from this project");
        assert_eq!(add("Bash", json!(null), "session"), "Yes, always allow Bash for this session");
        assert_eq!(add("Edit", json!("/src/**"), "localSettings"), "Yes, allow writing to src/");
        assert_eq!(add("WebFetch", json!(null), "localSettings"), "Yes, always allow WebFetch");
        assert_eq!(add("Bash", json!(null), "userSettings"), "Yes, always allow Bash globally");
        let empty = PermissionUpdate::parse(&json!({"type": "addRules", "destination": "session", "behavior": "allow", "rules": []})).unwrap();
        assert_eq!(empty.label, "Yes, always allow");
        let mode = |m: &str| PermissionUpdate::parse(&json!({"type": "setMode", "destination": "session", "mode": m})).unwrap().label;
        assert_eq!(mode("acceptEdits"), "Yes, manually approve edits");
        assert_eq!(mode("bypassPermissions"), "Yes, and bypass permissions");
        assert_eq!(mode("plan"), "Plan Mode");
        assert_eq!(mode("default"), "Manual Mode");
        assert_eq!(mode("auto"), "Auto Mode");
        assert_eq!(PermissionUpdate::parse(&json!({"type": "addDirectories", "destination": "session", "directories": ["/a"]})).unwrap().label, "Add Directories");
        // shapes Claude does not define are never handed back
        assert!(PermissionUpdate::parse(&json!({"type": "rm-rf", "destination": "session"})).is_none());
        assert!(PermissionUpdate::parse(&json!({"type": "setMode", "destination": "nowhere", "mode": "plan"})).is_none());
        assert!(PermissionUpdate::parse(&json!({"type": "setMode", "destination": "session", "mode": "yolo"})).is_none());
        assert!(PermissionUpdate::parse(&json!({"type": "addRules", "destination": "session", "rules": []})).is_none());
        let list = PermissionUpdate::parse_list(Some(&json!([{"type": "setMode", "destination": "session", "mode": "plan"}, 5, {"type": "?"}])));
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn the_answer_claude_reads_matches_open_islands_encoder() {
        let deny: Value = serde_json::from_str(&permission_output(&Decision::Deny { message: Some("Permission denied in Open Island.".into()), interrupt: true })).unwrap();
        assert_eq!(deny["continue"], true);
        assert_eq!(deny["suppressOutput"], true);
        assert_eq!(deny["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
        assert_eq!(deny["hookSpecificOutput"]["decision"], json!({"behavior": "deny", "message": "Permission denied in Open Island.", "interrupt": true}));
        let allow: Value = serde_json::from_str(&permission_output(&Decision::Allow { updated_input: None, updated_permissions: vec![] })).unwrap();
        assert_eq!(allow["hookSpecificOutput"]["decision"], json!({"behavior": "allow"}));
        let rule = json!({"type": "setMode", "destination": "session", "mode": "acceptEdits"});
        let with: Value = serde_json::from_str(&permission_output(&Decision::Allow { updated_input: Some(json!({"a": 1})), updated_permissions: vec![rule.clone()] })).unwrap();
        assert_eq!(with["hookSpecificOutput"]["decision"]["updatedInput"], json!({"a": 1}));
        assert_eq!(with["hookSpecificOutput"]["decision"]["updatedPermissions"], json!([rule]));
        assert!(permission_output(&Decision::Deny { message: None, interrupt: false }).contains(r#""decision":{"behavior":"deny"}"#));
    }

    fn two_questions() -> Value {
        json!({"questions": [
            {"question": "Which database?", "header": "DB", "multiSelect": false, "options": [{"label": "Postgres", "description": "relational"}, {"label": "SQLite"}]},
            {"question": "Which extras?", "header": "Extras", "multiSelect": true, "options": [{"label": "Auth"}, {"label": "Logs"}]},
            {"question": "No options", "header": "x", "options": []},
        ]})
    }

    #[test]
    fn questions_keep_every_askable_question_and_title_them() {
        let p = question_prompt(Some("AskUserQuestion"), Some(&two_questions())).unwrap();
        assert_eq!(p.questions.len(), 2, "a question without options is dropped");
        assert_eq!(p.title, "Claude has 2 questions for you.");
        assert!(p.questions[1].multi_select && !p.questions[0].multi_select);
        assert_eq!(p.questions[0].options[0], QuestionOption { label: "Postgres".into(), description: "relational".into() });
        assert_eq!(p.questions[0].options[1].description, "");
        let one = json!({"questions": [{"question": "Sure?", "options": [{"label": "Yes"}]}]});
        assert_eq!(question_prompt(Some("AskUserQuestion"), Some(&one)).unwrap().title, "Sure?");
        assert!(question_prompt(Some("Bash"), Some(&one)).is_none());
        assert!(question_prompt(Some("AskUserQuestion"), Some(&json!({"questions": []}))).is_none());
        assert!(question_prompt(Some("AskUserQuestion"), None).is_none());
        assert_eq!(permission_request_summary(Some("AskUserQuestion"), Some(&one), None), "Sure?");
    }

    #[test]
    fn answers_are_added_to_the_tool_input() {
        let input = two_questions();
        let merged = merged_question_input(Some(&input), &[("Which database?".into(), "SQLite".into()), ("Which extras?".into(), "Auth, Logs".into())]);
        assert_eq!(merged["answers"], json!({"Which database?": "SQLite", "Which extras?": "Auth, Logs"}));
        assert_eq!(merged["questions"], input["questions"]);
        assert_eq!(merged_question_input(None, &[("q".into(), "a".into())]), json!({"answers": {"q": "a"}}));
    }

    #[test]
    fn the_real_task_id_comes_out_of_whatever_claude_answered() {
        assert_eq!(real_task_id(Some(&json!({"task": {"id": "7", "subject": "x"}}))).as_deref(), Some("7"));
        assert_eq!(real_task_id(Some(&json!({"task": {"id": 12}}))).as_deref(), Some("12"));
        assert_eq!(real_task_id(Some(&json!({"taskId": "3"}))).as_deref(), Some("3"));
        assert_eq!(real_task_id(Some(&json!({"id": "9"}))).as_deref(), Some("9"));
        assert_eq!(real_task_id(Some(&json!("Task #7 created successfully"))).as_deref(), Some("7"));
        assert_eq!(real_task_id(Some(&json!(" 42 "))).as_deref(), Some("42"));
        assert_eq!(real_task_id(Some(&json!("  "))), None);
        assert_eq!(real_task_id(Some(&json!(5))), None);
        assert_eq!(real_task_id(None), None);
    }

    #[test]
    fn escaped_paths_are_decoded_and_plain_ones_left_alone() {
        let escaped = r"\xe8\xa8\xba\xe7\x99\x82\xe5\xa0\xb1\xe9\x85\xacAI\xe7\xa0\x94\xe7\xa9\xb6\xe6\x89\x80";
        assert_eq!(decode_hex_escaped(escaped), "診療報酬AI研究所");
        assert_eq!(decode_hex_escaped(&format!("/Users/me/Library/CloudStorage/Drive/{}", escaped)), "/Users/me/Library/CloudStorage/Drive/診療報酬AI研究所");
        assert_eq!(decode_hex_escaped(&format!("b'{}'", escaped)), "診療報酬AI研究所");
        assert_eq!(decode_hex_escaped("/Users/me/Documents/open-island"), "/Users/me/Documents/open-island");
        assert_eq!(decode_hex_escaped("診療報酬"), "診療報酬");
        assert_eq!(decode_hex_escaped(r"bad \xZZ escape"), r"bad \xZZ escape");
        assert_eq!(decode_hex_escaped(r"\xff\xfe"), r"\xff\xfe", "bytes that are not UTF-8 stay as they were");
        assert_eq!(decode_hex_escaped(r"C:\build\x64"), r"C:\build\x64", "an ASCII escape is a folder name, not a byte");
        assert_eq!(workspace_name(r"C:\build\x64"), "x64");
        assert_eq!(workspace_name(&format!("/Users/me/Drive/{}", escaped)), "診療報酬AI研究所");
    }

    #[test]
    fn the_workspace_is_the_project_even_inside_a_worktree() {
        assert_eq!(workspace_name("/tmp/demo-repo"), "demo-repo");
        assert_eq!(workspace_name(r"C:\Users\me\work\app\"), "app");
        assert_eq!(workspace_name("/tmp/open-island/.claude/worktrees/feat+v8-design"), "open-island");
        assert_eq!(workspace_name("/tmp/repo/.git/worktrees/x"), "repo");
        assert_eq!(workspace_name("/"), "Workspace");
        assert_eq!(workspace_name("/a/b/../c"), "c");
        assert_eq!(worktree_branch("/tmp/open-island/.claude/worktrees/feat+v8-design").as_deref(), Some("feat/v8-design"));
        assert_eq!(worktree_branch("/tmp/open-island"), None);
        assert_eq!(worktree_branch("/tmp/open-island/.claude/worktrees/feat+v8-design/src/ui").as_deref(), Some("feat/v8-design"), "a subfolder is still the same worktree");
        assert_eq!(git_branch("/tmp/open-island/.claude/worktrees/feat+v8-design").as_deref(), Some("feat/v8-design"));
    }

    #[test]
    fn the_git_branch_is_read_from_head_and_from_a_worktrees_gitdir_file() {
        let root = std::env::temp_dir().join(format!("wp-claude-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src/deep")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feat/v8-engineering\n").unwrap();
        assert_eq!(git_branch(&repo.to_string_lossy()).as_deref(), Some("feat/v8-engineering"));
        assert_eq!(git_branch(&repo.join("src/deep").to_string_lossy()).as_deref(), Some("feat/v8-engineering"), "found from a subfolder");
        let worktree = root.join("worktree");
        let gitdir = root.join("repo.git/worktrees/feature");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(worktree.join(".git"), format!("gitdir: {}\n", gitdir.to_string_lossy())).unwrap();
        std::fs::write(gitdir.join("HEAD"), "ref: refs/heads/feature/ui\n").unwrap();
        assert_eq!(git_branch(&worktree.to_string_lossy()).as_deref(), Some("feature/ui"));
        std::fs::write(repo.join(".git/HEAD"), "0123456789abcdef\n").unwrap();
        assert_eq!(git_branch(&repo.to_string_lossy()), None, "a detached head has no branch");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_summaries_name_the_event() {
        assert_eq!(implicit_summary("SessionStart", Some("resume"), None, "app"), "Resumed Claude session in app.");
        assert_eq!(implicit_summary("SessionStart", None, None, "app"), "Started Claude session in app.");
        assert_eq!(implicit_summary("SessionStart", Some("compact"), None, "app"), "Compacted Claude context in app.");
        assert_eq!(implicit_summary("PreToolUse", None, Some("Bash"), "app"), "Claude is preparing Bash in app.");
        assert_eq!(implicit_summary("PostToolUse", None, None, "app"), "Claude finished a tool in app.");
        assert_eq!(implicit_summary("SessionEnd", None, None, "app"), "Claude session ended in app.");
    }

    #[test]
    fn the_session_record_follows_the_hook_events() {
        let mut m = ClaudeMeta::default();
        m.absorb(AgentEvent::TaskStarted, &obj(json!({"claudeHook": "UserPromptSubmit", "prompt": "Fix the flaky auth tests.", "transcript": "/t.jsonl", "permissionMode": "plan", "branch": "main"})), 1_000);
        m.absorb(AgentEvent::TaskRunning, &obj(json!({"claudeHook": "PreToolUse", "tool": "Bash", "toolPreview": "npm test", "summary": "Running Bash: npm test"})), 2_000);
        assert_eq!((m.initial_prompt.as_deref(), m.last_prompt.as_deref()), (Some("Fix the flaky auth tests."), Some("Fix the flaky auth tests.")));
        assert_eq!(m.tool_preview.as_deref(), Some("npm test"));
        m.absorb(AgentEvent::TaskStarted, &obj(json!({"claudeHook": "UserPromptSubmit", "prompt": "Second prompt"})), 2_500);
        assert_eq!((m.initial_prompt.as_deref(), m.last_prompt.as_deref()), (Some("Fix the flaky auth tests."), Some("Second prompt")), "the first prompt stays the title, the last one is the latest");
        m.absorb(AgentEvent::TaskRunning, &obj(json!({"claudeHook": "PostToolUse", "tool": "Bash", "summary": "Bash finished"})), 3_000);
        assert_eq!(m.tool_preview, None, "the tool is done");
        assert_eq!((m.permission_mode.as_deref(), m.transcript.as_deref(), m.branch.as_deref()), (Some("plan"), Some("/t.jsonl"), Some("main")), "what an event does not say is kept");
        m.absorb(AgentEvent::TaskCompleted, &obj(json!({"claudeHook": "Stop", "lastMessage": "All green."})), 4_000);
        assert_eq!(m.last_message.as_deref(), Some("All green."));
        assert_eq!(m.summary.as_deref(), Some("Bash finished"));
        assert!(!m.is_empty());
    }

    #[test]
    fn subagents_come_and_go_and_stale_ones_are_dropped() {
        let mut m = ClaudeMeta::default();
        let start = |id: &str| obj(json!({"claudeHook": "SubagentStart", "subagent": {"action": "start", "id": id, "type": "Explore", "description": "look around"}}));
        m.absorb(AgentEvent::TaskRunning, &start("a1"), 1_000);
        m.absorb(AgentEvent::TaskRunning, &start("a2"), 1_000);
        m.absorb(AgentEvent::TaskRunning, &start("a1"), 1_500);
        assert_eq!(m.subagents.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["a2", "a1"], "a repeated start replaces the entry");
        assert_eq!(m.subagents[0].agent_type.as_deref(), Some("Explore"));
        m.absorb(AgentEvent::TaskRunning, &obj(json!({"claudeHook": "SubagentStop", "subagent": {"action": "stop", "id": "a2"}})), 2_000);
        assert_eq!(m.subagents.len(), 1);
        // a subagent whose stop was lost is dropped by the next event after three minutes
        m.absorb(AgentEvent::TaskRunning, &obj(json!({"claudeHook": "PreToolUse"})), 1_500 + SUBAGENT_STALE_MS + 1);
        assert!(m.subagents.is_empty());
        m.absorb(AgentEvent::TaskRunning, &start("a3"), 10_000);
        assert!(!m.finish_subagents(&["zz".into()]));
        assert!(m.finish_subagents(&["a3".into()]));
        m.absorb(AgentEvent::TaskRunning, &start("a4"), 10_000);
        m.absorb(AgentEvent::TaskCompleted, &obj(json!({"claudeHook": "Stop"})), 10_100);
        assert!(m.subagents.is_empty(), "the turn is over");
    }

    #[test]
    fn the_task_list_follows_taskcreate_and_taskupdate() {
        let mut m = ClaudeMeta::default();
        let create = |id: &str, title: &str| obj(json!({"claudeHook": "PreToolUse", "task": {"op": "create", "id": id, "title": title}}));
        m.absorb(AgentEvent::TaskRunning, &create("tmp-1", "Write tests"), 1);
        m.absorb(AgentEvent::TaskRunning, &create("tmp-2", "Ship it"), 1);
        m.absorb(AgentEvent::TaskRunning, &create("tmp-2", "Ship it"), 1);
        assert_eq!(m.tasks.len(), 2, "the same creation twice is one task");
        m.absorb(AgentEvent::TaskRunning, &obj(json!({"task": {"op": "rename", "id": "tmp-1", "to": "7"}})), 2);
        m.absorb(AgentEvent::TaskRunning, &obj(json!({"task": {"op": "update", "id": "7", "status": "completed"}})), 3);
        m.absorb(AgentEvent::TaskRunning, &obj(json!({"task": {"op": "update", "id": "tmp-2", "status": "bogus"}})), 3);
        m.absorb(AgentEvent::TaskRunning, &obj(json!({"task": {"op": "update", "id": "nope", "status": "completed"}})), 3);
        assert_eq!(m.tasks, vec![Task { id: "7".into(), title: "Write tests".into(), status: "completed".into() }, Task { id: "tmp-2".into(), title: "Ship it".into(), status: "pending".into() }]);
        assert_eq!(m.task_counts(), (1, 2));
        for i in 0..40 {
            m.absorb(AgentEvent::TaskRunning, &create(&format!("t{}", i), "x"), 4);
        }
        assert_eq!(m.tasks.len(), MAX_TASKS);
    }
}
