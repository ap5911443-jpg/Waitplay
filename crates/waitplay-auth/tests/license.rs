//! The license client against a local mock of the `license` Edge Function (no internet, no real account): every answer and error of
//! the contract (vibeplay-web `docs/LICENSE_API.md`), what is cached in `license.json`, and what is never trusted.

use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use waitplay_auth::gotrue::{now_secs, Client};
use waitplay_auth::license::{self, Action, ActiveDevice, LicenseError, LicenseState, Licensing, LockReason, PublicKeys, ServerStatus, TokenError};
use waitplay_auth::pkce::b64url;
use waitplay_auth::{AuthConfig, AuthError};

// ── a tiny mock server (same shape as the one in flows.rs) ───────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

type Handler = Arc<Mutex<Box<dyn Fn(&Req) -> (u16, Value) + Send>>>;

struct Mock {
    port: u16,
    log: Arc<Mutex<Vec<Req>>>,
    stop: Arc<AtomicBool>,
    handler: Handler,
}

impl Mock {
    fn start(handler: impl Fn(&Req) -> (u16, Value) + Send + 'static) -> Mock {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handler: Handler = Arc::new(Mutex::new(Box::new(handler)));
        let (l2, s2, h2) = (log.clone(), stop.clone(), handler.clone());
        std::thread::spawn(move || {
            while !s2.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        s.set_nonblocking(false).unwrap();
                        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                        if let Some(req) = read_request(&mut s) {
                            l2.lock().unwrap().push(req.clone());
                            let (status, body) = (*h2.lock().unwrap())(&req);
                            let text = if body.is_null() { String::new() } else { body.to_string() };
                            let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
                        }
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Mock { port, log, stop, handler }
    }

    /// Answers every request with `status` and `body` from now on.
    fn answer(&self, status: u16, body: Value) {
        *self.handler.lock().unwrap() = Box::new(move |_| (status, body.clone()));
    }

    fn client(&self) -> Client {
        Client::new(AuthConfig { url: format!("http://127.0.0.1:{}", self.port), anon_key: "sb_publishable_TESTKEY".into() })
    }

    fn requests(&self) -> Vec<Req> {
        self.log.lock().unwrap().clone()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn read_request(s: &mut TcpStream) -> Option<Req> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
    let headers: HashMap<String, String> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string())).collect();
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some(Req { method, path, headers, body: serde_json::from_slice(&body).unwrap_or(Value::Null) })
}

fn scratch(tag: &str) -> std::path::PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = std::env::current_exe().unwrap().parent().unwrap().join(format!("wp-license-{}-{}-{}", tag, std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

// ── signing like the Edge Function ───────────────────────────────────────────────────────────────────────────────────────────

const USER: &str = "6f1c2a8e-0000-4000-8000-000000000001";
const DAY: i64 = 86_400;

struct Signer {
    kp: Ed25519KeyPair,
}

impl Signer {
    fn new() -> Signer {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Signer { kp: Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap() }
    }

    fn keys(&self) -> PublicKeys {
        PublicKeys::parse(&format!("k1:{}", b64url(self.kp.public_key().as_ref())))
    }

    fn token(&self, payload: Value) -> String {
        let msg = format!("vp1.{}", b64url(payload.to_string().as_bytes()));
        format!("{msg}.{}", b64url(self.kp.sign(msg.as_bytes()).as_ref()))
    }

    fn license(&self, mid: &str) -> String {
        let now = now_secs();
        self.token(json!({"v": 1, "kid": "k1", "typ": "license", "sub": USER, "lid": "lic-1", "mid": mid, "iat": now, "exp": now + 30 * DAY, "upd": now + 365 * DAY}))
    }

    fn trial(&self, mid: &str) -> String {
        let now = now_secs();
        self.token(json!({"v": 1, "kid": "k1", "typ": "trial", "sub": USER, "lid": null, "mid": mid, "iat": now, "exp": now + 48 * 3600, "upd": null}))
    }
}

fn mid() -> String {
    license::machine_id_for("12345678-ABCD-4EF0-9876-0123456789AB")
}

fn licensing(signer: &Signer, dir: &std::path::Path) -> Licensing {
    Licensing::new(dir.to_path_buf(), signer.keys(), 0, mid())
}

fn licensed_answer(signer: &Signer) -> Value {
    json!({"state": "licensed", "token": signer.license(&mid()), "license": {"id": "lic-1", "updates_until": "2027-12-09T00:00:00Z", "purchased_at": "2026-12-09T00:00:00Z"}})
}

fn state(lic: &Licensing) -> LicenseState {
    lic.state(Some(USER), now_secs())
}

// ── tests ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn check_with_a_license_stores_the_token_and_unlocks_offline_on_the_next_launch() {
    let signer = Signer::new();
    let mock = Mock::start(|_| (500, Value::Null));
    mock.answer(200, licensed_answer(&signer));
    let dir = scratch("licensed");
    let lic = licensing(&signer, &dir);
    assert_eq!(state(&lic), LicenseState::Locked { reason: LockReason::NoToken }, "nothing cached yet: locked, never a free mode");

    let status = lic.request(&mock.client(), "ACCESS-1", USER, Action::Check).unwrap();
    assert_eq!(status, ServerStatus::Licensed { updates_until: "2027-12-09T00:00:00Z".into() });
    assert!(matches!(state(&lic), LicenseState::Licensed { .. }));

    // the request follows the contract
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1);
    let r = &reqs[0];
    assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/functions/v1/license"));
    assert_eq!(r.headers.get("authorization").map(String::as_str), Some("Bearer ACCESS-1"));
    assert_eq!(r.headers.get("apikey").map(String::as_str), Some("sb_publishable_TESTKEY"));
    assert_eq!(r.body["action"], "check");
    assert_eq!(r.body["machine_id"], mid().as_str());
    assert!(r.body.get("replace").is_none() && r.body.get("user_id").is_none(), "{}", r.body);
    assert_eq!(r.body["app_version"], env!("CARGO_PKG_VERSION"));

    // license.json: the token (not a secret) and the highest iat; no access token, no key
    let cache = std::fs::read_to_string(dir.join("license.json")).unwrap();
    assert!(cache.contains("vp1.") && !cache.contains("ACCESS-1") && !cache.contains("TESTKEY"), "{cache}");

    // a second launch decides offline from the cache, without a request
    let again = licensing(&signer, &dir);
    assert!(matches!(state(&again), LicenseState::Licensed { .. }));
    assert_eq!(mock.requests().len(), 1);
    // the cache never unlocks another account, and the view never carries the token
    assert_eq!(again.state(Some("someone-else"), now_secs()), LicenseState::Locked { reason: LockReason::NoToken });
    let view = again.view(Some(USER), now_secs());
    assert_eq!((view["state"].as_str(), view["allowed"].as_bool(), view["server"]["state"].as_str()), (Some("licensed"), Some(true), Some("licensed")));
    assert!(!view.to_string().contains("vp1."), "{view}");
}

#[test]
fn start_trial_unlocks_for_48_hours_and_a_second_trial_is_refused() {
    let signer = Signer::new();
    let mock = Mock::start(|_| (500, Value::Null));
    let dir = scratch("trial");
    let lic = licensing(&signer, &dir);

    mock.answer(200, json!({"state": "trial_available"}));
    assert_eq!(lic.request(&mock.client(), "A", USER, Action::Check).unwrap(), ServerStatus::TrialAvailable);
    assert_eq!(state(&lic), LicenseState::Locked { reason: LockReason::NoToken });

    mock.answer(200, json!({"state": "trial", "token": signer.trial(&mid()), "trial_ends_at": "2026-12-11T00:00:00Z"}));
    assert_eq!(lic.request(&mock.client(), "A", USER, Action::StartTrial).unwrap(), ServerStatus::Trial { ends_at: "2026-12-11T00:00:00Z".into() });
    assert_eq!(mock.requests().last().unwrap().body["action"], "start_trial");
    let LicenseState::Trial { ends_at } = state(&lic) else { panic!("{:?}", state(&lic)) };
    assert!((ends_at - now_secs() - 48 * 3600).abs() < 60);

    mock.answer(403, json!({"error": "trial_used"}));
    let err = lic.request(&mock.client(), "A", USER, Action::StartTrial).unwrap_err();
    assert_eq!((err.clone(), err.code()), (LicenseError::TrialUsed, "trial_used"));
    assert!(err.user_message().contains("already used"));
    assert!(matches!(state(&lic), LicenseState::Trial { .. }), "an error changes nothing");

    mock.answer(200, json!({"state": "trial_expired", "trial_ended_at": "2026-12-11T00:00:00Z"}));
    assert_eq!(lic.request(&mock.client(), "A", USER, Action::Check).unwrap(), ServerStatus::TrialExpired { ended_at: "2026-12-11T00:00:00Z".into() });
    assert_eq!(state(&lic), LicenseState::Locked { reason: LockReason::NoToken }, "online, the server decides: the trial token is dropped");
}

#[test]
fn activation_on_a_second_mac_needs_replace_and_moves_the_license() {
    let signer = Signer::new();
    let mock = Mock::start(|_| (500, Value::Null));
    let lic = licensing(&signer, &scratch("activate"));
    let studio = ActiveDevice { name: "Studio Mac".into(), activated_at: "2026-12-01T10:00:00Z".into() };

    mock.answer(200, json!({"state": "activation_required", "active_device": {"name": "Studio Mac", "activated_at": "2026-12-01T10:00:00Z"}}));
    assert_eq!(lic.request(&mock.client(), "A", USER, Action::Check).unwrap(), ServerStatus::ActivationRequired { active_device: Some(studio.clone()) });
    assert_eq!(lic.last_answer(USER).unwrap().0.name(), "activation_required");

    mock.answer(409, json!({"error": "device_limit", "active_device": {"name": "Studio Mac", "activated_at": "2026-12-01T10:00:00Z"}}));
    let err = lic.request(&mock.client(), "A", USER, Action::Activate { replace: false }).unwrap_err();
    assert_eq!(err, LicenseError::DeviceLimit { active_device: Some(studio) });
    assert!(err.user_message().contains("Studio Mac"), "{}", err.user_message());
    assert!(mock.requests().last().unwrap().body.get("replace").is_none());

    mock.answer(200, licensed_answer(&signer));
    lic.request(&mock.client(), "A", USER, Action::Activate { replace: true }).unwrap();
    let reqs = mock.requests();
    let body = &reqs.last().unwrap().body;
    assert_eq!((body["action"].as_str(), body["replace"].as_bool()), (Some("activate"), Some(true)));
    assert!(state(&lic).allows_use());

    mock.answer(200, json!({"state": "activation_required", "active_device": null}));
    assert_eq!(lic.request(&mock.client(), "A", USER, Action::Check).unwrap(), ServerStatus::ActivationRequired { active_device: None });
    assert!(!state(&lic).allows_use(), "replaced from another Mac: this one locks at its next check");
}

#[test]
fn activate_without_a_license_is_refused() {
    let signer = Signer::new();
    let mock = Mock::start(|_| (403, json!({"error": "no_license"})));
    let lic = licensing(&signer, &scratch("nolicense"));
    let err = lic.request(&mock.client(), "A", USER, Action::Activate { replace: false }).unwrap_err();
    assert_eq!(err, LicenseError::NoLicense);
    assert!(err.user_message().contains("$19.99"));
}

#[test]
fn deactivate_releases_this_mac_and_removes_the_token() {
    let signer = Signer::new();
    let mock = Mock::start(|_| (500, Value::Null));
    let dir = scratch("deactivate");
    let lic = licensing(&signer, &dir);
    mock.answer(200, licensed_answer(&signer));
    lic.request(&mock.client(), "A", USER, Action::Check).unwrap();

    mock.answer(200, json!({"state": "deactivated"}));
    assert_eq!(lic.request(&mock.client(), "A", USER, Action::Deactivate).unwrap(), ServerStatus::Deactivated);
    assert_eq!(mock.requests().last().unwrap().body["action"], "deactivate");
    assert_eq!(state(&lic), LicenseState::Locked { reason: LockReason::NoToken });
    assert!(!std::fs::read_to_string(dir.join("license.json")).unwrap().contains("vp1."));
}

#[test]
fn a_revoked_license_deletes_the_cache_at_once() {
    let signer = Signer::new();
    let mock = Mock::start(|_| (500, Value::Null));
    let dir = scratch("revoked");
    let lic = licensing(&signer, &dir);
    mock.answer(200, licensed_answer(&signer));
    lic.request(&mock.client(), "A", USER, Action::Check).unwrap();
    assert!(dir.join("license.json").exists());

    mock.answer(403, json!({"error": "revoked"}));
    assert_eq!(lic.request(&mock.client(), "A", USER, Action::Check).unwrap_err(), LicenseError::Revoked);
    assert!(!dir.join("license.json").exists(), "the token is deleted, not kept until exp");
    assert_eq!(state(&lic), LicenseState::Locked { reason: LockReason::NoToken });
    assert_eq!(state(&licensing(&signer, &dir)), LicenseState::Locked { reason: LockReason::NoToken }, "and stays gone after a relaunch");
}

#[test]
fn every_error_code_maps_and_leaves_the_cached_license_alone() {
    let signer = Signer::new();
    let mock = Mock::start(|_| (500, Value::Null));
    let lic = licensing(&signer, &scratch("errors"));
    mock.answer(200, licensed_answer(&signer));
    lic.request(&mock.client(), "A", USER, Action::Check).unwrap();

    let cases: Vec<(u16, Value, LicenseError, &str)> = vec![
        (400, json!({"error": "bad_request"}), LicenseError::BadRequest, "bad_request"),
        (401, json!({"error": "unauthorized"}), LicenseError::Unauthorized, "unauthorized"),
        (401, json!({"code": 401, "message": "Invalid JWT"}), LicenseError::Unauthorized, "unauthorized"),
        (429, json!({"error": "rate_limited"}), LicenseError::Service(AuthError::RateLimited), "rate_limited"),
        (500, json!({"error": "server_error"}), LicenseError::Service(AuthError::Unavailable), "server_error"),
        (502, Value::Null, LicenseError::Service(AuthError::Unavailable), "server_error"),
        (200, json!({"state": "pro_forever"}), LicenseError::Service(AuthError::Unavailable), "server_error"),
        (200, json!({"state": "licensed"}), LicenseError::Service(AuthError::Unavailable), "server_error"),
    ];
    for (status, body, want, code) in cases {
        mock.answer(status, body.clone());
        let err = lic.request(&mock.client(), "A", USER, Action::Check).unwrap_err();
        assert_eq!((&err, err.code()), (&want, code), "{status} {body}");
        assert!(!err.user_message().is_empty());
        assert!(state(&lic).allows_use(), "{status} {body}: a failed check keeps the cached license until its exp");
    }
}

#[test]
fn offline_requests_fail_softly() {
    let signer = Signer::new();
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        Client::new(AuthConfig { url: format!("http://127.0.0.1:{port}"), anon_key: "sb_publishable_TESTKEY".into() })
    };
    let err = licensing(&signer, &scratch("offline")).request(&dead, "A", USER, Action::Check).unwrap_err();
    assert!(matches!(err, LicenseError::Service(AuthError::Network(_))), "{err:?}");
    assert_eq!(err.code(), "offline");
}

