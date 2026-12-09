// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The two network features of the settings window, through the real bridge router: Claude Code on another machine (`/remote/*`, its own token)
//! and the phone relay (`/watch` control on the main router, the phone's own listener). The relay is process-wide, so the tests take turns.

mod common;

use common::*;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Once;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static ENV: Once = Once::new();

/// A throwaway app-support folder (the remote token lives in it), a hook program that does not exist, and an ephemeral port for the relay.
fn env() {
    isolate_env();
    ENV.call_once(|| {
        let dir = std::env::temp_dir().join(format!("wp-remote-routes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("WAITPLAY_CONFIG_DIR", &dir);
        std::env::set_var("WAITPLAY_HOOK_EXE", dir.join("no-such-hook-program"));
        std::env::set_var("WAITPLAY_WATCH_PORT", "0");
        // no multicast sockets from the tests, except the one that is about announcing
        std::env::set_var("WAITPLAY_WATCH_BONJOUR", "0");
    });
}

fn hook_body(hook: &str) -> Value {
    json!({ "source": "claude", "hook": hook, "payload": { "session_id": "s" }, "env": { "host": "box", "user": "me" }, "remote": true })
}

#[tokio::test]
async fn the_remote_routes_take_the_remote_token_and_nothing_else_does() {
    let _turn = TURN.lock().await;
    env();
    // the tests take turns, and another one points the bridge at a program that exists: this one needs it missing
    std::env::set_var("WAITPLAY_HOOK_EXE", std::path::Path::new(&std::env::var_os("WAITPLAY_CONFIG_DIR").unwrap()).join("no-such-hook-program"));
    let remote = waitplay_core::remote::ensure_remote_token().unwrap();
    let bridge = start_bridge("tok").await;
    let a = bridge.addr;

    // no token, the main token and a wrong token are all refused, with a message that names the right header
    let res = request(a, "GET", "/remote/ping", &[], None).await;
    assert_eq!(res.status, 401);
    assert!(res.json()["message"].as_str().unwrap().contains("x-remote-token"), "{}", res.text());
    assert_eq!(request(a, "GET", "/remote/ping", &[("x-remote-token", "tok")], None).await.status, 401, "the bridge's own token opens nothing here");
    assert_eq!(request(a, "GET", "/remote/ping", &[("x-bridge-token", "tok")], None).await.status, 401);
    assert_eq!(request(a, "GET", "/remote/ping", &[("x-remote-token", "wrong-wrong-wrong-wrong-wrong-wrong-0")], None).await.status, 401);

    // the right one answers
    let res = request(a, "GET", "/remote/ping", &[("x-remote-token", &remote)], None).await;
    assert_eq!(res.status, 200);
    assert_eq!((res.json()["status"].as_str(), res.json()["version"].as_str()), (Some("ok"), Some(env!("CARGO_PKG_VERSION"))));

    // and it opens nothing of the main API, however it is presented
    for headers in [vec![("x-bridge-token", remote.as_str())], vec![("x-remote-token", remote.as_str())], vec![("Authorization", "Bearer x")]] {
        assert_eq!(request(a, "GET", "/sessions", &headers, None).await.status, 401, "{headers:?}");
    }
    let bearer = format!("Bearer {remote}");
    assert_eq!(request(a, "POST", "/events", &[("Authorization", &bearer), ("Content-Type", "application/json")], Some(event("s", "task_started").to_string().as_bytes())).await.status, 401);

    // the hook route: token first, then the body, then the program
    let body = hook_body("Stop");
    assert_eq!(post_json(a, "/remote/hook", &[], &body).await.status, 401);
    assert_eq!(post_json(a, "/remote/hook", &[("x-bridge-token", "tok")], &body).await.status, 401);
    let ok = [("x-remote-token", remote.as_str())];
    let bad = post_json(a, "/remote/hook", &ok, &hook_body("Nope")).await;
    assert_eq!((bad.status, bad.json()["error"].as_str()), (400, Some("ValidationError")));
    assert_eq!(post_json(a, "/remote/hook", &ok, &json!({ "hook": "Stop", "payload": [1] })).await.status, 400);
    let missing = post_json(a, "/remote/hook", &ok, &body).await;
    assert_eq!(missing.status, 503, "a valid request reaches the hook runner, which says its program is missing: {}", missing.text());
    assert_eq!(request(a, "GET", "/remote/hook", &ok, None).await.status, 405);
    assert_eq!(request(a, "POST", "/remote/ping", &ok, None).await.status, 405);
    assert_eq!(request(a, "GET", "/remote/other", &ok, None).await.status, 404);

    // a body that announces more than the 1 MB ceiling is refused before any of it is read
    let mut raw = TcpStream::connect(a).await.unwrap();
    let head = format!("POST /remote/hook HTTP/1.1\r\nHost: {a}\r\nConnection: close\r\nx-remote-token: {remote}\r\nContent-Type: application/json\r\nContent-Length: 2000000\r\n\r\n");
    raw.write_all(head.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let _ = raw.read_to_end(&mut answer).await;
    assert_eq!(parse_response(&answer).status, 413);

    // the other side of the split: an old remote token stops working once it is renewed
    let renewed = waitplay_core::remote::rotate_remote_token().unwrap();
    assert_ne!(renewed, remote);
    assert_eq!(request(a, "GET", "/remote/ping", &[("x-remote-token", &remote)], None).await.status, 401);
    assert_eq!(request(a, "GET", "/remote/ping", &[("x-remote-token", &renewed)], None).await.status, 200);
    bridge.shutdown();
}

/// Reads from the phone's stream until `needle` has arrived.
async fn read_until(stream: &mut TcpStream, seen: &mut String, needle: &str) {
    let waited = tokio::time::timeout(Duration::from_secs(10), async {
        while !seen.contains(needle) {
            let mut chunk = [0u8; 4096];
            let n = stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "the stream closed while waiting for {needle:?}: {seen}");
            seen.push_str(&String::from_utf8_lossy(&chunk[..n]));
        }
    })
    .await;
    assert!(waited.is_ok(), "timed out waiting for {needle:?}; got: {seen}");
}

#[tokio::test]
async fn the_phone_relay_pairs_streams_requests_and_takes_answers() {
    let _turn = TURN.lock().await;
    env();
    let bridge = start_bridge("tok").await;
    let a = bridge.addr;

    // the control API needs the bridge token, and the relay is off until it is asked for
    assert_eq!(get(a, "/watch").await.status, 401);
    assert_eq!(post_json(a, "/watch", &[], &json!({ "enabled": true })).await.status, 401);
    let off = get_auth(a, "/watch").await.json();
    assert_eq!((off["running"].as_bool(), off["enabled"].as_bool()), (Some(false), Some(false)));
    assert!(off["code"].is_null());
    assert_eq!(post_auth(a, "/watch", &json!({ "enabled": "yes" })).await.status, 400);

    let on = post_auth(a, "/watch", &json!({ "enabled": true })).await.json();
    assert_eq!(on["running"], true, "{on}");
    let port = on["port"].as_u64().unwrap() as u16;
    assert_ne!(port, a.port());
    assert_eq!((on["bonjour"].as_bool(), on["bonjourService"].as_str()), (Some(false), Some("_vibeplay-watch._tcp")), "switched off: nothing announced");
    let code = on["code"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 4);
    assert!(on["codeExpiresInSecs"].as_u64().unwrap() <= 120);
    let phone: SocketAddr = ([127, 0, 0, 1], port).into();

    // the page is public, everything else needs a pairing
    let page = get(phone, "/").await;
    assert_eq!(page.status, 200);
    assert!(page.text().contains("Pair this phone"));
    assert!(page.header("content-security-policy").is_some_and(|c| c.contains("default-src 'none'")));
    for (method, path) in [("GET", "/events"), ("GET", "/status"), ("POST", "/resolution")] {
        assert_eq!(request(phone, method, path, &[], None).await.status, 401, "{path}");
    }
    assert_eq!(post_json(phone, "/pair", &[], &json!({ "code": "abcd" })).await.status, 403, "a wrong code");

    let paired = post_json(phone, "/pair", &[], &json!({ "code": code })).await;
    assert_eq!(paired.status, 200, "{}", paired.text());
    let token = paired.json()["token"].as_str().unwrap().to_string();
    let bearer = format!("Bearer {token}");
    assert_eq!(post_json(phone, "/pair", &[], &json!({ "code": code })).await.status, 403, "a code works once");
    let after = get_auth(a, "/watch").await.json();
    assert_eq!(after["pairedTokens"], 1);
    assert_ne!(after["code"].as_str(), Some(code.as_str()), "a new code follows each pairing");
    assert_eq!(request(phone, "GET", "/status", &[("Authorization", &bearer)], None).await.json()["connected"], false);

    // the phone listens
    let mut stream = TcpStream::connect(phone).await.unwrap();
    stream.write_all(format!("GET /events HTTP/1.1\r\nHost: {phone}\r\nAuthorization: {bearer}\r\nAccept: text/event-stream\r\n\r\n").as_bytes()).await.unwrap();
    let mut seen = String::new();
    read_until(&mut stream, &mut seen, ": connected").await;
    assert!(seen.contains("200 OK") && seen.contains("text/event-stream"), "{seen}");
    assert_eq!(get_auth(a, "/watch").await.json()["devices"], 1);

    // an agent asks for a permission: the phone is told, and its answer reaches the agent's hook
    let created = post_auth(a, "/permissions", &json!({ "sessionId": "s1", "agent": "claude-code", "tool": "Bash", "summary": "run the tests", "kind": "permission", "corr": "c1" })).await.json();
    let id = created["id"].as_str().unwrap().to_string();
    read_until(&mut stream, &mut seen, "event: permissionRequested").await;
    assert!(seen.contains(&id) && seen.contains("run the tests"), "{seen}");
    let answered = post_json(phone, "/resolution", &[("Authorization", &bearer)], &json!({ "requestID": id, "action": "Allow" })).await;
    assert_eq!(answered.status, 200, "{}", answered.text());
    assert_eq!(get_auth(a, &format!("/permissions/{id}")).await.json()["decision"], "allow");
    read_until(&mut stream, &mut seen, "event: actionableStateResolved").await;
    assert_eq!(post_json(phone, "/resolution", &[("Authorization", &bearer)], &json!({ "requestID": id, "action": "Allow" })).await.status, 404, "answered once");

    // a question: the phone answers with one of the options
    let q = post_auth(a, "/permissions", &json!({ "sessionId": "s1", "agent": "claude-code", "tool": "AskUserQuestion", "kind": "question", "question": "Which one?", "options": ["Red", "Blue"], "corr": "c2" })).await.json();
    let qid = q["id"].as_str().unwrap().to_string();
    read_until(&mut stream, &mut seen, "event: questionAsked").await;
    assert_eq!(post_json(phone, "/resolution", &[("Authorization", &bearer)], &json!({ "requestID": qid, "action": "Green" })).await.status, 409, "not one of the options");
    assert_eq!(post_json(phone, "/resolution", &[("Authorization", &bearer)], &json!({ "requestID": qid, "action": "Blue" })).await.status, 200);
    let decided = get_auth(a, &format!("/permissions/{qid}")).await.json();
    assert_eq!((decided["decision"].as_str(), decided["answer"].as_str()), (Some("allow"), Some("Blue")));

    // a finished task
    for event_name in ["session_started", "task_started", "task_completed"] {
        assert_eq!(post_auth(a, "/events", &event("s2", event_name)).await.status, 200);
    }
    read_until(&mut stream, &mut seen, "event: sessionCompleted").await;

    // forgetting every phone ends their access; the code can be renewed on demand
    let before = get_auth(a, "/watch").await.json()["code"].as_str().unwrap().to_string();
    let renewed = post_auth(a, "/watch/code", &json!({})).await.json();
    assert_ne!(renewed["code"].as_str().unwrap(), before);
    let revoked = post_auth(a, "/watch/revoke", &json!({})).await.json();
    assert_eq!(revoked["pairedTokens"], 0);
    assert_eq!(request(phone, "GET", "/status", &[("Authorization", &bearer)], None).await.status, 401);

    // off again: nothing listens any more
    drop(stream);
    let down = post_auth(a, "/watch", &json!({ "enabled": false })).await.json();
    assert_eq!(down["running"], false);
    let gone = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if TcpStream::connect(phone).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(gone.is_ok(), "the phone listener is still open after the relay was turned off");
    assert_eq!(post_auth(a, "/watch/nothing", &json!({})).await.status, 404);
    bridge.shutdown();
}

/// A python that can run the client (the remote machines have `python3`; a Windows machine usually has `python`).
fn python() -> Option<&'static str> {
    ["python3", "python"].into_iter().find(|p| std::process::Command::new(p).arg("-c").arg("import sys; sys.exit(0 if sys.version_info >= (3, 6) else 1)").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()))
}

