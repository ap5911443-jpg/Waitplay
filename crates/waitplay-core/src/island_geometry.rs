// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The island's geometry: how big the closed and the opened island are on each kind of display, how their corners are drawn, where they
//! sit. Pure numbers in logical points with a TOP-LEFT origin (y grows downwards), no I/O, so every rule is unit tested without a display.
//!
//! Ported from Open Island: `NotchShape` (the opened island: concave top corners, radius 22 / 22), `V6ClosedPillShape` (the closed
//! island: flat top, bottom radius = half the height), `OpenedIslandSurfaceShape` (notch or top-bar top), `V6ClosedPill` (the closed
//! layouts `.macbook` and `.external`), `OverlayPanelController` (widths, hit areas, centring on the notch, the simulated notch of an
//! external display) and `IslandPanelView` (the opened header strip, the session list header, the row insets).
//!
//! Vibe Play adds one profile Open Island does not have, the floating pill (the island in a corner of the screen), which is the external
//! layout with all four corners rounded. The renderers (`mac_widget.html`, shared by macOS and Windows) get these numbers as JSON from
//! [`Layout::json`] and draw the shapes; the app places the window with [`fused_origin`].

use serde_json::{json, Value};

/// A size in points.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Size {
    pub w: f64,
    pub h: f64,
}

/// A rectangle in points, top-left origin.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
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

// ── the numbers ─────────────────────────────────────────────────────────────────────────────────────────────────────────

/// `NotchShape.openedTopRadius` / `openedBottomRadius`.
pub const OPENED_TOP_RADIUS: f64 = 22.0;
pub const OPENED_BOTTOM_RADIUS: f64 = 22.0;
/// `preferredNotchOpenedPanelWidth`, `preferredTopBarOpenedPanelWidth`, `preferredNotificationPanelWidth`.
pub const NOTCH_OPENED_WIDTH: f64 = 560.0;
pub const TOP_BAR_OPENED_WIDTH: f64 = 560.0;
pub const NOTIFICATION_WIDTH: f64 = 620.0;
/// `openedPanelWidth`: never narrower than this, never wider than the display's usable width less this margin.
pub const MIN_OPENED_WIDTH: f64 = 360.0;
pub const SCREEN_SIDE_MARGIN: f64 = 32.0;
/// `NSScreen.externalDisplayNotchWidth` / `Height`: the notch an external display pretends to have.
pub const EXTERNAL_NOTCH: Size = Size { w: 190.0, h: 38.0 };
/// `V6ClosedPill.resolvedWidth` on a MacBook: `44 + notchWidth + 44`.
pub const NOTCH_WING: f64 = 44.0;
/// `closedPanelWidth` on an external display: the generous hover and click area.
pub const TOP_BAR_HIT_WIDTH: f64 = 360.0;
/// `V6ClosedPill.height`, the canonical closed height when the display says nothing else, and the shorter one of the compact pill.
pub const CLOSED_HEIGHT: f64 = 32.0;
pub const COMPACT_CLOSED_HEIGHT: f64 = 28.0;
/// `topStatusBarHeight` fallback and the least a top bar is tall.
pub const MIN_BAR_HEIGHT: f64 = 24.0;
/// `V6ClosedPill`: the glyph (the mascot's slot), the gap before the label, the gap before the right slot, the narrowest external pill.
pub const GLYPH: f64 = 24.0;
pub const LABEL_GAP: f64 = 6.0;
pub const INNER_GAP: f64 = 6.0;
pub const MIN_PILL_WIDTH: f64 = 70.0;
/// `IslandPanelView`: the opened header's buttons, their spacing, the side padding of a top-bar and of a notch header, the top padding.
pub const HEADER_BUTTON: f64 = 22.0;
pub const HEADER_BUTTON_GAP: f64 = 8.0;
pub const TOP_BAR_HEADER_PAD: f64 = 18.0;
pub const NOTCH_HEADER_PAD: f64 = 46.0;
pub const HEADER_TOP_PAD: f64 = 2.0;
/// Vibe Play's status banner (what the agents do, the platform icons and the chevron) shown under the header while the closed island has
/// something to say (a started, finished or waiting session); the opened island has none, only the strip and the rows.
pub const STATUS_ROW: f64 = 56.0;
/// `sessionPanelHeader` / `sessionPanelFooter`, `sessionListSideInset` (notch / top bar), `openedEmptyStateHeight`, the least a row is tall
/// (`estimatedIslandRowHeight`: the title and the prompt line).
pub const LIST_HEADER: f64 = 36.0;
pub const LIST_FOOTER: f64 = 10.0;
pub const NOTCH_SIDE_INSET: f64 = 46.0;
pub const TOP_BAR_SIDE_INSET: f64 = 16.0;
pub const EMPTY_STATE_HEIGHT: f64 = 108.0;
pub const ROW_HEIGHT: f64 = 56.0;
/// How much of the display's usable height the opened island may take: the list grows with its rows up to here, then scrolls inside.
pub const SCREEN_HEIGHT_SHARE: f64 = 0.85;
/// The activity graphic of the closed island (Vibe Play's own): a square this wide, after [`INNER_GAP`], next to the right slot.
pub const ACTIVITY_WIDTH: f64 = 18.0;

