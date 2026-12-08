// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! What the bridge knows, as the island model's sessions, and the island's whole state for the widget page. Shared by the Windows and
//! macOS apps: they feed in the bridge's `GET /sessions` and `GET /permissions` bodies and the page's messages, and get back the JSON the
//! page draws and the decisions to post to the bridge. Every rule of what is shown and when the island opens lives in
//! `waitplay_core::island_model` / `island_surface`; this file only translates between the bridge's data and those types.
//!
//! Pure (time is passed in, the process and the terminal are only asked through arguments), so the rules are unit tested.

use crate::island::{Act, FRESH_WAITING_MS, FRESH_WORKING_MS};
use crate::jump::Os;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use waitplay_core::client::Choice;
use waitplay_core::island_model::{
    self as model, GrantOffer, GridTracker, IslandSession, PermissionCard, Phase, QuestionCard, QuestionItem, QuestionOption, RowPresentation, Subagent, Task, TaskStatus, Tool,
};
use waitplay_core::island_geometry::ACTIVITY_WIDTH;
use waitplay_core::island_prefs::{Activity, Appearance, IslandPrefs, UsageDisplay};
use waitplay_core::island_surface::{Approval, Cmd, Coordinator, Facts, OpenReason, QuestionForm, Status, Surface, Transition};

/// A request answered here is not shown as waiting again for this long, even when a session list fetched before the bridge heard
/// of the answer still says so.
const ANSWERED_MS: i64 = 4_000;
/// Rows the opened island lists (the list scrolls beyond what fits).
const MAX_ROWS: usize = 30;
/// Announcement keys remembered (a finished task's card is announced once).
const MAX_ANNOUNCED: usize = 64;

// ───────────────────────────────────────────────────────────────── reading the bridge

fn text(v: &Value, k: &str, max: usize) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").chars().take(max).collect()
}

fn opt_text(v: &Value, k: &str, max: usize) -> Option<String> {
    let t = text(v, k, max);
    (!t.trim().is_empty()).then_some(t)
}

fn num(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
}

/// The last folder of a path, either separator.
fn project_name(cwd: &str) -> String {
    cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").chars().take(40).collect()
}

/// One request waiting for the user's answer (`GET /permissions`): already shaped as the card it becomes.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub id: String,
    pub session_id: String,
    /// Vibe Play's agent id (`claude-code`).
    pub agent: String,
    pub tool: String,
    pub summary: String,
    /// Set for a question; a plain permission has none.
    pub question: Option<QuestionCard>,
    /// The agent's own "always allow" proposals (a plain permission only).
    pub suggestions: Vec<String>,
    /// What the agent can do beyond allow and deny (`always`, `bypass`) and a picture of the call, as the hook sent them.
    pub grants: Vec<GrantOffer>,
    pub preview: Option<Value>,
}

/// The questions of a request body: every question needs a text and at least one option. A request with a question that does not fit
/// has none (it is a plain permission). Each question also offers "Other" (free text), like Claude Code's own.
fn question_items(p: &Value) -> Vec<QuestionItem> {
    let Some(list) = p.get("questions").and_then(Value::as_array) else { return Vec::new() };
    let mut out = Vec::new();
    for q in list.iter().take(4) {
        let mut options: Vec<QuestionOption> = q
            .get("options")
            .and_then(Value::as_array)
            .map(|o| o.iter().map(|o| QuestionOption { label: text(o, "label", 80), description: text(o, "description", 160), allows_freeform: false }).filter(|o| !o.label.trim().is_empty()).take(6).collect())
            .unwrap_or_default();
        let question = text(q, "question", 300);
        if options.is_empty() || question.trim().is_empty() {
            return Vec::new();
        }
        add_other(&mut options);
        out.push(QuestionItem { question, header: text(q, "header", 40), options, multi_select: q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false) });
    }
    out
}

fn add_other(options: &mut Vec<QuestionOption>) {
    if !options.iter().any(|o| o.label.eq_ignore_ascii_case("other")) {
        options.push(QuestionOption { label: "Other".into(), description: String::new(), allows_freeform: true });
    }
}

fn pending_from(p: &Value) -> Option<Pending> {
    let id = text(p, "id", 80);
    if id.is_empty() {
        return None;
    }
    let agent = text(p, "agent", 40);
    let is_question = text(p, "kind", 20) == "question";
    let mut questions = if is_question { question_items(p) } else { Vec::new() };
    let options: Vec<String> = if is_question {
        p.get("options").and_then(Value::as_array).map(|o| o.iter().filter_map(Value::as_str).map(|s| s.chars().take(80).collect::<String>()).filter(|s| !s.trim().is_empty()).take(6).collect()).unwrap_or_default()
    } else {
        Vec::new()
    };
    if questions.is_empty() && !options.is_empty() {
        // an older bridge: the one question and its options
        let mut opts: Vec<QuestionOption> = options.iter().map(|o| QuestionOption { label: o.clone(), ..Default::default() }).collect();
        add_other(&mut opts);
        questions = vec![QuestionItem { question: text(p, "question", 300), header: "Answer needed".into(), options: opts, multi_select: false }];
    }
    let question = (!questions.is_empty()).then(|| {
        let who = match Tool::from_agent(&agent) {
            Tool::ClaudeCode => "Claude",
            other => other.display_name(),
        };
        let title = if questions.len() == 1 { questions[0].question.clone() } else { format!("{} has {} questions for you.", who, questions.len()) };
        QuestionCard { id: id.clone(), title, options: Vec::new(), questions }
    });
    let suggestions: Vec<String> = if question.is_some() {
        Vec::new()
    } else {
        p.get("suggestions").and_then(Value::as_array).map(|s| s.iter().filter_map(Value::as_str).map(|s| s.chars().take(120).collect::<String>()).filter(|s| !s.trim().is_empty()).take(4).collect()).unwrap_or_default()
    };
    let grants: Vec<GrantOffer> = if question.is_some() {
        Vec::new()
    } else {
        p.get("grants")
            .and_then(Value::as_array)
            .map(|l| l.iter().filter_map(|g| Some(GrantOffer { id: opt_text(g, "id", 16)?, label: text(g, "label", 160), suggestion: g.get("suggestion").and_then(Value::as_u64).map(|n| n as usize) })).filter(|g| g.id == "always" || g.id == "bypass").take(2).collect())
            .unwrap_or_default()
    };
    let preview = if question.is_some() { None } else { p.get("preview").filter(|v| v.get("kind").is_some_and(Value::is_string)).cloned() };
    Some(Pending { id, session_id: text(p, "sessionId", 128), agent, tool: text(p, "tool", 40), summary: text(p, "summary", 300), question, suggestions, grants, preview })
}

/// The pending requests of `GET /permissions`; empty when the body is anything else.
pub fn parse_pending(body: &str) -> Vec<Pending> {
    let Ok(root) = serde_json::from_str::<Value>(body) else { return Vec::new() };
    root.get("permissions").and_then(Value::as_array).map(|l| l.iter().filter_map(pending_from).collect()).unwrap_or_default()
}

impl Pending {
    fn permission_card(&self) -> PermissionCard {
        let plan = self.tool == "ExitPlanMode";
        PermissionCard {
            id: self.id.clone(),
            summary: self.summary.clone(),
            affected_path: String::new(),
            tool_name: (!self.tool.is_empty()).then(|| self.tool.clone()),
            suggestions: self.suggestions.clone(),
            grants: self.grants.clone(),
            preview: self.preview.clone(),
            primary_title: if plan { "Approve plan" } else { "Allow" }.into(),
            secondary_title: if plan { "Keep planning" } else { "Deny" }.into(),
        }
    }
}

/// What a session's row can still do beyond what the model shows: jump to its window, type into its terminal.
#[derive(Clone, Debug, PartialEq)]
pub struct Handle {
    pub agent: String,
    pub pid: u32,
    pub cwd: String,
    pub tty: String,
    pub term_env: BTreeMap<String, String>,
    pub can_reply: bool,
    /// The session's resolved jump target (the bridge's `jumpTarget`), for `jump_service::jump`.
    pub jump_target: Option<waitplay_core::session_state::JumpTarget>,
}

/// The sessions of one look at the bridge.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub sessions: Vec<IslandSession>,
    pub handles: HashMap<String, Handle>,
    /// Sessions whose status is COMPLETED or FAILED right now (not merely quiet for a while): a task that ended.
    pub finished: HashSet<String>,
}

fn act_of(phase: Phase, failed: bool) -> Act {
    match phase {
        Phase::Running => Act::Working,
        Phase::WaitingForApproval | Phase::WaitingForAnswer => Act::Waiting,
        Phase::Completed if failed => Act::Failed,
        Phase::Completed => Act::Done,
    }
}

fn jump_text(s: &Value, k: &str) -> Option<String> {
    s.get("jumpTarget").and_then(|j| opt_text(j, k, 400))
}

