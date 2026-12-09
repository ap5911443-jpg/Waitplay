// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! `/remote/*`: Claude Code on another machine, over an SSH forward (Open Island's `docs/ssh-setup.md`).
//!
//! Open Island's Python client (`open-island-hooks.py`) wraps the hook JSON in a command envelope, sends it to the bridge's forwarded Unix
//! socket and prints the directive the bridge answers with. Vibe Play's hooks already do all of that locally (decode the hook, post the event,
//! put a permission request in front of the user and print Claude's directive), so the bridge does not decode anything a second time: the
//! client sends the hook's stdin JSON and this module runs the local `waitplay-hook claude-code <hook>` with it, in a minimal environment
//! (`WAITPLAY_REMOTE=1`, which flags the session `remote`), and returns what the hook printed. The remote client prints that and exits with the
//! same code; permission requests flow through the normal `/permissions` + widget path.
//!
//! Routes (all need the REMOTE token, `x-remote-token`, which opens nothing else; the main bridge token is refused here and the remote token is
//! refused everywhere else):
//!  * `GET /remote/ping`  -> `{ "status": "ok", "version": "..." }`
//!  * `POST /remote/hook` -> body `{ "source": "claude", "hook": "<hook_event_name>", "payload": {..the hook's stdin JSON..},
//!    "env": { "host": "...", "user": "..." }, "remote": true }`, answer `{ "stdout": "...", "stderr": "...", "exitCode": 0 }`.
//!
//! `WAITPLAY_HOOK_EXE` replaces the `waitplay-hook` binary next to the bridge (tests use a tiny fake; it is the bridge's own environment, never
//! something a request can set).

use crate::limits::RateLimiter;
use crate::security;
use crate::server::{error_json, header_str, json_response, reject, too_many, BridgeState, Resp};
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::header;
use hyper::{Method, StatusCode};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, LazyLock};
use std::time::{Duration, Instant};

/// The body ceiling of `/remote/hook`: a Claude hook payload (a tool's input and response) is far above the 32 KB of the other routes, which
/// keep theirs.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Hooks running at once; the next one waits for none of them and is told to try again.
pub const MAX_CONCURRENT_HOOKS: usize = 8;
/// Hook requests the remote token may make per [`HOOK_RATE_WINDOW`] (the token is the one identity of the route): the hook child is a process
/// spawn each time, so a holder of the token cannot make the bridge start them without bound; the rest get 429.
pub const HOOK_RATE_MAX: u32 = 20;
pub const HOOK_RATE_WINDOW: Duration = Duration::from_secs(10);
/// How long an ordinary hook may run (the local hooks give up after about a second).
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(45);
/// A permission request waits for the user: the hook's own limit is 300 s, plus a margin so it ends first.
pub const PERMISSION_TIMEOUT: Duration = Duration::from_secs(315);
/// The most of each of stdout and stderr that is kept and sent back.
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Every hook event Claude Code has (`waitplay-hook claude-code` decodes exactly these).
pub const CLAUDE_HOOKS: [&str; 14] = [
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "PermissionDenied",
    "Notification",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
];

/// What the hook child inherits from the bridge. Everything else is dropped: the child needs to find the temp folder (the signal files,
/// the token file), the user's folders and a way to resolve programs, nothing of what the user's shell exported.
const INHERITED_ENV: [&str; 22] = [
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "TEMP",
    "TMP",
    "TMPDIR",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "APPDATA",
    "PROGRAMDATA",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "WAITPLAY_CONFIG_DIR",
    "WAITPLAY_HOME",
    "LANG",
    "LC_ALL",
    "USERNAME",
];

static ACTIVE_HOOKS: AtomicUsize = AtomicUsize::new(0);
static HOOK_RATE: LazyLock<RateLimiter> = LazyLock::new(hook_rate);

fn hook_rate() -> RateLimiter {
    RateLimiter::new(HOOK_RATE_MAX, HOOK_RATE_WINDOW)
}

