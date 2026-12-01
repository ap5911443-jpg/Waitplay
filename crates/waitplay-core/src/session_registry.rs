// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Persisted session records: what survives a restart of the bridge. Port of `ClaudeSessionRegistry`, `CursorSessionRegistry`,
//! `OpenCodeSessionRegistry`, `PiSessionRegistry` and `CodexSessionStore` (`CodexTrackedSessionRecord`), which are the same record
//! with a different metadata field. One [`TrackedSessionRecord`] covers them all: `from_session` / `session` / `restorable_session`
//! behave like the Swift record of the session's tool, [`TrackedSessionRecord::should_restore_to_live_state`] like its
//! `shouldRestoreToLiveState`.
//!
//! The file is a JSON array of records (the Swift `[TrackedSessionRecord]`), written atomically.

use crate::session_state::{
    AgentSession, AgentTool, ClaudeSessionMetadata, CodexSessionMetadata, CursorSessionMetadata, GeminiSessionMetadata, HermesSessionMetadata,
    JumpTarget, Millis, OpenCodeSessionMetadata, PiSessionMetadata, SessionAttachmentState, SessionOrigin, SessionPhase,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Registries only keep (and restore) sessions touched in the last day.
pub const RESTORE_WINDOW_MS: Millis = 86_400_000;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackedSessionRecord {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub title: String,
    pub tool: AgentTool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,
    #[serde(default)]
    pub attachment_state: SessionAttachmentState,
    pub summary: String,
    pub phase: SessionPhase,
    pub updated_at: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen_at: Option<Millis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_target: Option<JumpTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_metadata: Option<CodexSessionMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_metadata: Option<ClaudeSessionMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_metadata: Option<GeminiSessionMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_code_metadata: Option<OpenCodeSessionMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_metadata: Option<CursorSessionMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_metadata: Option<PiSessionMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hermes_metadata: Option<HermesSessionMetadata>,
}

/// Session ids of the mock sessions old Open Island builds wrote to disk; never restored as real sessions.
const LEGACY_MOCK_SESSION_IDS: [&str; 16] = [
    "claude-fix-auth-bug",
    "codex-backend-server",
    "gemini-optimize-queries",
    "session-running",
    "session-recent",
    "session-claude-research",
    "session-personal",
    "session-open-agent-sdk",
    "session-voice-input",
    "session-agents",
    "session-claude",
    "session-hooks",
    "session-approval",
    "session-question",
    "session-completion",
    "session-completion-long",
];

/// `CodexInternalSessionFilter.isInternalReview(transcriptPath:)`: guardian review rollouts are internal Codex work, not
/// conversations. Reads at most 256 KiB; missing, incomplete or unfamiliar metadata keeps the session.
pub fn is_internal_codex_review(transcript_path: Option<&str>) -> bool {
    use std::io::Read;
    let Some(path) = transcript_path else { return false };
    let Ok(file) = std::fs::File::open(path) else { return false };
    let mut buf = Vec::new();
    if file.take(256 * 1024).read_to_end(&mut buf).is_err() {
        return false;
    }
    let first = buf.split(|b| *b == b'\n').next().unwrap_or(&[]);
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(first) else { return false };
    if v.get("type").and_then(|t| t.as_str()) != Some("session_meta") {
        return false;
    }
    let Some(payload) = v.get("payload") else { return false };
    if payload.get("thread_source").and_then(|t| t.as_str()) == Some("guardian_review") {
        return true;
    }
    payload.get("source").and_then(|s| s.get("subagent")).and_then(|s| s.get("other")).and_then(|o| o.as_str()) == Some("guardian")
}

impl TrackedSessionRecord {
    pub fn from_session(session: &AgentSession) -> TrackedSessionRecord {
        TrackedSessionRecord {
            session_id: session.id.clone(),
            title: session.title.clone(),
            tool: session.tool,
            origin: session.origin,
            attachment_state: session.attachment_state,
            summary: session.summary.clone(),
            phase: session.phase,
            updated_at: session.updated_at,
            first_seen_at: Some(session.first_seen_at),
            jump_target: session.jump_target.clone(),
            codex_metadata: session.codex_metadata.clone(),
            claude_metadata: session.claude_metadata.clone(),
            gemini_metadata: session.gemini_metadata.clone(),
            open_code_metadata: session.open_code_metadata.clone(),
            cursor_metadata: session.cursor_metadata.clone(),
            pi_metadata: session.pi_metadata.clone(),
            hermes_metadata: session.hermes_metadata.clone(),
        }
    }

    /// The session the record describes (`record.session`).
    pub fn session(&self) -> AgentSession {
        let mut s = AgentSession::new(&self.session_id, &self.title, self.tool, self.phase, &self.summary, self.updated_at);
        s.origin = self.origin;
        s.attachment_state = self.attachment_state;
        s.first_seen_at = self.first_seen_at.unwrap_or(self.updated_at);
        s.jump_target = self.jump_target.clone();
        s.codex_metadata = self.codex_metadata.as_ref().map(CodexSessionMetadata::sanitized_prompts);
        s.claude_metadata = self.claude_metadata.clone();
        s.gemini_metadata = self.gemini_metadata.clone();
        s.open_code_metadata = self.open_code_metadata.clone();
        s.cursor_metadata = self.cursor_metadata.clone();
        s.pi_metadata = self.pi_metadata.clone();
        s.hermes_metadata = self.hermes_metadata.clone();
        // Re-derive the Codex.app flag from the persisted terminal app so restarted sessions continue to use app-level liveness
        // rather than falling back to CLI subprocess matching (which would kill them).
        if self.tool == AgentTool::Codex {
            s.is_codex_app_session = self.jump_target.as_ref().map(|j| j.terminal_app.as_str()) == Some("Codex.app");
        }
        s
    }

    /// `restorableSession` / `restorableSession(at:)`: attachment is stale until a probe confirms it; Pi and Oh My Pi get a
    /// reconnect grace anchored at `restored_at` until their extension heartbeats again.
    pub fn restorable_session(&self, restored_at: Millis) -> AgentSession {
        let mut restored = self.session();
        restored.attachment_state = SessionAttachmentState::Stale;
        if self.tool.is_pi_family() && restored.origin != Some(SessionOrigin::Demo) {
            restored.is_hook_managed = true;
            restored.heartbeat_reconnect_started_at = Some(restored_at);
        }
        restored
    }

    pub fn should_restore_to_live_state(&self) -> bool {
        if self.origin == Some(SessionOrigin::Demo) {
            return false;
        }
        if self.tool == AgentTool::Codex {
            let path = self.codex_metadata.as_ref().and_then(|m| m.transcript_path.as_deref());
            return !LEGACY_MOCK_SESSION_IDS.contains(&self.session_id.as_str()) && !is_internal_codex_review(path);
        }
        true
    }
}

/// The records `SessionDiscoveryCoordinator` persists for a tool: live (non-demo) sessions touched in the last day; Claude keeps
/// only sessions with a jump target or transcript, Cursor those with a jump target or conversation id, Pi only sessions that have
/// not ended, and `exclude_prefix` drops synthetic Claude sessions.
pub fn records_to_persist(sessions: &[AgentSession], tool_family: &[AgentTool], now: Millis, exclude_prefix: &str) -> Vec<TrackedSessionRecord> {
    sessions
        .iter()
        .filter(|s| tool_family.contains(&s.tool) && s.is_tracked_live_session() && s.updated_at >= now - RESTORE_WINDOW_MS)
        .filter(|s| match s.tool {
            AgentTool::ClaudeCode => {
                (exclude_prefix.is_empty() || !s.id.starts_with(exclude_prefix))
                    && (s.jump_target.is_some() || s.claude_metadata.as_ref().and_then(|m| m.transcript_path.as_ref()).is_some())
            }
            AgentTool::Cursor => s.jump_target.is_some() || s.cursor_metadata.as_ref().and_then(|m| m.conversation_id.as_ref()).is_some(),
            AgentTool::Pi | AgentTool::OhMyPi => !s.is_session_ended,
            _ => true,
        })
        .map(TrackedSessionRecord::from_session)
        .collect()
}

pub fn load(path: &Path) -> Vec<TrackedSessionRecord> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save(path: &Path, records: &[TrackedSessionRecord]) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(records).map_err(std::io::Error::other)?;
    crate::paths::write_atomic(path, &bytes)
}

