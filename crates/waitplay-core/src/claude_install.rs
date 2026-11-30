// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Vibe Play's hooks in Claude Code's `settings.json` (port of `ClaudeHookInstaller` / `ClaudeHookInstallationManager`), for
//! `waitplay-hook setup claude-code ...`. The apps keep their own copies of the same logic in `win|mac/integrations.rs`; both write
//! exactly the same entries (`claude::INSTALL_EVENTS`, command `<hook program> claude-code <arg>`), so each recognises the other's.

use crate::agent_install::{read_json, write_json, State};
use crate::claude::{INSTALL_EVENTS, PERMISSION_TIMEOUT_SECS};
use serde_json::{json, Map, Value};
use std::path::Path;

/// The hook program as one word for the shell that runs Claude Code's hooks (Git Bash or cmd on Windows, sh elsewhere).
pub fn program(p: &Path) -> Result<String, String> {
    let text = p.to_string_lossy();
    if cfg!(windows) {
        if let Some(c) = text.chars().find(|c| matches!(c, '"' | '$' | '`' | '%' | '!')) {
            return Err(format!("{} contains the character {} that hook commands cannot quote; move Vibe Play to another folder", text, c));
        }
        Ok(format!("\"{}\"", text.replace('\\', "/")))
    } else {
        Ok(format!("'{}'", text.replace('\'', "'\\''")))
    }
}

pub fn command(exe: &Path, arg: &str) -> Result<String, String> {
    Ok(format!("{} claude-code {}", program(exe)?, arg))
}

/// A hook command that Vibe Play wrote, wherever the hook program lived.
pub fn is_ours(command: &str) -> bool {
    (command.contains("waitplay-hook") && command.contains(" claude-code ")) || command.contains("waitplay-hook.cjs")
}

fn commands_in(entry: &Value) -> Vec<&str> {
    entry.get("hooks").and_then(Value::as_array).map(|h| h.iter().filter_map(|c| c.get("command").and_then(Value::as_str)).collect()).unwrap_or_default()
}

fn strip_ours(entries: &mut Vec<Value>) {
    for e in entries.iter_mut() {
        if let Some(h) = e.get_mut("hooks").and_then(Value::as_array_mut) {
            h.retain(|c| !c.get("command").and_then(Value::as_str).map_or(false, is_ours));
        }
    }
    entries.retain(|e| e.get("hooks").and_then(Value::as_array).map_or(true, |h| !h.is_empty()));
}

pub fn state(settings: &Path, exe: &Path) -> State {
    let root = match read_json(settings) {
        Ok(v) => v,
        Err(e) => return State::Error(e),
    };
    let (mut found, mut current) = (0, 0);
    for (event, arg, _) in INSTALL_EVENTS {
        let wanted = command(exe, arg).unwrap_or_default();
        let entries = root.get("hooks").and_then(|h| h.get(event)).and_then(Value::as_array).cloned().unwrap_or_default();
        let cmds: Vec<&str> = entries.iter().flat_map(commands_in).collect();
        if cmds.iter().any(|c| is_ours(c)) {
            found += 1;
        }
        if cmds.contains(&wanted.as_str()) {
            current += 1;
        }
    }
    match (found, current) {
        (0, _) => State::NotConfigured,
        (_, c) if c == INSTALL_EVENTS.len() => State::Configured,
        _ => State::Outdated,
    }
}

/// Adds (or refreshes) Vibe Play's hooks and keeps everything else. An unreadable file is never overwritten.
pub fn install(settings: &Path, exe: &Path) -> Result<(), String> {
    let mut root = read_json(settings)?;
    let obj = root.as_object_mut().ok_or_else(|| format!("{} is not a JSON object", settings.display()))?;
    let hooks = obj.entry("hooks").or_insert_with(|| Value::Object(Map::new()));
    let hooks = hooks.as_object_mut().ok_or("\"hooks\" in the settings file is not an object")?;
    for (event, arg, matcher) in INSTALL_EVENTS {
        let list = hooks.entry(event).or_insert_with(|| Value::Array(Vec::new()));
        let list = list.as_array_mut().ok_or_else(|| format!("\"hooks.{}\" is not a list", event))?;
        strip_ours(list);
        let mut entry = Map::new();
        if let Some(m) = matcher {
            entry.insert("matcher".into(), json!(m));
        }
        let mut hook = json!({ "type": "command", "command": command(exe, arg)? });
        if event == "PermissionRequest" {
            hook["timeout"] = json!(PERMISSION_TIMEOUT_SECS);
        }
        entry.insert("hooks".into(), json!([hook]));
        list.push(Value::Object(entry));
    }
    write_json(settings, &root)
}

/// Removes Vibe Play's hooks and nothing else.
pub fn remove(settings: &Path) -> Result<(), String> {
    if !settings.exists() {
        return Ok(());
    }
    let mut root = read_json(settings)?;
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else { return Ok(()) };
    for (event, _, _) in INSTALL_EVENTS {
        if let Some(list) = hooks.get_mut(event).and_then(Value::as_array_mut) {
            strip_ours(list);
        }
        if hooks.get(event).and_then(Value::as_array).map_or(false, Vec::is_empty) {
            hooks.remove(event);
        }
    }
    if hooks.is_empty() {
        root.as_object_mut().map(|o| o.remove("hooks"));
    }
    write_json(settings, &root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let p = std::env::current_exe().unwrap().parent().unwrap().join(format!("wp-claude-install-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn install_keeps_the_users_hooks_and_remove_takes_only_ours() {
        let dir = scratch("roundtrip");
        let settings = dir.join("settings.json");
        std::fs::write(&settings, r#"{"theme":"dark","hooks":{"Stop":[{"hooks":[{"type":"command","command":"say done"}]}]}}"#).unwrap();
        let exe = Path::new("/opt/vibe/waitplay-hook");
        assert_eq!(state(&settings, exe), State::NotConfigured);
        install(&settings, exe).unwrap();
        install(&settings, exe).unwrap();
        assert_eq!(state(&settings, exe), State::Configured);
        assert_eq!(state(&settings, Path::new("/elsewhere/waitplay-hook")), State::Outdated);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 2, "the user's entry and ours, once");
        assert_eq!(v["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"], PERMISSION_TIMEOUT_SECS);
        remove(&settings).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "say done");
        assert!(v["hooks"].get("PreToolUse").is_none());
        assert_eq!(state(&settings, exe), State::NotConfigured);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_settings_file_is_never_overwritten() {
        let dir = scratch("bad");
        let settings = dir.join("settings.json");
        std::fs::write(&settings, "{ not json").unwrap();
        assert!(install(&settings, Path::new("/opt/vibe/waitplay-hook")).is_err());
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{ not json");
        assert!(matches!(state(&settings, Path::new("/x")), State::Error(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
