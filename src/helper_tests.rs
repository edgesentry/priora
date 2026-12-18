//! Unit tests for the pure helpers that no test named before issue #33:
//! `utf8_width`, `json_string`, `write_json` (both directly and through
//! `serialize_snapshot`), `render_value`, `cypher_ident`, `first_label`,
//! `datatype_violation`, `looks_like_datetime`, and `read_schema`. Each
//! helper gets at least one valid case and one boundary or invalid case.

use std::fs;

use relate::{Database, Value};

use crate::json::{json_string, serialize_snapshot, utf8_width, write_json, Json, Parser};
use crate::live::{civil_from_days, hex_sha, iso_from_unix_secs};
use crate::render::render_value;
use crate::schema::{datatype_violation, looks_like_datetime, read_schema};
use crate::traverse::{cypher_ident, first_label};

fn str_value(value: &str) -> Json {
    Json::Str(value.to_owned())
}

fn num_value(value: &str) -> Json {
    Json::Num(value.to_owned())
}

fn parse_json(text: &str) -> Json {
    Parser::new(text)
        .parse()
        .unwrap_or_else(|error| panic!("'{text}' should parse as JSON: {error}"))
}

// ---- utf8_width ----

#[test]
fn utf8_width_classifies_ascii_and_multibyte_leading_bytes() {
    assert_eq!(utf8_width(b'a'), Some(1));
    assert_eq!(utf8_width(0x7f), Some(1), "the last ASCII byte");
    // The table classifies any byte in each arm, so 0xc0 counts as a two-byte
    // lead even though strict UTF-8 rejects it: the width is a lead-byte
    // lookup, not a validity check.
    assert_eq!(utf8_width(0xc0), Some(2), "the first two-byte lead byte");
    assert_eq!(utf8_width(0xc2), Some(2));
    assert_eq!(utf8_width(0xdf), Some(2), "the last two-byte lead byte");
    assert_eq!(utf8_width(0xe0), Some(3), "the first three-byte lead byte");
    assert_eq!(utf8_width(0xef), Some(3), "the last three-byte lead byte");
    assert_eq!(utf8_width(0xf0), Some(4), "the first four-byte lead byte");
    assert_eq!(utf8_width(0xf7), Some(4), "the last four-byte lead byte");
}

#[test]
fn utf8_width_rejects_continuation_and_other_non_lead_bytes() {
    assert_eq!(utf8_width(0x80), None, "the first continuation byte");
    assert_eq!(utf8_width(0xbf), None, "the last continuation byte");
    assert_eq!(
        utf8_width(0xf8),
        None,
        "the first byte above the four-byte arm"
    );
    assert_eq!(utf8_width(0xff), None);
}

// ---- json_string ----

#[test]
fn json_string_quotes_text_and_passes_non_ascii_through_unchanged() {
    assert_eq!(json_string(""), "\"\"");
    assert_eq!(
        json_string("SO-101 follower arm"),
        "\"SO-101 follower arm\""
    );
    // Non-ASCII characters stay as UTF-8; they are never \\u-escaped.
    assert_eq!(json_string("héllo — 世界"), "\"héllo — 世界\"");
}

#[test]
fn json_string_escapes_quotes_backslashes_and_control_characters() {
    let cases: &[(&str, &str)] = &[
        ("a\"b", "\"a\\\"b\""),
        ("a\\b", "\"a\\\\b\""),
        ("line\nbreak", "\"line\\nbreak\""),
        ("carriage\rreturn", "\"carriage\\rreturn\""),
        ("tab\tstop", "\"tab\\tstop\""),
        ("back\u{0008}space", "\"back\\bspace\""),
        ("form\u{000C}feed", "\"form\\ffeed\""),
        ("ctl\u{0001}x", "\"ctl\\u0001x\""),
    ];
    for (input, expected) in cases {
        assert_eq!(json_string(input), *expected, "json_string({input:?})");
    }
}

#[test]
fn json_string_output_parses_back_to_the_same_text() {
    // Non-ASCII, escaped characters, and a control byte in one text: the
    // crate's own parser reads the encoding back to the original string
    // (which also runs utf8_width over the multibyte characters), and
    // serde_json agrees the encoding is standard JSON.
    let text = "SO-101 “follower” — 世界\t\"\\\n\u{0001}";
    let encoded = json_string(text);
    let Json::Str(decoded) = parse_json(&encoded) else {
        panic!("json_string output should encode a JSON string: {encoded}");
    };
    assert_eq!(decoded, text);
    let standard = serde_json::Value::String(text.to_owned()).to_string();
    assert_eq!(encoded, standard);
}

