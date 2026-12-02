//! What the jump and the reply share: recognising the application that hosts an agent ([`kind_of`], [`host_from_env`],
//! [`effective_host`]), validating what the hook reported ([`valid_tty`], [`quote`]), and running the helper programs (tmux, Zellij,
//! WezTerm, kitty, cmux) the places are reached with ([`resolve_tool`], [`run_capture`], [`cmux_focus`]).
//!
//! The jump itself is `jump_service.rs` (the port of Open Island's `TerminalJumpService`): it gets the session's resolved jump target,
//! or `jump_service::target_from_env` for a session no probe has placed yet. Nothing here runs through a shell: programs get an
//! argument list, and AppleScript text is built only from values that passed an allow-list (see `waitplay_core::term_env`) or were
//! quoted by [`quote`].

#![allow(dead_code)] // each platform uses its own half of this module; the tests use all of it

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
pub use waitplay_core::term_env::TermEnv;
use waitplay_core::term_env::clean;

/// Which window and tab of the Windows terminals and IDEs a session belongs to (pure decisions; the Windows half is `platform/win_session.rs`).
#[path = "win_tabs.rs"]
pub mod win_tabs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Mac,
    Windows,
}

/// The command line programs a jump or a reply may start. Which file that is differs per system (see [`tool_candidates`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Tmux,
    Zellij,
    Wezterm,
    Kaku,
    Kitten,
    /// `wsl.exe`: runs a Linux command inside a WSL distribution (tmux or Zellij in WSL).
    Wsl,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cmd {
    pub tool: Tool,
    pub args: Vec<String>,
}

// ------------------------------------------------------------------------------------------------------------- recognising hosts

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    AppleTerminal,
    ITerm,
    Ghostty,
    Warp,
    WezTerm,
    Kaku,
    Kitty,
    Cmux,
    Editor,
    WindowsTerminal,
    Other,
}

const JETBRAINS_EXES: [&str; 11] = ["idea", "pycharm", "webstorm", "goland", "clion", "rubymine", "phpstorm", "rider", "rustrover", "datagrip", "studio"];

/// What kind of application `host` is: a bundle identifier on macOS, the executable's file stem on Windows.
pub fn kind_of(os: Os, host: &str) -> Kind {
    match os {
        Os::Mac => match host {
            "com.apple.Terminal" => Kind::AppleTerminal,
            "com.googlecode.iterm2" => Kind::ITerm,
            "com.mitchellh.ghostty" => Kind::Ghostty,
            "com.github.wez.wezterm" => Kind::WezTerm,
            "fun.tw93.kaku" => Kind::Kaku,
            "net.kovidgoyal.kitty" => Kind::Kitty,
            "com.cmuxterm.app" => Kind::Cmux,
            b if b.starts_with("dev.warp.") => Kind::Warp,
            b if b.starts_with("com.microsoft.VSCode")
                || b.starts_with("com.todesktop.")
                || b.starts_with("com.exafunction.windsurf")
                || b.starts_with("com.trae.")
                || b == "cn.trae.app"
                || b.starts_with("com.qoder.")
                || b.starts_with("com.vscodium")
                || b.starts_with("dev.zed.Zed")
                || b.starts_with("com.jetbrains.") =>
            {
                Kind::Editor
            }
            _ => Kind::Other,
        },
        Os::Windows => {
            let h = host.to_ascii_lowercase();
            let h = h.strip_suffix(".exe").unwrap_or(&h);
            match h {
                "windowsterminal" | "wt" => Kind::WindowsTerminal,
                "wezterm-gui" | "wezterm" => Kind::WezTerm,
                "code" | "code - insiders" | "cursor" | "windsurf" | "trae" | "qoder" | "codium" | "zed" => Kind::Editor,
                s if JETBRAINS_EXES.iter().any(|p| s.starts_with(p)) => Kind::Editor,
                _ => Kind::Other,
            }
        }
    }
}

