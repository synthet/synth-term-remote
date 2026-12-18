use session_sharing_protocol::common::Selection;
use session_sharing_protocol::common::{
    ActivePrompt, BlockId, FeatureSupport, InputReplicaId, Scrollback, SessionId, UserID,
    WindowSize,
};
use session_sharing_protocol::sharer;
use tokio::sync::mpsc::{self, UnboundedReceiver};

use super::{EnrollError, EnrollmentRegistry};
use crate::hub::{ConnId, Hub, HubConfig, RunState, SessionSummary, SharerLabels};
use crate::orchestrator::config::{LoadedConfig, Mode, parse};

fn root() -> &'static str {
    if cfg!(windows) {
        r"C:\Work\reports"
    } else {
        "/work/reports"
    }
}

fn exe() -> &'static str {
    if cfg!(windows) {
        r"C:\Tools\tool.exe"
    } else {
        "/opt/tools/tool"
    }
}

/// Profiles in each mode, plus one using a chain. `watch_task` is the observe profile's task, to change
/// the file; `with_reports` adds the recommend profile.
fn config_text(watch_task: &str, with_reports: bool) -> String {
    let reports = if with_reports {
        format!(
            r#"
[profiles.reports]
mode = "recommend"
decider = "judge"
task = "Choose the report format"
workspace_root = '{root}'
budget = {{ bytes = 8192, seconds = 30 }}
"#,
            root = root()
        )
    } else {
        String::new()
    };
    format!(
        r#"[deciders.judge]
kind = "jev"
command = '{exe}'
timeout_secs = 20

[deciders.review]
kind = "anthropic_api"
model = "claude-opus-5-5"
max_tokens = 1024
timeout_secs = 20

[deciders.two_stage]
kind = "chain"
reviewer = "review"
judge = "judge"

[profiles.chained]
mode = "recommend"
decider = "two_stage"
task = "Two opinions"
workspace_root = '{root}'
budget = {{ bytes = 1, seconds = 1 }}

[profiles.watch]
mode = "observe"
task = "{watch_task}"
workspace_root = '{root}'
budget = {{ bytes = 1, seconds = 1 }}

[profiles.hands_off]
mode = "delegate"
decider = "judge"
task = "Answer for me"
workspace_root = '{root}'
budget = {{ bytes = 1, seconds = 1 }}
{reports}"#,
        exe = exe(),
        root = root(),
    )
}

fn config() -> LoadedConfig {
    parse(config_text("Watch only", true).as_bytes()).expect("valid config")
}

fn summary(id: SessionId, sharer_connected: bool) -> SessionSummary {
    SessionSummary {
        id: id.to_string(),
        host: Some("laptop".to_owned()),
        pwd: Some("/home/me/project".to_owned()),
        created_at: 0,
        last_activity: 0,
        sharer_connected,
        viewer_count: 0,
        command_running: false,
        run_state: RunState::Unknown,
        observed: false,
        is_agent: false,
        num_rows: 40,
        num_cols: 120,
    }
}

fn share(
    hub: &Hub,
) -> (
    SessionId,
    ConnId,
    UnboundedReceiver<sharer::DownstreamMessage>,
) {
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
    let (id, conn) = hub
        .create_session(init, SharerLabels { host: None }, tx)
        .expect("session created");
    (id, conn, rx)
}

fn end(hub: &Hub, session_id: SessionId, sharer_conn: ConnId) {
    hub.handle_sharer_message(
        session_id,
        sharer_conn,
        sharer::UpstreamMessage::EndSession {
            reason: sharer::SessionEndedReason::EndedBySharer,
        },
    );
}

// AC-95 (ORC-07/AC-6)
#[test]
fn a_shared_session_stays_unenrolled_until_enroll_names_it() {
    let hub = Hub::new(HubConfig::default());
    let (id, _, _sharer) = share(&hub);
    let mut registry = EnrollmentRegistry::new();
    assert!(registry.retain_live(&hub.list_sessions()).is_empty());
    assert!(registry.get(id).is_none());
    registry
        .enroll(id, "watch", &config(), &hub.list_sessions())
        .expect("enrolled");
    assert!(registry.get(id).is_some());
}

// AC-96 (ORC-07/AC-7)
#[test]
fn enroll_binds_a_known_profile_to_that_live_session_only() {
    let config = config();
    let (a, b) = (SessionId::new(), SessionId::new());
    let live = [summary(a, true), summary(b, true)];
    let mut registry = EnrollmentRegistry::new();
    let enrollment = registry
        .enroll(a, "reports", &config, &live)
        .unwrap()
        .clone();
    assert_eq!(enrollment.profile, "reports");
    assert_eq!(enrollment.mode, Mode::Recommend);
    assert_eq!(enrollment.policy_revision, config.policy_revision);
    assert_eq!(registry.get(a), Some(&enrollment));
    assert!(registry.get(b).is_none());
}

