//! Text view of a shared terminal's screen (ORC-05.2).
//!
//! Wraps the `vt100` crate behind `feed`, `resize` and `snapshot`. The ORC-05.2 spike compared it with
//! `alacritty_terminal` 0.26.0 on the ORC-03.2 captures: both drew the same menus, but `vt100` 0.18.1
//! (MIT) needs 9 crates against 37, and carries no PTY or event loop.
//!
//! Synchronized output (DEC mode 2026) is tracked here rather than left to the crate: while bytes
//! between `ESC [ ? 2026 h` and `ESC [ ? 2026 l` are fed, `snapshot` returns the snapshot taken when
//! the frame began, so a half-drawn menu is never seen. Only these exact sequences are recognized,
//! as Claude Code sends them; a frame that never ends keeps the old snapshot until it does.

use std::num::NonZeroU16;

use super::ScreenSnapshot;

const SYNC_PREFIX: &[u8] = b"\x1b[?2026";

pub struct Screen {
    parser: vt100::Parser,
    /// Bytes of `SYNC_PREFIX` matched so far, kept across feeds.
    sync_matched: usize,
    /// The snapshot taken when the current synchronized frame began.
    frozen: Option<ScreenSnapshot>,
}

enum SyncMarker {
    Begin,
    End,
}

/// Sizes below one are raised to one; the terminal has at least one cell.
fn dimension(value: usize) -> NonZeroU16 {
    NonZeroU16::new(value.clamp(1, usize::from(u16::MAX)) as u16).unwrap_or(NonZeroU16::MIN)
}

impl Screen {
    pub fn new(num_rows: usize, num_cols: usize) -> Self {
        Screen {
            parser: vt100::Parser::new(dimension(num_rows), dimension(num_cols), 0),
            sync_matched: 0,
            frozen: None,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        let mut start = 0;
        for (index, &byte) in bytes.iter().enumerate() {
            let Some(marker) = self.scan(byte) else {
                continue;
            };
            self.parser.process(&bytes[start..=index]);
            start = index + 1;
            match marker {
                SyncMarker::Begin => {
                    if self.frozen.is_none() {
                        self.frozen = Some(self.live_snapshot());
                    }
                }
                SyncMarker::End => self.frozen = None,
            }
        }
        self.parser.process(&bytes[start..]);
    }

    /// Advances the match of `ESC [ ? 2026 h` or `l` by one byte.
    fn scan(&mut self, byte: u8) -> Option<SyncMarker> {
        if self.sync_matched == SYNC_PREFIX.len() {
            self.sync_matched = 0;
            match byte {
                b'h' => return Some(SyncMarker::Begin),
                b'l' => return Some(SyncMarker::End),
                _ => {}
            }
        }
        if byte == SYNC_PREFIX[self.sync_matched] {
            self.sync_matched += 1;
        } else {
            // ESC appears only at the start of the prefix.
            self.sync_matched = usize::from(byte == SYNC_PREFIX[0]);
        }
        None
    }

    pub fn resize(&mut self, num_rows: usize, num_cols: usize) {
        self.parser
            .screen_mut()
            .set_size(dimension(num_rows), dimension(num_cols));
    }

    /// The screen now, or inside a synchronized frame the screen when the frame began. The
    /// observer fills `last_event_no`, `replay` and `stable`.
    pub fn snapshot(&self) -> ScreenSnapshot {
        match &self.frozen {
            Some(frozen) => frozen.clone(),
            None => self.live_snapshot(),
        }
    }

    fn live_snapshot(&self) -> ScreenSnapshot {
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let (cursor_row, cursor_col) = screen.cursor_position();
        ScreenSnapshot {
            rows: screen.rows(0, cols.get()).collect(),
            cursor_row: usize::from(cursor_row),
            cursor_col: usize::from(cursor_col),
            alt_screen: screen.alternate_screen(),
            num_rows: usize::from(rows.get()),
            num_cols: usize::from(cols.get()),
            last_event_no: None,
            replay: false,
            stable: false,
        }
    }
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