/// The hosting application as far as the environment of the agent says it (a multiplexer hides it from the process tree).
pub fn host_from_env(os: Os, env: &TermEnv) -> Option<String> {
    let get = |k: &str| env.get(k).and_then(|v| clean(k, v));
    match os {
        Os::Mac => {
            if let Some(b) = get("bundle").filter(|b| kind_of(Os::Mac, b) != Kind::Other) {
                return Some(b);
            }
            let program = get("program").unwrap_or_default().to_ascii_lowercase();
            let id = match program.as_str() {
                "apple_terminal" => "com.apple.Terminal",
                "iterm.app" | "iterm2" => "com.googlecode.iterm2",
                "ghostty" => "com.mitchellh.ghostty",
                "wezterm" => "com.github.wez.wezterm",
                "kaku" => "fun.tw93.kaku",
                "vscode" if get("cursor").is_some() => "com.todesktop.230313mzl4w4u92",
                "vscode" => "com.microsoft.VSCode",
                "vscode-insiders" => "com.microsoft.VSCodeInsiders",
                "windsurf" => "com.exafunction.windsurf",
                "zed" => "dev.zed.Zed",
                p if p.contains("warp") => "dev.warp.Warp-Stable",
                _ if get("cmuxSurface").is_some() => "com.cmuxterm.app",
                _ if get("kittyWindow").is_some() => "net.kovidgoyal.kitty",
                _ if get("warp").is_some() => "dev.warp.Warp-Stable",
                _ => return None,
            };
            Some(id.to_string())
        }
        Os::Windows => {
            if get("program").is_some_and(|p| p.eq_ignore_ascii_case("wezterm")) {
                Some("wezterm-gui".to_string())
            } else if get("wtSession").is_some() {
                Some("windowsterminal".to_string())
            } else {
                None
            }
        }
    }
}

/// `host` when it is a terminal or editor we know, otherwise what the environment points at (else `host` itself).
pub fn effective_host(os: Os, host: &str, env: &TermEnv) -> String {
    if kind_of(os, host) != Kind::Other {
        return host.to_string();
    }
    host_from_env(os, env).unwrap_or_else(|| host.to_string())
}

// --------------------------------------------------------------------------------------------------------------------- validation

/// A terminal device ("/dev/ttys003", or "ttys003" as `ps` prints it) in its "/dev/..." form; `None` for anything else.
pub fn valid_tty(tty: &str) -> Option<String> {
    let t = tty.trim();
    if t.is_empty() || t.len() > 40 || !t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '.')) || t.contains("..") {
        return None;
    }
    let full = if t.starts_with('/') { t.to_string() } else { format!("/dev/{t}") };
    (full.starts_with("/dev/") && full.len() > 5).then_some(full)
}

/// `s` as an AppleScript string literal: backslash and double quote escaped, which is all a literal needs.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if matches!(c, '\\' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

// ------------------------------------------------------------------------------------------------------- command line programs

pub fn argv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// A tmux command, run directly or inside a WSL distribution.
pub fn tmux_cmd(wsl: Option<&str>, socket: Option<&str>, args: &[&str]) -> Cmd {
    let mut a: Vec<String> = Vec::new();
    if let Some(d) = wsl {
        a.extend(argv(&["-d", d, "--exec", "tmux"]));
    }
    if let Some(s) = socket {
        a.extend(argv(&["-S", s]));
    }
    a.extend(argv(args));
    Cmd { tool: if wsl.is_some() { Tool::Wsl } else { Tool::Tmux }, args: a }
}

pub fn zellij_cmd(wsl: Option<&str>, session: Option<&str>, args: &[&str]) -> Cmd {
    let mut a: Vec<String> = Vec::new();
    if let Some(d) = wsl {
        a.extend(argv(&["-d", d, "--exec", "zellij"]));
    }
    if let Some(s) = session {
        a.extend(argv(&["--session", s]));
    }
    a.extend(argv(args));
    Cmd { tool: if wsl.is_some() { Tool::Wsl } else { Tool::Zellij }, args: a }
}

