// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Which terminal tab hosts which session, and whether that tab is still there.
//!
//! Port of `Sources/OpenIslandApp/TerminalSessionAttachmentProbe.swift`. The matching passes (Ghostty session ids / titles / working
//! directories, Terminal.app tabs by tty, iTerm2 sessions, the active-process assignment, the grace windows, the corrected jump targets)
//! are pure and take the snapshots as values, exactly like the Swift overloads that take `SnapshotAvailability`; they run on every OS.
//! The live snapshots (the AppleScript queries of Ghostty, Terminal and iTerm2) exist on macOS only and go through
//! `waitplay_core::subprocess` with the 1 s deadline. Windows has no tab or tty to ask for: its live report uses
//! `SnapshotAvailability::Unavailable` for the three apps and adds one process-ancestry pass (`attach_by_process_ancestry`): a session
//! whose agent process is alive and sits under a live terminal / editor host process is attached.

use std::collections::{HashMap, HashSet};
use std::cmp::Ordering;
use waitplay_core::process_monitoring::{normalized_path_for_matching, normalized_tty_for_matching, ProcessSnapshot};
#[cfg(any(windows, test))]
use waitplay_core::process_monitoring::supported_terminal_app;
use waitplay_core::session_state::{
    localized_standard_compare, AgentSession, AgentTool, JumpTarget, Millis, SessionAttachmentState, SessionOrigin, SessionPhase, ID_SESSION, ID_TTY,
};
use crate::jump_resolver::mark_ids;

