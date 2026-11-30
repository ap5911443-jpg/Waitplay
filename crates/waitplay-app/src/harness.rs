// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The runtime harness: launch switches read from the environment (`HarnessLaunchConfiguration.swift`), a timeline of startup milestones
//! and log lines (`HarnessRuntimeMonitor.swift`) and the artifacts written for a capture (`HarnessArtifactRecorder.swift`). Lets a
//! script start the app with `WAITPLAY_HARNESS_*` variables, let it run for a moment and read back what it did: how long the
//! start-up took, what the island and the settings page said, which sessions were listed.
//!
//! Open Island's recorder also saves a PNG of every window and the accessibility tree of the macOS windows. Vibe Play's windows are
//! web pages, so the equivalent is the page's own text: every label, button and text value on screen (see [`DOM_SCRIPT`]), reported by
//! the page through its IPC channel; no screenshot is taken.
//!
//! Variables (all optional): `WAITPLAY_HARNESS_SCENARIO` (a debug scenario of the island, by name), `WAITPLAY_HARNESS_INTERACTIVE`,
//! `WAITPLAY_HARNESS_PRESENT_OVERLAY`, `WAITPLAY_HARNESS_START_BRIDGE` (default on), `WAITPLAY_HARNESS_BOOT_ANIMATION` (default on),
//! `WAITPLAY_HARNESS_CAPTURE_DELAY_SECONDS`, `WAITPLAY_HARNESS_AUTO_EXIT_SECONDS`, `WAITPLAY_HARNESS_ARTIFACT_DIR`.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const ENV_PREFIX: &str = "WAITPLAY_HARNESS_";

/// `HarnessLaunchConfiguration`: how the app was asked to behave for a harness run. The defaults are a normal launch.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// The debug scenario's name as written (matched case-insensitively against the island's scenario list by whoever loads it).
    pub scenario: Option<String>,
    pub disables_overlay_event_monitoring: bool,
    pub present_overlay: bool,
    pub should_start_bridge: bool,
    pub should_perform_boot_animation: bool,
    pub capture_delay: Option<Duration>,
    pub auto_exit_after: Option<Duration>,
    pub artifact_dir: Option<PathBuf>,
}

impl Config {
    pub fn from_env() -> Config {
        let env: HashMap<String, String> = std::env::vars().filter(|(k, _)| k.starts_with(ENV_PREFIX)).collect();
        Config::from_map(&env)
    }

    pub fn from_map(env: &HashMap<String, String>) -> Config {
        let get = |name: &str| env.get(&format!("{}{}", ENV_PREFIX, name)).map(String::as_str);
        let scenario = get("SCENARIO").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        Config {
            disables_overlay_event_monitoring: scenario.is_some() && !bool_value(get("INTERACTIVE"), false),
            scenario,
            present_overlay: bool_value(get("PRESENT_OVERLAY"), false),
            should_start_bridge: bool_value(get("START_BRIDGE"), true),
            should_perform_boot_animation: bool_value(get("BOOT_ANIMATION"), true),
            capture_delay: seconds_value(get("CAPTURE_DELAY_SECONDS")),
            auto_exit_after: seconds_value(get("AUTO_EXIT_SECONDS")),
            artifact_dir: get("ARTIFACT_DIR").map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from),
        }
    }

    /// Whether any harness variable is set: a normal launch has none and pays nothing for the harness.
    pub fn active(&self) -> bool {
        *self != Config::from_map(&HashMap::new())
    }
}

/// `boolValue`: 1/true/yes/on and 0/false/no/off (any case, trimmed); anything else, and an absent value, is the default.
fn bool_value(raw: Option<&str>, default: bool) -> bool {
    match raw.map(|r| r.trim().to_lowercase()).as_deref() {
        Some("1" | "true" | "yes" | "on") => true,
        Some("0" | "false" | "no" | "off") => false,
        _ => default,
    }
}

/// `timeIntervalValue`: a positive number of seconds; zero, negative and text are no interval.
fn seconds_value(raw: Option<&str>) -> Option<Duration> {
    let s: f64 = raw?.trim().parse().ok()?;
    (s.is_finite() && s > 0.0 && s < 86_400.0).then(|| Duration::from_secs_f64(s))
}

