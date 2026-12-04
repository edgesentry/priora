//! Offline tests for `priora schema`, stable `query` JSON, and self-describing help (issue #84).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

fn priora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .expect("run priora")
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "successful run must not write stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn fixture(name: &str) -> String {
    Path::new(MANIFEST)
        .join("fixtures")
        .join(name)
        .display()
        .to_string()
}

fn golden(path: &str) -> String {
    fs::read_to_string(Path::new(MANIFEST).join(path))
        .unwrap_or_else(|error| panic!("read golden '{path}': {error}"))
}

struct TempIntent(PathBuf);

impl TempIntent {
    fn write(name: &str, body: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-agent-intent-{}-{}-{name}.json",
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

#[test]
fn schema_command_prints_committed_ontology_json_golden() {
    let stdout = success(priora(&["schema"]));
    let expected = golden("tests/golden/schema/committed.json");
    assert_eq!(
        stdout, expected,
        "`priora schema` must match the committed golden byte-for-byte"
    );
}

#[test]
fn schema_json_includes_robot_kind_uses_edge_and_id_property() {
    let stdout = success(priora(&["schema"]));
    let doc: Value = serde_json::from_str(stdout.trim()).expect("schema must be one JSON object");
    let labels = doc
        .get("labels")
        .and_then(Value::as_object)
        .expect("schema must have labels");
    let robot = labels
        .get("Robot")
        .and_then(Value::as_object)
        .expect("committed ontology must include Robot");
    assert!(
        robot
            .get("properties")
            .and_then(Value::as_object)
            .and_then(|props| props.get("id"))
            .is_some(),
        "Robot must declare an id property"
    );
    let relationships = doc
        .get("relationship_types")
        .and_then(Value::as_object)
        .expect("schema must have relationship_types");
    let uses = relationships
        .get("uses")
        .and_then(Value::as_object)
        .expect("committed ontology must include uses");
    assert_eq!(
        uses.get("from_class").and_then(Value::as_str),
        Some("Dataset")
    );
    assert_eq!(uses.get("to_class").and_then(Value::as_str), Some("Robot"));
}

#[test]
fn root_help_documents_collect_search_then_schema_then_query() {
    let help = success(priora(&["--help"]));
    let collect = help
        .find("collect-search")
        .expect("help must mention collect-search");
    let schema = help.find("schema").expect("help must mention schema");
    let query = help.find("query").expect("help must mention query");
    assert!(
        collect < schema && schema < query,
        "help must document fetch (collect-search), then schema, then query:\n{help}"
    );
    assert!(
        help.contains("Intent JSON"),
        "help must mention caller-written Intent JSON:\n{help}"
    );
}

#[test]
fn query_help_documents_workflow_and_includes_executable_intent_example() {
    let help = success(priora(&["query", "--help"]));
    assert!(
        help.contains("priora schema"),
        "query --help must point to priora schema:\n{help}"
    );
    assert!(
        help.contains("ids and URLs present in the bundle"),
        "query --help must state rows are limited to bundle ids and URLs:\n{help}"
    );
    let example = priora::cli::query_help_intent_example_from_help(&help)
        .expect("query --help must end with an Intent JSON example");
    assert_eq!(
        example,
        priora::cli::QUERY_HELP_INTENT_EXAMPLE,
        "help example must match the committed include_str! source"
    );
}

#[test]
fn query_help_intent_example_runs_on_live_fixture() {
    let dir = fixture("live");
    let help = success(priora(&["query", "--help"]));
    let example = priora::cli::query_help_intent_example_from_help(&help)
        .expect("query --help must include an Intent JSON example");
    let intent = TempIntent::write("from-query-help", example);
    let stdout = success(priora(&["query", dir.as_str(), intent.0.to_str().unwrap()]));
    let rows: Vec<Value> = serde_json::from_str(stdout.trim()).expect("JSON rows");
    assert!(
        !rows.is_empty(),
        "help example intent must return rows on fixtures/live"
    );
    for row in &rows {
        assert!(
            row.get("asserting_source")
                .and_then(Value::as_str)
                .is_some(),
            "each row must include asserting_source: {row}"
        );
    }
}

#[test]
fn schema_help_documents_agent_oriented_usage() {
    let help = success(priora(&["schema", "--help"]));
    assert!(
        help.contains("priora schema"),
        "schema --help must name the command:\n{help}"
    );
    assert!(
        help.contains("labels") && help.contains("relationship_types"),
        "schema --help must describe node and edge kinds:\n{help}"
    );
    assert!(
        help.contains("priora query"),
        "schema --help must point callers at priora query:\n{help}"
    );
}

#[test]
fn query_datasets_using_robot_json_matches_golden_on_live_fixture() {
    let dir = fixture("live");
    let intent = Path::new(MANIFEST)
        .join("intents/datasets_using_robot.json")
        .display()
        .to_string();
    let stdout = success(priora(&["query", dir.as_str(), intent.as_str()]));
    let expected = golden("tests/golden/query/datasets_using_robot-live.json");
    assert_eq!(
        stdout, expected,
        "`query` JSON on fixtures/live must stay golden-stable"
    );
}