/// `V6CenterLabelView.intrinsicWidth`: 11.5 pt monospaced, about 7.3 pt a character.
pub fn label_width(chars: usize) -> f64 {
    chars as f64 * 7.3 + 10.0
}

// ── profiles ────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// How the island sits on its display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// The display has a camera notch: the island is centred on it and wraps it (Open Island `.macbook`, `.notch`).
    Notch,
    /// No notch: the island hangs from the top edge of the display, centred (Open Island `.external`, `.topBar`).
    TopBar,
    /// The island floats in a corner of the screen (Vibe Play only).
    Pill,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Notch => "notch",
            Profile::TopBar => "topBar",
            Profile::Pill => "pill",
        }
    }
    pub fn layout_mode(self) -> LayoutMode {
        match self {
            Profile::Notch => LayoutMode::NotchArea,
            Profile::TopBar => LayoutMode::TopBar,
            Profile::Pill => LayoutMode::FloatingPill,
        }
    }
    /// The island is part of the display's top edge (flat top, fixed position) rather than a floating window.
    pub fn fused(self) -> bool {
        self != Profile::Pill
    }
}

/// The profile of the island: floating in a corner, else on the notch, else a top bar (`placementMode(for:)`).
pub fn profile_for(top_center: bool, hardware_notch: bool) -> Profile {
    match (top_center, hardware_notch) {
        (false, _) => Profile::Pill,
        (true, true) => Profile::Notch,
        (true, false) => Profile::TopBar,
    }
}

/// `OverlayPlacementMode`, as Settings > Display shows it ("Layout Mode").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutMode {
    NotchArea,
    TopBar,
    FloatingPill,
}

impl LayoutMode {
    pub fn label(self) -> &'static str {
        match self {
            LayoutMode::NotchArea => "Notch area",
            LayoutMode::TopBar => "Top bar",
            LayoutMode::FloatingPill => "Floating pill",
        }
    }
}

// ── the layout ──────────────────────────────────────────────────────────────────────────────────────────────────────────

/// One outline of the island. `width` is the whole drawn shape; `shoulder` is the radius of the concave top corners (`NotchShape`'s
/// top radius): the shape's top edge is that much wider than its body on each side, so the body is `width - 2 * shoulder` wide. `radius`
/// is the bottom corner radius (and, for a floating pill, the top one too).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub width: f64,
    pub height: f64,
    pub shoulder: f64,
    pub radius: f64,
}

impl Shape {
    pub fn body_width(&self) -> f64 {
        self.width - 2.0 * self.shoulder
    }
}

