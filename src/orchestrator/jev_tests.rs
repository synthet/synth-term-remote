use std::cell::RefCell;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Instant as StdInstant;

use serde_json::{Value, json};

use super::*;
use crate::orchestrator::evidence::{EvidencePacket, Excerpt, LineRange, OptionRef};

const SENTINEL: &str = "sentinel-provider-key-5f1c0d9e";

thread_local! {
    static RECORDS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        RECORDS.with(|r| r.borrow_mut().push(record.args().to_string()));
    }
    fn flush(&self) {}
}

static CAPTURE: Capture = Capture;

fn capture_logs() {
    let _ = log::set_logger(&CAPTURE);
    log::set_max_level(log::LevelFilter::Trace);
}

fn logs() -> String {
    RECORDS.with(|r| r.borrow().join("\n"))
}

/// The contract stub. `cargo test` and `cargo nextest run` build examples next to `deps`.
fn stub_exe() -> PathBuf {
    let test_exe = std::env::current_exe().unwrap();
    let profile = test_exe.parent().unwrap().parent().unwrap();
    let exe = profile
        .join("examples")
        .join(format!("jev_stub{}", std::env::consts::EXE_SUFFIX));
    assert!(exe.exists(), "build the example first: {}", exe.display());
    exe
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("jev")
        .join(name)
}

fn fixture(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixture_path(name)).unwrap()).unwrap()
}

fn report_path() -> PathBuf {
    std::env::temp_dir().join(format!("jev-stub-{}.jsonl", uuid::Uuid::new_v4()))
}

fn settings(stub_args: &[&str], report: &Path, timeout_secs: u64) -> config::JevDecider {
    let mut args: Vec<String> = stub_args.iter().map(|a| (*a).to_owned()).collect();
    args.push("--report".to_owned());
    args.push(report.display().to_string());
    config::JevDecider {
        command: stub_exe(),
        args,
        timeout_secs,
    }
}

fn decider(stub_args: &[&str], report: &Path) -> JevStdioDecider {
    JevStdioDecider::new(&settings(stub_args, report, 10))
}

fn events(report: &Path, kind: &str) -> Vec<Value> {
    std::fs::read_to_string(report)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["event"] == kind)
        .collect()
}

fn option(id: &str, label: &str) -> OptionRef {
    OptionRef {
        id: id.to_owned(),
        label: label.to_owned(),
    }
}

fn excerpt(rel_path: &str, text: &str) -> Excerpt {
    Excerpt {
        rel_path: rel_path.to_owned(),
        lines: LineRange { first: 1, last: 1 },
        sha256: "0".repeat(64),
        text: Some(text.to_owned()),
    }
}

