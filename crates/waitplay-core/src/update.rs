// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Update check: is there a newer Vibe Play release on GitHub?
//!
//! Open Island lets Sparkle check an appcast and replace the app. Vibe Play does less on purpose: it asks GitHub for the latest release
//! (one unauthenticated request), compares the version and, when there is a newer one, tells the user and opens the release page in the
//! browser. It never downloads or runs anything.
//!
//! This module is pure (no network, no clock): the request lives in the app (`updater.rs`), which passes the response and the time in. It
//! holds the version comparison, the parsing of the release, the persisted state and the rate-limit rules:
//!
//! * the automatic check runs at most once a day, and retries a failure no sooner than an hour later;
//! * a manual check is allowed once a minute;
//! * the request is conditional (`If-None-Match`): GitHub answers `304` for an unchanged release and does not count it;
//! * when GitHub says the limit is reached, nothing is sent until the time it names (at least 15 minutes, at most 2 hours).

use crate::paths;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

pub const RELEASES_API: &str = "https://api.github.com/repos/ap5911443-jpg/Waitplay/releases/latest";
pub const RELEASES_PAGE: &str = "https://github.com/ap5911443-jpg/Waitplay/releases";

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const HOUR_MS: i64 = 60 * 60 * 1000;
const MANUAL_COOLDOWN_MS: i64 = 60 * 1000;
const MIN_BACKOFF_MS: i64 = 15 * 60 * 1000;
const MAX_BACKOFF_MS: i64 = 2 * HOUR_MS;

// ── versions ─────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
enum Ident {
    Num(u64),
    Text(String),
}

impl Ord for Ident {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Ident::Num(a), Ident::Num(b)) => a.cmp(b),
            (Ident::Num(_), Ident::Text(_)) => Ordering::Less, // semver: numeric identifiers sort before text ones
            (Ident::Text(_), Ident::Num(_)) => Ordering::Greater,
            (Ident::Text(a), Ident::Text(b)) => a.cmp(b),
        }
    }
}
impl PartialOrd for Ident {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A release version: `1.2.3`, `v1.2`, `1.2.3.4`, `1.2.3-rc.1`. Build metadata (`+...`) is ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    nums: Vec<u64>,
    pre: Vec<Ident>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Version> {
        let t = text.trim();
        let t = t.strip_prefix(['v', 'V']).unwrap_or(t);
        let t = t.split('+').next().unwrap_or("");
        let (core, pre) = match t.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (t, None),
        };
        let nums: Option<Vec<u64>> = core.split('.').map(|p| if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) { None } else { p.parse().ok() }).collect();
        let nums = nums?;
        if nums.is_empty() || nums.len() > 4 {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(p) => {
                let ids: Option<Vec<Ident>> = p
                    .split('.')
                    .map(|i| {
                        if i.is_empty() || !i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                            None
                        } else if i.bytes().all(|b| b.is_ascii_digit()) {
                            i.parse().ok().map(Ident::Num)
                        } else {
                            Some(Ident::Text(i.to_ascii_lowercase()))
                        }
                    })
                    .collect();
                ids?
            }
        };
        Some(Version { nums, pre })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let n = self.nums.len().max(other.nums.len());
        for i in 0..n {
            let (a, b) = (self.nums.get(i).copied().unwrap_or(0), other.nums.get(i).copied().unwrap_or(0));
            match a.cmp(&b) {
                Ordering::Equal => {}
                o => return o,
            }
        }
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater, // 1.0.0 is newer than 1.0.0-rc.1
            (false, true) => Ordering::Less,
            (false, false) => self.pre.cmp(&other.pre),
        }
    }
}
impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Is `latest` a newer version than `current`? Anything that is not a version is never newer.
pub fn is_newer(current: &str, latest: &str) -> bool {
    match (Version::parse(current), Version::parse(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

// ── the release ──────────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub url: String,
}

/// The release page the app may open: the project's own releases on GitHub over https. Anything else is replaced by the releases list.
pub fn safe_release_url(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    let ok = lower.starts_with("https://github.com/ap5911443-jpg/waitplay/releases") && !url.chars().any(|c| c.is_control() || c.is_whitespace());
    if ok {
        url.to_string()
    } else {
        RELEASES_PAGE.to_string()
    }
}

/// Reads GitHub's `releases/latest` answer. Drafts and pre-releases are not offered (the endpoint does not return them either).
pub fn parse_release(body: &str) -> Result<Option<Release>, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("not a release ({})", e))?;
    if v.get("draft").and_then(|d| d.as_bool()) == Some(true) || v.get("prerelease").and_then(|d| d.as_bool()) == Some(true) {
        return Ok(None);
    }
    let tag = v.get("tag_name").and_then(|t| t.as_str()).ok_or("the answer has no release tag")?;
    if tag.len() > 64 || Version::parse(tag).is_none() {
        return Err(format!("the release tag {:?} is not a version", tag.chars().take(32).collect::<String>()));
    }
    let url = safe_release_url(v.get("html_url").and_then(|u| u.as_str()).unwrap_or(""));
    Ok(Some(Release { tag: tag.to_string(), url }))
}

