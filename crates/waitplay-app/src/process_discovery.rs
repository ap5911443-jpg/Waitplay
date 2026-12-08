// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Finds the coding agents that are running right now. Port of `ActiveAgentProcessDiscovery.swift` (the `ProcessSnapshot` type lives in
//! `waitplay_core::process_monitoring`).
//!
//! On macOS this is Open Island's scan unchanged: `ps -Ao pid=,ppid=,tty=,command=` for the process table, `lsof -a -p <pid> -Fn` for the
//! working directory and the transcript an agent keeps open, the process ancestry for the terminal that hosts it, `tmux list-panes` /
//! `list-clients` for agents running inside tmux. Every helper program goes through `waitplay_core::subprocess`.
//!
//! Windows has neither `ps`, `lsof` nor a TTY, so the same recognition rules run on a toolhelp process snapshot: the executable path
//! and, for the few candidate programs, the command line and the working folder (read from the process environment block) take the
//! place of the `ps` columns and the `lsof` output; the process ancestry names the hosting terminal (Windows Terminal, WezTerm,
//! Alacritty, Git Bash, ConEmu, Tabby, Hyper, an IDE, else PowerShell or Command Prompt, or WSL). There is no TTY: `terminal_tty` stays
//! `None` and the snapshot carries the `pid`. An agent started through a launcher (`node codex.js` that starts `codex`) is one chain
//! of processes of the same kind and only the outermost counts.
//!
//! Everything that parses or matches is pure: the tests inject `ps`/`lsof` output through the command runner exactly like the Swift
//! tests do.

use std::collections::{HashMap, HashSet};
use std::time::Duration;
use waitplay_core::claude::decode_hex_escaped;
use waitplay_core::process_monitoring::ProcessSnapshot;
use waitplay_core::session_state::AgentTool;
use waitplay_core::subprocess;

const PROCESS_COMMAND_TIMEOUT: Duration = Duration::from_millis(500);
const LSOF_COMMAND_TIMEOUT: Duration = Duration::from_millis(200);
/// How many parent processes are looked at when searching for the agent a launcher chain belongs to (Windows).
const ANCESTOR_DEPTH: usize = 12;

/// The tools the scanner of this operating system can see. The others (Qoder, Qwen, Factory, CodeBuddy: Open Island does not scan
/// them either) are reported as not scanned so their sessions are not aged out by a scan that could never find them.
#[cfg(any(windows, target_os = "macos"))]
pub fn scanned_tools() -> &'static [AgentTool] {
    &[
        AgentTool::ClaudeCode,
        AgentTool::Codex,
        AgentTool::GeminiCli,
        AgentTool::OpenCode,
        AgentTool::KimiCli,
        AgentTool::GrokBuild,
        AgentTool::Zcode,
        AgentTool::Hermes,
        AgentTool::Cursor,
        AgentTool::Pi,
        AgentTool::OhMyPi,
    ]
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn scanned_tools() -> &'static [AgentTool] {
    &[]
}

/// Which system the process table comes from; it decides the few rules that differ (TTY gate, hosting terminal names, launcher chains).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub enum Platform {
    /// `ps` / `lsof` text (macOS).
    Posix,
    /// A toolhelp process snapshot (Windows).
    Windows,
}

impl Platform {
    fn native() -> Platform {
        if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Posix
        }
    }
}

/// One running process (`ActiveAgentProcessDiscovery.RunningProcess`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningProcess {
    pub pid: String,
    pub parent_pid: String,
    pub terminal_tty: Option<String>,
    pub command: String,
    /// The lower-case program the command starts: the first word of a `ps` command line (Swift's `firstToken`); on Windows the image
    /// path with forward slashes and without `.exe` (it may hold spaces).
    pub executable: String,
    /// Whether the process counts as an interactive agent candidate: it has a TTY (`ps`), or on Windows it is not an Electron
    /// helper nor a desktop app.
    pub interactive: bool,
}

impl RunningProcess {
    /// A `ps` row: the executable is the first word of the command, the process is interactive when it has a TTY.
    pub fn posix(pid: &str, parent_pid: &str, terminal_tty: Option<String>, command: &str) -> RunningProcess {
        RunningProcess {
            pid: pid.to_string(),
            parent_pid: parent_pid.to_string(),
            interactive: terminal_tty.is_some(),
            terminal_tty,
            command: command.to_string(),
            executable: first_token(&command.to_lowercase()),
        }
    }
}

/// The command runner of the Swift struct (`(executablePath, arguments) -> String?`).
pub type CommandRunner = Box<dyn Fn(&str, &[&str]) -> Option<String> + Send + Sync>;

pub struct ActiveAgentProcessDiscovery {
    command_runner: CommandRunner,
    platform: Platform,
}

impl Default for ActiveAgentProcessDiscovery {
    fn default() -> Self {
        ActiveAgentProcessDiscovery::new()
    }
}

impl ActiveAgentProcessDiscovery {
    pub fn new() -> ActiveAgentProcessDiscovery {
        ActiveAgentProcessDiscovery { command_runner: Box::new(command_output), platform: Platform::native() }
    }

    /// A discovery that reads `ps` / `lsof` / `tmux` output through `command_runner` (the seam the tests use).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_command_runner(command_runner: CommandRunner) -> ActiveAgentProcessDiscovery {
        ActiveAgentProcessDiscovery { command_runner, platform: Platform::Posix }
    }

    /// The agents running on this machine right now.
    pub fn active_processes() -> Vec<ProcessSnapshot> {
        ActiveAgentProcessDiscovery::new().discover()
    }

    pub fn discover(&self) -> Vec<ProcessSnapshot> {
        match self.platform {
            Platform::Posix => {
                let processes = self.running_processes();
                self.discover_processes(&processes, &|pid| self.lsof_output(pid))
            }
            Platform::Windows => self.discover_windows(),
        }
    }

    #[cfg(windows)]
    fn discover_windows(&self) -> Vec<ProcessSnapshot> {
        let processes = win::processes();
        self.discover_processes(&processes, &|pid| {
            let cwd = win::cwd_of(pid.parse().ok()?)?;
            Some(format!("fcwd\nn{cwd}"))
        })
    }

    #[cfg(not(windows))]
    fn discover_windows(&self) -> Vec<ProcessSnapshot> {
        Vec::new()
    }

    /// The matching pass over a process table. `lsof` answers `lsof -a -p <pid> -Fn` text for a pid (on Windows the working folder in
    /// the same shape).
    pub fn discover_processes(&self, processes: &[RunningProcess], lsof: &dyn Fn(&str) -> Option<String>) -> Vec<ProcessSnapshot> {
        if processes.is_empty() {
            return Vec::new();
        }
        let scan = Scan {
            runner: &self.command_runner,
            platform: self.platform,
            processes,
            by_pid: processes.iter().map(|p| (p.pid.as_str(), p)).collect(),
            lsof,
        };
        scan.run()
    }

    fn running_processes(&self) -> Vec<RunningProcess> {
        match (self.command_runner)("/bin/ps", &["-Ao", "pid=,ppid=,tty=,command="]) {
            Some(output) => parse_ps(&output),
            None => Vec::new(),
        }
    }

    fn lsof_output(&self, pid: &str) -> Option<String> {
        (self.command_runner)("/usr/sbin/lsof", &["-a", "-p", pid, "-Fn"])
    }
}

/// `ps -Ao pid=,ppid=,tty=,command=` rows: four columns, the last one the rest of the line.
pub fn parse_ps(output: &str) -> Vec<RunningProcess> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let mut rest = trimmed;
            let mut columns = [""; 3];
            for column in columns.iter_mut() {
                let end = rest.find(char::is_whitespace)?;
                *column = &rest[..end];
                rest = rest[end..].trim_start();
            }
            let command = rest.trim();
            if command.is_empty() {
                return None;
            }
            Some(RunningProcess::posix(columns[0], columns[1], normalized_tty(Some(columns[2])), command))
        })
        .collect()
}

/// One Windows process turned into the shape the rules read. `exe` is the image path (the file name when the path could not be
/// read), `command_line` the raw command line (empty when it was not read).
#[cfg(any(windows, test))]
pub fn running_process_from_windows(pid: u32, parent_pid: u32, exe: &str, command_line: &str) -> RunningProcess {
    let image = exe.replace('\\', "/");
    let (_, rest) = split_command_line_program(command_line);
    let args = rest.replace('\\', "/").replace('"', "");
    let command = if args.trim().is_empty() { image.clone() } else { format!("{image} {}", args.trim()) };
    let lowered_image = image.to_lowercase();
    let mut executable = lowered_image.strip_suffix(".exe").unwrap_or(&lowered_image).to_string();
    if let Some(alias) = windows_runtime_alias(&executable, &command) {
        executable = alias.to_string();
    }
    let lowered_command = command.to_lowercase();
    let interactive = !(lowered_command.contains(" --type=")
        || lowered_image.contains("/windowsapps/")
        || lowered_image.contains("anthropicclaude")
        || lowered_image.contains(".app/contents/")
        || (last_path_component(&executable) == "codex" && lowered_command.contains(" app-server")));
    RunningProcess {
        pid: pid.to_string(),
        parent_pid: parent_pid.to_string(),
        terminal_tty: None,
        command,
        executable,
        interactive,
    }
}

/// Splits a Windows command line into its program token (quotes removed) and the rest.
#[cfg(any(windows, test))]
fn split_command_line_program(command_line: &str) -> (String, String) {
    let line = command_line.trim_start();
    if let Some(stripped) = line.strip_prefix('"') {
        return match stripped.find('"') {
            Some(end) => (stripped[..end].to_string(), stripped[end + 1..].trim_start().to_string()),
            None => (stripped.to_string(), String::new()),
        };
    }
    match line.find(char::is_whitespace) {
        Some(end) => (line[..end].to_string(), line[end..].trim_start().to_string()),
        None => (line.to_string(), String::new()),
    }
}

/// A runtime (`node`, `bun`, `deno`) that runs an agent's package is that agent: Windows installs the agents as npm packages started
/// through a `.cmd` shim, so the process that exists is `node cli.js`. The package manager's own commands are not agents.
#[cfg(any(windows, test))]
fn windows_runtime_alias(executable: &str, command: &str) -> Option<&'static str> {
    if !matches!(last_path_component(executable), "node" | "bun" | "deno") {
        return None;
    }
    let lowered = command.to_lowercase();
    if is_package_command(&lowered) {
        return None;
    }
    if lowered.contains("@anthropic-ai/claude-code") {
        Some("claude")
    } else if lowered.contains("@openai/codex") {
        Some("codex")
    } else if lowered.contains("cursor-agent") {
        Some("cursor-agent")
    } else {
        None
    }
}

