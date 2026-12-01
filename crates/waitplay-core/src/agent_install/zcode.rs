// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! ZCode: `hooks.events` and `hooks.enabled` in `~/.zcode/cli/config.json`.

use super::*;

pub(super) fn zcode_events<'a>(root: &'a mut Value, path: &Path) -> Result<&'a mut Map<String, Value>, String> {
    let hooks = hooks_map(root, path)?;
    hooks.entry("events").or_insert_with(|| Value::Object(Map::new())).as_object_mut().ok_or_else(|| format!("\"hooks.events\" in {} is not an object", path.display()))
}

pub(super) fn zcode_install(path: &Path, command: &str) -> Result<(), String> {
    let mut root = read_json(path)?;
    install_events(zcode_events(&mut root, path)?, &ZCODE, "zcode", command, false)?;
    // configuration hooks are off until this says otherwise (left on by a removal: a runner without events does nothing)
    hooks_map(&mut root, path)?.insert("enabled".into(), Value::Bool(true));
    let body = serde_json::to_vec_pretty(&root).map_err(|e| e.to_string())?;
    // installing again changes nothing, so it touches nothing
    if std::fs::read(path).ok().as_deref() == Some(body.as_slice()) {
        return Ok(());
    }
    write_bytes(path, &body)
}

pub(super) fn zcode_remove(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let mut root = read_json(path)?;
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else { return Ok(()) };
    let Some(events) = hooks.get_mut("events").and_then(Value::as_object_mut) else { return Ok(()) };
    if !any_ours(events, "zcode") {
        return Ok(());
    }
    remove_events(events, "zcode")?;
    if events.is_empty() {
        hooks.remove("events");
    }
    // `enabled` only matters while there are events; leave a hooks-free config behind
    if hooks.keys().all(|k| k == "enabled") {
        hooks.clear();
    }
    prune_hooks(&mut root);
    if root.as_object().map_or(false, Map::is_empty) {
        // the config held nothing but our entries: like Open Island, remove the file instead of leaving `{}` behind
        backup_once(path)?;
        return std::fs::remove_file(path).map_err(|e| format!("cannot remove {}: {}", path.display(), e));
    }
    write_json(path, &root)
}

pub(super) fn zcode_state(path: &Path, command: &str) -> State {
    let root = match read_json(path) {
        Ok(v) => v,
        Err(e) => return State::Error(e),
    };
    let Some(events) = root.get("hooks").and_then(|h| h.get("events")).and_then(Value::as_object) else { return State::NotConfigured };
    let (found, current) = scan_events(events, &ZCODE, "zcode", command);
    if found == 0 && any_ours(events, "zcode") {
        return State::Outdated;
    }
    match verdict(found, current, ZCODE.len()) {
        State::Configured if root["hooks"]["enabled"] != Value::Bool(true) => State::Outdated,
        other => other,
    }
}

