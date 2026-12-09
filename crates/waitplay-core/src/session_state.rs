// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The session model of Open Island: `AgentSession`, `SessionState` (a pure reducer over `AgentEvent`s) and the types they carry
//! (`SessionPhase`, `JumpTarget`, permission requests, question prompts, per-tool metadata).
//!
//! Ported function by function from `AgentSession.swift`, `AgentEvent.swift` and `SessionState.swift`; the semantics are the same:
//!
//! * a session IS a running agent process in a terminal. Hooks create and enrich sessions, process discovery (see
//!   `process_monitoring`) decides whether they are still alive: [`SessionState::mark_process_liveness`] ends a hook-managed
//!   session after two consecutive polls without its process, [`SessionState::remove_invisible_sessions`] drops what
//!   [`AgentSession::is_visible_in_island`] hides;
//! * an actionable phase (approval / question) is never overwritten by a plain "running" update while its request is open;
//! * Pi / Oh My Pi own their liveness through extension heartbeats (`expire_stale_pi_heartbeats`);
//! * Codex.app sessions use app-level liveness instead of process matching.
//!
//! Dates are milliseconds since the Unix epoch (`i64`), like everywhere else in Vibe Play. The wire (JSON) names are the Swift
//! `Codable` names so records written by one implementation read in the other.
//!
//! Vibe Play's own wire protocol (`protocol::AgentEvent`, `AgentSessionInfo`) is untouched: `waitplay-bridge` keeps a
//! `SessionState` next to its state machines and feeds it from the same hook events (see `waitplay-bridge/src/liveness.rs`).

use crate::claude::{PermissionUpdate, Subagent, Task};
use crate::AgentType;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Milliseconds since the Unix epoch (Swift `Date`).
pub type Millis = i64;

/// A session whose process was not seen this many polls in a row is gone (about six seconds at the three second poll of Open Island).
pub const PROCESS_NOT_SEEN_LIMIT: i32 = 2;

// ── AgentTool

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum AgentTool {
    #[serde(rename = "claudeCode")]
    ClaudeCode,
    #[serde(rename = "codex")]
    Codex,
    #[serde(rename = "geminiCLI")]
    GeminiCli,
    #[serde(rename = "openCode")]
    OpenCode,
    #[serde(rename = "qoder")]
    Qoder,
    #[serde(rename = "qwenCode")]
    QwenCode,
    #[serde(rename = "factory")]
    Factory,
    #[serde(rename = "codebuddy")]
    Codebuddy,
    #[serde(rename = "cursor")]
    Cursor,
    #[serde(rename = "kimiCLI")]
    KimiCli,
    #[serde(rename = "grokBuild")]
    GrokBuild,
    #[serde(rename = "pi")]
    Pi,
    #[serde(rename = "ohMyPi")]
    OhMyPi,
    #[serde(rename = "zcode")]
    Zcode,
    #[serde(rename = "hermes")]
    Hermes,
}

impl AgentTool {
    pub const ALL: [AgentTool; 15] = [
        AgentTool::ClaudeCode,
        AgentTool::Codex,
        AgentTool::GeminiCli,
        AgentTool::OpenCode,
        AgentTool::Qoder,
        AgentTool::QwenCode,
        AgentTool::Factory,
        AgentTool::Codebuddy,
        AgentTool::Cursor,
        AgentTool::KimiCli,
        AgentTool::GrokBuild,
        AgentTool::Pi,
        AgentTool::OhMyPi,
        AgentTool::Zcode,
        AgentTool::Hermes,
    ];

    /// The Swift raw value (`claudeCode`, `geminiCLI`, ...).
    pub fn raw_value(self) -> &'static str {
        match self {
            AgentTool::ClaudeCode => "claudeCode",
            AgentTool::Codex => "codex",
            AgentTool::GeminiCli => "geminiCLI",
            AgentTool::OpenCode => "openCode",
            AgentTool::Qoder => "qoder",
            AgentTool::QwenCode => "qwenCode",
            AgentTool::Factory => "factory",
            AgentTool::Codebuddy => "codebuddy",
            AgentTool::Cursor => "cursor",
            AgentTool::KimiCli => "kimiCLI",
            AgentTool::GrokBuild => "grokBuild",
            AgentTool::Pi => "pi",
            AgentTool::OhMyPi => "ohMyPi",
            AgentTool::Zcode => "zcode",
            AgentTool::Hermes => "hermes",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            AgentTool::ClaudeCode => "Claude Code",
            AgentTool::Codex => "Codex",
            AgentTool::GeminiCli => "Gemini CLI",
            AgentTool::OpenCode => "OpenCode",
            AgentTool::Qoder => "Qoder",
            AgentTool::QwenCode => "Qwen Code",
            AgentTool::Factory => "Factory",
            AgentTool::Codebuddy => "CodeBuddy",
            AgentTool::Cursor => "Cursor",
            AgentTool::KimiCli => "Kimi CLI",
            AgentTool::GrokBuild => "Grok",
            AgentTool::Pi => "Pi",
            AgentTool::OhMyPi => "Oh My Pi",
            AgentTool::Zcode => "ZCode",
            AgentTool::Hermes => "Hermes",
        }
    }

    pub fn short_name(self) -> &'static str {
        match self {
            AgentTool::ClaudeCode => "CLAUDE",
            AgentTool::Codex => "CODEX",
            AgentTool::GeminiCli => "GEMINI",
            AgentTool::OpenCode => "OPENCODE",
            AgentTool::Qoder => "QODER",
            AgentTool::QwenCode => "QWEN",
            AgentTool::Factory => "FACTORY",
            AgentTool::Codebuddy => "CODEBUDDY",
            AgentTool::Cursor => "CURSOR",
            AgentTool::KimiCli => "KIMI",
            AgentTool::GrokBuild => "GROK",
            AgentTool::Pi => "PI",
            AgentTool::OhMyPi => "OMP",
            AgentTool::Zcode => "ZCODE",
            AgentTool::Hermes => "HERMES",
        }
    }

    pub fn is_claude_code_fork(self) -> bool {
        matches!(
            self,
            AgentTool::ClaudeCode | AgentTool::Qoder | AgentTool::QwenCode | AgentTool::Factory | AgentTool::Codebuddy | AgentTool::KimiCli
        )
    }

    /// Per-tool brand color used wherever an agent is tagged by color.
    pub fn brand_color_hex(self) -> &'static str {
        match self {
            AgentTool::ClaudeCode => "#d97742",
            AgentTool::Codex => "#4aa3df",
            AgentTool::Cursor => "#7a5cff",
            AgentTool::GeminiCli => "#42e86b",
            AgentTool::OpenCode => "#ffb547",
            AgentTool::Qoder => "#ff6b9f",
            AgentTool::QwenCode => "#c084fc",
            AgentTool::Factory => "#6e9fff",
            AgentTool::Codebuddy => "#fca5a5",
            AgentTool::KimiCli => "#fde047",
            AgentTool::GrokBuild => "#22d3ee",
            AgentTool::Pi => "#a3e635",
            AgentTool::OhMyPi => "#f472b6",
            AgentTool::Zcode => "#2dd4bf",
            AgentTool::Hermes => "#38bdf8",
        }
    }

    /// Pi and Oh My Pi: their extension heartbeat owns liveness.
    pub fn is_pi_family(self) -> bool {
        matches!(self, AgentTool::Pi | AgentTool::OhMyPi)
    }

    /// The Open Island tool of a Vibe Play agent; `None` for the agents Open Island has no tool for (Cline, Antigravity).
    pub fn from_agent_type(agent: AgentType) -> Option<AgentTool> {
        Some(match agent {
            AgentType::ClaudeCode => AgentTool::ClaudeCode,
            AgentType::Codex => AgentTool::Codex,
            AgentType::Omp => AgentTool::OhMyPi,
            AgentType::Opencode => AgentTool::OpenCode,
            AgentType::Cursor => AgentTool::Cursor,
            AgentType::Gemini => AgentTool::GeminiCli,
            AgentType::Qwen => AgentTool::QwenCode,
            AgentType::Kimi => AgentTool::KimiCli,
            AgentType::Grok => AgentTool::GrokBuild,
            AgentType::Hermes => AgentTool::Hermes,
            AgentType::Factory => AgentTool::Factory,
            AgentType::Codebuddy => AgentTool::Codebuddy,
            AgentType::Zcode => AgentTool::Zcode,
            AgentType::Pi => AgentTool::Pi,
            AgentType::Qoder => AgentTool::Qoder,
            AgentType::Cline | AgentType::Antigravity => return None,
        })
    }

    /// The Vibe Play agent of an Open Island tool.
    pub fn to_agent_type(self) -> Option<AgentType> {
        Some(match self {
            AgentTool::ClaudeCode => AgentType::ClaudeCode,
            AgentTool::Codex => AgentType::Codex,
            AgentTool::OhMyPi => AgentType::Omp,
            AgentTool::OpenCode => AgentType::Opencode,
            AgentTool::Cursor => AgentType::Cursor,
            AgentTool::GeminiCli => AgentType::Gemini,
            AgentTool::QwenCode => AgentType::Qwen,
            AgentTool::KimiCli => AgentType::Kimi,
            AgentTool::GrokBuild => AgentType::Grok,
            AgentTool::Hermes => AgentType::Hermes,
            AgentTool::Factory => AgentType::Factory,
            AgentTool::Codebuddy => AgentType::Codebuddy,
            AgentTool::Zcode => AgentType::Zcode,
            AgentTool::Pi => AgentType::Pi,
            AgentTool::Qoder => AgentType::Qoder,
        })
    }
}

// ── origin / attachment / phase

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum SessionOrigin {
    Live,
    Demo,
}

/// Kept for the persisted records and the terminal attachment probes; visibility no longer depends on it
/// (see `docs/session-state-refactor.md`: process liveness is the source of truth).
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub enum SessionAttachmentState {
    Attached,
    #[default]
    Stale,
    Detached,
}

impl SessionAttachmentState {
    pub fn is_live(self) -> bool {
        self == SessionAttachmentState::Attached
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[serde(rename_all = "camelCase")]
pub enum SessionPhase {
    Running,
    WaitingForApproval,
    WaitingForAnswer,
    Completed,
}

impl SessionPhase {
    pub const ALL: [SessionPhase; 4] =
        [SessionPhase::Running, SessionPhase::WaitingForApproval, SessionPhase::WaitingForAnswer, SessionPhase::Completed];

    pub fn display_name(self) -> &'static str {
        match self {
            SessionPhase::Running => "Running",
            SessionPhase::WaitingForApproval => "Needs approval",
            SessionPhase::WaitingForAnswer => "Needs answer",
            SessionPhase::Completed => "Completed",
        }
    }

    pub fn requires_attention(self) -> bool {
        matches!(self, SessionPhase::WaitingForApproval | SessionPhase::WaitingForAnswer)
    }
}

// ── JumpTarget

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct JumpTarget {
    pub terminal_app: String,
    pub workspace_name: String,
    pub pane_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "terminalSessionID")]
    pub terminal_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "terminalTTY")]
    pub terminal_tty: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_socket_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "warpPaneUUID")]
    pub warp_pane_uuid: Option<String>,
    /// Codex.app thread/conversation ID. When set and `terminal_app` is `"Codex.app"`, the jump uses the `codex://threads/<id>`
    /// URL scheme to open the conversation directly rather than just activating the app.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "codexThreadID")]
    pub codex_thread_id: Option<String>,
    /// The identifiers above (`ID_SESSION`, `ID_TTY`, `ID_TMUX`) that were derived by matching working directories or window titles
    /// rather than reported by the agent's hook or matched exactly (the same terminal device, the same terminal session id). Such an
    /// identifier is good enough to bring a window forward, never to type into one: any program can set a window title, and two
    /// terminals may share a folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guessed_ids: Vec<String>,
}

