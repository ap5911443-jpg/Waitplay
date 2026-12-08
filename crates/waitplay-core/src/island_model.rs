// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! What the island says about the agents, as pure data: Open Island's session presentation (`AgentSession+Presentation.swift`), the row
//! text of `IslandPanelView.swift`, the session list rules of `AppModel.swift` (which sessions are shown, in which order, grouped how),
//! the closed island's glyph mode, label and right slot (`V6NotchContent.swift`, `UnifiedBars.swift`) and the usage chips.
//!
//! Windows and macOS share it: the app turns what the bridge knows into [`IslandSession`]s, this module decides everything that is
//! shown, and the widget page only draws it. Times are milliseconds since the epoch and are passed in, so every rule is unit tested.

use crate::claude::{decode_hex_escaped, worktree_branch};
use crate::island_prefs::{Appearance, CenterLabel, RightSlot, SessionGroup, SessionSort};
use serde_json::{json, Value};
use std::collections::HashMap;

pub mod preview;

/// `collapsedDetailAgeThreshold` and `islandActivityThreshold`.
pub const COLLAPSED_DETAIL_AGE_MS: i64 = 20 * 60_000;
pub const ISLAND_ACTIVITY_MS: i64 = 20 * 60_000;
/// `AgentSession.staleCompletedDisplayThreshold`.
pub const STALE_COMPLETED_MS: i64 = 5 * 60_000;
/// How long a finished hook-managed session without a live process stays listed. Open Island hides it when its `SessionEnd` hook or the
/// process monitor says it is gone; the Vibe Play bridge keeps finished sessions, so the island lets them go after this long.
pub const FINISHED_RETENTION_MS: i64 = 60 * 60_000;
/// `agentsGridObservedSequenceLimit`.
pub const GRID_OBSERVED_LIMIT: usize = 512;

// ───────────────────────────────────────────────────────────────── agents

/// `AgentTool` (and the two agents Open Island does not know, Cline and Antigravity).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Tool {
    ClaudeCode,
    Codex,
    GeminiCli,
    OpenCode,
    Qoder,
    QwenCode,
    Factory,
    CodeBuddy,
    Cursor,
    KimiCli,
    GrokBuild,
    Pi,
    OhMyPi,
    ZCode,
    Hermes,
    Cline,
    Antigravity,
}

impl Tool {
    pub const ALL: [Tool; 17] = [
        Tool::ClaudeCode,
        Tool::Codex,
        Tool::GeminiCli,
        Tool::OpenCode,
        Tool::Qoder,
        Tool::QwenCode,
        Tool::Factory,
        Tool::CodeBuddy,
        Tool::Cursor,
        Tool::KimiCli,
        Tool::GrokBuild,
        Tool::Pi,
        Tool::OhMyPi,
        Tool::ZCode,
        Tool::Hermes,
        Tool::Cline,
        Tool::Antigravity,
    ];

    /// The Vibe Play agent id (`AgentType::as_str`) to the tool.
    pub fn from_agent(id: &str) -> Tool {
        match id {
            "claude-code" => Tool::ClaudeCode,
            "codex" => Tool::Codex,
            "gemini" => Tool::GeminiCli,
            "opencode" => Tool::OpenCode,
            "qoder" => Tool::Qoder,
            "qwen" => Tool::QwenCode,
            "factory" => Tool::Factory,
            "codebuddy" => Tool::CodeBuddy,
            "cursor" => Tool::Cursor,
            "kimi" => Tool::KimiCli,
            "grok" => Tool::GrokBuild,
            "pi" => Tool::Pi,
            "omp" => Tool::OhMyPi,
            "zcode" => Tool::ZCode,
            "hermes" => Tool::Hermes,
            "antigravity" => Tool::Antigravity,
            _ => Tool::Cline,
        }
    }

    pub fn agent_id(self) -> &'static str {
        match self {
            Tool::ClaudeCode => "claude-code",
            Tool::Codex => "codex",
            Tool::GeminiCli => "gemini",
            Tool::OpenCode => "opencode",
            Tool::Qoder => "qoder",
            Tool::QwenCode => "qwen",
            Tool::Factory => "factory",
            Tool::CodeBuddy => "codebuddy",
            Tool::Cursor => "cursor",
            Tool::KimiCli => "kimi",
            Tool::GrokBuild => "grok",
            Tool::Pi => "pi",
            Tool::OhMyPi => "omp",
            Tool::ZCode => "zcode",
            Tool::Hermes => "hermes",
            Tool::Cline => "cline",
            Tool::Antigravity => "antigravity",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Tool::ClaudeCode => "Claude Code",
            Tool::Codex => "Codex",
            Tool::GeminiCli => "Gemini CLI",
            Tool::OpenCode => "OpenCode",
            Tool::Qoder => "Qoder",
            Tool::QwenCode => "Qwen Code",
            Tool::Factory => "Factory",
            Tool::CodeBuddy => "CodeBuddy",
            Tool::Cursor => "Cursor",
            Tool::KimiCli => "Kimi CLI",
            Tool::GrokBuild => "Grok",
            Tool::Pi => "Pi",
            Tool::OhMyPi => "Oh My Pi",
            Tool::ZCode => "ZCode",
            Tool::Hermes => "Hermes",
            Tool::Cline => "Cline",
            Tool::Antigravity => "Antigravity",
        }
    }

    pub fn short_name(self) -> &'static str {
        match self {
            Tool::ClaudeCode => "CLAUDE",
            Tool::Codex => "CODEX",
            Tool::GeminiCli => "GEMINI",
            Tool::OpenCode => "OPENCODE",
            Tool::Qoder => "QODER",
            Tool::QwenCode => "QWEN",
            Tool::Factory => "FACTORY",
            Tool::CodeBuddy => "CODEBUDDY",
            Tool::Cursor => "CURSOR",
            Tool::KimiCli => "KIMI",
            Tool::GrokBuild => "GROK",
            Tool::Pi => "PI",
            Tool::OhMyPi => "OMP",
            Tool::ZCode => "ZCODE",
            Tool::Hermes => "HERMES",
            Tool::Cline => "CLINE",
            Tool::Antigravity => "ANTIGRAVITY",
        }
    }

    /// `brandColorHex`: the v6 design handoff's palette (Cline and Antigravity are Vibe Play's own picks).
    pub fn brand_color(self) -> &'static str {
        match self {
            Tool::ClaudeCode => "#d97742",
            Tool::Codex => "#4aa3df",
            Tool::Cursor => "#7a5cff",
            Tool::GeminiCli => "#42e86b",
            Tool::OpenCode => "#ffb547",
            Tool::Qoder => "#ff6b9f",
            Tool::QwenCode => "#c084fc",
            Tool::Factory => "#6e9fff",
            Tool::CodeBuddy => "#fca5a5",
            Tool::KimiCli => "#fde047",
            Tool::GrokBuild => "#22d3ee",
            Tool::Pi => "#a3e635",
            Tool::OhMyPi => "#f472b6",
            Tool::ZCode => "#2dd4bf",
            Tool::Hermes => "#38bdf8",
            Tool::Cline => "#fb923c",
            Tool::Antigravity => "#a78bfa",
        }
    }

    /// `completionReplyRecipientName`: who a reply typed into the completion card goes to.
    pub fn reply_recipient(self) -> &'static str {
        match self {
            Tool::ClaudeCode => "Claude",
            Tool::Codex => "Codex",
            Tool::GeminiCli => "Gemini",
            Tool::OpenCode => "OpenCode",
            Tool::Qoder => "Qoder",
            Tool::QwenCode => "Qwen Code",
            Tool::Factory => "Factory",
            Tool::CodeBuddy => "CodeBuddy",
            Tool::Cursor => "Cursor",
            Tool::KimiCli => "Kimi",
            Tool::GrokBuild => "Grok",
            Tool::Pi => "Pi",
            Tool::OhMyPi => "Oh My Pi",
            Tool::ZCode => "ZCode",
            Tool::Hermes => "Hermes",
            Tool::Cline => "Cline",
            Tool::Antigravity => "Antigravity",
        }
    }

    /// `agentBadgeTitle`: the small lowercase tag on a row.
    pub fn badge_title(self) -> String {
        match self {
            Tool::ClaudeCode => "claude".into(),
            Tool::GeminiCli => "gemini".into(),
            Tool::QwenCode => "qwen".into(),
            Tool::KimiCli => "kimi".into(),
            other => other.short_name().to_lowercase(),
        }
    }
}

// ───────────────────────────────────────────────────────────────── the session

/// `SessionPhase`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Phase {
    Running,
    WaitingForApproval,
    WaitingForAnswer,
    #[default]
    Completed,
}

impl Phase {
    pub fn requires_attention(self) -> bool {
        matches!(self, Phase::WaitingForApproval | Phase::WaitingForAnswer)
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Running => "running",
            Phase::WaitingForApproval => "approval",
            Phase::WaitingForAnswer => "question",
            Phase::Completed => "completed",
        }
    }
    /// `SessionPhase.displayName`.
    pub fn display_name(self) -> &'static str {
        match self {
            Phase::Running => "Running",
            Phase::WaitingForApproval => "Needs approval",
            Phase::WaitingForAnswer => "Needs answer",
            Phase::Completed => "Completed",
        }
    }
}

/// `IslandSessionPresence`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Presence {
    Running,
    Active,
    Inactive,
}

impl Presence {
    pub fn as_str(self) -> &'static str {
        match self {
            Presence::Running => "running",
            Presence::Active => "active",
            Presence::Inactive => "inactive",
        }
    }
}

/// `SpotlightActivityTone`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Live,
    Idle,
    Ready,
    Attention,
}

impl Tone {
    pub fn as_str(self) -> &'static str {
        match self {
            Tone::Live => "live",
            Tone::Idle => "idle",
            Tone::Ready => "ready",
            Tone::Attention => "attention",
        }
    }
}

/// `PermissionRequest`: what a permission card shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PermissionCard {
    pub id: String,
    pub summary: String,
    pub affected_path: String,
    pub tool_name: Option<String>,
    /// The agent's own "always allow" proposals, by label (the request answers with the index).
    pub suggestions: Vec<String>,
    /// What the agent can do beyond allow and deny (`always`, `bypass`), each with the words of its button; empty for an agent that only
    /// allows or denies.
    pub grants: Vec<GrantOffer>,
    /// A picture of the tool call (`preview::tool_preview`): the diff of an edit, the command, the arguments.
    pub preview: Option<Value>,
    /// `primaryActionTitle` / `secondaryActionTitle`: "Allow" / "Deny", for a plan "Approve plan" / "Keep planning".
    pub primary_title: String,
    pub secondary_title: String,
}

/// One thing a permission request can be allowed with besides plain "allow": `always` (a rule that stops the agent asking again) or
/// `bypass` (stop asking for the rest of the session). `suggestion` is the agent's own proposal the rule is (an index into
/// [`PermissionCard::suggestions`]), when it is one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GrantOffer {
    pub id: String,
    pub label: String,
    pub suggestion: Option<usize>,
}

/// `QuestionOption`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
    /// The submitted answer is the user's typed text, not the label (Claude's own "Other").
    pub allows_freeform: bool,
}

/// `QuestionPromptItem`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuestionItem {
    pub question: String,
    pub header: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

/// `QuestionPrompt`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuestionCard {
    pub id: String,
    pub title: String,
    pub options: Vec<String>,
    pub questions: Vec<QuestionItem>,
}

/// `ClaudeSubagentInfo`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subagent {
    pub id: String,
    pub agent_type: Option<String>,
    pub description: Option<String>,
    pub started_at: Option<i64>,
    /// A finished subagent has said what it did.
    pub summary: Option<String>,
}

/// `ClaudeTaskInfo.Status`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskStatus {
    Pending,
    InProgress,
    Completed,
}

impl TaskStatus {
    pub fn parse(s: &str) -> TaskStatus {
        match s {
            "completed" => TaskStatus::Completed,
            "in_progress" => TaskStatus::InProgress,
            _ => TaskStatus::Pending,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::InProgress => "in_progress",
            TaskStatus::Completed => "completed",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub status: TaskStatus,
}

/// `AgentSession`, reduced to what the island shows. Every text is what the agent said, untrimmed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IslandSession {
    pub id: String,
    /// Vibe Play's agent id (`claude-code`).
    pub agent: String,
    pub title: String,
    pub phase: Phase,
    /// The agent's task ended in an error (the bridge's FAILED): shown as an error card; the phase is Completed.
    pub failed: bool,
    pub summary: String,
    pub initial_prompt: Option<String>,
    pub latest_prompt: Option<String>,
    pub last_assistant_message: Option<String>,
    pub current_tool: Option<String>,
    pub command_preview: Option<String>,
    pub permission: Option<PermissionCard>,
    pub question: Option<QuestionCard>,
    /// `jumpTarget.workspaceName`, `.workingDirectory` and `.terminalApp`; the terminal is `None` while the terminal is not known.
    pub workspace_name: Option<String>,
    pub working_dir: Option<String>,
    pub terminal_app: Option<String>,
    /// `claudeMetadata.worktreeBranch` (the branch the hook reported).
    pub branch: Option<String>,
    pub updated_at: i64,
    pub first_seen_at: i64,
    /// When the current task began.
    pub started_at: Option<i64>,
    pub last_task_ms: Option<i64>,
    pub process_alive: bool,
    pub hook_managed: bool,
    pub ended: bool,
    pub demo: bool,
    pub remote: bool,
    pub subagents: Vec<Subagent>,
    pub tasks: Vec<Task>,
    pub transcript_path: Option<String>,
    /// `monitoring.liveAttachmentKey`: sessions that share it are one terminal; only the first is listed.
    pub attachment_key: Option<String>,
    /// The agent's terminal can be typed into (the app decides: `text_send::session_can_reply`).
    pub can_reply: bool,
    pub last_error: Option<String>,
    pub permission_mode: Option<String>,
    /// The model the agent says it runs (`claude-opus-4`), shown as a chip on the row; `None` while the agent has not said.
    pub model: Option<String>,
}

fn trimmed(s: &str) -> &str {
    s.trim()
}

fn non_empty(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(trimmed).filter(|t| !t.is_empty())
}

/// The characters of a title before a "·" ("Codex · worktree" is "worktree").
fn title_workspace(title: &str) -> String {
    let t = trimmed(title);
    let mut it = t.splitn(2, '\u{b7}');
    let first = it.next().unwrap_or("");
    match it.next() {
        Some(rest) if !trimmed(rest).is_empty() => {
            let _ = first;
            decode_hex_escaped(trimmed(rest))
        }
        _ => decode_hex_escaped(t),
    }
}

/// `currentToolDisplayName(for:)`.
pub fn current_tool_display_name(tool: &str) -> String {
    match tool {
        "exec_command" | "Bash" => "Bash".into(),
        "AskUserQuestion" | "request_user_input" => "Question".into(),
        "ExitPlanMode" | "update_plan" => "Plan".into(),
        "apply_patch" => "Patch".into(),
        "write_stdin" => "Input".into(),
        "web_search" | "tool_search" => "Search".into(),
        "image_generation" | "view_image" => "Image".into(),
        "context_compaction" => "Compact".into(),
        "spawn_agent" => "Subagent".into(),
        other => humanized_tool_name(other),
    }
}

/// `humanizedToolName`: "mcp__github_get_pr" style names read as words, a few acronyms stay upper case.
fn humanized_tool_name(tool: &str) -> String {
    let t = trimmed(tool);
    let without_private = t.trim_start_matches('_');
    let pieces: Vec<String> = without_private
        .split('_')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let upper = p.to_uppercase();
            if ["API", "CI", "ID", "PR", "URL"].contains(&upper.as_str()) {
                return upper;
            }
            let mut chars = p.chars();
            match chars.next() {
                Some(c) => c.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase(),
                None => String::new(),
            }
        })
        .collect();
    let label = pieces.join(" ");
    if label.is_empty() {
        tool.to_string()
    } else {
        label
    }
}

