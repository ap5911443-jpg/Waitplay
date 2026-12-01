// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The bridge's session lifecycle, run by Open Island's session model.
//!
//! Vibe Play's [`AgentStateMachine`](crate::state_machine::AgentStateMachine) turns hook events into the status the widget, the game
//! and the notifications work from (including the game-launch timer, which Open Island does not have). Everything about whether a
//! session is still there is Open Island's: a [`SessionState`] of `AgentSession`s kept next to the machines, fed by the same events,
//! and judged by process discovery (`docs/session-state-refactor.md`):
//!
//! * a hook event creates or refreshes the session (`SessionStarted`, `ActivityUpdated`, `SessionCompleted`), a `SessionEnded` ends it;
//! * the app's [`ProcessReport`] decides the rest through `process_monitoring::reconcile_session_liveness`: a process found keeps its
//!   session visible, a hook-managed session whose process is not found two reports in a row is ended, a session made from a process
//!   lives and dies with it, a session no longer visible is dropped (`remove_invisible_sessions`);
//! * what the registry kept (`session_registry`) and what the transcript stores still say (`session_discovery`) comes back at
//!   startup as stale sessions that process discovery has to confirm;
//! * the registry file is written from this state.
//!
//! Vibe Play additions to the Open Island rules, all additive and all about not ending a session that is plainly there:
//! * a hook-managed session that is working, waiting, or spoke within [`RECENT_ACTIVITY_MS`] is not judged by the scan (a Windows scan
//!   has no TTY to match, and a hook's pid is the hook's parent, not always the agent);
//! * agents Open Island only knows through hooks (Codex, OpenCode, Gemini, ...) also get a placeholder session from a process nobody
//!   speaks for (Open Island makes them for Claude Code and Cursor only), the way Vibe Play always listed an open terminal;
//! * Oh My Pi's hook is a per-turn watcher, not a heartbeating extension, so its sessions end by process like other hook-managed ones.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};
use waitplay_core::claude::workspace_name;
use waitplay_core::process_monitoring::{
    merged_with_synthetic_claude_sessions, merged_with_synthetic_cursor_sessions, normalized_path_for_matching, process_identity_key, reconcile_session_liveness,
    session_names_process_id, supported_terminal_app, unique_tracked_session_by_tty_cwd, MatchResult, ProcessSnapshot,
};
use waitplay_core::process_report::ProcessReport;
use waitplay_core::session_bridge::{info_from_session, is_synthetic_id, session_from_info, SYNTHETIC_PREFIX};
use waitplay_core::session_registry::{records_to_persist, TrackedSessionRecord};
use waitplay_core::session_state::{
    self as oi, AgentSession, AgentTool, JumpTarget, Millis, SessionAttachmentState, SessionOrigin, SessionPhase, SessionState, PROCESS_NOT_SEEN_LIMIT,
};
use waitplay_core::{AgentEvent, AgentSessionInfo};

/// The prefix of the id of a Claude Code session made from a process (`syntheticClaudeSessionPrefix`).
pub const CLAUDE_SYNTHETIC_PREFIX: &str = "found-claude-code:";
/// A hook-managed session that spoke this recently is alive without asking the scan.
pub const RECENT_ACTIVITY_MS: Millis = 120_000;

/// What a look at the processes changed, for the session manager to apply to its machines.
#[derive(Debug, Default)]
pub struct Applied {
    /// Sessions the state dropped (ended, or made from a process that is gone).
    pub removed: Vec<String>,
    /// Facts about every session the state has, for the machines that exist.
    pub patches: Vec<Patch>,
    /// Sessions the state made that no machine has yet (a process nobody speaks for).
    pub created: Vec<(AgentSessionInfo, Option<ProcessSnapshot>)>,
    /// Process ids the scan saw.
    pub live_pids: HashSet<u32>,
}

#[derive(Debug, Clone)]
pub struct Patch {
    pub id: String,
    pub jump_target: Option<JumpTarget>,
    pub process_alive: bool,
    /// What the terminal probes made of the session's terminal place.
    pub attachment_state: SessionAttachmentState,
    /// Listed because of a process rather than a hook.
    pub discovered: bool,
    /// The process the session belongs to, when the scan has one for it.
    pub process: Option<ProcessSnapshot>,
}

