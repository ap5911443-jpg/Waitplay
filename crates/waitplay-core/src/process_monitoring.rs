// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Which agent processes are alive and which tracked session each one belongs to. Port of the pure half of
//! `ProcessMonitoringCoordinator.swift` (the matching passes, synthetic sessions, TTY adoption, poll cadence) and of the
//! `ProcessSnapshot` type of `ActiveAgentProcessDiscovery.swift`.
//!
//! Process discovery is the authoritative source of session visibility (`docs/session-state-refactor.md`): a process found keeps its
//! session visible, a process not found for two consecutive polls ends it. The platform half (running `ps`/`lsof`, reading the
//! Windows process table, asking the OS whether Codex.app is running) lives in `waitplay-app`; it hands this module
//! [`ProcessSnapshot`]s and an [`AppRunning`] and gets back sets of session ids for [`SessionState::mark_process_liveness`].
//!
//! Vibe Play additions to the Open Island rules, all additive:
//! * a snapshot may carry the agent's `pid`, and a session may be known by the pid its hook reported: a pid match is the strongest
//!   signal (`pid_matches`), needed on Windows where there is no TTY to match;
//! * `AppRunning` carries the running state of the desktop apps instead of `NSWorkspace` lookups.

use crate::claude::workspace_name;
use crate::session_state::{
    AgentSession, AgentTool, CursorSessionMetadata, JumpTarget, Millis, SessionAttachmentState, SessionOrigin, SessionPhase, SessionState,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

// ── snapshots

/// One running agent process found by process discovery (`ActiveAgentProcessDiscovery.ProcessSnapshot`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessSnapshot {
    pub tool: Option<AgentTool>,
    pub session_id: Option<String>,
    pub working_directory: Option<String>,
    pub terminal_tty: Option<String>,
    pub terminal_app: Option<String>,
    pub transcript_path: Option<String>,
    pub tmux_target: Option<String>,
    pub tmux_socket_path: Option<String>,
    /// Vibe Play: the agent's process id when the scanner knows it.
    pub pid: Option<u32>,
}

impl ProcessSnapshot {
    pub fn new(tool: AgentTool, session_id: Option<&str>, working_directory: Option<&str>, terminal_tty: Option<&str>) -> ProcessSnapshot {
        ProcessSnapshot {
            tool: Some(tool),
            session_id: session_id.map(str::to_string),
            working_directory: working_directory.map(str::to_string),
            terminal_tty: terminal_tty.map(str::to_string),
            ..ProcessSnapshot::default()
        }
    }

    fn tool(&self) -> Option<AgentTool> {
        self.tool
    }
}

/// Which desktop apps are running (Open Island asks `NSWorkspace.shared.runningApplications` by bundle id; Vibe Play's app asks
/// the process table on Windows and `NSWorkspace` on macOS and reports the answer along with the process list).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppRunning {
    pub codex_app: bool,
    pub claude_desktop: bool,
    pub open_code_desktop: bool,
    pub conductor: bool,
    pub cursor: bool,
}

// ── cadence

const STARTUP_POLL_INTERVAL: f64 = 2.0;
const CODEX_APP_RUNNING_PROBE_INTERVAL: f64 = 2.0;
const ACTIVE_POLL_INTERVAL: f64 = 60.0;
const IDLE_POLL_INTERVAL: f64 = 300.0;
/// Staleness windows after which a completed desktop-app session stops being kept alive by the app being open.
pub const CURSOR_STALENESS_MS: Millis = 600_000;
pub const CODEX_APP_STALENESS_MS: Millis = 600_000;
pub const CLAUDE_DESKTOP_STALENESS_MS: Millis = 600_000;
pub const OPEN_CODE_DESKTOP_STALENESS_MS: Millis = 600_000;
pub const CONDUCTOR_STALENESS_MS: Millis = 600_000;
pub const HERMES_STALENESS_MS: Millis = 600_000;
/// A Pi / Oh My Pi extension that has not heartbeated for this long is gone.
pub const PI_HEARTBEAT_TIMEOUT_MS: Millis = 45_000;

/// Seconds between two full reconciliations.
pub fn monitoring_poll_interval(is_resolving_initial_live_sessions: bool, has_tracked_live_sessions: bool) -> f64 {
    if is_resolving_initial_live_sessions {
        return STARTUP_POLL_INTERVAL;
    }
    if has_tracked_live_sessions {
        ACTIVE_POLL_INTERVAL
    } else {
        IDLE_POLL_INTERVAL
    }
}

/// Seconds the monitor loop sleeps between wake-ups (it also checks Codex.app).
pub fn monitoring_wake_interval(is_resolving_initial_live_sessions: bool, has_tracked_live_sessions: bool) -> f64 {
    CODEX_APP_RUNNING_PROBE_INTERVAL.min(monitoring_poll_interval(is_resolving_initial_live_sessions, has_tracked_live_sessions))
}

pub fn should_perform_full_monitor_reconcile(
    now: Millis,
    next_full_reconcile_at: Millis,
    is_resolving_initial_live_sessions: bool,
    has_tracked_live_sessions: bool,
    had_tracked_live_sessions: bool,
) -> bool {
    if is_resolving_initial_live_sessions {
        return true;
    }
    if has_tracked_live_sessions && !had_tracked_live_sessions {
        return true;
    }
    now >= next_full_reconcile_at
}

// ── normalization

/// `URL(fileURLWithPath:).standardizedFileURL.path.lowercased()` of a trimmed path; `None` for an empty one. Backslashes count as
/// separators (Windows) and `.` / `..` / repeated separators are folded.
pub fn normalized_path_for_matching(value: Option<&str>) -> Option<String> {
    let v = value?.trim();
    if v.is_empty() {
        return None;
    }
    let unified = v.replace('\\', "/");
    let unified = unified.strip_prefix("//?/").unwrap_or(&unified).to_string();
    let absolute = unified.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for p in unified.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") && !(parts.len() == 1 && parts[0].ends_with(':')) {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    let out = if absolute { format!("/{}", joined) } else { joined };
    Some(out.to_lowercase())
}

/// A terminal device in its `/dev/...` form; `None` for an empty value.
pub fn normalized_tty_for_matching(value: Option<&str>) -> Option<String> {
    let v = value?.trim();
    if v.is_empty() {
        return None;
    }
    Some(if v.starts_with("/dev/") { v.to_string() } else { format!("/dev/{}", v) })
}

/// The canonical display name of a terminal / IDE for a name seen in a process tree or an environment (`supportedTerminalApp`).
pub fn supported_terminal_app(value: Option<&str>) -> Option<&'static str> {
    let normalized = value?.trim().to_lowercase();
    Some(match normalized.as_str() {
        // Standalone terminals
        "ghostty" => "Ghostty",
        "terminal" | "apple_terminal" => "Terminal",
        "iterm" | "iterm2" | "iterm.app" => "iTerm",
        "cmux" => "cmux",
        "rex" => "Rex",
        "warp" | "warpterminal" => "Warp",
        "kaku" => "Kaku",
        "wezterm" => "WezTerm",
        "zellij" => "Zellij",
        // VS Code family
        "vscode" | "code" | "visual studio code" => "VS Code",
        "vscode-insiders" | "code-insiders" => "VS Code Insiders",
        "cursor" => "Cursor",
        "windsurf" => "Windsurf",
        "trae" => "Trae",
        "zed" => "Zed",
        // JetBrains family
        "intellij" | "idea" => "IntelliJ IDEA",
        "webstorm" => "WebStorm",
        "pycharm" => "PyCharm",
        "goland" => "GoLand",
        "clion" => "CLion",
        "rubymine" => "RubyMine",
        "phpstorm" => "PhpStorm",
        "rider" => "Rider",
        "rustrover" => "RustRover",
        "conductor" => "Conductor",
        // Windows hosts (Vibe Play)
        "windows terminal" | "windowsterminal" | "wt" => "Windows Terminal",
        "alacritty" => "Alacritty",
        "kitty" => "kitty",
        "git bash" | "mintty" => "Git Bash",
        "conemu" => "ConEmu",
        "tabby" => "Tabby",
        "hyper" => "Hyper",
        "powershell" | "pwsh" => "PowerShell",
        "command prompt" | "cmd" => "Command Prompt",
        "wsl" => "WSL",
        _ => return None,
    })
}

fn tool_hint_for_ghostty_pane_title(value: &str) -> Option<AgentTool> {
    let normalized = value.trim().to_lowercase();
    if normalized.contains("codex") {
        return Some(AgentTool::Codex);
    }
    if normalized.contains("claude") {
        return Some(AgentTool::ClaudeCode);
    }
    None
}

fn id_prefix8(id: &str) -> String {
    id.chars().take(8).collect()
}

fn sanitized_ghostty_pane_title(session: &AgentSession) -> String {
    let name = match session.tool {
        AgentTool::Codex => "Codex",
        AgentTool::ClaudeCode => "Claude",
        AgentTool::GeminiCli => "Gemini",
        AgentTool::OpenCode => "OpenCode",
        AgentTool::Qoder => "Qoder",
        AgentTool::QwenCode => "Qwen Code",
        AgentTool::Factory => "Factory",
        AgentTool::Codebuddy => "CodeBuddy",
        AgentTool::Cursor => "Cursor",
        AgentTool::KimiCli => "Kimi",
        AgentTool::GrokBuild => "Grok",
        AgentTool::Pi => "Pi",
        AgentTool::OhMyPi => "Oh My Pi",
        AgentTool::Zcode => "ZCode",
        AgentTool::Hermes => "Hermes",
    };
    format!("{} {}", name, id_prefix8(&session.id))
}

/// A Ghostty pane title written by another tool's session must not be trusted: drop the pane id and rename the pane after the
/// session's own tool (`sanitizeCrossToolGhosttyJumpTargets`).
pub fn sanitize_cross_tool_ghostty_jump_targets(sessions: &[AgentSession]) -> Vec<AgentSession> {
    sessions
        .iter()
        .map(|session| {
            let Some(jump) = &session.jump_target else { return session.clone() };
            if supported_terminal_app(Some(&jump.terminal_app)) != Some("Ghostty") {
                return session.clone();
            }
            let Some(hinted) = tool_hint_for_ghostty_pane_title(&jump.pane_title) else { return session.clone() };
            if hinted == session.tool {
                return session.clone();
            }
            let mut jump = jump.clone();
            jump.terminal_session_id = None;
            jump.pane_title = sanitized_ghostty_pane_title(session);
            let mut s = session.clone();
            s.jump_target = Some(jump);
            s
        })
        .collect()
}

