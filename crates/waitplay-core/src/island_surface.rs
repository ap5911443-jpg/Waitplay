// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! When the island opens and closes by itself, and what a card lets the user answer: Open Island's `IslandSurface.swift`,
//! `OverlayUICoordinator.swift` (the open/close state machine, notification surfaces, auto-collapse and pointer rules), the keep-open
//! switch of `AppModel.swift`, and the answer state of `StructuredQuestionPromptView` / `ApprovalAction` (`IslandPanelView.swift`).
//!
//! Pure: the page reports what the user did (opened, closed, pointer in or out), the app feeds in what the agents did, and the
//! coordinator answers with a command for the page ([`Cmd`]) when it wants the island opened or closed. Times are ms since the epoch.

use crate::island_model::{IslandSession, Phase, QuestionItem};
use std::collections::HashMap;

/// `NotchStatus`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Closed,
    Opened,
    Popping,
}

/// `NotchOpenReason`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpenReason {
    Click,
    Hover,
    Notification,
    Boot,
}

impl OpenReason {
    pub fn as_str(self) -> &'static str {
        match self {
            OpenReason::Click => "click",
            OpenReason::Hover => "hover",
            OpenReason::Notification => "notification",
            OpenReason::Boot => "boot",
        }
    }
    pub fn parse(s: &str) -> Option<OpenReason> {
        match s {
            "click" => Some(OpenReason::Click),
            "hover" => Some(OpenReason::Hover),
            "notification" => Some(OpenReason::Notification),
            "boot" => Some(OpenReason::Boot),
            _ => None,
        }
    }
}

/// `IslandSurface`: the session list, optionally with one session's card in front (a notification card).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Surface {
    pub actionable: Option<String>,
}

/// What a card needs to know about its session to decide whether it is still right (`matchesCurrentState`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Facts {
    pub phase: Phase,
    pub has_permission: bool,
    pub has_question: bool,
}

impl Facts {
    pub fn of(s: &IslandSession) -> Facts {
        Facts { phase: s.phase, has_permission: s.permission.is_some(), has_question: s.question.is_some() }
    }
}

/// What happened to a session that may open a card (`IslandSurface.notificationSurface(for:)` takes Open Island's events; the bridge
/// reports states, so the app derives these from what changed).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Transition {
    PermissionRequested(String),
    QuestionAsked(String),
    SessionCompleted { session: String, interrupt: bool },
}

impl Surface {
    pub fn session_list() -> Surface {
        Surface { actionable: None }
    }
    pub fn card(session: &str) -> Surface {
        Surface { actionable: Some(session.to_string()) }
    }
    pub fn session_id(&self) -> Option<&str> {
        self.actionable.as_deref()
    }
    pub fn is_notification_card(&self) -> bool {
        self.actionable.is_some()
    }

    /// `autoDismissesWhenPresentedAsNotification`: only a finished task's card goes away by itself.
    pub fn auto_dismisses(&self, card: Option<Facts>) -> bool {
        self.actionable.is_some() && card.is_some_and(|c| c.phase == Phase::Completed)
    }

    /// `notificationSurface(for:)`: a permission, a question and a finished task open a card; an interrupted turn does not.
    pub fn for_transition(t: &Transition) -> Option<Surface> {
        match t {
            Transition::PermissionRequested(id) | Transition::QuestionAsked(id) => Some(Surface::card(id)),
            Transition::SessionCompleted { session, interrupt } => (!interrupt).then(|| Surface::card(session)),
        }
    }

    /// `matchesCurrentState(of:)`: a card whose request was answered (elsewhere) no longer matches.
    pub fn matches_current_state(&self, card: Option<Facts>) -> bool {
        if self.actionable.is_none() {
            return true;
        }
        let Some(c) = card else { return false };
        match c.phase {
            Phase::WaitingForApproval => c.has_permission,
            Phase::WaitingForAnswer => c.has_question,
            Phase::Completed => true,
            Phase::Running => false,
        }
    }
}

/// What the coordinator asks the page to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    Open(OpenReason),
    Close,
}

/// `OverlayUICoordinator`'s state and rules.
#[derive(Debug)]
pub struct Coordinator {
    pub status: Status,
    pub reason: Option<OpenReason>,
    pub surface: Surface,
    /// `notificationSurfaceAutoCollapseDelay` (10 s in Open Island), set from the user's choice.
    pub card_secs: u32,
    /// Harness switch: ignore the pointer leaving.
    pub ignore_pointer_exit: bool,
    /// Open Island closes a click-opened island when the user clicks elsewhere (a global mouse monitor). The page cannot see clicks
    /// outside its window, so there the pointer leaving a click-opened island closes it.
    pub collapse_click_on_exit: bool,
    auto_collapse_at: Option<i64>,
    surface_entered: bool,
    pointer_inside: bool,
    boot_close_at: Option<i64>,
    pending_boot_open: Option<i64>,
    pop_end_at: Option<i64>,
    /// The latest command and its number: the page acts on a number it has not seen.
    pub cmd: Option<Cmd>,
    pub cmd_seq: u64,
}

