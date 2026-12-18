//! Headless decision orchestrator (ORC). This module holds the types its stages share. The VT
//! screen, the OSC 777 scanner and the stream observer arrive in ORC-05.2 to ORC-05.4; run state is
//! `hub::RunState` (ORC-01), so there is no second run-state type here.

pub mod observer;

pub mod osc;

pub mod screen;

use serde::{Deserialize, Serialize};

pub mod config;

pub mod enroll;

pub mod recognize;

pub mod policy;

pub mod journal;

pub mod evidence;

/// Decider trait and the Jev stdio client (ORC-09.2).
pub mod jev;

/// Per-session decision pipeline for Observe and Recommend (ORC-10.1).
pub mod decision;

/// Plain-text view of a shared terminal's screen at one moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScreenSnapshot {
    /// Visible rows as text, top to bottom.
    pub rows: Vec<String>,
    /// Zero-based cursor row and column.
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub alt_screen: bool,
    pub num_rows: usize,
    pub num_cols: usize,
    /// The last event fed before this snapshot; `None` while only the join scrollback is shown.
    pub last_event_no: Option<usize>,
    /// Built from events replayed at join, not from live output.
    pub replay: bool,
    /// No live bytes arrived for the quiet period.
    pub stable: bool,
}

/// A CLI agent notification read from OSC 777 (`warp://cli-agent`). Mirrors the fields of warp's
/// `CLIAgentNotification` that the orchestrator uses; warp crates are not dependencies here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OscSignal {
    pub v: Option<u32>,
    pub agent: Option<String>,
    pub event: String,
    pub session_id: Option<String>,
    pub tool_name: Option<String>,
    pub tool_input: Option<serde_json::Value>,
    pub summary: Option<String>,
}

/// Whether the orchestrator may trust what it observes enough to answer automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum Eligibility {
    Eligible,
    Ineligible(IneligibleReason),
}

/// Why a session's observation is not trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IneligibleReason {
    /// No join snapshot has been received yet.
    NoInitialState,
    /// Output is still the replay of events sent before the join.
    Replay,
    /// An event number was skipped; a resync is outstanding or replayed the same gap.
    EventGap,
    /// `hub::RunState::Unknown`.
    UnknownRunState,
    /// A PTY frame was over the size cap or failed to decode.
    DecodeFailure,
}

/// The in-process handle to a running orchestrator (ORC-07.3). It is the only way to enroll: no
/// HTTP or WebSocket route reaches it. ORC-10.2 adds the session pipeline, `snapshot` and
/// `take_over`; ORC-11 drives it from the tray.
#[derive(Clone)]
pub struct OrchestratorHandle {
    inner: std::sync::Arc<std::sync::Mutex<HandleState>>,
    hub: std::sync::Arc<crate::hub::Hub>,
}

struct HandleState {
    config_path: std::path::PathBuf,
    state_dir: std::path::PathBuf,
    /// `None` after a reload failed: nothing can be enrolled until a reload succeeds.
    config: Option<config::LoadedConfig>,
    registry: enroll::EnrollmentRegistry,
}

/// Why an enrollment through the handle failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandleError {
    Enroll(enroll::EnrollError),
    /// The last reload failed, so there is no valid config.
    ConfigUnavailable,
}

impl OrchestratorHandle {
    /// A handle over a config that already loaded. `state_dir` is where orchestrator state lives.
    pub fn new(
        config_path: std::path::PathBuf,
        state_dir: std::path::PathBuf,
        config: config::LoadedConfig,
        hub: std::sync::Arc<crate::hub::Hub>,
    ) -> Self {
        Self {
            inner: std::sync::Arc::new(std::sync::Mutex::new(HandleState {
                config_path,
                state_dir,
                config: Some(config),
                registry: enroll::EnrollmentRegistry::new(),
            })),
            hub,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HandleState> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Profile names and modes, in name order. Empty while the config is unavailable.
    pub fn profiles(&self) -> Vec<(String, config::Mode)> {
        self.state()
            .config
            .as_ref()
            .map(|loaded| {
                loaded
                    .config
                    .profiles
                    .iter()
                    .map(|(name, profile)| (name.clone(), profile.mode))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn policy_revision(&self) -> Option<u64> {
        self.state()
            .config
            .as_ref()
            .map(|loaded| loaded.policy_revision)
    }

    pub fn state_dir(&self) -> std::path::PathBuf {
        self.state().state_dir.clone()
    }

    /// Enrolls a session the hub lists as live under `profile`.
    pub fn enroll(
        &self,
        session_id: session_sharing_protocol::common::SessionId,
        profile: &str,
    ) -> Result<enroll::Enrollment, HandleError> {
        let live = self.hub.list_sessions();
        let mut state = self.state();
        let state = &mut *state;
        let config = state
            .config
            .as_ref()
            .ok_or(HandleError::ConfigUnavailable)?;
        state
            .registry
            .enroll(session_id, profile, config, &live)
            .cloned()
            .map_err(HandleError::Enroll)
    }

    pub fn unenroll(
        &self,
        session_id: session_sharing_protocol::common::SessionId,
    ) -> Option<enroll::Enrollment> {
        self.state().registry.unenroll(session_id)
    }

    pub fn enrollment(
        &self,
        session_id: session_sharing_protocol::common::SessionId,
    ) -> Option<enroll::Enrollment> {
        self.state().registry.get(session_id).cloned()
    }

    /// Loads the config file again. On success, enrollments whose profile or deciders changed are
    /// dropped and returned. On failure every enrollment is dropped and nothing can be enrolled
    /// until a reload succeeds.
    pub fn reload_config(
        &self,
    ) -> Result<Vec<session_sharing_protocol::common::SessionId>, config::ConfigError> {
        let mut state = self.state();
        match config::load(&state.config_path) {
            Ok(loaded) => {
                let dropped = state.registry.reload(&loaded);
                state.config = Some(loaded);
                Ok(dropped)
            }
            Err(error) => {
                state.config = None;
                state.registry = enroll::EnrollmentRegistry::new();
                Err(error)
            }
        }
    }
}
