// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Claude Code writes every conversation to a transcript (`~/.claude/projects/<folder>/<session id>.jsonl`, one JSON object per line).
//! Reading it tells what hooks do not: the sessions that were open before Vibe Play started (their first prompt, their last answer, what
//! tool they were in), the task notifications that say a subagent has finished, and how a resumed session reads.
//!
//! Port of `ClaudeTranscriptDiscovery.swift` and `ClaudeTaskNotification.swift`. Files are streamed in chunks (a heavy user's transcript
//! is hundreds of megabytes); a file past [`WHOLE_FILE_MAX`] is read at its start (the first prompt) and at its end (the latest state).

use crate::claude::{clipped, decode_hex_escaped, ClaudeMeta};
use crate::rfc3339;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Only transcripts written to this recently are looked at.
pub const MAX_AGE_MS: i64 = 86_400_000;
/// At most this many (the most recently written) transcripts are read.
pub const MAX_FILES: usize = 40;
/// A transcript up to this size is read whole.
pub const WHOLE_FILE_MAX: u64 = 4 * 1024 * 1024;
const HEAD_BYTES: u64 = 256 * 1024;
const TAIL_BYTES: u64 = 2 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;
/// Preview text of a prompt or an answer.
const TEXT_CHARS: usize = 140;

/// `~/.claude/projects` (or `$CLAUDE_CONFIG_DIR/projects`): where Claude Code keeps its transcripts.
pub fn default_root() -> Option<PathBuf> {
    crate::paths::claude_config_dir().map(|d| d.join("projects"))
}

/// What a transcript says about its session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recovered {
    pub session_id: String,
    pub cwd: String,
    /// "claude-desktop" or "cli": how Claude Code was started (the first value the transcript names).
    pub entrypoint: Option<String>,
    /// The time of the last record, else when the file was last written (ms since the epoch).
    pub updated_at: i64,
    pub initial_prompt: Option<String>,
    pub last_prompt: Option<String>,
    pub last_assistant: Option<String>,
    pub model: Option<String>,
    pub current_tool: Option<String>,
    pub current_tool_preview: Option<String>,
    pub transcript: String,
}

impl Recovered {
    /// The line a recovered session shows: its last answer, else its last prompt.
    pub fn summary(&self) -> Option<String> {
        self.last_assistant.clone().or_else(|| self.last_prompt.clone())
    }

    pub fn is_desktop(&self) -> bool {
        self.entrypoint.as_deref() == Some("claude-desktop")
    }

    pub fn to_meta(&self) -> ClaudeMeta {
        ClaudeMeta {
            initial_prompt: self.initial_prompt.clone(),
            last_prompt: self.last_prompt.clone(),
            last_message: self.last_assistant.clone(),
            summary: self.summary(),
            tool_preview: self.current_tool_preview.clone(),
            transcript: Some(self.transcript.chars().take(400).collect()),
            entrypoint: self.entrypoint.clone(),
            ..Default::default()
        }
    }
}

fn normalized_text(value: &str) -> Option<String> {
    clipped(value, TEXT_CHARS)
}

fn text_block(content: Option<&Value>) -> Option<String> {
    content?.as_array()?.iter().find_map(|b| {
        (b.get("type").and_then(Value::as_str) == Some("text")).then(|| b.get("text").and_then(Value::as_str)).flatten().and_then(normalized_text)
    })
}

fn prompt_text(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::String(s) => normalized_text(s),
        other => text_block(Some(other)),
    }
}

