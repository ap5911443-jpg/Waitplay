// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The network half of the update check (the rules live in `waitplay_core::update`): one unauthenticated request to GitHub's
//! `releases/latest`, made on a worker thread. Vibe Play only learns that a newer release exists and opens its page in the browser; it
//! never downloads or runs anything, and it sends no identifier of the user (no token, no cookie, only a `User-Agent` with the version).

use serde_json::Value;
use std::io::Read;
use std::time::Duration;
use waitplay_core::update::{self, Fetched, Release, Status, UpdateState};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Updater {
    state: UpdateState,
    status: Status,
    inflight: bool,
    /// Where the state is kept (tests use a folder of their own).
    path: std::path::PathBuf,
}

impl Updater {
    pub fn new() -> Updater {
        Self::at(update::state_path())
    }

    fn at(path: std::path::PathBuf) -> Updater {
        let state = UpdateState::load_from(&path);
        // what an earlier run found is shown at once, without a request
        let status = if state.checked_at_ms == 0 { Status::Unknown } else { state.status(VERSION) };
        Updater { state, status, inflight: false, path }
    }

    /// Should a request go out now? `Some(etag)` (possibly empty) when yes; the caller then calls [`fetch_async`] and later [`Updater::finish`].
    /// An automatic check needs the setting on and its day to have passed; a manual one only the minute since the last attempt.
    pub fn begin(&mut self, manual: bool, auto_enabled: bool, now_ms: i64) -> Option<String> {
        if self.inflight {
            return None;
        }
        let go = if manual { self.state.manual_allowed(now_ms).is_ok() } else { auto_enabled && self.state.auto_due(now_ms) };
        if !go {
            return None;
        }
        self.inflight = true;
        if manual {
            self.status = Status::Checking;
        }
        Some(self.state.etag.clone())
    }

    /// Takes the answer. Returns the release to mention in the one quiet notice, when this is the first time it is seen.
    pub fn finish(&mut self, fetched: Fetched, now_ms: i64) -> Option<Release> {
        self.inflight = false;
        self.status = self.state.apply(VERSION, fetched, now_ms);
        let notice = self.state.take_notice(VERSION);
        if let Err(e) = self.state.save_to(&self.path) {
            crate::wp_warn!("update check state not saved: {}", e);
        }
        notice
    }

    pub fn view(&self) -> Value {
        self.status.to_json(self.state.checked_at_ms)
    }

    /// The page to open: the release when a newer one is known, else the list of releases. Always a project page (see `safe_release_url`).
    pub fn page_url(&self) -> String {
        match self.state.known_update(VERSION) {
            Some(r) => r.url,
            None => update::RELEASES_PAGE.to_string(),
        }
    }
}

/// Header values come from our own file: send only what is plain printable text.
fn etag_ok(etag: &str) -> bool {
    !etag.is_empty() && etag.len() <= 200 && etag.bytes().all(|b| (0x20..0x7f).contains(&b))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn request(etag: &str) -> Fetched {
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(8)).timeout(Duration::from_secs(15)).user_agent(&format!("VibePlay/{}", VERSION)).build();
    let mut req = agent.get(update::RELEASES_API).set("Accept", "application/vnd.github+json").set("X-GitHub-Api-Version", "2022-11-28");
    if etag_ok(etag) {
        req = req.set("If-None-Match", etag);
    }
    match req.call() {
        Ok(resp) if resp.status() == 304 => Fetched::NotModified,
        Ok(resp) => {
            let etag = resp.header("etag").map(str::to_string);
            let mut body = String::new();
            match resp.into_reader().take(512 * 1024).read_to_string(&mut body) {
                Ok(_) => Fetched::Release { body, etag },
                Err(e) => Fetched::Failed(format!("The answer from GitHub could not be read ({}).", e.kind())),
            }
        }
        Err(ureq::Error::Status(code, resp)) => update::classify_status(code, resp.header("retry-after"), resp.header("x-ratelimit-remaining"), resp.header("x-ratelimit-reset"), now_secs()),
        Err(ureq::Error::Transport(t)) => Fetched::Failed(format!("Could not reach GitHub ({}).", t.kind())),
    }
}

/// Makes the request on a worker thread and hands the answer to `done` (which sends it back to the event loop).
pub fn fetch_async(etag: String, done: impl FnOnce(Fetched) + Send + 'static) {
    let spawned = std::thread::Builder::new().name("wp-update".into()).spawn(move || done(request(&etag)));
    if spawned.is_err() {
        crate::wp_warn!("update check: could not start the worker thread");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 3600 * 1000;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("wp-updater-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("update-check.json")
    }

    fn release(tag: &str) -> Fetched {
        Fetched::Release { body: format!(r#"{{"tag_name":"{}","html_url":"https://github.com/ap5911443-jpg/Waitplay/releases/tag/{}"}}"#, tag, tag), etag: Some("\"e1\"".into()) }
    }

    #[test]
    fn an_automatic_check_needs_the_switch_and_its_day() {
        let mut u = Updater::at(scratch("auto"));
        assert_eq!(u.begin(false, false, 1_000), None, "switched off");
        assert_eq!(u.begin(false, true, 1_000), Some(String::new()));
        assert_eq!(u.begin(false, true, 1_000), None, "one request at a time");
        u.inflight = false;
        u.state.checked_at_ms = 1_000;
        assert_eq!(u.begin(false, true, 1_000 + DAY - 1), None);
        assert!(u.begin(false, true, 1_000 + DAY).is_some());
    }

    #[test]
    fn a_manual_check_works_with_the_switch_off_but_not_twice_in_a_minute() {
        let mut u = Updater::at(scratch("manual"));
        assert!(u.begin(true, false, 5_000_000).is_some());
        assert_eq!(u.view()["state"], "checking");
        u.finish(release("v9.9.9"), 5_000_000);
        assert_eq!(u.begin(true, false, 5_000_000 + 10_000), None);
        assert!(u.begin(true, false, 5_000_000 + 61_000).is_some());
    }

    #[test]
    fn a_newer_release_is_reported_with_a_quiet_notice_once() {
        let path = scratch("notice");
        let mut u = Updater::at(path.clone());
        u.begin(true, true, 10);
        let first = u.finish(release("v9.9.9"), 100);
        assert_eq!(first.map(|r| r.tag), Some("v9.9.9".to_string()));
        assert_eq!((u.view()["state"].as_str(), u.view()["latest"].as_str()), (Some("available"), Some("9.9.9")));
        assert_eq!(u.page_url(), "https://github.com/ap5911443-jpg/Waitplay/releases/tag/v9.9.9");
        assert_eq!(u.finish(Fetched::NotModified, 200), None, "told once");
        let reopened = Updater::at(path.clone());
        assert_eq!(reopened.view()["state"], "available", "the next start shows it without a request");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_current_version_is_up_to_date_and_the_page_is_the_release_list() {
        let path = scratch("current");
        let mut u = Updater::at(path.clone());
        assert_eq!(u.view()["state"], "unknown");
        u.begin(true, true, 1);
        assert_eq!(u.finish(release(&format!("v{}", VERSION)), 2), None);
        assert_eq!(u.view()["state"], "upToDate");
        assert_eq!(u.page_url(), update::RELEASES_PAGE);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn only_plain_etags_are_sent() {
        assert!(etag_ok("W/\"abc123\""));
        assert!(!etag_ok(""));
        assert!(!etag_ok("a\r\nX: y"));
        assert!(!etag_ok(&"a".repeat(201)));
    }
}
