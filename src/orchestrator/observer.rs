//! Stream observer (ORC-05.4).
//!
//! Turns one session's `viewer::DownstreamMessage` stream into screen snapshots and OSC 777
//! signals, and says whether what it sees can be trusted for automatic answers. [`Observer::handle`]
//! is a synchronous state machine; [`Observer::run`] is the thin async loop around it that also
//! emits the stable snapshot after a quiet period.
//!
//! - **Join.** `JoinedSuccessfully` resets everything. The screen is sized from `window_size` and
//!   seeded from the scrollback as `web/app.js` `writeScrollbackBlock` does, the run state comes
//!   from `hub::scrollback_run_state`, and `latest_event_no` is the replay boundary.
//! - **Replay.** Events at or below the boundary are fed but marked replay, and the session stays
//!   ineligible until a live event arrives. The seeded screen counts as replay too.
//! - **Gaps.** Event numbers must follow on from the last one. A gap emits `ResyncRequested` for the
//!   caller to pass to `Hub::resync_observer`; later events are dropped until the replay brings the
//!   missing one. If the replay starts past the gap again, the hub does not have it: the session
//!   stays ineligible until the next join, and no second resync is asked for.
//! - **Frames.** A PTY frame whose 4-byte LZ4 size prefix exceeds [`MAX_FRAME_BYTES`] is not
//!   decoded. That, or a frame that fails to decode, makes the session ineligible until the next join.
//! - **Stability.** A snapshot is `stable` only when [`Observer::quiet`] is called after live output,
//!   once per quiet period.
//!
//! The frame cap, the quiet period and keeping the seeded screen non-stable until live output are
//! the spec's recommended values, not yet confirmed by the owner. The captures carry no arrival
//! times, so the quiet period is not derived from them.

use std::time::Duration;

use session_sharing_protocol::common::{
    OrderedTerminalEvent, OrderedTerminalEventType, Scrollback,
};
use session_sharing_protocol::viewer::DownstreamMessage;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;

use super::osc::OscScanner;
use super::screen::Screen;
use super::{Eligibility, IneligibleReason, OscSignal, ScreenSnapshot};
use crate::hub::{RunState, scrollback_run_state};

/// Largest decompressed PTY frame decoded, as declared by its size prefix. PTY reads are a few KiB.
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Live output must pause this long before a snapshot is stable.
pub const QUIET_PERIOD: Duration = Duration::from_millis(750);

#[derive(Clone, Debug, PartialEq)]
pub enum ObserverOutput {
    /// The screen after a join or a terminal event, or the stable one after a quiet period.
    Snapshot {
        snapshot: ScreenSnapshot,
        run_state: RunState,
        eligibility: Eligibility,
    },
    Osc {
        signal: OscSignal,
        replay: bool,
    },
    /// Ask the hub to replay events after `after`, or to send a fresh join when it is `None`.
    ResyncRequested {
        after: Option<usize>,
    },
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resync {
    None,
    /// Waiting for the event after `after`; `highest` is the highest number seen since the gap.
    Outstanding {
        after: Option<usize>,
        highest: usize,
    },
    /// The replay skipped the same gap.
    Failed,
}

pub struct Observer {
    screen: Option<Screen>,
    osc: OscScanner,
    run_state: RunState,
    boundary: Option<usize>,
    last_event_no: Option<usize>,
    resync: Resync,
    decode_failed: bool,
    live_seen: bool,
    /// Live output arrived since the last stable snapshot.
    unstable: bool,
    /// Counts live changes, so the loop can restart its quiet timer.
    live_changes: u64,
    closed: bool,
}

impl Default for Observer {
    fn default() -> Self {
        Self::new()
    }
}

impl Observer {
    pub fn new() -> Self {
        Observer {
            screen: None,
            osc: OscScanner::default(),
            run_state: RunState::Unknown,
            boundary: None,
            last_event_no: None,
            resync: Resync::None,
            decode_failed: false,
            live_seen: false,
            unstable: false,
            live_changes: 0,
            closed: false,
        }
    }

