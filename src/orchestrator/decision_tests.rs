use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use session_sharing_protocol::common::SessionId;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use super::*;
use crate::orchestrator::IneligibleReason;
use crate::orchestrator::config::parse;
use crate::orchestrator::evidence::EvidencePacket;
use crate::orchestrator::jev::{BoxFuture, Stage};
use crate::orchestrator::recognize::{OperationDetails, OptionScope, PromptKind, PromptOption};

/// Reads prompts from rows: "? question" opens a Choice, "! question" a Permission whose operation
/// is the last OSC signal; each following row is an option. "Type …" is free text.
struct Rows;

impl PromptSource for Rows {
    fn recognize(
        &self,
        snapshot: &ScreenSnapshot,
        _run_state: RunState,
        signals: &[OscSignal],
    ) -> Option<RecognizedPrompt> {
        let (head, rest) = snapshot.rows.split_first()?;
        let (kind, question) = if let Some(q) = head.strip_prefix("? ") {
            (PromptKind::Choice, q)
        } else if let Some(q) = head.strip_prefix("! ") {
            (PromptKind::Permission, q)
        } else {
            return None;
        };
        let options = rest
            .iter()
            .enumerate()
            .map(|(i, label)| PromptOption {
                ordinal: i as u32 + 1,
                label: label.clone(),
                scope: match (kind, label.as_str()) {
                    (_, l) if l.starts_with("Type") => OptionScope::FreeText,
                    (PromptKind::Permission, "Yes") => OptionScope::Once,
                    (PromptKind::Permission, _) => OptionScope::Reject,
                    (PromptKind::Choice, _) => OptionScope::Plain,
                },
            })
            .collect();
        let operation = match kind {
            PromptKind::Permission => signals.last().and_then(|s| {
                Some(OperationDetails {
                    tool_name: s.tool_name.clone()?,
                    tool_input: s.tool_input.clone()?,
                })
            }),
            PromptKind::Choice => None,
        };
        Some(RecognizedPrompt {
            kind,
            question: question.to_owned(),
            options,
            highlighted: Some(1),
            operation,
        })
    }
}

const MENU: [&str; 3] = ["? Which format?", "Markdown", "HTML"];
const MENU_CHANGED: [&str; 3] = ["? Which format?", "Markdown", "PDF"];

fn screen(rows: &[&str]) -> ScreenSnapshot {
    ScreenSnapshot {
        rows: rows.iter().map(|r| (*r).to_owned()).collect(),
        cursor_row: 0,
        cursor_col: 0,
        alt_screen: false,
        num_rows: 24,
        num_cols: 80,
        last_event_no: Some(1),
        replay: false,
        stable: true,
    }
}

fn shown_as(rows: &[&str], eligibility: Eligibility) -> ObserverOutput {
    ObserverOutput::Snapshot {
        snapshot: screen(rows),
        run_state: RunState::Idle,
        eligibility,
    }
}

fn shown(rows: &[&str]) -> ObserverOutput {
    shown_as(rows, Eligibility::Eligible)
}

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("orc-decision-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("workspace")).unwrap();
    std::fs::write(
        dir.join("workspace").join("notes.md"),
        "line one\nline two\n",
    )
    .unwrap();
    dir
}

struct Setup {
    dir: PathBuf,
    session: SessionId,
    journal: Arc<Journal>,
}

impl Setup {
    fn new() -> Self {
        let dir = temp_dir();
        let journal = Arc::new(Journal::open(&dir).unwrap());
        Self {
            dir,
            session: SessionId::new(),
            journal,
        }
    }

    fn workspace(&self) -> PathBuf {
        self.dir.join("workspace")
    }

