//! The link between Vibe Play's session record (`AgentSessionInfo`, what the bridge lists and the widget shows) and the Open Island
//! session model (`session_state::AgentSession`, what process monitoring and the terminal probes reason about).
//!
//! Both describe the same session: [`session_from_info`] builds the Open Island view of a Vibe Play session, [`info_from_session`]
//! the Vibe Play record of an Open Island session (a restored, discovered or process-made one), [`apply_jump_target`] writes a
//! resolved jump target back. No state is kept here.

use crate::claude::{workspace_name, ClaudeMeta};
use crate::process_monitoring::supported_terminal_app;
use crate::session_state::{
    AgentSession, AgentTool, ClaudeSessionMetadata, JumpTarget, SessionAttachmentState, SessionOrigin, SessionPhase, SessionState,
};
use crate::{AgentSessionInfo, AgentStatus};

/// Prefix of the ids the bridge invents for a Claude Code process whose session id it cannot know; the id of such a session is this
/// prefix and the process identity (`process_monitoring::process_identity_key`), the Open Island `syntheticClaudeSessionPrefix`.
pub const SYNTHETIC_PREFIX: &str = "found-";
/// Prefix of the id of a Cursor session made from a `cursor-agent` process (`process_monitoring::cursor_synthetic_session_id`).
pub const CURSOR_PROCESS_PREFIX: &str = "cursor-process:";

/// A session whose id says it was made from a process: no hook speaks for it, its visibility follows the process.
pub fn is_synthetic_id(id: &str) -> bool {
    id.starts_with(SYNTHETIC_PREFIX) || id.starts_with(CURSOR_PROCESS_PREFIX)
}

/// How a Vibe Play status reads in the Open Island phases: working and playing are running, a question to the user is an answer
/// the session waits for, everything else (idle, completed, failed) is a finished turn.
pub fn phase_of(status: AgentStatus) -> SessionPhase {
    match status {
        AgentStatus::Working | AgentStatus::GameActive => SessionPhase::Running,
        AgentStatus::WaitingForInput => SessionPhase::WaitingForAnswer,
        AgentStatus::Idle | AgentStatus::Completed | AgentStatus::Failed => SessionPhase::Completed,
    }
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// The jump target a session has: the one the terminal probes resolved, else what the hook reported (terminal program, folder,
/// terminal device, terminal identifiers).
pub fn jump_target_of_info(info: &AgentSessionInfo) -> JumpTarget {
    if let Some(j) = &info.jump_target {
        return j.clone();
    }
    let env = info.term_env.as_ref();
    let pick = |k: &str| env.and_then(|e| e.get(k)).cloned();
    let terminal_app = info.terminal.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "Unknown".to_string());
    let workspace = info.cwd.as_deref().map(workspace_name).unwrap_or_else(|| "Workspace".to_string());
    let name = AgentTool::from_agent_type(info.agent).map(|t| t.display_name().to_string()).unwrap_or_else(|| info.agent.as_str().to_string());
    JumpTarget {
        terminal_app,
        workspace_name: workspace,
        pane_title: format!("{} {}", name, short(&info.session_id)),
        working_directory: info.cwd.clone(),
        terminal_session_id: pick("itermSession").or_else(|| pick("ghosttyTerminal")).or_else(|| pick("weztermPane")).or_else(|| pick("kittyWindow")).or_else(|| pick("wtSession")),
        terminal_tty: info.tty.clone(),
        tmux_target: None,
        tmux_socket_path: pick("tmuxSocket"),
        warp_pane_uuid: None,
        codex_thread_id: None,
        guessed_ids: Vec::new(),
    }
}

/// The Claude metadata of a session (`ClaudeSessionMetadata`) from what the bridge keeps (`claude::ClaudeMeta`).
fn claude_metadata_of(info: &AgentSessionInfo) -> Option<ClaudeSessionMetadata> {
    let c = info.claude.as_ref()?;
    let m = ClaudeSessionMetadata {
        transcript_path: c.transcript.clone(),
        initial_user_prompt: c.initial_prompt.clone(),
        last_user_prompt: c.last_prompt.clone(),
        last_assistant_message: c.last_message.clone(),
        current_tool: info.tool.clone(),
        current_tool_input_preview: c.tool_preview.clone(),
        model: info.model.clone(),
        startup_source: c.source.clone(),
        permission_mode: c.permission_mode.clone(),
        agent_id: None,
        agent_type: None,
        worktree_branch: c.branch.clone(),
        active_subagents: c.subagents.clone(),
        active_tasks: c.tasks.clone(),
    };
    (!m.is_empty()).then_some(m)
}