#[derive(Default)]
struct Inner {
    state: SessionState,
    /// The latest report, so a hook that speaks for a session can retire the placeholder that stood for its process at once.
    processes: Vec<ProcessSnapshot>,
    session_pids: HashMap<String, u32>,
}

#[derive(Default)]
pub struct Liveness {
    inner: Mutex<Inner>,
}

// ── placeholders for processes nobody speaks for

fn is_cursor_or_claude(tool: AgentTool) -> bool {
    matches!(tool, AgentTool::ClaudeCode | AgentTool::Cursor)
}

/// A placeholder this module made for a tool Open Island makes none for.
fn is_generic_synthetic(s: &AgentSession) -> bool {
    s.id.starts_with(SYNTHETIC_PREFIX) && !s.id.starts_with(CLAUDE_SYNTHETIC_PREFIX) && !is_cursor_or_claude(s.tool)
}

fn generic_synthetic_session(p: &ProcessSnapshot, tool: AgentTool, id: String, now: Millis) -> AgentSession {
    let working_directory = p.working_directory.clone();
    let workspace = working_directory.as_deref().map(workspace_name).unwrap_or_else(|| "Workspace".to_string());
    let terminal_app = supported_terminal_app(p.terminal_app.as_deref()).map(str::to_string).or_else(|| p.terminal_app.clone().filter(|t| !t.trim().is_empty())).unwrap_or_else(|| "Unknown".to_string());
    let name = tool.display_name();
    let mut s = AgentSession::new(&id, &format!("{} \u{b7} {}", name, workspace), tool, SessionPhase::Completed, &format!("{} session detected from {}.", name, terminal_app), now);
    s.origin = Some(SessionOrigin::Live);
    s.attachment_state = SessionAttachmentState::Attached;
    s.jump_target = Some(JumpTarget {
        working_directory,
        terminal_tty: p.terminal_tty.clone(),
        tmux_target: p.tmux_target.clone(),
        tmux_socket_path: p.tmux_socket_path.clone(),
        ..JumpTarget::new(&terminal_app, &workspace, &format!("{} {}", name, workspace))
    });
    s.is_process_alive = true;
    s
}

/// The tracked sessions plus a placeholder for every process of a tool Open Island makes no placeholder for (Codex, OpenCode,
/// Gemini, ...) that no tracked session represents: a process names the session (`session_id`), is the pid a hook reported, or
/// matches exactly one session by terminal device and folder; a process that matches ambiguously while sessions of its tool are
/// unclaimed is left alone (one of them is it). Placeholders of earlier looks are dropped and made again.
pub fn merged_with_generic_synthetic_sessions(existing: &[AgentSession], active: &[ProcessSnapshot], session_pids: &HashMap<String, u32>, now: Millis) -> Vec<AgentSession> {
    let base: Vec<AgentSession> = existing.iter().filter(|s| !is_generic_synthetic(s)).cloned().collect();
    let mut processes: Vec<&ProcessSnapshot> = active.iter().filter(|p| p.tool.is_some_and(|t| !is_cursor_or_claude(t))).collect();
    processes.sort_by_key(|p| (process_identity_key(p), p.pid));
    let mut claimed: HashSet<String> = HashSet::new();
    let mut seen: HashSet<String> = base.iter().map(|s| s.id.clone()).collect();
    let mut out = base.clone();
    for p in processes {
        let Some(tool) = p.tool else { continue };
        let tracked: Vec<&AgentSession> = base.iter().filter(|s| s.tool == tool && !s.is_demo_session()).collect();
        if let Some(by_id) = p.session_id.as_deref().and_then(|sid| tracked.iter().find(|s| session_names_process_id(s, sid) && !claimed.contains(&s.id))) {
            claimed.insert(by_id.id.clone());
            continue;
        }
        if let Some(by_pid) = p.pid.and_then(|pid| tracked.iter().find(|s| !claimed.contains(&s.id) && session_pids.get(&s.id) == Some(&pid))) {
            claimed.insert(by_pid.id.clone());
            continue;
        }
        match unique_tracked_session_by_tty_cwd(p, &tracked, &claimed) {
            MatchResult::Matched(id) => {
                claimed.insert(id);
                continue;
            }
            MatchResult::Ambiguous if tracked.iter().any(|s| !claimed.contains(&s.id)) => continue,
            _ => {}
        }
        let agent = tool.to_agent_type().map(|a| a.as_str()).unwrap_or_else(|| tool.raw_value());
        let identity = process_identity_key(p);
        let id = if identity.is_empty() { format!("{}{}:pid{}", SYNTHETIC_PREFIX, agent, p.pid.unwrap_or(0)) } else { format!("{}{}:{}", SYNTHETIC_PREFIX, agent, identity) };
        if seen.insert(id.clone()) {
            out.push(generic_synthetic_session(p, tool, id, now));
        }
    }
    out
}

