use serde_json::json;

use super::*;

fn temp_dir() -> PathBuf {
    std::env::temp_dir().join(format!("synth-rc-{}", Uuid::new_v4()))
}

fn lines(journal: &Journal) -> Vec<String> {
    std::fs::read_to_string(journal.path())
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn full_record(kind: RecordKind) -> JournalRecord {
    JournalRecord {
        execution_id: Some("exec-1".to_owned()),
        prompt_id: Some(Uuid::new_v4()),
        generation: Some(2),
        option_ids: vec!["1".to_owned(), "3".to_owned()],
        verdict: Some("escalate".to_owned()),
        reasons: vec!["no_matching_grant".to_owned()],
        mode: Some("recommend".to_owned()),
        policy_revision: Some(0xc81a_5388_6452_daeb),
        evidence: vec![EvidenceRef {
            reference: "docs/spec.md".to_owned(),
            digest: format!("sha256:{}", "ab".repeat(32)),
        }],
        decider: Some("jev 1.14.0".to_owned()),
        selected_option: Some("1".to_owned()),
        attempt_id: Some(Uuid::new_v4()),
        attempt_status: Some("submitted".to_owned()),
        takeover_source: Some("tray".to_owned()),
        ..JournalRecord::new(kind, "session-1")
    }
}

const KINDS: [RecordKind; 5] = [
    RecordKind::Verdict,
    RecordKind::Recommendation,
    RecordKind::Escalation,
    RecordKind::Takeover,
    RecordKind::AttemptStatus,
];

#[test]
fn each_record_appends_exactly_one_json_line_under_the_data_dir() {
    let dir = temp_dir();
    let journal = Journal::open(&dir).unwrap();
    assert_eq!(
        journal.path(),
        dir.join("orchestrator").join("journal.jsonl")
    );
    for (n, kind) in KINDS.into_iter().enumerate() {
        journal.append(&full_record(kind)).unwrap();
        let lines = lines(&journal);
        assert_eq!(lines.len(), n + 1);
        let value: serde_json::Value = serde_json::from_str(&lines[n]).unwrap();
        assert_eq!(value["kind"], serde_json::to_value(kind).unwrap());
        assert_eq!(value["session_id"], "session-1");
    }
    let names: Vec<_> = lines(&journal)
        .iter()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["kind"].clone())
        .collect();
    assert_eq!(
        names,
        [
            "verdict",
            "recommendation",
            "escalation",
            "takeover",
            "attempt_status"
        ]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reopening_keeps_every_earlier_line() {
    let dir = temp_dir();
    let journal = Journal::open(&dir).unwrap();
    journal.append(&full_record(RecordKind::Verdict)).unwrap();
    journal
        .append(&full_record(RecordKind::Escalation))
        .unwrap();
    let before = lines(&journal);
    drop(journal);

    let journal = Journal::open(&dir).unwrap();
    journal.append(&full_record(RecordKind::Takeover)).unwrap();
    let after = lines(&journal);
    assert_eq!(after.len(), 3);
    assert_eq!(after[..2], before[..]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_torn_last_line_is_followed_by_a_new_line() {
    let dir = temp_dir();
    let path = dir.join("orchestrator").join("journal.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{\"kind\":\"verdict\"}\n{\"kind\":\"tor").unwrap();

    let journal = Journal::open(&dir).unwrap();
    journal.append(&full_record(RecordKind::Verdict)).unwrap();
    let lines = lines(&journal);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[1], "{\"kind\":\"tor");
    assert!(serde_json::from_str::<serde_json::Value>(&lines[2]).is_ok());
    assert!(std::fs::read(&path).unwrap().ends_with(b"\n"));

    // A file that already ends in a newline gets no blank line.
    drop(journal);
    let journal = Journal::open(&dir).unwrap();
    journal.append(&full_record(RecordKind::Verdict)).unwrap();
    assert!(self::lines(&journal).iter().all(|l| !l.is_empty()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn records_carry_evidence_references_and_digests_only() {
    let record = serde_json::to_value(full_record(RecordKind::Recommendation)).unwrap();
    let fields: Vec<_> = record.as_object().unwrap().keys().cloned().collect();
    for banned in [
        "excerpt",
        "excerpts",
        "transcript",
        "question",
        "text",
        "rationale",
    ] {
        assert!(!fields.iter().any(|f| f == banned), "field {banned}");
    }
    let evidence = &record["evidence"][0];
    let keys: Vec<_> = evidence.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["digest", "reference"]);
}

#[test]
fn sentinel_secrets_never_reach_the_journal() {
    const TOKEN: &str = "SENTINEL-SERVER-TOKEN-7f3a";
    const KEY: &str = "sk-ant-SENTINEL-PROVIDER-KEY-91c2";
    // SAFETY: nextest runs each test in its own process, and no other test here reads these
    // variables, so no thread reads the environment concurrently.
    unsafe {
        std::env::set_var("SYNTH_RC_TOKEN", TOKEN);
        std::env::set_var("ANTHROPIC_API_KEY", KEY);
    }
    let dir = temp_dir();
    let journal = Journal::open(&dir).unwrap();
    for kind in KINDS {
        journal.append(&full_record(kind)).unwrap();
        journal
            .append(&JournalRecord::new(kind, "session-2"))
            .unwrap();
    }
    drop(journal);
    let text = std::fs::read_to_string(dir.join("orchestrator").join("journal.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 10);
    assert!(!text.contains(TOKEN));
    assert!(!text.contains(KEY));
    std::fs::remove_dir_all(dir).unwrap();
}

fn open_store(dir: &Path) -> PendingStore {
    let journal = Arc::new(Journal::open(dir).unwrap());
    PendingStore::open(dir, journal).unwrap()
}

fn pending_path(dir: &Path) -> PathBuf {
    dir.join("orchestrator").join("pending.json")
}

fn seed_pending(dir: &Path, content: impl AsRef<[u8]>) {
    std::fs::create_dir_all(dir.join("orchestrator")).unwrap();
    std::fs::write(pending_path(dir), content).unwrap();
}

fn read_pending(dir: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(pending_path(dir)).unwrap()).unwrap()
}

fn seeded_record(attempt_id: Uuid, session_id: &str, state: &str) -> serde_json::Value {
    json!({
        "attempt_id": attempt_id,
        "session_id": session_id,
        "execution_id": "exec-1",
        "prompt_id": Uuid::new_v4(),
        "generation": 1,
        "selected_option": "1",
        "state": state,
    })
}

fn add(store: &PendingStore, session_id: &str) -> Uuid {
    store.add(session_id, None, Uuid::new_v4(), 1).unwrap()
}

fn states(store: &PendingStore) -> Vec<PendingState> {
    store.records().iter().map(|r| r.state).collect()
}

/// The journal's attempt rows as (attempt id, status).
fn attempt_rows(dir: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(dir.join("orchestrator").join("journal.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["kind"] == "attempt_status")
        .map(|row| {
            (
                row["attempt_id"].as_str().unwrap().to_owned(),
                row["attempt_status"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

// ORC-08/AC-14
#[test]
fn sentinel_secrets_never_reach_the_pending_file() {
    const TOKEN: &str = "SENTINEL-SERVER-TOKEN-7f3a";
    const KEY: &str = "sk-ant-SENTINEL-PROVIDER-KEY-91c2";
    // SAFETY: as in the journal's sentinel test, nextest runs each test in its own process.
    unsafe {
        std::env::set_var("SYNTH_RC_TOKEN", TOKEN);
        std::env::set_var("ANTHROPIC_API_KEY", KEY);
    }
    let dir = temp_dir();
    let store = open_store(&dir);
    let assert_clean = || {
        let text = std::fs::read_to_string(pending_path(&dir)).unwrap();
        assert!(!text.contains(TOKEN) && !text.contains(KEY));
    };
    let attempt = store
        .add("session-1", Some("exec-1".to_owned()), Uuid::new_v4(), 1)
        .unwrap();
    assert_clean();
    store.recommend(attempt, "1").unwrap();
    assert_clean();
    let _ = store.record_intent(attempt, "1").unwrap();
    assert_clean();

    // Ids and states only: no field could carry question text, an excerpt or a secret.
    let file = read_pending(&dir);
    let keys = |value: &serde_json::Value| -> Vec<String> {
        value.as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(keys(&file), ["loop_guard", "promotion", "records"]);
    assert_eq!(
        keys(&file["records"][0]),
        [
            "attempt_id",
            "execution_id",
            "generation",
            "prompt_id",
            "selected_option",
            "session_id",
            "state"
        ]
    );

    store.submitted(attempt).unwrap();
    assert_clean();
    store.close(attempt, Outcome::Confirmed).unwrap();
    assert_clean();
    std::fs::remove_dir_all(dir).unwrap();
}

// ORC-08/AC-15
#[test]
fn a_save_goes_through_a_temporary_file_in_the_same_directory() {
    let dir = temp_dir();
    // Left behind by a crash before the rename: never read, and replaced by the next save.
    let tmp = dir.join("orchestrator").join("pending.json.tmp");
    std::fs::create_dir_all(tmp.parent().unwrap()).unwrap();
    std::fs::write(&tmp, b"{\"records\":[{\"tor").unwrap();
    let store = open_store(&dir);
    add(&store, "session-1");
    assert!(!tmp.exists());
    let before = std::fs::read(pending_path(&dir)).unwrap();

    // With the temporary name taken, the save fails and the current file is untouched.
    std::fs::create_dir(&tmp).unwrap();
    assert!(store.add("session-2", None, Uuid::new_v4(), 1).is_err());
    assert_eq!(std::fs::read(pending_path(&dir)).unwrap(), before);
    assert_eq!(store.records().len(), 1);

    std::fs::remove_dir(&tmp).unwrap();
    add(&store, "session-2");
    assert!(!tmp.exists());
    assert_eq!(
        read_pending(&dir)["records"].as_array().unwrap().len(),
        2,
        "the rename replaces the existing file"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

// ORC-08/AC-16
#[test]
fn a_failed_save_gives_no_dispatch_permit() {
    let dir = temp_dir();
    let store = open_store(&dir);
    let attempt = add(&store, "session-1");
    let before = std::fs::read(pending_path(&dir)).unwrap();
    let tmp = dir.join("orchestrator").join("pending.json.tmp");
    std::fs::create_dir(&tmp).unwrap();

    assert!(matches!(
        store.record_intent(attempt, "1"),
        Err(PendingError::Io(_))
    ));
    assert_eq!(states(&store), [PendingState::Open]);
    assert_eq!(std::fs::read(pending_path(&dir)).unwrap(), before);
    assert!(attempt_rows(&dir).is_empty());

    // Nothing was dispatched, so the attempt can still be tried once the disk works again.
    std::fs::remove_dir(&tmp).unwrap();
    let permit = store.record_intent(attempt, "1").unwrap();
    assert_eq!(permit.attempt_id(), attempt);
    assert_eq!(read_pending(&dir)["records"][0]["state"], "dispatching");
    std::fs::remove_dir_all(dir).unwrap();
}

// ORC-08/AC-16: the rename fails while another process holds the file without delete sharing.
#[cfg(windows)]
#[test]
fn a_pending_file_held_by_another_process_gives_no_dispatch_permit() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = temp_dir();
    let store = open_store(&dir);
    let attempt = add(&store, "session-1");
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(pending_path(&dir))
        .unwrap();
    assert!(matches!(
        store.record_intent(attempt, "1"),
        Err(PendingError::Io(_))
    ));
    assert_eq!(states(&store), [PendingState::Open]);

    drop(held);
    assert!(store.record_intent(attempt, "1").is_ok());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_intent_that_cannot_be_journaled_gives_no_dispatch_permit() {
    let dir = temp_dir();
    let writable = Journal::open(&dir).unwrap();
    let journal = Journal {
        path: writable.path().to_owned(),
        file: Mutex::new(File::open(writable.path()).unwrap()),
    };
    let store = PendingStore::open(&dir, Arc::new(journal)).unwrap();
    let attempt = add(&store, "session-1");
    assert!(matches!(
        store.record_intent(attempt, "1"),
        Err(PendingError::Io(_))
    ));
    // The intent is on disk, so the attempt cannot be tried again.
    assert!(matches!(
        store.record_intent(attempt, "1"),
        Err(PendingError::WrongState(PendingState::Dispatching))
    ));
    std::fs::remove_dir_all(dir).unwrap();
}

// ORC-08/AC-17
#[test]
fn interrupted_attempts_load_as_uncertain_and_are_journaled() {
    let dir = temp_dir();
    let ids: Vec<Uuid> = (0..5).map(|_| Uuid::new_v4()).collect();
    let seeded = [
        "dispatching",
        "submitted",
        "open",
        "recommended",
        "uncertain",
    ];
    let records: Vec<_> = seeded
        .iter()
        .enumerate()
        .map(|(n, state)| seeded_record(ids[n], &format!("session-{n}"), state))
        .collect();
    seed_pending(
        &dir,
        json!({"records": records, "loop_guard": {}, "promotion": {}}).to_string(),
    );

    let store = open_store(&dir);
    let expected = [
        PendingState::Uncertain,
        PendingState::Uncertain,
        PendingState::Open,
        PendingState::Recommended,
        PendingState::Uncertain,
    ];
    assert_eq!(states(&store), expected);
    for (n, uncertain) in [true, true, false, false, true].into_iter().enumerate() {
        assert_eq!(store.is_uncertain(&format!("session-{n}")), uncertain);
    }
    let saved = read_pending(&dir);
    assert_eq!(saved["records"][0]["state"], "uncertain");
    assert_eq!(saved["records"][1]["state"], "uncertain");
    let rows = [
        (ids[0].to_string(), "uncertain".to_owned()),
        (ids[1].to_string(), "uncertain".to_owned()),
    ];
    assert_eq!(attempt_rows(&dir), rows);

    // A second restart changes and journals nothing more.
    drop(store);
    assert_eq!(states(&open_store(&dir)), expected);
    assert_eq!(attempt_rows(&dir), rows);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn undispatched_attempts_stay_suspended_after_a_restart_until_observed_again() {
    let dir = temp_dir();
    let store = open_store(&dir);
    let attempt = add(&store, "session-1");
    drop(store);

    let store = open_store(&dir);
    assert!(matches!(
        store.record_intent(attempt, "1"),
        Err(PendingError::Suspended)
    ));
    store.reobserved(attempt).unwrap();
    assert!(store.record_intent(attempt, "1").is_ok());
    std::fs::remove_dir_all(dir).unwrap();
}

// ORC-08/AC-18
#[test]
fn an_uncertain_attempt_is_never_dispatched_again() {
    let dir = temp_dir();
    let store = open_store(&dir);
    let attempt = add(&store, "session-1");
    let _ = store.record_intent(attempt, "1").unwrap();
    drop(store);

    let store = open_store(&dir);
    let refused = |result: Result<(), PendingError>| {
        assert!(matches!(
            result,
            Err(PendingError::WrongState(PendingState::Uncertain))
        ));
    };
    refused(store.record_intent(attempt, "1").map(drop));
    refused(store.recommend(attempt, "1"));
    refused(store.reobserved(attempt));
    refused(store.submitted(attempt));
    refused(store.uncertain(attempt));
    assert_eq!(states(&store), [PendingState::Uncertain]);

    // Nor does a new attempt get around it: the session waits until the uncertain one is closed.
    let next = add(&store, "session-1");
    assert!(matches!(
        store.record_intent(next, "1"),
        Err(PendingError::SessionUnresolved)
    ));
    let other = add(&store, "session-2");
    assert!(store.record_intent(other, "1").is_ok());

    store.close(attempt, Outcome::Cancelled).unwrap();
    assert!(!store.is_uncertain("session-1"));
    assert!(matches!(
        store.record_intent(attempt, "1"),
        Err(PendingError::UnknownAttempt)
    ));
    assert!(store.record_intent(next, "1").is_ok());
    std::fs::remove_dir_all(dir).unwrap();
}

// ORC-08/AC-19 and AC-22
#[test]
fn a_file_with_any_unparseable_section_is_moved_aside_and_every_session_is_uncertain() {
    let record = || seeded_record(Uuid::new_v4(), "session-1", "open");
    let bad_state = seeded_record(Uuid::new_v4(), "session-1", "no_such_state");
    let cases: [Vec<u8>; 9] = [
        Vec::new(),
        b"{\"records\":[{\"tor".to_vec(),
        b"\xff\xfe not UTF-8".to_vec(),
        json!({"records": [bad_state], "loop_guard": {}, "promotion": {}})
            .to_string()
            .into_bytes(),
        json!({"records": {}, "loop_guard": {}, "promotion": {}})
            .to_string()
            .into_bytes(),
        json!({"records": [record()], "loop_guard": [1], "promotion": {}})
            .to_string()
            .into_bytes(),
        json!({"records": [record()], "loop_guard": {}, "promotion": null})
            .to_string()
            .into_bytes(),
        json!({"records": [record()], "promotion": {}})
            .to_string()
            .into_bytes(),
        json!({"records": [record()], "loop_guard": {}})
            .to_string()
            .into_bytes(),
    ];
    for content in cases {
        let dir = temp_dir();
        seed_pending(&dir, &content);
        let store = open_store(&dir);

        assert!(store.records().is_empty());
        assert!(store.is_uncertain("session-1") && store.is_uncertain("never-seen"));
        let aside: Vec<_> = std::fs::read_dir(dir.join("orchestrator"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                name.strip_prefix("pending.json.corrupt-")
                    .is_some_and(|ts| ts.parse::<u64>().is_ok())
            })
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(std::fs::read(&aside[0]).unwrap(), content);

        // New questions are kept, but none gets a permit, and the moved file stays as it was.
        let attempt = add(&store, "never-seen");
        assert!(matches!(
            store.record_intent(attempt, "1"),
            Err(PendingError::SessionUnresolved)
        ));
        assert_eq!(std::fs::read(&aside[0]).unwrap(), content);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_file_moved_aside_never_replaces_an_earlier_one() {
    let dir = temp_dir();
    for content in ["first", "second", "third"] {
        seed_pending(&dir, content);
        open_store(&dir);
    }
    let mut kept: Vec<String> = std::fs::read_dir(dir.join("orchestrator"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".corrupt-"))
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect();
    kept.sort();
    assert_eq!(kept, ["first", "second", "third"]);
    std::fs::remove_dir_all(dir).unwrap();
}

// ORC-08/AC-21
#[test]
fn every_save_writes_all_three_sections_together() {
    let dir = temp_dir();
    let store = open_store(&dir);
    add(&store, "session-1");
    let first = read_pending(&dir);
    assert_eq!(first["loop_guard"], json!({}));
    assert_eq!(first["promotion"], json!({}));

    {
        let mut state = store.state.lock().unwrap();
        state.file.loop_guard.insert("count".to_owned(), json!(3));
        state
            .file
            .promotion
            .insert("demoted".to_owned(), json!(["k"]));
    }
    // A failed save changes no section on disk.
    let tmp = dir.join("orchestrator").join("pending.json.tmp");
    std::fs::create_dir(&tmp).unwrap();
    assert!(store.add("session-2", None, Uuid::new_v4(), 1).is_err());
    assert_eq!(read_pending(&dir), first);
    std::fs::remove_dir(&tmp).unwrap();

    // The next successful one carries all three.
    add(&store, "session-2");
    let second = read_pending(&dir);
    assert_eq!(second["records"].as_array().unwrap().len(), 2);
    assert_eq!(second["loop_guard"], json!({"count": 3}));
    assert_eq!(second["promotion"], json!({"demoted": ["k"]}));
    std::fs::remove_dir_all(dir).unwrap();
}

// ORC-08/AC-23
#[test]
fn a_closed_attempt_is_journaled_and_dropped_without_touching_the_other_sections() {
    let dir = temp_dir();
    let outcomes = [
        (Outcome::Confirmed, "confirmed"),
        (Outcome::ClosedUnconfirmed, "closed_unconfirmed"),
        (Outcome::Rejected, "rejected"),
        (Outcome::Cancelled, "cancelled"),
        (Outcome::Escalated, "escalated"),
    ];
    let ids: Vec<Uuid> = outcomes.iter().map(|_| Uuid::new_v4()).collect();
    let records: Vec<_> = ids
        .iter()
        .map(|id| seeded_record(*id, "session-1", "uncertain"))
        .collect();
    let loop_guard = json!({"holds": [{"binding": "b1", "until": 7}], "count": 2});
    let promotion = json!({"demoted": {"k1": 1_798_000_000_u64}});
    seed_pending(
        &dir,
        json!({"records": records, "loop_guard": loop_guard, "promotion": promotion}).to_string(),
    );

    let store = open_store(&dir);
    for (n, (outcome, status)) in outcomes.into_iter().enumerate() {
        store.close(ids[n], outcome).unwrap();
        let saved = read_pending(&dir);
        assert_eq!(
            saved["records"].as_array().unwrap().len(),
            ids.len() - n - 1
        );
        assert_eq!(saved["loop_guard"], loop_guard);
        assert_eq!(saved["promotion"], promotion);
        assert_eq!(
            attempt_rows(&dir).last().unwrap(),
            &(ids[n].to_string(), status.to_owned())
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_attempt_is_journaled_from_intent_to_outcome() {
    let dir = temp_dir();
    let store = open_store(&dir);
    let attempt = add(&store, "session-1");
    store.recommend(attempt, "2").unwrap();
    assert_eq!(states(&store), [PendingState::Recommended]);
    let _ = store.record_intent(attempt, "1").unwrap();
    assert_eq!(
        store.records()[0].selected_option.as_deref(),
        Some("1"),
        "the intent names the option that is sent"
    );
    // One unresolved attempt per session.
    let second = add(&store, "session-1");
    assert!(matches!(
        store.record_intent(second, "1"),
        Err(PendingError::SessionUnresolved)
    ));
    store.submitted(attempt).unwrap();
    store.uncertain(attempt).unwrap();
    assert!(store.is_uncertain("session-1"));
    store.close(attempt, Outcome::Rejected).unwrap();
    let statuses: Vec<String> = attempt_rows(&dir).into_iter().map(|(_, s)| s).collect();
    assert_eq!(
        statuses,
        ["dispatching", "submitted", "uncertain", "rejected"]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn intents_of_parallel_sessions_all_reach_the_file() {
    let dir = temp_dir();
    let store = open_store(&dir);
    std::thread::scope(|scope| {
        for n in 0..8 {
            let store = &store;
            scope.spawn(move || {
                let attempt = add(store, &format!("session-{n}"));
                let _ = store.record_intent(attempt, "1").unwrap();
            });
        }
    });
    let saved = read_pending(&dir);
    let records = saved["records"].as_array().unwrap();
    assert_eq!(records.len(), 8);
    assert!(records.iter().all(|r| r["state"] == "dispatching"));
    std::fs::remove_dir_all(dir).unwrap();
}