/// One bridge session as the island model's. `pending` is the request waiting for this session, if any; `answered` is true while an
/// answer just given here is on its way to the bridge.
fn session_from(s: &Value, pending: Option<&Pending>, answered: bool, now: i64, os: Os) -> Option<(IslandSession, Handle, bool)> {
    let agent = text(s, "agent", 40);
    if agent.is_empty() {
        return None;
    }
    let status = text(s, "status", 24);
    let at = num(s, "lastEventAt").unwrap_or(0);
    let age = now - at;
    let discovered = s.get("discovered").and_then(Value::as_bool).unwrap_or(false);
    let sid = text(s, "sessionId", 128);
    let id = if sid.is_empty() { agent.clone() } else { sid };
    let tool = Tool::from_agent(&agent);
    let claude = s.get("claude").filter(|c| c.is_object());
    let c = |k: &str, max: usize| claude.and_then(|c| opt_text(c, k, max));
    let prompt = opt_text(s, "waitingForInputPrompt", 300);

    let mut failed = false;
    let mut phase = match status.as_str() {
        "WORKING" | "GAME_ACTIVE" if age <= FRESH_WORKING_MS => Phase::Running,
        "WAITING_FOR_INPUT" if age <= FRESH_WAITING_MS => Phase::WaitingForApproval,
        "FAILED" => {
            failed = true;
            Phase::Completed
        }
        _ => Phase::Completed,
    };
    let mut permission = None;
    let mut question = None;
    if let Some(p) = pending {
        match &p.question {
            Some(q) => {
                phase = Phase::WaitingForAnswer;
                question = Some(q.clone());
            }
            None => {
                phase = Phase::WaitingForApproval;
                permission = Some(p.permission_card());
            }
        }
        failed = false;
    } else if answered && phase.requires_attention() {
        phase = Phase::Running;
    }

    let never_active = num(s, "totalTasksCompleted").filter(|n| *n > 0).is_none() && num(s, "currentTaskStartedAt").filter(|n| *n > 0).is_none() && num(s, "lastTaskDurationMs").filter(|n| *n > 0).is_none();
    // the bridge keeps a session whose agent said it ended as an idle one: Open Island drops it from the list
    let ended = status == "IDLE" && !discovered && !never_active && pending.is_none();
    let workspace = jump_text(s, "workspaceName").unwrap_or_else(|| project_name(&text(s, "cwd", 400)));
    let display = opt_text(s, "agentDisplayName", 40).unwrap_or_else(|| tool.display_name().to_string());
    let title = if workspace.is_empty() { display } else { format!("{} \u{b7} {}", display, workspace) };
    let terminal = jump_text(s, "terminalApp").or_else(|| opt_text(s, "terminal", 80));
    let pid = s.get("pid").and_then(Value::as_u64).unwrap_or(0).min(u32::MAX as u64) as u32;
    // `liveAttachmentKey` of the Open Island view of the session: the terminal place it is attached to. A place that is only a folder
    // (two tabs of one terminal in one project look the same) is not told apart by that: such sessions are one place only when they are
    // one process.
    let attachment_key = serde_json::from_value::<waitplay_core::AgentSessionInfo>(s.clone())
        .ok()
        .and_then(|i| waitplay_core::session_bridge::session_from_info(&i))
        .and_then(|o| waitplay_core::process_monitoring::live_attachment_key(&o))
        .map(|k| if k.contains(":cwd:") { (pid != 0).then(|| format!("pid:{}", pid)) } else { Some(k) })
        .unwrap_or_else(|| opt_text(s, "tty", 40));
    let tty = text(s, "tty", 40);
    let term_env = s.get("termEnv").and_then(Value::as_object).map(waitplay_core::term_env::sanitize).unwrap_or_default();
    // the resolved jump target completes what the hook reported (a session found by its process has no hook environment)
    let jump_target: Option<waitplay_core::session_state::JumpTarget> = s.get("jumpTarget").and_then(|j| serde_json::from_value(j.clone()).ok());
    let (reply_env, reply_tty) = crate::text_send::with_jump_target(os, &term_env, &tty, jump_target.as_ref());
    let can_reply = crate::text_send::session_can_reply(os, act_of(phase, failed), &reply_env, &reply_tty, pid != 0);
    let current_tool = if phase == Phase::Running { opt_text(s, "tool", 40) } else { pending.and_then(|p| (!p.tool.is_empty()).then(|| p.tool.clone())) };
    let subagents = claude
        .and_then(|c| c.get("subagents"))
        .and_then(Value::as_array)
        .map(|l| l.iter().filter_map(|a| Some(Subagent { id: opt_text(a, "id", 80)?, agent_type: opt_text(a, "agentType", 60), description: opt_text(a, "description", 120), started_at: num(a, "startedAt"), summary: None })).collect())
        .unwrap_or_default();
    let tasks = claude
        .and_then(|c| c.get("tasks"))
        .and_then(Value::as_array)
        .map(|l| l.iter().filter_map(|t| Some(Task { id: opt_text(t, "id", 80)?, title: opt_text(t, "title", 160)?, status: TaskStatus::parse(&text(t, "status", 20)) })).collect())
        .unwrap_or_default();
    let summary = match (phase, &prompt) {
        (Phase::WaitingForApproval | Phase::WaitingForAnswer, Some(p)) => p.clone(),
        _ => c("summary", 300).or_else(|| opt_text(s, "intent", 300)).unwrap_or_default(),
    };
    let session = IslandSession {
        id: id.clone(),
        agent: agent.clone(),
        title,
        phase,
        failed,
        summary,
        initial_prompt: c("initialPrompt", 300),
        latest_prompt: c("lastPrompt", 300),
        last_assistant_message: c("lastMessage", 300),
        current_tool,
        command_preview: if phase == Phase::Running || phase.requires_attention() { c("toolPreview", 200) } else { None },
        permission,
        question,
        workspace_name: (!workspace.is_empty()).then(|| workspace.clone()),
        working_dir: opt_text(s, "cwd", 400),
        terminal_app: terminal,
        branch: c("branch", 80),
        updated_at: at,
        first_seen_at: num(s, "startedAt").unwrap_or(at),
        started_at: num(s, "currentTaskStartedAt").filter(|t| *t > 0 && *t <= now),
        last_task_ms: num(s, "lastTaskDurationMs").filter(|t| *t > 0),
        // the bridge's Open Island state says whether process discovery sees the agent; without its word (an agent it does not track)
        // an agent found by looking at the processes is open, and so is one that is working or waiting right now
        process_alive: s.get("processAlive").and_then(Value::as_bool).unwrap_or(discovered || phase != Phase::Completed),
        hook_managed: !discovered,
        ended,
        demo: false,
        remote: s.get("remote").and_then(Value::as_bool).unwrap_or(false),
        subagents,
        tasks,
        transcript_path: c("transcript", 400),
        attachment_key,
        can_reply,
        last_error: opt_text(s, "lastError", 300),
        permission_mode: c("permissionMode", 30),
        model: opt_text(s, "model", 40),
    };
    let handle = Handle { agent, pid, cwd: text(s, "cwd", 400), tty, term_env, can_reply, jump_target };
    Some((session, handle, matches!(status.as_str(), "COMPLETED" | "FAILED")))
}

/// The session list of `GET /sessions` plus the pending requests; `None` when the body is not a session list. A request whose session
/// the bridge does not list (yet) gets a session of its own, so it is never invisible. `answered`: sessions just answered here.
pub fn build(body: &str, pending: &[Pending], answered: &HashSet<String>, now: i64, os: Os) -> Option<Snapshot> {
    let root: Value = serde_json::from_str(body).ok()?;
    let list = root.get("sessions")?.as_array()?;
    let mut snap = Snapshot::default();
    let mut claimed: HashSet<&str> = HashSet::new();
    for raw in list {
        let sid = text(raw, "sessionId", 128);
        let id_for_pending = if sid.is_empty() { text(raw, "agent", 40) } else { sid };
        let p = pending.iter().find(|p| p.session_id == id_for_pending);
        let Some((mut s, h, finished)) = session_from(raw, p, answered.contains(&id_for_pending), now, os) else { continue };
        // two sessions that say the same id (none at all: the agent's name) are two rows, never one
        if snap.handles.contains_key(&s.id) {
            s.id = format!("{}~{}", s.id, snap.sessions.len());
        }
        if let Some(p) = p {
            claimed.insert(p.id.as_str());
        }
        if finished {
            snap.finished.insert(s.id.clone());
        }
        snap.handles.insert(s.id.clone(), h);
        snap.sessions.push(s);
    }
    for p in pending.iter().filter(|p| !claimed.contains(p.id.as_str())) {
        let tool = Tool::from_agent(&p.agent);
        let id = if p.session_id.is_empty() { format!("request-{}", p.id) } else { p.session_id.clone() };
        if snap.sessions.iter().any(|s| s.id == id) {
            continue;
        }
        let (phase, permission, question) = match &p.question {
            Some(q) => (Phase::WaitingForAnswer, None, Some(q.clone())),
            None => (Phase::WaitingForApproval, Some(p.permission_card()), None),
        };
        snap.sessions.push(IslandSession {
            id,
            agent: p.agent.clone(),
            title: tool.display_name().to_string(),
            phase,
            summary: p.summary.clone(),
            current_tool: (!p.tool.is_empty()).then(|| p.tool.clone()),
            permission,
            question,
            updated_at: now,
            first_seen_at: now,
            hook_managed: true,
            ..Default::default()
        });
    }
    Some(snap)
}

// ───────────────────────────────────────────────────────────────── the island

/// What the user decided on a card, for the bridge. `demo`: the card belongs to a debug scenario, nothing goes to the bridge.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub request: String,
    pub session: String,
    pub behavior: &'static str,
    pub choice: Choice,
    pub demo: bool,
}

/// Posts a decision to the bridge off the calling thread (the card has already gone).
pub fn post_decision(d: Decision) {
    if d.demo {
        return;
    }
    let _ = std::thread::Builder::new().name("wp-answer".into()).spawn(move || {
        if let Err(e) = waitplay_core::BridgeClient::new().post_permission_choice(&d.request, d.behavior, &d.choice) {
            crate::wp_warn!("permission answer: {}", e);
        }
    });
}

/// Open Island's debug scenarios (`IslandDebugScenario`): the island shown with made-up sessions, for checking how each card looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    Closed,
    SessionList,
    ApprovalCard,
    QuestionCard,
    CompletionCard,
    LongCompletionCard,
}

impl Scenario {
    pub fn parse(s: &str) -> Option<Scenario> {
        Some(match s {
            "closed" => Scenario::Closed,
            "sessionList" => Scenario::SessionList,
            "approvalCard" => Scenario::ApprovalCard,
            "questionCard" => Scenario::QuestionCard,
            "completionCard" => Scenario::CompletionCard,
            "longCompletionCard" => Scenario::LongCompletionCard,
            _ => return None,
        })
    }

    /// The scenario a harness run names (`WAITPLAY_HARNESS_SCENARIO`): any case, `-` and `_` ignored.
    pub fn from_name(name: &str) -> Option<Scenario> {
        let norm = |s: &str| s.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
        let wanted = norm(name);
        [Scenario::Closed, Scenario::SessionList, Scenario::ApprovalCard, Scenario::QuestionCard, Scenario::CompletionCard, Scenario::LongCompletionCard].into_iter().find(|s| norm(s.as_str()) == wanted)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Scenario::Closed => "closed",
            Scenario::SessionList => "sessionList",
            Scenario::ApprovalCard => "approvalCard",
            Scenario::QuestionCard => "questionCard",
            Scenario::CompletionCard => "completionCard",
            Scenario::LongCompletionCard => "longCompletionCard",
        }
    }
}

fn demo_session(id: &str, phase: Phase, workspace: &str, summary: &str, age_s: i64, prompts: (&str, &str), assistant: &str, now: i64) -> IslandSession {
    let at = now - age_s * 1000;
    IslandSession {
        id: id.into(),
        agent: "codex".into(),
        title: format!("Codex \u{b7} {}", workspace),
        phase,
        summary: summary.into(),
        initial_prompt: (!prompts.0.is_empty()).then(|| prompts.0.to_string()),
        latest_prompt: (!prompts.1.is_empty()).then(|| prompts.1.to_string()),
        last_assistant_message: (!assistant.is_empty()).then(|| assistant.to_string()),
        workspace_name: Some(workspace.into()),
        working_dir: Some(format!("/Users/wangruobing/Personal/{}", workspace)),
        terminal_app: Some("Ghostty".into()),
        updated_at: at,
        first_seen_at: at,
        process_alive: true,
        demo: true,
        attachment_key: Some(format!("ghostty-{}", id)),
        ..Default::default()
    }
}

fn demo_list(now: i64) -> Vec<IslandSession> {
    let inactive = |id: &str, ws: &str, i: &str, l: &str, a: &str, age: i64| demo_session(id, Phase::Completed, ws, a, age * 60, (i, l), a, now);
    let mut running = demo_session(
        "session-running",
        Phase::Running,
        "open-island",
        "Reading IslandPanelView.swift and AppModel.swift",
        45,
        ("把 DEV 完全重构成一个 debug 页面，我需要稳定验收这些 card 的 UI。", "之前也有错误的改动吧 你应该重新改"),
        "读取现有 notch 状态与事件路由，准备把提醒态从 session list 里拆出来。",
        now,
    );
    running.current_tool = Some("exec_command".into());
    running.command_preview = Some("sed -n '1,260p' Sources/OpenIslandApp/Views/SettingsView.swift".into());
    running.title = "Codex \u{b7} open-island".into();
    let mut recent = demo_session(
        "session-recent",
        Phase::Completed,
        "open-agent-sdk",
        "The session list now matches the original island more closely.",
        3 * 60,
        ("读一下这篇论文 https://arxiv.org/html/2603.28052", "读一下这篇论文 https://arxiv.org/html/2603.28052v1 感觉和我们在做的 agent 很像。"),
        "整理完了，已经提炼出和 autoreserach 相关的几段关键差异。",
        now,
    );
    recent.title = "Codex \u{b7} open-agent-sdk".into();
    vec![
        running,
        recent,
        inactive("session-claude-research", "claude-research", "我更关注获取的部分 我想在其他 app 里实时展示我的 usage。", "为什么要查 Cursor 官方呢？这个事跟 Cursor 有什么关系？", "不建议按“最古老”来选。最古老不等于最轻量且最适合这个任务。", 27),
        inactive("session-personal", "Personal", "[Image #1]我给你截了 3 张图，这个是我现在 Cursor 里面可用的模型。", "[Image #1]我给你截了 3 张图，这个是我现在 Cursor 里面可用的模型。", "这张图里的模型，严格说不是这个 `voice-input` App 应该选的模…", 32),
        inactive("session-open-agent-sdk", "open-agent-sdk", "OK，那现在你是不是需要提一个 PR？", "那你直接提个 PR 吧", "PR 已经提好了：", 60),
        inactive("session-voice-input", "voice-input", "看看 voice-input 这个仓库，重点关注模型选型。", "严格来说它应该选哪个模型？", "如果目标是轻量实时，不建议直接按 Cursor 现成套餐来映射。", 78),
        inactive("session-agents", "agents", "把你的分支和 worktree 都给我。", "所以你是要先重启吗？", "已经重启了。现在跑的是新的 dev 进程。", 92),
        inactive("session-claude", "claude-code", "我们先把整个 notch 的背景换成纯黑。", "下面那块空白要去掉。", "展开态高度已经改成按内容自适应。", 118),
        inactive("session-hooks", "hooks", "假如我想实时监控 Claude Code 的 usage 应该怎么做？", "如果是在别的 app 里展示呢？", "代码里已经有几条更直接的路可以走。", 130),
    ]
}