#[test]
fn a_token_the_build_cannot_trust_is_never_stored() {
    let (signer, stranger) = (Signer::new(), Signer::new());
    let mock = Mock::start(|_| (500, Value::Null));
    let dir = scratch("untrusted");
    let lic = licensing(&signer, &dir);

    let forged = json!({"state": "licensed", "token": stranger.license(&mid()), "license": {"updates_until": "2099-01-01T00:00:00Z"}});
    mock.answer(200, forged);
    assert_eq!(lic.request(&mock.client(), "A", USER, Action::Check).unwrap_err(), LicenseError::UntrustedToken(TokenError::BadSignature));

    mock.answer(200, json!({"state": "licensed", "token": signer.license(&license::machine_id_for("other-mac")), "license": {"updates_until": "2099-01-01T00:00:00Z"}}));
    assert_eq!(lic.request(&mock.client(), "A", USER, Action::Check).unwrap_err(), LicenseError::UntrustedToken(TokenError::WrongMachine));

    mock.answer(200, licensed_answer(&signer));
    assert_eq!(lic.request(&mock.client(), "A", "another-user-id", Action::Check).unwrap_err(), LicenseError::UntrustedToken(TokenError::WrongAccount));

    assert!(!dir.join("license.json").exists());
    assert_eq!(state(&lic), LicenseState::Locked { reason: LockReason::NoToken });
}

