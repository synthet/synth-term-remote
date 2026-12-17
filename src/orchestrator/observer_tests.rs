use std::path::Path;
use std::time::Duration;

use session_sharing_protocol::common::{
    OrderedTerminalEvent, OrderedTerminalEventType, WindowSize,
};
use session_sharing_protocol::viewer::DownstreamMessage;

use super::{MAX_FRAME_BYTES, Observer, ObserverOutput};
use crate::hub::RunState;
use crate::orchestrator::{Eligibility, IneligibleReason};

const PERMISSION: &str =
    r#"{"v":1,"agent":"claude","event":"permission_request","tool_name":"Bash"}"#;

fn fixture_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude_code")
}

/// A \`JoinedSuccessfully\` built from the idle capture's, with the given scrollback and boundary.
fn joined(
    blocks: &[serde_json::Value],
    alt_screen: bool,
    latest: Option<usize>,
) -> DownstreamMessage {
    let first = std::fs::read_to_string(fixture_dir().join("idle.jsonl")).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(first.lines().next().unwrap()).unwrap();
    let body = &mut value["JoinedSuccessfully"];
    body["scrollback"]["blocks"] = blocks
        .iter()
        .map(|b| serde_json::json!({ "raw": serde_json::to_vec(b).unwrap() }))
        .collect();
    body["scrollback"]["is_alt_screen_active"] = alt_screen.into();
    body["latest_event_no"] = serde_json::to_value(latest).unwrap();
    body["window_size"] = serde_json::json!({ "num_rows": 10, "num_cols": 40 });
    DownstreamMessage::from_json(&value.to_string()).unwrap()
}

/// A shell prompt that has not run yet: \`RunState::Idle\`.
fn idle_block() -> serde_json::Value {
    serde_json::json!({ "did_execute": false, "completed_ts": null })
}

/// A command started before the share: \`RunState::Running\`.
fn running_block(command: &str, output: &str) -> serde_json::Value {
    serde_json::json!({
        "stylized_command": command.as_bytes(),
        "stylized_output": output.as_bytes(),
        "did_execute": true,
        "start_ts": "2026-12-17T13:35:31-06:00",
        "completed_ts": null,
    })
}

fn event(event_no: usize, event_type: OrderedTerminalEventType) -> DownstreamMessage {
    DownstreamMessage::OrderedTerminalEvent(OrderedTerminalEvent {
        event_no,
        event_type,
    })
}

fn pty(event_no: usize, text: &[u8]) -> DownstreamMessage {
    event(
        event_no,
        OrderedTerminalEventType::PtyBytesRead {
            bytes: lz4_flex::block::compress_prepend_size(text),
        },
    )
}

fn raw_frame(event_no: usize, bytes: Vec<u8>) -> DownstreamMessage {
    event(event_no, OrderedTerminalEventType::PtyBytesRead { bytes })
}

fn osc777(body: &str) -> Vec<u8> {
    format!("\x1b]777;notify;warp://cli-agent;{body}\x07").into_bytes()
}

fn snapshots(outputs: &[ObserverOutput]) -> Vec<&ObserverOutput> {
    outputs
        .iter()
        .filter(|o| matches!(o, ObserverOutput::Snapshot { .. }))
        .collect()
}

fn last_rows(outputs: &[ObserverOutput]) -> Vec<String> {
    match snapshots(outputs).last() {
        Some(ObserverOutput::Snapshot { snapshot, .. }) => snapshot.rows.clone(),
        _ => panic!("no snapshot in {outputs:?}"),
    }
}

fn replay_flags(outputs: &[ObserverOutput]) -> Vec<bool> {
    outputs
        .iter()
        .map(|o| match o {
            ObserverOutput::Snapshot { snapshot, .. } => snapshot.replay,
            ObserverOutput::Osc { replay, .. } => *replay,
            other => panic!("unexpected {other:?}"),
        })
        .collect()
}

/// Joined at an idle prompt with no stored events, then one live event, so the session is eligible.
fn live_observer() -> Observer {
    let mut observer = Observer::new();
    observer.handle(joined(&[idle_block()], false, None));
    observer.handle(pty(0, b"live"));
    assert_eq!(observer.eligibility(), Eligibility::Eligible);
    observer
}

#[test]
fn nothing_is_eligible_before_the_join() {
    let mut observer = Observer::new();
    assert_eq!(
        observer.eligibility(),
        Eligibility::Ineligible(IneligibleReason::NoInitialState)
    );
    assert!(observer.handle(pty(0, b"early")).is_empty());
}