/// The shipped hook client against the real bridge: `--ping` proves the chain, a hook is relayed to the program the bridge runs and its output
/// and exit code come back, and a client with a wrong token or no forward never fails the agent.
#[tokio::test]
async fn the_shipped_python_client_talks_to_the_bridge() {
    let _turn = TURN.lock().await;
    env();
    let Some(python) = python() else {
        eprintln!("no python 3 here: the client test is skipped");
        return;
    };
    let token = waitplay_core::remote::ensure_remote_token().unwrap();
    let dir = std::path::PathBuf::from(std::env::var_os("WAITPLAY_CONFIG_DIR").unwrap());
    let home = dir.join("fake-home");
    std::fs::create_dir_all(home.join(".config").join("waitplay")).unwrap();
    let client = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../waitplay-app/assets/waitplay-hooks.py");
    assert!(client.is_file(), "{}", client.display());

    // the program the bridge runs for a relayed hook: echoes its input, says something on stderr, exits 3
    #[cfg(windows)]
    let (hook, body) = (dir.join("fake-hook.cmd"), "@echo off\r\nfindstr \"^\"\r\necho err 1>&2\r\nexit /b 3\r\n");
    #[cfg(not(windows))]
    let (hook, body) = (dir.join("fake-hook.sh"), "#!/bin/sh\ncat\necho err >&2\nexit 3\n");
    std::fs::write(&hook, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::env::set_var("WAITPLAY_HOOK_EXE", &hook);

    let bridge = start_bridge("tok").await;
    let config = |port: u16, token: &str| std::fs::write(home.join(".config").join("waitplay").join("remote.json"), waitplay_core::remote::remote_config_json(port, token)).unwrap();
    let run = |args: Vec<&'static str>, stdin: &'static str| {
        let (client, home, python) = (client.clone(), home.clone(), python);
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            let mut child = std::process::Command::new(python)
                .arg(client)
                .args(args)
                .env("HOME", &home)
                .env("USERPROFILE", &home)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
            child.wait_with_output().unwrap()
        })
    };

    config(bridge.addr.port(), &token);
    let ping = run(vec!["--ping"], "").await.unwrap();
    assert!(ping.status.success(), "{}", String::from_utf8_lossy(&ping.stderr));
    assert_eq!(String::from_utf8_lossy(&ping.stdout).trim(), format!("ok {}", env!("CARGO_PKG_VERSION")));

    let payload = r#"{"hook_event_name":"Stop","session_id":"remote-1"}"#;
    let out = run(vec!["--source", "claude"], payload).await.unwrap();
    assert_eq!(out.status.code(), Some(3), "the hook's exit code comes back: {}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("remote-1"), "the hook's stdin was the payload: {}", String::from_utf8_lossy(&out.stdout));
    assert!(String::from_utf8_lossy(&out.stderr).contains("err"));

    // a wrong token: the ping says so, a hook stays silent and lets the agent carry on
    config(bridge.addr.port(), &"0".repeat(48));
    let bad = run(vec!["--ping"], "").await.unwrap();
    assert!(!bad.status.success() && String::from_utf8_lossy(&bad.stderr).contains("refused the token"), "{}", String::from_utf8_lossy(&bad.stderr));
    let quiet = run(vec!["--source", "claude"], payload).await.unwrap();
    assert!(quiet.status.success() && quiet.stdout.is_empty());

    // no forward at all (nothing listens on that port): same
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    config(free, &token);
    assert!(!run(vec!["--ping"], "").await.unwrap().status.success());
    assert!(run(vec!["--source", "claude"], payload).await.unwrap().status.success());
    bridge.shutdown();
}

