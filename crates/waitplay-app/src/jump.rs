//! One-click jump back to the exact place an agent session runs in: the tab or pane of a terminal, the window of an editor.
//!
//! [`plan`] is pure: from what the hook reported (terminal identifiers, working folder, terminal device) and the application that
//! hosts the agent it works out WHICH commands bring that place to the front. [`execute`] runs a plan through a [`Host`] (the part
//! that differs per operating system, in `platform/macos.rs` and `platform/windows.rs`).
//!
//! Safety: nothing is ever run through a shell. Programs get an argument list, AppleScript text is built only from values that
//! passed an allow-list (see `waitplay_core::term_env`) or were quoted by [`quote`], and anything that does not pass is left out
//! of the plan instead of being escaped: the jump then falls back to bringing the hosting application forward.

#![allow(dead_code)] // each platform uses its own half of this module; the tests use all of it

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
pub use waitplay_core::term_env::TermEnv;
use waitplay_core::term_env::clean;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Mac,
    Windows,
}

/// The command line programs a plan may start. Which file that is differs per system (see [`tool_candidates`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Tmux,
    Zellij,
    Wezterm,
    Kaku,
    Kitten,
    /// `wsl.exe`: runs a Linux command inside a WSL distribution (tmux or Zellij in WSL).
    Wsl,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cmd {
    pub tool: Tool,
    pub args: Vec<String>,
}

/// A terminal multiplexer: it has to switch to the agent's window and pane before the terminal around it can be found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mux {
    Tmux { pane: String, socket: Option<String>, wsl: Option<String> },
    Zellij { pane: u32, session: Option<String>, wsl: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// AppleScript that selects the place and answers "matched" when it found it.
    Script(String),
    /// A command that selects the place; success is exit code 0. `activate`: then bring the hosting application forward too.
    Run { cmd: Cmd, activate: bool },
    /// Ask the cmux terminal, over its local socket, to focus a surface.
    Cmux { socket: Option<String>, surface: String },
    /// A code editor: opening the folder again focuses the window that already shows it. `host` is the editor's application id.
    OpenFolder { host: String, folder: String },
    /// Bring the hosting application (or its window) forward. `host` is its application id, empty when unknown.
    Activate { host: String },
}

/// What [`plan`] decided. The `host` steps are a chain: they run in order until one succeeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Multiplexer steps; all of them run, first.
    pub mux: Vec<Mux>,
    pub host: Vec<Step>,
    /// A multiplexer is in the way: the agent's own terminal device says nothing about the terminal tab, the multiplexer's client
    /// does. [`execute`] then re-plans `host` with the client's device (macOS).
    pub via_client: bool,
}

/// The system dependent half of a jump.
pub trait Host {
    /// Runs a command; its output when it exited with code 0 within a few seconds, `None` otherwise.
    fn run(&mut self, cmd: &Cmd) -> Option<String>;
    /// Runs AppleScript; its trimmed output (macOS only, `None` elsewhere).
    fn applescript(&mut self, script: &str) -> Option<String>;
    /// Opens `folder` with the editor `host`; `true` when that was started.
    fn open_folder(&mut self, host: &str, folder: &str) -> bool;
    /// Brings the hosting application forward; `false` when there is nothing to bring.
    fn activate(&mut self, host: &str) -> bool;
    /// Focuses a cmux surface; `false` when cmux cannot be reached.
    fn cmux(&mut self, socket: Option<&str>, surface: &str) -> bool;
    /// The application hosting the terminal device `tty` (macOS: a multiplexer's client terminal); the host is then also what
    /// [`Host::activate`] brings forward.
    fn host_of_tty(&mut self, tty: &str) -> Option<String>;
}

// ------------------------------------------------------------------------------------------------------------- recognising hosts

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    AppleTerminal,
    ITerm,
    Ghostty,
    Warp,
    WezTerm,
    Kaku,
    Kitty,
    Cmux,
    Editor,
    WindowsTerminal,
    Other,
}

const JETBRAINS_EXES: [&str; 11] = ["idea", "pycharm", "webstorm", "goland", "clion", "rubymine", "phpstorm", "rider", "rustrover", "datagrip", "studio"];

/// What kind of application `host` is: a bundle identifier on macOS, the executable's file stem on Windows.
pub fn kind_of(os: Os, host: &str) -> Kind {
    match os {
        Os::Mac => match host {
            "com.apple.Terminal" => Kind::AppleTerminal,
            "com.googlecode.iterm2" => Kind::ITerm,
            "com.mitchellh.ghostty" => Kind::Ghostty,
            "com.github.wez.wezterm" => Kind::WezTerm,
            "fun.tw93.kaku" => Kind::Kaku,
            "net.kovidgoyal.kitty" => Kind::Kitty,
            "com.cmuxterm.app" => Kind::Cmux,
            b if b.starts_with("dev.warp.") => Kind::Warp,
            b if b.starts_with("com.microsoft.VSCode")
                || b.starts_with("com.todesktop.")
                || b.starts_with("com.exafunction.windsurf")
                || b.starts_with("com.trae.")
                || b == "cn.trae.app"
                || b.starts_with("com.qoder.")
                || b.starts_with("com.vscodium")
                || b.starts_with("dev.zed.Zed")
                || b.starts_with("com.jetbrains.") =>
            {
                Kind::Editor
            }
            _ => Kind::Other,
        },
        Os::Windows => {
            let h = host.to_ascii_lowercase();
            let h = h.strip_suffix(".exe").unwrap_or(&h);
            match h {
                "windowsterminal" | "wt" => Kind::WindowsTerminal,
                "wezterm-gui" | "wezterm" => Kind::WezTerm,
                "code" | "code - insiders" | "cursor" | "windsurf" | "trae" | "qoder" | "codium" | "zed" => Kind::Editor,
                s if JETBRAINS_EXES.iter().any(|p| s.starts_with(p)) => Kind::Editor,
                _ => Kind::Other,
            }
        }
    }
}

