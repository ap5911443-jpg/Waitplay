//! `waitplay-hook <gemini|qwen|kimi|grok|hermes|factory|codebuddy|zcode|pi|omp>`: one hook for every agent that runs a command with a
//! JSON event on stdin. The agents name their events differently (`BeforeAgent`, `UserPromptSubmit`, `on_session_start`,
//! `post_llm_call`, ...); [`classify`] maps every one of them onto the same few things the widget cares about, and [`execute`]
//! turns that into bridge events (session_started, task_started, task_running, waiting_for_input, task_completed, task_failed,
//! session_ended).
//!
//! Qwen Code is the one agent here that asks the hook for a permission decision on stdout, so it also gets approve/deny from the
//! island (the same bridge `/permissions` round trip as Claude Code). The others either have no such hook or do not read an answer
//! from it, so they only report.
//!
//! Some of these agents say nothing between "turn started" and "turn finished" for a long time. While a turn is open a detached
//! helper (`waitplay-hook <agent> beat ...`) tells the bridge "still going" so the silence watchdog does not call it finished.

use crate::common::{self, obj, PopRequest};
use serde_json::{Map, Value};
use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;
use waitplay_core::{protocol::now_ms, signals, state};

pub struct Profile {
    /// Command-line name and protocol agent id.
    pub cmd: &'static str,
    /// What the user calls it.
    pub name: &'static str,
    /// The agent runs a PermissionRequest hook and reads the answer from stdout.
    pub approvals: bool,
    /// An `idle_prompt` notification means "the user stopped the turn" (it does not follow a finished turn).
    pub idle_cancels: bool,
    /// The payload is Claude Code's (Open Island's `isClaudeFormat` sources: qwen, factory/droid, codebuddy, kimi, zcode, qoder):
    /// what the session record learns from it is decoded by `claude::classify`.
    pub claude_format: bool,
}

pub const PROFILES: [Profile; 11] = [
    Profile { cmd: "gemini", name: "Gemini CLI", approvals: false, idle_cancels: false, claude_format: false },
    Profile { cmd: "qwen", name: "Qwen Code", approvals: true, idle_cancels: false, claude_format: true },
    Profile { cmd: "kimi", name: "Kimi CLI", approvals: false, idle_cancels: false, claude_format: true },
    Profile { cmd: "grok", name: "Grok Build", approvals: false, idle_cancels: false, claude_format: false },
    Profile { cmd: "hermes", name: "Hermes Agent", approvals: false, idle_cancels: false, claude_format: false },
    Profile { cmd: "factory", name: "Factory", approvals: false, idle_cancels: true, claude_format: true },
    Profile { cmd: "codebuddy", name: "CodeBuddy", approvals: true, idle_cancels: false, claude_format: true },
    Profile { cmd: "zcode", name: "ZCode", approvals: false, idle_cancels: false, claude_format: true },
    Profile { cmd: "pi", name: "Pi", approvals: false, idle_cancels: false, claude_format: false },
    Profile { cmd: "omp", name: "Oh My Pi", approvals: false, idle_cancels: false, claude_format: false },
    Profile { cmd: "qoder", name: "Qoder", approvals: true, idle_cancels: false, claude_format: true },
];

/// Open Island's `--source droid` is the same agent as `--source factory`.
pub fn profile_alias(cmd: &str) -> &str {
    if cmd == "droid" { "factory" } else { cmd }
}

pub fn profile(cmd: &str) -> Option<&'static Profile> {
    let cmd = profile_alias(cmd);
    PROFILES.iter().find(|p| p.cmd == cmd)
}

/// What one hook call means. Pure result of the agent and the stdin JSON.
#[derive(Debug, PartialEq)]
pub enum Plan {
    SessionStart,
    /// The user sent a prompt: a turn begins.
    Start { prompt: String },
    /// Something is happening (a tool, a model call, a sub-agent). `opens_turn`: it also proves a turn is running, so it starts
    /// one when none is open; an event that can arrive after the turn ended (a tool finishing) never does.
    Working { tool: Option<String>, opens_turn: bool },
    /// The agent needs the user (a permission, a question).
    Waiting { prompt: String },
    /// The turn is over.
    Stop,
    /// The user stopped the turn: over, but only worth reporting when a turn was open.
    Cancel,
    Fail { error: String },
    End,
    /// Qwen Code asks whether a tool may run.
    Permission,
    /// A report that only adds to what the session record says (a notification, a late tool result): it never changes the status
    /// of a session that is not working, and keeps a working one working (Open Island's `activityUpdated`).
    Note,
    /// The agent's own "still here" report (Open Island's `sessionHeartbeat`): it keeps a session alive and never changes its status.
    Heartbeat,
    Ignore,
}

