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