/// The tab position (0-based) of pane `pane` in the output of `zellij action list-panes --json --tab`. A plugin pane has an id space of
/// its own, so it never stands for a terminal pane of the same number.
pub fn zellij_tab_of(json: &str, pane: u32) -> Option<u32> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    v.as_array()?
        .iter()
        .find(|p| p.get("id").and_then(|i| i.as_u64()) == Some(pane as u64) && p.get("is_plugin").and_then(|b| b.as_bool()) != Some(true))?
        .get("tab_position")?
        .as_u64()
        .and_then(|t| u32::try_from(t).ok())
}

// -------------------------------------------------------------------------------------------------------------- running programs

/// Where `tool` may live. macOS apps start with a bare PATH, so the usual install places are listed.
pub fn tool_candidates(os: Os, tool: Tool, home: &str) -> Vec<String> {
    match (os, tool) {
        (Os::Mac, Tool::Tmux) => ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux", "/usr/bin/tmux"].map(String::from).to_vec(),
        (Os::Mac, Tool::Zellij) => vec![format!("{home}/.local/bin/zellij"), "/usr/local/bin/zellij".into(), "/opt/homebrew/bin/zellij".into(), format!("{home}/.cargo/bin/zellij")],
        (Os::Mac, Tool::Wezterm) => vec![
            "/Applications/WezTerm.app/Contents/MacOS/wezterm".into(),
            format!("{home}/Applications/WezTerm.app/Contents/MacOS/wezterm"),
            "/opt/homebrew/bin/wezterm".into(),
            "/usr/local/bin/wezterm".into(),
        ],
        (Os::Mac, Tool::Kaku) => vec!["/Applications/Kaku.app/Contents/MacOS/kaku".into(), format!("{home}/Applications/Kaku.app/Contents/MacOS/kaku")],
        (Os::Mac, Tool::Kitten) => vec![
            "/Applications/kitty.app/Contents/MacOS/kitten".into(),
            format!("{home}/Applications/kitty.app/Contents/MacOS/kitten"),
            "/opt/homebrew/bin/kitten".into(),
            "/usr/local/bin/kitten".into(),
        ],
        (Os::Windows, Tool::Wezterm) => vec!["C:\\Program Files\\WezTerm\\wezterm.exe".into()],
        _ => Vec::new(),
    }
}

/// The file to start for `tool`: the first existing candidate; on Windows otherwise its name (found through `PATH`).
pub fn resolve_tool(os: Os, tool: Tool) -> Option<PathBuf> {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
    if let Some(found) = tool_candidates(os, tool, &home).into_iter().map(PathBuf::from).find(|p| p.is_file()) {
        return Some(found);
    }
    match (os, tool) {
        (Os::Windows, Tool::Tmux) => Some("tmux".into()),
        (Os::Windows, Tool::Zellij) => Some("zellij".into()),
        (Os::Windows, Tool::Wezterm) => Some("wezterm".into()),
        (Os::Windows, Tool::Wsl) => Some("wsl".into()),
        _ => None,
    }
}

/// Starts `program` with `args` (no shell, no window, no input) and returns its output when it exits with code 0 within `timeout`.
pub fn run_capture(program: &Path, args: &[String], timeout: Duration) -> Option<String> {
    use std::io::Read;
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    // drained on its own thread: a program that prints more than a pipe holds must not wait for us
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let text = reader.join().ok()?;
    status.success().then(|| text.trim().to_string())
}

/// The JSON-RPC line that asks cmux to focus a surface.
pub fn cmux_request(surface: &str) -> String {
    format!("{}\n", serde_json::json!({ "jsonrpc": "2.0", "method": "surface.focus", "params": { "surface_id": surface }, "id": 1 }))
}

