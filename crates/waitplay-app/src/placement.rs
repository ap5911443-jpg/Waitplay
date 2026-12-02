#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
//! Where the floating widget and the entertainment window sit on a screen. Pure geometry in logical points with a TOP-LEFT origin
//! (y grows downwards), so every rule here is unit tested without a display.

use waitplay_core::island_geometry::{self as geometry, LayoutMode, Profile, Size};
use waitplay_core::settings::WidgetPosition;

/// A rectangle in logical points (the island geometry's own rectangle, so both modules speak the same type).
pub type LRect = geometry::Rect;

/// One display: its full frame, its usable area (menu bar and Dock excluded) and its backing scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub frame: LRect,
    pub work: LRect,
    pub scale: f64,
}


/// Top-left corner of a `size` window in the chosen corner (or, for the notch, the middle of the top edge) of `work`.
pub fn corner_origin(work: LRect, size: (f64, f64), pos: WidgetPosition, margin: f64) -> (f64, f64) {
    let left = work.x + margin;
    let right = work.right() - margin - size.0;
    let top = work.y + margin;
    let bottom = work.bottom() - margin - size.1;
    // never leave the usable area, even when the window is larger than it
    let centre = work.x + (work.w - size.0) / 2.0;
    let clamp = |v: f64, lo: f64, hi: f64| if hi < lo { lo } else { v.clamp(lo, hi) };
    let (x, y) = match pos {
        WidgetPosition::TopRight => (right, top),
        WidgetPosition::TopCenter => (centre, top),
        WidgetPosition::BottomRight => (right, bottom),
        WidgetPosition::BottomLeft => (left, bottom),
    };
    (clamp(x, work.x, work.right() - size.0), clamp(y, work.y, work.bottom() - size.1))
}

/// The point a dragged widget is remembered by: the corner (or top middle) of its window that stays put while the size changes.
pub fn anchor_of(pos: WidgetPosition, origin: (f64, f64), size: (f64, f64)) -> (f64, f64) {
    let x = match pos {
        WidgetPosition::TopRight | WidgetPosition::BottomRight => origin.0 + size.0,
        WidgetPosition::TopCenter => origin.0 + size.0 / 2.0,
        WidgetPosition::BottomLeft => origin.0,
    };
    let y = if matches!(pos, WidgetPosition::BottomRight | WidgetPosition::BottomLeft) { origin.1 + size.1 } else { origin.1 };
    (x, y)
}

/// The window origin for a widget remembered at `anchor`, kept inside the usable area of the display that contains the anchor.
/// `None` when no display contains it any more (monitor unplugged): the caller uses the corner.
pub fn origin_from_anchor(pos: WidgetPosition, anchor: (f64, f64), size: (f64, f64), screens: &[Screen]) -> Option<(f64, f64)> {
    // the anchor may sit exactly on the far edge of the usable area
    let work = screens.iter().map(|s| s.work).find(|w| anchor.0 >= w.x && anchor.0 <= w.right() && anchor.1 >= w.y && anchor.1 <= w.bottom())?;
    let offset = anchor_of(pos, (0.0, 0.0), size);
    let clamp = |v: f64, lo: f64, hi: f64| if hi < lo { lo } else { v.clamp(lo, hi) };
    Some((clamp(anchor.0 - offset.0, work.x, work.right() - size.0), clamp(anchor.1 - offset.1, work.y, work.bottom() - size.1)))
}

/// Where a global pointer is relative to a window, for the widget's hover feed: `cursor`, the window's top-left `origin` and its `size` are
/// in the same units (physical pixels on Windows, logical points on macOS), `scale` converts them to the page's CSS pixels. Returns
/// whether the pointer is over the window (with a 4 px margin, so a pointer on the very top edge of the screen still counts) and its
/// position in CSS pixels from the window's top-left.
pub fn pointer_in_window(cursor: (f64, f64), origin: (f64, f64), size: (f64, f64), scale: f64) -> (bool, f64, f64) {
    let (rx, ry) = ((cursor.0 - origin.0) / scale, (cursor.1 - origin.1) / scale);
    let (w, h) = (size.0 / scale, size.1 / scale);
    (rx >= -4.0 && ry >= -4.0 && rx <= w + 4.0 && ry <= h + 4.0, rx, ry)
}

/// The entertainment window: centred on the display under the pointer, 70% x 82% of the usable area (at least 480 x 420, at most
/// 1400 x 950, never larger than the area), the same on macOS and Windows. The widget floats above it.
pub fn centered_companion_rect(work: LRect) -> LRect {
    let w = (work.w * 0.70).clamp(480.0, 1400.0).min(work.w);
    let h = (work.h * 0.82).clamp(420.0, 950.0).min(work.h);
    LRect::new(work.x + (work.w - w) / 2.0, work.y + (work.h - h) / 2.0, w, h)
}

/// The screen a point is on; the first screen (the primary display) when it is on none (a display was unplugged).
pub fn screen_at(screens: &[Screen], px: f64, py: f64) -> Option<usize> {
    screens.iter().position(|s| s.frame.contains(px, py)).or(if screens.is_empty() { None } else { Some(0) })
}

