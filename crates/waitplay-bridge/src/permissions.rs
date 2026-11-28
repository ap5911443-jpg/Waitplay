//! Approve / deny requests and questions from agents (Claude Code's `PermissionRequest` hook).
//!
//! The hook posts the request and then waits, polling for the decision; the widget lists the pending requests and posts the user's
//! choice. A request is either a plain permission (allow / deny / ask in the terminal) or a question with a few short options, in
//! which case "allow" must carry the chosen option. Nothing here is persisted: a request lives for a minute and a half at most, and a
//! hook that gets no answer lets the agent show its own prompt, so losing one is never worse than not having this feature.

use serde::Serialize;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use waitplay_core::now_ms;

const MAX_PENDING: usize = 16;
/// A request nobody answered is dropped after this long (the hook gives up before).
const TTL_MS: i64 = 90_000;
/// The widget counts as listening for this long after it last asked for the list; a hook does not wait for a widget that is not.
const RESPONDER_FRESH: Duration = Duration::from_secs(6);
const MAX_FIELD: usize = 300;
/// A question carries at most this many options, each at most [`MAX_OPTION`] characters long.
const MAX_OPTIONS: usize = 6;
const MAX_OPTION: usize = 80;

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub id: String,
    pub session_id: String,
    pub agent: String,
    pub tool: String,
    /// What the agent wants to do, shortened: the shell command, the file to edit.
    pub summary: String,
    /// "permission" (allow / deny) or "question" (pick one of `options`).
    pub kind: String,
    /// The question asked; empty for a permission.
    pub question: String,
    /// The answers offered; empty for a permission.
    pub options: Vec<String>,
    pub created_at: i64,
    #[serde(skip)]
    decision: Option<String>,
    #[serde(skip)]
    answer: Option<String>,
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
}

/// What a polling hook is told.
#[derive(Debug, PartialEq)]
pub enum Decision {
    Pending,
    /// "allow", "deny" or "ask" (the user wants the agent's own prompt), and for a question the option the user picked.
    Decided(String, Option<String>),
    /// Unknown, expired, or cancelled because the user answered in the terminal.
    Gone,
}

#[derive(Default)]
struct Inner {
    items: Vec<Request>,
    responder_seen: Option<Instant>,
    counter: u64,
}

#[derive(Default)]
pub struct Permissions {
    inner: Mutex<Inner>,
}

fn clip(s: &str) -> String {
    s.chars().take(MAX_FIELD).collect()
}

fn clip_option(s: &str) -> String {
    s.chars().take(MAX_OPTION).collect()
}

impl Permissions {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn expire(inner: &mut Inner, now: i64) {
        inner.items.retain(|r| now - r.created_at <= TTL_MS);
    }

    /// Whether a widget asked for the list a moment ago.
    pub fn responder_present(&self) -> bool {
        self.lock().responder_seen.is_some_and(|t| t.elapsed() <= RESPONDER_FRESH)
    }

