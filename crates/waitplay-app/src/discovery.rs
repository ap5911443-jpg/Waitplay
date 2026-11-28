//! Finds the coding agents that are already running (a terminal opened before Vibe Play started, or one that has not said anything
//! yet) and tells the bridge, which lists them as idle sessions. The agent hooks stay the source of truth for what an agent is *doing*:
//! nothing found here is ever working.
//!
//! The recognition (which process is which agent, which of several processes is the agent itself, what terminal hosts it) is pure and
//! unit tested; only gathering the process list differs per system: Windows reads a process snapshot and, for the few candidates, their
//! command line and folder from the process environment block; macOS asks `ps` and `lsof`.
//! A scan costs one process snapshot, so the app runs it every ten seconds and only while the widget or the settings are on screen.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use waitplay_core::AgentType;

/// Ticks (seconds) between two scans, and the wait before trying again after the bridge could not be reached.
const SCAN_EVERY: u64 = 10;
const RETRY_AFTER: u64 = 3;
/// Agents reported at once: the bridge takes at most 128 and its request body is capped at 32 KB.
const MAX_FOUND: usize = 64;
/// How many parent processes are looked at when searching for the terminal that hosts an agent.
const ANCESTOR_DEPTH: usize = 12;

/// One running process, as much of it as the recognition needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// The executable: a full path when it is known, else its file name.
    pub exe: String,
    /// The whole command line; empty when it is not known (or not needed).
    pub cmdline: String,
    /// The controlling terminal device (`/dev/ttys003`) on macOS, empty elsewhere.
    pub tty: String,
}

/// A running agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub agent: AgentType,
    pub pid: u32,
    pub cwd: String,
    pub tty: String,
    pub terminal: String,
    pub session_id: String,
}

fn lower_path(s: &str) -> String {
    s.replace('\\', "/").to_lowercase()
}

/// The lower-case file name of an executable without `.exe`.
fn stem(exe: &str) -> String {
    let p = lower_path(exe);
    let file = p.rsplit('/').next().unwrap_or("");
    file.strip_suffix(".exe").unwrap_or(file).to_string()
}

/// Program stems whose command line can name an agent (a script an agent is run from).
fn is_runtime(name: &str) -> bool {
    matches!(name, "node" | "bun" | "deno" | "python" | "python3" | "pythonw")
}

/// Stems of the agents' own executables.
fn is_direct(name: &str) -> bool {
    matches!(name, "claude" | "codex" | "opencode" | "opencode-ai" | "omp" | "cursor-agent")
}

/// Whether the system reading the process list has to look at the command line of a process with this executable name.
#[cfg_attr(not(windows), allow(dead_code))]
fn needs_command_line(exe: &str) -> bool {
    let n = stem(exe);
    is_direct(&n) || is_runtime(&n)
}

/// A package manager's own command (`npm install -g @anthropic-ai/claude-code`) mentions an agent without being one.
fn is_package_command(cmd: &str) -> bool {
    cmd.split_whitespace().any(|t| matches!(t, "install" | "i" | "add" | "update" | "upgrade" | "uninstall" | "remove" | "view" | "info" | "publish" | "pack" | "dlx"))
}

fn agent_of_script(cmd: &str) -> Option<AgentType> {
    if is_package_command(cmd) {
        return None;
    }
    if cmd.contains("@anthropic-ai/claude-code") {
        Some(AgentType::ClaudeCode)
    } else if cmd.contains("@openai/codex") {
        Some(AgentType::Codex)
    } else if cmd.contains("@oh-my-pi/pi-coding-agent") {
        Some(AgentType::Omp)
    } else if cmd.contains("cursor-agent") {
        Some(AgentType::Cursor)
    } else if cmd.contains("/opencode-ai/") || cmd.contains("/node_modules/opencode/") || cmd.contains("/.bin/opencode") {
        Some(AgentType::Opencode)
    } else {
        None
    }
}