/// The DESIGN.md §6 worked example as a packet.
fn design6_packet() -> EvidencePacket {
    let design = fixture("design6_choice.json");
    let options = design["criteria"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(id, _)| *id != ASK_USER)
        .map(|(id, label)| option(id, label.as_str().unwrap()))
        .collect();
    let excerpts = design["state"]["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, e)| excerpt(&format!("docs/spec{i}.md"), e["text"].as_str().unwrap()))
        .collect();
    EvidencePacket {
        goal: design["state"]["goal"].as_str().unwrap().to_owned(),
        question: "When should settings migrate?".to_owned(),
        options,
        terminal_context: vec!["When should settings migrate?".to_owned()],
        excerpts,
        truncated: false,
    }
}

fn packet() -> EvidencePacket {
    EvidencePacket {
        goal: "Ship the report".to_owned(),
        question: "Which format?".to_owned(),
        options: vec![option("1", "Markdown"), option("2", "HTML")],
        terminal_context: vec!["Which format?".to_owned(), "> 1. Markdown".to_owned()],
        excerpts: vec![],
        truncated: false,
    }
}

fn reason(outcome: &DeciderOutcome) -> Option<&DeciderEscalation> {
    match outcome {
        DeciderOutcome::Escalate { reason, .. } => Some(reason),
        DeciderOutcome::Choose { .. } => None,
    }
}

// AC-110 (ORC-09/AC-6)
#[tokio::test]
async fn every_request_offers_ask_user_beside_the_eligible_options() {
    let report = report_path();
    let outcome = decider(&["--choice", "2"], &report).decide(&packet()).await;
    assert!(
        matches!(&outcome, DeciderOutcome::Choose { option_id, .. } if option_id == "2"),
        "{outcome:?}"
    );
    let calls = events(&report, "call");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["name"], TOOL);
    let arguments = &calls[0]["arguments"];
    assert_eq!(
        arguments["criteria"],
        json!({"1": "Markdown", "2": "HTML", "ask_user": ASK_USER_LABEL})
    );
    assert_eq!(arguments["question_id"], QUESTION_ID);
    assert_eq!(arguments["instructions"], INSTRUCTIONS);
    assert_eq!(arguments["state"]["goal"], "Ship the report");

    // Only argument names the captured jev_choice schema knows, and every required one.
    let schema = fixture("jev_choice_input.json");
    let known: Vec<&str> = schema["properties"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    for name in arguments.as_object().unwrap().keys() {
        assert!(
            known.contains(&name.as_str()),
            "{name} is not a jev_choice argument"
        );
    }
    for name in schema["required"].as_array().unwrap() {
        assert!(
            arguments.get(name.as_str().unwrap()).is_some(),
            "{name} missing"
        );
    }
}

#[tokio::test]
async fn options_that_cannot_be_offered_escalate_before_any_child_starts() {
    let report = report_path();
    let decider = decider(&["--choice", "1"], &report);
    let mut clash = packet();
    clash.options.push(option(ASK_USER, "Ask me"));
    let mut repeated = packet();
    repeated.options.push(option("1", "Markdown again"));
    let mut empty = packet();
    empty.options.clear();
    for packet in [clash, repeated, empty] {
        let outcome = decider.decide(&packet).await;
        assert_eq!(
            reason(&outcome),
            Some(&DeciderEscalation::Protocol),
            "{outcome:?}"
        );
    }
    assert!(events(&report, "start").is_empty(), "no child was started");
}

// AC-111 (ORC-09/AC-7)
#[tokio::test]
async fn an_ask_user_answer_escalates() {
    let report = report_path();
    let outcome = decider(&["--ask-user"], &report).decide(&packet()).await;
    assert_eq!(reason(&outcome), Some(&DeciderEscalation::AskUser));
}

// AC-112 (ORC-09/AC-8)
#[tokio::test]
async fn a_choice_that_was_not_offered_escalates() {
    let report = report_path();
    let outcome = decider(&["--invalid"], &report).decide(&packet()).await;
    assert_eq!(reason(&outcome), Some(&DeciderEscalation::InvalidOption));
    let outcome = decider(&["--choice", "3"], &report).decide(&packet()).await;
    assert_eq!(reason(&outcome), Some(&DeciderEscalation::InvalidOption));
}

// AC-113 (ORC-09/AC-9): ok false
#[tokio::test]
async fn a_provider_error_escalates_with_only_its_code() {
    let report = report_path();
    let outcome = decider(&["--error", "rate_limited"], &report)
        .decide(&packet())
        .await;
    assert_eq!(
        reason(&outcome),
        Some(&DeciderEscalation::ProviderError {
            code: "rate_limited".to_owned()
        })
    );
    let recorded = serde_json::to_string(&outcome).unwrap();
    assert!(
        !recorded.contains("STUB-PROVIDER-MESSAGE") && !recorded.contains("STUB-PROVIDER-DETAILS"),
        "{recorded}"
    );

    let outcome = decider(&["--error", "bad code <b>\u{1b}[31m"], &report)
        .decide(&packet())
        .await;
    assert_eq!(
        reason(&outcome),
        Some(&DeciderEscalation::ProviderError {
            code: "badcodeb31m".to_owned()
        })
    );
}

// AC-113 (ORC-09/AC-9): the child exits
#[tokio::test]
async fn a_child_that_exits_escalates_and_the_next_call_starts_a_new_one() {
    let report = report_path();
    let decider = decider(&["--exit-on-call"], &report);
    for _ in 0..2 {
        let outcome = decider.decide(&packet()).await;
        assert_eq!(
            reason(&outcome),
            Some(&DeciderEscalation::ChildExited),
            "{outcome:?}"
        );
    }
    assert_eq!(events(&report, "start").len(), 2);

    let missing = config::JevDecider {
        command: std::env::temp_dir().join("no-such-jev-command.exe"),
        args: vec![],
        timeout_secs: 5,
    };
    let outcome = JevStdioDecider::new(&missing).decide(&packet()).await;
    assert_eq!(reason(&outcome), Some(&DeciderEscalation::ChildExited));
}

// AC-113 (ORC-09/AC-9): timeout
#[tokio::test]
async fn a_call_past_timeout_secs_escalates_and_kills_the_child() {
    let report = report_path();
    let decider = JevStdioDecider::new(&settings(
        &["--choice", "1", "--delay-ms", "4000"],
        &report,
        1,
    ));
    let started = StdInstant::now();
    let outcome = decider.decide(&packet()).await;
    assert_eq!(reason(&outcome), Some(&DeciderEscalation::Timeout));
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "{:?}",
        started.elapsed()
    );
    // The slow child was killed: the next call starts another rather than waiting on it.
    let outcome = decider.decide(&packet()).await;
    assert_eq!(reason(&outcome), Some(&DeciderEscalation::Timeout));
    assert_eq!(events(&report, "start").len(), 2);
}

