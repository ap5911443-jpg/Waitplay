//! The shortcuts of the approval card: Alt+Y allows once, Alt+N denies, Alt+A allows always, Alt+B bypasses (Option on a Mac).
//!
//! They are global, so the island can be answered without touching the mouse or leaving the editor, and they are held only while a
//! request's card is on the island (`island_adapter::Host::approval_keys` says which): outside that time Alt+Y and the others belong
//! to whatever app has the focus. Windows and macOS share this file; the registration itself is in each app's `sync_approval_hotkeys`.

use global_hotkey::hotkey::{Code, HotKey, Modifiers};

/// The shortcut of the answer `key` (`allow`, `deny`, `always`, `bypass`); none for any other word.
pub fn hotkey(key: &str) -> Option<HotKey> {
    let code = match key {
        "allow" => Code::KeyY,
        "deny" => Code::KeyN,
        "always" => Code::KeyA,
        "bypass" => Code::KeyB,
        _ => return None,
    };
    Some(HotKey::new(Some(Modifiers::ALT), code))
}

/// Is `hk` one of the approval card's shortcuts? A user shortcut on one of them is refused (and told so), so the card's key still works.
pub fn is_reserved(hk: &HotKey) -> bool {
    ["allow", "deny", "always", "bypass"].iter().any(|k| hotkey(k).is_some_and(|r| r.id() == hk.id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_answer_has_its_own_shortcut() {
        let ids: Vec<u32> = ["allow", "deny", "always", "bypass"].iter().map(|k| hotkey(k).unwrap().id()).collect();
        for (i, a) in ids.iter().enumerate() {
            assert!(!ids[i + 1..].contains(a), "two answers share a shortcut");
        }
        assert!(hotkey("root").is_none());
        assert!(is_reserved(&"Alt+Y".parse().unwrap()) && is_reserved(&"alt+b".parse().unwrap()));
        assert!(!is_reserved(&"Alt+W".parse().unwrap()) && !is_reserved(&"Ctrl+Alt+Y".parse().unwrap()));
    }
}