// ── which display the widget is on ────────────────────────────────────────────────────────────────────────────────────────
// Open Island keeps a display preference (automatic or one display by a stable id) apart from the displays that are connected
// (`OverlayDisplayPreferencePolicy`, `OverlayDisplayResolver`): an unplugged display stays listed as "unavailable" and placement
// falls back to the display with the notch, else the main display, until it is back. Vibe Play adds the pointer's display and the
// display of the window in front as choices. The pure rules live here; the platform layer supplies `DisplayInfo` and the two probes.

/// What the platform layer knows about a display besides its geometry; one per [`Screen`], in the same order (primary first).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DisplayInfo {
    /// Stable across reconnects (macOS: the display UUID; Windows: the monitor's device interface path).
    pub id: String,
    pub name: String,
    /// The display has a camera notch (macOS only).
    pub notched: bool,
}

/// Open Island's automatic choice: the display with the camera notch, else the main display.
pub fn auto_display(infos: &[DisplayInfo]) -> Option<usize> {
    infos.iter().position(|d| d.notched).or(if infos.is_empty() { None } else { Some(0) })
}

/// The display for a choice (`auto`, `main`, `cursor`, `active`, or a display id), as an index into `infos`. `cursor` and `active` are
/// where the pointer and the window in front are now (`None`: unknown); a choice that cannot be satisfied (a display that is
/// unplugged, a window on no display) falls back to the automatic one.
pub fn resolve_display(choice: &str, infos: &[DisplayInfo], cursor: Option<usize>, active: Option<usize>) -> Option<usize> {
    let auto = auto_display(infos)?;
    let valid = |i: Option<usize>| i.filter(|&i| i < infos.len());
    Some(match choice {
        "auto" => auto,
        "main" => 0,
        "cursor" => valid(cursor).unwrap_or(auto),
        "active" => valid(active).or(valid(cursor)).unwrap_or(auto),
        id => infos.iter().position(|d| d.id == id).unwrap_or(auto),
    })
}

/// One entry of the display picker. The page builds the words ("Built-in notch", "Main display") from `kind`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayOption {
    pub id: String,
    pub title: String,
    /// `notch`, `main` or `other`.
    pub kind: &'static str,
    pub width: u32,
    pub height: u32,
    /// `false` for the remembered display that is not connected.
    pub available: bool,
}

/// The picker's entries: every connected display (two with the same name get a number), then, when the choice is a display that is not
/// connected, that display under the name it had when it was chosen (Open Island `reconcile`). `physical` reports pixels rather than
/// logical points (Windows lists 1920 x 1080, not the scaled size).
pub fn display_options(infos: &[DisplayInfo], screens: &[Screen], choice: &str, remembered_title: &str, physical: bool) -> Vec<DisplayOption> {
    let mut out: Vec<DisplayOption> = infos
        .iter()
        .zip(screens)
        .enumerate()
        .map(|(i, (d, s))| {
            let k = if physical { s.scale } else { 1.0 };
            DisplayOption {
                id: d.id.clone(),
                title: d.name.clone(),
                kind: if d.notched { "notch" } else if i == 0 { "main" } else { "other" },
                width: (s.frame.w * k).round() as u32,
                height: (s.frame.h * k).round() as u32,
                available: true,
            }
        })
        .collect();
    let names: Vec<String> = out.iter().map(|o| o.title.clone()).collect();
    for i in 0..out.len() {
        let same: Vec<usize> = (0..names.len()).filter(|&j| names[j] == names[i]).collect();
        if same.len() > 1 {
            let n = same.iter().position(|&j| j == i).unwrap_or(0) + 1;
            out[i].title = format!("{} ({})", names[i], n);
        }
    }
    let keyword = waitplay_core::settings::DISPLAY_KEYWORDS.contains(&choice);
    if !keyword && !choice.is_empty() && !out.iter().any(|o| o.id == choice) {
        let title = if remembered_title.is_empty() { choice } else { remembered_title };
        out.push(DisplayOption { id: choice.to_string(), title: title.to_string(), kind: "other", width: 0, height: 0, available: false });
    }
    out
}

/// The picker's entries as the settings page reads them (`runtime.displays`).
pub fn options_json(options: &[DisplayOption]) -> serde_json::Value {
    options.iter().map(|o| serde_json::json!({ "id": o.id, "title": o.title, "kind": o.kind, "width": o.width, "height": o.height, "available": o.available })).collect()
}

/// Whether the choice moves with the pointer or the window in front (the widget changes display while the app runs).
pub fn follows(choice: &str) -> bool {
    matches!(choice, "cursor" | "active")
}

// ── the island on its display ─────────────────────────────────────────────────────────────────────────────────────────────
// The numbers (sizes, corners, hit areas, centring) are `waitplay_core::island_geometry`; this is the part that knows displays.

/// The profile of the island at `pos` on a display that has (or has not) a camera notch.
pub fn island_profile(pos: WidgetPosition, hardware_notch: bool) -> Profile {
    geometry::profile_for(pos == WidgetPosition::TopCenter, hardware_notch)
}

