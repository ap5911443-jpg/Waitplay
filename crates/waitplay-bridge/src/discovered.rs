//! Agents the app found by looking at the running processes, before (or without) any hook firing. The app posts the whole list it
//! sees (`POST /discovered`); [`plan`] decides, from that list and the sessions the bridge already has, which sessions the processes
//! belong to, which are new idle sessions, and which listed sessions have no process any more. Pure, so every rule is unit tested.

use serde_json::Value;
use std::collections::HashSet;
use waitplay_core::{AgentSessionInfo, AgentStatus, AgentType};

/// Processes accepted from one report.
const MAX_FOUND: usize = 128;
/// Prefix of the ids the bridge invents for a process whose real session id it cannot know.
pub const SYNTHETIC_PREFIX: &str = "found-";

/// One running agent process, as the app reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub agent: AgentType,
    pub pid: u32,
    pub cwd: String,
    pub tty: String,
    pub terminal: String,
    /// The agent's own session id when the command line says it (`--resume <id>`); empty otherwise.
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// The process belongs to this existing session: remember the process and mark the session as open.
    Claim { session: String, found: usize },
    /// A process nobody knows: a new idle session.
    Create { found: usize },
    /// A listed session whose process is gone but which did real work: keep it, stop listing it as open.
    Release { session: String },
    /// A listed session that existed only because of a process, and the process is gone.
    Remove { session: String },
}

pub fn synthetic_id(agent: AgentType, pid: u32) -> String {
    format!("{}{}-{}", SYNTHETIC_PREFIX, agent.as_str(), pid)
}

pub fn is_synthetic(session_id: &str) -> bool {
    session_id.starts_with(SYNTHETIC_PREFIX)
}

/// Two paths name the same folder: separators, a trailing separator and letter case (Windows and macOS volumes ignore it) do not matter.
pub fn same_dir(a: &str, b: &str) -> bool {
    fn norm(p: &str) -> String {
        let p = p.strip_prefix("\\\\?\\").unwrap_or(p);
        p.replace('\\', "/").trim_end_matches('/').to_lowercase()
    }
    !a.is_empty() && !b.is_empty() && norm(a) == norm(b)
}

fn tty_ok(t: &str) -> bool {
    !t.is_empty() && t.len() <= 40 && t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '.'))
}

/// The processes of a `POST /discovered` body: `{ "processes": [ { agent, pid, cwd?, tty?, terminal?, sessionId? } ] }`.
/// Entries that make no sense are skipped; one process is listed once.
pub fn parse(body: &Value) -> Vec<Found> {
    let Some(list) = body.get("processes").and_then(Value::as_array) else { return Vec::new() };
    let mut out: Vec<Found> = Vec::new();
    for item in list.iter().filter_map(Value::as_object) {
        let Some(agent) = item.get("agent").and_then(Value::as_str).and_then(AgentType::parse) else { continue };
        let Some(pid) = item.get("pid").and_then(Value::as_u64).filter(|p| *p > 0 && *p <= u32::MAX as u64) else { continue };
        if out.iter().any(|f| f.pid == pid as u32) {
            continue;
        }
        let text = |k: &str, max: usize| item.get(k).and_then(Value::as_str).unwrap_or("").chars().take(max).collect::<String>();
        let tty = text("tty", 40);
        let session_id = text("sessionId", 128);
        out.push(Found {
            agent,
            pid: pid as u32,
            cwd: text("cwd", 400),
            tty: if tty_ok(&tty) { tty } else { String::new() },
            terminal: text("terminal", 40),
            session_id: if session_id.trim().is_empty() || is_synthetic(&session_id) { String::new() } else { session_id },
        });
        if out.len() >= MAX_FOUND {
            break;
        }
    }
    out
}

fn is_busy(s: &AgentSessionInfo) -> bool {
    matches!(s.status, AgentStatus::Working | AgentStatus::GameActive | AgentStatus::WaitingForInput)
}

