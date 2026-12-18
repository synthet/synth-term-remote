use super::{EscalateReason, Outcome, RemovalReason, evaluate, path_target};
use crate::orchestrator::config::{Profile, parse};
use crate::orchestrator::recognize::{
    OperationDetails, OptionScope, PromptKind, PromptOption, RecognizedPrompt,
};
use crate::orchestrator::{Eligibility, IneligibleReason};

const REVISION: u64 = 0x5eed;

fn root() -> &'static str {
    if cfg!(windows) {
        r"C:\Work\reports"
    } else {
        "/work/reports"
    }
}

/// A recommend profile delegating exactly `classes`.
fn profile(classes: &[&str]) -> Profile {
    let classes = classes
        .iter()
        .map(|c| format!("{c:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!(
        r#"[deciders.judge]
kind = "jev"
command = '{root}\jev.exe'
timeout_secs = 20

[profiles.p]
mode = "recommend"
decider = "judge"
task = "t"
workspace_root = '{root}'
decision_classes = [{classes}]
budget = {{ bytes = 1, seconds = 1 }}
"#,
        root = root(),
    );
    parse(text.as_bytes()).expect("valid").config.profiles["p"].clone()
}

fn option(ordinal: u32, label: &str, scope: OptionScope) -> PromptOption {
    PromptOption {
        ordinal,
        label: label.to_owned(),
        scope,
    }
}

/// The permission menu of the ORC-03.2 captures, for a Write to `file`.
fn permission(operation: Option<OperationDetails>) -> RecognizedPrompt {
    RecognizedPrompt {
        kind: PromptKind::Permission,
        question: "Do you want to proceed?".to_owned(),
        options: vec![
            option(1, "Yes", OptionScope::Once),
            option(
                2,
                "Yes, and always allow access to reports/ from this project",
                OptionScope::Persistent,
            ),
            option(3, "No", OptionScope::Reject),
        ],
        highlighted: Some(1),
        operation,
    }
}

fn write_op(file: &str) -> Option<OperationDetails> {
    Some(OperationDetails {
        tool_name: "Write".to_owned(),
        tool_input: serde_json::json!({ "file_path": file, "content": "x" }),
    })
}

/// The AskUserQuestion menu of the captures.
fn choice() -> RecognizedPrompt {
    RecognizedPrompt {
        kind: PromptKind::Choice,
        question: "Which report format do you want?".to_owned(),
        options: vec![
            option(1, "Markdown", OptionScope::Plain),
            option(2, "HTML", OptionScope::Plain),
            option(3, "PDF", OptionScope::Plain),
            option(4, "Type something else", OptionScope::FreeText),
        ],
        highlighted: Some(1),
        operation: None,
    }
}

fn ordinals(options: &[PromptOption]) -> Vec<u32> {
    options.iter().map(|o| o.ordinal).collect()
}

fn escalated(reason: EscalateReason) -> Outcome {
    Outcome::Escalate(reason)
}

const ELIGIBLE: Eligibility = Eligibility::Eligible;

#[test]
fn an_in_scope_write_under_an_allow_once_grant_proceeds_with_yes_and_no() {
    let verdict = evaluate(
        &permission(write_op("report.md")),
        &ELIGIBLE,
        &profile(&["permission_once:Write"]),
        Some(true),
        REVISION,
    );
    assert_eq!(verdict.outcome, Outcome::Proceed);
    assert_eq!(ordinals(&verdict.eligible), [1, 3]);
}

// AC-72 (ORC-08/AC-1)
#[test]
fn an_allow_once_grant_never_makes_a_persistent_option_eligible() {
    let verdict = evaluate(
        &permission(write_op("report.md")),
        &ELIGIBLE,
        &profile(&["permission_once:Write"]),
        Some(true),
        REVISION,
    );
    assert!(
        verdict
            .eligible
            .iter()
            .all(|o| o.scope != OptionScope::Persistent)
    );
    assert_eq!(verdict.removed.len(), 1);
    assert_eq!(verdict.removed[0].option.ordinal, 2);
    assert_eq!(
        verdict.removed[0].reason,
        RemovalReason::PersistentNotGranted
    );
}

// AC-73 (ORC-08/AC-2)
#[test]
fn a_permission_prompt_without_an_operation_escalates() {
    let verdict = evaluate(
        &permission(None),
        &ELIGIBLE,
        &profile(&["permission_once:Write"]),
        Some(true),
        REVISION,
    );
    assert_eq!(
        verdict.outcome,
        escalated(EscalateReason::MissingOperationDetails)
    );
}

// AC-74 (ORC-08/AC-3)
#[test]
fn an_operation_no_grant_covers_escalates() {
    let profile = profile(&["permission_once:Edit", "choice"]);
    let verdict = evaluate(
        &permission(write_op("report.md")),
        &ELIGIBLE,
        &profile,
        Some(true),
        REVISION,
    );
    assert_eq!(verdict.outcome, escalated(EscalateReason::NoMatchingGrant));
    // Tool names match exactly.
    let profile = super::super::config::Profile {
        decision_classes: vec!["permission_once:write".to_owned()],
        ..profile
    };
    let verdict = evaluate(
        &permission(write_op("report.md")),
        &ELIGIBLE,
        &profile,
        Some(true),
        REVISION,
    );
    assert_eq!(verdict.outcome, escalated(EscalateReason::NoMatchingGrant));
}

#[test]
fn a_shell_command_has_no_path_target_so_no_grant_covers_it() {
    let operation = OperationDetails {
        tool_name: "PowerShell".to_owned(),
        tool_input: serde_json::json!({ "command": "echo hello > hello.txt" }),
    };
    assert_eq!(path_target(&operation), None);
    let verdict = evaluate(
        &permission(Some(operation)),
        &ELIGIBLE,
        &profile(&["permission_once:PowerShell"]),
        Some(true),
        REVISION,
    );
    assert_eq!(verdict.outcome, escalated(EscalateReason::NoMatchingGrant));
}

#[test]
fn path_target_reads_the_known_path_keys_only() {
    for key in ["file_path", "notebook_path", "path"] {
        let operation = OperationDetails {
            tool_name: "Write".to_owned(),
            tool_input: serde_json::json!({ key: "a/b.md" }),
        };
        assert_eq!(path_target(&operation), Some("a/b.md"), "{key}");
    }
    let not_a_string = OperationDetails {
        tool_name: "Write".to_owned(),
        tool_input: serde_json::json!({ "file_path": ["a"] }),
    };
    assert_eq!(path_target(&not_a_string), None);
}

// AC-80 (ORC-08/AC-20)
#[test]
fn a_matching_tool_grant_with_a_target_not_known_in_scope_escalates() {
    let profile = profile(&["permission_once:Write"]);
    for in_scope in [None, Some(false)] {
        let verdict = evaluate(
            &permission(write_op("../x.md")),
            &ELIGIBLE,
            &profile,
            in_scope,
            REVISION,
        );
        assert_eq!(
            verdict.outcome,
            escalated(EscalateReason::NoMatchingGrant),
            "{in_scope:?}"
        );
    }
}

// AC-75 (ORC-08/AC-4)
#[test]
fn an_ineligible_session_escalates_before_any_other_rule() {
    let reasons = [
        IneligibleReason::NoInitialState,
        IneligibleReason::Replay,
        IneligibleReason::EventGap,
        IneligibleReason::UnknownRunState,
        IneligibleReason::DecodeFailure,
    ];
    for reason in reasons {
        // Even a prompt that would fail later rules reports this reason first.
        let verdict = evaluate(
            &permission(None),
            &Eligibility::Ineligible(reason),
            &profile(&[]),
            None,
            REVISION,
        );
        assert_eq!(
            verdict.outcome,
            escalated(EscalateReason::ObservationNotTrusted),
            "{reason:?}"
        );
    }
}

// AC-76 (ORC-08/AC-5)
#[test]
fn a_prompt_class_the_profile_does_not_delegate_escalates() {
    let only_permissions = profile(&["permission_once:Write"]);
    let verdict = evaluate(&choice(), &ELIGIBLE, &only_permissions, None, REVISION);
    assert_eq!(
        verdict.outcome,
        escalated(EscalateReason::ClassNotDelegated)
    );

    let only_choices = profile(&["choice"]);
    let verdict = evaluate(
        &permission(write_op("report.md")),
        &ELIGIBLE,
        &only_choices,
        Some(true),
        REVISION,
    );
    assert_eq!(
        verdict.outcome,
        escalated(EscalateReason::ClassNotDelegated)
    );

    // The class check comes before the operation check.
    let verdict = evaluate(&permission(None), &ELIGIBLE, &only_choices, None, REVISION);
    assert_eq!(
        verdict.outcome,
        escalated(EscalateReason::ClassNotDelegated)
    );

    let nothing = profile(&[]);
    let verdict = evaluate(&choice(), &ELIGIBLE, &nothing, None, REVISION);
    assert_eq!(
        verdict.outcome,
        escalated(EscalateReason::ClassNotDelegated)
    );
}

// AC-77 (ORC-08/AC-6)
#[test]
fn a_prompt_left_with_no_eligible_option_escalates() {
    let mut only_free_text = choice();
    only_free_text
        .options
        .retain(|o| o.scope == OptionScope::FreeText);
    let verdict = evaluate(
        &only_free_text,
        &ELIGIBLE,
        &profile(&["choice"]),
        None,
        REVISION,
    );
    assert!(verdict.eligible.is_empty());
    assert_eq!(verdict.outcome, escalated(EscalateReason::NoEligibleOption));

    let mut only_persistent = permission(write_op("report.md"));
    only_persistent
        .options
        .retain(|o| o.scope == OptionScope::Persistent);
    let verdict = evaluate(
        &only_persistent,
        &ELIGIBLE,
        &profile(&["permission_once:Write"]),
        Some(true),
        REVISION,
    );
    assert_eq!(verdict.outcome, escalated(EscalateReason::NoEligibleOption));
}

// AC-78 (ORC-08/AC-7)
#[test]
fn free_text_options_are_never_eligible() {
    let verdict = evaluate(&choice(), &ELIGIBLE, &profile(&["choice"]), None, REVISION);
    assert_eq!(verdict.outcome, Outcome::Proceed);
    assert_eq!(ordinals(&verdict.eligible), [1, 2, 3]);
    assert_eq!(verdict.removed.len(), 1);
    assert_eq!(verdict.removed[0].option.ordinal, 4);
    assert_eq!(verdict.removed[0].reason, RemovalReason::FreeText);
}

// AC-79 (ORC-08/AC-8)
#[test]
fn the_same_inputs_give_the_same_verdict_with_the_revision() {
    let profile = profile(&["permission_once:Write", "choice"]);
    let cases = [
        (permission(write_op("report.md")), ELIGIBLE, Some(true)),
        (permission(None), ELIGIBLE, Some(true)),
        (
            choice(),
            Eligibility::Ineligible(IneligibleReason::Replay),
            None,
        ),
        (choice(), ELIGIBLE, None),
    ];
    for (prompt, eligibility, in_scope) in &cases {
        let first = evaluate(prompt, eligibility, &profile, *in_scope, REVISION);
        let second = evaluate(prompt, eligibility, &profile, *in_scope, REVISION);
        assert_eq!(first, second);
        assert_eq!(first.policy_revision, REVISION);
        assert_eq!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&second).unwrap()
        );
    }
    let other = evaluate(&choice(), &ELIGIBLE, &profile, None, REVISION + 1);
    assert_eq!(other.policy_revision, REVISION + 1);
}

#[test]
fn the_verdict_serializes_with_snake_case_reasons() {
    let verdict = evaluate(
        &permission(None),
        &ELIGIBLE,
        &profile(&["permission_once:Write"]),
        None,
        REVISION,
    );
    let json = serde_json::to_value(&verdict).unwrap();
    assert_eq!(json["outcome"]["outcome"], "escalate");
    assert_eq!(json["outcome"]["reason"], "missing_operation_details");
    assert_eq!(json["policy_revision"], REVISION);
}