/// Event names compared without case, underscores or dashes: `pre_tool_use`, `PreToolUse` and `preToolUse` are one event.
fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

/// `snake_case` -> `snakeCase`.
fn camel(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut up = false;
    for c in key.chars() {
        if c == '_' {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// A field of the payload by its snake_case name; Grok sends the same fields in camelCase.
pub(crate) fn get<'a>(data: &'a Value, key: &str) -> Option<&'a Value> {
    data.get(key).or_else(|| data.get(camel(key)))
}

pub(crate) fn text<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    get(data, key).and_then(Value::as_str).filter(|s| !s.trim().is_empty())
}

pub(crate) fn event_key(data: &Value) -> String {
    ["hook_event_name", "hookEventName", "event"].iter().find_map(|k| data.get(*k).and_then(Value::as_str)).map(norm).unwrap_or_default()
}

fn clip(s: &str, max: usize) -> String {
    let one_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    one_line.chars().take(max).collect()
}

/// Maps one payload onto a [`Plan`].
pub fn classify(p: &Profile, data: &Value) -> Plan {
    // an agent whose events Open Island decodes with a payload of its own classifies them in its module
    let own = match p.cmd {
        "gemini" => crate::gemini::classify(data),
        "grok" => crate::grok::classify(data),
        "hermes" => crate::hermes::classify(data),
        "pi" | "omp" => crate::pi_agent::classify(p.cmd, data),
        _ => None,
    };
    if let Some(plan) = own {
        return plan;
    }
    let tool = || text(data, "tool_name").map(str::to_string);
    match event_key(data).as_str() {
        "sessionstart" | "onsessionstart" => {
            // a compaction restarts the session mid-turn; that must not look like a new idle session
            if text(data, "source").map_or(false, |s| s.eq_ignore_ascii_case("compact")) {
                Plan::Ignore
            } else {
                Plan::SessionStart
            }
        }
        "userpromptsubmit" | "beforeagent" => Plan::Start { prompt: common::prompt_100(get(data, "prompt")) },
        "subagentstart" => Plan::Working { tool: None, opens_turn: true },
        "pretooluse" | "beforetool" | "pretoolcall" => Plan::Working { tool: tool(), opens_turn: true },
        "posttooluse" | "aftertool" | "posttoolusefailure" | "posttoolcall" | "subagentstop" | "subagentend" | "precompact" | "postcompact" | "permissiondenied" => {
            Plan::Working { tool: tool(), opens_turn: false }
        }
        "permissionrequest" if p.approvals => Plan::Permission,
        "stop" | "afteragent" | "postllmcall" => Plan::Stop,
        "stopfailure" => Plan::Fail { error: text(data, "error").or_else(|| text(data, "message")).map(|e| clip(e, 200)).unwrap_or_else(|| format!("{} stopped with an error", p.name)) },
        "stopcancelled" | "interrupt" => Plan::Cancel,
        "notification" => {
            let kind = norm(text(data, "notification_type").unwrap_or(""));
            let message = text(data, "message").unwrap_or("");
            let lower = message.to_lowercase();
            let needs_user = match kind.as_str() {
                "permissionprompt" | "elicitationdialog" | "toolpermission" => true,
                "" => lower.contains("permission") || lower.contains("approve") || lower.contains("allow"),
                _ => false,
            };
            if needs_user {
                Plan::Waiting { prompt: if message.is_empty() { format!("{} needs your permission", p.name) } else { clip(message, 300) } }
            } else if kind == "idleprompt" && p.idle_cancels {
                Plan::Cancel
            } else {
                Plan::Ignore
            }
        }
        "sessionend" | "onsessionend" => Plan::End,
        _ => Plan::Ignore,
    }
}

/// A short, stable session id: `gemini-1a2b3c4d5e6f7a8b`. Long ids keep their start and their end (a time-ordered id differs at the end,
/// a random one anywhere). Without an id every session of the agent shares `<agent>-session`.
pub fn session_for(p: &Profile, data: &Value) -> String {
    let id: String = get(data, "session_id").and_then(Value::as_str).unwrap_or("").chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if id.is_empty() {
        return format!("{}-session", p.cmd);
    }
    if id.len() <= 16 {
        return format!("{}-{}", p.cmd, id);
    }
    format!("{}-{}{}", p.cmd, &id[..12], &id[id.len() - 4..])
}