fn tool_result_ids(content: Option<&Value>) -> Vec<String> {
    content
        .and_then(Value::as_array)
        .map(|blocks| blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")).filter_map(|b| b.get("tool_use_id").and_then(Value::as_str).map(str::to_string)).collect())
        .unwrap_or_default()
}

/// (id, name, preview) of every `tool_use` block.
fn tool_uses(content: Option<&Value>) -> Vec<(String, String, Option<String>)> {
    content
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                .filter_map(|b| {
                    let name = b.get("name")?.as_str()?.to_string();
                    let id = b.get("id")?.as_str()?.to_string();
                    let preview = b.get("input").and_then(|i| match i {
                        Value::String(s) => normalized_text(s),
                        // the input as compact JSON with sorted keys (serde_json's maps are sorted)
                        other => normalized_text(&other.to_string()),
                    });
                    Some((id, name, preview))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The state a transcript's lines add up to.
struct Reading {
    out: Recovered,
    pending: Vec<(String, String, Option<String>)>,
}

impl Reading {
    fn line(&mut self, text: &str) {
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(text) else { return };
        let out = &mut self.out;
        if let Some(v) = o.get("sessionId").and_then(Value::as_str).filter(|v| !v.is_empty()) {
            out.session_id = v.to_string();
        }
        if let Some(v) = o.get("cwd").and_then(Value::as_str).filter(|v| !v.is_empty()) {
            // some transcripts dump a non-ASCII folder as `\xHH` byte escapes
            out.cwd = decode_hex_escaped(v);
        }
        // the first non-empty value stays: a later record must not overwrite how the session was started
        if out.entrypoint.is_none() {
            out.entrypoint = o.get("entrypoint").and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
        }
        if let Some(ms) = o.get("timestamp").and_then(Value::as_str).and_then(rfc3339::parse_ms) {
            out.updated_at = ms;
        }
        let message = o.get("message");
        let role = message.and_then(|m| m.get("role")).and_then(Value::as_str);
        let content = message.and_then(|m| m.get("content"));
        match role {
            Some("user") => {
                if let Some(p) = prompt_text(content) {
                    if out.initial_prompt.is_none() {
                        out.initial_prompt = Some(p.clone());
                    }
                    out.last_prompt = Some(p);
                }
                let ids = tool_result_ids(content);
                if !ids.is_empty() {
                    self.pending.retain(|(id, _, _)| !ids.contains(id));
                    match self.pending.last() {
                        None => {
                            out.current_tool = None;
                            out.current_tool_preview = None;
                        }
                        Some((_, name, preview)) => {
                            out.current_tool = Some(name.clone());
                            out.current_tool_preview = preview.clone();
                        }
                    }
                }
            }
            Some("assistant") => {
                if let Some(t) = text_block(content) {
                    out.last_assistant = Some(t);
                }
                if let Some(m) = message.and_then(|m| m.get("model")).and_then(Value::as_str).filter(|m| !m.is_empty()) {
                    out.model = Some(m.to_string());
                }
                let uses = tool_uses(content);
                if let Some((_, name, preview)) = uses.last() {
                    out.current_tool = Some(name.clone());
                    out.current_tool_preview = preview.clone();
                }
                self.pending.extend(uses);
            }
            _ => {
                if o.get("type").and_then(Value::as_str) == Some("summary") {
                    if let Some(s) = o.get("summary").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        out.last_assistant = Some(s.to_string());
                    }
                }
            }
        }
    }

    fn lines(&mut self, bytes: &[u8]) {
        for raw in bytes.split(|b| *b == b'\n') {
            if !raw.is_empty() {
                self.line(&String::from_utf8_lossy(raw));
            }
        }
    }
}

/// Reads the transcript at `path`. `fallback_ms` (the file's modification time) stands in for a missing timestamp. `None` when the file
/// cannot be read or never names a working folder.
pub fn parse_session(path: &Path, fallback_ms: i64) -> Option<Recovered> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut reading = Reading {
        out: Recovered {
            session_id: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            updated_at: fallback_ms,
            transcript: path.to_string_lossy().into_owned(),
            ..Default::default()
        },
        pending: Vec::new(),
    };
    if len <= WHOLE_FILE_MAX {
        // streamed: one chunk plus what has been learned is all that is ever in memory; a line cut by a chunk end is carried over
        let mut carry: Vec<u8> = Vec::new();
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            carry.extend_from_slice(&buf[..n]);
            if let Some(last_nl) = carry.iter().rposition(|b| *b == b'\n') {
                let rest = carry.split_off(last_nl + 1);
                reading.lines(&carry);
                carry = rest;
            }
        }
        // a last line written without its newline still counts
        reading.lines(&carry);
    } else {
        let mut head = vec![0u8; HEAD_BYTES as usize];
        let n = file.read(&mut head).ok()?;
        head.truncate(n);
        if let Some(last_nl) = head.iter().rposition(|b| *b == b'\n') {
            head.truncate(last_nl + 1);
        }
        reading.lines(&head);
        file.seek(SeekFrom::Start(len - TAIL_BYTES)).ok()?;
        let mut tail = Vec::with_capacity(TAIL_BYTES as usize);
        file.take(TAIL_BYTES).read_to_end(&mut tail).ok()?;
        // the first line of the tail is cut in the middle
        let from = tail.iter().position(|b| *b == b'\n').map_or(tail.len(), |i| i + 1);
        reading.lines(&tail[from..]);
    }
    let out = reading.out;
    (!out.cwd.is_empty()).then_some(out)
}

fn modified_ms(path: &Path) -> Option<i64> {
    let m = std::fs::metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    let since = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(since.as_millis() as i64)
}

fn collect_jsonl(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, i64)>, now_ms: i64, max_age_ms: i64) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue; // hidden files and folders
        }
        let Ok(ty) = e.file_type() else { continue };
        if ty.is_dir() {
            // a subagent's own transcripts live under `subagents/`: they are not sessions
            if depth < 4 && name != "subagents" {
                collect_jsonl(&path, depth + 1, out, now_ms, max_age_ms);
            }
        } else if path.extension().is_some_and(|x| x == "jsonl") {
            if let Some(ms) = modified_ms(&path).filter(|ms| now_ms - ms <= max_age_ms) {
                out.push((path, ms));
            }
        }
    }
}

