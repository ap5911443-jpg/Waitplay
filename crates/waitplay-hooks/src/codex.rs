// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Codex, three ways in, one session per Codex thread (`codex-<thread id>`, see [`rollout::session_id_for`]):
//!
//! * `codex-hook`: the command `~/.codex/hooks.json` runs for `SessionStart`, `UserPromptSubmit`, `PermissionRequest` and `Stop`
//!   (Codex pipes the hook JSON to stdin). Port of Open Island's `CodexHooks`: decoding, the terminal the session runs in, the
//!   desktop-app check, the approval round trip through the bridge's `/permissions` store (answered from the island's card) and the
//!   JSON Codex reads back. Codex's own review sessions are ignored.
//! * `codex-watch`: follows the rollout files under `$CODEX_HOME/sessions` (`codex_rollout.rs`, port of `CodexSessionTracking`): what a
//!   turn is doing, when it waits for the user, when it is over, which model runs it. Works without the hooks; while Codex.app runs it
//!   also listens to the app's own server (`codex_app_server.rs`) and ends sessions of threads that were archived or closed.
//! * `codex-notify`: the older `notify = [...]` turn-end hook of `config.toml`; `codex-test-turn` and `popup` are small tools.
//!
//! The hook and the watcher describe the same turns, so they must not tell the bridge twice: a completion is posted by whoever gets
//! there first and the close signal it leaves behind tells the other (see [`closed_within`]).

use crate::codex_app_server as app_server;
use crate::codex_rollout::{self as rollout, Change, Discovery, Phase, Snapshot};
use crate::common::{self, obj, PopRequest};
use crate::env::{run_loop, Env, RealEnv, Watcher};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use waitplay_core::{paths, process, protocol::now_ms, signals, state};

pub const AGENT: &str = "codex";
/// The one session of the older hooks (`notify`, the simulated turn), which know no thread.
pub const SESSION: &str = "codex-session";
const DEFAULT_MODEL: &str = "Codex";

// ── codex-notify ─────────────────────────────────────────────────────────────────────────────────────────────────────────

/// The thread of a `notify` call: Codex appends one JSON argument (`{"type":"agent-turn-complete","thread-id":...}`).
/// `None` when no argument is JSON (the older call without details).
pub fn notify_payload(args: &[String]) -> Option<Value> {
    args.iter().rev().find_map(|a| match serde_json::from_str::<Value>(a) {
        Ok(v @ Value::Object(_)) => Some(v),
        _ => None,
    })
}

/// Configured in `~/.codex/config.toml` as `notify = ["waitplay-hook", "codex-notify"]`; Codex appends the turn JSON.
/// Optionally forwards to the computer-use notifier named by `WAITPLAY_CODEX_ORIGINAL_NOTIFY` (the old script hardcoded
/// one version-specific WindowsApps path that no longer exists on current installs).
pub fn run_notify(args: &[String]) {
    if let Ok(original) = std::env::var("WAITPLAY_CODEX_ORIGINAL_NOTIFY") {
        let original = PathBuf::from(original.trim());
        if original.is_file() {
            let mut cmd = std::process::Command::new(&original);
            cmd.arg("turn-ended").args(args);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            let _ = cmd.spawn();
        }
    }
    let payload = notify_payload(args);
    // Codex says which thread finished (and might one day send other kinds of event): the thread's own session, not the shared one
    if payload.as_ref().and_then(|p| p.get("type")).and_then(Value::as_str).is_some_and(|t| t != "agent-turn-complete") {
        return;
    }
    let session = match payload.as_ref().and_then(|p| p.get("thread-id").or_else(|| p.get("thread_id"))).and_then(Value::as_str) {
        Some(thread) if !thread.is_empty() => rollout::session_id_for(thread),
        _ => SESSION.to_string(),
    };
    if closed_within(&session, DUPLICATE_WINDOW_MS) {
        return;
    }
    common::post_event_quiet(&common::event_payload(AGENT, &session, "task_completed", None, None, None));
    // Widget-safe close: signal the companion rather than killing it
    signals::write_close_signal(&session);
}

// ── who completed it first ───────────────────────────────────────────────────────────────────────────────────────────────

/// A completion that came this long after another one for the same session is the same completion.
pub const DUPLICATE_WINDOW_MS: i64 = 8_000;

/// Whether the session's close signal was written within `within_ms`: somebody (the hook, the watcher, `notify`) just reported its turn
/// as over. Starting a turn removes the file, so a quick second turn is never mistaken for the first.
pub fn closed_within(session: &str, within_ms: i64) -> bool {
    let Ok(text) = std::fs::read_to_string(signals::close_file_path(session)) else { return false };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return false };
    let Some(ts) = v.get("ts").and_then(Value::as_i64) else { return false };
    let age = now_ms() - ts;
    (-5_000..=within_ms).contains(&age)
}

// ── the hook payload ─────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookEvent {
    SessionStart,
    PreToolUse,
    PermissionRequest,
    PostToolUse,
    UserPromptSubmit,
    Stop,
}

impl HookEvent {
    pub fn parse(name: &str) -> Option<HookEvent> {
        Some(match name {
            "SessionStart" => HookEvent::SessionStart,
            "PreToolUse" => HookEvent::PreToolUse,
            "PermissionRequest" => HookEvent::PermissionRequest,
            "PostToolUse" => HookEvent::PostToolUse,
            "UserPromptSubmit" => HookEvent::UserPromptSubmit,
            "Stop" => HookEvent::Stop,
            _ => return None,
        })
    }
}

/// What Codex pipes to a hook (`CodexHookPayload`).
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // mirrors everything Codex sends, though not every field is used yet
pub struct HookPayload {
    pub cwd: String,
    pub event: HookEvent,
    pub model: String,
    /// `default`, `acceptEdits`, `plan`, `dontAsk` or `bypassPermissions`.
    pub permission_mode: String,
    pub session_id: String,
    /// The program the session runs in (`Codex.app` for the desktop app); worked out from the environment, never sent by Codex.
    pub terminal_app: Option<String>,
    pub transcript_path: Option<String>,
    pub source: Option<String>,
    pub turn_id: Option<String>,
    pub tool_name: Option<String>,
    pub tool_use_id: Option<String>,
    pub tool_input: Option<Value>,
    pub tool_response: Option<Value>,
    pub prompt: Option<String>,
    pub stop_hook_active: Option<bool>,
    pub last_assistant_message: Option<String>,
}

impl HookPayload {
    pub fn new(cwd: &str, event: HookEvent, session_id: &str) -> HookPayload {
        HookPayload {
            cwd: cwd.into(),
            event,
            model: String::new(),
            permission_mode: "default".into(),
            session_id: session_id.into(),
            terminal_app: None,
            transcript_path: None,
            source: None,
            turn_id: None,
            tool_name: None,
            tool_use_id: None,
            tool_input: None,
            tool_response: None,
            prompt: None,
            stop_hook_active: None,
            last_assistant_message: None,
        }
    }

    /// `None` when the JSON is not a hook of an event Codex has, or names no session: the hook then does nothing.
    pub fn decode(data: &Value) -> Option<HookPayload> {
        let o = data.as_object()?;
        let text = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
        let session_id = text("session_id").filter(|s| !s.is_empty())?;
        let mut p = HookPayload::new(&text("cwd").unwrap_or_default(), HookEvent::parse(o.get("hook_event_name")?.as_str()?)?, &session_id);
        p.model = text("model").unwrap_or_default();
        p.permission_mode = text("permission_mode").unwrap_or_else(|| "default".into());
        p.terminal_app = text("terminal_app");
        p.transcript_path = text("transcript_path");
        p.source = text("source");
        p.turn_id = text("turn_id");
        p.tool_name = text("tool_name");
        p.tool_use_id = text("tool_use_id");
        p.tool_input = o.get("tool_input").filter(|v| !v.is_null()).cloned();
        p.tool_response = o.get("tool_response").filter(|v| !v.is_null()).cloned();
        p.prompt = text("prompt");
        p.stop_hook_active = o.get("stop_hook_active").and_then(Value::as_bool);
        p.last_assistant_message = text("last_assistant_message");
        Some(p)
    }

    pub fn session(&self) -> String {
        rollout::session_id_for(&self.session_id)
    }

    pub fn is_desktop(&self) -> bool {
        self.terminal_app.as_deref() == Some("Codex.app")
    }

    pub fn command_text(&self) -> Option<&str> {
        self.tool_input.as_ref()?.get("command")?.as_str()
    }

    fn tool_description(&self) -> Option<&str> {
        self.tool_input.as_ref()?.get("description")?.as_str()
    }

    pub fn command_preview(&self) -> Option<String> {
        rollout::clipped(self.command_text())
    }

    pub fn prompt_preview(&self) -> Option<String> {
        rollout::clipped(Some(&rollout::user_visible_prompt_segment(self.prompt.as_deref()?)?))
    }

    pub fn assistant_message_preview(&self) -> Option<String> {
        rollout::clipped(self.last_assistant_message.as_deref())
    }

    pub fn tool_response_preview(&self) -> Option<String> {
        rollout::clipped(Some(&string_value(self.tool_response.as_ref()?)))
    }

    fn is_bash_tool(name: &str) -> bool {
        matches!(name.to_lowercase().as_str(), "bash" | "shell")
    }

    pub fn permission_request_title(&self) -> String {
        match self.tool_name.as_deref().filter(|n| !n.is_empty()) {
            None => "Approve Codex action".into(),
            Some(n) if Self::is_bash_tool(n) => "Run Bash command".into(),
            Some("apply_patch") => "Apply code patch".into(),
            Some(n) => format!("Approve {}", n),
        }
    }