impl IslandSession {
    pub fn tool(&self) -> Tool {
        Tool::from_agent(&self.agent)
    }

    /// `isSubagentSession`: a worktree agent is listed under its parent, not as a row of its own.
    pub fn is_subagent_session(&self) -> bool {
        self.transcript_path.as_deref().is_some_and(|p| p.contains("/subagents/") || p.contains("\\subagents\\"))
    }

    /// `isVisibleInIsland`.
    pub fn is_visible(&self, now: i64) -> bool {
        if self.demo || self.phase.requires_attention() {
            return true;
        }
        if self.hook_managed {
            // finished sessions are not kept for ever (see `FINISHED_RETENTION_MS`)
            return !self.ended && (self.process_alive || self.phase != Phase::Completed || now - self.updated_at <= FINISHED_RETENTION_MS);
        }
        self.process_alive
    }

    pub fn activity_date(&self) -> i64 {
        self.updated_at
    }

    // ── spotlight text

    pub fn spotlight_primary_text(&self) -> String {
        if let Some(r) = &self.permission {
            return r.summary.clone();
        }
        if let Some(q) = &self.question {
            return q.title.clone();
        }
        if let Some(m) = non_empty(&self.last_assistant_message) {
            return m.to_string();
        }
        self.summary.clone()
    }

    pub fn spotlight_secondary_text(&self) -> Option<String> {
        if let Some(r) = &self.permission {
            return (!r.affected_path.is_empty()).then(|| r.affected_path.clone());
        }
        if let Some(tool) = self.display_current_tool_name() {
            return Some(if self.phase == Phase::Completed { self.summary.clone() } else { format!("Running {}", tool) });
        }
        if trimmed(&self.spotlight_primary_text()) == trimmed(&self.summary) {
            return None;
        }
        Some(self.summary.clone())
    }

    pub fn display_current_tool_name(&self) -> Option<String> {
        non_empty(&self.current_tool).map(current_tool_display_name)
    }

    pub fn status_label(&self) -> String {
        match self.phase {
            Phase::Running => match self.display_current_tool_name() {
                Some(t) => format!("Live \u{b7} {}", t),
                None => "Live".into(),
            },
            Phase::WaitingForApproval => "Approval".into(),
            Phase::WaitingForAnswer => "Question".into(),
            Phase::Completed => if self.terminal_app.is_some() { "Idle" } else { "Completed" }.into(),
        }
    }

    pub fn terminal_label(&self) -> Option<String> {
        let t = self.terminal_app.as_ref()?;
        Some(format!("{} \u{b7} {}", t, self.workspace_name.as_deref().unwrap_or("")))
    }

    pub fn terminal_badge(&self) -> Option<String> {
        self.terminal_app.clone()
    }

    /// `spotlightWorkspaceName`.
    pub fn workspace(&self) -> String {
        if let Some(w) = self.workspace_name.as_deref().map(trimmed).filter(|w| !w.is_empty()) {
            return decode_hex_escaped(w);
        }
        title_workspace(&self.title)
    }

    /// `spotlightWorktreeBranch`: no file system access (it runs on every layout): what the hook said, else the worktree folder's name.
    pub fn worktree_branch(&self) -> Option<String> {
        if let Some(b) = non_empty(&self.branch) {
            return Some(b.to_string());
        }
        let dir = non_empty(&self.working_dir)?;
        worktree_branch(dir)
    }

    pub fn subagent_label(&self) -> Option<String> {
        (!self.subagents.is_empty()).then(|| format!("Subagents ({})", self.subagents.len()))
    }

    fn initial_prompt_text(&self) -> Option<&str> {
        non_empty(&self.initial_prompt)
    }
    fn latest_prompt_text(&self) -> Option<&str> {
        non_empty(&self.latest_prompt)
    }

    /// `spotlightHeadlinePromptText`: the session's topic, not its latest prompt.
    pub fn headline_prompt_text(&self) -> Option<String> {
        self.initial_prompt_text().or(self.latest_prompt_text()).map(str::to_string)
    }

    /// `spotlightHeadlineText`: "workspace (branch) · first prompt".
    pub fn headline_text(&self) -> String {
        let workspace = self.workspace();
        let mut headline = workspace.clone();
        if let Some(b) = self.worktree_branch() {
            headline = format!("{} ({})", headline, b);
        }
        match self.headline_prompt_text() {
            None => headline,
            Some(p) if workspace == "/" => p,
            Some(p) => format!("{} \u{b7} {}", headline, p),
        }
    }

    pub fn prompt_text(&self) -> Option<String> {
        self.latest_prompt_text().map(str::to_string)
    }

    /// `spotlightPromptLineText`: "You: <latest prompt>", only while there are detail lines to show.
    pub fn prompt_line_text(&self, now: i64) -> Option<String> {
        if !self.shows_detail_lines(now) {
            return None;
        }
        self.latest_prompt_text().map(|p| format!("You: {}", p))
    }

    /// `notificationHeaderPromptLineText`: a finished task has no prompt line in the card header.
    pub fn notification_header_prompt_line(&self, now: i64) -> Option<String> {
        if self.phase == Phase::Completed {
            return None;
        }
        self.prompt_line_text(now)
    }

    fn running_activity_text(&self) -> Option<String> {
        let tool = non_empty(&self.current_tool)?;
        let label = current_tool_display_name(tool);
        match non_empty(&self.command_preview) {
            Some(p) => Some(format!("{} {}", label, p)),
            None => Some(label),
        }
    }

    /// `spotlightActivityLineText`.
    pub fn activity_line_text(&self, now: i64) -> Option<String> {
        if !self.shows_detail_lines(now) {
            return None;
        }
        if let Some(r) = self.permission.as_ref().map(|r| trimmed(&r.summary)).filter(|s| !s.is_empty()) {
            return Some(r.to_string());
        }
        if let Some(q) = self.question.as_ref().map(|q| trimmed(&q.title)).filter(|s| !s.is_empty()) {
            return Some(q.to_string());
        }
        Some(match self.phase {
            Phase::Running => match self.running_activity_text() {
                Some(a) => a,
                None => if self.prompt_line_text(now).is_none() { "Running" } else { "Thinking" }.to_string(),
            },
            Phase::WaitingForApproval => self.permission.as_ref().map(|r| trimmed(&r.summary).to_string()).unwrap_or_else(|| "Approval needed".into()),
            Phase::WaitingForAnswer => self.question.as_ref().map(|q| trimmed(&q.title).to_string()).unwrap_or_else(|| "Answer needed".into()),
            Phase::Completed => match non_empty(&self.last_assistant_message) {
                Some(m) => m.to_string(),
                None => if self.terminal_app.is_some() { "Ready" } else { "Completed" }.to_string(),
            },
        })
    }

    pub fn activity_tone(&self) -> Tone {
        if self.phase.requires_attention() {
            return Tone::Attention;
        }
        match self.phase {
            Phase::Running => Tone::Live,
            Phase::Completed => {
                if non_empty(&self.last_assistant_message).is_some() {
                    Tone::Idle
                } else {
                    Tone::Ready
                }
            }
            _ => Tone::Attention,
        }
    }

    /// `spotlightShowsDetailLines(at:)`.
    pub fn shows_detail_lines(&self, now: i64) -> bool {
        if self.phase == Phase::Running || self.phase.requires_attention() {
            return true;
        }
        if now - self.activity_date() >= COLLAPSED_DETAIL_AGE_MS {
            return false;
        }
        self.latest_prompt_text().is_some() || non_empty(&self.last_assistant_message).is_some()
    }

    /// `spotlightAgeBadge`: "now", "5m", "2h", "3d".
    pub fn age_badge(&self, now: i64) -> String {
        let age = ((now - self.activity_date()) / 1000).max(0);
        if age < 60 {
            "now".into()
        } else if age < 3_600 {
            format!("{}m", (age / 60).max(1))
        } else if age < 86_400 {
            format!("{}h", (age / 3_600).max(1))
        } else {
            format!("{}d", (age / 86_400).max(1))
        }
    }

    /// The age slot of a row: the age, or "idle" for a finished session that has been quiet for a long time.
    pub fn age_label(&self, now: i64, inactive: bool) -> String {
        if inactive && self.phase == Phase::Completed {
            "idle".into()
        } else {
            self.age_badge(now)
        }
    }

    /// The hover text of the age slot: how long ago the session last did something.
    pub fn age_title(&self, now: i64) -> String {
        let age = self.age_badge(now);
        if age == "now" {
            "Active just now".into()
        } else {
            format!("Last activity {} ago", age)
        }
    }

    /// `islandPresence(at:)`.
    pub fn presence(&self, now: i64) -> Presence {
        if self.phase == Phase::Running {
            return Presence::Running;
        }
        if self.phase.requires_attention() {
            return Presence::Active;
        }
        if now - self.activity_date() <= ISLAND_ACTIVITY_MS {
            return Presence::Active;
        }
        Presence::Inactive
    }

    /// `isStaleCompletedForIsland`: a finished row older than the threshold folds into the low-priority look. `None` is "never".
    pub fn is_stale_completed(&self, now: i64, threshold: Option<i64>) -> bool {
        self.phase == Phase::Completed && threshold.is_some_and(|t| now - self.activity_date() >= t)
    }

    // ── what the cards say (IslandPanelView.swift)

    /// `completionMessageText`: what the agent answered, else its summary unless that is just the word "Completed".
    pub fn completion_message_text(&self) -> String {
        if let Some(m) = non_empty(&self.last_assistant_message) {
            return m.to_string();
        }
        let s = trimmed(&self.summary);
        if s == Phase::Completed.display_name() {
            String::new()
        } else {
            s.to_string()
        }
    }

    /// `commandPreviewText`: "$ <command>" while a tool runs, else what the permission asks, else the summary.
    pub fn command_preview_text(&self) -> String {
        if let Some(p) = non_empty(&self.command_preview) {
            return format!("$ {}", p);
        }
        match &self.permission {
            Some(r) => trimmed(&r.summary).to_string(),
            None => trimmed(&self.summary).to_string(),
        }
    }

    /// `commandLabel`.
    pub fn command_label(&self) -> String {
        match self.current_tool.as_deref() {
            Some(t) => current_tool_display_name(t),
            None => "Command".into(),
        }
    }

    /// `runningDetailText`: the box under a running row.
    pub fn running_detail_text(&self, now: i64) -> Option<String> {
        if let Some(p) = non_empty(&self.command_preview) {
            return Some(format!("$ {}", p));
        }
        if let Some(a) = self.activity_line_text(now).map(|a| trimmed(&a).to_string()).filter(|a| !a.is_empty()) {
            return Some(a);
        }
        let s = trimmed(&self.summary);
        (!s.is_empty()).then(|| s.to_string())
    }

    /// `notificationWorkspaceHeadlineText`: "workspace (branch)" for a finished task's card.
    pub fn notification_workspace_headline(&self) -> String {
        let workspace = self.workspace();
        let title = if trimmed(&workspace).is_empty() { self.tool().display_name().to_string() } else { trimmed(&workspace).to_string() };
        match self.worktree_branch().map(|b| trimmed(&b).to_string()).filter(|b| !b.is_empty()) {
            Some(b) => format!("{} ({})", title, b),
            None => title,
        }
    }

    /// `notificationCompletedPromptLineText`.
    pub fn notification_completed_prompt_line(&self) -> Option<String> {
        self.latest_prompt_text().or(self.initial_prompt_text()).map(|p| format!("You: {}", p))
    }

    /// The headline of a row, for the list or for a notification card (`summaryHeadlineText`).
    pub fn row_headline(&self, notification: bool) -> String {
        if notification && self.phase == Phase::Completed {
            self.notification_workspace_headline()
        } else {
            self.headline_text()
        }
    }

    /// The prompt line under the headline (`summaryPromptLineText`); `expanded` is the user's own "show details" on an old row.
    pub fn row_prompt_line(&self, notification: bool, expanded: bool, now: i64) -> Option<String> {
        if notification {
            return if self.phase == Phase::Completed { self.notification_completed_prompt_line() } else { self.notification_header_prompt_line(now) };
        }
        self.prompt_line_text(now).or_else(|| if expanded { self.latest_prompt_text().map(|p| format!("You: {}", p)) } else { None })
    }

