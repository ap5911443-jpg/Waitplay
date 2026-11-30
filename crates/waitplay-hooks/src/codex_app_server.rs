// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The Codex desktop app's own program speaks JSON-RPC over stdio (`codex app-server --listen stdio://`, one JSON object per line).
//! Port of Open Island's `CodexAppServer` (the client and its protocol models) and `CodexAppServerCoordinator` (what a notification
//! means for a session): while Codex.app runs, the watcher starts that program from inside the app bundle, asks it which threads are
//! loaded and follows `thread/status/changed`, `turn/started`, `turn/completed` and `thread/closed`.
//!
//! The server only reports (waiting on approval, waiting on input, working, idle). Open Island answers approvals through the hook,
//! never through this connection, and so does Vibe Play (see `codex.rs`, `PermissionRequest`).

use serde_json::{json, Map, Value};
use std::collections::{HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// A line longer than this is dropped (a runaway producer must not grow the buffer without bound).
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// App-server calls normally finish in tens of milliseconds; a call that takes longer than this means codex is wedged.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

// ── protocol models ───────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadStatusKind {
    NotLoaded,
    Idle,
    SystemError,
    Active,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadStatus {
    pub kind: ThreadStatusKind,
    /// Only present when the thread is active.
    pub active_flags: Vec<String>,
}

impl ThreadStatus {
    pub fn is_waiting_on_approval(&self) -> bool {
        self.active_flags.iter().any(|f| f == "waitingOnApproval")
    }

    pub fn is_waiting_on_user_input(&self) -> bool {
        self.active_flags.iter().any(|f| f == "waitingOnUserInput")
    }

    fn from_value(v: &Value) -> Option<ThreadStatus> {
        let kind = match v.get("type")?.as_str()? {
            "notLoaded" => ThreadStatusKind::NotLoaded,
            "idle" => ThreadStatusKind::Idle,
            "systemError" => ThreadStatusKind::SystemError,
            "active" => ThreadStatusKind::Active,
            _ => return None,
        };
        let active_flags = v.get("activeFlags").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
        Some(ThreadStatus { kind, active_flags })
    }
}

/// A Codex thread as the app-server reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct Thread {
    pub id: String,
    pub cwd: String,
    pub name: Option<String>,
    pub preview: String,
    pub ephemeral: bool,
    pub path: Option<String>,
    pub status: ThreadStatus,
    /// `cli`, `vscode`, `app-server`, `codex-exec`; anything else is `unknown`.
    pub source: String,
}