/// A package manager's own command (`npm install -g @anthropic-ai/claude-code`) mentions an agent without being one.
#[cfg(any(windows, test))]
fn is_package_command(lowered_command: &str) -> bool {
    lowered_command.split_whitespace().any(|t| {
        matches!(t, "install" | "i" | "add" | "update" | "upgrade" | "uninstall" | "remove" | "view" | "info" | "publish" | "pack" | "dlx")
    })
}

/// Which agent a process is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgentKind {
    Codex,
    Claude,
    Cursor,
    OpenCode,
    Gemini,
    Kimi,
    Grok,
    Zcode,
    Hermes,
    Pi(PiAgentVariant),
}

/// `PiAgentVariant` of Open Island's core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PiAgentVariant {
    Pi,
    OhMyPi,
}

impl PiAgentVariant {
    fn raw_value(self) -> &'static str {
        match self {
            PiAgentVariant::Pi => "pi",
            PiAgentVariant::OhMyPi => "oh-my-pi",
        }
    }

    fn tool(self) -> AgentTool {
        match self {
            PiAgentVariant::Pi => AgentTool::Pi,
            PiAgentVariant::OhMyPi => AgentTool::OhMyPi,
        }
    }
}

/// The recognition order of the discover loop: Codex, Claude, Cursor, OpenCode, Gemini, Kimi, Grok, ZCode, Hermes, Pi / Oh My Pi.
fn classify(platform: Platform, process: &RunningProcess) -> Option<AgentKind> {
    let (command, executable) = (process.command.as_str(), process.executable.as_str());
    if is_codex_process(command, executable) {
        return Some(AgentKind::Codex);
    }
    if is_claude_process(command, executable) {
        return Some(AgentKind::Claude);
    }
    if is_cursor_agent_process(command, executable) {
        return Some(AgentKind::Cursor);
    }
    if is_open_code_process(command, executable) {
        return Some(AgentKind::OpenCode);
    }
    if is_gemini_process(command, executable) {
        return Some(AgentKind::Gemini);
    }
    if is_kimi_process(command, executable) {
        return Some(AgentKind::Kimi);
    }
    if is_grok_process(command, executable) {
        return Some(AgentKind::Grok);
    }
    if is_zcode_process_on(platform, command, executable) {
        return Some(AgentKind::Zcode);
    }
    if is_hermes_process(command, executable) {
        return Some(AgentKind::Hermes);
    }
    pi_agent_variant(command, executable).map(AgentKind::Pi)
}

/// Everything one matching pass needs.
struct Scan<'a> {
    runner: &'a CommandRunner,
    platform: Platform,
    processes: &'a [RunningProcess],
    by_pid: HashMap<&'a str, &'a RunningProcess>,
    lsof: &'a dyn Fn(&str) -> Option<String>,
}

