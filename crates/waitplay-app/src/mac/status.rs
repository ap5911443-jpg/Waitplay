//! What the menu bar, the widget and the settings window say about the agents: derived from the bridge's `GET /sessions` body plus
//! three flags. Pure, so every rule is unit tested.

use crate::island::Act;
use serde_json::Value;

/// A working session counts only while it is this fresh (hooks and watchers repeat events well inside it).
const FRESH_WORKING_MS: i64 = 15_000;
/// A session that waits for the user stays waiting until the next event: far longer.
const FRESH_WAITING_MS: i64 = 30 * 60_000;
/// A finished or failed session stays in the island's list this long.
const FRESH_DONE_MS: i64 = 90_000;
/// Rows the island's list can hold.
const MAX_ROWS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Idle,
    Working,
    Waiting,
}

impl Activity {
    pub fn as_str(self) -> &'static str {
        match self {
            Activity::Idle => "idle",
            Activity::Working => "working",
            Activity::Waiting => "waiting",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRow {
    /// `claude-code`, `opencode`, ...
    pub id: String,
    pub name: String,
    pub activity: Activity,
    /// Terminal label reported by the hook, when there is one.
    pub terminal: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SessionsView {
    /// One row per agent that has a session on the bridge (the strongest activity of its sessions).
    pub agents: Vec<AgentRow>,
    /// Sessions (terminals / conversations) that are working right now, and working or waiting for the user.
    pub working_sessions: usize,
    pub active_sessions: usize,
    /// When the longest-running working session started its current task (ms since the epoch), straight from the bridge's
    /// `currentTaskStartedAt`; `None` when nothing is working or the bridge did not say.
    pub working_since: Option<i64>,
    /// Every live session, one row each: working and waiting first, then those that just finished or failed.
    pub sessions: Vec<SessionRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub id: String,
    pub agent_id: String,
    pub name: String,
    pub act: Act,
    /// Working or waiting: when the current task started. Finished: nothing.
    pub since: Option<i64>,
    /// Finished: how long the last task took.
    pub duration_ms: Option<i64>,
    pub terminal: String,
    /// What a waiting agent asked ("Claude needs your permission to use Bash"), shortened; empty otherwise.
    pub prompt: String,
    /// Time of the last event: orders the rows and says "last activity" in the detail.
    pub at: i64,
    /// The agent's working directory (local only, for jumping back to its window) and the folder's name, which is what the widget shows.
    pub cwd: String,
    pub project: String,
    pub pid: u32,
    pub tty: String,
    /// Terminal identifiers the hook reported (see `waitplay_core::term_env`), already cleaned: what the jump needs for the exact pane.
    pub term_env: std::collections::BTreeMap<String, String>,
    /// What a working agent is doing right now ("Bash", "Edit"), empty when unknown or not working.
    pub tool: String,
    /// The session is listed only because it is open (found by looking at the running processes, or restored): it has no task to show.
    pub found: bool,
}

/// The last folder of a path, either separator; empty for an empty path.
pub fn project_name(cwd: &str) -> String {
    cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").chars().take(40).collect()
}

impl SessionsView {
    pub fn working(&self) -> Vec<&AgentRow> {
        self.agents.iter().filter(|a| a.activity == Activity::Working).collect()
    }
    pub fn waiting(&self) -> Vec<&AgentRow> {
        self.agents.iter().filter(|a| a.activity == Activity::Waiting).collect()
    }
    pub fn activity_of(&self, id: &str) -> Activity {
        self.agents.iter().find(|a| a.id == id).map_or(Activity::Idle, |a| a.activity)
    }
}

pub fn agent_name(id: &str) -> String {
    match id {
        "claude-code" => "Claude Code",
        "opencode" => "OpenCode",
        "codex" => "Codex",
        "omp" => "OMP",
        "cline" => "Cline",
        "cursor" => "Cursor",
        "antigravity" => "Antigravity",
        "gemini" => "Gemini CLI",
        "qwen" => "Qwen Code",
        "kimi" => "Kimi CLI",
        "grok" => "Grok Build",
        "hermes" => "Hermes Agent",
        "factory" => "Factory",
        "codebuddy" => "CodeBuddy",
        "zcode" => "ZCode",
        "pi" => "Pi",
        other => other,
    }
    .to_string()
}

/// One request waiting for the user's answer (see the bridge's `permissions`). A question has its text and the options to pick from;
/// a plain permission has neither.
#[derive(Clone, Debug, PartialEq)]
pub struct PermRequest {
    pub id: String,
    pub agent: String,
    pub tool: String,
    pub summary: String,
    pub question: String,
    pub options: Vec<String>,
}

/// The pending requests of `GET /permissions`; empty when the body is anything else.
pub fn parse_permissions(json: &str) -> Vec<PermRequest> {
    let Ok(root) = serde_json::from_str::<Value>(json) else { return Vec::new() };
    let text = |v: &Value, k: &str, max: usize| v.get(k).and_then(Value::as_str).unwrap_or("").chars().take(max).collect::<String>();
    root.get("permissions")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|p| {
                    let id = text(p, "id", 80);
                    (!id.is_empty()).then(|| {
                        // options only count on a request of kind "question": the page shows a button for each, so keep them few and short
                        let options: Vec<String> = if text(p, "kind", 20) == "question" {
                            p.get("options").and_then(Value::as_array).map(|o| o.iter().filter_map(Value::as_str).map(|s| s.chars().take(80).collect::<String>()).filter(|s| !s.trim().is_empty()).take(6).collect()).unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        let question = if options.is_empty() { String::new() } else { text(p, "question", 300) };
                        PermRequest { id, agent: agent_name(&text(p, "agent", 40)), tool: text(p, "tool", 40), summary: text(p, "summary", 300), question, options }
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `None` when the body is not a session list.
pub fn parse_sessions(json: &str, now_ms: i64) -> Option<SessionsView> {
    let root: Value = serde_json::from_str(json).ok()?;
    let sessions = root.get("sessions")?.as_array()?;
    let mut agents: Vec<AgentRow> = Vec::new();
    let (mut working_sessions, mut active_sessions) = (0usize, 0usize);
    let mut working_since: Option<i64> = None;
    let mut rows: Vec<SessionRow> = Vec::new();
    for s in sessions.iter().filter_map(Value::as_object) {
        let id = s.get("agent").and_then(Value::as_str).unwrap_or("").to_string();
        if id.is_empty() {
            continue;
        }
        let status = s.get("status").and_then(Value::as_str).unwrap_or("");
        let at = s.get("lastEventAt").and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).unwrap_or(0);
        let age = now_ms - at;
        let activity = match status {
            "WORKING" | "GAME_ACTIVE" if age <= FRESH_WORKING_MS => Activity::Working,
            "WAITING_FOR_INPUT" if age <= FRESH_WAITING_MS => Activity::Waiting,
            _ => Activity::Idle,
        };
        let num = |k: &str| s.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).filter(|t| *t > 0);
        // an open agent that is not doing anything: listed as an idle row, never counted as working or waiting
        let listed = s.get("discovered").and_then(Value::as_bool).unwrap_or(false);
        let never_active = num("totalTasksCompleted").is_none() && num("currentTaskStartedAt").is_none() && num("lastTaskDurationMs").is_none();
        let row_act = match status {
            "WORKING" | "GAME_ACTIVE" if age <= FRESH_WORKING_MS => Some(Act::Working),
            "WAITING_FOR_INPUT" if age <= FRESH_WAITING_MS => Some(Act::Waiting),
            "COMPLETED" if age <= FRESH_DONE_MS => Some(Act::Done),
            "FAILED" if age <= FRESH_DONE_MS => Some(Act::Failed),
            _ if listed && matches!(status, "IDLE" | "COMPLETED" | "FAILED") => Some(Act::Idle),
            _ => None,
        };
        if let Some(act) = row_act {
            let sid = s.get("sessionId").and_then(Value::as_str).unwrap_or("");
            let shown = s.get("agentDisplayName").and_then(Value::as_str).filter(|n| !n.is_empty() && n.len() <= 40).map(str::to_string).unwrap_or_else(|| agent_name(&id));
            rows.push(SessionRow {
                id: if sid.is_empty() { id.clone() } else { sid.to_string() },
                agent_id: id.clone(),
                name: shown,
                act,
                since: if act.active() { num("currentTaskStartedAt").filter(|t| *t <= now_ms) } else { None },
                duration_ms: if act.active() || act == Act::Idle { None } else { num("lastTaskDurationMs") },
                terminal: s.get("terminal").and_then(Value::as_str).unwrap_or("").to_string(),
                prompt: if act == Act::Waiting { s.get("waitingForInputPrompt").and_then(Value::as_str).unwrap_or("").chars().take(120).collect() } else { String::new() },
                at: if act == Act::Idle && never_active { 0 } else { at },
                cwd: s.get("cwd").and_then(Value::as_str).unwrap_or("").chars().take(400).collect(),
                project: project_name(s.get("cwd").and_then(Value::as_str).unwrap_or("")),
                pid: s.get("pid").and_then(Value::as_u64).unwrap_or(0).min(u32::MAX as u64) as u32,
                tty: s.get("tty").and_then(Value::as_str).unwrap_or("").chars().take(40).collect(),
                term_env: s.get("termEnv").and_then(Value::as_object).map(waitplay_core::term_env::sanitize).unwrap_or_default(),
                tool: if act == Act::Working { s.get("tool").and_then(Value::as_str).unwrap_or("").chars().take(30).collect() } else { String::new() },
                found: listed,
            });
        }
        let terminal = s.get("terminal").and_then(Value::as_str).unwrap_or("").to_string();
        if activity == Activity::Working {
            working_sessions += 1;
            let began = s.get("currentTaskStartedAt").and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).filter(|t| *t > 0 && *t <= now_ms);
            working_since = match (working_since, began) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        if activity != Activity::Idle {
            active_sessions += 1;
        }
        match agents.iter_mut().find(|a| a.id == id) {
            Some(row) => {
                // working beats waiting beats idle
                if rank(activity) > rank(row.activity) {
                    row.activity = activity;
                }
                if row.terminal.is_empty() {
                    row.terminal = terminal;
                }
            }
            None => agents.push(AgentRow { name: agent_name(&id), id, activity, terminal }),
        }
    }
    agents.sort_by(|a, b| a.name.cmp(&b.name));
    rows.sort_by(|a, b| (!a.act.active()).cmp(&!b.act.active()).then((a.act == Act::Idle).cmp(&(b.act == Act::Idle))).then(b.at.cmp(&a.at)).then(a.id.cmp(&b.id)));
    rows.truncate(MAX_ROWS);
    Some(SessionsView { agents, working_sessions, active_sessions, working_since, sessions: rows })
}

fn rank(a: Activity) -> u8 {
    match a {
        Activity::Idle => 0,
        Activity::Waiting => 1,
        Activity::Working => 2,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Working,
    Entertainment,
    Paused,
    Error,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Idle => "idle",
            Status::Working => "working",
            Status::Entertainment => "entertainment",
            Status::Paused => "paused",
            Status::Error => "error",
        }
    }
}

/// Paused beats everything (the user turned automation off); a dead bridge is an error; an open entertainment window beats
/// "working"; then working/waiting; else idle.
pub fn overall(enabled: bool, bridge_ok: bool, view: &SessionsView, entertainment_open: bool) -> Status {
    if !enabled {
        Status::Paused
    } else if !bridge_ok {
        Status::Error
    } else if entertainment_open {
        Status::Entertainment
    } else if view.agents.iter().any(|a| a.activity != Activity::Idle) {
        Status::Working
    } else {
        Status::Idle
    }
}

fn join_names(rows: &[&AgentRow]) -> String {
    match rows {
        [] => String::new(),
        [a] => a.name.clone(),
        [a, b] => format!("{} and {}", a.name, b.name),
        [a, rest @ ..] => format!("{} and {} more", a.name, rest.len()),
    }
}

/// (title, subtitle) for the widget and the menu.
pub fn describe(status: Status, view: &SessionsView, platform_label: &str) -> (String, String) {
    let working = view.working();
    let waiting = view.waiting();
    match status {
        Status::Paused => ("Paused".into(), "Automation is off".into()),
        Status::Error => ("Needs attention".into(), "Local bridge is not running".into()),
        Status::Idle => ("Idle".into(), "Waiting for an agent".into()),
        Status::Working | Status::Entertainment => {
            let (title, detail) = if view.working_sessions >= 2 {
                (format!("{} agents working", view.working_sessions), join_names(&working))
            } else if !working.is_empty() {
                (format!("{} is working", join_names(&working)), join_names(&working))
            } else if !waiting.is_empty() {
                (format!("{} needs you", join_names(&waiting)), join_names(&waiting))
            } else {
                ("Entertainment open".to_string(), String::new())
            };
            let sub = if detail.is_empty() { platform_label.to_string() } else { format!("{} \u{b7} {}", detail, platform_label) };
            (title, sub)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_100_000;

    fn body(items: &[(&str, &str, i64)]) -> String {
        let list: Vec<String> =
            items.iter().map(|(agent, st, t)| format!(r#"{{"sessionId":"{}-session","agent":"{}","status":"{}","lastEventAt":{}}}"#, agent, agent, st, t)).collect();
        format!(r#"{{"sessions":[{}]}}"#, list.join(","))
    }

    #[test]
    fn strongest_activity_per_agent_and_stale_working_is_idle() {
        let v = parse_sessions(
            &body(&[("claude-code", "WORKING", NOW - 1000), ("claude-code", "WAITING_FOR_INPUT", NOW - 1000), ("opencode", "WORKING", NOW - 20_000)]),
            NOW,
        )
        .unwrap();
        assert_eq!(v.activity_of("claude-code"), Activity::Working);
        assert_eq!(v.activity_of("opencode"), Activity::Idle, "20 s of silence: the bridge watchdog is about to complete it");
        assert_eq!(v.agents.len(), 2);
    }

    #[test]
    fn running_time_starts_at_the_oldest_current_task_of_a_working_session() {
        let json = format!(
            r#"{{"sessions":[
                {{"sessionId":"a","agent":"claude-code","status":"WORKING","lastEventAt":{},"currentTaskStartedAt":{}}},
                {{"sessionId":"b","agent":"codex","status":"WORKING","lastEventAt":{},"currentTaskStartedAt":{}}},
                {{"sessionId":"c","agent":"omp","status":"WAITING_FOR_INPUT","lastEventAt":{},"currentTaskStartedAt":{}}},
                {{"sessionId":"d","agent":"cline","status":"WORKING","lastEventAt":{}}}]}}"#,
            NOW - 500,
            NOW - 90_000,
            NOW - 500,
            NOW - 30_000,
            NOW - 500,
            NOW - 600_000,
            NOW - 500
        );
        let v = parse_sessions(&json, NOW).unwrap();
        assert_eq!(v.working_since, Some(NOW - 90_000), "the waiting session and the one without a start do not count");
        assert_eq!(parse_sessions(&body(&[("codex", "WORKING", NOW - 500)]), NOW).unwrap().working_since, None);
        assert_eq!(parse_sessions(&body(&[("codex", "WAITING_FOR_INPUT", NOW - 500)]), NOW).unwrap().working_since, None);
    }

    #[test]
    fn waiting_outlasts_the_working_freshness() {
        let v = parse_sessions(&body(&[("codex", "WAITING_FOR_INPUT", NOW - 5 * 60_000)]), NOW).unwrap();
        assert_eq!(v.activity_of("codex"), Activity::Waiting);
    }

    #[test]
    fn garbage_is_not_a_session_list() {
        assert!(parse_sessions("nope", NOW).is_none());
        assert!(parse_sessions(r#"{"sessions":3}"#, NOW).is_none());
        assert_eq!(parse_sessions(r#"{"sessions":[]}"#, NOW).unwrap(), SessionsView::default());
    }

    #[test]
    fn overall_priorities() {
        let idle = SessionsView::default();
        let busy = parse_sessions(&body(&[("omp", "WORKING", NOW)]), NOW).unwrap();
        assert_eq!(overall(false, false, &busy, true), Status::Paused);
        assert_eq!(overall(true, false, &busy, true), Status::Error);
        assert_eq!(overall(true, true, &busy, true), Status::Entertainment);
        assert_eq!(overall(true, true, &busy, false), Status::Working);
        assert_eq!(overall(true, true, &idle, false), Status::Idle);
    }

    #[test]
    fn pending_permission_requests_are_read_with_the_agent_named() {
        let list = parse_permissions(r#"{"permissions":[{"id":"p1-1","sessionId":"s","agent":"claude-code","tool":"Bash","summary":"rm -rf build","createdAt":1},{"agent":"codex"}]}"#);
        assert_eq!(list, vec![PermRequest { id: "p1-1".into(), agent: "Claude Code".into(), tool: "Bash".into(), summary: "rm -rf build".into(), question: String::new(), options: Vec::new() }]);
        assert!(parse_permissions("nope").is_empty());
    }

    #[test]
    fn a_question_comes_with_its_options_and_only_a_question_does() {
        let list = parse_permissions(
            r#"{"permissions":[{"id":"q1","agent":"claude-code","tool":"AskUserQuestion","summary":"Which?","kind":"question","question":"Which database?","options":["Postgres","","SQLite",3]},{"id":"p2","agent":"claude-code","tool":"Bash","kind":"permission","options":["x"],"question":"nope"},{"id":"q3","kind":"question","question":"No options?","options":[]}]}"#,
        );
        assert_eq!((list[0].question.as_str(), list[0].options.as_slice()), ("Which database?", ["Postgres".to_string(), "SQLite".to_string()].as_slice()));
        assert!(list[1].options.is_empty() && list[1].question.is_empty(), "a permission shows Allow / Deny, whatever else the body says");
        assert!(list[2].options.is_empty() && list[2].question.is_empty(), "a question with no option is a plain request");
        let long = format!(r#"{{"permissions":[{{"id":"q","kind":"question","question":"q","options":["{}","a","b","c","d","e","f","g"]}}]}}"#, "x".repeat(200));
        let capped = parse_permissions(&long);
        assert_eq!((capped[0].options.len(), capped[0].options[0].chars().count()), (6, 80));
    }

    #[test]
    fn only_the_working_sessions_are_counted_among_many_open_ones() {
        // ten sessions known to the bridge: two are working, one is silent for a minute, four finished long ago, two are idle, one waits
        let mut items = vec![("claude-code", "WORKING", NOW - 500), ("codex", "WORKING", NOW - 2_000), ("cline", "WORKING", NOW - 60_000), ("opencode", "WAITING_FOR_INPUT", NOW - 1_000)];
        items.extend([("omp", "COMPLETED", NOW - 600_000); 4]);
        items.extend([("cursor", "IDLE", NOW - 3_600_000); 2]);
        let v = parse_sessions(&body(&items), NOW).unwrap();
        assert_eq!((v.working_sessions, v.active_sessions), (2, 3));
        assert_eq!(describe(Status::Working, &v, "X").0, "2 agents working");
    }

    #[test]
    fn descriptions_name_the_agents() {
        let one = parse_sessions(&body(&[("claude-code", "WORKING", NOW)]), NOW).unwrap();
        assert_eq!(describe(Status::Working, &one, "Instagram"), ("Claude Code is working".into(), "Claude Code \u{b7} Instagram".into()));
        let two = parse_sessions(&body(&[("claude-code", "WORKING", NOW), ("omp", "WORKING", NOW)]), NOW).unwrap();
        assert_eq!(describe(Status::Entertainment, &two, "X").0, "2 agents working");
        assert_eq!(two.working_sessions, 2);
        // two conversations of the same agent count as two
        let same = parse_sessions(&body(&[("claude-code", "WORKING", NOW), ("claude-code", "WORKING", NOW)]), NOW).unwrap();
        assert_eq!((same.working_sessions, same.active_sessions, same.agents.len()), (2, 2, 1));
        assert_eq!(describe(Status::Working, &same, "X").0, "2 agents working");
        let waiting = parse_sessions(&body(&[("codex", "WAITING_FOR_INPUT", NOW)]), NOW).unwrap();
        assert_eq!(describe(Status::Working, &waiting, "X").0, "Codex needs you");
        assert_eq!(describe(Status::Idle, &SessionsView::default(), "X").0, "Idle");
        assert_eq!(describe(Status::Entertainment, &SessionsView::default(), "YouTube"), ("Entertainment open".into(), "YouTube".into()));
    }

    #[test]
    fn every_live_session_is_a_row_with_its_own_state() {
        let json = format!(
            r#"{{"sessions":[
              {{"sessionId":"c1","agent":"claude-code","status":"WORKING","lastEventAt":{n},"currentTaskStartedAt":{s}}},
              {{"sessionId":"c2","agent":"claude-code","status":"WAITING_FOR_INPUT","lastEventAt":{n}}},
              {{"sessionId":"x1","agent":"cursor","status":"COMPLETED","lastEventAt":{d},"lastTaskDurationMs":42000,"agentDisplayName":"Cursor IDE"}},
              {{"sessionId":"x2","agent":"codex","status":"FAILED","lastEventAt":{n}}},
              {{"sessionId":"old","agent":"omp","status":"COMPLETED","lastEventAt":{o}}},
              {{"sessionId":"stale","agent":"omp","status":"WORKING","lastEventAt":{o}}}
            ]}}"#,
            n = NOW - 1_000,
            s = NOW - 65_000,
            d = NOW - 20_000,
            o = NOW - 600_000
        );
        let v = parse_sessions(&json, NOW).unwrap();
        let rows: Vec<(&str, Act)> = v.sessions.iter().map(|r| (r.id.as_str(), r.act)).collect();
        assert_eq!(rows, [("c1", Act::Working), ("c2", Act::Waiting), ("x2", Act::Failed), ("x1", Act::Done)], "active first, then the newest finished; old and stale ones are gone");
        assert_eq!(v.sessions[0].since, Some(NOW - 65_000));
        assert_eq!(v.sessions[3].duration_ms, Some(42_000));
        assert_eq!(v.sessions[3].name, "Cursor IDE");
        assert_eq!(v.sessions[1].name, "Claude Code");
        // two conversations of one agent stay two rows: one finishing never touches the other
        assert_eq!(v.sessions.iter().filter(|r| r.agent_id == "claude-code").count(), 2);
    }

    #[test]
    fn open_agents_are_idle_rows_and_never_count_as_working() {
        let json = format!(
            r#"{{"sessions":[
              {{"sessionId":"found-claude-code-10","agent":"claude-code","status":"IDLE","lastEventAt":{n},"discovered":true,"cwd":"C:\\work\\app","terminal":"Windows Terminal"}},
              {{"sessionId":"found-codex-11","agent":"codex","status":"IDLE","lastEventAt":{n},"discovered":true}},
              {{"sessionId":"restored","agent":"omp","status":"COMPLETED","lastEventAt":{o},"discovered":true,"totalTasksCompleted":2,"lastTaskDurationMs":50000,"cwd":"/w/api"}},
              {{"sessionId":"ended","agent":"omp","status":"IDLE","lastEventAt":{o}}},
              {{"sessionId":"busy","agent":"opencode","status":"WORKING","lastEventAt":{n},"discovered":true}},
              {{"sessionId":"just-done","agent":"cursor","status":"COMPLETED","lastEventAt":{n},"discovered":true,"totalTasksCompleted":1}}
            ]}}"#,
            n = NOW - 1_000,
            o = NOW - 3_600_000
        );
        let v = parse_sessions(&json, NOW).unwrap();
        let rows: Vec<(&str, Act)> = v.sessions.iter().map(|r| (r.id.as_str(), r.act)).collect();
        assert_eq!(
            rows,
            [("busy", Act::Working), ("just-done", Act::Done), ("restored", Act::Idle), ("found-claude-code-10", Act::Idle), ("found-codex-11", Act::Idle)],
            "working first, then finished, then idle rows (most recent activity first, never-active last); a session that ended is not listed"
        );
        assert_eq!(v.working_sessions, 1, "an open agent is not working");
        assert_eq!(v.active_sessions, 1, "nor active");
        let found = v.sessions.iter().find(|r| r.id == "found-claude-code-10").unwrap();
        assert!(found.found);
        assert_eq!(found.project, "app");
        assert_eq!(found.terminal, "Windows Terminal");
        assert_eq!(found.at, 0, "no activity yet: no 'last activity' to claim");
        assert_eq!(found.since, None);
        let restored = v.sessions.iter().find(|r| r.id == "restored").unwrap();
        assert_eq!(restored.at, NOW - 3_600_000, "a restored session keeps the time of its last activity");
        assert_eq!(restored.duration_ms, None);
        assert_eq!(overall(true, true, &SessionsView { agents: v.agents.iter().filter(|a| a.id != "opencode").cloned().collect(), ..SessionsView::default() }, false), Status::Idle);
    }
}
