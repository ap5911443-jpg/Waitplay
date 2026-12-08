//! Approve / deny requests and questions from agents (Claude Code's `PermissionRequest` hook).
//!
//! The hook posts the request and then waits, polling for the decision; the widget lists the pending requests and posts the user's
//! choice. A request is either a plain permission (allow / deny / ask in the terminal, and for Claude Code possibly one of the agent's
//! own suggested "always allow" rules) or a question with options (one or several questions, one or several answers each), in which
//! case "allow" must carry the answers. Nothing here is persisted: a request lives for a few minutes at most, and a hook that gets no
//! answer lets the agent show its own prompt, so losing one is never worse than not having this feature.
//!
//! A hook that is gone (the agent was answered in its terminal and killed the hook, or crashed) stops polling; its request is withdrawn
//! after a few seconds instead of staying on the island until it expires (Open Island's "Hook process disconnected").

use serde::Serialize;
use serde_json::Value;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use waitplay_core::client::Choice;
use waitplay_core::now_ms;

const MAX_PENDING: usize = 16;
/// A request nobody answered is dropped after this long (the hook gives up before).
const TTL_MS: i64 = 6 * 60 * 1000;
/// The widget counts as listening for this long after it last asked for the list; a hook does not wait for a widget that is not.
const RESPONDER_FRESH: Duration = Duration::from_secs(6);
/// A hook that has not asked for its decision for this long is gone (it polls four times a second; a request that was never polled
/// gets the same grace after it was created).
const HOOK_SILENT: Duration = Duration::from_secs(6);
const MAX_FIELD: usize = 300;
/// A question carries at most this many options, each at most [`MAX_OPTION`] characters long.
const MAX_OPTIONS: usize = 6;
const MAX_OPTION: usize = 80;
/// Claude Code asks at most four questions at a time.
const MAX_QUESTIONS: usize = 4;
/// Suggested rules offered with a permission.
const MAX_SUGGESTIONS: usize = 4;
/// What a request can be allowed with besides plain "allow" (`always`, `bypass`).
const GRANT_IDS: [&str; 2] = ["always", "bypass"];
/// The picture of a tool call (`preview`) is dropped when it is bigger than this once serialized.
const MAX_PREVIEW: usize = 48 * 1024;
const MAX_ANSWER: usize = 400;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

/// One question of a request, as the island shows it.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub question: String,
    pub header: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

/// One way to allow a permission besides plain "allow": `id` is `always` or `bypass`, `label` the words of its button, `suggestion` the
/// agent's own proposal it is (an index into [`Request::suggestions`]), when it is one.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Grant {
    pub id: String,
    pub label: String,
    pub suggestion: Option<usize>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub id: String,
    pub session_id: String,
    pub agent: String,
    pub tool: String,
    /// What the agent wants to do, shortened: the shell command, the file to edit.
    pub summary: String,
    /// "permission" (allow / deny) or "question" (pick from `options` / answer each of `questions`).
    pub kind: String,
    /// The question asked; empty for a permission and for a request with several questions.
    pub question: String,
    /// The answers offered to a single single-choice question; empty otherwise.
    pub options: Vec<String>,
    /// Every question of the request (also the single one); empty for a permission.
    pub questions: Vec<Question>,
    /// The agent's own proposals ("Yes, always allow Bash for this session"), by label; the user picks one by its index.
    pub suggestions: Vec<String>,
    /// What the agent can do with an allowance beyond "allow once"; empty for an agent that only allows or denies.
    pub grants: Vec<Grant>,
    /// A picture of the tool call (`kind`: diff, command, plan, fields), built by the hook (`island_model::preview`).
    pub preview: Option<Value>,
    pub created_at: i64,
    #[serde(skip)]
    corr: String,
    #[serde(skip)]
    created: Instant,
    #[serde(skip)]
    last_poll: Option<Instant>,
    #[serde(skip)]
    decision: Option<String>,
    #[serde(skip)]
    chosen: Choice,
}

/// What a hook asks the user. A request with no usable option is a plain permission whatever `kind` says.
#[derive(Default)]
pub struct NewRequest<'a> {
    pub session_id: &'a str,
    pub agent: &'a str,
    pub tool: &'a str,
    pub summary: &'a str,
    pub kind: &'a str,
    pub question: &'a str,
    pub options: Vec<String>,
    pub questions: Vec<Question>,
    pub suggestions: Vec<String>,
    pub grants: Vec<Grant>,
    pub preview: Option<Value>,
    /// Identifies the tool call (tool and input), so that finishing exactly that call withdraws exactly this request.
    pub corr: &'a str,
}