/// The hosting application as far as the environment of the agent says it (a multiplexer hides it from the process tree).
pub fn host_from_env(os: Os, env: &TermEnv) -> Option<String> {
    let get = |k: &str| env.get(k).and_then(|v| clean(k, v));
    match os {
        Os::Mac => {
            if let Some(b) = get("bundle").filter(|b| kind_of(Os::Mac, b) != Kind::Other) {
                return Some(b);
            }
            let program = get("program").unwrap_or_default().to_ascii_lowercase();
            let id = match program.as_str() {
                "apple_terminal" => "com.apple.Terminal",
                "iterm.app" | "iterm2" => "com.googlecode.iterm2",
                "ghostty" => "com.mitchellh.ghostty",
                "wezterm" => "com.github.wez.wezterm",
                "kaku" => "fun.tw93.kaku",
                "vscode" if get("cursor").is_some() => "com.todesktop.230313mzl4w4u92",
                "vscode" => "com.microsoft.VSCode",
                "vscode-insiders" => "com.microsoft.VSCodeInsiders",
                "windsurf" => "com.exafunction.windsurf",
                "zed" => "dev.zed.Zed",
                p if p.contains("warp") => "dev.warp.Warp-Stable",
                _ if get("cmuxSurface").is_some() => "com.cmuxterm.app",
                _ if get("kittyWindow").is_some() => "net.kovidgoyal.kitty",
                _ if get("warp").is_some() => "dev.warp.Warp-Stable",
                _ => return None,
            };
            Some(id.to_string())
        }
        Os::Windows => {
            if get("program").is_some_and(|p| p.eq_ignore_ascii_case("wezterm")) {
                Some("wezterm-gui".to_string())
            } else if get("wtSession").is_some() {
                Some("windowsterminal".to_string())
            } else {
                None
            }
        }
    }
}

/// `host` when it is a terminal or editor we know, otherwise what the environment points at (else `host` itself).
pub fn effective_host(os: Os, host: &str, env: &TermEnv) -> String {
    if kind_of(os, host) != Kind::Other {
        return host.to_string();
    }
    host_from_env(os, env).unwrap_or_else(|| host.to_string())
}

// --------------------------------------------------------------------------------------------------------------------- validation

/// A terminal device ("/dev/ttys003", or "ttys003" as `ps` prints it) in its "/dev/..." form; `None` for anything else.
pub fn valid_tty(tty: &str) -> Option<String> {
    let t = tty.trim();
    if t.is_empty() || t.len() > 40 || !t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '.')) || t.contains("..") {
        return None;
    }
    let full = if t.starts_with('/') { t.to_string() } else { format!("/dev/{t}") };
    (full.starts_with("/dev/") && full.len() > 5).then_some(full)
}

/// An absolute folder path without control characters (and, on Windows, without the characters a file name cannot have).
fn valid_dir(os: Os, dir: &str) -> Option<String> {
    let d = match os {
        Os::Mac => dir.trim_end_matches('/'),
        Os::Windows => dir.trim_end_matches(['/', '\\']),
    };
    if dir.is_empty() || dir.chars().count() > 400 || dir.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')) {
        return None;
    }
    let ok = match os {
        Os::Mac => dir.starts_with('/'),
        Os::Windows => {
            let b = dir.as_bytes();
            let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
            (drive || dir.starts_with("\\\\")) && !dir[2..].contains(['"', '<', '>', '|', '*', '?'])
        }
    };
    // the root of a drive or of the system is kept as it is; anything else loses its trailing separator
    ok.then(|| if d.is_empty() || (os == Os::Windows && d.len() == 2) { dir.to_string() } else { d.to_string() })
}

/// `s` as an AppleScript string literal: backslash and double quote escaped, which is all a literal needs.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if matches!(c, '\\' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

// ------------------------------------------------------------------------------------------------------------------- AppleScript

fn terminal_script(tty: &str) -> String {
    format!(
        "tell application \"Terminal\"\nactivate\nrepeat with w in windows\nrepeat with t in tabs of w\nif (tty of t as text) is {tty} then\nset selected of t to true\nset index of w to 1\nreturn \"matched\"\nend if\nend repeat\nend repeat\nend tell\nreturn \"\"",
        tty = quote(tty)
    )
}

fn iterm_script(session: Option<&str>, tty: Option<&str>) -> String {
    let mut conds: Vec<String> = Vec::new();
    if let Some(s) = session {
        conds.push(format!("(id of s as text) is {}", quote(s)));
    }
    if let Some(t) = tty {
        conds.push(format!("(tty of s as text) is {}", quote(t)));
    }
    format!(
        "tell application \"iTerm\"\nactivate\nrepeat with w in windows\nrepeat with t in tabs of w\nrepeat with s in sessions of t\nif {cond} then\nselect w\ntell w to select t\nselect s\nreturn \"matched\"\nend if\nend repeat\nend repeat\nend repeat\nend tell\nreturn \"\"",
        cond = conds.join(" or ")
    )
}

fn ghostty_script(terminal: Option<&str>, cwd: Option<&str>) -> String {
    let pass = |cond: String| {
        format!("repeat with w in windows\nrepeat with t in tabs of w\nrepeat with c in terminals of t\nif {cond} then\nactivate window w\nselect tab t\nfocus c\nreturn \"matched\"\nend if\nend repeat\nend repeat\nend repeat\n")
    };
    let mut body = String::new();
    if let Some(id) = terminal {
        body.push_str(&pass(format!("(id of c as text) is {}", quote(id))));
    }
    if let Some(dir) = cwd {
        body.push_str(&pass(format!("(working directory of c as text) is {}", quote(dir))));
    }
    format!("tell application \"Ghostty\"\nactivate\n{body}end tell\nreturn \"\"")
}

// ------------------------------------------------------------------------------------------------------------------- the plan

pub fn argv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// A tmux command, run directly or inside a WSL distribution.
pub fn tmux_cmd(wsl: Option<&str>, socket: Option<&str>, args: &[&str]) -> Cmd {
    let mut a: Vec<String> = Vec::new();
    if let Some(d) = wsl {
        a.extend(argv(&["-d", d, "--exec", "tmux"]));
    }
    if let Some(s) = socket {
        a.extend(argv(&["-S", s]));
    }
    a.extend(argv(args));
    Cmd { tool: if wsl.is_some() { Tool::Wsl } else { Tool::Tmux }, args: a }
}

