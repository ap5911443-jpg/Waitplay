//! Shared building blocks for every Vibe Play binary: the event protocol, the small files processes hand to each other,
//! and a loopback client for the bridge.

pub mod agent_install;
pub mod claude;
pub mod claude_transcript;
pub mod claude_install;
pub mod client;
pub mod codex_prompt;
pub mod companion_state;
pub mod codex_install;
pub mod hook_health;
pub mod i18n;
pub mod insights;
pub mod island_geometry;
pub mod island_model;
pub mod island_prefs;
pub mod island_surface;
pub mod paths;
pub mod process;
pub mod process_monitoring;
pub mod process_report;
pub mod settings;
pub mod protocol;
pub mod session_discovery;
pub mod rfc3339;
pub mod session_bridge;
pub mod remote;
pub mod session_registry;
pub mod session_state;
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
