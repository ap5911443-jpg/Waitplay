// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The SSH side of Settings' Remote section: what Open Island's `scripts/remote-setup.sh` and `docs/ssh-setup.md` ask the user to do by hand,
//! done by the app with the machine's own `ssh`.
//!
//!  * **Set up** a host: puts the Python hook client (`assets/waitplay-hooks.py`, the counterpart of `open-island-hooks.py`) and its
//!    configuration (the forwarded port and the persistent remote token, mode 0600) on the host and merges Claude Code's hooks into the
//!    host's `~/.claude/settings.json` without touching anything else in it (`waitplay_core::remote::merge_claude_hooks`).
//!  * **Remove**: takes the hooks out again and deletes the client and its configuration.
//!  * **Test**: runs the client's `--ping` on the host through a forward to this machine's bridge, so one answer proves ssh login, Python,
//!    the client, the token and the bridge.
//!  * **Tunnel**: [`tunnel_args`], the `ssh -N -R` the app keeps open for a host (the supervisor is in `admin`).
//!
//! `ssh` is run without a terminal (`BatchMode`): it uses keys and the ssh-agent, never prompts, and refuses an unknown host key; the
//! messages say what to do about each (see [`explain`]). Every remote command is a fixed text; nothing the user typed reaches a remote shell
//! (the target is validated and passed after `--`).

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use waitplay_core::remote::{self, REMOTE_CLIENT_REL, REMOTE_CONFIG_REL, REMOTE_SETTINGS_REL};

/// The hook client, as shipped inside the app.
pub const CLIENT_PY: &str = include_str!("../assets/waitplay-hooks.py");

/// What one `ssh` run produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Runs a fixed shell text on a host (`extra` are ssh options such as a forward). Real: [`Ssh`]; tests use a fake host.
pub trait Transport {
    fn run(&self, target: &str, extra: &[String], script: &str, stdin: &[u8]) -> Result<Output, String>;
}

/// The machine's `ssh`.
pub struct Ssh;

/// How long one ssh run may take at most.
const RUN_TIMEOUT: Duration = Duration::from_secs(45);

/// Options on every run: no prompts, a short connect timeout, and a dead connection noticed.
pub fn base_options() -> Vec<String> {
    ["-o", "BatchMode=yes", "-o", "ConnectTimeout=12", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=2", "-T"].iter().map(|s| s.to_string()).collect()
}

/// Reads a pipe to its end on its own thread (at most 256 KB are kept), so a chatty ssh never blocks on a full pipe.
fn read_all<R: Read + Send + 'static>(stream: Option<R>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stream {
            let _ = s.take(256 * 1024).read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

fn ssh_command() -> Command {
    #[allow(unused_mut)] // only Windows changes how the process is created
    let mut cmd = Command::new("ssh");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

impl Transport for Ssh {
    fn run(&self, target: &str, extra: &[String], script: &str, stdin: &[u8]) -> Result<Output, String> {
        remote::validate_ssh_target(target)?;
        let mut cmd = ssh_command();
        cmd.args(base_options()).args(extra).arg("--").arg(target).arg(script).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { NO_SSH.to_string() } else { format!("ssh could not be started: {}", e) })?;
        if let Some(mut pipe) = child.stdin.take() {
            let data = stdin.to_vec();
            std::thread::spawn(move || {
                let _ = pipe.write_all(&data);
            });
        }
        let (out_t, err_t) = (read_all(child.stdout.take()), read_all(child.stderr.take()));
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if start.elapsed() > RUN_TIMEOUT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("The machine did not answer in time.".into());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(40)),
                Err(e) => return Err(e.to_string()),
            }
        };
        Ok(Output { code: status.code().unwrap_or(-1), stdout: out_t.join().unwrap_or_default(), stderr: err_t.join().unwrap_or_default() })
    }
}

pub const NO_SSH: &str = "ssh was not found on this computer. Install the OpenSSH client (Windows: Settings, Optional features; macOS has it).";

