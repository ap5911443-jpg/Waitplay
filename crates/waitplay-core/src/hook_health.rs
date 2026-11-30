// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Is each agent's connection healthy, and what should be repaired?
//!
//! Port of `HookHealthCheck` (Open Island checks Claude, Codex and OpenCode: is the hook binary there and executable, is the config
//! valid JSON, do the recorded commands point at a binary that exists) and of the decisions of `HookInstallationCoordinator`
//! (`repairHooksIfNeeded`, `shouldAutoInstall`, the per-agent install intent). Vibe Play does it for every agent it connects.
//!
//! Everything here is pure: the app looks at the disk and hands over a [`Probe`] per agent, this module decides. So the rules are unit
//! tested without touching anybody's agent configuration.
//!
//! * Intent: what the user asked for. `Installed` once they connected the agent (or it already was when this version first ran),
//!   `Uninstalled` once they disconnected it. Only an `Installed` agent is ever repaired: a hook the user removed on purpose stays removed.
//! * Repairable: hooks that point at another location (the app moved), hooks an agent update removed, a hook program that lost its
//!   executable bit. Not repairable: a configuration file that cannot be read (Vibe Play never overwrites it) and a hook program that is
//!   missing (reinstall Vibe Play).

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// ── intent ───────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Intent {
    #[default]
    Untouched,
    Installed,
    Uninstalled,
}

impl Intent {
    fn as_str(self) -> &'static str {
        match self {
            Intent::Untouched => "untouched",
            Intent::Installed => "installed",
            Intent::Uninstalled => "uninstalled",
        }
    }
    fn parse(s: &str) -> Intent {
        match s {
            "installed" => Intent::Installed,
            "uninstalled" => Intent::Uninstalled,
            _ => Intent::Untouched,
        }
    }
}

/// The per-agent intent, persisted next to the settings (`AgentIntentStore`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IntentStore {
    agents: HashMap<String, Intent>,
    /// The one-time reconciliation with what was on disk when this version first ran has happened (`migrateFromLegacyStateIfNeeded`).
    migrated: bool,
}

pub fn intent_path() -> PathBuf {
    crate::paths::app_support_dir().join("agent-intent.json")
}

impl IntentStore {
    pub fn load() -> IntentStore {
        Self::load_from(&intent_path())
    }

    pub fn load_from(path: &Path) -> IntentStore {
        let mut store = IntentStore::default();
        let Some(v) = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return store };
        store.migrated = v.get("migrated").and_then(Value::as_bool).unwrap_or(false);
        if let Some(m) = v.get("agents").and_then(Value::as_object) {
            for (id, i) in m {
                if let Some(i) = i.as_str() {
                    store.agents.insert(id.clone(), Intent::parse(i));
                }
            }
        }
        store
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&intent_path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let mut agents = serde_json::Map::new();
        let mut ids: Vec<&String> = self.agents.keys().collect();
        ids.sort();
        for id in ids {
            agents.insert(id.clone(), json!(self.agents[id].as_str()));
        }
        let body = serde_json::to_vec_pretty(&json!({ "migrated": self.migrated, "agents": agents })).map_err(std::io::Error::other)?;
        crate::paths::write_atomic(path, &body)
    }

    pub fn intent(&self, id: &str) -> Intent {
        self.agents.get(id).copied().unwrap_or_default()
    }

    pub fn set(&mut self, id: &str, intent: Intent) {
        self.agents.insert(id.to_string(), intent);
    }

    pub fn migrated(&self) -> bool {
        self.migrated
    }

    /// The first run of a version that knows about intent: every agent that is connected right now counts as wanted, every other is
    /// untouched. Without this, hooks the user installed with an earlier Vibe Play would never be repaired. `connected(id)` says whether
    /// the agent has Vibe Play's hooks at the moment (call it after the state has been read). Returns whether it ran.
    pub fn migrate_legacy(&mut self, ids: &[&str], connected: impl Fn(&str) -> bool) -> bool {
        if self.migrated {
            return false;
        }
        for id in ids {
            if self.intent(id) == Intent::Untouched && connected(id) {
                self.set(id, Intent::Installed);
            }
        }
        self.migrated = true;
        true
    }
}

// ── the probe and the verdict ────────────────────────────────────────────────────────────────────────────────────────────

