//! `waitplay-hook antigravity-watch`: follows the Antigravity IDE agent without any hook. Antigravity runs no hook program, but it
//! keeps every conversation as a SQLite file, `~/.gemini/antigravity/conversations/<id>.db`, and appends one row to its `steps` table
//! for each thing the agent does. The newest conversation is read (read-only, never written) every poll:
//!
//! | `step_type` | meaning                                   | here                          |
//! |-------------|-------------------------------------------|-------------------------------|
//! | 14          | the user's prompt                         | `task_started` (the prompt)   |
//! | 15          | a model reply                             | the turn may be over          |
//! | 132         | a tool call (`run_command`, `edit_file`…) | `task_running` (the tool)     |
//! | 101         | a tool or background-task result          | the turn goes on              |
//! | 17          | an error (quota, permission, network)     | `task_failed`                 |
//!
//! `status` is 3 once a step is done; 6 and 9 mean it is still running. The format is Antigravity's own and not documented: the table
//! above was read off real conversations, so an unknown step type is ignored (the turn then just ends by silence) and an unreadable
//! database is skipped until the next poll. Override the folder with `WAITPLAY_ANTIGRAVITY_DIR`.

use crate::common::{self, obj, PopRequest};
use crate::env::{run_loop, Env, RealEnv, Watcher};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use waitplay_core::paths;

pub const SESSION: &str = "antigravity-session";
const MODEL: &str = "Antigravity";
const POLL_MS: u64 = 400;
/// A model reply that no step follows for this long ends the turn.
const SETTLE_MS: i64 = 6_000;
/// A turn whose last step is done but that has written nothing for this long is over (a tool call that never came back).
const SILENCE_MS: i64 = 3 * 60_000;

const STEP_USER: i64 = 14;
const STEP_REPLY: i64 = 15;
const STEP_ERROR: i64 = 17;
const STEP_RESULT: i64 = 101;
const STEP_TOOL: i64 = 132;
const DONE: i64 = 3;

/// One row of `steps`.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub idx: i64,
    pub kind: i64,
    pub status: i64,
    /// `metadata` then `step_payload`, concatenated: the strings in them are what the readers below look at.
    pub raw: Vec<u8>,
}

/// The printable runs of a protobuf blob (it has no schema here): text split at control bytes and invalid UTF-8.
pub fn text_runs(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    text.split(|c: char| (c.is_control() && c != '\n' && c != '\t') || c == '\u{fffd}')
        .map(|s| s.trim().to_string())
        .filter(|s| s.chars().count() >= 3)
        .collect()
}

fn looks_like_id(s: &str) -> bool {
    let no_space = !s.contains(char::is_whitespace);
    let uuid = s.len() >= 36 && s.chars().filter(|c| *c == '-').count() >= 4 && no_space;
    let token = no_space && s.len() >= 18 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '$' | '='));
    uuid || token || s.starts_with("call_") || s.contains("sessionID")
}

/// The user's words of a prompt step: the first run of text that is not an id.
pub fn prompt_of(raw: &[u8]) -> String {
    for run in text_runs(raw) {
        if looks_like_id(&run) || run.contains("file:///") {
            continue;
        }
        // a length byte can precede the text and be printable (`b`, `$`, `"`): drop up to two such characters when the rest starts a word
        let mut chars = run.chars();
        let mut s = run.as_str();
        for _ in 0..2 {
            let next = chars.clone().nth(1);
            if let (Some(first), Some(second)) = (chars.next(), next) {
                if matches!(first, '$' | '"' | '\'' | '(' | ')' | '*' | '&' | '!' | '%') && (second.is_alphanumeric() || second == '#') {
                    s = &s[first.len_utf8()..];
                    continue;
                }
            }
            break;
        }
        let one_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut out: String = one_line.chars().take(80).collect();
        if one_line.chars().count() > 80 {
            out.push_str("...");
        }
        return out;
    }
    String::new()
}

