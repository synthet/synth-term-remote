//! Evidence packet for a decider (ORC-09.1): the task goal, the question, the eligible options,
//! recent terminal rows and the profile's attached files, inside the profile's byte budget.
//!
//! File and terminal text is evidence only. It never grants authority.

use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::ops::Range;
use std::path::{Component, Path};

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::config::Profile;

/// Stands in for each secret found in packet text.
pub const REDACTED: &str = "[redacted]";

/// The shortest piece of a secret that is redacted wherever it appears. A secret split over rows by
/// box borders, indentation or padding, or by a space or line break in a label, leaves no piece this
/// long or longer behind.
pub const MIN_FRAGMENT_CHARS: usize = 8;

/// One eligible option. The decider answers with `id`, so it is never redacted or cut.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OptionRef {
    pub id: String,
    pub label: String,
}

/// What the pipeline (ORC-10) knows about the live prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionInput {
    pub goal: String,
    pub question: String,
    pub options: Vec<OptionRef>,
    /// Visible rows, top to bottom.
    pub terminal_rows: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EvidencePacket {
    pub goal: String,
    pub question: String,
    pub options: Vec<OptionRef>,
    /// The most recent rows that fit, top to bottom.
    pub terminal_context: Vec<String>,
    pub excerpts: Vec<Excerpt>,
    /// Some terminal rows or file lines did not fit the budget.
    pub truncated: bool,
}

/// An attached file, or the leading lines of it that fit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Excerpt {
    /// Relative to the workspace root, with `/` separators.
    pub rel_path: String,
    pub lines: LineRange,
    /// Lowercase hex digest of the whole file, so a change outside `lines` also makes it stale.
    pub sha256: String,
    /// `None` when the profile does not send excerpts, or when no line fit the budget.
    pub text: Option<String>,
}

/// 1-based, inclusive. The lines in `text`, or the whole file when there is no text. Both are 0 for
/// an empty file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LineRange {
    pub first: u64,
    pub last: u64,
}

/// Why no packet was built. The caller escalates: a decision never rests on partial evidence that
/// the owner did not agree to. Neither variant carries an absolute path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceError {
    /// An attachment was refused.
    Attachment {
        rel_path: String,
        reason: RefuseReason,
    },
    /// The goal, question, options and file references alone exceed the budget. Those are never cut.
    OverBudget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefuseReason {
    Missing,
    /// It resolves outside the workspace root, for example through a symlink or junction.
    OutsideWorkspace,
    NotAFile,
    /// Its text would be sent, but it is not UTF-8.
    NotText,
    Unreadable,
}

/// An excerpt whose file changed, disappeared or now resolves elsewhere.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StaleExcerpt {
    pub rel_path: String,
}

