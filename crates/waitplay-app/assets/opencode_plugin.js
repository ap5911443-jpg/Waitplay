// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
// waitplay-managed: Vibe Play writes and removes this file; edits are lost on the next connect.
// Vibe Play plugin for OpenCode: reports OpenCode's sessions, tools, permission requests and questions to the Vibe Play bridge
// (HTTP on 127.0.0.1, `/events` for state, `/permissions` for the approve / deny / answer round trip with the widget).
// Install: ~/.config/opencode/plugins/waitplay.js (Vibe Play's Connect button writes it).
//
// One file serves both OpenCode plugin APIs:
// - OpenCode 1.x calls `server()` and uses the hooks it returns.
// - OpenCode 2 reads `id` + `setup(ctx)` and ignores `server()`. It runs plugins
//   in a background server and streams `{ type, data }` events instead of the
//   1.x `{ type, properties }` shape, and turns the question tool into a form.
//
// The plugin never throws into OpenCode and never blocks it: with the bridge down (or no token to talk to it) every call is a no-op.
import { appendFileSync, mkdirSync, readFileSync, writeFileSync } from "fs";
import { homedir, tmpdir } from "os";
import { join } from "path";
import { execFileSync, spawn } from "child_process";

// The Vibe Play hook program; the installer replaces the placeholder with its path. It is only used for the two things the bridge
// cannot do from here: opening / closing the companion window around a turn (`waitplay-hook opencode-turn start|end`).
const HOOK = typeof __WAITPLAY_HOOK__ === "string" ? __WAITPLAY_HOOK__ : "";

const AGENT = "opencode";

// Debugging is opt-in: the log holds fragments of the conversation.
const DEBUG_LOG = join(tmpdir(), "waitplay-opencode-debug.log");
function debugLog(msg) {
  if (!process.env.WAITPLAY_OPENCODE_DEBUG) return;
  try { appendFileSync(DEBUG_LOG, `[${new Date().toISOString()}] ${msg}\n`); } catch {}
}

// ---------------------------------------------------------------------------
// Bridge transport
// ---------------------------------------------------------------------------

const BEAT_MS = 5000;
const STALL_MS = 8 * 60 * 1000;
const MAX_BEAT_MS = 6 * 60 * 60 * 1000;
const PERMISSION_WAIT_MS = 5.5 * 60 * 1000;
const PERMISSION_POLL_MS = 250;
// The watcher (`waitplay-hook opencode-watch`) stands down while this file is fresh: the plugin reports every turn itself.
const MARKER_FILE = ".waitplay-opencode-plugin";
const MARKER_EVERY_MS = 15000;

/// State shared by every instance of the plugin in this process (OpenCode 2 loads it once per location, and the module can be
/// evaluated more than once).
function shared() {
  const key = Symbol.for("waitplay.opencode");
  if (!globalThis[key]) {
    globalThis[key] = {
      claimed: new Set(),   // OpenCode 2 event ids already handled
      sessions: new Map(),  // OpenCode 2: raw session id -> { cwd, lastAssistantText, lookedUp }
      tools: new Map(),     // OpenCode 2: "<session>:<call>" -> tool name
      pending: new Map(),   // bridge session -> request held for the widget's answer
      turns: new Map(),     // bridge session -> turn bookkeeping
      parts: new Set(),     // message parts already reported
      models: new Map(),    // raw session id -> model id
      backoffUntil: 0,
      queue: Promise.resolve(),
    };
  }
  return globalThis[key];
}

function bridgePort() {
  const port = parseInt(process.env.BRIDGE_PORT || "", 10);
  return port > 0 && port < 65536 ? port : 3150;
}

/// `<temp>/waitplay`, where the bridge publishes its token and the apps leave their hand-off files. Which temp folder is "the" one
/// differs between runtimes (TMPDIR, TMP, TEMP), so every candidate is tried.
function signalDirs() {
  const dirs = [];
  for (const base of [process.env.TMPDIR, process.env.TMP, process.env.TEMP, tmpdir()]) {
    if (!base) continue;
    const dir = join(base, "waitplay");
    if (!dirs.includes(dir)) dirs.push(dir);
  }
  return dirs;
}

function readSignalFile(name) {
  for (const dir of signalDirs()) {
    try { return readFileSync(join(dir, name), "utf8"); } catch {}
  }
  return null;
}

function findToken() {
  const fromEnv = (process.env.BRIDGE_AUTH_TOKEN || "").trim();
  if (fromEnv) return fromEnv;
  return (readSignalFile(".bridge-token") || "").trim();
}

/// The ON/OFF switch of Vibe Play (`.waitplay-enabled.json`, newest `updatedAt` wins; missing means on).
function isEnabled() {
  let newest = null;
  for (const dir of signalDirs()) {
    try {
      const state = JSON.parse(readFileSync(join(dir, ".waitplay-enabled.json"), "utf8"));
      if (typeof state.enabled !== "boolean") continue;
      const at = Number(state.updatedAt) || 0;
      if (!newest || at > newest.at) newest = { at, enabled: state.enabled };
    } catch {}
  }
  return newest ? newest.enabled : true;
}