impl Scan<'_> {
    fn run(&self) -> Vec<ProcessSnapshot> {
        let mut snapshots: Vec<ProcessSnapshot> = Vec::new();
        let mut claimed_keys: HashSet<String> = HashSet::new();
        let windows = self.platform == Platform::Windows;

        for process in self.processes {
            // Most agent detection requires a TTY (terminal-attached process).
            // OpenCode is an exception: it can run inside IDE integrated terminals
            // that don't expose a TTY in `ps` output. Let OpenCode processes
            // through so the liveness fallback can keep their sessions alive.
            // Hermes TUI/gateway processes are also TTY-less, so without this
            // exemption they would be filtered out and their hook-managed
            // sessions could be evicted by the liveness polls.
            // ZCode is an Electron app whose processes never carry a TTY.
            if !process.interactive
                && !is_open_code_process(&process.command, &process.executable)
                && !is_hermes_process(&process.command, &process.executable)
                && !is_zcode_process_on(self.platform, &process.command, &process.executable)
            {
                continue;
            }

            let Some(kind) = classify(self.platform, process) else { continue };

            // Windows: an agent started through a launcher is a chain of processes of one kind; only the outermost counts.
            if windows && self.is_inside_same_agent(process, kind) {
                continue;
            }

            match kind {
                AgentKind::Codex => {
                    let Some(snapshot) = self.codex_snapshot(process) else { continue };
                    let claim_key = format!("codex:{}", snapshot.session_id.as_deref().unwrap_or(&process.pid));
                    if !claimed_keys.insert(claim_key) {
                        continue;
                    }
                    snapshots.push(snapshot);
                }
                AgentKind::Claude => {
                    let Some(snapshot) = self.claude_snapshot(process) else { continue };
                    // No TTY on Windows: the pid tells two agents in one folder apart.
                    let fallback = if windows {
                        process.pid.as_str()
                    } else {
                        snapshot.terminal_tty.as_deref().or(snapshot.working_directory.as_deref()).unwrap_or(&process.pid)
                    };
                    let claim_key = format!("claude:{}", snapshot.session_id.as_deref().unwrap_or(fallback));
                    if !claimed_keys.insert(claim_key) {
                        continue;
                    }
                    snapshots.push(snapshot);
                }
                AgentKind::Cursor => {
                    let Some(snapshot) = self.cursor_snapshot(process) else { continue };
                    let claim_key = match &snapshot.session_id {
                        Some(session_id) => format!("cursor:{session_id}"),
                        None => {
                            let mut parts = vec!["cursor"];
                            parts.extend(snapshot.terminal_tty.as_deref());
                            parts.extend(snapshot.working_directory.as_deref());
                            parts.push(&process.pid);
                            parts.join(":")
                        }
                    };
                    if !claimed_keys.insert(claim_key) {
                        continue;
                    }
                    snapshots.push(snapshot);
                }
                AgentKind::OpenCode => {
                    let lsof_output = self.lsof_output(&process.pid);
                    let cwd = lsof_output.as_deref().and_then(working_directory);

                    // Deduplicate by TTY and working directory instead of PID.
                    // Wrappers like `npm exec` and their child `node` process share the same TTY and CWD.
                    // Treat a missing cwd as a wildcard for the TTY to match existing claims, but let concrete cwd overwrite wildcard.
                    let tty_id = process.terminal_tty.clone().unwrap_or_else(|| process.pid.clone());
                    let wildcard = format!("opencode:{tty_id}:");

                    if cwd.is_none() {
                        // Only insert wildcard if no concrete claim exists for this TTY.
                        if claimed_keys.iter().any(|key| key.starts_with(&wildcard) && *key != wildcard) {
                            continue;
                        }
                    } else if claimed_keys.remove(&wildcard) {
                        // Concrete CWD: remove any existing wildcard claim for this TTY before claiming. Also remove the orphaned
                        // snapshot that was previously appended.
                        snapshots.retain(|s| {
                            !(s.tool == Some(AgentTool::OpenCode) && s.terminal_tty == process.terminal_tty && s.working_directory.is_none())
                        });
                    }

                    let claim_key = format!("{wildcard}{}", cwd.as_deref().unwrap_or(""));
                    if !claimed_keys.insert(claim_key) {
                        continue;
                    }

                    let mut snapshot = self.base_snapshot(AgentTool::OpenCode, process, None, cwd);
                    self.apply_tmux_info(&mut snapshot, process);
                    snapshots.push(snapshot);
                }
                AgentKind::Gemini => self.push_simple(&mut snapshots, &mut claimed_keys, "gemini", AgentTool::GeminiCli, process),
                AgentKind::Kimi => self.push_simple(&mut snapshots, &mut claimed_keys, "kimi", AgentTool::KimiCli, process),
                AgentKind::Grok => self.push_simple(&mut snapshots, &mut claimed_keys, "grok", AgentTool::GrokBuild, process),
                AgentKind::Zcode => {
                    // One snapshot for the whole app: every ZCode session lives in
                    // the same Electron process, so per-session liveness is
                    // hook-driven (same fallback shape as Kimi).
                    if !claimed_keys.insert(format!("zcode:{}", process.pid)) {
                        continue;
                    }
                    let mut snapshot = self.base_snapshot(AgentTool::Zcode, process, None, None);
                    snapshot.terminal_tty = None;
                    snapshots.push(snapshot);
                }
                AgentKind::Hermes => self.push_simple(&mut snapshots, &mut claimed_keys, "hermes", AgentTool::Hermes, process),
                AgentKind::Pi(variant) => self.push_simple(&mut snapshots, &mut claimed_keys, variant.raw_value(), variant.tool(), process),
            }
        }

        snapshots
    }

    /// The shape shared by Gemini, Kimi, Grok, Hermes, Pi and Oh My Pi: one snapshot per pid with the working directory.
    fn push_simple(&self, snapshots: &mut Vec<ProcessSnapshot>, claimed_keys: &mut HashSet<String>, prefix: &str, tool: AgentTool, process: &RunningProcess) {
        if !claimed_keys.insert(format!("{prefix}:{}", process.pid)) {
            return;
        }
        let lsof_output = self.lsof_output(&process.pid);
        snapshots.push(self.base_snapshot(tool, process, None, lsof_output.as_deref().and_then(working_directory)));
    }

    fn base_snapshot(&self, tool: AgentTool, process: &RunningProcess, session_id: Option<String>, working_directory: Option<String>) -> ProcessSnapshot {
        ProcessSnapshot {
            tool: Some(tool),
            session_id,
            working_directory,
            terminal_tty: process.terminal_tty.clone(),
            terminal_app: self.terminal_app(process),
            pid: process.pid.parse().ok(),
            ..ProcessSnapshot::default()
        }
    }

    fn lsof_output(&self, pid: &str) -> Option<String> {
        (self.lsof)(pid)
    }

    /// Windows: whether an ancestor of `process` is an agent of the same kind (the process is then a part of that agent's launcher
    /// chain).
    fn is_inside_same_agent(&self, process: &RunningProcess, kind: AgentKind) -> bool {
        let mut current = process.parent_pid.as_str();
        for _ in 0..ANCESTOR_DEPTH {
            if current == process.pid {
                break; // a recycled pid made a loop
            }
            let Some(parent) = self.by_pid.get(current) else { break };
            if parent.interactive && classify(self.platform, parent) == Some(kind) {
                return true;
            }
            if parent.parent_pid == parent.pid {
                break;
            }
            current = parent.parent_pid.as_str();
        }
        false
    }

    fn codex_snapshot(&self, process: &RunningProcess) -> Option<ProcessSnapshot> {
        let lsof_output = self.lsof_output(&process.pid);
        let transcript_path = lsof_output.as_deref().and_then(best_codex_transcript_path);
        let session_id = match &transcript_path {
            Some(path) => Some(first_uuid(path)?),
            // Windows cannot list a process's open files: the id is only known when the command line names it (`codex resume <id>`),
            // else the pid identifies the agent.
            None if self.platform == Platform::Windows => first_uuid(&process.command),
            None => return None,
        };

        let mut snapshot = self.base_snapshot(AgentTool::Codex, process, session_id, lsof_output.as_deref().and_then(working_directory));
        // If terminalApp is nil and we have a TTY, try to resolve tmux info
        self.apply_tmux_info(&mut snapshot, process);
        Some(snapshot)
    }

    fn cursor_snapshot(&self, process: &RunningProcess) -> Option<ProcessSnapshot> {
        let lsof_output = self.lsof_output(&process.pid);
        let working_directory = lsof_output.as_deref().and_then(working_directory);
        let session_id = lsof_output.as_deref().and_then(cursor_conversation_id);

        if working_directory.is_none() && session_id.is_none() && self.platform != Platform::Windows {
            return None;
        }

        let mut snapshot = self.base_snapshot(AgentTool::Cursor, process, session_id, working_directory);
        self.apply_tmux_info(&mut snapshot, process);
        Some(snapshot)
    }

    fn claude_snapshot(&self, process: &RunningProcess) -> Option<ProcessSnapshot> {
        let lsof_output = self.lsof_output(&process.pid);
        let working_directory = lsof_output.as_deref().and_then(working_directory);

        // Subagent processes run in .claude/worktrees/agent-*/ directories.
        // They are tracked as metadata on the parent session, not as separate sessions.
        if let Some(cwd) = &working_directory {
            if is_claude_subagent_worktree(cwd) {
                return None;
            }
        }

        let transcript_path = lsof_output.as_deref().and_then(|output| best_claude_transcript_path(output, working_directory.as_deref()));
        let session_id = transcript_path.as_deref().and_then(first_uuid).or_else(|| claude_session_id(&process.command));

        // Windows: the pid identifies the agent even when its folder cannot be read.
        if working_directory.is_none() && session_id.is_none() && self.platform != Platform::Windows {
            return None;
        }

        let mut snapshot = self.base_snapshot(AgentTool::ClaudeCode, process, session_id, working_directory);
        snapshot.transcript_path = transcript_path;
        // If terminalApp is nil and we have a TTY, try to resolve tmux info
        self.apply_tmux_info(&mut snapshot, process);
        Some(snapshot)
    }

    /// If the terminal app is unknown and the agent has a TTY, ask tmux which pane it is in and which terminal hosts the tmux client.
    fn apply_tmux_info(&self, snapshot: &mut ProcessSnapshot, process: &RunningProcess) {
        if snapshot.terminal_app.is_some() {
            return;
        }
        let Some(agent_tty) = &process.terminal_tty else { return };
        if let Some(info) = self.resolve_tmux_info(agent_tty) {
            snapshot.terminal_app = Some(info.host_terminal_app);
            snapshot.tmux_target = Some(info.target);
            snapshot.tmux_socket_path = info.socket_path;
        }
    }

    fn terminal_app(&self, process: &RunningProcess) -> Option<String> {
        let mut current_parent_pid = process.parent_pid.as_str();
        let mut visited: HashSet<&str> = HashSet::new();
        // Windows: a PowerShell / Command Prompt is the terminal only when nothing better hosts the agent.
        let mut shell: Option<&'static str> = None;

        // pid 1 is launchd on macOS; on Windows it is an ordinary (if never used) pid.
        let root_pid = if self.platform == Platform::Windows { "0" } else { "1" };
        while !current_parent_pid.is_empty() && current_parent_pid != "0" && current_parent_pid != root_pid && visited.insert(current_parent_pid) {
            let Some(parent) = self.by_pid.get(current_parent_pid) else { break };
            if let Some(terminal_app) = recognized_terminal_app(&parent.command) {
                return Some(terminal_app.to_string());
            }
            if self.platform == Platform::Windows {
                match windows_host_label(parent) {
                    Some(WindowsHost::Terminal(label)) => return Some(label.to_string()),
                    Some(WindowsHost::Shell(label)) => {
                        shell.get_or_insert(label);
                    }
                    None => {}
                }
            }
            current_parent_pid = parent.parent_pid.as_str();
        }

        shell.map(str::to_string)
    }

    // MARK: - Tmux support

    fn resolve_tmux_path(&self) -> Option<String> {
        let candidates = ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "/usr/bin/tmux"];
        if let Some(found) = candidates.iter().find(|c| std::path::Path::new(c).is_file()) {
            return Some(found.to_string());
        }

        // Fallback to 'which'
        let output = (self.runner)("/usr/bin/which", &["tmux"])?;
        let path = output.trim();
        (!path.is_empty()).then(|| path.to_string())
    }

    fn resolve_tmux_info(&self, agent_tty: &str) -> Option<TmuxInfo> {
        let tmux_path = self.resolve_tmux_path()?;

        // Find tmux-server process to extract socket path if custom
        let mut socket_path: Option<String> = None;
        for process in self.processes {
            if is_tmux_server_process(&process.command) {
                // Extract socket path from tmux-server command line
                let parts: Vec<&str> = process.command.split(' ').filter(|p| !p.is_empty()).collect();
                for (index, part) in parts.iter().enumerate() {
                    if (*part == "-S" || *part == "-L") && index + 1 < parts.len() {
                        socket_path = Some(parts[index + 1].to_string());
                        break;
                    }
                }
                break;
            }
        }

        // Query tmux list-panes to find the pane matching our TTY
        let target = self.query_tmux_target(agent_tty, &tmux_path, socket_path.as_deref())?;

        // Find the terminal app hosting the tmux client connected to this pane
        let session_name = target.split(':').find(|p| !p.is_empty()).map(str::to_string);
        let host_terminal_app = self.find_tmux_client_terminal(&tmux_path, socket_path.as_deref(), session_name.as_deref())?;

        Some(TmuxInfo { target, host_terminal_app, socket_path })
    }

    fn query_tmux_target(&self, agent_tty: &str, tmux_path: &str, socket_path: Option<&str>) -> Option<String> {
        let mut args: Vec<&str> = Vec::new();
        if let Some(socket_path) = socket_path {
            args.extend(["-S", socket_path]);
        }
        args.extend(["list-panes", "-a", "-F", "#{pane_tty}\t#{session_name}:#{window_index}.#{pane_index}"]);

        let output = (self.runner)(tmux_path, &args)?;
        for line in output.split('\n').filter(|l| !l.is_empty()) {
            let Some((pane_tty, target)) = line.split_once('\t') else { continue };
            if pane_tty.trim() == agent_tty {
                return Some(target.trim().to_string());
            }
        }
        None
    }

    fn find_tmux_client_terminal(&self, tmux_path: &str, socket_path: Option<&str>, session_name: Option<&str>) -> Option<String> {
        // When we know the session, filter clients to that session — there may
        // be multiple tmux clients from different host terminals attached to
        // different sessions, and picking the wrong one resolves the wrong
        // terminal app.
        let mut args: Vec<&str> = Vec::new();
        if let Some(socket_path) = socket_path {
            args.extend(["-S", socket_path]);
        }
        match session_name {
            Some(session_name) => args.extend(["list-clients", "-t", session_name, "-F", "#{client_tty}"]),
            None => args.extend(["list-clients", "-F", "#{client_tty}"]),
        }

        let output = (self.runner)(tmux_path, &args)?;
        for client_tty_line in output.split('\n').filter(|l| !l.is_empty()) {
            let client_tty = client_tty_line.trim();
            if client_tty.is_empty() {
                continue;
            }

            // Find the process whose TTY matches this client TTY, then walk its parents
            for process in self.processes {
                if process.terminal_tty.as_deref() == Some(client_tty) {
                    if let Some(terminal_app) = self.terminal_app(process) {
                        return Some(terminal_app);
                    }
                }
            }
        }
        None
    }
}

struct TmuxInfo {
    target: String,
    host_terminal_app: String,
    socket_path: Option<String>,
}

fn is_tmux_server_process(command: &str) -> bool {
    let lowered = command.to_lowercase();
    lowered.contains("tmux") && lowered.contains("new-session") || lowered.ends_with("tmux-server") || lowered.contains("tmux") && lowered.contains("server")
}

// MARK: - Terminal recognition

fn recognized_terminal_app(command: &str) -> Option<&'static str> {
    let lowered = command.to_lowercase();
    let has = |needle: &str| lowered.contains(needle);

    if has("/codex.app/contents/macos/") {
        return Some("Codex.app");
    }
    if has("/cmux.app/contents/macos/cmux") {
        return Some("cmux");
    }
    // Rex shells are children of the Rex Server process, not Rex.app.
    if has("/rex server.app/contents/macos/rex") {
        return Some("Rex");
    }
    if has("/ghostty.app/contents/macos/ghostty") || lowered.ends_with("/ghostty") {
        return Some("Ghostty");
    }
    if has("/terminal.app/contents/macos/terminal") {
        return Some("Terminal");
    }
    if has("/iterm.app/contents/macos/iterm2") {
        return Some("iTerm");
    }
    if has("/kaku.app/contents/macos/kaku-gui") || lowered.ends_with("/kaku-gui") {
        return Some("Kaku");
    }
    if has("/wezterm.app/contents/macos/wezterm-gui") || lowered.ends_with("/wezterm-gui") {
        return Some("WezTerm");
    }
    if has("/warp.app/") || lowered.ends_with("/warp") {
        return Some("Warp");
    }
    if lowered.ends_with("/zellij") {
        return Some("Zellij");
    }

    // VS Code family — check forks BEFORE plain VS Code so fork apps that
    // retain the upstream "Code Helper" naming inside their Electron
    // framework aren't misidentified as VS Code (#415).
    if has("/cursor.app/") {
        return Some("Cursor");
    }
    if has("/windsurf.app/") {
        return Some("Windsurf");
    }
    if has("/trae.app/") {
        return Some("Trae");
    }
    // Zed ships as Zed.app / Zed Preview.app; both live under …/Zed*.app/
    if has("/zed.app/") || has("/zed preview.app/") || lowered.ends_with("/zed") {
        return Some("Zed");
    }
    // Conductor's agents run under the conductor-runtime sidecar and the
    // Conductor.app bundle, not a terminal.
    if has("/conductor.app/contents/macos/") || has("/com.conductor.app/") {
        return Some("Conductor");
    }
    if has("/qoder.app/") {
        return Some("Qoder");
    }
    if has("/zcode.app/contents/macos/zcode") {
        return Some("ZCode");
    }
    if has("/codebuddy.app/") {
        return Some("CodeBuddy");
    }
    if has("/visual studio code - insiders.app/") {
        return Some("VS Code Insiders");
    }
    if has("/visual studio code.app/") {
        return Some("VS Code");
    }

    // JetBrains IDEs
    if has("/intellij idea.app/") || has("/idea.app/") {
        return Some("IntelliJ IDEA");
    }
    if has("/webstorm.app/") {
        return Some("WebStorm");
    }
    if has("/pycharm.app/") {
        return Some("PyCharm");
    }
    if has("/goland.app/") {
        return Some("GoLand");
    }
    if has("/clion.app/") {
        return Some("CLion");
    }
    if has("/rubymine.app/") {
        return Some("RubyMine");
    }
    if has("/phpstorm.app/") {
        return Some("PhpStorm");
    }
    if has("/rider.app/") {
        return Some("Rider");
    }
    if has("/rustrover.app/") {
        return Some("RustRover");
    }

    None
}