/// Where cmux listens: the socket the session's environment named, the one cmux last announced, then its usual places.
pub fn cmux_socket_candidates(env_socket: Option<&str>, announced: Option<&str>, home: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for s in [env_socket, announced].into_iter().flatten() {
        if let Some(ok) = clean("cmuxSocket", s) {
            v.push(ok);
        }
    }
    v.push(format!("{home}/Library/Application Support/cmux/cmux.sock"));
    v.push("/tmp/cmux.sock".to_string());
    v
}

/// Sends the focus request to cmux; `true` when it was delivered and not refused.
#[cfg(unix)]
pub fn cmux_focus(env_socket: Option<&str>, surface: &str) -> bool {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    let home = std::env::var("HOME").unwrap_or_default();
    let announced = std::fs::read_to_string("/tmp/cmux-last-socket-path").ok();
    let Some(path) = cmux_socket_candidates(env_socket, announced.as_deref().map(str::trim), &home).into_iter().find(|p| Path::new(p).exists()) else {
        return false;
    };
    let Ok(mut stream) = UnixStream::connect(&path) else { return false };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    if stream.write_all(cmux_request(surface).as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 512];
    match stream.read(&mut buf) {
        Ok(n) if n > 0 => !String::from_utf8_lossy(&buf[..n]).contains("\"error\""),
        _ => true,
    }
}

