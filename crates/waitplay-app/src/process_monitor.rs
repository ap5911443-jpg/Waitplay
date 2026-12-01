// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The monitor loop of Open Island's `ProcessMonitoringCoordinator.swift` (`startMonitoringIfNeeded`, `reconcileSessionAttachments`'s
//! inputs, `isCodexDesktopAppRunning` and its siblings): the platform / IO half. The pure half (matching passes, synthetic sessions,
//! liveness, poll cadence) is `waitplay_core::process_monitoring`.
//!
//! Open Island keeps the session state in the app and reconciles it in place. Vibe Play keeps it in the bridge, so one pass here
//! gathers what only the app can see (the agent processes, which desktop apps run, the terminal probes' verdicts and the resolved jump
//! targets) and posts it as one [`ProcessReport`]; the bridge runs `reconcile_session_liveness` on it.
//!
//! One wake of the loop (`Monitor::wake`) is one iteration of Open Island's `while !Task.isCancelled` body: list the tracked live
//! sessions, decide with `should_perform_full_monitor_reconcile` whether this is a full reconcile, otherwise only look at Codex.app
//! (a change of Codex.app's running state forces the full pass here, because the bridge, not the app, owns liveness), then sleep for
//! `monitoring_wake_interval`. Everything slow runs on a worker thread; `on_tick` only decides whether to start one.
//!
//! Pi / Oh My Pi heartbeat expiry (`expireStalePiHeartbeatSessions`) is not run: Vibe Play's Pi hook is a per-turn watcher, not an
//! extension that heartbeats, so the bridge ends those sessions by process (`waitplay_bridge::liveness::count_pi_family`).

use crate::jump_resolver;
use crate::process_discovery::{self, ActiveAgentProcessDiscovery};
use crate::terminal_probe::{self, ResolutionReport};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use waitplay_core::process_monitoring::{monitoring_poll_interval, monitoring_wake_interval, should_perform_full_monitor_reconcile, AppRunning, ProcessSnapshot};
use waitplay_core::process_report::ProcessReport;
use waitplay_core::session_bridge::session_from_info;
use waitplay_core::session_state::{AgentSession, AgentTool, JumpTarget, Millis, SessionAttachmentState};
use waitplay_core::{now_ms, AgentSessionInfo, BridgeClient};

/// Ticks (seconds) the app waits after start-up before the first pass: the bridge is up by then.
const STARTUP_DELAY_TICKS: u64 = 4;
/// Milliseconds before trying again after the bridge could not be reached (it is probably still starting).
const RETRY_AFTER_MS: Millis = 3_000;
/// Longest wait for the bridge's session list.
const SESSIONS_TIMEOUT: Duration = Duration::from_millis(1_500);

// ── what one pass needs from the machine

/// Everything a pass reads from or writes to the outside world. Open Island injects the same pieces as closures into
/// `reconcileSessionAttachments` (`activeProcesses`, `ghosttyAvailability`, `preResolvedJumpTargets`, `observedCodexAppRunning`).
pub trait MonitorEnv {
    /// The sessions the bridge lists; `None` when it cannot be reached.
    fn bridge_sessions(&self) -> Option<Vec<AgentSessionInfo>>;
    fn active_processes(&self) -> Vec<ProcessSnapshot>;
    fn app_running(&self) -> AppRunning;
    fn resolution_report(&self, sessions: &[AgentSession], active: &[ProcessSnapshot], session_pids: &HashMap<String, u32>, allow_recent_attachment_grace: bool, now: Millis) -> ResolutionReport;
    fn resolve_jump_targets(&self, sessions: &[AgentSession], active: &[ProcessSnapshot]) -> HashMap<String, JumpTarget>;
    fn tools_not_scanned(&self) -> Vec<AgentTool>;
    fn post_report(&self, report: &ProcessReport) -> Result<(), String>;
}

/// The real machine.
struct LiveEnv;

impl MonitorEnv for LiveEnv {
    fn bridge_sessions(&self) -> Option<Vec<AgentSessionInfo>> {
        BridgeClient::new().get_sessions(SESSIONS_TIMEOUT).map(|body| parse_sessions(&body))
    }

    fn active_processes(&self) -> Vec<ProcessSnapshot> {
        ActiveAgentProcessDiscovery::active_processes()
    }

    fn app_running(&self) -> AppRunning {
        probe_apps()
    }

