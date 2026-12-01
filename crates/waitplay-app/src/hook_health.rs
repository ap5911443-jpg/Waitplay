// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The hook health check of the app: looks at every agent's connection on disk, keeps the install intent, and repairs what the rules of
//! `waitplay_core::hook_health` allow (port of the health part of `HookInstallationCoordinator`). Shared by the Windows and the macOS app.
//!
//! The app asks [`Doctor::due`] on its tick; when it is, [`Doctor::refresh`] reads the state of every agent (a few small files), and
//! [`Doctor::plan_auto`] names the agents to repair by themselves: those the user connected whose hooks moved or vanished, never more
//! than three times an hour. The settings page gets the verdict as `health` on each agent and as banners with a Repair button.

#[cfg(target_os = "macos")]
use crate::mac::integrations as integ;
#[cfg(windows)]
use crate::win::integrations as integ;

use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};
use waitplay_core::hook_health::{self as core, AgentHealth, Code, Config, HookExe, Intent, IntentStore, Mode, Probe, RepairGuard, Report, Status};

/// How often the app looks again (the check is a handful of small files).
const EVERY: Duration = Duration::from_secs(30);

pub struct Env<'a> {
    pub home: &'a Path,
    pub hook_exe: &'a Path,
    pub bridge_ok: bool,
    /// The agents whose watcher the user keeps on.
    pub watchers: &'a [String],
    pub watcher_error: &'a dyn Fn(&str) -> Option<String>,
}

pub struct Doctor {
    intents: IntentStore,
    /// Where the intent is kept (tests use a folder of their own).
    path: std::path::PathBuf,
    pub report: Report,
    guard: RepairGuard,
    last: Option<Instant>,
}

fn hook_exe_state(exe: &Path) -> HookExe {
    if !exe.is_file() {
        return HookExe::Missing;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(exe).map_or(true, |m| m.permissions().mode() & 0o111 == 0) {
            return HookExe::NotExecutable;
        }
    }
    HookExe::Ok
}

/// What an agent's own configuration says about Vibe Play's entries.
fn config_of(spec: &integ::AgentSpec, home: &Path, exe: &Path) -> (Config, Option<String>) {
    use crate::agent_hooks::State;
    match spec.kind {
        integ::Kind::ClaudeHooks => match integ::claude_state(&integ::claude_settings_path(home), exe) {
            integ::ClaudeState::NotConfigured => (Config::NotConfigured, None),
            integ::ClaudeState::Configured => (Config::Configured, None),
            integ::ClaudeState::Outdated => (Config::Outdated, None),
            integ::ClaudeState::Error(e) => (Config::Invalid, Some(e)),
        },
        integ::Kind::Hooks | integ::Kind::PluginHooks(_) => match crate::agent_hooks::state(spec.id, home, exe) {
            State::NotConfigured => (Config::NotConfigured, None),
            State::Configured => (Config::Configured, None),
            State::Outdated => (Config::Outdated, None),
            State::Error(e) => (Config::Invalid, Some(e)),
        },
        integ::Kind::CodexHooks(_) => match crate::codex_install::state(&crate::codex_install::codex_dir(home), exe) {
            crate::codex_install::State::NotConfigured => (Config::NotConfigured, None),
            crate::codex_install::State::Configured => (Config::Configured, None),
            crate::codex_install::State::Outdated => (Config::Outdated, None),
            crate::codex_install::State::Error(e) => (Config::Invalid, Some(e)),
        },
        _ => (Config::NotConfigured, None),
    }
}

fn mode_of(spec: &integ::AgentSpec) -> Mode {
    match spec.kind {
        integ::Kind::ClaudeHooks | integ::Kind::Hooks | integ::Kind::CodexHooks(_) | integ::Kind::PluginHooks(_) => Mode::Hooks,
        integ::Kind::Watcher(_) => Mode::Watcher,
        _ => Mode::Manual,
    }
}

/// Is the agent connected right now (hooks present, or its watcher on)? Used once, to turn what an earlier version set up into intent.
fn connected(spec: &integ::AgentSpec, env: &Env) -> bool {
    match mode_of(spec) {
        Mode::Hooks => matches!(config_of(spec, env.home, env.hook_exe).0, Config::Configured | Config::Outdated),
        Mode::Watcher => env.watchers.iter().any(|w| w == spec.id),
        Mode::Manual => false,
    }
}

impl Doctor {
    pub fn new() -> Doctor {
        Self::at(core::intent_path())
    }

    fn at(path: std::path::PathBuf) -> Doctor {
        Doctor { intents: IntentStore::load_from(&path), path, report: Report::default(), guard: RepairGuard::default(), last: None }
    }

    /// Time for another look?
    pub fn due(&self) -> bool {
        self.last.map_or(true, |t| t.elapsed() >= EVERY)
    }

