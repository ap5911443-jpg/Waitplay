// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Does the frontmost application already show this session's terminal?
//!
//! Port of `Sources/OpenIslandApp/ForegroundTerminalSessionProbe.swift`. On macOS the frontmost bundle identifier decides which
//! terminal is asked (Ghostty, Terminal.app, iTerm2: the focused terminal id / tty over AppleScript, 1 s deadline) and the answer is
//! compared with the jump target's terminal session id / tty. Both inputs are injectable, as in Swift. On Windows there is no tab to ask
//! for: the foreground window (`GetForegroundWindow`) belongs to a process, and the session is "in front" when that process hosts the
//! agent (the foreground process is the agent's process or one of its ancestors) or, for a terminal / editor host, when the window title
//! carries the session's pane title or workspace name.

#[cfg(any(windows, test))]
use crate::terminal_probe::{is_terminal_host_stem, ProcessTree};
#[cfg(any(windows, test))]
use waitplay_core::process_monitoring::supported_terminal_app;
#[cfg(any(windows, test))]
use waitplay_core::session_state::AgentSession;
use waitplay_core::session_state::JumpTarget;

const FIELD_SEPARATOR: char = '\u{1f}';

type FrontmostBundleIdentifierProvider = Box<dyn Fn() -> Option<String> + Send + Sync>;
type AppleScriptRunner = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// `ForegroundTerminalSessionProbe`: returns `true` when the provided session already owns the focused surface of the current frontmost
/// terminal app.
pub struct ForegroundTerminalSessionProbe {
    frontmost_bundle_identifier_provider: FrontmostBundleIdentifierProvider,
    apple_script_runner: AppleScriptRunner,
}

impl ForegroundTerminalSessionProbe {
    pub fn new(
        frontmost_bundle_identifier_provider: impl Fn() -> Option<String> + Send + Sync + 'static,
        apple_script_runner: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    ) -> ForegroundTerminalSessionProbe {
        ForegroundTerminalSessionProbe {
            frontmost_bundle_identifier_provider: Box::new(frontmost_bundle_identifier_provider),
            apple_script_runner: Box::new(apple_script_runner),
        }
    }

    /// The probe with the live inputs: `NSWorkspace.shared.frontmostApplication` and `osascript`.
    #[cfg(target_os = "macos")]
    pub fn live() -> ForegroundTerminalSessionProbe {
        ForegroundTerminalSessionProbe::new(
            || objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().and_then(|app| app.bundleIdentifier()).map(|id| id.to_string()),
            crate::terminal_probe::run_apple_script,
        )
    }

    #[cfg(any(windows, test))]
    pub fn matches_session(&self, session: &AgentSession) -> bool {
        self.matches_jump_target(session.jump_target.as_ref())
    }

        pub fn matches_jump_target(&self, jump_target: Option<&JumpTarget>) -> bool {
        let Some(jump_target) = jump_target else {
            return false;
        };
        let Some(frontmost_bundle_identifier) = (self.frontmost_bundle_identifier_provider)() else {
            return false;
        };

        match frontmost_bundle_identifier.as_str() {
            "com.mitchellh.ghostty" => {
                let Some(focused_terminal_id) = self.ghostty_focused_terminal_id() else {
                    return false;
                };
                let Some(session_terminal_id) = non_empty(jump_target.terminal_session_id.as_deref()) else {
                    return false;
                };
                focused_terminal_id == session_terminal_id
            }

            "com.apple.Terminal" => {
                let Some(focused_tty) = normalized_tty(self.terminal_focused_tty().as_deref()) else {
                    return false;
                };
                let Some(session_tty) = normalized_tty(jump_target.terminal_tty.as_deref()) else {
                    return false;
                };
                focused_tty == session_tty
            }

            "com.googlecode.iterm2" => {
                let focused_session = self.iterm_focused_session();

                if let (Some(focused_session_id), Some(session_terminal_id)) = (
                    focused_session.as_ref().and_then(|(id, _)| id.as_deref()),
                    non_empty(jump_target.terminal_session_id.as_deref()),
                ) {
                    if focused_session_id == session_terminal_id {
                        return true;
                    }
                }

                if let (Some(focused_tty), Some(session_tty)) =
                    (normalized_tty(focused_session.as_ref().and_then(|(_, tty)| tty.as_deref())), normalized_tty(jump_target.terminal_tty.as_deref()))
                {
                    if focused_tty == session_tty {
                        return true;
                    }
                }

                false
            }

            _ => false,
        }
    }

