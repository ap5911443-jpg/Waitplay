// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Connecting Codex (shared by the Windows and the macOS app): Vibe Play's hooks in `<CODEX_HOME>/hooks.json` and the `hooks` feature
//! flag in `<CODEX_HOME>/config.toml`. Port of Open Island's `CodexHookInstaller` and `CodexHookInstallationManager`.
//!
//! * Four events are registered (`SessionStart` for `startup|resume`, `UserPromptSubmit`, `PermissionRequest`, `Stop`), the low-noise
//!   footprint of Open Island: a hook per shell command would fill the terminal with log lines, and what a turn is doing comes from the
//!   session files the watcher follows anyway. `PermissionRequest` is what lets the island approve and deny.
//! * Everything else in `hooks.json` and `config.toml` is kept. A hooks file that is not valid JSON is never overwritten. The first
//!   rewrite of a file leaves a `.waitplay-backup` copy next to it.
//! * The feature flag is `hooks` in current Codex and `codex_hooks` in older versions (`codex features list`, else the version, says
//!   which). A flag that Vibe Play switched on is switched off again when the last hook is removed (the manifest remembers it).
//! * Windows config files keep their CRLF line endings.

use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const MANAGED_STATUS_MESSAGE: &str = "Managed by Vibe Play";
const MANIFEST_FILE: &str = "waitplay-install.json";
/// The command line argument of `waitplay-hook` that reads Codex's hook JSON.
const HOOK_ARG: &str = "codex-hook";
const TIMEOUT: u32 = 45;
/// `PermissionRequest` waits for the island's answer for up to 55 s; Codex is told to allow it a little longer.
const INTERACTIVE_TIMEOUT: u32 = 70;

/// (event, matcher, timeout in seconds)
const EVENTS: [(&str, Option<&str>, u32); 4] =
    [("SessionStart", Some("startup|resume"), TIMEOUT), ("UserPromptSubmit", None, TIMEOUT), ("PermissionRequest", None, INTERACTIVE_TIMEOUT), ("Stop", None, TIMEOUT)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatureKey {
    /// `hooks`: Codex 0.130 and newer.
    Current,
    /// `codex_hooks`: older Codex.
    Legacy,
}

impl FeatureKey {
    fn name(self) -> &'static str {
        match self {
            FeatureKey::Current => "hooks",
            FeatureKey::Legacy => "codex_hooks",
        }
    }

    fn alternate(self) -> FeatureKey {
        match self {
            FeatureKey::Current => FeatureKey::Legacy,
            FeatureKey::Legacy => FeatureKey::Current,
        }
    }
}

/// Codex's folder (`CODEX_HOME`, else `~/.codex`).
pub fn codex_dir(home: &Path) -> PathBuf {
    crate::paths::codex_home_in(home, std::env::var_os("CODEX_HOME").as_deref())
}

pub fn hooks_path(dir: &Path) -> PathBuf {
    dir.join("hooks.json")
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join("config.toml")
}

pub fn manifest_path(dir: &Path) -> PathBuf {
    dir.join(MANIFEST_FILE)
}

// ── hooks.json ────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// The result of changing a hooks file.
#[derive(Debug, PartialEq)]
pub struct HookMutation {
    /// The new text; `None`: nothing is left, the file should not exist.
    pub contents: Option<String>,
    pub changed: bool,
    pub has_remaining_hooks: bool,
}

const INVALID_HOOKS: &str = "The existing Codex hooks file is not valid JSON.";

fn load_root(existing: Option<&str>) -> Result<Map<String, Value>, String> {
    let Some(text) = existing.filter(|t| !t.trim().is_empty()) else { return Ok(Map::new()) };
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(o)) => Ok(o),
        _ => Err(INVALID_HOOKS.to_string()),
    }
}

fn serialize(root: &Map<String, Value>) -> String {
    let mut text = serde_json::to_string_pretty(&Value::Object(root.clone())).unwrap_or_else(|_| "{}".into());
    text.push('\n');
    text
}

/// A hook command Vibe Play wrote, wherever the hook program lived then.
fn is_our_command(command: &str) -> bool {
    let c = command.trim();
    c.contains("waitplay-hook") && (c.ends_with(&format!(" {}", HOOK_ARG)) || c.contains(&format!(" {} ", HOOK_ARG)))
}

fn is_managed_hook(hook: &Value, managed_command: Option<&str>) -> bool {
    if hook.get("statusMessage").and_then(Value::as_str) == Some(MANAGED_STATUS_MESSAGE) {
        return true;
    }
    let Some(command) = hook.get("command").and_then(Value::as_str) else { return false };
    managed_command == Some(command) || is_our_command(command)
}

/// The groups of an event without the managed hooks; a group left with no hook is dropped. Anything that is not an object stays.
fn sanitize(groups: &[Value], managed_command: Option<&str>) -> Vec<Value> {
    groups
        .iter()
        .filter_map(|item| {
            let Some(group) = item.as_object() else { return Some(item.clone()) };
            let Some(hooks) = group.get("hooks").and_then(Value::as_array) else { return Some(item.clone()) };
            let kept: Vec<Value> = hooks.iter().filter(|h| !is_managed_hook(h, managed_command)).cloned().collect();
            if kept.is_empty() {
                return None;
            }
            let mut group = group.clone();
            group.insert("hooks".into(), Value::Array(kept));
            Some(Value::Object(group))
        })
        .collect()
}

