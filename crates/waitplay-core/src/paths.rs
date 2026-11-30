//! Where Vibe Play keeps its small cross-process files, and where its executables live.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// `<temp>/waitplay`: hand-off files between hooks, the bridge and the companion app. Every process derives it the same
/// way (`std::env::temp_dir`), so an isolated `TEMP`/`TMPDIR` isolates a whole Vibe Play instance.
pub fn signal_dir() -> PathBuf {
    std::env::temp_dir().join("waitplay")
}

pub fn ensure_signal_dir() -> PathBuf {
    let d = signal_dir();
    let _ = fs::create_dir_all(&d);
    d
}

/// Port of the bridge (`BRIDGE_PORT`, default 3150).
pub fn bridge_port() -> u16 {
    std::env::var("BRIDGE_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(3150)
}

fn looks_like_repo(dir: &Path) -> bool {
    dir.join("package.json").is_file() && dir.join("integrations").is_dir()
}

/// The Vibe Play checkout: `WAITPLAY_HOME`, else the nearest ancestor of the running executable that looks like the repo.
pub fn repo_root() -> Option<PathBuf> {
    if let Ok(h) = std::env::var("WAITPLAY_HOME") {
        let p = PathBuf::from(h.trim());
        if p.is_dir() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let mut cur = exe.parent();
    while let Some(dir) = cur {
        if looks_like_repo(dir) {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

/// An executable that ships next to the running one (`waitplay`, `waitplay-bridge`, `waitplay-hook`).
pub fn sibling_exe(name: &str) -> PathBuf {
    let file = format!("{}{}", name, std::env::consts::EXE_SUFFIX);
    match std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        Some(dir) => dir.join(file),
        None => PathBuf::from(file),
    }
}

/// Path of the companion app binary, if it exists.
pub fn app_exe() -> Option<PathBuf> {
    let p = sibling_exe("waitplay");
    if p.is_file() {
        return Some(p);
    }
    let root = repo_root()?;
    for profile in ["release", "debug"] {
        let c = root.join("target").join(profile).join(format!("waitplay{}", std::env::consts::EXE_SUFFIX));
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

/// Writes through a temp file and renames, so a reader never sees half a file.
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, contents)?;
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Per-user data folder: `%LOCALAPPDATA%\WaitPlay`, `~/Library/Application Support/WaitPlay`, else `$XDG_DATA_HOME/WaitPlay`.
/// `WAITPLAY_CONFIG_DIR` overrides it (tests, portable installs).
pub fn app_support_dir() -> PathBuf {
    if let Some(over) = std::env::var_os("WAITPLAY_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(over);
    }
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join("Library").join("Application Support"));
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".local").join("share")));
    base.unwrap_or_else(std::env::temp_dir).join("WaitPlay")
}

/// Where log files go: `~/Library/Logs/WaitPlay` on macOS, `<app support>/logs` elsewhere.
pub fn log_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(h) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            if std::env::var_os("WAITPLAY_CONFIG_DIR").map_or(true, |v| v.is_empty()) {
                return PathBuf::from(h).join("Library").join("Logs").join("WaitPlay");
            }
        }
    }
    app_support_dir().join("logs")
}

/// The last rate-limit numbers Claude Code reported to its status line (written by `waitplay-hook statusline`, read by the app).
pub fn claude_rate_limits_file() -> PathBuf {
    app_support_dir().join("claude-rate-limits.json")
}

/// The user's home folder (`USERPROFILE` on Windows, `HOME` elsewhere).
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// Claude Code's configuration folder under `home`: `claude_config_dir_env` (the value of `CLAUDE_CONFIG_DIR`, `~` allowed) when it is
/// set and not empty, else `<home>/.claude`. Pure, so tests pass what they want instead of the real environment.
pub fn claude_config_dir_in(home: &Path, claude_config_dir_env: Option<&std::ffi::OsStr>) -> PathBuf {
    if let Some(raw) = claude_config_dir_env.filter(|v| !v.is_empty()) {
        let text = raw.to_string_lossy();
        if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
            return home.join(rest);
        }
        if text == "~" {
            return home.to_path_buf();
        }
        return PathBuf::from(raw);
    }
    home.join(".claude")
}

/// The Claude configuration folder in force: the one the user chose in Settings, else `CLAUDE_CONFIG_DIR`, else `<home>/.claude`
/// (Open Island's `ClaudeConfigDirectory.resolved`: user setting > environment > default).
pub fn claude_config_dir_effective(home: &Path) -> PathBuf {
    crate::settings::claude_config_dir_setting().unwrap_or_else(|| claude_config_dir_in(home, std::env::var_os("CLAUDE_CONFIG_DIR").as_deref()))
}

/// Where Claude Code keeps its settings, hooks and transcripts on this machine (see [`claude_config_dir_effective`]).
pub fn claude_config_dir() -> Option<PathBuf> {
    Some(claude_config_dir_effective(&home_dir()?))
}

/// Codex's folder under `home`: `codex_home_env` (the value of `CODEX_HOME`, `~` allowed) when it is set and not empty, else
/// `<home>/.codex`. Pure, like [`claude_config_dir_in`].
pub fn codex_home_in(home: &Path, codex_home_env: Option<&std::ffi::OsStr>) -> PathBuf {
    if let Some(raw) = codex_home_env.filter(|v| !v.is_empty()) {
        let text = raw.to_string_lossy();
        if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
            return home.join(rest);
        }
        if text == "~" {
            return home.to_path_buf();
        }
        return PathBuf::from(raw);
    }
    home.join(".codex")
}

/// Where Codex keeps its configuration, hooks and session rollouts on this machine (`CODEX_HOME`, else `~/.codex`).
pub fn codex_home() -> Option<PathBuf> {
    let home = home_dir()?;
    Some(codex_home_in(&home, std::env::var_os("CODEX_HOME").as_deref()))
}