fn model_of(data: &Value) -> Option<String> {
    let direct = data.get("model").and_then(Value::as_str);
    let nested = data.get("extra").and_then(|e| e.get("model")).and_then(Value::as_str);
    direct.or(nested).filter(|m| !m.trim().is_empty()).map(|m| m.chars().take(80).collect())
}

fn cwd_of(data: &Value) -> Option<String> {
    text(data, "cwd").or_else(|| text(data, "workspace_root")).map(str::to_string).or_else(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned()))
}

fn post(p: &Profile, session: &str, event: &str, data: &Value, extra: Map<String, Value>) {
    let mut d = extra;
    if let Some(cwd) = cwd_of(data) {
        d.insert("cwd".into(), Value::String(cwd));
    }
    // which process (and terminal tab) it runs in, so a click in the widget can jump straight back to it
    let pid = common::parent_pid_or_self();
    d.insert("pid".into(), Value::from(pid));
    if let Some(tty) = common::tty_of(pid) {
        d.insert("tty".into(), Value::String(tty));
    }
    if let Some(env) = common::term_env_value(event == "task_started") {
        d.insert("termEnv".into(), env);
    }
    // what the payload says about the conversation (prompt, answer, tool, summary, transcript, subagent); explicit data wins
    for (key, value) in meta_for(p, data) {
        d.entry(key).or_insert(value);
    }
    common::post_event_quiet(&common::event_payload(p.cmd, session, event, model_of(data).map(Value::String), None, Some(d)));
}

/// What the session record learns from one hook payload beyond its status: the generic keys `ClaudeMeta::absorb` reads (`claudeHook`,
/// `prompt`, `lastMessage`, `summary`, `toolPreview`, `transcript`, `permissionMode`, `source`, `subagent`). Each agent's payload
/// decoder lives in its own module; the Claude Code forks share Claude Code's.
pub fn meta_for(p: &Profile, data: &Value) -> Map<String, Value> {
    match p.cmd {
        _ if p.claude_format => claude_format_meta(p, data),
        "gemini" => crate::gemini::meta(data),
        "grok" => crate::grok::meta(data),
        "hermes" => crate::hermes::meta(data),
        "pi" | "omp" => crate::pi_agent::meta(p.cmd, data),
        _ => Map::new(),
    }
}

/// The Claude Code forks send Claude Code's payload, which Open Island decodes with the one `ClaudeHookPayload`.
fn claude_format_meta(p: &Profile, data: &Value) -> Map<String, Value> {
    use crate::claude::Action;
    let mut m = match crate::claude::classify("", data) {
        Action::Session { data } | Action::Start { data, .. } | Action::Running { data, .. } | Action::Stop { data, .. } | Action::Failed { data, .. } | Action::WaitingForInput { data, .. } => data,
        Action::End | Action::Ignore => Map::new(),
    };
    // bookkeeping of the Claude Code bridge gate, and Claude Code's own task tool: not meaningful for a fork
    for key in ["dedupe", "corr", "toolUseId", "hookAt", "passive", "task", "subagentHint", "tool", "cwd", "error", "isInterrupt"] {
        m.remove(key);
    }
    if let Some(Value::String(s)) = m.get_mut("summary") {
        *s = s.replace("Claude", p.name);
    }
    m
}

// ── turn marker and heartbeat ────────────────────────────────────────────────────────────────────────────────────────────

const BEAT_EVERY: Duration = Duration::from_secs(5);
/// No hook for this long while a turn is open: the agent is gone or was interrupted, so the turn is no longer "open".
const STALL_AFTER: Duration = Duration::from_secs(8 * 60);
const MAX_BEAT: Duration = Duration::from_secs(6 * 3600);

fn beat_file(session: &str) -> PathBuf {
    waitplay_core::paths::signal_dir().join(format!(".waitplay-beat-{}.txt", signals::signal_file_id(session)))
}

/// Is a turn open? The marker file exists and some hook touched it recently.
pub fn turn_open(session: &str) -> bool {
    std::fs::metadata(beat_file(session)).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map_or(false, |age| age < STALL_AFTER)
}

/// A hook fired during an open turn: the marker's modification time is the "last seen" clock.
pub fn touch_turn(session: &str) {
    let file = beat_file(session);
    if let Ok(token) = std::fs::read_to_string(&file) {
        let _ = waitplay_core::paths::write_atomic(&file, token.as_bytes());
    }
}

