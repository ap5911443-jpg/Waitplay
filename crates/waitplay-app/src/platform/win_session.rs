//! Windows: the window and tab a session belongs to, and bringing them to the front. The decisions are `crate::jump::win_tabs` (pure);
//! this is the part that asks the system: the process list with creation times, other processes' environments (`WT_SESSION`), the
//! title of an agent's console, the tab strip of Windows Terminal (UI Automation) and the windows of an IDE.
//!
//! A click on "Jump to this session" ends in one of three ways, never in some other window by accident:
//! * `Exact`: the window (and for Windows Terminal the tab) of the session is in front;
//! * `Partial`: the right window is in front but the tab could not be told from the others (the message says why);
//! * `Missing`: the session's place was not found (the terminal was closed, several terminals fit and nothing tells them apart).

use super::*;
use crate::jump::win_tabs::{self, Basis, Proc, TermWindow};
use waitplay_core::session_state::JumpTarget;
use waitplay_core::term_env::TermEnv;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Console::{AttachConsole, FreeConsole, GetConsoleTitleW, GetConsoleWindow};
use windows::Win32::System::Threading::{GetProcessTimes, PROCESS_ACCESS_RIGHTS};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindow, GW_OWNER, SW_RESTORE};

/// The window class of a Windows Terminal window.
const WT_CLASS: &str = "CASCADIA_HOSTING_WINDOW_CLASS";
/// The hidden window of a console that runs in a terminal tab; Windows Terminal makes its own window the owner of it.
const PSEUDO_CLASS: &str = "PseudoConsoleWindow";