// AC-114 (ORC-09/AC-10)
#[tokio::test]
async fn the_design_fixture_gets_read_old_save_new() {
    let report = report_path();
    let fixture = fixture_path("design6_choice.json").display().to_string();
    let outcome = decider(&["--fixture", &fixture], &report)
        .decide(&design6_packet())
        .await;
    assert!(
        matches!(&outcome, DeciderOutcome::Choose { option_id, .. } if option_id == "read_old_save_new"),
        "{outcome:?}"
    );
}

// AC-115 (ORC-09/AC-11)
#[tokio::test]
async fn a_null_confidence_is_recorded_as_absent() {
    let report = report_path();
    let outcome = decider(&["--choice", "1", "--null-confidence"], &report)
        .decide(&packet())
        .await;
    let DeciderOutcome::Choose {
        option_id,
        confidence,
        stage,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!((option_id.as_str(), confidence), ("1", None));
    assert_eq!(stage.model.as_deref(), Some("stub-model"));

    let outcome = decider(&["--choice", "1"], &report).decide(&packet()).await;
    let DeciderOutcome::Choose {
        confidence, stage, ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(confidence, Some(0.875));
    assert_eq!(
        stage.usage,
        Some(Usage {
            input_tokens: 120,
            output_tokens: 4
        })
    );
}

#[tokio::test]
async fn an_envelope_sent_only_as_text_is_read_too() {
    let report = report_path();
    let outcome = decider(&["--choice", "2", "--text-only"], &report)
        .decide(&packet())
        .await;
    assert!(
        matches!(&outcome, DeciderOutcome::Choose { option_id, .. } if option_id == "2"),
        "{outcome:?}"
    );
}

#[test]
fn malformed_replies_escalate_as_protocol_errors() {
    let offered = ["1".to_owned()];
    let answer = |answer: Value| json!({"result": {"structuredContent": {"ok": true, "result": {"answers": {QUESTION_ID: answer}}}}});
    for reply in [
        json!({"error": {"code": -32602, "message": "bad"}}),
        json!({"result": {"isError": true, "content": []}}),
        json!({"result": {"content": [{"type": "text", "text": "not json"}]}}),
        json!({"result": {"structuredContent": {"result": {}}}}),
        answer(json!({"type": "choice"})),
        answer(json!({"type": "choice", "choice": "1", "confidence": 1.5})),
        answer(json!({"type": "choice", "choice": "1", "confidence": "high"})),
        json!({"result": {"structuredContent": {"ok": true, "result": {"answers": {"answer": {"choice": "1"}}}}}}),
    ] {
        assert_eq!(
            reason(&read_reply(&reply, &offered)),
            Some(&DeciderEscalation::Protocol),
            "{reply}"
        );
    }
}

// AC-116 (ORC-09/AC-12)
#[tokio::test]
async fn the_child_runs_the_command_and_args_of_the_jev_table() {
    let report = report_path();
    let table = settings(&["--choice", "1"], &report, 10);
    let outcome = JevStdioDecider::new(&table).decide(&packet()).await;
    assert!(
        matches!(outcome, DeciderOutcome::Choose { .. }),
        "{outcome:?}"
    );
    let starts = events(&report, "start");
    assert_eq!(starts.len(), 1, "the stub at table.command ran");
    assert_eq!(starts[0]["args"], json!(table.args));
}

fn parent_env() -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy().to_ascii_uppercase();
            !TOKEN_ENV.contains(&name.as_str()) && name != "JEV_TOKEN" && name != "UNLISTED_SECRET"
        })
        .collect();
    for (name, value) in [
        ("SYNTH_RC_TOKEN", SENTINEL),
        ("SYNTH_RC_TOKEN_FILE", SENTINEL),
        ("JEV_TOKEN", SENTINEL),
        ("UNLISTED_SECRET", SENTINEL),
    ] {
        env.push((name.into(), value.into()));
    }
    env
}

