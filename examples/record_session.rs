//! Records a shared session as a plain viewer, for offline fixtures (ORC-03).
//!
//! Joins the session like any viewer, writes every downstream message verbatim as one
//! `viewer::DownstreamMessage` JSON line, and writes a `<out>.meta.json` sidecar when it stops.
//! It sends only `Initialize` and a periodic `Ping`: no size report, input or role request, so
//! the shared terminal behaves as if it were not there. PTY bytes stay LZ4-framed, as received.
//!
//! ```text
//! SYNTH_RC_TOKEN=... record_session <host:port> <session_id> <out.jsonl> [--meta key=value]... [--option scope:label]...
//! ```
//!
//! `--meta` fills the sidecar fields a person knows about the capture: `claude_code_version`,
//! `synth_term_version`, `synth_term_commit`, `capture_mode`, `menu_kind`, `chosen_option`.
//! `--option` lists the menu's options in screen order as `options`, each a label and the
//! recognizer's scope name (`once`, `persistent`, `reject`, `plain` or `free_text`); the label is
//! everything after the first colon. Unset fields, `options` included, are written as `null`. It stops when the session ends, the connection closes or on
//! Ctrl+C, and exits non-zero if the session was never joined. The token is read from the
//! environment only and is never written to the output, the sidecar or the console.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use session_sharing_protocol::common::{FeatureSupport, UserID};
use session_sharing_protocol::viewer;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const META_KEYS: &[&str] = &[
    "claude_code_version",
    "synth_term_version",
    "synth_term_commit",
    "capture_mode",
    "menu_kind",
    "chosen_option",
];
/// `OptionScope` in `src/orchestrator/recognize/mod.rs`, as serialized.
const OPTION_SCOPES: &[&str] = &["once", "persistent", "reject", "plain", "free_text"];
const PING_INTERVAL: Duration = Duration::from_secs(30);

struct Args {
    host: String,
    session_id: uuid::Uuid,
    out: PathBuf,
    meta: BTreeMap<String, String>,
    /// `(scope, label)` in screen order.
    options: Vec<(String, String)>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let usage = "usage: record_session <host:port> <session_id> <out.jsonl> [--meta key=value]... [--option scope:label]...";
    let host = args.next().ok_or(usage)?;
    let session_id = args.next().ok_or(usage)?;
    let session_id = uuid::Uuid::parse_str(&session_id).map_err(|_| "session_id is not a UUID")?;
    let out = PathBuf::from(args.next().ok_or(usage)?);
    let mut meta = BTreeMap::new();
    let mut options = Vec::new();
    while let Some(arg) = args.next() {
        if arg == "--option" {
            let spec = args.next().ok_or("--option needs scope:label")?;
            let (scope, label) = spec.split_once(':').ok_or("--option needs scope:label")?;
            if !OPTION_SCOPES.contains(&scope) {
                return Err(format!(
                    "unknown option scope {scope}; known: {}",
                    OPTION_SCOPES.join(", ")
                ));
            }
            if label.is_empty() {
                return Err("--option needs a label after the scope".to_owned());
            }
            options.push((scope.to_owned(), label.to_owned()));
            continue;
        }
        if arg != "--meta" {
            return Err(format!("unknown argument {arg}"));
        }
        let pair = args.next().ok_or("--meta needs key=value")?;
        let (key, value) = pair.split_once('=').ok_or("--meta needs key=value")?;
        if !META_KEYS.contains(&key) {
            return Err(format!(
                "unknown --meta key {key}; known: {}",
                META_KEYS.join(", ")
            ));
        }
        meta.insert(key.to_owned(), value.to_owned());
    }
    Ok(Args {
        host,
        session_id,
        out,
        meta,
        options,
    })
}

