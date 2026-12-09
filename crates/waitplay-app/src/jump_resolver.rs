// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Resolves precise jump targets for sessions by asking the terminals what they have open. Port of
//! `TerminalJumpTargetResolver.swift`: Ghostty and Terminal.app through AppleScript, WezTerm / Kaku through `wezterm cli list`, tmux
//! through `list-panes -a`. It is responsible ONLY for jump-target precision: it never affects session visibility or attachment
//! state (`terminal_probe` does that).
//!
//! The matching and correcting functions are pure over snapshot values and the fetchers sit behind [`SnapshotSource`], so the
//! tests drive the whole resolver with canned snapshots; [`LiveSnapshots`] is the one that asks the system.
//!
//! Vibe Play additions, all additive and run after Open Island's passes (never over a session they already corrected):
//! * Warp: a session hosted by Warp that has no pane uuid yet gets it from Warp's SQLite (the Open Island hook resolves it at hook
//!   time; Vibe Play's hooks cannot, so the monitor does it), by the agent's process chain first and by cwd second;
//! * Windows: there is no AppleScript, so a session whose terminal / editor (Windows Terminal, the VS Code family, JetBrains, Zed)
//!   is only known from its process gets a jump target filled from the matching process snapshot (working directory, workspace
//!   name, terminal app, tmux details);
//! * WezTerm's cwd URLs of Windows (`file:///C:/...`) are turned into drive paths, and tmux runs inside WSL when it is not native.

#![allow(dead_code)] // each platform uses its own half of this module; the tests use all of it

use crate::tmux_pane::{which, TmuxPaneResolver};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use waitplay_core::process_monitoring::{normalized_path_for_matching, supported_terminal_app, ProcessSnapshot};
use waitplay_core::session_state::{AgentSession, JumpTarget, ID_SESSION, ID_TMUX, ID_TTY};
use waitplay_core::subprocess;

/// `GhosttyTerminalSnapshot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhosttyTerminalSnapshot {
    pub session_id: String,
    pub working_directory: String,
    pub title: String,
}

/// `TerminalTabSnapshot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalTabSnapshot {
    pub tty: String,
    pub custom_title: String,
}

/// `WeztermFamilySnapshot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeztermFamilySnapshot {
    pub pane_id: i64,
    pub working_directory: String,
    pub title: String,
    pub tty_name: Option<String>,
}

/// `TmuxPaneSnapshot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TmuxPaneSnapshot {
    pub pane_id: String,
    pub tty: String,
    pub title: String,
}

/// How long an AppleScript probe or a CLI listing may take.
const APPLE_SCRIPT_TIMEOUT: Duration = Duration::from_secs(3);
const FIELD_SEPARATOR: char = '\u{1F}';
const RECORD_SEPARATOR: char = '\u{1E}';
/// A printable multi-char separator: tmux converts control characters (0x09, 0x1F, etc.) to printable equivalents.
const TMUX_SEPARATOR: &str = "<|>";

// ── where the snapshots come from

/// The fetchers of the resolver. Each returns `None` when the terminal could not be asked (not installed, not running its CLI,
/// failed, timed out) and an empty list when it was asked and has nothing open.
pub trait SnapshotSource {
    fn fetch_tmux_snapshots(&self) -> Option<Vec<TmuxPaneSnapshot>>;
    fn fetch_ghostty_snapshots(&self) -> Option<Vec<GhosttyTerminalSnapshot>>;
    /// `resolveWeztermFamilyCLIPath` + `fetchWeztermFamilySnapshots` for `"kaku"` or `"wezterm"`.
    fn fetch_wezterm_family_snapshots(&self, terminal_name: &str) -> Option<Vec<WeztermFamilySnapshot>>;
    fn fetch_terminal_snapshots(&self) -> Option<Vec<TerminalTabSnapshot>>;
    /// The Warp pane uuid for the agent running in `cwd`; `agent_pid` is the pid whose ancestors are searched for the pane's shell.
    fn warp_pane_uuid(&self, cwd: &str, agent_pid: Option<u32>) -> Option<String>;
    /// Whether the process-snapshot pass (Windows) runs.
    fn fills_targets_from_processes(&self) -> bool {
        cfg!(windows)
    }
}

/// The fetchers that ask the system.
pub struct LiveSnapshots;

impl SnapshotSource for LiveSnapshots {
    fn fetch_tmux_snapshots(&self) -> Option<Vec<TmuxPaneSnapshot>> {
        fetch_tmux_snapshots()
    }
    fn fetch_ghostty_snapshots(&self) -> Option<Vec<GhosttyTerminalSnapshot>> {
        fetch_ghostty_snapshots()
    }
    fn fetch_wezterm_family_snapshots(&self, terminal_name: &str) -> Option<Vec<WeztermFamilySnapshot>> {
        let bundle_id = if terminal_name == "kaku" { "fun.tw93.kaku" } else { "com.github.wez.wezterm" };
        let cli_path = resolve_wezterm_family_cli_path(bundle_id)?;
        fetch_wezterm_family_snapshots(&cli_path, bundle_id)
    }
    fn fetch_terminal_snapshots(&self) -> Option<Vec<TerminalTabSnapshot>> {
        fetch_terminal_snapshots()
    }
    fn warp_pane_uuid(&self, cwd: &str, agent_pid: Option<u32>) -> Option<String> {
        crate::warp_sqlite::default_warp_pane_resolver(cwd, agent_pid)
    }
}

// ── public API

/// Resolve jump target updates for the given sessions. Returns a map of session ID -> corrected `JumpTarget` for sessions whose
/// targets changed.
pub fn resolve_jump_targets(sessions: &[AgentSession], active: &[ProcessSnapshot]) -> HashMap<String, JumpTarget> {
    resolve_jump_targets_with(&LiveSnapshots, sessions, active)
}

/// `resolveJumpTargets(for:activeProcesses:)` over the given fetchers.
pub fn resolve_jump_targets_with(source: &dyn SnapshotSource, sessions: &[AgentSession], active_processes: &[ProcessSnapshot]) -> HashMap<String, JumpTarget> {
    if sessions.is_empty() {
        return HashMap::new();
    }

    let name_of = |s: &AgentSession| normalized_terminal_name(s.jump_target.as_ref().map(|j| j.terminal_app.as_str()));
    let ghostty_sessions: Vec<&AgentSession> = sessions.iter().filter(|s| name_of(s).as_deref() == Some("ghostty")).collect();
    let terminal_sessions: Vec<&AgentSession> = sessions.iter().filter(|s| name_of(s).as_deref() == Some("terminal")).collect();
    let wezterm_family_sessions: Vec<&AgentSession> = sessions.iter().filter(|s| matches!(name_of(s).as_deref(), Some("kaku") | Some("wezterm"))).collect();
    // Tmux candidates: sessions that already have a tmux_target, OR sessions whose terminal_tty maps to a tmux pane (e.g. OpenCode
    // sessions created by BridgeServer without tmux info). We discover the mapping below.
    let tmux_sessions: Vec<&AgentSession> = sessions.iter().filter(|s| s.jump_target.as_ref().is_some_and(|j| j.tmux_target.is_some() || j.terminal_tty.is_some())).collect();

    let mut jump_target_updates: HashMap<String, JumpTarget> = HashMap::new();
    let find = |id: &str| sessions.iter().find(|s| s.id == id);

    // Tmux: match sessions and resolve their tmux pane info. Also discovers tmux targets for sessions that only have a TTY.
    if !tmux_sessions.is_empty() {
        if let Some(snapshots) = source.fetch_tmux_snapshots() {
            for (session_id, snapshot) in match_tmux_snapshots(&snapshots, &tmux_sessions) {
                if let Some(corrected) = find(&session_id).and_then(|s| corrected_tmux_jump_target(s, &snapshot)) {
                    jump_target_updates.insert(session_id, corrected);
                }
            }
        }
    }

    // Ghostty: match sessions to AppleScript snapshots.
    if !ghostty_sessions.is_empty() || sessions.iter().any(needs_ghostty_probe) {
        if let Some(snapshots) = source.fetch_ghostty_snapshots() {
            let all_ghostty_candidates: Vec<&AgentSession> = sessions.iter().filter(|s| name_of(s).as_deref() == Some("ghostty") || s.jump_target.is_none()).collect();
            for (session_id, snapshot) in match_ghostty_snapshots(&snapshots, &all_ghostty_candidates, active_processes) {
                if let Some(corrected) = find(&session_id).and_then(|s| corrected_ghostty_jump_target(s, &snapshot)) {
                    jump_target_updates.insert(session_id, corrected);
                }
            }
        }
    }

    // WezTerm-family (Kaku / WezTerm): match sessions to CLI snapshots. One listing per terminal serves all its sessions.
    if !wezterm_family_sessions.is_empty() {
        let mut listings: HashMap<String, Option<Vec<WeztermFamilySnapshot>>> = HashMap::new();
        for session in &wezterm_family_sessions {
            let terminal_name = name_of(session).unwrap_or_default();
            let snapshots = listings.entry(terminal_name.clone()).or_insert_with(|| source.fetch_wezterm_family_snapshots(&terminal_name));
            let Some(snapshots) = snapshots else { continue };
            for (session_id, snapshot) in match_wezterm_family_snapshots(snapshots, &[*session]) {
                if let Some(corrected) = corrected_wezterm_family_jump_target(session, &snapshot, &terminal_name) {
                    jump_target_updates.insert(session_id, corrected);
                }
            }
        }
    }

    // Terminal.app: match sessions to AppleScript snapshots.
    if !terminal_sessions.is_empty() {
        if let Some(snapshots) = source.fetch_terminal_snapshots() {
            for (session_id, snapshot) in match_terminal_snapshots(&snapshots, &terminal_sessions) {
                if let Some(corrected) = find(&session_id).and_then(|s| corrected_terminal_jump_target(s, &snapshot)) {
                    jump_target_updates.insert(session_id, corrected);
                }
            }
        }
    }

    // Vibe Play: Warp pane uuids and (Windows) targets filled from the process snapshots. Sessions corrected above are left alone.
    let wants_warp = |s: &&AgentSession| s.jump_target.as_ref().is_some_and(|j| normalized_terminal_name(Some(&j.terminal_app)).as_deref() == Some("warp") && non_empty_value(j.warp_pane_uuid.as_deref()).is_none());
    let warp_sessions: Vec<&AgentSession> = sessions.iter().filter(wants_warp).filter(|s| !jump_target_updates.contains_key(&s.id)).collect();
    let fill_from_processes = source.fills_targets_from_processes();
    if !warp_sessions.is_empty() || fill_from_processes {
        let processes = process_for_session(sessions, active_processes);
        for session in &warp_sessions {
            let Some(cwd) = session.jump_target.as_ref().and_then(|j| non_empty_value(j.working_directory.as_deref())) else { continue };
            let pid = processes.get(&session.id).and_then(|p| p.pid);
            if let Some(corrected) = source.warp_pane_uuid(&cwd, pid).and_then(|uuid| corrected_warp_jump_target(session, &uuid)) {
                jump_target_updates.insert(session.id.clone(), corrected);
            }
        }
        if fill_from_processes {
            for session in sessions {
                if jump_target_updates.contains_key(&session.id) {
                    continue;
                }
                if let Some(corrected) = processes.get(&session.id).and_then(|p| corrected_process_jump_target(session, p)) {
                    jump_target_updates.insert(session.id.clone(), corrected);
                }
            }
        }
    }

    jump_target_updates
}