    fn resolution_report(&self, sessions: &[AgentSession], active: &[ProcessSnapshot], session_pids: &HashMap<String, u32>, allow_recent_attachment_grace: bool, now: Millis) -> ResolutionReport {
        terminal_probe::session_resolution_report_with_pids(sessions, active, session_pids, allow_recent_attachment_grace, now)
    }

    fn resolve_jump_targets(&self, sessions: &[AgentSession], active: &[ProcessSnapshot]) -> HashMap<String, JumpTarget> {
        jump_resolver::resolve_jump_targets(sessions, active)
    }

    fn tools_not_scanned(&self) -> Vec<AgentTool> {
        tools_not_scanned_from(process_discovery::scanned_tools())
    }

    fn post_report(&self, report: &ProcessReport) -> Result<(), String> {
        BridgeClient::new().post_process_report(report)
    }
}

// ── the loop

/// What one wake did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// The next wake is not due yet.
    NotDue,
    /// The bridge could not be reached: nothing is known, try again soon.
    BridgeDown,
    /// Only Codex.app was looked at (not a full reconcile).
    Light,
    /// A full reconcile was posted to the bridge.
    Reported,
    /// A full reconcile ran but the bridge did not take it: try again soon.
    PostFailed,
}

/// The state `startMonitoringIfNeeded` keeps between two iterations (`nextFullReconcileAt`, `hadTrackedLiveSessions`) and its
/// coordinator's (`isResolvingInitialLiveSessions`, `wasCodexAppRunning`).
pub struct Monitor {
    next_wake_at: Millis,
    next_full_reconcile_at: Millis,
    had_tracked_live_sessions: bool,
    is_resolving_initial_live_sessions: bool,
    was_codex_app_running: bool,
}

impl Default for Monitor {
    fn default() -> Self {
        Monitor::new()
    }
}

impl Monitor {
    pub fn new() -> Monitor {
        Monitor {
            next_wake_at: 0,
            // `Date.distantPast`
            next_full_reconcile_at: Millis::MIN,
            had_tracked_live_sessions: false,
            is_resolving_initial_live_sessions: true,
            was_codex_app_running: false,
        }
    }

    pub fn next_wake_at(&self) -> Millis {
        self.next_wake_at
    }

    fn schedule_wake(&mut self, now: Millis, has_tracked_live_sessions: bool) {
        let seconds = monitoring_wake_interval(self.is_resolving_initial_live_sessions, has_tracked_live_sessions);
        self.next_wake_at = now + (seconds * 1_000.0) as Millis;
    }

    /// One iteration of the monitor loop at time `now`.
    pub fn wake(&mut self, env: &dyn MonitorEnv, now: Millis) -> Wake {
        if now < self.next_wake_at {
            return Wake::NotDue;
        }
        let Some(infos) = env.bridge_sessions() else {
            self.next_wake_at = now + RETRY_AFTER_MS;
            return Wake::BridgeDown;
        };

        let mut live: Vec<AgentSession> = Vec::new();
        let mut session_pids: HashMap<String, u32> = HashMap::new();
        for info in &infos {
            let Some(session) = session_from_info(info) else { continue };
            if let (true, Some(pid)) = (session.is_hook_managed, info.pid) {
                session_pids.insert(session.id.clone(), pid);
            }
            if session.is_tracked_live_session() {
                live.push(session);
            }
        }
        let has_tracked_live_sessions = !live.is_empty();

        let full = should_perform_full_monitor_reconcile(
            now,
            self.next_full_reconcile_at,
            self.is_resolving_initial_live_sessions,
            has_tracked_live_sessions,
            self.had_tracked_live_sessions,
        );

        if !full {
            // `reconcileCodexAppRunningState`: the short-cadence look at Codex.app between two full reconciles.
            let codex_app_running = env.app_running().codex_app;
            if codex_app_running == self.was_codex_app_running {
                self.had_tracked_live_sessions = has_tracked_live_sessions;
                self.schedule_wake(now, has_tracked_live_sessions);
                return Wake::Light;
            }
        }

        let processes = env.active_processes();
        let app_running = env.app_running();
        let mut attachment_states: HashMap<String, SessionAttachmentState> = HashMap::new();
        let mut jump_targets: HashMap<String, JumpTarget> = HashMap::new();
        let mut authoritative = true;
        if has_tracked_live_sessions {
            // Only the terminal probes are expensive (AppleScript, tmux, WezTerm), so they run only when a session needs them.
            let report = env.resolution_report(&live, &processes, &session_pids, !self.is_resolving_initial_live_sessions, now);
            authoritative = report.is_authoritative;
            for (id, resolution) in report.resolutions {
                attachment_states.insert(id.clone(), resolution.attachment_state);
                if let Some(corrected) = resolution.corrected_jump_target {
                    jump_targets.insert(id, corrected);
                }
            }
            // As in Open Island's monitor loop the resolver runs off the main actor on the sessions as they were listed (its targets are
            // `preResolvedJumpTargets`), and they are applied after the probe's corrections: they win.
            jump_targets.extend(env.resolve_jump_targets(&live, &processes));
        }

        let report = ProcessReport { processes, app_running, jump_targets, attachment_states, session_pids, tools_not_scanned: env.tools_not_scanned() }.bounded();
        if env.post_report(&report).is_err() {
            self.next_wake_at = now + RETRY_AFTER_MS;
            return Wake::PostFailed;
        }

        self.was_codex_app_running = app_running.codex_app;
        if !has_tracked_live_sessions || authoritative {
            self.is_resolving_initial_live_sessions = false;
        }
        let poll_seconds = monitoring_poll_interval(self.is_resolving_initial_live_sessions, has_tracked_live_sessions);
        self.next_full_reconcile_at = now + (poll_seconds * 1_000.0) as Millis;
        self.had_tracked_live_sessions = has_tracked_live_sessions;
        self.schedule_wake(now, has_tracked_live_sessions);
        Wake::Reported
    }
}