/// What a polling hook is told.
#[derive(Debug, PartialEq)]
pub enum Decision {
    Pending,
    /// "allow", "deny" or "ask" (the user wants the agent's own prompt), and what was chosen with it.
    Decided(String, Choice),
    /// Unknown, expired, cancelled because the user answered in the terminal, or its hook is gone.
    Gone,
}

#[derive(Default)]
struct Inner {
    items: Vec<Request>,
    responder_seen: Option<Instant>,
    counter: u64,
}

/// What an observer (the phone relay) is told about the life of a request. `Resolved` covers every way a request stops waiting: the
/// user decided, the agent went on, the turn or session ended, it expired or its hook is gone.
#[derive(Clone, Debug)]
pub enum PermissionEvent {
    Created(Request),
    Resolved { id: String, session_id: String },
}

pub type PermissionObserver = Arc<dyn Fn(&PermissionEvent) + Send + Sync>;

/// `(id, session_id)` of an undecided request that stopped waiting.
type Gone = (String, String);

#[derive(Default)]
pub struct Permissions {
    inner: Mutex<Inner>,
    observers: Mutex<Vec<PermissionObserver>>,
}

fn clip(s: &str) -> String {
    s.chars().take(MAX_FIELD).collect()
}

fn clip_option(s: &str) -> String {
    s.chars().take(MAX_OPTION).collect()
}

/// The questions a request may carry: at most [`MAX_QUESTIONS`], each with 1..=[`MAX_OPTIONS`] non-blank options. A question that does
/// not fit makes the whole request a plain permission (the island never shows half of what was asked).
fn clean_questions(list: &[Question]) -> Vec<Question> {
    if list.is_empty() || list.len() > MAX_QUESTIONS {
        return Vec::new();
    }
    let mut out = Vec::new();
    for q in list {
        let options: Vec<QuestionOption> = q
            .options
            .iter()
            .map(|o| QuestionOption { label: clip_option(&o.label), description: clip(&o.description) })
            .filter(|o| !o.label.trim().is_empty())
            .take(MAX_OPTIONS)
            .collect();
        let question = clip(&q.question);
        if options.is_empty() || question.trim().is_empty() {
            return Vec::new();
        }
        out.push(Question { question, header: q.header.chars().take(40).collect(), options, multi_select: q.multi_select });
    }
    // two questions with the same text could not be told apart in the answer
    let mut texts: Vec<&str> = out.iter().map(|q| q.question.as_str()).collect();
    texts.sort_unstable();
    texts.dedup();
    if texts.len() != out.len() {
        return Vec::new();
    }
    out
}

/// The grants a permission offers: only `always` and `bypass`, each once, with a label (a missing one is the id) and, when it stands
/// for one of the `suggestions` (there are `known` of them), that index.
fn clean_grants(list: &[Grant], known: usize) -> Vec<Grant> {
    let mut out: Vec<Grant> = Vec::new();
    for g in list {
        if !GRANT_IDS.contains(&g.id.as_str()) || out.iter().any(|x| x.id == g.id) {
            continue;
        }
        let label = clip(&g.label);
        out.push(Grant { id: g.id.clone(), label: if label.trim().is_empty() { g.id.clone() } else { label }, suggestion: g.suggestion.filter(|&i| i < known) });
    }
    out
}

/// The picture of the call, when it has the shape the island draws (an object that says its `kind`) and is not too big.
fn clean_preview(preview: Option<&Value>) -> Option<Value> {
    let v = preview.filter(|v| v.get("kind").is_some_and(Value::is_string))?;
    (v.to_string().len() <= MAX_PREVIEW).then(|| v.clone())
}

impl Permissions {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drops what expired; returns the undecided requests among it (a decided one was announced when it was decided).
    fn expire(inner: &mut Inner, now: i64, at: Instant) -> Vec<Gone> {
        Self::take_where(&mut inner.items, |r| !(now - r.created_at <= TTL_MS && r.alive(at)))
    }

    /// Removes the requests `gone` selects; returns the undecided ones among them.
    fn take_where(items: &mut Vec<Request>, gone: impl Fn(&Request) -> bool) -> Vec<Gone> {
        let mut out = Vec::new();
        items.retain(|r| {
            if !gone(r) {
                return true;
            }
            if r.decision.is_none() {
                out.push((r.id.clone(), r.session_id.clone()));
            }
            false
        });
        out
    }

