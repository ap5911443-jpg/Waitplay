//! Windows: telling the terminals and windows of several running agents apart. Everything here is pure (process lists, window titles and
//! tab names go in, a choice comes out) so the decisions are tested without a desktop; `platform/win_session.rs` gathers the facts
//! (UI Automation tab strip, console titles, process environments) and acts on the choice.
//!
//! How a session finds its Windows Terminal tab (several tabs, one or more windows; Windows Terminal keeps all its windows in one process):
//! 1. the agent's process, or any live process whose environment carries the session's `WT_SESSION` (the hook's parent may be gone),
//!    gives the agent's console; the pseudo console window of that console is owned by the terminal window of the tab, which is exact;
//! 2. the tab is the one whose name is the console's title (the agent sets it, Windows Terminal shows it); when several tabs share the
//!    name, the creation order of the window's console hosts (Windows Terminal appends tabs) breaks the tie;
//! 3. a renamed tab matches no title: the creation order alone picks it, but only while the number of tabs equals the number of console
//!    hosts (otherwise the order says nothing).

#![allow(dead_code)] // the Windows half uses all of it; other builds and the tests use what they need

/// Title with spinner/emoji/status glyphs removed: ASCII only, leading punctuation trimmed. What an agent's title and the tab that shows
/// it have in common while the spinner turns.
pub fn stable_title(name: &str) -> String {
    let ascii: String = name.chars().filter(|c| (' '..'\u{7f}').contains(c)).collect();
    ascii.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()).trim().to_string()
}

// ------------------------------------------------------------------------------------------------------------------- picking a tab

/// Where a tab's console host stands among those of its window: 0-based `position` of `of` (the order the tabs were opened in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Order {
    pub position: usize,
    pub of: usize,
}

/// What the choice of a tab rests on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    /// Exactly one tab carries the console's title.
    Title,
    /// Several tabs carry the title, the console hosts' order picks one of them.
    TitleAndOrder,
    /// The title matches no tab (renamed tab) or only part of one; the order picks the tab.
    Order,
    /// Only the title was known and it is shared: the first of the tabs that have it.
    Guess,
}

