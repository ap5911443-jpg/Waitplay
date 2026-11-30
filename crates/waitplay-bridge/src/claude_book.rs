// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! What the bridge remembers about Claude Code sessions between two hook events, and the rules for events that arrive out of order or
//! twice. Port of the pending-context bookkeeping of Open Island's `BridgeServer` (`claudeTranscriptCursors`, `pendingAgentDescriptions`,
//! `cleanUpStaleSubagents`, `dropPendingClaudeContexts`) plus two guards for the way Vibe Play's hooks talk to the bridge: every hook is
//! its own short process, so two of them can reach the bridge in the wrong order or be run twice.
//!
//! * A hook says when it was started (`hookAt`). An event that was started before the turn was last ended (Stop, StopFailure,
//!   SessionEnd) is late: it must not wake the finished session up again.
//! * A hook may name the call it is about (`dedupe`, the tool-use id): the same call announced twice within a few seconds is one event.
//! * A subagent's stop does not start a task by itself (`passive`).

use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};
use waitplay_core::claude::ClaudeMeta;
use waitplay_core::claude_transcript::Cursor;
use waitplay_core::{AgentEvent, AgentStatus};

/// The same event, for the same call, within this long, is a duplicate.
const DUPLICATE_MS: i64 = 3_000;
const MAX_SEEN: usize = 64;
/// Per-session maps are cleared when they grow past this (sessions are capped far below it; this only stops a leak from forged ids).
const MAX_ENTRIES: usize = 512;

/// What to do with an event for a Claude Code session.
#[derive(Debug, PartialEq, Eq)]
pub enum Gate {
    /// Apply it.
    Go,
    /// Learn from it (metadata) but do not move the status.
    MetaOnly,
    /// Drop it: a duplicate, or late.
    Skip,
}

#[derive(Default)]
struct Inner {
    cursors: HashMap<String, Cursor>,
    seen: VecDeque<(String, i64)>,
    last_end: HashMap<String, i64>,
    /// The description of the `Agent` tool call a session just made: the next SubagentStart is that agent.
    agent_hints: HashMap<String, String>,
}

#[derive(Default)]
pub struct ClaudeBook {
    inner: Mutex<Inner>,
}

fn hook_at(data: &Map<String, Value>) -> i64 {
    data.get("hookAt").and_then(Value::as_i64).unwrap_or(0)
}

impl ClaudeBook {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Decides what to do with an event before it reaches the state machine. `status` is the session's status now, `now` the wall clock.
    pub fn gate(&self, session: &str, event: AgentEvent, data: &Map<String, Value>, status: AgentStatus, now: i64) -> Gate {
        let mut g = self.lock();
        if let Some(key) = data.get("dedupe").and_then(Value::as_str).filter(|k| !k.is_empty()) {
            while g.seen.front().is_some_and(|(_, at)| now - at > DUPLICATE_MS) {
                g.seen.pop_front();
            }
            let k = format!("{}|{}", session, key);
            if g.seen.iter().any(|(seen, _)| *seen == k) {
                return Gate::Skip;
            }
            g.seen.push_back((k, now));
            if g.seen.len() > MAX_SEEN {
                g.seen.pop_front();
            }
        }
        let at = hook_at(data);
        match event {
            AgentEvent::TaskCompleted | AgentEvent::TaskFailed | AgentEvent::SessionEnded if at > 0 => {
                if g.last_end.len() > MAX_ENTRIES {
                    g.last_end.clear();
                }
                let slot = g.last_end.entry(session.to_string()).or_insert(0);
                *slot = (*slot).max(at);
            }
            AgentEvent::TaskRunning if at > 0 && g.last_end.get(session).is_some_and(|end| at < *end) => return Gate::Skip,
            _ => {}
        }
        let busy = matches!(status, AgentStatus::Working | AgentStatus::GameActive | AgentStatus::WaitingForInput);
        if event == AgentEvent::TaskRunning && data.get("passive").and_then(Value::as_bool) == Some(true) && !busy {
            return Gate::MetaOnly;
        }
        Gate::Go
    }