// ---- write_json / serialize_snapshot ----

#[test]
fn write_json_prints_scalars_and_keeps_number_source_text() {
    let mut out = String::new();
    write_json(&Json::Null, 0, &mut out);
    assert_eq!(out, "null");

    let mut out = String::new();
    write_json(&Json::Bool(true), 0, &mut out);
    assert_eq!(out, "true");

    let mut out = String::new();
    write_json(&Json::Bool(false), 0, &mut out);
    assert_eq!(out, "false");

    // Numbers print exactly as the fixture wrote them, never reformatted.
    let mut out = String::new();
    write_json(&Json::Num("1.50".to_owned()), 0, &mut out);
    assert_eq!(out, "1.50");

    let mut out = String::new();
    write_json(&Json::Num("4e2".to_owned()), 0, &mut out);
    assert_eq!(out, "4e2");
}

#[test]
fn write_json_prints_empty_arrays_and_objects_inline() {
    let mut out = String::new();
    write_json(&Json::Arr(Vec::new()), 0, &mut out);
    assert_eq!(out, "[]");

    let mut out = String::new();
    write_json(&Json::Obj(Vec::new()), 0, &mut out);
    assert_eq!(out, "{}");
}

#[test]
fn write_json_indents_two_spaces_and_closes_brackets_at_the_parent_indent() {
    let doc = Json::Obj(vec![
        (
            "a".to_owned(),
            Json::Arr(vec![Json::Num("1".to_owned()), Json::Num("2".to_owned())]),
        ),
        ("b".to_owned(), Json::Obj(Vec::new())),
    ]);
    let mut out = String::new();
    write_json(&doc, 0, &mut out);
    assert_eq!(
        out,
        r#"{
  "a": [
    1,
    2
  ],
  "b": {}
}"#
    );

    // A nested call with a non-zero indent closes at that indent, so the
    // recursive lines line the brackets up under their parent.
    let mut out = String::new();
    write_json(&Json::Arr(vec![Json::Num("7".to_owned())]), 4, &mut out);
    assert_eq!(out, "[\n      7\n    ]");
}

#[test]
fn serialize_snapshot_keeps_key_order_and_ends_with_one_newline() {
    // The committed shape: two-space indent, ": " after each key, and a
    // single newline at end of file.
    let doc = parse_json(r#"{"a":[1,2],"b":{}}"#);
    assert_eq!(
        serialize_snapshot(&doc),
        r#"{
  "a": [
    1,
    2
  ],
  "b": {}
}
"#
    );

    // Objects keep their input key order, not a sorted one.
    let doc = parse_json(r#"{"z": 1, "a": 2}"#);
    assert_eq!(
        serialize_snapshot(&doc),
        r#"{
  "z": 1,
  "a": 2
}
"#
    );

    // Keys and string values go through json_string's escaping rules.
    let doc = parse_json(r#"{"k\"ey": "v\nlue"}"#);
    assert_eq!(
        serialize_snapshot(&doc),
        r#"{
  "k\"ey": "v\nlue"
}
"#
    );
}

// ---- render_value ----

#[test]
fn render_value_prints_scalars_as_plain_text() {
    assert_eq!(render_value(&Json::Null), "null");
    assert_eq!(render_value(&Json::Bool(true)), "true");
    assert_eq!(render_value(&Json::Bool(false)), "false");
    assert_eq!(render_value(&str_value("SO-101")), "SO-101");
    // A number keeps its source text, so "1.50" is not flattened to "1.5".
    assert_eq!(render_value(&num_value("1.50")), "1.50");
}

#[test]
fn render_value_prints_arrays_and_objects_in_fixture_key_order() {
    assert_eq!(render_value(&Json::Arr(Vec::new())), "[]");
    assert_eq!(render_value(&Json::Obj(Vec::new())), "{}");
    let value = Json::Arr(vec![
        str_value("a"),
        Json::Arr(vec![num_value("1"), num_value("2")]),
        Json::Obj(vec![
            ("k".to_owned(), Json::Bool(true)),
            ("j".to_owned(), Json::Null),
        ]),
    ]);
    assert_eq!(render_value(&value), "[a, [1, 2], {k: true, j: null}]");
}

// ---- cypher_ident / first_label ----

#[test]
fn cypher_ident_quotes_identifiers_and_doubles_internal_backticks() {
    assert_eq!(cypher_ident("Robot"), "`Robot`");
    assert_eq!(cypher_ident(""), "``");
    assert_eq!(cypher_ident("a`b"), "`a``b`");
    // A name of two backticks becomes six characters: the wrapping pair
    // plus each inner backtick doubled.
    assert_eq!(cypher_ident("``"), "``````");
}