impl Basis {
    fn rank(self) -> u8 {
        match self {
            Basis::Title => 3,
            Basis::TitleAndOrder => 2,
            Basis::Order => 1,
            Basis::Guess => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabPick {
    pub index: usize,
    pub basis: Basis,
    /// How many tabs carried the same title as the console (1 unless the title is shared).
    pub same_title: usize,
}

/// The tab of `tabs` (names as the tab strip shows them) that belongs to the agent whose console is titled `console_title` and whose
/// console host stands at `order`.
pub fn pick_tab(tabs: &[String], console_title: Option<&str>, order: Option<Order>) -> Option<TabPick> {
    if tabs.is_empty() {
        return None;
    }
    let names: Vec<String> = tabs.iter().map(|t| stable_title(t)).collect();
    // the order only counts while every tab has its console host
    let by_order = order.filter(|o| o.of == tabs.len() && o.position < tabs.len()).map(|o| o.position);
    if let Some(title) = console_title.map(stable_title).filter(|t| !t.is_empty()) {
        let same: Vec<usize> = (0..names.len()).filter(|&i| names[i] == title).collect();
        match same.len() {
            1 => return Some(TabPick { index: same[0], basis: Basis::Title, same_title: 1 }),
            n if n > 1 => {
                return Some(match by_order.filter(|o| same.contains(o)) {
                    Some(o) => TabPick { index: o, basis: Basis::TitleAndOrder, same_title: n },
                    None => TabPick { index: same[0], basis: Basis::Guess, same_title: n },
                })
            }
            _ => {}
        }
        // the tab may show more or less than the console says (a suffix the terminal adds): one tab that contains it, or that it contains
        if title.len() >= 8 {
            let part: Vec<usize> = (0..names.len()).filter(|&i| names[i].len() >= 8 && (names[i].contains(&title) || title.contains(&names[i]))).collect();
            if part.len() == 1 {
                return Some(TabPick { index: part[0], basis: Basis::Title, same_title: 1 });
            }
        }
    }
    by_order.map(|index| TabPick { index, basis: Basis::Order, same_title: 0 })
}

/// A Windows Terminal window as read from its tab strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermWindow {
    pub id: u64,
    pub tabs: Vec<String>,
}

/// The best (window, tab) over `windows`: the pick with the firmest basis; the first window (the one used most recently) on a tie.
pub fn pick_in_windows(windows: &[TermWindow], console_title: Option<&str>, order: Option<Order>) -> Option<(usize, TabPick)> {
    let mut best: Option<(usize, TabPick)> = None;
    for (w, win) in windows.iter().enumerate() {
        if let Some(p) = pick_tab(&win.tabs, console_title, order) {
            if best.as_ref().is_none_or(|(_, b)| p.basis.rank() > b.basis.rank()) {
                best = Some((w, p));
            }
        }
    }
    best
}

/// What to tell the user about a choice (the log line and, for a shaky one, the notice).
pub fn describe_pick(tab_name: &str, pick: &TabPick) -> String {
    let name = stable_title(tab_name);
    let name = if name.is_empty() { tab_name.trim().to_string() } else { name };
    match pick.basis {
        Basis::Title => format!("Selected the Windows Terminal tab \"{name}\"."),
        Basis::TitleAndOrder => format!("{} tabs are titled \"{name}\"; selected tab {} by the order the terminals were opened in.", pick.same_title, pick.index + 1),
        Basis::Order => format!("Selected Windows Terminal tab {} (\"{name}\") by the order the terminals were opened in; the tab's title does not match the agent's.", pick.index + 1),
        Basis::Guess => format!("{} tabs are titled \"{name}\" and nothing tells them apart; selected the first one (tab {}).", pick.same_title, pick.index + 1),
    }
}

/// The tab names once they have stopped changing: right after a minimised window is restored the terminal reports a partial strip, so
/// two reads in a row must agree (`wait` sleeps between them). Titles are compared without their spinner glyphs (an agent's tab turns
/// one all the time), the names of the later read are returned. `None` when the strip never answers or never settles within `tries`.
pub fn settled_tabs(mut read: impl FnMut() -> Option<Vec<String>>, mut wait: impl FnMut(), tries: usize) -> Option<Vec<String>> {
    let key = |tabs: &[String]| tabs.iter().map(|t| stable_title(t)).collect::<Vec<_>>();
    let mut last: Option<Vec<String>> = None;
    for i in 0..tries {
        if i > 0 {
            wait();
        }
        match read().filter(|t| !t.is_empty()) {
            Some(now) if last.as_ref().is_some_and(|l| key(l) == key(&now)) => return Some(now),
            Some(now) => last = Some(now),
            None => last = None,
        }
    }
    None
}

// ------------------------------------------------------------------------------------------------------------------------ processes

/// One process: id, parent id, lower-cased executable stem, creation time (any monotonic unit; 0 when unknown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub stem: String,
    pub created: u64,
}

fn is_console_host(stem: &str) -> bool {
    matches!(stem, "openconsole" | "conhost")
}

/// Where the console host `mine` stands among `hosts` (process id, creation time), the console hosts of one terminal window: one per
/// tab, in the order the tabs were opened.
pub fn window_order(hosts: &[(u32, u64)], mine: u32) -> Option<Order> {
    let mut sorted: Vec<(u32, u64)> = hosts.to_vec();
    sorted.sort_by_key(|&(pid, created)| (created, pid));
    sorted.dedup_by_key(|h| h.0);
    let position = sorted.iter().position(|h| h.0 == mine)?;
    Some(Order { position, of: sorted.len() })
}

/// Where the console host that owns `pid` stands among the console hosts directly under the terminal process `window_pid` (one per
/// tab, in the order the tabs were opened). Only right when that process has a single window (Windows Terminal keeps all its windows
/// in one process), so [`window_order`] is used whenever the console tells its window. A child that is older than `window_pid` is a
/// recycled parent id, not a child.
pub fn console_order(procs: &[Proc], pid: u32, window_pid: u32) -> Option<Order> {
    let by_pid = |p: u32| procs.iter().find(|x| x.pid == p);
    let window = by_pid(window_pid)?;
    let is_child = |x: &Proc| x.ppid == window_pid && (window.created == 0 || x.created == 0 || x.created >= window.created);
    let mut cur = by_pid(pid)?;
    let mut root = None;
    for _ in 0..32 {
        if is_child(cur) {
            root = Some(cur.pid);
            break;
        }
        cur = by_pid(cur.ppid)?;
    }
    let root = root?;
    let mut hosts: Vec<&Proc> = procs.iter().filter(|x| is_child(x) && is_console_host(&x.stem)).collect();
    hosts.sort_by_key(|x| (x.created, x.pid));
    let position = hosts.iter().position(|x| x.pid == root)?;
    Some(Order { position, of: hosts.len() })
}

/// The ancestor of `pid` (itself included) whose executable stem is one of `stems`, nearest first.
pub fn ancestor_with_stem(procs: &[Proc], pid: u32, stems: &[&str]) -> Option<u32> {
    let mut cur = procs.iter().find(|x| x.pid == pid)?;
    for _ in 0..32 {
        if stems.contains(&cur.stem.as_str()) {
            return Some(cur.pid);
        }
        cur = procs.iter().find(|x| x.pid == cur.ppid && x.pid != cur.pid)?;
    }
    None
}

/// The processes of an agent program that are not helpers of another one (an agent starts workers of its own executable): one per
/// running agent.
pub fn agent_roots(procs: &[Proc], stems: &[&str]) -> Vec<u32> {
    let mut roots: Vec<&Proc> = procs
        .iter()
        .filter(|p| stems.contains(&p.stem.as_str()))
        .filter(|p| !procs.iter().any(|q| q.pid == p.ppid && stems.contains(&q.stem.as_str()) && (q.created == 0 || p.created == 0 || q.created <= p.created)))
        .collect();
    roots.sort_by_key(|p| (p.created, p.pid));
    roots.into_iter().map(|p| p.pid).collect()
}

// -------------------------------------------------------------------------------------------------------------- IDE and app windows

/// The last folder name of a path in either slash style.
pub fn folder_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("")
}

