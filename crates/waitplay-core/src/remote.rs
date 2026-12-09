// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Claude Code on another machine (over SSH) shows up in Vibe Play: the shared pieces.
//!
//! Open Island forwards its bridge's Unix socket with `RemoteForward` and runs a Python hook client on the remote host
//! (`scripts/open-island-hooks.py`, deployed by `scripts/remote-setup.sh`, documented in `docs/ssh-setup.md`). Vibe Play's bridge speaks
//! HTTP on a loopback port, so a plain TCP forward does the same job: `ssh -R <remote port>:127.0.0.1:<local port> user@host`.
//!
//! What lives here is pure or nearly so and is used by the bridge (`/remote/*`), the app (`remote-setup`) and the hook binary:
//!  * the dedicated **remote token** (`<app support>/remote-token`): the main bridge token is regenerated at every start and opens the whole
//!    API, so it never leaves the machine; the remote token is persistent and opens `/remote/*` only;
//!  * the text a user needs (ssh command, `~/.ssh/config` block, the notes about the forward);
//!  * the Claude Code hooks fragment for the remote `~/.claude/settings.json` and the merge/removal of it (the merge of
//!    `remote-setup.sh`, but it deduplicates by the nested `hooks[].command`: the original compared `entry.get('command')` on the wrapper
//!    object, which is always `None`, so running it twice added every hook twice);
//!  * what the `waitplay-hook` binary adds to an event that was relayed from a remote host.

use crate::paths;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// The port the forward listens on at the remote host. Not the bridge's own default (3150): a remote machine that also runs Vibe Play must
/// not collide with it.
pub const DEFAULT_REMOTE_PORT: u16 = 31350;

/// Where the client lives on the remote host, relative to `~`.
pub const REMOTE_CLIENT_REL: &str = ".local/bin/waitplay-hooks.py";
/// The client's configuration on the remote host (`{"port": ..., "token": "..."}`, mode 0600), relative to `~`.
pub const REMOTE_CONFIG_REL: &str = ".config/waitplay/remote.json";
/// Claude Code's settings on the remote host, relative to `~`.
pub const REMOTE_SETTINGS_REL: &str = ".claude/settings.json";
/// What identifies one of our hook commands inside a settings file.
pub const CLIENT_MARKER: &str = "waitplay-hooks.py";

/// The ten Claude Code hooks `remote-setup.sh` configures.
pub const CLAUDE_HOOK_EVENTS: [&str; 10] = [
    "PreToolUse",
    "PostToolUse",
    "Notification",
    "SessionStart",
    "SessionEnd",
    "Stop",
    "UserPromptSubmit",
    "PermissionRequest",
    "SubagentStart",
    "SubagentStop",
];

// ── the remote token ────────────────────────────────────────────────────────────────────────────────────────────────────────

const TOKEN_FILE: &str = "remote-token";
const MIN_TOKEN_LEN: usize = 32;

/// `<app support>/remote-token`.
pub fn remote_token_path() -> PathBuf {
    paths::app_support_dir().join(TOKEN_FILE)
}

/// The persistent remote token; `None` when there is none yet (or the file is damaged or too short to be one).
pub fn read_remote_token() -> Option<String> {
    read_remote_token_in(&paths::app_support_dir())
}

/// [`read_remote_token`] for the token file in `dir`.
pub fn read_remote_token_in(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(TOKEN_FILE)).ok()?;
    let text = text.trim();
    (text.len() >= MIN_TOKEN_LEN && text.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| text.to_string())
}

/// The remote token, created when there is none.
pub fn ensure_remote_token() -> Result<String, String> {
    ensure_remote_token_in(&paths::app_support_dir())
}

pub fn ensure_remote_token_in(dir: &Path) -> Result<String, String> {
    match read_remote_token_in(dir) {
        Some(t) => Ok(t),
        None => rotate_remote_token_in(dir),
    }
}

/// A new token replaces the old one: every remote host set up with it stops being accepted until `remote-setup` is run again.
pub fn rotate_remote_token() -> Result<String, String> {
    rotate_remote_token_in(&paths::app_support_dir())
}