#[test]
fn the_engine_accepts_a_backtick_doubled_label() {
    // The doubling is not just cosmetic: the label has to survive the
    // engine's own Cypher parser and come back out of labels() intact.
    let db = Database::open(":memory:").expect("the in-memory engine should open");
    let mut conn = db.connect().expect("a connection should open");
    let query = format!(
        "CREATE (n:{}) RETURN labels(n) AS labels",
        cypher_ident("we`ird")
    );
    let result = conn
        .query(&query)
        .expect("a backtick-doubled label must be a legal Cypher identifier");
    let labels = result
        .rows
        .first()
        .and_then(|row| row.first())
        .expect("the CREATE should return one row with the labels");
    assert_eq!(first_label(labels), Some("we`ird"));
}

#[test]
fn first_label_reads_the_first_string_of_a_labels_list() {
    let labels =
        Value::List(vec![Value::String("Robot".into()), Value::String("Extra".into())].into());
    assert_eq!(first_label(&labels), Some("Robot"));
}

#[test]
fn first_label_answers_none_for_empty_non_string_or_non_list_values() {
    assert_eq!(first_label(&Value::List(Vec::new().into())), None);
    assert_eq!(
        first_label(&Value::List(vec![Value::Bool(true)].into())),
        None
    );
    assert_eq!(first_label(&Value::List(vec![Value::Int(3)].into())), None);
    assert_eq!(first_label(&Value::String("Robot".into())), None);
    assert_eq!(first_label(&Value::Null), None);
}

// ---- datatype_violation / looks_like_datetime ----

#[test]
fn datatype_violation_checks_string_date_iri_and_datetime_rules() {
    // string and date take any JSON string and nothing else.
    assert_eq!(datatype_violation(&str_value("Apache-2.0"), "string"), None);
    assert_eq!(datatype_violation(&str_value("2026-12-01"), "date"), None);
    assert_eq!(
        datatype_violation(&num_value("1"), "string"),
        Some("must be a string")
    );
    assert_eq!(
        datatype_violation(&Json::Null, "date"),
        Some("must be a string")
    );

    // iri needs an http:// or https:// string.
    assert_eq!(
        datatype_violation(&str_value("https://example.com/a"), "iri"),
        None
    );
    assert_eq!(
        datatype_violation(&str_value("http://example.com/a"), "iri"),
        None
    );
    let iri_error = Some("must be an iri string starting with http:// or https://");
    assert_eq!(
        datatype_violation(&str_value("ftp://example.com/a"), "iri"),
        iri_error
    );
    assert_eq!(
        datatype_violation(&str_value("https-colon-slash"), "iri"),
        iri_error
    );
    assert_eq!(datatype_violation(&num_value("1"), "iri"), iri_error);

    // datetime leans on looks_like_datetime; a bare date is not one.
    assert_eq!(
        datatype_violation(&str_value("2026-12-01T10:38:30Z"), "datetime"),
        None
    );
    let datetime_error = Some("must be a datetime string like YYYY-MM-DDTHH:MM:SSZ");
    assert_eq!(
        datatype_violation(&str_value("2026-12-01"), "datetime"),
        datetime_error
    );
    assert_eq!(
        datatype_violation(&num_value("2026"), "datetime"),
        datetime_error
    );
}

#[test]
fn datatype_violation_separates_integers_floats_and_exponents() {
    let integer_error = Some("must be an integer");
    // Plain integers, negative included, are integers.
    assert_eq!(datatype_violation(&num_value("42"), "integer"), None);
    assert_eq!(datatype_violation(&num_value("-7"), "integer"), None);
    // A decimal point or an exponent disqualifies the integer datatype.
    assert_eq!(
        datatype_violation(&num_value("4.2"), "integer"),
        integer_error
    );
    assert_eq!(
        datatype_violation(&num_value("4e2"), "integer"),
        integer_error
    );
    assert_eq!(
        datatype_violation(&num_value("4E2"), "integer"),
        integer_error
    );
    // A JSON string never satisfies a numeric datatype.
    assert_eq!(
        datatype_violation(&str_value("42"), "integer"),
        integer_error
    );

    // float takes every JSON number, in every notation, and nothing else.
    assert_eq!(datatype_violation(&num_value("4.2"), "float"), None);
    assert_eq!(datatype_violation(&num_value("42"), "float"), None);
    assert_eq!(datatype_violation(&num_value("4e2"), "float"), None);
    assert_eq!(
        datatype_violation(&str_value("4.2"), "float"),
        Some("must be a number")
    );
}