/// The names of the identifiers of a [`JumpTarget`] that `guessed_ids` can list.
pub const ID_SESSION: &str = "terminalSessionID";
pub const ID_TTY: &str = "terminalTTY";
pub const ID_TMUX: &str = "tmuxTarget";

impl JumpTarget {
    pub fn new(terminal_app: &str, workspace_name: &str, pane_title: &str) -> JumpTarget {
        JumpTarget {
            terminal_app: terminal_app.to_string(),
            workspace_name: workspace_name.to_string(),
            pane_title: pane_title.to_string(),
            ..JumpTarget::default()
        }
    }

    fn id(&self, field: &str) -> Option<&str> {
        let v = match field {
            ID_SESSION => &self.terminal_session_id,
            ID_TTY => &self.terminal_tty,
            _ => &self.tmux_target,
        };
        v.as_deref().map(str::trim).filter(|v| !v.is_empty())
    }

    /// Whether the identifier `field` (`ID_SESSION`, `ID_TTY`, `ID_TMUX`) was guessed.
    pub fn is_guessed(&self, field: &str) -> bool {
        self.guessed_ids.iter().any(|g| g == field)
    }

    /// Records how the identifiers that differ from `previous` (the target this one was corrected from; `None`: made from nothing)
    /// were found: those named in `exact` come from an exact match, every other changed one is a guess. An identifier that did not
    /// change keeps what is known about it.
    pub fn note_derived_ids(&mut self, previous: Option<&JumpTarget>, exact: &[&str]) {
        for field in [ID_SESSION, ID_TTY, ID_TMUX] {
            let now = self.id(field).map(str::to_string);
            if now.as_deref() == previous.and_then(|p| p.id(field)) {
                continue;
            }
            self.guessed_ids.retain(|g| g != field);
            if now.is_some() && !exact.contains(&field) {
                self.guessed_ids.push(field.to_string());
            }
        }
    }

    /// Whether `field` of `previous` can stand for an exact match: it is there and was not guessed.
    pub fn has_exact(&self, field: &str, value: &str) -> bool {
        !value.is_empty() && !self.is_guessed(field) && self.id(field) == Some(value)
    }

    /// This target without the guessed identifiers (and the tmux socket that belongs to a guessed tmux pane): what typing may use.
    pub fn exact_only(&self) -> JumpTarget {
        let mut t = self.clone();
        if self.is_guessed(ID_SESSION) {
            t.terminal_session_id = None;
        }
        if self.is_guessed(ID_TTY) {
            t.terminal_tty = None;
        }
        if self.is_guessed(ID_TMUX) {
            t.tmux_target = None;
            t.tmux_socket_path = None;
        }
        t.guessed_ids.clear();
        t
    }
}

#[cfg(test)]
mod jump_target_id_tests {
    use super::*;

    fn with_ids(session: Option<&str>, tty: Option<&str>) -> JumpTarget {
        JumpTarget { terminal_session_id: session.map(Into::into), terminal_tty: tty.map(Into::into), ..JumpTarget::new("Ghostty", "p", "") }
    }

    #[test]
    fn a_changed_identifier_is_a_guess_unless_an_exact_match_found_it() {
        let before = with_ids(None, Some("ttys001"));
        let mut t = with_ids(Some("T-9"), Some("ttys002"));
        t.note_derived_ids(Some(&before), &[ID_TTY]);
        assert!(t.is_guessed(ID_SESSION));
        assert!(!t.is_guessed(ID_TTY), "found by an exact match");
        // a target made from nothing guesses everything it has
        let mut fresh = with_ids(Some("T-1"), None);
        fresh.note_derived_ids(None, &[]);
        assert_eq!(fresh.guessed_ids, [ID_SESSION]);
    }

    #[test]
    fn an_unchanged_identifier_keeps_its_mark_and_an_exact_replacement_clears_it() {
        let mut guessed = with_ids(Some("T-9"), None);
        guessed.note_derived_ids(None, &[]);
        let mut again = guessed.clone();
        again.terminal_app = "Ghostty".into();
        again.note_derived_ids(Some(&guessed), &[]);
        assert!(again.is_guessed(ID_SESSION), "the same value is still the same guess");
        let mut exact = guessed.clone();
        exact.terminal_session_id = Some("T-2".into());
        exact.note_derived_ids(Some(&guessed), &[ID_SESSION]);
        assert!(!exact.is_guessed(ID_SESSION));
        assert!(exact.has_exact(ID_SESSION, "T-2") && !again.has_exact(ID_SESSION, "T-9"));
    }

    #[test]
    fn typing_gets_the_target_without_its_guesses() {
        let mut t = JumpTarget { tmux_target: Some("w:1.0".into()), tmux_socket_path: Some("/tmp/s".into()), ..with_ids(Some("T-9"), Some("ttys003")) };
        t.guessed_ids = vec![ID_SESSION.into(), ID_TMUX.into()];
        let e = t.exact_only();
        assert_eq!((e.terminal_session_id, e.tmux_target, e.tmux_socket_path), (None, None, None));
        assert_eq!(e.terminal_tty.as_deref(), Some("ttys003"));
        assert!(e.guessed_ids.is_empty());
    }
}

// ── permission / question types

#[derive(Clone, Debug, PartialEq)]
pub struct PermissionRequest {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub affected_path: String,
    pub primary_action_title: String,
    pub secondary_action_title: String,
    pub tool_name: Option<String>,
    pub tool_use_id: Option<String>,
    pub suggested_updates: Vec<PermissionUpdate>,
    pub requires_terminal_approval: bool,
}

/// A process-unique id (Swift `UUID()`); no randomness needed, only uniqueness inside the process.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, AtomicOrdering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    format!("{:016x}-{:08x}-{:04x}", t, std::process::id(), n & 0xffff)
}

impl PermissionRequest {
    pub fn new(title: &str, summary: &str, affected_path: &str) -> PermissionRequest {
        PermissionRequest {
            id: new_id(),
            title: title.to_string(),
            summary: summary.to_string(),
            affected_path: affected_path.to_string(),
            primary_action_title: "Allow".to_string(),
            secondary_action_title: "Deny".to_string(),
            tool_name: None,
            tool_use_id: None,
            suggested_updates: Vec::new(),
            requires_terminal_approval: false,
        }
    }
}

/// A single selectable option within a structured question prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    pub description: String,
    /// When true, the submitted answer is the user's typed text, not the label.
    pub allows_freeform: bool,
}