    /// Looks at every agent now.
    pub fn refresh(&mut self, env: &Env) {
        if !self.intents.migrated() {
            // the first run that knows about intent: what is connected now is what the user wanted
            let ids: Vec<&str> = integ::AGENTS.iter().map(|a| a.id).collect();
            self.intents.migrate_legacy(&ids, |id| integ::spec(id).is_some_and(|s| connected(s, env)));
            self.save_intents();
        }
        let hook_exe = hook_exe_state(env.hook_exe);
        let mut agents = Vec::new();
        for spec in integ::AGENTS.iter() {
            let (config, error) = config_of(spec, env.home, env.hook_exe);
            let watcher_error = (env.watcher_error)(spec.id);
            let probe = Probe {
                id: spec.id,
                name: spec.name,
                mode: mode_of(spec),
                detected: integ::is_detected(spec, env.home),
                config,
                config_error: error.as_deref(),
                hook_exe,
                intent: self.intents.intent(spec.id),
                watcher_on: env.watchers.iter().any(|w| w == spec.id),
                watcher_error: watcher_error.as_deref(),
                bridge_ok: env.bridge_ok,
            };
            agents.push(core::assess(&probe));
        }
        self.report = Report { agents, bridge_ok: env.bridge_ok };
        self.last = Some(Instant::now());
    }

    /// The agents to repair without being asked (see `waitplay_core::hook_health::auto_repair_plan`).
    pub fn plan_auto(&mut self, now_ms: i64) -> Vec<String> {
        core::auto_repair_plan(&self.report, &mut self.guard, now_ms)
    }

    /// Every agent that has something the Repair button fixes.
    pub fn repairable_ids(&self) -> Vec<String> {
        self.report.repairable_ids()
    }

    /// The user connected or disconnected an agent: remember it, so a later repair knows what they want.
    pub fn record(&mut self, id: &str, installed: bool) {
        self.intents.set(id, if installed { Intent::Installed } else { Intent::Uninstalled });
        self.save_intents();
    }

    fn save_intents(&self) {
        if let Err(e) = self.intents.save_to(&self.path) {
            crate::wp_warn!("agent intent not saved: {}", e);
        }
    }

    /// Does this agent's repair include making the hook program executable?
    pub fn needs_chmod(&self, id: &str) -> bool {
        self.report.get(id).is_some_and(|a| a.issues.iter().any(|i| i.code == Code::HookProgramNotExecutable))
    }

    /// Does this agent's repair mean connecting it again (rewrite its hooks, or turn its watcher on and start it)?
    pub fn needs_reconnect(&self, id: &str) -> bool {
        self.report.get(id).is_some_and(|a| a.issues.iter().any(|i| i.repairable && matches!(i.code, Code::HooksOutdated | Code::HooksMissing | Code::WatcherFailed)))
    }

    /// `health` of one agent for the settings page.
    pub fn agent_json(&self, id: &str) -> Value {
        self.report.get(id).map_or(Value::Null, AgentHealth::to_json)
    }

    /// The banners for what needs attention, each with a Repair button.
    pub fn banners(&self, now_ms: i64) -> Vec<Value> {
        self.report
            .problems()
            .map(|a| {
                let exhausted = self.guard.recent(&a.id, now_ms) >= core::AUTO_REPAIRS_PER_HOUR;
                let (message, hint) = core::banner_text(a, exhausted);
                let sev = if a.status == Status::Broken { "error" } else { "warning" };
                let mut b = json!({"id": format!("hook-health-{}", a.id), "severity": sev, "message": message, "hint": hint});
                if a.repairable() {
                    b["action"] = json!({"label": "Repair", "t": "repairHooks", "agent": a.id});
                }
                b
            })
            .collect()
    }

    /// The whole verdict for the Agents pane: counts and when it was made.
    pub fn summary_json(&self) -> Value {
        let problems = self.report.problems().count();
        let healthy = self.report.agents.iter().filter(|a| a.status == Status::Healthy).count();
        json!({
            "checked": self.last.is_some(),
            "healthy": healthy,
            "problems": problems,
            "repairable": self.report.repairable_ids().len(),
            "bridge": self.report.bridge_ok,
        })
    }
}

