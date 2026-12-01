// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Sessions of agents that were started before the bridge (or whose bridge restarted): what survives in the registry file, what the
//! agents' own transcript stores still say. Port of `SessionDiscoveryCoordinator`'s startup half (`loadStartupDiscoveryPayload`,
//! `mergeDiscoveredSessions` and the per-metadata mergers) and of `ClaudeTranscriptDiscovery`'s `AgentSession` construction.
//!
//! Everything here is pure data in, data out; the bridge owns the state and calls it at startup (`waitplay-bridge/src/liveness.rs`).

use crate::claude::workspace_name;
use crate::claude_transcript::Recovered;
use crate::session_registry::{restorable_records, TrackedSessionRecord};
use crate::session_state::{
    AgentSession, AgentTool, ClaudeSessionMetadata, CodexSessionMetadata, CursorSessionMetadata, JumpTarget, Millis, OpenCodeSessionMetadata, PiSessionMetadata,
    SessionAttachmentState, SessionOrigin, SessionPhase, SessionState,
};
use std::collections::HashMap;

/// `ClaudeTranscriptDiscovery.parseSession`'s session: a finished turn the user can jump to, stale until a probe confirms it. A
/// desktop-app transcript gets the `Claude.app` jump target (the app runs a TTY-less subprocess process discovery cannot see).
pub fn session_from_recovered(r: &Recovered) -> AgentSession {
    let workspace = workspace_name(&r.cwd);
    let metadata = ClaudeSessionMetadata {
        transcript_path: Some(r.transcript.clone()),
        initial_user_prompt: r.initial_prompt.clone(),
        last_user_prompt: r.last_prompt.clone(),
        last_assistant_message: r.last_assistant.clone(),
        current_tool: r.current_tool.clone(),
        current_tool_input_preview: r.current_tool_preview.clone(),
        model: r.model.clone(),
        ..ClaudeSessionMetadata::default()
    };
    let summary = r.last_assistant.clone().or_else(|| r.last_prompt.clone()).unwrap_or_else(|| format!("Recovered Claude session in {}.", workspace));
    let mut s = AgentSession::new(&r.session_id, &format!("Claude \u{b7} {}", workspace), AgentTool::ClaudeCode, SessionPhase::Completed, &summary, r.updated_at);
    s.origin = Some(SessionOrigin::Live);
    s.attachment_state = SessionAttachmentState::Stale;
    s.jump_target = Some(JumpTarget {
        working_directory: Some(r.cwd.clone()),
        ..JumpTarget::new(
            if r.is_desktop() { "Claude.app" } else { "Unknown" },
            &workspace,
            &format!("Claude {}", r.session_id.chars().take(8).collect::<String>()),
        )
    });
    s.claude_metadata = (!metadata.is_empty()).then_some(metadata);
    s
}

// ── merge

fn merge_attachment_state(existing: SessionAttachmentState, discovered: SessionAttachmentState) -> SessionAttachmentState {
    use SessionAttachmentState::*;
    match (existing, discovered) {
        (Attached, _) | (_, Attached) => Attached,
        (Stale, _) | (_, Stale) => Stale,
        (Detached, Detached) => Detached,
    }
}

fn pick(a: &Option<String>, b: &Option<String>) -> Option<String> {
    a.clone().or_else(|| b.clone())
}

fn merge_open_code(existing: &Option<OpenCodeSessionMetadata>, discovered: &Option<OpenCodeSessionMetadata>) -> Option<OpenCodeSessionMetadata> {
    let Some(e) = existing else { return discovered.clone().filter(|m| !m.is_empty()) };
    let Some(d) = discovered else { return Some(e.clone()).filter(|m| !m.is_empty()) };
    let merged = OpenCodeSessionMetadata {
        initial_user_prompt: e.initial_user_prompt.clone().or_else(|| d.initial_user_prompt.clone()).or_else(|| d.last_user_prompt.clone()),
        last_user_prompt: pick(&d.last_user_prompt, &e.last_user_prompt),
        last_assistant_message: pick(&d.last_assistant_message, &e.last_assistant_message),
        current_tool: pick(&d.current_tool, &e.current_tool),
        current_tool_input_preview: pick(&d.current_tool_input_preview, &e.current_tool_input_preview),
        model: pick(&d.model, &e.model),
    };
    (!merged.is_empty()).then_some(merged)
}

