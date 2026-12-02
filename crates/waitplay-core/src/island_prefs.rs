// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! What the island shows and how: Open Island's `IslandAppearancePreferences` (`AppModelTypes.swift`), one set for the notch and one for
//! the floating pill (its `IslandAppearanceDisplayProfile`), plus the island's behaviour switches.
//!
//! Lives in `settings.json` under `island`; read and written through [`crate::settings::Settings::apply_patch`] like every other
//! preference: a patch may carry only the fields that changed, each field is validated on its own.

use serde::Serialize;
use serde_json::Value;

macro_rules! pref_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? } default $default:ident) => {
        $(#[$m])*
        #[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
        pub enum $name { $( #[serde(rename = $text)] $variant ),+ }
        impl $name {
            pub fn as_str(self) -> &'static str { match self { $( $name::$variant => $text ),+ } }
            pub fn parse(s: &str) -> Option<$name> { match s { $( $text => Some($name::$variant), )+ _ => None } }
        }
        impl Default for $name { fn default() -> Self { $name::$default } }
    };
}

pref_enum!(
    /// What the closed island shows in its right slot (`IslandRightSlot`).
    RightSlot { Count => "count", Agents => "agents", None => "none" } default None);
pref_enum!(
    /// What the closed island says in its centre label (`IslandCenterLabel`); `off` keeps Vibe Play's own status text.
    CenterLabel { SessionName => "sessionName", AgentAction => "agentAction", Off => "off" } default Off);
pref_enum!(
    /// Whether the usage chips (Claude Code and Codex limits) are shown in the opened island (`IslandUsageDisplay`).
    UsageDisplay { Hidden => "hidden", Compact => "compact" } default Compact);
pref_enum!(
    /// How a session row marks its state (`IslandSessionStateIndicator`).
    StateIndicator { AnimatedDot => "animatedDot", Bar => "bar", Glyph => "glyph", Tint => "tint" } default AnimatedDot);
pref_enum!(
    /// How the session list is grouped (`IslandSessionGroup`).
    SessionGroup { None => "none", State => "state", Agent => "agent", Project => "project" } default None);
pref_enum!(
    /// How the session list is ordered (`IslandSessionSort`): by attention (the display priority) or by last update.
    SessionSort { Attention => "attention", LastUpdate => "lastUpdate" } default Attention);
pref_enum!(
    /// After how long a finished session folds into "idle" (`IslandCompletedStaleThreshold`).
    StaleThreshold { TwoMinutes => "twoMinutes", FiveMinutes => "fiveMinutes", TenMinutes => "tenMinutes", TwentyMinutes => "twentyMinutes", Never => "never" } default FiveMinutes);
pref_enum!(
    /// The fill of the island (`IslandBackgroundStyle`): the notch's own graphite, or pure black.
    Background { Graphite => "graphite", Black => "black" } default Graphite);
pref_enum!(
    /// The small animated graphic next to the closed island's right slot (Vibe Play's own; its bars are Open Island's `UnifiedBars`). One is
    /// chosen for each state the island can be in; `none` leaves the companion's own animation alone on the island.
    Activity { Bars => "bars", Waveform => "waveform", PulseRing => "pulseRing", Orbit => "orbit", Spinner => "spinner", Typing => "typing", Comet => "comet", Scanline => "scanline", None => "none" } default None);
pref_enum!(
    /// How the island grows into its opened shape and folds back.
    OpenAnimation { Spring => "spring", Smooth => "smooth", Bouncy => "bouncy", Fade => "fade", Instant => "instant" } default Spring);
pref_enum!(
    /// How what the island shows gives way to what comes next (closed, list, a request's card): the old content blurs out and the new one
    /// blurs in (`blur`, as Open Island does), slides, fades, or just changes.
    CardTransition { Blur => "blur", Slide => "slide", Fade => "fade", None => "none" } default Blur);
pref_enum!(
    /// The light the island casts around itself while an agent works or waits.
    Glow { Off => "off", Subtle => "subtle", Vivid => "vivid" } default Subtle);

/// The slowest and the fastest the island's motion runs, in percent of its normal speed (`animationSpeed`).
pub const SPEED_MIN: u16 = 50;
pub const SPEED_MAX: u16 = 200;

impl StaleThreshold {
    /// `IslandCompletedStaleThreshold.seconds`, in milliseconds; `None` is "never".
    pub fn ms(self) -> Option<i64> {
        match self {
            StaleThreshold::TwoMinutes => Some(2 * 60_000),
            StaleThreshold::FiveMinutes => Some(5 * 60_000),
            StaleThreshold::TenMinutes => Some(10 * 60_000),
            StaleThreshold::TwentyMinutes => Some(20 * 60_000),
            StaleThreshold::Never => None,
        }
    }
}

/// `IslandAppearancePreferences`: everything that is chosen per display profile (and Vibe Play's own animation choices, which are per
/// profile too: a notch and a floating pill do not move alike).
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Appearance {
    pub right_slot: RightSlot,
    pub center_label: CenterLabel,
    pub usage_display: UsageDisplay,
    pub state_indicator: StateIndicator,
    pub session_group: SessionGroup,
    pub session_sort: SessionSort,
    pub completed_stale_threshold: StaleThreshold,
    pub background: Background,
    /// The closed island's activity graphic in each state (idle: nothing runs, running: an agent works, waiting: one needs the user).
    pub activity_idle: Activity,
    pub activity_running: Activity,
    pub activity_waiting: Activity,
    pub glow: Glow,
    pub open_animation: OpenAnimation,
    /// How the content of the island changes when it goes from the closed island to the list, to a request's card and back.
    pub card_transition: CardTransition,
    /// Percent of the normal speed of every motion of the island ([`SPEED_MIN`]..=[`SPEED_MAX`]).
    pub animation_speed: u16,
    /// Row effects: the running dot pulses, a shimmer sweeps the working row, a row that needs the user breathes, a finished row flashes,
    /// the rows come in one after the other, an age or a count that changes ticks over.
    pub dot_pulse: bool,
    pub row_shimmer: bool,
    pub needs_glow: bool,
    pub completion_flash: bool,
    pub row_stagger: bool,
    pub tick_numbers: bool,
}

impl Default for Appearance {
    /// What the island looked like before these choices existed.
    fn default() -> Self {
        Appearance {
            right_slot: RightSlot::default(),
            center_label: CenterLabel::default(),
            usage_display: UsageDisplay::default(),
            state_indicator: StateIndicator::default(),
            session_group: SessionGroup::default(),
            session_sort: SessionSort::default(),
            completed_stale_threshold: StaleThreshold::default(),
            background: Background::default(),
            activity_idle: Activity::default(),
            activity_running: Activity::default(),
            activity_waiting: Activity::default(),
            glow: Glow::default(),
            open_animation: OpenAnimation::default(),
            card_transition: CardTransition::default(),
            animation_speed: 100,
            dot_pulse: true,
            row_shimmer: false,
            needs_glow: false,
            completion_flash: false,
            row_stagger: false,
            tick_numbers: false,
        }
    }
}

impl Appearance {
    /// The graphic chosen for the closed island in `mode` (`idle`, `running` or `waiting`).
    pub fn activity(&self, mode: &str) -> Activity {
        match mode {
            "running" => self.activity_running,
            "waiting" => self.activity_waiting,
            _ => self.activity_idle,
        }
    }

    fn apply(&mut self, patch: &Value, scope: &str, rejected: &mut Vec<String>) {
        let Some(obj) = patch.as_object() else {
            rejected.push(scope.to_string());
            return;
        };
        macro_rules! choice {
            ($key:literal, $ty:ty, $field:expr) => {
                if let Some(v) = obj.get($key) {
                    match v.as_str().and_then(<$ty>::parse) {
                        Some(x) => $field = x,
                        None => rejected.push(format!("{}.{}", scope, $key)),
                    }
                }
            };
        }
        macro_rules! boolean {
            ($key:literal, $field:expr) => {
                if let Some(v) = obj.get($key) {
                    match v.as_bool() {
                        Some(b) => $field = b,
                        None => rejected.push(format!("{}.{}", scope, $key)),
                    }
                }
            };
        }
        choice!("rightSlot", RightSlot, self.right_slot);
        choice!("centerLabel", CenterLabel, self.center_label);
        choice!("usageDisplay", UsageDisplay, self.usage_display);
        choice!("stateIndicator", StateIndicator, self.state_indicator);
        choice!("sessionGroup", SessionGroup, self.session_group);
        choice!("sessionSort", SessionSort, self.session_sort);
        choice!("completedStaleThreshold", StaleThreshold, self.completed_stale_threshold);
        choice!("background", Background, self.background);
        choice!("activityIdle", Activity, self.activity_idle);
        choice!("activityRunning", Activity, self.activity_running);
        choice!("activityWaiting", Activity, self.activity_waiting);
        choice!("glow", Glow, self.glow);
        choice!("openAnimation", OpenAnimation, self.open_animation);
        choice!("cardTransition", CardTransition, self.card_transition);
        boolean!("dotPulse", self.dot_pulse);
        boolean!("rowShimmer", self.row_shimmer);
        boolean!("needsGlow", self.needs_glow);
        boolean!("completionFlash", self.completion_flash);
        boolean!("rowStagger", self.row_stagger);
        boolean!("tickNumbers", self.tick_numbers);
        if let Some(v) = obj.get("animationSpeed") {
            match v.as_u64().filter(|n| (SPEED_MIN as u64..=SPEED_MAX as u64).contains(n)) {
                Some(n) => self.animation_speed = n as u16,
                None => rejected.push(format!("{}.animationSpeed", scope)),
            }
        }
    }
}

/// The island's preferences: the notch profile and the floating-pill profile, and the behaviour switches that are not per profile.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IslandPrefs {
    pub notch: Appearance,
    pub pill: Appearance,
    /// Open Island's `completionReplyEnabled`: a reply box on the completion card and on question cards, typed into the agent's terminal.
    pub completion_reply: bool,
    /// The island opens by itself for a permission request, a question or a finished task (Open Island's notification surfaces).
    pub auto_expand: bool,
    /// A finished task's card closes by itself after this many seconds unless the pointer is on it (Open Island: 10).
    pub card_secs: u32,
    /// The island opens when the pointer rests on it, and a hover-opened island closes when the pointer leaves it.
    pub hover_open: bool,
    /// Developer switch (Settings, About): the island can be shown in each of Open Island's debug scenarios.
    pub debug_tools: bool,
}

impl Default for IslandPrefs {
    fn default() -> Self {
        IslandPrefs { notch: Appearance::default(), pill: Appearance::default(), completion_reply: true, auto_expand: true, card_secs: 10, hover_open: true, debug_tools: false }
    }
}

impl IslandPrefs {
    /// The profile the island uses now: the notch at the top centre, else the floating pill (`activeAppearanceProfile`).
    pub fn profile(&self, notch: bool) -> &Appearance {
        if notch {
            &self.notch
        } else {
            &self.pill
        }
    }

    /// Applies the fields present in `patch`; returns the names of the rejected ones (they keep their old value).
    pub fn apply_patch(&mut self, patch: &Value) -> Vec<String> {
        let mut rejected = Vec::new();
        let Some(obj) = patch.as_object() else { return vec!["island".into()] };
        if let Some(v) = obj.get("notch") {
            self.notch.apply(v, "island.notch", &mut rejected);
        }
        if let Some(v) = obj.get("pill") {
            self.pill.apply(v, "island.pill", &mut rejected);
        }
        macro_rules! boolean {
            ($key:literal, $field:expr) => {
                if let Some(v) = obj.get($key) {
                    match v.as_bool() {
                        Some(b) => $field = b,
                        None => rejected.push(format!("island.{}", $key)),
                    }
                }
            };
        }
        boolean!("completionReply", self.completion_reply);
        boolean!("autoExpand", self.auto_expand);
        boolean!("hoverOpen", self.hover_open);
        boolean!("debugTools", self.debug_tools);
        if let Some(v) = obj.get("cardSecs") {
            match v.as_u64().filter(|n| (3..=60).contains(n)) {
                Some(n) => self.card_secs = n as u32,
                None => rejected.push("island.cardSecs".into()),
            }
        }
        rejected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_keep_the_notch_as_it_was() {
        let p = IslandPrefs::default();
        assert_eq!((p.notch.right_slot, p.notch.center_label), (RightSlot::None, CenterLabel::Off));
        assert_eq!(p.notch.completed_stale_threshold.ms(), Some(300_000));
        assert_eq!(StaleThreshold::Never.ms(), None);
    }

    /// Open Island's `islandAppearancePreferencesPersistPerDisplayProfile`: the two profiles do not share a choice.
    #[test]
    fn the_profiles_are_independent() {
        let mut p = IslandPrefs::default();
        assert!(p
            .apply_patch(&json!({"notch": {"usageDisplay": "hidden", "sessionGroup": "state", "stateIndicator": "bar", "completedStaleThreshold": "twoMinutes"},
                                  "pill": {"usageDisplay": "compact", "sessionGroup": "project", "stateIndicator": "tint", "completedStaleThreshold": "never"}}))
            .is_empty());
        assert_eq!((p.profile(true).usage_display, p.profile(true).session_group, p.profile(true).state_indicator), (UsageDisplay::Hidden, SessionGroup::State, StateIndicator::Bar));
        assert_eq!((p.profile(false).usage_display, p.profile(false).session_group, p.profile(false).state_indicator), (UsageDisplay::Compact, SessionGroup::Project, StateIndicator::Tint));
        assert_eq!((p.profile(true).completed_stale_threshold, p.profile(false).completed_stale_threshold), (StaleThreshold::TwoMinutes, StaleThreshold::Never));
    }

    #[test]
    fn a_bad_field_is_rejected_alone() {
        let mut p = IslandPrefs::default();
        let mut r = p.apply_patch(&json!({"notch": {"rightSlot": "agents", "background": "red"}, "cardSecs": 1, "hoverOpen": false, "autoExpand": "yes"}));
        r.sort();
        assert_eq!(r, ["island.autoExpand", "island.cardSecs", "island.notch.background"]);
        assert_eq!((p.notch.right_slot, p.notch.background, p.hover_open, p.card_secs, p.auto_expand), (RightSlot::Agents, Background::Graphite, false, 10, true));
    }

    #[test]
    fn serializes_for_the_settings_page() {
        let v = serde_json::to_value(IslandPrefs::default()).unwrap();
        assert_eq!(v["notch"]["sessionSort"], "attention");
        assert_eq!(v["pill"]["background"], "graphite");
        assert_eq!(v["cardSecs"], 10);
    }

    /// Nothing about the island moves or looks different until the user picks something.
    #[test]
    fn the_animation_defaults_look_like_the_island_did_before() {
        let a = Appearance::default();
        assert_eq!((a.activity_idle, a.activity_running, a.activity_waiting), (Activity::None, Activity::None, Activity::None));
        assert_eq!((a.glow, a.open_animation, a.animation_speed), (Glow::Subtle, OpenAnimation::Spring, 100));
        assert_eq!((a.dot_pulse, a.row_shimmer, a.needs_glow, a.completion_flash, a.row_stagger, a.tick_numbers), (true, false, false, false, false, false));
        assert_eq!((a.activity("idle"), a.activity("running"), a.activity("waiting")), (Activity::None, Activity::None, Activity::None));
    }

    #[test]
    fn the_animation_choices_are_set_per_profile_and_by_name() {
        let mut p = IslandPrefs::default();
        let r = p.apply_patch(&json!({
            "notch": {"activityIdle": "bars", "activityRunning": "comet", "activityWaiting": "pulseRing", "glow": "vivid", "openAnimation": "bouncy", "animationSpeed": 150,
                      "dotPulse": false, "rowShimmer": true, "needsGlow": true, "completionFlash": true, "rowStagger": true, "tickNumbers": true},
            "pill": {"activityRunning": "typing", "openAnimation": "instant", "animationSpeed": 50}
        }));
        assert!(r.is_empty(), "{r:?}");
        let n = p.profile(true);
        assert_eq!((n.activity("idle"), n.activity("running"), n.activity("waiting")), (Activity::Bars, Activity::Comet, Activity::PulseRing));
        assert_eq!((n.glow, n.open_animation, n.animation_speed), (Glow::Vivid, OpenAnimation::Bouncy, 150));
        assert_eq!((n.dot_pulse, n.row_shimmer, n.needs_glow, n.completion_flash, n.row_stagger, n.tick_numbers), (false, true, true, true, true, true));
        let q = p.profile(false);
        assert_eq!((q.activity("running"), q.activity("idle"), q.open_animation, q.animation_speed, q.glow), (Activity::Typing, Activity::None, OpenAnimation::Instant, 50, Glow::Subtle));
        for (name, a) in [("bars", Activity::Bars), ("waveform", Activity::Waveform), ("pulseRing", Activity::PulseRing), ("orbit", Activity::Orbit), ("spinner", Activity::Spinner), ("typing", Activity::Typing), ("comet", Activity::Comet), ("scanline", Activity::Scanline), ("none", Activity::None)] {
            assert_eq!((Activity::parse(name), a.as_str()), (Some(a), name));
        }
    }

    #[test]
    fn the_card_transition_defaults_to_the_blur_morph_and_is_chosen_per_profile() {
        let mut p = IslandPrefs::default();
        assert_eq!((p.notch.card_transition, p.pill.card_transition), (CardTransition::Blur, CardTransition::Blur));
        assert!(p.apply_patch(&json!({"notch": {"cardTransition": "slide"}, "pill": {"cardTransition": "none"}})).is_empty());
        assert_eq!((p.notch.card_transition, p.pill.card_transition), (CardTransition::Slide, CardTransition::None));
        assert_eq!(p.apply_patch(&json!({"notch": {"cardTransition": "Blur"}})), ["island.notch.cardTransition"]);
        assert_eq!(p.notch.card_transition, CardTransition::Slide, "an unknown value keeps the old one");
        for (name, t) in [("blur", CardTransition::Blur), ("slide", CardTransition::Slide), ("fade", CardTransition::Fade), ("none", CardTransition::None)] {
            assert_eq!((CardTransition::parse(name), t.as_str()), (Some(t), name));
        }
    }

    #[test]
    fn an_unknown_animation_value_is_rejected_and_keeps_the_old_one() {
        let mut p = IslandPrefs::default();
        let mut r = p.apply_patch(&json!({"notch": {"activityIdle": "fireworks", "glow": 3, "openAnimation": "Spring", "animationSpeed": 20, "dotPulse": "no", "rowStagger": true}, "pill": {"animationSpeed": 201}}));
        r.sort();
        assert_eq!(r, ["island.notch.activityIdle", "island.notch.animationSpeed", "island.notch.dotPulse", "island.notch.glow", "island.notch.openAnimation", "island.pill.animationSpeed"]);
        assert_eq!((p.notch.activity_idle, p.notch.glow, p.notch.open_animation, p.notch.animation_speed, p.notch.dot_pulse, p.pill.animation_speed), (Activity::None, Glow::Subtle, OpenAnimation::Spring, 100, true, 100));
        assert!(p.notch.row_stagger, "the valid field of the same patch still applies");
        assert!(p.apply_patch(&json!({"notch": {"animationSpeed": 1.5}})).contains(&"island.notch.animationSpeed".to_string()), "a fraction is not a percent");
    }

    #[test]
    fn the_animation_choices_serialize_under_their_page_names() {
        let v = serde_json::to_value(IslandPrefs::default()).unwrap();
        for key in ["activityIdle", "activityRunning", "activityWaiting", "glow", "openAnimation", "cardTransition", "animationSpeed", "dotPulse", "rowShimmer", "needsGlow", "completionFlash", "rowStagger", "tickNumbers"] {
            assert!(v["notch"].get(key).is_some() && v["pill"].get(key).is_some(), "{key}");
        }
        assert_eq!((v["notch"]["activityRunning"].as_str(), v["notch"]["glow"].as_str(), v["pill"]["animationSpeed"].as_u64()), (Some("none"), Some("subtle"), Some(100)));
    }
}