impl Default for Coordinator {
    fn default() -> Self {
        Coordinator {
            status: Status::Closed,
            reason: None,
            surface: Surface::session_list(),
            card_secs: 10,
            ignore_pointer_exit: false,
            collapse_click_on_exit: false,
            auto_collapse_at: None,
            surface_entered: false,
            pointer_inside: false,
            boot_close_at: None,
            pending_boot_open: None,
            pop_end_at: None,
            cmd: None,
            cmd_seq: 0,
        }
    }
}

const BOOT_DELAY_MS: i64 = 500;
const BOOT_OPEN_MS: i64 = 1_500;
const POP_MS: i64 = 300;

impl Coordinator {
    pub fn is_visible(&self) -> bool {
        self.status != Status::Closed
    }
    pub fn has_pending_auto_collapse(&self) -> bool {
        self.auto_collapse_at.is_some()
    }

    fn command(&mut self, c: Cmd) {
        self.cmd = Some(c);
        self.cmd_seq += 1;
    }

    // ── transitions (notchOpen / notchClose)

    pub fn notch_open(&mut self, reason: OpenReason, surface: Surface, now: i64, card: Option<Facts>) {
        self.open(reason, surface, now, card);
        self.command(Cmd::Open(reason));
    }

    fn open(&mut self, reason: OpenReason, surface: Surface, now: i64, card: Option<Facts>) {
        self.surface = surface;
        self.reason = Some(reason);
        self.status = Status::Opened;
        self.surface_entered = false;
        self.pointer_inside = false;
        self.pop_end_at = None;
        self.update_auto_collapse(now, card);
    }

    pub fn notch_close(&mut self) {
        self.close();
        self.command(Cmd::Close);
    }

    fn close(&mut self) {
        self.auto_collapse_at = None;
        self.boot_close_at = None;
        self.surface = Surface::session_list();
        self.reason = None;
        self.status = Status::Closed;
        self.surface_entered = false;
        self.pointer_inside = false;
    }

    /// The page opened or closed the island on its own (a click, a hover, Esc): the state follows, no command goes back.
    pub fn sync_from_page(&mut self, open: bool, reason: Option<OpenReason>, now: i64, card: Option<Facts>) {
        match (open, self.status) {
            (true, Status::Opened) => {}
            (true, _) => self.open(reason.unwrap_or(OpenReason::Click), Surface::session_list(), now, card),
            (false, Status::Closed) => {}
            (false, _) => self.close(),
        }
    }

    /// `toggleOverlay`.
    pub fn toggle(&mut self, now: i64, card: Option<Facts>) {
        if self.status == Status::Closed {
            self.notch_open(OpenReason::Click, Surface::session_list(), now, card);
        } else {
            self.notch_close();
        }
    }

    /// `notchPop`: a short scale pop of the closed island.
    pub fn notch_pop(&mut self, now: i64) {
        if self.status != Status::Closed {
            return;
        }
        self.surface = Surface::session_list();
        self.status = Status::Popping;
        self.pop_end_at = Some(now + POP_MS);
    }

    /// `performBootAnimation`: the island opens briefly when the app starts. Call once; [`Coordinator::tick`] does the rest.
    pub fn perform_boot(&mut self, now: i64) {
        self.boot_close_at = Some(now + BOOT_DELAY_MS + BOOT_OPEN_MS);
        self.pop_end_at = None;
        self.pending_boot_open = Some(now + BOOT_DELAY_MS);
    }

    /// `expandNotificationToSessionList`: "Show all N". A finished task's card is informational and goes away; a pending request stays.
    pub fn expand_to_session_list(&mut self, clear_expansion: bool) {
        if clear_expansion {
            self.surface = Surface::session_list();
        }
        self.reason = Some(OpenReason::Click);
        self.auto_collapse_at = None;
    }

    // ── pointer (handlePointerExited…)

    /// `shouldAutoCollapseOnMouseLeave`.
    pub fn should_auto_collapse_on_mouse_leave(&self, card: Option<Facts>) -> bool {
        if self.ignore_pointer_exit || self.status != Status::Opened {
            return false;
        }
        if self.reason == Some(OpenReason::Hover) && !self.surface.is_notification_card() {
            return true;
        }
        if self.reason == Some(OpenReason::Click) && self.collapse_click_on_exit {
            return true;
        }
        self.reason == Some(OpenReason::Notification) && self.surface.auto_dismisses(card)
    }

    /// `autoCollapseOnMouseLeaveRequiresPriorSurfaceEntry`: a card the user never saw does not close under a pointer that never entered.
    /// A session that vanished also needs the entry, so the card is not gone before it was seen.
    pub fn requires_prior_entry(&self, card: Option<Facts>) -> bool {
        if self.reason != Some(OpenReason::Notification) {
            return false;
        }
        match card {
            None => true,
            Some(_) => self.surface.auto_dismisses(card),
        }
    }

    fn tracks_pointer(&self, card: Option<Facts>) -> bool {
        self.should_auto_collapse_on_mouse_leave(card) || (self.status == Status::Opened && self.reason == Some(OpenReason::Notification) && self.surface.is_notification_card())
    }

    /// `notePointerInsideIslandSurface`.
    pub fn note_pointer_inside(&mut self, card: Option<Facts>) {
        if !self.tracks_pointer(card) {
            return;
        }
        self.pointer_inside = true;
        self.surface_entered = true;
        if self.reason == Some(OpenReason::Notification) {
            self.auto_collapse_at = None;
        }
    }