/// `HarnessRuntimeEvent`.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub category: String,
    pub name: String,
    pub message: Option<String>,
    pub offset_seconds: f64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Milestone {
    pub name: String,
    pub offset_seconds: f64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Timings {
    pub bootstrap_seconds: Option<f64>,
    pub scenario_load_seconds: Option<f64>,
    pub overlay_presented_seconds: Option<f64>,
    pub bridge_ready_seconds: Option<f64>,
    pub capture_scheduled_seconds: Option<f64>,
    pub capture_started_seconds: Option<f64>,
    pub launch_to_capture_seconds: f64,
}

/// `HarnessRuntimeArtifacts`: what the timeline says about the run.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeArtifacts {
    pub log_path: String,
    pub timeline_path: String,
    pub event_count: usize,
    pub latest_message: Option<String>,
    pub launch_completed: bool,
    pub milestones: Vec<Milestone>,
    pub timings: Timings,
}

impl RuntimeArtifacts {
    pub fn make(events: &[Event], log_path: &str, timeline_path: &str, launch_to_capture_seconds: f64) -> RuntimeArtifacts {
        let milestones: Vec<Milestone> = events.iter().filter(|e| e.category == "milestone").map(|e| Milestone { name: e.name.clone(), offset_seconds: e.offset_seconds }).collect();
        let offset = |name: &str| milestones.iter().find(|m| m.name == name).map(|m| m.offset_seconds);
        RuntimeArtifacts {
            log_path: log_path.into(),
            timeline_path: timeline_path.into(),
            event_count: events.len(),
            latest_message: events.iter().rev().find(|e| e.category == "log").and_then(|e| e.message.clone()),
            launch_completed: offset("bootstrapCompleted").is_some(),
            timings: Timings {
                bootstrap_seconds: offset("bootstrapCompleted"),
                scenario_load_seconds: offset("scenarioLoaded"),
                overlay_presented_seconds: offset("overlayPresented"),
                bridge_ready_seconds: offset("bridgeReady"),
                capture_scheduled_seconds: offset("captureScheduled"),
                capture_started_seconds: offset("captureStarted"),
                launch_to_capture_seconds,
            },
            milestones,
        }
    }
}

/// `HarnessRuntimeMonitor`: the timeline of one run.
pub struct Monitor {
    launched_at: Instant,
    events: Vec<Event>,
    last_log: Option<String>,
}

/// More than this many events are not kept: the harness is for short runs and the monitor must never grow without bound.
const MAX_EVENTS: usize = 2000;

impl Monitor {
    pub fn new() -> Monitor {
        Monitor { launched_at: Instant::now(), events: Vec::new(), last_log: None }
    }

    pub fn record_milestone(&mut self, name: &str, message: Option<&str>) {
        self.append("milestone", name, message);
    }

    /// A log line (the app's last action message); the same line twice in a row is recorded once.
    pub fn record_log(&mut self, message: &str) {
        if self.last_log.as_deref() == Some(message) {
            return;
        }
        self.last_log = Some(message.to_string());
        self.append("log", "lastActionMessage", Some(message));
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }

    pub fn elapsed(&self) -> f64 {
        self.launched_at.elapsed().as_secs_f64()
    }

    fn append(&mut self, category: &str, name: &str, message: Option<&str>) {
        if self.events.len() >= MAX_EVENTS {
            return;
        }
        self.events.push(Event { category: category.into(), name: name.into(), message: message.map(str::to_string), offset_seconds: self.elapsed() });
    }

    /// `writeArtifacts`: `timeline.json` (the events) and `runtime.log` (one line per event) in `dir`.
    pub fn write_artifacts(&self, dir: &std::path::Path, launch_to_capture_seconds: f64) -> std::io::Result<RuntimeArtifacts> {
        std::fs::create_dir_all(dir)?;
        let (timeline, log) = ("timeline.json", "runtime.log");
        std::fs::write(dir.join(timeline), serde_json::to_vec_pretty(&self.events).map_err(std::io::Error::other)?)?;
        std::fs::write(dir.join(log), log_text(&self.events))?;
        Ok(RuntimeArtifacts::make(&self.events, log, timeline, launch_to_capture_seconds))
    }
}

/// The lines of `runtime.log`: `  1.234s [milestone] name - message` (the Swift `%7.3fs [%@] %@%@`).
pub fn log_text(events: &[Event]) -> String {
    let mut out = String::new();
    for e in events {
        let detail = e.message.as_ref().map(|m| format!(" - {}", m)).unwrap_or_default();
        out.push_str(&format!("{:7.3}s [{}] {}{}\n", e.offset_seconds, e.category, e.name, detail));
    }
    out
}

