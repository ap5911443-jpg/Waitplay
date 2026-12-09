// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The two network sections of the settings window, shared by the Windows and the macOS app (see `admin`, which owns the rest):
//!
//!  * **Remote** (Open Island's `RemoteConnectionSection`, `docs/ssh-setup.md`): the machines Claude Code runs on over SSH. A machine is
//!    added by its `user@host`, set up (the hook client and Claude Code's hooks are put on it, see `remote_setup`), tested (one ping through
//!    ssh proves the login, the client, the token and this machine's bridge) and optionally kept connected: the app runs and supervises
//!    the `ssh -N -R` that forwards the machine's port to this machine's bridge, restarting it with a growing pause when it drops.
//!  * **Phone notifications** (`WatchSettingsPane`, `WatchNotificationRelay`): the bridge's relay for phones on the same network. The setting
//!    switches it on and off; the bridge keeps the pairing code and the paired phones (`GET /watch` and friends), and the app shows them.
//!
//! Slow work runs on worker threads and leaves its result in [`State`]; the app's one-second tick (see [`RemoteAdmin::tick`]) tells it to
//! repaint when something changed.

use crate::admin::Host;
use crate::remote_setup::{self, Ssh};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use waitplay_core::remote;
use waitplay_core::settings::{RemoteHost, MAX_REMOTE_HOSTS};
use waitplay_core::{now_ms, BridgeClient};

/// What the last action on a machine did.
#[derive(Clone, Debug, PartialEq)]
pub struct Op {
    pub kind: &'static str,
    /// `busy`, `ok` or `error`.
    pub state: &'static str,
    pub message: String,
}

#[derive(Default)]
struct State {
    ops: HashMap<String, Op>,
    /// Whether `ssh` can be started (`None`: not looked at yet).
    ssh: Option<bool>,
    /// The relay's last status from the bridge, and why there is none.
    watch: Option<Value>,
    watch_error: Option<String>,
    watch_at: i64,
    watch_busy: bool,
    dirty: bool,
}

