//! The paid license: one-time purchase, a 48-hour trial, one active Mac, 12 months of feature updates, perpetual use of the purchased
//! version, and no free mode after the trial.
//!
//! The contract is vibeplay-web `docs/LICENSE_API.md` (version 1). The server (`POST /functions/v1/license`) answers with a state and,
//! when the app may run, a signed token `vp1.<base64url(payload)>.<base64url(Ed25519 signature)>`. The app verifies that token offline
//! with the public keys compiled into the build and keeps it in `license.json` in the app's data folder (not a secret: it is signed and
//! bound to one machine). Layers, bottom to top:
//!
//! - [`PublicKeys`], [`RELEASE_DATE`], [`machine_id`]: what the build and the machine contribute;
//! - [`verify`] (signature, version, machine) and [`decide`] (the contract's offline rules, a pure function of its inputs);
//! - [`call`]: one request to the license function through the account's [`Client`];
//! - [`Licensing`]: the cache plus the two above, what the app uses.
//!
//! Build inputs: `VIBEPLAY_LICENSE_PUBKEYS` (`kid:base64key[,kid:base64key]`; absent or empty = licensing is not configured, nothing is
//! ever locked), `VIBEPLAY_RELEASE_DATE` (unix seconds or `YYYY-MM-DD`, set by packaging; absent = `0`, so every license's update
//! period covers the build; a value that does not parse fails the build), `VIBEPLAY_SITE_URL` (the pricing page).

use crate::error::AuthError;
use crate::gotrue::{now_secs, Client, Refusal};
use crate::pkce::{b64url_decode, constant_time_eq};
use ring::signature::{UnparsedPublicKey, ED25519};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

/// A token is refused when the clock is more than this far behind the newest `iat` this Mac has seen (clock rollback).
pub const CLOCK_ROLLBACK_TOLERANCE_SECS: i64 = 3600;
/// The app asks the server again this often while signed in (and at launch).
pub const CHECK_EVERY_SECS: i64 = 24 * 3600;
pub const PRICE: &str = "$19.99";
/// Where *Buy* goes. Build-time override: `VIBEPLAY_SITE_URL` (the full pricing URL).
pub const PRICING_URL: &str = match option_env!("VIBEPLAY_SITE_URL") {
    Some(u) => u,
    None => "https://vibeplay.app/pricing",
};
/// This build's release date (unix seconds), compared with a license's `upd`. Set by packaging through `VIBEPLAY_RELEASE_DATE`; a
/// build without it reports `0`, which every update period covers (development builds).
pub const RELEASE_DATE: i64 = match option_env!("VIBEPLAY_RELEASE_DATE") {
    None => 0,
    Some(s) if s.is_empty() => 0,
    Some(s) => match parse_release_date(s) {
        Some(t) => t,
        None => panic!("VIBEPLAY_RELEASE_DATE must be unix seconds or YYYY-MM-DD"),
    },
};

const FUNCTION_PATH: &str = "/functions/v1/license";
const CACHE_FILE: &str = "license.json";
const MACHINE_ID_DOMAIN: &str = "vibeplay-machine-v1:";
const MAX_TOKEN_LEN: usize = 4096;

// ── build inputs ─────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// `YYYY-MM-DD` (midnight UTC) or plain unix seconds. `const` so a bad `VIBEPLAY_RELEASE_DATE` stops the build.
pub const fn parse_release_date(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 12 {
        return None;
    }
    if let Some(n) = digits(b, 0, b.len()) {
        return Some(n);
    }
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, m, d) = match (digits(b, 0, 4), digits(b, 5, 7), digits(b, 8, 10)) {
        (Some(y), Some(m), Some(d)) => (y, m, d),
        _ => return None,
    };
    if m < 1 || m > 12 || d < 1 || d > days_in_month(y, m) {
        return None;
    }
    Some(days_from_civil(y, m, d) * 86_400)
}

const fn digits(b: &[u8], from: usize, to: usize) -> Option<i64> {
    let mut i = from;
    let mut n = 0i64;
    while i < to {
        if !b[i].is_ascii_digit() {
            return None;
        }
        n = n * 10 + (b[i] - b'0') as i64;
        i += 1;
    }
    Some(n)
}

const fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
const fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The Ed25519 public keys this build trusts, by key id.
#[derive(Clone, Debug, Default)]
pub struct PublicKeys {
    configured: bool,
    keys: Vec<(String, [u8; 32])>,
}

impl PublicKeys {
    /// `VIBEPLAY_LICENSE_PUBKEYS` as compiled into this build.
    pub fn from_build() -> PublicKeys {
        PublicKeys::parse(option_env!("VIBEPLAY_LICENSE_PUBKEYS").unwrap_or(""))
    }

    /// `kid:key[,kid:key]`, each key the 32 raw bytes in base64 (standard or url alphabet, padding optional). An empty value means
    /// licensing is not configured. Any other value turns licensing on; an entry that does not parse is dropped, so a broken value
    /// locks (no token verifies) instead of quietly switching licensing off.
    pub fn parse(spec: &str) -> PublicKeys {
        let spec = spec.trim();
        let keys = spec
            .split(',')
            .filter_map(|entry| {
                let (kid, key) = entry.trim().split_once(':')?;
                let kid = kid.trim();
                if kid.is_empty() {
                    return None;
                }
                let url: String = key.trim().trim_end_matches('=').chars().map(|c| match c { '+' => '-', '/' => '_', c => c }).collect();
                let raw: [u8; 32] = b64url_decode(&url)?.try_into().ok()?;
                Some((kid.to_string(), raw))
            })
            .collect();
        PublicKeys { configured: !spec.is_empty(), keys }
    }

    pub fn is_configured(&self) -> bool {
        self.configured
    }

    /// The usable key ids.
    pub fn kids(&self) -> Vec<&str> {
        self.keys.iter().map(|(k, _)| k.as_str()).collect()
    }

