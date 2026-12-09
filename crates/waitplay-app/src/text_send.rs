// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Types a reply into the terminal an agent session runs in ("answer a question in the island", "send to terminal").
//!
//! [`sanitize`] decides what may be sent at all; [`plan`] is pure: from what the hook reported about the terminal it works out WHICH
//! ways of delivering the text exist, best first (a multiplexer pane or a terminal's own API reach the exact pane without moving the
//! window; typing into the focused window is the last resort and only on Windows). [`execute`] runs a plan through a [`Host`], the
//! part that differs per operating system (`platform/windows.rs`, `platform/macos.rs`). Nothing is ever run through a shell: programs
//! get an argument list, AppleScript text is built from values that passed an allow-list or were quoted by [`crate::jump::quote`].
//!
//! The text is only ever sent because the user pressed "Send" in the island; nothing here is triggered by an agent.

#![allow(dead_code)] // each platform uses its own half of this module; the tests use all of it

use crate::jump::{self, argv, effective_host, kind_of, quote, tmux_cmd, valid_tty, Cmd, Kind, Os, Tool};
use waitplay_core::term_env::{clean, TermEnv};

/// The longest reply that is sent, in characters (the page's input box has the same limit).
pub const MAX_CHARS: usize = 2000;

/// The text to send, or why it must not be sent. Line breaks (`\n`, and `\r\n` as one) are kept; every other control character is
/// refused rather than dropped, as are the invisible characters that can disguise what is typed (bidirectional overrides, zero width
/// marks). Surrounding blank space is removed. Too long text is refused, not cut: half a reply is worse than none.
pub fn sanitize(text: &str) -> Result<String, &'static str> {
    let t = text.replace("\r\n", "\n");
    let t = t.trim();
    if t.is_empty() {
        return Err("there is nothing to send");
    }
    if t.chars().count() > MAX_CHARS {
        return Err("the reply is too long");
    }
    let bad = |c: char| (c.is_control() && c != '\n') || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}');
    if t.chars().any(bad) {
        return Err("the reply has characters that cannot be typed");
    }
    Ok(t.to_string())
}

/// One way of delivering the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Via {
    /// Commands that deliver it, in order, all of which must succeed. When the first fails nothing was sent and the next way is tried;
    /// when a later one fails the text is already there, so the attempt ends.
    Commands(Vec<Cmd>),
    /// AppleScript that sends it and answers "ok" when it found the terminal.
    Script(String),
    /// Bring the terminal window forward and type it (Windows).
    Keystrokes,
}

/// One keyboard event of [`keys`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A UTF-16 code unit typed as text (a character outside the BMP is two of them, in order).
    Unit(u16),
    /// A line break inside the reply: Shift+Enter, which agents take as a new line, not as the end of the reply.
    NewLine,
    /// Enter: sends the reply.
    Enter,
}

/// The keyboard events that type `text` and then press Enter.
pub fn keys(text: &str) -> Vec<Key> {
    let mut out = Vec::with_capacity(text.len() + 1);
    for c in text.chars() {
        if c == '\n' {
            out.push(Key::NewLine);
        } else {
            let mut buf = [0u16; 2];
            out.extend(c.encode_utf16(&mut buf).iter().map(|u| Key::Unit(*u)));
        }
    }
    out.push(Key::Enter);
    out
}

