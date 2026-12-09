// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Brings the exact place of an agent session to the front from its resolved [`JumpTarget`].
//!
//! Port of `Sources/OpenIslandApp/TerminalJumpService.swift` (`TerminalJumpService`) and `KeystrokeInjector.swift`
//! (`KeystrokeInjector`, `DefaultKeystrokeInjector`). The Swift initializer closures (application resolver, running-app check, `open`
//! action, AppleScript runner, process runner, Warp readers and keystroker, frontmost check) are the fields of [`JumpEnv`], so a test
//! runs the whole macOS dispatch on any system. The multiplexer, WezTerm, kitty, cmux and Rex helper programs go through
//! `jump::Cmd` / `jump::resolve_tool` / `jump::run_capture` / `jump::cmux_focus`. A session no probe has placed yet gets its target from
//! [`target_from_env`] (what Open Island's hooks record in `jumpTarget`).
//!
//! [`JumpService::jump`] dispatches on the operating system: [`Os::Mac`] is the Open Island flow; [`Os::Windows`] is its Windows
//! counterpart (Windows has no bundle identifiers, TTYs or AppleScript): tmux / Zellij inside WSL through `wsl.exe`, WezTerm's `cli`,
//! an editor's command line, and for every other terminal the window that owns the agent or its host application, raised through
//! [`WinOps`] (implemented by `platform/windows.rs`). When nothing specific is known the result is an error and the caller brings the
//! window of the application that hosts the agent forward.

#![allow(dead_code)] // each platform uses its own half of this module; the tests use all of it

use crate::jump::{self, tmux_cmd, zellij_cmd, zellij_tab_of, Cmd, Os, Tool};
use crate::tmux_pane::TmuxPaneResolving;
use crate::platform::{WindowId, NO_WINDOW};
use serde::Deserialize;
use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use waitplay_core::session_state::JumpTarget;
use waitplay_core::subprocess;
use waitplay_core::term_env::{clean, TermEnv};

// ------------------------------------------------------------------------------------------------------------------------- errors

/// `TerminalJumpError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JumpError {
    UnsupportedTerminal(String),
    OpenFailed(Vec<String>),
    AppleScriptFailed(String),
}

impl fmt::Display for JumpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JumpError::UnsupportedTerminal(terminal) => write!(f, "Could not resolve a supported terminal app for {terminal}."),
            JumpError::OpenFailed(arguments) => write!(f, "Failed to launch terminal with arguments: {}", arguments.join(" ")),
            JumpError::AppleScriptFailed(message) => write!(f, "Terminal automation failed: {message}"),
        }
    }
}

impl std::error::Error for JumpError {}

// ------------------------------------------------------------------------------------------------------------ keystroke injector

/// Invoked once per retry iteration in the Warp precision jump cycling loop. The name is historical (an earlier implementation posted
/// Cmd+Shift+], Warp's shortcut for "Switch to Next Tab"); the contract is "advance Warp by one tab".
pub trait KeystrokeInjector {
    fn send_cmd_shift_right_bracket(&self);
}

/// Advances Warp to its next tab by clicking the `Tab > Switch to Next Tab` menu item through the macOS Accessibility API, not by
/// synthesizing a Cmd+Shift+] key event: synthetic key events never reached Warp's key-equivalent lookup (CGEventPost produced a beep
/// without cycling; System Events' `keystroke` cycled once after each fresh Accessibility grant and beeped afterwards). The menu
/// click runs the bound action directly, whichever window is key and whatever runs in the focused pane. Menu path validated against
/// Warp Stable (April 2026): menu bar > menu bar item "Tab" > menu "Tab" > menu item "Switch to Next Tab". If a future Warp renames
/// it the script fails, which is logged; the bounded retry loop in [`JumpService::jump_to_warp_pane`] then gives up. Needs the
/// Accessibility permission of the host app and, on the first call, the Automation consent for System Events.
pub struct DefaultKeystrokeInjector;

const WARP_NEXT_TAB_SCRIPT: &str = r#"tell application id "dev.warp.Warp-Stable" to activate
delay 0.08
tell application "System Events"
    tell process "Warp"
        click menu item "Switch to Next Tab" of menu "Tab" of menu bar item "Tab" of menu bar 1
    end tell
end tell"#;

impl KeystrokeInjector for DefaultKeystrokeInjector {
    fn send_cmd_shift_right_bracket(&self) {
        match subprocess::run("/usr/bin/osascript", &["-e", WARP_NEXT_TAB_SCRIPT], Duration::from_secs(10)) {
            Some(outcome) if outcome.success() => {}
            Some(outcome) => crate::wp_warn!("Warp tab advance failed: osascript exited with {:?}", outcome.status),
            None => crate::wp_warn!("Warp tab advance: osascript could not be started"),
        }
    }
}

// ----------------------------------------------------------------------------------------------------------------------- windows

/// The Windows half of a jump: the window system queries and actions only `platform/windows.rs` can do. `host_window` is the window of
/// the application hosting the agent (found from its process ancestry), `NO_WINDOW` when none.
pub trait WinOps {
    fn host_window(&self) -> WindowId;
    /// Lower-cased executable stem (`windowsterminal`) of the process owning `window`.
    fn window_stem(&self, window: WindowId) -> Option<String>;
    /// The topmost visible titled window of any process whose executable stem is `stem`, whose title contains `title_contains`
    /// (case-insensitive) when given; `NO_WINDOW` when there is none.
    fn find_window(&self, stem: &str, title_contains: Option<&str>) -> WindowId;
    /// Restores and brings `window` to the foreground; `false` when it is gone.
    fn focus_window(&self, window: WindowId) -> bool;
    fn process_running(&self, stem: &str) -> bool;
    /// Starts the executable that owns the host window with `folder` (an editor hands the folder to its running instance).
    fn open_folder_with_host(&self, folder: &str) -> bool;
    /// Opens a URL with the program registered for its scheme.
    fn open_url(&self, url: &str) -> bool;
}

/// No window system (macOS, tests that do not use one).
pub struct NoWinOps;

impl WinOps for NoWinOps {
    fn host_window(&self) -> WindowId {
        NO_WINDOW
    }
    fn window_stem(&self, _window: WindowId) -> Option<String> {
        None
    }
    fn find_window(&self, _stem: &str, _title_contains: Option<&str>) -> WindowId {
        NO_WINDOW
    }
    fn focus_window(&self, _window: WindowId) -> bool {
        false
    }
    fn process_running(&self, _stem: &str) -> bool {
        false
    }
    fn open_folder_with_host(&self, _folder: &str) -> bool {
        false
    }
    fn open_url(&self, _url: &str) -> bool {
        false
    }
}

// -------------------------------------------------------------------------------------------------------------------- descriptors

struct TerminalAppDescriptor {
    display_name: &'static str,
    bundle_identifier: &'static str,
    aliases: &'static [&'static str],
    alternate_bundle_identifiers: &'static [&'static str],
    preferred_bundle_identifiers_by_alias: &'static [(&'static str, &'static str)],
}

impl TerminalAppDescriptor {
    fn all_bundle_identifiers(&self) -> impl Iterator<Item = &'static str> {
        std::iter::once(self.bundle_identifier).chain(self.alternate_bundle_identifiers.iter().copied())
    }
}

const fn app(display_name: &'static str, bundle_identifier: &'static str, aliases: &'static [&'static str]) -> TerminalAppDescriptor {
    TerminalAppDescriptor { display_name, bundle_identifier, aliases, alternate_bundle_identifiers: &[], preferred_bundle_identifiers_by_alias: &[] }
}

const KNOWN_APPS: &[TerminalAppDescriptor] = &[
    app("iTerm", "com.googlecode.iterm2", &["iterm", "iterm2", "iterm.app"]),
    app("cmux", "com.cmuxterm.app", &["cmux"]),
    app("Rex", "com.superlogical.rex", &["rex"]),
    app("Ghostty", "com.mitchellh.ghostty", &["ghostty"]),
    app("Terminal", "com.apple.Terminal", &["terminal", "apple_terminal"]),
    app("Warp", "dev.warp.Warp-Stable", &["warp", "warpterminal"]),
    app("WezTerm", "com.github.wez.wezterm", &["wezterm"]),
    app("Codex.app", "com.openai.codex", &["codex.app"]),
    app("OpenCode.app", "ai.opencode.desktop", &["opencode.app", "opencode desktop"]),
    app("Claude.app", "com.anthropic.claudefordesktop", &["claude.app"]),
    app("Kaku", "fun.tw93.kaku", &["kaku"]),
    app("Cursor", "com.todesktop.230313mzl4w4u92", &["cursor"]),
    app("VS Code", "com.microsoft.VSCode", &["vscode", "code", "visual studio code"]),
    app("VS Code Insiders", "com.microsoft.VSCodeInsiders", &["vscode-insiders", "code-insiders"]),
    app("Windsurf", "com.exafunction.windsurf", &["windsurf"]),
    TerminalAppDescriptor {
        display_name: "Trae",
        bundle_identifier: "com.trae.app",
        aliases: &["trae", "trae cn", "trae-cn", "traecn"],
        alternate_bundle_identifiers: &["cn.trae.app"],
        preferred_bundle_identifiers_by_alias: &[("trae", "com.trae.app"), ("trae cn", "cn.trae.app"), ("trae-cn", "cn.trae.app"), ("traecn", "cn.trae.app")],
    },
    TerminalAppDescriptor {
        display_name: "Qoder",
        bundle_identifier: "com.qoder.app",
        aliases: &["qoder"],
        alternate_bundle_identifiers: &["com.qoder.qoder"],
        preferred_bundle_identifiers_by_alias: &[],
    },
    TerminalAppDescriptor {
        display_name: "Zed",
        bundle_identifier: "dev.zed.Zed",
        aliases: &["zed"],
        alternate_bundle_identifiers: &["dev.zed.Zed-Preview"],
        preferred_bundle_identifiers_by_alias: &[],
    },
    app("Conductor", "com.conductor.app", &["conductor"]),
    app("IntelliJ IDEA", "com.jetbrains.intellij", &["intellij", "idea"]),
    app("WebStorm", "com.jetbrains.WebStorm", &["webstorm"]),
    app("PyCharm", "com.jetbrains.pycharm", &["pycharm"]),
    app("GoLand", "com.jetbrains.goland", &["goland"]),
    app("CLion", "com.jetbrains.CLion", &["clion"]),
    app("RubyMine", "com.jetbrains.rubymine", &["rubymine"]),
    app("PhpStorm", "com.jetbrains.PhpStorm", &["phpstorm"]),
    app("Rider", "com.jetbrains.rider", &["rider"]),
    app("RustRover", "com.jetbrains.rustrover", &["rustrover"]),
];

/// Maps bundle identifiers to the CLI command used to open a workspace. Single source of truth: the VS Code family bundle ids are
/// these keys, so adding a fork here routes its activation case.
const VSCODE_FAMILY_CLI: &[(&str, &str)] = &[
    ("com.microsoft.VSCode", "code"),
    ("com.microsoft.VSCodeInsiders", "code-insiders"),
    ("com.todesktop.230313mzl4w4u92", "cursor"),
    ("com.exafunction.windsurf", "windsurf"),
    ("com.trae.app", "trae"),
    ("cn.trae.app", "trae"),
    ("com.qoder.qoder", "qoder"),
    ("com.qoder.app", "qoder"),
];

/// Maps bundle identifiers to the CLI launcher script name (typically in `/usr/local/bin/` or
/// `~/Library/Application Support/JetBrains/Toolbox/scripts/`).
const JETBRAINS_CLI: &[(&str, &str)] = &[
    ("com.jetbrains.intellij", "idea"),
    ("com.jetbrains.WebStorm", "webstorm"),
    ("com.jetbrains.pycharm", "pycharm"),
    ("com.jetbrains.goland", "goland"),
    ("com.jetbrains.CLion", "clion"),
    ("com.jetbrains.rubymine", "rubymine"),
    ("com.jetbrains.PhpStorm", "phpstorm"),
    ("com.jetbrains.rider", "rider"),
    ("com.jetbrains.rustrover", "rustrover"),
];