// ── what the network said ────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fetched {
    Release { body: String, etag: Option<String> },
    NotModified,
    /// No release has been published yet.
    NotFound,
    /// GitHub's rate limit: wait this many seconds (from `Retry-After`, or until `X-RateLimit-Reset`), when it said.
    RateLimited { wait_secs: Option<u64> },
    Failed(String),
}

/// Turns an error answer of GitHub into what the state needs. `retry_after` is the `Retry-After` header (seconds), `remaining` and `reset`
/// are `X-RateLimit-Remaining` and `X-RateLimit-Reset` (epoch seconds). A 403 is a rate limit only when GitHub says so; any other 403 is
/// an ordinary failure.
pub fn classify_status(status: u16, retry_after: Option<&str>, remaining: Option<&str>, reset: Option<&str>, now_secs: u64) -> Fetched {
    let retry = retry_after.and_then(|s| s.trim().parse::<u64>().ok());
    let exhausted = remaining.is_some_and(|r| r.trim() == "0");
    match status {
        404 => Fetched::NotFound,
        429 | 403 if status == 429 || exhausted || retry.is_some() => {
            let until_reset = reset.and_then(|s| s.trim().parse::<u64>().ok()).map(|r| r.saturating_sub(now_secs));
            Fetched::RateLimited { wait_secs: retry.or(until_reset) }
        }
        other => Fetched::Failed(format!("GitHub answered with status {}.", other)),
    }
}

// ── persisted state ──────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateState {
    /// Last answer that came from GitHub (a release or "not modified"), ms since the epoch.
    pub checked_at_ms: i64,
    /// Last failed attempt, ms.
    pub failed_at_ms: i64,
    /// No request before this moment, ms (GitHub's rate limit).
    pub backoff_until_ms: i64,
    pub etag: String,
    pub latest_tag: String,
    pub latest_url: String,
    /// The version the quiet notice was shown for: it is shown once per version.
    pub notified_tag: String,
}

pub fn state_path() -> PathBuf {
    paths::app_support_dir().join("update-check.json")
}

