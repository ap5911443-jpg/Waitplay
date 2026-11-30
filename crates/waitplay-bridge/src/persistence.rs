// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The session list survives a restart of the bridge (or of the whole app): the Open Island session registry
//! (`waitplay_core::session_registry`: a JSON array of `TrackedSessionRecord`, the format of `ClaudeSessionRegistry` and its siblings) is
//! written to `session-registry.json` in the app support folder whenever it changed, and read back when the bridge starts, together
//! with the Claude sessions the agent's own transcript store still has (`waitplay_core::session_discovery`).
//!
//! What comes back is what a restart cannot have kept alive: every session is a finished, stale one (the task it was doing is not
//! known to be running) that the next look at the processes has to confirm, nothing older than a day returns, and the list is capped.
//! Processes are never restored (their ids mean nothing after a restart), and no free text beyond the session's own summary and prompts
//! (which the registry format carries) is written.

use crate::limits::MAX_SESSIONS;
use crate::session_manager::SessionManager;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use waitplay_core::now_ms;
use waitplay_core::session_discovery::{load_startup_discovery, startup_sessions};
use waitplay_core::session_registry::{self, TrackedSessionRecord};

/// How often the list is compared with what is on disk. A change is written within this time; an unchanged list costs one comparison.
const SAVE_EVERY: Duration = Duration::from_secs(3);

pub fn default_path() -> PathBuf {
    waitplay_core::paths::app_support_dir().join("session-registry.json")
}

/// The bytes of a registry file.
pub fn encode(records: &[TrackedSessionRecord]) -> Vec<u8> {
    serde_json::to_vec_pretty(records).unwrap_or_default()
}

pub fn save(path: &Path, records: &[TrackedSessionRecord]) -> std::io::Result<()> {
    session_registry::save(path, records)
}

/// `SessionDiscoveryCoordinator.loadStartupDiscoveryPayload` + `applyStartupDiscoveryPayload` into `sessions`: the registry's records
/// (pruned on disk when some may not return) and the Claude transcripts of `claude_root`, newest first up to the cap. How many
/// sessions came back.
pub fn restore_into(sessions: &SessionManager, path: &Path, claude_root: Option<&Path>) -> usize {
    let now = now_ms();
    let payload = load_startup_discovery(path, claude_root, now);
    if payload.records_need_prune {
        // best effort: the next save writes the list anyway
        let _ = save(path, &payload.records);
    }
    let mut list = startup_sessions(&payload, now);
    list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    list.truncate(MAX_SESSIONS);
    sessions.restore(list)
}