/// What the resolved jump target of a session (the one process discovery and the terminal resolver fill in, Open Island's
/// `session.jumpTarget`) adds to what the hook reported: a session found by looking at the processes has no hook environment, but its
/// target names the tmux pane, the Ghostty terminal, the iTerm2 session, the WezTerm pane and the terminal device. What the hook
/// reported wins; every value goes through the same allow-list as the hook's ([`clean`], [`valid_tty`]). A tmux pane is only taken
/// on macOS or in a WSL distribution the hook named (the pane of a Windows-side tmux cannot be told from here).
///
/// Only identifiers that are not guesses are taken: one the resolver derived from a shared working directory or a window title
/// (`JumpTarget::guessed_ids`) is good enough to bring a window forward but would type the reply into whatever terminal fits (any
/// program can set a title). A session that has nothing but guesses gets no way to type, and the reply is refused.
pub fn with_jump_target(os: Os, env: &TermEnv, tty: &str, target: Option<&waitplay_core::session_state::JumpTarget>) -> (TermEnv, String) {
    let mut out = env.clone();
    let mut tty = tty.to_string();
    let Some(t) = target else { return (out, tty) };
    let exact = t.exact_only();
    let t = &exact;
    let mut fill = |key: &str, value: Option<&str>| {
        if !out.contains_key(key) {
            if let Some(v) = value.and_then(|v| clean(key, v)) {
                out.insert(key.to_string(), v);
            }
        }
    };
    let non_empty = |v: &Option<String>| v.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let session_id = non_empty(&t.terminal_session_id);
    let app = t.terminal_app.trim().to_ascii_lowercase();
    let tmux_reachable = os == Os::Mac || env.contains_key("wslDistro");
    if tmux_reachable {
        fill("tmuxPane", non_empty(&t.tmux_target).as_deref());
        fill("tmuxSocket", non_empty(&t.tmux_socket_path).as_deref());
    }
    match app.as_str() {
        "ghostty" => fill("ghosttyTerminal", session_id.as_deref()),
        "iterm" | "iterm2" | "iterm.app" => fill("itermSession", session_id.as_deref()),
        "wezterm" => fill("weztermPane", session_id.as_deref()),
        _ => {}
    }
    // the application the target names stands in for the one the hook's environment would name
    if !env.contains_key("program") && !env.contains_key("bundle") {
        let program = match app.as_str() {
            "ghostty" => Some("ghostty"),
            "iterm" | "iterm2" | "iterm.app" => Some("iTerm.app"),
            "terminal" | "terminal.app" | "apple_terminal" => Some("Apple_Terminal"),
            "wezterm" => Some("WezTerm"),
            _ => None,
        };
        fill("program", program);
    }
    if valid_tty(&tty).is_none() {
        if let Some(d) = non_empty(&t.terminal_tty).and_then(|d| valid_tty(&d)) {
            tty = d;
        }
    }
    (out, tty)
}

/// Whether a window may be brought forward and typed into (Windows' last resort, [`Via::Keystrokes`]): not when the session's place
/// was only guessed (`JumpTarget::guessed_ids`), since the window or pane the jump would then pick is not known to be its own. The
/// target the keystrokes are aimed with is [`typing_target`].
pub fn keystrokes_allowed(target: Option<&waitplay_core::session_state::JumpTarget>) -> bool {
    target.is_none_or(|t| t.guessed_ids.is_empty())
}

/// The jump target to aim typing with: the one of the session without its guessed identifiers.
pub fn typing_target(target: Option<&waitplay_core::session_state::JumpTarget>) -> Option<waitplay_core::session_state::JumpTarget> {
    target.map(|t| t.exact_only())
}

/// `s` as an AppleScript expression: a string literal, line breaks as `linefeed` (a literal may not be broken over lines safely).
fn script_text(s: &str) -> String {
    s.split('\n').map(quote).collect::<Vec<_>>().join(" & linefeed & ")
}

/// The text of a `tmux send-keys -l` argument: tmux reads an argument that ends in `;` as the end of the command, so a literal `;`
/// at the end is written `\;`.
fn tmux_literal(text: &str) -> String {
    match text.strip_suffix(';') {
        Some(head) => format!("{head}\\;"),
        None => text.to_string(),
    }
}