/// What a Windows ancestor process is to the agents below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowsHost {
    /// A terminal, an editor or WSL: the host.
    Terminal(&'static str),
    /// Only a shell: used when nothing better hosts the agent.
    Shell(&'static str),
}

/// The name of the program that hosts an agent's terminal, from the image of an ancestor process (the Windows counterpart of
/// `recognized_terminal_app`, which reads macOS app bundle paths).
fn windows_host_label(process: &RunningProcess) -> Option<WindowsHost> {
    let name = last_path_component(&process.executable);
    let terminal = match name {
        "windowsterminal" | "wt" => "Windows Terminal",
        "wezterm-gui" | "wezterm" => "WezTerm",
        "alacritty" => "Alacritty",
        "mintty" => "Git Bash",
        "conemu64" | "conemu" | "conemuc64" | "conemuc" => "ConEmu",
        "tabby" => "Tabby",
        "hyper" => "Hyper",
        "kitty" => "kitty",
        "ghostty" => "Ghostty",
        "warp" => "Warp",
        "kaku-gui" => "Kaku",
        "zellij" => "Zellij",
        "zed" => "Zed",
        "code" => "VS Code",
        "code - insiders" => "VS Code Insiders",
        "cursor" => "Cursor",
        "windsurf" => "Windsurf",
        "trae" => "Trae",
        "qoder" => "Qoder",
        "codebuddy" => "CodeBuddy",
        "conductor" => "Conductor",
        "zcode" => "ZCode",
        "idea64" | "idea" => "IntelliJ IDEA",
        "webstorm64" | "webstorm" => "WebStorm",
        "pycharm64" | "pycharm" => "PyCharm",
        "goland64" | "goland" => "GoLand",
        "clion64" | "clion" => "CLion",
        "rubymine64" | "rubymine" => "RubyMine",
        "phpstorm64" | "phpstorm" => "PhpStorm",
        "rider64" | "rider" => "Rider",
        "rustrover64" | "rustrover" => "RustRover",
        // wsl.exe / wslhost.exe host the Linux side of a terminal session: the agent runs in WSL, inside the terminal above.
        "wsl" | "wslhost" => "WSL",
        "codex" if process.executable.contains("/windowsapps/") || process.executable.contains("/openai.codex") => "Codex.app",
        _ => "",
    };
    if !terminal.is_empty() {
        return Some(WindowsHost::Terminal(terminal));
    }
    match name {
        "powershell" | "pwsh" => Some(WindowsHost::Shell("PowerShell")),
        "cmd" => Some(WindowsHost::Shell("Command Prompt")),
        _ => None,
    }
}

// MARK: - lsof / command parsing

fn is_absolute_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    value.starts_with('/') || value.starts_with("\\\\") || (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/'))
}

/// The working directory (`fcwd` followed by its `n<path>` line) of `lsof -Fn` output.
fn working_directory(lsof_output: &str) -> Option<String> {
    let lines: Vec<&str> = lsof_output.lines().filter(|l| !l.is_empty()).collect();
    for index in 0..lines.len() {
        if lines[index] != "fcwd" {
            continue;
        }
        let Some(next_line) = lines.get(index + 1) else { continue };
        let Some(value) = next_line.strip_prefix('n') else { continue };
        let decoded = decode_hex_escaped(value.trim());
        if is_absolute_path(&decoded) {
            return Some(decoded);
        }
    }
    None
}

/// The `n<path>` entries of `lsof -Fn` output that contain `fragment` and end in `suffix`.
fn all_matching_paths(lsof_output: &str, fragment: &str, suffix: &str) -> Vec<String> {
    lsof_output
        .lines()
        .filter_map(|line| line.strip_prefix('n'))
        .map(str::trim)
        .filter(|value| value.contains(fragment) && value.ends_with(suffix))
        .map(str::to_string)
        .collect()
}

fn best_codex_transcript_path(lsof_output: &str) -> Option<String> {
    let paths = all_matching_paths(lsof_output, "/.codex/sessions/", ".jsonl");
    // the first of equal names, as Swift's `max(by:)` keeps it
    paths.into_iter().rev().max_by(|a, b| codex_rollout_sort_key(a).cmp(codex_rollout_sort_key(b)))
}

/// `URL(fileURLWithPath:).deletingPathExtension().lastPathComponent`.
fn codex_rollout_sort_key(path: &str) -> &str {
    let name = last_path_component(path);
    match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    }
}

fn is_claude_subagent_worktree(path: &str) -> bool {
    path.replace('\\', "/").contains("/.claude/worktrees/agent-")
}

fn best_claude_transcript_path(lsof_output: &str, working_directory: Option<&str>) -> Option<String> {
    let paths = all_matching_paths(lsof_output, "/.claude/projects/", ".jsonl");
    if paths.is_empty() {
        return None;
    }
    if paths.len() == 1 {
        return Some(paths[0].clone());
    }
    if let Some(cwd) = working_directory {
        let encoded_cwd = cwd.replace('/', "-");
        if let Some(preferred) = paths.iter().find(|p| p.contains(&encoded_cwd)) {
            return Some(preferred.clone());
        }
    }
    paths.into_iter().next()
}

fn cursor_conversation_id(lsof_output: &str) -> Option<String> {
    lsof_output.lines().filter_map(|line| line.strip_prefix('n')).map(str::trim).find_map(|value| {
        if value.contains("/.cursor/chats/") && value.contains("/store.db") {
            first_uuid(value)
        } else {
            None
        }
    })
}

/// The first `8-4-4-4-12` hex UUID in `text`, lower-cased.
fn first_uuid(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.len() < 36 {
        return None;
    }
    (0..=bytes.len() - 36).find_map(|start| {
        let window = &bytes[start..start + 36];
        let matches = window.iter().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { *c == b'-' } else { c.is_ascii_hexdigit() });
        // the window is all ASCII, so `start` is a character boundary
        matches.then(|| text[start..start + 36].to_lowercase())
    })
}

fn claude_session_id(command: &str) -> Option<String> {
    let tokens: Vec<&str> = command.split_whitespace().collect();
    for (index, token) in tokens.iter().enumerate() {
        if *token == "--resume" || *token == "-r" || *token == "--session-id" {
            if let Some(next) = tokens.get(index + 1) {
                if let Some(session_id) = first_uuid(next) {
                    return Some(session_id);
                }
            }
        }

        if token.starts_with("--resume=") || token.starts_with("--session-id=") {
            let value = token.split_once('=').map(|(_, v)| v).unwrap_or("");
            if let Some(session_id) = first_uuid(value) {
                return Some(session_id);
            }
        }
    }
    None
}

/// `normalizedTTY`: `??` and empty mean no terminal, a bare name gets `/dev/`.
fn normalized_tty(raw_value: Option<&str>) -> Option<String> {
    let trimmed = raw_value?.trim();
    if trimmed.is_empty() || trimmed == "??" {
        return None;
    }
    if trimmed.starts_with("/dev/") {
        return Some(trimmed.to_string());
    }
    Some(format!("/dev/{trimmed}"))
}

/// The first space-separated word (Swift's `split(separator: " ").first`).
fn first_token(lowered: &str) -> String {
    lowered.split(' ').find(|t| !t.is_empty()).unwrap_or("").to_string()
}

