//! Vibe Play desktop app: the tray application (no arguments or `--widget`: tray icon, floating widget, settings) and the companion
//! window that shows Instagram, YouTube or X while a coding agent works. One executable, same command line as the C# build (see `cli`).

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(target_os = "macos", windows))]
mod approval_keys;
#[cfg(any(target_os = "macos", windows))]
mod admin;
#[cfg(any(target_os = "macos", windows, test))]
mod agent_hooks;
#[cfg(any(target_os = "macos", windows))]
mod account_sync;
#[cfg(any(target_os = "macos", windows))]
mod account_ui;
#[cfg(any(target_os = "macos", windows, test))]
mod codex_install;
mod cli;
mod companion;
#[cfg(any(target_os = "macos", windows))]
mod harness;
#[cfg(any(target_os = "macos", windows))]
mod hook_health;
mod logging;
#[cfg(any(target_os = "macos", windows))]
mod remote_admin;
#[cfg(any(target_os = "macos", windows, test))]
mod remote_setup;
#[cfg(any(target_os = "macos", windows))]
mod logins;
#[cfg(any(target_os = "macos", windows, test))]
mod logo;
#[cfg(any(target_os = "macos", windows, test))]
mod island;
#[cfg(any(windows, test))]
mod ide_approve;
#[cfg(any(target_os = "macos", windows, test))]
mod island_adapter;
#[cfg(any(target_os = "macos", windows, test))]
mod jump;
#[cfg(any(target_os = "macos", windows, test))]
mod jump_resolver;
#[cfg(any(target_os = "macos", windows, test))]
mod jump_service;
#[cfg(any(target_os = "macos", windows, test))]
mod text_send;
#[cfg(any(target_os = "macos", windows, test))]
mod tmux_pane;
#[cfg(any(target_os = "macos", windows, test))]
mod sound;
#[cfg(any(target_os = "macos", windows, test))]
mod terminal_probe;
#[cfg(any(target_os = "macos", windows, test))]
mod foreground_probe;
#[cfg(any(target_os = "macos", test))]
mod mac;
#[cfg(any(target_os = "macos", windows, test))]
mod pages;
mod platform;
#[cfg(any(target_os = "macos", windows, test))]
mod placement;
#[cfg(any(target_os = "macos", windows, test))]
mod process_discovery;
#[cfg(any(target_os = "macos", windows, test))]
mod process_monitor;
#[cfg(any(target_os = "macos", windows, test))]
mod bridge_guard;
mod profile;
mod single_instance;
mod sites;
#[cfg(any(target_os = "macos", windows, test))]
mod claude_oauth;
#[cfg(any(target_os = "macos", windows, test))]
mod usage;
#[cfg(any(target_os = "macos", windows, test))]
mod warp_sqlite;
#[cfg(any(target_os = "macos", windows))]
mod updater;
#[cfg(windows)]
mod win;
// The older floating widget UI: still the `--dock` side store; the tray app replaced it on Windows and macOS
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
mod widget;

use waitplay_core::signals::{self, LaunchSignal};
use waitplay_core::{now_ms, state, BridgeClient};