fn ghostty_send_script(id: &str, text: &str) -> String {
    let body = format!(
        "repeat with w in windows\nrepeat with t in tabs of w\nrepeat with c in terminals of t\nif (id of c as text) is {} then\nset targetTerminal to c\nexit repeat\nend if\nend repeat\nif targetTerminal is not missing value then exit repeat\nend repeat\nif targetTerminal is not missing value then exit repeat\nend repeat\n",
        quote(id)
    );
    format!(
        "tell application \"Ghostty\"\nif not (it is running) then return \"error\"\nset targetTerminal to missing value\n{body}if targetTerminal is missing value then return \"error\"\ninput text {text} to targetTerminal\nsend key \"enter\" to targetTerminal\nreturn \"ok\"\nend tell",
        text = script_text(text)
    )
}

fn iterm_send_script(session: Option<&str>, tty: Option<&str>, text: &str) -> String {
    let mut conds: Vec<String> = Vec::new();
    if let Some(s) = session {
        conds.push(format!("(id of s as text) is {}", quote(s)));
    }
    if let Some(t) = tty {
        conds.push(format!("(tty of s as text) is {}", quote(t)));
    }
    // `write text` types the text and presses Enter
    format!(
        "tell application \"iTerm\"\nrepeat with w in windows\nrepeat with t in tabs of w\nrepeat with s in sessions of t\nif {cond} then\ntell s to write text {text}\nreturn \"ok\"\nend if\nend repeat\nend repeat\nend repeat\nend tell\nreturn \"\"",
        cond = conds.join(" or "),
        text = script_text(text)
    )
}

fn terminal_send_script(tty: &str, text: &str) -> String {
    format!(
        "tell application \"Terminal\"\nrepeat with w in windows\nrepeat with t in tabs of w\nif (tty of t as text) is {tty} then\ndo script {text} in t\nreturn \"ok\"\nend if\nend repeat\nend repeat\nend tell\nreturn \"\"",
        tty = quote(tty),
        text = script_text(text)
    )
}

/// What the environment of the agent says about editors: typing into the window of an editor reaches whatever has the focus there,
/// not necessarily its terminal, so it is never done.
fn env_is_editor(env: &TermEnv) -> bool {
    let program = env.get("program").and_then(|v| clean("program", v)).unwrap_or_default().to_ascii_lowercase();
    program.contains("vscode") || program.contains("cursor") || program.contains("windsurf") || program.contains("zed")
}

/// Whether the island offers a reply box for a session row: only while the agent can be waiting for text (it asks, or it finished,
/// or it is open and idle), and only where [`can_reply`] finds a way.
pub fn session_can_reply(os: Os, act: crate::island::Act, env: &TermEnv, tty: &str, has_process: bool) -> bool {
    use crate::island::Act;
    matches!(act, Act::Waiting | Act::Done | Act::Idle) && can_reply(os, env, tty, has_process)
}

