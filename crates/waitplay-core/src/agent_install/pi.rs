// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Pi and Oh My Pi: one small extension file per runtime, `~/.pi/agent/extensions/waitplay.ts` and `~/.omp/agent/extensions/waitplay.ts`
//! (Open Island's `PiExtensionInstallationManager`, which writes `open-island.ts` into the same folders).
//!
//! The same template serves both runtimes, as in Open Island: the installer bakes in which runtime it is for (Open Island's
//! `__OPEN_ISLAND_PI_SOURCE__`) and the command that runs the hook program (`waitplay-hook pi` or `waitplay-hook omp`, so a session of
//! either agent is reported as that agent).
//!
//! Differences from Open Island, each deliberate:
//! * "Is the extension current?" is decided by comparing the file with what this installer would write now, not by the manifest's
//!   version number: a template change or a moved Vibe Play is "outdated" at once, with no version to keep in step. The manifest
//!   (`waitplay-<agent>-hooks-install.json` in `~/.pi/agent` / `~/.omp/agent`) is still written and removed next to the extension.
//! * The file is only ever overwritten or removed when it starts with [`PI_MARK`]: a user's own `waitplay.ts` is never touched.
//! * The extension reaches Vibe Play through the hook program (JSON on stdin) instead of Open Island's Unix socket: a hook needs the
//!   bridge's token and the app's turn bookkeeping, and works the same on Windows.

use super::*;

pub(super) const PI_TEMPLATE: &str = include_str!("../../../waitplay-app/assets/pi_extension.ts");
pub(super) const PI_MARK: &str = "// waitplay-managed:";
/// Where the command that runs the hook program goes: a JSON array of strings (program, then its arguments).
pub(super) const PI_HOOK_PLACEHOLDER: &str = "__WAITPLAY_HOOK__";
/// Where the runtime goes (`"pi"` or `"oh-my-pi"`, Open Island's `PiAgentVariant` raw values): a JSON string.
pub(super) const PI_SOURCE_PLACEHOLDER: &str = "__WAITPLAY_PI_SOURCE__";
/// The extension's file name in the runtime's `extensions` folder.
pub const PI_EXTENSION_FILE: &str = "waitplay.ts";

/// (folder in the home directory, Open Island's `PiAgentVariant` raw value) of a runtime this module handles.
fn runtime(id: &str) -> Result<(&'static str, &'static str), String> {
    match id {
        "pi" => Ok((".pi", "pi")),
        "omp" => Ok((".omp", "oh-my-pi")),
        other => Err(format!("{} is not a Pi runtime", other)),
    }
}

/// `PiExtensionInstallationManager.defaultAgentDirectory`: `~/.pi/agent` or `~/.omp/agent`. The install manifest lives here.
pub(super) fn pi_agent_dir(id: &str, home: &Path) -> PathBuf {
    home.join(runtime(id).map(|r| r.0).unwrap_or(".pi")).join("agent")
}

/// `extensionURL`: the file the extension is written to.
pub(super) fn pi_location(id: &str, home: &Path) -> PathBuf {
    pi_agent_dir(id, home).join("extensions").join(PI_EXTENSION_FILE)
}

/// The template with its placeholders filled in. A template without them is rejected, like Open Island's `missingAgentPlaceholder`.
pub(super) fn pi_render(template: &str, command: &[String], id: &str) -> Result<String, String> {
    let (_, source) = runtime(id)?;
    if !template.contains(PI_HOOK_PLACEHOLDER) || !template.contains(PI_SOURCE_PLACEHOLDER) {
        return Err("The bundled Pi extension is missing its agent placeholder.".to_string());
    }
    let command = serde_json::to_string(command).map_err(|e| e.to_string())?;
    let source = serde_json::to_string(source).map_err(|e| e.to_string())?;
    Ok(template.replace(PI_HOOK_PLACEHOLDER, &command).replace(PI_SOURCE_PLACEHOLDER, &source))
}

/// What Vibe Play writes for the runtime when the hook program lives at `exe`. Forward slashes: they work in every shell and in Node.
pub(super) fn pi_source(id: &str, exe: &Path) -> Result<String, String> {
    pi_render(PI_TEMPLATE, &[exe.to_string_lossy().replace('\\', "/"), id.to_string()], id)
}

