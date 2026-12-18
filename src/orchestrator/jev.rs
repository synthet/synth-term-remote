//! Jev decider (ORC-09.2): asks a trusted Jev MCP server, over its stdio, to choose one of the
//! options the policy (ORC-08) left eligible.
//!
//! A decider only picks among options that were already allowed; its answer never widens what may
//! be sent. `ask_user`, a choice that was not offered, a provider error, a timeout, a child that
//! exits and anything malformed all escalate to the user. Confidence is recorded, never acted on.
//!
//! The child is started from the `[deciders.<name>]` Jev table alone (its absolute `command` and
//! `args`), with a cleared environment that passes only `CHILD_ENV`, no remote-control token, no
//! console window and stderr discarded. One child is reused; replies are matched to calls by
//! JSON-RPC id. A call that times out kills the child, so a late reply can never answer another
//! call, and the next call starts a new one.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, oneshot};
use tokio::time::{Instant, timeout_at};

use super::config;
use super::evidence::EvidencePacket;

/// The criterion every request adds beside the options. Choosing it escalates.
pub const ASK_USER: &str = "ask_user";
/// DESIGN.md §6.
pub const ASK_USER_LABEL: &str = "The supplied evidence cannot resolve this choice";
/// DESIGN.md §6.
pub const INSTRUCTIONS: &str = "Select the offered option supported by the task and evidence. Choose ask_user if evidence is insufficient or contradictory.";
/// The answer is read at `result.answers[QUESTION_ID]`.
pub const QUESTION_ID: &str = "decision";
pub const TOOL: &str = "jev_choice";
/// The newest revision the pinned jev-mcp (MCP SDK 2.x) accepts through `initialize`.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// The only variables the child inherits (names compared without case). The provider key reaches
/// the child this way and nowhere else.
pub const CHILD_ENV: [&str; 15] = [
    "SYSTEMROOT",
    "WINDIR",
    "PATH",
    "PATHEXT",
    "TEMP",
    "TMP",
    "HOME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "JEV_TOKEN",
    "TYPESAFE_API_KEY",
    "JEV_MODEL",
    "JEV_TIMEOUT_SECONDS",
    "JEV_ENV_FILE",
];
/// Removed from the child even if `CHILD_ENV` ever named them.
pub const TOKEN_ENV: [&str; 2] = ["SYNTH_RC_TOKEN", "SYNTH_RC_TOKEN_FILE"];
/// A longer reply line ends the connection.
pub const MAX_REPLY_BYTES: usize = 1024 * 1024;
const MAX_CODE_CHARS: usize = 64;
const MAX_MODEL_CHARS: usize = 128;
/// `CREATE_NO_WINDOW`: a console child gets no console window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Chooses one eligible option, or escalates.
pub trait Decider: Send + Sync {
    fn decide<'a>(&'a self, packet: &'a EvidencePacket) -> BoxFuture<'a, DeciderOutcome>;
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum DeciderOutcome {
    Choose {
        option_id: String,
        /// Absent when the provider sent none. Never used to widen authority.
        confidence: Option<f64>,
        stage: Stage,
    },
    Escalate {
        reason: DeciderEscalation,
        stage: Stage,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeciderEscalation {
    /// The decider chose `ask_user`.
    AskUser,
    /// The choice was not one of the offered option ids.
    InvalidOption,
    /// The envelope had `ok: false`. Only the code is kept, cut to identifier characters.
    ProviderError { code: String },
    /// The child could not start, or exited before answering.
    ChildExited,
    /// No answer within `timeout_secs`.
    Timeout,
    /// Anything malformed, including an option id that equals `ask_user`.
    Protocol,
}

/// What one decider stage reports about itself, for the journal. Metrics the provider did not
/// report stay absent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Stage {
    pub kind: &'static str,
    pub model: Option<String>,
    pub usage: Option<Usage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl Stage {
    fn jev() -> Self {
        Self {
            kind: "jev",
            model: None,
            usage: None,
        }
    }
}

/// The Jev decider. No `Debug`: it holds the child's environment, provider key included.
pub struct JevStdioDecider {
    command: PathBuf,
    args: Vec<String>,
    timeout: Duration,
    env: Vec<(OsString, OsString)>,
    connection: Mutex<Option<Arc<Connection>>>,
    next_id: AtomicU64,
}

impl JevStdioDecider {
    /// The command, args and timeout come only from this table (ORC-09/AC-12).
    pub fn new(settings: &config::JevDecider) -> Self {
        Self::with_parent_env(settings, std::env::vars_os())
    }

    fn with_parent_env(
        settings: &config::JevDecider,
        parent: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Self {
        Self {
            command: settings.command.clone(),
            args: settings.args.clone(),
            timeout: Duration::from_secs(settings.timeout_secs),
            env: parent
                .into_iter()
                .filter(|(name, _)| inherited(name))
                .collect(),
            connection: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    async fn decide_now(&self, packet: &EvidencePacket) -> DeciderOutcome {
        let escalate = |reason, stage| DeciderOutcome::Escalate { reason, stage };
        let Some((criteria, offered)) = criteria(packet) else {
            return escalate(DeciderEscalation::Protocol, Stage::jev());
        };
        let params = json!({
            "name": TOOL,
            "arguments": {
                "question_id": QUESTION_ID,
                "instructions": INSTRUCTIONS,
                "state": state(packet),
                "criteria": criteria,
            },
        });
        let deadline = Instant::now() + self.timeout;
        let connection = match timeout_at(deadline, self.connection()).await {
            Ok(Ok(connection)) => connection,
            Ok(Err(reason)) => return escalate(reason, Stage::jev()),
            Err(_) => return escalate(DeciderEscalation::Timeout, Stage::jev()),
        };
        let reply =
            match timeout_at(deadline, self.request(&connection, "tools/call", params)).await {
                Ok(Ok(reply)) => reply,
                Ok(Err(reason)) => {
                    self.discard(&connection).await;
                    return escalate(reason, Stage::jev());
                }
                Err(_) => {
                    self.discard(&connection).await;
                    return escalate(DeciderEscalation::Timeout, Stage::jev());
                }
            };
        read_reply(&reply, &offered)
    }

    /// The running child, or a new one after the handshake.
    async fn connection(&self) -> Result<Arc<Connection>, DeciderEscalation> {
        let mut slot = self.connection.lock().await;
        if let Some(connection) = slot.as_ref().filter(|c| c.is_alive()) {
            return Ok(connection.clone());
        }
        *slot = None;
        let connection = self.spawn()?;
        let init = self
            .request(
                &connection,
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "synth-remote-orchestrator", "version": env!("CARGO_PKG_VERSION")},
                }),
            )
            .await?;
        if init["result"]["protocolVersion"].as_str().is_none() {
            connection.kill();
            return Err(DeciderEscalation::Protocol);
        }
        connection
            .send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await?;
        *slot = Some(connection.clone());
        Ok(connection)
    }

    fn spawn(&self) -> Result<Arc<Connection>, DeciderEscalation> {
        let mut command = Command::new(&self.command);
        command
            .args(&self.args)
            .env_clear()
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for name in TOKEN_ENV {
            command.env_remove(name);
        }
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let mut child = command.spawn().map_err(|error| {
            log::warn!(
                "The Jev decider {} did not start: {error}",
                self.command.display()
            );
            DeciderEscalation::ChildExited
        })?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(DeciderEscalation::ChildExited);
        };
        let pending = Arc::new(StdMutex::new(Some(HashMap::new())));
        tokio::spawn(read_replies(stdout, pending.clone()));
        Ok(Arc::new(Connection {
            stdin: Mutex::new(stdin),
            pending,
            child: StdMutex::new(child),
        }))
    }

    async fn request(
        &self,
        connection: &Connection,
        method: &str,
        params: Value,
    ) -> Result<Value, DeciderEscalation> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        match connection.pending.lock().unwrap().as_mut() {
            Some(pending) => pending.insert(id, tx),
            None => return Err(DeciderEscalation::ChildExited),
        };
        connection
            .send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        rx.await.map_err(|_| DeciderEscalation::ChildExited)
    }

    /// Kills the child after a timeout or failure, so the next call starts a new one.
    async fn discard(&self, connection: &Arc<Connection>) {
        connection.kill();
        let mut slot = self.connection.lock().await;
        if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, connection)) {
            *slot = None;
        }
    }
}

