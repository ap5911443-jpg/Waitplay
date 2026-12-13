//! The account window (sign in, create account, codes, password reset, account settings), shared by the macOS and Windows apps.
//!
//! Rust owns every secret and every network call (`waitplay-auth`); the page (`assets/account.html`) only renders the state that is
//! pushed to it and sends intents over `window.ipc`. Intents run on worker threads, so the tray, the widget and agent detection never
//! wait for the network. With no account configured or no connection, the rest of the app is unaffected.
//!
//! On a Mac the window also has the License section (`waitplay_auth::license`): trial, purchase, activation of this Mac. The license is
//! checked at launch, after a sign-in and every 24 hours while signed in; [`entertainment_locked`] is the one place that enforces it.
//! On Windows, and in builds without license keys, none of this exists (`license` stays `None`).

use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::dpi::LogicalSize;
use tao::event::WindowEvent;
use tao::event_loop::EventLoopWindowTarget;
use tao::window::{Theme, Window, WindowBuilder, WindowId};
use waitplay_auth::service::open_in_browser;
use waitplay_auth::gotrue::now_secs;
use waitplay_auth::license::{self, Action, LicenseError, LicenseState, Licensing, LockReason, ServerStatus};
use waitplay_auth::{AccountService, AuthError};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder};

pub const HTML: &str = include_str!("../assets/account.html");
const MAX_MESSAGE: usize = 8 * 1024;

/// Posts a JSON message back to the main thread (the apps turn it into an `Ipc(Account, ..)` event).
pub type Notify = Arc<dyn Fn(String) + Send + Sync>;

pub struct AccountUi {
    service: Option<Arc<AccountService>>,
    win: Option<(Window, WebView)>,
    /// A sign-in/account operation is running; the page disables its buttons, this is the guard against a second one.
    busy: Arc<AtomicBool>,
    upkeep_running: Arc<AtomicBool>,
    /// Earliest time of the next background refresh/sync attempt (backs off while offline).
    next_upkeep: Arc<Mutex<(Instant, u64)>>,
    /// The paid license: macOS builds with license keys only.
    license: Option<Arc<Licensing>>,
    license_running: Arc<AtomicBool>,
    /// (account the schedule is for, unix seconds of the next background check, backoff in seconds after a failed one)
    license_next: Arc<Mutex<(Option<String>, i64, i64)>>,
    /// A license check has finished (either way) since launch: until then a missing token is not yet a reason to show a notice.
    license_settled: Arc<AtomicBool>,
}

impl AccountUi {
    pub fn new(dir: std::path::PathBuf) -> AccountUi {
        let service = AccountService::from_build(dir.clone());
        let license = if cfg!(target_os = "macos") && service.is_some() { Some(Licensing::from_build(dir)).filter(Licensing::is_configured).map(Arc::new) } else { None };
        AccountUi {
            service,
            win: None,
            busy: Arc::new(AtomicBool::new(false)),
            upkeep_running: Arc::new(AtomicBool::new(false)),
            next_upkeep: Arc::new(Mutex::new((Instant::now(), 5))),
            license,
            license_running: Arc::new(AtomicBool::new(false)),
            license_next: Arc::new(Mutex::new((None, 0, 60))),
            license_settled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn available(&self) -> bool {
        self.service.is_some()
    }

    /// The signed-in user's id, `None` when signed out or when this build has no account service.
    pub fn user_id(&self) -> Option<String> {
        self.service.as_ref().and_then(|s| s.user_id())
    }

    /// The service, for work that must not block the UI thread (saving and restoring preferences).
    pub fn service(&self) -> Option<Arc<AccountService>> {
        self.service.clone()
    }

    /// The account as the settings pages show it: no tokens, the same view the account window gets.
    pub fn view(&self) -> Value {
        match &self.service {
            Some(s) => self.full_view(s),
            None => json!({"configured": false, "state": "signedOut"}),
        }
    }

    /// The service's view plus, while signed in with licensing on, `license` (state, the server's last answer; never a token).
    fn full_view(&self, service: &AccountService) -> Value {
        let mut v = service.view();
        if let (Some(lic), Some(uid)) = (&self.license, service.user_id()) {
            v["license"] = lic.view(Some(&uid), now_secs());
        }
        v
    }

    /// The license decision for whoever is signed in (local, instant). `NotConfigured` on Windows and in builds without license keys.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn license_state(&self) -> LicenseState {
        match &self.license {
            Some(lic) => lic.state(self.user_id().as_deref(), now_secs()),
            None => LicenseState::NotConfigured,
        }
    }

    /// What the menu bar and the island say while the signed-in account may not use this build: `(title, detail)`. `None` when the
    /// build is usable, nobody is signed in (the sign-in gate speaks then), or the first license check since launch has not finished.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn license_notice(&self) -> Option<(&'static str, &'static str)> {
        let lic = self.license.as_ref()?;
        let uid = self.user_id()?;
        if !self.license_settled.load(Ordering::SeqCst) {
            return None;
        }
        let trial_over = matches!(lic.last_answer(&uid), Some((ServerStatus::TrialExpired { .. }, _)));
        match lic.state(Some(&uid), now_secs()) {
            s if s.allows_use() => None,
            LicenseState::UpdateExpired { .. } => Some(("Update period ended \u{2014} renew to continue", "Open Account to renew Vibe Play")),
            LicenseState::Locked { reason: LockReason::TrialEnded } => Some(("Trial ended \u{2014} purchase to continue", "Open Account to buy Vibe Play")),
            _ if trial_over => Some(("Trial ended \u{2014} purchase to continue", "Open Account to buy Vibe Play")),
            _ => Some(("License required \u{2014} open Account", "Start a trial, buy, or activate this Mac")),
        }
    }

