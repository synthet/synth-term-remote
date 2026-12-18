//! Per-session decision pipeline for Observe and Recommend (ORC-10.1).
//!
//! [`SessionPipeline`] is a synchronous core: observer outputs, job results and take-over or resume
//! change its [`Status`], write journal rows and return [`Effect`]s that start or cancel the one
//! decision job of the session. [`SessionPipeline::run`] drives it on a task.
//!
//! The pipeline holds nothing that can write to a terminal. It never names the hub, a sharer channel
//! or an upstream message, and Recommend only shows an option for the user to choose. It does hold
//! the remote-control token, to redact it from the evidence packet.
//!
//! A job runs the policy (ORC-08.1) with the target-in-scope check, builds the evidence packet
//! (ORC-09.1) and asks the decider (ORC-09.2). Blocking file work runs on the blocking pool. Observe
//! runs only the policy, to journal eligibility; it is never given a decider.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use serde::Serialize;
use session_sharing_protocol::common::SessionId;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::config::{Mode, Profile};
use super::evidence::{self, DecisionInput, EvidenceError, OptionRef};
use super::jev::{Decider, DeciderEscalation, DeciderOutcome};
use super::journal::{EvidenceRef, Journal, JournalRecord, RecordKind};
use super::observer::ObserverOutput;
use super::policy::{self, EscalateReason, Outcome, PolicyVerdict};
use super::recognize::claude_code::ClaudeCodeRecognizer;
use super::recognize::{PromptEvent, PromptId, PromptTracker, RecognizedPrompt};
use super::{Eligibility, OscSignal, ScreenSnapshot};
use crate::hub::RunState;

/// OSC signals kept for the recognizer since the last prompt closed.
const MAX_SIGNALS: usize = 64;

/// Recognizes the active menu, with the run state for adapters that gate on it.
pub trait PromptSource: Send {
    fn recognize(
        &self,
        snapshot: &ScreenSnapshot,
        run_state: RunState,
        signals: &[OscSignal],
    ) -> Option<RecognizedPrompt>;
}

impl PromptSource for ClaudeCodeRecognizer {
    fn recognize(
        &self,
        snapshot: &ScreenSnapshot,
        run_state: RunState,
        signals: &[OscSignal],
    ) -> Option<RecognizedPrompt> {
        self.recognize_in(snapshot, run_state, signals)
    }
}

/// The prompt and generation a decision was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct PromptTag {
    pub prompt_id: PromptId,
    pub generation: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    Idle,
    /// Observe recorded the prompt.
    Observed {
        prompt: PromptTag,
    },
    /// Recommend is working out a recommendation.
    Deciding {
        prompt: PromptTag,
    },
    Recommended {
        prompt: PromptTag,
        option_id: String,
        rationale: Option<String>,
    },
    /// A pending human decision.
    Escalated {
        prompt: PromptTag,
        reason: PendingReason,
    },
    /// Taken over: no decision opens until resume.
    Manual,
    Cancelled {
        reason: CancelReason,
    },
}

/// What the pipeline publishes after every change.
#[derive(Clone, Debug, PartialEq)]
pub struct PipelineView {
    pub status: Status,
    /// The open prompt, also while the session is taken over or its output is not trusted.
    pub prompt: Option<PromptView>,
}

/// The open prompt as the tray shows it, with the secrets redacted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptView {
    pub question: String,
    /// In screen order, with the ids a recommendation names.
    pub options: Vec<OptionRef>,
    /// When this pipeline first saw the question.
    pub asked_at: SystemTime,
}

/// Why a human must decide.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum PendingReason {
    Policy {
        reason: EscalateReason,
    },
    Evidence {
        error: EvidenceError,
    },
    Decider {
        reason: DeciderEscalation,
    },
    /// The profile names no decider.
    NoDecider,
    /// The job failed.
    Internal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    PromptClosed,
    NewGeneration,
    SessionEnded,
    TakeOver,
}