// ── Ghostty matching

pub(crate) fn match_ghostty_snapshots(snapshots: &[GhosttyTerminalSnapshot], sessions: &[&AgentSession], _active_processes: &[ProcessSnapshot]) -> HashMap<String, GhosttyTerminalSnapshot> {
    let mut assignments: HashMap<String, GhosttyTerminalSnapshot> = HashMap::new();
    let mut claimed_session_ids: HashSet<String> = HashSet::new();
    let mut claimed_snapshot_ids: HashSet<String> = HashSet::new();

    // Pass 1: exact session ID match via terminal session ID.
    for snapshot in snapshots {
        if claimed_snapshot_ids.contains(&snapshot.session_id) {
            continue;
        }
        let found = sessions.iter().find(|s| !claimed_session_ids.contains(&s.id) && non_empty_value(s.jump_target.as_ref().and_then(|j| j.terminal_session_id.as_deref())).as_deref() == Some(snapshot.session_id.as_str()));
        if let Some(session) = found {
            claimed_session_ids.insert(session.id.clone());
            claimed_snapshot_ids.insert(snapshot.session_id.clone());
            assignments.insert(session.id.clone(), snapshot.clone());
        }
    }

    // Pass 2: working directory match.
    for snapshot in snapshots {
        if claimed_snapshot_ids.contains(&snapshot.session_id) {
            continue;
        }
        let snapshot_cwd = normalized_path_for_matching(Some(&snapshot.working_directory));
        let found = sessions.iter().find(|s| !claimed_session_ids.contains(&s.id) && snapshot_cwd.is_some() && normalized_path_for_matching(s.jump_target.as_ref().and_then(|j| j.working_directory.as_deref())) == snapshot_cwd);
        if let Some(session) = found {
            claimed_session_ids.insert(session.id.clone());
            claimed_snapshot_ids.insert(snapshot.session_id.clone());
            assignments.insert(session.id.clone(), snapshot.clone());
        }
    }

    // Pass 3: pane title match.
    for snapshot in snapshots {
        if claimed_snapshot_ids.contains(&snapshot.session_id) {
            continue;
        }
        let found = sessions.iter().find(|s| !claimed_session_ids.contains(&s.id) && non_empty_value(s.jump_target.as_ref().map(|j| j.pane_title.as_str())).is_some_and(|t| snapshot.title.contains(&t)));
        if let Some(session) = found {
            claimed_session_ids.insert(session.id.clone());
            claimed_snapshot_ids.insert(snapshot.session_id.clone());
            assignments.insert(session.id.clone(), snapshot.clone());
        }
    }

    assignments
}