impl Decider for JevStdioDecider {
    fn decide<'a>(&'a self, packet: &'a EvidencePacket) -> BoxFuture<'a, DeciderOutcome> {
        Box::pin(self.decide_now(packet))
    }
}

/// Calls waiting for a reply, by id. `None` once the child's output ended.
type Pending = Arc<StdMutex<Option<HashMap<u64, oneshot::Sender<Value>>>>>;

struct Connection {
    stdin: Mutex<ChildStdin>,
    pending: Pending,
    child: StdMutex<Child>,
}

impl Connection {
    fn is_alive(&self) -> bool {
        self.pending.lock().unwrap().is_some()
    }

    fn kill(&self) {
        let _ = self.child.lock().unwrap().start_kill();
    }

    async fn send(&self, message: &Value) -> Result<(), DeciderEscalation> {
        let mut line = message.to_string();
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|_| DeciderEscalation::ChildExited)?;
        stdin
            .flush()
            .await
            .map_err(|_| DeciderEscalation::ChildExited)
    }
}

/// Hands each reply to the call with its id. When the output ends, or a line is too long or not
/// JSON, every waiting call sees the child as gone.
async fn read_replies(stdout: ChildStdout, pending: Pending) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        let limit = MAX_REPLY_BYTES as u64 + 1;
        match (&mut reader).take(limit).read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) if line.len() > MAX_REPLY_BYTES => break,
            Ok(_) => {}
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            break;
        };
        if message.get("method").is_some() {
            continue; // a notification or request from the server
        }
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let waiting = pending.lock().unwrap().as_mut().and_then(|p| p.remove(&id));
        if let Some(waiting) = waiting {
            let _ = waiting.send(message);
        }
    }
    pending.lock().unwrap().take();
}