    pub fn permission_request_summary(&self) -> String {
        if let Some(d) = rollout::clipped(self.tool_description()).filter(|d| !d.is_empty()) {
            return d;
        }
        if let Some(c) = self.command_preview() {
            return format!("Codex wants to run: {}", c);
        }
        match self.tool_name.as_deref().filter(|n| !n.is_empty()) {
            Some(n) => format!("Codex wants to use {}.", n),
            None => "Codex is requesting permission.".into(),
        }
    }

    /// What the card shows as the thing being approved: the whole command, else the description, else the tool.
    pub fn permission_request_affected_path(&self) -> String {
        self.command_text().or_else(|| self.tool_description()).or(self.tool_name.as_deref()).unwrap_or("Permission request").to_string()
    }
}

/// A JSON value as one line of text (`stringValue(for:)`): objects as `{key: value, ...}` with sorted keys, arrays as `[a, b]`.
fn string_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Array(items) => format!("[{}]", items.iter().map(string_value).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            format!("{{{}}}", keys.iter().map(|k| format!("{}: {}", k, string_value(&o[*k]))).collect::<Vec<_>>().join(", "))
        }
    }
}

/// The name of the project a folder belongs to: a worktree of `project` (`.../project/.claude/worktrees/x`, `.../project/.git/worktrees/x`)
/// is `project`.
pub fn workspace_name(cwd: &str) -> String {
    let path = cwd.replace('\\', "/");
    let path = path.trim_end_matches('/');
    let leaf = |p: &str| p.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
    for marker in ["/.claude/worktrees/", "/.git/worktrees/"] {
        if let Some(i) = path.find(marker) {
            let name = leaf(&path[..i]);
            if !name.is_empty() {
                return name;
            }
        }
    }
    let name = leaf(path);
    if name.is_empty() {
        "Workspace".into()
    } else {
        name
    }
}

// ── which program runs the session ───────────────────────────────────────────────────────────────────────────────────────

/// The terminal or editor (or the desktop app) a hook runs in, from the environment (`inferTerminalApp`). The multiplexers come first
/// (their pane is where to jump), then the desktop app, then `TERM_PROGRAM`, the only authoritative terminal signal: each terminal sets
/// it when it starts the shell, so unlike the per-app variables it cannot leak across apps through the environment a GUI app inherits.
pub fn infer_terminal_app(get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let has = |k: &str| get(k).is_some();
    let lower = |k: &str| get(k).map(|v| v.to_lowercase());
    if has("CMUX_WORKSPACE_ID") || has("CMUX_SOCKET_PATH") {
        return Some("cmux".into());
    }
    if has("ZELLIJ") {
        return Some("Zellij".into());
    }
    // Codex.app starts the agent as a child, with its own bundle id. It must be checked before TERM_PROGRAM: opened from a terminal
    // (`open -a Codex`), the app's hook subprocess would otherwise be classified as the terminal that launched it.
    if lower("__CFBundleIdentifier").is_some_and(|b| b.contains("openai") && b.contains("codex")) {
        return Some("Codex.app".into());
    }
    // Newer desktop builds start the agent through a sanitized host that strips the bundle id. The originator marker survives and is
    // absent from the CLI.
    if lower("CODEX_INTERNAL_ORIGINATOR_OVERRIDE").is_some_and(|o| matches!(o.as_str(), "codex" | "codex desktop" | "codex_work_desktop")) {
        return Some("Codex.app".into());
    }
    if let Some(term) = lower("TERM_PROGRAM").filter(|t| !t.is_empty()) {
        let name = match term.as_str() {
            "apple_terminal" => Some("Terminal"),
            "iterm.app" | "iterm2" => Some("iTerm"),
            t if t.contains("warp") => Some("Warp"),
            t if t.contains("ghostty") => Some("Ghostty"),
            t if t.contains("wezterm") => Some("WezTerm"),
            "kaku" => Some("Kaku"),
            "rex" => Some("Rex"),
            "vscode" => Some("VS Code"),
            "vscode-insiders" => Some("VS Code Insiders"),
            "windsurf" => Some("Windsurf"),
            "trae" => Some("Trae"),
            "zed" => Some("Zed"),
            _ => None,
        };
        if let Some(n) = name {
            return Some(n.into());
        }
    }
    // Terminals without TERM_PROGRAM: vulnerable to leaks, so only asked when it is empty. Warp before Ghostty, so a leaked
    // GHOSTTY_RESOURCES_DIR cannot win over a real WARP_IS_LOCAL_SHELL_SESSION.
    if has("ITERM_SESSION_ID") || get("LC_TERMINAL").as_deref() == Some("iTerm2") {
        return Some("iTerm".into());
    }
    if has("WARP_IS_LOCAL_SHELL_SESSION") {
        return Some("Warp".into());
    }
    if has("GHOSTTY_RESOURCES_DIR") {
        return Some("Ghostty".into());
    }
    if lower("TERMINAL_EMULATOR").is_some_and(|t| t.contains("jetbrains")) {
        if let Some(bundle) = lower("__CFBundleIdentifier") {
            for (needle, name) in [
                ("webstorm", "WebStorm"),
                ("pycharm", "PyCharm"),
                ("goland", "GoLand"),
                ("clion", "CLion"),
                ("rubymine", "RubyMine"),
                ("phpstorm", "PhpStorm"),
                ("rider", "Rider"),
                ("rustrover", "RustRover"),
                ("intellij", "IntelliJ IDEA"),
            ] {
                if bundle.contains(needle) {
                    return Some(name.into());
                }
            }
        }
        return Some("IntelliJ IDEA".into());
    }
    if has("WT_SESSION") {
        return Some("Windows Terminal".into());
    }
    None
}

fn system_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

// ── what a hook does ─────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq)]
pub enum Action {
    SessionStart,
    Start { prompt: String },
    /// A tool began or ended (hooks that were added by hand; the installed ones do not include them).
    Tool { tool: String },
    Permission,
    Stop,
}

pub fn classify(p: &HookPayload) -> Action {
    match p.event {
        HookEvent::SessionStart => Action::SessionStart,
        HookEvent::UserPromptSubmit => Action::Start { prompt: common::js_slice(&p.prompt_preview().unwrap_or_default(), 100) },
        HookEvent::PreToolUse | HookEvent::PostToolUse => Action::Tool { tool: p.tool_name.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| "Bash".into()) },
        HookEvent::PermissionRequest => Action::Permission,
        HookEvent::Stop => Action::Stop,
    }
}

/// Codex's own housekeeping runs hooks too: guardian reviews, and the desktop app's title generation (no transcript: an ephemeral
/// API call, not a conversation the user has).
pub fn is_internal(p: &HookPayload) -> bool {
    if rollout::is_internal_review(p.transcript_path.as_deref().map(Path::new)) {
        return true;
    }
    p.is_desktop() && p.transcript_path.as_deref().map_or(true, str::is_empty)
}

fn post(p: &HookPayload, event: &str, extra: Map<String, Value>) {
    // Codex runs hooks in the project folder: that tells the widget which project this session is
    let mut data = extra;
    if !p.cwd.is_empty() {
        data.insert("cwd".into(), Value::String(p.cwd.clone()));
    } else if let Ok(dir) = std::env::current_dir() {
        data.insert("cwd".into(), Value::String(dir.to_string_lossy().into_owned()));
    }
    if let Some(t) = &p.terminal_app {
        data.insert("terminal".into(), Value::String(t.clone()));
    }
    if !p.is_desktop() {
        // the process (and terminal tab) it runs in, so a click in the widget can jump straight back to it. The desktop app has no
        // terminal: it is reached through its own thread link.
        let pid = common::parent_pid_or_self();
        data.insert("pid".into(), Value::from(pid));
        if let Some(tty) = common::tty_of(pid) {
            data.insert("tty".into(), Value::String(tty));
        }
        if let Some(env) = common::term_env_value(event == "task_started") {
            data.insert("termEnv".into(), env);
        }
    }
    let model = Some(p.model.as_str()).filter(|m| !m.is_empty()).map(|m| Value::String(m.chars().take(80).collect()));
    common::post_event_quiet(&common::event_payload(AGENT, &p.session(), event, model, None, Some(data)));
}

pub fn execute(p: &HookPayload) {
    let session = p.session();
    match classify(p) {
        Action::SessionStart => post(p, "session_started", Map::new()),
        Action::Start { prompt } => {
            let prompt_time = now_ms();
            signals::clear_dismissal(&session);
            let _ = std::fs::remove_file(signals::close_file_path(&session));
            start_heartbeat(&session, prompt_time, p.transcript_path.as_deref().unwrap_or(""));
            // The companion window takes a moment to appear; start it before the (possibly slow) bridge call.
            if state::is_enabled() && !signals::is_prompt_dismissed(&session) {
                common::spawn_app(&PopRequest { session: session.clone(), terminal: p.terminal_app.clone().filter(|_| p.is_desktop()), prompt_time: Some(prompt_time), parent_pid: common::parent_pid_or_self() });
            }
            let mut data = obj(vec![("prompt", Value::String(prompt)), ("promptTime", Value::from(prompt_time))]);
            if let Some(i) = p.prompt_preview() {
                data.insert("intent".into(), Value::String(i));
            }
            post(p, "task_started", data);
        }
        Action::Tool { tool } => post(p, "task_running", obj(vec![("tool", Value::String(tool))])),
        Action::Permission => run_permission(p),
        Action::Stop => {
            stop_heartbeat(&session);
            signals::clear_dismissal(&session);
            // The watcher may have reported the end of the turn a moment ago: once is enough
            if !closed_within(&session, DUPLICATE_WINDOW_MS) {
                post(p, "task_completed", Map::new());
                signals::write_close_signal(&session);
            }
        }
    }
}

