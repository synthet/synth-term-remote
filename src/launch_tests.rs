use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use clap::Parser;
use session_sharing_protocol::common::{
    ActivePrompt, BlockId, FeatureSupport, InputReplicaId, Scrollback, Selection, SessionId,
    UserID, WindowSize,
};
use session_sharing_protocol::sharer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use super::{Args, OrchestratorPaths, bind, serve, start_orchestrator};
use crate::hub::{Hub, HubConfig, SharerLabels};
use crate::orchestrator::HandleError;
use crate::orchestrator::config::Mode;
use crate::orchestrator::enroll::EnrollError;

thread_local! {
    static RECORDS: RefCell<Vec<(log::Level, String)>> = const { RefCell::new(Vec::new()) };
}

/// Captures log records from the calling thread.
struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        RECORDS.with(|r| {
            r.borrow_mut()
                .push((record.level(), record.args().to_string()))
        });
    }
    fn flush(&self) {}
}

static CAPTURE: Capture = Capture;

fn errors_logged(run: impl FnOnce()) -> Vec<String> {
    let _ = log::set_logger(&CAPTURE);
    log::set_max_level(log::LevelFilter::Trace);
    RECORDS.with(|r| r.borrow_mut().clear());
    run();
    RECORDS.with(|r| {
        r.borrow()
            .iter()
            .filter(|(level, _)| *level == log::Level::Error)
            .map(|(_, message)| message.clone())
            .collect()
    })
}

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("orc-launch-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn args(extra: &[&str]) -> Args {
    let mut argv = vec!["synth-remote-control-server", "--bind", "127.0.0.1:0"];
    argv.extend_from_slice(extra);
    Args::try_parse_from(argv).expect("valid arguments")
}

fn root() -> &'static str {
    if cfg!(windows) {
        r"C:\Work\reports"
    } else {
        "/work/reports"
    }
}

fn valid_config() -> String {
    format!(
        r#"[profiles.watch]
mode = "observe"
task = "Watch only"
workspace_root = '{root}'
budget = {{ bytes = 1, seconds = 1 }}
"#,
        root = root()
    )
}

fn hub() -> Arc<Hub> {
    Arc::new(Hub::new(HubConfig::default()))
}

fn share(hub: &Hub) -> (SessionId, UnboundedReceiver<sharer::DownstreamMessage>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let init = sharer::InitPayload {
        scrollback: Scrollback {
            blocks: vec![],
            is_alt_screen_active: false,
        },
        active_prompt: ActivePrompt::PS1,
        window_size: WindowSize {
            num_rows: 40,
            num_cols: 120,
        },
        user_id: UserID::default(),
        selection: Selection::None,
        init_block_id: BlockId::from("b0".to_owned()),
        input_replica_id: InputReplicaId::from("r0".to_owned()),
        telemetry_context: None,
        lifetime: sharer::Lifetime::Ephemeral,
        universal_developer_input_context: None,
        source_type: sharer::SessionSourceType::User,
        source_task_id: None,
        feature_support: FeatureSupport::default(),
        share_with_team_uid: None,
    };
    let (id, _) = hub
        .create_session(init, SharerLabels { host: None }, tx)
        .expect("session created");
    (id, rx)
}

/// Serves with `args` and `default_dir`, fetches `/`, then shuts down. Returns the status line
/// and whether the orchestrator callback ran.
async fn serve_once(args: Args, default_dir: Option<PathBuf>) -> (String, bool) {
    let listener = bind(&args).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let called = Arc::new(AtomicBool::new(false));
    let flag = called.clone();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve(
            listener,
            &args,
            "a-test-token-of-enough-length".to_owned(),
            default_dir.as_deref(),
            async {
                let _ = stop_rx.await;
            },
            move |_| flag.store(true, Ordering::SeqCst),
        )
        .await
    });
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let _ = stop_tx.send(());
    server.await.unwrap().unwrap();
    let response = String::from_utf8_lossy(&response).into_owned();
    let status = response.lines().next().unwrap_or_default().to_owned();
    (status, called.load(Ordering::SeqCst))
}

// AC-103 (ORC-07/AC-11)
#[test]
fn the_tray_default_dir_holds_the_config_and_the_state() {
    let dir = Path::new("data");
    assert_eq!(
        args(&[]).orchestrator_paths(Some(dir)),
        Some(OrchestratorPaths {
            config: dir.join("orchestrator.toml"),
            state_dir: dir.join("orchestrator"),
        })
    );
}

#[test]
fn the_flags_choose_the_config_and_the_data_dir() {
    // The console server passes no default: without flags the orchestrator is off.
    assert_eq!(args(&[]).orchestrator_paths(None), None);
    let custom = args(&["--data-dir", "custom"]);
    assert_eq!(
        custom.orchestrator_paths(Some(Path::new("data"))),
        Some(OrchestratorPaths {
            config: Path::new("custom").join("orchestrator.toml"),
            state_dir: Path::new("custom").join("orchestrator"),
        })
    );
    let config_only = args(&["--orchestrator-config", "etc/orc.toml"]);
    assert_eq!(
        config_only.orchestrator_paths(None),
        Some(OrchestratorPaths {
            config: PathBuf::from("etc/orc.toml"),
            state_dir: Path::new("etc").join("orchestrator"),
        })
    );
    let both = args(&[
        "--orchestrator-config",
        "etc/orc.toml",
        "--data-dir",
        "custom",
    ]);
    assert_eq!(
        both.orchestrator_paths(Some(Path::new("data"))),
        Some(OrchestratorPaths {
            config: PathBuf::from("etc/orc.toml"),
            state_dir: Path::new("custom").join("orchestrator"),
        })
    );
}