    /// Folds an event into the session's record and keeps the subagent list honest: a subagent that the transcript says has ended goes,
    /// like one that never reported its stop. `data` is changed: the `Agent` tool's description is given to the subagent that follows it.
    pub fn absorb(&self, session: &str, event: AgentEvent, data: &mut Map<String, Value>, meta: &mut ClaudeMeta, now: i64) {
        let hook = data.get("claudeHook").and_then(Value::as_str).unwrap_or("").to_string();
        let mut g = self.lock();
        if g.agent_hints.len() > MAX_ENTRIES {
            g.agent_hints.clear();
        }
        if let Some(hint) = data.get("subagentHint").and_then(Value::as_str).filter(|h| !h.is_empty()) {
            g.agent_hints.insert(session.to_string(), hint.chars().take(120).collect());
        }
        if let Some(sub) = data.get_mut("subagent").and_then(Value::as_object_mut) {
            if sub.get("action").and_then(Value::as_str) == Some("start") && sub.get("description").and_then(Value::as_str).unwrap_or("").is_empty() {
                if let Some(hint) = g.agent_hints.remove(session) {
                    sub.insert("description".into(), Value::String(hint));
                }
            }
        }
        meta.absorb(event, data, now);
        let started = data.get("subagent").and_then(|s| s.get("action")).and_then(Value::as_str) == Some("start");
        if matches!(hook.as_str(), "Stop" | "StopFailure" | "SessionEnd") {
            // the turn is over: nothing of it is still pending
            g.cursors.remove(session);
            g.agent_hints.remove(session);
            return;
        }
        let Some(path) = meta.transcript.clone().filter(|p| !p.is_empty()) else { return };
        if started {
            // only what is written from now on can say this subagent ended
            if g.cursors.len() > MAX_ENTRIES {
                g.cursors.clear();
            }
            g.cursors.entry(session.to_string()).or_insert_with(|| Cursor::at_end(&path));
        }
        if meta.subagents.is_empty() {
            g.cursors.remove(session);
        } else if let Some(cursor) = g.cursors.get_mut(session) {
            let finished: Vec<String> = cursor.poll(&path).into_iter().filter_map(|n| n.task_id).collect();
            if !finished.is_empty() {
                meta.finish_subagents(&finished);
                if meta.subagents.is_empty() {
                    g.cursors.remove(session);
                }
            }
        }
    }

    /// The session is gone: forget everything about it.
    pub fn forget(&self, session: &str) {
        let mut g = self.lock();
        g.cursors.remove(session);
        g.last_end.remove(session);
        g.agent_hints.remove(session);
        g.seen.retain(|(k, _)| !k.starts_with(&format!("{}|", session)));
    }

    pub fn clear(&self) {
        *self.lock() = Inner::default();
    }

