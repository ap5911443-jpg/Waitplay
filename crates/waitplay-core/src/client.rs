//! Blocking loopback client for the bridge. Hooks and the app use it; failures are returned, never panicked on.

use crate::paths;
use crate::protocol::AgentEventPayload;
use crate::token;
use std::time::Duration;

/// What the user chose besides allow / deny: for a question the option picked (`answer`) or the answers to every question
/// (`answers`: question text to answer), for a plain permission one of Claude's own suggested rules (`suggestion`: its index) or one of
/// the grants the request offered (`grant`: "always" or "bypass"), and for a denial whether the agent should stop altogether (`interrupt`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    pub answer: Option<String>,
    pub answers: Vec<(String, String)>,
    pub suggestion: Option<usize>,
    pub grant: Option<String>,
    pub interrupt: bool,
}

/// What the bridge says about one request: "pending", "allow", "deny", "ask" or "gone", and what was chosen with it.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionDecision {
    pub decision: String,
    pub answer: Option<String>,
    pub answers: Vec<(String, String)>,
    pub suggestion: Option<usize>,
    pub grant: Option<String>,
    pub interrupt: bool,
}

pub struct BridgeClient {
    port: u16,
}

impl Default for BridgeClient {
    fn default() -> Self {
        Self::new()
    }
}

impl BridgeClient {
    pub fn new() -> Self {
        BridgeClient { port: paths::bridge_port() }
    }

    pub fn with_port(port: u16) -> Self {
        BridgeClient { port }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }

    fn agent(timeout: Duration) -> ureq::Agent {
        ureq::AgentBuilder::new().timeout(timeout).build()
    }