fn merge_pi(existing: &Option<PiSessionMetadata>, discovered: &Option<PiSessionMetadata>) -> Option<PiSessionMetadata> {
    let Some(e) = existing else { return discovered.clone().filter(|m| !m.is_empty()) };
    let Some(d) = discovered else { return Some(e.clone()).filter(|m| !m.is_empty()) };
    let merged = PiSessionMetadata::merged(Some(e), d, false);
    (!merged.is_empty()).then_some(merged)
}

fn merge_cursor(existing: &Option<CursorSessionMetadata>, discovered: &Option<CursorSessionMetadata>) -> Option<CursorSessionMetadata> {
    let Some(e) = existing else { return discovered.clone().filter(|m| !m.is_empty()) };
    let Some(d) = discovered else { return Some(e.clone()).filter(|m| !m.is_empty()) };
    let merged = CursorSessionMetadata {
        conversation_id: pick(&d.conversation_id, &e.conversation_id),
        generation_id: pick(&d.generation_id, &e.generation_id),
        workspace_roots: d.workspace_roots.clone().or_else(|| e.workspace_roots.clone()),
        initial_user_prompt: e.initial_user_prompt.clone().or_else(|| d.initial_user_prompt.clone()).or_else(|| d.last_user_prompt.clone()),
        last_user_prompt: pick(&d.last_user_prompt, &e.last_user_prompt),
        last_assistant_message: pick(&d.last_assistant_message, &e.last_assistant_message),
        current_tool: pick(&d.current_tool, &e.current_tool),
        current_tool_input_preview: pick(&d.current_tool_input_preview, &e.current_tool_input_preview),
        current_command_preview: pick(&d.current_command_preview, &e.current_command_preview),
        model: pick(&d.model, &e.model),
        transcript_path: pick(&d.transcript_path, &e.transcript_path),
    };
    (!merged.is_empty()).then_some(merged)
}

fn merge_codex(existing: &Option<CodexSessionMetadata>, discovered: &Option<CodexSessionMetadata>) -> Option<CodexSessionMetadata> {
    // `mergeCodexMetadata` reads both sides through `sanitizedPrompts`
    let existing = &existing.as_ref().map(CodexSessionMetadata::sanitized_prompts);
    let discovered = &discovered.as_ref().map(CodexSessionMetadata::sanitized_prompts);
    let Some(e) = existing else { return discovered.clone().filter(|m| !m.is_empty()) };
    let Some(d) = discovered else { return Some(e.clone()).filter(|m| !m.is_empty()) };
    let merged = CodexSessionMetadata {
        transcript_path: pick(&d.transcript_path, &e.transcript_path),
        initial_user_prompt: e.initial_user_prompt.clone().or_else(|| d.initial_user_prompt.clone()).or_else(|| d.last_user_prompt.clone()),
        last_user_prompt: pick(&d.last_user_prompt, &e.last_user_prompt),
        last_assistant_message: pick(&d.last_assistant_message, &e.last_assistant_message),
        current_tool: pick(&d.current_tool, &e.current_tool),
        current_command_preview: pick(&d.current_command_preview, &e.current_command_preview),
    };
    (!merged.is_empty()).then_some(merged)
}