// ── approve from the island ──────────────────────────────────────────────────────────────────────────────────────────────
// Codex runs the `PermissionRequest` hook when it is about to ask the user. If the hook prints a decision Codex uses it and does not
// ask; if it prints nothing Codex asks as usual. So: post the request to the bridge, wait for the island's answer, and print nothing
// whenever no island is listening, the bridge is down, the user chose "ask in the terminal" or nobody answered in time. (Open Island
// holds the hook for up to an hour; Vibe Play waits a minute and then hands the question back to the terminal.)

const PERMISSION_WAIT: Duration = Duration::from_secs(55);
const PERMISSION_POLL: Duration = Duration::from_millis(250);

/// The line Codex reads on stdout for an answer (`CodexHookOutputEncoder`); `None` for "ask in the terminal" and anything unknown.
pub fn decision_output(decision: &str) -> Option<String> {
    let decision = match decision {
        "allow" => json!({ "behavior": "allow" }),
        "deny" => json!({ "behavior": "deny", "message": "Permission denied in Vibe Play." }),
        _ => return None,
    };
    Some(json!({ "continue": true, "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } }).to_string())
}

fn run_permission(p: &HookPayload) {
    if !state::is_enabled() {
        return;
    }
    let session = p.session();
    let tool = p.tool_name.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| "Tool".into());
    // the card names the tool and shows the whole command (or the description, or the tool)
    let summary: String = p.command_text().map(str::to_string).unwrap_or_else(|| p.permission_request_summary()).chars().take(300).collect();
    let client = waitplay_core::BridgeClient::new();
    let body = json!({ "sessionId": session, "agent": AGENT, "tool": tool, "summary": summary });
    // a short probe first: a bridge that is not running must not stall Codex
    let port = paths::bridge_port();
    if std::net::TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(150)).is_err() {
        return;
    }
    let Ok((id, listening)) = client.create_permission(&body) else { return };
    if !listening {
        return; // no island is asking for requests: Codex shows its own prompt at once
    }
    // the agent is now waiting for the user: say so (the sound, the notch's "needs you")
    post(p, "waiting_for_input", obj(vec![("prompt", Value::String(p.permission_request_title()))]));
    let began = std::time::Instant::now();
    while began.elapsed() < PERMISSION_WAIT {
        match client.permission_decision(&id) {
            Some(d) if d.decision == "pending" => std::thread::sleep(PERMISSION_POLL),
            Some(d) => {
                if let Some(out) = decision_output(&d.decision) {
                    println!("{}", out);
                    // the agent goes on: the notch should say "working" again right away
                    post(p, "task_running", obj(vec![("tool", Value::String(tool))]));
                }
                return;
            }
            None => return,
        }
    }
    // nobody answered: the terminal asks now, so the card must not stay on the island
    let _ = client.post_permission_decision(&id, "ask", None);
}

// ── heartbeat of an open turn ────────────────────────────────────────────────────────────────────────────────────────────
// Codex only runs a hook when a turn starts or ends, so a long answer or a long build is silent for minutes. A tiny detached helper
// started with the prompt says "still going" every few seconds until the turn ends, so the bridge's silence watchdog never calls a
// working agent finished. It stops when the turn ends (Stop removes its token file), when the user interrupts (`turn_aborted` in the
// rollout; an interrupted turn runs no Stop hook), when the rollout has been silent for [`STALL_AFTER`] (a crashed agent), and never
// runs longer than [`MAX_BEAT`].

const BEAT_EVERY: Duration = Duration::from_secs(5);
const STALL_AFTER: Duration = Duration::from_secs(15 * 60);
const MAX_BEAT: Duration = Duration::from_secs(6 * 3600);
/// Without a rollout to look at there is no sign of a crash: do not claim to be working for long.
const MAX_BEAT_BLIND: Duration = Duration::from_secs(30 * 60);

fn beat_file(session: &str) -> PathBuf {
    paths::signal_dir().join(format!(".waitplay-beat-{}.txt", signals::signal_file_id(session)))
}

fn start_heartbeat(session: &str, token: i64, transcript: &str) {
    let _ = paths::ensure_signal_dir();
    let _ = paths::write_atomic(&beat_file(session), token.to_string().as_bytes());
    let Ok(exe) = std::env::current_exe() else { return };
    let offset = if transcript.is_empty() { 0 } else { std::fs::metadata(transcript).map(|m| m.len()).unwrap_or(0) };
    let args = vec!["codex-hook".to_string(), "beat".into(), format!("--session={}", session), format!("--token={}", token), format!("--offset={}", offset), format!("--transcript={}", transcript)];
    let _ = process::spawn_detached(&exe, &args);
}

fn stop_heartbeat(session: &str) {
    let _ = std::fs::remove_file(beat_file(session));
}

/// What the rollout gained since `offset`: did the user interrupt the turn, did it end by itself?
#[derive(Debug, PartialEq, Eq)]
pub enum TurnEnd {
    Running,
    Aborted,
    Complete,
}

pub fn turn_end_since(transcript: &Path, offset: u64) -> TurnEnd {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(transcript) else { return TurnEnd::Running };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return TurnEnd::Running };
    if len <= offset {
        return TurnEnd::Running;
    }
    let from = offset.max(len.saturating_sub(1024 * 1024));
    if f.seek(SeekFrom::Start(from)).is_err() {
        return TurnEnd::Running;
    }
    let mut buf = Vec::new();
    let _ = f.take(1024 * 1024).read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let mut end = TurnEnd::Running;
    for line in text.lines() {
        if line.contains("\"turn_aborted\"") {
            end = TurnEnd::Aborted;
        } else if line.contains("\"task_complete\"") || line.contains("\"turn_complete\"") {
            end = TurnEnd::Complete;
        }
    }
    end
}

/// `waitplay-hook codex-hook beat --session=ID --token=T [--offset=N] [--transcript=PATH]`
pub fn run_beat(args: &[String]) {
    let arg = |k: &str| args.iter().find_map(|a| a.strip_prefix(&format!("--{}=", k))).map(str::to_string);
    let (Some(session), Some(token)) = (arg("session"), arg("token")) else { return };
    let transcript = arg("transcript").filter(|t| !t.is_empty()).map(PathBuf::from);
    let offset: u64 = arg("offset").and_then(|o| o.parse().ok()).unwrap_or(0);
    let file = beat_file(&session);
    let began = std::time::Instant::now();
    let limit = if transcript.is_some() { MAX_BEAT } else { MAX_BEAT_BLIND };
    let mut last_len = transcript.as_ref().and_then(|t| std::fs::metadata(t).ok()).map(|m| m.len()).unwrap_or(0);
    let mut last_activity = began;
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
            match turn_end_since(t, offset) {
                TurnEnd::Aborted => {
                    let _ = std::fs::remove_file(&file);
                    if !closed_within(&session, DUPLICATE_WINDOW_MS) {
                        common::post_event_quiet(&common::event_payload(AGENT, &session, "task_completed", None, None, None));
                        signals::write_close_signal(&session);
                    }
                    return;
                }
                // the turn ended by itself: its Stop hook (or the watcher) reports it
                TurnEnd::Complete => return,
                TurnEnd::Running => {}
            }
            if last_activity.elapsed() > STALL_AFTER {
                return;
            }
        }
        common::post_event_quiet(&common::event_payload(AGENT, &session, "heartbeat", None, None, None));
    }
}

/// `waitplay-hook codex-hook`: the hook of `~/.codex/hooks.json` (JSON on stdin). Reads the input, talks to the bridge, exits 0.
pub fn run_hook(args: &[String]) {
    if args.first().map(String::as_str) == Some("beat") {
        return run_beat(&args[1..]);
    }
    let Some(input) = crate::claude::read_stdin_with_timeout(Duration::from_millis(1000)) else { return };
    let Some(mut payload) = HookPayload::decode(&crate::claude::parse_stdin(&input)) else { return };
    if payload.terminal_app.is_none() {
        payload.terminal_app = infer_terminal_app(&system_env);
    }
    if is_internal(&payload) {
        return;
    }
    execute(&payload);
}

// ── codex-watch ──────────────────────────────────────────────────────────────────────────────────────────────────────────

const POLL_MS: u64 = 500;
/// How often the folder of rollouts is walked for sessions nobody follows yet (the files followed are looked at on every poll).
const SCAN_EVERY_MS: i64 = 5_000;
/// A rollout nobody follows is only picked up if it was written to this recently: older ones are history.
const ADOPT_WINDOW_MS: i64 = 5 * 60_000;
/// Followed rollouts are forgotten after this long without a write.
const MAX_AGE_MS: i64 = 24 * 3_600_000;
const MAX_FILES: usize = 40;
const BEAT_EVERY_MS: i64 = 5_000;
const DEFAULT_MAX_SILENT_MS: i64 = 30 * 60_000;
/// Steps of one running turn (tool after tool) are reported at most this often.
const RUNNING_POST_GAP_MS: i64 = 1_000;
const MAINTAIN_EVERY_MS: i64 = 15_000;
/// A turn whose rollout has been silent this long and whose program is gone is over.
const DEAD_AFTER_SILENCE_MS: i64 = 90_000;
const APP_SERVER_EVERY_MS: i64 = 2_000;
/// A session first seen already finished is only reported if it finished this recently.
const FRESH_COMPLETION_MS: i64 = 30_000;