/// Which agent a process is, from its executable and command line: the agents' own programs (`claude`, `codex`, `opencode`, `omp`,
/// `cursor-agent`) and the runtimes (`node`, `bun`, ...) running an agent's package. Desktop apps that share a name (the Claude
/// desktop app, store-installed apps, anything inside a `.app` bundle) and the helper processes of Electron apps are not agents.
pub fn classify(exe: &str, cmdline: &str) -> Option<AgentType> {
    let path = lower_path(exe);
    let cmd = lower_path(cmdline);
    let name = stem(exe);
    if cmd.contains(" --type=") {
        return None;
    }
    if is_runtime(&name) {
        return agent_of_script(&cmd);
    }
    if !is_direct(&name) || path.contains("/windowsapps/") || path.contains("anthropicclaude") || path.contains(".app/contents/") {
        return None;
    }
    match name.as_str() {
        "claude" => Some(AgentType::ClaudeCode),
        "codex" => Some(AgentType::Codex),
        "opencode" | "opencode-ai" => Some(AgentType::Opencode),
        "omp" => Some(AgentType::Omp),
        "cursor-agent" => Some(AgentType::Cursor),
        _ => None,
    }
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36 && b.iter().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { *c == b'-' } else { c.is_ascii_hexdigit() })
}

/// The id Claude Code was told to use (`--resume <id>`, `-r <id>`, `--session-id <id>`, or the `=` forms), when the command line has one.
fn claude_session_id(cmdline: &str) -> Option<String> {
    let toks: Vec<&str> = cmdline.split_whitespace().collect();
    for (i, t) in toks.iter().enumerate() {
        let value = match *t {
            "--resume" | "-r" | "--session-id" => toks.get(i + 1).copied(),
            _ => t.strip_prefix("--resume=").or_else(|| t.strip_prefix("--session-id=")),
        };
        if let Some(v) = value.map(|v| v.trim_matches('"')).filter(|v| is_uuid(v)) {
            return Some(v.to_lowercase());
        }
    }
    None
}

/// The name Vibe Play shows for the program that hosts an agent's terminal; `None` for a process that is not one. The second value says
/// whether it is only a shell (used when nothing better hosts the agent).
fn host_label(p: &Proc) -> Option<(&'static str, bool)> {
    let path = lower_path(&p.exe);
    let name = stem(&p.exe);
    let by_name = match name.as_str() {
        "windowsterminal" | "wt" => "Windows Terminal",
        "wezterm-gui" | "wezterm" => "WezTerm",
        "alacritty" => "Alacritty",
        "mintty" => "Git Bash",
        "conemu64" | "conemu" => "ConEmu",
        "tabby" => "Tabby",
        "hyper" => "Hyper",
        "kitty" => "kitty",
        "ghostty" => "Ghostty",
        "warp" => "Warp",
        "iterm2" => "iTerm2",
        "kaku-gui" => "Kaku",
        "zed" => "Zed",
        "code" | "code - insiders" => "VS Code",
        "cursor" => "Cursor",
        "windsurf" => "Windsurf",
        _ => "",
    };
    if !by_name.is_empty() {
        return Some((by_name, false));
    }
    // macOS application bundles: the executable's name is not always the app's
    for (needle, label) in [
        ("/iterm.app/", "iTerm2"),
        ("/terminal.app/", "Terminal"),
        ("/ghostty.app/", "Ghostty"),
        ("/wezterm.app/", "WezTerm"),
        ("/warp.app/", "Warp"),
        ("/visual studio code", "VS Code"),
        ("/cursor.app/", "Cursor"),
        ("/windsurf.app/", "Windsurf"),
        ("/zed.app/", "Zed"),
    ] {
        if path.contains(needle) {
            return Some((label, false));
        }
    }
    match name.as_str() {
        "powershell" | "pwsh" => Some(("PowerShell", true)),
        "cmd" => Some(("Command Prompt", true)),
        _ => None,
    }
}