fn find_window(windows: &[(u64, String)], name: &str, loose: bool) -> Option<u64> {
    if name.len() < 2 {
        return None;
    }
    let segments = |title: &str| -> Vec<String> { title.to_lowercase().split(" - ").map(|s| s.trim().trim_start_matches(['\u{25cf}', '*', ' ']).to_string()).collect() };
    windows
        .iter()
        .find(|(_, t)| segments(t).iter().any(|s| s == name))
        .or_else(|| windows.iter().find(|(_, t)| loose && t.to_lowercase().contains(name)))
        .map(|(id, _)| *id)
}

/// The window (of `windows`, front to back) that has the folder `folder` open: an editor's title carries the folder name, as
/// `file - folder - Editor`. A title segment that is exactly the name beats one that only contains it. `None` when none does.
pub fn window_for_folder(windows: &[(u64, String)], folder: &str) -> Option<u64> {
    find_window(windows, &folder_name(folder).to_lowercase(), true)
}

/// [`window_for_folder`] for the folder of an agent that may run in a sub-folder of the workspace the IDE window has open: the path
/// itself first, then each parent up to five levels, so the closest workspace wins.
pub fn window_for_path(windows: &[(u64, String)], path: &str) -> Option<u64> {
    let mut cur = path.trim_end_matches(['/', '\\']);
    for level in 0..6 {
        // a parent's name (`src`, `projects`) is too common to be found inside a title: only a whole title segment counts
        if let Some(id) = find_window(windows, &folder_name(cur).to_lowercase(), level == 0) {
            return Some(id);
        }
        match cur.rfind(['/', '\\']) {
            Some(i) if i > 0 && !cur[..i].ends_with(':') => cur = &cur[..i],
            _ => return None,
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------------------- process environments

/// The value of `name` (case-insensitive) in an environment block as `NtQueryInformationProcess` hands it out: `NAME=value` entries
/// separated by NUL. Entries that start with `=` (`=C:=C:\work`) are per-drive folders, their name starts after that sign.
pub fn env_in_block(block: &[u16], name: &str) -> Option<String> {
    for entry in block.split(|&c| c == 0) {
        if entry.is_empty() {
            break;
        }
        let s = String::from_utf16_lossy(entry);
        let Some((at, _)) = s.char_indices().skip(1).find(|(_, c)| *c == '=') else { continue };
        if s[..at].eq_ignore_ascii_case(name) {
            return Some(s[at + 1..].to_string());
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------------------- the legacy terminal registry

/// The number in a terminal label of the old OMP extension ("Term - 3", `term3-session`, `omp-term-3`).
pub fn terminal_slot(text: &str) -> Option<u32> {
    let lower = text.to_ascii_lowercase();
    let at = lower.find("term")? + 4;
    let digits: String = lower[at..].trim_start_matches([' ', '-', '_']).chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|n| *n > 0)
}

/// The processes the old OMP extension's registry file (`{"pids": {"<pid>": <slot>}}`) holds for `slot`.
pub fn registry_pids(json: &str, slot: u32) -> Vec<u32> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return Vec::new() };
    let Some(pids) = v.get("pids").and_then(|p| p.as_object()) else { return Vec::new() };
    pids.iter().filter(|(_, s)| s.as_u64() == Some(slot as u64)).filter_map(|(p, _)| p.parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }
    fn proc(pid: u32, ppid: u32, stem: &str, created: u64) -> Proc {
        Proc { pid, ppid, stem: stem.to_string(), created }
    }

    // ----- tab choice

    #[test]
    fn a_title_picks_its_tab_through_the_spinner_and_emoji() {
        let tabs = names(&["\u{3c0} \u{280b} \u{1f4dc} HIST: Fix hooks, decoding, and installers", "\u{3c0} > \u{1f9e0} RAM: Reduce RAM usage on Windows"]);
        // the spinner turned since the tab was read
        let pick = pick_tab(&tabs, Some("\u{3c0} \u{2819} \u{1f4dc} HIST: Fix hooks, decoding, and installers"), None).unwrap();
        assert_eq!((pick.index, pick.basis), (0, Basis::Title));
        let pick = pick_tab(&tabs, Some("\u{3c0} > \u{1f9e0} RAM: Reduce RAM usage on Windows"), None).unwrap();
        assert_eq!((pick.index, pick.basis), (1, Basis::Title));
    }

    #[test]
    fn two_tabs_with_one_title_are_told_apart_by_the_order_the_terminals_were_opened_in() {
        let tabs = names(&["pi: build", "pi: build"]);
        let second = pick_tab(&tabs, Some("pi: build"), Some(Order { position: 1, of: 2 })).unwrap();
        assert_eq!((second.index, second.basis, second.same_title), (1, Basis::TitleAndOrder, 2));
        let first = pick_tab(&tabs, Some("pi: build"), Some(Order { position: 0, of: 2 })).unwrap();
        assert_eq!((first.index, first.basis), (0, Basis::TitleAndOrder));
    }

    #[test]
    fn a_shared_title_without_a_usable_order_is_a_guess_and_says_so() {
        let tabs = names(&["pi: build", "pi: build", "notes"]);
        // 2 console hosts for 3 tabs: the order means nothing
        let pick = pick_tab(&tabs, Some("pi: build"), Some(Order { position: 1, of: 2 })).unwrap();
        assert_eq!((pick.index, pick.basis, pick.same_title), (0, Basis::Guess, 2));
        assert!(describe_pick(&tabs[pick.index], &pick).contains("2 tabs are titled"));
        // an order that points at a tab with another title does not override the title
        let pick = pick_tab(&tabs, Some("pi: build"), Some(Order { position: 2, of: 3 })).unwrap();
        assert_eq!((pick.index, pick.basis), (0, Basis::Guess));
    }

    #[test]
    fn a_renamed_tab_is_found_by_order_only_when_every_tab_has_its_console_host() {
        let tabs = names(&["my own name", "pi: build"]);
        let pick = pick_tab(&tabs, Some("pi: other task"), Some(Order { position: 0, of: 2 })).unwrap();
        assert_eq!((pick.index, pick.basis), (0, Basis::Order));
        assert_eq!(pick_tab(&tabs, Some("pi: other task"), Some(Order { position: 0, of: 3 })), None);
        assert_eq!(pick_tab(&tabs, None, None), None);
        assert_eq!(pick_tab(&[], Some("x"), Some(Order { position: 0, of: 0 })), None);
    }

    #[test]
    fn a_tab_that_adds_to_the_title_still_matches_when_it_is_the_only_one() {
        let tabs = names(&["Claude Code - refactor the parser (admin)", "notes"]);
        let pick = pick_tab(&tabs, Some("Claude Code - refactor the parser"), None).unwrap();
        assert_eq!((pick.index, pick.basis), (0, Basis::Title));
    }

    #[test]
    fn the_window_with_the_firmest_pick_wins_and_the_first_wins_a_tie() {
        let windows = [
            TermWindow { id: 1, tabs: names(&["pi: build", "pi: build"]) },
            TermWindow { id: 2, tabs: names(&["pi: build", "logs"]) },
            TermWindow { id: 3, tabs: names(&["pi: build"]) },
        ];
        // window 1 shares the title, windows 2 and 3 hold it once: the first of those
        let (w, pick) = pick_in_windows(&windows, Some("pi: build"), None).unwrap();
        assert_eq!((windows[w].id, pick.basis), (2, Basis::Title));
        assert_eq!(pick_in_windows(&windows[..1], Some("pi: build"), Some(Order { position: 1, of: 2 })).unwrap().1.index, 1);
        assert_eq!(pick_in_windows(&windows, Some("nothing like it"), None), None);
    }

    #[test]
    fn a_restored_window_is_read_again_until_its_tab_strip_stops_changing() {
        // minimised: nothing, then a partial strip, then the whole strip twice
        let mut reads = vec![None, Some(names(&["a"])), Some(names(&["a", "b"])), Some(names(&["a", "b"])), Some(names(&["a", "b", "c"]))].into_iter();
        let mut waits = 0;
        let tabs = settled_tabs(|| reads.next().flatten(), || waits += 1, 6).unwrap();
        assert_eq!(tabs, names(&["a", "b"]));
        assert_eq!(waits, 3);
        // a strip that never answers is not a guess
        assert_eq!(settled_tabs(|| None, || {}, 4), None);
        // one that never stops changing is not either
        let mut n = 0;
        assert_eq!(settled_tabs(|| { n += 1; Some(vec!["t".repeat(n)]) }, || {}, 5), None);
        // a spinner that turns between two reads is not a change
        let mut spin = ["\u{280b} HIST: build", "\u{2819} HIST: build"].into_iter();
        assert_eq!(settled_tabs(|| spin.next().map(|t| vec![t.to_string()]), || {}, 4), Some(names(&["\u{2819} HIST: build"])));
    }

    // ----- processes

    fn terminal() -> Vec<Proc> {
        // WindowsTerminal(100) -> OpenConsole(110) -> pwsh(111) -> omp(112) -> omp worker(113)
        //                      -> OpenConsole(120) -> pwsh(121) -> omp(122)
        vec![
            proc(100, 1, "windowsterminal", 10),
            proc(110, 100, "openconsole", 20),
            proc(111, 110, "powershell", 21),
            proc(112, 111, "omp", 22),
            proc(113, 112, "omp", 23),
            proc(120, 100, "openconsole", 30),
            proc(121, 120, "powershell", 31),
            proc(122, 121, "omp", 32),
            // not a tab: a program that names the terminal as its parent id after the id was recycled
            proc(900, 100, "chrome", 5),
        ]
    }

    #[test]
    fn the_console_order_follows_the_tabs_in_the_order_they_were_opened() {
        let p = terminal();
        assert_eq!(console_order(&p, 112, 100), Some(Order { position: 0, of: 2 }));
        assert_eq!(console_order(&p, 113, 100), Some(Order { position: 0, of: 2 })); // a worker belongs to its agent's tab
        assert_eq!(console_order(&p, 122, 100), Some(Order { position: 1, of: 2 }));
        assert_eq!(console_order(&p, 122, 999), None);
        assert_eq!(console_order(&p, 5000, 100), None);
    }

    #[test]
    fn the_order_is_the_creation_order_not_the_process_id_order() {
        // the tab that was opened first got the higher process id
        let p = vec![proc(100, 1, "windowsterminal", 10), proc(300, 100, "openconsole", 20), proc(200, 100, "openconsole", 30), proc(301, 300, "powershell", 21), proc(201, 200, "powershell", 31)];
        assert_eq!(console_order(&p, 301, 100), Some(Order { position: 0, of: 2 }));
        assert_eq!(console_order(&p, 201, 100), Some(Order { position: 1, of: 2 }));
    }

    #[test]
    fn the_console_hosts_of_one_window_are_ordered_by_creation() {
        // two windows share one terminal process: this window's tabs were opened at 20 and 50, the other window's in between
        let hosts = [(300, 50), (100, 20)];
        assert_eq!(window_order(&hosts, 100), Some(Order { position: 0, of: 2 }));
        assert_eq!(window_order(&hosts, 300), Some(Order { position: 1, of: 2 }));
        assert_eq!(window_order(&hosts, 999), None);
        assert_eq!(window_order(&[(100, 20), (100, 20)], 100), Some(Order { position: 0, of: 1 }));
    }

    #[test]
    fn the_terminal_above_an_agent_and_the_agents_themselves() {
        let p = terminal();
        assert_eq!(ancestor_with_stem(&p, 122, &["windowsterminal"]), Some(100));
        assert_eq!(ancestor_with_stem(&p, 122, &["code"]), None);
        assert_eq!(agent_roots(&p, &["omp"]), vec![112, 122]); // the worker is not an agent of its own
    }

    // ----- windows of an IDE

    #[test]
    fn the_ide_window_is_the_one_that_has_the_folder_open() {
        let windows = vec![(1, "api - Antigravity IDE".to_string()), (2, "main.rs - founderhub - Antigravity IDE".to_string()), (3, "founderhub-docs - Antigravity IDE".to_string())];
        assert_eq!(window_for_folder(&windows, "c:/Users/ASUS/founderhub"), Some(2)); // a whole segment beats a longer folder name
        assert_eq!(window_for_folder(&windows, "C:\\Users\\ASUS\\api\\"), Some(1));
        assert_eq!(window_for_folder(&windows, "c:/Users/ASUS/other"), None);
        assert_eq!(window_for_folder(&windows, ""), None);
        let marked = vec![(7, "\u{25cf} lib.rs - founderhub [WSL: Ubuntu] - Visual Studio Code".to_string())];
        assert_eq!(window_for_folder(&marked, "/home/me/founderhub"), Some(7));
    }

    #[test]
    fn an_agent_in_a_sub_folder_finds_the_window_of_the_workspace_above_it() {
        let windows = vec![(1, "notes - Antigravity IDE".to_string()), (2, "founderhub - Antigravity IDE".to_string())];
        assert_eq!(window_for_path(&windows, "c:/Users/ASUS/founderhub/crates/app"), Some(2));
        assert_eq!(window_for_path(&windows, "c:/Users/ASUS/other"), None);
        assert_eq!(window_for_path(&windows, "c:/"), None);
        assert_eq!(window_for_path(&windows, ""), None);
    }

    // ----- process environments

    #[test]
    fn a_session_is_looked_up_by_its_windows_terminal_guid_in_an_environment_block() {
        let block: Vec<u16> = "=C:=C:\\work\0Path=C:\\bin\0wt_session=7B1E-02\0TERM=x\0\0".encode_utf16().collect();
        assert_eq!(env_in_block(&block, "WT_SESSION").as_deref(), Some("7B1E-02"));
        assert_eq!(env_in_block(&block, "=C:").as_deref(), Some("C:\\work")); // a per-drive folder: its name starts after the leading sign
        assert_eq!(env_in_block(&block, "NOPE"), None);
        assert_eq!(env_in_block(&[], "WT_SESSION"), None);
    }

    // ----- the legacy registry

    #[test]
    fn the_old_extension_names_its_terminals_by_slot() {
        assert_eq!(terminal_slot("Term - 3"), Some(3));
        assert_eq!(terminal_slot("omp-term-12"), Some(12));
        assert_eq!(terminal_slot("term7-session"), Some(7));
        assert_eq!(terminal_slot("omp-session"), None);
        let json = r#"{"pids":{"22820":1,"26032":2,"34652":3}}"#;
        assert_eq!(registry_pids(json, 3), vec![34652]);
        assert!(registry_pids(json, 9).is_empty());
        assert!(registry_pids("not json", 1).is_empty());
    }
}
