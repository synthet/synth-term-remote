//! OSC 777 `warp://cli-agent` scanner (ORC-05.3).
//!
//! A byte state machine over raw PTY output that survives event boundaries. It accepts
//! `ESC ] 777;notify;warp://cli-agent;<json>` ended by BEL or `ESC \\`, keeps everything after the
//! sentinel as the body (the JSON may contain `;`, as in warp's parser), and parses the body into
//! [`OscSignal`]. Any other OSC, an invalid body or a sequence over [`MAX_OSC_BYTES`] yields nothing.

use super::OscSignal;

/// Most OSC payload bytes (after `ESC ]`, before the terminator) buffered for one sequence. A longer
/// sequence is discarded and scanning resumes at the next byte.
pub const MAX_OSC_BYTES: usize = 256 * 1024;

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
const SENTINEL: &str = "warp://cli-agent";

#[derive(Clone, Copy, Debug, Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Osc,
    OscEscape,
}

/// Finds OSC 777 CLI-agent notifications in one session's PTY byte stream.
#[derive(Debug, Default)]
pub struct OscScanner {
    state: State,
    payload: Vec<u8>,
}

impl OscScanner {
    /// Feeds the next chunk of PTY bytes and returns the signals completed in it, in order.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<OscSignal> {
        let mut signals = Vec::new();
        for &byte in bytes {
            self.state = match (self.state, byte) {
                (State::Ground | State::Escape, ESC) => State::Escape,
                (State::Escape, b']') => {
                    self.payload.clear();
                    State::Osc
                }
                (State::Ground | State::Escape, _) => State::Ground,
                (State::Osc, BEL) | (State::OscEscape, b'\\') => {
                    signals.extend(parse(&std::mem::take(&mut self.payload)));
                    State::Ground
                }
                (State::Osc, ESC) => State::OscEscape,
                (State::Osc, _) if self.payload.len() < MAX_OSC_BYTES => {
                    self.payload.push(byte);
                    State::Osc
                }
                (State::Osc, _) => {
                    self.payload.clear();
                    State::Ground
                }
                // An escape that is not a terminator aborts the sequence and starts a new escape.
                (State::OscEscape, b']') => {
                    self.payload.clear();
                    State::Osc
                }
                (State::OscEscape, ESC) => {
                    self.payload.clear();
                    State::Escape
                }
                (State::OscEscape, _) => {
                    self.payload.clear();
                    State::Ground
                }
            };
        }
        signals
    }
}

fn parse(payload: &[u8]) -> Option<OscSignal> {
    let mut params = payload.splitn(4, |&byte| byte == b';');
    if params.next()? != b"777" || params.next()? != b"notify" {
        return None;
    }
    if std::str::from_utf8(params.next()?).ok()?.trim() != SENTINEL {
        return None;
    }
    serde_json::from_slice(params.next()?).ok()
}

#[cfg(test)]
#[path = "osc_tests.rs"]
mod tests;