    /// Registers an observer of [`PermissionEvent`]s. It is called after the internal lock is released, on the thread that caused the
    /// event, and must not block.
    pub fn subscribe(&self, observer: PermissionObserver) {
        self.observers.lock().unwrap_or_else(|e| e.into_inner()).push(observer);
    }

    fn emit(&self, event: &PermissionEvent) {
        let observers: Vec<PermissionObserver> = self.observers.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for observer in observers {
            observer(event);
        }
    }

    fn emit_gone(&self, gone: Vec<Gone>) {
        for (id, session_id) in gone {
            self.emit(&PermissionEvent::Resolved { id, session_id });
        }
    }

    /// The requests still waiting, like [`Permissions::pending`] but without counting as a widget asking: for observers.
    pub fn peek(&self) -> Vec<Request> {
        let mut g = self.lock();
        let gone = Self::expire(&mut g, now_ms(), Instant::now());
        let out = g.items.iter().filter(|r| r.decision.is_none()).cloned().collect();
        drop(g);
        self.emit_gone(gone);
        out
    }

    /// Whether a widget asked for the list a moment ago.
    pub fn responder_present(&self) -> bool {
        self.lock().responder_seen.is_some_and(|t| t.elapsed() <= RESPONDER_FRESH)
    }

    /// Adds a request; `None` when too many are waiting.
    pub fn create(&self, new: NewRequest) -> Option<String> {
        let now = now_ms();
        let at = Instant::now();
        let mut g = self.lock();
        let gone = Self::expire(&mut g, now, at);
        if g.items.len() >= MAX_PENDING {
            drop(g);
            self.emit_gone(gone);
            return None;
        }
        // old single-question shape (`kind` + `question` + `options`) and the structured one (`questions`) are both accepted
        let mut questions = if new.kind == "question" { clean_questions(&new.questions) } else { Vec::new() };
        if questions.is_empty() && new.kind == "question" {
            let options: Vec<QuestionOption> = new.options.iter().map(|o| clip_option(o)).filter(|o| !o.trim().is_empty()).take(MAX_OPTIONS).map(|label| QuestionOption { label, description: String::new() }).collect();
            if !options.is_empty() {
                questions = vec![Question { question: clip(new.question), header: String::new(), options, multi_select: false }];
            }
        }
        let (kind, question, options) = match questions.as_slice() {
            [] => ("permission", String::new(), Vec::new()),
            [q] if !q.multi_select => ("question", q.question.clone(), q.options.iter().map(|o| o.label.clone()).collect()),
            _ => ("question", String::new(), Vec::new()),
        };
        let suggestions: Vec<String> = if kind == "permission" { new.suggestions.iter().map(|s| clip(s)).filter(|s| !s.trim().is_empty()).take(MAX_SUGGESTIONS).collect() } else { Vec::new() };
        let (grants, preview) = if kind == "permission" { (clean_grants(&new.grants, suggestions.len()), clean_preview(new.preview.as_ref())) } else { (Vec::new(), None) };
        g.counter += 1;
        let id = format!("p{}-{}", now, g.counter);
        g.items.push(Request {
            id: id.clone(),
            session_id: clip(new.session_id),
            agent: clip(new.agent),
            tool: clip(new.tool),
            summary: clip(new.summary),
            kind: kind.to_string(),
            question,
            options,
            questions,
            suggestions,
            grants,
            preview,
            created_at: now,
            corr: new.corr.chars().take(80).collect(),
            created: at,
            last_poll: None,
            decision: None,
            chosen: Choice::default(),
        });
        let created = g.items.last().cloned();
        drop(g);
        self.emit_gone(gone);
        if let Some(r) = created {
            self.emit(&PermissionEvent::Created(r));
        }
        Some(id)
    }

    /// The requests still waiting for an answer, oldest first. Asking is what makes the widget "present".
    pub fn pending(&self) -> Vec<Request> {
        self.pending_at(Instant::now())
    }

    fn pending_at(&self, at: Instant) -> Vec<Request> {
        let mut g = self.lock();
        g.responder_seen = Some(at);
        let gone = Self::expire(&mut g, now_ms(), at);
        let out = g.items.iter().filter(|r| r.decision.is_none()).cloned().collect();
        drop(g);
        self.emit_gone(gone);
        out
    }