fn lookup(table: &[(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// Bundle identifiers of JetBrains IDEs, derived from `KNOWN_APPS`.
fn is_jetbrains_bundle_id(id: &str) -> bool {
    KNOWN_APPS.iter().any(|d| d.bundle_identifier == id && d.bundle_identifier.starts_with("com.jetbrains."))
}

fn is_vscode_family_bundle_id(id: &str) -> bool {
    lookup(VSCODE_FAMILY_CLI, id).is_some()
}

const GHOSTTY_FOCUS_SETTLE_DELAY: f64 = 0.08;
const GHOSTTY_WINDOW_ACTIVATION_DELAY: f64 = 0.04;
const GHOSTTY_FOCUS_ATTEMPTS: u32 = 3;

/// Maximum time to wait for Warp to become the system frontmost app after an activation request. macOS app activation is async at
/// the WindowServer level: without waiting, the first few tab-advance commands can land on whatever app was focused before. The poll
/// exits as soon as Warp is frontmost (often 50-200 ms); 1.5 s tolerates machines under load.
const WARP_FRONTMOST_MAX_WAIT: Duration = Duration::from_millis(1500);
/// Poll interval inside the frontmost-wait loop.
const WARP_FRONTMOST_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// How long to wait after each tab advance before re-reading the active tab from Warp's SQLite: Warp persists the new index a few
/// tens of milliseconds after processing the command.
const WARP_TAB_CYCLE_SETTLE_DELAY: Duration = Duration::from_millis(100);

const WARP_BUNDLE_ID: &str = "dev.warp.Warp-Stable";
const KITTY_BUNDLE_ID: &str = "net.kovidgoyal.kitty";

// ------------------------------------------------------------------------------------------------------------------ environment

/// The seams of `TerminalJumpService.init`, plus the ones the Swift service reached for directly (multiplexer and WezTerm helper
/// programs, the cmux socket, the Rex CLI, the file system).
pub struct JumpEnv {
    /// `ApplicationResolver`: where the application with this bundle identifier is installed.
    pub application_resolver: Box<dyn Fn(&str) -> Option<String>>,
    /// `AppRunningChecker`.
    pub app_running_checker: Box<dyn Fn(&str) -> bool>,
    /// `OpenAction`: `open` with these arguments.
    pub open_action: Box<dyn Fn(&[String]) -> Result<(), JumpError>>,
    /// `AppleScriptRunner`: the trimmed output of the script.
    pub apple_script_runner: Box<dyn Fn(&str) -> Result<String, JumpError>>,
    /// `ProcessRunner`: runs a command line program (found through the PATH); `true` on exit code 0.
    pub process_runner: Box<dyn Fn(&str, &[String]) -> bool>,
    /// `WarpFocusedPaneReader`.
    pub warp_focused_pane_reader: Box<dyn Fn() -> Option<String>>,
    /// `WarpTabCountReader`.
    pub warp_tab_count_reader: Box<dyn Fn() -> usize>,
    /// `warpKeystroker`.
    pub warp_keystroker: Box<dyn KeystrokeInjector>,
    /// `WarpFrontmostChecker`: Warp is the system's frontmost app and ready for the next tab-advance command.
    pub warp_frontmost_checker: Box<dyn Fn() -> bool>,
    /// Runs a multiplexer / WezTerm family command; its trimmed stdout when it exited with code 0.
    pub tool_runner: Box<dyn Fn(&Cmd) -> Option<String>>,
    /// Focuses a cmux surface over cmux's socket.
    pub cmux_focuser: Box<dyn Fn(&str) -> bool>,
    /// Runs the `rex` CLI; its stdout, `None` on failure.
    pub rex_runner: Box<dyn Fn(&[String]) -> Option<String>>,
    /// `FileManager.default.fileExists`.
    pub path_exists: Box<dyn Fn(&str) -> bool>,
    /// What the hook reported about the session's terminal (Windows: `wslDistro` says a multiplexer runs inside WSL).
    pub term_env: TermEnv,
    /// The window system (Windows).
    pub windows: Box<dyn WinOps>,
}

struct NoKeystrokes;

impl KeystrokeInjector for NoKeystrokes {
    fn send_cmd_shift_right_bracket(&self) {}
}

impl JumpEnv {
    /// An environment that does nothing and finds nothing: every closure is a neutral answer. A test overrides what it observes.
    pub fn inert() -> JumpEnv {
        JumpEnv {
            application_resolver: Box::new(|_| None),
            app_running_checker: Box::new(|_| false),
            open_action: Box::new(|_| Ok(())),
            apple_script_runner: Box::new(|_| Ok(String::new())),
            process_runner: Box::new(|_, _| false),
            warp_focused_pane_reader: Box::new(|| None),
            warp_tab_count_reader: Box::new(|| 1),
            warp_keystroker: Box::new(NoKeystrokes),
            warp_frontmost_checker: Box::new(|| true),
            tool_runner: Box::new(|_| None),
            cmux_focuser: Box::new(|_| false),
            rex_runner: Box::new(|_| None),
            path_exists: Box::new(|_| false),
            term_env: TermEnv::new(),
            windows: Box::new(NoWinOps),
        }
    }

    /// The defaults of `TerminalJumpService.init` for `os`.
    pub fn production(os: Os) -> JumpEnv {
        let mut env = JumpEnv::inert();
        env.path_exists = Box::new(|p| std::path::Path::new(p).exists());
        env.tool_runner = Box::new(move |cmd| default_tool_runner(os, cmd));
        env.cmux_focuser = Box::new(|surface| jump::cmux_focus(None, surface));
        env.process_runner = Box::new(move |executable, arguments| default_process_runner(os, executable, arguments));
        env.rex_runner = Box::new(default_rex_runner);
        if os == Os::Mac {
            env.application_resolver = Box::new(default_application_resolver);
            env.app_running_checker = Box::new(default_app_running_checker);
            env.open_action = Box::new(default_open_action);
            env.apple_script_runner = Box::new(default_apple_script_runner);
            env.warp_focused_pane_reader = Box::new(|| warp_reader().current_focused_pane_uuid());
            env.warp_tab_count_reader = Box::new(|| warp_reader().tab_count_in_active_window());
            env.warp_keystroker = Box::new(DefaultKeystrokeInjector);
            env.warp_frontmost_checker = Box::new(default_warp_frontmost_checker);
        }
        env
    }
}

fn warp_reader() -> crate::warp_sqlite::WarpSqliteReader {
    crate::warp_sqlite::WarpSqliteReader::standard()
}

fn tool_name(tool: Tool) -> &'static str {
    match tool {
        Tool::Tmux => "tmux",
        Tool::Zellij => "zellij",
        Tool::Wezterm => "wezterm",
        Tool::Kaku => "kaku",
        Tool::Kitten => "kitten",
        Tool::Wsl => "wsl",
    }
}

/// `/usr/bin/which <name>` (macOS: the fallback when the tool is in none of the usual places).
fn which(name: &str) -> Option<PathBuf> {
    subprocess::output("/usr/bin/which", &[name], Duration::from_secs(2)).map(PathBuf::from)
}

fn default_tool_runner(os: Os, cmd: &Cmd) -> Option<String> {
    let program = jump::resolve_tool(os, cmd.tool).or_else(|| if os == Os::Mac { which(tool_name(cmd.tool)) } else { None })?;
    jump::run_capture(&program, &cmd.args, Duration::from_secs(4))
}

/// `defaultProcessRunner`: macOS runs `/usr/bin/env <executable> ...` (PATH lookup); Windows looks for the program itself and the
/// `.cmd` / `.bat` launcher scripts editors install (`code.cmd`).
fn default_process_runner(os: Os, executable: &str, arguments: &[String]) -> bool {
    let timeout = Duration::from_secs(10);
    match os {
        Os::Mac => {
            let mut all = vec![executable.to_string()];
            all.extend(arguments.iter().cloned());
            subprocess::run("/usr/bin/env", &all, timeout).is_some_and(|o| o.success())
        }
        Os::Windows => {
            for name in [executable.to_string(), format!("{executable}.cmd"), format!("{executable}.bat")] {
                if let Some(outcome) = subprocess::run(&name, arguments, timeout) {
                    return outcome.success();
                }
            }
            false
        }
    }
}

/// `defaultOpenAction`.
fn default_open_action(arguments: &[String]) -> Result<(), JumpError> {
    match subprocess::run("/usr/bin/open", arguments, Duration::from_secs(10)) {
        Some(outcome) if outcome.success() => Ok(()),
        _ => Err(JumpError::OpenFailed(arguments.to_vec())),
    }
}

/// `defaultAppleScriptRunner`.
fn default_apple_script_runner(script: &str) -> Result<String, JumpError> {
    match subprocess::run("/usr/bin/osascript", &["-e", script], Duration::from_secs(10)) {
        Some(outcome) if outcome.success() => Ok(outcome.stdout.trim().to_string()),
        // the script's own error (Automation permission, a missing scripting dictionary) says more than the script does
        Some(outcome) => {
            let message = outcome.stderr.trim();
            Err(JumpError::AppleScriptFailed(if message.is_empty() { script.to_string() } else { message.to_string() }))
        }
        None => Err(JumpError::AppleScriptFailed(script.to_string())),
    }
}

/// `NSWorkspace.urlForApplication(withBundleIdentifier:)`: Spotlight knows where an application is installed.
fn default_application_resolver(bundle_identifier: &str) -> Option<String> {
    let query = format!("kMDItemCFBundleIdentifier == '{bundle_identifier}'");
    subprocess::output("/usr/bin/mdfind", &[query], Duration::from_secs(3)).and_then(|out| out.lines().next().map(str::to_string))
}

#[cfg(target_os = "macos")]
fn default_app_running_checker(bundle_identifier: &str) -> bool {
    let id = objc2_foundation::NSString::from_str(bundle_identifier);
    !objc2_app_kit::NSRunningApplication::runningApplicationsWithBundleIdentifier(&id).is_empty()
}

#[cfg(not(target_os = "macos"))]
fn default_app_running_checker(_bundle_identifier: &str) -> bool {
    false
}

/// `NSWorkspace.frontmostApplication` (live workspace state) rather than `NSRunningApplication.isActive` (a cached property that can
/// lag the real frontmost transition).
#[cfg(target_os = "macos")]
fn default_warp_frontmost_checker() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().and_then(|a| a.bundleIdentifier()).is_some_and(|b| b.to_string() == WARP_BUNDLE_ID)
}

#[cfg(not(target_os = "macos"))]
fn default_warp_frontmost_checker() -> bool {
    false
}

// The rex CLI ships inside Rex Server, which is not on a GUI app's PATH.
fn rex_cli_path() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    format!("{home}/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex")
}

/// `runRex`: runs the rex CLI and returns stdout, `None` on failure. The CLI scopes block lookups to REX_SESSION, which this app
/// inherits when it is launched from a Rex shell, so the Rex location variables are cleared; REX_SERVER too, so the CLI always uses
/// its default local server.
fn default_rex_runner(arguments: &[String]) -> Option<String> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(rex_cli_path());
    cmd.args(["--autostart=false", "--timeout", "2s"]).args(arguments);
    for key in ["REX_SESSION", "REX_WINDOW", "REX_BLOCK", "REX_CLIENT", "REX_SERVER"] {
        cmd.env_remove(key);
    }
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

// ----------------------------------------------------------------------------------------------------------------- entry points

/// Brings the place `target` names to the front, on the operating system this runs on. `Ok` carries what was done.
pub fn jump(target: &JumpTarget) -> Result<String, JumpError> {
    jump_with(target, TermEnv::new(), Box::new(NoWinOps))
}

/// [`jump`] with what only the caller knows: the terminal environment the hook reported and (Windows) the window system.
pub fn jump_with(target: &JumpTarget, term_env: TermEnv, windows: Box<dyn WinOps>) -> Result<String, JumpError> {
    let os = if cfg!(windows) { Os::Windows } else { Os::Mac };
    let mut env = JumpEnv::production(os);
    env.term_env = term_env;
    env.windows = windows;
    JumpService::new(os, env).jump(target)
}

pub struct JumpService {
    os: Os,
    env: JumpEnv,
}

impl JumpService {
    pub fn new(os: Os, env: JumpEnv) -> JumpService {
        JumpService { os, env }
    }

    /// `jump(to:)`.
    pub fn jump(&self, target: &JumpTarget) -> Result<String, JumpError> {
        match self.os {
            Os::Mac => self.jump_mac(target),
            Os::Windows => self.jump_windows(target),
        }
    }

    // ------------------------------------------------------------------------------------------------------------- shared helpers

    fn open(&self, arguments: &[&str]) -> Result<(), JumpError> {
        let owned: Vec<String> = arguments.iter().map(|a| a.to_string()).collect();
        (self.env.open_action)(&owned)
    }

    fn run_apple_script(&self, script: &str) -> Result<String, JumpError> {
        (self.env.apple_script_runner)(script)
    }

    fn app_running(&self, bundle_identifier: &str) -> bool {
        (self.env.app_running_checker)(bundle_identifier)
    }

    fn installed(&self, bundle_identifier: &str) -> bool {
        (self.env.application_resolver)(bundle_identifier).is_some()
    }

    // ------------------------------------------------------------------------------------------------------------------- macOS

    fn jump_mac(&self, target: &JumpTarget) -> Result<String, JumpError> {
        // tmux sessions: switch pane first, then use the terminal-specific jump to focus the correct window/tab (not just activate the app).
        if target.tmux_target.as_deref().is_some_and(|t| !t.is_empty()) {
            let pane_selected = self.jump_to_tmux_pane(target, None);

            let descriptor = self.resolve_terminal_app(&target.terminal_app);

            // Use the full terminal-specific jump (AppleScript for Ghostty/iTerm, CLI for WezTerm, etc.) to focus the correct window/tab.
            if let Some(descriptor) = descriptor {
                match descriptor.bundle_identifier {
                    "com.mitchellh.ghostty" => {
                        if self.jump_to_ghostty_terminal(target)? {
                            return Ok("Focused the matching tmux pane in Ghostty.".to_string());
                        }
                    }
                    "com.googlecode.iterm2" => {
                        if self.jump_to_iterm_session(target)? {
                            return Ok("Focused the matching tmux pane in iTerm.".to_string());
                        }
                    }
                    "com.apple.Terminal" => {
                        if self.jump_to_terminal_tab(target)? {
                            return Ok("Focused the matching tmux pane in Terminal.".to_string());
                        }
                    }
                    "com.superlogical.rex" => {
                        if self.jump_to_rex_block_hosting_tmux(target) {
                            return Ok("Focused the matching tmux pane in Rex.".to_string());
                        }
                    }
                    _ => {}
                }

                // Fallback: at least activate the app
                self.open(&["-b", descriptor.bundle_identifier])?;
                return Ok(if pane_selected {
                    format!("Focused the matching tmux pane and activated {}.", descriptor.display_name)
                } else {
                    format!("Activated {}. tmux pane targeting failed.", descriptor.display_name)
                });
            }

            if pane_selected {
                return Ok("Focused the matching tmux pane.".to_string());
            }
        }

        if target.terminal_app.trim().eq_ignore_ascii_case("kitty") {
            let focused = self.jump_to_kitty_window(target);
            self.open(&["-b", KITTY_BUNDLE_ID])?;
            return Ok(if focused { "Focused the matching kitty window.".to_string() } else { "Activated kitty. Exact window targeting is still best-effort.".to_string() });
        }

        if let Some(host_app_name) = self.unrecognized_host_app_name(&target.terminal_app) {
            if self.open(&["-a", &host_app_name]).is_ok() {
                return Ok(format!("Activated {host_app_name}."));
            }
        }

        let normalized_preferred_name = normalize_terminal_app_name(&target.terminal_app);
        let descriptor = self.resolve_terminal_app(&target.terminal_app);
        let working_directory = target.working_directory.as_deref();
        let has_working_directory = working_directory.is_some_and(|d| (self.env.path_exists)(d));
        let has_precise_locator = [target.terminal_session_id.as_deref(), target.terminal_tty.as_deref()].iter().any(|v| v.is_some_and(|s| !s.trim().is_empty()));
        let preferred_bundle_identifier = descriptor.and_then(|d| preferred_bundle_identifier_for_alias(d, &normalized_preferred_name));
        let resolved_bundle_identifier = descriptor.map(|d| self.resolve_bundle_identifier(d, preferred_bundle_identifier));
        let app_is_running = resolved_bundle_identifier.map(|id| self.app_running(id)).unwrap_or(false);

        // Zellij is a terminal multiplexer, not a macOS .app. Handle it before the descriptor-based dispatch since it won't have one.
        if target.terminal_app.to_lowercase() == "zellij" {
            if self.jump_to_zellij_pane(target, None) {
                return Ok("Focused the matching Zellij pane.".to_string());
            }
            // Fallback: activate whichever parent terminal is running.
            if let Some(parent) = self.running_zellij_parent_terminal() {
                self.open(&["-b", parent])?;
                return Ok("Activated parent terminal. Zellij pane targeting could not find the pane.".to_string());
            }
            return Err(JumpError::UnsupportedTerminal("Zellij (no parent terminal found)".to_string()));
        }

        if let Some(descriptor) = descriptor {
            let id = resolved_bundle_identifier.unwrap_or(descriptor.bundle_identifier);
            match id {
                "ai.opencode.desktop" => {
                    self.open(&["-b", "ai.opencode.desktop"])?;
                    return Ok("Activated OpenCode.app.".to_string());
                }
                "com.openai.codex" => {
                    // If we have a thread ID, use the codex:// URL scheme to open the specific conversation directly.
                    // Otherwise just activate the app.
                    if let Some(thread_id) = target.codex_thread_id.as_deref().filter(|t| !t.is_empty()) {
                        self.open(&[&format!("codex://threads/{thread_id}")])?;
                        return Ok("Focused the Codex.app conversation.".to_string());
                    }
                    self.open(&["-b", "com.openai.codex"])?;
                    return Ok("Activated Codex.app.".to_string());
                }
                "com.anthropic.claudefordesktop" => {
                    // Claude Desktop hosts the conversation in-app; there is no per-session deep link, so just bring the app forward.
                    self.open(&["-b", "com.anthropic.claudefordesktop"])?;
                    return Ok("Activated Claude.".to_string());
                }
                "com.conductor.app" => {
                    // No per-session deep link; bring the app forward, like Claude.app.
                    self.open(&["-b", "com.conductor.app"])?;
                    return Ok("Activated Conductor.".to_string());
                }
                "com.googlecode.iterm2" => {
                    if self.jump_to_iterm_session(target)? {
                        return Ok("Focused the matching iTerm session.".to_string());
                    }
                }
                "com.cmuxterm.app" => {
                    if self.jump_to_cmux_terminal(target) {
                        return Ok("Focused the matching cmux terminal.".to_string());
                    }
                }
                "com.superlogical.rex" => {
                    if self.jump_to_rex_block(target) {
                        return Ok("Focused the matching Rex block.".to_string());
                    }
                }
                "com.mitchellh.ghostty" => {
                    if self.jump_to_ghostty_terminal(target)? {
                        return Ok("Focused the matching Ghostty terminal.".to_string());
                    }
                }
                "com.apple.Terminal" => {
                    if self.jump_to_terminal_tab(target)? {
                        return Ok("Focused the matching Terminal tab.".to_string());
                    }
                }
                "dev.warp.Warp-Stable" => return self.jump_to_warp_pane(target),
                "fun.tw93.kaku" | "com.github.wez.wezterm" => {
                    let tool = if descriptor.bundle_identifier == "fun.tw93.kaku" { Tool::Kaku } else { Tool::Wezterm };
                    let bundle = descriptor.bundle_identifier;
                    if self.jump_to_wezterm_family_terminal(target, tool, &|| {
                        let _ = self.open(&["-b", bundle]);
                    }) {
                        return Ok(format!("Focused the matching {} pane.", descriptor.display_name));
                    }
                }
                id if is_vscode_family_bundle_id(id) => {
                    if let Some(working_directory) = working_directory {
                        if self.jump_to_vscode_family_workspace(working_directory, id) {
                            return Ok(format!("Focused the matching {} workspace.", descriptor.display_name));
                        }
                    }
                    if app_is_running {
                        self.open(&["-b", id])?;
                        return Ok(format!("Activated {}.", descriptor.display_name));
                    }
                }
                id if is_jetbrains_bundle_id(id) => {
                    if let Some(working_directory) = working_directory {
                        if self.jump_to_jetbrains_project(working_directory, id) {
                            return Ok(format!("Focused the matching {} project.", descriptor.display_name));
                        }
                    }
                    if app_is_running {
                        self.open(&["-b", id])?;
                        return Ok(format!("Activated {}.", descriptor.display_name));
                    }
                }
                _ => {}
            }
        }

        let bundle_to_open = |d: &TerminalAppDescriptor| resolved_bundle_identifier.unwrap_or(d.bundle_identifier);

        if let Some(descriptor) = descriptor {
            if has_precise_locator && app_is_running {
                self.open(&["-b", bundle_to_open(descriptor)])?;
                return Ok(format!("Activated {}. Exact pane targeting could not find the live terminal.", descriptor.display_name));
            }
        }

        if let (Some(descriptor), true, Some(working_directory)) = (descriptor, has_working_directory, working_directory) {
            self.open(&["-b", bundle_to_open(descriptor), working_directory])?;
            return Ok(format!("Opened {} in {}. Exact pane targeting is still best-effort.", target.workspace_name, descriptor.display_name));
        }

        if let Some(descriptor) = descriptor {
            self.open(&["-b", bundle_to_open(descriptor)])?;
            return Ok(format!("Activated {}. Exact pane targeting is still best-effort.", descriptor.display_name));
        }

        if let (true, Some(working_directory)) = (has_working_directory, working_directory) {
            self.open(&[working_directory])?;
            return Ok(format!("Opened {} in Finder because no supported terminal app could be resolved.", target.workspace_name));
        }

        Err(JumpError::UnsupportedTerminal(target.terminal_app.clone()))
    }