/// Whether `ssh` can be started at all.
pub fn ssh_available() -> bool {
    let mut cmd = ssh_command();
    cmd.arg("-V").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.status().is_ok()
}

/// The `ssh -N -R` that keeps the forward to this machine's bridge open for a host.
pub fn tunnel_args(target: &str, remote_port: u16, local_port: u16) -> Vec<String> {
    let mut a: Vec<String> = ["-N", "-T", "-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=30", "-o", "ServerAliveCountMax=3", "-o", "ConnectTimeout=15"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    a.push("-R".into());
    a.push(format!("127.0.0.1:{}:127.0.0.1:{}", remote_port, local_port));
    a.push("--".into());
    a.push(target.into());
    a
}

/// What to do about a failed ssh run, from what ssh printed.
pub fn explain(stderr: &str, remote_port: u16) -> String {
    let s = stderr.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| s.contains(n));
    if has(&["host key verification failed", "remote host identification has changed"]) {
        "The machine's host key is not trusted yet. Connect once from a terminal (ssh user@host), accept the key, then try again.".into()
    } else if has(&["permission denied", "no more authentication methods", "too many authentication failures"]) {
        "ssh was refused. Vibe Play cannot type a password: add your key to the machine (ssh-copy-id) or load it into the ssh-agent, then try again.".into()
    } else if has(&["could not resolve hostname", "name or service not known", "nodename nor servname", "no such host"]) {
        "The host name was not found. Check the spelling, or the Host name in your ~/.ssh/config.".into()
    } else if has(&["remote port forwarding failed", "address already in use", "cannot listen to port"]) {
        format!("Port {} on the machine is taken, probably by an older connection. Close it (or wait a minute for it to time out) and try again.", remote_port)
    } else if has(&["connection refused", "timed out", "no route to host", "network is unreachable", "connection closed by", "connection reset"]) {
        "The machine could not be reached over ssh. Check that it is on, reachable from here, and that its ssh server is running.".into()
    } else {
        let line = stderr.lines().map(str::trim).rev().find(|l| !l.is_empty()).unwrap_or("ssh failed without a message.");
        line.chars().take(200).collect()
    }
}

/// An ssh run that did not exit 0, as the message to show.
fn failure(o: &Output, what: &str, remote_port: u16) -> String {
    if o.code == 255 || o.stderr.trim().is_empty() {
        format!("{}: {}", what, explain(&o.stderr, remote_port))
    } else {
        format!("{}: {}", what, o.stderr.lines().map(str::trim).rev().find(|l| !l.is_empty()).unwrap_or("failed").chars().take(200).collect::<String>())
    }
}

fn run_ok(t: &dyn Transport, target: &str, extra: &[String], script: &str, stdin: &[u8], what: &str, port: u16) -> Result<Output, String> {
    let o = t.run(target, extra, script, stdin)?;
    if o.code == 0 {
        Ok(o)
    } else {
        Err(failure(&o, what, port))
    }
}

const NO_FILE: &str = "__WP_NO_FILE__";

/// A file written through a temporary name and moved over the target, so an interrupted run never leaves half a file. `umask` decides who
/// can read it.
fn write_script(rel: &str, umask: &str, chmod: Option<&str>) -> String {
    let dir = rel.rsplit_once('/').map_or(".", |(d, _)| d);
    let chmod = chmod.map(|m| format!(" && chmod {} ~/{}.new", m, rel)).unwrap_or_default();
    format!("umask {umask}; mkdir -p ~/{dir} && cat > ~/{rel}.new{chmod} && mv ~/{rel}.new ~/{rel}")
}

fn read_settings_script() -> String {
    format!("if [ -f ~/{f} ]; then cat ~/{f}; else echo {NO_FILE}; fi", f = REMOTE_SETTINGS_REL)
}