/// `capture.jsonl` gets `capture.meta.json`.
fn sidecar_path(out: &Path) -> PathBuf {
    out.with_extension("meta.json")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Written when recording starts and again when it stops, so a recorder that is killed still
/// leaves its capture fields behind (`end` stays `recording`).
fn write_sidecar(
    args: &Args,
    started_at: u64,
    progress: Option<(u64, u64, End)>,
) -> Result<(), String> {
    let mut meta = serde_json::Map::new();
    meta.insert("recorder".into(), "record_session".into());
    meta.insert("session_id".into(), args.session_id.to_string().into());
    meta.insert("os".into(), std::env::consts::OS.into());
    meta.insert("started_at".into(), started_at.into());
    let (ended_at, messages, skipped, end) = match progress {
        Some((messages, skipped, end)) => (
            unix_now().into(),
            messages.into(),
            skipped.into(),
            end.as_str(),
        ),
        None => (
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
            "recording",
        ),
    };
    meta.insert("ended_at".into(), ended_at);
    meta.insert("messages".into(), messages);
    meta.insert("skipped".into(), skipped);
    meta.insert("end".into(), end.into());
    for key in META_KEYS {
        let value = args
            .meta
            .get(*key)
            .map_or(serde_json::Value::Null, |v| v.as_str().into());
        meta.insert((*key).into(), value);
    }
    let options = if args.options.is_empty() {
        serde_json::Value::Null
    } else {
        args.options
            .iter()
            .map(|(scope, label)| serde_json::json!({ "label": label, "scope": scope }))
            .collect()
    };
    meta.insert("options".into(), options);
    let sidecar = sidecar_path(&args.out);
    let json =
        serde_json::to_string_pretty(&serde_json::Value::Object(meta)).expect("meta serializes");
    std::fs::write(&sidecar, json + "\n")
        .map_err(|err| format!("cannot write {}: {err}", sidecar.display()))
}

#[derive(Clone, Copy)]
enum End {
    SessionEnded,
    Closed,
    Interrupted,
}

impl End {
    fn as_str(self) -> &'static str {
        match self {
            End::SessionEnded => "session_ended",
            End::Closed => "closed",
            End::Interrupted => "interrupted",
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    let token = match std::env::var("SYNTH_RC_TOKEN") {
        Ok(token) if !token.trim().is_empty() => token.trim().to_owned(),
        _ => {
            eprintln!("set SYNTH_RC_TOKEN to the server token");
            return ExitCode::from(2);
        }
    };

    let url = format!(
        "ws://{}/sessions/join/{}?client=recorder",
        args.host, args.session_id
    );
    let mut request = match url.into_client_request() {
        Ok(request) => request,
        Err(err) => {
            eprintln!("invalid server address: {err}");
            return ExitCode::from(2);
        }
    };
    let Ok(bearer) = format!("Bearer {token}").parse() else {
        eprintln!("SYNTH_RC_TOKEN is not a valid header value");
        return ExitCode::from(2);
    };
    request.headers_mut().insert("authorization", bearer);
    drop(token);

    let mut ws = match tokio_tungstenite::connect_async(request).await {
        Ok((ws, _)) => ws,
        Err(err) => {
            eprintln!("could not join the session: {err}");
            return ExitCode::FAILURE;
        }
    };
    let mut out = match std::fs::File::create(&args.out) {
        Ok(file) => file,
        Err(err) => {
            eprintln!("cannot create {}: {err}", args.out.display());
            return ExitCode::FAILURE;
        }
    };
    let started_at = unix_now();

    let join = viewer::UpstreamMessage::Initialize(viewer::InitPayload {
        viewer_id: None,
        user_id: UserID::default(),
        last_received_event_no: None,
        latest_block_id: None,
        telemetry_context: None,
        feature_support: FeatureSupport::default(),
    });
    let join = join.to_json().expect("Initialize serializes");
    if let Err(err) = ws.send(Message::Text(join.into())).await {
        eprintln!("could not join the session: {err}");
        return ExitCode::FAILURE;
    }
    println!(
        "recording session {} to {}",
        args.session_id,
        args.out.display()
    );
    if let Err(message) = write_sidecar(&args, started_at, None) {
        eprintln!("{message}");
        return ExitCode::FAILURE;
    }

    let mut ping =
        tokio::time::interval_at(tokio::time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    let (mut messages, mut skipped, mut joined) = (0u64, 0u64, false);
    let end = loop {
        tokio::select! {
            _ = &mut interrupt => {
                let _ = ws.close(None).await;
                break End::Interrupted;
            }
            _ = ping.tick() => {
                let ping = viewer::UpstreamMessage::Ping { data: Vec::new() };
                let ping = ping.to_json().expect("Ping serializes");
                if ws.send(Message::Text(ping.into())).await.is_err() {
                    break End::Closed;
                }
            }
            frame = ws.next() => {
                let text = match frame {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break End::Closed,
                    Some(Ok(_)) => continue,
                };
                // One message per line: a frame that does not parse, or that would span lines,
                // is counted but not written.
                let parsed = match viewer::DownstreamMessage::from_json(&text) {
                    Ok(parsed) if !text.contains('\n') => parsed,
                    _ => {
                        skipped += 1;
                        eprintln!("skipped a frame that is not one downstream message");
                        continue;
                    }
                };
                if messages == 0 {
                    joined = matches!(parsed, viewer::DownstreamMessage::JoinedSuccessfully { .. });
                }
                if let Err(err) = out.write_all(format!("{}\n", text.as_str()).as_bytes()) {
                    eprintln!("cannot write {}: {err}", args.out.display());
                    break End::Closed;
                }
                messages += 1;
                if matches!(parsed, viewer::DownstreamMessage::SessionEnded { .. }) {
                    break End::SessionEnded;
                }
            }
        }
    };
    let _ = out.flush();

    if let Err(message) = write_sidecar(&args, started_at, Some((messages, skipped, end))) {
        eprintln!("{message}");
        return ExitCode::FAILURE;
    }

    println!("recorded {messages} messages ({})", end.as_str());
    if joined {
        ExitCode::SUCCESS
    } else {
        eprintln!("the connection closed before the session was joined");
        ExitCode::FAILURE
    }
}
