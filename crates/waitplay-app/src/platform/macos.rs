//! macOS implementation of the platform contract (see `platform/mod.rs`).
//!
//! A `WindowId` on macOS is the PID of an application. macOS exposes no per-window id to other apps without the Screen Recording
//! permission, and Vibe Play does not need one: the companion shows while the application that hosts the agent's terminal is in
//! front. Nothing here needs Accessibility or Screen Recording: the frontmost application comes from `NSWorkspace`.
//!
//! Not provided on macOS (neutral answers, by design): terminal tab tracking and "typing in the terminal steps the window aside"
//! (both need the Accessibility permission, which Vibe Play does not ask for), window rectangles of other apps.

use super::{Rect, WindowId, NO_WINDOW};
use crate::placement::{LRect, Screen};
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplicationActivationOptions, NSApplicationActivationPolicy, NSRunningApplication, NSScreen, NSWorkspace};
use crate::jump;
use std::path::Path;
use std::time::Duration;
use std::process::Command;

pub fn current_pid() -> u32 {
    std::process::id()
}

fn running_app(pid: u32) -> Option<Retained<NSRunningApplication>> {
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid as libc::pid_t)
}

/// The application in front. `NO_WINDOW` when there is none.
pub fn foreground_window() -> WindowId {
    match NSWorkspace::sharedWorkspace().frontmostApplication() {
        Some(app) => {
            let pid = app.processIdentifier();
            if pid > 0 {
                pid as WindowId
            } else {
                NO_WINDOW
            }
        }
        None => NO_WINDOW,
    }
}

