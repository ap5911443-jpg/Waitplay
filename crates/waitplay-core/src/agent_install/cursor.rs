// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Cursor: `~/.cursor/hooks.json` (port of `CursorHookInstaller` and `CursorHookInstallationManager`).
//!
//! ```json
//! { "version": 1, "hooks": { "beforeSubmitPrompt": [ { "command": "<hook program> cursor" } ], "stop": [ ... ], ... } }
//! ```
//!
//! One entry of ours behind each of the six events; every other entry of the file stays where it is. Cursor has no matcher and
//! Open Island writes no timeout, so an entry is just `{"command": ...}`. Unlike Open Island's `as? [[String: Any]] ?? []`, an
//! event that is not a list (or an entry that is not an object) is never replaced: the install stops with an error instead.
//! The install manifest (`waitplay-cursor-hooks-install.json`) lives next to `hooks.json` and is written by `agent_install::install`.

use super::*;

/// The hook events `CursorHookInstaller.hookEvents` registers.
const CURSOR_EVENTS: [&str; 6] = ["beforeSubmitPrompt", "beforeShellExecution", "beforeMCPExecution", "beforeReadFile", "afterFileEdit", "stop"];

/// `hooks.json` of the Cursor folder `~/.cursor`.
pub(super) fn cursor_hooks_file(home: &Path) -> PathBuf {
    home.join(".cursor").join("hooks.json")
}

/// What `CursorHookFileMutation` says about a rewrite of `hooks.json`: the new text (`None`: the file should not exist any more),
/// whether it differs from the old one and whether any entry of ours was involved.
#[derive(Debug, PartialEq, Eq)]
pub struct CursorMutation {
    pub contents: Option<Vec<u8>>,
    pub changed: bool,
    pub managed_hooks_present: bool,
}

/// A command of ours: `<hook program> cursor`, or Open Island's spelling `<hook program> --source cursor`.
fn is_cursor_command(command: &str) -> bool {
    let c = command.trim();
    is_ours(c, "cursor") || (c.contains("waitplay-hook") && c.ends_with(" --source cursor"))
}

/// The hand-written entries of the older manual setup (`waitplay-hook cursor start|tool|stop|complete`): the full install replaces them,
/// or every event would be reported twice.
fn is_manual_command(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    command.contains("waitplay-hook") && words.iter().position(|w| *w == "cursor").and_then(|i| words.get(i + 1)).is_some_and(|w| matches!(*w, "start" | "tool" | "stop" | "complete"))
}

fn entry_command(entry: &Value) -> Option<&str> {
    entry.get("command").and_then(Value::as_str)
}

/// `isManagedHook`: the command that was installed, or any command that looks like ours.
fn is_managed(entry: &Value, managed_command: Option<&str>) -> bool {
    entry_command(entry).is_some_and(|c| managed_command == Some(c) || is_cursor_command(c))
}

fn load_root(existing: Option<&[u8]>) -> Result<Map<String, Value>, String> {
    let Some(bytes) = existing else { return Ok(Map::new()) };
    let text = std::str::from_utf8(bytes).map_err(|_| "The existing Cursor hooks.json is not valid JSON.".to_string())?;
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(root)) => Ok(root),
        _ => Err("The existing Cursor hooks.json is not valid JSON.".to_string()),
    }
}

fn serialize(root: Map<String, Value>) -> Result<Vec<u8>, String> {
    serde_json::to_vec_pretty(&Value::Object(root)).map_err(|e| e.to_string())
}

/// `CursorHookInstaller.installHooksJSON`: `existing` with one entry of ours behind each event.
pub fn install_hooks_json(existing: Option<&[u8]>, command: &str) -> Result<CursorMutation, String> {
    let mut root = load_root(existing)?;
    root.insert("version".into(), json!(1));
    let hooks = root.entry("hooks").or_insert_with(|| Value::Object(Map::new())).as_object_mut().ok_or("\"hooks\" in the Cursor hooks.json is not an object")?;
    for event in CURSOR_EVENTS {
        let entries = hooks.entry(event).or_insert_with(|| Value::Array(Vec::new())).as_array_mut().ok_or_else(|| format!("\"{}\" in the Cursor hooks.json is not a list", event))?;
        entries.retain(|e| !is_managed(e, Some(command)) && !entry_command(e).is_some_and(is_manual_command));
        entries.push(json!({ "command": command }));
    }
    let data = serialize(root)?;
    Ok(CursorMutation { changed: Some(data.as_slice()) != existing, contents: Some(data), managed_hooks_present: true })
}