/// The rows of the bridge's `GET /sessions` (`{"sessions":[...]}`); a row that does not parse is skipped.
pub fn parse_sessions(body: &str) -> Vec<AgentSessionInfo> {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(body) else { return Vec::new() };
    let Some(rows) = root.get("sessions").and_then(|s| s.as_array()) else { return Vec::new() };
    rows.iter().filter_map(|row| serde_json::from_value::<AgentSessionInfo>(row.clone()).ok()).collect()
}

/// Tools the scanner of this system has no way to see: the bridge keeps their hook-managed sessions alive instead of ending them
/// after two polls that could never have found a process.
pub fn tools_not_scanned_from(scanned: &[AgentTool]) -> Vec<AgentTool> {
    AgentTool::ALL.iter().copied().filter(|t| !scanned.contains(t)).collect()
}

// ── the schedule

static MONITOR: Mutex<Option<Monitor>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
/// Mirror of `Monitor::next_wake_at`, so the UI thread can tell without taking the lock whether a pass is due.
static NEXT_WAKE_AT: AtomicI64 = AtomicI64::new(0);

/// Called once per second while the widget or the settings are on screen: starts a wake of the monitor loop on a worker thread when
/// one is due (never two at once). The result goes to the bridge; the app sees it through its regular session poll.
pub fn on_tick(ticks: u64) {
    if ticks < STARTUP_DELAY_TICKS || now_ms() < NEXT_WAKE_AT.load(Ordering::Relaxed) || BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("wp-monitor".into()).spawn(|| {
        {
            let mut guard = MONITOR.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let monitor = guard.get_or_insert_with(Monitor::new);
            monitor.wake(&LiveEnv, now_ms());
            NEXT_WAKE_AT.store(monitor.next_wake_at(), Ordering::Relaxed);
        }
        BUSY.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::Release);
    }
}

// ── is the desktop app running (`isCodexDesktopAppRunning` and its siblings)

#[cfg(any(target_os = "macos", test))]
const CODEX_BUNDLE_ID: &str = "com.openai.codex";
#[cfg(any(target_os = "macos", test))]
const CLAUDE_DESKTOP_BUNDLE_ID: &str = "com.anthropic.claudefordesktop";
#[cfg(any(target_os = "macos", test))]
const OPEN_CODE_DESKTOP_BUNDLE_ID: &str = "ai.opencode.desktop";
#[cfg(any(target_os = "macos", test))]
const CONDUCTOR_BUNDLE_ID: &str = "com.conductor.app";
#[cfg(any(target_os = "macos", test))]
const CURSOR_BUNDLE_ID: &str = "com.todesktop.230313mzl4w4u92";