/// The tool a tool-call step names: the text right after the `call_<id>` run (`run_command`, `edit_file`…).
pub fn tool_of(raw: &[u8]) -> Option<String> {
    let runs = text_runs(raw);
    let at = runs.iter().position(|r| r.starts_with("call_") || r.contains("call_"))?;
    let name = runs.get(at + 1)?;
    let ok = name.len() <= 48 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then(|| name.clone())
}

/// The workspace folder a conversation belongs to (`file:///c%3A/Users/me/app` -> `c:/Users/me/app`).
pub fn workspace_of(meta: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(meta);
    let start = text.find("file:///")? + "file:///".len();
    let rest = &text[start..];
    let end = rest.find(|c: char| c.is_control() || c == '"' || c == '\u{fffd}' || c.is_whitespace()).unwrap_or(rest.len());
    let encoded = &rest[..end];
    let mut out = String::new();
    let b = encoded.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&encoded[i + 1..i + 3], 16) {
                out.push(v as char);
                i += 3;
                continue;
            }
        }
        out.push(b[i] as char);
        i += 1;
    }
    (!out.is_empty()).then_some(out)
}

pub struct State {
    pub working: bool,
    /// The newest conversation being followed and the last step of it that was handled.
    conversation: String,
    seen: i64,
    /// A model reply was the last step at this time: the turn ends if nothing follows.
    reply_at: Option<i64>,
    last_change: i64,
    has_popped: bool,
}

impl Default for State {
    fn default() -> Self {
        State { working: false, conversation: String::new(), seen: -1, reply_at: None, last_change: 0, has_popped: false }
    }
}

impl State {
    fn send(&self, env: &mut dyn Env, event: &str, extra: serde_json::Map<String, Value>) {
        env.post(event, Some(Value::String(MODEL.into())), Some(extra));
    }

    fn pop(&mut self, env: &mut dyn Env) {
        if !env.is_enabled() || self.has_popped {
            return;
        }
        if env.is_prompt_dismissed(SESSION) {
            return;
        }
        self.has_popped = true;
        env.pop_app(&PopRequest { session: SESSION.into(), terminal: None, prompt_time: None, parent_pid: std::process::id() });
    }

    /// Follow `conversation` from step `seen`: the steps already there are history, never replayed.
    pub fn follow(&mut self, conversation: &str, seen: i64) {
        self.conversation = conversation.to_string();
        self.seen = seen;
        self.reply_at = None;
        self.working = false;
        self.has_popped = false;
    }

    pub fn conversation(&self) -> &str {
        &self.conversation
    }

    pub fn seen(&self) -> i64 {
        self.seen
    }

    /// Handles the steps after `seen`, in order. `workspace` is sent with a new turn.
    pub fn on_steps(&mut self, steps: &[Step], workspace: Option<&str>, env: &mut dyn Env) {
        let now = env.now_ms();
        let after = self.seen;
        for s in steps.iter().filter(|s| s.idx > after) {
            self.seen = s.idx;
            self.last_change = now;
            match s.kind {
                STEP_USER => {
                    self.reply_at = None;
                    self.working = true;
                    self.has_popped = false;
                    env.clear_dismissal(SESSION);
                    let prompt = prompt_of(&s.raw);
                    let mut extra = obj(vec![("prompt", Value::String(prompt)), ("model", Value::String(MODEL.into()))]);
                    if let Some(w) = workspace {
                        extra.insert("cwd".into(), Value::String(w.to_string()));
                    }
                    self.send(env, "task_started", extra);
                    self.pop(env);
                }
                STEP_TOOL => {
                    self.reply_at = None;
                    self.working = true;
                    let tool = tool_of(&s.raw).unwrap_or_else(|| "tool".into());
                    self.send(env, "task_running", obj(vec![("tool", Value::String(tool)), ("model", Value::String(MODEL.into()))]));
                }
                STEP_RESULT => {
                    self.reply_at = None;
                    self.working = true;
                }
                STEP_REPLY => {
                    if !self.working {
                        // a reply with no prompt seen (the watcher started mid-turn): the turn is under way
                        self.working = true;
                        self.send(env, "task_running", obj(vec![("model", Value::String(MODEL.into()))]));
                        self.pop(env);
                    }
                    if s.status == DONE {
                        self.reply_at = Some(now);
                    }
                }
                STEP_ERROR => {
                    self.reply_at = None;
                    if self.working {
                        self.working = false;
                        self.has_popped = false;
                        let error: String = text_runs(&s.raw).into_iter().find(|r| r.contains(' ')).unwrap_or_else(|| "Antigravity stopped with an error".into());
                        let error: String = error.chars().take(200).collect();
                        self.send(env, "task_failed", obj(vec![("error", Value::String(error)), ("model", Value::String(MODEL.into()))]));
                    }
                }
                _ => {}
            }
        }
    }