/// Top-left corner of the island's window: a notch or a top bar hangs from the very top edge of the display (over the menu bar),
/// centred (so a camera notch, which is in the middle of its display, is wrapped exactly); a floating pill sits in its corner of the
/// usable area.
pub fn island_origin(profile: Profile, screen: &Screen, size: (f64, f64), pos: WidgetPosition) -> (f64, f64) {
    if profile.fused() {
        geometry::fused_origin(screen.frame, size)
    } else {
        corner_origin(screen.work, size, pos, 0.0)
    }
}

/// What the closed island says, as the geometry needs it. `closed` is the island state's `closed` object (its label, right slot and activity
/// graphic), `title` Vibe Play's own status text, `active` an agent is working. A MacBook's middle is the notch, so it never has a label; a
/// top bar says the center label the user chose, else Vibe Play's status text while an agent works; the floating pill says its own word.
pub fn island_content(profile: Profile, closed: &serde_json::Value, title: &str, active: bool, paused: bool, show_status: bool) -> geometry::Content {
    let right_width = closed["right"]["width"].as_f64().unwrap_or(0.0);
    let label_chars = match profile {
        Profile::Notch => 0,
        Profile::TopBar => closed["label"].as_str().filter(|s| !s.is_empty()).or(active.then_some(title)).map_or(0, |s| s.chars().count()),
        Profile::Pill if !show_status => 0,
        Profile::Pill => if paused { "Paused".len() } else { "Vibe Play".len() },
    };
    let act_width = closed["act"]["width"].as_f64().unwrap_or(0.0);
    geometry::Content { label_chars, right_width, act_width }
}

/// The geometry's inputs for the island on `screen`. `notch`: the camera notch's size (macOS); `menu_bar`: the display reserves a strip
/// at the top for one (macOS), whose height a top bar adopts; Windows has no top strip, so a top bar there is the canonical height.
pub fn island_inputs(profile: Profile, screen: Option<&Screen>, notch: Option<(f64, f64)>, menu_bar: bool, content: geometry::Content, compact: bool) -> geometry::Inputs {
    geometry::Inputs {
        profile,
        visible: screen.map_or(Size { w: 1440.0, h: 900.0 }, |s| Size { w: s.work.w, h: s.work.h }),
        notch: notch.map(|(w, h)| Size { w, h }),
        bar_height: screen.filter(|_| menu_bar).map(|s| s.work.y - s.frame.y),
        content,
        compact,
    }
}

/// What the island says right now, as far as its size depends on it (see [`island_content`]).
pub struct Say<'a> {
    pub closed: &'a serde_json::Value,
    pub title: &'a str,
    pub active: bool,
    pub paused: bool,
    pub show_status: bool,
    pub compact: bool,
}

/// The island's layout on `screen` for the position setting: the profile follows the position and the notch, the sizes are Open Island's.
pub fn island_layout(pos: WidgetPosition, screen: Option<&Screen>, notch: Option<(f64, f64)>, menu_bar: bool, say: &Say) -> geometry::Layout {
    let profile = island_profile(pos, notch.is_some());
    let content = island_content(profile, say.closed, say.title, say.active, say.paused, say.show_status);
    geometry::Layout::compute(&island_inputs(profile, screen, notch, menu_bar, content, say.compact))
}

/// How the display was found (`OverlayPlacementDiagnostics.selectionSummary`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Automatic,
    Main,
    Pointer,
    ActiveWindow,
    Manual,
    /// A display was chosen but is not connected: placement fell back to the automatic one.
    ManualMissing,
}

impl Selection {
    pub fn label(self) -> &'static str {
        match self {
            Selection::Automatic => "automatic",
            Selection::Main => "main display",
            Selection::Pointer => "follows the pointer",
            Selection::ActiveWindow => "follows the active window",
            Selection::Manual => "manual",
            Selection::ManualMissing => "manual missing, automatic fallback",
        }
    }
}

/// The way the choice (`auto`, `main`, `cursor`, `active` or a display id) found its display among `infos`.
pub fn selection_for(choice: &str, infos: &[DisplayInfo]) -> Selection {
    match choice {
        "auto" | "" => Selection::Automatic,
        "main" => Selection::Main,
        "cursor" => Selection::Pointer,
        "active" => Selection::ActiveWindow,
        id if infos.iter().any(|d| d.id == id) => Selection::Manual,
        _ => Selection::ManualMissing,
    }
}

/// Open Island's `OverlayPlacementDiagnostics`: the display the island is on and how it sits there. Settings > Display shows
/// [`Diagnostics::target_description`] as "Current Screen" and [`Diagnostics::mode`]'s label as "Layout Mode".
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostics {
    pub screen_id: String,
    pub screen_name: String,
    pub selection: Selection,
    pub profile: Profile,
    pub screen_frame: LRect,
    pub work: LRect,
    pub notch: Option<Size>,
    /// The island's window, once it has one.
    pub overlay: Option<LRect>,
}

impl Diagnostics {
    pub fn mode(&self) -> LayoutMode {
        self.profile.layout_mode()
    }
    /// "Built-in Retina Display · automatic".
    pub fn target_description(&self) -> String {
        format!("{} \u{b7} {}", self.screen_name, self.selection.label())
    }
}

