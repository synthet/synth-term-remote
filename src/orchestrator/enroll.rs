//! Enrollment registry (ORC-07.2): which live session the owner has put under which profile.
//!
//! Enrollment is the authority grant every later decision rests on, so it is narrow:
//!
//! - A session is unenrolled until [`EnrollmentRegistry::enroll`] names its session id. Nothing
//!   here enrolls automatically, and no function takes a pwd, a title or a tab, so a terminal
//!   cannot be matched by what it shows.
//! - The id must be in the hub's live list with its sharer connected. A sharer that dropped and may
//!   resume is not live.
//! - M1 refuses a Delegate profile with `DelegateUnavailable`.
//! - A session that ends loses its enrollment. A re-shared terminal gets a new session id, which
//!   starts unenrolled; the old id is dropped by [`EnrollmentRegistry::session_ended`] or, if that
//!   call was missed, by [`EnrollmentRegistry::retain_live`].
//! - A config reload keeps an enrollment only when its profile and every decider the profile resolves
//!   to (its named decider and, for a chain, the reviewer and judge) are unchanged, and stamps it
//!   with the new revision. Any change drops it, so moving a profile to another provider, command
//!   or model needs a fresh enroll. `[orchestrator]` and `[notify]` are not per-enrollment
//!   authority and are not compared; question text in notifications needs the profile's own
//!   `share_question`.
//!
//! Enrollments live in memory only: the hub's sessions do too, so a restart ends both.

use std::collections::{BTreeMap, HashMap};

use session_sharing_protocol::common::SessionId;

use super::config::{DeciderConfig, LoadedConfig, Mode, Profile};
use crate::hub::SessionSummary;

#[derive(Clone, Debug, PartialEq)]
pub struct Enrollment {
    pub profile: String,
    pub mode: Mode,
    pub policy_revision: u64,
    /// The profile and the deciders it resolves to when enrolled, to tell whether a reload changed
    /// them.
    definition: Profile,
    deciders: BTreeMap<String, DeciderConfig>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnrollError {
    UnknownProfile,
    SessionNotLive,
    DelegateUnavailable,
}

#[derive(Debug, Default)]
pub struct EnrollmentRegistry {
    enrollments: HashMap<SessionId, Enrollment>,
}

impl EnrollmentRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds `profile` to `session_id`, replacing an earlier enrollment of that session.
    pub fn enroll(
        &mut self,
        session_id: SessionId,
        profile: &str,
        config: &LoadedConfig,
        live: &[SessionSummary],
    ) -> Result<&Enrollment, EnrollError> {
        let definition = config
            .config
            .profiles
            .get(profile)
            .ok_or(EnrollError::UnknownProfile)?;
        if definition.mode == Mode::Delegate {
            return Err(EnrollError::DelegateUnavailable);
        }
        let id = session_id.to_string();
        if !live.iter().any(|s| s.id == id && s.sharer_connected) {
            return Err(EnrollError::SessionNotLive);
        }
        let enrollment = Enrollment {
            profile: profile.to_owned(),
            mode: definition.mode,
            policy_revision: config.policy_revision,
            definition: definition.clone(),
            deciders: resolved_deciders(definition, config),
        };
        self.enrollments.insert(session_id, enrollment);
        Ok(&self.enrollments[&session_id])
    }

    pub fn get(&self, session_id: SessionId) -> Option<&Enrollment> {
        self.enrollments.get(&session_id)
    }

    pub fn unenroll(&mut self, session_id: SessionId) -> Option<Enrollment> {
        self.enrollments.remove(&session_id)
    }

    pub fn session_ended(&mut self, session_id: SessionId) {
        self.enrollments.remove(&session_id);
    }

    /// Drops every enrollment whose session is not in `live`, and returns their ids.
    pub fn retain_live(&mut self, live: &[SessionSummary]) -> Vec<SessionId> {
        let mut dropped = Vec::new();
        self.enrollments.retain(|session_id, _| {
            let id = session_id.to_string();
            let keep = live.iter().any(|s| s.id == id);
            if !keep {
                dropped.push(*session_id);
            }
            keep
        });
        dropped
    }

    /// Applies a newly loaded config: an enrollment whose profile is unchanged takes the new
    /// revision; one whose profile changed or is gone is dropped. Returns the dropped ids.
    pub fn reload(&mut self, config: &LoadedConfig) -> Vec<SessionId> {
        let mut dropped = Vec::new();
        self.enrollments.retain(|session_id, enrollment| {
            let keep = config
                .config
                .profiles
                .get(&enrollment.profile)
                .is_some_and(|profile| {
                    *profile == enrollment.definition
                        && resolved_deciders(profile, config) == enrollment.deciders
                });
            if keep {
                enrollment.policy_revision = config.policy_revision;
            } else {
                dropped.push(*session_id);
            }
            keep
        });
        dropped
    }
}

/// The profile's decider and, for a chain, its reviewer and judge, by name.
fn resolved_deciders(profile: &Profile, config: &LoadedConfig) -> BTreeMap<String, DeciderConfig> {
    let deciders = &config.config.deciders;
    let mut resolved = BTreeMap::new();
    let mut pending: Vec<&str> = profile.decider.iter().map(String::as_str).collect();
    while let Some(name) = pending.pop() {
        if resolved.contains_key(name) {
            continue;
        }
        let Some(decider) = deciders.get(name) else {
            continue;
        };
        if let DeciderConfig::Chain(chain) = decider {
            pending.push(&chain.reviewer);
            pending.push(&chain.judge);
        }
        resolved.insert(name.to_owned(), decider.clone());
    }
    resolved
}

#[cfg(test)]
#[path = "enroll_tests.rs"]
mod tests;