pub(crate) fn corrected_ghostty_jump_target(session: &AgentSession, snapshot: &GhosttyTerminalSnapshot) -> Option<JumpTarget> {
    let had_existing_jump_target = session.jump_target.is_some();
    let mut jump_target = session.jump_target.clone().unwrap_or_else(|| JumpTarget {
        terminal_app: "Ghostty".into(),
        workspace_name: last_path_component(&snapshot.working_directory),
        pane_title: snapshot.title.clone(),
        working_directory: Some(snapshot.working_directory.clone()),
        terminal_session_id: Some(snapshot.session_id.clone()),
        ..JumpTarget::default()
    });

    let mut changed = !had_existing_jump_target;

    if normalized_terminal_name(Some(&jump_target.terminal_app)).as_deref() != Some("ghostty") {
        jump_target.terminal_app = "Ghostty".into();
        changed = true;
    }

    if non_empty_value(jump_target.terminal_session_id.as_deref()).as_deref() != Some(snapshot.session_id.as_str()) {
        jump_target.terminal_session_id = Some(snapshot.session_id.clone());
        changed = true;
    }

    if non_empty_value(jump_target.working_directory.as_deref()).as_deref() != Some(snapshot.working_directory.as_str()) {
        jump_target.working_directory = Some(snapshot.working_directory.clone());
        changed = true;
    }

    if let Some(title) = non_empty_value(Some(&snapshot.title)) {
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

    // no pass of Ghostty's matching finds an id exactly: the working directory and the pane title are all it has (the id that was
    // recorded already, pass 1, did not change)
    mark_ids(&mut jump_target, session.jump_target.as_ref(), false, &[]);
    changed.then_some(jump_target)
}

// ── Tmux matching

pub(crate) fn match_tmux_snapshots(snapshots: &[TmuxPaneSnapshot], sessions: &[&AgentSession]) -> HashMap<String, TmuxPaneSnapshot> {
    let mut assignments: HashMap<String, TmuxPaneSnapshot> = HashMap::new();

    for snapshot in snapshots {
        // TTY match
        let found = sessions.iter().find(|s| !assignments.contains_key(&s.id) && non_empty_value(s.jump_target.as_ref().and_then(|j| j.terminal_tty.as_deref())).as_deref() == Some(snapshot.tty.as_str()));
        if let Some(session) = found {
            assignments.insert(session.id.clone(), snapshot.clone());
            continue;
        }

        // Pane ID match (tmux_target)
        let found = sessions.iter().find(|s| !assignments.contains_key(&s.id) && non_empty_value(s.jump_target.as_ref().and_then(|j| j.tmux_target.as_deref())).as_deref() == Some(snapshot.pane_id.as_str()));
        if let Some(session) = found {
            assignments.insert(session.id.clone(), snapshot.clone());
            continue;
        }

        // Title match
        let found = sessions.iter().find(|s| !assignments.contains_key(&s.id) && non_empty_value(s.jump_target.as_ref().map(|j| j.pane_title.as_str())).is_some_and(|t| snapshot.title.contains(&t)));
        if let Some(session) = found {
            assignments.insert(session.id.clone(), snapshot.clone());
        }
    }

    assignments
}

pub(crate) fn corrected_tmux_jump_target(session: &AgentSession, snapshot: &TmuxPaneSnapshot) -> Option<JumpTarget> {
    let mut jump_target = session.jump_target.clone()?;
    let mut changed = false;

    if non_empty_value(jump_target.terminal_tty.as_deref()).as_deref() != Some(snapshot.tty.as_str()) {
        jump_target.terminal_tty = Some(snapshot.tty.clone());
        changed = true;
    }

    if non_empty_value(jump_target.tmux_target.as_deref()).as_deref() != Some(snapshot.pane_id.as_str()) {
        jump_target.tmux_target = Some(snapshot.pane_id.clone());
        changed = true;
    }

    if let Some(title) = non_empty_value(Some(&snapshot.title)) {
        if title != jump_target.pane_title {
            jump_target.pane_title = title;
            changed = true;
        }
    }

    // exact only when the same terminal device or the same pane id matched; a pane found by its title is a guess
    let exact = session.jump_target.as_ref().is_some_and(|p| p.has_exact(ID_TTY, &snapshot.tty) || p.has_exact(ID_TMUX, &snapshot.pane_id));
    mark_ids(&mut jump_target, session.jump_target.as_ref(), exact, &[ID_TTY, ID_TMUX]);
    changed.then_some(jump_target)
}

// ── Tmux fetching

/// `list-panes -a` output -> snapshots: `session:window.pane<|>pane_tty<|>pane_title` per line.
pub(crate) fn parse_tmux_snapshots(output: &str) -> Vec<TmuxPaneSnapshot> {
    output
        .split('\n')
        .filter(|l| !l.is_empty())
        .filter_map(|line| {
            let parts: Vec<&str> = line.split(TMUX_SEPARATOR).collect();
            if parts.len() != 3 {
                return None;
            }
            Some(TmuxPaneSnapshot { pane_id: parts[0].to_string(), tty: parts[1].to_string(), title: parts[2].to_string() })
        })
        .collect()
}

fn fetch_tmux_snapshots() -> Option<Vec<TmuxPaneSnapshot>> {
    let resolver = resolve_tmux()?;

    // Use the session:window.pane target format so the jump service can extract the session name for switch-client and
    // session:window for select-window. Also fetch pane_tty for TTY matching.
    let format = format!("#{{session_name}}:#{{window_index}}.#{{pane_index}}{TMUX_SEPARATOR}#{{pane_tty}}{TMUX_SEPARATOR}#{{pane_title}}");
    let output = resolver.run_within(&["list-panes", "-a", "-F", &format], APPLE_SCRIPT_TIMEOUT)?;
    Some(parse_tmux_snapshots(&output))
}

/// `resolveTmuxPath`: the usual install locations, then `which tmux`; on Windows a native tmux or tmux inside WSL.
fn resolve_tmux() -> Option<TmuxPaneResolver> {
    if let Some(resolver) = TmuxPaneResolver::new(None, None) {
        return Some(resolver);
    }
    // Fallback to 'which'
    TmuxPaneResolver::new(Some(&which("tmux")?), None)
}

// ── Terminal.app matching

pub(crate) fn match_terminal_snapshots(snapshots: &[TerminalTabSnapshot], sessions: &[&AgentSession]) -> HashMap<String, TerminalTabSnapshot> {
    let mut assignments: HashMap<String, TerminalTabSnapshot> = HashMap::new();

    for snapshot in snapshots {
        // TTY match.
        let found = sessions.iter().find(|s| !assignments.contains_key(&s.id) && non_empty_value(s.jump_target.as_ref().and_then(|j| j.terminal_tty.as_deref())).as_deref() == Some(snapshot.tty.as_str()));
        if let Some(session) = found {
            assignments.insert(session.id.clone(), snapshot.clone());
            continue;
        }

        // Pane title match.
        let found = sessions.iter().find(|s| !assignments.contains_key(&s.id) && non_empty_value(s.jump_target.as_ref().map(|j| j.pane_title.as_str())).is_some_and(|t| snapshot.custom_title.contains(&t)));
        if let Some(session) = found {
            assignments.insert(session.id.clone(), snapshot.clone());
        }
    }

    assignments
}

pub(crate) fn corrected_terminal_jump_target(session: &AgentSession, snapshot: &TerminalTabSnapshot) -> Option<JumpTarget> {
    let mut jump_target = session.jump_target.clone()?;
    let mut changed = false;

    if normalized_terminal_name(Some(&jump_target.terminal_app)).as_deref() != Some("terminal") {
        jump_target.terminal_app = "Terminal".into();
        changed = true;
    }

    if non_empty_value(jump_target.terminal_tty.as_deref()).as_deref() != Some(snapshot.tty.as_str()) {
        jump_target.terminal_tty = Some(snapshot.tty.clone());
        changed = true;
    }

    if let Some(title) = non_empty_value(Some(&snapshot.custom_title)) {
        if title != jump_target.pane_title {
            jump_target.pane_title = title;
            changed = true;
        }
    }

    let exact = session.jump_target.as_ref().is_some_and(|p| p.has_exact(ID_TTY, &snapshot.tty));
    mark_ids(&mut jump_target, session.jump_target.as_ref(), exact, &[ID_TTY]);
    changed.then_some(jump_target)
}

// ── WezTerm-family matching

pub(crate) fn match_wezterm_family_snapshots(snapshots: &[WeztermFamilySnapshot], sessions: &[&AgentSession]) -> HashMap<String, WeztermFamilySnapshot> {
    let mut assignments: HashMap<String, WeztermFamilySnapshot> = HashMap::new();
    let pane_claimed = |assignments: &HashMap<String, WeztermFamilySnapshot>, snapshot: &WeztermFamilySnapshot| assignments.values().any(|a| a.pane_id == snapshot.pane_id);

    // Pass 1: pane ID match via terminal_session_id.
    for snapshot in snapshots {
        let found = sessions.iter().find(|s| !assignments.contains_key(&s.id) && non_empty_value(s.jump_target.as_ref().and_then(|j| j.terminal_session_id.as_deref())).as_deref() == Some(snapshot.pane_id.to_string().as_str()));
        if let Some(session) = found {
            assignments.insert(session.id.clone(), snapshot.clone());
        }
    }

    // Pass 2: TTY match.
    for snapshot in snapshots {
        if pane_claimed(&assignments, snapshot) {
            continue;
        }
        let Some(snapshot_tty) = non_empty_value(snapshot.tty_name.as_deref()) else { continue };
        let found = sessions.iter().find(|s| !assignments.contains_key(&s.id) && non_empty_value(s.jump_target.as_ref().and_then(|j| j.terminal_tty.as_deref())).as_deref() == Some(snapshot_tty.as_str()));
        if let Some(session) = found {
            assignments.insert(session.id.clone(), snapshot.clone());
        }
    }

    // Pass 3: working directory match.
    for snapshot in snapshots {
        if pane_claimed(&assignments, snapshot) {
            continue;
        }
        let snapshot_cwd = normalized_path_for_matching(Some(&wezterm_family_normalize_cwd(&snapshot.working_directory)));
        let found = sessions.iter().find(|s| !assignments.contains_key(&s.id) && snapshot_cwd.is_some() && normalized_path_for_matching(s.jump_target.as_ref().and_then(|j| j.working_directory.as_deref())) == snapshot_cwd);
        if let Some(session) = found {
            assignments.insert(session.id.clone(), snapshot.clone());
        }
    }

    // Pass 4: title match.
    for snapshot in snapshots {
        if pane_claimed(&assignments, snapshot) {
            continue;
        }
        let found = sessions.iter().find(|s| !assignments.contains_key(&s.id) && non_empty_value(s.jump_target.as_ref().map(|j| j.pane_title.as_str())).is_some_and(|t| snapshot.title.contains(&t)));
        if let Some(session) = found {
            assignments.insert(session.id.clone(), snapshot.clone());
        }
    }

    assignments
}

pub(crate) fn corrected_wezterm_family_jump_target(session: &AgentSession, snapshot: &WeztermFamilySnapshot, terminal_name: &str) -> Option<JumpTarget> {
    let display_name = if terminal_name == "kaku" { "Kaku" } else { "WezTerm" };
    let cwd = wezterm_family_normalize_cwd(&snapshot.working_directory);
    let pane_id = snapshot.pane_id.to_string();
    let had_existing_jump_target = session.jump_target.is_some();
    let mut jump_target = session.jump_target.clone().unwrap_or_else(|| JumpTarget {
        terminal_app: display_name.into(),
        workspace_name: last_path_component(&cwd),
        pane_title: snapshot.title.clone(),
        working_directory: Some(cwd.clone()),
        terminal_session_id: Some(pane_id.clone()),
        ..JumpTarget::default()
    });

    let mut changed = !had_existing_jump_target;

    if normalized_terminal_name(Some(&jump_target.terminal_app)).as_deref() != Some(terminal_name) {
        jump_target.terminal_app = display_name.into();
        changed = true;
    }

    if non_empty_value(jump_target.terminal_session_id.as_deref()).as_deref() != Some(pane_id.as_str()) {
        jump_target.terminal_session_id = Some(pane_id);
        changed = true;
    }

    if non_empty_value(jump_target.working_directory.as_deref()).as_deref() != Some(cwd.as_str()) {
        jump_target.working_directory = Some(cwd.clone());
        changed = true;
    }

    if let Some(title) = non_empty_value(Some(&snapshot.title)) {
        if title != jump_target.pane_title {
            jump_target.pane_title = title;
            changed = true;
        }
    }

    if let Some(tty) = non_empty_value(snapshot.tty_name.as_deref()) {
        if Some(tty.as_str()) != jump_target.terminal_tty.as_deref() {
            jump_target.terminal_tty = Some(tty);
            changed = true;
        }
    }

    let workspace_name = last_path_component(&cwd);
    if !workspace_name.is_empty() && workspace_name != jump_target.workspace_name {
        jump_target.workspace_name = workspace_name;
        changed = true;
    }

    // exact when the pane id or the terminal device of the session is the pane's; a pane found by working directory or title is a guess
    let exact = session.jump_target.as_ref().is_some_and(|p| p.has_exact(ID_SESSION, &snapshot.pane_id.to_string()) || snapshot.tty_name.as_deref().is_some_and(|t| p.has_exact(ID_TTY, t.trim())));
    mark_ids(&mut jump_target, session.jump_target.as_ref(), exact, &[ID_SESSION, ID_TTY]);
    changed.then_some(jump_target)
}

// ── WezTerm-family CLI fetching

/// The CLI of the terminal with this bundle identifier: the app bundle's binary (macOS) or the install folder (Windows), else the
/// first one on `PATH`.
fn resolve_wezterm_family_cli_path(bundle_identifier: &str) -> Option<String> {
    let (cli_name, app_name) = match bundle_identifier {
        "fun.tw93.kaku" => ("kaku", "Kaku"),
        "com.github.wez.wezterm" => ("wezterm", "WezTerm"),
        _ => return None,
    };

    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
    let mut bundle_candidates = vec![format!("/Applications/{app_name}.app/Contents/MacOS/{cli_name}"), format!("{home}/Applications/{app_name}.app/Contents/MacOS/{cli_name}")];
    if cfg!(windows) {
        bundle_candidates.clear();
        for root in [std::env::var("ProgramFiles").ok(), std::env::var("LOCALAPPDATA").ok().map(|l| format!("{l}\\Programs"))].into_iter().flatten() {
            bundle_candidates.push(format!("{root}\\{app_name}\\{cli_name}.exe"));
        }
    }
    if let Some(found) = bundle_candidates.into_iter().find(|c| std::path::Path::new(c).is_file()) {
        return Some(found);
    }

    // Fallback to 'which'
    which(cli_name)
}

/// One pane of `wezterm cli list --format json`.
#[derive(Deserialize)]
struct CliPane {
    pane_id: i64,
    title: String,
    cwd: String,
    tty_name: Option<String>,
}

/// `wezterm cli list --format json` output -> snapshots; `None` when it does not decode.
pub(crate) fn parse_wezterm_family_snapshots(json: &str) -> Option<Vec<WeztermFamilySnapshot>> {
    let panes: Vec<CliPane> = serde_json::from_str(json.trim()).ok()?;
    Some(panes.into_iter().map(|p| WeztermFamilySnapshot { pane_id: p.pane_id, working_directory: p.cwd, title: p.title, tty_name: p.tty_name }).collect())
}

fn fetch_wezterm_family_snapshots(cli_path: &str, bundle_identifier: &str) -> Option<Vec<WeztermFamilySnapshot>> {
    if !is_running(bundle_identifier) {
        return Some(Vec::new());
    }
    let outcome = subprocess::run(cli_path, &["cli", "list", "--format", "json"], APPLE_SCRIPT_TIMEOUT)?;
    if !outcome.success() {
        return None;
    }
    parse_wezterm_family_snapshots(&outcome.stdout)
}

// ── AppleScript fetching

const GHOSTTY_SCRIPT: &str = r#"set fieldSeparator to ASCII character 31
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
end tell"#;

const TERMINAL_SCRIPT: &str = r#"set fieldSeparator to ASCII character 31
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
end tell"#;

/// Ghostty's AppleScript output -> snapshots: records split by `\x1e`, three `\x1f`-separated fields (id, cwd, title) each.
pub(crate) fn parse_ghostty_snapshots(output: &str) -> Vec<GhosttyTerminalSnapshot> {
    output
        .split(RECORD_SEPARATOR)
        .filter(|l| !l.is_empty())
        .filter_map(|line| {
            let values: Vec<&str> = line.split(FIELD_SEPARATOR).collect();
            if values.len() != 3 {
                return None;
            }
            Some(GhosttyTerminalSnapshot { session_id: values[0].to_string(), working_directory: values[1].to_string(), title: values[2].to_string() })
        })
        .collect()
}

/// Terminal.app's AppleScript output -> snapshots: records split by `\x1e`, two `\x1f`-separated fields (tty, custom title) each.
pub(crate) fn parse_terminal_snapshots(output: &str) -> Vec<TerminalTabSnapshot> {
    output
        .split(RECORD_SEPARATOR)
        .filter(|l| !l.is_empty())
        .filter_map(|line| {
            let values: Vec<&str> = line.split(FIELD_SEPARATOR).collect();
            if values.len() != 2 {
                return None;
            }
            Some(TerminalTabSnapshot { tty: values[0].to_string(), custom_title: values[1].to_string() })
        })
        .collect()
}

fn fetch_ghostty_snapshots() -> Option<Vec<GhosttyTerminalSnapshot>> {
    if !is_running("com.mitchellh.ghostty") {
        return Some(Vec::new());
    }
    let output = run_apple_script(GHOSTTY_SCRIPT)?;
    Some(parse_ghostty_snapshots(&output))
}

fn fetch_terminal_snapshots() -> Option<Vec<TerminalTabSnapshot>> {
    if !is_running("com.apple.Terminal") {
        return Some(Vec::new());
    }
    let output = run_apple_script(TERMINAL_SCRIPT)?;
    Some(parse_terminal_snapshots(&output))
}

/// `runAppleScript`: `osascript -e <script>` with a deadline; the trimmed output, `None` when it fails or times out. Only macOS has
/// AppleScript.
fn run_apple_script(script: &str) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let outcome = subprocess::run("/usr/bin/osascript", &["-e", script], APPLE_SCRIPT_TIMEOUT)?;
    if !outcome.success() {
        return None;
    }
    Some(outcome.stdout.trim().to_string())
}