/// The relay announces itself over Bonjour while it listens, and whether or not that works never decides whether the relay does.
#[tokio::test]
async fn announcing_on_the_network_never_stops_the_relay() {
    let _turn = TURN.lock().await;
    env();
    std::env::set_var("WAITPLAY_WATCH_BONJOUR", "1");
    let bridge = start_bridge("tok").await;
    let a = bridge.addr;
    let on = post_auth(a, "/watch", &json!({ "enabled": true })).await.json();
    std::env::set_var("WAITPLAY_WATCH_BONJOUR", "0");
    assert_eq!(on["running"], true, "{on}");
    match on["bonjour"].as_bool() {
        Some(true) => assert!(on["bonjourName"].as_str().is_some_and(|n| !n.is_empty()), "an announced service has the computer's name: {on}"),
        // a machine without a usable network interface (a sandbox) says why, and carries on
        _ => assert!(on["bonjourError"].is_string(), "{on}"),
    }
    let phone: SocketAddr = ([127, 0, 0, 1], on["port"].as_u64().unwrap() as u16).into();
    assert_eq!(get(phone, "/").await.status, 200, "the relay serves phones either way");

    let down = post_auth(a, "/watch", &json!({ "enabled": false })).await.json();
    assert_eq!((down["running"].as_bool(), down["bonjour"].as_bool()), (Some(false), Some(false)), "withdrawn with the listener");
    bridge.shutdown();
}