    fn get(&self, kid: &str) -> Option<&[u8; 32]> {
        self.keys.iter().find(|(k, _)| k == kid).map(|(_, key)| key)
    }
}

// ── machine id ───────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// `hex(sha256("vibeplay-machine-v1:" + platform uuid))`: stable across reinstalls, never the raw hardware id.
pub fn machine_id_for(platform_uuid: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(format!("{MACHINE_ID_DOMAIN}{platform_uuid}").as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 15) as usize] as char);
    }
    out
}

/// This machine's id, `None` when the hardware id cannot be read.
pub fn machine_id() -> Option<String> {
    platform_uuid().map(|u| machine_id_for(&u))
}

/// macOS: `IOPlatformUUID` (`ioreg -rd1 -c IOPlatformExpertDevice`). Windows: the registry's `MachineGuid`.
pub fn platform_uuid() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/ioreg").args(["-rd1", "-c", "IOPlatformExpertDevice"]).output().ok()?;
        uuid_from_ioreg(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let out = std::process::Command::new(format!(r"{root}\System32\reg.exe"))
            .args(["query", r"HKLM\SOFTWARE\Microsoft\Cryptography", "/v", "MachineGuid", "/reg:64"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        guid_from_reg(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

fn plausible_uuid(s: &str) -> Option<String> {
    ((8..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')).then(|| s.to_string())
}

/// The value of `"IOPlatformUUID" = "…"` in `ioreg` output.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn uuid_from_ioreg(out: &str) -> Option<String> {
    let line = out.lines().find(|l| l.contains("\"IOPlatformUUID\""))?;
    plausible_uuid(line.split_once('=')?.1.trim().trim_matches('"'))
}

/// The value of `MachineGuid    REG_SZ    …` in `reg query` output.
#[cfg_attr(not(windows), allow(dead_code))]
fn guid_from_reg(out: &str) -> Option<String> {
    let line = out.lines().find(|l| l.trim_start().starts_with("MachineGuid"))?;
    plausible_uuid(line.split_whitespace().nth(2)?)
}

/// The computer's name for the dashboard's device list (at most 80 characters).
fn device_name() -> String {
    #[cfg(target_os = "macos")]
    let name = std::process::Command::new("/usr/sbin/scutil").args(["--get", "ComputerName"]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    #[cfg(not(target_os = "macos"))]
    let name = String::new();
    let name = if name.is_empty() { std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default() } else { name };
    name.chars().filter(|c| !c.is_control()).take(80).collect()
}

// ── tokens ───────────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    License,
    Trial,
}

/// A verified token's payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claims {
    pub kid: String,
    pub kind: TokenKind,
    /// Supabase user id.
    pub sub: String,
    /// License id; `None` for trials.
    pub lid: Option<String>,
    /// The machine id the token is bound to.
    pub mid: String,
    pub iat: i64,
    pub exp: i64,
    /// End of the included feature-update period (licenses); `None` for trials.
    pub upd: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenError {
    /// Not `vp1.<payload>.<signature>`, bad base64url, not JSON, or a field is missing or of the wrong type.
    Malformed,
    /// Signed with a key id this build does not know.
    UnknownKey,
    BadSignature,
    /// `v` is not 1.
    UnsupportedVersion,
    /// Bound to another machine.
    WrongMachine,
    /// Issued to another account than the one signed in.
    WrongAccount,
    /// `exp` passed (a license's offline period ended).
    Expired,
    /// The clock is more than an hour behind the newest `iat` seen.
    ClockRollback,
}

impl TokenError {
    pub fn name(&self) -> &'static str {
        match self {
            TokenError::Malformed => "malformed",
            TokenError::UnknownKey => "unknownKey",
            TokenError::BadSignature => "badSignature",
            TokenError::UnsupportedVersion => "unsupportedVersion",
            TokenError::WrongMachine => "wrongMachine",
            TokenError::WrongAccount => "wrongAccount",
            TokenError::Expired => "expired",
            TokenError::ClockRollback => "clockRollback",
        }
    }
}

/// Rule 1 of the contract: the signature verifies with the key for `kid`, `v == 1`, and `mid` is this machine. Time is not looked at
/// here (see [`decide`]).
pub fn verify(token: &str, keys: &PublicKeys, machine_id: &str) -> Result<Claims, TokenError> {
    if token.len() > MAX_TOKEN_LEN {
        return Err(TokenError::Malformed);
    }
    let mut parts = token.split('.');
    let (Some("vp1"), Some(p64), Some(s64), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return Err(TokenError::Malformed) };
    let payload = b64url_decode(p64).ok_or(TokenError::Malformed)?;
    let signature = b64url_decode(s64).filter(|s| s.len() == 64).ok_or(TokenError::Malformed)?;
    let v: Value = serde_json::from_slice(&payload).map_err(|_| TokenError::Malformed)?;
    let kid = v.get("kid").and_then(Value::as_str).ok_or(TokenError::Malformed)?;
    let key = keys.get(kid).ok_or(TokenError::UnknownKey)?;
    let signed = &token[..4 + p64.len()]; // ASCII("vp1." + payload_b64)
    UnparsedPublicKey::new(&ED25519, key).verify(signed.as_bytes(), &signature).map_err(|_| TokenError::BadSignature)?;
    if v.get("v").and_then(Value::as_i64) != Some(1) {
        return Err(TokenError::UnsupportedVersion);
    }
    let claims = parse_claims(&v).ok_or(TokenError::Malformed)?;
    if machine_id.is_empty() || !constant_time_eq(&claims.mid, machine_id) {
        return Err(TokenError::WrongMachine);
    }
    Ok(claims)
}

fn parse_claims(v: &Value) -> Option<Claims> {
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(String::from);
    let kind = match v.get("typ")?.as_str()? {
        "license" => TokenKind::License,
        "trial" => TokenKind::Trial,
        _ => return None,
    };
    let lid = match v.get("lid") {
        None | Some(Value::Null) => None,
        Some(x) => Some(x.as_str()?.to_string()),
    };
    let upd = match v.get("upd") {
        None | Some(Value::Null) => None,
        Some(x) => Some(x.as_i64()?),
    };
    if kind == TokenKind::License && upd.is_none() {
        return None; // a license always carries its update period
    }
    Some(Claims { kid: text("kid")?, kind, sub: text("sub")?, lid, mid: text("mid")?, iat: v.get("iat")?.as_i64()?, exp: v.get("exp")?.as_i64()?, upd })
}

// ── the offline decision ─────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockReason {
    /// No token on this machine (never activated, trial never started, deactivated, revoked or a server answer without one).
    NoToken,
    /// The trial token's end passed.
    TrialEnded,
    /// The token is there but does not count (see [`TokenError`]).
    Invalid(TokenError),
}

impl LockReason {
    pub fn name(&self) -> &'static str {
        match self {
            LockReason::NoToken => "noToken",
            LockReason::TrialEnded => "trialEnded",
            LockReason::Invalid(e) => e.name(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LicenseState {
    /// This build has no license keys: nothing is locked.
    NotConfigured,
    /// Licensed, and this build was released within the update period.
    Licensed { updates_until: i64 },
    /// Licensed, but this build was released after the update period ended: this version needs a renewal (the user keeps the last
    /// eligible version).
    UpdateExpired { updates_until: i64 },
    Trial { ends_at: i64 },
    Locked { reason: LockReason },
}

impl LicenseState {
    /// Whether the product may be used in this build right now.
    pub fn allows_use(&self) -> bool {
        matches!(self, LicenseState::NotConfigured | LicenseState::Licensed { .. } | LicenseState::Trial { .. })
    }

    pub fn name(&self) -> &'static str {
        match self {
            LicenseState::NotConfigured => "notConfigured",
            LicenseState::Licensed { .. } => "licensed",
            LicenseState::UpdateExpired { .. } => "updateExpired",
            LicenseState::Trial { .. } => "trial",
            LicenseState::Locked { .. } => "locked",
        }
    }
}

/// Everything [`decide`] looks at.
#[derive(Clone, Copy, Debug)]
pub struct Inputs<'a> {
    /// The cached token, if any.
    pub token: Option<&'a str>,
    /// Unix seconds.
    pub now: i64,
    pub machine_id: &'a str,
    /// This build's release date ([`RELEASE_DATE`]).
    pub release_date: i64,
    /// The highest `iat` this machine has seen.
    pub last_seen_iat: i64,
    /// The signed-in account; `Some` refuses a token issued to anybody else.
    pub user_id: Option<&'a str>,
}

/// The contract's offline rules (no network): signature, version and machine; `now < exp`; clock-rollback guard; a license unlocks
/// this build when its release date is within the update period; a trial unlocks until its end; anything else is locked.
pub fn decide(keys: &PublicKeys, input: &Inputs) -> LicenseState {
    let locked = |reason| LicenseState::Locked { reason };
    if !keys.is_configured() {
        return LicenseState::NotConfigured;
    }
    let Some(token) = input.token else { return locked(LockReason::NoToken) };
    let claims = match verify(token, keys, input.machine_id) {
        Ok(c) => c,
        Err(e) => return locked(LockReason::Invalid(e)),
    };
    if input.user_id.is_some_and(|u| u != claims.sub) {
        return locked(LockReason::Invalid(TokenError::WrongAccount));
    }
    if input.now + CLOCK_ROLLBACK_TOLERANCE_SECS < input.last_seen_iat.max(claims.iat) {
        return locked(LockReason::Invalid(TokenError::ClockRollback));
    }
    if input.now >= claims.exp {
        return locked(if claims.kind == TokenKind::Trial { LockReason::TrialEnded } else { LockReason::Invalid(TokenError::Expired) });
    }
    match claims.kind {
        TokenKind::Trial => LicenseState::Trial { ends_at: claims.exp },
        TokenKind::License => {
            let updates_until = claims.upd.unwrap_or(0);
            if input.release_date <= updates_until {
                LicenseState::Licensed { updates_until }
            } else {
                LicenseState::UpdateExpired { updates_until }
            }
        }
    }
}

// ── the license function ─────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Check,
    StartTrial,
    /// `replace`: move the license from the currently active Mac to this one.
    Activate { replace: bool },
    Deactivate,
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Action::Check => "check",
            Action::StartTrial => "start_trial",
            Action::Activate { .. } => "activate",
            Action::Deactivate => "deactivate",
        }
    }
}

/// The Mac a license is active on (as the server describes it).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveDevice {
    pub name: String,
    pub activated_at: String,
}

