// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! OpenCode: one plugin file, `~/.config/opencode/plugins/waitplay.js`, registered in the `plugin` list of
//! `~/.config/opencode/config.json` (Open Island's `OpenCodePluginInstallationManager`, which writes `open-island.js`).
//!
//! The plugin reports OpenCode's sessions, tools, permission requests and questions to the bridge itself and leaves a marker file
//! while it runs, so the session watcher (`waitplay-hook opencode-watch`) stands down; without the plugin the watcher follows
//! OpenCode's database as before.
//!
//! Differences from Open Island, each deliberate:
//! * "Is the plugin current?" is decided by comparing the file with what this installer would write now (the template with the hook
//!   program's path), not by handing the expected bytes in: a template change or a moved Vibe Play is "outdated" at once.
//! * A `config.json` that is not valid JSON (OpenCode also reads comments in it) is never rewritten; Open Island starts again from
//!   an empty object and replaces it. A plugin file that does not start with [`OPENCODE_MARK`] is never overwritten or removed.
//! * Backups are the shared `.waitplay-backup` copy next to the file, made once, instead of a timestamped copy at every install.

use super::*;

pub(super) const OPENCODE_TEMPLATE: &str = include_str!("../../../waitplay-app/assets/opencode_plugin.js");
/// The line that marks the plugin as Vibe Play's own (within its first lines: a notice of origin may precede it).
pub(super) const OPENCODE_MARK: &str = "// waitplay-managed:";
/// Where the hook program's path goes: a JSON string.
pub(super) const OPENCODE_HOOK_PLACEHOLDER: &str = "__WAITPLAY_HOOK__";
/// The plugin's file name in OpenCode's `plugins` folder.
pub const OPENCODE_PLUGIN_FILE: &str = "waitplay.js";

/// `openCodeConfigDirectory`: `~/.config/opencode`. The install manifest lives here.
pub(super) fn opencode_dir(home: &Path) -> PathBuf {
    home.join(".config").join("opencode")
}

/// `pluginFileURL`.
pub(super) fn opencode_location(home: &Path) -> PathBuf {
    opencode_dir(home).join("plugins").join(OPENCODE_PLUGIN_FILE)
}

/// `configURL`.
fn opencode_config(home: &Path) -> PathBuf {
    opencode_dir(home).join("config.json")
}

fn is_managed(text: &str) -> bool {
    text.lines().take(4).any(|l| l.trim_start().starts_with(OPENCODE_MARK))
}

/// The template with the hook program's path filled in. A template without the placeholder is rejected.
pub(super) fn opencode_render(template: &str, exe: &Path) -> Result<String, String> {
    if !template.contains(OPENCODE_HOOK_PLACEHOLDER) {
        return Err("The bundled OpenCode plugin is missing its hook placeholder.".to_string());
    }
    // forward slashes work in every shell and in Node
    let program = serde_json::to_string(&exe.to_string_lossy().replace('\\', "/")).map_err(|e| e.to_string())?;
    Ok(template.replace(OPENCODE_HOOK_PLACEHOLDER, &program))
}

/// What Vibe Play writes when the hook program lives at `exe`.
pub(super) fn opencode_source(exe: &Path) -> Result<String, String> {
    opencode_render(OPENCODE_TEMPLATE, exe)
}

/// `pluginFileReference`: the plugin as OpenCode's `plugin` list names a local file.
pub(super) fn opencode_reference(plugin: &Path) -> String {
    let text = plugin.to_string_lossy().replace('\\', "/");
    if text.starts_with('/') {
        format!("file://{}", text)
    } else {
        format!("file:///{}", text)
    }
}

/// An entry of the `plugin` list that is Vibe Play's plugin: the exact reference, or any path that ends in the plugin's file name.
fn is_our_entry(entry: &str, reference: &str) -> bool {
    entry == reference || entry.ends_with(&format!("/{}", OPENCODE_PLUGIN_FILE))
}