/// Builds the packet for one prompt, or refuses. `secrets` are values that must not leave the
/// machine, such as the remote-control token.
///
/// The budget counts the bytes of every text, file reference and digest in the packet. Terminal rows
/// are kept first, newest first, because a screen is bounded and a file is not. Excerpts share the
/// rest in profile order. Reads files, so async callers need a blocking task.
pub fn build(
    profile: &Profile,
    input: &DecisionInput,
    secrets: &[&str],
) -> Result<EvidencePacket, EvidenceError> {
    let goal = redact(&input.goal, secrets);
    let question = redact(&input.question, secrets);
    let options: Vec<OptionRef> = input
        .options
        .iter()
        .map(|option| OptionRef {
            id: option.id.clone(),
            label: redact(&option.label, secrets),
        })
        .collect();
    let attachments: Vec<String> = profile.attachments.iter().map(|p| slashed(p)).collect();

    let fixed = goal.len()
        + question.len()
        + options
            .iter()
            .map(|o| o.id.len() + o.label.len())
            .sum::<usize>()
        + attachments
            .iter()
            .map(|a| a.len() + SHA256_HEX_LEN)
            .sum::<usize>();
    let mut room = usize::try_from(profile.budget.bytes)
        .unwrap_or(usize::MAX)
        .checked_sub(fixed)
        .ok_or(EvidenceError::OverBudget)?;
    let mut truncated = false;

    let mut terminal_context = redact_rows(&input.terminal_rows, secrets);
    let mut first_kept = terminal_context.len();
    while first_kept > 0 {
        let cost = terminal_context[first_kept - 1].len() + 1;
        if cost > room {
            truncated = true;
            break;
        }
        room -= cost;
        first_kept -= 1;
    }
    terminal_context.drain(..first_kept);

    let mut excerpts = Vec::new();
    for rel_path in attachments {
        let refuse = |reason| EvidenceError::Attachment {
            rel_path: rel_path.clone(),
            reason,
        };
        let keep = if profile.send_excerpts { room } else { 0 };
        let file = read_attachment(&profile.workspace_root, &rel_path, keep).map_err(refuse)?;
        let (text, last) = if profile.send_excerpts {
            let (text, lines) = leading_lines(&file, room, secrets).map_err(refuse)?;
            truncated |= lines < file.lines;
            room -= text.len();
            if lines == 0 && file.lines > 0 {
                (None, file.lines)
            } else {
                (Some(text), lines)
            }
        } else {
            (None, file.lines)
        };
        excerpts.push(Excerpt {
            rel_path,
            lines: LineRange {
                first: last.min(1),
                last,
            },
            sha256: file.sha256,
            text,
        });
    }

    Ok(EvidencePacket {
        goal,
        question,
        options,
        terminal_context,
        excerpts,
        truncated,
    })
}

/// Resolves and hashes each excerpt's file again, for a check just before an answer is applied
/// (ORC-14). A file that can no longer be read inside the root is stale too. Blocking, like
/// [`build`].
pub fn recheck(workspace_root: &Path, packet: &EvidencePacket) -> Vec<StaleExcerpt> {
    packet
        .excerpts
        .iter()
        .filter(|excerpt| {
            !read_attachment(workspace_root, &excerpt.rel_path, 0)
                .is_ok_and(|file| file.sha256 == excerpt.sha256)
        })
        .map(|excerpt| StaleExcerpt {
            rel_path: excerpt.rel_path.clone(),
        })
        .collect()
}

const SHA256_HEX_LEN: usize = 64;

/// The path as config gave it, with `/` separators and without `.` components.
fn slashed(path: &Path) -> String {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// One pass over an attached file.
struct AttachedFile {
    sha256: String,
    lines: u64,
    /// The first bytes, up to the requested number.
    head: Vec<u8>,
    /// The file is longer than `head`.
    cut: bool,
}

/// Opens the resolved target only when it lies inside the resolved root. The digest and the kept
/// bytes come from the same read, so they always describe the same content.
fn read_attachment(
    workspace_root: &Path,
    rel_path: &str,
    keep: usize,
) -> Result<AttachedFile, RefuseReason> {
    let resolve = |path: &Path| {
        fs::canonicalize(path).map_err(|error| match error.kind() {
            ErrorKind::NotFound => RefuseReason::Missing,
            _ => RefuseReason::Unreadable,
        })
    };
    let root = resolve(workspace_root)?;
    let target = resolve(&workspace_root.join(rel_path))?;
    // Compares whole components, so `root2` is not inside `root`.
    if !target.starts_with(&root) {
        return Err(RefuseReason::OutsideWorkspace);
    }
    let is_file = fs::metadata(&target)
        .map_err(|_| RefuseReason::Unreadable)?
        .is_file();
    if !is_file {
        return Err(RefuseReason::NotAFile);
    }

    let mut file = File::open(&target).map_err(|_| RefuseReason::Unreadable)?;
    let mut hasher = Sha256::new();
    let mut head = Vec::new();
    let (mut cut, mut newlines, mut last_byte) = (false, 0u64, b'\n');
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| RefuseReason::Unreadable)?;
        let chunk = &buffer[..read];
        let Some(&last) = chunk.last() else { break };
        last_byte = last;
        newlines += chunk.iter().filter(|b| **b == b'\n').count() as u64;
        hasher.update(chunk);
        let wanted = (keep - head.len()).min(chunk.len());
        head.extend_from_slice(&chunk[..wanted]);
        cut |= wanted < chunk.len();
    }
    Ok(AttachedFile {
        sha256: hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        lines: newlines + u64::from(last_byte != b'\n'),
        head,
        cut,
    })
}