    /// What the row says after "workspace (branch) ·": what the session needs or does right now. `inactive`: a finished session that has been quiet for a long time ("Completed earlier").
    pub fn row_status_text(&self, now: i64, can_reply: bool, inactive: bool) -> String {
        match self.phase {
            Phase::WaitingForApproval => {
                let tool = self.permission.as_ref().and_then(|p| non_empty(&p.tool_name)).map(current_tool_display_name);
                match tool {
                    Some(t) => format!("Approve {}", t),
                    None => "Approval needed".into(),
                }
            }
            Phase::WaitingForAnswer => "Waiting for answer".into(),
            Phase::Running => match self.activity_line_text(now).map(|a| trimmed(&a).to_string()).filter(|a| !a.is_empty()) {
                Some(a) => a,
                None => "Running".into(),
            },
            Phase::Completed if self.failed => "Failed".into(),
            Phase::Completed if inactive => "Completed earlier".into(),
            Phase::Completed if can_reply => "Reply available".into(),
            Phase::Completed => "Completed".into(),
        }
    }

    /// `notificationCardIdentity`: a card with another identity is a new card (it animates in again, its fields start empty).
    pub fn card_identity(&self) -> String {
        match self.phase {
            Phase::WaitingForApproval => format!("{}|approval|{}", self.id, self.permission.as_ref().map_or("none", |p| p.id.as_str())),
            Phase::WaitingForAnswer => format!("{}|question|{}", self.id, self.question.as_ref().map_or("none", |q| q.id.as_str())),
            Phase::Completed => format!("{}|completed|{}", self.id, self.updated_at),
            Phase::Running => format!("{}|running", self.id),
        }
    }

    /// `estimatedIslandRowHeight`'s counts, for the panel's size budget (rows, not pixels: the page measures itself).
    pub fn detail_line_count(&self, now: i64) -> usize {
        let mut n = 1;
        if self.presence(now) == Presence::Inactive {
            return n;
        }
        n += self.prompt_line_text(now).is_some() as usize + self.activity_line_text(now).is_some() as usize;
        if !self.subagents.is_empty() {
            n += 1 + self.subagents.len();
        }
        if !self.tasks.is_empty() {
            n += 1 + self.tasks.len();
        }
        n
    }
}

/// `taskSummary`: how many tasks are done, in progress and waiting.
pub fn task_counts(tasks: &[Task]) -> (usize, usize, usize) {
    let c = |s: TaskStatus| tasks.iter().filter(|t| t.status == s).count();
    (c(TaskStatus::Completed), c(TaskStatus::InProgress), c(TaskStatus::Pending))
}

/// `subagentElapsed`: "42s", "3m 5s".
pub fn subagent_elapsed(since: i64, now: i64) -> String {
    let seconds = ((now - since) / 1000).max(0);
    if seconds < 60 {
        format!("{}s", seconds)
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

// ───────────────────────────────────────────────────────────────── the session list

/// `localizedStandardCompare`: case-insensitive, runs of digits compare as numbers ("session 2" before "session 10").
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let mut n = String::new();
                while let Some(&c) = x.peek().filter(|c| c.is_ascii_digit()) {
                    n.push(c);
                    x.next();
                }
                let mut m = String::new();
                while let Some(&d) = y.peek().filter(|d| d.is_ascii_digit()) {
                    m.push(d);
                    y.next();
                }
                let (n, m) = (n.trim_start_matches('0'), m.trim_start_matches('0'));
                let ord = n.len().cmp(&m.len()).then_with(|| n.cmp(m));
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(&d);
                }
                x.next();
                y.next();
            }
        }
    }
}

/// `displayPriority(for:now:)`: what puts a session first in the list.
pub fn display_priority(s: &IslandSession, now: i64, stale: Option<i64>) -> i32 {
    let mut score = 0;
    let presence = s.presence(now);
    if s.process_alive {
        score += if presence == Presence::Inactive { 3_000 } else { 12_000 };
    } else if s.demo || s.phase.requires_attention() {
        score += 6_000;
    }
    if s.phase.requires_attention() {
        score += 10_000;
    }
    if non_empty(&s.current_tool).is_some() {
        score += 6_000;
    }
    if s.terminal_app.is_some() {
        score += 4_000;
    }
    score += match s.phase {
        Phase::Running => 2_000,
        Phase::WaitingForApproval => 1_500,
        Phase::WaitingForAnswer => 1_200,
        Phase::Completed => 600,
    };
    if s.is_stale_completed(now, stale) {
        score -= 900;
    }
    let age = (now - s.activity_date()) / 1000;
    score += match age {
        i64::MIN..=119 => 500,
        120..=899 => 250,
        900..=3_599 => 120,
        3_600..=21_599 => 40,
        _ => 0,
    };
    score
}

/// `computeSessionBuckets`: the sessions the island lists (best first) and the others. A subagent is never listed on its own, and
/// sessions that share a terminal are one row (the best of them).
pub fn session_buckets(sessions: &[IslandSession], now: i64, stale: Option<i64>) -> (Vec<usize>, Vec<usize>) {
    let mut ranked: Vec<usize> = (0..sessions.len()).collect();
    ranked.sort_by(|&a, &b| {
        let (sa, sb) = (&sessions[a], &sessions[b]);
        let (pa, pb) = (display_priority(sa, now, stale), display_priority(sb, now, stale));
        pb.cmp(&pa).then_with(|| sb.activity_date().cmp(&sa.activity_date())).then_with(|| natural_cmp(&sa.title, &sb.title)).then_with(|| sa.id.cmp(&sb.id))
    });
    let mut primary = Vec::new();
    let mut claimed: Vec<&str> = Vec::new();
    for &i in &ranked {
        let s = &sessions[i];
        if !s.is_visible(now) || s.is_subagent_session() {
            continue;
        }
        if let Some(key) = s.attachment_key.as_deref() {
            if claimed.contains(&key) {
                continue;
            }
            claimed.push(key);
        }
        primary.push(i);
    }
    let overflow = ranked.into_iter().filter(|i| !primary.contains(i) && !sessions[*i].is_subagent_session()).collect();
    (primary, overflow)
}

/// `IslandSessionSection`.
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub id: String,
    /// A text, or a key of the form `island.section.*` that the page translates.
    pub title: String,
    pub sessions: Vec<usize>,
}

/// `sortIslandSessions`.
pub fn sort_sessions(sessions: &[IslandSession], list: Vec<usize>, sort: SessionSort) -> Vec<usize> {
    match sort {
        SessionSort::Attention => list,
        SessionSort::LastUpdate => {
            let mut l = list;
            l.sort_by(|&a, &b| {
                let (sa, sb) = (&sessions[a], &sessions[b]);
                sb.activity_date().cmp(&sa.activity_date()).then_with(|| natural_cmp(&sa.title, &sb.title)).then_with(|| sa.id.cmp(&sb.id))
            });
            l
        }
    }
}

/// `projectGroupName(for:)`.
pub fn project_group_name(s: &IslandSession) -> String {
    if let Some(w) = s.workspace_name.as_deref().map(trimmed).filter(|w| !w.is_empty()) {
        return w.to_string();
    }
    let t = trimmed(&s.title);
    if t.is_empty() {
        return s.tool().display_name().to_string();
    }
    match t.splitn(2, '\u{b7}').map(trimmed).last() {
        Some(last) if !last.is_empty() => last.to_string(),
        _ => t.to_string(),
    }
}

/// `islandSessionSections`: the listed sessions in order, grouped as chosen.
pub fn sections(sessions: &[IslandSession], primary: &[usize], app: &Appearance, now: i64) -> Vec<Section> {
    let sorted = sort_sessions(sessions, primary.to_vec(), app.session_sort);
    let stale = app.completed_stale_threshold.ms();
    match app.session_group {
        SessionGroup::None => vec![Section { id: "all".into(), title: "island.section.sessions".into(), sessions: sorted }],
        SessionGroup::State => {
            let defs: [(&str, &str, Box<dyn Fn(&IslandSession) -> bool>); 5] = [
                ("approval", "island.section.needsApproval", Box::new(|s| s.phase == Phase::WaitingForApproval)),
                ("answer", "island.section.needsAnswer", Box::new(|s| s.phase == Phase::WaitingForAnswer)),
                ("running", "island.section.inProgress", Box::new(|s| s.phase == Phase::Running)),
                ("done", "island.section.justDone", Box::new(move |s| s.phase == Phase::Completed && !s.is_stale_completed(now, stale))),
                ("idle", "island.section.idle", Box::new(move |s| s.phase == Phase::Completed && s.is_stale_completed(now, stale))),
            ];
            defs.iter()
                .filter_map(|(id, title, include)| {
                    let list: Vec<usize> = sorted.iter().copied().filter(|&i| include(&sessions[i])).collect();
                    (!list.is_empty()).then(|| Section { id: format!("state-{}", id), title: title.to_string(), sessions: list })
                })
                .collect()
        }
        SessionGroup::Agent => Tool::ALL
            .iter()
            .filter_map(|t| {
                let list: Vec<usize> = sorted.iter().copied().filter(|&i| sessions[i].tool() == *t).collect();
                (!list.is_empty()).then(|| Section { id: format!("agent-{}", t.agent_id()), title: t.display_name().to_string(), sessions: list })
            })
            .collect(),
        SessionGroup::Project => {
            let mut names: Vec<String> = sorted.iter().map(|&i| project_group_name(&sessions[i])).collect();
            names.sort_by(|a, b| natural_cmp(a, b));
            names.dedup();
            names
                .into_iter()
                .filter_map(|name| {
                    let list: Vec<usize> = sorted.iter().copied().filter(|&i| project_group_name(&sessions[i]) == name).collect();
                    (!list.is_empty()).then(|| Section { id: format!("project-{}", name), title: name, sessions: list })
                })
                .collect()
        }
    }
}

/// `SessionOverviewItem`: the counts in the list's header ("5 sessions · 1 waiting · 2 running").
#[derive(Clone, Debug, PartialEq)]
pub struct OverviewItem {
    pub id: &'static str,
    pub count: usize,
}

/// `sessionOverviewItems`: the total always, the others only when not zero. A finished session that is stale or inactive is idle.
pub fn overview_items(sessions: &[IslandSession], list: &[usize], stale: Option<i64>, now: i64) -> Vec<OverviewItem> {
    if list.is_empty() {
        return Vec::new();
    }
    let of = |f: &dyn Fn(&IslandSession) -> bool| list.iter().filter(|&&i| f(&sessions[i])).count();
    let idle_item = |s: &IslandSession| s.phase == Phase::Completed && (s.is_stale_completed(now, stale) || s.presence(now) == Presence::Inactive);
    let items = [
        OverviewItem { id: "total", count: list.len() },
        OverviewItem { id: "waiting", count: of(&|s| s.phase.requires_attention()) },
        OverviewItem { id: "running", count: of(&|s| s.phase == Phase::Running) },
        OverviewItem { id: "done", count: of(&|s| s.phase == Phase::Completed && !idle_item(s)) },
        OverviewItem { id: "idle", count: of(&idle_item) },
    ];
    items.into_iter().filter(|i| i.id == "total" || i.count > 0).collect()
}

// ───────────────────────────────────────────────────────────────── the closed island

/// `UnifiedBars.Mode`: waiting beats running; everything else is idle.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarsMode {
    Idle,
    Running,
    Waiting,
}

impl BarsMode {
    pub fn as_str(self) -> &'static str {
        match self {
            BarsMode::Idle => "idle",
            BarsMode::Running => "running",
            BarsMode::Waiting => "waiting",
        }
    }
}

pub fn closed_mode(sessions: &[IslandSession], listed: &[usize]) -> BarsMode {
    if listed.iter().any(|&i| sessions[i].phase.requires_attention()) {
        BarsMode::Waiting
    } else if listed.iter().any(|&i| sessions[i].phase == Phase::Running) {
        BarsMode::Running
    } else {
        BarsMode::Idle
    }
}

/// `islandClosedSpotlight`: the session the closed island talks about.
pub fn closed_spotlight(sessions: &[IslandSession], listed: &[usize]) -> Option<usize> {
    listed
        .iter()
        .copied()
        .find(|&i| sessions[i].phase.requires_attention())
        .or_else(|| listed.iter().copied().find(|&i| sessions[i].phase == Phase::Running))
        .or_else(|| listed.first().copied())
}

/// `islandClosedLabel`.
pub fn closed_label(sessions: &[IslandSession], listed: &[usize], label: CenterLabel) -> Option<String> {
    if label == CenterLabel::Off {
        return None;
    }
    let s = &sessions[closed_spotlight(sessions, listed)?];
    match label {
        CenterLabel::Off => None,
        CenterLabel::SessionName => {
            let w = s.workspace_name.clone().unwrap_or_default();
            if !w.is_empty() {
                return Some(w);
            }
            Some(if s.title.is_empty() { s.tool().display_name().to_string() } else { s.title.clone() })
        }
        CenterLabel::AgentAction => match s.display_current_tool_name() {
            Some(a) if !a.is_empty() => Some(format!("{} \u{b7} {}", s.tool().display_name(), a)),
            _ => Some(s.tool().display_name().to_string()),
        },
    }
}

/// What a closed top bar says while no centre label is chosen and a listed session needs the user: "Approve Bash" for a permission,
/// "Question" for a question (the session the closed island spotlights).
pub fn waiting_label(sessions: &[IslandSession], listed: &[usize]) -> Option<String> {
    let s = &sessions[closed_spotlight(sessions, listed)?];
    match s.phase {
        Phase::WaitingForApproval => Some(s.row_status_text(0, false, false)),
        Phase::WaitingForAnswer => Some("Question".into()),
        _ => None,
    }
}

/// `AgentGridCellState`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GridState {
    Running,
    Idle,
    Waiting,
}

impl GridState {
    pub fn as_str(self) -> &'static str {
        match self {
            GridState::Running => "running",
            GridState::Idle => "idle",
            GridState::Waiting => "waiting",
        }
    }
}

/// `AgentGridCell`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GridCell {
    Session { color: &'static str, state: GridState },
    Overflow(usize),
}

/// `IslandRightSlotContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RightSlotContent {
    Count(usize),
    Agents(Vec<GridCell>),
}

