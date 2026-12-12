// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The administration actions of the settings window that are not one agent's installer, shared by the Windows and the macOS app:
//! install / remove every agent's hooks at once (Open Island's "Install all"), revealing an agent's configuration file, choosing the
//! folder Claude Code keeps its configuration in (`updateClaudeConfigDirectory`), the diagnostics export (the harness artifacts of
//! `HarnessArtifactRecorder`, made for support), the harness itself (see `harness`), the SSH remote setup and the phone relay.
//!
//! The apps implement [`Host`] (what they can do) and pass it in; this module owns the decisions. Slow work (a folder dialog, `ssh`,
//! the bridge) runs on a worker thread and reports back through a queue of [`Event`]s that the app drains on its tick, so the UI
//! thread never waits.

#[cfg(target_os = "macos")]
use crate::mac::integrations as integ;
#[cfg(windows)]
use crate::win::integrations as integ;

use crate::harness::{self, Harness, Step};
use crate::remote_admin::RemoteAdmin;
use crate::{wp_info, wp_warn};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use waitplay_core::settings::Settings;

/// What the app lets the administration do.
pub trait Host {
    fn home(&self) -> PathBuf;
    fn settings(&self) -> &Settings;
    /// The settings page's whole state (`settings` and `runtime`), also what the diagnostics are made of.
    fn state_json(&self) -> Value;
    fn agents_json(&self) -> Value;
    /// The same path as a `set` message from the page: validated, saved, applied.
    fn apply_patch(&mut self, patch: &Value);
    fn install_integration(&mut self, id: &str, install: bool);
    fn refresh_health(&mut self);
    fn problem(&mut self, id: &str, severity: &str, message: &str, hint: &str);
    fn clear_problem(&mut self, id: &str);
    /// Push the settings page's state again.
    fn repaint(&mut self);
    /// Show a file (or its folder) in the file manager.
    fn reveal(&mut self, path: &Path);
    /// The position and size of the app's windows, for the harness report.
    fn windows_json(&self) -> Value;
    /// Run a script in the widget page (`"widget"`) or the settings page (`"settings"`); false when that window is not open.
    fn eval(&mut self, window: &str, script: &str) -> bool;
    /// Whether the settings window is on screen (the phone relay is looked at more often then).
    fn settings_open(&self) -> bool;
    fn quit(&mut self);
}

/// What a worker thread asks the app to do when it is done.
#[derive(Debug)]
pub enum Event {
    /// The folder dialog chose a Claude configuration folder.
    ClaudeDir(String),
    Problem { id: String, severity: String, message: String, hint: String },
    ClearProblem(String),
    Log(String),
}

#[derive(Default)]
struct Shared {
    events: Vec<Event>,
    /// The note under the Claude folder row: what changed, and what was left behind.
    claude_note: String,
    /// The last diagnostics folder written, or the error.
    diag_last: Option<String>,
    diag_error: Option<String>,
    diag_busy: bool,
    /// How many of the sessions the bridge lists come from a remote (SSH) host.
    remote_sessions: usize,
}

pub struct Admin {
    shared: Arc<Mutex<Shared>>,
    harness: Option<Harness>,
    /// How many pages the harness asked for their text and has not yet heard from.
    harness_pages: usize,
    /// The Remote (SSH) and Phone sections.
    remote: RemoteAdmin,
}