    fn run(&self, script: &str) -> Option<String> {
        non_empty((self.apple_script_runner)(script).ok().as_deref())
    }

    fn ghostty_focused_terminal_id(&self) -> Option<String> {
        self.run(
            r#"tell application "Ghostty"
    if not (it is running) then return ""
    return id of focused terminal of selected tab of front window as text
end tell"#,
        )
    }

    fn terminal_focused_tty(&self) -> Option<String> {
        self.run(
            r#"tell application "Terminal"
    if not (it is running) then return ""
    return tty of selected tab of front window as text
end tell"#,
        )
    }

    /// (session id, tty) of the current iTerm2 session.
    fn iterm_focused_session(&self) -> Option<(Option<String>, Option<String>)> {
        let script = format!(
            r#"tell application "iTerm"
    if not (it is running) then return ""
    tell current session of current window
        return (id as text) & "{FIELD_SEPARATOR}" & (tty as text)
    end tell
end tell"#
        );

        let output = self.run(&script)?;
        let values: Vec<&str> = output.split(FIELD_SEPARATOR).collect();
        Some((values.first().and_then(|v| non_empty(Some(v))), values.get(1).and_then(|v| non_empty(Some(v)))))
    }
}

fn non_empty(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn normalized_tty(value: Option<&str>) -> Option<String> {
    let trimmed = non_empty(value)?;
    Some(if trimmed.starts_with("/dev/") { trimmed } else { format!("/dev/{trimmed}") })
}

// ── Windows: the foreground window and its process ancestry ────────────────────────────────────────────────────────────────────

/// The window in front: its process and its title.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForegroundWindow {
    pub pid: u32,
    pub title: String,
}

/// Whether the foreground window is the session's place. `agent_pid` is the agent's process when known: the window matches when its
/// process is the agent itself, or a terminal / editor host above the agent in the process tree. Without that, a terminal / editor host
/// window matches when its title carries the target's pane title or workspace name (and the target's terminal app is not another one).
#[cfg(any(windows, test))]
pub fn foreground_window_matches(target: Option<&JumpTarget>, agent_pid: Option<u32>, foreground: &ForegroundWindow, tree: &ProcessTree) -> bool {
    if foreground.pid == 0 {
        return false;
    }
    if let Some(agent_pid) = agent_pid {
        if foreground.pid == agent_pid {
            return true;
        }
    }

    let foreground_stem = tree.stem_of(foreground.pid);
    if !foreground_stem.is_some_and(is_terminal_host_stem) {
        return false;
    }

    if let Some(agent_pid) = agent_pid {
        if tree.ancestors(agent_pid).contains(&foreground.pid) {
            return true;
        }
    }

    let Some(target) = target else {
        return false;
    };

    // a target recorded for Windows Terminal is not in front just because an editor's title carries the same folder name
    let wanted_app = supported_terminal_app(Some(&target.terminal_app)).map(str::to_string).or_else(|| {
        let recorded = target.terminal_app.trim();
        (!recorded.is_empty() && !recorded.eq_ignore_ascii_case("unknown")).then(|| recorded.to_string())
    });
    let foreground_app = foreground_stem.map(|stem| stem.trim_end_matches("-gui")).and_then(|stem| supported_terminal_app(Some(stem.strip_suffix("64").unwrap_or(stem))));
    if let (Some(wanted), Some(actual)) = (wanted_app, foreground_app) {
        if !wanted.eq_ignore_ascii_case(actual) {
            return false;
        }
    }

    let title = foreground.title.to_lowercase();
    if title.is_empty() {
        return false;
    }
    [target.pane_title.as_str(), target.workspace_name.as_str()]
        .iter()
        .filter_map(|needle| non_empty(Some(needle)))
        .any(|needle| title.contains(&needle.to_lowercase()))
}

/// The foreground window right now (`GetForegroundWindow` -> its process id and title).
#[cfg(windows)]
fn foreground_window() -> Option<ForegroundWindow> {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let length = GetWindowTextLengthW(hwnd);
        let title = if length > 0 {
            let mut buffer = vec![0u16; length as usize + 1];
            let got = GetWindowTextW(hwnd, &mut buffer);
            String::from_utf16_lossy(&buffer[..got.max(0) as usize])
        } else {
            String::new()
        };
        Some(ForegroundWindow { pid, title })
    }
}