impl CancelReason {
    fn code(self) -> &'static str {
        match self {
            CancelReason::PromptClosed => "prompt_closed",
            CancelReason::NewGeneration => "new_generation",
            CancelReason::SessionEnded => "session_ended",
            CancelReason::TakeOver => "take_over",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    TakeOver,
    Resume,
}

/// What the runner must do. Any effect first cancels the job that is running.
pub enum Effect {
    Start(JobRequest),
    Cancel,
}

/// One decision job. No `Debug`: the rows are not redacted yet.
pub struct JobRequest {
    pub tag: PromptTag,
    pub prompt: RecognizedPrompt,
    pub eligibility: Eligibility,
    pub rows: Vec<String>,
}

pub struct JobResult {
    pub tag: PromptTag,
    pub outcome: JobOutcome,
}

pub enum JobOutcome {
    /// Observe: the policy verdict, recorded only.
    Observed { verdict: PolicyVerdict },
    /// Recommend: no decision could be made.
    Escalated {
        verdict: Option<PolicyVerdict>,
        reason: PendingReason,
        evidence: Vec<EvidenceRef>,
    },
    /// Recommend: the decider answered.
    Decided {
        verdict: PolicyVerdict,
        outcome: DeciderOutcome,
        evidence: Vec<EvidenceRef>,
    },
}

/// What a job needs besides its request.
#[derive(Clone)]
struct JobContext {
    mode: Mode,
    profile: Arc<Profile>,
    policy_revision: u64,
    secrets: Arc<Vec<String>>,
}

/// One enrolled session's pipeline. No `Debug`: it holds the token for redaction.
pub struct SessionPipeline {
    session_id: SessionId,
    profile_name: String,
    context: JobContext,
    recognizer: Box<dyn PromptSource>,
    tracker: PromptTracker,
    /// The latest recognition of the open prompt.
    prompt: Option<RecognizedPrompt>,
    /// `prompt` as published.
    shown: Option<PromptView>,
    signals: Vec<OscSignal>,
    /// The rows and eligibility of the last snapshot, to decide on resume without a new one.
    last_seen: Option<(Vec<String>, Eligibility)>,
    journal: Arc<Journal>,
    status: Status,
    /// The prompt generation the last job was started for: one job per generation.
    started: Option<PromptTag>,
    /// The job for `started` has not answered.
    outstanding: bool,
    manual: bool,
    ended: bool,
}

impl SessionPipeline {
    /// A pipeline for `session_id` enrolled under `profile_name`. Its mode is the profile's;
    /// Delegate is treated as Observe (M1 refuses Delegate at enrollment). `secrets` are redacted
    /// from evidence. Nothing passed here can write to the session.
    pub fn new(
        session_id: SessionId,
        profile_name: impl Into<String>,
        profile: Profile,
        policy_revision: u64,
        recognizer: Box<dyn PromptSource>,
        journal: Arc<Journal>,
        secrets: Vec<String>,
    ) -> Self {
        let mode = match profile.mode {
            Mode::Recommend => Mode::Recommend,
            Mode::Observe | Mode::Delegate => Mode::Observe,
        };
        Self {
            session_id,
            profile_name: profile_name.into(),
            context: JobContext {
                mode,
                profile: Arc::new(profile),
                policy_revision,
                secrets: Arc::new(secrets),
            },
            recognizer,
            tracker: PromptTracker::new(),
            prompt: None,
            shown: None,
            signals: Vec::new(),
            last_seen: None,
            journal,
            status: Status::Idle,
            started: None,
            outstanding: false,
            manual: false,
            ended: false,
        }
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn view(&self) -> PipelineView {
        PipelineView {
            status: self.status.clone(),
            prompt: self.shown.clone(),
        }
    }

    pub fn mode(&self) -> Mode {
        self.context.mode
    }

    pub fn profile_name(&self) -> &str {
        &self.profile_name
    }

    /// Always false: no field of the pipeline can send to a terminal (ORC-10/AC-4).
    pub const fn has_write_path(&self) -> bool {
        false
    }

    pub fn on_output(&mut self, output: ObserverOutput) -> Vec<Effect> {
        match output {
            ObserverOutput::Snapshot {
                snapshot,
                run_state,
                eligibility,
            } => self.on_snapshot(&snapshot, run_state, eligibility),
            ObserverOutput::Osc { signal, .. } => {
                if self.signals.len() == MAX_SIGNALS {
                    self.signals.remove(0);
                }
                self.signals.push(signal);
                Vec::new()
            }
            ObserverOutput::ResyncRequested { .. } => Vec::new(),
            ObserverOutput::Closed => self.session_ended(),
        }
    }

    fn on_snapshot(
        &mut self,
        snapshot: &ScreenSnapshot,
        run_state: RunState,
        eligibility: Eligibility,
    ) -> Vec<Effect> {
        if self.ended {
            return Vec::new();
        }
        let recognized = self
            .recognizer
            .recognize(snapshot, run_state, &self.signals);
        let mut effects = Vec::new();
        match self.tracker.observe(snapshot, recognized.as_ref()) {
            Some(PromptEvent::Closed { .. }) => {
                self.prompt = None;
                self.shown = None;
                self.signals.clear();
                if self.cancel(CancelReason::PromptClosed) {
                    effects.push(Effect::Cancel);
                }
                if !self.manual {
                    self.status = Status::Idle;
                }
            }
            Some(PromptEvent::Updated { .. }) => {
                if self.cancel(CancelReason::NewGeneration) {
                    effects.push(Effect::Cancel);
                }
            }
            Some(PromptEvent::Opened { .. }) | None => {}
        }
        if let Some(prompt) = recognized
            && self.prompt.as_ref() != Some(&prompt)
        {
            self.shown = Some(self.shown_prompt(&prompt));
            self.prompt = Some(prompt);
        }
        // A status about an older prompt generation must not be shown against the current one.
        if !self.manual
            && self
                .status_prompt()
                .is_some_and(|tag| Some(tag) != self.current())
        {
            self.status = Status::Idle;
        }
        // Checked on every snapshot, so a prompt that opened while the session was ineligible is
        // decided once eligibility returns.
        self.last_seen = Some((snapshot.rows.clone(), eligibility));
        if let Some(request) = self.next_job() {
            effects.push(Effect::Start(request));
        }
        effects
    }

    /// `prompt` as the tray shows it. The question keeps its time while only the rest changes.
    fn shown_prompt(&self, prompt: &RecognizedPrompt) -> PromptView {
        let asked_at = match (&self.prompt, &self.shown) {
            (Some(last), Some(shown))
                if last
                    .question
                    .split_whitespace()
                    .eq(prompt.question.split_whitespace()) =>
            {
                shown.asked_at
            }
            _ => SystemTime::now(),
        };
        let secrets: Vec<&str> = self.context.secrets.iter().map(String::as_str).collect();
        PromptView {
            question: evidence::redact(&prompt.question, &secrets),
            options: prompt
                .options
                .iter()
                .map(|option| OptionRef {
                    id: option.ordinal.to_string(),
                    label: evidence::redact(&option.label, &secrets),
                })
                .collect(),
            asked_at,
        }
    }

    /// A job for the open prompt as last seen, unless one already ran for its generation.
    fn next_job(&mut self) -> Option<JobRequest> {
        let (rows, eligibility) = self.last_seen.clone()?;
        if self.manual || self.ended || eligibility != Eligibility::Eligible {
            return None;
        }
        let tag = self.current()?;
        if self.started == Some(tag) {
            return None;
        }
        let prompt = self.prompt.clone()?;
        self.started = Some(tag);
        self.outstanding = true;
        self.status = match self.context.mode {
            Mode::Recommend => Status::Deciding { prompt: tag },
            Mode::Observe | Mode::Delegate => Status::Observed { prompt: tag },
        };
        Some(JobRequest {
            tag,
            prompt,
            eligibility,
            rows,
        })
    }

    /// The prompt generation the status is about, if any.
    fn status_prompt(&self) -> Option<PromptTag> {
        match &self.status {
            Status::Observed { prompt }
            | Status::Deciding { prompt }
            | Status::Recommended { prompt, .. }
            | Status::Escalated { prompt, .. } => Some(*prompt),
            Status::Idle | Status::Manual | Status::Cancelled { .. } => None,
        }
    }

    fn current(&self) -> Option<PromptTag> {
        self.tracker
            .current()
            .map(|(prompt_id, generation)| PromptTag {
                prompt_id,
                generation,
            })
    }

    /// Applies a job's result if it is for the current prompt generation; otherwise journals it as
    /// stale and drops it.
    pub fn on_result(&mut self, result: JobResult) -> Vec<Effect> {
        let tag = result.tag;
        if self.ended
            || !self.outstanding
            || self.started != Some(tag)
            || self.current() != Some(tag)
        {
            let mut record = self.record(RecordKind::Verdict, Some(tag));
            record.verdict = Some("stale".to_owned());
            self.append(record);
            return Vec::new();
        }
        self.outstanding = false;
        match result.outcome {
            JobOutcome::Observed { verdict } => {
                let mut record = self.record(RecordKind::Verdict, Some(tag));
                fill_verdict(&mut record, &verdict);
                record.verdict = Some("observed".to_owned());
                self.append(record);
            }
            JobOutcome::Escalated {
                verdict,
                reason,
                evidence,
            } => {
                let mut record = self.record(RecordKind::Escalation, Some(tag));
                if let Some(verdict) = &verdict {
                    fill_verdict(&mut record, verdict);
                }
                record.verdict = Some("escalate".to_owned());
                record.reasons = reason_codes(&reason);
                record.evidence = evidence;
                self.append(record);
                self.status = Status::Escalated {
                    prompt: tag,
                    reason,
                };
            }
            JobOutcome::Decided {
                verdict,
                outcome,
                evidence,
            } => {
                let (kind, stage) = match &outcome {
                    DeciderOutcome::Choose { stage, .. } => (RecordKind::Recommendation, stage),
                    DeciderOutcome::Escalate { stage, .. } => (RecordKind::Escalation, stage),
                };
                let mut record = self.record(kind, Some(tag));
                fill_verdict(&mut record, &verdict);
                record.evidence = evidence;
                if let (Some(name), Some(model)) = (&record.decider, &stage.model) {
                    record.decider = Some(format!("{name} ({model})"));
                }
                match outcome {
                    DeciderOutcome::Choose { option_id, .. } => {
                        record.verdict = Some("recommend".to_owned());
                        record.selected_option = Some(option_id.clone());
                        self.append(record);
                        self.status = Status::Recommended {
                            prompt: tag,
                            option_id,
                            rationale: None,
                        };
                    }
                    DeciderOutcome::Escalate { reason, .. } => {
                        let reason = PendingReason::Decider { reason };
                        record.verdict = Some("escalate".to_owned());
                        record.reasons = reason_codes(&reason);
                        self.append(record);
                        self.status = Status::Escalated {
                            prompt: tag,
                            reason,
                        };
                    }
                }
            }
        }
        Vec::new()
    }

    /// Cancels the outstanding decision and opens none until [`Self::resume`].
    pub fn take_over(&mut self) -> Vec<Effect> {
        if self.ended || self.manual {
            return Vec::new();
        }
        let cancelled = self.cancel(CancelReason::TakeOver);
        let mut record = self.record(RecordKind::Takeover, self.current());
        record.verdict = Some("take_over".to_owned());
        record.takeover_source = Some("tray".to_owned());
        self.append(record);
        self.manual = true;
        self.status = Status::Manual;
        if cancelled {
            vec![Effect::Cancel]
        } else {
            Vec::new()
        }
    }

    /// Lets decisions open again, starting with the open prompt as last seen.
    pub fn resume(&mut self) -> Vec<Effect> {
        if self.ended || !self.manual {
            return Vec::new();
        }
        let mut record = self.record(RecordKind::Takeover, self.current());
        record.verdict = Some("resume".to_owned());
        record.takeover_source = Some("tray".to_owned());
        self.append(record);
        self.manual = false;
        self.started = None;
        self.status = Status::Idle;
        self.next_job().map(Effect::Start).into_iter().collect()
    }

    pub fn session_ended(&mut self) -> Vec<Effect> {
        if self.ended {
            return Vec::new();
        }
        let cancelled = self.cancel(CancelReason::SessionEnded);
        self.ended = true;
        self.status = Status::Cancelled {
            reason: CancelReason::SessionEnded,
        };
        if cancelled {
            vec![Effect::Cancel]
        } else {
            Vec::new()
        }
    }

    /// Journals the cancellation of the outstanding decision, if there is one.
    fn cancel(&mut self, reason: CancelReason) -> bool {
        if !self.outstanding {
            return false;
        }
        self.outstanding = false;
        let mut record = self.record(RecordKind::Verdict, self.started);
        record.verdict = Some("cancelled".to_owned());
        record.reasons = vec![reason.code().to_owned()];
        self.append(record);
        true
    }

    fn record(&self, kind: RecordKind, tag: Option<PromptTag>) -> JournalRecord {
        let mut record = JournalRecord::new(kind, self.session_id.to_string());
        record.prompt_id = tag.map(|t| t.prompt_id.0);
        record.generation = tag.map(|t| t.generation);
        record.mode = Some(
            match self.context.mode {
                Mode::Recommend => "recommend",
                Mode::Observe | Mode::Delegate => "observe",
            }
            .to_owned(),
        );
        record.policy_revision = Some(self.context.policy_revision);
        record.decider = self.context.profile.decider.clone();
        record
    }

    fn append(&self, record: JournalRecord) {
        if let Err(error) = self.journal.append(&record) {
            log::warn!("The orchestrator journal could not be written: {error}");
        }
    }

    /// Drives the pipeline until the session ends. `decider` is used only in Recommend; Observe drops
    /// it. `view` gets the status and the open prompt after every change.
    pub async fn run(
        mut self,
        decider: Option<Arc<dyn Decider>>,
        mut outputs: UnboundedReceiver<ObserverOutput>,
        mut commands: UnboundedReceiver<Command>,
        view: watch::Sender<PipelineView>,
    ) {
        let decider = match self.context.mode {
            Mode::Recommend => decider,
            Mode::Observe | Mode::Delegate => None,
        };
        let (results_tx, mut results) = unbounded_channel::<JobResult>();
        let mut job: Option<JoinHandle<()>> = None;
        loop {
            let effects = tokio::select! {
                output = outputs.recv() => match output {
                    Some(output) => self.on_output(output),
                    None => self.session_ended(),
                },
                Some(command) = commands.recv() => match command {
                    Command::TakeOver => self.take_over(),
                    Command::Resume => self.resume(),
                },
                Some(result) = results.recv() => self.on_result(result),
            };
            for effect in effects {
                if let Some(running) = job.take() {
                    running.abort();
                }
                if let Effect::Start(request) = effect {
                    let context = self.context.clone();
                    let decider = decider.clone();
                    let results = results_tx.clone();
                    job = Some(tokio::spawn(async move {
                        let tag = request.tag;
                        let outcome = run_job(request, context, decider).await;
                        let _ = results.send(JobResult { tag, outcome });
                    }));
                }
            }
            view.send_replace(self.view());
            if self.ended {
                if let Some(running) = job.take() {
                    running.abort();
                }
                break;
            }
        }
    }
}

/// Policy, evidence and decider for one prompt generation.
async fn run_job(
    request: JobRequest,
    context: JobContext,
    decider: Option<Arc<dyn Decider>>,
) -> JobOutcome {
    let prepared = tokio::task::spawn_blocking(move || prepare(&request, &context)).await;
    let (verdict, packet) = match prepared {
        Ok(Prepared::Done(outcome)) => return outcome,
        Ok(Prepared::Ask { verdict, packet }) => (verdict, packet),
        Err(_) => {
            return JobOutcome::Escalated {
                verdict: None,
                reason: PendingReason::Internal,
                evidence: Vec::new(),
            };
        }
    };
    let evidence = packet
        .excerpts
        .iter()
        .map(|excerpt| EvidenceRef {
            reference: format!(
                "{}#L{}-{}",
                excerpt.rel_path, excerpt.lines.first, excerpt.lines.last
            ),
            digest: excerpt.sha256.clone(),
        })
        .collect();
    let Some(decider) = decider else {
        return JobOutcome::Escalated {
            verdict: Some(verdict),
            reason: PendingReason::NoDecider,
            evidence,
        };
    };
    let outcome = decider.decide(&packet).await;
    JobOutcome::Decided {
        verdict,
        outcome,
        evidence,
    }
}

enum Prepared {
    Done(JobOutcome),
    Ask {
        verdict: PolicyVerdict,
        packet: evidence::EvidencePacket,
    },
}

/// The blocking part of a job: the target check, the policy and the evidence packet.
fn prepare(request: &JobRequest, context: &JobContext) -> Prepared {
    let profile = &context.profile;
    let in_scope = request
        .prompt
        .operation
        .as_ref()
        .and_then(policy::path_target)
        .and_then(|target| target_in_scope(&profile.workspace_root, target));
    let verdict = policy::evaluate(
        &request.prompt,
        &request.eligibility,
        profile,
        in_scope,
        context.policy_revision,
    );
    if context.mode != Mode::Recommend {
        return Prepared::Done(JobOutcome::Observed { verdict });
    }
    if let Outcome::Escalate(reason) = verdict.outcome {
        return Prepared::Done(JobOutcome::Escalated {
            verdict: Some(verdict),
            reason: PendingReason::Policy { reason },
            evidence: Vec::new(),
        });
    }
    let input = DecisionInput {
        goal: profile.task.clone(),
        question: request.prompt.question.clone(),
        options: verdict
            .eligible
            .iter()
            .map(|option| OptionRef {
                id: option.ordinal.to_string(),
                label: option.label.clone(),
            })
            .collect(),
        terminal_rows: request.rows.clone(),
    };
    let secrets: Vec<&str> = context.secrets.iter().map(String::as_str).collect();
    match evidence::build(profile, &input, &secrets) {
        Ok(packet) => Prepared::Ask { verdict, packet },
        Err(error) => Prepared::Done(JobOutcome::Escalated {
            verdict: Some(verdict),
            reason: PendingReason::Evidence { error },
            evidence: Vec::new(),
        }),
    }
}

/// Whether `target` resolves inside `workspace_root` after symlinks and junctions, as ORC-09.1
/// resolves attachments. A file that does not exist yet is judged by its resolved parent folder.
/// `None` when either cannot be resolved.
pub fn target_in_scope(workspace_root: &Path, target: &str) -> Option<bool> {
    let root = fs::canonicalize(workspace_root).ok()?;
    let joined = workspace_root.join(target);
    let resolved = match fs::canonicalize(&joined) {
        Ok(resolved) => resolved,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let name = joined.file_name()?;
            fs::canonicalize(joined.parent()?).ok()?.join(name)
        }
        Err(_) => return None,
    };
    Some(resolved.starts_with(&root))
}

fn fill_verdict(record: &mut JournalRecord, verdict: &PolicyVerdict) {
    record.option_ids = verdict
        .eligible
        .iter()
        .map(|option| option.ordinal.to_string())
        .collect();
    record.policy_revision = Some(verdict.policy_revision);
    if let Outcome::Escalate(reason) = verdict.outcome {
        record.reasons = vec![format!("policy:{}", code(&reason))];
    }
}

fn reason_codes(reason: &PendingReason) -> Vec<String> {
    vec![match reason {
        PendingReason::Policy { reason } => format!("policy:{}", code(reason)),
        PendingReason::Evidence { error } => match error {
            EvidenceError::Attachment { reason, .. } => format!("evidence:{}", code(reason)),
            EvidenceError::OverBudget => "evidence:over_budget".to_owned(),
        },
        PendingReason::Decider { reason } => match reason {
            DeciderEscalation::ProviderError { code } => format!("decider:provider_error:{code}"),
            other => format!("decider:{}", code(other)),
        },
        PendingReason::NoDecider => "no_decider".to_owned(),
        PendingReason::Internal => "internal".to_owned(),
    }]
}

/// The snake_case name a value serializes to: a plain string, or the `kind` tag.
fn code<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        Ok(serde_json::Value::Object(map)) => map
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_owned(),
        _ => "unknown".to_owned(),
    }
}

#[cfg(test)]
#[path = "decision_tests.rs"]
mod tests;
