//! macOS: which display is which (for the widget's display choice), which display the window in front is on, and the language macOS
//! is set to (for the Language setting's "System").
//!
//! The display id and the notch test are Open Island's `OverlayDisplayResolver.screenID(for:)` / `isNotched(_:)`.
//! UNVERIFIED on real hardware (see docs/MAC_HANDOFF.md): this only type-checks on the Windows development machine.

use super::on_screen_windows;
use crate::placement::{DisplayInfo, Screen};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_foundation::{NSArray, NSString};
use std::ffi::c_void;

#[repr(C)]
struct CfUuidBytes([u8; 16]);

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *mut c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFUUIDGetUUIDBytes(uuid: *const c_void) -> CfUuidBytes;
    fn CFRelease(cf: *const c_void);
}

/// The display's UUID as `CFUUIDCreateString` writes it (8-4-4-4-12, upper case): it survives the `CGDirectDisplayID` churn of a hotplug,
/// a sleep or a new arrangement. `None` for a display macOS issues no UUID for (some AirPlay and virtual displays).
fn display_uuid(s: &NSScreen) -> Option<String> {
    // SAFETY: plain selector queries; `deviceDescription` is an NSDictionary whose "NSScreenNumber" is an NSNumber
    let number: Option<Retained<AnyObject>> = unsafe {
        let dict: Option<Retained<AnyObject>> = objc2::msg_send![s, deviceDescription];
        let key = NSString::from_str("NSScreenNumber");
        dict.and_then(|d| objc2::msg_send![&*d, objectForKey: &*key])
    };
    let id: u32 = number.map(|n| unsafe { objc2::msg_send![&*n, unsignedIntValue] })?;
    // SAFETY: the function returns a +1 CFUUIDRef or null; the bytes are copied out before it is released
    unsafe {
        let uuid = CGDisplayCreateUUIDFromDisplayID(id);
        if uuid.is_null() {
            return None;
        }
        let b = CFUUIDGetUUIDBytes(uuid).0;
        CFRelease(uuid);
        let hex = |r: &[u8]| r.iter().map(|x| format!("{:02X}", x)).collect::<String>();
        Some(format!("{}-{}-{}-{}-{}", hex(&b[0..4]), hex(&b[4..6]), hex(&b[6..8]), hex(&b[8..10]), hex(&b[10..16])))
    }
}

/// The identity of every display, in the order of [`super::screens`] (primary first). Main thread only; empty elsewhere.
pub fn display_infos() -> Vec<DisplayInfo> {
    let Some(mtm) = MainThreadMarker::new() else { return Vec::new() };
    NSScreen::screens(mtm)
        .to_vec()
        .iter()
        .map(|s| {
            let f = s.frame();
            let name = s.localizedName().to_string();
            let id = display_uuid(s).unwrap_or_else(|| format!("fallback-{}-{}x{}@{},{}", name, f.size.width.round() as i64, f.size.height.round() as i64, f.origin.x.round() as i64, f.origin.y.round() as i64));
            // the notch rule of `notch_size`, asked of the display itself
            DisplayInfo { id, name, notched: has_notch(s) }
        })
        .collect()
}

/// A camera notch: the strip the display reserves at its top, or the two usable areas beside it.
fn has_notch(s: &NSScreen) -> bool {
    use objc2::runtime::Bool;
    // SAFETY: a plain selector query on a live NSScreen; the notch accessors exist from macOS 12
    let known: Bool = unsafe { objc2::msg_send![s, respondsToSelector: objc2::sel!(auxiliaryTopLeftArea)] };
    known.as_bool() && (s.safeAreaInsets().top > 0.0 || s.auxiliaryTopLeftArea().size.width > 0.0 || s.auxiliaryTopRightArea().size.width > 0.0)
}

/// The display the frontmost ordinary window is on (index into `screens`, the same top-left space as the window list); `None` when
/// there is no such window or it is one of Vibe Play's own (the settings window says nothing about where the user is working).
/// Owner names and rectangles need no Screen Recording permission.
pub fn active_screen_index(screens: &[Screen]) -> Option<usize> {
    let own = |owner: &str| owner.eq_ignore_ascii_case("vibe play") || owner.eq_ignore_ascii_case("waitplay");
    let w = on_screen_windows().into_iter().find(|w| w.layer == 0 && w.alpha > 0.0 && w.rect.w >= 50.0 && w.rect.h >= 50.0 && !own(&w.owner))?;
    let (cx, cy) = w.rect.center();
    screens.iter().position(|s| s.frame.contains(cx, cy))
}

/// The preferred language of the user as a tag (`en-US`, `zh-Hans-CN`); empty when macOS does not say.
pub fn system_language_tag() -> String {
    // SAFETY: `+[NSLocale preferredLanguages]` returns an NSArray of NSString (or nil)
    let list: Option<Retained<NSArray<NSString>>> = unsafe { objc2::msg_send![objc2::class!(NSLocale), preferredLanguages] };
    list.and_then(|l| l.to_vec().into_iter().next()).map(|s| s.to_string()).unwrap_or_default()
}
