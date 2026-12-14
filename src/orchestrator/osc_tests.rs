use super::{MAX_OSC_BYTES, OscScanner};
use crate::orchestrator::OscSignal;

const BEL: &[u8] = b"\x07";
const ST: &[u8] = b"\x1b\\";

fn osc777(title: &str, body: &str, terminator: &[u8]) -> Vec<u8> {
    let mut bytes = format!("\x1b]777;notify;{title};{body}").into_bytes();
    bytes.extend_from_slice(terminator);
    bytes
}

const PERMISSION: &str = r#"{"v":1,"agent":"claude","event":"permission_request","session_id":"s-1","tool_name":"Bash","tool_input":{"command":"cargo test"},"summary":"Run tests","cwd":"C:/x"}"#;

fn permission_signal() -> OscSignal {
    OscSignal {
        v: Some(1),
        agent: Some("claude".to_owned()),
        event: "permission_request".to_owned(),
        session_id: Some("s-1".to_owned()),
        tool_name: Some("Bash".to_owned()),
        tool_input: Some(serde_json::json!({"command": "cargo test"})),
        summary: Some("Run tests".to_owned()),
    }
}

#[test]
fn a_bel_terminated_sequence_yields_one_signal_with_its_fields() {
    let mut scanner = OscScanner::default();
    let signals = scanner.feed(&osc777("warp://cli-agent", PERMISSION, BEL));
    assert_eq!(signals, [permission_signal()]);
}

#[test]
fn a_string_terminator_ends_the_sequence_too() {
    let mut scanner = OscScanner::default();
    let signals = scanner.feed(&osc777("warp://cli-agent", PERMISSION, ST));
    assert_eq!(signals, [permission_signal()]);
}

#[test]
fn a_sequence_split_across_two_events_yields_exactly_one_signal_at_every_split_point() {
    let bytes = osc777("warp://cli-agent", PERMISSION, ST);
    for split in 0..=bytes.len() {
        let mut scanner = OscScanner::default();
        let mut signals = scanner.feed(&bytes[..split]);
        signals.extend(scanner.feed(&bytes[split..]));
        assert_eq!(signals, [permission_signal()], "split at {split}");
    }
}

#[test]
fn a_body_containing_semicolons_is_kept_whole() {
    let body = r#"{"event":"stop","summary":"a;b;;c","tool_input":{"cmd":"x; y"}}"#;
    let mut scanner = OscScanner::default();
    let signals = scanner.feed(&osc777("warp://cli-agent", body, BEL));
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].summary.as_deref(), Some("a;b;;c"));
    assert_eq!(
        signals[0].tool_input,
        Some(serde_json::json!({"cmd": "x; y"}))
    );
}

#[test]
fn another_title_or_an_invalid_body_yields_no_signal() {
    let mut scanner = OscScanner::default();
    for bytes in [
        osc777("Build finished", PERMISSION, BEL),
        osc777("warp://cli-agent-x", PERMISSION, BEL),
        osc777("warp://cli-agent", "not json", BEL),
        osc777("warp://cli-agent", r#"{"agent":"claude"}"#, BEL),
        osc777("warp://cli-agent", "", BEL),
        b"\x1b]777;notify;warp://cli-agent\x07".to_vec(),
        format!("\x1b]9;warp://cli-agent;{PERMISSION}\x07").into_bytes(),
        format!("\x1b]0;{PERMISSION}\x07").into_bytes(),
    ] {
        assert!(scanner.feed(&bytes).is_empty(), "{bytes:?}");
    }
    assert_eq!(
        scanner.feed(&osc777("warp://cli-agent", PERMISSION, BEL)),
        [permission_signal()]
    );
}

#[test]
fn an_oversized_sequence_is_discarded_and_scanning_resumes() {
    let mut oversized = b"\x1b]777;notify;warp://cli-agent;".to_vec();
    oversized.resize(MAX_OSC_BYTES + 10, b'a');
    let mut scanner = OscScanner::default();
    assert!(scanner.feed(&oversized).is_empty());
    let mut rest = BEL.to_vec();
    rest.extend(osc777("warp://cli-agent", PERMISSION, BEL));
    assert_eq!(scanner.feed(&rest), [permission_signal()]);
}

#[test]
fn a_sequence_at_the_cap_is_still_accepted() {
    let prefix = "777;notify;warp://cli-agent;";
    let summary_len = MAX_OSC_BYTES - prefix.len() - r#"{"event":"stop","summary":""}"#.len();
    let body = format!(
        r#"{{"event":"stop","summary":"{}"}}"#,
        "s".repeat(summary_len)
    );
    let mut scanner = OscScanner::default();
    let signals = scanner.feed(&osc777("warp://cli-agent", &body, BEL));
    assert_eq!(signals.len(), 1);
    assert_eq!(
        signals[0].summary.as_ref().map(String::len),
        Some(summary_len)
    );
}

#[test]
fn surrounding_output_and_other_escapes_do_not_interfere() {
    let mut bytes = b"hello \x1b[31mred\x1b[0m\r\n\x1b]0;title\x07".to_vec();
    bytes.extend(osc777("warp://cli-agent", PERMISSION, BEL));
    bytes.extend_from_slice(b"\x1b\x1b]");
    bytes.extend(osc777("warp://cli-agent", r#"{"event":"stop"}"#, ST));
    bytes.extend_from_slice(b"tail");
    let mut scanner = OscScanner::default();
    let signals = scanner.feed(&bytes);
    assert_eq!(signals.len(), 2);
    assert_eq!(signals[0], permission_signal());
    assert_eq!(signals[1].event, "stop");
}

#[test]
fn an_escape_inside_a_sequence_aborts_it_and_can_start_the_next() {
    let mut bytes = b"\x1b]777;notify;warp://cli-agent;{\"event\":".to_vec();
    bytes.extend(osc777("warp://cli-agent", PERMISSION, BEL));
    let mut scanner = OscScanner::default();
    assert_eq!(scanner.feed(&bytes), [permission_signal()]);
}