/// What the harness does on each tick of the app.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Nothing,
    /// Ask every window's page for its text (see [`DOM_SCRIPT`]); the answers come back through [`Harness::on_dom`], and
    /// [`Harness::finish_capture`] writes the artifacts once they are in (or after a short wait).
    Capture,
    /// The auto-exit moment has come: quit.
    Exit,
}

/// The harness of one run: the configuration, the timeline, and the capture / auto-exit timers.
pub struct Harness {
    pub config: Config,
    pub monitor: Monitor,
    capture_at: Option<Instant>,
    capture_asked: Option<Instant>,
    exit_at: Option<Instant>,
    dom: Vec<Value>,
    captured: bool,
}

/// How long after asking for the pages' text the artifacts are written anyway (a page that never answers must not block the capture).
const DOM_WAIT: Duration = Duration::from_millis(1500);

impl Harness {
    pub fn new(config: Config) -> Harness {
        let mut monitor = Monitor::new();
        monitor.record_milestone("appStarted", None);
        let now = Instant::now();
        let capture_at = config.capture_delay.filter(|_| config.artifact_dir.is_some()).map(|d| now + d);
        let exit_at = config.auto_exit_after.map(|d| now + d);
        if let Some(d) = config.capture_delay.filter(|_| config.artifact_dir.is_some()) {
            monitor.record_milestone("captureScheduled", Some(&format!("{:.3}s", d.as_secs_f64())));
        }
        if let Some(d) = config.auto_exit_after {
            monitor.record_milestone("autoExitScheduled", Some(&format!("{:.3}s", d.as_secs_f64())));
        }
        Harness { config, monitor, capture_at, capture_asked: None, exit_at, dom: Vec::new(), captured: false }
    }

    pub fn from_env() -> Option<Harness> {
        let config = Config::from_env();
        config.active().then(|| Harness::new(config))
    }

    pub fn tick(&mut self, now: Instant) -> Step {
        if let Some(at) = self.capture_at.filter(|at| now >= *at) {
            let _ = at;
            self.capture_at = None;
            self.capture_asked = Some(now);
            self.dom.clear();
            self.monitor.record_milestone("captureStarted", None);
            return Step::Capture;
        }
        if self.exit_at.is_some_and(|at| now >= at) && self.capture_at.is_none() && self.capture_asked.is_none() {
            self.exit_at = None;
            return Step::Exit;
        }
        Step::Nothing
    }

    /// A page reported its text: `{ kind, labels, buttons, text }`.
    pub fn on_dom(&mut self, report: Value) {
        if self.capture_asked.is_some() {
            self.dom.push(report);
        }
    }

    /// Whether the artifacts can be written now: every expected page answered, or the wait is over.
    pub fn ready_to_finish(&self, expected_pages: usize, now: Instant) -> bool {
        self.capture_asked.is_some_and(|t| self.dom.len() >= expected_pages || now.duration_since(t) >= DOM_WAIT)
    }

    /// `HarnessArtifactRecorder.record`: writes `report.json` (and the timeline files) into the artifact folder. `state` is what the app
    /// knows (settings, sessions, health), `windows` the geometry of its windows.
    pub fn finish_capture(&mut self, state: &Value, windows: Value) -> Result<PathBuf, String> {
        let dir = self.config.artifact_dir.clone().ok_or("no artifact folder")?;
        self.capture_asked = None;
        self.captured = true;
        let seconds = self.monitor.elapsed();
        let runtime = self.monitor.write_artifacts(&dir, seconds).map_err(|e| format!("cannot write {}: {}", dir.display(), e))?;
        let report = json!({
            "scenario": self.config.scenario,
            "presentOverlay": self.config.present_overlay,
            "startedBridge": self.config.should_start_bridge,
            "performedBootAnimation": self.config.should_perform_boot_animation,
            "capturedAt": waitplay_core::now_ms(),
            "launchToCaptureSeconds": seconds,
            "windows": windows,
            "pages": self.dom,
            "runtime": runtime,
            "state": state,
        });
        let path = dir.join("report.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?).map_err(|e| format!("cannot write {}: {}", path.display(), e))?;
        Ok(path)
    }

    pub fn captured(&self) -> bool {
        self.captured
    }
}

/// Evaluated in a page: reports its labels, button texts and text values back through the IPC channel as
/// `{ t: "harnessDom", kind, labels, buttons, text }` (Open Island's `AccessibilitySummary`).
pub fn dom_script(kind: &str) -> String {
    format!(
        "(function(){{try{{var q=function(s){{return Array.prototype.slice.call(document.querySelectorAll(s))}};\
         var uniq=function(a){{var o=[];a.forEach(function(x){{x=(x||'').trim();if(x&&o.indexOf(x)<0)o.push(x)}});return o.slice(0,200)}};\
         var labels=uniq(q('[aria-label]').map(function(e){{return e.getAttribute('aria-label')}}));\
         var buttons=uniq(q('button').map(function(e){{return e.textContent||e.getAttribute('aria-label')}}));\
         var text=uniq(q('.rtitle,.rdesc,.gtitle,.note,.banner,h1,h2,h3').map(function(e){{return e.textContent}}));\
         window.ipc.postMessage(JSON.stringify({{t:'harnessDom',kind:{kind:?},labels:labels,buttons:buttons,text:text}}))}}catch(e){{}}}})()",
        kind = kind
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (format!("{}{}", ENV_PREFIX, k), v.to_string())).collect()
    }

