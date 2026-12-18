//! Headless decision orchestrator (ORC). This module holds the types its stages share. The VT
//! screen, the OSC 777 scanner and the stream observer arrive in ORC-05.2 to ORC-05.4; run state is
//! `hub::RunState` (ORC-01), so there is no second run-state type here.

pub mod observer;

pub mod osc;

pub mod screen;

use serde::{Deserialize, Serialize};

pub mod config;

pub mod enroll;

pub mod recognize;

pub mod policy;

pub mod journal;

pub mod evidence;

/// Decider trait and the Jev stdio client (ORC-09.2).
pub mod jev;

/// Per-session decision pipeline for Observe and Recommend (ORC-10.1).
pub mod decision;

/// Session tasks, the shared decider pool and the tray's view (ORC-10.2).
pub mod supervisor;

/// Portable model of the tray's session list, menus and balloons (ORC-11.1).
pub mod ui;

/// Plain-text view of a shared terminal's screen at one moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScreenSnapshot {
    /// Visible rows as text, top to bottom.
    pub rows: Vec<String>,
    /// Zero-based cursor row and column.
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub alt_screen: bool,
    pub num_rows: usize,
    pub num_cols: usize,
    /// The last event fed before this snapshot; `None` while only the join scrollback is shown.
    pub last_event_no: Option<usize>,
    /// Built from events replayed at join, not from live output.
    pub replay: bool,
    /// No live bytes arrived for the quiet period.
    pub stable: bool,
}

/// A CLI agent notification read from OSC 777 (`warp://cli-agent`). Mirrors the fields of warp's
/// `CLIAgentNotification` that the orchestrator uses; warp crates are not dependencies here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OscSignal {
    pub v: Option<u32>,
    pub agent: Option<String>,
    pub event: String,
    pub session_id: Option<String>,
    pub tool_name: Option<String>,
    pub tool_input: Option<serde_json::Value>,
    pub summary: Option<String>,
}

/// Whether the orchestrator may trust what it observes enough to answer automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum Eligibility {
    Eligible,
    Ineligible(IneligibleReason),
}

/// Why a session's observation is not trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IneligibleReason {
    /// No join snapshot has been received yet.
    NoInitialState,
    /// Output is still the replay of events sent before the join.
    Replay,
    /// An event number was skipped; a resync is outstanding or replayed the same gap.
    EventGap,
    /// `hub::RunState::Unknown`.
    UnknownRunState,
    /// A PTY frame was over the size cap or failed to decode.
    DecodeFailure,
}

/// The in-process handle to a running orchestrator (ORC-07.3). It is the only way to enroll: no
/// HTTP or WebSocket route reaches it. Enrolling starts the session's observer and pipeline
/// (ORC-10.2, see [`supervisor`]); ORC-11 drives it from the tray. No `Debug`: it holds the
/// remote-control token, to redact it from evidence.
#[derive(Clone)]
pub struct OrchestratorHandle {
    inner: std::sync::Arc<std::sync::Mutex<HandleState>>,
    hub: std::sync::Arc<crate::hub::Hub>,
    /// The runtime the session tasks run on, so the tray thread can enroll.
    runtime: Option<tokio::runtime::Handle>,
    /// Shared by every session's decider calls.
    permits: std::sync::Arc<tokio::sync::Semaphore>,
    secrets: std::sync::Arc<Vec<String>>,
}

type SharedDecider = std::sync::Arc<dyn jev::Decider>;

type OnChange = std::sync::Arc<dyn Fn() + Send + Sync>;

struct HandleState {
    config_path: std::path::PathBuf,
    state_dir: std::path::PathBuf,
    /// `None` after a reload failed: nothing can be enrolled until a reload succeeds.
    config: Option<config::LoadedConfig>,
    registry: enroll::EnrollmentRegistry,
    /// Opened at the first enrollment.
    journal: Option<std::sync::Arc<journal::Journal>>,
    sessions:
        std::collections::HashMap<session_sharing_protocol::common::SessionId, supervisor::Running>,
    next_run: u64,
    /// Deciders built from the config, by name; a reload clears them.
    deciders: std::collections::HashMap<String, SharedDecider>,
    /// In-process deciders that stand in for the config entry of the same name.
    registered: std::collections::HashMap<String, SharedDecider>,
    notices: std::collections::VecDeque<supervisor::Notice>,
    on_change: Option<OnChange>,
}