/// What the page needs to know about the closed island's right slot and label.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Content {
    /// Characters of the label shown in the closed island (0: none). Only external layouts show one: a MacBook's middle is the notch.
    pub label_chars: usize,
    /// Width of the right slot (`right_slot_width`; 0: empty).
    pub right_width: f64,
    /// Width of the activity graphic (0: none chosen for the island's state): it takes room beside the right slot, and a MacBook's wings
    /// grow by it on both sides so the camera stays in the middle.
    pub act_width: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inputs {
    pub profile: Profile,
    /// The display's usable width and height (menu bar and Dock excluded).
    pub visible: Size,
    /// The hardware notch (macOS, `Profile::Notch`).
    pub notch: Option<Size>,
    /// The top strip the display reserves (the menu bar): the closed height of a top bar. `None`: the canonical height.
    pub bar_height: Option<f64>,
    pub content: Content,
    /// The compact pill is a little shorter.
    pub compact: bool,
}

/// The opened header strip (`openedHeaderContent`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Header {
    pub height: f64,
    pub pad_x: f64,
    pub pad_top: f64,
    pub button: f64,
    pub gap: f64,
}

/// The session list (`sessionPanelHeader`, `sessionPanelFooter`, `sessionListSideInset`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct List {
    pub header: f64,
    pub footer: f64,
    pub side: f64,
    pub max_height: f64,
    pub empty: f64,
    pub row: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub profile: Profile,
    /// The hardware notch, or the one an external display pretends to have (`NSScreen.notchSize`).
    pub notch: Size,
    pub hardware: bool,
    pub closed: Shape,
    pub opened: Shape,
    /// The opened island while a card (permission, question, completion) is open: wider (`notificationPanelWidth`).
    pub notice: Shape,
    pub header: Header,
    pub list: List,
    /// Where a pointer opens the closed island (`closedPanelWidth`).
    pub hit: Size,
}

impl Layout {
    pub fn compute(i: &Inputs) -> Layout {
        let hardware = i.profile == Profile::Notch && i.notch.is_some();
        let notch = if hardware { i.notch.unwrap_or(EXTERNAL_NOTCH) } else { EXTERNAL_NOTCH };
        let pad_x = if i.profile == Profile::Notch { NOTCH_HEADER_PAD } else { TOP_BAR_HEADER_PAD };

        let closed_h = match i.profile {
            Profile::Notch => notch.h,
            Profile::TopBar => i.bar_height.map(|h| h.max(MIN_BAR_HEIGHT)).unwrap_or(CLOSED_HEIGHT),
            Profile::Pill => if i.compact { COMPACT_CLOSED_HEIGHT } else { CLOSED_HEIGHT },
        };
        let act = if i.content.act_width > 0.0 { i.content.act_width + INNER_GAP } else { 0.0 };
        let closed_w = match i.profile {
            Profile::Notch => notch.w + 2.0 * (NOTCH_WING + act),
            _ => fluid_width(closed_h, i.content),
        };
        let closed = Shape { width: closed_w, height: closed_h, shoulder: 0.0, radius: (closed_h / 2.0).min(closed_w / 2.0) };

        let shoulder = if i.profile == Profile::Notch { OPENED_TOP_RADIUS } else { 0.0 };
        let opened_w = opened_width(i.profile, i.visible.w, false);
        let notice_w = opened_width(i.profile, i.visible.w, true);
        let opened = Shape { width: opened_w, height: closed_h, shoulder, radius: OPENED_BOTTOM_RADIUS };
        let notice = Shape { width: notice_w, ..opened };

        let hit = Size {
            w: if i.profile == Profile::TopBar { closed_w.max(TOP_BAR_HIT_WIDTH) } else { closed_w },
            h: closed_h,
        };
        Layout {
            profile: i.profile,
            notch,
            hardware,
            closed,
            opened,
            notice,
            header: Header { height: closed_h, pad_x, pad_top: HEADER_TOP_PAD, button: HEADER_BUTTON, gap: HEADER_BUTTON_GAP },
            list: List {
                header: LIST_HEADER,
                footer: LIST_FOOTER,
                side: if i.profile == Profile::Notch { NOTCH_SIDE_INSET } else { TOP_BAR_SIDE_INSET },
                max_height: (i.visible.h * SCREEN_HEIGHT_SHARE - if hardware { closed_h } else { 0.0 } - LIST_HEADER - LIST_FOOTER).max(EMPTY_STATE_HEIGHT),
                empty: EMPTY_STATE_HEIGHT,
                row: ROW_HEIGHT,
            },
            hit,
        }
    }

