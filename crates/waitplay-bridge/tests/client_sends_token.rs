//! The shared `BridgeClient` (used by the menu-bar app, the entertainment window and the widget) must authenticate now that
//! `/sessions` and `/state` need the token. Its own test binary, because it sets `BRIDGE_AUTH_TOKEN` for the whole process.

mod common;

use common::*;
use std::time::Duration;
use waitplay_core::BridgeClient;

#[tokio::test]
async fn client_lists_sessions_with_the_token_and_gets_nothing_with_a_wrong_one() {
    isolate_env();
    let bridge = start_bridge("client-test-token").await;
    post_json(bridge.addr, "/events", &[("x-bridge-token", "client-test-token")], &event("client-session", "task_started")).await;
    let port = bridge.addr.port();

    std::env::set_var("BRIDGE_AUTH_TOKEN", "client-test-token");
    let body = tokio::task::spawn_blocking(move || BridgeClient::with_port(port).get_sessions(Duration::from_secs(5))).await.unwrap();
    let body = body.expect("the client's request is authenticated");
    assert!(body.contains("client-session"), "{body}");

    std::env::set_var("BRIDGE_AUTH_TOKEN", "some-other-token");
    let refused = tokio::task::spawn_blocking(move || BridgeClient::with_port(port).get_sessions(Duration::from_secs(5))).await.unwrap();
    assert!(refused.is_none(), "a client with the wrong token sees nothing");
    bridge.shutdown();
}

/// A program that got to the port before the bridge must not get the token, and its "allow" must not be believed.
#[tokio::test]
async fn a_squatter_on_the_bridge_port_never_sees_the_token() {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};
    isolate_env();
    std::env::set_var("BRIDGE_AUTH_TOKEN", "the-real-token");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<Mutex<String>> = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let Ok(mut s) = stream else { break };
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            log.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
            // it says what a bridge would say, and "allow" to everything, but cannot make the proof
            let body = r#"{"ok":true,"decision":"allow","proof":"0000"}"#;
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
        }
    });
    let decision = tokio::task::spawn_blocking(move || BridgeClient::with_port(port).permission_decision("p1-1")).await.unwrap();
    let wire = seen.lock().unwrap().clone();
    assert!(!wire.contains("the-real-token"), "the token was sent to a listener that could not prove it was the bridge:\n{wire}");
    assert!(decision.is_none_or(|d| d.decision != "allow") || !wire.contains("/permissions/p1-1"), "the squatter's allow was taken for a decision");
}
