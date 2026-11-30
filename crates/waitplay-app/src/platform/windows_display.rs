//! Windows: which display is which (for the widget's display choice), which display the window in front is on, and the language
//! Windows is set to (for the Language setting's "System").

use super::{foreground_window, is_minimized, is_waitplay_window, window_rect, NO_WINDOW};
use crate::placement::{self, DisplayInfo, Screen};
use std::mem::size_of;
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, DISPLAY_DEVICEW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};

fn from_wide(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())])
}

/// A monitor's stable id and its name. The id is the monitor's device interface path (`\\?\DISPLAY#GSM5BBF#4&...&UID8388688#{...}`):
/// it names the monitor and the port it is on, so it survives a reboot, a sleep and a re-plug into the same port, unlike the
/// `\\.\DISPLAYn` numbers Windows hands out. A virtual display without one gets the adapter name and geometry instead.
fn identify(device: &[u16; 32], frame: RECT) -> DisplayInfo {
    let adapter = from_wide(device);
    let mut dd = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
    // SAFETY: `device` is a NUL-terminated name from GetMonitorInfoW; `dd` is a valid DISPLAY_DEVICEW with `cb` set
    let ok = unsafe { EnumDisplayDevicesW(PCWSTR(device.as_ptr()), 0, &mut dd, 1) }.as_bool();
    let (path, label) = if ok { (from_wide(&dd.DeviceID), from_wide(&dd.DeviceString)) } else { (String::new(), String::new()) };
    let number: String = adapter.chars().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
    let generic = label.is_empty() || label.eq_ignore_ascii_case("generic pnp monitor") || label.eq_ignore_ascii_case("generic monitor");
    let name = if !generic {
        label
    } else if number.is_empty() {
        "Display".to_string()
    } else {
        format!("Display {}", number)
    };
    let id = if path.is_empty() { format!("fallback-{}-{}x{}@{},{}", adapter, frame.right - frame.left, frame.bottom - frame.top, frame.left, frame.top) } else { path };
    DisplayInfo { id, name, notched: false }
}

/// The identity of every display, in the order of [`super::screens`] (primary first, then the order Windows lists them).
pub fn display_infos() -> Vec<DisplayInfo> {
    unsafe extern "system" fn cb(h: HMONITOR, _dc: HDC, _r: *mut RECT, lparam: LPARAM) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<(bool, DisplayInfo)>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: MONITORINFOEXW starts with a MONITORINFO and `cbSize` says how big it really is
        if unsafe { GetMonitorInfoW(h, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
            list.push((info.monitorInfo.dwFlags & 1 != 0, identify(&info.szDevice, info.monitorInfo.rcMonitor)));
        }
        BOOL(1)
    }
    let mut list: Vec<(bool, DisplayInfo)> = Vec::new();
    // SAFETY: the callback only runs during this call and `list` outlives it
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut list as *mut _ as isize));
    }
    list.sort_by_key(|(primary, _)| !*primary);
    list.into_iter().map(|(_, d)| d).collect()
}

/// The display the window in front is on (index into `screens`); `None` when there is none, when it is minimized, or when it is
/// Vibe Play's own (the settings window in front says nothing about where the user is working).
pub fn active_screen_index(screens: &[Screen]) -> Option<usize> {
    let fg = foreground_window();
    if fg == NO_WINDOW || is_waitplay_window(fg) || is_minimized(fg) {
        return None;
    }
    let r = window_rect(fg)?;
    placement::screen_at_physical(screens, ((r.left + r.right) / 2) as f64, ((r.top + r.bottom) / 2) as f64)
}

/// The preferred UI language of the signed-in user as a tag (`en-US`, `zh-Hans-CN`, `zh-TW`); empty when Windows does not say.
pub fn system_language_tag() -> String {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserPreferredUILanguages(flags: u32, count: *mut u32, buffer: *mut u16, len: *mut u32) -> i32;
        fn GetUserDefaultLocaleName(buffer: *mut u16, len: i32) -> i32;
    }
    const MUI_LANGUAGE_NAME: u32 = 0x8;
    // SAFETY: both calls get a buffer and its length in characters; the first list is a sequence of NUL-terminated names
    unsafe {
        let (mut count, mut len) = (0u32, 0u32);
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, std::ptr::null_mut(), &mut len) != 0 && len > 1 {
            let mut buf = vec![0u16; len as usize];
            if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buf.as_mut_ptr(), &mut len) != 0 {
                let first = from_wide(&buf);
                if !first.is_empty() {
                    return first;
                }
            }
        }
        let mut buf = [0u16; 85];
        if GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) > 0 {
            return from_wide(&buf);
        }
    }
    String::new()
}