    /// (cursors, last ends, hints, seen keys): what is held, for tests of the cleanup.
    #[cfg(test)]
    fn held(&self) -> (usize, usize, usize, usize) {
        let g = self.lock();
        (g.cursors.len(), g.last_end.len(), g.agent_hints.len(), g.seen.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn m(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn the_same_call_twice_in_a_moment_is_one_event_but_a_later_one_is_new() {
        let b = ClaudeBook::default();
        let d = m(json!({"dedupe": "PreToolUse|toolu_1"}));
        assert_eq!(b.gate("s", AgentEvent::TaskRunning, &d, AgentStatus::Working, 1_000), Gate::Go);
        assert_eq!(b.gate("s", AgentEvent::TaskRunning, &d, AgentStatus::Working, 1_500), Gate::Skip);
        assert_eq!(b.gate("other", AgentEvent::TaskRunning, &d, AgentStatus::Working, 1_600), Gate::Go, "another session is another event");
        assert_eq!(b.gate("s", AgentEvent::TaskRunning, &m(json!({"dedupe": "PostToolUse|toolu_1"})), AgentStatus::Working, 1_700), Gate::Go);
        assert_eq!(b.gate("s", AgentEvent::TaskRunning, &d, AgentStatus::Working, 1_000 + DUPLICATE_MS + 1), Gate::Go, "the key expires");
        assert_eq!(b.gate("s", AgentEvent::TaskRunning, &m(json!({})), AgentStatus::Working, 1_800), Gate::Go, "no key, no dedupe");
    }

    #[test]
    fn an_event_started_before_the_turn_ended_cannot_wake_it_up() {
        let b = ClaudeBook::default();
        let at = |t: i64| m(json!({"hookAt": t}));
        assert_eq!(b.gate("s", AgentEvent::TaskRunning, &at(100), AgentStatus::Working, 200), Gate::Go);
        assert_eq!(b.gate("s", AgentEvent::TaskCompleted, &at(300), AgentStatus::Working, 310), Gate::Go);
        assert_eq!(b.gate("s", AgentEvent::TaskRunning, &at(250), AgentStatus::Completed, 320), Gate::Skip, "started before the Stop");
        assert_eq!(b.gate("s", AgentEvent::TaskRunning, &at(400), AgentStatus::Completed, 420), Gate::Go, "a later one is real (a background task woke Claude)");
        assert_eq!(b.gate("s", AgentEvent::TaskStarted, &at(100), AgentStatus::Completed, 430), Gate::Go, "only tool-running events are held back");
        assert_eq!(b.gate("s", AgentEvent::TaskRunning, &m(json!({})), AgentStatus::Completed, 440), Gate::Go, "an event that does not say when it started is trusted");
        // a late Stop does not move the end backwards
        b.gate("s", AgentEvent::TaskCompleted, &at(200), AgentStatus::Working, 450);
        assert_eq!(b.gate("s", AgentEvent::TaskRunning, &at(280), AgentStatus::Completed, 460), Gate::Skip);
    }

    #[test]
    fn a_subagents_stop_alone_does_not_start_a_task() {
        let b = ClaudeBook::default();
        let d = m(json!({"passive": true}));
        for s in [AgentStatus::Idle, AgentStatus::Completed, AgentStatus::Failed] {
            assert_eq!(b.gate("s", AgentEvent::TaskRunning, &d, s, 1), Gate::MetaOnly, "{:?}", s);
        }
        for s in [AgentStatus::Working, AgentStatus::GameActive, AgentStatus::WaitingForInput] {
            assert_eq!(b.gate("s", AgentEvent::TaskRunning, &d, s, 1), Gate::Go, "{:?}", s);
        }
        assert_eq!(b.gate("s", AgentEvent::TaskCompleted, &d, AgentStatus::Completed, 1), Gate::Go);
    }

    #[test]
    fn the_agent_tools_description_names_the_subagent_that_follows() {
        let b = ClaudeBook::default();
        let mut meta = ClaudeMeta::default();
        let mut pre = m(json!({"claudeHook": "PreToolUse", "tool": "Agent", "subagentHint": "Survey the auth module"}));
        b.absorb("s", AgentEvent::TaskRunning, &mut pre, &mut meta, 1_000);
        let mut start = m(json!({"claudeHook": "SubagentStart", "subagent": {"action": "start", "id": "a1", "type": "Explore"}}));
        b.absorb("s", AgentEvent::TaskRunning, &mut start, &mut meta, 1_100);
        assert_eq!(meta.subagents[0].description.as_deref(), Some("Survey the auth module"));
        let mut second = m(json!({"claudeHook": "SubagentStart", "subagent": {"action": "start", "id": "a2"}}));
        b.absorb("s", AgentEvent::TaskRunning, &mut second, &mut meta, 1_200);
        assert_eq!(meta.subagents[1].description, None, "a hint is used once");
    }

    #[test]
    fn a_subagent_the_transcript_says_has_ended_is_removed_and_a_turns_end_drops_everything() {
        let dir = std::env::temp_dir().join(format!("wp-claude-book-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let t = dir.join("t.jsonl");
        std::fs::write(&t, "{\"type\":\"user\"}\n").unwrap();
        let path = t.to_string_lossy().into_owned();
        let b = ClaudeBook::default();
        let mut meta = ClaudeMeta::default();
        for id in ["agent-1", "agent-2"] {
            let mut d = m(json!({"claudeHook": "SubagentStart", "transcript": path, "subagent": {"action": "start", "id": id}}));
            b.absorb("s", AgentEvent::TaskRunning, &mut d, &mut meta, 10);
        }
        assert_eq!(meta.subagents.len(), 2);
        assert_eq!(b.held().0, 1);
        let note = |id: &str| format!("{{\"type\":\"queue-operation\",\"content\":\"<task-notification><task-id>{}</task-id><status>completed</status></task-notification>\"}}\n", id);
        std::fs::OpenOptions::new().append(true).open(&t).unwrap().write_all(note("agent-1").as_bytes()).unwrap();
        let mut next = m(json!({"claudeHook": "PreToolUse", "transcript": path}));
        b.absorb("s", AgentEvent::TaskRunning, &mut next, &mut meta, 20);
        assert_eq!(meta.subagents.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["agent-2"]);
        std::fs::OpenOptions::new().append(true).open(&t).unwrap().write_all(note("agent-2").as_bytes()).unwrap();
        b.absorb("s", AgentEvent::TaskRunning, &mut next.clone(), &mut meta, 30);
        assert!(meta.subagents.is_empty());
        assert_eq!(b.held().0, 0, "no subagent, no cursor");
        // a turn that ends drops what is pending
        let mut d = m(json!({"claudeHook": "SubagentStart", "transcript": path, "subagent": {"action": "start", "id": "agent-3"}}));
        b.absorb("s", AgentEvent::TaskRunning, &mut d, &mut meta, 40);
        b.absorb("s", AgentEvent::TaskRunning, &mut m(json!({"subagentHint": "x"})), &mut meta, 41);
        b.gate("s", AgentEvent::TaskCompleted, &m(json!({"hookAt": 5, "dedupe": "k"})), AgentStatus::Working, 42);
        b.absorb("s", AgentEvent::TaskCompleted, &mut m(json!({"claudeHook": "Stop"})), &mut meta, 43);
        assert!(meta.subagents.is_empty());
        assert_eq!((b.held().0, b.held().2), (0, 0));
        b.forget("s");
        assert_eq!(b.held(), (0, 0, 0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