pub fn zellij_cmd(wsl: Option<&str>, session: Option<&str>, args: &[&str]) -> Cmd {
    let mut a: Vec<String> = Vec::new();
    if let Some(d) = wsl {
        a.extend(argv(&["-d", d, "--exec", "zellij"]));
    }
    if let Some(s) = session {
        a.extend(argv(&["--session", s]));
    }
    a.extend(argv(args));
    Cmd { tool: if wsl.is_some() { Tool::Wsl } else { Tool::Zellij }, args: a }
}

/// The steps that bring the place of an agent forward once the multiplexer (if any) has been dealt with.
/// `tty` is the terminal device of the terminal tab (never the agent's own when a multiplexer is in between); `in_mux`: the agent
/// runs inside a multiplexer, so what the environment says about its terminal may belong to another terminal than the attached one.
pub fn host_steps(os: Os, env: &TermEnv, cwd: &str, tty: Option<&str>, host: &str, in_mux: bool) -> Vec<Step> {
    let host = effective_host(os, host, env);
    let get = |k: &str| env.get(k).and_then(|v| clean(k, v));
    let local = |k: &str| if in_mux { None } else { get(k) };
    let tty = tty.and_then(valid_tty);
    let dir = valid_dir(os, cwd);
    let mut steps: Vec<Step> = Vec::new();
    match kind_of(os, &host) {
        Kind::AppleTerminal => {
            if let Some(t) = &tty {
                steps.push(Step::Script(terminal_script(t)));
            }
        }
        Kind::ITerm => {
            let session = local("itermSession");
            if session.is_some() || tty.is_some() {
                steps.push(Step::Script(iterm_script(session.as_deref(), tty.as_deref())));
            }
        }
        Kind::Ghostty => {
            let id = local("ghosttyTerminal");
            let at = if in_mux { None } else { dir.clone() };
            if id.is_some() || at.is_some() {
                steps.push(Step::Script(ghostty_script(id.as_deref(), at.as_deref())));
            }
        }
        k @ (Kind::WezTerm | Kind::Kaku) => {
            if let Some(pane) = local("weztermPane") {
                let cmd = Cmd { tool: if k == Kind::Kaku { Tool::Kaku } else { Tool::Wezterm }, args: argv(&["cli", "activate-pane", "--pane-id", &pane]) };
                steps.push(Step::Run { cmd, activate: true });
            }
        }
        Kind::Kitty => {
            if let Some(win) = local("kittyWindow") {
                let mut a = argv(&["@"]);
                if let Some(to) = local("kittyListen") {
                    a.extend(["--to".to_string(), to]);
                }
                a.extend(argv(&["focus-window", "--match", &format!("id:{win}")]));
                steps.push(Step::Run { cmd: Cmd { tool: Tool::Kitten, args: a }, activate: true });
            }
        }
        Kind::Cmux => {
            if let Some(surface) = local("cmuxSurface") {
                steps.push(Step::Cmux { socket: local("cmuxSocket"), surface });
            }
        }
        Kind::Editor => {
            if let Some(folder) = dir {
                steps.push(Step::OpenFolder { host: host.clone(), folder });
            }
        }
        // Warp has no way to pick a tab from outside, Windows Terminal none to pick a tab of a given process: the application
        // (window) it is
        Kind::Warp | Kind::WindowsTerminal | Kind::Other => {}
    }
    steps.push(Step::Activate { host });
    steps
}

/// The plan for one session: `env` is what the hook reported, `cwd` and `tty` the agent's folder and terminal device, `host` the
/// application the agent's process tree leads to (a macOS bundle identifier, a Windows executable name; empty when none).
pub fn plan(os: Os, env: &TermEnv, cwd: &str, tty: &str, host: &str) -> Plan {
    let get = |k: &str| env.get(k).and_then(|v| clean(k, v));
    let wsl = if os == Os::Windows { get("wslDistro") } else { None };
    let mut mux = Vec::new();
    if let Some(pane) = get("tmuxPane") {
        mux.push(Mux::Tmux { pane, socket: get("tmuxSocket"), wsl: wsl.clone() });
    }
    if let Some(pane) = get("zellijPane").and_then(|p| p.parse::<u32>().ok()) {
        mux.push(Mux::Zellij { pane, session: get("zellijSession"), wsl });
    }
    let in_mux = !mux.is_empty();
    // inside a multiplexer the agent's terminal device is the multiplexer's pseudo terminal, not the one of the tab
    let own_tty = if in_mux { None } else { Some(tty) };
    Plan { via_client: in_mux && os == Os::Mac, host: host_steps(os, env, cwd, own_tty, host, in_mux), mux }
}

// ------------------------------------------------------------------------------------------------------------------ execution

/// The tty and session of the tmux client to use: the first client attached to `session`, else the first client at all.
fn pick_client(listing: &str, session: &str) -> Option<(String, String)> {
    let rows: Vec<(String, String)> = listing
        .lines()
        .filter_map(|l| {
            let (tty, sess) = l.split_once('\t')?;
            (!tty.trim().is_empty()).then(|| (tty.trim().to_string(), sess.trim().to_string()))
        })
        .collect();
    rows.iter().find(|r| r.1 == session).or_else(|| rows.first()).cloned()
}

/// The tab position (0-based) of pane `pane` in the output of `zellij action list-panes --json --tab`.
pub fn zellij_tab_of(json: &str, pane: u32) -> Option<u32> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    v.as_array()?
        .iter()
        .find(|p| p.get("id").and_then(|i| i.as_u64()) == Some(pane as u64) && p.get("is_plugin").and_then(|b| b.as_bool()) != Some(true))?
        .get("tab_position")?
        .as_u64()
        .and_then(|t| u32::try_from(t).ok())
}