    pub fn handle(&mut self, message: DownstreamMessage) -> Vec<ObserverOutput> {
        if self.closed {
            return Vec::new();
        }
        match message {
            DownstreamMessage::JoinedSuccessfully {
                scrollback,
                latest_event_no,
                window_size,
                ..
            } => {
                self.join(
                    &scrollback,
                    latest_event_no,
                    window_size.num_rows,
                    window_size.num_cols,
                );
                vec![self.snapshot_output(true, false)]
            }
            DownstreamMessage::OrderedTerminalEvent(event) => self.event(event),
            DownstreamMessage::SessionEnded { .. } => {
                self.closed = true;
                vec![ObserverOutput::Closed]
            }
            _ => Vec::new(),
        }
    }

    /// Called when no live output arrived for the quiet period: one stable snapshot, if live output
    /// arrived since the last one.
    pub fn quiet(&mut self) -> Vec<ObserverOutput> {
        if self.closed || self.screen.is_none() || !self.unstable {
            return Vec::new();
        }
        self.unstable = false;
        vec![self.snapshot_output(false, true)]
    }

    pub fn eligibility(&self) -> Eligibility {
        let reason = if self.screen.is_none() {
            IneligibleReason::NoInitialState
        } else if self.decode_failed {
            IneligibleReason::DecodeFailure
        } else if self.resync != Resync::None {
            IneligibleReason::EventGap
        } else if self.run_state == RunState::Unknown {
            IneligibleReason::UnknownRunState
        } else if !self.live_seen {
            IneligibleReason::Replay
        } else {
            return Eligibility::Eligible;
        };
        Eligibility::Ineligible(reason)
    }

    /// Forwards the outputs of every message, plus a stable snapshot once live output has been
    /// quiet for `quiet_period`. Ends at `SessionEnded`, or when either channel closes.
    pub async fn run(
        mut self,
        mut messages: UnboundedReceiver<DownstreamMessage>,
        quiet_period: Duration,
        outputs: UnboundedSender<ObserverOutput>,
    ) {
        let mut deadline: Option<Instant> = None;
        loop {
            let message = match deadline {
                Some(at) => tokio::select! {
                    message = messages.recv() => message,
                    () = tokio::time::sleep_until(at) => {
                        deadline = None;
                        for output in self.quiet() {
                            if outputs.send(output).is_err() {
                                return;
                            }
                        }
                        continue;
                    }
                },
                None => messages.recv().await,
            };
            let Some(message) = message else {
                return;
            };
            let changes = self.live_changes;
            let produced = self.handle(message);
            if self.live_changes != changes {
                deadline = Some(Instant::now() + quiet_period);
            }
            for output in produced {
                if outputs.send(output).is_err() {
                    return;
                }
            }
            if self.closed {
                return;
            }
        }
    }

    fn join(&mut self, scrollback: &Scrollback, latest: Option<usize>, rows: usize, cols: usize) {
        let mut screen = Screen::new(rows, cols);
        for block in &scrollback.blocks {
            let Ok(block) = serde_json::from_slice::<serde_json::Value>(&block.raw) else {
                continue;
            };
            let bytes = |key: &str| -> Vec<u8> {
                serde_json::from_value(block[key].clone()).unwrap_or_default()
            };
            let (command, output) = (bytes("stylized_command"), bytes("stylized_output"));
            if !command.is_empty() {
                screen.feed("\x1b[2m\u{276f}\x1b[0m ".as_bytes());
                screen.feed(&with_crlf(&command));
                screen.feed(b"\r\n");
            }
            if !output.is_empty() {
                screen.feed(&with_crlf(&output));
                screen.feed(b"\r\n");
            }
        }
        if scrollback.is_alt_screen_active {
            screen.feed(b"\x1b[?1049h");
        }
        *self = Observer {
            screen: Some(screen),
            run_state: scrollback_run_state(scrollback),
            boundary: latest,
            live_changes: self.live_changes,
            ..Observer::new()
        };
    }