/// The terminal that hosts the process `pid`: the nearest ancestor that is a terminal or editor, else the nearest PowerShell or
/// Command Prompt, else empty.
fn terminal_of(pid: u32, by_pid: &HashMap<u32, &Proc>) -> String {
    let mut shell: Option<&'static str> = None;
    let mut cur = by_pid.get(&pid).map_or(0, |p| p.ppid);
    for _ in 0..ANCESTOR_DEPTH {
        let Some(p) = by_pid.get(&cur) else { break };
        match host_label(p) {
            Some((label, false)) => return label.to_string(),
            Some((label, true)) => {
                shell.get_or_insert(label);
            }
            None => {}
        }
        if p.ppid == cur {
            break;
        }
        cur = p.ppid;
    }
    shell.unwrap_or("").to_string()
}

/// The processes that are agents, one per agent: an agent started through a launcher (`node codex.js` that starts `codex`) is a chain
/// of processes of the same kind, and only the outermost counts. Indexes into `procs`, with the agent.
fn agent_processes(procs: &[Proc]) -> Vec<(usize, AgentType)> {
    let kind: HashMap<u32, AgentType> = procs.iter().filter_map(|p| classify(&p.exe, &p.cmdline).map(|a| (p.pid, a))).collect();
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut out = Vec::new();
    for (i, p) in procs.iter().enumerate() {
        let Some(&agent) = kind.get(&p.pid) else { continue };
        let mut inside = false;
        let mut cur = p.ppid;
        for _ in 0..ANCESTOR_DEPTH {
            if cur == p.pid {
                break; // a recycled pid made a loop
            }
            if kind.get(&cur) == Some(&agent) {
                inside = true;
                break;
            }
            match by_pid.get(&cur) {
                Some(q) if q.ppid != cur => cur = q.ppid,
                _ => break,
            }
        }
        if !inside {
            out.push((i, agent));
        }
    }
    out
}

/// Process ids of the agents in a process list (so a system can look up their folders in one go).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn agent_pids(procs: &[Proc]) -> Vec<u32> {
    agent_processes(procs).into_iter().map(|(i, _)| procs[i].pid).collect()
}

/// The running agents of a process list; `cwd_of` answers where an agent process runs (empty when it cannot be told).
pub fn find_agents(procs: &[Proc], cwd_of: &dyn Fn(u32) -> Option<String>) -> Vec<Found> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut out: Vec<Found> = agent_processes(procs)
        .into_iter()
        .map(|(i, agent)| {
            let p = &procs[i];
            Found {
                agent,
                pid: p.pid,
                cwd: cwd_of(p.pid).unwrap_or_default(),
                tty: p.tty.clone(),
                terminal: terminal_of(p.pid, &by_pid),
                session_id: if agent == AgentType::ClaudeCode { claude_session_id(&p.cmdline).unwrap_or_default() } else { String::new() },
            }
        })
        .collect();
    out.sort_by_key(|f| f.pid);
    out.truncate(MAX_FOUND);
    out
}

/// The body of `POST /discovered`.
pub fn payload(found: &[Found]) -> Value {
    let list: Vec<Value> = found
        .iter()
        .map(|f| json!({ "agent": f.agent.as_str(), "pid": f.pid, "cwd": f.cwd, "tty": f.tty, "terminal": f.terminal, "sessionId": f.session_id }))
        .collect();
    json!({ "processes": list })
}

// ------------------------------------------------------------------------------------------------------------ the schedule

static BUSY: AtomicBool = AtomicBool::new(false);
/// The tick at (or after) which the next scan is due. The first one comes a few seconds after start-up, when the bridge is up.
static NEXT_TICK: AtomicU64 = AtomicU64::new(4);