    pub fn mode(&self) -> LayoutMode {
        self.profile.layout_mode()
    }

    /// What sits above the strip while the island is opened: a camera notch's own row (the middle of it is the hardware), nothing elsewhere.
    pub fn opened_top(&self) -> f64 {
        if self.hardware {
            self.header.height
        } else {
            0.0
        }
    }

    /// The opened island's height for `rows` sessions: the camera row if there is one, the strip, and a list of at least the empty state's
    /// height that grows with its rows up to the share of the display the island may take (`panelSize`).
    pub fn opened_height(&self, rows: usize) -> f64 {
        let list = self.list.header + self.list.footer + rows as f64 * self.list.row;
        self.opened_top() + list.clamp(self.list.empty, self.list.max_height + self.list.header + self.list.footer)
    }

    /// The state the page reads (`S.geo`). `rows`: how many sessions are listed (for the opened height's estimate).
    pub fn json(&self, rows: usize) -> Value {
        let shape = |s: &Shape| json!({ "w": s.width, "h": s.height, "f": s.shoulder, "r": s.radius });
        json!({
            "profile": self.profile.as_str(),
            "mode": self.mode().label(),
            "hardware": self.hardware,
            "notch": { "w": self.notch.w, "h": self.notch.h },
            "closed": shape(&self.closed),
            "open": shape(&Shape { height: self.opened_height(rows), ..self.opened }),
            "notice": shape(&self.notice),
            "hdr": { "h": self.header.height, "padX": self.header.pad_x, "padTop": self.header.pad_top, "btn": self.header.button, "gap": self.header.gap, "row": STATUS_ROW, "open": self.opened_top() },
            "list": { "head": self.list.header, "foot": self.list.footer, "side": self.list.side, "maxH": self.list.max_height, "emptyH": self.list.empty, "rowH": self.list.row },
            "glyph": GLYPH,
            "act": ACTIVITY_WIDTH,
            "hit": { "w": self.hit.w, "h": self.hit.h },
        })
    }
}

/// `V6ClosedPill.resolvedWidth` of the external layout: the edge padding (half the height, so content clears the round bottom corners),
/// the glyph, the label and the right slot each after their gap; never narrower than [`MIN_PILL_WIDTH`].
pub fn fluid_width(height: f64, c: Content) -> f64 {
    let label = if c.label_chars > 0 { LABEL_GAP + label_width(c.label_chars) } else { 0.0 };
    let right = if c.right_width > 0.0 { INNER_GAP + c.right_width } else { 0.0 };
    let act = if c.act_width > 0.0 { INNER_GAP + c.act_width } else { 0.0 };
    MIN_PILL_WIDTH.max(height + GLYPH + label + act + right)
}

/// `openedPanelWidth` and `notificationPanelWidth`: the preferred width of the profile, fitted to the display.
pub fn opened_width(profile: Profile, visible_w: f64, notice: bool) -> f64 {
    let max = visible_w - SCREEN_SIDE_MARGIN;
    if notice {
        return NOTIFICATION_WIDTH.min(max);
    }
    let preferred = if profile == Profile::Notch { NOTCH_OPENED_WIDTH } else { TOP_BAR_OPENED_WIDTH };
    MIN_OPENED_WIDTH.max(preferred.min(max))
}

// ── placement ───────────────────────────────────────────────────────────────────────────────────────────────────────────

