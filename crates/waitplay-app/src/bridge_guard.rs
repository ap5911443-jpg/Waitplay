//! What to do when the bridge port is taken by a listener that cannot prove it holds this user's bridge token.
//!
//! Hooks and the app refuse to send the token to such a listener (`waitplay_core::client`), so a `waitplay-bridge` left running from
//! before an update makes everything look like "bridge not found". The app therefore checks the port itself:
//!
//! - free: start the bridge;
//! - answers the proof: nothing to do;
//! - answers without the proof and the process behind it is a `waitplay-bridge` of THIS install (same folder as the running app):
//!   end it, wait for the port, start the new one;
//! - answers without the proof and is anything else: touch nothing and tell the user.

use std::path::Path;
use std::time::{Duration, Instant};
use waitplay_core::client::{BridgeClient, Verified};

/// What the supervisor does about the bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Nobody holds the port: start the bridge.
    StartNew,
    /// An old bridge of this install holds the port: end it, then start the new one.
    KillThenStart,
    /// A foreign program holds the port: leave it alone and say so.
    Warn,
    /// The right bridge is already running.
    Nothing,
}

/// The decision, kept apart from every probe so it can be tested: `owner_is_ours` only matters for a listener that fails the proof.
pub fn decide(verified: Verified, owner_is_ours: bool) -> Action {
    match (verified, owner_is_ours) {
        (Verified::Yes, _) => Action::Nothing,
        (Verified::Down, _) => Action::StartNew,
        (Verified::No, true) => Action::KillThenStart,
        (Verified::No, false) => Action::Warn,
    }
}

/// The notice for [`Action::Warn`].
pub fn warning(port: u16) -> String {
    format!("Another program is using port {} and is not the Vibe Play bridge. Close it, or set another port with BRIDGE_PORT.", port)
}

/// Whether `image` is the bridge executable shipped in `app_dir` (the folder of the running app): the file is `waitplay-bridge`
/// (with whatever suffix the platform gives executables, or a renamed leftover such as `waitplay-bridge.exe.old`) and sits right there.
pub fn is_our_bridge(image: &Path, app_dir: &Path) -> bool {
    let Some(name) = image.file_name().and_then(|n| n.to_str()) else { return false };
    if !name.to_ascii_lowercase().starts_with("waitplay-bridge") {
        return false;
    }
    let Some(dir) = image.parent() else { return false };
    same_dir(dir, app_dir)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let (a, b) = (norm(a), norm(b));
    if cfg!(any(windows, target_os = "macos")) {
        // case-insensitive file systems by default
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

fn app_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf))
}

/// Looks at the port and says what to do. Only a listener that fails the proof makes it look for the owning process.
pub fn assess(port: u16) -> Action {
    let verified = BridgeClient::verified(port);
    let ours = verified == Verified::No && app_dir().is_some_and(|dir| {
        let owners = os::owner_images(port);
        !owners.is_empty() && owners.iter().all(|i| is_our_bridge(i, &dir))
    });
    decide(verified, ours)
}

/// Ends the old bridge on `port` (re-checking, right before, that it is still ours) and waits up to 3 s for the port to be free.
pub fn replace_stale(port: u16) -> Result<(), String> {
    let dir = app_dir().ok_or("the app's folder is unknown")?;
    os::terminate_owners(port, &|image| is_our_bridge(image, &dir))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if BridgeClient::verified(port) == Verified::Down {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("the old bridge on port {} did not stop", port))
}