fn contains_managed(groups: &[Value], managed_command: Option<&str>) -> bool {
    groups.iter().filter_map(|g| g.get("hooks")?.as_array()).any(|hooks| hooks.iter().any(|h| is_managed_hook(h, managed_command)))
}

fn managed_group(matcher: Option<&str>, command: &str, timeout: u32) -> Value {
    let mut group = Map::new();
    group.insert("hooks".into(), json!([{ "type": "command", "command": command, "timeout": timeout }]));
    if let Some(m) = matcher {
        group.insert("matcher".into(), json!(m));
    }
    Value::Object(group)
}

fn hooks_object(root: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    match root.get("hooks") {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(o)) => Ok(o.clone()),
        Some(_) => Err("\"hooks\" in the Codex hooks file is not an object.".to_string()),
    }
}

fn groups_of(hooks: &Map<String, Value>, event: &str) -> Vec<Value> {
    hooks.get(event).and_then(Value::as_array).cloned().unwrap_or_default()
}

pub fn install_hooks_json(existing: Option<&str>, command: &str) -> Result<HookMutation, String> {
    let mut root = load_root(existing)?;
    let existing_hooks = hooks_object(&root)?;
    let mut hooks = Map::new();
    for (event, value) in &existing_hooks {
        let cleaned = sanitize(value.as_array().map(Vec::as_slice).unwrap_or(&[]), Some(command));
        if !cleaned.is_empty() {
            hooks.insert(event.clone(), Value::Array(cleaned));
        }
    }
    for (event, matcher, timeout) in EVENTS {
        let mut groups = sanitize(&groups_of(&hooks, event), Some(command));
        groups.push(managed_group(matcher, command, timeout));
        hooks.insert(event.to_string(), Value::Array(groups));
    }
    root.insert("hooks".into(), Value::Object(hooks));
    let text = serialize(&root);
    let changed = existing != Some(text.as_str());
    Ok(HookMutation { contents: Some(text), changed, has_remaining_hooks: true })
}

pub fn uninstall_hooks_json(existing: Option<&str>, managed_command: Option<&str>) -> Result<HookMutation, String> {
    let Some(existing) = existing else { return Ok(HookMutation { contents: None, changed: false, has_remaining_hooks: false }) };
    let mut root = load_root(Some(existing))?;
    let mut hooks = hooks_object(&root)?;
    let mut mutated = false;
    let events: Vec<String> = hooks.keys().cloned().collect();
    for event in events {
        let groups = groups_of(&hooks, &event);
        let cleaned = sanitize(&groups, managed_command);
        if cleaned.len() != groups.len() || contains_managed(&groups, managed_command) {
            mutated = true;
        }
        if cleaned.is_empty() {
            hooks.remove(&event);
        } else {
            hooks.insert(event, Value::Array(cleaned));
        }
    }
    if hooks.is_empty() {
        root.remove("hooks");
        // nothing but our hooks was in the file: it goes away with them
        let contents = if root.is_empty() { None } else { Some(serialize(&root)) };
        return Ok(HookMutation { changed: mutated, contents, has_remaining_hooks: false });
    }
    root.insert("hooks".into(), Value::Object(hooks));
    let text = serialize(&root);
    Ok(HookMutation { changed: mutated || existing != text, contents: Some(text), has_remaining_hooks: true })
}

/// (events carrying one of Vibe Play's hooks, of those the ones carrying exactly `command`)
fn scan_hooks(text: &str, command: &str) -> Result<(usize, usize), String> {
    let root = load_root(Some(text))?;
    let hooks = hooks_object(&root)?;
    let (mut found, mut current) = (0, 0);
    for (event, _, _) in EVENTS {
        let commands: Vec<&str> = hooks.get(event).and_then(Value::as_array).map(|l| l.iter().filter_map(|g| g.get("hooks")?.as_array()).flatten().filter_map(|h| h.get("command")?.as_str()).collect()).unwrap_or_default();
        if commands.iter().any(|c| is_our_command(c)) {
            found += 1;
        }
        if commands.contains(&command) {
            current += 1;
        }
    }
    Ok((found, current))
}

// ── config.toml: the hooks feature flag ─────────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq)]
pub struct FeatureMutation {
    pub contents: String,
    pub changed: bool,
    /// The flag was not on before and Vibe Play turned it on (so removing the last hook turns it off again).
    pub feature_enabled_by_installer: bool,
}

/// The lines of a config file, and whether they end in CRLF (a Windows editor wrote it): the lines never carry the `\r`.
fn split_lines(contents: &str) -> (Vec<String>, bool) {
    let crlf = contents.contains("\r\n");
    (contents.split('\n').map(|l| if crlf { l.strip_suffix('\r').unwrap_or(l).to_string() } else { l.to_string() }).collect(), crlf)
}

fn join_lines(lines: &[String], crlf: bool) -> String {
    lines.join(if crlf { "\r\n" } else { "\n" })
}

fn section_range(name: &str, lines: &[String]) -> Option<(usize, usize)> {
    let header = format!("[{}]", name);
    let start = lines.iter().position(|l| l.trim() == header)?;
    let end = (start + 1..lines.len()).find(|i| {
        let t = lines[*i].trim();
        t.starts_with('[') && t.ends_with(']')
    });
    Some((start, end.unwrap_or(lines.len())))
}

/// A simple TOML `key = value` line, ignoring a trailing comment.
fn feature_assignment(line: &str) -> Option<(String, String)> {
    let uncommented = line.split('#').next().unwrap_or(line);
    let (key, value) = uncommented.split_once('=')?;
    let key = key.trim();
    (!key.is_empty()).then(|| (key.to_string(), value.trim().to_string()))
}