/// How Vibe Play connects to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Hooks, an extension or a config entry that Vibe Play writes into the agent's own files.
    Hooks,
    /// A `waitplay-hook <agent>-watch` process that Vibe Play runs.
    Watcher,
    /// The user wires it by hand: nothing to check.
    Manual,
}

/// What the agent's configuration says about Vibe Play's entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Config {
    NotConfigured,
    Configured,
    /// Entries exist, but they point at another Vibe Play location.
    Outdated,
    /// The file cannot be read as what it should be.
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookExe {
    Ok,
    Missing,
    /// Present, but not executable (macOS and Linux).
    NotExecutable,
}

pub struct Probe<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub mode: Mode,
    pub detected: bool,
    pub config: Config,
    /// Why the configuration is invalid (shown to the user).
    pub config_error: Option<&'a str>,
    pub hook_exe: HookExe,
    pub intent: Intent,
    /// Watcher mode: the user keeps the watcher on, and the error it stopped with.
    pub watcher_on: bool,
    pub watcher_error: Option<&'a str>,
    pub bridge_ok: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    ConfigInvalid,
    HookProgramMissing,
    HookProgramNotExecutable,
    HooksOutdated,
    HooksMissing,
    WatcherFailed,
    BridgeUnreachable,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::ConfigInvalid => "configInvalid",
            Code::HookProgramMissing => "hookProgramMissing",
            Code::HookProgramNotExecutable => "hookProgramNotExecutable",
            Code::HooksOutdated => "hooksOutdated",
            Code::HooksMissing => "hooksMissing",
            Code::WatcherFailed => "watcherFailed",
            Code::BridgeUnreachable => "bridgeUnreachable",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// A real problem that may stop the agent from being seen.
    Error,
    /// Worth knowing; hooks still work.
    Info,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub code: Code,
    pub severity: Severity,
    pub message: String,
    /// Connecting the agent again fixes it.
    pub repairable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Healthy,
    /// Something is wrong and "Repair" fixes it.
    NeedsRepair,
    /// Something is wrong that Vibe Play cannot fix by itself.
    Broken,
    /// Detected, but not connected (and never was, or was disconnected on purpose).
    NotConnected,
    NotDetected,
    Manual,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Healthy => "healthy",
            Status::NeedsRepair => "repair",
            Status::Broken => "broken",
            Status::NotConnected => "notConnected",
            Status::NotDetected => "notDetected",
            Status::Manual => "manual",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentHealth {
    pub id: String,
    pub name: String,
    pub status: Status,
    pub issues: Vec<Issue>,
}

impl AgentHealth {
    pub fn errors(&self) -> impl Iterator<Item = &Issue> {
        self.issues.iter().filter(|i| i.severity == Severity::Error)
    }

    pub fn repairable(&self) -> bool {
        self.issues.iter().any(|i| i.severity == Severity::Error && i.repairable)
    }

    pub fn to_json(&self) -> Value {
        let issues: Vec<Value> = self.issues.iter().map(|i| json!({"code": i.code.as_str(), "severity": if i.severity == Severity::Error { "error" } else { "info" }, "message": i.message, "repairable": i.repairable})).collect();
        json!({"status": self.status.as_str(), "repairable": self.repairable(), "issues": issues})
    }
}

fn issue(code: Code, severity: Severity, repairable: bool, message: impl Into<String>) -> Issue {
    Issue { code, severity, message: message.into(), repairable }
}

fn status_of(issues: &[Issue], healthy: Status) -> Status {
    let errors: Vec<&Issue> = issues.iter().filter(|i| i.severity == Severity::Error).collect();
    if errors.is_empty() {
        healthy
    } else if errors.iter().any(|i| !i.repairable) {
        Status::Broken
    } else {
        Status::NeedsRepair
    }
}

