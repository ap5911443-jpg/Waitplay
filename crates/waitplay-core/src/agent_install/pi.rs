// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Pi: a small extension file in `~/.pi/agent/extensions`.

use super::*;

pub(super) const PI_TEMPLATE: &str = include_str!("../../../waitplay-app/assets/pi_extension.ts");
pub(super) const PI_MARK: &str = "// waitplay-managed:";
pub(super) const PI_PLACEHOLDER: &str = "__WAITPLAY_HOOK__";

pub(super) fn pi_source(exe: &Path) -> Result<String, String> {
    let literal = serde_json::to_string(&exe.to_string_lossy().replace('\\', "/")).map_err(|e| e.to_string())?;
    Ok(PI_TEMPLATE.replace(PI_PLACEHOLDER, &literal))
}

pub(super) fn pi_install(path: &Path, exe: &Path) -> Result<(), String> {
    if let Some(existing) = read_text(path)? {
        if !existing.trim_start().starts_with(PI_MARK) {
            return Err(format!("{} already exists and was not written by Vibe Play", path.display()));
        }
    }
    write_bytes(path, pi_source(exe)?.as_bytes())
}

pub(super) fn pi_remove(path: &Path) -> Result<(), String> {
    match read_text(path)? {
        Some(existing) if existing.trim_start().starts_with(PI_MARK) => std::fs::remove_file(path).map_err(|e| format!("cannot remove {}: {}", path.display(), e)),
        _ => Ok(()),
    }
}

pub(super) fn pi_state(path: &Path, exe: &Path) -> State {
    match read_text(path) {
        Ok(None) => State::NotConfigured,
        Ok(Some(text)) if !text.trim_start().starts_with(PI_MARK) => State::Error(format!("{} exists and was not written by Vibe Play", path.display())),
        Ok(Some(text)) => match pi_source(exe) {
            Ok(want) if text == want => State::Configured,
            Ok(_) => State::Outdated,
            Err(e) => State::Error(e),
        },
        Err(e) => State::Error(e),
    }
}