    fn resolve_terminal_app(&self, preferred_name: &str) -> Option<&'static TerminalAppDescriptor> {
        let normalized = normalize_terminal_app_name(preferred_name);

        // "Unknown" is the hook-side sentinel meaning "we could not classify this terminal". Returning None lets jump fall through to
        // the Finder cwd fallback instead of silently activating the first installed known terminal.
        if normalized == "unknown" {
            return None;
        }

        if let Some(exact) = KNOWN_APPS.iter().find(|d| d.display_name.to_lowercase() == normalized || d.aliases.contains(&normalized.as_str())) {
            return Some(exact);
        }

        KNOWN_APPS.iter().find(|d| self.is_installed(d))
    }

    /// A host app named by the hook's process-ancestry fallback rather than a terminal we integrate with.
    fn unrecognized_host_app_name(&self, preferred_name: &str) -> Option<String> {
        let normalized = normalize_terminal_app_name(preferred_name);
        let name = preferred_name.trim();
        // a name from a hook is only ever an application's name: not a path to a bundle or a script, not an option for `open`
        if normalized.is_empty()
            || normalized == "unknown"
            || normalized == "zellij"
            || name.starts_with('-')
            || name.contains(['/', '\\', ':', '\n', '\r', '\0'])
            || KNOWN_APPS.iter().any(|d| d.display_name.to_lowercase() == normalized || d.aliases.contains(&normalized.as_str()))
        {
            return None;
        }
        Some(name.to_string())
    }

    fn is_installed(&self, descriptor: &TerminalAppDescriptor) -> bool {
        descriptor.all_bundle_identifiers().any(|id| self.installed(id))
    }

    fn resolve_bundle_identifier(&self, descriptor: &'static TerminalAppDescriptor, preferred_bundle_identifier: Option<&'static str>) -> &'static str {
        if let Some(preferred) = preferred_bundle_identifier {
            if self.app_running(preferred) {
                return preferred;
            }
            if self.installed(preferred) {
                return preferred;
            }
        }
        if let Some(running) = descriptor.all_bundle_identifiers().find(|id| self.app_running(id)) {
            return running;
        }
        if let Some(installed) = descriptor.all_bundle_identifiers().find(|id| self.installed(id)) {
            return installed;
        }
        preferred_bundle_identifier.unwrap_or(descriptor.bundle_identifier)
    }

    /// Bundle identifiers of terminal emulators that commonly host Zellij, derived from `KNOWN_APPS`: the first that is running.
    fn running_zellij_parent_terminal(&self) -> Option<&'static str> {
        KNOWN_APPS.iter().map(|d| d.bundle_identifier).find(|id| self.app_running(id))
    }

    // -------------------------------------------------------------------------------------------------------------------- iTerm

    fn jump_to_iterm_session(&self, target: &JumpTarget) -> Result<bool, JumpError> {
        let session_id = escape_apple_script(target.terminal_session_id.as_deref());
        let tty = escape_apple_script(target.terminal_tty.as_deref());
        let script = format!(
            r#"tell application "iTerm"
    if not (it is running) then return ""
    activate
    repeat with aWindow in windows
        repeat with aTab in tabs of aWindow
            repeat with aSession in sessions of aTab
                set matched to false
                if "{session_id}" is not "" and (id of aSession as text) is "{session_id}" then
                    set matched to true
                end if
                if not matched and "{tty}" is not "" and (tty of aSession as text) is "{tty}" then
                    set matched to true
                end if
                if matched then
                    select aWindow
                    tell aWindow to select aTab
                    select aSession
                    return "matched"
                end if
            end repeat
        end repeat
    end repeat
end tell
return """#
        );

        Ok(self.run_apple_script(&script)? == "matched")
    }

    // ------------------------------------------------------------------------------------- VS Code family / JetBrains IDE family

    fn jump_to_vscode_family_workspace(&self, workspace_path: &str, bundle_identifier: &str) -> bool {
        let Some(cli) = lookup(VSCODE_FAMILY_CLI, bundle_identifier) else { return false };
        (self.env.process_runner)(cli, &["-r".to_string(), workspace_path.to_string()])
    }

    fn jump_to_jetbrains_project(&self, project_path: &str, bundle_identifier: &str) -> bool {
        let Some(cli) = lookup(JETBRAINS_CLI, bundle_identifier) else { return false };
        (self.env.process_runner)(cli, &[project_path.to_string()])
    }

    // ---------------------------------------------------------------------------------------------------------------------- Rex

    fn jump_to_rex_block(&self, target: &JumpTarget) -> bool {
        match target.terminal_session_id.as_deref() {
            Some(block_id) if !block_id.is_empty() => self.focus_rex_block(block_id),
            _ => false,
        }
    }

    fn rex(&self, arguments: &[&str]) -> Option<String> {
        let owned: Vec<String> = arguments.iter().map(|a| a.to_string()).collect();
        (self.env.rex_runner)(&owned)
    }

    fn focus_rex_block(&self, block_id: &str) -> bool {
        // `rex block focus` only moves focus inside the block's window. Rex.app switches to another session only through the client
        // action `session.select`, which needs Remote Control on in Rex's settings. Try it, and ignore the failure when it is off.
        if let Some(location) = self.rex(&["block", "inspect", block_id, "--json"]).and_then(|d| serde_json::from_str::<RexBlockLocation>(&d).ok()) {
            let mut select = vec!["do".to_string(), "session.select".to_string(), format!("session_id={}", location.session_id)];
            if let Some(window_id) = location.block.window_id {
                select.push(format!("window_id={window_id}"));
            }
            let _ = (self.env.rex_runner)(&select);
        }

        if self.rex(&["block", "focus", block_id]).is_none() {
            return false;
        }
        let _ = self.open(&["-b", "com.superlogical.rex"]);
        true
    }

    /// Inside tmux the hooks drop REX_BLOCK, because tmux panes inherit it from whichever shell started the tmux server. Find the
    /// block whose foreground process is a tmux client. Prefer a client that already shows the target session; otherwise switch the
    /// matched Rex client to it, because `jump_to_tmux_pane` switches only the first client, which may belong to another terminal.
    fn jump_to_rex_block_hosting_tmux(&self, target: &JumpTarget) -> bool {
        let Some(tmux_target) = target.tmux_target.as_deref() else { return false };
        let session: &str = tmux_target.split(':').next().unwrap_or(tmux_target);
        let socket = target.tmux_socket_path.as_deref().filter(|s| !s.is_empty());
        let t = |args: &[&str]| (self.env.tool_runner)(&tmux_cmd(None, socket, args));
        let client_listing = t(&["list-clients", "-F", "#{client_pid}\t#{client_tty}\t#{client_session}"]).unwrap_or_default();
        struct Client {
            pid: i64,
            tty: String,
            session: String,
        }
        let clients: Vec<Client> = client_listing
            .split('\n')
            .filter(|l| !l.is_empty())
            .filter_map(|line| {
                let fields: Vec<&str> = line.split('\t').collect();
                if fields.len() != 3 {
                    return None;
                }
                Some(Client { pid: fields[0].parse().ok()?, tty: fields[1].to_string(), session: fields[2].to_string() })
            })
            .collect();
        if clients.is_empty() {
            return false;
        }
        let Some(listing) = self.rex(&["block", "ls", "-A", "-q", "--short=false"]) else { return false };
        let block_ids: Vec<String> = listing.split('\n').filter(|l| !l.is_empty()).map(str::to_string).collect();
        let preferring: HashSet<i64> = clients.iter().filter(|c| c.session == session).map(|c| c.pid).collect();
        let among: HashSet<i64> = clients.iter().map(|c| c.pid).collect();
        let Some((block_id, pid)) = rex_block_match(&preferring, &among, &block_ids, |id| {
            self.rex(&["block", "call", "-b", id, "process"]).and_then(|d| serde_json::from_str::<RexBlockProcess>(&d).ok())
        }) else {
            return false;
        };

        if let Some(client) = clients.iter().find(|c| c.pid == pid) {
            if client.session != session {
                let _ = t(&["switch-client", "-c", &client.tty, "-t", session]);
            }
        }
        self.focus_rex_block(&block_id)
    }

    // --------------------------------------------------------------------------------------------------------------------- cmux

    fn jump_to_cmux_terminal(&self, target: &JumpTarget) -> bool {
        // Try the cmux Unix socket API to focus a specific surface. Without a surface ID fall back to generic app activation.
        let Some(surface_id) = target.terminal_session_id.as_deref().filter(|s| !s.is_empty()) else { return false };
        if !(self.env.cmux_focuser)(surface_id) {
            return false;
        }

        // Best-effort: activate the cmux app window.
        let _ = self.open(&["-b", "com.cmuxterm.app"]);

        true
    }

    // --------------------------------------------------------------------------------------------------------------------- tmux

    /// `wsl`: the WSL distribution tmux runs in (Windows), `None` for a tmux on this system.
    fn jump_to_tmux_pane(&self, target: &JumpTarget, wsl: Option<&str>) -> bool {
        let Some(reported) = target.tmux_target.as_deref().filter(|t| !t.is_empty()) else { return false };

        // tmuxTarget is "session:window.pane" (e.g. "oss-contributions:3.0"). From a GUI app (outside tmux) there is no "current
        // client": $TMUX is not set. We must explicitly find the client TTY and pass it via -c to switch-client.
        let socket = target.tmux_socket_path.as_deref().filter(|s| !s.is_empty());
        let t = |args: &[&str]| (self.env.tool_runner)(&tmux_cmd(wsl, socket, args));

        // A hook only knows the pane id its shell was given ($TMUX_PANE, "%12"): ask tmux for the pane's "session:window.pane"
        // (`TmuxPaneResolver.pane(forPaneID:)`). A pane tmux no longer knows cannot be jumped to.
        let resolved;
        let tmux_target = if reported.starts_with('%') {
            let Some(out) = t(&["display-message", "-p", "-t", reported, "#{session_name}:#{window_index}.#{pane_index}"]) else { return false };
            resolved = out.trim().to_string();
            if resolved.is_empty() {
                return false;
            }
            resolved.as_str()
        } else {
            reported
        };

        // Extract "session:window" and "session" from "session:window.pane"
        let session_window = match tmux_target.rfind('.') {
            Some(dot) => &tmux_target[..dot],
            None => tmux_target,
        };
        let session_name = match tmux_target.find(':') {
            Some(colon) => &tmux_target[..colon],
            None => tmux_target,
        };

        // Find the client TTY (and the session it is already attached to) so we can explicitly target it with switch-client.
        let client_line = t(&["list-clients", "-F", "#{client_tty}\t#{client_session}"]).and_then(|out| out.split('\n').find(|l| !l.is_empty()).map(str::to_string));
        let client_fields: Vec<String> = client_line.map(|l| l.split('\t').map(str::to_string).collect()).unwrap_or_default();
        let client_tty = client_fields.first().filter(|f| !f.is_empty());
        let client_session = client_fields.get(1);

        // Step 1: switch-client: point the client at the target session. Skip it when the client is already attached to that session:
        // a redundant switch-client makes terminals that mirror tmux state (iTerm2's tmux integration, `tmux -CC`) re-attach and
        // rebuild every native window, which loses window placement/fullscreen. select-window / select-pane below are enough then.
        if let Some(client_tty) = client_tty {
            if client_session.map(String::as_str) != Some(session_name) {
                let _ = t(&["switch-client", "-c", client_tty, "-t", session_name]);
            }
        }

        // Step 2: select-window: switch to the correct window.
        let _ = t(&["select-window", "-t", session_window]);

        // Step 3: select-pane: focus the exact pane.
        t(&["select-pane", "-t", tmux_target]).is_some()
    }

    // ------------------------------------------------------------------------------------------------------------------- Zellij

    /// Parses the encoded `terminal_session_id` (format: `paneId:sessionName`) and uses `zellij action` to switch to the tab
    /// containing that pane. `wsl`: the WSL distribution Zellij runs in (Windows).
    fn jump_to_zellij_pane(&self, target: &JumpTarget, wsl: Option<&str>) -> bool {
        let Some(encoded) = target.terminal_session_id.as_deref().filter(|e| !e.is_empty()) else { return false };

        let (pane_id_string, session_name) = match encoded.split_once(':') {
            Some((pane, session)) => (pane, Some(session).filter(|s| !s.is_empty())),
            None => (encoded, None),
        };
        let Ok(pane_id) = pane_id_string.parse::<u32>() else { return false };

        let z = |args: &[&str]| (self.env.tool_runner)(&zellij_cmd(wsl, session_name, args));

        // Query all panes to find which tab contains our target pane.
        let Some(tab_position) = z(&["action", "list-panes", "--json", "--tab"]).and_then(|json| zellij_tab_of(&json, pane_id)) else { return false };

        // Switch to the tab (1-indexed).
        let switched = z(&["action", "go-to-tab", &(tab_position + 1).to_string()]).is_some();

        // Activate the parent terminal app window.
        if self.os == Os::Mac {
            if let Some(parent) = self.running_zellij_parent_terminal() {
                let _ = self.open(&["-b", parent]);
            }
        }

        switched
    }

    // ----------------------------------------------------------------------------------------------------------------- Ghostty

    fn jump_to_ghostty_terminal(&self, target: &JumpTarget) -> Result<bool, JumpError> {
        Ok(self.run_apple_script(&ghostty_jump_script(target))? == "matched")
    }

    // ------------------------------------------------------------------------------------------------------------- Terminal.app

    fn jump_to_terminal_tab(&self, target: &JumpTarget) -> Result<bool, JumpError> {
        let tty = escape_apple_script(target.terminal_tty.as_deref());
        let pane_title = escape_apple_script(Some(&target.pane_title));
        let script = format!(
            r#"tell application "Terminal"
    if not (it is running) then return ""
    activate
    repeat with aWindow in windows
        repeat with aTab in tabs of aWindow
            if "{tty}" is not "" and (tty of aTab as text) is "{tty}" then
                set selected of aTab to true
                set frontmost of aWindow to true
                return "matched"
            end if
            if "{pane_title}" is not "" and (custom title of aTab as text) contains "{pane_title}" then
                set selected of aTab to true
                set frontmost of aWindow to true
                return "matched"
            end if
        end repeat
    end repeat
end tell
return """#
        );

        Ok(self.run_apple_script(&script)? == "matched")
    }

    // ------------------------------------------------------------------------------------------------------ kitty (Vibe Play)

    /// kitty has no entry in Open Island's table: its window is focused through remote control (`kitten @ focus-window`, over the
    /// socket the hook's environment named), after which the application is brought forward. `terminal_session_id` is kitty's window id.
    fn jump_to_kitty_window(&self, target: &JumpTarget) -> bool {
        let Some(window) = target.terminal_session_id.as_deref().and_then(|id| clean("kittyWindow", id)) else { return false };
        let mut args = jump::argv(&["@"]);
        if let Some(listen) = self.env.term_env.get("kittyListen").and_then(|v| clean("kittyListen", v)) {
            args.extend(["--to".to_string(), listen]);
        }
        args.extend(jump::argv(&["focus-window", "--match", &format!("id:{window}")]));
        (self.env.tool_runner)(&Cmd { tool: Tool::Kitten, args }).is_some()
    }

    // ------------------------------------------------------------------------------------------ WezTerm family (Kaku / WezTerm)

    /// `activate` runs after a pane was activated: brings the application forward (macOS `open -b`, Windows window raise).
    fn jump_to_wezterm_family_terminal(&self, target: &JumpTarget, tool: Tool, activate: &dyn Fn()) -> bool {
        let Some(panes) = self.wezterm_family_list_panes(tool) else { return false };

        // Candidates in order: pane_id (stored in terminal_session_id), TTY, working directory, title.
        let mut candidates: Vec<i64> = Vec::new();
        if let Some(pane_id) = target.terminal_session_id.as_deref().and_then(|s| s.parse::<i64>().ok()) {
            if panes.iter().any(|p| p.pane_id == pane_id) {
                candidates.push(pane_id);
            }
        }
        if let Some(target_tty) = target.terminal_tty.as_deref().filter(|t| !t.is_empty()) {
            if let Some(matched) = panes.iter().find(|p| p.tty_name.as_deref() == Some(target_tty)) {
                candidates.push(matched.pane_id);
            }
        }
        if let Some(target_cwd) = target.working_directory.as_deref() {
            let normalized_target = path_key(self.os, target_cwd);
            if let Some(matched) = panes.iter().find(|p| path_key(self.os, &wezterm_family_normalize_cwd(&p.cwd)) == normalized_target) {
                candidates.push(matched.pane_id);
            }
        }
        if !target.pane_title.is_empty() {
            if let Some(matched) = panes.iter().find(|p| p.title.contains(&target.pane_title)) {
                candidates.push(matched.pane_id);
            }
        }

        for pane_id in candidates {
            if self.wezterm_family_activate_pane(tool, pane_id) {
                activate();
                return true;
            }
        }
        false
    }

    fn wezterm_family_list_panes(&self, tool: Tool) -> Option<Vec<WeztermFamilyPane>> {
        let output = (self.env.tool_runner)(&Cmd { tool, args: jump::argv(&["cli", "list", "--format", "json"]) })?;
        serde_json::from_str(&output).ok()
    }

    fn wezterm_family_activate_pane(&self, tool: Tool, pane_id: i64) -> bool {
        (self.env.tool_runner)(&Cmd { tool, args: jump::argv(&["cli", "activate-pane", "--pane-id", &pane_id.to_string()]) }).is_some()
    }

    // ---------------------------------------------------------------------------------------------------------------------- Warp

    /// Shared with `text_send`: puts Warp in front on the tab holding the agent's pane.
    pub fn jump_to_warp_pane(&self, target: &JumpTarget) -> Result<String, JumpError> {
        // 1. Always activate Warp first: this is the baseline behavior. The keystroker also activates Warp, but running `open -b`
        //    here ensures it is foreground even in the early-return branch below where no AppleScript ever fires.
        self.open(&["-b", WARP_BUNDLE_ID])?;

        // 2. If we don't have a mapped pane UUID, we're done. This happens when the Warp reader couldn't resolve the agent's cwd to
        //    a pane, usually because the agent was launched through a compound command (`cd /tmp/foo && claude`) that bypassed Warp's
        //    shell-integration prompt render, so terminal_panes.cwd was never updated for that pane.
        let Some(target_pane_uuid) = target.warp_pane_uuid.as_deref() else {
            return Ok("Activated Warp. No precise pane mapping available.".to_string());
        };

        // 3. Wait for Warp to actually become the foreground app. `open -b` exits immediately but the WindowServer activation is
        //    async and can take 50-300 ms depending on machine load. Poll until Warp is really frontmost or the cap is hit.
        let frontmost_start = Instant::now();
        while !(self.env.warp_frontmost_checker)() {
            if frontmost_start.elapsed() >= WARP_FRONTMOST_MAX_WAIT {
                break;
            }
            std::thread::sleep(WARP_FRONTMOST_POLL_INTERVAL);
        }

        // 4. Fast path: if Warp is already showing the target pane we're done, no tab-advance needed.
        if (self.env.warp_focused_pane_reader)().as_deref() == Some(target_pane_uuid) {
            return Ok("Focused the matching Warp tab.".to_string());
        }

        // 5. Cycle via repeated "Switch to Next Tab" clicks with a cap. At most tabCount-1 cycles reach any tab from any starting
        //    point; +2 is a safety margin for counting quirks and the rare case where active_tab_index is briefly stale between a
        //    click and the next SQLite read.
        let tab_count = (self.env.warp_tab_count_reader)().max(1);
        let max_attempts = tab_count + 2;

        for _ in 0..max_attempts {
            self.env.warp_keystroker.send_cmd_shift_right_bracket();
            std::thread::sleep(WARP_TAB_CYCLE_SETTLE_DELAY);
            if (self.env.warp_focused_pane_reader)().as_deref() == Some(target_pane_uuid) {
                return Ok("Focused the matching Warp tab.".to_string());
            }
        }

        Ok("Activated Warp but could not confirm precision focus.".to_string())
    }

    // ------------------------------------------------------------------------------------------------------------------ Windows

    fn wsl_distro(&self) -> Option<String> {
        self.env.term_env.get("wslDistro").and_then(|v| clean("wslDistro", v))
    }

    fn jump_windows(&self, target: &JumpTarget) -> Result<String, JumpError> {
        let wsl = self.wsl_distro();
        let name = normalize_windows_app_name(&target.terminal_app);
        let app = if name == "zellij" || name == "tmux" { None } else { resolve_windows_app(&name) };

        // A multiplexer (tmux, Zellij, in WSL or not) selects its pane first; the terminal around it is brought forward after.
        let tmux = target.tmux_target.as_deref().is_some_and(|t| !t.is_empty());
        if tmux || name == "zellij" {
            let pane_selected = if tmux { self.jump_to_tmux_pane(target, wsl.as_deref()) } else { self.jump_to_zellij_pane(target, wsl.as_deref()) };
            let mux = if tmux { "tmux" } else { "Zellij" };
            return match (self.windows_raise(app, target, &name, wsl.is_some()), pane_selected) {
                (Some(display), true) if tmux => Ok(format!("Focused the matching tmux pane and activated {display}.")),
                (Some(_), true) => Ok(format!("Focused the matching {mux} pane.")),
                (Some(display), false) => Ok(format!("Activated {display}. {mux} pane targeting failed.")),
                (None, true) => Ok(format!("Focused the matching {mux} pane.")),
                (None, false) => Err(JumpError::UnsupportedTerminal(target.terminal_app.clone())),
            };
        }

        let working_directory = target.working_directory.as_deref().filter(|d| (self.env.path_exists)(d));
        if let Some(app) = app {
            match app.kind {
                WinKind::Codex => {
                    // the id ends up in a protocol handler's command line: only the characters of a thread id pass
                    let thread_id = target.codex_thread_id.as_deref().filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
                    if let Some(thread_id) = thread_id {
                        if self.env.windows.open_url(&format!("codex://threads/{thread_id}")) {
                            return Ok("Focused the Codex.app conversation.".to_string());
                        }
                    }
                    if self.windows_raise(Some(app), target, &name, false).is_some() {
                        return Ok("Activated Codex.app.".to_string());
                    }
                }
                WinKind::Plain => {
                    if self.windows_raise(Some(app), target, &name, false).is_some() {
                        return Ok(format!("Activated {}.", app.display_name));
                    }
                }
                WinKind::WezTerm => {
                    let raise = || {
                        let _ = self.windows_raise(Some(app), target, &name, false);
                    };
                    if self.jump_to_wezterm_family_terminal(target, Tool::Wezterm, &raise) {
                        return Ok(format!("Focused the matching {} pane.", app.display_name));
                    }
                    if self.windows_raise(Some(app), target, &name, false).is_some() {
                        return Ok(format!("Activated {}. Exact pane targeting is still best-effort.", app.display_name));
                    }
                }
                WinKind::Terminal => {
                    if self.windows_raise(Some(app), target, &name, false).is_some() {
                        return Ok(format!("Activated {}. Exact pane targeting is still best-effort.", app.display_name));
                    }
                }
                WinKind::Editor(cli) | WinKind::JetBrains(cli) | WinKind::Zed(cli) => {
                    if let Some(folder) = working_directory {
                        let args: Vec<String> = match app.kind {
                            WinKind::Editor(_) => vec!["-r".to_string(), folder.to_string()],
                            _ => vec![folder.to_string()],
                        };
                        let host_is_editor = {
                            let host = self.env.windows.host_window();
                            host != NO_WINDOW && self.env.windows.window_stem(host).is_some_and(|s| app.stems.contains(&s.as_str()))
                        };
                        if (self.env.process_runner)(cli, &args) || (host_is_editor && self.env.windows.open_folder_with_host(folder)) {
                            let what = if matches!(app.kind, WinKind::JetBrains(_)) { "project" } else { "workspace" };
                            return Ok(format!("Focused the matching {} {what}.", app.display_name));
                        }
                    }
                    if app.stems.iter().any(|s| self.env.windows.process_running(s)) && self.windows_raise(Some(app), target, &name, false).is_some() {
                        return Ok(format!("Activated {}.", app.display_name));
                    }
                }
            }
            return Err(JumpError::UnsupportedTerminal(target.terminal_app.clone()));
        }

        // Not a terminal we know: the window of whatever hosts the agent.
        match self.windows_raise(None, target, &name, false) {
            Some(display) => Ok(format!("Activated {display}.")),
            None => Err(JumpError::UnsupportedTerminal(target.terminal_app.clone())),
        }
    }

    /// Brings the window of `app` forward (the host window of the agent when it belongs to the app, else the window whose title
    /// carries the session's pane title or workspace name, else the topmost window of the app). Without a known app: the host
    /// window, else (WSL) the topmost Windows Terminal window, else the window of the program named like the terminal. The display
    /// name of what was raised.
    fn windows_raise(&self, app: Option<&WinApp>, target: &JumpTarget, name: &str, in_wsl: bool) -> Option<String> {
        let w = &*self.env.windows;
        let host = w.host_window();
        let hints = [Some(target.pane_title.as_str()).filter(|t| !t.is_empty()), Some(target.workspace_name.as_str()).filter(|t| !t.is_empty()), None];
        match app {
            Some(app) => {
                // an editor runs all its windows in one process, so the host window of an agent is merely the first of them: the window
                // that has the session's folder open comes first
                if matches!(app.kind, WinKind::Editor(_) | WinKind::JetBrains(_) | WinKind::Zed(_)) {
                    if let Some(folder) = hints[1] {
                        for stem in app.stems {
                            let found = w.find_window(stem, Some(folder));
                            if found != NO_WINDOW && w.focus_window(found) {
                                return Some(app.display_name.to_string());
                            }
                        }
                    }
                }
                if host != NO_WINDOW && w.window_stem(host).is_some_and(|s| app.stems.contains(&s.as_str())) && w.focus_window(host) {
                    return Some(app.display_name.to_string());
                }
                for hint in hints {
                    for stem in app.stems {
                        let found = w.find_window(stem, hint);
                        if found != NO_WINDOW && w.focus_window(found) {
                            return Some(app.display_name.to_string());
                        }
                    }
                }
                None
            }
            None => {
                let display = {
                    let trimmed = target.terminal_app.trim();
                    if trimmed.is_empty() { "terminal".to_string() } else { trimmed.to_string() }
                };
                if host != NO_WINDOW && w.focus_window(host) {
                    return Some(display);
                }
                let stem = if in_wsl { "windowsterminal" } else { name };
                for hint in hints {
                    let found = w.find_window(stem, hint);
                    if found != NO_WINDOW && w.focus_window(found) {
                        return Some(if in_wsl { "Windows Terminal".to_string() } else { display });
                    }
                }
                None
            }
        }
    }
}