#[cfg(not(unix))]
pub fn cmux_focus(_env_socket: Option<&str>, _surface: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> TermEnv {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// Every `"` in `script` outside the literals we put there is part of our own text: the number of unescaped quotes must be even and
    /// the text between two of them must not contain anything that ends the literal early.
    fn literals_balanced(script: &str) -> bool {
        let mut open = false;
        let mut chars = script.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' if open => {
                    chars.next();
                }
                '"' => open = !open,
                '\n' if open => return false,
                _ => {}
            }
        }
        !open
    }

    #[test]
    fn applications_are_recognised_by_bundle_identifier_or_executable() {
        assert_eq!(kind_of(Os::Mac, "com.apple.Terminal"), Kind::AppleTerminal);
        assert_eq!(kind_of(Os::Mac, "com.googlecode.iterm2"), Kind::ITerm);
        assert_eq!(kind_of(Os::Mac, "com.mitchellh.ghostty"), Kind::Ghostty);
        assert_eq!(kind_of(Os::Mac, "dev.warp.Warp-Stable"), Kind::Warp);
        assert_eq!(kind_of(Os::Mac, "com.todesktop.230313mzl4w4u92"), Kind::Editor);
        assert_eq!(kind_of(Os::Mac, "com.jetbrains.intellij"), Kind::Editor);
        assert_eq!(kind_of(Os::Mac, "com.example.other"), Kind::Other);
        assert_eq!(kind_of(Os::Windows, "WindowsTerminal.exe"), Kind::WindowsTerminal);
        assert_eq!(kind_of(Os::Windows, "wezterm-gui"), Kind::WezTerm);
        assert_eq!(kind_of(Os::Windows, "idea64"), Kind::Editor);
        assert_eq!(kind_of(Os::Windows, "notepad"), Kind::Other);
    }

    #[test]
    fn an_unknown_host_is_taken_from_the_environment() {
        let host = |e: &TermEnv| effective_host(Os::Mac, "", e);
        assert_eq!(host(&env(&[("program", "iTerm.app"), ("itermSession", "AA-BB")])), "com.googlecode.iterm2");
        assert_eq!(host(&env(&[("bundle", "com.mitchellh.ghostty")])), "com.mitchellh.ghostty");
        assert_eq!(host(&env(&[("program", "vscode"), ("cursor", "1")])), "com.todesktop.230313mzl4w4u92");
        assert_eq!(host(&env(&[("kittyWindow", "3")])), "net.kovidgoyal.kitty");
        assert_eq!(host(&TermEnv::new()), "");
        // a host that is known wins over what the environment says
        assert_eq!(effective_host(Os::Mac, "com.apple.Terminal", &env(&[("program", "ghostty")])), "com.apple.Terminal");
        assert_eq!(effective_host(Os::Windows, "", &env(&[("wtSession", "0b1f2a3c-1111")])), "windowsterminal");
    }

    #[test]
    fn a_terminal_device_is_taken_only_in_its_dev_form() {
        assert_eq!(valid_tty("/dev/ttys003").as_deref(), Some("/dev/ttys003"));
        // `ps` prints the device without its directory
        assert_eq!(valid_tty("ttys010").as_deref(), Some("/dev/ttys010"));
        for bad in ["\" & do shell script \"touch /tmp/x\" & \"", "/dev/ttys001\"\nend tell", "/dev/../etc/passwd", "ttys0 01", "/dev/", ""] {
            assert_eq!(valid_tty(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn multiplexer_commands_run_directly_or_inside_wsl() {
        let direct = tmux_cmd(None, Some("/tmp/tmux-1/default"), &["list-clients"]);
        assert_eq!((direct.tool, direct.args), (Tool::Tmux, argv(&["-S", "/tmp/tmux-1/default", "list-clients"])));
        let wsl = tmux_cmd(Some("Ubuntu"), None, &["select-pane", "-t", "%3"]);
        assert_eq!((wsl.tool, wsl.args), (Tool::Wsl, argv(&["-d", "Ubuntu", "--exec", "tmux", "select-pane", "-t", "%3"])));
        let zellij = zellij_cmd(Some("Ubuntu"), Some("calm-fox"), &["action", "go-to-tab", "2"]);
        assert_eq!((zellij.tool, zellij.args), (Tool::Wsl, argv(&["-d", "Ubuntu", "--exec", "zellij", "--session", "calm-fox", "action", "go-to-tab", "2"])));
    }

    #[test]
    fn the_tab_of_a_zellij_pane_skips_plugin_panes_of_the_same_id() {
        let json = r#"[{"id":3,"is_plugin":true,"tab_position":0},{"id":3,"tab_position":4},{"id":9,"tab_position":1}]"#;
        assert_eq!(zellij_tab_of(json, 3), Some(4));
        assert_eq!(zellij_tab_of(json, 7), None);
        assert_eq!(zellij_tab_of("not json", 3), None);
    }

    #[test]
    fn tools_are_looked_up_where_they_are_installed() {
        assert!(tool_candidates(Os::Mac, Tool::Tmux, "/Users/a").contains(&"/opt/homebrew/bin/tmux".to_string()));
        assert!(tool_candidates(Os::Mac, Tool::Kitten, "/Users/a").contains(&"/Applications/kitty.app/Contents/MacOS/kitten".to_string()));
        // `resolveZellijPath`: the user's own install, /usr/local, then Homebrew
        assert_eq!(
            tool_candidates(Os::Mac, Tool::Zellij, "/Users/a")[..3],
            ["/Users/a/.local/bin/zellij".to_string(), "/usr/local/bin/zellij".to_string(), "/opt/homebrew/bin/zellij".to_string()]
        );
        assert!(tool_candidates(Os::Mac, Tool::Wsl, "/Users/a").is_empty());
    }

    #[test]
    fn cmux_request_is_json_even_for_odd_ids_and_the_socket_list_is_cleaned() {
        let v: serde_json::Value = serde_json::from_str(cmux_request("a\"b").trim()).unwrap();
        assert_eq!(v["params"]["surface_id"], "a\"b");
        assert_eq!(v["method"], "surface.focus");
        let c = cmux_socket_candidates(Some("/tmp/env.sock"), Some("relative\nx"), "/Users/a");
        assert_eq!(c, vec!["/tmp/env.sock".to_string(), "/Users/a/Library/Application Support/cmux/cmux.sock".into(), "/tmp/cmux.sock".into()]);
    }

    #[test]
    fn quoting_escapes_exactly_what_ends_a_literal() {
        assert_eq!(quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert!(literals_balanced(&quote("\"\\\"\\\\")));
    }
}