/// Strip the `file://` scheme (and host) and percent-encoding from a WezTerm/Kaku cwd URL. A Windows drive URL
/// (`file:///C:/Users/me`) becomes a drive path (`C:/Users/me`).
pub(crate) fn wezterm_family_normalize_cwd(cwd: &str) -> String {
    let Some(rest) = cwd.strip_prefix("file://") else { return cwd.to_string() };
    let path = match rest.find('/') {
        Some(i) => &rest[i..],
        None => "",
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    let decoded = percent_decode(path);
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        return decoded[1..].to_string();
    }
    decoded
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("00");
            out.push(u8::from_str_radix(hex, 16).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ── Vibe Play: Warp

pub(crate) fn corrected_warp_jump_target(session: &AgentSession, pane_uuid: &str) -> Option<JumpTarget> {
    let mut jump_target = session.jump_target.clone()?;
    if non_empty_value(jump_target.warp_pane_uuid.as_deref()).as_deref() == Some(pane_uuid) {
        return None;
    }
    jump_target.warp_pane_uuid = Some(pane_uuid.to_string());
    Some(jump_target)
}

// ── Vibe Play: targets from process snapshots (Windows)

/// The process snapshot of each session: the snapshot that names the session by id, else the only unclaimed snapshot of the same
/// tool in the session's working directory.
pub(crate) fn process_for_session<'a>(sessions: &[AgentSession], active: &'a [ProcessSnapshot]) -> HashMap<String, &'a ProcessSnapshot> {
    let mut result: HashMap<String, &'a ProcessSnapshot> = HashMap::new();
    let mut claimed: HashSet<usize> = HashSet::new();

    for session in sessions {
        let found = active.iter().enumerate().find(|(i, p)| !claimed.contains(i) && p.tool == Some(session.tool) && non_empty_value(p.session_id.as_deref()).as_deref() == Some(session.id.as_str()));
        if let Some((index, process)) = found {
            claimed.insert(index);
            result.insert(session.id.clone(), process);
        }
    }

    for session in sessions {
        if result.contains_key(&session.id) {
            continue;
        }
        let Some(cwd) = normalized_path_for_matching(session.jump_target.as_ref().and_then(|j| j.working_directory.as_deref())) else { continue };
        let candidates: Vec<(usize, &ProcessSnapshot)> = active
            .iter()
            .enumerate()
            .filter(|(i, p)| !claimed.contains(i) && p.tool == Some(session.tool) && non_empty_value(p.session_id.as_deref()).is_none() && normalized_path_for_matching(p.working_directory.as_deref()).as_deref() == Some(cwd.as_str()))
            .collect();
        if let [(index, process)] = candidates[..] {
            claimed.insert(index);
            result.insert(session.id.clone(), process);
        }
    }

    result
}