/// Selects the agent's window and pane in its multiplexer. Answers whether it did and, for tmux, the device of the terminal client
/// showing it.
fn run_mux(m: &Mux, h: &mut dyn Host) -> (bool, Option<String>) {
    match m {
        Mux::Tmux { pane, socket, wsl } => {
            let t = |args: &[&str]| tmux_cmd(wsl.as_deref(), socket.as_deref(), args);
            let Some(session) = h.run(&t(&["display-message", "-p", "-t", pane, "#{session_name}"])).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
                return (false, None);
            };
            // with a client attached somewhere, that client is pointed at the session first (outside tmux there is no "current client")
            let listing = h.run(&t(&["list-clients", "-F", "#{client_tty}\t#{client_session}"])).unwrap_or_default();
            let client = pick_client(&listing, &session);
            if let Some((tty, attached)) = &client {
                if *attached != session {
                    let _ = h.run(&t(&["switch-client", "-c", tty, "-t", &session]));
                }
            }
            let _ = h.run(&t(&["select-window", "-t", pane]));
            let selected = h.run(&t(&["select-pane", "-t", pane])).is_some();
            (selected, client.map(|c| c.0))
        }
        Mux::Zellij { pane, session, wsl } => {
            let z = |args: &[&str]| zellij_cmd(wsl.as_deref(), session.as_deref(), args);
            let Some(tab) = h.run(&z(&["action", "list-panes", "--json", "--tab"])).and_then(|l| zellij_tab_of(&l, *pane)) else {
                return (false, None);
            };
            (h.run(&z(&["action", "go-to-tab", &(tab + 1).to_string()])).is_some(), None)
        }
    }
}

/// The application the chain ends by activating.
fn activate_host(steps: &[Step]) -> &str {
    steps.iter().find_map(|s| if let Step::Activate { host } = s { Some(host.as_str()) } else { None }).unwrap_or("")
}

fn run_chain(steps: &[Step], h: &mut dyn Host) -> bool {
    for step in steps {
        match step {
            Step::Script(s) => {
                if h.applescript(s).as_deref() == Some("matched") {
                    return true;
                }
            }
            Step::Run { cmd, activate } => {
                if h.run(cmd).is_some() {
                    if *activate {
                        h.activate(activate_host(steps));
                    }
                    return true;
                }
            }
            Step::Cmux { socket, surface } => {
                if h.cmux(socket.as_deref(), surface) {
                    h.activate(activate_host(steps));
                    return true;
                }
            }
            Step::OpenFolder { host, folder } => {
                if h.open_folder(host, folder) {
                    return true;
                }
            }
            Step::Activate { host } => return h.activate(host),
        }
    }
    false
}

/// Brings the place of a session forward. `true` when something was brought forward (a pane selected, a window or application
/// activated).
pub fn execute(os: Os, env: &TermEnv, cwd: &str, tty: &str, host: &str, h: &mut dyn Host) -> bool {
    let p = plan(os, env, cwd, tty, host);
    let mut client = None;
    let mut selected = false;
    for m in &p.mux {
        let (ok, c) = run_mux(m, h);
        selected |= ok;
        client = c.or(client);
    }
    let steps = match (p.via_client, client) {
        (true, Some(tty)) => {
            let host = h.host_of_tty(&tty).unwrap_or_else(|| host.to_string());
            host_steps(os, env, cwd, Some(&tty), &host, true)
        }
        _ => p.host,
    };
    run_chain(&steps, h) || selected
}

// -------------------------------------------------------------------------------------------------------------- running programs

/// Where `tool` may live. macOS apps start with a bare PATH, so the usual install places are listed.
pub fn tool_candidates(os: Os, tool: Tool, home: &str) -> Vec<String> {
    match (os, tool) {
        (Os::Mac, Tool::Tmux) => ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "/usr/bin/tmux"].map(String::from).to_vec(),
        (Os::Mac, Tool::Zellij) => vec![format!("{home}/.local/bin/zellij"), "/opt/homebrew/bin/zellij".into(), "/usr/local/bin/zellij".into(), format!("{home}/.cargo/bin/zellij")],
        (Os::Mac, Tool::Wezterm) => vec![
            "/Applications/WezTerm.app/Contents/MacOS/wezterm".into(),
            format!("{home}/Applications/WezTerm.app/Contents/MacOS/wezterm"),
            "/opt/homebrew/bin/wezterm".into(),
            "/usr/local/bin/wezterm".into(),
        ],
        (Os::Mac, Tool::Kaku) => vec!["/Applications/Kaku.app/Contents/MacOS/kaku".into(), format!("{home}/Applications/Kaku.app/Contents/MacOS/kaku")],
        (Os::Mac, Tool::Kitten) => vec![
            "/Applications/kitty.app/Contents/MacOS/kitten".into(),
            format!("{home}/Applications/kitty.app/Contents/MacOS/kitten"),
            "/opt/homebrew/bin/kitten".into(),
            "/usr/local/bin/kitten".into(),
        ],
        (Os::Windows, Tool::Wezterm) => vec!["C:\\Program Files\\WezTerm\\wezterm.exe".into()],
        _ => Vec::new(),
    }
}

/// The file to start for `tool`: the first existing candidate; on Windows otherwise its name (found through `PATH`).
pub fn resolve_tool(os: Os, tool: Tool) -> Option<PathBuf> {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
    if let Some(found) = tool_candidates(os, tool, &home).into_iter().map(PathBuf::from).find(|p| p.is_file()) {
        return Some(found);
    }
    match (os, tool) {
        (Os::Windows, Tool::Tmux) => Some("tmux".into()),
        (Os::Windows, Tool::Zellij) => Some("zellij".into()),
        (Os::Windows, Tool::Wezterm) => Some("wezterm".into()),
        (Os::Windows, Tool::Wsl) => Some("wsl".into()),
        _ => None,
    }
}

/// Starts `program` with `args` (no shell, no window, no input) and returns its output when it exits with code 0 within `timeout`.
pub fn run_capture(program: &Path, args: &[String], timeout: Duration) -> Option<String> {
    use std::io::Read;
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    // drained on its own thread: a program that prints more than a pipe holds must not wait for us
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let text = reader.join().ok()?;
    status.success().then(|| text.trim().to_string())
}