/// Matches the running processes with the sessions the bridge has.
///  1. a session that already knows the process (same agent, same pid), or that has the id the process's command line names;
///  2. otherwise a session of the same agent in the same folder that no other process claimed and whose recorded process is not
///     running (a hook records its own parent, a restored session none): most recently active first;
///  3. otherwise a new session.
/// Then every listed (`discovered`) session nobody claimed lost its process.
pub fn plan(sessions: &[AgentSessionInfo], found: &[Found]) -> Vec<Action> {
    let live: HashSet<u32> = found.iter().map(|f| f.pid).collect();
    let mut claimed: HashSet<&str> = HashSet::new();
    let mut matched: Vec<Option<&str>> = vec![None; found.len()];

    for (i, f) in found.iter().enumerate() {
        let by_pid = sessions.iter().find(|s| s.agent == f.agent && s.pid == Some(f.pid) && !claimed.contains(s.session_id.as_str()));
        let by_id = || sessions.iter().find(|s| !f.session_id.is_empty() && s.session_id == f.session_id && s.agent == f.agent && !claimed.contains(s.session_id.as_str()));
        if let Some(s) = by_pid.or_else(by_id) {
            claimed.insert(&s.session_id);
            matched[i] = Some(&s.session_id);
        }
    }
    for (i, f) in found.iter().enumerate() {
        if matched[i].is_some() {
            continue;
        }
        let best = sessions
            .iter()
            .filter(|s| s.agent == f.agent && !claimed.contains(s.session_id.as_str()))
            .filter(|s| s.cwd.as_deref().is_some_and(|c| same_dir(c, &f.cwd)))
            .filter(|s| s.pid.map_or(true, |p| !live.contains(&p)))
            .max_by_key(|s| (is_busy(s), s.last_event_at));
        if let Some(s) = best {
            claimed.insert(&s.session_id);
            matched[i] = Some(&s.session_id);
        }
    }

    let mut actions = Vec::new();
    for (i, m) in matched.iter().enumerate() {
        match m {
            Some(id) => actions.push(Action::Claim { session: (*id).to_string(), found: i }),
            None => actions.push(Action::Create { found: i }),
        }
    }
    for s in sessions.iter().filter(|s| s.discovered && !claimed.contains(s.session_id.as_str())) {
        if is_synthetic(&s.session_id) && !is_busy(s) {
            actions.push(Action::Remove { session: s.session_id.clone() });
        } else {
            actions.push(Action::Release { session: s.session_id.clone() });
        }
    }
    actions
}