fn parse_device(v: Option<&Value>) -> Option<ActiveDevice> {
    let v = v.filter(|v| v.is_object())?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Some(ActiveDevice { name: s("name"), activated_at: s("activated_at") })
}

/// A `200` answer of the license function, without its token. Times are the server's ISO 8601 strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerStatus {
    Licensed { updates_until: String },
    Trial { ends_at: String },
    /// The account owns a license, but another Mac (or none) is the active one.
    ActivationRequired { active_device: Option<ActiveDevice> },
    TrialAvailable,
    TrialExpired { ended_at: String },
    Deactivated,
}

impl ServerStatus {
    /// The contract's `state` value.
    pub fn name(&self) -> &'static str {
        match self {
            ServerStatus::Licensed { .. } => "licensed",
            ServerStatus::Trial { .. } => "trial",
            ServerStatus::ActivationRequired { .. } => "activation_required",
            ServerStatus::TrialAvailable => "trial_available",
            ServerStatus::TrialExpired { .. } => "trial_expired",
            ServerStatus::Deactivated => "deactivated",
        }
    }

    /// The contract's JSON shape (without a token); [`ServerStatus::from_json`] reads it back.
    pub fn to_json(&self) -> Value {
        match self {
            ServerStatus::Licensed { updates_until } => json!({"state": "licensed", "license": {"updates_until": updates_until}}),
            ServerStatus::Trial { ends_at } => json!({"state": "trial", "trial_ends_at": ends_at}),
            ServerStatus::ActivationRequired { active_device } => {
                json!({"state": "activation_required", "active_device": active_device.as_ref().map(|d| json!({"name": d.name, "activated_at": d.activated_at}))})
            }
            ServerStatus::TrialAvailable => json!({"state": "trial_available"}),
            ServerStatus::TrialExpired { ended_at } => json!({"state": "trial_expired", "trial_ended_at": ended_at}),
            ServerStatus::Deactivated => json!({"state": "deactivated"}),
        }
    }

    pub fn from_json(v: &Value) -> Option<ServerStatus> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        Some(match v.get("state")?.as_str()? {
            "licensed" => ServerStatus::Licensed { updates_until: v.pointer("/license/updates_until").and_then(Value::as_str).unwrap_or("").to_string() },
            "trial" => ServerStatus::Trial { ends_at: s("trial_ends_at") },
            "activation_required" => ServerStatus::ActivationRequired { active_device: parse_device(v.get("active_device")) },
            "trial_available" => ServerStatus::TrialAvailable,
            "trial_expired" => ServerStatus::TrialExpired { ended_at: s("trial_ended_at") },
            "deactivated" => ServerStatus::Deactivated,
            _ => return None,
        })
    }
}

