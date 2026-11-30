//! The session list survives a restart of the bridge (or of the whole app): it is written to `sessions.json` in the app support folder
//! whenever it changed, and read back when the bridge starts. What comes back is what a restart cannot have kept alive: a session
//! that was working, playing or waiting for the user is idle again (the task it was doing is not known to be running), nothing older
//! than a day returns, and the list is capped. Processes are never restored (their ids mean nothing after a restart).

use crate::limits::MAX_SESSIONS;
use crate::session_manager::SessionManager;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use waitplay_core::{now_ms, AgentSessionInfo, AgentStatus};

/// Sessions with no activity for this long are not restored.
pub const MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
/// How often the list is compared with what is on disk. A change is written within this time; an unchanged list costs one comparison.
const SAVE_EVERY: Duration = Duration::from_secs(3);
const FILE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionFile {
    version: u32,
    saved_at: i64,
    sessions: Vec<AgentSessionInfo>,
}

pub fn default_path() -> PathBuf {
    waitplay_core::paths::app_support_dir().join("sessions.json")
}

/// What goes to disk for a session: no free text (the user's task summary, the agent's question, an error message), no tool name
/// (it only means something while the task runs) and no process id or terminal device (they mean nothing after a restart).
fn for_disk(s: &AgentSessionInfo) -> AgentSessionInfo {
    let mut out = s.clone();
    out.intent = None;
    out.waiting_for_input_prompt = None;
    out.last_error = None;
    out.tool = None;
    out.pid = None;
    out.tty = None;
    out.claude = None; // prompts and answers stay out of the file; a Claude session's transcript tells them again after a restart
    out.jump_target = None; // resolved again by the terminal probes after a restart
    out
}

pub fn encode(sessions: &[AgentSessionInfo], saved_at: i64) -> Vec<u8> {
    let file = SessionFile { version: FILE_VERSION, saved_at, sessions: sessions.iter().map(for_disk).collect() };
    serde_json::to_vec_pretty(&file).unwrap_or_default()
}

/// The sessions in a file's bytes; nothing for a missing, damaged or newer-format file (it is simply replaced at the next save).
pub fn decode(bytes: &[u8]) -> Vec<AgentSessionInfo> {
    match serde_json::from_slice::<SessionFile>(bytes) {
        Ok(f) if f.version == FILE_VERSION => f.sessions,
        _ => Vec::new(),
    }
}

pub fn load(path: &Path) -> Vec<AgentSessionInfo> {
    std::fs::read(path).map(|b| decode(&b)).unwrap_or_default()
}

pub fn save(path: &Path, sessions: &[AgentSessionInfo]) -> std::io::Result<()> {
    waitplay_core::paths::write_atomic(path, &encode(sessions, now_ms()))
}

/// The restart rules, applied to what was read from disk at time `now`.
pub fn restorable(list: Vec<AgentSessionInfo>, now: i64) -> Vec<AgentSessionInfo> {
    let mut out: Vec<AgentSessionInfo> = Vec::new();
    for mut s in list {
        if s.session_id.is_empty() || now - s.last_event_at > MAX_AGE_MS || out.iter().any(|o| o.session_id == s.session_id) {
            continue;
        }
        if matches!(s.status, AgentStatus::Working | AgentStatus::GameActive | AgentStatus::WaitingForInput) {
            s.status = AgentStatus::Idle;
        }
        s.current_task_started_at = None;
        s.waiting_for_input_prompt = None;
        s.tool = None;
        s.pid = None;
        s.tty = None;
        out.push(s);
    }
    out.sort_by(|a, b| b.last_event_at.cmp(&a.last_event_at));
    out.truncate(MAX_SESSIONS);
    out
}

/// Loads the saved list into `sessions`; how many came back.
pub fn restore_into(sessions: &SessionManager, path: &Path) -> usize {
    let list = restorable(load(path), now_ms());
    let n = list.len();
    sessions.restore(list);
    n
}

