//! `waitplay-hook`: every agent integration of Vibe Play in one binary.
//!
//! Hooks (short-lived, read their input, talk to the bridge once, always exit 0, never block the agent):
//!   claude-code <start|tool|tool_done|stop|notify|end|beat>      Claude Code hook (JSON on stdin)
//!   cursor                                        Cursor hooks (hooks.json; JSON on stdin; <start|tool|stop> [a] [b] is the older form)
//!   antigravity <start|tool|stop> [a] [b]         Antigravity IDE hooks
//!   codex-hook                                    Codex hook (hooks.json; JSON on stdin)
//!   codex-notify [codex args...]                  Codex `notify` turn-end hook
//!   statusline                                    Claude Code status line command (keeps its rate-limit numbers for the app)
//!   gemini|qwen|kimi|grok|hermes|factory|codebuddy|zcode|pi|omp   Hook of that agent (JSON on stdin)
//!   qoder (also `droid` for factory)              the same, the Claude Code fork Qoder
//!   opencode-turn <start|end> --session=ID        the OpenCode plugin opens / closes the companion window around a turn
//!   Open Island spelling: `--source <claude|codex|cursor|gemini|...>` instead of the command word
//!   WAITPLAY_SKIP_HOOKS=1 (or OPEN_ISLAND_SKIP_HOOKS / VIBE_ISLAND_SKIP) turns every hook above into a no-op for that process
//! Watchers (long-running):
//!   codex-watch | cline-watch | antigravity-watch | opencode-watch | omp-watch
//! Servers and tools:
//!   mcp                                           MCP server over stdio
//!   simulate                                      25 s end-to-end test mode
//!   codex-test-turn                               simulated Codex turn
//!   popup <show|close>                            show or quit the companion window
//!   setup <install|uninstall|status|list> [agent]  connect or disconnect an agent from the command line (see `setup.rs`)

mod agents;
mod antigravity_watch;
mod gemini;
mod grok;
mod hermes;
mod pi_agent;
mod claude;
mod cline;
mod codex;
mod codex_app_server;
mod codex_rollout;
mod common;
mod cursor;
mod env;
mod ide;
#[cfg(test)]
mod kimi_zcode;
mod mcp;
mod omp;
mod opencode;
mod simulate;
mod setup;
mod skip;
mod statusline;

const USAGE: &str = "Usage: waitplay-hook <command> [args]

Hooks:
  claude-code <start|tool|tool_done|stop|notify|end|beat>
  cursor                   (Cursor hooks.json command; hook JSON on stdin; also <start|tool|stop> [model|tool] [task])
  antigravity <start|tool|stop> [model|tool] [task]
  codex-hook [beat ...]    (Codex hooks.json command; hook JSON on stdin)
  codex-notify [args...]
  statusline
  gemini|qwen|kimi|grok|hermes|factory|droid|codebuddy|zcode|pi|omp|qoder   (hook JSON on stdin; `<agent> beat ...` is its heartbeat helper)
  --source <agent> works in place of the command word (Open Island's spelling); WAITPLAY_SKIP_HOOKS=1 makes every hook a no-op
Watchers:
  codex-watch    antigravity-watch    cline-watch    opencode-watch    omp-watch
  opencode-turn <start|end> --session=ID   (run by the OpenCode plugin around a turn)
Other:
  mcp            MCP server over stdio
  simulate       25 second end-to-end test mode
  codex-test-turn
  popup <show|close>
  setup <install|uninstall|status> [agent] [--hooks-binary PATH] [--home DIR]   |   setup list";

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    source_spelling(&mut args);
    let Some(cmd) = args.first() else {
        eprintln!("{}", USAGE);
        std::process::exit(1);
    };
    let rest = &args[1..];
    let is_hook = matches!(cmd.as_str(), "claude-code" | "cursor" | "antigravity" | "codex-hook" | "codex-notify" | "statusline" | "opencode-turn") || agents::profile(cmd).is_some();
    if is_hook {
        // The release profile aborts on panic, which would fail (and for Claude Code possibly block) the agent. A hook must
        // never do that: whatever goes wrong, leave quietly with success.
        std::panic::set_hook(Box::new(|_| std::process::exit(0)));
        // a wrapper delegating one child away from Vibe Play (Open Island's `HookSkipConfiguration`)
        if cmd != "statusline" && skip::skipped_by_environment() {
            return;
        }
    }
    match cmd.as_str() {
        "setup" => std::process::exit(setup::run(rest)),
        "statusline" => statusline::run(),
        "claude-code" => claude::run(rest),
        "cursor" => cursor::run(rest),
        "antigravity" => ide::run(&ide::ANTIGRAVITY, rest),
        "codex-hook" => codex::run_hook(rest),
        "codex-notify" => codex::run_notify(rest),
        "codex-watch" => codex::run_watch(),
        "codex-test-turn" => codex::run_test_turn(),
        "popup" => std::process::exit(codex::run_popup(rest)),
        "cline-watch" => cline::run_watch(),
        "antigravity-watch" => antigravity_watch::run_watch(),
        "opencode-watch" => opencode::run_watch(),
        "opencode-turn" => opencode::run_turn(rest),
        "omp-watch" => omp::run_watch(),
        "mcp" => mcp::run(),
        "simulate" => simulate::run(),
        "-h" | "--help" | "help" => println!("{}", USAGE),
        other if agents::profile(other).is_some() => agents::run(agents::profile(other).unwrap_or(&agents::PROFILES[0]), rest),
        other => {
            eprintln!("waitplay-hook: unknown command '{}'\n\n{}", other, USAGE);
            std::process::exit(1);
        }
    }
    // Hooks never fail the agent: whatever happened above, exit 0
}

/// Open Island's hooks binary is called as `OpenIslandHooks --source <name>`; this accepts that spelling (`waitplay-hook --source claude`)
/// by turning it into the command word of the same agent.
fn source_spelling(args: &mut Vec<String>) {
    let Some(at) = args.iter().position(|a| a == "--source") else { return };
    // Open Island: a missing or unknown source is a Codex hook (`HookSource(rawValue:) ?? .codex`)
    let source = args.get(at + 1).cloned().unwrap_or_default();
    args.drain(at..=(at + 1).min(args.len() - 1));
    let cmd = match source.as_str() {
        "claude" => "claude-code",
        "cursor" | "antigravity" => source.as_str(),
        other if agents::profile(other).is_some() => other,
        _ => "codex-hook",
    };
    args.insert(0, cmd.to_string());
}