/// `{{x, y}, {w, h}}` as Open Island prints a frame.
pub fn describe_rect(r: LRect) -> String {
    format!("{{{{{}, {}}}, {{{}, {}}}}}", r.x.round() as i64, r.y.round() as i64, r.w.round() as i64, r.h.round() as i64)
}

/// The diagnostics of the island on display number `resolved` (the one it is on now; `None` before its first placement).
pub fn diagnostics(choice: &str, infos: &[DisplayInfo], screens: &[Screen], resolved: Option<usize>, profile: Profile, notch: Option<Size>, overlay: Option<LRect>) -> Option<Diagnostics> {
    let i = resolved?;
    let (info, screen) = (infos.get(i)?, screens.get(i)?);
    Some(Diagnostics { screen_id: info.id.clone(), screen_name: info.name.clone(), selection: selection_for(choice, infos), profile, screen_frame: screen.frame, work: screen.work, notch, overlay })
}

/// The diagnostics as the settings page reads them (`runtime.placement`). Before the island has a display only the layout is known.
/// `screen` and `mode` are the keys the page has always read; `mode` is `notch`, `topBar` or `pill`.
pub fn placement_json(d: Option<&Diagnostics>, profile: Profile) -> serde_json::Value {
    let Some(d) = d else {
        return serde_json::json!({ "screen": null, "screenId": null, "selection": null, "targetDescription": null, "mode": profile.as_str(), "modeLabel": profile.layout_mode().label() });
    };
    let rect = |r: LRect| serde_json::json!({ "x": r.x, "y": r.y, "w": r.w, "h": r.h });
    serde_json::json!({
        "screen": d.screen_name,
        "screenId": d.screen_id,
        "selection": d.selection.label(),
        "targetDescription": d.target_description(),
        "mode": d.profile.as_str(),
        "modeLabel": d.mode().label(),
        "screenFrame": rect(d.screen_frame),
        "screenFrameDescription": describe_rect(d.screen_frame),
        "workFrame": rect(d.work),
        "workFrameDescription": describe_rect(d.work),
        "notch": d.notch.map(|n| serde_json::json!({ "w": n.w, "h": n.h })),
        "overlayFrame": d.overlay.map(rect),
        "overlayFrameDescription": d.overlay.map(describe_rect),
    })
}

/// The screen whose PHYSICAL rectangle (Windows convention: `frame.x`/`frame.y` are physical, `frame.w`/`frame.h` logical) holds a
/// physical point; used for the window in front, which Windows reports in physical pixels.
#[cfg(any(windows, test))]
pub fn screen_at_physical(screens: &[Screen], px: f64, py: f64) -> Option<usize> {
    screens.iter().position(|s| px >= s.frame.x && py >= s.frame.y && px < s.frame.x + s.frame.w * s.scale && py < s.frame.y + s.frame.h * s.scale)
}

/// Follows the pointer (or the window in front) from display to display without flicker: the widget moves only once the other display
/// has been seen on [`FOLLOW_POLLS`] polls in a row, so a pointer that merely crosses a screen edge or a window that is dragged
/// across does not drag the widget along.
#[derive(Clone, Copy, Debug, Default)]
pub struct FollowDebounce {
    pending: Option<(usize, u8)>,
}

pub const FOLLOW_POLLS: u8 = 3;

impl FollowDebounce {
    /// One poll: where the widget is (`current`) and where it should be (`wanted`). `Some(i)` when it must move to `i` now.
    pub fn poll(&mut self, current: Option<usize>, wanted: Option<usize>) -> Option<usize> {
        let Some(w) = wanted.filter(|&w| Some(w) != current) else {
            self.pending = None;
            return None;
        };
        let n = match self.pending {
            Some((p, n)) if p == w => n + 1,
            _ => 1,
        };
        if n >= FOLLOW_POLLS {
            self.pending = None;
            Some(w)
        } else {
            self.pending = Some((w, n));
            None
        }
    }
    pub fn reset(&mut self) {
        self.pending = None;
    }
}

#[cfg(test)]
mod display_tests {
    use super::*;

    fn info(id: &str, name: &str, notched: bool) -> DisplayInfo {
        DisplayInfo { id: id.into(), name: name.into(), notched }
    }
    fn screen(x: f64, w: f64, scale: f64) -> Screen {
        Screen { frame: LRect::new(x, 0.0, w, 800.0), work: LRect::new(x, 0.0, w, 800.0), scale }
    }

    #[test]
    fn automatic_prefers_the_notch_then_the_main_display() {
        let plain = [info("a", "A", false), info("b", "B", false)];
        let notch = [info("a", "A", false), info("b", "B", true)];
        assert_eq!(resolve_display("auto", &plain, None, None), Some(0));
        assert_eq!(resolve_display("auto", &notch, None, None), Some(1));
        assert_eq!(resolve_display("main", &notch, None, None), Some(0), "main means the primary display even when another has the notch");
        assert_eq!(resolve_display("auto", &[], None, None), None);
    }