/// The `ssh -N -R` of one machine.
struct Tunnel {
    child: Child,
    started: Instant,
    /// The last lines ssh printed.
    said: Arc<Mutex<String>>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Why a machine's tunnel is not running, and when it is tried again.
struct Retry {
    failures: u32,
    next: Instant,
    detail: String,
}

/// How long to wait after the `failures`-th failure in a row: 5 s, 10 s, 20 s, 40 s, then a minute.
pub fn backoff_secs(failures: u32) -> u64 {
    (5u64 << failures.saturating_sub(1).min(4)).min(60)
}

/// A tunnel that has stayed up this long counts as connected (ssh exits by itself when the forward cannot be made).
const UP_AFTER: Duration = Duration::from_secs(6);
const STABLE_AFTER: Duration = Duration::from_secs(20);

pub struct RemoteAdmin {
    state: Arc<Mutex<State>>,
    tunnels: HashMap<String, Tunnel>,
    retries: HashMap<String, Retry>,
    ticks: u64,
}

impl RemoteAdmin {
    pub fn new() -> RemoteAdmin {
        let state = Arc::new(Mutex::new(State::default()));
        let s = state.clone();
        let _ = std::thread::Builder::new().name("wp-ssh-check".into()).spawn(move || {
            let ok = remote_setup::ssh_available();
            let mut g = s.lock().unwrap_or_else(|p| p.into_inner());
            g.ssh = Some(ok);
            g.dirty = true;
        });
        RemoteAdmin { state, tunnels: HashMap::new(), retries: HashMap::new(), ticks: 0 }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ── tick ────────────────────────────────────────────────────────────────────────────────────────────────────────────

    /// Once a second. True when the page should be painted again.
    pub fn tick(&mut self, host: &dyn Host) -> bool {
        self.ticks += 1;
        let mut changed = self.sync_tunnels(&host.settings().remote_hosts);
        self.sync_watch(host.settings().watch_relay, host.settings_open());
        let mut g = self.lock();
        changed |= std::mem::take(&mut g.dirty);
        changed
    }

    fn sync_tunnels(&mut self, hosts: &[RemoteHost]) -> bool {
        let mut changed = false;
        let wanted: Vec<&str> = hosts.iter().filter(|h| h.tunnel).map(|h| h.target.as_str()).collect();
        let before = self.tunnels.len() + self.retries.len();
        self.tunnels.retain(|t, _| wanted.contains(&t.as_str()));
        self.retries.retain(|t, _| wanted.contains(&t.as_str()));
        changed |= before != self.tunnels.len() + self.retries.len();
        let now = Instant::now();
        for target in wanted {
            if let Some(t) = self.tunnels.get_mut(target) {
                match t.child.try_wait() {
                    Ok(None) => {
                        if t.started.elapsed() >= STABLE_AFTER {
                            if let Some(r) = self.retries.get_mut(target) {
                                r.failures = 0;
                            }
                        }
                        continue;
                    }
                    other => {
                        let said = t.said.lock().unwrap_or_else(|p| p.into_inner()).clone();
                        let detail = match other {
                            Ok(Some(s)) if s.success() => "The connection ended.".to_string(),
                            _ => remote_setup::explain(&said, remote::DEFAULT_REMOTE_PORT),
                        };
                        let failures = self.retries.get(target).map_or(0, |r| r.failures) + 1;
                        crate::wp_warn!("ssh tunnel to {} ended: {}", target, detail);
                        self.retries.insert(target.to_string(), Retry { failures, next: now + Duration::from_secs(backoff_secs(failures)), detail });
                        self.tunnels.remove(target);
                        changed = true;
                    }
                }
            }
            if self.retries.get(target).is_some_and(|r| now < r.next) {
                continue;
            }
            let ssh_ok = self.lock().ssh;
            if ssh_ok == Some(false) {
                let failures = self.retries.get(target).map_or(0, |r| r.failures) + 1;
                self.retries.insert(target.to_string(), Retry { failures, next: now + Duration::from_secs(60), detail: remote_setup::NO_SSH.to_string() });
                changed = true;
                continue;
            }
            match spawn_tunnel(target) {
                Ok(t) => {
                    crate::wp_info!("ssh tunnel to {} started", target);
                    self.tunnels.insert(target.to_string(), t);
                }
                Err(e) => {
                    let failures = self.retries.get(target).map_or(0, |r| r.failures) + 1;
                    self.retries.insert(target.to_string(), Retry { failures, next: now + Duration::from_secs(backoff_secs(failures)), detail: e });
                }
            }
            changed = true;
        }
        changed
    }

    /// The tunnel of a machine as the page shows it: `off`, `starting`, `up` or `down` (with why).
    fn tunnel_json(&self, host: &RemoteHost) -> Value {
        if !host.tunnel {
            return json!({ "state": "off", "detail": "" });
        }
        if let Some(t) = self.tunnels.get(&host.target) {
            return json!({ "state": if t.started.elapsed() >= UP_AFTER { "up" } else { "starting" }, "detail": "" });
        }
        match self.retries.get(&host.target) {
            Some(r) => {
                let wait = r.next.saturating_duration_since(Instant::now()).as_secs();
                json!({ "state": "down", "detail": format!("{} Trying again in {} s.", r.detail, wait) })
            }
            None => json!({ "state": "starting", "detail": "" }),
        }
    }

    fn tunnel_is_up(&self, target: &str) -> bool {
        self.tunnels.get(target).is_some_and(|t| t.started.elapsed() >= UP_AFTER)
    }

    /// Asks the bridge for the relay's state (every 2 s while the settings are open, every 8 s otherwise) and makes it match the setting:
    /// a bridge that was restarted comes back with the relay off.
    fn sync_watch(&mut self, want: bool, open: bool) {
        let due = if open { self.ticks % 2 == 0 } else { self.ticks % 8 == 0 };
        if !due {
            return;
        }
        {
            let mut g = self.lock();
            if g.watch_busy {
                return;
            }
            g.watch_busy = true;
        }
        let state = self.state.clone();
        let spawned = std::thread::Builder::new().name("wp-watch".into()).spawn(move || {
            let client = BridgeClient::new();
            let mut answer = client.watch_call("", None);
            if let Ok(v) = &answer {
                if v["running"].as_bool() != Some(want) {
                    answer = client.watch_call("", Some(&json!({ "enabled": want })));
                }
            }
            store_watch(&state, answer);
        });
        if spawned.is_err() {
            self.lock().watch_busy = false;
        }
    }

    // ── messages from the page ──────────────────────────────────────────────────────────────────────────────────────────

    /// Handles a message of the Remote or Phone sections; false when it is not one of them.
    pub fn ipc(&mut self, host: &mut dyn Host, t: &str, v: &Value) -> bool {
        let target = v.get("target").and_then(Value::as_str).unwrap_or("").trim().to_string();
        match t {
            "remoteAdd" => self.add_host(host, &target),
            "remoteRemove" => {
                let list: Vec<Value> = host.settings().remote_hosts.iter().filter(|h| h.target != target).map(host_json).collect();
                self.tunnels.remove(&target);
                self.retries.remove(&target);
                self.lock().ops.remove(&target);
                host.apply_patch(&json!({ "remoteHosts": list }));
            }
            "remoteTunnel" => {
                let on = v.get("on").and_then(Value::as_bool).unwrap_or(false);
                if host.settings().remote_hosts.iter().any(|h| h.target == target) {
                    self.retries.remove(&target);
                    let list: Vec<Value> = host.settings().remote_hosts.iter().map(|h| host_json(&RemoteHost { target: h.target.clone(), tunnel: if h.target == target { on } else { h.tunnel } })).collect();
                    host.apply_patch(&json!({ "remoteHosts": list }));
                }
            }
            "remoteSetup" | "remoteUninstall" | "remoteTest" => {
                if host.settings().remote_hosts.iter().any(|h| h.target == target) {
                    self.start_op(t.trim_start_matches("remote").to_ascii_lowercase().as_str(), &target);
                } else {
                    crate::wp_warn!("{}: {:?} is not a machine in the list", t, target);
                }
            }
            "remoteRotateToken" => {
                match remote::rotate_remote_token() {
                    Ok(_) => {
                        let mut g = self.lock();
                        g.ops.clear();
                        for h in &host.settings().remote_hosts {
                            g.ops.insert(h.target.clone(), Op { kind: "token", state: "error", message: "The access token changed. Press Set up again so this machine gets the new one.".into() });
                        }
                    }
                    Err(e) => host.problem("remote-token", "error", "The remote access token could not be renewed.", &e),
                }
            }
            "watchCode" | "watchRevoke" => self.watch_action(if t == "watchCode" { "/code" } else { "/revoke" }),
            _ => return false,
        }
        host.repaint();
        true
    }

    fn add_host(&mut self, host: &mut dyn Host, target: &str) {
        if let Err(e) = remote::validate_ssh_target(target) {
            host.problem("remote-add", "warning", &format!("\"{}\" cannot be added.", target.chars().take(60).collect::<String>()), &e);
            return;
        }
        host.clear_problem("remote-add");
        let mut list: Vec<Value> = host.settings().remote_hosts.iter().map(host_json).collect();
        if host.settings().remote_hosts.iter().any(|h| h.target.eq_ignore_ascii_case(target)) {
            return;
        }
        if list.len() >= MAX_REMOTE_HOSTS {
            host.problem("remote-add", "warning", "No more machines can be added.", &format!("At most {} machines are kept; remove one first.", MAX_REMOTE_HOSTS));
            return;
        }
        list.push(host_json(&RemoteHost { target: target.to_string(), tunnel: false }));
        host.apply_patch(&json!({ "remoteHosts": list }));
    }

    /// Runs `setup`, `uninstall` or `test` against a machine on a worker thread.
    fn start_op(&mut self, kind: &str, target: &str) {
        let kind: &'static str = match kind {
            "setup" => "setup",
            "uninstall" => "uninstall",
            _ => "test",
        };
        {
            let mut g = self.lock();
            if g.ops.get(target).is_some_and(|o| o.state == "busy") {
                return;
            }
            g.ops.insert(target.to_string(), Op { kind, state: "busy", message: String::new() });
        }
        let forward = !self.tunnel_is_up(target);
        let (state, target) = (self.state.clone(), target.to_string());
        let t2 = target.clone();
        let spawned = std::thread::Builder::new().name("wp-ssh-op".into()).spawn(move || {
            let (port, local) = (remote::DEFAULT_REMOTE_PORT, waitplay_core::paths::bridge_port());
            let result = run_op(&Ssh, kind, &target, port, local, forward, &remote::ensure_remote_token);
            let op = match result {
                Ok(message) => Op { kind, state: "ok", message },
                Err(message) => Op { kind, state: "error", message },
            };
            let mut g = state.lock().unwrap_or_else(|p| p.into_inner());
            g.ops.insert(target, op);
            g.dirty = true;
        });
        if spawned.is_err() {
            self.lock().ops.insert(t2, Op { kind, state: "error", message: "No worker thread could be started.".into() });
        }
    }

