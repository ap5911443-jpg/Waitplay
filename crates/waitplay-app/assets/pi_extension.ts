// waitplay-managed: Vibe Play writes and removes this file; edits are lost on the next connect.
// Vibe Play extension for Pi and Oh My Pi, adapted from Open Island's open-island-pi.ts (Copyright (C) Octane0411 and contributors, GPL-3.0).
// Installed into ~/.pi/agent/extensions or ~/.omp/agent/extensions. It tells Vibe Play when a session starts, works, finishes and ends by
// handing each runtime event, as one JSON object on stdin, to the Vibe Play hook program (`waitplay-hook pi` / `waitplay-hook omp`).
import { spawn } from "node:child_process";

const HOOK: string[] = __WAITPLAY_HOOK__;
const AGENT_SOURCE: string = __WAITPLAY_PI_SOURCE__;
const DEFAULT_HEARTBEAT_INTERVAL_MS = 15_000;
const MAX_TIMER_INTERVAL_MS = 2_147_483_647;
// a hook program that hangs must not pile up behind the agent
const HOOK_TIMEOUT_MS = 10_000;

function heartbeatIntervalFromEnvironment(value: string | undefined): number {
  if (value === undefined) return DEFAULT_HEARTBEAT_INTERVAL_MS;

  const parsed = Number(value);
  if (
    !Number.isSafeInteger(parsed)
    || parsed <= 0
    || parsed > MAX_TIMER_INTERVAL_MS
  ) {
    return DEFAULT_HEARTBEAT_INTERVAL_MS;
  }

  return parsed;
}

const HEARTBEAT_INTERVAL_MS = heartbeatIntervalFromEnvironment(
  process.env.WAITPLAY_HEARTBEAT_INTERVAL_MS ?? process.env.OPEN_ISLAND_HEARTBEAT_INTERVAL_MS,
);

interface SessionManagerLike {
  getSessionId?: () => string;
  getSessionFile?: () => string | undefined;
}

interface ModelLike {
  provider?: string;
  id?: string;
}

interface ExtensionContextLike {
  cwd: string;
  sessionManager?: SessionManagerLike;
  model?: ModelLike;
}

interface ExtensionEvent {
  prompt?: string;
  toolName?: string;
  args?: unknown;
  reason?: string;
  message?: {
    role?: string;
    content?: unknown;
  };
}

type ExtensionHandler = (event: ExtensionEvent, ctx: ExtensionContextLike) => void | Promise<void>;

interface ExtensionAPICompat {
  on(event: string, handler: ExtensionHandler): void;
}

// The hook program that is still running, if any. Events are delivered in the order they happen: a late heartbeat must never land
// after the end of its session. With nothing running a hook starts at once, so the last event of an exiting agent is still sent.
let inFlight: Promise<void> | undefined;

function runHook(payload: Record<string, unknown>): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  try {
    const child = spawn(HOOK[0], HOOK.slice(1), { stdio: ["pipe", "ignore", "ignore"], windowsHide: true });
    const timer = setTimeout(() => child.kill(), HOOK_TIMEOUT_MS);
    timer.unref();
    const done = () => {
      clearTimeout(timer);
      resolve();
    };
    child.once("error", done);
    child.once("close", done);
    child.unref();
    if (child.stdin) {
      child.stdin.on("error", () => {});
      child.stdin.end(JSON.stringify(payload));
    }
  } catch {
    // reporting is best effort: it must never get in the agent's way
    resolve();
  }
  return promise;
}

function sendToHook(payload: Record<string, unknown>): Promise<void> {
  const delivery: Promise<void> = (inFlight ? inFlight.then(() => runHook(payload)) : runHook(payload)).then(() => {
    if (inFlight === delivery) inFlight = undefined;
  });
  inFlight = delivery;
  return delivery;
}

function textContent(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  const texts: string[] = [];
  for (const part of content) {
    if (
      part !== null
      && typeof part === "object"
      && "type" in part
      && part.type === "text"
      && "text" in part
      && typeof part.text === "string"
    ) {
      texts.push(part.text);
    }
  }
  return texts.join("\n").trim();
}