    fn event(&mut self, event: OrderedTerminalEvent) -> Vec<ObserverOutput> {
        if self.screen.is_none() {
            return Vec::new();
        }
        let n = event.event_no;
        let expected = self.last_event_no.map_or(0, |last| last + 1);
        let repeated = self.last_event_no.is_some_and(|last| n <= last);
        match self.resync {
            Resync::None if repeated => return Vec::new(),
            Resync::None if n > expected => {
                self.resync = Resync::Outstanding {
                    after: self.last_event_no,
                    highest: n,
                };
                return vec![ObserverOutput::ResyncRequested {
                    after: self.last_event_no,
                }];
            }
            Resync::None => {}
            Resync::Outstanding { .. } if n == expected => self.resync = Resync::None,
            Resync::Outstanding { after, highest } if n > highest => {
                self.resync = Resync::Outstanding { after, highest: n };
                return Vec::new();
            }
            Resync::Outstanding { .. } if repeated => return Vec::new(),
            // The replay started past the gap again: the hub does not have the missing events.
            Resync::Outstanding { .. } => self.resync = Resync::Failed,
            Resync::Failed if repeated => return Vec::new(),
            Resync::Failed => {}
        }
        self.apply(event)
    }

    fn apply(&mut self, event: OrderedTerminalEvent) -> Vec<ObserverOutput> {
        let replay = self
            .boundary
            .is_some_and(|boundary| event.event_no <= boundary);
        self.last_event_no = Some(event.event_no);
        if !replay {
            self.live_seen = true;
        }
        let mut outputs = Vec::new();
        let Some(screen) = self.screen.as_mut() else {
            return outputs;
        };
        let changes_screen = match event.event_type {
            OrderedTerminalEventType::PtyBytesRead { bytes } => {
                match decode(&bytes) {
                    Some(data) => {
                        screen.feed(&data);
                        outputs.extend(
                            self.osc
                                .feed(&data)
                                .into_iter()
                                .map(|signal| ObserverOutput::Osc { signal, replay }),
                        );
                    }
                    None => self.decode_failed = true,
                }
                true
            }
            OrderedTerminalEventType::Resize { window_size } => {
                screen.resize(window_size.num_rows, window_size.num_cols);
                true
            }
            OrderedTerminalEventType::CommandExecutionStarted { .. } => {
                self.run_state = RunState::Running;
                false
            }
            OrderedTerminalEventType::CommandExecutionFinished { .. } => {
                self.run_state = RunState::Idle;
                false
            }
            _ => false,
        };
        if changes_screen && !replay {
            self.unstable = true;
            self.live_changes += 1;
        }
        outputs.push(self.snapshot_output(replay, false));
        outputs
    }

    fn snapshot_output(&self, replay: bool, stable: bool) -> ObserverOutput {
        let mut snapshot = self
            .screen
            .as_ref()
            .map(Screen::snapshot)
            .expect("snapshots are taken after the join");
        snapshot.last_event_no = self.last_event_no;
        snapshot.replay = replay;
        snapshot.stable = stable;
        ObserverOutput::Snapshot {
            snapshot,
            run_state: self.run_state,
            eligibility: self.eligibility(),
        }
    }
}

/// Decodes a size-prefixed LZ4 block, refusing a declared size above [`MAX_FRAME_BYTES`] before
/// anything is allocated.
fn decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let prefix: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
    if u32::from_le_bytes(prefix) as usize > MAX_FRAME_BYTES {
        return None;
    }
    lz4_flex::block::decompress_size_prepended(bytes).ok()
}

/// A lone LF becomes CRLF, as `withCrlf` in `web/app.js`.
fn with_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' && (index == 0 || bytes[index - 1] != b'\r') {
            out.push(b'\r');
        }
        out.push(byte);
    }
    out
}

#[cfg(test)]
#[path = "observer_tests.rs"]
mod tests;