impl Admin {
    pub fn new() -> Admin {
        Admin { shared: Arc::new(Mutex::new(Shared::default())), harness: Harness::from_env(), harness_pages: 0, remote: RemoteAdmin::new() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn push(shared: &Arc<Mutex<Shared>>, e: Event) {
        shared.lock().unwrap_or_else(|p| p.into_inner()).events.push(e);
    }

    // ── harness ─────────────────────────────────────────────────────────────────────────────────────────────────────────

    /// What the environment asked of this run (see `harness`), when it asked for anything.
    pub fn harness_config(&self) -> Option<&harness::Config> {
        self.harness.as_ref().map(|h| &h.config)
    }

    pub fn milestone(&mut self, name: &str, message: Option<&str>) {
        if let Some(h) = self.harness.as_mut() {
            h.monitor.record_milestone(name, message);
        }
    }

    pub fn log_line(&mut self, message: &str) {
        if let Some(h) = self.harness.as_mut() {
            h.monitor.record_log(message);
        }
    }

    /// A page reported its text (`harnessDom`).
    pub fn on_harness_dom(&mut self, report: Value) {
        if let Some(h) = self.harness.as_mut() {
            h.on_dom(report);
        }
    }

    // ── sessions ────────────────────────────────────────────────────────────────────────────────────────────────────────

    /// The bridge's session list (`GET /sessions`), to count the sessions that run on a remote host.
    pub fn note_sessions(&mut self, body: Option<&str>) {
        let n = body.and_then(|b| serde_json::from_str::<Value>(b).ok()).map_or(0, |v| count_remote(&v));
        self.lock().remote_sessions = n;
    }

    // ── tick ────────────────────────────────────────────────────────────────────────────────────────────────────────────

    /// Called by the app every second: runs what the worker threads asked for and the harness timers.
    pub fn tick(&mut self, host: &mut dyn Host) {
        let events: Vec<Event> = std::mem::take(&mut self.lock().events);
        let any = !events.is_empty();
        for e in events {
            match e {
                Event::ClaudeDir(dir) => {
                    self.set_claude_dir(host, &dir);
                    self.log_line(&format!("Claude configuration folder: {}", if dir.is_empty() { "default" } else { "chosen" }));
                }
                Event::Problem { id, severity, message, hint } => host.problem(&id, &severity, &message, &hint),
                Event::ClearProblem(id) => host.clear_problem(&id),
                Event::Log(line) => self.log_line(&line),
            }
        }
        if any {
            host.repaint();
        }
        if self.remote.tick(host) {
            host.repaint();
        }
        self.tick_harness(host);
    }

    fn tick_harness(&mut self, host: &mut dyn Host) {
        let Some(h) = self.harness.as_mut() else { return };
        let now = Instant::now();
        match h.tick(now) {
            Step::Capture => {
                self.harness_pages = ["widget", "settings"].into_iter().filter(|w| host.eval(w, &harness::dom_script(w))).count();
            }
            Step::Exit => host.quit(),
            Step::Nothing => {}
        }
        if h.ready_to_finish(self.harness_pages, now) {
            let state = redact(host.state_json());
            match h.finish_capture(&state, host.windows_json()) {
                Ok(p) => wp_info!("harness report written to {}", p.display()),
                Err(e) => wp_warn!("harness report failed: {}", e),
            }
        }
    }

    // ── what the page shows ─────────────────────────────────────────────────────────────────────────────────────────────

    /// The `admin` object of the settings page's `runtime`.
    pub fn runtime_json(&self, host: &dyn Host) -> Value {
        let s = self.lock();
        let agents = host.agents_json();
        let home = host.home();
        let env = std::env::var_os("CLAUDE_CONFIG_DIR");
        let mut v = json!({
            "bulk": { "installable": bulk_ids(&agents, true).len(), "removable": bulk_ids(&agents, false).len() },
            "claudeDir": claude_dir_json(&host.settings().claude_config_dir, &home, env.as_deref(), &s.claude_note),
            "diagnostics": { "busy": s.diag_busy, "last": s.diag_last, "error": s.diag_error },
            "remoteSessions": s.remote_sessions,
        });
        if let (Some(o), Value::Object(extra)) = (v.as_object_mut(), self.remote.runtime_json(host, s.remote_sessions)) {
            o.extend(extra);
        }
        v
    }

    // ── messages from the page ──────────────────────────────────────────────────────────────────────────────────────────

    /// Handles a message of the settings page; false when it is not one of this module's.
    pub fn ipc(&mut self, host: &mut dyn Host, t: &str, v: &Value) -> bool {
        if self.remote.ipc(host, t, v) {
            return true;
        }
        let str_of = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match t {
            "installAll" | "removeAll" => {
                let install = t == "installAll";
                let ids = bulk_ids(&host.agents_json(), install);
                wp_info!("{} {} agent(s) at once", if install { "connecting" } else { "disconnecting" }, ids.len());
                self.log_line(&format!("{} {} agent(s) at once", if install { "Connecting" } else { "Disconnecting" }, ids.len()));
                for id in ids {
                    host.install_integration(&id, install);
                }
            }
            "revealConfig" => {
                let id = str_of("agent");
                match config_location(&id, &host.home()) {
                    Some(p) => host.reveal(&p),
                    None => wp_warn!("no configuration file to show for {:?}", id),
                }
            }
            "chooseClaudeDir" => self.choose_claude_dir(host),
            "resetClaudeDir" => self.set_claude_dir(host, ""),
            "exportDiagnostics" => self.export_diagnostics(host),
            "revealDiagnostics" => {
                let last = self.lock().diag_last.clone();
                if let Some(p) = last {
                    host.reveal(&PathBuf::from(p).join("report.json"));
                }
            }
            "harnessDom" => self.on_harness_dom(v.clone()),
            _ => return false,
        }
        true
    }

    // ── the Claude configuration folder ─────────────────────────────────────────────────────────────────────────────────

    fn choose_claude_dir(&mut self, host: &mut dyn Host) {
        let shared = self.shared.clone();
        let started = std::thread::Builder::new().name("wp-choose-folder".into()).spawn(move || {
            if let Some(dir) = choose_folder("Choose Claude Code's configuration folder") {
                Admin::push(&shared, Event::ClaudeDir(dir.to_string_lossy().into_owned()));
            }
        });
        if started.is_err() {
            host.problem("claude-dir", "error", "The folder dialog could not be opened.", "");
        }
    }

    /// Chooses (or, with an empty path, resets) the folder: Open Island's `updateClaudeConfigDirectory`. Hooks in the old folder stay
    /// where they are; the note says so.
    fn set_claude_dir(&mut self, host: &mut dyn Host, dir: &str) {
        let (home, hook_exe) = (host.home(), waitplay_core::paths::sibling_exe("waitplay-hook"));
        let env = std::env::var_os("CLAUDE_CONFIG_DIR");
        let old = effective_claude_dir(&host.settings().claude_config_dir, &home, env.as_deref());
        let old_had_hooks = matches!(integ::claude_state(&old.join("settings.json"), &hook_exe), integ::ClaudeState::Configured);
        host.apply_patch(&json!({ "claudeConfigDir": dir }));
        let new = effective_claude_dir(&host.settings().claude_config_dir, &home, env.as_deref());
        self.lock().claude_note = dir_change_note(&old, &new, old_had_hooks);
        host.refresh_health();
        host.repaint();
    }


    // ── diagnostics ─────────────────────────────────────────────────────────────────────────────────────────────────────

    fn export_diagnostics(&mut self, host: &mut dyn Host) {
        if self.lock().diag_busy {
            return;
        }
        let state = redact(host.state_json());
        let root = waitplay_core::paths::app_support_dir().join("diagnostics");
        self.lock().diag_busy = true;
        let shared = self.shared.clone();
        let started = std::thread::Builder::new().name("wp-diagnostics".into()).spawn(move || {
            let result = write_diagnostics(&root, &state, &crate::logging::log_path());
            let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
            s.diag_busy = false;
            match result {
                Ok(dir) => {
                    wp_info!("diagnostics written to {}", dir.display());
                    s.diag_last = Some(dir.display().to_string());
                    s.diag_error = None;
                    s.events.push(Event::ClearProblem("diagnostics".into()));
                    s.events.push(Event::Log("Diagnostics written".into()));
                }
                Err(e) => {
                    wp_warn!("diagnostics: {}", e);
                    s.diag_error = Some(e.clone());
                    s.events.push(Event::Log(format!("Diagnostics failed: {}", e)));
                    s.events.push(Event::Problem { id: "diagnostics".into(), severity: "error".into(), message: "The diagnostics could not be saved.".into(), hint: e });
                }
            }
        });
        if started.is_err() {
            self.lock().diag_busy = false;
            host.problem("diagnostics", "error", "The diagnostics could not be saved.", "No worker thread could be started.");
        }
    }
}

// ── pure parts ───────────────────────────────────────────────────────────────────────────────────────────────────────────

/// How many sessions of a `{ sessions: [...] }` answer have `remote: true`.
pub fn count_remote(v: &Value) -> usize {
    v.get("sessions").and_then(Value::as_array).map_or(0, |a| a.iter().filter(|s| s.get("remote").and_then(Value::as_bool) == Some(true)).count())
}

/// The agents "Install all" / "Remove all" act on, from the agents the page shows: Install all connects every agent that is on this
/// computer, can be connected by Vibe Play and is not connected yet (Open Island: every hook that is not installed); Remove all
/// disconnects every connected one. Agents that are set up by hand are never touched.
pub fn bulk_ids(agents: &Value, install: bool) -> Vec<String> {
    agents
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| {
            let i = &a["integration"];
            let configured = i["state"] == "configured";
            i["canInstall"].as_bool() == Some(true) && if install { a["detected"].as_bool() == Some(true) && !configured } else { configured }
        })
        .filter_map(|a| a["id"].as_str().map(str::to_string))
        .collect()
}

/// The file "reveal the configuration" shows for an agent (Open Island's `revealInFinder(configLocationURL)`): its settings file or
/// the file the hooks were written to. `None` for an agent that has none (a watcher, or one set up by hand).
pub fn config_location(id: &str, home: &Path) -> Option<PathBuf> {
    if id == "claude-code" {
        return Some(integ::claude_settings_path(home));
    }
    if id == "codex" {
        let dir = crate::codex_install::codex_dir(home);
        let hooks = crate::codex_install::hooks_path(&dir);
        return Some(if hooks.exists() { hooks } else { crate::codex_install::config_path(&dir) });
    }
    if crate::agent_hooks::handles(id) {
        let places = crate::agent_hooks::locations(id, home);
        return places.iter().find(|p| p.exists()).or_else(|| places.first()).cloned();
    }
    None
}

/// The Claude configuration folder in force: the folder chosen in Settings, else `CLAUDE_CONFIG_DIR`, else `<home>/.claude`.
pub fn effective_claude_dir(chosen: &str, home: &Path, env: Option<&std::ffi::OsStr>) -> PathBuf {
    if !chosen.is_empty() {
        return PathBuf::from(chosen);
    }
    waitplay_core::paths::claude_config_dir_in(home, env)
}

fn claude_dir_json(chosen: &str, home: &Path, env: Option<&std::ffi::OsStr>, note: &str) -> Value {
    json!({
        "path": effective_claude_dir(chosen, home, env).display().to_string(),
        "custom": !chosen.is_empty(),
        "note": note,
    })
}

/// Open Island's status message after `updateClaudeConfigDirectory`.
pub fn dir_change_note(old: &Path, new: &Path, old_had_hooks: bool) -> String {
    if old_had_hooks && old != new {
        format!("Claude config folder changed to {}. Hooks in {} were not removed; remove them there if you no longer need them.", new.display(), old.display())
    } else {
        format!("Claude config folder set to {}.", new.display())
    }
}

/// A folder dialog (PowerShell on Windows, AppleScript on macOS: no extra dependency). `None` when cancelled or unavailable.
fn choose_folder(prompt: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let out = {
        use std::os::windows::process::CommandExt;
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description = '{}'; $d.ShowNewFolderButton = $true; if ($d.ShowDialog() -eq 'OK') {{ [Console]::Out.Write($d.SelectedPath) }}",
            prompt.replace('\'', "''")
        );
        std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-STA", "-WindowStyle", "Hidden", "-Command", &script]).creation_flags(0x0800_0000).output().ok()?
    };
    #[cfg(target_os = "macos")]
    let out = {
        let script = format!("POSIX path of (choose folder with prompt \"{}\")", prompt.replace('\\', "").replace('"', ""));
        std::process::Command::new("/usr/bin/osascript").args(["-e", &script]).output().ok()?
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let out: std::process::Output = {
        let _ = prompt;
        return None;
    };
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let p = PathBuf::from(text.trim_end_matches(['\n', '\r']));
    (!p.as_os_str().is_empty() && p.is_absolute()).then_some(p)
}

/// What a diagnostics report must not contain: who is signed in, what the sites' logins are, and anything the user typed or an agent
/// said (prompts, summaries, titles, folders). Timings, states, versions and settings stay.
pub fn redact(mut state: Value) -> Value {
    if let Some(o) = state.as_object_mut() {
        o.remove("account");
        o.remove("usage");
        if let Some(rt) = o.get_mut("runtime").and_then(Value::as_object_mut) {
            rt.remove("logins");
            rt.remove("logPath");
            // problem hints and connection details quote machine names, folders and ssh output
            rt.remove("errors");
            if let Some(agents) = rt.get_mut("agents").and_then(Value::as_array_mut) {
                for ag in agents {
                    if let Some(i) = ag.get_mut("integration").and_then(Value::as_object_mut) {
                        i.remove("detail");
                    }
                }
            }
            if let Some(rows) = rt.get_mut("sessions").and_then(Value::as_array_mut) {
                for r in rows {
                    if let Some(r) = r.as_object_mut() {
                        for k in ["prompt", "title", "summary", "project", "branch", "taskNow", "terminal"] {
                            r.remove(k);
                        }
                    }
                }
            }
            if let Some(a) = rt.get_mut("admin").and_then(Value::as_object_mut) {
                // machine names, ssh commands, this computer's address and the pairing code stay on this computer
                a.remove("claudeDir");
                if let Some(hosts) = a.get_mut("remote").and_then(|r| r.get_mut("hosts")).and_then(Value::as_array_mut) {
                    for h in hosts {
                        if let Some(h) = h.as_object_mut() {
                            for k in ["target", "command", "config", "op", "tunnelState", "name", "label"] {
                                h.remove(k);
                            }
                        }
                    }
                }
                if let Some(w) = a.get_mut("watch").and_then(Value::as_object_mut) {
                    for k in ["code", "urls"] {
                        w.remove(k);
                    }
                }
            }
        }
        if let Some(st) = o.get_mut("settings").and_then(Value::as_object_mut) {
            if st.get("claudeConfigDir").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
                st.insert("claudeConfigDir".into(), json!("(set)"));
            }
            st.remove("soundCustomFile");
            // which machines you reach over ssh is not for a support request: only how many
            if let Some(n) = st.get("remoteHosts").and_then(Value::as_array).map(Vec::len) {
                st.insert("remoteHosts".into(), json!(n));
            }
        }
    }
    state
}

