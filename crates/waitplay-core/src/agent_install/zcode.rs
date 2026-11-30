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
    // configuration hooks are off until this says otherwise
    hooks_map(&mut root, path)?.insert("enabled".into(), Value::Bool(true));
    write_json(path, &root)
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

// ── Kimi: [[hooks]] tables in config.toml ──────────────────────────────────────────────────────────────────────────────────