/// The top-left corner of a `size` window that hangs from the top edge of `frame` (the display's whole rectangle, menu bar included),
/// centred on it. A MacBook's camera notch is centred on its display, so this is also centred on the notch.
pub fn fused_origin(frame: Rect, size: (f64, f64)) -> (f64, f64) {
    let x = frame.x + (frame.w - size.0) / 2.0;
    (if size.0 >= frame.w { frame.x } else { x.clamp(frame.x, frame.right() - size.0) }, frame.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MACBOOK: Size = Size { w: 185.0, h: 32.0 };
    const SCREEN: Size = Size { w: 1512.0, h: 944.0 };

    fn inputs(profile: Profile, notch: Option<Size>, content: Content) -> Inputs {
        Inputs { profile, visible: SCREEN, notch, bar_height: None, content, compact: false }
    }
    fn mac() -> Layout {
        Layout::compute(&inputs(Profile::Notch, Some(MACBOOK), Content::default()))
    }

    #[test]
    fn the_closed_island_on_a_notch_wraps_it_by_44_a_side() {
        let l = mac();
        assert_eq!((l.closed.width, l.closed.height), (185.0 + 88.0, 32.0), "44 + notch + 44, as tall as the notch");
        assert_eq!(l.closed.radius, 16.0, "the bottom is a half circle");
        assert_eq!(l.closed.shoulder, 0.0, "the closed island has a flat top");
        assert!(l.hardware);
    }

    #[test]
    fn the_notch_width_alone_decides_a_notch_pill_not_its_content() {
        let busy = Layout::compute(&inputs(Profile::Notch, Some(MACBOOK), Content { label_chars: 30, right_width: 38.0, act_width: 0.0 }));
        assert_eq!(busy.closed.width, mac().closed.width);
    }

    /// A graphic in the closed notch widens both wings equally, so the camera stays in the middle; a fluid pill grows by its width and the gap.
    #[test]
    fn the_activity_graphic_makes_room_on_both_sides_of_a_notch_and_after_the_label_of_a_bar() {
        let act = Content { act_width: ACTIVITY_WIDTH, ..Content::default() };
        let n = Layout::compute(&inputs(Profile::Notch, Some(MACBOOK), act));
        assert_eq!(n.closed.width, mac().closed.width + 2.0 * (ACTIVITY_WIDTH + INNER_GAP));
        assert_eq!(n.hit.w, n.closed.width);
        let plain = Layout::compute(&inputs(Profile::TopBar, None, Content { right_width: 14.4, ..Content::default() }));
        let both = Layout::compute(&inputs(Profile::TopBar, None, Content { right_width: 14.4, act_width: ACTIVITY_WIDTH, ..Content::default() }));
        assert!((both.closed.width - plain.closed.width - (ACTIVITY_WIDTH + INNER_GAP)).abs() < 1e-9);
    }

    #[test]
    fn the_opened_island_is_open_islands_notch_shape() {
        let l = mac();
        assert_eq!((l.opened.width, l.opened.shoulder, l.opened.radius), (560.0, 22.0, 22.0), "concave top corners, 22 / 22; a little wider than Open Island's 540 so the strip never drops its title");
        assert_eq!(l.opened.body_width(), 516.0, "the body is the width less a shoulder on each side");
        assert_eq!(l.notice.width, 620.0, "a card is wider");
    }

    #[test]
    fn a_top_bar_is_fluid_and_opens_flat_topped() {
        let none = Layout::compute(&inputs(Profile::TopBar, None, Content::default()));
        assert_eq!((none.closed.width, none.closed.height), (70.0, 32.0), "glyph only: at least 70 wide");
        assert!(!none.hardware);
        let c = Content { label_chars: 12, right_width: 14.4, act_width: 0.0 };
        let l = Layout::compute(&inputs(Profile::TopBar, None, c));
        let expect = 32.0 + 24.0 + 6.0 + (12.0 * 7.3 + 10.0) + 6.0 + 14.4;
        assert!((l.closed.width - expect).abs() < 1e-9, "edge padding twice h/2, glyph, label, right slot: {} vs {}", l.closed.width, expect);
        assert_eq!((l.opened.width, l.opened.shoulder, l.opened.radius), (560.0, 0.0, 22.0));
    }

    #[test]
    fn a_top_bar_is_as_tall_as_the_menu_bar_but_never_shorter_than_24() {
        let mut i = inputs(Profile::TopBar, None, Content::default());
        i.bar_height = Some(25.0);
        assert_eq!(Layout::compute(&i).closed.height, 25.0);
        i.bar_height = Some(0.0);
        assert_eq!(Layout::compute(&i).closed.height, 24.0, "an auto-hidden menu bar reserves nothing");
        i.bar_height = None;
        assert_eq!(Layout::compute(&i).closed.height, 32.0, "no menu bar (Windows): the canonical pill");
    }

    #[test]
    fn the_floating_pill_is_the_external_layout_with_a_shorter_compact_form() {
        let p = Layout::compute(&inputs(Profile::Pill, None, Content { label_chars: 9, ..Content::default() }));
        let top = Layout::compute(&inputs(Profile::TopBar, None, Content { label_chars: 9, ..Content::default() }));
        assert_eq!(p.closed, top.closed);
        let mut i = inputs(Profile::Pill, None, Content::default());
        i.compact = true;
        assert_eq!(Layout::compute(&i).closed.height, 28.0);
        assert!(!p.profile.fused() && top.profile.fused());
    }

    #[test]
    fn a_small_display_narrows_the_opened_island_but_not_below_360() {
        assert_eq!(opened_width(Profile::Notch, 1512.0, false), 560.0);
        assert_eq!(opened_width(Profile::TopBar, 1920.0, false), 560.0);
        assert_eq!(opened_width(Profile::Notch, 500.0, false), 468.0, "the display less 32");
        assert_eq!(opened_width(Profile::Notch, 300.0, false), 360.0);
        assert_eq!(opened_width(Profile::Notch, 600.0, true), 568.0, "a card is fitted too");
        assert_eq!(opened_width(Profile::TopBar, 1920.0, true), 620.0);
    }

    #[test]
    fn the_opened_height_follows_the_session_count_up_to_most_of_the_display() {
        let l = mac();
        assert_eq!(l.opened_height(0), 32.0 + 108.0, "the empty state");
        assert_eq!(l.opened_height(1), 32.0 + 108.0, "one row still fits the empty state's height");
        assert_eq!(l.opened_height(3), 32.0 + 36.0 + 10.0 + 3.0 * 56.0);
        assert_eq!(l.opened_height(9), 32.0 + 36.0 + 10.0 + 9.0 * 56.0, "no cap at six rows: the list grows with its rows");
        // 85 % of the usable height is the island's whole height, whatever the number of rows
        assert!((l.opened_height(500) - SCREEN.h * 0.85).abs() < 1e-9, "{}", l.opened_height(500));
        let bar = Layout::compute(&inputs(Profile::TopBar, None, Content::default()));
        assert_eq!(bar.opened_height(3), 36.0 + 10.0 + 3.0 * 56.0, "no camera row on a display without a notch: the strip is the top");
        assert!((bar.opened_height(500) - SCREEN.h * 0.85).abs() < 1e-9);
        let small = Layout::compute(&Inputs { visible: Size { w: 1000.0, h: 400.0 }, ..inputs(Profile::Notch, Some(MACBOOK), Content::default()) });
        assert!(small.list.max_height < 400.0 * 0.85 && small.list.max_height >= 108.0, "a short display caps the list");
    }

    #[test]
    fn the_side_inset_is_46_under_a_notch_and_16_elsewhere() {
        assert_eq!((mac().list.side, mac().header.pad_x), (46.0, 46.0));
        let t = Layout::compute(&inputs(Profile::TopBar, None, Content::default()));
        assert_eq!((t.list.side, t.header.pad_x), (16.0, 18.0));
        assert_eq!((t.header.button, t.header.gap, t.header.pad_top), (22.0, 8.0, 2.0));
    }

    #[test]
    fn the_hit_area_is_the_pill_on_a_notch_and_generous_on_a_top_bar() {
        assert_eq!(mac().hit, Size { w: 273.0, h: 32.0 });
        let t = Layout::compute(&inputs(Profile::TopBar, None, Content::default()));
        assert_eq!(t.hit.w, 360.0);
        let wide = Layout::compute(&inputs(Profile::TopBar, None, Content { label_chars: 60, right_width: 38.0, act_width: 0.0 }));
        assert_eq!(wide.hit.w, wide.closed.width, "a pill wider than the area is its own area");
        let pill = Layout::compute(&inputs(Profile::Pill, None, Content::default()));
        assert_eq!(pill.hit.w, pill.closed.width);
    }

    #[test]
    fn profile_follows_the_position_and_the_hardware() {
        assert_eq!(profile_for(true, true), Profile::Notch);
        assert_eq!(profile_for(true, false), Profile::TopBar);
        assert_eq!(profile_for(false, true), Profile::Pill, "a corner is a floating pill even on a MacBook");
        assert_eq!(profile_for(false, false), Profile::Pill);
        assert_eq!([Profile::Notch, Profile::TopBar, Profile::Pill].map(|p| p.layout_mode().label()), ["Notch area", "Top bar", "Floating pill"]);
    }

    #[test]
    fn a_notch_profile_without_a_measured_notch_uses_the_simulated_one() {
        let l = Layout::compute(&inputs(Profile::Notch, None, Content::default()));
        assert!(!l.hardware);
        assert_eq!(l.notch, EXTERNAL_NOTCH);
    }

    #[test]
    fn the_island_is_centred_on_the_notch_and_flush_with_the_top() {
        let frame = Rect::new(0.0, 0.0, 1512.0, 982.0);
        let (x, y) = fused_origin(frame, (540.0 + 48.0, 300.0));
        assert_eq!((x, y), (462.0, 0.0));
        // a camera notch is in the middle of its display, so the island's middle is the notch's middle
        let notch_middle = (frame.w - MACBOOK.w) / 2.0 + MACBOOK.w / 2.0;
        assert_eq!(x + (540.0 + 48.0) / 2.0, notch_middle);
    }

    #[test]
    fn a_second_display_keeps_its_own_origin_and_a_negative_one_works() {
        let right = Rect::new(1512.0, 0.0, 1920.0, 1080.0);
        assert_eq!(fused_origin(right, (568.0, 100.0)), (1512.0 + 676.0, 0.0));
        let left = Rect::new(-1920.0, -200.0, 1920.0, 1080.0);
        assert_eq!(fused_origin(left, (520.0, 100.0)), (-1920.0 + 700.0, -200.0));
        // a window wider than the display starts at its left edge instead of hanging off both sides
        assert_eq!(fused_origin(Rect::new(10.0, 0.0, 300.0, 200.0), (400.0, 50.0)), (10.0, 0.0));
    }

    #[test]
    fn the_page_gets_every_number_it_draws_with() {
        let j = mac().json(3);
        assert_eq!(j["profile"], "notch");
        assert_eq!(j["mode"], "Notch area");
        assert_eq!(j["closed"], json!({ "w": 273.0, "h": 32.0, "f": 0.0, "r": 16.0 }));
        assert_eq!(j["open"]["w"], 560.0);
        assert_eq!((j["hdr"]["open"].clone(), j["act"].clone()), (json!(32.0), json!(18.0)), "a camera notch keeps its own row above the strip");
        assert_eq!(j["open"]["f"], 22.0);
        assert_eq!(j["open"]["h"], 32.0 + 36.0 + 10.0 + 3.0 * 56.0);
        assert_eq!(j["notice"]["w"], 620.0);
        assert_eq!((j["hdr"]["padX"].clone(), j["list"]["side"].clone()), (json!(46.0), json!(46.0)));
        assert_eq!(j["notch"], json!({ "w": 185.0, "h": 32.0 }));
        assert_eq!(j["hit"], json!({ "w": 273.0, "h": 32.0 }));
    }
}