pub fn rotate_remote_token_in(dir: &Path) -> Result<String, String> {
    let token = random_token()?;
    let file = dir.join(TOKEN_FILE);
    write_private(&file, token.as_bytes()).map_err(|e| format!("could not write {}: {}", file.display(), e))?;
    Ok(token)
}

/// 24 random bytes as 48 hex characters.
fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|e| format!("no random numbers available: {}", e))?;
    let mut s = String::with_capacity(48);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    Ok(s)
}

/// Writes through a new owner-only (`0600`) file next to the target that is renamed over it, so a stale file with looser permissions, a
/// symlink or a hard link at the target can neither leak the token nor redirect the write.
fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".remote-token.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(contents)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

// ── what the hook binary adds to a relayed event ────────────────────────────────────────────────────────────────────────────

/// `waitplay-hook` was started by the bridge for a remote host (`WAITPLAY_REMOTE=1`).
pub fn is_remote_hook() -> bool {
    std::env::var("WAITPLAY_REMOTE").is_ok_and(|v| v.trim() == "1")
}

/// A host or user name reduced to what can appear in one: letters, digits and `. _ - @ : [ ]`, at most 64 characters.
pub fn clean_host_part(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@' | ':' | '[' | ']')).take(64).collect()
}

/// The terminal label of a remote session: `SSH user@host`.
pub fn terminal_label(host: &str, user: &str) -> Option<String> {
    let (host, user) = (clean_host_part(host), clean_host_part(user));
    match (host.is_empty(), user.is_empty()) {
        (true, _) => None,
        (false, true) => Some(format!("SSH {}", host)),
        (false, false) => Some(format!("SSH {}@{}", user, host)),
    }
}

/// The `data` of an event the bridge relayed for a remote host: flagged `remote`, with the SSH host as the terminal (`WAITPLAY_REMOTE_HOST`
/// and `WAITPLAY_REMOTE_USER` come from the bridge, which cleaned them).
pub fn mark_event_data(data: Map<String, Value>) -> Map<String, Value> {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    mark_event_data_with(data, &var("WAITPLAY_REMOTE_HOST"), &var("WAITPLAY_REMOTE_USER"))
}

pub fn mark_event_data_with(mut data: Map<String, Value>, host: &str, user: &str) -> Map<String, Value> {
    data.insert("remote".into(), Value::Bool(true));
    if !data.contains_key("terminal") {
        if let Some(label) = terminal_label(host, user) {
            data.insert("terminal".into(), Value::String(label));
        }
    }
    data
}

// ── ssh ─────────────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// `user@host` (or `host`, `[::1]`, `user@host:22`-free): only characters that cannot be read as an option or a shell word, and never a
/// leading `-` (`ssh -oProxyCommand=...` would run a program). Callers also pass `--` before it.
pub fn validate_ssh_target(target: &str) -> Result<(), String> {
    if target.is_empty() {
        return Err("no host given (expected user@host)".into());
    }
    if target.len() > 255 {
        return Err("the host name is too long".into());
    }
    if target.starts_with('-') {
        return Err("the host must not start with '-'".into());
    }
    if let Some(bad) = target.chars().find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | ':' | '[' | ']' | '-'))) {
        return Err(format!("the host contains a character that is not allowed: {:?}", bad));
    }
    Ok(())
}

/// The part of `user@host` after the last `@` (what an ssh config `Host` line names).
pub fn host_of(target: &str) -> &str {
    target.rsplit_once('@').map_or(target, |(_, h)| h)
}

/// `ssh -R` command line that forwards the remote port to this machine's bridge.
pub fn ssh_command(target: &str, remote_port: u16, local_port: u16) -> String {
    format!(
        "ssh -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -R 127.0.0.1:{}:127.0.0.1:{} {}",
        remote_port, local_port, target
    )
}

/// The block for the local `~/.ssh/config` (works with the OpenSSH of Windows 10+, macOS and Linux).
pub fn ssh_config_snippet(host_alias: &str, remote_port: u16, local_port: u16) -> String {
    format!(
        "Host {}\n    RemoteForward {} 127.0.0.1:{}\n    ExitOnForwardFailure yes\n    ServerAliveInterval 30\n    ServerAliveCountMax 3\n",
        host_alias, remote_port, local_port
    )
}