/// Makes the hook program executable again (macOS and Linux; on Windows there is nothing to do).
pub fn make_executable(exe: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(exe).map_err(|e| format!("{}: {}", exe.display(), e))?;
        let mut perms = meta.permissions();
        perms.set_mode(perms.mode() | 0o755);
        std::fs::set_permissions(exe, perms).map_err(|e| format!("cannot make {} executable: {}", exe.display(), e))
    }
    #[cfg(not(unix))]
    {
        let _ = exe;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // next to the test binary, not in TMPDIR: another test in this process rewrites TMPDIR and deletes that folder
        let base = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let p = base.join(format!("wp-health-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn doctor_in(dir: &Path) -> Doctor {
        Doctor::at(dir.join("intent.json"))
    }

    fn no_error(_: &str) -> Option<String> {
        None
    }

    fn env<'a>(home: &'a Path, exe: &'a Path, watchers: &'a [String], ok: bool) -> Env<'a> {
        Env { home, hook_exe: exe, bridge_ok: ok, watchers, watcher_error: &no_error }
    }

    #[test]
    fn a_connected_agent_is_healthy_moves_with_the_app_and_comes_back_after_an_agent_update() {
        let dir = scratch("a");
        let home = dir.join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let exe = dir.join(format!("waitplay-hook{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&exe, b"x").unwrap();
        make_executable(&exe).unwrap();
        let settings = integ::claude_settings_path(&home);
        let mut d = doctor_in(&dir);
        let none: Vec<String> = Vec::new();

        // nothing connected: detected, not connected, nothing to repair
        d.refresh(&env(&home, &exe, &none, true));
        assert_eq!(d.report.get("claude-code").unwrap().status, Status::NotConnected);
        assert!(d.plan_auto(0).is_empty() && d.banners(0).is_empty());

        // the user connects it: healthy
        integ::claude_install(&settings, &exe).unwrap();
        d.record("claude-code", true);
        d.refresh(&env(&home, &exe, &none, true));
        assert_eq!(d.report.get("claude-code").unwrap().status, Status::Healthy);

        // the app moves: the hooks point at the old place; repaired automatically, once
        let moved = dir.join(format!("waitplay-hook-moved{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(&exe, &moved).unwrap();
        make_executable(&moved).unwrap();
        d.refresh(&env(&home, &moved, &none, true));
        assert_eq!(d.report.get("claude-code").unwrap().status, Status::NeedsRepair);
        assert!(d.needs_reconnect("claude-code"));
        assert_eq!(d.banners(0)[0]["action"]["agent"], "claude-code");
        assert_eq!(d.plan_auto(0), ["claude-code"]);
        integ::claude_install(&settings, &moved).unwrap();
        d.refresh(&env(&home, &moved, &none, true));
        assert_eq!(d.report.get("claude-code").unwrap().status, Status::Healthy);

        // an agent update wipes the hooks: the user wanted them, so they are repaired
        std::fs::write(&settings, "{}").unwrap();
        d.refresh(&env(&home, &moved, &none, true));
        assert_eq!(d.report.get("claude-code").unwrap().status, Status::NeedsRepair);
        assert!(d.plan_auto(10 * 60_000).contains(&"claude-code".to_string()));

        // ...but a hook the user removed on purpose stays removed
        d.record("claude-code", false);
        d.refresh(&env(&home, &moved, &none, true));
        assert_eq!(d.report.get("claude-code").unwrap().status, Status::NotConnected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_config_is_reported_and_left_alone() {
        let dir = scratch("b");
        let home = dir.join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let exe = dir.join(format!("waitplay-hook{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&exe, b"x").unwrap();
        make_executable(&exe).unwrap();
        std::fs::write(integ::claude_settings_path(&home), "{ broken").unwrap();
        let mut d = doctor_in(&dir);
        d.refresh(&env(&home, &exe, &[], true));
        let h = d.report.get("claude-code").unwrap();
        assert_eq!(h.status, Status::Broken);
        assert!(d.plan_auto(0).is_empty());
        let b = d.banners(0);
        assert_eq!((b[0]["severity"].as_str(), b[0].get("action").is_none()), (Some("error"), true), "nothing to click: Vibe Play will not touch the file");
        assert_eq!(std::fs::read_to_string(integ::claude_settings_path(&home)).unwrap(), "{ broken");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_hook_program_is_broken_and_what_an_earlier_version_set_up_counts_as_wanted() {
        let dir = scratch("c");
        let home = dir.join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let old = dir.join(format!("waitplay-hook-old{}", std::env::consts::EXE_SUFFIX));
        integ::claude_install(&integ::claude_settings_path(&home), &old).unwrap();
        let exe = dir.join(format!("waitplay-hook-gone{}", std::env::consts::EXE_SUFFIX)); // never created
        let mut d = doctor_in(&dir);
        d.refresh(&env(&home, &exe, &[], true));
        // migration: the hooks were there when this version first ran, so the user wanted them
        assert_eq!(d.report.get("claude-code").unwrap().status, Status::Broken);
        assert!(d.report.get("claude-code").unwrap().issues.iter().any(|i| i.code == Code::HookProgramMissing));
        assert!(d.plan_auto(0).is_empty(), "reconnecting cannot help without the program");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_agent_gets_a_verdict_and_the_page_json_names_it() {
        let dir = scratch("d");
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let exe = dir.join("waitplay-hook");
        let mut d = doctor_in(&dir);
        let on = vec!["codex".to_string()];
        d.refresh(&env(&home, &exe, &on, false));
        assert_eq!(d.report.agents.len(), integ::AGENTS.len());
        assert_eq!(d.report.get("cursor").unwrap().status, Status::Manual);
        assert_eq!(d.report.get("gemini").unwrap().status, Status::NotDetected);
        // codex is on but not installed here: a watcher is only judged when its agent is present
        assert_eq!(d.report.get("codex").unwrap().status, Status::NotDetected);
        assert_eq!(d.agent_json("cursor")["status"], "manual");
        assert_eq!(d.agent_json("nobody"), Value::Null);
        assert_eq!(d.summary_json()["checked"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_is_judged_by_its_hooks_file_and_feature_flag_and_by_its_watcher() {
        use crate::codex_install as cx;
        if std::env::var_os("CODEX_HOME").is_some() {
            return; // the real Codex folder would be used: never touch it from a test
        }
        let dir = scratch("e");
        let home = dir.join("home");
        let codex = cx::codex_dir(&home);
        std::fs::create_dir_all(&codex).unwrap();
        let exe = dir.join(format!("waitplay-hook{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&exe, b"x").unwrap();
        make_executable(&exe).unwrap();
        let mut d = doctor_in(&dir);
        let on = vec!["codex".to_string()];
        let status = |d: &Doctor| d.report.get("codex").unwrap().status;

        // the watcher alone follows Codex; the hooks are not connected yet and nothing is repaired
        d.refresh(&env(&home, &exe, &on, true));
        assert_eq!(status(&d), Status::NotConnected);
        assert!(d.plan_auto(0).is_empty() && d.banners(0).is_empty());

        // Connect: hooks.json and the feature flag
        cx::install(&codex, &exe, cx::FeatureKey::Current).unwrap();
        d.record("codex", true);
        d.refresh(&env(&home, &exe, &on, true));
        assert_eq!(status(&d), Status::Healthy);

        // the app moves: outdated, repaired by reconnecting
        let moved = dir.join(format!("waitplay-hook-moved{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(&exe, &moved).unwrap();
        make_executable(&moved).unwrap();
        d.refresh(&env(&home, &moved, &on, true));
        assert_eq!(status(&d), Status::NeedsRepair);
        assert!(d.needs_reconnect("codex"));
        assert_eq!(d.banners(0)[0]["action"]["agent"], "codex");
        cx::install(&codex, &moved, cx::FeatureKey::Current).unwrap();
        d.refresh(&env(&home, &moved, &on, true));
        assert_eq!(status(&d), Status::Healthy);

        // Codex (or the user) switches the hooks feature off: the hooks do nothing, so that is outdated too
        let config = cx::config_path(&codex);
        let kept = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, "").unwrap();
        d.refresh(&env(&home, &moved, &on, true));
        assert_eq!(status(&d), Status::NeedsRepair);
        assert!(d.report.get("codex").unwrap().issues.iter().any(|i| i.code == Code::HooksOutdated));
        std::fs::write(&config, kept).unwrap();

        // an update wipes hooks.json: the user wanted the hooks, so that is repaired; a removal on purpose is not
        std::fs::remove_file(cx::hooks_path(&codex)).unwrap();
        d.refresh(&env(&home, &moved, &on, true));
        assert!(d.report.get("codex").unwrap().issues.iter().any(|i| i.code == Code::HooksMissing));
        assert!(d.plan_auto(10 * 60_000).contains(&"codex".to_string()));
        d.record("codex", false);
        d.refresh(&env(&home, &moved, &on, true));
        assert_eq!(status(&d), Status::NotConnected);

        // connected, but the watcher stopped: its own, repairable problem (reconnecting starts it again)
        cx::install(&codex, &moved, cx::FeatureKey::Current).unwrap();
        d.record("codex", true);
        let failing = |id: &str| (id == "codex").then(|| "it exited".to_string());
        d.refresh(&Env { home: &home, hook_exe: &moved, bridge_ok: true, watchers: &on, watcher_error: &failing });
        let health = d.report.get("codex").unwrap();
        assert_eq!(health.status, Status::NeedsRepair);
        assert!(health.issues.iter().any(|i| i.code == Code::WatcherFailed && i.repairable));
        assert!(d.needs_reconnect("codex"));
        assert!(d.plan_auto(20 * 60_000).is_empty(), "a watcher the supervisor restarts is not repaired by rewriting hooks");

        // a hooks file that is not JSON is never touched
        std::fs::write(cx::hooks_path(&codex), "{ nope").unwrap();
        d.refresh(&env(&home, &moved, &on, true));
        assert_eq!(status(&d), Status::Broken);
        assert_eq!(std::fs::read_to_string(cx::hooks_path(&codex)).unwrap(), "{ nope");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
