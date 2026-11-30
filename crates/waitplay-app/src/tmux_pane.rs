// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Resolves a TTY (or a `$TMUX_PANE` id) to its tmux pane (`session:window.pane`) and finds the host terminal app that owns the tmux
//! client. Port of `TmuxPaneResolver.swift` (with the `ProcessInfo.parentPID(of:)` extension that file carries).
//!
//! Inside tmux the inherited `TERM_PROGRAM` / `ITERM_SESSION_ID` describe whatever launched the tmux client, so the host terminal
//! is derived from the tmux client's process chain instead of the environment: macOS walks `ps` exactly like Open Island, Windows
//! walks the toolhelp process table (tmux there runs inside WSL through `wsl.exe --exec tmux`, or is a native / MSYS `tmux.exe`).
//!
//! Everything that parses tmux output or walks a process chain is a pure function over text / closures so the tests cover it on
//! every system; only `run`, the `ps` helpers and the toolhelp table touch the OS (through `waitplay_core::subprocess`).

#![allow(dead_code)] // each platform uses its own half of this module; the tests use all of it

use std::path::{Path, PathBuf};
use std::time::Duration;
use waitplay_core::subprocess;

/// A pane named by `session:window.pane`, with its TTY when the lookup returned one (`TmuxPaneResolver.Pane`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct TmuxPane {
    pub target: String,
    pub tty: Option<String>,
}

impl TmuxPane {
    pub fn new(target: &str, tty: Option<&str>) -> TmuxPane {
        TmuxPane { target: target.to_string(), tty: tty.map(str::to_string) }
    }
}

/// `TmuxPaneResolverProtocol`: what the hook runtime context needs from a tmux resolver, so tests can stub it.
pub trait TmuxPaneResolving: Send + Sync {
    fn pane_for_tty(&self, tty: &str) -> Option<TmuxPane>;
    /// Pane named by a `$TMUX_PANE` identifier. Resolvers that only match by TTY keep returning `None` here; the caller falls back
    /// to TTY probing.
    fn pane_for_pane_id(&self, _pane_id: &str) -> Option<TmuxPane> {
        None
    }
    fn host_terminal_app(&self, session: Option<&str>) -> Option<String>;
    fn socket_path(&self) -> Option<String>;
}

/// Display names of the terminals a tmux client process can run in, by a lowercase fragment of the client's command line
/// (`hostTerminalMarkers`; order matters: `iterm2` before `iterm`).
const HOST_TERMINAL_MARKERS: [(&str, &str); 13] = [
    ("iterm.app/contents/macos/iterm2", "iTerm"),
    ("iterm.app/contents/macos/iterm", "iTerm"),
    ("visual studio code.app", "VS Code"),
    ("vs code insiders.app", "VS Code Insiders"),
    ("cursor.app", "Cursor"),
    ("windsurf.app", "Windsurf"),
    ("trae.app", "Trae"),
    ("ghostty.app", "Ghostty"),
    ("warp.app", "Warp"),
    ("kaku.app", "Kaku"),
    ("rex server.app", "Rex"),
    ("wezterm.app", "WezTerm"),
    ("terminal.app", "Terminal"),
];

/// Windows: the executable file names (lowercase) of the terminals and editors a tmux / `wsl.exe` process can run in.
const WINDOWS_HOST_EXES: [(&str, &str); 9] = [
    ("windowsterminal.exe", "Windows Terminal"),
    ("code.exe", "VS Code"),
    ("code - insiders.exe", "VS Code Insiders"),
    ("cursor.exe", "Cursor"),
    ("windsurf.exe", "Windsurf"),
    ("trae.exe", "Trae"),
    ("warp.exe", "Warp"),
    ("wezterm-gui.exe", "WezTerm"),
    ("zed.exe", "Zed"),
];

/// The hosting terminal named by a client process command line (`hostAppForPID`'s marker match).
pub fn host_app_for_command(command: &str) -> Option<&'static str> {
    let lowered = command.to_lowercase();
    HOST_TERMINAL_MARKERS.iter().find(|(marker, _)| lowered.contains(marker)).map(|(_, app)| *app)
}

/// The hosting terminal named by a Windows executable file name.
pub fn host_app_for_exe_name(name: &str) -> Option<&'static str> {
    let lowered = name.trim().to_lowercase();
    WINDOWS_HOST_EXES.iter().find(|(exe, _)| *exe == lowered).map(|(_, app)| *app)
}

