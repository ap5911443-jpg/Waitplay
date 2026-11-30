//! Connecting the agents whose hooks Vibe Play writes into the agent's own configuration. The installers live in
//! `waitplay_core::agent_install` so that `waitplay-hook setup ...` (the command-line counterpart of Open Island's `OpenIslandSetup`)
//! and the apps share one implementation; this module is the apps' way in.

pub use waitplay_core::agent_install::*;
