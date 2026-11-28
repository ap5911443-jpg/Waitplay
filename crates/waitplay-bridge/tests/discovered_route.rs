//! `POST /discovered`: the app reports the agent processes it sees; open agents become idle sessions and stay idle.

mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn found_agents_are_listed_idle_and_vanish_with_their_process() {
    let bridge = start_bridge("tok").await;
    let addr = bridge.addr;
    let body = json!({ "processes": [
        { "agent": "claude-code", "pid": 100, "cwd": "/w/a", "terminal": "iTerm2", "tty": "/dev/ttys001" },
        { "agent": "codex", "pid": 101, "cwd": "/w/b" },
        { "agent": "nonsense", "pid": 102 },
    ] });

    let unauth = post_json(addr, "/discovered", &[], &body).await;
    assert_eq!(unauth.status, 401);

    let res = post_json(addr, "/discovered", &[("x-bridge-token", "tok")], &body).await;
    assert_eq!(res.status, 200);
    assert_eq!(res.json()["found"], 2);

    let list = get_auth(addr, "/sessions").await.json();
    let sessions = list["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    for s in sessions {
        assert_eq!(s["status"], "IDLE", "a found agent is idle, never working");
        assert_eq!(s["discovered"], true);
    }
    let claude = sessions.iter().find(|s| s["agent"] == "claude-code").unwrap();
    assert_eq!(claude["cwd"], "/w/a");
    assert_eq!(claude["pid"], 100);
    assert_eq!(claude["terminal"], "iTerm2");

    // the agent's hook speaks for the same folder: one session, not two
    post_json(
        addr,
        "/events",
        &[("x-bridge-token", "tok")],
        &json!({ "agent": "claude-code", "sessionId": "real-1", "event": "task_started", "timestamp": waitplay_core::now_ms(), "data": { "cwd": "/w/a" } }),
    )
    .await;
    let list = get_auth(addr, "/sessions").await.json();
    let ids: Vec<&str> = list["sessions"].as_array().unwrap().iter().map(|s| s["sessionId"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&"real-1") && !ids.iter().any(|i| i.starts_with("found-claude-code")));

    // both processes exit: the placeholder goes, the real session is kept but no longer listed as open
    post_json(addr, "/discovered", &[("x-bridge-token", "tok")], &json!({ "processes": [] })).await;
    let list = get_auth(addr, "/sessions").await.json();
    let sessions = list["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["sessionId"], "real-1");
    assert!(sessions[0].get("discovered").is_none() || sessions[0]["discovered"] == false);
    bridge.shutdown();
}