// ── tests (ZCodeHooksTests.swift) ──────────────────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const CMD: &str = "'/opt/waitplay/waitplay-hook' zcode";
    const EVENTS: [&str; 5] = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop"];

    fn scratch(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // next to the test binary, not in TMPDIR: another test in this process rewrites TMPDIR and deletes that folder
        let base = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let p = base.join(format!("wp-zcode-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn json_of(p: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    fn commands(groups: &Value) -> Vec<String> {
        groups.as_array().unwrap().iter().flat_map(|g| commands_in(g).into_iter().map(str::to_string)).collect()
    }

    const USER_CONFIG: &str = r#"{
  "provider" : "glm",
  "hooks" : {
    "events" : {
      "PostToolUse" : [
        { "matcher" : "Bash", "hooks" : [ { "type" : "command", "command" : "prettier --write" } ] }
      ]
    }
  }
}"#;

    // installIntoMissingConfigEnablesHooksAndRegistersLifecycleEvents
    // Open Island registers SessionStart, UserPromptSubmit and Stop only; Vibe Play adds the two tool events too, which is what shows
    // "Working" and the tool in the island while ZCode runs (they never block: the hook prints nothing).
    #[test]
    fn install_into_a_missing_config_enables_hooks_and_registers_the_events() {
        let dir = scratch("missing");
        let file = dir.join("config.json");
        zcode_install(&file, CMD).unwrap();
        let root = json_of(&file);
        assert_eq!(root["hooks"]["enabled"], true);
        let events = root["hooks"]["events"].as_object().unwrap();
        let mut names: Vec<&str> = events.keys().map(String::as_str).collect();
        names.sort_unstable();
        let mut want = EVENTS.to_vec();
        want.sort_unstable();
        assert_eq!(names, want);
        let stop = root["hooks"]["events"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1);
        let hooks = stop[0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!((hooks[0]["type"].clone(), hooks[0]["command"].clone()), (json!("command"), json!(CMD)));
        assert_eq!(zcode_state(&file, CMD), State::Configured);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // installPreservesUnrelatedUserHooksAndConfigKeys
    #[test]
    fn install_preserves_unrelated_user_hooks_and_config_keys() {
        let dir = scratch("preserve");
        let file = dir.join("config.json");
        std::fs::write(&file, USER_CONFIG).unwrap();
        zcode_install(&file, CMD).unwrap();
        let root = json_of(&file);
        assert_eq!(root["provider"], "glm");
        let post = root["hooks"]["events"]["PostToolUse"].as_array().unwrap();
        // the user's group first and untouched, ours behind it in a group of its own
        assert_eq!(post.len(), 2);
        assert_eq!(post[0]["matcher"], "Bash");
        assert_eq!(commands(&json!([post[0].clone()])), vec!["prettier --write".to_string()]);
        assert_eq!(commands(&json!([post[1].clone()])), vec![CMD.to_string()]);
        assert_eq!(std::fs::read_to_string(dir.join("config.json.waitplay-backup")).unwrap(), USER_CONFIG);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // installIsIdempotentAndReplacesStaleManagedCommand
    #[test]
    fn install_is_idempotent_and_replaces_a_stale_command() {
        let dir = scratch("stale");
        let file = dir.join("config.json");
        zcode_install(&file, CMD).unwrap();
        let first = std::fs::read(&file).unwrap();
        zcode_install(&file, CMD).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), first, "installing again changes nothing");
        let moved = "'/new/path/waitplay-hook' zcode";
        assert_eq!(zcode_state(&file, moved), State::Outdated);
        zcode_install(&file, moved).unwrap();
        let root = json_of(&file);
        assert_eq!(root["hooks"]["events"]["Stop"].as_array().unwrap().len(), 1);
        assert!(!std::fs::read_to_string(&file).unwrap().contains("/opt/waitplay"));
        assert_eq!(zcode_state(&file, moved), State::Configured);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // uninstallRemovesManagedHooksAndPreservesUserEntries
    #[test]
    fn uninstall_removes_the_managed_hooks_and_preserves_user_entries() {
        let dir = scratch("uninstall");
        let file = dir.join("config.json");
        std::fs::write(&file, USER_CONFIG).unwrap();
        zcode_install(&file, CMD).unwrap();
        zcode_remove(&file).unwrap();
        let root = json_of(&file);
        assert_eq!(root["provider"], "glm");
        let events = root["hooks"]["events"].as_object().unwrap();
        assert_eq!(events.keys().collect::<Vec<_>>(), vec!["PostToolUse"]);
        assert_eq!(commands(&root["hooks"]["events"]["PostToolUse"]), vec!["prettier --write".to_string()]);
        assert_eq!(zcode_state(&file, CMD), State::NotConfigured);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // uninstallDetectsManagedHookSharingGroupWithUserHook
    #[test]
    fn uninstall_finds_a_managed_hook_that_shares_a_group_with_a_user_hook() {
        let dir = scratch("shared");
        let file = dir.join("config.json");
        let config = json!({"hooks": {"enabled": true, "events": {"Stop": [{"hooks": [
            {"type": "command", "command": CMD},
            {"type": "command", "command": "user-notify"}
        ]}]}}});
        std::fs::write(&file, serde_json::to_string_pretty(&config).unwrap()).unwrap();
        assert_eq!(zcode_state(&file, CMD), State::Outdated, "one of five events");
        zcode_remove(&file).unwrap();
        let root = json_of(&file);
        let stop = root["hooks"]["events"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1);
        assert_eq!(commands(&root["hooks"]["events"]["Stop"]), vec!["user-notify".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // reformattedConfigWithoutManagedHooksIsNotReportedInstalled
    #[test]
    fn a_reformatted_config_without_managed_hooks_is_not_reported_installed() {
        let dir = scratch("reformatted");
        let file = dir.join("config.json");
        std::fs::write(&file, "{\n  \"provider\" : \"glm\"\n}").unwrap();
        assert_eq!(zcode_state(&file, CMD), State::NotConfigured);
        // the same hooks, written compactly by another tool: still seen
        zcode_install(&file, CMD).unwrap();
        let compact = serde_json::to_string(&json_of(&file)).unwrap();
        std::fs::write(&file, compact).unwrap();
        assert_eq!(zcode_state(&file, CMD), State::Configured);
        // hooks that are installed but switched off do not run
        let mut root = json_of(&file);
        root["hooks"]["enabled"] = json!(false);
        std::fs::write(&file, serde_json::to_string(&root).unwrap()).unwrap();
        assert_eq!(zcode_state(&file, CMD), State::Outdated);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // uninstallWithoutManagedHooksLeavesConfigUntouched
    #[test]
    fn uninstall_without_managed_hooks_leaves_the_config_untouched() {
        let dir = scratch("untouched");
        let file = dir.join("config.json");
        let original = "{\n  \"provider\" : \"glm\"\n}";
        std::fs::write(&file, original).unwrap();
        zcode_remove(&file).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original, "not even re-formatted");
        assert!(!dir.join("config.json.waitplay-backup").exists());
        // a user's own hooks block is left as it is, too
        let own = r#"{"hooks":{"enabled":true,"events":{"Stop":[{"hooks":[{"type":"command","command":"say done"}]}]}}}"#;
        std::fs::write(&file, own).unwrap();
        zcode_remove(&file).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), own);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // uninstallOfMissingConfigIsANoOp
    #[test]
    fn uninstall_of_a_missing_config_is_a_no_op() {
        let dir = scratch("nofile");
        let file = dir.join("config.json");
        zcode_remove(&file).unwrap();
        assert!(!file.exists());
        assert_eq!(zcode_state(&file, CMD), State::NotConfigured);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // uninstallRecognizesLegacyManagedCommands
    // Vibe Play's equivalent of Open Island's `OpenIslandHooks --source zcode`: the hook program wherever it lived, with the agent
    // argument spelled either way.
    #[test]
    fn uninstall_recognises_legacy_managed_commands_and_removes_a_file_that_only_held_them() {
        let dir = scratch("legacy");
        let file = dir.join("config.json");
        for legacy in ["/old/waitplay-hook zcode", "\"C:/Old Place/waitplay-hook.exe\" --source zcode", "'/old/waitplay-hook' zcode"] {
            let config = json!({"hooks": {"enabled": true, "events": {"Stop": [{"hooks": [{"type": "command", "command": legacy}]}]}}});
            std::fs::write(&file, serde_json::to_string_pretty(&config).unwrap()).unwrap();
            assert_eq!(zcode_state(&file, CMD), State::Outdated, "{}", legacy);
            zcode_remove(&file).unwrap();
            assert!(!file.exists(), "{}: nothing else was in the file, so it goes away", legacy);
        }
        // a command that merely mentions zcode is not ours
        let other = json!({"hooks": {"events": {"Stop": [{"hooks": [{"type": "command", "command": "notify zcode"}]}]}}});
        std::fs::write(&file, serde_json::to_string(&other).unwrap()).unwrap();
        zcode_remove(&file).unwrap();
        assert_eq!(json_of(&file), other);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_config_that_cannot_be_read_as_hooks_is_never_overwritten() {
        let dir = scratch("broken");
        let file = dir.join("config.json");
        for broken in ["{ not json", "[1, 2]", r#"{"hooks": []}"#, r#"{"hooks": {"events": []}}"#] {
            std::fs::write(&file, broken).unwrap();
            assert!(zcode_install(&file, CMD).is_err(), "{}", broken);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
        }
        std::fs::write(&file, "{ not json").unwrap();
        assert!(matches!(zcode_state(&file, CMD), State::Error(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // managerRoundTripOnDisk
    #[test]
    fn manager_round_trip_on_disk() {
        let home = scratch("manager");
        let exe = Path::new("C:/Program Files/WaitPlay/waitplay-hook.exe");
        let file = home.join(".zcode").join("cli").join("config.json");
        assert_eq!(report("zcode", &home, exe).unwrap().state, State::NotConfigured);
        install("zcode", &home, exe).unwrap();
        let status = report("zcode", &home, exe).unwrap();
        assert_eq!(status.state, State::Configured);
        assert_eq!(status.locations, vec![file.clone()]);
        assert_eq!(status.manifest.unwrap().hook_command, hook_command_text("zcode", exe).unwrap());
        assert!(file.parent().unwrap().join("waitplay-zcode-hooks-install.json").is_file());
        remove("zcode", &home).unwrap();
        let status = report("zcode", &home, exe).unwrap();
        assert_eq!(status.state, State::NotConfigured);
        assert!(status.manifest.is_none());
        assert!(!file.exists(), "the config only held our hooks");
        assert!(!file.parent().unwrap().join("waitplay-zcode-hooks-install.json").exists());
        let _ = std::fs::remove_dir_all(&home);
    }
}
