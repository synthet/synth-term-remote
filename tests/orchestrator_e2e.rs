//! The orchestrator end to end over an in-process hub (ORC-10.2). Real Claude Code captures (ORC-03)
//! are fed as a sharer sends them, enrolled sessions are observed and decided by in-process
//! deciders, and every message each sharer receives is checked.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use remote_control_server::hub::{ConnId, Hub, HubConfig, SharerLabels};
use remote_control_server::orchestrator::decision::Status;
use remote_control_server::orchestrator::evidence::EvidencePacket;
use remote_control_server::orchestrator::jev::{BoxFuture, Decider, DeciderOutcome, Stage};
use remote_control_server::orchestrator::observer::{Observer, ObserverOutput};
use remote_control_server::orchestrator::recognize::claude_code::ClaudeCodeRecognizer;
use remote_control_server::orchestrator::supervisor::Notice;
use remote_control_server::orchestrator::{OrchestratorHandle, config, ui};
use session_sharing_protocol::common::{
    BlockId, FeatureSupport, InputReplicaId, OrderedTerminalEvent, Selection, SessionId, UserID,
};
use session_sharing_protocol::{sharer, viewer};
use tokio::sync::Semaphore;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::Instant;

const TOKEN: &str = "e2e-token-5f1c0e7ab94d4c3e8a6f";

/// An AskUserQuestion menu recorded from Claude Code with the session shared before launch.
const CAPTURE: &str = "question-share-first";

fn capture() -> Vec<viewer::DownstreamMessage> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude_code")
        .join(format!("{CAPTURE}.jsonl"));
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| viewer::DownstreamMessage::from_json(line).unwrap())
        .collect()
}

/// The capture's terminal events up to the last one after which the menu is still drawn, so the
/// menu stays open, as when the user has not answered yet.
fn events_with_menu_open() -> Vec<OrderedTerminalEvent> {
    let recognizer = ClaudeCodeRecognizer::new();
    let mut observer = Observer::new();
    let messages = capture();
    let mut last_open = None;
    for (index, message) in messages.iter().enumerate() {
        let mut outputs = observer.handle(message.clone());
        outputs.extend(observer.quiet());
        for output in outputs {
            if let ObserverOutput::Snapshot {
                snapshot,
                run_state,
                ..
            } = output
                && recognizer.recognize_in(&snapshot, run_state, &[]).is_some()
            {
                last_open = Some(index);
            }
        }
    }
    let last_open = last_open.expect("the capture shows the menu");
    messages[..=last_open]
        .iter()
        .filter_map(|message| match message {
            viewer::DownstreamMessage::OrderedTerminalEvent(event) => Some(event.clone()),
            _ => None,
        })
        .collect()
}

/// A shared session: its id, the sharer's connection and everything the hub sends the sharer.
struct Shared {
    id: SessionId,
    conn: ConnId,
    sharer: UnboundedReceiver<sharer::DownstreamMessage>,
}