/// The JSON-RPC line that asks cmux to focus a surface.
pub fn cmux_request(surface: &str) -> String {
    format!("{}\n", serde_json::json!({ "jsonrpc": "2.0", "method": "surface.focus", "params": { "surface_id": surface }, "id": 1 }))
}

/// Where cmux listens: the socket the session's environment named, the one cmux last announced, then its usual places.
pub fn cmux_socket_candidates(env_socket: Option<&str>, announced: Option<&str>, home: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for s in [env_socket, announced].into_iter().flatten() {
        if let Some(ok) = clean("cmuxSocket", s) {
            v.push(ok);
        }
    }
    v.push(format!("{home}/Library/Application Support/cmux/cmux.sock"));
    v.push("/tmp/cmux.sock".to_string());
    v
}

/// Sends the focus request to cmux; `true` when it was delivered and not refused.
#[cfg(unix)]
pub fn cmux_focus(env_socket: Option<&str>, surface: &str) -> bool {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    let home = std::env::var("HOME").unwrap_or_default();
    let announced = std::fs::read_to_string("/tmp/cmux-last-socket-path").ok();
    let Some(path) = cmux_socket_candidates(env_socket, announced.as_deref().map(str::trim), &home).into_iter().find(|p| Path::new(p).exists()) else {
        return false;
    };
    let Ok(mut stream) = UnixStream::connect(&path) else { return false };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    if stream.write_all(cmux_request(surface).as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 512];
    match stream.read(&mut buf) {
        Ok(n) if n > 0 => !String::from_utf8_lossy(&buf[..n]).contains("\"error\""),
        _ => true,
    }
}