pub(super) fn pi_install(id: &str, path: &Path, exe: &Path) -> Result<(), String> {
    let source = pi_source(id, exe)?;
    if let Some(existing) = read_text(path)? {
        if !existing.trim_start().starts_with(PI_MARK) {
            return Err(format!("{} already exists and was not written by Vibe Play", path.display()));
        }
    }
    write_bytes(path, source.as_bytes())
}

pub(super) fn pi_remove(path: &Path) -> Result<(), String> {
    match read_text(path)? {
        Some(existing) if existing.trim_start().starts_with(PI_MARK) => std::fs::remove_file(path).map_err(|e| format!("cannot remove {}: {}", path.display(), e)),
        _ => Ok(()),
    }
}

pub(super) fn pi_state(id: &str, path: &Path, exe: &Path) -> State {
    match read_text(path) {
        Ok(None) => State::NotConfigured,
        Ok(Some(text)) if !text.trim_start().starts_with(PI_MARK) => State::Error(format!("{} exists and was not written by Vibe Play", path.display())),
        Ok(Some(text)) => match pi_source(id, exe) {
            Ok(want) if text == want => State::Configured,
            Ok(_) => State::Outdated,
            Err(e) => State::Error(e),
        },
        Err(e) => State::Error(e),
    }
}

/// Is Vibe Play's extension in the runtime's `extensions` folder (`"pi"` or `"omp"`)? Whatever program it points at: the extension
/// is what reports the sessions, so a watcher that follows the same agent steps aside while it is there (see `omp-watch`).
pub fn extension_installed(id: &str, home: &Path) -> bool {
    matches!(read_text(&pi_location(id, home)), Ok(Some(text)) if text.trim_start().starts_with(PI_MARK))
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
        let p = base.join(format!("wp-pi-{}-{}-{}", tag, std::process::id(), n));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    // ── PiIntegrationTests.extensionInstallStatusAndUninstallRoundTrip ──

    #[test]
    fn extension_is_written_refreshed_and_removed_for_both_runtimes() {
        for (id, dir, source) in [("pi", ".pi", "pi"), ("omp", ".omp", "oh-my-pi")] {
            let home = scratch(id);
            let exe = Path::new(EXE);
            let f = home.join(dir).join("agent").join("extensions").join("waitplay.ts");
            assert_eq!(pi_location(id, &home), f, "the folder Open Island installs into");
            assert_eq!(pi_state(id, &f, exe), State::NotConfigured);
            assert!(!extension_installed(id, &home));

            install(id, &home, exe).unwrap();
            assert_eq!(pi_state(id, &f, exe), State::Configured);
            assert!(extension_installed(id, &home));
            assert_eq!(state(id, &home, exe), State::Configured);
            let text = std::fs::read_to_string(&f).unwrap();
            assert!(text.starts_with(PI_MARK));
            assert!(text.contains(&format!("const HOOK: string[] = [\"C:/Program Files/WaitPlay/waitplay-hook.exe\",\"{}\"];", id)), "{}", text);
            assert!(text.contains(&format!("const AGENT_SOURCE: string = \"{}\";", source)), "{}", text);
            assert!(!text.contains(PI_HOOK_PLACEHOLDER) && !text.contains(PI_SOURCE_PLACEHOLDER));
            // the manifest sits in the agent folder, not between the extensions
            let manifest = home.join(dir).join("agent").join(format!("waitplay-{}-hooks-install.json", id));
            assert!(manifest.is_file(), "{}", manifest.display());
            assert!(!f.parent().unwrap().join(format!("waitplay-{}-hooks-install.json", id)).exists());
            assert_eq!(manifest_dirs(id, &home), vec![home.join(dir).join("agent")]);
            assert_eq!(report(id, &home, exe).unwrap().manifest.map(|m| m.hook_command), Some(EXE.to_string()));

            // the user's other extensions stay when ours goes
            let sibling = f.parent().unwrap().join("user-extension.ts");
            std::fs::write(&sibling, "export default () => {};\n").unwrap();
            remove(id, &home).unwrap();
            assert!(!f.exists() && !manifest.exists());
            assert_eq!(state(id, &home, exe), State::NotConfigured);
            assert!(!extension_installed(id, &home));
            assert_eq!(std::fs::read_to_string(&sibling).unwrap(), "export default () => {};\n");
            let _ = std::fs::remove_dir_all(&home);
        }
    }

    // ── PiIntegrationTests.extensionInstallDetectsOutdatedManagedSource ──

    #[test]
    fn a_moved_app_or_an_older_template_is_outdated_until_installed_again() {
        for id in ["pi", "omp"] {
            let home = scratch("outdated");
            let f = pi_location(id, &home);
            install(id, &home, Path::new(EXE)).unwrap();
            assert_eq!(state(id, &home, Path::new(EXE)), State::Configured);
            let moved = Path::new("/old/waitplay-hook");
            assert_eq!(state(id, &home, moved), State::Outdated);
            install(id, &home, moved).unwrap();
            assert_eq!(state(id, &home, moved), State::Configured);
            install(id, &home, Path::new(EXE)).unwrap();
            assert!(!std::fs::read_to_string(&f).unwrap().contains("/old/"));
            assert!(extension_installed(id, &home), "an extension that points elsewhere is still ours");

            // what an earlier Vibe Play wrote (a single program, no runtime) is recognised as ours and brought up to date
            std::fs::write(&f, "// waitplay-managed: older\nconst HOOK: string = \"C:/x/waitplay-hook.exe\";\n").unwrap();
            assert_eq!(state(id, &home, Path::new(EXE)), State::Outdated);
            install(id, &home, Path::new(EXE)).unwrap();
            assert_eq!(state(id, &home, Path::new(EXE)), State::Configured);
            let _ = std::fs::remove_dir_all(&home);
        }
    }

    #[test]
    fn somebody_elses_file_is_neither_overwritten_nor_removed() {
        for id in ["pi", "omp"] {
            let home = scratch("foreign");
            let f = pi_location(id, &home);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, "export default () => {}").unwrap();
            assert!(matches!(state(id, &home, Path::new(EXE)), State::Error(_)));
            assert!(install(id, &home, Path::new(EXE)).is_err());
            assert!(!extension_installed(id, &home));
            remove(id, &home).unwrap();
            assert_eq!(std::fs::read_to_string(&f).unwrap(), "export default () => {}");
            // a file that is not text is left alone too
            std::fs::write(&f, [0xff, 0xfe, 0x00, 0x41]).unwrap();
            assert!(matches!(state(id, &home, Path::new(EXE)), State::Error(_)));
            assert!(install(id, &home, Path::new(EXE)).is_err());
            assert_eq!(std::fs::read(&f).unwrap(), vec![0xff, 0xfe, 0x00, 0x41]);
            let _ = std::fs::remove_dir_all(&home);
        }
    }

    // ── PiIntegrationTests.extensionInstallRejectsSourceWithoutAgentPlaceholder ──

    #[test]
    fn a_template_without_its_placeholders_is_rejected() {
        let command = vec![EXE.to_string(), "pi".to_string()];
        assert_eq!(pi_render("export default () => {};", &command, "pi"), Err("The bundled Pi extension is missing its agent placeholder.".to_string()));
        // both placeholders are needed: a runtime without the hook, or a hook without the runtime, would report nothing useful
        assert!(pi_render("const a = __WAITPLAY_HOOK__;", &command, "pi").is_err());
        assert!(pi_render("const a = __WAITPLAY_PI_SOURCE__;", &command, "pi").is_err());
        assert!(pi_render(PI_TEMPLATE, &command, "gemini").is_err());
        let rendered = pi_render("const a = __WAITPLAY_HOOK__; const b = __WAITPLAY_PI_SOURCE__;", &command, "omp").unwrap();
        assert_eq!(rendered, format!("const a = [\"{}\",\"pi\"]; const b = \"oh-my-pi\";", EXE));
    }

    #[test]
    fn a_hook_path_with_quotes_stays_a_valid_string() {
        let source = pi_source("pi", Path::new(r#"C:\odd "name"\waitplay-hook.exe"#)).unwrap();
        assert!(source.contains(r#"["C:/odd \"name\"/waitplay-hook.exe","pi"]"#), "{}", source);
    }

    // ── PiExtensionEventTests: the installed extension, run by Node against a stand-in for the hook program ──

    /// The `node` on PATH and the arguments that let it import a `.ts` file: type stripping is behind `--experimental-strip-types` from
    /// Node 22.6, and on by default from 22.18 and 23.6. Anything older cannot load the extension, so those tests are skipped.
    fn node_launch_arguments() -> Option<Vec<&'static str>> {
        let out = Command::new("node").arg("--version").output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().trim_start_matches('v').to_string();
        let mut parts = text.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        let (major, minor) = (parts.next()?, parts.next()?);
        if major > 23 || (major == 23 && minor >= 6) || (major == 22 && minor >= 18) {
            Some(Vec::new())
        } else if major == 22 && minor >= 6 || major == 23 {
            Some(vec!["--experimental-strip-types"])
        } else {
            None
        }
    }

    /// The stand-in for `waitplay-hook`: appends the event name its stdin carries (and the whole payload) to a log file.
    const FAKE_HOOK: &str = r#"
import { appendFileSync, readFileSync } from "node:fs";
const input = readFileSync(0, "utf8");
appendFileSync(process.argv[2], input + "\n");
"#;

    const EVENT_HARNESS: &str = r#"
import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const [extensionPath, logPath, completionEvent] = process.argv.slice(2);
process.env.WAITPLAY_HEARTBEAT_INTERVAL_MS = "20";
writeFileSync(logPath, "");

const payloads = () => readFileSync(logPath, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
const names = () => payloads().map((p) => p.hook_event_name);

const extension = await import(`${pathToFileURL(extensionPath).href}?test=${Date.now()}`);
const handlers = new Map();
extension.default({
  on(name, handler) {
    if (handlers.has(name)) throw new Error(`duplicate handler: ${name}`);
    handlers.set(name, handler);
  },
});

const context = {
  cwd: "/tmp/waitplay",
  sessionManager: {
    getSessionId: () => "event-sequence",
    getSessionFile: () => "/tmp/waitplay/session.jsonl",
  },
  model: { provider: "anthropic", id: "claude-sonnet-4" },
};
const emit = (name, event = {}) => handlers.get(name)?.(event, context);
const waitForEvent = async (name, count = 1) => {
  const deadline = Date.now() + 5000;
  while (names().filter((n) => n === name).length < count && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  if (names().filter((n) => n === name).length < count) throw new Error(`did not receive ${name} ${count} time(s)`);
};

emit("session_start");
await waitForEvent("Heartbeat");
emit("before_agent_start", { prompt: "Run the tool" });
emit("tool_execution_start", { toolName: "read", args: { path: "README.md" } });
emit("tool_call", { toolName: "read", input: { path: "README.md" } });
emit("tool_result", { toolName: "read" });
emit("tool_execution_end", { toolName: "read" });
emit("message_end", { message: { role: "assistant", content: [{ type: "text", text: "All " }, { type: "image" }, { type: "text", text: "done" }] } });
emit("message_end", { message: { role: "user", content: "ignored" } });
emit("turn_end");
emit("turn_start");
await waitForEvent("PostToolUse");
const stopCountBeforeCompletion = names().filter((n) => n === "Stop").length;

emit(completionEvent);
emit(completionEvent);
await waitForEvent("Stop");
const shutdownResult = emit("session_shutdown", { reason: "quit" });
const shutdownWasAwaitable = shutdownResult instanceof Promise;
await waitForEvent("SessionEnd");
const heartbeatCountAtShutdown = names().filter((n) => n === "Heartbeat").length;
await new Promise((resolve) => setTimeout(resolve, 150));
const after = payloads();
const heartbeatCountAfterShutdown = after.filter((p) => p.hook_event_name === "Heartbeat").length;
const lastEvent = after[after.length - 1].hook_event_name;

console.log(JSON.stringify({
  payloads: after,
  registered: [...handlers.keys()],
  stopCountBeforeCompletion,
  heartbeatCountAtShutdown,
  heartbeatCountAfterShutdown,
  shutdownWasAwaitable,
  lastEvent,
  activeFlag: process.env.WAITPLAY_ACTIVE,
}));
"#;

    const RELOAD_HARNESS: &str = r#"
import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const [extensionPath, logPath, interval] = process.argv.slice(2);
process.env.WAITPLAY_HEARTBEAT_INTERVAL_MS = interval;
writeFileSync(logPath, "");
const payloads = () => readFileSync(logPath, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
const names = () => payloads().map((p) => p.hook_event_name);

const extension = await import(`${pathToFileURL(extensionPath).href}?test=${Date.now()}`);
const handlers = new Map();
extension.default({ on: (name, handler) => handlers.set(name, handler) });
// no session manager and no model: the id falls back to the folder and the process
const context = { cwd: "/tmp/waitplay" };
handlers.get("session_start")?.({}, context);
await new Promise((resolve) => setTimeout(resolve, 400));
const heartbeatCount = names().filter((n) => n === "Heartbeat").length;
handlers.get("session_shutdown")?.({ reason: "reload" }, context);
await new Promise((resolve) => setTimeout(resolve, 400));
const afterReload = names();
handlers.get("session_shutdown")?.({ reason: "quit" }, context);
await new Promise((resolve) => setTimeout(resolve, 400));
console.log(JSON.stringify({ heartbeatCount, afterReload, afterQuit: payloads(), pid: process.pid }));
"#;

    /// Installs the extension of `id` so that its hook program is `node <fake hook> <log>` and runs `harness` against it.
    fn run_harness(tag: &str, id: &str, harness: &str, args: &[&str]) -> Option<serde_json::Value> {
        let launch = node_launch_arguments()?;
        let root = scratch(tag);
        let log = root.join("events.log");
        std::fs::write(root.join("fake-hook.mjs"), FAKE_HOOK).unwrap();
        std::fs::write(root.join("harness.mjs"), harness).unwrap();
        // the hook program is node itself running the stand-in: the extension passes `[program, ...arguments]` through unchanged
        let command: Vec<String> = ["node".to_string()].into_iter().chain(launch.iter().map(|a| a.to_string())).chain([root.join("fake-hook.mjs").to_string_lossy().replace('\\', "/"), log.to_string_lossy().replace('\\', "/")]).collect();
        let extension = root.join("waitplay.ts");
        std::fs::write(&extension, pi_render(PI_TEMPLATE, &command, id).unwrap()).unwrap();
        let out = Command::new("node")
            .args(&launch)
            .arg(root.join("harness.mjs"))
            .arg(&extension)
            .arg(&log)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "harness failed: {}", String::from_utf8_lossy(&out.stderr));
        let result = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{}: {}", e, String::from_utf8_lossy(&out.stdout)));
        let _ = std::fs::remove_dir_all(&root);
        Some(result)
    }

    fn names_of(v: &serde_json::Value) -> Vec<String> {
        v.as_array().unwrap().iter().map(|e| e.as_str().unwrap_or_else(|| e["hook_event_name"].as_str().unwrap()).to_string()).collect()
    }

    // ── PiExtensionEventTests.emitsCanonicalLifecycleAndHeartbeat ──

    #[test]
    fn the_extension_emits_the_canonical_lifecycle_and_heartbeat() {
        for (id, source, completion, unrelated) in [("pi", "pi", "agent_settled", "session_stop"), ("omp", "oh-my-pi", "session_stop", "agent_settled")] {
            let Some(result) = run_harness("events", id, EVENT_HARNESS, &[completion]) else {
                eprintln!("skipped: needs node >= 22.6 on PATH to load the TypeScript extension");
                return;
            };
            let events = names_of(&result["payloads"]);
            let registered = names_of(&result["registered"]);
            let count = |n: &str| events.iter().filter(|e| *e == n).count();
            assert_eq!(result["stopCountBeforeCompletion"], 0);
            assert_eq!(count("SessionStart"), 1);
            assert_eq!(count("UserPromptSubmit"), 1);
            assert_eq!(count("PreToolUse"), 1);
            assert_eq!(count("PostToolUse"), 1);
            assert_eq!(count("Stop"), 1, "a second completion event of the same turn reports nothing");
            assert_eq!(count("SessionEnd"), 1);
            assert!(count("Heartbeat") > 0);
            assert_eq!(result["heartbeatCountAfterShutdown"], result["heartbeatCountAtShutdown"], "no heartbeat after the session ended");
            assert_eq!(result["lastEvent"], "SessionEnd", "events are delivered in order");
            assert_eq!(result["shutdownWasAwaitable"], false);
            assert_eq!(result["activeFlag"], "1");
            assert!(registered.contains(&completion.to_string()));
            assert!(!registered.contains(&unrelated.to_string()));
            for never in ["turn_end", "agent_end", "tool_call", "tool_result"] {
                assert!(!registered.contains(&never.to_string()), "{}", never);
            }
            // every payload is Open Island's `PiHookPayload`, from the same context
            let payloads = result["payloads"].as_array().unwrap();
            for p in payloads {
                assert_eq!(p["agent"], source);
                assert_eq!(p["session_id"], "event-sequence", "the hook program adds the agent's prefix");
                assert_eq!(p["cwd"], "/tmp/waitplay");
                assert_eq!(p["model"], "anthropic/claude-sonnet-4");
                assert_eq!(p["transcript_path"], "/tmp/waitplay/session.jsonl");
            }
            let find = |n: &str| payloads.iter().find(|p| p["hook_event_name"] == n).unwrap();
            assert_eq!(find("UserPromptSubmit")["prompt"], "Run the tool");
            assert_eq!(find("PreToolUse")["tool_name"], "read");
            assert_eq!(find("PreToolUse")["tool_input"], "{\"path\":\"README.md\"}");
            assert_eq!(find("PostToolUse")["tool_name"], "read");
            assert_eq!(find("Stop")["last_assistant_message"], "All \ndone");
            assert!(find("Heartbeat").get("prompt").is_none());
        }
    }

    // ── PiExtensionEventTests.rejectsIllegalHeartbeatIntervalWithoutStorm ──

    #[test]
    fn an_illegal_heartbeat_interval_falls_back_to_the_default_without_a_storm() {
        for interval in ["abc", "0", "-1", "1.5", "999999999999999999999"] {
            let Some(result) = run_harness("interval", "pi", RELOAD_HARNESS, &[interval]) else {
                eprintln!("skipped: needs node >= 22.6 on PATH to load the TypeScript extension");
                return;
            };
            // 15 s by default: nothing but the session start in 0.4 s
            assert_eq!(result["heartbeatCount"], 0, "{:?}", interval);
        }
    }

    #[test]
    fn a_reload_stops_the_heartbeat_but_keeps_the_session_and_only_a_quit_ends_it() {
        let Some(result) = run_harness("reload", "omp", RELOAD_HARNESS, &["20"]) else {
            eprintln!("skipped: needs node >= 22.6 on PATH to load the TypeScript extension");
            return;
        };
        assert!(result["heartbeatCount"].as_u64().unwrap() > 0, "a legal interval heartbeats");
        let after_reload = names_of(&result["afterReload"]);
        assert!(!after_reload.contains(&"SessionEnd".to_string()), "a reload keeps the session: {:?}", after_reload);
        let reloaded = after_reload.len();
        let after_quit = names_of(&result["afterQuit"]);
        assert_eq!(after_quit.len(), reloaded + 1, "stopped by the reload, the heartbeat stays quiet until the quit: {:?}", after_quit);
        assert_eq!(after_quit.last().map(String::as_str), Some("SessionEnd"));
        // no session manager: the id is the folder and the process; no model and no transcript are simply left out
        let first = &result["afterQuit"][0];
        assert_eq!(first["session_id"], format!("/tmp/waitplay:{}", result["pid"]));
        assert!(first.get("model").is_none() && first.get("transcript_path").is_none());
        assert_eq!(first["agent"], "oh-my-pi");
    }
}