/// `balancedRows`: the per-row cell counts of the agents grid, hand-tuned for 1 to 9 so the matrix reads as a shape.
pub fn balanced_rows(n: usize) -> Vec<usize> {
    match n {
        0 => vec![],
        1 => vec![1],
        2 => vec![2],
        3 => vec![3],
        4 => vec![2, 2],
        5 => vec![3, 2],
        6 => vec![3, 3],
        7 => vec![4, 3],
        8 => vec![4, 4],
        9 => vec![3, 3, 3],
        _ => vec![4, 4],
    }
}

/// `cellGeometry`: (cell, gap, radius) in points; the cells shrink when the matrix needs three rows.
pub fn cell_geometry(rows: usize) -> (f32, f32, f32) {
    if rows >= 3 {
        (6.0, 1.5, 1.0)
    } else {
        (8.0, 2.0, 1.5)
    }
}

/// `intrinsicWidth(of:)`.
pub fn right_slot_width(content: &RightSlotContent) -> f32 {
    match content {
        RightSlotContent::Count(n) => {
            let digits = n.to_string().len().max(1) as f32;
            14.4 + (digits - 1.0).max(0.0) * 7.2
        }
        RightSlotContent::Agents(cells) => {
            if cells.is_empty() {
                return 0.0;
            }
            let rows = balanced_rows(cells.len());
            let widest = rows.iter().copied().max().unwrap_or(0) as f32;
            let (cell, gap, _) = cell_geometry(rows.len());
            widest * cell + (widest - 1.0).max(0.0) * gap
        }
    }
}

/// `splitIntoRows`.
pub fn split_into_rows<T: Clone>(cells: &[T], row_sizes: &[usize]) -> Vec<Vec<T>> {
    let mut out = Vec::new();
    let mut idx = 0;
    for &size in row_sizes {
        let end = (idx + size).min(cells.len());
        out.push(cells[idx..end].to_vec());
        idx = end;
        if idx >= cells.len() {
            break;
        }
    }
    out
}

/// The order of the tiles in the agents grid is the order the island first saw each session in, so a tile never moves when the list is
/// re-sorted (`_agentsGridObservedSequence`). Sessions seen together (the first look, at launch) are ordered by when each first appeared.
#[derive(Default, Debug)]
pub struct GridTracker {
    seen: HashMap<String, u64>,
    next: u64,
}

impl GridTracker {
    fn stamp(&mut self, sessions: &[IslandSession], listed: &[usize]) {
        let mut newcomers: Vec<usize> = listed.iter().copied().filter(|&i| !self.seen.contains_key(&sessions[i].id)).collect();
        newcomers.sort_by(|&a, &b| sessions[a].first_seen_at.cmp(&sessions[b].first_seen_at).then_with(|| sessions[a].id.cmp(&sessions[b].id)));
        for i in newcomers {
            self.seen.insert(sessions[i].id.clone(), self.next);
            self.next += 1;
        }
    }

    /// `pruneAgentsGridObservationTicketsIfNeeded`: keeps the live sessions and the most recent of the others.
    pub fn prune(&mut self, live: &[&str]) {
        if self.seen.len() <= GRID_OBSERVED_LIMIT {
            return;
        }
        let capacity = GRID_OBSERVED_LIMIT.saturating_sub(live.len());
        let mut old: Vec<(String, u64)> = self.seen.iter().filter(|(k, _)| !live.contains(&k.as_str())).map(|(k, v)| (k.clone(), *v)).collect();
        old.sort_by(|a, b| b.1.cmp(&a.1));
        old.truncate(capacity);
        let keep: Vec<String> = old.into_iter().map(|(k, _)| k).collect();
        self.seen.retain(|k, _| live.contains(&k.as_str()) || keep.contains(k));
    }

    /// `islandClosedRightSlotContent`.
    pub fn right_slot(&mut self, sessions: &[IslandSession], listed: &[usize], slot: RightSlot) -> Option<RightSlotContent> {
        match slot {
            RightSlot::None => None,
            RightSlot::Count => (!listed.is_empty()).then(|| RightSlotContent::Count(listed.len())),
            RightSlot::Agents => {
                self.stamp(sessions, listed);
                let mut ordered: Vec<usize> = listed.to_vec();
                ordered.sort_by(|&a, &b| {
                    let (ta, tb) = (self.seen.get(&sessions[a].id).copied().unwrap_or(u64::MAX), self.seen.get(&sessions[b].id).copied().unwrap_or(u64::MAX));
                    ta.cmp(&tb).then_with(|| sessions[a].id.cmp(&sessions[b].id))
                });
                let cell = |i: usize| grid_cell(&sessions[i]);
                let mut cells: Vec<GridCell> = if ordered.len() <= 9 { ordered.iter().map(|&i| cell(i)).collect() } else { ordered.iter().take(7).map(|&i| cell(i)).collect() };
                if ordered.len() > 9 {
                    cells.push(GridCell::Overflow(ordered.len() - 7));
                }
                (!cells.is_empty()).then_some(RightSlotContent::Agents(cells))
            }
        }
    }
}

/// `agentsGridCell(for:)`.
pub fn grid_cell(s: &IslandSession) -> GridCell {
    let state = if s.phase.requires_attention() {
        GridState::Waiting
    } else if s.phase == Phase::Running {
        GridState::Running
    } else {
        GridState::Idle
    };
    GridCell::Session { color: s.tool().brand_color(), state }
}

pub fn right_slot_json(c: &RightSlotContent) -> Value {
    match c {
        RightSlotContent::Count(n) => json!({ "kind": "count", "n": n, "width": right_slot_width(c) }),
        RightSlotContent::Agents(cells) => {
            let rows = balanced_rows(cells.len());
            let (cell, gap, radius) = cell_geometry(rows.len());
            let grid: Vec<Vec<Value>> = split_into_rows(cells, &rows)
                .into_iter()
                .map(|r| r.into_iter().map(|c| match c {
                    GridCell::Session { color, state } => json!({ "color": color, "state": state.as_str() }),
                    GridCell::Overflow(n) => json!({ "overflow": n }),
                }).collect())
                .collect();
            json!({ "kind": "agents", "rows": grid, "cell": cell, "gap": gap, "radius": radius, "width": right_slot_width(c) })
        }
    }
}

// ───────────────────────────────────────────────────────────────── usage chips

/// `UsageWindowPresentation`.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageWindow {
    pub id: String,
    pub label: String,
    pub used: f64,
    pub resets_at: Option<i64>,
}

impl UsageWindow {
    pub fn rounded(&self) -> i64 {
        self.used.round() as i64
    }
}

/// `UsageProviderPresentation`. `captured_at`: when the reading was taken; `flagged_stale`: the usage view itself says it is not fresh.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageProvider {
    pub id: String,
    pub title: String,
    pub windows: Vec<UsageWindow>,
    pub captured_at: Option<i64>,
    pub flagged_stale: bool,
    /// The usage view's own words for how old the reading is ("2 h ago").
    pub ago: Option<String>,
}

/// A reading older than this is shown with its age.
pub const USAGE_STALE_MS: i64 = 15 * 60_000;

impl UsageProvider {
    /// The reading is not fresh: the view says so, or it was taken long ago.
    pub fn is_stale(&self, now: i64) -> bool {
        self.flagged_stale || self.captured_at.is_some_and(|t| now - t >= USAGE_STALE_MS)
    }
}

impl UsageProvider {
    pub fn peak_window(&self) -> Option<&UsageWindow> {
        self.windows.iter().fold(None, |best: Option<&UsageWindow>, w| match best {
            Some(b) if b.used >= w.used => Some(b),
            _ => Some(w),
        })
    }
    pub fn short_title(&self) -> String {
        match self.id.as_str() {
            "claude" => "Cl".into(),
            "codex" => "Cx".into(),
            _ => self.title.chars().take(2).collect(),
        }
    }
}

/// The chips of the opened island from the usage view (`usage::view`): Claude Code first, Codex when `show_codex`. A provider with no
/// window that has a reading is left out.
pub fn usage_providers(view: &Value, show_codex: bool) -> Vec<UsageProvider> {
    let mut out = Vec::new();
    for (key, title, include) in [("claude", "Claude", true), ("codex", "Codex", show_codex)] {
        if !include {
            continue;
        }
        let Some(agent) = view.get(key) else { continue };
        let Some(windows) = agent.get("windows").and_then(Value::as_array) else { continue };
        let ws: Vec<UsageWindow> = windows
            .iter()
            .filter_map(|w| {
                let used = w.get("used")?.as_f64()?;
                let wk = w.get("key")?.as_str()?;
                // the window's real length ("5h", "7d", "30d"); the slot's name only when the view says none
                let label = match (w.get("label").and_then(Value::as_str).filter(|l| !l.is_empty()), wk) {
                    (Some(l), _) => l,
                    (None, "fiveHour") => "5h",
                    (None, "sevenDay") => "7d",
                    (None, other) => other,
                };
                // a window that has reset since the reading starts again from nothing
                let expired = w.get("expired").and_then(Value::as_bool).unwrap_or(false);
                Some(UsageWindow {
                    id: format!("{}-{}", key, label),
                    label: label.to_string(),
                    used: if expired { 0.0 } else { used },
                    resets_at: if expired { None } else { w.get("resetsAt").and_then(Value::as_i64) },
                })
            })
            .collect();
        if !ws.is_empty() {
            out.push(UsageProvider {
                id: key.to_string(),
                title: title.to_string(),
                windows: ws,
                captured_at: agent.get("capturedAt").and_then(Value::as_i64),
                flagged_stale: agent.get("stale").and_then(Value::as_bool).unwrap_or(false) || agent.get("cached").and_then(Value::as_bool).unwrap_or(false),
                ago: agent.get("ago").and_then(Value::as_str).filter(|a| !a.is_empty()).map(str::to_string),
            });
        }
    }
    out
}

/// `splitUsageProviders`: one provider on the left of the notch, the second on the right.
pub fn split_providers(providers: &[UsageProvider]) -> (Vec<UsageProvider>, Vec<UsageProvider>) {
    match providers.len() {
        0 => (vec![], vec![]),
        1 => (vec![providers[0].clone()], vec![]),
        2 => (vec![providers[0].clone()], vec![providers[1].clone()]),
        n => {
            let at = (n + 1) / 2;
            (providers[..at].to_vec(), providers[at..].to_vec())
        }
    }
}

/// `usageColor(for:)`: red from 90 %, orange from 70 %, else green.
pub fn usage_color(pct: f64) -> &'static str {
    if pct >= 90.0 {
        "red"
    } else if pct >= 70.0 {
        "orange"
    } else {
        "green"
    }
}

/// `remainingDurationString`: "2d", "3h 5m", "40m"; `None` once the window has reset.
pub fn remaining_duration(until: i64, now: i64) -> Option<String> {
    let secs = (until - now) / 1000;
    if secs <= 0 {
        return None;
    }
    if secs >= 86_400 {
        return Some(format!("{}d", secs / 86_400));
    }
    if secs >= 3_600 {
        let (h, m) = (secs / 3_600, secs % 3_600 / 60);
        return Some(if m == 0 { format!("{}h", h) } else { format!("{}h {}m", h, m) });
    }
    Some(format!("{}m", (secs / 60).max(1)))
}

pub fn usage_json(providers: &[UsageProvider], now: i64) -> Value {
    let (left, right) = split_providers(providers);
    let one = |p: &UsageProvider| {
        json!({
            "id": p.id, "title": p.title, "short": p.short_title(),
            "windows": p.windows.iter().map(|w| json!({
                "id": w.id, "label": w.label, "pct": w.rounded(), "color": usage_color(w.used),
                "remaining": w.resets_at.and_then(|t| remaining_duration(t, now)),
            })).collect::<Vec<_>>(),
            "peak": p.peak_window().map(|w| w.id.clone()),
            "capturedAt": p.captured_at, "stale": p.is_stale(now),
            // how long ago the reading was taken, said only when it is not fresh
            "ago": if p.is_stale(now) { p.ago.clone().or_else(|| p.captured_at.map(|t| format!("{} ago", duration_text((now - t).max(0))))) } else { None },
        })
    };
    json!({ "left": left.iter().map(one).collect::<Vec<_>>(), "right": right.iter().map(one).collect::<Vec<_>>() })
}

/// "40s", "12m", "3h", "2d": how long ago, for the usage chips.
fn duration_text(ms: i64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{}s", s)
    } else if s < 3_600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h", s / 3_600)
    } else {
        format!("{}d", s / 86_400)
    }
}

// ───────────────────────────────────────────────────────────────── rows for the page

/// How a row is drawn: in the list, or as a notification card (`IslandSessionRowPresentation`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowPresentation {
    List,
    Notification,
}

/// `IslandDesignPalette.Status`: the key the page paints with its own colours.
pub fn status_tint(s: &IslandSession, presence: Presence) -> &'static str {
    match s.phase {
        Phase::WaitingForApproval => "approval",
        Phase::WaitingForAnswer => "question",
        _ => match presence {
            Presence::Running => "running",
            Presence::Active => "completed",
            Presence::Inactive => "inactive",
        },
    }
}

fn question_json(q: &QuestionCard) -> Value {
    let items: Vec<Value> = structured_questions(q)
        .iter()
        .map(|i| json!({
            "question": i.question, "header": i.header, "multi": i.multi_select,
            "options": i.options.iter().map(|o| json!({ "label": o.label, "description": o.description, "freeform": o.allows_freeform })).collect::<Vec<_>>(),
        }))
        .collect();
    let title = trimmed(&q.title).to_string();
    // `showsPromptTitle`: the title is shown unless it is the one question's own text
    let shows_title = !title.is_empty() && !(items.len() == 1 && items[0]["question"].as_str().is_some_and(|t| trimmed(t).to_lowercase() == title.to_lowercase()));
    let shows_global_reply = items.is_empty() || !structured_questions(q).iter().any(|i| i.options.iter().any(|o| o.allows_freeform));
    json!({ "id": q.id, "title": title, "showsTitle": shows_title, "items": items, "showsGlobalReply": shows_global_reply })
}