#[test]
fn datatype_violation_checks_booleans_and_lets_unmodeled_datatypes_pass() {
    assert_eq!(datatype_violation(&Json::Bool(true), "boolean"), None);
    assert_eq!(datatype_violation(&Json::Bool(false), "boolean"), None);
    assert_eq!(
        datatype_violation(&num_value("1"), "boolean"),
        Some("must be a boolean")
    );
    // A datatype the checker does not model never fails, whatever the value.
    assert_eq!(datatype_violation(&num_value("1"), "duration"), None);
    assert_eq!(datatype_violation(&Json::Null, "duration"), None);
}

#[test]
fn looks_like_datetime_accepts_z_and_numeric_offsets() {
    assert!(looks_like_datetime("2026-12-01T10:38:30Z"));
    assert!(looks_like_datetime("2026-12-01T10:38:30+09:00"));
    assert!(looks_like_datetime("2026-12-01T10:38:30+0900"));
    assert!(looks_like_datetime("2026-12-01T10:38:30+09"));
    assert!(looks_like_datetime("2026-12-01T10:38:30-05:00"));
    assert!(looks_like_datetime("2026-12-01T10:38:30-0500"));
    assert!(looks_like_datetime("2026-12-01T10:38:30-05"));
}

#[test]
fn looks_like_datetime_rejects_offsetless_truncated_and_malformed_text() {
    // No offset at all, or text shorter than the 19-byte timestamp shape.
    assert!(!looks_like_datetime("2026-12-01T10:38:30"));
    assert!(!looks_like_datetime("2026-12-01T10:38:3Z"));
    assert!(!looks_like_datetime(""));
    // Wrong separators anywhere in the timestamp shape.
    assert!(!looks_like_datetime("2026/12/01T10:38:30Z"));
    assert!(!looks_like_datetime("2026-12-01 10:38:30Z"));
    assert!(!looks_like_datetime("2026-12-01T10:38.30Z"));
    // Offsets that are not Z or the 2/4/5 well-formed offset bytes.
    assert!(!looks_like_datetime("2026-12-01T10:38:30z"));
    assert!(!looks_like_datetime("2026-12-01T10:38:30Zx"));
    assert!(!looks_like_datetime("2026-12-01T10:38:30+9:00"));
    assert!(!looks_like_datetime("2026-12-01T10:38:30+09:0"));
    assert!(!looks_like_datetime("2026-12-01T10:38:30+09:000"));
}

// ---- read_schema ----

#[test]
fn read_schema_reads_the_committed_schema() {
    let raw = fs::read_to_string(format!("{}/schema.json", env!("CARGO_MANIFEST_DIR")))
        .expect("the committed schema should be readable");
    let schema = read_schema(&parse_json(&raw)).expect("the committed schema should read");

    let robot = schema.class("Robot").expect("Robot is a committed label");
    assert_eq!(robot.datatype("label"), Some("string"));
    assert_eq!(robot.datatype("source_url"), Some("iri"));
    assert_eq!(robot.datatype("retrieved_at"), Some("datetime"));

    let dataset = schema
        .class("Dataset")
        .expect("Dataset is a committed label");
    assert_eq!(dataset.datatype("info_json_url"), Some("iri"));

    // Unknown names answer None instead of failing.
    assert!(schema.class("NotALabel").is_none());
    assert_eq!(robot.datatype("not_a_property"), None);
    assert!(schema.relationship("contains").is_none());

    // The committed relationships carry both endpoint classes.
    assert_eq!(
        schema.relationship("uses").expect("uses is committed"),
        (Some("Dataset"), Some("Robot"))
    );
    assert_eq!(
        schema
            .relationship("derived_from")
            .expect("derived_from is committed"),
        (Some("Model"), Some("Dataset"))
    );
    assert_eq!(
        schema
            .relationship("describes")
            .expect("describes is committed"),
        (Some("SimulationAsset"), Some("Robot"))
    );
}