/// `NSString.lastPathComponent`.
fn last_path_component(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

// MARK: - Tool recognition

fn is_codex_process(command: &str, executable: &str) -> bool {
    if executable.is_empty() {
        return false;
    }
    let lowered = command.to_lowercase();
    executable == "codex" || executable.ends_with("/codex") || lowered.contains("/codex/codex")
}

fn is_cursor_agent_process(_command: &str, executable: &str) -> bool {
    executable == "cursor-agent" || executable.ends_with("/cursor-agent")
}

fn is_open_code_process(command: &str, first_token: &str) -> bool {
    let lowered = command.to_lowercase();
    if first_token.is_empty() {
        return false;
    }

    // Fast path: explicitly launched as opencode or opencode-ai
    if first_token == "opencode" || first_token == "opencode-ai" || first_token.ends_with("/opencode") || first_token.ends_with("/opencode-ai") {
        return true;
    }

    if !lowered.contains("opencode") {
        return false;
    }

    // Wrappers: npx, npm exec, yarn, pnpm dlx, bunx
    let is = |name: &str| first_token == name || first_token.ends_with(&format!("/{name}"));
    let is_package_runner = is("npx")
        || is("pnpx")
        || is("bunx")
        || (is("npm") && (lowered.contains(" exec ") || lowered.contains(" run ")))
        || (is("pnpm") && (lowered.contains(" dlx ") || lowered.contains(" exec ") || lowered.contains(" run ")))
        || is("yarn");

    if is_package_runner {
        let tokens: Vec<&str> = lowered.split(' ').filter(|t| !t.is_empty()).collect();
        let package_index = tokens.iter().position(|token| {
            if token.starts_with("@opencode-ai/") {
                return true;
            }
            let base_token = if token.starts_with('@') { *token } else { token.split('@').find(|p| !p.is_empty()).unwrap_or(token) };
            base_token == "opencode" || base_token == "opencode-ai"
        });

        if let Some(package_index) = package_index {
            const INSTALL_LIKE: [&str; 10] = ["install", "i", "add", "remove", "rm", "uninstall", "update", "upgrade", "up", "unlink"];
            let is_install_command = tokens[..package_index].iter().any(|t| INSTALL_LIKE.contains(t));
            if !is_install_command {
                return true;
            }
        }
    }

    // Node / Bun executing the specific CLI script
    let is_node = first_token == "node" || first_token.ends_with("/node") || first_token == "bun" || first_token.ends_with("/bun");
    is_node
        && (lowered.contains("/opencode-ai/")
            || lowered.contains("/@opencode-ai/")
            || lowered.contains("/node_modules/opencode/")
            || lowered.contains("/node_modules/opencode-ai/")
            || lowered.contains("/node_modules/@opencode-ai/")
            || lowered.ends_with("/.bin/opencode")
            || lowered.contains("/.bin/opencode ")
            || lowered.ends_with("/.bin/opencode-ai")
            || lowered.contains("/.bin/opencode-ai ")
            || lowered.ends_with("/.bin/@opencode-ai")
            || lowered.contains("/.bin/@opencode-ai "))
}

fn is_gemini_process(command: &str, first_token: &str) -> bool {
    if first_token.is_empty() {
        return false;
    }
    let lowered = command.to_lowercase();
    first_token == "gemini"
        || first_token.ends_with("/gemini")
        || lowered.contains("/bin/gemini")
        || lowered.contains("/google/gemini-cli")
        || lowered.contains("/@google/gemini-cli")
}

/// Matches the `kimi` CLI (Moonshot) entry-point. `kimi-info` / `kimi-mcp` /
/// `kimi-term` / `kimi-vis` / `kimi-web` are auxiliary subcommands shipped
/// alongside the main binary and must not be picked up as agent sessions.
fn is_kimi_process(_command: &str, first_token: &str) -> bool {
    if first_token.is_empty() || last_path_component(first_token) != "kimi" {
        return false;
    }
    first_token == "kimi" || first_token.ends_with("/kimi")
}

/// Matches the Grok Build / Grok CLI entry-point (`grok` under `~/.grok/bin`
/// or on PATH). Avoids matching incidental paths that merely contain the
/// substring "grok".
fn is_grok_process(_command: &str, first_token: &str) -> bool {
    if first_token.is_empty() || last_path_component(first_token) != "grok" {
        return false;
    }
    first_token == "grok" || first_token.ends_with("/grok")
}

/// Matches ZCode sessions. ZCode is an Electron desktop app: all sessions
/// run inside one app process whose command embeds the agent engine at
/// `…/ZCode.app/Contents/Resources/glm/zcode.cjs`. The Electron helper
/// processes share the framework naming and are matched by the same
/// bundle-path substring.
fn is_zcode_process(command: &str) -> bool {
    let lowered = command.to_lowercase();
    lowered.contains("/zcode.app/contents/resources/glm/zcode.cjs") || (lowered.ends_with("/zcode") && lowered.contains("/zcode.app/contents/macos/"))
}

/// `is_zcode_process`, plus the Windows install (`…\ZCode\ZCode.exe`, whose main process has no `--type=` argument).
fn is_zcode_process_on(platform: Platform, command: &str, executable: &str) -> bool {
    if is_zcode_process(command) {
        return true;
    }
    platform == Platform::Windows && executable.ends_with("/zcode") && executable.contains("/zcode/") && !command.to_lowercase().contains(" --type=")
}

/// Matches the Hermes Agent gateway (`python -m tui_gateway.entry`) and the
/// Hermes TUI process (`node .../ui-tui/dist/entry.js`). Both run TTY-less
/// under iTerm2/Terminal, and ps/lsof cannot recover Hermes' session ID,
/// so the snapshot only anchors liveness — session identity comes from
/// the hook channel.
fn is_hermes_process(command: &str, executable: &str) -> bool {
    let lowered = command.to_lowercase();
    let tokens: Vec<&str> = lowered.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }
    let executable_name = last_path_component(executable);

    // The gateway runs as `python|python3[.x] -m tui_gateway.entry`; a bare
    // substring match would also admit unrelated commands such as
    // `grep tui_gateway.entry file`, which then keep sessions alive.
    if executable_name == "python" || executable_name.starts_with("python3") {
        return tokens.windows(2).any(|pair| pair[0] == "-m" && pair[1] == "tui_gateway.entry");
    }

    if !lowered.contains("/ui-tui/dist/entry.js") {
        return false;
    }
    executable_name == "node"
}

fn pi_agent_variant(command: &str, first_token: &str) -> Option<PiAgentVariant> {
    if first_token.is_empty() {
        return None;
    }
    let lowered = command.to_lowercase();
    let binary_name = last_path_component(first_token);

    if binary_name == "omp" || lowered.contains("/@oh-my-pi/pi-coding-agent/") || lowered.contains("/node_modules/@oh-my-pi/pi-coding-agent/") {
        return Some(PiAgentVariant::OhMyPi);
    }

    if binary_name == "pi" || lowered.contains("/@earendil-works/pi-coding-agent/") || lowered.contains("/node_modules/@earendil-works/pi-coding-agent/") {
        return Some(PiAgentVariant::Pi);
    }

    None
}

/// Returns `true` when the given `ps` command string belongs to a Claude Code process.
/// Matches the official `~/.local/bin/claude` path as well as any absolute path whose
/// last component is `claude` (e.g. `~/.codefuse/.../claude`).
fn is_claude_process(command: &str, executable: &str) -> bool {
    let lowered = command.to_lowercase();
    if lowered.contains("/.local/bin/claude") {
        return true;
    }
    if executable.is_empty() {
        return false;
    }
    executable == "claude" || executable.ends_with("/claude")
}

/// Runs a helper program with the deadline Open Island gives it (`lsof` is held to a tighter one).
fn command_output(executable_path: &str, arguments: &[&str]) -> Option<String> {
    let timeout = if executable_path.ends_with("/lsof") { LSOF_COMMAND_TIMEOUT } else { PROCESS_COMMAND_TIMEOUT };
    subprocess::output(executable_path, arguments, timeout)
}

// ------------------------------------------------------------------------------------------------------------ Windows process table

#[cfg(windows)]
mod win {
    use super::{running_process_from_windows, RunningProcess};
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

    /// Programs whose command line can name an agent: the agents' own executables and the runtimes that run an agent's package.
    fn needs_command_line(exe: &str) -> bool {
        let lowered = exe.to_lowercase();
        let name = lowered.strip_suffix(".exe").unwrap_or(&lowered);
        matches!(
            name,
            "claude" | "codex" | "opencode" | "opencode-ai" | "omp" | "pi" | "cursor-agent" | "gemini" | "kimi" | "grok" | "zcode"
                | "node" | "bun" | "deno" | "python" | "python3" | "pythonw"
        )
    }

    /// The process table: pid, parent, image path and (for the candidates) command line.
    pub fn processes() -> Vec<RunningProcess> {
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
                    out.push(running_process_from_windows(pe.th32ProcessID, pe.th32ParentProcessID, &exe, &cmdline));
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
            let me = std::process::id().to_string();
            let procs = processes();
            let mine = procs.iter().find(|p| p.pid == me).expect("this process is listed");
            assert!(mine.parent_pid.parse::<u32>().unwrap() > 0);
            assert!(procs.len() > 10);
        }