    /// A hook's poll. A decision is handed out once and the request is removed with it.
    pub fn take_decision(&self, id: &str) -> Decision {
        let at = Instant::now();
        let mut g = self.lock();
        let gone = Self::expire(&mut g, now_ms(), at);
        let decision = match g.items.iter().position(|r| r.id == id) {
            None => Decision::Gone,
            Some(i) => {
                g.items[i].last_poll = Some(at);
                match g.items[i].decision.clone() {
                    None => Decision::Pending,
                    Some(d) => {
                        let chosen = g.items[i].chosen.clone();
                        g.items.remove(i);
                        Decision::Decided(d, chosen)
                    }
                }
            }
        };
        drop(g);
        self.emit_gone(gone);
        decision
    }

    /// The user's choice with only an answer (a question's option). See [`Permissions::decide_with`].
    pub fn decide(&self, id: &str, behavior: &str, answer: Option<&str>) -> bool {
        self.decide_with(id, behavior, &Choice { answer: answer.map(str::to_string), ..Default::default() })
    }

    /// The user's choice. `false` when the request is unknown, already answered, the choice is not one of the three, or it does not fit
    /// the request: for a question "allow" needs the answer to every question (`answers`, free text allowed: Claude adds "Other"), or for
    /// a single-choice question one of its offered options (`answer`); a suggestion must exist; only a denial can interrupt. What does
    /// not apply to the request (an answer to a plain permission) is dropped.
    pub fn decide_with(&self, id: &str, behavior: &str, choice: &Choice) -> bool {
        if !matches!(behavior, "allow" | "deny" | "ask") {
            return false;
        }
        // a request that has expired (its hook is gone) cannot be answered any more: purge first, so Allow is not reported as done
        let gone = {
            let mut g = self.lock();
            Self::expire(&mut g, now_ms(), Instant::now())
        };
        self.emit_gone(gone);
        let mut g = self.lock();
        let Some(r) = g.items.iter_mut().find(|r| r.id == id && r.decision.is_none()) else { return false };
        let mut chosen = Choice::default();
        if r.kind == "question" && behavior == "allow" {
            if !choice.answers.is_empty() {
                // every question answered once, nothing else
                let mut answers: Vec<(String, String)> = Vec::new();
                for q in &r.questions {
                    match choice.answers.iter().find(|(text, _)| *text == q.question) {
                        Some((_, a)) if !a.trim().is_empty() => answers.push((q.question.clone(), a.chars().take(MAX_ANSWER).collect())),
                        _ => return false,
                    }
                }
                if choice.answers.len() != answers.len() {
                    return false;
                }
                chosen.answers = answers;
            } else {
                match choice.answer.as_deref().and_then(|a| r.options.iter().find(|o| o.as_str() == a)) {
                    Some(option) => {
                        chosen.answer = Some(option.clone());
                        chosen.answers = vec![(r.question.clone(), option.clone())];
                    }
                    None => return false,
                }
            }
        } else if r.kind == "permission" && behavior == "allow" {
            if let Some(i) = choice.suggestion {
                if i >= r.suggestions.len() {
                    return false;
                }
                chosen.suggestion = Some(i);
            }
            if let Some(g) = choice.grant.as_deref() {
                if !r.grants.iter().any(|x| x.id == g) {
                    return false;
                }
                chosen.grant = Some(g.to_string());
            }
        } else if behavior == "deny" {
            chosen.interrupt = choice.interrupt;
        }
        r.decision = Some(behavior.to_string());
        r.chosen = chosen;
        let event = PermissionEvent::Resolved { id: r.id.clone(), session_id: r.session_id.clone() };
        drop(g);
        self.emit(&event);
        true
    }

    /// The agent went on with that tool, so the question was answered somewhere else (in its own terminal): drop it.
    pub fn cancel_tool(&self, session_id: &str, tool: &str) {
        // an answered request waits for its hook's next poll: a late event of the same tool must not take the answer away
        let gone = Self::take_where(&mut self.lock().items, |r| r.session_id == session_id && r.tool == tool && r.decision.is_none());
        self.emit_gone(gone);
    }

    /// The agent went on with exactly this tool call (same tool, same input): drop the request that was about it. Requests that were
    /// made without an identity are matched by tool name like [`Permissions::cancel_tool`] does.
    pub fn cancel_call(&self, session_id: &str, tool: &str, corr: &str) {
        let gone = Self::take_where(&mut self.lock().items, |r| {
            r.decision.is_none() && r.session_id == session_id && if r.corr.is_empty() || corr.is_empty() { r.tool == tool } else { r.corr == corr }
        });
        self.emit_gone(gone);
    }

    /// The turn or the session is over: nothing of it can still be waiting.
    pub fn cancel_session(&self, session_id: &str) {
        let gone = Self::take_where(&mut self.lock().items, |r| r.session_id == session_id);
        self.emit_gone(gone);
    }
}