/// The verdict for one agent.
pub fn assess(p: &Probe) -> AgentHealth {
    let mut issues: Vec<Issue> = Vec::new();
    let mut healthy = Status::Healthy;
    let exe_missing = p.hook_exe == HookExe::Missing;

    match p.mode {
        Mode::Manual => healthy = Status::Manual,
        Mode::Watcher => {
            if !p.detected {
                healthy = Status::NotDetected;
            } else if !p.watcher_on {
                healthy = Status::NotConnected;
            } else {
                if exe_missing {
                    issues.push(issue(Code::HookProgramMissing, Severity::Error, false, "The hook program (waitplay-hook) was not found next to Vibe Play. Reinstall Vibe Play."));
                }
                if let Some(e) = p.watcher_error {
                    issues.push(issue(Code::WatcherFailed, Severity::Error, !exe_missing, format!("The watcher for {} stopped: {}", p.name, e)));
                }
                if !p.bridge_ok {
                    issues.push(issue(Code::BridgeUnreachable, Severity::Info, false, "The local bridge is not reachable, so activity cannot be seen."));
                }
            }
        }
        Mode::Hooks => match p.config {
            Config::Invalid => {
                let why = p.config_error.unwrap_or("its configuration file cannot be read");
                issues.push(issue(Code::ConfigInvalid, Severity::Error, false, format!("{}: {}. Vibe Play does not change a file it cannot read; fix the file, then connect again.", p.name, why)));
            }
            Config::NotConfigured => {
                if !p.detected {
                    healthy = Status::NotDetected;
                } else if p.intent == Intent::Installed {
                    issues.push(issue(Code::HooksMissing, Severity::Error, !exe_missing, format!("Vibe Play's hooks are gone from {} (an update or a config reset removed them).", p.name)));
                } else {
                    healthy = Status::NotConnected;
                }
            }
            Config::Outdated => {
                issues.push(issue(Code::HooksOutdated, Severity::Error, !exe_missing, format!("{}'s hooks point to another Vibe Play location (the app was moved or reinstalled).", p.name)));
            }
            Config::Configured => {}
        },
    }

    if p.mode == Mode::Hooks && p.config != Config::Invalid {
        let relevant = p.config != Config::NotConfigured || p.intent == Intent::Installed;
        if relevant && p.detected {
            match p.hook_exe {
                HookExe::Missing => issues.push(issue(Code::HookProgramMissing, Severity::Error, false, "The hook program (waitplay-hook) was not found next to Vibe Play. Reinstall Vibe Play.")),
                HookExe::NotExecutable => issues.push(issue(Code::HookProgramNotExecutable, Severity::Error, true, "The hook program (waitplay-hook) is not executable.")),
                HookExe::Ok => {}
            }
        }
        if p.config == Config::Configured && !p.bridge_ok {
            issues.push(issue(Code::BridgeUnreachable, Severity::Info, false, "The local bridge is not reachable, so activity cannot be seen."));
        }
    }

    // an agent connected through hooks that also keeps a watcher (Codex): a watcher that stopped is its own problem
    if p.mode == Mode::Hooks && p.detected && p.watcher_on && p.config != Config::Invalid {
        if let Some(e) = p.watcher_error {
            issues.push(issue(Code::WatcherFailed, Severity::Error, !exe_missing, format!("The watcher for {} stopped: {}", p.name, e)));
        }
    }

    let status = status_of(&issues, healthy);
    AgentHealth { id: p.id.to_string(), name: p.name.to_string(), status, issues }
}

// ── the report ───────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub agents: Vec<AgentHealth>,
    pub bridge_ok: bool,
}

impl Report {
    pub fn get(&self, id: &str) -> Option<&AgentHealth> {
        self.agents.iter().find(|a| a.id == id)
    }
    /// The agents that need attention (repairable or broken).
    pub fn problems(&self) -> impl Iterator<Item = &AgentHealth> {
        self.agents.iter().filter(|a| matches!(a.status, Status::NeedsRepair | Status::Broken))
    }
    pub fn repairable_ids(&self) -> Vec<String> {
        self.agents.iter().filter(|a| a.repairable()).map(|a| a.id.clone()).collect()
    }
    pub fn is_healthy(&self) -> bool {
        self.problems().next().is_none()
    }
}

// ── automatic repair ─────────────────────────────────────────────────────────────────────────────────────────────────────

/// At most this many automatic repairs per agent per rolling hour. An agent that rewrites its configuration at every start would
/// otherwise be fought over for ever; after that the banner stays and the user decides.
pub const AUTO_REPAIRS_PER_HOUR: usize = 3;
const HOUR_MS: i64 = 60 * 60 * 1000;
/// No second automatic repair of the same agent within this time.
const AUTO_REPAIR_GAP_MS: i64 = 2 * 60 * 1000;