    #[test]
    fn cursor_and_active_follow_their_probe_and_fall_back_step_by_step() {
        let d = [info("a", "A", true), info("b", "B", false), info("c", "C", false)];
        assert_eq!(resolve_display("cursor", &d, Some(2), Some(1)), Some(2));
        assert_eq!(resolve_display("active", &d, Some(2), Some(1)), Some(1));
        assert_eq!(resolve_display("active", &d, Some(2), None), Some(2), "no window in front: the pointer's display");
        assert_eq!(resolve_display("active", &d, None, None), Some(0), "nothing known: automatic");
        assert_eq!(resolve_display("cursor", &d, Some(9), None), Some(0), "an index past the list is ignored");
    }

    #[test]
    fn a_chosen_display_is_found_by_id_and_an_unplugged_one_falls_back() {
        let d = [info("a", "A", false), info("b", "B", false)];
        assert_eq!(resolve_display("b", &d, None, None), Some(1));
        assert_eq!(resolve_display("gone", &d, None, None), Some(0));
        let with_notch = [info("a", "A", false), info("n", "N", true)];
        assert_eq!(resolve_display("gone", &with_notch, None, None), Some(1), "manual missing: auto fallback prefers the notch");
    }

    #[test]
    fn the_picker_lists_connected_displays_and_keeps_an_unplugged_choice() {
        let infos = [info("a", "Built-in", true), info("b", "Dell", false), info("c", "Dell", false)];
        let screens = [screen(0.0, 1512.0, 2.0), screen(1512.0, 1920.0, 1.0), screen(3432.0, 1280.0, 1.5)];
        let o = display_options(&infos, &screens, "auto", "", false);
        assert_eq!(o.iter().map(|x| x.title.as_str()).collect::<Vec<_>>(), ["Built-in", "Dell (1)", "Dell (2)"]);
        assert_eq!(o.iter().map(|x| x.kind).collect::<Vec<_>>(), ["notch", "other", "other"]);
        assert_eq!((o[0].width, o[2].width), (1512, 1280));
        let p = display_options(&infos, &screens, "auto", "", true);
        assert_eq!((p[0].width, p[2].width, p[2].height), (3024, 1920, 1200), "physical pixels");
        assert!(o.iter().all(|x| x.available));
        // the remembered display is not connected: it stays in the list, flagged, under its remembered name
        let o = display_options(&infos, &screens, "zzz", "LG UltraFine", false);
        assert_eq!(o.len(), 4);
        assert_eq!((o[3].id.as_str(), o[3].title.as_str(), o[3].available), ("zzz", "LG UltraFine", false));
        let o = display_options(&infos, &screens, "zzz", "", false);
        assert_eq!(o[3].title, "zzz", "no remembered name: the id");
        // a connected choice and the keywords add nothing
        assert_eq!(display_options(&infos, &screens, "b", "x", false).len(), 3);
        for k in ["auto", "main", "cursor", "active"] {
            assert_eq!(display_options(&infos, &screens, k, "", false).len(), 3);
        }
    }

    #[test]
    fn the_main_display_is_labelled_main_unless_it_has_the_notch() {
        let infos = [info("a", "One", false), info("b", "Two", false)];
        let screens = [screen(0.0, 1920.0, 1.0), screen(1920.0, 1920.0, 1.0)];
        let o = display_options(&infos, &screens, "auto", "", true);
        assert_eq!((o[0].kind, o[1].kind), ("main", "other"));
    }

    #[test]
    fn a_physical_point_finds_its_display_on_mixed_scales() {
        // 3840 x 2160 at 150% (logical 2560 x 1440) with a 1920 x 1080 display at 100% to its right
        let screens = [Screen { frame: LRect::new(0.0, 0.0, 2560.0, 1440.0), work: LRect::new(0.0, 0.0, 2560.0, 1400.0), scale: 1.5 }, screen(3840.0, 1920.0, 1.0)];
        assert_eq!(screen_at_physical(&screens, 3000.0, 100.0), Some(0));
        assert_eq!(screen_at_physical(&screens, 3900.0, 100.0), Some(1));
        assert_eq!(screen_at_physical(&screens, 9000.0, 100.0), None);
    }