#[test]
fn without_keys_or_a_machine_id_nothing_is_requested() {
    let signer = Signer::new();
    let mock = Mock::start(|_| (200, json!({"state": "trial_available"})));
    let off = Licensing::new(scratch("off"), PublicKeys::parse(""), 0, mid());
    assert_eq!(off.state(Some(USER), now_secs()), LicenseState::NotConfigured);
    assert_eq!(off.request(&mock.client(), "A", USER, Action::Check).unwrap_err(), LicenseError::NotConfigured);
    assert_eq!(off.view(Some(USER), now_secs())["state"], "notConfigured");

    let nomachine = Licensing::new(scratch("nomid"), signer.keys(), 0, String::new());
    assert_eq!(nomachine.request(&mock.client(), "A", USER, Action::Check).unwrap_err(), LicenseError::MachineUnavailable);
    assert!(mock.requests().is_empty());
}

#[test]
fn the_newest_iat_survives_relaunches_and_guards_against_a_clock_rollback() {
    let signer = Signer::new();
    let mock = Mock::start(|_| (500, Value::Null));
    let dir = scratch("rollback");
    let lic = licensing(&signer, &dir);
    mock.answer(200, licensed_answer(&signer));
    lic.request(&mock.client(), "A", USER, Action::Check).unwrap();

    let again = licensing(&signer, &dir);
    assert!(again.state(Some(USER), now_secs()).allows_use());
    assert_eq!(again.state(Some(USER), now_secs() - 2 * 3600), LicenseState::Locked { reason: LockReason::Invalid(TokenError::ClockRollback) });
}

#[test]
fn a_build_newer_than_the_update_period_reports_update_expired() {
    let signer = Signer::new();
    let mock = Mock::start(|_| (500, Value::Null));
    let lic = Licensing::new(scratch("updexp"), signer.keys(), now_secs() + 400 * DAY, mid());
    mock.answer(200, licensed_answer(&signer));
    lic.request(&mock.client(), "A", USER, Action::Check).unwrap();
    let st = state(&lic);
    assert!(matches!(st, LicenseState::UpdateExpired { .. }) && !st.allows_use(), "{st:?}");
    assert_eq!(lic.view(Some(USER), now_secs())["state"], "updateExpired");
}