/// The scenario's sessions (the lead one first) and the card it opens, if any.
fn demo_scenario(sc: Scenario, now: i64) -> (Vec<IslandSession>, Option<String>) {
    let mut list = demo_list(now);
    let lead = match sc {
        Scenario::Closed | Scenario::SessionList => return (list, None),
        Scenario::ApprovalCard => {
            let mut s = demo_session(
                "session-approval",
                Phase::WaitingForApproval,
                "open-island",
                "Allow exec_command to rewrite SettingsView.swift?",
                20,
                ("接下来我打算继续补齐一些能力。", "askUserquestion 和权限审批，我想把他们也做到我们的 island 里。"),
                "已经准备好重写 DEV 页面，需要批准文件改动。",
                now,
            );
            s.permission = Some(PermissionCard {
                id: "debug-approval".into(),
                summary: "Allow exec_command to rewrite SettingsView.swift?".into(),
                affected_path: "Sources/OpenIslandApp/Views/SettingsView.swift".into(),
                tool_name: Some("exec_command".into()),
                suggestions: Vec::new(),
                primary_title: "Allow".into(),
                secondary_title: "Deny".into(),
                ..Default::default()
            });
            s.current_tool = Some("exec_command".into());
            s.command_preview = Some("head -5000 /Users/wangruobing/Personal/claude-research/extracts/claude-bun-2.1.81-v3/islands/000_cli.js.txt".into());
            s
        }
        Scenario::QuestionCard => {
            let mut s = demo_session(
                "session-question",
                Phase::WaitingForAnswer,
                "open-island",
                "这个提醒态需要自动收起吗？",
                18,
                ("原产品看起来像是单 notch surface + 多 content surface。", "我们应该怎么做？"),
                "建议先把 approvalCard、questionCard、completionCard 拆成独立 surface。",
                now,
            );
            let opt = |l: &str, d: &str, f: bool| QuestionOption { label: l.into(), description: d.into(), allows_freeform: f };
            s.question = Some(QuestionCard {
                id: "debug-question".into(),
                title: "Which authentication method should we use?".into(),
                options: Vec::new(),
                questions: vec![QuestionItem {
                    question: "Which authentication method should we use?".into(),
                    header: "Auth".into(),
                    options: vec![opt("JWT tokens", "Stateless, scalable", false), opt("Session cookies", "Traditional approach", false), opt("OAuth 2.0", "Third-party auth", false), opt("Other", "", true)],
                    multi_select: false,
                }],
            });
            s
        }
        Scenario::CompletionCard => demo_session(
            "session-completion",
            Phase::Completed,
            "open-island",
            "DEV 页面已经切到 mock-driven card 调试模式。",
            15,
            ("这次我可能确实需要一些 mock 手段，让我能验收这些 Card 的 UI。", "可以把 DEV 完全重构成一个 debug 页面。"),
            "Plan 文件已写好。你的 hooks 触发情况如何？",
            now,
        ),
        Scenario::LongCompletionCard => demo_session(
            "session-completion-long",
            Phase::Completed,
            "open-island",
            "README 提交已经完成，长回复现在应该在卡片内部滚动。",
            45,
            ("帮我把这个 README 也提交了，然后把结果贴给我。", "顺便确认一下当前工作树和验证情况。"),
            "[README.md](/Users/wangruobing/Personal/open-island/README.md) 的现有改动已经单独提交了，commit 是 `f196316`，message 是 `docs: update readme tagline`。\n\n这轮没有跑测试，因为只是文案改动。当前工作树是干净的，`main` 相对 `origin/main` 现在是 `ahead 6`。\n\n如果你要我继续做下一轮，我建议把工作切到独立 worktree 里，这样不会和共享 `main` 上的并行改动互相打架。\n\n下一步我会先检查当前仓库状态，然后从 `origin/main` 新建一个 worktree 和分支，在新工作区里继续处理这个样式问题并做完验证。",
            now,
        ),
    };
    let id = lead.id.clone();
    list[0] = lead;
    (list, Some(id))
}

/// Asks which sessions have their own terminal in front (a finished task there is not announced), given every session's handle.
pub type Quiet<'a> = &'a dyn Fn(&HashMap<String, Handle>) -> HashSet<String>;

/// A finished task, waiting to be announced by the next [`Host::announce`].
#[derive(Debug)]
struct Finished {
    session: String,
    key: String,
}

/// The island's state in the app: the sessions and requests, the open / close state machine, the question forms. One per app.
pub struct Host {
    pub coord: Coordinator,
    os: Os,
    body: Option<String>,
    snap: Snapshot,
    pending: Vec<Pending>,
    answered: HashMap<String, i64>,
    /// The requests answered here, by request id: a `/permissions` answer fetched before the bridge heard of the decision must not bring the card back.
    answered_requests: HashMap<String, i64>,
    prefs: IslandPrefs,
    keep_open: bool,
    /// The island sits at the top centre (the notch profile of the preferences), else it is the floating pill.
    notch: bool,
    prev: HashMap<String, Facts>,
    seeded: bool,
    announced: HashSet<String>,
    finished: Vec<Finished>,
    forms: HashMap<String, QuestionForm>,
    grid: GridTracker,
    debug: Option<(Scenario, Vec<IslandSession>)>,
    /// Sessions whose agent asks for approval inside its own app (`ide_approve`): session id -> the prompt's text. Each shows as a
    /// permission card whose buttons are the app's own (`apply_external`), and is announced like any request.
    external: HashMap<String, String>,
}

impl Host {
    pub fn new(os: Os) -> Host {
        let mut coord = Coordinator::default();
        // the page cannot see a click outside its window: the pointer leaving a click-opened island closes it (as the widget always did)
        coord.collapse_click_on_exit = true;
        Host {
            coord,
            os,
            body: None,
            snap: Snapshot::default(),
            pending: Vec::new(),
            answered: HashMap::new(),
            answered_requests: HashMap::new(),
            prefs: IslandPrefs::default(),
            keep_open: false,
            notch: true,
            prev: HashMap::new(),
            seeded: false,
            announced: HashSet::new(),
            finished: Vec::new(),
            forms: HashMap::new(),
            grid: GridTracker::default(),
            debug: None,
            external: HashMap::new(),
        }
    }

    /// The user's choices (call before every state build; cheap). Turning the debug tools off ends a scenario.
    pub fn configure(&mut self, prefs: &IslandPrefs, keep_open: bool, notch: bool) {
        self.prefs = *prefs;
        self.keep_open = keep_open;
        self.notch = notch;
        self.coord.card_secs = prefs.card_secs;
        if !prefs.debug_tools && self.debug.is_some() {
            self.debug = None;
            self.coord.notch_close();
        }
    }

    fn sessions(&self) -> &[IslandSession] {
        match &self.debug {
            Some((_, s)) => s,
            None => &self.snap.sessions,
        }
    }

    pub fn handle(&self, id: &str) -> Option<&Handle> {
        self.snap.handles.get(id)
    }

    pub fn handles(&self) -> &HashMap<String, Handle> {
        &self.snap.handles
    }

    pub fn pending(&self) -> &[Pending] {
        &self.pending
    }

    fn facts_of(&self, id: &str) -> Option<Facts> {
        self.sessions().iter().find(|s| s.id == id).map(Facts::of)
    }

    /// The facts of the session whose card is on the island, if a card is.
    fn card_facts(&self) -> Option<Facts> {
        self.coord.surface.session_id().and_then(|id| self.facts_of(id))
    }

    fn appearance(&self) -> Appearance {
        *self.prefs.profile(self.notch)
    }

    // ── what the bridge says

