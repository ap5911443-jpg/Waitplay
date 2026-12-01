// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! `waitplay-hook setup ...`: the command-line installer, Vibe Play's counterpart of Open Island's `OpenIslandSetup`.
//!
//!   setup install   [<agent>] [--hooks-binary PATH] [--home DIR] [--codex-dir DIR] [--claude-dir DIR]
//!   setup uninstall [<agent>] [--home DIR] [--codex-dir DIR] [--claude-dir DIR]
//!   setup status    [<agent>] [--hooks-binary PATH] [--home DIR] [--codex-dir DIR] [--claude-dir DIR]
//!   setup list
//!
//! `<agent>` is `codex` (the default, like Open Island's bare `install`), `claude` or any agent of `agent_install::IDS`. Open Island's
//! `installClaude`, `statusKimi`, `uninstallHermes` ... spellings work too. The hook program defaults to this very executable
//! (Open Island's `HooksBinaryLocator`: `--hooks-binary`, then `WAITPLAY_HOOKS_BINARY`, then the binary that is running).

use std::path::{Path, PathBuf};
use waitplay_core::agent_install::{self as ai, manifest, State};
use waitplay_core::{claude_install, codex_install};

const USAGE: &str = "Usage:
  waitplay-hook setup install   [<agent>] [--hooks-binary /abs/path/to/waitplay-hook] [--home DIR] [--codex-dir DIR] [--claude-dir DIR]
  waitplay-hook setup uninstall [<agent>] [--home DIR] [--codex-dir DIR] [--claude-dir DIR]
  waitplay-hook setup status    [<agent>] [--hooks-binary /abs/path/to/waitplay-hook] [--home DIR] [--codex-dir DIR] [--claude-dir DIR]
  waitplay-hook setup list
<agent>: codex (default), claude, or one of: ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verb {
    Install,
    Uninstall,
    Status,
}

#[derive(Debug, Default, PartialEq)]
struct Options {
    hooks_binary: Option<PathBuf>,
    home: Option<PathBuf>,
    codex_dir: Option<PathBuf>,
    claude_dir: Option<PathBuf>,
}

#[derive(Debug, PartialEq)]
enum Command {
    List,
    Run { verb: Verb, agent: String, options: Options },
}

fn usage() -> String {
    format!("{}{}", USAGE, ai::IDS.join(", "))
}

/// `installClaude` -> (install, claude); `statusKimi` -> (status, kimi).
fn split_action(raw: &str) -> Option<(Verb, Option<String>)> {
    for (prefix, verb) in [("install", Verb::Install), ("uninstall", Verb::Uninstall), ("status", Verb::Status)] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            if rest.is_empty() {
                return Some((verb, None));
            }
            if rest.starts_with(|c: char| c.is_ascii_uppercase()) {
                return Some((verb, Some(rest.to_lowercase())));
            }
        }
    }
    None
}

fn canonical_agent(raw: &str) -> String {
    match raw.to_lowercase().as_str() {
        "claude-code" | "claudecode" => "claude".into(),
        "droid" => "factory".into(),
        "qwencode" | "qwen-code" => "qwen".into(),
        "kimicli" | "kimi-cli" => "kimi".into(),
        other => other.to_string(),
    }
}

fn parse(args: &[String]) -> Result<Command, String> {
    let Some(raw) = args.first() else { return Err(usage()) };
    if raw == "list" {
        return Ok(Command::List);
    }
    let (verb, camel_agent) = split_action(raw).ok_or_else(usage)?;
    let mut agent = camel_agent;
    let mut options = Options::default();
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        let mut value = |name: &str| -> Result<PathBuf, String> {
            i += 1;
            args.get(i).map(PathBuf::from).ok_or_else(|| format!("Missing value for {}", name))
        };
        match flag {
            "--hooks-binary" => options.hooks_binary = Some(value(flag)?),
            "--home" => options.home = Some(value(flag)?),
            "--codex-dir" => options.codex_dir = Some(value(flag)?),
            "--claude-dir" => options.claude_dir = Some(value(flag)?),
            other if !other.starts_with("--") && agent.is_none() => agent = Some(other.to_string()),
            other => return Err(format!("Unexpected argument: {}", other)),
        }
        i += 1;
    }
    let agent = canonical_agent(agent.as_deref().unwrap_or("codex"));
    if !matches!(agent.as_str(), "codex" | "claude") && !ai::handles(&agent) {
        return Err(format!("Unknown agent: {}\n{}", agent, usage()));
    }
    Ok(Command::Run { verb, agent, options })
}

fn name_of(agent: &str) -> String {
    match agent {
        "claude" => "Claude".into(),
        other => waitplay_core::protocol::agent_display_name(other),
    }
}

