//! User preferences (`settings.json` in the app-support folder), shared by the menu-bar app and the companion windows.
//!
//! One code path reads every change: [`Settings::apply_patch`] takes a (possibly partial) JSON object, validates each field on its
//! own, keeps the old value for anything invalid and reports what it rejected. Loading the file is the same call on top of the
//! defaults, so a hand-edited or older file can never stop the app from starting.

use crate::paths;
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;

pub const SITE_KEYS: [&str; 3] = ["instagram", "x", "youtube"];
pub const DEFAULT_TOGGLE_AUTOMATION: &str = "Control+Alt+KeyW";
pub const DEFAULT_TOGGLE_WIDGET: &str = "Control+Alt+KeyH";
pub const DEFAULT_OPEN_SETTINGS: &str = "Control+Alt+Comma";

macro_rules! string_enum {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? } default $default:ident) => {
        #[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
        pub enum $name { $( #[serde(rename = $text)] $variant ),+ }
        impl $name {
            pub fn as_str(self) -> &'static str { match self { $( $name::$variant => $text ),+ } }
            pub fn parse(s: &str) -> Option<$name> { match s { $( $text => Some($name::$variant), )+ _ => None } }
        }
        impl Default for $name { fn default() -> Self { $name::$default } }
    };
}

string_enum!(Appearance { System => "system", Light => "light", Dark => "dark" } default System);
string_enum!(WidgetPosition { TopRight => "top-right", TopCenter => "top-center", BottomRight => "bottom-right", BottomLeft => "bottom-left" } default BottomRight);
/// Where a fresh install puts the widget: at the top centre of the screen, which on a MacBook is the camera notch and on Windows the
/// notch-style island. Existing installs keep the position they chose.
pub const DEFAULT_WIDGET_POSITION: WidgetPosition = if cfg!(any(windows, target_os = "macos")) { WidgetPosition::TopCenter } else { WidgetPosition::BottomRight };
string_enum!(MascotIntensity { Subtle => "subtle", Playful => "playful" } default Subtle);
string_enum!(OnFinish { Hide => "hide", Close => "close" } default Hide);
// The language of every page and menu: `system` follows the operating system (see `crate::i18n`), the others are the languages
// Open Island ships. A new language needs its table in `i18n.rs` and in `crates/waitplay-app/assets/i18n.js`.
string_enum!(Language { System => "system", En => "en", ZhHans => "zh-Hans", ZhHant => "zh-Hant" } default System);

/// Which display the widget is on: `auto` (the display with the camera notch, else the main display, as Open Island does), `main`,
/// `cursor` (the display the pointer is on), `active` (the display of the window in front) or the stable id of one display.
pub const DISPLAY_AUTO: &str = "auto";
pub const DISPLAY_KEYWORDS: [&str; 4] = ["auto", "main", "cursor", "active"];

/// A display choice as the settings file and the page may carry it. Open Island stored a transient display number (`display-<n>`)
/// before it moved to stable ids: that one cannot be matched after a hotplug, so it restores as automatic.
pub fn restored_display_choice(s: &str) -> Option<String> {
    if s.is_empty() || s.chars().count() > 200 || s.chars().any(char::is_control) {
        return None;
    }
    Some(if s.starts_with("display-") { DISPLAY_AUTO.to_string() } else { s.to_string() })
}

#[derive(Serialize, Clone, PartialEq, Eq, Debug)]
pub struct Platforms {
    pub instagram: bool,
    pub x: bool,
    pub youtube: bool,
}

impl Platforms {
    pub fn get(&self, key: &str) -> Option<bool> {
        match key {
            "instagram" => Some(self.instagram),
            "x" => Some(self.x),
            "youtube" => Some(self.youtube),
            _ => None,
        }
    }
    fn set(&mut self, key: &str, on: bool) {
        match key {
            "instagram" => self.instagram = on,
            "x" => self.x = on,
            "youtube" => self.youtube = on,
            _ => {}
        }
    }
    pub fn first_enabled(&self) -> Option<&'static str> {
        SITE_KEYS.iter().copied().find(|k| self.get(k) == Some(true))
    }
}

#[derive(Serialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Shortcuts {
    pub toggle_automation: String,
    pub toggle_widget: String,
    pub open_settings: String,
}

/// One SSH machine: `user@host` as ssh takes it, and whether the app keeps the forward to this machine's bridge open.
#[derive(Serialize, Clone, PartialEq, Eq, Debug)]
pub struct RemoteHost {
    pub target: String,
    pub tunnel: bool,
}

/// At most this many machines are remembered.
pub const MAX_REMOTE_HOSTS: usize = 16;