#[derive(Clone, Debug, PartialEq)]
pub struct SessionResolution {
    pub attachment_state: SessionAttachmentState,
    pub corrected_jump_target: Option<JumpTarget>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolutionReport {
    pub resolutions: HashMap<String, SessionResolution>,
    pub is_authoritative: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhosttyTerminalSnapshot {
    pub session_id: String,
    pub working_directory: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalTabSnapshot {
    pub tty: String,
    pub custom_title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ITermSessionSnapshot {
    pub session_id: String,
    pub tty: String,
    pub title: String,
}

/// What one terminal app answered: nothing usable (the query failed or timed out), or its snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotAvailability<Snapshot> {
    Unavailable { app_is_running: bool },
    Available { snapshots: Vec<Snapshot>, app_is_running: bool },
}

impl<Snapshot> SnapshotAvailability<Snapshot> {
    /// `.available([], appIsRunning: false)`: the app is not running, so it hosts nothing.
    #[cfg(any(windows, test))]
    pub fn none_running() -> SnapshotAvailability<Snapshot> {
        SnapshotAvailability::Available { snapshots: Vec::new(), app_is_running: false }
    }

    /// Kept for parity with the Swift value; the matching passes only need `has_explicit_snapshot_data`.
    #[allow(dead_code)]
    pub fn app_is_running(&self) -> bool {
        match self {
            SnapshotAvailability::Unavailable { app_is_running } | SnapshotAvailability::Available { app_is_running, .. } => *app_is_running,
        }
    }

    pub fn has_explicit_snapshot_data(&self) -> bool {
        matches!(self, SnapshotAvailability::Available { .. })
    }

    pub fn snapshots(&self) -> Option<&[Snapshot]> {
        match self {
            SnapshotAvailability::Available { snapshots, .. } => Some(snapshots),
            SnapshotAvailability::Unavailable { .. } => None,
        }
    }

    pub fn is_authoritative(&self) -> bool {
        self.has_explicit_snapshot_data()
    }
}

/// Seconds a session that was attached and just heard from keeps its attachment without a tab confirming it.
const LIVE_GRACE_WINDOW: f64 = 120.0;
/// Seconds after the last update that a session that lost its tab is `stale` rather than `detached`.
const STALE_GRACE_WINDOW: f64 = 15.0 * 60.0;
/// A Claude Code session without an active process only matches a Ghostty tab when it was updated within this many seconds.
const INACTIVE_CLAUDE_MATCH_WINDOW: f64 = 120.0;
const FIELD_SEPARATOR: char = '\u{1f}';
const RECORD_SEPARATOR: char = '\u{1e}';

/// `now.timeIntervalSince(updatedAt)` in seconds.
fn age_seconds(now: Millis, updated_at: Millis) -> f64 {
    (now - updated_at) as f64 / 1000.0
}

// ── live entry point (it queries the OS) ──────────────────────────────────────────────────────────────────────────────────────

/// `sessionResolutionReport(for:activeProcesses:allowRecentAttachmentGrace:now:)` (Swift's `attachmentStates` / `sessionResolutions`
/// are projections of it) plus the agent pids the hooks reported (session id -> pid). On Windows the pids feed the process-ancestry
/// pass; on macOS the tabs answer and the pids are not needed.
pub fn session_resolution_report_with_pids(
    sessions: &[AgentSession],
    active_processes: &[ProcessSnapshot],
    session_pids: &HashMap<String, u32>,
    allow_recent_attachment_grace: bool,
    now: Millis,
) -> ResolutionReport {
    #[cfg_attr(target_os = "macos", allow(unused_mut))]
    let mut report = session_resolution_report_with(
        sessions,
        &ghostty_snapshot_availability(),
        &terminal_snapshot_availability(),
        &iterm_snapshot_availability(),
        active_processes,
        allow_recent_attachment_grace,
        now,
    );
    #[cfg(not(target_os = "macos"))]
    if let Some(tree) = capture_process_tree() {
        attach_by_process_ancestry(&mut report.resolutions, sessions, active_processes, session_pids, &tree);
        // the process table is the complete answer here (there is no tab list to wait for)
        report.is_authoritative = true;
    }
    #[cfg(target_os = "macos")]
    let _ = session_pids;
    report
}

// ── injectable entry points (the snapshots are values) ──────────────────────────────────────────────────────────────────────────

/// `sessionResolutions(for:ghosttyAvailability:terminalAvailability:itermAvailability:activeProcesses:allowRecentAttachmentGrace:now:)`.
#[cfg(test)]
pub fn session_resolutions_with(
    sessions: &[AgentSession],
    ghostty: &SnapshotAvailability<GhosttyTerminalSnapshot>,
    terminal: &SnapshotAvailability<TerminalTabSnapshot>,
    iterm: &SnapshotAvailability<ITermSessionSnapshot>,
    active_processes: &[ProcessSnapshot],
    allow_recent_attachment_grace: bool,
    now: Millis,
) -> HashMap<String, SessionResolution> {
    session_resolution_report_with(sessions, ghostty, terminal, iterm, active_processes, allow_recent_attachment_grace, now).resolutions
}

/// `attachmentStates(for:ghosttyAvailability:terminalAvailability:itermAvailability:activeProcesses:allowRecentAttachmentGrace:now:)`.
#[cfg(test)]
pub fn attachment_states_with(
    sessions: &[AgentSession],
    ghostty: &SnapshotAvailability<GhosttyTerminalSnapshot>,
    terminal: &SnapshotAvailability<TerminalTabSnapshot>,
    iterm: &SnapshotAvailability<ITermSessionSnapshot>,
    active_processes: &[ProcessSnapshot],
    allow_recent_attachment_grace: bool,
    now: Millis,
) -> HashMap<String, SessionAttachmentState> {
    session_resolutions_with(sessions, ghostty, terminal, iterm, active_processes, allow_recent_attachment_grace, now)
        .into_iter()
        .map(|(id, r)| (id, r.attachment_state))
        .collect()
}

/// `sessionResolutionReport(for:ghosttyAvailability:terminalAvailability:itermAvailability:activeProcesses:allowRecentAttachmentGrace:now:)`.
pub fn session_resolution_report_with(
    sessions: &[AgentSession],
    ghostty: &SnapshotAvailability<GhosttyTerminalSnapshot>,
    terminal: &SnapshotAvailability<TerminalTabSnapshot>,
    iterm: &SnapshotAvailability<ITermSessionSnapshot>,
    active_processes: &[ProcessSnapshot],
    allow_recent_attachment_grace: bool,
    now: Millis,
) -> ResolutionReport {
    let is_authoritative = ghostty.is_authoritative() && terminal.is_authoritative() && iterm.is_authoritative();
    if sessions.is_empty() {
        return ResolutionReport { resolutions: HashMap::new(), is_authoritative };
    }

    let terminal_name = |s: &AgentSession| normalized_terminal_name(s.jump_target.as_ref().map(|j| j.terminal_app.as_str()));
    let named = |wanted: &str| -> Vec<&AgentSession> { sessions.iter().filter(|s| terminal_name(s).as_deref() == Some(wanted)).collect() };
    let ghostty_sessions = named("ghostty");
    let terminal_sessions = named("terminal");
    let iterm_sessions = named("iterm");
    let ambiguous_sessions: Vec<&AgentSession> = sessions
        .iter()
        .filter(|s| match terminal_name(s) {
            None => true,
            Some(name) => !matches!(name.as_str(), "ghostty" | "terminal" | "iterm" | "kaku" | "wezterm" | "rex"),
        })
        .collect();
    let by_session_id = active_processes_by_session_id(sessions, active_processes);
    let active_session_ids: HashSet<String> = by_session_id.keys().cloned().collect();

    let attached_ghostty = attached_ghostty_sessions(
        &[ghostty_sessions.as_slice(), ambiguous_sessions.as_slice()].concat(),
        ghostty,
        &active_session_ids,
        &by_session_id,
        now,
    );
    let attached_terminal = attached_terminal_sessions(&[terminal_sessions.as_slice(), ambiguous_sessions.as_slice()].concat(), terminal);
    let attached_iterm = attached_iterm_sessions(&[iterm_sessions.as_slice(), ambiguous_sessions.as_slice()].concat(), iterm);

    let ids = |list: &[&AgentSession]| -> HashSet<String> { list.iter().map(|s| s.id.clone()).collect() };
    let ghostty_ids = ids(&ghostty_sessions);
    let iterm_ids = ids(&iterm_sessions);
    let terminal_ids = ids(&terminal_sessions);

    let mut resolutions: HashMap<String, SessionResolution> = HashMap::new();

    for session in sessions {
        if ghostty_ids.contains(&session.id) || attached_ghostty.contains_key(&session.id) {
            let matched = attached_ghostty.get(&session.id).copied();
            resolutions.insert(
                session.id.clone(),
                SessionResolution {
                    attachment_state: resolve_attachment_state(
                        session,
                        matched.is_some(),
                        by_session_id.contains_key(&session.id),
                        ghostty.has_explicit_snapshot_data(),
                        allow_recent_attachment_grace,
                        now,
                    ),
                    corrected_jump_target: matched.and_then(|snapshot| corrected_ghostty_jump_target(session, snapshot)),
                },
            );
            continue;
        }

        if iterm_ids.contains(&session.id) || attached_iterm.contains_key(&session.id) {
            let matched = attached_iterm.get(&session.id).copied();
            resolutions.insert(
                session.id.clone(),
                SessionResolution {
                    attachment_state: resolve_attachment_state(
                        session,
                        matched.is_some(),
                        by_session_id.contains_key(&session.id),
                        iterm.has_explicit_snapshot_data(),
                        allow_recent_attachment_grace,
                        now,
                    ),
                    corrected_jump_target: matched.and_then(|snapshot| corrected_iterm_jump_target(session, snapshot)),
                },
            );
            continue;
        }

        if terminal_ids.contains(&session.id) || attached_terminal.contains_key(&session.id) {
            let matched = attached_terminal.get(&session.id).copied();
            resolutions.insert(
                session.id.clone(),
                SessionResolution {
                    attachment_state: resolve_attachment_state(
                        session,
                        matched.is_some(),
                        by_session_id.contains_key(&session.id),
                        terminal.has_explicit_snapshot_data(),
                        allow_recent_attachment_grace,
                        now,
                    ),
                    corrected_jump_target: matched.and_then(|snapshot| corrected_terminal_jump_target(session, snapshot)),
                },
            );
            continue;
        }

        // For sessions from unsupported terminals, keep them attached if they have an active process OR were recently active via hooks
        // (origin == .live and updated recently). However, skip the recent-hook grace when the session's working directory is
        // contested: either another session at the same CWD already owns a process, or an unassigned process shares the CWD
        // (ambiguous match).
        let is_active_process = by_session_id.contains_key(&session.id);
        let cwd_contested = || -> bool {
            if is_active_process {
                return false;
            }
            let Some(cwd) = normalized_path_for_matching(session.jump_target.as_ref().and_then(|j| j.working_directory.as_deref())) else {
                return false;
            };
            let peer_owns_process = by_session_id.keys().any(|key| {
                key != &session.id
                    && sessions
                        .iter()
                        .find(|s| &s.id == key)
                        .and_then(|s| normalized_path_for_matching(s.jump_target.as_ref().and_then(|j| j.working_directory.as_deref())))
                        .as_deref()
                        == Some(cwd.as_str())
            });
            if peer_owns_process {
                return true;
            }
            active_processes.iter().any(|process| {
                process.tool == Some(AgentTool::ClaudeCode)
                    && !active_session_ids.iter().any(|id| {
                        by_session_id.get(id).is_some_and(|p| p.terminal_tty == process.terminal_tty && p.working_directory == process.working_directory)
                    })
                    && normalized_path_for_matching(process.working_directory.as_deref()).as_deref() == Some(cwd.as_str())
            })
        };
        let is_recent_hook_session =
            !cwd_contested() && session.origin == Some(SessionOrigin::Live) && age_seconds(now, session.updated_at) < STALE_GRACE_WINDOW;
        resolutions.insert(
            session.id.clone(),
            SessionResolution {
                attachment_state: if is_active_process || is_recent_hook_session {
                    SessionAttachmentState::Attached
                } else {
                    fallback_attachment_state(session, allow_recent_attachment_grace, now)
                },
                corrected_jump_target: None,
            },
        );
    }

    // When a new session starts on the same TTY as an old session (e.g. user closed Claude and reopened in the same terminal tab), both
    // may resolve as attached - the new one via process match, the old one via grace period. Keep only the most recently updated session
    // per TTY.
    deduplicate_attached_sessions_by_tty(sessions, &mut resolutions);

    ResolutionReport { resolutions, is_authoritative }
}

fn deduplicate_attached_sessions_by_tty(sessions: &[AgentSession], resolutions: &mut HashMap<String, SessionResolution>) {
    let mut tty_owners: HashMap<String, (String, Millis)> = HashMap::new();

    for session in sessions {
        let Some(tty) = normalized_tty_for_matching(session.jump_target.as_ref().and_then(|j| j.terminal_tty.as_deref())) else {
            continue;
        };
        if resolutions.get(&session.id).map(|r| r.attachment_state) != Some(SessionAttachmentState::Attached) {
            continue;
        }

        match tty_owners.get(&tty).cloned() {
            Some((existing_id, existing_updated_at)) => {
                if session.updated_at > existing_updated_at {
                    if let Some(r) = resolutions.get_mut(&existing_id) {
                        r.attachment_state = SessionAttachmentState::Stale;
                    }
                    tty_owners.insert(tty, (session.id.clone(), session.updated_at));
                } else if let Some(r) = resolutions.get_mut(&session.id) {
                    r.attachment_state = SessionAttachmentState::Stale;
                }
            }
            None => {
                tty_owners.insert(tty, (session.id.clone(), session.updated_at));
            }
        }
    }
}

fn resolve_attachment_state(
    session: &AgentSession,
    is_matched: bool,
    is_active_process: bool,
    has_explicit_snapshot_data: bool,
    allow_recent_attachment_grace: bool,
    now: Millis,
) -> SessionAttachmentState {
    if is_matched {
        return SessionAttachmentState::Attached;
    }

    if is_active_process {
        return SessionAttachmentState::Attached;
    }

    fallback_attachment_state(session, allow_recent_attachment_grace && !has_explicit_snapshot_data, now)
}

// ── Ghostty attachment ─────────────────────────────────────────────────────────────────────────────────────────────────────────

fn attached_ghostty_sessions<'a>(
    sessions: &[&AgentSession],
    availability: &'a SnapshotAvailability<GhosttyTerminalSnapshot>,
    active_session_ids: &HashSet<String>,
    active_processes_by_session_id: &HashMap<String, &ProcessSnapshot>,
    now: Millis,
) -> HashMap<String, &'a GhosttyTerminalSnapshot> {
    let Some(snapshots) = availability.snapshots() else {
        return HashMap::new();
    };

    let mut assignments: HashMap<String, &GhosttyTerminalSnapshot> = HashMap::new();
    let mut claimed_session_ids: HashSet<String> = HashSet::new();
    let mut claimed_snapshot_ids: HashSet<String> = HashSet::new();

    for snapshot in snapshots {
        if claimed_snapshot_ids.contains(&snapshot.session_id) {
            continue;
        }
        let matches: Vec<&AgentSession> = sessions
            .iter()
            .copied()
            .filter(|session| !claimed_session_ids.contains(&session.id) && snapshot_title_mentions_session_id(snapshot, session))
            .collect();

        let Some(preferred) = preferred_session(&matches, active_session_ids) else {
            continue;
        };

        assignments.insert(preferred.id.clone(), snapshot);
        claimed_session_ids.insert(preferred.id.clone());
        claimed_snapshot_ids.insert(snapshot.session_id.clone());
    }

    for snapshot in snapshots {
        if claimed_snapshot_ids.contains(&snapshot.session_id) {
            continue;
        }
        let matches: Vec<&AgentSession> = sessions
            .iter()
            .copied()
            .filter(|session| exact_ghostty_snapshot_matches(snapshot, session, active_session_ids, now) && active_session_ids.contains(&session.id))
            .collect();

        let Some(preferred) = preferred_session(&matches, active_session_ids) else {
            continue;
        };

        assignments.insert(preferred.id.clone(), snapshot);
        claimed_session_ids.insert(preferred.id.clone());
        claimed_snapshot_ids.insert(snapshot.session_id.clone());
    }

    for snapshot in snapshots {
        if claimed_snapshot_ids.contains(&snapshot.session_id) {
            continue;
        }
        let matches: Vec<&AgentSession> = sessions
            .iter()
            .copied()
            .filter(|session| {
                ghostty_fallback_candidate_matches(
                    snapshot,
                    session,
                    &claimed_session_ids,
                    &claimed_snapshot_ids,
                    active_session_ids,
                    active_processes_by_session_id,
                    true,
                    now,
                )
            })
            .collect();

        let Some(preferred) = preferred_session(&matches, active_session_ids) else {
            continue;
        };

        assignments.insert(preferred.id.clone(), snapshot);
        claimed_session_ids.insert(preferred.id.clone());
        claimed_snapshot_ids.insert(snapshot.session_id.clone());
    }

    for snapshot in snapshots {
        if claimed_snapshot_ids.contains(&snapshot.session_id) {
            continue;
        }
        let matches: Vec<&AgentSession> = sessions
            .iter()
            .copied()
            .filter(|session| {
                !active_session_ids.contains(&session.id)
                    && is_recent_enough_for_inactive_match(session, now)
                    && exact_ghostty_snapshot_matches(snapshot, session, active_session_ids, now)
            })
            .collect();

        let Some(preferred) = preferred_session(&matches, active_session_ids) else {
            continue;
        };

        assignments.insert(preferred.id.clone(), snapshot);
        claimed_session_ids.insert(preferred.id.clone());
        claimed_snapshot_ids.insert(snapshot.session_id.clone());
    }

    for snapshot in snapshots {
        if claimed_snapshot_ids.contains(&snapshot.session_id) {
            continue;
        }
        let matches: Vec<&AgentSession> = sessions
            .iter()
            .copied()
            .filter(|session| {
                is_recent_enough_for_inactive_match(session, now)
                    && ghostty_fallback_candidate_matches(
                        snapshot,
                        session,
                        &claimed_session_ids,
                        &claimed_snapshot_ids,
                        active_session_ids,
                        active_processes_by_session_id,
                        false,
                        now,
                    )
            })
            .collect();

        let Some(preferred) = preferred_session(&matches, active_session_ids) else {
            continue;
        };

        assignments.insert(preferred.id.clone(), snapshot);
        claimed_session_ids.insert(preferred.id.clone());
        claimed_snapshot_ids.insert(snapshot.session_id.clone());
    }

    assignments
}

#[allow(clippy::too_many_arguments)]
fn ghostty_fallback_candidate_matches(
    snapshot: &GhosttyTerminalSnapshot,
    session: &AgentSession,
    claimed_session_ids: &HashSet<String>,
    claimed_snapshot_ids: &HashSet<String>,
    active_session_ids: &HashSet<String>,
    active_processes_by_session_id: &HashMap<String, &ProcessSnapshot>,
    require_active_session: bool,
    now: Millis,
) -> bool {
    if claimed_session_ids.contains(&session.id) {
        return false;
    }

    let is_active_session = active_session_ids.contains(&session.id);
    if require_active_session && !is_active_session {
        return false;
    }

    if !snapshot_likely_hosts_session(snapshot, session, is_active_session, now) {
        return false;
    }

    let jump_target = session.jump_target.as_ref();
    let active_process = active_processes_by_session_id.get(&session.id).copied();

    let snapshot_hint = hinted_tool(&snapshot.title);
    if let Some(hint) = snapshot_hint {
        if session.tool != hint {
            return false;
        }
    }

    // When the snapshot title carries no tool hint (e.g. a plain shell prompt like "~/project"), do not match it to agent sessions.
    // This prevents Claude/Codex sessions from binding to an unrelated terminal that just happens to share the same working directory.
    if snapshot_hint.is_none() && (session.tool == AgentTool::ClaudeCode || session.tool == AgentTool::Codex) {
        return false;
    }

    if let Some(jump_target) = jump_target {
        if !can_fallback_from_recorded_ghostty_session_id(jump_target, is_active_session, claimed_snapshot_ids) {
            return false;
        }
    }

    let candidate_working_directory = normalized_path_for_matching(jump_target.and_then(|j| j.working_directory.as_deref()))
        .or_else(|| normalized_path_for_matching(active_process.and_then(|p| p.working_directory.as_deref())));
    if candidate_working_directory == normalized_path_for_matching(Some(&snapshot.working_directory)) {
        return true;
    }

    session_workspace_name_candidates(session).contains(&snapshot_workspace_name(snapshot))
}

fn exact_ghostty_snapshot_matches(snapshot: &GhosttyTerminalSnapshot, session: &AgentSession, active_session_ids: &HashSet<String>, now: Millis) -> bool {
    if non_empty(session.jump_target.as_ref().and_then(|j| j.terminal_session_id.as_deref())).as_deref() != Some(snapshot.session_id.as_str()) {
        return false;
    }

    snapshot_likely_hosts_session(snapshot, session, active_session_ids.contains(&session.id), now)
}

fn snapshot_likely_hosts_session(snapshot: &GhosttyTerminalSnapshot, session: &AgentSession, is_active_session: bool, now: Millis) -> bool {
    if let Some(hint) = hinted_tool(&snapshot.title) {
        return hint == session.tool;
    }

    if is_active_session {
        return true;
    }

    recent_attachment_grace_applies(session, now)
}

fn can_fallback_from_recorded_ghostty_session_id(
    jump_target: &JumpTarget,
    allow_recorded_session_id_override: bool,
    claimed_snapshot_ids: &HashSet<String>,
) -> bool {
    if allow_recorded_session_id_override {
        return true;
    }

    let Some(recorded) = non_empty(jump_target.terminal_session_id.as_deref()) else {
        return true;
    };

    claimed_snapshot_ids.contains(&recorded)
}

fn session_workspace_name_candidates(session: &AgentSession) -> HashSet<String> {
    let mut candidates: HashSet<String> = HashSet::new();

    if let Some(workspace_name) = non_empty(session.jump_target.as_ref().map(|j| j.workspace_name.as_str())) {
        candidates.insert(workspace_name);
    }

    if let Some(working_directory) = non_empty(session.jump_target.as_ref().and_then(|j| j.working_directory.as_deref())) {
        let derived_workspace = last_path_component(&working_directory);
        if !derived_workspace.is_empty() {
            candidates.insert(derived_workspace);
        }
    }

    // `title.split(separator: "·", maxSplits: 1)` drops empty pieces, then each is trimmed.
    let title_pieces: Vec<String> = match session.title.split_once('·') {
        Some((left, right)) => [left, right].iter().filter(|piece| !piece.is_empty()).map(|piece| piece.trim().to_string()).collect(),
        None => vec![session.title.trim().to_string()].into_iter().filter(|_| !session.title.is_empty()).collect(),
    };
    if title_pieces.len() == 2 && !title_pieces[1].is_empty() {
        candidates.insert(title_pieces[1].clone());
    }

    candidates
}

fn snapshot_workspace_name(snapshot: &GhosttyTerminalSnapshot) -> String {
    last_path_component(&snapshot.working_directory)
}

/// `URL(fileURLWithPath:).lastPathComponent`: the last non-empty component, `/` for the root, empty for an empty path.
fn last_path_component(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return "/".to_string();
    }
    trimmed.rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

fn hinted_tool(title: &str) -> Option<AgentTool> {
    let normalized_title = title.trim().to_lowercase();
    if normalized_title.contains("codex") {
        return Some(AgentTool::Codex);
    }

    if normalized_title.contains("claude") {
        return Some(AgentTool::ClaudeCode);
    }

    None
}

fn snapshot_title_mentions_session_id(snapshot: &GhosttyTerminalSnapshot, session: &AgentSession) -> bool {
    let normalized_title = snapshot.title.to_lowercase();
    session_id_prefixes(session).iter().any(|prefix| normalized_title.contains(prefix.as_str()))
}

fn session_id_prefixes(session: &AgentSession) -> Vec<String> {
    let normalized_id = session.id.to_lowercase();
    let count = normalized_id.chars().count();
    [count, 18, 13, 8]
        .into_iter()
        .filter(|length| *length > 0 && count >= *length)
        .map(|length| normalized_id.chars().take(length).collect())
        .collect()
}

// ── Terminal.app attachment ────────────────────────────────────────────────────────────────────────────────────────────────────

fn attached_terminal_sessions<'a>(
    sessions: &[&AgentSession],
    availability: &'a SnapshotAvailability<TerminalTabSnapshot>,
) -> HashMap<String, &'a TerminalTabSnapshot> {
    let Some(snapshots) = availability.snapshots() else {
        return HashMap::new();
    };

    let mut result: HashMap<String, &TerminalTabSnapshot> = HashMap::new();
    for snapshot in snapshots {
        let matches: Vec<&AgentSession> = sessions.iter().copied().filter(|s| terminal_snapshot_matches(snapshot, s)).collect();
        let Some(session) = preferred_session(&matches, &HashSet::new()) else {
            continue;
        };
        result.insert(session.id.clone(), snapshot);
    }
    result
}