/// The host's Claude Code settings (an empty object when there is no file), or why they cannot be merged into.
fn read_remote_settings(t: &dyn Transport, target: &str, port: u16) -> Result<Value, String> {
    let o = run_ok(t, target, &[], &read_settings_script(), b"", "Reading ~/.claude/settings.json", port)?;
    let text = o.stdout.trim();
    if text == NO_FILE || text.is_empty() {
        return Ok(json!({}));
    }
    let v: Value = serde_json::from_str(text).map_err(|e| format!("~/.claude/settings.json on the machine is not valid JSON ({}). Fix it there, then set up again.", e))?;
    remote::check_mergeable(&v).map_err(|e| format!("~/.claude/settings.json on the machine cannot be merged into: {}", e))?;
    Ok(v)
}

fn write_remote_settings(t: &dyn Transport, target: &str, settings: &Value, port: u16) -> Result<(), String> {
    let mut text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    text.push('\n');
    // the first change keeps the file as it was
    let f = REMOTE_SETTINGS_REL;
    let script = format!("umask 077; mkdir -p ~/.claude && if [ -f ~/{f} ] && [ ! -f ~/{f}.waitplay-backup ]; then cp ~/{f} ~/{f}.waitplay-backup; fi && cat > ~/{f}.new && mv ~/{f}.new ~/{f}");
    run_ok(t, target, &[], &script, text.as_bytes(), "Writing ~/.claude/settings.json", port)?;
    Ok(())
}

/// Installs the hook client, its configuration and Claude Code's hooks on `target`. Returns what was done.
pub fn setup(t: &dyn Transport, target: &str, remote_port: u16, token: &str) -> Result<String, String> {
    let probe = run_ok(t, target, &[], "command -v python3 >/dev/null 2>&1 && echo PY || echo NOPY", b"", "Connecting", remote_port)?;
    if probe.stdout.contains("NOPY") {
        return Err("Python 3 was not found on the machine. The hook client needs python3 (3.6 or newer).".into());
    }
    run_ok(t, target, &[], &write_script(REMOTE_CLIENT_REL, "022", Some("755")), CLIENT_PY.as_bytes(), "Copying the hook client", remote_port)?;
    run_ok(t, target, &[], &write_script(REMOTE_CONFIG_REL, "077", None), remote::remote_config_json(remote_port, token).as_bytes(), "Writing the configuration", remote_port)?;
    let existing = read_remote_settings(t, target, remote_port)?;
    let merged = remote::merge_claude_hooks(existing.clone(), remote::claude_hooks_fragment());
    let changed = merged != existing;
    if changed {
        write_remote_settings(t, target, &merged, remote_port)?;
    }
    Ok(if changed { "The hook client and Claude Code's hooks are installed on the machine.".into() } else { "The hook client is up to date; Claude Code's hooks were already in place.".into() })
}

/// Takes Claude Code's Vibe Play hooks, the client and its configuration off `target`.
pub fn remove(t: &dyn Transport, target: &str, remote_port: u16) -> Result<String, String> {
    let existing = read_remote_settings(t, target, remote_port)?;
    let cleaned = remote::remove_claude_hooks(existing.clone());
    if cleaned != existing {
        write_remote_settings(t, target, &cleaned, remote_port)?;
    }
    let script = format!("rm -f ~/{} ~/{}", REMOTE_CLIENT_REL, REMOTE_CONFIG_REL);
    run_ok(t, target, &[], &script, b"", "Removing the hook client", remote_port)?;
    Ok("Vibe Play's hooks and client are removed from the machine.".into())
}

