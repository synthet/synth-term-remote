use std::path::PathBuf;

use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::*;
use crate::orchestrator::config::{Budget, Mode};

const TOKEN: &str = "5f1c0e7ab94d4c3e8a6f2b7d9c0e1f2a";

/// A temp workspace, removed on drop.
struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("synth-rc-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("root").join("docs")).unwrap();
        Self(dir)
    }

    fn root(&self) -> PathBuf {
        self.0.join("root")
    }

    fn write(&self, rel_path: &str, content: impl AsRef<[u8]>) {
        std::fs::write(self.root().join(rel_path), content).unwrap();
    }

    fn profile(&self, attachments: &[&str], bytes: u64) -> Profile {
        Profile {
            mode: Mode::Recommend,
            decider: Some("jev".to_owned()),
            writer: None,
            unsafe_direct_write: false,
            task: "Choose the report format".to_owned(),
            workspace_root: self.root(),
            attachments: attachments.iter().map(PathBuf::from).collect(),
            send_excerpts: true,
            share_question: false,
            decision_classes: vec!["choice".to_owned()],
            budget: Budget { bytes, seconds: 30 },
            auto_enroll: None,
            max_attempts: None,
            max_runtime_secs: None,
            max_cost_usd: None,
        }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn input(rows: &[&str]) -> DecisionInput {
    DecisionInput {
        goal: "Choose the report format".to_owned(),
        question: "Which format?".to_owned(),
        options: vec![
            OptionRef {
                id: "1".to_owned(),
                label: "Markdown".to_owned(),
            },
            OptionRef {
                id: "2".to_owned(),
                label: "HTML".to_owned(),
            },
        ],
        terminal_rows: rows.iter().map(|r| (*r).to_owned()).collect(),
    }
}

/// Bytes of the parts that are never cut, for `input` and these attachments.
fn fixed_bytes(attachments: &[&str]) -> u64 {
    let references: usize = attachments.iter().map(|a| a.len() + 64).sum();
    ("Choose the report format".len() + "Which format?".len() + "1Markdown2HTML".len() + references)
        as u64
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A directory link that needs no privilege: a junction on Windows, a symlink elsewhere.
fn link_dir(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink /J failed: {made:?}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

fn refused(result: Result<EvidencePacket, EvidenceError>) -> RefuseReason {
    match result {
        Err(EvidenceError::Attachment { reason, .. }) => reason,
        other => panic!("expected a refused attachment, got {other:?}"),
    }
}

#[test]
fn an_attached_file_inside_the_root_is_excerpted_with_path_lines_and_digest() {
    let ws = Workspace::new();
    let content = "one\r\ntwo\nthree";
    ws.write("docs/spec.md", content);
    let packet = build(
        &ws.profile(&["./docs/spec.md"], 4096),
        &input(&["row"]),
        &[],
    )
    .unwrap();
    assert_eq!(
        packet,
        EvidencePacket {
            goal: "Choose the report format".to_owned(),
            question: "Which format?".to_owned(),
            options: input(&[]).options,
            terminal_context: vec!["row".to_owned()],
            excerpts: vec![Excerpt {
                rel_path: "docs/spec.md".to_owned(),
                lines: LineRange { first: 1, last: 3 },
                sha256: sha256_hex(content.as_bytes()),
                text: Some(content.to_owned()),
            }],
            truncated: false,
        }
    );
}

#[test]
fn an_attachment_that_leaves_the_root_through_a_link_is_refused() {
    let ws = Workspace::new();
    let outside = ws.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "private").unwrap();
    link_dir(&ws.root().join("linked"), &outside);
    assert!(ws.root().join("linked").join("secret.txt").exists());

    let error = build(&ws.profile(&["linked/secret.txt"], 4096), &input(&[]), &[]).unwrap_err();
    assert_eq!(
        error,
        EvidenceError::Attachment {
            rel_path: "linked/secret.txt".to_owned(),
            reason: RefuseReason::OutsideWorkspace,
        }
    );
}

#[test]
fn a_sibling_directory_that_shares_the_root_name_prefix_is_outside() {
    let ws = Workspace::new();
    let sibling = ws.0.join("root2");
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::write(sibling.join("a.txt"), "private").unwrap();
    link_dir(&ws.root().join("linked"), &sibling);
    let result = build(&ws.profile(&["linked/a.txt"], 4096), &input(&[]), &[]);
    assert_eq!(refused(result), RefuseReason::OutsideWorkspace);
}

#[test]
fn a_link_that_stays_inside_the_root_is_accepted() {
    let ws = Workspace::new();
    ws.write("docs/a.txt", "fine");
    link_dir(&ws.root().join("linked"), &ws.root().join("docs"));
    let packet = build(&ws.profile(&["linked/a.txt"], 4096), &input(&[]), &[]).unwrap();
    assert_eq!(packet.excerpts[0].text.as_deref(), Some("fine"));
}

#[test]
fn missing_directory_and_binary_attachments_are_refused() {
    let ws = Workspace::new();
    ws.write("docs/utf16.txt", [0xff, 0xfe, b'a', 0]);
    for (attachment, reason) in [
        ("docs/none.md", RefuseReason::Missing),
        ("docs", RefuseReason::NotAFile),
        ("docs/utf16.txt", RefuseReason::NotText),
    ] {
        let result = build(&ws.profile(&[attachment], 4096), &input(&[]), &[]);
        assert_eq!(refused(result), reason, "{attachment}");
    }
}

#[test]
fn without_send_excerpts_only_path_lines_and_digest_are_emitted() {
    let ws = Workspace::new();
    ws.write("docs/spec.md", "private line\nsecond\n");
    let mut profile = ws.profile(&["docs/spec.md"], 4096);
    profile.send_excerpts = false;
    let packet = build(&profile, &input(&[]), &[]).unwrap();
    assert_eq!(
        packet.excerpts,
        [Excerpt {
            rel_path: "docs/spec.md".to_owned(),
            lines: LineRange { first: 1, last: 2 },
            sha256: sha256_hex(b"private line\nsecond\n"),
            text: None,
        }]
    );
    assert!(!packet.truncated);
    let json = serde_json::to_string(&packet).unwrap();
    assert!(!json.contains("private line"), "{json}");
}

#[test]
fn the_packet_never_shows_the_absolute_workspace_path() {
    let ws = Workspace::new();
    ws.write("docs/spec.md", "text");
    let packet = build(&ws.profile(&["docs/spec.md"], 4096), &input(&[]), &[]).unwrap();
    let json = serde_json::to_string(&packet).unwrap();
    let workspace_name = ws.0.file_name().unwrap().to_str().unwrap();
    assert!(!json.contains(workspace_name), "{json}");
}

#[test]
fn every_token_occurrence_in_any_packet_text_is_redacted() {
    let ws = Workspace::new();
    ws.write("docs/env.txt", format!("A={TOKEN}\nB={TOKEN}{TOKEN}\n"));
    let mut input = input(&[&format!("$ echo {TOKEN} {TOKEN}"), "done"]);
    input.goal = format!("goal {TOKEN}");
    input.question = format!("Use {TOKEN}?");
    input.options[0].label = format!("Yes, {TOKEN}");
    let packet = build(&ws.profile(&["docs/env.txt"], 4096), &input, &[TOKEN]).unwrap();

    assert_eq!(
        packet.terminal_context,
        ["$ echo [redacted] [redacted]", "done"]
    );
    assert_eq!(
        packet.excerpts[0].text.as_deref(),
        Some("A=[redacted]\nB=[redacted][redacted]\n")
    );
    assert_eq!(packet.goal, "goal [redacted]");
    assert_eq!(packet.question, "Use [redacted]?");
    assert_eq!(packet.options[0].label, "Yes, [redacted]");
    assert!(!serde_json::to_string(&packet).unwrap().contains(TOKEN));
}

#[test]
fn a_token_wrapped_over_terminal_rows_is_redacted_on_each_row() {
    let ws = Workspace::new();
    let (head, rest) = TOKEN.split_at(10);
    let (middle, tail) = rest.split_at(12);
    let rows = [
        format!("TOKEN={head}"),
        middle.to_owned(),
        format!("{tail} $"),
    ];
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    let packet = build(&ws.profile(&[], 4096), &input(&rows), &[TOKEN]).unwrap();
    assert_eq!(
        packet.terminal_context,
        ["TOKEN=[redacted]", "[redacted]", "[redacted] $"]
    );
}

#[test]
fn an_empty_secret_redacts_nothing() {
    let ws = Workspace::new();
    let packet = build(&ws.profile(&[], 4096), &input(&["row"]), &[""]).unwrap();
    assert_eq!(packet.terminal_context, ["row"]);
}

#[test]
fn over_budget_files_keep_whole_leading_lines_and_mark_the_packet_truncated() {
    let ws = Workspace::new();
    // Two-byte characters, so a byte cut could land inside one.
    ws.write("docs/a.txt", "éé\néé\néé\n");
    let fixed = fixed_bytes(&["docs/a.txt"]);
    for (room, text, last, truncated) in [
        (15, Some("éé\néé\néé\n"), 3, false),
        (14, Some("éé\néé\n"), 2, true),
        (10, Some("éé\néé\n"), 2, true),
        (8, Some("éé\n"), 1, true),
        (4, None, 3, true),
    ] {
        let profile = ws.profile(&["docs/a.txt"], fixed + room);
        let packet = build(&profile, &input(&[]), &[]).unwrap();
        let excerpt = &packet.excerpts[0];
        assert_eq!(excerpt.text.as_deref(), text, "room {room}");
        assert_eq!(excerpt.lines, LineRange { first: 1, last }, "room {room}");
        assert_eq!(packet.truncated, truncated, "room {room}");
        assert_eq!(excerpt.sha256, sha256_hex("éé\néé\néé\n".as_bytes()));
    }
}

#[test]
fn over_budget_terminal_context_keeps_the_latest_rows() {
    let ws = Workspace::new();
    let budget = fixed_bytes(&[]) + 8;
    let packet = build(
        &ws.profile(&[], budget),
        &input(&["old", "mid", "new"]),
        &[],
    )
    .unwrap();
    assert_eq!(packet.terminal_context, ["mid", "new"]);
    assert!(packet.truncated);
}

#[test]
fn a_token_cut_by_the_budget_leaves_no_prefix_behind() {
    let ws = Workspace::new();
    ws.write("docs/env.txt", format!("first\nB={TOKEN}\n"));
    let fixed = fixed_bytes(&["docs/env.txt"]);
    for room in 6..48 {
        let profile = ws.profile(&["docs/env.txt"], fixed + room);
        let packet = build(&profile, &input(&[]), &[TOKEN]).unwrap();
        let text = packet.excerpts[0].text.as_deref().unwrap();
        assert!(!text.contains(&TOKEN[..4]), "room {room}: {text}");
    }
}

#[test]
fn a_packet_whose_fixed_parts_exceed_the_budget_is_refused() {
    let ws = Workspace::new();
    let budget = fixed_bytes(&[]);
    assert!(build(&ws.profile(&[], budget), &input(&[]), &[]).is_ok());
    assert_eq!(
        build(&ws.profile(&[], budget - 1), &input(&[]), &[]),
        Err(EvidenceError::OverBudget)
    );
}

#[test]
fn recheck_reports_changed_deleted_and_relinked_files() {
    let ws = Workspace::new();
    let outside = ws.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("moved.txt"), "same").unwrap();
    std::fs::create_dir_all(ws.root().join("dir")).unwrap();
    ws.write("docs/same.txt", "same");
    ws.write("docs/changed.txt", "one\ntwo\n");
    ws.write("docs/deleted.txt", "gone");
    ws.write("dir/moved.txt", "same");
    let attachments = [
        "docs/same.txt",
        "docs/changed.txt",
        "docs/deleted.txt",
        "dir/moved.txt",
    ];
    let mut profile = ws.profile(&attachments, 4096);
    profile.send_excerpts = false;
    let packet = build(&profile, &input(&[]), &[]).unwrap();
    assert_eq!(recheck(&ws.root(), &packet), []);

    ws.write("docs/changed.txt", "one\nTWO\n");
    std::fs::remove_file(ws.root().join("docs/deleted.txt")).unwrap();
    std::fs::remove_dir_all(ws.root().join("dir")).unwrap();
    link_dir(&ws.root().join("dir"), &outside);
    let stale: Vec<String> = recheck(&ws.root(), &packet)
        .into_iter()
        .map(|s| s.rel_path)
        .collect();
    assert_eq!(stale, attachments[1..]);
}

#[test]
fn recheck_sees_a_change_outside_the_lines_that_fit() {
    let ws = Workspace::new();
    ws.write("docs/a.txt", "first\nsecond\n");
    let profile = ws.profile(&["docs/a.txt"], fixed_bytes(&["docs/a.txt"]) + 6);
    let packet = build(&profile, &input(&[]), &[]).unwrap();
    assert_eq!(packet.excerpts[0].text.as_deref(), Some("first\n"));
    ws.write("docs/a.txt", "first\nSECOND\n");
    assert_eq!(recheck(&ws.root(), &packet).len(), 1);
}

/// Whether any `MIN_FRAGMENT_CHARS` consecutive characters of the token survive in `text`.
fn leaks(text: &str) -> bool {
    (0..=TOKEN.len() - MIN_FRAGMENT_CHARS).any(|i| text.contains(&TOKEN[i..i + MIN_FRAGMENT_CHARS]))
}

// warpr-69d00 AC-1
#[test]
fn a_token_split_over_rows_by_borders_indentation_or_padding_leaves_no_fragment() {
    let ws = Workspace::new();
    let (a, rest) = TOKEN.split_at(11);
    let (b, c) = rest.split_at(13);
    assert_eq!(
        c.len(),
        MIN_FRAGMENT_CHARS,
        "the shortest piece is exactly the limit"
    );
    let layouts = [
        // Box borders.
        [
            format!("│ key {a} │"),
            format!("│ {b} │"),
            format!("│ {c}       │"),
        ],
        [format!("╭─ {a} ─╮"), format!("│{b}│"), format!("╰─{c}─╯")],
        // Indentation.
        [
            format!("  token: {a}"),
            format!("         {b}"),
            format!("         {c}"),
        ],
        // Trailing padding.
        [
            format!("{a}          "),
            format!("{b}   "),
            format!("{c} $"),
        ],
    ];
    for rows in layouts {
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        let packet = build(&ws.profile(&[], 4096), &input(&rows), &[TOKEN]).unwrap();
        for row in &packet.terminal_context {
            assert!(!leaks(row), "{row} in {:?}", packet.terminal_context);
            assert!(row.contains(REDACTED), "{row}");
        }
    }
}

// warpr-69d00 AC-2
#[test]
fn a_token_split_by_a_space_or_newline_in_the_question_or_a_label_leaves_no_fragment() {
    let ws = Workspace::new();
    for separator in [" ", "\n", "  \n    ", "\r\n"] {
        let split = format!("{}{separator}{}", &TOKEN[..16], &TOKEN[16..]);
        let mut input = input(&["row"]);
        input.goal = format!("goal {split}");
        input.question = format!("Use {split}?");
        input.options[1].label = format!("Yes, {split}");
        let packet = build(&ws.profile(&[], 4096), &input, &[TOKEN]).unwrap();
        for text in [&packet.goal, &packet.question, &packet.options[1].label] {
            assert!(!leaks(text), "{text:?} (separator {separator:?})");
        }
        assert!(!leaks(&serde_json::to_string(&packet).unwrap()));
    }
}

#[test]
fn text_sharing_fewer_than_eight_characters_with_a_secret_is_kept() {
    let ws = Workspace::new();
    let row = format!("commit {} is fine", &TOKEN[..MIN_FRAGMENT_CHARS - 1]);
    let packet = build(&ws.profile(&[], 4096), &input(&[&row]), &[TOKEN]).unwrap();
    assert_eq!(packet.terminal_context, [row]);
}

#[test]
fn a_secret_shorter_than_eight_characters_is_redacted_only_where_it_appears_whole() {
    let ws = Workspace::new();
    let packet = build(
        &ws.profile(&[], 4096),
        &input(&["pin 4831 and 48312"]),
        &["48312"],
    )
    .unwrap();
    assert_eq!(packet.terminal_context, ["pin 4831 and [redacted]"]);
}