// ----------------------------------------------------------------------------------------------------------- Windows applications

#[derive(Clone, Copy)]
enum WinKind {
    /// A terminal whose window is raised (its tabs share one window).
    Terminal,
    WezTerm,
    /// A VS Code family editor, with its command line program (`code -r <folder>`).
    Editor(&'static str),
    /// Zed (`zed <folder>`).
    Zed(&'static str),
    /// A JetBrains IDE, with its launcher (`idea <folder>`).
    JetBrains(&'static str),
    Codex,
    /// An application with no per-session handle: its window is raised.
    Plain,
}

struct WinApp {
    display_name: &'static str,
    aliases: &'static [&'static str],
    /// Lower-cased executable stems of the processes that own its windows.
    stems: &'static [&'static str],
    kind: WinKind,
}

const WINDOWS_APPS: &[WinApp] = &[
    WinApp { display_name: "Windows Terminal", aliases: &["windows terminal", "windowsterminal", "wt", "windows_terminal"], stems: &["windowsterminal"], kind: WinKind::Terminal },
    WinApp { display_name: "WezTerm", aliases: &["wezterm", "wezterm-gui"], stems: &["wezterm-gui", "wezterm"], kind: WinKind::WezTerm },
    WinApp { display_name: "Warp", aliases: &["warp", "warpterminal"], stems: &["warp"], kind: WinKind::Terminal },
    WinApp { display_name: "Alacritty", aliases: &["alacritty"], stems: &["alacritty"], kind: WinKind::Terminal },
    WinApp { display_name: "Git Bash", aliases: &["git bash", "git-bash", "gitbash", "mintty"], stems: &["mintty", "git-bash"], kind: WinKind::Terminal },
    WinApp { display_name: "ConEmu", aliases: &["conemu", "conemu64"], stems: &["conemu64", "conemu"], kind: WinKind::Terminal },
    WinApp { display_name: "Hyper", aliases: &["hyper"], stems: &["hyper"], kind: WinKind::Terminal },
    WinApp { display_name: "Tabby", aliases: &["tabby"], stems: &["tabby"], kind: WinKind::Terminal },
    WinApp { display_name: "Codex.app", aliases: &["codex.app", "codex"], stems: &["codex"], kind: WinKind::Codex },
    WinApp { display_name: "OpenCode.app", aliases: &["opencode.app", "opencode desktop", "opencode"], stems: &["opencode"], kind: WinKind::Plain },
    WinApp { display_name: "Claude.app", aliases: &["claude.app", "claude desktop", "claude"], stems: &["claude"], kind: WinKind::Plain },
    WinApp { display_name: "Conductor", aliases: &["conductor"], stems: &["conductor"], kind: WinKind::Plain },
    WinApp { display_name: "Cursor", aliases: &["cursor"], stems: &["cursor"], kind: WinKind::Editor("cursor") },
    WinApp { display_name: "Antigravity", aliases: &["antigravity", "antigravity ide", "antigravity-ide"], stems: &["antigravity ide", "antigravity"], kind: WinKind::Editor("antigravity-ide") },
    WinApp { display_name: "VS Code", aliases: &["vscode", "code", "visual studio code"], stems: &["code"], kind: WinKind::Editor("code") },
    WinApp { display_name: "VS Code Insiders", aliases: &["vscode-insiders", "code-insiders", "code - insiders"], stems: &["code - insiders"], kind: WinKind::Editor("code-insiders") },
    WinApp { display_name: "Windsurf", aliases: &["windsurf"], stems: &["windsurf"], kind: WinKind::Editor("windsurf") },
    WinApp { display_name: "Trae", aliases: &["trae", "trae cn", "trae-cn", "traecn"], stems: &["trae", "trae cn"], kind: WinKind::Editor("trae") },
    WinApp { display_name: "Qoder", aliases: &["qoder"], stems: &["qoder"], kind: WinKind::Editor("qoder") },
    WinApp { display_name: "Zed", aliases: &["zed"], stems: &["zed"], kind: WinKind::Zed("zed") },
    WinApp { display_name: "IntelliJ IDEA", aliases: &["intellij", "idea"], stems: &["idea64", "idea"], kind: WinKind::JetBrains("idea") },
    WinApp { display_name: "WebStorm", aliases: &["webstorm"], stems: &["webstorm64", "webstorm"], kind: WinKind::JetBrains("webstorm") },
    WinApp { display_name: "PyCharm", aliases: &["pycharm"], stems: &["pycharm64", "pycharm"], kind: WinKind::JetBrains("pycharm") },
    WinApp { display_name: "GoLand", aliases: &["goland"], stems: &["goland64", "goland"], kind: WinKind::JetBrains("goland") },
    WinApp { display_name: "CLion", aliases: &["clion"], stems: &["clion64", "clion"], kind: WinKind::JetBrains("clion") },
    WinApp { display_name: "RubyMine", aliases: &["rubymine"], stems: &["rubymine64", "rubymine"], kind: WinKind::JetBrains("rubymine") },
    WinApp { display_name: "PhpStorm", aliases: &["phpstorm"], stems: &["phpstorm64", "phpstorm"], kind: WinKind::JetBrains("phpstorm") },
    WinApp { display_name: "Rider", aliases: &["rider"], stems: &["rider64", "rider"], kind: WinKind::JetBrains("rider") },
    WinApp { display_name: "RustRover", aliases: &["rustrover"], stems: &["rustrover64", "rustrover"], kind: WinKind::JetBrains("rustrover") },
];

fn normalize_windows_app_name(preferred_name: &str) -> String {
    let n = normalize_terminal_app_name(preferred_name);
    n.strip_suffix(".exe").map(str::to_string).unwrap_or(n)
}

fn resolve_windows_app(normalized: &str) -> Option<&'static WinApp> {
    WINDOWS_APPS.iter().find(|a| a.display_name.to_lowercase() == normalized || a.aliases.contains(&normalized) || a.stems.contains(&normalized))
}