fn line_index_of_key(key: &str, section: &str, lines: &[String]) -> Option<usize> {
    let (start, end) = section_range(section, lines)?;
    (start + 1..end).find(|i| feature_assignment(&lines[*i]).is_some_and(|(k, _)| k == key))
}

fn remove_feature_line(key: &str, lines: &mut Vec<String>) {
    if let Some(i) = line_index_of_key(key, "features", lines) {
        lines.remove(i);
    }
}

fn feature_value(key: &str, lines: &[String]) -> Option<bool> {
    let i = line_index_of_key(key, "features", lines)?;
    match feature_assignment(&lines[i])?.1.to_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Switches the hooks feature on (under `preferred`) and migrates the other name of the flag.
pub fn enable_hooks_feature(contents: &str, preferred: FeatureKey) -> FeatureMutation {
    let (mut lines, crlf) = split_lines(contents);
    let key = preferred.name();
    let alternate = preferred.alternate().name();
    let done = |lines: &[String], changed: bool, by_installer: bool| FeatureMutation { contents: join_lines(lines, crlf), changed, feature_enabled_by_installer: by_installer };

    if let Some(i) = line_index_of_key(key, "features", &lines) {
        let alternate_was_enabled = feature_value(alternate, &lines) == Some(true);
        if feature_value(key, &lines) == Some(true) {
            remove_feature_line(alternate, &mut lines);
            let updated = join_lines(&lines, crlf);
            return FeatureMutation { changed: updated != contents, contents: updated, feature_enabled_by_installer: false };
        }
        lines[i] = format!("{} = true", key);
        remove_feature_line(alternate, &mut lines);
        return done(&lines, true, !alternate_was_enabled);
    }
    if let Some(i) = line_index_of_key(alternate, "features", &lines) {
        let legacy_was_enabled = feature_value(alternate, &lines) == Some(true);
        lines[i] = format!("{} = true", key);
        return done(&lines, true, !legacy_was_enabled);
    }
    if let Some((start, mut end)) = section_range("features", &lines) {
        // after the last entry, not after the blank lines that separate the table from the next one
        while end > start + 1 && lines.get(end - 1).is_some_and(|l| l.trim().is_empty()) {
            end -= 1;
        }
        lines.insert(end, format!("{} = true", key));
        return done(&lines, true, true);
    }
    if lines.last().is_some_and(|l| !l.is_empty()) {
        lines.push(String::new());
    }
    lines.push("[features]".into());
    lines.push(format!("{} = true", key));
    done(&lines, true, true)
}

/// Removes the hooks flags that the installer enabled earlier (and the `[features]` header when nothing else is left in it).
pub fn disable_hooks_feature_if_managed(contents: &str) -> FeatureMutation {
    let (mut lines, crlf) = split_lines(contents);
    let unchanged = || FeatureMutation { contents: contents.to_string(), changed: false, feature_enabled_by_installer: false };
    let Some(range) = section_range("features", &lines) else { return unchanged() };
    let mut removed = false;
    for key in [FeatureKey::Current.name(), FeatureKey::Legacy.name()] {
        if let Some(i) = line_index_of_key(key, "features", &lines) {
            lines.remove(i);
            removed = true;
        }
    }
    if !removed {
        return unchanged();
    }
    let (start, end) = section_range("features", &lines).unwrap_or(range);
    let remaining = lines[start + 1..end.min(lines.len())].iter().map(|l| l.trim()).filter(|l| !l.is_empty() && !l.starts_with('#')).count();
    if remaining == 0 {
        if let Some(h) = lines.iter().position(|l| l == "[features]") {
            lines.remove(h);
            if h < lines.len() && lines[h].is_empty() {
                lines.remove(h);
            }
        }
    }
    FeatureMutation { contents: join_lines(&lines, crlf), changed: true, feature_enabled_by_installer: false }
}

/// Whether the config enables Codex hooks with the current or the legacy flag.
pub fn is_hooks_feature_enabled(contents: &str) -> bool {
    let (lines, _) = split_lines(contents);
    feature_value(FeatureKey::Current.name(), &lines) == Some(true) || feature_value(FeatureKey::Legacy.name(), &lines) == Some(true)
}

/// `codex features list`: the flag the installed Codex supports.
pub fn feature_key_from_list(output: &str) -> Option<FeatureKey> {
    let names: Vec<&str> = output.lines().filter_map(|l| l.split_whitespace().next()).collect();
    if names.contains(&FeatureKey::Current.name()) {
        Some(FeatureKey::Current)
    } else if names.contains(&FeatureKey::Legacy.name()) {
        Some(FeatureKey::Legacy)
    } else {
        None
    }
}

/// `codex --version` ("codex-cli 0.130.0"): 0.130 and newer know `hooks`.
pub fn feature_key_from_version(output: &str) -> Option<FeatureKey> {
    let token = output.split_whitespace().find(|t| t.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let parts: Vec<u32> = token.split('.').filter_map(|p| p.parse().ok()).collect();
    if parts.len() < 2 {
        return None;
    }
    Some(if parts[0] > 0 || parts[1] >= 130 { FeatureKey::Current } else { FeatureKey::Legacy })
}

/// Asks the installed Codex (the PATH one, a shell-installed or a bundled one) which flag it knows; a current one when nothing answers.
pub fn preferred_feature_key() -> FeatureKey {
    let ask = |args: &[&str]| -> Option<String> {
        for (program, prefix) in codex_candidates() {
            let mut full: Vec<String> = prefix;
            full.extend(args.iter().map(|a| a.to_string()));
            // from the temp folder: `cmd /C codex` looks in the working directory first, which may be any repository
            if let Some(out) = crate::subprocess::output_in(&program, &full, Duration::from_secs(8), &std::env::temp_dir()) {
                return Some(out);
            }
        }
        None
    };
    ask(&["features", "list"]).and_then(|o| feature_key_from_list(&o)).or_else(|| ask(&["--version"]).and_then(|o| feature_key_from_version(&o))).unwrap_or(FeatureKey::Current)
}

/// Codex programs to ask: the one on the PATH (an npm install is a `codex.cmd` shim on Windows, which only a shell runs), and the
/// bundled and package-manager ones on a Mac.
fn codex_candidates() -> Vec<(String, Vec<String>)> {
    #[cfg(windows)]
    {
        vec![("cmd".to_string(), vec!["/C".to_string(), "codex".to_string()])]
    }
    #[cfg(not(windows))]
    {
        let mut c = vec![("/usr/bin/env".to_string(), vec!["codex".to_string()])];
        for path in ["/Applications/Codex.app/Contents/Resources/codex", "/opt/homebrew/bin/codex", "/usr/local/bin/codex"] {
            if Path::new(path).is_file() {
                c.push((path.to_string(), Vec::new()));
            }
        }
        c
    }
}

// ── the installation ─────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    NotConfigured,
    Configured,
    /// Hooks exist but point at another Vibe Play location (the app moved), or the feature flag was switched off.
    Outdated,
    /// A file cannot be read as what it should be: Vibe Play leaves it alone.
    Error(String),
}

struct Manifest {
    hook_command: String,
    enabled_feature: bool,
}

fn load_manifest(dir: &Path) -> Option<Manifest> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(manifest_path(dir)).ok()?).ok()?;
    Some(Manifest { hook_command: v.get("hookCommand")?.as_str()?.to_string(), enabled_feature: v.get("enabledCodexHooksFeature").and_then(Value::as_bool).unwrap_or(false) })
}

