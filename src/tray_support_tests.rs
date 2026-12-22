use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use session_sharing_protocol::common::{
    ActivePrompt, BlockId, FeatureSupport, InputReplicaId, Scrollback, ScrollbackBlock, Selection,
    SessionId, UserID, WindowSize,
};
use session_sharing_protocol::sharer;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::{
    LogTail, MAX_LOG_LINES, MenuState, SessionRow, cells, dashboard_url, enroll_items,
    lan_url_from, load_or_create_token, menu_state, perform, session_rows,
};
use crate::hub::{Hub, HubConfig, SharerLabels};
use crate::orchestrator::OrchestratorHandle;
use crate::orchestrator::config::{self, Mode};
use crate::orchestrator::decision::Status;
use crate::orchestrator::supervisor::{EnrolledView, SessionView};
use crate::orchestrator::ui::{self, MenuChoice, UiAction};

/// A path in a new directory that doesn't exist yet.
fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir()
        .join(format!("synth-rc-{}", uuid::Uuid::new_v4()))
        .join(name)
}

#[test]
fn unspecified_bind_addresses_map_to_loopback() {
    assert_eq!(
        dashboard_url("0.0.0.0:8787".parse().unwrap()),
        "http://127.0.0.1:8787"
    );
    assert_eq!(
        dashboard_url("[::]:8787".parse().unwrap()),
        "http://[::1]:8787"
    );
}

#[test]
fn specific_bind_addresses_are_kept() {
    assert_eq!(
        dashboard_url("192.0.2.7:9000".parse().unwrap()),
        "http://192.0.2.7:9000"
    );
}

#[test]
fn an_unspecified_ipv4_bind_gives_the_lan_url() {
    assert_eq!(
        lan_url_from(
            "0.0.0.0:8787".parse().unwrap(),
            Some("192.168.1.20".parse().unwrap())
        ),
        Some("http://192.168.1.20:8787".to_owned())
    );
}

#[test]
fn no_lan_url_without_a_lan_address() {
    let bind = "0.0.0.0:8787".parse().unwrap();
    assert_eq!(lan_url_from(bind, None), None);
    assert_eq!(lan_url_from(bind, Some("127.0.0.1".parse().unwrap())), None);
}

#[test]
fn no_lan_url_for_specific_or_ipv6_binds() {
    let lan = Some("192.168.1.20".parse().unwrap());
    assert_eq!(lan_url_from("127.0.0.1:8787".parse().unwrap(), lan), None);
    assert_eq!(lan_url_from("192.0.2.7:9000".parse().unwrap(), lan), None);
    assert_eq!(lan_url_from("[::]:8787".parse().unwrap(), lan), None);
}

#[test]
fn a_generated_token_is_saved_and_reused() {
    let path = temp_path("token");
    let first = load_or_create_token(&path).unwrap();
    assert!(first.len() >= 16);
    assert_eq!(load_or_create_token(&path).unwrap(), first);
}

#[test]
fn a_saved_token_is_trimmed_to_its_first_line() {
    let path = temp_path("token");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "  saved-token \nignored\n").unwrap();
    assert_eq!(load_or_create_token(&path).unwrap(), "saved-token");
}

#[test]
fn an_empty_token_file_gets_a_new_token() {
    let path = temp_path("token");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "\n").unwrap();
    let token = load_or_create_token(&path).unwrap();
    assert!(!token.is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), token);
}

#[test]
fn the_log_reaches_the_file_and_the_window_text() {
    let path = temp_path("server.log");
    let mut log = LogTail::create(&path, || {}).unwrap();
    log.write_all(b"first\nsecond\r\n").unwrap();
    assert_eq!(log.text(), "first\r\nsecond");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\r\n");
}

#[test]
fn a_line_split_across_writes_is_joined() {
    let mut log = LogTail::create(&temp_path("server.log"), || {}).unwrap();
    log.write_all(b"par").unwrap();
    assert_eq!(log.text(), "");
    log.write_all(b"tial\n").unwrap();
    assert_eq!(log.text(), "partial");
}

#[test]
fn only_the_latest_lines_are_kept_for_the_window() {
    let mut log = LogTail::create(&temp_path("server.log"), || {}).unwrap();
    for i in 0..=MAX_LOG_LINES {
        writeln!(log, "line {i}").unwrap();
    }
    let text = log.text();
    assert_eq!(text.lines().count(), MAX_LOG_LINES);
    assert!(text.starts_with("line 1\r\n"));
}