/// A `200` answer: the state, and the token for the states that allow use (`licensed`, `trial`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub status: ServerStatus,
    pub token: Option<String>,
}

impl Answer {
    pub fn from_json(v: &Value) -> Option<Answer> {
        let status = ServerStatus::from_json(v)?;
        let token = v.get("token").and_then(Value::as_str).map(String::from);
        let needs_token = matches!(status, ServerStatus::Licensed { .. } | ServerStatus::Trial { .. });
        (needs_token == token.is_some()).then_some(Answer { status, token })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LicenseError {
    /// This build has no license keys.
    NotConfigured,
    /// The machine's hardware id could not be read.
    MachineUnavailable,
    /// Offline, server down (5xx), rate limited (429), an unexpected answer, or another refusal.
    Service(AuthError),
    /// 401: the access token was missing or not accepted.
    Unauthorized,
    /// 400: malformed body or machine id.
    BadRequest,
    /// 403: this account or this Mac already had its trial.
    TrialUsed,
    /// 403: `activate` without a license.
    NoLicense,
    /// 403: the license was revoked (refund). The cached token is deleted.
    Revoked,
    /// 409: another Mac is active; `activate` with `replace` moves the license here.
    DeviceLimit { active_device: Option<ActiveDevice> },
    /// The server's token does not verify for this build, machine and account; nothing was stored.
    UntrustedToken(TokenError),
}

impl LicenseError {
    fn from_refusal(r: Refusal) -> LicenseError {
        let code = r.body.get("error").and_then(Value::as_str).unwrap_or("");
        match (r.status, code) {
            (_, "trial_used") => LicenseError::TrialUsed,
            (_, "no_license") => LicenseError::NoLicense,
            (_, "revoked") => LicenseError::Revoked,
            (_, "device_limit") | (409, _) => LicenseError::DeviceLimit { active_device: parse_device(r.body.get("active_device")) },
            (_, "bad_request") | (400, _) => LicenseError::BadRequest,
            (_, "unauthorized") | (401, _) => LicenseError::Unauthorized,
            _ => LicenseError::Service(r.error),
        }
    }

    /// A stable code for the page.
    pub fn code(&self) -> &'static str {
        match self {
            LicenseError::NotConfigured => "not_configured",
            LicenseError::MachineUnavailable => "machine_unavailable",
            LicenseError::Service(AuthError::RateLimited) => "rate_limited",
            LicenseError::Service(AuthError::Network(_)) => "offline",
            LicenseError::Service(_) => "server_error",
            LicenseError::Unauthorized => "unauthorized",
            LicenseError::BadRequest => "bad_request",
            LicenseError::TrialUsed => "trial_used",
            LicenseError::NoLicense => "no_license",
            LicenseError::Revoked => "revoked",
            LicenseError::DeviceLimit { .. } => "device_limit",
            LicenseError::UntrustedToken(_) => "untrusted_token",
        }
    }

    pub fn user_message(&self) -> String {
        match self {
            LicenseError::NotConfigured => "Licensing is not available in this build.".into(),
            LicenseError::MachineUnavailable => "Vibe Play could not read this Mac's hardware id, so it cannot be activated.".into(),
            LicenseError::Service(AuthError::Network(_)) => "No connection. Vibe Play checks your license again when you are back online.".into(),
            LicenseError::Service(AuthError::RateLimited) => "Too many requests. Try again in a few minutes.".into(),
            LicenseError::Service(AuthError::Rejected { .. }) | LicenseError::Service(AuthError::Unavailable) => "The license service is not responding. Try again in a moment.".into(),
            LicenseError::Service(e) => e.user_message(),
            LicenseError::Unauthorized => "Your session expired. Sign out and sign in again.".into(),
            LicenseError::BadRequest => "The license service could not identify this Mac. Try again, or contact support.".into(),
            LicenseError::TrialUsed => "The free trial was already used on this account or this Mac.".into(),
            LicenseError::NoLicense => format!("This account has no license yet. Buy Vibe Play ({PRICE}) to activate this Mac."),
            LicenseError::Revoked => "This license was revoked (refunded). Buy Vibe Play to continue.".into(),
            LicenseError::DeviceLimit { active_device } => match active_device.as_ref().filter(|d| !d.name.is_empty()) {
                Some(d) => format!("Your license is active on another Mac ({}). Choose Replace other Mac to move it here.", d.name),
                None => "Your license is active on another Mac. Choose Replace other Mac to move it here.".into(),
            },
            LicenseError::UntrustedToken(_) => "The license service's answer could not be verified. Update Vibe Play or try again later.".into(),
        }
    }
}

impl fmt::Display for LicenseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.user_message())
    }
}