/// All three kinds of placeholder for the processes of one look (`mergedWithSyntheticClaudeSessions`, `...CursorSessions`, and the
/// generic ones above).
fn with_placeholders(state: &SessionState, processes: &[ProcessSnapshot], session_pids: &HashMap<String, u32>, now: Millis) -> SessionState {
    let claude = merged_with_synthetic_claude_sessions(&state.sessions(), processes, CLAUDE_SYNTHETIC_PREFIX, now, session_pids);
    let cursor = merged_with_synthetic_cursor_sessions(&claude, processes, now);
    SessionState::new(merged_with_generic_synthetic_sessions(&cursor, processes, session_pids, now))
}

// ── which process is a session's

/// The process of the scan that is `s`: the one that names the session, whose identity made its placeholder's id, that is the pid
/// its hook reported, or that matches it alone by terminal device and folder.
fn process_of<'a>(s: &AgentSession, processes: &'a [ProcessSnapshot], session_pids: &HashMap<String, u32>) -> Option<&'a ProcessSnapshot> {
    let of_tool = || processes.iter().filter(|p| p.tool == Some(s.tool));
    if let Some(p) = of_tool().find(|p| p.session_id.as_deref().is_some_and(|sid| session_names_process_id(s, sid))) {
        return Some(p);
    }
    if is_synthetic_id(&s.id) {
        if let Some(p) = of_tool().find(|p| s.id.ends_with(&process_identity_key(p)) && !process_identity_key(p).is_empty()) {
            return Some(p);
        }
    }
    if let Some(pid) = session_pids.get(&s.id) {
        if let Some(p) = of_tool().find(|p| p.pid == Some(*pid)) {
            return Some(p);
        }
    }
    of_tool().find(|p| matches!(unique_tracked_session_by_tty_cwd(p, &[s], &HashSet::new()), MatchResult::Matched(_)))
}

// ── the translation of a hook event

/// `SessionStarted` of an Open Island session: what a hook's first word about a session creates.
fn started_event(s: &AgentSession) -> oi::AgentEvent {
    oi::AgentEvent::SessionStarted(oi::SessionStarted {
        session_id: s.id.clone(),
        title: s.title.clone(),
        tool: s.tool,
        origin: s.origin,
        initial_phase: s.phase,
        summary: s.summary.clone(),
        timestamp: s.updated_at,
        jump_target: s.jump_target.clone(),
        codex_metadata: s.codex_metadata.clone(),
        claude_metadata: s.claude_metadata.clone(),
        gemini_metadata: s.gemini_metadata.clone(),
        open_code_metadata: s.open_code_metadata.clone(),
        cursor_metadata: s.cursor_metadata.clone(),
        pi_metadata: s.pi_metadata.clone(),
        hermes_metadata: s.hermes_metadata.clone(),
        is_remote: s.is_remote,
    })
}