pub fn state(dir: &Path, exe: &Path) -> State {
    let hooks = match crate::agent_install::read_text(&hooks_path(dir)) {
        Ok(h) => h,
        Err(e) => return State::Error(e),
    };
    let config = match crate::agent_install::read_text(&config_path(dir)) {
        Ok(c) => c.unwrap_or_default(),
        Err(e) => return State::Error(e),
    };
    // a hook program that cannot be written into a command still tells whether hooks exist; compare by the marker only
    let command = crate::agent_install::command_line(exe, HOOK_ARG).unwrap_or_default();
    let Some(text) = hooks else { return State::NotConfigured };
    match scan_hooks(&text, &command) {
        Err(_) => State::Error(format!("{} is not valid JSON.", hooks_path(dir).display())),
        Ok((0, _)) => State::NotConfigured,
        Ok((found, current)) if found == EVENTS.len() && current == EVENTS.len() && is_hooks_feature_enabled(&config) => {
            let _ = found;
            State::Configured
        }
        Ok(_) => State::Outdated,
    }
}

/// Registers the hooks and switches the feature on. `key` is the flag the installed Codex knows (see [`preferred_feature_key`]).
pub fn install(dir: &Path, exe: &Path, key: FeatureKey) -> Result<(), String> {
    let command = crate::agent_install::command_line(exe, HOOK_ARG)?;
    let config = crate::agent_install::read_text(&config_path(dir))?;
    let hooks = crate::agent_install::read_text(&hooks_path(dir))?;
    // both are worked out before anything is written: a hooks file that is not JSON stops the whole thing
    let hooks_mutation = install_hooks_json(hooks.as_deref(), &command).map_err(|e| format!("{} ({})", e, hooks_path(dir).display()))?;
    let feature = enable_hooks_feature(config.as_deref().unwrap_or(""), key);
    if feature.changed || config.is_none() {
        crate::agent_install::write_bytes(&config_path(dir), feature.contents.as_bytes())?;
    }
    if let Some(text) = &hooks_mutation.contents {
        if hooks_mutation.changed {
            crate::agent_install::write_bytes(&hooks_path(dir), text.as_bytes())?;
        }
    }
    // a flag that an earlier install switched on stays ours when this install finds it on
    let enabled = feature.feature_enabled_by_installer || load_manifest(dir).is_some_and(|m| m.enabled_feature);
    let manifest = json!({ "hookCommand": command, "enabledCodexHooksFeature": enabled, "installedAt": crate::now_ms() });
    let body = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    crate::paths::write_atomic(&manifest_path(dir), &body).map_err(|e| format!("cannot write {}: {}", manifest_path(dir).display(), e))
}