/// A rollout the watcher follows.
struct Tracked {
    session: String,
    cwd: String,
    desktop: bool,
    /// What the bridge was last told (`None`: nothing yet).
    last: Option<Snapshot>,
    /// A turn is open: it was started (or adopted) and not finished.
    open: bool,
    waiting: bool,
    /// The file's (size, modification time) at the last look, and the clock reading when it last changed.
    stamp: (u64, i64),
    changed_at: i64,
    last_running_post: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// Found when the watcher started: the turn may be in the middle of its work; never opens a window by itself.
    Adopt,
    /// A rollout that appeared while the watcher ran.
    Fresh,
    Update,
}

fn tracked_data(t: &Tracked, snap: &Snapshot, tool: Option<String>) -> Map<String, Value> {
    let mut d = Map::new();
    if !t.cwd.is_empty() {
        d.insert("cwd".into(), Value::String(t.cwd.clone()));
    }
    if t.desktop {
        d.insert("terminal".into(), Value::String("Codex.app".into()));
    }
    if let Some(i) = snap.last_user_prompt.as_deref() {
        d.insert("intent".into(), Value::String(i.into()));
    }
    if let Some(tool) = tool {
        d.insert("tool".into(), Value::String(tool));
    }
    d
}

fn model_of(snap: &Snapshot) -> Option<Value> {
    snap.model.clone().map(Value::String)
}

fn post_running(env: &mut dyn Env, t: &mut Tracked, snap: &Snapshot, now: i64) {
    let tool = snap.current_tool.as_deref().map(rollout::tool_label);
    env.post_for(&t.session, "task_running", model_of(snap), Some(tracked_data(t, snap, tool)));
    t.last_running_post = now;
    t.waiting = false;
}

fn start_turn(env: &mut dyn Env, t: &mut Tracked, snap: &Snapshot, now: i64, pop: bool) {
    t.open = true;
    if pop {
        env.clear_dismissal(&t.session);
        // a new turn: an old close signal must not be taken for this turn's end
        env.clear_close_signal(&t.session);
        if env.is_enabled() && !env.is_prompt_dismissed(&t.session) {
            env.pop_app(&PopRequest { session: t.session.clone(), terminal: t.desktop.then(|| "Codex.app".to_string()), prompt_time: Some(now), parent_pid: std::process::id() });
        }
    }
    let mut data = tracked_data(t, snap, snap.current_tool.as_deref().map(rollout::tool_label));
    data.insert("promptTime".into(), Value::from(now));
    env.post_for(&t.session, "task_running", model_of(snap), Some(data));
    t.last_running_post = now;
    t.waiting = false;
}

fn complete_turn(env: &mut dyn Env, t: &mut Tracked, snap: &Snapshot, failed: bool, error: &str) {
    t.open = false;
    t.waiting = false;
    env.clear_dismissal(&t.session);
    // the hook (or the app server) may have reported this end a moment ago: once is enough
    if env.closed_recently(&t.session, DUPLICATE_WINDOW_MS) {
        return;
    }
    let mut data = tracked_data(t, snap, None);
    if failed {
        data.insert("error".into(), Value::String(error.into()));
    }
    env.post_for(&t.session, if failed { "task_failed" } else { "task_completed" }, model_of(snap), Some(data));
    env.write_close_signal(&t.session);
}

/// Tells the bridge what changed between what it was told and `new`.
fn report(env: &mut dyn Env, t: &mut Tracked, new: &Snapshot, now: i64, origin: Origin) {
    let old = t.last.replace(new.clone());
    if origin == Origin::Adopt && new.is_completed {
        return; // history: a finished turn found at start-up is nobody's news
    }
    for change in rollout::changes(old.as_ref(), new) {
        match change {
            Change::Metadata => {}
            Change::Activity { summary, phase } => match phase {
                Phase::Running => {
                    if !t.open {
                        start_turn(env, t, new, now, origin != Origin::Adopt);
                    } else if t.waiting || now - t.last_running_post >= RUNNING_POST_GAP_MS {
                        post_running(env, t, new, now);
                    }
                }
                Phase::WaitingForApproval | Phase::WaitingForAnswer => {
                    if !t.open {
                        t.open = true;
                    }
                    t.waiting = true;
                    let mut data = tracked_data(t, new, None);
                    data.insert("prompt".into(), Value::String(summary));
                    env.post_for(&t.session, "waiting_for_input", model_of(new), Some(data));
                }
                Phase::Completed => {}
            },
            Change::Completed { summary, interrupted: _ } => {
                if t.open {
                    complete_turn(env, t, new, false, &summary);
                } else if origin == Origin::Fresh && now - new.updated_at.unwrap_or(0) <= FRESH_COMPLETION_MS {
                    // a turn that began and ended between two looks
                    start_turn(env, t, new, now, false);
                    complete_turn(env, t, new, false, &summary);
                }
            }
        }
    }
}

// ── is the program still there ───────────────────────────────────────────────────────────────────────────────────────────

/// The lower-case names (macOS: paths) of the processes, one per entry; `None` when the system would not say.
fn process_names() -> Option<Vec<String>> {
    #[cfg(windows)]
    {
        let out = waitplay_core::subprocess::output("tasklist", &["/FO", "CSV", "/NH"], Duration::from_secs(8))?;
        Some(parse_tasklist(&out))
    }
    #[cfg(not(windows))]
    {
        let out = waitplay_core::subprocess::output("/bin/ps", &["-Ao", "comm="], Duration::from_secs(5))?;
        Some(out.lines().map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty()).collect())
    }
}

/// `"Image.exe","1234",...` per line: the image names.
pub fn parse_tasklist(csv: &str) -> Vec<String> {
    csv.lines().filter_map(|l| l.trim().strip_prefix('"')?.split('"').next().map(str::to_lowercase)).filter(|n| !n.is_empty()).collect()
}