    fn rebuild(&mut self, now: i64) {
        self.answered.retain(|_, until| *until > now);
        let answered: HashSet<String> = self.answered.keys().cloned().collect();
        self.snap = match self.body.as_deref() {
            Some(b) => build(b, &self.pending, &answered, now, self.os).unwrap_or_default(),
            None => build(r#"{"sessions":[]}"#, &self.pending, &answered, now, self.os).unwrap_or_default(),
        };
        let external = &self.external;
        if !external.is_empty() {
            for s in self.snap.sessions.iter_mut().filter(|s| s.permission.is_none() && s.question.is_none()) {
                let Some(text) = external.get(&s.id) else { continue };
                s.phase = Phase::WaitingForApproval;
                s.permission = Some(PermissionCard {
                    id: format!("external|{}|{}", s.id, text),
                    summary: text.chars().take(300).collect(),
                    tool_name: Some("Run command".into()),
                    primary_title: "Allow".into(),
                    secondary_title: "Deny".into(),
                    ..Default::default()
                });
            }
        }
    }

    /// The prompts that Antigravity (or another IDE agent) shows in its own window, as `ide_approve` read them (session id -> text).
    /// True when the list changed.
    #[cfg(any(windows, test))]
    pub fn set_external(&mut self, list: HashMap<String, String>, now: i64, quiet: Quiet) -> bool {
        if list == self.external {
            return false;
        }
        self.external = list;
        self.rebuild(now);
        self.refresh(now, quiet);
        true
    }

    /// A new `GET /sessions` body (`None`: the bridge did not answer). `quiet`: the sessions whose terminal is in front, asked for only
    /// when a finished task would announce itself.
    pub fn set_sessions(&mut self, body: Option<&str>, now: i64, quiet: Quiet) {
        self.body = body.map(str::to_string);
        self.rebuild(now);
        self.refresh(now, quiet);
    }

    /// A new `GET /permissions` list.
    pub fn set_pending(&mut self, list: Vec<Pending>, now: i64, quiet: Quiet) -> bool {
        self.answered_requests.retain(|_, until| *until > now);
        let list: Vec<Pending> = list.into_iter().filter(|p| !self.answered_requests.contains_key(&p.id)).collect();
        if list == self.pending {
            return false;
        }
        self.pending = list;
        self.rebuild(now);
        self.refresh(now, quiet);
        true
    }

    /// Without "Approve from the island" no request is asked for, so none is pending.
    pub fn clear_pending(&mut self, now: i64) -> bool {
        self.set_pending(Vec::new(), now, &|_| HashSet::new())
    }

    /// The facts a notification card needs, from what changed since the last look: a task that ended is announced once; a request
    /// that is new is announced when the island can show it.
    fn refresh(&mut self, now: i64, quiet: Quiet) {
        let facts: HashMap<String, Facts> = self.sessions().iter().map(|s| (s.id.clone(), Facts::of(s))).collect();
        if self.debug.is_none() {
            for s in &self.snap.sessions {
                let was_active = self.prev.get(&s.id).is_some_and(|f| f.phase != Phase::Completed);
                if self.seeded && was_active && s.phase == Phase::Completed && self.snap.finished.contains(&s.id) {
                    self.finished.push(Finished { session: s.id.clone(), key: format!("done|{}|{}", s.id, s.updated_at) });
                }
            }
            self.prev = facts;
            self.seeded = true;
        }
        // an answered request or a task that is over drops its form
        let live: HashSet<String> = self.sessions().iter().filter_map(|s| s.question.as_ref().map(|q| q.id.clone())).collect();
        self.forms.retain(|id, _| live.contains(id));
        self.announce(now, quiet);
        let card = self.card_facts();
        self.coord.reconcile(now, card);
        let live_ids: Vec<String> = self.sessions().iter().map(|s| s.id.clone()).collect();
        let live_refs: Vec<&str> = live_ids.iter().map(String::as_str).collect();
        self.grid.prune(&live_refs);
    }

    /// Opens a notification card for the first thing that needs the user (a permission, then a question, then a finished task) that
    /// the island can show now (`auto_expand`): one card at a time, the others wait their turn. True when the island opened a card.
    fn announce(&mut self, now: i64, quiet: Quiet) -> bool {
        let finished = std::mem::take(&mut self.finished);
        if !self.prefs.auto_expand || self.debug.is_some() {
            return false;
        }
        let mut candidates: Vec<(Surface, String)> = Vec::new();
        for s in self.sessions() {
            for key in [s.permission.as_ref().map(|p| p.id.as_str()), s.question.as_ref().map(|q| q.id.as_str())].into_iter().flatten() {
                if !self.announced.contains(key) {
                    let t = if s.permission.is_some() { Transition::PermissionRequested(s.id.clone()) } else { Transition::QuestionAsked(s.id.clone()) };
                    if let Some(surface) = Surface::for_transition(&t) {
                        candidates.push((surface, key.to_string()));
                    }
                }
            }
        }
        // a finished task has one turn: when it cannot have it (another card is in use) it is not announced later
        let quiet_ids = if finished.is_empty() { HashSet::new() } else { quiet(&self.snap.handles) };
        for f in finished {
            if self.announced.contains(&f.key) {
                continue;
            }
            self.announced.insert(f.key.clone());
            if quiet_ids.contains(&f.session) {
                continue;
            }
            if let Some(surface) = Surface::for_transition(&Transition::SessionCompleted { session: f.session, interrupt: false }) {
                candidates.push((surface, f.key));
            }
        }
        let mut opened = false;
        for (surface, key) in candidates {
            if opened {
                continue;
            }
            let card = surface.session_id().and_then(|id| self.facts_of(id));
            if self.coord.can_present(&surface) && self.coord.present_notification(surface, now, card) {
                self.announced.insert(key);
                opened = true;
            }
        }
        if self.announced.len() > MAX_ANNOUNCED {
            let live: HashSet<String> = self.sessions().iter().flat_map(|s| [s.permission.as_ref().map(|p| p.id.clone()), s.question.as_ref().map(|q| q.id.clone())]).flatten().collect();
            self.announced.retain(|k| live.contains(k));
        }
        opened
    }

    /// Time passing: the card's timer, the boot animation. True when the island changed (the caller renders).
    pub fn tick(&mut self, now: i64, quiet: Quiet) -> bool {
        let card = self.card_facts();
        let mut changed = self.coord.tick(now, card);
        changed |= self.announce(now, quiet);
        changed
    }

    /// The island opens briefly when the app starts (`performBootAnimation`), unless it may not open by itself.
    pub fn boot(&mut self, now: i64) {
        if self.prefs.auto_expand {
            self.coord.perform_boot(now);
        }
    }

    // ── what the user did

    fn listed_needs_attention(&self, now: i64) -> bool {
        let (primary, _) = model::session_buckets(self.sessions(), now, self.appearance().completed_stale_threshold.ms());
        primary.iter().any(|&i| self.sessions()[i].phase.requires_attention())
    }

    fn blocked(&self, now: i64) -> bool {
        self.coord.should_block_dismiss(self.keep_open, self.listed_needs_attention(now))
    }

    /// A message of the page about the island (`surface`, `pointer`, `showAll`, `openCard`, `approval`, `qform`, `debug`); the decision
    /// to post to the bridge, when the message made one. `debug` with another name than a scenario's ends the scenario.
    pub fn on_ipc(&mut self, v: &Value, now: i64) -> Option<Decision> {
        let t = v.get("t").and_then(Value::as_str).unwrap_or("");
        let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        let str_of = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match t {
            "surface" => {
                let open = flag("open");
                if !open && self.blocked(now) {
                    return None;
                }
                let reason = v.get("reason").and_then(Value::as_str).and_then(OpenReason::parse);
                let card = self.card_facts();
                self.coord.sync_from_page(open, reason, now, card);
                None
            }
            "pointer" => {
                let inside = flag("inside");
                if !inside && self.blocked(now) {
                    return None;
                }
                let card = self.card_facts();
                self.coord.pointer(inside, card);
                None
            }
            "showAll" => {
                let clear = self.card_facts().map_or(true, |f| f.phase == Phase::Completed);
                self.coord.expand_to_session_list(clear);
                None
            }
            "openCard" => {
                let id = str_of("id");
                if self.facts_of(&id).is_some_and(|f| f.phase.requires_attention()) && self.coord.status == Status::Opened {
                    self.coord.surface = Surface::card(&id);
                }
                None
            }
            "approval" => self.on_approval(&str_of("id"), &str_of("action"), v.get("index").and_then(Value::as_u64).map(|n| n as usize), &str_of("grant"), now),
            "qform" => self.on_qform(v, now),
            "debug" => {
                if self.prefs.debug_tools {
                    self.set_debug(Scenario::parse(&str_of("scenario")), now);
                }
                None
            }
            _ => None,
        }
    }

    /// `grant`: for a "grant" action, the name of the grant the card's button stands for (`always`, `bypass`).
    fn on_approval(&mut self, request: &str, action: &str, index: Option<usize>, grant: &str, now: i64) -> Option<Decision> {
        let session = self.sessions().iter().find(|s| s.permission.as_ref().is_some_and(|p| p.id == request))?.clone();
        let demo = session.demo;
        let (behavior, choice) = if action == "ask" {
            ("ask", Choice::default())
        } else {
            let approval = match action {
                "allow" => Approval::AllowOnce,
                "always" => Approval::AlwaysAllow(index?),
                "grant" => Approval::grant_named(grant)?,
                "stop" => Approval::DenyAndStop,
                _ => Approval::Deny,
            };
            let (behavior, suggestion, interrupt) = approval.decision();
            (behavior, Choice { suggestion, grant: approval.grant().map(str::to_string), interrupt, ..Default::default() })
        };
        let d = Decision { request: request.to_string(), session: session.id, behavior, choice, demo };
        self.resolve(&d, now);
        Some(d)
    }

    fn form_for(&mut self, id: &str) -> Option<&mut QuestionForm> {
        let q = self.sessions().iter().find_map(|s| s.question.as_ref().filter(|q| q.id == id))?.clone();
        Some(self.forms.entry(id.to_string()).or_insert_with(|| QuestionForm::new(model::structured_questions(&q))))
    }

    fn on_qform(&mut self, v: &Value, now: i64) -> Option<Decision> {
        let id = v.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let form = self.form_for(&id)?;
        match s("op").as_str() {
            "toggle" => form.toggle(&s("q"), &s("label")),
            "freeform" => form.set_freeform(&s("q"), &s("label"), &s("text")),
            "typed" => form.set_typed(&s("text")),
            "submit" => {
                let answers = form.bridge_answers()?;
                let session = self.sessions().iter().find(|x| x.question.as_ref().is_some_and(|q| q.id == id))?.clone();
                let one = (answers.len() == 1).then(|| answers[0].1.clone());
                let d = Decision { request: id, session: session.id, behavior: "allow", choice: Choice { answer: one, answers, ..Default::default() }, demo: session.demo };
                self.resolve(&d, now);
                return Some(d);
            }
            _ => {}
        }
        None
    }

    /// A request was answered here: it goes at once, its card closes (a list the user opened stays).
    fn resolve(&mut self, d: &Decision, now: i64) {
        self.forms.remove(&d.request);
        self.coord.dismiss_for_session(&d.session);
        if d.demo {
            return;
        }
        self.pending.retain(|p| p.id != d.request);
        self.answered.insert(d.session.clone(), now + ANSWERED_MS);
        self.answered_requests.insert(d.request.clone(), now + ANSWERED_MS);
        self.rebuild(now);
        let card = self.card_facts();
        self.coord.reconcile(now, card);
    }

    /// Shows the island in one of Open Island's debug scenarios, or ends it (`None`).
    pub fn set_debug(&mut self, scenario: Option<Scenario>, now: i64) {
        match scenario {
            None => {
                self.debug = None;
                self.coord.notch_close();
            }
            Some(sc) => {
                let (sessions, card) = demo_scenario(sc, now);
                self.debug = Some((sc, sessions));
                self.forms.clear();
                match (sc, card) {
                    (Scenario::Closed, _) => self.coord.notch_close(),
                    (Scenario::SessionList, _) => self.coord.notch_open(OpenReason::Click, Surface::session_list(), now, None),
                    (_, Some(id)) => {
                        let facts = self.facts_of(&id);
                        self.coord.notch_open(OpenReason::Notification, Surface::card(&id), now, facts);
                    }
                    _ => {}
                }
            }
        }
    }

    pub fn debug_scenario(&self) -> Option<Scenario> {
        self.debug.as_ref().map(|(s, _)| *s)
    }

    /// A notification card is on the island (the page shows no toast under it).
    pub fn showing_card(&self) -> bool {
        self.coord.status == Status::Opened && self.coord.surface.is_notification_card()
    }

    /// The plain request whose card is on the island: the one the approval shortcuts answer. A question, a finished task and a prompt that
    /// another app draws (`external`) have no such request.
    fn card_pending(&self) -> Option<&Pending> {
        if !self.showing_card() {
            return None;
        }
        let session = self.coord.surface.session_id()?;
        self.pending.iter().find(|p| p.session_id == session && p.question.is_none())
    }

    /// The answers the shortcuts give while that card is up (`allow`, `deny`, and `always` / `bypass` when the request offers them), in the
    /// order of its buttons. The page prints the same list on the buttons (`keys` of the state), so a key is only shown while it works.
    pub fn approval_keys(&self) -> Vec<&'static str> {
        let Some(p) = self.card_pending() else { return Vec::new() };
        let mut keys = vec!["allow", "deny"];
        if p.grants.iter().any(|g| g.id == "always") || !p.suggestions.is_empty() {
            keys.push("always");
        }
        if p.grants.iter().any(|g| g.id == "bypass") {
            keys.push("bypass");
        }
        keys
    }

    /// The page message that answers the card's request with `key` (one of [`Host::approval_keys`]), as the card's own button sends it.
    pub fn approval_ipc(&self, key: &str) -> Option<Value> {
        let p = self.card_pending()?;
        if !self.approval_keys().contains(&key) {
            return None;
        }
        Some(match key {
            "allow" | "deny" => json!({ "t": "approval", "id": p.id, "action": key }),
            "always" if p.grants.iter().any(|g| g.id == "always") => json!({ "t": "approval", "id": p.id, "action": "grant", "grant": "always" }),
            "always" => json!({ "t": "approval", "id": p.id, "action": "always", "index": 0 }),
            _ => json!({ "t": "approval", "id": p.id, "action": "grant", "grant": key }),
        })
    }

    // ── what the page draws

    /// The rows of the island for the Sessions pane of the settings: the listed sessions, best first.
    pub fn rows_json(&self, now: i64) -> Vec<Value> {
        let app = self.appearance();
        let sessions = self.sessions();
        let (primary, _) = model::session_buckets(sessions, now, app.completed_stale_threshold.ms());
        let suffixes = model::row_suffixes(sessions, &primary);
        let sorted = model::sort_sessions(sessions, primary, app.session_sort);
        sorted
            .iter()
            .map(|&i| {
                let mut v = model::row_json(&sessions[i], now, &app, false, RowPresentation::List, self.prefs.completion_reply);
                if let Some(s) = suffixes.get(&sessions[i].id) {
                    v["suffix"] = json!(s);
                }
                v
            })
            .collect()
    }

