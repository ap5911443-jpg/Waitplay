// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! Payload decoding of this agent's hooks (scaffold: the owner of this module fills it in).

use crate::agents::Plan;
use serde_json::{Map, Value};

/// `Some` when the payload's event needs more than the generic classification of `agents::classify`.
pub fn classify(_data: &Value) -> Option<Plan> {
    None
}

/// The keys the session record learns from the payload (see `agents::meta_for`).
pub fn meta(_data: &Value) -> Map<String, Value> {
    Map::new()
}