fn inherited(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        CHILD_ENV
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(name))
            && !TOKEN_ENV
                .iter()
                .any(|token| token.eq_ignore_ascii_case(name))
    })
}

/// Each option id with its label, plus `ask_user`. `None` when there is nothing to offer, an id
/// repeats, or an id is `ask_user` itself.
fn criteria(packet: &EvidencePacket) -> Option<(Map<String, Value>, Vec<String>)> {
    let mut criteria = Map::new();
    for option in &packet.options {
        if option.id == ASK_USER || criteria.contains_key(&option.id) {
            return None;
        }
        criteria.insert(option.id.clone(), json!(option.label));
    }
    if criteria.is_empty() {
        return None;
    }
    let offered = criteria.keys().cloned().collect();
    criteria.insert(ASK_USER.to_owned(), json!(ASK_USER_LABEL));
    Some((criteria, offered))
}

fn state(packet: &EvidencePacket) -> Value {
    let evidence: Vec<Value> = packet
        .excerpts
        .iter()
        .enumerate()
        .map(|(index, excerpt)| {
            let mut item = json!({
                "id": format!("E{}", index + 1),
                "path": excerpt.rel_path,
                "lines": [excerpt.lines.first, excerpt.lines.last],
                "sha256": excerpt.sha256,
            });
            if let Some(text) = &excerpt.text {
                item["text"] = json!(text);
            }
            item
        })
        .collect();
    json!({
        "goal": packet.goal,
        "question": packet.question,
        "terminal_context": packet.terminal_context,
        "evidence": evidence,
        "truncated": packet.truncated,
    })
}

fn read_reply(reply: &Value, offered: &[String]) -> DeciderOutcome {
    let mut stage = Stage::jev();
    let result = (|| {
        let result = reply.get("result").ok_or(DeciderEscalation::Protocol)?;
        if result["isError"] == json!(true) {
            return Err(DeciderEscalation::Protocol);
        }
        let envelope = match result.get("structuredContent") {
            Some(envelope) if envelope.is_object() => envelope.clone(),
            _ => text_envelope(result).ok_or(DeciderEscalation::Protocol)?,
        };
        match envelope["ok"].as_bool() {
            Some(true) => {}
            Some(false) => {
                return Err(DeciderEscalation::ProviderError {
                    code: safe_code(envelope["error"]["code"].as_str().unwrap_or("")),
                });
            }
            None => return Err(DeciderEscalation::Protocol),
        }
        let judgment = &envelope["result"];
        stage.model = judgment["model"]
            .as_str()
            .map(|model| model.chars().take(MAX_MODEL_CHARS).collect());
        stage.usage = match (
            judgment["usage"]["input_tokens"].as_u64(),
            judgment["usage"]["output_tokens"].as_u64(),
        ) {
            (Some(input_tokens), Some(output_tokens)) => Some(Usage {
                input_tokens,
                output_tokens,
            }),
            _ => None,
        };
        let answer = &judgment["answers"][QUESTION_ID];
        let choice = answer["choice"]
            .as_str()
            .ok_or(DeciderEscalation::Protocol)?;
        let confidence = match &answer["confidence"] {
            Value::Null => None,
            value => match value.as_f64() {
                Some(c) if (0.0..=1.0).contains(&c) => Some(c),
                _ => return Err(DeciderEscalation::Protocol),
            },
        };
        if choice == ASK_USER {
            return Err(DeciderEscalation::AskUser);
        }
        if !offered.iter().any(|id| id == choice) {
            return Err(DeciderEscalation::InvalidOption);
        }
        Ok((choice.to_owned(), confidence))
    })();
    match result {
        Ok((option_id, confidence)) => DeciderOutcome::Choose {
            option_id,
            confidence,
            stage,
        },
        Err(reason) => DeciderOutcome::Escalate { reason, stage },
    }
}

/// The envelope from the first text block, for a server that sends no structured content.
fn text_envelope(result: &Value) -> Option<Value> {
    let text = result["content"]
        .as_array()?
        .iter()
        .find(|block| block["type"] == "text")?["text"]
        .as_str()?;
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object)
}

/// Identifier characters only, at most `MAX_CODE_CHARS`; `unknown` when nothing is left.
fn safe_code(code: &str) -> String {
    let code: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(MAX_CODE_CHARS)
        .collect();
    if code.is_empty() {
        "unknown".to_owned()
    } else {
        code
    }
}

#[cfg(test)]
#[path = "jev_tests.rs"]
mod tests;