/// `structuredQuestions`: the question list, or the one question a bare option list stands for.
pub fn structured_questions(q: &QuestionCard) -> Vec<QuestionItem> {
    if !q.questions.is_empty() {
        return q.questions.clone();
    }
    if q.options.is_empty() {
        return Vec::new();
    }
    vec![QuestionItem { question: q.title.clone(), header: "Answer needed".into(), options: q.options.iter().map(|o| QuestionOption { label: o.clone(), ..Default::default() }).collect(), multi_select: false }]
}

/// What a row shows, as JSON for the page. `app` carries the user's choices, `actionable` marks a card the user must act on,
/// `presentation` says list row or notification card, `completion_reply` is the user's reply switch.
pub fn row_json(s: &IslandSession, now: i64, app: &Appearance, actionable: bool, presentation: RowPresentation, completion_reply: bool) -> Value {
    let notification = presentation == RowPresentation::Notification;
    let stale = app.completed_stale_threshold.ms();
    let raw_presence = s.presence(now);
    let is_stale = s.is_stale_completed(now, stale);
    let default_detail = !is_stale && (raw_presence != Presence::Inactive || actionable);
    let presence = if is_stale { Presence::Inactive } else { raw_presence };
    let tool = s.tool();
    let can_reply = s.can_reply && completion_reply;
    let (done, prog, pend) = task_counts(&s.tasks);
    let detail = match s.phase {
        Phase::WaitingForApproval => {
            let p = s.permission.clone().unwrap_or_default();
            let plan = p.tool_name.as_deref() == Some("ExitPlanMode");
            json!({
                "kind": "approval", "id": p.id, "preview": s.command_preview_text(), "path": trimmed(&p.affected_path),
                "tool": p.tool_name, "primary": if p.primary_title.is_empty() { "Allow once" } else { p.primary_title.as_str() },
                "secondary": if p.secondary_title.is_empty() { "Deny" } else { p.secondary_title.as_str() },
                "suggestions": p.suggestions, "plan": plan, "stoppable": !plan && tool == Tool::ClaudeCode,
                "grants": p.grants.iter().map(|g| json!({ "id": g.id, "label": g.label, "suggestion": g.suggestion })).collect::<Vec<_>>(),
                "view": p.preview,
                "label": s.command_label(),
            })
        }
        Phase::WaitingForAnswer => {
            let mut v = s.question.as_ref().map(question_json).unwrap_or_else(|| json!({ "id": "", "title": "", "showsTitle": false, "items": [], "showsGlobalReply": true }));
            v["kind"] = json!("question");
            v
        }
        Phase::Completed if actionable && (!s.completion_message_text().trim().is_empty() || can_reply) => {
            json!({ "kind": "completion", "message": s.completion_message_text(), "canReply": can_reply, "recipient": tool.reply_recipient(), "failed": s.failed, "error": s.last_error })
        }
        Phase::Running => match s.running_detail_text(now) {
            Some(t) => json!({ "kind": "running", "text": t }),
            None => Value::Null,
        },
        _ => Value::Null,
    };
    // the row the page draws: Open Island's preview anatomy: "workspace (branch) · what it does", "You: ...", agent chip, terminal chip, age
    let project = {
        let w = s.workspace();
        if trimmed(&w).is_empty() { tool.display_name().to_string() } else { w }
    };
    json!({
        "id": s.id, "agent": s.agent, "tool": tool.display_name(), "badge": tool.badge_title(), "color": tool.brand_color(),
        "phase": s.phase.as_str(), "failed": s.failed, "presence": presence.as_str(), "stale": is_stale, "tint": status_tint(s, presence),
        "headline": s.row_headline(notification), "promptLine": s.row_prompt_line(notification, false, now),
        "expandedPromptLine": s.latest_prompt_text().map(|p| format!("You: {}", p)),
        "activityLine": s.activity_line_text(now), "tone": s.activity_tone().as_str(),
        "expandedActivityLine": if s.phase == Phase::Completed { Some(non_empty(&s.last_assistant_message).map(str::to_string).unwrap_or_else(|| if s.terminal_app.is_some() { "Ready".into() } else { "Completed".into() })) } else { None },
        "age": s.age_label(now, presence == Presence::Inactive), "ageTitle": s.age_title(now), "terminal": s.terminal_badge(), "remote": s.remote,
        "statusText": s.row_status_text(now, can_reply, presence == Presence::Inactive),
        "showsDetail": default_detail, "actionable": actionable, "status": s.status_label(),
        "since": s.started_at, "durMs": s.last_task_ms, "tool_now": s.display_current_tool_name(),
        "subagentsTitle": s.subagent_label(),
        "subagents": s.subagents.iter().map(|a| json!({
            "id": a.id, "name": a.agent_type.clone().unwrap_or_else(|| a.id.clone()), "desc": a.description, "done": a.summary.is_some(), "startedAt": a.started_at,
        })).collect::<Vec<_>>(),
        "tasks": s.tasks.iter().map(|t| json!({ "title": t.title, "status": t.status.as_str() })).collect::<Vec<_>>(),
        "taskCounts": [done, prog, pend],
        "detail": detail, "canReply": can_reply, "recipient": tool.reply_recipient(), "identity": s.card_identity(),
        "mode": s.permission_mode, "branch": s.worktree_branch(), "project": project, "suffix": Value::Null,
        "model": s.model.as_deref().map(str::trim).filter(|m| !m.is_empty()),
    })
}

/// `suffix` of every listed row whose chips (agent, terminal) and title (workspace, branch) are the same as another listed row's: two
/// terminals of one agent in one project. The suffix is what tells them apart, a short piece of the session id (a session found by
/// its process: the process id). Keyed by session id; a row that is not alike another has none.
pub fn row_suffixes(sessions: &[IslandSession], listed: &[usize]) -> HashMap<String, String> {
    let key = |s: &IslandSession| {
        let terminal = s.terminal_app.as_deref().map(|t| trimmed(t).to_lowercase()).unwrap_or_default();
        (s.workspace().to_lowercase(), s.worktree_branch().unwrap_or_default().to_lowercase(), s.agent.clone(), terminal)
    };
    let mut seen: HashMap<(String, String, String, String), Vec<&str>> = HashMap::new();
    for &i in listed {
        seen.entry(key(&sessions[i])).or_default().push(&sessions[i].id);
    }
    let mut out = HashMap::new();
    for ids in seen.values().filter(|ids| ids.len() > 1) {
        for id in ids {
            out.insert((*id).to_string(), short_session_id(id));
        }
    }
    out
}