/// Terminals whose targets have their own pass (AppleScript / CLI listings): the process snapshot never rewrites those.
fn has_own_resolution(terminal_app: &str) -> bool {
    matches!(normalized_terminal_name(Some(terminal_app)).as_deref(), Some("ghostty") | Some("terminal") | Some("kaku") | Some("wezterm"))
}

/// Fills the gaps of a session's jump target from the process the session runs in: the terminal or editor hosting it (Windows
/// Terminal, the VS Code family, JetBrains, Zed), the working directory, the workspace name and the tmux details. Fields the hook
/// already reported are never replaced, except a terminal app that is not a terminal / editor the jump knows.
pub(crate) fn corrected_process_jump_target(session: &AgentSession, process: &ProcessSnapshot) -> Option<JumpTarget> {
    let process_app = supported_terminal_app(process.terminal_app.as_deref());
    if process_app.is_some_and(has_own_resolution) {
        return None;
    }
    let cwd = non_empty_value(process.working_directory.as_deref());
    let had_existing_jump_target = session.jump_target.is_some();
    let mut jump_target = match &session.jump_target {
        Some(existing) => existing.clone(),
        None => {
            let app = process_app?;
            let workspace_name = cwd.as_deref().map(last_path_component).unwrap_or_default();
            JumpTarget { terminal_app: app.to_string(), pane_title: workspace_name.clone(), workspace_name, working_directory: cwd.clone(), ..JumpTarget::default() }
        }
    };
    if has_own_resolution(&jump_target.terminal_app) {
        return None;
    }

    let mut changed = !had_existing_jump_target;

    if had_existing_jump_target && supported_terminal_app(Some(&jump_target.terminal_app)).is_none() {
        if let Some(app) = process_app {
            jump_target.terminal_app = app.to_string();
            changed = true;
        }
    }

    if non_empty_value(jump_target.working_directory.as_deref()).is_none() {
        if let Some(cwd) = &cwd {
            jump_target.working_directory = Some(cwd.clone());
            changed = true;
        }
    }

    if jump_target.workspace_name.trim().is_empty() {
        if let Some(name) = jump_target.working_directory.as_deref().map(last_path_component).filter(|n| !n.is_empty()) {
            jump_target.workspace_name = name;
            changed = true;
        }
    }

    if jump_target.pane_title.trim().is_empty() && !jump_target.workspace_name.trim().is_empty() {
        jump_target.pane_title = jump_target.workspace_name.clone();
        changed = true;
    }

    if non_empty_value(jump_target.tmux_target.as_deref()).is_none() {
        if let Some(target) = non_empty_value(process.tmux_target.as_deref()) {
            jump_target.tmux_target = Some(target);
            if jump_target.tmux_socket_path.is_none() {
                jump_target.tmux_socket_path = non_empty_value(process.tmux_socket_path.as_deref());
            }
            changed = true;
        }
    }

    // the tmux pane of a process found by the session's own id is the session's; one found by folder is a guess
    let exact = process.session_id.as_deref().map(str::trim) == Some(session.id.as_str());
    mark_ids(&mut jump_target, session.jump_target.as_ref(), exact, &[ID_TMUX]);
    changed.then_some(jump_target)
}

// ── Helpers

fn needs_ghostty_probe(session: &AgentSession) -> bool {
    session.jump_target.is_none() && session.is_process_alive
}

fn normalized_terminal_name(value: Option<&str>) -> Option<String> {
    value.map(|v| v.trim().to_lowercase())
}

/// Records how the identifiers of `target` that differ from `previous` were found (see `JumpTarget::guessed_ids`): those in `ids` are
/// exact when `exact`, everything else that changed is a guess. Typing only ever uses what is not a guess.
pub(crate) fn mark_ids(target: &mut JumpTarget, previous: Option<&JumpTarget>, exact: bool, ids: &[&str]) {
    target.note_derived_ids(previous, if exact { ids } else { &[] });
}

fn non_empty_value(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// `URL(fileURLWithPath:).lastPathComponent`: the last folder or file name, trailing separators ignored; `/` for the root.
pub(crate) fn last_path_component(path: &str) -> String {
    let windows_style = path.contains('\\') && (path.as_bytes().get(1) == Some(&b':') || path.starts_with("\\\\"));
    let is_separator = |c: char| c == '/' || (windows_style && c == '\\');
    let trimmed = path.trim_end_matches(is_separator);
    if trimmed.is_empty() {
        return if path.is_empty() { String::new() } else { "/".into() };
    }
    trimmed.rsplit(is_separator).next().unwrap_or("").to_string()
}

#[cfg(target_os = "macos")]
fn is_running(bundle_identifier: &str) -> bool {
    use objc2_app_kit::NSRunningApplication;
    use objc2_foundation::NSString;
    !NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle_identifier)).is_empty()
}