fn open_turn(p: &Profile, session: &str, token: i64) {
    let _ = waitplay_core::paths::ensure_signal_dir();
    let _ = waitplay_core::paths::write_atomic(&beat_file(session), token.to_string().as_bytes());
    let Ok(exe) = std::env::current_exe() else { return };
    let args = vec![p.cmd.to_string(), "beat".to_string(), format!("--session={}", session), format!("--token={}", token)];
    let _ = waitplay_core::process::spawn_detached(&exe, &args);
}

fn close_turn(session: &str) {
    let _ = std::fs::remove_file(beat_file(session));
}

/// `waitplay-hook <agent> beat --session=ID --token=T`
pub fn run_beat(p: &Profile, args: &[String]) {
    let arg = |k: &str| args.iter().find_map(|a| a.strip_prefix(&format!("--{}=", k))).map(str::to_string);
    let (Some(session), Some(token)) = (arg("session"), arg("token")) else { return };
    let file = beat_file(&session);
    let began = std::time::Instant::now();
    while began.elapsed() < MAX_BEAT {
        std::thread::sleep(BEAT_EVERY);
        // a newer prompt, a stop or the end of the session replaces or removes the token: this turn is over
        if std::fs::read_to_string(&file).map(|t| t.trim() != token).unwrap_or(true) {
            return;
        }
        if !turn_open(&session) {
            return;
        }
        common::post_event_quiet(&common::event_payload(p.cmd, &session, "heartbeat", None, None, None));
    }
}

// ── running a hook ──────────────────────────────────────────────────────────────────────────────────────────────────────

/// The turn begins: remember it, keep the bridge informed while the agent is quiet, and let the app open the entertainment window.
pub fn begin_turn(p: &Profile, session: &str) -> i64 {
    let prompt_time = now_ms();
    signals::clear_dismissal(session);
    open_turn(p, session, prompt_time);
    if state::is_enabled() && !signals::is_prompt_dismissed(session) {
        common::spawn_app(&PopRequest { session: session.into(), terminal: None, prompt_time: Some(prompt_time), parent_pid: common::parent_pid_or_self() });
    }
    prompt_time
}

pub fn finish_turn(session: &str) {
    close_turn(session);
    signals::clear_dismissal(session);
}

pub fn execute(p: &Profile, data: &Value) {
    let session = session_for(p, data);
    let plan = classify(p, data);
    // Open Island's `handleGrokHook` ignores everything but SessionStart for a session that has ended; `handlePiHook` ignores a heartbeat
    let admitted = match p.cmd {
        "grok" => crate::grok::admit(&session, &plan),
        "pi" | "omp" => crate::pi_agent::admit(&session, &plan),
        _ => true,
    };
    if !admitted {
        return;
    }
    match plan {
        Plan::SessionStart => post(p, &session, "session_started", data, Map::new()),
        Plan::Start { prompt } => {
            let prompt_time = begin_turn(p, &session);
            post(p, &session, "task_started", data, obj(vec![("prompt", Value::String(prompt)), ("promptTime", Value::from(prompt_time))]));
        }
        Plan::Working { tool, opens_turn } => {
            if turn_open(&session) {
                touch_turn(&session);
            } else if opens_turn {
                begin_turn(p, &session);
            } else {
                return;
            }
            let mut d = Map::new();
            if let Some(t) = tool {
                d.insert("tool".into(), Value::String(t));
            }
            post(p, &session, "task_running", data, d);
        }
        Plan::Waiting { prompt } => {
            if turn_open(&session) {
                touch_turn(&session);
            }
            post(p, &session, "waiting_for_input", data, obj(vec![("prompt", Value::String(prompt))]));
        }
        Plan::Stop => {
            finish_turn(&session);
            post(p, &session, "task_completed", data, Map::new());
            signals::write_close_signal(&session);
        }
        Plan::Cancel => {
            // the notification that reports a stopped turn can also arrive when nothing was running: only a turn we saw open ends
            if turn_open(&session) {
                finish_turn(&session);
                post(p, &session, "task_completed", data, Map::new());
                signals::write_close_signal(&session);
            }
        }
        Plan::Fail { error } => {
            finish_turn(&session);
            post(p, &session, "task_failed", data, obj(vec![("error", Value::String(error))]));
            signals::write_close_signal(&session);
        }
        Plan::End => {
            finish_turn(&session);
            post(p, &session, "session_ended", data, Map::new());
        }
        Plan::Permission => run_permission(p, &session, data),
        Plan::Note => {
            if turn_open(&session) {
                touch_turn(&session);
            }
            // `passive`: the bridge adds the words to the record without waking a session that is not working
            post(p, &session, "task_running", data, obj(vec![("passive", Value::Bool(true))]));
        }
        // the bridge's own silence watchdog is fed by the agent's report; the turn marker is not (a heartbeat is no hook of a turn)
        Plan::Heartbeat => post(p, &session, "heartbeat", data, Map::new()),
        Plan::Ignore => {}
    }
}