fn terminal_snapshot_matches(snapshot: &TerminalTabSnapshot, session: &AgentSession) -> bool {
    let Some(jump_target) = session.jump_target.as_ref() else {
        return false;
    };

    if let Some(tty) = non_empty(jump_target.terminal_tty.as_deref()) {
        return snapshot.tty == tty;
    }

    let Some(pane_title) = non_empty(Some(&jump_target.pane_title)) else {
        return false;
    };

    snapshot.custom_title.contains(&pane_title)
}

fn corrected_ghostty_jump_target(session: &AgentSession, snapshot: &GhosttyTerminalSnapshot) -> Option<JumpTarget> {
    let had_existing_jump_target = session.jump_target.is_some();
    let mut jump_target = session.jump_target.clone().unwrap_or_else(|| JumpTarget {
        terminal_app: "Ghostty".to_string(),
        workspace_name: last_path_component(&snapshot.working_directory),
        pane_title: snapshot.title.clone(),
        working_directory: Some(snapshot.working_directory.clone()),
        terminal_session_id: Some(snapshot.session_id.clone()),
        ..JumpTarget::default()
    });

    // Zellij runs inside Ghostty but has its own jump-back mechanism via pane IDs. Don't overwrite Zellij's terminal info with Ghostty's
    // session ID, as it would break Zellij pane targeting.
    if jump_target.terminal_app.to_lowercase() == "zellij" {
        return None;
    }

    let mut changed = !had_existing_jump_target;

    if normalized_terminal_name(Some(&jump_target.terminal_app)).as_deref() != Some("ghostty") {
        jump_target.terminal_app = "Ghostty".to_string();
        changed = true;
    }

    if non_empty(jump_target.terminal_session_id.as_deref()).as_deref() != Some(snapshot.session_id.as_str()) {
        jump_target.terminal_session_id = Some(snapshot.session_id.clone());
        changed = true;
    }

    if non_empty(jump_target.working_directory.as_deref()).as_deref() != Some(snapshot.working_directory.as_str()) {
        jump_target.working_directory = Some(snapshot.working_directory.clone());
        changed = true;
    }

    if let Some(title) = non_empty(Some(&snapshot.title)) {
        if title != jump_target.pane_title {
            jump_target.pane_title = title;
            changed = true;
        }
    }

    let workspace_name = last_path_component(&snapshot.working_directory);
    if !workspace_name.is_empty() && workspace_name != jump_target.workspace_name {
        jump_target.workspace_name = workspace_name;
        changed = true;
    }

    // a tab found by a session id in its title, by the folder or by its title is a guess (any program can write a title): only a
    // recorded id that did not change stays what it was
    mark_ids(&mut jump_target, session.jump_target.as_ref(), false, &[]);
    changed.then_some(jump_target)
}

fn corrected_terminal_jump_target(session: &AgentSession, snapshot: &TerminalTabSnapshot) -> Option<JumpTarget> {
    let mut jump_target = session.jump_target.clone()?;
    let mut changed = false;

    if normalized_terminal_name(Some(&jump_target.terminal_app)).as_deref() != Some("terminal") {
        jump_target.terminal_app = "Terminal".to_string();
        changed = true;
    }

    if non_empty(jump_target.terminal_tty.as_deref()).as_deref() != Some(snapshot.tty.as_str()) {
        jump_target.terminal_tty = Some(snapshot.tty.clone());
        changed = true;
    }

    if let Some(title) = non_empty(Some(&snapshot.custom_title)) {
        if title != jump_target.pane_title {
            jump_target.pane_title = title;
            changed = true;
        }
    }

    let exact = session.jump_target.as_ref().is_some_and(|p| p.has_exact(ID_TTY, &snapshot.tty));
    mark_ids(&mut jump_target, session.jump_target.as_ref(), exact, &[ID_TTY]);
    changed.then_some(jump_target)
}

// ── iTerm attachment ───────────────────────────────────────────────────────────────────────────────────────────────────────────

fn attached_iterm_sessions<'a>(
    sessions: &[&AgentSession],
    availability: &'a SnapshotAvailability<ITermSessionSnapshot>,
) -> HashMap<String, &'a ITermSessionSnapshot> {
    let Some(snapshots) = availability.snapshots() else {
        return HashMap::new();
    };

    let mut result: HashMap<String, &ITermSessionSnapshot> = HashMap::new();
    for snapshot in snapshots {
        let matches: Vec<&AgentSession> = sessions.iter().copied().filter(|s| iterm_snapshot_matches(snapshot, s)).collect();
        let Some(session) = preferred_session(&matches, &HashSet::new()) else {
            continue;
        };
        result.insert(session.id.clone(), snapshot);
    }
    result
}

fn iterm_snapshot_matches(snapshot: &ITermSessionSnapshot, session: &AgentSession) -> bool {
    let Some(jump_target) = session.jump_target.as_ref() else {
        return false;
    };

    if let Some(session_id) = non_empty(jump_target.terminal_session_id.as_deref()) {
        if snapshot.session_id == session_id {
            return true;
        }
    }

    if let Some(tty) = non_empty(jump_target.terminal_tty.as_deref()) {
        if snapshot.tty == tty {
            return true;
        }
    }

    let Some(pane_title) = non_empty(Some(&jump_target.pane_title)) else {
        return false;
    };

    snapshot.title.contains(&pane_title)
}

fn corrected_iterm_jump_target(session: &AgentSession, snapshot: &ITermSessionSnapshot) -> Option<JumpTarget> {
    let mut jump_target = session.jump_target.clone()?;
    let mut changed = false;

    if normalized_terminal_name(Some(&jump_target.terminal_app)).as_deref() != Some("iterm") {
        jump_target.terminal_app = "iTerm".to_string();
        changed = true;
    }

    if non_empty(jump_target.terminal_session_id.as_deref()).as_deref() != Some(snapshot.session_id.as_str()) {
        jump_target.terminal_session_id = Some(snapshot.session_id.clone());
        changed = true;
    }

    if non_empty(jump_target.terminal_tty.as_deref()).as_deref() != Some(snapshot.tty.as_str()) {
        jump_target.terminal_tty = Some(snapshot.tty.clone());
        changed = true;
    }

    if let Some(title) = non_empty(Some(&snapshot.title)) {
        if title != jump_target.pane_title {
            jump_target.pane_title = title;
            changed = true;
        }
    }

    let exact = session.jump_target.as_ref().is_some_and(|p| p.has_exact(ID_SESSION, &snapshot.session_id) || p.has_exact(ID_TTY, &snapshot.tty));
    mark_ids(&mut jump_target, session.jump_target.as_ref(), exact, &[ID_SESSION, ID_TTY]);
    changed.then_some(jump_target)
}

// ── active process assignment ──────────────────────────────────────────────────────────────────────────────────────────────────