/// A key identifying the terminal place a session is attached to, so two sessions in one place can be told apart from two in
/// different places (`liveAttachmentKey(for:)`).
pub fn live_attachment_key(session: &AgentSession) -> Option<String> {
    let jump = session.jump_target.as_ref()?;
    let terminal_app = supported_terminal_app(Some(&jump.terminal_app)).map(str::to_string).unwrap_or_else(|| jump.terminal_app.trim().to_string());
    if terminal_app.is_empty() {
        return None;
    }

    if session.is_codex_app_session || terminal_app == "Codex.app" {
        let thread_id = jump.codex_thread_id.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let disambiguator = thread_id.unwrap_or(&session.id);
        return Some(format!("codex.app:thread:{}", disambiguator.to_lowercase()));
    }

    if let Some(id) = jump.terminal_session_id.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        return Some(format!("{}:session:{}", terminal_app.to_lowercase(), id.to_lowercase()));
    }
    if let Some(tty) = normalized_tty_for_matching(jump.terminal_tty.as_deref()) {
        return Some(format!("{}:tty:{}", terminal_app.to_lowercase(), tty.to_lowercase()));
    }
    let pane_title = jump.pane_title.trim().to_lowercase();
    let cwd = normalized_path_for_matching(jump.working_directory.as_deref());
    if let Some(cwd) = &cwd {
        if !pane_title.is_empty() {
            return Some(format!("{}:cwd:{}:title:{}", terminal_app.to_lowercase(), cwd, pane_title));
        }
        return Some(format!("{}:cwd:{}", terminal_app.to_lowercase(), cwd));
    }
    None
}

/// The identity of a process for "is this process already represented by a session" (`processIdentityKey`).
pub fn process_identity_key(p: &ProcessSnapshot) -> String {
    [
        p.session_id.clone(),
        normalized_tty_for_matching(p.terminal_tty.as_deref()),
        normalized_path_for_matching(p.working_directory.as_deref()),
        supported_terminal_app(p.terminal_app.as_deref()).map(str::to_string),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("|")
}

// ── matching

#[derive(Clone, Debug, PartialEq)]
pub enum MatchResult {
    Matched(String),
    Ambiguous,
    RejectedConflict,
}

fn session_tty(s: &AgentSession) -> Option<String> {
    normalized_tty_for_matching(s.jump_target.as_ref().and_then(|j| j.terminal_tty.as_deref()))
}

fn session_cwd(s: &AgentSession) -> Option<String> {
    normalized_path_for_matching(s.jump_target.as_ref().and_then(|j| j.working_directory.as_deref()))
}

/// Same matching strategy for OpenCode and Grok: unique TTY (+ optional CWD check), then unique CWD. No blind single-session attach
/// without a signal. `ambiguous_on_cwd_ambiguity`: Grok answers `.ambiguous` for several CWD matches, OpenCode falls through to the
/// same answer, so both return `Ambiguous` either way.
pub fn unique_tracked_session_by_tty_cwd(process: &ProcessSnapshot, sessions: &[&AgentSession], claimed: &HashSet<String>) -> MatchResult {
    let unclaimed: Vec<&&AgentSession> = sessions.iter().filter(|s| !claimed.contains(&s.id)).collect();
    if unclaimed.is_empty() {
        return MatchResult::Ambiguous;
    }
    let process_cwd = normalized_path_for_matching(process.working_directory.as_deref());

    if let Some(tty) = normalized_tty_for_matching(process.terminal_tty.as_deref()) {
        let candidates: Vec<&&AgentSession> = unclaimed.iter().copied().filter(|s| session_tty(s).as_deref() == Some(tty.as_str())).collect();
        if candidates.len() == 1 {
            let candidate = candidates[0];
            if let (Some(p), Some(s)) = (&process_cwd, session_cwd(candidate)) {
                if *p != s {
                    // TTY matched, but CWD explicitly differs (e.g., terminal tab was reused in another directory).
                    return MatchResult::RejectedConflict;
                }
            }
            return MatchResult::Matched(candidate.id.clone());
        }
        if !candidates.is_empty() {
            if let Some(p) = &process_cwd {
                let by_cwd: Vec<&&&AgentSession> = candidates.iter().filter(|s| session_cwd(s).as_deref() == Some(p.as_str())).collect();
                if by_cwd.len() == 1 {
                    return MatchResult::Matched(by_cwd[0].id.clone());
                }
            }
            return MatchResult::Ambiguous;
        }
    }

    if let Some(p) = &process_cwd {
        let by_cwd: Vec<&&AgentSession> = unclaimed.iter().copied().filter(|s| session_cwd(s).as_deref() == Some(p.as_str())).collect();
        if by_cwd.len() == 1 {
            return MatchResult::Matched(by_cwd[0].id.clone());
        }
    }
    // We require at least a positive match on TTY or CWD.
    MatchResult::Ambiguous
}

fn modification_ms(path: Option<&str>) -> Option<i64> {
    let path = path.filter(|p| !p.is_empty())?;
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64)
}

fn preferred_gemini_session<'a>(sessions: &[&'a AgentSession]) -> Option<&'a AgentSession> {
    // Swift's `max(by:)` keeps the first of equal elements; Rust's `max_by` the last, hence the reversal
    sessions.iter().copied().rev().max_by(|l, r| {
        let ld = modification_ms(l.gemini_metadata.as_ref().and_then(|m| m.transcript_path.as_deref())).unwrap_or(i64::MIN);
        let rd = modification_ms(r.gemini_metadata.as_ref().and_then(|m| m.transcript_path.as_deref())).unwrap_or(i64::MIN);
        ld.cmp(&rd).then(l.updated_at.cmp(&r.updated_at))
    })
}

fn unique_tracked_gemini_session<'a>(process: &ProcessSnapshot, sessions: &[&'a AgentSession], claimed: &HashSet<String>) -> Option<&'a AgentSession> {
    let unclaimed: Vec<&AgentSession> = sessions.iter().copied().filter(|s| !claimed.contains(&s.id)).collect();
    if unclaimed.is_empty() {
        return None;
    }
    if let Some(tp) = &process.transcript_path {
        if let Some(m) = unclaimed.iter().copied().find(|s| s.gemini_metadata.as_ref().and_then(|g| g.transcript_path.as_ref()) == Some(tp)) {
            return Some(m);
        }
    }
    if let Some(cwd) = &process.working_directory {
        let by_ws: Vec<&AgentSession> =
            unclaimed.iter().copied().filter(|s| s.jump_target.as_ref().and_then(|j| j.working_directory.as_ref()) == Some(cwd)).collect();
        if !by_ws.is_empty() {
            return preferred_gemini_session(&by_ws);
        }
        return None;
    }
    if unclaimed.len() == 1 {
        Some(unclaimed[0])
    } else {
        None
    }
}

fn cursor_exact_matches<'a>(unclaimed: &[&'a AgentSession], id: &str) -> Vec<&'a AgentSession> {
    unclaimed
        .iter()
        .copied()
        .filter(|s| s.id == id || s.cursor_metadata.as_ref().and_then(|m| m.conversation_id.as_deref()) == Some(id))
        .collect()
}

fn unique_tracked_cursor_session<'a>(process: &ProcessSnapshot, sessions: &[&'a AgentSession], claimed: &HashSet<String>) -> Option<&'a AgentSession> {
    let unclaimed: Vec<&AgentSession> = sessions.iter().copied().filter(|s| !claimed.contains(&s.id)).collect();
    if unclaimed.is_empty() {
        return None;
    }
    if let Some(id) = &process.session_id {
        let exact = cursor_exact_matches(&unclaimed, id);
        if exact.len() == 1 {
            return Some(exact[0]);
        }
    }
    let process_cwd = normalized_path_for_matching(process.working_directory.as_deref());
    if let Some(tty) = normalized_tty_for_matching(process.terminal_tty.as_deref()) {
        let tty_matches: Vec<&AgentSession> = unclaimed.iter().copied().filter(|s| session_tty(s).as_deref() == Some(tty.as_str())).collect();
        if tty_matches.len() == 1 {
            return Some(tty_matches[0]);
        }
        if tty_matches.len() > 1 {
            if let Some(p) = &process_cwd {
                let cwd_matches: Vec<&&AgentSession> = tty_matches.iter().filter(|s| session_cwd(s).as_deref() == Some(p.as_str())).collect();
                if cwd_matches.len() == 1 {
                    return Some(cwd_matches[0]);
                }
            }
        }
    }
    if let Some(p) = &process_cwd {
        let cwd_matches: Vec<&AgentSession> = unclaimed.iter().copied().filter(|s| session_cwd(s).as_deref() == Some(p.as_str())).collect();
        if cwd_matches.len() == 1 {
            return Some(cwd_matches[0]);
        }
    }
    None
}

fn claude_tracked_sessions<'a>(
    sessions: &[&'a AgentSession],
    claimed: &HashSet<String>,
    terminal_tty: Option<&str>,
    working_directory: Option<&str>,
) -> Vec<&'a AgentSession> {
    sessions
        .iter()
        .copied()
        .filter(|s| {
            if s.tool != AgentTool::ClaudeCode || claimed.contains(&s.id) {
                return false;
            }
            if let Some(tty) = terminal_tty {
                if session_tty(s).as_deref() != Some(tty) {
                    return false;
                }
            }
            if let Some(cwd) = working_directory {
                if session_cwd(s).as_deref() != Some(cwd) {
                    return false;
                }
            }
            true
        })
        .collect()
}