#[test]
fn enroll_refuses_an_unknown_profile_or_a_session_that_is_not_live() {
    let config = config();
    let (a, b) = (SessionId::new(), SessionId::new());
    let mut registry = EnrollmentRegistry::new();
    let live = [summary(a, true), summary(b, false)];
    assert_eq!(
        registry.enroll(a, "nope", &config, &live).unwrap_err(),
        EnrollError::UnknownProfile
    );
    assert_eq!(
        registry
            .enroll(SessionId::new(), "watch", &config, &live)
            .unwrap_err(),
        EnrollError::SessionNotLive
    );
    // A session whose sharer dropped and may resume is not live.
    assert_eq!(
        registry.enroll(b, "watch", &config, &live).unwrap_err(),
        EnrollError::SessionNotLive
    );
    assert!(registry.get(a).is_none() && registry.get(b).is_none());
}

// AC-97 (ORC-07/AC-8)
#[test]
fn an_ended_session_is_dropped_and_its_re_share_starts_unenrolled() {
    let hub = Hub::new(HubConfig::default());
    let (old, old_conn, _old_sharer) = share(&hub);
    let mut registry = EnrollmentRegistry::new();
    registry
        .enroll(old, "watch", &config(), &hub.list_sessions())
        .unwrap();

    end(&hub, old, old_conn);
    let (new, _, _new_sharer) = share(&hub);
    assert_eq!(registry.retain_live(&hub.list_sessions()), [old]);
    assert!(registry.get(old).is_none());
    assert!(registry.get(new).is_none());
}

#[test]
fn session_ended_and_unenroll_remove_the_row() {
    let config = config();
    let (a, b) = (SessionId::new(), SessionId::new());
    let live = [summary(a, true), summary(b, true)];
    let mut registry = EnrollmentRegistry::new();
    registry.enroll(a, "watch", &config, &live).unwrap();
    registry.enroll(b, "watch", &config, &live).unwrap();
    registry.session_ended(a);
    assert!(registry.get(a).is_none());
    assert_eq!(
        registry.unenroll(b).map(|e| e.profile),
        Some("watch".to_owned())
    );
    assert!(registry.get(b).is_none());
    assert!(registry.unenroll(b).is_none());
}

// AC-98 (ORC-07/AC-9)
#[test]
fn a_delegate_profile_is_refused_in_m1() {
    let config = config();
    let a = SessionId::new();
    let mut registry = EnrollmentRegistry::new();
    assert_eq!(
        registry
            .enroll(a, "hands_off", &config, &[summary(a, true)])
            .unwrap_err(),
        EnrollError::DelegateUnavailable
    );
    assert!(registry.get(a).is_none());
}

#[test]
fn a_reload_restamps_unchanged_profiles_and_drops_changed_or_missing_ones() {
    let config = config();
    let (a, b, c) = (SessionId::new(), SessionId::new(), SessionId::new());
    let live = [summary(a, true), summary(b, true), summary(c, true)];
    let mut registry = EnrollmentRegistry::new();
    registry.enroll(a, "watch", &config, &live).unwrap();
    registry.enroll(b, "reports", &config, &live).unwrap();

    // Same profiles, other content: only the revision changes.
    let same =
        parse(format!("{}\n# edited\n", config_text("Watch only", true)).as_bytes()).unwrap();
    assert_ne!(same.policy_revision, config.policy_revision);
    assert!(registry.reload(&same).is_empty());
    assert_eq!(
        registry.get(a).unwrap().policy_revision,
        same.policy_revision
    );

    // "watch" changed and "reports" is gone: both enrollments go.
    let changed = parse(config_text("Watch more", false).as_bytes()).unwrap();
    let mut dropped = registry.reload(&changed);
    dropped.sort_by_key(|id| id.to_string());
    let mut expected = vec![a, b];
    expected.sort_by_key(|id| id.to_string());
    assert_eq!(dropped, expected);
    assert!(registry.get(a).is_none() && registry.get(b).is_none());
    // Enrolling again under the new file works.
    registry.enroll(c, "watch", &changed, &live).unwrap();
}

#[test]
fn a_reload_that_changes_only_a_decider_the_profile_uses_drops_the_enrollment() {
    let config = config();
    let (a, b, c) = (SessionId::new(), SessionId::new(), SessionId::new());
    let live = [summary(a, true), summary(b, true), summary(c, true)];
    let mut registry = EnrollmentRegistry::new();
    registry.enroll(a, "reports", &config, &live).unwrap();
    registry.enroll(b, "chained", &config, &live).unwrap();
    registry.enroll(c, "watch", &config, &live).unwrap();

    // Only the chain's reviewer changes: the chain's enrollment goes, the others stay.
    let text = config_text("Watch only", true);
    let reviewer_changed = text.replace("claude-opus-5-5", "claude-sonnet-5-5");
    assert_ne!(reviewer_changed, text);
    let reloaded = parse(reviewer_changed.as_bytes()).unwrap();
    assert_eq!(registry.reload(&reloaded), [b]);
    assert!(registry.get(a).is_some() && registry.get(c).is_some());

    // Only the Jev judge changes: every profile that resolves to it loses its enrollment, and a
    // profile with no decider keeps its own.
    let judge_changed = reviewer_changed.replace(
        "timeout_secs = 20\n\n[deciders.review]",
        "timeout_secs = 99\n\n[deciders.review]",
    );
    assert_ne!(judge_changed, reviewer_changed);
    let reloaded = parse(judge_changed.as_bytes()).unwrap();
    assert_eq!(registry.reload(&reloaded), [a]);
    assert!(registry.get(c).is_some());
}