impl std::error::Error for LicenseError {}

/// One request's body fields besides the action.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub action: Action,
    pub machine_id: &'a str,
    /// Shown in the dashboard; at most 80 characters are sent, none when empty.
    pub device_name: &'a str,
    /// At most 32 characters are sent, none when empty.
    pub app_version: &'a str,
}

/// `POST /functions/v1/license` with the signed-in user's access token (the publishable key goes in `apikey`, as for every call).
pub fn call(client: &Client, access_token: &str, req: &Request) -> Result<Answer, LicenseError> {
    let mut body = json!({"action": req.action.name(), "machine_id": req.machine_id});
    let device: String = req.device_name.chars().take(80).collect();
    let version: String = req.app_version.chars().take(32).collect();
    if !device.is_empty() {
        body["device_name"] = json!(device);
    }
    if !version.is_empty() {
        body["app_version"] = json!(version);
    }
    if let Action::Activate { replace: true } = req.action {
        body["replace"] = json!(true);
    }
    match client.call_detailed("POST", FUNCTION_PATH, Some(access_token), Some(body)) {
        Ok(v) => Answer::from_json(&v).ok_or(LicenseError::Service(AuthError::Unavailable)),
        Err(r) => Err(LicenseError::from_refusal(r)),
    }
}

// ── the cache and the app-facing service ─────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
struct Cache {
    /// The account the token and the server's answer belong to.
    user_id: String,
    token: Option<String>,
    /// The highest `iat` seen on this machine (clock-rollback guard); kept across accounts.
    last_seen_iat: i64,
    /// When the server last answered (unix seconds).
    checked_at: i64,
    server: Option<ServerStatus>,
}

/// The license as the app sees it: the build's keys, this machine, and the cache in `license.json`. Blocking network methods are for
/// worker threads; [`Licensing::state`] and [`Licensing::view`] are local and instant.
pub struct Licensing {
    dir: PathBuf,
    keys: PublicKeys,
    release_date: i64,
    machine_id: String,
    cache: Mutex<Cache>,
}

impl Licensing {
    /// The production configuration: compiled keys and release date, this machine's id (read only when licensing is configured).
    pub fn from_build(dir: PathBuf) -> Licensing {
        let keys = PublicKeys::from_build();
        let machine = if keys.is_configured() { machine_id().unwrap_or_default() } else { String::new() };
        Licensing::new(dir, keys, RELEASE_DATE, machine)
    }

    /// `machine_id` empty: unknown (every token then fails as [`TokenError::WrongMachine`] and requests are refused locally).
    pub fn new(dir: PathBuf, keys: PublicKeys, release_date: i64, machine_id: String) -> Licensing {
        let lic = Licensing { dir, keys, release_date, machine_id, cache: Mutex::new(Cache::default()) };
        *lic.lock() = lic.load();
        lic
    }

    pub fn is_configured(&self) -> bool {
        self.keys.is_configured()
    }

    pub fn machine_id(&self) -> &str {
        &self.machine_id
    }

    fn path(&self) -> PathBuf {
        self.dir.join(CACHE_FILE)
    }