fn unique_tracked_claude_session<'a>(process: &ProcessSnapshot, sessions: &[&'a AgentSession], claimed: &HashSet<String>) -> Option<&'a AgentSession> {
    let tty = normalized_tty_for_matching(process.terminal_tty.as_deref());
    let cwd = normalized_path_for_matching(process.working_directory.as_deref());

    if let (Some(tty), Some(cwd)) = (&tty, &cwd) {
        let candidates = claude_tracked_sessions(sessions, claimed, Some(tty), Some(cwd));
        if candidates.len() == 1 {
            return Some(candidates[0]);
        }
    }
    if let Some(tty) = &tty {
        let candidates = claude_tracked_sessions(sessions, claimed, Some(tty), None);
        if candidates.len() == 1 {
            return Some(candidates[0]);
        }
    }
    if let Some(cwd) = &cwd {
        // When matching by cwd alone, skip sessions whose TTY is known but differs from the process: they belong to a different
        // terminal and should not consume this process's slot.
        let candidates: Vec<&AgentSession> = claude_tracked_sessions(sessions, claimed, None, Some(cwd))
            .into_iter()
            .filter(|s| match session_tty(s) {
                None => true,
                Some(st) => tty.is_none() || Some(&st) == tty.as_ref(),
            })
            .collect();
        if candidates.len() == 1 {
            return Some(candidates[0]);
        }
        if candidates.len() > 1 {
            // the first of the equally recent ones (Swift's `max(by:)`)
            return candidates.into_iter().rev().max_by_key(|s| s.updated_at);
        }
    }
    None
}

// ── which session a process names

/// Whether `process_session_id` (what a process names: the UUID of the Codex rollout it has open, the UUID of the Claude transcript it
/// has open or was resumed with) is the session `session`. Open Island's session ids ARE those UUIDs; Vibe Play's hooks wrap them
/// (`codex-<thread id>`, `claude-code-<first 12 letters and digits of the conversation id>`), so those are compared through the wrapper.
pub fn session_names_process_id(session: &AgentSession, process_session_id: &str) -> bool {
    let wanted = process_session_id.trim();
    if wanted.is_empty() {
        return false;
    }
    if session.id == wanted {
        return true;
    }
    match session.tool {
        AgentTool::Codex => session.id.strip_prefix("codex-").is_some_and(|thread| thread.eq_ignore_ascii_case(wanted)),
        AgentTool::ClaudeCode => session.id.strip_prefix("claude-code-").is_some_and(|short| {
            let process_short: String = wanted.chars().filter(char::is_ascii_alphanumeric).take(12).collect();
            !short.is_empty() && short.eq_ignore_ascii_case(&process_short)
        }),
        _ => false,
    }
}

// ── liveness

/// Per-session extra signal Vibe Play has and Open Island does not: the pid of the agent's process as its hook reported it.
pub type SessionPids = HashMap<String, u32>;

/// Returns the set of session ids whose backing agent process is still alive, based on [`ProcessSnapshot`] matching and per-tool
/// heuristics (app-level liveness for Cursor, Claude Desktop, Conductor, Codex.app and OpenCode desktop; PID / id / TTY / CWD
/// matching for the CLIs). `now` is the current time in ms. `tools_not_scanned` lists tools the scanner of this operating system
/// cannot see at all: their sessions are reported alive instead of being aged out by a scan that could never find them.
pub fn session_ids_with_alive_processes(
    state: &SessionState,
    active_processes: &[ProcessSnapshot],
    app: &AppRunning,
    now: Millis,
    synthetic_claude_prefix: &str,
    session_pids: &SessionPids,
    tools_not_scanned: &[AgentTool],
) -> BTreeSet<String> {
    let mut alive: BTreeSet<String> = BTreeSet::new();
    let sessions = state.sessions();
    let is_stale = |s: &AgentSession, window: Millis| s.phase == SessionPhase::Completed && s.updated_at + window < now;

    // Vibe Play: the pid the hook reported is the strongest signal.
    let live_pids: HashSet<u32> = active_processes.iter().filter_map(|p| p.pid).collect();
    for s in &sessions {
        if session_pids.get(&s.id).is_some_and(|pid| live_pids.contains(pid)) {
            alive.insert(s.id.clone());
        }
        if tools_not_scanned.contains(&s.tool) && !s.is_demo_session() && !s.is_session_ended {
            alive.insert(s.id.clone());
        }
    }

    // Codex CLI sessions: match by session id directly.
    let codex_process_ids: Vec<&str> = active_processes.iter().filter(|p| p.tool() == Some(AgentTool::Codex)).filter_map(|p| p.session_id.as_deref()).collect();
    // Codex.app sessions: keep alive while the desktop app is running.
    for s in sessions.iter().filter(|s| s.tool == AgentTool::Codex && !s.is_demo_session()) {
        if s.is_codex_app_session {
            if s.is_session_ended {
                continue;
            }
            if app.codex_app && !is_stale(s, CODEX_APP_STALENESS_MS) {
                alive.insert(s.id.clone());
            }
        } else if codex_process_ids.iter().any(|id| session_names_process_id(s, id)) {
            alive.insert(s.id.clone());
        }
    }

    // Claude sessions: multi-pass matching.
    let claude_processes: Vec<&ProcessSnapshot> = active_processes.iter().filter(|p| p.tool() == Some(AgentTool::ClaudeCode)).collect();
    let tracked_claude: Vec<&AgentSession> = sessions.iter().filter(|s| s.tool == AgentTool::ClaudeCode && !is_synthetic_claude_session(s, synthetic_claude_prefix)).collect();
    let mut claimed: HashSet<String> = HashSet::new();
    // Pass 1: exact session id match.
    for p in &claude_processes {
        if let Some(sid) = &p.session_id {
            if let Some(m) = tracked_claude.iter().find(|s| !claimed.contains(&s.id) && session_names_process_id(s, sid)) {
                alive.insert(m.id.clone());
                claimed.insert(m.id.clone());
            }
        }
    }
    // Pass 2: transcript path match.
    for p in &claude_processes {
        if let Some(tp) = &p.transcript_path {
            if let Some(m) = tracked_claude.iter().find(|s| !claimed.contains(&s.id) && s.claude_metadata.as_ref().and_then(|c| c.transcript_path.as_ref()) == Some(tp)) {
                alive.insert(m.id.clone());
                claimed.insert(m.id.clone());
            }
        }
    }
    // Pass 3: TTY + CWD fallback match.
    for p in &claude_processes {
        if let Some(m) = unique_tracked_claude_session(p, &tracked_claude, &claimed) {
            alive.insert(m.id.clone());
            claimed.insert(m.id.clone());
        }
    }

    // OpenCode sessions are hook-managed, but OpenCode does not expose a stable session id through process discovery. Match each
    // active OpenCode process to at most one tracked session.
    let tracked_open_code: Vec<&AgentSession> = sessions.iter().filter(|s| s.tool == AgentTool::OpenCode && !s.is_demo_session()).collect();
    let mut claimed_open_code: HashSet<String> = HashSet::new();
    let mut has_unmatched_open_code = false;
    for p in active_processes.iter().filter(|p| p.tool() == Some(AgentTool::OpenCode)) {
        match unique_tracked_session_by_tty_cwd(p, &tracked_open_code, &claimed_open_code) {
            MatchResult::Matched(id) => {
                alive.insert(id.clone());
                claimed_open_code.insert(id);
            }
            MatchResult::Ambiguous => has_unmatched_open_code = true,
            MatchResult::RejectedConflict => {}
        }
    }
    // Fallback: active OpenCode processes that could not be uniquely matched keep all remaining unclaimed OpenCode sessions alive.
    if has_unmatched_open_code {
        for s in &tracked_open_code {
            if !claimed_open_code.contains(&s.id) {
                alive.insert(s.id.clone());
            }
        }
    }
    if app.open_code_desktop {
        for s in &tracked_open_code {
            if s.jump_target.as_ref().map(|j| j.terminal_app.as_str()) == Some("OpenCode.app") {
                if s.is_session_ended {
                    continue;
                }
                if !is_stale(s, OPEN_CODE_DESKTOP_STALENESS_MS) {
                    alive.insert(s.id.clone());
                }
            }
        }
    }

    // Gemini sessions: unique match per process, preferring the freshest transcript in the same workspace.
    let tracked_gemini: Vec<&AgentSession> = sessions.iter().filter(|s| s.tool == AgentTool::GeminiCli && !s.is_demo_session()).collect();
    let mut claimed_gemini: HashSet<String> = HashSet::new();
    for p in active_processes.iter().filter(|p| p.tool() == Some(AgentTool::GeminiCli)) {
        if let Some(m) = unique_tracked_gemini_session(p, &tracked_gemini, &claimed_gemini) {
            alive.insert(m.id.clone());
            claimed_gemini.insert(m.id.clone());
        }
    }

    // Kimi sessions use UUIDs that cannot be recovered from the process list. As long as any kimi process exists, keep every
    // tracked Kimi session alive.
    if active_processes.iter().any(|p| p.tool() == Some(AgentTool::KimiCli)) {
        for s in sessions.iter().filter(|s| s.tool == AgentTool::KimiCli && !s.is_demo_session()) {
            alive.insert(s.id.clone());
        }
    }
    // ZCode sessions all share one Electron app process: same conservative fallback as Kimi.
    if active_processes.iter().any(|p| p.tool() == Some(AgentTool::Zcode)) {
        for s in sessions.iter().filter(|s| s.tool == AgentTool::Zcode && !s.is_demo_session()) {
            alive.insert(s.id.clone());
        }
    }

    // Grok: prefer TTY / CWD matches when unique; otherwise keep non-ended sessions alive while any Grok process is alive.
    let grok_processes: Vec<&ProcessSnapshot> = active_processes.iter().filter(|p| p.tool() == Some(AgentTool::GrokBuild)).collect();
    let tracked_grok: Vec<&AgentSession> = sessions.iter().filter(|s| s.tool == AgentTool::GrokBuild && !s.is_demo_session() && !s.is_session_ended).collect();
    let mut claimed_grok: HashSet<String> = HashSet::new();
    let mut has_unmatched_grok = false;
    for p in &grok_processes {
        match unique_tracked_session_by_tty_cwd(p, &tracked_grok, &claimed_grok) {
            MatchResult::Matched(id) => {
                alive.insert(id.clone());
                claimed_grok.insert(id);
            }
            MatchResult::Ambiguous => has_unmatched_grok = true,
            MatchResult::RejectedConflict => {}
        }
    }
    if has_unmatched_grok || (!grok_processes.is_empty() && claimed_grok.is_empty()) {
        for s in &tracked_grok {
            if !claimed_grok.contains(&s.id) {
                alive.insert(s.id.clone());
            }
        }
    }

    // Hermes: no unique per-session match is possible; while any Hermes process is alive keep non-ended sessions, except completed
    // ones past the staleness window.
    if active_processes.iter().any(|p| p.tool() == Some(AgentTool::Hermes)) {
        for s in sessions.iter().filter(|s| s.tool == AgentTool::Hermes && !s.is_demo_session() && !s.is_session_ended) {
            if !is_stale(s, HERMES_STALENESS_MS) {
                alive.insert(s.id.clone());
            }
        }
    }

    // Cursor sessions: concrete cursor-agent processes first, then app-level liveness for IDE-only hook sessions.
    let tracked_cursor: Vec<&AgentSession> = sessions.iter().filter(|s| s.tool == AgentTool::Cursor && !s.is_demo_session()).collect();
    let mut claimed_cursor: HashSet<String> = HashSet::new();
    for p in active_processes.iter().filter(|p| p.tool() == Some(AgentTool::Cursor)) {
        if let Some(m) = unique_tracked_cursor_session(p, &tracked_cursor, &claimed_cursor) {
            alive.insert(m.id.clone());
            claimed_cursor.insert(m.id.clone());
        }
    }
    if app.cursor {
        for s in &tracked_cursor {
            if claimed_cursor.contains(&s.id) || s.is_session_ended {
                continue;
            }
            if session_tty(s).is_some() {
                continue;
            }
            if !is_stale(s, CURSOR_STALENESS_MS) {
                alive.insert(s.id.clone());
            }
        }
    }

    // Claude Desktop sessions (TTY-less subprocess ps/lsof never sees): alive while Claude.app runs, completed ones expire.
    if app.claude_desktop {
        for s in sessions.iter().filter(|s| s.tool == AgentTool::ClaudeCode && !s.is_demo_session() && jump_app(s) == Some("Claude.app")) {
            if s.is_session_ended {
                continue;
            }
            if !is_stale(s, CLAUDE_DESKTOP_STALENESS_MS) {
                alive.insert(s.id.clone());
            }
        }
    }
    // Conductor runs Claude Code as a headless, TTY-less subprocess of its own runtime: same treatment.
    if app.conductor {
        for s in sessions.iter().filter(|s| s.tool == AgentTool::ClaudeCode && !s.is_demo_session() && jump_app(s) == Some("Conductor")) {
            if s.is_session_ended {
                continue;
            }
            if !is_stale(s, CONDUCTOR_STALENESS_MS) {
                alive.insert(s.id.clone());
            }
        }
    }

    // Synthetic sessions: always alive if the process exists.
    for s in sessions.iter().filter(|s| is_synthetic_claude_session(s, synthetic_claude_prefix)) {
        alive.insert(s.id.clone());
    }
    alive
}