// AC-48 (ORC-05/AC-6)
#[test]
fn a_frame_declaring_more_than_the_cap_is_not_decoded_and_makes_the_session_ineligible() {
    let mut observer = live_observer();
    let oversized = lz4_flex::block::compress_prepend_size(&vec![b'a'; MAX_FRAME_BYTES + 1]);
    let outputs = observer.handle(raw_frame(1, oversized));
    assert!(
        last_rows(&outputs).iter().all(|row| !row.contains("aaaa")),
        "the frame was decoded"
    );
    assert_eq!(
        observer.eligibility(),
        Eligibility::Ineligible(IneligibleReason::DecodeFailure)
    );
    // It stays ineligible while later frames decode fine.
    observer.handle(pty(2, b" more"));
    assert_eq!(
        observer.eligibility(),
        Eligibility::Ineligible(IneligibleReason::DecodeFailure)
    );
}

// AC-49 (ORC-05/AC-7)
#[test]
fn a_frame_that_fails_to_decode_makes_the_session_ineligible_without_panicking() {
    for (n, bytes) in [vec![], vec![5, 0], vec![200, 0, 0, 0, 0xff, 0xff, 0xff]]
        .into_iter()
        .enumerate()
    {
        let mut observer = live_observer();
        observer.handle(raw_frame(1, bytes));
        assert_eq!(
            observer.eligibility(),
            Eligibility::Ineligible(IneligibleReason::DecodeFailure),
            "case {n}"
        );
    }
}

// AC-50 (ORC-05/AC-12)
#[test]
fn events_up_to_the_join_boundary_are_replay_and_later_ones_are_live() {
    let mut observer = Observer::new();
    let joined_out = observer.handle(joined(&[idle_block()], false, Some(1)));
    assert_eq!(
        replay_flags(&joined_out),
        [true],
        "the seeded screen is old output"
    );

    let mut replayed = observer.handle(pty(0, b"old"));
    replayed.extend(observer.handle(pty(1, &osc777(PERMISSION))));
    assert_eq!(replay_flags(&replayed), [true, true, true]);
    assert!(
        replayed
            .iter()
            .any(|o| matches!(o, ObserverOutput::Osc { .. }))
    );
    assert_eq!(
        observer.eligibility(),
        Eligibility::Ineligible(IneligibleReason::Replay)
    );

    let live = observer.handle(pty(2, &osc777(PERMISSION)));
    assert_eq!(replay_flags(&live), [false, false]);
    assert_eq!(observer.eligibility(), Eligibility::Eligible);
}

// AC-51 (ORC-05/AC-13)
#[test]
fn a_skipped_event_number_requests_a_resync_after_the_last_contiguous_one() {
    let mut observer = live_observer();
    observer.handle(pty(1, b"a"));
    let outputs = observer.handle(pty(3, b"c"));
    assert_eq!(
        outputs,
        [ObserverOutput::ResyncRequested { after: Some(1) }]
    );
}

#[test]
fn a_repeated_event_number_is_ignored() {
    let mut observer = live_observer();
    observer.handle(pty(1, b"a"));
    assert!(observer.handle(pty(1, b"a")).is_empty());
    assert_eq!(observer.eligibility(), Eligibility::Eligible);
}

// AC-52 (ORC-05/AC-14)
#[test]
fn a_session_is_ineligible_while_a_resync_is_outstanding_and_eligible_once_it_fills_the_gap() {
    let mut observer = live_observer();
    observer.handle(pty(1, b"a"));
    observer.handle(pty(3, b"c"));
    let gap = Eligibility::Ineligible(IneligibleReason::EventGap);
    assert_eq!(observer.eligibility(), gap);
    // A live event queued before the resync replay is dropped; the replay brings it again.
    assert!(observer.handle(pty(4, b"d")).is_empty());
    assert_eq!(observer.eligibility(), gap);

    observer.handle(pty(2, b"b"));
    observer.handle(pty(3, b"c"));
    let outputs = observer.handle(pty(4, b"d"));
    assert_eq!(observer.eligibility(), Eligibility::Eligible);
    assert!(last_rows(&outputs)[0].starts_with("liveabcd"));
}

#[test]
fn a_resync_that_replays_the_same_gap_leaves_the_session_ineligible_for_good() {
    let mut observer = live_observer();
    observer.handle(pty(1, b"a"));
    observer.handle(pty(3, b"c"));
    // The hub has no event 2 either, so its replay starts at 3 again.
    let outputs = observer.handle(pty(3, b"c"));
    assert!(
        !outputs
            .iter()
            .any(|o| matches!(o, ObserverOutput::ResyncRequested { .. })),
        "no second resync"
    );
    let gap = Eligibility::Ineligible(IneligibleReason::EventGap);
    assert_eq!(observer.eligibility(), gap);
    // Output still reaches the screen, but the session stays ineligible, even after another gap.
    let outputs = observer.handle(pty(4, b"d"));
    assert!(last_rows(&outputs)[0].ends_with("cd"));
    assert!(
        !observer
            .handle(pty(9, b"z"))
            .iter()
            .any(|o| matches!(o, ObserverOutput::ResyncRequested { .. }))
    );
    assert_eq!(observer.eligibility(), gap);
}