impl UpdateState {
    pub fn load() -> UpdateState {
        Self::load_from(&state_path())
    }
    pub fn load_from(path: &Path) -> UpdateState {
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&state_path())
    }
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        paths::write_atomic(path, &serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)
    }

    /// The moment the next automatic check may run.
    pub fn next_auto_ms(&self) -> i64 {
        let after_success = if self.checked_at_ms > 0 { self.checked_at_ms + DAY_MS } else { 0 };
        let after_failure = if self.failed_at_ms > self.checked_at_ms { self.failed_at_ms + HOUR_MS } else { 0 };
        after_success.max(after_failure).max(self.backoff_until_ms)
    }
    pub fn auto_due(&self, now_ms: i64) -> bool {
        now_ms >= self.next_auto_ms()
    }

    /// A manual check: `Ok` when it may go ahead, `Err(seconds to wait)` when it was asked for too soon after the last attempt or while GitHub
    /// says to wait.
    pub fn manual_allowed(&self, now_ms: i64) -> Result<(), u64> {
        let last = self.checked_at_ms.max(self.failed_at_ms);
        let ready = (last + MANUAL_COOLDOWN_MS).max(self.backoff_until_ms);
        if now_ms >= ready {
            Ok(())
        } else {
            Err(((ready - now_ms) as u64).div_ceil(1000))
        }
    }

    /// The newer release this state already knows about (from an earlier check), if any.
    pub fn known_update(&self, current: &str) -> Option<Release> {
        (!self.latest_tag.is_empty() && is_newer(current, &self.latest_tag)).then(|| Release { tag: self.latest_tag.clone(), url: safe_release_url(&self.latest_url) })
    }

    /// Records the answer. Returns what the page should say.
    pub fn apply(&mut self, current: &str, fetched: Fetched, now_ms: i64) -> Status {
        match fetched {
            Fetched::Release { body, etag } => match parse_release(&body) {
                Ok(Some(r)) => {
                    self.checked_at_ms = now_ms;
                    self.backoff_until_ms = 0;
                    self.etag = etag.unwrap_or_default();
                    self.latest_tag = r.tag;
                    self.latest_url = r.url;
                }
                Ok(None) => {
                    self.checked_at_ms = now_ms;
                    self.etag.clear();
                    self.latest_tag.clear();
                    self.latest_url.clear();
                }
                Err(e) => {
                    self.failed_at_ms = now_ms;
                    return Status::Error(e);
                }
            },
            Fetched::NotModified => {
                self.checked_at_ms = now_ms;
                self.backoff_until_ms = 0;
            }
            Fetched::NotFound => {
                self.checked_at_ms = now_ms;
                self.etag.clear();
                self.latest_tag.clear();
                self.latest_url.clear();
            }
            Fetched::RateLimited { wait_secs } => {
                let wait = wait_secs.map_or(MIN_BACKOFF_MS, |s| (s.min(i64::MAX as u64 / 2000) as i64 * 1000).clamp(MIN_BACKOFF_MS, MAX_BACKOFF_MS));
                self.backoff_until_ms = now_ms + wait;
                self.failed_at_ms = now_ms;
                return Status::Error("GitHub is limiting requests right now. Vibe Play will try again later.".into());
            }
            Fetched::Failed(e) => {
                self.failed_at_ms = now_ms;
                return Status::Error(e);
            }
        }
        self.status(current)
    }

    pub fn status(&self, current: &str) -> Status {
        match self.known_update(current) {
            Some(r) => Status::Available(r),
            None => Status::UpToDate,
        }
    }

    /// The release to mention in the one quiet notice, and the record that it was mentioned. `None` when there is nothing new or the
    /// user was already told about this version.
    pub fn take_notice(&mut self, current: &str) -> Option<Release> {
        let r = self.known_update(current)?;
        if self.notified_tag == r.tag {
            return None;
        }
        self.notified_tag = r.tag.clone();
        Some(r)
    }
}

/// What the settings page shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing known yet (no check has run).
    Unknown,
    Checking,
    UpToDate,
    Available(Release),
    Error(String),
}