fn jump_app(s: &AgentSession) -> Option<&str> {
    s.jump_target.as_ref().map(|j| j.terminal_app.as_str())
}

pub fn is_synthetic_claude_session(session: &AgentSession, prefix: &str) -> bool {
    session.tool == AgentTool::ClaudeCode && session.id.starts_with(prefix)
}

// ── synthetic sessions

/// Process identities of Claude processes that a tracked session already represents (`representedClaudeProcessKeys`).
fn represented_claude_process_keys(sessions: &[AgentSession], active: &[&ProcessSnapshot], prefix: &str, session_pids: &SessionPids) -> HashSet<String> {
    let tracked: Vec<&AgentSession> = sessions.iter().filter(|s| s.tool == AgentTool::ClaudeCode && !is_synthetic_claude_session(s, prefix)).collect();
    let mut represented: HashSet<String> = HashSet::new();
    let mut claimed: HashSet<String> = HashSet::new();

    // Vibe Play: the pid the hook reported is the strongest signal
    for p in active {
        let Some(pid) = p.pid else { continue };
        if let Some(m) = tracked.iter().find(|s| !claimed.contains(&s.id) && session_pids.get(&s.id) == Some(&pid)) {
            represented.insert(process_identity_key(p));
            claimed.insert(m.id.clone());
        }
    }
    for p in active {
        let Some(sid) = &p.session_id else { continue };
        if represented.contains(&process_identity_key(p)) {
            continue;
        }
        if let Some(m) = tracked.iter().find(|s| !claimed.contains(&s.id) && session_names_process_id(s, sid)) {
            represented.insert(process_identity_key(p));
            claimed.insert(m.id.clone());
        }
    }
    for p in active {
        let key = process_identity_key(p);
        if represented.contains(&key) {
            continue;
        }
        let Some(tp) = &p.transcript_path else { continue };
        if let Some(m) = tracked.iter().find(|s| !claimed.contains(&s.id) && s.claude_metadata.as_ref().and_then(|c| c.transcript_path.as_ref()) == Some(tp)) {
            represented.insert(key);
            claimed.insert(m.id.clone());
        }
    }
    for p in active {
        let key = process_identity_key(p);
        if represented.contains(&key) {
            continue;
        }
        if let Some(m) = unique_tracked_claude_session(p, &tracked, &claimed) {
            represented.insert(key);
            claimed.insert(m.id.clone());
        }
    }
    represented
}

fn synthetic_claude_session(process: &ProcessSnapshot, prefix: &str, now: Millis) -> AgentSession {
    let working_directory = process.working_directory.clone();
    let workspace = working_directory.as_deref().map(workspace_name).unwrap_or_else(|| "Workspace".to_string());
    let terminal_app = supported_terminal_app(process.terminal_app.as_deref()).unwrap_or("Unknown");
    let identity = process_identity_key(process);

    let mut session = AgentSession::new(
        &format!("{}{}", prefix, identity),
        &format!("Claude \u{b7} {}", workspace),
        AgentTool::ClaudeCode,
        SessionPhase::Completed,
        &format!("Claude session detected from {}.", terminal_app),
        now,
    );
    session.origin = Some(SessionOrigin::Live);
    session.attachment_state = SessionAttachmentState::Attached;
    session.jump_target = Some(JumpTarget {
        working_directory,
        terminal_tty: process.terminal_tty.clone(),
        tmux_target: process.tmux_target.clone(),
        tmux_socket_path: process.tmux_socket_path.clone(),
        ..JumpTarget::new(terminal_app, &workspace, &format!("Claude {}", workspace))
    });
    session.is_process_alive = true;
    session
}

/// The tracked sessions plus a synthetic session for every Claude process no tracked session represents
/// (`mergedWithSyntheticClaudeSessions`). Synthetic sessions of earlier polls are dropped and recreated. Vibe Play: a process whose
/// pid is the one a tracked session's hook reported is that session's.
pub fn merged_with_synthetic_claude_sessions(existing: &[AgentSession], active: &[ProcessSnapshot], prefix: &str, now: Millis, session_pids: &SessionPids) -> Vec<AgentSession> {
    let base: Vec<AgentSession> = existing.iter().filter(|s| !is_synthetic_claude_session(s, prefix)).cloned().collect();
    let claude_processes: Vec<&ProcessSnapshot> = active.iter().filter(|p| p.tool() == Some(AgentTool::ClaudeCode)).collect();
    let tracked: Vec<AgentSession> = base.iter().filter(|s| s.tool == AgentTool::ClaudeCode && !is_synthetic_claude_session(s, prefix)).cloned().collect();
    let represented = represented_claude_process_keys(&tracked, &claude_processes, prefix, session_pids);

    let mut unrepresented: Vec<&&ProcessSnapshot> = claude_processes.iter().filter(|p| !represented.contains(&process_identity_key(p))).collect();
    unrepresented.sort_by_key(|p| process_identity_key(p));
    let synthetic: Vec<AgentSession> = unrepresented.into_iter().map(|p| synthetic_claude_session(p, prefix, now)).collect();
    base.into_iter().chain(synthetic).collect()
}

fn represented_cursor_process_keys(sessions: &[&AgentSession], active: &[&ProcessSnapshot]) -> HashSet<String> {
    let mut represented: HashSet<String> = HashSet::new();
    let mut claimed: HashSet<String> = HashSet::new();
    for p in active {
        let Some(sid) = &p.session_id else { continue };
        if sessions.iter().any(|s| &s.id == sid || s.cursor_metadata.as_ref().and_then(|m| m.conversation_id.as_ref()) == Some(sid)) {
            represented.insert(process_identity_key(p));
        }
    }
    for p in active {
        let key = process_identity_key(p);
        if represented.contains(&key) {
            continue;
        }
        if let Some(m) = unique_tracked_cursor_session(p, sessions, &claimed) {
            represented.insert(key);
            claimed.insert(m.id.clone());
        }
    }
    represented
}

fn cursor_synthetic_session_id(p: &ProcessSnapshot) -> String {
    p.session_id.clone().unwrap_or_else(|| format!("cursor-process:{}", process_identity_key(p)))
}

fn synthetic_cursor_session(p: &ProcessSnapshot, session_id: &str, now: Millis) -> AgentSession {
    let working_directory = p.working_directory.clone();
    let workspace = working_directory.as_deref().map(workspace_name).unwrap_or_else(|| "Workspace".to_string());
    let terminal_app = supported_terminal_app(p.terminal_app.as_deref())
        .map(str::to_string)
        .or_else(|| p.terminal_app.as_deref().map(|t| t.trim().to_string()))
        .unwrap_or_else(|| "Unknown".to_string());

    let mut session = AgentSession::new(
        session_id,
        &format!("Cursor \u{b7} {}", workspace),
        AgentTool::Cursor,
        SessionPhase::Running,
        &format!("Cursor agent detected from {}.", terminal_app),
        now,
    );
    session.origin = Some(SessionOrigin::Live);
    session.attachment_state = SessionAttachmentState::Attached;
    session.jump_target = Some(JumpTarget {
        working_directory: working_directory.clone(),
        terminal_tty: p.terminal_tty.clone(),
        tmux_target: p.tmux_target.clone(),
        tmux_socket_path: p.tmux_socket_path.clone(),
        ..JumpTarget::new(&terminal_app, &workspace, &format!("Cursor {}", id_prefix8(session_id)))
    });
    session.cursor_metadata = Some(CursorSessionMetadata {
        conversation_id: p.session_id.clone(),
        workspace_roots: working_directory.map(|w| vec![w]),
        ..CursorSessionMetadata::default()
    });
    session.is_process_alive = true;
    session
}