// AC-53 (ORC-05/AC-15)
#[test]
fn an_unknown_run_state_is_ineligible_until_a_command_event_sets_it() {
    let mut observer = Observer::new();
    observer.handle(joined(&[], false, None));
    observer.handle(pty(0, b"x"));
    assert_eq!(
        observer.eligibility(),
        Eligibility::Ineligible(IneligibleReason::UnknownRunState)
    );
    let outputs = observer.handle(event(
        1,
        OrderedTerminalEventType::CommandExecutionStarted {
            participant_id: Default::default(),
            ai_metadata: None,
        },
    ));
    match snapshots(&outputs).last() {
        Some(ObserverOutput::Snapshot { run_state, .. }) => {
            assert_eq!(*run_state, RunState::Running)
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(observer.eligibility(), Eligibility::Eligible);
    observer.handle(event(
        2,
        OrderedTerminalEventType::CommandExecutionFinished {
            next_block_id: "b1".to_owned().into(),
        },
    ));
    match snapshots(&observer.handle(pty(3, b"y"))).last() {
        Some(ObserverOutput::Snapshot { run_state, .. }) => assert_eq!(*run_state, RunState::Idle),
        other => panic!("{other:?}"),
    }
}

// AC-54 (ORC-05/AC-16)
#[test]
fn the_join_seeds_the_screen_from_scrollback_like_the_web_viewer() {
    let mut observer = Observer::new();
    let outputs = observer.handle(joined(
        &[running_block("echo hi", "hi\nthere")],
        false,
        None,
    ));
    let rows = last_rows(&outputs);
    assert_eq!(rows[0], "\u{276f} echo hi");
    assert_eq!(rows[1], "hi");
    assert_eq!(rows[2], "there");
    match snapshots(&outputs).last() {
        Some(ObserverOutput::Snapshot { run_state, .. }) => {
            assert_eq!(*run_state, RunState::Running)
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_active_alt_screen_at_share_time_is_entered_after_the_scrollback() {
    let mut observer = Observer::new();
    let outputs = observer.handle(joined(&[running_block("vim", "")], true, None));
    match snapshots(&outputs).last() {
        Some(ObserverOutput::Snapshot { snapshot, .. }) => assert!(snapshot.alt_screen),
        other => panic!("{other:?}"),
    }
}

// AC-55 (ORC-05/AC-17)
#[test]
fn quiet_after_live_bytes_emits_one_stable_snapshot() {
    let mut observer = live_observer();
    let outputs = observer.quiet();
    match outputs.as_slice() {
        [ObserverOutput::Snapshot { snapshot, .. }] => {
            assert!(snapshot.stable);
            assert!(!snapshot.replay);
            assert!(snapshot.rows[0].starts_with("live"));
        }
        other => panic!("{other:?}"),
    }
    assert!(observer.quiet().is_empty(), "only one per quiet period");
    observer.handle(pty(1, b"!"));
    assert_eq!(observer.quiet().len(), 1);
}

#[test]
fn replayed_output_alone_never_becomes_stable() {
    let mut observer = Observer::new();
    observer.handle(joined(&[idle_block()], false, Some(0)));
    observer.handle(pty(0, b"old"));
    assert!(observer.quiet().is_empty());
}

#[test]
fn only_quiet_snapshots_are_stable() {
    let mut observer = Observer::new();
    let mut outputs = observer.handle(joined(&[idle_block()], false, None));
    outputs.extend(observer.handle(pty(0, b"x")));
    for output in snapshots(&outputs) {
        let ObserverOutput::Snapshot { snapshot, .. } = output else {
            unreachable!()
        };
        assert!(!snapshot.stable);
    }
}

// AC-56 (ORC-05/AC-18)
#[test]
fn session_end_closes_the_observer_and_nothing_follows() {
    let mut observer = live_observer();
    let ended =
        DownstreamMessage::from_json(r#"{"SessionEnded":{"reason":"EndedBySharer"}}"#).unwrap();
    assert_eq!(observer.handle(ended), [ObserverOutput::Closed]);
    assert!(observer.handle(pty(1, b"late")).is_empty());
    assert!(observer.quiet().is_empty());
}

#[test]
fn a_resize_event_resizes_the_screen() {
    let mut observer = live_observer();
    let outputs = observer.handle(event(
        1,
        OrderedTerminalEventType::Resize {
            window_size: WindowSize {
                num_rows: 39,
                num_cols: 136,
            },
        },
    ));
    match snapshots(&outputs).last() {
        Some(ObserverOutput::Snapshot { snapshot, .. }) => {
            assert_eq!((snapshot.num_rows, snapshot.num_cols), (39, 136));
            assert_eq!(snapshot.last_event_no, Some(1));
        }
        other => panic!("{other:?}"),
    }
}

// AC-57 (ORC-05/AC-19)
#[test]
fn an_observer_attached_to_a_real_hub_marks_stored_events_replay_and_the_next_one_live() {
    use crate::hub::{Hub, HubConfig, SharerLabels};
    use session_sharing_protocol::common::{
        ActivePrompt, BlockId, FeatureSupport, InputReplicaId, Selection, UserID,
    };
    use session_sharing_protocol::sharer;
    use tokio::sync::mpsc;

    let hub = Hub::new(HubConfig::default());
    let (sharer_tx, _sharer_rx) = mpsc::unbounded_channel();
    let first = std::fs::read_to_string(fixture_dir().join("permission-attach.jsonl")).unwrap();
    let DownstreamMessage::JoinedSuccessfully {
        scrollback,
        window_size,
        ..
    } = DownstreamMessage::from_json(first.lines().next().unwrap()).unwrap()
    else {
        panic!("capture starts with JoinedSuccessfully");
    };
    let init = sharer::InitPayload {
        scrollback: *scrollback,
        active_prompt: ActivePrompt::PS1,
        window_size,
        user_id: UserID::default(),
        selection: Selection::None,
        init_block_id: BlockId::from("b0".to_owned()),
        input_replica_id: InputReplicaId::from("r0".to_owned()),
        telemetry_context: None,
        lifetime: sharer::Lifetime::Ephemeral,
        universal_developer_input_context: None,
        source_type: sharer::SessionSourceType::User,
        source_task_id: None,
        feature_support: FeatureSupport::default(),
        share_with_team_uid: None,
    };
    let (session_id, sharer_conn) = hub
        .create_session(init, SharerLabels { host: None }, sharer_tx)
        .unwrap();
    let send = |n: usize, text: &[u8]| {
        hub.handle_sharer_message(
            session_id,
            sharer_conn,
            sharer::UpstreamMessage::OrderedTerminalEvent(OrderedTerminalEvent {
                event_no: n,
                event_type: OrderedTerminalEventType::PtyBytesRead {
                    bytes: lz4_flex::block::compress_prepend_size(text),
                },
            }),
        )
    };
    send(0, b"stored zero ");
    send(1, b"stored one");

    let (tx, mut rx) = mpsc::unbounded_channel();
    hub.attach_observer(session_id, tx).unwrap();
    let mut observer = Observer::new();
    let mut replayed = Vec::new();
    while let Ok(message) = rx.try_recv() {
        replayed.extend(observer.handle(message));
    }
    assert!(!snapshots(&replayed).is_empty());
    assert!(replay_flags(&replayed).iter().all(|replay| *replay));
    assert_eq!(
        observer.eligibility(),
        Eligibility::Ineligible(IneligibleReason::Replay)
    );

    send(2, b" live two");
    let mut live = Vec::new();
    while let Ok(message) = rx.try_recv() {
        live.extend(observer.handle(message));
    }
    assert_eq!(replay_flags(&live), [false]);
    assert_eq!(observer.eligibility(), Eligibility::Eligible);
}

#[test]
fn a_real_capture_replays_without_gaps_and_signals_the_menu_live() {
    let text = std::fs::read_to_string(fixture_dir().join("question-share-first.jsonl")).unwrap();
    let mut observer = Observer::new();
    let mut outputs = Vec::new();
    for line in text.lines() {
        outputs.extend(observer.handle(DownstreamMessage::from_json(line).unwrap()));
    }
    assert!(
        !outputs
            .iter()
            .any(|o| matches!(o, ObserverOutput::ResyncRequested { .. }))
    );
    assert!(outputs.iter().any(|o| matches!(
        o,
        ObserverOutput::Osc { signal, replay: false } if signal.event == "permission_request"
    )));
    assert_eq!(outputs.last(), Some(&ObserverOutput::Closed));
}

#[tokio::test]
async fn the_loop_forwards_outputs_emits_a_stable_snapshot_when_quiet_and_stops_at_the_end() {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(Observer::new().run(rx, Duration::from_millis(50), out_tx));
    tx.send(joined(&[idle_block()], false, None)).unwrap();
    tx.send(pty(0, b"menu")).unwrap();
    let mut stable = None;
    while let Some(output) = tokio::time::timeout(Duration::from_secs(5), out_rx.recv())
        .await
        .expect("output arrives")
    {
        if let ObserverOutput::Snapshot { snapshot, .. } = &output
            && snapshot.stable
        {
            stable = Some(snapshot.clone());
            break;
        }
    }
    assert!(stable.unwrap().rows[0].starts_with("menu"));
    tx.send(
        DownstreamMessage::from_json(r#"{"SessionEnded":{"reason":"EndedBySharer"}}"#).unwrap(),
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the loop ends after SessionEnded")
        .unwrap();
}