/// `CursorHookInstaller.uninstallHooksJSON`: `existing` without our entries; a file that is left with nothing but `version` (or
/// nothing) is no file at all.
pub fn uninstall_hooks_json(existing: Option<&[u8]>, managed_command: Option<&str>) -> Result<CursorMutation, String> {
    let Some(existing) = existing else { return Ok(CursorMutation { contents: None, changed: false, managed_hooks_present: false }) };
    let mut root = load_root(Some(existing))?;
    let mut hooks = match root.get("hooks") {
        Some(Value::Object(h)) => h.clone(),
        _ => Map::new(),
    };
    let mut mutated = false;
    for event in CURSOR_EVENTS {
        let Some(entries) = hooks.get(event).and_then(Value::as_array) else { continue };
        let kept: Vec<Value> = entries.iter().filter(|e| !is_managed(e, managed_command)).cloned().collect();
        mutated |= kept.len() != entries.len();
        if kept.is_empty() {
            hooks.remove(event);
        } else {
            hooks.insert(event.to_string(), Value::Array(kept));
        }
    }
    if hooks.is_empty() {
        root.remove("hooks");
    } else {
        root.insert("hooks".into(), Value::Object(hooks));
    }
    if root.len() == 1 && root.contains_key("version") {
        root.clear();
    }
    let contents = if root.is_empty() { None } else { Some(serialize(root)?) };
    Ok(CursorMutation { changed: mutated || contents.as_deref() != Some(existing), contents, managed_hooks_present: mutated })
}

fn read_existing(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {}", path.display(), e)),
    }
}

/// Writes our entries into `hooks.json` (the first rewrite leaves a `.waitplay-backup` copy).
pub(super) fn cursor_install(path: &Path, command: &str) -> Result<(), String> {
    let existing = read_existing(path)?;
    let mutation = install_hooks_json(existing.as_deref(), command).map_err(|e| format!("{} ({})", e, path.display()))?;
    match mutation.contents {
        Some(contents) if mutation.changed => write_bytes(path, &contents),
        _ => Ok(()),
    }
}

/// Takes our entries out again. The command the manifest remembers counts as ours too.
pub(super) fn cursor_remove(path: &Path) -> Result<(), String> {
    let Some(existing) = read_existing(path)? else { return Ok(()) };
    let managed = path.parent().and_then(|dir| manifest::read(dir, "cursor").ok().flatten()).map(|m| m.hook_command);
    let mutation = uninstall_hooks_json(Some(&existing), managed.as_deref()).map_err(|e| format!("{} ({})", e, path.display()))?;
    if !mutation.managed_hooks_present {
        return Ok(());
    }
    match mutation.contents {
        Some(contents) => write_bytes(path, &contents),
        None => {
            backup_once(path)?;
            std::fs::remove_file(path).map_err(|e| format!("cannot remove {}: {}", path.display(), e))
        }
    }
}

