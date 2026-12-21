use super::*;

/// An absolute path on the platform running the tests.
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

/// A config that uses every table and is valid.
fn full() -> String {
    format!(
        r#"delegate_versions = []
direct_versions = []

[orchestrator]
max_concurrent_decisions = 3
observe_all = true
operator_enabled = true
operator_origin = "https://desk.local:8787"

[deciders.review]
kind = "anthropic_api"
model = "claude-opus-5-6"
max_tokens = 1024
timeout_secs = 20
effort = "high"

[deciders.cli]
kind = "claude_cli"
executable = '{exe}'
timeout_secs = 60
max_budget_usd = 0.5

[deciders.codex]
kind = "codex_cli"
executable = '{exe}'
timeout_secs = 60

[deciders.judge]
kind = "jev"
command = '{exe}'
args = ["mcp"]
timeout_secs = 20

[deciders.two_stage]
kind = "chain"
reviewer = "review"
judge = "judge"

[notify.ntfy]
url = "https://ntfy.sh"
topic_file = '{root}\topic'
include_question = false

[profiles.reports]
mode = "recommend"
decider = "two_stage"
task = "Choose the report format"
workspace_root = '{root}'
attachments = ["docs/spec.md"]
send_excerpts = false
decision_classes = ["choice"]
budget = {{ bytes = 8192, seconds = 30 }}

[profiles.watch]
mode = "observe"
task = "Watch only"
workspace_root = '{root}'
budget = {{ bytes = 1, seconds = 1 }}
"#,
        exe = exe(),
        root = root(),
    )
}

fn parse_str(text: &str) -> Result<LoadedConfig, ConfigError> {
    parse(text.as_bytes())
}

fn profile_with(fields: &str) -> String {
    format!(
        r#"[deciders.judge]
kind = "jev"
command = '{exe}'
timeout_secs = 20

[profiles.p]
task = "t"
workspace_root = '{root}'
budget = {{ bytes = 1, seconds = 1 }}
{fields}
"#,
        exe = exe(),
        root = root(),
    )
}

fn assert_invalid(text: &str, why: &str) {
    match parse_str(text) {
        Err(ConfigError::Invalid(message)) => {
            assert!(message.contains(why), "{message:?} should mention {why:?}")
        }
        other => panic!("expected Invalid({why}), got {other:?}"),
    }
}

#[test]
fn a_full_config_loads_with_every_table() {
    let loaded = parse_str(&full()).expect("valid");
    let config = &loaded.config;
    assert_eq!(config.orchestrator.max_concurrent_decisions, 3);
    assert_eq!(config.deciders.len(), 5);
    assert!(matches!(
        config.deciders["two_stage"],
        DeciderConfig::Chain(_)
    ));
    assert_eq!(config.profiles["reports"].mode, Mode::Recommend);
    assert_eq!(config.profiles["watch"].decider, None);
    assert!(config.notify.ntfy.is_some());
}

#[test]
fn an_empty_file_is_a_valid_config_with_defaults() {
    let loaded = parse_str("").expect("valid");
    assert_eq!(loaded.config, OrchestratorConfig::default());
    assert_eq!(loaded.config.orchestrator.max_concurrent_decisions, 2);
    assert!(!loaded.config.orchestrator.observe_all);
    assert!(!loaded.config.orchestrator.operator_enabled);
}

#[test]
fn unknown_fields_are_rejected_at_every_level() {
    let base = full();
    let cases = [
        ("top level", base.replacen("delegate_versions = []", "api_key = \"x\"\ndelegate_versions = []", 1)),
        ("orchestrator", base.replacen("observe_all = true", "observe_all = true\ntoken = \"x\"", 1)),
        ("jev", base.replacen("args = [\"mcp\"]", "args = [\"mcp\"]\nmodel = \"m\"", 1)),
        ("anthropic_api", base.replacen("effort = \"high\"", "effort = \"high\"\ncommand = 'x'", 1)),
        ("claude_cli", base.replacen("max_budget_usd = 0.5", "max_budget_usd = 0.5\napi_key = \"x\"", 1)),
        ("codex_cli", base.replacen("kind = \"codex_cli\"", "kind = \"codex_cli\"\nmax_budget_usd = 1.0", 1)),
        ("chain", base.replacen("judge = \"judge\"", "judge = \"judge\"\nfallback = \"review\"", 1)),
        ("ntfy", base.replacen("include_question = false", "include_question = false\ntopic = \"secret-topic\"", 1)),
        ("profile", base.replacen("send_excerpts = false", "send_excerpts = false\nsecret = \"x\"", 1)),
        ("budget", base.replacen("bytes = 8192, seconds = 30", "bytes = 8192, seconds = 30, tokens = 5", 1)),
        ("auto_enroll", base.replacen("send_excerpts = false", "send_excerpts = false\nauto_enroll = { host = \"h\", title = \"t\" }", 1)),
        ("version tuple", base.replacen("direct_versions = []", "direct_versions = [{ adapter = \"a\", recognizer = \"r\", claude_code = \"c\", pwd = \"p\" }]", 1)),
        ("unknown decider kind", base.replacen("kind = \"codex_cli\"", "kind = \"shell\"", 1)),
    ];
    for (what, text) in cases {
        assert_ne!(text, base, "{what}: the case must change the file");
        assert!(
            matches!(parse_str(&text), Err(ConfigError::Parse { .. })),
            "{what} should fail to parse"
        );
    }
}