    /// The bridge token, but only once the listener on the port has shown it holds that token (`GET /health` with a fresh nonce must
    /// come back with [`token::proof`]). Anything else on the port (a program that bound it first, another user's) gets an empty token:
    /// it learns nothing and its answers are not trusted, in particular not a permission "allow". The result is remembered for a few
    /// seconds, so a hook that polls does not ask every time.
    fn trusted_token(&self) -> String {
        use std::sync::Mutex;
        use std::time::Instant;
        static SEEN: Mutex<Option<(u16, String, Instant, bool)>> = Mutex::new(None);
        let token = token::find_token();
        if token.is_empty() {
            return token;
        }
        if let Some((port, seen_token, at, ok)) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            if port == self.port && seen_token == token && at.elapsed() < if ok { Duration::from_secs(5) } else { Duration::from_millis(500) } {
                return if ok { token } else { String::new() };
            }
        }
        let mut raw = [0u8; 12];
        let nonce: String = if getrandom::fill(&mut raw).is_ok() { raw.iter().map(|b| format!("{:02x}", b)).collect() } else { return String::new() };
        let ok = Self::agent(Duration::from_millis(500))
            .get(&self.url("/health"))
            .set("x-bridge-nonce", &nonce)
            .call()
            .ok()
            .and_then(|r| r.into_string().ok())
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("proof").and_then(|p| p.as_str()).map(str::to_string))
            .is_some_and(|p| p == token::proof(&token, &nonce));
        *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = Some((self.port, token.clone(), Instant::now(), ok));
        if ok { token } else { String::new() }
    }

    /// POST /events. `Ok` means the bridge accepted it.
    pub fn post_event(&self, payload: &AgentEventPayload) -> Result<(), String> {
        self.post_event_json(&serde_json::to_value(payload).map_err(|e| e.to_string())?)
    }

    pub fn post_event_json(&self, payload: &serde_json::Value) -> Result<(), String> {
        let token = self.trusted_token();
        if token.is_empty() {
            return Err("the bridge could not be verified".into());
        }
        let body = payload.to_string();
        Self::agent(Duration::from_millis(1000))
            .post(&self.url("/events"))
            .set("Content-Type", "application/json")
            .set("x-bridge-token", &token)
            .send_string(&body)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// GET /sessions as raw JSON text, `None` when the bridge is down, slow or refuses the token.
    pub fn get_sessions(&self, timeout: Duration) -> Option<String> {
        let token = self.trusted_token();
        if token.is_empty() {
            return None;
        }
        Self::agent(timeout).get(&self.url("/sessions")).set("x-bridge-token", &token).call().ok()?.into_string().ok()
    }

    /// POST /permissions: asks the user (in the widget) to approve a request. Returns the request id and whether a widget is listening.
    pub fn create_permission(&self, body: &serde_json::Value) -> Result<(String, bool), String> {
        let token = self.trusted_token();
        if token.is_empty() {
            return Err("the bridge could not be verified".into());
        }
        let text = Self::agent(Duration::from_millis(1000))
            .post(&self.url("/permissions"))
            .set("Content-Type", "application/json")
            .set("x-bridge-token", &token)
            .send_string(&body.to_string())
            .map_err(|e| e.to_string())?
            .into_string()
            .map_err(|e| e.to_string())?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let id = v.get("id").and_then(|i| i.as_str()).ok_or("no id in the answer")?.to_string();
        Ok((id, v.get("responder").and_then(|r| r.as_bool()).unwrap_or(false)))
    }

    /// GET /permissions/:id: the decision is "pending", "allow", "deny", "ask" or "gone" (plus the chosen option for a question).
    /// `None` when the bridge cannot be reached.
    pub fn permission_decision(&self, id: &str) -> Option<PermissionDecision> {
        let token = self.trusted_token();
        if token.is_empty() {
            return None;
        }
        let text = Self::agent(Duration::from_millis(800)).get(&self.url(&format!("/permissions/{}", id))).set("x-bridge-token", &token).call().ok()?.into_string().ok()?;
        let v = serde_json::from_str::<serde_json::Value>(&text).ok()?;
        let answers = v.get("answers").and_then(|a| a.as_object()).map(|o| o.iter().filter_map(|(q, a)| Some((q.clone(), a.as_str()?.to_string()))).collect()).unwrap_or_default();
        Some(PermissionDecision {
            decision: v.get("decision")?.as_str()?.to_string(),
            answer: v.get("answer").and_then(|a| a.as_str()).map(str::to_string),
            answers,
            suggestion: v.get("suggestion").and_then(|s| s.as_u64()).map(|s| s as usize),
            grant: v.get("grant").and_then(|g| g.as_str()).map(str::to_string),
            interrupt: v.get("interrupt").and_then(|i| i.as_bool()).unwrap_or(false),
        })
    }

    /// GET /permissions as raw JSON text (the pending requests). Asking is what tells the hooks that a widget is listening.
    pub fn get_permissions(&self, timeout: Duration) -> Option<String> {
        let token = self.trusted_token();
        if token.is_empty() {
            return None;
        }
        Self::agent(timeout).get(&self.url("/permissions")).set("x-bridge-token", &token).call().ok()?.into_string().ok()
    }

    /// POST /permissions/:id/decision with "allow", "deny" or "ask"; a question's "allow" carries the chosen option as `answer`.
    pub fn post_permission_decision(&self, id: &str, behavior: &str, answer: Option<&str>) -> Result<(), String> {
        self.post_permission_choice(id, behavior, &Choice { answer: answer.map(str::to_string), ..Default::default() })
    }

    /// POST /permissions/:id/decision with everything the user chose (see [`Choice`]).
    pub fn post_permission_choice(&self, id: &str, behavior: &str, choice: &Choice) -> Result<(), String> {
        let token = self.trusted_token();
        if token.is_empty() {
            return Err("the bridge could not be verified".into());
        }
        let answers: serde_json::Map<String, serde_json::Value> = choice.answers.iter().map(|(q, a)| (q.clone(), serde_json::Value::String(a.clone()))).collect();
        let body = serde_json::json!({ "behavior": behavior, "answer": choice.answer, "answers": answers, "suggestion": choice.suggestion, "grant": choice.grant, "interrupt": choice.interrupt });
        Self::agent(Duration::from_millis(1500))
            .post(&self.url(&format!("/permissions/{}/decision", id)))
            .set("Content-Type", "application/json")
            .set("x-bridge-token", &token)
            .send_string(&body.to_string())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// The phone relay's control API on the bridge: `GET /watch` (status) with no body, `POST` with one (`/watch` {enabled}, `/watch/code`, `/watch/revoke`).
    /// The answer is the relay's status: `{ enabled, running, port, urls, code, codeExpiresInSecs, devices, pairedTokens }`.
    pub fn watch_call(&self, sub: &str, body: Option<&serde_json::Value>) -> Result<serde_json::Value, String> {
        let url = self.url(&format!("/watch{}", sub));
        let agent = Self::agent(Duration::from_millis(1500));
        let token = self.trusted_token();
        if token.is_empty() {
            return Err("the bridge could not be verified".into());
        }
        let response = match body {
            None => agent.get(&url).set("x-bridge-token", &token).call(),
            Some(b) => agent.post(&url).set("Content-Type", "application/json").set("x-bridge-token", &token).send_string(&b.to_string()),
        };
        let text = response.map_err(|e| e.to_string())?.into_string().map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    /// POST /state: lets the bridge broadcast an ON/OFF change to web clients.
    pub fn post_state(&self, enabled: bool) {
        let token = self.trusted_token();
        if token.is_empty() {
            return ;
        }
        let _ = Self::agent(Duration::from_millis(400))
            .post(&self.url("/state"))
            .set("Content-Type", "application/json")
            .set("x-bridge-token", &token)
            .send_string(&format!("{{\"enabled\":{}}}", enabled));
    }

    /// POST /discovered: what the app knows about the machine (`process_report::ProcessReport`), so the bridge can decide which sessions
    /// are alive, where they run and which agent processes nobody has a session for.
    pub fn post_process_report(&self, report: &crate::process_report::ProcessReport) -> Result<(), String> {
        let token = self.trusted_token();
        if token.is_empty() {
            return Err("the bridge could not be verified".into());
        }
        Self::agent(Duration::from_millis(1500))
            .post(&self.url("/discovered"))
            .set("Content-Type", "application/json")
            .set("x-bridge-token", &token)
            .send_string(&serde_json::to_string(report).map_err(|e| e.to_string())?)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