/// The Open Island view of a Vibe Play session; `None` for an agent Open Island has no tool for (Cline, Antigravity).
pub fn session_from_info(info: &AgentSessionInfo) -> Option<AgentSession> {
    let tool = AgentTool::from_agent_type(info.agent)?;
    let jump = jump_target_of_info(info);
    let title = format!("{} \u{b7} {}", info.agent_display_name.clone().unwrap_or_else(|| tool.display_name().to_string()), jump.workspace_name);
    let summary = info
        .waiting_for_input_prompt
        .clone()
        .or_else(|| info.claude.as_ref().and_then(|c| c.summary.clone()))
        .or_else(|| info.intent.clone())
        .unwrap_or_default();
    let mut s = AgentSession::new(&info.session_id, &title, tool, phase_of(info.status), &summary, info.last_event_at);
    s.origin = Some(SessionOrigin::Live);
    s.first_seen_at = info.started_at;
    s.attachment_state = info.attachment_state.unwrap_or(SessionAttachmentState::Stale);
    s.jump_target = Some(jump);
    s.claude_metadata = claude_metadata_of(info);
    s.is_remote = info.remote;
    // a session invented from a process has no hook to end it: its visibility follows the process
    s.is_hook_managed = !is_synthetic_id(&info.session_id);
    s.is_process_alive = true;
    SessionState::refresh_codex_app_classification(&mut s);
    Some(s)
}

/// Writes a resolved jump target into the session record: the target itself, the terminal device and the terminal's name when the
/// record has none yet.
pub fn apply_jump_target(info: &mut AgentSessionInfo, target: &JumpTarget) {
    if let Some(tty) = target.terminal_tty.as_deref().filter(|t| !t.is_empty() && !target.is_guessed(crate::session_state::ID_TTY)) {
        info.tty = Some(tty.to_string());
    }
    if info.terminal.as_deref().is_none_or(|t| t.trim().is_empty() || t == "Unknown") && target.terminal_app != "Unknown" {
        info.terminal = Some(supported_terminal_app(Some(&target.terminal_app)).unwrap_or(&target.terminal_app).to_string());
    }
    info.jump_target = Some(target.clone());
}