impl QuestionOption {
    pub fn new(label: &str) -> QuestionOption {
        QuestionOption { id: new_id(), label: label.to_string(), description: String::new(), allows_freeform: false }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuestionPromptItem {
    pub question: String,
    pub header: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuestionPrompt {
    pub id: String,
    pub title: String,
    pub options: Vec<String>,
    pub questions: Vec<QuestionPromptItem>,
}

impl QuestionPrompt {
    /// `QuestionPrompt(title:options:questions:)`.
    pub fn with_options(title: &str, options: &[&str]) -> QuestionPrompt {
        QuestionPrompt { id: new_id(), title: title.to_string(), options: options.iter().map(|s| s.to_string()).collect(), questions: Vec::new() }
    }

    /// `QuestionPrompt(title:questions:)`: the options are the labels of the first question.
    pub fn with_questions(title: &str, questions: Vec<QuestionPromptItem>) -> QuestionPrompt {
        let options = questions.first().map(|q| q.options.iter().map(|o| o.label.clone()).collect()).unwrap_or_default();
        QuestionPrompt { id: new_id(), title: title.to_string(), options, questions }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct QuestionAnswerAnnotation {
    pub preview: Option<String>,
    pub notes: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct QuestionPromptResponse {
    pub raw_answer: Option<String>,
    pub answers: BTreeMap<String, String>,
    pub annotations: BTreeMap<String, QuestionAnswerAnnotation>,
}

impl QuestionPromptResponse {
    pub fn answer(text: &str) -> QuestionPromptResponse {
        QuestionPromptResponse { raw_answer: Some(text.to_string()), ..QuestionPromptResponse::default() }
    }

    pub fn display_summary(&self) -> String {
        if let Some(raw) = self.raw_answer.as_deref().filter(|r| !r.is_empty()) {
            return raw.to_string();
        }
        // BTreeMap iterates in key order, like `answers.keys.sorted()`
        self.answers
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| format!("{}: {}", k, v))
            .collect::<Vec<_>>()
            .join(" \u{b7} ")
    }
}

/// User-facing approval action shown in the island notification card.
#[derive(Clone, Debug, PartialEq)]
pub enum ApprovalAction {
    Deny,
    AllowOnce,
    AllowWithUpdates(Vec<PermissionUpdate>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PermissionResolution {
    AllowOnce { updated_input: Option<Value>, updated_permissions: Vec<PermissionUpdate> },
    Deny { message: Option<String>, interrupt: bool },
}

impl PermissionResolution {
    pub fn allow_once() -> PermissionResolution {
        PermissionResolution::AllowOnce { updated_input: None, updated_permissions: Vec::new() }
    }

    pub fn deny() -> PermissionResolution {
        PermissionResolution::Deny { message: None, interrupt: false }
    }

    pub fn is_approved(&self) -> bool {
        matches!(self, PermissionResolution::AllowOnce { .. })
    }
}

// ── per-tool metadata

macro_rules! opt_all_none {
    ($self:ident, $($f:ident),+) => { true $(&& $self.$f.is_none())+ };
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_command_preview: Option<String>,
}

impl CodexSessionMetadata {
    pub fn is_empty(&self) -> bool {
        opt_all_none!(self, transcript_path, initial_user_prompt, last_user_prompt, last_assistant_message, current_tool, current_command_preview)
    }

    /// `sanitizedPrompts`: both prompts reduced to what the user typed; a prompt that is only injected context is dropped.
    pub fn sanitized_prompts(&self) -> CodexSessionMetadata {
        let mut metadata = self.clone();
        metadata.initial_user_prompt = self.initial_user_prompt.as_deref().and_then(crate::codex_prompt::user_visible_prompt_segment);
        metadata.last_user_prompt = self.last_user_prompt.as_deref().and_then(crate::codex_prompt::user_visible_prompt_segment);
        metadata
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSessionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool_input_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "agentID")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_subagents: Vec<Subagent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_tasks: Vec<Task>,
}

impl ClaudeSessionMetadata {
    pub fn is_empty(&self) -> bool {
        opt_all_none!(
            self,
            transcript_path,
            initial_user_prompt,
            last_user_prompt,
            last_assistant_message,
            current_tool,
            current_tool_input_preview,
            model,
            startup_source,
            permission_mode,
            agent_id,
            agent_type,
            worktree_branch
        ) && self.active_subagents.is_empty()
            && self.active_tasks.is_empty()
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct GeminiSessionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_message_body: Option<String>,
}

impl GeminiSessionMetadata {
    pub fn is_empty(&self) -> bool {
        opt_all_none!(self, transcript_path, initial_user_prompt, last_user_prompt, last_assistant_message, last_assistant_message_body)
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeSessionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool_input_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl OpenCodeSessionMetadata {
    pub fn is_empty(&self) -> bool {
        opt_all_none!(self, initial_user_prompt, last_user_prompt, last_assistant_message, current_tool, current_tool_input_preview, model)
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct CursorSessionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_roots: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool_input_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_command_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
}

impl CursorSessionMetadata {
    pub fn is_empty(&self) -> bool {
        opt_all_none!(
            self,
            conversation_id,
            generation_id,
            workspace_roots,
            initial_user_prompt,
            last_user_prompt,
            last_assistant_message,
            current_tool,
            current_tool_input_preview,
            current_command_preview,
            model,
            transcript_path
        )
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct PiSessionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool_input_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
}

impl PiSessionMetadata {
    pub fn is_empty(&self) -> bool {
        opt_all_none!(self, initial_user_prompt, last_user_prompt, last_assistant_message, current_tool, current_tool_input_preview, model, transcript_path)
    }

    /// Field-level merge shared by the live bridge path and registry restore. `initial_user_prompt` is anchored on first sight and
    /// never overwritten; every other field prefers the incoming value and falls back to what was already known.
    /// `clears_current_tool` drops the active tool and its input preview instead of carrying them forward (PostToolUse / Stop /
    /// SessionEnd).
    pub fn merged(existing: Option<&PiSessionMetadata>, update: &PiSessionMetadata, clears_current_tool: bool) -> PiSessionMetadata {
        let pick = |new: &Option<String>, old: Option<&Option<String>>| new.clone().or_else(|| old.and_then(|o| o.clone()));
        PiSessionMetadata {
            initial_user_prompt: existing
                .and_then(|e| e.initial_user_prompt.clone())
                .or_else(|| update.initial_user_prompt.clone())
                .or_else(|| update.last_user_prompt.clone()),
            last_user_prompt: pick(&update.last_user_prompt, existing.map(|e| &e.last_user_prompt)),
            last_assistant_message: pick(&update.last_assistant_message, existing.map(|e| &e.last_assistant_message)),
            current_tool: if clears_current_tool { None } else { pick(&update.current_tool, existing.map(|e| &e.current_tool)) },
            current_tool_input_preview: if clears_current_tool {
                None
            } else {
                pick(&update.current_tool_input_preview, existing.map(|e| &e.current_tool_input_preview))
            },
            model: pick(&update.model, existing.map(|e| &e.model)),
            transcript_path: pick(&update.transcript_path, existing.map(|e| &e.transcript_path)),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct HermesSessionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_message_body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl HermesSessionMetadata {
    pub fn is_empty(&self) -> bool {
        opt_all_none!(self, initial_user_prompt, last_user_prompt, last_assistant_message, last_assistant_message_body, platform, model)
    }
}

// ── AgentSession

#[derive(Clone, Debug, PartialEq)]
pub struct AgentSession {
    pub id: String,
    pub title: String,
    pub tool: AgentTool,
    pub origin: Option<SessionOrigin>,
    pub attachment_state: SessionAttachmentState,
    pub phase: SessionPhase,
    pub summary: String,
    pub updated_at: Millis,
    /// First time this session appeared in local state. Written once and persisted so the closed-island's right-slot grid can
    /// keep a stable display order regardless of how the panel list is sorted.
    pub first_seen_at: Millis,
    pub permission_request: Option<PermissionRequest>,
    pub question_prompt: Option<QuestionPrompt>,
    pub jump_target: Option<JumpTarget>,
    pub codex_metadata: Option<CodexSessionMetadata>,
    pub claude_metadata: Option<ClaudeSessionMetadata>,
    pub gemini_metadata: Option<GeminiSessionMetadata>,
    pub open_code_metadata: Option<OpenCodeSessionMetadata>,
    pub cursor_metadata: Option<CursorSessionMetadata>,
    pub pi_metadata: Option<PiSessionMetadata>,
    pub hermes_metadata: Option<HermesSessionMetadata>,
    /// Whether this session originates from a remote (SSH) connection.
    pub is_remote: bool,
    /// Whether this session's lifecycle is driven by hook events rather than process polling. When `true`, visibility is
    /// determined by hook signals (`SessionStart` / `SessionEnd`) instead of process discovery.
    pub is_hook_managed: bool,
    /// Whether this Codex session originates from the Codex desktop app rather than the Codex CLI. When `true`, liveness is
    /// determined by whether Codex.app is running, not by matching individual CLI subprocess PIDs.
    pub is_codex_app_session: bool,
    /// Whether the agent session has ended (received `SessionEnd` hook). Only meaningful for hook-managed sessions.
    pub is_session_ended: bool,
    /// Whether the agent process is currently alive according to process discovery.
    pub is_process_alive: bool,
    /// Number of consecutive reconciliation polls where the process was not found. Reset to 0 when the process is found. When
    /// >= 2 the session is considered gone. This prevents flicker from momentary process-list gaps.
    pub process_not_seen_count: i32,
    /// Last liveness signal received from a session-scoped extension heartbeat. Runtime-only.
    pub last_heartbeat_at: Option<Millis>,
    /// Startup-only grace anchor for a restored Pi/OMP session that is waiting for its extension to resume heartbeat delivery.
    /// Runtime-only: never persisted, and cleared on the first real liveness signal.
    pub heartbeat_reconnect_started_at: Option<Millis>,
}

impl AgentSession {
    /// `AgentSession(id:title:tool:phase:summary:updatedAt:)` with the Swift defaults (`attachmentState: .stale`).
    pub fn new(id: &str, title: &str, tool: AgentTool, phase: SessionPhase, summary: &str, updated_at: Millis) -> AgentSession {
        AgentSession {
            id: id.to_string(),
            title: title.to_string(),
            tool,
            origin: None,
            attachment_state: SessionAttachmentState::Stale,
            phase,
            summary: summary.to_string(),
            updated_at,
            first_seen_at: updated_at,
            permission_request: None,
            question_prompt: None,
            jump_target: None,
            codex_metadata: None,
            claude_metadata: None,
            gemini_metadata: None,
            open_code_metadata: None,
            cursor_metadata: None,
            pi_metadata: None,
            hermes_metadata: None,
            is_remote: false,
            is_hook_managed: false,
            is_codex_app_session: false,
            is_session_ended: false,
            is_process_alive: false,
            process_not_seen_count: 0,
            last_heartbeat_at: None,
            heartbeat_reconnect_started_at: None,
        }
    }

    pub fn is_demo_session(&self) -> bool {
        self.origin == Some(SessionOrigin::Demo)
    }

    pub fn is_tracked_live_session(&self) -> bool {
        !self.is_demo_session()
    }

    pub fn is_tracked_live_codex_session(&self) -> bool {
        self.tool == AgentTool::Codex && !self.is_demo_session()
    }

    pub fn is_attached_to_terminal(&self) -> bool {
        self.attachment_state.is_live()
    }

    /// Visibility rule for the island UI. Hook-managed sessions (Claude Code via hooks) rely on hook lifecycle signals;
    /// non-hook sessions use process polling.
    pub fn is_visible_in_island(&self) -> bool {
        if self.is_demo_session() {
            return true;
        }
        if self.phase.requires_attention() {
            return true;
        }
        // Codex.app sessions stay visible while the desktop app is running, except when the thread was archived/ended or the
        // row has gone stale. Checked before is_hook_managed because a Codex.app session may also be hook-managed (when both
        // hook and rediscovery converge on it).
        if self.is_codex_app_session {
            if self.is_session_ended {
                return false;
            }
            return self.is_process_alive;
        }
        if self.is_hook_managed {
            return !self.is_session_ended;
        }
        self.is_process_alive
    }

    pub fn current_tool_name(&self) -> Option<&str> {
        self.codex_metadata
            .as_ref()
            .and_then(|m| m.current_tool.as_deref())
            .or_else(|| self.claude_metadata.as_ref().and_then(|m| m.current_tool.as_deref()))
            .or_else(|| self.open_code_metadata.as_ref().and_then(|m| m.current_tool.as_deref()))
            .or_else(|| self.cursor_metadata.as_ref().and_then(|m| m.current_tool.as_deref()))
            .or_else(|| self.pi_metadata.as_ref().and_then(|m| m.current_tool.as_deref()))
    }

    pub fn last_assistant_message_text(&self) -> Option<&str> {
        self.codex_metadata
            .as_ref()
            .and_then(|m| m.last_assistant_message.as_deref())
            .or_else(|| self.claude_metadata.as_ref().and_then(|m| m.last_assistant_message.as_deref()))
            .or_else(|| self.gemini_metadata.as_ref().and_then(|m| m.last_assistant_message.as_deref()))
            .or_else(|| self.open_code_metadata.as_ref().and_then(|m| m.last_assistant_message.as_deref()))
            .or_else(|| self.cursor_metadata.as_ref().and_then(|m| m.last_assistant_message.as_deref()))
            .or_else(|| self.pi_metadata.as_ref().and_then(|m| m.last_assistant_message.as_deref()))
            .or_else(|| self.hermes_metadata.as_ref().and_then(|m| m.last_assistant_message.as_deref()))
    }

    pub fn completion_assistant_message_text(&self) -> Option<String> {
        if let Some(gemini) = &self.gemini_metadata {
            if let Some(body) = gemini.last_assistant_message_body.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
                if let Some(extracted) = extract_gemini_completion_body(body) {
                    return Some(extracted);
                }
            }
            return gemini.last_assistant_message.clone();
        }
        self.last_assistant_message_text().map(str::to_string)
    }

    pub fn tracking_transcript_path(&self) -> Option<&str> {
        self.codex_metadata
            .as_ref()
            .and_then(|m| m.transcript_path.as_deref())
            .or_else(|| self.claude_metadata.as_ref().and_then(|m| m.transcript_path.as_deref()))
            .or_else(|| self.gemini_metadata.as_ref().and_then(|m| m.transcript_path.as_deref()))
            .or_else(|| self.pi_metadata.as_ref().and_then(|m| m.transcript_path.as_deref()))
    }

    pub fn latest_user_prompt_text(&self) -> Option<&str> {
        self.codex_metadata
            .as_ref()
            .and_then(|m| m.last_user_prompt.as_deref())
            .or_else(|| self.claude_metadata.as_ref().and_then(|m| m.last_user_prompt.as_deref()))
            .or_else(|| self.gemini_metadata.as_ref().and_then(|m| m.last_user_prompt.as_deref()))
            .or_else(|| self.open_code_metadata.as_ref().and_then(|m| m.last_user_prompt.as_deref()))
            .or_else(|| self.cursor_metadata.as_ref().and_then(|m| m.last_user_prompt.as_deref()))
            .or_else(|| self.pi_metadata.as_ref().and_then(|m| m.last_user_prompt.as_deref()))
            .or_else(|| self.hermes_metadata.as_ref().and_then(|m| m.last_user_prompt.as_deref()))
    }

    pub fn initial_user_prompt_text(&self) -> Option<&str> {
        self.codex_metadata
            .as_ref()
            .and_then(|m| m.initial_user_prompt.as_deref())
            .or_else(|| self.claude_metadata.as_ref().and_then(|m| m.initial_user_prompt.as_deref()))
            .or_else(|| self.gemini_metadata.as_ref().and_then(|m| m.initial_user_prompt.as_deref()))
            .or_else(|| self.open_code_metadata.as_ref().and_then(|m| m.initial_user_prompt.as_deref()))
            .or_else(|| self.cursor_metadata.as_ref().and_then(|m| m.initial_user_prompt.as_deref()))
            .or_else(|| self.pi_metadata.as_ref().and_then(|m| m.initial_user_prompt.as_deref()))
            .or_else(|| self.hermes_metadata.as_ref().and_then(|m| m.initial_user_prompt.as_deref()))
    }

    pub fn current_command_preview_text(&self) -> Option<&str> {
        self.codex_metadata
            .as_ref()
            .and_then(|m| m.current_command_preview.as_deref())
            .or_else(|| self.claude_metadata.as_ref().and_then(|m| m.current_tool_input_preview.as_deref()))
            .or_else(|| self.open_code_metadata.as_ref().and_then(|m| m.current_tool_input_preview.as_deref()))
            .or_else(|| self.cursor_metadata.as_ref().and_then(|m| m.current_tool_input_preview.as_deref()))
            .or_else(|| self.pi_metadata.as_ref().and_then(|m| m.current_tool_input_preview.as_deref()))
    }
}

// ── Gemini completion body (the hook appends a duplicate copy of the final answer, often differing only in whitespace)

/// What the completion card shows of a Gemini answer: its last paragraph block without the duplicated tail. `None` when nothing is left.
pub fn extract_gemini_completion_body(body: &str) -> Option<String> {
    let normalized = normalize_gemini_blank_lines(body);
    let collapsed = collapse_newline_runs(&normalized);
    let last = collapsed.split("\n\n\n").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).last()?;
    // Deduplicate against a whitespace-compacted view of the text, but preserve the original formatting in what is returned.
    let deduplicated = remove_repeated_trailing_gemini_content(&last).trim().to_string();
    if deduplicated.is_empty() {
        None
    } else {
        Some(deduplicated)
    }
}

/// `\n{3,}` -> `\n\n\n`.
fn collapse_newline_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0usize;
    for c in text.chars() {
        if c == '\n' {
            run += 1;
            if run <= 3 {
                out.push('\n');
            }
        } else {
            run = 0;
            out.push(c);
        }
    }
    out
}

fn normalize_gemini_blank_lines(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(|line| if line.trim_matches(|c| c == ' ' || c == '\t').is_empty() { "" } else { line })
        .collect::<Vec<_>>()
        .join("\n")
}

fn remove_repeated_trailing_gemini_content(text: &str) -> String {
    const MINIMUM_REPEATED_TAIL_LENGTH: usize = 30;
    // (char, byte index in `text`) of every non-whitespace character
    let compacted: Vec<(char, usize)> = text.char_indices().filter(|(_, c)| !c.is_whitespace()).map(|(i, c)| (c, i)).collect();
    let count = compacted.len();
    if count < MINIMUM_REPEATED_TAIL_LENGTH * 2 {
        return text.to_string();
    }
    let chars: Vec<char> = compacted.iter().map(|(c, _)| *c).collect();
    let Some(tail_start) = longest_repeated_gemini_tail_start(&chars, MINIMUM_REPEATED_TAIL_LENGTH) else {
        return text.to_string();
    };
    let original_tail_start = compacted[tail_start].1;
    let adjusted = adjusted_gemini_duplicate_boundary(text, original_tail_start);
    text[..adjusted].trim().to_string()
}

fn longest_repeated_gemini_tail_start(chars: &[char], minimum_length: usize) -> Option<usize> {
    let count = chars.len();
    if count < minimum_length * 2 {
        return None;
    }
    let mut length = count / 2;
    while length >= minimum_length {
        let tail_start = count - length;
        let tail = &chars[tail_start..];
        if tail_start >= length {
            for candidate_start in 0..=(tail_start - length) {
                if &chars[candidate_start..candidate_start + length] == tail {
                    return Some(tail_start);
                }
            }
        }
        length -= 1;
    }
    None
}

fn adjusted_gemini_duplicate_boundary(text: &str, index: usize) -> usize {
    let bytes_before = |i: usize| text[..i].char_indices().next_back();
    let mut boundary = index;
    while let Some((prev, c)) = bytes_before(boundary) {
        if c.is_whitespace() {
            boundary = prev;
        } else {
            break;
        }
    }
    let mut search_index = boundary;
    while let Some((candidate, c)) = bytes_before(search_index) {
        if c != '\n' {
            search_index = candidate;
            continue;
        }
        let mut newline_count = 1;
        let mut probe = candidate;
        while let Some((previous, pc)) = bytes_before(probe) {
            if pc == '\n' {
                newline_count += 1;
                probe = previous;
                continue;
            }
            if pc.is_whitespace() {
                probe = previous;
                continue;
            }
            break;
        }
        if newline_count >= 2 {
            let compacted_fragment_count = text[search_index..index].chars().filter(|c| !c.is_whitespace()).count();
            if compacted_fragment_count <= 12 {
                return search_index;
            }
            return boundary;
        }
        search_index = candidate;
    }
    boundary
}

// ── AgentEvent

#[derive(Clone, Debug, PartialEq)]
pub struct SessionStarted {
    pub session_id: String,
    pub title: String,
    pub tool: AgentTool,
    pub origin: Option<SessionOrigin>,
    pub initial_phase: SessionPhase,
    pub summary: String,
    pub timestamp: Millis,
    pub jump_target: Option<JumpTarget>,
    pub codex_metadata: Option<CodexSessionMetadata>,
    pub claude_metadata: Option<ClaudeSessionMetadata>,
    pub gemini_metadata: Option<GeminiSessionMetadata>,
    pub open_code_metadata: Option<OpenCodeSessionMetadata>,
    pub cursor_metadata: Option<CursorSessionMetadata>,
    pub pi_metadata: Option<PiSessionMetadata>,
    pub hermes_metadata: Option<HermesSessionMetadata>,
    pub is_remote: bool,
}

impl SessionStarted {
    /// `SessionStarted(sessionID:title:tool:summary:timestamp:)` with the Swift defaults (`initialPhase: .running`).
    pub fn new(session_id: &str, title: &str, tool: AgentTool, summary: &str, timestamp: Millis) -> SessionStarted {
        SessionStarted {
            session_id: session_id.to_string(),
            title: title.to_string(),
            tool,
            origin: None,
            initial_phase: SessionPhase::Running,
            summary: summary.to_string(),
            timestamp,
            jump_target: None,
            codex_metadata: None,
            claude_metadata: None,
            gemini_metadata: None,
            open_code_metadata: None,
            cursor_metadata: None,
            pi_metadata: None,
            hermes_metadata: None,
            is_remote: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionActivityUpdated {
    pub session_id: String,
    pub summary: String,
    pub phase: SessionPhase,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PermissionRequested {
    pub session_id: String,
    pub request: PermissionRequest,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuestionAsked {
    pub session_id: String,
    pub prompt: QuestionPrompt,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionCompleted {
    pub session_id: String,
    pub summary: String,
    pub timestamp: Millis,
    pub is_interrupt: Option<bool>,
    /// When `true`, the agent session itself has ended (e.g. Claude Code's `SessionEnd` hook). Distinguishes a full session
    /// teardown from a turn-level completion (`Stop` / `StopFailure`) where the CLI is still running and waiting for the next
    /// user prompt.
    pub is_session_end: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JumpTargetUpdated {
    pub session_id: String,
    pub jump_target: JumpTarget,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionMetadataUpdated {
    pub session_id: String,
    pub codex_metadata: CodexSessionMetadata,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeSessionMetadataUpdated {
    pub session_id: String,
    pub claude_metadata: ClaudeSessionMetadata,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GeminiSessionMetadataUpdated {
    pub session_id: String,
    pub gemini_metadata: GeminiSessionMetadata,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeSessionMetadataUpdated {
    pub session_id: String,
    pub open_code_metadata: OpenCodeSessionMetadata,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CursorSessionMetadataUpdated {
    pub session_id: String,
    pub cursor_metadata: CursorSessionMetadata,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiSessionMetadataUpdated {
    pub session_id: String,
    pub pi_metadata: PiSessionMetadata,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HermesSessionMetadataUpdated {
    pub session_id: String,
    pub hermes_metadata: HermesSessionMetadata,
    pub jump_target: Option<JumpTarget>,
    pub timestamp: Millis,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionHeartbeat {
    pub session_id: String,
    pub timestamp: Millis,
    pub recovery_session: Option<SessionStarted>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActionableStateResolved {
    pub session_id: String,
    pub summary: String,
    pub timestamp: Millis,
}

/// Open Island's `AgentEvent` (not Vibe Play's wire `protocol::AgentEvent`, which only names the transitions of its own state
/// machine). Always referred to as `session_state::AgentEvent`.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    SessionStarted(SessionStarted),
    ActivityUpdated(SessionActivityUpdated),
    PermissionRequested(PermissionRequested),
    QuestionAsked(QuestionAsked),
    SessionCompleted(SessionCompleted),
    JumpTargetUpdated(JumpTargetUpdated),
    SessionMetadataUpdated(SessionMetadataUpdated),
    ClaudeSessionMetadataUpdated(ClaudeSessionMetadataUpdated),
    GeminiSessionMetadataUpdated(GeminiSessionMetadataUpdated),
    OpenCodeSessionMetadataUpdated(OpenCodeSessionMetadataUpdated),
    CursorSessionMetadataUpdated(CursorSessionMetadataUpdated),
    PiSessionMetadataUpdated(PiSessionMetadataUpdated),
    HermesSessionMetadataUpdated(HermesSessionMetadataUpdated),
    SessionHeartbeat(SessionHeartbeat),
    ActionableStateResolved(ActionableStateResolved),
}

impl AgentEvent {
    /// The session an event is about (`ProcessMonitoringCoordinator.sessionID(for:)`).
    pub fn session_id(&self) -> &str {
        match self {
            AgentEvent::SessionStarted(p) => &p.session_id,
            AgentEvent::ActivityUpdated(p) => &p.session_id,
            AgentEvent::PermissionRequested(p) => &p.session_id,
            AgentEvent::QuestionAsked(p) => &p.session_id,
            AgentEvent::SessionCompleted(p) => &p.session_id,
            AgentEvent::JumpTargetUpdated(p) => &p.session_id,
            AgentEvent::SessionMetadataUpdated(p) => &p.session_id,
            AgentEvent::ClaudeSessionMetadataUpdated(p) => &p.session_id,
            AgentEvent::GeminiSessionMetadataUpdated(p) => &p.session_id,
            AgentEvent::OpenCodeSessionMetadataUpdated(p) => &p.session_id,
            AgentEvent::CursorSessionMetadataUpdated(p) => &p.session_id,
            AgentEvent::PiSessionMetadataUpdated(p) => &p.session_id,
            AgentEvent::HermesSessionMetadataUpdated(p) => &p.session_id,
            AgentEvent::SessionHeartbeat(p) => &p.session_id,
            AgentEvent::ActionableStateResolved(p) => &p.session_id,
        }
    }
}

/// An event to apply after a delay (demo scenarios, `ScheduledAgentEvent`).
#[derive(Clone, Debug, PartialEq)]
pub struct ScheduledAgentEvent {
    pub delay_ms: i64,
    pub event: AgentEvent,
}

// ── SessionState

/// Swift `String.localizedStandardCompare`: case- and diacritics-insensitive, runs of digits compare by value.
pub fn localized_standard_compare(a: &str, b: &str) -> Ordering {
    fn fold(c: char) -> char {
        c.to_lowercase().next().unwrap_or(c)
    }
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                if x.is_ascii_digit() && y.is_ascii_digit() {
                    let mut dx = String::new();
                    while let Some(c) = ai.peek().copied().filter(|c| c.is_ascii_digit()) {
                        dx.push(c);
                        ai.next();
                    }
                    let mut dy = String::new();
                    while let Some(c) = bi.peek().copied().filter(|c| c.is_ascii_digit()) {
                        dy.push(c);
                        bi.next();
                    }
                    let (tx, ty) = (dx.trim_start_matches('0'), dy.trim_start_matches('0'));
                    let ord = tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    let (fx, fy) = (fold(x), fold(y));
                    if fx != fy {
                        return fx.cmp(&fy);
                    }
                    ai.next();
                    bi.next();
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct SessionState {
    sessions_by_id: HashMap<String, AgentSession>,
}

impl SessionState {
    pub fn new(sessions: Vec<AgentSession>) -> SessionState {
        // like `Dictionary(uniqueKeysWithValues:)`, but a duplicate id keeps the later session instead of trapping
        SessionState { sessions_by_id: sessions.into_iter().map(|s| (s.id.clone(), s)).collect() }
    }

    pub fn sessions_by_id(&self) -> &HashMap<String, AgentSession> {
        &self.sessions_by_id
    }

    /// Newest first; equal dates by title.
    pub fn sessions(&self) -> Vec<AgentSession> {
        let mut list: Vec<AgentSession> = self.sessions_by_id.values().cloned().collect();
        list.sort_by(|l, r| {
            if l.updated_at == r.updated_at {
                localized_standard_compare(&l.title, &r.title).then_with(|| l.id.cmp(&r.id))
            } else {
                r.updated_at.cmp(&l.updated_at)
            }
        });
        list
    }

    pub fn active_actionable_session(&self) -> Option<AgentSession> {
        self.sessions().into_iter().find(|s| s.phase.requires_attention())
    }

    pub fn running_count(&self) -> usize {
        self.sessions_by_id.values().filter(|s| s.phase == SessionPhase::Running).count()
    }

    pub fn attention_count(&self) -> usize {
        self.sessions_by_id.values().filter(|s| s.phase.requires_attention()).count()
    }

    pub fn live_session_count(&self) -> usize {
        self.sessions_by_id.values().filter(|s| s.is_visible_in_island()).count()
    }

    pub fn live_attention_count(&self) -> usize {
        self.sessions_by_id.values().filter(|s| s.is_visible_in_island() && s.phase.requires_attention()).count()
    }

    pub fn live_running_count(&self) -> usize {
        self.sessions_by_id.values().filter(|s| s.is_visible_in_island() && s.phase == SessionPhase::Running).count()
    }

    pub fn completed_count(&self) -> usize {
        self.sessions_by_id.values().filter(|s| s.phase == SessionPhase::Completed).count()
    }

    pub fn session(&self, id: Option<&str>) -> Option<&AgentSession> {
        id.and_then(|id| self.sessions_by_id.get(id))
    }

    pub fn get(&self, id: &str) -> Option<&AgentSession> {
        self.sessions_by_id.get(id)
    }

    pub fn len(&self) -> usize {
        self.sessions_by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions_by_id.is_empty()
    }

    fn upsert(&mut self, session: AgentSession) {
        self.sessions_by_id.insert(session.id.clone(), session);
    }

    pub fn apply(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::SessionStarted(payload) => {
                let preserved_first_seen_at = self.sessions_by_id.get(&payload.session_id).map(|s| s.first_seen_at);
                let non_empty = |empty: bool| !empty;
                let mut session = AgentSession::new(&payload.session_id, &payload.title, payload.tool, payload.initial_phase, &payload.summary, payload.timestamp);
                session.origin = payload.origin;
                session.attachment_state = SessionAttachmentState::Attached;
                session.first_seen_at = preserved_first_seen_at.unwrap_or(payload.timestamp);
                session.jump_target = payload.jump_target.clone();
                session.codex_metadata = payload.codex_metadata.clone().filter(|m| non_empty(m.is_empty()));
                session.claude_metadata = payload.claude_metadata.clone().filter(|m| non_empty(m.is_empty()));
                session.gemini_metadata = payload.gemini_metadata.clone().filter(|m| non_empty(m.is_empty()));
                session.open_code_metadata = payload.open_code_metadata.clone().filter(|m| non_empty(m.is_empty()));
                session.cursor_metadata = payload.cursor_metadata.clone().filter(|m| non_empty(m.is_empty()));
                session.pi_metadata = payload.pi_metadata.clone().filter(|m| non_empty(m.is_empty()));
                session.hermes_metadata = payload.hermes_metadata.clone().filter(|m| non_empty(m.is_empty()));
                session.is_remote = payload.is_remote;
                session.is_hook_managed = payload.origin == Some(SessionOrigin::Live);
                // Codex.app sessions use app-level liveness rather than hook-managed process_not_seen_count polling; the flag is
                // derived from jump_target.terminal_app via the shared helper.
                Self::refresh_codex_app_classification(&mut session);
                session.is_session_ended = false;
                session.is_process_alive = true;
                if payload.tool.is_pi_family() {
                    session.last_heartbeat_at = Some(payload.timestamp);
                    session.heartbeat_reconnect_started_at = None;
                }
                session.process_not_seen_count = 0;
                self.upsert(session);
            }

            AgentEvent::ActivityUpdated(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                let keeps_pending_approval =
                    payload.phase == SessionPhase::Running && session.phase == SessionPhase::WaitingForApproval && session.permission_request.is_some();
                let keeps_pending_question =
                    payload.phase == SessionPhase::Running && session.phase == SessionPhase::WaitingForAnswer && session.question_prompt.is_some();
                let preserves_actionable_state = keeps_pending_approval || keeps_pending_question;

                if !preserves_actionable_state {
                    session.phase = payload.phase;
                    session.summary = payload.summary.clone();
                    if payload.phase != SessionPhase::WaitingForApproval {
                        session.permission_request = None;
                    }
                    if payload.phase != SessionPhase::WaitingForAnswer {
                        session.question_prompt = None;
                    }
                }
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }

            AgentEvent::PermissionRequested(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.phase = SessionPhase::WaitingForApproval;
                session.summary = payload.request.summary.clone();
                session.permission_request = Some(payload.request.clone());
                session.question_prompt = None;
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }

            AgentEvent::QuestionAsked(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.phase = SessionPhase::WaitingForAnswer;
                session.summary = payload.prompt.title.clone();
                session.question_prompt = Some(payload.prompt.clone());
                session.permission_request = None;
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }

            AgentEvent::SessionCompleted(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.phase = SessionPhase::Completed;
                session.summary = payload.summary.clone();
                session.permission_request = None;
                session.question_prompt = None;
                session.updated_at = payload.timestamp;
                if payload.is_session_end == Some(true) {
                    session.is_session_ended = true;
                }
                self.upsert(session);
            }

            AgentEvent::JumpTargetUpdated(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.jump_target = Some(payload.jump_target.clone());
                session.updated_at = payload.timestamp;
                Self::refresh_codex_app_classification(&mut session);
                self.upsert(session);
            }

            AgentEvent::SessionMetadataUpdated(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.codex_metadata = (!payload.codex_metadata.is_empty()).then(|| payload.codex_metadata.clone());
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }

            AgentEvent::ClaudeSessionMetadataUpdated(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.claude_metadata = (!payload.claude_metadata.is_empty()).then(|| payload.claude_metadata.clone());
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }

            AgentEvent::GeminiSessionMetadataUpdated(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.gemini_metadata = (!payload.gemini_metadata.is_empty()).then(|| payload.gemini_metadata.clone());
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }

            AgentEvent::HermesSessionMetadataUpdated(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.hermes_metadata = (!payload.hermes_metadata.is_empty()).then(|| payload.hermes_metadata.clone());
                if let Some(jump_target) = &payload.jump_target {
                    session.jump_target = Some(jump_target.clone());
                }
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }

            AgentEvent::OpenCodeSessionMetadataUpdated(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.open_code_metadata = (!payload.open_code_metadata.is_empty()).then(|| payload.open_code_metadata.clone());
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }

            AgentEvent::CursorSessionMetadataUpdated(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.cursor_metadata = (!payload.cursor_metadata.is_empty()).then(|| payload.cursor_metadata.clone());
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }

            AgentEvent::PiSessionMetadataUpdated(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                session.pi_metadata = (!payload.pi_metadata.is_empty()).then(|| payload.pi_metadata.clone());
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }

            AgentEvent::SessionHeartbeat(payload) => {
                if !self.sessions_by_id.contains_key(&payload.session_id) {
                    // `case let .sessionHeartbeat(payload) where sessionsByID[payload.sessionID] == nil`
                    let Some(recovery) = &payload.recovery_session else { return };
                    self.apply(&AgentEvent::SessionStarted(recovery.clone()));
                    self.apply(event);
                    return;
                }
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                if !session.tool.is_pi_family() || session.is_session_ended {
                    return;
                }
                session.is_hook_managed = true;
                session.is_process_alive = true;
                session.process_not_seen_count = 0;
                session.last_heartbeat_at = Some(payload.timestamp);
                session.heartbeat_reconnect_started_at = None;
                self.upsert(session);
            }

            AgentEvent::ActionableStateResolved(payload) => {
                let Some(mut session) = self.sessions_by_id.get(&payload.session_id).cloned() else { return };
                if !matches!(session.phase, SessionPhase::WaitingForApproval | SessionPhase::WaitingForAnswer) {
                    return;
                }
                session.phase = SessionPhase::Running;
                session.summary = payload.summary.clone();
                session.permission_request = None;
                session.question_prompt = None;
                session.updated_at = payload.timestamp;
                self.upsert(session);
            }
        }
    }

    pub fn resolve_permission(&mut self, session_id: &str, resolution: &PermissionResolution, at: Millis) {
        let Some(mut session) = self.sessions_by_id.get(session_id).cloned() else { return };
        session.permission_request = None;
        session.updated_at = at;

        let name = session.tool.display_name();
        let claude_like = matches!(
            session.tool,
            AgentTool::ClaudeCode
                | AgentTool::GeminiCli
                | AgentTool::Qoder
                | AgentTool::QwenCode
                | AgentTool::Factory
                | AgentTool::Codebuddy
                | AgentTool::KimiCli
                | AgentTool::Zcode
        );
        if resolution.is_approved() {
            session.phase = SessionPhase::Running;
            session.summary = if claude_like {
                format!("Permission approved. {} continued the tool.", name)
            } else if session.tool == AgentTool::OpenCode {
                "Permission approved. OpenCode continued the tool.".to_string()
            } else {
                "Permission approved. Agent resumed work.".to_string()
            };
        } else {
            session.phase = SessionPhase::Completed;
            session.summary = if claude_like || session.tool == AgentTool::OpenCode {
                "Permission denied in Open Island.".to_string()
            } else {
                "Permission denied. Review the session in the terminal.".to_string()
            };
        }
        self.upsert(session);
    }

    pub fn answer_question(&mut self, session_id: &str, response: &QuestionPromptResponse, at: Millis) {
        let Some(mut session) = self.sessions_by_id.get(session_id).cloned() else { return };
        session.question_prompt = None;
        session.phase = SessionPhase::Running;
        let summary = response.display_summary();
        session.summary = if summary.is_empty() { "Answered the question.".to_string() } else { format!("Answered: {}", summary) };
        session.updated_at = at;
        self.upsert(session);
    }

    /// Returns whether anything changed.
    pub fn reconcile_attachment_states(&mut self, updates: &HashMap<String, SessionAttachmentState>) -> bool {
        let mut changed = false;
        for (session_id, attachment_state) in updates {
            let Some(mut session) = self.sessions_by_id.get(session_id).cloned() else { continue };
            if session.attachment_state == *attachment_state {
                continue;
            }
            session.attachment_state = *attachment_state;
            self.upsert(session);
            changed = true;
        }
        changed
    }

    /// Returns whether anything changed.
    pub fn reconcile_jump_targets(&mut self, updates: &HashMap<String, JumpTarget>) -> bool {
        let mut changed = false;
        for (session_id, jump_target) in updates {
            let Some(mut session) = self.sessions_by_id.get(session_id).cloned() else { continue };
            if session.jump_target.as_ref() == Some(jump_target) {
                continue;
            }
            session.jump_target = Some(jump_target.clone());
            Self::refresh_codex_app_classification(&mut session);
            self.upsert(session);
            changed = true;
        }
        changed
    }

    /// Upgrade `is_codex_app_session` if the session's current jump target identifies it as a Codex.app session. Never downgrades:
    /// once a session is classified as Codex.app, it stays classified even if a later resolver pass replaces the jump target with a
    /// generic one. This handles the case where the first hook fires before `terminal_app` is known and a later
    /// `JumpTargetUpdated` fills it in.
    pub fn refresh_codex_app_classification(session: &mut AgentSession) {
        if session.jump_target.as_ref().map(|j| j.terminal_app.as_str()) == Some("Codex.app") {
            session.is_codex_app_session = true;
            // Codex.app sessions use app-level liveness, not hook-managed polling.
            session.is_hook_managed = false;
        }
    }

    /// Mark a single session as alive (e.g. when a hook event is received). Does not affect other sessions' `process_not_seen_count`.
    pub fn mark_single_session_alive(&mut self, session_id: &str, at: Millis) {
        let Some(mut session) = self.sessions_by_id.get(session_id).cloned() else { return };

        if session.tool.is_pi_family() {
            if session.is_session_ended {
                return;
            }
            session.is_hook_managed = true;
            session.last_heartbeat_at = Some(at);
            session.heartbeat_reconnect_started_at = None;
        }

        if session.is_process_alive && session.process_not_seen_count == 0 && !session.tool.is_pi_family() {
            return;
        }
        session.is_process_alive = true;
        session.process_not_seen_count = 0;
        self.upsert(session);
    }

    /// Update process liveness for all tracked sessions based on process discovery. Returns the set of session ids whose
    /// `is_process_alive` changed.
    pub fn mark_process_liveness(&mut self, alive_session_ids: &BTreeSet<String>, _is_codex_app_running: bool) -> BTreeSet<String> {
        let mut changed = BTreeSet::new();
        let ids: Vec<String> = self.sessions_by_id.keys().cloned().collect();

        for id in ids {
            let Some(mut session) = self.sessions_by_id.get(&id).cloned() else { continue };

            // Remote sessions have no local process: keep them alive as long as the bridge is delivering hook events.
            if session.is_remote {
                continue;
            }

            // Codex.app sessions use app-level liveness rather than subprocess matching. Phase is driven by hooks or the rollout
            // watcher / app-server notifications.
            if session.is_codex_app_session {
                let was_alive = session.is_process_alive;
                session.is_process_alive = alive_session_ids.contains(&id);
                if session.is_process_alive != was_alive {
                    changed.insert(id.clone());
                }
                self.upsert(session);
                continue;
            }

            // Hook-managed sessions primarily rely on hook lifecycle signals (SessionStart / SessionEnd). However, if the bridge
            // becomes unavailable the SessionEnd hook can never arrive, leaving the session permanently stuck as visible. As a
            // fallback, we also check process liveness: when the agent process is confirmed dead by two consecutive polls we mark
            // the session ended so it can be cleaned up.
            if session.is_hook_managed {
                if session.is_session_ended {
                    continue;
                }
                // Pi and Oh My Pi have no reliable process-to-session mapping. Their extension heartbeat owns liveness and expiry.
                if session.tool.is_pi_family() {
                    continue;
                }
                if alive_session_ids.contains(&id) {
                    session.process_not_seen_count = 0;
                } else {
                    session.process_not_seen_count += 1;
                    if session.process_not_seen_count >= PROCESS_NOT_SEEN_LIMIT {
                        session.is_session_ended = true;
                        session.phase = SessionPhase::Completed;
                        changed.insert(id.clone());
                    }
                }
                self.upsert(session);
                continue;
            }

            let was_alive = session.is_process_alive;
            let found = alive_session_ids.contains(&id);
            if found {
                session.is_process_alive = true;
                session.process_not_seen_count = 0;
            } else {
                session.process_not_seen_count += 1;
                session.is_process_alive = session.process_not_seen_count < PROCESS_NOT_SEEN_LIMIT;
            }

            if session.is_process_alive != was_alive {
                changed.insert(id.clone());
                self.upsert(session);
            } else if !found && session.process_not_seen_count >= 1 {
                self.upsert(session);
            }
        }
        changed
    }

    /// Ends heartbeat-managed Pi sessions whose extension stopped reporting. Returns the ids that transitioned to ended.
    pub fn expire_stale_pi_heartbeats(&mut self, before: Millis) -> BTreeSet<String> {
        let mut expired = BTreeSet::new();
        let ids: Vec<String> = self.sessions_by_id.keys().cloned().collect();
        for id in ids {
            let Some(mut session) = self.sessions_by_id.get(&id).cloned() else { continue };
            if !session.tool.is_pi_family() || !session.is_hook_managed || session.is_session_ended {
                continue;
            }
            let Some(liveness_anchor) = session.last_heartbeat_at.or(session.heartbeat_reconnect_started_at) else { continue };
            if liveness_anchor >= before {
                continue;
            }
            session.is_session_ended = true;
            session.is_process_alive = false;
            session.phase = SessionPhase::Completed;
            session.heartbeat_reconnect_started_at = None;
            self.upsert(session);
            expired.insert(id);
        }
        expired
    }

    /// Manually mark a session as completed and ended. Intended for remote sessions whose SSH tunnel dropped without a SessionEnd hook.
    pub fn dismiss_session(&mut self, id: &str, now: Millis) {
        let Some(mut session) = self.sessions_by_id.get(id).cloned() else { return };
        session.is_session_ended = true;
        session.phase = SessionPhase::Completed;
        session.updated_at = now;
        self.upsert(session);
    }

    /// Remove sessions that are no longer visible in the island. Returns `true` if any sessions were removed.
    pub fn remove_invisible_sessions(&mut self) -> bool {
        let before = self.sessions_by_id.len();
        self.sessions_by_id.retain(|_, s| s.is_visible_in_island());
        self.sessions_by_id.len() != before
    }

    /// Removes one session (used when the bridge forgets a session). Returns whether it existed.
    pub fn remove_session(&mut self, id: &str) -> bool {
        self.sessions_by_id.remove(id).is_some()
    }

    /// Inserts or replaces a whole session (restore, merge results).
    pub fn insert_session(&mut self, session: AgentSession) {
        self.upsert(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn started(id: &str, tool: AgentTool, at: Millis) -> SessionStarted {
        SessionStarted::new(id, "Title", tool, "Running", at)
    }

    fn live_started(id: &str, tool: AgentTool, at: Millis) -> SessionStarted {
        let mut s = started(id, tool, at);
        s.origin = Some(SessionOrigin::Live);
        s
    }

    /// Completed Codex CLI sessions outside Codex.app should age out even while Codex.app is running.
    #[test]
    fn completed_codex_cli_session_ends_even_when_codex_app_is_running() {
        let started_at = 7_000_000;
        let mut state = SessionState::default();
        let mut s = live_started("codex-vscode-review", AgentTool::Codex, started_at);
        s.title = "Codex \u{b7} jobfeed".into();
        s.summary = "Reviewing code".into();
        s.jump_target = Some(JumpTarget {
            working_directory: Some("/Users/example/jobfeed".into()),
            ..JumpTarget::new("VS Code", "jobfeed", "Codex 019e9716")
        });
        state.apply(&AgentEvent::SessionStarted(s));
        state.apply(&AgentEvent::SessionCompleted(SessionCompleted {
            session_id: "codex-vscode-review".into(),
            summary: "no issues found".into(),
            timestamp: started_at + 10_000,
            is_interrupt: None,
            is_session_end: None,
        }));
        state.mark_process_liveness(&set(&[]), true);
        state.mark_process_liveness(&set(&[]), true);
        assert!(state.get("codex-vscode-review").unwrap().is_session_ended);
        assert_eq!(state.live_session_count(), 0);
    }

    /// Verifies permission and question events update an already-tracked session.
    #[test]
    fn applies_permission_and_question_events_to_existing_sessions() {
        let started_at = 1_000_000;
        let mut state = SessionState::default();
        state.apply(&AgentEvent::SessionStarted(SessionStarted::new("session-1", "Fix auth bug", AgentTool::Codex, "Booting up", started_at)));
        state.apply(&AgentEvent::PermissionRequested(PermissionRequested {
            session_id: "session-1".into(),
            request: PermissionRequest::new("Edit file", "Wants to edit middleware", "src/auth/middleware.ts"),
            timestamp: started_at + 5_000,
        }));
        assert_eq!(state.attention_count(), 1);
        let actionable = state.active_actionable_session().unwrap();
        assert_eq!(actionable.phase, SessionPhase::WaitingForApproval);
        assert_eq!(actionable.permission_request.unwrap().affected_path, "src/auth/middleware.ts");

        state.apply(&AgentEvent::QuestionAsked(QuestionAsked {
            session_id: "session-1".into(),
            prompt: QuestionPrompt::with_options("Which environment?", &["Production", "Staging"]),
            timestamp: started_at + 10_000,
        }));
        let actionable = state.active_actionable_session().unwrap();
        assert_eq!(actionable.phase, SessionPhase::WaitingForAnswer);
        assert_eq!(actionable.question_prompt.unwrap().options, vec!["Production", "Staging"]);
        assert!(actionable.permission_request.is_none());
    }

    fn hook_managed(id: &str, tool: AgentTool, jump: Option<JumpTarget>) -> AgentSession {
        let mut s = AgentSession::new(id, "Claude \u{b7} demo", tool, SessionPhase::Running, "Working", 1_000_000);
        s.is_hook_managed = true;
        s.is_process_alive = true;
        s.jump_target = jump;
        s
    }

    fn liveness_contract(id: &str, jump: Option<JumpTarget>) {
        let mut state = SessionState::new(vec![hook_managed(id, AgentTool::ClaudeCode, jump)]);
        // reported alive: stays visible across polls
        state.mark_process_liveness(&set(&[id]), false);
        state.mark_process_liveness(&set(&[id]), false);
        assert!(!state.get(id).unwrap().is_session_ended);
        assert!(state.get(id).unwrap().is_visible_in_island());
        // first miss: debounced, not yet evicted
        state.mark_process_liveness(&set(&[]), false);
        assert!(!state.get(id).unwrap().is_session_ended);
        assert!(state.get(id).unwrap().is_visible_in_island());
        // second consecutive miss: session ends and leaves the island
        state.mark_process_liveness(&set(&[]), false);
        assert!(state.get(id).unwrap().is_session_ended);
        assert!(!state.get(id).unwrap().is_visible_in_island());
    }

    /// Contract that the Claude Desktop fix relies on: a hook-managed Claude session stays visible for as long as its id is
    /// reported alive, and is only evicted after two consecutive polls where it is absent.
    #[test]
    fn hook_managed_claude_session_liveness_follows_reported_alive_set() {
        liveness_contract("desktop-1", None);
    }

    /// Conductor runs Claude Code as a headless, TTY-less subprocess; same contract as Claude Desktop.
    #[test]
    fn hook_managed_conductor_session_liveness_follows_reported_alive_set() {
        liveness_contract("conductor-1", Some(JumpTarget::new("Conductor", "demo", "Claude")));
    }

    fn grok_session(id: &str, phase: SessionPhase) -> AgentSession {
        let mut s = AgentSession::new(id, "Grok \u{b7} demo", AgentTool::GrokBuild, phase, "Working", 1_000_000);
        s.is_hook_managed = true;
        s.is_process_alive = true;
        s
    }

    /// Port of GrokHooksTests.liveGrokProcessKeepsHookManagedSessionAcrossMissThreshold: three polls that report the process alive.
    #[test]
    fn a_live_grok_process_keeps_a_hook_managed_session_across_polls() {
        let mut state = SessionState::new(vec![grok_session("grok-live-1", SessionPhase::Running)]);
        for _ in 0..3 {
            state.mark_process_liveness(&set(&["grok-live-1"]), false);
        }
        assert!(!state.get("grok-live-1").unwrap().is_session_ended);
        assert!(state.get("grok-live-1").unwrap().is_visible_in_island());
    }

    /// Port of GrokHooksTests.missingGrokProcessEventuallyEndsHookManagedSessionWithoutSessionEnd.
    #[test]
    fn a_missing_grok_process_ends_a_hook_managed_session_after_two_misses() {
        let mut state = SessionState::new(vec![grok_session("grok-orphan-1", SessionPhase::Running)]);
        state.mark_process_liveness(&set(&[]), false);
        assert!(!state.get("grok-orphan-1").unwrap().is_session_ended);
        state.mark_process_liveness(&set(&[]), false);
        assert!(state.get("grok-orphan-1").unwrap().is_session_ended);
        assert!(!state.get("grok-orphan-1").unwrap().is_visible_in_island());
    }

    /// Port of GrokHooksTests.explicitlyEndedGrokSessionIsNotResurrectedByAliveProcessSet.
    #[test]
    fn an_ended_grok_session_is_not_resurrected_by_the_alive_set() {
        let mut ended = grok_session("grok-ended-1", SessionPhase::Completed);
        ended.is_session_ended = true;
        let mut state = SessionState::new(vec![ended]);
        state.mark_process_liveness(&set(&["grok-ended-1"]), false);
        state.mark_process_liveness(&set(&["grok-ended-1"]), false);
        assert!(state.get("grok-ended-1").unwrap().is_session_ended);
        assert!(!state.get("grok-ended-1").unwrap().is_visible_in_island());
    }

    #[test]
    fn pi_heartbeat_owns_liveness_without_changing_turn_presentation() {
        let started_at = 1_000_000;
        let heartbeat_at = started_at + 15_000;
        let mut state = SessionState::default();
        let mut s = live_started("pi-heartbeat", AgentTool::Pi, started_at);
        s.initial_phase = SessionPhase::Completed;
        s.summary = "Ready".into();
        state.apply(&AgentEvent::SessionStarted(s.clone()));
        state.apply(&AgentEvent::SessionHeartbeat(SessionHeartbeat { session_id: "pi-heartbeat".into(), timestamp: heartbeat_at, recovery_session: None }));
        state.mark_process_liveness(&set(&[]), false);
        state.mark_process_liveness(&set(&[]), false);

        let live = state.get("pi-heartbeat").unwrap();
        assert!(!live.is_session_ended);
        assert_eq!(live.phase, SessionPhase::Completed);
        assert_eq!(live.summary, "Ready");
        assert_eq!(live.updated_at, started_at);
        assert_eq!(live.last_heartbeat_at, Some(heartbeat_at));

        assert!(state.expire_stale_pi_heartbeats(heartbeat_at).is_empty());
        assert_eq!(state.expire_stale_pi_heartbeats(heartbeat_at + 1_000), set(&["pi-heartbeat"]));
        assert!(!state.get("pi-heartbeat").unwrap().is_visible_in_island());

        assert!(state.remove_invisible_sessions());
        let recovery_at = heartbeat_at + 2_000;
        let mut recovery = s;
        recovery.timestamp = recovery_at;
        state.apply(&AgentEvent::SessionHeartbeat(SessionHeartbeat {
            session_id: "pi-heartbeat".into(),
            timestamp: recovery_at,
            recovery_session: Some(recovery),
        }));
        assert!(state.get("pi-heartbeat").unwrap().is_visible_in_island());
        assert_eq!(state.get("pi-heartbeat").unwrap().last_heartbeat_at, Some(recovery_at));
    }

    #[test]
    fn explicit_pi_session_end_rejects_late_heartbeat() {
        let started_at = 2_000_000;
        let mut state = SessionState::default();
        state.apply(&AgentEvent::SessionStarted(live_started("pi-ended", AgentTool::Pi, started_at)));
        state.apply(&AgentEvent::SessionCompleted(SessionCompleted {
            session_id: "pi-ended".into(),
            summary: "Pi session ended.".into(),
            timestamp: started_at + 1_000,
            is_interrupt: None,
            is_session_end: Some(true),
        }));
        state.apply(&AgentEvent::SessionHeartbeat(SessionHeartbeat { session_id: "pi-ended".into(), timestamp: started_at + 2_000, recovery_session: None }));
        let s = state.get("pi-ended").unwrap();
        assert!(s.is_session_ended);
        assert!(!s.is_visible_in_island());
        assert_eq!(s.last_heartbeat_at, Some(started_at));
    }

    /// A restored Pi session (see `session_registry::TrackedSessionRecord::restorable_session`): reconnect grace instead of a heartbeat.
    fn restored_pi(tool: AgentTool, id: &str, restored_at: Millis, updated_at: Millis, phase: SessionPhase, summary: &str) -> AgentSession {
        let mut s = AgentSession::new(id, tool.display_name(), tool, phase, summary, updated_at);
        s.origin = Some(SessionOrigin::Live);
        s.is_hook_managed = true;
        s.heartbeat_reconnect_started_at = Some(restored_at);
        s
    }

    #[test]
    fn restored_pi_session_uses_reconnect_grace_until_heartbeat() {
        for tool in [AgentTool::Pi, AgentTool::OhMyPi] {
            let restored_at = 50_000_000;
            let updated_at = restored_at - 3_600_000;
            let id = format!("{}-restored", tool.raw_value());
            let restored = restored_pi(tool, &id, restored_at, updated_at, SessionPhase::Running, "Still working");
            assert!(!restored.is_process_alive);
            assert_eq!(restored.last_heartbeat_at, None);
            let mut state = SessionState::new(vec![restored]);

            // Within the reconnect window, stale updated_at must not expire the session.
            assert!(state.expire_stale_pi_heartbeats(restored_at).is_empty());
            assert!(state.get(&id).unwrap().is_visible_in_island());
            assert_eq!(state.get(&id).unwrap().phase, SessionPhase::Running);

            let heartbeat_at = restored_at + 12_000;
            state.apply(&AgentEvent::SessionHeartbeat(SessionHeartbeat { session_id: id.clone(), timestamp: heartbeat_at, recovery_session: None }));
            let live = state.get(&id).unwrap();
            assert_eq!(live.last_heartbeat_at, Some(heartbeat_at));
            assert_eq!(live.heartbeat_reconnect_started_at, None);
            assert!(live.is_hook_managed && live.is_process_alive);
            assert_eq!(live.phase, SessionPhase::Running);
            assert_eq!(live.summary, "Still working");
            assert_eq!(live.updated_at, updated_at);

            assert!(state.expire_stale_pi_heartbeats(heartbeat_at).is_empty());
            assert_eq!(state.expire_stale_pi_heartbeats(heartbeat_at + 1_000), set(&[id.as_str()]));
        }
    }

    #[test]
    fn restored_pi_session_expires_after_reconnect_grace_without_heartbeat() {
        let restored_at = 60_000_000;
        let restored = restored_pi(AgentTool::Pi, "pi-stale-restore", restored_at, restored_at - 120_000, SessionPhase::Running, "Orphaned");
        let mut state = SessionState::new(vec![restored]);
        assert!(state.expire_stale_pi_heartbeats(restored_at).is_empty());
        assert_eq!(state.expire_stale_pi_heartbeats(restored_at + 1_000), set(&["pi-stale-restore"]));
        let ended = state.get("pi-stale-restore").unwrap();
        assert!(ended.is_session_ended);
        assert!(!ended.is_process_alive);
        assert_eq!(ended.phase, SessionPhase::Completed);
        assert_eq!(ended.heartbeat_reconnect_started_at, None);
        assert!(!ended.is_visible_in_island());
    }

    #[test]
    fn mark_single_session_alive_clears_pi_reconnect_grace() {
        let restored_at = 70_000_000;
        let hook_at = restored_at + 5_000;
        let restored = restored_pi(AgentTool::OhMyPi, "omp-hook-alive", restored_at, restored_at - 30_000, SessionPhase::Completed, "Ready");
        let mut state = SessionState::new(vec![restored]);
        state.mark_single_session_alive("omp-hook-alive", hook_at);
        let live = state.get("omp-hook-alive").unwrap();
        assert_eq!(live.last_heartbeat_at, Some(hook_at));
        assert_eq!(live.heartbeat_reconnect_started_at, None);
        assert!(live.is_hook_managed && live.is_process_alive);
        assert_eq!(live.phase, SessionPhase::Completed);
    }

    #[test]
    fn resolves_user_actions_and_keeps_sessions_sorted_by_recency() {
        let started_at = 2_000_000;
        let mut approval = AgentSession::new("approval", "Needs approval", AgentTool::ClaudeCode, SessionPhase::WaitingForApproval, "Approve?", started_at + 20_000);
        approval.permission_request = Some(PermissionRequest::new("Run", "Run a command", "."));
        let mut question = AgentSession::new("question", "Needs answer", AgentTool::Codex, SessionPhase::WaitingForAnswer, "Pick one", started_at + 10_000);
        question.question_prompt = Some(QuestionPrompt::with_options("Which?", &["A", "B"]));
        let older = AgentSession::new("older", "Older session", AgentTool::ClaudeCode, SessionPhase::Running, "Working", started_at);
        let mut state = SessionState::new(vec![older, question, approval]);

        let ids = |s: &SessionState| s.sessions().iter().map(|x| x.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&state), vec!["approval", "question", "older"]);

        state.resolve_permission("approval", &PermissionResolution::allow_once(), started_at + 30_000);
        let a = state.get("approval").unwrap();
        assert_eq!(a.phase, SessionPhase::Running);
        assert!(a.permission_request.is_none());
        assert_eq!(a.summary, "Permission approved. Claude Code continued the tool.");

        state.answer_question("question", &QuestionPromptResponse::answer("A"), started_at + 40_000);
        let q = state.get("question").unwrap();
        assert_eq!(q.phase, SessionPhase::Running);
        assert_eq!(q.summary, "Answered: A");
        assert_eq!(ids(&state), vec!["question", "approval", "older"]);

        // a denial completes the session
        let mut denied = SessionState::new(vec![AgentSession::new("d", "d", AgentTool::Codex, SessionPhase::WaitingForApproval, "?", 1)]);
        denied.resolve_permission("d", &PermissionResolution::deny(), 2);
        assert_eq!(denied.get("d").unwrap().phase, SessionPhase::Completed);
        assert_eq!(denied.get("d").unwrap().summary, "Permission denied. Review the session in the terminal.");
    }

    /// A plain "running" update must not wipe an approval or question that is still open.
    #[test]
    fn running_update_keeps_pending_approval_and_question() {
        let mut state = SessionState::default();
        state.apply(&AgentEvent::SessionStarted(started("s", AgentTool::ClaudeCode, 1_000)));
        state.apply(&AgentEvent::PermissionRequested(PermissionRequested {
            session_id: "s".into(),
            request: PermissionRequest::new("Edit", "Edit file", "a.rs"),
            timestamp: 2_000,
        }));
        let running = |summary: &str, at| AgentEvent::ActivityUpdated(SessionActivityUpdated { session_id: "s".into(), summary: summary.into(), phase: SessionPhase::Running, timestamp: at });
        state.apply(&running("Still thinking", 3_000));
        let s = state.get("s").unwrap();
        assert_eq!(s.phase, SessionPhase::WaitingForApproval);
        assert!(s.permission_request.is_some());
        assert_eq!(s.summary, "Edit file");
        assert_eq!(s.updated_at, 3_000);

        // resolving it returns to running with the new summary
        state.apply(&AgentEvent::ActionableStateResolved(ActionableStateResolved { session_id: "s".into(), summary: "Resolved".into(), timestamp: 4_000 }));
        let s = state.get("s").unwrap();
        assert_eq!(s.phase, SessionPhase::Running);
        assert!(s.permission_request.is_none());
        // ... and a second resolve is a no-op
        state.apply(&AgentEvent::ActionableStateResolved(ActionableStateResolved { session_id: "s".into(), summary: "Again".into(), timestamp: 5_000 }));
        assert_eq!(state.get("s").unwrap().summary, "Resolved");

        state.apply(&AgentEvent::QuestionAsked(QuestionAsked { session_id: "s".into(), prompt: QuestionPrompt::with_options("Which?", &["A"]), timestamp: 6_000 }));
        state.apply(&running("Still thinking", 7_000));
        assert_eq!(state.get("s").unwrap().phase, SessionPhase::WaitingForAnswer);
        // a completion clears the request
        state.apply(&AgentEvent::SessionCompleted(SessionCompleted { session_id: "s".into(), summary: "Done".into(), timestamp: 8_000, is_interrupt: None, is_session_end: None }));
        let s = state.get("s").unwrap();
        assert_eq!(s.phase, SessionPhase::Completed);
        assert!(s.question_prompt.is_none() && !s.is_session_ended);
    }

    #[test]
    fn session_started_again_keeps_first_seen_and_resets_liveness() {
        let mut state = SessionState::default();
        state.apply(&AgentEvent::SessionStarted(live_started("s", AgentTool::ClaudeCode, 1_000)));
        state.apply(&AgentEvent::SessionCompleted(SessionCompleted { session_id: "s".into(), summary: "bye".into(), timestamp: 2_000, is_interrupt: None, is_session_end: Some(true) }));
        assert!(state.get("s").unwrap().is_session_ended);
        state.apply(&AgentEvent::SessionStarted(live_started("s", AgentTool::ClaudeCode, 9_000)));
        let s = state.get("s").unwrap();
        assert_eq!(s.first_seen_at, 1_000);
        assert_eq!(s.updated_at, 9_000);
        assert!(!s.is_session_ended && s.is_process_alive && s.is_hook_managed);
        assert_eq!(s.attachment_state, SessionAttachmentState::Attached);
    }

    #[test]
    fn empty_metadata_updates_clear_the_metadata() {
        let mut state = SessionState::default();
        state.apply(&AgentEvent::SessionStarted(started("s", AgentTool::ClaudeCode, 1_000)));
        let meta = ClaudeSessionMetadata { transcript_path: Some("/t.jsonl".into()), ..ClaudeSessionMetadata::default() };
        state.apply(&AgentEvent::ClaudeSessionMetadataUpdated(ClaudeSessionMetadataUpdated { session_id: "s".into(), claude_metadata: meta, timestamp: 2_000 }));
        assert_eq!(state.get("s").unwrap().tracking_transcript_path(), Some("/t.jsonl"));
        state.apply(&AgentEvent::ClaudeSessionMetadataUpdated(ClaudeSessionMetadataUpdated {
            session_id: "s".into(),
            claude_metadata: ClaudeSessionMetadata::default(),
            timestamp: 3_000,
        }));
        assert!(state.get("s").unwrap().claude_metadata.is_none());
    }

    #[test]
    fn codex_app_classification_upgrades_and_never_downgrades() {
        let mut state = SessionState::default();
        state.apply(&AgentEvent::SessionStarted(live_started("c", AgentTool::Codex, 1_000)));
        assert!(state.get("c").unwrap().is_hook_managed && !state.get("c").unwrap().is_codex_app_session);
        state.apply(&AgentEvent::JumpTargetUpdated(JumpTargetUpdated {
            session_id: "c".into(),
            jump_target: JumpTarget::new("Codex.app", "demo", "Codex"),
            timestamp: 2_000,
        }));
        let s = state.get("c").unwrap();
        assert!(s.is_codex_app_session && !s.is_hook_managed);
        state.apply(&AgentEvent::JumpTargetUpdated(JumpTargetUpdated {
            session_id: "c".into(),
            jump_target: JumpTarget::new("Terminal", "demo", "Codex"),
            timestamp: 3_000,
        }));
        assert!(state.get("c").unwrap().is_codex_app_session);

        // app-level liveness: alive set decides, no debounce counter
        state.mark_process_liveness(&set(&["c"]), true);
        assert!(state.get("c").unwrap().is_visible_in_island());
        let changed = state.mark_process_liveness(&set(&[]), false);
        assert_eq!(changed, set(&["c"]));
        assert!(!state.get("c").unwrap().is_visible_in_island());
    }

    #[test]
    fn non_hook_session_needs_two_missed_polls_and_remote_sessions_are_left_alone() {
        let mut plain = AgentSession::new("plain", "p", AgentTool::Codex, SessionPhase::Running, "", 1);
        plain.is_process_alive = true;
        let mut remote = AgentSession::new("remote", "r", AgentTool::ClaudeCode, SessionPhase::Running, "", 1);
        remote.is_remote = true;
        remote.is_hook_managed = true;
        remote.is_process_alive = true;
        let mut state = SessionState::new(vec![plain, remote]);
        assert!(state.mark_process_liveness(&set(&[]), false).is_empty());
        assert!(state.get("plain").unwrap().is_visible_in_island());
        assert_eq!(state.mark_process_liveness(&set(&[]), false), set(&["plain"]));
        assert!(!state.get("plain").unwrap().is_visible_in_island());
        assert!(state.get("remote").unwrap().is_visible_in_island());
        assert!(state.remove_invisible_sessions());
        assert_eq!(state.len(), 1);
        // found again: counter resets
        state.dismiss_session("remote", 5);
        assert!(!state.get("remote").unwrap().is_visible_in_island());
    }

    #[test]
    fn demo_and_attention_sessions_stay_visible() {
        let mut demo = AgentSession::new("demo", "d", AgentTool::Codex, SessionPhase::Completed, "", 1);
        demo.origin = Some(SessionOrigin::Demo);
        let waiting = AgentSession::new("w", "w", AgentTool::Codex, SessionPhase::WaitingForAnswer, "", 1);
        let gone = AgentSession::new("g", "g", AgentTool::Codex, SessionPhase::Running, "", 1);
        let mut state = SessionState::new(vec![demo, waiting, gone]);
        assert_eq!(state.live_session_count(), 2);
        assert_eq!(state.live_attention_count(), 1);
        assert_eq!(state.live_running_count(), 0);
        assert_eq!(state.running_count(), 1);
        assert_eq!(state.completed_count(), 1);
        assert!(state.remove_invisible_sessions());
        assert!(state.get("g").is_none());
    }

    #[test]
    fn reconcile_updates_report_changes_only() {
        let mut state = SessionState::new(vec![AgentSession::new("a", "a", AgentTool::Codex, SessionPhase::Running, "", 1)]);
        let mut att = HashMap::new();
        att.insert("a".to_string(), SessionAttachmentState::Attached);
        assert!(state.reconcile_attachment_states(&att));
        assert!(!state.reconcile_attachment_states(&att));
        assert!(state.get("a").unwrap().is_attached_to_terminal());
        let mut jt = HashMap::new();
        jt.insert("a".to_string(), JumpTarget::new("Ghostty", "w", "p"));
        jt.insert("missing".to_string(), JumpTarget::new("Ghostty", "w", "p"));
        assert!(state.reconcile_jump_targets(&jt));
        assert!(!state.reconcile_jump_targets(&jt));
    }

    #[test]
    fn titles_sort_naturally_when_dates_tie() {
        let a = AgentSession::new("1", "Session 10", AgentTool::Codex, SessionPhase::Running, "", 5);
        let b = AgentSession::new("2", "session 9", AgentTool::Codex, SessionPhase::Running, "", 5);
        let state = SessionState::new(vec![a, b]);
        let titles: Vec<String> = state.sessions().into_iter().map(|s| s.title).collect();
        assert_eq!(titles, vec!["session 9", "Session 10"]);
    }

    #[test]
    fn wire_names_follow_the_swift_codable_names() {
        let j = JumpTarget { terminal_tty: Some("/dev/ttys001".into()), warp_pane_uuid: Some("u".into()), codex_thread_id: Some("t".into()), terminal_session_id: Some("s".into()), ..JumpTarget::new("Ghostty", "w", "p") };
        let v = serde_json::to_value(&j).unwrap();
        assert_eq!(v["terminalTTY"], "/dev/ttys001");
        assert_eq!(v["warpPaneUUID"], "u");
        assert_eq!(v["codexThreadID"], "t");
        assert_eq!(v["terminalSessionID"], "s");
        assert_eq!(serde_json::from_value::<JumpTarget>(v).unwrap(), j);
        assert_eq!(serde_json::to_value(AgentTool::GeminiCli).unwrap(), "geminiCLI");
        assert_eq!(serde_json::to_value(SessionPhase::WaitingForApproval).unwrap(), "waitingForApproval");
        for t in AgentTool::ALL {
            assert_eq!(serde_json::to_value(t).unwrap(), t.raw_value());
        }
    }

    #[test]
    fn agent_type_mapping_round_trips_where_both_sides_have_the_agent() {
        for t in AgentTool::ALL {
            match t.to_agent_type() {
                Some(a) => assert_eq!(AgentTool::from_agent_type(a), Some(t)),
                None => assert_eq!(t, AgentTool::Qoder),
            }
        }
        assert_eq!(AgentTool::from_agent_type(AgentType::Cline), None);
    }

    #[test]
    fn pi_metadata_merge_anchors_initial_prompt_and_clears_the_tool() {
        let existing = PiSessionMetadata {
            initial_user_prompt: Some("first".into()),
            current_tool: Some("bash".into()),
            current_tool_input_preview: Some("ls".into()),
            model: Some("m1".into()),
            ..PiSessionMetadata::default()
        };
        let update = PiSessionMetadata { last_user_prompt: Some("second".into()), initial_user_prompt: Some("ignored".into()), ..PiSessionMetadata::default() };
        let merged = PiSessionMetadata::merged(Some(&existing), &update, true);
        assert_eq!(merged.initial_user_prompt.as_deref(), Some("first"));
        assert_eq!(merged.last_user_prompt.as_deref(), Some("second"));
        assert_eq!(merged.current_tool, None);
        assert_eq!(merged.current_tool_input_preview, None);
        assert_eq!(merged.model.as_deref(), Some("m1"));
        let kept = PiSessionMetadata::merged(Some(&existing), &update, false);
        assert_eq!(kept.current_tool.as_deref(), Some("bash"));
        let fresh = PiSessionMetadata::merged(None, &update, false);
        assert_eq!(fresh.initial_user_prompt.as_deref(), Some("ignored"));
        assert!(PiSessionMetadata::default().is_empty());
    }

    #[test]
    fn gemini_completion_body_drops_the_duplicated_trailing_copy() {
        let answer = "Updated the API query parameter guide with typed examples:\n- Added the recommended annotated syntax.\n- Added support for repeated query values.\n- Updated the snippets for Python 3.10+.";
        let body = format!("progress noise\n\n\n{}\n\n{}", answer, answer.replace("syntax.", "syntax ."));
        let mut s = AgentSession::new("g", "g", AgentTool::GeminiCli, SessionPhase::Completed, "", 1);
        s.gemini_metadata = Some(GeminiSessionMetadata {
            last_assistant_message: Some("fallback".into()),
            last_assistant_message_body: Some(body),
            ..GeminiSessionMetadata::default()
        });
        assert_eq!(s.completion_assistant_message_text().as_deref(), Some(answer));
        s.gemini_metadata.as_mut().unwrap().last_assistant_message_body = Some("   ".into());
        assert_eq!(s.completion_assistant_message_text().as_deref(), Some("fallback"));
        // other tools use the plain last assistant message
        let mut c = AgentSession::new("c", "c", AgentTool::Codex, SessionPhase::Completed, "", 1);
        c.codex_metadata = Some(CodexSessionMetadata { last_assistant_message: Some("done".into()), ..CodexSessionMetadata::default() });
        assert_eq!(c.completion_assistant_message_text().as_deref(), Some("done"));
    }

    #[test]
    fn presentation_accessors_follow_the_tool_priority() {
        let mut s = AgentSession::new("s", "s", AgentTool::ClaudeCode, SessionPhase::Running, "", 1);
        s.claude_metadata = Some(ClaudeSessionMetadata {
            current_tool: Some("Bash".into()),
            current_tool_input_preview: Some("npm test".into()),
            last_user_prompt: Some("fix it".into()),
            initial_user_prompt: Some("start".into()),
            transcript_path: Some("/c.jsonl".into()),
            ..ClaudeSessionMetadata::default()
        });
        assert_eq!(s.current_tool_name(), Some("Bash"));
        assert_eq!(s.current_command_preview_text(), Some("npm test"));
        assert_eq!(s.latest_user_prompt_text(), Some("fix it"));
        assert_eq!(s.initial_user_prompt_text(), Some("start"));
        assert_eq!(s.tracking_transcript_path(), Some("/c.jsonl"));
        assert_eq!(s.last_assistant_message_text(), None);
    }

    #[test]
    fn question_prompt_display_summary_joins_sorted_answers() {
        let mut r = QuestionPromptResponse::default();
        r.answers.insert("b".into(), "2".into());
        r.answers.insert("a".into(), "1".into());
        r.answers.insert("c".into(), String::new());
        assert_eq!(r.display_summary(), "a: 1 \u{b7} b: 2");
        assert_eq!(QuestionPromptResponse::answer("yes").display_summary(), "yes");
        let p = QuestionPrompt::with_questions(
            "t",
            vec![QuestionPromptItem { question: "q".into(), header: "h".into(), options: vec![QuestionOption::new("x"), QuestionOption::new("y")], multi_select: false }],
        );
        assert_eq!(p.options, vec!["x", "y"]);
    }
}
