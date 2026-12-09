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

/// What a listener on the bridge port is, seen from a client that holds the bridge token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verified {
    /// The listener answered `GET /health` with the proof only the holder of this user's token can make: it is our bridge.
    Yes,
    /// Something accepts connections but cannot prove it: a bridge from before the proof existed (still running after an update), a
    /// bridge with another token, or an unrelated program.
    No,
    /// Nothing listens on the port.
    Down,
}

/// The proof is only asked from a listener that already accepted a connection, so a dead port answers quickly.
fn proves_token(port: u16, token: &str, timeout: Duration) -> bool {
    let mut raw = [0u8; 12];
    let nonce: String = if getrandom::fill(&mut raw).is_ok() { raw.iter().map(|b| format!("{:02x}", b)).collect() } else { return false };
    ureq::AgentBuilder::new()
        .timeout(timeout)
        .build()
        .get(&format!("http://127.0.0.1:{}/health", port))
        .set("x-bridge-nonce", &nonce)
        .call()
        .ok()
        .and_then(|r| r.into_string().ok())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("proof").and_then(|p| p.as_str()).map(str::to_string))
        .is_some_and(|p| p == token::proof(token, &nonce))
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

    /// Whether the listener on `port` is the bridge that holds this user's token (see [`Verified`]). The app uses it to tell an old
    /// bridge left over from before an update (answers, cannot prove) from a healthy one and from a free port.
    pub fn verified(port: u16) -> Verified {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_err() {
            return Verified::Down;
        }
        let token = token::find_token();
        if !token.is_empty() && proves_token(port, &token, Duration::from_millis(800)) {
            Verified::Yes
        } else {
            Verified::No
        }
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
        let ok = proves_token(self.port, &token, Duration::from_millis(500));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// A one-connection-at-a-time fake bridge: answers every request, with the proof for the nonce it was sent when `token` is given.
    fn fake_bridge(token: Option<&'static str>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let nonce = request.lines().find_map(|l| l.to_ascii_lowercase().starts_with("x-bridge-nonce:").then(|| l.split_once(':').unwrap().1.trim().to_string())).unwrap_or_default();
                let body = match token {
                    Some(t) => format!("{{\"ok\":true,\"proof\":\"{}\"}}", token::proof(t, &nonce)),
                    None => "{\"ok\":true}".to_string(),
                };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
            }
        });
        port
    }

    #[test]
    fn verified_tells_our_bridge_an_old_one_and_a_free_port_apart() {
        const TOKEN: &str = "unit-test-token-for-verified";
        std::env::set_var("BRIDGE_AUTH_TOKEN", TOKEN);
        let ours = fake_bridge(Some(TOKEN));
        let other_token = fake_bridge(Some("someone-elses-token"));
        let old = fake_bridge(None); // a bridge from before /health carried a proof
        let free = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        assert_eq!(BridgeClient::verified(ours), Verified::Yes);
        assert_eq!(BridgeClient::verified(other_token), Verified::No);
        assert_eq!(BridgeClient::verified(old), Verified::No);
        assert_eq!(BridgeClient::verified(free), Verified::Down);
        std::env::remove_var("BRIDGE_AUTH_TOKEN");
    }
}