/// The sessions with a transcript written within `max_age_ms`, most recently written first, at most `max_files`.
pub fn discover_recent(root: &Path, now_ms: i64, max_age_ms: i64, max_files: usize) -> Vec<Recovered> {
    let mut found: Vec<(PathBuf, i64)> = Vec::new();
    collect_jsonl(root, 0, &mut found, now_ms, max_age_ms);
    found.sort_by(|a, b| b.1.cmp(&a.1));
    found.truncate(max_files);
    found.into_iter().filter_map(|(p, ms)| parse_session(&p, ms)).collect()
}

// ───────────────────────────────────────────────────────────────── task notifications

/// A background task or subagent that has ended, as Claude Code tells it inside the conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskNotification {
    pub task_id: Option<String>,
    pub tool_use_id: Option<String>,
    pub status: String,
}

fn tag_value(tag: &str, body: &str) -> Option<String> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let start = body.find(&open)? + open.len();
    let end = start + body[start..].find(&close)?;
    let v = body[start..end].trim();
    (!v.is_empty()).then(|| v.to_string())
}

fn notifications_in(text: &str) -> Vec<TaskNotification> {
    const OPEN: &str = "<task-notification>";
    const CLOSE: &str = "</task-notification>";
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(o) = text[at..].find(OPEN) {
        let body_start = at + o + OPEN.len();
        let Some(c) = text[body_start..].find(CLOSE) else { break };
        let body = &text[body_start..body_start + c];
        at = body_start + c + CLOSE.len();
        let Some(status) = tag_value("status", body).map(|s| s.to_lowercase()).filter(|s| matches!(s.as_str(), "completed" | "failed" | "cancelled" | "canceled")) else { continue };
        let (task_id, tool_use_id) = (tag_value("task-id", body), tag_value("tool-use-id", body));
        if task_id.is_some() || tool_use_id.is_some() {
            out.push(TaskNotification { task_id, tool_use_id, status });
        }
    }
    out
}

/// The finished-task notifications of one transcript record. Only the places Claude Code itself puts them are read (a queue operation, or
/// a message whose origin is a task notification): a user who types the markup into a prompt does not end anything.
pub fn terminal_notifications(record: &Value) -> Vec<TaskNotification> {
    let mut texts: Vec<String> = Vec::new();
    if record.get("type").and_then(Value::as_str) == Some("queue-operation") {
        if let Some(c) = record.get("content").and_then(Value::as_str) {
            texts.push(c.to_string());
        }
    }
    if record.get("origin").and_then(|o| o.get("kind")).and_then(Value::as_str) == Some("task-notification") {
        match record.get("message").and_then(|m| m.get("content")) {
            Some(Value::String(s)) => texts.push(s.clone()),
            Some(Value::Array(blocks)) => texts.extend(blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("text")).filter_map(|b| b.get("text").and_then(Value::as_str)).map(str::to_string)),
            _ => {}
        }
    }
    texts.iter().flat_map(|t| notifications_in(t)).collect()
}

/// How much of a transcript has been looked at already, so each event reads only what was added since the last one.
#[derive(Clone, Debug, Default)]
pub struct Cursor {
    path: String,
    offset: u64,
    pending: Vec<u8>,
}

/// An unfinished line this long is not a line: it is dropped instead of growing without limit.
const MAX_PENDING: usize = 4 * 1024 * 1024;

