//! The Vibe Play tray application (Windows): one process that owns the tray icon and its menu, the floating widget, the settings
//! window, the global shortcuts and the helpers (bridge, agent watchers). Entertainment windows stay in their own companion
//! processes (`companion`), started by the agent hooks or by "Open Now". This is the counterpart of `mac/app.rs`.
//!
//! Threads: everything that touches a window runs on the main thread (this event loop). One ticker thread wakes the loop once per
//! second; bridge polls run on short-lived worker threads and report back through the event loop proxy, so the UI thread never
//! waits on I/O.

use super::menu_model::{self, Entry};
use super::native::{self, KillOnClose, NotchShape};
use super::status::{self, SessionsView, Status};
use super::{icons, integrations, login_item};
use crate::bridge_guard;
use crate::account_sync;
use crate::logins;
use crate::account_ui::{AccountUi, Notify};
use crate::placement::{self, Screen};
use waitplay_core::island_geometry::Profile;
use crate::approval_keys;
use crate::pages;
use crate::island_adapter;
use waitplay_core::i18n::{self, Lang};
use crate::{platform, wp_error, wp_info, wp_warn};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Icon as WindowIcon, Theme, Window, WindowBuilder, WindowId};
use tray_icon::menu::{CheckMenuItem, ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use waitplay_core::insights;
use waitplay_core::settings::{Appearance, Settings};
use waitplay_core::{companion_state, now_ms, paths, process, signals, state, BridgeClient};

use crate::island::{self, Act};
use crate::sound;
use crate::usage;
use crate::hook_health;
use crate::admin::{self, Admin};
use crate::updater;
use waitplay_core::update::Fetched;
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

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

/// What the two UI webviews run with: a trimmed-down browser (no background services); both windows share one browser process.
const UI_BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,OptimizationHints,MediaRouter \
    --renderer-process-limit=1 --disable-background-networking --disable-component-update --disable-breakpad --no-pings \
    --disable-extensions --disable-sync";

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
    /// One step of the widget's shape animation (the generation says which animation it belongs to).
    Morph(u64),
    /// The pointer feed: time to look at where the mouse is relative to the widget (see `on_pointer`).
    Pointer,
    /// The account's saved preferences, fetched on a worker thread after a sign-in: (account id, saved data or none, fetch worked).
    Prefs(String, Option<Value>, bool),
    /// The answer of the update check (a worker thread asked GitHub).
    Update(Fetched),
    /// A reply typed into the island was handed to the agent's terminal: (session id, delivered).
    Reply(String, bool),
    /// A jump that could not place the session exactly, with what the island says about it: (toast kind, title, text).
    JumpNotice(&'static str, String, String),
    /// What looking at an IDE window found for a waiting session: (session id, its permission prompt when one is readable).
    Probed(String, Option<crate::ide_approve::Prompt>),
    /// A choice pressed inside the IDE: (session id, outcome).
    Approved(String, Result<(), String>),
}

/// The shell's spring (stiffness 200, damping 26) as the step response the page's CSS easing uses: progress at 22 equal steps.
const SPRING: [f64; 23] = [0.0, 0.0764, 0.2312, 0.4002, 0.5535, 0.6797, 0.7774, 0.8497, 0.9014, 0.9371, 0.9611, 0.9769, 0.9868, 0.993, 0.9966, 0.9986, 0.9997, 1.0002, 1.0004, 1.0005, 1.0004, 1.0003, 1.0];

fn spring(t: f64) -> f64 {
    let p = t.clamp(0.0, 1.0) * (SPRING.len() - 1) as f64;
    let i = (p.floor() as usize).min(SPRING.len() - 2);
    SPRING[i] + (SPRING[i + 1] - SPRING[i]) * (p - i as f64)
}

/// The widget window's clip shape moving from one rectangle to another: x, y, w, h, radius, shoulder (CSS px, page coordinates).
#[derive(Clone, Copy)]
struct Morph {
    start: Instant,
    secs: f64,
    from: [f64; 6],
    to: [f64; 6],
    flat_top: bool,
}

// ── helpers ──────────────────────────────────────────────────────────────────────────────────────────────────────────────

fn widget_anchor_file() -> PathBuf {
    waitplay_core::paths::app_support_dir().join("widget-position.json")
}

fn load_widget_anchor() -> Option<(String, i32, i32)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(widget_anchor_file()).ok()?).ok()?;
    let corner = v.get("corner")?.as_str()?.to_string();
    if !matches!(corner.as_str(), "top-right" | "bottom-right" | "bottom-left") {
        return None;
    }
    Some((corner, i32::try_from(v.get("x")?.as_i64()?).ok()?, i32::try_from(v.get("y")?.as_i64()?).ok()?))
}

fn save_widget_anchor(a: Option<&(String, i32, i32)>) {
    match a {
        Some((c, x, y)) => {
            let _ = waitplay_core::paths::write_atomic(&widget_anchor_file(), json!({"corner": c, "x": x, "y": y}).to_string().as_bytes());
        }
        None => {
            let _ = std::fs::remove_file(widget_anchor_file());
        }
    }
}