// ---------------------------------------------------------------------------------------------------------------------------------
// The iPhone app (apps/ios) and the relay agree on the wire. No Swift runs here; these read the app's sources for the names it uses.
// ---------------------------------------------------------------------------------------------------------------------------------

fn ios_source(relative: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/ios").join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {}", path.display(), e))
}

/// The stored properties of `struct <name>` in a Swift source, as `(name, type)`.
fn swift_struct_fields(source: &str, name: &str) -> Vec<(String, String)> {
    let head = format!("struct {name}:");
    let start = source.find(&head).unwrap_or_else(|| panic!("struct {name} is not in the Swift source"));
    let body = &source[start..];
    let body = &body[body.find('{').unwrap() + 1..];
    let body = &body[..body.find("\n}").unwrap_or(body.len())];
    body.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("var ")?;
            let (field, ty) = rest.split_once(':')?;
            Some((field.trim().to_string(), ty.split('=').next().unwrap().trim().to_string()))
        })
        .collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

#[test]
fn the_iphone_app_browses_the_service_type_the_relay_announces() {
    let ty = waitplay_bridge::bonjour::SERVICE_TYPE;
    let discovery = ios_source("VibePlayMobile/Network/BonjourDiscovery.swift");
    assert!(discovery.contains(&format!("serviceType = \"{ty}\"")), "BonjourDiscovery browses a different service type than {ty}");
    // iOS 14+ only lets an app browse the types its Info.plist lists
    let plist = ios_source("VibePlayMobile/Info.plist");
    let listed: Vec<&str> = plist.split("<string>").skip(1).filter_map(|s| s.split("</string>").next()).filter(|s| s.starts_with('_')).collect();
    assert_eq!(listed, vec![ty], "NSBonjourServices");
    assert!(plist.contains("NSLocalNetworkUsageDescription"));
    // and what is announced is a service the phone can browse: `_name._tcp.local.`
    assert!(ty.starts_with('_') && ty.ends_with("._tcp"));
}

