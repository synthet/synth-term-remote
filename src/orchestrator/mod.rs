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
