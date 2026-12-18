use std::time::{Duration, SystemTime};

use session_sharing_protocol::common::SessionId;

use super::*;
use crate::orchestrator::config;
use crate::orchestrator::decision::PromptTag;
use crate::orchestrator::evidence::OptionRef;
use crate::orchestrator::recognize::PromptId;
use crate::orchestrator::supervisor::EnrolledView;

const NOW: u64 = 1_000_000;

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

fn tag() -> PromptTag {
    PromptTag {
        prompt_id: PromptId(uuid::Uuid::new_v4()),
        generation: 1,
    }
}

fn prompt(question: &str, asked_at: SystemTime) -> PromptView {
    PromptView {
        question: question.to_owned(),
        options: ["Markdown", "HTML"]
            .iter()
            .zip(1..)
            .map(|(label, ordinal)| OptionRef {
                id: ordinal.to_string(),
                label: (*label).to_owned(),
            })
            .collect(),
        asked_at,
    }
}

fn recommended(option_id: &str) -> Status {
    Status::Recommended {
        prompt: tag(),
        option_id: option_id.to_owned(),
        rationale: None,
    }
}

fn escalated(reason: PendingReason) -> Status {
    Status::Escalated {
        prompt: tag(),
        reason,
    }
}

fn enrolled(status: Status, prompt: Option<PromptView>) -> EnrolledView {
    EnrolledView {
        profile: "reports".to_owned(),
        task: "Choose the report format".to_owned(),
        mode: Mode::Recommend,
        status,
        prompt,
    }
}

fn session(host: &str, enrolled: Option<EnrolledView>) -> SessionView {
    SessionView {
        session_id: SessionId::new(),
        host: Some(host.to_owned()),
        pwd: Some("/work/app".to_owned()),
        sharer_connected: true,
        enrolled,
    }
}

fn notice(status: Status, question: &str) -> Notice {
    Notice {
        session_id: SessionId::new(),
        host: Some("laptop".to_owned()),
        profile: "reports".to_owned(),
        status,
        prompt: Some(prompt(question, at(NOW))),
    }
}

// AC-133 (ORC-11/AC-1)
#[test]
fn each_live_session_gets_a_row_with_every_column() {
    let sessions = [
        session(
            "laptop",
            Some(enrolled(
                recommended("2"),
                Some(prompt("Which format?", at(NOW - 250))),
            )),
        ),
        session("desktop", None),
        SessionView {
            host: None,
            pwd: None,
            ..session("", None)
        },
    ];
    let rows = rows(&sessions, at(NOW));
    let dash = || "-".to_owned();
    assert_eq!(
        rows,
        [
            RowText {
                session_id: sessions[0].session_id,
                host: "laptop".to_owned(),
                folder: "/work/app".to_owned(),
                task: "Choose the report format".to_owned(),
                mode: "Recommend".to_owned(),
                status: "Recommended: HTML".to_owned(),
                question: "Which format?".to_owned(),
                age: "4m".to_owned(),
            },
            RowText {
                session_id: sessions[1].session_id,
                host: "desktop".to_owned(),
                folder: "/work/app".to_owned(),
                task: dash(),
                mode: dash(),
                status: dash(),
                question: dash(),
                age: dash(),
            },
            RowText {
                session_id: sessions[2].session_id,
                host: dash(),
                folder: dash(),
                task: dash(),
                mode: dash(),
                status: dash(),
                question: dash(),
                age: dash(),
            },
        ]
    );
}

#[test]
fn every_status_has_a_text() {
    let open = || Some(prompt("Which format?", at(NOW)));
    let text = |status, prompt| status_text(&enrolled(status, prompt));
    assert_eq!(text(Status::Idle, None), "Idle");
    assert_eq!(text(Status::Idle, open()), "Output not trusted yet");
    assert_eq!(text(Status::Observed { prompt: tag() }, open()), "Observed");
    assert_eq!(text(Status::Deciding { prompt: tag() }, open()), "Deciding");
    assert_eq!(text(recommended("1"), open()), "Recommended: Markdown");
    assert_eq!(text(recommended("7"), open()), "Recommended: option 7");
    assert_eq!(
        text(escalated(PendingReason::NoDecider), open()),
        "Needs you: no decider is available"
    );
    assert_eq!(text(Status::Manual, open()), "Taken over");
}

