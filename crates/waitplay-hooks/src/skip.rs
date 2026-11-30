// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! `HookSkipConfiguration`: a per-process switch that makes every hook a no-op, so a wrapper can delegate one child process away from
//! Vibe Play without changing the global hook installation.

/// Vibe Play's own key.
pub const SKIP_KEY: &str = "WAITPLAY_SKIP_HOOKS";
/// Open Island's key and Vibe Island's older alias: wrappers written for either keep working.
pub const OPEN_ISLAND_SKIP_KEY: &str = "OPEN_ISLAND_SKIP_HOOKS";
pub const VIBE_ISLAND_SKIP_KEY: &str = "VIBE_ISLAND_SKIP";

/// Common shell-friendly truthy spellings; everything else (empty, `0`, `false`, anything unknown) is false.
fn is_truthy(value: Option<&str>) -> bool {
    matches!(value.map(|v| v.trim().to_lowercase()).as_deref(), Some("1" | "true" | "yes" | "on"))
}

/// True when the environment explicitly asks for hook no-op mode.
pub fn should_skip_hooks(var: &dyn Fn(&str) -> Option<String>) -> bool {
    [SKIP_KEY, OPEN_ISLAND_SKIP_KEY, VIBE_ISLAND_SKIP_KEY].iter().any(|k| is_truthy(var(k).as_deref()))
}

pub fn skipped_by_environment() -> bool {
    should_skip_hooks(&|k| std::env::var(k).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn the_skip_key_accepts_truthy_values() {
        for value in ["1", "true", "TRUE", "yes", "on", " 1 "] {
            assert!(should_skip_hooks(&env(&[(SKIP_KEY, value)])), "{:?}", value);
            assert!(should_skip_hooks(&env(&[(OPEN_ISLAND_SKIP_KEY, value)])), "{:?}", value);
        }
    }

    #[test]
    fn the_vibe_island_alias_is_supported() {
        assert!(should_skip_hooks(&env(&[(VIBE_ISLAND_SKIP_KEY, "1")])));
    }

    #[test]
    fn falsy_or_missing_values_keep_the_hooks_on() {
        for value in ["", "0", "false", "no", "off", "random"] {
            assert!(!should_skip_hooks(&env(&[(SKIP_KEY, value)])), "{:?}", value);
        }
        assert!(!should_skip_hooks(&env(&[])));
    }
}
