//! What the app tells the bridge about the machine, in one `POST /discovered`: the agent processes it found, which desktop apps run, the
//! jump targets and attachment states the terminal probes resolved for the sessions the bridge listed. The bridge feeds it to
//! `process_monitoring::reconcile_session_liveness` (the Open Island `ProcessMonitoringCoordinator.reconcileSessionAttachments`), so
//! the platform half (scanning, probing) stays in the app and the session state stays in one place.

use crate::process_monitoring::{AppRunning, ProcessSnapshot};
use crate::session_state::{AgentTool, JumpTarget, SessionAttachmentState};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

/// A list whose entries that do not parse are skipped (a scanner newer than the bridge may name a tool the bridge does not know):
/// one strange process must not cost the whole report.
fn lenient_vec<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    let items: Vec<serde_json::Value> = Vec::deserialize(d)?;
    Ok(items.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

fn lenient_map<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<HashMap<String, T>, D::Error> {
    let items: HashMap<String, serde_json::Value> = HashMap::deserialize(d)?;
    Ok(items.into_iter().filter_map(|(k, v)| Some((k, serde_json::from_value(v).ok()?))).collect())
}

/// Snapshots accepted from one report (the body is capped at 256 KB by the bridge).
pub const MAX_PROCESSES: usize = 256;
/// Jump targets / attachment states accepted from one report.
pub const MAX_RESOLUTIONS: usize = 256;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessReport {
    /// Every agent process the scan found (`ActiveAgentProcessDiscovery.ProcessSnapshot`).
    #[serde(deserialize_with = "lenient_vec")]
    pub processes: Vec<ProcessSnapshot>,
    pub app_running: AppRunning,
    /// Session id -> the jump target `TerminalJumpTargetResolver` found for it.
    #[serde(deserialize_with = "lenient_map")]
    pub jump_targets: HashMap<String, JumpTarget>,
    /// Session id -> `TerminalSessionAttachmentProbe`'s verdict.
    #[serde(deserialize_with = "lenient_map")]
    pub attachment_states: HashMap<String, SessionAttachmentState>,
    /// Session id -> the agent pid its hook reported (Vibe Play's strongest liveness signal).
    #[serde(deserialize_with = "lenient_map")]
    pub session_pids: HashMap<String, u32>,
    /// Tools whose processes the scanner of the reporting system cannot see at all: their sessions are not aged out by a scan that
    /// could never find them.
    #[serde(deserialize_with = "lenient_vec")]
    pub tools_not_scanned: Vec<AgentTool>,
}

fn keep_first<T>(map: &mut HashMap<String, T>, max: usize) {
    if map.len() > max {
        let keep: Vec<String> = map.keys().take(max).cloned().collect();
        map.retain(|k, _| keep.contains(k));
    }
}

impl ProcessReport {
    /// Bounds a report that came over the wire.
    pub fn bounded(mut self) -> ProcessReport {
        self.processes.truncate(MAX_PROCESSES);
        keep_first(&mut self.jump_targets, MAX_RESOLUTIONS);
        keep_first(&mut self.attachment_states, MAX_RESOLUTIONS);
        keep_first(&mut self.session_pids, MAX_RESOLUTIONS);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_round_trips_and_missing_fields_default() {
        let mut r = ProcessReport::default();
        r.processes.push(ProcessSnapshot::new(AgentTool::Codex, Some("s1"), Some("/w"), Some("/dev/ttys001")));
        r.app_running.codex_app = true;
        r.attachment_states.insert("s1".into(), SessionAttachmentState::Attached);
        r.session_pids.insert("s1".into(), 42);
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<ProcessReport>(&json).unwrap(), r);
        let empty: ProcessReport = serde_json::from_str("{}").unwrap();
        assert!(empty.processes.is_empty() && !empty.app_running.codex_app);
        let only_processes: ProcessReport = serde_json::from_str(r#"{"processes":[{"tool":"claudeCode","pid":7}]}"#).unwrap();
        assert_eq!(only_processes.processes[0].pid, Some(7));
    }

    #[test]
    fn entries_that_do_not_parse_are_skipped() {
        let r: ProcessReport = serde_json::from_str(
            r#"{"processes":[{"tool":"nonsense","pid":1},{"tool":"codex","pid":2}],"attachmentStates":{"a":"attached","b":"weird"},"toolsNotScanned":["codex","nope"]}"#,
        )
        .unwrap();
        assert_eq!(r.processes.len(), 1);
        assert_eq!(r.processes[0].pid, Some(2));
        assert_eq!(r.attachment_states.len(), 1);
        assert_eq!(r.tools_not_scanned, vec![AgentTool::Codex]);
    }

    #[test]
    fn bounded_cuts_an_oversized_report() {
        let mut r = ProcessReport::default();
        r.processes = vec![ProcessSnapshot::default(); MAX_PROCESSES + 10];
        for i in 0..MAX_RESOLUTIONS + 5 {
            r.session_pids.insert(format!("s{}", i), 1);
        }
        let b = r.bounded();
        assert_eq!(b.processes.len(), MAX_PROCESSES);
        assert_eq!(b.session_pids.len(), MAX_RESOLUTIONS);
    }
}
