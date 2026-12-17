//! Runs the `record_session` example against the real router and against a bare websocket peer:
//! it records every downstream message as one JSON line, sends nothing but `Initialize` (and
//! `Ping`), and never writes the token anywhere.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use remote_control_server::{AppState, Hub, HubConfig, router};
use session_sharing_protocol::common::{
    ActivePrompt, BlockId, FeatureSupport, InputReplicaId, OrderedTerminalEvent,
    OrderedTerminalEventType, Scrollback, ScrollbackBlock, Selection, UserID, WindowSize,
};
use session_sharing_protocol::{sharer, viewer};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const TOKEN: &str = "recorder-test-token-4f9c2a";

/// Messages the server sends the sharer only because a viewer asked for them. The recorder must
/// cause none of them.
const FORBIDDEN_AT_SHARER: &[&str] = &[
    "ViewerTerminalSizeReported",
    "WriteToPtyRequested",
    "CommandExecutionRequested",
    "AgentPromptRequested",
    "ControlActionRequested",
    "RoleRequested",
    "InputUpdated",
    "ParticipantPresenceUpdated",
];

/// The example binary. `cargo test` and `cargo nextest run` build examples next to `deps`.
fn recorder_exe() -> PathBuf {
    let test_exe = std::env::current_exe().unwrap();
    let profile = test_exe.parent().unwrap().parent().unwrap();
    let exe = profile
        .join("examples")
        .join(format!("record_session{}", std::env::consts::EXE_SUFFIX));
    assert!(exe.exists(), "build the example first: {}", exe.display());
    exe
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "record_session_e2e-{name}-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn start_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = AppState {
        hub: Arc::new(Hub::new(HubConfig::default())),
        token: TOKEN.into(),
        max_message_bytes: 16 * 1024 * 1024,
    };
    tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
    format!("127.0.0.1:{}", addr.port())
}

/// A share taken while `sleep 100` runs, like `fake_sharer --running`.
fn running_init() -> sharer::InitPayload {
    let block = serde_json::json!({
        "stylized_command": b"sleep 100".to_vec(),
        "stylized_output": [],
        "did_execute": true,
        "start_ts": "2026-11-05T21:00:00-06:00",
        "completed_ts": null,
    });
    sharer::InitPayload {
        scrollback: Scrollback {
            blocks: vec![ScrollbackBlock {
                raw: serde_json::to_vec(&block).unwrap(),
            }],
            is_alt_screen_active: false,
        },
        active_prompt: ActivePrompt::PS1,
        window_size: WindowSize {
            num_rows: 24,
            num_cols: 80,
        },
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
    }
}

fn pty_event(event_no: usize, text: &str) -> Message {
    let event = sharer::UpstreamMessage::OrderedTerminalEvent(OrderedTerminalEvent {
        event_no,
        event_type: OrderedTerminalEventType::PtyBytesRead {
            bytes: lz4_flex::block::compress_prepend_size(text.as_bytes()),
        },
    });
    Message::Text(event.to_json().unwrap().into())
}

/// The variant name of an externally tagged protocol message, e.g. `JoinedSuccessfully`.
fn variant(json: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(json).unwrap() {
        serde_json::Value::Object(map) => map.keys().next().unwrap().clone(),
        serde_json::Value::String(name) => name,
        other => panic!("unexpected message shape {other}"),
    }
}

async fn wait_for_lines(path: &Path, count: usize) {
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.lines().count() >= count
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{} never reached {count} lines", path.display());
}