    /// One profile named "p" in `mode`, delegating `classes` with `attachments`.
    fn profile(&self, mode: &str, classes: &[&str], attachments: &[&str]) -> (Profile, u64) {
        let list = |items: &[&str]| {
            items
                .iter()
                .map(|i| format!("'{i}'"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let decider = if mode == "observe" {
            ""
        } else {
            "decider = \"judge\""
        };
        let text = format!(
            r#"[deciders.judge]
kind = "jev"
command = '{exe}'
timeout_secs = 20

[profiles.p]
mode = "{mode}"
{decider}
task = "Choose the report format"
workspace_root = '{root}'
attachments = [{attachments}]
decision_classes = [{classes}]
budget = {{ bytes = 8192, seconds = 30 }}
"#,
            exe = std::env::current_exe().unwrap().display(),
            root = self.workspace().display(),
            attachments = list(attachments),
            classes = list(classes),
        );
        let loaded = parse(text.as_bytes()).expect("valid config");
        (loaded.config.profiles["p"].clone(), loaded.policy_revision)
    }

    fn pipeline(&self, mode: &str, classes: &[&str], attachments: &[&str]) -> SessionPipeline {
        let (profile, revision) = self.profile(mode, classes, attachments);
        SessionPipeline::new(
            self.session,
            "p",
            profile,
            revision,
            Box::new(Rows),
            self.journal.clone(),
            vec!["a-remote-control-token-0123456789".to_owned()],
        )
    }

    fn rows(&self) -> Vec<Value> {
        std::fs::read_to_string(self.journal.path())
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    async fn rows_until(&self, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        for _ in 0..500 {
            let rows = self.rows();
            if done(&rows) {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("journal never reached the expected rows: {:?}", self.rows());
    }
}

fn stage() -> Stage {
    Stage {
        kind: "test",
        model: Some("m1".to_owned()),
        usage: None,
    }
}

/// Answers every packet with `option` (or escalates with `ask_user`), counting calls.
struct Answer {
    option: Option<&'static str>,
    calls: Arc<AtomicUsize>,
}

impl Answer {
    fn new(option: Option<&'static str>) -> (Arc<Self>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Arc::new(Self {
                option,
                calls: calls.clone(),
            }),
            calls,
        )
    }
}

impl Decider for Answer {
    fn decide<'a>(&'a self, _packet: &'a EvidencePacket) -> BoxFuture<'a, DeciderOutcome> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let outcome = match self.option {
            Some(option) => DeciderOutcome::Choose {
                option_id: option.to_owned(),
                confidence: None,
                stage: stage(),
            },
            None => DeciderOutcome::Escalate {
                reason: DeciderEscalation::AskUser,
                stage: stage(),
            },
        };
        Box::pin(async move { outcome })
    }
}

/// Never answers. Its future signals when it is dropped, i.e. when the decision was cancelled.
struct Hang {
    calls: Arc<AtomicUsize>,
    called: Arc<Notify>,
    dropped: Arc<Notify>,
}

struct DropGuard(Arc<Notify>);

impl Drop for DropGuard {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl Decider for Hang {
    fn decide<'a>(&'a self, _packet: &'a EvidencePacket) -> BoxFuture<'a, DeciderOutcome> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.called.notify_one();
        let guard = DropGuard(self.dropped.clone());
        Box::pin(async move {
            let _guard = guard;
            std::future::pending::<DeciderOutcome>().await
        })
    }
}

fn hang() -> Arc<Hang> {
    Arc::new(Hang {
        calls: Arc::new(AtomicUsize::new(0)),
        called: Arc::new(Notify::new()),
        dropped: Arc::new(Notify::new()),
    })
}

async fn within(notify: &Notify, what: &str) {
    tokio::time::timeout(Duration::from_secs(5), notify.notified())
        .await
        .unwrap_or_else(|_| panic!("{what} did not happen"));
}

struct Running {
    outputs: UnboundedSender<ObserverOutput>,
    commands: UnboundedSender<Command>,
    view: watch::Receiver<PipelineView>,
    task: JoinHandle<()>,
}

fn run(pipeline: SessionPipeline, decider: Option<Arc<dyn Decider>>) -> Running {
    let (outputs, outputs_rx) = unbounded_channel();
    let (commands, commands_rx) = unbounded_channel();
    let (view_tx, view) = watch::channel(pipeline.view());
    let task = tokio::spawn(pipeline.run(decider, outputs_rx, commands_rx, view_tx));
    Running {
        outputs,
        commands,
        view,
        task,
    }
}

impl Running {
    async fn status_until(&mut self, done: impl Fn(&Status) -> bool) -> Status {
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let status = self.view.borrow_and_update().status.clone();
                if done(&status) {
                    return status;
                }
                self.view.changed().await.expect("pipeline running");
            }
        })
        .await;
        result.unwrap_or_else(|_| panic!("status never matched; last {:?}", self.view.borrow()))
    }
}

fn starts(effects: &[Effect]) -> Vec<PromptTag> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Start(request) => Some(request.tag),
            Effect::Cancel => None,
        })
        .collect()
}

fn cancels(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|e| matches!(e, Effect::Cancel))
        .count()
}

