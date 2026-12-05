//! Issue #105: dataset ids, dispute rows, unlinked SO-101, query help and binding.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::Field;
use serde_json::Value;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

const SVLA: &str = "lerobot/svla_so101_pickplace";
const TABLE: &str = "youliangtan/so101-table-cleanup";

fn priora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .expect("run priora")
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(needle),
        "stderr must mention {needle:?}"
    );
}

struct TempIntent(PathBuf);

impl TempIntent {
    fn write(name: &str, body: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-issue-105-{}-{}-{name}.json",
            std::process::id(),
            name
        ));
        fs::write(&path, body).expect("temp intent");
        Self(path)
    }
}

impl Drop for TempIntent {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn fixture_dir(name: &str) -> String {
    Path::new(MANIFEST)
        .join("fixtures")
        .join(name)
        .display()
        .to_string()
}

#[test]
fn every_committed_dataset_id_uses_the_repository_name_scheme() {
    for rel in [
        "fixtures/live/nodes.parquet",
        "fixtures/live-search/nodes.parquet",
    ] {
        let path = Path::new(MANIFEST).join(rel);
        let file = fs::File::open(&path).expect("nodes parquet");
        let reader = SerializedFileReader::new(file).expect("parquet reader");
        for row in RowIter::from_file_into(Box::new(reader)).map(|row| row.expect("row")) {
            let mut kind = None;
            let mut id = None;
            for (name, field) in row.get_column_iter() {
                let value = match field {
                    Field::Str(text) => Some(text.as_str()),
                    Field::Null => None,
                    other => panic!("unexpected cell {other:?}"),
                };
                match name.as_str() {
                    "kind" => kind = value.map(str::to_owned),
                    "id" => id = value.map(str::to_owned),
                    _ => {}
                }
            }
            if kind.as_deref() != Some("Dataset") {
                continue;
            }
            let id = id.expect("dataset id");
            assert!(
                !id.chars().all(|c| c.is_ascii_digit()),
                "dataset id must not be a numeric index: {id} in {rel}"
            );
            assert!(
                id.contains('/'),
                "dataset id must be owner/name repository id: {id} in {rel}"
            );
        }
    }
}

#[test]
fn live_search_records_menagerie_commit_roles_as_source_asserted_properties() {
    let body = r#"{
  "start": { "class": "SimulationAsset", "alias": "asset" },
  "filter": [
    { "alias": "asset", "property": "id", "op": "eq", "value": "robotstudio_so101" }
  ],
  "return": [
    { "alias": "asset", "property": "overview_commit", "as_name": "overview_commit" },
    { "alias": "asset", "property": "overview_commit_asserting_source", "as_name": "overview_source" },
    { "alias": "asset", "property": "upstream_commit", "as_name": "upstream_commit" },
    { "alias": "asset", "property": "upstream_commit_asserting_source", "as_name": "upstream_source" }
  ]
}"#;
    let intent = TempIntent::write("menagerie-commit-properties", body);
    let output = priora(&[
        "query",
        fixture_dir("live-search").as_str(),
        intent.0.to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Vec<Value> =
        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim()).expect("json rows");
    assert_eq!(rows.len(), 1, "one SimulationAsset row: {rows:?}");
    let row = &rows[0];
    let readme_url = "https://github.com/google-deepmind/mujoco_menagerie/blob/3abca2e302625cec9429c49806121ea2855cef81/robotstudio_so101/README.md";
    assert_eq!(
        row["overview_commit"].as_str(),
        Some("608122e9ac330a753735f2e18aee73338e9ac407")
    );
    assert_eq!(row["overview_source"].as_str(), Some(readme_url));
    assert_eq!(
        row["upstream_commit"].as_str(),
        Some("aec17bbc256d1a7342d53aaa4950595d4c30b40d")
    );
    assert_eq!(row["upstream_source"].as_str(), Some(readme_url));
}

#[test]
fn ask_search_lists_named_so101_datasets_not_linked_by_uses() {
    let ask_search = priora(&["ask-search", fixture_dir("live-search").as_str()]);
    let out = String::from_utf8_lossy(&ask_search.stdout);
    let section = out
        .split_once("Unlinked but named SO-101:\n")
        .map(|(_, tail)| {
            tail.split_once("Unresolved conflicts:")
                .map(|(u, _)| u)
                .unwrap_or(tail)
        })
        .expect("unlinked section");
    for id in [
        "armnet/armnetbench_v01_lerobot_so101",
        "armnet/armnetbench_v01_lerobot_bimanual_so101",
        "kmg0620/so101_bomb_pick_place_v1",
        SVLA,
    ] {
        assert!(
            section.contains(id),
            "unlinked section must list {id}:\n{section}"
        );
    }
}

#[test]
fn query_help_and_schema_help_document_filter_operators_and_case_sensitivity() {
    let query_help_out = priora(&["query", "--help"]);
    let query_help = String::from_utf8_lossy(&query_help_out.stdout);
    for op in ["eq", "neq", "lt", "lte", "gt", "gte", "in", "contains"] {
        assert!(
            query_help.contains(op),
            "query --help must list operator {op}"
        );
    }
    assert!(
        query_help.contains("case-sensitive"),
        "query --help must state string comparison is case-sensitive"
    );
    assert!(
        query_help.contains("substring"),
        "query --help must describe contains"
    );
    assert!(
        !query_help.contains("only bundle ids and URLs"),
        "query --help must not claim rows are only ids and URLs"
    );
    assert!(
        query_help.contains("live-search"),
        "query --help must say live-search output is a valid PARQUET_DIR"
    );
    assert!(
        query_help.contains("order_by") && query_help.contains("as_name"),
        "query --help must document order_by.alias"
    );
    assert!(
        !query_help.contains("not supported yet"),
        "query --help must not claim reverse traverse is unsupported"
    );
    assert!(
        query_help.contains("direction")
            && query_help.contains("out")
            && query_help.contains("in")
            && query_help.contains("both"),
        "query --help must document traverse direction and its allowed values"
    );
    let schema_help_out = priora(&["schema", "--help"]);
    let schema_help = String::from_utf8_lossy(&schema_help_out.stdout);
    assert!(
        schema_help.contains("eq") && schema_help.contains("contains"),
        "schema --help must mention filter operators"
    );
    assert!(
        schema_help.contains("direction")
            && schema_help.contains("out")
            && schema_help.contains("in")
            && schema_help.contains("both"),
        "schema --help must document traverse direction and its allowed values"
    );
}

#[test]
fn query_unknown_operator_like_regression_guard_exits_nonzero() {
    let intent = TempIntent::write(
        "unknown-op",
        r#"{
  "start": {"class": "Dataset", "alias": "d"},
  "filter": [{"alias": "d", "property": "id", "op": "like", "value": "x"}],
  "return": [{"alias": "d", "property": "id", "as_name": "id"}]
}"#,
    );
    let output = priora(&[
        "query",
        fixture_dir("live").as_str(),
        intent.0.to_str().unwrap(),
    ]);
    failure(&output, "like");
}

