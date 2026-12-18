//! Session supervisor (ORC-10.2): the tasks behind one enrolled session, the decider pool every
//! session shares, and what the tray reads.
//!
//! An enrolled session runs three tasks on the server's runtime:
//! - [`Observer::run`](super::observer::Observer::run) over the hub's passive observer channel
//!   (ORC-04, ORC-05.4);
//! - [`relay`], which answers the observer's resync requests through the hub and passes everything
//!   else on. It is the only task that holds the hub, and it calls nothing but
//!   `Hub::resync_observer`;
//! - [`SessionPipeline::run`](super::decision::SessionPipeline::run) (ORC-10.1), which holds no
//!   hub, sharer or upstream handle.
//!
//! Stopping a session detaches its observer. The channels close in turn and the pipeline ends as it
//! does for a closed session, cancelling its decision; no task is aborted from outside.
//!
//! Decider calls from every session share one [`Semaphore`] of `max_concurrent_decisions`
//! permits. A job holds a permit only while its decider runs, so a slow decision in one session
//! takes one permit and never holds another session's task. The pool is sized when the
//! orchestrator starts; a reload does not resize it.

use std::sync::Arc;

use session_sharing_protocol::common::SessionId;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;

use super::config::Mode;
use super::decision::{Command, PipelineView, PromptView, Status};
use super::evidence::EvidencePacket;
use super::jev::{BoxFuture, Decider, DeciderEscalation, DeciderOutcome, Stage};
use super::observer::ObserverOutput;
use crate::hub::{ConnId, Hub};

/// Notices kept until drained; the oldest is dropped first.
pub const MAX_NOTICES: usize = 64;

/// A recommendation or a pending human decision, in the order they happened.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub session_id: SessionId,
    pub host: Option<String>,
    pub profile: String,
    /// `Recommended` or `Escalated`.
    pub status: Status,
    /// The prompt `status` is about.
    pub prompt: Option<PromptView>,
}

/// One live session as the tray shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionView {
    pub session_id: SessionId,
    pub host: Option<String>,
    pub pwd: Option<String>,
    pub sharer_connected: bool,
    /// Set while the session is enrolled.
    pub enrolled: Option<EnrolledView>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnrolledView {
    pub profile: String,
    /// The profile's task, with the secrets redacted.
    pub task: String,
    pub mode: Mode,
    pub status: Status,
    pub prompt: Option<PromptView>,
}

/// The supervisor's record of an enrolled session's tasks.
pub(crate) struct Running {
    /// Tells this run from a later enrollment of the same session.
    pub id: u64,
    pub observer: ConnId,
    pub profile: String,
    pub task: String,
    pub mode: Mode,
    pub commands: UnboundedSender<Command>,
    pub view: watch::Receiver<PipelineView>,
}

/// A decider that holds one permit of the shared pool while it decides.
pub(crate) struct Pooled {
    inner: Arc<dyn Decider>,
    permits: Arc<Semaphore>,
}

impl Pooled {
    pub fn new(inner: Arc<dyn Decider>, permits: Arc<Semaphore>) -> Self {
        Self { inner, permits }
    }
}

impl Decider for Pooled {
    fn decide<'a>(&'a self, packet: &'a EvidencePacket) -> BoxFuture<'a, DeciderOutcome> {
        Box::pin(async move {
            // The pool is never closed; if it were, nothing is decided.
            let Ok(_permit) = self.permits.acquire().await else {
                return DeciderOutcome::Escalate {
                    reason: DeciderEscalation::Protocol,
                    stage: Stage {
                        kind: "pool",
                        model: None,
                        usage: None,
                    },
                };
            };
            self.inner.decide(packet).await
        })
    }
}

/// Passes observer outputs to the pipeline and answers resync requests through the hub. Ends when
/// either side closes.
pub(crate) async fn relay(
    hub: Arc<Hub>,
    session_id: SessionId,
    observer: ConnId,
    mut outputs: UnboundedReceiver<ObserverOutput>,
    pipeline: UnboundedSender<ObserverOutput>,
) {
    while let Some(output) = outputs.recv().await {
        match output {
            ObserverOutput::ResyncRequested { after } => {
                hub.resync_observer(session_id, observer, after);
            }
            output => {
                if pipeline.send(output).is_err() {
                    return;
                }
            }
        }
    }
}
