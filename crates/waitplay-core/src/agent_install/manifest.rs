// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! The install manifest: every Open Island installer (`GeminiHookInstallerManifest`, `GrokHookInstallerManifest`, ...) leaves a small
//! JSON file next to the agent's configuration that remembers the exact hook command it wrote and when. `status` reports it
//! ("Manifest: present"), `uninstall` removes it again. Vibe Play's file is `waitplay-<agent>-hooks-install.json`.

use serde_json::{json, Value};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub hook_command: String,
    /// ISO 8601, UTC, whole seconds (`2026-01-31T09:05:00Z`), like Swift's `.iso8601` date strategy.
    pub installed_at: String,
}

pub fn file_name(agent: &str) -> String {
    format!("waitplay-{}-hooks-install.json", agent)
}

/// `2026-01-31T09:05:00Z` for a unix time in milliseconds.
pub fn iso8601(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // days since 1970-01-01 -> civil date (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

pub fn write(dir: &Path, agent: &str, hook_command: &str) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(&json!({ "hookCommand": hook_command, "installedAt": iso8601(crate::protocol::now_ms()) })).map_err(|e| e.to_string())?;
    let path = dir.join(file_name(agent));
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    crate::paths::write_atomic(&path, &body).map_err(|e| format!("cannot write {}: {}", path.display(), e))
}

/// `Ok(None)`: there is no manifest. A manifest that cannot be read is an error, as in Open Island (`loadManifest` throws).
pub fn read(dir: &Path, agent: &str) -> Result<Option<Manifest>, String> {
    let path = dir.join(file_name(agent));
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {}", path.display(), e)),
    };
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{} is not a valid manifest ({})", path.display(), e))?;
    let field = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    match field("hookCommand") {
        Some(hook_command) => Ok(Some(Manifest { hook_command, installed_at: field("installedAt").unwrap_or_default() })),
        None => Err(format!("{} has no hookCommand", path.display())),
    }
}

pub fn remove(dir: &Path, agent: &str) -> Result<(), String> {
    let path = dir.join(file_name(agent));
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot remove {}: {}", path.display(), e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_iso8601_utc() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_769_850_300_000), "2026-01-31T09:05:00Z");
        assert_eq!(iso8601(951_782_400_000), "2000-02-29T00:00:00Z");
        assert_eq!(iso8601(-1000), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn a_manifest_round_trips_and_goes_away() {
        let dir = std::env::current_exe().unwrap().parent().unwrap().join(format!("wp-manifest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(read(&dir, "gemini").unwrap(), None);
        write(&dir, "gemini", "\"C:/x/waitplay-hook.exe\" gemini").unwrap();
        let m = read(&dir, "gemini").unwrap().unwrap();
        assert_eq!(m.hook_command, "\"C:/x/waitplay-hook.exe\" gemini");
        assert!(m.installed_at.ends_with('Z'));
        assert!(dir.join("waitplay-gemini-hooks-install.json").is_file());
        std::fs::write(dir.join(file_name("grok")), "nope").unwrap();
        assert!(read(&dir, "grok").is_err());
        remove(&dir, "gemini").unwrap();
        remove(&dir, "gemini").unwrap();
        assert_eq!(read(&dir, "gemini").unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
