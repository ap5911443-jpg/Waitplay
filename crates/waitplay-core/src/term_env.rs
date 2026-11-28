//! The few terminal identifiers a hook reports so that a click in the widget can jump back to the exact tab, pane or window an
//! agent session runs in.
//!
//! Only an allow-list of environment variables is read, and every value is reduced to a short string of harmless characters
//! (letters, digits and a few separators): the values end up in AppleScript text and in command lines of other programs, so
//! anything else is dropped rather than escaped. The same check runs in the hook (what is sent), in the bridge (what is
//! stored) and in the app (what is used), so a forged event cannot smuggle anything through.

use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Key to value, e.g. `tmuxPane` to `%3`.
pub type TermEnv = BTreeMap<String, String>;

/// Every key a [`TermEnv`] may hold.
pub const KEYS: [&str; 16] = [
    "program",
    "bundle",
    "tmuxPane",
    "tmuxSocket",
    "zellijSession",
    "zellijPane",
    "weztermPane",
    "itermSession",
    "kittyWindow",
    "kittyListen",
    "cmuxSurface",
    "cmuxWorkspace",
    "cmuxSocket",
    "ghosttyTerminal",
    "emulator",
    "wtSession",
];

/// Marker keys: present with the value "1" when the variable exists.
const MARKERS: [&str; 3] = ["warp", "cursor", "wslDistro"];

fn all_chars(s: &str, max: usize, ok: impl Fn(char) -> bool) -> bool {
    // never a leading '-': a value must not be able to pass for an option of the program it is handed to
    !s.is_empty() && !s.starts_with('-') && s.chars().count() <= max && s.chars().all(ok)
}

fn word(s: &str, max: usize) -> bool {
    all_chars(s, max, |c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
}

fn digits(s: &str, max: usize) -> bool {
    all_chars(s, max, |c| c.is_ascii_digit())
}

fn path(s: &str, max: usize) -> bool {
    s.starts_with('/') && !s.starts_with("//") && all_chars(s, max, |c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '@'))
}

/// `value` when it is an acceptable value for `key`, `None` otherwise (unknown key, wrong shape, too long).
pub fn clean(key: &str, value: &str) -> Option<String> {
    let v = value.trim();
    let ok = match key {
        "program" | "bundle" | "emulator" => word(v, 80),
        "tmuxPane" => v.strip_prefix('%').is_some_and(|d| digits(d, 9)),
        "tmuxSocket" | "cmuxSocket" => path(v, 200),
        "zellijSession" => word(v, 64),
        "zellijPane" | "weztermPane" | "kittyWindow" => digits(v, 9),
        "itermSession" | "cmuxSurface" | "cmuxWorkspace" | "ghosttyTerminal" | "wtSession" => all_chars(v, 64, |c| c.is_ascii_alphanumeric() || c == '-'),
        "kittyListen" => v.strip_prefix("unix:").is_some_and(|p| all_chars(p, 200, |c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '@'))),
        k if MARKERS.contains(&k) => return if k == "wslDistro" { word(v, 64).then(|| v.to_string()) } else { (v == "1").then(|| "1".to_string()) },
        _ => false,
    };
    ok.then(|| v.to_string())
}

/// The allow-listed variables of `var` (the process environment in a hook, a fixture in a test), cleaned.
pub fn capture(var: impl Fn(&str) -> Option<String>) -> TermEnv {
    let mut out = TermEnv::new();
    let mut put = |key: &str, raw: Option<String>| {
        if let Some(v) = raw.and_then(|r| clean(key, &r)) {
            out.insert(key.to_string(), v);
        }
    };
    put("program", var("TERM_PROGRAM"));
    put("bundle", var("__CFBundleIdentifier"));
    // $TMUX is "socket path,server pid,session index"
    put("tmuxPane", var("TMUX_PANE"));
    put("tmuxSocket", var("TMUX").and_then(|t| t.split(',').next().map(str::to_string)));
    put("zellijSession", var("ZELLIJ_SESSION_NAME"));
    put("zellijPane", var("ZELLIJ_PANE_ID"));
    put("weztermPane", var("WEZTERM_PANE"));
    // $ITERM_SESSION_ID is "w0t0p0:<session guid>"; the guid is what iTerm2 calls the session's id
    put("itermSession", var("ITERM_SESSION_ID").map(|s| s.rsplit(':').next().unwrap_or("").to_string()));
    put("kittyWindow", var("KITTY_WINDOW_ID"));
    put("kittyListen", var("KITTY_LISTEN_ON"));
    put("cmuxSurface", var("CMUX_SURFACE_ID"));
    put("cmuxWorkspace", var("CMUX_WORKSPACE_ID"));
    put("cmuxSocket", var("CMUX_SOCKET_PATH"));
    put("emulator", var("TERMINAL_EMULATOR"));
    put("wtSession", var("WT_SESSION"));
    put("warp", var("WARP_IS_LOCAL_SHELL_SESSION").map(|_| "1".to_string()));
    put("cursor", var("CURSOR_TRACE_ID").map(|_| "1".to_string()));
    put("wslDistro", var("WSL_DISTRO_NAME"));
    out
}