/// `[{ "target": "user@host", "tunnel": bool }]` (a plain string is a target with the tunnel off). Every target must pass
/// `remote::validate_ssh_target`; a repeated target (any case) is kept once. `None` for anything else, so one bad entry rejects the list.
pub fn parse_remote_hosts(v: &Value) -> Option<Vec<RemoteHost>> {
    let items = v.as_array().filter(|a| a.len() <= MAX_REMOTE_HOSTS)?;
    let mut out: Vec<RemoteHost> = Vec::new();
    for item in items {
        let (target, tunnel) = match item {
            Value::String(s) => (s.as_str(), false),
            Value::Object(o) => (o.get("target")?.as_str()?, o.get("tunnel").map_or(Some(false), Value::as_bool)?),
            _ => return None,
        };
        let target = target.trim();
        crate::remote::validate_ssh_target(target).ok()?;
        if !out.iter().any(|h| h.target.eq_ignore_ascii_case(target)) {
            out.push(RemoteHost { target: target.to_string(), tunnel });
        }
    }
    Some(out)
}

#[derive(Serialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub launch_at_login: bool,
    pub auto_start_automation: bool,
    pub show_widget: bool,
    pub show_dock_icon: bool,
    pub appearance: Appearance,
    pub language: Language,
    pub widget_position: WidgetPosition,
    /// The display the widget is shown on (see [`DISPLAY_AUTO`]) and the name that display had when it was chosen, so a display that
    /// is unplugged for a while is still listed by name. The title is internal: the app fills it in when a display is picked.
    pub widget_display: String,
    pub widget_display_title: String,
    pub widget_compact: bool,
    pub widget_show_status: bool,
    pub platforms: Platforms,
    pub preferred_platform: String,
    pub on_finish: OnFinish,
    pub shortcuts: Shortcuts,
    /// Agents whose watcher process Vibe Play runs (`opencode`, `codex`, ...). Internal: the settings page changes it through the
    /// install/remove actions, not through `set`.
    pub watchers: Vec<String>,
    /// Island notifications (toasts) on/off and how long one stays, in seconds.
    pub notifications: bool,
    pub notification_secs: u32,
    /// Answer an agent's permission questions (allow / deny) from the widget instead of its terminal. Needs the agent's permission hook.
    pub approve_from_notch: bool,
    /// Sounds: a global mute, volume 0 to 100, which sound plays, and which events play it.
    pub sound_muted: bool,
    pub sound_volume: u32,
    pub sound_name: String,
    /// File name of the user's own sound inside the app-support `sounds` folder (`custom.wav`, ...); empty when there is none.
    /// Internal: the app sets it when the user picks a file, the page cannot point it anywhere else.
    pub sound_custom_file: String,
    pub sound_events: SoundEvents,
    /// The animated companion in the island: on/off, how lively, idle animations, pointer eyes, and a manual reduce-motion switch
    /// (the system's reduce-motion setting is honoured by the page on top of this).
    pub mascot: bool,
    pub mascot_intensity: MascotIntensity,
    pub mascot_idle: bool,
    pub mascot_pointer: bool,
    pub reduce_motion: bool,
    /// Hook automation: Vibe Play repairs an agent's hooks by itself when the app moved or an agent update removed them (only for agents
    /// the user connected), and checks GitHub for a newer release about once a day (it only tells, never downloads).
    pub auto_repair_hooks: bool,
    pub update_checks: bool,
    /// macOS (Sparkle): a found update is downloaded in the background; installing and relaunching still asks.
    pub update_auto_download: bool,
    /// Open Island's behaviour switches: a pending permission or question keeps the island open until it is answered; a finished task is
    /// not announced while its own terminal is in front; a light trackpad tap when the island opens on hover (macOS).
    pub keep_open_until_decision: bool,
    pub suppress_frontmost_notifications: bool,
    pub haptic_feedback: bool,
    /// Which events may show a notification (on top of the master switch `notifications`), and whether Codex's rate limits are shown in Usage.
    pub notification_events: NotificationEvents,
    pub show_codex_usage: bool,
    /// Ask Anthropic for Claude Code's live 5-hour and 7-day limits with Claude Code's own sign-in (see `claude_oauth` in the app). Off: only
    /// the numbers Claude Code hands to its status line are used, and the sign-in file is never opened.
    pub claude_live_usage: bool,
    /// What the island shows and how it behaves (see `island_prefs`): one set of choices per display profile and the behaviour switches.
    pub island: crate::island_prefs::IslandPrefs,
    /// The folder the user chose for Claude Code's configuration (Open Island's `claude.configDirectory`): it wins over `CLAUDE_CONFIG_DIR`
    /// and `~/.claude`. Empty means none was chosen. Internal: the app sets it when the user picks a folder.
    pub claude_config_dir: String,
    /// Machines Claude Code runs on over SSH (Open Island's "Remote" section): the hook client is deployed to each, and the app can keep the
    /// SSH forward to its bridge open (see `remote`). Internal: the app changes the list through its own add / remove actions.
    pub remote_hosts: Vec<RemoteHost>,
    /// Phone notifications: the relay on the local network that lets a phone answer permission requests (see `waitplay-bridge::watch`).
    pub watch_relay: bool,
}