/// A slot among the [`MAX_CONCURRENT_HOOKS`]; released when dropped.
struct Slot;

impl Slot {
    fn take() -> Option<Slot> {
        let mut now = ACTIVE_HOOKS.load(Ordering::Relaxed);
        loop {
            if now >= MAX_CONCURRENT_HOOKS {
                return None;
            }
            match ACTIVE_HOOKS.compare_exchange_weak(now, now + 1, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return Some(Slot),
                Err(seen) => now = seen,
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE_HOOKS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Tells the blocking hook runner to give up when the request that wanted its answer is gone (the SSH connection dropped).
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Whether `path` is one of ours (`/remote` and below, case-insensitive like the other routes).
pub fn is_remote_path(path: &str) -> bool {
    let p = path.trim_start_matches('/').to_ascii_lowercase();
    p == "remote" || p.starts_with("remote/")
}

/// The right remote token, or the answer to send (401, or 429 once too many wrong attempts arrive, as for the main token). No token on disk
/// means nobody can be right.
fn check_remote_auth(state: &BridgeState, headers: &hyper::HeaderMap, what: &str) -> Result<(), Resp> {
    let presented = headers.get("x-remote-token").and_then(|v| v.to_str().ok()).map(str::trim).filter(|t| !t.is_empty());
    let expected = waitplay_core::remote::read_remote_token();
    match (presented, expected) {
        (Some(p), Some(e)) if security::tokens_equal(p, &e) => Ok(()),
        _ => Err(reject_remote(state, what)),
    }
}

fn reject_remote(state: &BridgeState, what: &str) -> Resp {
    // same throttle and log line as the main token; the answer names the right header
    let resp = reject(state, what);
    if resp.status() == StatusCode::UNAUTHORIZED {
        return error_json(401, "Unauthorized", "Missing or invalid remote token. Provide x-remote-token (see `waitplay remote-setup`).");
    }
    resp
}

/// The entry point `server::handle` calls for every `/remote/*` request, after the loopback and CORS checks.
pub async fn handle(state: &Arc<BridgeState>, parts: &hyper::http::request::Parts, body: Incoming) -> Resp {
    let path = parts.uri.path().trim_matches('/').to_ascii_lowercase();
    match (path.as_str(), &parts.method) {
        ("remote/ping", m) if m == Method::GET || m == Method::HEAD => match check_remote_auth(state, &parts.headers, "GET /remote/ping") {
            Ok(()) => json_response(200, &json!({ "status": "ok", "version": crate::bridge::BRIDGE_VERSION })),
            Err(resp) => resp,
        },
        ("remote/hook", &Method::POST) => hook(state, parts, body).await,
        ("remote/ping", _) | ("remote/hook", _) => error_json(405, "Method Not Allowed", "Use GET for /remote/ping and POST for /remote/hook."),
        _ => error_json(404, "NotFound", "No such remote route."),
    }
}

async fn hook(state: &Arc<BridgeState>, parts: &hyper::http::request::Parts, body: Incoming) -> Resp {
    // the token first: a peer without it must not make the bridge buffer a megabyte
    if let Err(resp) = check_remote_auth(state, &parts.headers, "POST /remote/hook") {
        return resp;
    }
    if !state.limits.events.allow() || !HOOK_RATE.allow() {
        return too_many("Too many remote hook requests. Slow down.");
    }
    let declared = header_str(&parts.headers, header::CONTENT_LENGTH).and_then(|v| v.trim().parse::<u64>().ok());
    if declared.is_some_and(|len| len > MAX_BODY_BYTES as u64) {
        return too_large();
    }
    let bytes: Bytes = match Limited::new(body, MAX_BODY_BYTES).collect().await {
        Ok(c) => c.to_bytes(),
        Err(e) if e.downcast_ref::<http_body_util::LengthLimitError>().is_some() => return too_large(),
        Err(_) => return error_json(400, "Bad Request", "request aborted"),
    };
    let request = match parse_request(&bytes) {
        Ok(r) => r,
        Err(message) => return error_json(400, "ValidationError", &message),
    };
    let Some(slot) = Slot::take() else {
        return too_many("Too many remote hooks are running at once.");
    };
    let exe = hook_exe();
    if !exe.is_file() {
        return error_json(503, "Service Unavailable", "waitplay-hook was not found next to the bridge.");
    }
    let port = (state.get_health)().port;
    let environment = child_env(port, &state.token, &request.host, &request.user);
    let timeout = if request.hook == "PermissionRequest" { PERMISSION_TIMEOUT } else { HOOK_TIMEOUT };
    let cancel = Arc::new(AtomicBool::new(false));
    let _cancel_when_gone = CancelOnDrop(cancel.clone());
    let args = ["claude-code".to_string(), request.hook.clone()];
    let stdin = request.stdin;
    let ran = tokio::task::spawn_blocking(move || {
        let _slot = slot; // held until the child is gone, even if nobody waits for the answer any more
        run_child(&exe, &args, stdin, &environment, timeout, &cancel)
    })
    .await;
    match ran {
        Ok(Ok(out)) => json_response(
            200,
            &json!({ "stdout": out.stdout, "stderr": out.stderr, "exitCode": out.exit_code, "timedOut": out.timed_out }),
        ),
        Ok(Err(e)) => error_json(500, "Internal Server Error", &format!("could not run waitplay-hook: {}", e)),
        Err(_) => error_json(500, "Internal Server Error", "the hook runner failed"),
    }
}

fn too_large() -> Resp {
    let mut resp = error_json(413, "Payload Too Large", "request entity too large");
    resp.headers_mut().insert(header::CONNECTION, header::HeaderValue::from_static("close"));
    resp
}

/// A validated `/remote/hook` body.
#[derive(Debug, PartialEq)]
pub struct HookRequest {
    pub hook: String,
    /// What goes to the hook's stdin: the payload, with `hook_event_name` filled in when the client left it out.
    pub stdin: Vec<u8>,
    pub host: String,
    pub user: String,
}

/// The request body: `source` is `claude` (or absent), `hook` one of [`CLAUDE_HOOKS`], `payload` an object; `env` contributes only `host` and
/// `user`, cleaned to host-name characters (they end up in the session's label, never in a command).
pub fn parse_request(bytes: &[u8]) -> Result<HookRequest, String> {
    let body: Value = serde_json::from_slice(bytes).map_err(|e| format!("the body is not JSON: {}", e))?;
    let Some(obj) = body.as_object() else { return Err("the body must be a JSON object".into()) };
    match obj.get("source") {
        None => {}
        Some(Value::String(s)) if s == "claude" => {}
        Some(_) => return Err("source must be \"claude\"".into()),
    }
    let hook = obj.get("hook").and_then(Value::as_str).unwrap_or("");
    if !CLAUDE_HOOKS.contains(&hook) {
        return Err(format!("hook must be one of: {}", CLAUDE_HOOKS.join(", ")));
    }
    let Some(mut payload) = obj.get("payload").and_then(Value::as_object).cloned() else { return Err("payload must be a JSON object".into()) };
    payload.entry("hook_event_name").or_insert_with(|| Value::String(hook.to_string()));
    let stdin = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    let env = obj.get("env").and_then(Value::as_object);
    let part = |k: &str| env.and_then(|e| e.get(k)).and_then(Value::as_str).map(waitplay_core::remote::clean_host_part).unwrap_or_default();
    Ok(HookRequest { hook: hook.to_string(), stdin, host: part("host"), user: part("user") })
}

/// The `waitplay-hook` to run: `WAITPLAY_HOOK_EXE` when set, else the one next to the bridge.
pub fn hook_exe() -> PathBuf {
    match std::env::var_os("WAITPLAY_HOOK_EXE").filter(|v| !v.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => waitplay_core::paths::sibling_exe("waitplay-hook"),
    }
}

/// The environment of the hook child: [`INHERITED_ENV`] from the bridge, then what makes the hook a remote one and lets it reach this bridge.
pub fn child_env(port: u16, token: &str, host: &str, user: &str) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| k.to_str().is_some_and(|k| INHERITED_ENV.iter().any(|w| w.eq_ignore_ascii_case(k))))
        .collect();
    let mut set = |k: &str, v: &str| env.push((OsString::from(k), OsString::from(v)));
    set("WAITPLAY_REMOTE", "1");
    set("BRIDGE_PORT", &port.to_string());
    set("BRIDGE_AUTH_TOKEN", token);
    if !host.is_empty() {
        set("WAITPLAY_REMOTE_HOST", host);
    }
    if !user.is_empty() {
        set("WAITPLAY_REMOTE_USER", user);
    }
    env
}

/// What the hook child did.
#[derive(Debug, PartialEq)]
pub struct HookOutput {
    pub stdout: String,
    pub stderr: String,
    /// The exit code; 0 when the child was killed (a hook never fails the agent, so neither does a hook that had to be stopped).
    pub exit_code: i32,
    pub timed_out: bool,
}

/// Reads a stream to its end on its own thread, keeping the first [`MAX_OUTPUT_BYTES`]; a child that prints more never blocks on a full pipe.
fn drain(mut stream: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().name("wp-remote-drain".into()).spawn(move || {
        let mut kept: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let room = MAX_OUTPUT_BYTES.saturating_sub(kept.len());
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = tx.send(kept);
    });
    rx
}

/// Runs `program args` with `stdin` as its input in exactly `env`, at most `timeout` (and not once `cancel` is set); blocking.
pub fn run_child(program: &Path, args: &[String], stdin: Vec<u8>, env: &[(OsString, OsString)], timeout: Duration, cancel: &AtomicBool) -> Result<HookOutput, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).env_clear().envs(env.iter().map(|(k, v)| (k, v))).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    // the payload goes in on its own thread: a child that exits without reading it must not leave us blocked on a full pipe
    if let Some(mut pipe) = child.stdin.take() {
        let _ = std::thread::Builder::new().name("wp-remote-stdin".into()).spawn(move || {
            let _ = pipe.write_all(&stdin);
        });
    }
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(0),
            Ok(None) if !cancel.load(Ordering::Acquire) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                timed_out = !cancel.load(Ordering::Acquire);
                let _ = child.kill();
                let _ = child.wait();
                break 0;
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
        }
    };
    // a grandchild may keep a pipe open after the child is gone: wait a moment for the rest, then go with what there is
    let take = |rx: Option<mpsc::Receiver<Vec<u8>>>| rx.and_then(|r| r.recv_timeout(Duration::from_secs(1)).ok()).unwrap_or_default();
    Ok(HookOutput {
        stdout: String::from_utf8_lossy(&take(out)).into_owned(),
        stderr: String::from_utf8_lossy(&take(err)).into_owned(),
        exit_code: code,
        timed_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(v: Value) -> Vec<u8> {
        serde_json::to_vec(&v).unwrap()
    }

    #[test]
    fn remote_paths_are_recognised() {
        assert!(is_remote_path("/remote/hook") && is_remote_path("/Remote/Ping/") && is_remote_path("/remote"));
        assert!(!is_remote_path("/remotely") && !is_remote_path("/events") && !is_remote_path("/sessions/remote"));
    }

    #[test]
    fn a_request_is_validated_and_the_payload_goes_to_stdin() {
        let r = parse_request(&body(json!({
            "source": "claude", "hook": "PreToolUse", "remote": true,
            "payload": { "session_id": "abc", "tool_name": "Bash" },
            "env": { "host": "box.example", "user": "me", "TERM_PROGRAM": "x", "host2": "ignored" }
        })))
        .unwrap();
        assert_eq!((r.hook.as_str(), r.host.as_str(), r.user.as_str()), ("PreToolUse", "box.example", "me"));
        let stdin: Value = serde_json::from_slice(&r.stdin).unwrap();
        assert_eq!(stdin, json!({ "session_id": "abc", "tool_name": "Bash", "hook_event_name": "PreToolUse" }));
        // the client's own hook_event_name is kept; source may be absent; env may be absent
        let r = parse_request(&body(json!({ "hook": "Stop", "payload": { "hook_event_name": "Stop" } }))).unwrap();
        assert_eq!((r.host.as_str(), r.user.as_str()), ("", ""));
    }

    #[test]
    fn a_bad_request_is_refused_with_a_reason() {
        let bad = |v: Value| parse_request(&body(v)).unwrap_err();
        assert!(bad(json!({ "hook": "Nope", "payload": {} })).contains("hook must be one of"));
        assert!(bad(json!({ "hook": "../../x", "payload": {} })).contains("hook must be one of"));
        assert!(bad(json!({ "payload": {} })).contains("hook must be one of"));
        assert!(bad(json!({ "hook": "Stop", "payload": [1] })).contains("payload"));
        assert!(bad(json!({ "hook": "Stop" })).contains("payload"));
        assert!(bad(json!({ "source": "codex", "hook": "Stop", "payload": {} })).contains("source"));
        assert!(bad(json!([1])).contains("object"));
        assert!(parse_request(b"{not json").unwrap_err().contains("not JSON"));
    }

    #[test]
    fn host_and_user_are_cleaned_to_host_characters() {
        let r = parse_request(&body(json!({ "hook": "Stop", "payload": {}, "env": { "host": "a b;rm -rf\n.example", "user": "m$(e)" } }))).unwrap();
        assert_eq!((r.host.as_str(), r.user.as_str()), ("abrm-rf.example", "me"));
    }

    #[test]
    fn every_hook_the_local_binary_knows_is_accepted() {
        for hook in CLAUDE_HOOKS {
            assert!(parse_request(&body(json!({ "hook": hook, "payload": {} }))).is_ok(), "{hook}");
        }
    }

    #[test]
    fn the_child_environment_is_minimal_and_marks_the_hook_remote() {
        std::env::set_var("WAITPLAY_PROBE_LEAK", "leak");
        let env = child_env(3150, "tok", "box", "me");
        let get = |k: &str| env.iter().find(|(n, _)| n.to_str() == Some(k)).map(|(_, v)| v.to_string_lossy().into_owned());
        assert_eq!(get("WAITPLAY_REMOTE").as_deref(), Some("1"));
        assert_eq!(get("BRIDGE_PORT").as_deref(), Some("3150"));
        assert_eq!(get("BRIDGE_AUTH_TOKEN").as_deref(), Some("tok"));
        assert_eq!(get("WAITPLAY_REMOTE_HOST").as_deref(), Some("box"));
        assert_eq!(get("WAITPLAY_REMOTE_USER").as_deref(), Some("me"));
        assert_eq!(get("WAITPLAY_PROBE_LEAK"), None, "what the bridge happens to have in its environment is not passed on");
        let bare = child_env(1, "t", "", "");
        assert!(!bare.iter().any(|(k, _)| k.to_str().is_some_and(|k| k.starts_with("WAITPLAY_REMOTE_"))));
        std::env::remove_var("WAITPLAY_PROBE_LEAK");
    }

    #[test]
    fn the_remote_token_gets_twenty_hook_requests_per_ten_seconds() {
        assert_eq!((HOOK_RATE_MAX, HOOK_RATE_WINDOW), (20, Duration::from_secs(10)));
        let limiter = hook_rate();
        assert!((0..HOOK_RATE_MAX).all(|_| limiter.allow()));
        assert!(!limiter.allow(), "the 21st request inside the window is refused");
    }

    #[test]
    fn at_most_eight_hooks_run_at_once() {
        // slots are process-wide: take what is free, check the cap, give it all back
        let mut held = Vec::new();
        while let Some(s) = Slot::take() {
            held.push(s);
        }
        assert!(held.len() <= MAX_CONCURRENT_HOOKS);
        assert!(Slot::take().is_none());
        held.pop();
        assert!(Slot::take().is_some(), "a released slot is free again");
        drop(held);
    }

    #[cfg(windows)]
    fn shell(script: &str) -> (PathBuf, Vec<String>) {
        (PathBuf::from("cmd"), vec!["/C".into(), script.into()])
    }
    #[cfg(not(windows))]
    fn shell(script: &str) -> (PathBuf, Vec<String>) {
        (PathBuf::from("sh"), vec!["-c".into(), script.into()])
    }

    /// `cmd`/`sh` need their own variables to start; the tests pass the same whitelist the bridge does.
    fn env() -> Vec<(OsString, OsString)> {
        child_env(1, "t", "", "")
    }

    #[test]
    fn the_child_gets_stdin_and_its_output_and_code_come_back() {
        // (the Windows shell cannot take the quotes of a script as one argument, so there the script is a batch file)
        #[cfg(windows)]
        let (p, a) = {
            let file = std::env::temp_dir().join(format!("wp-remote-child-{}.cmd", std::process::id()));
            std::fs::write(&file, "@echo off\r\nfindstr \"^\"\r\necho err 1>&2\r\nexit /b 3\r\n").unwrap();
            (file, Vec::new())
        };
        #[cfg(not(windows))]
        let (p, a) = shell("cat; echo err >&2; exit 3");
        let out = run_child(&p, &a, b"hello payload".to_vec(), &env(), Duration::from_secs(20), &AtomicBool::new(false)).unwrap();
        #[cfg(windows)]
        let _ = std::fs::remove_file(&p);
        assert!(out.stdout.contains("hello payload"), "{:?}", out.stdout);
        assert!(out.stderr.contains("err"), "{:?}", out.stderr);
        assert_eq!((out.exit_code, out.timed_out), (3, false));
    }

    #[test]
    fn a_hook_past_its_deadline_is_killed_and_reports_success() {
        #[cfg(windows)]
        let script = "ping -n 30 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let script = "sleep 30";
        let (p, a) = shell(script);
        let began = Instant::now();
        let out = run_child(&p, &a, Vec::new(), &env(), Duration::from_millis(300), &AtomicBool::new(false)).unwrap();
        assert!(out.timed_out && out.exit_code == 0);
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_hook_whose_request_is_gone_is_stopped() {
        #[cfg(windows)]
        let script = "ping -n 30 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let script = "sleep 30";
        let (p, a) = shell(script);
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::Release);
        });
        let began = Instant::now();
        let out = run_child(&p, &a, Vec::new(), &env(), Duration::from_secs(60), &cancel).unwrap();
        stopper.join().unwrap();
        assert!(!out.timed_out, "being cancelled is not a timeout");
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_program_that_does_not_exist_is_an_error() {
        assert!(run_child(Path::new("definitely-not-a-program-wp"), &[], Vec::new(), &[], Duration::from_secs(1), &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn output_is_capped() {
        #[cfg(windows)]
        let script = "for /L %i in (1,1,6000) do @echo 0123456789012345678901234567890123456789";
        #[cfg(not(windows))]
        let script = "i=0; while [ $i -lt 6000 ]; do echo 0123456789012345678901234567890123456789; i=$((i+1)); done";
        let (p, a) = shell(script);
        let out = run_child(&p, &a, Vec::new(), &env(), Duration::from_secs(30), &AtomicBool::new(false)).unwrap();
        assert_eq!(out.stdout.len(), MAX_OUTPUT_BYTES);
    }
}
