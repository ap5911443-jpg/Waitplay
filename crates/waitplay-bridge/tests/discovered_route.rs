//! `POST /discovered`: the app reports what it sees of the machine (agent processes, apps, resolved terminals); the Open Island
//! reconciliation lists open agents as idle sessions, keeps them while their process lives and drops them with it.

mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn found_agents_are_listed_idle_and_vanish_with_their_process() {
    let bridge = start_bridge("tok").await;
    let addr = bridge.addr;
    let body = json!({ "processes": [
        { "tool": "claudeCode", "pid": 100, "workingDirectory": "/w/a", "terminalApp": "iTerm2", "terminalTty": "/dev/ttys001" },
        { "tool": "codex", "pid": 101, "workingDirectory": "/w/b" },
        { "tool": "nonsense", "pid": 102 },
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
        assert_eq!(s["processAlive"], true);
    }
    let claude = sessions.iter().find(|s| s["agent"] == "claude-code").unwrap();
    assert_eq!(claude["cwd"], "/w/a");
    assert_eq!(claude["pid"], 100);
    assert_eq!(claude["terminal"], "iTerm");
    assert_eq!(claude["tty"], "/dev/ttys001");
    assert_eq!(claude["jumpTarget"]["terminalApp"], "iTerm");
    assert_eq!(claude["jumpTarget"]["workingDirectory"], "/w/a");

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

    // both processes exit: the placeholder goes; the session that is working is not judged by the scan
    post_json(addr, "/discovered", &[("x-bridge-token", "tok")], &json!({ "processes": [] })).await;
    let list = get_auth(addr, "/sessions").await.json();
    let sessions = list["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["sessionId"], "real-1");
    assert!(sessions[0].get("discovered").is_none() || sessions[0]["discovered"] == false);
    assert_eq!(sessions[0]["processAlive"], true);
    bridge.shutdown();
}

#[tokio::test]
async fn resolved_jump_targets_reach_the_sessions_and_a_malformed_report_is_refused() {
    let bridge = start_bridge("tok").await;
    let addr = bridge.addr;
    post_json(
        addr,
        "/events",
        &[("x-bridge-token", "tok")],
        &json!({ "agent": "codex", "sessionId": "c-1", "event": "session_started", "timestamp": waitplay_core::now_ms(), "data": { "cwd": "/w/c" } }),
    )
    .await;
    let report = json!({
        "jumpTargets": { "c-1": { "terminalApp": "Ghostty", "workspaceName": "c", "paneTitle": "Codex c-1", "terminalTTY": "/dev/ttys009" } },
        "attachmentStates": { "c-1": "attached" },
    });
    let res = post_json(addr, "/discovered", &[("x-bridge-token", "tok")], &report).await;
    assert_eq!(res.status, 200);
    let list = get_auth(addr, "/sessions").await.json();
    let s = &list["sessions"][0];
    assert_eq!(s["sessionId"], "c-1");
    assert_eq!(s["jumpTarget"]["terminalApp"], "Ghostty");
    assert_eq!(s["jumpTarget"]["terminalTTY"], "/dev/ttys009");
    assert_eq!(s["tty"], "/dev/ttys009");

    let bad = post_json(addr, "/discovered", &[("x-bridge-token", "tok")], &json!([1, 2, 3])).await;
    assert_eq!(bad.status, 400);
    bridge.shutdown();
}