/// A log for a support request without what identifies the user: their home folder becomes `~`, their account name goes, and the
/// lines that quote a terminal's title (which often carries the task), an ssh target or a terminal's identity are dropped.
pub fn scrub_log(text: &str, home: Option<&Path>) -> String {
    let mut homes: Vec<String> = Vec::new();
    if let Some(h) = home {
        let h = h.to_string_lossy().to_string();
        if h.len() > 3 {
            homes.push(h.replace('\\', "/"));
            homes.push(h.replace('/', "\\"));
            homes.push(h);
        }
    }
    // the last folder name, whichever separator the path uses (a Windows-style path is one component on macOS)
    let user = home
        .map(|h| h.to_string_lossy().trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string())
        .filter(|u| u.len() > 2);
    let mut out = text
        .lines()
        .filter(|l| !(l.contains("console title") || l.contains("ssh tunnel") || l.contains("terminal=") || l.contains("jump omp") || l.contains("target ")))
        .map(|l| {
            let mut l = l.to_string();
            for h in &homes {
                l = l.replace(h.as_str(), "~");
            }
            if let Some(u) = &user {
                l = l.replace(u.as_str(), "<user>");
            }
            l
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// The last `max` bytes of a text file (a log), from the start of a line. Empty when it cannot be read.
pub fn tail_of(path: &Path, max: usize) -> String {
    let Ok(bytes) = std::fs::read(path) else { return String::new() };
    if bytes.len() <= max {
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    let cut = &bytes[bytes.len() - max..];
    let start = cut.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
    String::from_utf8_lossy(&cut[start..]).into_owned()
}

/// Writes the diagnostics of a support request into a new folder under `root`: `report.json` (versions, platform, settings, agents, health,
/// bridge, sessions without any text), `app.log` (the end of the log file) and `README.txt`. Returns the folder.
pub fn write_diagnostics(root: &Path, state: &Value, log: &Path) -> Result<PathBuf, String> {
    let dir = root.join(format!("vibeplay-diagnostics-{}", waitplay_core::now_ms()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    let report = json!({
        "app": "Vibe Play",
        "version": state["runtime"]["version"],
        "build": state["runtime"]["build"],
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "createdAt": waitplay_core::now_ms(),
        "settings": state["settings"],
        "runtime": state["runtime"],
    });
    let write = |name: &str, body: &[u8]| std::fs::write(dir.join(name), body).map_err(|e| format!("cannot write {}: {}", dir.join(name).display(), e));
    write("report.json", &serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?)?;
    write("app.log", scrub_log(&tail_of(log, 256 * 1024), waitplay_core::paths::home_dir().as_deref()).as_bytes())?;
    write(
        "README.txt",
        b"Vibe Play diagnostics.\n\nreport.json has the version, the settings, which agents are connected and how healthy each connection is, and the sessions\nthe bridge lists (states and timings only). app.log is the end of the app's log file with your home folder, account name, terminal titles and ssh targets removed. Look it over before you send it.\nNothing here is meant to contain prompts, code, folder names or account details. Attach this folder to a support request; nothing was sent anywhere.\n",
    )?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, detected: bool, state: &str, can: bool) -> Value {
        json!({ "id": id, "detected": detected, "integration": { "state": state, "canInstall": can } })
    }

    #[test]
    fn a_support_log_loses_the_users_name_folders_titles_and_ssh_targets() {
        let log = "2026-12-08 INFO app: settings at C:\\Users\\jdoe\\AppData\\Local\\WaitPlay\\settings.json\n\
                   2026-12-08 INFO app: jump: agent pid 5, console title Some(\"fix the payroll bug\")\n\
                   2026-12-08 INFO app: ssh tunnel to alice@build-box ended\n\
                   2026-12-08 WARN app: path /Users/jdoe/code/app is gone\n\
                   2026-12-08 INFO app: widget pointer entered";
        let out = scrub_log(log, Some(Path::new("C:\\Users\\jdoe")));
        assert!(!out.contains("jdoe") && !out.contains("payroll") && !out.contains("build-box"), "{out}");
        assert!(out.contains("~\\AppData\\Local\\WaitPlay\\settings.json") && out.contains("widget pointer entered"), "{out}");
        let mac = scrub_log("opened /Users/jdoe/code/app", Some(Path::new("/Users/jdoe")));
        assert_eq!(mac, "opened ~/code/app");
    }

    #[test]
    fn install_all_connects_what_is_present_and_not_yet_connected() {
        let agents = json!([
            agent("claude-code", true, "notConfigured", true),
            agent("codex", true, "configured", true),
            agent("gemini", false, "notConfigured", true),
            agent("cursor", true, "manual", false),
            agent("kimi", true, "error", true),
        ]);
        assert_eq!(bulk_ids(&agents, true), ["claude-code", "kimi"]);
    }

    #[test]
    fn remove_all_disconnects_only_what_is_connected() {
        let agents = json!([agent("claude-code", true, "configured", true), agent("codex", false, "configured", true), agent("cursor", true, "manual", false), agent("kimi", true, "notConfigured", true)]);
        assert_eq!(bulk_ids(&agents, false), ["claude-code", "codex"]);
        assert!(bulk_ids(&json!(null), true).is_empty());
    }

    #[test]
    fn the_chosen_claude_folder_wins_over_the_environment() {
        let home = Path::new("/home/me");
        assert_eq!(effective_claude_dir("", home, None), home.join(".claude"));
        assert_eq!(effective_claude_dir("", home, Some(std::ffi::OsStr::new("~/cc"))), home.join("cc"));
        assert_eq!(effective_claude_dir("/work/claude", home, Some(std::ffi::OsStr::new("~/cc"))), PathBuf::from("/work/claude"));
    }

    #[test]
    fn the_folder_change_note_names_the_hooks_left_behind() {
        let (old, new) = (Path::new("/a"), Path::new("/b"));
        assert!(dir_change_note(old, new, true).contains("Hooks in /a were not removed"));
        assert_eq!(dir_change_note(old, new, false), "Claude config folder set to /b.");
        assert_eq!(dir_change_note(old, old, true), "Claude config folder set to /a.");
    }

    #[test]
    fn remote_sessions_are_counted_from_the_session_list() {
        let v = json!({ "sessions": [{ "sessionId": "a", "remote": true }, { "sessionId": "b" }, { "sessionId": "c", "remote": true }] });
        assert_eq!(count_remote(&v), 2);
        assert_eq!(count_remote(&json!({})), 0);
    }

    #[test]
    fn a_report_carries_no_account_prompt_or_folder() {
        let state = json!({
            "account": { "user": { "email": "me@example.com" } },
            "usage": { "claude": {} },
            "settings": { "claudeConfigDir": "C:\\Users\\me\\secret", "soundCustomFile": "custom.wav", "language": "en" },
            "runtime": { "version": "1.0", "logins": { "x": true }, "logPath": "C:\\Users\\me\\log", "sessions": [{ "id": "s", "act": "working", "prompt": "fix my password reset", "project": "bank", "terminal": "Terminal" }] }
        });
        let r = redact(state);
        let text = r.to_string();
        for leak in ["me@example.com", "secret", "password", "bank", "logins", "C:\\\\Users\\\\me\\\\log"] {
            assert!(!text.contains(leak), "{leak} leaked: {text}");
        }
        assert_eq!(r["settings"]["claudeConfigDir"], "(set)");
        assert_eq!(r["runtime"]["sessions"][0]["act"], "working");
    }

    #[test]
    fn the_log_tail_starts_at_a_line() {
        let dir = std::env::temp_dir().join(format!("wp-admin-tail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.log");
        std::fs::write(&p, "first line\nsecond line\nthird line\n").unwrap();
        assert_eq!(tail_of(&p, 1000), "first line\nsecond line\nthird line\n");
        assert_eq!(tail_of(&p, 18), "third line\n");
        assert_eq!(tail_of(&dir.join("missing.log"), 10), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diagnostics_are_written_to_a_new_folder() {
        let dir = std::env::temp_dir().join(format!("wp-admin-diag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("app.log");
        std::fs::write(&log, "line one\nline two\n").unwrap();
        let state = json!({ "settings": { "language": "en" }, "runtime": { "version": "9.9", "agents": [{ "id": "claude-code" }] } });
        let out = write_diagnostics(&dir.join("diagnostics"), &state, &log).unwrap();
        let report: Value = serde_json::from_slice(&std::fs::read(out.join("report.json")).unwrap()).unwrap();
        assert_eq!(report["version"], "9.9");
        assert_eq!(report["runtime"]["agents"][0]["id"], "claude-code");
        assert_eq!(std::fs::read_to_string(out.join("app.log")).unwrap(), "line one\nline two\n");
        assert!(out.join("README.txt").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod remote_tests {
    use super::*;

    #[test]
    fn a_report_names_no_machine_address_or_pairing_code() {
        let state = json!({
            "settings": { "remoteHosts": [{ "target": "me@10.1.2.3", "tunnel": true }], "language": "en" },
            "runtime": { "admin": {
                "remote": { "hosts": [{ "target": "me@10.1.2.3", "command": "ssh -R 1:127.0.0.1:2 me@10.1.2.3", "config": "Host x", "tunnel": true }], "sessions": 2 },
                "watch": { "enabled": true, "code": "4821", "urls": ["http://192.168.1.5:3151"], "devices": 1 }
            } }
        });
        let r = redact(state);
        let text = r.to_string();
        for leak in ["10.1.2.3", "4821", "192.168.1.5", "Host x"] {
            assert!(!text.contains(leak), "{leak} leaked: {text}");
        }
        assert_eq!(r["settings"]["remoteHosts"], 1);
        assert_eq!(r["runtime"]["admin"]["remote"]["hosts"][0]["tunnel"], true);
        assert_eq!(r["runtime"]["admin"]["watch"]["devices"], 1);
    }
}

#[cfg(test)]
mod host_tests {
    use super::*;

    #[derive(Default)]
    struct Host1 {
        settings: Settings,
        agents: Value,
        installed: Vec<(String, bool)>,
        revealed: Vec<PathBuf>,
        patches: Vec<Value>,
        repaints: usize,
        health_checks: usize,
    }

    impl Host for Host1 {
        fn home(&self) -> PathBuf {
            std::env::temp_dir().join("wp-admin-host-home")
        }
        fn settings(&self) -> &Settings {
            &self.settings
        }
        fn state_json(&self) -> Value {
            json!({})
        }
        fn agents_json(&self) -> Value {
            self.agents.clone()
        }
        fn apply_patch(&mut self, patch: &Value) {
            self.patches.push(patch.clone());
            self.settings.apply_patch(patch);
        }
        fn install_integration(&mut self, id: &str, install: bool) {
            self.installed.push((id.to_string(), install));
        }
        fn refresh_health(&mut self) {
            self.health_checks += 1;
        }
        fn problem(&mut self, _id: &str, _severity: &str, _message: &str, _hint: &str) {}
        fn clear_problem(&mut self, _id: &str) {}
        fn repaint(&mut self) {
            self.repaints += 1;
        }
        fn reveal(&mut self, path: &Path) {
            self.revealed.push(path.to_path_buf());
        }
        fn windows_json(&self) -> Value {
            json!({})
        }
        fn eval(&mut self, _window: &str, _script: &str) -> bool {
            false
        }
        fn settings_open(&self) -> bool {
            false
        }
        fn quit(&mut self) {}
    }

    fn agent(id: &str, detected: bool, state: &str) -> Value {
        json!({ "id": id, "detected": detected, "integration": { "state": state, "canInstall": true } })
    }

    #[test]
    fn install_all_and_remove_all_act_on_the_right_agents_only() {
        let mut a = Admin::new();
        let mut h = Host1 { agents: json!([agent("claude-code", true, "notConfigured"), agent("codex", true, "configured"), agent("gemini", false, "notConfigured")]), ..Default::default() };
        assert!(a.ipc(&mut h, "installAll", &json!({})));
        assert_eq!(h.installed, [("claude-code".to_string(), true)]);
        h.installed.clear();
        assert!(a.ipc(&mut h, "removeAll", &json!({})));
        assert_eq!(h.installed, [("codex".to_string(), false)]);
        let rt = a.runtime_json(&h);
        assert_eq!((rt["bulk"]["installable"].as_u64(), rt["bulk"]["removable"].as_u64()), (Some(1), Some(1)));
        assert_eq!(rt["remote"]["hosts"], json!([]), "the remote and phone sections are part of the same runtime object");
        assert_eq!(rt["watch"]["enabled"], false);
        assert!(!a.ipc(&mut h, "nothingOfMine", &json!({})));
    }

    #[test]
    fn revealing_a_configuration_file_goes_to_the_host() {
        let mut a = Admin::new();
        let mut h = Host1::default();
        assert!(a.ipc(&mut h, "revealConfig", &json!({ "agent": "claude-code" })));
        assert!(h.revealed[0].ends_with("settings.json"), "{:?}", h.revealed);
        assert!(a.ipc(&mut h, "revealConfig", &json!({ "agent": "no-such-agent" })));
        assert_eq!(h.revealed.len(), 1, "an agent without a configuration file shows nothing");
    }

    #[test]
    fn the_folder_chosen_in_the_dialog_is_applied_by_the_next_tick_and_explained() {
        let mut a = Admin::new();
        let mut h = Host1::default();
        let chosen = std::env::temp_dir().join("wp-admin-claude-dir");
        Admin::push(&a.shared, Event::ClaudeDir(chosen.to_string_lossy().into_owned()));
        a.tick(&mut h);
        assert_eq!(h.settings.claude_config_dir, chosen.to_string_lossy());
        assert!(h.health_checks >= 1 && h.repaints >= 1);
        let rt = a.runtime_json(&h);
        assert_eq!(rt["claudeDir"]["custom"], true);
        assert!(rt["claudeDir"]["note"].as_str().unwrap().contains("set to"), "{}", rt["claudeDir"]);
        assert!(a.ipc(&mut h, "resetClaudeDir", &json!({})));
        assert_eq!(h.settings.claude_config_dir, "");
        assert_eq!(a.runtime_json(&h)["claudeDir"]["custom"], false);
    }

    #[test]
    fn a_page_report_without_a_harness_is_ignored() {
        let mut a = Admin::new();
        let mut h = Host1::default();
        assert!(a.harness_config().is_none(), "a normal launch has no harness");
        assert!(a.ipc(&mut h, "harnessDom", &json!({ "kind": "settings" })));
    }
}