    /// The newest step changed its status (a tool call finished) without a new step.
    pub fn on_last_status(&mut self, last: &Step, now: i64) {
        if last.idx == self.seen && last.status != DONE {
            self.last_change = now;
            self.reply_at = None;
        }
    }

    pub fn deadline(&self) -> Option<i64> {
        if !self.working {
            return None;
        }
        Some(match self.reply_at {
            Some(t) => t + SETTLE_MS,
            None => self.last_change + SILENCE_MS,
        })
    }

    pub fn fire(&mut self, env: &mut dyn Env) {
        let Some(due) = self.deadline() else { return };
        if env.now_ms() < due {
            return;
        }
        self.working = false;
        self.reply_at = None;
        self.has_popped = false;
        env.clear_dismissal(SESSION);
        self.send(env, "task_completed", obj(vec![("model", Value::String(MODEL.into()))]));
    }
}

fn mtime_ms(p: &Path) -> i64 {
    fs::metadata(p)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

/// The conversation database written most recently (the database or its write-ahead log, whichever is newer).
pub fn newest_conversation(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(PathBuf, i64)> = None;
    for e in fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("db") {
            continue;
        }
        let wal = PathBuf::from(format!("{}-wal", p.display()));
        let t = mtime_ms(&p).max(mtime_ms(&wal));
        if best.as_ref().map_or(true, |(_, bt)| t > *bt) {
            best = Some((p, t));
        }
    }
    best.map(|b| b.0)
}

fn open(db: &Path) -> Option<Connection> {
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    let _ = c.busy_timeout(std::time::Duration::from_millis(200));
    Some(c)
}

/// The steps after `after` (all of them for `-1`), and the newest step's current status.
pub fn read_steps(c: &Connection, after: i64) -> Option<Vec<Step>> {
    let mut q = c
        .prepare("SELECT idx, step_type, status, COALESCE(metadata, x''), COALESCE(step_payload, x'') FROM steps WHERE idx > ?1 ORDER BY idx")
        .ok()?;
    let rows = q
        .query_map([after], |r| {
            let mut raw: Vec<u8> = r.get(3)?;
            let payload: Vec<u8> = r.get(4)?;
            raw.extend_from_slice(&payload);
            Ok(Step { idx: r.get(0)?, kind: r.get(1)?, status: r.get(2)?, raw })
        })
        .ok()?;
    Some(rows.flatten().collect())
}