impl Liveness {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A hook event spoke for `info`'s session (after the state machine took it).
    pub fn observe(&self, info: &AgentSessionInfo, event: AgentEvent) {
        let Some(fresh) = session_from_info(info) else { return };
        let mut g = self.lock();
        let existing = g.state.get(&info.session_id).cloned();
        let at = info.last_event_at;
        match existing {
            // an end for a session nobody knows: nothing to end
            None if event == AgentEvent::SessionEnded => return,
            Some(_) if event == AgentEvent::SessionEnded => {
                let summary = fresh.summary.clone();
                g.state.apply(&oi::AgentEvent::SessionCompleted(oi::SessionCompleted { session_id: info.session_id.clone(), summary, timestamp: at, is_interrupt: None, is_session_end: Some(true) }));
                return;
            }
            // the first word about a session, a new SessionStart, a word after the session ended, or the first hook for a session
            // restored from the registry (which did not know it is hook-managed): Open Island's `SessionStarted`
            None => g.state.apply(&started_event(&fresh)),
            Some(e) if event == AgentEvent::SessionStarted || e.is_session_ended || (!e.is_hook_managed && fresh.is_hook_managed && !e.is_codex_app_session) => {
                let mut started = fresh.clone();
                // a restored or resolved session keeps the place it was resolved to
                if info.jump_target.is_none() {
                    started.jump_target = e.jump_target.clone().or(started.jump_target);
                }
                g.state.apply(&started_event(&started));
            }
            Some(e) => {
                g.state.apply(&oi::AgentEvent::ActivityUpdated(oi::SessionActivityUpdated { session_id: e.id.clone(), summary: fresh.summary.clone(), phase: fresh.phase, timestamp: at }));
                if let Some(j) = fresh.jump_target.clone().filter(|j| e.jump_target.as_ref() != Some(j)) {
                    g.state.apply(&oi::AgentEvent::JumpTargetUpdated(oi::JumpTargetUpdated { session_id: e.id.clone(), jump_target: j, timestamp: at }));
                }
                if let Some(m) = fresh.claude_metadata.clone().filter(|m| e.claude_metadata.as_ref() != Some(m)) {
                    g.state.apply(&oi::AgentEvent::ClaudeSessionMetadataUpdated(oi::ClaudeSessionMetadataUpdated { session_id: e.id.clone(), claude_metadata: m, timestamp: at }));
                }
            }
        }
        // a hook that speaks is a process that lives, and its terminal is there (`markSessionAttached`, `markSessionProcessAlive`)
        g.state.reconcile_attachment_states(&HashMap::from([(info.session_id.clone(), SessionAttachmentState::Attached)]));
        g.state.mark_single_session_alive(&info.session_id, at);
    }

    pub fn forget(&self, id: &str) -> bool {
        self.lock().state.remove_session(id)
    }

    pub fn clear(&self) {
        *self.lock() = Inner::default();
    }

    /// Puts restored sessions into the state (those the state already has are kept).
    pub fn restore(&self, sessions: Vec<AgentSession>) {
        let mut g = self.lock();
        for s in sessions {
            if g.state.get(&s.id).is_none() {
                g.state.insert_session(s);
            }
        }
    }

    /// Whether the island lists the session: `AgentSession.isVisibleInIsland`. A session the state does not track (an agent Open
    /// Island has no tool for) is always listed.
    pub fn is_visible(&self, id: &str) -> bool {
        self.lock().state.get(id).is_none_or(|s| s.is_visible_in_island())
    }

    pub fn session(&self, id: &str) -> Option<AgentSession> {
        self.lock().state.get(id).cloned()
    }

    pub fn sessions(&self) -> Vec<AgentSession> {
        self.lock().state.sessions()
    }

    /// The registry's records: sessions touched in the last day, placeholders and ended Pi sessions left out.
    pub fn persistable(&self, now: Millis) -> Vec<TrackedSessionRecord> {
        let sessions: Vec<AgentSession> = self.lock().state.sessions().into_iter().filter(|s| !is_synthetic_id(&s.id) && !s.is_session_ended).collect();
        records_to_persist(&sessions, &AgentTool::ALL, now, CLAUDE_SYNTHETIC_PREFIX)
    }

    // ── a look at the processes

    /// `ProcessMonitoringCoordinator.reconcileSessionAttachments` on the bridge's state, for the report the app made. `infos` are the
    /// sessions the machines hold.
    pub fn apply_report(&self, report: &ProcessReport, infos: &[AgentSessionInfo], now: Millis) -> Applied {
        let mut g = self.lock();
        g.processes = report.processes.clone();
        g.session_pids = report.session_pids.clone();
        Self::ensure(&mut g.state, infos);
        let before: HashSet<String> = g.state.sessions_by_id().keys().cloned().collect();

        let mut state = with_placeholders_generic_only(&g.state, &report.processes, &report.session_pids, now);
        // Vibe Play: a session that is plainly there is not judged by the scan
        let exempt: Vec<AgentSession> = state.sessions().into_iter().filter(|s| exempt_from_scan(s, now)).collect();
        count_pi_family(&mut state, report, now);
        reconcile_session_liveness(
            &mut state,
            &report.processes,
            &report.app_running,
            &report.jump_targets,
            CLAUDE_SYNTHETIC_PREFIX,
            &report.session_pids,
            &report.tools_not_scanned,
            now,
        );
        for saved in exempt {
            let mut restored = saved;
            if let Some(current) = state.get(&restored.id) {
                restored.jump_target = current.jump_target.clone();
                restored.attachment_state = current.attachment_state;
            }
            restored.is_process_alive = true;
            restored.process_not_seen_count = 0;
            state.insert_session(restored);
        }
        state.reconcile_attachment_states(&report.attachment_states);
        let applied = Self::project(&before, infos, &state, &report.processes, &report.session_pids);
        g.state = state;
        applied
    }