#[tokio::test]
async fn records_every_downstream_message_and_never_writes_the_token() {
    let host = start_server().await;
    let mut request = format!("ws://{host}/sessions/create?version=v0.test")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
    let (sharer_ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let (mut sharer_tx, mut sharer_rx) = sharer_ws.split();
    let init = sharer::UpstreamMessage::Initialize(running_init())
        .to_json()
        .unwrap();
    sharer_tx.send(Message::Text(init.into())).await.unwrap();

    // Everything the server forwards to the sharer, kept to check what the recorder caused.
    let (first_tx, first_rx) = tokio::sync::oneshot::channel::<String>();
    let sharer_log = tokio::spawn(async move {
        let mut first_tx = Some(first_tx);
        let mut seen = Vec::new();
        while let Some(Ok(frame)) = sharer_rx.next().await {
            if let Message::Text(text) = frame {
                if let Some(tx) = first_tx.take() {
                    let _ = tx.send(text.to_string());
                }
                seen.push(variant(&text));
            }
        }
        seen
    });
    let sharer::DownstreamMessage::SessionInitialized { session_id, .. } =
        sharer::DownstreamMessage::from_json(&first_rx.await.unwrap()).unwrap()
    else {
        panic!("expected SessionInitialized");
    };
    sharer_tx
        .send(pty_event(0, "before join\r\n"))
        .await
        .unwrap();

    let dir = scratch_dir("server");
    let out = dir.join("capture.jsonl");
    let child = tokio::process::Command::new(recorder_exe())
        .arg(&host)
        .arg(session_id.to_string())
        .arg(&out)
        .args(["--meta", "capture_mode=test", "--meta", "menu_kind=none"])
        .args([
            "--option",
            "once:Yes",
            "--option",
            "persistent:Yes, always: here",
        ])
        .args(["--option", "reject:No"])
        .env("SYNTH_RC_TOKEN", TOKEN)
        .env("RUST_LOG", "trace")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    // Joined, then the replayed event, then a live one.
    wait_for_lines(&out, 2).await;
    sharer_tx
        .send(pty_event(1, "after join\r\n"))
        .await
        .unwrap();
    wait_for_lines(&out, 3).await;
    let end = sharer::UpstreamMessage::EndSession {
        reason: sharer::SessionEndedReason::EndedBySharer,
    };
    sharer_tx
        .send(Message::Text(end.to_json().unwrap().into()))
        .await
        .unwrap();

    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("recorder exits when the session ends")
        .unwrap();
    assert!(output.status.success(), "recorder failed: {output:?}");
    drop(sharer_tx);
    let sharer_seen = tokio::time::timeout(Duration::from_secs(5), sharer_log)
        .await
        .expect("sharer socket closes after EndSession")
        .unwrap();

    let text = std::fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let kinds: Vec<String> = lines.iter().map(|line| variant(line)).collect();
    assert_eq!(kinds[0], "JoinedSuccessfully", "first line: {}", lines[0]);
    for line in &lines {
        viewer::DownstreamMessage::from_json(line).expect("each line is a downstream message");
    }
    let events = kinds.iter().filter(|kind| *kind == "OrderedTerminalEvent");
    assert_eq!(events.count(), 2, "{kinds:?}");
    assert_eq!(kinds.last().unwrap(), "SessionEnded", "{kinds:?}");

    for kind in &sharer_seen {
        assert!(
            !FORBIDDEN_AT_SHARER.contains(&kind.as_str()),
            "the recorder caused {kind} at the sharer: {sharer_seen:?}"
        );
    }

    let meta_text = std::fs::read_to_string(dir.join("capture.meta.json")).expect("sidecar");
    let meta: serde_json::Value = serde_json::from_str(&meta_text).unwrap();
    assert_eq!(meta["session_id"], session_id.to_string());
    assert_eq!(meta["capture_mode"], "test");
    assert_eq!(meta["menu_kind"], "none");
    assert_eq!(meta["messages"], lines.len());
    assert_eq!(meta["end"], "session_ended");
    assert!(meta["claude_code_version"].is_null());
    // In the order given; the label is everything after the first colon.
    assert_eq!(
        meta["options"],
        serde_json::json!([
            { "label": "Yes", "scope": "once" },
            { "label": "Yes, always: here", "scope": "persistent" },
            { "label": "No", "scope": "reject" },
        ])
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for (name, content) in [
        ("output", text.as_str()),
        ("sidecar", meta_text.as_str()),
        ("stdout", stdout.as_ref()),
        ("stderr", stderr.as_ref()),
    ] {
        assert!(!content.contains(TOKEN), "token leaked into {name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sends_only_initialize_upstream_with_the_token_as_a_bearer_header() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    let session_id = uuid::Uuid::new_v4().to_string();

    // A bare peer sees the whole upstream side, which the server would otherwise interpret.
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut seen_request = None;
        let mut ws = tokio_tungstenite::accept_hdr_async(
            stream,
            |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
                let auth = request
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                seen_request = Some((request.uri().to_string(), auth));
                Ok(response)
            },
        )
        .await
        .unwrap();
        let mut frames = Vec::new();
        // Long enough for anything sent right after Initialize, such as a resize, to arrive.
        let deadline = tokio::time::sleep(Duration::from_millis(1500));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => break,
                frame = ws.next() => match frame {
                    Some(Ok(Message::Text(text))) => frames.push(text.to_string()),
                    Some(Ok(Message::Binary(_))) => frames.push("\"<binary>\"".to_owned()),
                    Some(Ok(_)) => {}
                    _ => break,
                },
            }
        }
        let _ = ws.close(None).await;
        (seen_request.unwrap(), frames)
    });

    let dir = scratch_dir("peer");
    let output = tokio::process::Command::new(recorder_exe())
        .arg(&host)
        .arg(&session_id)
        .arg(dir.join("capture.jsonl"))
        .env("SYNTH_RC_TOKEN", TOKEN)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(10), output)
        .await
        .expect("recorder exits when the peer closes")
        .unwrap();
    let ((uri, auth), frames) = peer.await.unwrap();

    assert_eq!(uri, format!("/sessions/join/{session_id}?client=recorder"));
    assert_eq!(auth, Some(format!("Bearer {TOKEN}")));
    assert!(!frames.is_empty(), "the recorder sent no Initialize");
    assert!(matches!(
        viewer::UpstreamMessage::from_json(&frames[0]).expect("first frame parses"),
        viewer::UpstreamMessage::Initialize(_)
    ));
    for frame in &frames {
        let kind = variant(frame);
        assert!(
            kind == "Initialize" || kind == "Ping",
            "the recorder sent {kind} upstream"
        );
    }
    // Closed before joining, so nothing was recorded and the recorder reports failure.
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains(TOKEN), "token leaked into stderr");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_an_option_with_an_unknown_scope_or_no_label() {
    for (spec, reason) in [
        ("sometimes:Yes", "unknown option scope sometimes"),
        ("once:", "needs a label"),
        ("Yes", "needs scope:label"),
    ] {
        let output = std::process::Command::new(recorder_exe())
            .args([
                "127.0.0.1:9",
                &uuid::Uuid::new_v4().to_string(),
                "unused.jsonl",
            ])
            .args(["--option", spec])
            .env("SYNTH_RC_TOKEN", TOKEN)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{spec}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(reason), "{spec}: {stderr}");
    }
}