    /// `handlePointerExitedIslandSurface`: may close the island.
    pub fn handle_pointer_exited(&mut self, card: Option<Facts>) {
        if !self.tracks_pointer(card) {
            return;
        }
        self.pointer_inside = false;
        if !self.should_auto_collapse_on_mouse_leave(card) {
            return;
        }
        if self.requires_prior_entry(card) && !self.surface_entered {
            return;
        }
        self.notch_close();
    }

    /// The page's pointer feed: in or out of the island.
    pub fn pointer(&mut self, inside: bool, card: Option<Facts>) {
        if inside {
            self.note_pointer_inside(card);
        } else {
            self.handle_pointer_exited(card);
        }
    }

    // ── notification surfaces

    /// `shouldPreserveCurrentNotificationSurface`: a card the pointer is on is not replaced by another one.
    pub fn should_preserve_current_surface(&self, candidate: &Surface) -> bool {
        candidate.is_notification_card()
            && self.status == Status::Opened
            && self.reason == Some(OpenReason::Notification)
            && self.surface.is_notification_card()
            && self.surface != *candidate
            && self.pointer_inside
    }

    /// `presentNotificationSurface`: true when the island opened for it (the caller plays the notification sound).
    pub fn present_notification(&mut self, surface: Surface, now: i64, card: Option<Facts>) -> bool {
        if !surface.is_notification_card() || self.should_preserve_current_surface(&surface) {
            return false;
        }
        self.notch_open(OpenReason::Notification, surface, now, card);
        true
    }

    /// `notificationSurfaceIsEligibleForPresentation`'s state part: the island is closed or already showing a notification, and the
    /// card it would replace is not being used.
    pub fn can_present(&self, candidate: &Surface) -> bool {
        (self.status == Status::Closed || self.reason == Some(OpenReason::Notification)) && !self.should_preserve_current_surface(candidate)
    }

    /// `reconcileIslandSurfaceAfterStateChange`: a card whose request is gone closes (or falls back to the list).
    pub fn reconcile(&mut self, now: i64, card: Option<Facts>) {
        if !self.surface.is_notification_card() {
            return;
        }
        if !self.surface.matches_current_state(card) {
            if self.reason == Some(OpenReason::Notification) {
                self.notch_close();
            } else {
                self.surface = Surface::session_list();
            }
            return;
        }
        self.update_auto_collapse(now, card);
    }

    /// `dismissNotificationSurfaceIfPresent`: the card's session was answered or dismissed.
    pub fn dismiss_for_session(&mut self, session: &str) {
        if self.surface.session_id() == Some(session) && self.reason == Some(OpenReason::Notification) {
            self.notch_close();
        }
    }

    /// `dismissOverlayForJump`.
    pub fn dismiss_for_jump(&mut self) {
        if self.is_visible() {
            self.notch_close();
        }
    }

    /// `updateNotificationAutoCollapse`: (re)starts the timer of a finished task's card, unless the pointer is already on it.
    pub fn update_auto_collapse(&mut self, now: i64, card: Option<Facts>) {
        self.auto_collapse_at = None;
        if self.status != Status::Opened || self.reason != Some(OpenReason::Notification) || !self.surface.auto_dismisses(card) {
            return;
        }
        if self.pointer_inside {
            self.note_pointer_inside(card);
            return;
        }
        self.auto_collapse_at = Some(now + self.card_secs as i64 * 1000);
    }

    /// `shouldDeferTimedNotificationAutoCollapse`.
    pub fn should_defer_timed_collapse(&self) -> bool {
        self.pointer_inside
    }

    /// `shouldBlockDismissWhileAwaitingDecision`: with the keep-open switch on, an open island with a listed session that needs an answer
    /// is not closed by a click elsewhere, Esc or the pointer leaving.
    pub fn should_block_dismiss(&self, keep_open: bool, listed_needs_attention: bool) -> bool {
        keep_open && self.status == Status::Opened && listed_needs_attention
    }

    /// Time passing: the card's timer, the boot animation and the pop. Returns true when something changed.
    pub fn tick(&mut self, now: i64, card: Option<Facts>) -> bool {
        let mut changed = false;
        if let Some(at) = self.pending_boot_open {
            if now >= at {
                self.pending_boot_open = None;
                self.notch_open(OpenReason::Boot, Surface::session_list(), now, card);
                changed = true;
            }
        }
        if let Some(at) = self.boot_close_at {
            if now >= at {
                self.boot_close_at = None;
                if self.reason == Some(OpenReason::Boot) {
                    self.notch_close();
                    changed = true;
                }
            }
        }
        if let Some(at) = self.pop_end_at {
            if now >= at {
                self.pop_end_at = None;
                if self.status == Status::Popping {
                    self.status = Status::Closed;
                    changed = true;
                }
            }
        }
        if let Some(at) = self.auto_collapse_at {
            if now >= at {
                self.auto_collapse_at = None;
                let still = self.status == Status::Opened && self.reason == Some(OpenReason::Notification) && self.surface.auto_dismisses(card);
                if still && !self.should_defer_timed_collapse() {
                    self.notch_close();
                    changed = true;
                }
            }
        }
        changed
    }
}

// ───────────────────────────────────────────────────────────────── what a card answers