fn merge_claude(existing: &Option<ClaudeSessionMetadata>, discovered: &Option<ClaudeSessionMetadata>) -> Option<ClaudeSessionMetadata> {
    let Some(e) = existing else { return discovered.clone().filter(|m| !m.is_empty()) };
    let Some(d) = discovered else { return Some(e.clone()).filter(|m| !m.is_empty()) };
    let merged = ClaudeSessionMetadata {
        transcript_path: pick(&d.transcript_path, &e.transcript_path),
        initial_user_prompt: e.initial_user_prompt.clone().or_else(|| d.initial_user_prompt.clone()).or_else(|| d.last_user_prompt.clone()),
        last_user_prompt: pick(&d.last_user_prompt, &e.last_user_prompt),
        last_assistant_message: pick(&d.last_assistant_message, &e.last_assistant_message),
        current_tool: pick(&d.current_tool, &e.current_tool),
        current_tool_input_preview: pick(&d.current_tool_input_preview, &e.current_tool_input_preview),
        model: pick(&d.model, &e.model),
        startup_source: pick(&d.startup_source, &e.startup_source),
        permission_mode: pick(&d.permission_mode, &e.permission_mode),
        agent_id: pick(&d.agent_id, &e.agent_id),
        agent_type: pick(&d.agent_type, &e.agent_type),
        worktree_branch: pick(&d.worktree_branch, &e.worktree_branch),
        active_subagents: if e.active_subagents.is_empty() { d.active_subagents.clone() } else { e.active_subagents.clone() },
        active_tasks: if e.active_tasks.is_empty() { d.active_tasks.clone() } else { e.active_tasks.clone() },
    };
    (!merged.is_empty()).then_some(merged)
}

/// `merge(discovered:into:)`: a newer discovery refreshes the title, phase and summary; the metadata is merged field by field; the
/// monitor's liveness decision (`is_process_alive`, `process_not_seen_count`, `is_session_ended`) stays the existing one, so
/// re-reading an unchanged transcript cannot revive a session whose process is gone.
pub fn merge(discovered: &AgentSession, existing: &AgentSession) -> AgentSession {
    let mut merged = existing.clone();
    if discovered.updated_at >= existing.updated_at {
        merged.title = discovered.title.clone();
        merged.updated_at = discovered.updated_at;
        // rollouts do not carry the hook bridge's actionable requests: only the request lifecycle dismisses those controls
        let preserves_desktop_request = discovered.is_codex_app_session
            && ((existing.phase == SessionPhase::WaitingForApproval && existing.permission_request.is_some() && discovered.permission_request.is_none())
                || (existing.phase == SessionPhase::WaitingForAnswer && existing.question_prompt.is_some() && discovered.question_prompt.is_none()));
        if !preserves_desktop_request {
            merged.phase = discovered.phase;
            merged.summary = discovered.summary.clone();
            merged.permission_request = discovered.permission_request.clone();
            merged.question_prompt = discovered.question_prompt.clone();
        }
    }
    merged.origin = existing.origin.or(discovered.origin);
    merged.attachment_state = merge_attachment_state(existing.attachment_state, discovered.attachment_state);
    let existing_unknown_codex = existing.tool == AgentTool::Codex && existing.jump_target.as_ref().is_some_and(|j| j.terminal_app.eq_ignore_ascii_case("Unknown"));
    if existing_unknown_codex && discovered.jump_target.as_ref().is_some_and(|j| j.terminal_app == "Codex.app") {
        merged.jump_target = discovered.jump_target.clone();
    } else {
        merged.jump_target = existing.jump_target.clone().or_else(|| discovered.jump_target.clone());
    }
    merged.codex_metadata = merge_codex(&existing.codex_metadata, &discovered.codex_metadata);
    merged.claude_metadata = merge_claude(&existing.claude_metadata, &discovered.claude_metadata);
    merged.open_code_metadata = merge_open_code(&existing.open_code_metadata, &discovered.open_code_metadata);
    merged.cursor_metadata = merge_cursor(&existing.cursor_metadata, &discovered.cursor_metadata);
    merged.pi_metadata = merge_pi(&existing.pi_metadata, &discovered.pi_metadata);
    // once a session is identified as a Codex.app session by any source, the flag stays so liveness uses the app-level check
    merged.is_codex_app_session = existing.is_codex_app_session || discovered.is_codex_app_session;
    merged
}

