use std::path::PathBuf;

use super::*;

fn fixture_dir(direction: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/synth_ext/v1")
        .join(direction)
}

/// Every fixture in `direction`, as (file name, contents), sorted by name.
fn fixtures(direction: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = std::fs::read_dir(fixture_dir(direction))
        .expect("fixture dir")
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(&path).unwrap())
        })
        .collect();
    out.sort();
    out
}

fn names(fixtures: &[(String, String)]) -> Vec<&str> {
    fixtures.iter().map(|(name, _)| name.as_str()).collect()
}

#[test]
fn every_host_fixture_round_trips_byte_for_byte() {
    let all = fixtures("host");
    assert_eq!(
        names(&all),
        [
            "answer.result.json",
            "answer.result.rejected.json",
            "decision.closed.json",
            "hello.json",
            "state.json",
            "take_over.json",
        ]
    );
    for (name, text) in all {
        let frame = parse_host_frame(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(to_json_host(&frame), text, "{name}");
    }
}

#[test]
fn every_server_fixture_round_trips_byte_for_byte() {
    let all = fixtures("server");
    assert_eq!(
        names(&all),
        [
            "answer.json",
            "decision.opened.json",
            "observe.refresh.json",
            "take_over.json",
        ]
    );
    for (name, text) in all {
        let frame = parse_server_frame(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(to_json_server(&frame), text, "{name}");
    }
}

#[test]
fn unknown_versions_types_and_non_json_are_errors() {
    for text in [
        r#"{"v":2,"type":"take_over"}"#,
        r#"{"v":0,"type":"take_over"}"#,
        r#"{"v":"1","type":"take_over"}"#,
        r#"{"v":1.5,"type":"take_over"}"#,
        r#"{"type":"take_over"}"#,
    ] {
        assert!(
            matches!(parse_host_frame(text), Err(ParseError::UnsupportedVersion)),
            "{text}"
        );
    }
    for text in [
        r#"{"v":1,"type":"shell"}"#,
        r#"{"v":1}"#,
        r#"{"v":1,"type":7}"#,
        // A frame type of the other direction.
        r#"{"v":1,"type":"observe.refresh"}"#,
    ] {
        assert!(
            matches!(parse_host_frame(text), Err(ParseError::Schema(_))),
            "{text}"
        );
    }
    assert!(matches!(
        parse_server_frame(r#"{"v":1,"type":"hello"}"#),
        Err(ParseError::Schema(_))
    ));
    for text in [
        "",
        "not json",
        "[1]",
        "1",
        "null",
        r#"{"v":1,"type":"take_over""#,
    ] {
        assert!(
            matches!(parse_host_frame(text), Err(ParseError::NotJsonObject)),
            "{text:?}"
        );
        assert!(
            matches!(parse_server_frame(text), Err(ParseError::NotJsonObject)),
            "{text:?}"
        );
    }
}

fn answer_with(extra: &str) -> String {
    let base = fixtures("server")
        .into_iter()
        .find(|(name, _)| name == "answer.json")
        .unwrap()
        .1;
    format!("{},{extra}}}", base.strip_suffix('}').unwrap())
}

#[test]
fn an_answer_with_bytes_keys_or_any_extra_field_is_rejected() {
    assert!(parse_server_frame(&answer_with(r#""option_id_2":"x""#)).is_err());
    for extra in [
        r#""bytes":[50,13]"#,
        r#""keys":["2","Enter"]"#,
        r#""command":"rm -rf /""#,
        r#""text":"2""#,
    ] {
        assert!(
            matches!(
                parse_server_frame(&answer_with(extra)),
                Err(ParseError::Schema(_))
            ),
            "{extra}"
        );
    }
}

#[test]
fn every_frame_type_refuses_extra_and_missing_fields() {
    for (name, text) in fixtures("host") {
        let extra = format!("{},\"extra\":1}}", text.strip_suffix('}').unwrap());
        assert!(parse_host_frame(&extra).is_err(), "{name} with extra field");
    }
    for (name, text) in fixtures("server") {
        let extra = format!("{},\"extra\":1}}", text.strip_suffix('}').unwrap());
        assert!(
            parse_server_frame(&extra).is_err(),
            "{name} with extra field"
        );
    }
    assert!(parse_server_frame(r#"{"v":1,"type":"answer","option_id":"x"}"#).is_err());
    assert!(parse_host_frame(r#"{"v":1,"type":"hello","session_id":"s"}"#).is_err());
}

#[test]
fn a_host_take_over_must_name_the_host_as_its_origin() {
    assert!(parse_host_frame(r#"{"v":1,"type":"take_over","origin":"host"}"#).is_ok());
    for text in [
        r#"{"v":1,"type":"take_over"}"#,
        r#"{"v":1,"type":"take_over","origin":"remote"}"#,
        r#"{"v":1,"type":"take_over","origin":"tray"}"#,
    ] {
        assert!(
            matches!(parse_host_frame(text), Err(ParseError::Schema(_))),
            "{text}"
        );
    }
    assert!(parse_server_frame(r#"{"v":1,"type":"take_over","origin":"host"}"#).is_err());
}

#[test]
fn a_rejected_result_needs_a_reason_and_only_rejected_has_one() {
    assert!(
        parse_host_frame(r#"{"v":1,"type":"answer.result","attempt_id":"a","status":"rejected"}"#)
            .is_err()
    );
    assert!(
        parse_host_frame(
            r#"{"v":1,"type":"answer.result","attempt_id":"a","status":"confirmed","reason":"expired"}"#
        )
        .is_err()
    );
}