    fn lock(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn load(&self) -> Cache {
        let Some(v) = std::fs::read_to_string(self.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return Cache::default() };
        Cache {
            user_id: v.get("userId").and_then(Value::as_str).unwrap_or("").to_string(),
            token: v.get("token").and_then(Value::as_str).map(String::from),
            last_seen_iat: v.get("lastSeenIat").and_then(Value::as_i64).unwrap_or(0),
            checked_at: v.get("checkedAt").and_then(Value::as_i64).unwrap_or(0),
            server: v.get("server").and_then(ServerStatus::from_json),
        }
    }

    fn save(&self, c: &Cache) {
        let doc = json!({
            "v": 1, "userId": c.user_id, "token": c.token, "lastSeenIat": c.last_seen_iat, "checkedAt": c.checked_at,
            "server": c.server.as_ref().map(ServerStatus::to_json),
        });
        let _ = waitplay_core::paths::write_atomic(&self.path(), doc.to_string().as_bytes());
    }

    /// The offline decision for `user_id` (or for whoever the cache belongs to when `None`) at `now`.
    pub fn state(&self, user_id: Option<&str>, now: i64) -> LicenseState {
        let c = self.lock().clone();
        let token = c.token.as_deref().filter(|_| user_id.map_or(true, |u| u == c.user_id));
        decide(&self.keys, &Inputs { token, now, machine_id: &self.machine_id, release_date: self.release_date, last_seen_iat: c.last_seen_iat, user_id })
    }

    /// The server's last answer for `user_id` and when it came (unix seconds), if any.
    pub fn last_answer(&self, user_id: &str) -> Option<(ServerStatus, i64)> {
        let c = self.lock();
        (c.user_id == user_id).then(|| c.server.clone().map(|s| (s, c.checked_at))).flatten()
    }

    /// Asks the license function and records the answer: a token that verifies (signature, machine, account) replaces the cached one;
    /// an answer without a token removes it (online, the server decides); `revoked` deletes the cache. Errors change nothing else.
    pub fn request(&self, client: &Client, access_token: &str, user_id: &str, action: Action) -> Result<ServerStatus, LicenseError> {
        if !self.is_configured() {
            return Err(LicenseError::NotConfigured);
        }
        if self.machine_id.is_empty() {
            return Err(LicenseError::MachineUnavailable);
        }
        let name = device_name();
        let req = Request { action, machine_id: &self.machine_id, device_name: &name, app_version: env!("CARGO_PKG_VERSION") };
        let answer = match call(client, access_token, &req) {
            Ok(a) => a,
            Err(LicenseError::Revoked) => {
                *self.lock() = Cache::default();
                let _ = std::fs::remove_file(self.path());
                return Err(LicenseError::Revoked);
            }
            Err(e) => return Err(e),
        };
        let iat = match &answer.token {
            Some(t) => {
                let claims = verify(t, &self.keys, &self.machine_id).map_err(LicenseError::UntrustedToken)?;
                if claims.sub != user_id {
                    return Err(LicenseError::UntrustedToken(TokenError::WrongAccount));
                }
                claims.iat
            }
            None => 0,
        };
        let mut c = self.lock();
        let next = Cache { user_id: user_id.to_string(), token: answer.token, last_seen_iat: c.last_seen_iat.max(iat), checked_at: now_secs(), server: Some(answer.status.clone()) };
        self.save(&next);
        *c = next;
        Ok(answer.status)
    }

    /// What the account window shows. Contains the state and the server's last answer, never a token.
    pub fn view(&self, user_id: Option<&str>, now: i64) -> Value {
        let state = self.state(user_id, now);
        let last = user_id.and_then(|u| self.last_answer(u));
        let mut v = json!({
            "configured": self.is_configured(), "state": state.name(), "allowed": state.allows_use(), "price": PRICE,
            "machineKnown": !self.machine_id.is_empty(),
            "server": last.as_ref().map(|(s, _)| s.to_json()), "checkedAt": last.as_ref().map_or(0, |(_, t)| *t),
        });
        match state {
            LicenseState::Licensed { updates_until } | LicenseState::UpdateExpired { updates_until } => v["updatesUntil"] = json!(updates_until),
            LicenseState::Trial { ends_at } => v["trialEndsAt"] = json!(ends_at),
            LicenseState::Locked { reason } => v["reason"] = json!(reason.name()),
            LicenseState::NotConfigured => {}
        }
        v
    }
}

/// Opens the pricing page ([`PRICING_URL`]) in the system browser. Only an https URL without spaces or control characters is opened.
pub fn open_pricing_page() -> bool {
    pricing_url_is_safe(PRICING_URL) && crate::service::open_system_browser(PRICING_URL)
}

fn pricing_url_is_safe(url: &str) -> bool {
    url.starts_with("https://") && url.len() > "https://".len() && !url.chars().any(|c| c.is_control() || c == ' ')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pkce::b64url;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;
    const MID: &str = "76aeed387caa74a36d1f38a84ead0599a2ad7567a56d7e435af9a2e80a6dfd23";

    fn keypair() -> Ed25519KeyPair {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
    }

    fn keys_for(kid: &str, kp: &Ed25519KeyPair) -> PublicKeys {
        PublicKeys::parse(&format!("{kid}:{}", b64url(kp.public_key().as_ref())))
    }

    fn sign_raw(kp: &Ed25519KeyPair, payload: &[u8]) -> String {
        let msg = format!("vp1.{}", b64url(payload));
        let sig = kp.sign(msg.as_bytes());
        format!("{msg}.{}", b64url(sig.as_ref()))
    }

    fn sign(kp: &Ed25519KeyPair, payload: &Value) -> String {
        sign_raw(kp, payload.to_string().as_bytes())
    }

    fn license(kid: &str) -> Value {
        json!({"v": 1, "kid": kid, "typ": "license", "sub": "user-1", "lid": "lic-1", "mid": MID, "iat": NOW - DAY, "exp": NOW + 29 * DAY, "upd": NOW + 300 * DAY})
    }

    fn trial(kid: &str) -> Value {
        json!({"v": 1, "kid": kid, "typ": "trial", "sub": "user-1", "lid": null, "mid": MID, "iat": NOW - 3600, "exp": NOW + 47 * 3600, "upd": null})
    }

    fn inputs(token: &str) -> Inputs<'_> {
        Inputs { token: Some(token), now: NOW, machine_id: MID, release_date: NOW - 30 * DAY, last_seen_iat: 0, user_id: Some("user-1") }
    }

    fn with(mut v: Value, k: &str, x: Value) -> Value {
        v[k] = x;
        v
    }

    fn invalid(e: TokenError) -> LicenseState {
        LicenseState::Locked { reason: LockReason::Invalid(e) }
    }

    #[test]
    fn a_valid_license_unlocks_until_its_update_period() {
        let kp = keypair();
        let keys = keys_for("k1", &kp);
        let t = sign(&kp, &license("k1"));
        assert_eq!(decide(&keys, &inputs(&t)), LicenseState::Licensed { updates_until: NOW + 300 * DAY });
        let c = verify(&t, &keys, MID).unwrap();
        assert_eq!((c.kind, c.sub.as_str(), c.lid.as_deref(), c.upd), (TokenKind::License, "user-1", Some("lic-1"), Some(NOW + 300 * DAY)));
        assert!(decide(&keys, &inputs(&t)).allows_use());
    }

    #[test]
    fn a_build_released_after_the_update_period_needs_a_renewal() {
        let kp = keypair();
        let keys = keys_for("k1", &kp);
        let t = sign(&kp, &license("k1"));
        let upd = NOW + 300 * DAY;
        assert_eq!(decide(&keys, &Inputs { release_date: upd, ..inputs(&t) }), LicenseState::Licensed { updates_until: upd }, "released on the last day: eligible");
        let late = decide(&keys, &Inputs { release_date: upd + 1, ..inputs(&t) });
        assert_eq!(late, LicenseState::UpdateExpired { updates_until: upd });
        assert!(!late.allows_use());
        assert_eq!(decide(&keys, &Inputs { release_date: 0, ..inputs(&t) }), LicenseState::Licensed { updates_until: upd }, "no release date: always eligible");
    }