#[cfg(windows)]
fn live_matches(target: Option<&JumpTarget>, agent_pid: Option<u32>) -> bool {
    let Some(foreground) = foreground_window() else {
        return false;
    };
    let Some(tree) = crate::terminal_probe::capture_process_tree() else {
        return false;
    };
    foreground_window_matches(target, agent_pid, &foreground, &tree)
}

/// `matches(jumpTarget:)` against the live foreground.
#[cfg(any(windows, test))]
pub fn matches_jump_target(target: Option<&JumpTarget>) -> bool {
    #[cfg(target_os = "macos")]
    {
        ForegroundTerminalSessionProbe::live().matches_jump_target(target)
    }
    #[cfg(windows)]
    {
        target.is_some() && live_matches(target, None)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = target;
        false
    }
}

// ── which sessions the user is looking at right now (`suppressFrontmostNotifications`) ───────────────────────────────────────────

/// One session the island may announce: its handle id, resolved jump target, agent process and whether its own terminal window is
/// the window in front.
pub struct Candidate<'a> {
    pub id: &'a str,
    pub target: Option<&'a JumpTarget>,
    /// The agent's process; only the Windows foreground check reads it.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub pid: u32,
    pub window_in_front: bool,
}

/// How long an answer of the AppleScript probe is used before it is asked again.
#[cfg(target_os = "macos")]
const ANSWER_FRESH_MS: i64 = 1_500;

/// macOS: the last answers of the probe per session (`id` to answer time and answer) and the sessions being asked right now. The
/// probe runs AppleScript (up to a second), so it never runs where the island decides: a worker asks, the next decision reads.
#[cfg(target_os = "macos")]
static ANSWERS: std::sync::Mutex<Option<std::collections::HashMap<String, (i64, bool)>>> = std::sync::Mutex::new(None);
#[cfg(target_os = "macos")]
static ASKING: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
impl ForegroundTerminalSessionProbe {
    /// Whether the frontmost application is one this probe can ask for its focused tab (Ghostty, Terminal.app, iTerm2). For any other
    /// application (an editor, Warp, ...) the probe's "no" says nothing.
    pub fn can_tell_tabs(&self) -> bool {
        matches!((self.frontmost_bundle_identifier_provider)().as_deref(), Some("com.mitchellh.ghostty" | "com.apple.Terminal" | "com.googlecode.iterm2"))
    }
}

/// The sessions the user is looking at: the ones whose terminal the foreground shows. This is where Open Island's
/// `ForegroundTerminalSessionProbe.matches(session:)` decides whether a finished session is announced.
/// * macOS: a session whose own window is in front is in front itself unless the terminal in front is one that can name its focused
///   tab (Ghostty, Terminal.app, iTerm2): then only the session in that tab is. The tab is asked on a worker thread; until the
///   first answer arrives the window decides.
/// * Windows: a session whose own window is in front, or one the foreground window hosts (see [`foreground_window_matches`]).
pub fn sessions_in_front(candidates: &[Candidate]) -> std::collections::HashSet<String> {
    #[cfg(target_os = "macos")]
    {
        mac_sessions_in_front(candidates)
    }
    #[cfg(windows)]
    {
        windows_sessions_in_front(candidates)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        candidates.iter().filter(|c| c.window_in_front).map(|c| c.id.to_string()).collect()
    }
}

#[cfg(windows)]
fn windows_sessions_in_front(candidates: &[Candidate]) -> std::collections::HashSet<String> {
    let mut front: std::collections::HashSet<String> = candidates.iter().filter(|c| c.window_in_front).map(|c| c.id.to_string()).collect();
    // the hosting application is looked up once for all sessions
    let others: Vec<&Candidate> = candidates.iter().filter(|c| !c.window_in_front && c.target.is_some()).collect();
    if others.is_empty() {
        return front;
    }
    let (Some(foreground), Some(tree)) = (foreground_window(), crate::terminal_probe::capture_process_tree()) else { return front };
    for c in others {
        if foreground_window_matches(c.target, (c.pid != 0).then_some(c.pid), &foreground, &tree) {
            front.insert(c.id.to_string());
        }
    }
    front
}

#[cfg(target_os = "macos")]
fn mac_sessions_in_front(candidates: &[Candidate]) -> std::collections::HashSet<String> {
    let probe = ForegroundTerminalSessionProbe::live();
    let asks_tabs = candidates.iter().any(|c| c.window_in_front && c.target.is_some()) && probe.can_tell_tabs();
    let now = waitplay_core::now_ms();
    let mut front = std::collections::HashSet::new();
    for c in candidates.iter().filter(|c| c.window_in_front) {
        let Some(target) = c.target.filter(|_| asks_tabs) else {
            front.insert(c.id.to_string());
            continue;
        };
        let known = ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(c.id).copied());
        if known.is_none_or(|(at, _)| now - at > ANSWER_FRESH_MS) {
            ask_in_background(c.id, target.clone());
        }
        // no answer yet: the window decides
        if known.is_none_or(|(_, answer)| answer) {
            front.insert(c.id.to_string());
        }
    }
    front
}