#[test]
fn a_rejected_secret_is_never_quoted_in_the_error() {
    let text = full().replacen(
        "observe_all = true",
        "observe_all = true\ntoken = \"sk-SHOULD-NOT-LEAK-123\"",
        1,
    );
    let error = parse_str(&text).expect_err("rejected").to_string();
    assert!(!error.contains("SHOULD-NOT-LEAK"), "{error}");
    assert!(error.contains("token"), "the error names the key: {error}");
    assert!(error.starts_with("line "), "{error}");
}

#[test]
fn the_revision_is_the_first_eight_bytes_of_the_sha256_of_the_file() {
    // sha256("[orchestrator]\nmax_concurrent_decisions = 2\n") starts c81a53886452daeb.
    let bytes = b"[orchestrator]\nmax_concurrent_decisions = 2\n";
    assert_eq!(policy_revision(bytes), 0xc81a_5388_6452_daeb);
    assert_eq!(parse(bytes).unwrap().policy_revision, 0xc81a_5388_6452_daeb);
}

#[test]
fn the_same_content_gives_the_same_revision_and_any_change_a_new_one() {
    let text = full();
    let first = parse_str(&text).unwrap().policy_revision;
    assert_eq!(parse_str(&text).unwrap().policy_revision, first);
    // A comment or whitespace change is still a content change.
    let commented = format!("# note\n{text}");
    assert_ne!(parse_str(&commented).unwrap().policy_revision, first);
    let changed = text.replacen(
        "max_concurrent_decisions = 3",
        "max_concurrent_decisions = 4",
        1,
    );
    assert_ne!(parse_str(&changed).unwrap().policy_revision, first);
}

