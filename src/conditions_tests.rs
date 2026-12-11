use super::*;

use crate::json::Parser;

fn parse(text: &str) -> Json {
    Parser::new(text).parse().expect("test JSON")
}

fn overlay_doc(text: &str) -> Json {
    parse(text)
}

const PATH: &str = "test-overlay.json";

fn conditions_of(text: &str) -> Option<Conditions> {
    read_conditions(&overlay_doc(text), PATH).expect("valid conditions")
}

// ---- ingest: the typed numeric column and the raw source text ----

#[test]
fn ingest_keeps_the_raw_fps_text_and_adds_the_typed_numeric_column() {
    let info = parse(r#"{"fps": 30.0}"#);
    let fields = ingest_fields(&info);
    assert_eq!(
        fields,
        vec![("fps", "30.0".to_owned()), ("fps_typed", "30".to_owned()),],
        "the raw number text stays and the typed column renders one form"
    );
    let info = parse(r#"{"fps": 30}"#);
    let fields = ingest_fields(&info);
    assert_eq!(
        fields,
        vec![("fps", "30".to_owned()), ("fps_typed", "30".to_owned()),],
        "an integer fps keeps its own raw text and the same typed text"
    );
}

#[test]
fn typed_fps_columns_make_thirty_and_thirty_point_zero_equal() {
    // The typed numeric column is what compares: 30 and 30.0 parse to the
    // same f64, so the two columns the rebuild would write agree.
    let integer = ingest_fields(&parse(r#"{"fps": 30}"#));
    let decimal = ingest_fields(&parse(r#"{"fps": 30.0}"#));
    let typed = |fields: &[(&'static str, String)], name: &str| {
        fields
            .iter()
            .find(|(property, _)| *property == name)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    assert_eq!(typed(&integer, "fps_typed"), typed(&decimal, "fps_typed"));
    assert_eq!(
        typed_number(&typed(&integer, "fps_typed")),
        typed_number(&typed(&decimal, "fps_typed"))
    );
    // A different number is not equal.
    let other = ingest_fields(&parse(r#"{"fps": 25}"#));
    assert_ne!(
        typed_number(&typed(&integer, "fps_typed")),
        typed_number(&typed(&other, "fps_typed"))
    );
}

#[test]
fn ingest_reads_camera_keys_action_and_state_names_and_shapes() {
    let info = parse(
        r#"{
        "fps": 30,
        "features": {
            "action": {
                "dtype": "float32",
                "shape": [6],
                "names": ["shoulder_pan.pos", "gripper.pos"]
            },
            "observation.state": {
                "dtype": "float32",
                "shape": [6],
                "names": ["shoulder_pan.pos", "gripper.pos"]
            },
            "observation.images.front": {"dtype": "video", "shape": [480, 640, 3]},
            "observation.images.depth": {"dtype": "image", "shape": [720, 1280, 1]},
            "timestamp": {"dtype": "float32", "shape": [1], "names": null}
        }
    }"#,
    );
    let fields = ingest_fields(&info);
    let value = |name: &str| {
        fields
            .iter()
            .find(|(property, _)| *property == name)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    assert_eq!(value("fps"), "30");
    assert_eq!(value("fps_typed"), "30");
    assert_eq!(
        value("camera_keys"),
        r#"["observation.images.front","observation.images.depth"]"#,
        "camera keys are the published feature keys of dtype video or image, in order"
    );
    assert_eq!(
        value("action_names"),
        r#"["shoulder_pan.pos","gripper.pos"]"#
    );
    assert_eq!(value("action_shape"), "[6]");
    assert_eq!(
        value("state_names"),
        r#"["shoulder_pan.pos","gripper.pos"]"#
    );
    assert_eq!(value("state_shape"), "[6]");
    // List values are stored as JSON strings.
    assert!(value("camera_keys").starts_with('[') && value("camera_keys").ends_with(']'));
}

#[test]
fn ingest_states_nothing_an_info_json_does_not_assert() {
    let fields = ingest_fields(&parse(r#"{"codebase_version": "v2.1"}"#));
    assert!(
        fields.is_empty(),
        "no fps and no features means no ingested property"
    );
    let fields = ingest_fields(&parse(r#"{"fps": 30, "features": {}}"#));
    assert_eq!(
        fields.len(),
        3,
        "an empty features object asserts no cameras"
    );
    assert!(fields.iter().any(|(name, _)| *name == "camera_keys"));
}

#[test]
fn a_dataset_node_row_carries_the_ingested_conditions_properties() {
    // The rebuild of the committed conditions pins ingests fps both ways
    // onto every Dataset node; a recorded pin proves the columns survive
    // the node shape.
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let raw = std::fs::read_to_string(format!(
        "{manifest_dir}/fixtures/pins-conditions/so101-table-cleanup/info.json"
    ))
    .expect("recorded info.json");
    let fields = ingest_fields(&Parser::new(&raw).parse().expect("recorded info.json"));
    let names: Vec<&str> = fields.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        vec![
            "fps",
            "fps_typed",
            "camera_keys",
            "action_names",
            "action_shape",
            "state_names",
            "state_shape",
        ]
    );
    assert!(fields
        .iter()
        .any(|(name, value)| *name == "camera_keys" && value.contains("observation.images.front")));
}

// ---- reading and validating the conditions object ----

const CONDITIONS_OVERLAY: &str = r#"{
  "format": "priora-local-overlay",
  "format_version": "1",
  "overlay_id": "conditions-example",
  "pin": {
    "asset": "a/dataset",
    "commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "source_url": "https://example.com/a/dataset"
  },
  "conditions": {
    "fps": 30,
    "camera_keys": ["front"],
    "action_names": ["shoulder_pan.pos"],
    "state_names": ["shoulder_pan_position"],
    "aliases": {"front": "observation.images.front"},
    "units": "meters"
  }
}"#;

#[test]
fn a_conditions_object_parses_and_a_missing_one_is_none() {
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions present");
    assert_eq!(conditions.fps.as_deref(), Some("30"));
    assert_eq!(
        conditions.names("camera_keys"),
        Some(&["front".to_owned()][..])
    );
    assert_eq!(
        conditions.names("action_names"),
        Some(&["shoulder_pan.pos".to_owned()][..])
    );
    assert_eq!(
        conditions.names("state_names"),
        Some(&["shoulder_pan_position".to_owned()][..])
    );
    assert_eq!(
        conditions.unasserted,
        vec![("units".to_owned(), "meters".to_owned())]
    );
    let pin_only = read_conditions(&parse(r#"{"format": "priora-local-overlay"}"#), PATH)
        .expect("pin-only overlay reads");
    assert!(pin_only.is_none());
}

#[test]
fn the_unasserted_premises_keep_their_fixed_order() {
    let doc = parse(
        r#"{"conditions": {"frames": 100, "units": "meters", "joint_ranges": "0..1", "camera_extrinsics": "static"}}"#,
    );
    let conditions = read_conditions(&doc, PATH)
        .expect("valid")
        .expect("present");
    let names: Vec<&str> = conditions
        .unasserted
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["units", "camera_extrinsics", "joint_ranges", "frames"],
        "the report order is fixed, not the file order"
    );
}

#[test]
fn wrong_typed_conditions_fields_are_refused() {
    for (raw, needle) in [
        (
            r#"{"conditions": {"fps": "30"}}"#,
            "conditions 'fps' must be a JSON number",
        ),
        (
            r#"{"conditions": {"fps": true}}"#,
            "conditions 'fps' must be a JSON number",
        ),
        (
            r#"{"conditions": {"camera_keys": "front"}}"#,
            "conditions 'camera_keys' must be an array of strings",
        ),
        (
            r#"{"conditions": {"action_names": [1]}}"#,
            "conditions 'action_names' must be an array of strings",
        ),
        (
            r#"{"conditions": {"aliases": ["front"]}}"#,
            "conditions 'aliases' must be an object mapping a local name to a published name string",
        ),
        (
            r#"{"conditions": {"aliases": {"front": 1}}}"#,
            "conditions 'aliases' must be an object mapping a local name to a published name string",
        ),
        (
            r#"{"conditions": {"units": ["m"]}}"#,
            "conditions 'units' must be a string or a number",
        ),
        (
            r#"{"conditions": {"mystery": "x"}}"#,
            "conditions has unexpected field 'mystery'",
        ),
        (
            r#"{"conditions": []}"#,
            "field 'conditions' must be a JSON object",
        ),
    ] {
        let doc = parse(raw);
        let error = read_conditions(&doc, PATH)
            .err()
            .unwrap_or_else(|| panic!("expected refusal for {raw}"));
        assert!(error.contains(needle), "expected {needle:?} in {error}");
        assert!(
            error.starts_with(&format!("error: overlay '{PATH}'")),
            "{error}"
        );
    }
}

#[test]
fn a_non_finite_fps_number_is_refused() {
    let doc = parse(r#"{"conditions": {"fps": 1e999}}"#);
    let error = match read_conditions(&doc, PATH) {
        Err(error) => error,
        Ok(_) => panic!("an infinite fps must be refused"),
    };
    assert!(error.contains("is not a finite number"), "{error}");
}

// ---- the report rows ----

fn dataset_row(fields: &[(&str, Option<&str>)]) -> TableRow {
    fields
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
        .collect()
}

fn row_with(fps_typed: Option<&str>, fps: Option<&str>, camera_keys: Option<&str>) -> TableRow {
    let mut fields = vec![
        ("id", Some("org/recorded-dataset")),
        ("kind", Some("Dataset")),
        (
            "source_url",
            Some("https://example.com/org/recorded-dataset"),
        ),
        (
            "info_json_url",
            Some("https://example.com/org/recorded-dataset/blob/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/meta/info.json"),
        ),
    ];
    if let (Some(fps), Some(typed)) = (fps, fps_typed) {
        fields.push(("fps", Some(fps)));
        fields.push(("fps_typed", Some(typed)));
    } else if let Some(typed) = fps_typed {
        fields.push(("fps_typed", Some(typed)));
    } else if let Some(fps) = fps {
        fields.push(("fps", Some(fps)));
    }
    if let Some(cameras) = camera_keys {
        fields.push(("camera_keys", Some(cameras)));
    }
    dataset_row(&fields)
}

const OVERLAY_ID: &str = "conditions-example";

fn section_for(nodes: &[TableRow], conditions: &Conditions, overlay_id: &str) -> String {
    render_section(nodes, conditions, overlay_id, None)
}

#[test]
fn fps_matches_through_the_typed_column_so_thirty_and_thirty_point_zero_agree() {
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    let written_integer = row_with(Some("30"), Some("30"), None);
    let written_decimal = row_with(Some("30"), Some("30.0"), None);
    let out = section_for(
        std::slice::from_ref(&written_integer),
        &conditions,
        OVERLAY_ID,
    );
    assert!(
        out.contains("    fps: matched\n      local: 30\n      published: 30 (raw: 30)\n"),
        "{out}"
    );
    let out = section_for(&[written_decimal], &conditions, OVERLAY_ID);
    assert!(
        out.contains("    fps: matched\n      local: 30\n      published: 30 (raw: 30.0)\n"),
        "{out}"
    );
    // A different number is a mismatch.
    let conditions = conditions_of(&CONDITIONS_OVERLAY.replace("\"fps\": 30", "\"fps\": 25"))
        .expect("conditions");
    let out = section_for(
        std::slice::from_ref(&written_integer),
        &conditions,
        OVERLAY_ID,
    );
    assert!(
        out.contains("    fps: mismatched\n      local: 25\n      published: 30 (raw: 30)\n"),
        "{out}"
    );
    // The same number written 30.0 locally also matches.
    let conditions = conditions_of(&CONDITIONS_OVERLAY.replace("\"fps\": 30", "\"fps\": 30.0"))
        .expect("conditions");
    let out = section_for(&[written_integer], &conditions, OVERLAY_ID);
    assert!(
        out.contains("    fps: matched\n      local: 30.0\n"),
        "{out}"
    );
}

#[test]
fn a_fps_row_needs_the_typed_numeric_column() {
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    // A dataset with another ingested premise but no recorded fps: the row
    // is unconfirmed with a reason, and carries the recorded info.json URL.
    let no_fps = row_with(None, None, Some(r#"["observation.images.front"]"#));
    let out = section_for(&[no_fps], &conditions, OVERLAY_ID);
    assert!(
        out.contains(
            "    fps: unconfirmed\n      local: 30\n      reason: no recorded info.json asserts fps for org/recorded-dataset\n      asserting_source: https://example.com/org/recorded-dataset/blob/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/meta/info.json\n"
        ),
        "{out}"
    );
    // A raw fps with no typed numeric column never matches: the typed
    // column is what the comparison reads.
    let raw_only = row_with(None, Some("30"), None);
    let out = section_for(&[raw_only], &conditions, OVERLAY_ID);
    assert!(
        out.contains(
            "    fps: unconfirmed\n      local: 30\n      reason: the recorded fps carries no typed numeric column\n"
        ),
        "{out}"
    );
    assert!(!out.contains("    fps: matched"), "{out}");
    assert!(!out.contains("    fps: mismatched"), "{out}");
}

#[test]
fn an_alias_match_is_matched_and_prints_the_alias_line() {
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    let row = row_with(
        Some("30"),
        Some("30"),
        Some(r#"["observation.images.front"]"#),
    );
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(
        out.contains(
            "    camera_keys: matched\n      local: [\"front\"]\n      published: [\"observation.images.front\"]\n      alias: front -> observation.images.front\n"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "      asserting_source: https://example.com/org/recorded-dataset/blob/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/meta/info.json\n      overlay: local:conditions-example\n"
        ),
        "{out}"
    );
}

#[test]
fn an_exact_match_never_prints_an_alias_line() {
    let conditions = conditions_of(&CONDITIONS_OVERLAY.replace(
        "\"aliases\": {\"front\": \"observation.images.front\"}",
        "\"aliases\": {\"front\": \"front\"}",
    ))
    .expect("conditions");
    let row = row_with(Some("30"), Some("30"), Some(r#"["front"]"#));
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(out.contains("    camera_keys: matched\n"), "{out}");
    assert!(!out.contains("      alias:"), "{out}");
}

#[test]
fn a_near_miss_is_a_candidate_under_an_unconfirmed_row_never_a_match() {
    let conditions = conditions_of(&CONDITIONS_OVERLAY.replace(
        "\"aliases\": {\"front\": \"observation.images.front\"}",
        "\"aliases\": {}",
    ))
    .expect("conditions");
    let row = row_with(Some("30"), Some("30"), Some(r#"["Front"]"#));
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(
        out.contains(
            "    camera_keys: unconfirmed\n      local: [\"front\"]\n      published: [\"Front\"]\n      reason: no local name matches exactly or through an alias; near-miss names are candidates, never matches\n      candidate: front ~ Front\n"
        ),
        "{out}"
    );
    assert!(!out.contains("    camera_keys: matched"), "{out}");
    assert!(!out.contains("    camera_keys: mismatched"), "{out}");
}

#[test]
fn an_extra_published_near_miss_keeps_the_row_unconfirmed_with_candidates() {
    // The local name matched, yet the published list carries one more name
    // that only differs in case: not the same set, so never matched, and
    // the near miss is printed as the row's candidate.
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    let row = row_with(
        Some("30"),
        Some("30"),
        Some(r#"["observation.images.front","Front"]"#),
    );
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(out.contains("    camera_keys: unconfirmed\n"), "{out}");
    assert!(out.contains("      candidate: front ~ Front\n"), "{out}");
    assert!(!out.contains("    camera_keys: matched"), "{out}");
    assert!(!out.contains("    camera_keys: mismatched"), "{out}");
}

#[test]
fn normalization_folds_case_and_punctuation_but_not_edits() {
    let conditions = conditions_of(&CONDITIONS_OVERLAY.replace(
        "\"aliases\": {\"front\": \"observation.images.front\"}",
        "\"aliases\": {}",
    ))
    .expect("conditions");
    // Punctuation differences are near misses; a one-letter edit is not.
    let row = row_with(Some("30"), Some("30"), Some(r#"["f.ront"]"#));
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(out.contains("      candidate: front ~ f.ront\n"), "{out}");
    let row = row_with(
        Some("30"),
        Some("30"),
        Some(r#"["frint","observation.images.wrist"]"#),
    );
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(out.contains("    camera_keys: mismatched\n"), "{out}");
    assert!(!out.contains("      candidate:"), "{out}");
}

#[test]
fn a_plainly_different_name_is_a_mismatch_without_candidates() {
    let conditions = conditions_of(&CONDITIONS_OVERLAY.replace(
        "\"aliases\": {\"front\": \"observation.images.front\"}",
        "\"aliases\": {}",
    ))
    .expect("conditions");
    let row = row_with(
        Some("30"),
        Some("30"),
        Some(r#"["observation.images.wrist"]"#),
    );
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(out.contains("    camera_keys: mismatched\n"), "{out}");
    assert!(!out.contains("      candidate:"), "{out}");
}

#[test]
fn an_extra_published_item_is_not_matched() {
    // Every local name matched, yet the published list carries one more
    // plainly different name: the lists are not the same set.
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    let row = row_with(
        Some("30"),
        Some("30"),
        Some(
            r#"["observation.images.front","observation.images.wrist","observation.images.depth"]"#,
        ),
    );
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(out.contains("    camera_keys: mismatched\n"), "{out}");
    assert!(!out.contains("    camera_keys: matched"), "{out}");
    assert!(!out.contains("      candidate:"), "{out}");
}

#[test]
fn a_partial_local_list_is_not_matched() {
    // The one stated name matched exactly through the alias map; the
    // published list still carries a second camera.
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    let row = row_with(
        Some("30"),
        Some("30"),
        Some(r#"["observation.images.front","observation.images.wrist"]"#),
    );
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(out.contains("    camera_keys: mismatched\n"), "{out}");
    assert!(!out.contains("    camera_keys: matched"), "{out}");
    assert!(
        out.contains("      alias: front -> observation.images.front\n"),
        "the one stated name still matched through its alias:\n{out}"
    );
}

#[test]
fn a_duplicate_local_name_standing_for_one_published_name_is_not_matched() {
    // front and front-cam both alias to the same published camera: the
    // second claim finds nothing free, so the lists are not the same set.
    let conditions = conditions_of(&CONDITIONS_OVERLAY
        .replace("\"camera_keys\": [\"front\"]", "\"camera_keys\": [\"front\", \"front-cam\"]")
        .replace(
            "\"aliases\": {\"front\": \"observation.images.front\"}",
            "\"aliases\": {\"front\": \"observation.images.front\", \"front-cam\": \"observation.images.front\"}",
        ))
    .expect("conditions");
    let row = row_with(
        Some("30"),
        Some("30"),
        Some(r#"["observation.images.front"]"#),
    );
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(out.contains("    camera_keys: mismatched\n"), "{out}");
    assert!(!out.contains("    camera_keys: matched"), "{out}");
    assert!(
        out.contains("      alias: front -> observation.images.front\n"),
        "{out}"
    );
}

#[test]
fn an_empty_local_list_is_not_matched_unless_the_published_list_is_empty() {
    let empty_local = {
        let raw = CONDITIONS_OVERLAY.replace("\"camera_keys\": [\"front\"]", "\"camera_keys\": []");
        conditions_of(&raw).expect("conditions")
    };
    let published = row_with(
        Some("30"),
        Some("30"),
        Some(r#"["observation.images.front"]"#),
    );
    let out = section_for(std::slice::from_ref(&published), &empty_local, OVERLAY_ID);
    assert!(
        out.contains("    camera_keys: mismatched\n      local: []\n"),
        "an empty local list is not a match for a published list:\n{out}"
    );
    assert!(!out.contains("    camera_keys: matched"), "{out}");
    let empty_published = row_with(Some("30"), Some("30"), Some("[]"));
    let out = section_for(
        std::slice::from_ref(&empty_published),
        &empty_local,
        OVERLAY_ID,
    );
    assert!(
        out.contains("    camera_keys: matched\n      local: []\n      published: []\n"),
        "an empty local list against an empty published list is a match:\n{out}"
    );
}

#[test]
fn a_missing_list_property_is_unconfirmed_with_a_reason() {
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    let row = row_with(Some("30"), Some("30"), None);
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(
        out.contains(
            "    camera_keys: unconfirmed\n      local: [\"front\"]\n      reason: no recorded info.json asserts camera_keys for org/recorded-dataset\n      asserting_source: https://example.com/org/recorded-dataset/blob/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/meta/info.json\n"
        ),
        "{out}"
    );
}

#[test]
fn an_unreadable_stored_list_is_unconfirmed_never_guessed() {
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    let row = row_with(Some("30"), Some("30"), Some("not-json"));
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    assert!(
        out.contains(
            "    camera_keys: unconfirmed\n      local: [\"front\"]\n      published: not-json\n      reason: the recorded camera_keys value is not a readable JSON array of names\n"
        ),
        "{out}"
    );
    assert!(!out.contains("    camera_keys: matched"), "{out}");
    assert!(!out.contains("    camera_keys: mismatched"), "{out}");
}

#[test]
fn an_unasserted_premise_is_always_unconfirmed_with_a_reason() {
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    let row = row_with(Some("30"), Some("30"), None);
    let out = section_for(std::slice::from_ref(&row), &conditions, OVERLAY_ID);
    assert!(
        out.contains(
            "    units: unconfirmed\n      local: meters\n      reason: no recorded info.json asserts units\n      asserting_source: https://example.com/org/recorded-dataset/blob/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/meta/info.json\n      overlay: local:conditions-example\n"
        ),
        "{out}"
    );
    assert!(!out.contains("    units: matched"), "{out}");
    assert!(!out.contains("    units: mismatched"), "{out}");
    // The unasserted premise is reported for every ingested dataset, never
    // matched against any of them.
    let other = {
        let mut row = row_with(Some("30"), Some("30"), None);
        for (name, value) in row.iter_mut() {
            if name == "id" {
                *value = Some("org/another-dataset".to_owned());
            }
        }
        row
    };
    let out = section_for(&[row.clone(), other], &conditions, OVERLAY_ID);
    assert_eq!(out.matches("    units: unconfirmed").count(), 2, "{out}");
}

#[test]
fn rows_cover_every_ingested_dataset_sorted_by_id() {
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    let first = {
        let mut row = row_with(Some("30"), Some("30"), None);
        for (name, value) in row.iter_mut() {
            if name == "id" {
                *value = Some("zzz/last-dataset".to_owned());
            }
        }
        row
    };
    let second = {
        let mut row = row_with(Some("30"), Some("30"), None);
        for (name, value) in row.iter_mut() {
            if name == "id" {
                *value = Some("aaa/first-dataset".to_owned());
            }
        }
        row
    };
    let uningested = dataset_row(&[
        ("id", Some("mmm/no-properties")),
        ("kind", Some("Dataset")),
        ("source_url", Some("https://example.com/mmm/no-properties")),
        (
            "info_json_url",
            Some("https://example.com/mmm/no-properties/blob/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/meta/info.json"),
        ),
    ]);
    let robot = dataset_row(&[
        ("id", Some("a-robot")),
        ("kind", Some("Robot")),
        ("fps", Some("30")),
    ]);
    let out = section_for(&[first, second, uningested, robot], &conditions, OVERLAY_ID);
    let first_at = out.find("  aaa/first-dataset\n").expect("first dataset");
    let last_at = out.find("  zzz/last-dataset\n").expect("last dataset");
    assert!(first_at < last_at, "datasets sort by id:\n{out}");
    assert!(!out.contains("mmm/no-properties"), "{out}");
    assert!(!out.contains("a-robot"), "{out}");
    // The section heading carries the overlay id.
    assert!(
        out.starts_with(
            "Local scene conditions versus recorded datasets (overlay local:conditions-example):\n"
        ),
        "{out}"
    );
}

#[test]
fn no_ingested_dataset_prints_one_explicit_line() {
    let conditions = conditions_of(CONDITIONS_OVERLAY).expect("conditions");
    let out = section_for(&[], &conditions, OVERLAY_ID);
    assert_eq!(
        out,
        "Local scene conditions versus recorded datasets (overlay local:conditions-example):\n  no dataset in this bundle carries ingested info.json conditions properties\n"
    );
}

#[test]
fn only_the_stated_premises_print_in_the_fixed_order() {
    let conditions = conditions_of(
        r#"{"conditions": {"units": "meters", "state_names": ["gripper_position"], "camera_keys": ["front"], "fps": 30}}"#,
    )
    .expect("conditions");
    let row = row_with(
        Some("30"),
        Some("30"),
        Some(r#"["observation.images.front"]"#),
    );
    let out = section_for(&[row], &conditions, OVERLAY_ID);
    let fps = out.find("    fps:").expect("fps row");
    let cameras = out.find("    camera_keys:").expect("camera row");
    let state = out.find("    state_names:").expect("state row");
    let units = out.find("    units:").expect("units row");
    assert!(fps < cameras && cameras < state && state < units, "{out}");
    assert!(!out.contains("    action_names:"), "{out}");
}

// ---- the guard: no robot-specific literal in this module ----

#[test]
fn the_conditions_module_names_no_specific_robot_or_dataset() {
    let source = include_str!("conditions.rs");
    for needle in ["SO-101", "so101", "so-101", "SO101", "so100"] {
        let lowered = source.to_lowercase();
        assert!(
            !lowered.contains(&needle.to_lowercase()),
            "conditions.rs must not hard-code the literal {needle:?}"
        );
    }
}

// ---- the recorded conditions bundle: rebuild, package, and committed parity ----

use crate::parquet::{conflicts_table, edges_table, nodes_table, write_table};

// Rebuild the committed conditions pins and write the three Parquet tables
// exactly the way `live` does after a fetch: the same rebuild rules, the
// same table shapes, no clock and no network.
fn write_conditions_bundle_tables(parquet_dir: &std::path::Path) {
    let pins = format!("{}/fixtures/pins-conditions", env!("CARGO_MANIFEST_DIR"));
    let doc =
        crate::rebuild::rebuild_document(&pins).expect("the recorded conditions pins rebuild");
    std::fs::create_dir_all(parquet_dir).expect("bundle tables directory");
    write_table(
        &parquet_dir.join("nodes.parquet").display().to_string(),
        &nodes_table(&doc).expect("nodes table"),
    )
    .expect("write nodes table");
    write_table(
        &parquet_dir.join("edges.parquet").display().to_string(),
        &edges_table(&doc).expect("edges table"),
    )
    .expect("write edges table");
    write_table(
        &parquet_dir.join("conflicts.parquet").display().to_string(),
        &conflicts_table(&doc).expect("conflicts table"),
    )
    .expect("write conflicts table");
}

// Package the rebuilt tables into a bundle directory with the same bundle
// rules the CLI uses, so the committed fixture is what tooling produces.
fn package_conditions_bundle(parquet_dir: &std::path::Path, bundle_dir: &str) {
    crate::bundle::bundle(
        &parquet_dir.display().to_string(),
        bundle_dir,
        "so101-conditions",
    )
    .expect("bundle the recorded conditions tables");
}

#[test]
#[ignore]
fn write_so101_conditions_fixture_bundle_to_disk() {
    let temp =
        std::env::temp_dir().join(format!("priora-conditions-writer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    write_conditions_bundle_tables(&temp);
    let out_dir = format!(
        "{}/fixtures/bundles/so101-conditions",
        env!("CARGO_MANIFEST_DIR")
    );
    let _ = std::fs::remove_dir_all(&out_dir);
    package_conditions_bundle(&temp, &out_dir);
    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn committed_conditions_bundle_matches_regenerated_tables() {
    let temp =
        std::env::temp_dir().join(format!("priora-conditions-parity-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    write_conditions_bundle_tables(&temp);
    let regenerated = temp.join("bundled");
    package_conditions_bundle(&temp, &regenerated.display().to_string());
    let committed = format!(
        "{}/fixtures/bundles/so101-conditions",
        env!("CARGO_MANIFEST_DIR")
    );
    for name in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "manifest.json",
    ] {
        let committed_bytes = std::fs::read(format!("{committed}/{name}"))
            .unwrap_or_else(|error| panic!("read committed {name}: {error}"));
        let regenerated_bytes = std::fs::read(regenerated.join(name))
            .unwrap_or_else(|error| panic!("read regenerated {name}: {error}"));
        assert_eq!(
            committed_bytes, regenerated_bytes,
            "{name} must rebuild byte-identically from the committed pins"
        );
    }
    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn the_recorded_conditions_bundle_rebuild_passes_the_committed_schema() {
    let out =
        std::env::temp_dir().join(format!("priora-conditions-snapshot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    write_conditions_bundle_tables(&out);
    let nodes = crate::parquet::read_table(&out.join("nodes.parquet").display().to_string())
        .expect("nodes table");
    let edges = crate::parquet::read_table(&out.join("edges.parquet").display().to_string())
        .expect("edges table");
    let conflicts =
        crate::parquet::read_table(&out.join("conflicts.parquet").display().to_string())
            .expect("conflicts table");
    assert_eq!(
        crate::bundle::validate_bundle_rows(&nodes, &edges, &conflicts),
        Vec::<String>::new(),
        "the recorded conditions bundle must validate like every committed bundle"
    );
    let _ = std::fs::remove_dir_all(&out);
}

// ---- summary line, dataset scope, and order-independent alias matching ----

#[test]
fn each_dataset_prints_a_compact_summary_of_its_premise_verdicts() {
    let conditions = conditions_of(
        r#"{
          "conditions": {
            "fps": 30,
            "camera_keys": ["front"],
            "action_names": ["shoulder_pan.pos"],
            "aliases": {"front": "observation.images.front"},
            "units": "meters"
          }
        }"#,
    )
    .expect("conditions");
    // fps=matched, camera_keys=matched, action_names=unconfirmed (missing), units=unconfirmed -> 2/0/2
    let zero_mismatch = row_with(
        Some("30"),
        Some("30"),
        Some(r#"["observation.images.front"]"#),
    );
    let out = section_for(&[zero_mismatch], &conditions, OVERLAY_ID);
    assert!(
        out.contains("  org/recorded-dataset\n    summary: matched=2 mismatched=0 unconfirmed=2\n"),
        "{out}"
    );
    // fps=mismatched, camera_keys=mismatched, action_names=unconfirmed, units=unconfirmed -> 0/2/2
    let two_mismatches = row_with(Some("25"), Some("25"), Some(r#"["other"]"#));
    let out = section_for(&[two_mismatches], &conditions, OVERLAY_ID);
    assert!(
        out.contains("  org/recorded-dataset\n    summary: matched=0 mismatched=2 unconfirmed=2\n"),
        "{out}"
    );
}

#[test]
fn scope_marks_unlinked_datasets_and_leaves_linked_datasets_unmarked() {
    let conditions = conditions_of(r#"{"conditions": {"fps": 30}}"#).expect("conditions");
    let linked_row = row_with(Some("30"), Some("30"), None);
    let mut unlinked_row = row_with(Some("30"), Some("30"), None);
    for (name, value) in unlinked_row.iter_mut() {
        if name == "id" {
            *value = Some("org/unlinked-dataset".to_owned());
        }
    }
    let linked = BTreeSet::from(["org/recorded-dataset".to_owned()]);
    let out = render_section(
        &[linked_row, unlinked_row],
        &conditions,
        OVERLAY_ID,
        Some(DatasetScope {
            robot_id: "TEST-BOT",
            linked_dataset_ids: &linked,
        }),
    );
    assert!(
        out.contains(
            "  scope: checks every dataset in this bundle with recorded info.json conditions properties (not only assets linked to TEST-BOT)\n"
        ),
        "{out}"
    );
    assert!(
        out.contains("  org/recorded-dataset\n    summary: matched=1 mismatched=0 unconfirmed=0\n"),
        "linked dataset must not carry an unlinked marker:\n{out}"
    );
    assert!(
        out.contains(
            "  org/unlinked-dataset\n    scope: not linked to TEST-BOT in this bundle\n    summary: matched=1 mismatched=0 unconfirmed=0\n"
        ),
        "unlinked dataset must carry an unlinked marker:\n{out}"
    );
}

#[test]
fn list_matching_with_aliases_is_order_independent() {
    // Case 1: one local name matches exactly while another aliases to the
    // same published name, and the exact name also has a fallback alias.
    // [X, A] and [A, X] must both match and emit identical alias notes.
    let make_conditions = |keys: &str| {
        conditions_of(&format!(
            r#"{{
              "conditions": {{
                "camera_keys": {keys},
                "aliases": {{"X": "A", "A": "B"}}
              }}
            }}"#
        ))
        .expect("conditions")
    };
    let row = row_with(None, None, Some(r#"["A","B"]"#));
    let out_xa = section_for(
        std::slice::from_ref(&row),
        &make_conditions(r#"["X", "A"]"#),
        OVERLAY_ID,
    );
    let out_ax = section_for(
        std::slice::from_ref(&row),
        &make_conditions(r#"["A", "X"]"#),
        OVERLAY_ID,
    );
    assert!(out_xa.contains("    camera_keys: matched\n"), "{out_xa}");
    assert!(out_ax.contains("    camera_keys: matched\n"), "{out_ax}");
    assert!(
        out_xa.contains("      alias: A -> B\n      alias: X -> A\n"),
        "{out_xa}"
    );
    assert!(
        out_ax.contains("      alias: A -> B\n      alias: X -> A\n"),
        "{out_ax}"
    );

    // Case 2: both names can match exactly; aliases exist in both directions
    // but exact matches must win regardless of local list order.
    let make_exact = |keys: &str| {
        conditions_of(&format!(
            r#"{{
              "conditions": {{
                "camera_keys": {keys},
                "aliases": {{"A": "B", "B": "A"}}
              }}
            }}"#
        ))
        .expect("conditions")
    };
    let out_ab = section_for(
        std::slice::from_ref(&row),
        &make_exact(r#"["A", "B"]"#),
        OVERLAY_ID,
    );
    let out_ba = section_for(&[row], &make_exact(r#"["B", "A"]"#), OVERLAY_ID);
    assert!(out_ab.contains("    camera_keys: matched\n"), "{out_ab}");
    assert!(out_ba.contains("    camera_keys: matched\n"), "{out_ba}");
    assert!(!out_ab.contains("      alias:"), "{out_ab}");
    assert!(!out_ba.contains("      alias:"), "{out_ba}");
}