/// The id of an existing session whose Claude transcript is the discovered session's (a resumed session has a new id but the same
/// transcript file).
fn existing_session_id_matching_transcript(discovered: &AgentSession, sessions: &HashMap<String, AgentSession>) -> Option<String> {
    let path = discovered.claude_metadata.as_ref()?.transcript_path.as_deref().filter(|p| !p.is_empty())?;
    sessions.iter().find(|(_, s)| s.claude_metadata.as_ref().and_then(|m| m.transcript_path.as_deref()) == Some(path)).map(|(id, _)| id.clone())
}

/// `mergeDiscoveredSessions`: each discovered session is merged into the session with its id, else into the one with its transcript,
/// else added. Returns every session (the existing ones first in no particular order, like the Swift dictionary).
pub fn merge_discovered_sessions(existing: &[AgentSession], discovered: Vec<AgentSession>) -> Vec<AgentSession> {
    let mut by_id: HashMap<String, AgentSession> = existing.iter().map(|s| (s.id.clone(), s.clone())).collect();
    for d in discovered {
        if let Some(e) = by_id.get(&d.id) {
            let merged = merge(&d, e);
            by_id.insert(d.id.clone(), merged);
        } else if let Some(id) = existing_session_id_matching_transcript(&d, &by_id) {
            let merged = merge(&d, &by_id[&id]);
            by_id.insert(id, merged);
        } else {
            by_id.insert(d.id.clone(), d);
        }
    }
    by_id.into_values().collect()
}

// ── startup

/// What `loadStartupDiscoveryPayload` collects off the main thread: the registry's restorable records and the Claude sessions the
/// transcript store still has.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StartupDiscovery {
    pub records: Vec<TrackedSessionRecord>,
    /// The registry file held records that must not return (older than a day, demo, internal): rewrite it without them.
    pub records_need_prune: bool,
    pub discovered_claude_sessions: Vec<AgentSession>,
}

/// Files read: the registry at `registry_path` and the Claude transcripts under `claude_root`. `max_age_ms`/`max_files` are Open
/// Island's one day and 40 files.
pub fn load_startup_discovery(registry_path: &std::path::Path, claude_root: Option<&std::path::Path>, now: Millis) -> StartupDiscovery {
    let (records, records_need_prune) = restorable_records(crate::session_registry::load(registry_path), now);
    let discovered_claude_sessions = claude_root
        .map(|root| crate::claude_transcript::discover_recent(root, now, 86_400_000, 40).iter().map(session_from_recovered).collect())
        .unwrap_or_default();
    StartupDiscovery { records, records_need_prune, discovered_claude_sessions }
}

/// `applyStartupDiscoveryPayload` on a fresh state: the restored sessions (stale until a probe confirms them), then the discovered
/// Claude sessions merged in. A restored session is a finished turn: a restart cannot have kept a task running.
pub fn startup_sessions(payload: &StartupDiscovery, restored_at: Millis) -> Vec<AgentSession> {
    let restored: Vec<AgentSession> = payload
        .records
        .iter()
        .map(|r| {
            let mut s = r.restorable_session(restored_at);
            if matches!(s.phase, SessionPhase::Running | SessionPhase::WaitingForAnswer | SessionPhase::WaitingForApproval) {
                s.phase = SessionPhase::Completed;
            }
            s
        })
        .collect();
    let base = merge_discovered_sessions(&[], restored);
    if payload.discovered_claude_sessions.is_empty() {
        return base;
    }
    merge_discovered_sessions(&base, payload.discovered_claude_sessions.clone())
}

