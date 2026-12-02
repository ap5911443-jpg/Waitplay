// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Connecting the agents whose hooks Vibe Play writes into the agent's own configuration (shared by the Windows and the macOS app).
//!
//! | agent       | where                                                | what                                            |
//! |-------------|------------------------------------------------------|-------------------------------------------------|
//! | gemini      | `~/.gemini/settings.json`                            | `hooks` object (event -> groups)                |
//! | qwen        | `~/.qwen/settings.json`                              | `hooks` object, incl. PermissionRequest         |
//! | codebuddy   | `~/.codebuddy/settings.json`                         | `hooks` object                                  |
//! | qoder       | `~/.qoder/settings.json`                             | `hooks` object                                  |
//! | factory     | `~/.factory/settings.json` and/or `hooks.json`       | `hooks` object / event map                      |
//! | zcode       | `~/.zcode/cli/config.json`                           | `hooks.events` plus `hooks.enabled = true`      |
//! | grok        | `~/.grok/hooks/waitplay.json`                        | `hooks` object in a file of its own             |
//! | kimi        | `~/.kimi/config.toml`, `~/.kimi-code/config.toml`    | `[[hooks]]` tables behind a marker comment      |
//! | hermes      | `~/.hermes/config.yaml`                              | entries under the top-level `hooks:` mapping    |
//! | pi          | `~/.pi/agent/extensions/waitplay.ts`                 | a small extension that runs the hook program    |
//! | omp         | `~/.omp/agent/extensions/waitplay.ts`                | the same extension for Oh My Pi                 |
//! | cursor      | `~/.cursor/hooks.json`                               | six `{"command": ...}` events, no matcher       |
//! | opencode    | `~/.config/opencode/plugins/waitplay.js`             | a plugin listed in `config.json` (`plugin`)     |
//!
//! Every installer is idempotent, keeps everything the user wrote, remembers its own entries by the hook program's name and the
//! agent argument (so an app that moved is recognised and updated), and never overwrites a file it cannot read: the first rewrite of
//! a file also leaves a `.waitplay-backup` copy next to it.

mod cursor;
mod factory;
mod hermes;
mod kimi;
pub mod manifest;
mod opencode;
mod pi;
mod zcode;

use cursor::*;
use factory::*;
use hermes::*;
use kimi::*;
use opencode::*;
pub use opencode::{opencode_integration_json, OPENCODE_PLUGIN_FILE};
use pi::*;
pub use pi::extension_installed;
use zcode::*;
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

// Open Island installs `ClaudeHookInstaller.eventSpecs` (the Claude Code event set) for every Claude Code fork (Qoder, Qwen Code,
// CodeBuddy; Factory is the exception below). The permission hook waits up to 55 s for the island's answer; the agent is told to
// wait 70 s so it never kills the hook first.

// Qwen Code reads matchers as regular expressions, so none are written (no matcher = every tool). It has no `PermissionDenied`.
const QWEN: [Ev; 12] = [
    ev("SessionStart"),
    ev("SessionEnd"),
    ev("UserPromptSubmit"),
    ev("PreToolUse"),
    ev("PostToolUse"),
    ev("PostToolUseFailure"),
    ev("Stop"),
    ev("StopFailure"),
    ev("SubagentStart"),
    ev("SubagentStop"),
    ev("Notification"),
    ev_timeout("PermissionRequest", 70),
];

const CLAUDE_FORK: [Ev; 14] = [
    ev("UserPromptSubmit"),
    ev("SessionStart"),
    ev("SessionEnd"),
    ev("Stop"),
    ev("StopFailure"),
    ev("SubagentStart"),
    ev("SubagentStop"),
    ev_all("Notification"),
    ev_all("PreToolUse"),
    Ev { name: "PermissionRequest", matcher: Some("*"), timeout: Some(70) },
    ev_all("PostToolUse"),
    ev_all("PostToolUseFailure"),
    ev_all("PermissionDenied"),
    ev("PreCompact"),
];