fn chosen(tag: PromptTag, option: &str) -> JobResult {
    JobResult {
        tag,
        outcome: JobOutcome::Decided {
            verdict: PolicyVerdict {
                outcome: Outcome::Proceed,
                eligible: vec![],
                removed: vec![],
                policy_revision: 1,
            },
            outcome: DeciderOutcome::Choose {
                option_id: option.to_owned(),
                confidence: None,
                stage: stage(),
            },
            evidence: vec![],
        },
    }
}

/// The pipeline's open prompt: its question, option labels and time.
fn open_prompt(pipeline: &SessionPipeline) -> (String, Vec<String>, SystemTime) {
    let prompt = pipeline.view().prompt.expect("an open prompt");
    let labels = prompt.options.into_iter().map(|o| o.label).collect();
    (prompt.question, labels, prompt.asked_at)
}

// For AC-133 (ORC-11/AC-1): what the tray shows of the open prompt.
#[test]
fn the_view_shows_the_open_prompt_until_it_closes() {
    let setup = Setup::new();
    let mut pipeline = setup.pipeline("recommend", &["choice"], &[]);
    assert_eq!(pipeline.view().prompt, None);
    // Shown although the output is not trusted, so no decision opened.
    pipeline.on_output(shown_as(
        &MENU,
        Eligibility::Ineligible(IneligibleReason::EventGap),
    ));
    assert_eq!(pipeline.status(), &Status::Idle);
    let (question, labels, asked_at) = open_prompt(&pipeline);
    assert_eq!(question, "Which format?");
    assert_eq!(labels, ["Markdown", "HTML"]);

    // New options under the same question: the question is still as old.
    std::thread::sleep(Duration::from_millis(30));
    pipeline.on_output(shown(&MENU_CHANGED));
    let (_, labels, same) = open_prompt(&pipeline);
    assert_eq!(labels, ["Markdown", "PDF"]);
    assert_eq!(same, asked_at);

    // Another question that replaces it without a menu-free screen between is a new one.
    pipeline.on_output(shown(&["? Which colour?", "Red", "Blue"]));
    let (question, _, newer) = open_prompt(&pipeline);
    assert_eq!(question, "Which colour?");
    assert!(newer > asked_at);

    pipeline.take_over();
    assert_eq!(pipeline.view().status, Status::Manual);
    assert_eq!(open_prompt(&pipeline).0, "Which colour?");
    pipeline.on_output(shown(&["no menu"]));
    assert_eq!(pipeline.view().prompt, None);
}

#[test]
fn the_view_redacts_the_token() {
    const TOKEN: &str = "a-remote-control-token-0123456789";
    let setup = Setup::new();
    let mut pipeline = setup.pipeline("recommend", &["choice"], &[]);
    let question = format!("? Use {TOKEN}?");
    let option = format!("Yes, {TOKEN}");
    pipeline.on_output(shown(&[&question, &option, "No"]));
    let (question, labels, _) = open_prompt(&pipeline);
    assert!(
        question.starts_with("Use ") && !question.contains(TOKEN),
        "{question}"
    );
    assert!(
        labels[0].starts_with("Yes, ") && !labels[0].contains(TOKEN),
        "{labels:?}"
    );
    assert_eq!(labels[1], "No");
}

// AC-120 (ORC-10/AC-2)
#[tokio::test]
async fn a_recommendation_is_attributed_to_the_session_and_prompt_it_was_asked_for() {
    let setup = Setup::new();
    let (answer, _) = Answer::new(Some("2"));
    let mut running = run(setup.pipeline("recommend", &["choice"], &[]), Some(answer));
    running.outputs.send(shown(&MENU)).unwrap();
    let status = running
        .status_until(|s| matches!(s, Status::Recommended { .. }))
        .await;
    let Status::Recommended {
        prompt, option_id, ..
    } = status
    else {
        unreachable!()
    };
    assert_eq!(option_id, "2");
    let rows = setup.rows();
    let row = rows
        .iter()
        .find(|r| r["kind"] == "recommendation")
        .expect("a recommendation row");
    assert_eq!(row["session_id"], setup.session.to_string());
    assert_eq!(row["prompt_id"], json!(prompt.prompt_id.0));
    assert_eq!(row["generation"], prompt.generation);
}