/// The Vibe Play record of an Open Island session: what the bridge lists for a session it restored from its registry, discovered in
/// a transcript store, or made from a process. Such a session is idle (nothing found this way is ever working), has no process id
/// (the process scan attributes it) and carries its prompts, answer and transcript in the `claude` record the widget reads.
/// `None` for a tool without a Vibe Play agent.
pub fn info_from_session(s: &AgentSession) -> Option<AgentSessionInfo> {
    let agent = s.tool.to_agent_type()?;
    let j = s.jump_target.as_ref();
    let known = |t: &str| !t.trim().is_empty() && t != "Unknown";
    let terminal = j.map(|j| j.terminal_app.as_str()).filter(|t| known(t)).map(|t| supported_terminal_app(Some(t)).unwrap_or(t).to_string());
    let non_empty = |v: &Option<String>| v.clone().filter(|t| !t.trim().is_empty());
    let mut meta = if let Some(c) = &s.claude_metadata {
        ClaudeMeta {
            initial_prompt: non_empty(&c.initial_user_prompt),
            last_prompt: non_empty(&c.last_user_prompt),
            last_message: non_empty(&c.last_assistant_message),
            tool_preview: non_empty(&c.current_tool_input_preview),
            permission_mode: non_empty(&c.permission_mode),
            source: non_empty(&c.startup_source),
            branch: non_empty(&c.worktree_branch),
            transcript: non_empty(&c.transcript_path),
            subagents: c.active_subagents.clone(),
            tasks: c.active_tasks.clone(),
            ..ClaudeMeta::default()
        }
    } else if let Some(c) = &s.codex_metadata {
        ClaudeMeta {
            initial_prompt: non_empty(&c.initial_user_prompt),
            last_prompt: non_empty(&c.last_user_prompt),
            last_message: non_empty(&c.last_assistant_message),
            tool_preview: non_empty(&c.current_command_preview),
            transcript: non_empty(&c.transcript_path),
            ..ClaudeMeta::default()
        }
    } else if let Some(c) = &s.open_code_metadata {
        ClaudeMeta {
            initial_prompt: non_empty(&c.initial_user_prompt),
            last_prompt: non_empty(&c.last_user_prompt),
            last_message: non_empty(&c.last_assistant_message),
            tool_preview: non_empty(&c.current_tool_input_preview),
            ..ClaudeMeta::default()
        }
    } else if let Some(c) = &s.cursor_metadata {
        ClaudeMeta {
            initial_prompt: non_empty(&c.initial_user_prompt),
            last_prompt: non_empty(&c.last_user_prompt),
            last_message: non_empty(&c.last_assistant_message),
            tool_preview: non_empty(&c.current_command_preview).or_else(|| non_empty(&c.current_tool_input_preview)),
            transcript: non_empty(&c.transcript_path),
            ..ClaudeMeta::default()
        }
    } else {
        ClaudeMeta::default()
    };
    if !s.summary.trim().is_empty() {
        meta.summary = Some(s.summary.clone());
    }
    let model = s
        .claude_metadata
        .as_ref()
        .and_then(|m| m.model.clone())
        .or_else(|| s.open_code_metadata.as_ref().and_then(|m| m.model.clone()))
        .or_else(|| s.cursor_metadata.as_ref().and_then(|m| m.model.clone()));
    Some(AgentSessionInfo {
        session_id: s.id.clone(),
        agent,
        status: AgentStatus::Idle,
        started_at: s.first_seen_at,
        last_event_at: s.updated_at,
        current_task_started_at: None,
        last_task_duration_ms: None,
        total_tasks_completed: 0,
        waiting_for_input_prompt: None,
        last_error: None,
        model,
        tool: None,
        intent: None,
        agent_display_name: None,
        terminal,
        cwd: j.and_then(|j| j.working_directory.clone()),
        pid: None,
        tty: j.and_then(|j| j.terminal_tty.clone()),
        term_env: None,
        discovered: !s.is_hook_managed,
        remote: s.is_remote,
        claude: (!meta.is_empty()).then_some(meta),
        jump_target: s.jump_target.clone(),
        process_alive: Some(s.is_process_alive && !s.is_session_ended),
        attachment_state: Some(s.attachment_state),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentType;

    fn info(id: &str, agent: AgentType, status: AgentStatus) -> AgentSessionInfo {
        serde_json::from_value(serde_json::json!({
            "sessionId": id, "agent": agent.as_str(), "status": serde_json::to_value(status).unwrap(),
            "startedAt": 1000, "lastEventAt": 2000, "totalTasksCompleted": 0
        }))
        .unwrap()
    }

    #[test]
    fn statuses_map_to_phases() {
        assert_eq!(phase_of(AgentStatus::Working), SessionPhase::Running);
        assert_eq!(phase_of(AgentStatus::GameActive), SessionPhase::Running);
        assert_eq!(phase_of(AgentStatus::WaitingForInput), SessionPhase::WaitingForAnswer);
        for s in [AgentStatus::Idle, AgentStatus::Completed, AgentStatus::Failed] {
            assert_eq!(phase_of(s), SessionPhase::Completed);
        }
    }

    #[test]
    fn a_hooked_session_becomes_a_hook_managed_live_session() {
        let mut i = info("abcdef123456", AgentType::ClaudeCode, AgentStatus::Working);
        i.cwd = Some("/Users/me/proj".into());
        i.tty = Some("/dev/ttys004".into());
        i.terminal = Some("Ghostty".into());
        let s = session_from_info(&i).unwrap();
        assert_eq!(s.tool, AgentTool::ClaudeCode);
        assert_eq!(s.title, "Claude Code \u{b7} proj");
        assert_eq!(s.phase, SessionPhase::Running);
        assert!(s.is_hook_managed && s.is_process_alive && s.is_tracked_live_session());
        assert_eq!((s.first_seen_at, s.updated_at), (1000, 2000));
        let j = s.jump_target.unwrap();
        assert_eq!(j.terminal_app, "Ghostty");
        assert_eq!(j.terminal_tty.as_deref(), Some("/dev/ttys004"));
        assert_eq!(j.working_directory.as_deref(), Some("/Users/me/proj"));
        assert_eq!(j.pane_title, "Claude Code abcdef12");
    }

    #[test]
    fn found_sessions_are_not_hook_managed_and_cline_has_no_tool() {
        let found = session_from_info(&info("found-codex-4242", AgentType::Codex, AgentStatus::Idle)).unwrap();
        assert!(!found.is_hook_managed);
        assert_eq!(found.phase, SessionPhase::Completed);
        assert!(session_from_info(&info("x", AgentType::Cline, AgentStatus::Idle)).is_none());
    }

    #[test]
    fn apply_jump_target_fills_the_record_without_overwriting_a_known_terminal() {
        let mut i = info("s", AgentType::Codex, AgentStatus::Idle);
        let t = JumpTarget { terminal_tty: Some("/dev/ttys009".into()), ..JumpTarget::new("ghostty", "w", "p") };
        apply_jump_target(&mut i, &t);
        assert_eq!(i.tty.as_deref(), Some("/dev/ttys009"));
        assert_eq!(i.terminal.as_deref(), Some("Ghostty"));
        assert_eq!(i.jump_target.as_ref(), Some(&t));
        i.terminal = Some("iTerm".into());
        apply_jump_target(&mut i, &JumpTarget::new("Terminal", "w", "p"));
        assert_eq!(i.terminal.as_deref(), Some("iTerm"));
        // a resolved target wins over a rebuilt one
        assert_eq!(jump_target_of_info(&i).terminal_app, "Terminal");
    }

    #[test]
    fn claude_meta_maps_to_session_metadata() {
        let mut i = info("c", AgentType::ClaudeCode, AgentStatus::Working);
        i.tool = Some("Bash".into());
        i.claude = Some(crate::claude::ClaudeMeta {
            last_prompt: Some("fix it".into()),
            transcript: Some("/t.jsonl".into()),
            branch: Some("main".into()),
            ..Default::default()
        });
        let s = session_from_info(&i).unwrap();
        assert_eq!(s.current_tool_name(), Some("Bash"));
        assert_eq!(s.latest_user_prompt_text(), Some("fix it"));
        assert_eq!(s.tracking_transcript_path(), Some("/t.jsonl"));
        assert_eq!(s.claude_metadata.unwrap().worktree_branch.as_deref(), Some("main"));
    }
}