    #[test]
    fn a_token_for_another_machine_or_account_is_refused() {
        let kp = keypair();
        let keys = keys_for("k1", &kp);
        let t = sign(&kp, &license("k1"));
        let other = machine_id_for("another-mac-uuid");
        assert_eq!(decide(&keys, &Inputs { machine_id: &other, ..inputs(&t) }), invalid(TokenError::WrongMachine));
        assert_eq!(decide(&keys, &Inputs { machine_id: "", ..inputs(&t) }), invalid(TokenError::WrongMachine), "unknown machine id never matches");
        assert_eq!(decide(&keys, &Inputs { user_id: Some("user-2"), ..inputs(&t) }), invalid(TokenError::WrongAccount));
        assert!(decide(&keys, &Inputs { user_id: None, ..inputs(&t) }).allows_use(), "no account given: not checked");
    }

    #[test]
    fn signatures_must_come_from_a_known_key_and_cover_the_payload() {
        let (kp, stranger) = (keypair(), keypair());
        let keys = keys_for("k1", &kp);
        assert_eq!(decide(&keys, &inputs(&sign(&stranger, &license("k1")))), invalid(TokenError::BadSignature), "right kid, wrong key");
        assert_eq!(decide(&keys, &inputs(&sign(&kp, &license("k9")))), invalid(TokenError::UnknownKey));
        // a payload changed after signing (a longer update period) keeps the old signature
        let good = sign(&kp, &license("k1"));
        let sig = good.rsplit('.').next().unwrap();
        let forged = format!("vp1.{}.{sig}", b64url(with(license("k1"), "upd", json!(NOW + 9999 * DAY)).to_string().as_bytes()));
        assert_eq!(decide(&keys, &inputs(&forged)), invalid(TokenError::BadSignature));
        // a flipped signature bit
        let mut raw = b64url_decode(sig).unwrap();
        raw[10] ^= 1;
        let flipped = format!("{}.{}", &good[..good.len() - sig.len() - 1], b64url(&raw));
        assert_eq!(decide(&keys, &inputs(&flipped)), invalid(TokenError::BadSignature));
        // key rotation: two keys, either verifies its own tokens
        let keys2 = PublicKeys::parse(&format!("old:{},new:{}", b64url(stranger.public_key().as_ref()), b64url(kp.public_key().as_ref())));
        assert!(decide(&keys2, &inputs(&sign(&kp, &license("new")))).allows_use());
        assert!(decide(&keys2, &inputs(&sign(&stranger, &license("old")))).allows_use());
        assert_eq!(decide(&keys2, &inputs(&sign(&kp, &license("old")))), invalid(TokenError::BadSignature));
    }

    #[test]
    fn expiry_ends_licenses_and_trials() {
        let kp = keypair();
        let keys = keys_for("k1", &kp);
        let lic = sign(&kp, &license("k1"));
        assert_eq!(decide(&keys, &Inputs { now: NOW + 29 * DAY, ..inputs(&lic) }), invalid(TokenError::Expired), "now == exp is expired");
        assert!(decide(&keys, &Inputs { now: NOW + 29 * DAY - 1, ..inputs(&lic) }).allows_use());
        let tr = sign(&kp, &trial("k1"));
        assert_eq!(decide(&keys, &inputs(&tr)), LicenseState::Trial { ends_at: NOW + 47 * 3600 });
        assert_eq!(decide(&keys, &Inputs { now: NOW + 47 * 3600, ..inputs(&tr) }), LicenseState::Locked { reason: LockReason::TrialEnded });
        // a trial is not subject to the release date
        assert!(decide(&keys, &Inputs { release_date: NOW + 999 * DAY, ..inputs(&tr) }).allows_use());
    }

    #[test]
    fn a_clock_set_back_more_than_an_hour_invalidates_the_token() {
        let kp = keypair();
        let keys = keys_for("k1", &kp);
        let t = sign(&kp, &license("k1")); // iat = NOW - DAY
        // the newest iat seen is ahead of the clock
        let seen = NOW + 2 * DAY;
        assert_eq!(decide(&keys, &Inputs { last_seen_iat: seen, ..inputs(&t) }), invalid(TokenError::ClockRollback));
        assert!(decide(&keys, &Inputs { last_seen_iat: NOW + 3600, ..inputs(&t) }).allows_use(), "within the hour's tolerance");
        assert_eq!(decide(&keys, &Inputs { last_seen_iat: NOW + 3601, ..inputs(&t) }), invalid(TokenError::ClockRollback));
        // the token's own iat counts as seen: a clock set before it was issued
        assert_eq!(decide(&keys, &Inputs { now: NOW - DAY - 3601, ..inputs(&t) }), invalid(TokenError::ClockRollback));
    }

    #[test]
    fn malformed_tokens_are_refused_without_panicking() {
        let kp = keypair();
        let keys = keys_for("k1", &kp);
        let good = sign(&kp, &license("k1"));
        let (p64, s64) = { let mut it = good.split('.').skip(1); (it.next().unwrap().to_string(), it.next().unwrap().to_string()) };
        let cases = [
            String::new(),
            "vp1".into(),
            "vp1..".into(),
            format!("vp2.{p64}.{s64}"),
            format!("vp1.{p64}.{s64}.x"),
            format!("vp1.{p64}"),
            format!("vp1.{p64}=.{s64}"),
            format!("vp1.{p64}.{s64}="),
            format!("vp1.{p64}.{}", &s64[..20]),
            format!("vp1.{}.{s64}", p64.replace(|c: char| c.is_ascii_alphabetic(), "+")),
            sign_raw(&kp, b"not json"),
            sign_raw(&kp, b"[1,2]"),
            "x".repeat(5000),
        ];
        for t in &cases {
            assert_eq!(decide(&keys, &inputs(t)), invalid(TokenError::Malformed), "{t:.60}");
        }
        // signed, but fields missing or of the wrong type
        let mut missing_sub = license("k1");
        missing_sub.as_object_mut().unwrap().remove("sub");
        for p in [missing_sub, with(license("k1"), "typ", json!("pro")), with(license("k1"), "exp", json!("soon")), with(license("k1"), "upd", Value::Null), with(license("k1"), "lid", json!(7))] {
            assert_eq!(decide(&keys, &inputs(&sign(&kp, &p))), invalid(TokenError::Malformed), "{p}");
        }
        assert_eq!(decide(&keys, &inputs(&sign(&kp, &with(license("k1"), "v", json!(2))))), invalid(TokenError::UnsupportedVersion));
        assert_eq!(decide(&keys, &Inputs { token: None, ..inputs("") }), LicenseState::Locked { reason: LockReason::NoToken });
    }

