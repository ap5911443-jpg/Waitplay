//! The macOS updater: Sparkle 2, embedded in the app bundle (`Contents/Frameworks/Sparkle.framework`).
//!
//! Sparkle downloads the update, verifies its EdDSA signature (`SUPublicEDKey` in Info.plist) and the app's code signature, shows
//! the release notes and the progress, asks "Install and Relaunch" or "Later", replaces the bundle and relaunches. Vibe Play only
//! decides *whether* it runs (the settings `updateChecks` and `updateAutoDownload`) and starts the check on request.
//!
//! The framework is loaded at run time, not linked: a build without it (`cargo run`, a bundle made without a Sparkle key) simply has no
//! Sparkle, and the app keeps the older "ask GitHub, open the release page" check of `updater.rs`. Windows never sees this module's
//! AppKit part.

use std::path::{Path, PathBuf};

/// `Contents/Frameworks/Sparkle.framework/Sparkle` for an executable at `Contents/MacOS/<name>`, when the bundle carries Sparkle
/// *and* a public EdDSA key. Without the key Sparkle would refuse every update and show an error, so it is not started at all.
pub fn framework_binary(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    if macos.file_name()? != "MacOS" {
        return None;
    }
    let contents = macos.parent()?;
    let plist = std::fs::read_to_string(contents.join("Info.plist")).ok()?;
    if !plist.contains("<key>SUPublicEDKey</key>") || !plist.contains("<key>SUFeedURL</key>") {
        return None;
    }
    let binary = contents.join("Frameworks").join("Sparkle.framework").join("Sparkle");
    binary.is_file().then_some(binary)
}

#[cfg(target_os = "macos")]
pub use platform::Sparkle;

#[cfg(target_os = "macos")]
mod platform {
    use super::framework_binary;
    use crate::wp_info;
    use crate::wp_warn;
    use objc2::msg_send;
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    /// The `SPUStandardUpdaterController` of the running app. Created and used on the main thread only (the event loop's).
    pub struct Sparkle {
        controller: Retained<AnyObject>,
        updater: Retained<AnyObject>,
        applied: Option<(bool, bool)>,
    }

    impl Sparkle {
        /// Loads the embedded framework and creates the controller without starting it. `None` when the app has no Sparkle.
        pub fn load() -> Option<Sparkle> {
            let exe = std::env::current_exe().ok()?;
            let binary = framework_binary(&exe)?;
            let path = CString::new(binary.as_os_str().as_bytes()).ok()?;
            // SAFETY: a plain dlopen of a file inside our own signed bundle
            let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if handle.is_null() {
                wp_warn!("sparkle: the framework could not be loaded, the release-page check stays in use");
                return None;
            }
            let class = AnyClass::get(c"SPUStandardUpdaterController")?;
            // SAFETY: Sparkle's documented initializer, called on the main thread (the event loop's); no delegates
            let controller: Retained<AnyObject> = unsafe {
                let alloc: Allocated<AnyObject> = msg_send![class, alloc];
                msg_send![alloc, initWithStartingUpdater: Bool::NO, updaterDelegate: None::<&AnyObject>, userDriverDelegate: None::<&AnyObject>]
            };
            // SAFETY: `updater` is a read-only property of the controller
            let updater: Retained<AnyObject> = unsafe { msg_send![&*controller, updater] };
            wp_info!("sparkle: loaded");
            Some(Sparkle { controller, updater, applied: None })
        }

        /// Makes Sparkle follow the two settings; the first call also starts the updater (so it never runs with the plist's defaults).
        pub fn sync(&mut self, checks: bool, downloads: bool) {
            if self.applied == Some((checks, downloads)) {
                return;
            }
            let first = self.applied.is_none();
            // SAFETY: Sparkle's documented SPUUpdater properties, on the main thread
            unsafe {
                let _: () = msg_send![&*self.updater, setAutomaticallyChecksForUpdates: Bool::new(checks)];
                let _: () = msg_send![&*self.updater, setAutomaticallyDownloadsUpdates: Bool::new(checks && downloads)];
                if first {
                    let _: () = msg_send![&*self.controller, startUpdater];
                }
            }
            self.applied = Some((checks, downloads));
        }

        /// "Check for updates": Sparkle's own window with the answer, the release notes and the progress.
        pub fn check(&self) {
            // SAFETY: the controller's action, with no sender
            unsafe {
                let _: () = msg_send![&*self.controller, checkForUpdates: None::<&AnyObject>];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(tag: &str, plist: &str, framework: bool) -> PathBuf {
        let root = std::env::temp_dir().join(format!("wp-sparkle-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let macos = root.join("VibePlay.app/Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::write(root.join("VibePlay.app/Contents/Info.plist"), plist).unwrap();
        if framework {
            let fw = root.join("VibePlay.app/Contents/Frameworks/Sparkle.framework");
            std::fs::create_dir_all(&fw).unwrap();
            std::fs::write(fw.join("Sparkle"), b"").unwrap();
        }
        macos.join("waitplay")
    }

    const KEYED: &str = "<key>SUFeedURL</key><string>x</string><key>SUPublicEDKey</key><string>y</string>";

    #[test]
    fn sparkle_starts_only_with_the_framework_and_a_key_in_the_bundle() {
        let ok = bundle("ok", KEYED, true);
        assert!(framework_binary(&ok).is_some());
        assert!(framework_binary(&bundle("nokey", "<key>SUFeedURL</key>", true)).is_none(), "no public key: every update would be refused");
        assert!(framework_binary(&bundle("nofw", KEYED, false)).is_none());
        assert!(framework_binary(Path::new("/tmp/target/release/waitplay")).is_none(), "not in a bundle");
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("wp-sparkle-ok-{}", std::process::id())));
    }
}