/// What to know about the forward (Open Island's note is about `StreamLocalBindUnlink`, which only matters for Unix sockets).
pub fn sshd_note() -> String {
    "The forward is a TCP port that only listens on the remote host's loopback (`GatewayPorts` stays `no`), so nothing is needed in the remote \
     sshd_config. `StreamLocalBindUnlink yes` is for Unix-socket forwards and does not apply here. Two options keep the forward honest: \
     `ExitOnForwardFailure yes` makes ssh exit instead of carrying on without the forward when the remote port is already taken (for example by \
     the previous, half-dead connection), and `ServerAliveInterval 30` notices a dead connection so the port is freed quickly. \
     Requires `AllowTcpForwarding` to be enabled on the remote sshd (it is by default)."
        .to_string()
}

// ── the client's configuration ──────────────────────────────────────────────────────────────────────────────────────────────

/// Contents of `~/.config/waitplay/remote.json` on the remote host.
pub fn remote_config_json(port: u16, token: &str) -> String {
    let mut text = serde_json::to_string_pretty(&json!({ "port": port, "token": token })).unwrap_or_default();
    text.push('\n');
    text
}

// ── Claude Code settings on the remote host ─────────────────────────────────────────────────────────────────────────────────

/// The command Claude Code runs for each hook on the remote host.
pub fn remote_hook_command() -> String {
    format!("python3 ~/{} --source claude", REMOTE_CLIENT_REL)
}

/// `{ "hooks": { "<Event>": [ { "matcher": "", "hooks": [ { "type": "command", "command": "..." } ] } ] } }` for the ten events.
pub fn claude_hooks_fragment() -> Value {
    let entry = json!({ "matcher": "", "hooks": [ { "type": "command", "command": remote_hook_command() } ] });
    let mut hooks = Map::new();
    for event in CLAUDE_HOOK_EVENTS {
        hooks.insert(event.to_string(), Value::Array(vec![entry.clone()]));
    }
    json!({ "hooks": Value::Object(hooks) })
}

/// The commands of one entry of an event's list: the nested `hooks[].command`, and the `command` of the flat `{type, command}` shape the
/// Open Island manual setup shows.
fn entry_commands(entry: &Value) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    if let Some(c) = entry.get("command").and_then(Value::as_str) {
        out.push(c);
    }
    if let Some(list) = entry.get("hooks").and_then(Value::as_array) {
        out.extend(list.iter().filter_map(|h| h.get("command").and_then(Value::as_str)));
    }
    out
}

fn is_our_command(command: &str) -> bool {
    command.contains(CLIENT_MARKER)
}

/// Whether `settings` can be merged into without throwing anything of the user's away: an object whose `hooks` (when present) is an object
/// whose event lists are arrays. [`merge_claude_hooks`] replaces what is not; callers that write the file back check this first.
pub fn check_mergeable(settings: &Value) -> Result<(), String> {
    let Some(root) = settings.as_object() else { return Err("settings.json is not a JSON object".into()) };
    match root.get("hooks") {
        None => Ok(()),
        Some(Value::Object(hooks)) => match hooks.iter().find(|(_, v)| !v.is_array()) {
            Some((event, _)) => Err(format!("settings.json: hooks.{} is not a list", event)),
            None => Ok(()),
        },
        Some(_) => Err("settings.json: \"hooks\" is not an object".into()),
    }
}