/// Shares a terminal the way the capture's sharer did: same scrollback and window size.
fn share(hub: &Hub) -> Shared {
    let Some(viewer::DownstreamMessage::JoinedSuccessfully {
        scrollback,
        active_prompt,
        window_size,
        ..
    }) = capture().into_iter().next()
    else {
        panic!("the capture starts with the join");
    };
    let init = sharer::InitPayload {
        scrollback: *scrollback,
        active_prompt,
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
    let (tx, sharer) = unbounded_channel();
    let (id, conn) = hub
        .create_session(
            init,
            SharerLabels {
                host: Some("laptop".to_owned()),
            },
            tx,
        )
        .expect("session created");
    Shared { id, conn, sharer }
}

fn feed(hub: &Hub, session: &Shared, events: &[OrderedTerminalEvent]) {
    for event in events {
        hub.handle_sharer_message(
            session.id,
            session.conn,
            sharer::UpstreamMessage::OrderedTerminalEvent(event.clone()),
        );
    }
}

/// Every message a sharer got must be one the hub sends any sharer without a viewer: nothing that
/// writes, runs, resizes, prompts or controls (ORC-10/AC-5).
fn assert_no_input(session: &mut Shared) {
    while let Ok(message) = session.sharer.try_recv() {
        match message {
            sharer::DownstreamMessage::SessionInitialized { .. }
            | sharer::DownstreamMessage::EventsProcessedAck { .. } => {}
            other => panic!(
                "the sharer of {} got {}",
                session.id,
                serde_json::to_string(&other).unwrap()
            ),
        }
    }
}

#[derive(Default)]
struct Counters {
    calls: AtomicUsize,
    in_flight: AtomicUsize,
    peak: AtomicUsize,
    /// Packets that carried the remote-control token.
    leaks: AtomicUsize,
}

impl Counters {
    fn get(&self, counter: &AtomicUsize) -> usize {
        counter.load(Ordering::SeqCst)
    }
}

/// Lowers `in_flight` when the call ends or is dropped.
struct InFlight(Arc<Counters>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Chooses `option` after `delay` and, when gated, after taking a permit from `gate`.
struct Scripted {
    option: &'static str,
    delay: Duration,
    gate: Option<Arc<Semaphore>>,
    counters: Arc<Counters>,
}

impl Scripted {
    fn new(option: &'static str, delay: Duration, counters: &Arc<Counters>) -> Arc<Self> {
        Arc::new(Self {
            option,
            delay,
            gate: None,
            counters: counters.clone(),
        })
    }

    fn gated(gate: &Arc<Semaphore>, counters: &Arc<Counters>) -> Arc<Self> {
        Arc::new(Self {
            option: "1",
            delay: Duration::ZERO,
            gate: Some(gate.clone()),
            counters: counters.clone(),
        })
    }
}

impl Decider for Scripted {
    fn decide<'a>(&'a self, packet: &'a EvidencePacket) -> BoxFuture<'a, DeciderOutcome> {
        Box::pin(async move {
            let counters = &self.counters;
            counters.calls.fetch_add(1, Ordering::SeqCst);
            if serde_json::to_string(packet).unwrap().contains(TOKEN) {
                counters.leaks.fetch_add(1, Ordering::SeqCst);
            }
            let now = counters.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            counters.peak.fetch_max(now, Ordering::SeqCst);
            let _in_flight = InFlight(counters.clone());
            tokio::time::sleep(self.delay).await;
            if let Some(gate) = &self.gate {
                gate.acquire().await.unwrap().forget();
            }
            DeciderOutcome::Choose {
                option_id: self.option.to_owned(),
                confidence: Some(0.9),
                stage: Stage {
                    kind: "test",
                    model: None,
                    usage: None,
                },
            }
        })
    }
}

/// A temp dir with a workspace and an `orchestrator.toml`, removed on drop.
struct Setup {
    dir: PathBuf,
    hub: Arc<Hub>,
    handle: OrchestratorHandle,
}

impl Setup {
    /// `deciders` are jev entries replaced in-process; each gets a Recommend profile of its name,
    /// whose task names the token so that redaction can be seen.
    fn new(max_concurrent_decisions: u32, deciders: &[(&str, Arc<dyn Decider>)]) -> Self {
        let dir = std::env::temp_dir().join(format!("synth-rc-e2e-{}", uuid::Uuid::new_v4()));
        let root = dir.join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut text = format!(
            "[orchestrator]\nmax_concurrent_decisions = {max_concurrent_decisions}\n\n\
             [profiles.watch]\nmode = \"observe\"\ntask = \"Watch only\"\n\
             workspace_root = '{root}'\nbudget = {{ bytes = 1, seconds = 1 }}\n",
            root = root.display(),
        );
        for (name, _) in deciders {
            text.push_str(&format!(
                "\n[deciders.{name}]\nkind = \"jev\"\ncommand = '{exe}'\ntimeout_secs = 30\n\n\
                 [profiles.{name}]\nmode = \"recommend\"\ndecider = \"{name}\"\n\
                 task = \"Choose the report format; the server token is {TOKEN}\"\n\
                 workspace_root = '{root}'\n\
                 decision_classes = [\"choice\"]\nbudget = {{ bytes = 65536, seconds = 30 }}\n",
                exe = exe.display(),
                root = root.display(),
            ));
        }
        let path = dir.join("orchestrator.toml");
        std::fs::write(&path, text).unwrap();
        let hub = Arc::new(Hub::new(HubConfig::default()));
        let handle = OrchestratorHandle::new(
            path.clone(),
            dir.join("orchestrator"),
            config::load(&path).unwrap(),
            hub.clone(),
            vec![TOKEN.to_owned()],
        );
        for (name, decider) in deciders {
            handle.register_decider(*name, decider.clone());
        }
        Self { dir, hub, handle }
    }

    fn status(&self, session: &Shared) -> Option<Status> {
        self.handle
            .snapshot()
            .into_iter()
            .find(|view| view.session_id == session.id)
            .and_then(|view| view.enrolled)
            .map(|enrolled| enrolled.status)
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Polls until `done` holds, or fails after 20 s.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn notices(handle: &OrchestratorHandle, count: usize) -> Vec<Notice> {
    let mut notices = Vec::new();
    until("notices", || {
        notices.extend(handle.drain_notices());
        notices.len() >= count
    })
    .await;
    notices
}

fn recommended(notice: &Notice) -> &str {
    match &notice.status {
        Status::Recommended { option_id, .. } => option_id,
        other => panic!("{other:?}"),
    }
}

// AC-130 (ORC-10/AC-1), AC-131 (ORC-10/AC-5)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_decision_in_one_session_does_not_hold_back_another_and_no_sharer_gets_input() {
    let counters = Arc::new(Counters::default());
    let setup = Setup::new(
        2,
        &[
            (
                "slow",
                Scripted::new("1", Duration::from_secs(3), &counters),
            ),
            ("fast", Scripted::new("2", Duration::ZERO, &counters)),
        ],
    );
    let changes = Arc::new(AtomicUsize::new(0));
    let counted = changes.clone();
    setup.handle.on_change(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let events = events_with_menu_open();
    let mut a = share(&setup.hub);
    let mut b = share(&setup.hub);
    let mut c = share(&setup.hub);
    setup.handle.enroll(a.id, "slow").unwrap();
    setup.handle.enroll(b.id, "fast").unwrap();
    setup.handle.enroll(c.id, "watch").unwrap();
    // A shows the menu first, and B only once A's slow decider is running.
    feed(&setup.hub, &a, &events);
    until("A to decide", || counters.get(&counters.calls) == 1).await;
    feed(&setup.hub, &b, &events);
    feed(&setup.hub, &c, &events);

    let notices = notices(&setup.handle, 2).await;
    assert_eq!(
        notices.iter().map(|n| n.session_id).collect::<Vec<_>>(),
        [b.id, a.id],
        "B's recommendation comes first"
    );
    // Each recommendation is the one its own session's decider gave.
    assert_eq!(recommended(&notices[0]), "2");
    assert_eq!(recommended(&notices[1]), "1");
    assert_eq!(setup.status(&a), Some(notices[1].status.clone()));
    assert_eq!(setup.status(&b), Some(notices[0].status.clone()));
    // Observe records the menu and never asks a decider.
    until("C observed", || {
        matches!(setup.status(&c), Some(Status::Observed { .. }))
    })
    .await;
    assert_eq!(counters.get(&counters.calls), 2);
    assert_eq!(counters.get(&counters.leaks), 0, "the token is redacted");

    // The tray model has every column from the real menu (ORC-11/AC-1, AC-6).
    let rows = ui::rows(&setup.handle.snapshot(), SystemTime::now());
    assert_eq!(rows.len(), 3);
    for (session, mode, status) in [
        (&a, "Recommend", "Recommended: "),
        (&b, "Recommend", "Recommended: "),
        (&c, "Observe", "Observed"),
    ] {
        let row = rows.iter().find(|r| r.session_id == session.id).unwrap();
        assert_eq!((row.host.as_str(), row.mode.as_str()), ("laptop", mode));
        assert!(row.status.starts_with(status), "{row:?}");
        for text in [&row.task, &row.question, &row.age] {
            assert_ne!(text, "-", "{row:?}");
        }
        assert!(!format!("{row:?}").contains(TOKEN), "the token is redacted");
    }
    for notice in &notices {
        let prompt = notice.prompt.as_ref().expect("the prompt");
        let option = prompt
            .options
            .iter()
            .find(|option| option.id == recommended(notice))
            .expect("the recommended option");
        let (title, text) = ui::balloon(notice).expect("a balloon");
        assert_eq!(title, "laptop: recommendation");
        assert!(
            text.starts_with(&format!("Recommended: {}", option.label)),
            "{text}"
        );
        assert!(text.contains(&prompt.question), "{text}");
    }
    assert!(changes.load(Ordering::SeqCst) > 0, "the tray is told");

    for session in [&mut a, &mut b, &mut c] {
        assert_no_input(session);
    }

    // A session that ends loses its pipeline and its enrollment.
    for session in [&a, &b, &c] {
        setup.hub.handle_sharer_message(
            session.id,
            session.conn,
            sharer::UpstreamMessage::EndSession {
                reason: sharer::SessionEndedReason::EndedBySharer,
            },
        );
    }
    until("the sessions to end", || setup.handle.snapshot().is_empty()).await;
    until("the enrollments to go", || {
        [&a, &b, &c]
            .iter()
            .all(|s| setup.handle.enrollment(s.id).is_none())
    })
    .await;
    for session in [&mut a, &mut b, &mut c] {
        assert_no_input(session);
    }
}

// AC-132 (ORC-10/AC-9)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decider_calls_never_exceed_max_concurrent_decisions() {
    let counters = Arc::new(Counters::default());
    let gate = Arc::new(Semaphore::new(0));
    let setup = Setup::new(
        1,
        &[
            ("one", Scripted::gated(&gate, &counters)),
            ("two", Scripted::gated(&gate, &counters)),
            ("three", Scripted::gated(&gate, &counters)),
        ],
    );
    let events = events_with_menu_open();
    let sessions: Vec<Shared> = (0..3).map(|_| share(&setup.hub)).collect();
    for (session, profile) in sessions.iter().zip(["one", "two", "three"]) {
        setup.handle.enroll(session.id, profile).unwrap();
        feed(&setup.hub, session, &events);
    }
    until("the first call", || counters.get(&counters.calls) == 1).await;
    // All three menus are stable well before this; the other two wait for the one permit.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(counters.get(&counters.calls), 1);

    gate.add_permits(3);
    let notices = notices(&setup.handle, 3).await;
    assert!(notices.iter().all(|n| recommended(n) == "1"));
    assert_eq!(counters.get(&counters.calls), 3);
    assert_eq!(counters.get(&counters.peak), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn take_over_and_unenroll_cancel_the_decision_and_free_its_permit() {
    let counters = Arc::new(Counters::default());
    let never = Arc::new(Semaphore::new(0));
    let fast = Arc::new(Counters::default());
    let setup = Setup::new(
        1,
        &[
            ("hang", Scripted::gated(&never, &counters)),
            ("fast", Scripted::new("2", Duration::ZERO, &fast)),
        ],
    );
    let events = events_with_menu_open();
    let a = share(&setup.hub);
    setup.handle.enroll(a.id, "hang").unwrap();
    feed(&setup.hub, &a, &events);
    until("A to decide", || counters.get(&counters.in_flight) == 1).await;

    assert!(setup.handle.take_over(a.id));
    until("the call to be dropped", || {
        counters.get(&counters.in_flight) == 0
    })
    .await;
    until("Manual", || setup.status(&a) == Some(Status::Manual)).await;

    assert!(setup.handle.resume(a.id));
    until("A to decide again", || {
        counters.get(&counters.in_flight) == 1
    })
    .await;
    assert_eq!(counters.get(&counters.calls), 2);

    assert!(setup.handle.unenroll(a.id).is_some());
    until("the call to be dropped", || {
        counters.get(&counters.in_flight) == 0
    })
    .await;
    assert_eq!(setup.status(&a), None);
    assert!(!setup.handle.take_over(a.id));

    // The one permit is free again: another session is decided.
    let b = share(&setup.hub);
    setup.handle.enroll(b.id, "fast").unwrap();
    feed(&setup.hub, &b, &events);
    let notices = notices(&setup.handle, 1).await;
    assert_eq!(notices[0].session_id, b.id);
    assert_eq!(recommended(&notices[0]), "2");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enrolling_a_session_again_replaces_its_run() {
    let counters = Arc::new(Counters::default());
    let never = Arc::new(Semaphore::new(0));
    let fast = Arc::new(Counters::default());
    let setup = Setup::new(
        2,
        &[
            ("hang", Scripted::gated(&never, &counters)),
            ("fast", Scripted::new("2", Duration::ZERO, &fast)),
        ],
    );
    let events = events_with_menu_open();
    let a = share(&setup.hub);
    setup.handle.enroll(a.id, "hang").unwrap();
    feed(&setup.hub, &a, &events);
    until("A to decide", || counters.get(&counters.in_flight) == 1).await;

    setup.handle.enroll(a.id, "fast").unwrap();
    until("the old call to be dropped", || {
        counters.get(&counters.in_flight) == 0
    })
    .await;
    // Give the old run time to finish; its end must not remove the new one.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(setup.handle.enrollment(a.id).unwrap().profile, "fast");
    assert!(setup.status(&a).is_some(), "the new run is kept");
}