#[test]
fn the_iphone_app_decodes_exactly_the_fields_the_relay_sends() {
    use waitplay_bridge::watch::*;
    let swift = ios_source("VibePlayMobile/Models/WatchEvent.swift");
    let connection = ios_source("VibePlayMobile/Network/ConnectionManager.swift");

    let events = [
        (
            "WatchPermissionEvent",
            WatchSseEvent::PermissionRequested(WatchPermissionEvent {
                session_id: "s".into(),
                agent_tool: "Claude Code".into(),
                title: "Bash".into(),
                summary: "run".into(),
                working_directory: Some("repo".into()),
                primary_action: "Allow".into(),
                secondary_action: "Deny".into(),
                request_id: "r".into(),
                truncated: false,
            }),
        ),
        (
            "WatchQuestionEvent",
            WatchSseEvent::QuestionAsked(WatchQuestionEvent { session_id: "s".into(), agent_tool: "Claude Code".into(), title: "Which?".into(), options: vec!["A".into()], request_id: "r".into() }),
        ),
        ("WatchCompletionEvent", WatchSseEvent::SessionCompleted(WatchCompletionEvent { session_id: "s".into(), agent_tool: "Claude Code".into(), summary: "Task completed".into() })),
        ("WatchResolvedEvent", WatchSseEvent::ActionableStateResolved(WatchResolvedEvent { request_id: "r".into(), session_id: "s".into() })),
    ];
    for (swift_type, event) in events {
        // the frame the phone parses: `event: <name>` then `data: <json>`
        let frame = event.sse_string();
        let (name_line, data_line) = frame.trim_end().split_once('\n').unwrap();
        let name = name_line.strip_prefix("event: ").unwrap();
        let data: Value = serde_json::from_str(data_line.strip_prefix("data: ").unwrap()).unwrap();
        assert!(connection.contains(&format!("case \"{name}\":")), "ConnectionManager does not handle the SSE event {name}");

        let fields = swift_struct_fields(&swift, swift_type);
        let required: Vec<String> = fields.iter().filter(|(_, ty)| !ty.ends_with('?')).map(|(f, _)| f.clone()).collect();
        let all: Vec<String> = fields.iter().map(|(f, _)| f.clone()).collect();
        let sent: Vec<String> = data.as_object().unwrap().keys().cloned().collect();
        assert!(required.iter().all(|f| sent.contains(f)), "{name}: the app requires {required:?} but the relay sends {sent:?}");
        assert_eq!(sorted(sent.clone()), sorted(all), "{name}: the relay sends a field the app does not read, or the other way round");
    }

    // the two bodies the phone posts
    assert_eq!(sorted(swift_struct_fields(&swift, "WatchPairRequest").into_iter().map(|f| f.0).collect()), vec!["code"]);
    assert_eq!(sorted(swift_struct_fields(&swift, "WatchResolutionRequest").into_iter().map(|f| f.0).collect()), vec!["action", "requestID"]);
    assert_eq!(sorted(swift_struct_fields(&swift, "WatchPairResponse").into_iter().map(|f| f.0).collect()), vec!["serverId", "token"]);
    assert_eq!(sorted(swift_struct_fields(&swift, "WatchWhoamiResponse").into_iter().map(|f| f.0).collect()), vec!["serverId"]);
    assert_eq!(sorted(swift_struct_fields(&swift, "WatchStatusResponse").into_iter().map(|f| f.0).collect()), vec!["activeSessionCount", "connected"]);
}