#[test]
fn a_result_for_another_prompt_never_becomes_the_recommendation() {
    let setup = Setup::new();
    let mut pipeline = setup.pipeline("recommend", &["choice"], &[]);
    let tag = starts(&pipeline.on_output(shown(&MENU)))[0];
    let foreign = PromptTag {
        prompt_id: PromptId(uuid::Uuid::new_v4()),
        generation: tag.generation,
    };
    pipeline.on_result(chosen(foreign, "1"));
    assert_eq!(pipeline.status(), &Status::Deciding { prompt: tag });
    pipeline.on_result(chosen(tag, "2"));
    assert!(
        matches!(pipeline.status(), Status::Recommended { prompt, option_id, .. } if *prompt == tag && option_id == "2")
    );
}

// AC-121 (ORC-10/AC-3)
#[tokio::test]
async fn observe_never_calls_the_decider() {
    for mode in ["observe", "delegate"] {
        let setup = Setup::new();
        let (answer, calls) = Answer::new(Some("1"));
        let mut running = run(setup.pipeline(mode, &["choice"], &[]), Some(answer));
        running.outputs.send(shown(&MENU)).unwrap();
        running
            .status_until(|s| matches!(s, Status::Observed { .. }))
            .await;
        let rows = setup
            .rows_until(|rows| rows.iter().any(|r| r["verdict"] == "observed"))
            .await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["mode"], "observe");
        assert_eq!(
            rows[0]["option_ids"],
            json!(["1", "2"]),
            "eligibility is journaled"
        );
        running.outputs.send(shown(&MENU_CHANGED)).unwrap();
        setup.rows_until(|rows| rows.len() == 2).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0, "{mode}");
    }
}

// AC-122 (ORC-10/AC-4)
#[test]
fn the_pipeline_holds_no_write_path() {
    let setup = Setup::new();
    for mode in ["observe", "recommend"] {
        assert!(!setup.pipeline(mode, &["choice"], &[]).has_write_path());
    }
    // Nothing in the module's code names the hub, a sharer, an upstream message or a host link.
    let code: String = include_str!("decision.rs")
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for needle in [
        "Hub",
        "Upstream",
        "sharer",
        "HostExt",
        "send_input",
        "delegate::",
    ] {
        assert!(!code.contains(needle), "decision.rs uses {needle}");
    }
}

// AC-123 (ORC-10/AC-6)
#[tokio::test]
async fn each_recommendation_or_escalation_writes_one_row_with_its_fields() {
    let setup = Setup::new();
    let (answer, _) = Answer::new(Some("2"));
    let mut running = run(
        setup.pipeline("recommend", &["choice"], &["notes.md"]),
        Some(answer),
    );
    for _ in 0..3 {
        running.outputs.send(shown(&MENU)).unwrap();
    }
    running
        .status_until(|s| matches!(s, Status::Recommended { .. }))
        .await;
    running.outputs.send(shown(&MENU)).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let rows = setup.rows();
    assert_eq!(rows.len(), 1, "one row for one prompt generation: {rows:?}");
    let row = &rows[0];
    assert_eq!(row["kind"], "recommendation");
    assert_eq!(row["session_id"], setup.session.to_string());
    assert!(row["prompt_id"].is_string());
    assert_eq!(row["generation"], 1);
    assert_eq!(row["mode"], "recommend");
    assert_eq!(row["option_ids"], json!(["1", "2"]));
    assert_eq!(row["decider"], "judge (m1)");
    assert_eq!(row["selected_option"], "2");
    assert_eq!(row["verdict"], "recommend");
    assert_eq!(row["evidence"][0]["reference"], "notes.md#L1-2");
    assert_eq!(row["evidence"][0]["digest"].as_str().unwrap().len(), 64);

    let setup = Setup::new();
    let (answer, _) = Answer::new(None);
    let mut running = run(setup.pipeline("recommend", &["choice"], &[]), Some(answer));
    running.outputs.send(shown(&MENU)).unwrap();
    running
        .status_until(|s| matches!(s, Status::Escalated { .. }))
        .await;
    let rows = setup.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["kind"], "escalation");
    assert_eq!(rows[0]["reasons"], json!(["decider:ask_user"]));
    assert_eq!(rows[0]["mode"], "recommend");
    assert_eq!(rows[0]["decider"], "judge (m1)");
}