/// Merges `fragment` (see [`claude_hooks_fragment`]) into Claude Code's `existing` settings, per event: the user's other hooks and every
/// other key stay, an entry whose commands are all present already is not added again (so running it twice changes nothing), and an older
/// Vibe Play command (same client, different command line) is replaced rather than joined by a second one. A non-object `existing` or
/// `hooks`, or an event that is not a list, is replaced by an empty one (see [`check_mergeable`]).
pub fn merge_claude_hooks(existing: Value, fragment: Value) -> Value {
    let mut root = match existing {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let slot = root.entry("hooks").or_insert_with(|| json!({}));
    if !slot.is_object() {
        *slot = json!({});
    }
    let hooks = slot.as_object_mut().expect("just made an object");
    if let Some(new_hooks) = fragment.get("hooks").and_then(Value::as_object) {
        for (event, entries) in new_hooks {
            let cur = hooks.entry(event.clone()).or_insert_with(|| json!([]));
            if !cur.is_array() {
                *cur = json!([]);
            }
            let list = cur.as_array_mut().expect("just made an array");
            let mut stale_removed = false;
            for entry in entries.as_array().into_iter().flatten() {
                let wanted = entry_commands(entry);
                let present = !wanted.is_empty() && wanted.iter().all(|c| list.iter().any(|e| entry_commands(e).contains(c)));
                if present {
                    continue;
                }
                if !stale_removed {
                    strip_our_commands(list);
                    stale_removed = true;
                }
                list.push(entry.clone());
            }
        }
    }
    Value::Object(root)
}

/// Removes every command of ours from an event's entries; an entry that is left without a command goes with them.
/// Returns whether anything was removed.
fn strip_our_commands(list: &mut Vec<Value>) -> bool {
    let before = list.len();
    let mut shrunk_inner = false;
    list.retain_mut(|entry| {
        let Some(obj) = entry.as_object_mut() else { return true };
        // the flat shape is one command: the entry is that command
        if obj.get("command").and_then(Value::as_str).is_some_and(is_our_command) {
            return false;
        }
        if let Some(inner) = obj.get_mut("hooks").and_then(Value::as_array_mut) {
            let n = inner.len();
            inner.retain(|h| !h.get("command").and_then(Value::as_str).is_some_and(is_our_command));
            if inner.len() != n {
                shrunk_inner = true;
                return !inner.is_empty();
            }
        }
        true
    });
    shrunk_inner || list.len() != before
}

/// `existing` without any Vibe Play hook (what `remote-setup --remove` writes back). Empty event lists and a `hooks` that the removal
/// emptied are dropped; everything else is left exactly as it was.
pub fn remove_claude_hooks(existing: Value) -> Value {
    let mut root = match existing {
        Value::Object(m) => m,
        other => return other,
    };
    let mut emptied = false;
    if let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) {
        let events: Vec<String> = hooks.keys().cloned().collect();
        for event in events {
            let Some(list) = hooks.get_mut(&event).and_then(Value::as_array_mut) else { continue };
            if strip_our_commands(list) && list.is_empty() {
                hooks.remove(&event);
                emptied = hooks.is_empty();
            }
        }
    }
    if emptied {
        root.remove("hooks");
    }
    Value::Object(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("wp-remote-core-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn commands(settings: &Value, event: &str) -> Vec<String> {
        settings["hooks"][event].as_array().unwrap().iter().flat_map(|e| entry_commands(e).into_iter().map(str::to_string)).collect()
    }

    #[test]
    fn the_fragment_lists_the_ten_events_in_the_nested_shape() {
        let f = claude_hooks_fragment();
        let hooks = f["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), 10);
        for event in CLAUDE_HOOK_EVENTS {
            assert_eq!(
                hooks[event],
                json!([{ "matcher": "", "hooks": [{ "type": "command", "command": "python3 ~/.local/bin/waitplay-hooks.py --source claude" }] }]),
                "{event}"
            );
        }
        assert_eq!(remote_hook_command(), "python3 ~/.local/bin/waitplay-hooks.py --source claude");
    }

    #[test]
    fn merging_into_nothing_gives_the_fragment() {
        for empty in [json!({}), Value::Null, json!([]), json!({ "hooks": {} })] {
            assert_eq!(merge_claude_hooks(empty, claude_hooks_fragment()), claude_hooks_fragment());
        }
    }

    #[test]
    fn the_users_own_hooks_and_keys_survive() {
        let mine = json!({ "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo mine" }] });
        let existing = json!({ "model": "opus", "permissions": { "allow": ["Bash(ls)"] }, "hooks": { "PreToolUse": [mine.clone()], "Custom": [mine.clone()] } });
        let merged = merge_claude_hooks(existing, claude_hooks_fragment());
        assert_eq!(merged["model"], "opus");
        assert_eq!(merged["permissions"], json!({ "allow": ["Bash(ls)"] }));
        assert_eq!(merged["hooks"]["Custom"], json!([mine.clone()]));
        assert_eq!(commands(&merged, "PreToolUse"), ["echo mine", "python3 ~/.local/bin/waitplay-hooks.py --source claude"]);
        assert_eq!(merged["hooks"]["PreToolUse"][0], mine, "the user's entry keeps its place");
        assert_eq!(merged["hooks"].as_object().unwrap().len(), 11);
    }

    #[test]
    fn running_it_again_changes_nothing() {
        let once = merge_claude_hooks(json!({ "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "echo done" }] }] } }), claude_hooks_fragment());
        let twice = merge_claude_hooks(once.clone(), claude_hooks_fragment());
        assert_eq!(once, twice);
        for event in CLAUDE_HOOK_EVENTS {
            assert_eq!(commands(&twice, event).iter().filter(|c| is_our_command(c)).count(), 1, "{event}");
        }
    }

    #[test]
    fn an_older_command_line_of_ours_is_replaced_not_joined() {
        let old = json!({ "hooks": { "Stop": [
            { "matcher": "", "hooks": [{ "type": "command", "command": "python3 /opt/waitplay-hooks.py --source claude" }, { "type": "command", "command": "echo keep" }] },
            { "type": "command", "command": "python3 /opt/waitplay-hooks.py" }
        ] } });
        let merged = merge_claude_hooks(old, claude_hooks_fragment());
        assert_eq!(commands(&merged, "Stop"), ["echo keep", "python3 ~/.local/bin/waitplay-hooks.py --source claude"]);
    }

    #[test]
    fn the_flat_shape_counts_as_present() {
        let existing = json!({ "hooks": { "Stop": [{ "type": "command", "command": "python3 ~/.local/bin/waitplay-hooks.py --source claude" }] } });
        let merged = merge_claude_hooks(existing.clone(), claude_hooks_fragment());
        assert_eq!(merged["hooks"]["Stop"], existing["hooks"]["Stop"]);
    }

    #[test]
    fn malformed_settings_are_replaced_and_reported_by_the_check() {
        let bad = json!({ "model": "x", "hooks": "nope" });
        assert!(check_mergeable(&bad).unwrap_err().contains("not an object"));
        let merged = merge_claude_hooks(bad, claude_hooks_fragment());
        assert_eq!(merged["model"], "x");
        assert_eq!(merged["hooks"], claude_hooks_fragment()["hooks"]);

        let bad_event = json!({ "hooks": { "Stop": { "oops": true } } });
        assert!(check_mergeable(&bad_event).unwrap_err().contains("hooks.Stop"));
        assert_eq!(commands(&merge_claude_hooks(bad_event, claude_hooks_fragment()), "Stop").len(), 1);

        assert!(check_mergeable(&json!([1])).is_err());
        assert!(check_mergeable(&json!({})).is_ok());
        assert!(check_mergeable(&json!({ "hooks": { "Stop": [] } })).is_ok());
    }

    #[test]
    fn removal_takes_only_our_entries() {
        let mine = json!({ "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo mine" }] });
        let existing = json!({ "model": "opus", "hooks": { "Stop": [mine.clone()] } });
        let merged = merge_claude_hooks(existing.clone(), claude_hooks_fragment());
        let removed = remove_claude_hooks(merged);
        assert_eq!(removed, existing);
        // nothing of ours: nothing changes, not even an empty `hooks` the user had
        let untouched = json!({ "hooks": {} });
        assert_eq!(remove_claude_hooks(untouched.clone()), untouched);
        // only ours: the `hooks` key goes too
        assert_eq!(remove_claude_hooks(merge_claude_hooks(json!({ "a": 1 }), claude_hooks_fragment())), json!({ "a": 1 }));
        assert_eq!(remove_claude_hooks(json!("x")), json!("x"));
    }

    #[test]
    fn ssh_targets_cannot_be_options() {
        for ok in ["user@host", "host", "user@host.example.com", "u-ser@[::1]", "10.0.0.5", "me@a_b"] {
            assert!(validate_ssh_target(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-oProxyCommand=x", "-J host", "user@host;rm", "a b", "a$(x)", "a`x`", "user@host\n", "a|b", "a'b", "a\"b", "a/b", "a\\b"] {
            assert!(validate_ssh_target(bad).is_err(), "{bad:?}");
        }
        assert!(validate_ssh_target(&"a".repeat(256)).is_err());
        assert_eq!(host_of("me@box.example"), "box.example");
        assert_eq!(host_of("box"), "box");
    }

    #[test]
    fn the_ssh_texts_carry_both_ports() {
        let cmd = ssh_command("me@box", 31350, 3150);
        assert!(cmd.starts_with("ssh ") && cmd.ends_with(" me@box"));
        assert!(cmd.contains("-R 127.0.0.1:31350:127.0.0.1:3150"));
        assert!(cmd.contains("ExitOnForwardFailure=yes") && cmd.contains("ServerAliveInterval=30"));
        let snippet = ssh_config_snippet("box", 31350, 3150);
        assert_eq!(snippet.lines().next(), Some("Host box"));
        assert!(snippet.contains("RemoteForward 31350 127.0.0.1:3150"));
        assert!(snippet.contains("ExitOnForwardFailure yes") && snippet.contains("ServerAliveInterval 30"));
        assert!(sshd_note().contains("StreamLocalBindUnlink") && sshd_note().contains("ExitOnForwardFailure"));
    }

    #[test]
    fn the_client_config_is_json_with_port_and_token() {
        let v: Value = serde_json::from_str(&remote_config_json(31350, "abc")).unwrap();
        assert_eq!(v, json!({ "port": 31350, "token": "abc" }));
    }

    #[test]
    fn a_relayed_event_is_flagged_and_names_its_host() {
        let mut d = Map::new();
        d.insert("cwd".into(), json!("/srv/app"));
        let d = mark_event_data_with(d, "box.example", "me");
        assert_eq!(d["remote"], json!(true));
        assert_eq!(d["terminal"], json!("SSH me@box.example"));
        assert_eq!(d["cwd"], json!("/srv/app"));
        // a terminal the hook already named stays; no host: no label
        let mut named = Map::new();
        named.insert("terminal".into(), json!("Conductor"));
        assert_eq!(mark_event_data_with(named, "box", "me")["terminal"], json!("Conductor"));
        assert!(!mark_event_data_with(Map::new(), "", "me").contains_key("terminal"));
        assert_eq!(terminal_label("box", ""), Some("SSH box".into()));
        assert_eq!(terminal_label("b o\nx", "u"), Some("SSH u@box".into()), "only host characters survive");
    }

    #[test]
    fn the_token_is_created_once_persists_and_rotates() {
        let dir = scratch("token");
        assert_eq!(read_remote_token_in(&dir), None);
        let t = ensure_remote_token_in(&dir).unwrap();
        assert_eq!(t.len(), 48);
        assert!(t.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(ensure_remote_token_in(&dir).unwrap(), t, "a second call reads it back");
        assert_eq!(read_remote_token_in(&dir), Some(t.clone()));
        let rotated = rotate_remote_token_in(&dir).unwrap();
        assert_ne!(rotated, t);
        assert_eq!(read_remote_token_in(&dir), Some(rotated));
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["remote-token"], "no temp file is left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_token_file_is_not_a_token() {
        let dir = scratch("damaged");
        for text in ["", "short", "has spaces in it but is long enough to pass the length check", "x\u{0}y"] {
            std::fs::write(dir.join("remote-token"), text).unwrap();
            assert_eq!(read_remote_token_in(&dir), None, "{text:?}");
        }
        assert_eq!(ensure_remote_token_in(&dir).unwrap().len(), 48, "a damaged file is replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn the_token_file_is_owner_only_even_over_a_loose_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("perms");
        std::fs::write(dir.join("remote-token"), "old").unwrap();
        std::fs::set_permissions(dir.join("remote-token"), std::fs::Permissions::from_mode(0o644)).unwrap();
        rotate_remote_token_in(&dir).unwrap();
        assert_eq!(std::fs::metadata(dir.join("remote-token")).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