// ---------------------------------------------------------------------------------------------------------------------------------
// The Xcode project itself: nothing here can build it, but a path that points nowhere only shows up on a Mac.
// ---------------------------------------------------------------------------------------------------------------------------------

fn ios_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/ios")
}

/// `key = value;` inside one pbxproj line or block, with quotes removed.
fn pbx_value(text: &str, key: &str) -> Option<String> {
    let needle = format!("{key} = ");
    let start = text.find(&needle)? + needle.len();
    let rest = &text[start..];
    let end = rest.find(';')?;
    Some(rest[..end].trim().trim_matches('"').to_string())
}

/// The id at the start of a pbxproj object line (`\t\tAB000001 /* name */ = {`).
fn pbx_id(line: &str) -> Option<&str> {
    let line = line.strip_prefix("\t\t")?;
    if line.starts_with('\t') {
        return None;
    }
    let id = line.split([' ', '=']).next()?;
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric())).then_some(id)
}

#[test]
fn every_path_in_the_xcode_project_exists_and_every_source_is_in_the_project() {
    use std::collections::{HashMap, HashSet};
    let project = ios_dir().join("VibePlayMobile.xcodeproj/project.pbxproj");
    let text = std::fs::read_to_string(&project).unwrap();

    // file references: id -> (path, sourceTree)
    let mut files: HashMap<String, (String, String)> = HashMap::new();
    for line in text.lines().filter(|l| l.contains("isa = PBXFileReference;")) {
        let id = pbx_id(line).unwrap();
        files.insert(id.to_string(), (pbx_value(line, "path").unwrap(), pbx_value(line, "sourceTree").unwrap()));
    }
    assert!(files.len() >= 20, "{} file references", files.len());

    // groups: id -> (children, path)
    let section = &text[text.find("/* Begin PBXGroup section */").unwrap()..text.find("/* End PBXGroup section */").unwrap()];
    let mut groups: HashMap<String, (Vec<String>, Option<String>)> = HashMap::new();
    let mut current: Option<(String, Vec<String>, Option<String>)> = None;
    let mut in_children = false;
    for line in section.lines() {
        if let Some(id) = pbx_id(line).filter(|_| line.ends_with("= {")) {
            current = Some((id.to_string(), Vec::new(), None));
        } else if line == "\t\t};" {
            if let Some((id, children, path)) = current.take() {
                groups.insert(id, (children, path));
            }
        } else if let Some((_, children, path)) = current.as_mut() {
            let t = line.trim();
            if t == "children = (" {
                in_children = true;
            } else if t == ");" {
                in_children = false;
            } else if in_children {
                children.push(t.split_whitespace().next().unwrap().to_string());
            } else if t.starts_with("path = ") {
                *path = pbx_value(t, "path");
            }
        }
    }
    let main_group = pbx_value(&text[text.find("mainGroup").unwrap()..], "mainGroup").unwrap().split_whitespace().next().unwrap().to_string();

    let mut in_project: HashSet<std::path::PathBuf> = HashSet::new();
    let mut stack = vec![(main_group, ios_dir())];
    while let Some((id, dir)) = stack.pop() {
        let (children, path) = groups.get(&id).unwrap_or_else(|| panic!("group {id} is not defined"));
        let dir = path.as_ref().map_or(dir.clone(), |p| dir.join(p));
        for child in children {
            if groups.contains_key(child) {
                stack.push((child.clone(), dir.clone()));
                continue;
            }
            let (path, tree) = files.get(child).unwrap_or_else(|| panic!("{child} is in a group but defined nowhere"));
            if tree == "BUILT_PRODUCTS_DIR" {
                continue;
            }
            let full = dir.join(path);
            assert!(full.exists(), "the project refers to {} which does not exist", full.display());
            in_project.insert(full);
        }
    }

    // every build file points at a file reference, and the Info.plist the target names is there
    for line in text.lines().filter(|l| l.contains("isa = PBXBuildFile;")) {
        let target = pbx_value(line, "fileRef").unwrap().split_whitespace().next().unwrap().to_string();
        assert!(files.contains_key(&target), "build file {line} refers to a missing file reference");
    }
    let plist = pbx_value(&text[text.find("\tINFOPLIST_FILE = ").unwrap()..], "INFOPLIST_FILE").unwrap();
    assert!(ios_dir().join(&plist).is_file(), "{plist}");

    // and the other way round: every source and resource on disk is in the project
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if path.is_dir() {
                if name.ends_with(".xcodeproj") || name.ends_with(".appiconset") || name.ends_with(".colorset") {
                    continue;
                }
                if name.ends_with(".xcassets") {
                    out.push(path);
                    continue;
                }
                walk(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut on_disk = Vec::new();
    walk(&ios_dir(), &mut on_disk);
    for path in on_disk {
        let name = path.file_name().unwrap().to_string_lossy();
        let wanted = ["swift", "xcassets", "xcstrings", "xcprivacy", "plist"].iter().any(|e| name.ends_with(&format!(".{e}")));
        assert!(!wanted || in_project.contains(&path), "{} is not in the Xcode project", path.display());
    }
}

#[test]
fn the_ios_tree_carries_no_open_island_identifiers_only_the_attribution() {
    fn walk(dir: &std::path::Path, hits: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, hits);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                for (n, line) in text.lines().enumerate() {
                    let lower = line.to_ascii_lowercase();
                    if (lower.contains("openisland") || lower.contains("open island") || lower.contains("open-island") || lower.contains("open-vibe-island")) && !line.contains("Portions ported from Open Island") {
                        hits.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
                    }
                }
            }
        }
    }
    let mut hits = Vec::new();
    walk(&ios_dir(), &mut hits);
    assert!(hits.is_empty(), "{hits:#?}");
    // and what the app is called, and its two bundle ids
    let project = std::fs::read_to_string(ios_dir().join("VibePlayMobile.xcodeproj/project.pbxproj")).unwrap();
    for needed in ["PRODUCT_BUNDLE_IDENTIFIER = com.vibeplay.mobile;", "PRODUCT_BUNDLE_IDENTIFIER = com.vibeplay.mobile.watchkitapp;", "INFOPLIST_KEY_WKCompanionAppBundleIdentifier = com.vibeplay.mobile;", "INFOPLIST_KEY_CFBundleDisplayName = \"Vibe Play\";"] {
        assert!(project.contains(needed), "{needed}");
    }
}