/// `--hooks-binary`, else `WAITPLAY_HOOKS_BINARY` (Open Island's `OPEN_ISLAND_HOOKS_BINARY` and Vibe Island's `VIBE_ISLAND_HOOKS_BINARY`
/// work too), else the running executable.
fn hooks_binary(options: &Options, var: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    let from_env = ["WAITPLAY_HOOKS_BINARY", "OPEN_ISLAND_HOOKS_BINARY", "VIBE_ISLAND_HOOKS_BINARY"].iter().find_map(|k| var(k).filter(|v| !v.is_empty()));
    let path = match (&options.hooks_binary, from_env) {
        (Some(p), _) => p.clone(),
        (None, Some(p)) => PathBuf::from(p),
        (None, None) => std::env::current_exe().map_err(|e| format!("cannot locate the hooks binary: {}", e))?,
    };
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!("The hooks binary does not exist: {}", path.display()))
    }
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

fn state_line(state: &State) -> String {
    match state {
        State::Configured => "configured".into(),
        State::NotConfigured => "not connected".into(),
        State::Outdated => "outdated (the hooks point somewhere else)".into(),
        State::Error(e) => format!("error: {}", e),
    }
}

fn manifest_lines(m: Option<&manifest::Manifest>) -> Vec<String> {
    match m {
        Some(m) => vec!["Manifest: present".into(), format!("Hook command: {}", m.hook_command)],
        None => vec!["Manifest: missing".into()],
    }
}

fn claude_paths(home: &Path, options: &Options) -> (PathBuf, PathBuf) {
    let dir = options.claude_dir.clone().unwrap_or_else(|| waitplay_core::paths::claude_config_dir_in(home, std::env::var_os("CLAUDE_CONFIG_DIR").as_deref()));
    (dir.clone(), dir.join("settings.json"))
}

/// Runs one command and returns what it prints. Pure of the environment except through `home` and `var`.
fn execute(verb: Verb, agent: &str, options: &Options, home: &Path, var: &dyn Fn(&str) -> Option<String>) -> Result<Vec<String>, String> {
    let name = name_of(agent);
    let mut out = Vec::new();
    match (agent, verb) {
        ("codex", _) => {
            let dir = options.codex_dir.clone().unwrap_or_else(|| codex_install::codex_dir(home));
            match verb {
                Verb::Install => {
                    let exe = hooks_binary(options, var)?;
                    let config = ai::read_text(&codex_install::config_path(&dir))?;
                    let enabled_before = config.as_deref().is_some_and(codex_install::is_hooks_feature_enabled);
                    let key = config.as_deref().and_then(codex_install::feature_key_in).unwrap_or_else(codex_install::preferred_feature_key);
                    codex_install::install(&dir, &exe, key)?;
                    out.push("Installed Vibe Play Codex hooks.".into());
                    out.push(format!("Codex dir: {}", dir.display()));
                    out.push(format!("Hooks binary: {}", exe.display()));
                    out.push(if enabled_before { "config.toml already had Codex hooks enabled".into() } else { "Updated config.toml to enable Codex hooks".into() });
                }
                Verb::Uninstall => {
                    codex_install::remove(&dir)?;
                    out.push("Removed Vibe Play Codex hooks.".into());
                    out.push(format!("Codex dir: {}", dir.display()));
                    if codex_install::hooks_path(&dir).exists() {
                        out.push("Preserved unrelated hooks.json entries.".into());
                    }
                }
                Verb::Status => {
                    let exe = hooks_binary(options, var).ok();
                    let config = ai::read_text(&codex_install::config_path(&dir))?.unwrap_or_default();
                    let state = exe.as_deref().map(|e| codex_install::state(&dir, e));
                    out.push(format!("Codex dir: {}", dir.display()));
                    out.push(format!("Feature flag enabled: {}", yes(codex_install::is_hooks_feature_enabled(&config))));
                    out.push(format!("Managed hooks present: {}", yes(matches!(state, Some(codex_install::State::Configured | codex_install::State::Outdated)))));
                    if let Some(e) = &exe {
                        out.push(format!("Hooks binary: {}", e.display()));
                    }
                    out.push(if codex_install::manifest_path(&dir).is_file() { "Manifest: present".into() } else { "Manifest: missing".into() });
                }
            }
        }
        ("claude", _) => {
            let (dir, settings) = claude_paths(home, options);
            match verb {
                Verb::Install => {
                    let exe = hooks_binary(options, var)?;
                    claude_install::install(&settings, &exe)?;
                    manifest::write(&dir, "claude", &format!("{} claude-code", claude_install::program(&exe)?))?;
                    out.push("Installed Vibe Play Claude hooks.".into());
                    out.push(format!("Claude dir: {}", dir.display()));
                    out.push(format!("Hooks binary: {}", exe.display()));
                }
                Verb::Uninstall => {
                    claude_install::remove(&settings)?;
                    manifest::remove(&dir, "claude")?;
                    out.push("Removed Vibe Play Claude hooks.".into());
                    out.push(format!("Claude dir: {}", dir.display()));
                }
                Verb::Status => {
                    let exe = hooks_binary(options, var).ok();
                    let state = exe.as_deref().map(|e| claude_install::state(&settings, e));
                    out.push(format!("Claude dir: {}", dir.display()));
                    out.push(format!("Managed hooks present: {}", yes(matches!(state, Some(State::Configured | State::Outdated)))));
                    if let Some(e) = &exe {
                        out.push(format!("Hooks binary: {}", e.display()));
                    }
                    out.extend(manifest_lines(manifest::read(&dir, "claude")?.as_ref()));
                }
            }
        }
        (id, Verb::Install) => {
            let exe = hooks_binary(options, var)?;
            ai::install(id, home, &exe)?;
            out.push(format!("Installed Vibe Play {} hooks.", name));
            out.push(format!("{} dir: {}", name, dirs_text(id, home)));
            out.push(format!("Config: {}", locations_text(id, home)));
            out.push(format!("Hooks binary: {}", exe.display()));
        }
        (id, Verb::Uninstall) => {
            ai::remove(id, home)?;
            out.push(format!("Removed Vibe Play {} hooks.", name));
            out.push(format!("{} dir: {}", name, dirs_text(id, home)));
            for file in ai::locations(id, home).iter().filter(|p| p.exists()) {
                out.push(format!("Preserved unrelated entries in {}.", file.display()));
            }
        }
        (id, Verb::Status) => {
            let exe = hooks_binary(options, var).ok();
            // without a hook program the state is judged by the marker alone: a placeholder path cannot match, so `Outdated` still means "ours is there"
            let probe = exe.clone().unwrap_or_else(|| PathBuf::from("waitplay-hook"));
            let report = ai::report(id, home, &probe)?;
            out.push(format!("{} dir: {}", name, dirs_text(id, home)));
            out.push(format!("Config: {}", locations_text(id, home)));
            out.push(format!("Managed hooks present: {}", yes(matches!(report.state, State::Configured | State::Outdated))));
            out.push(format!("State: {}", state_line(&report.state)));
            if let Some(e) = &exe {
                out.push(format!("Hooks binary: {}", e.display()));
            }
            out.extend(manifest_lines(report.manifest.as_ref()));
        }
    }
    Ok(out)
}

