// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Factory (Droid): `hooks.json` and `settings.json` in `~/.factory`, `hooks.json` wins per event.

use super::*;

pub(super) fn factory_files(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("hooks.json"), dir.join("settings.json"))
}

/// Where an event of ours has to live so the agent reads it: an event that `hooks.json` defines replaces the one in `settings.json`.
pub(super) fn factory_in_hooks_json(hooks_json: &Value, event: &str) -> bool {
    hooks_json.as_object().map_or(false, |o| o.get(event).and_then(Value::as_array).is_some())
}

pub(super) fn factory_install(dir: &Path, command: &str) -> Result<(), String> {
    let (hooks_path, settings_path) = factory_files(dir);
    let mut hooks_json = read_json(&hooks_path)?;
    let mut settings = read_json(&settings_path)?;
    let before = (hooks_json.clone(), settings.clone());
    {
        let hobj = hooks_json.as_object_mut().ok_or_else(|| format!("{} is not a JSON object", hooks_path.display()))?;
        remove_events(hobj, "factory")?;
    }
    {
        let smap = hooks_map(&mut settings, &settings_path)?;
        remove_events(smap, "factory")?;
    }
    for spec in FACTORY {
        let target: &mut Map<String, Value> = if factory_in_hooks_json(&hooks_json, spec.name) {
            hooks_json.as_object_mut().ok_or("hooks.json is not an object")?
        } else {
            hooks_map(&mut settings, &settings_path)?
        };
        let list = target.entry(spec.name).or_insert_with(|| Value::Array(Vec::new()));
        list.as_array_mut().ok_or_else(|| format!("\"{}\" in the hooks is not a list", spec.name))?.push(group(&spec, command, false));
    }
    if hooks_json != before.0 {
        write_json(&hooks_path, &hooks_json)?;
    }
    if settings != before.1 {
        write_json(&settings_path, &settings)?;
    }
    Ok(())
}

pub(super) fn factory_remove(dir: &Path) -> Result<(), String> {
    let (hooks_path, settings_path) = factory_files(dir);
    if hooks_path.exists() {
        let mut v = read_json(&hooks_path)?;
        if let Some(o) = v.as_object_mut() {
            if any_ours(o, "factory") {
                remove_events(o, "factory")?;
                write_json(&hooks_path, &v)?;
            }
        }
    }
    settings_remove(&settings_path, "factory")
}

pub(super) fn factory_state(dir: &Path, command: &str) -> State {
    let (hooks_path, settings_path) = factory_files(dir);
    let (hooks_json, settings) = match (read_json(&hooks_path), read_json(&settings_path)) {
        (Ok(h), Ok(s)) => (h, s),
        (Err(e), _) | (_, Err(e)) => return State::Error(e),
    };
    let empty = Map::new();
    let hmap = hooks_json.as_object().unwrap_or(&empty);
    let smap = settings.get("hooks").and_then(Value::as_object).unwrap_or(&empty);
    let (mut found, mut current) = (0, 0);
    for spec in FACTORY {
        let (f, c) = scan_events(if factory_in_hooks_json(&hooks_json, spec.name) { hmap } else { smap }, &[spec], "factory", command);
        found += f;
        current += c;
    }
    if found == 0 && (any_ours(hmap, "factory") || any_ours(smap, "factory")) {
        return State::Outdated;
    }
    verdict(found, current, FACTORY.len())
}
