//! Append-only audit journal (ORC-08.2): `<data dir>/orchestrator/journal.jsonl`, one JSON record
//! per line, flushed after each record.
//!
//! The record type has no field for the server token, provider keys, question text, excerpts or
//! transcripts: evidence appears only as references and digests, and reasons as short codes.
//!
//! [`PendingStore`] (ORC-08.3) keeps the unresolved attempts beside it in `pending.json`, replaced
//! atomically on every change. An attempt that a restart interrupted between its intent and its
//! outcome becomes [`PendingState::Uncertain`] and is never dispatched again.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// What a record reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Verdict,
    Recommendation,
    Escalation,
    Takeover,
    AttemptStatus,
}

/// A piece of evidence by reference: where it came from and its digest, never its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EvidenceRef {
    /// A path relative to the workspace root, or another stable locator.
    pub reference: String,
    /// For example `sha256:<hex>`.
    pub digest: String,
}

/// One journal line (DESIGN §7). Fields that do not apply stay empty and are omitted.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JournalRecord {
    /// Unix seconds.
    pub ts: u64,
    pub kind: RecordKind,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub option_ids: Vec<String>,
    /// `proceed` or `escalate`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    /// Reason codes such as `no_matching_grant`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_revision: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<EvidenceRef>,
    /// Decider or provider and its version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_option: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_status: Option<String>,
    /// Who took over: `tray`, `remote` or `host`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub takeover_source: Option<String>,
}

impl JournalRecord {
    /// A record stamped with the current time and every optional field empty.
    pub fn new(kind: RecordKind, session_id: impl Into<String>) -> Self {
        Self {
            ts: unix_secs(),
            kind,
            session_id: session_id.into(),
            execution_id: None,
            prompt_id: None,
            generation: None,
            option_ids: Vec::new(),
            verdict: None,
            reasons: Vec::new(),
            mode: None,
            policy_revision: None,
            evidence: Vec::new(),
            decider: None,
            selected_option: None,
            attempt_id: None,
            attempt_status: None,
            takeover_source: None,
        }
    }
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The journal file, opened for appending.
pub struct Journal {
    path: PathBuf,
    file: Mutex<File>,
}

impl Journal {
    /// Opens or creates `<data_dir>/orchestrator/journal.jsonl` without truncating it. If the last
    /// record was torn (no final newline), the next record starts on a new line.
    pub fn open(data_dir: &Path) -> io::Result<Self> {
        let dir = data_dir.join("orchestrator");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("journal.jsonl");
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&path)?;
        if file.metadata()?.len() > 0 {
            let mut last = [0u8; 1];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                file.write_all(b"\n")?;
                file.flush()?;
            }
        }
        Ok(Self {
            path,
            file: Mutex::new(file),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one record as one line and flushes it.
    pub fn append(&self, record: &JournalRecord) -> io::Result<()> {
        let mut line = serde_json::to_vec(record).map_err(io::Error::other)?;
        line.push(b'\n');
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.write_all(&line)?;
        file.flush()
    }
}

/// Where an unresolved attempt stands. A resolved one has an [`Outcome`] and is no longer stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingState {
    /// The question is open and nothing is recommended yet.
    Open,
    Recommended,
    /// The intent to answer is on disk; the answer may or may not have been sent.
    Dispatching,
    /// The answer was sent and its result is not known yet.
    Submitted,
    /// Whether the answer arrived cannot be established. Only [`PendingStore::close`] ends this.
    Uncertain,
}

/// How an attempt ended. It is journaled and the attempt is dropped from `pending.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Host evidence shows that the answer was applied.
    Confirmed,
    /// The prompt closed after a submission, without evidence of which input closed it.
    ClosedUnconfirmed,
    Rejected,
    Cancelled,
    Escalated,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Outcome::Confirmed => "confirmed",
            Outcome::ClosedUnconfirmed => "closed_unconfirmed",
            Outcome::Rejected => "rejected",
            Outcome::Cancelled => "cancelled",
            Outcome::Escalated => "escalated",
        }
    }
}

/// One unresolved attempt: ids and its state, never question or option text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingRecord {
    pub attempt_id: Uuid,
    pub session_id: String,
    pub execution_id: Option<String>,
    pub prompt_id: Uuid,
    pub generation: u32,
    /// The recommended option id, then the one the intent names.
    pub selected_option: Option<String>,
    pub state: PendingState,
}

impl PendingRecord {
    /// Whether an answer may have been sent without a known result.
    fn in_flight(&self) -> bool {
        matches!(
            self.state,
            PendingState::Dispatching | PendingState::Submitted | PendingState::Uncertain
        )
    }

    fn journal_row(&self, status: &str) -> JournalRecord {
        JournalRecord {
            execution_id: self.execution_id.clone(),
            prompt_id: Some(self.prompt_id),
            generation: Some(self.generation),
            selected_option: self.selected_option.clone(),
            attempt_id: Some(self.attempt_id),
            attempt_status: Some(status.to_owned()),
            ..JournalRecord::new(RecordKind::AttemptStatus, self.session_id.clone())
        }
    }
}