#[test]
fn read_schema_reports_a_schema_missing_its_sections() {
    let doc = parse_json(r#"{"relationship_types": {}}"#);
    let error = read_schema(&doc)
        .err()
        .unwrap_or_else(|| panic!("a schema without labels must fail"));
    assert!(error.contains("missing a 'labels' object"), "{error}");

    let doc = parse_json(r#"{"labels": {}}"#);
    let error = read_schema(&doc)
        .err()
        .unwrap_or_else(|| panic!("a schema without relationship_types must fail"));
    assert!(
        error.contains("missing a 'relationship_types' object"),
        "{error}"
    );
}

// ---- iso_from_unix_secs / civil_from_days / hex_sha ----

#[test]
fn iso_from_unix_secs_formats_known_utc_times() {
    assert_eq!(iso_from_unix_secs(0), "1970-01-01T00:00:00Z");
    assert_eq!(iso_from_unix_secs(86_399), "1970-01-01T23:59:59Z");
    assert_eq!(iso_from_unix_secs(1_764_547_200), "2025-12-01T00:00:00Z");
    assert_eq!(iso_from_unix_secs(1_767_139_200), "2025-12-31T00:00:00Z");
    // A century boundary exercises the leap-year arithmetic.
    assert_eq!(iso_from_unix_secs(4_102_444_800), "2100-01-01T00:00:00Z");
    // Seconds before the epoch stay UTC too.
    assert_eq!(iso_from_unix_secs(-1), "1969-12-31T23:59:59Z");
}

#[test]
fn civil_from_days_agrees_with_the_epoch_start() {
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(civil_from_days(-1), (1969, 12, 31));
    // 1972-02-29 was the first leap day after the epoch (day 789).
    assert_eq!(civil_from_days(789), (1972, 2, 29));
}

#[test]
fn hex_sha_accepts_a_40_hex_sha_and_rejects_anything_else() {
    assert_eq!(
        hex_sha(
            "141aea7bcac2744d92998e30268c413202a56f96",
            "https://example.org/api"
        )
        .expect("40 hex digits are a sha"),
        "141aea7bcac2744d92998e30268c413202a56f96"
    );
    for bad in [
        "",
        "141a",
        "141aea7bcac2744d92998e30268c413202a56f9g",
        "141aea7bcac2744d92998e30268c413202a56f967",
    ] {
        let error =
            hex_sha(bad, "https://example.org/api").expect_err("only 40 hex digits are a sha");
        assert!(
            error.contains("not a 40-hex commit sha"),
            "a malformed sha must be named: {error}"
        );
    }
}

#[test]
fn read_schema_skips_non_string_datatypes_and_reads_unconstrained_relationships() {
    let doc = parse_json(
        r#"{"labels": {"X": {"properties": {"a": 1}}, "Y": {}}, "relationship_types": {"r": {}}}"#,
    );
    let schema = read_schema(&doc).expect("a schema with no usable facts should still read");

    // A non-string datatype is skipped, and a label without a properties
    // object reads as a class with no properties.
    let x = schema.class("X").expect("X is a label");
    assert_eq!(x.datatype("a"), None);
    let y = schema.class("Y").expect("Y is a label");
    assert_eq!(y.datatype("a"), None);

    // A relationship without endpoint classes is unconstrained, not missing.
    assert_eq!(schema.relationship("r"), Some((None, None)));
}

#[test]
#[ignore = "maintainer one-shot: remap numeric dataset ids to repository ids in fixtures"]
fn maintainer_remap_numeric_dataset_ids_in_fixture_parquets() {
    use std::collections::BTreeMap;

    use crate::parquet_tasks::remap_table_string_values;

    let mut map = BTreeMap::new();
    map.insert("1".into(), "lerobot/svla_so101_pickplace".into());
    map.insert("2".into(), "arash2060/so101-generalist-pretrain-v1".into());
    map.insert("3".into(), "youliangtan/so101-table-cleanup".into());
    for rel in [
        "fixtures/live/nodes.parquet",
        "fixtures/live/edges.parquet",
        "fixtures/live-search/nodes.parquet",
        "fixtures/live-search/edges.parquet",
        "fixtures/bundles/so101-search/nodes.parquet",
        "fixtures/bundles/so101-search/edges.parquet",
        "fixtures/bundles/so101-pinned/nodes.parquet",
        "fixtures/bundles/so101-pinned/edges.parquet",
        "fixtures/bundles/so101-search-e1/nodes.parquet",
        "fixtures/bundles/so101-search-e1/edges.parquet",
        "fixtures/bundles/so101-search-hardware-preflight/nodes.parquet",
        "fixtures/bundles/so101-search-hardware-preflight/edges.parquet",
    ] {
        let path = format!("{}/{}", env!("CARGO_MANIFEST_DIR"), rel);
        if std::path::Path::new(&path).exists() {
            remap_table_string_values(&path, &map).expect("remap parquet");
        }
    }
}