#[test]
fn a_question_is_one_capped_line_without_control_or_direction_characters() {
    let shown = |question: &str| {
        let view = enrolled(Status::Manual, Some(prompt(question, at(NOW))));
        rows(&[session("laptop", Some(view))], at(NOW))[0]
            .question
            .clone()
    };
    assert_eq!(
        shown("Delete\r\n  it?\t\u{202E}txt.exe\u{1b}[31m"),
        "Delete it? txt.exe [31m"
    );
    let full = "q".repeat(MAX_QUESTION);
    assert_eq!(shown(&full), full);
    let cut = shown(&"q".repeat(MAX_QUESTION + 1));
    assert_eq!(cut, "q".repeat(MAX_QUESTION - 1) + "…");
}

#[test]
fn the_age_uses_the_largest_whole_unit() {
    for (secs, text) in [
        (0, "0s"),
        (59, "59s"),
        (60, "1m"),
        (3599, "59m"),
        (3600, "1h"),
        (86_399, "23h"),
        (86_400, "1d"),
    ] {
        assert_eq!(age(at(NOW - secs), at(NOW)), text);
    }
    // The clock was set back.
    assert_eq!(age(at(NOW + 5), at(NOW)), "0s");
}

/// A handle over a config with the profiles `names`, in a temp dir removed on drop.
struct Loaded {
    dir: std::path::PathBuf,
    handle: OrchestratorHandle,
}