#[derive(Default, Debug)]
pub struct RepairGuard {
    attempts: HashMap<String, Vec<i64>>,
}

impl RepairGuard {
    /// May the app repair `id` by itself now? Records the attempt when it may.
    pub fn allow_auto(&mut self, id: &str, now_ms: i64) -> bool {
        let list = self.attempts.entry(id.to_string()).or_default();
        list.retain(|t| now_ms - *t < HOUR_MS);
        if list.len() >= AUTO_REPAIRS_PER_HOUR || list.last().is_some_and(|t| now_ms - *t < AUTO_REPAIR_GAP_MS) {
            return false;
        }
        list.push(now_ms);
        true
    }
    /// How many times `id` was repaired automatically in the last hour.
    pub fn recent(&self, id: &str, now_ms: i64) -> usize {
        self.attempts.get(id).map_or(0, |l| l.iter().filter(|t| now_ms - **t < HOUR_MS).count())
    }
}

/// The agents the app repairs by itself now: those with a repairable problem, whose repair the guard allows. A watcher failure is not
/// repaired automatically (the supervisor restarts the watcher on its own).
pub fn auto_repair_plan(report: &Report, guard: &mut RepairGuard, now_ms: i64) -> Vec<String> {
    let mut ids = Vec::new();
    for a in &report.agents {
        let fixable = a.issues.iter().any(|i| i.severity == Severity::Error && i.repairable && i.code != Code::WatcherFailed);
        if fixable && guard.allow_auto(&a.id, now_ms) {
            ids.push(a.id.clone());
        }
    }
    ids
}