/// The content of `pending.json`. Every section is required, so a file with a missing or malformed
/// one does not parse at all.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingFile {
    records: Vec<PendingRecord>,
    /// Owned by ORC-21, which defines its fields.
    loop_guard: serde_json::Map<String, serde_json::Value>,
    /// Owned by ORC-23, which defines its fields.
    promotion: serde_json::Map<String, serde_json::Value>,
}

/// Leave to send one answer. Only [`PendingStore::record_intent`] makes one, after the intent is on
/// disk and journaled.
#[derive(Debug)]
#[must_use]
pub struct DispatchPermit {
    attempt_id: Uuid,
}

impl DispatchPermit {
    pub fn attempt_id(&self) -> Uuid {
        self.attempt_id
    }
}

#[derive(Debug)]
pub enum PendingError {
    /// No unresolved attempt has this id.
    UnknownAttempt,
    /// The attempt is in this state, which does not allow the change.
    WrongState(PendingState),
    /// The attempt was loaded after a restart and its prompt has not been observed again.
    Suspended,
    /// The session has an attempt in flight or uncertain, or the last `pending.json` was lost.
    SessionUnresolved,
    /// `pending.json` or the journal could not be written.
    Io(io::Error),
}

impl From<io::Error> for PendingError {
    fn from(error: io::Error) -> Self {
        PendingError::Io(error)
    }
}

/// The unresolved attempts of every session, in `<data dir>/orchestrator/pending.json`.
///
/// A change is saved before it counts: if the save fails, the store keeps its earlier state.
pub struct PendingStore {
    path: PathBuf,
    journal: Arc<Journal>,
    /// `pending.json` could not be parsed when this store opened, so any session may have had an
    /// answer in flight. Holds until the store is opened again.
    lost: bool,
    /// Locked across each save, so replacements of the file never overlap.
    state: Mutex<StoreState>,
}

struct StoreState {
    file: PendingFile,
    /// Undispatched attempts from before a restart, until [`PendingStore::reobserved`].
    suspended: HashSet<Uuid>,
}

impl PendingStore {
    /// Loads `<data_dir>/orchestrator/pending.json`; a missing file is an empty store. Attempts that
    /// were in flight become uncertain. A file that does not parse is moved aside to
    /// `pending.json.corrupt-<unix seconds>`, and every session is then uncertain.
    pub fn open(data_dir: &Path, journal: Arc<Journal>) -> io::Result<Self> {
        let dir = data_dir.join("orchestrator");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("pending.json");
        let mut lost = false;
        let mut file = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(file) => file,
                Err(error) => {
                    // The position only: the message can quote the file.
                    log::error!(
                        "pending.json does not parse at line {}, column {}; it is moved aside and \
                         every session is uncertain",
                        error.line(),
                        error.column()
                    );
                    move_aside(&path)?;
                    lost = true;
                    PendingFile::default()
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => PendingFile::default(),
            Err(error) => return Err(error),
        };

        let mut suspended = HashSet::new();
        let mut interrupted = false;
        for record in &mut file.records {
            match record.state {
                PendingState::Open | PendingState::Recommended => {
                    suspended.insert(record.attempt_id);
                }
                PendingState::Dispatching | PendingState::Submitted => {
                    record.state = PendingState::Uncertain;
                    // Before the save: a crash in between repeats the row instead of losing it.
                    journal.append(&record.journal_row("uncertain"))?;
                    interrupted = true;
                }
                PendingState::Uncertain => {}
            }
        }
        if interrupted {
            save(&path, &file)?;
        }
        Ok(Self {
            path,
            journal,
            lost,
            state: Mutex::new(StoreState { file, suspended }),
        })
    }

    /// Every unresolved attempt, oldest first.
    pub fn records(&self) -> Vec<PendingRecord> {
        self.state().file.records.clone()
    }

    /// Whether an earlier answer to this session may have arrived without a known result.
    pub fn is_uncertain(&self, session_id: &str) -> bool {
        self.lost
            || self
                .state()
                .file
                .records
                .iter()
                .any(|r| r.session_id == session_id && r.state == PendingState::Uncertain)
    }

    /// Stores a newly opened question and returns its attempt id.
    pub fn add(
        &self,
        session_id: impl Into<String>,
        execution_id: Option<String>,
        prompt_id: Uuid,
        generation: u32,
    ) -> Result<Uuid, PendingError> {
        let attempt_id = Uuid::new_v4();
        let mut state = self.state();
        let mut next = state.file.clone();
        next.records.push(PendingRecord {
            attempt_id,
            session_id: session_id.into(),
            execution_id,
            prompt_id,
            generation,
            selected_option: None,
            state: PendingState::Open,
        });
        self.replace(&mut state, next)?;
        Ok(attempt_id)
    }

    /// Lifts the suspension of an undispatched attempt after a restart, once its prompt has been
    /// observed live again.
    pub fn reobserved(&self, attempt_id: Uuid) -> Result<(), PendingError> {
        let mut state = self.state();
        find(
            &state.file,
            attempt_id,
            &[PendingState::Open, PendingState::Recommended],
        )?;
        state.suspended.remove(&attempt_id);
        Ok(())
    }