const CODEBUDDY: [Ev; 14] = CLAUDE_FORK;

/// Qoder is a Claude Code fork: the same hook events and settings file layout as CodeBuddy.
const QODER: [Ev; 14] = CLAUDE_FORK;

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

// Kimi refuses to load a config that names an event it does not know, so only events every Kimi version has are written. A session
// start is registered for `startup|resume` only: a compaction restart is not a new session.
const KIMI: [Ev; 6] = [
    Ev { name: "SessionStart", matcher: Some("startup|resume"), timeout: Some(45) },
    ev_timeout("UserPromptSubmit", 45),
    ev_timeout("Stop", 45),
    ev_timeout("Notification", 45),
    ev_timeout("PreToolUse", 45),
    ev_timeout("PostToolUse", 45),
];

const HERMES: [&str; 7] = ["on_session_start", "on_session_end", "post_llm_call", "subagent_stop", "pre_tool_call", "pre_approval_request", "pre_api_request"];

/// Agents this module connects.
pub const IDS: [&str; 11] = ["gemini", "qwen", "kimi", "grok", "hermes", "factory", "codebuddy", "zcode", "pi", "qoder", "opencode"];

pub fn handles(id: &str) -> bool {
    IDS.contains(&id)
}

/// Extra words for the settings page once the agent is connected.
pub fn note(id: &str) -> &'static str {
    match id {
        "qwen" => " Approve and deny from the island.",
        "hermes" => " Hermes asks you once to approve the new hooks.",
        "codebuddy" => " CodeBuddy may ask you to review the new hooks in its /hooks panel.",
        "qoder" => " Restart Qoder if it is already running.",
        "pi" => " Restart Pi to load it.",
        "opencode" => " Restart OpenCode to load it. Approve, deny and answer from the island.",
        "omp" => " Restart Oh My Pi to load it.",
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
pub fn command_line(exe: &Path, agent: &str) -> Result<String, String> {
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

pub fn read_json(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(json!({})),
        Ok(text) => serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{} is not valid JSON ({})", path.display(), e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("cannot read {}: {}", path.display(), e)),
    }
}

pub fn read_text(path: &Path) -> Result<Option<String>, String> {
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

pub fn write_bytes(path: &Path, body: &[u8]) -> Result<(), String> {
    backup_once(path)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    }
    crate::paths::write_atomic(path, body).map_err(|e| format!("cannot write {}: {}", path.display(), e))
}

pub fn write_json(path: &Path, root: &Value) -> Result<(), String> {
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

/// Open Island's Claude Code fork installer (`ClaudeHookInstaller.uninstallSettingsJSON`) deletes a settings file that held nothing
/// but its hooks; an empty `{}` left in the fork's folder serves nobody either.
fn fork_remove(path: &Path, agent: &str) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let ours = read_json(path)?.get("hooks").and_then(Value::as_object).is_some_and(|m| any_ours(m, agent));
    settings_remove(path, agent)?;
    if ours && read_json(path)?.as_object().is_some_and(Map::is_empty) {
        std::fs::remove_file(path).map_err(|e| format!("cannot remove {}: {}", path.display(), e))?;
    }
    Ok(())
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


/// Hermes keeps its files in `$HERMES_HOME` when that is set; otherwise in `~/.hermes` (on Windows also in the local app data folder).
/// The variable only applies to the real home folder: a test that passes a scratch home (in any crate) must not reach a developer's
/// own Hermes folder.
fn hermes_config(home: &Path) -> PathBuf {
    if crate::paths::home_dir().as_deref() == Some(home) {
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
        "qoder" => vec![home.join(".qoder").join("settings.json")],
        "factory" => vec![home.join(".factory").join("settings.json")],
        "zcode" => vec![home.join(".zcode").join("cli").join("config.json")],
        "grok" => vec![home.join(".grok").join("hooks").join("waitplay.json")],
        "kimi" => kimi_configs(home),
        "hermes" => vec![hermes_config(home)],
        "cursor" => vec![cursor_hooks_file(home)],
        "pi" | "omp" => vec![pi_location(id, home)],
        "opencode" => vec![opencode_location(home)],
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
        "pi" | "omp" | "opencode" => Ok(String::new()),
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
        "qoder" => settings_state(&locations(id, home)[0], &QODER, id, &command),
        "factory" => factory_state(&home.join(".factory"), &command),
        "zcode" => zcode_state(&locations(id, home)[0], &command),
        "grok" => settings_state(&locations(id, home)[0], &GROK, id, &command),
        "kimi" => worst(kimi_configs(home).iter().map(|p| kimi_state(p, &command)).collect()),
        "hermes" => hermes_state(&locations(id, home)[0], &command),
        "cursor" => cursor_state(&locations(id, home)[0], &command),
        "pi" | "omp" => pi_state(id, &locations(id, home)[0], exe),
        "opencode" => opencode_state(home, exe),
        _ => State::Error(format!("{} is not an agent Vibe Play writes hooks for", id)),
    }
}

/// The command (or, for Pi, the program) a manifest records for the agent.
pub fn hook_command_text(id: &str, exe: &Path) -> Result<String, String> {
    match id {
        "hermes" => shlex_command(exe, id),
        "pi" | "omp" | "opencode" => Ok(exe.to_string_lossy().replace('\\', "/")),
        other => command_line(exe, other),
    }
}

/// The folders that hold the agent's manifest: the agent's own configuration folder (one per Kimi flavour).
pub fn manifest_dirs(id: &str, home: &Path) -> Vec<PathBuf> {
    let parent = |p: &PathBuf| p.parent().map(Path::to_path_buf).unwrap_or_else(|| home.to_path_buf());
    match id {
        "grok" => vec![home.join(".grok")],
        // Open Island keeps the Pi manifest in the runtime's agent folder, not between the extensions
        "pi" | "omp" => vec![pi_agent_dir(id, home)],
        // Open Island keeps the OpenCode manifest in the configuration folder, not between the plugins
        "opencode" => vec![opencode_dir(home)],
        other => locations(other, home).iter().map(parent).collect(),
    }
}

/// What Open Island's `status` prints for an agent: where, whether the hooks are there and what the install manifest says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub id: String,
    pub state: State,
    pub locations: Vec<PathBuf>,
    pub manifest: Option<manifest::Manifest>,
}

pub fn report(id: &str, home: &Path, exe: &Path) -> Result<Report, String> {
    let mut found = None;
    for dir in manifest_dirs(id, home) {
        if let Some(m) = manifest::read(&dir, id)? {
            found = Some(m);
            break;
        }
    }
    Ok(Report { id: id.to_string(), state: state(id, home, exe), locations: locations(id, home), manifest: found })
}

/// Writes the agent's hooks and then the install manifest.
pub fn install(id: &str, home: &Path, exe: &Path) -> Result<(), String> {
    install_files(id, home, exe)?;
    let command = hook_command_text(id, exe)?;
    manifest_dirs(id, home).iter().try_for_each(|dir| manifest::write(dir, id, &command))
}

fn install_files(id: &str, home: &Path, exe: &Path) -> Result<(), String> {
    let loc = locations(id, home);
    match id {
        "gemini" => settings_install(&loc[0], &GEMINI, id, &command_line(exe, id)?, true),
        "qwen" => settings_install(&loc[0], &QWEN, id, &command_line(exe, id)?, false),
        "codebuddy" => settings_install(&loc[0], &CODEBUDDY, id, &command_line(exe, id)?, false),
        "qoder" => settings_install(&loc[0], &QODER, id, &command_line(exe, id)?, false),
        "factory" => factory_install(&home.join(".factory"), &command_line(exe, id)?),
        "zcode" => zcode_install(&loc[0], &command_line(exe, id)?),
        "grok" => settings_install(&loc[0], &GROK, id, &command_line(exe, id)?, false),
        "kimi" => {
            let command = command_line(exe, id)?;
            loc.iter().try_for_each(|p| kimi_install(p, &command))
        }
        "hermes" => hermes_install(&loc[0], &shlex_command(exe, "hermes")?),
        "cursor" => cursor_install(&loc[0], &command_line(exe, id)?),
        "pi" | "omp" => pi_install(id, &loc[0], exe),
        "opencode" => opencode_install(home, exe),
        _ => Err(format!("{} is not an agent Vibe Play writes hooks for", id)),
    }
}

/// Takes the agent's hooks out again, keeping everything else in its files, and then the install manifest.
pub fn remove(id: &str, home: &Path) -> Result<(), String> {
    remove_files(id, home)?;
    manifest_dirs(id, home).iter().try_for_each(|dir| manifest::remove(dir, id))
}

fn remove_files(id: &str, home: &Path) -> Result<(), String> {
    let loc = locations(id, home);
    match id {
        "gemini" => settings_remove(&loc[0], id),
        "qwen" | "codebuddy" | "qoder" => fork_remove(&loc[0], id),
        "factory" => factory_remove(&home.join(".factory")),
        "zcode" => zcode_remove(&loc[0]),
        "grok" => grok_remove(&loc[0]),
        "kimi" => loc.iter().try_for_each(|p| kimi_remove(p)),
        "hermes" => hermes_remove(&loc[0]),
        "cursor" => cursor_remove(&loc[0]),
        "pi" | "omp" => pi_remove(&loc[0]),
        "opencode" => opencode_remove(home),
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
        check_json_agent(
            "qwen",
            ".qwen/settings.json",
            &["SessionStart", "SessionEnd", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PostToolUseFailure", "Stop", "StopFailure", "SubagentStart", "SubagentStop", "Notification", "PermissionRequest"],
        );
        let home = scratch("qwp");
        install("qwen", &home, exe()).unwrap();
        let v = json_of(&home.join(".qwen/settings.json"));
        assert_eq!(v["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"], 70);
        assert!(v["hooks"]["PreToolUse"][0].get("matcher").is_none(), "Qwen reads matchers as regular expressions");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn codebuddy_and_qoder_register_the_whole_claude_event_set() {
        let all = ["UserPromptSubmit", "SessionStart", "SessionEnd", "Stop", "StopFailure", "SubagentStart", "SubagentStop", "Notification", "PreToolUse", "PermissionRequest", "PostToolUse", "PostToolUseFailure", "PermissionDenied", "PreCompact"];
        check_json_agent("codebuddy", ".codebuddy/settings.json", &all);
        check_json_agent("qoder", ".qoder/settings.json", &all);
        let home = scratch("qod");
        install("qoder", &home, exe()).unwrap();
        let v = json_of(&home.join(".qoder/settings.json"));
        assert_eq!(v["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"], 70);
        assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "*");
        assert!(v["hooks"]["Stop"][0].get("matcher").is_none());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_fork_settings_file_that_held_only_our_hooks_is_deleted_on_uninstall() {
        let home = scratch("frk");
        install("qoder", &home, exe()).unwrap();
        let f = home.join(".qoder/settings.json");
        assert!(f.is_file());
        remove("qoder", &home).unwrap();
        assert!(!f.exists());
        // a file with other settings stays, and an untouched empty one is not ours to delete
        std::fs::write(&f, "{}").unwrap();
        remove("qoder", &home).unwrap();
        assert!(f.is_file());
        let _ = std::fs::remove_dir_all(&home);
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
        assert!(!home.join(".kimi-code/config.toml").exists() && !home.join(".kimi/config.toml").exists(), "a file that held only our blocks goes away");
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

    #[test]
    fn locations_name_the_files() {
        let home = Path::new("/h");
        assert_eq!(locations("gemini", home), vec![home.join(".gemini").join("settings.json")]);
        assert_eq!(locations("zcode", home), vec![home.join(".zcode").join("cli").join("config.json")]);
        assert!(handles("pi") && handles("hermes") && !handles("claude-code"));
        assert_eq!(IDS.len(), 11);
    }
}