/// Built-in sounds (synthesized by the app, so nothing to license): `classic` is the system alert sound on a Mac.
pub const SOUND_NAMES: [&str; 6] = ["soft", "chime", "retro", "gentle", "futuristic", "classic"];
pub const CUSTOM_SOUND_EXTENSIONS: [&str; 6] = ["wav", "aiff", "aif", "caf", "mp3", "m4a"];

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SoundEvents {
    pub started: bool,
    pub completed: bool,
    pub all_done: bool,
    pub error: bool,
    pub opened: bool,
    /// A permission request or a question appeared: Open Island's notification sound for an actionable card.
    pub waiting: bool,
}

/// Which kinds of island notification are allowed. `done` covers one agent finishing and every agent having finished.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct NotificationEvents {
    pub started: bool,
    pub waiting: bool,
    pub done: bool,
    pub error: bool,
    pub ready: bool,
}

/// `custom.<ext>` with a supported extension: the only file name `sound_custom_file` may hold.
pub fn valid_custom_sound_file(s: &str) -> bool {
    s.is_empty() || s.strip_prefix("custom.").is_some_and(|e| CUSTOM_SOUND_EXTENSIONS.contains(&e))
}

/// The folder the user may choose for Claude Code's configuration: empty (none chosen) or an absolute path of reasonable length.
pub fn valid_config_dir(s: &str) -> bool {
    s.is_empty() || (s.chars().count() <= 400 && !s.chars().any(char::is_control) && std::path::Path::new(s).is_absolute())
}

/// The Claude configuration folder the user chose in Settings (Open Island's `ClaudeConfigDirectory.customDirectory`), read straight
/// from the settings file because the hook programs and the watchers have no `Settings` in memory. `None` when none was chosen.
pub fn claude_config_dir_setting() -> Option<PathBuf> {
    claude_config_dir_setting_in(&Settings::path())
}

pub fn claude_config_dir_setting_in(path: &std::path::Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let dir = v.get("claudeConfigDir")?.as_str().filter(|s| !s.is_empty() && valid_config_dir(s))?;
    Some(PathBuf::from(dir))
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            launch_at_login: false,
            auto_start_automation: true,
            show_widget: true,
            show_dock_icon: false,
            appearance: Appearance::System,
            language: Language::System,
            widget_position: DEFAULT_WIDGET_POSITION,
            widget_display: DISPLAY_AUTO.into(),
            widget_display_title: String::new(),
            widget_compact: false,
            widget_show_status: true,
            platforms: Platforms { instagram: true, x: true, youtube: true },
            preferred_platform: "instagram".into(),
            on_finish: OnFinish::Hide,
            shortcuts: Shortcuts { toggle_automation: DEFAULT_TOGGLE_AUTOMATION.into(), toggle_widget: DEFAULT_TOGGLE_WIDGET.into(), open_settings: DEFAULT_OPEN_SETTINGS.into() },
            watchers: Vec::new(),
            notifications: true,
            notification_secs: 5,
            approve_from_notch: true,
            sound_muted: false,
            sound_volume: 70,
            sound_name: "gentle".into(),
            sound_custom_file: String::new(),
            sound_events: SoundEvents { started: false, completed: true, all_done: false, error: false, opened: false, waiting: true },
            mascot: true,
            mascot_intensity: MascotIntensity::Subtle,
            mascot_idle: true,
            mascot_pointer: true,
            reduce_motion: false,
            auto_repair_hooks: true,
            update_checks: true,
            update_auto_download: true,
            keep_open_until_decision: false,
            suppress_frontmost_notifications: true,
            haptic_feedback: false,
            notification_events: NotificationEvents { started: true, waiting: true, done: true, error: true, ready: true },
            show_codex_usage: true,
            claude_live_usage: true,
            island: crate::island_prefs::IslandPrefs::default(),
            claude_config_dir: String::new(),
            remote_hosts: Vec::new(),
            watch_relay: false,
        }
    }
}