        #[test]
        fn a_live_scan_runs_and_finds_no_agent_among_the_test_processes() {
            let snapshots = super::super::ActiveAgentProcessDiscovery::active_processes();
            assert!(snapshots.iter().all(|s| s.pid.is_some() && s.terminal_tty.is_none()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use waitplay_core::process_monitoring::{session_ids_with_alive_processes, AppRunning, SessionPids};
    use waitplay_core::session_state::{AgentSession, SessionPhase, SessionState};

    /// Swift multi-line string literals drop their indentation.
    fn dedent(text: &str) -> String {
        text.lines().map(str::trim).collect::<Vec<_>>().join("\n")
    }

    /// Builds a discovery over canned `ps` text and per-pid `lsof` text (the Swift tests' closure runner). `lsof` gets the pid.
    fn discovery(ps: impl AsRef<str>, lsof: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> ActiveAgentProcessDiscovery {
        let ps = dedent(ps.as_ref());
        ActiveAgentProcessDiscovery::with_command_runner(Box::new(move |executable_path, arguments| {
            if executable_path == "/bin/ps" {
                return Some(ps.clone());
            }
            if executable_path != "/usr/sbin/lsof" {
                return None;
            }
            lsof(arguments.get(2)?)
        }))
    }

    fn cwd(path: &str) -> Option<String> {
        Some(format!("fcwd\nn{path}"))
    }

    fn snapshot(tool: AgentTool, session_id: Option<&str>, cwd: Option<&str>, tty: Option<&str>, app: Option<&str>, pid: u32) -> ProcessSnapshot {
        ProcessSnapshot {
            tool: Some(tool),
            session_id: session_id.map(str::to_string),
            working_directory: cwd.map(str::to_string),
            terminal_tty: tty.map(str::to_string),
            terminal_app: app.map(str::to_string),
            pid: Some(pid),
            ..ProcessSnapshot::default()
        }
    }

    #[test]
    fn discover_only_returns_interactive_claude_and_codex_processes() {
        let found = discovery(
            "
            101 1 ?? /Users/test/.local/bin/claude --resume abc
            102 301 ttys002 claude
            201 1 ttys000 node /Users/test/.nvm/versions/node/v22/bin/codex
            202 401 ttys001 /Users/test/.nvm/versions/node/v22/lib/node_modules/@openai/codex/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/codex/codex
            301 900 ttys002 -/opt/homebrew/bin/fish
            401 900 ttys001 -/opt/homebrew/bin/fish
            900 1 ?? /Applications/Ghostty.app/Contents/MacOS/ghostty
            ",
            |pid| match pid {
                "102" => cwd("/tmp/open-island"),
                "202" => Some("fcwd\nn/tmp/open-island\nn/Users/test/.codex/sessions/2026/04/03/rollout-2026-04-03T11-42-31-019d516f-71ee-7e40-bcff-502fedac0928.jsonl".to_string()),
                other => panic!("unexpected lsof lookup for pid {other}"),
            },
        )
        .discover();

        assert_eq!(found.len(), 2);
        assert!(found.contains(&snapshot(AgentTool::ClaudeCode, None, Some("/tmp/open-island"), Some("/dev/ttys002"), Some("Ghostty"), 102)));
        assert!(found.contains(&snapshot(
            AgentTool::Codex,
            Some("019d516f-71ee-7e40-bcff-502fedac0928"),
            Some("/tmp/open-island"),
            Some("/dev/ttys001"),
            Some("Ghostty"),
            202
        )));
    }

    #[test]
    fn discover_claude_session_id_from_resume_flag_when_transcript_is_not_open() {
        let found = discovery(
            "
            102 301 ttys002 /Users/test/.local/bin/claude --resume 9df061a9-6836-4ccb-b83b-aea3196eca43 --permission-mode acceptEdits
            301 900 ttys002 -/opt/homebrew/bin/fish
            900 1 ?? /Applications/Ghostty.app/Contents/MacOS/ghostty
            ",
            |_| cwd("/tmp/open-island"),
        )
        .discover();

        assert_eq!(
            found,
            vec![snapshot(
                AgentTool::ClaudeCode,
                Some("9df061a9-6836-4ccb-b83b-aea3196eca43"),
                Some("/tmp/open-island"),
                Some("/dev/ttys002"),
                Some("Ghostty"),
                102
            )]
        );
    }

    #[test]
    fn codex_discovery_uses_newest_open_rollout_when_process_keeps_old_descriptors() {
        let found = discovery(
            "
            202 401 ttys001 /opt/homebrew/bin/codex
            401 900 ttys001 -/opt/homebrew/bin/fish
            900 1 ?? /Applications/Ghostty.app/Contents/MacOS/ghostty
            ",
            |pid| {
                assert_eq!(pid, "202", "unexpected lsof lookup for pid {pid}");
                Some(
                    "fcwd\nn/tmp/open-island\n\
                     n/Users/test/.codex/sessions/2026/05/10/rollout-2026-05-10T01-04-52-019e0db2-f3a5-7fe0-bea8-e63bd356c226.jsonl\n\
                     n/Users/test/.codex/sessions/2026/05/10/rollout-2026-05-10T01-20-29-019e0dc1-3f8b-7eb0-ae8d-04a5911e95b9.jsonl"
                        .to_string(),
                )
            },
        )
        .discover();

        assert_eq!(
            found,
            vec![snapshot(
                AgentTool::Codex,
                Some("019e0dc1-3f8b-7eb0-ae8d-04a5911e95b9"),
                Some("/tmp/open-island"),
                Some("/dev/ttys001"),
                Some("Ghostty"),
                202
            )]
        );
    }

    #[test]
    fn discover_cursor_agent_process_from_open_chat_store() {
        let found = discovery(
            "
            302 401 ttys003 /Users/test/.local/bin/cursor-agent --use-system-ca /Users/test/.local/share/cursor-agent/versions/2026.06.26/index.js
            401 500 ttys003 -/opt/homebrew/bin/fish
            500 900 ttys003 /usr/bin/login -flp test /bin/bash --noprofile --norc -c exec -l /opt/homebrew/bin/fish
            900 1 ?? /Applications/Ghostty.app/Contents/MacOS/ghostty
            ",
            |pid| {
                assert_eq!(pid, "302", "unexpected lsof lookup for pid {pid}");
                Some("fcwd\nn/tmp/simple-agent-lab\nn/Users/test/.cursor/chats/cf595f65441221b71014fd6f7b9999b2/6f7b9f8a-2bd0-48b4-a497-9801dd191d03/store.db-shm".to_string())
            },
        )
        .discover();

        assert_eq!(
            found,
            vec![snapshot(
                AgentTool::Cursor,
                Some("6f7b9f8a-2bd0-48b4-a497-9801dd191d03"),
                Some("/tmp/simple-agent-lab"),
                Some("/dev/ttys003"),
                Some("Ghostty"),
                302
            )]
        );
    }

    #[test]
    fn discover_cursor_agent_deduplicates_processes_for_same_conversation() {
        let found = discovery(
            "
            302 401 ttys003 /Users/test/.local/bin/cursor-agent --use-system-ca /Users/test/.local/share/cursor-agent/versions/2026.06.26/index.js
            303 402 ttys004 /Users/test/.local/bin/cursor-agent --use-system-ca /Users/test/.local/share/cursor-agent/versions/2026.06.26/index.js
            401 900 ttys003 -/opt/homebrew/bin/fish
            402 900 ttys004 -/opt/homebrew/bin/fish
            900 1 ?? /Applications/Ghostty.app/Contents/MacOS/ghostty
            ",
            |pid| {
                assert!(pid == "302" || pid == "303", "unexpected lsof lookup for pid {pid}");
                Some("fcwd\nn/tmp/simple-agent-lab\nn/Users/test/.cursor/chats/cf595f65441221b71014fd6f7b9999b2/6f7b9f8a-2bd0-48b4-a497-9801dd191d03/store.db".to_string())
            },
        )
        .discover();

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id.as_deref(), Some("6f7b9f8a-2bd0-48b4-a497-9801dd191d03"));
    }

    /// VS Code forks (Cursor, Windsurf, Trae, Qoder) bundle Electron's "Code
    /// Helper" inside their .app bundles. Their helper paths therefore contain
    /// both "/<fork>.app/" and "/code helper", and Open Island used to match
    /// the broad "/code helper" check first → mis-attributed every fork to
    /// stock VS Code (#415). Verify each fork is recognized correctly.
    #[test]
    fn recognizes_vs_code_fork_before_falling_back_to_vs_code() {
        let cases = [
            ("/Applications/Cursor.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper", "Cursor"),
            ("/Applications/Windsurf.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper", "Windsurf"),
            ("/Applications/Trae.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper", "Trae"),
            ("/Applications/Qoder.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper", "Qoder"),
            ("/Applications/Visual Studio Code.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper", "VS Code"),
        ];
        for (parent_command, expected_terminal) in cases {
            let ps = format!("102 301 ttys002 /Users/test/.local/bin/claude\n301 900 ttys002 -/opt/homebrew/bin/fish\n900 1 ?? {parent_command}");
            let found = discovery(&ps, |_| cwd("/tmp/open-island")).discover();
            assert_eq!(found, vec![snapshot(AgentTool::ClaudeCode, None, Some("/tmp/open-island"), Some("/dev/ttys002"), Some(expected_terminal), 102)], "{parent_command}");
        }
    }

    #[test]
    fn discover_detects_hermes_gateway_and_tui_processes() {
        let found = discovery(
            "
            601 501 ttys003 /Users/user/.hermes/hermes-agent/venv/bin/python -m tui_gateway.entry
            602 601 ttys003 /opt/homebrew/bin/node --expose-gc /Users/user/.hermes/hermes-agent/ui-tui/dist/entry.js
            603 501 ttys004 /usr/bin/python3 -m http.server
            ",
            |pid| match pid {
                "601" | "602" => cwd("/tmp/hermes-work"),
                other => panic!("unexpected lsof lookup for pid {other}"),
            },
        )
        .discover();

        let hermes: Vec<&ProcessSnapshot> = found.iter().filter(|s| s.tool == Some(AgentTool::Hermes)).collect();
        assert_eq!(hermes.len(), 2);
        assert!(hermes.contains(&&snapshot(AgentTool::Hermes, None, Some("/tmp/hermes-work"), Some("/dev/ttys003"), None, 601)));
    }

    #[test]
    fn discover_ignores_unrelated_commands_mentioning_gateway_module() {
        let found = discovery(
            "
            701 1 ?? grep tui_gateway.entry /Users/user/.hermes/hermes.log
            702 1 ?? /usr/bin/python3 -m json.tool /tmp/payload.json
            703 1 ?? /Users/user/.hermes/hermes-agent/venv/bin/python3.12 -m tui_gateway.entry
            ",
            |pid| match pid {
                "703" => cwd("/tmp/hermes-work"),
                other => panic!("unexpected lsof lookup for pid {other}"),
            },
        )
        .discover();

        let hermes: Vec<&ProcessSnapshot> = found.iter().filter(|s| s.tool == Some(AgentTool::Hermes)).collect();
        assert_eq!(hermes.len(), 1);
        assert_eq!(hermes[0].working_directory.as_deref(), Some("/tmp/hermes-work"));
    }

    #[test]
    fn discover_detects_open_code_process_without_tty() {
        let found = discovery("102 1 ?? opencode", |pid| match pid {
            "102" => cwd("/tmp/open-island"),
            other => panic!("unexpected lsof lookup for pid {other}"),
        })
        .discover();

        let open_code: Vec<&ProcessSnapshot> = found.iter().filter(|s| s.tool == Some(AgentTool::OpenCode)).collect();
        assert_eq!(open_code.len(), 1);
        assert_eq!(open_code[0].working_directory.as_deref(), Some("/tmp/open-island"));
        assert_eq!(open_code[0].terminal_tty, None);
    }

    #[test]
    fn discover_detects_pi_and_oh_my_pi_processes() {
        let found = discovery(
            "
            101 301 ttys001 /opt/homebrew/bin/pi
            102 302 ttys002 /opt/homebrew/bin/omp
            301 900 ttys001 -/opt/homebrew/bin/fish
            302 900 ttys002 -/opt/homebrew/bin/fish
            900 1 ?? /Applications/Ghostty.app/Contents/MacOS/ghostty
            ",
            |pid| cwd(&format!("/tmp/{}", if pid == "101" { "pi-project" } else { "omp-project" })),
        )
        .discover();

        assert!(found.contains(&snapshot(AgentTool::Pi, None, Some("/tmp/pi-project"), Some("/dev/ttys001"), Some("Ghostty"), 101)));
        assert!(found.contains(&snapshot(AgentTool::OhMyPi, None, Some("/tmp/omp-project"), Some("/dev/ttys002"), Some("Ghostty"), 102)));
    }

    /// Ported from the same Swift test file (it exercises `ProcessMonitoringCoordinator.sessionIDsWithAliveProcesses`).
    #[test]
    fn generic_pi_processes_do_not_keep_unrelated_sessions_alive() {
        const NOW: i64 = 1_000_000_000;
        let state = SessionState::new(vec![
            AgentSession::new("pi-a", "Pi A", AgentTool::Pi, SessionPhase::Completed, "Ready", NOW),
            AgentSession::new("omp-b", "OMP B", AgentTool::OhMyPi, SessionPhase::Completed, "Ready", NOW),
        ]);
        let processes = [
            ProcessSnapshot::new(AgentTool::Pi, None, Some("/tmp/pi"), Some("/dev/ttys001")),
            ProcessSnapshot::new(AgentTool::OhMyPi, None, Some("/tmp/omp"), Some("/dev/ttys002")),
        ];

        let alive_ids = session_ids_with_alive_processes(&state, &processes, &AppRunning::default(), NOW, "claude-process:", &SessionPids::new(), &[]);

        assert!(!alive_ids.contains("pi-a"));
        assert!(!alive_ids.contains("omp-b"));
    }

    // ---- ported from the previous scanner (discovery.rs): rules that still hold

    #[test]
    fn ps_output_is_parsed_with_its_tty() {
        let out = "  101     1 ??       /Applications/iTerm.app/Contents/MacOS/iTerm2 --server\n  202   101 ttys003  /Users/me/.local/bin/claude --resume\n  303   202 ??       /Applications/Visual Studio Code.app/Contents/MacOS/Electron --x\nbroken line\n";
        let procs = parse_ps(out);
        assert_eq!(procs.len(), 3);
        assert_eq!(procs[1].pid, "202");
        assert_eq!(procs[1].parent_pid, "101");
        assert_eq!(procs[1].terminal_tty.as_deref(), Some("/dev/ttys003"));
        assert_eq!(procs[1].command, "/Users/me/.local/bin/claude --resume");
        assert_eq!(procs[1].executable, "/users/me/.local/bin/claude");
        assert_eq!(procs[0].terminal_tty, None);
        assert_eq!(procs[2].command, "/Applications/Visual Studio Code.app/Contents/MacOS/Electron --x");
    }

    #[test]
    fn lsof_field_output_gives_the_folder() {
        assert_eq!(working_directory("p303\nfcwd\nn/tmp/a b\nftxt\nn/usr/bin/x\n").as_deref(), Some("/tmp/a b"));
        assert_eq!(working_directory("p303\nftxt\nn/usr/bin/x\n"), None);
        assert_eq!(working_directory("fcwd\nnrelative/path\n"), None);
        assert_eq!(working_directory("fcwd\nnC:\\Users\\me\\proj\n").as_deref(), Some("C:\\Users\\me\\proj"));
        assert_eq!(working_directory("fcwd\nn/tmp/\\xE8\\xAB\\x8B\n").as_deref(), Some("/tmp/請"));
    }

    #[test]
    fn claude_session_id_comes_from_the_command_line() {
        let id = "3f2504e0-4f89-11d3-9a0c-0305e82c3301";
        assert_eq!(claude_session_id("claude --resume 3F2504E0-4F89-11D3-9A0C-0305E82C3301 --verbose").as_deref(), Some(id));
        assert_eq!(claude_session_id("claude -r not-a-uuid"), None);
        assert_eq!(claude_session_id(&format!("claude --session-id={id}")).as_deref(), Some(id));
        assert_eq!(claude_session_id(&format!("claude --session-id {id}")).as_deref(), Some(id));
        assert_eq!(claude_session_id("claude"), None);
        // everything after the first `=` is the value (`split("=", maxSplits: 1).last`)
        assert_eq!(claude_session_id(&format!("claude --resume=x={id}")).as_deref(), Some(id));
    }

    #[test]
    fn claude_subagent_worktrees_are_not_sessions() {
        let found = discovery("102 301 ttys002 claude\n301 900 ttys002 -/opt/homebrew/bin/fish", |_| cwd("/Users/test/proj/.claude/worktrees/agent-abc")).discover();
        assert_eq!(found, Vec::<ProcessSnapshot>::new());
    }

    #[test]
    fn open_code_package_commands_are_not_agents() {
        let run = |command: &str| is_open_code_process(command, &first_token(&command.to_lowercase()));
        assert!(run("opencode"));
        assert!(run("/usr/local/bin/opencode --port 1"));
        assert!(run("npx opencode-ai@latest"));
        assert!(run("npm exec opencode-ai"));
        assert!(run("node /app/node_modules/opencode-ai/bin/opencode"));
        assert!(!run("npm install -g opencode-ai"));
        assert!(!run("npx install opencode"));
        assert!(!run("yarn add opencode-ai"));
        assert!(!run("grep opencode file"));
    }

    #[test]
    fn open_code_wildcard_claim_yields_to_a_concrete_working_directory() {
        // `npm exec` (cwd unreadable) and its child `node` share the TTY: one snapshot with the folder remains.
        let found = discovery(
            "
            100 1 ttys001 npx opencode-ai
            101 100 ttys001 node /app/node_modules/opencode-ai/bin/opencode
            ",
            |pid| if pid == "101" { cwd("/tmp/oc") } else { None },
        )
        .discover();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].working_directory.as_deref(), Some("/tmp/oc"));
    }

    #[test]
    fn tmux_server_commands_are_recognised() {
        assert!(is_tmux_server_process("tmux new-session -d -s main"));
        assert!(is_tmux_server_process("/opt/homebrew/bin/tmux -S /tmp/sock server"));
        assert!(is_tmux_server_process("tmux: server"));
        assert!(!is_tmux_server_process("vim notes.txt"));
    }

    #[test]
    fn the_tmux_pane_of_an_agent_names_the_hosting_terminal() {
        // tmux is found through `which`: a path that exists on this machine would not be portable
        let runner: CommandRunner = Box::new(|executable_path, arguments| match executable_path {
            "/bin/ps" => Some(
                "102 301 ttys005 claude\n301 400 ttys005 -/bin/zsh\n400 1 ?? tmux new-session -d -S /tmp/sock\n500 900 ttys001 tmux attach\n900 1 ?? /Applications/Ghostty.app/Contents/MacOS/ghostty"
                    .to_string(),
            ),
            "/usr/sbin/lsof" => cwd("/tmp/proj"),
            "/usr/bin/which" => Some("/fake/tmux".to_string()),
            "/fake/tmux" => {
                assert_eq!(&arguments[..2], ["-S", "/tmp/sock"], "the custom socket is passed on");
                if arguments.contains(&"list-panes") {
                    Some("/dev/ttys005\tmain:1.0".to_string())
                } else {
                    assert!(arguments.contains(&"list-clients") && arguments.contains(&"main"));
                    Some("/dev/ttys001".to_string())
                }
            }
            _ => None,
        });
        let found = ActiveAgentProcessDiscovery::with_command_runner(runner).discover();
        // `which` is only consulted when none of the usual tmux locations exist
        if std::path::Path::new("/opt/homebrew/bin/tmux").is_file() || std::path::Path::new("/usr/local/bin/tmux").is_file() || std::path::Path::new("/usr/bin/tmux").is_file() {
            return;
        }
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].terminal_app.as_deref(), Some("Ghostty"));
        assert_eq!(found[0].tmux_target.as_deref(), Some("main:1.0"));
        assert_eq!(found[0].tmux_socket_path.as_deref(), Some("/tmp/sock"));
    }

    #[test]
    fn the_commands_are_recorded_in_order() {
        // `discover` asks `ps` once and `lsof` once per matching process, nothing else for a plain claude in Ghostty
        let calls: std::sync::Arc<Mutex<Vec<String>>> = Default::default();
        let log = calls.clone();
        let found = ActiveAgentProcessDiscovery::with_command_runner(Box::new(move |executable_path, arguments| {
            log.lock().unwrap().push(format!("{executable_path} {}", arguments.join(" ")));
            match executable_path {
                "/bin/ps" => Some("102 301 ttys002 claude\n301 900 ttys002 -/bin/zsh\n900 1 ?? /Applications/Ghostty.app/Contents/MacOS/ghostty".to_string()),
                "/usr/sbin/lsof" => cwd("/tmp/x"),
                _ => None,
            }
        }))
        .discover();
        assert_eq!(found.len(), 1);
        assert_eq!(*calls.lock().unwrap(), vec!["/bin/ps -Ao pid=,ppid=,tty=,command=".to_string(), "/usr/sbin/lsof -a -p 102 -Fn".to_string()]);
    }

    // ---- Windows: the same rules over a toolhelp process table

    fn win_proc(pid: u32, ppid: u32, exe: &str, cmdline: &str) -> RunningProcess {
        running_process_from_windows(pid, ppid, exe, cmdline)
    }

    fn windows_discovery() -> ActiveAgentProcessDiscovery {
        ActiveAgentProcessDiscovery { command_runner: Box::new(|_, _| None), platform: Platform::Windows }
    }

    fn windows_kind(exe: &str, cmdline: &str) -> Option<AgentKind> {
        let process = win_proc(1, 0, exe, cmdline);
        process.interactive.then(|| classify(Platform::Windows, &process)).flatten()
    }

    #[test]
    fn windows_the_agents_own_programs_are_recognised() {
        assert_eq!(windows_kind("C:\\Users\\me\\.local\\bin\\claude.exe", "claude"), Some(AgentKind::Claude));
        assert_eq!(windows_kind("C:\\x\\codex.exe", ""), Some(AgentKind::Codex));
        assert_eq!(windows_kind("opencode-ai.exe", ""), Some(AgentKind::OpenCode));
        assert_eq!(windows_kind("C:\\bin\\omp.exe", "omp"), Some(AgentKind::Pi(PiAgentVariant::OhMyPi)));
        assert_eq!(windows_kind("C:\\bin\\pi.exe", "pi"), Some(AgentKind::Pi(PiAgentVariant::Pi)));
        assert_eq!(windows_kind("C:\\bin\\cursor-agent.exe", ""), Some(AgentKind::Cursor));
        assert_eq!(windows_kind("C:\\bin\\gemini.exe", ""), Some(AgentKind::Gemini));
        assert_eq!(windows_kind("C:\\bin\\kimi.exe", ""), Some(AgentKind::Kimi));
        assert_eq!(windows_kind("C:\\bin\\grok.exe", ""), Some(AgentKind::Grok));
        assert_eq!(windows_kind("CLAUDE.EXE", ""), Some(AgentKind::Claude), "case does not matter");
        assert_eq!(windows_kind("C:\\Program Files\\Git\\bin\\claude.exe", "\"C:\\Program Files\\Git\\bin\\claude.exe\" --resume"), Some(AgentKind::Claude), "paths may hold spaces");
    }

    #[test]
    fn windows_runtimes_running_an_agent_package_are_recognised() {
        assert_eq!(
            windows_kind("C:\\Program Files\\nodejs\\node.exe", "\"C:\\Program Files\\nodejs\\node.exe\" C:\\Users\\me\\AppData\\Roaming\\npm\\node_modules\\@anthropic-ai\\claude-code\\cli.js"),
            Some(AgentKind::Claude)
        );
        assert_eq!(windows_kind("node.exe", "node C:\\npm\\node_modules\\@openai\\codex\\bin\\codex.js"), Some(AgentKind::Codex));
        assert_eq!(windows_kind("bun.exe", "bun C:\\u\\node_modules\\@oh-my-pi\\pi-coding-agent\\dist\\cli.js"), Some(AgentKind::Pi(PiAgentVariant::OhMyPi)));
        assert_eq!(windows_kind("node.exe", "node C:\\app\\node_modules\\opencode-ai\\bin\\opencode"), Some(AgentKind::OpenCode));
        assert_eq!(windows_kind("node.exe", "node C:\\npm\\node_modules\\@google\\gemini-cli\\dist\\index.js"), Some(AgentKind::Gemini));
        assert_eq!(windows_kind("node.exe", "node server.js"), None);
        assert_eq!(windows_kind("node.exe", ""), None, "an unreadable command line is not guessed at");
        assert_eq!(
            windows_kind("python.exe", "python.exe -m tui_gateway.entry"),
            Some(AgentKind::Hermes),
            "the Hermes gateway has no TTY and no package"
        );
    }

    #[test]
    fn windows_things_that_only_share_a_name_are_not_agents() {
        // the Claude desktop app and its Electron helpers
        assert_eq!(windows_kind("C:\\Users\\me\\AppData\\Local\\AnthropicClaude\\app-1.0\\claude.exe", ""), None);
        assert_eq!(windows_kind("C:\\Program Files\\WindowsApps\\Claude_1.0\\app\\Claude.exe", ""), None);
        assert_eq!(windows_kind("C:\\x\\Claude.exe", "Claude.exe --type=renderer --lang=en"), None);
        assert_eq!(windows_kind("/Applications/Claude.app/Contents/MacOS/Claude", ""), None);
        // the Codex desktop app's own server
        assert_eq!(windows_kind("C:\\x\\codex.exe", "codex.exe app-server"), None);
        // package managers mentioning an agent
        assert_eq!(windows_kind("node.exe", "node npm-cli.js install -g @anthropic-ai/claude-code"), None);
        assert_eq!(windows_kind("node.exe", "node C:\\npm\\bin\\npm-cli.js i @openai/codex"), None);
        // unrelated programs
        assert_eq!(windows_kind("explorer.exe", ""), None);
        assert_eq!(windows_kind("claude-helper.exe", ""), None);
        assert_eq!(windows_kind("Cursor.exe", ""), None, "the editor is not an agent session");
    }

    #[test]
    fn windows_a_launcher_and_the_agent_it_starts_count_once() {
        let processes = [
            win_proc(1, 0, "WindowsTerminal.exe", ""),
            win_proc(2, 1, "pwsh.exe", ""),
            win_proc(3, 2, "C:\\Program Files\\nodejs\\node.exe", "node C:\\npm\\node_modules\\@openai\\codex\\bin\\codex.js"),
            win_proc(4, 3, "C:\\npm\\node_modules\\@openai\\codex\\vendor\\codex.exe", "codex.exe"),
            win_proc(5, 2, "C:\\bin\\claude.exe", "claude.exe"),
        ];
        let found = windows_discovery().discover_processes(&processes, &|_| cwd("C:\\work"));
        assert_eq!(found.iter().map(|s| (s.pid, s.tool)).collect::<Vec<_>>(), vec![(Some(3), Some(AgentTool::Codex)), (Some(5), Some(AgentTool::ClaudeCode))]);
        assert!(found.iter().all(|s| s.terminal_app.as_deref() == Some("Windows Terminal") && s.terminal_tty.is_none()));
        assert!(found.iter().all(|s| s.working_directory.as_deref() == Some("C:\\work")));
    }

    #[test]
    fn windows_two_agents_of_one_kind_in_separate_terminals_are_two_even_in_one_folder() {
        let processes = [win_proc(10, 1, "claude.exe", ""), win_proc(11, 1, "claude.exe", ""), win_proc(1, 0, "explorer.exe", "")];
        let found = windows_discovery().discover_processes(&processes, &|_| cwd("C:\\same"));
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn windows_an_agent_whose_folder_cannot_be_read_is_still_found_by_its_pid() {
        let processes = [win_proc(10, 1, "C:\\bin\\claude.exe", "claude.exe")];
        let found = windows_discovery().discover_processes(&processes, &|_| None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].pid, Some(10));
        assert_eq!(found[0].working_directory, None);
    }

    #[test]
    fn windows_the_session_id_comes_from_the_command_line() {
        let processes = [win_proc(7, 1, "C:\\bin\\claude.exe", "\"C:\\bin\\claude.exe\" --resume 3F2504E0-4F89-11D3-9A0C-0305E82C3301 --verbose")];
        let found = windows_discovery().discover_processes(&processes, &|pid| (pid == "7").then(|| "fcwd\nnC:\\Users\\me\\proj".to_string()));
        assert_eq!(found[0].session_id.as_deref(), Some("3f2504e0-4f89-11d3-9a0c-0305e82c3301"));
        assert_eq!(found[0].working_directory.as_deref(), Some("C:\\Users\\me\\proj"));
    }

    #[test]
    fn windows_the_terminal_is_the_nearest_host_and_a_shell_is_the_fallback() {
        let terminal_of = |processes: &[RunningProcess]| windows_discovery().discover_processes(processes, &|_| None)[0].terminal_app.clone();
        let in_code = [win_proc(1, 0, "Code.exe", ""), win_proc(2, 1, "pwsh.exe", ""), win_proc(3, 2, "claude.exe", "")];
        assert_eq!(terminal_of(&in_code).as_deref(), Some("VS Code"));
        let only_shell = [win_proc(2, 1, "cmd.exe", ""), win_proc(3, 2, "claude.exe", "")];
        assert_eq!(terminal_of(&only_shell).as_deref(), Some("Command Prompt"));
        let lone = [win_proc(3, 99, "claude.exe", "")];
        assert_eq!(terminal_of(&lone), None);
        // a parent loop (a recycled pid) cannot hang the walk
        let looped = [win_proc(3, 4, "claude.exe", ""), win_proc(4, 3, "x.exe", "")];
        assert_eq!(windows_discovery().discover_processes(&looped, &|_| None).len(), 1);
        // a terminal above the shell wins over the shell
        let in_wezterm = [win_proc(1, 0, "wezterm-gui.exe", ""), win_proc(2, 1, "pwsh.exe", ""), win_proc(3, 2, "claude.exe", "")];
        assert_eq!(terminal_of(&in_wezterm).as_deref(), Some("WezTerm"));
    }

    #[test]
    fn windows_hosts_are_named() {
        let host = |exe: &str| match windows_host_label(&win_proc(1, 0, exe, "")) {
            Some(WindowsHost::Terminal(label)) | Some(WindowsHost::Shell(label)) => Some(label),
            None => None,
        };
        assert_eq!(host("C:\\x\\WindowsTerminal.exe"), Some("Windows Terminal"));
        assert_eq!(host("alacritty.exe"), Some("Alacritty"));
        assert_eq!(host("mintty.exe"), Some("Git Bash"));
        assert_eq!(host("ConEmu64.exe"), Some("ConEmu"));
        assert_eq!(host("Tabby.exe"), Some("Tabby"));
        assert_eq!(host("Hyper.exe"), Some("Hyper"));
        assert_eq!(host("Code - Insiders.exe"), Some("VS Code Insiders"));
        assert_eq!(host("Cursor.exe"), Some("Cursor"));
        assert_eq!(host("idea64.exe"), Some("IntelliJ IDEA"));
        assert_eq!(host("rustrover64.exe"), Some("RustRover"));
        assert_eq!(host("Zed.exe"), Some("Zed"));
        assert_eq!(host("wsl.exe"), Some("WSL"));
        assert_eq!(host("pwsh.exe"), Some("PowerShell"));
        assert_eq!(host("explorer.exe"), None);
    }

    #[test]
    fn windows_wsl_ancestry_is_the_wsl_terminal() {
        let processes = [win_proc(1, 0, "WindowsTerminal.exe", ""), win_proc(2, 1, "wsl.exe", ""), win_proc(3, 2, "claude.exe", "")];
        let found = windows_discovery().discover_processes(&processes, &|_| None);
        assert_eq!(found[0].terminal_app.as_deref(), Some("WSL"));
    }

    #[test]
    fn windows_zcode_and_hermes_need_no_console() {
        let processes = [
            win_proc(1, 0, "C:\\Users\\me\\AppData\\Local\\Programs\\ZCode\\ZCode.exe", "ZCode.exe"),
            win_proc(2, 1, "C:\\Users\\me\\AppData\\Local\\Programs\\ZCode\\ZCode.exe", "ZCode.exe --type=renderer"),
        ];
        let found = windows_discovery().discover_processes(&processes, &|_| None);
        assert_eq!(found.iter().map(|s| (s.pid, s.tool)).collect::<Vec<_>>(), vec![(Some(1), Some(AgentTool::Zcode))]);
    }

    #[test]
    fn the_windows_command_line_is_split_into_program_and_arguments() {
        assert_eq!(split_command_line_program("\"C:\\a b\\x.exe\" --one two"), ("C:\\a b\\x.exe".to_string(), "--one two".to_string()));
        assert_eq!(split_command_line_program("x.exe --one"), ("x.exe".to_string(), "--one".to_string()));
        assert_eq!(split_command_line_program(""), (String::new(), String::new()));
        let p = win_proc(9, 1, "C:\\Program Files\\nodejs\\node.exe", "\"C:\\Program Files\\nodejs\\node.exe\" \"C:\\x\\cli.js\" -r");
        assert_eq!(p.command, "C:/Program Files/nodejs/node.exe C:/x/cli.js -r");
        assert_eq!(p.executable, "c:/program files/nodejs/node");
    }

    #[test]
    fn scanned_tools_lists_only_what_open_island_scans() {
        if cfg!(any(windows, target_os = "macos")) {
            let tools = scanned_tools();
            assert_eq!(tools.len(), 11);
            assert!(tools.contains(&AgentTool::Hermes) && tools.contains(&AgentTool::OhMyPi));
            assert!(!tools.contains(&AgentTool::Qoder) && !tools.contains(&AgentTool::QwenCode));
        }
    }
}