pub(super) fn cursor_state(path: &Path, command: &str) -> State {
    let existing = match read_existing(path) {
        Ok(e) => e,
        Err(e) => return State::Error(e),
    };
    let root = match load_root(existing.as_deref()) {
        Ok(r) => r,
        Err(e) => return State::Error(format!("{} ({})", e, path.display())),
    };
    let hooks = root.get("hooks").and_then(Value::as_object);
    let (mut found, mut current) = (0, 0);
    for event in CURSOR_EVENTS {
        let entries = hooks.and_then(|h| h.get(event)).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        found += entries.iter().any(|e| entry_command(e).is_some_and(is_cursor_command)) as usize;
        current += entries.iter().any(|e| entry_command(e) == Some(command)) as usize;
    }
    verdict(found, current, CURSOR_EVENTS.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND: &str = "/usr/local/bin/waitplay-hook cursor";

    fn object(data: &[u8]) -> Map<String, Value> {
        serde_json::from_slice::<Value>(data).unwrap().as_object().unwrap().clone()
    }

    fn temp_home(name: &str) -> PathBuf {
        let home = std::env::current_exe().unwrap().parent().unwrap().join(format!("wp-cursor-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    #[test]
    fn cursor_hook_installer_installs_into_empty_file() {
        let mutation = install_hooks_json(None, COMMAND).unwrap();
        assert!(mutation.changed);
        assert!(mutation.managed_hooks_present);
        let root = object(&mutation.contents.unwrap());
        assert_eq!(root["version"], json!(1));
        let hooks = root["hooks"].as_object().unwrap();
        for event in ["beforeShellExecution", "beforeMCPExecution", "stop"] {
            assert!(hooks.contains_key(event), "{}", event);
        }
        assert_eq!(hooks.len(), 6);
        let shell = hooks["beforeShellExecution"].as_array().unwrap();
        assert_eq!(shell.len(), 1);
        assert_eq!(shell[0], json!({ "command": COMMAND }));
    }

    #[test]
    fn cursor_hook_installer_preserves_existing_hooks() {
        let existing = br#"{ "version": 1, "hooks": { "beforeShellExecution": [ { "command": "/usr/local/bin/my-custom-hook" } ] } }"#;
        let mutation = install_hooks_json(Some(existing), COMMAND).unwrap();
        let root = object(&mutation.contents.unwrap());
        let shell = root["hooks"]["beforeShellExecution"].as_array().unwrap();
        assert_eq!(shell.len(), 2);
        assert_eq!(shell[0]["command"], json!("/usr/local/bin/my-custom-hook"));
        assert_eq!(shell[1]["command"], json!(COMMAND));
    }

    #[test]
    fn cursor_hook_installer_uninstalls_cleanly() {
        let installed = install_hooks_json(None, COMMAND).unwrap();
        let uninstalled = uninstall_hooks_json(installed.contents.as_deref(), Some(COMMAND)).unwrap();
        assert!(uninstalled.changed);
        assert!(uninstalled.managed_hooks_present);
        assert_eq!(uninstalled.contents, None);
    }

    #[test]
    fn uninstalling_keeps_what_is_not_ours() {
        let existing = br#"{ "version": 1, "extra": true, "hooks": { "stop": [ { "command": "mine", "timeout": 5 } ], "other": [ { "command": "x" } ] } }"#;
        let installed = install_hooks_json(Some(existing), COMMAND).unwrap();
        let removed = uninstall_hooks_json(installed.contents.as_deref(), Some(COMMAND)).unwrap();
        let root = object(&removed.contents.unwrap());
        assert_eq!(root["version"], json!(1));
        assert_eq!(root["extra"], json!(true));
        let hooks = root["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), 2);
        assert_eq!(hooks["stop"], json!([{ "command": "mine", "timeout": 5 }]));
        assert_eq!(hooks["other"], json!([{ "command": "x" }]));
        // nothing of ours in the file: nothing to remove, nothing rewritten
        let untouched = uninstall_hooks_json(Some(existing), Some(COMMAND)).unwrap();
        assert!(!untouched.managed_hooks_present);
        assert_eq!(uninstall_hooks_json(None, None).unwrap(), CursorMutation { contents: None, changed: false, managed_hooks_present: false });
    }

    #[test]
    fn installing_twice_changes_nothing_and_a_moved_app_is_replaced() {
        let first = install_hooks_json(None, COMMAND).unwrap().contents.unwrap();
        let again = install_hooks_json(Some(&first), COMMAND).unwrap();
        assert!(!again.changed);
        assert_eq!(again.contents.as_deref(), Some(first.as_slice()));
        let moved = install_hooks_json(Some(&first), "\"C:/Program Files/Vibe Play/waitplay-hook.exe\" cursor").unwrap();
        assert!(moved.changed);
        let root = object(&moved.contents.unwrap());
        for event in CURSOR_EVENTS {
            assert_eq!(root["hooks"][event], json!([{ "command": "\"C:/Program Files/Vibe Play/waitplay-hook.exe\" cursor" }]), "{}", event);
        }
    }

    #[test]
    fn the_manual_positional_hooks_are_replaced_by_the_install() {
        let existing = br#"{ "version": 1, "hooks": { "beforeSubmitPrompt": [ { "command": "waitplay-hook cursor start" } ], "stop": [ { "command": "C:/x/waitplay-hook.exe cursor stop" }, { "command": "other-tool cursor stop" } ] } }"#;
        let root = object(&install_hooks_json(Some(existing), COMMAND).unwrap().contents.unwrap());
        assert_eq!(root["hooks"]["beforeSubmitPrompt"], json!([{ "command": COMMAND }]));
        assert_eq!(root["hooks"]["stop"], json!([{ "command": "other-tool cursor stop" }, { "command": COMMAND }]));
        // a plain uninstall does not touch hand-written entries
        let manual = br#"{ "hooks": { "stop": [ { "command": "waitplay-hook cursor stop" } ] } }"#;
        assert!(!uninstall_hooks_json(Some(manual), None).unwrap().managed_hooks_present);
    }

    #[test]
    fn open_islands_spelling_of_the_command_is_ours_too() {
        let existing = br#"{ "hooks": { "stop": [ { "command": "/opt/waitplay-hook --source cursor" } ] } }"#;
        let removed = uninstall_hooks_json(Some(existing), None).unwrap();
        assert!(removed.managed_hooks_present);
        assert_eq!(removed.contents, None);
    }

    #[test]
    fn a_file_that_is_not_valid_is_never_overwritten() {
        assert!(install_hooks_json(Some(b"{ nope"), COMMAND).is_err());
        assert!(install_hooks_json(Some(b"[1]"), COMMAND).is_err());
        assert!(uninstall_hooks_json(Some(b"{ nope"), None).is_err());
        assert!(install_hooks_json(Some(br#"{"hooks": []}"#), COMMAND).is_err());
        assert!(install_hooks_json(Some(br#"{"hooks": {"stop": {"command": "x"}}}"#), COMMAND).is_err());
        // an entry that is not an object is somebody else's and stays
        let kept = install_hooks_json(Some(br#"{"hooks": {"stop": ["odd"]}}"#), COMMAND).unwrap();
        assert_eq!(object(&kept.contents.unwrap())["hooks"]["stop"], json!(["odd", { "command": COMMAND }]));
        // an empty file reads as no file
        assert!(install_hooks_json(Some(b"  \n"), COMMAND).unwrap().managed_hooks_present);
    }

    #[test]
    fn cursor_hook_installation_manager_round_trips_install_and_uninstall() {
        let home = temp_home("roundtrip");
        let exe = home.join("managed").join("waitplay-hook.exe");
        let cursor_dir = home.join(".cursor");
        let hooks_path = cursor_dir.join("hooks.json");
        assert_eq!(state("cursor", &home, &exe), State::NotConfigured);

        install("cursor", &home, &exe).unwrap();
        assert_eq!(state("cursor", &home, &exe), State::Configured);
        assert!(hooks_path.is_file());
        let manifest_path = cursor_dir.join("waitplay-cursor-hooks-install.json");
        assert!(manifest_path.is_file());
        let report = report("cursor", &home, &exe).unwrap();
        assert_eq!(report.locations, vec![hooks_path.clone()]);
        assert_eq!(report.manifest.unwrap().hook_command, hook_command_text("cursor", &exe).unwrap());
        let root = object(&std::fs::read(&hooks_path).unwrap());
        assert_eq!(root["hooks"].as_object().unwrap().len(), 6);
        let shell_command = root["hooks"]["beforeShellExecution"][0]["command"].as_str().unwrap();
        // the platform's own quoting (POSIX single quotes on macOS/Linux, none for a plain Windows path)
        assert_eq!(shell_command, hook_command_text("cursor", &exe).unwrap());
        assert!(shell_command.ends_with(" cursor") && shell_command.contains("waitplay-hook.exe"), "{}", shell_command);

        remove("cursor", &home).unwrap();
        assert_eq!(state("cursor", &home, &exe), State::NotConfigured);
        assert!(!manifest_path.exists());
        assert!(!hooks_path.exists(), "a file that held nothing but our hooks goes away");
        remove("cursor", &home).unwrap();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_first_rewrite_keeps_a_backup_and_other_hooks_survive_a_round_trip() {
        let home = temp_home("backup");
        let exe = home.join("waitplay-hook.exe");
        let hooks_path = home.join(".cursor").join("hooks.json");
        std::fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        let original = r#"{ "version": 1, "hooks": { "stop": [ { "command": "my-stop-hook" } ] } }"#;
        std::fs::write(&hooks_path, original).unwrap();

        install("cursor", &home, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(home.join(".cursor").join("hooks.json.waitplay-backup")).unwrap(), original);
        remove("cursor", &home).unwrap();
        let root = object(&std::fs::read(&hooks_path).unwrap());
        assert_eq!(root["hooks"], json!({ "stop": [ { "command": "my-stop-hook" } ] }));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn an_app_that_moved_is_outdated_and_a_broken_file_is_an_error() {
        let home = temp_home("state");
        let old = home.join("old").join("waitplay-hook.exe");
        let new = home.join("new").join("waitplay-hook.exe");
        install("cursor", &home, &old).unwrap();
        assert_eq!(state("cursor", &home, &new), State::Outdated);
        install("cursor", &home, &new).unwrap();
        assert_eq!(state("cursor", &home, &new), State::Configured);
        // one of the six events missing: not fully connected
        let hooks_path = home.join(".cursor").join("hooks.json");
        let mut root = object(&std::fs::read(&hooks_path).unwrap());
        root["hooks"].as_object_mut().unwrap().remove("stop");
        std::fs::write(&hooks_path, serde_json::to_vec(&root).unwrap()).unwrap();
        assert_eq!(state("cursor", &home, &new), State::Outdated);
        std::fs::write(&hooks_path, "{ not json").unwrap();
        assert!(matches!(state("cursor", &home, &new), State::Error(_)));
        assert!(install("cursor", &home, &new).is_err());
        assert_eq!(std::fs::read_to_string(&hooks_path).unwrap(), "{ not json", "a file Vibe Play cannot read is left alone");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_command_is_the_hook_program_and_the_agent() {
        let exe = Path::new("C:/Program Files/Vibe Play/waitplay-hook.exe");
        let command = hook_command_text("cursor", exe).unwrap();
        assert!(command.ends_with(" cursor"));
        assert!(is_cursor_command(&command));
        assert!(!is_cursor_command("my-hook cursor"));
        assert_eq!(locations("cursor", Path::new("/home/u")), vec![Path::new("/home/u").join(".cursor").join("hooks.json")]);
    }
}