impl Request {
    /// A hook that has not polled for [`HOOK_SILENT`] is gone. An answered request is kept for its last poll.
    fn alive(&self, at: Instant) -> bool {
        at.saturating_duration_since(self.last_poll.unwrap_or(self.created)) <= HOOK_SILENT
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decided(behavior: &str) -> Decision {
        Decision::Decided(behavior.into(), Choice::default())
    }

    fn perm(p: &Permissions, session: &str, tool: &str, summary: &str) -> Option<String> {
        p.create(NewRequest { session_id: session, agent: "claude-code", tool, summary, ..Default::default() })
    }

    fn ask(p: &Permissions, options: &[&str]) -> String {
        p.create(NewRequest { session_id: "s", agent: "claude-code", tool: "AskUserQuestion", kind: "question", question: "Which one?", options: options.iter().map(|o| o.to_string()).collect(), ..Default::default() }).unwrap()
    }

    fn q(text: &str, options: &[&str], multi: bool) -> Question {
        Question { question: text.into(), header: "H".into(), options: options.iter().map(|o| QuestionOption { label: o.to_string(), description: String::new() }).collect(), multi_select: multi }
    }

    fn ask_many(p: &Permissions, questions: Vec<Question>) -> String {
        p.create(NewRequest { session_id: "s", agent: "claude-code", tool: "AskUserQuestion", kind: "question", questions, ..Default::default() }).unwrap()
    }

    #[test]
    fn a_request_is_answered_once_and_then_gone() {
        let p = Permissions::default();
        let id = perm(&p, "s1", "Bash", "rm -rf build").unwrap();
        assert_eq!(p.take_decision(&id), Decision::Pending);
        assert_eq!(p.pending().len(), 1);
        assert!(p.decide(&id, "allow", None));
        assert!(!p.decide(&id, "deny", None), "the first answer stands");
        assert!(p.pending().is_empty(), "an answered request is not listed again");
        assert_eq!(p.take_decision(&id), decided("allow"));
        assert_eq!(p.take_decision(&id), Decision::Gone);
    }

    #[test]
    fn only_the_three_choices_are_accepted() {
        let p = Permissions::default();
        let id = perm(&p, "s", "Bash", "x").unwrap();
        assert!(!p.decide(&id, "yes", None));
        assert!(!p.decide("nope", "allow", None));
        assert!(p.decide(&id, "ask", None));
    }

    #[test]
    fn answering_in_the_terminal_withdraws_the_request() {
        let p = Permissions::default();
        let a = perm(&p, "s1", "Bash", "ls").unwrap();
        let _b = perm(&p, "s1", "Edit", "a.rs").unwrap();
        p.cancel_tool("s1", "Bash");
        assert_eq!(p.take_decision(&a), Decision::Gone);
        assert_eq!(p.pending().len(), 1, "another tool's request stays");
        p.cancel_session("s1");
        assert!(p.pending().is_empty());
    }

    #[test]
    fn finishing_one_call_withdraws_only_the_request_about_that_call() {
        let p = Permissions::default();
        let mk = |corr: &str| p.create(NewRequest { session_id: "s", agent: "claude-code", tool: "Bash", corr, ..Default::default() }).unwrap();
        let (a, b) = (mk("aaa"), mk("bbb"));
        p.cancel_call("s", "Bash", "aaa");
        assert_eq!(p.take_decision(&a), Decision::Gone);
        assert_eq!(p.take_decision(&b), Decision::Pending, "a parallel call of the same tool keeps its request");
        // without an identity on either side the tool name decides
        p.cancel_call("s", "Bash", "");
        assert_eq!(p.take_decision(&b), Decision::Gone);
        let c = perm(&p, "s", "Edit", "x").unwrap();
        p.cancel_call("s", "Edit", "zzz");
        assert_eq!(p.take_decision(&c), Decision::Gone);
    }

    #[test]
    fn the_widget_is_present_only_after_it_asked_and_the_queue_is_bounded() {
        let p = Permissions::default();
        assert!(!p.responder_present());
        p.pending();
        assert!(p.responder_present());
        for i in 0..MAX_PENDING {
            assert!(perm(&p, "s", "Bash", &i.to_string()).is_some());
        }
        assert!(perm(&p, "s", "Bash", "one too many").is_none());
        let long = "x".repeat(1000);
        let p2 = Permissions::default();
        perm(&p2, "s", "Bash", &long).unwrap();
        assert_eq!(p2.pending()[0].summary.chars().count(), MAX_FIELD);
    }

    #[test]
    fn a_request_whose_hook_went_away_is_withdrawn() {
        let p = Permissions::default();
        let id = perm(&p, "s", "Bash", "ls").unwrap();
        let other = perm(&p, "s", "Edit", "a").unwrap();
        assert_eq!(p.take_decision(&id), Decision::Pending);
        // the hook polls; the island sees both
        assert_eq!(p.pending().len(), 2);
        // seven seconds later nobody has polled: the hooks are gone
        let later = Instant::now() + HOOK_SILENT + Duration::from_secs(1);
        assert!(p.pending_at(later).is_empty());
        assert_eq!(p.take_decision(&id), Decision::Gone);
        assert_eq!(p.take_decision(&other), Decision::Gone);
    }

    #[test]
    fn a_polling_hook_keeps_its_request_alive() {
        let p = Permissions::default();
        let id = perm(&p, "s", "Bash", "ls").unwrap();
        {
            // polled a moment ago, a long time after it was created
            let mut g = p.lock();
            g.items[0].created = Instant::now() - Duration::from_secs(120);
            g.items[0].last_poll = Some(Instant::now() - Duration::from_secs(1));
        }
        assert_eq!(p.pending().len(), 1);
        assert_eq!(p.take_decision(&id), Decision::Pending);
    }

    #[test]
    fn a_question_is_listed_with_its_options_and_needs_one_of_them_to_be_allowed() {
        let p = Permissions::default();
        let id = ask(&p, &["Red", "Green", "Blue"]);
        let listed = p.pending();
        assert_eq!((listed[0].kind.as_str(), listed[0].question.as_str()), ("question", "Which one?"));
        assert_eq!(listed[0].options, vec!["Red", "Green", "Blue"]);
        assert_eq!(listed[0].questions.len(), 1, "the structured form is always there");
        assert!(!p.decide(&id, "allow", None), "a question is not allowed without an answer");
        assert!(!p.decide(&id, "allow", Some("Purple")), "an answer that was not offered is refused");
        assert!(!p.decide(&id, "allow", Some("green")), "options match exactly");
        assert_eq!(p.take_decision(&id), Decision::Pending, "refused answers leave the question waiting");
        assert!(p.decide(&id, "allow", Some("Green")));
        assert!(!p.decide(&id, "allow", Some("Red")), "the first answer stands");
        match p.take_decision(&id) {
            Decision::Decided(d, c) => {
                assert_eq!(d, "allow");
                assert_eq!(c.answer.as_deref(), Some("Green"));
                assert_eq!(c.answers, vec![("Which one?".to_string(), "Green".to_string())]);
            }
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn several_questions_are_answered_together_and_free_text_is_allowed() {
        let p = Permissions::default();
        let id = ask_many(&p, vec![q("DB?", &["Postgres", "SQLite"], false), q("Extras?", &["Auth", "Logs"], true)]);
        let listed = &p.pending()[0];
        assert_eq!((listed.kind.as_str(), listed.question.as_str(), listed.options.len()), ("question", "", 0), "no single-question shortcut");
        assert_eq!(listed.questions.len(), 2);
        let ans = |pairs: &[(&str, &str)]| Choice { answers: pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), ..Default::default() };
        assert!(!p.decide_with(&id, "allow", &ans(&[("DB?", "SQLite")])), "every question needs an answer");
        assert!(!p.decide_with(&id, "allow", &ans(&[("DB?", "SQLite"), ("Extras?", "  ")])), "a blank answer is no answer");
        assert!(!p.decide_with(&id, "allow", &ans(&[("DB?", "SQLite"), ("Extras?", "Auth"), ("Other?", "x")])), "no stranger's question");
        assert!(!p.decide_with(&id, "allow", &ans(&[("DB?", "SQLite"), ("Nope?", "Auth")])));
        assert_eq!(p.take_decision(&id), Decision::Pending);
        assert!(p.decide_with(&id, "allow", &ans(&[("Extras?", "Auth, Logs"), ("DB?", "my own database")])), "free text is Claude's 'Other'");
        match p.take_decision(&id) {
            Decision::Decided(d, c) => {
                assert_eq!(d, "allow");
                assert_eq!(c.answers, vec![("DB?".to_string(), "my own database".to_string()), ("Extras?".to_string(), "Auth, Logs".to_string())], "in the order asked");
            }
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn questions_that_do_not_fit_make_a_plain_permission() {
        let p = Permissions::default();
        for questions in [
            (0..5).map(|i| q(&format!("q{}", i), &["a"], false)).collect::<Vec<_>>(),
            vec![q("same", &["a"], false), q("same", &["b"], false)],
            vec![q("ok", &["a"], false), q("no options", &[], false)],
            vec![q("  ", &["a"], false)],
        ] {
            ask_many(&p, questions);
        }
        assert!(p.pending().iter().all(|r| r.kind == "permission" && r.questions.is_empty()));
        // a multi-select question travels in the structured form only
        ask_many(&p, vec![q("pick", &["a", "b"], true)]);
        let r = p.pending().pop().unwrap();
        assert_eq!((r.kind.as_str(), r.question.as_str(), r.options.len(), r.questions.len()), ("question", "", 0, 1));
    }

    #[test]
    fn a_question_can_still_be_left_to_the_terminal_and_a_permission_drops_an_answer() {
        let p = Permissions::default();
        let qid = ask(&p, &["A", "B"]);
        assert!(p.decide(&qid, "ask", None));
        assert_eq!(p.take_decision(&qid), decided("ask"));
        let b = perm(&p, "s", "Bash", "ls").unwrap();
        assert!(p.decide(&b, "allow", Some("whatever")));
        assert_eq!(p.take_decision(&b), decided("allow"));
    }

    #[test]
    fn a_suggested_rule_is_picked_by_index_and_only_denials_can_interrupt() {
        let p = Permissions::default();
        let id = p.create(NewRequest { session_id: "s", agent: "claude-code", tool: "Bash", suggestions: vec!["Yes, always allow Bash".into(), " ".into(), "Yes, and bypass permissions".into()], ..Default::default() }).unwrap();
        assert_eq!(p.pending()[0].suggestions, vec!["Yes, always allow Bash", "Yes, and bypass permissions"]);
        assert!(!p.decide_with(&id, "allow", &Choice { suggestion: Some(2), ..Default::default() }), "there is no third suggestion");
        assert!(p.decide_with(&id, "allow", &Choice { suggestion: Some(1), interrupt: true, ..Default::default() }));
        assert_eq!(p.take_decision(&id), Decision::Decided("allow".into(), Choice { suggestion: Some(1), ..Default::default() }), "an allowance cannot interrupt");
        let d = perm(&p, "s", "Bash", "x").unwrap();
        assert!(p.decide_with(&d, "deny", &Choice { interrupt: true, suggestion: Some(0), ..Default::default() }));
        assert_eq!(p.take_decision(&d), Decision::Decided("deny".into(), Choice { interrupt: true, ..Default::default() }));
        // suggestions belong to plain permissions
        let qid = p.create(NewRequest { session_id: "s", agent: "a", tool: "AskUserQuestion", kind: "question", question: "q", options: vec!["x".into()], suggestions: vec!["s".into()], ..Default::default() }).unwrap();
        assert!(p.pending().iter().find(|r| r.id == qid).unwrap().suggestions.is_empty());
    }

    #[test]
    fn question_text_and_options_are_bounded() {
        let p = Permissions::default();
        let long = "y".repeat(500);
        let mut options: Vec<String> = (0..20).map(|i| format!("option {}", i)).collect();
        options.push(long.clone());
        p.create(NewRequest { session_id: "s", agent: "a", tool: "AskUserQuestion", kind: "question", question: &"q".repeat(900), options, ..Default::default() }).unwrap();
        let r = &p.pending()[0];
        assert_eq!(r.options.len(), MAX_OPTIONS);
        assert_eq!(r.question.chars().count(), MAX_FIELD);
        let p2 = Permissions::default();
        p2.create(NewRequest { session_id: "s", agent: "a", tool: "T", kind: "question", options: vec![long, " ".into()], ..Default::default() }).unwrap();
        assert_eq!(p2.pending()[0].options[0].chars().count(), MAX_OPTION);
        assert_eq!(p2.pending()[0].options.len(), 1, "blank options are dropped");
    }

    #[test]
    fn a_question_without_options_is_a_plain_permission() {
        let p = Permissions::default();
        p.create(NewRequest { session_id: "s", agent: "a", tool: "AskUserQuestion", kind: "question", question: "Which?", ..Default::default() }).unwrap();
        let r = &p.pending()[0];
        assert_eq!((r.kind.as_str(), r.question.as_str(), r.options.len()), ("permission", "", 0));
        p.create(NewRequest { session_id: "s", agent: "a", tool: "Bash", options: vec!["x".into()], ..Default::default() }).unwrap();
        assert!(p.pending()[1].options.is_empty(), "options only belong to questions");
    }

    fn grant(id: &str, suggestion: Option<usize>) -> Grant {
        Grant { id: id.into(), label: format!("{} label", id), suggestion }
    }

    #[test]
    fn a_permission_carries_its_grants_and_the_picture_of_the_call_and_an_allowance_can_use_a_grant() {
        let p = Permissions::default();
        let view = json!({ "kind": "diff", "files": [] });
        let id = p.create(NewRequest { session_id: "s", agent: "claude-code", tool: "Edit", suggestions: vec!["Yes, always allow Edit".into()], grants: vec![grant("always", Some(0)), grant("bypass", Some(9)), grant("bogus", None), grant("always", None)], preview: Some(view.clone()), ..Default::default() }).unwrap();
        let r = &p.pending()[0];
        assert_eq!(r.grants, vec![grant("always", Some(0)), grant("bypass", None)], "only the known ones, once each, a suggestion that does not exist is no suggestion");
        assert_eq!(r.preview, Some(view));
        let listed = serde_json::to_value(r).unwrap();
        assert_eq!((listed["grants"][0]["id"].as_str(), listed["preview"]["kind"].as_str()), (Some("always"), Some("diff")));
        assert!(!p.decide_with(&id, "allow", &Choice { grant: Some("sudo".into()), ..Default::default() }), "a grant the request did not offer");
        assert!(p.decide_with(&id, "allow", &Choice { grant: Some("bypass".into()), ..Default::default() }));
        assert_eq!(p.take_decision(&id), Decision::Decided("allow".into(), Choice { grant: Some("bypass".into()), ..Default::default() }));
        // a denial drops the grant, a request that offered none refuses one
        let d = p.create(NewRequest { session_id: "s", agent: "claude-code", tool: "Bash", grants: vec![grant("always", None)], ..Default::default() }).unwrap();
        assert!(p.decide_with(&d, "deny", &Choice { grant: Some("always".into()), ..Default::default() }));
        assert_eq!(p.take_decision(&d), Decision::Decided("deny".into(), Choice::default()));
        let codex = perm(&p, "codex-t", "Bash", "ls").unwrap();
        assert!(!p.decide_with(&codex, "allow", &Choice { grant: Some("always".into()), ..Default::default() }));
        assert!(p.decide(&codex, "allow", None));
    }

    #[test]
    fn a_picture_that_is_not_one_or_is_too_big_is_dropped_and_a_question_has_none() {
        let p = Permissions::default();
        p.create(NewRequest { session_id: "s", agent: "a", tool: "Edit", preview: Some(json!({ "no": "kind" })), ..Default::default() }).unwrap();
        p.create(NewRequest { session_id: "s", agent: "a", tool: "Edit", preview: Some(json!({ "kind": "plan", "text": "x".repeat(MAX_PREVIEW + 1) })), ..Default::default() }).unwrap();
        p.create(NewRequest { session_id: "s", agent: "a", tool: "AskUserQuestion", kind: "question", options: vec!["x".into()], grants: vec![grant("always", None)], preview: Some(json!({ "kind": "plan" })), ..Default::default() }).unwrap();
        assert!(p.pending().iter().all(|r| r.preview.is_none() && r.grants.is_empty()));
    }

    #[test]
    fn a_codex_request_is_listed_for_the_island_and_survives_the_watchers_own_tool_labels() {
        // what `waitplay-hook codex-hook` posts for a `PermissionRequest`: no corr, the hook's own tool name
        let p = Permissions::default();
        let id = p.create(NewRequest { session_id: "codex-t1", agent: "codex", tool: "Bash", summary: "rm -rf build", ..Default::default() }).unwrap();
        let listed = p.pending();
        assert_eq!((listed[0].agent.as_str(), listed[0].tool.as_str(), listed[0].summary.as_str(), listed[0].kind.as_str()), ("codex", "Bash", "rm -rf build", "permission"));
        // the rollout watcher reports the same turn with its labels ("Command", "Patch"): that is not the agent going on with the call
        p.cancel_call("codex-t1", "Command", "");
        p.cancel_call("codex-t1", "Patch", "");
        assert_eq!(p.take_decision(&id), Decision::Pending);
        assert!(p.decide(&id, "allow", None));
        assert_eq!(p.take_decision(&id), decided("allow"));
        // an unanswered request is withdrawn when the turn ends
        let id2 = p.create(NewRequest { session_id: "codex-t1", agent: "codex", tool: "Bash", summary: "ls", ..Default::default() }).unwrap();
        p.cancel_session("codex-t1");
        assert_eq!(p.take_decision(&id2), Decision::Gone);
    }
}
