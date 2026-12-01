// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Grok Build hooks: what `agents::classify` does not already cover, and the ended-session rule of Open Island's `handleGrokHook`.

use crate::agents::Plan;
use serde_json::{Map, Value};
use std::path::PathBuf;
use waitplay_core::{paths, signals};

/// `Some` when the payload's event needs more than the generic classification of `agents::classify`.
pub fn classify(_data: &Value) -> Option<Plan> {
    None
}

/// The keys the session record learns from the payload (see `agents::meta_for`).
pub fn meta(_data: &Value) -> Map<String, Value> {
    Map::new()
}

fn ended_marker(session: &str) -> PathBuf {
    paths::signal_dir().join(format!(".waitplay-ended-{}", signals::signal_file_id(session)))
}

/// `handleGrokHook`: SessionStart always re-opens a session; every other event is ignored once the session has ended, so a late hook
/// cannot rewrite the phase or summary after SessionEnd. The hook process has no session table of its own, so the end is remembered
/// in a marker file next to the other hand-off files.
pub fn admit(session: &str, plan: &Plan) -> bool {
    let marker = ended_marker(session);
    match plan {
        Plan::SessionStart => {
            let _ = std::fs::remove_file(&marker);
            true
        }
        Plan::End => {
            let _ = paths::write_atomic(&marker, b"1");
            true
        }
        _ => !marker.exists(),
    }
}