#[test]
fn each_write_notifies() {
    let writes = Arc::new(AtomicUsize::new(0));
    let counter = writes.clone();
    let mut log = LogTail::create(&temp_path("server.log"), move || {
        counter.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    log.write_all(b"one\n").unwrap();
    log.write_all(b"two\n").unwrap();
    assert_eq!(writes.load(Ordering::SeqCst), 2);
}

/// A hub and a handle over an `orchestrator.toml` in a temp dir, removed on drop.
struct Orchestrator {
    dir: PathBuf,
    hub: Arc<Hub>,
    handle: OrchestratorHandle,
    /// The sharers' ends, which keep their sessions connected.
    sharers: Vec<UnboundedReceiver<sharer::DownstreamMessage>>,
}

impl Orchestrator {
    /// Has the Observe profiles `notes` and `watch`. Needs a tokio runtime.
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("synth-rc-tray-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let config: String = ["watch", "notes"]
            .map(|name| {
                format!(
                    "[profiles.{name}]\nmode = \"observe\"\ntask = \"Watch only\"\n\
                     workspace_root = '{}'\nbudget = {{ bytes = 1, seconds = 1 }}\n",
                    dir.display()
                )
            })
            .concat();
        let path = dir.join("orchestrator.toml");
        std::fs::write(&path, config).unwrap();
        let hub = Arc::new(Hub::new(HubConfig::default()));
        let handle = OrchestratorHandle::new(
            path.clone(),
            dir.join("orchestrator"),
            config::load(&path).unwrap(),
            hub.clone(),
            Vec::new(),
        );
        Self {
            dir,
            hub,
            handle,
            sharers: Vec::new(),
        }
    }

    fn share(&mut self, host: &str, pwd: &str) -> SessionId {
        let block = serde_json::json!({ "pwd": pwd });
        let init = sharer::InitPayload {
            scrollback: Scrollback {
                blocks: vec![ScrollbackBlock {
                    raw: serde_json::to_vec(&block).unwrap(),
                }],
                is_alt_screen_active: false,
            },
            active_prompt: ActivePrompt::PS1,
            window_size: WindowSize {
                num_rows: 24,
                num_cols: 80,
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
        let labels = SharerLabels {
            host: Some(host.to_owned()),
        };
        let (tx, sharer) = unbounded_channel();
        let (id, _) = self.hub.create_session(init, labels, tx).expect("session");
        self.sharers.push(sharer);
        id
    }

    fn rows(&self) -> Vec<SessionRow> {
        session_rows(Some(&self.handle), SystemTime::now())
    }

    fn row(&self, id: SessionId) -> SessionRow {
        let mut rows = self.rows().into_iter();
        rows.find(|row| row.text.session_id == id).expect("a row")
    }

    /// Picks `choice` in the menu of `row`, as the tray does.
    fn pick(&self, row: &SessionRow, choice: MenuChoice) -> anyhow::Result<String> {
        perform(&self.handle, ui::action(choice, row.text.session_id))
    }

    /// Waits for the session's pipeline to show `status`.
    async fn until_status(&self, id: SessionId, status: &str) {
        for _ in 0..400 {
            if self.row(id).text.status == status {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no {status:?} in {:?}", self.row(id));
    }
}

impl Drop for Orchestrator {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn view(connected: bool, status: Option<Status>) -> SessionView {
    SessionView {
        session_id: SessionId::new(),
        host: None,
        pwd: None,
        sharer_connected: connected,
        enrolled: status.map(|status| EnrolledView {
            profile: "watch".to_owned(),
            task: "Watch only".to_owned(),
            mode: Mode::Observe,
            status,
            prompt: None,
        }),
    }
}

const DISABLED: MenuState = MenuState {
    enroll: false,
    unenroll: false,
    take_over: false,
    resume: false,
};

// AC-138 (ORC-11/AC-5)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn take_over_and_resume_reach_only_the_picked_rows_session() {
    let mut orchestrator = Orchestrator::new();
    let a = orchestrator.share("laptop", "/a");
    let b = orchestrator.share("laptop", "/b");
    for id in [a, b] {
        let row = orchestrator.row(id);
        orchestrator
            .pick(&row, MenuChoice::Enroll("watch".to_owned()))
            .unwrap();
    }

    let rows = orchestrator.rows();
    assert_eq!(rows[1].text.session_id, b);
    orchestrator.pick(&rows[1], MenuChoice::TakeOver).unwrap();
    orchestrator.until_status(b, "Taken over").await;
    assert_eq!(orchestrator.row(a).text.status, "Idle");
    let menu = orchestrator.row(b).menu;
    assert!(menu.resume && !menu.take_over, "{menu:?}");

    orchestrator.pick(&rows[1], MenuChoice::Resume).unwrap();
    orchestrator.until_status(b, "Idle").await;
}

// AC-139 (ORC-11/AC-7)
#[test]
fn every_item_is_disabled_while_the_orchestrator_is_off() {
    for status in [None, Some(Status::Idle), Some(Status::Manual)] {
        assert_eq!(menu_state(false, &view(true, status)), DISABLED);
    }
    assert_eq!(session_rows(None, SystemTime::now()), []);
    assert_eq!(ui::status_line(None), "Orchestrator off");
}

// AC-139 (ORC-11/AC-7)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_reload_turns_the_items_off_and_a_good_one_turns_them_on() {
    let mut orchestrator = Orchestrator::new();
    let id = orchestrator.share("laptop", "/a");
    let row = orchestrator.row(id);
    let enroll = || MenuChoice::Enroll("watch".to_owned());
    orchestrator.pick(&row, enroll()).unwrap();
    assert!(orchestrator.row(id).menu.take_over);

    let path = orchestrator.dir.join("orchestrator.toml");
    let valid = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, "not a config").unwrap();
    let error = perform(&orchestrator.handle, UiAction::ReloadConfig).unwrap_err();
    assert!(error.to_string().contains("the orchestrator is off"));
    assert_eq!(
        ui::status_line(Some(&orchestrator.handle)),
        "Orchestrator off"
    );
    assert_eq!(orchestrator.row(id).menu, DISABLED);
    assert_eq!(enroll_items(&orchestrator.handle.profiles()), []);
    let error = orchestrator.pick(&row, enroll()).unwrap_err();
    assert!(error.to_string().ends_with("the orchestrator is off"));

    std::fs::write(&path, valid).unwrap();
    let done = perform(&orchestrator.handle, UiAction::ReloadConfig).unwrap();
    assert!(done.ends_with("sessions unenrolled: 0"), "{done}");
    assert_eq!(
        ui::status_line(Some(&orchestrator.handle)),
        "Orchestrator on"
    );
    assert!(orchestrator.row(id).menu.enroll);
}

#[test]
fn a_rows_items_follow_its_state() {
    let on = |connected, status| menu_state(true, &view(connected, status));
    let enroll = MenuState {
        enroll: true,
        ..DISABLED
    };
    assert_eq!(on(true, None), enroll);
    assert_eq!(on(false, None), DISABLED);
    let enrolled = MenuState {
        unenroll: true,
        take_over: true,
        ..enroll
    };
    assert_eq!(on(true, Some(Status::Idle)), enrolled);
    let manual = MenuState {
        take_over: false,
        resume: true,
        ..enrolled
    };
    assert_eq!(on(true, Some(Status::Manual)), manual);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_keep_their_order_when_another_session_becomes_active() {
    let mut orchestrator = Orchestrator::new();
    let c = orchestrator.share("laptop", "/c");
    let a = orchestrator.share("laptop", "/a");
    let b = orchestrator.share("desktop", "/z");
    let ids: Vec<SessionId> = orchestrator
        .rows()
        .iter()
        .map(|row| row.text.session_id)
        .collect();
    assert_eq!(ids, [b, a, c], "by host, then folder");
    let row = orchestrator.row(a);
    assert_eq!(cells(&row.text), ["laptop", "/a", "-", "-", "-", "-", "-"]);
}

#[test]
fn enroll_items_grey_out_delegate_and_escape_the_label_only() {
    let profiles = [
        ("r&d".to_owned(), Mode::Recommend),
        ("auto".to_owned(), Mode::Delegate),
    ];
    let items: Vec<_> = enroll_items(&profiles)
        .into_iter()
        .map(|item| (item.label, item.choice, item.enabled))
        .collect();
    let enroll = |name: &str| MenuChoice::Enroll(name.to_owned());
    assert_eq!(
        items,
        [
            ("auto".to_owned(), enroll("auto"), false),
            ("r&&d".to_owned(), enroll("r&d"), true),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enroll_and_unenroll_reach_the_handle_and_failures_say_why() {
    let mut orchestrator = Orchestrator::new();
    let id = orchestrator.share("laptop", "/a");
    let row = orchestrator.row(id);
    for choice in [
        MenuChoice::Unenroll,
        MenuChoice::TakeOver,
        MenuChoice::Resume,
    ] {
        let error = orchestrator.pick(&row, choice).unwrap_err();
        assert_eq!(error.to_string(), "The session is not enrolled any more");
    }
    let error = orchestrator
        .pick(&row, MenuChoice::Enroll("gone".to_owned()))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .ends_with("the profile is not in the config")
    );

    orchestrator
        .pick(&row, MenuChoice::Enroll("notes".to_owned()))
        .unwrap();
    let profile = |id| orchestrator.handle.enrollment(id).map(|e| e.profile);
    assert_eq!(profile(id).as_deref(), Some("notes"));
    orchestrator.pick(&row, MenuChoice::Unenroll).unwrap();
    assert_eq!(profile(id), None);
}