    fn event(category: &str, name: &str, message: Option<&str>, offset: f64) -> Event {
        Event { category: category.into(), name: name.into(), message: message.map(str::to_string), offset_seconds: offset }
    }

    /// `defaultsMatchNormalAppLaunch`
    #[test]
    fn defaults_match_a_normal_launch() {
        let c = Config::from_map(&HashMap::new());
        assert_eq!(c.scenario, None);
        assert!(!c.disables_overlay_event_monitoring && !c.present_overlay);
        assert!(c.should_start_bridge && c.should_perform_boot_animation);
        assert_eq!((c.capture_delay, c.auto_exit_after, c.artifact_dir.clone()), (None, None, None));
        assert!(!c.active(), "a normal launch has no harness");
    }

    /// `harnessScenariosDisableOverlayEventMonitoring` and `interactiveHarnessKeepsOverlayEventMonitoringEnabled`
    #[test]
    fn a_scenario_disables_overlay_monitoring_unless_interactive() {
        assert!(Config::from_map(&env(&[("SCENARIO", "closed")])).disables_overlay_event_monitoring);
        assert!(Config::from_map(&env(&[("SCENARIO", "sessionList")])).disables_overlay_event_monitoring);
        assert!(!Config::from_map(&env(&[("SCENARIO", "closed"), ("INTERACTIVE", "1")])).disables_overlay_event_monitoring);
        assert!(Config::from_map(&env(&[("SCENARIO", "closed")])).active());
    }

    /// `parsesScenarioFlagsAndAutoExit`
    #[test]
    fn parses_flags_delays_and_the_artifact_folder() {
        let c = Config::from_map(&env(&[
            ("SCENARIO", "approvalcard"),
            ("PRESENT_OVERLAY", "true"),
            ("START_BRIDGE", "no"),
            ("BOOT_ANIMATION", "off"),
            ("CAPTURE_DELAY_SECONDS", "1.5"),
            ("AUTO_EXIT_SECONDS", "2.5"),
            ("ARTIFACT_DIR", "/tmp/waitplay-artifacts"),
        ]));
        assert_eq!(c.scenario.as_deref(), Some("approvalcard"));
        assert!(c.present_overlay && !c.should_start_bridge && !c.should_perform_boot_animation);
        assert_eq!(c.capture_delay, Some(Duration::from_secs_f64(1.5)));
        assert_eq!(c.auto_exit_after, Some(Duration::from_secs_f64(2.5)));
        assert_eq!(c.artifact_dir, Some(PathBuf::from("/tmp/waitplay-artifacts")));
    }

    /// `ignoresInvalidInputs`
    #[test]
    fn invalid_values_are_ignored() {
        let c = Config::from_map(&env(&[("SCENARIO", "  "), ("PRESENT_OVERLAY", "unexpected"), ("CAPTURE_DELAY_SECONDS", "0"), ("AUTO_EXIT_SECONDS", "-1"), ("ARTIFACT_DIR", "   ")]));
        assert_eq!(c.scenario, None);
        assert!(!c.present_overlay);
        assert_eq!((c.capture_delay, c.auto_exit_after, c.artifact_dir), (None, None, None));
        assert_eq!(seconds_value(Some("abc")), None);
        assert_eq!(seconds_value(Some("inf")), None);
    }