#[cfg(not(unix))]
pub fn cmux_focus(_env_socket: Option<&str>, _surface: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> TermEnv {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    const TERMINAL: &str = "com.apple.Terminal";
    const ITERM: &str = "com.googlecode.iterm2";
    const GHOSTTY: &str = "com.mitchellh.ghostty";

    fn script_of(steps: &[Step]) -> &str {
        match &steps[0] {
            Step::Script(s) => s,
            other => panic!("not a script: {other:?}"),
        }
    }

    /// Every `"` in `script` outside the literals we put there is part of our own text: the number of unescaped quotes must be even and
    /// the text between two of them must not contain anything that ends the literal early.
    fn literals_balanced(script: &str) -> bool {
        let mut open = false;
        let mut chars = script.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' if open => {
                    chars.next();
                }
                '"' => open = !open,
                '\n' if open => return false,
                _ => {}
            }
        }
        !open
    }

    #[test]
    fn terminal_app_selects_the_tab_by_device() {
        let p = plan(Os::Mac, &TermEnv::new(), "/Users/a/shop", "/dev/ttys003", TERMINAL);
        assert!(p.mux.is_empty() && !p.via_client);
        assert!(script_of(&p.host).contains("is \"/dev/ttys003\"") && script_of(&p.host).starts_with("tell application \"Terminal\""));
        assert_eq!(p.host.last(), Some(&Step::Activate { host: TERMINAL.into() }));
        // `ps` prints the device without its directory
        assert!(script_of(&plan(Os::Mac, &TermEnv::new(), "", "ttys010", TERMINAL).host).contains("\"/dev/ttys010\""));
        assert_eq!(plan(Os::Mac, &TermEnv::new(), "/p", "", TERMINAL).host, vec![Step::Activate { host: TERMINAL.into() }]);
    }

    #[test]
    fn a_device_name_that_could_break_out_of_the_script_is_not_used() {
        for bad in ["\" & do shell script \"touch /tmp/x\" & \"", "/dev/ttys001\"\nend tell", "/dev/../etc/passwd", "ttys0 01", "/dev/"] {
            assert_eq!(plan(Os::Mac, &TermEnv::new(), "/p", bad, TERMINAL).host, vec![Step::Activate { host: TERMINAL.into() }], "{bad:?}");
        }
    }

    #[test]
    fn iterm_matches_the_session_id_or_the_device() {
        let e = env(&[("itermSession", "6A1B2C3D-0000-4E5F-8A9B-ABCDEF012345")]);
        let s = plan(Os::Mac, &e, "/p", "/dev/ttys004", ITERM).host;
        let text = script_of(&s);
        assert!(text.contains("(id of s as text) is \"6A1B2C3D-0000-4E5F-8A9B-ABCDEF012345\" or (tty of s as text) is \"/dev/ttys004\""));
        assert!(text.contains("select s") && text.contains("tell w to select t"));
        // an injected session id is dropped, the device still works
        let bad = env(&[("itermSession", "x\" or true or \"")]);
        let s = plan(Os::Mac, &bad, "/p", "/dev/ttys004", ITERM).host;
        assert!(!script_of(&s).contains("(id of s"));
        assert!(plan(Os::Mac, &bad, "/p", "", ITERM).host.iter().all(|st| !matches!(st, Step::Script(_))));
    }

    #[test]
    fn ghostty_matches_the_terminal_id_then_the_folder() {
        let e = env(&[("ghosttyTerminal", "0F3A-77B1-4C")]);
        let s = plan(Os::Mac, &e, "/Users/a/My Shop", "/dev/ttys001", GHOSTTY).host;
        let text = script_of(&s);
        let id_at = text.find("(id of c as text) is \"0F3A-77B1-4C\"").unwrap();
        let cwd_at = text.find("(working directory of c as text) is \"/Users/a/My Shop\"").unwrap();
        assert!(id_at < cwd_at);
        assert!(text.contains("focus c") && text.contains("select tab t") && text.contains("activate window w"));
        // only a folder to go by
        assert!(script_of(&plan(Os::Mac, &TermEnv::new(), "/Users/a/shop", "", GHOSTTY).host).contains("working directory"));
        // nothing to go by
        assert_eq!(plan(Os::Mac, &TermEnv::new(), "", "", GHOSTTY).host, vec![Step::Activate { host: GHOSTTY.into() }]);
    }

    #[test]
    fn a_folder_with_quotes_stays_inside_its_literal() {
        let evil = "/tmp/x\" & (do shell script \"touch /tmp/pwned\") & \"";
        let s = plan(Os::Mac, &TermEnv::new(), evil, "", GHOSTTY).host;
        let text = script_of(&s);
        assert!(text.contains("/tmp/x\\\" & (do shell script \\\"touch /tmp/pwned\\\") & \\\""), "{text}");
        assert!(literals_balanced(text));
        let tricky = "/tmp/back\\slash\\";
        assert!(literals_balanced(script_of(&plan(Os::Mac, &TermEnv::new(), tricky, "", GHOSTTY).host)));
        // a line break would end the literal: such a folder is not used at all
        assert_eq!(plan(Os::Mac, &TermEnv::new(), "/tmp/a\nend tell", "", GHOSTTY).host, vec![Step::Activate { host: GHOSTTY.into() }]);
        // and a folder that is not absolute cannot pass for an option either
        assert_eq!(plan(Os::Mac, &TermEnv::new(), "-rf", "", "com.microsoft.VSCode").host, vec![Step::Activate { host: "com.microsoft.VSCode".into() }]);
    }

    #[test]
    fn wezterm_kitty_and_cmux_are_asked_by_their_own_identifiers() {
        let w = plan(Os::Mac, &env(&[("weztermPane", "3")]), "/p", "", "com.github.wez.wezterm").host;
        assert_eq!(w[0], Step::Run { cmd: Cmd { tool: Tool::Wezterm, args: argv(&["cli", "activate-pane", "--pane-id", "3"]) }, activate: true });
        let k = plan(Os::Mac, &env(&[("weztermPane", "5")]), "/p", "", "fun.tw93.kaku").host;
        assert!(matches!(&k[0], Step::Run { cmd, .. } if cmd.tool == Tool::Kaku));
        let k = plan(Os::Mac, &env(&[("kittyWindow", "9"), ("kittyListen", "unix:/tmp/kitty-1")]), "/p", "", "net.kovidgoyal.kitty").host;
        assert_eq!(k[0], Step::Run { cmd: Cmd { tool: Tool::Kitten, args: argv(&["@", "--to", "unix:/tmp/kitty-1", "focus-window", "--match", "id:9"]) }, activate: true });
        let c = plan(Os::Mac, &env(&[("cmuxSurface", "AB12-cd"), ("cmuxSocket", "/tmp/cmux.sock")]), "/p", "", "com.cmuxterm.app").host;
        assert_eq!(c[0], Step::Cmux { socket: Some("/tmp/cmux.sock".into()), surface: "AB12-cd".into() });
        // injected identifiers never reach an argument
        let bad = plan(Os::Mac, &env(&[("weztermPane", "3 --pane-id 1"), ("kittyWindow", "9;x")]), "/p", "", "com.github.wez.wezterm").host;
        assert_eq!(bad, vec![Step::Activate { host: "com.github.wez.wezterm".into() }]);
    }

    #[test]
    fn editors_reopen_their_folder_and_warp_just_comes_forward() {
        for bundle in ["com.microsoft.VSCode", "com.todesktop.230313mzl4w4u92", "com.exafunction.windsurf", "dev.zed.Zed", "com.jetbrains.intellij"] {
            assert_eq!(
                plan(Os::Mac, &TermEnv::new(), "/Users/a/shop/", "", bundle).host,
                vec![Step::OpenFolder { host: bundle.into(), folder: "/Users/a/shop".into() }, Step::Activate { host: bundle.into() }],
                "{bundle}"
            );
        }
        assert_eq!(plan(Os::Mac, &TermEnv::new(), "", "", "com.microsoft.VSCode").host, vec![Step::Activate { host: "com.microsoft.VSCode".into() }]);
        assert_eq!(plan(Os::Mac, &TermEnv::new(), "/p", "/dev/ttys001", "dev.warp.Warp-Stable").host, vec![Step::Activate { host: "dev.warp.Warp-Stable".into() }]);
    }

    #[test]
    fn an_unknown_host_is_taken_from_the_environment() {
        let p = plan(Os::Mac, &env(&[("program", "iTerm.app"), ("itermSession", "AA-BB")]), "/p", "", "");
        assert!(script_of(&p.host).contains("tell application \"iTerm\""));
        let p = plan(Os::Mac, &env(&[("bundle", "com.mitchellh.ghostty")]), "/p", "", "");
        assert!(matches!(p.host.last(), Some(Step::Activate { host }) if host == GHOSTTY));
        let p = plan(Os::Mac, &env(&[("program", "vscode"), ("cursor", "1")]), "/Users/a/p", "", "");
        assert!(matches!(&p.host[0], Step::OpenFolder { host, .. } if host == "com.todesktop.230313mzl4w4u92"));
        assert_eq!(plan(Os::Mac, &TermEnv::new(), "/p", "", "").host, vec![Step::Activate { host: String::new() }]);
    }

    #[test]
    fn tmux_and_zellij_come_first_and_hide_the_agents_own_device() {
        let e = env(&[("tmuxPane", "%12"), ("tmuxSocket", "/private/tmp/tmux-501/default"), ("itermSession", "STALE-1")]);
        let p = plan(Os::Mac, &e, "/p", "/dev/ttys009", ITERM);
        assert!(p.via_client);
        assert_eq!(p.mux, vec![Mux::Tmux { pane: "%12".into(), socket: Some("/private/tmp/tmux-501/default".into()), wsl: None }]);
        assert_eq!(p.host, vec![Step::Activate { host: ITERM.into() }], "no tab can be named before the client is known");

        let z = plan(Os::Mac, &env(&[("zellijPane", "7"), ("zellijSession", "calm-fox"), ("bundle", GHOSTTY)]), "/p", "/dev/ttys009", "");
        assert_eq!(z.mux, vec![Mux::Zellij { pane: 7, session: Some("calm-fox".into()), wsl: None }]);
        assert_eq!(z.host, vec![Step::Activate { host: GHOSTTY.into() }]);

        // injected pane ids and sockets are not run
        let bad = plan(Os::Mac, &env(&[("tmuxPane", "%1;reboot"), ("zellijPane", "x"), ("tmuxSocket", "-x")]), "/p", "", TERMINAL);
        assert!(bad.mux.is_empty());
    }

    /// Answers by what the command line contains; remembers everything that was started.
    #[derive(Default)]
    struct Fake {
        log: Vec<String>,
        answers: Vec<(&'static str, &'static str)>,
        host_of: Option<&'static str>,
        folder_ok: bool,
        activated: Vec<String>,
        script_answer: &'static str,
    }

    impl Host for Fake {
        fn run(&mut self, cmd: &Cmd) -> Option<String> {
            let line = format!("{:?} {}", cmd.tool, cmd.args.join(" "));
            self.log.push(line.clone());
            self.answers.iter().find(|(needle, _)| line.contains(needle)).map(|(_, out)| out.to_string())
        }
        fn applescript(&mut self, script: &str) -> Option<String> {
            self.log.push(format!("script {}", script.lines().next().unwrap_or("")));
            self.log.push(script.to_string());
            Some(self.script_answer.to_string())
        }
        fn open_folder(&mut self, host: &str, folder: &str) -> bool {
            self.log.push(format!("open {host} {folder}"));
            self.folder_ok
        }
        fn activate(&mut self, host: &str) -> bool {
            self.activated.push(host.to_string());
            true
        }
        fn cmux(&mut self, _socket: Option<&str>, surface: &str) -> bool {
            self.log.push(format!("cmux {surface}"));
            true
        }
        fn host_of_tty(&mut self, tty: &str) -> Option<String> {
            self.log.push(format!("host_of {tty}"));
            self.host_of.map(String::from)
        }
    }

    #[test]
    fn tmux_selects_window_and_pane_then_finds_the_terminal_tab_of_the_client() {
        let e = env(&[("tmuxPane", "%12")]);
        let mut h = Fake {
            answers: vec![("display-message", "work\n"), ("list-clients", "/dev/ttys004\twork\n/dev/ttys006\tother"), ("select-window", ""), ("select-pane", "")],
            host_of: Some(TERMINAL),
            script_answer: "matched",
            ..Default::default()
        };
        assert!(execute(Os::Mac, &e, "/p", "/dev/ttys009", "", &mut h));
        let cmds: Vec<&str> = h.log.iter().map(String::as_str).filter(|l| l.starts_with("Tmux")).collect();
        assert_eq!(
            cmds,
            vec!["Tmux display-message -p -t %12 #{session_name}", "Tmux list-clients -F #{client_tty}\t#{client_session}", "Tmux select-window -t %12", "Tmux select-pane -t %12"]
        );
        let script = h.log.iter().find(|l| l.starts_with("tell application \"Terminal\"")).expect("tab script");
        assert!(script.contains("\"/dev/ttys004\""), "the tab of the client, not of the agent");
        assert!(!script.contains("ttys009"));
    }

    #[test]
    fn tmux_points_a_client_at_the_session_when_it_shows_another_one() {
        let e = env(&[("tmuxPane", "%3"), ("tmuxSocket", "/tmp/tmux-1/x")]);
        let mut h = Fake {
            answers: vec![("display-message", "build"), ("list-clients", "/dev/ttys002\tchat"), ("select-window", ""), ("select-pane", "")],
            script_answer: "",
            ..Default::default()
        };
        assert!(execute(Os::Mac, &e, "/p", "", ITERM, &mut h));
        assert!(h.log.iter().any(|l| l == "Tmux -S /tmp/tmux-1/x switch-client -c /dev/ttys002 -t build"), "{:?}", h.log);
        assert_eq!(h.activated, vec![ITERM.to_string()], "the script found nothing: fall back to the application");
    }

    #[test]
    fn a_vanished_tmux_pane_still_brings_the_terminal_forward() {
        let e = env(&[("tmuxPane", "%99"), ("bundle", GHOSTTY)]);
        let mut h = Fake::default();
        assert!(execute(Os::Mac, &e, "/p", "", "", &mut h));
        assert_eq!(h.activated, vec![GHOSTTY.to_string()]);
    }

    #[test]
    fn zellij_goes_to_the_tab_of_the_pane() {
        let json = r#"[{"id":1,"is_plugin":true,"tab_position":0},{"id":1,"tab_position":2},{"id":4,"tab_position":3}]"#;
        assert_eq!(zellij_tab_of(json, 1), Some(2));
        assert_eq!(zellij_tab_of(json, 4), Some(3));
        assert_eq!(zellij_tab_of(json, 9), None);
        assert_eq!(zellij_tab_of("not json", 1), None);
        let e = env(&[("zellijPane", "4"), ("zellijSession", "calm-fox")]);
        let mut h = Fake { answers: vec![("list-panes", json), ("go-to-tab", "")], ..Default::default() };
        assert!(execute(Os::Mac, &e, "/p", "", GHOSTTY, &mut h));
        assert!(h.log.iter().any(|l| l == "Zellij --session calm-fox action go-to-tab 4"), "{:?}", h.log);
    }

    #[test]
    fn the_chain_stops_at_the_first_step_that_works() {
        let mut h = Fake { folder_ok: true, ..Default::default() };
        assert!(execute(Os::Mac, &TermEnv::new(), "/Users/a/shop", "", "com.microsoft.VSCode", &mut h));
        assert!(h.activated.is_empty(), "the editor focused its own window");
        let mut h = Fake { folder_ok: false, ..Default::default() };
        assert!(execute(Os::Mac, &TermEnv::new(), "/Users/a/shop", "", "com.microsoft.VSCode", &mut h));
        assert_eq!(h.activated, vec!["com.microsoft.VSCode".to_string()]);
    }

    #[test]
    fn wezterm_activates_its_window_after_selecting_the_pane() {
        let mut h = Fake { answers: vec![("activate-pane", "")], ..Default::default() };
        assert!(execute(Os::Mac, &env(&[("weztermPane", "2")]), "/p", "", "com.github.wez.wezterm", &mut h));
        assert_eq!(h.log, vec!["Wezterm cli activate-pane --pane-id 2".to_string()]);
        assert_eq!(h.activated, vec!["com.github.wez.wezterm".to_string()]);
    }

    #[test]
    fn windows_terminal_and_consoles_come_forward_and_editors_reopen_the_folder() {
        assert_eq!(plan(Os::Windows, &TermEnv::new(), "C:\\work\\shop", "", "windowsterminal").host, vec![Step::Activate { host: "windowsterminal".into() }]);
        for exe in ["Code", "cursor", "windsurf", "idea64", "pycharm64", "rider64", "zed"] {
            let p = plan(Os::Windows, &TermEnv::new(), "C:\\work\\shop\\", "", exe).host;
            assert_eq!(p[0], Step::OpenFolder { host: exe.into(), folder: "C:\\work\\shop".into() }, "{exe}");
        }
        assert!(matches!(plan(Os::Windows, &TermEnv::new(), "\\\\server\\share\\p", "", "code").host[0], Step::OpenFolder { .. }));
        // not a Windows path, or characters no Windows path has
        for bad in ["/home/a/shop", "relative\\dir", "C:\\a\"b", "C:\\a|calc", "C:\\a\nb", "-x"] {
            assert_eq!(plan(Os::Windows, &TermEnv::new(), bad, "", "code").host, vec![Step::Activate { host: "code".into() }], "{bad:?}");
        }
        let w = plan(Os::Windows, &env(&[("weztermPane", "4")]), "C:\\p", "", "wezterm-gui").host;
        assert_eq!(w[0], Step::Run { cmd: Cmd { tool: Tool::Wezterm, args: argv(&["cli", "activate-pane", "--pane-id", "4"]) }, activate: true });
        // a Windows Terminal tab of WSL: the Linux process id is no Windows process, the terminal comes from WT_SESSION
        assert_eq!(plan(Os::Windows, &env(&[("wtSession", "0b1f2a3c-1111")]), "", "", "").host, vec![Step::Activate { host: "windowsterminal".into() }]);
    }

    #[test]
    fn tmux_and_zellij_inside_wsl_run_through_wsl() {
        let e = env(&[("tmuxPane", "%2"), ("tmuxSocket", "/tmp/tmux-1000/default"), ("wslDistro", "Ubuntu-22.04"), ("zellijPane", "3"), ("zellijSession", "z1")]);
        let p = plan(Os::Windows, &e, "", "", "windowsterminal");
        assert!(!p.via_client, "no client terminal to look up on Windows");
        assert_eq!(p.mux.len(), 2);
        assert_eq!(
            tmux_cmd(Some("Ubuntu-22.04"), Some("/tmp/tmux-1000/default"), &["select-pane", "-t", "%2"]),
            Cmd { tool: Tool::Wsl, args: argv(&["-d", "Ubuntu-22.04", "--exec", "tmux", "-S", "/tmp/tmux-1000/default", "select-pane", "-t", "%2"]) }
        );
        let mut h = Fake {
            answers: vec![("display-message", "main"), ("select-pane", ""), ("list-panes", r#"[{"id":3,"tab_position":1}]"#), ("go-to-tab", "")],
            ..Default::default()
        };
        assert!(execute(Os::Windows, &e, "", "", "windowsterminal", &mut h));
        assert!(h.log.iter().any(|l| l == "Wsl -d Ubuntu-22.04 --exec zellij --session z1 action go-to-tab 2"), "{:?}", h.log);
        assert_eq!(h.activated, vec!["windowsterminal".to_string()]);
        // a distribution name with a space or a quote is not used (the multiplexer steps then do not exist on Windows)
        let bad = plan(Os::Windows, &env(&[("tmuxPane", "%2"), ("wslDistro", "a\" b")]), "", "", "windowsterminal");
        assert!(matches!(&bad.mux[0], Mux::Tmux { wsl: None, .. }));
    }

    #[test]
    fn client_choice_prefers_the_sessions_own_client() {
        assert_eq!(pick_client("/dev/ttys1\ta\n/dev/ttys2\tb", "b"), Some(("/dev/ttys2".into(), "b".into())));
        assert_eq!(pick_client("/dev/ttys1\ta\n/dev/ttys2\tb", "c"), Some(("/dev/ttys1".into(), "a".into())));
        assert_eq!(pick_client("", "c"), None);
        assert_eq!(pick_client("garbage", "c"), None);
    }

    #[test]
    fn tools_are_looked_up_where_they_are_installed() {
        assert!(tool_candidates(Os::Mac, Tool::Tmux, "/Users/a").contains(&"/opt/homebrew/bin/tmux".to_string()));
        assert!(tool_candidates(Os::Mac, Tool::Kitten, "/Users/a").contains(&"/Applications/kitty.app/Contents/MacOS/kitten".to_string()));
        assert!(tool_candidates(Os::Mac, Tool::Zellij, "/Users/a").contains(&"/Users/a/.local/bin/zellij".to_string()));
        assert!(tool_candidates(Os::Mac, Tool::Wsl, "/Users/a").is_empty());
    }

    #[test]
    fn cmux_request_is_json_even_for_odd_ids_and_the_socket_list_is_cleaned() {
        let v: serde_json::Value = serde_json::from_str(cmux_request("a\"b").trim()).unwrap();
        assert_eq!(v["params"]["surface_id"], "a\"b");
        assert_eq!(v["method"], "surface.focus");
        let c = cmux_socket_candidates(Some("/tmp/env.sock"), Some("relative\nx"), "/Users/a");
        assert_eq!(c, vec!["/tmp/env.sock".to_string(), "/Users/a/Library/Application Support/cmux/cmux.sock".into(), "/tmp/cmux.sock".into()]);
    }

    #[test]
    fn quoting_escapes_exactly_what_ends_a_literal() {
        assert_eq!(quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert!(literals_balanced(&quote("\"\\\"\\\\")));
    }
}
