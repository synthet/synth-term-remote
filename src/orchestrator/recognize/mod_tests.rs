use super::*;

fn snapshot(stable: bool, replay: bool) -> ScreenSnapshot {
    ScreenSnapshot {
        rows: vec!["Do you want to proceed?".to_owned()],
        cursor_row: 0,
        cursor_col: 0,
        alt_screen: false,
        num_rows: 40,
        num_cols: 120,
        last_event_no: Some(7),
        replay,
        stable,
    }
}

fn live() -> ScreenSnapshot {
    snapshot(true, false)
}

fn option(ordinal: u32, label: &str, scope: OptionScope) -> PromptOption {
    PromptOption {
        ordinal,
        label: label.to_owned(),
        scope,
    }
}

/// A synthetic permission prompt (tracker tests only; recognizer tests use captures).
fn permission() -> RecognizedPrompt {
    RecognizedPrompt {
        kind: PromptKind::Permission,
        question: "Do you want to proceed?".to_owned(),
        options: vec![
            option(1, "Yes", OptionScope::Once),
            option(2, "Yes, and don't ask again", OptionScope::Persistent),
            option(3, "No", OptionScope::Reject),
        ],
        highlighted: Some(1),
        operation: Some(OperationDetails {
            tool_name: "Bash".to_owned(),
            tool_input: serde_json::json!({ "command": "cargo test" }),
        }),
    }
}

fn opened(tracker: &mut PromptTracker, prompt: &RecognizedPrompt) -> PromptId {
    match tracker.observe(&live(), Some(prompt)) {
        Some(PromptEvent::Opened {
            prompt_id,
            generation: 1,
        }) => prompt_id,
        other => panic!("expected Opened at generation 1, got {other:?}"),
    }
}

#[test]
fn cosmetic_redraws_keep_one_prompt_id_and_generation() {
    let mut tracker = PromptTracker::new();
    let prompt = permission();
    let id = opened(&mut tracker, &prompt);
    for n in 0..20u32 {
        let mut redraw = prompt.clone();
        redraw.highlighted = Some(n % 3 + 1);
        redraw.question = format!("  Do you   want to\tproceed? {}", " ".repeat(n as usize));
        redraw.options[0].label = format!(" Yes{}", " ".repeat(n as usize % 2));
        assert_eq!(tracker.observe(&live(), Some(&redraw)), None, "redraw {n}");
    }
    assert_eq!(tracker.current(), Some((id, 1)));
}

#[test]
fn material_changes_bump_the_generation_and_keep_the_prompt_id() {
    let mut tracker = PromptTracker::new();
    let base = permission();
    let id = opened(&mut tracker, &base);

    let mut label = base.clone();
    label.options[2].label = "No, and tell Claude what to do".to_owned();
    let mut order = label.clone();
    order.options.swap(0, 1);
    let mut question = order.clone();
    question.question = "Allow this edit?".to_owned();
    let mut kind = question.clone();
    kind.kind = PromptKind::Choice;
    let mut operation = kind.clone();
    operation.operation = Some(OperationDetails {
        tool_name: "Bash".to_owned(),
        tool_input: serde_json::json!({ "command": "cargo build" }),
    });

    for (expected, changed) in (2..).zip([label, order, question, kind, operation]) {
        assert_eq!(
            tracker.observe(&live(), Some(&changed)),
            Some(PromptEvent::Updated {
                prompt_id: id,
                generation: expected
            })
        );
    }
    assert_eq!(tracker.current(), Some((id, 6)));
}

#[test]
fn a_menu_gone_from_a_stable_live_snapshot_closes() {
    let mut tracker = PromptTracker::new();
    let id = opened(&mut tracker, &permission());
    assert_eq!(
        tracker.observe(&live(), None),
        Some(PromptEvent::Closed { prompt_id: id })
    );
    assert_eq!(tracker.current(), None);
    assert_eq!(tracker.observe(&live(), None), None);
}

#[test]
fn a_replayed_or_unstable_snapshot_without_the_menu_does_not_close_it() {
    let mut tracker = PromptTracker::new();
    let id = opened(&mut tracker, &permission());
    assert_eq!(tracker.observe(&snapshot(false, false), None), None);
    assert_eq!(tracker.observe(&snapshot(true, true), None), None);
    assert_eq!(tracker.current(), Some((id, 1)));
}

#[test]
fn a_menu_after_a_closed_one_gets_a_new_prompt_id() {
    let mut tracker = PromptTracker::new();
    let prompt = permission();
    let first = opened(&mut tracker, &prompt);
    tracker.observe(&live(), None);
    let second = opened(&mut tracker, &prompt);
    assert_ne!(first, second);
}

#[test]
fn identical_menus_in_two_sessions_get_different_prompt_ids() {
    let prompt = permission();
    let a = opened(&mut PromptTracker::new(), &prompt);
    let b = opened(&mut PromptTracker::new(), &prompt);
    assert_ne!(a, b);
}

struct Fixed(Option<RecognizedPrompt>, Vec<String>);

impl Recognizer for Fixed {
    fn adapter_id(&self) -> &str {
        "fixed"
    }
    fn covered_versions(&self) -> &[String] {
        &self.1
    }
    fn recognize(&self, _: &ScreenSnapshot, _: &[OscSignal]) -> Option<RecognizedPrompt> {
        self.0.clone()
    }
}

#[test]
fn a_recognizer_feeds_the_tracker_through_the_trait() {
    let recognizer: &dyn Recognizer = &Fixed(Some(permission()), vec!["2.1.0".to_owned()]);
    assert_eq!(recognizer.adapter_id(), "fixed");
    assert_eq!(recognizer.covered_versions(), ["2.1.0".to_owned()]);
    let mut tracker = PromptTracker::new();
    let recognized = recognizer.recognize(&live(), &[]);
    assert!(matches!(
        tracker.observe(&live(), recognized.as_ref()),
        Some(PromptEvent::Opened { generation: 1, .. })
    ));
}