// AC-124 (ORC-10/AC-7)
#[test]
fn a_result_for_a_prompt_or_generation_no_longer_current_is_dropped_as_stale() {
    let setup = Setup::new();
    let mut pipeline = setup.pipeline("recommend", &["choice"], &[]);
    let first = starts(&pipeline.on_output(shown(&MENU)))[0];
    let effects = pipeline.on_output(shown(&MENU_CHANGED));
    assert_eq!(cancels(&effects), 1);
    let second = starts(&effects)[0];
    assert_eq!(second.generation, first.generation + 1);

    pipeline.on_result(chosen(first, "1"));
    assert_eq!(pipeline.status(), &Status::Deciding { prompt: second });
    let rows = setup.rows();
    let last = rows.last().unwrap();
    assert_eq!(last["verdict"], "stale");
    assert_eq!(last["generation"], 1);

    // A closed prompt's result is stale too.
    pipeline.on_output(shown(&["$ "]));
    pipeline.on_result(chosen(second, "2"));
    assert_eq!(pipeline.status(), &Status::Idle);
    assert_eq!(setup.rows().last().unwrap()["verdict"], "stale");
}

// AC-125 (ORC-10/AC-8)
#[tokio::test]
async fn closing_the_prompt_a_new_generation_or_the_session_end_cancels_the_decision() {
    for trigger in [
        "closed",
        "new_generation",
        "session_closed",
        "observer_gone",
    ] {
        let setup = Setup::new();
        let decider = hang();
        let mut running = run(
            setup.pipeline("recommend", &["choice"], &[]),
            Some(decider.clone()),
        );
        running.outputs.send(shown(&MENU)).unwrap();
        within(&decider.called, "the decider call").await;
        match trigger {
            "closed" => running.outputs.send(shown(&["$ "])).unwrap(),
            "new_generation" => running.outputs.send(shown(&MENU_CHANGED)).unwrap(),
            "session_closed" => running.outputs.send(ObserverOutput::Closed).unwrap(),
            _ => drop(std::mem::replace(
                &mut running.outputs,
                unbounded_channel().0,
            )),
        }
        within(&decider.dropped, trigger).await;
        let reason = match trigger {
            "closed" => "prompt_closed",
            "new_generation" => "new_generation",
            _ => "session_ended",
        };
        let rows = setup.rows();
        assert!(
            rows.iter()
                .any(|r| r["verdict"] == "cancelled" && r["reasons"] == json!([reason])),
            "{trigger}: {rows:?}"
        );
        if trigger == "session_closed" || trigger == "observer_gone" {
            tokio::time::timeout(Duration::from_secs(5), running.task)
                .await
                .unwrap()
                .unwrap();
        }
    }
}

// AC-126 (ORC-10/AC-10)
#[tokio::test]
async fn take_over_cancels_the_decision_and_suspends_decisions_until_resume() {
    let setup = Setup::new();
    let decider = hang();
    let mut running = run(
        setup.pipeline("recommend", &["choice"], &[]),
        Some(decider.clone()),
    );
    running.outputs.send(shown(&MENU)).unwrap();
    within(&decider.called, "the decider call").await;
    running.commands.send(Command::TakeOver).unwrap();
    within(&decider.dropped, "the cancellation").await;
    running.status_until(|s| *s == Status::Manual).await;

    // A new prompt generation while taken over opens no decision either.
    running.outputs.send(shown(&MENU)).unwrap();
    running.outputs.send(shown(&MENU_CHANGED)).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        decider.calls.load(Ordering::SeqCst),
        1,
        "no decision while taken over"
    );
    assert_eq!(running.view.borrow().status, Status::Manual);

    // Resuming decides the open prompt as last seen, without waiting for a new snapshot.
    running.commands.send(Command::Resume).unwrap();
    within(&decider.called, "the decision after resume").await;
    assert_eq!(decider.calls.load(Ordering::SeqCst), 2);
    let rows = setup.rows();
    assert!(rows.iter().any(|r| r["kind"] == "takeover"
        && r["verdict"] == "take_over"
        && r["takeover_source"] == "tray"));
    assert!(
        rows.iter()
            .any(|r| r["verdict"] == "cancelled" && r["reasons"] == json!(["take_over"]))
    );
}

/// Decision classes, menu rows, attachments, the decider's answer and the expected reason.
type EscalationCase = (
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
    Option<&'static str>,
    PendingReason,
);