/// The redacted leading lines that fit in `room` bytes, and how many there are. Only whole lines are
/// kept: a cut inside a line could split a secret, and its first half would no longer match.
fn leading_lines(
    file: &AttachedFile,
    room: usize,
    secrets: &[&str],
) -> Result<(String, u64), RefuseReason> {
    let whole = if file.cut {
        let end = file.head.iter().rposition(|b| *b == b'\n');
        &file.head[..end.map_or(0, |i| i + 1)]
    } else {
        &file.head[..]
    };
    let text = std::str::from_utf8(whole).map_err(|_| RefuseReason::NotText)?;
    let mut text = redact(text, secrets);
    let (mut end, mut lines) = (0, 0);
    for line in text.split_inclusive('\n') {
        if end + line.len() > room {
            break;
        }
        end += line.len();
        lines += 1;
    }
    text.truncate(end);
    Ok((text, lines))
}

pub(crate) fn redact(text: &str, secrets: &[&str]) -> String {
    redact_pieces(&[text], secrets).concat()
}

/// Redacts rows as one text, so a secret that the terminal wrapped onto the next row is found too.
/// Every row it touches gets a marker.
fn redact_rows(rows: &[String], secrets: &[&str]) -> Vec<String> {
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    redact_pieces(&rows, secrets)
}

fn redact_pieces(pieces: &[&str], secrets: &[&str]) -> Vec<String> {
    let joined = pieces.concat();
    let spans = secret_spans(&joined, secrets);
    let mut start = 0;
    pieces
        .iter()
        .map(|piece| {
            let end = start + piece.len();
            let mut out = String::new();
            let mut at = start;
            for span in &spans {
                if span.start < end && span.end > start {
                    out.push_str(&joined[at..span.start.max(at)]);
                    out.push_str(REDACTED);
                    at = span.end.min(end);
                }
            }
            out.push_str(&joined[at..end]);
            start = end;
            out
        })
        .collect()
}

/// Where the secrets occur, whole or as any piece of at least [`MIN_FRAGMENT_CHARS`] characters, in
/// order and without overlaps.
fn secret_spans(text: &str, secrets: &[&str]) -> Vec<Range<usize>> {
    let mut found: Vec<Range<usize>> = secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .flat_map(|secret| std::iter::once(*secret).chain(fragments(secret)))
        .flat_map(|needle| {
            text.match_indices(needle)
                .map(|(at, hit)| at..at + hit.len())
        })
        .collect();
    found.sort_by_key(|span| span.start);
    let mut spans: Vec<Range<usize>> = Vec::new();
    for span in found {
        match spans.last_mut() {
            Some(last) if span.start < last.end => last.end = last.end.max(span.end),
            _ => spans.push(span),
        }
    }
    spans
}

/// Every run of [`MIN_FRAGMENT_CHARS`] consecutive characters of `secret`. Any longer piece of the
/// secret contains one of them, so their matches together cover it.
fn fragments(secret: &str) -> impl Iterator<Item = &str> {
    let bounds: Vec<usize> = secret
        .char_indices()
        .map(|(at, _)| at)
        .chain([secret.len()])
        .collect();
    let count = bounds.len().saturating_sub(MIN_FRAGMENT_CHARS);
    (0..count).map(move |i| &secret[bounds[i]..bounds[i + MIN_FRAGMENT_CHARS]])
}

#[cfg(test)]
#[path = "evidence_tests.rs"]
mod tests;