/// What a session reports about where it runs.
pub struct JumpRequest {
    pub id: String,
    pub agent: String,
    pub pid: u32,
    pub cwd: String,
    pub term_env: TermEnv,
    pub target: Option<JumpTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JumpKind {
    Exact,
    Partial,
    Missing,
}

pub struct Outcome {
    pub kind: JumpKind,
    /// What happened, for the log and (unless `Exact`) the notch.
    pub message: String,
    /// The window that was brought forward (`NO_WINDOW` for `Missing`).
    pub window: WindowId,
}

impl Outcome {
    fn exact(message: impl Into<String>, window: WindowId) -> Outcome {
        Outcome { kind: JumpKind::Exact, message: message.into(), window }
    }
    fn partial(message: impl Into<String>, window: WindowId) -> Outcome {
        Outcome { kind: JumpKind::Partial, message: message.into(), window }
    }
    fn missing(message: impl Into<String>) -> Outcome {
        Outcome { kind: JumpKind::Missing, message: message.into(), window: NO_WINDOW }
    }
}

// ----------------------------------------------------------------------------------------------------------------- the system's facts

fn creation_time(pid: u32) -> u64 {
    // SAFETY: a query handle that is closed again; the FILETIMEs are plain out values
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return 0 };
        let (mut created, mut exited, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let ok = GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(h);
        if ok { (created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64 } else { 0 }
    }
}

/// Every process with its creation time.
fn procs() -> Vec<Proc> {
    snapshot().into_iter().map(|(pid, ppid, stem)| Proc { pid, ppid, stem, created: creation_time(pid) }).collect()
}

#[repr(C)]
struct ProcessBasicInformation {
    exit_status: i32,
    peb: usize,
    affinity: usize,
    base_priority: i32,
    pid: usize,
    parent_pid: usize,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(process: HANDLE, class: u32, info: *mut c_void, len: u32, returned: *mut u32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn ReadProcessMemory(process: HANDLE, base: *const c_void, buf: *mut c_void, size: usize, read: *mut usize) -> i32;
}

/// The environment block of a process of this user (`NAME=value` entries as UTF-16, NUL separated); `None` when it cannot be read
/// (another user's or elevated process, a 32-bit process, one that just exited).
fn environment(pid: u32) -> Option<Vec<u16>> {
    // PROCESS_QUERY_INFORMATION | PROCESS_VM_READ
    const ACCESS: u32 = 0x0400 | 0x0010;
    // offsets in the 64-bit PEB and RTL_USER_PROCESS_PARAMETERS (stable since Windows 10)
    const PEB_PARAMETERS: usize = 0x20;
    const PARAMETERS_ENVIRONMENT: usize = 0x80;
    const PARAMETERS_ENVIRONMENT_SIZE: usize = 0x3F0;
    const MAX_BYTES: usize = 512 * 1024;
    if !cfg!(target_pointer_width = "64") {
        return None;
    }
    // SAFETY: the process handle is closed before returning; every read is bounded by the sizes passed and checked for success
    unsafe {
        let h = OpenProcess(PROCESS_ACCESS_RIGHTS(ACCESS), false, pid).ok()?;
        let read = |addr: usize, buf: *mut c_void, size: usize| -> bool {
            let mut got = 0usize;
            ReadProcessMemory(h, addr as *const c_void, buf, size, &mut got) != 0 && got == size
        };
        let result = (|| {
            let mut info = std::mem::zeroed::<ProcessBasicInformation>();
            let status = NtQueryInformationProcess(h, 0, &mut info as *mut _ as *mut c_void, std::mem::size_of::<ProcessBasicInformation>() as u32, std::ptr::null_mut());
            if status < 0 || info.peb == 0 {
                return None;
            }
            let (mut params, mut env, mut size) = (0usize, 0usize, 0usize);
            if !read(info.peb + PEB_PARAMETERS, &mut params as *mut _ as *mut c_void, 8) || params == 0 {
                return None;
            }
            if !read(params + PARAMETERS_ENVIRONMENT, &mut env as *mut _ as *mut c_void, 8) || env == 0 {
                return None;
            }
            if !read(params + PARAMETERS_ENVIRONMENT_SIZE, &mut size as *mut _ as *mut c_void, 8) || size == 0 || size > MAX_BYTES {
                return None;
            }
            let mut block = vec![0u16; size / 2];
            read(env, block.as_mut_ptr() as *mut c_void, block.len() * 2).then_some(block)
        })();
        let _ = CloseHandle(h);
        result
    }
}

fn env_var(pid: u32, name: &str) -> Option<String> {
    win_tabs::env_in_block(&environment(pid)?, name)
}

/// The live processes whose environment has `name` = `value` (the shell and everything it started in one Windows Terminal tab).
fn processes_with_env(procs: &[Proc], name: &str, value: &str) -> Vec<u32> {
    procs
        .iter()
        .filter(|p| p.pid > 4)
        .filter(|p| env_var(p.pid, name).is_some_and(|v| v.eq_ignore_ascii_case(value)))
        .map(|p| p.pid)
        .collect()
}

/// What the console of a process says about its tab: the title the agent set (Windows Terminal shows the same text on the tab), its
/// pseudo console window and the terminal window that owns that (set by Windows Terminal, so exact even when one terminal process has
/// several windows).
struct ConsoleFacts {
    title: String,
    pseudo: WindowId,
    owner: WindowId,
}

/// Attaching to another console is a state of the whole process, hence the lock; a process that has a console of its own (started from
/// a terminal) cannot attach to another one and answers `None`, as does one without a console.
fn console_facts(pid: u32) -> Option<ConsoleFacts> {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: plain console calls; the attachment is undone before the lock is released
    unsafe {
        if !GetConsoleWindow().0.is_null() {
            return None;
        }
        AttachConsole(pid).ok()?;
        let pseudo = GetConsoleWindow();
        let mut buf = [0u16; 2048];
        let n = GetConsoleTitleW(&mut buf) as usize;
        let owner = if pseudo.0.is_null() { HWND::default() } else { GetWindow(pseudo, GW_OWNER).unwrap_or_default() };
        let _ = FreeConsole();
        Some(ConsoleFacts { title: String::from_utf16_lossy(&buf[..n.min(buf.len())]), pseudo: id_of(pseudo), owner: id_of(owner) })
    }
}

/// The console hosts (process id, creation time) of the tabs of terminal window `owner`: each has a pseudo console window owned by it.
fn console_hosts(owner: WindowId) -> Vec<(u32, u64)> {
    let mut out = Vec::new();
    each_window(|h| {
        if class_of(h) == PSEUDO_CLASS && unsafe { GetWindow(h, GW_OWNER) }.is_ok_and(|o| id_of(o) == owner) {
            let pid = window_pid(id_of(h));
            out.push((pid, creation_time(pid)));
        }
        true
    });
    out
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: the buffer is passed as a slice
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// The visible or minimised top-level windows of process `pid` (of a given class), front to back.
fn windows_of(pid: u32, class: Option<&str>) -> Vec<WindowId> {
    let mut out = Vec::new();
    each_window(|h| {
        let id = id_of(h);
        let shown = unsafe { IsWindowVisible(h) }.as_bool() || unsafe { IsIconic(h) }.as_bool();
        if shown && window_pid(id) == pid {
            let fits = match class {
                Some(c) => class_of(h) == c,
                None => (unsafe { GetWindowTextLengthW(h) }) > 0,
            };
            if fits {
                out.push(id);
            }
        }
        true
    });
    out
}

/// The titled, visible or minimised windows of every process whose executable stem is one of `stems`, front to back, with their titles.
fn windows_of_stems(stems: &[&str]) -> Vec<(WindowId, String)> {
    let mut out = Vec::new();
    each_window(|h| {
        let shown = unsafe { IsWindowVisible(h) }.as_bool() || unsafe { IsIconic(h) }.as_bool();
        if shown && unsafe { GetWindowTextLengthW(h) } > 0 && process_stem(window_pid(id_of(h))).is_some_and(|s| stems.contains(&s.as_str())) {
            out.push((id_of(h), window_title(h)));
        }
        true
    });
    out
}

fn restore(window: WindowId) {
    // SAFETY: a window-manager call on a handle that was just enumerated
    unsafe {
        let _ = ShowWindow(hwnd(window), SW_RESTORE);
    }
}

fn pause(ms: u64) {
    std::thread::sleep(std::time::Duration::from_millis(ms));
}

// -------------------------------------------------------------------------------------------------------------------- finding the agent

enum Located {
    /// A live process of the session.
    Found(u32),
    /// The session names a process or terminal, and none is alive any more.
    Gone,
    /// Several agents of that program run and nothing says which is this one.
    Several(usize),
    /// Nothing is known about where it runs.
    Unknown,
}

/// The program names of an agent that has no terminal of its own (an editor's agent): the IDE and its stems.
fn ide_stems(agent: &str) -> Option<&'static [&'static str]> {
    let lower = agent.to_lowercase();
    // Cline and Kilo have no window of their own either, they live in the editor named first that is running
    let names = agent_process_names(&lower)?;
    names.iter().any(|n| matches!(*n, "antigravity ide" | "antigravity" | "cursor" | "code")).then_some(names)
}

/// The agent process that belongs to the session: the one the hook reported while it lives (and is the one in the Windows Terminal
/// tab with the session's `WT_SESSION`), else any process of that tab, else (the old OMP extension, no process reported) the process its
/// terminal registry names, else the only agent of that program that is running.
fn locate(req: &JumpRequest, procs: &[Proc]) -> Located {
    let wt = req.term_env.get("wtSession").map(String::as_str);
    // the id of an agent that runs inside WSL is a Linux process id: it names nothing here
    let in_wsl = req.term_env.contains_key("wslDistro");
    let alive = |pid: u32| pid != 0 && !in_wsl && procs.iter().any(|p| p.pid == pid);
    // a recycled process id would send the jump to somebody else's terminal: the process must still be in the session's tab. A process
    // whose environment cannot be read (elevated) counts when it sits under a Windows Terminal.
    let in_tab = |pid: u32, w: &str| match env_var(pid, "WT_SESSION") {
        Some(v) => v.eq_ignore_ascii_case(w),
        None => win_tabs::ancestor_with_stem(procs, pid, &["windowsterminal"]).is_some(),
    };
    if alive(req.pid) && wt.is_none_or(|w| in_tab(req.pid, w)) {
        return Located::Found(req.pid);
    }
    if let Some(w) = wt {
        if let Some(pid) = processes_with_env(procs, "WT_SESSION", w).into_iter().min_by_key(|&p| procs.iter().find(|x| x.pid == p).map_or(0, |x| x.created)) {
            return Located::Found(pid);
        }
        return Located::Gone;
    }
    if req.pid != 0 {
        return Located::Gone;
    }
    let lower = req.agent.to_lowercase();
    let stems = agent_process_names(&lower).filter(|_| ide_stems(&req.agent).is_none());
    // the old OMP extension numbers its terminals and keeps the slot to process map in a file
    let slot = win_tabs::terminal_slot(&req.id).or_else(|| req.target.as_ref().and_then(|t| win_tabs::terminal_slot(&t.terminal_app)));
    if let Some(slot) = slot {
        let file = waitplay_core::paths::signal_dir().join(".waitplay-terminals.json");
        if let Ok(json) = std::fs::read_to_string(file) {
            let mine = win_tabs::registry_pids(&json, slot);
            let hit = mine.into_iter().find(|&p| procs.iter().any(|x| x.pid == p && stems.is_none_or(|s| s.contains(&x.stem.as_str()))));
            if let Some(pid) = hit {
                return Located::Found(pid);
            }
        }
    }
    if let Some(stems) = stems {
        let roots = win_tabs::agent_roots(procs, stems);
        return match roots.len() {
            0 => Located::Gone,
            1 => Located::Found(roots[0]),
            n => Located::Several(n),
        };
    }
    Located::Unknown
}

// ------------------------------------------------------------------------------------------------------------------ the jump itself

/// Brings the place of the session to the front: the tab of Windows Terminal it runs in, the IDE window that has its folder open,
/// otherwise the window of the application that hosts its process (through the jump service, which also selects WSL multiplexer panes
/// and WezTerm panes).
pub fn jump_session(req: &JumpRequest) -> Outcome {
    let procs = procs();
    match locate(req, &procs) {
        Located::Found(pid) => jump_process(req, &procs, pid),
        Located::Several(n) => Outcome::missing(format!("No terminal found: {n} {} terminals are open and nothing says which one belongs to this session.", req.agent)),
        Located::Gone => elsewhere(req, "the terminal of this session is closed."),
        Located::Unknown => elsewhere(req, "this session did not report where it runs."),
    }
}

/// A session with no live process of its own: an IDE agent's window, a WSL multiplexer pane (the jump service selects it and raises the
/// terminal around it), otherwise nothing: a window must not be raised on a guess.
fn elsewhere(req: &JumpRequest, why: &str) -> Outcome {
    if let Some(done) = ide_window(req) {
        return done;
    }
    let multiplexer = req.term_env.contains_key("wslDistro") || req.term_env.contains_key("tmuxPane") || req.term_env.contains_key("zellijPane");
    if multiplexer {
        let (window, host) = session_host(req.pid, &req.term_env);
        if raise_session(window, &host, &req.cwd, &req.term_env, req.target.as_ref()) {
            return Outcome::exact("Brought the session's multiplexer pane forward.", window);
        }
    }
    Outcome::missing(format!("No terminal found: {why}"))
}

fn jump_process(req: &JumpRequest, procs: &[Proc], pid: u32) -> Outcome {
    let facts = console_facts(pid);
    let owner = facts.as_ref().map(|f| f.owner).filter(|&o| o != NO_WINDOW && is_window(o) && class_of(hwnd(o)) == WT_CLASS);
    let wt_pid = win_tabs::ancestor_with_stem(procs, pid, &["windowsterminal"]);
    if owner.is_some() || wt_pid.is_some() {
        return jump_terminal(req, procs, pid, wt_pid, facts.as_ref(), owner);
    }
    let (window, host) = {
        let w = find_top_window_for_pid(pid);
        (w, if w == NO_WINDOW { String::new() } else { process_stem(window_pid(w)).unwrap_or_default() })
    };
    if window == NO_WINDOW {
        return ide_window(req).unwrap_or_else(|| Outcome::missing("No terminal found: the program of this session has no window."));
    }
    // an IDE runs all its windows in one process: the agent's own window is the one that has its folder open
    let siblings: Vec<(u64, String)> = windows_of(window_pid(window), None).into_iter().map(|w| (w, window_title(hwnd(w)))).collect();
    if siblings.len() > 1 {
        if let Some(w) = win_tabs::window_for_path(&siblings, &req.cwd) {
            if raise_window(w) {
                return Outcome::exact(format!("Focused the {host} window that has {} open.", win_tabs::folder_name(&req.cwd)), w);
            }
        }
    }
    if raise_session(window, &host, &req.cwd, &req.term_env, req.target.as_ref()) {
        Outcome::exact(format!("Brought {host} forward."), window)
    } else {
        Outcome::missing(format!("No terminal found: {host} could not be brought forward."))
    }
}

/// An IDE agent's window: the IDE window that has the session's folder open; the only one when there is a single window; otherwise
/// the one used last, said to be a guess. `None` when the session is not an IDE's agent (or its folder is a terminal app's).
fn ide_window(req: &JumpRequest) -> Option<Outcome> {
    let (name, stems) = req
        .target
        .as_ref()
        .and_then(|t| crate::jump_service::editor_app(&t.terminal_app))
        .or_else(|| crate::jump_service::editor_app(&req.agent))
        .or_else(|| ide_stems(&req.agent).map(|stems| ("the IDE", stems)))?;
    let windows = windows_of_stems(stems);
    if windows.is_empty() {
        return Some(Outcome::missing(format!("No terminal found: {name} is not running.")));
    }
    let folder = if req.cwd.is_empty() { req.target.as_ref().and_then(|t| t.working_directory.clone()).unwrap_or_default() } else { req.cwd.clone() };
    let (window, found) = match win_tabs::window_for_path(&windows, &folder) {
        Some(w) => (w, Some(true)),
        None if windows.len() == 1 => (windows[0].0, Some(false)),
        None => (windows[0].0, None),
    };
    if !raise_window(window) {
        return Some(Outcome::missing(format!("No terminal found: the {name} window could not be brought forward.")));
    }
    Some(match found {
        Some(true) => Outcome::exact(format!("Focused the {name} window that has {} open.", win_tabs::folder_name(&folder)), window),
        Some(false) => Outcome::exact(format!("Focused the only {name} window."), window),
        None => Outcome::partial(format!("{} {name} windows are open and none shows this session's folder; brought the one used last forward.", windows.len()), window),
    })
}

/// A Windows Terminal tab: the window comes forward, then the tab of the agent is selected in its tab strip. The window is the one that
/// owns the agent's console (exact); without console facts it is the window(s) of the terminal process above the agent.
fn jump_terminal(req: &JumpRequest, procs: &[Proc], pid: u32, wt_pid: Option<u32>, console: Option<&ConsoleFacts>, owner: Option<WindowId>) -> Outcome {
    let wins = match (owner, wt_pid) {
        (Some(o), _) => vec![o],
        (None, Some(wt)) => windows_of(wt, Some(WT_CLASS)),
        (None, None) => Vec::new(),
    };
    let Some(&front) = wins.first() else {
        return Outcome::missing("No terminal found: the Windows Terminal window of this session is gone.");
    };
    // a minimised terminal reports a partial tab strip, so every candidate is restored before its tabs are read
    let mut strips = Vec::new();
    for &w in &wins {
        if is_minimized(w) {
            restore(w);
        }
        strips.push(session_tabs(w));
    }
    let facts: Vec<TermWindow> = wins.iter().zip(strips).filter_map(|(&w, names)| names.map(|tabs| TermWindow { id: w, tabs })).collect();
    let title = console.map(|c| c.title.as_str()).filter(|t| !t.is_empty());
    let order = match (owner, console, wt_pid) {
        (Some(o), Some(c), _) if c.pseudo != NO_WINDOW => win_tabs::window_order(&console_hosts(o), window_pid(c.pseudo)),
        (_, _, Some(wt)) if wins.len() == 1 => win_tabs::console_order(procs, pid, wt),
        _ => None,
    };
    crate::wp_info!("jump: agent pid {pid}, console title {:?}, order {:?}, tabs per window {:?}", title, order, facts.iter().map(|f| f.tabs.len()).collect::<Vec<_>>());
    let Some((fi, pick)) = win_tabs::pick_in_windows(&facts, title, order) else {
        raise_window(front);
        let n: usize = facts.iter().map(|f| f.tabs.len()).sum();
        return Outcome::partial(
            if n == 0 { "Brought Windows Terminal forward; its tabs could not be read, so the tab was not selected.".to_string() } else { format!("Brought Windows Terminal forward; none of its {n} tabs could be matched to this session.") },
            front,
        );
    };
    let window = facts[fi].id;
    raise_window(window);
    let selected = select_tab(window, pick.index);
    // a multiplexer in the tab (WSL tmux, Zellij) keeps its own panes: the service selects the pane inside the tab
    let mux = req.target.as_ref().is_some_and(|t| t.tmux_target.as_deref().is_some_and(|x| !x.is_empty()) || t.terminal_app.eq_ignore_ascii_case("zellij")) || req.term_env.contains_key("tmuxPane") || req.term_env.contains_key("zellijPane");
    if mux {
        let _ = raise_session(window, "windowsterminal", &req.cwd, &req.term_env, req.target.as_ref());
    }
    let said = win_tabs::describe_pick(&facts[fi].tabs[pick.index], &pick);
    if !selected {
        return Outcome::partial(format!("Brought Windows Terminal forward but could not select the tab: {said}"), window);
    }
    match pick.basis {
        Basis::Guess => Outcome::partial(said, window),
        _ => Outcome::exact(said, window),
    }
}

/// The tab names of a Windows Terminal window once the strip has settled. A window that is covered, minimised or on another desktop
/// shows UI Automation no tab strip: it is brought forward first when the strip is not there.
fn session_tabs(window: WindowId) -> Option<Vec<String>> {
    let read = |window: WindowId| {
        let mut strip = uia::Strip::new(window)?;
        if strip.items().is_none() {
            raise_window(window);
            pause(150);
        }
        win_tabs::settled_tabs(
            || {
                let items = strip.items()?;
                Some((0..items.count()).map(|i| items.name(i)).collect())
            },
            || pause(80),
            14,
        )
    };
    read(window)
}

/// Selects tab `index` of the window and waits until the strip shows it selected.
fn select_tab(window: WindowId, index: usize) -> bool {
    let Some(mut strip) = uia::Strip::new(window) else { return false };
    let Some(items) = strip.items() else { return false };
    if index >= items.count() || !items.select(index) {
        return false;
    }
    for _ in 0..10 {
        if strip.items().is_some_and(|i| index < i.count() && i.is_selected(index)) {
            return true;
        }
        pause(50);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_environment_can_be_read_from_outside() {
        std::env::set_var("WPPROBE_WT_SESSION", "0a1b2c3d-0000-4000-8000-feedfacecafe");
        let me = current_pid();
        assert_eq!(env_var(me, "wpprobe_wt_session").as_deref(), Some("0a1b2c3d-0000-4000-8000-feedfacecafe"));
        assert_eq!(env_var(me, "WPPROBE_NOT_SET"), None);
        let procs = procs();
        assert_eq!(processes_with_env(&procs, "WPPROBE_WT_SESSION", "0A1B2C3D-0000-4000-8000-FEEDFACECAFE"), vec![me]);
        assert!(processes_with_env(&procs, "WPPROBE_WT_SESSION", "no-such-guid").is_empty());
    }

    #[test]
    fn process_creation_times_make_a_child_younger_than_its_parent() {
        let procs = procs();
        let me = procs.iter().find(|p| p.pid == current_pid()).unwrap();
        let parent = procs.iter().find(|p| p.pid == me.ppid);
        assert!(me.created > 0);
        if let Some(parent) = parent.filter(|p| p.created > 0) {
            assert!(me.created >= parent.created);
        }
    }
}
