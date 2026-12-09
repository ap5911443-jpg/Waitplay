//! What the entertainment window may load (audit SA-09, SA-14).
//!
//! The window hosts Instagram, X and YouTube and must let their sign-in pop-ups finish (Facebook / Google / Apple login, 2FA), but a
//! page, an ad or a link in a post must not be able to send it to `file://…`, an app-handled scheme, plain `http` or an arbitrary
//! website that merely looks trustworthy: such a page would sit inside Vibe Play's chromeless window with no address bar.
//!
//! - [`popup_allowed`]: a pop-up (`window.open`) is loaded in place only when it is `https` on an approved host.
//! - [`top_level`]: the page of the site view may only be on an approved host. Another `https` address is an ordinary link: it is
//!   refused here and handed to the system browser ([`open_external`]), where the user sees where they are.
//! - [`scheme_allowed`]: the weaker check for navigations that cannot be told from a frame's (see `companion/mod.rs`).
//!
//! Approved hosts are the hosts of the sites (`sites::SITES`, with their subdomains) and the sign-in pages those sites send people to.
//! Sub-resources (images, scripts, video, frames) are not navigations and are not restricted.

use crate::sites;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Sign-in providers whose whole domain belongs to them (subdomains included): Facebook / Instagram's parent company.
const LOGIN_FAMILIES: [&str; 3] = ["facebook.com", "fb.com", "meta.com"];

/// Sign-in pages that are matched exactly: Google and Apple host user content on sibling subdomains (`sites.google.com`,
/// `share.icloud.com`…), so only the pages of the sign-in flow itself are approved.
const LOGIN_HOSTS: [&str; 6] = [
    "accounts.google.com",
    "consent.google.com",
    "myaccount.google.com",
    "appleid.apple.com",
    "idmsa.apple.com",
    "account.apple.com",
];

/// Schemes a navigation that may be a frame's can use. `http` is excluded on purpose; `file`, `javascript` and app schemes
/// (`fb://`, `itms-apps://`…) are refused.
#[cfg(any(not(windows), test))]
const SAFE_SCHEMES: [&str; 4] = ["https", "about", "blob", "data"];

/// How long a page has to wait between two links it hands to the system browser, so an ad that redirects in a loop cannot flood it.
const EXTERNAL_GAP: Duration = Duration::from_millis(1500);

/// What to do with a navigation of the site view's top-level page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Load it here.
    Allow,
    /// A web page elsewhere: do not load it here, open it in the system browser.
    External,
    /// Not loaded and not opened anywhere (plain `http`, `file:`, `data:`, `blob:`, app schemes, malformed or odd addresses).
    Block,
}

/// `https://host[:443]/…` on an approved host, without credentials, backslashes or control characters.
pub fn popup_allowed(url: &str) -> bool {
    https_host(url).is_some_and(|host| host_approved(&host))
}

/// What the top-level page may do: stay on the approved hosts; any other public `https` address is an external link.
pub fn top_level(url: &str) -> Verdict {
    if url.eq_ignore_ascii_case("about:blank") {
        return Verdict::Allow;
    }
    match https_host(url) {
        Some(host) if host_approved(&host) => Verdict::Allow,
        Some(host) if external_host_ok(&host) => Verdict::External,
        _ => Verdict::Block,
    }
}

/// Whether a navigation, which on macOS may be a frame's, uses a safe scheme. Hosts are not restricted here because ads, consent
/// pages and embeds legitimately span many domains; the page itself is held to [`top_level`] once it commits.
#[cfg(any(not(windows), test))]
pub fn scheme_allowed(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once(':') else { return false };
    SAFE_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str())
}

/// `host` is `base` or a subdomain of it (the dot is part of the match: `evilinstagram.com` is not `instagram.com`).
fn host_matches(host: &str, base: &str) -> bool {
    host == base || host.strip_suffix(base).is_some_and(|rest| rest.ends_with('.'))
}

fn host_approved(host: &str) -> bool {
    sites::SITES.iter().flat_map(|s| s.hosts.iter()).any(|h| host_matches(host, h))
        || LOGIN_FAMILIES.iter().any(|h| host_matches(host, h))
        || LOGIN_HOSTS.contains(&host)
}