/// Why an enrollment through the handle failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandleError {
    Enroll(enroll::EnrollError),
    /// The last reload failed, so there is no valid config.
    ConfigUnavailable,
    /// The handle was made outside a tokio runtime, so it cannot run a session.
    NoRuntime,
    /// The journal in the state dir could not be opened.
    JournalUnavailable,
}

impl OrchestratorHandle {
    /// A handle over a config that already loaded. `state_dir` is where orchestrator state lives;
    /// `secrets` (the remote-control token) are redacted from every evidence packet. Sessions run
    /// on the runtime current here; made outside one, the handle cannot enroll.
    pub fn new(
        config_path: std::path::PathBuf,
        state_dir: std::path::PathBuf,
        config: config::LoadedConfig,
        hub: std::sync::Arc<crate::hub::Hub>,
        secrets: Vec<String>,
    ) -> Self {
        let permits = config.config.orchestrator.max_concurrent_decisions as usize;
        Self {
            inner: std::sync::Arc::new(std::sync::Mutex::new(HandleState {
                config_path,
                state_dir,
                config: Some(config),
                registry: enroll::EnrollmentRegistry::new(),
                journal: None,
                sessions: std::collections::HashMap::new(),
                next_run: 0,
                deciders: std::collections::HashMap::new(),
                registered: std::collections::HashMap::new(),
                notices: std::collections::VecDeque::new(),
                on_change: None,
            })),
            hub,
            runtime: tokio::runtime::Handle::try_current().ok(),
            permits: std::sync::Arc::new(tokio::sync::Semaphore::new(permits)),
            secrets: std::sync::Arc::new(secrets),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HandleState> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Profile names and modes, in name order. Empty while the config is unavailable.
    pub fn profiles(&self) -> Vec<(String, config::Mode)> {
        self.state()
            .config
            .as_ref()
            .map(|loaded| {
                loaded
                    .config
                    .profiles
                    .iter()
                    .map(|(name, profile)| (name.clone(), profile.mode))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn policy_revision(&self) -> Option<u64> {
        self.state()
            .config
            .as_ref()
            .map(|loaded| loaded.policy_revision)
    }

    pub fn state_dir(&self) -> std::path::PathBuf {
        self.state().state_dir.clone()
    }

    /// Enrolls a session the hub lists as live under `profile`, and starts its observer and
    /// pipeline. Enrolling a session again replaces its earlier enrollment and stops that run.
    pub fn enroll(
        &self,
        session_id: session_sharing_protocol::common::SessionId,
        profile: &str,
    ) -> Result<enroll::Enrollment, HandleError> {
        let runtime = self.runtime.clone().ok_or(HandleError::NoRuntime)?;
        let live = self.hub.list_sessions();
        let (enrollment, definition, decider, journal, previous) = {
            let mut state = self.state();
            let HandleState {
                state_dir,
                config,
                registry,
                journal,
                sessions,
                deciders,
                registered,
                ..
            } = &mut *state;
            let config = config.as_ref().ok_or(HandleError::ConfigUnavailable)?;
            let journal = match journal {
                Some(journal) => journal.clone(),
                None => match journal::Journal::open(state_dir) {
                    Ok(opened) => journal.insert(std::sync::Arc::new(opened)).clone(),
                    Err(error) => {
                        log::error!("The orchestrator journal could not be opened: {error}");
                        return Err(HandleError::JournalUnavailable);
                    }
                },
            };
            let enrollment = registry
                .enroll(session_id, profile, config, &live)
                .cloned()
                .map_err(HandleError::Enroll)?;
            let definition = config.config.profiles[profile].clone();
            let decider = match (enrollment.mode, definition.decider.as_deref()) {
                (config::Mode::Recommend, Some(name)) => {
                    decider(deciders, registered, config, name)
                }
                _ => None,
            };
            let previous = sessions.remove(&session_id);
            (enrollment, definition, decider, journal, previous)
        };
        if let Some(previous) = previous {
            self.hub.detach_observer(session_id, previous.observer);
        }
        let (messages_tx, messages) = tokio::sync::mpsc::unbounded_channel();
        let Some(observer) = self.hub.attach_observer(session_id, messages_tx) else {
            self.state().registry.unenroll(session_id);
            self.changed();
            return Err(HandleError::Enroll(enroll::EnrollError::SessionNotLive));
        };

        let secrets: Vec<&str> = self.secrets.iter().map(String::as_str).collect();
        let task = evidence::redact(&definition.task, &secrets);
        let pipeline = decision::SessionPipeline::new(
            session_id,
            profile,
            definition,
            enrollment.policy_revision,
            Box::new(recognize::claude_code::ClaudeCodeRecognizer::new()),
            journal,
            self.secrets.to_vec(),
        );
        let decider = decider.map(|inner| {
            std::sync::Arc::new(supervisor::Pooled::new(inner, self.permits.clone()))
                as SharedDecider
        });
        let (outputs_tx, outputs) = tokio::sync::mpsc::unbounded_channel();
        let (relayed_tx, relayed) = tokio::sync::mpsc::unbounded_channel();
        let (commands_tx, commands) = tokio::sync::mpsc::unbounded_channel();
        let (view_tx, view) = tokio::sync::watch::channel(pipeline.view());
        let run = {
            let mut state = self.state();
            state.next_run += 1;
            let run = state.next_run;
            state.sessions.insert(
                session_id,
                supervisor::Running {
                    id: run,
                    observer,
                    profile: profile.to_owned(),
                    task,
                    mode: enrollment.mode,
                    commands: commands_tx,
                    view: view.clone(),
                },
            );
            run
        };
        runtime.spawn(observer::Observer::new().run(messages, observer::QUIET_PERIOD, outputs_tx));
        runtime.spawn(supervisor::relay(
            self.hub.clone(),
            session_id,
            observer,
            outputs,
            relayed_tx,
        ));
        let this = self.clone();
        runtime.spawn(async move {
            pipeline.run(decider, relayed, commands, view_tx).await;
            this.finished(session_id, run);
        });
        runtime.spawn(self.clone().watch(session_id, profile.to_owned(), view));
        self.changed();
        Ok(enrollment)
    }

    /// Unenrolls a session and stops its pipeline, cancelling its decision.
    pub fn unenroll(
        &self,
        session_id: session_sharing_protocol::common::SessionId,
    ) -> Option<enroll::Enrollment> {
        let (enrollment, running) = {
            let mut state = self.state();
            (
                state.registry.unenroll(session_id),
                state.sessions.remove(&session_id),
            )
        };
        self.stop(session_id, running);
        enrollment
    }

    pub fn enrollment(
        &self,
        session_id: session_sharing_protocol::common::SessionId,
    ) -> Option<enroll::Enrollment> {
        self.state().registry.get(session_id).cloned()
    }

    /// Cancels the session's decision and suspends decisions until [`Self::resume`]. False when the
    /// session is not enrolled.
    pub fn take_over(&self, session_id: session_sharing_protocol::common::SessionId) -> bool {
        self.command(session_id, decision::Command::TakeOver)
    }

    /// Lets a taken-over session decide again. False when the session is not enrolled.
    pub fn resume(&self, session_id: session_sharing_protocol::common::SessionId) -> bool {
        self.command(session_id, decision::Command::Resume)
    }

    /// Every live session with its pipeline state while enrolled, in the hub's order.
    pub fn snapshot(&self) -> Vec<supervisor::SessionView> {
        let live = self.hub.list_sessions();
        let state = self.state();
        live.into_iter()
            .filter_map(|session| {
                // The hub's summaries carry a session id as text, so this always parses.
                let session_id = session.id.parse().ok()?;
                let enrolled = state.sessions.get(&session_id).map(|running| {
                    let view = running.view.borrow().clone();
                    supervisor::EnrolledView {
                        profile: running.profile.clone(),
                        task: running.task.clone(),
                        mode: running.mode,
                        status: view.status,
                        prompt: view.prompt,
                    }
                });
                Some(supervisor::SessionView {
                    session_id,
                    host: session.host,
                    pwd: session.pwd,
                    sharer_connected: session.sharer_connected,
                    enrolled,
                })
            })
            .collect()
    }

    /// Recommendations and pending human decisions since the last call, oldest first.
    pub fn drain_notices(&self) -> Vec<supervisor::Notice> {
        self.state().notices.drain(..).collect()
    }

    /// Called, outside the handle's lock, after a session's state or the notices change.
    pub fn on_change(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.state().on_change = Some(std::sync::Arc::new(callback));
    }

    /// Uses `decider` for the config's decider entry `name` in sessions enrolled from now on,
    /// instead of building one from the entry. The entry and the profile's reference to it are still
    /// required.
    pub fn register_decider(&self, name: impl Into<String>, decider: SharedDecider) {
        self.state().registered.insert(name.into(), decider);
    }

    /// Loads the config file again. On success, enrollments whose profile or deciders changed are
    /// dropped and returned, and their pipelines stop. On failure every enrollment is dropped and
    /// every pipeline stops, and nothing can be enrolled until a reload succeeds.
    pub fn reload_config(
        &self,
    ) -> Result<Vec<session_sharing_protocol::common::SessionId>, config::ConfigError> {
        let (result, stopped) = {
            let mut state = self.state();
            match config::load(&state.config_path) {
                Ok(loaded) => {
                    let dropped = state.registry.reload(&loaded);
                    state.config = Some(loaded);
                    state.deciders.clear();
                    let stopped: Vec<_> = dropped
                        .iter()
                        .filter_map(|id| state.sessions.remove(id).map(|running| (*id, running)))
                        .collect();
                    (Ok(dropped), stopped)
                }
                Err(error) => {
                    state.config = None;
                    state.registry = enroll::EnrollmentRegistry::new();
                    state.deciders.clear();
                    (Err(error), state.sessions.drain().collect())
                }
            }
        };
        for (session_id, running) in stopped {
            self.stop(session_id, Some(running));
        }
        result
    }

    fn command(
        &self,
        session_id: session_sharing_protocol::common::SessionId,
        command: decision::Command,
    ) -> bool {
        self.state()
            .sessions
            .get(&session_id)
            .is_some_and(|running| running.commands.send(command).is_ok())
    }

    /// Detaches the observer; the pipeline then ends as for a closed session.
    fn stop(
        &self,
        session_id: session_sharing_protocol::common::SessionId,
        running: Option<supervisor::Running>,
    ) {
        if let Some(running) = running {
            self.hub.detach_observer(session_id, running.observer);
            self.changed();
        }
    }

    /// A pipeline ended on its own (the session ended) or after `stop`.
    fn finished(&self, session_id: session_sharing_protocol::common::SessionId, run: u64) {
        {
            let mut state = self.state();
            if state
                .sessions
                .get(&session_id)
                .is_some_and(|running| running.id == run)
            {
                state.sessions.remove(&session_id);
                state.registry.session_ended(session_id);
            }
        }
        self.changed();
    }

    /// Turns status and prompt changes into notices and change calls until the pipeline ends.
    async fn watch(
        self,
        session_id: session_sharing_protocol::common::SessionId,
        profile: String,
        mut view: tokio::sync::watch::Receiver<decision::PipelineView>,
    ) {
        let mut last = decision::PipelineView {
            status: decision::Status::Idle,
            prompt: None,
        };
        while view.changed().await.is_ok() {
            let current = view.borrow_and_update().clone();
            if current == last {
                continue;
            }
            let decision::PipelineView { status, prompt } = current.clone();
            let previous = std::mem::replace(&mut last, current);
            if status != previous.status
                && matches!(
                    status,
                    decision::Status::Recommended { .. } | decision::Status::Escalated { .. }
                )
            {
                let id = session_id.to_string();
                let live = self.hub.list_sessions().into_iter().find(|s| s.id == id);
                let mut state = self.state();
                if state.notices.len() == supervisor::MAX_NOTICES {
                    state.notices.pop_front();
                }
                state.notices.push_back(supervisor::Notice {
                    session_id,
                    host: live.and_then(|session| session.host),
                    profile: profile.clone(),
                    status,
                    prompt,
                });
            }
            self.changed();
        }
    }

    fn changed(&self) {
        let callback = self.state().on_change.clone();
        if let Some(callback) = callback {
            callback();
        }
    }
}

/// The decider for the config entry `name`: a registered one, else one built from the entry. Only
/// `jev` entries have a client in M1; the others give none, and the pipeline escalates.
fn decider(
    built: &mut std::collections::HashMap<String, SharedDecider>,
    registered: &std::collections::HashMap<String, SharedDecider>,
    config: &config::LoadedConfig,
    name: &str,
) -> Option<SharedDecider> {
    if let Some(decider) = registered.get(name).or_else(|| built.get(name)) {
        return Some(decider.clone());
    }
    let decider: SharedDecider = match config.config.deciders.get(name)? {
        config::DeciderConfig::Jev(settings) => {
            std::sync::Arc::new(jev::JevStdioDecider::new(settings))
        }
        _ => return None,
    };
    built.insert(name.to_owned(), decider.clone());
    Some(decider)
}