/// The `plugin` list of the config (`Ok(None)`: there is none).
fn plugin_list(root: &Value) -> Result<Option<&Vec<Value>>, String> {
    match root.get("plugin") {
        None => Ok(None),
        Some(Value::Array(list)) => Ok(Some(list)),
        Some(_) => Err("\"plugin\" in OpenCode's config.json is not a list".to_string()),
    }
}

fn is_registered(root: &Value, reference: &str) -> Result<bool, String> {
    Ok(plugin_list(root)?.map_or(false, |list| list.iter().filter_map(Value::as_str).any(|e| is_our_entry(e, reference))))
}

fn config_root(config: &Path) -> Result<Value, String> {
    let root = read_json(config)?;
    if root.is_object() {
        Ok(root)
    } else {
        Err(format!("{} is not a JSON object", config.display()))
    }
}

/// `install`: the plugin file, then its entry in the config (a stale entry of ours is replaced, the user's other plugins stay).
pub(super) fn opencode_install(home: &Path, exe: &Path) -> Result<(), String> {
    let plugin = opencode_location(home);
    let config = opencode_config(home);
    let source = opencode_source(exe)?;
    if let Some(existing) = read_text(&plugin)? {
        if !is_managed(&existing) {
            return Err(format!("{} already exists and was not written by Vibe Play", plugin.display()));
        }
    }
    // read the config first: one that cannot be read leaves everything as it is
    let mut root = config_root(&config)?;
    let reference = opencode_reference(&plugin);
    let mut list: Vec<Value> = plugin_list(&root)?.cloned().unwrap_or_default();
    list.retain(|e| !e.as_str().map_or(false, |s| is_our_entry(s, &reference)));
    list.push(Value::String(reference));
    root["plugin"] = Value::Array(list);
    write_bytes(&plugin, source.as_bytes())?;
    write_json(&config, &root)
}

/// `uninstall`: the plugin file (only Vibe Play's own) and its entry in the config; an empty `plugin` list goes with it.
pub(super) fn opencode_remove(home: &Path) -> Result<(), String> {
    let plugin = opencode_location(home);
    let config = opencode_config(home);
    let mut root = config_root(&config)?;
    let reference = opencode_reference(&plugin);
    let kept: Option<Vec<Value>> = plugin_list(&root)?.and_then(|list| {
        let kept: Vec<Value> = list.iter().filter(|e| !e.as_str().map_or(false, |s| is_our_entry(s, &reference))).cloned().collect();
        (kept.len() != list.len()).then_some(kept)
    });
    if let Some(kept) = kept {
        if kept.is_empty() {
            root.as_object_mut().map(|o| o.remove("plugin"));
        } else {
            root["plugin"] = Value::Array(kept);
        }
        write_json(&config, &root)?;
    }
    match read_text(&plugin)? {
        Some(existing) if is_managed(&existing) => std::fs::remove_file(&plugin).map_err(|e| format!("cannot remove {}: {}", plugin.display(), e)),
        _ => Ok(()),
    }
}

/// `status`: installed means the file is there and registered; current means it is what this installer would write now.
pub(super) fn opencode_state(home: &Path, exe: &Path) -> State {
    let plugin = opencode_location(home);
    let present = match read_text(&plugin) {
        Ok(text) => text,
        Err(e) => return State::Error(e),
    };
    let root = match config_root(&opencode_config(home)) {
        Ok(root) => root,
        Err(e) => return State::Error(e),
    };
    let registered = match is_registered(&root, &opencode_reference(&plugin)) {
        Ok(r) => r,
        Err(e) => return State::Error(e),
    };
    match present {
        None if !registered => State::NotConfigured,
        None => State::Outdated,
        Some(text) if !is_managed(&text) => State::Error(format!("{} exists and was not written by Vibe Play", plugin.display())),
        Some(text) => match opencode_source(exe) {
            Ok(want) if registered && text == want => State::Configured,
            Ok(_) => State::Outdated,
            Err(e) => State::Error(e),
        },
    }
}

