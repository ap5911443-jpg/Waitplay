//! Connecting the agents whose hooks Vibe Play writes into the agent's own configuration (shared by the Windows and the macOS app).
//!
//! | agent       | where                                                | what                                            |
//! |-------------|------------------------------------------------------|-------------------------------------------------|
//! | gemini      | `~/.gemini/settings.json`                            | `hooks` object (event -> groups)                |
//! | qwen        | `~/.qwen/settings.json`                              | `hooks` object, incl. PermissionRequest         |
//! | codebuddy   | `~/.codebuddy/settings.json`                         | `hooks` object                                  |
//! | factory     | `~/.factory/settings.json` and/or `hooks.json`       | `hooks` object / event map                      |
//! | zcode       | `~/.zcode/cli/config.json`                           | `hooks.events` plus `hooks.enabled = true`      |
//! | grok        | `~/.grok/hooks/waitplay.json`                        | `hooks` object in a file of its own             |
//! | kimi        | `~/.kimi/config.toml`, `~/.kimi-code/config.toml`    | `[[hooks]]` tables behind a marker comment      |
//! | hermes      | `~/.hermes/config.yaml`                              | entries under the top-level `hooks:` mapping    |
//! | pi          | `~/.pi/agent/extensions/waitplay.ts`                 | a small extension that runs the hook program    |
//!
//! Every installer is idempotent, keeps everything the user wrote, remembers its own entries by the hook program's name and the
//! agent argument (so an app that moved is recognised and updated), and never overwrites a file it cannot read: the first rewrite of
//! a file also leaves a `.waitplay-backup` copy next to it.

use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    NotConfigured,
    Configured,
    /// Entries exist but point at another Vibe Play location (the app moved): installing again fixes it.
    Outdated,
    /// A file cannot be read as what it should be: Vibe Play leaves it alone.
    Error(String),
}

/// One hook registration: event name, optional matcher, optional timeout in seconds.
#[derive(Clone, Copy)]
struct Ev {
    name: &'static str,
    matcher: Option<&'static str>,
    timeout: Option<u32>,
}

const fn ev(name: &'static str) -> Ev {
    Ev { name, matcher: None, timeout: None }
}

const fn ev_all(name: &'static str) -> Ev {
    Ev { name, matcher: Some("*"), timeout: None }
}

const fn ev_timeout(name: &'static str, timeout: u32) -> Ev {
    Ev { name, matcher: None, timeout: Some(timeout) }
}

const GEMINI: [Ev; 7] = [ev_all("SessionStart"), ev_all("SessionEnd"), ev_all("BeforeAgent"), ev_all("AfterAgent"), ev_all("BeforeTool"), ev_all("AfterTool"), ev_all("Notification")];

// Qwen Code reads matchers as regular expressions, so none are written (no matcher = every tool). The permission hook waits up to
// 55 s for the island's answer; the agent is told to allow it 70 s.
const QWEN: [Ev; 9] = [
    ev("SessionStart"),
    ev("SessionEnd"),
    ev("UserPromptSubmit"),
    ev("PreToolUse"),
    ev("PostToolUse"),
    ev("Stop"),
    ev("StopFailure"),
    ev("Notification"),
    ev_timeout("PermissionRequest", 70),
];

const CODEBUDDY: [Ev; 8] = [ev("SessionStart"), ev("SessionEnd"), ev("UserPromptSubmit"), ev_all("PreToolUse"), ev_all("PostToolUse"), ev("Stop"), ev("StopFailure"), ev_all("Notification")];

// Droid has no StopFailure and rejects unknown event names with a warning, so only its own events are written.
const FACTORY: [Ev; 7] = [ev_all("PreToolUse"), ev_all("PostToolUse"), ev("UserPromptSubmit"), ev_all("Notification"), ev("Stop"), ev("SessionStart"), ev("SessionEnd")];

const ZCODE: [Ev; 5] = [ev("SessionStart"), ev("UserPromptSubmit"), ev("PreToolUse"), ev("PostToolUse"), ev("Stop")];

const GROK: [Ev; 12] = [
    ev_timeout("SessionStart", 45),
    ev_timeout("SessionEnd", 45),
    ev_timeout("UserPromptSubmit", 45),
    ev_timeout("Stop", 45),
    ev_timeout("StopFailure", 45),
    ev_timeout("StopCancelled", 45),
    Ev { name: "Notification", matcher: Some("*"), timeout: Some(45) },
    Ev { name: "PreToolUse", matcher: Some("*"), timeout: Some(45) },
    Ev { name: "PostToolUse", matcher: Some("*"), timeout: Some(45) },
    Ev { name: "PostToolUseFailure", matcher: Some("*"), timeout: Some(45) },
    ev_timeout("SubagentStart", 45),
    ev_timeout("SubagentStop", 45),
];

// Kimi refuses to load a config that names an event it does not know, so only events every Kimi version has are written.
const KIMI: [Ev; 6] = [ev_timeout("SessionStart", 45), ev_timeout("UserPromptSubmit", 45), ev_timeout("Stop", 45), ev_timeout("Notification", 45), ev_timeout("PreToolUse", 45), ev_timeout("PostToolUse", 45)];

const HERMES: [&str; 7] = ["on_session_start", "on_session_end", "post_llm_call", "subagent_stop", "pre_tool_call", "pre_approval_request", "pre_api_request"];

/// Agents this module connects.
pub const IDS: [&str; 9] = ["gemini", "qwen", "kimi", "grok", "hermes", "factory", "codebuddy", "zcode", "pi"];

pub fn handles(id: &str) -> bool {
    IDS.contains(&id)
}

/// Extra words for the settings page once the agent is connected.
pub fn note(id: &str) -> &'static str {
    match id {
        "qwen" => " Approve and deny from the island.",
        "hermes" => " Hermes asks you once to approve the new hooks.",
        "codebuddy" => " CodeBuddy may ask you to review the new hooks in its /hooks panel.",
        "pi" => " Restart Pi to load it.",
        _ => " Restart the agent if it is already running.",
    }
}

// ── hook command lines ───────────────────────────────────────────────────────────────────────────────────────────────────

fn safe_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '.' | '-' | ':' | '+')
}

/// A path as one word for cmd.exe, PowerShell and bash alike: forward slashes, and quotes only when the path needs them
/// (a leading quoted word is not a command in PowerShell).
fn quote_windows(p: &Path) -> Result<String, String> {
    let text = p.to_string_lossy().replace('\\', "/");
    if let Some(c) = text.chars().find(|c| matches!(c, '"' | '$' | '`' | '%' | '!' | '^' | '&' | '\n' | '\r')) {
        return Err(format!("{} contains the character {} that hook commands cannot quote; move Vibe Play to another folder", text, c.escape_default()));
    }
    Ok(if text.chars().all(safe_char) { text } else { format!("\"{}\"", text) })
}

fn quote_posix(p: &Path) -> Result<String, String> {
    let text = p.to_string_lossy();
    if text.contains(['\n', '\r']) {
        return Err(format!("{} contains a line break that hook commands cannot quote", text));
    }
    Ok(format!("'{}'", text.replace('\'', "'\\''")))
}

/// `<hook program> <agent>`.
pub(crate) fn command_line(exe: &Path, agent: &str) -> Result<String, String> {
    let program = if cfg!(windows) { quote_windows(exe)? } else { quote_posix(exe)? };
    Ok(format!("{} {}", program, agent))
}

/// Hermes splits the command with Python's `shlex` and no shell: double quotes, forward slashes and nothing that `shlex` reads
/// specially inside them.
fn shlex_command(exe: &Path, agent: &str) -> Result<String, String> {
    let text = exe.to_string_lossy().replace('\\', "/");
    if text.contains(['"', '\\', '\n', '\r']) {
        return Err(format!("{} contains a character that Hermes cannot read in a hook command; move Vibe Play to another folder", text));
    }
    Ok(format!("\"{}\" {}", text, agent))
}

/// A command Vibe Play wrote for this agent, wherever the hook program lived.
fn is_ours(command: &str, agent: &str) -> bool {
    let c = command.trim();
    c.contains("waitplay-hook") && c.ends_with(&format!(" {}", agent))
}

// ── files ────────────────────────────────────────────────────────────────────────────────────────────────────────────────