#[cfg(target_os = "macos")]
fn ask_in_background(id: &str, target: JumpTarget) {
    {
        let mut asking = ASKING.lock().unwrap_or_else(|e| e.into_inner());
        if !asking.get_or_insert_with(Default::default).insert(id.to_string()) {
            return;
        }
    }
    let id = id.to_string();
    let name = id.clone();
    let spawned = std::thread::Builder::new().name("wp-foreground".into()).spawn(move || {
        let answer = ForegroundTerminalSessionProbe::live().matches_jump_target(Some(&target));
        ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(id.clone(), (waitplay_core::now_ms(), answer));
        ASKING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).remove(&id);
    });
    if spawned.is_err() {
        ASKING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).remove(&name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jump(app: &str, workspace: &str, pane: &str) -> JumpTarget {
        JumpTarget::new(app, workspace, pane)
    }

    fn probe(bundle: &'static str, answer: &'static str) -> ForegroundTerminalSessionProbe {
        ForegroundTerminalSessionProbe::new(move || Some(bundle.to_string()), move |_| Ok(answer.to_string()))
    }

    #[test]
    fn sessions_in_front_follow_the_window_in_front() {
        let target = jump("Ghostty", "proj", "x");
        let candidates = [
            Candidate { id: "front", target: None, pid: 0, window_in_front: true },
            Candidate { id: "away", target: None, pid: 0, window_in_front: false },
            Candidate { id: "away-with-target", target: Some(&target), pid: 0, window_in_front: false },
        ];
        let front = sessions_in_front(&candidates);
        assert!(front.contains("front"));
        assert!(!front.contains("away"));
        assert!(!front.contains("away-with-target"), "a window that is not in front never counts for a target the foreground does not host");
    }

    #[test]
    fn matches_ghostty_frontmost_terminal_by_session_id() {
        let probe = probe("com.mitchellh.ghostty", "ghostty-frontmost");
        let mut target = jump("Ghostty", "open-island", "codex ~/open-island");
        target.terminal_session_id = Some("ghostty-frontmost".into());

        assert!(probe.matches_jump_target(Some(&target)));
    }

    #[test]
    fn matches_terminal_frontmost_tab_by_tty() {
        let probe = probe("com.apple.Terminal", "ttys001");
        let mut target = jump("Terminal", "open-island", "codex ~/open-island");
        target.terminal_tty = Some("/dev/ttys001".into());

        assert!(probe.matches_jump_target(Some(&target)));
    }

    #[test]
    fn matches_iterm_frontmost_session_by_tty_fallback() {
        let probe = probe("com.googlecode.iterm2", "different-session\u{1f}/dev/ttys002");
        let mut target = jump("iTerm", "open-island", "codex ~/open-island");
        target.terminal_session_id = Some("tracked-session".into());
        target.terminal_tty = Some("/dev/ttys002".into());

        assert!(probe.matches_jump_target(Some(&target)));
    }

    #[test]
    fn returns_false_for_unsupported_frontmost_app() {
        let probe = probe("com.example.Editor", "");
        let mut target = jump("Ghostty", "open-island", "codex ~/open-island");
        target.terminal_session_id = Some("ghostty-frontmost".into());

        assert!(!probe.matches_jump_target(Some(&target)));
    }

    #[test]
    fn matches_iterm_frontmost_session_by_session_id() {
        let probe = probe("com.googlecode.iterm2", "tracked-session\u{1f}/dev/ttys009");
        let mut target = jump("iTerm", "open-island", "codex");
        target.terminal_session_id = Some("tracked-session".into());

        assert!(probe.matches_jump_target(Some(&target)));
    }

    #[test]
    fn a_failing_script_or_a_missing_target_never_matches() {
        let failing = ForegroundTerminalSessionProbe::new(|| Some("com.apple.Terminal".to_string()), |_| Err("AppleScript probe timed out.".to_string()));
        let mut target = jump("Terminal", "w", "p");
        target.terminal_tty = Some("ttys001".into());
        assert!(!failing.matches_jump_target(Some(&target)));
        assert!(!probe("com.apple.Terminal", "ttys001").matches_jump_target(None));
        let no_frontmost = ForegroundTerminalSessionProbe::new(|| None, |_| Ok("ttys001".to_string()));
        assert!(!no_frontmost.matches_jump_target(Some(&target)));
    }

    #[test]
    fn matches_session_uses_the_sessions_jump_target() {
        let probe = probe("com.apple.Terminal", "/dev/ttys001");
        let mut session = AgentSession::new("s", "Codex · w", waitplay_core::session_state::AgentTool::Codex, waitplay_core::session_state::SessionPhase::Running, "", 0);
        assert!(!probe.matches_session(&session));
        let mut target = jump("Terminal", "w", "p");
        target.terminal_tty = Some("ttys001".into());
        session.jump_target = Some(target);
        assert!(probe.matches_session(&session));
    }

    // ── Windows foreground matching (pure) ───────────────────────────────────────────────────────────────────────────────────────

    fn tree() -> ProcessTree {
        // WindowsTerminal(20) -> pwsh(30) -> node(40); Code(50) -> pwsh(60) -> node(70); explorer(10)
        ProcessTree::from_entries([
            (10, 4, "explorer".to_string()),
            (20, 10, "windowsterminal".to_string()),
            (30, 20, "pwsh".to_string()),
            (40, 30, "node".to_string()),
            (50, 10, "code".to_string()),
            (60, 50, "pwsh".to_string()),
            (70, 60, "node".to_string()),
        ])
    }

    fn window(pid: u32, title: &str) -> ForegroundWindow {
        ForegroundWindow { pid, title: title.to_string() }
    }

    #[test]
    fn the_terminal_hosting_the_agent_is_the_foreground_session() {
        let target = jump("Windows Terminal", "app", "codex");
        assert!(foreground_window_matches(Some(&target), Some(40), &window(20, "unrelated"), &tree()));
        assert!(foreground_window_matches(None, Some(70), &window(50, ""), &tree()));
        assert!(!foreground_window_matches(Some(&target), Some(40), &window(50, "unrelated"), &tree()));
    }

    #[test]
    fn the_agent_process_itself_in_front_matches() {
        assert!(foreground_window_matches(None, Some(40), &window(40, ""), &tree()));
    }

    #[test]
    fn a_host_window_title_with_the_pane_title_or_workspace_matches() {
        let target = jump("Windows Terminal", "my-app", "Claude e45d5e87");
        assert!(foreground_window_matches(Some(&target), None, &window(20, "Claude e45d5e87 - cmd"), &tree()));
        assert!(foreground_window_matches(Some(&target), None, &window(20, "C:\\work\\MY-APP"), &tree()));
        assert!(!foreground_window_matches(Some(&target), None, &window(20, "something else"), &tree()));
        assert!(!foreground_window_matches(Some(&target), None, &window(20, ""), &tree()));
    }

    #[test]
    fn a_title_only_counts_for_a_terminal_or_editor_host_of_the_right_app() {
        let target = jump("Windows Terminal", "my-app", "x");
        // explorer shows the folder name too but is not a terminal
        assert!(!foreground_window_matches(Some(&target), None, &window(10, "my-app"), &tree()));
        // the editor is a host, but the target was recorded for Windows Terminal
        assert!(!foreground_window_matches(Some(&target), None, &window(50, "my-app - Visual Studio Code"), &tree()));
        let editor = jump("VS Code", "my-app", "x");
        assert!(foreground_window_matches(Some(&editor), None, &window(50, "my-app - Visual Studio Code"), &tree()));
        // an unrecorded terminal accepts any host
        let unknown = jump("Unknown", "my-app", "x");
        assert!(foreground_window_matches(Some(&unknown), None, &window(50, "my-app - Visual Studio Code"), &tree()));
    }

    #[test]
    fn no_foreground_window_or_target_never_matches() {
        assert!(!foreground_window_matches(None, None, &window(20, "x"), &tree()));
        assert!(!foreground_window_matches(Some(&jump("Windows Terminal", "x", "x")), Some(40), &window(0, "x"), &tree()));
    }

    #[cfg(windows)]
    #[test]
    fn the_live_foreground_probe_does_not_panic() {
        let target = jump("Windows Terminal", "definitely-not-a-folder-9f3a", "definitely-not-a-title-9f3a");
        assert!(!matches_jump_target(Some(&target)));
        assert!(!matches_jump_target(None));
    }
}