/// Removes Vibe Play's hooks and nothing else; the feature flag goes only when Vibe Play switched it on and no hook is left.
pub fn remove(dir: &Path) -> Result<(), String> {
    let manifest = load_manifest(dir);
    let hooks = crate::agent_install::read_text(&hooks_path(dir))?;
    let mutation = uninstall_hooks_json(hooks.as_deref(), manifest.as_ref().map(|m| m.hook_command.as_str())).map_err(|e| format!("{} ({})", e, hooks_path(dir).display()))?;
    match &mutation.contents {
        Some(text) if mutation.changed => crate::agent_install::write_bytes(&hooks_path(dir), text.as_bytes())?,
        None if hooks.is_some() => {
            // the file held nothing but our hooks
            let _ = crate::agent_install::write_bytes(&hooks_path(dir), b"");
            std::fs::remove_file(hooks_path(dir)).map_err(|e| format!("cannot remove {}: {}", hooks_path(dir).display(), e))?;
        }
        _ => {}
    }
    if manifest.as_ref().is_some_and(|m| m.enabled_feature) && !mutation.has_remaining_hooks {
        if let Some(config) = crate::agent_install::read_text(&config_path(dir))? {
            let feature = disable_hooks_feature_if_managed(&config);
            if feature.changed {
                crate::agent_install::write_bytes(&config_path(dir), feature.contents.as_bytes())?;
            }
        }
    }
    let _ = std::fs::remove_file(manifest_path(dir));
    Ok(())
}

/// The flag a config already has switched on. A repair keeps it as it is: asking the installed Codex (a subprocess) is for the first
/// connect only.
pub fn feature_key_in(config: &str) -> Option<FeatureKey> {
    let (lines, _) = split_lines(config);
    [FeatureKey::Current, FeatureKey::Legacy].into_iter().find(|k| feature_value(k.name(), &lines) == Some(true))
}

/// Connects (`install_hooks`) or disconnects Codex for the app: `exe` is the hook program that Vibe Play ships.
pub fn apply(home: &Path, install_hooks: bool, exe: &Path) -> Result<(), String> {
    let dir = codex_dir(home);
    if !install_hooks {
        return remove(&dir);
    }
    if !exe.is_file() {
        return Err(format!("waitplay-hook was not found at {}", exe.display()));
    }
    let key = match crate::agent_install::read_text(&config_path(&dir))?.as_deref().and_then(feature_key_in) {
        Some(k) => k,
        None => preferred_feature_key(),
    };
    install(&dir, exe, key)
}