fn read_json(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(json!({})),
        Ok(text) => serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{} is not valid JSON ({})", path.display(), e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("cannot read {}: {}", path.display(), e)),
    }
}

pub(crate) fn read_text(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| format!("{} is not UTF-8 text", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {}", path.display(), e)),
    }
}

fn backup_once(path: &Path) -> Result<(), String> {
    if path.exists() {
        let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
        name.push(".waitplay-backup");
        let backup = path.with_file_name(name);
        if !backup.exists() {
            // never touch the user's file without a copy of it
            std::fs::copy(path, &backup).map_err(|e| format!("cannot back up {} to {}: {}", path.display(), backup.display(), e))?;
        }
    }
    Ok(())
}

pub(crate) fn write_bytes(path: &Path, body: &[u8]) -> Result<(), String> {
    backup_once(path)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    }
    waitplay_core::paths::write_atomic(path, body).map_err(|e| format!("cannot write {}: {}", path.display(), e))
}

fn write_json(path: &Path, root: &Value) -> Result<(), String> {
    write_bytes(path, &serde_json::to_vec_pretty(root).map_err(|e| e.to_string())?)
}

// ── JSON event maps (event -> [matcher group]) ─────────────────────────────────────────────────────────────────────────────

fn commands_in(group: &Value) -> Vec<&str> {
    group.get("hooks").and_then(Value::as_array).map(|h| h.iter().filter_map(|c| c.get("command").and_then(Value::as_str)).collect()).unwrap_or_default()
}

fn strip_ours(list: &mut Vec<Value>, agent: &str) -> bool {
    let before: usize = list.iter().map(|g| commands_in(g).len()).sum();
    for g in list.iter_mut() {
        if let Some(h) = g.get_mut("hooks").and_then(Value::as_array_mut) {
            h.retain(|c| !c.get("command").and_then(Value::as_str).map_or(false, |c| is_ours(c, agent)));
        }
    }
    list.retain(|g| g.get("hooks").and_then(Value::as_array).map_or(true, |h| !h.is_empty()));
    before != list.iter().map(|g| commands_in(g).len()).sum::<usize>()
}

fn group(spec: &Ev, command: &str, named: bool) -> Value {
    let mut hook = json!({ "type": "command", "command": command });
    if let Some(t) = spec.timeout {
        hook["timeout"] = json!(t);
    }
    if named {
        hook["name"] = json!("Vibe Play");
    }
    let mut g = Map::new();
    if let Some(m) = spec.matcher {
        g.insert("matcher".into(), json!(m));
    }
    g.insert("hooks".into(), json!([hook]));
    Value::Object(g)
}

/// Puts one entry of ours behind every event in `specs` and removes our entries elsewhere (an event an older version registered).
fn install_events(map: &mut Map<String, Value>, specs: &[Ev], agent: &str, command: &str, named: bool) -> Result<(), String> {
    remove_events(map, agent)?;
    for spec in specs {
        let list = map.entry(spec.name).or_insert_with(|| Value::Array(Vec::new()));
        let list = list.as_array_mut().ok_or_else(|| format!("\"{}\" in the hooks is not a list", spec.name))?;
        list.push(group(spec, command, named));
    }
    Ok(())
}

/// Removes our entries from every event and drops the events that end up empty because of it.
fn remove_events(map: &mut Map<String, Value>, agent: &str) -> Result<(), String> {
    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        let Some(list) = map.get_mut(&key).and_then(Value::as_array_mut) else { continue };
        if strip_ours(list, agent) && list.is_empty() {
            map.remove(&key);
        }
    }
    Ok(())
}

/// (events of `specs` carrying one of our entries, of those the ones carrying exactly `command`)
fn scan_events(map: &Map<String, Value>, specs: &[Ev], agent: &str, command: &str) -> (usize, usize) {
    let (mut found, mut current) = (0, 0);
    for spec in specs {
        let cmds: Vec<&str> = map.get(spec.name).and_then(Value::as_array).map(|l| l.iter().flat_map(commands_in).collect()).unwrap_or_default();
        if cmds.iter().any(|c| is_ours(c, agent)) {
            found += 1;
        }
        if cmds.contains(&command) {
            current += 1;
        }
    }
    (found, current)
}

fn any_ours(map: &Map<String, Value>, agent: &str) -> bool {
    map.values().filter_map(Value::as_array).any(|l| l.iter().flat_map(commands_in).any(|c| is_ours(c, agent)))
}

fn verdict(found: usize, current: usize, total: usize) -> State {
    match (found, current) {
        (0, _) => State::NotConfigured,
        (_, c) if c == total => State::Configured,
        _ => State::Outdated,
    }
}

/// `root["hooks"]` as the event map, created when missing.
fn hooks_map<'a>(root: &'a mut Value, path: &Path) -> Result<&'a mut Map<String, Value>, String> {
    let obj = root.as_object_mut().ok_or_else(|| format!("{} is not a JSON object", path.display()))?;
    obj.entry("hooks").or_insert_with(|| Value::Object(Map::new())).as_object_mut().ok_or_else(|| format!("\"hooks\" in {} is not an object", path.display()))
}

fn prune_hooks(root: &mut Value) {
    if let Some(o) = root.as_object_mut() {
        if o.get("hooks").and_then(Value::as_object).map_or(false, Map::is_empty) {
            o.remove("hooks");
        }
    }
}

// ── settings.json style (Gemini CLI, Qwen Code, CodeBuddy) ──────────────────────────────────────────────────────────────────

fn settings_install(path: &Path, specs: &[Ev], agent: &str, command: &str, named: bool) -> Result<(), String> {
    let mut root = read_json(path)?;
    let map = hooks_map(&mut root, path)?;
    install_events(map, specs, agent, command, named)?;
    write_json(path, &root)
}

fn settings_remove(path: &Path, agent: &str) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let mut root = read_json(path)?;
    let Some(map) = root.get_mut("hooks").and_then(Value::as_object_mut) else { return Ok(()) };
    if !any_ours(map, agent) {
        return Ok(());
    }
    remove_events(map, agent)?;
    prune_hooks(&mut root);
    write_json(path, &root)
}

fn settings_state(path: &Path, specs: &[Ev], agent: &str, command: &str) -> State {
    let root = match read_json(path) {
        Ok(v) => v,
        Err(e) => return State::Error(e),
    };
    let Some(map) = root.get("hooks").and_then(Value::as_object) else { return State::NotConfigured };
    let (found, current) = scan_events(map, specs, agent, command);
    if found == 0 && any_ours(map, agent) {
        return State::Outdated;
    }
    verdict(found, current, specs.len())
}

// ── Grok Build: a file of our own in ~/.grok/hooks ──────────────────────────────────────────────────────────────────────────

fn grok_remove(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let mut root = read_json(path)?;
    let Some(map) = root.get_mut("hooks").and_then(Value::as_object_mut) else { return Ok(()) };
    if !any_ours(map, "grok") {
        return Ok(());
    }
    remove_events(map, "grok")?;
    prune_hooks(&mut root);
    if root.as_object().map_or(false, Map::is_empty) {
        // nothing but our entries was in the file
        return std::fs::remove_file(path).map_err(|e| format!("cannot remove {}: {}", path.display(), e));
    }
    write_json(path, &root)
}

// ── Factory: hooks.json and settings.json, hooks.json wins per event ───────────────────────────────────────────────────────

fn factory_files(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("hooks.json"), dir.join("settings.json"))
}

/// Where an event of ours has to live so the agent reads it: an event that `hooks.json` defines replaces the one in `settings.json`.
fn factory_in_hooks_json(hooks_json: &Value, event: &str) -> bool {
    hooks_json.as_object().map_or(false, |o| o.get(event).and_then(Value::as_array).is_some())
}