    /// A hook spoke for a session that may be the one a placeholder stands for: retires the placeholders the latest report's
    /// processes no longer need, without counting a look at the processes.
    pub fn retire_placeholders(&self, infos: &[AgentSessionInfo], now: Millis) -> Applied {
        let mut g = self.lock();
        if g.processes.is_empty() {
            return Applied::default();
        }
        Self::ensure(&mut g.state, infos);
        let before: HashSet<String> = g.state.sessions_by_id().keys().cloned().collect();
        let state = with_placeholders(&g.state, &g.processes, &g.session_pids, now);
        if state == g.state {
            return Applied::default();
        }
        let applied = Self::project(&before, infos, &state, &g.processes, &g.session_pids);
        g.state = state;
        applied
    }

    fn ensure(state: &mut SessionState, infos: &[AgentSessionInfo]) {
        for info in infos {
            if state.get(&info.session_id).is_none() {
                if let Some(s) = session_from_info(info) {
                    state.insert_session(s);
                }
            }
        }
    }

    fn project(before: &HashSet<String>, infos: &[AgentSessionInfo], state: &SessionState, processes: &[ProcessSnapshot], session_pids: &HashMap<String, u32>) -> Applied {
        let known: HashSet<&str> = infos.iter().map(|i| i.session_id.as_str()).collect();
        let mut applied = Applied { live_pids: processes.iter().filter_map(|p| p.pid).collect(), ..Applied::default() };
        applied.removed = before.iter().filter(|id| state.get(id).is_none() && known.contains(id.as_str())).cloned().collect();
        applied.removed.sort();
        for s in state.sessions().into_iter().filter(|s| !s.is_demo_session()) {
            let process = process_of(&s, processes, session_pids).cloned();
            if known.contains(s.id.as_str()) {
                applied.patches.push(Patch {
                    id: s.id.clone(),
                    jump_target: s.jump_target.clone(),
                    process_alive: s.is_process_alive && !s.is_session_ended,
                    attachment_state: s.attachment_state,
                    discovered: !s.is_hook_managed,
                    process,
                });
            } else if let Some(info) = info_from_session(&s) {
                applied.created.push((info, process));
            }
        }
        applied
    }
}

/// The part of `with_placeholders` that runs before `reconcile_session_liveness`, which makes the Claude and Cursor placeholders
/// itself: the placeholders of the other tools.
fn with_placeholders_generic_only(state: &SessionState, processes: &[ProcessSnapshot], session_pids: &HashMap<String, u32>, now: Millis) -> SessionState {
    SessionState::new(merged_with_generic_synthetic_sessions(&state.sessions(), processes, session_pids, now))
}

/// Working, waiting, or heard from lately: plainly there. Placeholders of other tools are made from the very processes the scan
/// found, so they are alive too.
fn exempt_from_scan(s: &AgentSession, now: Millis) -> bool {
    if s.is_demo_session() || s.is_remote || s.is_session_ended {
        return false;
    }
    if is_generic_synthetic(s) {
        return true;
    }
    s.is_hook_managed && !s.is_codex_app_session && (s.phase != SessionPhase::Completed || now - s.updated_at < RECENT_ACTIVITY_MS)
}