// AC-127 (ORC-10/AC-11)
#[tokio::test]
async fn an_escalation_or_an_empty_eligible_set_shows_a_pending_human_decision() {
    let cases: [EscalationCase; 4] = [
        (
            &[],
            &MENU,
            &[],
            Some("1"),
            PendingReason::Policy {
                reason: EscalateReason::ClassNotDelegated,
            },
        ),
        (
            &["choice"],
            &["? Name it", "Type something else"],
            &[],
            Some("1"),
            PendingReason::Policy {
                reason: EscalateReason::NoEligibleOption,
            },
        ),
        (
            &["choice"],
            &MENU,
            &[],
            None,
            PendingReason::Decider {
                reason: DeciderEscalation::AskUser,
            },
        ),
        (
            &["choice"],
            &MENU,
            &["missing.md"],
            Some("1"),
            PendingReason::Evidence {
                error: EvidenceError::Attachment {
                    rel_path: "missing.md".to_owned(),
                    reason: evidence::RefuseReason::Missing,
                },
            },
        ),
    ];
    for (classes, menu, attachments, option, expected) in cases {
        let setup = Setup::new();
        let (answer, _) = Answer::new(option);
        let mut running = run(
            setup.pipeline("recommend", classes, attachments),
            Some(answer),
        );
        running.outputs.send(shown(menu)).unwrap();
        let status = running
            .status_until(|s| matches!(s, Status::Escalated { .. }))
            .await;
        let Status::Escalated { reason, .. } = status else {
            unreachable!()
        };
        assert_eq!(reason, expected);
        assert_eq!(setup.rows()[0]["kind"], "escalation");
    }
}

// AC-128 (ORC-10/AC-12)
#[test]
fn replay_or_an_event_gap_opens_no_decision() {
    let setup = Setup::new();
    let mut pipeline = setup.pipeline("recommend", &["choice"], &[]);
    for reason in [
        IneligibleReason::Replay,
        IneligibleReason::EventGap,
        IneligibleReason::UnknownRunState,
    ] {
        let effects = pipeline.on_output(shown_as(&MENU, Eligibility::Ineligible(reason)));
        assert!(starts(&effects).is_empty(), "{reason:?}");
    }
    assert_eq!(pipeline.status(), &Status::Idle);
    // The same prompt is decided once the session is eligible again, and only once.
    assert_eq!(starts(&pipeline.on_output(shown(&MENU))).len(), 1);
    assert!(starts(&pipeline.on_output(shown(&MENU))).is_empty());
}

#[tokio::test]
async fn a_permission_for_a_path_inside_the_workspace_reaches_the_decider() {
    let setup = Setup::new();
    let (answer, calls) = Answer::new(Some("1"));
    let mut running = run(
        setup.pipeline("recommend", &["permission_once:Write"], &[]),
        Some(answer),
    );
    let target = setup
        .workspace()
        .join("new-report.md")
        .display()
        .to_string();
    running
        .outputs
        .send(ObserverOutput::Osc {
            signal: OscSignal {
                v: Some(1),
                agent: Some("claude".to_owned()),
                event: "permission_request".to_owned(),
                session_id: None,
                tool_name: Some("Write".to_owned()),
                tool_input: Some(json!({"file_path": target})),
                summary: None,
            },
            replay: false,
        })
        .unwrap();
    running
        .outputs
        .send(shown(&["! Create new-report.md?", "Yes", "No"]))
        .unwrap();
    running
        .status_until(|s| matches!(s, Status::Recommended { .. }))
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn targets_are_judged_after_resolving_the_path() {
    let setup = Setup::new();
    let root = setup.workspace();
    assert_eq!(target_in_scope(&root, "notes.md"), Some(true));
    assert_eq!(
        target_in_scope(&root, "not-yet.md"),
        Some(true),
        "a new file in the root"
    );
    assert_eq!(target_in_scope(&root, "../outside.md"), Some(false));
    let outside = setup.dir.join("outside.md").display().to_string();
    assert_eq!(target_in_scope(&root, &outside), Some(false));
    assert_eq!(target_in_scope(&root, "no-such-dir/x.md"), None);
}

#[test]
fn a_status_about_an_older_generation_is_not_kept_for_a_changed_prompt() {
    let setup = Setup::new();
    let mut pipeline = setup.pipeline("recommend", &["choice"], &[]);
    let tag = starts(&pipeline.on_output(shown(&MENU)))[0];
    pipeline.on_result(chosen(tag, "2"));
    assert!(matches!(pipeline.status(), Status::Recommended { .. }));
    // The menu changes while the session is not trusted: no decision, and no old recommendation.
    let effects = pipeline.on_output(shown_as(
        &MENU_CHANGED,
        Eligibility::Ineligible(IneligibleReason::EventGap),
    ));
    assert!(starts(&effects).is_empty());
    assert_eq!(pipeline.status(), &Status::Idle);
}