    /// Drops the window (and its page) now; used when the app quits.
    pub fn close(&mut self) {
        if let Some(s) = &self.service {
            s.cancel_flow();
        }
        self.win = None;
    }

    pub fn is_open(&self) -> bool {
        self.win.is_some()
    }

    /// Shows the window (creating it the first time). `configure` lets each platform add its own webview options.
    pub fn open<T: 'static>(
        &mut self,
        target: &EventLoopWindowTarget<T>,
        context: Option<&mut WebContext>,
        notify: Notify,
        theme: Option<Theme>,
        configure: impl FnOnce(WebViewBuilder) -> WebViewBuilder,
    ) -> Result<(), String> {
        if let Some((w, _)) = self.win.as_ref() {
            w.set_visible(true);
            w.set_minimized(false);
            w.set_focus();
            return Ok(());
        }
        let window = WindowBuilder::new()
            .with_title("Vibe Play Account")
            .with_inner_size(LogicalSize::new(440.0, 700.0))
            .with_min_inner_size(LogicalSize::new(380.0, 560.0))
            .with_resizable(true)
            .with_theme(theme)
            .with_visible(false)
            .build(target)
            .map_err(|e| format!("window: {e}"))?;
        let base = match context {
            Some(c) => WebViewBuilder::new_with_web_context(c),
            None => WebViewBuilder::new(),
        };
        let builder = configure(base)
            .with_html(HTML)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_navigation_handler(|url| crate::pages::stays_on_app_page(&url))
            .with_drag_drop_handler(|_| true)
            .with_ipc_handler(move |req| notify(req.into_body()));
        let webview = builder.build(&window).map_err(|e| format!("webview: {e}"))?;
        center(&window);
        window.set_visible(true);
        window.set_focus();
        self.win = Some((window, webview));
        Ok(())
    }

    /// Returns true when the event closed the account window (the caller then has nothing more to do for it).
    pub fn on_window_event(&mut self, id: WindowId, event: &WindowEvent) -> bool {
        if let WindowEvent::CloseRequested = event {
            if self.win.as_ref().map_or(false, |(w, _)| w.id() == id) {
                if let Some(s) = &self.service {
                    s.cancel_flow(); // closing the window abandons a browser sign-in in progress
                }
                self.win = None;
                return true;
            }
        }
        false
    }

    /// Handles a message from the page or from a worker thread. Runs on the main thread.
    pub fn on_message(&mut self, body: &str, notify: &Notify) {
        if body.len() > MAX_MESSAGE {
            return;
        }
        let Ok(msg) = serde_json::from_str::<Value>(body) else { return };
        let Some(t) = msg.get("t").and_then(Value::as_str) else { return };
        let Some(service) = self.service.clone() else { return self.push(&json!({"configured": false, "state": "signedOut"})) };
        let s = |k: &str| msg.get(k).and_then(Value::as_str).unwrap_or("").to_string();

        match t {
            "ready" | "__view" => self.push(&self.full_view(&service)),
            "__done" => {
                self.busy.store(false, Ordering::SeqCst);
                self.push(&self.full_view(&service));
                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                self.eval(&format!("window.wpAccount&&wpAccount.result({})", result));
                // a sign-in that worked is the end of this window's job: it closes by itself (a sign-up still waiting for its emailed
                // code, and account management such as sign out or a name change, stay open)
                let signed_in_now = result.get("ok").and_then(Value::as_bool) == Some(true)
                    && matches!(result.get("op").and_then(Value::as_str), Some("google" | "signInPassword" | "signUp" | "verifyCode" | "reset"))
                    && result.get("outcome").and_then(Value::as_str) != Some("needsCode")
                    && service.is_signed_in();
                if signed_in_now {
                    self.win = None;
                }
            }
            "cancelFlow" => service.cancel_flow(),
            "google" | "signInPassword" | "signUp" | "sendCode" | "verifyCode" | "forgot" | "reset" | "resendConfirm" | "signOut" | "signOutOthers" | "revokeDevice" | "setName" | "deleteAccount" => {
                if self.busy.swap(true, Ordering::SeqCst) {
                    return; // one operation at a time
                }
                let (op, notify, svc) = (t.to_string(), notify.clone(), service);
                let (email, password, code, kind, id, name) = (s("email"), s("password"), s("code"), s("kind"), s("id"), s("name"));
                let create = msg.get("create").and_then(Value::as_bool).unwrap_or(false);
                let _ = std::thread::Builder::new().name("wp-account".into()).spawn(move || {
                    let outcome: Result<&'static str, AuthError> = match op.as_str() {
                        "google" => {
                            let cfg = svc.manager().client().config().clone();
                            svc.sign_in_oauth("google", &|url| open_in_browser(&cfg, url)).map(|_| "")
                        }
                        "signInPassword" => svc.sign_in_password(&email, &password).map(|_| ""),
                        "signUp" => svc.sign_up(&email, &password).map(|o| if o == waitplay_auth::service::SignUpOutcome::NeedsCode { "needsCode" } else { "" }),
                        "sendCode" => svc.send_code(&email, create).map(|_| ""),
                        "verifyCode" => svc.verify_code(&email, &code, if kind.is_empty() { "email" } else { &kind }).map(|_| ""),
                        "forgot" => svc.send_password_reset(&email).map(|_| ""),
                        "reset" => svc.reset_password(&email, &code, &password).map(|_| ""),
                        "resendConfirm" => svc.resend_confirmation(&email).map(|_| ""),
                        "signOut" => svc.sign_out().map(|_| ""),
                        "signOutOthers" => svc.sign_out_others().map(|_| ""),
                        "revokeDevice" => svc.revoke_device(&id).map(|_| ""),
                        "setName" => svc.set_display_name(&name).map(|_| ""),
                        "deleteAccount" => svc.delete_account(&email).map(|_| ""),
                        _ => Err(AuthError::State("Unknown request.")),
                    };
                    let result = match outcome {
                        Ok(o) => json!({"op": op, "ok": true, "outcome": o}),
                        Err(e) => {
                            let code = if let AuthError::Rejected { code, .. } = &e { code.clone() } else { String::new() };
                            json!({"op": op, "ok": false, "error": e.user_message(), "code": code})
                        }
                    };
                    notify(json!({"t": "__done", "result": result}).to_string());
                });
            }
            "buy" => {
                if !license::open_pricing_page() {
                    let error = format!("Vibe Play could not open your browser. Visit {} to buy Vibe Play.", license::PRICING_URL);
                    self.eval(&format!("window.wpAccount&&wpAccount.result({})", json!({"op": "buy", "ok": false, "error": error})));
                }
            }
            "licenseCheck" | "startTrial" | "activate" | "replaceMac" | "deactivate" => {
                let Some(lic) = self.license.clone() else { return };
                if self.busy.swap(true, Ordering::SeqCst) {
                    return;
                }
                let action = match t {
                    "licenseCheck" => Action::Check,
                    "startTrial" => Action::StartTrial,
                    "activate" => Action::Activate { replace: false },
                    "replaceMac" => Action::Activate { replace: true },
                    _ => Action::Deactivate,
                };
                let (op, notify, svc, settled, next) = (t.to_string(), notify.clone(), service, self.license_settled.clone(), self.license_next.clone());
                let _ = std::thread::Builder::new().name("wp-license".into()).spawn(move || {
                    let outcome = license_request(&svc, &lic, action);
                    settled.store(true, Ordering::SeqCst);
                    if outcome.is_ok() {
                        next.lock().unwrap_or_else(|e| e.into_inner()).1 = now_secs() + license::CHECK_EVERY_SECS;
                    }
                    let result = match outcome {
                        Ok(()) => json!({"op": op, "ok": true, "outcome": ""}),
                        Err(e) => json!({"op": op, "ok": false, "error": e.user_message(), "code": e.code()}),
                    };
                    notify(json!({"t": "__done", "result": result}).to_string());
                });
            }
            _ => {}
        }
    }

    /// The background license check: at launch and after a sign-in (a new account), then every 24 hours; after a failure (offline)
    /// again in 1 minute, doubling up to an hour. Never blocks.
    fn license_tick(&self, notify: &Notify) {
        let (Some(lic), Some(svc)) = (self.license.clone(), self.service.clone()) else { return };
        let Some(uid) = svc.user_id() else { return };
        if self.license_running.load(Ordering::SeqCst) {
            return;
        }
        let now = now_secs();
        {
            let mut g = self.license_next.lock().unwrap_or_else(|e| e.into_inner());
            if g.0.as_deref() != Some(uid.as_str()) {
                *g = (Some(uid), now, 60);
            }
            if now < g.1 {
                return;
            }
        }
        self.license_running.store(true, Ordering::SeqCst);
        let (running, settled, next, notify) = (self.license_running.clone(), self.license_settled.clone(), self.license_next.clone(), notify.clone());
        let _ = std::thread::Builder::new().name("wp-license-check".into()).spawn(move || {
            // `revoked` is a definitive answer (the cache is gone); anything else that failed is retried soon
            let ok = matches!(license_request(&svc, &lic, Action::Check), Ok(()) | Err(LicenseError::Revoked));
            {
                let mut g = next.lock().unwrap_or_else(|e| e.into_inner());
                if ok {
                    g.1 = now_secs() + license::CHECK_EVERY_SECS;
                    g.2 = 60;
                } else {
                    g.1 = now_secs() + g.2;
                    g.2 = (g.2 * 2).min(3600);
                }
            }
            settled.store(true, Ordering::SeqCst);
            running.store(false, Ordering::SeqCst);
            notify("{\"t\":\"__view\"}".to_string());
        });
    }

    /// Called about once a second by the app: starts a background token refresh / cloud sync when one is due. Never blocks.
    pub fn on_tick(&self, notify: &Notify) {
        self.license_tick(notify);
        let Some(service) = self.service.clone() else { return };
        if !service.upkeep_due() || self.upkeep_running.load(Ordering::SeqCst) {
            return;
        }
        {
            let g = self.next_upkeep.lock().unwrap_or_else(|e| e.into_inner());
            if Instant::now() < g.0 {
                return;
            }
        }
        self.upkeep_running.store(true, Ordering::SeqCst);
        let (running, next, notify) = (self.upkeep_running.clone(), self.next_upkeep.clone(), notify.clone());
        let _ = std::thread::Builder::new().name("wp-account-upkeep".into()).spawn(move || {
            let changed = service.tick();
            let healthy = matches!(service.manager().state(), waitplay_auth::session::AuthState::SignedIn { offline: false, .. }) || !service.is_signed_in();
            {
                let mut g = next.lock().unwrap_or_else(|e| e.into_inner());
                // success: look again in a minute; failure (offline): back off 5 s, 10 s, ... up to 5 minutes
                g.1 = if healthy { 5 } else { (g.1 * 2).min(300) };
                g.0 = Instant::now() + Duration::from_secs(if healthy { 60 } else { g.1 });
            }
            running.store(false, Ordering::SeqCst);
            if changed {
                notify("{\"t\":\"__view\"}".to_string());
            }
        });
    }

    fn push(&self, view: &Value) {
        self.eval(&format!("window.wpAccount&&wpAccount.set({view})"));
    }

    fn eval(&self, script: &str) {
        if let Some((_, wv)) = self.win.as_ref() {
            let _ = wv.evaluate_script(script);
        }
    }
}