/// What `loadStartupDiscoveryPayload` keeps of a registry file: records touched in the last day that may return to the live state.
/// The second value says whether the file has to be rewritten without the dropped ones.
pub fn restorable_records(all: Vec<TrackedSessionRecord>, now: Millis) -> (Vec<TrackedSessionRecord>, bool) {
    let kept: Vec<TrackedSessionRecord> = all.iter().filter(|r| r.updated_at >= now - RESTORE_WINDOW_MS && r.should_restore_to_live_state()).cloned().collect();
    let needs_prune = kept != all;
    (kept, needs_prune)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, tool: AgentTool, at: Millis) -> AgentSession {
        let mut s = AgentSession::new(id, "t", tool, SessionPhase::Running, "s", at);
        s.origin = Some(SessionOrigin::Live);
        s
    }

    #[test]
    fn a_record_round_trips_through_json_and_back_to_the_session() {
        let mut s = session("c-1", AgentTool::ClaudeCode, 5_000);
        s.first_seen_at = 1_000;
        s.attachment_state = SessionAttachmentState::Attached;
        s.jump_target = Some(JumpTarget::new("Ghostty", "demo", "Claude"));
        s.claude_metadata = Some(ClaudeSessionMetadata { transcript_path: Some("/c.jsonl".into()), ..ClaudeSessionMetadata::default() });
        let rec = TrackedSessionRecord::from_session(&s);
        let json = serde_json::to_string(&rec).unwrap();
        let back: TrackedSessionRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back, rec);
        assert_eq!(back.session(), s);
        // restoring never trusts the attachment
        assert_eq!(back.restorable_session(9_000).attachment_state, SessionAttachmentState::Stale);
    }

    #[test]
    fn old_records_without_attachment_state_default_to_stale() {
        let json = r#"{"sessionID":"x","title":"t","tool":"codex","summary":"s","phase":"running","updatedAt":1}"#;
        let rec: TrackedSessionRecord = serde_json::from_str(json).unwrap();
        assert_eq!(rec.attachment_state, SessionAttachmentState::Stale);
        assert_eq!(rec.session().first_seen_at, 1);
    }

    #[test]
    fn restored_pi_session_is_hook_managed_with_a_reconnect_anchor() {
        for tool in [AgentTool::Pi, AgentTool::OhMyPi] {
            let mut s = session("p", tool, 100);
            s.attachment_state = SessionAttachmentState::Attached;
            s.first_seen_at = 10;
            let restored = TrackedSessionRecord::from_session(&s).restorable_session(500);
            assert!(restored.is_hook_managed);
            assert!(!restored.is_process_alive);
            assert_eq!(restored.last_heartbeat_at, None);
            assert_eq!(restored.heartbeat_reconnect_started_at, Some(500));
            assert_eq!(restored.attachment_state, SessionAttachmentState::Stale);
            assert_eq!(restored.phase, SessionPhase::Running);
            assert_eq!(restored.first_seen_at, 10);
        }
        // other tools are not given a grace anchor
        let c = TrackedSessionRecord::from_session(&session("c", AgentTool::ClaudeCode, 1)).restorable_session(500);
        assert_eq!(c.heartbeat_reconnect_started_at, None);
        assert!(!c.is_hook_managed);
    }

    #[test]
    fn codex_app_flag_is_rederived_from_the_jump_target() {
        let mut s = session("c", AgentTool::Codex, 1);
        s.jump_target = Some(JumpTarget::new("Codex.app", "w", "p"));
        assert!(TrackedSessionRecord::from_session(&s).session().is_codex_app_session);
        s.jump_target = Some(JumpTarget::new("Terminal", "w", "p"));
        assert!(!TrackedSessionRecord::from_session(&s).session().is_codex_app_session);
    }

    #[test]
    fn demo_legacy_mock_and_guardian_review_records_do_not_return() {
        let mut demo = session("d", AgentTool::ClaudeCode, 1);
        demo.origin = Some(SessionOrigin::Demo);
        assert!(!TrackedSessionRecord::from_session(&demo).should_restore_to_live_state());
        assert!(!TrackedSessionRecord::from_session(&session("session-running", AgentTool::Codex, 1)).should_restore_to_live_state());
        assert!(TrackedSessionRecord::from_session(&session("session-running", AgentTool::ClaudeCode, 1)).should_restore_to_live_state());

        let dir = std::env::temp_dir().join(format!("waitplay-registry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let guardian = dir.join("guardian.jsonl");
        std::fs::write(&guardian, "{\"type\":\"session_meta\",\"payload\":{\"thread_source\":\"guardian_review\"}}\n{}\n").unwrap();
        let normal = dir.join("normal.jsonl");
        std::fs::write(&normal, "{\"type\":\"session_meta\",\"payload\":{\"source\":\"cli\"}}\n").unwrap();
        let sub = dir.join("sub.jsonl");
        std::fs::write(&sub, "{\"type\":\"session_meta\",\"payload\":{\"source\":{\"subagent\":{\"other\":\"guardian\"}}}}\n").unwrap();
        assert!(is_internal_codex_review(guardian.to_str()));
        assert!(is_internal_codex_review(sub.to_str()));
        assert!(!is_internal_codex_review(normal.to_str()));
        assert!(!is_internal_codex_review(dir.join("missing.jsonl").to_str()));
        assert!(!is_internal_codex_review(None));
        let mut s = session("g", AgentTool::Codex, 1);
        s.codex_metadata = Some(CodexSessionMetadata { transcript_path: guardian.to_str().map(str::to_string), ..CodexSessionMetadata::default() });
        assert!(!TrackedSessionRecord::from_session(&s).should_restore_to_live_state());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persistence_filters_follow_the_tool_rules() {
        let now = 10 * RESTORE_WINDOW_MS;
        let mut claude_ok = session("claude-ok", AgentTool::ClaudeCode, now - 10);
        claude_ok.jump_target = Some(JumpTarget::new("Terminal", "w", "p"));
        let claude_bare = session("claude-bare", AgentTool::ClaudeCode, now - 10);
        let mut synthetic = session("syn-1", AgentTool::ClaudeCode, now - 10);
        synthetic.jump_target = Some(JumpTarget::new("Terminal", "w", "p"));
        let mut claude_old = session("claude-old", AgentTool::ClaudeCode, now - RESTORE_WINDOW_MS - 1);
        claude_old.jump_target = Some(JumpTarget::new("Terminal", "w", "p"));
        let all = vec![claude_ok, claude_bare, synthetic, claude_old];
        let ids: Vec<String> = records_to_persist(&all, &[AgentTool::ClaudeCode], now, "syn-").into_iter().map(|r| r.session_id).collect();
        assert_eq!(ids, vec!["claude-ok"]);

        let mut ended = session("pi-ended", AgentTool::Pi, now);
        ended.is_session_ended = true;
        let live = session("pi-live", AgentTool::OhMyPi, now);
        let ids: Vec<String> = records_to_persist(&[ended, live], &[AgentTool::Pi, AgentTool::OhMyPi], now, "").into_iter().map(|r| r.session_id).collect();
        assert_eq!(ids, vec!["pi-live"]);

        let (kept, prune) = restorable_records(vec![TrackedSessionRecord::from_session(&session("a", AgentTool::Codex, now)), TrackedSessionRecord::from_session(&session("b", AgentTool::Codex, 0))], now);
        assert_eq!(kept.len(), 1);
        assert!(prune);
    }

    #[test]
    fn save_and_load_use_a_json_array_file() {
        let dir = std::env::temp_dir().join(format!("waitplay-registry-io-{}", std::process::id()));
        let path = dir.join("claude-session-registry.json");
        assert!(load(&path).is_empty());
        let recs = vec![TrackedSessionRecord::from_session(&session("a", AgentTool::ClaudeCode, 1))];
        save(&path, &recs).unwrap();
        assert_eq!(load(&path), recs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // OpenCodeSessionRegistryTests.saveAndLoad
    #[test]
    fn an_opencode_record_keeps_its_metadata_through_the_file() {
        let dir = std::env::temp_dir().join(format!("waitplay-registry-opencode-{}", std::process::id()));
        let path = dir.join("opencode-session-registry.json");
        let mut s = session("opencode-1", AgentTool::OpenCode, 5_000);
        s.summary = "Testing OpenCode persistence".into();
        s.attachment_state = SessionAttachmentState::Attached;
        s.open_code_metadata = Some(OpenCodeSessionMetadata { initial_user_prompt: Some("Hello".into()), model: Some("gpt-4".into()), ..OpenCodeSessionMetadata::default() });
        save(&path, &[TrackedSessionRecord::from_session(&s)]).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].session_id, "opencode-1");
        assert_eq!(loaded[0].open_code_metadata.as_ref().and_then(|m| m.initial_user_prompt.as_deref()), Some("Hello"));
        assert_eq!(loaded[0].session().open_code_metadata, s.open_code_metadata);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // OpenCodeSessionRegistryTests.loadEmpty
    #[test]
    fn a_missing_opencode_registry_loads_empty() {
        let path = std::env::temp_dir().join(format!("waitplay-registry-missing-{}", std::process::id())).join("opencode-session-registry.json");
        assert!(load(&path).is_empty());
    }
}