/// One request to the bridge. Resolves with the parsed JSON body, or null for anything that went wrong; never rejects.
async function bridge(method, path, body, timeoutMs = 1500) {
  const store = shared();
  if (Date.now() < store.backoffUntil) return null;
  // A request without the right token only counts toward the bridge's failed-authentication limit: do not send it.
  const token = findToken();
  if (!token) return null;
  try {
    const headers = { "x-bridge-token": token };
    if (body !== undefined) headers["Content-Type"] = "application/json";
    const response = await fetch(`http://127.0.0.1:${bridgePort()}${path}`, {
      method,
      headers,
      signal: AbortSignal.timeout(timeoutMs),
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    if (response.status === 401 || response.status === 429) {
      store.backoffUntil = Date.now() + 30000;
      return null;
    }
    if (!response.ok) return null;
    try { return await response.json(); } catch { return {}; }
  } catch {
    // bridge not running: do not hammer it
    store.backoffUntil = Date.now() + 1000;
    return null;
  }
}

/// Session id on the bridge: `opencode-<id>`, short and stable (long ids keep their start and their end), like every other agent.
function bridgeSession(sessionID) {
  const id = String(sessionID || "").replace(/[^A-Za-z0-9]/g, "");
  if (!id) return null;
  if (id.length <= 16) return `opencode-${id}`;
  return `opencode-${id.slice(0, 12)}${id.slice(-4)}`;
}

/// Events go out in the order they happened; the permission round trip runs beside this queue.
function enqueue(task) {
  const store = shared();
  store.queue = store.queue.then(task).catch(() => {});
  return store.queue;
}

function postEvent(key, event, data, model) {
  const body = { agent: AGENT, sessionId: key, event, timestamp: Date.now(), data };
  if (model) body.model = model;
  return bridge("POST", "/events", body);
}

/// Tells the watcher that the plugin is alive: it stands down while this file is fresh.
function startMarker() {
  const write = () => {
    for (const dir of signalDirs()) {
      try {
        mkdirSync(dir, { recursive: true });
        writeFileSync(join(dir, MARKER_FILE), JSON.stringify({ pid: process.pid, at: Date.now() }));
      } catch {}
    }
  };
  write();
  const timer = setInterval(write, MARKER_EVERY_MS);
  if (typeof timer.unref === "function") timer.unref();
  return () => clearInterval(timer);
}

function spawnTurn(action, key, extra = []) {
  if (!HOOK) return;
  try {
    const child = spawn(HOOK, ["opencode-turn", action, `--session=${key}`, ...extra], {
      detached: true,
      stdio: "ignore",
      windowsHide: true,
    });
    child.on("error", () => {});
    child.unref();
  } catch {}
}

// ---------------------------------------------------------------------------
// Terminal environment detection
// ---------------------------------------------------------------------------

const ENV_KEYS = [
  "TERM_PROGRAM", "ITERM_SESSION_ID", "TERM_SESSION_ID",
  "TMUX", "TMUX_PANE", "KITTY_WINDOW_ID",
  "CMUX_WORKSPACE_ID", "CMUX_SURFACE_ID", "CMUX_SOCKET_PATH",
  "ZELLIJ", "ZELLIJ_PANE_ID", "ZELLIJ_SESSION_NAME",
  "REX_SESSION", "REX_BLOCK",
];

function detectTerminalApp(env, tty = null) {
  if (env.OPENCODE_CLIENT === "desktop" && !tty) return "OpenCode.app";
  if (env.ITERM_SESSION_ID && env.TERM_PROGRAM !== "rex") return "iTerm";
  if (env.CMUX_WORKSPACE_ID || env.CMUX_SOCKET_PATH) return "cmux";
  if (env.ZELLIJ != null) return "Zellij";
  if (env.TERM_PROGRAM === "rex") return "Rex";
  if (env.GHOSTTY_RESOURCES_DIR || (env.TERM_PROGRAM || "").toLowerCase().includes("ghostty")) return "Ghostty";
  if (env.TERM_PROGRAM === "Apple_Terminal") return "Terminal";
  if (env.TERM_PROGRAM) return env.TERM_PROGRAM;
  return null;
}

/// The terminal device the agent runs on. `ps` exists on macOS and Linux only; Windows has no tty to report.
function detectTerminalTTY() {
  if (process.platform === "win32") return null;
  try {
    let walkPid = process.pid;
    for (let i = 0; i < 8; i++) {
      const info = execFileSync("ps", ["-o", "tty=,ppid=", "-p", String(walkPid)], { timeout: 1000 })
        .toString()
        .trim();
      const parts = info.split(/\s+/);
      const tty = parts[0];
      const ppid = parseInt(parts[1]);
      if (tty && tty !== "??" && tty !== "?") return tty.startsWith("/") ? tty : `/dev/${tty}`;
      if (!ppid || ppid <= 1) break;
      walkPid = ppid;
    }
  } catch {}
  return null;
}

/// The terminal identifiers Vibe Play's jump-back understands (`termEnv` of an event; the bridge validates every value again).
function termEnvOf(env) {
  const out = {};
  const put = (key, value) => {
    if (typeof value !== "string") return;
    const text = value.trim();
    if (text && !text.startsWith("-") && text.length <= 200 && /^[A-Za-z0-9._\-+/%:@]+$/.test(text)) out[key] = text;
  };
  put("program", env.TERM_PROGRAM);
  put("bundle", env.__CFBundleIdentifier);
  put("tmuxPane", env.TMUX_PANE);
  if (env.TMUX) put("tmuxSocket", env.TMUX.split(",")[0]);
  put("zellijSession", env.ZELLIJ_SESSION_NAME);
  put("zellijPane", env.ZELLIJ_PANE_ID);
  put("weztermPane", env.WEZTERM_PANE);
  if (env.ITERM_SESSION_ID) put("itermSession", env.ITERM_SESSION_ID.split(":").pop());
  put("kittyWindow", env.KITTY_WINDOW_ID);
  put("kittyListen", env.KITTY_LISTEN_ON);
  put("cmuxSurface", env.CMUX_SURFACE_ID);
  put("cmuxWorkspace", env.CMUX_WORKSPACE_ID);
  put("cmuxSocket", env.CMUX_SOCKET_PATH);
  put("emulator", env.TERMINAL_EMULATOR);
  put("wtSession", env.WT_SESSION);
  if (env.WARP_IS_LOCAL_SHELL_SESSION != null) out.warp = "1";
  if (env.CURSOR_TRACE_ID != null) out.cursor = "1";
  put("wslDistro", env.WSL_DISTRO_NAME);
  return out;
}

/// Where the session runs, as the keys the bridge reads from the data of an event. OpenCode 2 runs plugins in the shared
/// background service (`serve --service`), which outlives the client that started it: a pid, tab, pane or TTY there belongs to that
/// first client, not to the session's own terminal. Only the app-level hint is meaningful in that case.
function terminalData(env, tty, sharedService = false) {
  const data = {};
  const app = detectTerminalApp(env, tty);
  if (app === "OpenCode.app") {
    data.terminal = "OpenCode.app";
    return data;
  }
  if (sharedService) return data;
  data.pid = process.pid;
  if (tty) data.tty = tty;
  const termEnv = termEnvOf(env);
  if (Object.keys(termEnv).length > 0) data.termEnv = termEnv;
  return data;
}

// ---------------------------------------------------------------------------
// Hook payloads (the vocabulary of Open Island's `OpenCodeHookPayload`) and what each means for the bridge
// ---------------------------------------------------------------------------

function makeHook(hookEventName, sessionID, cwd, extra = {}) {
  return {
    hook_event_name: hookEventName,
    session_id: sessionID,
    cwd: cwd || "",
    ...extra,
  };
}

function normalizeQuestionOption(option) {
  if (typeof option === "string") {
    return { label: option };
  }
  if (!option || typeof option !== "object") {
    return null;
  }

  const label = option.label || option.text || option.value || option.name;
  if (!label) return null;

  return {
    label: String(label),
    description: option.description || option.hint || option.detail || "",
    allows_freeform: Boolean(option.allowsFreeform || option.allows_freeform),
  };
}

function normalizeQuestion(question, index) {
  if (!question || typeof question !== "object") {
    return null;
  }

  const questionText = question.question || question.title || question.prompt;
  if (!questionText) return null;

  const options = Array.isArray(question.options)
    ? question.options.map(normalizeQuestionOption).filter(Boolean)
    : [];
  if (options.length === 0) return null;

  return {
    question: String(questionText),
    header: question.header || question.label || `Question ${index + 1}`,
    options,
    multi_select: Boolean(question.multiSelect || question.multi_select),
  };
}

/// One line: whitespace collapsed, cut after `limit` characters (`OpenCodeHookPayload.clipped`).
function clipped(value, limit = 110) {
  if (typeof value !== "string") return undefined;
  const collapsed = value.replace(/\s+/g, " ").trim();
  if (!collapsed) return undefined;
  const chars = Array.from(collapsed);
  if (chars.length <= limit) return collapsed;
  return `${chars.slice(0, limit - 1).join("")}…`;
}

/// The folder's own name (`WorkspaceNameResolver.workspaceName`).
function workspaceName(cwd) {
  const parts = String(cwd || "").split(/[\\/]+/).filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : "Workspace";
}

/// The words the widget shows for a hook event (`implicitStartSummary` and the summaries of `handleOpenCodeHook`).
function summaryFor(hook) {
  const workspace = workspaceName(hook.cwd);
  const tool = hook.tool_name;
  switch (hook.hook_event_name) {
    case "SessionStart": return `Started OpenCode session in ${workspace}.`;
    case "SessionEnd": return "OpenCode session ended.";
    case "UserPromptSubmit": {
      const prompt = clipped(hook.prompt);
      return prompt ? `Prompt: ${prompt}` : `OpenCode received a new prompt in ${workspace}.`;
    }
    case "PreToolUse": {
      const running = tool ? `Running ${tool}` : "Running OpenCode tool";
      const preview = clipped(hook.tool_input);
      return preview ? `${running}: ${preview}` : running;
    }
    case "PostToolUse": return tool ? `${tool} finished.` : "OpenCode tool finished.";
    case "PermissionRequest": return hook.permission_description || "OpenCode needs permission to continue.";
    case "QuestionAsked": return questionPrompt(hook).title;
    case "Stop": return hook.last_assistant_message || "OpenCode completed the turn.";
    default: return `OpenCode event in ${workspace}.`;
  }
}

/// `OpenCodeHookPayload.questionPrompt`: what the island asks the user.
function questionPrompt(hook) {
  const items = (hook.questions || [])
    .map((question) => {
      const options = (question.options || [])
        .map((option) => ({
          label: String(option.label || "").trim(),
          description: option.description || "",
        }))
        .filter((option) => option.label);
      const text = String(question.question || "").trim();
      if (!text || options.length === 0) return null;
      return { question: text, header: question.header || "Question", options, multi_select: Boolean(question.multi_select) };
    })
    .filter(Boolean);

  if (items.length > 0) {
    const title = items.length === 1 ? items[0].question : `OpenCode has ${items.length} questions for you.`;
    return { title, questions: items };
  }
  return { title: hook.question_text || "OpenCode has a question for you.", questions: [] };
}

/// The part of a tool's input a person recognises: the command, the file, the address.
function describeInput(value) {
  if (typeof value === "string") return value.slice(0, 200);
  if (!value || typeof value !== "object") return "";
  for (const key of ["command", "file_path", "filePath", "path", "url", "pattern", "query", "description"]) {
    if (typeof value[key] === "string" && value[key].trim()) return value[key].slice(0, 200);
  }
  try {
    return JSON.stringify(value).slice(0, 200);
  } catch {
    return "";
  }
}

function turnOf(key) {
  const store = shared();
  if (!store.turns.has(key)) {
    store.turns.set(key, { open: false, beat: null, lastSeen: 0, since: 0, completedByDenial: false });
    if (store.turns.size > 500) {
      const oldest = store.turns.keys().next().value;
      endTurn(oldest);
      store.turns.delete(oldest);
    }
  }
  return store.turns.get(key);
}

/// Any sign of life from the session: it is not stalled.
function touch(key) {
  if (key) turnOf(key).lastSeen = Date.now();
}

/// While a turn is open the bridge's silence watchdog needs to hear "still going" every few seconds: a long answer or a long tool
/// says nothing in between.
function startBeat(key, turn) {
  stopBeat(turn);
  turn.since = Date.now();
  turn.beat = setInterval(() => {
    const now = Date.now();
    if (!turn.open || now - turn.since > MAX_BEAT_MS || now - turn.lastSeen > STALL_MS) {
      stopBeat(turn);
      return;
    }
    enqueue(() => bridge("POST", "/events", { agent: AGENT, sessionId: key, event: "heartbeat", timestamp: now }));
  }, BEAT_MS);
  if (typeof turn.beat.unref === "function") turn.beat.unref();
}

function stopBeat(turn) {
  if (turn.beat) {
    clearInterval(turn.beat);
    turn.beat = null;
  }
}

function endTurn(key) {
  const turn = shared().turns.get(key);
  if (!turn) return;
  turn.open = false;
  stopBeat(turn);
}

// ---------------------------------------------------------------------------
// Delivery: one hook payload becomes one bridge event
// ---------------------------------------------------------------------------

const NO_PENDING_GATE = new Set(["SessionStart", "SessionEnd"]);

/// `terminal`: where the session runs (see `terminalData`); `defaultCwd`: the folder OpenCode runs in when an event names none;
/// `sharedService`: the plugin lives in OpenCode 2's shared background service.
function makeReporter({ terminal, defaultCwd, sharedService }) {
  const store = shared();

  function dataFor(hook, key, extra) {
    const data = { claudeHook: hook.hook_event_name, ...terminal };
    const cwd = hook.cwd || defaultCwd;
    if (cwd) data.cwd = cwd;
    const summary = hook.summary || summaryFor(hook);
    if (summary) data.summary = summary.slice(0, 300);
    Object.assign(data, extra);
    return data;
  }

  function beginTurn(key, turn) {
    turn.open = true;
    turn.completedByDenial = false;
    turn.lastSeen = Date.now();
    startBeat(key, turn);
    if (isEnabled()) {
      const args = [`--promptTime=${Date.now()}`];
      if (!sharedService) args.push(`--parentPid=${process.pid}`);
      spawnTurn("start", key, args);
    }
  }

  function finishTurn(key, turn) {
    const wasOpen = turn.open;
    endTurn(key);
    if (wasOpen) spawnTurn("end", key);
  }

  /// Sends the event for one hook payload. `hook._reply` marks the replies to a request (they always flow); every other event waits
  /// while the widget holds a request for the session, so an unrelated update cannot clear the card.
  function send(hook) {
    const key = bridgeSession(hook.session_id);
    if (!key) return Promise.resolve();
    const name = hook.hook_event_name;
    if (!hook._reply && !NO_PENDING_GATE.has(name) && store.pending.has(key)) return Promise.resolve();
    const turn = turnOf(key);
    turn.lastSeen = Date.now();
    const model = store.models.get(hook.session_id);

    switch (name) {
      case "SessionStart":
        return enqueue(() => postEvent(key, "session_started", dataFor(hook, key, {}), model));

      case "UserPromptSubmit": {
        const prompt = (hook.prompt || "").slice(0, 100);
        beginTurn(key, turn);
        return enqueue(() => postEvent(key, "task_started", dataFor(hook, key, { prompt, promptTime: Date.now() }), model));
      }

      case "PreToolUse": {
        if (!turn.open) beginTurn(key, turn);
        const extra = { tool: hook.tool_name || undefined, toolPreview: clipped(hook.tool_input, 200) };
        if (hook.call_id) extra.corr = String(hook.call_id).slice(0, 80);
        return enqueue(() => postEvent(key, "task_running", dataFor(hook, key, extra), model));
      }

      case "PostToolUse": {
        // a tool that finishes after the turn ended must not start a new one
        if (!turn.open) return Promise.resolve();
        const extra = { tool: hook.tool_name || undefined };
        return enqueue(() => postEvent(key, "task_running", dataFor(hook, key, extra), model));
      }

      case "Stop": {
        if (turn.completedByDenial) {
          // the island already completed this turn when the user denied; OpenCode's idle report is the same ending
          turn.completedByDenial = false;
          finishTurn(key, turn);
          return Promise.resolve();
        }
        // an idle report for a session that never worked is not a finished task
        if (!turn.open) return Promise.resolve();
        finishTurn(key, turn);
        const extra = { lastMessage: clipped(hook.last_assistant_message, 300) };
        return enqueue(() => postEvent(key, "task_completed", dataFor(hook, key, extra), model));
      }

      case "SessionEnd": {
        finishTurn(key, turn);
        store.turns.delete(key);
        return enqueue(() => postEvent(key, "session_ended", dataFor(hook, key, {}), model));
      }

      default:
        return Promise.resolve();
    }
  }

  function bridgeQuestions(questions) {
    // The island shows at most four questions with one to six options each, and tells questions apart by their text.
    if (questions.length === 0 || questions.length > 4) return null;
    const texts = new Set(questions.map((q) => q.question.slice(0, 300)));
    if (texts.size !== questions.length) return null;
    return questions.map((q) => ({
      question: q.question,
      header: q.header,
      options: q.options.map((option) => ({ label: option.label, description: option.description || "" })),
      multiSelect: Boolean(q.multi_select),
    }));
  }

  /// A permission request or a question: the widget shows it and the user may answer there (the decision goes to `settle`) or in
  /// OpenCode itself (a reply event arrives and `resolveOutside` releases the card). Resolves once the request is shown; the wait
  /// for the answer runs on its own.
  async function ask(hook, settle) {
    const key = bridgeSession(hook.session_id);
    if (!key) return;
    const isQuestion = hook.hook_event_name === "QuestionAsked";
    const turn = turnOf(key);
    turn.lastSeen = Date.now();
    turn.open = true;
    release(key);

    const prompt = isQuestion ? questionPrompt(hook) : null;
    const text = isQuestion ? prompt.title : hook.permission_description || `OpenCode wants to run ${hook.tool_name || "a tool"}`;
    const extra = {
      prompt: text.slice(0, 300),
      tool: hook.tool_name || undefined,
      toolPreview: isQuestion ? undefined : clipped(hook.tool_input, 200),
    };

    let id = null;
    if (settle && isEnabled()) {
      const body = {
        sessionId: key,
        agent: AGENT,
        tool: isQuestion ? "Question" : hook.tool_name || "Tool",
        summary: isQuestion ? text : hook.tool_input || text,
      };
      if (hook.call_id) body.corr = String(hook.call_id).slice(0, 80);
      if (isQuestion) {
        const questions = bridgeQuestions(prompt.questions);
        // a question the island cannot show (no options, too many) stays a question of OpenCode's own
        if (questions) {
          body.kind = "question";
          body.questions = questions;
        }
      }
      if (!isQuestion || body.kind === "question") {
        const created = await bridge("POST", "/permissions", body);
        // `responder`: a widget is listening; otherwise nobody would ever answer
        if (created && created.id && created.responder) id = created.id;
      }
    }

    const wait = id ? { id, cancelled: false, settled: false, questions: isQuestion ? prompt.questions : [] } : null;
    if (wait) store.pending.set(key, wait);
    await enqueue(() => postEvent(key, "waiting_for_input", dataFor(hook, key, extra), store.models.get(hook.session_id)));
    if (wait) void waitForDecision(key, wait, hook, isQuestion, settle);
  }

  async function waitForDecision(key, wait, hook, isQuestion, settle) {
    let decision = null;
    try {
      const began = Date.now();
      let failures = 0;
      while (!wait.cancelled && Date.now() - began < PERMISSION_WAIT_MS) {
        const answer = await bridge("GET", `/permissions/${encodeURIComponent(wait.id)}`, undefined, 800);
        if (!answer) {
          // the bridge is unreachable (or says no): a few more tries, then OpenCode's own prompt is the only one
          if (++failures > 20) break;
          await new Promise((resolve) => setTimeout(resolve, PERMISSION_POLL_MS * 2));
          continue;
        }
        failures = 0;
        if (answer.decision === "pending") {
          await new Promise((resolve) => setTimeout(resolve, PERMISSION_POLL_MS));
          continue;
        }
        decision = answer;
        break;
      }
    } catch {}

    if (store.pending.get(key) === wait) store.pending.delete(key);
    if (wait.cancelled || !decision) return;
    // "ask" (the user wants OpenCode's own prompt) and "gone" (expired, withdrawn) leave everything to OpenCode
    if (decision.decision !== "allow" && decision.decision !== "deny") return;

    wait.settled = true;
    const denied = decision.decision === "deny";
    const toolName = hook.tool_name;
    const turn = turnOf(key);
    try {
      await settle(decision, wait);
    } catch (error) {
      debugLog(`SETTLE FAILED ${wait.id}: ${String(error)}`);
    }

    if (denied) {
      // Open Island completes the session when a permission is denied; so does the island here
      turn.completedByDenial = true;
      finishTurn(key, turn);
      const summary = isQuestion ? "Declined to answer." : "Denied from Vibe Play.";
      await enqueue(() => postEvent(key, "task_completed", {
        claudeHook: "Stop",
        summary,
        ...terminal,
        ...(hook.cwd || defaultCwd ? { cwd: hook.cwd || defaultCwd } : {}),
      }, store.models.get(hook.session_id)));
    } else {
      const summary = isQuestion
        ? "OpenCode's question was answered."
        : toolName ? `Permission approved for ${toolName}.` : "Permission approved.";
      await enqueue(() => postEvent(key, "task_running", {
        claudeHook: "PermissionRequest",
        summary,
        tool: toolName || undefined,
        ...terminal,
        ...(hook.cwd || defaultCwd ? { cwd: hook.cwd || defaultCwd } : {}),
      }, store.models.get(hook.session_id)));
    }
  }

  /// The request was answered (or withdrawn) in OpenCode itself: stop waiting and release the card. Returns true when the island
  /// had no part in it.
  function release(key) {
    const wait = store.pending.get(key);
    if (!wait) return false;
    store.pending.delete(key);
    wait.cancelled = true;
    return !wait.settled;
  }

  return { send, ask, release, dataFor };
}

// ---------------------------------------------------------------------------
// OpenCode 1.x — default-exported `server()` hooks
// ---------------------------------------------------------------------------

let v1Terminal = null;
function v1TerminalData() {
  if (!v1Terminal) {
    v1Terminal = terminalData(process.env, detectTerminalTTY(), false);
  }
  return v1Terminal;
}

async function openCodeV1Plugin({ client, serverUrl, directory, worktree }) {
  const serverPort = serverUrl ? parseInt(serverUrl.port) || 4096 : 4096;
  const internalFetch = client?._client?.getConfig?.()?.fetch || null;
  const defaultCwd = directory || worktree || process.cwd();
  const reporter = makeReporter({ terminal: v1TerminalData(), defaultCwd, sharedService: false });
  const store = shared();
  const msgRoles = new Map();
  const sessionCwd = new Map();
  const sessions = new Map();
  startMarker();

  function getSession(sid) {
    if (!sessions.has(sid)) sessions.set(sid, { lastAssistantText: "" });
    return sessions.get(sid);
  }

  function remember(map, id, value, limit = 500) {
    map.set(id, value);
    if (map.size > limit) map.delete(map.keys().next().value);
  }

  function reportedOnce(id) {
    if (!id) return false;
    if (store.parts.has(id)) return true;
    store.parts.add(id);
    if (store.parts.size > 2000) store.parts.delete(store.parts.values().next().value);
    return false;
  }

  function mapEvent(ev) {
    const t = ev.type;
    const p = ev.properties || {};

    // session.created
    if (t === "session.created" && p.info) {
      const cwd = p.info.directory || "";
      sessionCwd.set(p.info.id, cwd);
      return makeHook("SessionStart", p.info.id, cwd);
    }

    // session.deleted
    if (t === "session.deleted" && p.info) {
      const cwd = sessionCwd.get(p.info.id);
      sessions.delete(p.info.id);
      sessionCwd.delete(p.info.id);
      return makeHook("SessionEnd", p.info.id, cwd);
    }

    // session.updated (archived)
    if (t === "session.updated" && p.info) {
      if (p.info.directory) sessionCwd.set(p.info.id, p.info.directory);
      if (p.info.time?.archived) {
        const cwd = sessionCwd.get(p.info.id);
        sessions.delete(p.info.id);
        sessionCwd.delete(p.info.id);
        return makeHook("SessionEnd", p.info.id, cwd);
      }
      return null;
    }

    // session.status → idle = Stop (busy is ignored; the session itself comes from
    // session.created or from the first event the bridge sees for it)
    if (t === "session.status" && p.sessionID) {
      if (p.status?.type === "idle") {
        const s = getSession(p.sessionID);
        return makeHook("Stop", p.sessionID, sessionCwd.get(p.sessionID), {
          last_assistant_message: s.lastAssistantText || undefined,
        });
      }
      return null;
    }

    // message.updated — track role (and model) for message parts
    if (t === "message.updated" && p.info?.id && p.info?.sessionID) {
      msgRoles.set(p.info.id, { role: p.info.role, sessionID: p.info.sessionID });
      if (msgRoles.size > 200) { msgRoles.delete(msgRoles.keys().next().value); }
      const model = p.info.modelID || p.info.model?.modelID;
      if (model) remember(store.models, p.info.sessionID, String(model));
      return null;
    }

    // message.part.updated — text
    if (t === "message.part.updated" && p.part?.type === "text" && p.part?.messageID) {
      const meta = msgRoles.get(p.part.messageID);
      if (!meta) return null;
      const text = p.part.text || "";
      if (meta.role === "user" && text) {
        // OpenCode's own continuation / compaction prompts are not something the user typed
        if (p.part.synthetic || reportedOnce(p.part.id)) return null;
        return makeHook("UserPromptSubmit", meta.sessionID, sessionCwd.get(meta.sessionID), {
          prompt: text,
        });
      }
      if (meta.role === "assistant" && text) {
        getSession(meta.sessionID).lastAssistantText = text;
      }
      return null;
    }

    // message.part.updated — tool
    if (t === "message.part.updated" && p.part?.type === "tool" && p.part?.sessionID) {
      const st = p.part.state?.status;
      const cwd = sessionCwd.get(p.part.sessionID);
      const toolName = (p.part.tool || "").charAt(0).toUpperCase() + (p.part.tool || "").slice(1);
      if (st === "running" || st === "pending") {
        // a running tool reports its progress with more updates of the same part: once per status is enough
        if (reportedOnce(`${p.part.id || p.part.callID}:${st}`)) return null;
        return makeHook("PreToolUse", p.part.sessionID, cwd, {
          tool_name: toolName,
          tool_input: describeInput(p.part.state?.input),
          call_id: p.part.callID,
        });
      }
      if (st === "completed" || st === "error") {
        if (reportedOnce(`${p.part.id || p.part.callID}:${st}`)) return null;
        return makeHook("PostToolUse", p.part.sessionID, cwd, {
          tool_name: toolName,
        });
      }
      return null;
    }

    // permission.asked
    if (t === "permission.asked" && p.id && p.sessionID) {
      const toolName = (p.permission || "").charAt(0).toUpperCase() + (p.permission || "").slice(1);
      const patterns = p.patterns || [];
      const toolInput = { patterns, metadata: p.metadata };
      if (p.permission === "bash" && patterns.length > 0) {
        toolInput.command = patterns.join(" && ");
      }
      if ((p.permission === "edit" || p.permission === "write") && patterns.length > 0) {
        toolInput.file_path = patterns[0];
      }
      return makeHook("PermissionRequest", p.sessionID, sessionCwd.get(p.sessionID), {
        tool_name: toolName,
        tool_input: describeInput(toolInput),
        permission_id: p.id,
        permission_title: `Allow ${toolName}`,
        permission_description: patterns.length > 0
          ? `OpenCode wants to run ${toolName}: ${patterns[0]}`
          : `OpenCode wants to run ${toolName}`,
        call_id: p.tool?.callID,
        _request_id: p.id,
      });
    }

    // permission.replied
    if (t === "permission.replied" && p.sessionID) {
      return makeHook("PostToolUse", p.sessionID, sessionCwd.get(p.sessionID), { _reply: true });
    }

    // question.asked
    if (t === "question.asked" && p.id && p.sessionID) {
      const questions = Array.isArray(p.questions)
        ? p.questions.map(normalizeQuestion).filter(Boolean)
        : [];
      return makeHook("QuestionAsked", p.sessionID, sessionCwd.get(p.sessionID), {
        question_id: p.id,
        question_text: (p.questions || []).map(q => q.question).join("; ") || "OpenCode has a question",
        questions,
        _request_id: p.id,
      });
    }

    // question.replied / question.rejected
    if ((t === "question.replied" || t === "question.rejected") && p.sessionID) {
      return makeHook("PostToolUse", p.sessionID, sessionCwd.get(p.sessionID), { _reply: true });
    }

    return null;
  }

  async function replyV1(path, body) {
    await internalFetch(new Request(`http://localhost:${serverPort}${path}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    }));
  }

  /// The labels the user picked, one list per question, in the order OpenCode asked them.
  function answersFor(wait, decision) {
    const questions = wait.questions;
    const result = [];
    for (const question of questions) {
      const text = decision.answers?.[question.question.slice(0, 300)]
        ?? (questions.length === 1 ? decision.answer : undefined);
      if (typeof text !== "string" || text === "") return null;
      result.push(question.multi_select ? text.split(", ").filter(Boolean) : [text]);
    }
    return result;
  }

  return {
    "event": async ({ event }) => {
      try {
        debugLog(`EVENT: ${event.type} | props: ${JSON.stringify(event.properties || {}).slice(0, 300)}`);
        const sid = event.properties?.sessionID || event.properties?.info?.id || event.properties?.part?.sessionID;
        touch(bridgeSession(sid));
        const hook = mapEvent(event);
        if (!hook) return;
        debugLog(`MAPPED: ${hook.hook_event_name} sid=${hook.session_id}`);

        const key = bridgeSession(hook.session_id);
        if (hook._reply && key) {
          // answered in OpenCode itself: stop waiting for the widget
          if (reporter.release(key)) hook.summary = "Approval was handled outside Vibe Play.";
        }

        // Permission request — the widget may answer it; the reply goes to OpenCode's own API
        if (hook.hook_event_name === "PermissionRequest") {
          const requestId = hook._request_id;
          await reporter.ask(hook, internalFetch && requestId
            ? async (decision) => {
              const allowed = decision.decision === "allow";
              await replyV1(`/permission/${requestId}/reply`, {
                reply: allowed ? "once" : "reject",
                message: allowed ? undefined : "Denied from Vibe Play.",
              });
            }
            : null);
          return;
        }

        // Question — the widget may answer it
        if (hook.hook_event_name === "QuestionAsked") {
          const requestId = hook._request_id;
          await reporter.ask(hook, internalFetch && requestId
            ? async (decision, wait) => {
              if (decision.decision === "deny") {
                await replyV1(`/question/${requestId}/reject`, {});
                return;
              }
              const answers = answersFor(wait, decision);
              if (answers) await replyV1(`/question/${requestId}/reply`, { answers });
            }
            : null);
          return;
        }

        // Regular events
        await reporter.send(hook);
      } catch {
        // Fail open: if Vibe Play is unavailable, don't block OpenCode
      }
    },

    "shell.env": async (input, output) => {
      output.env.WAITPLAY_ACTIVE = "1";
      for (const v of ENV_KEYS) {
        if (process.env[v]) output.env["_WP_" + v] = process.env[v];
      }
    },
  };
}

// ---------------------------------------------------------------------------
// OpenCode 2 — `id` + `setup(ctx)`
// ---------------------------------------------------------------------------

const V2_TOOL_NAMES = {
  shell: "Bash",
  subagent: "Task",
  webfetch: "WebFetch",
  websearch: "WebSearch",
  external_directory: "External directory",
};

function prettyToolName(name) {
  const raw = String(name || "");
  if (!raw) return "Tool";
  return V2_TOOL_NAMES[raw] || raw.charAt(0).toUpperCase() + raw.slice(1);
}

function claimEvent(state, id) {
  if (!id) return true;
  if (state.claimed.has(id)) return false;
  state.claimed.add(id);
  if (state.claimed.size > 2000) {
    state.claimed.delete(state.claimed.values().next().value);
  }
  return true;
}

function sessionState(state, sessionID) {
  if (!state.sessions.has(sessionID)) {
    state.sessions.set(sessionID, { cwd: "", lastAssistantText: "", lookedUp: false });
    if (state.sessions.size > 500) {
      state.sessions.delete(state.sessions.keys().next().value);
    }
  }
  return state.sessions.get(sessionID);
}

function rememberTool(state, sessionID, callID, name) {
  if (!sessionID || !callID || !name) return;
  state.tools.set(`${sessionID}:${callID}`, name);
  if (state.tools.size > 500) {
    state.tools.delete(state.tools.keys().next().value);
  }
}

function toolNameFor(state, sessionID, callID) {
  return state.tools.get(`${sessionID}:${callID}`) || "Tool";
}

function permissionToolInput(action, resources, metadata) {
  const patterns = Array.isArray(resources) ? resources : [];
  const input = { patterns, metadata };
  if ((action === "shell" || action === "bash") && patterns.length > 0) {
    input.command = patterns.join(" && ");
  }
  if ((action === "edit" || action === "write" || action === "patch") && patterns.length > 0) {
    input.file_path = patterns[0];
  }
  return input;
}

/// The question tool asks through a form: `metadata.kind === "question"`, one
/// field per question. Other forms (MCP elicitation, auth) are not questions the
/// island can answer.
function questionsFromForm(form) {
  if (!form || form.metadata?.kind !== "question" || !Array.isArray(form.fields)) return [];
  return form.fields
    .map((field, index) => {
      const options = (field.options || []).map((option) => ({
        label: String(option.label ?? option.value ?? ""),
        description: option.description || "",
      })).filter((option) => option.label.length > 0);
      return normalizeQuestion({
        question: field.description || field.title || field.key,
        header: field.title || `Question ${index + 1}`,
        options,
        multiSelect: field.type === "multiselect",
      }, index);
    })
    .filter(Boolean);
}

/// Form answers must use option values, not labels. The island reports the
/// selected labels, joined by ", " per question.
function formValueFor(field, text) {
  const options = Array.isArray(field?.options) ? field.options : [];
  const toValue = (label) => {
    const match = options.find((option) => option.label === label || option.value === label);
    return match ? match.value : label;
  };

  if (field?.type === "multiselect") {
    return text.split(", ").map(toValue).filter((value) => value !== "");
  }

  const match = options.find((option) => option.label === text || option.value === text);
  return match ? match.value : text;
}

/// Build the `answer` object for a form from the widget's decision: the answers by question text (what the island asked), or the
/// one answered label when a single question was asked.
function formAnswerFromDecision(form, decision) {
  const fields = Array.isArray(form?.fields) ? form.fields : [];
  if (fields.length === 0) return null;

  const answer = {};
  for (const field of fields) {
    const label = String(field.description || field.title || field.key);
    const text = decision.answers?.[label.slice(0, 300)] ?? (fields.length === 1 ? decision.answer : undefined);
    if (typeof text !== "string" || text.length === 0) continue;
    answer[field.key] = formValueFor(field, text);
  }

  return Object.keys(answer).length > 0 ? answer : null;
}

/// The shared service registers its HTTP endpoint; forms have no plugin API, so
/// answering a question needs that route. Accept the file only when it names
/// this very process.
function serviceEndpoint() {
  try {
    const stateHome = process.env.XDG_STATE_HOME || join(homedir(), ".local", "state");
    const info = JSON.parse(readFileSync(join(stateHome, "opencode", "service.json"), "utf8"));
    if (info?.pid !== process.pid || typeof info.url !== "string") return null;
    return { url: info.url, password: info.password };
  } catch {
    return null;
  }
}

async function formRequest(endpoint, method, path, body) {
  if (!endpoint) return false;
  const headers = { "Content-Type": "application/json" };
  if (endpoint.password) {
    headers.Authorization = "Basic " + Buffer.from(`opencode:${endpoint.password}`).toString("base64");
  }
  try {
    const response = await fetch(new URL(path, endpoint.url), {
      method,
      headers,
      signal: AbortSignal.timeout(10000),
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    if (!response.ok) {
      debugLog(`FORM REQUEST FAILED ${method} ${path} -> ${response.status}`);
    }
    return response.ok;
  } catch (error) {
    debugLog(`FORM REQUEST ERROR ${method} ${path}: ${String(error)}`);
    return false;
  }
}

function replyForm(endpoint, sessionID, formID, answer) {
  return formRequest(
    endpoint,
    "POST",
    `/api/session/${encodeURIComponent(sessionID)}/form/${encodeURIComponent(formID)}/reply`,
    { answer },
  );
}

function cancelForm(endpoint, sessionID, formID) {
  return formRequest(
    endpoint,
    "DELETE",
    `/api/session/${encodeURIComponent(sessionID)}/form/${encodeURIComponent(formID)}`,
  );
}

/// Map one OpenCode 2 event to a hook payload. Returns `{ hook, form?, permissionRequestID? }` or null. No I/O: session lookups
/// happen in the caller.
function mapV2Event(state, event) {
  const type = event?.type;
  const data = event?.data || {};
  const sessionID = data.sessionID || data.form?.sessionID;
  if (!sessionID) return null;

  const session = sessionState(state, sessionID);
  const hook = (hookEventName, extra) => makeHook(hookEventName, sessionID, session.cwd, extra);

  switch (type) {
    case "session.created":
      if (data.location?.directory) session.cwd = data.location.directory;
      return { hook: hook("SessionStart") };

    case "session.moved":
      if (data.location?.directory) session.cwd = data.location.directory;
      return null;

    case "session.renamed":
      return null;

    case "session.deleted":
    case "session.archived": {
      const result = { hook: hook("SessionEnd") };
      state.sessions.delete(sessionID);
      return result;
    }

    // A new user prompt was admitted. Reset the assistant text so Stop only
    // reports this turn.
    case "session.inbox.enqueued": {
      if (data.item?.type !== "user") return null;
      session.lastAssistantText = "";
      const prompt = data.item.payload?.text || "";
      return { hook: hook("UserPromptSubmit", prompt ? { prompt } : {}) };
    }

    case "session.text.ended":
      if (data.text) session.lastAssistantText = data.text;
      return null;

    // Plugins do not receive session.status / session.idle in OpenCode 2, so a
    // finished execution is the turn boundary.
    case "session.execution.succeeded":
    case "session.execution.failed":
    case "session.execution.interrupted":
      return {
        hook: hook("Stop", {
          last_assistant_message: session.lastAssistantText || undefined,
        }),
      };

    // Only this event names the tool; called/success/failed carry the call id.
    case "session.tool.input.started":
      rememberTool(state, sessionID, data.id, prettyToolName(data.name));
      return null;

    case "session.tool.called":
      return {
        hook: hook("PreToolUse", {
          tool_name: toolNameFor(state, sessionID, data.id),
          tool_input: describeInput(data.input),
          call_id: data.id,
        }),
      };

    case "session.tool.success":
    case "session.tool.failed":
      return {
        hook: hook("PostToolUse", {
          tool_name: toolNameFor(state, sessionID, data.id),
        }),
      };

    case "permission.asked": {
      if (!data.id) return null;
      const toolName = prettyToolName(data.action);
      const resources = Array.isArray(data.resources) ? data.resources : [];
      const input = permissionToolInput(data.action, resources, data.metadata);
      return {
        hook: hook("PermissionRequest", {
          tool_name: toolName,
          tool_input: describeInput(input),
          permission_id: data.id,
          permission_title: `Allow ${toolName}`,
          permission_description: resources.length > 0
            ? `OpenCode wants to run ${toolName}: ${resources[0]}`
            : `OpenCode wants to run ${toolName}`,
          _request_id: data.id,
        }),
        permissionRequestID: data.id,
      };
    }

    case "permission.replied":
      return { hook: hook("PostToolUse", { _reply: true }) };

    case "form.created": {
      const form = data.form;
      const questions = questionsFromForm(form);
      if (!form?.id || questions.length === 0) return null;
      const questionText = (form.fields || [])
        .map((field) => field.description || field.title || field.key)
        .filter(Boolean)
        .join("; ");
      return {
        hook: hook("QuestionAsked", {
          question_id: form.id,
          question_text: questionText || form.title || "OpenCode has a question",
          questions,
          _request_id: form.id,
        }),
        form,
      };
    }

    case "form.replied":
    case "form.cancelled":
      return { hook: hook("PostToolUse", { _reply: true }) };

    default:
      return null;
  }
}

function setupOpenCodeV2(ctx) {
  const sharedService = process.argv.includes("serve") && process.argv.includes("--service");
  const tty = sharedService ? null : detectTerminalTTY();
  const reporter = makeReporter({
    terminal: terminalData(process.env, tty, sharedService),
    defaultCwd: sharedService ? "" : process.cwd(),
    sharedService,
  });
  const state = shared();
  const stopMarker = startMarker();
  let endpoint = null;
  // Computed lazily: the shared service may write its registration after the
  // plugin loads, so keep retrying until it names this process.
  function currentEndpoint() {
    if (!endpoint) endpoint = serviceEndpoint();
    return endpoint;
  }

  async function adoptSession(sessionID) {
    const session = sessionState(state, sessionID);
    if (session.cwd || session.lookedUp) return;
    session.lookedUp = true;
    try {
      const response = await ctx.session.get({ sessionID });
      const info = response?.data ?? response;
      if (info?.location?.directory) session.cwd = info.location.directory;
    } catch {
      session.lookedUp = false;
    }
  }

  function settlePermission(requestID, sessionID, decision) {
    const allowed = decision.decision === "allow";
    return ctx.permission
      .reply({
        sessionID,
        requestID,
        decision: allowed ? "once" : "reject",
        ...(allowed ? {} : { message: "Denied from Vibe Play." }),
      })
      .catch((error) => debugLog(`PERMISSION REPLY FAILED ${requestID}: ${String(error)}`));
  }

  async function settleForm(form, decision) {
    const target = currentEndpoint();
    if (!target) return;
    if (decision.decision === "deny") {
      await cancelForm(target, form.sessionID, form.id);
      return;
    }
    const answer = formAnswerFromDecision(form, decision);
    if (!answer) return;
    await replyForm(target, form.sessionID, form.id, answer);
  }

  async function handle(event) {
    if (!claimEvent(state, event?.id)) return;

    try {
      const sessionID = event?.data?.sessionID || event?.data?.form?.sessionID;
      if (sessionID && event.type !== "session.created") await adoptSession(sessionID);
      if (sessionID) touch(bridgeSession(sessionID));

      const mapped = mapV2Event(state, event);
      if (!mapped) return;
      const hook = mapped.hook;

      const rawSessionID = sessionID || "";
      debugLog(`V2 EVENT: ${event.type} ${rawSessionID} id=${event.id} -> ${hook.hook_event_name}`);

      const key = bridgeSession(rawSessionID);
      if (hook._reply && key) {
        // answered in OpenCode itself: stop waiting for the widget
        if (reporter.release(key)) hook.summary = "Approval was handled outside Vibe Play.";
      }

      if (hook.hook_event_name === "PermissionRequest" && mapped.permissionRequestID) {
        const requestID = mapped.permissionRequestID;
        await reporter.ask(hook, (decision) => settlePermission(requestID, rawSessionID, decision));
        return;
      }

      if (hook.hook_event_name === "QuestionAsked" && mapped.form) {
        // Forms have no plugin API. Without the shared service's HTTP endpoint
        // the island cannot answer, so the question stays in the client (the
        // island still shows that OpenCode is waiting).
        const form = mapped.form;
        const canAnswer = Boolean(currentEndpoint());
        if (!canAnswer) debugLog(`QUESTION NOT ANSWERABLE (no endpoint) ${form.id}`);
        await reporter.ask(hook, canAnswer ? (decision) => settleForm(form, decision) : null);
        return;
      }

      await reporter.send(hook);
    } catch (error) {
      // Fail open: if Vibe Play is unavailable, don't block OpenCode
      debugLog(`V2 EVENT ERROR ${event?.type}: ${String(error)}`);
    }
  }

  const controller = new AbortController();
  // setup() is awaited before the plugin counts as loaded, so consume the stream
  // in the background and stop it from the cleanup below. Resubscribe with
  // bounded backoff if the transport closes unexpectedly.
  void (async () => {
    let delay = 1000;
    while (!controller.signal.aborted) {
      try {
        for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
          delay = 1000;
          await handle(event);
        }
      } catch (error) {
        if (controller.signal.aborted) return;
        debugLog(`V2 STREAM ERROR: ${String(error)}`);
      }
      if (controller.signal.aborted) return;
      await new Promise((resolve) => {
        const timer = setTimeout(resolve, delay);
        controller.signal.addEventListener("abort", () => {
          clearTimeout(timer);
          resolve();
        }, { once: true });
      });
      delay = Math.min(delay * 2, 30000);
    }
  })();

  if (typeof ctx.shell?.hook === "function") {
    try {
      const registration = ctx.shell.hook("create.before", (event) => {
        event.env.WAITPLAY_ACTIVE = "1";
        if (sharedService) return;
        for (const key of ENV_KEYS) {
          if (process.env[key]) event.env[`_WP_${key}`] = process.env[key];
        }
      });
      if (registration && typeof registration.catch === "function") {
        registration.catch(() => {});
      }
    } catch {}
  }

  return () => {
    controller.abort();
    stopMarker();
  };
}

export default {
  id: "waitplay",
  setup: setupOpenCodeV2,
  server: openCodeV1Plugin,
};