fn bare_tty(tty: &str) -> &str {
    tty.strip_prefix("/dev/").unwrap_or(tty)
}

/// `pane(forTTY:)` over the output of `list-panes -a -F "#{pane_tty}\t#{session_name}:#{window_index}.#{pane_index}"`.
pub fn pane_for_tty_in(output: &str, tty: &str) -> Option<TmuxPane> {
    let pane_tty = bare_tty(tty);
    for line in output.split('\n').filter(|l| !l.is_empty()) {
        // `split(separator: "\t", maxSplits: 1)` drops empty pieces: a line missing either side has fewer than two parts
        let mut parts = line.splitn(2, '\t');
        let (Some(first), Some(second)) = (parts.next(), parts.next()) else { continue };
        if first.is_empty() || second.is_empty() {
            continue;
        }
        let listed_tty = first.trim();
        if bare_tty(listed_tty) == pane_tty || listed_tty == tty {
            return Some(TmuxPane { target: second.trim().to_string(), tty: None });
        }
    }
    None
}

/// `pane(forPaneID:)` over the output of `display-message -p -t <id> "#{session_name}:#{window_index}.#{pane_index}\t#{pane_tty}"`.
pub fn pane_for_pane_id_in(output: &str) -> Option<TmuxPane> {
    let mut fields = output.splitn(2, '\t').map(str::trim);
    let (target, tty) = (fields.next()?, fields.next()?);
    if target.is_empty() || tty.is_empty() {
        return None;
    }
    Some(TmuxPane { target: target.to_string(), tty: Some(tty.to_string()) })
}

/// The non-empty trimmed lines of `list-clients -F "#{client_tty}"`.
pub fn client_ttys_in(output: &str) -> Vec<String> {
    output.split('\n').map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// The `-S <socket>` prefix a tmux call gets when the pane lives on a non-default server.
pub fn tmux_arguments(socket_path: Option<&str>, arguments: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if let Some(socket) = socket_path.filter(|s| !s.is_empty()) {
        args.push("-S".into());
        args.push(socket.to_string());
    }
    args.extend(arguments.iter().map(|a| a.to_string()));
    args
}

/// `hostTerminalApp`'s walk: from the first client's process up its parents, the first command line naming a known terminal bundle.
/// `client_ttys` is already narrowed to the session; the providers are the `ps` calls.
pub fn host_terminal_app_via(
    client_ttys: &[String],
    pid_for_tty: &dyn Fn(&str) -> Option<i64>,
    parent_pid: &dyn Fn(i64) -> Option<i64>,
    host_app_for_pid: &dyn Fn(i64) -> Option<String>,
) -> Option<String> {
    let client_tty = client_ttys.first()?;
    let mut pid = pid_for_tty(client_tty);
    let mut visited: std::collections::HashSet<i64> = std::collections::HashSet::new();
    while let Some(current) = pid {
        if !visited.insert(current) || current <= 1 {
            break;
        }
        if let Some(host) = host_app_for_pid(current) {
            return Some(host);
        }
        pid = parent_pid(current);
    }
    None
}

// ── the process table (Windows) and the pure walks over it

/// One row of a process table: the executable's file name, not its path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcEntry {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
}

/// `pid` and its parents up to `limit` entries (a cycle ends the walk).
pub fn ancestry(table: &[ProcEntry], pid: u32, limit: usize) -> Vec<&ProcEntry> {
    let mut out: Vec<&ProcEntry> = Vec::new();
    let mut current = pid;
    while out.len() < limit {
        let Some(entry) = table.iter().find(|e| e.pid == current) else { break };
        if out.iter().any(|seen| seen.pid == entry.pid) {
            break;
        }
        out.push(entry);
        if entry.ppid == 0 {
            break;
        }
        current = entry.ppid;
    }
    out
}

/// The direct children of `pid`.
pub fn children_of(table: &[ProcEntry], pid: u32) -> Vec<u32> {
    table.iter().filter(|e| e.ppid == pid && e.pid != pid).map(|e| e.pid).collect()
}

/// The terminal / editor above `pid` in the table, when one of its ancestors is a known host executable.
fn windows_host_above(table: &[ProcEntry], pid: u32) -> Option<&'static str> {
    ancestry(table, pid, 16).into_iter().find_map(|e| host_app_for_exe_name(&e.name))
}

