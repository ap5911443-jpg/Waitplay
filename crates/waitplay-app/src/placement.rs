#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
//! Where the floating widget and the entertainment window sit on a screen. Pure geometry in logical points with a TOP-LEFT origin
//! (y grows downwards), so every rule here is unit tested without a display.

use waitplay_core::settings::WidgetPosition;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct LRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl LRect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> LRect {
        LRect { x, y, w, h }
    }
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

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