/// A shortcut is `Modifier+Modifier+Code` made of letters and digits only (what `KeyboardEvent.code` produces).
pub fn valid_shortcut_text(s: &str) -> bool {
    !s.is_empty() && s.len() <= 48 && s.split('+').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

impl Settings {
    pub fn path() -> PathBuf {
        paths::app_support_dir().join("settings.json")
    }

    /// The saved settings; defaults for a missing file and for every field that is missing or invalid.
    pub fn load() -> Settings {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &std::path::Path) -> Settings {
        let mut s = Settings::default();
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                let _ = s.apply_patch(&v);
            }
        }
        s
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        let body = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        paths::write_atomic(path, &body)
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Applies the fields present in `patch`. Returns the names of the fields that were rejected (they keep their old value).
    pub fn apply_patch(&mut self, patch: &Value) -> Vec<String> {
        let mut rejected = Vec::new();
        let Some(obj) = patch.as_object() else { return vec!["(not an object)".into()] };

        macro_rules! boolean {
            ($key:literal, $field:expr) => {
                if let Some(v) = obj.get($key) {
                    match v.as_bool() {
                        Some(b) => $field = b,
                        None => rejected.push($key.to_string()),
                    }
                }
            };
        }
        boolean!("launchAtLogin", self.launch_at_login);
        boolean!("autoStartAutomation", self.auto_start_automation);
        boolean!("showWidget", self.show_widget);
        boolean!("showDockIcon", self.show_dock_icon);
        boolean!("widgetCompact", self.widget_compact);
        boolean!("widgetShowStatus", self.widget_show_status);
        boolean!("notifications", self.notifications);
        boolean!("approveFromNotch", self.approve_from_notch);
        boolean!("soundMuted", self.sound_muted);
        boolean!("mascot", self.mascot);
        boolean!("mascotIdle", self.mascot_idle);
        boolean!("mascotPointer", self.mascot_pointer);
        boolean!("reduceMotion", self.reduce_motion);
        boolean!("autoRepairHooks", self.auto_repair_hooks);
        boolean!("updateChecks", self.update_checks);
        boolean!("updateAutoDownload", self.update_auto_download);
        boolean!("keepOpenUntilDecision", self.keep_open_until_decision);
        boolean!("suppressFrontmostNotifications", self.suppress_frontmost_notifications);
        boolean!("hapticFeedback", self.haptic_feedback);
        boolean!("showCodexUsage", self.show_codex_usage);
        boolean!("claudeLiveUsage", self.claude_live_usage);
        boolean!("watchRelay", self.watch_relay);
        if let Some(v) = obj.get("island") {
            rejected.extend(self.island.apply_patch(v));
        }
        if let Some(v) = obj.get("claudeConfigDir") {
            match v.as_str().filter(|s| valid_config_dir(s)) {
                Some(d) => self.claude_config_dir = d.to_string(),
                None => rejected.push("claudeConfigDir".into()),
            }
        }
        if let Some(v) = obj.get("notificationEvents") {
            match v.as_object() {
                Some(m) => {
                    for (k, val) in m {
                        let slot = match k.as_str() {
                            "started" => Some(&mut self.notification_events.started),
                            "waiting" => Some(&mut self.notification_events.waiting),
                            "done" => Some(&mut self.notification_events.done),
                            "error" => Some(&mut self.notification_events.error),
                            "ready" => Some(&mut self.notification_events.ready),
                            _ => None,
                        };
                        match (slot, val.as_bool()) {
                            (Some(s), Some(b)) => *s = b,
                            _ => rejected.push(format!("notificationEvents.{}", k)),
                        }
                    }
                }
                None => rejected.push("notificationEvents".into()),
            }
        }
        for (key, ok) in [("notificationSecs", 2..=15u64), ("soundVolume", 0..=100u64)] {
            if let Some(v) = obj.get(key) {
                match v.as_u64().filter(|n| ok.contains(n)) {
                    Some(n) if key == "soundVolume" => self.sound_volume = n as u32,
                    Some(n) => self.notification_secs = n as u32,
                    None => rejected.push(key.to_string()),
                }
            }
        }
        if let Some(v) = obj.get("soundName") {
            match v.as_str().filter(|s| SOUND_NAMES.contains(s) || *s == "custom") {
                Some(n) => self.sound_name = n.to_string(),
                None => rejected.push("soundName".into()),
            }
        }
        if let Some(v) = obj.get("soundCustomFile") {
            match v.as_str().filter(|s| valid_custom_sound_file(s)) {
                Some(f) => self.sound_custom_file = f.to_string(),
                None => rejected.push("soundCustomFile".into()),
            }
        }
        if let Some(v) = obj.get("soundEvents") {
            match v.as_object() {
                Some(m) => {
                    for (k, val) in m {
                        let slot = match k.as_str() {
                            "started" => Some(&mut self.sound_events.started),
                            "completed" => Some(&mut self.sound_events.completed),
                            "allDone" => Some(&mut self.sound_events.all_done),
                            "error" => Some(&mut self.sound_events.error),
                            "opened" => Some(&mut self.sound_events.opened),
                            "waiting" => Some(&mut self.sound_events.waiting),
                            _ => None,
                        };
                        match (slot, val.as_bool()) {
                            (Some(s), Some(b)) => *s = b,
                            _ => rejected.push(format!("soundEvents.{}", k)),
                        }
                    }
                }
                None => rejected.push("soundEvents".into()),
            }
        }

        macro_rules! choice {
            ($key:literal, $ty:ty, $field:expr) => {
                if let Some(v) = obj.get($key) {
                    match v.as_str().and_then(<$ty>::parse) {
                        Some(x) => $field = x,
                        None => rejected.push($key.to_string()),
                    }
                }
            };
        }
        choice!("appearance", Appearance, self.appearance);
        choice!("widgetPosition", WidgetPosition, self.widget_position);
        choice!("language", Language, self.language);
        if let Some(v) = obj.get("widgetDisplay") {
            match v.as_str().and_then(restored_display_choice) {
                Some(d) => {
                    if d != self.widget_display {
                        self.widget_display_title.clear(); // another display: the old name no longer describes it
                    }
                    self.widget_display = d;
                }
                None => rejected.push("widgetDisplay".into()),
            }
        }
        if let Some(v) = obj.get("widgetDisplayTitle") {
            match v.as_str().filter(|s| s.chars().count() <= 120 && !s.chars().any(char::is_control)) {
                Some(t) => self.widget_display_title = t.to_string(),
                None => rejected.push("widgetDisplayTitle".into()),
            }
        }
        if DISPLAY_KEYWORDS.contains(&self.widget_display.as_str()) {
            self.widget_display_title.clear(); // a keyword has no remembered name
        }
        choice!("onFinish", OnFinish, self.on_finish);
        choice!("mascotIntensity", MascotIntensity, self.mascot_intensity);

        if let Some(v) = obj.get("preferredPlatform") {
            match v.as_str().filter(|s| SITE_KEYS.contains(s)) {
                Some(k) => self.preferred_platform = k.to_string(),
                None => rejected.push("preferredPlatform".into()),
            }
        }
        if let Some(v) = obj.get("platforms") {
            match v.as_object() {
                Some(m) => {
                    for (k, val) in m {
                        match (SITE_KEYS.contains(&k.as_str()), val.as_bool()) {
                            (true, Some(b)) => self.platforms.set(k, b),
                            _ => rejected.push(format!("platforms.{}", k)),
                        }
                    }
                }
                None => rejected.push("platforms".into()),
            }
        }
        if let Some(v) = obj.get("shortcuts") {
            match v.as_object() {
                Some(m) => {
                    for (k, val) in m {
                        let text = val.as_str().filter(|s| valid_shortcut_text(s));
                        match (k.as_str(), text) {
                            ("toggleAutomation", Some(t)) => self.shortcuts.toggle_automation = t.to_string(),
                            ("openSettings", Some(t)) => self.shortcuts.open_settings = t.to_string(),
                            ("toggleWidget", Some(t)) => self.shortcuts.toggle_widget = t.to_string(),
                            _ => rejected.push(format!("shortcuts.{}", k)),
                        }
                    }
                }
                None => rejected.push("shortcuts".into()),
            }
        }
        if let Some(v) = obj.get("watchers") {
            let list: Option<Vec<String>> = v.as_array().and_then(|a| {
                a.iter()
                    .map(|x| x.as_str().filter(|s| !s.is_empty() && s.len() <= 24 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')).map(str::to_string))
                    .collect()
            });
            match list {
                Some(mut l) if l.len() <= 16 => {
                    l.sort();
                    l.dedup();
                    self.watchers = l;
                }
                _ => rejected.push("watchers".into()),
            }
        }
        if let Some(v) = obj.get("remoteHosts") {
            match parse_remote_hosts(v) {
                Some(list) => self.remote_hosts = list,
                None => rejected.push("remoteHosts".into()),
            }
        }
        self.normalize();
        rejected
    }

    /// Invariants: at least one platform is on, and the preferred platform is one of the enabled ones.
    pub fn normalize(&mut self) {
        if self.platforms.first_enabled().is_none() {
            self.platforms.set(&self.preferred_platform.clone(), true);
        }
        if self.platforms.get(&self.preferred_platform) != Some(true) {
            self.preferred_platform = self.platforms.first_enabled().unwrap_or("instagram").to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_round_trip_through_json() {
        let d = Settings::default();
        let mut back = Settings { launch_at_login: true, ..Settings::default() };
        assert!(back.apply_patch(&d.to_json()).is_empty());
        assert_eq!(back, d);
    }

    #[test]
    fn partial_patch_only_touches_named_fields() {
        let mut s = Settings::default();
        assert!(s.apply_patch(&json!({"platforms": {"x": false}, "widgetPosition": "top-right"})).is_empty());
        assert_eq!(s.platforms, Platforms { instagram: true, x: false, youtube: true });
        assert_eq!(s.widget_position, WidgetPosition::TopRight);
        assert_eq!(s.on_finish, OnFinish::Hide);
    }

    #[test]
    fn invalid_fields_are_rejected_individually() {
        let mut s = Settings::default();
        let rejected = s.apply_patch(&json!({"widgetPosition": "middle", "showWidget": "yes", "appearance": "dark", "shortcuts": {"toggleWidget": "Ctrl+Alt+K!"}}));
        let mut rejected = rejected;
        rejected.sort();
        assert_eq!(rejected, ["shortcuts.toggleWidget", "showWidget", "widgetPosition"]);
        assert_eq!(s.appearance, Appearance::Dark, "valid siblings still apply");
        assert_eq!(s.widget_position, DEFAULT_WIDGET_POSITION);
        assert!(s.show_widget);
        assert_eq!(s.shortcuts.toggle_widget, DEFAULT_TOGGLE_WIDGET);
    }

    #[test]
    fn at_least_one_platform_stays_on_and_preferred_follows() {
        let mut s = Settings::default();
        s.apply_patch(&json!({"platforms": {"instagram": false}}));
        assert_eq!(s.preferred_platform, "x");
        s.apply_patch(&json!({"platforms": {"x": false, "youtube": false}}));
        assert!(SITE_KEYS.iter().any(|k| s.platforms.get(k) == Some(true)), "never all off");
        assert_eq!(s.platforms.get(&s.preferred_platform), Some(true));
    }

    #[test]
    fn disabled_platform_cannot_become_preferred_by_patch() {
        let mut s = Settings::default();
        s.apply_patch(&json!({"platforms": {"youtube": false}, "preferredPlatform": "youtube"}));
        assert_eq!(s.preferred_platform, "instagram");
    }

    #[test]
    fn save_and_load_survive_garbage() {
        let dir = std::env::temp_dir().join(format!("wp-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("settings.json");
        assert_eq!(Settings::load_from(&p), Settings::default(), "missing file");
        let s = Settings { widget_compact: true, on_finish: OnFinish::Close, ..Settings::default() };
        s.save_to(&p).unwrap();
        assert_eq!(Settings::load_from(&p), s);
        std::fs::write(&p, "{ not json").unwrap();
        assert_eq!(Settings::load_from(&p), Settings::default(), "corrupt file");
        std::fs::write(&p, r#"{"onFinish":"close","widgetPosition":42,"future":1}"#).unwrap();
        let l = Settings::load_from(&p);
        assert_eq!((l.on_finish, l.widget_position), (OnFinish::Close, DEFAULT_WIDGET_POSITION));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_uses_the_ui_field_names() {
        let v = Settings::default().to_json();
        assert_eq!(v["widgetPosition"], DEFAULT_WIDGET_POSITION.as_str());
        assert_eq!(v["shortcuts"]["toggleAutomation"], DEFAULT_TOGGLE_AUTOMATION);
        assert_eq!(v["platforms"]["x"], true);
        assert_eq!(v["onFinish"], "hide");
    }

    #[test]
    fn watcher_list_is_validated_sorted_and_deduplicated() {
        let mut s = Settings::default();
        assert!(s.apply_patch(&json!({"watchers": ["opencode", "codex", "opencode"]})).is_empty());
        assert_eq!(s.watchers, ["codex", "opencode"]);
        assert_eq!(s.apply_patch(&json!({"watchers": ["ok", "Bad Name"]})), ["watchers"]);
        assert_eq!(s.apply_patch(&json!({"watchers": "codex"})), ["watchers"]);
        assert_eq!(s.watchers, ["codex", "opencode"], "rejected values change nothing");
        assert!(s.apply_patch(&json!({"watchers": []})).is_empty());
        assert!(s.watchers.is_empty());
    }
}

#[cfg(test)]
mod sound_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sound_and_notification_fields_are_validated_individually() {
        let mut s = Settings::default();
        assert!(s.sound_events.completed && !s.sound_events.started, "completion sound is the default");
        assert!(s.apply_patch(&json!({"soundVolume": 40, "soundName": "retro", "soundMuted": true, "notificationSecs": 8, "soundEvents": {"started": true, "allDone": true}})).is_empty());
        assert_eq!((s.sound_volume, s.sound_name.as_str(), s.sound_muted, s.notification_secs), (40, "retro", true, 8));
        assert!(s.sound_events.started && s.sound_events.all_done && s.sound_events.completed);
        let mut bad = s.apply_patch(&json!({"soundVolume": 101, "soundName": "../../x", "notificationSecs": 1, "soundEvents": {"nope": true}, "soundCustomFile": "../evil.wav"}));
        bad.sort();
        assert_eq!(bad, ["notificationSecs", "soundCustomFile", "soundEvents.nope", "soundName", "soundVolume"]);
        assert_eq!(s.sound_volume, 40);
        assert!(s.apply_patch(&json!({"soundCustomFile": "custom.mp3", "soundName": "custom"})).is_empty());
        assert!(!valid_custom_sound_file("custom.exe") && !valid_custom_sound_file("other.wav") && valid_custom_sound_file(""));
    }
}

#[cfg(test)]
mod mascot_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mascot_preferences_default_to_subtle_and_validate() {
        let mut s = Settings::default();
        assert!(s.mascot && s.mascot_idle && s.mascot_pointer && !s.reduce_motion);
        assert_eq!(s.mascot_intensity, MascotIntensity::Subtle);
        assert!(s.apply_patch(&json!({"mascot": false, "mascotIntensity": "playful", "reduceMotion": true})).is_empty());
        assert!(!s.mascot && s.reduce_motion && s.mascot_intensity == MascotIntensity::Playful);
        assert_eq!(s.apply_patch(&json!({"mascotIntensity": "wild"})), ["mascotIntensity"]);
        assert_eq!(s.to_json()["mascotIntensity"], "playful");
    }
}

#[cfg(test)]
mod display_language_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn language_and_display_default_to_system_and_automatic() {
        let s = Settings::default();
        assert_eq!((s.language, s.widget_display.as_str(), s.widget_display_title.as_str()), (Language::System, "auto", ""));
        assert_eq!(s.to_json()["language"], "system");
        assert_eq!(s.to_json()["widgetDisplay"], "auto");
    }

    #[test]
    fn language_accepts_only_the_shipped_languages() {
        let mut s = Settings::default();
        for (text, lang) in [("en", Language::En), ("zh-Hans", Language::ZhHans), ("zh-Hant", Language::ZhHant), ("system", Language::System)] {
            assert!(s.apply_patch(&json!({ "language": text })).is_empty());
            assert_eq!(s.language, lang);
            assert_eq!(s.to_json()["language"], text);
        }
        s.apply_patch(&json!({"language": "zh-Hans"}));
        assert_eq!(s.apply_patch(&json!({"language": "fr"})), ["language"]);
        assert_eq!(s.apply_patch(&json!({"language": "zh-hans"})), ["language"], "codes are exact");
        assert_eq!(s.language, Language::ZhHans, "a rejected value changes nothing");
    }

    #[test]
    fn display_choice_is_validated_and_a_legacy_id_means_automatic() {
        let mut s = Settings::default();
        assert!(s.apply_patch(&json!({"widgetDisplay": "cursor"})).is_empty());
        assert_eq!(s.widget_display, "cursor");
        assert!(s.apply_patch(&json!({"widgetDisplay": "0F1C2B3A-1111-2222-3333-444455556666", "widgetDisplayTitle": "DELL P2723QE"})).is_empty());
        assert_eq!((s.widget_display.as_str(), s.widget_display_title.as_str()), ("0F1C2B3A-1111-2222-3333-444455556666", "DELL P2723QE"));
        // Open Island: "display-<CGDirectDisplayID>" cannot be matched safely after a hotplug, so it restores as automatic
        assert!(s.apply_patch(&json!({"widgetDisplay": "display-69733382"})).is_empty());
        assert_eq!((s.widget_display.as_str(), s.widget_display_title.as_str()), ("auto", ""));
        for bad in [json!(""), json!(7), json!("a\nb"), json!("x".repeat(201))] {
            assert_eq!(s.apply_patch(&json!({ "widgetDisplay": bad })), ["widgetDisplay"]);
        }
        assert_eq!(s.apply_patch(&json!({"widgetDisplayTitle": "a\u{7}"})), ["widgetDisplayTitle"]);
        assert_eq!(s.widget_display, "auto");
    }

    #[test]
    fn the_remembered_name_belongs_to_the_display_it_was_stored_with() {
        let mut s = Settings::default();
        s.apply_patch(&json!({"widgetDisplay": "win:a", "widgetDisplayTitle": "Left"}));
        // picking another display drops the old name; a keyword has no name at all
        s.apply_patch(&json!({"widgetDisplay": "win:b"}));
        assert_eq!(s.widget_display_title, "");
        s.apply_patch(&json!({"widgetDisplayTitle": "Right"}));
        s.apply_patch(&json!({"widgetDisplay": "main", "widgetDisplayTitle": "Right"}));
        assert_eq!((s.widget_display.as_str(), s.widget_display_title.as_str()), ("main", ""));
        // a file written by this version round-trips
        let mut a = Settings::default();
        a.apply_patch(&json!({"widgetDisplay": "win:a", "widgetDisplayTitle": "Left", "language": "zh-Hant"}));
        let mut b = Settings::default();
        assert!(b.apply_patch(&a.to_json()).is_empty());
        assert_eq!(a, b);
    }
}

#[cfg(test)]
mod hook_update_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn automation_and_behaviour_switches_default_to_open_islands_choices() {
        let s = Settings::default();
        assert!(s.auto_repair_hooks && s.update_checks && s.suppress_frontmost_notifications && s.show_codex_usage && s.claude_live_usage);
        assert!(!s.keep_open_until_decision && !s.haptic_feedback);
        assert_eq!(s.notification_events, NotificationEvents { started: true, waiting: true, done: true, error: true, ready: true });
        let j = s.to_json();
        assert_eq!((j["autoRepairHooks"].as_bool(), j["updateChecks"].as_bool(), j["notificationEvents"]["waiting"].as_bool()), (Some(true), Some(true), Some(true)));
    }

    #[test]
    fn the_new_switches_and_notification_kinds_are_validated_individually() {
        let mut s = Settings::default();
        assert!(s.apply_patch(&json!({"autoRepairHooks": false, "updateChecks": false, "keepOpenUntilDecision": true, "hapticFeedback": true, "showCodexUsage": false, "claudeLiveUsage": false, "suppressFrontmostNotifications": false, "notificationEvents": {"started": false, "error": false}})).is_empty());
        assert!(!s.auto_repair_hooks && !s.update_checks && s.keep_open_until_decision && s.haptic_feedback && !s.show_codex_usage && !s.claude_live_usage && !s.suppress_frontmost_notifications);
        assert_eq!(s.apply_patch(&json!({"claudeLiveUsage": "yes"})), ["claudeLiveUsage"]);
        assert!(!s.claude_live_usage, "a rejected value changes nothing");
        assert_eq!(s.notification_events, NotificationEvents { started: false, waiting: true, done: true, error: false, ready: true });
        let mut bad = s.apply_patch(&json!({"updateChecks": "yes", "notificationEvents": {"nope": true, "done": 3}}));
        bad.sort();
        assert_eq!(bad, ["notificationEvents.done", "notificationEvents.nope", "updateChecks"]);
        assert!(!s.update_checks, "a rejected value changes nothing");
        assert_eq!(s.apply_patch(&json!({"notificationEvents": 1})), ["notificationEvents"]);
        // what this version writes it reads back
        let mut back = Settings::default();
        assert!(back.apply_patch(&s.to_json()).is_empty());
        assert_eq!(back, s);
    }
}

#[cfg(test)]
mod admin_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_claude_folder_is_absolute_or_empty() {
        let abs = if cfg!(windows) { "C:\\Users\\me\\claude-work" } else { "/home/me/claude-work" };
        let mut s = Settings::default();
        assert!(s.apply_patch(&json!({ "claudeConfigDir": abs })).is_empty());
        assert_eq!(s.claude_config_dir, abs);
        assert_eq!(s.apply_patch(&json!({ "claudeConfigDir": "relative/dir" })), ["claudeConfigDir"]);
        assert_eq!(s.apply_patch(&json!({ "claudeConfigDir": "bad\nname" })), ["claudeConfigDir"]);
        assert_eq!(s.claude_config_dir, abs, "a rejected folder changes nothing");
        assert!(s.apply_patch(&json!({ "claudeConfigDir": "" })).is_empty(), "empty resets to the default");
        assert!(s.claude_config_dir.is_empty());
    }

    #[test]
    fn the_setting_file_is_read_without_the_rest_of_the_settings() {
        let dir = std::env::temp_dir().join(format!("wp-claude-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        assert_eq!(claude_config_dir_setting_in(&p), None, "no file");
        let abs = if cfg!(windows) { "C:\\work\\.claude" } else { "/work/.claude" };
        std::fs::write(&p, format!("{{\"claudeConfigDir\":{}}}", serde_json::to_string(abs).unwrap())).unwrap();
        assert_eq!(claude_config_dir_setting_in(&p), Some(PathBuf::from(abs)));
        std::fs::write(&p, r#"{"claudeConfigDir":"relative"}"#).unwrap();
        assert_eq!(claude_config_dir_setting_in(&p), None, "an invalid folder is ignored");
        std::fs::write(&p, r#"{"claudeConfigDir":""}"#).unwrap();
        assert_eq!(claude_config_dir_setting_in(&p), None, "empty means none");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_phone_relay_and_the_settings_shortcut_have_safe_defaults() {
        let s = Settings::default();
        assert!(!s.watch_relay, "the relay listens on the local network: never on by default");
        assert_eq!(s.shortcuts.open_settings, DEFAULT_OPEN_SETTINGS);
        let mut t = Settings::default();
        assert!(t.apply_patch(&json!({ "watchRelay": true, "shortcuts": { "openSettings": "Super+Shift+KeyS" } })).is_empty());
        assert!(t.watch_relay);
        assert_eq!(t.shortcuts.open_settings, "Super+Shift+KeyS");
        assert_eq!(t.apply_patch(&json!({ "shortcuts": { "openSettings": "Ctrl+" } })), ["shortcuts.openSettings"]);
        assert_eq!(t.apply_patch(&json!({ "watchRelay": "on" })), ["watchRelay"]);
    }
}

#[cfg(test)]
mod remote_host_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn remote_hosts_default_to_none_and_round_trip() {
        let mut s = Settings::default();
        assert!(s.remote_hosts.is_empty());
        assert!(s.apply_patch(&json!({"remoteHosts": [{"target": "me@build.example.com", "tunnel": true}, "dev"]})).is_empty());
        assert_eq!(s.remote_hosts, [RemoteHost { target: "me@build.example.com".into(), tunnel: true }, RemoteHost { target: "dev".into(), tunnel: false }]);
        let mut back = Settings::default();
        assert!(back.apply_patch(&s.to_json()).is_empty());
        assert_eq!(back.remote_hosts, s.remote_hosts);
    }

    #[test]
    fn a_bad_entry_rejects_the_whole_list_and_keeps_the_old_one() {
        let mut s = Settings::default();
        s.apply_patch(&json!({"remoteHosts": ["a@b"]}));
        for bad in [json!(["-oProxyCommand=x"]), json!(["a b"]), json!([""]), json!([5]), json!([{"target": "h", "tunnel": "yes"}]), json!("h"), json!(["h; rm -rf /"])] {
            assert_eq!(s.apply_patch(&json!({ "remoteHosts": bad })), ["remoteHosts"]);
            assert_eq!(s.remote_hosts.len(), 1);
        }
    }

    #[test]
    fn hosts_are_deduplicated_ignoring_case_and_capped() {
        assert_eq!(parse_remote_hosts(&json!(["A@h", "a@H", {"target": "a@h", "tunnel": true}])).unwrap().len(), 1);
        let many: Vec<String> = (0..=MAX_REMOTE_HOSTS).map(|i| format!("h{i}")).collect();
        assert!(parse_remote_hosts(&json!(many)).is_none());
        let ok: Vec<String> = (0..MAX_REMOTE_HOSTS).map(|i| format!("h{i}")).collect();
        assert_eq!(parse_remote_hosts(&json!(ok)).unwrap().len(), MAX_REMOTE_HOSTS);
    }
}
