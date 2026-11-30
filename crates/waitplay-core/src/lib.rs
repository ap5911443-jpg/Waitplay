//! Shared building blocks for every Vibe Play binary: the event protocol, the small files processes hand to each other,
//! and a loopback client for the bridge.

pub mod claude;
pub mod claude_transcript;
pub mod client;
pub mod companion_state;
pub mod hook_health;
pub mod i18n;
pub mod insights;
pub mod paths;
pub mod process;
pub mod settings;
pub mod protocol;
pub mod rfc3339;
pub mod signals;
pub mod state;
pub mod subprocess;
pub mod term_env;
pub mod update;
pub mod token;

pub use client::BridgeClient;
pub use protocol::{
    now_ms, AgentEvent, AgentEventPayload, AgentSessionInfo, AgentStatus, AgentType, BridgeClientMessage, BridgeHealth, HealthStatus,
};