#[cfg(windows)]
mod os {
    use std::path::PathBuf;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_LISTENER};
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE};

    /// Process ids that listen on 127.0.0.1 / 0.0.0.0 port `port` (IPv4: the bridge binds `127.0.0.1`).
    fn listener_pids(port: u16) -> Vec<u32> {
        let mut size = 0u32;
        let mut buf: Vec<u8> = Vec::new();
        // the first call reports the size; the table can grow between the calls, so try a few times
        for _ in 0..4 {
            let r = unsafe { GetExtendedTcpTable(if buf.is_empty() { None } else { Some(buf.as_mut_ptr().cast()) }, &mut size, false, 2, TCP_TABLE_OWNER_PID_LISTENER, 0) };
            match r {
                0 => return super::parse_listener_table(&buf, port),
                122 => buf = vec![0u8; size as usize + 256], // ERROR_INSUFFICIENT_BUFFER
                _ => return Vec::new(),
            }
        }
        Vec::new()
    }

    fn image_of(pid: u32) -> Option<PathBuf> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
            let _ = CloseHandle(h);
            r.ok()?;
            Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
        }
    }

    /// The executable of every process listening on `port`. A process whose image cannot be read (another user's, protected) yields
    /// nothing, which makes the listener "not ours".
    pub fn owner_images(port: u16) -> Vec<PathBuf> {
        let pids = listener_pids(port);
        let images: Vec<PathBuf> = pids.iter().filter_map(|p| image_of(*p)).collect();
        if images.len() == pids.len() {
            images
        } else {
            Vec::new()
        }
    }

    /// Ends every listener on `port` whose image `ours` accepts; fails, killing nothing, when one of them is not ours.
    pub fn terminate_owners(port: u16, ours: &dyn Fn(&std::path::Path) -> bool) -> Result<(), String> {
        let pids = listener_pids(port);
        if pids.is_empty() {
            return Ok(());
        }
        let mut handles = Vec::new();
        for pid in pids {
            // one handle for the check and the kill: the pid cannot be reused in between
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, pid) }.map_err(|e| format!("cannot open process {}: {}", pid, e))?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let image = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok().map(|_| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])));
            if !image.as_deref().is_some_and(|i| ours(i)) {
                unsafe {
                    let _ = CloseHandle(h);
                    for done in handles {
                        let _ = CloseHandle(done);
                    }
                }
                return Err(format!("process {} is not the Vibe Play bridge", pid));
            }
            handles.push(h);
        }
        let mut result = Ok(());
        for h in handles {
            if let Err(e) = unsafe { TerminateProcess(h, 1) } {
                result = Err(format!("cannot end the old bridge: {}", e));
            }
            unsafe {
                let _ = CloseHandle(h);
            }
        }
        result
    }
}

/// The owning process ids of the listeners on `port` in a `MIB_TCPTABLE_OWNER_PID` buffer (a `u32` count, then 24-byte rows of six
/// `u32`: state, local address, local port (network byte order), remote address, remote port, pid).
#[cfg(any(windows, test))]
fn parse_listener_table(buf: &[u8], port: u16) -> Vec<u32> {
    let word = |at: usize| buf.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let Some(count) = word(0) else { return Vec::new() };
    let mut pids: Vec<u32> = Vec::new();
    for i in 0..count as usize {
        let row = 4 + i * 24;
        let (Some(local_port), Some(pid)) = (word(row + 8), word(row + 20)) else { break };
        if (local_port as u16).swap_bytes() == port && !pids.contains(&pid) {
            pids.push(pid);
        }
    }
    pids
}

#[cfg(target_os = "macos")]
mod os {
    use std::path::PathBuf;
    use std::process::Command;