// AC-117 (ORC-09/AC-13)
#[tokio::test]
async fn the_child_gets_no_remote_control_token_and_only_listed_variables() {
    let report = report_path();
    let table = settings(&["--choice", "1"], &report, 10);
    JevStdioDecider::with_parent_env(&table, parent_env())
        .decide(&packet())
        .await;
    let start = &events(&report, "start")[0];
    assert_eq!(start["set"]["SYNTH_RC_TOKEN"], false);
    assert_eq!(start["set"]["SYNTH_RC_TOKEN_FILE"], false);
    assert_eq!(start["set"]["UNLISTED_SECRET"], false);
    assert_eq!(
        start["set"]["JEV_TOKEN"], true,
        "the provider key reaches the child"
    );
    for name in start["names"].as_array().unwrap() {
        let name = name.as_str().unwrap();
        assert!(
            CHILD_ENV.iter().any(|a| a.eq_ignore_ascii_case(name)),
            "{name} was passed"
        );
    }

    // The same through the real environment of this process.
    let report = report_path();
    decider(&["--choice", "1"], &report).decide(&packet()).await;
    let start = &events(&report, "start")[0];
    assert_eq!(start["set"]["SYNTH_RC_TOKEN"], false);
    assert_eq!(start["set"]["SYNTH_RC_TOKEN_FILE"], false);
}

// AC-118 (ORC-09/AC-14), for the decider: the provider key goes to the child and nowhere else.
#[tokio::test]
async fn a_provider_key_in_the_environment_stays_out_of_requests_outcomes_and_logs() {
    capture_logs();
    let report = report_path();
    let mut outcomes = vec![];
    for stub in [
        &["--choice", "1"][..],
        &["--error", "rate_limited"],
        &["--exit-on-call"],
    ] {
        let table = settings(stub, &report, 10);
        outcomes.push(
            JevStdioDecider::with_parent_env(&table, parent_env())
                .decide(&packet())
                .await,
        );
    }
    let missing = config::JevDecider {
        command: std::env::temp_dir().join("no-such-jev-command.exe"),
        args: vec![],
        timeout_secs: 5,
    };
    outcomes.push(
        JevStdioDecider::with_parent_env(&missing, parent_env())
            .decide(&packet())
            .await,
    );
    assert!(
        logs().contains("did not start"),
        "the failed start was logged: {}",
        logs()
    );

    let recorded = serde_json::to_string(&outcomes).unwrap();
    assert!(!recorded.contains(SENTINEL));
    assert!(!logs().contains(SENTINEL));
    for call in events(&report, "call") {
        assert!(!call["arguments"].to_string().contains(SENTINEL));
    }
}

// AC-119 (ORC-09/AC-15)
#[cfg(windows)]
#[tokio::test]
async fn the_child_has_no_console_window() {
    let report = report_path();
    decider(&["--choice", "1"], &report).decide(&packet()).await;
    let start = &events(&report, "start")[0];
    assert_eq!(start["console_window"], false);
    // Without the flag the child shares this process's console, or gets a visible one.
    assert!(start["console_processes"].as_u64().unwrap() <= 1, "{start}");
}