impl Status {
    /// The `update` object of the settings state: `state` is one of unknown, checking, upToDate, available, error.
    pub fn to_json(&self, checked_at_ms: i64) -> serde_json::Value {
        use serde_json::json;
        match self {
            Status::Unknown => json!({"state": "unknown", "detail": "", "latest": "", "checkedAt": checked_at_ms}),
            Status::Checking => json!({"state": "checking", "detail": "", "latest": "", "checkedAt": checked_at_ms}),
            Status::UpToDate => json!({"state": "upToDate", "detail": "", "latest": "", "checkedAt": checked_at_ms}),
            Status::Available(r) => json!({"state": "available", "detail": "", "latest": r.tag.trim_start_matches(['v', 'V']), "checkedAt": checked_at_ms}),
            Status::Error(e) => json!({"state": "error", "detail": e, "latest": "", "checkedAt": checked_at_ms}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_versions_are_found_by_number_not_by_text() {
        assert!(is_newer("0.2.0", "v0.2.1"));
        assert!(is_newer("0.9.0", "0.10.0"));
        assert!(is_newer("0.2.0", "1.0"));
        assert!(is_newer("1.2.3", "1.2.3.1"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.2.0", "v0.2"));
        assert!(!is_newer("0.2.1", "0.2.0"));
        assert!(!is_newer("1.0.0", "0.99.99"));
    }

    #[test]
    fn a_pre_release_is_older_than_its_release_and_ordered_like_semver() {
        assert!(is_newer("1.0.0-rc.1", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0-rc.1"));
        assert!(is_newer("1.0.0-rc.1", "1.0.0-rc.2"));
        assert!(is_newer("1.0.0-rc.2", "1.0.0-rc.10"));
        assert!(is_newer("1.0.0-alpha", "1.0.0-beta"));
        assert!(is_newer("1.0.0-1", "1.0.0-alpha"));
        assert!(is_newer("0.2.0", "0.3.0-beta.1"), "a newer line is newer even as a beta");
    }

    #[test]
    fn build_metadata_and_case_of_the_v_are_ignored() {
        assert!(!is_newer("0.2.0+45", "V0.2.0"));
        assert!(is_newer("0.2.0+45", "v0.2.1+1"));
    }

    #[test]
    fn text_that_is_not_a_version_is_never_newer() {
        for bad in ["", "latest", "release-3", "1..2", "1.x", "1.2.3.4.5", "v", "-1", "1.2.3-", "1.2.3-a..b", "99999999999999999999.0"] {
            assert!(!is_newer("0.2.0", bad), "{:?}", bad);
            assert!(!is_newer(bad, "9.9.9"), "{:?}", bad);
        }
    }

    const RELEASE: &str = r#"{"tag_name":"v0.3.0","name":"Vibe Play 0.3.0","draft":false,"prerelease":false,"html_url":"https://github.com/ap5911443-jpg/Waitplay/releases/tag/v0.3.0","assets":[]}"#;

    #[test]
    fn a_release_answer_is_read_and_its_page_checked() {
        let r = parse_release(RELEASE).unwrap().unwrap();
        assert_eq!((r.tag.as_str(), r.url.as_str()), ("v0.3.0", "https://github.com/ap5911443-jpg/Waitplay/releases/tag/v0.3.0"));
        // a page somewhere else is never offered
        let evil = RELEASE.replace("https://github.com/ap5911443-jpg", "https://evil.example");
        assert_eq!(parse_release(&evil).unwrap().unwrap().url, RELEASES_PAGE);
        assert_eq!(safe_release_url("https://github.com/ap5911443-jpg/Waitplay/releases/tag/v1 x"), RELEASES_PAGE);
        assert_eq!(safe_release_url("javascript:alert(1)"), RELEASES_PAGE);
        assert_eq!(parse_release(&RELEASE.replace("\"prerelease\":false", "\"prerelease\":true")).unwrap(), None);
        assert!(parse_release("{}").is_err());
        assert!(parse_release("<html>").is_err());
        assert!(parse_release(r#"{"tag_name":"nightly"}"#).is_err());
    }

    fn answer() -> Fetched {
        Fetched::Release { body: RELEASE.into(), etag: Some("W/\"abc\"".into()) }
    }

    #[test]
    fn a_newer_release_is_reported_once_and_remembered() {
        let mut s = UpdateState::default();
        let st = s.apply("0.2.0", answer(), 1_000);
        assert_eq!(st, Status::Available(Release { tag: "v0.3.0".into(), url: "https://github.com/ap5911443-jpg/Waitplay/releases/tag/v0.3.0".into() }));
        assert_eq!((s.etag.as_str(), s.checked_at_ms), ("W/\"abc\"", 1_000));
        // the quiet notice: once per version
        assert_eq!(s.take_notice("0.2.0").unwrap().tag, "v0.3.0");
        assert_eq!(s.take_notice("0.2.0"), None);
        // the user installed it: nothing to say any more
        assert_eq!(s.status("0.3.0"), Status::UpToDate);
        assert_eq!(s.take_notice("0.3.0"), None);
        // an even newer one is a new notice
        s.apply("0.3.0", Fetched::Release { body: RELEASE.replace("0.3.0", "0.4.0"), etag: None }, 2_000);
        assert_eq!(s.take_notice("0.3.0").unwrap().tag, "v0.4.0");
    }

    #[test]
    fn not_modified_keeps_the_known_release_and_an_older_release_is_up_to_date() {
        let mut s = UpdateState::default();
        s.apply("0.2.0", answer(), 1_000);
        let st = s.apply("0.2.0", Fetched::NotModified, 5_000);
        assert!(matches!(st, Status::Available(_)));
        assert_eq!(s.checked_at_ms, 5_000);
        assert_eq!(UpdateState::default().apply("0.3.0", answer(), 1), Status::UpToDate);
        assert_eq!(UpdateState::default().apply("0.2.0", Fetched::NotFound, 1), Status::UpToDate);
    }

    #[test]
    fn the_automatic_check_runs_once_a_day_and_retries_a_failure_after_an_hour() {
        let mut s = UpdateState::default();
        assert!(s.auto_due(0), "never checked");
        s.apply("0.2.0", answer(), 10_000_000);
        assert!(!s.auto_due(10_000_000 + DAY_MS - 1));
        assert!(s.auto_due(10_000_000 + DAY_MS));
        let mut f = UpdateState::default();
        let st = f.apply("0.2.0", Fetched::Failed("offline".into()), 5_000_000);
        assert_eq!(st, Status::Error("offline".into()));
        assert!(!f.auto_due(5_000_000 + HOUR_MS - 1));
        assert!(f.auto_due(5_000_000 + HOUR_MS));
        // a failure after an earlier success does not wipe what is known
        s.apply("0.2.0", Fetched::Failed("offline".into()), 20_000_000);
        assert!(matches!(s.status("0.2.0"), Status::Available(_)));
    }

    #[test]
    fn a_manual_check_waits_a_minute_and_the_rate_limit_is_respected() {
        let mut s = UpdateState::default();
        assert_eq!(s.manual_allowed(MANUAL_COOLDOWN_MS), Ok(()));
        s.apply("0.2.0", answer(), 1_000_000);
        assert_eq!(s.manual_allowed(1_000_000 + 30_000), Err(30));
        assert_eq!(s.manual_allowed(1_000_000 + 60_000), Ok(()));
        let st = s.apply("0.2.0", Fetched::RateLimited { wait_secs: Some(3600) }, 2_000_000);
        assert!(matches!(st, Status::Error(_)));
        assert_eq!(s.backoff_until_ms, 2_000_000 + HOUR_MS);
        assert!(!s.auto_due(2_000_000 + HOUR_MS - 1) && s.manual_allowed(2_000_000 + 120_000).is_err());
        // GitHub names an absurd wait, or none: it is clamped
        s.apply("0.2.0", Fetched::RateLimited { wait_secs: Some(10_000_000) }, 3_000_000);
        assert_eq!(s.backoff_until_ms, 3_000_000 + MAX_BACKOFF_MS);
        s.apply("0.2.0", Fetched::RateLimited { wait_secs: None }, 4_000_000);
        assert_eq!(s.backoff_until_ms, 4_000_000 + MIN_BACKOFF_MS);
        // a good answer lifts the backoff
        s.apply("0.2.0", Fetched::NotModified, 9_000_000);
        assert_eq!(s.backoff_until_ms, 0);
    }

    #[test]
    fn the_state_survives_a_restart_and_a_damaged_file() {
        let dir = std::env::temp_dir().join(format!("wp-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("update-check.json");
        assert_eq!(UpdateState::load_from(&p), UpdateState::default());
        let mut s = UpdateState::default();
        s.apply("0.2.0", answer(), 1_000);
        s.take_notice("0.2.0");
        s.save_to(&p).unwrap();
        assert_eq!(UpdateState::load_from(&p), s);
        std::fs::write(&p, "{ nope").unwrap();
        assert_eq!(UpdateState::load_from(&p), UpdateState::default());
        std::fs::write(&p, r#"{"latestTag":"v9.0.0","future":1}"#).unwrap();
        assert_eq!(UpdateState::load_from(&p).latest_tag, "v9.0.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_page_gets_a_plain_version_without_the_v() {
        let mut s = UpdateState::default();
        let j = s.apply("0.2.0", answer(), 7).to_json(s.checked_at_ms);
        assert_eq!((j["state"].as_str(), j["latest"].as_str(), j["checkedAt"].as_i64()), (Some("available"), Some("0.3.0"), Some(7)));
        assert_eq!(Status::Error("x".into()).to_json(0)["detail"], "x");
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;

    #[test]
    fn error_answers_are_told_apart() {
        assert_eq!(classify_status(404, None, None, None, 0), Fetched::NotFound);
        assert_eq!(classify_status(403, None, Some("0"), Some("1060"), 1000), Fetched::RateLimited { wait_secs: Some(60) });
        assert_eq!(classify_status(429, Some("120"), None, None, 0), Fetched::RateLimited { wait_secs: Some(120) });
        assert_eq!(classify_status(429, None, None, None, 0), Fetched::RateLimited { wait_secs: None });
        assert_eq!(classify_status(403, Some("30"), Some("5"), None, 0), Fetched::RateLimited { wait_secs: Some(30) });
        assert_eq!(classify_status(403, None, Some("12"), None, 0), Fetched::Failed("GitHub answered with status 403.".into()));
        assert_eq!(classify_status(500, None, None, None, 0), Fetched::Failed("GitHub answered with status 500.".into()));
        // a reset in the past means "now": the state clamps the wait to its minimum
        assert_eq!(classify_status(403, None, Some("0"), Some("5"), 1000), Fetched::RateLimited { wait_secs: Some(0) });
    }
}