fn active_processes_by_session_id<'a>(sessions: &[AgentSession], active_processes: &'a [ProcessSnapshot]) -> HashMap<String, &'a ProcessSnapshot> {
    let mut assignments: HashMap<String, &ProcessSnapshot> = HashMap::new();
    let active_codex_session_ids: HashSet<&str> =
        active_processes.iter().filter(|p| p.tool == Some(AgentTool::Codex)).filter_map(|p| p.session_id.as_deref()).collect();
    let active_claude_processes: Vec<&ProcessSnapshot> = active_processes.iter().filter(|p| p.tool == Some(AgentTool::ClaudeCode)).collect();

    for session in sessions {
        if session.tool == AgentTool::Codex && active_codex_session_ids.contains(session.id.as_str()) {
            if let Some(matched) =
                active_processes.iter().find(|p| p.tool == Some(AgentTool::Codex) && p.session_id.as_deref() == Some(session.id.as_str()))
            {
                assignments.insert(session.id.clone(), matched);
            }
        }
    }

    let mut claimed_claude_session_ids: HashSet<String> = assignments.keys().cloned().collect();
    let mut claimed_claude_process_indexes: HashSet<usize> = HashSet::new();

    for (index, process) in active_claude_processes.iter().enumerate() {
        let Some(process_session_id) = non_empty(process.session_id.as_deref()) else {
            continue;
        };
        let Some(matched) =
            sessions.iter().find(|s| s.tool == AgentTool::ClaudeCode && !claimed_claude_session_ids.contains(&s.id) && s.id == process_session_id)
        else {
            continue;
        };

        assignments.insert(matched.id.clone(), process);
        claimed_claude_session_ids.insert(matched.id.clone());
        claimed_claude_process_indexes.insert(index);
    }

    for (index, process) in active_claude_processes.iter().enumerate() {
        if claimed_claude_process_indexes.contains(&index) {
            continue;
        }
        let Some(matched) = unique_claude_fallback_candidate(process, sessions, &claimed_claude_session_ids) else {
            continue;
        };

        assignments.insert(matched.id.clone(), process);
        claimed_claude_session_ids.insert(matched.id.clone());
        claimed_claude_process_indexes.insert(index);
    }

    assignments
}

fn unique_claude_fallback_candidate<'a>(
    process: &ProcessSnapshot,
    sessions: &'a [AgentSession],
    claimed_session_ids: &HashSet<String>,
) -> Option<&'a AgentSession> {
    let tty = normalized_tty_for_matching(process.terminal_tty.as_deref());
    let cwd = normalized_path_for_matching(process.working_directory.as_deref());

    if let (Some(tty), Some(cwd)) = (&tty, &cwd) {
        let candidates = claude_candidates(sessions, claimed_session_ids, Some(tty), Some(cwd));
        if candidates.len() == 1 {
            return Some(candidates[0]);
        }
    }

    if let Some(tty) = &tty {
        let candidates = claude_candidates(sessions, claimed_session_ids, Some(tty), None);
        if candidates.len() == 1 {
            return Some(candidates[0]);
        }
    }

    if let Some(cwd) = &cwd {
        let candidates = claude_candidates(sessions, claimed_session_ids, None, Some(cwd));
        if candidates.len() == 1 {
            return Some(candidates[0]);
        }
    }

    None
}

fn claude_candidates<'a>(
    sessions: &'a [AgentSession],
    claimed_session_ids: &HashSet<String>,
    terminal_tty: Option<&String>,
    working_directory: Option<&String>,
) -> Vec<&'a AgentSession> {
    sessions
        .iter()
        .filter(|session| {
            if session.tool != AgentTool::ClaudeCode || claimed_session_ids.contains(&session.id) {
                return false;
            }

            if let Some(tty) = terminal_tty {
                if normalized_tty_for_matching(session.jump_target.as_ref().and_then(|j| j.terminal_tty.as_deref())).as_ref() != Some(tty) {
                    return false;
                }
            }

            if let Some(cwd) = working_directory {
                if normalized_path_for_matching(session.jump_target.as_ref().and_then(|j| j.working_directory.as_deref())).as_ref() != Some(cwd) {
                    return false;
                }
            }

            true
        })
        .collect()
}

// ── ordering and grace ─────────────────────────────────────────────────────────────────────────────────────────────────────────

fn preferred_session<'a>(sessions: &[&'a AgentSession], active_session_ids: &HashSet<String>) -> Option<&'a AgentSession> {
    sessions.iter().copied().min_by(|lhs, rhs| {
        let lhs_is_active = active_session_ids.contains(&lhs.id);
        let rhs_is_active = active_session_ids.contains(&rhs.id);
        if lhs_is_active != rhs_is_active {
            return if lhs_is_active { Ordering::Less } else { Ordering::Greater };
        }

        if phase_priority(lhs.phase) != phase_priority(rhs.phase) {
            return phase_priority(rhs.phase).cmp(&phase_priority(lhs.phase));
        }

        if lhs.updated_at != rhs.updated_at {
            return rhs.updated_at.cmp(&lhs.updated_at);
        }

        localized_standard_compare(&lhs.id, &rhs.id)
    })
}

fn phase_priority(phase: SessionPhase) -> i32 {
    match phase {
        SessionPhase::WaitingForApproval => 4,
        SessionPhase::WaitingForAnswer => 3,
        SessionPhase::Running => 2,
        SessionPhase::Completed => 1,
    }
}

/// Claude Code sessions without an active process should only match Ghostty snapshots if they were updated very recently (within
/// `INACTIVE_CLAUDE_MATCH_WINDOW`). This prevents old completed sessions from staying attached just because the terminal tab is still
/// open. Non-Claude sessions (Codex) are always eligible.
fn is_recent_enough_for_inactive_match(session: &AgentSession, now: Millis) -> bool {
    if session.tool != AgentTool::ClaudeCode {
        return true;
    }
    age_seconds(now, session.updated_at) <= INACTIVE_CLAUDE_MATCH_WINDOW
}

/// `fallbackAttachmentState`: Swift's `appIsRunning` argument picked between two identical results, so it is not carried over.
fn fallback_attachment_state(session: &AgentSession, allow_recent_attachment_grace: bool, now: Millis) -> SessionAttachmentState {
    let age = age_seconds(now, session.updated_at);

    if allow_recent_attachment_grace && recent_attachment_grace_applies(session, now) {
        return SessionAttachmentState::Attached;
    }

    if age <= STALE_GRACE_WINDOW {
        SessionAttachmentState::Stale
    } else {
        SessionAttachmentState::Detached
    }
}

fn recent_attachment_grace_applies(session: &AgentSession, now: Millis) -> bool {
    let age = age_seconds(now, session.updated_at);
    if age > LIVE_GRACE_WINDOW {
        return false;
    }

    if session.attachment_state != SessionAttachmentState::Attached {
        return false;
    }

    session.origin == Some(SessionOrigin::Live) || session.current_tool_name().is_some_and(|name| !name.is_empty())
}

fn non_empty(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn normalized_terminal_name(value: Option<&str>) -> Option<String> {
    value.map(|v| v.trim().to_lowercase())
}

// ── live snapshots ─────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[cfg(target_os = "macos")]
const GHOSTTY_BUNDLE_IDENTIFIER: &str = "com.mitchellh.ghostty";
#[cfg(target_os = "macos")]
const TERMINAL_BUNDLE_IDENTIFIER: &str = "com.apple.Terminal";
#[cfg(target_os = "macos")]
const ITERM_BUNDLE_IDENTIFIER: &str = "com.googlecode.iterm2";

/// The AppleScript that lists every Ghostty terminal as `id <FS> working directory <FS> name`, records joined by `<RS>`.
pub fn ghostty_script() -> &'static str {
    r#"set fieldSeparator to ASCII character 31
set recordSeparator to ASCII character 30
tell application "Ghostty"
    if not (it is running) then return ""
    set outputLines to {}
    repeat with aTerminal in terminals
        set terminalID to ""
        set terminalDirectory to ""
        set terminalTitle to ""
        try
            set terminalID to (id of aTerminal as text)
        end try
        try
            set terminalDirectory to (working directory of aTerminal as text)
        end try
        try
            set terminalTitle to (name of aTerminal as text)
        end try
        set end of outputLines to terminalID & fieldSeparator & terminalDirectory & fieldSeparator & terminalTitle
    end repeat
    set AppleScript's text item delimiters to recordSeparator
    set joinedOutput to outputLines as string
    set AppleScript's text item delimiters to ""
    return joinedOutput
end tell"#
}

/// The AppleScript that lists every Terminal.app tab as `tty <FS> custom title`, records joined by `<RS>`.
pub fn terminal_script() -> &'static str {
    r#"set fieldSeparator to ASCII character 31
set recordSeparator to ASCII character 30
tell application "Terminal"
    if not (it is running) then return ""
    set outputLines to {}
    repeat with aWindow in windows
        repeat with aTab in tabs of aWindow
            set tabTTY to ""
            set tabTitle to ""
            try
                set tabTTY to (tty of aTab as text)
            end try
            try
                set tabTitle to (custom title of aTab as text)
            end try
            set end of outputLines to tabTTY & fieldSeparator & tabTitle
        end repeat
    end repeat
    set AppleScript's text item delimiters to recordSeparator
    set joinedOutput to outputLines as string
    set AppleScript's text item delimiters to ""
    return joinedOutput
end tell"#
}

/// The AppleScript that lists every iTerm2 session as `id <FS> tty <FS> name`, records joined by `<RS>`.
pub fn iterm_script() -> &'static str {
    r#"set fieldSeparator to ASCII character 31
set recordSeparator to ASCII character 30
tell application "iTerm"
    if not (it is running) then return ""
    set outputLines to {}
    repeat with aWindow in windows
        repeat with aTab in tabs of aWindow
            repeat with aSession in sessions of aTab
                set sessionID to ""
                set sessionTTY to ""
                set sessionTitle to ""
                try
                    set sessionID to (id of aSession as text)
                end try
                try
                    set sessionTTY to (tty of aSession as text)
                end try
                try
                    set sessionTitle to (name of aSession as text)
                end try
                set end of outputLines to sessionID & fieldSeparator & sessionTTY & fieldSeparator & sessionTitle
            end repeat
        end repeat
    end repeat
    set AppleScript's text item delimiters to recordSeparator
    set joinedOutput to outputLines as string
    set AppleScript's text item delimiters to ""
    return joinedOutput
end tell"#
}

/// Splits osascript output into records (empty ones dropped) and each record into exactly `fields` fields (others dropped).
fn parse_records(output: &str, fields: usize) -> Vec<Vec<String>> {
    output
        .split(RECORD_SEPARATOR)
        .filter(|line| !line.is_empty())
        .map(|line| line.split(FIELD_SEPARATOR).map(str::to_string).collect::<Vec<String>>())
        .filter(|values| values.len() == fields)
        .collect()
}

pub fn parse_ghostty_snapshots(output: &str) -> Vec<GhosttyTerminalSnapshot> {
    parse_records(output, 3)
        .into_iter()
        .map(|mut v| GhosttyTerminalSnapshot { title: v.remove(2), working_directory: v.remove(1), session_id: v.remove(0) })
        .collect()
}

pub fn parse_terminal_snapshots(output: &str) -> Vec<TerminalTabSnapshot> {
    parse_records(output, 2).into_iter().map(|mut v| TerminalTabSnapshot { custom_title: v.remove(1), tty: v.remove(0) }).collect()
}

pub fn parse_iterm_snapshots(output: &str) -> Vec<ITermSessionSnapshot> {
    parse_records(output, 3)
        .into_iter()
        .map(|mut v| ITermSessionSnapshot { title: v.remove(2), tty: v.remove(1), session_id: v.remove(0) })
        .collect()
}

/// `osascript -e <script>` with the 1 s deadline; the trimmed output, or why it failed.
#[cfg(target_os = "macos")]
pub(crate) fn run_apple_script(script: &str) -> Result<String, String> {
    use std::time::Duration;
    let outcome = waitplay_core::subprocess::run("/usr/bin/osascript", &["-e", script], Duration::from_secs(1))
        .ok_or_else(|| "AppleScript probe could not start.".to_string())?;
    if outcome.timed_out {
        return Err("AppleScript probe timed out.".to_string());
    }
    if outcome.status != Some(0) {
        return Err("AppleScript probe failed.".to_string());
    }
    Ok(outcome.stdout.trim().to_string())
}