/// Windows host of a tmux that runs inside WSL: the host above every `wsl.exe` in the table. The Linux client pids tmux reports say
/// nothing on this side, so the host is only named when all of them agree (one terminal window family), never guessed.
pub fn windows_wsl_host_app(table: &[ProcEntry]) -> Option<String> {
    let mut found: Option<&'static str> = None;
    for wsl in table.iter().filter(|e| e.name.eq_ignore_ascii_case("wsl.exe")) {
        let Some(host) = windows_host_above(table, wsl.pid) else { continue };
        match found {
            None => found = Some(host),
            Some(previous) if previous == host => {}
            Some(_) => return None,
        }
    }
    found.map(str::to_string)
}

#[cfg(windows)]
pub(crate) mod winproc {
    //! The toolhelp process table and the command line of one process (read from its parameter block, like `discovery.rs`).
    use super::ProcEntry;
    use std::ffi::c_void;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(process: *mut c_void, class: u32, info: *mut c_void, len: u32, returned: *mut u32) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn ReadProcessMemory(process: *mut c_void, base: *const c_void, buf: *mut c_void, size: usize, read: *mut usize) -> i32;
    }

    /// The first part of `PROCESS_BASIC_INFORMATION`: the exit status and the address of the process environment block.
    #[repr(C)]
    struct BasicInfo {
        exit_status: i32,
        peb: usize,
        affinity: usize,
        priority: isize,
        pid: usize,
        parent: usize,
    }

    // Offsets in the 64-bit process environment block and in the process parameters it points to (stable since Windows Vista).
    const PEB_PARAMETERS: usize = 0x20;
    const PARAMS_COMMAND_LINE: usize = 0x70;
    const PARAMS_READ: usize = 0x80;
    /// Longest command line read from another process, in UTF-16 units.
    const MAX_CHARS: usize = 8_192;

    pub fn table() -> Vec<ProcEntry> {
        let mut out = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut pe = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            if Process32FirstW(snap, &mut pe).is_ok() {
                loop {
                    let n = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
                    out.push(ProcEntry { pid: pe.th32ProcessID, ppid: pe.th32ParentProcessID, name: String::from_utf16_lossy(&pe.szExeFile[..n]) });
                    if Process32NextW(snap, &mut pe).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        out
    }

    /// The command line of a process of this user, if it lets us look.
    pub fn command_line(pid: u32) -> Option<String> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).ok()?;
            let r = read_command_line(h);
            let _ = CloseHandle(h);
            r
        }
    }

    unsafe fn read_command_line(h: HANDLE) -> Option<String> {
        let mut info = BasicInfo { exit_status: 0, peb: 0, affinity: 0, priority: 0, pid: 0, parent: 0 };
        let mut returned = 0u32;
        if NtQueryInformationProcess(h.0, 0, &mut info as *mut BasicInfo as *mut c_void, std::mem::size_of::<BasicInfo>() as u32, &mut returned) != 0 || info.peb == 0 {
            return None;
        }
        let mut params_at = 0usize;
        read(h, info.peb + PEB_PARAMETERS, &mut params_at as *mut usize as *mut c_void, std::mem::size_of::<usize>())?;
        if params_at == 0 {
            return None;
        }
        let mut block = [0u8; PARAMS_READ];
        read(h, params_at, block.as_mut_ptr() as *mut c_void, PARAMS_READ)?;
        // a UNICODE_STRING: u16 length in bytes, u16 capacity, padding, pointer to the characters
        let len = u16::from_le_bytes([block[PARAMS_COMMAND_LINE], block[PARAMS_COMMAND_LINE + 1]]) as usize / 2;
        let ptr = usize::from_le_bytes(block[PARAMS_COMMAND_LINE + 8..PARAMS_COMMAND_LINE + 16].try_into().ok()?);
        if len == 0 || ptr == 0 {
            return Some(String::new());
        }
        let len = len.min(MAX_CHARS);
        let mut chars = vec![0u16; len];
        read(h, ptr, chars.as_mut_ptr() as *mut c_void, len * 2)?;
        Some(String::from_utf16_lossy(&chars))
    }

    unsafe fn read(h: HANDLE, from: usize, to: *mut c_void, len: usize) -> Option<()> {
        let mut got = 0usize;
        (ReadProcessMemory(h.0, from as *const c_void, to, len, &mut got) != 0 && got == len).then_some(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_table_lists_this_process_and_its_command_line_can_be_read() {
            let me = std::process::id();
            let table = table();
            let mine = table.iter().find(|e| e.pid == me).expect("this process is listed");
            assert!(mine.ppid > 0);
            let cmd = command_line(me).expect("our own command line can be read");
            let exe = std::env::current_exe().unwrap();
            let stem = exe.file_stem().unwrap().to_string_lossy().to_lowercase();
            assert!(cmd.to_lowercase().contains(&stem), "command line {cmd:?} should name {stem}");
        }
    }
}