/// Called once per second while the widget or the settings are on screen: runs a scan on a worker thread when one is due. The result
/// goes to the bridge; the app sees it through its regular session poll.
pub fn on_tick(ticks: u64) {
    if ticks < NEXT_TICK.load(Ordering::Relaxed) || BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    NEXT_TICK.store(ticks + SCAN_EVERY, Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("wp-discover".into()).spawn(move || {
        let found = scan();
        if waitplay_core::BridgeClient::new().post_discovered(&payload(&found)).is_err() {
            // the bridge is probably still starting: look again soon instead of waiting out the interval
            NEXT_TICK.store(ticks + RETRY_AFTER, Ordering::Relaxed);
        }
        BUSY.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::Release);
    }
}

// ------------------------------------------------------------------------------------------------------------ the systems

#[cfg(not(any(windows, target_os = "macos")))]
fn scan() -> Vec<Found> {
    Vec::new()
}

#[cfg(target_os = "macos")]
fn scan() -> Vec<Found> {
    let Some(ps) = run("/bin/ps", &["-Ao", "pid=,ppid=,tty=,command="], 3_000) else { return Vec::new() };
    let procs = parse_ps(&ps);
    let pids = agent_pids(&procs);
    let cwds = if pids.is_empty() {
        HashMap::new()
    } else {
        let list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        run("/usr/sbin/lsof", &["-a", "-d", "cwd", "-Fn", "-p", &list], 3_000).map(|o| parse_lsof_cwd(&o)).unwrap_or_default()
    };
    find_agents(&procs, &|pid| cwds.get(&pid).cloned())
}

/// Runs a program and returns what it printed; `None` when it cannot start, fails or takes longer than `ms`.
#[cfg(target_os = "macos")]
fn run(program: &str, args: &[&str], ms: u64) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let mut child = Command::new(program).args(args).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    // read on another thread, so a program that fills the pipe cannot stall the wait
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_millis(ms) => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let bytes = reader.join().ok()?;
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// `ps -Ao pid=,ppid=,tty=,command=`: four columns, the last one the rest of the line. The executable is the first word of the command,
/// or, for an application bundle, the program inside it (the path may hold spaces).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn parse_ps(out: &str) -> Vec<Proc> {
    out.lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let pid: u32 = it.next()?.parse().ok()?;
            let ppid: u32 = it.next()?.parse().ok()?;
            let tty = it.next()?;
            // everything after the third column, with its own spacing
            let mut command = line.trim_start();
            for _ in 0..3 {
                command = command[command.find(char::is_whitespace)?..].trim_start();
            }
            if command.is_empty() {
                return None;
            }
            let exe = match command.find(".app/Contents/MacOS/") {
                Some(i) => {
                    let after = &command[i + ".app/Contents/MacOS/".len()..];
                    let end = after.find(char::is_whitespace).unwrap_or(after.len());
                    command[..i + ".app/Contents/MacOS/".len() + end].to_string()
                }
                None => command.split_whitespace().next().unwrap_or("").to_string(),
            };
            let tty = match tty {
                "??" | "?" | "-" => String::new(),
                t if t.starts_with("/dev/") => t.to_string(),
                t => format!("/dev/{}", t),
            };
            Some(Proc { pid, ppid, exe, cmdline: command.to_string(), tty })
        })
        .collect()
}

/// `lsof -Fn` field output for the cwd descriptor: `p<pid>` starts a process, `fcwd` its working directory, `n<path>` the path.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn parse_lsof_cwd(out: &str) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    let (mut pid, mut is_cwd) = (0u32, false);
    for line in out.lines() {
        match (line.get(..1), line.get(1..)) {
            (Some("p"), Some(rest)) => {
                pid = rest.trim().parse().unwrap_or(0);
                is_cwd = false;
            }
            (Some("f"), Some(rest)) => is_cwd = rest == "cwd",
            (Some("n"), Some(rest)) if is_cwd && pid != 0 && rest.starts_with('/') => {
                map.insert(pid, rest.to_string());
                is_cwd = false;
            }
            _ => {}
        }
    }
    map
}

#[cfg(windows)]
fn scan() -> Vec<Found> {
    let procs = win::processes();
    find_agents(&procs, &|pid| win::cwd_of(pid))
}