#[cfg(target_os = "macos")]
fn is_running(bundle_identifier: &str) -> bool {
    use objc2_app_kit::NSRunningApplication;
    use objc2_foundation::NSString;
    !NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle_identifier)).is_empty()
}

/// Not running: no tabs, and that is a complete answer. Running but the query failed: no answer.
#[cfg(target_os = "macos")]
fn availability<S>(bundle_identifier: &str, query: impl Fn() -> Result<Vec<S>, String>) -> SnapshotAvailability<S> {
    if !is_running(bundle_identifier) {
        return SnapshotAvailability::Available { snapshots: Vec::new(), app_is_running: false };
    }
    match query() {
        Ok(snapshots) => SnapshotAvailability::Available { snapshots, app_is_running: true },
        Err(_) => SnapshotAvailability::Unavailable { app_is_running: true },
    }
}

#[cfg(target_os = "macos")]
pub fn ghostty_snapshot_availability() -> SnapshotAvailability<GhosttyTerminalSnapshot> {
    availability(GHOSTTY_BUNDLE_IDENTIFIER, || run_apple_script(ghostty_script()).map(|o| parse_ghostty_snapshots(&o)))
}

#[cfg(target_os = "macos")]
pub fn terminal_snapshot_availability() -> SnapshotAvailability<TerminalTabSnapshot> {
    availability(TERMINAL_BUNDLE_IDENTIFIER, || run_apple_script(terminal_script()).map(|o| parse_terminal_snapshots(&o)))
}

#[cfg(target_os = "macos")]
pub fn iterm_snapshot_availability() -> SnapshotAvailability<ITermSessionSnapshot> {
    availability(ITERM_BUNDLE_IDENTIFIER, || run_apple_script(iterm_script()).map(|o| parse_iterm_snapshots(&o)))
}

// Ghostty, Terminal.app and iTerm2 do not exist off macOS: there is no tab list to ask, so the answer is "unavailable" and the sessions
// fall back to the grace windows and the process-ancestry pass.
#[cfg(not(target_os = "macos"))]
pub fn ghostty_snapshot_availability() -> SnapshotAvailability<GhosttyTerminalSnapshot> {
    SnapshotAvailability::Unavailable { app_is_running: false }
}

#[cfg(not(target_os = "macos"))]
pub fn terminal_snapshot_availability() -> SnapshotAvailability<TerminalTabSnapshot> {
    SnapshotAvailability::Unavailable { app_is_running: false }
}

#[cfg(not(target_os = "macos"))]
pub fn iterm_snapshot_availability() -> SnapshotAvailability<ITermSessionSnapshot> {
    SnapshotAvailability::Unavailable { app_is_running: false }
}

// ── process ancestry (Windows) ─────────────────────────────────────────────────────────────────────────────────────────────────

/// A snapshot of the process table: pid -> (parent pid, lower-cased executable stem).
#[cfg(any(windows, test))]
#[derive(Clone, Debug, Default)]
pub struct ProcessTree {
    entries: HashMap<u32, (u32, String)>,
}

/// The longest ancestor chain followed; a recycled pid can make the table loop.
#[cfg(any(windows, test))]
const MAX_ANCESTORS: usize = 64;

#[cfg(any(windows, test))]
impl ProcessTree {
    pub fn from_entries(entries: impl IntoIterator<Item = (u32, u32, String)>) -> ProcessTree {
        ProcessTree { entries: entries.into_iter().map(|(pid, ppid, stem)| (pid, (ppid, stem))).collect() }
    }

    pub fn is_alive(&self, pid: u32) -> bool {
        self.entries.contains_key(&pid)
    }

    pub fn stem_of(&self, pid: u32) -> Option<&str> {
        self.entries.get(&pid).map(|(_, stem)| stem.as_str())
    }

    /// The parents of `pid`, nearest first (not `pid` itself).
    pub fn ancestors(&self, pid: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut seen = HashSet::from([pid]);
        let mut current = pid;
        while out.len() < MAX_ANCESTORS {
            let Some((parent, _)) = self.entries.get(&current) else { break };
            if *parent == 0 || !self.entries.contains_key(parent) || !seen.insert(*parent) {
                break;
            }
            out.push(*parent);
            current = *parent;
        }
        out
    }

    /// `pid` itself or its nearest ancestor that is a terminal / editor host process.
    pub fn hosting_terminal(&self, pid: u32) -> Option<u32> {
        std::iter::once(pid).chain(self.ancestors(pid)).find(|p| self.stem_of(*p).is_some_and(is_terminal_host_stem))
    }
}

/// Whether an executable stem (lower case, no `.exe`) is a program that shows a terminal or hosts an agent's integrated terminal. The
/// shells (PowerShell, cmd, WSL) are not: they run inside a host, they are not one.
#[cfg(any(windows, test))]
pub(crate) fn is_terminal_host_stem(stem: &str) -> bool {
    let stem = stem.trim_end_matches("-gui");
    // JetBrains and ConEmu ship `idea64`, `conemu64`
    let unsuffixed = stem.strip_suffix("64").unwrap_or(stem);
    let host = |name: &str| supported_terminal_app(Some(name)).is_some_and(|app| !matches!(app, "PowerShell" | "Command Prompt" | "WSL"));
    host(stem) || host(unsuffixed) || matches!(unsuffixed, "openconsole" | "conhost")
}

/// The pid pass: a session that no tab or process match attached, whose agent process is alive and runs under a live terminal / editor
/// host process, is attached. The pid is the one the hooks reported (`session_pids`) or the one of the active process assigned to the
/// session. Sessions that are already attached are left alone.
#[cfg(any(windows, test))]
pub fn attach_by_process_ancestry(
    resolutions: &mut HashMap<String, SessionResolution>,
    sessions: &[AgentSession],
    active_processes: &[ProcessSnapshot],
    session_pids: &HashMap<String, u32>,
    tree: &ProcessTree,
) {
    let by_session_id = active_processes_by_session_id(sessions, active_processes);
    for session in sessions {
        let Some(resolution) = resolutions.get_mut(&session.id) else { continue };
        if resolution.attachment_state == SessionAttachmentState::Attached {
            continue;
        }
        let pid = session_pids.get(&session.id).copied().or_else(|| by_session_id.get(&session.id).and_then(|p| p.pid));
        let Some(pid) = pid else { continue };
        if tree.is_alive(pid) && tree.hosting_terminal(pid).is_some() {
            resolution.attachment_state = SessionAttachmentState::Attached;
        }
    }
}