#[cfg(windows)]
fn is_running(bundle_identifier: &str) -> bool {
    let exe = match bundle_identifier {
        "com.github.wez.wezterm" => "wezterm-gui.exe",
        _ => return false,
    };
    crate::tmux_pane::winproc::table().iter().any(|e| e.name.eq_ignore_ascii_case(exe))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn is_running(_bundle_identifier: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use waitplay_core::session_state::{AgentTool, SessionPhase};

    fn session(id: &str, jump_target: Option<JumpTarget>) -> AgentSession {
        let mut s = AgentSession::new(id, id, AgentTool::ClaudeCode, SessionPhase::Running, "", 0);
        s.jump_target = jump_target;
        s
    }

    fn target(app: &str, title: &str, cwd: Option<&str>) -> JumpTarget {
        JumpTarget { terminal_app: app.into(), workspace_name: "ws".into(), pane_title: title.into(), working_directory: cwd.map(str::to_string), ..JumpTarget::default() }
    }

    fn with(mut t: JumpTarget, f: impl FnOnce(&mut JumpTarget)) -> JumpTarget {
        f(&mut t);
        t
    }

    /// A source with canned answers; `None` means "could not be asked".
    #[derive(Default)]
    struct Fake {
        tmux: Option<Vec<TmuxPaneSnapshot>>,
        ghostty: Option<Vec<GhosttyTerminalSnapshot>>,
        wezterm: Option<Vec<WeztermFamilySnapshot>>,
        terminal: Option<Vec<TerminalTabSnapshot>>,
        warp: Option<String>,
        from_processes: bool,
        wezterm_calls: std::cell::Cell<u32>,
        warp_asked: std::cell::RefCell<Vec<(String, Option<u32>)>>,
    }

    impl SnapshotSource for Fake {
        fn fetch_tmux_snapshots(&self) -> Option<Vec<TmuxPaneSnapshot>> {
            self.tmux.clone()
        }
        fn fetch_ghostty_snapshots(&self) -> Option<Vec<GhosttyTerminalSnapshot>> {
            self.ghostty.clone()
        }
        fn fetch_wezterm_family_snapshots(&self, _terminal_name: &str) -> Option<Vec<WeztermFamilySnapshot>> {
            self.wezterm_calls.set(self.wezterm_calls.get() + 1);
            self.wezterm.clone()
        }
        fn fetch_terminal_snapshots(&self) -> Option<Vec<TerminalTabSnapshot>> {
            self.terminal.clone()
        }
        fn warp_pane_uuid(&self, cwd: &str, agent_pid: Option<u32>) -> Option<String> {
            self.warp_asked.borrow_mut().push((cwd.to_string(), agent_pid));
            self.warp.clone()
        }
        fn fills_targets_from_processes(&self) -> bool {
            self.from_processes
        }
    }

    fn ghostty(id: &str, cwd: &str, title: &str) -> GhosttyTerminalSnapshot {
        GhosttyTerminalSnapshot { session_id: id.into(), working_directory: cwd.into(), title: title.into() }
    }

    // ── parsing

    #[test]
    fn ghostty_applescript_output_splits_into_records_and_fields() {
        let output = "T1\u{1F}/Users/u/proj\u{1F}claude: proj\u{1E}T2\u{1F}/tmp\u{1F}zsh\u{1E}broken\u{1F}only-two\u{1E}";
        assert_eq!(parse_ghostty_snapshots(output), vec![ghostty("T1", "/Users/u/proj", "claude: proj"), ghostty("T2", "/tmp", "zsh")]);
        assert!(parse_ghostty_snapshots("").is_empty());
        // an unreadable cwd leaves an empty field: the record still counts
        assert_eq!(parse_ghostty_snapshots("T3\u{1F}\u{1F}title"), vec![ghostty("T3", "", "title")]);
    }

    #[test]
    fn terminal_applescript_output_splits_into_tty_and_title() {
        let output = "/dev/ttys001\u{1F}claude job\u{1E}/dev/ttys002\u{1F}\u{1E}bad";
        assert_eq!(
            parse_terminal_snapshots(output),
            vec![TerminalTabSnapshot { tty: "/dev/ttys001".into(), custom_title: "claude job".into() }, TerminalTabSnapshot { tty: "/dev/ttys002".into(), custom_title: String::new() }]
        );
    }

    #[test]
    fn tmux_listing_splits_on_the_printable_separator() {
        let output = "rust-projects:5.3<|>/dev/ttys004<|>claude\nwork:0.0<|>/dev/pts/2<|>vim <|> notes\nbroken line\n";
        assert_eq!(parse_tmux_snapshots(output), vec![TmuxPaneSnapshot { pane_id: "rust-projects:5.3".into(), tty: "/dev/ttys004".into(), title: "claude".into() }]);
        assert_eq!(parse_tmux_snapshots("a:0.0<|>/dev/pts/1<|>").len(), 1);
    }

    #[test]
    fn wezterm_cli_json_decodes_and_a_bad_pane_fails_the_whole_listing() {
        let json = r#"[{"window_id":0,"tab_id":0,"pane_id":3,"workspace":"default","size":{"rows":24,"cols":80},"title":"claude","cwd":"file:///Users/u/proj","cursor_x":0,"tty_name":"/dev/ttys005"},{"pane_id":4,"title":"zsh","cwd":"file:///tmp","tty_name":null}]"#;
        assert_eq!(
            parse_wezterm_family_snapshots(json),
            Some(vec![
                WeztermFamilySnapshot { pane_id: 3, working_directory: "file:///Users/u/proj".into(), title: "claude".into(), tty_name: Some("/dev/ttys005".into()) },
                WeztermFamilySnapshot { pane_id: 4, working_directory: "file:///tmp".into(), title: "zsh".into(), tty_name: None },
            ])
        );
        assert_eq!(parse_wezterm_family_snapshots(r#"[{"pane_id":"x","title":"t","cwd":"c"}]"#), None);
        assert_eq!(parse_wezterm_family_snapshots("not json"), None);
        assert_eq!(parse_wezterm_family_snapshots("[]"), Some(Vec::new()));
    }

    #[test]
    fn wezterm_cwd_urls_become_paths() {
        assert_eq!(wezterm_family_normalize_cwd("file:///Users/u/my%20proj"), "/Users/u/my proj");
        assert_eq!(wezterm_family_normalize_cwd("file://host.local/Users/u"), "/Users/u");
        assert_eq!(wezterm_family_normalize_cwd("file:///C:/Users/me/proj"), "C:/Users/me/proj");
        assert_eq!(wezterm_family_normalize_cwd("/already/a/path"), "/already/a/path");
        assert_eq!(wezterm_family_normalize_cwd("C:\\proj"), "C:\\proj");
    }

    #[test]
    fn the_last_path_component_is_the_folder_name() {
        assert_eq!(last_path_component("/Users/u/proj"), "proj");
        assert_eq!(last_path_component("/Users/u/proj/"), "proj");
        assert_eq!(last_path_component("/"), "/");
        assert_eq!(last_path_component(""), "");
        assert_eq!(last_path_component("C:\\Users\\me\\proj"), "proj");
        assert_eq!(last_path_component("C:/Users/me/proj"), "proj");
    }

    // ── Ghostty

    #[test]
    fn ghostty_matches_by_terminal_session_id_then_cwd_then_title() {
        let a = session("a", Some(with(target("Ghostty", "", Some("/work/a")), |t| t.terminal_session_id = Some("T-A".into()))));
        let b = session("b", Some(target("Ghostty", "", Some("/Work/B/"))));
        let c = session("c", Some(target("Ghostty", "needle", None)));
        let snapshots = vec![ghostty("T-C", "/elsewhere", "has needle in it"), ghostty("T-B", "/work/b", "zsh"), ghostty("T-A", "/other", "zsh")];
        let matched = match_ghostty_snapshots(&snapshots, &[&a, &b, &c], &[]);
        assert_eq!(matched["a"].session_id, "T-A");
        assert_eq!(matched["b"].session_id, "T-B");
        assert_eq!(matched["c"].session_id, "T-C");
    }

    #[test]
    fn a_ghostty_snapshot_is_claimed_once() {
        let a = session("a", Some(target("Ghostty", "", Some("/work/a"))));
        let b = session("b", Some(target("Ghostty", "", Some("/work/a"))));
        let matched = match_ghostty_snapshots(&[ghostty("T1", "/work/a", "")], &[&a, &b], &[]);
        assert_eq!(matched.len(), 1);
        assert!(matched.contains_key("a"));
    }

    #[test]
    fn a_session_without_a_jump_target_gets_a_ghostty_one() {
        let s = session("s", None);
        let corrected = corrected_ghostty_jump_target(&s, &ghostty("T1", "/Users/u/proj", "claude: proj")).expect("new target");
        assert_eq!(corrected.terminal_app, "Ghostty");
        assert_eq!(corrected.workspace_name, "proj");
        assert_eq!(corrected.pane_title, "claude: proj");
        assert_eq!(corrected.working_directory.as_deref(), Some("/Users/u/proj"));
        assert_eq!(corrected.terminal_session_id.as_deref(), Some("T1"));
    }

    #[test]
    fn an_up_to_date_ghostty_target_is_not_reported() {
        let current = with(target("ghostty", "claude: proj", Some("/Users/u/proj")), |t| {
            t.terminal_session_id = Some("T1".into());
            t.workspace_name = "proj".into();
        });
        let s = session("s", Some(current));
        assert_eq!(corrected_ghostty_jump_target(&s, &ghostty("T1", "/Users/u/proj", "claude: proj")), None);
        let moved = corrected_ghostty_jump_target(&s, &ghostty("T2", "/Users/u/proj", "claude: proj")).expect("session id changed");
        assert_eq!(moved.terminal_session_id.as_deref(), Some("T2"));
        assert_eq!(moved.terminal_app, "ghostty", "a name that already normalizes to Ghostty is left as it is");
    }

    // ── tmux

    fn pane(id: &str, tty: &str, title: &str) -> TmuxPaneSnapshot {
        TmuxPaneSnapshot { pane_id: id.into(), tty: tty.into(), title: title.into() }
    }

    #[test]
    fn tmux_matches_by_tty_then_pane_id_then_title() {
        let by_tty = session("tty", Some(with(target("iTerm", "", None), |t| t.terminal_tty = Some("/dev/ttys004".into()))));
        let by_id = session("id", Some(with(target("iTerm", "", None), |t| t.tmux_target = Some("work:2.0".into()))));
        let by_title = session("title", Some(target("iTerm", "build job", None)));
        let snapshots = vec![pane("dev:0.1", "/dev/ttys004", "x"), pane("work:2.0", "/dev/ttys009", "y"), pane("misc:1.0", "/dev/ttys010", "the build job pane")];
        let matched = match_tmux_snapshots(&snapshots, &[&by_tty, &by_id, &by_title]);
        assert_eq!(matched["tty"].pane_id, "dev:0.1");
        assert_eq!(matched["id"].pane_id, "work:2.0");
        assert_eq!(matched["title"].pane_id, "misc:1.0");
    }

    #[test]
    fn a_tmux_target_is_filled_in_from_the_matched_pane() {
        let s = session("s", Some(with(target("iTerm", "", None), |t| t.terminal_tty = Some("/dev/ttys004".into()))));
        let corrected = corrected_tmux_jump_target(&s, &pane("dev:0.1", "/dev/ttys004", "claude")).expect("tmux target is new");
        assert_eq!(corrected.tmux_target.as_deref(), Some("dev:0.1"));
        assert_eq!(corrected.pane_title, "claude");
        let again = session("s", Some(corrected));
        assert_eq!(corrected_tmux_jump_target(&again, &pane("dev:0.1", "/dev/ttys004", "claude")), None);
        assert_eq!(corrected_tmux_jump_target(&session("none", None), &pane("a:0.0", "t", "x")), None);
    }

    // ── Terminal.app

    #[test]
    fn terminal_app_tabs_match_by_tty_then_title() {
        let by_tty = session("tty", Some(with(target("Terminal", "", None), |t| t.terminal_tty = Some("/dev/ttys001".into()))));
        let by_title = session("title", Some(target("Terminal", "agent", None)));
        let snapshots = vec![TerminalTabSnapshot { tty: "/dev/ttys001".into(), custom_title: "a".into() }, TerminalTabSnapshot { tty: "/dev/ttys002".into(), custom_title: "my agent tab".into() }];
        let matched = match_terminal_snapshots(&snapshots, &[&by_tty, &by_title]);
        assert_eq!(matched["tty"].tty, "/dev/ttys001");
        assert_eq!(matched["title"].tty, "/dev/ttys002");
    }

    #[test]
    fn terminal_app_correction_sets_the_app_tty_and_title() {
        let s = session("s", Some(target("Apple_Terminal", "old", None)));
        let corrected = corrected_terminal_jump_target(&s, &TerminalTabSnapshot { tty: "/dev/ttys007".into(), custom_title: "new".into() }).expect("changed");
        assert_eq!(corrected.terminal_app, "Terminal");
        assert_eq!(corrected.terminal_tty.as_deref(), Some("/dev/ttys007"));
        assert_eq!(corrected.pane_title, "new");
    }

    // ── WezTerm family

    fn wez(pane_id: i64, cwd: &str, title: &str, tty: Option<&str>) -> WeztermFamilySnapshot {
        WeztermFamilySnapshot { pane_id, working_directory: cwd.into(), title: title.into(), tty_name: tty.map(str::to_string) }
    }

    #[test]
    fn wezterm_matches_by_pane_id_tty_cwd_then_title() {
        let by_pane = session("pane", Some(with(target("WezTerm", "", None), |t| t.terminal_session_id = Some("3".into()))));
        let by_tty = session("tty", Some(with(target("WezTerm", "", None), |t| t.terminal_tty = Some("/dev/ttys005".into()))));
        let by_cwd = session("cwd", Some(target("WezTerm", "", Some("/Users/u/my proj"))));
        let by_title = session("title", Some(target("WezTerm", "special", None)));
        let snapshots = vec![
            wez(3, "file:///x", "t", None),
            wez(4, "file:///y", "t", Some("/dev/ttys005")),
            wez(5, "file:///Users/u/my%20proj", "t", None),
            wez(6, "file:///z", "a special title", None),
        ];
        let matched = match_wezterm_family_snapshots(&snapshots, &[&by_pane, &by_tty, &by_cwd, &by_title]);
        assert_eq!(matched["pane"].pane_id, 3);
        assert_eq!(matched["tty"].pane_id, 4);
        assert_eq!(matched["cwd"].pane_id, 5);
        assert_eq!(matched["title"].pane_id, 6);
    }

    #[test]
    fn wezterm_windows_cwd_urls_match_drive_paths() {
        let s = session("s", Some(target("WezTerm", "", Some("C:\\Users\\me\\proj"))));
        let matched = match_wezterm_family_snapshots(&[wez(9, "file:///C:/Users/me/proj", "pwsh", None)], &[&s]);
        assert_eq!(matched["s"].pane_id, 9);
    }

    #[test]
    fn a_session_without_a_target_gets_a_wezterm_or_kaku_one() {
        let s = session("s", None);
        let w = corrected_wezterm_family_jump_target(&s, &wez(7, "file:///Users/u/proj", "claude", Some("/dev/ttys003")), "wezterm").expect("new");
        assert_eq!((w.terminal_app.as_str(), w.workspace_name.as_str(), w.terminal_session_id.as_deref()), ("WezTerm", "proj", Some("7")));
        assert_eq!(w.working_directory.as_deref(), Some("/Users/u/proj"));
        let k = corrected_wezterm_family_jump_target(&s, &wez(7, "/Users/u/proj", "claude", None), "kaku").expect("new");
        assert_eq!(k.terminal_app, "Kaku");
        assert_eq!(corrected_wezterm_family_jump_target(&session("s", Some(w.clone())), &wez(7, "file:///Users/u/proj", "claude", Some("/dev/ttys003")), "wezterm"), None);
    }

    // ── the whole resolver

    #[test]
    fn nothing_is_resolved_without_sessions() {
        assert!(resolve_jump_targets_with(&Fake::default(), &[], &[]).is_empty());
    }

    #[test]
    fn the_resolver_runs_the_passes_it_has_candidates_for() {
        let ghostty_session = session("g", Some(target("Ghostty", "", Some("/work/g"))));
        let terminal_session = session("t", Some(with(target("Terminal", "", None), |t| t.terminal_tty = Some("/dev/ttys001".into()))));
        let wezterm_session = session("w", Some(with(target("WezTerm", "", None), |t| t.terminal_session_id = Some("4".into()))));
        let tmux_session = session("m", Some(with(target("iTerm", "", None), |t| t.tmux_target = Some("dev:0.0".into()))));
        let source = Fake {
            tmux: Some(vec![pane("dev:0.0", "/dev/ttys020", "claude")]),
            ghostty: Some(vec![ghostty("T9", "/work/g", "zsh")]),
            wezterm: Some(vec![wez(4, "file:///work/w", "pwsh", None)]),
            terminal: Some(vec![TerminalTabSnapshot { tty: "/dev/ttys001".into(), custom_title: "title".into() }]),
            ..Fake::default()
        };
        let updates = resolve_jump_targets_with(&source, &[ghostty_session, terminal_session, wezterm_session, tmux_session], &[]);
        assert_eq!(updates["g"].terminal_session_id.as_deref(), Some("T9"));
        assert_eq!(updates["t"].pane_title, "title");
        assert_eq!(updates["w"].working_directory.as_deref(), Some("/work/w"));
        assert_eq!(updates["m"].terminal_tty.as_deref(), Some("/dev/ttys020"));
        assert_eq!(updates.len(), 4);
    }

    #[test]
    fn a_terminal_that_could_not_be_asked_changes_nothing() {
        let sessions = vec![session("g", Some(target("Ghostty", "", Some("/work/g")))), session("w", Some(target("WezTerm", "", Some("/work/w"))))];
        assert!(resolve_jump_targets_with(&Fake::default(), &sessions, &[]).is_empty());
    }

    #[test]
    fn a_live_session_without_a_target_is_probed_for_ghostty() {
        let mut live = session("s", None);
        live.is_process_alive = true;
        let dead = session("d", None);
        let source = Fake { ghostty: Some(vec![ghostty("T1", "/work/x", "zsh")]), ..Fake::default() };
        assert!(resolve_jump_targets_with(&source, std::slice::from_ref(&dead), &[]).is_empty(), "no probe without a live process");
        // the snapshot has no session to match by cwd/title/id: nothing is assigned, but the probe ran without failing
        assert!(resolve_jump_targets_with(&source, std::slice::from_ref(&live), &[]).is_empty());
    }

    #[test]
    fn one_wezterm_listing_serves_every_session_of_that_terminal() {
        let a = session("a", Some(target("WezTerm", "", Some("/work/a"))));
        let b = session("b", Some(target("wezterm", "", Some("/work/b"))));
        let source = Fake { wezterm: Some(vec![wez(1, "file:///work/a", "x", None), wez(2, "file:///work/b", "y", None)]), ..Fake::default() };
        let updates = resolve_jump_targets_with(&source, &[a, b], &[]);
        assert_eq!(source.wezterm_calls.get(), 1);
        assert_eq!(updates["a"].terminal_session_id.as_deref(), Some("1"));
        assert_eq!(updates["b"].terminal_session_id.as_deref(), Some("2"));
    }

    // ── Warp

    #[test]
    fn a_warp_session_gets_its_pane_uuid_by_pid_and_cwd() {
        let s = session("s", Some(target("Warp", "p", Some("/Users/u/proj"))));
        let process = ProcessSnapshot { tool: Some(AgentTool::ClaudeCode), session_id: Some("s".into()), working_directory: Some("/Users/u/proj".into()), pid: Some(4242), ..ProcessSnapshot::default() };
        let source = Fake { warp: Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".into()), ..Fake::default() };
        let updates = resolve_jump_targets_with(&source, &[s], &[process]);
        assert_eq!(updates["s"].warp_pane_uuid.as_deref(), Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"));
        assert_eq!(source.warp_asked.borrow().as_slice(), &[("/Users/u/proj".to_string(), Some(4242))]);
    }

    #[test]
    fn warp_is_only_asked_for_sessions_that_lack_the_uuid_and_have_a_folder() {
        let has_uuid = session("a", Some(with(target("Warp", "p", Some("/a")), |t| t.warp_pane_uuid = Some("AAAA".into()))));
        let no_cwd = session("b", Some(target("Warp", "p", None)));
        let other = session("c", Some(target("iTerm", "p", Some("/c"))));
        let source = Fake { warp: Some("CCCC".into()), ..Fake::default() };
        assert!(resolve_jump_targets_with(&source, &[has_uuid, no_cwd, other], &[]).is_empty());
        assert!(source.warp_asked.borrow().is_empty());
    }

    // ── process snapshots (Windows)

    fn process(app: Option<&str>, session_id: Option<&str>, cwd: Option<&str>) -> ProcessSnapshot {
        ProcessSnapshot { tool: Some(AgentTool::ClaudeCode), session_id: session_id.map(str::to_string), working_directory: cwd.map(str::to_string), terminal_app: app.map(str::to_string), pid: Some(1000), ..ProcessSnapshot::default() }
    }

    #[test]
    fn a_process_names_its_session_by_id_or_by_a_unique_cwd() {
        let a = session("a", None);
        let b = session("b", Some(target("VS Code", "", Some("C:\\work\\b"))));
        let c = session("c", Some(target("VS Code", "", Some("C:\\work\\c"))));
        let procs = vec![process(Some("Cursor"), Some("a"), None), process(Some("VS Code"), None, Some("c:/work/b")), process(Some("VS Code"), None, Some("C:\\work\\c")), process(Some("VS Code"), None, Some("C:\\work\\c"))];
        let sessions = [a, b, c];
        let map = process_for_session(&sessions, &procs);
        assert_eq!(map["a"].terminal_app.as_deref(), Some("Cursor"));
        assert_eq!(map["b"].working_directory.as_deref(), Some("c:/work/b"));
        assert!(!map.contains_key("c"), "two processes in one folder are ambiguous");
    }

    #[test]
    fn a_windows_session_known_only_by_its_process_gets_a_target() {
        let s = session("s", None);
        let corrected = corrected_process_jump_target(&s, &process(Some("windows terminal"), Some("s"), Some("C:\\Users\\me\\proj"))).expect("new target");
        assert_eq!(corrected.terminal_app, "Windows Terminal");
        assert_eq!(corrected.workspace_name, "proj");
        assert_eq!(corrected.pane_title, "proj");
        assert_eq!(corrected.working_directory.as_deref(), Some("C:\\Users\\me\\proj"));
        // a process with no recognisable host makes no target
        assert_eq!(corrected_process_jump_target(&s, &process(None, Some("s"), Some("C:\\x"))), None);
    }

    #[test]
    fn a_windows_target_keeps_what_the_hook_reported_and_fills_the_gaps() {
        let hook = JumpTarget { terminal_app: "Cursor".into(), workspace_name: String::new(), pane_title: String::new(), ..JumpTarget::default() };
        let s = session("s", Some(hook));
        let corrected = corrected_process_jump_target(&s, &process(Some("VS Code"), Some("s"), Some("C:\\Users\\me\\proj"))).expect("gaps filled");
        assert_eq!(corrected.terminal_app, "Cursor", "a terminal the hook named is kept");
        assert_eq!(corrected.working_directory.as_deref(), Some("C:\\Users\\me\\proj"));
        assert_eq!(corrected.workspace_name, "proj");
        assert_eq!(corrected.pane_title, "proj");
        assert_eq!(corrected_process_jump_target(&session("s", Some(corrected)), &process(Some("VS Code"), Some("s"), Some("C:\\Users\\me\\proj"))), None);

        let unknown = session("u", Some(target("", "t", Some("C:\\p"))));
        let fixed = corrected_process_jump_target(&unknown, &process(Some("code"), Some("u"), Some("C:\\p"))).expect("unknown app replaced");
        assert_eq!(fixed.terminal_app, "VS Code");
    }

    #[test]
    fn terminals_with_their_own_resolution_are_left_to_their_pass() {
        let s = session("s", Some(target("WezTerm", "t", Some("C:\\p"))));
        assert_eq!(corrected_process_jump_target(&s, &process(Some("wezterm"), Some("s"), Some("C:\\q"))), None);
        let none = session("n", None);
        assert_eq!(corrected_process_jump_target(&none, &process(Some("ghostty"), Some("n"), Some("/x"))), None);
    }

    #[test]
    fn tmux_details_of_a_process_fill_a_target_without_them() {
        let s = session("s", Some(target("Windows Terminal", "t", Some("/home/me/p"))));
        let p = ProcessSnapshot { tmux_target: Some("dev:1.0".into()), tmux_socket_path: Some("/tmp/tmux-1000/default".into()), ..process(Some("Windows Terminal"), Some("s"), Some("/home/me/p")) };
        let corrected = corrected_process_jump_target(&s, &p).expect("tmux filled");
        assert_eq!(corrected.tmux_target.as_deref(), Some("dev:1.0"));
        assert_eq!(corrected.tmux_socket_path.as_deref(), Some("/tmp/tmux-1000/default"));
    }

    #[test]
    fn the_process_pass_only_runs_where_the_source_asks_for_it_and_skips_corrected_sessions() {
        let s = session("s", None);
        let g = session("g", Some(target("Ghostty", "", Some("/work/g"))));
        let procs = vec![process(Some("Windows Terminal"), Some("s"), Some("C:\\p")), process(Some("Cursor"), Some("g"), Some("/work/g"))];
        let off = Fake::default();
        assert!(resolve_jump_targets_with(&off, &[s.clone(), g.clone()], &procs).is_empty());
        let on = Fake { from_processes: true, ghostty: Some(vec![ghostty("T1", "/work/g", "zsh")]), ..Fake::default() };
        let updates = resolve_jump_targets_with(&on, &[s, g], &procs);
        assert_eq!(updates["s"].terminal_app, "Windows Terminal");
        assert_eq!(updates["g"].terminal_session_id.as_deref(), Some("T1"));
        assert_eq!(updates["g"].terminal_app, "Ghostty", "the Ghostty pass wins over the process pass");
    }

    // ── what a guess may be used for: jumping yes, typing no

    #[test]
    fn an_id_found_by_folder_or_title_is_marked_a_guess_and_an_exact_match_is_not() {
        // Ghostty has no exact way to find its terminal: folder and title only
        let g = session("g", Some(target("Ghostty", "", Some("/work/g"))));
        let c = corrected_ghostty_jump_target(&g, &ghostty("T9", "/work/g", "claude")).unwrap();
        assert_eq!((c.terminal_session_id.as_deref(), c.is_guessed(ID_SESSION)), (Some("T9"), true));
        let fresh = corrected_ghostty_jump_target(&session("n", None), &ghostty("T9", "/work/g", "claude")).unwrap();
        assert!(fresh.is_guessed(ID_SESSION), "a target made from a snapshot is a guess");

        // tmux: the same terminal device (or pane id) is exact, a title is not
        let by_tty = session("t", Some(with(target("iTerm", "", None), |t| t.terminal_tty = Some("/dev/ttys004".into()))));
        let c = corrected_tmux_jump_target(&by_tty, &pane("dev:0.0", "/dev/ttys004", "x")).unwrap();
        assert_eq!(c.tmux_target.as_deref(), Some("dev:0.0"));
        assert!(c.guessed_ids.is_empty());
        let by_title = session("n", Some(target("iTerm", "needle", None)));
        let c = corrected_tmux_jump_target(&by_title, &pane("dev:1.0", "/dev/ttys009", "a needle")).unwrap();
        assert!(c.is_guessed(ID_TMUX) && c.is_guessed(ID_TTY));
        // a device that was itself a guess does not make the next match exact
        let guessed_tty = session("g", Some(with(target("iTerm", "", None), |t| {
            t.terminal_tty = Some("/dev/ttys009".into());
            t.guessed_ids = vec![ID_TTY.into()];
        })));
        let c = corrected_tmux_jump_target(&guessed_tty, &pane("dev:1.0", "/dev/ttys009", "x")).unwrap();
        assert!(c.is_guessed(ID_TMUX) && c.is_guessed(ID_TTY));

        // Terminal.app: the tab with the session's device is exact, one found by title gets its device as a guess
        let by_tty = session("t", Some(with(target("Terminal", "", None), |t| t.terminal_tty = Some("/dev/ttys001".into()))));
        let c = corrected_terminal_jump_target(&by_tty, &TerminalTabSnapshot { tty: "/dev/ttys001".into(), custom_title: "new title".into() }).unwrap();
        assert!(c.guessed_ids.is_empty());
        let by_title = session("n", Some(target("Terminal", "needle", None)));
        let c = corrected_terminal_jump_target(&by_title, &TerminalTabSnapshot { tty: "/dev/ttys002".into(), custom_title: "a needle".into() }).unwrap();
        assert_eq!((c.terminal_tty.as_deref(), c.is_guessed(ID_TTY)), (Some("/dev/ttys002"), true));

        // WezTerm: the pane of the same device is exact, one found by folder is a guess
        let by_tty = session("t", Some(with(target("WezTerm", "", None), |t| t.terminal_tty = Some("/dev/ttys005".into()))));
        let c = corrected_wezterm_family_jump_target(&by_tty, &wez(3, "file:///work/a", "x", Some("/dev/ttys005")), "wezterm").unwrap();
        assert_eq!(c.terminal_session_id.as_deref(), Some("3"));
        assert!(c.guessed_ids.is_empty());
        let by_cwd = session("c", Some(target("WezTerm", "", Some("/work/a"))));
        let c = corrected_wezterm_family_jump_target(&by_cwd, &wez(3, "file:///work/a", "x", None), "wezterm").unwrap();
        assert!(c.is_guessed(ID_SESSION));
    }

    #[test]
    fn the_tmux_pane_of_a_process_is_exact_only_when_the_process_names_the_session() {
        let s = session("s", Some(target("Windows Terminal", "t", Some("/home/me/p"))));
        let by_id = ProcessSnapshot { tmux_target: Some("dev:1.0".into()), ..process(Some("Windows Terminal"), Some("s"), Some("/home/me/p")) };
        assert!(corrected_process_jump_target(&s, &by_id).unwrap().guessed_ids.is_empty());
        let by_folder = ProcessSnapshot { tmux_target: Some("dev:1.0".into()), ..process(Some("Windows Terminal"), None, Some("/home/me/p")) };
        assert!(corrected_process_jump_target(&s, &by_folder).unwrap().is_guessed(ID_TMUX));
    }
}