fn last_step(c: &Connection) -> Option<(i64, i64)> {
    c.query_row("SELECT idx, status FROM steps ORDER BY idx DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).ok()
}

fn workspace(c: &Connection) -> Option<String> {
    let blob: Vec<u8> = c.query_row("SELECT data FROM trajectory_metadata_blob LIMIT 1", [], |r| r.get(0)).ok()?;
    workspace_of(&blob)
}

pub struct AntigravityWatcher {
    dir: PathBuf,
    pub state: State,
    workspace: Option<String>,
    started: bool,
}

impl AntigravityWatcher {
    pub fn new(dir: PathBuf) -> AntigravityWatcher {
        AntigravityWatcher { dir, state: State::default(), workspace: None, started: false }
    }

    /// Baseline: the newest conversation as it is now, so earlier steps are never replayed.
    pub fn init(&mut self, env: &mut dyn Env) {
        let Some(db) = newest_conversation(&self.dir) else { return };
        let Some(c) = open(&db) else { return };
        let id = db.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let (idx, _) = last_step(&c).unwrap_or((-1, DONE));
        self.state.follow(&id, idx);
        self.workspace = workspace(&c);
        env.log(&format!("[Antigravity Watcher] Connected. Baseline: {} at step {}", id, idx));
    }
}

impl Watcher for AntigravityWatcher {
    fn poll(&mut self, env: &mut dyn Env) {
        let Some(db) = newest_conversation(&self.dir) else { return };
        let Some(c) = open(&db) else { return };
        let id = db.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if id != self.state.conversation() {
            // a new conversation: its first prompt is a new turn, so it is read from the start (unless it is the first one seen)
            let from = if self.started { -1 } else { last_step(&c).map_or(-1, |l| l.0) };
            self.state.follow(&id, from);
            self.workspace = workspace(&c);
            env.log(&format!("[Antigravity Watcher] Following conversation {}", id));
        }
        self.started = true;
        if self.workspace.is_none() {
            self.workspace = workspace(&c);
        }
        if let Some(steps) = read_steps(&c, self.state.seen()) {
            self.state.on_steps(&steps, self.workspace.as_deref(), env);
        }
        if let Some((idx, status)) = last_step(&c) {
            let now = env.now_ms();
            self.state.on_last_status(&Step { idx, kind: 0, status, raw: Vec::new() }, now);
        }
    }

    fn deadline(&self) -> Option<i64> {
        self.state.deadline()
    }

    fn is_idle(&self) -> bool {
        !self.state.working
    }

    fn wants_heartbeat(&self) -> bool {
        true
    }

    fn fire(&mut self, env: &mut dyn Env) {
        self.state.fire(env);
    }
}

pub fn conversations_dir() -> PathBuf {
    common::env_path_or("WAITPLAY_ANTIGRAVITY_DIR", || common::home_dir().join(".gemini").join("antigravity").join("conversations"))
}

pub fn run_watch() -> ! {
    let dir = conversations_dir();
    println!("=======================================================");
    println!("  Vibe Play Dedicated Watcher for Antigravity");
    println!("  Conversations Dir: {}", dir.display());
    println!("  Bridge Target: http://127.0.0.1:{}", paths::bridge_port());
    println!("=======================================================");
    let mut env = RealEnv::new("antigravity", SESSION);
    let mut watcher = AntigravityWatcher::new(dir);
    watcher.init(&mut env);
    println!("[Antigravity Watcher] Service active and monitoring Antigravity conversations...");
    run_loop(POLL_MS, &mut watcher, &mut env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::mock::MockEnv;

    fn step(idx: i64, kind: i64, status: i64, raw: &[u8]) -> Step {
        Step { idx, kind, status, raw: raw.to_vec() }
    }

    fn user(idx: i64) -> Step {
        step(idx, STEP_USER, DONE, b"\n$757f4538-b332-4167-91e1-c4e788da994f\x12$4a7a6c6b-496d-4561-8a3c-c17ef4fe4457\x1a# Build the founder dashboard now")
    }

    fn tool(idx: i64, status: i64) -> Step {
        step(idx, STEP_TOOL, status, b"\n\x15call_1498195482651360172\x12\x0brun_command\x1a{\"CommandLine\":\"ls\"}")
    }

    #[test]
    fn a_prompt_starts_a_turn_with_its_words_and_tools_keep_it_running() {
        let mut env = MockEnv::new();
        let mut s = State::default();
        s.follow("c1", -1);
        s.on_steps(&[user(0), step(1, STEP_REPLY, DONE, b"x"), tool(2, DONE)], Some("c:/Users/me/app"), &mut env);
        assert_eq!(env.events(), ["task_started", "task_running"]);
        let started = env.data(0);
        assert_eq!(started["prompt"], "# Build the founder dashboard now");
        assert_eq!(started["cwd"], "c:/Users/me/app");
        assert_eq!(env.data(1)["tool"], "run_command");
        assert_eq!(env.pops.len(), 1);
        assert!(s.working);
        assert_eq!(s.seen(), 2);
    }

    #[test]
    fn a_reply_that_nothing_follows_ends_the_turn_after_the_settle_time() {
        let mut env = MockEnv::new();
        let mut s = State::default();
        s.follow("c1", -1);
        s.on_steps(&[user(0), step(1, STEP_REPLY, DONE, b"x")], None, &mut env);
        assert_eq!(s.deadline(), Some(env.now + SETTLE_MS));
        env.advance(SETTLE_MS - 1);
        s.fire(&mut env);
        assert!(s.working);
        env.advance(1);
        s.fire(&mut env);
        assert!(!s.working);
        assert_eq!(env.events().last(), Some(&"task_completed"));
    }

    #[test]
    fn a_tool_call_after_a_reply_cancels_the_ending() {
        let mut env = MockEnv::new();
        let mut s = State::default();
        s.follow("c1", -1);
        s.on_steps(&[user(0), step(1, STEP_REPLY, DONE, b"x")], None, &mut env);
        env.advance(2_000);
        s.on_steps(&[tool(2, 9)], None, &mut env);
        // the tool is still running: nothing ends the turn until the silence limit
        assert_eq!(s.deadline(), Some(env.now + SILENCE_MS));
        env.advance(10 * 60_000);
        s.on_last_status(&tool(2, 9), env.now);
        assert_eq!(s.deadline(), Some(env.now + SILENCE_MS));
    }

    #[test]
    fn steps_already_seen_are_not_replayed_and_an_error_fails_the_turn() {
        let mut env = MockEnv::new();
        let mut s = State::default();
        s.follow("c1", 5);
        s.on_steps(&[user(3), tool(4, DONE)], None, &mut env);
        assert!(env.events().is_empty());
        s.on_steps(&[user(6), step(7, STEP_ERROR, DONE, b"\n\x20abc\x1aPERMISSION_DENIED (code 403): service disabled")], None, &mut env);
        assert_eq!(env.events(), ["task_started", "task_failed"]);
        assert!(env.data(1)["error"].as_str().unwrap().starts_with("PERMISSION_DENIED"));
        assert!(!s.working);
    }

    #[test]
    fn the_workspace_is_decoded_from_a_file_uri() {
        assert_eq!(workspace_of(b"\x0a\x20 file:///c%3A/Users/ASUS/founderhub\x12\x04more").as_deref(), Some("c:/Users/ASUS/founderhub"));
        assert_eq!(workspace_of(b"nothing here"), None);
    }

    #[test]
    fn a_real_database_is_read_only_and_follows_new_steps() {
        let dir = std::env::current_exe().unwrap().parent().unwrap().join(format!("wp-agy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("conv-1.db");
        let c = Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE steps (idx integer, step_type integer NOT NULL DEFAULT 0, status integer NOT NULL DEFAULT 0, has_subtrajectory numeric NOT NULL DEFAULT false, metadata blob, error_details blob, permissions blob, task_details blob, render_info blob, step_payload blob, step_format integer NOT NULL DEFAULT 0, PRIMARY KEY (idx));
             CREATE TABLE trajectory_metadata_blob (id text DEFAULT 'main', data blob, PRIMARY KEY (id));",
        )
        .unwrap();
        c.execute("INSERT INTO steps (idx, step_type, status, step_payload) VALUES (0, 14, 3, ?1)", [&user(0).raw]).unwrap();
        c.execute("INSERT INTO steps (idx, step_type, status, step_payload) VALUES (1, 132, 9, ?1)", [&tool(1, 9).raw]).unwrap();

        let mut env = MockEnv::new();
        let mut w = AntigravityWatcher::new(dir.clone());
        w.init(&mut env);
        // the baseline is the two steps already there
        w.poll(&mut env);
        assert!(env.events().is_empty());
        c.execute("INSERT INTO steps (idx, step_type, status, step_payload) VALUES (2, 14, 3, ?1)", [&user(2).raw]).unwrap();
        w.poll(&mut env);
        assert_eq!(env.events(), ["task_started"]);
        assert_eq!(newest_conversation(&dir), Some(db));
        drop(c);
        let _ = fs::remove_dir_all(&dir);
    }
}