/// The live process table (ToolHelp snapshot); `None` when it cannot be read.
#[cfg(windows)]
pub(crate) fn capture_process_tree() -> Option<ProcessTree> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};

    let mut entries = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut pe = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let n = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
                let name = String::from_utf16_lossy(&pe.szExeFile[..n]).to_lowercase();
                let stem = name.strip_suffix(".exe").unwrap_or(&name).to_string();
                entries.push((pe.th32ProcessID, pe.th32ParentProcessID, stem));
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    (!entries.is_empty()).then(|| ProcessTree::from_entries(entries))
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn capture_process_tree() -> Option<ProcessTree> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use waitplay_core::session_state::{ClaudeSessionMetadata, CodexSessionMetadata};

    // `Date(timeIntervalSince1970: n)`: milliseconds since the epoch.
    fn at(seconds: i64) -> Millis {
        seconds * 1000
    }

    fn no_ghostty() -> SnapshotAvailability<GhosttyTerminalSnapshot> {
        SnapshotAvailability::Available { snapshots: Vec::new(), app_is_running: false }
    }

    fn no_terminal() -> SnapshotAvailability<TerminalTabSnapshot> {
        SnapshotAvailability::Available { snapshots: Vec::new(), app_is_running: false }
    }

    fn gsnap(session_id: &str, working_directory: &str, title: &str) -> GhosttyTerminalSnapshot {
        GhosttyTerminalSnapshot { session_id: session_id.into(), working_directory: working_directory.into(), title: title.into() }
    }

    fn ghostty_available(snapshots: Vec<GhosttyTerminalSnapshot>) -> SnapshotAvailability<GhosttyTerminalSnapshot> {
        SnapshotAvailability::Available { snapshots, app_is_running: true }
    }

    fn jump(app: &str, workspace: &str, pane: &str, cwd: Option<&str>, terminal_session_id: Option<&str>, tty: Option<&str>) -> JumpTarget {
        JumpTarget {
            terminal_app: app.into(),
            workspace_name: workspace.into(),
            pane_title: pane.into(),
            working_directory: cwd.map(str::to_string),
            terminal_session_id: terminal_session_id.map(str::to_string),
            terminal_tty: tty.map(str::to_string),
            ..JumpTarget::default()
        }
    }

    /// `AgentSession(... origin: .live, attachmentState: ...)`.
    fn agent(id: &str, title: &str, tool: AgentTool, state: SessionAttachmentState, phase: SessionPhase, updated_at: Millis, jt: Option<JumpTarget>) -> AgentSession {
        let mut s = AgentSession::new(id, title, tool, phase, "Summary", updated_at);
        s.origin = Some(SessionOrigin::Live);
        s.attachment_state = state;
        s.jump_target = jt;
        s
    }

    fn ghostty_session(id: &str, updated_at: Millis, phase: SessionPhase, terminal_session_id: &str, pane_title: &str, cwd: &str, workspace: &str) -> AgentSession {
        agent(
            id,
            &format!("Codex · {workspace}"),
            AgentTool::Codex,
            SessionAttachmentState::Attached,
            phase,
            updated_at,
            Some(jump("Ghostty", workspace, pane_title, Some(cwd), Some(terminal_session_id), None)),
        )
    }

    /// The Swift test helper with its default arguments.
    fn default_ghostty_session(id: &str, updated_at: Millis, phase: SessionPhase, terminal_session_id: &str) -> AgentSession {
        ghostty_session(id, updated_at, phase, terminal_session_id, "codex ~/tmp/worktree", "/tmp/worktree", "worktree")
    }

    fn terminal_session(id: &str, updated_at: Millis, phase: SessionPhase, tty: &str, current_tool: Option<&str>) -> AgentSession {
        let mut s = agent(
            id,
            "Codex · worktree",
            AgentTool::Codex,
            SessionAttachmentState::Attached,
            phase,
            updated_at,
            Some(jump("Terminal", "worktree", "codex ~/tmp/worktree", Some("/tmp/worktree"), None, Some(tty))),
        );
        s.codex_metadata = current_tool.map(|t| CodexSessionMetadata { current_tool: Some(t.into()), ..CodexSessionMetadata::default() });
        s
    }

    fn claude(id: &str, title: &str, state: SessionAttachmentState, phase: SessionPhase, updated_at: Millis, jt: JumpTarget) -> AgentSession {
        agent(id, title, AgentTool::ClaudeCode, state, phase, updated_at, Some(jt))
    }

    fn states(
        sessions: &[AgentSession],
        ghostty: SnapshotAvailability<GhosttyTerminalSnapshot>,
        active: &[ProcessSnapshot],
        now: Millis,
    ) -> HashMap<String, SessionAttachmentState> {
        attachment_states_with(sessions, &ghostty, &no_terminal(), &SnapshotAvailability::none_running(), active, true, now)
    }

    fn resolutions(
        sessions: &[AgentSession],
        ghostty: SnapshotAvailability<GhosttyTerminalSnapshot>,
        active: &[ProcessSnapshot],
        now: Millis,
    ) -> HashMap<String, SessionResolution> {
        session_resolutions_with(sessions, &ghostty, &no_terminal(), &SnapshotAvailability::none_running(), active, true, now)
    }

    fn proc(tool: AgentTool, session_id: Option<&str>, cwd: &str, tty: &str) -> ProcessSnapshot {
        ProcessSnapshot::new(tool, session_id, Some(cwd), Some(tty))
    }

    use SessionAttachmentState::{Attached, Detached, Stale};
    use SessionPhase::{Completed, Running, WaitingForApproval};

    #[test]
    fn ghostty_keeps_only_newest_session_attached_per_snapshot() {
        let now = at(1_000);
        let older = default_ghostty_session("older", now - 60_000, Completed, "ghostty-1");
        let newer = default_ghostty_session("newer", now, Running, "ghostty-1");

        let updates = states(&[older, newer], ghostty_available(vec![gsnap("ghostty-1", "/tmp/worktree", "codex ~/tmp/worktree")]), &[], now);

        assert_eq!(updates["newer"], Attached);
        assert_eq!(updates["older"], Stale);
    }

    #[test]
    fn ghostty_stable_identifier_prevents_working_directory_fallback_matches() {
        let now = at(1_000);
        let session = ghostty_session("session-1", now - 30_000, Running, "ghostty-stale", "codex ~/tmp/worktree", "/tmp/worktree", "worktree");

        let updates = states(&[session], ghostty_available(vec![gsnap("ghostty-active", "/tmp/worktree", "codex ~/tmp/worktree")]), &[], now);

        assert_eq!(updates["session-1"], Stale);
    }

    #[test]
    fn ghostty_rehomes_misbinding_when_recorded_terminal_is_already_claimed() {
        let now = at(1_000);
        let primary = ghostty_session("primary", now, Running, "ghostty-1", "codex ~/tmp/worktree", "/tmp/worktree", "worktree");
        let rehomed = ghostty_session("rehomed", now - 30_000, Completed, "ghostty-1", "codex ~/tmp/worktree", "/tmp/personal", "worktree");

        let r = resolutions(
            &[primary, rehomed],
            ghostty_available(vec![
                gsnap("ghostty-1", "/tmp/worktree", "codex ~/tmp/worktree"),
                gsnap("ghostty-2", "/tmp/personal", "codex ~/tmp/personal"),
            ]),
            &[],
            now,
        );

        assert_eq!(r["primary"].attachment_state, Attached);
        assert_eq!(r["rehomed"].attachment_state, Attached);
        let corrected = r["rehomed"].corrected_jump_target.as_ref().unwrap();
        assert_eq!(corrected.terminal_session_id.as_deref(), Some("ghostty-2"));
        assert_eq!(corrected.pane_title, "codex ~/tmp/personal");
        assert_eq!(corrected.workspace_name, "personal");
    }

    #[test]
    fn ghostty_rehomes_from_title_workspace_when_jump_target_directory_is_wrong() {
        let now = at(1_000);
        let primary = ghostty_session("primary", now, Running, "ghostty-1", "codex ~/tmp/worktree", "/tmp/open-island", "open-island");
        let rehomed = agent(
            "rehomed",
            "Codex · claude-research",
            AgentTool::Codex,
            Attached,
            Completed,
            now - 30_000,
            Some(jump("Ghostty", "open-island", "codex ~/tmp/open-island", Some("/tmp/open-island"), Some("ghostty-1"), None)),
        );

        let r = resolutions(
            &[primary, rehomed],
            ghostty_available(vec![
                gsnap("ghostty-1", "/tmp/open-island", "codex ~/tmp/open-island"),
                gsnap("ghostty-2", "/tmp/claude-research", "codex ~/tmp/claude-research"),
            ]),
            &[],
            now,
        );

        assert_eq!(r["primary"].attachment_state, Attached);
        assert_eq!(r["rehomed"].attachment_state, Attached);
        let corrected = r["rehomed"].corrected_jump_target.as_ref().unwrap();
        assert_eq!(corrected.terminal_session_id.as_deref(), Some("ghostty-2"));
        assert_eq!(corrected.workspace_name, "claude-research");
        assert_eq!(corrected.working_directory.as_deref(), Some("/tmp/claude-research"));
    }

    #[test]
    fn explicit_terminal_miss_drops_recently_attached_session_out_of_live_state() {
        let now = at(1_000);
        let session = terminal_session("session-1", now - 30_000, Running, "/dev/ttys001", Some("Bash"));

        let updates = attachment_states_with(
            &[session],
            &no_ghostty(),
            &SnapshotAvailability::Available { snapshots: Vec::<TerminalTabSnapshot>::new(), app_is_running: true },
            &SnapshotAvailability::none_running(),
            &[],
            true,
            now,
        );

        assert_eq!(updates["session-1"], Stale);
    }

    #[test]
    fn unavailable_ghostty_probe_retains_recent_grace_state() {
        let now = at(1_000);
        let session = default_ghostty_session("session-1", now - 30_000, Running, "ghostty-1");

        let updates = states(&[session], SnapshotAvailability::Unavailable { app_is_running: true }, &[], now);

        assert_eq!(updates["session-1"], Attached);
    }

    #[test]
    fn cold_start_probe_does_not_revive_recent_session_without_authoritative_terminal_data() {
        let now = at(1_000);
        let session = default_ghostty_session("session-1", now - 30_000, Running, "ghostty-1");

        let report = session_resolution_report_with(
            &[session],
            &SnapshotAvailability::Unavailable { app_is_running: true },
            &no_terminal(),
            &SnapshotAvailability::none_running(),
            &[],
            false,
            now,
        );

        assert!(!report.is_authoritative);
        assert_eq!(report.resolutions["session-1"].attachment_state, Stale);
    }

    #[test]
    fn unavailable_ghostty_probe_still_attaches_active_completed_codex_session() {
        let now = at(1_000);
        let session = default_ghostty_session("session-1", now - 600_000, Completed, "ghostty-stale");

        let updates = states(
            &[session],
            SnapshotAvailability::Unavailable { app_is_running: true },
            &[proc(AgentTool::Codex, Some("session-1"), "/tmp/worktree", "/dev/ttys000")],
            now,
        );

        assert_eq!(updates["session-1"], Attached);
    }

    #[test]
    fn unavailable_ghostty_probe_still_attaches_active_claude_session() {
        let now = at(1_000);
        let session = claude(
            "claude-session",
            "Claude · open-island",
            Stale,
            Completed,
            now - 600_000,
            jump("Unknown", "open-island", "Claude e45d5e87", Some("/tmp/open-island"), None, None),
        );

        let updates = states(
            &[session],
            SnapshotAvailability::Unavailable { app_is_running: true },
            &[proc(AgentTool::ClaudeCode, None, "/tmp/open-island", "/dev/ttys002")],
            now,
        );

        assert_eq!(updates["claude-session"], Attached);
    }

    #[test]
    fn active_claude_process_does_not_attach_ambiguous_same_directory_sessions_without_stronger_signals() {
        let now = at(1_000);
        let current = claude(
            "claude-current",
            "Claude · open-island",
            Stale,
            Completed,
            now,
            jump("Unknown", "open-island", "Claude current", Some("/tmp/open-island"), None, None),
        );
        let older = claude(
            "claude-older",
            "Claude · open-island",
            Stale,
            Completed,
            now - 18 * 3_600_000,
            jump("Unknown", "open-island", "Claude older", Some("/tmp/open-island"), None, None),
        );

        let updates = states(
            &[current, older],
            SnapshotAvailability::Unavailable { app_is_running: true },
            &[proc(AgentTool::ClaudeCode, None, "/tmp/open-island", "/dev/ttys002")],
            now,
        );

        assert_ne!(updates["claude-current"], Attached);
        assert_ne!(updates["claude-older"], Attached);
    }

    #[test]
    fn active_claude_process_matches_exact_session_id_before_working_directory_fallback() {
        let now = at(1_000);
        let resumed = claude(
            "9df061a9-6836-4ccb-b83b-aea3196eca43",
            "Claude · open-island",
            Stale,
            Completed,
            now - 18 * 3_600_000,
            jump("Unknown", "open-island", "Claude resumed", Some("/tmp/open-island"), None, None),
        );
        let newer = claude(
            "claude-current",
            "Claude · open-island",
            Stale,
            Completed,
            now,
            jump("Unknown", "open-island", "Claude current", Some("/tmp/open-island"), None, None),
        );

        let updates = states(
            &[resumed, newer],
            SnapshotAvailability::Unavailable { app_is_running: true },
            &[proc(AgentTool::ClaudeCode, Some("9df061a9-6836-4ccb-b83b-aea3196eca43"), "/tmp/open-island", "/dev/ttys002")],
            now,
        );

        assert_eq!(updates["9df061a9-6836-4ccb-b83b-aea3196eca43"], Attached);
        assert_ne!(updates["claude-current"], Attached);
    }

    #[test]
    fn ghostty_exact_match_prefers_running_claude_session_over_newer_completed_session() {
        let now = at(1_000);
        let mut running = claude(
            "claude-running",
            "Claude · open-island",
            Stale,
            Running,
            now - 120_000,
            jump("Ghostty", "open-island", "claude --dangerously ~/p/open-island", Some("/tmp/open-island"), Some("ghostty-claude"), None),
        );
        running.claude_metadata = Some(ClaudeSessionMetadata {
            transcript_path: Some("/tmp/claude-running.jsonl".into()),
            current_tool: Some("Task".into()),
            ..ClaudeSessionMetadata::default()
        });
        let mut completed = claude(
            "claude-completed",
            "Claude · open-island",
            Stale,
            Completed,
            now,
            jump("Ghostty", "open-island", "claude --dangerously ~/p/open-island", Some("/tmp/open-island"), Some("ghostty-claude"), None),
        );
        completed.claude_metadata = Some(ClaudeSessionMetadata {
            transcript_path: Some("/tmp/claude-completed.jsonl".into()),
            last_assistant_message: Some("Done.".into()),
            ..ClaudeSessionMetadata::default()
        });

        let updates = states(
            &[completed, running],
            ghostty_available(vec![gsnap("ghostty-claude", "/tmp/open-island", "claude --dangerously ~/p/open-island")]),
            &[],
            now,
        );

        assert_eq!(updates["claude-running"], Attached);
        assert_ne!(updates["claude-completed"], Attached);
    }

    #[test]
    fn active_claude_process_can_fallback_to_unique_tty_match() {
        let now = at(1_000);
        let current = claude(
            "claude-current",
            "Claude · open-island",
            Stale,
            Completed,
            now - 600_000,
            jump("Unknown", "open-island", "Claude current", Some("/tmp/open-island"), None, Some("/dev/ttys002")),
        );
        let older = claude(
            "claude-older",
            "Claude · open-island",
            Stale,
            Completed,
            now - 18 * 3_600_000,
            jump("Unknown", "open-island", "Claude older", Some("/tmp/open-island"), None, Some("/dev/ttys099")),
        );

        let updates = states(
            &[current, older],
            SnapshotAvailability::Unavailable { app_is_running: true },
            &[proc(AgentTool::ClaudeCode, None, "/tmp/open-island", "/dev/ttys002")],
            now,
        );

        assert_eq!(updates["claude-current"], Attached);
        assert_ne!(updates["claude-older"], Attached);
    }

    #[test]
    fn unknown_terminal_session_rehomes_to_ghostty_from_working_directory() {
        let now = at(1_000);
        let mut session = claude(
            "claude-session",
            "Claude · open-island",
            Stale,
            Running,
            now,
            jump("Unknown", "open-island", "Claude 12345678", Some("/tmp/open-island"), None, None),
        );
        session.claude_metadata = Some(ClaudeSessionMetadata {
            transcript_path: Some("/tmp/session.jsonl".into()),
            current_tool: Some("Task".into()),
            ..ClaudeSessionMetadata::default()
        });
        session.summary = "Running Task tool".into();

        let r = resolutions(&[session], ghostty_available(vec![gsnap("ghostty-1", "/tmp/open-island", "claude ~/tmp/open-island")]), &[], now);

        assert_eq!(r["claude-session"].attachment_state, Attached);
        let corrected = r["claude-session"].corrected_jump_target.as_ref().unwrap();
        assert_eq!(corrected.terminal_app, "Ghostty");
        assert_eq!(corrected.terminal_session_id.as_deref(), Some("ghostty-1"));
        assert_eq!(corrected.working_directory.as_deref(), Some("/tmp/open-island"));
    }

    #[test]
    fn active_codex_session_rehomes_to_remaining_ghostty_snapshot() {
        let now = at(1_000);
        let primary = ghostty_session("primary", now, Running, "ghostty-1", "codex ~/tmp/worktree", "/tmp/open-island", "worktree");
        let active_but_misbinding =
            ghostty_session("active-rehomed", now - 30_000, Running, "ghostty-frontmost", "codex ~/tmp/worktree", "/tmp/open-island", "worktree");

        let r = resolutions(
            &[primary, active_but_misbinding],
            ghostty_available(vec![
                gsnap("ghostty-1", "/tmp/open-island", "codex ~/tmp/open-island"),
                gsnap("ghostty-2", "/tmp/open-island", "codex ~/tmp/open-island"),
            ]),
            &[
                proc(AgentTool::Codex, Some("primary"), "/tmp/open-island", "/dev/ttys000"),
                proc(AgentTool::Codex, Some("active-rehomed"), "/tmp/open-island", "/dev/ttys001"),
            ],
            now,
        );

        assert_eq!(r["primary"].attachment_state, Attached);
        assert_eq!(r["active-rehomed"].attachment_state, Attached);
        assert_eq!(r["active-rehomed"].corrected_jump_target.as_ref().unwrap().terminal_session_id.as_deref(), Some("ghostty-2"));
    }

    #[test]
    fn active_codex_session_beats_stale_exact_ghostty_binding() {
        let now = at(1_000);
        let primary = ghostty_session("primary", now, Running, "ghostty-1", "codex ~/tmp/worktree", "/tmp/open-island", "worktree");
        let active_rehomed =
            ghostty_session("active-rehomed", now - 30_000, Running, "ghostty-frontmost", "codex ~/tmp/worktree", "/tmp/open-island", "worktree");
        let stale_exact =
            ghostty_session("stale-exact", now - 18 * 3_600_000, Completed, "ghostty-2", "codex ~/tmp/worktree", "/tmp/open-island", "worktree");

        let r = resolutions(
            &[primary, active_rehomed, stale_exact],
            ghostty_available(vec![
                gsnap("ghostty-1", "/tmp/open-island", "codex ~/tmp/open-island"),
                gsnap("ghostty-2", "/tmp/open-island", "codex ~/tmp/open-island"),
            ]),
            &[
                proc(AgentTool::Codex, Some("primary"), "/tmp/open-island", "/dev/ttys000"),
                proc(AgentTool::Codex, Some("active-rehomed"), "/tmp/open-island", "/dev/ttys001"),
            ],
            now,
        );

        assert_eq!(r["primary"].attachment_state, Attached);
        assert_eq!(r["active-rehomed"].attachment_state, Attached);
        assert_eq!(r["active-rehomed"].corrected_jump_target.as_ref().unwrap().terminal_session_id.as_deref(), Some("ghostty-2"));
        assert_ne!(r["stale-exact"].attachment_state, Attached);
    }

    #[test]
    fn claude_session_id_prefix_in_ghostty_title_beats_same_directory_codex_session() {
        let now = at(1_000);
        let codex = ghostty_session("codex-session", now, Running, "ghostty-codex", "codex ~/tmp/worktree", "/tmp/open-island", "worktree");
        let claude_id = "e45d5e87-66d0-4f67-8399-6ebc02f3d453";
        let mut claude_session = claude(
            claude_id,
            "Claude · open-island",
            Stale,
            Running,
            now - 30_000,
            jump("Unknown", "open-island", "Claude e45d5e87", Some("/tmp/open-island"), None, None),
        );
        claude_session.claude_metadata = Some(ClaudeSessionMetadata {
            transcript_path: Some("/tmp/e45d5e87.jsonl".into()),
            current_tool: Some("Task".into()),
            ..ClaudeSessionMetadata::default()
        });

        let r = resolutions(
            &[codex, claude_session],
            ghostty_available(vec![
                gsnap("ghostty-codex", "/tmp/open-island", "codex ~/tmp/open-island"),
                gsnap("ghostty-claude", "/tmp/open-island", "open-island · hi · e45d5e87-66d0-4f"),
            ]),
            &[
                proc(AgentTool::Codex, Some("codex-session"), "/tmp/open-island", "/dev/ttys000"),
                proc(AgentTool::ClaudeCode, None, "/tmp/open-island", "/dev/ttys002"),
            ],
            now,
        );

        assert_eq!(r["codex-session"].attachment_state, Attached);
        assert_eq!(r[claude_id].attachment_state, Attached);
        let corrected = r[claude_id].corrected_jump_target.as_ref().unwrap();
        assert_eq!(corrected.terminal_session_id.as_deref(), Some("ghostty-claude"));
        assert_eq!(corrected.pane_title, "open-island · hi · e45d5e87-66d0-4f");
    }

    #[test]
    fn claude_prefix_claim_overrides_misbinding_recorded_ghostty_session_id() {
        let now = at(1_000);
        let misbound_codex = ghostty_session(
            "misbound-codex",
            now,
            Running,
            "ghostty-claude",
            "open-island · hi · e45d5e87-66d0-4f",
            "/tmp/open-island",
            "worktree",
        );
        let claude_id = "e45d5e87-66d0-4f67-8399-6ebc02f3d453";
        let mut claude_session = claude(
            claude_id,
            "Claude · open-island",
            Stale,
            Running,
            now - 30_000,
            jump("Unknown", "open-island", "Claude e45d5e87", Some("/tmp/open-island"), None, None),
        );
        claude_session.claude_metadata = Some(ClaudeSessionMetadata {
            transcript_path: Some("/tmp/e45d5e87.jsonl".into()),
            current_tool: Some("Task".into()),
            ..ClaudeSessionMetadata::default()
        });

        let r = resolutions(
            &[misbound_codex, claude_session],
            ghostty_available(vec![
                gsnap("ghostty-claude", "/tmp/open-island", "open-island · hi · e45d5e87-66d0-4f"),
                gsnap("ghostty-codex", "/tmp/open-island", "codex ~/tmp/open-island"),
            ]),
            &[
                proc(AgentTool::Codex, Some("misbound-codex"), "/tmp/open-island", "/dev/ttys001"),
                proc(AgentTool::ClaudeCode, None, "/tmp/open-island", "/dev/ttys002"),
            ],
            now,
        );

        assert_eq!(r[claude_id].attachment_state, Attached);
        assert_eq!(r[claude_id].corrected_jump_target.as_ref().unwrap().terminal_session_id.as_deref(), Some("ghostty-claude"));
        assert_eq!(r["misbound-codex"].attachment_state, Attached);
        assert_eq!(r["misbound-codex"].corrected_jump_target.as_ref().unwrap().terminal_session_id.as_deref(), Some("ghostty-codex"));
    }

    #[test]
    fn active_codex_session_without_jump_target_can_attach_from_process_working_directory() {
        let now = at(1_000);
        let mut session = AgentSession::new("active-no-jump-target", "Codex · open-island", AgentTool::Codex, Completed, "Finished", now);
        session.origin = Some(SessionOrigin::Live);
        session.attachment_state = Stale;

        let r = resolutions(
            &[session],
            ghostty_available(vec![gsnap("ghostty-codex", "/tmp/open-island", "codex ~/tmp/open-island")]),
            &[proc(AgentTool::Codex, Some("active-no-jump-target"), "/tmp/VIBE-island", "/dev/ttys012")],
            now,
        );

        assert_eq!(r["active-no-jump-target"].attachment_state, Attached);
        let corrected = r["active-no-jump-target"].corrected_jump_target.as_ref().unwrap();
        assert_eq!(corrected.terminal_session_id.as_deref(), Some("ghostty-codex"));
        assert_eq!(corrected.working_directory.as_deref(), Some("/tmp/open-island"));
    }

    #[test]
    fn ghostty_session_list_regression_only_keeps_live_looking_tabs_attached() {
        let now = at(10_000);
        let old = now - 18 * 3_600_000;
        let open_island = "/Users/wangruobing/personal/open-island";
        let mut approval = agent(
            "session-approval",
            "Codex · open-island",
            AgentTool::Codex,
            Attached,
            WaitingForApproval,
            old,
            Some(jump("Ghostty", "open-island", "codex ~/p/open-island", Some(open_island), Some("ghostty-approval"), None)),
        );
        approval.summary = "Approval needed".into();
        approval.codex_metadata = Some(CodexSessionMetadata {
            current_tool: Some("exec_command".into()),
            current_command_preview: Some("head -5000 SettingsView.swift".into()),
            ..CodexSessionMetadata::default()
        });
        let sessions = vec![
            ghostty_session(
                "019d540b-0985-7913-9ad1-0e87f12c918f",
                now - 30_000,
                Running,
                "8B3E80D7-26C5-457E-A390-2F0B8B584EF2",
                "codex ~/p/open-island",
                open_island,
                "open-island",
            ),
            ghostty_session(
                "019d52de-0a11-7053-adf2-76f106393e42",
                old,
                Completed,
                "448D7E28-24FB-46F1-9504-C252F97926C1",
                "codex ~/p/open-island",
                open_island,
                "open-island",
            ),
            ghostty_session(
                "019d52dd-8e5a-7602-b618-3f4ec447ac72",
                old,
                Completed,
                "1FF8D5F5-7C34-4CC7-BF93-4F67DA197E5D",
                "codex ~/p/open-island",
                open_island,
                "open-island",
            ),
            ghostty_session(
                "019d52ee-55b3-7712-9c3b-b2d9c038e04d",
                old,
                Completed,
                "BAA8EBC8-DC99-4720-9F14-A6BAF55DFC62",
                "codex ~/p/open-island",
                open_island,
                "open-island",
            ),
            ghostty_session(
                "019d51f5-0234-7ec3-9494-8b0e4d1b670e",
                old,
                Completed,
                "DD5A5488-E789-4326-BA5C-6A0BDFB0A51F",
                "codex ~/p/vibe-island",
                "/Users/wangruobing/personal/vibe-island",
                "vibe-island",
            ),
            approval,
        ];

        let updates = states(
            &sessions,
            ghostty_available(vec![
                gsnap("8B3E80D7-26C5-457E-A390-2F0B8B584EF2", open_island, "codex ~/p/open-island"),
                gsnap("448D7E28-24FB-46F1-9504-C252F97926C1", open_island, "codex ~/p/open-island"),
                gsnap("1FF8D5F5-7C34-4CC7-BF93-4F67DA197E5D", open_island, "~/p/open-island"),
                gsnap("BAA8EBC8-DC99-4720-9F14-A6BAF55DFC62", open_island, "~/p/open-island"),
                gsnap("DD5A5488-E789-4326-BA5C-6A0BDFB0A51F", "/Users/wangruobing/personal/vibe-island", "~/p/vibe-island"),
            ]),
            &[],
            now,
        );

        assert_eq!(updates["019d540b-0985-7913-9ad1-0e87f12c918f"], Attached);
        assert_eq!(updates["019d52de-0a11-7053-adf2-76f106393e42"], Attached);
        assert_eq!(updates["019d52dd-8e5a-7602-b618-3f4ec447ac72"], Detached);
        assert_eq!(updates["019d52ee-55b3-7712-9c3b-b2d9c038e04d"], Detached);
        assert_eq!(updates["019d51f5-0234-7ec3-9494-8b0e4d1b670e"], Detached);
        assert_eq!(updates["session-approval"], Detached);
    }

    #[test]
    fn ghostty_plain_shell_title_does_not_fallback_attach_older_session_by_directory() {
        let now = at(2_000);
        let session = agent(
            "older-shell-session",
            "Codex · open-island",
            AgentTool::Codex,
            Attached,
            Completed,
            now - 18 * 3_600_000,
            Some(jump("Ghostty", "open-island", "codex ~/p/open-island", Some("/tmp/open-island"), None, None)),
        );

        let updates = states(&[session], ghostty_available(vec![gsnap("ghostty-shell", "/tmp/open-island", "~/p/open-island")]), &[], now);

        assert_eq!(updates["older-shell-session"], Detached);
    }

    // ── tests of this port (the parsing of osascript output, Terminal / iTerm matching, the pid pass) ─────────────────────────────

    #[test]
    fn osascript_output_is_split_on_the_record_and_field_separators() {
        let ghostty = "id-1\u{1f}/tmp/a\u{1f}codex a\u{1e}id-2\u{1f}/tmp/b\u{1f}\u{1e}broken\u{1f}only-two\u{1e}\u{1e}";
        assert_eq!(parse_ghostty_snapshots(ghostty), vec![gsnap("id-1", "/tmp/a", "codex a"), gsnap("id-2", "/tmp/b", "")]);
        assert_eq!(
            parse_terminal_snapshots("/dev/ttys001\u{1f}codex x\u{1e}/dev/ttys002\u{1f}"),
            vec![
                TerminalTabSnapshot { tty: "/dev/ttys001".into(), custom_title: "codex x".into() },
                TerminalTabSnapshot { tty: "/dev/ttys002".into(), custom_title: String::new() },
            ]
        );
        assert_eq!(
            parse_iterm_snapshots("s1\u{1f}/dev/ttys003\u{1f}vim"),
            vec![ITermSessionSnapshot { session_id: "s1".into(), tty: "/dev/ttys003".into(), title: "vim".into() }]
        );
        assert!(parse_ghostty_snapshots("").is_empty());
    }

    #[test]
    fn the_scripts_name_their_app_and_keep_the_separators() {
        assert!(ghostty_script().contains("tell application \"Ghostty\""));
        assert!(terminal_script().contains("tell application \"Terminal\""));
        assert!(iterm_script().contains("tell application \"iTerm\""));
        for script in [ghostty_script(), terminal_script(), iterm_script()] {
            assert!(script.contains("ASCII character 31") && script.contains("ASCII character 30"));
            assert!(script.ends_with("end tell"));
        }
    }

    #[test]
    fn terminal_app_tab_matches_by_tty_and_corrects_the_jump_target() {
        let now = at(1_000);
        let mut session = terminal_session("session-1", now - 30_000, Running, "/dev/ttys001", None);
        session.jump_target.as_mut().unwrap().terminal_app = "Unknown".into();
        let snapshot = TerminalTabSnapshot { tty: "/dev/ttys001".into(), custom_title: "codex renamed".into() };

        let r = session_resolutions_with(
            &[session],
            &no_ghostty(),
            &SnapshotAvailability::Available { snapshots: vec![snapshot], app_is_running: true },
            &SnapshotAvailability::none_running(),
            &[],
            true,
            now,
        );

        assert_eq!(r["session-1"].attachment_state, Attached);
        let corrected = r["session-1"].corrected_jump_target.as_ref().unwrap();
        assert_eq!(corrected.terminal_app, "Terminal");
        assert_eq!(corrected.pane_title, "codex renamed");
    }

    #[test]
    fn iterm_session_matches_by_id_then_tty_then_title() {
        let now = at(1_000);
        let mut session = terminal_session("session-1", now - 30_000, Running, "/dev/ttys009", None);
        session.jump_target.as_mut().unwrap().terminal_app = "iTerm".into();
        session.jump_target.as_mut().unwrap().terminal_session_id = Some("iterm-1".into());
        let snapshot = ITermSessionSnapshot { session_id: "iterm-1".into(), tty: "/dev/ttys004".into(), title: "codex".into() };

        let r = session_resolutions_with(
            &[session],
            &no_ghostty(),
            &no_terminal(),
            &SnapshotAvailability::Available { snapshots: vec![snapshot], app_is_running: true },
            &[],
            true,
            now,
        );

        assert_eq!(r["session-1"].attachment_state, Attached);
        let corrected = r["session-1"].corrected_jump_target.as_ref().unwrap();
        assert_eq!(corrected.terminal_tty.as_deref(), Some("/dev/ttys004"));
        assert_eq!(corrected.pane_title, "codex");
    }

    #[test]
    fn an_empty_session_list_reports_authority_from_the_snapshots() {
        let report = session_resolution_report_with(
            &[],
            &SnapshotAvailability::Unavailable { app_is_running: true },
            &no_terminal(),
            &SnapshotAvailability::none_running(),
            &[],
            true,
            0,
        );
        assert!(report.resolutions.is_empty() && !report.is_authoritative);
    }

    #[test]
    fn the_newest_session_keeps_a_shared_tty() {
        let now = at(1_000);
        // the old one stays attached through its process, the new one through the tab: only the newest may keep the tty
        let old = terminal_session("old", now - 60_000, Running, "/dev/ttys001", None);
        let new = terminal_session("new", now - 10_000, Running, "/dev/ttys001", None);
        let snapshot = TerminalTabSnapshot { tty: "/dev/ttys001".into(), custom_title: String::new() };
        let r = session_resolutions_with(
            &[old, new],
            &no_ghostty(),
            &SnapshotAvailability::Available { snapshots: vec![snapshot], app_is_running: true },
            &SnapshotAvailability::none_running(),
            &[proc(AgentTool::Codex, Some("old"), "/tmp/worktree", "/dev/ttys001")],
            true,
            now,
        );
        assert_eq!(r["new"].attachment_state, Attached);
        assert_eq!(r["old"].attachment_state, Stale);
    }

    #[test]
    fn last_path_component_follows_the_url_rules() {
        assert_eq!(last_path_component("/tmp/open-island"), "open-island");
        assert_eq!(last_path_component("/tmp/open-island/"), "open-island");
        assert_eq!(last_path_component(r"C:\Users\me\proj"), "proj");
        assert_eq!(last_path_component("/"), "/");
        assert_eq!(last_path_component(""), "");
    }

    fn tree() -> ProcessTree {
        // explorer(10) -> WindowsTerminal(20) -> pwsh(30) -> node(40); orphan node(50) with a dead parent; svchost(60) -> node(70)
        ProcessTree::from_entries([
            (4, 0, "system".to_string()),
            (10, 4, "explorer".to_string()),
            (20, 10, "windowsterminal".to_string()),
            (30, 20, "pwsh".to_string()),
            (40, 30, "node".to_string()),
            (50, 999, "node".to_string()),
            (60, 4, "svchost".to_string()),
            (70, 60, "node".to_string()),
        ])
    }

    #[test]
    fn ancestry_finds_the_hosting_terminal_of_an_agent() {
        let t = tree();
        assert_eq!(t.ancestors(40), vec![30, 20, 10, 4]);
        assert_eq!(t.hosting_terminal(40), Some(20));
        assert_eq!(t.hosting_terminal(50), None);
        assert_eq!(t.hosting_terminal(70), None);
        assert!(t.is_alive(40) && !t.is_alive(999));
    }

    #[test]
    fn ancestry_survives_a_looping_table() {
        let t = ProcessTree::from_entries([(1, 2, "a".to_string()), (2, 1, "b".to_string())]);
        assert_eq!(t.ancestors(1), vec![2]);
    }

    #[test]
    fn host_stems_cover_terminals_editors_and_jetbrains() {
        for stem in ["windowsterminal", "wezterm-gui", "code", "cursor", "windsurf", "idea64", "pycharm64", "conemu64", "alacritty", "mintty", "conhost"] {
            assert!(is_terminal_host_stem(stem), "{stem}");
        }
        for stem in ["explorer", "pwsh", "node", "svchost", "chrome"] {
            assert!(!is_terminal_host_stem(stem), "{stem}");
        }
    }

    #[test]
    fn a_live_agent_under_a_live_terminal_is_attached_by_ancestry() {
        let now = at(1_000);
        let old = now - 3_600_000;
        let under_terminal = agent("a", "Codex · app", AgentTool::Codex, Stale, Completed, old, Some(jump("Windows Terminal", "app", "codex", Some("C:/app"), None, None)));
        let orphan = agent("b", "Codex · app", AgentTool::Codex, Stale, Completed, old, Some(jump("Windows Terminal", "app", "codex", Some("C:/app2"), None, None)));
        let dead = agent("c", "Codex · app", AgentTool::Codex, Stale, Completed, old, Some(jump("Windows Terminal", "app", "codex", Some("C:/app3"), None, None)));
        let by_scan = agent("d", "Codex · app", AgentTool::Codex, Stale, Completed, old, Some(jump("Windows Terminal", "app", "codex", Some("C:/app4"), None, None)));
        let sessions = vec![under_terminal, orphan, dead, by_scan];
        let mut scanned = ProcessSnapshot::new(AgentTool::Codex, Some("d"), Some("C:/app4"), None);
        scanned.pid = Some(40);
        let pids = HashMap::from([("a".to_string(), 40u32), ("b".to_string(), 50), ("c".to_string(), 12345)]);

        let mut report = session_resolution_report_with(
            &sessions,
            &SnapshotAvailability::Unavailable { app_is_running: false },
            &SnapshotAvailability::Unavailable { app_is_running: false },
            &SnapshotAvailability::Unavailable { app_is_running: false },
            &[],
            true,
            now,
        );
        assert!(!report.is_authoritative);
        assert_eq!(report.resolutions["a"].attachment_state, Detached);
        attach_by_process_ancestry(&mut report.resolutions, &sessions, std::slice::from_ref(&scanned), &pids, &tree());

        assert_eq!(report.resolutions["a"].attachment_state, Attached);
        assert_eq!(report.resolutions["b"].attachment_state, Detached);
        assert_eq!(report.resolutions["c"].attachment_state, Detached);
        // the active process scan already attached "d" only through the pass when its pid is known
        assert_eq!(report.resolutions["d"].attachment_state, Attached);
    }

    #[cfg(windows)]
    #[test]
    fn the_live_process_table_lists_this_process() {
        let tree = capture_process_tree().expect("the process table is readable");
        assert!(tree.is_alive(std::process::id()));
        assert!(tree.stem_of(std::process::id()).is_some());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn off_macos_the_tab_snapshots_are_unavailable() {
        assert!(!ghostty_snapshot_availability().has_explicit_snapshot_data());
        assert!(!terminal_snapshot_availability().is_authoritative());
        assert!(!iterm_snapshot_availability().app_is_running());
    }
}