#[test]
fn query_filter_value_type_mismatch_is_a_compile_error_not_empty_rows() {
    let intent = TempIntent::write(
        "id-number",
        r#"{
  "start": {"class": "Dataset", "alias": "d"},
  "filter": [{"alias": "d", "property": "id", "op": "eq", "value": 123}],
  "return": [{"alias": "d", "property": "id", "as_name": "id"}]
}"#,
    );
    let output = priora(&[
        "query",
        fixture_dir("live").as_str(),
        intent.0.to_str().unwrap(),
    ]);
    failure(&output, "string");
}

#[test]
fn query_filter_datetime_mismatch_is_a_compile_error_not_empty_rows() {
    let intent = TempIntent::write(
        "retrieved-at-number",
        r#"{
  "start": {"class": "Robot", "alias": "robot"},
  "filter": [{"alias": "robot", "property": "retrieved_at", "op": "eq", "value": 1700000000}],
  "return": [{"alias": "robot", "property": "id", "as_name": "id"}]
}"#,
    );
    let output = priora(&[
        "query",
        fixture_dir("live").as_str(),
        intent.0.to_str().unwrap(),
    ]);
    failure(&output, "string");
}

#[test]
fn query_filter_iri_mismatch_is_a_compile_error_not_empty_rows() {
    let intent = TempIntent::write(
        "source-url-number",
        r#"{
  "start": {"class": "Robot", "alias": "robot"},
  "filter": [{"alias": "robot", "property": "source_url", "op": "eq", "value": 12345}],
  "return": [{"alias": "robot", "property": "id", "as_name": "id"}]
}"#,
    );
    let output = priora(&[
        "query",
        fixture_dir("live").as_str(),
        intent.0.to_str().unwrap(),
    ]);
    failure(&output, "string");
}