function safeJSON(value: unknown): string | undefined {
  try {
    const encoded = JSON.stringify(value);
    return encoded.length > 500 ? `${encoded.slice(0, 499)}…` : encoded;
  } catch {
    return undefined;
  }
}

export default function waitplayPiExtension(pi: ExtensionAPICompat) {
  let lastAssistantMessage = "";
  let stopSent = false;
  let heartbeatTimer: NodeJS.Timeout | undefined;

  // The terminal (app, tab, tty) is read by the hook program from its own environment, which is the agent's.
  function contextFields(ctx: ExtensionContextLike): Record<string, unknown> {
    const sessionManager = ctx.sessionManager;
    const rawID = sessionManager?.getSessionId?.()
      || sessionManager?.getSessionFile?.()
      || `${ctx.cwd}:${process.pid}`;
    const model = ctx.model
      ? [ctx.model.provider, ctx.model.id].filter(Boolean).join("/")
      : undefined;
    return {
      agent: AGENT_SOURCE,
      session_id: String(rawID),
      cwd: ctx.cwd || process.cwd(),
      model,
      transcript_path: sessionManager?.getSessionFile?.(),
    };
  }

  function send(
    eventName: string,
    ctx: ExtensionContextLike,
    extra: Record<string, unknown> = {},
  ): Promise<void> {
    return sendToHook({
      hook_event_name: eventName,
      ...contextFields(ctx),
      ...extra,
    });
  }

  function stopHeartbeat(): void {
    if (heartbeatTimer === undefined) return;
    clearInterval(heartbeatTimer);
    heartbeatTimer = undefined;
  }

  function startHeartbeat(ctx: ExtensionContextLike): void {
    stopHeartbeat();
    heartbeatTimer = setInterval(() => {
      // a hook still running means events are flowing: that is liveness enough, and nothing queues up behind a slow one
      if (inFlight === undefined) void send("Heartbeat", ctx);
    }, HEARTBEAT_INTERVAL_MS);
    heartbeatTimer.unref();
  }

  function sendStop(ctx: ExtensionContextLike): Promise<void> {
    if (stopSent) return Promise.resolve();
    stopSent = true;
    return send("Stop", ctx, {
      last_assistant_message: lastAssistantMessage || undefined,
    });
  }

  pi.on("session_start", (_event, ctx) => {
    lastAssistantMessage = "";
    stopSent = false;
    void send("SessionStart", ctx);
    startHeartbeat(ctx);
  });

  pi.on("before_agent_start", (event, ctx) => {
    lastAssistantMessage = "";
    stopSent = false;
    void send("UserPromptSubmit", ctx, { prompt: event.prompt });
    // commands the agent spawns can tell that Vibe Play is tracking the session
    process.env.WAITPLAY_ACTIVE = "1";
    process.env.OPEN_ISLAND_ACTIVE = "1";
  });

  pi.on("agent_start", () => {
    stopSent = false;
  });

  pi.on("tool_execution_start", (event, ctx) => {
    void send("PreToolUse", ctx, {
      tool_name: event.toolName,
      tool_input: safeJSON(event.args),
    });
  });

  pi.on("tool_execution_end", (event, ctx) => {
    void send("PostToolUse", ctx, { tool_name: event.toolName });
  });

  pi.on("message_end", (event) => {
    if (event.message?.role !== "assistant") return;
    const text = textContent(event.message.content);
    if (text) lastAssistantMessage = text;
  });

  // Oh My Pi and Pi name the end of a turn differently
  if (AGENT_SOURCE === "oh-my-pi") {
    pi.on("session_stop", (_event, ctx) => sendStop(ctx));
  } else {
    pi.on("agent_settled", (_event, ctx) => sendStop(ctx));
  }

  pi.on("session_shutdown", (event, ctx) => {
    stopHeartbeat();
    // a reload keeps the session alive: it starts again right away
    if (event.reason === "reload") return;
    void send("SessionEnd", ctx);
  });
}
