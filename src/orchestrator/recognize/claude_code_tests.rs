use std::path::{Path, PathBuf};

use session_sharing_protocol::viewer::DownstreamMessage;

use super::{ADAPTER_ID, ClaudeCodeRecognizer};
use crate::hub::RunState;
use crate::orchestrator::observer::{Observer, ObserverOutput};
use crate::orchestrator::recognize::{
    OptionScope, PromptEvent, PromptKind, PromptTracker, RecognizedPrompt, Recognizer,
};
use crate::orchestrator::{OscSignal, ScreenSnapshot};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude_code")
        .join(name)
}

fn sidecar(name: &str) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(fixture(&format!("{name}.meta.json"))).unwrap())
        .unwrap()
}

/// The sidecar's options as (label, scope).
fn sidecar_options(name: &str) -> Vec<(String, OptionScope)> {
    let scope = |s: &str| match s {
        "once" => OptionScope::Once,
        "persistent" => OptionScope::Persistent,
        "reject" => OptionScope::Reject,
        "plain" => OptionScope::Plain,
        "free_text" => OptionScope::FreeText,
        other => panic!("unknown scope {other}"),
    };
    sidecar(name)["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            (
                o["label"].as_str().unwrap().to_owned(),
                scope(o["scope"].as_str().unwrap()),
            )
        })
        .collect()
}

struct Step {
    snapshot: ScreenSnapshot,
    run_state: RunState,
    signals: Vec<OscSignal>,
    prompt: Option<RecognizedPrompt>,
}

/// Replays a capture through the observer, as if every message were followed by a quiet period,
/// and runs the recognizer on every snapshot with the OSC signals seen since the tracker's last
/// \`Closed\`.
fn replay(name: &str) -> Vec<Step> {
    let recognizer = ClaudeCodeRecognizer::new();
    let mut observer = Observer::new();
    let mut tracker = PromptTracker::new();
    let mut signals = Vec::new();
    let mut steps = Vec::new();
    let text = std::fs::read_to_string(fixture(&format!("{name}.jsonl"))).unwrap();
    for line in text.lines() {
        let mut outputs = observer.handle(DownstreamMessage::from_json(line).unwrap());
        outputs.extend(observer.quiet());
        for output in outputs {
            match output {
                ObserverOutput::Osc { signal, .. } => signals.push(signal),
                ObserverOutput::Snapshot {
                    snapshot,
                    run_state,
                    ..
                } => {
                    let prompt = recognizer.recognize_in(&snapshot, run_state, &signals);
                    if let Some(PromptEvent::Closed { .. }) =
                        tracker.observe(&snapshot, prompt.as_ref())
                    {
                        signals.clear();
                    }
                    steps.push(Step {
                        snapshot,
                        run_state,
                        signals: signals.clone(),
                        prompt,
                    });
                }
                _ => {}
            }
        }
    }
    steps
}

fn labels(prompt: &RecognizedPrompt) -> Vec<(String, OptionScope)> {
    prompt
        .options
        .iter()
        .map(|o| (o.label.clone(), o.scope))
        .collect()
}