    /// Adds a request; `None` when too many are waiting.
    pub fn create(&self, new: NewRequest) -> Option<String> {
        let now = now_ms();
        let mut g = self.lock();
        Self::expire(&mut g, now);
        if g.items.len() >= MAX_PENDING {
            return None;
        }
        let options: Vec<String> = if new.kind == "question" { new.options.iter().map(|o| clip_option(o)).filter(|o| !o.trim().is_empty()).take(MAX_OPTIONS).collect() } else { Vec::new() };
        let (kind, question) = if options.is_empty() { ("permission", String::new()) } else { ("question", clip(new.question)) };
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
            created_at: now,
            decision: None,
            answer: None,
        });
        Some(id)
    }

    /// The requests still waiting for an answer, oldest first. Asking is what makes the widget "present".
    pub fn pending(&self) -> Vec<Request> {
        let mut g = self.lock();
        g.responder_seen = Some(Instant::now());
        Self::expire(&mut g, now_ms());
        g.items.iter().filter(|r| r.decision.is_none()).cloned().collect()
    }

    /// A hook's poll. A decision is handed out once and the request is removed with it.
    pub fn take_decision(&self, id: &str) -> Decision {
        let mut g = self.lock();
        Self::expire(&mut g, now_ms());
        match g.items.iter().position(|r| r.id == id) {
            None => Decision::Gone,
            Some(i) => match g.items[i].decision.clone() {
                None => Decision::Pending,
                Some(d) => {
                    let answer = g.items[i].answer.clone();
                    g.items.remove(i);
                    Decision::Decided(d, answer)
                }
            },
        }
    }

    /// The user's choice. `false` when the request is unknown, already answered, the choice is not one of the three, or (for a question)
    /// "allow" does not name one of the offered options. An answer to a plain permission is dropped.
    pub fn decide(&self, id: &str, behavior: &str, answer: Option<&str>) -> bool {
        if !matches!(behavior, "allow" | "deny" | "ask") {
            return false;
        }
        let mut g = self.lock();
        match g.items.iter_mut().find(|r| r.id == id && r.decision.is_none()) {
            Some(r) => {
                if r.kind == "question" && behavior == "allow" {
                    match answer.and_then(|a| r.options.iter().find(|o| o.as_str() == a)) {
                        Some(chosen) => r.answer = Some(chosen.clone()),
                        None => return false,
                    }
                }
                r.decision = Some(behavior.to_string());
                true
            }
            None => false,
        }
    }

    /// The agent went on with that tool, so the question was answered somewhere else (in its own terminal): drop it.
    pub fn cancel_tool(&self, session_id: &str, tool: &str) {
        self.lock().items.retain(|r| !(r.session_id == session_id && r.tool == tool && r.decision.is_none()));
    }

    /// The turn or the session is over: nothing of it can still be waiting.
    pub fn cancel_session(&self, session_id: &str) {
        self.lock().items.retain(|r| r.session_id != session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn perm(p: &Permissions, session: &str, tool: &str, summary: &str) -> Option<String> {
        p.create(NewRequest { session_id: session, agent: "claude-code", tool, summary, ..Default::default() })
    }

    fn ask(p: &Permissions, options: &[&str]) -> String {
        p.create(NewRequest { session_id: "s", agent: "claude-code", tool: "AskUserQuestion", kind: "question", question: "Which one?", options: options.iter().map(|o| o.to_string()).collect(), ..Default::default() }).unwrap()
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
        assert_eq!(p.take_decision(&id), Decision::Decided("allow".into(), None));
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
    fn a_question_is_listed_with_its_options_and_needs_one_of_them_to_be_allowed() {
        let p = Permissions::default();
        let id = ask(&p, &["Red", "Green", "Blue"]);
        let listed = p.pending();
        assert_eq!((listed[0].kind.as_str(), listed[0].question.as_str()), ("question", "Which one?"));
        assert_eq!(listed[0].options, vec!["Red", "Green", "Blue"]);
        assert!(!p.decide(&id, "allow", None), "a question is not allowed without an answer");
        assert!(!p.decide(&id, "allow", Some("Purple")), "an answer that was not offered is refused");
        assert!(!p.decide(&id, "allow", Some("green")), "options match exactly");
        assert_eq!(p.take_decision(&id), Decision::Pending, "refused answers leave the question waiting");
        assert!(p.decide(&id, "allow", Some("Green")));
        assert!(!p.decide(&id, "allow", Some("Red")), "the first answer stands");
        assert_eq!(p.take_decision(&id), Decision::Decided("allow".into(), Some("Green".into())));
    }

    #[test]
    fn a_question_can_still_be_left_to_the_terminal_and_a_permission_drops_an_answer() {
        let p = Permissions::default();
        let q = ask(&p, &["A", "B"]);
        assert!(p.decide(&q, "ask", None));
        assert_eq!(p.take_decision(&q), Decision::Decided("ask".into(), None));
        let b = perm(&p, "s", "Bash", "ls").unwrap();
        assert!(p.decide(&b, "allow", Some("whatever")));
        assert_eq!(p.take_decision(&b), Decision::Decided("allow".into(), None));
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
}
