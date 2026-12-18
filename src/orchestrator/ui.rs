//! Portable model of the tray's orchestrator UI (ORC-11.1): the session rows, the Enroll entries,
//! the action behind a menu choice and the balloon texts. Pure functions over what
//! [`OrchestratorHandle`] reports; `src/tray/app.rs` renders them (ORC-11.2).
//!
//! Hosts, folders, questions and option labels come from other machines and terminal output. They
//! are shown on one line, without control or text-direction characters.

use std::time::SystemTime;

use session_sharing_protocol::common::SessionId;

use super::OrchestratorHandle;
use super::config::Mode;
use super::decision::{PendingReason, PromptView, Status};
use super::jev::DeciderEscalation;
use super::policy::EscalateReason;
use super::supervisor::{EnrolledView, Notice, SessionView};

/// UTF-16 units of a question or an option label before it is cut.
pub const MAX_QUESTION: usize = 120;
/// UTF-16 units the Windows shell takes for a balloon title (`szInfoTitle`), without the NUL.
pub const MAX_BALLOON_TITLE: usize = 63;
/// UTF-16 units the Windows shell takes for a balloon text (`szInfo`), without the NUL.
pub const MAX_BALLOON_TEXT: usize = 255;

/// Shown where a row has nothing to say.
const NONE: &str = "-";

/// One session as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowText {
    /// What an action on this row targets. Capture it when the context menu opens.
    pub session_id: SessionId,
    pub host: String,
    pub folder: String,
    pub task: String,
    pub mode: String,
    pub status: String,
    pub question: String,
    /// How long the question has been open.
    pub age: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub label: String,
    pub choice: MenuChoice,
}

/// An item of a row's context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuChoice {
    /// The profile to enroll under.
    Enroll(String),
    Unenroll,
    TakeOver,
    Resume,
}

/// What the tray asks the orchestrator to do. A session is named only by its id, never by title,
/// folder or position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiAction {
    Enroll {
        session_id: SessionId,
        profile: String,
    },
    Unenroll {
        session_id: SessionId,
    },
    TakeOver {
        session_id: SessionId,
    },
    Resume {
        session_id: SessionId,
    },
    /// From the tray menu, which belongs to no row.
    ReloadConfig,
}

/// One row per live session, in the snapshot's order.
pub fn rows(sessions: &[SessionView], now: SystemTime) -> Vec<RowText> {
    sessions.iter().map(|session| row(session, now)).collect()
}

fn row(session: &SessionView, now: SystemTime) -> RowText {
    let enrolled = session.enrolled.as_ref();
    let prompt = enrolled.and_then(|enrolled| enrolled.prompt.as_ref());
    let text = |value: Option<&str>| {
        value
            .map(one_line)
            .filter(|line| !line.is_empty())
            .unwrap_or_else(|| NONE.to_owned())
    };
    RowText {
        session_id: session.session_id,
        host: text(session.host.as_deref()),
        folder: text(session.pwd.as_deref()),
        task: text(enrolled.map(|enrolled| enrolled.task.as_str())),
        mode: enrolled
            .map_or(NONE, |enrolled| mode_name(enrolled.mode))
            .to_owned(),
        status: enrolled.map_or_else(|| NONE.to_owned(), status_text),
        question: cut(
            &text(prompt.map(|prompt| prompt.question.as_str())),
            MAX_QUESTION,
        ),
        age: prompt.map_or_else(|| NONE.to_owned(), |prompt| age(prompt.asked_at, now)),
    }
}

/// The Enroll submenu: one entry per loaded profile, in name order.
pub fn enroll_entries(profiles: &[(String, Mode)]) -> Vec<MenuEntry> {
    let mut names: Vec<&String> = profiles.iter().map(|(name, _)| name).collect();
    names.sort();
    names
        .into_iter()
        .map(|name| MenuEntry {
            label: name.clone(),
            choice: MenuChoice::Enroll(name.clone()),
        })
        .collect()
}

/// The action for `choice` in the context menu of the row whose session id was `captured` when the
/// menu opened. The current list is not consulted, so a list that changed meanwhile cannot move the
/// action to another session.
pub fn action(choice: MenuChoice, captured: SessionId) -> UiAction {
    let session_id = captured;
    match choice {
        MenuChoice::Enroll(profile) => UiAction::Enroll {
            session_id,
            profile,
        },
        MenuChoice::Unenroll => UiAction::Unenroll { session_id },
        MenuChoice::TakeOver => UiAction::TakeOver { session_id },
        MenuChoice::Resume => UiAction::Resume { session_id },
    }
}