// AC-100 (ORC-07/AC-1)
#[test]
fn a_missing_config_leaves_the_orchestrator_off_without_an_error() {
    let dir = temp_dir();
    let paths = args(&[]).orchestrator_paths(Some(&dir));
    let errors = errors_logged(|| {
        assert!(start_orchestrator(paths.as_ref(), hub(), "test-token").is_none())
    });
    assert!(errors.is_empty(), "{errors:?}");
    assert!(!dir.join("orchestrator").exists(), "no state dir is made");
}

#[tokio::test]
async fn the_server_serves_as_before_when_there_is_no_config() {
    let dir = temp_dir();
    let (status, called) = serve_once(args(&[]), Some(dir.clone())).await;
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert!(!called, "no orchestrator task");
    let (status, called) = serve_once(args(&[]), None).await;
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert!(!called);
}

// AC-101 (ORC-07/AC-2)
#[test]
fn an_invalid_config_logs_one_error_naming_the_file_and_stays_off() {
    let dir = temp_dir();
    let config = dir.join("orchestrator.toml");
    for bad in ["[profiles.p]\napi_key = \"x\"\n", "not toml at all ["] {
        std::fs::write(&config, bad).unwrap();
        let paths = args(&[]).orchestrator_paths(Some(&dir));
        let errors = errors_logged(|| {
            assert!(start_orchestrator(paths.as_ref(), hub(), "test-token").is_none())
        });
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains(&config.display().to_string()),
            "{}",
            errors[0]
        );
        assert!(
            !errors[0].contains("\"x\""),
            "the rejected value is not logged"
        );
    }
}

#[tokio::test]
async fn the_server_keeps_serving_with_an_invalid_config() {
    let dir = temp_dir();
    std::fs::write(dir.join("orchestrator.toml"), "[orchestrator]\nbogus = 1\n").unwrap();
    let (status, called) = serve_once(args(&[]), Some(dir)).await;
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert!(!called);
}

#[tokio::test]
async fn a_valid_config_starts_the_orchestrator_and_makes_its_state_dir() {
    let dir = temp_dir();
    std::fs::write(dir.join("orchestrator.toml"), valid_config()).unwrap();
    let (status, called) = serve_once(args(&[]), Some(dir.clone())).await;
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert!(called, "the handle is passed to the caller");
    assert!(dir.join("orchestrator").is_dir());
}

// AC-102 (ORC-07/AC-10)
// Enrolling starts session tasks, so it needs a runtime.
#[tokio::test]
async fn enrollment_goes_through_the_handle_only() {
    let dir = temp_dir();
    std::fs::write(dir.join("orchestrator.toml"), valid_config()).unwrap();
    let hub = hub();
    let handle = start_orchestrator(
        args(&[]).orchestrator_paths(Some(&dir)).as_ref(),
        hub.clone(),
        "test-token",
    )
    .expect("orchestrator on");
    assert_eq!(handle.profiles(), [("watch".to_owned(), Mode::Observe)]);
    assert_eq!(handle.state_dir(), dir.join("orchestrator"));
    assert!(handle.policy_revision().is_some());

    let (id, _sharer) = share(&hub);
    let enrollment = handle.enroll(id, "watch").expect("enrolled");
    assert_eq!(enrollment.profile, "watch");
    assert_eq!(handle.enrollment(id), Some(enrollment));
    assert_eq!(
        handle.enroll(SessionId::new(), "watch"),
        Err(HandleError::Enroll(EnrollError::SessionNotLive))
    );
    assert!(handle.unenroll(id).is_some());

    // No route reaches the orchestrator: the HTTP and WebSocket code never uses the handle, the
    // orchestrator module or enrollment.
    for (name, source) in [
        ("server.rs", include_str!("server.rs")),
        ("synth_ext.rs", include_str!("synth_ext.rs")),
        ("web.rs", include_str!("web.rs")),
    ] {
        for needle in ["OrchestratorHandle", "orchestrator::", "enroll"] {
            assert!(!source.contains(needle), "{name} uses {needle}");
        }
    }
}

// Enrolling starts session tasks, so it needs a runtime.
#[tokio::test]
async fn a_failed_reload_drops_every_enrollment_until_a_reload_succeeds() {
    let dir = temp_dir();
    let config = dir.join("orchestrator.toml");
    std::fs::write(&config, valid_config()).unwrap();
    let hub = hub();
    let handle = start_orchestrator(
        args(&[]).orchestrator_paths(Some(&dir)).as_ref(),
        hub.clone(),
        "test-token",
    )
    .expect("orchestrator on");
    let (id, _sharer) = share(&hub);
    handle.enroll(id, "watch").unwrap();

    std::fs::write(&config, "[orchestrator]\nbogus = 1\n").unwrap();
    assert!(handle.reload_config().is_err());
    assert!(handle.enrollment(id).is_none());
    assert!(handle.profiles().is_empty());
    assert_eq!(handle.policy_revision(), None);
    assert_eq!(
        handle.enroll(id, "watch"),
        Err(HandleError::ConfigUnavailable)
    );

    std::fs::write(&config, valid_config()).unwrap();
    assert_eq!(handle.reload_config().unwrap(), []);
    handle.enroll(id, "watch").expect("enrolled again");
}