/// The display name and executable stems of the Windows editor `name` stands for (`"Cursor"`, `"VS Code"`, `"antigravity"`): an
/// application whose windows each have a folder open. `None` for a terminal, any other application, an unknown name or an empty one.
pub fn editor_app(name: &str) -> Option<(&'static str, &'static [&'static str])> {
    let app = resolve_windows_app(&normalize_windows_app_name(name))?;
    matches!(app.kind, WinKind::Editor(_) | WinKind::JetBrains(_) | WinKind::Zed(_)).then_some((app.display_name, app.stems))
}

// ---------------------------------------------------------------------------------------------------------------- pure helpers

fn normalize_terminal_app_name(preferred_name: &str) -> String {
    preferred_name.trim().to_lowercase()
}

fn preferred_bundle_identifier_for_alias(descriptor: &'static TerminalAppDescriptor, normalized_preferred_name: &str) -> Option<&'static str> {
    if let Some(alias_specific) = lookup(descriptor.preferred_bundle_identifiers_by_alias, normalized_preferred_name) {
        return Some(alias_specific);
    }
    if descriptor.display_name.to_lowercase() == normalized_preferred_name {
        return Some(descriptor.bundle_identifier);
    }
    None
}

fn escape_apple_script(value: Option<&str>) -> String {
    match value {
        Some(v) => v.replace('\\', "\\\\").replace('"', "\\\""),
        None => String::new(),
    }
}

/// The AppleScript that finds a Ghostty terminal (by id, else working directory, else title), brings its window and tab forward and
/// focuses it; with an id it retries until Ghostty's asynchronously updated focus really is that terminal. Answers "matched".
pub fn ghostty_jump_script(target: &JumpTarget) -> String {
    let terminal_session_id = escape_apple_script(target.terminal_session_id.as_deref());
    let working_directory = escape_apple_script(target.working_directory.as_deref());
    let pane_title = escape_apple_script(Some(&target.pane_title));
    let (settle, activation, attempts) = (GHOSTTY_FOCUS_SETTLE_DELAY, GHOSTTY_WINDOW_ACTIVATION_DELAY, GHOSTTY_FOCUS_ATTEMPTS);

    format!(
        r#"tell application "Ghostty"
    if not (it is running) then return ""
    activate

    set targetWindow to missing value
    set targetTab to missing value
    set targetTerminal to missing value

    repeat with aWindow in windows
        repeat with aTab in tabs of aWindow
            repeat with aTerminal in terminals of aTab
                if "{terminal_session_id}" is not "" and (id of aTerminal as text) is "{terminal_session_id}" then
                    set targetWindow to aWindow
                    set targetTab to aTab
                    set targetTerminal to aTerminal
                    exit repeat
                end if
            end repeat

            if targetTerminal is not missing value then
                exit repeat
            end if
        end repeat

        if targetTerminal is not missing value then
            exit repeat
        end if
    end repeat

    if targetTerminal is missing value and "{working_directory}" is not "" then
        repeat with aWindow in windows
            repeat with aTab in tabs of aWindow
                repeat with aTerminal in terminals of aTab
                    if (working directory of aTerminal as text) is "{working_directory}" then
                        set targetWindow to aWindow
                        set targetTab to aTab
                        set targetTerminal to aTerminal
                        exit repeat
                    end if
                end repeat

                if targetTerminal is not missing value then
                    exit repeat
                end if
            end repeat

            if targetTerminal is not missing value then
                exit repeat
            end if
        end repeat
    end if

    if targetTerminal is missing value and "{pane_title}" is not "" then
        repeat with aWindow in windows
            repeat with aTab in tabs of aWindow
                repeat with aTerminal in terminals of aTab
                    if (name of aTerminal as text) contains "{pane_title}" then
                        set targetWindow to aWindow
                        set targetTab to aTab
                        set targetTerminal to aTerminal
                        exit repeat
                    end if
                end repeat

                if targetTerminal is not missing value then
                    exit repeat
                end if
            end repeat

            if targetTerminal is not missing value then
                exit repeat
            end if
        end repeat
    end if

    if targetTerminal is missing value then return ""

    if "{terminal_session_id}" is "" then
        if targetWindow is not missing value then
            activate window targetWindow
            delay {activation}
        end if

        if targetTab is not missing value then
            select tab targetTab
            delay {activation}
        end if

        focus targetTerminal
        delay {settle}
        return "matched"
    end if

    repeat {attempts} times
        if targetWindow is not missing value then
            activate window targetWindow
            delay {activation}
        end if

        if targetTab is not missing value then
            select tab targetTab
            delay {activation}
        end if

        focus targetTerminal
        -- Ghostty updates the focused split asynchronously after focus returns.
        delay {settle}

        try
            if (id of focused terminal of selected tab of front window as text) is "{terminal_session_id}" then
                return "matched"
            end if
        end try
    end repeat
end tell
return """#
    )
}

#[derive(Clone, Debug, Deserialize)]
pub struct RexProcess {
    pub pid: i64,
}

/// `rex block call -b <id> process`.
#[derive(Clone, Debug, Deserialize)]
pub struct RexBlockProcess {
    #[serde(default)]
    pub child: Option<RexProcess>,
    #[serde(default)]
    pub foreground: Option<RexProcess>,
}

#[derive(Debug, Deserialize)]
struct RexBlock {
    #[serde(default)]
    window_id: Option<String>,
}

/// `rex block inspect <id> --json`.
#[derive(Debug, Deserialize)]
struct RexBlockLocation {
    session_id: String,
    block: RexBlock,
}

/// First block hosting a PID in `preferring`, else the first block hosting any PID in `among`. A block's foreground process is tried
/// before its child. One `rex block call` per block (batch through `rex api` if many blocks make jumps slow).
pub fn rex_block_match(preferring: &HashSet<i64>, among: &HashSet<i64>, block_ids: &[String], process: impl Fn(&str) -> Option<RexBlockProcess>) -> Option<(String, i64)> {
    let mut fallback: Option<(String, i64)> = None;
    for block_id in block_ids {
        let Some(info) = process(block_id) else { continue };
        for pid in [info.foreground.as_ref().map(|p| p.pid), info.child.as_ref().map(|p| p.pid)].into_iter().flatten().filter(|p| among.contains(p)) {
            if preferring.contains(&pid) {
                return Some((block_id.clone(), pid));
            }
            if fallback.is_none() {
                fallback = Some((block_id.clone(), pid));
            }
        }
    }
    fallback
}

/// One pane of `wezterm cli list --format json` (also Kaku's).
#[derive(Debug, Deserialize)]
pub struct WeztermFamilyPane {
    pub window_id: i64,
    pub tab_id: i64,
    pub pane_id: i64,
    pub title: String,
    pub cwd: String,
    #[serde(default)]
    pub tty_name: Option<String>,
    pub is_active: bool,
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let Some(v) = s.get(i + 1..i + 3).and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Strips the `file://` scheme (and host) and the percent-encoding from a WezTerm/Kaku cwd URL.
fn wezterm_family_normalize_cwd(cwd: &str) -> String {
    match cwd.strip_prefix("file://") {
        Some(rest) => {
            let path = rest.find('/').map(|slash| &rest[slash..]).unwrap_or("");
            percent_decode(path)
        }
        None => cwd.to_string(),
    }
}

/// `URL(fileURLWithPath:).standardizedFileURL.path`: `.` and `..` and repeated separators folded, no trailing separator. On Windows
/// the comparison is case-insensitive, `\` counts as a separator and the `/C:/x` of a file URL is `C:/x`.
fn path_key(os: Os, path: &str) -> String {
    let unified = match os {
        Os::Mac => path.to_string(),
        Os::Windows => {
            let u = path.replace('\\', "/");
            let drive_after_slash = u.len() >= 3 && u.as_bytes()[0] == b'/' && u.as_bytes()[1].is_ascii_alphabetic() && u.as_bytes()[2] == b':';
            (if drive_after_slash { u[1..].to_string() } else { u }).to_lowercase()
        }
    };
    let absolute = unified.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for segment in unified.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if absolute { format!("/{joined}") } else { joined }
}

// ------------------------------------------------------------------------------------------------- a session no probe has placed yet

/// The jump target of a session the terminal probes have not placed yet (a hook fired a second ago, the monitor has not run): what
/// the hook's environment (`env`), the agent's folder and terminal device, and the application its process tree leads to (`host`: a
/// bundle identifier on macOS, an executable name on Windows; empty when unknown) say, in the shape Open Island's hooks record it
/// (`terminalApp`, `terminalSessionID`, `terminalTTY`, `tmuxTarget`, ...). `tmux` names a pane id's place and the terminal around it
/// (`HermesHookPayload.withRuntimeContext`: a tmux pane overrides what a host terminal's environment leaked into it).
pub fn target_from_env(os: Os, env: &TermEnv, cwd: &str, tty: &str, host: &str, tmux: Option<&dyn TmuxPaneResolving>) -> JumpTarget {
    let get = |k: &str| env.get(k).and_then(|v| clean(k, v));
    let host = jump::effective_host(os, host, env);
    let kind = jump::kind_of(os, &host);
    let mut app: Option<String> = match os {
        Os::Mac => KNOWN_APPS
            .iter()
            .find(|d| d.all_bundle_identifiers().any(|b| b == host))
            .map(|d| d.display_name.to_string())
            .or_else(|| (kind == jump::Kind::Kitty).then(|| "kitty".to_string())),
        Os::Windows => {
            let stem = normalize_windows_app_name(&host);
            resolve_windows_app(&stem).map(|a| a.display_name.to_string()).or_else(|| (!stem.is_empty()).then_some(stem))
        }
    };
    let mut session_id = match kind {
        jump::Kind::ITerm => get("itermSession"),
        jump::Kind::Ghostty => get("ghosttyTerminal"),
        jump::Kind::WezTerm | jump::Kind::Kaku => get("weztermPane"),
        jump::Kind::Kitty => get("kittyWindow"),
        jump::Kind::Cmux => get("cmuxSurface"),
        _ => None,
    };
    let mut tmux_target = None;
    let mut terminal_tty = if get("tmuxPane").is_some() || get("zellijPane").is_some() { None } else { jump::valid_tty(tty) };
    if let Some(pane) = get("tmuxPane") {
        // the terminal identifiers of a tmux pane's environment belong to the terminal that first started tmux, not to the pane
        session_id = None;
        tmux_target = Some(pane.clone());
        if os == Os::Mac {
            let socket = get("tmuxSocket");
            let live;
            let resolver: Option<&dyn TmuxPaneResolving> = match tmux {
                Some(given) => Some(given),
                None => {
                    live = crate::tmux_pane::TmuxPaneResolver::resolve_tmux_path()
                        .filter(|(_, launcher)| launcher.is_empty())
                        .and_then(|(path, _)| crate::tmux_pane::TmuxPaneResolver::new(Some(&path), socket.as_deref()));
                    live.as_ref().map(|r| r as &dyn TmuxPaneResolving)
                }
            };
            if let Some((r, found)) = resolver.and_then(|r| r.pane_for_pane_id(&pane).map(|p| (r, p))) {
                let session = found.target.split(':').next().map(str::to_string);
                if let Some(host_terminal) = r.host_terminal_app(session.as_deref()) {
                    app = Some(host_terminal);
                }
                terminal_tty = found.tty.clone().filter(|t| !t.is_empty());
                tmux_target = Some(found.target);
            }
        }
    } else if let Some(pane) = get("zellijPane") {
        // Zellij is a multiplexer, not an application: the terminal around it is found when the jump runs
        session_id = Some(match get("zellijSession") {
            Some(session) => format!("{pane}:{session}"),
            None => pane,
        });
        app = Some("zellij".to_string());
    }
    let workspace = cwd.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or("Workspace");
    JumpTarget {
        terminal_app: app.unwrap_or_else(|| "Unknown".to_string()),
        workspace_name: workspace.to_string(),
        pane_title: String::new(),
        working_directory: Some(cwd.to_string()).filter(|c| !c.is_empty()),
        terminal_session_id: session_id,
        terminal_tty,
        tmux_target,
        tmux_socket_path: get("tmuxSocket"),
        warp_pane_uuid: None,
        codex_thread_id: None,
        guessed_ids: Vec::new(),
    }
}

// --------------------------------------------------------------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, VecDeque};
    use std::rc::Rc;

    const CURSOR: &str = "com.todesktop.230313mzl4w4u92";
    const WARP: &str = "dev.warp.Warp-Stable";

    type Opened = Rc<RefCell<Vec<Vec<String>>>>;

    fn service(env: JumpEnv) -> JumpService {
        JumpService::new(Os::Mac, env)
    }

    /// An environment whose `open` action records its arguments.
    fn recording_env() -> (JumpEnv, Opened) {
        let opened: Opened = Rc::new(RefCell::new(Vec::new()));
        let mut env = JumpEnv::inert();
        let sink = opened.clone();
        env.open_action = Box::new(move |arguments| {
            sink.borrow_mut().push(arguments.to_vec());
            Ok(())
        });
        (env, opened)
    }

    fn installed_and_running(env: &mut JumpEnv, bundle: &'static str, app_path: &'static str) {
        env.application_resolver = Box::new(move |id| (id == bundle).then(|| app_path.to_string()));
        env.app_running_checker = Box::new(move |id| id == bundle);
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    struct Spy(Rc<Cell<usize>>);

    impl KeystrokeInjector for Spy {
        fn send_cmd_shift_right_bracket(&self) {
            self.0.set(self.0.get() + 1);
        }
    }

    /// `ReadSequenceBox`: the next value of a fixed sequence, `None` once it is used up.
    fn read_sequence(values: &[&str]) -> Box<dyn Fn() -> Option<String>> {
        let queue: RefCell<VecDeque<String>> = RefCell::new(values.iter().map(|v| v.to_string()).collect());
        Box::new(move || queue.borrow_mut().pop_front())
    }

    fn warp_target(uuid: Option<&str>) -> JumpTarget {
        JumpTarget { working_directory: Some("/Users/u/demo".into()), warp_pane_uuid: uuid.map(str::to_string), ..JumpTarget::new("Warp", "demo", "Claude demo") }
    }

    #[test]
    fn rex_block_match_prefers_client_on_target_session_then_falls_back_to_any_rex_client() {
        let p = |child: Option<i64>, foreground: Option<i64>| RexBlockProcess { child: child.map(|pid| RexProcess { pid }), foreground: foreground.map(|pid| RexProcess { pid }) };
        let mut processes: HashMap<&str, RexBlockProcess> = HashMap::new();
        processes.insert("block:a", p(Some(10), Some(11)));
        processes.insert("block:b", p(Some(20), Some(42)));
        processes.insert("block:c", p(Some(99), None));
        let block_ids = strings(&["block:gone", "block:a", "block:b", "block:c"]);
        let matched = |preferred: &[i64], pids: &[i64]| {
            let preferred: HashSet<i64> = preferred.iter().copied().collect();
            let pids: HashSet<i64> = pids.iter().copied().collect();
            rex_block_match(&preferred, &pids, &block_ids, |id| processes.get(id).cloned())
                .map(|(block, pid)| format!("{block}/{pid}"))
        };

        assert_eq!(matched(&[99], &[42, 99]).as_deref(), Some("block:c/99"));
        assert_eq!(matched(&[], &[42, 99]).as_deref(), Some("block:b/42"));
        assert_eq!(matched(&[7], &[7]), None);
    }

    #[test]
    fn ghostty_jump_script_activates_window_and_retries_focus_until_it_sticks() {
        let target = JumpTarget {
            working_directory: Some("/Users/wangruobing/Personal/open-island".into()),
            terminal_session_id: Some("448D7E28-24FB-46F1-9504-C252F97926C1".into()),
            ..JumpTarget::new("Ghostty", "open-island", "codex ~/p/open-island")
        };

        let script = ghostty_jump_script(&target);

        assert!(script.contains("activate"));
        assert!(script.contains("activate window targetWindow"));
        assert!(script.contains("select tab targetTab"));
        assert!(script.contains("focus targetTerminal"));
        assert!(script.contains("repeat 3 times"));
        assert!(script.contains("delay 0.04"));
        assert!(script.contains("delay 0.08"));
        assert!(script.contains("focused terminal of selected tab of front window"));
        assert!(script.contains("repeat with aWindow in windows"));
        assert!(script.contains("repeat with aTab in tabs of aWindow"));
        assert!(script.contains("repeat with aTerminal in terminals of aTab"));
    }

    #[test]
    fn ghostty_jump_script_falls_back_to_working_directory_and_title() {
        let target = JumpTarget { working_directory: Some("/Users/wangruobing/Personal/open-island".into()), ..JumpTarget::new("Ghostty", "open-island", "codex ~/p/open-island") };

        let script = ghostty_jump_script(&target);

        assert!(script.contains("(working directory of aTerminal as text) is \"/Users/wangruobing/Personal/open-island\""));
        assert!(script.contains("(name of aTerminal as text) contains \"codex ~/p/open-island\""));
        assert!(script.contains("if \"\" is \"\" then"));
    }

    /// Live check against a running Ghostty; like the Swift test it only runs when OPEN_ISLAND_RUN_GHOSTTY_JUMP_INTEGRATION=1.
    #[test]
    fn ghostty_jump_integration_matches_focused_terminal_for_live_surfaces() {
        if std::env::var("OPEN_ISLAND_RUN_GHOSTTY_JUMP_INTEGRATION").as_deref() != Ok("1") {
            return; // Test.cancel: set OPEN_ISLAND_RUN_GHOSTTY_JUMP_INTEGRATION=1 to run live Ghostty jump verification.
        }
        let field_separator = "\u{1f}";
        let record_separator = "\u{1e}";
        let list_script = format!(
            r#"tell application "Ghostty"
    if not (it is running) then return ""
    set outputRecords to {{}}
    repeat with aWindow in windows
        repeat with aTab in tabs of aWindow
            repeat with aTerminal in terminals of aTab
                set end of outputRecords to (id of aTerminal as text) & "{field_separator}" & (working directory of aTerminal as text) & "{field_separator}" & (name of aTerminal as text)
            end repeat
        end repeat
    end repeat
    set previousDelimiters to AppleScript's text item delimiters
    set AppleScript's text item delimiters to "{record_separator}"
    set joinedOutput to outputRecords as text
    set AppleScript's text item delimiters to previousDelimiters
    return joinedOutput
end tell"#
        );
        let output = default_apple_script_runner(&list_script).expect("osascript");
        if output.is_empty() {
            return; // no live Ghostty terminals were found
        }
        let service = JumpService::new(Os::Mac, JumpEnv::production(Os::Mac));
        for record in output.split(record_separator) {
            let fields: Vec<&str> = record.split(field_separator).collect();
            if fields.len() != 3 {
                continue;
            }
            let (id, working_directory, title) = (fields[0], fields[1], fields[2]);
            let mut matched = false;
            let mut last = (String::new(), String::new());
            for _ in 0..2 {
                let workspace = working_directory.rsplit('/').next().unwrap_or("");
                let result = service
                    .jump(&JumpTarget { working_directory: Some(working_directory.into()), terminal_session_id: Some(id.into()), ..JumpTarget::new("Ghostty", workspace, title) })
                    .expect("jump");
                let focused = default_apple_script_runner(
                    "tell application \"Ghostty\"\n    if not (it is running) then return \"\"\n    return id of focused terminal of selected tab of front window as text\nend tell",
                )
                .expect("osascript");
                if result == "Focused the matching Ghostty terminal." && focused == id {
                    matched = true;
                    break;
                }
                last = (result, focused);
                std::thread::sleep(Duration::from_millis(250));
            }
            assert!(matched, "Ghostty jump did not settle on {id}. lastResult={} lastFocusedID={}", last.0, last.1);
        }
    }

    #[test]
    fn ghostty_jump_does_not_open_new_tab_when_precise_target_misses_in_running_app() {
        let (mut env, opened) = recording_env();
        installed_and_running(&mut env, "com.mitchellh.ghostty", "/Applications/Ghostty.app");

        let result = service(env)
            .jump(&JumpTarget {
                working_directory: Some("/Users/wangruobing/Personal/open-island".into()),
                terminal_tty: Some("/dev/ttys002".into()),
                ..JumpTarget::new("Ghostty", "open-island", "Claude open-island")
            })
            .unwrap();

        assert_eq!(result, "Activated Ghostty. Exact pane targeting could not find the live terminal.");
        assert_eq!(*opened.borrow(), vec![strings(&["-b", "com.mitchellh.ghostty"])]);
    }

    #[test]
    fn cursor_jump_activates_running_app_without_workspace_reuse() {
        let (mut env, opened) = recording_env();
        installed_and_running(&mut env, CURSOR, "/Applications/Cursor.app");

        let result = service(env)
            .jump(&JumpTarget { working_directory: Some("/Users/test/open-vibe-island".into()), ..JumpTarget::new("Cursor", "open-vibe-island", "Cursor abc123") })
            .unwrap();

        assert_eq!(result, "Activated Cursor.");
        assert_eq!(*opened.borrow(), vec![strings(&["-b", CURSOR])]);
    }

    #[test]
    fn cursor_jump_falls_back_to_workspace_when_app_not_running() {
        let (mut env, opened) = recording_env();
        env.application_resolver = Box::new(|id| (id == CURSOR).then(|| "/Applications/Cursor.app".to_string()));
        env.process_runner = Box::new(|_, _| true);

        let result = service(env)
            .jump(&JumpTarget { working_directory: Some("/Users/test/open-vibe-island".into()), ..JumpTarget::new("Cursor", "open-vibe-island", "Cursor abc123") })
            .unwrap();

        assert_eq!(result, "Focused the matching Cursor workspace.");
        assert!(opened.borrow().is_empty());
    }

    #[test]
    fn open_code_desktop_jump_activates_desktop_app() {
        let (mut env, opened) = recording_env();
        installed_and_running(&mut env, "ai.opencode.desktop", "/Applications/OpenCode.app");

        let result = service(env)
            .jump(&JumpTarget { working_directory: Some("/Users/test/open-vibe-island".into()), ..JumpTarget::new("OpenCode.app", "open-vibe-island", "OpenCode open-vibe-island") })
            .unwrap();

        assert_eq!(result, "Activated OpenCode.app.");
        assert_eq!(*opened.borrow(), vec![strings(&["-b", "ai.opencode.desktop"])]);
    }

    fn warp_env(opened_sink: Option<Opened>, count: Rc<Cell<usize>>) -> JumpEnv {
        let (mut env, _) = recording_env();
        if let Some(sink) = opened_sink {
            env.open_action = Box::new(move |arguments| {
                sink.borrow_mut().push(arguments.to_vec());
                Ok(())
            });
        }
        installed_and_running(&mut env, WARP, "/Applications/Warp.app");
        env.warp_keystroker = Box::new(Spy(count));
        env.warp_frontmost_checker = Box::new(|| true);
        env
    }

    #[test]
    fn warp_jump_returns_immediately_when_already_on_target_pane() {
        let opened: Opened = Rc::new(RefCell::new(Vec::new()));
        let calls = Rc::new(Cell::new(0));
        let target_uuid = "D1A5DF3027E44FC080FE2656FAF2BA2E";
        let mut env = warp_env(Some(opened.clone()), calls.clone());
        env.warp_focused_pane_reader = Box::new(move || Some(target_uuid.to_string())); // already at target
        env.warp_tab_count_reader = Box::new(|| 3);

        let result = service(env).jump(&warp_target(Some(target_uuid))).unwrap();

        assert_eq!(result, "Focused the matching Warp tab.");
        assert_eq!(calls.get(), 0);
        assert_eq!(*opened.borrow(), vec![strings(&["-b", WARP])]);
    }

    #[test]
    fn warp_jump_cycles_through_tabs_until_target_is_focused() {
        let opened: Opened = Rc::new(RefCell::new(Vec::new()));
        let calls = Rc::new(Cell::new(0));
        let target_uuid = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
        let mut env = warp_env(Some(opened.clone()), calls.clone());
        // Simulate starting on some other tab, then after 2 keystrokes landing on target.
        env.warp_focused_pane_reader = read_sequence(&[
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", // initial
            "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC", // after 1st keystroke
            target_uuid,                        // after 2nd keystroke: match!
        ]);
        env.warp_tab_count_reader = Box::new(|| 4);

        let result = service(env).jump(&warp_target(Some(target_uuid))).unwrap();

        assert_eq!(result, "Focused the matching Warp tab.");
        assert_eq!(calls.get(), 2);
        assert_eq!(*opened.borrow(), vec![strings(&["-b", WARP])]);
    }

    #[test]
    fn warp_jump_caps_out_after_tab_count_plus_two_and_returns_best_effort_message() {
        let calls = Rc::new(Cell::new(0));
        let mut env = warp_env(None, calls.clone());
        env.warp_focused_pane_reader = Box::new(|| Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string())); // never matches
        env.warp_tab_count_reader = Box::new(|| 3);

        let result = service(env).jump(&warp_target(Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"))).unwrap();

        assert_eq!(result, "Activated Warp but could not confirm precision focus.");
        assert_eq!(calls.get(), 5); // tabCount (3) + 2
    }

    #[test]
    fn warp_jump_with_nil_warp_pane_uuid_falls_back_to_app_activation() {
        let opened: Opened = Rc::new(RefCell::new(Vec::new()));
        let calls = Rc::new(Cell::new(0));
        let mut env = warp_env(Some(opened.clone()), calls.clone());
        env.warp_focused_pane_reader = Box::new(|| panic!("SHOULD-NOT-BE-READ"));
        env.warp_tab_count_reader = Box::new(|| 3);

        let result = service(env).jump(&warp_target(None)).unwrap();

        assert_eq!(result, "Activated Warp. No precise pane mapping available.");
        assert_eq!(calls.get(), 0);
        assert_eq!(*opened.borrow(), vec![strings(&["-b", WARP])]);
    }

    #[test]
    fn unknown_terminal_app_falls_back_to_finder_instead_of_first_installed_terminal() {
        let (mut env, opened) = recording_env();
        // Pretend iTerm is installed. Without the "unknown" guard in resolve_terminal_app, the silent "first installed known app"
        // fallback would return iTerm's descriptor and the cwd would end up being opened via `open -b com.googlecode.iterm2 /path`.
        env.application_resolver = Box::new(|id| (id == "com.googlecode.iterm2").then(|| "/Applications/iTerm.app".to_string()));
        // "/tmp" is a real folder on the Mac the Swift test runs on; the file system seam says so here.
        env.path_exists = Box::new(|p| p == "/tmp");

        let result = service(env).jump(&JumpTarget { working_directory: Some("/tmp".into()), ..JumpTarget::new("Unknown", "my-project", "") }).unwrap();

        assert_eq!(*opened.borrow(), vec![strings(&["/tmp"])]);
        assert!(result.contains("Finder"), "Expected Finder fallback, got: {result}");
    }

    #[test]
    fn unrecognized_host_app_is_activated_by_name() {
        let (mut env, opened) = recording_env();
        env.application_resolver = Box::new(|_| Some("/Applications/iTerm.app".to_string()));
        env.app_running_checker = Box::new(|_| true);

        let result = service(env).jump(&JumpTarget { working_directory: Some("/tmp".into()), ..JumpTarget::new("Superset", "my-project", "") }).unwrap();

        assert_eq!(*opened.borrow(), vec![strings(&["-a", "Superset"])]);
        assert_eq!(result, "Activated Superset.");
    }

    #[test]
    fn trae_jump_activates_running_trae_cn_app() {
        let (mut env, opened) = recording_env();
        installed_and_running(&mut env, "cn.trae.app", "/Applications/Trae CN.app");

        let result = service(env)
            .jump(&JumpTarget { working_directory: Some("/Users/test/open-vibe-island".into()), ..JumpTarget::new("Trae", "open-vibe-island", "Trae abc123") })
            .unwrap();

        assert_eq!(result, "Activated Trae.");
        assert_eq!(*opened.borrow(), vec![strings(&["-b", "cn.trae.app"])]);
    }

    #[test]
    fn trae_cn_jump_prefers_cn_bundle_when_both_trae_variants_exist() {
        let (mut env, opened) = recording_env();
        env.application_resolver = Box::new(|id| match id {
            "com.trae.app" => Some("/Applications/Trae.app".to_string()),
            "cn.trae.app" => Some("/Applications/Trae CN.app".to_string()),
            _ => None,
        });
        env.app_running_checker = Box::new(|id| id == "com.trae.app");

        let result = service(env).jump(&JumpTarget::new("Trae CN", "open-vibe-island", "Trae abc123")).unwrap();

        assert_eq!(result, "Activated Trae. Exact pane targeting is still best-effort.");
        assert_eq!(*opened.borrow(), vec![strings(&["-b", "cn.trae.app"])]);
    }

    #[test]
    fn codex_app_jump_activates_codex_desktop_app() {
        let (mut env, opened) = recording_env();
        installed_and_running(&mut env, "com.openai.codex", "/Applications/Codex.app");

        let result = service(env)
            .jump(&JumpTarget { working_directory: Some("/Users/test/my-project".into()), ..JumpTarget::new("Codex.app", "my-project", "") })
            .unwrap();

        assert_eq!(result, "Activated Codex.app.");
        assert_eq!(*opened.borrow(), vec![strings(&["-b", "com.openai.codex"])]);
    }

    #[test]
    fn codex_app_jump_opens_specific_thread_when_thread_id_provided() {
        let (mut env, opened) = recording_env();
        installed_and_running(&mut env, "com.openai.codex", "/Applications/Codex.app");

        let thread_id = "019d9a98-d3ab-7060-95b2-0a435912da57";
        let result = service(env)
            .jump(&JumpTarget {
                working_directory: Some("/Users/test/my-project".into()),
                codex_thread_id: Some(thread_id.into()),
                ..JumpTarget::new("Codex.app", "my-project", "")
            })
            .unwrap();

        assert_eq!(result, "Focused the Codex.app conversation.");
        assert_eq!(*opened.borrow(), vec![vec![format!("codex://threads/{thread_id}")]]);
    }

    #[test]
    fn trae_cn_jump_falls_back_to_workspace_via_trae_cli() {
        let (mut env, opened) = recording_env();
        let invocations: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        env.application_resolver = Box::new(|id| (id == "cn.trae.app").then(|| "/Applications/Trae CN.app".to_string()));
        let sink = invocations.clone();
        env.process_runner = Box::new(move |executable, arguments| {
            sink.borrow_mut().push((executable.to_string(), arguments.to_vec()));
            true
        });

        let result = service(env)
            .jump(&JumpTarget { working_directory: Some("/Users/test/open-vibe-island".into()), ..JumpTarget::new("Trae CN", "open-vibe-island", "Trae abc123") })
            .unwrap();

        assert_eq!(result, "Focused the matching Trae workspace.");
        assert!(opened.borrow().is_empty());
        assert_eq!(invocations.borrow().len(), 1);
        assert_eq!(invocations.borrow()[0].0, "trae");
        assert_eq!(invocations.borrow()[0].1, strings(&["-r", "/Users/test/open-vibe-island"]));
    }

    // KeystrokeInjectorTests.swift

    #[test]
    fn default_injector_posts_cmd_shift_right_bracket_without_crashing() {
        // The tab advance cannot be observed in a unit test; constructing and running it must not crash.
        DefaultKeystrokeInjector.send_cmd_shift_right_bracket();
    }

    #[test]
    fn spy_keystroker_records_calls() {
        let calls = Rc::new(Cell::new(0));
        let spy = Spy(calls.clone());
        spy.send_cmd_shift_right_bracket();
        spy.send_cmd_shift_right_bracket();
        assert_eq!(calls.get(), 2);
    }

    // Beyond the Swift tests: the multiplexer, WezTerm and Windows paths this port adds the same seams for.

    fn tool_log(env: &mut JumpEnv, answer: impl Fn(&Cmd) -> Option<String> + 'static) -> Rc<RefCell<Vec<Cmd>>> {
        let log: Rc<RefCell<Vec<Cmd>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = log.clone();
        env.tool_runner = Box::new(move |cmd| {
            sink.borrow_mut().push(cmd.clone());
            answer(cmd)
        });
        log
    }

    #[test]
    fn tmux_jump_switches_client_selects_window_and_pane_then_activates_the_host() {
        let (mut env, opened) = recording_env();
        installed_and_running(&mut env, "com.googlecode.iterm2", "/Applications/iTerm.app");
        let log = tool_log(&mut env, |cmd| if cmd.args.iter().any(|a| a == "list-clients") { Some("/dev/ttys004\tother".to_string()) } else { Some(String::new()) });

        let result = service(env)
            .jump(&JumpTarget { tmux_target: Some("work:3.1".into()), tmux_socket_path: Some("/tmp/tmux-1/default".into()), ..JumpTarget::new("iTerm", "p", "") })
            .unwrap();

        // iTerm's own script answers "" here (no live iTerm), so the host is only activated
        assert_eq!(result, "Focused the matching tmux pane and activated iTerm.");
        assert_eq!(*opened.borrow(), vec![strings(&["-b", "com.googlecode.iterm2"])]);
        let args: Vec<Vec<String>> = log.borrow().iter().map(|c| c.args.clone()).collect();
        assert_eq!(args[1], strings(&["-S", "/tmp/tmux-1/default", "switch-client", "-c", "/dev/ttys004", "-t", "work"]));
        assert_eq!(args[2], strings(&["-S", "/tmp/tmux-1/default", "select-window", "-t", "work:3"]));
        assert_eq!(args[3], strings(&["-S", "/tmp/tmux-1/default", "select-pane", "-t", "work:3.1"]));
    }

    #[test]
    fn tmux_jump_does_not_switch_a_client_that_already_shows_the_session() {
        let (mut env, _) = recording_env();
        let log = tool_log(&mut env, |cmd| if cmd.args.iter().any(|a| a == "list-clients") { Some("/dev/ttys004\twork".to_string()) } else { Some(String::new()) });

        let result = service(env).jump(&JumpTarget { tmux_target: Some("work:3.1".into()), ..JumpTarget::new("Unknown", "p", "") }).unwrap();

        assert_eq!(result, "Focused the matching tmux pane.");
        assert!(!log.borrow().iter().any(|c| c.args.iter().any(|a| a == "switch-client")));
    }

    #[test]
    fn tmux_jump_resolves_the_pane_id_a_hook_reported_before_selecting_it() {
        let (mut env, _) = recording_env();
        let log = tool_log(&mut env, |cmd| Some(if cmd.args.iter().any(|a| a == "display-message") { "work:3.1\n".to_string() } else { String::new() }));

        let result = service(env).jump(&JumpTarget { tmux_target: Some("%12".into()), ..JumpTarget::new("Unknown", "p", "") }).unwrap();

        assert_eq!(result, "Focused the matching tmux pane.");
        let args: Vec<Vec<String>> = log.borrow().iter().map(|c| c.args.clone()).collect();
        assert_eq!(args[0], strings(&["display-message", "-p", "-t", "%12", "#{session_name}:#{window_index}.#{pane_index}"]));
        assert!(args.iter().any(|a| *a == strings(&["select-window", "-t", "work:3"])));
        assert!(args.iter().any(|a| *a == strings(&["select-pane", "-t", "work:3.1"])));
    }

    #[test]
    fn tmux_jump_to_a_pane_tmux_no_longer_knows_does_nothing() {
        let (mut env, _) = recording_env();
        let log = tool_log(&mut env, |_| None);

        let result = service(env).jump(&JumpTarget { tmux_target: Some("%99".into()), ..JumpTarget::new("Unknown", "p", "") });

        assert!(result.is_err());
        assert_eq!(log.borrow().len(), 1, "only the lookup of the pane ran");
    }

    #[test]
    fn kitty_jump_focuses_the_window_over_its_socket_then_activates_the_app() {
        let (mut env, opened) = recording_env();
        env.term_env.insert("kittyListen".into(), "unix:/tmp/kitty-77".into());
        let log = tool_log(&mut env, |_| Some(String::new()));

        let result = service(env).jump(&JumpTarget { terminal_session_id: Some("9".into()), ..JumpTarget::new("kitty", "p", "") }).unwrap();

        assert_eq!(result, "Focused the matching kitty window.");
        assert_eq!(log.borrow()[0].tool, Tool::Kitten);
        assert_eq!(log.borrow()[0].args, strings(&["@", "--to", "unix:/tmp/kitty-77", "focus-window", "--match", "id:9"]));
        assert_eq!(*opened.borrow(), vec![strings(&["-b", "net.kovidgoyal.kitty"])]);
    }

    struct StubTmux;

    impl TmuxPaneResolving for StubTmux {
        fn pane_for_tty(&self, _tty: &str) -> Option<crate::tmux_pane::TmuxPane> {
            None
        }
        fn pane_for_pane_id(&self, pane_id: &str) -> Option<crate::tmux_pane::TmuxPane> {
            (pane_id == "%7").then(|| crate::tmux_pane::TmuxPane::new("work:2.0", Some("/dev/ttys020")))
        }
        fn host_terminal_app(&self, session: Option<&str>) -> Option<String> {
            (session == Some("work")).then(|| "VS Code".to_string())
        }
        fn socket_path(&self) -> Option<String> {
            None
        }
    }

    fn term_env(pairs: &[(&str, &str)]) -> TermEnv {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn the_target_of_an_unplaced_session_names_its_terminal_and_the_place_in_it() {
        let ghostty = target_from_env(Os::Mac, &term_env(&[("ghosttyTerminal", "T-1")]), "/Users/u/proj", "ttys003", "com.mitchellh.ghostty", None);
        assert_eq!((ghostty.terminal_app.as_str(), ghostty.workspace_name.as_str()), ("Ghostty", "proj"));
        assert_eq!((ghostty.terminal_session_id.as_deref(), ghostty.terminal_tty.as_deref(), ghostty.working_directory.as_deref()), (Some("T-1"), Some("/dev/ttys003"), Some("/Users/u/proj")));

        let iterm = target_from_env(Os::Mac, &term_env(&[("program", "iTerm.app"), ("itermSession", "AB-12")]), "/w", "", "", None);
        assert_eq!((iterm.terminal_app.as_str(), iterm.terminal_session_id.as_deref()), ("iTerm", Some("AB-12")));

        let kitty = target_from_env(Os::Mac, &term_env(&[("kittyWindow", "4")]), "/w", "", "", None);
        assert_eq!((kitty.terminal_app.as_str(), kitty.terminal_session_id.as_deref()), ("kitty", Some("4")));

        let nothing = target_from_env(Os::Mac, &TermEnv::new(), "/w", "", "", None);
        assert_eq!(nothing.terminal_app, "Unknown");
    }

    #[test]
    fn a_tmux_pane_overrides_the_terminal_environment_that_leaked_into_it() {
        let env = term_env(&[("program", "iTerm.app"), ("itermSession", "LEAKED"), ("tmuxPane", "%7")]);
        let target = target_from_env(Os::Mac, &env, "/w/app", "ttys001", "", Some(&StubTmux));
        assert_eq!(target.terminal_app, "VS Code");
        assert_eq!(target.tmux_target.as_deref(), Some("work:2.0"));
        assert_eq!(target.terminal_tty.as_deref(), Some("/dev/ttys020"));
        assert_eq!(target.terminal_session_id, None);

        // a pane tmux does not know keeps its id, for the jump to resolve
        let unknown = target_from_env(Os::Mac, &term_env(&[("tmuxPane", "%8"), ("tmuxSocket", "/tmp/tmux-1/default")]), "/w/app", "ttys001", "", Some(&StubTmux));
        assert_eq!((unknown.tmux_target.as_deref(), unknown.tmux_socket_path.as_deref(), unknown.terminal_tty.as_deref()), (Some("%8"), Some("/tmp/tmux-1/default"), None));
    }

    #[test]
    fn a_zellij_pane_is_named_by_pane_and_session() {
        let target = target_from_env(Os::Mac, &term_env(&[("zellijPane", "7"), ("zellijSession", "calm-fox")]), "/w", "ttys001", "com.apple.Terminal", None);
        assert_eq!((target.terminal_app.as_str(), target.terminal_session_id.as_deref(), target.terminal_tty.as_deref()), ("zellij", Some("7:calm-fox"), None));
    }

    #[test]
    fn windows_hosts_are_named_by_their_executable() {
        let terminal = target_from_env(Os::Windows, &term_env(&[("wtSession", "0b1f2a3c-1111")]), "C:\\work\\app", "", "", None);
        assert_eq!((terminal.terminal_app.as_str(), terminal.workspace_name.as_str()), ("Windows Terminal", "app"));
        let editor = target_from_env(Os::Windows, &TermEnv::new(), "C:\\work\\app", "", "code", None);
        assert_eq!(editor.terminal_app, "VS Code");
        let wsl = target_from_env(Os::Windows, &term_env(&[("wslDistro", "Ubuntu"), ("tmuxPane", "%3")]), "/home/u/app", "", "", None);
        assert_eq!((wsl.tmux_target.as_deref(), wsl.terminal_app.as_str()), (Some("%3"), "Unknown"));
    }

    #[test]
    fn zellij_jump_goes_to_the_tab_of_the_pane_and_activates_the_running_terminal() {
        let (mut env, opened) = recording_env();
        env.app_running_checker = Box::new(|id| id == "com.mitchellh.ghostty");
        let log = tool_log(&mut env, |cmd| {
            if cmd.args.iter().any(|a| a == "list-panes") {
                Some(r#"[{"id":3,"tab_position":1},{"id":7,"tab_position":2}]"#.to_string())
            } else {
                Some(String::new())
            }
        });

        let result = service(env).jump(&JumpTarget { terminal_session_id: Some("7:work".into()), ..JumpTarget::new("zellij", "p", "") }).unwrap();

        assert_eq!(result, "Focused the matching Zellij pane.");
        assert_eq!(log.borrow()[1].args, strings(&["--session", "work", "action", "go-to-tab", "3"]));
        assert_eq!(*opened.borrow(), vec![strings(&["-b", "com.mitchellh.ghostty"])]);
    }

    #[test]
    fn wezterm_jump_activates_the_pane_with_the_matching_id_then_the_app() {
        let (mut env, opened) = recording_env();
        installed_and_running(&mut env, "com.github.wez.wezterm", "/Applications/WezTerm.app");
        let log = tool_log(&mut env, |cmd| {
            if cmd.args.iter().any(|a| a == "list") {
                Some(r#"[{"window_id":0,"tab_id":0,"pane_id":4,"title":"x","cwd":"file:///Users/u/demo","tty_name":"/dev/ttys001","is_active":true}]"#.to_string())
            } else {
                Some(String::new())
            }
        });

        let result = service(env)
            .jump(&JumpTarget { terminal_session_id: Some("4".into()), working_directory: Some("/Users/u/demo".into()), ..JumpTarget::new("WezTerm", "demo", "") })
            .unwrap();

        assert_eq!(result, "Focused the matching WezTerm pane.");
        assert_eq!(log.borrow()[1].args, strings(&["cli", "activate-pane", "--pane-id", "4"]));
        assert_eq!(*opened.borrow(), vec![strings(&["-b", "com.github.wez.wezterm"])]);
    }

    #[test]
    fn wezterm_cwd_matching_decodes_file_urls_and_folds_dots() {
        assert_eq!(wezterm_family_normalize_cwd("file://host/Users/u/my%20proj"), "/Users/u/my proj");
        assert_eq!(path_key(Os::Mac, "/Users/u/./a/../demo/"), "/Users/u/demo");
        assert_eq!(path_key(Os::Windows, &wezterm_family_normalize_cwd("file:///C:/Users/U/Demo")), "c:/users/u/demo");
        assert_eq!(path_key(Os::Windows, "C:\\Users\\u\\demo\\"), "c:/users/u/demo");
    }

    #[test]
    fn cmux_jump_focuses_the_surface_then_activates_cmux() {
        let (mut env, opened) = recording_env();
        installed_and_running(&mut env, "com.cmuxterm.app", "/Applications/cmux.app");
        let focused: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = focused.clone();
        env.cmux_focuser = Box::new(move |surface| {
            sink.borrow_mut().push(surface.to_string());
            true
        });

        let result = service(env).jump(&JumpTarget { terminal_session_id: Some("surf-1".into()), ..JumpTarget::new("cmux", "p", "") }).unwrap();

        assert_eq!(result, "Focused the matching cmux terminal.");
        assert_eq!(*focused.borrow(), vec!["surf-1".to_string()]);
        assert_eq!(*opened.borrow(), vec![strings(&["-b", "com.cmuxterm.app"])]);
    }

    #[test]
    fn jetbrains_jump_opens_the_project_through_its_launcher() {
        let (mut env, opened) = recording_env();
        let invocations: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        env.application_resolver = Box::new(|id| (id == "com.jetbrains.rustrover").then(|| "/Applications/RustRover.app".to_string()));
        let sink = invocations.clone();
        env.process_runner = Box::new(move |executable, arguments| {
            sink.borrow_mut().push((executable.to_string(), arguments.to_vec()));
            true
        });

        let result = service(env).jump(&JumpTarget { working_directory: Some("/Users/u/proj".into()), ..JumpTarget::new("RustRover", "proj", "") }).unwrap();

        assert_eq!(result, "Focused the matching RustRover project.");
        assert!(opened.borrow().is_empty());
        assert_eq!(invocations.borrow()[0], ("rustrover".to_string(), strings(&["/Users/u/proj"])));
    }

    /// A window system with a fixed set of windows: (id, stem, title).
    struct FakeWindows {
        windows: Vec<(WindowId, &'static str, &'static str)>,
        host: WindowId,
        focused: Rc<RefCell<Vec<WindowId>>>,
        urls: Rc<RefCell<Vec<String>>>,
        running: Vec<&'static str>,
        host_open_ok: bool,
    }

    impl FakeWindows {
        fn new(windows: Vec<(WindowId, &'static str, &'static str)>, host: WindowId) -> (FakeWindows, Rc<RefCell<Vec<WindowId>>>) {
            let focused = Rc::new(RefCell::new(Vec::new()));
            (FakeWindows { windows, host, focused: focused.clone(), urls: Rc::new(RefCell::new(Vec::new())), running: Vec::new(), host_open_ok: false }, focused)
        }
    }

    impl WinOps for FakeWindows {
        fn host_window(&self) -> WindowId {
            self.host
        }
        fn window_stem(&self, window: WindowId) -> Option<String> {
            self.windows.iter().find(|w| w.0 == window).map(|w| w.1.to_string())
        }
        fn find_window(&self, stem: &str, title_contains: Option<&str>) -> WindowId {
            self.windows
                .iter()
                .find(|w| w.1 == stem && title_contains.is_none_or(|t| w.2.to_lowercase().contains(&t.to_lowercase())))
                .map_or(NO_WINDOW, |w| w.0)
        }
        fn focus_window(&self, window: WindowId) -> bool {
            self.focused.borrow_mut().push(window);
            true
        }
        fn process_running(&self, stem: &str) -> bool {
            self.running.contains(&stem)
        }
        fn open_folder_with_host(&self, _folder: &str) -> bool {
            self.host_open_ok
        }
        fn open_url(&self, url: &str) -> bool {
            self.urls.borrow_mut().push(url.to_string());
            true
        }
    }

    fn windows_service(env: JumpEnv) -> JumpService {
        JumpService::new(Os::Windows, env)
    }

    #[test]
    fn windows_terminal_jump_raises_the_host_window_of_the_agent() {
        let mut env = JumpEnv::inert();
        let (windows, focused) = FakeWindows::new(vec![(10, "windowsterminal", "pwsh"), (11, "windowsterminal", "claude")], 11);
        env.windows = Box::new(windows);

        let result = windows_service(env).jump(&JumpTarget::new("Windows Terminal", "demo", "claude")).unwrap();

        assert_eq!(result, "Activated Windows Terminal. Exact pane targeting is still best-effort.");
        assert_eq!(*focused.borrow(), vec![11]);
    }

    #[test]
    fn windows_terminal_jump_without_host_window_picks_the_window_titled_like_the_session() {
        let mut env = JumpEnv::inert();
        let (windows, focused) = FakeWindows::new(vec![(10, "windowsterminal", "pwsh"), (11, "windowsterminal", "Claude demo")], NO_WINDOW);
        env.windows = Box::new(windows);

        windows_service(env).jump(&JumpTarget::new("windowsterminal", "demo", "Claude demo")).unwrap();

        assert_eq!(*focused.borrow(), vec![11]);
    }

    #[test]
    fn windows_tmux_in_wsl_selects_the_pane_through_wsl_then_raises_windows_terminal() {
        let mut env = JumpEnv::inert();
        env.term_env.insert("wslDistro".to_string(), "Ubuntu".to_string());
        let log = tool_log(&mut env, |_| Some(String::new()));
        let (windows, focused) = FakeWindows::new(vec![(7, "windowsterminal", "Ubuntu")], NO_WINDOW);
        env.windows = Box::new(windows);

        let result = windows_service(env).jump(&JumpTarget { tmux_target: Some("work:1.0".into()), ..JumpTarget::new("Unknown", "p", "") }).unwrap();

        assert_eq!(result, "Focused the matching tmux pane and activated Windows Terminal.");
        assert_eq!(log.borrow()[0].tool, Tool::Wsl);
        assert_eq!(log.borrow()[0].args, strings(&["-d", "Ubuntu", "--exec", "tmux", "list-clients", "-F", "#{client_tty}\t#{client_session}"]));
        assert_eq!(*focused.borrow(), vec![7]);
    }

    #[test]
    fn windows_editor_jump_opens_the_folder_through_its_command_line() {
        let mut env = JumpEnv::inert();
        let invocations: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = invocations.clone();
        env.process_runner = Box::new(move |executable, arguments| {
            sink.borrow_mut().push((executable.to_string(), arguments.to_vec()));
            true
        });
        env.path_exists = Box::new(|_| true);

        let result = windows_service(env).jump(&JumpTarget { working_directory: Some("C:\\work\\demo".into()), ..JumpTarget::new("Cursor", "demo", "") }).unwrap();

        assert_eq!(result, "Focused the matching Cursor workspace.");
        assert_eq!(invocations.borrow()[0], ("cursor".to_string(), strings(&["-r", "C:\\work\\demo"])));
    }

    #[test]
    fn windows_codex_jump_opens_the_thread_url() {
        let mut env = JumpEnv::inert();
        let (windows, _) = FakeWindows::new(vec![], NO_WINDOW);
        let urls = windows.urls.clone();
        env.windows = Box::new(windows);

        let result = windows_service(env).jump(&JumpTarget { codex_thread_id: Some("t-1".into()), ..JumpTarget::new("Codex.app", "p", "") }).unwrap();

        assert_eq!(result, "Focused the Codex.app conversation.");
        assert_eq!(*urls.borrow(), vec!["codex://threads/t-1".to_string()]);
    }

    #[test]
    fn windows_jump_with_nothing_specific_is_an_error_so_the_caller_falls_back() {
        let mut env = JumpEnv::inert();
        let (windows, focused) = FakeWindows::new(vec![], NO_WINDOW);
        env.windows = Box::new(windows);

        let result = windows_service(env).jump(&JumpTarget::new("Unknown", "p", ""));

        assert_eq!(result, Err(JumpError::UnsupportedTerminal("Unknown".to_string())));
        assert!(focused.borrow().is_empty());
    }

    #[test]
    fn windows_unrecognized_host_is_raised_by_its_host_window() {
        let mut env = JumpEnv::inert();
        let (windows, focused) = FakeWindows::new(vec![(5, "superset", "Superset")], 5);
        env.windows = Box::new(windows);

        let result = windows_service(env).jump(&JumpTarget::new("Superset", "p", "")).unwrap();

        assert_eq!(result, "Activated Superset.");
        assert_eq!(*focused.borrow(), vec![5]);
    }
}