/// Which desktop apps the bundle identifiers of the running applications say are running.
#[cfg(any(target_os = "macos", test))]
fn app_running_from_bundle_ids<'a>(bundle_ids: impl IntoIterator<Item = &'a str>) -> AppRunning {
    let mut app = AppRunning::default();
    for id in bundle_ids {
        match id {
            CODEX_BUNDLE_ID => app.codex_app = true,
            CLAUDE_DESKTOP_BUNDLE_ID => app.claude_desktop = true,
            OPEN_CODE_DESKTOP_BUNDLE_ID => app.open_code_desktop = true,
            CONDUCTOR_BUNDLE_ID => app.conductor = true,
            CURSOR_BUNDLE_ID => app.cursor = true,
            _ => {}
        }
    }
    app
}

/// All five answers come from one listing of `NSWorkspace.shared.runningApplications`, not from
/// `NSRunningApplication.runningApplications(withBundleIdentifier:)`, which has been seen to return an empty array for an app that is
/// running (and would end visible sessions).
#[cfg(target_os = "macos")]
fn probe_apps() -> AppRunning {
    use objc2_app_kit::NSWorkspace;
    objc2::rc::autoreleasepool(|_| {
        let running = NSWorkspace::sharedWorkspace().runningApplications();
        let mut ids: Vec<String> = Vec::new();
        for i in 0..running.count() {
            if let Some(id) = running.objectAtIndex(i).bundleIdentifier() {
                ids.push(id.to_string());
            }
        }
        app_running_from_bundle_ids(ids.iter().map(String::as_str))
    })
}

/// Which desktop apps a process list says are running. Each entry is `(executable name, full image path)`; the path is the name when
/// it could not be read. The agents' own command-line programs share names with their desktop apps (`claude.exe`, `codex.exe`,
/// `opencode.exe`), so those are told apart by where they are installed: the desktop apps live in a store package or a per-user
/// program folder, the command-line ones under `node_modules`, `.local/bin`, `.cargo` and the like.
#[cfg(any(windows, test))]
fn app_running_from_processes(processes: &[(String, String)]) -> AppRunning {
    let mut app = AppRunning::default();
    for (name, path) in processes {
        let path = path.replace('\\', "/").to_lowercase();
        let file = name.replace('\\', "/").to_lowercase();
        let stem = file.rsplit('/').next().unwrap_or("");
        let stem = stem.strip_suffix(".exe").unwrap_or(stem);
        let packaged = path.contains("/windowsapps/");
        let in_cli_install = path.contains("/node_modules/") || path.contains("/.local/bin/") || path.contains("/.cargo/") || path.contains("/.bun/");
        match stem {
            "codex" if !in_cli_install && (packaged || path.contains("/programs/codex/") || path.contains("/appdata/local/codex/")) => app.codex_app = true,
            "claude" if !in_cli_install && (packaged || path.contains("anthropicclaude") || path.contains("/programs/claude/")) => app.claude_desktop = true,
            "opencode" if !in_cli_install && (packaged || path.contains("/programs/opencode/") || path.contains("/appdata/local/opencode/")) => app.open_code_desktop = true,
            "opencode-desktop" | "opencode desktop" => app.open_code_desktop = true,
            "conductor" => app.conductor = true,
            "cursor" => app.cursor = true,
            _ => {}
        }
    }
    app
}