fn base_name(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

/// Is any Codex program running (the CLI, the desktop app, the editor extension's server)?
pub fn codex_alive(names: &[String]) -> bool {
    names.iter().any(|n| base_name(n).starts_with("codex"))
}

/// Is the desktop app running? macOS knows its bundle; elsewhere the desktop app's program is just another `codex`.
pub fn desktop_alive(names: &[String]) -> bool {
    if cfg!(target_os = "macos") {
        names.iter().any(|n| n.contains("/codex.app/contents/macos/"))
    } else {
        codex_alive(names)
    }
}

/// Where the desktop app's own program is and how to talk to it: started while Codex.app runs, asked which threads are loaded, then
/// listened to.
struct AppLink {
    program: Option<PathBuf>,
    resolved_at: i64,
    client: Option<app_server::Client>,
    next_try: i64,
    /// Threads with an open turn, by the link's account.
    active: HashSet<String>,
}

impl AppLink {
    fn new() -> AppLink {
        AppLink { program: None, resolved_at: i64::MIN, client: None, next_try: 0, active: HashSet::new() }
    }

    fn tick(&mut self, env: &mut dyn Env, now: i64, desktop_running: &dyn Fn() -> bool, tracked: &dyn Fn(&str) -> bool) {
        if now - self.resolved_at > 60_000 {
            self.resolved_at = now;
            self.program = app_server::desktop_executable();
        }
        if self.program.is_none() {
            return;
        }
        if self.client.as_mut().is_some_and(|c| !c.is_running()) {
            self.client = None;
        }
        if self.client.is_none() {
            if now < self.next_try || !desktop_running() {
                return;
            }
            self.next_try = now + 30_000;
            let Some(program) = self.program.clone() else { return };
            match app_server::Client::start(&program) {
                Ok(mut client) => {
                    env.log("[Codex Watcher] Connected to Codex app-server.");
                    match client.list_loaded_threads() {
                        Ok(threads) => {
                            for thread in threads.into_iter().filter(|t| !t.ephemeral) {
                                if !tracked(&thread.id) {
                                    self.apply(env, app_server::Update::Started { thread: thread.clone() });
                                    if thread.status.kind == app_server::ThreadStatusKind::Active {
                                        self.apply(env, app_server::Update::Running { thread_id: thread.id.clone() });
                                    }
                                }
                            }
                        }
                        Err(e) => env.log(&format!("[Codex Watcher] Failed to list loaded Codex threads: {}", e)),
                    }
                    self.client = Some(client);
                }
                Err(e) => env.log(&format!("[Codex Watcher] Failed to connect to Codex app-server: {}", e)),
            }
            return;
        }
        if !desktop_running() {
            if let Some(mut c) = self.client.take() {
                c.stop();
            }
            self.active.clear();
            return;
        }
        let notifications = self.client.as_mut().map(|c| c.poll_notifications()).unwrap_or_default();
        for n in notifications {
            let active = self.active.clone();
            for update in app_server::updates_for(&n, tracked, &|id| active.contains(id)) {
                self.apply(env, update);
            }
        }
    }

    fn apply(&mut self, env: &mut dyn Env, update: app_server::Update) {
        use app_server::Update;
        let desktop = |cwd: &str| {
            let mut d = Map::new();
            d.insert("terminal".into(), Value::String("Codex.app".into()));
            if !cwd.is_empty() {
                d.insert("cwd".into(), Value::String(cwd.into()));
            }
            d
        };
        match update {
            Update::Started { thread } => {
                let session = rollout::session_id_for(&thread.id);
                let mut d = desktop(&thread.cwd);
                if !thread.preview.is_empty() {
                    d.insert("intent".into(), Value::String(app_server::thread_summary(&thread)));
                }
                env.post_for(&session, "session_started", None, Some(d));
            }
            Update::Waiting { thread_id, prompt } => {
                self.active.insert(thread_id.clone());
                env.post_for(&rollout::session_id_for(&thread_id), "waiting_for_input", None, Some(obj(vec![("prompt", Value::String(prompt)), ("terminal", Value::String("Codex.app".into()))])));
            }
            Update::Running { thread_id } => {
                let session = rollout::session_id_for(&thread_id);
                if self.active.insert(thread_id) {
                    env.clear_dismissal(&session);
                    env.clear_close_signal(&session);
                }
                env.post_for(&session, "task_running", None, Some(desktop("")));
            }
            Update::TurnDone { thread_id, summary, failed } => {
                if !self.active.remove(&thread_id) {
                    return;
                }
                let session = rollout::session_id_for(&thread_id);
                env.clear_dismissal(&session);
                if env.closed_recently(&session, DUPLICATE_WINDOW_MS) {
                    return;
                }
                let mut d = desktop("");
                if failed {
                    d.insert("error".into(), Value::String(summary));
                }
                env.post_for(&session, if failed { "task_failed" } else { "task_completed" }, None, Some(d));
                env.write_close_signal(&session);
            }
            Update::Closed { thread_id } => {
                self.active.remove(&thread_id);
                env.post_for(&rollout::session_id_for(&thread_id), "session_ended", None, Some(desktop("")));
            }
        }
    }
}

pub struct CodexWatcher {
    discovery: Discovery,
    tracked: HashMap<PathBuf, Tracked>,
    started: bool,
    next_scan: i64,
    next_beat: Option<i64>,
    next_maintain: i64,
    next_link: i64,
    archived_dir: PathBuf,
    max_silent_ms: i64,
    link: Option<AppLink>,
    /// Looks at the processes (a closure so that tests need none).
    processes: Box<dyn Fn() -> Option<Vec<String>>>,
}

impl CodexWatcher {
    pub fn new(sessions_root: PathBuf, archived_dir: PathBuf, max_silent_ms: i64) -> CodexWatcher {
        CodexWatcher {
            discovery: Discovery::new(sessions_root, MAX_AGE_MS, MAX_FILES),
            tracked: HashMap::new(),
            started: false,
            next_scan: 0,
            next_beat: None,
            next_maintain: 0,
            next_link: 0,
            archived_dir,
            max_silent_ms,
            link: None,
            processes: Box::new(process_names),
        }
    }

    pub fn with_app_link(mut self) -> CodexWatcher {
        self.link = Some(AppLink::new());
        self
    }

    pub fn tracked_sessions(&self) -> Vec<&str> {
        self.tracked.values().map(|t| t.session.as_str()).collect()
    }

    fn scan(&mut self, env: &mut dyn Env, now: i64) {
        let candidates = self.discovery.candidates(now);
        let keep: HashSet<PathBuf> = candidates.iter().map(|c| c.path.clone()).chain(self.tracked.keys().cloned()).collect();
        self.discovery.retain(&keep);
        let baseline = !self.started;
        for c in candidates {
            if self.tracked.contains_key(&c.path) || now - c.modified_at > ADOPT_WINDOW_MS {
                continue;
            }
            let Some(record) = self.discovery.refresh(&c.path) else { continue };
            // two rollouts of one session (a resumed thread keeps appending to its first file, but Codex may also fork): one follower
            if self.tracked.values().any(|t| t.session == rollout::session_id_for(&record.session_id)) {
                continue;
            }
            let mut t = Tracked {
                session: rollout::session_id_for(&record.session_id),
                cwd: record.cwd.clone(),
                desktop: record.is_codex_desktop,
                last: None,
                open: false,
                waiting: false,
                stamp: (c.size, c.modified_at),
                changed_at: now,
                last_running_post: i64::MIN / 2,
            };
            report(env, &mut t, &record.snapshot, now, if baseline { Origin::Adopt } else { Origin::Fresh });
            if baseline && t.open {
                env.log(&format!("[Codex Watcher] Following {} ({})", t.session, record.title));
            }
            self.tracked.insert(c.path.clone(), t);
        }
        self.started = true;
    }

    fn follow(&mut self, env: &mut dyn Env, now: i64) {
        let paths: Vec<PathBuf> = self.tracked.keys().cloned().collect();
        for path in paths {
            let Ok(meta) = std::fs::metadata(&path) else {
                // the file is gone (archived, deleted): a turn still open on it is over
                if let Some(mut t) = self.tracked.remove(&path) {
                    if t.open {
                        let snap = t.last.clone().unwrap_or_default();
                        complete_turn(env, &mut t, &snap, false, "Transcript removed.");
                    }
                }
                continue;
            };
            let modified = meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
            let stamp = (meta.len(), modified);
            let Some(t) = self.tracked.get_mut(&path) else { continue };
            if stamp == t.stamp {
                if !t.open && now - modified > MAX_AGE_MS {
                    self.tracked.remove(&path);
                }
                continue;
            }
            t.stamp = stamp;
            t.changed_at = now;
            let Some(record) = self.discovery.refresh(&path) else { continue };
            report(env, t, &record.snapshot, now, Origin::Update);
        }
    }

    /// Sessions of the desktop app whose thread was archived or whose transcript vanished, and turns whose program is gone.
    fn maintain(&mut self, env: &mut dyn Env, now: i64) {
        let archived = rollout::archived_session_ids(&self.archived_dir);
        let mut ended: Vec<PathBuf> = Vec::new();
        for (path, t) in self.tracked.iter_mut() {
            if !t.desktop {
                continue;
            }
            match rollout::reconcile(&t.session, t.open, Some(path.as_path()), &archived, &|p| p.exists()) {
                Some(rollout::Reconcile::Archived) => {
                    if t.open {
                        let snap = t.last.clone().unwrap_or_default();
                        complete_turn(env, t, &snap, false, "Codex thread archived.");
                    }
                    env.post_for(&t.session, "session_ended", None, None);
                    ended.push(path.clone());
                }
                Some(rollout::Reconcile::Stalled) => {
                    let snap = t.last.clone().unwrap_or_default();
                    complete_turn(env, t, &snap, false, "Turn stalled.");
                }
                None => {}
            }
        }
        for p in ended {
            self.tracked.remove(&p);
        }
        // a turn that has been silent for a while and whose Codex is gone will never say it is over
        let silent: Vec<PathBuf> = self.tracked.iter().filter(|(_, t)| t.open && !t.waiting && now - t.changed_at >= DEAD_AFTER_SILENCE_MS).map(|(p, _)| p.clone()).collect();
        if silent.is_empty() {
            return;
        }
        let Some(names) = (self.processes)() else { return };
        let (desktop_alive, any_alive) = (desktop_alive(&names), codex_alive(&names));
        for p in silent {
            let Some(t) = self.tracked.get_mut(&p) else { continue };
            if (t.desktop && !desktop_alive) || (!t.desktop && !any_alive) {
                let snap = t.last.clone().unwrap_or_default();
                env.log(&format!("[Codex Watcher] {} is silent and Codex is not running: closing its turn.", t.session));
                complete_turn(env, t, &snap, false, "Codex stopped.");
            }
        }
    }

}

impl Watcher for CodexWatcher {
    fn poll(&mut self, env: &mut dyn Env) {
        let now = env.now_ms();
        if now >= self.next_scan {
            self.next_scan = now + SCAN_EVERY_MS;
            self.scan(env, now);
        }
        self.follow(env, now);
        if now >= self.next_maintain {
            self.next_maintain = now + MAINTAIN_EVERY_MS;
            self.maintain(env, now);
        }
        if self.link.is_some() && now >= self.next_link {
            self.next_link = now + APP_SERVER_EVERY_MS;
            if let Some(mut link) = self.link.take() {
                let sessions: HashSet<String> = self.tracked.values().map(|t| t.session.clone()).collect();
                let procs = &self.processes;
                link.tick(env, now, &|| procs().is_some_and(|n| desktop_alive(&n)), &|thread| sessions.contains(&rollout::session_id_for(thread)));
                self.link = Some(link);
            }
        }
        // heartbeats: only for turns that moved recently
        let eligible = self.tracked.values().any(|t| t.open && !t.waiting && now - t.changed_at < self.max_silent_ms);
        self.next_beat = match (eligible, self.next_beat) {
            (true, Some(b)) => Some(b),
            (true, None) => Some(now + BEAT_EVERY_MS),
            (false, _) => None,
        };
    }

    fn deadline(&self) -> Option<i64> {
        self.next_beat
    }

    fn fire(&mut self, env: &mut dyn Env) {
        let now = env.now_ms();
        if self.next_beat.is_some_and(|b| now >= b) {
            let sessions: Vec<String> = self.tracked.values().filter(|t| t.open && !t.waiting && now - t.changed_at < self.max_silent_ms).map(|t| t.session.clone()).collect();
            for s in sessions {
                env.post_for(&s, "heartbeat", None, None);
            }
            self.next_beat = Some(now + BEAT_EVERY_MS);
        }
    }

    fn is_idle(&self) -> bool {
        !self.tracked.values().any(|t| t.open)
    }
}

pub fn sessions_root() -> PathBuf {
    common::env_path_or("WAITPLAY_CODEX_SESSIONS_DIR", || paths::codex_home().unwrap_or_else(|| common::home_dir().join(".codex")).join("sessions"))
}

fn archived_root() -> PathBuf {
    sessions_root().parent().map(|p| p.join("archived_sessions")).unwrap_or_else(|| PathBuf::from("archived_sessions"))
}

fn max_silent_ms() -> i64 {
    std::env::var("CODEX_WATCH_MAX_SILENT_MS").ok().and_then(|v| v.trim().parse::<i64>().ok()).filter(|v| *v > 0).unwrap_or(DEFAULT_MAX_SILENT_MS)
}

pub fn run_watch() -> ! {
    let root = sessions_root();
    println!("=======================================================");
    println!("  Vibe Play Companion Watcher for Codex");
    println!("  Codex sessions: {}", root.display());
    println!("  Bridge Target: http://127.0.0.1:{}", paths::bridge_port());
    println!("=======================================================");
    let mut env = RealEnv::new(AGENT, SESSION);
    let mut watcher = CodexWatcher::new(root, archived_root(), max_silent_ms()).with_app_link();
    run_loop(POLL_MS, &mut watcher, &mut env)
}

// ---------------------------------------------------------------------------------------------------------------------
// codex-test-turn

/// The three-step simulated Codex turn: started, running a tool at +3 s, completed at +7 s.
pub fn run_test_turn() {
    fn post(event: &str, data: Option<serde_json::Map<String, Value>>) {
        common::post_event_quiet(&common::event_payload("codex", SESSION, event, None, None, data));
    }
    println!(">>> [1/3] Simulating: User gives prompt to ChatGPT / Codex...");
    println!(">>> ChatGPT starts reasoning and searching...");
    post("task_started", None);

    println!(">>> Popping Native Vibe Play game window and forcing to top-most...");
    // No arguments: exactly what the old script did (the app opens its default window)
    common::spawn_app_raw(&[]);
    std::thread::sleep(Duration::from_millis(3000));

    println!(">>> [2/3] Agent is still thinking and running tools (game stays open)...");
    post("task_running", Some(common::obj(vec![("tool", json!("WebSearch"))])));
    std::thread::sleep(Duration::from_millis(4000));

    println!(">>> [3/3] ChatGPT completed response! Quitting game & closing window...");
    post("task_completed", None);
    std::thread::sleep(Duration::from_millis(1000));
    println!(">>> Test completed cleanly.");
}

// ---------------------------------------------------------------------------------------------------------------------
// popup

/// Replacement for popup.ps1 (`show` / `close`), which opened the companion in an Edge/Chrome `--app` window and found it
/// again by title. The native app is that companion now: `show` launches it (or wakes the running one), `close` writes the
/// quit signal the app watches. Nothing in the repo called popup.ps1; this keeps the two verbs available.
pub fn run_popup(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("show") => {
            if let Some(exe) = paths::app_exe() {
                let _ = process::spawn_detached(&exe, &["--open".to_string()]);
            }
            0
        }
        Some("close") => {
            signals::write_quit_signal();
            0
        }
        _ => {
            eprintln!("Usage: waitplay-hook popup <show|close>");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::mock::MockEnv;

    fn scratch(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!("wp-codex-watch-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn env_of(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| map.get(k).cloned()
    }

    fn payload(event: &str) -> Value {
        json!({"cwd": "/tmp/demo", "hook_event_name": event, "model": "gpt-5-codex", "permission_mode": "default", "session_id": "s1", "transcript_path": null, "turn_id": "turn-1"})
    }

    // ── payload ──

    #[test]
    fn a_permission_request_with_only_a_description_is_still_readable() {
        let mut data = payload("PermissionRequest");
        data["tool_name"] = json!("apply_patch");
        data["tool_input"] = json!({"description": "Apply a focused patch to Sources/App.swift", "path": "Sources/App.swift"});
        let p = HookPayload::decode(&data).unwrap();
        assert_eq!(p.event, HookEvent::PermissionRequest);
        assert_eq!(p.command_text(), None);
        assert_eq!(p.permission_request_title(), "Apply code patch");
        assert_eq!(p.permission_request_summary(), "Apply a focused patch to Sources/App.swift");
        assert_eq!(p.permission_request_affected_path(), "Apply a focused patch to Sources/App.swift");
        assert_eq!(classify(&p), Action::Permission);
    }

    #[test]
    fn titles_and_summaries_of_permission_requests() {
        let mut p = HookPayload::new("/w", HookEvent::PermissionRequest, "s");
        assert_eq!((p.permission_request_title().as_str(), p.permission_request_summary().as_str()), ("Approve Codex action", "Codex is requesting permission."));
        p.tool_name = Some("Bash".into());
        p.tool_input = Some(json!({"command": "rm -rf build\n  && ls"}));
        assert_eq!(p.permission_request_title(), "Run Bash command");
        assert_eq!(p.permission_request_summary(), "Codex wants to run: rm -rf build && ls");
        assert_eq!(p.permission_request_affected_path(), "rm -rf build\n  && ls");
        p.tool_name = Some("mcp__fs__read".into());
        p.tool_input = None;
        assert_eq!((p.permission_request_title().as_str(), p.permission_request_summary().as_str()), ("Approve mcp__fs__read", "Codex wants to use mcp__fs__read."));
        assert_eq!(p.permission_request_affected_path(), "mcp__fs__read");
        p.tool_name = Some("shell".into());
        assert_eq!(p.permission_request_title(), "Run Bash command");
    }

    #[test]
    fn desktop_context_never_becomes_the_prompt() {
        let context = r#"<external_codex_apps_open_page>{"page_id":null}</external_codex_apps_open_page>"#;
        let mut p = HookPayload::new("/tmp/project", HookEvent::UserPromptSubmit, "desktop-session");
        p.prompt = Some(context.into());
        assert_eq!(p.prompt_preview(), None);
        assert_eq!(classify(&p), Action::Start { prompt: String::new() });
        p.prompt = Some(format!("{}\nPlease fix jumping", context));
        assert_eq!(p.prompt_preview().as_deref(), Some("Please fix jumping"));
        assert_eq!(classify(&p), Action::Start { prompt: "Please fix jumping".into() });
    }

    #[test]
    fn only_codex_events_with_a_session_decode() {
        assert!(HookPayload::decode(&payload("Stop")).is_some());
        assert!(HookPayload::decode(&payload("Notification")).is_none());
        let mut no_session = payload("Stop");
        no_session["session_id"] = json!("");
        assert!(HookPayload::decode(&no_session).is_none());
        assert!(HookPayload::decode(&json!([])).is_none());
        // missing optional fields are fine
        let p = HookPayload::decode(&json!({"hook_event_name": "SessionStart", "session_id": "s", "source": "resume"})).unwrap();
        assert_eq!((p.cwd.as_str(), p.permission_mode.as_str(), p.source.as_deref()), ("", "default", Some("resume")));
        assert_eq!(p.session(), "codex-s");
    }

    #[test]
    fn events_are_classified() {
        let tool = |ev: &str| {
            let mut d = payload(ev);
            d["tool_name"] = json!("apply_patch");
            classify(&HookPayload::decode(&d).unwrap())
        };
        assert_eq!(classify(&HookPayload::decode(&payload("SessionStart")).unwrap()), Action::SessionStart);
        assert_eq!(classify(&HookPayload::decode(&payload("Stop")).unwrap()), Action::Stop);
        assert_eq!(tool("PreToolUse"), Action::Tool { tool: "apply_patch".into() });
        assert_eq!(tool("PostToolUse"), Action::Tool { tool: "apply_patch".into() });
        assert_eq!(classify(&HookPayload::decode(&payload("PreToolUse")).unwrap()), Action::Tool { tool: "Bash".into() });
    }

    #[test]
    fn previews_of_responses_render_like_open_island() {
        let mut p = HookPayload::new("/w", HookEvent::PostToolUse, "s");
        p.tool_response = Some(json!({"b": [1, true, null], "a": "x"}));
        assert_eq!(p.tool_response_preview().as_deref(), Some("{a: x, b: [1, true, null]}"));
        p.last_assistant_message = Some("a\n\nb".into());
        assert_eq!(p.assistant_message_preview().as_deref(), Some("a b"));
        assert_eq!(workspace_name("/Users/u/proj/.claude/worktrees/feature-x"), "proj");
        assert_eq!(workspace_name("C:\\Users\\u\\proj\\.git\\worktrees\\wt"), "proj");
        assert_eq!(workspace_name("C:\\Users\\u\\proj\\"), "proj");
        assert_eq!(workspace_name("/"), "Workspace");
    }

    #[test]
    fn the_answer_codex_reads_back() {
        let allow: Value = serde_json::from_str(&decision_output("allow").unwrap()).unwrap();
        assert_eq!(allow["continue"], true);
        assert_eq!(allow["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
        assert_eq!(allow["hookSpecificOutput"]["decision"]["behavior"], "allow");
        let deny: Value = serde_json::from_str(&decision_output("deny").unwrap()).unwrap();
        assert_eq!(deny["hookSpecificOutput"]["decision"]["behavior"], "deny");
        assert!(deny["hookSpecificOutput"]["decision"]["message"].as_str().unwrap().contains("denied"));
        // "ask in the terminal" and anything else prints nothing
        assert!(decision_output("ask").is_none() && decision_output("gone").is_none() && decision_output("pending").is_none());
    }

    // ── terminal ──

    #[test]
    fn the_terminal_comes_from_term_program_and_the_desktop_app_before_it() {
        let app = |vars: &[(&str, &str)]| infer_terminal_app(&env_of(vars));
        assert_eq!(app(&[("TERM_PROGRAM", "ghostty")]).as_deref(), Some("Ghostty"));
        assert_eq!(app(&[("TERM_PROGRAM", "Apple_Terminal")]).as_deref(), Some("Terminal"));
        assert_eq!(app(&[("TERM_PROGRAM", "iTerm.app")]).as_deref(), Some("iTerm"));
        assert_eq!(app(&[("TERM_PROGRAM", "WarpTerminal")]).as_deref(), Some("Warp"));
        assert_eq!(app(&[("TERM_PROGRAM", "vscode")]).as_deref(), Some("VS Code"));
        assert_eq!(app(&[("WARP_IS_LOCAL_SHELL_SESSION", "1")]).as_deref(), Some("Warp"));
        // a leaked GHOSTTY_RESOURCES_DIR does not win over a real Warp session
        assert_eq!(app(&[("WARP_IS_LOCAL_SHELL_SESSION", "1"), ("GHOSTTY_RESOURCES_DIR", "/x")]).as_deref(), Some("Warp"));
        assert_eq!(app(&[("ITERM_SESSION_ID", "w0t0p0")]).as_deref(), Some("iTerm"));
        assert_eq!(app(&[("TERM_PROGRAM", "rex"), ("REX_BLOCK", "block:1")]).as_deref(), Some("Rex"));
        assert_eq!(app(&[("CMUX_WORKSPACE_ID", "w"), ("TERM_PROGRAM", "ghostty")]).as_deref(), Some("cmux"));
        assert_eq!(app(&[("ZELLIJ", "0"), ("TERM_PROGRAM", "ghostty")]).as_deref(), Some("Zellij"));
        assert_eq!(app(&[("TERMINAL_EMULATOR", "JetBrains-JediTerm"), ("__CFBundleIdentifier", "com.jetbrains.rustrover")]).as_deref(), Some("RustRover"));
        assert_eq!(app(&[("TERMINAL_EMULATOR", "JetBrains-JediTerm")]).as_deref(), Some("IntelliJ IDEA"));
        assert_eq!(app(&[("WT_SESSION", "guid")]).as_deref(), Some("Windows Terminal"));
        assert_eq!(app(&[]), None);
        // the desktop app, even when it was started from a terminal that leaks its TERM_PROGRAM
        assert_eq!(app(&[("__CFBundleIdentifier", "com.openai.codex"), ("TERM_PROGRAM", "ghostty")]).as_deref(), Some("Codex.app"));
        for originator in ["Codex", "Codex Desktop", "codex_work_desktop"] {
            assert_eq!(app(&[("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", originator)]).as_deref(), Some("Codex.app"), "{}", originator);
        }
        assert_eq!(app(&[("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "third-party")]), None);
    }

    #[test]
    fn internal_invocations_are_not_sessions() {
        let dir = scratch("internal");
        let review = dir.join("review.jsonl");
        std::fs::write(&review, "{\"type\":\"session_meta\",\"payload\":{\"thread_source\":\"guardian_review\"}}\n").unwrap();
        let mut p = HookPayload::new("/tmp/project", HookEvent::SessionStart, "guardian");
        p.terminal_app = Some("Codex.app".into());
        p.transcript_path = Some(review.to_string_lossy().into_owned());
        assert!(is_internal(&p));
        std::fs::write(&review, "{\"type\":\"session_meta\",\"payload\":{\"thread_source\":\"user\"}}\n").unwrap();
        assert!(!is_internal(&p));
        // the desktop app's title generation has no transcript
        p.transcript_path = None;
        assert!(is_internal(&p));
        p.terminal_app = Some("Ghostty".into());
        assert!(!is_internal(&p), "a CLI hook without a transcript is still a session");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── notify, heartbeat ──

    #[test]
    fn notify_names_its_thread() {
        let args = vec!["{\"type\":\"agent-turn-complete\",\"thread-id\":\"abc-123\",\"cwd\":\"/w\"}".to_string()];
        let p = notify_payload(&args).unwrap();
        assert_eq!(p["thread-id"], "abc-123");
        assert_eq!(notify_payload(&["turn-ended".to_string(), "not json".to_string()]), None);
        assert_eq!(notify_payload(&[]), None);
    }

    #[test]
    fn the_end_of_a_turn_is_read_from_what_the_rollout_gained() {
        let dir = scratch("end");
        let f = dir.join("rollout.jsonl");
        std::fs::write(&f, "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n").unwrap();
        let offset = std::fs::metadata(&f).unwrap().len();
        assert_eq!(turn_end_since(&f, offset), TurnEnd::Running);
        let mut text = std::fs::read_to_string(&f).unwrap();
        text.push_str("{\"type\":\"event_msg\",\"payload\":{\"type\":\"turn_aborted\"}}\n");
        std::fs::write(&f, &text).unwrap();
        assert_eq!(turn_end_since(&f, offset), TurnEnd::Aborted);
        // an interruption before the prompt does not count
        assert_eq!(turn_end_since(&f, std::fs::metadata(&f).unwrap().len()), TurnEnd::Running);
        text.push_str("{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n");
        std::fs::write(&f, &text).unwrap();
        assert_eq!(turn_end_since(&f, offset), TurnEnd::Complete);
        assert_eq!(turn_end_since(&dir.join("missing.jsonl"), 0), TurnEnd::Running);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn processes_are_read_from_the_task_list() {
        let csv = "\"System\",\"4\",\"Services\",\"0\",\"20 K\"\r\n\"codex-x86_64-pc-windows-msvc.exe\",\"88\",\"Console\",\"1\",\"50 K\"\r\n\"Code.exe\",\"9\",\"Console\",\"1\",\"1 K\"\r\n";
        let names = parse_tasklist(csv);
        assert_eq!(names, ["system", "codex-x86_64-pc-windows-msvc.exe", "code.exe"]);
        assert!(codex_alive(&names));
        assert!(!codex_alive(&names[..1]));
        assert!(codex_alive(&["/applications/codex.app/contents/macos/codex".to_string()]));
        assert!(!codex_alive(&["/usr/bin/vim".to_string()]));
    }

    // ── watcher ──

    fn line(ts: &str, kind: &str, payload: Value) -> String {
        json!({"timestamp": ts, "type": kind, "payload": payload}).to_string() + "\n"
    }

    fn meta(id: &str, extra: Value) -> String {
        let mut payload = json!({"id": id, "cwd": "/Users/u/proj", "timestamp": "2026-04-02T04:00:00.000Z"});
        for (k, v) in extra.as_object().unwrap() {
            payload[k] = v.clone();
        }
        line("2026-04-02T04:00:00.000Z", "session_meta", payload)
    }

    fn append(path: &Path, text: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    /// `archived_sessions/` sits next to `sessions/`: a sibling of the scratch folder.
    fn archive_dir(dir: &Path) -> PathBuf {
        let mut name = dir.file_name().unwrap().to_os_string();
        name.push("-archived");
        dir.with_file_name(name)
    }

    fn watcher(dir: &Path) -> (CodexWatcher, MockEnv) {
        let mut env = MockEnv::new();
        env.now = now_ms();
        let mut w = CodexWatcher::new(dir.to_path_buf(), archive_dir(dir), DEFAULT_MAX_SILENT_MS);
        w.processes = Box::new(|| None);
        w.poll(&mut env); // the baseline
        (w, env)
    }

    #[test]
    fn a_new_rollout_is_followed_from_prompt_to_completion() {
        let dir = scratch("flow");
        let (mut w, mut env) = watcher(&dir);
        assert!(env.posts.is_empty());
        let file = dir.join("2026").join("04").join("02").join("rollout-2026-04-02T04-00-00-s1.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        append(&file, &meta("019ef332-b281-7292-874f-4cf8787fb4b8", json!({})));
        append(&file, &line("2026-04-02T04:00:01.000Z", "turn_context", json!({"model": "gpt-5-codex"})));
        append(&file, &line("2026-04-02T04:00:02.000Z", "event_msg", json!({"type": "user_message", "message": "Fix the login bug"})));
        env.advance(SCAN_EVERY_MS);
        w.poll(&mut env);
        let session = "codex-019ef332-b281-7292-874f-4cf8787fb4b8";
        assert_eq!(env.events_of(session), ["task_running"]);
        assert_eq!(env.pops.len(), 1);
        assert_eq!(env.pops[0].session, session);
        assert!(env.calls.contains(&format!("unclose:{}", session)));
        assert_eq!(env.posts[0].1, Some(json!("gpt-5-codex")));
        let d = env.data(0);
        assert_eq!((d["cwd"].as_str(), d["intent"].as_str()), (Some("/Users/u/proj"), Some("Fix the login bug")));
        assert!(!w.is_idle());

        // a tool, then a question for the user, then the user's answer lets it go on
        append(&file, &line("2026-04-02T04:00:03.000Z", "response_item", json!({"type": "function_call", "name": "exec_command", "arguments": "{\"cmd\":\"cargo test\"}"})));
        env.advance(RUNNING_POST_GAP_MS);
        w.poll(&mut env);
        assert_eq!(env.events_of(session), ["task_running", "task_running"]);
        assert_eq!(env.data(1)["tool"], "Command");
        append(&file, &line("2026-04-02T04:00:04.000Z", "event_msg", json!({"type": "exec_approval_request", "reason": "Run cargo test?"})));
        env.advance(10);
        w.poll(&mut env);
        assert_eq!(env.events_of(session).last(), Some(&"waiting_for_input"));
        assert_eq!(env.data(2)["prompt"], "Run cargo test?");
        // a waiting session is not kept "working" by heartbeats
        assert_eq!(w.deadline(), None);
        append(&file, &line("2026-04-02T04:00:05.000Z", "event_msg", json!({"type": "exec_command_begin", "command": ["cargo", "test"]})));
        env.advance(10);
        w.poll(&mut env);
        assert_eq!(env.events_of(session).last(), Some(&"task_running"));
        assert!(w.deadline().is_some());

        // the turn ends
        append(&file, &line("2026-04-02T04:00:06.000Z", "event_msg", json!({"type": "task_complete", "last_agent_message": "Fixed."})));
        env.advance(10);
        w.poll(&mut env);
        assert_eq!(env.events_of(session).last(), Some(&"task_completed"));
        let n = env.calls.len();
        assert_eq!(env.calls[n - 2..], ["post:task_completed".to_string(), format!("close:{}", session)]);
        assert!(w.is_idle());
        // trailing records and a later look change nothing
        append(&file, &line("2026-04-02T04:00:07.000Z", "response_item", json!({"type": "function_call_output", "call_id": "c", "output": "x"})));
        env.advance(10);
        w.poll(&mut env);
        assert_eq!(env.events_of(session).iter().filter(|e| **e == "task_completed").count(), 1);

        // the next prompt starts a new turn in the same file
        append(&file, &line("2026-04-02T04:01:00.000Z", "event_msg", json!({"type": "user_message", "message": "Now the logout"})));
        env.advance(10);
        w.poll(&mut env);
        assert_eq!(env.events_of(session).last(), Some(&"task_running"));
        assert_eq!(env.pops.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_completion_the_hook_just_reported_is_not_reported_again() {
        let dir = scratch("dedupe");
        let (mut w, mut env) = watcher(&dir);
        let file = dir.join("rollout-a.jsonl");
        append(&file, &meta("t-dedupe", json!({})));
        append(&file, &line("2026-04-02T04:00:02.000Z", "event_msg", json!({"type": "user_message", "message": "go"})));
        env.advance(SCAN_EVERY_MS);
        w.poll(&mut env);
        assert_eq!(env.events_of("codex-t-dedupe"), ["task_running"]);
        // the Stop hook wrote the close signal first
        env.write_close_signal("codex-t-dedupe");
        append(&file, &line("2026-04-02T04:00:06.000Z", "event_msg", json!({"type": "task_complete", "last_agent_message": "Done."})));
        env.advance(10);
        w.poll(&mut env);
        assert_eq!(env.events_of("codex-t-dedupe"), ["task_running"], "no second completion");
        assert!(w.is_idle());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_found_at_start_is_not_news_but_a_running_turn_is_adopted_silently() {
        let dir = scratch("adopt");
        let done = dir.join("rollout-done.jsonl");
        append(&done, &meta("t-done", json!({})));
        append(&done, &line("2026-04-02T04:00:02.000Z", "event_msg", json!({"type": "user_message", "message": "old"})));
        append(&done, &line("2026-04-02T04:00:03.000Z", "event_msg", json!({"type": "task_complete", "last_agent_message": "ok"})));
        let busy = dir.join("rollout-busy.jsonl");
        append(&busy, &meta("t-busy", json!({"originator": "Codex Desktop"})));
        append(&busy, &line("2026-04-02T04:00:02.000Z", "event_msg", json!({"type": "user_message", "message": "still working"})));
        let (mut w, mut env) = watcher(&dir);
        assert!(env.events_of("codex-t-done").is_empty());
        assert_eq!(env.events_of("codex-t-busy"), ["task_running"]);
        assert!(env.pops.is_empty(), "adopting a turn never opens the entertainment window");
        assert_eq!(env.data(0)["terminal"], "Codex.app");
        assert_eq!(w.tracked_sessions().len(), 2);
        // the finished one starts a new turn later
        append(&done, &line("2026-04-02T04:10:00.000Z", "event_msg", json!({"type": "user_message", "message": "new"})));
        env.advance(10);
        w.poll(&mut env);
        assert_eq!(env.events_of("codex-t-done"), ["task_running"]);
        assert_eq!(env.pops.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn internal_reviews_and_old_rollouts_are_ignored() {
        let dir = scratch("ignore");
        let (mut w, mut env) = watcher(&dir);
        let review = dir.join("rollout-review.jsonl");
        append(&review, &meta("t-review", json!({"thread_source": "guardian_review"})));
        append(&review, &line("2026-04-02T04:00:02.000Z", "event_msg", json!({"type": "user_message", "message": "review"})));
        let old = dir.join("rollout-old.jsonl");
        append(&old, &meta("t-old", json!({})));
        append(&old, &line("2026-04-02T04:00:02.000Z", "event_msg", json!({"type": "user_message", "message": "old turn"})));
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(long_ago).unwrap();
        env.advance(SCAN_EVERY_MS);
        w.poll(&mut env);
        assert!(env.posts.is_empty());
        assert!(w.tracked_sessions().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_that_began_and_ended_between_two_looks_is_still_reported() {
        let dir = scratch("quick");
        let (mut w, mut env) = watcher(&dir);
        let file = dir.join("rollout-q.jsonl");
        append(&file, &meta("t-quick", json!({})));
        // the records are stamped far in the future, so the turn counts as having just finished
        let stamp = "2999-01-01T00:00:00.000Z";
        append(&file, &line(stamp, "event_msg", json!({"type": "user_message", "message": "quick"})));
        append(&file, &line(stamp, "event_msg", json!({"type": "task_complete", "last_agent_message": "Done fast."})));
        env.advance(SCAN_EVERY_MS);
        w.poll(&mut env);
        assert_eq!(env.events_of("codex-t-quick"), ["task_running", "task_completed"]);
        assert!(env.pops.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_silent_turn_whose_codex_is_gone_is_closed_and_a_live_one_is_not() {
        let dir = scratch("dead");
        let file = dir.join("rollout-d.jsonl");
        append(&file, &meta("t-dead", json!({})));
        append(&file, &line("2026-04-02T04:00:02.000Z", "event_msg", json!({"type": "user_message", "message": "go"})));
        let (mut w, mut env) = watcher(&dir);
        assert_eq!(env.events_of("codex-t-dead"), ["task_running"]);
        // still running: nothing happens
        w.processes = Box::new(|| Some(vec!["/usr/bin/codex".to_string()]));
        env.advance(DEAD_AFTER_SILENCE_MS + MAINTAIN_EVERY_MS);
        w.poll(&mut env);
        assert_eq!(env.events_of("codex-t-dead"), ["task_running"]);
        // gone
        w.processes = Box::new(|| Some(vec!["/usr/bin/vim".to_string()]));
        env.advance(MAINTAIN_EVERY_MS);
        w.poll(&mut env);
        assert_eq!(env.events_of("codex-t-dead"), ["task_running", "task_completed"]);
        // an unreadable process list proves nothing
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archived_desktop_threads_end_their_session() {
        let dir = scratch("archive");
        let id = "01af0000-b281-7292-874f-4cf8787fb4b8";
        let file = dir.join("rollout-b.jsonl");
        append(&file, &meta(id, json!({"originator": "Codex Desktop"})));
        append(&file, &line("2026-04-02T04:00:02.000Z", "event_msg", json!({"type": "user_message", "message": "go"})));
        // Codex moved the thread's rollout into archived_sessions/ (a sibling of sessions/)
        let archived = archive_dir(&dir);
        std::fs::create_dir_all(&archived).unwrap();
        std::fs::write(archived.join(format!("rollout-2026-04-02T04-00-00-{}.jsonl", id)), "").unwrap();
        let (w, env) = watcher(&dir);
        let session = format!("codex-{}", id);
        assert_eq!(env.events_of(&session), ["task_running", "task_completed", "session_ended"]);
        assert!(w.tracked_sessions().is_empty());
        // a CLI session is not looked at: only the desktop app archives threads this way
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&archived);
    }

    #[test]
    fn a_rollout_that_is_deleted_while_a_turn_is_open_completes_it() {
        let dir = scratch("deleted");
        let file = dir.join("rollout-a.jsonl");
        append(&file, &meta("t-del", json!({})));
        append(&file, &line("2026-04-02T04:00:02.000Z", "event_msg", json!({"type": "user_message", "message": "go"})));
        let (mut w, mut env) = watcher(&dir);
        assert_eq!(env.events_of("codex-t-del"), ["task_running"]);
        std::fs::remove_file(&file).unwrap();
        env.advance(10);
        w.poll(&mut env);
        assert_eq!(env.events_of("codex-t-del"), ["task_running", "task_completed"]);
        assert!(w.tracked_sessions().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn heartbeats_go_to_every_session_that_is_working() {
        let dir = scratch("beat");
        let file = dir.join("rollout-h.jsonl");
        append(&file, &meta("t-beat", json!({})));
        append(&file, &line("2026-04-02T04:00:02.000Z", "event_msg", json!({"type": "user_message", "message": "go"})));
        let (mut w, mut env) = watcher(&dir);
        env.advance(10);
        w.poll(&mut env);
        let due = w.deadline().expect("a working turn keeps the bridge informed");
        assert_eq!(due - env.now, BEAT_EVERY_MS - 10);
        env.advance(BEAT_EVERY_MS);
        w.fire(&mut env);
        assert_eq!(env.events_of("codex-t-beat"), ["task_running", "heartbeat"]);
        // a turn that has produced nothing for too long is no longer "still going"
        env.advance(DEFAULT_MAX_SILENT_MS);
        w.poll(&mut env);
        assert_eq!(w.deadline(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
