//! Prompt recognition (ORC-06.1): the adapter contract, the prompt and option types, and the
//! per-session [`PromptTracker`] that gives a recognized menu a stable identity.
//!
//! Adapters (ORC-06.2 adds Claude Code) turn a screen snapshot and OSC signals into a
//! [`RecognizedPrompt`]. The tracker turns successive recognitions into `Opened`, `Updated` and
//! `Closed` events. Its `prompt_id` is orchestrator-side; the host-bound id belongs to ORC-12/13.

use serde::Serialize;
use uuid::Uuid;

use super::{OscSignal, ScreenSnapshot};

pub mod claude_code;

/// A terminal adapter that recognizes supported menus.
pub trait Recognizer {
    fn adapter_id(&self) -> &str;
    /// Program versions covered by this adapter's captures.
    fn covered_versions(&self) -> &[String];
    /// The active supported menu on this snapshot, if any.
    fn recognize(&self, snapshot: &ScreenSnapshot, osc: &[OscSignal]) -> Option<RecognizedPrompt>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptKind {
    Permission,
    Choice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionScope {
    /// Allows this one operation.
    Once,
    /// Allows it from now on ("don't ask again").
    Persistent,
    Reject,
    /// A choice without permission meaning.
    Plain,
    /// Opens free-text input.
    FreeText,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PromptOption {
    /// The number shown on screen.
    pub ordinal: u32,
    pub label: String,
    pub scope: OptionScope,
}

/// What a permission prompt asks to run. Taken only from an OSC signal, never from screen text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OperationDetails {
    pub tool_name: String,
    pub tool_input: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecognizedPrompt {
    pub kind: PromptKind,
    pub question: String,
    /// In screen order.
    pub options: Vec<PromptOption>,
    /// The highlighted ordinal, when the screen shows one. Cosmetic for identity.
    pub highlighted: Option<u32>,
    pub operation: Option<OperationDetails>,
}

/// Orchestrator-side prompt identity: a fresh uuid v4 per opened prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct PromptId(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum PromptEvent {
    /// A menu appeared; `generation` starts at 1.
    Opened {
        prompt_id: PromptId,
        generation: u32,
    },
    /// The same menu changed materially.
    Updated {
        prompt_id: PromptId,
        generation: u32,
    },
    /// The menu is gone on a stable live snapshot.
    Closed { prompt_id: PromptId },
}

/// The material content of a prompt. The highlight, the cursor, colours and whitespace are cosmetic.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprint {
    kind: PromptKind,
    question: String,
    labels: Vec<String>,
    operation: Option<OperationDetails>,
}

impl Fingerprint {
    fn of(prompt: &RecognizedPrompt) -> Self {
        Self {
            kind: prompt.kind,
            question: normalize(&prompt.question),
            labels: prompt.options.iter().map(|o| normalize(&o.label)).collect(),
            operation: prompt.operation.clone(),
        }
    }
}

/// Trims and collapses runs of whitespace.
fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug)]
struct OpenPrompt {
    id: PromptId,
    generation: u32,
    fingerprint: Fingerprint,
}

/// Tracks the prompt of one session.
#[derive(Debug, Default)]
pub struct PromptTracker {
    open: Option<OpenPrompt>,
}

impl PromptTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// The open prompt's id and generation.
    pub fn current(&self) -> Option<(PromptId, u32)> {
        self.open.as_ref().map(|p| (p.id, p.generation))
    }

    /// Feeds the recognizer's result for `snapshot`. A missing prompt closes the open one only on a
    /// stable live snapshot, so a replayed or still-changing screen never closes it.
    pub fn observe(
        &mut self,
        snapshot: &ScreenSnapshot,
        recognized: Option<&RecognizedPrompt>,
    ) -> Option<PromptEvent> {
        match (recognized, self.open.as_mut()) {
            (Some(prompt), None) => {
                let id = PromptId(Uuid::new_v4());
                self.open = Some(OpenPrompt {
                    id,
                    generation: 1,
                    fingerprint: Fingerprint::of(prompt),
                });
                Some(PromptEvent::Opened {
                    prompt_id: id,
                    generation: 1,
                })
            }
            (Some(prompt), Some(open)) => {
                let fingerprint = Fingerprint::of(prompt);
                if fingerprint == open.fingerprint {
                    return None;
                }
                open.fingerprint = fingerprint;
                open.generation += 1;
                Some(PromptEvent::Updated {
                    prompt_id: open.id,
                    generation: open.generation,
                })
            }
            (None, Some(_)) if snapshot.stable && !snapshot.replay => self
                .open
                .take()
                .map(|open| PromptEvent::Closed { prompt_id: open.id }),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