/// A received JSON object reduced to the allowed keys with acceptable values.
pub fn sanitize(raw: &Map<String, Value>) -> TermEnv {
    raw.iter().filter_map(|(k, v)| clean(k, v.as_str()?).map(|c| (k.clone(), c))).collect()
}

/// `env` as a JSON object (the `termEnv` field of an event's data).
pub fn to_value(env: &TermEnv) -> Value {
    Value::Object(env.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: BTreeMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn captures_the_identifiers_of_each_terminal() {
        let t = capture(env(&[("TERM_PROGRAM", "iTerm.app"), ("ITERM_SESSION_ID", "w0t2p1:6A1B2C3D-0000-4E5F-8A9B-ABCDEF012345"), ("__CFBundleIdentifier", "com.googlecode.iterm2")]));
        assert_eq!(t.get("program").map(String::as_str), Some("iTerm.app"));
        assert_eq!(t.get("itermSession").map(String::as_str), Some("6A1B2C3D-0000-4E5F-8A9B-ABCDEF012345"));
        assert_eq!(t.get("bundle").map(String::as_str), Some("com.googlecode.iterm2"));

        let t = capture(env(&[("TMUX", "/private/tmp/tmux-501/default,4242,0"), ("TMUX_PANE", "%12")]));
        assert_eq!(t.get("tmuxPane").map(String::as_str), Some("%12"));
        assert_eq!(t.get("tmuxSocket").map(String::as_str), Some("/private/tmp/tmux-501/default"));

        let t = capture(env(&[("ZELLIJ_SESSION_NAME", "calm-fox"), ("ZELLIJ_PANE_ID", "7"), ("WEZTERM_PANE", "3"), ("KITTY_WINDOW_ID", "9"), ("KITTY_LISTEN_ON", "unix:/tmp/kitty-77")]));
        assert_eq!(t.get("zellijSession").map(String::as_str), Some("calm-fox"));
        assert_eq!(t.get("zellijPane").map(String::as_str), Some("7"));
        assert_eq!(t.get("weztermPane").map(String::as_str), Some("3"));
        assert_eq!(t.get("kittyWindow").map(String::as_str), Some("9"));
        assert_eq!(t.get("kittyListen").map(String::as_str), Some("unix:/tmp/kitty-77"));

        let t = capture(env(&[("WARP_IS_LOCAL_SHELL_SESSION", "1"), ("CURSOR_TRACE_ID", "abc"), ("WSL_DISTRO_NAME", "Ubuntu-22.04"), ("WT_SESSION", "0b1f2a3c-1111-2222-3333-444455556666")]));
        assert_eq!(t.get("warp").map(String::as_str), Some("1"));
        assert_eq!(t.get("cursor").map(String::as_str), Some("1"));
        assert_eq!(t.get("wslDistro").map(String::as_str), Some("Ubuntu-22.04"));
        assert_eq!(t.get("wtSession").map(String::as_str), Some("0b1f2a3c-1111-2222-3333-444455556666"));
    }

    #[test]
    fn anything_else_in_the_environment_is_ignored() {
        let t = capture(env(&[("HOME", "/Users/a"), ("AWS_SECRET_ACCESS_KEY", "x"), ("PATH", "/bin")]));
        assert!(t.is_empty());
    }

    #[test]
    fn values_that_could_break_out_of_a_script_or_command_line_are_dropped() {
        for bad in ["\" & do shell script \"x\" & \"", "a;b", "a b", "$(id)", "`id`", "a\nb", "../../x", "-rf", "x'y"] {
            for key in KEYS {
                assert_eq!(clean(key, bad), None, "{key}: {bad:?}");
            }
        }
        assert_eq!(clean("tmuxPane", "3"), None);
        assert_eq!(clean("tmuxPane", "%3;x"), None);
        assert_eq!(clean("tmuxSocket", "tmp/relative"), None);
        assert_eq!(clean("tmuxSocket", "//host/share"), None);
        assert_eq!(clean("kittyListen", "tcp:evil.example:1"), None);
        assert_eq!(clean("weztermPane", &"9".repeat(40)), None);
        assert_eq!(clean("warp", "yes"), None);
        assert_eq!(clean("nope", "x"), None);
    }

    #[test]
    fn sanitize_keeps_only_allowed_keys_and_values() {
        let raw: Map<String, Value> = serde_json::from_str(r#"{"program":"ghostty","tmuxPane":"%1","tmuxSocket":"/tmp/x y","evil":"1","weztermPane":5,"cwd":"/Users/a"}"#).unwrap();
        let t = sanitize(&raw);
        assert_eq!(t.len(), 2);
        assert_eq!(t["program"], "ghostty");
        assert_eq!(t["tmuxPane"], "%1");
        assert_eq!(to_value(&t), serde_json::json!({"program":"ghostty","tmuxPane":"%1"}));
    }
}