/// Checks a menu capture: recognized only on stable live snapshots, always with the sidecar's
/// options in order, numbered from 1, and gone once the menu was answered.
fn assert_menu_capture(name: &str, kind: PromptKind) -> Vec<Step> {
    let steps = replay(name);
    let expected = sidecar_options(name);
    let recognized: Vec<&Step> = steps.iter().filter(|s| s.prompt.is_some()).collect();
    assert!(!recognized.is_empty(), "{name}: never recognized");
    for step in &recognized {
        let prompt = step.prompt.as_ref().unwrap();
        assert!(step.snapshot.stable && !step.snapshot.replay, "{name}");
        assert_eq!(prompt.kind, kind, "{name}");
        assert_eq!(labels(prompt), expected, "{name}");
        let ordinals: Vec<u32> = prompt.options.iter().map(|o| o.ordinal).collect();
        assert_eq!(ordinals, (1..=expected.len() as u32).collect::<Vec<_>>());
        let highlighted = prompt.highlighted.expect("a highlighted option");
        assert!((1..=expected.len() as u32).contains(&highlighted), "{name}");
    }
    // The menu opens on option 1; the user may move the highlight before answering.
    assert_eq!(
        recognized[0].prompt.as_ref().unwrap().highlighted,
        Some(1),
        "{name}"
    );
    // Replayed snapshots show the menu in the attach captures, but are never recognized.
    assert!(
        steps
            .iter()
            .filter(|s| s.snapshot.replay)
            .all(|s| s.prompt.is_none())
    );
    // After the answer, nothing.
    let last = steps.iter().rposition(|s| s.prompt.is_some()).unwrap();
    assert!(
        steps[last + 1..].iter().any(|s| s.snapshot.stable),
        "{name}: no stable snapshot after the menu"
    );
    assert!(steps[last + 1..].iter().all(|s| s.prompt.is_none()));
    steps
}

/// A stable live snapshot on which the permission menu is recognized, with its run state.
fn permission_step() -> Step {
    replay("permission-share-first")
        .into_iter()
        .find(|s| s.prompt.is_some())
        .expect("recognized")
}

fn recognize(snapshot: &ScreenSnapshot) -> Option<RecognizedPrompt> {
    ClaudeCodeRecognizer::new().recognize_in(snapshot, RunState::Running, &[])
}

fn replace_row(snapshot: &mut ScreenSnapshot, from: &str, to: &str) {
    let row = snapshot
        .rows
        .iter_mut()
        .find(|row| row.contains(from))
        .unwrap_or_else(|| panic!("no row with {from:?}"));
    *row = row.replace(from, to);
}

// AC-63 (ORC-06/AC-1)
#[test]
fn permission_captures_are_recognized_with_the_sidecar_options_in_order() {
    assert_menu_capture("permission-share-first", PromptKind::Permission);
    let attach = assert_menu_capture("permission-attach", PromptKind::Permission);
    // The attach capture's menu was drawn at 94 columns, so the persistent label wraps.
    assert!(attach.iter().any(|s| {
        s.prompt.is_some()
            && s.snapshot
                .rows
                .iter()
                .any(|row| row.trim_end().ends_with("from this"))
    }));
}

// AC-64 (ORC-06/AC-2)
#[test]
fn ask_user_question_captures_are_recognized_as_choices_with_the_sidecar_options() {
    assert_menu_capture("question-share-first", PromptKind::Choice);
    assert_menu_capture("question-attach", PromptKind::Choice);
}

#[test]
fn the_question_is_the_line_above_the_options() {
    let steps = replay("question-attach");
    let prompt = steps.iter().find_map(|s| s.prompt.as_ref()).unwrap();
    assert_eq!(prompt.question, "Which report format do you want?");
    let prompt = permission_step().prompt.unwrap();
    assert_eq!(prompt.question, "Do you want to proceed?");
}

// AC-65 (ORC-06/AC-3)
#[test]
fn command_output_that_prints_numbered_lines_is_not_a_prompt() {
    let steps = replay("negative-numbered-output");
    assert!(
        steps
            .iter()
            .any(|s| s.snapshot.rows.iter().any(|r| r.contains("3. Cancel")))
    );
    assert!(steps.iter().all(|s| s.prompt.is_none()));
}

// AC-66 (ORC-06/AC-4)
#[test]
fn an_old_transcript_with_yes_no_text_is_not_a_prompt() {
    let steps = replay("negative-old-yes-no");
    assert!(
        steps
            .iter()
            .any(|s| s.snapshot.rows.iter().any(|r| r.contains("2. No")))
    );
    assert!(steps.iter().all(|s| s.prompt.is_none()));
    assert!(replay("idle").iter().all(|s| s.prompt.is_none()));
}