fn main() {
    let args = cli::parse(std::env::args().skip(1));

    // helper processes of the tray app: they open the browser profile the way the entertainment window does, answer and exit
    #[cfg(any(target_os = "macos", windows))]
    if args.check_logins || args.logout.is_some() {
        logins::run_helper(args.logout);
        return;
    }

    // The window that was in front when we started: for a hook launch, that is the terminal the prompt was typed in
    let mut initial_fg = platform::foreground_window();
    if platform::window_pid(initial_fg) == platform::current_pid() {
        initial_fg = platform::NO_WINDOW;
    }

    if let Some(side) = &args.dock {
        widget::save_dock(side);
        return;
    }

    // The account gate covers the command line too: while signed out, `--toggle` cannot switch automation on
    if args.toggle && profile::signed_out() {
        println!("Vibe Play enabled: False (sign in to Vibe Play first)");
        return;
    }

    if args.toggle {
        platform::attach_parent_console();
        let enabled = state::toggle();
        BridgeClient::new().post_state(enabled);
        println!("Vibe Play enabled: {}", if enabled { "True" } else { "False" });
        return;
    }

    // macOS and Windows: no arguments (or --widget) starts the tray application, whatever the automation switch says
    #[cfg(any(target_os = "macos", windows))]
    if args.widget || (args.session.is_empty() && !args.force_open) {
        #[cfg(target_os = "macos")]
        let result = mac::app::run();
        #[cfg(windows)]
        let result = win::app::run();
        if let Err(e) = result {
            eprintln!("waitplay: {}", e);
            std::process::exit(1);
        }
        return;
    }

    // ...and no entertainment window opens (`--open`, `--game`, agent launches) until somebody signs in
    if profile::signed_out() {
        eprintln!("waitplay: sign in to Vibe Play first");
        return;
    }

    // ...nor, on a Mac, while the license does not allow this build (trial over, not activated, revoked, update period ended). This is
    // the license gate; the menu-bar app keeps running and its Account window is where to buy or activate
    #[cfg(target_os = "macos")]
    if account_ui::entertainment_locked() {
        eprintln!("waitplay: trial ended or no license for this Mac: open Vibe Play > Account to purchase or activate");
        return;
    }

    let enabled = state::is_enabled();
    if args.force_open && !enabled {
        state::set_enabled(true);
        BridgeClient::new().post_state(true);
    }
    // Vibe Play is OFF and nobody asked for a window explicitly: stay silent
    if !args.force_open && !args.widget && !enabled {
        return;
    }

    // A watcher (Codex, OMP, OpenCode, Cline) is a child of the Vibe Play app, so walking its ancestry ends at the widget's own
    // window. That is never the agent's window: drop it and fall back to the agent's process, then to whatever was in front.
    let own_window = |h: platform::WindowId| h != platform::NO_WINDOW && platform::is_waitplay_window(h);
    let mut parent_hwnd = args.parent_hwnd;
    if parent_hwnd == platform::NO_WINDOW && args.parent_pid > 0 {
        parent_hwnd = platform::find_top_window_for_pid(args.parent_pid);
    }
    if own_window(parent_hwnd) {
        parent_hwnd = platform::NO_WINDOW;
    }
    if parent_hwnd == platform::NO_WINDOW {
        parent_hwnd = platform::find_window_for_agent(&args.session);
    }
    if parent_hwnd == platform::NO_WINDOW && !own_window(initial_fg) {
        parent_hwnd = initial_fg;
    }

    // No arguments at all: the widget
    let widget = args.widget || (args.session.is_empty() && !args.force_open);
    if widget {
        if let Err(e) = widget::run() {
            eprintln!("waitplay: widget failed: {}", e);
            std::process::exit(1);
        }
        return;
    }

    if signals::is_prompt_dismissed(&args.session) {
        return;
    }

    // The identity of the companion (single-instance lock, signal files) is fixed; the page it opens on is the user's choice
    let site = args.site.unwrap_or_else(sites::default_site);
    let start = args.site.unwrap_or_else(sites::preferred_site);
    let Some(guard) = single_instance::acquire(&single_instance::name_for_site(site.key)) else {
        // A companion for this site is already running: hand it the launch and leave
        if !state::is_enabled() {
            return;
        }
        LaunchSignal { session_id: args.session, terminal: args.terminal, ts: now_ms(), hwnd: parent_hwnd as i64 }.write(site.key);
        return;
    };

    let opts = companion::Options {
        site,
        start,
        session: args.session,
        terminal: args.terminal,
        parent_hwnd,
    };
    if let Err(e) = companion::run(opts, guard) {
        eprintln!("waitplay: companion failed: {}", e);
        std::process::exit(1);
    }
}