/// The state the bridge starts with.
pub fn startup_state(payload: &StartupDiscovery, restored_at: Millis) -> SessionState {
    SessionState::new(startup_sessions(payload, restored_at))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude(id: &str, at: Millis, transcript: Option<&str>) -> AgentSession {
        let mut s = AgentSession::new(id, "Claude \u{b7} w", AgentTool::ClaudeCode, SessionPhase::Completed, "old", at);
        s.origin = Some(SessionOrigin::Live);
        s.claude_metadata = transcript.map(|t| ClaudeSessionMetadata { transcript_path: Some(t.into()), ..ClaudeSessionMetadata::default() });
        s
    }

    #[test]
    fn a_newer_discovery_refreshes_phase_and_summary_but_keeps_liveness() {
        let mut existing = claude("a", 1_000, Some("/t.jsonl"));
        existing.is_process_alive = true;
        existing.process_not_seen_count = 1;
        existing.is_session_ended = true;
        let mut found = claude("a", 2_000, Some("/t.jsonl"));
        found.summary = "new".into();
        found.title = "Claude \u{b7} renamed".into();
        let merged = merge_discovered_sessions(&[existing], vec![found]);
        assert_eq!(merged.len(), 1);
        let m = &merged[0];
        assert_eq!((m.summary.as_str(), m.title.as_str(), m.updated_at), ("new", "Claude \u{b7} renamed", 2_000));
        assert!(m.is_process_alive && m.is_session_ended && m.process_not_seen_count == 1);
    }

    #[test]
    fn an_older_discovery_changes_no_text() {
        let existing = claude("a", 5_000, None);
        let mut found = claude("a", 1_000, None);
        found.summary = "older".into();
        let merged = merge_discovered_sessions(&[existing], vec![found]);
        assert_eq!((merged[0].summary.as_str(), merged[0].updated_at), ("old", 5_000));
    }

    #[test]
    fn a_resumed_session_merges_into_the_one_that_owns_its_transcript() {
        let existing = claude("old-id", 1_000, Some("/same.jsonl"));
        let found = claude("new-id", 2_000, Some("/same.jsonl"));
        let merged = merge_discovered_sessions(&[existing], vec![found]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, "old-id");
        assert_eq!(merged[0].updated_at, 2_000);
    }

    #[test]
    fn unknown_sessions_are_added() {
        let merged = merge_discovered_sessions(&[claude("a", 1, None)], vec![claude("b", 2, Some("/b.jsonl"))]);
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn attachment_states_merge_attached_over_stale_over_detached() {
        use SessionAttachmentState::*;
        assert_eq!(merge_attachment_state(Detached, Attached), Attached);
        assert_eq!(merge_attachment_state(Detached, Stale), Stale);
        assert_eq!(merge_attachment_state(Stale, Detached), Stale);
        assert_eq!(merge_attachment_state(Detached, Detached), Detached);
    }

    #[test]
    fn claude_metadata_merges_field_by_field() {
        let e = Some(ClaudeSessionMetadata { initial_user_prompt: Some("first".into()), last_user_prompt: Some("old".into()), ..Default::default() });
        let d = Some(ClaudeSessionMetadata { transcript_path: Some("/t".into()), last_user_prompt: Some("new".into()), model: Some("m".into()), ..Default::default() });
        let m = merge_claude(&e, &d).unwrap();
        assert_eq!(m.initial_user_prompt.as_deref(), Some("first"));
        assert_eq!(m.last_user_prompt.as_deref(), Some("new"));
        assert_eq!((m.transcript_path.as_deref(), m.model.as_deref()), (Some("/t"), Some("m")));
        assert_eq!(merge_claude(&None, &Some(ClaudeSessionMetadata::default())), None);
    }

    #[test]
    fn merging_codex_metadata_replaces_an_injected_cached_initial_prompt_only() {
        let injected = "<environment_context>\n<cwd>/work</cwd>\n</environment_context>";
        let existing = Some(CodexSessionMetadata { initial_user_prompt: Some(injected.into()), last_user_prompt: Some("keep me".into()), ..CodexSessionMetadata::default() });
        let discovered = Some(CodexSessionMetadata { initial_user_prompt: Some("real first prompt".into()), last_user_prompt: Some("latest".into()), ..CodexSessionMetadata::default() });
        let merged = merge_codex(&existing, &discovered).unwrap();
        // the injected block is no prompt: the discovered first prompt takes its place; the newer last prompt wins as before
        assert_eq!((merged.initial_user_prompt.as_deref(), merged.last_user_prompt.as_deref()), (Some("real first prompt"), Some("latest")));

        // a discovered prompt that is only context is dropped, and what is cached stays
        let context_only = Some(CodexSessionMetadata { last_user_prompt: Some(injected.into()), ..CodexSessionMetadata::default() });
        let kept = merge_codex(&existing, &context_only).unwrap();
        assert_eq!((kept.initial_user_prompt.as_deref(), kept.last_user_prompt.as_deref()), (None, Some("keep me")));
        assert_eq!(merge_codex(&None, &context_only), None);
    }

    #[test]
    fn an_unknown_codex_terminal_is_upgraded_to_codex_app() {
        let mut existing = AgentSession::new("c", "t", AgentTool::Codex, SessionPhase::Completed, "", 1);
        existing.jump_target = Some(JumpTarget::new("Unknown", "w", "p"));
        let mut found = AgentSession::new("c", "t", AgentTool::Codex, SessionPhase::Completed, "", 2);
        found.jump_target = Some(JumpTarget::new("Codex.app", "w", "p"));
        found.is_codex_app_session = true;
        let m = merge(&found, &existing);
        assert_eq!(m.jump_target.unwrap().terminal_app, "Codex.app");
        assert!(m.is_codex_app_session);
    }

    #[test]
    fn a_recovered_claude_transcript_becomes_a_stale_finished_session() {
        let r = Recovered {
            session_id: "abcdef123456".into(),
            cwd: "/Users/me/proj".into(),
            entrypoint: Some("claude-desktop".into()),
            updated_at: 9,
            last_prompt: Some("fix it".into()),
            transcript: "/t.jsonl".into(),
            ..Recovered::default()
        };
        let s = session_from_recovered(&r);
        assert_eq!((s.phase, s.attachment_state, s.summary.as_str()), (SessionPhase::Completed, SessionAttachmentState::Stale, "fix it"));
        let j = s.jump_target.unwrap();
        assert_eq!((j.terminal_app.as_str(), j.workspace_name.as_str(), j.pane_title.as_str()), ("Claude.app", "proj", "Claude abcdef12"));
        assert_eq!(s.claude_metadata.unwrap().transcript_path.as_deref(), Some("/t.jsonl"));
        let cli = session_from_recovered(&Recovered { entrypoint: Some("cli".into()), ..r });
        assert_eq!(cli.jump_target.unwrap().terminal_app, "Unknown");
    }

    #[test]
    fn startup_restores_records_as_finished_stale_sessions_and_merges_discovered_ones() {
        let mut running = claude("r", 5_000, Some("/r.jsonl"));
        running.phase = SessionPhase::Running;
        running.attachment_state = SessionAttachmentState::Attached;
        let payload = StartupDiscovery {
            records: vec![TrackedSessionRecord::from_session(&running)],
            records_need_prune: false,
            discovered_claude_sessions: vec![claude("d", 6_000, Some("/d.jsonl")), claude("r2", 7_000, Some("/r.jsonl"))],
        };
        let sessions = startup_sessions(&payload, 10_000);
        assert_eq!(sessions.len(), 2);
        let r = sessions.iter().find(|s| s.id == "r").unwrap();
        assert_eq!((r.phase, r.attachment_state, r.updated_at), (SessionPhase::Completed, SessionAttachmentState::Stale, 7_000));
        assert!(sessions.iter().any(|s| s.id == "d"));
    }

    #[test]
    fn load_startup_discovery_prunes_old_records() {
        let dir = std::env::temp_dir().join(format!("wp-startup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("registry.json");
        let now = 200_000_000;
        let fresh = TrackedSessionRecord::from_session(&claude("fresh", now - 1_000, None));
        let old = TrackedSessionRecord::from_session(&claude("old", now - 90_000_000, None));
        crate::session_registry::save(&path, &[fresh, old]).unwrap();
        let payload = load_startup_discovery(&path, None, now);
        assert_eq!(payload.records.len(), 1);
        assert!(payload.records_need_prune);
        assert!(payload.discovered_claude_sessions.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