/// `ApprovalAction`, as the user's button: what goes back to the agent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Approval {
    Deny,
    AllowOnce,
    /// One of the agent's own proposals ("always allow Bash for this session"), by index.
    AlwaysAllow(usize),
    /// Allow with one of the grants the request offered (`always`, `bypass`): the agent decides what rule it stands for.
    Grant(&'static str),
    /// Deny and interrupt the turn.
    DenyAndStop,
}

impl Approval {
    /// (behavior, suggestion index, interrupt) of the decision the bridge takes.
    pub fn decision(self) -> (&'static str, Option<usize>, bool) {
        match self {
            Approval::Deny => ("deny", None, false),
            Approval::AllowOnce | Approval::Grant(_) => ("allow", None, false),
            Approval::AlwaysAllow(i) => ("allow", Some(i), false),
            Approval::DenyAndStop => ("deny", None, true),
        }
    }

    /// The grant the decision carries, if it carries one.
    pub fn grant(self) -> Option<&'static str> {
        match self {
            Approval::Grant(g) => Some(g),
            _ => None,
        }
    }

    /// The grant a page's word stands for: only the two the bridge knows.
    pub fn grant_named(name: &str) -> Option<Approval> {
        match name {
            "always" => Some(Approval::Grant("always")),
            "bypass" => Some(Approval::Grant("bypass")),
            _ => None,
        }
    }
}

/// The user's answers to a question card: `StructuredQuestionPromptView`'s state and rules, so the page only has to draw it.
#[derive(Clone, Debug, Default)]
pub struct QuestionForm {
    items: Vec<QuestionItem>,
    selections: HashMap<String, Vec<String>>,
    freeform: HashMap<String, String>,
    typed_reply: String,
}

/// What a submitted form means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Submission {
    /// The typed reply, sent as the answer.
    Typed(String),
    /// Per question: its text and the answer.
    Answers(Vec<(String, String)>),
}

fn key(q: &QuestionItem, label: &str) -> String {
    format!("{}|{}", q.question, label)
}

impl QuestionForm {
    pub fn new(items: Vec<QuestionItem>) -> QuestionForm {
        QuestionForm { items, ..Default::default() }
    }

    pub fn set_typed(&mut self, text: &str) {
        self.typed_reply = text.to_string();
    }

    pub fn set_freeform(&mut self, question: &str, label: &str, text: &str) {
        self.freeform.insert(format!("{}|{}", question, label), text.to_string());
    }

    fn trimmed_reply(&self) -> &str {
        self.typed_reply.trim()
    }

    fn selected(&self, q: &QuestionItem) -> &[String] {
        self.selections.get(&q.question).map_or(&[], Vec::as_slice)
    }

    fn freeform_text(&self, q: &QuestionItem, label: &str) -> &str {
        self.freeform.get(&key(q, label)).map_or("", |s| s.trim())
    }

    /// `toggle(option:for:)`: several for a multiple choice, else one (a second tap on it clears it); choosing clears the typed reply.
    pub fn toggle(&mut self, question: &str, label: &str) {
        let Some(q) = self.items.iter().find(|q| q.question == question) else { return };
        let multi = q.multi_select;
        let mut sel = self.selections.get(question).cloned().unwrap_or_default();
        let at = sel.iter().position(|l| l == label);
        if multi {
            match at {
                Some(i) => {
                    sel.remove(i);
                }
                None => sel.push(label.to_string()),
            }
        } else if at.is_some() {
            sel.clear();
        } else {
            sel = vec![label.to_string()];
        }
        self.typed_reply.clear();
        self.selections.insert(question.to_string(), sel);
    }

    pub fn is_selected(&self, question: &str, label: &str) -> bool {
        self.selections.get(question).is_some_and(|s| s.iter().any(|l| l == label))
    }

    /// `resolvedAnswers(for:)`: the picked options in the order they are listed; a freeform one answers with its text.
    fn resolved(&self, q: &QuestionItem) -> Vec<String> {
        let sel = self.selected(q);
        if sel.is_empty() {
            return Vec::new();
        }
        q.options
            .iter()
            .filter(|o| sel.contains(&o.label))
            .map(|o| {
                if o.allows_freeform {
                    let t = self.freeform_text(q, &o.label);
                    if t.is_empty() { o.label.clone() } else { t.to_string() }
                } else {
                    o.label.clone()
                }
            })
            .collect()
    }

    /// `hasCompleteSelection`: every question has an answer, and a freeform option that is picked has its text.
    pub fn has_complete_selection(&self) -> bool {
        self.items.iter().all(|q| {
            let sel = self.selected(q);
            !sel.is_empty() && q.options.iter().filter(|o| o.allows_freeform && sel.contains(&o.label)).all(|o| !self.freeform_text(q, &o.label).is_empty())
        })
    }

    pub fn can_submit(&self) -> bool {
        !self.trimmed_reply().is_empty() || (!self.items.is_empty() && self.has_complete_selection())
    }

    fn primary_selected_answer(&self) -> Option<String> {
        if self.items.len() != 1 {
            return None;
        }
        let v = self.resolved(&self.items[0]);
        (!v.is_empty()).then(|| v.join(", "))
    }