// AC-67 (ORC-06/AC-5)
#[test]
fn no_prompt_on_a_replayed_or_unstable_snapshot_or_while_idle() {
    let step = permission_step();
    let recognizer = ClaudeCodeRecognizer::new();
    assert_eq!(step.run_state, RunState::Running);
    assert!(
        recognizer
            .recognize_in(&step.snapshot, step.run_state, &[])
            .is_some()
    );
    assert!(
        recognizer
            .recognize_in(&step.snapshot, RunState::Unknown, &[])
            .is_some()
    );
    assert!(
        recognizer
            .recognize_in(&step.snapshot, RunState::Idle, &[])
            .is_none()
    );
    let mut replayed = step.snapshot.clone();
    replayed.replay = true;
    assert!(
        recognizer
            .recognize_in(&replayed, RunState::Running, &[])
            .is_none()
    );
    assert!(recognizer.recognize(&replayed, &[]).is_none());
    let mut unstable = step.snapshot.clone();
    unstable.stable = false;
    assert!(
        recognizer
            .recognize_in(&unstable, RunState::Running, &[])
            .is_none()
    );
    assert!(recognizer.recognize(&unstable, &[]).is_none());
}

// AC-68 (ORC-06/AC-11)
#[test]
fn a_permission_request_signal_supplies_the_operation() {
    let steps = replay("permission-share-first");
    let with_operation: Vec<&Step> = steps
        .iter()
        .filter(|s| s.prompt.as_ref().is_some_and(|p| p.operation.is_some()))
        .collect();
    assert!(!with_operation.is_empty());
    for step in with_operation {
        let signal = step
            .signals
            .iter()
            .rfind(|s| s.event == "permission_request")
            .unwrap();
        let operation = step.prompt.as_ref().unwrap().operation.as_ref().unwrap();
        assert_eq!(operation.tool_name, "PowerShell");
        assert_eq!(Some(&operation.tool_name), signal.tool_name.as_ref());
        assert_eq!(Some(&operation.tool_input), signal.tool_input.as_ref());
    }
    // An AskUserQuestion request corroborates the choice and becomes its operation.
    let question = replay("question-share-first");
    assert!(question.iter().any(|s| {
        s.prompt
            .as_ref()
            .and_then(|p| p.operation.as_ref())
            .is_some_and(|o| o.tool_name == "AskUserQuestion")
    }));
}

// AC-69 (ORC-06/AC-12)
#[test]
fn without_a_corroborating_signal_the_operation_is_empty() {
    // The attach captures carry no permission_request.
    for name in ["permission-attach", "question-attach"] {
        for step in replay(name).iter().filter(|s| s.prompt.is_some()) {
            assert!(step.prompt.as_ref().unwrap().operation.is_none(), "{name}");
        }
    }
    let steps = replay("permission-share-first");
    let request = steps
        .iter()
        .flat_map(|s| &s.signals)
        .find(|s| s.event == "permission_request")
        .unwrap()
        .clone();
    let snapshot = permission_step().snapshot;
    let recognizer = ClaudeCodeRecognizer::new();
    let with = |signals: &[OscSignal]| {
        recognizer
            .recognize_in(&snapshot, RunState::Running, signals)
            .unwrap()
            .operation
    };
    assert!(with(std::slice::from_ref(&request)).is_some());
    // A request already answered does not describe a later menu.
    let mut complete = request.clone();
    complete.event = "tool_complete".to_owned();
    complete.tool_input = None;
    assert!(with(&[request.clone(), complete]).is_none());
    // A request for the other kind of prompt does not corroborate this one.
    let mut question = request;
    question.tool_name = Some("AskUserQuestion".to_owned());
    assert!(with(&[question]).is_none());
}