/// The tracked sessions plus a synthetic Cursor session for every `cursor-agent` process no tracked session represents.
pub fn merged_with_synthetic_cursor_sessions(existing: &[AgentSession], active: &[ProcessSnapshot], now: Millis) -> Vec<AgentSession> {
    let cursor_processes: Vec<&ProcessSnapshot> = active.iter().filter(|p| p.tool() == Some(AgentTool::Cursor)).collect();
    if cursor_processes.is_empty() {
        return existing.to_vec();
    }
    let tracked: Vec<&AgentSession> = existing.iter().filter(|s| s.tool == AgentTool::Cursor && !s.is_demo_session()).collect();
    let represented = represented_cursor_process_keys(&tracked, &cursor_processes);

    let mut seen: HashSet<String> = existing.iter().map(|s| s.id.clone()).collect();
    let mut unrepresented: Vec<&&ProcessSnapshot> = cursor_processes.iter().filter(|p| !represented.contains(&process_identity_key(p))).collect();
    unrepresented.sort_by_key(|p| process_identity_key(p));
    let mut out = existing.to_vec();
    for p in unrepresented {
        let id = cursor_synthetic_session_id(p);
        if !seen.insert(id.clone()) {
            continue;
        }
        out.push(synthetic_cursor_session(p, &id, now));
    }
    out
}

// ── TTY adoption

/// When a Claude session was matched to a process by cwd but has a nil or mismatched TTY, adopt the process's TTY so that the
/// subsequent terminal attachment resolution can find and promote the session. Returns the updated sessions and whether any changed.
pub fn adopt_process_ttys_for_claude_sessions(sessions: &[AgentSession], active: &[ProcessSnapshot], prefix: &str, now: Millis) -> (Vec<AgentSession>, bool) {
    let claude_processes: Vec<&ProcessSnapshot> = active.iter().filter(|p| p.tool() == Some(AgentTool::ClaudeCode)).collect();
    let mut sessions: Vec<AgentSession> = sessions.to_vec();
    if claude_processes.is_empty() {
        return (sessions, false);
    }
    let mut changed = false;

    for p in &claude_processes {
        let Some(process_tty) = p.terminal_tty.as_deref().filter(|t| !t.is_empty()) else { continue };
        let process_cwd = normalized_path_for_matching(p.working_directory.as_deref());
        let process_tty_norm = normalized_tty_for_matching(Some(process_tty));

        for index in 0..sessions.len() {
            let session = &sessions[index];
            let Some(jump) = &session.jump_target else { continue };
            if session.tool != AgentTool::ClaudeCode
                || is_synthetic_claude_session(session, prefix)
                || normalized_path_for_matching(jump.working_directory.as_deref()) != process_cwd
                || normalized_tty_for_matching(jump.terminal_tty.as_deref()) == process_tty_norm
            {
                continue;
            }
            // Only adopt if no other session already owns this TTY.
            let tty_already_claimed = sessions.iter().any(|o| o.id != session.id && o.tool == AgentTool::ClaudeCode && session_tty(o) == process_tty_norm);
            if tty_already_claimed {
                continue;
            }
            // Only adopt if no other process has the same cwd and already matches this session's TTY.
            let owned_by_other_process = claude_processes
                .iter()
                .any(|o| normalized_tty_for_matching(o.terminal_tty.as_deref()) == session_tty(session) && normalized_path_for_matching(o.working_directory.as_deref()) == process_cwd);
            if owned_by_other_process {
                continue;
            }
            let s = &mut sessions[index];
            if let Some(j) = s.jump_target.as_mut() {
                // the process was matched to the session by its folder: its device is a guess for this session
                let before = j.clone();
                j.terminal_tty = Some(process_tty.to_string());
                j.note_derived_ids(Some(&before), &[]);
            }
            s.attachment_state = SessionAttachmentState::Attached;
            s.updated_at = now;
            changed = true;
            break;
        }
    }
    (sessions, changed)
}

pub fn adopt_process_ttys_for_cursor_sessions(sessions: &[AgentSession], active: &[ProcessSnapshot], now: Millis) -> (Vec<AgentSession>, bool) {
    let cursor_processes: Vec<&ProcessSnapshot> = active.iter().filter(|p| p.tool() == Some(AgentTool::Cursor)).collect();
    let mut sessions: Vec<AgentSession> = sessions.to_vec();
    if cursor_processes.is_empty() {
        return (sessions, false);
    }
    let mut changed = false;

    for p in &cursor_processes {
        let Some(process_session_id) = &p.session_id else { continue };
        let Some(index) = sessions
            .iter()
            .position(|s| s.tool == AgentTool::Cursor && (&s.id == process_session_id || s.cursor_metadata.as_ref().and_then(|m| m.conversation_id.as_ref()) == Some(process_session_id)))
        else {
            continue;
        };
        let session = &sessions[index];
        let existing = session.jump_target.as_ref();
        let working_directory = p.working_directory.clone().or_else(|| existing.and_then(|j| j.working_directory.clone()));
        let workspace = working_directory
            .as_deref()
            .map(workspace_name)
            .or_else(|| existing.map(|j| j.workspace_name.clone()))
            .unwrap_or_else(|| "Workspace".to_string());
        let terminal_app = supported_terminal_app(p.terminal_app.as_deref())
            .map(str::to_string)
            .or_else(|| p.terminal_app.as_deref().map(|t| t.trim().to_string()))
            .or_else(|| existing.map(|j| j.terminal_app.clone()))
            .unwrap_or_else(|| "Unknown".to_string());
        let existing_pane = existing.map(|j| j.pane_title.trim().to_string());
        let pane_title = match existing_pane {
            Some(t) if !t.is_empty() => t,
            _ => format!("Cursor {}", id_prefix8(process_session_id)),
        };
        let mut jump = JumpTarget {
            terminal_app,
            workspace_name: workspace,
            pane_title,
            working_directory,
            terminal_session_id: existing.and_then(|j| j.terminal_session_id.clone()),
            terminal_tty: p.terminal_tty.clone().or_else(|| existing.and_then(|j| j.terminal_tty.clone())),
            tmux_target: p.tmux_target.clone().or_else(|| existing.and_then(|j| j.tmux_target.clone())),
            tmux_socket_path: p.tmux_socket_path.clone().or_else(|| existing.and_then(|j| j.tmux_socket_path.clone())),
            warp_pane_uuid: existing.and_then(|j| j.warp_pane_uuid.clone()),
            codex_thread_id: existing.and_then(|j| j.codex_thread_id.clone()),
            guessed_ids: existing.map(|j| j.guessed_ids.clone()).unwrap_or_default(),
        };
        // the process names the session by its id: its device and tmux pane are the session's
        jump.note_derived_ids(existing, &[crate::session_state::ID_TTY, crate::session_state::ID_TMUX]);
        if Some(&jump) == session.jump_target.as_ref() && session.attachment_state == SessionAttachmentState::Attached && session.is_process_alive {
            continue;
        }
        let s = &mut sessions[index];
        s.jump_target = Some(jump);
        s.attachment_state = SessionAttachmentState::Attached;
        s.is_process_alive = true;
        s.process_not_seen_count = 0;
        s.updated_at = now;
        changed = true;
    }
    (sessions, changed)
}

// ── reconcile

/// What one reconciliation changed (the bridge uses it to decide what to tell its clients and what to save).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReconcileOutcome {
    pub changed: bool,
    /// Ids of the sessions `remove_invisible_sessions` dropped.
    pub removed: Vec<String>,
    /// Ids whose liveness flipped (`mark_process_liveness`).
    pub liveness_changed: BTreeSet<String>,
}