    fn listener_pids(port: u16) -> Vec<u32> {
        let out = Command::new("/usr/sbin/lsof").args(["-nP", &format!("-iTCP:{}", port), "-sTCP:LISTEN", "-t"]).output();
        out.map(|o| super::parse_pids(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default()
    }

    fn image_of(pid: u32) -> Option<PathBuf> {
        let out = Command::new("/bin/ps").args(["-p", &pid.to_string(), "-o", "comm="]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!text.is_empty()).then(|| PathBuf::from(text))
    }

    /// The executable of every process listening on `port`; empty when any of them cannot be identified (then the listener is "not ours").
    pub fn owner_images(port: u16) -> Vec<PathBuf> {
        let pids = listener_pids(port);
        let images: Vec<PathBuf> = pids.iter().filter_map(|p| image_of(*p)).collect();
        if images.len() == pids.len() {
            images
        } else {
            Vec::new()
        }
    }

    /// Ends every listener on `port` whose image `ours` accepts (SIGTERM, then SIGKILL for one that ignores it); fails, killing
    /// nothing, when one of them is not ours.
    pub fn terminate_owners(port: u16, ours: &dyn Fn(&std::path::Path) -> bool) -> Result<(), String> {
        let pids = listener_pids(port);
        for pid in &pids {
            if !image_of(*pid).is_some_and(|i| ours(&i)) {
                return Err(format!("process {} is not the Vibe Play bridge", pid));
            }
        }
        for pid in &pids {
            unsafe { libc::kill(*pid as libc::pid_t, libc::SIGTERM) };
        }
        std::thread::sleep(std::time::Duration::from_millis(1500));
        for pid in listener_pids(port) {
            if pids.contains(&pid) && image_of(pid).is_some_and(|i| ours(&i)) {
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            }
        }
        Ok(())
    }
}

/// `lsof -t` output: one process id per line.
#[cfg(any(target_os = "macos", test))]
fn parse_pids(text: &str) -> Vec<u32> {
    let mut pids: Vec<u32> = Vec::new();
    for pid in text.lines().filter_map(|l| l.trim().parse::<u32>().ok()) {
        if !pids.contains(&pid) {
            pids.push(pid);
        }
    }
    pids
}

#[cfg(not(any(windows, target_os = "macos")))]
mod os {
    use std::path::PathBuf;

    /// Not implemented off Windows and macOS: no listener is ever called ours, so nothing is killed.
    pub fn owner_images(_port: u16) -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn terminate_owners(_port: u16, _ours: &dyn Fn(&std::path::Path) -> bool) -> Result<(), String> {
        Err("not supported on this platform".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn the_decision_follows_the_proof_and_the_owner() {
        assert_eq!(decide(Verified::Yes, false), Action::Nothing);
        assert_eq!(decide(Verified::Yes, true), Action::Nothing);
        assert_eq!(decide(Verified::Down, false), Action::StartNew);
        assert_eq!(decide(Verified::No, true), Action::KillThenStart);
        assert_eq!(decide(Verified::No, false), Action::Warn);
    }

    #[test]
    fn only_a_bridge_in_the_apps_own_folder_is_ours() {
        let dir = PathBuf::from(if cfg!(windows) { r"C:\Program Files\Vibe Play" } else { "/Applications/Vibe Play.app/Contents/MacOS" });
        let exe = |d: &Path, n: &str| d.join(n);
        assert!(is_our_bridge(&exe(&dir, "waitplay-bridge.exe"), &dir));
        assert!(is_our_bridge(&exe(&dir, "waitplay-bridge"), &dir));
        assert!(is_our_bridge(&exe(&dir, "waitplay-bridge.exe.old"), &dir));
        // another program in our folder, or our name in somebody else's folder
        assert!(!is_our_bridge(&exe(&dir, "waitplay.exe"), &dir));
        assert!(!is_our_bridge(&exe(&dir, "node.exe"), &dir));
        assert!(!is_our_bridge(&exe(&dir.join("sub"), "waitplay-bridge.exe"), &dir));
        assert!(!is_our_bridge(&exe(dir.parent().unwrap(), "waitplay-bridge.exe"), &dir));
        assert!(!is_our_bridge(Path::new("waitplay-bridge.exe"), &dir));
        assert!(!is_our_bridge(Path::new(""), &dir));
    }

    #[test]
    fn the_listener_table_is_read_by_port() {
        let mut buf = Vec::new();
        let row = |buf: &mut Vec<u8>, port: u16, pid: u32| {
            for w in [2u32, 0x0100_007f, u32::from(port.swap_bytes()), 0, 0, pid] {
                buf.extend_from_slice(&w.to_le_bytes());
            }
        };
        buf.extend_from_slice(&3u32.to_le_bytes());
        row(&mut buf, 135, 900);
        row(&mut buf, 3150, 4242);
        row(&mut buf, 3150, 4242);
        assert_eq!(parse_listener_table(&buf, 3150), vec![4242]);
        assert_eq!(parse_listener_table(&buf, 135), vec![900]);
        assert!(parse_listener_table(&buf, 80).is_empty());
        // a count that claims more rows than the buffer holds stops at the end instead of reading past it
        buf[0] = 9;
        assert_eq!(parse_listener_table(&buf, 3150), vec![4242]);
        assert!(parse_listener_table(&[], 3150).is_empty());
    }

    #[test]
    fn lsof_output_is_a_list_of_pids() {
        assert_eq!(parse_pids("123\n456\n123\n"), vec![123, 456]);
        assert_eq!(parse_pids("\nnot a pid\n 77 \n"), vec![77]);
        assert!(parse_pids("").is_empty());
    }
}
