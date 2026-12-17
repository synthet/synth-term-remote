use std::path::Path;

use session_sharing_protocol::common::OrderedTerminalEventType;
use session_sharing_protocol::viewer::DownstreamMessage;

use super::Screen;

const BEGIN: &[u8] = b"\x1b[?2026h";
const END: &[u8] = b"\x1b[?2026l";

fn text(screen: &Screen) -> String {
    screen.snapshot().rows.join("\n")
}

#[test]
fn feed_draws_text_and_moves_the_cursor() {
    let mut screen = Screen::new(5, 20);
    screen.feed(b"hello\r\nworld");
    let snap = screen.snapshot();
    assert_eq!(snap.rows.len(), 5);
    assert_eq!(snap.rows[0], "hello");
    assert_eq!(snap.rows[1], "world");
    assert_eq!((snap.cursor_row, snap.cursor_col), (1, 5));
    assert_eq!((snap.num_rows, snap.num_cols), (5, 20));
    assert!(!snap.alt_screen);
}

#[test]
fn snapshot_inside_a_synchronized_frame_is_the_one_before_it() {
    let mut screen = Screen::new(5, 20);
    screen.feed(b"before");
    let before = screen.snapshot();

    screen.feed(BEGIN);
    screen.feed(b"\r\x1b[2Kduring");
    assert_eq!(
        screen.snapshot(),
        before,
        "a frame in progress is not shown"
    );

    screen.feed(b" more");
    assert_eq!(screen.snapshot(), before);

    screen.feed(END);
    assert_eq!(screen.snapshot().rows[0], "during more");
}

#[test]
fn a_frame_in_one_feed_with_text_on_both_sides() {
    let mut screen = Screen::new(5, 20);
    let mut bytes = b"one".to_vec();
    bytes.extend_from_slice(BEGIN);
    bytes.extend_from_slice(b" two");
    screen.feed(&bytes);
    assert_eq!(
        screen.snapshot().rows[0],
        "one",
        "text before the frame shows"
    );

    let mut bytes = b" three".to_vec();
    bytes.extend_from_slice(END);
    bytes.extend_from_slice(b" four");
    screen.feed(&bytes);
    assert_eq!(screen.snapshot().rows[0], "one two three four");
}

#[test]
fn a_frame_marker_split_across_feeds_still_freezes_the_snapshot() {
    let mut screen = Screen::new(5, 20);
    screen.feed(b"before");
    let before = screen.snapshot();
    let (head, tail) = BEGIN.split_at(4);
    screen.feed(head);
    screen.feed(tail);
    screen.feed(b"\r\x1b[2Kduring");
    assert_eq!(screen.snapshot(), before);

    let (head, tail) = END.split_at(6);
    screen.feed(head);
    screen.feed(tail);
    assert_eq!(screen.snapshot().rows[0], "during");
}

#[test]
fn other_private_modes_do_not_start_a_frame() {
    let mut screen = Screen::new(5, 20);
    screen.feed(b"\x1b[?2025h\x1b[?20266hvisible");
    assert!(text(&screen).contains("visible"));
}

#[test]
fn resize_adopts_the_new_rows_and_columns() {
    let mut screen = Screen::new(40, 94);
    screen.feed(b"kept");
    screen.resize(39, 136);
    let snap = screen.snapshot();
    assert_eq!((snap.num_rows, snap.num_cols), (39, 136));
    assert_eq!(snap.rows.len(), 39);
    assert_eq!(snap.rows[0], "kept");
}

#[test]
fn a_zero_size_is_raised_to_one() {
    let mut screen = Screen::new(0, 0);
    screen.resize(0, 0);
    let snap = screen.snapshot();
    assert_eq!((snap.num_rows, snap.num_cols), (1, 1));
}

#[test]
fn alternate_screen_is_reported_and_restored() {
    let mut screen = Screen::new(5, 20);
    screen.feed(b"main");
    screen.feed(b"\x1b[?1049h\x1b[Hfull screen");
    let snap = screen.snapshot();
    assert!(snap.alt_screen);
    assert_eq!(snap.rows[0], "full screen");
    screen.feed(b"\x1b[?1049l");
    let snap = screen.snapshot();
    assert!(!snap.alt_screen);
    assert_eq!(snap.rows[0], "main");
}

/// Replays a capture and returns the snapshot after each terminal event. The join scrollback is
/// written first, as `web/app.js` `writeScrollbackBlock` does.
fn replay(capture: &Path) -> Vec<super::ScreenSnapshot> {
    let text = std::fs::read_to_string(capture).unwrap();
    let mut screen = None;
    let mut snapshots = Vec::new();
    for line in text.lines() {
        match DownstreamMessage::from_json(line).unwrap() {
            DownstreamMessage::JoinedSuccessfully {
                scrollback,
                window_size,
                ..
            } => {
                let mut fresh = Screen::new(window_size.num_rows, window_size.num_cols);
                for block in scrollback.blocks {
                    let block: serde_json::Value = serde_json::from_slice(&block.raw).unwrap();
                    for key in ["stylized_command", "stylized_output"] {
                        let bytes: Vec<u8> = serde_json::from_value(block[key].clone()).unwrap();
                        if !bytes.is_empty() {
                            let text = String::from_utf8_lossy(&bytes).replace('\n', "\r\n");
                            fresh.feed(text.as_bytes());
                            fresh.feed(b"\r\n");
                        }
                    }
                }
                screen = Some(fresh);
            }
            DownstreamMessage::OrderedTerminalEvent(event) => {
                let screen = screen.as_mut().expect("joined first");
                match event.event_type {
                    OrderedTerminalEventType::PtyBytesRead { bytes } => {
                        screen.feed(&lz4_flex::block::decompress_size_prepended(&bytes).unwrap());
                    }
                    OrderedTerminalEventType::Resize { window_size } => {
                        screen.resize(window_size.num_rows, window_size.num_cols);
                    }
                    _ => {}
                }
                snapshots.push(screen.snapshot());
            }
            _ => {}
        }
    }
    snapshots
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Every `"<n>. <label>"` of the sidecar's options, in order. Whitespace is ignored, so a label
/// wrapped over two rows still counts.
fn shows_menu(snapshot: &super::ScreenSnapshot, labels: &[String]) -> bool {
    let screen = squash(&snapshot.rows.join("\n"));
    let mut from = 0;
    for (index, label) in labels.iter().enumerate() {
        let wanted = squash(&format!("{}. {label}", index + 1));
        match screen[from..].find(&wanted) {
            Some(at) => from += at + wanted.len(),
            None => return false,
        }
    }
    true
}

/// ORC-05/AC-2. The captures go on past the answer, so the menu is gone from the last snapshot:
/// the check is that the menu, as the sidecar lists it, shows on the screen while it was open.
#[test]
fn every_menu_capture_shows_its_sidecar_options_on_the_screen() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude_code");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "jsonl") {
            continue;
        }
        let meta: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(path.with_extension("meta.json")).unwrap(),
        )
        .unwrap();
        let Some(options) = meta.get("options").and_then(|o| o.as_array()) else {
            continue;
        };
        let labels: Vec<String> = options
            .iter()
            .map(|o| o["label"].as_str().unwrap().to_owned())
            .collect();
        let snapshots = replay(&path);
        let shown = snapshots.iter().filter(|s| shows_menu(s, &labels)).count();
        assert!(shown > 0, "{}: the menu never showed", path.display());
        assert!(
            !shows_menu(snapshots.last().unwrap(), &labels),
            "{}: the menu is still open at the end, after the answer",
            path.display()
        );
        checked += 1;
    }
    assert_eq!(checked, 4, "four menu captures have options");
}
