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
fn committed_schema_json_has_no_trailing_newline() {
    let bytes = fs::read(Path::new(MANIFEST).join("schema.json")).expect("schema.json");
    assert!(
        bytes.ends_with(b"}"),
        "schema.json must match otg schema output and must not end with a trailing newline"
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
fn schema_json_lists_asserting_source_on_uses_relationship() {
    let stdout = success(priora(&["schema"]));
    let doc: Value = serde_json::from_str(stdout.trim()).expect("schema JSON");
    let uses = doc
        .get("relationship_types")
        .and_then(Value::as_object)
        .and_then(|rels| rels.get("uses"))
        .and_then(Value::as_object)
        .expect("uses relationship");
    let properties = uses
        .get("properties")
        .and_then(Value::as_object)
        .expect("uses edge properties");
    assert_eq!(
        properties.get("asserting_source").and_then(Value::as_str),
        Some("iri"),
        "uses must list asserting_source as an edge property"
    );
    assert_eq!(
        properties.get("retrieved_at").and_then(Value::as_str),
        Some("datetime"),
        "uses must list retrieved_at as an edge property"
    );
}

#[test]
fn schema_json_lists_conflict_claim_properties() {
    let stdout = success(priora(&["schema"]));
    let doc: Value = serde_json::from_str(stdout.trim()).expect("schema JSON");
    let conflict = doc
        .get("labels")
        .and_then(Value::as_object)
        .and_then(|labels| labels.get("Conflict"))
        .and_then(Value::as_object)
        .and_then(|body| body.get("properties"))
        .and_then(Value::as_object)
        .expect("Conflict label");
    assert_eq!(
        conflict.get("claim_value").and_then(Value::as_str),
        Some("string")
    );
    assert_eq!(
        conflict.get("claim_source_url").and_then(Value::as_str),
        Some("iri")
    );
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
        !help.contains("only bundle ids and URLs"),
        "query --help must not claim rows are limited to ids and URLs:\n{help}"
    );
    let example = priora::cli::query_help_intent_example_from_help(&help)
        .expect("query --help must end with an Intent JSON example");
    assert_eq!(
        example.trim_end(),
        priora::cli::QUERY_HELP_INTENT_EXAMPLE.trim_end(),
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
            row.get("source").and_then(Value::as_str).is_some(),
            "each row must include source from as_name: {row}"
        );
        assert!(
            row.get("asserting_source").is_none(),
            "rows must not add asserting_source when as_name is source: {row}"
        );
    }
}

#[test]
fn query_help_documents_intents_without_traverse() {
    let help = success(priora(&["query", "--help"]));
    assert!(
        help.contains("without `traverse`"),
        "query --help must say traverse is optional:\n{help}"
    );
    assert!(
        help.contains("with or without edges"),
        "query --help must describe unlinked nodes:\n{help}"
    );
    let unlinked = priora::cli::query_help_unlinked_intent_example_from_help(&help)
        .expect("query --help must include an unlinked Intent example");
    assert_eq!(
        unlinked,
        priora::embedded::QUERY_HELP_UNLINKED_INTENT_EXAMPLE,
        "unlinked help example must match the committed include_str source"
    );
}

#[test]
fn query_help_unlinked_intent_example_runs_on_live_fixture() {
    let dir = fixture("live");
    let help = success(priora(&["query", "--help"]));
    let example =
        priora::cli::query_help_unlinked_intent_example_from_help(&help).expect("unlinked example");
    let intent = TempIntent::write("from-query-help-unlinked", example);
    let stdout = success(priora(&["query", dir.as_str(), intent.0.to_str().unwrap()]));
    let rows: Vec<Value> = serde_json::from_str(stdout.trim()).expect("JSON rows");
    assert!(
        !rows.is_empty(),
        "unlinked help example must return rows on fixtures/live"
    );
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

#[test]
fn schema_json_and_help_state_license_is_normalised() {
    let stdout = success(priora(&["schema"]));
    let doc: Value = serde_json::from_str(stdout.trim()).expect("schema JSON");
    let note = doc
        .get("property_notes")
        .and_then(Value::as_object)
        .and_then(|notes| notes.get("license"))
        .and_then(Value::as_str)
        .expect("schema property_notes.license must be present");
    assert!(
        note.contains("normalised"),
        "schema property_notes.license must state it is normalised: {note}"
    );
    let labels = doc
        .get("labels")
        .and_then(Value::as_object)
        .expect("labels");
    for class in [
        "Robot",
        "SimulationAsset",
        "Dataset",
        "Model",
        "SimulationEvaluation",
        "RealHardwareValidation",
    ] {
        let props = labels
            .get(class)
            .and_then(Value::as_object)
            .and_then(|c| c.get("properties"))
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{class} must have properties"));
        assert_eq!(
            props.get("license_raw").and_then(Value::as_str),
            Some("string"),
            "{class} must declare license_raw"
        );
    }
    let help = success(priora(&["schema", "--help"]));
    assert!(
        help.contains("normalised"),
        "schema --help must state that license is normalised:\n{help}"
    );
}