/// Keeps the file current: every few seconds, writes the list if it differs from what was written last. Dropped with the runtime.
pub fn spawn_saver(sessions: Arc<SessionManager>, path: PathBuf) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut last: Vec<u8> = Vec::new();
        loop {
            tokio::time::sleep(SAVE_EVERY).await;
            let now = sessions.get_all_sessions();
            // `savedAt` is left out of the comparison, so a quiet list is not rewritten every few seconds
            let body = encode(&now, 0);
            if body == last {
                continue;
            }
            let path = path.clone();
            let bytes = encode(&now, now_ms());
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
    use waitplay_core::AgentType;

    const NOW: i64 = 1_800_000_000_000;

    fn session(id: &str, status: AgentStatus, age_ms: i64) -> AgentSessionInfo {
        let mut s: AgentSessionInfo = serde_json::from_value(serde_json::json!({
            "sessionId": id, "agent": "claude-code", "status": status, "startedAt": NOW - age_ms - 5_000, "lastEventAt": NOW - age_ms, "totalTasksCompleted": 3,
        }))
        .unwrap();
        s.current_task_started_at = Some(NOW - age_ms - 1_000);
        s.last_task_duration_ms = Some(1_234);
        s.waiting_for_input_prompt = Some("Claude needs your permission to use Bash".into());
        s.last_error = Some("boom".into());
        s.model = Some("opus".into());
        s.tool = Some("Bash".into());
        s.intent = Some("fix the login bug".into());
        s.agent_display_name = Some("Claude Code".into());
        s.terminal = Some("Windows Terminal".into());
        s.cwd = Some("C:\\work\\app".into());
        s.pid = Some(4242);
        s.tty = Some("/dev/ttys003".into());
        s.discovered = true;
        s
    }

    #[test]
    fn a_saved_list_comes_back_with_project_agent_and_terminal() {
        let list = vec![session("a", AgentStatus::Completed, 60_000), session("b", AgentStatus::Idle, 120_000)];
        let back = restorable(decode(&encode(&list, NOW)), NOW);
        assert_eq!(back.len(), 2);
        let a = back.iter().find(|s| s.session_id == "a").unwrap();
        assert_eq!(a.status, AgentStatus::Completed);
        assert_eq!(a.agent, AgentType::ClaudeCode);
        assert_eq!(a.cwd.as_deref(), Some("C:\\work\\app"));
        assert_eq!(a.terminal.as_deref(), Some("Windows Terminal"));
        assert_eq!(a.model.as_deref(), Some("opus"));
        assert_eq!(a.total_tasks_completed, 3);
        assert_eq!(a.last_event_at, NOW - 60_000, "the time of the last activity is kept, never refreshed");
        assert!(a.discovered, "a session that was listed as open stays listed until a look at the processes says otherwise");
    }

    #[test]
    fn a_running_state_is_never_resurrected() {
        for status in [AgentStatus::Working, AgentStatus::GameActive, AgentStatus::WaitingForInput] {
            let back = restorable(vec![session("x", status, 1_000)], NOW);
            assert_eq!(back[0].status, AgentStatus::Idle, "{status:?} must come back idle");
            assert_eq!(back[0].current_task_started_at, None);
            assert_eq!(back[0].waiting_for_input_prompt, None);
            assert_eq!(back[0].tool, None);
        }
        for status in [AgentStatus::Idle, AgentStatus::Completed, AgentStatus::Failed] {
            assert_eq!(restorable(vec![session("x", status, 1_000)], NOW)[0].status, status);
        }
    }

    #[test]
    fn processes_and_free_text_are_not_kept() {
        let back = restorable(decode(&encode(&[session("x", AgentStatus::Completed, 1_000)], NOW)), NOW);
        assert_eq!(back[0].pid, None);
        assert_eq!(back[0].tty, None);
        assert_eq!(back[0].intent, None);
        assert_eq!(back[0].last_error, None);
        let bytes = String::from_utf8(encode(&[session("x", AgentStatus::Completed, 1_000)], NOW)).unwrap();
        assert!(!bytes.contains("fix the login bug") && !bytes.contains("Bash") && !bytes.contains("boom"), "no free text on disk");
        assert!(!bytes.contains("4242") && !bytes.contains("ttys003"), "no process id or terminal device on disk");
    }

    #[test]
    fn sessions_older_than_a_day_are_dropped() {
        let list = vec![session("fresh", AgentStatus::Idle, MAX_AGE_MS - 1_000), session("old", AgentStatus::Idle, MAX_AGE_MS + 1_000)];
        let back = restorable(list, NOW);
        assert_eq!(back.iter().map(|s| s.session_id.as_str()).collect::<Vec<_>>(), vec!["fresh"]);
    }

    #[test]
    fn the_list_is_capped_keeping_the_most_recent_and_ids_are_unique() {
        let mut list: Vec<AgentSessionInfo> = (0..MAX_SESSIONS + 30).map(|i| session(&format!("s{i}"), AgentStatus::Idle, 1_000 + i as i64)).collect();
        list.push(session("s0", AgentStatus::Idle, 5));
        let back = restorable(list, NOW);
        assert_eq!(back.len(), MAX_SESSIONS);
        assert_eq!(back[0].session_id, "s0");
        assert!(back.windows(2).all(|w| w[0].last_event_at >= w[1].last_event_at));
        assert_eq!(back.iter().filter(|s| s.session_id == "s0").count(), 1);
    }

    #[test]
    fn a_missing_damaged_or_newer_file_restores_nothing() {
        assert!(decode(b"").is_empty());
        assert!(decode(b"not json").is_empty());
        assert!(decode(br#"{"version":99,"savedAt":1,"sessions":[]}"#).is_empty());
        assert!(load(Path::new("definitely/not/here/sessions.json")).is_empty());
    }

    #[test]
    fn save_and_load_round_trip_through_a_file() {
        let dir = std::env::temp_dir().join(format!("wp-persist-{}", std::process::id()));
        let path = dir.join("sessions.json");
        let list = vec![session("a", AgentStatus::Working, 1_000)];
        save(&path, &list).unwrap();
        let back = load(&path);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].session_id, "a");
        assert_eq!(back[0].status, AgentStatus::Working, "the file holds the state as it was; the restart rules apply when restoring");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn the_manager_restores_into_idle_sessions_without_notifying() {
        let sm = SessionManager::default();
        let heard: Arc<std::sync::Mutex<usize>> = Arc::default();
        let sink = heard.clone();
        sm.on_session_change(Arc::new(move |_| *sink.lock().unwrap() += 1));
        let now = now_ms();
        let mut s = session("w", AgentStatus::Working, 1_000);
        s.last_event_at = now - 1_000;
        sm.restore(restorable(vec![s], now));
        let got = sm.get_session("w").unwrap();
        assert_eq!(got.status, AgentStatus::Idle);
        assert_eq!(*heard.lock().unwrap(), 0, "restoring is not an event");
        assert_eq!(sm.get_active_count(), 1);
        sm.clear_all();
    }
}