    fn form_json(&mut self, card: &IslandSession) -> Value {
        let Some(q) = card.question.as_ref() else { return Value::Null };
        let items = model::structured_questions(q);
        let form = self.forms.entry(q.id.clone()).or_insert_with(|| QuestionForm::new(items.clone()));
        json!({
            "id": q.id,
            "canSubmit": form.can_submit(),
            "submitTitle": form.submit_title(),
            "picked": items.iter().map(|i| json!({ "question": i.question, "labels": i.options.iter().filter(|o| form.is_selected(&i.question, &o.label)).map(|o| o.label.clone()).collect::<Vec<_>>() })).collect::<Vec<_>>(),
        })
    }

    /// The island's part of the widget page's state (`S.island`). `usage` is `usage::view()`; `show_codex` the setting for Codex limits.
    pub fn state_json(&mut self, now: i64, usage: &Value, show_codex: bool) -> Value {
        let app = self.appearance();
        let stale = app.completed_stale_threshold.ms();
        let reply = self.prefs.completion_reply;
        let sessions: Vec<IslandSession> = self.sessions().to_vec();
        let (primary, overflow) = model::session_buckets(&sessions, now, stale);
        let sections = model::sections(&sessions, &primary, &app, now);
        let overview = model::overview_items(&sessions, &primary, stale, now);
        let shown: Vec<usize> = sections.iter().flat_map(|s| s.sessions.iter().copied()).take(MAX_ROWS).collect();
        let suffixes = model::row_suffixes(&sessions, &primary);
        let row_of = |i: usize, presentation: RowPresentation| {
            let mut v = model::row_json(&sessions[i], now, &app, presentation == RowPresentation::Notification, presentation, reply);
            if let Some(s) = suffixes.get(&sessions[i].id) {
                v["suffix"] = json!(s);
            }
            v
        };
        let mut rows: Vec<Value> = shown.iter().map(|&i| row_of(i, RowPresentation::List)).collect();
        // a question is answered in its row as well as on its card: the row carries the picks made so far
        for (v, &i) in rows.iter_mut().zip(shown.iter()) {
            if sessions[i].question.is_some() && v["detail"]["kind"] == "question" {
                v["form"] = self.form_json(&sessions[i]);
            }
        }
        let section_json: Vec<Value> = sections.iter().map(|s| json!({ "id": s.id, "title": s.title, "ids": s.sessions.iter().filter(|i| shown.contains(i)).map(|&i| sessions[i].id.clone()).collect::<Vec<_>>() })).collect();
        let card_session = self.coord.surface.session_id().and_then(|id| sessions.iter().position(|s| s.id == id));
        let card = card_session.map(|i| row_of(i, RowPresentation::Notification));
        let card_session = card_session.map(|i| sessions[i].clone());
        let form = card_session.as_ref().map(|s| self.form_json(s)).unwrap_or(Value::Null);
        let closed_label = model::closed_label(&sessions, &primary, app.center_label);
        let right = self.grid.right_slot(&sessions, &primary, app.right_slot).map(|c| model::right_slot_json(&c));
        let mode = model::closed_mode(&sessions, &primary).as_str();
        let providers = if app.usage_display == UsageDisplay::Compact { model::usage_providers(usage, show_codex) } else { Vec::new() };
        let cmd = match self.coord.cmd {
            Some(Cmd::Open(r)) => json!({ "seq": self.coord.cmd_seq, "c": "open", "reason": r.as_str() }),
            Some(Cmd::Close) => json!({ "seq": self.coord.cmd_seq, "c": "close" }),
            None => json!({ "seq": self.coord.cmd_seq, "c": null }),
        };
        let block = self.blocked(now);
        json!({
            "open": self.coord.status == Status::Opened,
            "reason": self.coord.reason.map(OpenReason::as_str),
            "cmd": cmd,
            "card": card_session.as_ref().map(|s| s.id.clone()),
            "cardRow": card,
            "form": form,
            "block": block,
            "keys": self.approval_keys(),
            "hoverOpen": self.prefs.hover_open,
            "indicator": serde_json::to_value(app.state_indicator).unwrap_or(Value::Null),
            "background": serde_json::to_value(app.background).unwrap_or(Value::Null),
            "rows": rows,
            "sections": section_json,
            "overview": overview.iter().map(|o| json!({ "id": o.id, "count": o.count })).collect::<Vec<_>>(),
            "total": primary.len(),
            "hidden": overflow.len(),
            "closed": { "mode": mode, "label": closed_label, "right": right, "act": activity_json(&app, mode) },
            "fx": fx_json(&app),
            "usage": if providers.is_empty() { Value::Null } else { model::usage_json(&providers, now) },
            "debug": self.debug_scenario().map(Scenario::as_str),
        })
    }
}

/// The closed island's activity graphic for `mode`: its name and the room it takes (`null` when none is chosen). The page draws it, the
/// geometry makes room for it.
fn activity_json(app: &Appearance, mode: &str) -> Value {
    match app.activity(mode) {
        Activity::None => Value::Null,
        kind => json!({ "kind": kind.as_str(), "mode": mode, "width": ACTIVITY_WIDTH }),
    }
}

/// Puts the approvals that happen inside another app (`ide_approve`) on the island state `isl` (`state_json`): the row of a session in
/// `ext` (session id -> `external`, `externalError`) gets them, and so does the card that shows that row.
#[cfg(any(windows, test))]
pub fn apply_external(isl: &mut Value, ext: &HashMap<String, (Value, Option<String>)>) {
    if ext.is_empty() {
        return;
    }
    let put = |row: &mut Value| {
        let Some((external, error)) = row.get("id").and_then(Value::as_str).and_then(|id| ext.get(id)) else { return };
        row["external"] = external.clone();
        if let Some(e) = error {
            row["externalError"] = json!(e);
        }
    };
    if let Some(rows) = isl.get_mut("rows").and_then(Value::as_array_mut) {
        rows.iter_mut().for_each(&put);
    }
    if let Some(card) = isl.get_mut("cardRow").filter(|c| c.is_object()) {
        put(card);
    }
}

#[cfg(test)]
mod external_tests {
    use super::*;

    #[test]
    fn the_row_and_the_card_of_a_session_carry_its_external_approval() {
        let mut isl = json!({ "rows": [{ "id": "a" }, { "id": "b" }], "cardRow": { "id": "a" } });
        let ext = HashMap::from([("a".to_string(), (json!({ "app": "Antigravity", "choices": [] }), Some("still there".to_string())))]);
        apply_external(&mut isl, &ext);
        assert_eq!(isl["rows"][0]["external"]["app"], "Antigravity");
        assert_eq!(isl["rows"][0]["externalError"], "still there");
        assert_eq!(isl["cardRow"]["external"]["app"], "Antigravity");
        assert!(isl["rows"][1].get("external").is_none() && isl["rows"][1].get("externalError").is_none());
        // no card, no rows, nothing to add: the state stays as it is
        let mut none = json!({ "rows": [], "cardRow": null });
        apply_external(&mut none, &ext);
        assert_eq!(none, json!({ "rows": [], "cardRow": null }));
    }
}