    /// `derivesTimingSummaryFromTimelineEvents`
    #[test]
    fn the_timing_summary_comes_from_the_timeline() {
        let events = vec![
            event("milestone", "appStarted", None, 0.001),
            event("milestone", "bootstrapStarted", None, 0.010),
            event("milestone", "bridgeReady", Some("port 3150"), 0.020),
            event("milestone", "scenarioLoaded", Some("Approval Card"), 0.040),
            event("milestone", "overlayPresented", Some("Approval Card"), 0.050),
            event("milestone", "bootstrapCompleted", None, 0.070),
            event("milestone", "captureScheduled", Some("1.000s"), 0.080),
            event("milestone", "captureStarted", None, 1.080),
            event("log", "lastActionMessage", Some("Loaded debug scenario: Approval Card."), 1.100),
        ];
        let a = RuntimeArtifacts::make(&events, "runtime.log", "timeline.json", 1.08);
        assert_eq!(a.event_count, events.len());
        assert_eq!(a.latest_message.as_deref(), Some("Loaded debug scenario: Approval Card."));
        assert!(a.launch_completed);
        assert!(a.milestones.iter().any(|m| m.name == "bridgeReady"));
        assert_eq!(a.timings.bootstrap_seconds, Some(0.070));
        assert_eq!(a.timings.scenario_load_seconds, Some(0.040));
        assert_eq!(a.timings.overlay_presented_seconds, Some(0.050));
        assert_eq!(a.timings.bridge_ready_seconds, Some(0.020));
        assert_eq!(a.timings.capture_started_seconds, Some(1.080));
        assert_eq!(a.timings.launch_to_capture_seconds, 1.08);
    }

    /// `launchIsIncompleteWithoutBootstrapCompleted`
    #[test]
    fn a_launch_without_bootstrap_completed_is_incomplete() {
        let events = vec![event("milestone", "appStarted", None, 0.001), event("log", "lastActionMessage", Some("Waiting for agent hook events..."), 0.010)];
        let a = RuntimeArtifacts::make(&events, "runtime.log", "timeline.json", 1.0);
        assert!(!a.launch_completed);
        assert_eq!(a.timings.bootstrap_seconds, None);
    }

    #[test]
    fn the_log_has_one_line_per_event() {
        let text = log_text(&[event("milestone", "bootstrapCompleted", None, 0.07), event("log", "lastActionMessage", Some("hi"), 12.3456)]);
        assert_eq!(text, "  0.070s [milestone] bootstrapCompleted\n 12.346s [log] lastActionMessage - hi\n");
    }

    #[test]
    fn the_monitor_skips_a_repeated_log_line_and_stays_bounded() {
        let mut m = Monitor::new();
        m.record_log("a");
        m.record_log("a");
        m.record_log("b");
        assert_eq!(m.events().len(), 2);
        for i in 0..MAX_EVENTS + 10 {
            m.record_milestone(&format!("m{}", i), None);
        }
        assert_eq!(m.events().len(), MAX_EVENTS);
    }

    #[test]
    fn a_capture_writes_the_report_and_the_timeline_then_the_run_exits() {
        let dir = std::env::temp_dir().join(format!("wp-harness-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = Harness::new(Config::from_map(&env(&[("CAPTURE_DELAY_SECONDS", "0.001"), ("AUTO_EXIT_SECONDS", "0.002"), ("ARTIFACT_DIR", dir.to_str().unwrap())])));
        let later = Instant::now() + Duration::from_secs(5);
        assert_eq!(h.tick(later), Step::Capture);
        assert_eq!(h.tick(later), Step::Nothing, "the exit waits for the capture to finish");
        h.on_dom(json!({"kind": "widget", "labels": ["Status"], "buttons": ["Open now"], "text": []}));
        assert!(h.ready_to_finish(1, later));
        let path = h.finish_capture(&json!({"sessions": 2}), json!([])).unwrap();
        assert!(path.is_file() && dir.join("timeline.json").is_file() && dir.join("runtime.log").is_file());
        let report: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(report["pages"][0]["buttons"][0], "Open now");
        assert_eq!(report["state"]["sessions"], 2);
        assert_eq!(report["runtime"]["milestones"][0]["name"], "appStarted");
        assert_eq!(h.tick(later), Step::Exit);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_dom_script_names_its_window() {
        let s = dom_script("settings");
        assert!(s.contains("kind:\"settings\"") && s.contains("harnessDom"));
    }
}