#[test]
fn loading_a_file_hashes_its_exact_bytes() {
    let dir = std::env::temp_dir().join(format!("orc-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("orchestrator.toml");
    let text = full();
    std::fs::write(&path, &text).unwrap();
    let loaded = load(&path).unwrap();
    assert_eq!(loaded.policy_revision, policy_revision(text.as_bytes()));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(matches!(load(&path), Err(ConfigError::Io { .. })));
}

#[test]
fn profile_modes_deciders_and_writers_are_checked() {
    assert!(parse_str(&profile_with("mode = \"recommend\"\ndecider = \"judge\"")).is_ok());
    assert!(parse_str(&profile_with("mode = \"observe\"")).is_ok());
    assert!(
        parse_str(&profile_with(
            "mode = \"delegate\"\ndecider = \"judge\"\nwriter = \"host_gate\""
        ))
        .is_ok()
    );
    assert!(parse_str(&profile_with(
        "mode = \"delegate\"\ndecider = \"judge\"\nwriter = \"direct\"\nunsafe_direct_write = true\nmax_attempts = 3\nmax_runtime_secs = 600\nmax_cost_usd = 2.0"
    ))
    .is_ok());

    assert_invalid(
        &profile_with("mode = \"observe\"\ndecider = \"judge\""),
        "observe takes no decider",
    );
    assert_invalid(&profile_with("mode = \"recommend\""), "need a decider");
    assert_invalid(
        &profile_with("mode = \"recommend\"\ndecider = \"nope\""),
        "names no [deciders]",
    );
    assert_invalid(
        &profile_with("mode = \"recommend\"\ndecider = \"judge\"\nwriter = \"host_gate\""),
        "only delegate",
    );
    assert_invalid(
        &profile_with(
            "mode = \"delegate\"\ndecider = \"judge\"\nwriter = \"direct\"\nmax_attempts = 3\nmax_runtime_secs = 600\nmax_cost_usd = 2.0",
        ),
        "unsafe_direct_write",
    );
    assert_invalid(
        &profile_with(
            "mode = \"delegate\"\ndecider = \"judge\"\nwriter = \"host_gate\"\nunsafe_direct_write = true",
        ),
        "unsafe_direct_write",
    );
    assert_invalid(
        &profile_with("mode = \"delegate\"\ndecider = \"judge\"\nunsafe_direct_write = true"),
        "unsafe_direct_write",
    );
    assert_invalid(
        &profile_with(
            "mode = \"delegate\"\ndecider = \"judge\"\nwriter = \"direct\"\nunsafe_direct_write = true\nmax_attempts = 3",
        ),
        "needs max_attempts",
    );
    assert_invalid(
        &profile_with(
            "mode = \"delegate\"\ndecider = \"judge\"\nwriter = \"direct\"\nunsafe_direct_write = true\nmax_attempts = 0\nmax_runtime_secs = 600\nmax_cost_usd = 2.0",
        ),
        "must be positive",
    );
    assert_invalid(
        &profile_with("mode = \"observe\"\nmax_cost_usd = -1.0"),
        "must be positive",
    );
}

#[test]
fn paths_budgets_and_auto_enroll_are_checked() {
    let relative =
        profile_with("mode = \"observe\"").replace(&format!("'{}'", root()), "'reports'");
    assert_invalid(&relative, "workspace_root must be an absolute path");
    assert_invalid(
        &profile_with("mode = \"observe\"\nattachments = [\"../secrets.txt\"]"),
        "attachments",
    );
    let absolute_attachment = format!("mode = \"observe\"\nattachments = ['{}']", exe());
    assert_invalid(&profile_with(&absolute_attachment), "attachments");
    let zero = profile_with("mode = \"observe\"")
        .replace("bytes = 1, seconds = 1", "bytes = 0, seconds = 1");
    assert_invalid(&zero, "budget");
    assert_invalid(
        &profile_with("mode = \"observe\"\nauto_enroll = { host = \" \" }"),
        "auto_enroll.host",
    );

    let twice = format!(
        "{}auto_enroll = {{ host = \"desk\" }}\n\n[profiles.q]\nmode = \"observe\"\ntask = \"t\"\nworkspace_root = '{}'\nbudget = {{ bytes = 1, seconds = 1 }}\nauto_enroll = {{ host = \"desk\" }}\n",
        profile_with("mode = \"observe\""),
        root()
    );
    assert_invalid(&twice, "used by another profile");
}

#[test]
fn deciders_are_checked() {
    let base = full();
    assert_invalid(
        &base.replacen("judge = \"judge\"", "judge = \"review\"", 1),
        "judge must be a jev decider",
    );
    assert_invalid(
        &base.replacen("reviewer = \"review\"", "reviewer = \"judge\"", 1),
        "reviewer must be a CLI or API decider",
    );
    assert_invalid(
        &base.replacen("reviewer = \"review\"", "reviewer = \"two_stage\"", 1),
        "reviewer must be a CLI or API decider",
    );
    assert_invalid(
        &base.replacen("reviewer = \"review\"", "reviewer = \"missing\"", 1),
        "reviewer names no decider",
    );
    assert_invalid(
        &base.replacen("args = [\"mcp\"]", "args = [\"mcp\", \"--api-key=abc\"]", 1),
        "must not carry credentials",
    );
    assert_invalid(
        &base.replacen(
            &format!("command = '{}'", exe()),
            "command = 'jev-mcp.exe'",
            1,
        ),
        "command must be an absolute path",
    );
    assert_invalid(
        &base.replacen("timeout_secs = 20\neffort", "timeout_secs = 0\neffort", 1),
        "timeout_secs must be positive",
    );
    assert_invalid(
        &base.replacen("max_tokens = 1024", "max_tokens = 0", 1),
        "max_tokens",
    );
    assert_invalid(
        &base.replacen("max_budget_usd = 0.5", "max_budget_usd = 0.0", 1),
        "max_budget_usd",
    );
}

#[test]
fn notify_operator_and_versions_are_checked() {
    let base = full();
    assert_invalid(
        &base.replacen("https://ntfy.sh", "http://ntfy.sh", 1),
        "notify.ntfy.url",
    );
    assert_invalid(
        &base.replacen("https://ntfy.sh", "https://user:pw@ntfy.sh", 1),
        "notify.ntfy.url",
    );
    assert_invalid(
        &base.replacen("https://ntfy.sh", "https://ntfy.sh/?auth=x", 1),
        "notify.ntfy.url",
    );
    assert_invalid(
        &base.replacen("https://ntfy.sh", "https://ntfy.sh/#x", 1),
        "notify.ntfy.url",
    );
    assert_invalid(
        &base.replacen(
            &format!("topic_file = '{}\\topic'", root()),
            "topic_file = 'topic'",
            1,
        ),
        "topic_file",
    );
    assert_invalid(
        &base.replacen("https://desk.local:8787", "https://desk.local:8787/path", 1),
        "operator_origin",
    );
    assert_invalid(
        &base.replacen(
            "max_concurrent_decisions = 3",
            "max_concurrent_decisions = 0",
            1,
        ),
        "max_concurrent_decisions",
    );
    assert_invalid(
        &base.replacen(
            "direct_versions = []",
            "direct_versions = [{ adapter = \"a\", recognizer = \"\", claude_code = \"c\" }]",
            1,
        ),
        "direct_versions",
    );
}

#[test]
fn the_example_file_loads_and_grants_nothing() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/orchestrator.example.toml");
    let loaded = load(&path).expect("example loads");
    let config = loaded.config;
    assert!(
        config
            .profiles
            .values()
            .all(|p| p.mode != Mode::Delegate && p.writer.is_none())
    );
    assert!(config.delegate_versions.is_empty());
    assert!(config.direct_versions.is_empty());
    assert!(!config.orchestrator.operator_enabled);
    assert!(config.notify.ntfy.is_none());
}

/// Replaces `from` in the full config, checking that the case changed the file.
fn with(from: &str, to: &str) -> String {
    let base = full();
    let text = base.replacen(from, to, 1);
    assert_ne!(text, base, "{from:?} must occur in the full config");
    text
}

fn rejected(text: &str) -> String {
    parse_str(text).expect_err("rejected").to_string()
}

#[test]
fn a_wrong_typed_value_is_never_quoted_in_the_error() {
    let cases = [
        (
            with("max_tokens = 1024", r#"max_tokens = "sk-LEAK-type-1""#),
            "invalid type, expected u32",
        ),
        (
            with("observe_all = true", r#"observe_all = "sk-LEAK-type-2""#),
            "invalid type, expected a boolean",
        ),
        (
            with(
                "budget = { bytes = 8192, seconds = 30 }",
                r#"budget = "sk-LEAK-type-3""#,
            ),
            "invalid type, expected struct Budget",
        ),
        (
            with(r#"args = ["mcp"]"#, r#"args = "sk-LEAK-type-4""#),
            "invalid type, expected a sequence",
        ),
        (
            with(
                "max_tokens = 1024",
                r#"max_tokens = "x, expected sk-LEAK-type-5""#,
            ),
            "invalid type, expected u32",
        ),
        (
            with("max_tokens = 1024", "max_tokens = -987654"),
            "invalid value, expected u32",
        ),
        (
            with("max_tokens = 1024", "max_tokens = 1.23456789"),
            "invalid type, expected u32",
        ),
        (
            with("max_tokens = 1024", "max_tokens = 98765432109876543210"),
            "invalid type, expected any value",
        ),
    ];
    for (text, kind) in cases {
        let error = rejected(&text);
        for leak in ["LEAK", "987654", "23456789", "98765432109876543210"] {
            assert!(!error.contains(leak), "{error}");
        }
        assert!(error.starts_with("line "), "{error}");
        assert!(error.ends_with(kind), "{error} should end with {kind:?}");
    }
}

#[test]
fn an_unknown_variant_is_never_quoted_in_the_error() {
    let cases = [
        (
            with(r#"kind = "codex_cli""#, r#"kind = "sk-LEAK-variant-1""#),
            "jev",
        ),
        (
            with(r#"effort = "high""#, r#"effort = "sk-LEAK-variant-2""#),
            "xhigh",
        ),
        (
            with(r#"mode = "recommend""#, r#"mode = "sk-LEAK-variant-3""#),
            "delegate",
        ),
    ];
    for (text, expected_variant) in cases {
        let error = rejected(&text);
        assert!(!error.contains("LEAK"), "{error}");
        assert!(error.starts_with("line "), "{error}");
        assert!(
            error.contains("unknown variant, expected one of"),
            "{error}"
        );
        assert!(error.contains(expected_variant), "{error}");
    }
}

#[test]
fn malformed_toml_around_a_secret_never_quotes_it() {
    let model = r#"model = "claude-opus-5-6""#;
    let cases = [
        with(model, "model = sk-LEAK-syntax-1"),
        with(model, r#"model = "sk-LEAK-syntax-2"#),
        with("observe_all = true", "observe_all = true\nsk-LEAK-syntax-3"),
        with(model, r#"model = "m" sk-LEAK-syntax-4"#),
        with(model, r#"model = "a\qsk-LEAK-syntax-5""#),
        with("[deciders.cli]", "[deciders.sk-LEAK-syntax-6"),
        with(
            model,
            "model = \"sk-LEAK-syntax-7\"\nmodel = \"sk-LEAK-syntax-8\"",
        ),
    ];
    for text in cases {
        let error = rejected(&text);
        assert!(!error.contains("LEAK"), "{error}");
        assert!(error.starts_with("line "), "{error}");
    }
}
