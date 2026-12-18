//! Contract stub for the Jev MCP server, used by the Jev decider tests (ORC-09.2).
//!
//! It speaks the stdio subset the decider uses: newline-delimited JSON-RPC with `initialize`,
//! `notifications/initialized` and `tools/call` of `jev_choice`. The reply to `initialize` is the one
//! captured from jev-mcp (tests/fixtures/jev/initialize_result.json). A call whose criteria lack
//! `ask_user` gets a JSON-RPC error.
//!
//! Switches:
//! - `--choice <id>`, `--ask-user`, `--invalid`: the choice to return (default `ask_user`).
//! - `--fixture <path>`: return `read_old_save_new` only if the goal, evidence texts and criteria
//!   equal the fixture's; otherwise a JSON-RPC error.
//! - `--error <code>`: an envelope with `ok: false` and that code.
//! - `--null-confidence`: a null confidence.
//! - `--delay-ms <n>`: wait before answering a call.
//! - `--exit-on-call`: exit without answering a call.
//! - `--text-only`: put the envelope only in the text block, without `structuredContent`.
//! - `--report <path>`: append one JSON line per start (its args, which variables are set,
//!   by name and presence only, whether it has a console window and how many processes share its
//!   console) and per call (the arguments).

use std::io::{BufRead, Write};
use std::time::Duration;

use serde_json::{Value, json};

const INITIALIZE_RESULT: &str = include_str!("../tests/fixtures/jev/initialize_result.json");
const FIXTURE_CHOICE: &str = "read_old_save_new";
/// Variables the tests ask about. Only whether each is set is reported, never its value.
const WATCHED: [&str; 5] = [
    "SYNTH_RC_TOKEN",
    "SYNTH_RC_TOKEN_FILE",
    "JEV_TOKEN",
    "TYPESAFE_API_KEY",
    "UNLISTED_SECRET",
];

#[derive(Default)]
struct Script {
    choice: Option<String>,
    fixture: Option<Value>,
    error: Option<String>,
    null_confidence: bool,
    delay_ms: u64,
    exit_on_call: bool,
    text_only: bool,
    report: Option<String>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let script = parse(&args);
    report(
        &script,
        json!({
            "event": "start",
            "args": args,
            "set": WATCHED.iter().map(|name| (name.to_string(), json!(std::env::var_os(name).is_some()))).collect::<serde_json::Map<_, _>>(),
            "names": std::env::vars_os().map(|(name, _)| name.to_string_lossy().into_owned()).collect::<Vec<_>>(),
            "console_window": console_window(),
            "console_processes": console_processes(),
        }),
    );
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = message.get("id").cloned() else {
            continue; // a notification
        };
        let reply = match message["method"].as_str() {
            Some("initialize") => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": serde_json::from_str::<Value>(INITIALIZE_RESULT).unwrap(),
            }),
            Some("tools/call") => {
                let arguments = &message["params"]["arguments"];
                report(
                    &script,
                    json!({"event": "call", "name": message["params"]["name"], "arguments": arguments}),
                );
                if script.exit_on_call {
                    std::process::exit(3);
                }
                std::thread::sleep(Duration::from_millis(script.delay_ms));
                call(&script, id, arguments)
            }
            _ => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}})
            }
        };
        writeln!(stdout, "{reply}").unwrap();
        stdout.flush().unwrap();
    }
}

fn parse(args: &[String]) -> Script {
    let mut script = Script::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().expect("a value").clone();
        match arg.as_str() {
            "--choice" => script.choice = Some(value()),
            "--ask-user" => script.choice = Some("ask_user".to_owned()),
            "--invalid" => script.choice = Some("not_an_offered_option".to_owned()),
            "--fixture" => {
                let text = std::fs::read_to_string(value()).expect("fixture");
                script.fixture = Some(serde_json::from_str(&text).expect("fixture JSON"));
            }
            "--error" => script.error = Some(value()),
            "--null-confidence" => script.null_confidence = true,
            "--delay-ms" => script.delay_ms = value().parse().expect("milliseconds"),
            "--exit-on-call" => script.exit_on_call = true,
            "--text-only" => script.text_only = true,
            "--report" => script.report = Some(value()),
            other => panic!("unknown switch {other}"),
        }
    }
    script
}

fn call(script: &Script, id: Value, arguments: &Value) -> Value {
    let rpc_error = |message: &str| json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": message}});
    if arguments["criteria"].get("ask_user").is_none() {
        return rpc_error("criteria must include ask_user");
    }
    let choice = match &script.fixture {
        Some(fixture) if matches_fixture(arguments, fixture) => FIXTURE_CHOICE.to_owned(),
        Some(_) => return rpc_error("arguments do not match the fixture"),
        None => script
            .choice
            .clone()
            .unwrap_or_else(|| "ask_user".to_owned()),
    };
    let question_id = arguments["question_id"].as_str().unwrap_or("answer");
    let envelope = match &script.error {
        Some(code) => json!({
            "ok": false,
            "error": {
                "code": code,
                "message": "stub failure STUB-PROVIDER-MESSAGE",
                "details": {"hint": "STUB-PROVIDER-DETAILS"},
                "retryable": false,
                "next_steps": [],
            },
        }),
        None => json!({
            "ok": true,
            "result": {
                "model": "stub-model",
                "usage": {"input_tokens": 120, "output_tokens": 4},
                "answers": {
                    question_id: {
                        "type": "choice",
                        "choice": choice,
                        "confidence": if script.null_confidence { Value::Null } else { json!(0.875) },
                        "probabilities": {},
                    },
                },
            },
        }),
    };
    let mut result = json!({
        "content": [{"type": "text", "text": envelope.to_string()}],
        "isError": false,
    });
    if !script.text_only {
        result["structuredContent"] = envelope;
    }
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// The goal, each evidence id and text, and the criteria equal the fixture's.
fn matches_fixture(arguments: &Value, fixture: &Value) -> bool {
    let evidence = |state: &Value| -> Vec<(Value, Value)> {
        state["evidence"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| (item["id"].clone(), item["text"].clone()))
                    .collect()
            })
            .unwrap_or_default()
    };
    arguments["state"]["goal"] == fixture["state"]["goal"]
        && evidence(&arguments["state"]) == evidence(&fixture["state"])
        && arguments["criteria"] == fixture["criteria"]
        && arguments["instructions"] == fixture["instructions"]
}

fn report(script: &Script, line: Value) {
    let Some(path) = &script.report else { return };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("report file");
    writeln!(file, "{line}").unwrap();
}

#[cfg(windows)]
fn console_window() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleWindow() -> *mut std::ffi::c_void;
    }
    // SAFETY: GetConsoleWindow takes no arguments and only reads process state.
    !unsafe { GetConsoleWindow() }.is_null()
}

#[cfg(not(windows))]
fn console_window() -> bool {
    false
}

/// How many processes share this process's console: 1 for a console of its own, more for one
/// inherited from the parent, 0 for none.
#[cfg(windows)]
fn console_processes() -> u32 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
    }
    let mut list = [0u32; 64];
    // SAFETY: the buffer holds 64 process ids, the count passed.
    unsafe { GetConsoleProcessList(list.as_mut_ptr(), list.len() as u32) }
}

#[cfg(not(windows))]
fn console_processes() -> u32 {
    0
}