#[cfg(windows)]
mod win {
    use super::{needs_command_line, Proc};
    use std::ffi::c_void;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ};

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
    const PARAMS_CURRENT_DIR: usize = 0x38;
    const PARAMS_COMMAND_LINE: usize = 0x70;
    const PARAMS_READ: usize = 0x80;
    /// Longest folder or command line read from another process, in UTF-16 units.
    const MAX_CHARS: usize = 8_192;

    pub fn processes() -> Vec<Proc> {
        let mut out = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut pe = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            if Process32FirstW(snap, &mut pe).is_ok() {
                loop {
                    let n = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
                    let name = String::from_utf16_lossy(&pe.szExeFile[..n]);
                    let (mut exe, mut cmdline) = (name, String::new());
                    // the full path and the command line are only worth reading for programs that can be an agent
                    if needs_command_line(&exe) {
                        if let Some(path) = image_path(pe.th32ProcessID) {
                            exe = path;
                        }
                        cmdline = read_params(pe.th32ProcessID).map(|(_, c)| c).unwrap_or_default();
                    }
                    out.push(Proc { pid: pe.th32ProcessID, ppid: pe.th32ParentProcessID, exe, cmdline, tty: String::new() });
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

    /// The working folder of a process of this user (the folder without its closing backslash), if it lets us look.
    pub fn cwd_of(pid: u32) -> Option<String> {
        let (cwd, _) = read_params(pid)?;
        let trimmed = if cwd.len() > 3 { cwd.trim_end_matches('\\') } else { cwd.as_str() };
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    /// (current folder, command line) of a process, read from its parameter block.
    pub fn read_params(pid: u32) -> Option<(String, String)> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).ok()?;
            let r = read_params_of(h);
            let _ = CloseHandle(h);
            r
        }
    }

    unsafe fn read_params_of(h: HANDLE) -> Option<(String, String)> {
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
        let text = |off: usize| -> Option<String> {
            let len = u16::from_le_bytes([block[off], block[off + 1]]) as usize / 2;
            let ptr = usize::from_le_bytes(block[off + 8..off + 16].try_into().ok()?);
            if len == 0 || ptr == 0 {
                return Some(String::new());
            }
            let len = len.min(MAX_CHARS);
            let mut chars = vec![0u16; len];
            read(h, ptr, chars.as_mut_ptr() as *mut c_void, len * 2)?;
            Some(String::from_utf16_lossy(&chars))
        };
        Some((text(PARAMS_CURRENT_DIR)?, text(PARAMS_COMMAND_LINE)?))
    }

    unsafe fn read(h: HANDLE, from: usize, to: *mut c_void, len: usize) -> Option<()> {
        let mut got = 0usize;
        (ReadProcessMemory(h.0, from as *const c_void, to, len, &mut got) != 0 && got == len).then_some(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The offsets above are right if, reading our own process, the folder and the command line match what the standard library says.
        #[test]
        fn reads_the_folder_and_command_line_of_a_process() {
            let (cwd, cmd) = read_params(std::process::id()).expect("our own process can be read");
            let here = std::env::current_dir().unwrap();
            assert_eq!(cwd.trim_end_matches('\\').to_lowercase(), here.to_string_lossy().trim_start_matches(r"\\?\").trim_end_matches('\\').to_lowercase());
            let exe = std::env::current_exe().unwrap();
            let stem = exe.file_stem().unwrap().to_string_lossy().to_lowercase();
            assert!(cmd.to_lowercase().contains(&stem), "command line {cmd:?} should name {stem}");
        }

        #[test]
        fn the_snapshot_lists_this_process_with_its_path() {
            let me = std::process::id();
            let procs = processes();
            let mine = procs.iter().find(|p| p.pid == me).expect("this process is listed");
            assert!(mine.ppid > 0);
            assert!(procs.len() > 10);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, exe: &str, cmdline: &str) -> Proc {
        Proc { pid, ppid, exe: exe.into(), cmdline: cmdline.into(), tty: String::new() }
    }

    #[test]
    fn the_agents_own_programs_are_recognised() {
        assert_eq!(classify("C:\\Users\\me\\.local\\bin\\claude.exe", "claude"), Some(AgentType::ClaudeCode));
        assert_eq!(classify("/Users/me/.local/bin/claude", "/Users/me/.local/bin/claude --resume"), Some(AgentType::ClaudeCode));
        assert_eq!(classify("C:\\x\\codex.exe", ""), Some(AgentType::Codex));
        assert_eq!(classify("/usr/local/bin/opencode", "opencode"), Some(AgentType::Opencode));
        assert_eq!(classify("opencode-ai.exe", ""), Some(AgentType::Opencode));
        assert_eq!(classify("omp.exe", "omp"), Some(AgentType::Omp));
        assert_eq!(classify("/opt/bin/cursor-agent", ""), Some(AgentType::Cursor));
        assert_eq!(classify("CLAUDE.EXE", ""), Some(AgentType::ClaudeCode), "case does not matter");
    }

    #[test]
    fn runtimes_running_an_agent_package_are_recognised() {
        assert_eq!(classify("node.exe", "node C:\\Users\\me\\AppData\\Roaming\\npm\\node_modules\\@anthropic-ai\\claude-code\\cli.js"), Some(AgentType::ClaudeCode));
        assert_eq!(classify("/usr/bin/node", "node /usr/lib/node_modules/@openai/codex/bin/codex.js"), Some(AgentType::Codex));
        assert_eq!(classify("bun", "bun /home/me/node_modules/@oh-my-pi/pi-coding-agent/dist/cli.js"), Some(AgentType::Omp));
        assert_eq!(classify("node", "node /app/node_modules/opencode-ai/bin/opencode"), Some(AgentType::Opencode));
        assert_eq!(classify("node", "node server.js"), None);
        assert_eq!(classify("node.exe", ""), None, "an unreadable command line is not guessed at");
    }

    #[test]
    fn things_that_only_share_a_name_are_not_agents() {
        // the Claude desktop app and its Electron helpers
        assert_eq!(classify("C:\\Users\\me\\AppData\\Local\\AnthropicClaude\\app-1.0\\claude.exe", ""), None);
        assert_eq!(classify("C:\\Program Files\\WindowsApps\\Claude_1.0\\app\\Claude.exe", ""), None);
        assert_eq!(classify("C:\\x\\Claude.exe", "Claude.exe --type=renderer --lang=en"), None);
        assert_eq!(classify("/Applications/Claude.app/Contents/MacOS/Claude", ""), None);
        // package managers mentioning an agent
        assert_eq!(classify("node.exe", "node npm-cli.js install -g @anthropic-ai/claude-code"), None);
        assert_eq!(classify("node", "node /usr/lib/node_modules/npm/bin/npm-cli.js i @openai/codex"), None);
        // unrelated programs
        assert_eq!(classify("explorer.exe", ""), None);
        assert_eq!(classify("claude-helper.exe", ""), None);
        assert_eq!(classify("Cursor.exe", ""), None, "the editor is not an agent session");
    }

    #[test]
    fn a_launcher_and_the_agent_it_starts_count_once() {
        let procs = [
            p(1, 0, "WindowsTerminal.exe", ""),
            p(2, 1, "pwsh.exe", ""),
            p(3, 2, "node.exe", "node C:\\npm\\node_modules\\@openai\\codex\\bin\\codex.js"),
            p(4, 3, "C:\\npm\\node_modules\\@openai\\codex\\vendor\\codex.exe", "codex.exe"),
            p(5, 2, "C:\\bin\\claude.exe", "claude.exe"),
        ];
        let found = find_agents(&procs, &|_| None);
        assert_eq!(found.iter().map(|f| (f.pid, f.agent)).collect::<Vec<_>>(), vec![(3, AgentType::Codex), (5, AgentType::ClaudeCode)]);
        assert!(found.iter().all(|f| f.terminal == "Windows Terminal"));
    }

    #[test]
    fn two_agents_of_one_kind_in_separate_terminals_are_two() {
        let procs = [
            p(10, 1, "claude.exe", ""),
            p(11, 1, "claude.exe", ""),
            p(1, 0, "explorer.exe", ""),
        ];
        assert_eq!(find_agents(&procs, &|_| None).len(), 2);
    }

    #[test]
    fn the_folder_comes_from_the_system_and_the_session_id_from_the_command_line() {
        let procs = [p(7, 1, "/Users/me/.local/bin/claude", "claude --resume 3F2504E0-4F89-11D3-9A0C-0305E82C3301 --verbose")];
        let found = find_agents(&procs, &|pid| (pid == 7).then(|| "/Users/me/proj".to_string()));
        assert_eq!(found[0].cwd, "/Users/me/proj");
        assert_eq!(found[0].session_id, "3f2504e0-4f89-11d3-9a0c-0305e82c3301");
        let none = find_agents(&procs, &|_| None);
        assert_eq!(none[0].cwd, "", "an unreadable folder is empty, not an error");
        assert_eq!(claude_session_id("claude -r not-a-uuid"), None);
        assert_eq!(claude_session_id("claude --session-id=3f2504e0-4f89-11d3-9a0c-0305e82c3301"), Some("3f2504e0-4f89-11d3-9a0c-0305e82c3301".into()));
    }

    #[test]
    fn the_terminal_is_the_nearest_host_and_a_shell_is_the_fallback() {
        let in_code = [p(1, 0, "Code.exe", ""), p(2, 1, "pwsh.exe", ""), p(3, 2, "claude.exe", "")];
        assert_eq!(find_agents(&in_code, &|_| None)[0].terminal, "VS Code");
        let only_shell = [p(2, 1, "cmd.exe", ""), p(3, 2, "claude.exe", "")];
        assert_eq!(find_agents(&only_shell, &|_| None)[0].terminal, "Command Prompt");
        let lone = [p(3, 99, "claude.exe", "")];
        assert_eq!(find_agents(&lone, &|_| None)[0].terminal, "");
        // a parent loop (a recycled pid) cannot hang the walk
        let looped = [p(3, 4, "claude.exe", ""), p(4, 3, "x.exe", "")];
        assert_eq!(find_agents(&looped, &|_| None).len(), 1);
    }

    #[test]
    fn ps_output_is_parsed_with_its_tty_and_app_bundles() {
        let out = "  101     1 ??       /Applications/iTerm.app/Contents/MacOS/iTerm2 --server\n  202   101 ttys003  /Users/me/.local/bin/claude --resume\n  303   202 ??       /Applications/Visual Studio Code.app/Contents/MacOS/Electron --x\nbroken line\n";
        let procs = parse_ps(out);
        assert_eq!(procs.len(), 3);
        assert_eq!(procs[1].pid, 202);
        assert_eq!(procs[1].ppid, 101);
        assert_eq!(procs[1].tty, "/dev/ttys003");
        assert_eq!(procs[1].exe, "/Users/me/.local/bin/claude");
        assert_eq!(procs[0].tty, "");
        assert_eq!(procs[0].exe, "/Applications/iTerm.app/Contents/MacOS/iTerm2");
        assert_eq!(procs[2].exe, "/Applications/Visual Studio Code.app/Contents/MacOS/Electron");
        let found = find_agents(&procs, &|_| None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].terminal, "iTerm2");
        assert_eq!(found[0].tty, "/dev/ttys003");
    }

    #[test]
    fn lsof_field_output_gives_the_folders() {
        let out = "p202\nfcwd\nn/Users/me/proj\np303\nfcwd\nn/tmp/a b\nftxt\nn/usr/bin/x\n";
        let map = parse_lsof_cwd(out);
        assert_eq!(map.get(&202).map(String::as_str), Some("/Users/me/proj"));
        assert_eq!(map.get(&303).map(String::as_str), Some("/tmp/a b"));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn the_report_carries_what_the_bridge_reads() {
        let found = vec![Found { agent: AgentType::Omp, pid: 9, cwd: "C:\\w".into(), tty: String::new(), terminal: "Alacritty".into(), session_id: String::new() }];
        let body = payload(&found);
        assert_eq!(body["processes"][0]["agent"], "omp");
        assert_eq!(body["processes"][0]["pid"], 9);
        assert_eq!(body["processes"][0]["cwd"], "C:\\w");
        assert_eq!(body["processes"][0]["terminal"], "Alacritty");
    }

    #[test]
    fn the_report_is_capped() {
        let procs: Vec<Proc> = (1..=200).map(|i| p(i, 0, "claude.exe", "")).collect();
        assert_eq!(find_agents(&procs, &|_| None).len(), MAX_FOUND);
    }
}