#[cfg(windows)]
fn probe_apps() -> AppRunning {
    app_running_from_processes(&win::process_names_and_paths())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn probe_apps() -> AppRunning {
    AppRunning::default()
}

#[cfg(windows)]
mod win {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

    /// Program names whose install folder tells a desktop app from the command-line agent of the same name.
    fn needs_path(stem: &str) -> bool {
        matches!(stem, "codex" | "claude" | "opencode")
    }

    /// `(executable name, full image path)` of every running process; the path is only read for the programs that share a name with
    /// an agent's command-line program, and is the name when it cannot be read.
    pub fn process_names_and_paths() -> Vec<(String, String)> {
        let mut out = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut pe = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            if Process32FirstW(snap, &mut pe).is_ok() {
                loop {
                    let n = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
                    let name = String::from_utf16_lossy(&pe.szExeFile[..n]);
                    let lower = name.to_lowercase();
                    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
                    let path = if needs_path(stem) { image_path(pe.th32ProcessID).unwrap_or_else(|| name.clone()) } else { name.clone() };
                    out.push((name, path));
                    if Process32NextW(snap, &mut pe).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        out
    }

    fn image_path(pid: u32) -> Option<String> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
            let _ = CloseHandle(h);
            r.ok()?;
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn this_process_is_in_the_listing() {
            let me = std::env::current_exe().unwrap();
            let name = me.file_name().unwrap().to_string_lossy().to_lowercase();
            assert!(super::process_names_and_paths().iter().any(|(n, _)| n.to_lowercase() == name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_probe::SessionResolution;
    use std::cell::{Cell, RefCell};

    const NOW: Millis = 1_000_000_000;

    fn info(id: &str, agent: &str, pid: Option<u32>) -> AgentSessionInfo {
        serde_json::from_value(serde_json::json!({
            "sessionId": id, "agent": agent, "status": "WORKING", "startedAt": NOW - 5_000, "lastEventAt": NOW - 1_000,
            "totalTasksCompleted": 0, "cwd": "/Users/me/proj", "tty": "/dev/ttys004", "terminal": "Terminal", "pid": pid
        }))
        .unwrap()
    }

    struct Fake {
        sessions: RefCell<Option<Vec<AgentSessionInfo>>>,
        processes: Vec<ProcessSnapshot>,
        app: Cell<AppRunning>,
        authoritative: bool,
        post_ok: Cell<bool>,
        posted: RefCell<Vec<ProcessReport>>,
        probe_calls: Cell<u32>,
        grace_seen: RefCell<Vec<bool>>,
    }

    impl Fake {
        fn new(sessions: Vec<AgentSessionInfo>) -> Fake {
            Fake {
                sessions: RefCell::new(Some(sessions)),
                processes: vec![ProcessSnapshot::new(AgentTool::ClaudeCode, Some("s1"), Some("/Users/me/proj"), Some("/dev/ttys004"))],
                app: Cell::new(AppRunning::default()),
                authoritative: true,
                post_ok: Cell::new(true),
                posted: RefCell::new(Vec::new()),
                probe_calls: Cell::new(0),
                grace_seen: RefCell::new(Vec::new()),
            }
        }
    }

    impl MonitorEnv for Fake {
        fn bridge_sessions(&self) -> Option<Vec<AgentSessionInfo>> {
            self.sessions.borrow().clone()
        }
        fn active_processes(&self) -> Vec<ProcessSnapshot> {
            self.processes.clone()
        }
        fn app_running(&self) -> AppRunning {
            self.app.get()
        }
        fn resolution_report(&self, sessions: &[AgentSession], _active: &[ProcessSnapshot], _pids: &HashMap<String, u32>, grace: bool, _now: Millis) -> ResolutionReport {
            self.probe_calls.set(self.probe_calls.get() + 1);
            self.grace_seen.borrow_mut().push(grace);
            let mut resolutions = HashMap::new();
            for s in sessions {
                let corrected = JumpTarget { terminal_session_id: Some("from-probe".into()), ..JumpTarget::new("Terminal", "proj", "claude") };
                resolutions.insert(s.id.clone(), SessionResolution { attachment_state: SessionAttachmentState::Attached, corrected_jump_target: Some(corrected) });
            }
            ResolutionReport { resolutions, is_authoritative: self.authoritative }
        }
        fn resolve_jump_targets(&self, sessions: &[AgentSession], _active: &[ProcessSnapshot]) -> HashMap<String, JumpTarget> {
            sessions.iter().map(|s| (s.id.clone(), JumpTarget { terminal_session_id: Some("from-resolver".into()), ..JumpTarget::new("Terminal", "proj", "claude") })).collect()
        }
        fn tools_not_scanned(&self) -> Vec<AgentTool> {
            vec![AgentTool::Qoder]
        }
        fn post_report(&self, report: &ProcessReport) -> Result<(), String> {
            if self.post_ok.get() {
                self.posted.borrow_mut().push(report.clone());
                Ok(())
            } else {
                Err("bridge down".into())
            }
        }
    }

    #[test]
    fn the_first_pass_posts_everything_the_bridge_reconciles_with() {
        let env = Fake::new(vec![info("s1", "claude-code", Some(4242))]);
        let mut m = Monitor::new();
        assert!(m.is_resolving_initial_live_sessions);
        assert_eq!(m.wake(&env, NOW), Wake::Reported);
        let posted = env.posted.borrow();
        let r = &posted[0];
        assert_eq!(r.processes, env.processes);
        assert_eq!(r.attachment_states.get("s1"), Some(&SessionAttachmentState::Attached));
        assert_eq!(r.session_pids.get("s1"), Some(&4242));
        assert_eq!(r.tools_not_scanned, vec![AgentTool::Qoder]);
        // the resolver's target is applied after the probe's correction
        assert_eq!(r.jump_targets["s1"].terminal_session_id.as_deref(), Some("from-resolver"));
        // an authoritative report ends the startup resolution; grace for recent attachments was off while it lasted
        assert!(!m.is_resolving_initial_live_sessions);
        assert_eq!(*env.grace_seen.borrow(), vec![false]);
    }

    #[test]
    fn full_reconciles_back_off_to_the_active_interval_and_a_light_wake_only_looks_at_codex() {
        let env = Fake::new(vec![info("s1", "claude-code", None)]);
        let mut m = Monitor::new();
        assert_eq!(m.wake(&env, NOW), Wake::Reported);
        assert_eq!(m.next_wake_at(), NOW + 2_000);
        assert_eq!(m.wake(&env, NOW + 1_000), Wake::NotDue);
        assert_eq!(m.wake(&env, NOW + 2_000), Wake::Light);
        assert_eq!(m.wake(&env, NOW + 58_000), Wake::Light);
        assert_eq!(env.posted.borrow().len(), 1);
        assert_eq!(m.wake(&env, NOW + 60_000), Wake::Reported);
        assert_eq!(env.posted.borrow().len(), 2);
        assert_eq!(*env.grace_seen.borrow(), vec![false, true]);
    }

    #[test]
    fn a_new_tracked_session_forces_a_full_pass_before_the_idle_deadline() {
        let env = Fake::new(Vec::new());
        let mut m = Monitor::new();
        assert_eq!(m.wake(&env, NOW), Wake::Reported);
        // nothing is tracked: no terminal probes, the startup resolution is over, the next full pass is 300 s away
        assert_eq!(env.probe_calls.get(), 0);
        assert!(!m.is_resolving_initial_live_sessions);
        assert_eq!(m.wake(&env, NOW + 2_000), Wake::Light);
        *env.sessions.borrow_mut() = Some(vec![info("s1", "claude-code", None)]);
        assert_eq!(m.wake(&env, NOW + 4_000), Wake::Reported);
        assert_eq!(env.probe_calls.get(), 1);
    }

    #[test]
    fn a_change_of_codex_app_forces_a_full_pass() {
        let env = Fake::new(Vec::new());
        let mut m = Monitor::new();
        m.wake(&env, NOW);
        env.app.set(AppRunning { codex_app: true, ..AppRunning::default() });
        assert_eq!(m.wake(&env, NOW + 2_000), Wake::Reported);
        assert!(env.posted.borrow()[1].app_running.codex_app);
        assert_eq!(m.wake(&env, NOW + 4_000), Wake::Light);
        env.app.set(AppRunning::default());
        assert_eq!(m.wake(&env, NOW + 6_000), Wake::Reported);
    }

    #[test]
    fn an_unreachable_bridge_or_a_refused_post_is_retried_soon_and_the_startup_resolution_stays() {
        let env = Fake::new(vec![info("s1", "claude-code", None)]);
        *env.sessions.borrow_mut() = None;
        let mut m = Monitor::new();
        assert_eq!(m.wake(&env, NOW), Wake::BridgeDown);
        assert_eq!(m.next_wake_at(), NOW + 3_000);
        *env.sessions.borrow_mut() = Some(vec![info("s1", "claude-code", None)]);
        env.post_ok.set(false);
        assert_eq!(m.wake(&env, NOW + 3_000), Wake::PostFailed);
        assert_eq!(m.next_wake_at(), NOW + 6_000);
        assert!(m.is_resolving_initial_live_sessions);
        env.post_ok.set(true);
        assert_eq!(m.wake(&env, NOW + 6_000), Wake::Reported);
        assert!(!m.is_resolving_initial_live_sessions);
    }

    #[test]
    fn a_non_authoritative_probe_keeps_the_two_second_startup_cadence() {
        let mut env = Fake::new(vec![info("s1", "claude-code", None)]);
        env.authoritative = false;
        let mut m = Monitor::new();
        assert_eq!(m.wake(&env, NOW), Wake::Reported);
        assert!(m.is_resolving_initial_live_sessions);
        assert_eq!(m.wake(&env, NOW + 2_000), Wake::Reported);
        assert_eq!(m.wake(&env, NOW + 4_000), Wake::Reported);
    }

    #[test]
    fn only_hook_managed_sessions_report_a_pid() {
        let env = Fake::new(vec![info("s1", "claude-code", Some(10)), info("found-claude-77", "claude-code", Some(77))]);
        let mut m = Monitor::new();
        m.wake(&env, NOW);
        let posted = env.posted.borrow();
        assert_eq!(posted[0].session_pids.get("s1"), Some(&10));
        assert!(!posted[0].session_pids.contains_key("found-claude-77"));
    }

    #[test]
    fn the_session_list_parses_rows_and_skips_what_does_not_fit() {
        let body = serde_json::json!({ "sessions": [
            { "sessionId": "a", "agent": "codex", "status": "IDLE", "startedAt": 1, "lastEventAt": 2, "totalTasksCompleted": 0 },
            { "nonsense": true }
        ] })
        .to_string();
        let rows = parse_sessions(&body);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_id, "a");
        assert!(parse_sessions("not json").is_empty());
        assert!(parse_sessions("{}").is_empty());
    }

    #[test]
    fn tools_without_a_scanner_are_not_aged_out() {
        let missing = tools_not_scanned_from(&[AgentTool::ClaudeCode, AgentTool::Codex]);
        assert!(!missing.contains(&AgentTool::Codex));
        assert!(missing.contains(&AgentTool::Qoder));
        assert_eq!(missing.len(), AgentTool::ALL.len() - 2);
        assert!(tools_not_scanned_from(&AgentTool::ALL).is_empty());
    }

    #[test]
    fn bundle_identifiers_tell_which_desktop_apps_run() {
        let app = app_running_from_bundle_ids(["com.apple.finder", "com.openai.codex", "com.conductor.app", "com.todesktop.230313mzl4w4u92"]);
        assert_eq!(app, AppRunning { codex_app: true, conductor: true, cursor: true, ..AppRunning::default() });
        let app = app_running_from_bundle_ids(["com.anthropic.claudefordesktop", "ai.opencode.desktop"]);
        assert_eq!(app, AppRunning { claude_desktop: true, open_code_desktop: true, ..AppRunning::default() });
        assert_eq!(app_running_from_bundle_ids(["com.openai.codex.helper"]), AppRunning::default());
    }

    fn proc(name: &str, path: &str) -> (String, String) {
        (name.to_string(), path.to_string())
    }

    #[test]
    fn the_process_list_tells_desktop_apps_from_the_command_line_agents() {
        let cli = [
            proc("claude.exe", "C:\\Users\\me\\.local\\bin\\claude.exe"),
            proc("codex.exe", "C:\\Users\\me\\AppData\\Roaming\\npm\\node_modules\\@openai\\codex\\vendor\\codex.exe"),
            proc("opencode.exe", "C:\\Users\\me\\.opencode\\bin\\opencode.exe"),
            proc("cursor-agent.exe", "cursor-agent.exe"),
        ];
        assert_eq!(app_running_from_processes(&cli), AppRunning::default());
        let desktop = [
            proc("Codex.exe", "C:\\Program Files\\WindowsApps\\OpenAI.Codex_1.0_x64__abc\\app\\Codex.exe"),
            proc("claude.exe", "C:\\Users\\me\\AppData\\Local\\AnthropicClaude\\app-1.0\\claude.exe"),
            proc("OpenCode.exe", "C:\\Users\\me\\AppData\\Local\\Programs\\opencode\\OpenCode.exe"),
            proc("Conductor.exe", "Conductor.exe"),
            proc("Cursor.exe", "Cursor.exe"),
        ];
        assert_eq!(app_running_from_processes(&desktop), AppRunning { codex_app: true, claude_desktop: true, open_code_desktop: true, conductor: true, cursor: true });
        // a name without a readable path is not taken for a desktop app of a program that is also a command-line agent
        assert_eq!(app_running_from_processes(&[proc("claude.exe", "claude.exe"), proc("codex.exe", "codex.exe")]), AppRunning::default());
    }
}