/// The sentence for the banner of one agent that needs attention, and the hint under it.
pub fn banner_text(a: &AgentHealth, guard_exhausted: bool) -> (String, String) {
    let first = a.errors().next();
    let message = first.map_or_else(|| format!("{} needs attention.", a.name), |i| i.message.clone());
    let hint = if a.status == Status::Broken {
        match first.map(|i| i.code) {
            Some(Code::ConfigInvalid) => "Fix the file, then choose Repair.".to_string(),
            Some(Code::HookProgramMissing) => "Reinstall Vibe Play, then choose Repair.".to_string(),
            _ => "See the log file for details.".to_string(),
        }
    } else if guard_exhausted {
        format!("Vibe Play repaired this several times already; {} keeps undoing it. Choose Repair to try again.", a.name)
    } else {
        "Vibe Play repairs this by itself, or choose Repair now.".to_string()
    };
    (message, hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe<'a>() -> Probe<'a> {
        Probe { id: "claude-code", name: "Claude Code", mode: Mode::Hooks, detected: true, config: Config::Configured, config_error: None, hook_exe: HookExe::Ok, intent: Intent::Installed, watcher_on: false, watcher_error: None, bridge_ok: true }
    }
    fn codes(h: &AgentHealth) -> Vec<Code> {
        h.issues.iter().map(|i| i.code).collect()
    }

    #[test]
    fn a_connected_agent_with_everything_in_place_is_healthy() {
        let h = assess(&probe());
        assert_eq!((h.status, h.issues.len()), (Status::Healthy, 0));
        assert!(!h.repairable());
    }

    #[test]
    fn hooks_pointing_at_the_old_location_are_repairable() {
        let h = assess(&Probe { config: Config::Outdated, ..probe() });
        assert_eq!((h.status, codes(&h)), (Status::NeedsRepair, vec![Code::HooksOutdated]));
        assert!(h.repairable());
    }

    #[test]
    fn hooks_an_agent_update_removed_come_back_only_for_agents_the_user_connected() {
        let removed = assess(&Probe { config: Config::NotConfigured, intent: Intent::Installed, ..probe() });
        assert_eq!((removed.status, codes(&removed)), (Status::NeedsRepair, vec![Code::HooksMissing]));
        for intent in [Intent::Untouched, Intent::Uninstalled] {
            let h = assess(&Probe { config: Config::NotConfigured, intent, ..probe() });
            assert_eq!((h.status, h.issues.len()), (Status::NotConnected, 0), "{:?}", intent);
            assert!(!h.repairable());
        }
        let gone = assess(&Probe { config: Config::NotConfigured, detected: false, intent: Intent::Installed, ..probe() });
        assert_eq!(gone.status, Status::NotDetected, "an agent that is no longer installed is not nagged about");
    }

    #[test]
    fn an_unreadable_config_is_broken_and_never_repaired() {
        let h = assess(&Probe { config: Config::Invalid, config_error: Some("settings.json is not valid JSON"), ..probe() });
        assert_eq!((h.status, codes(&h)), (Status::Broken, vec![Code::ConfigInvalid]));
        assert!(!h.repairable());
        assert!(h.issues[0].message.contains("not valid JSON"));
    }

    #[test]
    fn a_missing_hook_program_cannot_be_repaired_by_reconnecting() {
        let h = assess(&Probe { hook_exe: HookExe::Missing, ..probe() });
        assert_eq!((h.status, codes(&h)), (Status::Broken, vec![Code::HookProgramMissing]));
        // outdated hooks and a missing program: the repair would write hooks to nothing
        let both = assess(&Probe { config: Config::Outdated, hook_exe: HookExe::Missing, ..probe() });
        assert_eq!(both.status, Status::Broken);
        assert!(both.issues.iter().all(|i| !i.repairable));
    }

    #[test]
    fn a_program_that_lost_its_executable_bit_is_repairable() {
        let h = assess(&Probe { hook_exe: HookExe::NotExecutable, ..probe() });
        assert_eq!((h.status, codes(&h)), (Status::NeedsRepair, vec![Code::HookProgramNotExecutable]));
    }

    #[test]
    fn an_unreachable_bridge_is_a_note_not_a_failure() {
        let h = assess(&Probe { bridge_ok: false, ..probe() });
        assert_eq!((h.status, codes(&h)), (Status::Healthy, vec![Code::BridgeUnreachable]));
        assert_eq!(h.issues[0].severity, Severity::Info);
        assert_eq!(assess(&Probe { bridge_ok: false, config: Config::NotConfigured, intent: Intent::Untouched, ..probe() }).issues.len(), 0, "nothing to reach when not connected");
    }

    #[test]
    fn watchers_are_checked_by_their_process_and_the_program() {
        let w = Probe { id: "codex", name: "Codex", mode: Mode::Watcher, watcher_on: true, intent: Intent::Untouched, ..probe() };
        assert_eq!(assess(&w).status, Status::Healthy);
        assert_eq!(assess(&Probe { watcher_on: false, ..w_clone(&w) }).status, Status::NotConnected);
        assert_eq!(assess(&Probe { detected: false, ..w_clone(&w) }).status, Status::NotDetected);
        let failed = assess(&Probe { watcher_error: Some("it exited"), ..w_clone(&w) });
        assert_eq!((failed.status, codes(&failed)), (Status::NeedsRepair, vec![Code::WatcherFailed]));
        let nobin = assess(&Probe { watcher_error: Some("it exited"), hook_exe: HookExe::Missing, ..w_clone(&w) });
        assert_eq!(nobin.status, Status::Broken);
    }

    #[test]
    fn an_agent_with_hooks_and_a_watcher_is_judged_by_both() {
        let codex = Probe { id: "codex", name: "Codex", watcher_on: true, ..probe() };
        assert_eq!(assess(&codex).status, Status::Healthy);
        let failed = assess(&Probe { watcher_error: Some("it exited"), ..w_clone(&codex) });
        assert_eq!((failed.status, codes(&failed)), (Status::NeedsRepair, vec![Code::WatcherFailed]));
        // a watcher that is off (or an agent that is not there, or a file that cannot be read) is not reported
        assert!(assess(&Probe { watcher_on: false, watcher_error: Some("x"), ..w_clone(&codex) }).issues.is_empty());
        assert!(assess(&Probe { detected: false, watcher_error: Some("x"), ..w_clone(&codex) }).issues.is_empty());
        let invalid = assess(&Probe { config: Config::Invalid, watcher_error: Some("x"), ..w_clone(&codex) });
        assert_eq!(codes(&invalid), vec![Code::ConfigInvalid]);
        let outdated = assess(&Probe { config: Config::Outdated, watcher_error: Some("x"), ..w_clone(&codex) });
        assert_eq!(codes(&outdated), vec![Code::HooksOutdated, Code::WatcherFailed]);
    }

    fn w_clone<'a>(w: &Probe<'a>) -> Probe<'a> {
        Probe { id: w.id, name: w.name, mode: w.mode, detected: w.detected, config: w.config, config_error: w.config_error, hook_exe: w.hook_exe, intent: w.intent, watcher_on: w.watcher_on, watcher_error: w.watcher_error, bridge_ok: w.bridge_ok }
    }

    #[test]
    fn manual_agents_are_never_judged() {
        let h = assess(&Probe { mode: Mode::Manual, config: Config::NotConfigured, hook_exe: HookExe::Missing, ..probe() });
        assert_eq!((h.status, h.issues.len()), (Status::Manual, 0));
    }

    #[test]
    fn the_guard_limits_automatic_repairs() {
        let mut g = RepairGuard::default();
        assert!(g.allow_auto("a", 0));
        assert!(!g.allow_auto("a", 60_000), "not twice within two minutes");
        assert!(g.allow_auto("a", 3 * 60_000));
        assert!(g.allow_auto("a", 6 * 60_000));
        assert!(!g.allow_auto("a", 9 * 60_000), "three an hour, then the user decides");
        assert_eq!(g.recent("a", 9 * 60_000), 3);
        assert!(g.allow_auto("b", 9 * 60_000), "per agent");
        assert!(g.allow_auto("a", HOUR_MS + 6 * 60_000), "the hour rolls over");
    }

    #[test]
    fn the_plan_repairs_what_is_repairable_and_what_the_guard_allows() {
        let report = Report {
            bridge_ok: true,
            agents: vec![
                assess(&Probe { config: Config::Outdated, ..probe() }),
                assess(&Probe { id: "gemini", name: "Gemini CLI", config: Config::Invalid, ..probe() }),
                assess(&Probe { id: "qwen", name: "Qwen Code", ..probe() }),
                assess(&Probe { id: "codex", name: "Codex", mode: Mode::Watcher, watcher_on: true, watcher_error: Some("x"), ..probe() }),
            ],
        };
        let mut g = RepairGuard::default();
        assert_eq!(auto_repair_plan(&report, &mut g, 0), ["claude-code"]);
        assert!(auto_repair_plan(&report, &mut g, 1_000).is_empty(), "just repaired");
        assert_eq!(report.repairable_ids(), ["claude-code", "codex"], "the manual repair also restarts a failed watcher");
        assert_eq!(report.problems().count(), 3);
        assert!(!report.is_healthy());
    }

    #[test]
    fn intent_is_stored_and_legacy_installs_are_migrated_once() {
        let dir = std::env::temp_dir().join(format!("wp-intent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("agent-intent.json");
        assert_eq!(IntentStore::load_from(&p), IntentStore::default());
        let mut s = IntentStore::default();
        s.set("gemini", Intent::Uninstalled);
        assert!(s.migrate_legacy(&["claude-code", "gemini", "qwen"], |id| id != "qwen"));
        assert_eq!((s.intent("claude-code"), s.intent("gemini"), s.intent("qwen")), (Intent::Installed, Intent::Uninstalled, Intent::Untouched));
        assert!(!s.migrate_legacy(&["qwen"], |_| true), "once");
        assert_eq!(s.intent("qwen"), Intent::Untouched);
        s.save_to(&p).unwrap();
        let back = IntentStore::load_from(&p);
        assert_eq!(back, s);
        assert!(back.migrated());
        std::fs::write(&p, "{ broken").unwrap();
        assert_eq!(IntentStore::load_from(&p), IntentStore::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_json_for_the_page_names_status_and_issues() {
        let j = assess(&Probe { config: Config::Outdated, ..probe() }).to_json();
        assert_eq!((j["status"].as_str(), j["repairable"].as_bool(), j["issues"][0]["code"].as_str()), (Some("repair"), Some(true), Some("hooksOutdated")));
        let (msg, hint) = banner_text(&assess(&Probe { config: Config::Invalid, config_error: Some("bad"), ..probe() }), false);
        assert!(msg.contains("bad") && hint.contains("Fix the file"));
    }
}
