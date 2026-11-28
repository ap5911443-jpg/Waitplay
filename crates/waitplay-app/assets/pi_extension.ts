// waitplay-managed: Vibe Play writes and removes this file; edits are lost on the next connect.
// Tells Vibe Play when this Pi session starts, works, waits and finishes, by handing each event to the Vibe Play hook program.
import { spawn } from "node:child_process";

const HOOK: string = __WAITPLAY_HOOK__;

interface Ctx {
  cwd?: string;
  sessionManager?: { getSessionId?: () => string; getSessionFile?: () => string | undefined };
  model?: { provider?: string; id?: string };
}

interface Ev {
  prompt?: string;
  toolName?: string;
  reason?: string;
}

interface Api {
  on(event: string, handler: (event: Ev, ctx: Ctx) => void): void;
}

function report(name: string, ctx: Ctx, extra: Record<string, unknown> = {}): void {
  try {
    const sm = ctx.sessionManager;
    const id = (sm?.getSessionId?.()) || (sm?.getSessionFile?.()) || `${ctx.cwd}:${process.pid}`;
    const model = ctx.model ? [ctx.model.provider, ctx.model.id].filter(Boolean).join("/") : undefined;
    const child = spawn(HOOK, ["pi"], { stdio: ["pipe", "ignore", "ignore"], windowsHide: true });
    child.on("error", () => {});
    if (child.stdin) {
      child.stdin.on("error", () => {});
      child.stdin.end(JSON.stringify({ hook_event_name: name, session_id: String(id), cwd: ctx.cwd || process.cwd(), model, ...extra }));
    }
    child.unref();
  } catch {
    // reporting is best effort: it must never get in the agent's way
  }
}

export default function waitplay(pi: Api): void {
  pi.on("session_start", (_event, ctx) => report("SessionStart", ctx));
  pi.on("before_agent_start", (event, ctx) => report("UserPromptSubmit", ctx, { prompt: event.prompt }));
  pi.on("tool_execution_start", (event, ctx) => report("PreToolUse", ctx, { tool_name: event.toolName }));
  pi.on("tool_execution_end", (event, ctx) => report("PostToolUse", ctx, { tool_name: event.toolName }));
  pi.on("agent_settled", (_event, ctx) => report("Stop", ctx));
  pi.on("session_shutdown", (event, ctx) => {
    // a reload keeps the session alive
    if (event.reason !== "reload") report("SessionEnd", ctx);
  });
}