fn center(window: &Window) {
    let Some(m) = window.current_monitor().or_else(|| window.primary_monitor()) else { return };
    let (ms, mp, ws) = (m.size(), m.position(), window.outer_size());
    let x = mp.x + (ms.width as i32 - ws.width as i32) / 2;
    let y = mp.y + (ms.height as i32 - ws.height as i32) / 2;
    window.set_outer_position(tao::dpi::PhysicalPosition::new(x.max(mp.x), y.max(mp.y)));
}

/// One license request for the signed-in account, with a fresh access token.
fn license_request(svc: &AccountService, lic: &Licensing, action: Action) -> Result<(), LicenseError> {
    let uid = svc.user_id().ok_or(LicenseError::Unauthorized)?;
    let token = svc.manager().access_token().map_err(LicenseError::Service)?;
    lic.request(svc.manager().client(), &token, &uid, action).map(|_| ())
}

/// The one place the license is enforced (macOS): no entertainment window opens (agent launch, *Open Now*, a site from the setup
/// guide) while the signed-in account may not use this build. Decided offline from `license.json`; the menu-bar app, the account
/// window, sign-in and buying stay usable. `false` when this build has no account service or no license keys.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn entertainment_locked() -> bool {
    if waitplay_auth::AuthConfig::from_build().is_none() {
        return false;
    }
    let lic = Licensing::from_build(waitplay_core::paths::app_support_dir());
    lic.is_configured() && !lic.state(crate::profile::active_account().as_deref(), now_secs()).allows_use()
}
