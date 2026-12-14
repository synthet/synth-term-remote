//! Host extension wire schema, version 1 (ORC-12.1).
//!
//! The pinned `session-sharing-protocol` cannot gain messages, so the orchestrator talks to the
//! Synth Term host over a separate per-session link. Every frame is compact JSON with the envelope
//! `{"v":1,"type":...}`. Parsing is strict: an unknown `v` or `type`, a missing required field
//! or any field outside the schema is an error. An `Option` field may be omitted or `null`. An `answer` names an option and never carries bytes or keys;
//! the host-side adapter owns key encoding (DESIGN §3).

use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The only schema version this module reads or writes.
pub const VERSION: u64 = 1;

/// Frames the host sends to the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum HostFrame {
    #[serde(rename = "hello")]
    Hello(Hello),
    #[serde(rename = "state")]
    State(HostState),
    #[serde(rename = "answer.result")]
    AnswerResult(AnswerResult),
    #[serde(rename = "decision.closed")]
    DecisionClosed(DecisionClosed),
    /// A person at the host took over the session.
    #[serde(rename = "take_over")]
    TakeOver(HostTakeOver),
}

/// Frames the server sends to the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ServerFrame {
    /// Ask the host to send a fresh `state`.
    #[serde(rename = "observe.refresh")]
    ObserveRefresh(Empty),
    #[serde(rename = "decision.opened")]
    DecisionOpened(DecisionOpened),
    #[serde(rename = "answer")]
    Answer(Answer),
    #[serde(rename = "take_over")]
    TakeOver(ServerTakeOver),
}

/// A frame with no fields besides `v` and `type`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub session_id: String,
    pub host_id: String,
    pub execution_id: String,
    pub stream_epoch: String,
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostState {
    /// Rises whenever anything below changes.
    pub host_generation: u64,
    /// `None` before the share has sent any event.
    pub last_event_no: Option<u64>,
    pub run_state: HostRunState,
    /// CLI agent status as the host reports it, `None` when no agent is detected.
    pub cli_agent_status: Option<String>,
    pub window_size: WindowSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostRunState {
    Running,
    Idle,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSize {
    pub num_rows: u32,
    pub num_cols: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerResult {
    pub attempt_id: String,
    pub status: AnswerStatus,
    /// Present exactly when `status` is `rejected`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<RejectReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerStatus {
    /// Refused without writing anything.
    Rejected,
    /// Written to the terminal; no confirmation yet.
    Submitted,
    /// The adapter saw the signal it expects after this answer.
    Confirmed,
    /// The outcome cannot be established; never retried automatically.
    Uncertain,
}

/// Why the host refused an answer without writing (DESIGN §5, "Host response semantics").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    StaleGeneration,
    StalePolicyRevision,
    WrongExecution,
    Revoked,
    Expired,
    InvalidOption,
    /// The attempt id was reused with different content.
    AttemptConflict,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionClosed {
    pub prompt_id: String,
    pub reason: CloseReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    HumanInput,
    TakeOver,
    Expired,
    PromptChanged,
    ProcessExited,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionOpened {
    pub prompt_id: String,
    pub generation: u64,
    pub host_generation: u64,
    pub policy_revision: u64,
    pub options: Vec<DecisionOption>,
    pub kind: DecisionKind,
    /// Unix seconds.
    pub expires_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionOption {
    pub option_id: String,
    pub index: u32,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Choice,
    Permission,
}

/// A conditional answer (DESIGN §5). It names an option; it carries no bytes or keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub session_id: String,
    pub host_id: String,
    pub execution_id: String,
    pub stream_epoch: String,
    pub prompt_id: String,
    pub expected_generation: u64,
    pub expected_policy_revision: u64,
    pub option_id: String,
    pub attempt_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostTakeOver {
    pub origin: HostOrigin,
}

/// The only origin a host-sent `take_over` may name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostOrigin {
    Host,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerTakeOver {
    pub origin: TakeOverOrigin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeOverOrigin {
    Tray,
    Remote,
}

/// Why a frame was refused.
#[derive(Debug)]
pub enum ParseError {
    /// Not JSON, or JSON that is not an object.
    NotJsonObject,
    /// `v` is missing or is not [`VERSION`].
    UnsupportedVersion,
    /// Unknown `type`, a missing or extra field, or a field of the wrong shape.
    Schema(String),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::NotJsonObject => f.write_str("frame is not a JSON object"),
            ParseError::UnsupportedVersion => write!(f, "frame version is not {VERSION}"),
            ParseError::Schema(detail) => {
                write!(f, "frame does not match schema v{VERSION}: {detail}")
            }
        }
    }
}

impl std::error::Error for ParseError {}

pub fn parse_host_frame(text: &str) -> Result<HostFrame, ParseError> {
    let frame: HostFrame = parse(text)?;
    if let HostFrame::AnswerResult(result) = &frame {
        let rejected = result.status == AnswerStatus::Rejected;
        if rejected != result.reason.is_some() {
            return Err(ParseError::Schema(
                "answer.result has a reason exactly when its status is rejected".to_owned(),
            ));
        }
    }
    Ok(frame)
}

pub fn parse_server_frame(text: &str) -> Result<ServerFrame, ParseError> {
    parse(text)
}

/// Serializes a host frame. Callers must keep the `answer.result` rule that
/// [`parse_host_frame`] checks: a `reason` exactly when the status is `rejected`.
pub fn to_json_host(frame: &HostFrame) -> String {
    debug_assert!(
        !matches!(frame, HostFrame::AnswerResult(r) if (r.status == AnswerStatus::Rejected) != r.reason.is_some()),
        "answer.result reason must be present exactly when rejected"
    );
    to_json(frame)
}

pub fn to_json_server(frame: &ServerFrame) -> String {
    to_json(frame)
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T, ParseError> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|_| ParseError::NotJsonObject)?;
    let serde_json::Value::Object(mut object) = value else {
        return Err(ParseError::NotJsonObject);
    };
    if object.remove("v").and_then(|v| v.as_u64()) != Some(VERSION) {
        return Err(ParseError::UnsupportedVersion);
    }
    serde_json::from_value(serde_json::Value::Object(object))
        .map_err(|e| ParseError::Schema(e.to_string()))
}

/// Compact JSON with `v` first, then `type`, then the fields in declaration order.
fn to_json<T: Serialize>(frame: &T) -> String {
    #[derive(Serialize)]
    struct Envelope<'a, T> {
        v: u64,
        #[serde(flatten)]
        frame: &'a T,
    }
    serde_json::to_string(&Envelope { v: VERSION, frame }).expect("frames always serialize")
}

#[cfg(test)]
#[path = "synth_ext_tests.rs"]
mod tests;