fn factory_install(dir: &Path, command: &str) -> Result<(), String> {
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

fn factory_remove(dir: &Path) -> Result<(), String> {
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

fn factory_state(dir: &Path, command: &str) -> State {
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

// ── ZCode: hooks.events and hooks.enabled in cli/config.json ───────────────────────────────────────────────────────────────

fn zcode_events<'a>(root: &'a mut Value, path: &Path) -> Result<&'a mut Map<String, Value>, String> {
    let hooks = hooks_map(root, path)?;
    hooks.entry("events").or_insert_with(|| Value::Object(Map::new())).as_object_mut().ok_or_else(|| format!("\"hooks.events\" in {} is not an object", path.display()))
}

fn zcode_install(path: &Path, command: &str) -> Result<(), String> {
    let mut root = read_json(path)?;
    install_events(zcode_events(&mut root, path)?, &ZCODE, "zcode", command, false)?;
    // configuration hooks are off until this says otherwise
    hooks_map(&mut root, path)?.insert("enabled".into(), Value::Bool(true));
    write_json(path, &root)
}

fn zcode_remove(path: &Path) -> Result<(), String> {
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

fn zcode_state(path: &Path, command: &str) -> State {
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

const KIMI_MARK: &str = "# vibe-play: managed hook, do not edit";

fn toml_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn toml_unstring(raw: &str) -> String {
    let raw = raw.trim();
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        raw[1..raw.len() - 1].replace("\\\"", "\"").replace("\\\\", "\\")
    } else if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        raw[1..raw.len() - 1].to_string()
    } else {
        raw.to_string()
    }
}

fn kimi_block(spec: &Ev, command: &str) -> Vec<String> {
    let mut lines = vec![KIMI_MARK.to_string(), "[[hooks]]".to_string(), format!("event = {}", toml_string(spec.name))];
    if let Some(m) = spec.matcher {
        lines.push(format!("matcher = {}", toml_string(m)));
    }
    lines.push(format!("command = {}", toml_string(command)));
    lines.push(format!("timeout = {}", spec.timeout.unwrap_or(45)));
    lines.push(String::new());
    lines
}

fn is_table_header(line: &str) -> bool {
    line.trim().starts_with('[')
}

/// The file's lines without the blocks Vibe Play wrote (a marker comment, then a `[[hooks]]` table up to the next table). The blank
/// lines that separated a block from its neighbours go with it.
fn kimi_strip(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim() == KIMI_MARK {
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim().is_empty() {
                j += 1;
            }
            if j < lines.len() && lines[j].trim() == "[[hooks]]" {
                j += 1;
                while j < lines.len() && !is_table_header(&lines[j]) && lines[j].trim() != KIMI_MARK {
                    j += 1;
                }
                let mut separated = false;
                while out.last().map_or(false, |l| l.trim().is_empty()) {
                    out.pop();
                    separated = true;
                }
                // keep one blank line between what stays before and after the removed block
                if separated && !out.is_empty() && j < lines.len() && lines[j].trim() != KIMI_MARK {
                    out.push(String::new());
                }
                i = j;
                continue;
            }
        }
        out.push(lines[i].clone());
        i += 1;
    }
    out
}

/// Removes a top-level `hooks = []` placeholder (it would clash with `[[hooks]]`) and refuses a `hooks` key that carries entries.
fn kimi_clear_placeholder(lines: Vec<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut in_table = false;
    let mut multiline: Option<&str> = None;
    for line in lines {
        if let Some(q) = multiline {
            if line.matches(q).count() % 2 == 1 {
                multiline = None;
            }
            out.push(line);
            continue;
        }
        let t = line.trim();
        if !in_table {
            if is_table_header(t) {
                in_table = true;
            } else if let Some(rest) = t.strip_prefix("hooks") {
                if let Some(value) = rest.trim_start().strip_prefix('=') {
                    let value = value.split('#').next().unwrap_or("").trim();
                    if value.replace(char::is_whitespace, "") == "[]" {
                        continue;
                    }
                    return Err("config.toml already sets `hooks` as a value; Vibe Play cannot add [[hooks]] next to it".to_string());
                }
            }
        }
        for q in ["\"\"\"", "'''"] {
            if line.matches(q).count() % 2 == 1 {
                multiline = Some(q);
            }
        }
        out.push(line);
    }
    Ok(out)
}

struct Text {
    lines: Vec<String>,
    crlf: bool,
    trailing_nl: bool,
}

/// A file as lines, remembering its line ending and whether it ended with one, so that writing it back changes nothing else.
fn split_text(text: &str) -> Text {
    let crlf = text.contains("\r\n");
    let trailing_nl = text.ends_with('\n');
    let lines = if text.is_empty() {
        Vec::new()
    } else {
        let body = text.strip_suffix('\n').unwrap_or(text);
        body.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l).to_string()).collect()
    };
    Text { lines, crlf, trailing_nl }
}

fn join_text(lines: &[String], crlf: bool, trailing_nl: bool) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let sep = if crlf { "\r\n" } else { "\n" };
    let mut s = lines.join(sep);
    if trailing_nl {
        s.push_str(sep);
    }
    s
}

fn kimi_install_text(existing: &str, command: &str) -> Result<String, String> {
    let t = split_text(existing);
    let mut lines = kimi_clear_placeholder(kimi_strip(&t.lines))?;
    while lines.last().map_or(false, |l| l.trim().is_empty()) {
        lines.pop();
    }
    for spec in KIMI {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.extend(kimi_block(&spec, command));
    }
    Ok(join_text(&lines, t.crlf, true))
}

/// The config without our blocks; `None` when there were none.
fn kimi_remove_text(existing: &str) -> Option<String> {
    let t = split_text(existing);
    let stripped = kimi_strip(&t.lines);
    if stripped == t.lines {
        return None;
    }
    Some(join_text(&stripped, t.crlf, t.trailing_nl))
}