/// Oh My Pi (and Pi): the hook is a per-turn watcher, not an extension that heartbeats (a hook event stamps `last_heartbeat_at`, which
/// would end a Pi session that is merely quiet for 45 s, `expireStalePiHeartbeatSessions`), so the sessions end by process like other
/// hook-managed ones. A session is
/// alive when the pid its hook reported runs, or a process of its tool runs in its folder; Open Island's own pass skips Pi.
fn count_pi_family(state: &mut SessionState, report: &ProcessReport, now: Millis) {
    let live_pids: HashSet<u32> = report.processes.iter().filter_map(|p| p.pid).collect();
    for s in state.sessions() {
        if !s.tool.is_pi_family() || !s.is_hook_managed || s.is_session_ended || s.is_remote || s.is_demo_session() {
            continue;
        }
        let cwd = normalized_path_for_matching(s.jump_target.as_ref().and_then(|j| j.working_directory.as_deref()));
        let alive = report.tools_not_scanned.contains(&s.tool)
            || report.session_pids.get(&s.id).is_some_and(|pid| live_pids.contains(pid))
            || (cwd.is_some() && report.processes.iter().any(|p| p.tool.is_some_and(|t| t.is_pi_family()) && normalized_path_for_matching(p.working_directory.as_deref()) == cwd));
        let mut next = s.clone();
        if alive {
            next.process_not_seen_count = 0;
        } else {
            next.process_not_seen_count += 1;
            if next.process_not_seen_count >= PROCESS_NOT_SEEN_LIMIT {
                next.is_session_ended = true;
                next.phase = SessionPhase::Completed;
                next.updated_at = now;
            }
        }
        if next != s {
            state.insert_session(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waitplay_core::{AgentStatus, AgentType};

    const NOW: Millis = 1_000_000_000;

    fn info(id: &str, agent: AgentType, status: AgentStatus, cwd: Option<&str>, age_ms: i64) -> AgentSessionInfo {
        let mut i: AgentSessionInfo = serde_json::from_value(serde_json::json!({
            "sessionId": id, "agent": agent.as_str(), "status": serde_json::to_value(status).unwrap(),
            "startedAt": NOW - 500_000, "lastEventAt": NOW - age_ms, "totalTasksCompleted": 0
        }))
        .unwrap();
        i.cwd = cwd.map(str::to_string);
        i
    }

    fn proc(tool: AgentTool, cwd: &str, pid: u32) -> ProcessSnapshot {
        ProcessSnapshot { tool: Some(tool), working_directory: Some(cwd.into()), pid: Some(pid), ..ProcessSnapshot::default() }
    }

    fn report(processes: Vec<ProcessSnapshot>) -> ProcessReport {
        ProcessReport { processes, ..ProcessReport::default() }
    }

    fn hook(l: &Liveness, i: &AgentSessionInfo, ev: AgentEvent) {
        l.observe(i, ev);
    }

    #[test]
    fn a_hook_session_is_visible_and_ended_by_session_end() {
        let l = Liveness::default();
        let i = info("s1", AgentType::ClaudeCode, AgentStatus::Working, Some("/w/a"), 0);
        hook(&l, &i, AgentEvent::TaskStarted);
        assert!(l.is_visible("s1"));
        let s = l.session("s1").unwrap();
        assert!(s.is_hook_managed && s.is_process_alive && !s.is_session_ended);
        assert_eq!(s.phase, SessionPhase::Running);
        hook(&l, &i, AgentEvent::SessionEnded);
        assert!(!l.is_visible("s1"), "an ended hook-managed session is hidden");
        // a later word revives it (a resumed session)
        hook(&l, &i, AgentEvent::TaskStarted);
        assert!(l.is_visible("s1") && !l.session("s1").unwrap().is_session_ended);
    }

    #[test]
    fn an_untracked_agent_is_always_listed() {
        let l = Liveness::default();
        let i = info("c1", AgentType::Cline, AgentStatus::Idle, None, 0);
        hook(&l, &i, AgentEvent::SessionStarted);
        assert!(l.is_visible("c1") && l.session("c1").is_none());
    }

    #[test]
    fn a_hook_session_whose_process_is_gone_ends_after_two_reports_once_it_is_quiet() {
        let l = Liveness::default();
        let old = info("quiet", AgentType::ClaudeCode, AgentStatus::Idle, Some("/w/a"), 600_000);
        hook(&l, &old, AgentEvent::SessionStarted);
        let infos = vec![old];
        let first = l.apply_report(&report(vec![]), &infos, NOW);
        assert!(first.removed.is_empty(), "one miss is a gap in the process list");
        assert!(l.is_visible("quiet"));
        let second = l.apply_report(&report(vec![]), &infos, NOW + 10_000);
        assert_eq!(second.removed, vec!["quiet".to_string()]);
        assert!(l.session("quiet").is_none());
    }

    #[test]
    fn a_session_with_recent_activity_or_a_running_task_is_not_judged_by_the_scan() {
        let l = Liveness::default();
        let working = info("working", AgentType::ClaudeCode, AgentStatus::Working, Some("/w/a"), 5_000);
        let recent = info("recent", AgentType::Codex, AgentStatus::Idle, Some("/w/b"), 30_000);
        hook(&l, &working, AgentEvent::TaskStarted);
        hook(&l, &recent, AgentEvent::SessionStarted);
        let infos = vec![working, recent];
        for n in 0..4 {
            let a = l.apply_report(&report(vec![]), &infos, NOW + n * 1_000);
            assert!(a.removed.is_empty());
        }
        assert!(l.is_visible("working") && l.is_visible("recent"));
    }

    #[test]
    fn a_process_keeps_its_session_by_pid_or_by_folder() {
        let l = Liveness::default();
        let a = info("a", AgentType::Codex, AgentStatus::Idle, Some("/w/a"), 600_000);
        let mut b = info("b", AgentType::Opencode, AgentStatus::Idle, Some("/w/b"), 600_000);
        b.pid = Some(777);
        hook(&l, &a, AgentEvent::SessionStarted);
        hook(&l, &b, AgentEvent::SessionStarted);
        let mut r = report(vec![proc(AgentTool::Codex, "/w/a", 11), proc(AgentTool::OpenCode, "/elsewhere", 777)]);
        r.session_pids.insert("b".into(), 777);
        r.session_pids.insert("a".into(), 11);
        let infos = vec![a, b];
        for n in 0..4 {
            assert!(l.apply_report(&r, &infos, NOW + n * 1_000).removed.is_empty());
        }
        assert!(l.is_visible("a") && l.is_visible("b"));
    }

    #[test]
    fn a_claude_process_nobody_speaks_for_becomes_a_placeholder_that_lives_and_dies_with_it() {
        let l = Liveness::default();
        let p = ProcessSnapshot { terminal_tty: Some("/dev/ttys004".into()), terminal_app: Some("iTerm2".into()), ..proc(AgentTool::ClaudeCode, "/w/a", 100) };
        let a = l.apply_report(&report(vec![p.clone()]), &[], NOW);
        assert_eq!(a.created.len(), 1);
        let (made, process) = &a.created[0];
        assert!(made.session_id.starts_with(CLAUDE_SYNTHETIC_PREFIX));
        assert_eq!((made.status, made.discovered, made.process_alive), (AgentStatus::Idle, true, Some(true)));
        assert_eq!(made.cwd.as_deref(), Some("/w/a"));
        assert_eq!(process.as_ref().and_then(|p| p.pid), Some(100));
        // the same process next time: the same placeholder
        let again = l.apply_report(&report(vec![p.clone()]), &[made.clone()], NOW + 5_000);
        assert!(again.created.is_empty() && again.removed.is_empty());
        assert_eq!(again.patches.len(), 1);
        // the process exits
        let gone = l.apply_report(&report(vec![]), &[made.clone()], NOW + 10_000);
        assert_eq!(gone.removed, vec![made.session_id.clone()]);
    }

    #[test]
    fn a_codex_process_gets_a_placeholder_and_a_hook_session_for_the_same_folder_retires_it() {
        let l = Liveness::default();
        let p = proc(AgentTool::Codex, "/w/b", 101);
        let a = l.apply_report(&report(vec![p]), &[], NOW);
        assert_eq!(a.created.len(), 1);
        let placeholder = a.created[0].0.clone();
        assert!(placeholder.session_id.starts_with("found-codex:"));
        assert_eq!(placeholder.agent, AgentType::Codex);

        let real = info("real-1", AgentType::Codex, AgentStatus::Working, Some("/w/b"), 0);
        hook(&l, &real, AgentEvent::TaskStarted);
        let retired = l.retire_placeholders(&[placeholder.clone(), real], NOW + 1_000);
        assert_eq!(retired.removed, vec![placeholder.session_id.clone()]);
        assert!(retired.created.is_empty());
    }

    #[test]
    fn a_restored_session_is_stale_until_its_process_is_seen() {
        let l = Liveness::default();
        let mut s = AgentSession::new("old", "Codex \u{b7} a", AgentTool::Codex, SessionPhase::Completed, "done", NOW - 1_000);
        s.origin = Some(SessionOrigin::Live);
        s.jump_target = Some(JumpTarget { working_directory: Some("/w/a".into()), ..JumpTarget::new("Terminal", "a", "Codex a") });
        l.restore(vec![s.clone()]);
        assert!(!l.is_visible("old"), "a restored session is not shown before a process confirms it");
        let made = info_from_session(&s).unwrap();
        let mut r = report(vec![proc(AgentTool::Codex, "/w/a", 5)]);
        r.session_pids.clear();
        let a = l.apply_report(&r, &[made], NOW);
        assert!(a.removed.is_empty());
        let cur = l.session("old").unwrap();
        assert!(cur.is_process_alive, "its folder has a codex process");
        assert!(l.is_visible("old"));
        // the first hook word turns it into a hook-managed session
        let i = info("old", AgentType::Codex, AgentStatus::Working, Some("/w/a"), 0);
        hook(&l, &i, AgentEvent::TaskStarted);
        assert!(l.session("old").unwrap().is_hook_managed);
    }

    #[test]
    fn jump_targets_and_attachment_states_of_a_report_reach_the_session() {
        let l = Liveness::default();
        let i = info("j", AgentType::Codex, AgentStatus::Working, Some("/w/a"), 0);
        hook(&l, &i, AgentEvent::TaskStarted);
        let mut r = report(vec![]);
        let target = JumpTarget { terminal_tty: Some("/dev/ttys009".into()), ..JumpTarget::new("Ghostty", "a", "Codex j") };
        r.jump_targets.insert("j".into(), target.clone());
        r.attachment_states.insert("j".into(), SessionAttachmentState::Attached);
        let a = l.apply_report(&r, &[i], NOW);
        assert_eq!(a.patches[0].jump_target.as_ref(), Some(&target));
        assert_eq!(l.session("j").unwrap().attachment_state, SessionAttachmentState::Attached);
    }

    #[test]
    fn oh_my_pi_ends_by_process_like_other_hook_sessions() {
        let l = Liveness::default();
        let i = info("pi-1", AgentType::Omp, AgentStatus::Idle, Some("/w/a"), 600_000);
        hook(&l, &i, AgentEvent::SessionStarted);
        let infos = vec![i];
        assert!(l.apply_report(&report(vec![]), &infos, NOW).removed.is_empty());
        let second = l.apply_report(&report(vec![]), &infos, NOW + 10_000);
        assert_eq!(second.removed, vec!["pi-1".to_string()]);
        // alive when a process of the family runs in its folder
        let l = Liveness::default();
        let i = info("pi-2", AgentType::Omp, AgentStatus::Idle, Some("/w/a"), 600_000);
        hook(&l, &i, AgentEvent::SessionStarted);
        let infos = vec![i];
        for n in 0..4 {
            assert!(l.apply_report(&report(vec![proc(AgentTool::OhMyPi, "/w/a", 3)]), &infos, NOW + n * 1_000).removed.is_empty());
        }
    }

    #[test]
    fn the_registry_holds_tracked_sessions_without_placeholders_or_ended_ones() {
        let l = Liveness::default();
        let a = info("keep", AgentType::ClaudeCode, AgentStatus::Idle, Some("/w/a"), 1_000);
        let b = info("gone", AgentType::Codex, AgentStatus::Idle, Some("/w/b"), 1_000);
        hook(&l, &a, AgentEvent::SessionStarted);
        hook(&l, &b, AgentEvent::SessionStarted);
        hook(&l, &b, AgentEvent::SessionEnded);
        l.apply_report(&report(vec![proc(AgentTool::Codex, "/w/z", 9)]), &[a, b], NOW);
        let ids: Vec<String> = l.persistable(NOW).into_iter().map(|r| r.session_id).collect();
        assert!(ids.contains(&"keep".to_string()));
        assert!(!ids.iter().any(|i| i == "gone" || i.starts_with("found-")), "{:?}", ids);
    }
}