/// The core of `ProcessMonitoringCoordinator.reconcileSessionAttachments`: synthesize sessions for processes nobody represents,
/// adopt process TTYs, recompute liveness, take the freshly resolved jump targets, drop what is no longer visible.
/// `jump_target_updates` are the targets the terminal resolvers found (`TerminalJumpTargetResolver`).
#[allow(clippy::too_many_arguments)]
pub fn reconcile_session_liveness(
    state: &mut SessionState,
    active: &[ProcessSnapshot],
    app: &AppRunning,
    jump_target_updates: &HashMap<String, JumpTarget>,
    synthetic_claude_prefix: &str,
    session_pids: &SessionPids,
    tools_not_scanned: &[AgentTool],
    now: Millis,
) -> ReconcileOutcome {
    let original = state.clone();
    let mut local = state.clone();

    let sanitized = sanitize_cross_tool_ghostty_jump_targets(&local.sessions());
    if sanitized != local.sessions() {
        local = SessionState::new(sanitized);
    }
    let merged_claude = merged_with_synthetic_claude_sessions(&local.sessions(), active, synthetic_claude_prefix, now, session_pids);
    let merged = merged_with_synthetic_cursor_sessions(&merged_claude, active, now);
    if merged != local.sessions() {
        local = SessionState::new(merged);
    }

    let (adopted, changed_claude) = adopt_process_ttys_for_claude_sessions(&local.sessions(), active, synthetic_claude_prefix, now);
    if changed_claude {
        local = SessionState::new(adopted);
    }
    let (adopted, changed_cursor) = adopt_process_ttys_for_cursor_sessions(&local.sessions(), active, now);
    if changed_cursor {
        local = SessionState::new(adopted);
    }

    let alive = session_ids_with_alive_processes(&local, active, app, now, synthetic_claude_prefix, session_pids, tools_not_scanned);
    let liveness_changed = local.mark_process_liveness(&alive, app.codex_app);

    if !jump_target_updates.is_empty() {
        local.reconcile_jump_targets(jump_target_updates);
    }

    let before_ids: BTreeSet<String> = local.sessions_by_id().keys().cloned().collect();
    local.remove_invisible_sessions();
    let after_ids: BTreeSet<String> = local.sessions_by_id().keys().cloned().collect();
    let removed: Vec<String> = before_ids.difference(&after_ids).cloned().collect();

    let changed = local != original;
    if changed {
        *state = local;
    }
    ReconcileOutcome { changed, removed, liveness_changed }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_state::{AgentEvent, CursorSessionMetadata, SessionStarted};

    const NOW: Millis = 1_000_000_000;

    fn snap(tool: AgentTool, id: Option<&str>, cwd: Option<&str>, tty: Option<&str>) -> ProcessSnapshot {
        ProcessSnapshot::new(tool, id, cwd, tty)
    }

    fn tracked(id: &str, tool: AgentTool, cwd: Option<&str>, tty: Option<&str>) -> AgentSession {
        let mut s = AgentSession::new(id, id, tool, SessionPhase::Running, "", NOW - 1_000);
        s.origin = Some(SessionOrigin::Live);
        s.is_hook_managed = true;
        s.jump_target = Some(JumpTarget {
            working_directory: cwd.map(str::to_string),
            terminal_tty: tty.map(str::to_string),
            ..JumpTarget::new("Terminal", "w", "p")
        });
        s
    }

    fn alive(state: &SessionState, procs: &[ProcessSnapshot], app: AppRunning) -> Vec<String> {
        session_ids_with_alive_processes(state, procs, &app, NOW, "claude-process:", &SessionPids::new(), &[]).into_iter().collect()
    }

    #[test]
    fn poll_cadence_matches_open_island() {
        assert_eq!(monitoring_poll_interval(true, true), 2.0);
        assert_eq!(monitoring_poll_interval(false, true), 60.0);
        assert_eq!(monitoring_poll_interval(false, false), 300.0);
        assert_eq!(monitoring_wake_interval(false, true), 2.0);
        assert_eq!(monitoring_wake_interval(true, false), 2.0);
        assert_eq!(monitoring_poll_interval(true, false), 2.0);
        assert_eq!(monitoring_wake_interval(false, false), 2.0);
        assert!(!should_perform_full_monitor_reconcile(10, 100, false, false, false));
        assert!(should_perform_full_monitor_reconcile(10, 100, true, false, false));
        assert!(should_perform_full_monitor_reconcile(10, 100, false, true, false));
        assert!(!should_perform_full_monitor_reconcile(10, 100, false, true, true));
        assert!(should_perform_full_monitor_reconcile(100, 100, false, false, false));
    }

    #[test]
    fn path_and_tty_normalization() {
        assert_eq!(normalized_path_for_matching(Some("  /Users/Me/proj/../Work/  ")).as_deref(), Some("/users/me/work"));
        assert_eq!(normalized_path_for_matching(Some("C:\\Users\\Me\\proj\\")).as_deref(), Some("c:/users/me/proj"));
        assert_eq!(normalized_path_for_matching(Some("/a/./b//c")).as_deref(), Some("/a/b/c"));
        assert_eq!(normalized_path_for_matching(Some("   ")), None);
        assert_eq!(normalized_path_for_matching(None), None);
        assert_eq!(normalized_tty_for_matching(Some("ttys003")).as_deref(), Some("/dev/ttys003"));
        assert_eq!(normalized_tty_for_matching(Some("/dev/ttys003")).as_deref(), Some("/dev/ttys003"));
        assert_eq!(normalized_tty_for_matching(Some(" ")), None);
    }

    #[test]
    fn supported_terminal_names() {
        for (raw, want) in [
            ("ghostty", "Ghostty"),
            ("Apple_Terminal", "Terminal"),
            ("iTerm.app", "iTerm"),
            ("WarpTerminal", "Warp"),
            ("code-insiders", "VS Code Insiders"),
            ("idea", "IntelliJ IDEA"),
            ("rustrover", "RustRover"),
            ("conductor", "Conductor"),
            ("wt", "Windows Terminal"),
        ] {
            assert_eq!(supported_terminal_app(Some(raw)), Some(want), "{}", raw);
        }
        assert_eq!(supported_terminal_app(Some("unknown-thing")), None);
        assert_eq!(supported_terminal_app(None), None);
    }

    #[test]
    fn claude_process_matches_by_id_then_transcript_then_tty_cwd() {
        let mut by_id = tracked("11111111-1111-1111-1111-111111111111", AgentTool::ClaudeCode, Some("/a"), None);
        by_id.claude_metadata = None;
        let mut by_transcript = tracked("t-session", AgentTool::ClaudeCode, Some("/b"), None);
        by_transcript.claude_metadata = Some(crate::session_state::ClaudeSessionMetadata { transcript_path: Some("/t/x.jsonl".into()), ..Default::default() });
        let by_tty = tracked("tty-session", AgentTool::ClaudeCode, Some("/c"), Some("/dev/ttys004"));
        let unmatched = tracked("gone", AgentTool::ClaudeCode, Some("/z"), Some("/dev/ttys099"));
        let state = SessionState::new(vec![by_id, by_transcript, by_tty, unmatched]);

        let mut transcript_proc = snap(AgentTool::ClaudeCode, None, Some("/elsewhere"), None);
        transcript_proc.transcript_path = Some("/t/x.jsonl".into());
        let procs = vec![
            snap(AgentTool::ClaudeCode, Some("11111111-1111-1111-1111-111111111111"), Some("/a"), None),
            transcript_proc,
            snap(AgentTool::ClaudeCode, None, Some("/c"), Some("ttys004")),
        ];
        let got = alive(&state, &procs, AppRunning::default());
        assert_eq!(got, vec!["11111111-1111-1111-1111-111111111111", "t-session", "tty-session"]);
    }

    #[test]
    fn claude_cwd_only_match_skips_sessions_in_another_terminal_and_prefers_the_newest() {
        let mut old = tracked("old", AgentTool::ClaudeCode, Some("/proj"), None);
        old.updated_at = 10;
        let mut new = tracked("new", AgentTool::ClaudeCode, Some("/proj"), None);
        new.updated_at = 20;
        let elsewhere = tracked("elsewhere", AgentTool::ClaudeCode, Some("/proj"), Some("/dev/ttys009"));
        let state = SessionState::new(vec![old, new, elsewhere]);
        let got = alive(&state, &[snap(AgentTool::ClaudeCode, None, Some("/proj"), Some("/dev/ttys001"))], AppRunning::default());
        assert_eq!(got, vec!["new"]);
    }

    #[test]
    fn codex_cli_matches_by_id_and_codex_app_follows_the_app() {
        let cli = tracked("cli-1", AgentTool::Codex, Some("/a"), None);
        let mut app_session = tracked("app-1", AgentTool::Codex, None, None);
        app_session.is_codex_app_session = true;
        app_session.is_hook_managed = false;
        let mut stale_app = tracked("app-stale", AgentTool::Codex, None, None);
        stale_app.is_codex_app_session = true;
        stale_app.phase = SessionPhase::Completed;
        stale_app.updated_at = NOW - CODEX_APP_STALENESS_MS - 1;
        let state = SessionState::new(vec![cli, app_session, stale_app]);
        let procs = vec![snap(AgentTool::Codex, Some("cli-1"), Some("/a"), Some("/dev/ttys001"))];
        assert_eq!(alive(&state, &procs, AppRunning { codex_app: true, ..AppRunning::default() }), vec!["app-1", "cli-1"]);
        assert_eq!(alive(&state, &procs, AppRunning::default()), vec!["cli-1"]);
    }

    #[test]
    fn opencode_matching_falls_back_to_keeping_unclaimed_sessions_alive() {
        let a = tracked("oc-a", AgentTool::OpenCode, Some("/a"), Some("/dev/ttys001"));
        let b = tracked("oc-b", AgentTool::OpenCode, Some("/b"), Some("/dev/ttys002"));
        let state = SessionState::new(vec![a, b]);
        // unique tty match claims a; a second process with no signal is ambiguous -> b is kept alive
        let got = alive(&state, &[snap(AgentTool::OpenCode, None, Some("/a"), Some("/dev/ttys001")), snap(AgentTool::OpenCode, None, None, None)], AppRunning::default());
        assert_eq!(got, vec!["oc-a", "oc-b"]);
        // tty matches but the cwd differs: the tab was reused, nothing is claimed
        let got = alive(&state, &[snap(AgentTool::OpenCode, None, Some("/other"), Some("/dev/ttys001"))], AppRunning::default());
        assert!(got.is_empty());
    }

    #[test]
    fn match_results_distinguish_ambiguous_from_conflict() {
        let a = tracked("a", AgentTool::GrokBuild, Some("/x"), Some("/dev/ttys001"));
        let b = tracked("b", AgentTool::GrokBuild, Some("/x"), Some("/dev/ttys001"));
        let refs = vec![&a, &b];
        let mut claimed = HashSet::new();
        // two sessions on one tty, cwd tells them apart only when it differs
        assert_eq!(unique_tracked_session_by_tty_cwd(&snap(AgentTool::GrokBuild, None, Some("/x"), Some("/dev/ttys001")), &refs, &claimed), MatchResult::Ambiguous);
        claimed.insert("a".to_string());
        assert_eq!(unique_tracked_session_by_tty_cwd(&snap(AgentTool::GrokBuild, None, Some("/x"), Some("/dev/ttys001")), &refs, &claimed), MatchResult::Matched("b".into()));
        assert_eq!(unique_tracked_session_by_tty_cwd(&snap(AgentTool::GrokBuild, None, Some("/y"), Some("/dev/ttys001")), &refs, &claimed), MatchResult::RejectedConflict);
        let all: HashSet<String> = ["a".to_string(), "b".to_string()].into();
        assert_eq!(unique_tracked_session_by_tty_cwd(&snap(AgentTool::GrokBuild, None, None, None), &refs, &all), MatchResult::Ambiguous);
    }

    /// Port of GrokProcessLivenessTests: with no unique match the fallback keeps every non-ended Grok session alive while a Grok
    /// process runs; ended sessions never come back.
    #[test]
    fn grok_process_with_another_terminal_keeps_an_unmatched_session_alive() {
        let state = SessionState::new(vec![tracked("grok-uuid-1", AgentTool::GrokBuild, Some("/tmp/work"), Some("/dev/ttys099"))]);
        // no session id and a different TTY: no unique match
        let procs = vec![snap(AgentTool::GrokBuild, None, Some("/tmp/other"), Some("/dev/ttys001"))];
        assert!(alive(&state, &procs, AppRunning::default()).contains(&"grok-uuid-1".to_string()));
    }

    #[test]
    fn grok_unique_tty_match_claims_the_single_session() {
        let state = SessionState::new(vec![tracked("grok-uuid-tty", AgentTool::GrokBuild, Some("/tmp/work"), Some("/dev/ttys042"))]);
        let procs = vec![snap(AgentTool::GrokBuild, None, Some("/tmp/work"), Some("/dev/ttys042"))];
        assert_eq!(alive(&state, &procs, AppRunning::default()), vec!["grok-uuid-tty"]);
    }

    #[test]
    fn an_ended_grok_session_is_not_kept_alive_by_process_presence() {
        let mut ended = tracked("grok-uuid-ended", AgentTool::GrokBuild, Some("/tmp/work"), Some("/dev/ttys042"));
        ended.phase = SessionPhase::Completed;
        ended.is_session_ended = true;
        let state = SessionState::new(vec![ended]);
        let procs = vec![snap(AgentTool::GrokBuild, None, Some("/tmp/work"), Some("/dev/ttys042"))];
        assert!(!alive(&state, &procs, AppRunning::default()).contains(&"grok-uuid-ended".to_string()));
    }

    #[test]
    fn a_process_names_the_session_its_hook_wrapped_the_id_of() {
        // Vibe Play's hooks name the session `codex-<thread id>` / `claude-code-<first 12 letters and digits>`; the process names the bare UUID
        let codex = tracked("codex-0199abcd-1111-2222-3333-444455556666", AgentTool::Codex, Some("/elsewhere"), None);
        let other_codex = tracked("codex-ffffffff-1111-2222-3333-444455556666", AgentTool::Codex, Some("/other"), None);
        let claude = tracked("claude-code-11111111aaaa", AgentTool::ClaudeCode, Some("/nowhere"), Some("/dev/ttys099"));
        let other_claude = tracked("claude-code-22222222bbbb", AgentTool::ClaudeCode, Some("/nowhere2"), Some("/dev/ttys098"));
        let state = SessionState::new(vec![codex, other_codex, claude, other_claude]);
        let procs = vec![
            snap(AgentTool::Codex, Some("0199ABCD-1111-2222-3333-444455556666"), Some("/a"), Some("/dev/ttys001")),
            snap(AgentTool::ClaudeCode, Some("11111111-aaaa-4bbb-8ccc-dddddddddddd"), Some("/b"), Some("/dev/ttys002")),
        ];
        assert_eq!(alive(&state, &procs, AppRunning::default()), vec!["claude-code-11111111aaaa", "codex-0199abcd-1111-2222-3333-444455556666"]);

        let session = |id: &str, tool| tracked(id, tool, None, None);
        assert!(session_names_process_id(&session("abc", AgentTool::Codex), "abc"));
        assert!(!session_names_process_id(&session("codex-abc", AgentTool::ClaudeCode), "abc"));
        assert!(!session_names_process_id(&session("claude-code-", AgentTool::ClaudeCode), "-"));
        assert!(!session_names_process_id(&session("codex-abc", AgentTool::Codex), "  "));
    }

    #[test]
    fn grok_fallback_keeps_non_ended_sessions_alive() {
        let a = tracked("g-a", AgentTool::GrokBuild, None, None);
        let mut ended = tracked("g-ended", AgentTool::GrokBuild, None, None);
        ended.is_session_ended = true;
        let state = SessionState::new(vec![a, ended]);
        assert_eq!(alive(&state, &[snap(AgentTool::GrokBuild, None, None, None)], AppRunning::default()), vec!["g-a"]);
        assert!(alive(&state, &[], AppRunning::default()).is_empty());
    }

    /// Port of HermesProcessLivenessTests: alive while a Hermes process runs, unless completed and stale.
    #[test]
    fn hermes_sessions_follow_the_process_and_expire_when_stale() {
        let fresh = tracked("h-fresh", AgentTool::Hermes, None, None);
        let mut stale = tracked("h-stale", AgentTool::Hermes, None, None);
        stale.phase = SessionPhase::Completed;
        stale.updated_at = NOW - HERMES_STALENESS_MS - 1;
        let mut ended = tracked("h-ended", AgentTool::Hermes, None, None);
        ended.is_session_ended = true;
        let state = SessionState::new(vec![fresh, stale, ended]);
        assert_eq!(alive(&state, &[snap(AgentTool::Hermes, None, None, None)], AppRunning::default()), vec!["h-fresh"]);
        assert!(alive(&state, &[], AppRunning::default()).is_empty());
    }

    #[test]
    fn kimi_and_zcode_processes_keep_every_session_of_the_tool_alive() {
        let state = SessionState::new(vec![tracked("k1", AgentTool::KimiCli, None, None), tracked("k2", AgentTool::KimiCli, None, None), tracked("z1", AgentTool::Zcode, None, None)]);
        assert_eq!(alive(&state, &[snap(AgentTool::KimiCli, None, None, None)], AppRunning::default()), vec!["k1", "k2"]);
        assert_eq!(alive(&state, &[snap(AgentTool::Zcode, None, None, None)], AppRunning::default()), vec!["z1"]);
    }

    /// Port of OpenCodeDesktopLivenessTests.
    #[test]
    fn open_code_desktop_sessions_follow_the_desktop_app() {
        let mut desktop = tracked("oc-desktop", AgentTool::OpenCode, None, None);
        desktop.jump_target = Some(JumpTarget::new("OpenCode.app", "w", "p"));
        let mut stale = tracked("oc-stale", AgentTool::OpenCode, None, None);
        stale.jump_target = Some(JumpTarget::new("OpenCode.app", "w", "p"));
        stale.phase = SessionPhase::Completed;
        stale.updated_at = NOW - OPEN_CODE_DESKTOP_STALENESS_MS - 1;
        let state = SessionState::new(vec![desktop, stale]);
        assert_eq!(alive(&state, &[], AppRunning { open_code_desktop: true, ..AppRunning::default() }), vec!["oc-desktop"]);
        assert!(alive(&state, &[], AppRunning::default()).is_empty());
    }

    #[test]
    fn claude_desktop_conductor_and_cursor_app_liveness() {
        let mut desktop = tracked("cd", AgentTool::ClaudeCode, None, None);
        desktop.jump_target = Some(JumpTarget::new("Claude.app", "w", "p"));
        let mut conductor = tracked("co", AgentTool::ClaudeCode, None, None);
        conductor.jump_target = Some(JumpTarget::new("Conductor", "w", "p"));
        let cursor_ide = tracked("cu", AgentTool::Cursor, None, None);
        let mut cursor_tty = tracked("cu-tty", AgentTool::Cursor, None, Some("/dev/ttys002"));
        cursor_tty.jump_target.as_mut().unwrap().terminal_tty = Some("/dev/ttys002".into());
        let state = SessionState::new(vec![desktop, conductor, cursor_ide, cursor_tty]);
        assert_eq!(alive(&state, &[], AppRunning { claude_desktop: true, ..AppRunning::default() }), vec!["cd"]);
        assert_eq!(alive(&state, &[], AppRunning { conductor: true, ..AppRunning::default() }), vec!["co"]);
        // a Cursor session with a TTY is a CLI session: the IDE being open does not keep it
        assert_eq!(alive(&state, &[], AppRunning { cursor: true, ..AppRunning::default() }), vec!["cu"]);
    }

    #[test]
    fn gemini_matches_transcript_then_workspace() {
        let mut a = tracked("gem-a", AgentTool::GeminiCli, Some("/w"), None);
        a.gemini_metadata = Some(crate::session_state::GeminiSessionMetadata { transcript_path: Some("/t/a.json".into()), ..Default::default() });
        let b = tracked("gem-b", AgentTool::GeminiCli, Some("/w"), None);
        let state = SessionState::new(vec![a, b]);
        let mut by_transcript = snap(AgentTool::GeminiCli, None, Some("/w"), None);
        by_transcript.transcript_path = Some("/t/a.json".into());
        assert_eq!(alive(&state, &[by_transcript], AppRunning::default()), vec!["gem-a"]);
        // a cwd that no session has matches nothing
        assert!(alive(&state, &[snap(AgentTool::GeminiCli, None, Some("/nope"), None)], AppRunning::default()).is_empty());
    }

    #[test]
    fn hook_pid_and_unscanned_tools_keep_sessions_alive() {
        let state = SessionState::new(vec![tracked("by-pid", AgentTool::ClaudeCode, Some("/p"), None), tracked("blind", AgentTool::GeminiCli, None, None)]);
        let mut pids = SessionPids::new();
        pids.insert("by-pid".to_string(), 77);
        let mut p = snap(AgentTool::ClaudeCode, None, None, None);
        p.pid = Some(77);
        let got: Vec<String> = session_ids_with_alive_processes(&state, &[p.clone()], &AppRunning::default(), NOW, "claude-process:", &pids, &[]).into_iter().collect();
        assert_eq!(got, vec!["by-pid"]);
        let got: Vec<String> =
            session_ids_with_alive_processes(&state, &[p], &AppRunning::default(), NOW, "claude-process:", &pids, &[AgentTool::GeminiCli]).into_iter().collect();
        assert_eq!(got, vec!["blind", "by-pid"]);
    }

    #[test]
    fn synthetic_claude_sessions_cover_unrepresented_processes_only() {
        let known = tracked("11111111-1111-1111-1111-111111111111", AgentTool::ClaudeCode, Some("/a"), Some("/dev/ttys001"));
        let existing = vec![known];
        let mut stranger = snap(AgentTool::ClaudeCode, None, Some("/b"), Some("/dev/ttys002"));
        stranger.terminal_app = Some("ghostty".into());
        let procs = vec![snap(AgentTool::ClaudeCode, Some("11111111-1111-1111-1111-111111111111"), Some("/a"), Some("/dev/ttys001")), stranger.clone()];
        let merged = merged_with_synthetic_claude_sessions(&existing, &procs, "claude-process:", NOW, &SessionPids::new());
        assert_eq!(merged.len(), 2);
        let synthetic = &merged[1];
        assert!(synthetic.id.starts_with("claude-process:"));
        assert_eq!(synthetic.phase, SessionPhase::Completed);
        assert!(synthetic.is_process_alive);
        assert_eq!(synthetic.jump_target.as_ref().unwrap().terminal_app, "Ghostty");
        assert_eq!(synthetic.summary, "Claude session detected from Ghostty.");
        assert_eq!(synthetic.title, "Claude \u{b7} b");
        // the next poll replaces, not accumulates
        let again = merged_with_synthetic_claude_sessions(&merged, &procs, "claude-process:", NOW + 1, &SessionPids::new());
        assert_eq!(again.len(), 2);
        // and when the process is gone the synthetic session goes with it
        let gone = merged_with_synthetic_claude_sessions(&merged, &procs[..1], "claude-process:", NOW + 2, &SessionPids::new());
        assert_eq!(gone.len(), 1);
    }

    #[test]
    fn synthetic_cursor_sessions_use_the_conversation_id() {
        let mut tracked_cursor = tracked("cursor-known", AgentTool::Cursor, None, None);
        tracked_cursor.cursor_metadata = Some(CursorSessionMetadata { conversation_id: Some("conv-1".into()), ..Default::default() });
        let procs = vec![snap(AgentTool::Cursor, Some("conv-1"), Some("/a"), None), snap(AgentTool::Cursor, Some("conv-2"), Some("/b"), Some("/dev/ttys005"))];
        let merged = merged_with_synthetic_cursor_sessions(&[tracked_cursor], &procs, NOW);
        assert_eq!(merged.len(), 2);
        let synth = &merged[1];
        assert_eq!(synth.id, "conv-2");
        assert_eq!(synth.phase, SessionPhase::Running);
        assert_eq!(synth.jump_target.as_ref().unwrap().pane_title, "Cursor conv-2");
        assert_eq!(synth.cursor_metadata.as_ref().unwrap().workspace_roots, Some(vec!["/b".to_string()]));
        // without a conversation id the key is derived from the process identity
        let anon = snap(AgentTool::Cursor, None, Some("/c"), Some("/dev/ttys006"));
        let merged = merged_with_synthetic_cursor_sessions(&[], &[anon], NOW);
        assert_eq!(merged[0].id, "cursor-process:/dev/ttys006|/c");
        assert!(merged_with_synthetic_cursor_sessions(&merged, &[], NOW).len() == 1);
    }

    #[test]
    fn claude_session_adopts_the_process_tty_when_nobody_owns_it() {
        let session = tracked("c1", AgentTool::ClaudeCode, Some("/proj"), Some("/dev/ttys001"));
        let procs = vec![snap(AgentTool::ClaudeCode, None, Some("/proj"), Some("/dev/ttys007"))];
        let (out, changed) = adopt_process_ttys_for_claude_sessions(&[session.clone()], &procs, "claude-process:", NOW);
        assert!(changed);
        assert_eq!(out[0].jump_target.as_ref().unwrap().terminal_tty.as_deref(), Some("/dev/ttys007"));
        assert_eq!(out[0].attachment_state, SessionAttachmentState::Attached);
        // another session already owns that tty: nothing changes
        let owner = tracked("c2", AgentTool::ClaudeCode, Some("/other"), Some("/dev/ttys007"));
        let (_, changed) = adopt_process_ttys_for_claude_sessions(&[session.clone(), owner], &procs, "claude-process:", NOW);
        assert!(!changed);
        // another process already sits on the session's own tty in the same cwd: it is not ours to take
        let procs2 = vec![procs[0].clone(), snap(AgentTool::ClaudeCode, None, Some("/proj"), Some("/dev/ttys001"))];
        let (_, changed) = adopt_process_ttys_for_claude_sessions(&[session], &procs2, "claude-process:", NOW);
        assert!(!changed);
    }

    #[test]
    fn cursor_session_adopts_process_terminal_details() {
        let mut s = tracked("cursor-1", AgentTool::Cursor, None, None);
        s.jump_target = Some(JumpTarget::new("Unknown", "w", " "));
        let mut p = snap(AgentTool::Cursor, Some("cursor-1"), Some("/proj"), Some("/dev/ttys003"));
        p.terminal_app = Some("zed".into());
        let (out, changed) = adopt_process_ttys_for_cursor_sessions(&[s], &[p.clone()], NOW);
        assert!(changed);
        let jump = out[0].jump_target.as_ref().unwrap();
        assert_eq!(jump.terminal_app, "Zed");
        assert_eq!(jump.pane_title, "Cursor cursor-1");
        assert_eq!(jump.working_directory.as_deref(), Some("/proj"));
        assert_eq!(jump.terminal_tty.as_deref(), Some("/dev/ttys003"));
        assert!(out[0].is_process_alive);
        // a second pass changes nothing
        let (_, again) = adopt_process_ttys_for_cursor_sessions(&out, &[p], NOW + 1);
        assert!(!again);
    }

    #[test]
    fn ghostty_pane_titles_of_another_tool_are_sanitized() {
        let mut s = AgentSession::new("019e9716-aaaa", "t", AgentTool::ClaudeCode, SessionPhase::Running, "", 1);
        s.jump_target = Some(JumpTarget { terminal_session_id: Some("pane-1".into()), ..JumpTarget::new("Ghostty", "w", "Codex 12345678") });
        let out = sanitize_cross_tool_ghostty_jump_targets(&[s.clone()]);
        let jump = out[0].jump_target.as_ref().unwrap();
        assert_eq!(jump.terminal_session_id, None);
        assert_eq!(jump.pane_title, "Claude 019e9716");
        // own tool title and non-Ghostty terminals stay untouched
        s.jump_target = Some(JumpTarget { terminal_session_id: Some("pane-1".into()), ..JumpTarget::new("Ghostty", "w", "Claude 1") });
        assert_eq!(sanitize_cross_tool_ghostty_jump_targets(&[s.clone()])[0], s);
        s.jump_target = Some(JumpTarget { terminal_session_id: Some("x".into()), ..JumpTarget::new("Terminal", "w", "Codex 1") });
        assert_eq!(sanitize_cross_tool_ghostty_jump_targets(&[s.clone()])[0], s);
    }

    #[test]
    fn live_attachment_keys() {
        let mut s = AgentSession::new("Sess-1", "t", AgentTool::Codex, SessionPhase::Running, "", 1);
        assert_eq!(live_attachment_key(&s), None);
        s.jump_target = Some(JumpTarget { codex_thread_id: Some(" THREAD ".into()), ..JumpTarget::new("Codex.app", "w", "p") });
        assert_eq!(live_attachment_key(&s).as_deref(), Some("codex.app:thread:thread"));
        s.jump_target = Some(JumpTarget { terminal_session_id: Some("ABC".into()), ..JumpTarget::new("ghostty", "w", "p") });
        assert_eq!(live_attachment_key(&s).as_deref(), Some("ghostty:session:abc"));
        s.jump_target = Some(JumpTarget { terminal_tty: Some("ttys001".into()), ..JumpTarget::new("Terminal", "w", "p") });
        assert_eq!(live_attachment_key(&s).as_deref(), Some("terminal:tty:/dev/ttys001"));
        s.jump_target = Some(JumpTarget { working_directory: Some("/A/B".into()), ..JumpTarget::new("Terminal", "w", "Title") });
        assert_eq!(live_attachment_key(&s).as_deref(), Some("terminal:cwd:/a/b:title:title"));
        s.jump_target = Some(JumpTarget { working_directory: Some("/A/B".into()), ..JumpTarget::new("Terminal", "w", " ") });
        assert_eq!(live_attachment_key(&s).as_deref(), Some("terminal:cwd:/a/b"));
        s.jump_target = Some(JumpTarget::new(" ", "w", "p"));
        assert_eq!(live_attachment_key(&s), None);
    }

    /// Two quick polls in a row end a hook-managed session whose process is gone, and the reconcile reports its removal.
    #[test]
    fn reconcile_removes_a_session_two_polls_after_its_process_exits() {
        let mut state = SessionState::default();
        let mut start = SessionStarted::new("c1", "Claude", AgentTool::ClaudeCode, "Working", NOW);
        start.origin = Some(SessionOrigin::Live);
        start.jump_target = Some(JumpTarget { working_directory: Some("/proj".into()), ..JumpTarget::new("Terminal", "proj", "Claude") });
        state.apply(&AgentEvent::SessionStarted(start));
        let live = vec![snap(AgentTool::ClaudeCode, None, Some("/proj"), None)];
        let none = HashMap::new();
        let pids = SessionPids::new();

        let o = reconcile_session_liveness(&mut state, &live, &AppRunning::default(), &none, "claude-process:", &pids, &[], NOW);
        assert!(o.removed.is_empty());
        let o = reconcile_session_liveness(&mut state, &[], &AppRunning::default(), &none, "claude-process:", &pids, &[], NOW + 3_000);
        assert!(o.removed.is_empty(), "one missed poll is debounced");
        let o = reconcile_session_liveness(&mut state, &[], &AppRunning::default(), &none, "claude-process:", &pids, &[], NOW + 6_000);
        assert_eq!(o.removed, vec!["c1"]);
        assert!(o.changed && state.is_empty());
    }

    #[test]
    fn reconcile_synthesizes_a_session_for_a_stranger_process_and_drops_it_with_the_process() {
        let mut state = SessionState::default();
        let procs = vec![snap(AgentTool::ClaudeCode, None, Some("/proj"), Some("/dev/ttys010"))];
        let none = HashMap::new();
        let pids = SessionPids::new();
        let o = reconcile_session_liveness(&mut state, &procs, &AppRunning::default(), &none, "claude-process:", &pids, &[], NOW);
        assert!(o.changed);
        assert_eq!(state.len(), 1);
        assert_eq!(state.live_session_count(), 1);
        // the process is gone: the synthetic session is not recreated; the earlier one ages out after two polls
        reconcile_session_liveness(&mut state, &[], &AppRunning::default(), &none, "claude-process:", &pids, &[], NOW + 3_000);
        let o = reconcile_session_liveness(&mut state, &[], &AppRunning::default(), &none, "claude-process:", &pids, &[], NOW + 6_000);
        assert!(state.is_empty(), "{:?}", o);
    }

    #[test]
    fn reconcile_pid_and_unscanned_tool_signals() {
        let mut state = SessionState::default();
        let mut by_pid = SessionStarted::new("by-pid", "t", AgentTool::ClaudeCode, "", NOW);
        by_pid.origin = Some(SessionOrigin::Live);
        let mut blind = SessionStarted::new("blind", "t", AgentTool::GeminiCli, "", NOW);
        blind.origin = Some(SessionOrigin::Live);
        state.apply(&AgentEvent::SessionStarted(by_pid));
        state.apply(&AgentEvent::SessionStarted(blind));
        let mut pids = SessionPids::new();
        pids.insert("by-pid".to_string(), 4242);
        let mut p = snap(AgentTool::ClaudeCode, None, None, None);
        p.pid = Some(4242);
        let none = HashMap::new();
        for i in 0..4 {
            reconcile_session_liveness(&mut state, std::slice::from_ref(&p), &AppRunning::default(), &none, "claude-process:", &pids, &[AgentTool::GeminiCli], NOW + i * 3_000);
        }
        assert!(state.get("by-pid").is_some() && state.get("blind").is_some());
        // without the scanner's blind spot the Gemini session is gone after two polls
        for i in 4..6 {
            reconcile_session_liveness(&mut state, std::slice::from_ref(&p), &AppRunning::default(), &none, "claude-process:", &pids, &[], NOW + i * 3_000);
        }
        assert!(state.get("blind").is_none() && state.get("by-pid").is_some());
    }
}