/// A host the system browser may be sent to: a public name, not an address or a name that only means something on this network.
fn external_host_ok(host: &str) -> bool {
    let Some((_, tld)) = host.rsplit_once('.') else { return false };
    !tld.bytes().all(|b| b.is_ascii_digit()) && !matches!(tld, "local" | "localhost" | "internal" | "lan" | "home" | "corp" | "intranet" | "arpa")
}

/// The lower-cased host of a well-formed `https` URL, `None` for anything else.
fn https_host(url: &str) -> Option<String> {
    if url.len() > 4096 || url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return None;
    }
    let rest = url.get(..8).filter(|p| p.eq_ignore_ascii_case("https://")).map(|_| &url[8..])?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() || authority.contains('@') || authority.starts_with('[') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if port.is_some_and(|p| p != "443") {
        return None;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let valid = !host.is_empty() && host.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    valid.then_some(host)
}

/// Spacing of the links handed to the system browser.
struct Gap(Option<Instant>);

impl Gap {
    fn allow(&mut self, now: Instant) -> bool {
        if self.0.is_some_and(|last| now.saturating_duration_since(last) < EXTERNAL_GAP) {
            return false;
        }
        self.0 = Some(now);
        true
    }
}

static EXTERNAL: Mutex<Gap> = Mutex::new(Gap(None));

/// Opens an ordinary web link in the system browser: `https` only, on a public host, and not more often than [`EXTERNAL_GAP`].
/// `true` when the browser was asked to open it.
pub fn open_external(url: &str) -> bool {
    if !https_host(url).is_some_and(|h| external_host_ok(&h)) || !EXTERNAL.lock().unwrap_or_else(|e| e.into_inner()).allow(Instant::now()) {
        return false;
    }
    open_in_system_browser(url)
}

#[cfg(windows)]
fn open_in_system_browser(url: &str) -> bool {
    crate::win::native::open_checked(url).is_ok()
}