/// The ways to deliver `text` (already sanitised) to the terminal of a session, best first. `env` is what the hook reported, `tty`
/// the agent's terminal device (macOS), `host` the application its process tree leads to (a bundle identifier, a Windows executable
/// name; empty when unknown).
pub fn plan(os: Os, env: &TermEnv, tty: &str, host: &str, text: &str) -> Vec<Via> {
    let get = |k: &str| env.get(k).and_then(|v| clean(k, v));
    let mut out = Vec::new();
    let wsl = if os == Os::Windows { get("wslDistro") } else { None };
    // a tmux pane is reached from anywhere, in any terminal, without moving a window
    if let Some(pane) = get("tmuxPane") {
        let t = |args: &[&str]| tmux_cmd(wsl.as_deref(), get("tmuxSocket").as_deref(), args);
        out.push(Via::Commands(vec![t(&["send-keys", "-t", &pane, "-l", "--", &tmux_literal(text)]), t(&["send-keys", "-t", &pane, "Enter"])]));
        // a multiplexer in between: the terminal around it says nothing about the pane, and typing would go to whatever tab is shown
        return out;
    }
    let host = effective_host(os, host, env);
    let kind = kind_of(os, &host);
    match kind {
        Kind::WezTerm | Kind::Kaku => {
            if let Some(pane) = get("weztermPane") {
                let tool = if kind == Kind::Kaku { Tool::Kaku } else { Tool::Wezterm };
                let cli = |extra: &[&str], tail: &[&str]| {
                    let mut a = argv(&["cli", "send-text", "--pane-id", &pane]);
                    a.extend(argv(extra));
                    a.push("--".to_string());
                    a.extend(argv(tail));
                    Cmd { tool, args: a }
                };
                // the text goes in as a paste (so a line break does not send it early), then Enter as a key
                out.push(Via::Commands(vec![cli(&[], &[text]), cli(&["--no-paste"], &["\r"])]));
            }
        }
        Kind::Ghostty if os == Os::Mac => {
            // only by terminal id: the folder is not enough, two terminals may share it and the text would go to the wrong one
            if let Some(id) = get("ghosttyTerminal") {
                out.push(Via::Script(ghostty_send_script(&id, text)));
            }
        }
        Kind::ITerm if os == Os::Mac => {
            let session = get("itermSession");
            let tty = valid_tty(tty);
            if session.is_some() || tty.is_some() {
                out.push(Via::Script(iterm_send_script(session.as_deref(), tty.as_deref(), text)));
            }
        }
        Kind::AppleTerminal if os == Os::Mac => {
            if let Some(t) = valid_tty(tty) {
                out.push(Via::Script(terminal_send_script(&t, text)));
            }
        }
        _ => {}
    }
    // last resort, Windows only: its terminals have no way to name a tab from outside, so the window is brought forward and typed in
    if os == Os::Windows && kind != Kind::Editor && !env_is_editor(env) {
        out.push(Via::Keystrokes);
    }
    out
}

/// Whether the island may offer a reply box for a session. Decided from what the hook reported alone (the application hosting the
/// agent is only known when the text is sent, and an editor is refused then).
pub fn can_reply(os: Os, env: &TermEnv, tty: &str, has_process: bool) -> bool {
    let host = jump::host_from_env(os, env).unwrap_or_default();
    let has_terminal = has_process || env.contains_key("tmuxPane");
    has_terminal && !plan(os, env, tty, &host, "x").is_empty()
}

/// The system dependent half of sending text.
pub trait Host {
    /// Runs a command; its output when it exited with code 0 within a few seconds.
    fn run(&mut self, cmd: &Cmd) -> Option<String>;
    /// Runs AppleScript; its trimmed output (macOS only).
    fn applescript(&mut self, script: &str) -> Option<String>;
    /// Brings the session's terminal window forward, checks that it is in front, and types the keys (Windows only).
    fn keystrokes(&mut self, keys: &[Key]) -> bool;
}