/// The `integration` object the settings page shows. `place` is "PC" or "Mac". The watcher follows OpenCode's database whether or
/// not the plugin is installed; the plugin adds the island's approve, deny and answer, and takes over the reporting.
pub fn opencode_integration_json(detected: bool, home: &Path, exe: &Path, place: &str, watcher_on: bool, watcher_error: Option<&str>) -> Value {
    if !detected {
        return json!({"state": "notConfigured", "detail": format!("OpenCode was not found on this {}.", place), "canInstall": false, "howTo": ""});
    }
    let plugin = opencode_location(home).display().to_string();
    let following = match (watcher_on, watcher_error) {
        (_, Some(e)) => format!(" The session watcher stopped: {}", e),
        (true, None) => " Without the plugin, turns are followed from OpenCode's database.".to_string(),
        (false, None) => " The session watcher is off, so only the plugin reports.".to_string(),
    };
    match opencode_state(home, exe) {
        State::Configured => json!({"state": "configured", "detail": format!("Plugin installed in {}. Approve, deny and answer from the island. Restart OpenCode if it is already running.{}", plugin, following), "canInstall": true, "howTo": ""}),
        State::NotConfigured => {
            let detail = if watcher_on && watcher_error.is_none() {
                format!("Vibe Play follows OpenCode's database. Connect writes a plugin into {} so you can also approve, deny and answer from the island.", plugin)
            } else {
                format!("Not connected yet. Connect writes Vibe Play's plugin into {} and follows OpenCode's database.", plugin)
            };
            json!({"state": "notConfigured", "detail": detail, "canInstall": true, "howTo": ""})
        }
        State::Outdated => json!({"state": "notConfigured", "detail": "The plugin is out of date or points to an old Vibe Play location. Connect to update it.", "canInstall": true, "howTo": ""}),
        State::Error(e) => json!({"state": "error", "detail": e, "canInstall": false, "howTo": ""}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const EXE: &str = "C:/Program Files/WaitPlay/waitplay-hook.exe";

    fn scratch(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // next to the test binary, not in TMPDIR: another test in this process rewrites TMPDIR and deletes that folder
        let base = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let p = base.join(format!("wp-opencode-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn config_of(home: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(opencode_config(home)).unwrap()).unwrap()
    }

    #[test]
    fn the_bundled_plugin_is_vibe_plays_and_takes_the_hook_program() {
        assert!(is_managed(OPENCODE_TEMPLATE));
        assert!(OPENCODE_TEMPLATE.contains(OPENCODE_HOOK_PLACEHOLDER));
        let rendered = opencode_source(Path::new(r"C:\Program Files\WaitPlay\waitplay-hook.exe")).unwrap();
        assert!(!rendered.contains(OPENCODE_HOOK_PLACEHOLDER));
        assert!(rendered.contains("\"C:/Program Files/WaitPlay/waitplay-hook.exe\""));
        assert!(opencode_render("const HOOK = \"\";", Path::new(EXE)).is_err(), "a template without the placeholder is rejected");
    }

    #[test]
    fn the_rendered_plugin_is_valid_javascript() {
        // `node --check` is the parser the plugin runs in; a machine without Node has nothing to check with
        if !Command::new("node").arg("--version").output().map_or(false, |o| o.status.success()) {
            return;
        }
        let dir = scratch("syntax");
        let file = dir.join("waitplay.mjs");
        std::fs::write(&file, opencode_source(Path::new(EXE)).unwrap()).unwrap();
        let out = Command::new("node").arg("--check").arg(&file).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_plugin_is_referenced_as_a_file_url() {
        assert_eq!(opencode_reference(Path::new("/Users/me/.config/opencode/plugins/waitplay.js")), "file:///Users/me/.config/opencode/plugins/waitplay.js");
        assert_eq!(opencode_reference(Path::new(r"C:\Users\me\.config\opencode\plugins\waitplay.js")), "file:///C:/Users/me/.config/opencode/plugins/waitplay.js");
        let reference = "file:///C:/Users/me/.config/opencode/plugins/waitplay.js";
        assert!(is_our_entry(reference, reference));
        assert!(is_our_entry("file:///elsewhere/plugins/waitplay.js", reference));
        assert!(!is_our_entry("file:///x/other.js", reference));
        assert!(!is_our_entry("opencode-gemini-auth", reference));
    }

    // OpenCodePluginInstallationManagerTests.statusDetectsOutdatedManagedPlugin
    #[test]
    fn a_moved_app_or_an_older_template_is_outdated_until_installed_again() {
        let home = scratch("outdated");
        assert_eq!(opencode_state(&home, Path::new(EXE)), State::NotConfigured);
        opencode_install(&home, Path::new(EXE)).unwrap();
        assert_eq!(opencode_state(&home, Path::new(EXE)), State::Configured);
        let moved = Path::new("/old/waitplay-hook");
        assert_eq!(opencode_state(&home, moved), State::Outdated);
        opencode_install(&home, moved).unwrap();
        assert_eq!(opencode_state(&home, moved), State::Configured);
        opencode_install(&home, Path::new(EXE)).unwrap();
        assert!(!std::fs::read_to_string(opencode_location(&home)).unwrap().contains("/old/"));

        // what an older template wrote is still ours and is brought up to date
        std::fs::write(opencode_location(&home), "// waitplay-managed: older\nexport default {};\n").unwrap();
        assert_eq!(opencode_state(&home, Path::new(EXE)), State::Outdated);
        opencode_install(&home, Path::new(EXE)).unwrap();
        assert_eq!(opencode_state(&home, Path::new(EXE)), State::Configured);
        let _ = std::fs::remove_dir_all(&home);
    }

    // OpenCodePluginInstallationManagerTests.statusDoesNotAssumePluginIsCurrentWithoutExpectedData: a file that merely exists is not
    // current, and a plugin the config does not list is not installed
    #[test]
    fn a_plugin_that_is_not_what_this_installer_writes_is_not_current() {
        let home = scratch("current");
        opencode_install(&home, Path::new(EXE)).unwrap();
        std::fs::write(opencode_location(&home), "// waitplay-managed: plugin\n").unwrap();
        assert_eq!(opencode_state(&home, Path::new(EXE)), State::Outdated);

        std::fs::write(opencode_config(&home), "{}").unwrap();
        assert_eq!(opencode_state(&home, Path::new(EXE)), State::Outdated, "the file is there, OpenCode is not told");
        std::fs::remove_file(opencode_location(&home)).unwrap();
        assert_eq!(opencode_state(&home, Path::new(EXE)), State::NotConfigured);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_registers_the_plugin_and_keeps_everything_else() {
        let home = scratch("register");
        std::fs::create_dir_all(opencode_dir(&home)).unwrap();
        std::fs::write(
            opencode_config(&home),
            r#"{"model": "anthropic/claude", "plugin": ["opencode-gemini-auth", "file:///old/place/waitplay.js"], "theme": "dark"}"#,
        )
        .unwrap();
        opencode_install(&home, Path::new(EXE)).unwrap();
        opencode_install(&home, Path::new(EXE)).unwrap();
        let config = config_of(&home);
        assert_eq!(config["model"], "anthropic/claude");
        assert_eq!(config["theme"], "dark");
        let list: Vec<&str> = config["plugin"].as_array().unwrap().iter().map(|e| e.as_str().unwrap()).collect();
        assert_eq!(list.len(), 2, "the user's plugin and exactly one of ours: {:?}", list);
        assert_eq!(list[0], "opencode-gemini-auth");
        assert_eq!(list[1], opencode_reference(&opencode_location(&home)));
        assert!(opencode_dir(&home).join("config.json.waitplay-backup").exists(), "the user's config is copied before the first rewrite");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn uninstall_removes_the_plugin_and_its_entry_and_keeps_the_rest() {
        let home = scratch("remove");
        opencode_install(&home, Path::new(EXE)).unwrap();
        assert!(config_of(&home)["plugin"].is_array());
        let sibling = opencode_location(&home).with_file_name("user-plugin.js");
        std::fs::write(&sibling, "export default {};\n").unwrap();
        opencode_remove(&home).unwrap();
        assert!(!opencode_location(&home).exists());
        assert!(config_of(&home).get("plugin").is_none(), "an empty plugin list goes with the plugin");
        assert!(sibling.exists());
        assert_eq!(opencode_state(&home, Path::new(EXE)), State::NotConfigured);

        std::fs::write(opencode_config(&home), r#"{"plugin": ["a", "file:///x/waitplay.js"]}"#).unwrap();
        opencode_remove(&home).unwrap();
        assert_eq!(config_of(&home)["plugin"], json!(["a"]));
        // nothing to remove is not an error
        let empty = scratch("remove-empty");
        opencode_remove(&empty).unwrap();
        assert!(!opencode_config(&empty).exists());
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn a_user_file_or_an_unreadable_config_is_never_overwritten() {
        let home = scratch("refuse");
        let plugin = opencode_location(&home);
        std::fs::create_dir_all(plugin.parent().unwrap()).unwrap();
        std::fs::write(&plugin, "export default {};\n").unwrap();
        assert!(opencode_install(&home, Path::new(EXE)).is_err());
        assert!(matches!(opencode_state(&home, Path::new(EXE)), State::Error(_)));
        opencode_remove(&home).unwrap();
        assert_eq!(std::fs::read_to_string(&plugin).unwrap(), "export default {};\n", "a plugin of the user's is not removed");
        std::fs::remove_file(&plugin).unwrap();

        // OpenCode reads comments in its config; Vibe Play does not, and so does not touch it
        let commented = "{\n  // my plugins\n  \"plugin\": []\n}\n";
        std::fs::write(opencode_config(&home), commented).unwrap();
        assert!(opencode_install(&home, Path::new(EXE)).is_err());
        assert!(opencode_remove(&home).is_err());
        assert!(matches!(opencode_state(&home, Path::new(EXE)), State::Error(_)));
        assert_eq!(std::fs::read_to_string(opencode_config(&home)).unwrap(), commented);
        assert!(!plugin.exists(), "nothing is written when the config cannot be read");

        std::fs::write(opencode_config(&home), r#"{"plugin": "nope"}"#).unwrap();
        assert!(opencode_install(&home, Path::new(EXE)).is_err());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_install_through_the_shared_entry_points_leaves_a_manifest_in_the_config_folder() {
        let home = scratch("manifest");
        let exe = home.join("waitplay-hook.exe");
        std::fs::write(&exe, b"x").unwrap();
        apply("opencode", true, &home, &exe).unwrap();
        let report = report("opencode", &home, &exe).unwrap();
        assert_eq!(report.state, State::Configured);
        assert_eq!(report.locations, vec![opencode_location(&home)]);
        let manifest = report.manifest.expect("the manifest is written next to the config");
        assert_eq!(manifest.hook_command, exe.to_string_lossy().replace('\\', "/"));
        assert!(opencode_dir(&home).join(manifest::file_name("opencode")).is_file());
        apply("opencode", false, &home, &exe).unwrap();
        assert!(!opencode_dir(&home).join(manifest::file_name("opencode")).exists());
        assert_eq!(state("opencode", &home, &exe), State::NotConfigured);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_settings_page_says_what_the_plugin_adds() {
        let home = scratch("json");
        let exe = Path::new(EXE);
        let j = |detected, on, err: Option<&str>| opencode_integration_json(detected, &home, exe, "PC", on, err);
        assert_eq!(j(false, true, None)["canInstall"], false);
        assert!(j(false, true, None)["detail"].as_str().unwrap().contains("not found on this PC"));
        assert_eq!(j(true, true, None)["state"], "notConfigured");
        assert!(j(true, true, None)["detail"].as_str().unwrap().contains("approve, deny and answer"));
        opencode_install(&home, exe).unwrap();
        assert_eq!(j(true, true, None)["state"], "configured");
        assert!(j(true, false, None)["detail"].as_str().unwrap().contains("watcher is off"));
        assert!(j(true, true, Some("boom"))["detail"].as_str().unwrap().contains("boom"));
        assert_eq!(opencode_integration_json(true, &home, Path::new("/old/waitplay-hook"), "PC", true, None)["state"], "notConfigured");
        let _ = std::fs::remove_dir_all(&home);
    }
}