#[cfg(target_os = "macos")]
fn open_in_system_browser(url: &str) -> bool {
    match std::process::Command::new("/usr/bin/open").arg(url).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(_) => false,
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn open_in_system_browser(_url: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_and_their_login_providers_may_open_popups() {
        for ok in [
            "https://www.instagram.com/accounts/login/",
            "https://m.facebook.com/login.php?next=https%3A%2F%2Fexample.com",
            "https://www.facebook.com/v19.0/dialog/oauth?client_id=1",
            "https://accounts.google.com/o/oauth2/v2/auth?x=1#frag",
            "https://x.com/i/flow/login",
            "https://twitter.com/login",
            "https://appleid.apple.com/auth/authorize",
            "https://WWW.YouTube.com/watch?v=1",
            "https://youtu.be/abc",
            "https://www.instagram.com:443/",
            "HTTPS://www.instagram.com/",
        ] {
            assert!(popup_allowed(ok), "{ok}");
        }
    }

    #[test]
    fn everything_else_is_refused() {
        for bad in [
            "file:///etc/passwd",
            "file://localhost/C:/Windows/win.ini",
            "javascript:alert(1)",
            "http://www.instagram.com/",
            "fb://profile/1",
            "itms-apps://apps.apple.com/app/x",
            "ms-settings:privacy",
            "data:text/html,<script>alert(1)</script>",
            "https://evil.example/",
            "https://instagram.com.evil.example/",
            "https://evilinstagram.com/",
            "https://instagram.com@evil.example/",
            "https://evil.example\\@instagram.com/",
            "https://evil.example#@instagram.com/",
            "https://www.instagram.com:8443/",
            "https://[::1]/",
            "https://127.0.0.1/",
            "https://www.instagram.com/\u{0}",
            "https://www.instagram.com/ x",
            "https:///www.instagram.com",
            "https://",
            "https://xn--nstagram-1za.com/",
            "",
            "instagram.com",
            "//instagram.com",
        ] {
            assert!(!popup_allowed(bad), "{bad:?}");
        }
    }

    #[test]
    fn frames_may_not_leave_https() {
        for ok in ["https://www.youtube.com/", "HTTPS://example.com/x", "about:blank", "about:srcdoc", "blob:https://www.instagram.com/1-2", "data:text/html,x"] {
            assert!(scheme_allowed(ok), "{ok}");
        }
        for bad in ["file:///C:/Users/x/secret.txt", "http://example.com/", "javascript:alert(1)", "fb://x", "ms-settings:privacy", "ftp://example.com/", "vbscript:x", "nonsense", ""] {
            assert!(!scheme_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn popups_do_not_reach_user_content_on_the_providers_domains() {
        for bad in [
            "https://sites.google.com/view/free-gift",
            "https://docs.google.com/forms/d/e/x/viewform",
            "https://www.google.com/",
            "https://drive.google.com/file/d/1/view",
            "https://accounts.google.com.evil.example/",
            "https://evil.accounts.google.com/",
            "https://www.icloud.com/",
            "https://share.icloud.com/x",
            "https://evil.apple.com/",
            "https://apps.apple.com/app/x",
            "https://notfacebook.com/",
        ] {
            assert!(!popup_allowed(bad), "{bad}");
        }
        for ok in ["https://accounts.google.com/signin", "https://consent.google.com/m", "https://idmsa.apple.com/appleauth/auth/signin", "https://account.apple.com/", "https://l.instagram.com/?u=x", "https://consent.youtube.com/m"] {
            assert!(popup_allowed(ok), "{ok}");
        }
    }

    #[test]
    fn the_page_stays_on_the_sites_and_their_sign_in() {
        for ok in [
            "https://www.instagram.com/reels/",
            "https://instagram.com/",
            "https://www.youtube.com/watch?v=1",
            "https://m.youtube.com/",
            "https://youtu.be/abc",
            "https://x.com/home",
            "https://twitter.com/i/flow/login",
            "https://accounts.google.com/v3/signin/identifier",
            "https://www.facebook.com/login/",
            "https://appleid.apple.com/auth/authorize",
            "about:blank",
            "ABOUT:BLANK",
        ] {
            assert_eq!(top_level(ok), Verdict::Allow, "{ok}");
        }
    }

    #[test]
    fn any_other_web_page_goes_to_the_system_browser() {
        for external in [
            "https://evil.example/login",
            "https://instagram.com.evil.example/",
            "https://evilinstagram.com/",
            "https://sites.google.com/view/phish",
            "https://t.co/abc",
            "https://www.nytimes.com/article?utm=1",
            "https://news.ycombinator.com/",
        ] {
            assert_eq!(top_level(external), Verdict::External, "{external}");
        }
    }

    #[test]
    fn nothing_else_loads_or_opens() {
        for blocked in [
            "data:text/html,<h1>Sign in to Instagram</h1>",
            "blob:https://www.instagram.com/1-2",
            "http://www.instagram.com/",
            "http://evil.example/",
            "file:///C:/Users/x/secret.txt",
            "javascript:alert(1)",
            "fb://profile/1",
            "ms-settings:privacy",
            "https://instagram.com@evil.example/",
            "https://evil.example\\@instagram.com/",
            "https://evil.example:8443/",
            "https://127.0.0.1/",
            "https://192.168.1.1/admin",
            "https://localhost/",
            "https://printer.local/",
            "https://[::1]/",
            "https://",
            "about:srcdoc",
            "nonsense",
            "",
        ] {
            assert_eq!(top_level(blocked), Verdict::Block, "{blocked:?}");
        }
    }

    #[test]
    fn only_public_https_links_can_be_handed_to_the_browser() {
        // `open_external` refuses before it would ever touch the shell (the gap is not consumed by a refusal)
        for bad in ["http://example.com/", "file:///C:/x", "https://127.0.0.1/", "https://localhost/", "https://intranet/", "javascript:alert(1)", "", "https://example.com/ x"] {
            assert!(!open_external(bad), "{bad}");
        }
    }

    #[test]
    fn links_to_the_browser_are_spaced_out() {
        let mut gap = Gap(None);
        let t0 = Instant::now();
        assert!(gap.allow(t0));
        assert!(!gap.allow(t0 + Duration::from_millis(10)));
        assert!(!gap.allow(t0 + EXTERNAL_GAP - Duration::from_millis(1)));
        assert!(gap.allow(t0 + EXTERNAL_GAP));
        assert!(!gap.allow(t0 + EXTERNAL_GAP + Duration::from_millis(5)));
    }
}