/// A few characters of a session id that tell two sessions apart: "found-omp-15120" (found by its process) is the process id, a UUID is
/// its first four characters, any other id its last five.
pub fn short_session_id(id: &str) -> String {
    if let Some(pid) = id.strip_prefix("found-").and_then(|r| r.rsplit('-').next()).filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
        return pid.to_string();
    }
    let uuid_like = id.len() >= 32 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    let clean: Vec<char> = id.chars().filter(|c| c.is_alphanumeric()).collect();
    if uuid_like {
        clean.iter().take(4).collect()
    } else {
        clean[clean.len().saturating_sub(5)..].iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island_prefs::StaleThreshold;

    const T0: i64 = 10_000_000;

    fn session(id: &str, phase: Phase, age_s: i64) -> IslandSession {
        IslandSession { id: id.into(), agent: "codex".into(), title: format!("Codex \u{b7} {}", id), phase, summary: "Ready".into(), updated_at: T0 - age_s * 1000, first_seen_at: T0 - age_s * 1000, hook_managed: true, ..Default::default() }
    }
    fn live(id: &str, phase: Phase, age_s: i64) -> IslandSession {
        IslandSession { process_alive: true, ..session(id, phase, age_s) }
    }
    fn ghostty() -> Option<String> {
        Some("Ghostty".into())
    }

    // ── AgentSessionPresentationTests

    #[test]
    fn attached_completed_session_stays_active_while_recent() {
        let s = IslandSession { terminal_app: ghostty(), workspace_name: Some("worktree".into()), ..session("session-1", Phase::Completed, 1_199) };
        assert_eq!(s.presence(T0), Presence::Active);
    }

    #[test]
    fn attached_completed_session_collapses_when_old() {
        let s = IslandSession { terminal_app: ghostty(), initial_prompt: Some("Initial prompt".into()), latest_prompt: Some("Follow-up prompt".into()), last_assistant_message: Some("Last assistant message".into()), ..session("session-1", Phase::Completed, 1_201) };
        assert_eq!(s.presence(T0), Presence::Inactive);
        assert!(!s.shows_detail_lines(T0));
    }

    #[test]
    fn detached_completed_session_can_still_collapse_to_inactive() {
        let s = session("session-1", Phase::Completed, 1_801);
        assert_eq!(s.presence(T0), Presence::Inactive);
        assert!(!s.shows_detail_lines(T0));
    }

    #[test]
    fn detached_completed_session_stays_active_within_twenty_minutes() {
        let s = IslandSession { latest_prompt: Some("Follow-up prompt".into()), last_assistant_message: Some("Last assistant message".into()), ..session("session-1", Phase::Completed, 1_199) };
        assert_eq!(s.presence(T0), Presence::Active);
        assert!(s.shows_detail_lines(T0));
    }

    #[test]
    fn completion_reply_recipient_covers_every_tool() {
        let expected = [
            (Tool::ClaudeCode, "Claude"), (Tool::Codex, "Codex"), (Tool::GeminiCli, "Gemini"), (Tool::OpenCode, "OpenCode"), (Tool::Qoder, "Qoder"),
            (Tool::QwenCode, "Qwen Code"), (Tool::Factory, "Factory"), (Tool::CodeBuddy, "CodeBuddy"), (Tool::Cursor, "Cursor"), (Tool::KimiCli, "Kimi"),
            (Tool::GrokBuild, "Grok"), (Tool::Pi, "Pi"), (Tool::OhMyPi, "Oh My Pi"), (Tool::ZCode, "ZCode"), (Tool::Hermes, "Hermes"),
        ];
        for (tool, name) in expected {
            assert_eq!(tool.reply_recipient(), name);
            assert_eq!(Tool::from_agent(tool.agent_id()), tool, "the agent id round-trips");
        }
        assert_eq!(Tool::ALL.len(), 17);
        assert!(Tool::ALL.iter().all(|t| !t.display_name().is_empty() && t.brand_color().starts_with('#')));
    }

    #[test]
    fn completed_session_becomes_stale_after_five_minutes() {
        let s = IslandSession { terminal_app: ghostty(), ..session("session-1", Phase::Completed, 301) };
        assert!(s.is_stale_completed(T0, StaleThreshold::FiveMinutes.ms()));
        assert_eq!(s.presence(T0), Presence::Active);
    }

    #[test]
    fn completed_session_does_not_become_stale_when_the_threshold_is_never() {
        let s = session("session-1", Phase::Completed, 86_400);
        assert!(!s.is_stale_completed(T0, StaleThreshold::Never.ms()));
    }

    #[test]
    fn non_completed_sessions_do_not_become_stale() {
        assert!(!session("session-1", Phase::Running, 3_600).is_stale_completed(T0, Some(STALE_COMPLETED_MS)));
    }

    #[test]
    fn live_headline_uses_the_first_prompt_and_the_prompt_line_the_latest() {
        let s = IslandSession {
            workspace_name: Some("worktree".into()),
            terminal_app: ghostty(),
            initial_prompt: Some("Start by fixing the island hover behavior.".into()),
            latest_prompt: Some("Now make the overlay height fit the content.".into()),
            last_assistant_message: Some("Updating the layout logic.".into()),
            ..session("session-1", Phase::Running, 0)
        };
        assert_eq!(s.headline_text(), "worktree \u{b7} Start by fixing the island hover behavior.");
        assert_eq!(s.prompt_line_text(T0).as_deref(), Some("You: Now make the overlay height fit the content."));
    }

    #[test]
    fn headline_omits_the_root_workspace_placeholder_when_a_prompt_exists() {
        let s = IslandSession { workspace_name: Some("/".into()), working_dir: Some("/".into()), terminal_app: Some("Codex.app".into()), initial_prompt: Some("Fix the session headline.".into()), title: "Codex \u{b7} /".into(), ..session("codex-root-session", Phase::Running, 0) };
        assert_eq!(s.headline_text(), "Fix the session headline.");
    }

    #[test]
    fn a_completed_session_shows_a_different_headline_and_prompt_and_no_header_prompt() {
        let s = IslandSession {
            workspace_name: Some("worktree".into()),
            terminal_app: ghostty(),
            initial_prompt: Some("Commit the README change.".into()),
            latest_prompt: Some("Also confirm the worktree status.".into()),
            last_assistant_message: Some("Committed and verified.".into()),
            ..session("session-1", Phase::Completed, 30)
        };
        assert_eq!(s.headline_text(), "worktree \u{b7} Commit the README change.");
        assert_eq!(s.prompt_line_text(T0).as_deref(), Some("You: Also confirm the worktree status."));
        assert_eq!(s.notification_header_prompt_line(T0), None);
        assert_eq!(s.notification_completed_prompt_line().as_deref(), Some("You: Also confirm the worktree status."));
    }

    #[test]
    fn a_running_session_without_a_tool_says_thinking_beside_the_prompt() {
        let s = IslandSession { summary: "Thinking.".into(), latest_prompt: Some("Align the Codex statuses.".into()), ..session("session-1", Phase::Running, 0) };
        assert_eq!(s.prompt_line_text(T0).as_deref(), Some("You: Align the Codex statuses."));
        assert_eq!(s.activity_line_text(T0).as_deref(), Some("Thinking"));
        assert_eq!(s.display_current_tool_name(), None);
    }

    #[test]
    fn write_stdin_stays_input() {
        let s = IslandSession { latest_prompt: Some("Continue the command.".into()), current_tool: Some("write_stdin".into()), command_preview: Some("y".into()), ..session("session-1", Phase::Running, 0) };
        assert_eq!(s.activity_line_text(T0).as_deref(), Some("Input y"));
        assert_eq!(s.status_label(), "Live \u{b7} Input");
        assert_eq!(s.display_current_tool_name().as_deref(), Some("Input"));
    }

    #[test]
    fn web_search_reads_as_search() {
        let s = IslandSession { latest_prompt: Some("Check the Codex repo.".into()), current_tool: Some("web_search".into()), command_preview: Some("Codex rollout ResponseItem".into()), summary: "Running web search.".into(), ..session("session-1", Phase::Running, 0) };
        assert_eq!(s.activity_line_text(T0).as_deref(), Some("Search Codex rollout ResponseItem"));
        assert_eq!(s.status_label(), "Live \u{b7} Search");
        assert_eq!(s.spotlight_secondary_text().as_deref(), Some("Running Search"));
        assert_eq!(s.display_current_tool_name().as_deref(), Some("Search"));
    }

    #[test]
    fn tool_names_are_humanized() {
        assert_eq!(current_tool_display_name("exec_command"), "Bash");
        assert_eq!(current_tool_display_name("AskUserQuestion"), "Question");
        assert_eq!(current_tool_display_name("ExitPlanMode"), "Plan");
        assert_eq!(current_tool_display_name("spawn_agent"), "Subagent");
        assert_eq!(current_tool_display_name("_github_get_pr_url"), "Github Get PR URL");
        assert_eq!(current_tool_display_name("Edit"), "Edit");
        assert_eq!(current_tool_display_name("___"), "___");
    }

    #[test]
    fn the_age_badge_counts_minutes_hours_and_days() {
        let at = |s: i64| session("a", Phase::Completed, s).age_badge(T0);
        assert_eq!((at(5).as_str(), at(60).as_str(), at(59 * 60).as_str(), at(3_600).as_str(), at(2 * 86_400).as_str()), ("now", "1m", "59m", "1h", "2d"));
    }

    #[test]
    fn the_headline_names_the_worktree_branch_without_touching_the_disk() {
        let s = IslandSession { working_dir: Some("/repo/.claude/worktrees/feat+x".into()), workspace_name: Some("repo".into()), ..session("a", Phase::Running, 0) };
        assert_eq!(s.worktree_branch().as_deref(), Some("feat/x"));
        assert_eq!(s.headline_text(), "repo (feat/x)");
        let hook = IslandSession { branch: Some("main".into()), ..s };
        assert_eq!(hook.worktree_branch().as_deref(), Some("main"), "the hook's branch wins");
    }

    #[test]
    fn the_workspace_falls_back_to_the_title_and_decodes_hex_escapes() {
        let s = IslandSession { title: "Codex \u{b7} b'\\xe4\\xbd\\xa0'".into(), ..session("a", Phase::Running, 0) };
        assert_eq!(s.workspace(), "\u{4f60}");
        assert_eq!(IslandSession { title: "plain".into(), ..session("a", Phase::Running, 0) }.workspace(), "plain");
    }

    #[test]
    fn the_primary_text_is_the_permission_then_the_question_then_the_answer() {
        let mut s = IslandSession { summary: "sum".into(), last_assistant_message: Some(" answer ".into()), ..session("a", Phase::Running, 0) };
        assert_eq!(s.spotlight_primary_text(), "answer");
        s.question = Some(QuestionCard { title: "Which?".into(), ..Default::default() });
        assert_eq!(s.spotlight_primary_text(), "Which?");
        s.permission = Some(PermissionCard { summary: "rm -rf".into(), affected_path: "/x".into(), ..Default::default() });
        assert_eq!(s.spotlight_primary_text(), "rm -rf");
        assert_eq!(s.spotlight_secondary_text().as_deref(), Some("/x"));
    }

    #[test]
    fn the_completion_message_is_the_answer_not_the_word_completed() {
        assert_eq!(IslandSession { summary: "Completed".into(), ..session("a", Phase::Completed, 0) }.completion_message_text(), "");
        assert_eq!(IslandSession { summary: "Fixed 3 tests".into(), ..session("a", Phase::Completed, 0) }.completion_message_text(), "Fixed 3 tests");
        assert_eq!(IslandSession { last_assistant_message: Some("Done.".into()), ..session("a", Phase::Completed, 0) }.completion_message_text(), "Done.");
    }

    #[test]
    fn a_card_has_a_new_identity_when_its_request_changes() {
        let mut s = IslandSession { permission: Some(PermissionCard { id: "p1".into(), ..Default::default() }), ..session("a", Phase::WaitingForApproval, 0) };
        let first = s.card_identity();
        s.permission.as_mut().unwrap().id = "p2".into();
        assert_ne!(first, s.card_identity());
        assert!(first.starts_with("a|approval|"));
    }

    #[test]
    fn subagents_hide_from_the_list_and_count_in_the_label() {
        let sub = IslandSession { transcript_path: Some("/tmp/.claude/projects/p/subagents/agent-1.jsonl".into()), ..session("sub", Phase::Running, 0) };
        assert!(sub.is_subagent_session());
        let win = IslandSession { transcript_path: Some("C:\\u\\.claude\\projects\\p\\subagents\\a.jsonl".into()), ..session("sub", Phase::Running, 0) };
        assert!(win.is_subagent_session());
        let parent = IslandSession { subagents: vec![Subagent { id: "1".into(), ..Default::default() }, Subagent { id: "2".into(), ..Default::default() }], ..session("p", Phase::Running, 0) };
        assert_eq!(parent.subagent_label().as_deref(), Some("Subagents (2)"));
        let all = vec![sub, parent];
        let (primary, overflow) = session_buckets(&all, T0, Some(STALE_COMPLETED_MS));
        assert_eq!((primary, overflow), (vec![1], vec![]));
    }

    #[test]
    fn task_and_subagent_helpers() {
        let tasks = vec![
            Task { id: "1".into(), title: "a".into(), status: TaskStatus::Completed },
            Task { id: "2".into(), title: "b".into(), status: TaskStatus::InProgress },
            Task { id: "3".into(), title: "c".into(), status: TaskStatus::Pending },
            Task { id: "4".into(), title: "d".into(), status: TaskStatus::Pending },
        ];
        assert_eq!(task_counts(&tasks), (1, 1, 2));
        assert_eq!((subagent_elapsed(0, 42_000).as_str(), subagent_elapsed(0, 185_000).as_str()), ("42s", "3m 5s"));
        assert_eq!(TaskStatus::parse("in_progress"), TaskStatus::InProgress);
        assert_eq!(TaskStatus::parse("nonsense"), TaskStatus::Pending);
    }

    // ── AppModelSessionListTests

    #[test]
    fn fresh_completed_sessions_sort_ahead_of_stale_ones() {
        let stale = IslandSession { terminal_app: ghostty(), ..live("stale-completed", Phase::Completed, 301) };
        let fresh = IslandSession { terminal_app: ghostty(), ..live("fresh-completed", Phase::Completed, 299) };
        let all = vec![stale, fresh];
        let (primary, _) = session_buckets(&all, T0, StaleThreshold::FiveMinutes.ms());
        assert_eq!(primary.iter().map(|&i| all[i].id.as_str()).collect::<Vec<_>>(), ["fresh-completed", "stale-completed"]);
    }

    #[test]
    fn sections_group_stale_completed_into_idle() {
        let approval = IslandSession { permission: Some(PermissionCard { summary: "Run tool".into(), ..Default::default() }), ..live("approval", Phase::WaitingForApproval, 0) };
        let done = live("done", Phase::Completed, 60);
        let stale = live("stale", Phase::Completed, 360);
        let all = vec![stale, done, approval];
        let app = Appearance { session_group: SessionGroup::State, completed_stale_threshold: StaleThreshold::FiveMinutes, ..Default::default() };
        let (primary, _) = session_buckets(&all, T0, app.completed_stale_threshold.ms());
        let secs = sections(&all, &primary, &app, T0);
        assert_eq!(secs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["state-approval", "state-done", "state-idle"]);
        assert_eq!(secs.iter().map(|s| all[s.sessions[0]].id.as_str()).collect::<Vec<_>>(), ["approval", "done", "stale"]);
    }

    #[test]
    fn completed_stays_in_done_when_the_stale_threshold_is_never() {
        let all = vec![live("old-done", Phase::Completed, 86_400)];
        let app = Appearance { session_group: SessionGroup::State, completed_stale_threshold: StaleThreshold::Never, ..Default::default() };
        let (primary, _) = session_buckets(&all, T0, app.completed_stale_threshold.ms());
        let secs = sections(&all, &primary, &app, T0);
        assert_eq!(secs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["state-done"]);
        assert_eq!(all[secs[0].sessions[0]].id, "old-done");
    }

    #[test]
    fn the_list_can_sort_by_last_update() {
        let all = vec![live("older-running", Phase::Running, 120), live("newer-completed", Phase::Completed, 10)];
        let app = Appearance { session_sort: SessionSort::LastUpdate, ..Default::default() };
        let (primary, _) = session_buckets(&all, T0, app.completed_stale_threshold.ms());
        let secs = sections(&all, &primary, &app, T0);
        assert_eq!(secs[0].sessions.iter().map(|&i| all[i].id.as_str()).collect::<Vec<_>>(), ["newer-completed", "older-running"]);
        // by attention the running one leads
        let by_attention = sections(&all, &primary, &Appearance::default(), T0);
        assert_eq!(all[by_attention[0].sessions[0]].id, "older-running");
    }

    #[test]
    fn grouping_by_agent_and_project() {
        let a = IslandSession { agent: "claude-code".into(), workspace_name: Some("zeta".into()), ..live("a", Phase::Running, 0) };
        let b = IslandSession { agent: "codex".into(), workspace_name: Some("alpha 10".into()), ..live("b", Phase::Running, 1) };
        let c = IslandSession { agent: "codex".into(), workspace_name: Some("alpha 2".into()), ..live("c", Phase::Running, 2) };
        let all = vec![a, b, c];
        let (primary, _) = session_buckets(&all, T0, STALE_COMPLETED_MS.into());
        let by_agent = sections(&all, &primary, &Appearance { session_group: SessionGroup::Agent, ..Default::default() }, T0);
        assert_eq!(by_agent.iter().map(|s| (s.id.as_str(), s.sessions.len())).collect::<Vec<_>>(), [("agent-claude-code", 1), ("agent-codex", 2)]);
        let by_project = sections(&all, &primary, &Appearance { session_group: SessionGroup::Project, ..Default::default() }, T0);
        assert_eq!(by_project.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["alpha 2", "alpha 10", "zeta"], "numbers compare as numbers");
    }

    #[test]
    fn natural_compare_is_case_blind_and_numeric() {
        use std::cmp::Ordering::*;
        assert_eq!(natural_cmp("a2", "a10"), Less);
        assert_eq!(natural_cmp("B", "a"), Greater);
        assert_eq!(natural_cmp("x", "X"), Equal);
        assert_eq!(natural_cmp("ab", "abc"), Less);
        assert_eq!(natural_cmp("a007", "a7"), Equal);
    }

    #[test]
    fn only_visible_sessions_are_listed() {
        // not alive, not hook managed: hidden; hook managed and recent: shown; needs attention: always shown
        let hidden = IslandSession { hook_managed: false, ..session("hidden", Phase::Running, 0) };
        let shown = session("shown", Phase::Running, 0);
        let ended = IslandSession { ended: true, ..session("ended", Phase::Completed, 0) };
        let old = session("old", Phase::Completed, 2 * 3_600);
        let ask = IslandSession { hook_managed: false, ..session("ask", Phase::WaitingForAnswer, 0) };
        let alive = IslandSession { hook_managed: false, process_alive: true, ..session("alive", Phase::Completed, 5 * 3_600) };
        let all = vec![hidden, shown, ended, old, ask, alive];
        let (primary, overflow) = session_buckets(&all, T0, STALE_COMPLETED_MS.into());
        let ids = |l: &[usize]| {
            let mut v: Vec<&str> = l.iter().map(|&i| all[i].id.as_str()).collect();
            v.sort();
            v
        };
        assert_eq!(ids(&primary), ["alive", "ask", "shown"]);
        assert_eq!(ids(&overflow), ["ended", "hidden", "old"]);
    }

    #[test]
    fn sessions_sharing_a_terminal_are_one_row() {
        let mk = |id: &str, age: i64, phase| IslandSession { attachment_key: Some("tty:/dev/ttys001".into()), ..live(id, phase, age) };
        let all = vec![mk("old", 600, Phase::Completed), mk("new", 5, Phase::Running), live("other", Phase::Running, 50)];
        let (primary, overflow) = session_buckets(&all, T0, STALE_COMPLETED_MS.into());
        assert_eq!(primary.iter().map(|&i| all[i].id.as_str()).collect::<Vec<_>>(), ["new", "other"]);
        assert_eq!(overflow.iter().map(|&i| all[i].id.as_str()).collect::<Vec<_>>(), ["old"]);
    }

    #[test]
    fn attention_beats_everything_in_the_priority() {
        let ask = IslandSession { permission: Some(PermissionCard::default()), ..session("ask", Phase::WaitingForApproval, 0) };
        let run = live("run", Phase::Running, 0);
        assert!(display_priority(&ask, T0, None) > display_priority(&run, T0, None), "attention-only 6000+10000+1500+500 beats a live running row 12000+2000+500");
        let all = vec![run, ask];
        let (primary, _) = session_buckets(&all, T0, None);
        assert_eq!(all[primary[0]].id, "ask");
        let live_ask = IslandSession { process_alive: true, ..all[1].clone() };
        assert!(display_priority(&live_ask, T0, None) > display_priority(&all[1], T0, None));
    }

    #[test]
    fn the_overview_counts_waiting_running_done_and_idle() {
        let ask = IslandSession { permission: Some(PermissionCard::default()), ..live("ask", Phase::WaitingForApproval, 0) };
        let all = vec![ask, live("run", Phase::Running, 0), live("done", Phase::Completed, 30), live("idle", Phase::Completed, 400), live("gone", Phase::Completed, 3_000)];
        let list: Vec<usize> = (0..all.len()).collect();
        let items = overview_items(&all, &list, StaleThreshold::FiveMinutes.ms(), T0);
        assert_eq!(items.iter().map(|i| (i.id, i.count)).collect::<Vec<_>>(), [("total", 5), ("waiting", 1), ("running", 1), ("done", 1), ("idle", 2)]);
        assert_eq!(overview_items(&all, &[], None, T0), vec![]);
        let only_running = overview_items(&all, &[1], None, T0);
        assert_eq!(only_running.iter().map(|i| i.id).collect::<Vec<_>>(), ["total", "running"]);
    }

    // ── closed island

    #[test]
    fn the_closed_glyph_follows_the_strongest_state() {
        let ask = IslandSession { permission: Some(PermissionCard::default()), ..live("ask", Phase::WaitingForApproval, 0) };
        let all = vec![live("run", Phase::Running, 0), ask, live("done", Phase::Completed, 0)];
        assert_eq!(closed_mode(&all, &[0, 2]), BarsMode::Running);
        assert_eq!(closed_mode(&all, &[0, 1, 2]), BarsMode::Waiting);
        assert_eq!(closed_mode(&all, &[2]), BarsMode::Idle);
        assert_eq!(closed_mode(&all, &[]), BarsMode::Idle);
        assert_eq!(closed_spotlight(&all, &[2, 0, 1]), Some(1), "attention first");
        assert_eq!(closed_spotlight(&all, &[2, 0]), Some(0), "then the running one");
        assert_eq!(closed_spotlight(&all, &[2]), Some(2));
    }

    #[test]
    fn the_closed_label_follows_the_choice() {
        let s = IslandSession { agent: "claude-code".into(), workspace_name: Some("open-island".into()), current_tool: Some("Bash".into()), ..live("a", Phase::Running, 0) };
        let all = vec![s];
        assert_eq!(closed_label(&all, &[0], CenterLabel::Off), None);
        assert_eq!(closed_label(&all, &[0], CenterLabel::SessionName).as_deref(), Some("open-island"));
        assert_eq!(closed_label(&all, &[0], CenterLabel::AgentAction).as_deref(), Some("Claude Code \u{b7} Bash"));
        assert_eq!(closed_label(&all, &[], CenterLabel::AgentAction), None);
        let idle = vec![IslandSession { workspace_name: None, title: String::new(), ..live("b", Phase::Completed, 0) }];
        assert_eq!(closed_label(&idle, &[0], CenterLabel::SessionName).as_deref(), Some("Codex"));
        assert_eq!(closed_label(&idle, &[0], CenterLabel::AgentAction).as_deref(), Some("Codex"));
    }

    // ── AgentsGridLayoutTests

    #[test]
    fn the_balanced_rows_table_matches_the_design_spec() {
        let want: [(usize, &[usize]); 12] = [(0, &[]), (1, &[1]), (2, &[2]), (3, &[3]), (4, &[2, 2]), (5, &[3, 2]), (6, &[3, 3]), (7, &[4, 3]), (8, &[4, 4]), (9, &[3, 3, 3]), (10, &[4, 4]), (20, &[4, 4])];
        for (n, rows) in want {
            assert_eq!(balanced_rows(n), rows, "n = {}", n);
        }
    }

    #[test]
    fn the_cells_shrink_when_the_matrix_needs_three_rows() {
        assert_eq!(cell_geometry(2).0, 8.0);
        assert_eq!(cell_geometry(3).0, 6.0);
    }

    #[test]
    fn the_intrinsic_width_matches_the_widest_row() {
        let cells = |n: usize| RightSlotContent::Agents((0..n).map(|_| GridCell::Session { color: "#d97742", state: GridState::Running }).collect());
        assert_eq!(right_slot_width(&cells(5)), 28.0);
        assert_eq!(right_slot_width(&cells(8)), 38.0);
        assert_eq!(right_slot_width(&cells(9)), 21.0);
        assert_eq!(right_slot_width(&RightSlotContent::Agents(vec![])), 0.0);
        assert!((right_slot_width(&RightSlotContent::Count(7)) - 14.4).abs() < 1e-4);
        assert!((right_slot_width(&RightSlotContent::Count(12)) - 21.6).abs() < 1e-4);
    }

    #[test]
    fn cells_are_split_by_the_row_sizes() {
        let rows = split_into_rows(&[1, 2, 3, 4, 5], &[3, 2]);
        assert_eq!((rows.len(), rows[0].len(), rows[1].len()), (2, 3, 2));
        assert_eq!(split_into_rows(&[1], &[3, 2]).len(), 1);
    }

    // ── AgentsGridRightSlotTests

    fn grid(t: &mut GridTracker, all: &[IslandSession], listed: &[usize]) -> Vec<GridCell> {
        match t.right_slot(all, listed, RightSlot::Agents) {
            Some(RightSlotContent::Agents(c)) => c,
            other => panic!("expected the agents grid, got {:?}", other),
        }
    }
    fn first_seen(id: &str, first_seen_s: i64, updated_s: i64, agent: &str) -> IslandSession {
        IslandSession { first_seen_at: first_seen_s * 1000, updated_at: updated_s * 1000, agent: agent.into(), ..live(id, Phase::Running, 0) }
    }

    #[test]
    fn bulk_first_observation_orders_by_historical_first_seen_and_churn_does_not_reshuffle() {
        let mut t = GridTracker::default();
        let (a, b, c) = (first_seen("A", 0, 60, "claude-code"), first_seen("B", 10, 5, "codex"), first_seen("C", 20, 120, "cursor"));
        let first = grid(&mut t, &[c.clone(), a.clone(), b.clone()], &[0, 1, 2]);
        let colors: Vec<&str> = first.iter().map(|c| match c { GridCell::Session { color, .. } => *color, _ => "" }).collect();
        assert_eq!(colors, [Tool::ClaudeCode.brand_color(), Tool::Codex.brand_color(), Tool::Cursor.brand_color()], "A, B, C however they arrive");
        let bumped = IslandSession { updated_at: 1_000_000, ..b };
        assert_eq!(first, grid(&mut t, &[c, a, bumped], &[0, 1, 2]));
    }

    #[test]
    fn a_newly_observed_session_lands_at_the_end_whatever_its_historical_time() {
        let mut t = GridTracker::default();
        let (a, b, c) = (first_seen("A", 100, 100, "claude-code"), first_seen("B", 110, 110, "codex"), first_seen("C", 120, 120, "cursor"));
        grid(&mut t, &[a.clone(), b.clone(), c.clone()], &[0, 1, 2]);
        let d = first_seen("D", 0, 0, "pi");
        let cells = grid(&mut t, &[a, b, c, d], &[0, 1, 2, 3]);
        assert_eq!(cells[3], GridCell::Session { color: Tool::Pi.brand_color(), state: GridState::Running });
    }

    #[test]
    fn a_returning_session_keeps_its_slot() {
        let mut t = GridTracker::default();
        let (a, b, c) = (first_seen("A", 0, 0, "claude-code"), first_seen("B", 1, 1, "codex"), first_seen("C", 2, 2, "cursor"));
        let all = [a, b, c];
        let before = grid(&mut t, &all, &[0, 1, 2]);
        grid(&mut t, &all, &[0, 2]);
        assert_eq!(grid(&mut t, &all, &[0, 1, 2]), before);
    }

    #[test]
    fn more_than_nine_sessions_fold_into_an_overflow_cell() {
        let mut t = GridTracker::default();
        let all: Vec<IslandSession> = (0..12).map(|i| first_seen(&format!("s{:02}", i), i, i, "codex")).collect();
        let listed: Vec<usize> = (0..12).collect();
        let cells = grid(&mut t, &all, &listed);
        assert_eq!(cells.len(), 8);
        assert_eq!(cells[7], GridCell::Overflow(5));
        let nine: Vec<usize> = (0..9).collect();
        assert_eq!(grid(&mut t, &all, &nine).len(), 9, "nine still fit");
    }

    #[test]
    fn the_cell_state_reflects_the_phase() {
        let mut t = GridTracker::default();
        let run = first_seen("r", 0, 0, "codex");
        let ask = IslandSession { permission: Some(PermissionCard::default()), first_seen_at: 1000, ..live("w", Phase::WaitingForApproval, 0) };
        let done = IslandSession { first_seen_at: 2000, ..live("c", Phase::Completed, 0) };
        let cells = grid(&mut t, &[run, ask, done], &[0, 1, 2]);
        let states: Vec<GridState> = cells.iter().map(|c| match c { GridCell::Session { state, .. } => *state, _ => unreachable!() }).collect();
        assert_eq!(states, [GridState::Running, GridState::Waiting, GridState::Idle]);
    }

    #[test]
    fn the_right_slot_follows_the_preference() {
        let mut t = GridTracker::default();
        let all = vec![live("a", Phase::Running, 0), live("b", Phase::Running, 0)];
        assert_eq!(t.right_slot(&all, &[0, 1], RightSlot::None), None);
        assert_eq!(t.right_slot(&all, &[0, 1], RightSlot::Count), Some(RightSlotContent::Count(2)));
        assert_eq!(t.right_slot(&all, &[], RightSlot::Count), None);
        assert_eq!(t.right_slot(&all, &[], RightSlot::Agents), None);
        let v = right_slot_json(&t.right_slot(&all, &[0, 1], RightSlot::Agents).unwrap());
        assert_eq!((v["kind"].as_str(), v["rows"][0].as_array().map(Vec::len), v["cell"].as_f64()), (Some("agents"), Some(2), Some(8.0)));
    }

    #[test]
    fn the_tracker_forgets_old_sessions_but_not_live_ones() {
        let mut t = GridTracker::default();
        for i in 0..(GRID_OBSERVED_LIMIT + 20) {
            t.seen.insert(format!("old{}", i), i as u64);
        }
        t.seen.insert("live".into(), 9_999);
        t.prune(&["live"]);
        assert!(t.seen.len() <= GRID_OBSERVED_LIMIT);
        assert!(t.seen.contains_key("live") && t.seen.contains_key(&format!("old{}", GRID_OBSERVED_LIMIT + 19)) && !t.seen.contains_key("old0"));
    }

    // ── usage chips

    fn usage_view() -> Value {
        json!({
            "claude": { "windows": [ { "key": "fiveHour", "used": 42.4, "resetsAt": T0 + 2 * 3_600_000 + 5 * 60_000 }, { "key": "sevenDay", "used": 91.6, "resetsAt": T0 + 3 * 86_400_000 } ] },
            "codex": { "windows": [ { "key": "fiveHour", "used": null, "resetsAt": null }, { "key": "sevenDay", "used": 71.0, "resetsAt": null } ] }
        })
    }

    #[test]
    fn usage_chips_list_claude_then_codex_and_skip_windows_without_a_reading() {
        let p = usage_providers(&usage_view(), true);
        assert_eq!(p.iter().map(|p| (p.id.as_str(), p.windows.len())).collect::<Vec<_>>(), [("claude", 2), ("codex", 1)]);
        assert_eq!(p[0].windows[1].rounded(), 92);
        assert_eq!((p[0].short_title().as_str(), p[1].short_title().as_str()), ("Cl", "Cx"));
        assert_eq!(p[0].peak_window().map(|w| w.label.as_str()), Some("7d"));
        assert_eq!(usage_providers(&usage_view(), false).len(), 1, "Codex can be switched off");
        assert!(usage_providers(&json!({}), true).is_empty());
    }

    #[test]
    fn usage_chips_split_around_the_notch() {
        let mk = |n: usize| (0..n).map(|i| UsageProvider { id: format!("p{}", i), title: format!("P{}", i), windows: vec![], captured_at: None, flagged_stale: false, ago: None }).collect::<Vec<_>>();
        let sizes = |n: usize| {
            let (l, r) = split_providers(&mk(n));
            (l.len(), r.len())
        };
        assert_eq!((sizes(0), sizes(1), sizes(2), sizes(3), sizes(4)), ((0, 0), (1, 0), (1, 1), (2, 1), (2, 2)));
    }

    #[test]
    fn usage_colours_and_the_countdown() {
        assert_eq!((usage_color(69.9), usage_color(70.0), usage_color(89.9), usage_color(90.0)), ("green", "orange", "orange", "red"));
        assert_eq!(remaining_duration(T0 + 3 * 86_400_000 + 5, T0).as_deref(), Some("3d"));
        assert_eq!(remaining_duration(T0 + 3_600_000 * 2 + 5 * 60_000, T0).as_deref(), Some("2h 5m"));
        assert_eq!(remaining_duration(T0 + 3_600_000 * 2, T0).as_deref(), Some("2h"));
        assert_eq!(remaining_duration(T0 + 40 * 60_000, T0).as_deref(), Some("40m"));
        assert_eq!(remaining_duration(T0 + 20_000, T0).as_deref(), Some("1m"));
        assert_eq!(remaining_duration(T0 - 1, T0), None);
        let j = usage_json(&usage_providers(&usage_view(), true), T0);
        assert_eq!(j["left"][0]["windows"][0]["color"], "green");
        assert_eq!(j["right"][0]["id"], "codex");
        assert_eq!(j["left"][0]["windows"][1]["remaining"], "3d");
    }

    #[test]
    fn a_usage_reading_that_is_old_or_cached_says_how_old_it_is() {
        let view = json!({
            "claude": { "capturedAt": T0 - 20 * 60_000, "windows": [ { "key": "fiveHour", "used": 3.0, "resetsAt": null } ] },
            "codex": { "capturedAt": T0 - 5_000, "cached": true, "windows": [ { "key": "sevenDay", "used": 77.0, "resetsAt": null } ] }
        });
        let j = usage_json(&usage_providers(&view, true), T0);
        assert_eq!((j["left"][0]["stale"].as_bool(), j["left"][0]["ago"].as_str()), (Some(true), Some("20m ago")));
        assert_eq!((j["right"][0]["stale"].as_bool(), j["right"][0]["ago"].as_str()), (Some(true), Some("5s ago")), "a cached reading is stale however new");
        let fresh = json!({ "claude": { "capturedAt": T0 - 3_000, "windows": [ { "key": "fiveHour", "used": 3.0, "resetsAt": null } ] } });
        let j = usage_json(&usage_providers(&fresh, true), T0);
        assert_eq!((j["left"][0]["stale"].as_bool(), j["left"][0]["ago"].is_null()), (Some(false), true));
    }

    #[test]
    fn a_usage_window_says_its_real_length_and_a_reset_one_starts_again() {
        let view = json!({ "codex": { "ago": "2 h ago", "stale": true, "windows": [
            { "key": "sevenDay", "label": "30d", "used": 77.0, "resetsAt": T0 + 86_400_000, "expired": false },
            { "key": "fiveHour", "label": "5h", "used": 90.0, "resetsAt": T0 - 1, "expired": true } ] } });
        let p = usage_providers(&view, true);
        assert_eq!((p[0].windows[0].label.as_str(), p[0].windows[0].rounded()), ("30d", 77));
        assert_eq!((p[0].windows[1].rounded(), p[0].windows[1].resets_at), (0, None));
        let j = usage_json(&p, T0);
        assert_eq!((j["left"][0]["ago"].as_str(), j["left"][0]["windows"][1]["remaining"].is_null()), (Some("2 h ago"), true));
    }

    // ── the rows

    #[test]
    fn what_a_row_says_follows_the_phase() {
        let permission = Some(PermissionCard { tool_name: Some("Bash".into()), ..Default::default() });
        let at = |s: &IslandSession, reply: bool, inactive: bool| s.row_status_text(T0, reply, inactive);
        assert_eq!(at(&IslandSession { permission, ..live("a", Phase::WaitingForApproval, 0) }, false, false), "Approve Bash");
        assert_eq!(at(&live("a", Phase::WaitingForApproval, 0), false, false), "Approval needed");
        assert_eq!(at(&live("a", Phase::WaitingForAnswer, 0), false, false), "Waiting for answer");
        assert_eq!(at(&IslandSession { current_tool: Some("Edit".into()), command_preview: Some("a.rs".into()), ..live("a", Phase::Running, 0) }, false, false), "Edit a.rs");
        assert_eq!(at(&live("a", Phase::Completed, 10), true, false), "Reply available");
        assert_eq!(at(&live("a", Phase::Completed, 10), false, false), "Completed");
        assert_eq!(at(&live("a", Phase::Completed, 9_000), true, true), "Completed earlier");
        assert_eq!(at(&IslandSession { failed: true, ..live("a", Phase::Completed, 10) }, true, false), "Failed");
    }

    #[test]
    fn the_age_slot_says_now_minutes_or_idle() {
        let fresh = live("a", Phase::Running, 10);
        assert_eq!((fresh.age_label(T0, false).as_str(), live("a", Phase::Running, 180).age_label(T0, false).as_str()), ("now", "3m"));
        assert_eq!(live("a", Phase::Completed, 3_000).age_label(T0, true), "idle");
        assert_eq!(live("a", Phase::Running, 3_000).age_label(T0, true), "50m", "only a finished session goes idle");
    }

    #[test]
    fn two_sessions_that_look_alike_get_a_suffix_and_the_others_do_not() {
        let mk = |id: &str, agent: &str, terminal: &str| IslandSession { id: id.into(), agent: agent.into(), workspace_name: Some("repo".into()), terminal_app: Some(terminal.into()), ..live(id, Phase::Running, 0) };
        let list = vec![mk("found-omp-15120", "omp", "Windows Terminal"), mk("found-omp-26032", "omp", "Windows Terminal"), mk("c1", "claude-code", "Windows Terminal"), mk("o2", "omp", "Cursor")];
        let s = row_suffixes(&list, &[0, 1, 2, 3]);
        assert_eq!((s.get("found-omp-15120").map(String::as_str), s.get("found-omp-26032").map(String::as_str)), (Some("15120"), Some("26032")));
        assert_eq!(s.len(), 2, "another agent or another terminal is told apart by its chips");
        assert_eq!(short_session_id("3f2a9c1e-0b7d-4e55-9a0c-1d2e3f405162"), "3f2a");
        assert_eq!(short_session_id("omp-term-1"), "term1");
    }

    #[test]
    fn rows_with_equal_priority_keep_one_order_whatever_the_input_order() {
        let a = IslandSession { title: "Codex \u{b7} same".into(), ..live("b-session", Phase::Running, 0) };
        let b = IslandSession { title: "Codex \u{b7} same".into(), ..live("a-session", Phase::Running, 0) };
        let ids = |l: &[IslandSession]| session_buckets(l, T0, None).0.iter().map(|&i| l[i].id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&[a.clone(), b.clone()]), ["a-session", "b-session"]);
        assert_eq!(ids(&[b, a]), ["a-session", "b-session"]);
    }

    // ── rows for the page

    #[test]
    fn a_running_row_shows_the_command_and_the_subagents() {
        let s = IslandSession {
            workspace_name: Some("repo".into()), terminal_app: Some("Windows Terminal".into()), latest_prompt: Some("fix it".into()), current_tool: Some("Bash".into()), command_preview: Some("npm test".into()),
            subagents: vec![Subagent { id: "a".into(), agent_type: Some("Explore".into()), started_at: Some(T0 - 5_000), ..Default::default() }, Subagent { id: "b".into(), summary: Some("done".into()), ..Default::default() }],
            tasks: vec![Task { id: "1".into(), title: "Write".into(), status: TaskStatus::InProgress }],
            ..live("a", Phase::Running, 0)
        };
        let j = row_json(&s, T0, &Appearance::default(), false, RowPresentation::List, true);
        assert_eq!(j["detail"]["kind"], "running");
        assert_eq!(j["detail"]["text"], "$ npm test");
        assert_eq!(j["activityLine"], "Bash npm test");
        assert_eq!(j["subagentsTitle"], "Subagents (2)");
        assert_eq!((j["subagents"][0]["name"].as_str(), j["subagents"][1]["done"].as_bool()), (Some("Explore"), Some(true)));
        assert_eq!(j["taskCounts"], json!([0, 1, 0]));
        assert_eq!((j["badge"].as_str(), j["tint"].as_str(), j["terminal"].as_str()), (Some("codex"), Some("running"), Some("Windows Terminal")));
    }

    #[test]
    fn an_approval_row_carries_the_card() {
        let s = IslandSession {
            permission: Some(PermissionCard { id: "p9".into(), summary: "rm -rf build".into(), affected_path: " /repo ".into(), tool_name: Some("Bash".into()), suggestions: vec!["Always allow Bash".into()], primary_title: "Allow".into(), secondary_title: "Deny".into(), ..Default::default() }),
            agent: "claude-code".into(),
            ..live("a", Phase::WaitingForApproval, 0)
        };
        let j = row_json(&s, T0, &Appearance::default(), true, RowPresentation::Notification, true);
        let d = &j["detail"];
        assert_eq!((d["kind"].as_str(), d["id"].as_str(), d["preview"].as_str(), d["path"].as_str(), d["primary"].as_str()), (Some("approval"), Some("p9"), Some("rm -rf build"), Some("/repo"), Some("Allow")));
        assert_eq!((d["stoppable"].as_bool(), d["plan"].as_bool()), (Some(true), Some(false)));
        assert_eq!(j["tint"], "approval");
        assert_eq!(j["identity"], "a|approval|p9");
    }

    #[test]
    fn an_approval_row_carries_what_it_can_be_allowed_with_and_the_picture_of_the_call() {
        let view = json!({ "kind": "command", "command": "npm test" });
        let card = PermissionCard {
            id: "p1".into(), tool_name: Some("Bash".into()), preview: Some(view.clone()),
            grants: vec![GrantOffer { id: "always".into(), label: "Bash(npm test) in this project".into(), suggestion: Some(0) }, GrantOffer { id: "bypass".into(), label: "Bypass".into(), suggestion: None }],
            ..Default::default()
        };
        let s = IslandSession { permission: Some(card), agent: "claude-code".into(), ..live("a", Phase::WaitingForApproval, 0) };
        let d = row_json(&s, T0, &Appearance::default(), true, RowPresentation::Notification, true)["detail"].clone();
        assert_eq!(d["view"], view);
        assert_eq!(d["grants"], json!([{ "id": "always", "label": "Bash(npm test) in this project", "suggestion": 0 }, { "id": "bypass", "label": "Bypass", "suggestion": null }]));
        // an agent that only allows or denies offers nothing more
        let plain = IslandSession { permission: Some(PermissionCard { id: "p2".into(), ..Default::default() }), ..live("b", Phase::WaitingForApproval, 0) };
        let d = row_json(&plain, T0, &Appearance::default(), true, RowPresentation::List, true)["detail"].clone();
        assert_eq!((d["grants"].clone(), d["view"].clone()), (json!([]), Value::Null));
    }

    #[test]
    fn a_plan_has_its_own_buttons_and_cannot_be_stopped() {
        let s = IslandSession { permission: Some(PermissionCard { id: "p".into(), tool_name: Some("ExitPlanMode".into()), primary_title: "Approve plan".into(), secondary_title: "Keep planning".into(), ..Default::default() }), agent: "claude-code".into(), ..live("a", Phase::WaitingForApproval, 0) };
        let d = row_json(&s, T0, &Appearance::default(), true, RowPresentation::List, true)["detail"].clone();
        assert_eq!((d["plan"].as_bool(), d["stoppable"].as_bool(), d["secondary"].as_str()), (Some(true), Some(false), Some("Keep planning")));
    }

    #[test]
    fn a_question_row_carries_its_questions_and_hides_a_repeated_title() {
        let q = QuestionCard {
            id: "q".into(), title: "Which database?".into(), options: vec![],
            questions: vec![QuestionItem { question: "which DATABASE?".into(), header: "DB".into(), options: vec![QuestionOption { label: "Postgres".into(), ..Default::default() }, QuestionOption { label: "Other".into(), allows_freeform: true, ..Default::default() }], multi_select: false }],
        };
        let s = IslandSession { question: Some(q), ..live("a", Phase::WaitingForAnswer, 0) };
        let d = row_json(&s, T0, &Appearance::default(), true, RowPresentation::List, true)["detail"].clone();
        assert_eq!(d["kind"], "question");
        assert_eq!(d["showsTitle"], false, "the same words as the one question");
        assert_eq!(d["showsGlobalReply"], false, "a freeform option has its own box");
        assert_eq!(d["items"][0]["options"][1]["freeform"], true);
        // a bare option list stands for one question
        let bare = QuestionCard { id: "b".into(), title: "Sure?".into(), options: vec!["Yes".into(), "No".into()], questions: vec![] };
        let items = structured_questions(&bare);
        assert_eq!((items.len(), items[0].question.as_str(), items[0].header.as_str(), items[0].options.len()), (1, "Sure?", "Answer needed", 2));
        let none = QuestionCard { id: "n".into(), title: "Tell me".into(), ..Default::default() };
        assert!(structured_questions(&none).is_empty());
        let free = row_json(&IslandSession { question: Some(none), ..live("a", Phase::WaitingForAnswer, 0) }, T0, &Appearance::default(), true, RowPresentation::List, true);
        assert_eq!(free["detail"]["showsGlobalReply"], true, "a question with no options is answered in the one text box");
    }

    #[test]
    fn a_completed_card_shows_the_answer_and_a_reply_box_only_when_the_terminal_can_be_typed_into() {
        let s = IslandSession { last_assistant_message: Some("All green.".into()), can_reply: true, agent: "claude-code".into(), ..live("a", Phase::Completed, 3) };
        let card = row_json(&s, T0, &Appearance::default(), true, RowPresentation::Notification, true);
        assert_eq!((card["detail"]["kind"].as_str(), card["detail"]["message"].as_str(), card["detail"]["canReply"].as_bool(), card["detail"]["recipient"].as_str()), (Some("completion"), Some("All green."), Some(true), Some("Claude")));
        assert_eq!(row_json(&s, T0, &Appearance::default(), true, RowPresentation::Notification, false)["detail"]["canReply"], false, "the reply switch is off");
        let list_row = row_json(&s, T0, &Appearance::default(), false, RowPresentation::List, true);
        assert!(list_row["detail"].is_null(), "in the list a finished row has no body unless it is the card");
        let empty = IslandSession { summary: "Completed".into(), ..live("a", Phase::Completed, 3) };
        assert!(row_json(&empty, T0, &Appearance::default(), true, RowPresentation::Notification, true)["detail"].is_null());
    }

    #[test]
    fn a_stale_row_folds_and_an_old_row_stays_closed_unless_it_is_the_card() {
        let old = IslandSession { latest_prompt: Some("p".into()), ..live("a", Phase::Completed, 400) };
        let j = row_json(&old, T0, &Appearance::default(), false, RowPresentation::List, true);
        assert_eq!((j["stale"].as_bool(), j["showsDetail"].as_bool(), j["presence"].as_str(), j["tint"].as_str()), (Some(true), Some(false), Some("inactive"), Some("inactive")));
        assert_eq!(j["expandedPromptLine"], "You: p", "opened by hand it still has its lines");
        let inactive = live("b", Phase::Completed, 1_500);
        let never = Appearance { completed_stale_threshold: crate::island_prefs::StaleThreshold::Never, ..Appearance::default() };
        assert_eq!(row_json(&inactive, T0, &never, true, RowPresentation::List, true)["showsDetail"], true, "the actionable one is open");
        assert_eq!(row_json(&inactive, T0, &never, false, RowPresentation::List, true)["showsDetail"], false);
    }

    #[test]
    fn a_completed_notification_headline_is_the_workspace_and_branch() {
        let s = IslandSession { workspace_name: Some("repo".into()), branch: Some("main".into()), initial_prompt: Some("Fix".into()), ..live("a", Phase::Completed, 1) };
        assert_eq!(s.row_headline(true), "repo (main)");
        assert_eq!(s.row_headline(false), "repo (main) \u{b7} Fix");
        let bare = IslandSession { workspace_name: None, title: String::new(), ..live("a", Phase::Completed, 1) };
        assert_eq!(bare.notification_workspace_headline(), "Codex".to_string().replace("Codex", "Codex"));
    }

    #[test]
    fn the_detail_line_budget_counts_what_a_row_shows() {
        let s = IslandSession { latest_prompt: Some("p".into()), subagents: vec![Subagent::default(), Subagent::default()], tasks: vec![Task { id: "1".into(), title: "t".into(), status: TaskStatus::Pending }], ..live("a", Phase::Running, 0) };
        assert_eq!(s.detail_line_count(T0), 1 + 1 + 1 + (1 + 2) + (1 + 1));
        assert_eq!(live("b", Phase::Completed, 5_000).detail_line_count(T0), 1);
    }
}