/// The ping of the whole chain. `forward` adds a forward to this machine's bridge for the run (leave it out when the app keeps a tunnel
/// open: a second forward of the same port would fail).
pub fn test(t: &dyn Transport, target: &str, remote_port: u16, local_port: u16, forward: bool) -> Result<String, String> {
    let extra: Vec<String> = if forward { vec!["-o".into(), "ExitOnForwardFailure=yes".into(), "-R".into(), format!("127.0.0.1:{}:127.0.0.1:{}", remote_port, local_port)] } else { Vec::new() };
    let script = format!("python3 ~/{} --ping", REMOTE_CLIENT_REL);
    let o = t.run(target, &extra, &script, b"")?;
    if o.code == 0 && o.stdout.trim_start().starts_with("ok") {
        let version = o.stdout.trim().trim_start_matches("ok").trim();
        return Ok(if version.is_empty() { "The machine reaches Vibe Play.".into() } else { format!("The machine reaches Vibe Play {}.", version) });
    }
    if o.code == 255 {
        return Err(explain(&o.stderr, remote_port));
    }
    let said = o.stderr.lines().map(str::trim).rev().find(|l| !l.is_empty()).unwrap_or("");
    if said.contains("no configuration") || o.stderr.to_ascii_lowercase().contains("no such file") || o.code == 127 || o.code == 2 {
        return Err("The hook client is not installed on the machine. Press Set up.".into());
    }
    Err(if said.is_empty() { format!("The test failed (exit code {}).", o.code) } else { said.chars().take(200).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// A pretend host: its files by path relative to `~`, and every script it was asked to run.
    #[derive(Default)]
    struct Fake {
        files: RefCell<HashMap<String, String>>,
        ran: RefCell<Vec<(Vec<String>, String)>>,
        no_python: bool,
        fail_with: Option<Output>,
        ping: Option<Output>,
    }

    impl Transport for Fake {
        fn run(&self, _target: &str, extra: &[String], script: &str, stdin: &[u8]) -> Result<Output, String> {
            self.ran.borrow_mut().push((extra.to_vec(), script.to_string()));
            if let Some(o) = &self.fail_with {
                return Ok(o.clone());
            }
            let ok = |s: &str| Ok(Output { code: 0, stdout: s.to_string(), stderr: String::new() });
            if script.contains("command -v python3") {
                return ok(if self.no_python { "NOPY\n" } else { "PY\n" });
            }
            if script.starts_with("if [ -f ~/.claude/settings.json ]; then cat") {
                return ok(&self.files.borrow().get(".claude/settings.json").cloned().unwrap_or_else(|| format!("{NO_FILE}\n")));
            }
            if script.contains("--ping") {
                return Ok(self.ping.clone().unwrap_or(Output { code: 0, stdout: "ok 1.2.3\n".into(), stderr: String::new() }));
            }
            if script.starts_with("rm -f") {
                let mut f = self.files.borrow_mut();
                f.remove(REMOTE_CLIENT_REL);
                f.remove(REMOTE_CONFIG_REL);
                return ok("");
            }
            // `... cat > ~/<rel>.new ... && mv ~/<rel>.new ~/<rel>`
            let target_rel = script.rsplit("mv ~/").next().and_then(|s| s.split(".new").next()).unwrap().to_string();
            if script.contains("cat > ~/") {
                if script.contains("waitplay-backup") {
                    let old = self.files.borrow().get(&target_rel).cloned();
                    if let Some(old) = old {
                        self.files.borrow_mut().entry(format!("{target_rel}.waitplay-backup")).or_insert(old);
                    }
                }
                self.files.borrow_mut().insert(target_rel, String::from_utf8_lossy(stdin).into_owned());
                return ok("");
            }
            Err(format!("unexpected script {script}"))
        }
    }

    fn user_settings() -> String {
        json!({ "theme": "dark", "hooks": { "Stop": [{ "matcher": "", "hooks": [{ "type": "command", "command": "echo mine" }] }] } }).to_string()
    }

    #[test]
    fn setup_installs_the_client_config_and_merges_the_hooks() {
        let host = Fake::default();
        host.files.borrow_mut().insert(".claude/settings.json".into(), user_settings());
        let msg = setup(&host, "me@box", 31350, "tok").unwrap();
        assert!(msg.contains("installed"), "{msg}");
        let files = host.files.borrow();
        assert_eq!(files[REMOTE_CLIENT_REL], CLIENT_PY);
        let cfg: Value = serde_json::from_str(&files[REMOTE_CONFIG_REL]).unwrap();
        assert_eq!((cfg["port"].as_u64(), cfg["token"].as_str()), (Some(31350), Some("tok")));
        let settings: Value = serde_json::from_str(&files[".claude/settings.json"]).unwrap();
        assert_eq!(settings["theme"], "dark", "the user's keys stay");
        let stop = settings["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2, "the user's own hook stays and ours is added: {stop:?}");
        assert!(settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap().contains("waitplay-hooks.py"));
        assert_eq!(files[".claude/settings.json.waitplay-backup"], user_settings(), "the first change keeps the file as it was");
    }

    #[test]
    fn setup_twice_changes_nothing_the_second_time() {
        let host = Fake::default();
        setup(&host, "box", 31350, "tok").unwrap();
        let after_first = host.files.borrow().get(".claude/settings.json").cloned().unwrap();
        let writes_before = host.ran.borrow().iter().filter(|(_, s)| s.contains("settings.json.new")).count();
        let msg = setup(&host, "box", 31350, "tok").unwrap();
        assert!(msg.contains("already in place"), "{msg}");
        assert_eq!(host.files.borrow()[".claude/settings.json"], after_first);
        assert_eq!(host.ran.borrow().iter().filter(|(_, s)| s.contains("settings.json.new")).count(), writes_before, "no second write of the settings");
        let v: Value = serde_json::from_str(&after_first).unwrap();
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 1, "no hook is added twice");
    }

    #[test]
    fn setup_refuses_a_settings_file_it_cannot_merge_into() {
        let host = Fake::default();
        host.files.borrow_mut().insert(".claude/settings.json".into(), "{ not json".into());
        let e = setup(&host, "box", 31350, "tok").unwrap_err();
        assert!(e.contains("not valid JSON"), "{e}");
        assert_eq!(host.files.borrow()[".claude/settings.json"], "{ not json", "the file is untouched");
        let host = Fake::default();
        host.files.borrow_mut().insert(".claude/settings.json".into(), r#"{"hooks": {"Stop": 5}}"#.into());
        assert!(setup(&host, "box", 31350, "tok").unwrap_err().contains("cannot be merged"));
    }

    #[test]
    fn setup_needs_python() {
        let host = Fake { no_python: true, ..Default::default() };
        assert!(setup(&host, "box", 31350, "tok").unwrap_err().contains("Python 3"));
        assert!(host.files.borrow().is_empty(), "nothing was copied");
    }

    #[test]
    fn the_token_file_is_private_and_the_client_is_executable() {
        let host = Fake::default();
        setup(&host, "box", 31350, "tok").unwrap();
        let ran = host.ran.borrow();
        let cfg = ran.iter().find(|(_, s)| s.contains("remote.json.new")).unwrap();
        assert!(cfg.1.starts_with("umask 077;"), "{}", cfg.1);
        let client = ran.iter().find(|(_, s)| s.contains("waitplay-hooks.py.new")).unwrap();
        assert!(client.1.contains("chmod 755"), "{}", client.1);
    }

    #[test]
    fn remove_takes_ours_out_and_leaves_the_users_hooks() {
        let host = Fake::default();
        host.files.borrow_mut().insert(".claude/settings.json".into(), user_settings());
        setup(&host, "box", 31350, "tok").unwrap();
        remove(&host, "box", 31350).unwrap();
        let files = host.files.borrow();
        assert!(!files.contains_key(REMOTE_CLIENT_REL) && !files.contains_key(REMOTE_CONFIG_REL));
        let v: Value = serde_json::from_str(&files[".claude/settings.json"]).unwrap();
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "echo mine");
        assert!(v["hooks"].get("PreToolUse").is_none());
        assert_eq!(v["theme"], "dark");
    }

    #[test]
    fn test_reports_the_version_or_what_is_wrong() {
        let host = Fake::default();
        assert_eq!(test(&host, "box", 31350, 3150, true).unwrap(), "The machine reaches Vibe Play 1.2.3.");
        let (extra, script) = host.ran.borrow()[0].clone();
        assert!(extra.contains(&"127.0.0.1:31350:127.0.0.1:3150".to_string()), "{extra:?}");
        assert!(script.contains("--ping"));
        test(&host, "box", 31350, 3150, false).unwrap();
        assert!(host.ran.borrow()[1].0.is_empty(), "a running tunnel is not forwarded again");

        let host = Fake { ping: Some(Output { code: 1, stdout: String::new(), stderr: "Vibe Play refused the token (status 401); run Set up again in Vibe Play\n".into() }), ..Default::default() };
        assert!(test(&host, "box", 31350, 3150, true).unwrap_err().contains("refused the token"));
        let host = Fake { ping: Some(Output { code: 2, stdout: String::new(), stderr: "python3: can't open file\n".into() }), ..Default::default() };
        assert!(test(&host, "box", 31350, 3150, true).unwrap_err().contains("not installed"));
        let host = Fake { ping: Some(Output { code: 255, stdout: String::new(), stderr: "me@box: Permission denied (publickey).\n".into() }), ..Default::default() };
        assert!(test(&host, "box", 31350, 3150, true).unwrap_err().contains("ssh-agent"));
    }

    #[test]
    fn ssh_failures_say_what_to_do() {
        for (stderr, hint) in [
            ("Host key verification failed.", "host key"),
            ("me@h: Permission denied (publickey,password).", "ssh-copy-id"),
            ("ssh: Could not resolve hostname nope: Name or service not known", "host name was not found"),
            ("Warning: remote port forwarding failed for listen port 31350", "Port 31350"),
            ("ssh: connect to host 10.0.0.9 port 22: Connection timed out", "could not be reached"),
            ("something odd\n\n", "something odd"),
        ] {
            assert!(explain(stderr, 31350).contains(hint), "{stderr} -> {}", explain(stderr, 31350));
        }
        let host = Fake { fail_with: Some(Output { code: 255, stdout: String::new(), stderr: "Host key verification failed.".into() }), ..Default::default() };
        assert!(setup(&host, "box", 31350, "t").unwrap_err().starts_with("Connecting: The machine's host key"));
    }

    #[test]
    fn the_tunnel_forwards_the_remote_port_to_the_bridge_and_never_prompts() {
        let a = tunnel_args("me@box", 31350, 3150);
        assert_eq!(&a[a.len() - 4..], ["-R", "127.0.0.1:31350:127.0.0.1:3150", "--", "me@box"]);
        assert!(a.contains(&"BatchMode=yes".to_string()) && a.contains(&"ExitOnForwardFailure=yes".to_string()) && a.contains(&"-N".to_string()));
    }

    #[test]
    fn the_client_speaks_the_protocol_of_the_bridge() {
        for needle in ["x-remote-token", "/remote/hook", "/remote/ping", "\"hook\": name", "hook_event_name", "remote.json", "--ping", "PermissionRequest"] {
            assert!(CLIENT_PY.contains(needle), "the client lacks {needle}");
        }
        assert!(remote::REMOTE_CLIENT_REL.ends_with(waitplay_core::remote::CLIENT_MARKER));
        assert!(CLIENT_PY.starts_with("#!/usr/bin/env python3"));
        assert!(remote::remote_hook_command().contains("waitplay-hooks.py --source claude"));
    }

    #[test]
    fn an_option_like_target_never_reaches_ssh() {
        assert!(Ssh.run("-oProxyCommand=calc", &[], "true", b"").is_err());
        assert!(Ssh.run("a b", &[], "true", b"").is_err());
    }
}