/// Parses stdin text: an empty or malformed body reads as an empty object.
pub fn parse_stdin(input: &str) -> Value {
    match serde_json::from_str::<Value>(input.trim()) {
        Ok(v @ Value::Object(_)) => v,
        _ => Value::Object(Map::new()),
    }
}

/// Reads all of stdin, giving up after `limit`.
pub fn read_stdin_with_timeout(limit: Duration) -> Option<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::stdin().lock().read_to_end(&mut buf);
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
    rx.recv_timeout(limit).ok()
}

pub fn run(p: &Profile, args: &[String]) {
    if args.first().map(String::as_str) == Some("beat") {
        return run_beat(p, &args[1..]);
    }
    let Some(input) = read_stdin_with_timeout(Duration::from_millis(1000)) else { return };
    let data = parse_stdin(&input);
    // `OPEN_ISLAND_HOOK_DEBUG=1`: the payload as decoded goes to stderr (never stdout: the agents read stdout as an answer)
    if p.cmd == "hermes" && ["WAITPLAY_HOOK_DEBUG", "OPEN_ISLAND_HOOK_DEBUG"].iter().any(|k| std::env::var(k).as_deref() == Ok("1")) {
        eprintln!("{}", data);
    }
    execute(p, &data);
}

// ── approve from the widget (Qwen Code) ──────────────────────────────────────────────────────────────────────────────────
// Qwen Code runs its `PermissionRequest` hook just before it asks the user. If the hook prints a decision Qwen uses it and does not
// ask; if it prints nothing Qwen asks as usual. So: post the request to the bridge, wait for the widget's answer, and print nothing
// whenever no widget is listening, the bridge is down, the user chose "ask in the terminal" or nobody answered in time.

const PERMISSION_WAIT: Duration = Duration::from_secs(55);
const PERMISSION_POLL: Duration = Duration::from_millis(250);

/// What the agent wants to do, in a few words for the widget: the shell command, the file, the address.
pub fn summarize_tool(input: &Value) -> String {
    for key in ["command", "file_path", "absolute_path", "path", "url", "query", "pattern", "prompt"] {
        if let Some(t) = input.get(key).and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
            return t.chars().take(300).collect();
        }
    }
    if input.is_null() || input.as_object().map_or(false, |o| o.is_empty()) {
        return String::new();
    }
    input.to_string().chars().take(300).collect()
}

/// The line Qwen Code reads on stdout for an answer; `None` for "ask in the terminal" and anything unknown.
pub fn decision_output(decision: &str) -> Option<String> {
    let decision = match decision {
        "allow" => serde_json::json!({ "behavior": "allow" }),
        "deny" => serde_json::json!({ "behavior": "deny", "message": "Denied from Vibe Play." }),
        _ => return None,
    };
    Some(serde_json::json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } }).to_string())
}

