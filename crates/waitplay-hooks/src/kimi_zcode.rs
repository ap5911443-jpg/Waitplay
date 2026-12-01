// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Kimi CLI and ZCode send Claude Code's hook payload (`isClaudeFormat` in `OpenIslandHooksCLI.swift`): the generic runner in
//! `agents.rs` decodes it with `claude::classify`. These tests pin what the two agents' payloads turn into: `KimiHooksTests`
//! (`resolvedAgentToolMapsKimiSource`) and `ZCodeHooksTests` (`decodesZcodeSessionStartPayload`,
//! `decodesZcodeStopPayloadWithLastAssistantMessage`, `resolvedAgentToolMapsZcodeSource`).

use crate::agents::{classify, meta_for, profile, session_for, Plan};
use serde_json::{json, Value};
use waitplay_core::protocol::AgentType;
use waitplay_core::session_state::AgentTool;

fn meta(agent: &str, payload: &Value) -> Value {
    Value::Object(meta_for(profile(agent).unwrap(), payload))
}

fn zcode_session_start() -> Value {
    json!({
        "session_id": "sess_7f6e70e1",
        "hook_event_name": "SessionStart",
        "cwd": "/Users/dev/project",
        "timestamp": "2026-09-17T10:00:00.000Z",
        "agent_type": "zcode",
        "permission_mode": "default",
        "transcript_path": "/tmp/zcode-claude-hook-abc/transcript.jsonl"
    })
}

// decodesZcodeSessionStartPayload
#[test]
fn a_zcode_session_start_payload_opens_a_session_with_its_mode_and_transcript() {
    let zcode = profile("zcode").unwrap();
    let payload = zcode_session_start();
    assert_eq!(classify(zcode, &payload), Plan::SessionStart);
    assert_eq!(session_for(zcode, &payload), "zcode-sess7f6e70e1");
    let m = meta("zcode", &payload);
    assert_eq!(m["claudeHook"], "SessionStart");
    assert_eq!(m["permissionMode"], "default");
    assert_eq!(m["transcript"], "/tmp/zcode-claude-hook-abc/transcript.jsonl");
    // the sentence names the agent that spoke, not Claude, and the project the session lives in
    assert_eq!(m["summary"], "Started ZCode session in project.");
    // the working folder travels as `cwd` of the event itself, not as session metadata
    assert!(m.get("cwd").is_none());
}

// decodesZcodeStopPayloadWithLastAssistantMessage
#[test]
fn a_zcode_stop_payload_carries_the_last_assistant_message() {
    let zcode = profile("zcode").unwrap();
    let payload = json!({
        "session_id": "sess_7f6e70e1",
        "hook_event_name": "Stop",
        "cwd": "/Users/dev/project",
        "last_assistant_message": "Done. All tests pass.",
        "stop_hook_active": false
    });
    assert_eq!(classify(zcode, &payload), Plan::Stop);
    let m = meta("zcode", &payload);
    assert_eq!(m["claudeHook"], "Stop");
    assert_eq!(m["lastMessage"], "Done. All tests pass.");
    assert_eq!(m["summary"], "Done. All tests pass.", "the completion card shows the answer");
    // without an answer the sentence is the agent's own
    let bare = json!({"session_id": "s", "hook_event_name": "Stop", "cwd": "/w"});
    assert_eq!(meta("zcode", &bare)["summary"], "ZCode completed the turn.");
    assert_eq!(meta("kimi", &bare)["summary"], "Kimi CLI completed the turn.");
}

// resolvedAgentToolMapsZcodeSource
#[test]
fn the_zcode_source_maps_to_the_zcode_tool() {
    let zcode = profile("zcode").unwrap();
    let agent = AgentType::parse(zcode.cmd).unwrap();
    assert_eq!(agent, AgentType::Zcode);
    let tool = AgentTool::from_agent_type(agent).unwrap();
    assert_eq!(tool, AgentTool::Zcode);
    assert_eq!(tool.display_name(), "ZCode");
    assert!(!tool.is_claude_code_fork());
    assert_eq!(tool.to_agent_type(), Some(AgentType::Zcode));
    assert!(zcode.claude_format);
}

// resolvedAgentToolMapsKimiSource
#[test]
fn the_kimi_source_maps_to_the_kimi_cli_tool() {
    let kimi = profile("kimi").unwrap();
    let agent = AgentType::parse(kimi.cmd).unwrap();
    assert_eq!(agent, AgentType::Kimi);
    let tool = AgentTool::from_agent_type(agent).unwrap();
    assert_eq!(tool, AgentTool::KimiCli);
    assert_eq!(tool.display_name(), "Kimi CLI");
    assert!(tool.is_claude_code_fork());
    assert_eq!(tool.to_agent_type(), Some(AgentType::Kimi));
    assert!(kimi.claude_format);
    let payload = json!({"cwd": "/tmp", "hook_event_name": "SessionStart", "session_id": "kimi-session-1"});
    assert_eq!(classify(kimi, &payload), Plan::SessionStart);
    assert_eq!(session_for(kimi, &payload), "kimi-kimisession1");
}

// Kimi's payload is Claude Code's too: every sentence of every event names Kimi, none names Claude.
#[test]
fn kimi_and_zcode_summaries_never_name_claude() {
    let events = [
        json!({"hook_event_name": "SessionStart", "source": "resume", "cwd": "/w/app"}),
        json!({"hook_event_name": "UserPromptSubmit", "cwd": "/w/app"}),
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "refactor the parser", "cwd": "/w/app"}),
        json!({"hook_event_name": "PreToolUse", "tool_name": "Shell", "tool_input": {"command": "cargo test"}, "cwd": "/w/app"}),
        json!({"hook_event_name": "PostToolUse", "tool_name": "Shell", "tool_response": "ok", "cwd": "/w/app"}),
        json!({"hook_event_name": "Stop", "cwd": "/w/app"}),
        json!({"hook_event_name": "StopFailure", "cwd": "/w/app"}),
    ];
    for agent in ["kimi", "zcode"] {
        for payload in &events {
            let m = meta(agent, payload);
            let summary = m["summary"].as_str().unwrap_or("");
            assert!(!summary.contains("Claude"), "{} {}: {}", agent, payload["hook_event_name"], summary);
            assert!(summary.is_empty() || m["claudeHook"].is_string());
        }
    }
    assert_eq!(meta("kimi", &events[0])["summary"], "Resumed Kimi CLI session in app.");
    assert_eq!(meta("kimi", &events[0])["source"], "resume");
    assert_eq!(meta("kimi", &events[2])["prompt"], "refactor the parser");
    let tool = meta("kimi", &events[3]);
    assert_eq!(tool["toolPreview"], "cargo test");
    assert_eq!(tool["summary"], "Running Shell: cargo test");
}

// Kimi sends the `source` of a session start; a ZCode start (`startup`) and a Kimi resume are both a session that exists, idle,
// and the compaction restart is not a new session.
#[test]
fn session_starts_by_source() {
    for agent in ["kimi", "zcode"] {
        let p = profile(agent).unwrap();
        for source in ["startup", "resume", "clear"] {
            assert_eq!(classify(p, &json!({"hook_event_name": "SessionStart", "source": source})), Plan::SessionStart, "{} {}", agent, source);
        }
    }
}