/// The `integration` object the settings page shows. `place` is "PC" or "Mac". The watcher follows Codex's session files whether or
/// not the hooks are installed; the hooks add the island's approve and deny.
pub fn integration_json(detected: bool, dir: &Path, exe: &Path, place: &str, watcher_on: bool, watcher_error: Option<&str>) -> Value {
    if !detected {
        return json!({"state": "notConfigured", "detail": format!("Codex was not found on this {}.", place), "canInstall": false, "howTo": ""});
    }
    let hooks = hooks_path(dir).display().to_string();
    let following = match (watcher_on, watcher_error) {
        (_, Some(e)) => format!(" The session watcher stopped: {}", e),
        (true, None) => " Turns are followed from Codex's session files.".to_string(),
        (false, None) => " The session watcher is off, so only the hooks report.".to_string(),
    };
    match state(dir, exe) {
        State::Configured => json!({"state": "configured", "detail": format!("Hooks installed in {}. Approve and deny from the island.{}", hooks, following), "canInstall": true, "howTo": ""}),
        State::NotConfigured => {
            let detail = if watcher_on && watcher_error.is_none() {
                format!("Vibe Play follows Codex's session files. Connect writes hooks into {} so you can also approve and deny from the island.", hooks)
            } else {
                format!("Not connected yet. Connect writes Vibe Play's hooks into {} and follows Codex's session files.", hooks)
            };
            json!({"state": "notConfigured", "detail": detail, "canInstall": true, "howTo": ""})
        }
        State::Outdated => json!({"state": "notConfigured", "detail": "The hooks point to an old Vibe Play location, or Codex's hooks feature is switched off. Connect to update them.", "canInstall": true, "howTo": ""}),
        State::Error(e) => json!({"state": "error", "detail": e, "canInstall": false, "howTo": ""}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // next to the test binary, not in TMPDIR: another test in this process rewrites TMPDIR and deletes that folder
        let base = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let p = base.join(format!("wp-codexinst-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    const CMD: &str = "/tmp/WaitPlay/waitplay-hook codex-hook";
    const EXE: &str = "/tmp/WaitPlay/waitplay-hook";

    fn parse(m: &HookMutation) -> Value {
        serde_json::from_str(m.contents.as_deref().unwrap()).unwrap()
    }

    fn commands(hooks: &Value, event: &str) -> Vec<String> {
        hooks["hooks"][event].as_array().into_iter().flatten().filter_map(|g| g["hooks"].as_array()).flatten().filter_map(|h| h["command"].as_str().map(str::to_string)).collect()
    }

    #[test]
    fn install_keeps_other_hooks_and_registers_four_events() {
        let existing = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"/usr/bin/true","statusMessage":"Other hook"}]}]}}"#;
        let m = install_hooks_json(Some(existing), CMD).unwrap();
        assert!(m.changed && m.has_remaining_hooks);
        let v = parse(&m);
        let stop = commands(&v, "Stop");
        assert!(stop.contains(&"/usr/bin/true".to_string()) && stop.contains(&CMD.to_string()));
        let managed_stop = v["hooks"]["Stop"].as_array().unwrap().iter().flat_map(|g| g["hooks"].as_array().unwrap()).find(|h| h["command"] == CMD).unwrap();
        assert!(managed_stop.get("statusMessage").is_none());
        let start = v["hooks"]["SessionStart"].as_array().unwrap();
        assert!(start.iter().any(|g| g["matcher"] == "startup|resume"));
        let perm = v["hooks"]["PermissionRequest"].as_array().unwrap().iter().flat_map(|g| g["hooks"].as_array().unwrap()).find(|h| h["command"] == CMD).unwrap();
        assert_eq!(perm["timeout"], INTERACTIVE_TIMEOUT);
        assert!(v["hooks"].get("PreToolUse").is_none() && v["hooks"].get("PostToolUse").is_none());
        // installing again is a no-op
        let again = install_hooks_json(m.contents.as_deref(), CMD).unwrap();
        assert!(!again.changed);
        assert_eq!(commands(&parse(&again), "Stop").iter().filter(|c| *c == CMD).count(), 1);
    }

    #[test]
    fn install_replaces_earlier_vibe_play_commands_wherever_the_app_was() {
        let existing = r#"{"hooks":{
            "PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"\"C:/old/waitplay-hook.exe\" codex-hook"},{"type":"command","command":"/usr/bin/printf"}]}],
            "Stop":[{"hooks":[{"type":"command","command":"\"C:/old/waitplay-hook.exe\" codex-hook"},{"type":"command","command":"/usr/bin/true"}]}]}}"#;
        let m = install_hooks_json(Some(existing), CMD).unwrap();
        let v = parse(&m);
        assert_eq!(commands(&v, "PreToolUse"), ["/usr/bin/printf"]);
        assert_eq!(commands(&v, "PermissionRequest"), [CMD]);
        assert!(v["hooks"].get("PostToolUse").is_none());
        let stop = commands(&v, "Stop");
        assert!(stop.contains(&"/usr/bin/true".to_string()) && stop.contains(&CMD.to_string()) && !stop.iter().any(|c| c.contains("C:/old")));
    }

    #[test]
    fn a_hooks_file_that_is_not_json_is_never_overwritten() {
        assert_eq!(install_hooks_json(Some("{ not json"), CMD).unwrap_err(), INVALID_HOOKS);
        assert_eq!(install_hooks_json(Some("[1]"), CMD).unwrap_err(), INVALID_HOOKS);
        assert!(install_hooks_json(Some(r#"{"hooks":[]}"#), CMD).is_err());
        assert!(uninstall_hooks_json(Some("{ nope"), None).is_err());
        // empty is as good as missing
        assert!(install_hooks_json(Some("  \n"), CMD).unwrap().changed);
        assert!(!install_hooks_json(None, CMD).unwrap().contents.unwrap().is_empty());
    }

    #[test]
    fn uninstall_removes_only_the_managed_hooks() {
        let existing = r#"{"hooks":{"Stop":[{"hooks":[
            {"type":"command","command":"/tmp/WaitPlay/waitplay-hook codex-hook","statusMessage":"Managed by Vibe Play"},
            {"type":"command","command":"/usr/bin/true","statusMessage":"Other hook"}]}]}}"#;
        let m = uninstall_hooks_json(Some(existing), Some(CMD)).unwrap();
        assert!(m.changed && m.has_remaining_hooks);
        assert_eq!(commands(&parse(&m), "Stop"), ["/usr/bin/true"]);
        // a file with nothing but our hooks goes away with them; an unrelated key keeps it
        let only_ours = install_hooks_json(None, CMD).unwrap().contents.unwrap();
        let gone = uninstall_hooks_json(Some(&only_ours), Some(CMD)).unwrap();
        assert!(gone.changed && !gone.has_remaining_hooks && gone.contents.is_none());
        let with_key = r#"{"other":1,"hooks":{"Stop":[{"hooks":[{"type":"command","command":"/tmp/x/waitplay-hook codex-hook"}]}]}}"#;
        let kept = uninstall_hooks_json(Some(with_key), None).unwrap();
        assert!(kept.changed && !kept.has_remaining_hooks);
        assert_eq!(parse(&kept)["other"], 1);
        assert!(parse(&kept).get("hooks").is_none());
        assert_eq!(uninstall_hooks_json(None, None).unwrap(), HookMutation { contents: None, changed: false, has_remaining_hooks: false });
    }

    #[test]
    fn the_feature_flag_is_enabled_and_removed() {
        let initial = "personality = \"pragmatic\"\n\n[projects.\"/tmp\"]\ntrust_level = \"trusted\"";
        let enabled = enable_hooks_feature(initial, FeatureKey::Current);
        assert!(enabled.changed && enabled.feature_enabled_by_installer);
        assert!(enabled.contents.contains("[features]") && enabled.contents.contains("hooks = true") && !enabled.contents.contains("codex_hooks = true"));
        let removed = disable_hooks_feature_if_managed(&enabled.contents);
        assert!(removed.changed);
        assert!(!removed.contents.contains("hooks = true") && !removed.contents.contains("[features]"));
        assert!(removed.contents.contains("trust_level"));
    }

    #[test]
    fn the_legacy_flag_is_migrated_and_can_be_preferred() {
        let migrated = enable_hooks_feature("[features]\ncodex_hooks = true", FeatureKey::Current);
        assert!(migrated.changed && !migrated.feature_enabled_by_installer);
        assert!(migrated.contents.contains("hooks = true") && !migrated.contents.contains("codex_hooks = true"));

        let legacy = enable_hooks_feature("model = \"gpt-5-codex\"", FeatureKey::Legacy);
        assert!(legacy.changed && legacy.feature_enabled_by_installer);
        let lines: Vec<&str> = legacy.contents.split('\n').collect();
        assert!(lines.contains(&"[features]") && lines.contains(&"codex_hooks = true") && !lines.contains(&"hooks = true"));

        let mixed = enable_hooks_feature("[features]\nhooks = true\ncodex_hooks = true", FeatureKey::Current);
        assert!(mixed.changed && !mixed.feature_enabled_by_installer);
        assert!(mixed.contents.contains("hooks = true") && !mixed.contents.contains("codex_hooks = true"));
        // a flag the user switched off is switched on (their choice, so the installer owns it)
        let off = enable_hooks_feature("[features]\nhooks = false # no", FeatureKey::Current);
        assert!(off.changed && off.feature_enabled_by_installer && off.contents.contains("hooks = true"));
        // already on: nothing to do
        let on = enable_hooks_feature("[features]\nhooks = true\n", FeatureKey::Current);
        assert!(!on.changed && !on.feature_enabled_by_installer);
        // an existing [features] table gets the flag inside it
        let inside = enable_hooks_feature("[features]\nshell_tool = true\n\n[projects.x]\na = 1", FeatureKey::Current);
        assert!(inside.contents.starts_with("[features]\nshell_tool = true\nhooks = true\n"), "{}", inside.contents);
    }

    #[test]
    fn the_flag_is_recognized_with_comments_and_either_name() {
        assert!(is_hooks_feature_enabled("[features]\nhooks = true"));
        assert!(is_hooks_feature_enabled("[features]\nhooks=true # enabled by user"));
        assert!(is_hooks_feature_enabled("[features]\ncodex_hooks = true"));
        assert!(is_hooks_feature_enabled("[features]\ncodex_hooks=true # legacy enabled by user"));
        assert!(!is_hooks_feature_enabled("[features]\nhooks=false # disabled by user"));
        assert!(!is_hooks_feature_enabled("hooks = true"), "outside [features] it means nothing");
    }

    #[test]
    fn windows_config_files_keep_their_line_endings() {
        let crlf = "model = \"x\"\r\n\r\n[features]\r\nshell_tool = true\r\n";
        let enabled = enable_hooks_feature(crlf, FeatureKey::Current);
        assert!(enabled.changed);
        assert!(!enabled.contents.replace("\r\n", "").contains('\n'), "no bare LF: {:?}", enabled.contents);
        assert!(enabled.contents.contains("[features]\r\nshell_tool = true\r\nhooks = true\r\n"));
        assert!(is_hooks_feature_enabled(&enabled.contents));
        let removed = disable_hooks_feature_if_managed(&enabled.contents);
        assert_eq!(removed.contents, "model = \"x\"\r\n\r\n[features]\r\nshell_tool = true\r\n");
    }

    #[test]
    fn the_flag_name_comes_from_the_feature_list_or_the_version() {
        let current = "plugin_hooks  under development  false\nhooks         stable             true";
        let legacy = "codex_hooks   stable             true\nshell_tool    stable             true";
        assert_eq!(feature_key_from_list(current), Some(FeatureKey::Current));
        assert_eq!(feature_key_from_list(legacy), Some(FeatureKey::Legacy));
        assert_eq!(feature_key_from_list("shell_tool stable true"), None);
        assert_eq!(feature_key_from_version("codex-cli 0.130.0"), Some(FeatureKey::Current));
        assert_eq!(feature_key_from_version("codex-cli 0.129.0"), Some(FeatureKey::Legacy));
        assert_eq!(feature_key_from_version("codex-cli 1.0.0"), Some(FeatureKey::Current));
        assert_eq!(feature_key_from_version("not a version"), None);
    }

    #[test]
    fn connect_and_disconnect_round_trip_without_touching_the_rest() {
        let dir = scratch("roundtrip");
        std::fs::write(config_path(&dir), "model = \"gpt-5-codex\"\n").unwrap();
        std::fs::write(hooks_path(&dir), r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"/usr/bin/true"}]}]}}"#).unwrap();
        let exe = dir.join("waitplay-hook");
        assert_eq!(state(&dir, &exe), State::NotConfigured);

        install(&dir, &exe, FeatureKey::Current).unwrap();
        install(&dir, &exe, FeatureKey::Current).unwrap();
        assert_eq!(state(&dir, &exe), State::Configured);
        let config = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(config.contains("model = \"gpt-5-codex\"") && is_hooks_feature_enabled(&config));
        assert!(dir.join("config.toml.waitplay-backup").exists() && dir.join("hooks.json.waitplay-backup").exists());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(hooks_path(&dir)).unwrap()).unwrap();
        assert!(commands(&v, "Stop").contains(&"/usr/bin/true".to_string()));
        assert_eq!(commands(&v, "Stop").iter().filter(|c| c.ends_with("codex-hook")).count(), 1);
        let manifest = load_manifest(&dir).unwrap();
        assert!(manifest.enabled_feature && manifest.hook_command.ends_with("codex-hook"));
        // the integration card
        let card = integration_json(true, &dir, &exe, "PC", true, None);
        assert_eq!((card["state"].as_str(), card["canInstall"].as_bool()), (Some("configured"), Some(true)));
        // the app moved: the hooks are outdated until connected again
        assert_eq!(state(&dir, &dir.join("elsewhere").join("waitplay-hook")), State::Outdated);

        remove(&dir).unwrap();
        assert_eq!(state(&dir, &exe), State::NotConfigured);
        assert!(!manifest_path(&dir).exists());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(hooks_path(&dir)).unwrap()).unwrap();
        assert_eq!(commands(&v, "Stop"), ["/usr/bin/true"]);
        // the other hook still stands, so the flag it may need stays on
        assert!(is_hooks_feature_enabled(&std::fs::read_to_string(config_path(&dir)).unwrap()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disconnecting_the_last_hook_switches_off_the_flag_the_install_switched_on() {
        let dir = scratch("lastflag");
        let exe = dir.join("waitplay-hook");
        install(&dir, &exe, FeatureKey::Legacy).unwrap();
        assert!(is_hooks_feature_enabled(&std::fs::read_to_string(config_path(&dir)).unwrap()));
        remove(&dir).unwrap();
        assert!(!hooks_path(&dir).exists(), "a file with nothing else in it goes");
        assert!(!is_hooks_feature_enabled(&std::fs::read_to_string(config_path(&dir)).unwrap()));
        // a flag the user already had stays
        let dir2 = scratch("keepflag");
        std::fs::write(config_path(&dir2), "[features]\nhooks = true\n").unwrap();
        install(&dir2, &dir2.join("waitplay-hook"), FeatureKey::Current).unwrap();
        remove(&dir2).unwrap();
        assert!(is_hooks_feature_enabled(&std::fs::read_to_string(config_path(&dir2)).unwrap()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn a_broken_hooks_file_stops_the_install_and_is_reported() {
        let dir = scratch("broken");
        std::fs::write(hooks_path(&dir), "{ not json").unwrap();
        std::fs::write(config_path(&dir), "model = \"x\"\n").unwrap();
        let exe = dir.join("waitplay-hook");
        assert!(install(&dir, &exe, FeatureKey::Current).unwrap_err().contains("not valid JSON"));
        assert_eq!(std::fs::read_to_string(hooks_path(&dir)).unwrap(), "{ not json");
        assert_eq!(std::fs::read_to_string(config_path(&dir)).unwrap(), "model = \"x\"\n", "nothing was written");
        assert!(matches!(state(&dir, &exe), State::Error(_)));
        assert_eq!(integration_json(true, &dir, &exe, "PC", true, None)["state"], "error");
        assert!(remove(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = EXE;
    }

    #[test]
    fn the_card_says_what_is_missing() {
        let dir = scratch("card");
        let exe = dir.join("waitplay-hook");
        let missing = integration_json(false, &dir, &exe, "Mac", true, None);
        assert_eq!((missing["state"].as_str(), missing["canInstall"].as_bool()), (Some("notConfigured"), Some(false)));
        assert!(missing["detail"].as_str().unwrap().contains("not found on this Mac"));
        let watching = integration_json(true, &dir, &exe, "PC", true, None);
        assert!(watching["detail"].as_str().unwrap().contains("follows Codex's session files"));
        assert_eq!(watching["canInstall"], true);
        install(&dir, &exe, FeatureKey::Current).unwrap();
        let off = integration_json(true, &dir, &exe, "PC", false, None);
        assert!(off["detail"].as_str().unwrap().contains("watcher is off"));
        let failed = integration_json(true, &dir, &exe, "PC", true, Some("boom"));
        assert!(failed["detail"].as_str().unwrap().contains("boom"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_home_is_honoured() {
        let home = Path::new("/home/u");
        assert_eq!(crate::paths::codex_home_in(home, None), home.join(".codex"));
        assert_eq!(crate::paths::codex_home_in(home, Some(std::ffi::OsStr::new("/data/codex"))), PathBuf::from("/data/codex"));
        assert_eq!(crate::paths::codex_home_in(home, Some(std::ffi::OsStr::new("~/cx"))), home.join("cx"));
        assert_eq!(crate::paths::codex_home_in(home, Some(std::ffi::OsStr::new(""))), home.join(".codex"));
    }

    #[test]
    fn the_app_connects_and_disconnects_codex_and_a_repair_keeps_the_flag_name() {
        if std::env::var_os("CODEX_HOME").is_some() {
            return; // the real Codex folder would be used: never touch it from a test
        }
        let home = scratch("apply");
        let dir = codex_dir(&home);
        std::fs::create_dir_all(&dir).unwrap();
        // an older Codex: its own flag name is already on, so no `codex` program is asked and the name stays
        std::fs::write(config_path(&dir), "[features]\ncodex_hooks = true\n").unwrap();
        let exe = home.join("waitplay-hook");
        assert!(apply(&home, true, &exe).unwrap_err().contains("was not found"), "no hook program, nothing written");
        assert_eq!(state(&dir, &exe), State::NotConfigured);
        std::fs::write(&exe, b"x").unwrap();
        apply(&home, true, &exe).unwrap();
        assert_eq!(state(&dir, &exe), State::Configured);
        assert!(std::fs::read_to_string(config_path(&dir)).unwrap().contains("codex_hooks = true"));
        // moved app: outdated, then repaired by connecting again
        let moved = home.join("moved-waitplay-hook");
        std::fs::write(&moved, b"x").unwrap();
        assert_eq!(state(&dir, &moved), State::Outdated);
        apply(&home, true, &moved).unwrap();
        assert_eq!(state(&dir, &moved), State::Configured);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(hooks_path(&dir)).unwrap()).unwrap();
        for event in ["SessionStart", "UserPromptSubmit", "PermissionRequest", "Stop"] {
            assert_eq!(commands(&v, event).len(), 1, "{} has one Vibe Play hook after the repair", event);
        }
        // the flag was the user's: disconnecting leaves it
        apply(&home, false, &moved).unwrap();
        assert_eq!(state(&dir, &moved), State::NotConfigured);
        assert!(is_hooks_feature_enabled(&std::fs::read_to_string(config_path(&dir)).unwrap()));
        let _ = std::fs::remove_dir_all(&home);
    }
}