fn dirs_text(id: &str, home: &Path) -> String {
    ai::manifest_dirs(id, home).iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ")
}

fn locations_text(id: &str, home: &Path) -> String {
    ai::locations(id, home).iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ")
}

fn list_lines(home: &Path) -> Vec<String> {
    let mut out = vec!["codex".to_string(), "claude".to_string()];
    out.extend(ai::IDS.iter().map(|id| format!("{} ({})", id, locations_text(id, home))));
    out
}

/// `waitplay-hook setup ...`; the process exit code.
pub fn run(args: &[String]) -> i32 {
    let command = match parse(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    let env = |k: &str| std::env::var(k).ok();
    match command {
        Command::List => {
            let home = crate::common::home_dir();
            list_lines(&home).iter().for_each(|l| println!("{}", l));
            0
        }
        Command::Run { verb, agent, options } => {
            let home = options.home.clone().unwrap_or_else(crate::common::home_dir);
            match execute(verb, &agent, &options, &home, &env) {
                Ok(lines) => {
                    lines.iter().for_each(|l| println!("{}", l));
                    0
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::current_exe().unwrap().parent().unwrap().join(format!("wp-setup-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn actions_parse_like_open_islands_setup() {
        let run = |verb, agent: &str| Command::Run { verb, agent: agent.into(), options: Options::default() };
        assert_eq!(parse(&args("install")).unwrap(), run(Verb::Install, "codex"));
        assert_eq!(parse(&args("uninstall")).unwrap(), run(Verb::Uninstall, "codex"));
        assert_eq!(parse(&args("installClaude")).unwrap(), run(Verb::Install, "claude"));
        assert_eq!(parse(&args("statusKimi")).unwrap(), run(Verb::Status, "kimi"));
        assert_eq!(parse(&args("uninstallHermes")).unwrap(), run(Verb::Uninstall, "hermes"));
        assert_eq!(parse(&args("status gemini")).unwrap(), run(Verb::Status, "gemini"));
        assert_eq!(parse(&args("install droid")).unwrap(), run(Verb::Install, "factory"));
        assert_eq!(parse(&args("list")).unwrap(), Command::List);
    }

    #[test]
    fn bad_arguments_are_refused() {
        assert!(parse(&[]).unwrap_err().starts_with("Usage:"));
        assert!(parse(&args("frobnicate")).unwrap_err().starts_with("Usage:"));
        assert_eq!(parse(&args("install --bogus")).unwrap_err(), "Unexpected argument: --bogus");
        assert_eq!(parse(&args("install --hooks-binary")).unwrap_err(), "Missing value for --hooks-binary");
        assert!(parse(&args("install nonesuch")).unwrap_err().starts_with("Unknown agent: nonesuch"));
        match parse(&args("install gemini --home /h --hooks-binary /b")).unwrap() {
            Command::Run { options, .. } => assert_eq!((options.home, options.hooks_binary), (Some("/h".into()), Some("/b".into()))),
            _ => panic!(),
        }
    }

    #[test]
    fn install_status_and_uninstall_of_an_agent_round_trip() {
        let home = scratch("gemini");
        let exe = home.join("waitplay-hook.exe");
        std::fs::write(&exe, "x").unwrap();
        let options = Options { hooks_binary: Some(exe.clone()), ..Options::default() };
        let status = |h: &Path| execute(Verb::Status, "gemini", &options, h, &no_env).unwrap();
        assert!(status(&home).contains(&"Managed hooks present: no".to_string()));
        assert!(status(&home).contains(&"Manifest: missing".to_string()));
        let installed = execute(Verb::Install, "gemini", &options, &home, &no_env).unwrap();
        assert_eq!(installed[0], "Installed Vibe Play Gemini CLI hooks.");
        let s = status(&home);
        assert!(s.contains(&"Managed hooks present: yes".to_string()));
        assert!(s.contains(&"State: configured".to_string()));
        assert!(s.contains(&"Manifest: present".to_string()));
        assert!(home.join(".gemini").join("settings.json").is_file());
        let removed = execute(Verb::Uninstall, "gemini", &options, &home, &no_env).unwrap();
        assert_eq!(removed[0], "Removed Vibe Play Gemini CLI hooks.");
        assert!(status(&home).contains(&"Managed hooks present: no".to_string()));
        assert!(!home.join(".gemini").join("waitplay-gemini-hooks-install.json").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn claude_and_codex_use_their_own_directories() {
        let home = scratch("cc");
        let exe = home.join("waitplay-hook.exe");
        std::fs::write(&exe, "x").unwrap();
        let options = Options {
            hooks_binary: Some(exe.clone()),
            claude_dir: Some(home.join("cl")),
            codex_dir: Some(home.join("cx")),
            ..Options::default()
        };
        execute(Verb::Install, "claude", &options, &home, &no_env).unwrap();
        assert!(home.join("cl").join("settings.json").is_file());
        let s = execute(Verb::Status, "claude", &options, &home, &no_env).unwrap();
        assert!(s.contains(&"Managed hooks present: yes".to_string()) && s.contains(&"Manifest: present".to_string()), "{:?}", s);
        execute(Verb::Uninstall, "claude", &options, &home, &no_env).unwrap();
        let s = execute(Verb::Status, "claude", &options, &home, &no_env).unwrap();
        assert!(s.contains(&"Managed hooks present: no".to_string()) && s.contains(&"Manifest: missing".to_string()), "{:?}", s);
        execute(Verb::Install, "codex", &options, &home, &no_env).unwrap();
        assert!(home.join("cx").join("hooks.json").is_file());
        let s = execute(Verb::Status, "codex", &options, &home, &no_env).unwrap();
        assert!(s.contains(&"Managed hooks present: yes".to_string()), "{:?}", s);
        execute(Verb::Uninstall, "codex", &options, &home, &no_env).unwrap();
        assert!(!home.join("cx").join("hooks.json").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_hooks_binary_comes_from_the_flag_then_the_environment() {
        let dir = scratch("bin");
        let a = dir.join("a");
        let b = dir.join("b");
        std::fs::write(&a, "x").unwrap();
        std::fs::write(&b, "x").unwrap();
        let from_env = |k: &str| (k == "WAITPLAY_HOOKS_BINARY").then(|| b.to_string_lossy().into_owned());
        assert_eq!(hooks_binary(&Options { hooks_binary: Some(a.clone()), ..Options::default() }, &from_env).unwrap(), a);
        assert_eq!(hooks_binary(&Options::default(), &from_env).unwrap(), b);
        assert!(hooks_binary(&Options { hooks_binary: Some(dir.join("missing")), ..Options::default() }, &no_env).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