    /// `submitButtonTitle`.
    pub fn submit_title(&self) -> &'static str {
        if !self.trimmed_reply().is_empty() {
            "Send reply"
        } else if self.primary_selected_answer().is_some() {
            "Send answer"
        } else {
            "Submit"
        }
    }

    /// `answerMap`: question text to the joined answers, for the questions that have one.
    pub fn answer_map(&self) -> Vec<(String, String)> {
        self.items
            .iter()
            .filter_map(|q| {
                let v = self.resolved(q);
                (!v.is_empty()).then(|| (q.question.clone(), v.join(", ")))
            })
            .collect()
    }

    /// `submitAnswer`: a typed reply wins; else the picks. `None` when nothing can be sent yet.
    pub fn submission(&self) -> Option<Submission> {
        if !self.trimmed_reply().is_empty() {
            return Some(Submission::Typed(self.trimmed_reply().to_string()));
        }
        if self.items.is_empty() || !self.has_complete_selection() {
            return None;
        }
        Some(Submission::Answers(self.answer_map()))
    }

    /// The answers the bridge wants (it needs one for every question): a typed reply wins and answers every question (`submitAnswer`).
    pub fn bridge_answers(&self) -> Option<Vec<(String, String)>> {
        let out: Vec<(String, String)> = match self.submission()? {
            Submission::Answers(a) => a,
            Submission::Typed(t) => self.items.iter().map(|q| (q.question.clone(), t.clone())).collect(),
        };
        (!self.items.is_empty() && out.len() == self.items.len()).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island_model::{PermissionCard, QuestionCard, QuestionOption};

    const T0: i64 = 1_000_000;

    fn facts(phase: Phase) -> Option<Facts> {
        Some(Facts { phase, has_permission: phase == Phase::WaitingForApproval, has_question: phase == Phase::WaitingForAnswer })
    }
    fn opened(reason: OpenReason, surface: Surface, card: Option<Facts>) -> Coordinator {
        let mut c = Coordinator { card_secs: 10, ..Default::default() };
        c.sync_from_page(true, Some(reason), T0, card);
        c.surface = surface;
        c
    }

    // ── IslandSurfaceTests

    #[test]
    fn permission_and_question_events_route_to_an_actionable_surface() {
        assert_eq!(Surface::for_transition(&Transition::PermissionRequested("session-1".into())), Some(Surface::card("session-1")));
        assert_eq!(Surface::for_transition(&Transition::QuestionAsked("session-2".into())), Some(Surface::card("session-2")));
    }

    #[test]
    fn completion_routes_unless_it_was_an_interrupt() {
        assert_eq!(Surface::for_transition(&Transition::SessionCompleted { session: "session-3".into(), interrupt: false }), Some(Surface::card("session-3")));
        assert_eq!(Surface::for_transition(&Transition::SessionCompleted { session: "session-3".into(), interrupt: true }), None);
    }

    #[test]
    fn a_surface_matches_the_state_of_its_session() {
        let card = Surface::card("session-1");
        assert!(card.matches_current_state(facts(Phase::WaitingForApproval)));
        assert!(card.matches_current_state(facts(Phase::WaitingForAnswer)));
        assert!(card.matches_current_state(facts(Phase::Completed)));
        assert!(!card.matches_current_state(facts(Phase::Running)));
        assert!(!card.matches_current_state(None), "the session is gone");
        assert!(!card.matches_current_state(Some(Facts { phase: Phase::WaitingForApproval, has_permission: false, has_question: false })), "answered elsewhere");
        assert!(Surface::session_list().matches_current_state(None));
    }

    #[test]
    fn only_a_completed_card_dismisses_itself() {
        let card = Surface::card("session-1");
        assert!(!card.auto_dismisses(facts(Phase::WaitingForApproval)));
        assert!(card.auto_dismisses(facts(Phase::Completed)));
        assert!(!Surface::session_list().auto_dismisses(facts(Phase::Completed)));
    }

    // ── AppModelSessionListTests: pointer rules

    #[test]
    fn a_hover_opened_list_closes_when_the_pointer_leaves() {
        let mut c = opened(OpenReason::Hover, Surface::session_list(), None);
        assert!(c.should_auto_collapse_on_mouse_leave(None));
        c.handle_pointer_exited(None);
        assert_eq!((c.status, c.reason, c.surface.clone()), (Status::Closed, None, Surface::session_list()));
        assert_eq!(c.cmd, Some(Cmd::Close));
    }

    #[test]
    fn a_clicked_list_does_not_close_when_the_pointer_leaves() {
        let mut c = opened(OpenReason::Click, Surface::session_list(), None);
        assert!(!c.should_auto_collapse_on_mouse_leave(None));
        c.note_pointer_inside(None);
        c.handle_pointer_exited(None);
        assert_eq!((c.status, c.reason), (Status::Opened, Some(OpenReason::Click)));
        // where the page cannot see clicks elsewhere, leaving closes it
        c.collapse_click_on_exit = true;
        c.handle_pointer_exited(None);
        assert_eq!(c.status, Status::Closed);
    }

    #[test]
    fn closing_sets_the_state_at_once() {
        let mut c = opened(OpenReason::Hover, Surface::session_list(), None);
        c.notch_close();
        assert_eq!((c.status, c.reason, c.has_pending_auto_collapse()), (Status::Closed, None, false));
    }

    #[test]
    fn a_completion_card_needs_the_pointer_to_enter_before_leaving_closes_it() {
        let done = facts(Phase::Completed);
        let mut c = opened(OpenReason::Notification, Surface::card("session-1"), done);
        assert!(c.should_auto_collapse_on_mouse_leave(done));
        c.handle_pointer_exited(done);
        assert_eq!((c.status, c.reason), (Status::Opened, Some(OpenReason::Notification)), "never entered: stays");
        c.note_pointer_inside(done);
        c.handle_pointer_exited(done);
        assert_eq!((c.status, c.reason), (Status::Closed, None));
    }

    #[test]
    fn the_timed_collapse_waits_while_the_pointer_is_inside() {
        let done = facts(Phase::Completed);
        let mut c = opened(OpenReason::Notification, Surface::card("session-1"), done);
        assert!(!c.should_defer_timed_collapse());
        c.note_pointer_inside(done);
        assert!(c.should_defer_timed_collapse());
        c.handle_pointer_exited(done);
        assert_eq!(c.status, Status::Closed);
    }

    #[test]
    fn a_completion_card_closes_after_the_delay_and_hover_cancels_it() {
        let done = facts(Phase::Completed);
        let mut c = Coordinator { card_secs: 10, ..Default::default() };
        assert!(c.present_notification(Surface::card("session-1"), T0, done));
        assert!(c.has_pending_auto_collapse());
        assert!(!c.tick(T0 + 9_999, done));
        assert_eq!(c.status, Status::Opened);
        assert!(c.tick(T0 + 10_000, done));
        assert_eq!((c.status, c.reason), (Status::Closed, None));

        assert!(c.present_notification(Surface::card("session-1"), T0 + 20_000, done));
        c.note_pointer_inside(done);
        assert!(!c.has_pending_auto_collapse(), "the pointer on the card cancels the timer");
        assert!(c.should_defer_timed_collapse());
        assert_eq!((c.status, c.reason), (Status::Opened, Some(OpenReason::Notification)));
    }

    #[test]
    fn a_pointer_already_on_the_card_when_it_opens_cancels_the_timer_at_once() {
        let done = facts(Phase::Completed);
        let mut c = opened(OpenReason::Notification, Surface::card("s"), done);
        c.pointer_inside = true;
        c.update_auto_collapse(T0, done);
        assert!(!c.has_pending_auto_collapse());
    }

    #[test]
    fn an_approval_card_never_times_out() {
        let ask = facts(Phase::WaitingForApproval);
        let mut c = Coordinator::default();
        assert!(c.present_notification(Surface::card("s"), T0, ask));
        assert!(!c.has_pending_auto_collapse());
        assert!(!c.tick(T0 + 3_600_000, ask));
        assert!(!c.should_auto_collapse_on_mouse_leave(ask));
        c.note_pointer_inside(ask);
        c.handle_pointer_exited(ask);
        assert_eq!(c.status, Status::Opened);
    }

    #[test]
    fn a_hovered_card_is_not_replaced_by_another_notification() {
        let ask = facts(Phase::WaitingForApproval);
        let mut c = opened(OpenReason::Notification, Surface::card("current-session"), ask);
        c.note_pointer_inside(ask);
        let cmd_before = c.cmd_seq;
        assert!(!c.can_present(&Surface::card("incoming-session")));
        assert!(!c.present_notification(Surface::card("incoming-session"), T0, ask));
        assert_eq!((c.status, c.reason, c.surface.clone(), c.cmd_seq), (Status::Opened, Some(OpenReason::Notification), Surface::card("current-session"), cmd_before));
        // the same card again is fine (it refreshes)
        assert!(c.present_notification(Surface::card("current-session"), T0, ask));
        // and once the pointer left, the next one replaces it
        let mut free = opened(OpenReason::Notification, Surface::card("current-session"), ask);
        assert!(free.present_notification(Surface::card("incoming-session"), T0, ask));
        assert_eq!(free.surface, Surface::card("incoming-session"));
    }

    #[test]
    fn a_list_the_user_opened_by_hand_is_not_taken_over_by_a_notification() {
        let c = opened(OpenReason::Click, Surface::session_list(), None);
        assert!(!c.can_present(&Surface::card("x")), "Open Island only presents while closed or already showing a notification");
        let closed = Coordinator::default();
        assert!(closed.can_present(&Surface::card("x")));
    }

    #[test]
    fn a_card_whose_request_is_gone_closes_or_falls_back_to_the_list() {
        let mut c = opened(OpenReason::Notification, Surface::card("s"), facts(Phase::WaitingForApproval));
        c.reconcile(T0, facts(Phase::Running));
        assert_eq!(c.status, Status::Closed);
        let mut by_hand = opened(OpenReason::Click, Surface::card("s"), facts(Phase::WaitingForApproval));
        by_hand.reconcile(T0, None);
        assert_eq!((by_hand.status, by_hand.surface.clone()), (Status::Opened, Surface::session_list()));
        let mut still = opened(OpenReason::Notification, Surface::card("s"), facts(Phase::Completed));
        still.reconcile(T0, facts(Phase::Completed));
        assert!(still.has_pending_auto_collapse(), "a finished card keeps its timer");
    }

    #[test]
    fn answering_dismisses_the_card_of_that_session_only() {
        let mut c = opened(OpenReason::Notification, Surface::card("a"), facts(Phase::WaitingForApproval));
        c.dismiss_for_session("b");
        assert_eq!(c.status, Status::Opened);
        c.dismiss_for_session("a");
        assert_eq!(c.status, Status::Closed);
        let mut list = opened(OpenReason::Click, Surface::card("a"), None);
        list.dismiss_for_session("a");
        assert_eq!(list.status, Status::Opened, "only a notification closes");
    }

    #[test]
    fn show_all_turns_a_card_into_the_list() {
        let mut c = opened(OpenReason::Notification, Surface::card("a"), facts(Phase::Completed));
        c.expand_to_session_list(true);
        assert_eq!((c.surface.clone(), c.reason, c.has_pending_auto_collapse()), (Surface::session_list(), Some(OpenReason::Click), false));
        let mut pending = opened(OpenReason::Notification, Surface::card("a"), facts(Phase::WaitingForApproval));
        pending.expand_to_session_list(false);
        assert_eq!(pending.surface, Surface::card("a"), "a pending request stays expanded");
    }

    #[test]
    fn a_jump_closes_the_island() {
        let mut c = opened(OpenReason::Click, Surface::session_list(), None);
        c.dismiss_for_jump();
        assert_eq!(c.status, Status::Closed);
        let before = c.cmd_seq;
        c.dismiss_for_jump();
        assert_eq!(c.cmd_seq, before, "nothing to close");
    }

    // ── KeepNotchOpenUntilDecisionTests

    #[test]
    fn keep_open_is_off_by_default_so_a_click_elsewhere_still_dismisses() {
        let c = opened(OpenReason::Notification, Surface::card("s"), facts(Phase::WaitingForApproval));
        assert!(!c.should_block_dismiss(false, true));
    }

    #[test]
    fn keep_open_blocks_while_a_listed_session_needs_a_decision() {
        let c = opened(OpenReason::Notification, Surface::card("s"), facts(Phase::WaitingForApproval));
        assert!(c.should_block_dismiss(true, true));
        assert!(!c.should_block_dismiss(true, false), "a hidden subagent waiting on its parent does not pin the island, nor do running sessions");
        let closed = Coordinator::default();
        assert!(!closed.should_block_dismiss(true, true));
    }

    // ── open, toggle, sync, boot, pop

    #[test]
    fn the_page_opening_the_island_sends_no_command_back_but_ours_does() {
        let mut c = Coordinator::default();
        c.sync_from_page(true, Some(OpenReason::Hover), T0, None);
        assert_eq!((c.status, c.reason, c.cmd_seq), (Status::Opened, Some(OpenReason::Hover), 0));
        c.sync_from_page(true, Some(OpenReason::Click), T0, None);
        assert_eq!(c.reason, Some(OpenReason::Hover), "already open: nothing changes");
        c.sync_from_page(false, None, T0, None);
        assert_eq!((c.status, c.cmd_seq), (Status::Closed, 0));
        c.toggle(T0, None);
        assert_eq!((c.status, c.cmd), (Status::Opened, Some(Cmd::Open(OpenReason::Click))));
        c.toggle(T0, None);
        assert_eq!((c.status, c.cmd, c.cmd_seq), (Status::Closed, Some(Cmd::Close), 2));
    }

    #[test]
    fn the_boot_animation_opens_briefly_and_only_closes_its_own_opening() {
        let mut c = Coordinator::default();
        c.perform_boot(T0);
        assert!(!c.tick(T0 + 499, None));
        assert!(c.tick(T0 + 500, None));
        assert_eq!((c.status, c.reason), (Status::Opened, Some(OpenReason::Boot)));
        assert!(c.tick(T0 + 2_000, None));
        assert_eq!(c.status, Status::Closed);
        let mut taken = Coordinator::default();
        taken.perform_boot(T0);
        taken.tick(T0 + 500, None);
        taken.reason = Some(OpenReason::Click);
        taken.tick(T0 + 2_000, None);
        assert_eq!(taken.status, Status::Opened, "the user took over");
    }

    #[test]
    fn the_pop_is_a_short_closed_state() {
        let mut c = Coordinator::default();
        c.notch_pop(T0);
        assert_eq!(c.status, Status::Popping);
        c.tick(T0 + 299, None);
        assert_eq!(c.status, Status::Popping);
        c.tick(T0 + 300, None);
        assert_eq!(c.status, Status::Closed);
        let mut open = opened(OpenReason::Click, Surface::session_list(), None);
        open.notch_pop(T0);
        assert_eq!(open.status, Status::Opened);
    }

    #[test]
    fn ignoring_the_pointer_exit_is_a_harness_switch() {
        let mut c = opened(OpenReason::Hover, Surface::session_list(), None);
        c.ignore_pointer_exit = true;
        c.handle_pointer_exited(None);
        assert_eq!(c.status, Status::Opened);
    }

    // ── a card's answers

    #[test]
    fn an_approval_button_is_one_decision() {
        assert_eq!(Approval::Deny.decision(), ("deny", None, false));
        assert_eq!(Approval::AllowOnce.decision(), ("allow", None, false));
        assert_eq!(Approval::AlwaysAllow(1).decision(), ("allow", Some(1), false));
        assert_eq!((Approval::Grant("bypass").decision(), Approval::Grant("bypass").grant()), (("allow", None, false), Some("bypass")));
        assert_eq!((Approval::AllowOnce.grant(), Approval::AlwaysAllow(0).grant(), Approval::Deny.grant()), (None, None, None));
        assert_eq!((Approval::grant_named("always"), Approval::grant_named("bypass"), Approval::grant_named("root")), (Some(Approval::Grant("always")), Some(Approval::Grant("bypass")), None));
        assert_eq!(Approval::DenyAndStop.decision(), ("deny", None, true));
    }

    fn opt(label: &str) -> QuestionOption {
        QuestionOption { label: label.into(), ..Default::default() }
    }
    fn other() -> QuestionOption {
        QuestionOption { label: "Other".into(), allows_freeform: true, ..Default::default() }
    }
    fn item(q: &str, multi: bool, options: Vec<QuestionOption>) -> QuestionItem {
        QuestionItem { question: q.into(), header: q.into(), options, multi_select: multi }
    }

    #[test]
    fn a_single_choice_pick_is_toggled_and_replaced() {
        let mut f = QuestionForm::new(vec![item("DB?", false, vec![opt("Postgres"), opt("SQLite")])]);
        assert!(!f.can_submit());
        f.toggle("DB?", "Postgres");
        assert!(f.is_selected("DB?", "Postgres") && f.can_submit() && f.has_complete_selection());
        f.toggle("DB?", "SQLite");
        assert!(!f.is_selected("DB?", "Postgres") && f.is_selected("DB?", "SQLite"));
        f.toggle("DB?", "SQLite");
        assert!(!f.can_submit(), "a second tap clears it");
        f.toggle("nothing", "x");
    }

    #[test]
    fn a_multiple_choice_collects_picks_in_the_listed_order() {
        let mut f = QuestionForm::new(vec![item("Extras?", true, vec![opt("Auth"), opt("Logs"), opt("Cache")])]);
        f.toggle("Extras?", "Cache");
        f.toggle("Extras?", "Auth");
        assert_eq!(f.answer_map(), [("Extras?".to_string(), "Auth, Cache".to_string())]);
        f.toggle("Extras?", "Cache");
        assert_eq!(f.answer_map(), [("Extras?".to_string(), "Auth".to_string())]);
    }

    #[test]
    fn a_freeform_option_needs_its_text_and_answers_with_it() {
        let mut f = QuestionForm::new(vec![item("DB?", false, vec![opt("Postgres"), other()])]);
        f.toggle("DB?", "Other");
        assert!(!f.has_complete_selection(), "Other without text is not an answer");
        assert!(f.submission().is_none());
        f.set_freeform("DB?", "Other", "  DuckDB ");
        assert!(f.has_complete_selection());
        assert_eq!(f.answer_map(), [("DB?".to_string(), "DuckDB".to_string())]);
        assert_eq!(f.submit_title(), "Send answer");
    }

    #[test]
    fn every_question_needs_an_answer_before_the_form_can_go() {
        let mut f = QuestionForm::new(vec![item("A?", false, vec![opt("1"), opt("2")]), item("B?", false, vec![opt("x")])]);
        f.toggle("A?", "1");
        assert!(!f.can_submit());
        assert_eq!(f.submit_title(), "Submit", "two questions: no single answer to name");
        f.toggle("B?", "x");
        assert_eq!(f.submission(), Some(Submission::Answers(vec![("A?".into(), "1".into()), ("B?".into(), "x".into())])));
        assert_eq!(f.bridge_answers().map(|a| a.len()), Some(2));
    }

    #[test]
    fn a_typed_reply_wins_and_picking_clears_it() {
        let mut f = QuestionForm::new(vec![item("DB?", false, vec![opt("Postgres")])]);
        f.set_typed("  something else ");
        assert!(f.can_submit());
        assert_eq!(f.submit_title(), "Send reply");
        assert_eq!(f.submission(), Some(Submission::Typed("something else".into())));
        assert_eq!(f.bridge_answers(), Some(vec![("DB?".to_string(), "something else".to_string())]));
        f.toggle("DB?", "Postgres");
        assert_eq!(f.submission(), Some(Submission::Answers(vec![("DB?".into(), "Postgres".into())])), "choosing an option clears the typed text");
        // a typed reply fills the questions that have no pick
        let mut two = QuestionForm::new(vec![item("A?", false, vec![opt("1")]), item("B?", false, vec![opt("x")])]);
        two.toggle("A?", "1");
        two.set_typed("free");
        assert_eq!(two.bridge_answers(), Some(vec![("A?".to_string(), "free".to_string()), ("B?".to_string(), "free".to_string())]));
    }

    #[test]
    fn a_form_with_no_questions_only_takes_a_typed_reply() {
        let mut f = QuestionForm::new(vec![]);
        assert!(!f.can_submit());
        f.set_typed("hello");
        assert!(f.can_submit());
        assert_eq!(f.submission(), Some(Submission::Typed("hello".into())));
        assert_eq!(f.bridge_answers(), None, "the bridge needs a question to attach it to");
    }

    #[test]
    fn card_facts_come_from_the_session() {
        let s = IslandSession { phase: Phase::WaitingForApproval, permission: Some(PermissionCard::default()), question: Some(QuestionCard::default()), ..Default::default() };
        assert_eq!(Facts::of(&s), Facts { phase: Phase::WaitingForApproval, has_permission: true, has_question: true });
    }
}