/// Synthetic sessions that a real session (one with a hook-given id) has taken over: same agent, same folder or same process.
pub fn absorbed_by(real: &AgentSessionInfo, sessions: &[AgentSessionInfo]) -> Vec<String> {
    if is_synthetic(&real.session_id) {
        return Vec::new();
    }
    sessions
        .iter()
        .filter(|s| is_synthetic(&s.session_id) && s.agent == real.agent && s.status == AgentStatus::Idle)
        .filter(|s| real.cwd.as_deref().is_some_and(|c| s.cwd.as_deref().is_some_and(|d| same_dir(c, d))) || (real.pid.is_some() && real.pid == s.pid))
        .map(|s| s.session_id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session(id: &str, agent: AgentType, cwd: Option<&str>, pid: Option<u32>, status: AgentStatus, discovered: bool) -> AgentSessionInfo {
        let mut s: AgentSessionInfo = serde_json::from_value(json!({ "sessionId": id, "agent": agent.as_str(), "status": status, "startedAt": 1, "lastEventAt": 1_000, "totalTasksCompleted": 0 })).unwrap();
        s.cwd = cwd.map(str::to_string);
        s.pid = pid;
        s.discovered = discovered;
        s
    }

    fn found(agent: AgentType, pid: u32, cwd: &str) -> Found {
        Found { agent, pid, cwd: cwd.into(), tty: String::new(), terminal: String::new(), session_id: String::new() }
    }

    #[test]
    fn parses_processes_and_skips_nonsense() {
        let body = json!({ "processes": [
            { "agent": "claude-code", "pid": 10, "cwd": "C:\\work\\app", "tty": "/dev/ttys003", "terminal": "iTerm2" },
            { "agent": "nonsense", "pid": 11 },
            { "agent": "codex", "pid": 0 },
            { "agent": "codex", "pid": 12, "tty": "bad tty!", "sessionId": "found-codex-12" },
            { "agent": "omp", "pid": 10 },
            "junk",
        ] });
        let list = parse(&body);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].agent, AgentType::ClaudeCode);
        assert_eq!(list[0].tty, "/dev/ttys003");
        assert_eq!(list[0].terminal, "iTerm2");
        assert_eq!(list[1].agent, AgentType::Codex);
        assert_eq!(list[1].tty, "", "a tty with odd characters is dropped");
        assert_eq!(list[1].session_id, "", "an id of the synthetic kind is never taken from the outside");
        assert!(parse(&json!({})).is_empty());
        assert!(parse(&json!({ "processes": "x" })).is_empty());
    }

    #[test]
    fn parse_caps_the_list() {
        let many: Vec<Value> = (1..=500).map(|p| json!({ "agent": "codex", "pid": p })).collect();
        assert_eq!(parse(&json!({ "processes": many })).len(), MAX_FOUND);
    }

    #[test]
    fn folders_compare_without_separator_or_case() {
        assert!(same_dir("C:\\Work\\App\\", "c:/work/app"));
        assert!(same_dir("\\\\?\\C:\\work\\app", "C:\\work\\app"));
        assert!(!same_dir("C:\\work\\app", "C:\\work\\app2"));
        assert!(!same_dir("", ""));
    }

    #[test]
    fn an_unknown_process_becomes_a_new_session() {
        let f = [found(AgentType::ClaudeCode, 10, "/w/a")];
        assert_eq!(plan(&[], &f), vec![Action::Create { found: 0 }]);
    }

    #[test]
    fn a_process_is_matched_by_pid_before_folder() {
        let s = [
            session("hooked", AgentType::ClaudeCode, Some("/w/a"), Some(10), AgentStatus::Idle, true),
            session("other", AgentType::ClaudeCode, Some("/w/a"), None, AgentStatus::Idle, false),
        ];
        let f = [found(AgentType::ClaudeCode, 10, "/w/a")];
        assert_eq!(plan(&s, &f), vec![Action::Claim { session: "hooked".into(), found: 0 }]);
    }

    #[test]
    fn a_hook_session_in_the_same_folder_is_claimed_instead_of_duplicated() {
        // the hook recorded its own parent (pid 5, not an agent process); the agent itself is pid 10
        let s = [session("real", AgentType::ClaudeCode, Some("C:\\Work\\App"), Some(5), AgentStatus::Working, false)];
        let f = [found(AgentType::ClaudeCode, 10, "c:/work/app")];
        assert_eq!(plan(&s, &f), vec![Action::Claim { session: "real".into(), found: 0 }]);
    }

    #[test]
    fn two_processes_in_one_folder_claim_two_sessions_and_the_third_is_new() {
        let mut a = session("a", AgentType::Codex, Some("/w"), None, AgentStatus::Idle, false);
        a.last_event_at = 5;
        let mut b = session("b", AgentType::Codex, Some("/w"), None, AgentStatus::Idle, false);
        b.last_event_at = 9;
        let f = [found(AgentType::Codex, 1, "/w"), found(AgentType::Codex, 2, "/w"), found(AgentType::Codex, 3, "/w")];
        let acts = plan(&[a, b], &f);
        assert_eq!(acts[0], Action::Claim { session: "b".into(), found: 0 }, "the most recently active session goes first");
        assert_eq!(acts[1], Action::Claim { session: "a".into(), found: 1 });
        assert_eq!(acts[2], Action::Create { found: 2 });
    }

    #[test]
    fn a_session_of_another_agent_or_folder_is_left_alone() {
        let s = [
            session("x", AgentType::Omp, Some("/w/a"), None, AgentStatus::Idle, false),
            session("y", AgentType::ClaudeCode, Some("/w/b"), None, AgentStatus::Idle, false),
        ];
        assert_eq!(plan(&s, &[found(AgentType::ClaudeCode, 10, "/w/a")]), vec![Action::Create { found: 0 }]);
    }

    #[test]
    fn a_session_whose_recorded_process_is_another_running_agent_is_not_stolen() {
        let s = [session("x", AgentType::Codex, Some("/w"), Some(2), AgentStatus::Idle, true)];
        let f = [found(AgentType::Codex, 1, "/w"), found(AgentType::Codex, 2, "/w")];
        let acts = plan(&s, &f);
        assert_eq!(acts, vec![Action::Create { found: 0 }, Action::Claim { session: "x".into(), found: 1 }]);
    }

    #[test]
    fn the_id_on_the_command_line_names_the_session() {
        let s = [session("abc-123", AgentType::ClaudeCode, None, None, AgentStatus::Completed, false)];
        let mut f = found(AgentType::ClaudeCode, 10, "/w");
        f.session_id = "abc-123".into();
        assert_eq!(plan(&s, &[f]), vec![Action::Claim { session: "abc-123".into(), found: 0 }]);
    }

    #[test]
    fn listed_sessions_without_a_process_are_released_or_removed() {
        let s = [
            session("found-codex-7", AgentType::Codex, Some("/w"), Some(7), AgentStatus::Idle, true),
            session("real", AgentType::ClaudeCode, Some("/w"), Some(8), AgentStatus::Completed, true),
            session("never-listed", AgentType::ClaudeCode, Some("/z"), None, AgentStatus::Idle, false),
        ];
        let acts = plan(&s, &[]);
        assert_eq!(acts, vec![Action::Remove { session: "found-codex-7".into() }, Action::Release { session: "real".into() }]);
    }

    #[test]
    fn a_real_session_absorbs_the_synthetic_one_of_its_folder() {
        let synthetic = session("found-claude-code-10", AgentType::ClaudeCode, Some("C:\\Work\\App"), Some(10), AgentStatus::Idle, true);
        let other = session("found-claude-code-11", AgentType::ClaudeCode, Some("C:\\Other"), Some(11), AgentStatus::Idle, true);
        let real = session("uuid-1", AgentType::ClaudeCode, Some("c:/work/app"), Some(5), AgentStatus::Working, false);
        let all = [synthetic, other, real.clone()];
        assert_eq!(absorbed_by(&real, &all), vec!["found-claude-code-10".to_string()]);
        assert!(absorbed_by(&all[0], &all).is_empty(), "a synthetic session absorbs nothing");
    }

    #[tokio::test(start_paused = true)]
    async fn the_manager_lists_found_processes_idle_and_lets_go_of_them_when_they_are_gone() {
        use crate::session_manager::SessionManager;
        let sm = SessionManager::default();
        let list = vec![found(AgentType::ClaudeCode, 10, "/w/a")];
        assert!(sm.apply_discovered(&list));
        let all = sm.get_all_sessions();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].status, AgentStatus::Idle, "a found agent is never working");
        assert!(all[0].discovered);
        assert_eq!(all[0].session_id, "found-claude-code-10");
        assert_eq!(all[0].cwd.as_deref(), Some("/w/a"));
        assert_eq!(all[0].pid, Some(10));
        assert!(!sm.apply_discovered(&list), "the same report changes nothing");

        // its hook speaks: the placeholder is replaced by the real session, which stays listed
        let ev: waitplay_core::AgentEventPayload = serde_json::from_value(json!({
            "agent": "claude-code", "sessionId": "uuid-1", "event": "session_started", "timestamp": waitplay_core::now_ms(),
            "data": { "cwd": "/w/a", "pid": 5 },
        }))
        .unwrap();
        sm.process_event(&ev);
        let all = sm.get_all_sessions();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].session_id, "uuid-1");
        assert!(all[0].discovered);

        // the process is claimed by folder (the hook recorded another pid), then it exits
        assert!(sm.apply_discovered(&list));
        assert_eq!(sm.get_session("uuid-1").unwrap().pid, Some(10));
        assert_eq!(sm.get_active_count(), 1);
        sm.apply_discovered(&[]);
        let s = sm.get_session("uuid-1").unwrap();
        assert!(!s.discovered, "no process, no longer listed as open");
        sm.clear_all();
    }
}