#[test]
fn query_in_operator_rejects_non_array_operand_at_compile_time() {
    let intent = TempIntent::write(
        "in-scalar",
        r#"{
  "start": {"class": "Robot", "alias": "robot"},
  "filter": [{"alias": "robot", "property": "id", "op": "in", "value": "SO-101"}],
  "return": [{"alias": "robot", "property": "id", "as_name": "id"}]
}"#,
    );
    let output = priora(&[
        "query",
        fixture_dir("live").as_str(),
        intent.0.to_str().unwrap(),
    ]);
    failure(&output, "JSON array");
}

#[test]
fn query_in_operator_accepts_a_json_array_of_strings() {
    let intent = TempIntent::write(
        "in-array",
        r#"{
  "start": {"class": "Robot", "alias": "robot"},
  "filter": [{"alias": "robot", "property": "id", "op": "in", "value": ["SO-101", "SO-100"]}],
  "return": [{"alias": "robot", "property": "id", "as_name": "id"}]
}"#,
    );
    let output = priora(&[
        "query",
        fixture_dir("live").as_str(),
        intent.0.to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn query_supports_reverse_traverse_in_direction_matching_forward_intent() {
    let dir = fixture_dir("live-search");
    let reverse_body = format!(
        r#"{{
  "start": {{"class": "Dataset", "alias": "dataset"}},
  "traverse": [{{
    "relationship": "derived_from",
    "direction": "in",
    "to": {{"class": "Model", "alias": "model"}}
  }}],
  "filter": [{{"alias": "dataset", "property": "id", "op": "eq", "value": "{TABLE}"}}],
  "return": [{{"alias": "model", "property": "id", "as_name": "model"}}]
}}"#
    );
    let forward_body = format!(
        r#"{{
  "start": {{"class": "Model", "alias": "model"}},
  "traverse": [{{
    "relationship": "derived_from",
    "direction": "out",
    "to": {{"class": "Dataset", "alias": "dataset"}}
  }}],
  "filter": [{{"alias": "dataset", "property": "id", "op": "eq", "value": "{TABLE}"}}],
  "return": [{{"alias": "model", "property": "id", "as_name": "model"}}]
}}"#
    );
    let reverse_intent = TempIntent::write("derived-in", &reverse_body);
    let forward_intent = TempIntent::write("derived-out", &forward_body);
    let reverse_out = priora(&["query", dir.as_str(), reverse_intent.0.to_str().unwrap()]);
    assert_eq!(
        reverse_out.status.code(),
        Some(0),
        "reverse traverse (in) must succeed: {}",
        String::from_utf8_lossy(&reverse_out.stderr)
    );
    let forward_out = priora(&["query", dir.as_str(), forward_intent.0.to_str().unwrap()]);
    assert_eq!(
        forward_out.status.code(),
        Some(0),
        "forward traverse (out) must succeed: {}",
        String::from_utf8_lossy(&forward_out.stderr)
    );
    let reverse_rows: Vec<Value> =
        serde_json::from_str(String::from_utf8_lossy(&reverse_out.stdout).trim()).expect("rows");
    let forward_rows: Vec<Value> =
        serde_json::from_str(String::from_utf8_lossy(&forward_out.stdout).trim()).expect("rows");
    let reverse_models: BTreeSet<_> = reverse_rows
        .iter()
        .map(|row| row["model"].as_str().unwrap().to_owned())
        .collect();
    let forward_models: BTreeSet<_> = forward_rows
        .iter()
        .map(|row| row["model"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        !forward_models.is_empty(),
        "fixture must have derived models"
    );
    assert_eq!(
        reverse_models, forward_models,
        "reverse in traverse must return the same models as forward out"
    );
}

#[test]
fn query_explain_prints_compiled_cypher_and_params_without_executing() {
    let intent_path = Path::new(MANIFEST)
        .join("intents/datasets_using_robot.json")
        .display()
        .to_string();
    let output = priora(&[
        "query",
        "--explain",
        fixture_dir("live").as_str(),
        intent_path.as_str(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc: Value =
        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim()).expect("explain json");
    assert!(doc.get("query").and_then(Value::as_str).is_some());
    assert!(doc.get("params").and_then(Value::as_object).is_some());
    assert!(
        String::from_utf8_lossy(&output.stderr).is_empty(),
        "explain must not write stderr"
    );
}
