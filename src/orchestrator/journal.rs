//! Append-only audit journal (ORC-08.2): `<data dir>/orchestrator/journal.jsonl`, one JSON record
//! per line, flushed after each record.
//!
//! The record type has no field for the server token, provider keys, question text, excerpts or
//! transcripts: evidence appears only as references and digests, and reasons as short codes.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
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
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Self {
            ts,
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

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;