pub fn is_window(id: WindowId) -> bool {
    if id == NO_WINDOW || id > i32::MAX as u64 {
        return false;
    }
    // SAFETY: signal 0 only tests for existence; EPERM still means the process exists.
    let r = unsafe { libc::kill(id as libc::pid_t, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub fn is_minimized(_id: WindowId) -> bool {
    false
}

pub fn window_rect(_id: WindowId) -> Option<Rect> {
    None
}

pub fn window_pid(id: WindowId) -> u32 {
    if id <= u32::MAX as u64 {
        id as u32
    } else {
        0
    }
}

/// Brings that application to the front (the keyboard goes back to the user's terminal).
pub fn focus_window(id: WindowId) {
    if let Some(app) = running_app(window_pid(id)) {
        #[allow(deprecated)]
        let _ = app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows);
    }
}

/// Own windows are shown and hidden through tao on macOS.
pub fn show_window(_id: WindowId, _activate: bool) {}
pub fn hide_window(_id: WindowId) {}

fn ps_field(pid: u32, field: &str) -> Option<String> {
    let out = Command::new("/bin/ps").args(["-o", &format!("{}=", field), "-p", &pid.to_string()]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn exe_name_of(pid: u32) -> Option<String> {
    // `comm` is the full executable path on macOS
    let path = ps_field(pid, "comm")?;
    path.rsplit('/').next().map(str::to_string)
}

/// Our own process, or another Vibe Play process (the widget or a companion of another site).
pub fn is_waitplay_window(id: WindowId) -> bool {
    let pid = window_pid(id);
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    let me = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
    match (me, exe_name_of(pid)) {
        (Some(me), Some(other)) => me == other,
        _ => false,
    }
}

/// Another Vibe Play process has its companion on screen (so a shared browser must not be trimmed).
pub fn other_companion_visible() -> bool {
    let me = std::process::id();
    waitplay_core::companion_state::live().iter().any(|s| s.visible && s.pid != me)
}

pub fn parent_pid(pid: u32) -> u32 {
    ps_field(pid, "ppid").and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// `root` plus every descendant, from one `ps` snapshot.
pub fn process_tree(root: u32) -> Vec<u32> {
    let Ok(out) = Command::new("/bin/ps").args(["-axo", "pid=,ppid="]).output() else { return vec![root] };
    descendants(&String::from_utf8_lossy(&out.stdout), root)
}

pub(crate) fn descendants(ps_output: &str, root: u32) -> Vec<u32> {
    let pairs: Vec<(u32, u32)> = ps_output
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
        })
        .collect();
    let mut tree = vec![root];
    let mut i = 0;
    while i < tree.len() {
        let parent = tree[i];
        for (pid, ppid) in &pairs {
            if *ppid == parent && !tree.contains(pid) {
                tree.push(*pid);
            }
        }
        i += 1;
    }
    tree
}

/// The application that hosts the agent: `pid` or its nearest ancestor that is a regular (Dock-capable) application, so a hook
/// run by `zsh` inside Terminal.app, iTerm2 or VS Code resolves to that app. `NO_WINDOW` when there is none.
pub fn find_top_window_for_pid(pid: u32) -> WindowId {
    let mut cur = pid;
    for _ in 0..32 {
        if cur <= 1 {
            break;
        }
        if let Some(app) = running_app(cur) {
            if app.activationPolicy() == NSApplicationActivationPolicy::Regular {
                return cur as WindowId;
            }
        }
        let parent = parent_pid(cur);
        if parent == 0 || parent == cur {
            break;
        }
        cur = parent;
    }
    NO_WINDOW
}

pub fn find_window_for_agent(_agent_name: &str) -> WindowId {
    NO_WINDOW
}

/// The macOS half of a jump (see `jump.rs` for what is decided and why). `target` is the application the agent's process tree
/// leads to, `NO_WINDOW` when it leads to none (an agent under a tmux server).
struct MacHost {
    target: WindowId,
}

impl MacHost {
    fn open(&self, args: &[&str]) -> bool {
        Command::new("/usr/bin/open").args(args).status().map(|s| s.success()).unwrap_or(false)
    }
}

impl jump::Host for MacHost {
    fn run(&mut self, cmd: &jump::Cmd) -> Option<String> {
        let tool = jump::resolve_tool(jump::Os::Mac, cmd.tool)?;
        jump::run_capture(&tool, &cmd.args, Duration::from_secs(4))
    }

    fn applescript(&mut self, script: &str) -> Option<String> {
        jump::run_capture(Path::new("/usr/bin/osascript"), &["-e".to_string(), script.to_string()], Duration::from_secs(6))
    }

    fn open_folder(&mut self, host: &str, folder: &str) -> bool {
        self.open(&["-b", host, folder])
    }

    fn activate(&mut self, host: &str) -> bool {
        if self.target != NO_WINDOW {
            focus_window(self.target);
            return true;
        }
        !host.is_empty() && self.open(&["-b", host])
    }

    fn cmux(&mut self, socket: Option<&str>, surface: &str) -> bool {
        jump::cmux_focus(socket, surface)
    }

    /// The application that owns the terminal the device belongs to: from any process on the device up to a regular application.
    fn host_of_tty(&mut self, tty: &str) -> Option<String> {
        let bare = tty.strip_prefix("/dev/").unwrap_or(tty);
        let listing = jump::run_capture(Path::new("/bin/ps"), &["-t".to_string(), bare.to_string(), "-o".to_string(), "pid=".to_string()], Duration::from_secs(3))?;
        let window = listing.split_whitespace().filter_map(|p| p.parse::<u32>().ok()).map(find_top_window_for_pid).find(|w| *w != NO_WINDOW)?;
        self.target = window;
        running_app(window as u32).and_then(|a| a.bundleIdentifier()).map(|b| b.to_string())
    }
}

/// Brings the place of the agent running as `pid` to the front. The resolved `jump_target` goes to `jump_service::jump` first (the
/// port of Open Island's jump: AppleScript for Terminal / iTerm2 / Ghostty, tmux, Zellij, WezTerm, Warp, editors, ...); a session
/// without a target, or one the service could not place, falls to the plan based chain (see `jump::plan`): the exact tab, pane or
/// window of its terminal or editor where the terminal allows it, otherwise the hosting application. `false` when nothing could be
/// brought forward.
pub fn jump_to_session(pid: u32, cwd: &str, tty: &str, term_env: &waitplay_core::term_env::TermEnv, jump_target: Option<&waitplay_core::session_state::JumpTarget>) -> bool {
    if let Some(t) = jump_target {
        match crate::jump_service::jump(t) {
            Ok(done) => {
                crate::wp_info!("jump: {}", done);
                return true;
            }
            Err(e) => crate::wp_warn!("jump: {}", e),
        }
    }
    let target = find_top_window_for_pid(pid);
    let bundle = if target == NO_WINDOW { String::new() } else { running_app(target as u32).and_then(|a| a.bundleIdentifier()).map(|b| b.to_string()).unwrap_or_default() };
    jump::execute(jump::Os::Mac, term_env, cwd, tty, &bundle, &mut MacHost { target })
}

impl crate::text_send::Host for MacHost {
    fn run(&mut self, cmd: &jump::Cmd) -> Option<String> {
        let tool = jump::resolve_tool(jump::Os::Mac, cmd.tool)?;
        jump::run_capture(&tool, &cmd.args, Duration::from_secs(4))
    }

    fn applescript(&mut self, script: &str) -> Option<String> {
        jump::run_capture(Path::new("/usr/bin/osascript"), &["-e".to_string(), script.to_string()], Duration::from_secs(6))
    }

    /// Typing into the focused window is Windows only: a Mac terminal is reached through its own scripting or its multiplexer.
    fn keystrokes(&mut self, _keys: &[crate::text_send::Key]) -> bool {
        false
    }
}

/// Types `text` (an Enter after it) into the terminal of the agent running as `pid`: into its tmux pane, or the exact session of
/// Ghostty, iTerm2 or Terminal through their scripting (the first use asks for the Automation permission). `false` when it could not
/// be delivered.
pub fn send_text_to_session(pid: u32, _cwd: &str, tty: &str, term_env: &waitplay_core::term_env::TermEnv, _jump_target: Option<&waitplay_core::session_state::JumpTarget>, text: &str) -> bool {
    let target = find_top_window_for_pid(pid);
    let bundle = if target == NO_WINDOW { String::new() } else { running_app(target as u32).and_then(|a| a.bundleIdentifier()).map(|b| b.to_string()).unwrap_or_default() };
    crate::text_send::execute(jump::Os::Mac, term_env, tty, &bundle, text, &mut MacHost { target })
}

fn lrect(r: objc2_foundation::NSRect) -> LRect {
    LRect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

#[path = "macos_display.rs"]
mod macos_display;
pub use self::macos_display::{active_screen_index, display_infos, system_language_tag};

/// Every display in logical points with a top-left origin (primary display first). Main thread only; empty elsewhere.
pub fn screens() -> Vec<Screen> {
    let Some(mtm) = MainThreadMarker::new() else { return Vec::new() };
    let list = NSScreen::screens(mtm).to_vec();
    let primary_height = list.first().map(|s| s.frame().size.height).unwrap_or(0.0);
    // Cocoa measures y upwards from the bottom of the primary display; everything else here measures downwards from its top
    let flip = |r: LRect| LRect::new(r.x, primary_height - (r.y + r.h), r.w, r.h);
    list.iter().map(|s| Screen { frame: flip(lrect(s.frame())), work: flip(lrect(s.visibleFrame())), scale: s.backingScaleFactor() }).collect()
}

/// Size in points (width, height) of the camera notch of the display whose top-left corner is (`frame_x`, `frame_y`) in the
/// coordinates of [`screens`]; `None` for a display without one (external monitors, Macs before 2021, macOS before 12). The notch
/// is the strip the display reserves at the top (`safeAreaInsets.top`) and its width is what the two usable top areas leave free.
pub fn notch_size(frame_x: f64, frame_y: f64) -> Option<(f64, f64)> {
    use objc2::runtime::Bool;
    let mtm = MainThreadMarker::new()?;
    let list = NSScreen::screens(mtm).to_vec();
    let primary_height = list.first()?.frame().size.height;
    for s in list.iter() {
        let f = s.frame();
        let (x, y) = (f.origin.x, primary_height - (f.origin.y + f.size.height));
        if (x - frame_x).abs() > 1.0 || (y - frame_y).abs() > 1.0 {
            continue;
        }
        // SAFETY: a plain selector query on a live NSScreen; the three notch accessors below exist from macOS 12
        let known: Bool = unsafe { objc2::msg_send![&**s, respondsToSelector: objc2::sel!(auxiliaryTopLeftArea)] };
        if !known.as_bool() {
            return None;
        }
        let top = s.safeAreaInsets().top;
        if top <= 0.0 {
            return None;
        }
        let (left, right) = (s.auxiliaryTopLeftArea(), s.auxiliaryTopRightArea());
        let width = f.size.width - left.size.width - right.size.width;
        return if width > 20.0 { Some((width, top)) } else { None };
    }
    None
}

/// Primary display's usable area in physical pixels (the contract's unit).
pub fn work_area() -> Rect {
    match screens().first() {
        Some(s) => Rect {
            left: (s.work.x * s.scale).round() as i32,
            top: (s.work.y * s.scale).round() as i32,
            right: (s.work.right() * s.scale).round() as i32,
            bottom: (s.work.bottom() * s.scale).round() as i32,
        },
        None => Rect { left: 0, top: 0, right: 1440, bottom: 900 },
    }
}

pub fn cursor_position() -> (i32, i32) {
    (0, 0)
}

/// The mouse pointer in logical points with a top-left origin (the same space as [`screens`]). Main thread only.
pub fn cursor_logical() -> Option<(f64, f64)> {
    let primary_height = screens().first()?.frame.h;
    let p = objc2_app_kit::NSEvent::mouseLocation();
    Some((p.x, primary_height - p.y))
}

pub fn attach_parent_console() {}

/// Liquid glass behind a whole window: an `NSVisualEffectView` (real behind-window blur and vibrancy, follows light/dark, Reduce
/// Transparency and Increase Contrast by itself) filling the content view under the transparent header page; the opaque site view
/// covers the middle. The window itself must be non-opaque (tao's `with_transparent`). Main thread only.
pub fn fill_with_glass(content_view: *mut std::ffi::c_void) {
    use objc2_app_kit::{NSAutoresizingMaskOptions, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSView, NSWindowOrderingMode};
    let Some(mtm) = MainThreadMarker::new() else { return };
    if content_view.is_null() {
        return;
    }
    // SAFETY: tao hands out the window's live content view
    let content: &NSView = unsafe { &*(content_view as *const NSView) };
    let fx = NSVisualEffectView::initWithFrame(mtm.alloc(), content.bounds());
    fx.setMaterial(NSVisualEffectMaterial::Popover);
    fx.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    fx.setState(NSVisualEffectState::Active);
    fx.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    content.addSubview_positioned_relativeTo(&fx, NSWindowOrderingMode::Below, None);
}

/// Sets an `NSWindow`'s level (tao's always-on-top is the floating level; the widget sits above it so its expanded panel is never
/// covered by the entertainment window).
pub fn set_window_level(ns_window: *mut std::ffi::c_void, level: isize) {
    if ns_window.is_null() {
        return;
    }
    // SAFETY: tao hands out the window's live NSWindow; setLevel: takes an NSInteger
    unsafe {
        let w = ns_window as *mut objc2::runtime::AnyObject;
        let _: () = objc2::msg_send![w, setLevel: level];
    }
}

/// Lets the window appear over another app's full-screen space (a full-screen terminal or editor) and on every desktop, instead of
/// pulling the user back to the desktop it was opened on. tao's "visible on all workspaces" only sets the first of these.
pub fn allow_over_fullscreen(ns_window: *mut std::ffi::c_void) {
    if ns_window.is_null() {
        return;
    }
    const CAN_JOIN_ALL_SPACES: usize = 1 << 0;
    const FULL_SCREEN_AUXILIARY: usize = 1 << 8;
    // SAFETY: tao hands out the window's live NSWindow; collectionBehavior is an NSUInteger bit set
    unsafe {
        let w = ns_window as *mut objc2::runtime::AnyObject;
        let current: usize = objc2::msg_send![w, collectionBehavior];
        let _: () = objc2::msg_send![w, setCollectionBehavior: current | CAN_JOIN_ALL_SPACES | FULL_SCREEN_AUXILIARY];
    }
}

/// Apps the user works in with an agent: when one of these is full screen, Vibe Play's windows stay (that is exactly when the
/// entertainment window should open over it); a full-screen video, game or presentation still hides the widget.
fn is_work_app(owner: &str) -> bool {
    const NAMES: [&str; 20] = [
        "terminal", "iterm", "ghostty", "warp", "wezterm", "alacritty", "kitty", "hyper", "tabby", "tmux", "code", "cursor", "windsurf", "zed", "xcode", "intellij", "pycharm",
        "webstorm", "rustrover", "android studio",
    ];
    let lower = owner.to_lowercase();
    NAMES.iter().any(|n| lower.contains(n))
}

/// One on-screen window as the window server lists it (top-left coordinates, front to back).
#[derive(Clone, Debug, PartialEq)]
struct ListedWindow {
    owner: String,
    layer: i64,
    alpha: f64,
    rect: LRect,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *mut objc2_foundation::NSArray<objc2::runtime::AnyObject>;
}

/// Owner names and rectangles only: neither needs the Screen Recording permission (window titles and contents would).
fn on_screen_windows() -> Vec<ListedWindow> {
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSString;
    const ON_SCREEN_ONLY: u32 = 1;
    // SAFETY: the function returns a +1 CFArray of CFDictionaries, which are toll-free bridged to NSArray / NSDictionary
    let Some(list) = (unsafe { Retained::from_raw(CGWindowListCopyWindowInfo(ON_SCREEN_ONLY, 0)) }) else { return Vec::new() };
    let value = |w: &AnyObject, path: &str| -> Option<Retained<AnyObject>> {
        let path = NSString::from_str(path);
        // SAFETY: valueForKeyPath: on a dictionary returns nil for a missing key
        unsafe { objc2::msg_send![w, valueForKeyPath: &*path] }
    };
    // SAFETY: only ever called on the NSNumber values of the window dictionaries
    let number = |w: &AnyObject, path: &str| -> f64 { value(w, path).map_or(0.0, |v| unsafe { objc2::msg_send![&*v, doubleValue] }) };
    list.iter()
        .map(|w| ListedWindow {
            owner: value(&w, "kCGWindowOwnerName").and_then(|v| v.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_default(),
            layer: number(&w, "kCGWindowLayer") as i64,
            alpha: number(&w, "kCGWindowAlpha"),
            rect: LRect::new(
                number(&w, "kCGWindowBounds.X"),
                number(&w, "kCGWindowBounds.Y"),
                number(&w, "kCGWindowBounds.Width"),
                number(&w, "kCGWindowBounds.Height"),
            ),
        })
        .collect()
}

/// Whether the display with this frame is showing a full-screen app.
pub fn fullscreen_app_on(frame: LRect) -> bool {
    shows_fullscreen_app(&on_screen_windows(), frame)
}

/// The rule behind [`fullscreen_app_on`]. A full-screen space has neither the Dock nor the desktop picture on that display, and an
/// app window reaches from (just under) the top edge to the bottom edge over the whole width. A merely maximized window has the
/// desktop behind it, even when the Dock hides itself and the window reaches the bottom.
fn shows_fullscreen_app(windows: &[ListedWindow], frame: LRect) -> bool {
    const MENU_BAR_OR_NOTCH: f64 = 40.0;
    let near = |a: f64, b: f64| (a - b).abs() < 1.5;
    let spans_width = |w: &ListedWindow| near(w.rect.x, frame.x) && near(w.rect.w, frame.w);
    let desktop = windows.iter().any(|w| spans_width(w) && (w.owner == "Wallpaper" || (w.owner == "Dock" && w.rect.h >= frame.h - 1.5)));
    !desktop
        && windows.iter().any(|w| {
            w.layer == 0
                && w.alpha > 0.0
                && w.owner != "Vibe Play"
                && !is_work_app(&w.owner)
                && spans_width(w)
                && w.rect.y <= frame.y + MENU_BAR_OR_NOTCH
                && near(w.rect.bottom(), frame.bottom())
        })
}

#[cfg(test)]
mod fullscreen_tests {
    use super::*;

    fn w(owner: &str, layer: i64, alpha: f64, y: f64, h: f64) -> ListedWindow {
        ListedWindow { owner: owner.into(), layer, alpha, rect: LRect::new(0.0, y, 1470.0, h) }
    }
    const FRAME: LRect = LRect { x: 0.0, y: 0.0, w: 1470.0, h: 956.0 };

    // the three lists below are what a notched MacBook on macOS 27 reported
    #[test]
    fn a_normal_or_maximized_window_is_not_full_screen() {
        let desktop = [w("Dock", 20, 1.0, 0.0, 956.0), w("Wallpaper", -2147483625, 1.0, 0.0, 956.0)];
        for app in [w("Safari", 0, 1.0, 33.0, 840.0), w("Safari", 0, 1.0, 33.0, 843.0)] {
            assert!(!shows_fullscreen_app(&[desktop[0].clone(), app, desktop[1].clone()], FRAME));
        }
        // the Dock hides itself and the maximized window reaches the bottom: the desktop picture is still there
        assert!(!shows_fullscreen_app(&[w("Safari", 0, 1.0, 33.0, 923.0), desktop[1].clone()], FRAME));
    }

    #[test]
    fn a_full_screen_space_is_detected_per_display() {
        let list = [w("MenuBarAgent", 25, 1.0, 0.0, 33.0), w("Safari", 0, 0.0, 33.0, 32.0), w("Safari", 0, 1.0, 33.0, 923.0)];
        assert!(shows_fullscreen_app(&list, FRAME));
        assert!(!shows_fullscreen_app(&list, LRect::new(1470.0, 0.0, 1920.0, 1080.0)), "another display");
    }

    #[test]
    fn a_full_screen_terminal_or_editor_does_not_hide_the_widget_but_a_video_does() {
        for owner in ["Terminal", "iTerm2", "Ghostty", "Code", "Cursor", "Xcode"] {
            let list = [w("MenuBarAgent", 25, 1.0, 0.0, 33.0), w(owner, 0, 1.0, 33.0, 923.0)];
            assert!(!shows_fullscreen_app(&list, FRAME), "{owner}");
        }
        assert!(shows_fullscreen_app(&[w("QuickTime Player", 0, 1.0, 33.0, 923.0)], FRAME));
    }

    #[test]
    fn an_empty_list_or_our_own_window_never_counts() {
        assert!(!shows_fullscreen_app(&[], FRAME));
        assert!(!shows_fullscreen_app(&[w("Vibe Play", 0, 1.0, 0.0, 956.0)], FRAME));
    }
}

/// Before macOS 14 WebKit has no per-account data stores (wry then uses the default one), so every account shares the site logins.
pub fn shared_site_logins() -> bool {
    logins_are_shared_on(objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion().majorVersion)
}

fn logins_are_shared_on(major: isize) -> bool {
    major < 14
}

#[cfg(test)]
mod login_store_tests {
    #[test]
    fn only_macos_14_and_later_separate_the_site_logins() {
        assert!(super::logins_are_shared_on(11));
        assert!(super::logins_are_shared_on(13));
        assert!(!super::logins_are_shared_on(14));
        assert!(!super::logins_are_shared_on(27));
    }
}

pub mod memory {
    pub fn park(_browser_pid: u32) {}
    pub fn wake(_browser_pid: u32) {}
    pub fn trim_self() {}
}

/// Terminal tab tracking needs the Accessibility permission, which Vibe Play does not request.
pub struct TabTracker;

impl TabTracker {
    pub fn capture(_hwnd: WindowId) -> Option<TabTracker> {
        None
    }
    pub fn own_tab_selected(&mut self) -> Option<bool> {
        None
    }
    pub fn gone(&self) -> bool {
        false
    }
}

/// Input observation needs Accessibility / Input Monitoring: not requested, so the callback never fires.
pub struct InputWatcher;

impl InputWatcher {
    pub fn new(_on_interaction: impl Fn() + Send + Sync + 'static) -> InputWatcher {
        InputWatcher
    }
    pub fn set_target(&self, _hwnd: WindowId) {}
}

/// The macOS companion keeps polling; there is no foreground event source it needs.
pub struct ForegroundWatcher;

impl ForegroundWatcher {
    pub fn new(_on_change: impl Fn() + Send + Sync + 'static) -> ForegroundWatcher {
        ForegroundWatcher
    }
}

/// Standard application menu (Vibe Play, Edit, Window) so the usual shortcuts work inside the web pages: without an Edit menu
/// WKWebView ignores Cmd+C / Cmd+V / Cmd+A, and signing in to a site needs paste. Call once on the main thread.
pub fn install_main_menu(app_name: &str) {
    use tray_icon::menu::{Menu, PredefinedMenuItem, Submenu};
    let build = || -> Result<(Menu, Submenu), tray_icon::menu::Error> {
        let menu = Menu::new();
        let app = Submenu::with_items(
            app_name,
            true,
            &[
                &PredefinedMenuItem::hide(None),
                &PredefinedMenuItem::hide_others(None),
                &PredefinedMenuItem::show_all(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::quit(None),
            ],
        )?;
        let edit = Submenu::with_items(
            "Edit",
            true,
            &[
                &PredefinedMenuItem::undo(None),
                &PredefinedMenuItem::redo(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::cut(None),
                &PredefinedMenuItem::copy(None),
                &PredefinedMenuItem::paste(None),
                &PredefinedMenuItem::select_all(None),
            ],
        )?;
        let window = Submenu::with_items("Window", true, &[&PredefinedMenuItem::minimize(None), &PredefinedMenuItem::close_window(None)])?;
        menu.append_items(&[&app, &edit, &window])?;
        Ok((menu, window))
    };
    match build() {
        Ok((menu, window)) => {
            menu.init_for_nsapp();
            window.set_as_windows_menu_for_nsapp();
            // both must outlive the app
            std::mem::forget(window);
            std::mem::forget(menu);
        }
        Err(e) => eprintln!("waitplay: could not build the main menu: {}", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descendants_walks_the_whole_subtree_once() {
        let ps = "  1     0\n 10     1\n 11    10\n 12    10\n 13    11\n 99     1\ngarbage\n";
        let mut t = descendants(ps, 10);
        t.sort();
        assert_eq!(t, vec![10, 11, 12, 13]);
        assert_eq!(descendants(ps, 77), vec![77]);
    }

    #[test]
    fn own_process_is_a_waitplay_window_and_exists() {
        let me = std::process::id() as WindowId;
        assert!(is_window(me));
        assert!(is_waitplay_window(me));
        assert!(!is_window(NO_WINDOW));
        assert_eq!(window_pid(me), std::process::id());
    }

    #[test]
    fn parent_of_this_process_is_known() {
        assert!(parent_pid(std::process::id()) > 0);
    }
}