// ── tmux and `which`

/// The first directory of `PATH` that holds `name` (`/usr/bin/which`, without the child process). On Windows `.exe` is tried too.
pub fn which(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    let names: Vec<String> = if cfg!(windows) && Path::new(name).extension().is_none() { vec![format!("{name}.exe"), format!("{name}.cmd")] } else { vec![name.to_string()] };
    for dir in std::env::split_paths(&path) {
        for n in &names {
            let candidate: PathBuf = dir.join(n);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// The deadline of a tmux call through WSL: the first call may have to wake the distribution.
const WSL_TIMEOUT: Duration = Duration::from_secs(5);

/// Resolves a TTY to its tmux pane and the host terminal app that owns the tmux client, via the tmux CLI.
#[derive(Clone, Debug)]
pub struct TmuxPaneResolver {
    tmux_path: String,
    /// Arguments that come before tmux's own: `--exec tmux` when `tmux_path` is `wsl.exe` (Windows, tmux inside WSL).
    launcher_args: Vec<String>,
    socket_path: Option<String>,
}

impl TmuxPaneResolver {
    /// `init?(tmuxPath:socketPath:)`: an explicit path is used as given, else the first tmux found (`None` when there is none).
    pub fn new(tmux_path: Option<&str>, socket_path: Option<&str>) -> Option<TmuxPaneResolver> {
        if let Some(path) = tmux_path {
            return Some(TmuxPaneResolver { tmux_path: path.to_string(), launcher_args: Vec::new(), socket_path: socket_path.map(str::to_string) });
        }
        let (path, launcher_args) = Self::resolve_tmux_path()?;
        Some(TmuxPaneResolver { tmux_path: path, launcher_args, socket_path: None })
    }

    /// `resolveTmuxPath`: the Homebrew / system locations on macOS. Windows: a native `tmux.exe` on `PATH`, else `wsl.exe` running
    /// the default distribution's tmux (not probed: waking WSL for a user who never uses tmux there would be rude; a missing tmux
    /// there simply makes every call return `None`). Returns the program and the arguments that come before tmux's own.
    pub fn resolve_tmux_path() -> Option<(String, Vec<String>)> {
        #[cfg(windows)]
        {
            if let Some(native) = which("tmux") {
                return Some((native, Vec::new()));
            }
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
            let wsl = Path::new(&root).join("System32").join("wsl.exe");
            let wsl = if wsl.is_file() { wsl.to_string_lossy().into_owned() } else { which("wsl")? };
            Some((wsl, vec!["--exec".into(), "tmux".into()]))
        }
        #[cfg(not(windows))]
        {
            ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "/usr/bin/tmux"].iter().find(|c| is_executable(c)).map(|c| (c.to_string(), Vec::new()))
        }
    }

    pub fn tmux_path(&self) -> &str {
        &self.tmux_path
    }

    /// The program and the whole argument list of one tmux call (`-S` socket included).
    pub fn command_for(&self, arguments: &[&str]) -> (String, Vec<String>) {
        let mut args = self.launcher_args.clone();
        args.extend(tmux_arguments(self.socket_path.as_deref(), arguments));
        (self.tmux_path.clone(), args)
    }

    /// `run`: the trimmed output of one tmux call; `None` when it fails or prints nothing.
    pub fn run(&self, arguments: &[&str]) -> Option<String> {
        self.run_within(arguments, subprocess::DEFAULT_TIMEOUT)
    }

    /// `run` with a longer deadline (the jump resolver gives tmux 3 seconds); a call through WSL never gets less than `WSL_TIMEOUT`.
    pub fn run_within(&self, arguments: &[&str], timeout: Duration) -> Option<String> {
        let (program, args) = self.command_for(arguments);
        let timeout = if self.launcher_args.is_empty() { timeout } else { timeout.max(WSL_TIMEOUT) };
        subprocess::output(program, &args, timeout)
    }

    fn client_ttys(&self, session: Option<&str>) -> Vec<String> {
        // Build the client list. When we know the session, filter to only clients attached to that session: there may be several
        // tmux clients from different host terminals (VS Code + iTerm2) attached to different sessions, and picking the wrong one
        // activates the wrong terminal app on jump.
        let mut ttys: Vec<String> = Vec::new();
        if let Some(session) = session {
            ttys = self.run(&["list-clients", "-t", session, "-F", "#{client_tty}"]).map(|o| client_ttys_in(&o)).unwrap_or_default();
        }
        if ttys.is_empty() {
            ttys = self.run(&["list-clients", "-F", "#{client_tty}"]).map(|o| client_ttys_in(&o)).unwrap_or_default();
        }
        ttys
    }
}

impl TmuxPaneResolving for TmuxPaneResolver {
    /// Pane whose `pane_tty` matches the given agent TTY.
    fn pane_for_tty(&self, tty: &str) -> Option<TmuxPane> {
        let output = self.run(&["list-panes", "-a", "-F", "#{pane_tty}\t#{session_name}:#{window_index}.#{pane_index}"])?;
        pane_for_tty_in(&output, tty)
    }

    /// Pane named by `$TMUX_PANE`, resolved with a single `display-message` call that also returns the pane's TTY.
    fn pane_for_pane_id(&self, pane_id: &str) -> Option<TmuxPane> {
        let output = self.run(&["display-message", "-p", "-t", pane_id, "#{session_name}:#{window_index}.#{pane_index}\t#{pane_tty}"])?;
        pane_for_pane_id_in(&output)
    }

    /// Display name of the host terminal owning the tmux client for the given session, derived by walking the client process chain
    /// for a recognized terminal bundle. When `session` is `None`, falls back to the first client (legacy behavior).
    fn host_terminal_app(&self, session: Option<&str>) -> Option<String> {
        #[cfg(windows)]
        {
            let table = winproc::table();
            if self.launcher_args.is_empty() {
                // a native tmux reports client pids of this side
                let pid = self.run(&["list-clients", "-F", "#{client_pid}"]).and_then(|o| o.split_whitespace().next().and_then(|p| p.parse::<u32>().ok()));
                if let Some(host) = pid.and_then(|p| windows_host_above(&table, p)) {
                    return Some(host.to_string());
                }
            }
            let _ = session;
            windows_wsl_host_app(&table)
        }
        #[cfg(not(windows))]
        {
            host_terminal_app_via(&self.client_ttys(session), &|tty| pid_for_tty(tty), &|pid| parent_pid(pid), &|pid| host_app_for_pid(pid))
        }
    }

    fn socket_path(&self) -> Option<String> {
        self.socket_path.clone()
    }
}

#[cfg(not(windows))]
fn is_executable(path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

// ── `ps` helpers (macOS)

#[cfg(not(windows))]
fn ps(arguments: &[&str]) -> Option<String> {
    subprocess::output("/bin/ps", arguments, subprocess::DEFAULT_TIMEOUT)
}

#[cfg(not(windows))]
fn pid_for_tty(tty: &str) -> Option<i64> {
    let output = ps(&["-t", bare_tty(tty), "-o", "pid="])?;
    output.split_whitespace().next().and_then(|p| p.parse().ok())
}

/// Parent PID of the given process, via `ps` (`ProcessInfo.parentPID(of:)`). `None` when the lookup fails or the process has exited.
#[cfg(not(windows))]
pub fn parent_pid(pid: i64) -> Option<i64> {
    ps(&["-p", &pid.to_string(), "-o", "ppid="])?.trim().parse().ok()
}

/// Parent PID of the given process, from the toolhelp table. `None` when the process has exited.
#[cfg(windows)]
pub fn parent_pid(pid: i64) -> Option<i64> {
    let pid = u32::try_from(pid).ok()?;
    winproc::table().iter().find(|e| e.pid == pid).map(|e| e.ppid as i64)
}

#[cfg(not(windows))]
fn host_app_for_pid(pid: i64) -> Option<String> {
    let output = ps(&["-p", &pid.to_string(), "-o", "command="])?;
    host_app_for_command(&output).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const LIST_PANES: &str = "/dev/ttys003\tdev:0.0\n/dev/ttys004\tdev:0.1\n/dev/ttys009\twork:2.0\n";

    #[test]
    fn pane_for_tty_matches_with_and_without_the_dev_prefix() {
        assert_eq!(pane_for_tty_in(LIST_PANES, "/dev/ttys004"), Some(TmuxPane::new("dev:0.1", None)));
        assert_eq!(pane_for_tty_in(LIST_PANES, "ttys009"), Some(TmuxPane::new("work:2.0", None)));
        assert_eq!(pane_for_tty_in("ttys003\tdev:0.0", "/dev/ttys003"), Some(TmuxPane::new("dev:0.0", None)));
        assert_eq!(pane_for_tty_in(LIST_PANES, "/dev/ttys777"), None);
    }

    #[test]
    fn pane_for_tty_skips_malformed_lines_and_trims_fields() {
        let output = "garbage line without a tab\n\tdev:9.9\n/dev/ttys001\t\n /dev/ttys002 \t work:1.1 \n";
        assert_eq!(pane_for_tty_in(output, "/dev/ttys002"), Some(TmuxPane::new("work:1.1", None)));
        assert_eq!(pane_for_tty_in(output, "/dev/ttys001"), None);
        assert_eq!(pane_for_tty_in("", "/dev/ttys001"), None);
    }

    #[test]
    fn pane_for_pane_id_needs_a_target_and_a_tty() {
        assert_eq!(pane_for_pane_id_in("dev:1.2\t/dev/ttys005"), Some(TmuxPane::new("dev:1.2", Some("/dev/ttys005"))));
        assert_eq!(pane_for_pane_id_in("dev:1.2 \t /dev/pts/3"), Some(TmuxPane::new("dev:1.2", Some("/dev/pts/3"))));
        assert_eq!(pane_for_pane_id_in("dev:1.2\t"), None);
        assert_eq!(pane_for_pane_id_in("\t/dev/ttys005"), None);
        assert_eq!(pane_for_pane_id_in("dev:1.2"), None);
    }

    #[test]
    fn client_ttys_are_the_non_empty_trimmed_lines() {
        assert_eq!(client_ttys_in("/dev/ttys010\n \n  /dev/ttys011 \n"), vec!["/dev/ttys010".to_string(), "/dev/ttys011".to_string()]);
        assert!(client_ttys_in("").is_empty());
    }

    #[test]
    fn the_socket_becomes_a_dash_s_prefix() {
        assert_eq!(tmux_arguments(Some("/tmp/tmux-501/work"), &["list-clients"]), vec!["-S", "/tmp/tmux-501/work", "list-clients"]);
        assert_eq!(tmux_arguments(Some(""), &["list-panes", "-a"]), vec!["list-panes", "-a"]);
        assert_eq!(tmux_arguments(None, &["list-panes"]), vec!["list-panes"]);
    }

    #[test]
    fn an_explicit_tmux_path_and_socket_are_kept_and_prefix_every_call() {
        let resolver = TmuxPaneResolver::new(Some("/custom/tmux"), Some("/tmp/sock")).unwrap();
        assert_eq!(resolver.tmux_path(), "/custom/tmux");
        assert_eq!(resolver.socket_path(), Some("/tmp/sock".to_string()));
        assert_eq!(resolver.command_for(&["list-panes", "-a"]), ("/custom/tmux".to_string(), vec!["-S".to_string(), "/tmp/sock".into(), "list-panes".into(), "-a".into()]));
    }

    #[test]
    fn the_host_terminal_is_named_by_the_client_command_line() {
        assert_eq!(host_app_for_command("/Applications/iTerm.app/Contents/MacOS/iTerm2 --server"), Some("iTerm"));
        assert_eq!(host_app_for_command("/Applications/Visual Studio Code.app/Contents/MacOS/Electron"), Some("VS Code"));
        assert_eq!(host_app_for_command("/Applications/Ghostty.app/Contents/MacOS/ghostty"), Some("Ghostty"));
        assert_eq!(host_app_for_command("/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal"), Some("Terminal"));
        assert_eq!(host_app_for_command("-zsh"), None);
        assert_eq!(host_app_for_exe_name("WindowsTerminal.exe"), Some("Windows Terminal"));
        assert_eq!(host_app_for_exe_name("Code.exe"), Some("VS Code"));
        assert_eq!(host_app_for_exe_name("wsl.exe"), None);
    }

    #[test]
    fn the_walk_climbs_from_the_client_to_a_known_terminal() {
        // tmux client (700) -> zsh (600) -> iTerm2 (500) -> launchd (1)
        let parents: HashMap<i64, i64> = HashMap::from([(700, 600), (600, 500), (500, 1)]);
        let commands: HashMap<i64, &str> = HashMap::from([(700, "tmux attach"), (600, "-zsh"), (500, "/Applications/iTerm.app/Contents/MacOS/iTerm2")]);
        let host = host_terminal_app_via(
            &["/dev/ttys010".to_string()],
            &|tty| (tty == "/dev/ttys010").then_some(700),
            &|pid| parents.get(&pid).copied(),
            &|pid| commands.get(&pid).and_then(|c| host_app_for_command(c)).map(str::to_string),
        );
        assert_eq!(host.as_deref(), Some("iTerm"));
    }

    #[test]
    fn the_walk_stops_at_init_at_a_cycle_and_without_clients() {
        let none = |_: i64| None::<String>;
        let cycle: HashMap<i64, i64> = HashMap::from([(100, 200), (200, 100)]);
        assert_eq!(host_terminal_app_via(&["t".to_string()], &|_| Some(100), &|p| cycle.get(&p).copied(), &none), None);
        let to_init: HashMap<i64, i64> = HashMap::from([(100, 1)]);
        let seen_init = std::cell::Cell::new(false);
        let host = host_terminal_app_via(&["t".to_string()], &|_| Some(100), &|p| to_init.get(&p).copied(), &|p| {
            seen_init.set(seen_init.get() || p <= 1);
            None
        });
        assert_eq!(host, None);
        assert!(!seen_init.get(), "pid 1 is never asked for its command");
        assert_eq!(host_terminal_app_via(&[], &|_| Some(100), &|_| None, &none), None);
        assert_eq!(host_terminal_app_via(&["t".to_string()], &|_| None, &|_| None, &none), None);
    }

    struct Stub;
    impl TmuxPaneResolving for Stub {
        fn pane_for_tty(&self, tty: &str) -> Option<TmuxPane> {
            (tty == "/dev/ttys001").then(|| TmuxPane::new("x:0.0", None))
        }
        fn host_terminal_app(&self, _session: Option<&str>) -> Option<String> {
            None
        }
        fn socket_path(&self) -> Option<String> {
            None
        }
    }

    #[test]
    fn a_resolver_that_only_matches_by_tty_names_no_pane_for_an_id() {
        assert_eq!(Stub.pane_for_pane_id("%3"), None);
        assert_eq!(Stub.pane_for_tty("/dev/ttys001"), Some(TmuxPane::new("x:0.0", None)));
    }

    fn entry(pid: u32, ppid: u32, name: &str) -> ProcEntry {
        ProcEntry { pid, ppid, name: name.into() }
    }

    #[test]
    fn the_windows_host_of_wsl_is_the_terminal_above_wsl_exe_when_all_agree() {
        let table = vec![
            entry(4, 0, "System"),
            entry(100, 4, "explorer.exe"),
            entry(200, 100, "WindowsTerminal.exe"),
            entry(300, 200, "wsl.exe"),
            entry(310, 200, "wsl.exe"),
            entry(400, 300, "wslhost.exe"),
        ];
        assert_eq!(windows_wsl_host_app(&table).as_deref(), Some("Windows Terminal"));
        let mut mixed = table.clone();
        mixed.push(entry(500, 100, "Code.exe"));
        mixed.push(entry(510, 500, "wsl.exe"));
        assert_eq!(windows_wsl_host_app(&mixed), None);
        assert_eq!(windows_wsl_host_app(&[entry(1, 0, "x.exe")]), None);
    }

    #[test]
    fn ancestry_and_children_walk_the_table() {
        let table = vec![entry(1, 0, "a"), entry(2, 1, "b"), entry(3, 2, "c"), entry(4, 2, "d"), entry(9, 10, "loop"), entry(10, 9, "loop2")];
        assert_eq!(ancestry(&table, 3, 8).iter().map(|e| e.pid).collect::<Vec<_>>(), vec![3, 2, 1]);
        assert_eq!(ancestry(&table, 3, 2).len(), 2);
        assert_eq!(ancestry(&table, 9, 8).len(), 2, "a cycle ends the walk");
        assert_eq!(children_of(&table, 2), vec![3, 4]);
        assert!(ancestry(&table, 77, 8).is_empty());
    }
}
