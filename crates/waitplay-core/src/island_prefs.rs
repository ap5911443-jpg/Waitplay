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

/// `IslandAppearancePreferences`: everything that is chosen per display profile.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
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
}

impl Appearance {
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
        choice!("rightSlot", RightSlot, self.right_slot);
        choice!("centerLabel", CenterLabel, self.center_label);
        choice!("usageDisplay", UsageDisplay, self.usage_display);
        choice!("stateIndicator", StateIndicator, self.state_indicator);
        choice!("sessionGroup", SessionGroup, self.session_group);
        choice!("sessionSort", SessionSort, self.session_sort);
        choice!("completedStaleThreshold", StaleThreshold, self.completed_stale_threshold);
        choice!("background", Background, self.background);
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
}