    pub fn recommend(&self, attempt_id: Uuid, option_id: &str) -> Result<(), PendingError> {
        let mut state = self.state();
        let index = find(&state.file, attempt_id, &[PendingState::Open])?;
        let mut next = state.file.clone();
        next.records[index].state = PendingState::Recommended;
        next.records[index].selected_option = Some(option_id.to_owned());
        self.replace(&mut state, next)?;
        Ok(())
    }

    /// Records the intent to answer with `option_id`. The permit to send exists only once the
    /// intent is saved and journaled. If only the journal fails, the attempt stays `Dispatching`
    /// and can only be closed.
    pub fn record_intent(
        &self,
        attempt_id: Uuid,
        option_id: &str,
    ) -> Result<DispatchPermit, PendingError> {
        let mut state = self.state();
        let index = find(
            &state.file,
            attempt_id,
            &[PendingState::Open, PendingState::Recommended],
        )?;
        if state.suspended.contains(&attempt_id) {
            return Err(PendingError::Suspended);
        }
        let mut next = state.file.clone();
        let session_id = &next.records[index].session_id;
        if self.lost
            || next
                .records
                .iter()
                .any(|r| r.session_id == *session_id && r.in_flight())
        {
            return Err(PendingError::SessionUnresolved);
        }
        next.records[index].state = PendingState::Dispatching;
        next.records[index].selected_option = Some(option_id.to_owned());
        self.replace(&mut state, next)?;
        self.journal
            .append(&state.file.records[index].journal_row("dispatching"))?;
        Ok(DispatchPermit { attempt_id })
    }

    /// The answer was sent.
    pub fn submitted(&self, attempt_id: Uuid) -> Result<(), PendingError> {
        self.advance(
            attempt_id,
            &[PendingState::Dispatching],
            PendingState::Submitted,
            "submitted",
        )
    }

    /// The outcome of an answer that may have been sent cannot be established.
    pub fn uncertain(&self, attempt_id: Uuid) -> Result<(), PendingError> {
        self.advance(
            attempt_id,
            &[PendingState::Dispatching, PendingState::Submitted],
            PendingState::Uncertain,
            "uncertain",
        )
    }

    /// Journals the outcome and drops the attempt. For an uncertain attempt this is the review that
    /// lets its session be answered again.
    pub fn close(&self, attempt_id: Uuid, outcome: Outcome) -> Result<(), PendingError> {
        let mut state = self.state();
        let index = state
            .file
            .records
            .iter()
            .position(|r| r.attempt_id == attempt_id)
            .ok_or(PendingError::UnknownAttempt)?;
        let mut next = state.file.clone();
        let record = next.records.remove(index);
        // Before the save: a crash in between leaves the attempt stored, never unrecorded.
        self.journal.append(&record.journal_row(outcome.as_str()))?;
        self.replace(&mut state, next)?;
        state.suspended.remove(&attempt_id);
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, StoreState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn advance(
        &self,
        attempt_id: Uuid,
        from: &[PendingState],
        to: PendingState,
        status: &str,
    ) -> Result<(), PendingError> {
        let mut state = self.state();
        let index = find(&state.file, attempt_id, from)?;
        let mut next = state.file.clone();
        next.records[index].state = to;
        self.replace(&mut state, next)?;
        self.journal
            .append(&state.file.records[index].journal_row(status))?;
        Ok(())
    }

    /// Makes `next` the current state once it is saved.
    fn replace(&self, state: &mut StoreState, next: PendingFile) -> io::Result<()> {
        save(&self.path, &next)?;
        state.file = next;
        Ok(())
    }
}

/// The index of the attempt, if it is in one of the `allowed` states.
fn find(
    file: &PendingFile,
    attempt_id: Uuid,
    allowed: &[PendingState],
) -> Result<usize, PendingError> {
    let index = file
        .records
        .iter()
        .position(|r| r.attempt_id == attempt_id)
        .ok_or(PendingError::UnknownAttempt)?;
    let state = file.records[index].state;
    if !allowed.contains(&state) {
        return Err(PendingError::WrongState(state));
    }
    Ok(index)
}

/// Replaces `path` with all sections of `file`: a synced temporary file in the same directory,
/// renamed over it. `std::fs::rename` replaces an existing file on Windows too, and fails there
/// while another process holds it without delete sharing.
fn save(path: &Path, file: &PendingFile) -> io::Result<()> {
    let bytes = serde_json::to_vec(file).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    let mut out = File::create(&tmp)?;
    out.write_all(&bytes)?;
    out.sync_all()?;
    drop(out);
    std::fs::rename(&tmp, path)
}

/// Moves an unparseable `pending.json` to the first free `pending.json.corrupt-<unix seconds>`.
fn move_aside(path: &Path) -> io::Result<()> {
    let mut ts = unix_secs();
    loop {
        let aside = path.with_extension(format!("json.corrupt-{ts}"));
        if !aside.try_exists()? {
            return std::fs::rename(path, aside);
        }
        ts += 1;
    }
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;