fn kimi_state_text(existing: &str, command: &str) -> State {
    let lines = split_text(existing).lines;
    let (mut found, mut current) = (0, 0);
    let mut seen_events: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim() == KIMI_MARK {
            let (mut event, mut cmd) = (String::new(), String::new());
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim() != KIMI_MARK && (j == i + 1 || !is_table_header(&lines[j])) {
                let t = lines[j].trim();
                if let Some(v) = t.strip_prefix("event").and_then(|r| r.trim_start().strip_prefix('=')) {
                    event = toml_unstring(v);
                } else if let Some(v) = t.strip_prefix("command").and_then(|r| r.trim_start().strip_prefix('=')) {
                    cmd = toml_unstring(v);
                }
                j += 1;
            }
            if KIMI.iter().any(|s| s.name == event) && !seen_events.contains(&event) && is_ours(&cmd, "kimi") {
                seen_events.push(event);
                found += 1;
                if cmd == command {
                    current += 1;
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    verdict(found, current, KIMI.len())
}

fn kimi_install(path: &Path, command: &str) -> Result<(), String> {
    let existing = read_text(path)?.unwrap_or_default();
    let text = kimi_install_text(&existing, command)?;
    write_bytes(path, text.as_bytes())
}

fn kimi_remove(path: &Path) -> Result<(), String> {
    let Some(existing) = read_text(path)? else { return Ok(()) };
    match kimi_remove_text(&existing) {
        Some(text) => write_bytes(path, text.as_bytes()),
        None => Ok(()),
    }
}

fn kimi_state(path: &Path, command: &str) -> State {
    match read_text(path) {
        Ok(Some(text)) => kimi_state_text(&text, command),
        Ok(None) => State::NotConfigured,
        Err(e) => State::Error(e),
    }
}

// ── Hermes: entries under the top-level `hooks:` mapping of config.yaml ────────────────────────────────────────────────────
// The rest of the file is never parsed or rewritten: only lines inside the `hooks:` block change, and only our own entries.

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn is_blank_or_comment(line: &str) -> bool {
    let t = line.trim();
    t.is_empty() || t.starts_with('#')
}

fn yaml_single(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn yaml_ours(line: &str) -> bool {
    let t = line.trim_end().trim_end_matches(['\'', '"']);
    line.contains("waitplay-hook") && t.ends_with(" hermes")
}

struct Section {
    key: String,
    header: String,
    body: Vec<String>,
}

enum Seg {
    Raw(String),
    Event(Section),
}

struct HooksBlock {
    start: usize,
    end: usize,
    indent: usize,
    segs: Vec<Seg>,
}

fn event_key(line: &str, indent: usize) -> Option<(String, bool)> {
    if indent_of(line) != indent {
        return None;
    }
    let t = line.trim();
    let colon = t.find(':')?;
    let key = &t[..colon];
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let value = t[colon + 1..].split('#').next().unwrap_or("").trim();
    Some((key.to_string(), value.is_empty()))
}

/// Finds the top-level `hooks:` mapping. `Ok(None)`: there is none. An empty inline value (`hooks: {}`) counts as an empty block.
fn find_hooks(lines: &[String]) -> Result<Option<HooksBlock>, String> {
    let Some(start) = lines.iter().position(|l| l.starts_with("hooks:")) else { return Ok(None) };
    let rest = lines[start]["hooks:".len()..].split('#').next().unwrap_or("").trim();
    if !matches!(rest, "" | "{}" | "[]" | "null" | "~") {
        return Err("config.yaml writes `hooks` in a form Vibe Play cannot edit safely; add the hooks by hand".to_string());
    }
    let mut end = start + 1;
    let mut last = start + 1;
    while end < lines.len() {
        let l = &lines[end];
        if !l.trim().is_empty() && !l.trim_start().starts_with('#') && indent_of(l) == 0 {
            break;
        }
        end += 1;
        if !is_blank_or_comment(&lines[end - 1]) {
            last = end;
        }
    }
    let body = &lines[start + 1..last];
    let indent = body.iter().find(|l| !is_blank_or_comment(l)).map_or(2, |l| indent_of(l));
    let mut segs: Vec<Seg> = Vec::new();
    let mut i = 0;
    while i < body.len() {
        match event_key(&body[i], indent) {
            Some((key, bare)) => {
                let mut sec = Section { key: key.clone(), header: body[i].clone(), body: Vec::new() };
                i += 1;
                while i < body.len() {
                    let l = &body[i];
                    let ind = indent_of(l);
                    let belongs = l.trim().is_empty() || ind > indent || (ind == indent && l.trim_start().starts_with("- "));
                    if !belongs {
                        break;
                    }
                    sec.body.push(l.clone());
                    i += 1;
                }
                if !bare && HERMES.contains(&key.as_str()) {
                    return Err(format!("config.yaml gives `hooks.{}` a value other than a list; Vibe Play cannot add to it", key));
                }
                segs.push(Seg::Event(sec));
            }
            None => {
                segs.push(Seg::Raw(body[i].clone()));
                i += 1;
            }
        }
    }
    Ok(Some(HooksBlock { start, end: last, indent, segs }))
}

/// Indent of the list items in a section body; `Ok(None)` when the body has none. A body that is not a list is refused.
fn item_indent(sec: &Section) -> Result<Option<usize>, String> {
    match sec.body.iter().find(|l| !is_blank_or_comment(l)) {
        None => Ok(None),
        Some(l) if l.trim_start().starts_with("- ") || l.trim() == "-" => Ok(Some(indent_of(l))),
        Some(_) => Err(format!("`hooks.{}` in config.yaml is not a list; Vibe Play cannot add to it", sec.key)),
    }
}

/// Removes our items from a section body. Returns whether any went.
fn drop_ours(sec: &mut Section) -> Result<bool, String> {
    let Some(ind) = item_indent(sec)? else { return Ok(false) };
    let starts: Vec<usize> = (0..sec.body.len()).filter(|&i| indent_of(&sec.body[i]) == ind && (sec.body[i].trim_start().starts_with("- ") || sec.body[i].trim() == "-")).collect();
    let mut remove: Vec<usize> = Vec::new();
    for (n, &s) in starts.iter().enumerate() {
        let e = starts.get(n + 1).copied().unwrap_or(sec.body.len());
        if sec.body[s..e].iter().any(|l| yaml_ours(l)) {
            // up to the last line that has content: blank lines after the item stay
            let last = (s..e).rev().find(|&i| !sec.body[i].trim().is_empty()).unwrap_or(s);
            remove.extend(s..=last);
        }
    }
    let removed = !remove.is_empty();
    let mut n = 0;
    sec.body.retain(|_| {
        let keep = !remove.contains(&n);
        n += 1;
        keep
    });
    Ok(removed)
}

/// The file's lines with the hooks block put back together.
fn render(lines: &[String], block: HooksBlock) -> Vec<String> {
    let mut out: Vec<String> = lines[..block.start].to_vec();
    out.push("hooks:".to_string());
    for seg in block.segs {
        match seg {
            Seg::Raw(l) => out.push(l),
            Seg::Event(s) => {
                out.push(s.header);
                out.extend(s.body);
            }
        }
    }
    out.extend_from_slice(&lines[block.end..]);
    out
}

fn hermes_install_text(existing: &str, command: &str) -> Result<String, String> {
    let mut t = split_text(existing);
    let scalar = yaml_single(command);
    let Some(mut block) = find_hooks(&t.lines)? else {
        while t.lines.last().map_or(false, |l| l.trim().is_empty()) {
            t.lines.pop();
        }
        t.lines.push("hooks:".into());
        for ev in HERMES {
            t.lines.push(format!("  {}:", ev));
            t.lines.push(format!("    - command: {}", scalar));
        }
        return Ok(join_text(&t.lines, t.crlf, true));
    };
    let indent = block.indent;
    let mut done: Vec<&str> = Vec::new();
    for seg in block.segs.iter_mut() {
        let Seg::Event(sec) = seg else { continue };
        drop_ours(sec)?;
        let Some(name) = HERMES.iter().find(|e| **e == sec.key) else { continue };
        let ind = item_indent(sec)?.unwrap_or(indent + 2);
        let at = sec.body.iter().rposition(|l| !l.trim().is_empty()).map_or(0, |i| i + 1);
        sec.body.insert(at, format!("{}- command: {}", " ".repeat(ind), scalar));
        done.push(name);
    }
    for ev in HERMES {
        if !done.contains(&ev) {
            block.segs.push(Seg::Event(Section { key: ev.to_string(), header: format!("{}{}:", " ".repeat(indent), ev), body: vec![format!("{}- command: {}", " ".repeat(indent + 2), scalar)] }));
        }
    }
    Ok(join_text(&render(&t.lines, block), t.crlf, t.trailing_nl || existing.is_empty()))
}

/// The config without our entries; `None` when there were none.
fn hermes_remove_text(existing: &str) -> Result<Option<String>, String> {
    let t = split_text(existing);
    let Some(mut block) = find_hooks(&t.lines)? else { return Ok(None) };
    let mut removed_any = false;
    for seg in block.segs.iter_mut() {
        let Seg::Event(sec) = seg else { continue };
        if drop_ours(sec)? {
            removed_any = true;
            // an event that only held our entry goes with it
            if sec.body.iter().all(|l| l.trim().is_empty()) {
                sec.header.clear();
                sec.body.clear();
            }
        }
    }
    if !removed_any {
        return Ok(None);
    }
    block.segs.retain(|s| !matches!(s, Seg::Event(e) if e.header.is_empty()));
    let nothing_left = block.segs.iter().all(|s| matches!(s, Seg::Raw(l) if l.trim().is_empty()));
    let out = if nothing_left {
        // the whole `hooks:` block was ours
        let mut out: Vec<String> = t.lines[..block.start].to_vec();
        out.extend_from_slice(&t.lines[block.end..]);
        out
    } else {
        render(&t.lines, block)
    };
    Ok(Some(join_text(&out, t.crlf, t.trailing_nl)))
}

fn hermes_state_text(existing: &str, command_line: &str) -> Result<State, String> {
    let t = split_text(existing);
    let Some(block) = find_hooks(&t.lines)? else { return Ok(State::NotConfigured) };
    let wanted = format!("command: {}", yaml_single(command_line));
    let (mut found, mut current) = (0, 0);
    for seg in &block.segs {
        let Seg::Event(sec) = seg else { continue };
        if !HERMES.contains(&sec.key.as_str()) {
            continue;
        }
        if sec.body.iter().any(|l| yaml_ours(l)) {
            found += 1;
        }
        if sec.body.iter().any(|l| l.trim_start().trim_start_matches("- ").trim() == wanted) {
            current += 1;
        }
    }
    Ok(verdict(found, current, HERMES.len()))
}

fn hermes_install(path: &Path, command: &str) -> Result<(), String> {
    let existing = read_text(path)?.unwrap_or_default();
    let text = hermes_install_text(&existing, command).map_err(|e| format!("{}: {}", path.display(), e))?;
    write_bytes(path, text.as_bytes())
}

fn hermes_remove(path: &Path) -> Result<(), String> {
    let Some(existing) = read_text(path)? else { return Ok(()) };
    match hermes_remove_text(&existing).map_err(|e| format!("{}: {}", path.display(), e))? {
        Some(text) => write_bytes(path, text.as_bytes()),
        None => Ok(()),
    }
}

fn hermes_state(path: &Path, command: &str) -> State {
    match read_text(path) {
        Ok(Some(text)) => hermes_state_text(&text, command).unwrap_or_else(|e| State::Error(format!("{}: {}", path.display(), e))),
        Ok(None) => State::NotConfigured,
        Err(e) => State::Error(e),
    }
}

// ── Pi: an extension file ──────────────────────────────────────────────────────────────────────────────────────────────────

const PI_TEMPLATE: &str = include_str!("../assets/pi_extension.ts");
const PI_MARK: &str = "// waitplay-managed:";
const PI_PLACEHOLDER: &str = "__WAITPLAY_HOOK__";

fn pi_source(exe: &Path) -> Result<String, String> {
    let literal = serde_json::to_string(&exe.to_string_lossy().replace('\\', "/")).map_err(|e| e.to_string())?;
    Ok(PI_TEMPLATE.replace(PI_PLACEHOLDER, &literal))
}

fn pi_install(path: &Path, exe: &Path) -> Result<(), String> {
    if let Some(existing) = read_text(path)? {
        if !existing.trim_start().starts_with(PI_MARK) {
            return Err(format!("{} already exists and was not written by Vibe Play", path.display()));
        }
    }
    write_bytes(path, pi_source(exe)?.as_bytes())
}

fn pi_remove(path: &Path) -> Result<(), String> {
    match read_text(path)? {
        Some(existing) if existing.trim_start().starts_with(PI_MARK) => std::fs::remove_file(path).map_err(|e| format!("cannot remove {}: {}", path.display(), e)),
        _ => Ok(()),
    }
}

fn pi_state(path: &Path, exe: &Path) -> State {
    match read_text(path) {
        Ok(None) => State::NotConfigured,
        Ok(Some(text)) if !text.trim_start().starts_with(PI_MARK) => State::Error(format!("{} exists and was not written by Vibe Play", path.display())),
        Ok(Some(text)) => match pi_source(exe) {
            Ok(want) if text == want => State::Configured,
            Ok(_) => State::Outdated,
            Err(e) => State::Error(e),
        },
        Err(e) => State::Error(e),
    }
}

// ── where things live ──────────────────────────────────────────────────────────────────────────────────────────────────────

/// Hermes keeps its files in `$HERMES_HOME` when that is set; otherwise in `~/.hermes` (on Windows also in the local app data folder).
/// Tests never read the environment: a developer's own Hermes folder must not be touched by them.
fn hermes_config(home: &Path) -> PathBuf {
    if !cfg!(test) {
        if let Some(dir) = std::env::var_os("HERMES_HOME").filter(|d| !d.is_empty()) {
            return PathBuf::from(dir).join("config.yaml");
        }
    }
    hermes_config_in(home)
}

fn hermes_config_in(home: &Path) -> PathBuf {
    let candidates = [home.join(".hermes"), home.join("AppData").join("Local").join("hermes")];
    candidates.iter().find(|d| d.exists()).unwrap_or(&candidates[0]).join("config.yaml")
}

/// Kimi's config files: one per Kimi flavour present (`~/.kimi` and `~/.kimi-code`); the first when neither exists.
fn kimi_configs(home: &Path) -> Vec<PathBuf> {
    let dirs: Vec<PathBuf> = [".kimi", ".kimi-code"].iter().map(|d| home.join(d)).filter(|d| d.exists()).collect();
    if dirs.is_empty() {
        vec![home.join(".kimi").join("config.toml")]
    } else {
        dirs.into_iter().map(|d| d.join("config.toml")).collect()
    }
}

/// The file(s) Vibe Play writes for the agent, for messages.
pub fn locations(id: &str, home: &Path) -> Vec<PathBuf> {
    match id {
        "gemini" => vec![home.join(".gemini").join("settings.json")],
        "qwen" => vec![home.join(".qwen").join("settings.json")],
        "codebuddy" => vec![home.join(".codebuddy").join("settings.json")],
        "factory" => vec![home.join(".factory").join("settings.json")],
        "zcode" => vec![home.join(".zcode").join("cli").join("config.json")],
        "grok" => vec![home.join(".grok").join("hooks").join("waitplay.json")],
        "kimi" => kimi_configs(home),
        "hermes" => vec![hermes_config(home)],
        "pi" => vec![home.join(".pi").join("agent").join("extensions").join("waitplay.ts")],
        _ => Vec::new(),
    }
}

// ── public entry points ───────────────────────────────────────────────────────────────────────────────────────────────────

fn worst(states: Vec<State>) -> State {
    let mut best = State::Configured;
    for s in states {
        match s {
            State::Error(e) => return State::Error(e),
            State::NotConfigured => return State::NotConfigured,
            State::Outdated => best = State::Outdated,
            State::Configured => {}
        }
    }
    best
}

pub fn state(id: &str, home: &Path, exe: &Path) -> State {
    let command = match id {
        "hermes" => shlex_command(exe, "hermes"),
        "pi" => Ok(String::new()),
        other => command_line(exe, other),
    };
    let command = match command {
        Ok(c) => c,
        // a hook program that cannot be written into a command still tells whether hooks exist; compare by the marker only
        Err(_) => String::new(),
    };
    match id {
        "gemini" => settings_state(&locations(id, home)[0], &GEMINI, id, &command),
        "qwen" => settings_state(&locations(id, home)[0], &QWEN, id, &command),
        "codebuddy" => settings_state(&locations(id, home)[0], &CODEBUDDY, id, &command),
        "factory" => factory_state(&home.join(".factory"), &command),
        "zcode" => zcode_state(&locations(id, home)[0], &command),
        "grok" => settings_state(&locations(id, home)[0], &GROK, id, &command),
        "kimi" => worst(kimi_configs(home).iter().map(|p| kimi_state(p, &command)).collect()),
        "hermes" => hermes_state(&locations(id, home)[0], &command),
        "pi" => pi_state(&locations(id, home)[0], exe),
        _ => State::Error(format!("{} is not an agent Vibe Play writes hooks for", id)),
    }
}

pub fn install(id: &str, home: &Path, exe: &Path) -> Result<(), String> {
    let loc = locations(id, home);
    match id {
        "gemini" => settings_install(&loc[0], &GEMINI, id, &command_line(exe, id)?, true),
        "qwen" => settings_install(&loc[0], &QWEN, id, &command_line(exe, id)?, false),
        "codebuddy" => settings_install(&loc[0], &CODEBUDDY, id, &command_line(exe, id)?, false),
        "factory" => factory_install(&home.join(".factory"), &command_line(exe, id)?),
        "zcode" => zcode_install(&loc[0], &command_line(exe, id)?),
        "grok" => settings_install(&loc[0], &GROK, id, &command_line(exe, id)?, false),
        "kimi" => {
            let command = command_line(exe, id)?;
            loc.iter().try_for_each(|p| kimi_install(p, &command))
        }
        "hermes" => hermes_install(&loc[0], &shlex_command(exe, "hermes")?),
        "pi" => pi_install(&loc[0], exe),
        _ => Err(format!("{} is not an agent Vibe Play writes hooks for", id)),
    }
}

pub fn remove(id: &str, home: &Path) -> Result<(), String> {
    let loc = locations(id, home);
    match id {
        "gemini" | "qwen" | "codebuddy" => settings_remove(&loc[0], id),
        "factory" => factory_remove(&home.join(".factory")),
        "zcode" => zcode_remove(&loc[0]),
        "grok" => grok_remove(&loc[0]),
        "kimi" => loc.iter().try_for_each(|p| kimi_remove(p)),
        "hermes" => hermes_remove(&loc[0]),
        "pi" => pi_remove(&loc[0]),
        _ => Err(format!("{} is not an agent Vibe Play writes hooks for", id)),
    }
}

/// The `integration` object the settings page shows for one of these agents. `place` is "PC" or "Mac".
pub fn integration_json(id: &str, name: &str, detected: bool, home: &Path, exe: &Path, place: &str) -> Value {
    let shown = locations(id, home).iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
    match state(id, home, exe) {
        State::Configured => json!({"state": "configured", "detail": format!("Connected through {}.{}", shown, note(id)), "canInstall": true, "howTo": ""}),
        State::NotConfigured if detected => json!({"state": "notConfigured", "detail": format!("Not connected yet. Connect writes Vibe Play's hooks into {}.", shown), "canInstall": true, "howTo": ""}),
        State::NotConfigured => json!({"state": "notConfigured", "detail": format!("{} was not found on this {}.", name, place), "canInstall": false, "howTo": ""}),
        State::Outdated => json!({"state": "notConfigured", "detail": "The hooks point to an old Vibe Play location. Connect to update them.", "canInstall": true, "howTo": ""}),
        State::Error(e) => json!({"state": "error", "detail": e, "canInstall": false, "howTo": ""}),
    }
}

/// Connects (`install`) or disconnects one of these agents; `exe` is the hook program that Vibe Play ships.
pub fn apply(id: &str, install_hooks: bool, home: &Path, exe: &Path) -> Result<(), String> {
    if !handles(id) {
        return Err(format!("{} is not an agent Vibe Play writes hooks for", id));
    }
    if !install_hooks {
        return remove(id, home);
    }
    if !exe.is_file() {
        return Err(format!("waitplay-hook was not found at {}", exe.display()));
    }
    install(id, home, exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // next to the test binary, not in TMPDIR: another test in this process rewrites TMPDIR and deletes that folder
        let base = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let p = base.join(format!("wp-agenthooks-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    const EXE: &str = "C:/Program Files/WaitPlay/waitplay-hook.exe";

    fn exe() -> &'static Path {
        Path::new(EXE)
    }

    fn json_of(p: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    fn commands(v: &Value) -> Vec<String> {
        v.as_array().unwrap().iter().flat_map(|g| commands_in(g).into_iter().map(str::to_string)).collect()
    }

    #[test]
    fn command_lines_are_quoted_for_each_platform() {
        assert_eq!(quote_windows(Path::new(r"C:\Users\me\app\waitplay-hook.exe")).unwrap(), "C:/Users/me/app/waitplay-hook.exe");
        assert_eq!(quote_windows(Path::new(r"C:\Program Files\Vibe Play\waitplay-hook.exe")).unwrap(), "\"C:/Program Files/Vibe Play/waitplay-hook.exe\"");
        assert!(quote_windows(Path::new(r"C:\a$b\waitplay-hook.exe")).is_err());
        assert!(quote_windows(Path::new(r"C:\a%b\waitplay-hook.exe")).is_err());
        assert_eq!(quote_posix(Path::new("/Applications/Vibe Play.app/Contents/MacOS/waitplay-hook")).unwrap(), "'/Applications/Vibe Play.app/Contents/MacOS/waitplay-hook'");
        assert_eq!(quote_posix(Path::new("/Users/o'neil/waitplay-hook")).unwrap(), r"'/Users/o'\''neil/waitplay-hook'");
        assert_eq!(shlex_command(Path::new(r"C:\Program Files\Vibe Play\waitplay-hook.exe"), "hermes").unwrap(), "\"C:/Program Files/Vibe Play/waitplay-hook.exe\" hermes");
        assert!(shlex_command(Path::new("/a\"b/waitplay-hook"), "hermes").is_err());
        assert!(is_ours("\"C:/x/waitplay-hook.exe\" gemini", "gemini"));
        assert!(!is_ours("\"C:/x/waitplay-hook.exe\" gemini", "qwen"));
        assert!(!is_ours("say gemini", "gemini"));
    }

    // ── JSON agents ──

    fn check_json_agent(id: &str, rel: &str, events: &[&str]) {
        let home = scratch(id);
        let f = home.join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, r#"{"theme":"dark","hooks":{"Stop":[{"hooks":[{"type":"command","command":"say done"}]}]}}"#).unwrap();
        assert_eq!(state(id, &home, exe()), State::NotConfigured);
        install(id, &home, exe()).unwrap();
        install(id, &home, exe()).unwrap();
        assert_eq!(state(id, &home, exe()), State::Configured, "{}", std::fs::read_to_string(&f).unwrap());
        let v = json_of(&f);
        assert_eq!(v["theme"], "dark");
        let hooks = v["hooks"].as_object().unwrap();
        for e in events {
            let cmds = commands(&hooks[*e]);
            assert_eq!(cmds.iter().filter(|c| is_ours(c, id)).count(), 1, "exactly one of ours under {}", e);
        }
        if events.contains(&"Stop") {
            assert!(commands(&hooks["Stop"]).contains(&"say done".to_string()), "the user's own Stop hook stays");
        }
        assert!(f.with_file_name(format!("{}.waitplay-backup", f.file_name().unwrap().to_string_lossy())).exists());
        // the app moved: the old entries are recognised, replaced and not duplicated
        let moved = Path::new("/old/WaitPlay.app/Contents/MacOS/waitplay-hook");
        assert_eq!(state(id, &home, moved), State::Outdated);
        install(id, &home, moved).unwrap();
        assert_eq!(state(id, &home, moved), State::Configured);
        install(id, &home, exe()).unwrap();
        assert!(!std::fs::read_to_string(&f).unwrap().contains("/old/"));
        remove(id, &home).unwrap();
        assert_eq!(state(id, &home, exe()), State::NotConfigured);
        let v = json_of(&f);
        assert_eq!(v["theme"], "dark");
        if events.contains(&"Stop") {
            assert_eq!(commands(&v["hooks"]["Stop"]), vec!["say done".to_string()]);
        }
        assert!(!std::fs::read_to_string(&f).unwrap().contains("waitplay-hook"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn gemini_cli_hooks() {
        check_json_agent("gemini", ".gemini/settings.json", &["SessionStart", "SessionEnd", "BeforeAgent", "AfterAgent", "BeforeTool", "AfterTool", "Notification"]);
    }

    #[test]
    fn gemini_entries_are_named_and_match_everything() {
        let home = scratch("gnm");
        install("gemini", &home, exe()).unwrap();
        let v = json_of(&home.join(".gemini/settings.json"));
        let g = &v["hooks"]["BeforeAgent"][0];
        assert_eq!(g["matcher"], "*");
        assert_eq!(g["hooks"][0]["type"], "command");
        assert_eq!(g["hooks"][0]["name"], "Vibe Play");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn qwen_code_hooks_include_the_permission_request_with_a_longer_timeout() {
        check_json_agent("qwen", ".qwen/settings.json", &["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "StopFailure", "Notification", "PermissionRequest"]);
        let home = scratch("qwp");
        install("qwen", &home, exe()).unwrap();
        let v = json_of(&home.join(".qwen/settings.json"));
        assert_eq!(v["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"], 70);
        assert!(v["hooks"]["PreToolUse"][0].get("matcher").is_none(), "Qwen reads matchers as regular expressions");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn codebuddy_hooks() {
        check_json_agent("codebuddy", ".codebuddy/settings.json", &["SessionStart", "UserPromptSubmit", "PreToolUse", "Stop", "StopFailure", "Notification"]);
    }

    #[test]
    fn grok_build_gets_a_file_of_its_own_and_loses_it_again() {
        let home = scratch("grok");
        let f = home.join(".grok/hooks/waitplay.json");
        install("grok", &home, exe()).unwrap();
        assert_eq!(state("grok", &home, exe()), State::Configured);
        let v = json_of(&f);
        for e in ["SessionStart", "SessionEnd", "UserPromptSubmit", "Stop", "StopFailure", "StopCancelled", "Notification", "PreToolUse", "PostToolUse", "SubagentStop"] {
            assert!(v["hooks"][e].is_array(), "{} missing", e);
        }
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["timeout"], 45);
        remove("grok", &home).unwrap();
        assert!(!f.exists(), "a file that held only our entries is deleted");
        assert_eq!(state("grok", &home, exe()), State::NotConfigured);
        // something the user added to the same file survives
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"say hi"}]}]}}"#).unwrap();
        install("grok", &home, exe()).unwrap();
        remove("grok", &home).unwrap();
        assert_eq!(commands(&json_of(&f)["hooks"]["Stop"]), vec!["say hi".to_string()]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn zcode_turns_its_hook_runner_on_and_off_again() {
        let home = scratch("zc");
        let f = home.join(".zcode/cli/config.json");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, r#"{"model":"glm","hooks":{"events":{"Stop":[{"hooks":[{"type":"command","command":"say done"}]}]}}}"#).unwrap();
        install("zcode", &home, exe()).unwrap();
        install("zcode", &home, exe()).unwrap();
        assert_eq!(state("zcode", &home, exe()), State::Configured);
        let v = json_of(&f);
        assert_eq!(v["hooks"]["enabled"], true);
        assert_eq!(v["model"], "glm");
        assert_eq!(commands(&v["hooks"]["events"]["Stop"]).len(), 2);
        assert!(v["hooks"]["events"]["UserPromptSubmit"].is_array());
        remove("zcode", &home).unwrap();
        let v = json_of(&f);
        assert_eq!(commands(&v["hooks"]["events"]["Stop"]), vec!["say done".to_string()]);
        assert!(v["hooks"]["events"].get("SessionStart").is_none());
        assert_eq!(state("zcode", &home, exe()), State::NotConfigured);
        // with nothing else configured the config goes back to having no hooks block
        std::fs::write(&f, r#"{"model":"glm"}"#).unwrap();
        install("zcode", &home, exe()).unwrap();
        remove("zcode", &home).unwrap();
        assert!(json_of(&f).get("hooks").is_none());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn factory_uses_the_file_the_agent_reads_for_each_event() {
        let home = scratch("fac");
        let dir = home.join(".factory");
        std::fs::create_dir_all(&dir).unwrap();
        // settings.json holds a Stop hook, hooks.json holds a PreToolUse hook
        std::fs::write(dir.join("settings.json"), r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"say settings"}]}]},"model":"x"}"#).unwrap();
        std::fs::write(dir.join("hooks.json"), r#"{"PreToolUse":[{"matcher":"Execute","hooks":[{"type":"command","command":"audit"}]}]}"#).unwrap();
        assert_eq!(state("factory", &home, exe()), State::NotConfigured);
        install("factory", &home, exe()).unwrap();
        install("factory", &home, exe()).unwrap();
        assert_eq!(state("factory", &home, exe()), State::Configured);
        let h = json_of(&dir.join("hooks.json"));
        let s = json_of(&dir.join("settings.json"));
        let pre = commands(&h["PreToolUse"]);
        assert!(pre.contains(&"audit".to_string()) && pre.iter().filter(|c| is_ours(c, "factory")).count() == 1, "{:?}", pre);
        assert!(h.get("Stop").is_none(), "hooks.json would hide the user's Stop hook in settings.json");
        let stop = commands(&s["hooks"]["Stop"]);
        assert!(stop.contains(&"say settings".to_string()) && stop.iter().filter(|c| is_ours(c, "factory")).count() == 1, "{:?}", stop);
        assert_eq!(s["model"], "x");
        assert!(s["hooks"].get("StopFailure").is_none(), "Droid has no StopFailure event");
        assert!(s["hooks"].get("PermissionRequest").is_none(), "Droid has no PermissionRequest event");
        remove("factory", &home).unwrap();
        assert_eq!(state("factory", &home, exe()), State::NotConfigured);
        assert_eq!(commands(&json_of(&dir.join("hooks.json"))["PreToolUse"]), vec!["audit".to_string()]);
        assert_eq!(commands(&json_of(&dir.join("settings.json"))["hooks"]["Stop"]), vec!["say settings".to_string()]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn factory_with_no_files_gets_settings_json_only() {
        let home = scratch("fac2");
        install("factory", &home, exe()).unwrap();
        assert!(home.join(".factory/settings.json").exists());
        assert!(!home.join(".factory/hooks.json").exists());
        assert_eq!(state("factory", &home, exe()), State::Configured);
        remove("factory", &home).unwrap();
        assert!(json_of(&home.join(".factory/settings.json")).get("hooks").is_none());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn unreadable_json_is_never_overwritten() {
        for (id, rel) in [("gemini", ".gemini/settings.json"), ("qwen", ".qwen/settings.json"), ("codebuddy", ".codebuddy/settings.json"), ("zcode", ".zcode/cli/config.json"), ("grok", ".grok/hooks/waitplay.json"), ("factory", ".factory/settings.json")] {
            let home = scratch("bad");
            let f = home.join(rel);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, "{ broken").unwrap();
            assert!(matches!(state(id, &home, exe()), State::Error(_)), "{}", id);
            assert!(install(id, &home, exe()).is_err(), "{}", id);
            assert!(remove(id, &home).is_err(), "{}", id);
            assert_eq!(std::fs::read_to_string(&f).unwrap(), "{ broken", "{}", id);
            let _ = std::fs::remove_dir_all(&home);
        }
    }

    #[test]
    fn a_hook_path_that_cannot_be_quoted_is_refused_and_files_untouched() {
        let home = scratch("q");
        let f = home.join(".gemini/settings.json");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, r#"{"theme":"dark"}"#).unwrap();
        let bad = if cfg!(windows) { Path::new(r"C:\a$b\waitplay-hook.exe") } else { Path::new("/a\nb/waitplay-hook") };
        assert!(install("gemini", &home, bad).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), r#"{"theme":"dark"}"#);
        let _ = std::fs::remove_dir_all(&home);
    }

    // ── Kimi ──

    #[test]
    fn kimi_blocks_are_added_once_and_removed_cleanly() {
        let home = scratch("kimi");
        let dir = home.join(".kimi");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("config.toml");
        let original = "default_model = \"kimi-k2\"\nhooks = []\n\n[loop_control]\nmax_steps = 100\n\n[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"Shell\"\ncommand = \"audit.sh\"\n";
        std::fs::write(&f, original).unwrap();
        assert_eq!(state("kimi", &home, exe()), State::NotConfigured);
        install("kimi", &home, exe()).unwrap();
        install("kimi", &home, exe()).unwrap();
        assert_eq!(state("kimi", &home, exe()), State::Configured);
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(!text.contains("hooks = []"), "the empty placeholder clashes with [[hooks]]");
        assert_eq!(text.matches(KIMI_MARK).count(), 6);
        assert_eq!(text.matches("[[hooks]]").count(), 7, "six of ours plus the user's");
        assert!(text.contains("command = \"audit.sh\"") && text.contains("max_steps = 100") && text.contains("default_model"));
        assert!(text.contains("event = \"UserPromptSubmit\""));
        assert!(dir.join("config.toml.waitplay-backup").exists());
        let moved = Path::new("/old/waitplay-hook");
        assert_eq!(state("kimi", &home, moved), State::Outdated);
        remove("kimi", &home).unwrap();
        assert_eq!(state("kimi", &home, exe()), State::NotConfigured);
        let after = std::fs::read_to_string(&f).unwrap();
        assert!(!after.contains("waitplay-hook") && !after.contains("vibe-play"));
        assert!(after.contains("command = \"audit.sh\"") && after.contains("[loop_control]"));
        assert_eq!(after.matches("[[hooks]]").count(), 1);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn kimi_text_edits_on_an_empty_or_only_ours_file() {
        let cmd = "'/x/waitplay-hook' kimi";
        let t = kimi_install_text("", cmd).unwrap();
        assert!(t.starts_with(KIMI_MARK));
        assert_eq!(kimi_remove_text(&t).as_deref(), Some(""));
        assert_eq!(kimi_remove_text("a = 1\n"), None);
        assert_eq!(kimi_state_text(&t, cmd), State::Configured);
        assert_eq!(kimi_state_text(&t, "'/y/waitplay-hook' kimi"), State::Outdated);
        // a hooks value that is not the empty placeholder is not touched
        assert!(kimi_install_text("hooks = [{ event = \"Stop\", command = \"x\" }]\n", cmd).is_err());
        // CRLF files stay CRLF
        let crlf = kimi_install_text("a = 1\r\n", cmd).unwrap();
        assert!(crlf.contains("\r\n") && !crlf.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn kimi_installs_into_every_flavour_present() {
        let home = scratch("kimi2");
        std::fs::create_dir_all(home.join(".kimi")).unwrap();
        std::fs::create_dir_all(home.join(".kimi-code")).unwrap();
        install("kimi", &home, exe()).unwrap();
        assert!(home.join(".kimi/config.toml").exists() && home.join(".kimi-code/config.toml").exists());
        assert_eq!(state("kimi", &home, exe()), State::Configured);
        remove("kimi", &home).unwrap();
        assert_eq!(std::fs::read_to_string(home.join(".kimi-code/config.toml")).unwrap().trim(), "");
        let _ = std::fs::remove_dir_all(&home);
    }

    // ── Hermes ──

    const HCMD: &str = "\"C:/Program Files/WaitPlay/waitplay-hook.exe\" hermes";

    #[test]
    fn hermes_appends_a_hooks_block_to_a_file_without_one() {
        let t = hermes_install_text("model: hermes-4\n", HCMD).unwrap();
        assert!(t.starts_with("model: hermes-4\nhooks:\n  on_session_start:\n    - command: '\"C:/Program Files/WaitPlay/waitplay-hook.exe\" hermes'\n"));
        for e in HERMES {
            assert!(t.contains(&format!("  {}:\n", e)), "{}", e);
        }
        assert_eq!(hermes_state_text(&t, HCMD).unwrap(), State::Configured);
        assert_eq!(hermes_state_text(&t, "\"/other/waitplay-hook\" hermes").unwrap(), State::Outdated);
        assert_eq!(hermes_install_text(&t, HCMD).unwrap(), t, "installing again changes nothing");
        assert_eq!(hermes_remove_text(&t).unwrap().as_deref(), Some("model: hermes-4\n"));
        let from_empty = hermes_install_text("", HCMD).unwrap();
        assert_eq!(hermes_remove_text(&from_empty).unwrap().as_deref(), Some(""));
    }

    #[test]
    fn hermes_keeps_the_users_hooks_and_everything_else() {
        let original = "# my config\nmodel: hermes-4\nhooks:\n  post_tool_call:\n    - command: ./regress.sh\n  post_llm_call:\n    - command: ./notify.sh\n      timeout: 5\n    - matcher: x\n      command: ./other.sh\n\nlogging:\n  level: info\n";
        let t = hermes_install_text(original, HCMD).unwrap();
        assert!(t.contains("  post_tool_call:\n    - command: ./regress.sh\n"));
        assert!(t.contains("    - command: ./notify.sh\n      timeout: 5\n"));
        assert!(t.contains("    - matcher: x\n      command: ./other.sh\n"));
        assert!(t.contains("\nlogging:\n  level: info\n"), "{}", t);
        assert!(t.starts_with("# my config\nmodel: hermes-4\nhooks:\n"));
        assert_eq!(t.matches("waitplay-hook").count(), HERMES.len());
        assert_eq!(t.matches("  post_llm_call:\n").count(), 1, "one mapping key per event");
        assert_eq!(hermes_state_text(&t, HCMD).unwrap(), State::Configured);
        assert_eq!(hermes_install_text(&t, HCMD).unwrap(), t);
        assert_eq!(hermes_remove_text(&t).unwrap().as_deref(), Some(original));
    }

    #[test]
    fn hermes_handles_indent_style_empty_values_and_crlf() {
        // four-space indent, list items level with their key
        let original = "hooks:\n    pre_tool_call:\n    - command: ./audit.sh\nnext: 1\n";
        let t = hermes_install_text(original, HCMD).unwrap();
        assert!(t.contains("    pre_tool_call:\n    - command: ./audit.sh\n    - command: '"), "{}", t);
        assert!(t.contains("    on_session_start:\n      - command: '"), "{}", t);
        assert!(t.ends_with("next: 1\n"));
        assert_eq!(hermes_remove_text(&t).unwrap().as_deref(), Some(original));
        // `hooks: {}` is an empty block
        let t = hermes_install_text("hooks: {}\nx: 1\n", HCMD).unwrap();
        assert!(t.starts_with("hooks:\n  on_session_start:\n") && t.ends_with("x: 1\n"), "{}", t);
        // an event key with no value yet
        let t = hermes_install_text("hooks:\n  on_session_end:\nx: 1\n", HCMD).unwrap();
        assert_eq!(hermes_state_text(&t, HCMD).unwrap(), State::Configured);
        // CRLF
        let t = hermes_install_text("a: 1\r\n", HCMD).unwrap();
        assert!(t.contains("\r\n") && !t.replace("\r\n", "").contains('\n'));
        // a value Vibe Play cannot extend is reported, not overwritten
        assert!(hermes_install_text("hooks: [a]\n", HCMD).is_err());
        assert!(hermes_install_text("hooks:\n  post_llm_call: []\n", HCMD).is_err());
        assert!(hermes_install_text("hooks:\n  post_llm_call:\n    command: x\n", HCMD).is_err());
    }

    #[test]
    fn hermes_file_round_trip_and_the_app_moving() {
        let home = scratch("her");
        let dir = home.join(".hermes");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("config.yaml");
        std::fs::write(&f, "model: x\n").unwrap();
        assert_eq!(hermes_config_in(&home), f);
        assert_eq!(state("hermes", &home, exe()), State::NotConfigured);
        install("hermes", &home, exe()).unwrap();
        assert_eq!(state("hermes", &home, exe()), State::Configured);
        assert!(dir.join("config.yaml.waitplay-backup").exists());
        let moved = Path::new("/old/waitplay-hook");
        assert_eq!(state("hermes", &home, moved), State::Outdated);
        install("hermes", &home, moved).unwrap();
        install("hermes", &home, exe()).unwrap();
        assert!(!std::fs::read_to_string(&f).unwrap().contains("/old/"));
        remove("hermes", &home).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "model: x\n");
        // an unreadable (not UTF-8) file is left alone
        std::fs::write(&f, [0xff, 0xfe, 0x00, 0x41]).unwrap();
        assert!(matches!(state("hermes", &home, exe()), State::Error(_)));
        assert!(install("hermes", &home, exe()).is_err());
        assert_eq!(std::fs::read(&f).unwrap(), vec![0xff, 0xfe, 0x00, 0x41]);
        let _ = std::fs::remove_dir_all(&home);
    }

    // ── Pi ──

    #[test]
    fn pi_extension_is_written_refreshed_and_removed() {
        let home = scratch("pi");
        let f = home.join(".pi/agent/extensions/waitplay.ts");
        assert_eq!(state("pi", &home, exe()), State::NotConfigured);
        install("pi", &home, exe()).unwrap();
        assert_eq!(state("pi", &home, exe()), State::Configured);
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.starts_with(PI_MARK));
        assert!(text.contains("const HOOK: string = \"C:/Program Files/WaitPlay/waitplay-hook.exe\";"), "{}", text);
        assert!(!text.contains(PI_PLACEHOLDER));
        for ev in ["session_start", "before_agent_start", "tool_execution_start", "tool_execution_end", "agent_settled", "session_shutdown"] {
            assert!(text.contains(ev), "{}", ev);
        }
        let moved = Path::new("/old/waitplay-hook");
        assert_eq!(state("pi", &home, moved), State::Outdated);
        install("pi", &home, moved).unwrap();
        install("pi", &home, exe()).unwrap();
        assert!(!std::fs::read_to_string(&f).unwrap().contains("/old/"));
        remove("pi", &home).unwrap();
        assert!(!f.exists());
        assert_eq!(state("pi", &home, exe()), State::NotConfigured);
        // somebody else's file with that name is not ours to overwrite or delete
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, "export default () => {}").unwrap();
        assert!(matches!(state("pi", &home, exe()), State::Error(_)));
        assert!(install("pi", &home, exe()).is_err());
        remove("pi", &home).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "export default () => {}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn locations_name_the_files() {
        let home = Path::new("/h");
        assert_eq!(locations("gemini", home), vec![home.join(".gemini").join("settings.json")]);
        assert_eq!(locations("zcode", home), vec![home.join(".zcode").join("cli").join("config.json")]);
        assert!(handles("pi") && handles("hermes") && !handles("claude-code"));
        assert_eq!(IDS.len(), 9);
    }
}