/// The window origin (physical px) for a widget anchored at `anchor` (the corner it grows from), kept fully inside the work area of
/// the display that contains the anchor. `None` when no display contains it any more (monitor unplugged): the caller uses the corner.
fn origin_from_anchor(corner: &str, anchor: (i32, i32), size: (i32, i32), screens: &[Screen]) -> Option<(i32, i32)> {
    let ox = if corner.ends_with("right") {
        anchor.0 - size.0
    } else if corner.ends_with("center") {
        anchor.0 - size.0 / 2 // the notch grows and shrinks around its middle
    } else {
        anchor.0
    };
    let oy = if corner.starts_with("bottom") { anchor.1 - size.1 } else { anchor.1 };
    for s in screens {
        let (wx, wy) = platform::to_physical(s, s.work.x, s.work.y);
        let (ww, wh) = ((s.work.w * s.scale).round() as i32, (s.work.h * s.scale).round() as i32);
        // the anchor may sit exactly on the far edge of the work area
        if anchor.0 >= wx && anchor.0 <= wx + ww && anchor.1 >= wy && anchor.1 <= wy + wh {
            let x = if size.0 >= ww { wx } else { ox.clamp(wx, wx + ww - size.0) };
            let y = if size.1 >= wh { wy } else { oy.clamp(wy, wy + wh - size.1) };
            return Some((x, y));
        }
    }
    None
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

fn theme_for(a: Appearance) -> Option<Theme> {
    match a {
        Appearance::System => None,
        Appearance::Light => Some(Theme::Light),
        Appearance::Dark => Some(Theme::Dark),
    }
}

fn page_theme(a: Appearance) -> wry::Theme {
    match a {
        Appearance::System => wry::Theme::Auto,
        Appearance::Light => wry::Theme::Light,
        Appearance::Dark => wry::Theme::Dark,
    }
}


fn parse_hotkey(text: &str) -> Result<global_hotkey::hotkey::HotKey, String> {
    let hk: global_hotkey::hotkey::HotKey = text.parse().map_err(|e| format!("{}", e))?;
    if hk.mods.is_empty() {
        return Err("needs at least one modifier key".into());
    }
    Ok(hk)
}

/// The profile folder of the two UI webviews: separate from the companions' (their quit sequence ends their own browser trees and
/// must never touch these).
fn ui_profile_dir() -> PathBuf {
    if let Ok(over) = std::env::var("WAITPLAY_PROFILE_DIR") {
        if !over.trim().is_empty() {
            return PathBuf::from(over.trim()).join("app-ui");
        }
    }
    paths::app_support_dir().join("app-ui")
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

    fn start(&mut self, name: &str, exe: &std::path::Path, args: &[String], job: Option<&KillOnClose>) {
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
                if !job.map_or(false, |j| j.assign(&c)) {
                    wp_warn!("{} is not tied to this app's lifetime (job object unavailable)", name);
                }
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
    /// Every helper is assigned to it; closing it (quit or crash) ends them all.
    job: Option<KillOnClose>,
    /// The port is not looked at again before this (a probe costs a request, and a foreign listener stays foreign).
    bridge_check: Instant,
}

impl Supervisor {
    fn new() -> Supervisor {
        Supervisor { bridge: Helper::new(), watchers: HashMap::new(), job: KillOnClose::new(), bridge_check: Instant::now() }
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
                self.bridge.start("waitplay-bridge", &paths::sibling_exe("waitplay-bridge"), &[], self.job.as_ref());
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

    /// Runs exactly the wanted watchers (`(agent id, hook command)`), stops the others. The job object guarantees that no watcher of
    /// an earlier app instance is still running, so there is nothing to look for before starting one.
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
                h.start(cmd, &paths::sibling_exe("waitplay-hook"), &[cmd.to_string()], self.job.as_ref());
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
    shape: NotchShape,
    window: Window,
    /// The page's box in CSS px (the window is exactly this big).
    size: Option<(f64, f64)>,
    shown: bool,
    /// Physical origin of the display the widget lives on; follows display changes, falls back to the primary display.
    screen_origin: Option<(f64, f64)>,
    /// Last applied (x, y, w, h) in physical pixels.
    last_rect: Option<(i32, i32, u32, u32)>,
    /// The clip shape animation in progress, and the generation that tells its timer events from older ones.
    morph: Option<Morph>,
    morph_gen: u64,
    /// The user is moving the widget (native move loop); placement is paused until it ends.
    dragging: bool,
    moved: bool,
    drag_started: Instant,
    last_move: Instant,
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
    /// Where the user dragged the widget: (corner it is anchored to, anchor x, anchor y) in physical pixels. Cleared when the corner setting changes.
    widget_anchor: Option<(String, i32, i32)>,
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
    /// The language of the pages and the menu (the setting, with "System" resolved through Windows), and the displays that are connected.
    lang: Lang,
    display_infos: Vec<placement::DisplayInfo>,
    /// Moves a widget that follows the pointer (or the window in front) only once the other display has held for a few looks.
    follow: placement::FollowDebounce,
    follow_polls: u32,
    ticks: u64,
    polling: bool,
    polling_perms: bool,
    /// A fullscreen game, video or presentation is in front: the notch stays out of its way until it ends.
    fullscreen_busy: bool,
    last_widget_state: Option<Value>,
    last_settings_state: Option<String>,
    /// (id, severity, message, hint)
    problems: Vec<(String, String, String, String)>,
    /// The hook health check and repair (see `hook_health`), and the update check (see `updater`).
    doctor: hook_health::Doctor,
    updater: updater::Updater,
    /// The settings window's administration (see `admin`), and its last runtime state for while it is lent out to the app (`with_admin`).
    admin: Option<Admin>,
    admin_cache: Value,
    window_refresh_pending: bool,
    /// Harness milestones already recorded.
    bridge_noted: bool,
    presented: bool,
    quitting: bool,
    /// The setup guide has been finished or skipped (see [`onboarded_file`]).
    onboarded: bool,
    /// Entertainment sign-in check (see [`logins`]); only polled while the setup guide's sites page is on screen.
    logins: logins::Logins,
    watch_logins: bool,
    login_state: Option<std::collections::BTreeMap<&'static str, bool>>,
    /// The signed-in account (see [`App::watch_account`]), and the moment preferences last changed and still have to be saved to it.
    last_account: Option<String>,
    prefs_dirty: Option<Instant>,
    prefs_applying: bool,
    /// The next saved-preferences answer belongs to app startup, not to a sign-in.
    prefs_startup: bool,
    /// Where the pointer was at the last look (physical px), and whether it was inside the widget window then (see `on_pointer`).
    last_pointer: (i32, i32),
    pointer_in_window: bool,
    /// Grouped notifications and sound cues, from the session list.
    tracker: island::Tracker,
    /// The island's sessions, requests and open / close rules (see `island_adapter`).
    island: island_adapter::Host,
    /// The approvals that happen inside the agent's own app (Antigravity's prompt, see `ide_approve`).
    external: crate::ide_approve::Tracker,
    /// Timings of finished work for the Insights page (local only).
    recorder: insights::Recorder,
    throttle: sound::Throttle,
    /// When a new approval request or question last asked for the attention sound.
    last_request_cue_ms: i64,
    // after both windows: the webviews must drop before the browser profile they run in
    context: WebContext,
}

impl App {
    fn new(proxy: EventLoopProxy<Ev>, settings: Settings) -> App {
        let dir = ui_profile_dir();
        let _ = std::fs::create_dir_all(&dir);
        let lang = i18n::resolve(settings.language, &platform::system_language_tag());
        App {
            rt: Runtime { enabled: state::is_enabled(), ..Default::default() },
            settings,
            proxy,
            supervisor: Supervisor::new(),
            widget: None,
            settings_win: None,
            widget_anchor: load_widget_anchor(),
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
            fullscreen_busy: false,
            last_widget_state: None,
            last_settings_state: None,
            problems: Vec::new(),
            doctor: hook_health::Doctor::new(),
            updater: updater::Updater::new(),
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
            prefs_dirty: None,
            prefs_applying: false,
            prefs_startup: false,
            last_pointer: (i32::MIN, i32::MIN),
            pointer_in_window: false,
            tracker: island::Tracker::new(),
            island: island_adapter::Host::new(crate::jump::Os::Windows),
            external: crate::ide_approve::Tracker::new(),
            recorder: insights::Recorder::new(),
            throttle: sound::Throttle::default(),
            last_request_cue_ms: i64::MIN / 2,
            context: WebContext::new(Some(dir)),
        }
    }

    // ── start-up ────────────────────────────────────────────────────────────────────────────────────────────────────────

    fn init(&mut self, target: &EventLoopWindowTarget<Ev>) {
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
            // the browser profile of whoever is signed in, and no automation at all while nobody is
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
        let icon = match Icon::from_rgba(icons::app_icon_rgba(32), 32, 32) {
            Ok(i) => i,
            Err(e) => {
                wp_error!("tray icon: {}", e);
                self.problem("tray", "error", "The tray icon could not be created.", &e.to_string());
                return;
            }
        };
        // left click opens the interface (the settings window); right click shows the menu
        match TrayIconBuilder::new().with_icon(icon).with_tooltip("Vibe Play").with_menu_on_left_click(false).build() {
            Ok(t) => {
                wp_info!("tray icon created");
                self.tray = Some(t);
            }
            Err(e) => {
                wp_error!("tray icon: {}", e);
                self.problem("tray", "error", "The tray icon could not be created.", &e.to_string());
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
                errors[i] = Some("reserved for answering a permission card (Alt+Y, Alt+N, Alt+A, Alt+B)".into());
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
        let want = if self.fullscreen_busy { Vec::new() } else { self.island.approval_keys() };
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
        self.watch_account(target);
        if self.prefs_dirty.is_some_and(|t| t.elapsed() >= Duration::from_secs(3)) {
            self.prefs_dirty = None;
            self.save_prefs();
        }
        self.account.on_tick(&self.account_notify());
        // a second launch of the app (run from a shell, or the Start menu) asks this one to show its settings
        if open_request_pending() {
            self.open_settings(target);
        }
        if self.watch_logins && self.settings_win.is_some() && self.ticks % 2 == 0 {
            let now = self.logins.state();
            if now != self.login_state {
                self.login_state = now;
                self.push_settings();
            }
        }
        self.poll_permissions();
        self.health_tick();
        if std::mem::take(&mut self.window_refresh_pending) {
            self.refresh_widget_window(target);
        }
        self.with_admin(|a, app| a.tick(app));
        self.harness_milestones();
        if self.ticks == 15 || self.ticks % 3600 == 0 {
            self.check_updates(false);
        }
        // the monitor loop (agent processes, desktop apps, terminal probes) reports to the bridge for as long as the app runs, as Open Island's
        // `startMonitoringIfNeeded` does: process discovery is the source of session liveness, whether or not the island is on screen
        crate::process_monitor::on_tick(self.ticks);
        if self.ticks % REFRESH_EVERY == 0 {
            self.refresh_runtime(false);
            let busy = native::fullscreen_app_active();
            if busy != self.fullscreen_busy {
                self.fullscreen_busy = busy;
                wp_info!("fullscreen app {}: the widget is {}", if busy { "in front" } else { "gone" }, if busy { "hidden" } else { "shown again" });
                if let Some(w) = self.widget.as_ref().filter(|w| w.shown) {
                    w.window.set_visible(!busy);
                }
            }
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
        if self.rt.entertainment.is_some() {
            // the entertainment window sits in the widget's corner: keep the (expandable) widget above it
            if let Some(w) = self.widget.as_ref() {
                native::bring_to_top(w.window.hwnd());
            }
        }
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
        self.sync_external();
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
        // a prompt that Antigravity shows in its own window becomes a card of the island (once its buttons have been read)
        let ext = self.external.rows();
        let asking: std::collections::HashMap<String, String> = ext
            .iter()
            .filter(|(_, (x, _))| x["choices"].as_array().is_some_and(|c| c.len() > 1))
            .map(|(id, (x, _))| (id.clone(), x["prompt"].as_str().unwrap_or_default().to_string()))
            .collect();
        self.island.set_external(asking, now_ms(), &|_| std::collections::HashSet::new());
        let mut isl = self.island.state_json(now_ms(), &usage::view(), self.settings.show_codex_usage);
        island_adapter::apply_external(&mut isl, &ext);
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
        // Open Island's sizes for the profile the island has here (Windows has no camera notch: a top bar at the top centre, else a floating pill); the page draws with these
        let screen = self.widget_screen();
        let say = placement::Say {
            closed: &isl["closed"],
            title,
            active: matches!(st, Status::Working | Status::Entertainment | Status::Error),
            paused: st == Status::Paused,
            show_status: self.settings.widget_show_status,
            compact: self.settings.widget_compact,
        };
        let geo = placement::island_layout(self.settings.widget_position, screen.as_ref(), None, false, &say).json(isl["total"].as_u64().unwrap_or(0) as usize);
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
            "clip": true,
            "geo": geo,
            "since": view.working_since,
            "island": isl,
            "ent": { "state": ent.state, "text": ent.text, "hint": ent.hint },
            "entOpen": self.rt.entertainment.is_some(),
            "toast": toast,
            "muted": self.settings.sound_muted,
            "mascot": { "on": self.settings.mascot, "intensity": self.settings.mascot_intensity.as_str(), "idle": self.settings.mascot_idle, "pointer": self.settings.mascot_pointer, "reduce": self.settings.reduce_motion },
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
                            integrations::ClaudeState::NotConfigured => json!({"state": "notConfigured", "detail": if detected { "Hooks are not installed yet." } else { "Claude Code was not found on this PC." }, "canInstall": detected, "howTo": ""}),
                            integrations::ClaudeState::Outdated => json!({"state": "notConfigured", "detail": "The hooks point to an old Vibe Play location. Install to update them.", "canInstall": true, "howTo": ""}),
                            integrations::ClaudeState::Error(e) => json!({"state": "error", "detail": e, "canInstall": false, "howTo": ""}),
                        }
                    }
                    integrations::Kind::CodexHooks(_) => crate::codex_install::integration_json(
                        detected,
                        &crate::codex_install::codex_dir(&h),
                        &hook_exe,
                        "PC",
                        self.settings.watchers.iter().any(|w| w == a.id),
                        self.supervisor.watcher_error(a.id).as_deref(),
                    ),
                    integrations::Kind::PluginHooks(_) => crate::agent_hooks::opencode_integration_json(
                        detected,
                        &h,
                        &hook_exe,
                        "PC",
                        self.settings.watchers.iter().any(|w| w == a.id),
                        self.supervisor.watcher_error(a.id).as_deref(),
                    ),
                    integrations::Kind::Watcher(_) => {
                        let on = self.settings.watchers.iter().any(|w| w == a.id);
                        if !detected {
                            json!({"state": "notConfigured", "detail": format!("{} was not found on this PC.", a.name), "canInstall": false, "howTo": ""})
                        } else if let Some(e) = self.supervisor.watcher_error(a.id) {
                            json!({"state": "error", "detail": e, "canInstall": true, "howTo": ""})
                        } else if on {
                            json!({"state": "configured", "detail": "Vibe Play watches this agent while automation is on.", "canInstall": true, "howTo": ""})
                        } else {
                            json!({"state": "notConfigured", "detail": "The watcher is off.", "canInstall": true, "howTo": ""})
                        }
                    }
                    integrations::Kind::Hooks => crate::agent_hooks::integration_json(a.id, a.name, detected, &h, &hook_exe, "PC"),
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
                "shortcutErrors": { "toggleAutomation": self.shortcut_errors[0], "toggleWidget": self.shortcut_errors[1] },
                "version": VERSION,
                "build": BUILD,
                "logPath": crate::logging::log_path().display().to_string(),
                "website": WEBSITE,
                "supportUrl": SUPPORT,
                "update": self.updater.view(),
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
            .with_skip_taskbar(true)
            .with_undecorated_shadow(false)
            .with_theme(theme_for(self.settings.appearance))
            .with_inner_size(LogicalSize::new(364.0, 96.0))
            .build(target)
            .map_err(|e| format!("window: {}", e))?;
        let proxy = self.proxy.clone();
        let webview = WebViewBuilder::new_with_web_context(&mut self.context)
            .with_transparent(true)
            .with_background_color((0, 0, 0, 0))
            .with_focused(false)
            .with_html(pages::localized_page(&WIDGET_HTML.replace("/*@MASCOT@*/", MASCOT_JS), self.lang))
            .with_hotkeys_zoom(false)
            .with_browser_accelerator_keys(false)
            .with_default_context_menus(false)
            .with_theme(page_theme(self.settings.appearance))
            .with_additional_browser_args(UI_BROWSER_ARGS)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_navigation_handler(|url| crate::pages::stays_on_app_page(&url))
            .with_drag_drop_handler(|_| true)
            .with_ipc_handler(move |req| {
                let _ = proxy.send_event(Ev::Ipc(Target::Widget, req.into_body()));
            })
            .build(&window)
            .map_err(|e| format!("webview: {}", e))?;
        let shape = NotchShape::attach(window.hwnd());
        Ok(WidgetWin { webview, shape, window, size: None, shown: false, screen_origin: None, last_rect: None, morph: None, morph_gen: 0, dragging: false, moved: false, drag_started: Instant::now(), last_move: Instant::now() })
    }

    /// The display the widget is on, as an index into the display list; `None` before its first placement and once it was unplugged.
    fn widget_screen_index(&self) -> Option<usize> {
        let o = self.widget.as_ref()?.screen_origin?;
        self.screens.iter().position(|s| (s.frame.x, s.frame.y) == o)
    }

    fn pointer_display(&self) -> Option<usize> {
        platform::cursor_logical().and_then(|(x, y)| placement::screen_at(&self.screens, x, y))
    }

    /// The display the setting asks for right now: automatic, the main one, one chosen by id (unplugged: automatic), the one with the
    /// pointer or the one with the window in front.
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
        if !placement::follows(choice) || self.fullscreen_busy || !self.widget.as_ref().is_some_and(|w| w.shown && !w.dragging) {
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
            w.last_rect = None;
        }
        self.widget_anchor = None; // a dragged position belongs to the display it was dropped on
        save_widget_anchor(None);
        self.place_widget();
    }

    /// The picker's entries: every connected display, and the chosen one by its remembered name while it is unplugged.
    fn display_options(&self) -> Vec<placement::DisplayOption> {
        placement::display_options(&self.display_infos, &self.screens, &self.settings.widget_display, &self.settings.widget_display_title, true)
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

    /// Follows the language setting, and Windows' own language while the setting is "System": the menu and both pages change with it.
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

    /// A drag has ended when Windows stopped sending move events: remember where the widget now sits.
    fn finish_widget_drag(&mut self) {
        let pos = self.settings.widget_position;
        let Some(w) = self.widget.as_mut() else { return };
        if !w.dragging || w.drag_started.elapsed() < Duration::from_millis(500) || w.last_move.elapsed() < Duration::from_millis(400) {
            return;
        }
        w.dragging = false;
        if !std::mem::take(&mut w.moved) {
            return; // pressed and released without moving
        }
        let (p, s) = (w.window.outer_position(), w.window.outer_size());
        let (Ok(p), s) = (p, s) else { return };
        let (right, centre, bottom) = (pos.as_str().ends_with("right"), pos.as_str().ends_with("center"), pos.as_str().starts_with("bottom"));
        let ax = if right {
            p.x + s.width as i32
        } else if centre {
            p.x + s.width as i32 / 2
        } else {
            p.x
        };
        let ay = if bottom { p.y + s.height as i32 } else { p.y };
        w.last_rect = None;
        // the widget now belongs to the display it was dropped on
        let centre = ((p.x + s.width as i32 / 2) as f64, (p.y + s.height as i32 / 2) as f64);
        if let Some(sc) = placement::screen_at_physical(&self.screens, centre.0, centre.1).and_then(|i| self.screens.get(i)) {
            w.screen_origin = Some((sc.frame.x, sc.frame.y));
        }
        self.widget_anchor = Some((pos.as_str().to_string(), ax, ay));
        save_widget_anchor(self.widget_anchor.as_ref());
        self.place_widget();
    }

    fn place_widget(&mut self) {
        let Some(screen) = self.widget_screen() else { return };
        let pos = self.settings.widget_position;
        if self.widget_anchor.as_ref().map_or(false, |(c, _, _)| c != pos.as_str()) {
            self.widget_anchor = None; // the corner setting changed: back to that corner
            save_widget_anchor(None);
        }
        let anchor = self.widget_anchor.clone();
        let screens = self.screens.clone();
        let busy_now = self.fullscreen_busy;
        let Some(w) = self.widget.as_mut() else { return };
        if w.dragging {
            return;
        }
        let Some((cw, ch)) = w.size else { return }; // wait for the page's first size report
        // Top centre is a top bar (Windows has no camera notch): it hangs from the very top edge of the display, centred. The other positions are
        // floating pills in their corner.
        let profile = placement::island_profile(pos, false);
        let (x, y) = placement::island_origin(profile, &screen, (cw, ch), pos);
        let (mut px, mut py) = platform::to_physical(&screen, x, y);
        // a dragged pill stays where it was dropped; a top bar is fixed
        if let Some((corner, ax, ay)) = anchor.filter(|_| profile == Profile::Pill) {
            let sf = w.window.scale_factor();
            let (pw, ph) = ((cw * sf).ceil() as i32, (ch * sf).ceil() as i32);
            if let Some((ox, oy)) = origin_from_anchor(&corner, (ax, ay), (pw, ph), &screens) {
                (px, py) = (ox, oy);
            }
        }
        // moving can change the window's scale factor (another display), so size it after the move with the scale it has now
        w.window.set_outer_position(PhysicalPosition::new(px, py));
        let sf = w.window.scale_factor();
        let (pw, ph) = ((cw * sf).ceil() as u32, (ch * sf).ceil() as u32);
        if w.last_rect != Some((px, py, pw, ph)) {
            w.window.set_inner_size(PhysicalSize::new(pw, ph));
            w.last_rect = Some((px, py, pw, ph));
            native::bring_to_top(w.window.hwnd());
        }
        if !w.shown {
            if !busy_now {
                w.window.set_visible(true);
            }
            w.shown = true;
            wp_info!("widget shown {} at ({}, {}), {}x{} px", pos.as_str(), px, py, pw, ph);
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
        match self.account.open(target, Some(&mut self.context), notify, theme, |b| b.with_additional_browser_args(UI_BROWSER_ARGS).with_browser_accelerator_keys(false).with_default_context_menus(false)) {
            Ok(()) => {
                if !was_open {
                    wp_info!("account window opened");
                }
            }
            Err(e) => wp_error!("account window: {}", e),
        }
    }

    fn is_dark(&self, window: &Window) -> bool {
        match self.settings.appearance {
            Appearance::Dark => true,
            Appearance::Light => false,
            Appearance::System => window.theme() == Theme::Dark,
        }
    }

    fn create_settings(&mut self, target: &EventLoopWindowTarget<Ev>) -> Result<SettingsWin, String> {
        let icon = WindowIcon::from_rgba(icons::app_icon_rgba(64), 64, 64).ok();
        let window = WindowBuilder::new()
            .with_title("Vibe Play")
            .with_inner_size(self.settings_default_size())
            .with_min_inner_size(LogicalSize::new(760.0, 540.0))
            .with_resizable(true)
            .with_window_icon(icon)
            .with_theme(theme_for(self.settings.appearance))
            .with_visible(false)
            .build(target)
            .map_err(|e| format!("window: {}", e))?;
        native::style_frame(window.hwnd(), self.is_dark(&window));
        let proxy = self.proxy.clone();
        let webview = WebViewBuilder::new_with_web_context(&mut self.context)
            .with_html(pages::localized_page(SETTINGS_HTML, self.lang))
            .with_browser_accelerator_keys(false)
            .with_default_context_menus(false)
            .with_theme(page_theme(self.settings.appearance))
            .with_additional_browser_args(UI_BROWSER_ARGS)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_navigation_handler(|url| crate::pages::stays_on_app_page(&url))
            .with_drag_drop_handler(|_| true)
            .with_ipc_handler(move |req| {
                let _ = proxy.send_event(Ev::Ipc(Target::Settings, req.into_body()));
            })
            .build(&window)
            .map_err(|e| format!("webview: {}", e))?;
        self.center_on_pointer_screen(&window);
        window.set_visible(true);
        window.set_focus();
        Ok(SettingsWin { webview, window })
    }

    /// Centres `window` in the work area of the display under the pointer.
    fn center_on_pointer_screen(&self, window: &Window) {
        let screens = if self.screens.is_empty() { platform::screens() } else { self.screens.clone() };
        let idx = platform::cursor_logical().and_then(|(x, y)| placement::screen_at(&screens, x, y)).unwrap_or(0);
        let Some(s) = screens.get(idx) else { return };
        let (wx, wy) = platform::to_physical(s, s.work.x, s.work.y);
        let (ww, wh) = ((s.work.w * s.scale) as i32, (s.work.h * s.scale) as i32);
        let size = window.outer_size();
        let x = wx + ((ww - size.width as i32) / 2).max(0);
        let y = wy + ((wh - size.height as i32) / 2).max(0);
        window.set_outer_position(PhysicalPosition::new(x, y));
    }

    // ── actions ─────────────────────────────────────────────────────────────────────────────────────────────────────────

    /// Vibe Play needs an account: while this build has an account service and nobody is signed in, nothing runs and the settings
    /// window shows only the sign-in screen.
    fn account_gate(&self) -> bool {
        self.account.available() && self.account.user_id().is_none() && !account_sync::skip_account_gate()
    }

    /// Notices a sign-in, a sign-out or a switch to another account. The entertainment windows and the sign-in check hold the old
    /// account's browser profile, so they let go of it first; then the new account's profile and saved preferences take over.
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

    /// The settings that follow an account from PC to PC. Device-specific ones (start with Windows, the custom sound file, which agent
    /// watchers run) and anything secret stay out: no password, token or site login is ever saved to the account.
    fn synced_prefs(&self) -> Value {
        account_sync::synced_prefs(&self.settings)
    }

    fn save_prefs(&mut self) {
        let Some(svc) = self.account.service() else { return };
        if self.last_account.is_none() {
            return;
        }
        let data = self.synced_prefs();
        let _ = std::thread::Builder::new().name("wp-prefs-save".into()).spawn(move || {
            if let Err(e) = svc.save_preferences(&data) {
                wp_warn!("preferences could not be saved to the account: {}", e.user_message());
            }
        });
    }

    /// The saved preferences arrived after a sign-in: they replace this PC's. A brand-new account has none yet, so this PC's are saved.
    fn on_prefs(&mut self, id: String, data: Option<Value>, ok: bool, target: &EventLoopWindowTarget<Ev>) {
        if self.last_account.as_deref() != Some(id.as_str()) || !ok {
            return;
        }
        // at startup this PC's settings win over the saved ones (they are saved a moment after every change); the saved ones only
        // fill in when the account has none yet
        if std::mem::take(&mut self.prefs_startup) {
            if let Some(saved) = &data {
                if *saved != self.synced_prefs() {
                    self.prefs_dirty = Some(Instant::now()); // this PC's win: save them to the account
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

    /// The widget's clip follows the page's shell while it morphs. The page owns the picture (a CSS transition); this owns the window
    /// region, on its own 8 ms timer, with the same spring. It starts a frame late and the region is trimmed half a pixel inside the
    /// shell, so it is never larger than the shell: the window shows only fully drawn black pixels, never its transparent edge.
    fn start_morph(&mut self, from: [f64; 6], to: [f64; 6], ms: f64, flat_top: bool) {
        let proxy = self.proxy.clone();
        let Some(win) = self.widget.as_mut() else { return };
        win.morph_gen += 1;
        let gen = win.morph_gen;
        let scale = win.window.scale_factor();
        if ms <= 0.0 {
            win.morph = None;
            win.shape.set_shape(to[0], to[1], to[2], to[3], to[4], -0.5, flat_top, to[5], scale);
            return;
        }
        win.morph = Some(Morph { start: Instant::now() + Duration::from_millis(12), secs: ms / 1000.0, from, to, flat_top });
        win.shape.set_shape(from[0], from[1], from[2], from[3], from[4], -0.5, flat_top, from[5], scale);
        let _ = std::thread::Builder::new().name("wp-morph".into()).spawn(move || {
            let began = Instant::now();
            while began.elapsed() < Duration::from_millis(ms as u64 + 80) {
                std::thread::sleep(Duration::from_millis(8));
                if proxy.send_event(Ev::Morph(gen)).is_err() {
                    break;
                }
            }
        });
    }

    fn on_morph(&mut self, gen: u64) {
        let Some(win) = self.widget.as_mut() else { return };
        let Some(m) = win.morph.filter(|_| win.morph_gen == gen) else { return };
        let t = Instant::now().saturating_duration_since(m.start).as_secs_f64() / m.secs;
        let e = spring(t);
        let v: Vec<f64> = (0..6).map(|i| m.from[i] + (m.to[i] - m.from[i]) * e).collect();
        let scale = win.window.scale_factor();
        win.shape.set_shape(v[0], v[1], v[2], v[3], v[4].max(0.0), -0.5, m.flat_top, v[5].max(0.0), scale);
        if t >= 1.0 {
            win.morph = None;
            win.shape.set_shape(m.to[0], m.to[1], m.to[2], m.to[3], m.to[4], -0.5, m.flat_top, m.to[5], scale);
        }
    }

    /// Hover without relying on the page's own pointer events. The widget window is clipped to a region that Rust keeps resizing, and when
    /// that region changes under a stationary mouse the browser can report a stray "leave" that would collapse a panel the pointer is
    /// still on. Every 50 ms (`Ev::Pointer`) this reads the global mouse position and, while the pointer is over the widget window (and
    /// once when it leaves), hands it to the page as window coordinates (`wpWidget.pointer(x, y)`); the page decides what is the shell.
    fn on_pointer(&mut self) {
        if self.fullscreen_busy {
            return;
        }
        let Some(w) = self.widget.as_ref().filter(|w| w.shown) else { return };
        let (px, py) = platform::cursor_position();
        if (px, py) == self.last_pointer {
            return;
        }
        self.last_pointer = (px, py);
        let scale = w.window.scale_factor();
        let (Ok(pos), size) = (w.window.outer_position(), w.window.outer_size()) else { return };
        let (inside, rx, ry) = placement::pointer_in_window((px as f64, py as f64), (pos.x as f64, pos.y as f64), (size.width as f64, size.height as f64), scale);
        let (ww, wh) = (size.width as f64 / scale, size.height as f64 / scale);
        if inside != self.pointer_in_window {
            wp_info!("widget pointer {} at ({:.0}, {:.0}) in a {:.0}x{:.0} window", if inside { "entered" } else { "left" }, rx, ry, ww, wh);
        }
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

    /// A click on "Jump to this session": brings the exact place of the session to the front: its Windows Terminal tab (found by the
    /// agent's process or `WT_SESSION`, not by guessing a window), or the IDE window that has its folder open. Off the UI thread, since
    /// it reads the terminal's tab strip. A session that cannot be placed says so on the island instead of raising something else.
    fn focus_session(&mut self, id: &str) {
        let Some(h) = self.island.handle(id) else { return };
        let req = platform::JumpRequest { id: id.to_string(), agent: h.agent.clone(), pid: h.pid, cwd: h.cwd.clone(), term_env: h.term_env.clone(), target: h.jump_target.clone() };
        let (id, proxy) = (id.to_string(), self.proxy.clone());
        let _ = std::thread::Builder::new().name("wp-jump".into()).spawn(move || {
            let out = platform::jump_session(&req);
            match out.kind {
                platform::JumpKind::Exact => wp_info!("jump {}: {}", id, out.message),
                platform::JumpKind::Partial => {
                    wp_warn!("jump {}: {}", id, out.message);
                    let _ = proxy.send_event(Ev::JumpNotice("waiting", "Not sure which tab.".into(), out.message));
                }
                platform::JumpKind::Missing => {
                    wp_warn!("jump {}: {}", id, out.message);
                    let _ = proxy.send_event(Ev::JumpNotice("error", "No terminal found.".into(), out.message.trim_start_matches("No terminal found: ").to_string()));
                }
            }
        });
    }

    /// The island tells what a jump could not do.
    fn on_jump_notice(&mut self, kind: &'static str, title: String, body: String) {
        self.tracker.notice(kind, title, body);
        self.render();
    }

    /// "Send" in a reply box of the island: types the text into the terminal of the session. Only called for a click or Enter in the
    /// page; the text is checked here again (the page is not trusted), and the delivery runs off the UI thread because it waits for
    /// the terminal window.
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

    /// The Antigravity sessions waiting for the user are looked at in their IDE window (off the UI thread): what the prompt offers
    /// becomes the choices of their row (see `ide_approve`). Only while approving from the island is on.
    fn sync_external(&mut self) {
        let now = now_ms();
        let waiting: Vec<(String, String, String)> = if self.settings.approve_from_notch {
            self.rt
                .view
                .sessions
                .iter()
                .filter(|r| r.agent_id == crate::ide_approve::AGENT && r.act == Act::Waiting)
                .map(|r| (r.id.clone(), self.island.handle(&r.id).map(|h| h.cwd.clone()).unwrap_or_default(), r.prompt.clone()))
                .collect()
        } else {
            Vec::new()
        };
        let list: Vec<crate::ide_approve::Waiting> = waiting.iter().map(|(id, cwd, prompt)| crate::ide_approve::Waiting { id, cwd, prompt }).collect();
        for job in self.external.sync(now, &list) {
            let proxy = self.proxy.clone();
            let spawned = std::thread::Builder::new().name("wp-ide-look".into()).spawn({
                let job = job.clone();
                move || {
                    let prompt = crate::ide_approve::probe(&job.cwd);
                    let _ = proxy.send_event(Ev::Probed(job.id, prompt));
                }
            });
            if spawned.is_err() {
                self.external.on_probe(&job.id, now, None);
            }
        }
    }

    fn on_probed(&mut self, id: &str, prompt: Option<crate::ide_approve::Prompt>) {
        self.external.on_probe(id, now_ms(), prompt);
        self.render();
    }

    /// A button of an approval that happens inside another app (the IDE rows of the island). `open` only brings the IDE forward; the
    /// others press the prompt's own buttons on a worker thread and the row shows the outcome.
    fn external_approve(&mut self, id: &str, choice: &str, prompt_id: &str) {
        if choice == crate::ide_approve::OPEN {
            self.island.coord.dismiss_for_jump();
            self.focus_session(id);
            return;
        }
        let Some(job) = self.external.begin(id, choice, prompt_id) else { return };
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new().name("wp-ide-approve".into()).spawn({
            let job = job.clone();
            move || {
                let result = crate::ide_approve::approve(&job.cwd, &job.choice, &job.prompt);
                let _ = proxy.send_event(Ev::Approved(job.id, result));
            }
        });
        if spawned.is_err() {
            self.external.finish(&job.id, now_ms(), Err("Could not start the approval".into()));
        }
    }

    fn on_approved(&mut self, id: &str, result: Result<(), String>) {
        match &result {
            Ok(()) => wp_info!("approved {} inside its IDE", id),
            Err(why) => wp_warn!("approval of {} inside its IDE failed: {}", id, why),
        }
        self.external.finish(id, now_ms(), result);
        self.render();
    }

    fn open_entertainment(&mut self) {
        if self.account_gate() {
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

    /// A native "Open file" dialog (PowerShell, no extra dependency); only WAV plays through the Windows sound player.
    fn choose_sound(&self) {
        use std::os::windows::process::CommandExt;
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("wp-choose-sound".into()).spawn(move || {
            let script = "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'WAV sound (*.wav)|*.wav'; $d.Title = 'Choose a completion sound'; if ($d.ShowDialog() -eq 'OK') { [Console]::Out.Write($d.FileName) }";
            let Ok(out) = std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-STA", "-WindowStyle", "Hidden", "-Command", script]).creation_flags(0x0800_0000).output() else { return };
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if path.is_empty() {
                return; // cancelled
            }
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
            self.problem("custom-sound", "error", "That sound could not be used.", "Choose a WAV file smaller than 5 MB.");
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
        match login_item::sync(self.settings.launch_at_login, &exe) {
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

    fn apply_theme(&mut self) {
        let theme = theme_for(self.settings.appearance);
        let page = page_theme(self.settings.appearance);
        if let Some(w) = self.widget.as_ref() {
            w.window.set_theme(theme);
            let _ = w.webview.set_theme(page);
        }
        let dark = self.settings_win.as_ref().map(|w| self.is_dark(&w.window));
        if let Some(w) = self.settings_win.as_ref() {
            w.window.set_theme(theme);
            let _ = w.webview.set_theme(page);
        }
        if let (Some(w), Some(_)) = (self.settings_win.as_ref(), dark) {
            native::style_frame(w.window.hwnd(), self.is_dark(&w.window));
        }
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
        match self.settings.save() {
            Ok(()) => self.clear_problem("settings-save"),
            Err(e) => {
                wp_error!("settings could not be saved: {}", e);
                self.problem("settings-save", "error", "Settings could not be saved, so they will be lost on quit.", &e.to_string());
            }
        }
        if !self.prefs_applying && self.last_account.is_some() {
            self.prefs_dirty = Some(Instant::now());
        }
        if self.settings.launch_at_login != old.launch_at_login {
            self.sync_login_item();
        }
        if self.settings.appearance != old.appearance {
            self.apply_theme();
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
                w.last_rect = None;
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
            // only the two project links are ever opened, and as the constants of this file, never as text from the page
            "openUrl" => {
                let url = str_of("url");
                let known: Option<&'static str> = [WEBSITE, SUPPORT].into_iter().find(|u| *u == url);
                match known {
                    Some(u) => {
                        if let Err(e) = native::open_constant(u) {
                            wp_warn!("{}", e);
                        }
                    }
                    None => wp_warn!("refused to open {:?}", url),
                }
            }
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
                if let Err(e) = native::reveal_in_explorer(&crate::logging::log_path()) {
                    wp_warn!("{}", e);
                }
            }
            "checkUpdates" => self.check_updates(true),
            "openUpdate" => {
                // the page comes from the validated release (or the project's releases list), never from the settings page
                if let Err(e) = native::open_checked(&self.updater.page_url()) {
                    wp_warn!("{}", e);
                }
            }
            "checkHealth" => {
                self.refresh_health();
                self.last_settings_state = None;
                self.push_settings();
            }
            "repairHooks" => self.repair_hooks(&str_of("agent")),
            "openEntertainment" => self.open_entertainment(),
            "hideEntertainment" => self.hide_entertainment(),
            "insights" => self.send_insights(&str_of("range"), v.get("tz").and_then(Value::as_i64).unwrap_or(0)),
            "recent" => {
                let summary = insights::recent(&insights::load(), 10);
                if let Some(w) = self.settings_win.as_ref() {
                    let _ = w.webview.evaluate_script(&format!("window.wpRecent&&wpRecent({})", summary));
                }
            }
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
            "setName" | "signOut" | "signOutOthers" | "revokeDevice" => self.on_account_ipc(body),
            "openSite" => self.open_site(&str_of("key")),
            "finishOnboarding" => {
                self.onboarded = true;
                // Vibe Play runs in the background from the moment Windows starts, so automation never waits for someone to open it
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
            "openAccount" => self.open_account(target),
            "quit" => self.quitting = true,
            other => wp_warn!("settings page sent an unknown message {:?}", other),
        }
    }

    fn on_widget_ipc(&mut self, body: &str, target: &EventLoopWindowTarget<Ev>) {
        let Ok(v) = serde_json::from_str::<Value>(body) else { return };
        // the page names its message `t`; `type` is accepted too (the external approval of the IDE rows)
        match v.get("t").or_else(|| v.get("type")).and_then(Value::as_str).unwrap_or("") {
            "ready" => {
                self.last_widget_state = None;
                // test-only, and only in the separate `--features test-hooks` build the smoke test uses for its screenshots (it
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
            "drag" => {
                // the user pressed on the pill and moved: hand the pointer to Windows' own move loop (smooth, snaps like any window)
                if let Some(w) = self.widget.as_mut() {
                    if !w.dragging {
                        w.dragging = true;
                        w.moved = false;
                        w.drag_started = Instant::now();
                        w.last_move = Instant::now();
                        if w.window.drag_window().is_err() {
                            w.dragging = false;
                        }
                    }
                }
            }
            "morph" => {
                // the page's shell is about to move from one rectangle to another: the clip follows it on a timer of its own
                let n = |o: &Value, k: &str| o.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                let six = |o: &Value| [n(o, "x"), n(o, "y"), n(o, "w"), n(o, "h"), n(o, "r"), n(o, "f")];
                if let (Some(from), Some(to)) = (v.get("from"), v.get("to")) {
                    let ms = v.get("ms").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 2000.0);
                    self.start_morph(six(from), six(to), ms, v.get("ft").and_then(Value::as_bool).unwrap_or(false));
                }
            }
            "platform" => {
                if let Some(key) = v.get("key").and_then(Value::as_str) {
                    if self.settings.platforms.get(key) == Some(true) {
                        self.apply_settings_patch(&json!({ "preferredPlatform": key }), target);
                    }
                }
            }
            "toggle" => self.toggle_automation(),
            "openSettings" => self.open_settings(target),
            "menu" => {
                if let (Some(menu), Some(w)) = (self.menu.as_ref(), self.widget.as_ref()) {
                    // SAFETY: the handle is the widget window's live HWND
                    unsafe {
                        menu.show_context_menu_for_hwnd(w.window.hwnd(), None);
                    }
                }
            }
            "openEntertainment" => self.open_entertainment(),
            "hideEntertainment" => self.hide_entertainment(),
            "toggleMute" => {
                let muted = !self.settings.sound_muted;
                self.apply_settings_patch(&json!({ "soundMuted": muted }), target);
            }
            "dismissToast" => self.tracker.dismiss_toast(),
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
            "surface" | "pointer" | "showAll" | "openCard" | "approval" | "qform" | "debug" => {
                if let Some(d) = self.island.on_ipc(&v, now_ms()) {
                    self.answer_decision(d);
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
            "externalApprove" => {
                let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                let session = if v.get("session").is_some() { text("session") } else { text("id") };
                self.external_approve(&session, &text("choice"), &text("promptId"));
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
            "open-entertainment" => self.open_entertainment(),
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
        // windows first (their webviews drop before their window), then the tray icon so Windows removes it at once
        self.widget = None;
        self.settings_win = None;
        self.account.close();
        self.tray = None;
    }

    fn handle_window_event(&mut self, wid: WindowId, event: &WindowEvent) {
        if self.account.on_window_event(wid, event) {
            return;
        }
        if let WindowEvent::Moved(_) = event {
            if let Some(w) = self.widget.as_mut() {
                if w.window.id() == wid && w.dragging {
                    w.moved = true;
                    w.last_move = Instant::now();
                }
            }
        }
        match event {
            WindowEvent::CloseRequested => {
                if self.settings_win.as_ref().map_or(false, |w| w.window.id() == wid) {
                    // closing frees the page; the next "Settings…" builds a fresh one
                    self.settings_win = None;
                    self.last_settings_state = None;
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if self.widget.as_ref().map_or(false, |w| w.window.id() == wid) {
                    if let Some(w) = self.widget.as_mut() {
                        w.last_rect = None;
                    }
                    self.place_widget();
                }
            }
            WindowEvent::ThemeChanged(_) => {
                if let Some(w) = self.settings_win.as_ref() {
                    if w.window.id() == wid {
                        native::style_frame(w.window.hwnd(), self.is_dark(&w.window));
                    }
                }
            }
            _ => {}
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
        let profile = placement::island_profile(self.settings.widget_position, false);
        // the island's window in the screens' own convention: the corner in physical pixels, the size in logical points
        let overlay = self.widget.as_ref().and_then(|w| {
            let (p, s, sf) = (w.window.outer_position().ok()?, w.window.outer_size(), w.window.scale_factor());
            Some(placement::LRect::new(p.x as f64, p.y as f64, s.width as f64 / sf, s.height as f64 / sf))
        });
        let d = placement::diagnostics(&self.settings.widget_display, &self.display_infos, &self.screens, self.widget_screen_index(), profile, None, overlay);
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
        if let Err(e) = native::reveal_in_explorer(path) {
            wp_warn!("{}", e);
        }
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
        settings.appearance = Appearance::Light; // the cream Wispr-Flow look; "System" would turn it dark on a dark Windows
        settings.launch_at_login = true; // in the background from the first start; Settings > General can switch it off
        let _ = settings.save();
    }

    let mut event_loop = EventLoopBuilder::<Ev>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let _ = menu_proxy.send_event(Ev::Menu(e.id().0.clone()));
    }));

    let tray_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            let _ = tray_proxy.send_event(Ev::Menu("settings".into()));
        }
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
    event_loop.run_return(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => app.init(target),
            Event::UserEvent(Ev::Tick) => app.on_tick(target),
            Event::UserEvent(Ev::Sessions(body)) => app.on_sessions(body),
            Event::UserEvent(Ev::Permissions(body)) => app.on_permissions(body),
            Event::UserEvent(Ev::SoundChosen(file)) => app.on_sound_chosen(file, target),
            Event::UserEvent(Ev::Morph(gen)) => app.on_morph(gen),
            Event::UserEvent(Ev::Pointer) => {
                app.follow_display();
                app.on_pointer();
            }
            Event::UserEvent(Ev::Prefs(id, data, ok)) => app.on_prefs(id, data, ok, target),
            Event::UserEvent(Ev::Update(f)) => app.on_update(f),
            Event::UserEvent(Ev::Reply(id, ok)) => app.on_reply(&id, ok),
            Event::UserEvent(Ev::JumpNotice(kind, title, body)) => app.on_jump_notice(kind, title, body),
            Event::UserEvent(Ev::Probed(id, prompt)) => app.on_probed(&id, prompt),
            Event::UserEvent(Ev::Approved(id, result)) => app.on_approved(&id, result),
            Event::UserEvent(Ev::Ipc(Target::Settings, body)) => app.on_settings_ipc(&body, target),
            Event::UserEvent(Ev::Ipc(Target::Widget, body)) => app.on_widget_ipc(&body, target),
            Event::UserEvent(Ev::Ipc(Target::Account, body)) => app.on_account_ipc(&body),
            Event::UserEvent(Ev::Menu(id)) => app.on_menu(&id, target),
            Event::UserEvent(Ev::Hotkey(id)) => app.on_hotkey(id, target),
            Event::WindowEvent { window_id, event, .. } => app.handle_window_event(window_id, &event),
            Event::LoopDestroyed => app.cleanup(),
            _ => {}
        }
        if app.quitting {
            app.quitting = false;
            *flow = ControlFlow::Exit;
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placement::LRect;

    fn screen(x: f64, y: f64, w: f64, h: f64, scale: f64) -> Screen {
        Screen { frame: LRect::new(x, y, w, h), work: LRect::new(x, y, w, h - 40.0), scale }
    }

    #[test]
    fn a_dragged_widget_keeps_its_anchor_corner_and_stays_on_screen() {
        let screens = [screen(0.0, 0.0, 1920.0, 1080.0, 1.0)];
        // bottom-right anchored: the window grows up and to the left from the anchor
        assert_eq!(origin_from_anchor("bottom-right", (1000, 700), (364, 96), &screens), Some((636, 604)));
        assert_eq!(origin_from_anchor("bottom-right", (1000, 700), (340, 282), &screens), Some((660, 418)), "expanded: same anchor, bigger window");
        // top-left style corners grow down/right from the anchor
        assert_eq!(origin_from_anchor("top-right", (1000, 100), (340, 282), &screens), Some((660, 100)));
        assert_eq!(origin_from_anchor("bottom-left", (50, 700), (340, 282), &screens), Some((50, 418)));
        // an anchor near an edge never pushes the window off the usable area
        assert_eq!(origin_from_anchor("bottom-right", (200, 20), (340, 282), &screens), Some((0, 0)));
        assert_eq!(origin_from_anchor("top-right", (1900, 1030), (340, 282), &screens), Some((1900 - 340, 1040 - 282)));
    }

    #[test]
    fn an_anchor_on_a_missing_display_falls_back_to_the_corner() {
        let screens = [screen(0.0, 0.0, 1920.0, 1080.0, 1.0)];
        assert_eq!(origin_from_anchor("bottom-right", (3000, 500), (340, 96), &screens), None, "the second monitor was unplugged");
        assert_eq!(origin_from_anchor("bottom-right", (1000, 700), (340, 96), &[]), None);
    }

    #[test]
    fn the_anchor_belongs_to_the_display_it_was_dropped_on() {
        let screens = [screen(0.0, 0.0, 1920.0, 1080.0, 1.0), screen(1920.0, 0.0, 1280.0, 1024.0, 1.0)];
        assert_eq!(origin_from_anchor("bottom-right", (2500, 600), (340, 96), &screens), Some((2160, 504)));
    }
}