/// Keeps the file current: every few seconds, writes the registry if it differs from what was written last. Dropped with the runtime.
pub fn spawn_saver(sessions: Arc<SessionManager>, path: PathBuf) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut last: Vec<u8> = Vec::new();
        loop {
            tokio::time::sleep(SAVE_EVERY).await;
            let body = encode(&sessions.registry_records());
            if body == last {
                continue;
            }
            let path = path.clone();
            let bytes = body.clone();
            let wrote = tokio::task::spawn_blocking(move || waitplay_core::paths::write_atomic(&path, &bytes)).await;
            match wrote {
                Ok(Ok(())) => last = body,
                Ok(Err(e)) => eprintln!("[Vibe Play Bridge] could not save the session list: {}", e),
                Err(_) => {}
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use waitplay_core::session_state::{
        AgentSession, AgentTool, ClaudeSessionMetadata, JumpTarget, SessionAttachmentState, SessionOrigin, SessionPhase,
    };
    use waitplay_core::{AgentEvent, AgentEventPayload, AgentStatus, AgentType};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wp-persist-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn claude_session(id: &str, phase: SessionPhase, age_ms: i64, now: i64) -> AgentSession {
        let mut s = AgentSession::new(id, "Claude \u{b7} app", AgentTool::ClaudeCode, phase, "fix the login bug", now - age_ms);
        s.origin = Some(SessionOrigin::Live);
        s.attachment_state = SessionAttachmentState::Attached;
        s.jump_target = Some(JumpTarget { working_directory: Some("C:\\work\\app".into()), ..JumpTarget::new("Windows Terminal", "app", "Claude") });
        s.claude_metadata = Some(ClaudeSessionMetadata { last_user_prompt: Some("fix it".into()), model: Some("opus".into()), ..ClaudeSessionMetadata::default() });
        s
    }

    fn record(s: &AgentSession) -> TrackedSessionRecord {
        TrackedSessionRecord::from_session(s)
    }

    #[test]
    fn the_registry_is_the_open_island_record_array() {
        let now = now_ms();
        let bytes = encode(&[record(&claude_session("a", SessionPhase::Completed, 60_000, now))]);
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let first = &v[0];
        assert_eq!(first["sessionID"], "a");
        assert_eq!(first["tool"], "claudeCode");
        assert_eq!(first["phase"], "completed");
        assert_eq!(first["jumpTarget"]["terminalApp"], "Windows Terminal");
        assert_eq!(first["claudeMetadata"]["lastUserPrompt"], "fix it");
    }

    #[test]
    fn save_and_load_round_trip_through_a_file() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("session-registry.json");
        let now = now_ms();
        let rec = record(&claude_session("a", SessionPhase::Completed, 1_000, now));
        save(&path, std::slice::from_ref(&rec)).unwrap();
        assert_eq!(session_registry::load(&path), vec![rec]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_or_damaged_file_restores_nothing() {
        let dir = temp_dir("damaged");
        let path = dir.join("session-registry.json");
        assert!(session_registry::load(&path).is_empty());
        std::fs::write(&path, b"not json").unwrap();
        assert!(session_registry::load(&path).is_empty());
        std::fs::write(&path, br#"{"version":1,"savedAt":1,"sessions":[]}"#).unwrap();
        assert!(session_registry::load(&path).is_empty(), "the old format is not read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn the_manager_restores_finished_stale_sessions_without_notifying_and_lists_them_once_a_process_is_seen() {
        let dir = temp_dir("restore");
        let path = dir.join("session-registry.json");
        let now = now_ms();
        let running = claude_session("w", SessionPhase::Running, 1_000, now);
        let old = claude_session("old", SessionPhase::Completed, 90_000_000, now);
        save(&path, &[record(&running), record(&old)]).unwrap();

        let sm = SessionManager::default();
        let heard: Arc<std::sync::Mutex<usize>> = Arc::default();
        let sink = heard.clone();
        sm.on_session_change(Arc::new(move |_| *sink.lock().unwrap() += 1));
        assert_eq!(restore_into(&sm, &path, None), 1, "nothing older than a day returns");
        let got = sm.get_session("w").unwrap();
        assert_eq!(got.status, AgentStatus::Idle, "a restart cannot have kept a task running");
        assert_eq!(got.cwd.as_deref(), Some("C:\\work\\app"));
        assert_eq!(got.terminal.as_deref(), Some("Windows Terminal"));
        assert_eq!(got.model.as_deref(), Some("opus"));
        assert_eq!(*heard.lock().unwrap(), 0, "restoring is not an event");
        assert!(sm.get_all_sessions().is_empty(), "a restored session is listed once a look at the processes confirms it");
        assert!(sm.get_session("old").is_none());
        let pruned = session_registry::load(&path);
        assert_eq!(pruned.len(), 1, "the file was rewritten without what may not return");

        // the first word of its agent makes it a live, hook-managed session again
        sm.process_event(&AgentEventPayload {
            agent: AgentType::ClaudeCode,
            session_id: "w".into(),
            event: AgentEvent::TaskStarted,
            timestamp: now_ms(),
            model: None,
            terminal: None,
            data: None,
        });
        assert_eq!(sm.get_all_sessions().len(), 1);
        // and the registry now holds it with its new state
        assert_eq!(sm.registry_records().len(), 1);
        sm.clear_all();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn claude_transcripts_are_discovered_at_startup() {
        let dir = temp_dir("transcripts");
        let root = dir.join("projects").join("-w-app");
        std::fs::create_dir_all(&root).unwrap();
        let ts = "2026-01-01T00:00:00.000Z";
        std::fs::write(
            root.join("abc-123.jsonl"),
            format!(
                "{{\"sessionId\":\"abc-123\",\"cwd\":\"/w/app\",\"timestamp\":\"{ts}\",\"message\":{{\"role\":\"user\",\"content\":\"hello there\"}}}}\n"
            ),
        )
        .unwrap();
        let sm = SessionManager::default();
        let n = restore_into(&sm, &dir.join("none.json"), Some(&dir.join("projects")));
        assert_eq!(n, 1);
        let s = sm.get_session("abc-123").unwrap();
        assert_eq!(s.agent, AgentType::ClaudeCode);
        assert_eq!(s.cwd.as_deref(), Some("/w/app"));
        sm.clear_all();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
