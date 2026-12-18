//! Decision policy (ORC-08.1): which options of a recognized prompt may be answered on the owner's
//! behalf, or why the prompt goes to the owner instead.
//!
//! [`evaluate`] is a pure function: no I/O, clock or randomness, so the same inputs give the same
//! verdict. The caller computes `target_in_scope` with ORC-09.1's canonical-root resolver for the
//! operation's [`path_target`]. The rules run in order and the first match wins:
//!
//! 1. the session is ineligible: `Escalate(observation_not_trusted)`;
//! 2. the profile does not delegate the prompt's class: `Escalate(class_not_delegated)`;
//! 3. a `Permission` prompt has no `operation`: `Escalate(missing_operation_details)`;
//! 4. no grant covers the operation's tool and target: `Escalate(no_matching_grant)`;
//! 5. nothing is left after removing `FreeText` and `Persistent` options:
//!    `Escalate(no_eligible_option)`.
//!
//! Decision classes in a profile's `decision_classes`:
//!
//! - `choice` delegates `Choice` prompts.
//! - `permission_once:<tool_name>` is an allow-once grant for that exact tool name. It covers an
//!   operation only when its `tool_input` names a path target and `target_in_scope` is
//!   `Some(true)`. A shell command has no path target, so no grant covers it.
//!
//! There is no persistent grant class, so a `Persistent` option is never eligible. Unknown class
//! names grant nothing. The eligible and removed options are reported on every verdict, so the
//! journal can record them even when the prompt escalates.

use serde::Serialize;

use super::Eligibility;
use super::config::Profile;
use super::recognize::{OperationDetails, OptionScope, PromptKind, PromptOption, RecognizedPrompt};

pub const CHOICE_CLASS: &str = "choice";
pub const PERMISSION_ONCE_PREFIX: &str = "permission_once:";
pub const PATH_TARGET_KEYS: [&str; 3] = ["file_path", "notebook_path", "path"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EscalateReason {
    ObservationNotTrusted,
    ClassNotDelegated,
    MissingOperationDetails,
    NoMatchingGrant,
    NoEligibleOption,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", content = "reason", rename_all = "snake_case")]
pub enum Outcome {
    Proceed,
    Escalate(EscalateReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemovalReason {
    FreeText,
    PersistentNotGranted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RemovedOption {
    pub option: PromptOption,
    pub reason: RemovalReason,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PolicyVerdict {
    pub outcome: Outcome,
    pub eligible: Vec<PromptOption>,
    pub removed: Vec<RemovedOption>,
    pub policy_revision: u64,
}

/// The path an operation acts on, from the first of [`PATH_TARGET_KEYS`] that holds a string.
pub fn path_target(operation: &OperationDetails) -> Option<&str> {
    PATH_TARGET_KEYS
        .iter()
        .find_map(|key| operation.tool_input.get(key))
        .and_then(serde_json::Value::as_str)
}

pub fn evaluate(
    prompt: &RecognizedPrompt,
    eligibility: &Eligibility,
    profile: &Profile,
    target_in_scope: Option<bool>,
    policy_revision: u64,
) -> PolicyVerdict {
    let mut eligible = Vec::new();
    let mut removed = Vec::new();
    for option in &prompt.options {
        let reason = match option.scope {
            OptionScope::FreeText => Some(RemovalReason::FreeText),
            OptionScope::Persistent => Some(RemovalReason::PersistentNotGranted),
            OptionScope::Once | OptionScope::Reject | OptionScope::Plain => None,
        };
        match reason {
            Some(reason) => removed.push(RemovedOption {
                option: option.clone(),
                reason,
            }),
            None => eligible.push(option.clone()),
        }
    }
    let outcome = match escalation(prompt, eligibility, profile, target_in_scope, &eligible) {
        Some(reason) => Outcome::Escalate(reason),
        None => Outcome::Proceed,
    };
    PolicyVerdict {
        outcome,
        eligible,
        removed,
        policy_revision,
    }
}

fn escalation(
    prompt: &RecognizedPrompt,
    eligibility: &Eligibility,
    profile: &Profile,
    target_in_scope: Option<bool>,
    eligible: &[PromptOption],
) -> Option<EscalateReason> {
    if *eligibility != Eligibility::Eligible {
        return Some(EscalateReason::ObservationNotTrusted);
    }
    let classes = &profile.decision_classes;
    let granted_tools = || {
        classes
            .iter()
            .filter_map(|class| class.strip_prefix(PERMISSION_ONCE_PREFIX))
            .filter(|tool| !tool.is_empty())
    };
    match prompt.kind {
        PromptKind::Choice if !classes.iter().any(|class| class == CHOICE_CLASS) => {
            return Some(EscalateReason::ClassNotDelegated);
        }
        PromptKind::Choice => {}
        PromptKind::Permission => {
            if granted_tools().next().is_none() {
                return Some(EscalateReason::ClassNotDelegated);
            }
            let Some(operation) = &prompt.operation else {
                return Some(EscalateReason::MissingOperationDetails);
            };
            let covered = granted_tools().any(|tool| tool == operation.tool_name)
                && path_target(operation).is_some()
                && target_in_scope == Some(true);
            if !covered {
                return Some(EscalateReason::NoMatchingGrant);
            }
        }
    }
    if eligible.is_empty() {
        return Some(EscalateReason::NoEligibleOption);
    }
    None
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