impl Loaded {
    fn new(names: &[&str]) -> Self {
        let dir = std::env::temp_dir().join(format!("orc-ui-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("orchestrator.toml");
        std::fs::write(&path, Self::text(&dir, names)).unwrap();
        let handle = OrchestratorHandle::new(
            path.clone(),
            dir.join("state"),
            config::load(&path).unwrap(),
            std::sync::Arc::new(crate::hub::Hub::new(crate::hub::HubConfig::default())),
            Vec::new(),
        );
        Self { dir, handle }
    }

    fn text(dir: &std::path::Path, names: &[&str]) -> String {
        names
            .iter()
            .map(|name| {
                format!(
                    "[profiles.{name}]\nmode = \"observe\"\ntask = \"Watch\"\n\
                     workspace_root = '{}'\nbudget = {{ bytes = 1, seconds = 1 }}\n\n",
                    dir.display()
                )
            })
            .collect()
    }

    /// Replaces the config file and reloads it.
    fn reload(&self, text: &str) {
        std::fs::write(self.dir.join("orchestrator.toml"), text).unwrap();
        let _ = self.handle.reload_config();
    }
}

impl Drop for Loaded {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// AC-134 (ORC-11/AC-2)
#[test]
fn the_enroll_menu_lists_exactly_the_loaded_profiles_in_name_order() {
    let labels = |handle: &OrchestratorHandle| {
        enroll_entries(&handle.profiles())
            .into_iter()
            .map(|entry| {
                assert_eq!(entry.choice, MenuChoice::Enroll(entry.label.clone()));
                entry.label
            })
            .collect::<Vec<_>>()
    };
    let loaded = Loaded::new(&["web", "api", "docs"]);
    assert_eq!(labels(&loaded.handle), ["api", "docs", "web"]);
    loaded.reload(&Loaded::text(&loaded.dir, &["web", "admin"]));
    assert_eq!(labels(&loaded.handle), ["admin", "web"]);

    // The order does not depend on the caller's.
    let unsorted = [
        ("b".to_owned(), Mode::Observe),
        ("a".to_owned(), Mode::Recommend),
    ];
    let names: Vec<String> = enroll_entries(&unsorted)
        .into_iter()
        .map(|e| e.label)
        .collect();
    assert_eq!(names, ["a", "b"]);
}

// AC-135 (ORC-11/AC-3)
#[test]
fn picking_a_profile_enrolls_the_rows_session_id_and_nothing_else() {
    let sessions = [session("laptop", None), session("laptop", None)];
    let rows = rows(&sessions, at(NOW));
    let entries = enroll_entries(&[("reports".to_owned(), Mode::Recommend)]);
    let action = action(entries[0].choice.clone(), rows[1].session_id);
    // Every field is named here, so a folder, title or tab added to the action would not compile.
    let UiAction::Enroll {
        session_id,
        profile,
    } = action
    else {
        panic!("{action:?}");
    };
    assert_eq!(session_id, sessions[1].session_id);
    assert_eq!(profile, "reports");
}

// AC-136 (ORC-11/AC-4)
#[test]
fn an_action_targets_the_session_captured_when_the_menu_opened() {
    let mut sessions = vec![session("a", None), session("b", None), session("c", None)];
    let opened_on = 1;
    let captured = rows(&sessions, at(NOW))[opened_on].session_id;
    let b = sessions[opened_on].session_id;

    // Another session moves to the row the menu was opened on, then B ends.
    sessions.swap(1, 2);
    sessions.remove(2);
    let now_there = rows(&sessions, at(NOW))[opened_on].session_id;
    assert_ne!(now_there, b);

    for (choice, expected) in [
        (
            MenuChoice::Enroll("reports".to_owned()),
            UiAction::Enroll {
                session_id: b,
                profile: "reports".to_owned(),
            },
        ),
        (MenuChoice::Unenroll, UiAction::Unenroll { session_id: b }),
        (MenuChoice::TakeOver, UiAction::TakeOver { session_id: b }),
        (MenuChoice::Resume, UiAction::Resume { session_id: b }),
    ] {
        assert_eq!(action(choice, captured), expected);
    }
}

// AC-137 (ORC-11/AC-6)
#[test]
fn a_balloon_names_the_host_the_question_and_the_outcome() {
    assert_eq!(
        balloon(&notice(recommended("2"), "Which format?")),
        Some((
            "laptop: recommendation".to_owned(),
            "Recommended: HTML | Which format? | reports".to_owned()
        ))
    );
    let timeout = PendingReason::Decider {
        reason: DeciderEscalation::Timeout,
    };
    assert_eq!(
        balloon(&notice(escalated(timeout), "Which format?")),
        Some((
            "laptop: your decision needed".to_owned(),
            "Needs you: the decider timed out | Which format? | reports".to_owned()
        ))
    );
    assert_eq!(balloon(&notice(Status::Manual, "Which format?")), None);
}

// AC-137 (ORC-11/AC-6)
#[test]
fn a_balloon_stays_within_the_shells_limits_and_keeps_its_parts() {
    // Two UTF-16 units per character, so a limit in characters or bytes would not hold.
    let wide = |n| "🦀".repeat(n);
    let mut long = notice(recommended("1"), &format!("Which\nformat? {}", wide(300)));
    long.host = Some(format!("laptop {}", wide(100)));
    long.profile = wide(300);
    long.prompt.as_mut().unwrap().options[0].label = format!("Markdown {}", wide(300));
    let (title, text) = balloon(&long).unwrap();
    assert!(units(&title) <= MAX_BALLOON_TITLE, "{title}");
    assert!(units(&text) <= MAX_BALLOON_TEXT, "{text}");
    assert!(title.starts_with("laptop 🦀"), "{title}");
    assert!(title.ends_with("…: recommendation"), "{title}");
    assert!(text.starts_with("Recommended: Markdown 🦀"), "{text}");
    assert!(text.contains("… | Which format? 🦀"), "{text}");

    let mut unnamed = notice(recommended("1"), "Which format?");
    unnamed.host = None;
    let (title, _) = balloon(&unnamed).unwrap();
    assert_eq!(title, "Unknown host: recommendation");
}

#[test]
fn the_status_line_is_off_without_a_valid_config() {
    assert_eq!(status_line(None), "Orchestrator off");
    let loaded = Loaded::new(&["web"]);
    assert_eq!(status_line(Some(&loaded.handle)), "Orchestrator on");
    loaded.reload("not toml [");
    assert_eq!(status_line(Some(&loaded.handle)), "Orchestrator off");
}
