//! The Vibe Play menu-bar application (macOS): one process that owns the tray icon and its menu, the floating widget, the settings
//! window, the global shortcuts and the helpers (bridge, agent watchers). Entertainment windows stay in their own companion
//! processes (`companion`), started by the agent hooks or by "Open Now".
//!
//! Threads: everything AppKit runs on the main thread (this event loop). One ticker thread wakes the loop once per second; bridge
//! polls run on short-lived worker threads and report back through the event loop proxy, so the UI thread never waits on I/O.

use super::menu_model::{self, Entry};
use super::status::{self, SessionsView, Status};
use super::{icons, integrations, login_item, permissions};
use crate::account_sync;
use crate::account_ui::{AccountUi, Notify};
use crate::logins;
use crate::placement::{self, Screen};
use waitplay_core::island_geometry::{Profile, Size};
use crate::approval_keys;
use crate::pages;
use crate::island_adapter;
use waitplay_core::i18n::{self, Lang};
use crate::bridge_guard;
use crate::{platform, wp_error, wp_info, wp_warn};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS, EventLoopWindowTargetExtMacOS, WindowBuilderExtMacOS, WindowExtMacOS};
use tao::window::{Theme, Window, WindowBuilder, WindowId};
use tray_icon::menu::{CheckMenuItem, ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use waitplay_core::settings::{Appearance, Settings, WidgetPosition};
use waitplay_core::{companion_state, now_ms, paths, process, signals, state, BridgeClient};
use waitplay_core::insights;

use crate::island::{self, Act};
use crate::sound;
use crate::usage;
use crate::hook_health;
use crate::updater;
use crate::admin::{self, Admin};
use waitplay_core::update::Fetched;
use wry::{WebView, WebViewBuilder};

const WEBSITE: &str = "https://github.com/ap5911443-jpg/waitplay-website";
const SUPPORT: &str = "https://github.com/ap5911443-jpg/waitplay-website/issues";
const SETTINGS_HTML: &str = include_str!("../../assets/settings.html");
const WIDGET_HTML: &str = include_str!("../../assets/mac_widget.html");
/// How often (in 50 ms pointer wake-ups) a widget that follows the pointer or the window in front looks at where that is.
const FOLLOW_POLL_EVERY: u32 = 6;
/// The companion character, spliced into the page at its marker.
const MASCOT_JS: &str = include_str!("../../assets/mascot.js");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const BUILD: &str = match option_env!("WAITPLAY_BUILD") {
    Some(b) => b,
    None => "dev",
};

/// How long the widget waits for the page's first size report before it shows anyway.
const REFRESH_EVERY: u64 = 2;
const SUPERVISE_EVERY: u64 = 5;
/// The bridge must have been unreachable this many refreshes in a row before the app calls it an error (it is still starting).
const BRIDGE_GRACE: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    Widget,
    Settings,
    Account,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HotkeyAction {
    ToggleAutomation,
    ToggleWidget,
    /// One of the approval card's answers (`approval_keys`), held while that card is on the island.
    Answer(&'static str),
}

enum Ev {
    Tick,
    Sessions(Option<String>),
    /// The pending permission requests (`GET /permissions`), polled every second while approving from the island is on.
    Permissions(Option<String>),
    Ipc(Target, String),
    Menu(String),
    Hotkey(u32),
    SoundChosen(Option<String>),
    /// The account's saved preferences, fetched on a worker thread after a sign-in: (account id, saved data or none, fetch worked).
    Prefs(String, Option<Value>, bool),
    /// The answer of the update check (a worker thread asked GitHub).
    Update(Fetched),
    /// A reply typed into the island was handed to the agent's terminal: (session id, delivered).
    Reply(String, bool),
    /// The pointer feed: time to look at where the mouse is relative to the widget (see `on_pointer`).
    Pointer,
}

// ── helpers ──────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// Where the user dragged the widget: (the position setting it belongs to, anchor x, anchor y) in points.
type WidgetAnchor = (WidgetPosition, f64, f64);

/// The camera notch of a display as Open Island measures it (`NSScreen.notchSize`): what the display leaves free at the top plus 4 pt, so the
/// island's content never touches the hardware's edge.
fn camera_notch(screen: &Screen) -> Option<(f64, f64)> {
    platform::notch_size(screen.frame.x, screen.frame.y).map(|(w, h)| (w + 4.0, h))
}

fn widget_anchor_file() -> PathBuf {
    paths::app_support_dir().join("widget-position.json")
}

fn parse_widget_anchor(text: &str) -> Option<WidgetAnchor> {
    let v: Value = serde_json::from_str(text).ok()?;
    let corner = v.get("corner")?.as_str()?;
    let all = [WidgetPosition::TopCenter, WidgetPosition::TopRight, WidgetPosition::BottomRight, WidgetPosition::BottomLeft];
    let pos = all.into_iter().find(|p| p.as_str() == corner)?;
    Some((pos, v.get("x")?.as_f64()?, v.get("y")?.as_f64()?))
}

fn save_widget_anchor(anchor: Option<WidgetAnchor>) {
    match anchor {
        Some((pos, x, y)) => {
            let _ = waitplay_core::paths::write_atomic(&widget_anchor_file(), json!({ "corner": pos.as_str(), "x": x, "y": y }).to_string().as_bytes());
        }
        None => {
            let _ = std::fs::remove_file(widget_anchor_file());
        }
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// A light trackpad tap (Settings > General > Haptic feedback): Open Island does this when the island opens on hover.
fn haptic_tap() {
    use objc2_app_kit::{NSHapticFeedbackManager, NSHapticFeedbackPattern, NSHapticFeedbackPerformanceTime, NSHapticFeedbackPerformer};
    NSHapticFeedbackManager::defaultPerformer().performFeedbackPattern_performanceTime(NSHapticFeedbackPattern::Alignment, NSHapticFeedbackPerformanceTime::Now);
}

fn open_with_system(arg: &str) {
    match std::process::Command::new("/usr/bin/open").arg(arg).spawn() {
        Ok(mut c) => {
            std::thread::spawn(move || {
                let _ = c.wait();
            });
        }
        Err(e) => wp_warn!("could not run open {}: {}", arg, e),
    }
}

fn theme_for(a: Appearance) -> Option<Theme> {
    match a {
        Appearance::System => None,
        Appearance::Light => Some(Theme::Light),
        Appearance::Dark => Some(Theme::Dark),
    }
}

fn process_running(pattern: &str) -> bool {
    std::process::Command::new("/usr/bin/pgrep").args(["-f", pattern]).output().map(|o| o.status.success()).unwrap_or(false)
}

fn parse_hotkey(text: &str) -> Result<global_hotkey::hotkey::HotKey, String> {
    let hk: global_hotkey::hotkey::HotKey = text.parse().map_err(|e| format!("{}", e))?;
    if hk.mods.is_empty() {
        return Err("needs at least one modifier key".into());
    }
    Ok(hk)
}

// ── helper processes ─────────────────────────────────────────────────────────────────────────────────────────────────────

struct Helper {
    child: Option<Child>,
    started: Instant,
    restarts: u32,
    next_try: Instant,
    last_error: Option<String>,
}

impl Helper {
    fn new() -> Helper {
        Helper { child: None, started: Instant::now(), restarts: 0, next_try: Instant::now(), last_error: None }
    }

    /// Reaps an exited child and schedules the restart with a growing delay (5 s .. 60 s).
    fn reap(&mut self, name: &str) {
        let Some(c) = self.child.as_mut() else { return };
        match c.try_wait() {
            Ok(Some(status)) => {
                let lived = self.started.elapsed();
                self.restarts = if lived > Duration::from_secs(60) { 1 } else { self.restarts + 1 };
                let delay = Duration::from_secs((5u64 << self.restarts.min(4)).min(60));
                self.next_try = Instant::now() + delay;
                self.child = None;
                self.last_error = Some(format!("{} stopped ({}); restarting in {} s", name, status, delay.as_secs()));
                wp_warn!("{}", self.last_error.as_deref().unwrap_or(""));
            }
            Ok(None) => {}
            Err(e) => wp_warn!("{}: cannot query the process: {}", name, e),
        }
    }

    fn start(&mut self, name: &str, exe: &std::path::Path, args: &[String]) {
        if Instant::now() < self.next_try {
            return;
        }
        if !exe.is_file() {
            self.last_error = Some(format!("{} not found at {}", name, exe.display()));
            self.next_try = Instant::now() + Duration::from_secs(60);
            return;
        }
        match process::spawn_detached(exe, args) {
            Ok(c) => {
                wp_info!("started {} (pid {})", name, c.id());
                self.child = Some(c);
                self.started = Instant::now();
                self.last_error = None;
            }
            Err(e) => {
                self.last_error = Some(format!("cannot start {}: {}", name, e));
                wp_error!("{}", self.last_error.as_deref().unwrap_or(""));
                self.next_try = Instant::now() + Duration::from_secs(30);
            }
        }
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

struct Supervisor {
    bridge: Helper,
    watchers: HashMap<&'static str, Helper>,
    /// The port is not looked at again before this (a probe costs a request, and a foreign listener stays foreign).
    bridge_check: Instant,
}

impl Supervisor {
    fn new() -> Supervisor {
        Supervisor { bridge: Helper::new(), watchers: HashMap::new(), bridge_check: Instant::now() }
    }

    /// Keeps one bridge that this app can trust running. A listener that answers `/health` without the proof for this user's token is
    /// an old `waitplay-bridge` of this install that survived an update (ended and replaced here) or another program (left alone,
    /// the user is told through the bridge notice).
    fn ensure_bridge(&mut self) {
        self.bridge.reap("waitplay-bridge");
        if self.bridge.child.is_some() || Instant::now() < self.bridge_check {
            return;
        }
        let port = paths::bridge_port();
        let mut action = bridge_guard::assess(port);
        if action == bridge_guard::Action::KillThenStart {
            wp_warn!("the bridge on port {} cannot prove its token (left from before an update?); replacing it", port);
            match bridge_guard::replace_stale(port) {
                Ok(()) => action = bridge_guard::Action::StartNew,
                Err(e) => {
                    wp_warn!("{}", e);
                    self.bridge.last_error = Some(format!("The old Vibe Play bridge on port {} could not be replaced: {}", port, e));
                    self.bridge_check = Instant::now() + Duration::from_secs(30);
                    return;
                }
            }
        }
        match action {
            bridge_guard::Action::StartNew => {
                self.bridge_check = Instant::now();
                self.bridge.start("waitplay-bridge", &paths::sibling_exe("waitplay-bridge"), &[]);
            }
            bridge_guard::Action::Warn => {
                wp_warn!("port {} is used by a program that is not the Vibe Play bridge", port);
                self.bridge.last_error = Some(bridge_guard::warning(port));
                self.bridge_check = Instant::now() + Duration::from_secs(30);
            }
            _ => {
                self.bridge.last_error = None;
                self.bridge_check = Instant::now() + Duration::from_secs(5);
            }
        }
    }

    /// Runs exactly the wanted watchers (`(agent id, hook command)`), stops the others.
    fn sync_watchers(&mut self, wanted: &[(&'static str, &'static str)]) {
        let ids: Vec<&str> = wanted.iter().map(|(id, _)| *id).collect();
        let stale: Vec<&'static str> = self.watchers.keys().copied().filter(|k| !ids.contains(k)).collect();
        for k in stale {
            if let Some(mut h) = self.watchers.remove(k) {
                h.stop();
            }
        }
        for &(id, cmd) in wanted {
            let h = self.watchers.entry(id).or_insert_with(Helper::new);
            h.reap(cmd);
            if h.child.is_none() {
                // a watcher left over from an earlier run (the app crashed) already does the job
                if process_running(&format!("waitplay-hook {}", cmd)) {
                    continue;
                }
                h.start(cmd, &paths::sibling_exe("waitplay-hook"), &[cmd.to_string()]);
            }
        }
    }

    fn watcher_error(&self, id: &str) -> Option<String> {
        self.watchers.get(id).and_then(|h| h.last_error.clone())
    }

    fn shutdown(&mut self) {
        self.bridge.stop();
        for h in self.watchers.values_mut() {
            h.stop();
        }
    }
}

// ── windows ──────────────────────────────────────────────────────────────────────────────────────────────────────────────

struct WidgetWin {
    // the webview drops before the window that hosts it
    webview: WebView,
    window: Window,
    size: Option<(f64, f64)>,
    shown: bool,
    /// A full-screen app is on the widget's display: the widget is ordered out until it ends.
    fullscreen_hidden: bool,
    /// While the user drags the widget: when the drag began and when the window last moved. Nothing repositions it then.
    drag: Option<(Instant, Instant, bool)>,
    /// Frame origin of the display the widget lives on; follows display changes, falls back to the primary display.
    screen_origin: Option<(f64, f64)>,
}

struct SettingsWin {
    webview: WebView,
    window: Window,
}

#[derive(Default)]
struct Runtime {
    enabled: bool,
    bridge_ok: bool,
    bridge_misses: u32,
    view: SessionsView,
    entertainment: Option<String>,
}

struct App {
    settings: Settings,
    rt: Runtime,
    proxy: EventLoopProxy<Ev>,
    supervisor: Supervisor,
    widget: Option<WidgetWin>,
    settings_win: Option<SettingsWin>,
    account: AccountUi,
    tray: Option<TrayIcon>,
    menu: Option<Menu>,
    last_menu: Vec<Entry>,
    hotkeys: Option<global_hotkey::GlobalHotKeyManager>,
    registered: Vec<(global_hotkey::hotkey::HotKey, HotkeyAction)>,
    hotkey_map: Arc<Mutex<HashMap<u32, HotkeyAction>>>,
    /// The approval keys the last sync tried to hold (a key another app owns fails, and is not retried on every render).
    approval_tried: Vec<&'static str>,
    /// Polls of `/permissions` in a row that got no answer: one lost poll does not take an open card away.
    perm_misses: u8,
    shortcut_errors: [Option<String>; 2],
    screens: Vec<Screen>,
    /// The language of the pages and the menu (the setting, with "System" resolved through macOS), and the displays that are connected.
    lang: Lang,
    display_infos: Vec<placement::DisplayInfo>,
    /// Moves a widget that follows the pointer (or the window in front) only once the other display has held for a few looks.
    follow: placement::FollowDebounce,
    follow_polls: u32,
    ticks: u64,
    polling: bool,
    polling_perms: bool,
    last_widget_state: Option<Value>,
    last_settings_state: Option<String>,
    /// (id, severity, message, hint)
    problems: Vec<(String, String, String, String)>,
    /// The hook health check and repair (see `hook_health`), and the update check (see `updater`).
    doctor: hook_health::Doctor,
    updater: updater::Updater,
    /// The embedded Sparkle updater, when the bundle has one (see `sparkle`); then it does the whole update and `updater` is not asked.
    sparkle: Option<super::sparkle::Sparkle>,
    /// The settings window's administration (see `admin`), and its last runtime state for while it is lent out to the app (`with_admin`).
    admin: Option<Admin>,
    admin_cache: Value,
    window_refresh_pending: bool,
    /// Harness milestones already recorded.
    bridge_noted: bool,
    presented: bool,
    quitting: bool,
    /// The setup guide has been finished or skipped on this Mac (see [`account_sync::load_onboarded`]).
    onboarded: bool,
    /// Entertainment sign-in check (see [`logins`]); only polled while the setup guide's sites page is on screen.
    logins: logins::Logins,
    watch_logins: bool,
    login_state: Option<std::collections::BTreeMap<&'static str, bool>>,
    /// The signed-in account, and the moment preferences last changed and still have to be saved to it.
    last_account: Option<String>,
    /// The license notice is showing (see [`App::watch_license`]).
    license_locked: bool,
    prefs_dirty: Option<Instant>,
    prefs_applying: bool,
    /// The next saved-preferences answer belongs to app startup, not to a sign-in.
    prefs_startup: bool,
    /// Where the pointer was at the last look, and whether it was inside the widget window then (see `on_pointer`).
    last_pointer: (f64, f64),
    pointer_in_window: bool,
    /// Grouped notifications and sound cues, from the session list.
    tracker: island::Tracker,
    /// The island's sessions, requests and open / close rules (see `island_adapter`).
    island: island_adapter::Host,
    widget_anchor: Option<WidgetAnchor>,
    /// Timings of finished work for the Insights page (local only).
    recorder: insights::Recorder,
    throttle: sound::Throttle,
    /// When a new approval request or question last asked for the attention sound.
    last_request_cue_ms: i64,
}

impl App {
    fn new(proxy: EventLoopProxy<Ev>, settings: Settings) -> App {
        let lang = i18n::resolve(settings.language, &platform::system_language_tag());
        App {
            rt: Runtime { enabled: state::is_enabled(), ..Default::default() },
            settings,
            proxy,
            supervisor: Supervisor::new(),
            widget: None,
            settings_win: None,
            account: AccountUi::new(waitplay_core::paths::app_support_dir()),
            tray: None,
            menu: None,
            last_menu: Vec::new(),
            hotkeys: None,
            registered: Vec::new(),
            hotkey_map: Arc::new(Mutex::new(HashMap::new())),
            approval_tried: Vec::new(),
            perm_misses: 0,
            shortcut_errors: [None, None],
            screens: Vec::new(),
            lang,
            display_infos: Vec::new(),
            follow: placement::FollowDebounce::default(),
            follow_polls: 0,
            ticks: 0,
            polling: false,
            polling_perms: false,
            last_widget_state: None,
            last_settings_state: None,
            problems: Vec::new(),
            doctor: hook_health::Doctor::new(),
            updater: updater::Updater::new(),
            sparkle: None,
            admin: Some(Admin::new()),
            admin_cache: Value::Null,
            window_refresh_pending: false,
            bridge_noted: false,
            presented: false,
            quitting: false,
            onboarded: account_sync::load_onboarded(),
            logins: logins::Logins::default(),
            watch_logins: false,
            login_state: None,
            last_account: None,
            license_locked: false,
            prefs_dirty: None,
            prefs_applying: false,
            prefs_startup: false,
            last_pointer: (f64::NAN, f64::NAN),
            pointer_in_window: false,
            tracker: island::Tracker::new(),
            island: island_adapter::Host::new(crate::jump::Os::Mac),
            widget_anchor: std::fs::read_to_string(widget_anchor_file()).ok().and_then(|t| parse_widget_anchor(&t)),
            recorder: insights::Recorder::new(),
            throttle: sound::Throttle::default(),
            last_request_cue_ms: i64::MIN / 2,
        }
    }

    // ── start-up ────────────────────────────────────────────────────────────────────────────────────────────────────────

    fn init(&mut self, target: &EventLoopWindowTarget<Ev>) {
        self.sparkle = super::sparkle::Sparkle::load();
        self.screens = platform::screens();
        self.display_infos = platform::display_infos();
        self.remember_display_title();
        if self.bridge_wanted() {
            self.supervisor.ensure_bridge();
        }
        self.create_tray();
        self.setup_hotkeys();
        self.refresh_widget_window(target);
        self.sync_login_item();
        self.refresh_runtime(true);
        self.configure_island();
        if self.admin.as_ref().and_then(|a| a.harness_config()).map_or(true, |c| c.should_perform_boot_animation) {
            self.island.boot(now_ms());
        }
        if self.account.available() && !account_sync::skip_account_gate() {
            // the browser data of whoever is signed in, and no automation at all while nobody is
            self.last_account = self.account.user_id();
            crate::profile::set_active(self.last_account.as_deref());
            if let Some(id) = self.last_account.clone() {
                self.prefs_startup = true;
                self.fetch_prefs(id);
            }
            if self.last_account.is_none() {
                state::set_enabled(false);
                self.rt.enabled = false;
            }
        }
        if !self.onboarded || self.account_gate() {
            self.open_settings(target); // first run: the settings window opens on the setup guide
        }
        self.finish_harness_start();
        wp_info!("Vibe Play {} ({}) started; {} display(s)", VERSION, BUILD, self.screens.len());
    }

    fn create_tray(&mut self) {
        let icon = match Icon::from_rgba(icons::menu_bar_rgba(36), 36, 36) {
            Ok(i) => i,
            Err(e) => {
                wp_error!("menu bar icon: {}", e);
                self.problem("tray", "error", "The menu bar icon could not be created.", &e.to_string());
                return;
            }
        };
        let built = TrayIconBuilder::new().with_icon(icon).with_icon_as_template(true).with_tooltip("Vibe Play").build();
        match built {
            Ok(t) => {
                wp_info!("menu bar item created");
                self.tray = Some(t);
            }
            Err(e) => {
                wp_error!("menu bar item: {}", e);
                self.problem("tray", "error", "The menu bar item could not be created.", &e.to_string());
            }
        }
    }

    fn problem(&mut self, id: &str, severity: &str, message: &str, hint: &str) {
        self.problems.retain(|p| p.0 != id);
        self.problems.push((id.to_string(), severity.to_string(), message.to_string(), hint.to_string()));
    }

    fn clear_problem(&mut self, id: &str) {
        self.problems.retain(|p| p.0 != id);
    }

    // ── hotkeys ─────────────────────────────────────────────────────────────────────────────────────────────────────────

    fn setup_hotkeys(&mut self) {
        match global_hotkey::GlobalHotKeyManager::new() {
            Ok(m) => self.hotkeys = Some(m),
            Err(e) => {
                wp_warn!("global shortcuts unavailable: {}", e);
                self.shortcut_errors = [Some(e.to_string()), Some(e.to_string())];
                return;
            }
        }
        let proxy = self.proxy.clone();
        let map = self.hotkey_map.clone();
        global_hotkey::GlobalHotKeyEvent::set_event_handler(Some(move |e: global_hotkey::GlobalHotKeyEvent| {
            if e.state() == global_hotkey::HotKeyState::Pressed && map.lock().map(|m| m.contains_key(&e.id())).unwrap_or(false) {
                let _ = proxy.send_event(Ev::Hotkey(e.id()));
            }
        }));
        self.register_hotkeys();
    }

    fn register_hotkeys(&mut self) {
        let Some(manager) = self.hotkeys.as_ref() else { return };
        for (hk, _) in self.registered.drain(..) {
            let _ = manager.unregister(hk);
        }
        let mut map = HashMap::new();
        let wanted = [
            (HotkeyAction::ToggleAutomation, self.settings.shortcuts.toggle_automation.clone()),
            (HotkeyAction::ToggleWidget, self.settings.shortcuts.toggle_widget.clone()),
        ];
        let mut errors: [Option<String>; 2] = [None, None];
        let mut used: Vec<u32> = Vec::new();
        for (i, (action, text)) in wanted.iter().enumerate() {
            let hk = match parse_hotkey(text) {
                Ok(h) => h,
                Err(e) => {
                    errors[i] = Some(e);
                    continue;
                }
            };
            if approval_keys::is_reserved(&hk) {
                errors[i] = Some("reserved for answering a permission card (Option+Y, Option+N, Option+A, Option+B)".into());
                continue;
            }
            if used.contains(&hk.id()) {
                errors[i] = Some("already used by the other shortcut".into());
                continue;
            }
            match manager.register(hk) {
                Ok(()) => {
                    used.push(hk.id());
                    map.insert(hk.id(), *action);
                    self.registered.push((hk, *action));
                }
                Err(e) => errors[i] = Some(e.to_string()),
            }
        }
        for (i, e) in errors.iter().enumerate() {
            if let Some(e) = e {
                wp_warn!("shortcut {} could not be registered: {}", wanted[i].1, e);
            }
        }
        if let Ok(mut m) = self.hotkey_map.lock() {
            *m = map;
        }
        self.shortcut_errors = errors;
        self.approval_tried.clear();
        self.sync_approval_hotkeys();
    }

    /// Holds the shortcuts of the card on the island (`Host::approval_keys`) and releases them when the card goes. The map the event handler
    /// reads follows `registered`.
    fn sync_approval_hotkeys(&mut self) {
        // a card under a full-screen app cannot be seen: the keys belong to that app then
        let hidden = self.widget.as_ref().is_some_and(|w| w.fullscreen_hidden);
        let want = if hidden { Vec::new() } else { self.island.approval_keys() };
        if want == self.approval_tried {
            return;
        }
        let Some(manager) = self.hotkeys.as_ref() else { return };
        self.registered.retain(|(hk, a)| {
            let answer = matches!(a, HotkeyAction::Answer(_));
            if answer {
                let _ = manager.unregister(*hk);
            }
            !answer
        });
        for &key in &want {
            let Some(hk) = approval_keys::hotkey(key) else { continue };
            match manager.register(hk) {
                Ok(()) => self.registered.push((hk, HotkeyAction::Answer(key))),
                Err(e) => wp_warn!("approval shortcut for {} could not be registered: {}", key, e),
            }
        }
        self.approval_tried = want;
        if let Ok(mut m) = self.hotkey_map.lock() {
            *m = self.registered.iter().map(|(hk, a)| (hk.id(), *a)).collect();
        }
    }

    // ── state refresh ───────────────────────────────────────────────────────────────────────────────────────────────────

    fn on_tick(&mut self, target: &EventLoopWindowTarget<Ev>) {
        self.ticks += 1;
        self.finish_widget_drag();
        self.watch_fullscreen();
        self.watch_account(target);
        self.watch_license(target);
        if self.prefs_dirty.is_some_and(|t| t.elapsed() >= Duration::from_secs(3)) {
            self.prefs_dirty = None;
            self.save_prefs();
        }
        if self.watch_logins && self.settings_win.is_some() && self.ticks % 2 == 0 {
            let now = self.logins.state();
            if now != self.login_state {
                self.login_state = now;
                self.push_settings();
            }
        }
        self.account.on_tick(&self.account_notify());
        // a second launch of the app (run from a shell) asks this one to show its settings
        if open_request_pending() {
            self.open_settings(target);
        }
        self.poll_permissions();
        self.health_tick();
        if std::mem::take(&mut self.window_refresh_pending) {
            self.refresh_widget_window(target);
            target.set_activation_policy_at_runtime(if self.settings.show_dock_icon { ActivationPolicy::Regular } else { ActivationPolicy::Accessory });
        }
        self.with_admin(|a, app| a.tick(app));
        self.harness_milestones();
        if let Some(s) = self.sparkle.as_mut() {
            s.sync(self.settings.update_checks, self.settings.update_auto_download);
        } else if self.ticks == 15 || self.ticks % 3600 == 0 {
            self.check_updates(false);
        }
        // the monitor loop (agent processes, desktop apps, terminal probes) reports to the bridge for as long as the app runs, as Open Island's
        // `startMonitoringIfNeeded` does: process discovery is the source of session liveness, whether or not the island is on screen
        crate::process_monitor::on_tick(self.ticks);
        if self.ticks % REFRESH_EVERY == 0 {
            self.refresh_runtime(false);
            self.update_language();
            let (now, infos) = (platform::screens(), platform::display_infos());
            if now != self.screens || infos != self.display_infos {
                wp_info!("display configuration changed ({} -> {} displays)", self.screens.len(), now.len());
                self.screens = now;
                self.display_infos = infos;
                self.remember_display_title();
                self.refresh_widget_window(target);
            }
        }
        if self.ticks % SUPERVISE_EVERY == 0 {
            self.supervise();
        }
        // the island's timers: a finished task's card, the boot animation
        self.configure_island();
        let suppress = self.settings.suppress_frontmost_notifications;
        if self.island.tick(now_ms(), &|h| App::quiet_sessions(suppress, h)) {
            self.render();
        }
        // the usage limits follow their files every second (a stat each, read again only when one changed); drawn again only when what shows changed
        if usage::tick() {
            self.render();
        }
        // a notification on screen is timed to the second; everything else refreshes every REFRESH_EVERY ticks
        if self.tracker.toast().is_some() && self.ticks % REFRESH_EVERY != 0 {
            self.render();
        }
    }

    fn supervise(&mut self) {
        if self.bridge_wanted() {
            self.supervisor.ensure_bridge();
        }
        let wanted: Vec<(&'static str, &'static str)> = integrations::AGENTS
            .iter()
            .filter_map(|a| match a.kind.watcher_command() {
                Some(cmd) if self.settings.watchers.iter().any(|w| w == a.id) && integrations::is_detected(a, &home()) => Some((a.id, cmd)),
                _ => None,
            })
            .collect();
        if self.rt.enabled {
            self.supervisor.sync_watchers(&wanted);
        } else {
            self.supervisor.sync_watchers(&[]);
        }
    }

    fn refresh_runtime(&mut self, first: bool) {
        self.rt.enabled = state::is_enabled();
        let live = companion_state::live();
        self.rt.entertainment = live.iter().find(|c| c.visible).map(|c| c.site.clone());
        if !self.polling {
            self.polling = true;
            let proxy = self.proxy.clone();
            let spawned = std::thread::Builder::new().name("wp-poll".into()).spawn(move || {
                let body = BridgeClient::new().get_sessions(Duration::from_millis(600));
                let _ = proxy.send_event(Ev::Sessions(body));
            });
            if spawned.is_err() {
                self.polling = false;
            }
        }
        if first {
            self.supervise();
        }
        self.render();
    }

    /// Polls the bridge for permission requests (one loopback request a second). Asking is also what tells the agent's hook that the
    /// island is there to answer, so it only runs while "Approve from the island" is on.
    fn poll_permissions(&mut self) {
        if !self.settings.approve_from_notch {
            if !self.island.pending().is_empty() {
                self.island.clear_pending(now_ms());
                self.render();
            }
            return;
        }
        if self.polling_perms {
            return;
        }
        self.polling_perms = true;
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new().name("wp-perms".into()).spawn(move || {
            let body = BridgeClient::new().get_permissions(Duration::from_millis(500));
            let _ = proxy.send_event(Ev::Permissions(body));
        });
        if spawned.is_err() {
            self.polling_perms = false;
        }
    }

    fn on_permissions(&mut self, body: Option<String>) {
        self.polling_perms = false;
        if body.is_none() {
            self.perm_misses = self.perm_misses.saturating_add(1);
            if self.perm_misses < 4 {
                return;
            }
        } else {
            self.perm_misses = 0;
        }
        let list = body.as_deref().map(island_adapter::parse_pending).unwrap_or_default();
        let new = list.iter().any(|p| !self.island.pending().iter().any(|q| q.id == p.id));
        let suppress = self.settings.suppress_frontmost_notifications;
        if self.island.set_pending(list, now_ms(), &|h| App::quiet_sessions(suppress, h)) {
            self.render();
            if new {
                wp_info!("permission request from the agent: showing it in the island");
                let now = now_ms();
                self.last_request_cue_ms = now;
                self.play_for(island::Cues { waiting: true, ..island::Cues::default() }, now);
            }
        }
    }

    /// The user's answer on a card (Allow, Deny, a picked option, ...): posted off the UI thread; the card went at once.
    fn answer_decision(&mut self, d: island_adapter::Decision) {
        island_adapter::post_decision(d);
        self.render();
    }

    fn on_sessions(&mut self, body: Option<String>) {
        if let Some(a) = self.admin.as_mut() {
            a.note_sessions(body.as_deref());
        }
        self.polling = false;
        let now = now_ms();
        let suppress = self.settings.suppress_frontmost_notifications;
        let parsed = body.as_deref().and_then(|b| status::parse_sessions(b, now).map(|v| (b, v)));
        match parsed {
            Some((b, view)) => {
                self.rt.bridge_ok = true;
                self.rt.bridge_misses = 0;
                self.rt.view = view;
                self.island.set_sessions(Some(b), now, &|h| App::quiet_sessions(suppress, h));
            }
            None => {
                self.rt.bridge_misses += 1;
                if self.rt.bridge_misses >= BRIDGE_GRACE {
                    self.rt.bridge_ok = false;
                }
                self.rt.view = SessionsView::default();
                self.island.set_sessions(None, now, &|h| App::quiet_sessions(suppress, h));
            }
        }
        self.observe_sessions();
        self.render();
    }

    /// Feeds the new session list to the notification tracker (and so to the sounds) and to the insights recorder.
    fn observe_sessions(&mut self) {
        let now = now_ms();
        let sessions: Vec<island::Sess> = self.rt.view.sessions.iter().filter(|r| r.act != Act::Idle).map(|r| island::Sess { id: r.id.clone(), name: r.name.clone(), act: r.act, prompt: r.prompt.clone() }).collect();
        let key = self.rt.entertainment.clone().unwrap_or_else(|| self.settings.preferred_platform.clone());
        let label = menu_model::site_label(&key);
        let ctx = island::Context { platform: label, automation: self.rt.enabled, entertainment_open: self.rt.entertainment.is_some() };
        let ne = self.settings.notification_events;
        self.tracker.allowed = island::Allowed { started: ne.started, waiting: ne.waiting, done: ne.done, error: ne.error, ready: ne.ready };
        self.tracker.quiet = App::quiet_sessions(self.settings.suppress_frontmost_notifications, self.island.handles());
        let mut cues = self.tracker.observe(now, &sessions, &ctx, self.settings.notification_secs, self.settings.notifications);
        // the approval card that raised its own sound a moment ago already said "needs you" for this session
        if cues.waiting && now - self.last_request_cue_ms < 6_000 {
            cues.waiting = false;
        }
        if cues.any() {
            self.play_for(cues, now);
        }
        let obs: Vec<insights::Obs> = self
            .rt
            .view
            .sessions
            .iter()
            .map(|r| insights::Obs {
                id: r.id.clone(),
                agent: r.agent_id.clone(),
                phase: match r.act {
                    Act::Working => insights::Phase::Working,
                    Act::Waiting => insights::Phase::Waiting,
                    Act::Done => insights::Phase::Completed,
                    Act::Failed => insights::Phase::Failed,
                    Act::Idle => insights::Phase::Idle,
                },
            })
            .collect();
        let done = self.recorder.observe(now, &obs, self.rt.entertainment.as_deref());
        if !done.is_empty() {
            let _ = std::thread::Builder::new().name("wp-insights".into()).spawn(move || insights::append(&done));
        }
    }

    /// One sound per group of events, chosen by priority (a request for the user first, then error, finish, start), never closer than
    /// 1.5 s to the previous one; a request for the user is held back only by an earlier request for the user.
    fn play_for(&mut self, c: island::Cues, now: i64) {
        let e = self.settings.sound_events;
        let cue = if c.waiting && e.waiting {
            Some(sound::Cue::Waiting)
        } else if c.error && e.error {
            Some(sound::Cue::Error)
        } else if c.all_done && e.all_done {
            Some(sound::Cue::AllDone)
        } else if (c.completed || c.all_done) && e.completed {
            Some(sound::Cue::Completed)
        } else if c.started && e.started {
            Some(sound::Cue::Started)
        } else if c.opened && e.opened {
            Some(sound::Cue::Opened)
        } else {
            None
        };
        if let Some(cue) = cue {
            if self.throttle.allow(cue, now) {
                sound::play(&self.settings, cue);
            }
        }
    }

    fn status(&self) -> Status {
        status::overall(self.rt.enabled, self.rt.bridge_ok || self.rt.bridge_misses < BRIDGE_GRACE, &self.rt.view, self.rt.entertainment.is_some())
    }

    // ── rendering the three surfaces ────────────────────────────────────────────────────────────────────────────────────

    fn render(&mut self) {
        self.tracker.tick(now_ms(), self.settings.notification_secs);
        self.sync_approval_hotkeys();
        let st = self.status();
        let platform_label = menu_model::site_label(&self.settings.preferred_platform);
        let (mut title, mut detail) = status::describe(st, &self.rt.view, platform_label);
        if self.account_gate() {
            title = "Sign in to continue".into();
            detail = "Open Vibe Play and sign in".into();
        } else if let Some((t, d)) = self.account.license_notice() {
            title = t.into();
            detail = d.into();
        }
        self.render_menu(st, &title);
        self.render_widget(st, &title, &detail);
        self.push_settings();
    }

    fn detected_agents(&self) -> Vec<(String, String)> {
        let h = home();
        integrations::AGENTS.iter().filter(|a| integrations::is_detected(a, &h)).map(|a| (a.id.to_string(), a.name.to_string())).collect()
    }

    fn render_menu(&mut self, st: Status, title: &str) {
        let entries = menu_model::localized(menu_model::build(st, title, self.rt.enabled, &self.rt.view, &self.detected_agents(), &self.settings), self.lang);
        if entries == self.last_menu {
            return;
        }
        let Some(tray) = self.tray.as_ref() else { return };
        match build_menu(&entries) {
            Ok(menu) => {
                tray.set_menu(Some(Box::new(menu.clone())));
                let _ = tray.set_tooltip(Some(format!("Vibe Play \u{2014} {}", i18n::localize(self.lang, title))));
                self.menu = Some(menu);
                self.last_menu = entries;
            }
            Err(e) => wp_error!("could not build the menu: {}", e),
        }
    }

    /// The island's choices from the settings (the host reads them before it builds any state).
    fn configure_island(&mut self) {
        let notch = self.settings.widget_position.as_str() == "top-center";
        self.island.configure(&self.settings.island, self.settings.keep_open_until_decision, notch);
    }


    fn widget_state(&mut self, st: Status, title: &str, detail: &str) -> Value {
        self.configure_island();
        let isl = self.island.state_json(now_ms(), &usage::view(), self.settings.show_codex_usage);
        let key = self.settings.preferred_platform.as_str();
        let view = &self.rt.view;
        let lead = view.agents.iter().find(|a| a.activity == status::Activity::Working).or_else(|| view.agents.iter().find(|a| a.activity != status::Activity::Idle));
        let status_text = match lead.map(|a| a.activity) {
            Some(status::Activity::Working) => "Working",
            Some(status::Activity::Waiting) => "Needs you",
            _ => title,
        };
        let platforms: Vec<Value> = waitplay_core::settings::SITE_KEYS
            .iter()
            .map(|k| json!({ "key": k, "label": menu_model::site_label(k), "on": self.settings.platforms.get(k) == Some(true) }))
            .collect();
        let now = now_ms();
        let open_label = self.rt.entertainment.as_deref().map(menu_model::site_label);
        let opening = view.sessions.iter().any(|r| r.act.active() && r.since.is_some_and(|s| now - s < 10_000));
        let just_finished = view.sessions.iter().any(|r| !r.act.active() && now - r.at < 8_000);
        let ent = island::entertainment_line(self.rt.enabled, open_label, menu_model::site_label(key), view.active_sessions, opening, just_finished);
        let toast = if self.island.showing_card() { None } else { self.tracker.toast().map(|t| json!({ "id": t.id, "kind": t.kind, "title": t.title, "body": t.body, "secs": self.settings.notification_secs })) };
        // Open Island's sizes for the profile of the display the island is on now (notch, top bar or floating pill); the page draws with exactly these
        let screen = self.widget_screen();
        let notch = screen.as_ref().and_then(camera_notch);
        let say = placement::Say {
            closed: &isl["closed"],
            title,
            active: matches!(st, Status::Working | Status::Entertainment | Status::Error),
            paused: st == Status::Paused,
            show_status: self.settings.widget_show_status,
            compact: self.settings.widget_compact,
        };
        let geo = placement::island_layout(self.settings.widget_position, screen.as_ref(), notch, true, &say).json(isl["total"].as_u64().unwrap_or(0) as usize);
        json!({
            "status": st.as_str(),
            "label": title,
            "detail": detail,
            "agent": lead.map(|a| a.name.as_str()).unwrap_or(""),
            "terminal": lead.map(|a| a.terminal.as_str()).unwrap_or(""),
            "sessions": view.active_sessions,
            "statusText": status_text,
            "platforms": platforms,
            "platform": key,
            "platformLabel": menu_model::site_label(key),
            "enabled": self.rt.enabled,
            "compact": self.settings.widget_compact,
            "showStatus": self.settings.widget_show_status,
            "lang": self.lang.code(),
            "draggable": true,
            "geo": geo,
            "since": view.working_since,
            "island": isl,
            "ent": { "state": ent.state, "text": ent.text, "hint": ent.hint },
            "entOpen": self.rt.entertainment.is_some(),
            "toast": toast,
            "muted": self.settings.sound_muted,
            "mascot": { "on": self.settings.mascot, "intensity": self.settings.mascot_intensity.as_str(), "idle": self.settings.mascot_idle, "pointer": self.settings.mascot_pointer, "reduce": self.settings.reduce_motion },
            "haptic": self.settings.haptic_feedback,
        })
    }

    fn render_widget(&mut self, st: Status, title: &str, detail: &str) {
        let state = self.widget_state(st, title, detail);
        if self.last_widget_state.as_ref() == Some(&state) {
            return;
        }
        if let Some(w) = self.widget.as_ref() {
            let _ = w.webview.evaluate_script(&format!("window.wpWidget&&wpWidget.apply({})", state));
        }
        self.last_widget_state = Some(state);
    }

    fn agents_json(&self) -> Value {
        let h = home();
        let hook_exe = paths::sibling_exe("waitplay-hook");
        let list: Vec<Value> = integrations::AGENTS
            .iter()
            .map(|a| {
                let detected = integrations::is_detected(a, &h);
                let activity = self.rt.view.activity_of(a.id).as_str();
                let integration = match a.kind {
                    integrations::Kind::ClaudeHooks => {
                        let path = integrations::claude_settings_path(&h);
                        match integrations::claude_state(&path, &hook_exe) {
                            integrations::ClaudeState::Configured => json!({"state": "configured", "detail": format!("Hooks installed in {}", path.display()), "canInstall": true, "howTo": ""}),
                            integrations::ClaudeState::NotConfigured => json!({"state": "notConfigured", "detail": if detected { "Hooks are not installed yet." } else { "Claude Code was not found on this Mac." }, "canInstall": detected, "howTo": ""}),
                            integrations::ClaudeState::Outdated => json!({"state": "notConfigured", "detail": "The hooks point to an old Vibe Play location. Install to update them.", "canInstall": true, "howTo": ""}),
                            integrations::ClaudeState::Error(e) => json!({"state": "error", "detail": e, "canInstall": false, "howTo": ""}),
                        }
                    }
                    integrations::Kind::CodexHooks(_) => crate::codex_install::integration_json(
                        detected,
                        &crate::codex_install::codex_dir(&h),
                        &hook_exe,
                        "Mac",
                        self.settings.watchers.iter().any(|w| w == a.id),
                        self.supervisor.watcher_error(a.id).as_deref(),
                    ),
                    integrations::Kind::PluginHooks(_) => crate::agent_hooks::opencode_integration_json(
                        detected,
                        &h,
                        &hook_exe,
                        "Mac",
                        self.settings.watchers.iter().any(|w| w == a.id),
                        self.supervisor.watcher_error(a.id).as_deref(),
                    ),
                    integrations::Kind::Watcher(_) => {
                        let on = self.settings.watchers.iter().any(|w| w == a.id);
                        if !detected {
                            json!({"state": "notConfigured", "detail": format!("{} was not found on this Mac.", a.name), "canInstall": false, "howTo": ""})
                        } else if let Some(e) = self.supervisor.watcher_error(a.id) {
                            json!({"state": "error", "detail": e, "canInstall": true, "howTo": ""})
                        } else if on {
                            json!({"state": "configured", "detail": "Vibe Play watches this agent while automation is on.", "canInstall": true, "howTo": ""})
                        } else {
                            json!({"state": "notConfigured", "detail": "The watcher is off.", "canInstall": true, "howTo": ""})
                        }
                    }
                    integrations::Kind::Hooks => crate::agent_hooks::integration_json(a.id, a.name, detected, &h, &hook_exe, "Mac"),
                    integrations::Kind::Manual(_) => json!({"state": "manual", "detail": "Connect it by adding hook commands.", "canInstall": false, "howTo": integrations::how_to(a, &hook_exe)}),
                };
                json!({"id": a.id, "name": a.name, "detected": detected, "activity": activity, "integration": integration, "health": self.doctor.agent_json(a.id)})
            })
            .collect();
        Value::Array(list)
    }

    fn errors_json(&self, agents: &Value) -> Value {
        let mut errors: Vec<Value> = Vec::new();
        if self.rt.enabled && !self.rt.bridge_ok && self.rt.bridge_misses >= BRIDGE_GRACE {
            let hint = self.supervisor.bridge.last_error.clone().unwrap_or_else(|| "Vibe Play starts it automatically; if this stays, restart Vibe Play.".into());
            errors.push(json!({"id": "bridge", "severity": "error", "message": "The local bridge is not running, so agent activity cannot be seen.", "hint": hint}));
        }
        for a in agents.as_array().into_iter().flatten() {
            let (id, detected) = (a["id"].as_str().unwrap_or(""), a["detected"].as_bool().unwrap_or(false));
            let integ = &a["integration"];
            if detected && a["id"] == "claude-code" && integ["state"] == "notConfigured" {
                errors.push(json!({"id": "claude-hooks", "severity": "warning", "message": "Claude Code is installed but Vibe Play's hooks are not set up.", "hint": "Open AI Agents and choose Install Hooks."}));
            }
            if integ["state"] == "error" {
                errors.push(json!({"id": format!("integration-{}", id), "severity": "error", "message": format!("{}: {}", a["name"].as_str().unwrap_or(id), integ["detail"].as_str().unwrap_or("")), "hint": "See the log file for details."}));
            }
        }
        for b in self.doctor.banners(now_ms()) {
            // an agent whose configuration cannot be read already has its own banner above
            let dup = b["id"].as_str().and_then(|s| s.strip_prefix("hook-health-")).is_some_and(|id| errors.iter().any(|e| e["id"] == format!("integration-{}", id)));
            if !dup {
                errors.push(b);
            }
        }
        for (i, name) in ["Enable/Disable automation", "Show/Hide widget"].iter().enumerate() {
            if let Some(e) = &self.shortcut_errors[i] {
                errors.push(json!({"id": format!("shortcut-{}", i), "severity": "warning", "message": format!("The shortcut for \"{}\" is not active.", name), "hint": e}));
            }
        }
        for (id, severity, message, hint) in &self.problems {
            errors.push(json!({"id": id, "severity": severity, "message": message, "hint": hint}));
        }
        Value::Array(errors)
    }

    fn settings_state(&self) -> Value {
        let st = self.status();
        let agents = self.agents_json();
        let errors = self.errors_json(&agents);
        let mut settings = self.settings.to_json();
        if let Some(o) = settings.as_object_mut() {
            o.remove("watchers"); // internal
        }
        json!({
            "lang": self.lang.code(),
            "settings": settings,
            "account": self.account.view(),
            "usage": usage::view(),
            "onboarding": !self.onboarded,
            "runtime": {
                "enabled": self.rt.enabled,
                "status": st.as_str(),
                "bridge": { "connected": self.rt.bridge_ok },
                "sessions": self.island.rows_json(now_ms()),
                "islandDebug": self.island.debug_scenario().map(island_adapter::Scenario::as_str),
                "displays": placement::options_json(&self.display_options()),
                "entertainment": { "open": self.rt.entertainment.is_some() },
                "customSound": self.settings.sound_custom_file,
                "errors": errors,
                "agents": agents,
                "logins": self.login_state,
                "permissions": permissions::list(self.settings.launch_at_login),
                "sharedSiteLogins": platform::shared_site_logins(),
                "shortcutErrors": { "toggleAutomation": self.shortcut_errors[0], "toggleWidget": self.shortcut_errors[1] },
                "version": VERSION,
                "build": BUILD,
                "logPath": crate::logging::log_path().display().to_string(),
                "website": WEBSITE,
                "supportUrl": SUPPORT,
                "update": self.updater.view(),
                "updatesManaged": self.sparkle.is_some(),
                "health": self.doctor.summary_json(),
                "admin": self.admin_runtime(),
                "placement": self.placement_json(),
            }
        })
    }

    fn push_settings(&mut self) {
        if self.settings_win.is_none() {
            return;
        }
        let text = self.settings_state().to_string();
        if self.last_settings_state.as_deref() == Some(text.as_str()) {
            return;
        }
        if let Some(w) = self.settings_win.as_ref() {
            let _ = w.webview.evaluate_script(&format!("window.wpSettings&&wpSettings.update({})", text));
        }
        self.last_settings_state = Some(text);
    }

    // ── widget window ───────────────────────────────────────────────────────────────────────────────────────────────────

    /// Creates, replaces or removes the widget so it matches the settings and the current displays.
    fn refresh_widget_window(&mut self, target: &EventLoopWindowTarget<Ev>) {
        if !self.settings.show_widget {
            if self.widget.take().is_some() {
                wp_info!("widget hidden");
            }
            return;
        }
        if self.widget.is_none() {
            match self.create_widget(target) {
                Ok(w) => self.widget = Some(w),
                Err(e) => {
                    wp_error!("widget: {}", e);
                    self.problem("widget", "error", "The floating widget could not be created.", &e);
                    return;
                }
            }
            self.clear_problem("widget");
        }
        self.pick_widget_screen();
        self.place_widget();
        self.last_widget_state = None; // the page may be new
    }

    fn create_widget(&mut self, target: &EventLoopWindowTarget<Ev>) -> Result<WidgetWin, String> {
        let window = WindowBuilder::new()
            .with_title("Vibe Play Widget")
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top(true)
            .with_resizable(false)
            .with_focusable(false)
            .with_visible(false)
            .with_visible_on_all_workspaces(true)
            .with_has_shadow(false)
            .with_theme(theme_for(self.settings.appearance))
            .with_inner_size(LogicalSize::new(300.0, 68.0))
            .build(target)
            .map_err(|e| format!("window: {}", e))?;
        let proxy = self.proxy.clone();
        let webview = WebViewBuilder::new()
            .with_transparent(true)
            .with_html(pages::localized_page(&WIDGET_HTML.replace("/*@MASCOT@*/", MASCOT_JS), self.lang))
            .with_accept_first_mouse(true)
            .with_navigation_handler(|url| crate::pages::stays_on_app_page(&url))
            .with_drag_drop_handler(|_| true)
            .with_ipc_handler(move |req| {
                let _ = proxy.send_event(Ev::Ipc(Target::Widget, req.into_body()));
            })
            .build(&window)
            .map_err(|e| format!("webview: {}", e))?;
        platform::set_window_level(window.ns_window(), 8);
        platform::allow_over_fullscreen(window.ns_window());
        Ok(WidgetWin { webview, window, size: None, shown: false, fullscreen_hidden: false, drag: None, screen_origin: None })
    }

    /// The display the widget is on, as an index into the display list; `None` before its first placement and once it was unplugged.
    fn widget_screen_index(&self) -> Option<usize> {
        let o = self.widget.as_ref()?.screen_origin?;
        self.screens.iter().position(|s| (s.frame.x, s.frame.y) == o)
    }

    fn pointer_display(&self) -> Option<usize> {
        platform::cursor_logical().and_then(|(x, y)| placement::screen_at(&self.screens, x, y))
    }

    /// The display the setting asks for right now: automatic (the one with the camera notch, else the main one), the main one, one chosen
    /// by id (unplugged: automatic), the one with the pointer or the one with the window in front.
    fn wanted_display(&self) -> Option<usize> {
        let choice = self.settings.widget_display.as_str();
        let cursor = placement::follows(choice).then(|| self.pointer_display()).flatten();
        let active = (choice == "active").then(|| platform::active_screen_index(&self.screens)).flatten();
        placement::resolve_display(choice, &self.display_infos, cursor, active).filter(|&i| i < self.screens.len())
    }

    /// Puts the widget on a display: the one it is on when it follows the pointer or was dragged somewhere, else the one the setting asks
    /// for (first placement, an unplugged display, a display that came back).
    fn pick_widget_screen(&mut self) {
        let current = self.widget_screen_index();
        let keep = current.filter(|_| placement::follows(&self.settings.widget_display) || self.widget_anchor.is_some());
        let idx = keep.or_else(|| self.wanted_display()).or_else(|| self.pointer_display()).unwrap_or(0);
        let origin = self.screens.get(idx).map(|s| (s.frame.x, s.frame.y));
        if let Some(w) = self.widget.as_mut() {
            w.screen_origin = origin;
        }
    }

    /// While the setting is the pointer's display or the active window's, moves the widget to the other display once it has held for a
    /// moment (see `FollowDebounce`). Called on every pointer wake-up.
    fn follow_display(&mut self) {
        self.follow_polls = self.follow_polls.wrapping_add(1);
        if self.follow_polls % FOLLOW_POLL_EVERY != 0 {
            return;
        }
        let choice = self.settings.widget_display.as_str();
        if !placement::follows(choice) || !self.widget.as_ref().is_some_and(|w| w.shown && w.drag.is_none() && !w.fullscreen_hidden) {
            self.follow.reset();
            return;
        }
        // no window in front (or only our own): the widget stays where it is
        let wanted = if choice == "active" { platform::active_screen_index(&self.screens) } else { self.pointer_display() };
        let Some(i) = self.follow.poll(self.widget_screen_index(), wanted) else { return };
        let Some(origin) = self.screens.get(i).map(|s| (s.frame.x, s.frame.y)) else { return };
        wp_info!("widget follows to display {}", i + 1);
        if let Some(w) = self.widget.as_mut() {
            w.screen_origin = Some(origin);
        }
        self.widget_anchor = None; // a dragged position belongs to the display it was dropped on
        save_widget_anchor(None);
        self.place_widget();
    }

    /// The picker's entries: every connected display, and the chosen one by its remembered name while it is unplugged.
    fn display_options(&self) -> Vec<placement::DisplayOption> {
        placement::display_options(&self.display_infos, &self.screens, &self.settings.widget_display, &self.settings.widget_display_title, false)
    }

    /// A chosen display is stored under the name it has now, so it is still listed by name while it is unplugged.
    fn remember_display_title(&mut self) {
        let choice = self.settings.widget_display.clone();
        if waitplay_core::settings::DISPLAY_KEYWORDS.contains(&choice.as_str()) {
            return;
        }
        let Some(title) = self.display_options().into_iter().find(|o| o.id == choice && o.available).map(|o| o.title) else { return };
        if title != self.settings.widget_display_title {
            self.settings.widget_display_title = title;
            if let Err(e) = self.settings.save() {
                wp_warn!("settings could not be saved: {}", e);
            }
        }
    }

    /// Follows the language setting, and macOS' own language while the setting is "System": the menu and both pages change with it.
    fn update_language(&mut self) {
        let lang = i18n::resolve(self.settings.language, &platform::system_language_tag());
        if lang != self.lang {
            wp_info!("language: {}", lang.code());
            self.lang = lang;
            self.last_menu.clear();
            self.last_widget_state = None;
            self.last_settings_state = None;
        }
    }

    fn widget_screen(&self) -> Option<Screen> {
        let w = self.widget.as_ref()?;
        let o = w.screen_origin?;
        self.screens.iter().find(|s| (s.frame.x, s.frame.y) == o).copied().or_else(|| self.screens.first().copied())
    }

    /// A drag has ended once the window has stopped moving: remember where the widget now sits.
    fn finish_widget_drag(&mut self) {
        let pos = self.settings.widget_position;
        let Some(w) = self.widget.as_mut() else { return };
        let Some((started, last_move, moved)) = w.drag else { return };
        if started.elapsed() < Duration::from_millis(500) || last_move.elapsed() < Duration::from_millis(700) {
            return;
        }
        w.drag = None;
        if !moved {
            return; // pressed and released without moving
        }
        let Ok(p) = w.window.outer_position() else { return };
        let scale = w.window.scale_factor();
        let (p, s) = (p.to_logical::<f64>(scale), w.window.outer_size().to_logical::<f64>(scale));
        let anchor = placement::anchor_of(pos, (p.x, p.y), (s.width, s.height));
        // the widget now belongs to the display it was dropped on
        if let Some(screen) = self.screens.iter().find(|sc| sc.frame.contains(p.x + s.width / 2.0, p.y + s.height / 2.0)) {
            w.screen_origin = Some((screen.frame.x, screen.frame.y));
        }
        self.widget_anchor = Some((pos, anchor.0, anchor.1));
        save_widget_anchor(self.widget_anchor);
        self.place_widget();
    }

    fn place_widget(&mut self) {
        let Some(screen) = self.widget_screen() else { return };
        let pos = self.settings.widget_position;
        if self.widget_anchor.is_some_and(|a| a.0 != pos) {
            self.widget_anchor = None; // the position setting changed: back to that corner
            save_widget_anchor(None);
        }
        let anchored = self.widget_anchor;
        let screens = self.screens.clone();
        let Some(w) = self.widget.as_mut() else { return };
        if w.drag.is_some() {
            return;
        }
        let Some((cw, ch)) = w.size else { return }; // wait for the page's first size report
        w.window.set_inner_size(LogicalSize::new(cw, ch));
        // Top centre is the notch or, on a display without one, a top bar: both hang from the very top edge of the display (the window sits over
        // the menu bar), centred, so a camera notch is wrapped exactly. Every other position is a floating pill in its corner.
        let notch = camera_notch(&screen);
        let profile = placement::island_profile(pos, notch.is_some());
        let (x, y) = placement::island_origin(profile, &screen, (cw, ch), pos);
        // a dragged pill stays where it was dropped; a notch and a top bar are fixed
        let (x, y) = match anchored {
            Some((_, ax, ay)) if profile == Profile::Pill => placement::origin_from_anchor(pos, (ax, ay), (cw, ch), &screens).unwrap_or((x, y)),
            _ => (x, y),
        };
        platform::set_window_level(w.window.ns_window(), if profile.fused() { 25 } else { 8 }); // 25 = status window level, above the menu bar
        w.window.set_outer_position(LogicalPosition::new(x, y));
        if !w.shown {
            w.window.set_visible(true);
            w.shown = true;
            wp_info!("widget shown {} at ({:.0}, {:.0}), {:.0}x{:.0}", pos.as_str(), x, y, cw, ch);
        }
    }

    /// The widget stays out of the way of a full-screen app (video, presentation, game) on its display.
    fn watch_fullscreen(&mut self) {
        let Some(screen) = self.widget_screen() else { return };
        let Some(w) = self.widget.as_mut() else { return };
        if !w.shown {
            return;
        }
        let busy = platform::fullscreen_app_on(screen.frame);
        if busy != w.fullscreen_hidden {
            w.fullscreen_hidden = busy;
            w.window.set_visible(!busy);
            wp_info!("fullscreen app {}: the widget is {}", if busy { "in front" } else { "gone" }, if busy { "hidden" } else { "shown again" });
        }
    }

    // ── settings window ─────────────────────────────────────────────────────────────────────────────────────────────────

    fn open_settings(&mut self, target: &EventLoopWindowTarget<Ev>) {
        if let Some(w) = self.settings_win.as_ref() {
            w.window.set_visible(true);
            w.window.set_minimized(false);
            w.window.set_focus();
            return;
        }
        match self.create_settings(target) {
            Ok(w) => {
                w.window.set_focus();
                wp_info!("settings window opened");
                self.settings_win = Some(w);
                self.last_settings_state = None;
                self.clear_problem("settings-window");
            }
            Err(e) => {
                wp_error!("settings window: {}", e);
                self.problem("settings-window", "error", "The settings window could not be opened.", &e);
            }
        }
    }


    fn account_notify(&self) -> Notify {
        let proxy = Mutex::new(self.proxy.clone());
        Arc::new(move |body: String| {
            if let Ok(p) = proxy.lock() {
                let _ = p.send_event(Ev::Ipc(Target::Account, body));
            }
        })
    }

    fn on_account_ipc(&mut self, body: &str) {
        let notify = self.account_notify();
        self.account.on_message(body, &notify);
        // the Account and Plans pages of the settings window show the same account: refresh them when it changes
        self.push_settings();
    }

    fn open_account(&mut self, target: &EventLoopWindowTarget<Ev>) {
        if !self.account.available() {
            wp_warn!("account window requested but this build has no account service configured");
            return;
        }
        let notify = self.account_notify();
        let theme = theme_for(self.settings.appearance);
        let was_open = self.account.is_open();
        match self.account.open(target, None, notify, theme, |b| b.with_accept_first_mouse(true)) {
            Ok(()) => {
                if !was_open {
                    wp_info!("account window opened");
                }
            }
            Err(e) => wp_error!("account window: {}", e),
        }
    }

    fn create_settings(&mut self, target: &EventLoopWindowTarget<Ev>) -> Result<SettingsWin, String> {
        let window = WindowBuilder::new()
            .with_title("Vibe Play")
            .with_inner_size(self.settings_default_size())
            .with_min_inner_size(LogicalSize::new(760.0, 540.0))
            .with_resizable(true)
            .with_titlebar_transparent(true)
            .with_title_hidden(true)
            .with_fullsize_content_view(true)
            .with_theme(theme_for(self.settings.appearance))
            .build(target)
            .map_err(|e| format!("window: {}", e))?;
        let proxy = self.proxy.clone();
        let webview = WebViewBuilder::new()
            .with_html(pages::localized_page(SETTINGS_HTML, self.lang))
            .with_accept_first_mouse(true)
            .with_navigation_handler(|url| crate::pages::stays_on_app_page(&url))
            .with_drag_drop_handler(|_| true)
            .with_ipc_handler(move |req| {
                let _ = proxy.send_event(Ev::Ipc(Target::Settings, req.into_body()));
            })
            .build(&window)
            .map_err(|e| format!("webview: {}", e))?;
        Ok(SettingsWin { webview, window })
    }

    // ── actions ─────────────────────────────────────────────────────────────────────────────────────────────────────────

    /// Vibe Play needs an account: while this build has an account service and nobody is signed in, nothing runs and the settings
    /// window shows only the sign-in screen.
    fn account_gate(&self) -> bool {
        self.account.available() && self.account.user_id().is_none() && !account_sync::skip_account_gate()
    }

    /// Notices a sign-in, a sign-out or a switch to another account. The entertainment windows and the sign-in check hold the old
    /// account's browser data, so they let go of it first; then the new account's data and saved preferences take over.
    fn watch_account(&mut self, target: &EventLoopWindowTarget<Ev>) {
        if !self.account.available() {
            return;
        }
        let now = self.account.user_id();
        if now == self.last_account {
            return;
        }
        let previous = std::mem::replace(&mut self.last_account, now.clone());
        wp_info!("account changed: {}", if now.is_some() { "signed in" } else { "signed out" });
        signals::write_quit_signal();
        self.logins = logins::Logins::default();
        self.login_state = None;
        self.prefs_dirty = None;
        crate::profile::set_active(now.as_deref());
        match now {
            Some(id) => {
                state::set_enabled(true);
                self.rt.enabled = true;
                let _ = std::thread::Builder::new().name("wp-post-state".into()).spawn(|| BridgeClient::new().post_state(true));
                self.prefs_startup = false;
                self.fetch_prefs(id);
            }
            None => {
                state::set_enabled(false);
                self.rt.enabled = false;
                let _ = std::thread::Builder::new().name("wp-post-state".into()).spawn(|| BridgeClient::new().post_state(false));
                if previous.is_some() || !self.onboarded {
                    self.open_settings(target); // the sign-in screen
                }
            }
        }
        self.last_settings_state = None;
        self.last_widget_state = None;
        self.render();
    }

    /// The license notice. When this build stops being usable for the signed-in account (trial over, never activated, the license
    /// moved to another Mac or was revoked, update period ended) the menu bar and the island say so, a notice is shown once and the
    /// account window opens on its License section. The license itself is enforced at one point: the entertainment window refuses
    /// to start (`account_ui::entertainment_locked`, called from `main`). Builds without license keys never get here.
    fn watch_license(&mut self, target: &EventLoopWindowTarget<Ev>) {
        let notice = self.account.license_notice();
        if notice.is_some() == self.license_locked {
            return;
        }
        self.license_locked = notice.is_some();
        match notice {
            Some((title, detail)) => {
                wp_info!("license: this build is not usable ({})", self.account.license_state().name());
                self.tracker.notice("ready", title.to_string(), detail.to_string());
                self.open_account(target);
            }
            None => wp_info!("license: usable ({})", self.account.license_state().name()),
        }
        self.last_widget_state = None;
        self.render();
    }

    /// Fetches the account's saved preferences on a worker thread; the answer comes back as `Ev::Prefs`.
    fn fetch_prefs(&self, id: String) {
        let Some(svc) = self.account.service() else { return };
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("wp-prefs-restore".into()).spawn(move || {
            let (data, ok) = match svc.fetch_preferences() {
                Ok(d) => (d, true),
                Err(e) => {
                    wp_warn!("saved preferences could not be fetched: {}", e.user_message());
                    (None, false)
                }
            };
            let _ = proxy.send_event(Ev::Prefs(id, data, ok));
        });
    }

    fn save_prefs(&mut self) {
        let Some(svc) = self.account.service() else { return };
        if self.last_account.is_none() {
            return;
        }
        let data = account_sync::synced_prefs(&self.settings);
        let _ = std::thread::Builder::new().name("wp-prefs-save".into()).spawn(move || {
            if let Err(e) = svc.save_preferences(&data) {
                wp_warn!("preferences could not be saved to the account: {}", e.user_message());
            }
        });
    }

    /// The saved preferences arrived after a sign-in: they replace this Mac's. A brand-new account has none yet, so this Mac's are saved.
    fn on_prefs(&mut self, id: String, data: Option<Value>, ok: bool, target: &EventLoopWindowTarget<Ev>) {
        if self.last_account.as_deref() != Some(id.as_str()) || !ok {
            return;
        }
        // at startup this Mac's settings win over the saved ones (they are saved a moment after every change); the saved ones only
        // fill in when the account has none yet
        if std::mem::take(&mut self.prefs_startup) {
            if let Some(saved) = &data {
                if *saved != account_sync::synced_prefs(&self.settings) {
                    self.prefs_dirty = Some(Instant::now()); // this Mac's win: save them to the account
                }
                return;
            }
        }
        match data {
            Some(saved) => {
                let patch = account_sync::restore_patch(&saved);
                wp_info!("restoring {} saved preferences", patch.len());
                self.prefs_applying = true;
                self.apply_settings_patch(&Value::Object(patch), target);
                self.prefs_applying = false;
            }
            None => self.save_prefs(),
        }
    }

    /// Hover without WebKit's help. The widget window is non-focusable and the app is an accessory app, so WKWebView does not reliably get
    /// `pointerenter` / `pointerleave` for it. Every 50 ms (`Ev::Pointer`) this reads the global mouse position and, while the pointer is
    /// over the widget window (and once when it leaves), hands it to the page as window coordinates (`wpWidget.pointer(x, y)`); the page
    /// decides what is the shell and runs the same peek / expand / collapse code as for DOM events. Nothing runs while the pointer is
    /// away from the widget, so an idle Mac does no page work.
    fn on_pointer(&mut self) {
        let Some(w) = self.widget.as_ref().filter(|w| w.shown) else { return };
        let Some((cx, cy)) = platform::cursor_logical() else { return };
        if (cx, cy) == self.last_pointer {
            return;
        }
        self.last_pointer = (cx, cy);
        let scale = w.window.scale_factor();
        let (Ok(pos), size) = (w.window.outer_position(), w.window.outer_size()) else { return };
        let (pos, size) = (pos.to_logical::<f64>(scale), size.to_logical::<f64>(scale));
        let (inside, rx, ry) = placement::pointer_in_window((cx, cy), (pos.x, pos.y), (size.width, size.height), 1.0);
        if inside {
            let _ = w.webview.evaluate_script(&format!("window.wpWidget&&wpWidget.pointer({:.1},{:.1})", rx, ry));
        } else if self.pointer_in_window {
            let _ = w.webview.evaluate_script("window.wpWidget&&wpWidget.pointer(-1,-1)");
        }
        self.pointer_in_window = inside;
    }

    /// Opens one entertainment site in its own window (the setup guide uses this so the user can sign in to it).
    fn open_site(&mut self, key: &str) {
        if !waitplay_core::settings::SITE_KEYS.contains(&key) {
            wp_warn!("refused to open unknown site {:?}", key);
            return;
        }
        self.logins.pause();
        let Ok(exe) = std::env::current_exe() else { return };
        if let Err(e) = process::spawn_detached(&exe, &["--game".to_string(), format!("--site={}", key)]) {
            wp_error!("could not open {}: {}", key, e);
            self.problem("entertainment", "error", "The entertainment window could not be started.", &e.to_string());
        } else {
            self.clear_problem("entertainment");
        }
    }

    /// The settings window opens large (1380 x 850) so every page fits without scrolling, but never larger than 92% of the display.
    fn settings_default_size(&self) -> LogicalSize<f64> {
        let screens = if self.screens.is_empty() { platform::screens() } else { self.screens.clone() };
        let idx = platform::cursor_logical().and_then(|(x, y)| placement::screen_at(&screens, x, y)).unwrap_or(0);
        match screens.get(idx) {
            Some(s) => LogicalSize::new(1380.0_f64.min(s.work.w * 0.92), 850.0_f64.min(s.work.h * 0.92)),
            None => LogicalSize::new(1380.0, 850.0),
        }
    }

    fn toggle_automation(&mut self) {
        if self.account_gate() {
            return;
        }
        let on = state::toggle();
        self.rt.enabled = on;
        wp_info!("automation {}", if on { "enabled" } else { "disabled" });
        let _ = std::thread::Builder::new().name("wp-post-state".into()).spawn(move || BridgeClient::new().post_state(on));
        if !on {
            signals::write_quit_signal(); // companions close for real, which flushes their cookies
        }
        self.render();
    }

    /// A click on "Jump to this session": brings the window (on a Mac the exact terminal tab or editor project) the agent runs in to the
    /// front. Off the UI thread, since on a Mac it runs a script.
    fn focus_session(&mut self, id: &str) {
        let Some(h) = self.island.handle(id) else { return };
        let (pid, cwd, tty, term_env, agent, jump_target) = (h.pid, h.cwd.clone(), h.tty.clone(), h.term_env.clone(), h.agent.clone(), h.jump_target.clone());
        let id = id.to_string();
        let _ = std::thread::Builder::new().name("wp-jump".into()).spawn(move || {
            if (pid != 0 || jump_target.is_some()) && platform::jump_to_session(pid, &cwd, &tty, &term_env, jump_target.as_ref()) {
                return;
            }
            // agents followed by a watcher (OMP, Codex, ...) report no process: bring up the window of that agent's program instead
            let w = platform::find_window_for_agent(&agent);
            if w != platform::NO_WINDOW {
                platform::focus_window(w);
            } else {
                wp_info!("jump: no window found for session {}", id);
            }
        });
    }

    /// "Send" in a reply box of the island: types the text into the terminal of the session (tmux, Ghostty, iTerm2, Terminal). Only
    /// called for a click or Enter in the page; the text is checked here again (the page is not trusted), and the delivery runs off
    /// the UI thread because it runs scripts.
    fn send_text(&mut self, id: &str, text: &str) {
        let text = match crate::text_send::sanitize(text) {
            Ok(t) => t,
            Err(why) => {
                wp_warn!("reply refused: {}", why);
                return;
            }
        };
        let Some(h) = self.island.handle(id).filter(|h| h.can_reply) else {
            wp_warn!("reply refused: session {} cannot be typed into", id);
            return;
        };
        let (pid, cwd, tty, term_env, jump_target) = (h.pid, h.cwd.clone(), h.tty.clone(), h.term_env.clone(), h.jump_target.clone());
        let (id, proxy) = (id.to_string(), self.proxy.clone());
        let _ = std::thread::Builder::new().name("wp-send-text".into()).spawn(move || {
            let ok = platform::send_text_to_session(pid, &cwd, &tty, &term_env, jump_target.as_ref(), &text);
            let _ = proxy.send_event(Ev::Reply(id, ok));
        });
    }

    /// The page learns whether its reply arrived (a box that could not deliver says so).
    fn on_reply(&mut self, id: &str, ok: bool) {
        if !ok {
            wp_warn!("reply to session {} could not be delivered", id);
        }
        if let Some(w) = self.widget.as_ref() {
            let _ = w.webview.evaluate_script(&format!("window.wpWidget&&wpWidget.replied({},{})", Value::from(id), ok));
        }
    }

    fn open_entertainment(&mut self, target: &EventLoopWindowTarget<Ev>) {
        if self.account_gate() {
            return;
        }
        if self.account.license_notice().is_some() {
            self.open_account(target); // the window would refuse to start (the license gate): show where to buy or activate instead
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        if let Err(e) = process::spawn_detached(&exe, &["--open".to_string()]) {
            wp_error!("could not open the entertainment window: {}", e);
            self.problem("entertainment", "error", "The entertainment window could not be started.", &e.to_string());
        } else {
            self.clear_problem("entertainment");
        }
    }

    /// "Hide entertainment" from the island. With agents running, the window steps aside for these prompts only (the same path as
    /// closing it with its own button: monitoring and the sessions are untouched, and it does not pop straight back); with none
    /// running, it closes.
    fn hide_entertainment(&mut self) {
        let ids: Vec<String> = self.rt.view.sessions.iter().filter(|r| r.act.active()).map(|r| r.id.clone()).collect();
        if ids.is_empty() {
            signals::write_quit_signal();
        } else {
            for id in &ids {
                signals::record_dismissal(id);
                signals::write_close_signal(id);
            }
        }
    }

    fn choose_sound(&self) {
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("wp-choose-sound".into()).spawn(move || {
            let script = "POSIX path of (choose file with prompt \"Choose a completion sound\" of type {\"public.audio\"})";
            let Ok(out) = std::process::Command::new("/usr/bin/osascript").args(["-e", script]).output() else { return };
            if !out.status.success() {
                return; // cancelled
            }
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            match sound::import_custom(std::path::Path::new(&path), &sound::custom_dir()) {
                Ok(name) => {
                    let _ = proxy.send_event(Ev::SoundChosen(Some(name)));
                }
                Err(e) => {
                    wp_warn!("custom sound: {}", e);
                    let _ = proxy.send_event(Ev::SoundChosen(None));
                }
            }
        });
    }

    fn on_sound_chosen(&mut self, file: Option<String>, target: &EventLoopWindowTarget<Ev>) {
        let Some(name) = file else {
            self.problem("custom-sound", "error", "That sound could not be used.", "Choose a WAV, AIFF, CAF, MP3 or M4A file smaller than 5 MB.");
            return;
        };
        self.clear_problem("custom-sound");
        self.apply_settings_patch(&json!({ "soundCustomFile": name, "soundName": "custom" }), target);
        sound::preview(&self.settings, sound::Cue::Completed);
    }

    fn send_insights(&self, range: &str, tz_min: i64) {
        let Some(range) = insights::Range::parse(range) else { return };
        let summary = insights::summarize(&insights::load(), now_ms(), range, tz_min.clamp(-840, 840) as i32);
        if let Some(w) = self.settings_win.as_ref() {
            let _ = w.webview.evaluate_script(&format!("window.wpInsights&&wpInsights({})", summary));
        }
    }

    fn sync_login_item(&mut self) {
        let Ok(exe) = std::env::current_exe() else { return };
        match login_item::sync(&home(), self.settings.launch_at_login, &exe) {
            Ok(true) => wp_info!("login item {}", if self.settings.launch_at_login { "installed" } else { "removed" }),
            Ok(false) => {}
            Err(e) => {
                wp_error!("login item: {}", e);
                self.problem("login-item", "error", "Launch at login could not be changed.", &e);
                return;
            }
        }
        self.clear_problem("login-item");
    }

    fn apply_settings_patch(&mut self, patch: &Value, target: &EventLoopWindowTarget<Ev>) {
        self.patch_settings(patch, Some(target));
    }

    /// Validates, saves and applies a settings patch. Without a `target` (the patch came from a worker thread) the windows are refreshed on
    /// the next tick.
    fn patch_settings(&mut self, patch: &Value, target: Option<&EventLoopWindowTarget<Ev>>) {
        let old = self.settings.clone();
        let rejected = self.settings.apply_patch(patch);
        if !rejected.is_empty() {
            wp_warn!("settings: rejected {:?}", rejected);
        }
        if self.settings == old {
            self.last_settings_state = None;
            self.render();
            return;
        }
        if !self.prefs_applying && self.last_account.is_some() {
            self.prefs_dirty = Some(Instant::now());
        }
        match self.settings.save() {
            Ok(()) => self.clear_problem("settings-save"),
            Err(e) => {
                wp_error!("settings could not be saved: {}", e);
                self.problem("settings-save", "error", "Settings could not be saved, so they will be lost on quit.", &e.to_string());
            }
        }
        if self.settings.launch_at_login != old.launch_at_login {
            self.sync_login_item();
        }
        if self.settings.appearance != old.appearance {
            let theme = theme_for(self.settings.appearance);
            if let Some(w) = self.widget.as_ref() {
                w.window.set_theme(theme);
            }
            if let Some(w) = self.settings_win.as_ref() {
                w.window.set_theme(theme);
            }
        }
        if self.settings.show_dock_icon != old.show_dock_icon {
            match target {
                Some(t) => t.set_activation_policy_at_runtime(if self.settings.show_dock_icon { ActivationPolicy::Regular } else { ActivationPolicy::Accessory }),
                None => self.window_refresh_pending = true,
            }
        }
        if self.settings.shortcuts != old.shortcuts {
            self.register_hotkeys();
        }
        if self.settings.language != old.language {
            self.update_language();
        }
        if self.settings.widget_display != old.widget_display {
            // another display was chosen: a dragged position belonged to the old one
            self.widget_anchor = None;
            save_widget_anchor(None);
            if let Some(w) = self.widget.as_mut() {
                w.screen_origin = None;
            }
            self.follow.reset();
            self.remember_display_title();
            self.refresh_widgets(target);
        }
        if self.settings.show_widget != old.show_widget || self.settings.widget_position != old.widget_position {
            self.refresh_widgets(target);
        }
        if self.settings.watchers != old.watchers {
            self.supervise();
        }
        self.last_widget_state = None;
        self.last_menu.clear();
        self.render();
    }

    // ── hook health, repair and the update check ────────────────────────────────────────────────────────────────────────

    /// Looks at every agent's connection now (see `hook_health`).
    fn refresh_health(&mut self) {
        let (home, hook_exe) = (home(), paths::sibling_exe("waitplay-hook"));
        let supervisor = &self.supervisor;
        let watcher_error = |id: &str| supervisor.watcher_error(id);
        let env = hook_health::Env { home: &home, hook_exe: &hook_exe, bridge_ok: self.rt.bridge_ok, watchers: &self.settings.watchers, watcher_error: &watcher_error };
        self.doctor.refresh(&env);
    }

    /// Every 30 s: look, and repair by itself what the user connected and an update or a move broke (unless switched off in Settings).
    fn health_tick(&mut self) {
        if !self.doctor.due() {
            return;
        }
        self.refresh_health();
        if self.settings.auto_repair_hooks {
            for id in self.doctor.plan_auto(now_ms()) {
                wp_info!("hook health: repairing {} by itself", id);
                self.repair_agent(&id);
            }
        }
    }

    fn repair_agent(&mut self, id: &str) {
        if self.doctor.needs_chmod(id) {
            if let Err(e) = hook_health::make_executable(&paths::sibling_exe("waitplay-hook")) {
                wp_warn!("{}", e);
            }
        }
        if self.doctor.needs_reconnect(id) {
            self.install_integration(id, true);
        } else {
            self.refresh_health();
        }
    }

    /// The Repair button: one agent, or (empty id) everything that can be repaired.
    fn repair_hooks(&mut self, agent: &str) {
        let ids = if agent.is_empty() { self.doctor.repairable_ids() } else { vec![agent.to_string()] };
        for id in ids {
            wp_info!("hook health: repairing {}", id);
            self.repair_agent(&id);
        }
        self.last_settings_state = None;
        self.render();
    }

    /// Sessions whose terminal is in front right now (`ForegroundTerminalSessionProbe`: the window, and on macOS the tab of Ghostty, Terminal.app
    /// and iTerm2): a finish the user is looking at is not announced (Open Island's setting).
    fn quiet_sessions(suppress: bool, handles: &HashMap<String, island_adapter::Handle>) -> std::collections::HashSet<String> {
        let fg = platform::foreground_window();
        if !suppress || fg == platform::NO_WINDOW {
            return Default::default();
        }
        let candidates: Vec<crate::foreground_probe::Candidate> = handles
            .iter()
            .map(|(id, h)| crate::foreground_probe::Candidate { id, target: h.jump_target.as_ref(), pid: h.pid, window_in_front: h.pid > 0 && platform::find_top_window_for_pid(h.pid) == fg })
            .collect();
        crate::foreground_probe::sessions_in_front(&candidates)
    }

    /// An update check: the automatic one (once a day, if the setting is on) or the button. The answer arrives as `Ev::Update`.
    fn check_updates(&mut self, manual: bool) {
        if let Some(s) = self.sparkle.as_ref() {
            if manual {
                s.check();
            }
            return;
        }
        let Some(etag) = self.updater.begin(manual, self.settings.update_checks, now_ms()) else { return };
        let proxy = self.proxy.clone();
        updater::fetch_async(etag, move |f| {
            let _ = proxy.send_event(Ev::Update(f));
        });
        self.last_settings_state = None;
        self.push_settings();
    }

    fn on_update(&mut self, fetched: Fetched) {
        if let Some(r) = self.updater.finish(fetched, now_ms()) {
            wp_info!("update check: {} is available", r.tag);
            if self.settings.notifications {
                self.tracker.notice("ready", format!("Vibe Play {} is available.", r.tag.trim_start_matches(['v', 'V'])), "Settings, About, has the release page.".into());
            }
        }
        self.last_settings_state = None;
        self.render();
    }

    fn install_integration(&mut self, id: &str, install: bool) {
        let Some(spec) = integrations::spec(id) else { return };
        let result = match spec.kind {
            integrations::Kind::ClaudeHooks => {
                let path = integrations::claude_settings_path(&home());
                if install {
                    let exe = paths::sibling_exe("waitplay-hook");
                    if exe.is_file() {
                        integrations::claude_install(&path, &exe).map(|()| usage::on_claude_connected(&path, &exe))
                    } else {
                        Err(format!("waitplay-hook was not found at {}", exe.display()))
                    }
                } else {
                    integrations::claude_remove(&path).map(|()| usage::on_claude_removed(&path))
                }
            }
            integrations::Kind::CodexHooks(_) => {
                // connecting Codex means its hooks (approve and deny) and its watcher (turns); disconnecting removes both
                crate::codex_install::apply(&home(), install, &paths::sibling_exe("waitplay-hook")).and_then(|()| {
                    let mut list = self.settings.watchers.clone();
                    list.retain(|w| w != id);
                    if install {
                        list.push(id.to_string());
                    }
                    self.settings.watchers = list;
                    self.settings.save().map_err(|e| e.to_string())
                })
            }
            integrations::Kind::PluginHooks(_) => {
                // connecting OpenCode means its plugin (reports, approve, deny, answer) and its watcher (until the plugin runs); disconnecting removes both
                crate::agent_hooks::apply(id, install, &home(), &paths::sibling_exe("waitplay-hook")).and_then(|()| {
                    let mut list = self.settings.watchers.clone();
                    list.retain(|w| w != id);
                    if install {
                        list.push(id.to_string());
                    }
                    self.settings.watchers = list;
                    self.settings.save().map_err(|e| e.to_string())
                })
            }
            integrations::Kind::Watcher(_) => {
                let mut list = self.settings.watchers.clone();
                list.retain(|w| w != id);
                if install {
                    list.push(id.to_string());
                }
                self.settings.watchers = list;
                self.settings.save().map_err(|e| e.to_string())
            }
            integrations::Kind::Hooks => crate::agent_hooks::apply(id, install, &home(), &paths::sibling_exe("waitplay-hook")),
            integrations::Kind::Manual(_) => Err("This agent is connected by hand.".into()),
        };
        let pid = format!("integration-action-{}", id);
        match result {
            Ok(()) => {
                wp_info!("{} {}", id, if install { "connected" } else { "disconnected" });
                self.doctor.record(id, install);
                self.clear_problem(&pid);
                self.supervise();
            }
            Err(e) => {
                wp_error!("{} {}: {}", if install { "installing" } else { "removing" }, id, e);
                self.problem(&pid, "error", &format!("Could not {} {}.", if install { "connect" } else { "disconnect" }, spec.name), &e);
            }
        }
        self.refresh_health();
        self.last_settings_state = None;
        self.render();
    }

    fn on_settings_ipc(&mut self, body: &str, target: &EventLoopWindowTarget<Ev>) {
        let Ok(v) = serde_json::from_str::<Value>(body) else { return };
        let str_of = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let kind = str_of("t");
        if self.with_admin(|a, app| a.ipc(app, &kind, &v)).unwrap_or(false) {
            return;
        }
        match kind.as_str() {
            "ready" => {
                self.refresh_health();
                self.last_settings_state = None;
                self.push_settings();
            }
            "set" => {
                if let Some(patch) = v.get("patch") {
                    self.apply_settings_patch(patch, target);
                }
            }
            "toggleAutomation" => self.toggle_automation(),
            "openUrl" => {
                let url = str_of("url");
                if url == WEBSITE || url == SUPPORT {
                    open_with_system(&url);
                } else {
                    wp_warn!("refused to open {:?}", url);
                }
            }
            "openSystemSettings" => match permissions::pane_url(&str_of("pane")) {
                Some(url) => open_with_system(url),
                None => wp_warn!("unknown settings pane {:?}", str_of("pane")),
            },
            "installIntegration" => self.install_integration(&str_of("agent"), true),
            "removeIntegration" => self.install_integration(&str_of("agent"), false),
            "usageRefresh" => {
                usage::refresh();
                self.last_settings_state = None;
                self.push_settings();
            }
            "usageDisable" => {
                match usage::disable_claude() {
                    Ok(()) => self.clear_problem("usage-disable"),
                    Err(e) => self.problem("usage-disable", "error", "Could not disconnect Claude Code's usage numbers.", &e),
                }
                self.last_settings_state = None;
                self.push_settings();
            }
            "usageEnable" => {
                match usage::enable_claude() {
                    Ok(_) => self.clear_problem("usage-enable"),
                    Err(e) => self.problem("usage-enable", "error", "Could not connect Claude Code's usage numbers.", &e),
                }
                self.last_settings_state = None;
                self.push_settings();
            }
            "revealLogs" => {
                let path = crate::logging::log_path();
                if !path.exists() {
                    wp_info!("log file requested");
                }
                let _ = std::process::Command::new("/usr/bin/open").arg("-R").arg(&path).spawn().map(|mut c| std::thread::spawn(move || c.wait()));
            }
            "checkUpdates" => self.check_updates(true),
            "openUpdate" => {
                // the page comes from the validated release (or the project's releases list), never from the settings page
                open_with_system(&self.updater.page_url());
            }
            "checkHealth" => {
                self.refresh_health();
                self.last_settings_state = None;
                self.push_settings();
            }
            "repairHooks" => self.repair_hooks(&str_of("agent")),
            "openEntertainment" => self.open_entertainment(target),
            "openAccount" => self.open_account(target),
            "setName" | "signOut" | "signOutOthers" | "revokeDevice" => self.on_account_ipc(body),
            "openSite" => self.open_site(&str_of("key")),
            "watchLogins" => {
                self.watch_logins = v.get("on").and_then(Value::as_bool).unwrap_or(false);
                if self.watch_logins {
                    self.login_state = self.logins.state();
                    self.push_settings();
                }
            }
            "logoutSite" => {
                self.logins.log_out(&str_of("key"));
                self.login_state = self.logins.state();
                self.push_settings();
            }
            "finishOnboarding" => {
                self.onboarded = true;
                // Vibe Play runs in the background from the moment the Mac starts, so automation never waits for someone to open it
                self.apply_settings_patch(&json!({ "launchAtLogin": true }), target);
                account_sync::save_onboarded(true);
                self.last_settings_state = None;
                self.push_settings();
            }
            "restartOnboarding" => {
                self.onboarded = false;
                account_sync::save_onboarded(false);
                self.last_settings_state = None;
                self.push_settings();
            }
            "drag" => {
                if let Some(w) = self.settings_win.as_ref() {
                    let _ = w.window.drag_window();
                }
            }
            "zoom" => {
                if let Some(w) = self.settings_win.as_ref() {
                    w.window.set_maximized(!w.window.is_maximized());
                }
            }
            "insights" => self.send_insights(&str_of("range"), v.get("tz").and_then(Value::as_i64).unwrap_or(0)),
            "recent" => {
                let summary = insights::recent(&insights::load(), 10);
                if let Some(w) = self.settings_win.as_ref() {
                    let _ = w.webview.evaluate_script(&format!("window.wpRecent&&wpRecent({})", summary));
                }
            }
            "hideEntertainment" => self.hide_entertainment(),
            "previewSound" => sound::preview(&self.settings, sound::cue_named(&str_of("cue"))),
            "chooseSound" => self.choose_sound(),
            "islandDebug" => {
                self.configure_island();
                self.island.on_ipc(&json!({ "t": "debug", "scenario": str_of("scenario") }), now_ms());
            }
            "removeSound" => {
                sound::remove_custom();
                self.clear_problem("custom-sound");
                let patch = if self.settings.sound_name == "custom" { json!({ "soundCustomFile": "", "soundName": "gentle" }) } else { json!({ "soundCustomFile": "" }) };
                self.apply_settings_patch(&patch, target);
            }
            "quit" => self.quitting = true,
            other => wp_warn!("settings page sent an unknown message {:?}", other),
        }
    }

    fn on_widget_ipc(&mut self, body: &str, target: &EventLoopWindowTarget<Ev>) {
        let Ok(v) = serde_json::from_str::<Value>(body) else { return };
        match v.get("t").and_then(Value::as_str).unwrap_or("") {
            "ready" => {
                self.last_widget_state = None;
                // test-only, and only in the separate `--features test-hooks` build the CI smoke test uses for its screenshots (it
                // cannot click): the page is asked to show its expanded panel. The shipped app does not contain this code.
                #[cfg(feature = "test-hooks")]
                if std::env::var_os("WAITPLAY_TEST_EXPAND_WIDGET").is_some() {
                    if let Some(w) = self.widget.as_ref() {
                        let _ = w.webview.evaluate_script("setTimeout(function(){window.wpWidget&&wpWidget.expand(true)},3500)");
                    }
                }
            }
            "size" => {
                let (w, h) = (v.get("w").and_then(Value::as_f64).unwrap_or(0.0), v.get("h").and_then(Value::as_f64).unwrap_or(0.0));
                if (40.0..=1000.0).contains(&w) && (20.0..=4000.0).contains(&h) {
                    if let Some(win) = self.widget.as_mut() {
                        win.size = Some((w.ceil(), h.ceil()));
                    }
                    self.place_widget();
                }
            }
            "platform" => {
                if let Some(key) = v.get("key").and_then(Value::as_str) {
                    if self.settings.platforms.get(key) == Some(true) {
                        self.apply_settings_patch(&json!({ "preferredPlatform": key }), target);
                    }
                }
            }
            "drag" => {
                if let Some(w) = self.widget.as_mut() {
                    if w.window.drag_window().is_ok() {
                        w.drag = Some((Instant::now(), Instant::now(), false));
                    }
                }
            }
            "toggle" => self.toggle_automation(),
            "openSettings" => self.open_settings(target),
            "menu" => {
                if let (Some(menu), Some(w)) = (self.menu.as_ref(), self.widget.as_ref()) {
                    // SAFETY: the pointer is the widget window's live NSView
                    unsafe {
                        menu.show_context_menu_for_nsview(w.window.ns_view() as *const c_void, None);
                    }
                }
            }
            "openEntertainment" => self.open_entertainment(target),
            "hideEntertainment" => self.hide_entertainment(),
            "haptic" => {
                if self.settings.haptic_feedback {
                    haptic_tap();
                }
            }
            "toggleMute" => {
                let muted = !self.settings.sound_muted;
                self.apply_settings_patch(&json!({ "soundMuted": muted }), target);
            }
            "dismissToast" => self.tracker.dismiss_toast(),
            "surface" | "pointer" | "showAll" | "openCard" | "approval" | "qform" | "debug" => {
                if let Some(d) = self.island.on_ipc(&v, now_ms()) {
                    self.answer_decision(d);
                }
            }
            "inputFocus" => {
                // typing needs the keyboard: the island window is not focusable otherwise, so it is while a text box has the focus
                if let Some(w) = self.widget.as_ref() {
                    let on = v.get("on").and_then(Value::as_bool).unwrap_or(false);
                    w.window.set_focusable(on);
                    if on {
                        w.window.set_focus();
                    }
                }
            }
            "focusSession" => {
                let id = v.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                self.island.coord.dismiss_for_jump();
                self.focus_session(&id);
            }
            "sendText" => {
                let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                self.send_text(&text("id"), &text("text"));
            }
            other => wp_warn!("widget page sent an unknown message {:?}", other),
        }
        self.render();
    }

    fn on_menu(&mut self, id: &str, target: &EventLoopWindowTarget<Ev>) {
        match id {
            "toggle" => self.toggle_automation(),
            "settings" => self.open_settings(target),
            "account" => self.open_account(target),
            "quit" => self.quitting = true,
            "widget" => {
                let show = !self.settings.show_widget;
                self.apply_settings_patch(&json!({ "showWidget": show }), target);
            }
            "open-entertainment" => self.open_entertainment(target),
            other => {
                if let Some(key) = other.strip_prefix("platform:") {
                    self.apply_settings_patch(&json!({ "preferredPlatform": key }), target);
                }
            }
        }
    }

    fn on_hotkey(&mut self, id: u32, target: &EventLoopWindowTarget<Ev>) {
        let action = self.registered.iter().find(|(hk, _)| hk.id() == id).map(|(_, a)| *a);
        match action {
            Some(HotkeyAction::ToggleAutomation) => self.toggle_automation(),
            Some(HotkeyAction::ToggleWidget) => {
                let show = !self.settings.show_widget;
                self.apply_settings_patch(&json!({ "showWidget": show }), target);
            }
            Some(HotkeyAction::Answer(key)) => {
                if let Some(m) = self.island.approval_ipc(key) {
                    if let Some(d) = self.island.on_ipc(&m, now_ms()) {
                        self.answer_decision(d);
                    }
                }
            }
            None => {}
        }
    }

    fn cleanup(&mut self) {
        wp_info!("quitting");
        let records = self.recorder.flush(now_ms());
        insights::append(&records);
        signals::write_quit_signal();
        self.supervisor.shutdown();
        self.account.close();
    }

    fn handle_window_event(&mut self, wid: WindowId, event: &WindowEvent) {
        if self.account.on_window_event(wid, event) {
            return;
        }
        if let WindowEvent::Moved(_) = event {
            if let Some(w) = self.widget.as_mut().filter(|w| w.window.id() == wid) {
                if let Some(drag) = w.drag.as_mut() {
                    *drag = (drag.0, Instant::now(), true);
                }
            }
        }
        if let WindowEvent::CloseRequested = event {
            if self.settings_win.as_ref().map_or(false, |w| w.window.id() == wid) {
                // closing frees the page; the next "Settings…" builds a fresh one
                self.settings_win = None;
                self.last_settings_state = None;
            }
        }
    }

    /// Runs `f` with the administration taken out of the app, so it can use the app as its host (the app's own state is not borrowed twice).
    /// While it is out, the settings page keeps the last admin state it was given.
    fn with_admin<R>(&mut self, f: impl FnOnce(&mut Admin, &mut App) -> R) -> Option<R> {
        let mut a = self.admin.take()?;
        let r = f(&mut a, self);
        if self.settings_win.is_some() {
            self.admin_cache = a.runtime_json(&*self);
        }
        self.admin = Some(a);
        Some(r)
    }

    /// The `admin` object of the settings page's runtime.
    fn admin_runtime(&self) -> Value {
        match self.admin.as_ref() {
            Some(a) => a.runtime_json(self),
            None => self.admin_cache.clone(),
        }
    }

    /// Open Island's display diagnostics (`OverlayPlacementDiagnostics`): the display the island is on, how it was found and how it is laid out
    /// there (Settings > Display reads `runtime.placement`: "Current Screen" is `targetDescription`, "Layout Mode" is `modeLabel`).
    fn placement_json(&self) -> Value {
        let screen = self.widget_screen();
        let notch = screen.as_ref().and_then(camera_notch);
        let profile = placement::island_profile(self.settings.widget_position, notch.is_some());
        let overlay = self.widget.as_ref().and_then(|w| {
            let scale = w.window.scale_factor();
            let (p, s) = (w.window.outer_position().ok()?.to_logical::<f64>(scale), w.window.outer_size().to_logical::<f64>(scale));
            Some(placement::LRect::new(p.x, p.y, s.width, s.height))
        });
        let d = placement::diagnostics(&self.settings.widget_display, &self.display_infos, &self.screens, self.widget_screen_index(), profile, notch.map(|(w, h)| Size { w, h }), overlay);
        placement::placement_json(d.as_ref(), profile)
    }

    /// The harness timeline (see `harness`): the moments the run reached for the first time.
    fn harness_milestones(&mut self) {
        if self.rt.bridge_ok && !self.bridge_noted {
            self.bridge_noted = true;
            if let Some(a) = self.admin.as_mut() {
                a.milestone("bridgeReady", None);
            }
        }
        if !self.presented && self.widget.as_ref().is_some_and(|w| w.shown) {
            self.presented = true;
            if let Some(a) = self.admin.as_mut() {
                a.milestone("overlayPresented", None);
            }
        }
    }

    /// Whether the harness lets the app start its bridge (a normal launch always does).
    fn bridge_wanted(&self) -> bool {
        self.admin.as_ref().and_then(|a| a.harness_config()).map_or(true, |c| c.should_start_bridge)
    }

    /// A window refresh that has to wait for the event loop's target (a patch that came from a worker thread).
    fn refresh_widgets(&mut self, target: Option<&EventLoopWindowTarget<Ev>>) {
        match target {
            Some(t) => self.refresh_widget_window(t),
            None => self.window_refresh_pending = true,
        }
    }

    /// The end of start-up for the harness: the island scenario (or opened island) the run asked for, and the milestone.
    fn finish_harness_start(&mut self) {
        let Some(config) = self.admin.as_ref().and_then(|a| a.harness_config()).cloned() else { return };
        let now = now_ms();
        if let Some(name) = config.scenario.as_deref() {
            match island_adapter::Scenario::from_name(name) {
                Some(sc) => {
                    self.configure_island();
                    self.island.set_debug(Some(sc), now);
                    if let Some(a) = self.admin.as_mut() {
                        a.milestone("scenarioLoaded", Some(sc.as_str()));
                    }
                }
                None => wp_warn!("harness: no island scenario named {:?}", name),
            }
        } else if config.present_overlay {
            self.island.on_ipc(&json!({ "t": "surface", "open": true, "reason": "click" }), now);
        }
        if let Some(a) = self.admin.as_mut() {
            a.milestone("bootstrapCompleted", None);
        }
        self.render();
    }
}

/// What the administration (see `admin`) can do in this app.
impl admin::Host for App {
    fn home(&self) -> PathBuf {
        home()
    }
    fn settings(&self) -> &Settings {
        &self.settings
    }
    fn state_json(&self) -> Value {
        self.settings_state()
    }
    fn agents_json(&self) -> Value {
        App::agents_json(self)
    }
    fn apply_patch(&mut self, patch: &Value) {
        self.patch_settings(patch, None);
    }
    fn install_integration(&mut self, id: &str, install: bool) {
        App::install_integration(self, id, install);
    }
    fn refresh_health(&mut self) {
        App::refresh_health(self);
    }
    fn problem(&mut self, id: &str, severity: &str, message: &str, hint: &str) {
        App::problem(self, id, severity, message, hint);
    }
    fn clear_problem(&mut self, id: &str) {
        App::clear_problem(self, id);
    }
    fn repaint(&mut self) {
        self.last_settings_state = None;
        self.push_settings();
    }
    fn reveal(&mut self, path: &std::path::Path) {
        // the file in Finder, or the folder it would be in
        let shown = if path.exists() { path.to_path_buf() } else { path.parent().map(std::path::Path::to_path_buf).unwrap_or_else(|| path.to_path_buf()) };
        let _ = std::process::Command::new("/usr/bin/open").arg("-R").arg(&shown).spawn().map(|mut c| std::thread::spawn(move || c.wait()));
    }
    fn windows_json(&self) -> Value {
        let one = |w: &Window| {
            let (p, s) = (w.outer_position().ok(), w.outer_size());
            json!({ "x": p.map(|p| p.x), "y": p.map(|p| p.y), "width": s.width, "height": s.height, "visible": w.is_visible() })
        };
        json!({ "widget": self.widget.as_ref().map(|w| one(&w.window)), "settings": self.settings_win.as_ref().map(|w| one(&w.window)) })
    }
    fn eval(&mut self, window: &str, script: &str) -> bool {
        let view = match window {
            "widget" => self.widget.as_ref().map(|w| &w.webview),
            "settings" => self.settings_win.as_ref().map(|w| &w.webview),
            _ => None,
        };
        view.is_some_and(|v| v.evaluate_script(script).is_ok())
    }
    fn settings_open(&self) -> bool {
        self.settings_win.is_some()
    }
    fn quit(&mut self) {
        self.quitting = true;
    }
}

fn build_menu(entries: &[Entry]) -> Result<Menu, tray_icon::menu::Error> {
    let menu = Menu::new();
    let mut counter = 0u32;
    for e in entries {
        match e {
            Entry::Separator => menu.append(&PredefinedMenuItem::separator())?,
            Entry::Item { id, text, enabled, checked } => {
                let id = if id.is_empty() {
                    counter += 1;
                    format!("label-{}", counter)
                } else {
                    id.clone()
                };
                match checked {
                    Some(on) => menu.append(&CheckMenuItem::with_id(id, text, *enabled, *on, None))?,
                    None => menu.append(&MenuItem::with_id(id, text, *enabled, None))?,
                }
            }
            Entry::Submenu { text, items } => {
                let sub = Submenu::new(text, true);
                for item in items {
                    match item {
                        Entry::Separator => sub.append(&PredefinedMenuItem::separator())?,
                        Entry::Item { id, text, enabled, checked } => match checked {
                            Some(on) => sub.append(&CheckMenuItem::with_id(id.clone(), text, *enabled, *on, None))?,
                            None => sub.append(&MenuItem::with_id(id.clone(), text, *enabled, None))?,
                        },
                        Entry::Submenu { .. } => {} // one level only
                    }
                }
                menu.append(&sub)?;
            }
        }
    }
    Ok(menu)
}

// ── "open settings" from a second launch ─────────────────────────────────────────────────────────────────────────────────

fn open_request_path() -> PathBuf {
    paths::signal_dir().join(".waitplay-open-settings")
}

fn open_request_pending() -> bool {
    let p = open_request_path();
    if p.exists() {
        let _ = std::fs::remove_file(&p);
        true
    } else {
        false
    }
}

fn request_open_settings() {
    let _ = paths::write_atomic(&open_request_path(), now_ms().to_string().as_bytes());
}

// ── entry point ──────────────────────────────────────────────────────────────────────────────────────────────────────────

pub fn run() -> Result<(), String> {
    crate::logging::init("app");
    let Some(_single) = crate::single_instance::acquire("app") else {
        // already running: ask it to show its settings, then leave
        request_open_settings();
        return Ok(());
    };

    let mut settings = Settings::load();
    // "Start automation automatically": Vibe Play opens switched on (or off) as the user chose
    state::set_enabled(settings.auto_start_automation);
    if settings.watchers.is_empty() && !Settings::path().exists() {
        settings.watchers = integrations::default_watchers();
        settings.appearance = Appearance::Light; // the cream Wispr-Flow look; "System" would turn it dark on a dark Mac
        let _ = settings.save();
    }

    let mut event_loop = EventLoopBuilder::<Ev>::with_user_event().build();
    event_loop.set_activation_policy(if settings.show_dock_icon { ActivationPolicy::Regular } else { ActivationPolicy::Accessory });
    let proxy = event_loop.create_proxy();

    platform::install_main_menu("Vibe Play");

    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let _ = menu_proxy.send_event(Ev::Menu(e.id().0.clone()));
    }));

    let ticker = proxy.clone();
    std::thread::Builder::new()
        .name("wp-tick".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(1));
            if ticker.send_event(Ev::Tick).is_err() {
                break;
            }
        })
        .map_err(|e| e.to_string())?;

    // the pointer feed for the widget's hover (see `App::on_pointer`): a cheap wake-up every 50 ms; the work is done only when the mouse moved
    let pointer = proxy.clone();
    std::thread::Builder::new()
        .name("wp-pointer".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(50));
            if pointer.send_event(Ev::Pointer).is_err() {
                break;
            }
        })
        .map_err(|e| e.to_string())?;

    let mut app = App::new(proxy, settings);
    event_loop.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => app.init(target),
            Event::UserEvent(Ev::Tick) => app.on_tick(target),
            Event::UserEvent(Ev::Sessions(body)) => app.on_sessions(body),
            Event::UserEvent(Ev::Permissions(body)) => app.on_permissions(body),
            Event::UserEvent(Ev::SoundChosen(file)) => app.on_sound_chosen(file, target),
            Event::UserEvent(Ev::Prefs(id, data, ok)) => app.on_prefs(id, data, ok, target),
            Event::UserEvent(Ev::Update(f)) => app.on_update(f),
            Event::UserEvent(Ev::Reply(id, ok)) => app.on_reply(&id, ok),
            Event::UserEvent(Ev::Pointer) => {
                app.follow_display();
                app.on_pointer();
            }
            Event::UserEvent(Ev::Ipc(Target::Settings, body)) => app.on_settings_ipc(&body, target),
            Event::UserEvent(Ev::Ipc(Target::Widget, body)) => app.on_widget_ipc(&body, target),
            Event::UserEvent(Ev::Ipc(Target::Account, body)) => app.on_account_ipc(&body),
            Event::UserEvent(Ev::Menu(id)) => app.on_menu(&id, target),
            Event::UserEvent(Ev::Hotkey(id)) => app.on_hotkey(id, target),
            Event::Reopen { .. } => app.open_settings(target),
            Event::WindowEvent { window_id, event, .. } => app.handle_window_event(window_id, &event),
            Event::LoopDestroyed => app.cleanup(),
            _ => {}
        }
        if app.quitting {
            app.quitting = false;
            *flow = ControlFlow::Exit;
        }
    });
}