    fn watch_action(&mut self, sub: &'static str) {
        let state = self.state.clone();
        let _ = std::thread::Builder::new().name("wp-watch-act".into()).spawn(move || {
            let answer = BridgeClient::new().watch_call(sub, Some(&json!({})));
            store_watch(&state, answer);
        });
    }

    // ── what the page shows ─────────────────────────────────────────────────────────────────────────────────────────────

    /// `runtime.remote` and `runtime.watch` of the settings page. `remote_sessions` is how many listed sessions run on an SSH machine.
    pub fn runtime_json(&self, host: &dyn Host, remote_sessions: usize) -> Value {
        let s = host.settings();
        let (port, local) = (remote::DEFAULT_REMOTE_PORT, waitplay_core::paths::bridge_port());
        let g = self.lock();
        let hosts: Vec<Value> = s
            .remote_hosts
            .iter()
            .map(|h| {
                json!({
                    "target": h.target,
                    "tunnel": h.tunnel,
                    "tunnelState": self.tunnel_json(h),
                    "op": g.ops.get(&h.target).map(|o| json!({ "kind": o.kind, "state": o.state, "message": o.message })),
                    "command": remote::ssh_command(&h.target, port, local),
                    "config": remote::ssh_config_snippet(remote::host_of(&h.target), port, local),
                })
            })
            .collect();
        json!({
            "remote": {
                "hosts": hosts,
                "sessions": remote_sessions,
                "port": port,
                "localPort": local,
                "ssh": g.ssh,
                "tokenSet": remote::remote_token_path().is_file(),
                "note": remote::sshd_note(),
                "max": MAX_REMOTE_HOSTS,
            },
            "watch": watch_json(s.watch_relay, g.watch.as_ref(), g.watch_error.as_deref(), g.watch_at),
        })
    }
}

fn host_json(h: &RemoteHost) -> Value {
    json!({ "target": h.target, "tunnel": h.tunnel })
}

fn store_watch(state: &Arc<Mutex<State>>, answer: Result<Value, String>) {
    let mut g = state.lock().unwrap_or_else(|p| p.into_inner());
    g.watch_busy = false;
    let before = (g.watch.clone(), g.watch_error.clone());
    match answer {
        Ok(v) => {
            g.watch = Some(v);
            g.watch_error = None;
        }
        Err(e) => {
            g.watch = None;
            g.watch_error = Some(if e.contains("401") || e.contains("403") { "The bridge refused the app's token.".to_string() } else { "The local bridge is not running.".to_string() });
        }
    }
    g.watch_at = now_ms();
    // the code's countdown moves every second on the page by itself; only a change of state needs a repaint
    let after = (g.watch.clone(), g.watch_error.clone());
    let same = match (&before.0, &after.0) {
        (Some(a), Some(b)) => a["running"] == b["running"] && a["code"] == b["code"] && a["devices"] == b["devices"] && a["pairedTokens"] == b["pairedTokens"] && a["port"] == b["port"] && a["error"] == b["error"],
        (None, None) => before.1 == after.1,
        _ => false,
    };
    g.dirty |= !same;
}

/// `runtime.watch`: the setting, and what the bridge said about the relay (`GET /watch`), flattened for the page.
pub fn watch_json(enabled: bool, status: Option<&Value>, error: Option<&str>, fetched_at: i64) -> Value {
    let get = |k: &str| status.map_or(Value::Null, |s| s.get(k).cloned().unwrap_or(Value::Null));
    json!({
        "enabled": enabled,
        "bridge": status.is_some(),
        "error": error.map(Value::from).unwrap_or_else(|| get("error")),
        "running": status.is_some_and(|s| s["running"] == true),
        "port": get("port"),
        "urls": status.and_then(|s| s.get("urls")).cloned().unwrap_or_else(|| json!([])),
        "code": get("code"),
        "codeExpiresInSecs": get("codeExpiresInSecs"),
        "devices": status.and_then(|s| s["devices"].as_u64()).unwrap_or(0),
        "pairedTokens": status.and_then(|s| s["pairedTokens"].as_u64()).unwrap_or(0),
        "fetchedAt": fetched_at,
    })
}

/// One action on a machine; the setup also tests the result, so the message says whether the machine now reaches this one.
pub fn run_op(t: &dyn remote_setup::Transport, kind: &str, target: &str, port: u16, local: u16, forward: bool, token: &dyn Fn() -> Result<String, String>) -> Result<String, String> {
    match kind {
        "setup" => {
            let token = token().map_err(|e| format!("The access token could not be created: {}", e))?;
            let done = remote_setup::setup(t, target, port, &token)?;
            match remote_setup::test(t, target, port, local, forward) {
                Ok(reached) => Ok(format!("{} {}", done, reached)),
                Err(why) => Err(format!("{} The test then failed: {}", done, why)),
            }
        }
        "uninstall" => remote_setup::remove(t, target, port),
        _ => remote_setup::test(t, target, port, local, forward),
    }
}

fn spawn_tunnel(target: &str) -> Result<Tunnel, String> {
    remote::validate_ssh_target(target)?;
    let mut cmd = Command::new("ssh");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.args(remote_setup::tunnel_args(target, remote::DEFAULT_REMOTE_PORT, waitplay_core::paths::bridge_port())).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { remote_setup::NO_SSH.to_string() } else { format!("ssh could not be started: {}", e) })?;
    let said = Arc::new(Mutex::new(String::new()));
    if let Some(mut err) = child.stderr.take() {
        let said = said.clone();
        let _ = std::thread::Builder::new().name("wp-ssh-err".into()).spawn(move || {
            use std::io::Read;
            let mut buf = [0u8; 1024];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut s = said.lock().unwrap_or_else(|p| p.into_inner());
                s.push_str(&String::from_utf8_lossy(&buf[..n]));
                if s.len() > 2048 {
                    let cut = s.len() - 2048;
                    let at = (cut..s.len()).find(|i| s.is_char_boundary(*i)).unwrap_or(s.len());
                    s.drain(..at);
                }
            }
        });
    }
    Ok(Tunnel { child, started: Instant::now(), said })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_setup::{Output, Transport};
    use std::path::{Path, PathBuf};
    use waitplay_core::settings::Settings;

    #[derive(Default)]
    struct FakeHost {
        settings: Settings,
        patches: Vec<Value>,
        problems: Vec<String>,
        repaints: usize,
        open: bool,
    }

    impl Host for FakeHost {
        fn home(&self) -> PathBuf {
            PathBuf::from("/home/me")
        }
        fn settings(&self) -> &Settings {
            &self.settings
        }
        fn state_json(&self) -> Value {
            json!({})
        }
        fn agents_json(&self) -> Value {
            json!([])
        }
        fn apply_patch(&mut self, patch: &Value) {
            self.patches.push(patch.clone());
            self.settings.apply_patch(patch);
        }
        fn install_integration(&mut self, _id: &str, _install: bool) {}
        fn refresh_health(&mut self) {}
        fn problem(&mut self, id: &str, _severity: &str, _message: &str, _hint: &str) {
            self.problems.push(id.to_string());
        }
        fn clear_problem(&mut self, id: &str) {
            self.problems.retain(|p| p != id);
        }
        fn repaint(&mut self) {
            self.repaints += 1;
        }
        fn reveal(&mut self, _path: &Path) {}
        fn windows_json(&self) -> Value {
            json!([])
        }
        fn eval(&mut self, _window: &str, _script: &str) -> bool {
            false
        }
        fn settings_open(&self) -> bool {
            self.open
        }
        fn quit(&mut self) {}
    }

    fn idle() -> RemoteAdmin {
        // no ssh check thread in the tests that look at tunnels: they set `ssh` themselves
        RemoteAdmin { state: Arc::new(Mutex::new(State::default())), tunnels: HashMap::new(), retries: HashMap::new(), ticks: 0 }
    }

    #[test]
    fn adding_a_machine_validates_and_deduplicates() {
        let (mut a, mut h) = (idle(), FakeHost::default());
        assert!(a.ipc(&mut h, "remoteAdd", &json!({ "target": " me@build.example.com " })));
        assert_eq!(h.settings.remote_hosts, [RemoteHost { target: "me@build.example.com".into(), tunnel: false }]);
        a.ipc(&mut h, "remoteAdd", &json!({ "target": "ME@build.example.com" }));
        assert_eq!(h.settings.remote_hosts.len(), 1, "the same machine in another case is not added twice");
        for bad in ["-oProxyCommand=calc", "a b", "", "x;y"] {
            a.ipc(&mut h, "remoteAdd", &json!({ "target": bad }));
        }
        assert_eq!(h.settings.remote_hosts.len(), 1);
        assert!(h.problems.contains(&"remote-add".to_string()), "a refused name is said, not swallowed");
        assert!(h.repaints >= 1);
    }

    #[test]
    fn removing_a_machine_forgets_its_tunnel_and_last_result() {
        let (mut a, mut h) = (idle(), FakeHost::default());
        a.ipc(&mut h, "remoteAdd", &json!({ "target": "a@one" }));
        a.ipc(&mut h, "remoteAdd", &json!({ "target": "b@two" }));
        a.lock().ops.insert("a@one".into(), Op { kind: "test", state: "ok", message: "x".into() });
        a.ipc(&mut h, "remoteRemove", &json!({ "target": "a@one" }));
        assert_eq!(h.settings.remote_hosts.iter().map(|x| x.target.as_str()).collect::<Vec<_>>(), ["b@two"]);
        assert!(a.lock().ops.is_empty());
    }

    #[test]
    fn the_tunnel_switch_changes_only_its_own_machine() {
        let (mut a, mut h) = (idle(), FakeHost::default());
        a.ipc(&mut h, "remoteAdd", &json!({ "target": "a@one" }));
        a.ipc(&mut h, "remoteAdd", &json!({ "target": "b@two" }));
        a.ipc(&mut h, "remoteTunnel", &json!({ "target": "b@two", "on": true }));
        assert_eq!(h.settings.remote_hosts.iter().map(|x| x.tunnel).collect::<Vec<_>>(), [false, true]);
        a.ipc(&mut h, "remoteTunnel", &json!({ "target": "nobody@else", "on": true }));
        assert_eq!(h.settings.remote_hosts.len(), 2, "an unknown machine is ignored");
    }

    #[test]
    fn actions_only_run_against_listed_machines() {
        let (mut a, mut h) = (idle(), FakeHost::default());
        a.ipc(&mut h, "remoteSetup", &json!({ "target": "evil@host" }));
        assert!(a.lock().ops.is_empty(), "nothing is started for a machine the user did not add");
        assert!(!a.ipc(&mut h, "somethingElse", &json!({})));
    }

    #[test]
    fn the_page_gets_commands_for_every_machine() {
        let (mut a, mut h) = (idle(), FakeHost::default());
        a.ipc(&mut h, "remoteAdd", &json!({ "target": "me@srv" }));
        a.lock().ssh = Some(true);
        let v = a.runtime_json(&h, 3);
        let host = &v["remote"]["hosts"][0];
        assert_eq!(host["target"], "me@srv");
        assert!(host["command"].as_str().unwrap().contains("-R 127.0.0.1:31350:127.0.0.1:"), "{host}");
        assert!(host["config"].as_str().unwrap().starts_with("Host srv\n"), "{host}");
        assert_eq!((v["remote"]["sessions"].as_u64(), v["remote"]["ssh"].as_bool(), v["remote"]["port"].as_u64()), (Some(3), Some(true), Some(31350)));
        assert_eq!(host["tunnelState"]["state"], "off");
    }

    #[test]
    fn the_backoff_grows_and_stops_at_a_minute() {
        assert_eq!((1..=7).map(backoff_secs).collect::<Vec<_>>(), [5, 10, 20, 40, 60, 60, 60]);
        assert_eq!(backoff_secs(0), 5);
    }

    #[test]
    fn a_tunnel_that_cannot_start_is_retried_later_and_shown_as_down() {
        let (mut a, mut h) = (idle(), FakeHost::default());
        h.settings.remote_hosts = vec![RemoteHost { target: "me@srv".into(), tunnel: true }];
        a.lock().ssh = Some(false);
        assert!(a.sync_tunnels(&h.settings.remote_hosts));
        let v = a.runtime_json(&h, 0);
        let t = &v["remote"]["hosts"][0]["tunnelState"];
        assert_eq!(t["state"], "down");
        assert!(t["detail"].as_str().unwrap().contains("OpenSSH"), "{t}");
        // switched off: the bookkeeping goes with it
        h.settings.remote_hosts[0].tunnel = false;
        a.sync_tunnels(&h.settings.remote_hosts);
        assert!(a.retries.is_empty() && a.tunnels.is_empty());
    }

    #[test]
    fn the_relay_status_is_flattened_for_the_page() {
        let off = watch_json(false, None, Some("The local bridge is not running."), 5);
        assert_eq!((off["enabled"].as_bool(), off["bridge"].as_bool(), off["running"].as_bool()), (Some(false), Some(false), Some(false)));
        assert_eq!(off["error"], "The local bridge is not running.");
        let status = json!({ "enabled": true, "running": true, "port": 3151, "urls": ["http://192.168.1.5:3151"], "code": "4821", "codeExpiresInSecs": 90, "devices": 1, "pairedTokens": 2 });
        let on = watch_json(true, Some(&status), None, 9);
        assert_eq!((on["running"].as_bool(), on["code"].as_str(), on["devices"].as_u64(), on["pairedTokens"].as_u64()), (Some(true), Some("4821"), Some(1), Some(2)));
        assert_eq!(on["urls"][0], "http://192.168.1.5:3151");
        assert_eq!(on["error"], Value::Null);
        let failed = watch_json(true, Some(&json!({ "running": false, "error": "could not listen for phones: in use" })), None, 1);
        assert_eq!(failed["error"], "could not listen for phones: in use");
    }

    #[test]
    fn a_stored_answer_repaints_only_when_something_changed() {
        let a = idle();
        let ok = json!({ "running": true, "code": "1111", "devices": 0, "pairedTokens": 0, "port": 3151 });
        store_watch(&a.state, Ok(ok.clone()));
        assert!(std::mem::take(&mut a.lock().dirty));
        store_watch(&a.state, Ok(json!({ "running": true, "code": "1111", "devices": 0, "pairedTokens": 0, "port": 3151, "codeExpiresInSecs": 80 })));
        assert!(!a.lock().dirty, "the countdown alone does not repaint the page");
        store_watch(&a.state, Ok(json!({ "running": true, "code": "2222", "devices": 0, "pairedTokens": 0, "port": 3151 })));
        assert!(a.lock().dirty);
        store_watch(&a.state, Err("connection refused".into()));
        assert_eq!(a.lock().watch_error.as_deref(), Some("The local bridge is not running."));
    }

    /// A host that is not there: every run is refused with the ssh message of an unreachable machine.
    struct Down;
    impl Transport for Down {
        fn run(&self, _t: &str, _e: &[String], _s: &str, _i: &[u8]) -> Result<Output, String> {
            Ok(Output { code: 255, stdout: String::new(), stderr: "ssh: connect to host box port 22: Connection timed out".into() })
        }
    }

    #[test]
    fn an_unreachable_machine_fails_every_action_with_a_reason() {
        for kind in ["setup", "uninstall", "test"] {
            let e = run_op(&Down, kind, "me@box", 31350, 3150, true, &|| Ok("tok".to_string())).unwrap_err();
            assert!(e.contains("could not be reached"), "{kind}: {e}");
        }
    }
}
