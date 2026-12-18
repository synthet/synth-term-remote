//! Claude Code menu recognizer (ORC-06.2).
//!
//! Every layout rule comes from the ORC-03.2 captures in `tests/fixtures/claude_code/` (Claude
//! Code 2.1.352 on Windows), and a menu is reported only when all of them hold:
//!
//! - the snapshot is stable and live, not on the alternate screen, and the run state is not
//!   `Idle` ([`ClaudeCodeRecognizer::recognize_in`]);
//! - the last non-blank row is the footer, which ends in `esc to cancel`. A permission menu's
//!   footer starts `tab to amend`, an AskUserQuestion menu's has `enter to select`;
//! - above the footer and its blank rows is one block of rows: the question, then options
//!   `N. label` numbered from 1 in order;
//! - exactly one option carries the `>` highlight marker, and the cursor rests on its row;
//! - a rule of `─` sits somewhere above the question.
//!
//! Other rows in the option block continue the option above them. In a permission menu they are
//! its label wrapped at the terminal width; in an AskUserQuestion menu they are the option's
//! description, which is not part of the label.
//!
//! Option scopes follow the capture sidecars. A permission option whose label matches none of them
//! makes the whole menu unrecognized, so an unknown option never gets a guessed scope.

use super::{
    OperationDetails, OptionScope, PromptKind, PromptOption, RecognizedPrompt, Recognizer,
};
use crate::hub::RunState;
use crate::orchestrator::{OscSignal, ScreenSnapshot};

pub const ADAPTER_ID: &str = "claude_code";
/// The Claude Code versions of the captures.
pub const COVERED_VERSIONS: [&str; 1] = ["2.1.352"];

const FOOTER_END: &str = "esc to cancel";
const PERMISSION_FOOTER: &str = "tab to amend";
const CHOICE_FOOTER: &str = "enter to select";
const HIGHLIGHT: &str = "> ";
const RULE: &str = "\u{2500}\u{2500}\u{2500}";
const ASK_USER_QUESTION: &str = "AskUserQuestion";

pub struct ClaudeCodeRecognizer {
    versions: Vec<String>,
}

impl Default for ClaudeCodeRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCodeRecognizer {
    pub fn new() -> Self {
        Self {
            versions: COVERED_VERSIONS.iter().map(|v| (*v).to_owned()).collect(),
        }
    }

    /// [`Recognizer::recognize`] with the session's run state: no prompt while it is `Idle`. The
    /// trait has no run state, so callers that hold one use this. `osc` holds the signals since
    /// the tracker's last `Closed`, oldest first.
    pub fn recognize_in(
        &self,
        snapshot: &ScreenSnapshot,
        run_state: RunState,
        osc: &[OscSignal],
    ) -> Option<RecognizedPrompt> {
        if run_state == RunState::Idle {
            return None;
        }
        self.recognize(snapshot, osc)
    }
}

impl Recognizer for ClaudeCodeRecognizer {
    fn adapter_id(&self) -> &str {
        ADAPTER_ID
    }

    fn covered_versions(&self) -> &[String] {
        &self.versions
    }

    fn recognize(&self, snapshot: &ScreenSnapshot, osc: &[OscSignal]) -> Option<RecognizedPrompt> {
        if !snapshot.stable || snapshot.replay || snapshot.alt_screen {
            return None;
        }
        let rows: Vec<&str> = snapshot.rows.iter().map(|r| r.trim_end()).collect();
        let footer = rows.iter().rposition(|r| !r.is_empty())?;
        let footer_text = rows[footer];
        if !footer_text.ends_with(FOOTER_END) {
            return None;
        }
        let kind = if footer_text.trim_start().starts_with(PERMISSION_FOOTER) {
            PromptKind::Permission
        } else if footer_text.contains(CHOICE_FOOTER) {
            PromptKind::Choice
        } else {
            return None;
        };

        let end = rows[..footer].iter().rposition(|r| !r.is_empty())?;
        let start = rows[..=end]
            .iter()
            .rposition(|r| r.is_empty())
            .map_or(0, |blank| blank + 1);
        if !rows[..start]
            .iter()
            .any(|r| r.trim_start().starts_with(RULE))
        {
            return None;
        }
        let question = rows[start].trim();
        if option_row(question).is_some() {
            return None;
        }

        let mut options: Vec<PromptOption> = Vec::new();
        let mut highlighted = None;
        for (index, row) in rows.iter().enumerate().take(end + 1).skip(start + 1) {
            match option_row(row) {
                Some((marked, ordinal, label)) => {
                    if ordinal as usize != options.len() + 1 {
                        return None;
                    }
                    if marked {
                        if highlighted.is_some() || snapshot.cursor_row != index {
                            return None;
                        }
                        highlighted = Some(ordinal);
                    }
                    options.push(PromptOption {
                        ordinal,
                        label: label.to_owned(),
                        scope: OptionScope::Plain,
                    });
                }
                // The first row after the question must be option 1.
                None if options.is_empty() => return None,
                None if kind == PromptKind::Permission => {
                    let last = options.last_mut()?;
                    last.label.push(' ');
                    last.label.push_str(row.trim());
                }
                None => {}
            }
        }
        if options.len() < 2 || highlighted.is_none() {
            return None;
        }
        for option in &mut options {
            option.scope = scope(kind, &option.label)?;
        }

        Some(RecognizedPrompt {
            kind,
            question: question.to_owned(),
            options,
            highlighted,
            operation: operation(kind, osc),
        })
    }
}

/// `[> ]N. label`: whether it carries the highlight marker, its number and its label.
fn option_row(row: &str) -> Option<(bool, u32, &str)> {
    let text = row.trim_start();
    let (marked, text) = match text.strip_prefix(HIGHLIGHT) {
        Some(rest) => (true, rest.trim_start()),
        None => (false, text),
    };
    let digits = text.find(|c: char| !c.is_ascii_digit())?;
    let ordinal = text[..digits].parse().ok()?;
    let label = text[digits..].strip_prefix(". ")?.trim();
    (!label.is_empty()).then_some((marked, ordinal, label))
}

/// Scopes as the capture sidecars record them.
fn scope(kind: PromptKind, label: &str) -> Option<OptionScope> {
    match kind {
        PromptKind::Permission => match label {
            "Yes" => Some(OptionScope::Once),
            "No" => Some(OptionScope::Reject),
            _ if label.starts_with("Yes, and always allow ") => Some(OptionScope::Persistent),
            _ => None,
        },
        PromptKind::Choice if label == "Type something else" => Some(OptionScope::FreeText),
        PromptKind::Choice => Some(OptionScope::Plain),
    }
}

/// The operation from the latest signal, when it is a request for this kind of prompt. Any later
/// signal (`tool_complete`, `stop`, ...) means the request was answered. Claude Code sends
/// AskUserQuestion as a `permission_request` for that tool.
fn operation(kind: PromptKind, osc: &[OscSignal]) -> Option<OperationDetails> {
    let signal = osc.last()?;
    let tool_name = signal.tool_name.as_ref()?;
    let signal_kind = match signal.event.as_str() {
        "permission_request" if tool_name == ASK_USER_QUESTION => PromptKind::Choice,
        "permission_request" => PromptKind::Permission,
        "question_asked" => PromptKind::Choice,
        _ => return None,
    };
    if signal_kind != kind {
        return None;
    }
    Some(OperationDetails {
        tool_name: tool_name.clone(),
        tool_input: signal.tool_input.clone()?,
    })
}

#[cfg(test)]
#[path = "claude_code_tests.rs"]
mod tests;