    #[test]
    fn following_waits_for_a_stable_new_display() {
        let mut f = FollowDebounce::default();
        assert_eq!(f.poll(Some(0), Some(0)), None);
        assert_eq!(f.poll(Some(0), Some(1)), None);
        assert_eq!(f.poll(Some(0), Some(1)), None);
        assert_eq!(f.poll(Some(0), Some(1)), Some(1), "third poll in a row");
        // a pointer that crosses over and comes straight back never moves it
        assert_eq!(f.poll(Some(1), Some(0)), None);
        assert_eq!(f.poll(Some(1), Some(1)), None);
        assert_eq!(f.poll(Some(1), Some(0)), None);
        assert_eq!(f.poll(Some(1), Some(0)), None);
        assert_eq!(f.poll(Some(1), Some(2)), None, "a different candidate starts over");
        assert_eq!(f.poll(Some(1), None), None, "unknown cancels");
        assert_eq!(f.poll(Some(1), Some(2)), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hover_feed_finds_the_pointer_in_css_pixels_on_any_scale() {
        // 150% scaling on Windows: a 546 x 90 px window at (1167, 0); the pointer 450 px in and 9 px down
        let (inside, x, y) = pointer_in_window((1617.0, 9.0), (1167.0, 0.0), (546.0, 90.0), 1.5);
        assert!(inside && (x - 300.0).abs() < 1e-9 && (y - 6.0).abs() < 1e-9);
        // a Mac at scale 1: the pointer on the very top edge of the display counts as inside
        assert!(pointer_in_window((700.0, 0.0), (600.0, 0.0), (400.0, 120.0), 1.0).0);
        // just beyond the margin on every side is outside
        assert!(!pointer_in_window((595.0, 50.0), (600.0, 0.0), (400.0, 120.0), 1.0).0);
        assert!(!pointer_in_window((1005.0, 50.0), (600.0, 0.0), (400.0, 120.0), 1.0).0);
        assert!(!pointer_in_window((700.0, 125.0), (600.0, 0.0), (400.0, 120.0), 1.0).0);
        assert!(!pointer_in_window((700.0, -5.0), (600.0, 0.0), (400.0, 120.0), 1.0).0);
    }

    const WORK: LRect = LRect { x: 0.0, y: 25.0, w: 1440.0, h: 800.0 };

    #[test]
    fn widget_sits_in_each_of_the_three_corners() {
        let size = (200.0, 56.0);
        assert_eq!(corner_origin(WORK, size, WidgetPosition::TopRight, 8.0), (1232.0, 33.0));
        assert_eq!(corner_origin(WORK, size, WidgetPosition::BottomRight, 8.0), (1232.0, 761.0));
        assert_eq!(corner_origin(WORK, size, WidgetPosition::BottomLeft, 8.0), (8.0, 761.0));
    }

    #[test]
    fn the_notch_hangs_at_the_middle_of_the_top_edge_and_stays_centred_as_it_grows() {
        for w in [148.0, 392.0] {
            let (x, y) = corner_origin(WORK, (w, 40.0), WidgetPosition::TopCenter, 0.0);
            assert_eq!((x, y), ((1440.0 - w) / 2.0, 25.0), "width {w}");
        }
        // on a display left of the primary the centre moves with it
        let work = LRect::new(-1920.0, 0.0, 1920.0, 1080.0);
        assert_eq!(corner_origin(work, (400.0, 40.0), WidgetPosition::TopCenter, 0.0), (-1160.0, 0.0));
    }

    #[test]
    fn a_dragged_widget_keeps_its_anchor_and_stays_on_screen() {
        let screens = [Screen { frame: LRect::new(0.0, 0.0, 1440.0, 900.0), work: WORK, scale: 2.0 }];
        let anchor = anchor_of(WidgetPosition::BottomRight, (636.0, 604.0), (364.0, 96.0));
        assert_eq!(anchor, (1000.0, 700.0));
        // expanded: same anchor, the bigger window grows up and to the left
        assert_eq!(origin_from_anchor(WidgetPosition::BottomRight, anchor, (340.0, 282.0), &screens), Some((660.0, 418.0)));
        assert_eq!(origin_from_anchor(WidgetPosition::TopRight, (1000.0, 100.0), (340.0, 282.0), &screens), Some((660.0, 100.0)));
        assert_eq!(origin_from_anchor(WidgetPosition::BottomLeft, (10.0, 700.0), (340.0, 282.0), &screens), Some((10.0, 418.0)));
        // near an edge it is pushed back inside, and an unplugged display gives up
        assert_eq!(origin_from_anchor(WidgetPosition::BottomRight, (50.0, 60.0), (340.0, 282.0), &screens), Some((0.0, 25.0)));
        assert_eq!(origin_from_anchor(WidgetPosition::BottomRight, (4000.0, 700.0), (340.0, 282.0), &screens), None);
    }

    #[test]
    fn secondary_display_with_an_offset_origin() {
        // a display left of the primary: negative x; one above: negative y
        let work = LRect::new(-1920.0, -200.0, 1920.0, 1080.0);
        assert_eq!(corner_origin(work, (200.0, 56.0), WidgetPosition::BottomLeft, 8.0), (-1912.0, 816.0));
        assert_eq!(corner_origin(work, (200.0, 56.0), WidgetPosition::TopRight, 8.0), (-208.0, -192.0));
    }

    #[test]
    fn a_window_bigger_than_the_screen_stays_pinned_to_the_origin() {
        let tiny = LRect::new(100.0, 100.0, 150.0, 40.0);
        assert_eq!(corner_origin(tiny, (200.0, 56.0), WidgetPosition::BottomRight, 8.0), (100.0, 100.0));
    }

    #[test]
    fn companion_is_centred_70_by_82_percent_and_never_leaves_the_screen() {
        let r = centered_companion_rect(WORK);
        let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
        assert!(near(r.w, 1008.0) && near(r.h, 656.0), "{:?}", r);
        assert!(near(r.x, 216.0) && near(r.y, 25.0 + 72.0), "{:?}", r);
        let small = LRect::new(0.0, 0.0, 300.0, 400.0);
        let r = centered_companion_rect(small);
        assert!(r.x >= 0.0 && r.y >= 0.0 && r.right() <= 300.0 && r.bottom() <= 400.0, "{:?}", r);
        let huge = centered_companion_rect(LRect::new(0.0, 0.0, 5120.0, 2880.0));
        assert_eq!((huge.w, huge.h), (1400.0, 950.0), "capped like on Windows");
    }

    #[test]
    fn screen_lookup_falls_back_to_the_primary() {
        let a = Screen { frame: LRect::new(0.0, 0.0, 1000.0, 800.0), work: LRect::new(0.0, 25.0, 1000.0, 775.0), scale: 2.0 };
        let b = Screen { frame: LRect::new(1000.0, 0.0, 1000.0, 800.0), work: LRect::new(1000.0, 0.0, 1000.0, 800.0), scale: 1.0 };
        assert_eq!(screen_at(&[a, b], 1500.0, 10.0), Some(1));
        assert_eq!(screen_at(&[a, b], 5000.0, 10.0), Some(0), "unplugged display");
        assert_eq!(screen_at(&[], 0.0, 0.0), None);
    }
}

#[cfg(test)]
mod island_tests {
    use super::*;
    use serde_json::json;

    fn info(id: &str, name: &str, notched: bool) -> DisplayInfo {
        DisplayInfo { id: id.into(), name: name.into(), notched }
    }
    fn screen(x: f64, y: f64, w: f64, h: f64, menu_bar: f64) -> Screen {
        Screen { frame: LRect::new(x, y, w, h), work: LRect::new(x, y + menu_bar, w, h - menu_bar), scale: 2.0 }
    }

    #[test]
    fn a_notch_and_a_top_bar_hang_from_the_top_edge_centred_on_their_own_display() {
        let builtin = screen(0.0, 0.0, 1512.0, 982.0, 32.0);
        let external = screen(1512.0, -120.0, 2560.0, 1440.0, 24.0);
        // a window as wide as the island plus the page's 24 px of slack on each side
        assert_eq!(island_origin(Profile::Notch, &builtin, (588.0, 200.0), WidgetPosition::TopCenter), (462.0, 0.0));
        assert_eq!(island_origin(Profile::TopBar, &external, (568.0, 140.0), WidgetPosition::TopCenter), (1512.0 + 996.0, -120.0), "over the menu bar, not under it");
    }

    #[test]
    fn a_floating_pill_stays_in_the_usable_area_of_its_corner() {
        let s = screen(0.0, 0.0, 1920.0, 1080.0, 0.0);
        let s = Screen { work: LRect::new(0.0, 0.0, 1920.0, 1040.0), ..s };
        assert_eq!(island_origin(Profile::Pill, &s, (200.0, 40.0), WidgetPosition::BottomRight), (1720.0, 1000.0));
        assert_eq!(island_origin(Profile::Pill, &s, (200.0, 40.0), WidgetPosition::TopRight), (1720.0, 0.0));
    }

    #[test]
    fn the_profile_is_the_position_and_the_notch() {
        assert_eq!(island_profile(WidgetPosition::TopCenter, true), Profile::Notch);
        assert_eq!(island_profile(WidgetPosition::TopCenter, false), Profile::TopBar);
        assert_eq!(island_profile(WidgetPosition::BottomLeft, true), Profile::Pill);
    }

    #[test]
    fn what_the_closed_island_says_depends_on_the_profile() {
        let closed = json!({ "mode": "idle", "label": "Editing", "right": { "kind": "count", "n": 3, "width": 14.4 } });
        let c = island_content(Profile::Notch, &closed, "Claude is working", true, false, true);
        assert_eq!((c.label_chars, c.right_width), (0, 14.4), "the middle of a notch is hardware");
        assert_eq!(island_content(Profile::TopBar, &closed, "Claude is working", true, false, true).label_chars, 7, "the center label the user chose");
        let off = json!({ "mode": "idle", "label": null, "right": null });
        assert_eq!(island_content(Profile::TopBar, &off, "Claude is working", true, false, true).label_chars, 17, "else Vibe Play's own text while an agent works");
        assert_eq!(island_content(Profile::TopBar, &off, "Idle", false, false, true).label_chars, 0, "and nothing while idle");
        assert_eq!(island_content(Profile::Pill, &off, "x", false, false, true).label_chars, 9, "the pill says its own name");
        assert_eq!(island_content(Profile::Pill, &off, "x", false, true, true).label_chars, 6, "or that it is paused");
        assert_eq!(island_content(Profile::Pill, &off, "x", false, false, false).label_chars, 0, "unless the status is off");
        let busy = json!({ "mode": "running", "label": null, "right": null, "act": { "kind": "bars", "mode": "running", "width": 18.0 } });
        assert_eq!(island_content(Profile::TopBar, &busy, "x", false, false, true).act_width, 18.0, "the graphic the user chose has its room");
        assert_eq!(island_content(Profile::TopBar, &off, "x", false, false, true).act_width, 0.0, "and no room when there is none");
    }

    #[test]
    fn a_menu_bar_sets_the_top_bar_height_and_windows_has_none() {
        let s = screen(0.0, 0.0, 1920.0, 1080.0, 25.0);
        let c = geometry::Content::default();
        let mac = geometry::Layout::compute(&island_inputs(Profile::TopBar, Some(&s), None, true, c, false));
        assert_eq!(mac.closed.height, 25.0, "the menu bar's height");
        let win = geometry::Layout::compute(&island_inputs(Profile::TopBar, Some(&s), None, false, c, false));
        assert_eq!(win.closed.height, 32.0, "no menu bar: the canonical pill");
        let notch = geometry::Layout::compute(&island_inputs(Profile::Notch, Some(&s), Some((185.0, 32.0)), true, c, false));
        assert_eq!((notch.closed.width, notch.closed.height), (273.0, 32.0));
        assert_eq!(notch.opened.width, 560.0);
    }

    #[test]
    fn the_selection_says_how_the_display_was_found() {
        let infos = [info("a", "A", true), info("b", "B", false)];
        assert_eq!(selection_for("auto", &infos), Selection::Automatic);
        assert_eq!(selection_for("main", &infos), Selection::Main);
        assert_eq!(selection_for("cursor", &infos), Selection::Pointer);
        assert_eq!(selection_for("active", &infos), Selection::ActiveWindow);
        assert_eq!(selection_for("b", &infos), Selection::Manual);
        assert_eq!(selection_for("gone", &infos), Selection::ManualMissing, "an unplugged display: the fallback is said out loud");
    }

    #[test]
    fn the_diagnostics_name_the_screen_and_the_layout_mode() {
        let infos = [info("a", "Built-in Retina Display", true), info("b", "DELL U2723QE", false)];
        let screens = [screen(0.0, 0.0, 1512.0, 982.0, 32.0), screen(1512.0, 0.0, 2560.0, 1440.0, 24.0)];
        let d = diagnostics("auto", &infos, &screens, Some(0), Profile::Notch, Some(Size { w: 185.0, h: 32.0 }), Some(LRect::new(462.0, 0.0, 588.0, 200.0))).unwrap();
        assert_eq!(d.target_description(), "Built-in Retina Display \u{b7} automatic");
        assert_eq!(d.mode().label(), "Notch area");
        let j = placement_json(Some(&d), Profile::Notch);
        assert_eq!((j["screen"].as_str(), j["mode"].as_str(), j["modeLabel"].as_str()), (Some("Built-in Retina Display"), Some("notch"), Some("Notch area")));
        assert_eq!(j["screenFrameDescription"], "{{0, 0}, {1512, 982}}");
        assert_eq!(j["overlayFrameDescription"], "{{462, 0}, {588, 200}}");
        assert_eq!(j["notch"], json!({ "w": 185.0, "h": 32.0 }));

        let e = diagnostics("b", &infos, &screens, Some(1), Profile::TopBar, None, None).unwrap();
        let j = placement_json(Some(&e), Profile::TopBar);
        assert_eq!((j["targetDescription"].as_str(), j["modeLabel"].as_str(), j["selection"].as_str()), (Some("DELL U2723QE \u{b7} manual"), Some("Top bar"), Some("manual")));
        assert!(j["notch"].is_null() && j["overlayFrame"].is_null());
        let p = diagnostics("auto", &infos, &screens, Some(1), Profile::Pill, None, None).unwrap();
        assert_eq!(p.mode().label(), "Floating pill");
    }

    #[test]
    fn before_the_first_placement_only_the_layout_is_known() {
        assert!(diagnostics("auto", &[], &[], None, Profile::TopBar, None, None).is_none());
        let j = placement_json(None, Profile::TopBar);
        assert!(j["screen"].is_null());
        assert_eq!(j["modeLabel"], "Top bar");
        // a stale index (the display was unplugged between two polls) is no display either
        assert!(diagnostics("auto", &[info("a", "A", false)], &[], Some(3), Profile::TopBar, None, None).is_none());
    }

    #[test]
    fn the_layout_follows_the_position_the_hardware_and_what_the_island_says() {
        let s = screen(0.0, 0.0, 1512.0, 982.0, 32.0);
        let closed = json!({ "mode": "idle", "label": null, "right": { "kind": "count", "n": 3, "width": 14.4 } });
        let say = Say { closed: &closed, title: "Claude is working", active: true, paused: false, show_status: true, compact: false };
        let mac = island_layout(WidgetPosition::TopCenter, Some(&s), Some((185.0, 32.0)), true, &say);
        assert_eq!((mac.profile, mac.closed.width, mac.closed.height, mac.opened.shoulder), (Profile::Notch, 273.0, 32.0, 22.0));
        let bar = island_layout(WidgetPosition::TopCenter, Some(&s), None, false, &say);
        assert_eq!(bar.profile, Profile::TopBar);
        let want = 32.0 + 24.0 + 6.0 + (17.0 * 7.3 + 10.0) + 6.0 + 14.4;
        assert!((bar.closed.width - want).abs() < 1e-9, "the status text and the right slot widen a top bar");
        let corner = island_layout(WidgetPosition::BottomRight, Some(&s), Some((185.0, 32.0)), true, &say);
        assert_eq!((corner.profile, corner.opened.shoulder), (Profile::Pill, 0.0), "a corner is a floating pill whatever the hardware");
        assert_eq!(island_layout(WidgetPosition::TopCenter, None, None, false, &say).opened.width, 560.0, "no display known yet: a default one");
    }
}