fn run_permission(p: &Profile, session: &str, data: &Value) {
    if !state::is_enabled() {
        return;
    }
    let tool = text(data, "tool_name").unwrap_or("Tool").to_string();
    let summary = summarize_tool(get(data, "tool_input").unwrap_or(&Value::Null));
    let client = waitplay_core::BridgeClient::new();
    let body = serde_json::json!({ "sessionId": session, "agent": p.cmd, "tool": tool, "summary": summary });
    // a short probe first: a bridge that is not running must not stall the agent
    let port = waitplay_core::paths::bridge_port();
    if std::net::TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(150)).is_err() {
        return;
    }
    let Ok((id, listening)) = client.create_permission(&body) else { return };
    if !listening {
        return; // no widget is asking for requests: the agent shows its own prompt at once
    }
    post(p, session, "waiting_for_input", data, obj(vec![("prompt", Value::String(format!("{} needs your permission to use {}", p.name, tool)))]));
    let began = std::time::Instant::now();
    while began.elapsed() < PERMISSION_WAIT {
        match client.permission_decision(&id) {
            Some(d) if d.decision == "pending" => std::thread::sleep(PERMISSION_POLL),
            Some(d) => {
                if let Some(out) = decision_output(&d.decision) {
                    println!("{}", out);
                    // the agent goes on: the notch should say "working" again right away
                    post(p, session, "task_running", data, obj(vec![("tool", Value::String(tool))]));
                }
                return;
            }
            None => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(cmd: &str) -> &'static Profile {
        profile(cmd).unwrap()
    }

    #[test]
    fn every_agent_has_a_profile_with_a_known_protocol_id() {
        for pr in &PROFILES {
            assert!(waitplay_core::AgentType::parse(pr.cmd).is_some(), "{} is not a protocol agent", pr.cmd);
        }
        assert_eq!(PROFILES.len() + 6, waitplay_core::AgentType::ALL.len());
    }

    #[test]
    fn gemini_events() {
        let g = p("gemini");
        assert_eq!(classify(g, &json!({"hook_event_name":"SessionStart","session_id":"s","cwd":"/w","source":"startup"})), Plan::SessionStart);
        // Open Island's `handleGeminiHook` turns every SessionStart into `sessionStarted`, whatever its source
        assert_eq!(classify(g, &json!({"hook_event_name":"SessionStart","source":"compact"})), Plan::SessionStart);
        assert_eq!(classify(g, &json!({"hook_event_name":"BeforeAgent","prompt":"fix the build"})), Plan::Start { prompt: "fix the build".into() });
        assert_eq!(classify(g, &json!({"hook_event_name":"BeforeTool","tool_name":"run_shell_command"})), Plan::Working { tool: Some("run_shell_command".into()), opens_turn: true });
        assert_eq!(classify(g, &json!({"hook_event_name":"AfterTool","tool_name":"read_file"})), Plan::Working { tool: Some("read_file".into()), opens_turn: false });
        assert_eq!(classify(g, &json!({"hook_event_name":"AfterAgent","prompt_response":"done"})), Plan::Stop);
        // a permission Notification is only words in Open Island (`activityUpdated`, phase kept): nothing tells the session the user answered
        assert_eq!(classify(g, &json!({"hook_event_name":"Notification","notification_type":"ToolPermission","message":"Please approve running ls"})), Plan::Note);
        assert_eq!(classify(g, &json!({"hook_event_name":"SessionEnd","reason":"exit"})), Plan::End);
        assert_eq!(classify(g, &json!({"hook_event_name":"PreCompress"})), Plan::Ignore);
    }

    #[test]
    fn qwen_events_and_approvals() {
        let q = p("qwen");
        assert_eq!(classify(q, &json!({"hook_event_name":"UserPromptSubmit","prompt":"hi"})), Plan::Start { prompt: "hi".into() });
        assert_eq!(classify(q, &json!({"hook_event_name":"PreToolUse","tool_name":"write_file"})), Plan::Working { tool: Some("write_file".into()), opens_turn: true });
        assert_eq!(classify(q, &json!({"hook_event_name":"PermissionRequest","tool_name":"run_shell_command","tool_input":{"command":"ls"}})), Plan::Permission);
        assert_eq!(classify(q, &json!({"hook_event_name":"StopFailure","error":"rate_limit"})), Plan::Fail { error: "rate_limit".into() });
        assert_eq!(classify(q, &json!({"hook_event_name":"StopFailure"})), Plan::Fail { error: "Qwen Code stopped with an error".into() });
        assert_eq!(classify(q, &json!({"hook_event_name":"Stop"})), Plan::Stop);
        // after the turn: Qwen's idle reminder is not a completion
        assert_eq!(classify(q, &json!({"hook_event_name":"Notification","notification_type":"idle_prompt"})), Plan::Ignore);
        assert!(matches!(classify(q, &json!({"hook_event_name":"Notification","notification_type":"permission_prompt","message":"Qwen needs permission"})), Plan::Waiting { .. }));
    }

    #[test]
    fn agents_without_a_decision_hook_ignore_permission_requests() {
        // CodeBuddy runs Claude Code's hooks (its PermissionRequest reads a decision); Kimi, Hermes and Gemini have no decision hook
        assert_eq!(classify(p("codebuddy"), &json!({"hook_event_name":"PermissionRequest","tool_name":"Bash"})), Plan::Permission);
        assert_eq!(classify(p("kimi"), &json!({"hook_event_name":"PermissionRequest","tool_name":"Bash"})), Plan::Ignore);
        assert_eq!(classify(p("gemini"), &json!({"hook_event_name":"PermissionRequest"})), Plan::Ignore);
    }

    #[test]
    fn kimi_events() {
        let k = p("kimi");
        assert_eq!(classify(k, &json!({"hook_event_name":"SessionStart","session_id":"s1","source":"resume","model":"kimi-k2"})), Plan::SessionStart);
        assert_eq!(classify(k, &json!({"hook_event_name":"UserPromptSubmit","prompt":"refactor"})), Plan::Start { prompt: "refactor".into() });
        assert_eq!(classify(k, &json!({"hook_event_name":"PostToolUse","tool_name":"Shell"})), Plan::Working { tool: Some("Shell".into()), opens_turn: false });
        assert_eq!(classify(k, &json!({"hook_event_name":"Stop","turn_id":"t","finish_reason":"stop"})), Plan::Stop);
        // background-task notifications are not the user's business
        assert_eq!(classify(k, &json!({"hook_event_name":"Notification","notification_type":"task.completed","message":"Task done"})), Plan::Ignore);
    }

    #[test]
    fn grok_uses_camel_case_and_distinguishes_steps_from_turns() {
        let g = p("grok");
        assert_eq!(classify(g, &json!({"hookEventName":"UserPromptSubmit","sessionId":"abc","prompt":"go","workspaceRoot":"/w"})), Plan::Start { prompt: "go".into() });
        assert_eq!(classify(g, &json!({"hookEventName":"pre_tool_use","toolName":"bash"})), Plan::Working { tool: Some("bash".into()), opens_turn: true });
        assert_eq!(classify(g, &json!({"hookEventName":"preToolUse","toolName":"edit"})), Plan::Working { tool: Some("edit".into()), opens_turn: true });
        assert_eq!(classify(g, &json!({"hookEventName":"Stop","reason":"end_turn"})), Plan::Stop);
        assert_eq!(classify(g, &json!({"hookEventName":"Stop"})), Plan::Stop);
        assert_eq!(classify(g, &json!({"hookEventName":"Stop","reason":"shutdown"})), Plan::Note);
        assert_eq!(classify(g, &json!({"hookEventName":"StopCancelled","reason":"user_interrupt","cancelledBy":"user"})), Plan::Cancel);
        assert_eq!(classify(g, &json!({"hookEventName":"StopFailure","error":"boom"})), Plan::Fail { error: "Grok turn failed: boom".into() });
        assert_eq!(classify(g, &json!({"hookEventName":"Notification","notificationType":"idle_prompt"})), Plan::Cancel);
        assert_eq!(classify(g, &json!({"hookEventName":"SessionEnd"})), Plan::End);
        assert_eq!(cwd_of(&json!({"workspaceRoot":"/w"})).as_deref(), Some("/w"));
    }

    #[test]
    fn hermes_events_are_classified_by_the_hermes_module() {
        // the full decoding (summaries, clarify / approval cards, on_session_end semantics) is tested in `hermes.rs`
        let h = p("hermes");
        assert_eq!(classify(h, &json!({"hook_event_name":"on_session_start","session_id":"20260101_120000_ab12cd","extra":{"model":"hermes-4","platform":"cli"}})), Plan::Working { tool: None, opens_turn: true });
        assert_eq!(classify(h, &json!({"hook_event_name":"post_llm_call","extra":{"assistant_response":"ok"}})), Plan::Stop);
        assert_eq!(classify(h, &json!({"hook_event_name":"on_session_end"})), Plan::Cancel);
        assert_eq!(classify(h, &json!({"hook_event_name":"Stop"})), Plan::Ignore, "another agent's event name is not a Hermes event");
        assert_eq!(model_of(&json!({"extra":{"model":"hermes-4"}})).as_deref(), Some("hermes-4"));
    }

    #[test]
    fn factory_reports_a_stopped_turn_as_an_idle_notification() {
        let f = p("factory");
        assert_eq!(classify(f, &json!({"hook_event_name":"UserPromptSubmit","prompt":"x"})), Plan::Start { prompt: "x".into() });
        assert_eq!(classify(f, &json!({"hook_event_name":"PreToolUse","tool_name":"Execute"})), Plan::Working { tool: Some("Execute".into()), opens_turn: true });
        assert_eq!(classify(f, &json!({"hook_event_name":"Notification","notification_type":"idle_prompt","message":"stopped"})), Plan::Cancel);
        assert!(matches!(classify(f, &json!({"hook_event_name":"Notification","notification_type":"elicitation_dialog","message":"Droid needs input"})), Plan::Waiting { .. }));
        assert_eq!(classify(f, &json!({"hook_event_name":"Stop"})), Plan::Stop);
        assert_eq!(classify(f, &json!({"hook_event_name":"SessionEnd","reason":"other"})), Plan::End);
    }

    #[test]
    fn codebuddy_and_zcode_share_the_claude_shaped_payload() {
        let c = p("codebuddy");
        assert_eq!(classify(c, &json!({"hook_event_name":"UserPromptSubmit","prompt":"hello"})), Plan::Start { prompt: "hello".into() });
        assert_eq!(classify(c, &json!({"hook_event_name":"StopFailure","error":"api"})), Plan::Fail { error: "api".into() });
        assert_eq!(
            classify(c, &json!({"hook_event_name":"Notification","notification_type":"permission_prompt","message":"CodeBuddy needs your permission to use Bash"})),
            Plan::Waiting { prompt: "CodeBuddy needs your permission to use Bash".into() }
        );
        let z = p("zcode");
        assert_eq!(classify(z, &json!({"hook_event_name":"SessionStart","source":"startup"})), Plan::SessionStart);
        assert_eq!(classify(z, &json!({"hook_event_name":"UserPromptSubmit","prompt":"p"})), Plan::Start { prompt: "p".into() });
        assert_eq!(classify(z, &json!({"hook_event_name":"Stop","last_assistant_message":"done"})), Plan::Stop);
    }

    #[test]
    fn pi_extension_events() {
        let pi = p("pi");
        assert_eq!(classify(pi, &json!({"hook_event_name":"SessionStart","session_id":"abc","cwd":"/w","model":"anthropic/claude"})), Plan::SessionStart);
        assert_eq!(classify(pi, &json!({"hook_event_name":"UserPromptSubmit","prompt":"add tests"})), Plan::Start { prompt: "add tests".into() });
        assert_eq!(classify(pi, &json!({"hook_event_name":"PreToolUse","tool_name":"bash"})), Plan::Working { tool: Some("bash".into()), opens_turn: true });
        assert_eq!(classify(pi, &json!({"hook_event_name":"PostToolUse","tool_name":"bash"})), Plan::Working { tool: Some("bash".into()), opens_turn: false });
        assert_eq!(classify(pi, &json!({"hook_event_name":"Stop"})), Plan::Stop);
        assert_eq!(classify(pi, &json!({"hook_event_name":"SessionEnd"})), Plan::End);
        assert_eq!(model_of(&json!({"model":"anthropic/claude"})).as_deref(), Some("anthropic/claude"));
    }

    #[test]
    fn unknown_or_missing_events_do_nothing() {
        assert_eq!(classify(p("gemini"), &json!({})), Plan::Ignore);
        assert_eq!(classify(p("gemini"), &json!({"hook_event_name":"SomethingNew"})), Plan::Ignore);
        assert_eq!(parse_stdin("not json"), json!({}));
        assert_eq!(parse_stdin("[1]"), json!({}));
        assert_eq!(parse_stdin(r#" {"a":1} "#), json!({"a":1}));
    }

    #[test]
    fn session_ids_are_short_stable_and_tied_to_the_agent() {
        let g = p("gemini");
        assert_eq!(session_for(g, &json!({"session_id":"abc-123"})), "gemini-abc123");
        assert_eq!(session_for(g, &json!({})), "gemini-session");
        let long = session_for(g, &json!({"session_id":"0198a3b4-c5d6-7e8f-9a0b-1c2d3e4f5a6b"}));
        assert_eq!(long, "gemini-0198a3b4c5d65a6b");
        assert_eq!(session_for(p("grok"), &json!({"sessionId":"abc"})), "grok-abc");
        assert_ne!(
            session_for(g, &json!({"session_id":"0198a3b4-c5d6-7e8f-9a0b-1c2d3e4f5a6b"})),
            session_for(g, &json!({"session_id":"0198a3b4-c5d6-7e8f-9a0b-1c2d3e4f5a6c"}))
        );
    }

    #[test]
    fn permission_summary_and_answer() {
        assert_eq!(summarize_tool(&json!({"command":"npm test"})), "npm test");
        assert_eq!(summarize_tool(&json!({"file_path":"src/a.rs","content":"x"})), "src/a.rs");
        assert_eq!(summarize_tool(&json!({"foo":1})), r#"{"foo":1}"#);
        assert_eq!(summarize_tool(&Value::Null), "");
        let allow: Value = serde_json::from_str(&decision_output("allow").unwrap()).unwrap();
        assert_eq!(allow["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
        assert_eq!(allow["hookSpecificOutput"]["decision"]["behavior"], "allow");
        let deny: Value = serde_json::from_str(&decision_output("deny").unwrap()).unwrap();
        assert_eq!(deny["hookSpecificOutput"]["decision"]["behavior"], "deny");
        assert!(decision_output("ask").is_none());
        assert!(decision_output("gone").is_none());
    }
}