// AC-70 (ORC-06/AC-13)
#[test]
fn the_persistent_option_is_classified_persistent_as_its_sidecar_says() {
    let prompt = permission_step().prompt.unwrap();
    let persistent: Vec<&str> = prompt
        .options
        .iter()
        .filter(|o| o.scope == OptionScope::Persistent)
        .map(|o| o.label.as_str())
        .collect();
    assert_eq!(persistent.len(), 1);
    assert!(persistent[0].starts_with("Yes, and always allow access to "));
}

#[test]
fn a_permission_option_with_an_unknown_label_is_not_recognized() {
    let mut snapshot = permission_step().snapshot;
    replace_row(&mut snapshot, "3. No", "3. Maybe");
    assert!(recognize(&snapshot).is_none());
}

// AC-71 (ORC-06/AC-14)
#[test]
fn the_adapter_reports_its_id_and_the_versions_its_captures_cover() {
    let recognizer = ClaudeCodeRecognizer::new();
    assert_eq!(recognizer.adapter_id(), ADAPTER_ID);
    assert_eq!(ADAPTER_ID, "claude_code");
    let mut versions: Vec<String> = std::fs::read_dir(fixture(""))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".meta.json"))
        .map(|p| {
            let meta: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
            meta["claude_code_version"].as_str().unwrap().to_owned()
        })
        .collect();
    versions.sort();
    versions.dedup();
    assert_eq!(recognizer.covered_versions(), versions.as_slice());
}

// Layout rules: each one is needed on its own.

#[test]
fn no_prompt_without_the_highlight_marker() {
    let mut snapshot = permission_step().snapshot;
    replace_row(&mut snapshot, "> 1. Yes", "  1. Yes");
    assert!(recognize(&snapshot).is_none());
}

#[test]
fn no_prompt_when_the_cursor_is_not_on_the_highlighted_option() {
    let mut snapshot = permission_step().snapshot;
    snapshot.cursor_row += 1;
    assert!(recognize(&snapshot).is_none());
}

#[test]
fn no_prompt_without_the_footer() {
    let mut snapshot = permission_step().snapshot;
    replace_row(&mut snapshot, "esc to cancel", "esc to interrupt");
    assert!(recognize(&snapshot).is_none());
}

#[test]
fn no_prompt_when_text_follows_the_footer() {
    let mut snapshot = permission_step().snapshot;
    let footer = snapshot
        .rows
        .iter()
        .position(|r| r.contains("esc to cancel"))
        .unwrap();
    snapshot.rows[footer + 1] = "more output".to_owned();
    assert!(recognize(&snapshot).is_none());
}

#[test]
fn no_prompt_without_the_top_rule() {
    let mut snapshot = permission_step().snapshot;
    let rule = snapshot
        .rows
        .iter()
        .position(|r| r.trim_start().starts_with("\u{2500}\u{2500}\u{2500}"))
        .unwrap();
    snapshot.rows[rule] = String::new();
    assert!(recognize(&snapshot).is_none());
}

#[test]
fn no_prompt_when_the_options_are_not_numbered_from_one_in_order() {
    let mut snapshot = permission_step().snapshot;
    replace_row(&mut snapshot, "3. No", "4. No");
    assert!(recognize(&snapshot).is_none());
}

#[test]
fn no_prompt_on_the_alternate_screen() {
    let mut snapshot = permission_step().snapshot;
    snapshot.alt_screen = true;
    assert!(recognize(&snapshot).is_none());
}

#[test]
fn the_highlight_is_cosmetic_and_follows_the_cursor() {
    let mut snapshot = permission_step().snapshot;
    replace_row(&mut snapshot, "> 1. Yes", "  1. Yes");
    replace_row(&mut snapshot, "  3. No", "> 3. No");
    snapshot.cursor_row = snapshot
        .rows
        .iter()
        .position(|r| r.contains("> 3. No"))
        .unwrap();
    let prompt = recognize(&snapshot).unwrap();
    assert_eq!(prompt.highlighted, Some(3));
    assert_eq!(labels(&prompt), sidecar_options("permission-share-first"));
}