impl Cursor {
    /// A cursor at the end of the transcript as it is now: only what is written from here on counts.
    pub fn at_end(path: &str) -> Cursor {
        Cursor { path: path.to_string(), offset: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0), pending: Vec::new() }
    }

    /// The notifications written since the last call. A different transcript, or one that shrank (it was rewritten), starts over at its end.
    pub fn poll(&mut self, path: &str) -> Vec<TaskNotification> {
        if self.path != path {
            *self = Cursor::at_end(path);
            return Vec::new();
        }
        let Ok(mut file) = std::fs::File::open(path) else { return Vec::new() };
        let Ok(len) = file.metadata().map(|m| m.len()) else { return Vec::new() };
        if len < self.offset {
            self.offset = len;
            self.pending.clear();
            return Vec::new();
        }
        if len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut added = Vec::new();
        let _ = file.take(len - self.offset).read_to_end(&mut added);
        self.offset += added.len() as u64;
        self.pending.extend_from_slice(&added);
        let mut out = Vec::new();
        while let Some(nl) = self.pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=nl).collect();
            if let Ok(record) = serde_json::from_slice::<Value>(&line[..line.len() - 1]) {
                out.extend(terminal_notifications(&record));
            }
        }
        if self.pending.len() > MAX_PENDING {
            self.pending.clear();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wp-claude-tr-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn now_ms() -> i64 {
        crate::protocol::now_ms()
    }

    #[test]
    fn a_recent_session_is_recovered_with_its_prompt_answer_and_tool() {
        let root = temp("recent");
        let dir = root.join("-tmp-demo-repo");
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = [
            r#"{"cwd":"/tmp/demo-repo","sessionId":"session-123","type":"user","message":{"role":"user","content":"Fix the flaky auth tests."},"timestamp":"2026-04-03T03:20:00Z"}"#,
            r#"{"cwd":"/tmp/demo-repo","sessionId":"session-123","type":"assistant","message":{"role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"I’m checking the auth test setup now."},{"type":"tool_use","id":"toolu_1","name":"Glob","input":{"pattern":"**/*auth*.test.ts"}}]},"timestamp":"2026-04-03T03:20:02.250Z"}"#,
        ]
        .join("\n");
        std::fs::write(dir.join("session-123.jsonl"), &transcript).unwrap();
        let mid = discover_recent(&root, now_ms(), MAX_AGE_MS, MAX_FILES);
        assert_eq!(mid.len(), 1);
        assert_eq!(mid[0].current_tool.as_deref(), Some("Glob"), "a tool that has not answered yet is the current one");
        assert_eq!(mid[0].current_tool_preview.as_deref(), Some(r#"{"pattern":"**/*auth*.test.ts"}"#));
        // the tool answered and Claude said what it found
        let rest = [
            r#"{"cwd":"/tmp/demo-repo","sessionId":"session-123","type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"auth.test.ts"}]},"timestamp":"2026-04-03T03:20:04Z"}"#,
            r#"{"cwd":"/tmp/demo-repo","sessionId":"session-123","type":"assistant","message":{"role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"Found the failing auth test file."}]},"timestamp":"2026-04-03T03:20:06Z"}"#,
        ]
        .join("\n");
        std::fs::write(dir.join("session-123.jsonl"), format!("{}\n{}", transcript, rest)).unwrap();
        let found = discover_recent(&root, now_ms(), MAX_AGE_MS, MAX_FILES);
        let s = &found[0];
        assert_eq!((s.session_id.as_str(), s.cwd.as_str()), ("session-123", "/tmp/demo-repo"));
        assert_eq!(s.summary().as_deref(), Some("Found the failing auth test file."));
        assert_eq!(s.initial_prompt.as_deref(), Some("Fix the flaky auth tests."));
        assert_eq!(s.last_assistant.as_deref(), Some("Found the failing auth test file."));
        assert_eq!(s.model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(s.current_tool, None);
        assert_eq!(s.updated_at, rfc3339::parse_ms("2026-04-03T03:20:06Z").unwrap());
        assert!(s.transcript.ends_with("session-123.jsonl"));
        let meta = s.to_meta();
        assert_eq!(meta.last_message.as_deref(), Some("Found the failing auth test file."));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn old_hidden_and_subagent_transcripts_are_not_sessions() {
        let root = temp("filter");
        let line = r#"{"cwd":"/tmp/p","sessionId":"s","type":"user","message":{"role":"user","content":"hi"}}"#;
        std::fs::create_dir_all(root.join("a/subagents")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(root.join("a/ok.jsonl"), line).unwrap();
        std::fs::write(root.join("a/subagents/agent-1.jsonl"), line).unwrap();
        std::fs::write(root.join(".hidden/x.jsonl"), line).unwrap();
        std::fs::write(root.join("a/notes.txt"), line).unwrap();
        std::fs::write(root.join("a/nocwd.jsonl"), r#"{"type":"user","message":{"role":"user","content":"no folder"}}"#).unwrap();
        let found = discover_recent(&root, now_ms(), MAX_AGE_MS, MAX_FILES);
        assert_eq!(found.len(), 1, "{:?}", found);
        assert_eq!(found[0].session_id, "s");
        assert!(discover_recent(&root, now_ms() + MAX_AGE_MS + 60_000, MAX_AGE_MS, MAX_FILES).is_empty(), "nothing written within the age");
        assert_eq!(discover_recent(&root, now_ms(), MAX_AGE_MS, 0).len(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_desktop_entrypoint_is_latched_from_the_first_value() {
        let root = temp("entry");
        let lines = [
            r#"{"type":"attachment","sessionId":"bbb","cwd":"/Users/test/project","entrypoint":"","timestamp":"2026-07-22T17:55:00Z"}"#,
            r#"{"type":"attachment","sessionId":"bbb","entrypoint":"claude-desktop","timestamp":"2026-07-22T18:00:00Z"}"#,
            r#"{"type":"attachment","sessionId":"bbb","entrypoint":"cli","timestamp":"2026-07-22T18:05:00Z"}"#,
        ]
        .join("\n");
        std::fs::write(root.join("bbb.jsonl"), lines).unwrap();
        std::fs::write(root.join("ccc.jsonl"), r#"{"type":"attachment","sessionId":"ccc","cwd":"/p","entrypoint":"cli"}"#).unwrap();
        std::fs::write(root.join("ddd.jsonl"), r#"{"type":"attachment","sessionId":"ddd","cwd":"/p"}"#).unwrap();
        let found = discover_recent(&root, now_ms(), MAX_AGE_MS, MAX_FILES);
        let by = |id: &str| found.iter().find(|s| s.session_id == id).unwrap();
        assert!(by("bbb").is_desktop());
        assert!(!by("ccc").is_desktop() && by("ccc").entrypoint.as_deref() == Some("cli"));
        assert_eq!(by("ddd").entrypoint, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_transcript_bigger_than_a_read_chunk_is_streamed_and_a_last_line_without_newline_counts() {
        let root = temp("stream");
        let pad = "x".repeat(256);
        let mut lines = vec![r#"{"cwd":"/tmp/demo-repo","sessionId":"session-large","type":"user","message":{"role":"user","content":"Initial prompt for the streamed transcript."},"timestamp":"2026-04-03T03:20:00Z"}"#.to_string()];
        for i in 0..400 {
            lines.push(format!(r#"{{"cwd":"/tmp/demo-repo","sessionId":"session-large","type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"padding {} {}"}}]}}}}"#, i, pad));
        }
        lines.push(r#"{"cwd":"/tmp/demo-repo","sessionId":"session-large","type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Final line without newline."}]}}"#.to_string());
        let body = lines.join("\n");
        assert!(body.len() > CHUNK);
        std::fs::write(root.join("session-large.jsonl"), body).unwrap();
        let s = &discover_recent(&root, now_ms(), MAX_AGE_MS, MAX_FILES)[0];
        assert_eq!(s.initial_prompt.as_deref(), Some("Initial prompt for the streamed transcript."));
        assert_eq!(s.last_assistant.as_deref(), Some("Final line without newline."));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_huge_transcript_is_read_at_both_ends() {
        let root = temp("huge");
        let path = root.join("big.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, r#"{{"cwd":"/tmp/big","sessionId":"big","type":"user","message":{{"role":"user","content":"The very first prompt"}}}}"#).unwrap();
        let filler = format!(r#"{{"cwd":"/tmp/big","sessionId":"big","type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{}"}}]}}}}"#, "z".repeat(4000));
        for _ in 0..(WHOLE_FILE_MAX / 4000 + 600) {
            writeln!(f, "{}", filler).unwrap();
        }
        writeln!(f, r#"{{"cwd":"/tmp/big","sessionId":"big","type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"The very last answer"}}]}}}}"#).unwrap();
        drop(f);
        assert!(std::fs::metadata(&path).unwrap().len() > WHOLE_FILE_MAX);
        let s = parse_session(&path, 5).unwrap();
        assert_eq!(s.initial_prompt.as_deref(), Some("The very first prompt"));
        assert_eq!(s.last_assistant.as_deref(), Some("The very last answer"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn escaped_folders_and_summaries_are_read() {
        let root = temp("misc");
        std::fs::write(
            root.join("m.jsonl"),
            [
                r#"{"cwd":"/Users/me/Drive/\\xe8\\xa8\\xba\\xe7\\x99\\x82","sessionId":"m","type":"user","message":{"role":"user","content":[{"type":"text","text":"  multi\n line   prompt "}]}}"#,
                r#"{"type":"summary","summary":"Auth tests fixed"}"#,
                "not json at all",
            ]
            .join("\n"),
        )
        .unwrap();
        let s = &discover_recent(&root, now_ms(), MAX_AGE_MS, MAX_FILES)[0];
        assert_eq!(s.cwd, "/Users/me/Drive/診療");
        assert_eq!(s.initial_prompt.as_deref(), Some("multi line prompt"));
        assert_eq!(s.last_assistant.as_deref(), Some("Auth tests fixed"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_notifications_are_read_only_where_claude_writes_them() {
        let note = "<task-notification><task-id>agent-1</task-id><tool-use-id>toolu_agent_1</tool-use-id><status>Completed</status></task-notification>";
        // typed by the user: ignored
        assert!(terminal_notifications(&json!({"type": "user", "message": {"role": "user", "content": format!("Explain {}", note)}})).is_empty());
        // Claude's own record
        let own = terminal_notifications(&json!({"type": "user", "origin": {"kind": "task-notification"}, "message": {"role": "user", "content": note}}));
        assert_eq!(own, vec![TaskNotification { task_id: Some("agent-1".into()), tool_use_id: Some("toolu_agent_1".into()), status: "completed".into() }]);
        let blocks = terminal_notifications(&json!({"origin": {"kind": "task-notification"}, "message": {"content": [{"type": "text", "text": note}, {"type": "image"}]}}));
        assert_eq!(blocks.len(), 1);
        let queued = terminal_notifications(&json!({"type": "queue-operation", "content": format!("{} and {}", note, note.replace("agent-1", "agent-2"))}));
        assert_eq!(queued.iter().map(|n| n.task_id.as_deref().unwrap()).collect::<Vec<_>>(), ["agent-1", "agent-2"]);
        // a status that is not an end, a notification with no id, a tag that never closes
        let running = "<task-notification><task-id>a</task-id><status>running</status></task-notification>";
        assert!(terminal_notifications(&json!({"type": "queue-operation", "content": running})).is_empty());
        let anon = "<task-notification><status>failed</status></task-notification>";
        assert!(terminal_notifications(&json!({"type": "queue-operation", "content": anon})).is_empty());
        assert!(terminal_notifications(&json!({"type": "queue-operation", "content": "<task-notification><task-id>a</task-id><status>failed"})).is_empty());
        let only_tool = "<task-notification><tool-use-id>t1</tool-use-id><status>canceled</status></task-notification>";
        assert_eq!(terminal_notifications(&json!({"type": "queue-operation", "content": only_tool}))[0].task_id, None);
    }

    #[test]
    fn the_cursor_reads_only_what_was_added_and_waits_for_whole_lines() {
        let root = temp("cursor");
        let path = root.join("t.jsonl");
        let p = path.to_string_lossy().into_owned();
        let note = |id: &str| format!(r#"{{"type":"queue-operation","content":"<task-notification><task-id>{}</task-id><status>completed</status></task-notification>"}}"#, id);
        std::fs::write(&path, format!("{}\n", note("old"))).unwrap();
        let mut c = Cursor::default();
        assert!(c.poll(&p).is_empty(), "the first look only marks the end: history is not news");
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, "{}", note("a1")).unwrap();
        write!(f, "{}", &note("a2")[..30]).unwrap(); // half a line
        drop(f);
        assert_eq!(c.poll(&p).iter().filter_map(|n| n.task_id.clone()).collect::<Vec<_>>(), ["a1"]);
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, "{}", &note("a2")[30..]).unwrap();
        drop(f);
        assert_eq!(c.poll(&p).iter().filter_map(|n| n.task_id.clone()).collect::<Vec<_>>(), ["a2"], "the rest of the line completes it");
        assert!(c.poll(&p).is_empty());
        // a rewritten (shorter) transcript starts over at its end; another transcript too
        std::fs::write(&path, "x\n").unwrap();
        assert!(c.poll(&p).is_empty());
        let other = root.join("o.jsonl");
        std::fs::write(&other, format!("{}\n", note("z"))).unwrap();
        assert!(c.poll(&other.to_string_lossy()).is_empty());
        assert!(Cursor::at_end("/no/such/file").poll("/no/such/file").is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