impl Thread {
    pub fn from_value(v: &Value) -> Option<Thread> {
        let text = |k: &str| v.get(k).and_then(Value::as_str);
        let source = match text("source") {
            Some(s @ ("cli" | "vscode" | "app-server" | "codex-exec")) => s.to_string(),
            _ => "unknown".to_string(),
        };
        Some(Thread {
            id: text("id")?.to_string(),
            cwd: text("cwd")?.to_string(),
            name: text("name").map(str::to_string),
            preview: text("preview").unwrap_or("").to_string(),
            ephemeral: v.get("ephemeral").and_then(Value::as_bool).unwrap_or(false),
            path: text("path").map(str::to_string),
            status: ThreadStatus::from_value(v.get("status")?)?,
            source,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStatus {
    Completed,
    Interrupted,
    Failed,
    InProgress,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    pub id: String,
    pub status: TurnStatus,
}

impl Turn {
    fn from_value(v: &Value) -> Option<Turn> {
        let status = match v.get("status")?.as_str()? {
            "completed" => TurnStatus::Completed,
            "interrupted" => TurnStatus::Interrupted,
            "failed" => TurnStatus::Failed,
            "inProgress" => TurnStatus::InProgress,
            _ => return None,
        };
        Some(Turn { id: v.get("id")?.as_str()?.to_string(), status })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Notification {
    ThreadStarted(Thread),
    ThreadStatusChanged { thread_id: String, status: ThreadStatus },
    ThreadClosed { thread_id: String },
    ThreadNameUpdated { thread_id: String, name: Option<String> },
    TurnStarted { thread_id: String, turn: Turn },
    TurnCompleted { thread_id: String, turn: Turn },
    Unknown { method: String },
}

fn decode_notification(method: &str, params: &Value) -> Notification {
    let thread_id = || params.get("threadId").and_then(Value::as_str).map(str::to_string);
    let decoded = match method {
        "thread/started" => params.get("thread").and_then(Thread::from_value).map(Notification::ThreadStarted),
        "thread/status/changed" => match (thread_id(), params.get("status").and_then(ThreadStatus::from_value)) {
            (Some(thread_id), Some(status)) => Some(Notification::ThreadStatusChanged { thread_id, status }),
            _ => None,
        },
        "thread/closed" => thread_id().map(|thread_id| Notification::ThreadClosed { thread_id }),
        "thread/name/updated" => thread_id().map(|thread_id| Notification::ThreadNameUpdated { thread_id, name: params.get("name").and_then(Value::as_str).map(str::to_string) }),
        "turn/started" => match (thread_id(), params.get("turn").and_then(Turn::from_value)) {
            (Some(thread_id), Some(turn)) => Some(Notification::TurnStarted { thread_id, turn }),
            _ => None,
        },
        "turn/completed" => match (thread_id(), params.get("turn").and_then(Turn::from_value)) {
            (Some(thread_id), Some(turn)) => Some(Notification::TurnCompleted { thread_id, turn }),
            _ => None,
        },
        _ => return Notification::Unknown { method: method.to_string() },
    };
    // a known method with parameters we cannot read is dropped, like a failed decode in Open Island
    decoded.unwrap_or(Notification::Unknown { method: method.to_string() })
}

// ── transport ─────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    NotConnected,
    Disconnected,
    Rpc(String),
    Timeout,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotConnected => write!(f, "Codex app-server is not connected."),
            Error::Disconnected => write!(f, "Codex app-server connection was lost."),
            Error::Rpc(m) => write!(f, "Codex app-server error: {}", m),
            Error::Timeout => write!(f, "Codex app-server request timed out."),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Incoming {
    Response { id: i64, result: Result<Value, String> },
    Notification(Notification),
}

/// The newline-delimited framing: bytes in, complete decoded messages out, a partial last line kept for the next bytes.
#[derive(Default)]
pub struct LineBuffer {
    buf: Vec<u8>,
}

impl LineBuffer {
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn push(&mut self, data: &[u8]) -> Vec<Incoming> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        let mut start = 0;
        while let Some(i) = self.buf[start..].iter().position(|b| *b == b'\n') {
            let line = &self.buf[start..start + i];
            start += i + 1;
            if line.is_empty() {
                continue;
            }
            let Ok(Value::Object(json)) = serde_json::from_slice::<Value>(line) else { continue };
            if let Some(id) = json.get("id").and_then(Value::as_i64) {
                out.push(Incoming::Response { id, result: response_result(&json) });
            } else if let Some(method) = json.get("method").and_then(Value::as_str) {
                if let Some(params) = json.get("params") {
                    out.push(Incoming::Notification(decode_notification(method, params)));
                }
            }
        }
        // one drain for the whole burst: trimming per line would make a burst quadratic
        self.buf.drain(..start);
        if self.buf.len() > MAX_LINE_BYTES {
            // Drop the runaway prefix; the connection stays up so the next well-framed line still has a chance.
            self.buf.clear();
        }
        out
    }
}

fn response_result(json: &Map<String, Value>) -> Result<Value, String> {
    if let Some(error) = json.get("error").and_then(Value::as_object) {
        return Err(error.get("message").and_then(Value::as_str).unwrap_or("Unknown error").to_string());
    }
    Ok(json.get("result").cloned().unwrap_or_else(|| json!({})))
}

/// A JSON-RPC client on the standard streams of a child (or of anything that talks the same way).
pub struct Client {
    child: Option<Child>,
    stdin: Option<Box<dyn Write + Send>>,
    chunks: Receiver<Vec<u8>>,
    buffer: LineBuffer,
    next_id: i64,
    notifications: VecDeque<Notification>,
    pub request_timeout: Duration,
}

/// The program inside a desktop bundle: the nested CLI app of newer builds, else `Contents/Resources/codex`. Never the CLI on `PATH`.
pub fn executable_in_bundle(bundle: &Path, is_executable: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    ["Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex", "Contents/Resources/codex"].iter().map(|rel| bundle.join(rel)).find(|p| is_executable(p))
}

fn is_executable_file(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Where the desktop app keeps its own Codex program on this system; `None` when Codex.app is not installed in a place we know.
/// macOS: the bundle in `/Applications` or `~/Applications`. Windows: the per-user install and the store package (best effort: the
/// package folder is only readable by some accounts).
pub fn desktop_executable() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut bundles = vec![PathBuf::from("/Applications/Codex.app")];
        bundles.extend(home.map(|h| h.join("Applications").join("Codex.app")));
        bundles.iter().find_map(|b| executable_in_bundle(b, &is_executable_file))
    }
    #[cfg(windows)]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            for dir in ["Codex", "codex"] {
                candidates.push(local.join("Programs").join(dir).join("resources").join("codex.exe"));
            }
        }
        for root in [std::env::var_os("ProgramFiles"), Some("C:\\Program Files".into())].into_iter().flatten() {
            let packages = PathBuf::from(root).join("WindowsApps");
            if let Ok(entries) = std::fs::read_dir(&packages) {
                for e in entries.flatten() {
                    if e.file_name().to_string_lossy().to_lowercase().starts_with("openai.codex") {
                        candidates.push(e.path().join("app").join("resources").join("codex.exe"));
                        candidates.push(e.path().join("resources").join("codex.exe"));
                    }
                }
            }
        }
        candidates.into_iter().find(|p| is_executable_file(p))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

impl Client {
    /// Starts `codex app-server --listen stdio://` from `program` and performs the `initialize` handshake.
    pub fn start(program: &Path) -> Result<Client, Error> {
        let mut cmd = Command::new(program);
        cmd.args(["app-server", "--listen", "stdio://"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn().map_err(|_| Error::NotConnected)?;
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let (Some(mut stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else { return Err(Error::NotConnected) };
        let _ = std::thread::Builder::new().name("wp-codex-appserver".into()).spawn(move || {
            let mut chunk = vec![0u8; 64 * 1024];
            while let Ok(n) = stdout.read(&mut chunk) {
                if n == 0 || tx.send(chunk[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        // drain stderr so a full pipe cannot block the child
        if let Some(mut stderr) = child.stderr.take() {
            let _ = std::thread::Builder::new().name("wp-codex-appserver-err".into()).spawn(move || {
                let mut sink = [0u8; 4096];
                while matches!(stderr.read(&mut sink), Ok(n) if n > 0) {}
            });
        }
        let mut client = Client::with_streams(Box::new(stdin), rx);
        client.child = Some(child);
        client.request("initialize", json!({ "clientInfo": { "name": "VibePlay", "version": env!("CARGO_PKG_VERSION") } }))?;
        Ok(client)
    }

    /// A client on any pair of streams (the tests drive it without a child).
    pub fn with_streams(stdin: Box<dyn Write + Send>, chunks: Receiver<Vec<u8>>) -> Client {
        Client { child: None, stdin: Some(stdin), chunks, buffer: LineBuffer::default(), next_id: 1, notifications: VecDeque::new(), request_timeout: REQUEST_TIMEOUT }
    }

    pub fn is_running(&mut self) -> bool {
        match &mut self.child {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => self.stdin.is_some(),
        }
    }

    pub fn stop(&mut self) {
        self.stdin = None;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Reads whatever the server has said so far; the notifications queue up, the responses of nobody are dropped.
    pub fn poll_notifications(&mut self) -> Vec<Notification> {
        while let Ok(chunk) = self.chunks.try_recv() {
            self.absorb(&chunk, None);
        }
        self.notifications.drain(..).collect()
    }

    fn absorb(&mut self, chunk: &[u8], want: Option<i64>) -> Option<Result<Value, String>> {
        let mut found = None;
        for incoming in self.buffer.push(chunk) {
            match incoming {
                Incoming::Response { id, result } if Some(id) == want => found = Some(result),
                Incoming::Response { .. } => {}
                Incoming::Notification(n) => self.notifications.push_back(n),
            }
        }
        found
    }

    /// One request and its answer; notifications that arrive meanwhile are kept for [`Client::poll_notifications`].
    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_vec(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).map_err(|_| Error::NotConnected)?;
        line.push(b'\n');
        let stdin = self.stdin.as_mut().ok_or(Error::NotConnected)?;
        stdin.write_all(&line).and_then(|()| stdin.flush()).map_err(|_| Error::Disconnected)?;
        let deadline = Instant::now() + self.request_timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.chunks.recv_timeout(left) {
                Ok(chunk) => {
                    if let Some(result) = self.absorb(&chunk, Some(id)) {
                        return result.map_err(Error::Rpc);
                    }
                }
                Err(RecvTimeoutError::Timeout) => return Err(Error::Timeout),
                Err(RecvTimeoutError::Disconnected) => return Err(Error::Disconnected),
            }
        }
    }

    /// The threads the server has loaded (`thread/loaded/list`, paged, then `thread/read` for each id without its turn history).
    pub fn list_loaded_threads(&mut self) -> Result<Vec<Thread>, Error> {
        let mut threads = Vec::new();
        let mut cursor: Option<String> = None;
        let mut visited: HashSet<String> = HashSet::new();
        loop {
            let data = self.request("thread/loaded/list", json!({ "cursor": cursor }))?;
            let page = decode_loaded_thread_list(&data).ok_or_else(|| Error::Rpc("Missing thread list".into()))?;
            threads.extend(page.threads);
            for id in page.ids {
                // a thread may unload between listing and reading it
                let result = match self.request("thread/read", json!({ "threadId": id, "includeTurns": false })) {
                    Ok(r) => r,
                    Err(Error::Rpc(_)) => continue,
                    Err(e) => return Err(e),
                };
                if let Some(thread) = result.get("thread").and_then(Thread::from_value) {
                    threads.push(thread);
                }
            }
            cursor = page.next_cursor;
            if let Some(c) = &cursor {
                if !visited.insert(c.clone()) {
                    break;
                }
            }
            if cursor.is_none() {
                break;
            }
        }
        Ok(threads)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct LoadedThreadPage {
    pub ids: Vec<String>,
    pub threads: Vec<Thread>,
    pub next_cursor: Option<String>,
}

/// `{"data": ["id", ...], "nextCursor": ...}`; older servers returned whole thread objects (`data` or `threads`) instead of ids.
pub fn decode_loaded_thread_list(v: &Value) -> Option<LoadedThreadPage> {
    if let Some(data) = v.get("data").and_then(Value::as_array) {
        if data.iter().all(Value::is_string) {
            return Some(LoadedThreadPage {
                ids: data.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                threads: Vec::new(),
                next_cursor: v.get("nextCursor").and_then(Value::as_str).map(str::to_string),
            });
        }
    }
    decode_thread_list(v).map(|threads| LoadedThreadPage { ids: Vec::new(), threads, next_cursor: None })
}

/// The threads of a `thread/list` answer (`data`, or `threads` in older servers).
pub fn decode_thread_list(v: &Value) -> Option<Vec<Thread>> {
    let list = v.get("data").and_then(Value::as_array).or_else(|| v.get("threads").and_then(Value::as_array))?;
    Some(list.iter().filter_map(Thread::from_value).collect())
}

// ── what a notification means for a session ────────────────────────────────────────────────────────────────────────────

/// What the coordinator tells the island about a thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// A thread nobody tracks yet.
    Started { thread: Thread },
    Waiting { thread_id: String, prompt: String },
    Running { thread_id: String },
    /// A turn ended; `failed` when it did not end well.
    TurnDone { thread_id: String, summary: String, failed: bool },
    /// The thread is closed: the session is over.
    Closed { thread_id: String },
}

/// Port of `CodexAppServerCoordinator.handleNotification`. `tracked` says whether a session already exists for a thread id (a thread
/// that is tracked is never announced again: that would wipe what its hooks and rollout told); `was_active` whether a turn was open,
/// so an `idle` status of a thread that never ran does not count as a finished turn.
pub fn updates_for(notification: &Notification, tracked: &dyn Fn(&str) -> bool, was_active: &dyn Fn(&str) -> bool) -> Vec<Update> {
    match notification {
        Notification::ThreadStarted(thread) => {
            if thread.ephemeral || tracked(&thread.id) {
                Vec::new()
            } else {
                vec![Update::Started { thread: thread.clone() }]
            }
        }
        Notification::ThreadStatusChanged { thread_id, status } => match status.kind {
            ThreadStatusKind::Active => {
                if status.is_waiting_on_approval() {
                    vec![Update::Waiting { thread_id: thread_id.clone(), prompt: "Codex is waiting for approval.".into() }]
                } else if status.is_waiting_on_user_input() {
                    vec![Update::Waiting { thread_id: thread_id.clone(), prompt: "Codex is waiting for input.".into() }]
                } else {
                    vec![Update::Running { thread_id: thread_id.clone() }]
                }
            }
            // Idle means "between turns" in the same thread: the thread is still open. Only `thread/closed` ends a session.
            ThreadStatusKind::Idle if was_active(thread_id) => vec![Update::TurnDone { thread_id: thread_id.clone(), summary: "Idle.".into(), failed: false }],
            // Quota limits and other hard failures can leave the thread in systemError without a turn/completed notification: finish
            // the turn so the island does not stay stuck on "working".
            ThreadStatusKind::SystemError if was_active(thread_id) => vec![Update::TurnDone { thread_id: thread_id.clone(), summary: "Turn failed.".into(), failed: true }],
            _ => Vec::new(),
        },
        Notification::ThreadClosed { thread_id } => vec![Update::Closed { thread_id: thread_id.clone() }],
        // titles have no place to go and must not clobber a running or waiting state
        Notification::ThreadNameUpdated { .. } => Vec::new(),
        Notification::TurnStarted { thread_id, .. } => vec![Update::Running { thread_id: thread_id.clone() }],
        // A turn completing does not end the thread: the user can send another message. `thread/closed` is the authoritative end.
        Notification::TurnCompleted { thread_id, turn } => {
            let (summary, failed) = match turn.status {
                TurnStatus::Completed => ("Turn completed.", false),
                TurnStatus::Interrupted => ("Turn interrupted.", false),
                TurnStatus::Failed => ("Turn failed.", true),
                TurnStatus::InProgress => return Vec::new(),
            };
            vec![Update::TurnDone { thread_id: thread_id.clone(), summary: summary.into(), failed }]
        }
        Notification::Unknown { .. } => Vec::new(),
    }
}

/// The title and summary the coordinator gives a new session of a thread.
pub fn thread_title(thread: &Thread) -> String {
    match &thread.name {
        Some(n) if !n.is_empty() => n.clone(),
        _ => {
            let leaf = thread.cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("");
            if leaf.is_empty() {
                "Workspace".into()
            } else {
                leaf.to_string()
            }
        }
    }
}

pub fn thread_summary(thread: &Thread) -> String {
    if thread.preview.is_empty() {
        "Codex session.".into()
    } else {
        thread.preview.chars().take(120).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn unknown(i: &Incoming) -> Option<&str> {
        match i {
            Incoming::Notification(Notification::Unknown { method }) => Some(method),
            _ => None,
        }
    }

    #[test]
    fn a_burst_is_drained_and_a_partial_line_waits_for_its_newline() {
        let mut b = LineBuffer::default();
        let burst = "{\"method\":\"alpha\",\"params\":{}}\n{\"method\":\"beta\",\"params\":{}}\n{\"method\":\"gamma\",\"params\":{}}\n";
        let got = b.push(burst.as_bytes());
        assert_eq!(got.iter().filter_map(unknown).collect::<Vec<_>>(), ["alpha", "beta", "gamma"]);
        assert_eq!(b.len(), 0);

        let got = b.push(b"{\"method\":\"alpha\",\"params\":{}}\n{\"method\":\"par");
        assert_eq!(got.len(), 1);
        assert!(b.len() > 0);
        let got = b.push(b"tial\",\"params\":{}}\n");
        assert_eq!(got.iter().filter_map(unknown).collect::<Vec<_>>(), ["partial"]);
        assert_eq!(b.len(), 0);
    }

    #[test]
    fn a_runaway_line_is_dropped_instead_of_growing_forever() {
        let mut b = LineBuffer::default();
        let chunk = vec![0u8; 1024 * 1024];
        for _ in 0..10 {
            b.push(&chunk);
        }
        assert!(b.len() <= MAX_LINE_BYTES);
        // and the connection still works afterwards
        assert_eq!(b.push(b"\n{\"method\":\"after\",\"params\":{}}\n").iter().filter_map(unknown).collect::<Vec<_>>(), ["after"]);
    }

    #[test]
    fn the_desktop_program_is_found_in_both_bundle_layouts_and_never_on_the_path() {
        let bundle = Path::new("/Applications/Renamed Desktop.app");
        let nested = bundle.join("Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex");
        let legacy = bundle.join("Contents/Resources/codex");
        assert_eq!(executable_in_bundle(bundle, &|p| p == nested), Some(nested.clone()));
        assert_eq!(executable_in_bundle(bundle, &|p| p == legacy), Some(legacy.clone()));
        assert_eq!(executable_in_bundle(bundle, &|_| true), Some(nested));
        assert_eq!(executable_in_bundle(bundle, &|_| false), None);
    }

    #[test]
    fn loaded_thread_lists_are_ids_with_a_cursor_or_whole_threads_from_older_servers() {
        let page = decode_loaded_thread_list(&json!({"data": ["thread-a", "thread-b"], "nextCursor": "next"})).unwrap();
        assert_eq!((page.ids.as_slice(), page.threads.len(), page.next_cursor.as_deref()), (&["thread-a".to_string(), "thread-b".to_string()][..], 0, Some("next")));
        assert!(decode_loaded_thread_list(&json!({"unexpected": []})).is_none());
        let old = decode_loaded_thread_list(&json!({"threads": [{"id": "t", "cwd": "/w", "status": {"type": "idle"}}]})).unwrap();
        assert_eq!((old.ids.len(), old.threads[0].id.as_str()), (0, "t"));
    }

    #[test]
    fn thread_lists_decode_current_and_legacy_keys() {
        for key in ["data", "threads"] {
            let response = json!({ key: [{"id": "desktop-session", "cwd": "/Users/u/project", "preview": "Fix desktop detection", "modelProvider": "openai", "createdAt": 1, "updatedAt": 2, "ephemeral": false, "status": {"type": "idle"}, "source": "vscode"}] });
            let threads = decode_thread_list(&response).unwrap();
            assert_eq!((threads.len(), threads[0].id.as_str(), threads[0].source.as_str()), (1, "desktop-session", "vscode"));
        }
        assert_eq!(Thread::from_value(&json!({"id": "x", "cwd": "/w", "status": {"type": "idle"}, "source": "elsewhere"})).unwrap().source, "unknown");
        assert!(Thread::from_value(&json!({"id": "x", "cwd": "/w", "status": {"type": "mystery"}})).is_none());
    }

    /// Plays the server: reads what the client wrote and answers through the channel.
    fn serve(sink: &Sink, tx: &mpsc::Sender<Vec<u8>>, answer: impl Fn(&str, &Value) -> Value) -> Vec<String> {
        let wrote = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        sink.0.lock().unwrap().clear();
        let mut methods = Vec::new();
        for l in wrote.lines() {
            let req: Value = serde_json::from_str(l).unwrap();
            let method = req["method"].as_str().unwrap().to_string();
            let mut resp = json!({"id": req["id"], "result": answer(&method, &req["params"])});
            if resp["result"].get("__error").is_some() {
                resp = json!({"id": req["id"], "error": {"code": -32600, "message": "Thread no longer loaded"}});
            }
            let mut line = resp.to_string().into_bytes();
            line.push(b'\n');
            tx.send(line).unwrap();
            methods.push(method);
        }
        methods
    }

    #[test]
    fn loaded_threads_are_read_page_by_page_without_their_turn_history() {
        let (tx, rx) = mpsc::channel();
        let sink = Sink::default();
        let mut client = Client::with_streams(Box::new(sink.clone()), rx);
        client.request_timeout = Duration::from_millis(300);
        let tx2 = tx.clone();
        let sink2 = sink.clone();
        let server = std::thread::spawn(move || {
            let mut all = Vec::new();
            let mut served = 0;
            while served < 3 {
                std::thread::sleep(Duration::from_millis(5));
                let methods = serve(&sink2, &tx2, |method, params| match method {
                    "thread/read" => {
                        assert_eq!(params["threadId"], "desktop-session");
                        assert_eq!(params["includeTurns"], false);
                        json!({"thread": {"id": "desktop-session", "cwd": "/tmp/project", "preview": "Fix detection", "modelProvider": "openai", "createdAt": 1, "updatedAt": 2, "ephemeral": false, "status": {"type": "idle"}, "source": "vscode"}})
                    }
                    _ if params["cursor"].is_null() => json!({"data": ["desktop-session"], "nextCursor": "next"}),
                    _ => {
                        assert_eq!(params["cursor"], "next");
                        json!({"data": [], "nextCursor": null})
                    }
                });
                served += methods.len();
                all.extend(methods);
            }
            all
        });
        let threads = client.list_loaded_threads().unwrap();
        assert_eq!(threads.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["desktop-session"]);
        assert_eq!(server.join().unwrap(), ["thread/loaded/list", "thread/read", "thread/loaded/list"]);
    }

    #[test]
    fn an_unloaded_thread_is_skipped_but_a_lost_connection_reaches_the_caller() {
        // a thread that unloaded between listing and reading is skipped
        let (tx, rx) = mpsc::channel();
        let sink = Sink::default();
        let mut client = Client::with_streams(Box::new(sink.clone()), rx);
        client.request_timeout = Duration::from_millis(300);
        let (tx2, sink2) = (tx.clone(), sink.clone());
        let server = std::thread::spawn(move || {
            let mut served = 0;
            while served < 2 {
                std::thread::sleep(Duration::from_millis(5));
                served += serve(&sink2, &tx2, |method, _| if method == "thread/read" { json!({"__error": true}) } else { json!({"data": ["unloaded-thread"]}) }).len();
            }
        });
        assert!(client.list_loaded_threads().unwrap().is_empty());
        server.join().unwrap();

        // the server goes away in the middle of it
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let sink = Sink::default();
        let mut client = Client::with_streams(Box::new(sink.clone()), rx);
        client.request_timeout = Duration::from_millis(300);
        drop(tx);
        assert_eq!(client.list_loaded_threads().unwrap_err(), Error::Disconnected);

        // and a wedged server is given up on
        let (_tx, rx) = mpsc::channel::<Vec<u8>>();
        let mut client = Client::with_streams(Box::new(Sink::default()), rx);
        client.request_timeout = Duration::from_millis(50);
        assert_eq!(client.request("initialize", json!({})).unwrap_err(), Error::Timeout);
        client.stop();
        assert_eq!(client.request("x", json!({})).unwrap_err(), Error::NotConnected);
    }

    #[test]
    fn notifications_that_arrive_while_waiting_for_an_answer_are_kept() {
        let (tx, rx) = mpsc::channel();
        let sink = Sink::default();
        let mut client = Client::with_streams(Box::new(sink.clone()), rx);
        client.request_timeout = Duration::from_millis(300);
        tx.send(b"{\"method\":\"thread/closed\",\"params\":{\"threadId\":\"t1\"}}\n{\"id\":1,\"result\":{}}\n".to_vec()).unwrap();
        client.request("initialize", json!({})).unwrap();
        assert_eq!(client.poll_notifications(), vec![Notification::ThreadClosed { thread_id: "t1".into() }]);
        assert!(client.poll_notifications().is_empty());
    }

    fn thread(status: Value, ephemeral: bool) -> Thread {
        Thread::from_value(&json!({"id": "t1", "cwd": "/Users/u/project", "name": null, "preview": "", "ephemeral": ephemeral, "status": status})).unwrap()
    }

    #[test]
    fn notifications_become_session_updates() {
        let never = |_: &str| false;
        let active = |_: &str| true;
        let status = |v: Value| Notification::ThreadStatusChanged { thread_id: "t1".into(), status: ThreadStatus::from_value(&v).unwrap() };
        assert_eq!(updates_for(&status(json!({"type": "active", "activeFlags": ["waitingOnApproval"]})), &never, &never), vec![Update::Waiting { thread_id: "t1".into(), prompt: "Codex is waiting for approval.".into() }]);
        assert_eq!(updates_for(&status(json!({"type": "active", "activeFlags": ["waitingOnUserInput"]})), &never, &never), vec![Update::Waiting { thread_id: "t1".into(), prompt: "Codex is waiting for input.".into() }]);
        assert_eq!(updates_for(&status(json!({"type": "active"})), &never, &never), vec![Update::Running { thread_id: "t1".into() }]);
        // idle between turns finishes an open turn; for a thread that never ran it says nothing
        assert!(updates_for(&status(json!({"type": "idle"})), &never, &never).is_empty());
        assert_eq!(updates_for(&status(json!({"type": "idle"})), &never, &active), vec![Update::TurnDone { thread_id: "t1".into(), summary: "Idle.".into(), failed: false }]);
        assert_eq!(updates_for(&status(json!({"type": "systemError"})), &never, &active), vec![Update::TurnDone { thread_id: "t1".into(), summary: "Turn failed.".into(), failed: true }]);
        assert!(updates_for(&status(json!({"type": "notLoaded"})), &never, &active).is_empty());

        let turn = |s: TurnStatus| Turn { id: "x".into(), status: s };
        assert_eq!(updates_for(&Notification::TurnStarted { thread_id: "t1".into(), turn: turn(TurnStatus::InProgress) }, &never, &never), vec![Update::Running { thread_id: "t1".into() }]);
        for (s, text, failed) in [(TurnStatus::Completed, "Turn completed.", false), (TurnStatus::Interrupted, "Turn interrupted.", false), (TurnStatus::Failed, "Turn failed.", true)] {
            assert_eq!(updates_for(&Notification::TurnCompleted { thread_id: "t1".into(), turn: turn(s) }, &never, &never), vec![Update::TurnDone { thread_id: "t1".into(), summary: text.into(), failed }]);
        }
        assert!(updates_for(&Notification::TurnCompleted { thread_id: "t1".into(), turn: turn(TurnStatus::InProgress) }, &never, &never).is_empty());
        assert_eq!(updates_for(&Notification::ThreadClosed { thread_id: "t1".into() }, &never, &never), vec![Update::Closed { thread_id: "t1".into() }]);
        assert!(updates_for(&Notification::ThreadNameUpdated { thread_id: "t1".into(), name: Some("x".into()) }, &never, &never).is_empty());
    }

    #[test]
    fn new_threads_are_announced_once_and_ephemeral_ones_never() {
        let idle = json!({"type": "idle"});
        let started = Notification::ThreadStarted(thread(idle.clone(), false));
        assert_eq!(updates_for(&started, &|_| false, &|_| false).len(), 1);
        assert!(updates_for(&started, &|id| id == "t1", &|_| false).is_empty());
        assert!(updates_for(&Notification::ThreadStarted(thread(idle, true)), &|_| false, &|_| false).is_empty());
        let t = thread(json!({"type": "idle"}), false);
        assert_eq!((thread_title(&t).as_str(), thread_summary(&t).as_str()), ("project", "Codex session."));
    }

    #[test]
    fn notification_params_that_cannot_be_read_are_unknown() {
        let mut b = LineBuffer::default();
        let got = b.push(b"{\"method\":\"turn/completed\",\"params\":{\"threadId\":\"t\",\"turn\":{\"id\":\"1\",\"status\":\"weird\"}}}\n{\"id\":4,\"error\":{\"message\":\"nope\"}}\n");
        assert_eq!(got[0], Incoming::Notification(Notification::Unknown { method: "turn/completed".into() }));
        assert_eq!(got[1], Incoming::Response { id: 4, result: Err("nope".into()) });
    }
}