/// Sends `text` to the terminal of a session. `true` when a way delivered it.
pub fn execute(os: Os, env: &TermEnv, tty: &str, host: &str, text: &str, h: &mut dyn Host) -> bool {
    let Ok(text) = sanitize(text) else { return false };
    'ways: for via in plan(os, env, tty, host, &text) {
        match via {
            Via::Commands(cmds) => {
                for (i, c) in cmds.iter().enumerate() {
                    if h.run(c).is_none() {
                        if i == 0 {
                            continue 'ways;
                        }
                        return false;
                    }
                }
                return true;
            }
            Via::Script(s) => {
                if h.applescript(&s).as_deref() == Some("ok") {
                    return true;
                }
            }
            Via::Keystrokes => return h.keystrokes(&keys(&text)),
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn env(pairs: &[(&str, &str)]) -> TermEnv {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>()
    }

    #[test]
    fn sanitize_keeps_text_and_line_breaks() {
        assert_eq!(sanitize("  yes please \n"), Ok("yes please".to_string()));
        assert_eq!(sanitize("a\r\nb\nc"), Ok("a\nb\nc".to_string()));
        assert_eq!(sanitize("héllo 世界 😀"), Ok("héllo 世界 😀".to_string()));
    }

    #[test]
    fn sanitize_refuses_control_characters() {
        for bad in ["a\u{1b}[31m", "a\tb", "a\rb", "a\u{0}b", "a\u{7f}", "a\u{85}b", "a\u{202e}b", "a\u{200b}b", "a\u{2028}b"] {
            assert!(sanitize(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn sanitize_caps_length_and_refuses_empty() {
        assert!(sanitize("").is_err());
        assert!(sanitize(" \n ").is_err());
        assert!(sanitize(&"a".repeat(MAX_CHARS)).is_ok());
        assert!(sanitize(&"a".repeat(MAX_CHARS + 1)).is_err());
        assert!(sanitize(&"é".repeat(MAX_CHARS)).is_ok(), "counted in characters, not bytes");
    }

    #[test]
    fn keys_type_text_then_enter() {
        assert_eq!(keys("hi"), vec![Key::Unit('h' as u16), Key::Unit('i' as u16), Key::Enter]);
        assert_eq!(keys("a\nb"), vec![Key::Unit(97), Key::NewLine, Key::Unit(98), Key::Enter]);
        let smile = keys("😀");
        assert_eq!(smile, vec![Key::Unit(0xD83D), Key::Unit(0xDE00), Key::Enter]);
    }

    #[test]
    fn tmux_plan_sends_literal_text_then_enter() {
        let e = env(&[("tmuxPane", "%3"), ("tmuxSocket", "/tmp/tmux-1/default")]);
        let p = plan(Os::Mac, &e, "", "", "-x; rm");
        assert_eq!(p.len(), 1, "a multiplexer pane is the only way");
        let Via::Commands(c) = &p[0] else { panic!() };
        assert_eq!(c[0].tool, Tool::Tmux);
        assert_eq!(c[0].args, argv(&["-S", "/tmp/tmux-1/default", "send-keys", "-t", "%3", "-l", "--", "-x; rm"]));
        assert_eq!(c[1].args, argv(&["-S", "/tmp/tmux-1/default", "send-keys", "-t", "%3", "Enter"]));
    }

    #[test]
    fn tmux_trailing_semicolon_is_escaped() {
        assert_eq!(tmux_literal("go on;"), "go on\\;");
        assert_eq!(tmux_literal("a;b"), "a;b");
        assert_eq!(tmux_literal("x\\;"), "x\\\\;");
    }

    #[test]
    fn tmux_in_wsl_goes_through_wsl() {
        let e = env(&[("tmuxPane", "%1"), ("wslDistro", "Ubuntu")]);
        let Via::Commands(c) = &plan(Os::Windows, &e, "", "", "ok")[0] else { panic!() };
        assert_eq!(c[0].tool, Tool::Wsl);
        assert_eq!(&c[0].args[..4], &argv(&["-d", "Ubuntu", "--exec", "tmux"])[..]);
    }

    #[test]
    fn mac_terminals_use_their_own_scripts() {
        let p = plan(Os::Mac, &env(&[("ghosttyTerminal", "ABC")]), "", "com.mitchellh.ghostty", "hi \"there\"\nbye");
        let [Via::Script(s)] = &p[..] else { panic!("{p:?}") };
        assert!(s.contains("(id of c as text) is \"ABC\""));
        assert!(s.contains("input text \"hi \\\"there\\\"\" & linefeed & \"bye\" to targetTerminal"), "{s}");
        assert!(s.contains("send key \"enter\""));
        let p = plan(Os::Mac, &env(&[("itermSession", "6A1B2C3D-0000")]), "ttys004", "com.googlecode.iterm2", "yes");
        let [Via::Script(s)] = &p[..] else { panic!() };
        assert!(s.contains("(tty of s as text) is \"/dev/ttys004\"") && s.contains("write text \"yes\""));
        let p = plan(Os::Mac, &env(&[]), "/dev/ttys009", "com.apple.Terminal", "yes");
        let [Via::Script(s)] = &p[..] else { panic!() };
        assert!(s.contains("do script \"yes\" in t") && s.contains("\"/dev/ttys009\""));
        // no way to tell which tab: no way to send
        assert!(plan(Os::Mac, &env(&[]), "", "com.apple.Terminal", "yes").is_empty());
        assert!(plan(Os::Mac, &env(&[]), "ttys001", "dev.warp.Warp-Stable", "yes").is_empty());
    }

    #[test]
    fn script_text_cannot_break_out_of_its_literal() {
        let s = script_text("a\"; do shell script \"x\\");
        assert_eq!(s, "\"a\\\"; do shell script \\\"x\\\\\"");
    }

    #[test]
    fn wezterm_pane_is_exact() {
        let e = env(&[("weztermPane", "7")]);
        let p = plan(Os::Windows, &e, "", "wezterm-gui", "hello");
        let Via::Commands(c) = &p[0] else { panic!() };
        assert_eq!(c[0].args, argv(&["cli", "send-text", "--pane-id", "7", "--", "hello"]));
        assert_eq!(c[1].args, vec!["cli", "send-text", "--pane-id", "7", "--no-paste", "--", "\r"]);
        assert_eq!(p[1], Via::Keystrokes, "typing stays the last resort");
    }

    #[test]
    fn windows_types_into_terminals_but_not_editors() {
        assert_eq!(plan(Os::Windows, &env(&[]), "", "windowsterminal", "hi"), vec![Via::Keystrokes]);
        assert_eq!(plan(Os::Windows, &env(&[]), "", "", "hi"), vec![Via::Keystrokes]);
        assert!(plan(Os::Windows, &env(&[]), "", "Code", "hi").is_empty());
        assert!(plan(Os::Windows, &env(&[("program", "vscode")]), "", "", "hi").is_empty());
    }

    #[test]
    fn can_reply_needs_a_terminal_and_a_way() {
        assert!(can_reply(Os::Windows, &env(&[]), "", true));
        assert!(!can_reply(Os::Windows, &env(&[]), "", false), "nothing is known about where it runs");
        assert!(!can_reply(Os::Mac, &env(&[]), "", true));
        assert!(can_reply(Os::Mac, &env(&[("tmuxPane", "%2")]), "", false));
        assert!(can_reply(Os::Mac, &env(&[("program", "ghostty"), ("ghosttyTerminal", "T")]), "", true));
        assert!(can_reply(Os::Mac, &env(&[("program", "Apple_Terminal")]), "ttys002", true));
    }

    struct Fake {
        ran: Vec<Vec<String>>,
        fail_from: usize,
        script: Option<String>,
        typed: Option<Vec<Key>>,
    }
    impl Host for Fake {
        fn run(&mut self, cmd: &Cmd) -> Option<String> {
            self.ran.push(cmd.args.clone());
            (self.ran.len() <= self.fail_from).then(String::new)
        }
        fn applescript(&mut self, _s: &str) -> Option<String> {
            self.script.clone()
        }
        fn keystrokes(&mut self, keys: &[Key]) -> bool {
            self.typed = Some(keys.to_vec());
            true
        }
    }
    fn fake(fail_from: usize) -> Fake {
        Fake { ran: Vec::new(), fail_from, script: None, typed: None }
    }

    #[test]
    fn execute_refuses_unsendable_text_before_anything_runs() {
        let mut f = fake(9);
        assert!(!execute(Os::Windows, &env(&[]), "", "windowsterminal", "a\u{1b}b", &mut f));
        assert!(f.typed.is_none() && f.ran.is_empty());
    }

    #[test]
    fn execute_stops_after_a_half_delivered_command_list() {
        let e = env(&[("tmuxPane", "%1")]);
        let mut f = fake(1); // the text went in, Enter failed
        assert!(!execute(Os::Windows, &e, "", "", "hi", &mut f));
        assert!(f.typed.is_none(), "no second delivery after the text is already there");
        let mut f = fake(2);
        assert!(execute(Os::Windows, &e, "", "", "hi", &mut f));
    }

    #[test]
    fn execute_falls_back_when_the_first_command_fails() {
        let e = env(&[("weztermPane", "3")]);
        let mut f = fake(0);
        assert!(execute(Os::Windows, &e, "", "wezterm-gui", "hi", &mut f));
        assert_eq!(f.typed, Some(vec![Key::Unit(104), Key::Unit(105), Key::Enter]));
    }

    #[test]
    fn execute_script_must_answer_ok() {
        let e = env(&[("ghosttyTerminal", "T")]);
        let mut f = fake(0);
        f.script = Some("error".into());
        assert!(!execute(Os::Mac, &e, "", "com.mitchellh.ghostty", "hi", &mut f));
        f.script = Some("ok".into());
        assert!(execute(Os::Mac, &e, "", "com.mitchellh.ghostty", "hi", &mut f));
    }

    #[test]
    fn the_jump_target_completes_the_environment_the_hook_reported() {
        use waitplay_core::session_state::JumpTarget;
        // a session found by its process: no hook environment, a target that names its tmux pane
        let tmux = JumpTarget { tmux_target: Some("%12".into()), tmux_socket_path: Some("/tmp/tmux-1/default".into()), ..JumpTarget::new("iTerm", "p", "") };
        let (e, _) = with_jump_target(Os::Mac, &TermEnv::new(), "", Some(&tmux));
        assert_eq!((e.get("tmuxPane").map(String::as_str), e.get("tmuxSocket").map(String::as_str)), (Some("%12"), Some("/tmp/tmux-1/default")));
        assert!(can_reply(Os::Mac, &e, "", true));

        // the terminals' own identifiers and the device
        let ghostty = JumpTarget { terminal_session_id: Some("T-1".into()), ..JumpTarget::new("Ghostty", "p", "") };
        let (e, _) = with_jump_target(Os::Mac, &TermEnv::new(), "", Some(&ghostty));
        assert_eq!(e.get("ghosttyTerminal").map(String::as_str), Some("T-1"));
        assert!(matches!(plan(Os::Mac, &e, "", "", "x").as_slice(), [Via::Script(_)]));
        let terminal = JumpTarget { terminal_tty: Some("ttys005".into()), ..JumpTarget::new("Terminal", "p", "") };
        let (e, tty) = with_jump_target(Os::Mac, &TermEnv::new(), "", Some(&terminal));
        assert_eq!(tty, "/dev/ttys005");
        assert!(matches!(plan(Os::Mac, &e, &tty, "", "x").as_slice(), [Via::Script(_)]));

        // what the hook reported wins, and nothing that fails the allow-list gets in
        let (e, tty) = with_jump_target(Os::Mac, &env(&[("tmuxPane", "%1")]), "/dev/ttys001", Some(&tmux));
        assert_eq!((e.get("tmuxPane").map(String::as_str), tty.as_str()), (Some("%1"), "/dev/ttys001"));
        let hostile = JumpTarget { tmux_target: Some("%1; rm -rf /".into()), terminal_session_id: Some("x\" & do shell script \"y".into()), ..JumpTarget::new("Ghostty", "p", "") };
        let (e, _) = with_jump_target(Os::Mac, &TermEnv::new(), "", Some(&hostile));
        assert!(!e.contains_key("tmuxPane") && !e.contains_key("ghosttyTerminal"));

        // a tmux pane of the Windows side cannot be told from here; one in a WSL distribution the hook named can
        let (e, _) = with_jump_target(Os::Windows, &TermEnv::new(), "", Some(&tmux));
        assert!(!e.contains_key("tmuxPane"));
        let (e, _) = with_jump_target(Os::Windows, &env(&[("wslDistro", "Ubuntu")]), "", Some(&tmux));
        assert_eq!(e.get("tmuxPane").map(String::as_str), Some("%12"));
    }

    #[test]
    fn typing_never_uses_an_identifier_the_resolver_guessed() {
        use waitplay_core::session_state::{JumpTarget, ID_SESSION, ID_TMUX, ID_TTY};
        let guessed = |mut t: JumpTarget, ids: &[&str]| {
            t.guessed_ids = ids.iter().map(|s| s.to_string()).collect();
            t
        };
        // a Ghostty terminal found by folder or title: the jump may use it, the reply must not
        let ghostty = guessed(JumpTarget { terminal_session_id: Some("T-1".into()), ..JumpTarget::new("Ghostty", "p", "claude") }, &[ID_SESSION]);
        let (e, tty) = with_jump_target(Os::Mac, &TermEnv::new(), "", Some(&ghostty));
        assert!(!e.contains_key("ghosttyTerminal"));
        assert!(plan(Os::Mac, &e, &tty, "com.mitchellh.ghostty", "x").is_empty());
        assert!(!can_reply(Os::Mac, &e, &tty, true), "no reply box is offered either");
        assert_eq!(ghostty.terminal_session_id.as_deref(), Some("T-1"), "the target keeps its guess for jumping");
        // the terminal id the hook reported is used, whatever the resolver derived
        let (e, _) = with_jump_target(Os::Mac, &env(&[("ghosttyTerminal", "HOOK-7")]), "", Some(&ghostty));
        assert_eq!(e.get("ghosttyTerminal").map(String::as_str), Some("HOOK-7"));
        // an iTerm session or Terminal tab matched by title: no id, no device
        let iterm = guessed(JumpTarget { terminal_session_id: Some("S-1".into()), terminal_tty: Some("ttys004".into()), ..JumpTarget::new("iTerm", "p", "") }, &[ID_SESSION, ID_TTY]);
        let (e, tty) = with_jump_target(Os::Mac, &TermEnv::new(), "", Some(&iterm));
        assert!(!e.contains_key("itermSession") && tty.is_empty());
        assert!(plan(Os::Mac, &e, &tty, "com.googlecode.iterm2", "x").is_empty());
        // the same identifiers found by an exact match (the device equals the agent's) are used
        let exact_tty = guessed(JumpTarget { terminal_session_id: Some("S-1".into()), terminal_tty: Some("ttys004".into()), ..JumpTarget::new("iTerm", "p", "") }, &[ID_SESSION]);
        let (e, tty) = with_jump_target(Os::Mac, &TermEnv::new(), "", Some(&exact_tty));
        assert_eq!((e.contains_key("itermSession"), tty.as_str()), (false, "/dev/ttys004"));
        assert!(matches!(plan(Os::Mac, &e, &tty, "com.googlecode.iterm2", "x").as_slice(), [Via::Script(_)]));
        // a tmux pane found by title is not a place to type; its socket goes with it
        let tmux = guessed(JumpTarget { tmux_target: Some("%12".into()), tmux_socket_path: Some("/tmp/tmux-1/default".into()), ..JumpTarget::new("iTerm", "p", "") }, &[ID_TMUX]);
        let (e, _) = with_jump_target(Os::Mac, &TermEnv::new(), "", Some(&tmux));
        assert!(!e.contains_key("tmuxPane") && !e.contains_key("tmuxSocket"));
        assert!(!can_reply(Os::Mac, &e, "", true));
    }

    #[test]
    fn windows_refuses_to_type_into_a_window_it_only_guessed() {
        use waitplay_core::session_state::{JumpTarget, ID_SESSION};
        let mut wez = JumpTarget { terminal_session_id: Some("4".into()), ..JumpTarget::new("WezTerm", "p", "") };
        assert!(keystrokes_allowed(Some(&wez)) && keystrokes_allowed(None));
        wez.guessed_ids = vec![ID_SESSION.into()];
        assert!(!keystrokes_allowed(Some(&wez)));
        let aimed = typing_target(Some(&wez)).unwrap();
        assert_eq!(aimed.terminal_session_id, None, "the pane that was guessed is not the aim of the jump that precedes typing");
        assert!(typing_target(None).is_none());
    }
}