/// The island's animation choices as the page reads them (`S.island.fx`): the speed is a factor, the rest are the preference names.
fn fx_json(app: &Appearance) -> Value {
    json!({
        "open": app.open_animation.as_str(),
        "card": app.card_transition.as_str(),
        "speed": f64::from(app.animation_speed) / 100.0,
        "glow": app.glow.as_str(),
        "dotPulse": app.dot_pulse,
        "shimmer": app.row_shimmer,
        "needsGlow": app.needs_glow,
        "flash": app.completion_flash,
        "stagger": app.row_stagger,
        "tick": app.tick_numbers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn sessions_body(extra: &str) -> String {
        format!(r#"{{"sessions":[{}]}}"#, extra)
    }

    fn quiet_none(_: &HashMap<String, Handle>) -> HashSet<String> {
        HashSet::new()
    }

    fn claude_working() -> String {
        format!(
            r#"{{"sessionId":"c1","agent":"claude-code","status":"WORKING","startedAt":{s},"lastEventAt":{n},"currentTaskStartedAt":{s},"totalTasksCompleted":2,"tool":"Bash","cwd":"C:\\work\\app","pid":42,
            "terminal":"Windows Terminal","claude":{{"initialPrompt":"build the payment page","lastPrompt":"add tests","lastMessage":"Done with the model.","summary":"Running Bash: npm test","toolPreview":"npm test","branch":"feat/pay","permissionMode":"plan",
            "subagents":[{{"id":"a1","agentType":"Explore","description":"look around","startedAt":{s}}}],
            "tasks":[{{"id":"1","title":"model","status":"completed"}},{{"id":"2","title":"ui","status":"in_progress"}},{{"id":"3","title":"docs","status":"pending"}}]}},
            "jumpTarget":{{"terminalApp":"Windows Terminal","workspaceName":"app","paneTitle":"x"}}}}"#,
            s = NOW - 60_000,
            n = NOW - 1_000
        )
    }

    fn perm_body(session: &str) -> String {
        format!(
            r#"{{"permissions":[{{"id":"p-1","sessionId":"{session}","agent":"claude-code","tool":"Bash","summary":"rm -rf build","kind":"permission","question":"","options":[],"questions":[],"suggestions":["Yes, always allow Bash for this session"],"createdAt":1}}]}}"#
        )
    }

    fn question_body(session: &str) -> String {
        format!(
            r#"{{"permissions":[{{"id":"q-1","sessionId":"{session}","agent":"claude-code","tool":"AskUserQuestion","summary":"","kind":"question","question":"","options":[],
            "questions":[{{"question":"Which database?","header":"DB","multiSelect":false,"options":[{{"label":"Postgres","description":"relational"}},{{"label":"SQLite","description":""}}]}},
                         {{"question":"Which extras?","header":"","multiSelect":true,"options":[{{"label":"Auth","description":""}},{{"label":"Cache","description":""}}]}}]}}]}}"#
        )
    }

    fn waiting(id: &str) -> String {
        format!(r#"{{"sessionId":"{id}","agent":"claude-code","status":"WAITING_FOR_INPUT","lastEventAt":{n},"waitingForInputPrompt":"Claude needs your permission to use Bash","cwd":"/w/app","pid":7}}"#, n = NOW - 2_000)
    }

    fn completed(id: &str) -> String {
        format!(r#"{{"sessionId":"{id}","agent":"claude-code","status":"COMPLETED","lastEventAt":{n},"lastTaskDurationMs":5000,"totalTasksCompleted":1,"cwd":"/w/app","pid":7,"claude":{{"lastMessage":"All green."}}}}"#, n = NOW)
    }

    fn working(id: &str) -> String {
        format!(r#"{{"sessionId":"{id}","agent":"claude-code","status":"WORKING","lastEventAt":{n},"currentTaskStartedAt":{n},"cwd":"/w/app","pid":7}}"#, n = NOW - 500)
    }

    fn host() -> Host {
        let mut h = Host::new(Os::Windows);
        h.configure(&IslandPrefs::default(), false, true);
        h
    }

    /// Two tabs of one terminal in one folder are two rows told apart by their suffix, and two sessions that name no id stay two rows.
    #[test]
    fn two_terminals_in_one_project_stay_two_rows_with_a_suffix() {
        let tab = |id: &str, pid: u32| format!(r#"{{"sessionId":"{id}","agent":"omp","status":"WORKING","lastEventAt":{n},"currentTaskStartedAt":{n},"cwd":"C:\\work\\app","pid":{pid},"terminal":"Windows Terminal","discovered":true}}"#, n = NOW - 500);
        let body = sessions_body(&format!("{},{}", tab("found-omp-15120", 15120), tab("found-omp-26032", 26032)));
        let mut h = host();
        h.set_sessions(Some(&body), NOW, &quiet_none);
        let rows = h.state_json(NOW, &json!({}), true)["rows"].clone();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 2, "same folder, same terminal: still two sessions");
        let mut suffixes: Vec<&str> = rows.iter().map(|r| r["suffix"].as_str().unwrap()).collect();
        suffixes.sort();
        assert_eq!(suffixes, ["15120", "26032"]);
        let anon = |pid: u32| format!(r#"{{"agent":"omp","status":"WORKING","lastEventAt":{n},"cwd":"C:\\a","pid":{pid},"terminal":"Windows Terminal","discovered":true}}"#, n = NOW - 500);
        let snap = build(&sessions_body(&format!("{},{}", anon(1), anon(2))), &[], &HashSet::new(), NOW, Os::Windows).unwrap();
        assert_eq!((snap.sessions.len(), snap.handles.len()), (2, 2), "an id both say is not the row's identity twice");
    }

    #[test]
    fn a_claude_session_carries_everything_the_row_shows() {
        let snap = build(&sessions_body(&claude_working()), &[], &HashSet::new(), NOW, Os::Windows).unwrap();
        let s = &snap.sessions[0];
        assert_eq!((s.id.as_str(), s.phase, s.title.as_str()), ("c1", Phase::Running, "Claude Code \u{b7} app"));
        assert_eq!(s.headline_text(), "app (feat/pay) \u{b7} build the payment page");
        assert_eq!(s.prompt_line_text(NOW).as_deref(), Some("You: add tests"));
        assert_eq!(s.activity_line_text(NOW).as_deref(), Some("Bash npm test"));
        assert_eq!((s.subagents.len(), s.tasks.len(), s.permission_mode.as_deref()), (1, 3, Some("plan")));
        assert_eq!(s.terminal_app.as_deref(), Some("Windows Terminal"));
        assert_eq!(s.started_at, Some(NOW - 60_000));
        assert_eq!(snap.handles["c1"].pid, 42);
        let row = model::row_json(s, NOW, &Appearance::default(), false, RowPresentation::List, true);
        assert_eq!(row["taskCounts"], json!([1, 1, 1]));
        assert_eq!(row["subagentsTitle"], "Subagents (1)");
        assert_eq!(row["detail"]["kind"], "running");
        assert_eq!(row["detail"]["text"], "$ npm test");
        assert_eq!(row["badge"], "claude");
    }

    #[test]
    fn a_session_that_went_quiet_is_no_longer_running() {
        let quiet = format!(r#"{{"sessionId":"q","agent":"codex","status":"WORKING","lastEventAt":{},"cwd":"/w/x"}}"#, NOW - 16_000);
        let snap = build(&sessions_body(&quiet), &[], &HashSet::new(), NOW, Os::Windows).unwrap();
        assert_eq!(snap.sessions[0].phase, Phase::Completed);
        assert!(!snap.finished.contains("q"), "quiet is not a finished task");
        let old_wait = format!(r#"{{"sessionId":"w","agent":"codex","status":"WAITING_FOR_INPUT","lastEventAt":{}}}"#, NOW - 31 * 60_000);
        assert_eq!(build(&sessions_body(&old_wait), &[], &HashSet::new(), NOW, Os::Windows).unwrap().sessions[0].phase, Phase::Completed);
    }

    #[test]
    fn ended_sessions_are_dropped_and_open_agents_are_listed() {
        let ended = format!(r#"{{"sessionId":"e","agent":"omp","status":"IDLE","lastEventAt":{},"totalTasksCompleted":3}}"#, NOW - 5_000);
        let fresh = format!(r#"{{"sessionId":"f","agent":"omp","status":"IDLE","lastEventAt":{}}}"#, NOW - 5_000);
        let found = format!(r#"{{"sessionId":"found-codex-9","agent":"codex","status":"IDLE","discovered":true,"lastEventAt":{},"pid":9,"cwd":"/w/app","tty":"/dev/ttys003"}}"#, NOW - 5_000);
        let snap = build(&sessions_body(&[ended, fresh, found].join(",")), &[], &HashSet::new(), NOW, Os::Mac).unwrap();
        let (listed, _) = model::session_buckets(&snap.sessions, NOW, Some(300_000));
        let ids: Vec<&str> = listed.iter().map(|&i| snap.sessions[i].id.as_str()).collect();
        assert!(!ids.contains(&"e"), "an ended session is gone");
        assert!(ids.contains(&"f") && ids.contains(&"found-codex-9"));
        let f = snap.sessions.iter().find(|s| s.id == "found-codex-9").unwrap();
        assert!(f.process_alive && !f.hook_managed && f.working_dir.as_deref() == Some("/w/app"));
    }

    #[test]
    fn a_pending_request_makes_its_session_wait_with_the_card() {
        let pending = parse_pending(&perm_body("c1"));
        assert_eq!(pending.len(), 1);
        let snap = build(&sessions_body(&waiting("c1")), &pending, &HashSet::new(), NOW, Os::Windows).unwrap();
        let s = &snap.sessions[0];
        assert_eq!(s.phase, Phase::WaitingForApproval);
        let p = s.permission.as_ref().unwrap();
        assert_eq!((p.id.as_str(), p.summary.as_str(), p.tool_name.as_deref(), p.primary_title.as_str()), ("p-1", "rm -rf build", Some("Bash"), "Allow"));
        assert_eq!(p.suggestions, vec!["Yes, always allow Bash for this session".to_string()]);
        let row = model::row_json(s, NOW, &Appearance::default(), true, RowPresentation::Notification, true);
        assert_eq!(row["detail"]["kind"], "approval");
        assert_eq!(row["detail"]["stoppable"], true);
        assert_eq!(row["detail"]["label"], "Bash");
        // the same session waiting without a request (Approve from the island is off) has no card to answer
        let bare = build(&sessions_body(&waiting("c1")), &[], &HashSet::new(), NOW, Os::Windows).unwrap();
        assert_eq!((bare.sessions[0].phase, bare.sessions[0].permission.is_none()), (Phase::WaitingForApproval, true));
        // an answer just given beats a list that was fetched before the bridge heard of it
        let answered: HashSet<String> = ["c1".to_string()].into();
        assert_eq!(build(&sessions_body(&waiting("c1")), &[], &answered, NOW, Os::Windows).unwrap().sessions[0].phase, Phase::Running);
    }

    #[test]
    fn a_plan_request_says_approve_and_keep_planning() {
        let body = r#"{"permissions":[{"id":"p-2","sessionId":"s","agent":"claude-code","tool":"ExitPlanMode","summary":"the plan"}]}"#;
        let p = &parse_pending(body)[0];
        let c = p.permission_card();
        assert_eq!((c.primary_title.as_str(), c.secondary_title.as_str()), ("Approve plan", "Keep planning"));
    }

    #[test]
    fn questions_become_a_form_with_other() {
        let pending = parse_pending(&question_body("c1"));
        let q = pending[0].question.as_ref().unwrap();
        assert_eq!(q.questions.len(), 2);
        assert_eq!(q.title, "Claude has 2 questions for you.");
        assert!(q.questions[0].options.last().unwrap().allows_freeform, "every question offers Other");
        assert!(q.questions[1].multi_select);
        let old = parse_pending(r#"{"permissions":[{"id":"q","kind":"question","question":"Sure?","options":["Yes","No"]}]}"#);
        let oq = old[0].question.as_ref().unwrap();
        assert_eq!((oq.title.as_str(), oq.questions.len(), oq.questions[0].options.len()), ("Sure?", 1, 3));
        assert!(parse_pending("nope").is_empty());
        assert!(parse_pending(r#"{"permissions":[{"agent":"codex"}]}"#).is_empty(), "no id, no request");
        let broken = parse_pending(r#"{"permissions":[{"id":"x","kind":"question","questions":[{"question":"?","options":[]}]}]}"#);
        assert!(broken[0].question.is_none(), "a question that does not fit is a plain permission");
    }

    #[test]
    fn a_request_without_a_listed_session_still_shows() {
        let snap = build(&sessions_body(""), &parse_pending(&perm_body("ghost")), &HashSet::new(), NOW, Os::Windows).unwrap();
        assert_eq!((snap.sessions.len(), snap.sessions[0].id.as_str(), snap.sessions[0].phase), (1, "ghost", Phase::WaitingForApproval));
    }

    #[test]
    fn a_permission_opens_a_card_once_and_the_answer_closes_it() {
        let mut h = host();
        h.set_sessions(Some(&sessions_body(&working("c1"))), NOW, &quiet_none);
        assert_eq!(h.coord.status, Status::Closed);
        let waiting_body = sessions_body(&waiting("c1"));
        h.set_sessions(Some(&waiting_body), NOW + 1, &quiet_none);
        assert!(h.set_pending(parse_pending(&perm_body("c1")), NOW + 2, &quiet_none));
        assert_eq!((h.coord.status, h.coord.reason, h.coord.surface.session_id()), (Status::Opened, Some(OpenReason::Notification), Some("c1")));
        assert_eq!(h.coord.cmd, Some(Cmd::Open(OpenReason::Notification)));
        let st = h.state_json(NOW + 3, &Value::Null, true);
        assert_eq!((st["card"].as_str(), st["cardRow"]["detail"]["kind"].as_str()), (Some("c1"), Some("approval")));
        let d = h.on_ipc(&json!({"t":"approval","id":"p-1","action":"always","index":0}), NOW + 4).unwrap();
        assert_eq!((d.behavior, d.choice.suggestion, d.choice.interrupt, d.session.as_str()), ("allow", Some(0), false, "c1"));
        assert_eq!(h.coord.status, Status::Closed, "answering closes the card the island opened");
        assert!(h.pending().is_empty());
        // the still-waiting list fetched right after does not bring the card back
        h.set_sessions(Some(&waiting_body), NOW + 5, &quiet_none);
        assert_eq!(h.coord.status, Status::Closed);
        assert_eq!(h.on_ipc(&json!({"t":"approval","id":"p-1","action":"deny"}), NOW + 6), None, "the request is gone");
    }

    #[test]
    fn deny_and_stop_and_ask_in_terminal_are_decisions_too() {
        let mut h = host();
        h.set_sessions(Some(&sessions_body(&waiting("c1"))), NOW, &quiet_none);
        h.set_pending(parse_pending(&perm_body("c1")), NOW, &quiet_none);
        let d = h.on_ipc(&json!({"t":"approval","id":"p-1","action":"stop"}), NOW).unwrap();
        assert_eq!((d.behavior, d.choice.interrupt), ("deny", true));
        h.set_pending(parse_pending(&perm_body("c1")), NOW + 10_000, &quiet_none); // after the 4 s in which an answered request is not shown again
        let d = h.on_ipc(&json!({"t":"approval","id":"p-1","action":"ask"}), NOW + 10_000).unwrap();
        assert_eq!(d.behavior, "ask");
    }

    fn rich_body(session: &str) -> String {
        format!(
            r#"{{"permissions":[{{"id":"p-1","sessionId":"{session}","agent":"claude-code","tool":"Edit","summary":"/w/a.rs","kind":"permission","suggestions":["Yes, always allow Edit for this session"],
            "grants":[{{"id":"always","label":"Yes, always allow Edit for this session","suggestion":0}},{{"id":"bypass","label":"Allow, and stop asking"}},{{"id":"root","label":"x"}}],
            "preview":{{"kind":"diff","files":[{{"path":"/w/a.rs","name":"a.rs","adds":1,"dels":1,"isNew":false,"more":0,"lines":[{{"t":"-","n":3,"s":"old"}},{{"t":"+","n":3,"s":"new"}}]}}],"moreFiles":0}}}}]}}"#
        )
    }

    #[test]
    fn a_request_carries_its_grants_and_the_picture_of_the_call_to_the_card() {
        let list = parse_pending(&rich_body("c1"));
        assert_eq!(list[0].grants.iter().map(|g| (g.id.as_str(), g.suggestion)).collect::<Vec<_>>(), [("always", Some(0)), ("bypass", None)], "only the grants the island knows");
        let mut h = host();
        h.set_sessions(Some(&sessions_body(&waiting("c1"))), NOW, &quiet_none);
        h.set_pending(list, NOW + 1, &quiet_none);
        let st = h.state_json(NOW + 2, &Value::Null, true);
        let d = &st["cardRow"]["detail"];
        assert_eq!((d["view"]["kind"].as_str(), d["view"]["files"][0]["lines"][1]["s"].as_str()), (Some("diff"), Some("new")));
        assert_eq!((d["grants"][0]["id"].as_str(), d["grants"][1]["id"].as_str(), d["grants"].as_array().map(Vec::len)), (Some("always"), Some("bypass"), Some(2)));
        // a question has neither, a request without them (an older hook) has none
        let q = parse_pending(r#"{"permissions":[{"id":"q","kind":"question","grants":[{"id":"always"}],"preview":{"kind":"plan"},"questions":[{"question":"Which?","options":[{"label":"A"}]}]}]}"#);
        assert!(q[0].grants.is_empty() && q[0].preview.is_none());
        let old = parse_pending(&perm_body("c1"));
        assert!(old[0].grants.is_empty() && old[0].preview.is_none());
    }

    #[test]
    fn the_buttons_of_the_card_are_the_decisions_the_bridge_takes() {
        let ask = |action: &str, extra: Value| {
            let mut h = host();
            h.set_sessions(Some(&sessions_body(&waiting("c1"))), NOW, &quiet_none);
            h.set_pending(parse_pending(&rich_body("c1")), NOW, &quiet_none);
            let mut m = json!({"t": "approval", "id": "p-1", "action": action});
            m.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            h.on_ipc(&m, NOW + 1)
        };
        let once = ask("allow", json!({})).unwrap();
        assert_eq!((once.behavior, once.choice.grant, once.choice.suggestion, once.choice.interrupt), ("allow", None, None, false));
        let always = ask("grant", json!({"grant": "always"})).unwrap();
        assert_eq!((always.behavior, always.choice.grant.as_deref(), always.choice.suggestion), ("allow", Some("always"), None));
        let bypass = ask("grant", json!({"grant": "bypass"})).unwrap();
        assert_eq!((bypass.behavior, bypass.choice.grant.as_deref()), ("allow", Some("bypass")));
        let deny = ask("deny", json!({"grant": "bypass"})).unwrap();
        assert_eq!((deny.behavior, deny.choice.grant, deny.choice.interrupt), ("deny", None, false));
        assert_eq!(ask("grant", json!({"grant": "root"})), None, "a grant the island does not know is not a decision");
        assert_eq!(ask("grant", json!({})), None);
    }

    #[test]
    fn the_shortcuts_answer_only_the_request_on_the_card() {
        let mut h = host();
        assert!(h.approval_keys().is_empty(), "no card, no shortcuts");
        h.set_sessions(Some(&sessions_body(&waiting("c1"))), NOW, &quiet_none);
        h.set_pending(parse_pending(&rich_body("c1")), NOW, &quiet_none);
        assert_eq!(h.approval_keys(), vec!["allow", "deny", "always", "bypass"]);
        assert_eq!(h.approval_ipc("allow"), Some(json!({"t": "approval", "id": "p-1", "action": "allow"})));
        assert_eq!(h.approval_ipc("bypass"), Some(json!({"t": "approval", "id": "p-1", "action": "grant", "grant": "bypass"})));
        assert_eq!(h.approval_ipc("root"), None, "only a shown key answers");
        // an agent that offers a proposal but no grants: Always uses its first proposal, and there is no Bypass
        let plain = r#"{"permissions":[{"id":"p-2","sessionId":"c1","agent":"claude-code","tool":"Bash","summary":"ls","suggestions":["Yes, always allow Bash"]}]}"#;
        h.set_pending(parse_pending(plain), NOW + 1, &quiet_none);
        assert_eq!(h.approval_keys(), vec!["allow", "deny", "always"]);
        assert_eq!(h.approval_ipc("always"), Some(json!({"t": "approval", "id": "p-2", "action": "always", "index": 0})));
        assert_eq!(h.approval_ipc("bypass"), None);
        let d = h.on_ipc(&h.approval_ipc("deny").unwrap(), NOW + 2).unwrap();
        assert_eq!(d.behavior, "deny");
        assert!(h.approval_keys().is_empty(), "answered: the shortcuts are released");
    }

    #[test]
    fn two_requests_take_their_turns() {
        let mut h = host();
        let two = r#"{"permissions":[{"id":"a","sessionId":"s1","agent":"claude-code","tool":"Bash","summary":"ls"},{"id":"b","sessionId":"s2","agent":"claude-code","tool":"Edit","summary":"x.rs"}]}"#;
        h.set_sessions(Some(&sessions_body(&format!("{},{}", waiting("s1"), waiting("s2")))), NOW, &quiet_none);
        h.set_pending(parse_pending(two), NOW, &quiet_none);
        let first = h.coord.surface.session_id().map(str::to_string);
        assert_eq!(first.as_deref(), Some("s1"));
        h.on_ipc(&json!({"t":"approval","id":"a","action":"allow"}), NOW + 1);
        h.tick(NOW + 2, &quiet_none);
        assert_eq!(h.coord.surface.session_id(), Some("s2"), "the next request shows once the first is answered");
    }

    #[test]
    fn a_finished_task_opens_a_card_that_closes_by_itself() {
        let mut h = host();
        h.set_sessions(Some(&sessions_body(&completed("c1"))), NOW, &quiet_none);
        assert_eq!(h.coord.status, Status::Closed, "what was already true at the first look says nothing");
        h.set_sessions(Some(&sessions_body(&working("c1"))), NOW + 1_000, &quiet_none);
        h.set_sessions(Some(&sessions_body(&completed("c1"))), NOW + 2_000, &quiet_none);
        assert_eq!((h.coord.status, h.coord.surface.session_id()), (Status::Opened, Some("c1")));
        let st = h.state_json(NOW + 2_001, &Value::Null, true);
        assert_eq!(st["cardRow"]["detail"]["kind"], "completion");
        assert_eq!(st["cardRow"]["detail"]["message"], "All green.");
        assert!(!h.tick(NOW + 5_000, &quiet_none));
        assert!(h.tick(NOW + 2_000 + 10_000, &quiet_none), "after the card time it closes");
        assert_eq!(h.coord.status, Status::Closed);
        // the same finish is never announced twice
        h.set_sessions(Some(&sessions_body(&completed("c1"))), NOW + 20_000, &quiet_none);
        assert_eq!(h.coord.status, Status::Closed);
    }

    #[test]
    fn the_pointer_on_a_card_keeps_it_open() {
        let mut h = host();
        h.set_sessions(Some(&sessions_body(&working("c1"))), NOW, &quiet_none);
        h.set_sessions(Some(&sessions_body(&completed("c1"))), NOW + 1_000, &quiet_none);
        assert_eq!(h.coord.status, Status::Opened);
        h.on_ipc(&json!({"t":"pointer","inside":true}), NOW + 2_000);
        assert!(!h.tick(NOW + 1_000 + 11_000, &quiet_none), "the timer does not close a card the pointer is on");
        h.on_ipc(&json!({"t":"pointer","inside":false}), NOW + 20_000);
        assert_eq!(h.coord.status, Status::Closed, "leaving it closes it");
    }

    #[test]
    fn a_finished_task_in_front_of_its_terminal_says_nothing() {
        let mut h = host();
        h.set_sessions(Some(&sessions_body(&working("c1"))), NOW, &quiet_none);
        let quiet: HashSet<String> = ["c1".to_string()].into();
        h.set_sessions(Some(&sessions_body(&completed("c1"))), NOW + 1_000, &|_| quiet.clone());
        assert_eq!(h.coord.status, Status::Closed);
    }

    #[test]
    fn auto_expand_off_never_opens_by_itself() {
        let mut h = host();
        let mut prefs = IslandPrefs::default();
        prefs.auto_expand = false;
        h.configure(&prefs, false, true);
        h.set_sessions(Some(&sessions_body(&waiting("c1"))), NOW, &quiet_none);
        h.set_pending(parse_pending(&perm_body("c1")), NOW, &quiet_none);
        assert_eq!(h.coord.status, Status::Closed);
        h.boot(NOW);
        h.tick(NOW + 5_000, &quiet_none);
        assert_eq!(h.coord.status, Status::Closed, "nor does the boot animation");
        // the page can still open it: the state follows
        h.on_ipc(&json!({"t":"surface","open":true,"reason":"click"}), NOW + 6_000);
        assert_eq!(h.coord.status, Status::Opened);
    }

    #[test]
    fn the_boot_animation_opens_briefly() {
        let mut h = host();
        h.boot(NOW);
        assert!(!h.tick(NOW + 100, &quiet_none));
        assert!(h.tick(NOW + 600, &quiet_none));
        assert_eq!((h.coord.status, h.coord.reason), (Status::Opened, Some(OpenReason::Boot)));
        assert!(h.tick(NOW + 2_100, &quiet_none));
        assert_eq!(h.coord.status, Status::Closed);
    }

    #[test]
    fn hover_opens_and_leaving_closes_but_a_decision_in_waiting_keeps_it() {
        let mut h = host();
        h.configure(&IslandPrefs::default(), true, true);
        h.set_sessions(Some(&sessions_body(&waiting("c1"))), NOW, &quiet_none);
        h.on_ipc(&json!({"t":"surface","open":true,"reason":"hover"}), NOW);
        h.on_ipc(&json!({"t":"pointer","inside":true}), NOW);
        let st = h.state_json(NOW, &Value::Null, true);
        assert_eq!(st["block"], true, "keep open until I decide, with a session that needs an answer");
        h.on_ipc(&json!({"t":"pointer","inside":false}), NOW + 1);
        assert_eq!(h.coord.status, Status::Opened);
        h.on_ipc(&json!({"t":"surface","open":false}), NOW + 2);
        assert_eq!(h.coord.status, Status::Opened, "Esc and a click do not close it either");
        h.configure(&IslandPrefs::default(), false, true);
        h.on_ipc(&json!({"t":"pointer","inside":false}), NOW + 3);
        assert_eq!(h.coord.status, Status::Closed);
    }

    #[test]
    fn the_question_form_answers_every_question() {
        let mut h = host();
        h.set_sessions(Some(&sessions_body(&waiting("c1"))), NOW, &quiet_none);
        h.set_pending(parse_pending(&question_body("c1")), NOW, &quiet_none);
        assert_eq!(h.coord.surface.session_id(), Some("c1"));
        let ipc = |h: &mut Host, v: Value| h.on_ipc(&v, NOW + 1);
        assert_eq!(ipc(&mut h, json!({"t":"qform","id":"q-1","op":"submit"})), None, "nothing chosen yet");
        ipc(&mut h, json!({"t":"qform","id":"q-1","op":"toggle","q":"Which database?","label":"Postgres"}));
        ipc(&mut h, json!({"t":"qform","id":"q-1","op":"toggle","q":"Which extras?","label":"Auth"}));
        ipc(&mut h, json!({"t":"qform","id":"q-1","op":"toggle","q":"Which extras?","label":"Other"}));
        let st = h.state_json(NOW + 2, &Value::Null, true);
        assert_eq!(st["form"]["canSubmit"], false, "Other is picked but has no text yet");
        assert_eq!(st["form"]["picked"][1]["labels"], json!(["Auth", "Other"]));
        assert_eq!(st["rows"][0]["form"], st["form"], "the row of the question shows the same picks as its card");
        ipc(&mut h, json!({"t":"qform","id":"q-1","op":"freeform","q":"Which extras?","label":"Other","text":"metrics"}));
        let st = h.state_json(NOW + 3, &Value::Null, true);
        assert_eq!((st["form"]["canSubmit"].as_bool(), st["form"]["submitTitle"].as_str()), (Some(true), Some("Submit")));
        let d = ipc(&mut h, json!({"t":"qform","id":"q-1","op":"submit"})).unwrap();
        assert_eq!(d.behavior, "allow");
        assert_eq!(d.choice.answers, vec![("Which database?".to_string(), "Postgres".to_string()), ("Which extras?".to_string(), "Auth, metrics".to_string())]);
        assert_eq!(h.coord.status, Status::Closed);
    }

    #[test]
    fn a_typed_reply_answers_every_question() {
        let mut h = host();
        h.set_sessions(Some(&sessions_body(&waiting("c1"))), NOW, &quiet_none);
        h.set_pending(parse_pending(&question_body("c1")), NOW, &quiet_none);
        h.on_ipc(&json!({"t":"qform","id":"q-1","op":"typed","text":"  neither  "}), NOW);
        let d = h.on_ipc(&json!({"t":"qform","id":"q-1","op":"submit"}), NOW).unwrap();
        assert_eq!(d.choice.answers.iter().map(|a| a.1.as_str()).collect::<Vec<_>>(), ["neither", "neither"]);
    }

    #[test]
    fn the_state_has_rows_sections_overview_and_the_closed_island() {
        let mut h = host();
        let mut prefs = IslandPrefs::default();
        prefs.notch.session_group = waitplay_core::island_prefs::SessionGroup::State;
        prefs.notch.center_label = waitplay_core::island_prefs::CenterLabel::AgentAction;
        prefs.notch.right_slot = waitplay_core::island_prefs::RightSlot::Count;
        h.configure(&prefs, false, true);
        let old = format!(r#"{{"sessionId":"old","agent":"codex","status":"COMPLETED","lastEventAt":{},"cwd":"/w/old","pid":1,"claude":{{"lastMessage":"x"}}}}"#, NOW - 30 * 60_000);
        h.set_sessions(Some(&sessions_body(&format!("{},{},{}", claude_working(), waiting("w1"), old))), NOW, &quiet_none);
        let usage = json!({"claude": {"windows": [{"key":"fiveHour","used":23.5,"resetsAt": NOW + 3_600_000}, {"key":"sevenDay","used":91.0,"resetsAt":null}]}});
        let st = h.state_json(NOW, &usage, true);
        let ids: Vec<&str> = st["rows"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["w1", "c1", "old"], "waiting first, then running, then the old finished one");
        let titles: Vec<&str> = st["sections"].as_array().unwrap().iter().map(|s| s["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["island.section.needsApproval", "island.section.inProgress", "island.section.idle"]);
        let old_row = st["rows"].as_array().unwrap().iter().find(|r| r["id"] == "old").unwrap();
        assert_eq!((old_row["stale"].as_bool(), old_row["presence"].as_str()), (Some(true), Some("inactive")), "an old finished session folds");
        assert_eq!(st["overview"][0], json!({"id":"total","count":3}));
        assert_eq!(st["closed"]["mode"], "waiting");
        assert_eq!(st["closed"]["right"], json!({"kind":"count","n":3,"width": model::right_slot_width(&model::RightSlotContent::Count(3))}));
        assert_eq!(st["usage"]["left"][0]["windows"][1]["color"], "red");
        assert_eq!(st["card"], Value::Null);
        assert_eq!(st["hoverOpen"], true);
        assert_eq!(st["closed"]["act"], Value::Null, "no graphic is chosen: the closed island takes no room for one");
        assert_eq!(st["fx"], json!({"open":"spring","card":"blur","speed":1.0,"glow":"subtle","dotPulse":true,"shimmer":false,"needsGlow":false,"flash":false,"stagger":false,"tick":false}), "the defaults are what the island did before");
        let sessions_pane = h.rows_json(NOW);
        assert_eq!(sessions_pane.len(), 3);
    }

    /// The graphic of the state the island is in is what the page draws and what the geometry makes room for; the animation choices follow the
    /// profile the island is on (a notch here, a pill elsewhere).
    #[test]
    fn the_state_carries_the_animation_choices_of_the_profile() {
        let mut prefs = IslandPrefs::default();
        prefs.apply_patch(&json!({"notch": {"activityRunning": "comet", "activityWaiting": "pulseRing", "openAnimation": "bouncy", "animationSpeed": 150, "glow": "vivid", "rowShimmer": true, "dotPulse": false},
                                  "pill": {"activityRunning": "typing"}}));
        let mut h = host();
        h.configure(&prefs, false, true);
        h.set_sessions(Some(&sessions_body(&claude_working())), NOW, &quiet_none);
        let st = h.state_json(NOW, &Value::Null, true);
        assert_eq!(st["closed"]["act"], json!({"kind":"comet","mode":"running","width": ACTIVITY_WIDTH}));
        assert_eq!((st["fx"]["open"].as_str(), st["fx"]["speed"].as_f64(), st["fx"]["glow"].as_str()), (Some("bouncy"), Some(1.5), Some("vivid")));
        assert_eq!((st["fx"]["shimmer"].as_bool(), st["fx"]["dotPulse"].as_bool()), (Some(true), Some(false)));
        h.set_sessions(Some(&sessions_body(&format!("{},{}", claude_working(), waiting("w1")))), NOW, &quiet_none);
        assert_eq!(h.state_json(NOW, &Value::Null, true)["closed"]["act"]["kind"], "pulseRing", "waiting beats running");
        h.set_sessions(Some(&sessions_body("")), NOW, &quiet_none);
        assert_eq!(h.state_json(NOW, &Value::Null, true)["closed"]["act"], Value::Null, "idle has none chosen");
        h.configure(&prefs, false, false);
        h.set_sessions(Some(&sessions_body(&claude_working())), NOW, &quiet_none);
        let st = h.state_json(NOW, &Value::Null, true);
        assert_eq!((st["closed"]["act"]["kind"].as_str(), st["fx"]["open"].as_str()), (Some("typing"), Some("spring")), "the floating pill has its own choices");
    }

    #[test]
    fn a_prompt_inside_the_ide_opens_a_card_and_closes_it_when_answered() {
        let mut h = host();
        h.set_sessions(Some(&sessions_body(&waiting("g1"))), NOW, &quiet_none);
        assert_eq!(h.coord.surface.session_id(), None, "nothing is announced before the prompt has been read");
        h.set_external(HashMap::from([("g1".to_string(), "Allow run ls?".to_string())]), NOW + 1, &quiet_none);
        assert_eq!((h.coord.status, h.coord.surface.session_id()), (Status::Opened, Some("g1")));
        let st = h.state_json(NOW + 1, &Value::Null, true);
        assert_eq!((st["cardRow"]["phase"].as_str(), st["cardRow"]["detail"]["kind"].as_str()), (Some("approval"), Some("approval")));
        // answered in the IDE: the prompt is gone and so is the card
        h.set_external(HashMap::new(), NOW + 2, &quiet_none);
        assert_eq!(h.coord.surface.session_id(), None);
    }

    #[test]
    fn sessions_in_one_terminal_are_one_row() {
        let a = format!(r#"{{"sessionId":"a","agent":"claude-code","status":"WORKING","lastEventAt":{n},"currentTaskStartedAt":{n},"tty":"/dev/ttys001","pid":4}}"#, n = NOW - 100);
        let b = format!(r#"{{"sessionId":"b","agent":"claude-code","status":"IDLE","discovered":true,"lastEventAt":{n},"tty":"/dev/ttys001","pid":4}}"#, n = NOW - 100);
        let snap = build(&sessions_body(&format!("{},{}", a, b)), &[], &HashSet::new(), NOW, Os::Mac).unwrap();
        let (listed, overflow) = model::session_buckets(&snap.sessions, NOW, Some(300_000));
        assert_eq!((listed.len(), overflow.len()), (1, 1));
        assert_eq!(snap.sessions[listed[0]].id, "a");
    }

    #[test]
    fn debug_scenarios_show_made_up_sessions_and_end() {
        let mut h = host();
        let mut prefs = IslandPrefs::default();
        prefs.debug_tools = true;
        h.configure(&prefs, false, true);
        h.on_ipc(&json!({"t":"debug","scenario":"approvalCard"}), NOW);
        assert_eq!((h.coord.status, h.coord.surface.session_id()), (Status::Opened, Some("session-approval")));
        let st = h.state_json(NOW, &Value::Null, true);
        assert_eq!(st["cardRow"]["detail"]["kind"], "approval");
        assert_eq!(st["debug"], "approvalCard");
        let d = h.on_ipc(&json!({"t":"approval","id":"debug-approval","action":"allow"}), NOW).unwrap();
        assert!(d.demo, "nothing of a made-up card goes to the bridge");
        h.on_ipc(&json!({"t":"debug","scenario":"questionCard"}), NOW);
        assert_eq!(h.state_json(NOW, &Value::Null, true)["cardRow"]["detail"]["kind"], "question");
        h.on_ipc(&json!({"t":"debug","scenario":"longCompletionCard"}), NOW);
        assert_eq!(h.state_json(NOW, &Value::Null, true)["cardRow"]["detail"]["kind"], "completion");
        h.on_ipc(&json!({"t":"debug","scenario":"sessionList"}), NOW);
        assert_eq!(h.state_json(NOW, &Value::Null, true)["rows"].as_array().unwrap().len(), 9);
        h.configure(&IslandPrefs::default(), false, true);
        assert_eq!((h.debug_scenario(), h.coord.status), (None, Status::Closed), "turning the debug tools off ends the scenario");
        h.on_ipc(&json!({"t":"debug","scenario":"closed"}), NOW);
        assert_eq!(h.debug_scenario(), None, "and the page cannot start one without them");
    }

    #[test]
    fn show_all_and_opening_a_card_from_the_list() {
        let mut h = host();
        h.set_sessions(Some(&sessions_body(&format!("{},{}", waiting("w1"), working("c1")))), NOW, &quiet_none);
        h.set_pending(parse_pending(&perm_body("w1")), NOW, &quiet_none);
        assert_eq!(h.coord.surface.session_id(), Some("w1"));
        h.on_ipc(&json!({"t":"showAll"}), NOW + 1);
        assert_eq!(h.coord.surface.session_id(), Some("w1"), "a pending request stays in front");
        h.on_ipc(&json!({"t":"surface","open":false}), NOW + 2);
        h.on_ipc(&json!({"t":"surface","open":true,"reason":"click"}), NOW + 3);
        assert_eq!(h.coord.surface.session_id(), None);
        h.on_ipc(&json!({"t":"openCard","id":"w1"}), NOW + 4);
        assert_eq!(h.coord.surface.session_id(), Some("w1"));
        h.on_ipc(&json!({"t":"openCard","id":"c1"}), NOW + 5);
        assert_eq!(h.coord.surface.session_id(), Some("w1"), "a running session has no card");
    }
}

#[cfg(test)]
mod scenario_name_tests {
    use super::*;

    #[test]
    fn a_harness_names_a_scenario_in_any_case() {
        assert_eq!(Scenario::from_name("approvalCard"), Some(Scenario::ApprovalCard));
        assert_eq!(Scenario::from_name("APPROVAL_CARD"), Some(Scenario::ApprovalCard));
        assert_eq!(Scenario::from_name("long-completion-card"), Some(Scenario::LongCompletionCard));
        assert_eq!(Scenario::from_name("closed"), Some(Scenario::Closed));
        assert_eq!(Scenario::from_name("nope"), None);
        assert_eq!(Scenario::from_name(""), None);
    }
}