/// Title and text of the balloon for a recommendation or a pending human decision, within
/// [`MAX_BALLOON_TITLE`] and [`MAX_BALLOON_TEXT`]. `None` for any other status.
pub fn balloon(notice: &Notice) -> Option<(String, String)> {
    let prompt = notice.prompt.as_ref();
    let (kind, outcome) = match &notice.status {
        Status::Recommended { option_id, .. } => (
            "recommendation",
            format!("Recommended: {}", option_label(option_id, prompt)),
        ),
        Status::Escalated { reason, .. } => (
            "your decision needed",
            format!("Needs you: {}", reason_text(reason)),
        ),
        _ => return None,
    };
    let host = one_line(notice.host.as_deref().unwrap_or_default());
    let host = if host.is_empty() {
        "Unknown host"
    } else {
        &host
    };
    let suffix = format!(": {kind}");
    let title = cut(host, MAX_BALLOON_TITLE - units(&suffix)) + &suffix;
    let question = one_line(prompt.map_or("", |prompt| &prompt.question));
    // The outcome comes first, so a long question or profile name cannot push it out.
    let text = format!(
        "{outcome} | {} | {}",
        cut(&question, MAX_QUESTION),
        one_line(&notice.profile)
    );
    Some((title, cut(&text, MAX_BALLOON_TEXT)))
}

/// The orchestrator line of the window: off when there is no config or the last load failed.
pub fn status_line(handle: Option<&OrchestratorHandle>) -> &'static str {
    match handle.and_then(OrchestratorHandle::policy_revision) {
        Some(_) => "Orchestrator on",
        None => "Orchestrator off",
    }
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Observe => "Observe",
        Mode::Recommend => "Recommend",
        Mode::Delegate => "Delegate",
    }
}

fn status_text(enrolled: &EnrolledView) -> String {
    match &enrolled.status {
        // A prompt is open, but the pipeline opens no decision on output it does not trust.
        Status::Idle if enrolled.prompt.is_some() => "Output not trusted yet".to_owned(),
        Status::Idle => "Idle".to_owned(),
        Status::Observed { .. } => "Observed".to_owned(),
        Status::Deciding { .. } => "Deciding".to_owned(),
        Status::Recommended { option_id, .. } => format!(
            "Recommended: {}",
            option_label(option_id, enrolled.prompt.as_ref())
        ),
        Status::Escalated { reason, .. } => format!("Needs you: {}", reason_text(reason)),
        Status::Manual => "Taken over".to_owned(),
        Status::Cancelled { .. } => "Cancelled".to_owned(),
    }
}

/// The label of the recommended option, or its id when the prompt does not list it.
fn option_label(option_id: &str, prompt: Option<&PromptView>) -> String {
    prompt
        .and_then(|prompt| prompt.options.iter().find(|option| option.id == option_id))
        .map(|option| one_line(&option.label))
        .filter(|label| !label.is_empty())
        .map_or_else(
            || cut(&one_line(&format!("option {option_id}")), MAX_QUESTION),
            |label| cut(&label, MAX_QUESTION),
        )
}

fn reason_text(reason: &PendingReason) -> &'static str {
    match reason {
        PendingReason::Policy { reason } => match reason {
            EscalateReason::ObservationNotTrusted => "the output is not trusted",
            EscalateReason::ClassNotDelegated => "the profile does not cover this kind of question",
            EscalateReason::MissingOperationDetails => "the operation's details are missing",
            EscalateReason::NoMatchingGrant => "no grant covers this operation",
            EscalateReason::NoEligibleOption => "no option may be recommended",
        },
        PendingReason::Evidence { .. } => "the evidence could not be prepared",
        PendingReason::Decider { reason } => match reason {
            DeciderEscalation::AskUser => "the decider left it to you",
            DeciderEscalation::InvalidOption | DeciderEscalation::Protocol => {
                "the decider gave an invalid answer"
            }
            DeciderEscalation::ProviderError { .. } => "the decider reported an error",
            DeciderEscalation::ChildExited => "the decider stopped",
            DeciderEscalation::Timeout => "the decider timed out",
        },
        PendingReason::NoDecider => "no decider is available",
        PendingReason::Internal => "internal error",
    }
}

fn age(since: SystemTime, now: SystemTime) -> String {
    let secs = now.duration_since(since).unwrap_or_default().as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

/// `text` on one line: control and text-direction characters become spaces, and runs of whitespace
/// become one space.
fn one_line(text: &str) -> String {
    let directional = |c| {
        matches!(
            c,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
    };
    text.split(|c: char| c.is_whitespace() || c.is_control() || directional(c))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `text` within `max` UTF-16 units, the unit Windows counts; a cut text ends with an ellipsis.
fn cut(text: &str, max: usize) -> String {
    if units(text) <= max {
        return text.to_owned();
    }
    let mut used = 1; // the ellipsis
    let kept: String = text
        .chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= max
        })
        .collect();
    kept + "…"
}

#[cfg(test)]
#[path = "ui_tests.rs"]
mod tests;