    #[test]
    fn without_keys_nothing_is_locked_but_a_broken_key_value_locks() {
        let kp = keypair();
        let t = sign(&kp, &license("k1"));
        assert_eq!(decide(&PublicKeys::parse(""), &inputs(&t)), LicenseState::NotConfigured);
        assert_eq!(decide(&PublicKeys::parse("  "), &Inputs { token: None, ..inputs("") }), LicenseState::NotConfigured);
        let broken = PublicKeys::parse("k1:not-a-key");
        assert!(broken.is_configured() && broken.kids().is_empty());
        assert_eq!(decide(&broken, &inputs(&t)), invalid(TokenError::UnknownKey));
    }

    #[test]
    fn public_keys_accept_standard_and_url_base64() {
        let raw: Vec<u8> = (0..32).map(|i| (i * 37 + 250) as u8).collect();
        let std_padded = {
            let url = b64url(&raw);
            format!("{}=", url.replace('-', "+").replace('_', "/"))
        };
        let keys = PublicKeys::parse(&format!(" a : {std_padded} , b:{} , c:short, :{}", b64url(&raw), b64url(&raw)));
        assert_eq!(keys.kids(), vec!["a", "b"]);
        assert_eq!(keys.get("a"), keys.get("b"));
        assert_eq!(keys.get("a").unwrap().as_slice(), raw.as_slice());
    }

    #[test]
    fn release_dates_parse_as_dates_or_seconds() {
        assert_eq!(parse_release_date("1970-01-01"), Some(0));
        assert_eq!(parse_release_date("2026-12-09"), Some(1_796_774_400));
        assert_eq!(parse_release_date("2024-02-29"), Some(1_709_164_800));
        assert_eq!(parse_release_date("1700000000"), Some(1_700_000_000));
        for bad in ["", "2023-02-29", "2026-13-01", "2026-00-10", "2026-1-1", "26-12-09", "yesterday", "-5", "1234567890123"] {
            assert_eq!(parse_release_date(bad), None, "{bad}");
        }
        assert!(RELEASE_DATE >= 0);
    }

    #[test]
    fn the_machine_id_is_a_domain_separated_hash_of_the_platform_uuid() {
        assert_eq!(machine_id_for("12345678-ABCD-4EF0-9876-0123456789AB"), MID);
        let ioreg = "+-o J314sAP  <class IOPlatformExpertDevice, id 0x100000000>\n    {\n      \"IOPlatformSerialNumber\" = \"C02XXXX\"\n      \"IOPlatformUUID\" = \"12345678-ABCD-4EF0-9876-0123456789AB\"\n    }\n";
        assert_eq!(uuid_from_ioreg(ioreg).as_deref(), Some("12345678-ABCD-4EF0-9876-0123456789AB"));
        let reg = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Cryptography\r\n    MachineGuid    REG_SZ    0a1b2c3d-1111-2222-3333-444455556666\r\n\r\n";
        assert_eq!(guid_from_reg(reg).as_deref(), Some("0a1b2c3d-1111-2222-3333-444455556666"));
        assert_eq!(uuid_from_ioreg("\"IOPlatformUUID\" = \"$(rm -rf)\""), None);
        assert_eq!(guid_from_reg("nothing here"), None);
    }

    #[test]
    fn this_machine_has_an_id() {
        // Windows (CI and dev PCs) and macOS both expose one; the hash is stable between calls
        if cfg!(any(windows, target_os = "macos")) {
            let a = machine_id().expect("platform uuid readable");
            assert_eq!(a.len(), 64);
            assert!(a.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
            assert_eq!(machine_id().unwrap(), a);
        }
    }

    #[test]
    fn server_states_round_trip_through_the_cache_shape() {
        let all = [
            ServerStatus::Licensed { updates_until: "2027-12-09T00:00:00Z".into() },
            ServerStatus::Trial { ends_at: "2026-12-11T00:00:00Z".into() },
            ServerStatus::ActivationRequired { active_device: Some(ActiveDevice { name: "Studio Mac".into(), activated_at: "2026-12-01T00:00:00Z".into() }) },
            ServerStatus::ActivationRequired { active_device: None },
            ServerStatus::TrialAvailable,
            ServerStatus::TrialExpired { ended_at: "2026-12-08T00:00:00Z".into() },
            ServerStatus::Deactivated,
        ];
        for s in all {
            assert_eq!(ServerStatus::from_json(&s.to_json()), Some(s.clone()), "{}", s.name());
        }
        assert_eq!(ServerStatus::from_json(&json!({"state": "pro"})), None);
        assert_eq!(Answer::from_json(&json!({"state": "licensed"})), None, "licensed without a token");
        assert_eq!(Answer::from_json(&json!({"state": "trial_available", "token": "vp1.a.b"})), None, "a token where none belongs");
    }

    #[test]
    fn only_an_https_pricing_url_is_opened() {
        assert!(pricing_url_is_safe(PRICING_URL), "{PRICING_URL}");
        for bad in ["http://vibeplay.app/pricing", "https://", "file:///etc/passwd", "https://x.y/a b", "https://x.y/\n"] {
            assert!(!pricing_url_is_safe(bad), "{bad}");
        }
    }
}
