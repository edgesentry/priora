//! Offline deterministic tests for `priora query <dir> <intent.json>` (issue #82).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ontographia_adapters::load_ontology_from_path;
use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::Field;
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
        "successful query must not write stderr"
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(
        output.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty(), "errors must not write stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(needle),
        "stderr must mention {needle:?}:\n{stderr}"
    );
}

fn intent_path(name: &str) -> String {
    Path::new(MANIFEST)
        .join("intents")
        .join(format!("{name}.json"))
        .display()
        .to_string()
}

fn fixture_dir(name: &str) -> String {
    Path::new(MANIFEST)
        .join("fixtures")
        .join(name)
        .display()
        .to_string()
}

fn query_rows(parquet_dir: &str, intent: &str) -> Vec<Value> {
    let stdout = success(priora(&["query", parquet_dir, intent]));
    let parsed: Value =
        serde_json::from_str(stdout.trim()).expect("query must print one JSON value");
    parsed
        .as_array()
        .expect("query must print a JSON array of rows")
        .to_vec()
}

fn relationship_source(row: &Value) -> &str {
    row.get("source")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("row must carry source from as_name: {row}"))
}

fn json_text(row: &Value, key: &str) -> String {
    match row.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        other => panic!("unexpected JSON field '{key}': {other:?}"),
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct EvaluationFact {
    model: String,
    evaluation: String,
    environment: String,
    metric: String,
    asserting_source: String,
}

fn evaluation_facts_from_ask(stdout: &str) -> Vec<EvaluationFact> {
    let mut facts = Vec::new();
    let mut section = false;
    let mut model = String::new();
    let mut evaluation = String::new();
    let mut environment = String::new();
    let mut metric = String::new();
    let mut asserting = String::new();
    let mut in_row = false;

    let finish_row = |facts: &mut Vec<EvaluationFact>,
                      model: &mut String,
                      evaluation: &mut String,
                      environment: &mut String,
                      metric: &mut String,
                      asserting: &mut String,
                      in_row: &mut bool| {
        if *in_row {
            facts.push(EvaluationFact {
                model: model.clone(),
                evaluation: evaluation.clone(),
                environment: environment.clone(),
                metric: metric.clone(),
                asserting_source: asserting.clone(),
            });
            *in_row = false;
            model.clear();
            evaluation.clear();
            environment.clear();
            metric.clear();
            asserting.clear();
        }
    };

    for line in stdout.lines() {
        if line.starts_with("Simulation evaluations linked to ") {
            finish_row(
                &mut facts,
                &mut model,
                &mut evaluation,
                &mut environment,
                &mut metric,
                &mut asserting,
                &mut in_row,
            );
            section = !line.contains(": none");
            continue;
        }
        if line.starts_with("Unlinked opened") {
            finish_row(
                &mut facts,
                &mut model,
                &mut evaluation,
                &mut environment,
                &mut metric,
                &mut asserting,
                &mut in_row,
            );
            break;
        }
        if !section {
            continue;
        }
        if line.starts_with("  ") && !line.starts_with("    ") {
            finish_row(
                &mut facts,
                &mut model,
                &mut evaluation,
                &mut environment,
                &mut metric,
                &mut asserting,
                &mut in_row,
            );
            model = line.split_whitespace().next().unwrap().to_owned();
            in_row = true;
            continue;
        }
        if let Some(text) = line.strip_prefix("    evaluation: ") {
            evaluation = text.to_owned();
        } else if let Some(text) = line.strip_prefix("    environment: ") {
            environment = text.to_owned();
        } else if let Some(text) = line.strip_prefix("    metric: ") {
            metric = text.to_owned();
        } else if let Some(text) = line.strip_prefix("    asserting_source: ") {
            asserting = text.to_owned();
        }
    }
    finish_row(
        &mut facts,
        &mut model,
        &mut evaluation,
        &mut environment,
        &mut metric,
        &mut asserting,
        &mut in_row,
    );
    facts.sort();
    facts
}

fn evaluation_facts_from_query(rows: &[Value]) -> Vec<EvaluationFact> {
    let mut facts: Vec<_> = rows
        .iter()
        .map(|row| EvaluationFact {
            model: json_text(row, "model"),
            evaluation: json_text(row, "evaluation"),
            environment: json_text(row, "environment"),
            metric: json_text(row, "metric"),
            asserting_source: relationship_source(row).to_owned(),
        })
        .collect();
    facts.sort();
    facts
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct HardwareLinkedFact {
    model: String,
    validation: String,
    metric: String,
    asserting_source: String,
}

fn hardware_linked_facts_from_ask(stdout: &str) -> Vec<HardwareLinkedFact> {
    let mut facts = Vec::new();
    let mut section = false;
    let mut model = String::new();
    let mut validation = String::new();
    let mut metric = String::new();
    let mut asserting = String::new();
    let mut in_row = false;

    let finish_row = |facts: &mut Vec<HardwareLinkedFact>,
                      model: &mut String,
                      validation: &mut String,
                      metric: &mut String,
                      asserting: &mut String,
                      in_row: &mut bool| {
        if *in_row {
            facts.push(HardwareLinkedFact {
                model: model.clone(),
                validation: validation.clone(),
                metric: metric.clone(),
                asserting_source: asserting.clone(),
            });
            *in_row = false;
            model.clear();
            validation.clear();
            metric.clear();
            asserting.clear();
        }
    };

    for line in stdout.lines() {
        if line.starts_with("Real-hardware validations linked to ") {
            finish_row(
                &mut facts,
                &mut model,
                &mut validation,
                &mut metric,
                &mut asserting,
                &mut in_row,
            );
            section = !line.contains(": none");
            continue;
        }
        if line.starts_with("Real-hardware validation absence") {
            finish_row(
                &mut facts,
                &mut model,
                &mut validation,
                &mut metric,
                &mut asserting,
                &mut in_row,
            );
            break;
        }
        if !section {
            continue;
        }
        if line.starts_with("  ") && !line.starts_with("    ") {
            finish_row(
                &mut facts,
                &mut model,
                &mut validation,
                &mut metric,
                &mut asserting,
                &mut in_row,
            );
            model = line.split_whitespace().next().unwrap().to_owned();
            in_row = true;
            continue;
        }
        if let Some(text) = line.strip_prefix("    validation: ") {
            validation = text.to_owned();
        } else if let Some(text) = line.strip_prefix("    metric: ") {
            metric = text.to_owned();
        } else if let Some(text) = line.strip_prefix("    asserting_source: ") {
            asserting = text.to_owned();
        }
    }
    finish_row(
        &mut facts,
        &mut model,
        &mut validation,
        &mut metric,
        &mut asserting,
        &mut in_row,
    );
    facts.sort();
    facts
}

fn hardware_linked_facts_from_query(rows: &[Value]) -> Vec<HardwareLinkedFact> {
    let mut facts: Vec<_> = rows
        .iter()
        .map(|row| HardwareLinkedFact {
            model: json_text(row, "model"),
            validation: json_text(row, "validation"),
            metric: json_text(row, "metric"),
            asserting_source: relationship_source(row).to_owned(),
        })
        .collect();
    facts.sort();
    facts
}

type UnlinkedConflictPair = (String, String);

fn node_kinds(parquet_dir: &str) -> BTreeMap<String, String> {
    let path = Path::new(parquet_dir).join("nodes.parquet");
    let file =
        fs::File::open(&path).unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    let reader = SerializedFileReader::new(file).expect("nodes parquet");
    RowIter::from_file_into(Box::new(reader))
        .map(|row| {
            let row = row.expect("node row");
            let mut id = None;
            let mut kind = None;
            for (name, field) in row.get_column_iter() {
                let value = match field {
                    Field::Str(text) => Some(text.as_str()),
                    Field::Null => None,
                    other => panic!("unexpected cell {other:?}"),
                };
                match name.as_str() {
                    "id" => id = value.map(str::to_owned),
                    "kind" => kind = value.map(str::to_owned),
                    _ => {}
                }
            }
            (id.expect("node id"), kind.unwrap_or_default())
        })
        .collect()
}

fn sim_asset_unlinked_from_ask_search(
    stdout: &str,
    parquet_dir: &str,
) -> BTreeSet<UnlinkedConflictPair> {
    let kinds = node_kinds(parquet_dir);
    unlinked_rows_from_ask_search(stdout)
        .into_iter()
        .filter_map(|(id, _, conflict_id)| {
            (kinds.get(&id).map(String::as_str) == Some("SimulationAsset"))
                .then_some((id, conflict_id))
        })
        .collect()
}

struct TempIntent(PathBuf);

impl TempIntent {
    fn write(name: &str, body: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-query-intent-{}-{}-{name}.json",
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

fn linked_rows_from_ask(stdout: &str) -> BTreeSet<(String, String, String)> {
    let mut rows = BTreeSet::new();
    let mut section = false;
    let mut pending: Option<(String, String)> = None;
    for line in stdout.lines() {
        if line.starts_with("Linked to ") {
            section = !line.contains(": none");
            continue;
        }
        if line.starts_with("Models derived from") || line.starts_with("Unresolved conflicts:") {
            section = false;
            pending = None;
        }
        if !section {
            continue;
        }
        if line.starts_with("    asserting_source: ") {
            let source = line.trim_start_matches("    asserting_source: ").to_owned();
            if let Some((relation, id)) = pending.take() {
                rows.insert((relation, id, source));
            }
            continue;
        }
        if line.starts_with("  ") && !line.contains("asserting_source:") {
            let trimmed = line.trim_start();
            let mut parts = trimmed.split_whitespace();
            let relation = parts.next().unwrap().to_owned();
            let id = parts.next().unwrap().to_owned();
            pending = Some((relation, id));
        }
    }
    rows
}

fn model_rows_from_ask(stdout: &str) -> BTreeSet<(String, String, String)> {
    let mut rows = BTreeSet::new();
    let mut section = false;
    let mut pending: Option<(String, String)> = None;
    for line in stdout.lines() {
        if line.starts_with("Models derived from") {
            section = !line.contains(": none");
            continue;
        }
        if line.starts_with("Unresolved conflicts:") {
            section = false;
            pending = None;
        }
        if !section {
            continue;
        }
        if line.starts_with("    derived_from: ") {
            let dataset = line.trim_start_matches("    derived_from: ").to_owned();
            if let Some((model, _)) = pending.take() {
                // source on next asserting_source line
                pending = Some((model, dataset));
            }
            continue;
        }
        if line.starts_with("    asserting_source: ") {
            let source = line.trim_start_matches("    asserting_source: ").to_owned();
            if let Some((model, dataset)) = pending.take() {
                rows.insert((model, dataset, source));
            }
            continue;
        }
        if line.starts_with("  ") {
            let trimmed = line.trim_start();
            let mut parts = trimmed.split_whitespace();
            let model = parts.next().unwrap().to_owned();
            pending = Some((model, String::new()));
        }
    }
    rows
}

fn linked_rows_from_query(rows: &[Value], relation: &str) -> BTreeSet<(String, String, String)> {
    rows.iter()
        .map(|row| {
            let id = row["id"].as_str().expect("id").to_owned();
            let source = relationship_source(row).to_owned();
            (relation.to_owned(), id, source)
        })
        .collect()
}

#[test]
fn query_wrong_argument_count_exits_two() {
    failure(
        &priora(&["query"]),
        "needs a Parquet directory and an intent",
    );
    failure(
        &priora(&[
            "query",
            fixture_dir("live").as_str(),
            "intent.json",
            "extra",
        ]),
        "needs a Parquet directory and an intent",
    );
}

fn assert_query_rejects_invalid_intent(intent_body: &str, offending_identifier: &str) {
    let intent = TempIntent::write("invalid", intent_body);
    let output = priora(&[
        "query",
        fixture_dir("live").as_str(),
        intent.0.to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "compile rejection must not write stdout"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot compile intent"),
        "stderr must report compile failure:\n{stderr}"
    );
    assert!(
        stderr.contains(offending_identifier),
        "rejection must name {offending_identifier:?}:\n{stderr}"
    );
    assert!(
        stderr.contains("priora schema"),
        "rejection must point to priora schema:\n{stderr}"
    );
}

#[test]
fn query_rejects_unknown_node_kind_edge_and_property() {
    assert_query_rejects_invalid_intent(
        r#"{
  "start": {"class": "UnknownNodeKind", "alias": "x"},
  "return": [{"alias": "x", "property": "id", "as_name": "id"}]
}"#,
        "UnknownNodeKind",
    );
    assert_query_rejects_invalid_intent(
        r#"{
  "start": {"class": "Dataset", "alias": "dataset"},
  "traverse": [{
    "relationship": "unknown_edge_kind",
    "direction": "out",
    "alias": "link",
    "to": {"class": "Robot", "alias": "robot"}
  }],
  "return": [{"alias": "dataset", "property": "id", "as_name": "id"}]
}"#,
        "unknown_edge_kind",
    );
    assert_query_rejects_invalid_intent(
        r#"{
  "start": {"class": "Dataset", "alias": "dataset"},
  "return": [{"alias": "dataset", "property": "unknown_property", "as_name": "id"}]
}"#,
        "unknown_property",
    );
}

#[test]
fn query_datasets_using_robot_matches_ask_on_live_fixture() {
    let dir = fixture_dir("live");
    let intent = intent_path("datasets_using_robot");
    let ask = success(priora(&["ask", dir.as_str()]));
    let expected = linked_rows_from_ask(&ask)
        .into_iter()
        .filter(|(relation, _, _)| relation == "uses")
        .collect::<BTreeSet<_>>();
    let rows = query_rows(&dir, &intent);
    assert_eq!(
        linked_rows_from_query(&rows, "uses"),
        expected,
        "query must return the same uses rows and source values as ask"
    );
    for row in &rows {
        assert!(
            !relationship_source(row).is_empty(),
            "source (asserting_source as_name) must not be empty: {row}"
        );
        assert!(
            row.get("asserting_source").is_none(),
            "query must not add asserting_source alongside source: {row}"
        );
    }
}

#[test]
fn query_sim_assets_describing_robot_matches_ask_on_live_fixture() {
    let dir = fixture_dir("live");
    let intent = intent_path("sim_assets_describing_robot");
    let ask = success(priora(&["ask", dir.as_str()]));
    let expected = linked_rows_from_ask(&ask)
        .into_iter()
        .filter(|(relation, _, _)| relation == "describes")
        .collect::<BTreeSet<_>>();
    let rows = query_rows(&dir, &intent);
    assert_eq!(linked_rows_from_query(&rows, "describes"), expected);
}

#[test]
fn query_models_derived_from_robot_datasets_matches_ask_on_live_fixture() {
    let dir = fixture_dir("live");
    let intent = intent_path("models_derived_from_robot_datasets");
    let ask = success(priora(&["ask", dir.as_str()]));
    let expected = model_rows_from_ask(&ask);
    let rows = query_rows(&dir, &intent);
    let actual: BTreeSet<_> = rows
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_owned(),
                row["dataset"].as_str().unwrap().to_owned(),
                relationship_source(row).to_owned(),
            )
        })
        .collect();
    assert_eq!(actual, expected);
}

fn unlinked_rows_from_ask_search(stdout: &str) -> BTreeSet<(String, String, String)> {
    let mut rows = BTreeSet::new();
    let mut section = false;
    let mut pending: Option<(String, String)> = None;
    for line in stdout.lines() {
        if line.starts_with("Unlinked but named ") {
            section = !line.contains(": none");
            continue;
        }
        if line.starts_with("Unresolved conflicts:") {
            section = false;
            pending = None;
        }
        if !section {
            continue;
        }
        if line.starts_with("    conflict: [") {
            let rest = line.trim_start_matches("    conflict: [");
            let conflict_id = rest.split(']').next().unwrap().to_owned();
            let subject = rest
                .split_once("] ")
                .map(|(_, s)| s.to_owned())
                .unwrap_or_default();
            if let Some((id, label)) = pending.take() {
                rows.insert((id, label, conflict_id));
                let _ = subject;
            }
            continue;
        }
        if line.starts_with("  ") && !line.starts_with("    ") {
            let trimmed = line.trim_start();
            let mut parts = trimmed.split_whitespace();
            let id = parts.next().unwrap().to_owned();
            let label = parts.collect::<Vec<_>>().join(" ");
            pending = Some((id, label));
        }
    }
    rows
}

/// Regression guard: the recorded `fixtures/live-search` slice has no unlinked
/// simulation assets; we still compare `query` against `ask-search` rows whose
/// node kind is `SimulationAsset` so an accidental divergence is caught.
#[test]
fn query_unlinked_sim_assets_regression_guard_matches_ask_search_on_live_search_fixture() {
    let dir = fixture_dir("live-search");
    if !Path::new(&dir).is_dir() {
        eprintln!("skipping: fixtures/live-search not committed");
        return;
    }
    let intent = intent_path("unlinked_sim_assets_with_conflict");
    let ask_search = success(priora(&["ask-search", dir.as_str()]));
    let expected = sim_asset_unlinked_from_ask_search(&ask_search, &dir);
    let rows = query_rows(&dir, &intent);
    let actual: BTreeSet<_> = rows
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_owned(),
                row["conflict_id"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        actual, expected,
        "query sim-asset unlinked rows must match ask-search SimulationAsset rows exactly"
    );
    assert!(
        expected.is_empty(),
        "this fixture intentionally has no unlinked simulation assets; non-empty coverage needs another recording"
    );
}

#[test]
fn query_returns_conflict_claim_value_and_source_url() {
    let dir = fixture_dir("live-search");
    let body = r#"{
  "start": { "class": "Conflict", "alias": "conflict" },
  "traverse": [{
    "relationship": "disputes_dataset",
    "direction": "out",
    "to": { "class": "Dataset", "alias": "dataset" }
  }],
  "filter": [
    { "alias": "conflict", "property": "status", "op": "eq", "value": "resolved" },
    { "alias": "conflict", "property": "id", "op": "eq", "value": "dataset-robot-type" }
  ],
  "return": [
    { "alias": "conflict", "property": "claim_value", "as_name": "claim_value" },
    { "alias": "conflict", "property": "claim_source_url", "as_name": "claim_source_url" },
    { "alias": "conflict", "property": "claim_evidence_kind", "as_name": "claim_evidence_kind" },
    { "alias": "conflict", "property": "resolution_rule", "as_name": "resolution_rule" },
    { "alias": "dataset", "property": "id", "as_name": "dataset_id" }
  ]
}"#;
    let intent = TempIntent::write("conflict-claims", body);
    let rows = query_rows(&dir, intent.0.to_str().unwrap());
    assert!(
        rows.len() >= 2,
        "dataset-robot-type has two claims; expected at least two rows: {rows:?}"
    );
    for row in &rows {
        assert!(
            row.get("claim_value")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .is_some(),
            "each row must include claim_value: {row}"
        );
        assert!(
            row.get("claim_source_url")
                .and_then(Value::as_str)
                .map(|url| url.starts_with("https://"))
                .unwrap_or(false),
            "each row must include claim_source_url: {row}"
        );
    }
}

#[test]
fn query_unlinked_datasets_intent_matches_ask_search_on_live_search_fixture() {
    let dir = fixture_dir("live-search");
    if !Path::new(&dir).is_dir() {
        eprintln!("skipping: fixtures/live-search not committed");
        return;
    }
    let intent = intent_path("unlinked_datasets_with_conflict");
    let ask_search = success(priora(&["ask-search", dir.as_str()]));
    let expected: BTreeSet<(String, String)> = unlinked_rows_from_ask_search(&ask_search)
        .into_iter()
        .map(|(id, _, conflict_id)| (id, conflict_id))
        .collect();
    let rows = query_rows(&dir, &intent);
    let actual: BTreeSet<_> = rows
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_owned(),
                row["conflict_id"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn query_evaluations_intent_matches_ask_evaluations_on_latchbench_bundle() {
    let dir = fixture_dir("bundles/latchbench-so101");
    let intent = intent_path("evaluations_on_robot_environment");
    let ask = success(priora(&["ask-evaluations", dir.as_str()]));
    let rows = query_rows(&dir, &intent);
    let ask_facts = evaluation_facts_from_ask(&ask);
    let query_facts = evaluation_facts_from_query(&rows);
    assert_eq!(
        query_facts.len(),
        ask_facts.len(),
        "row count must match ask-evaluations exactly"
    );
    assert_eq!(query_facts, ask_facts);
}

fn unlinked_evaluation_ids_from_ask(stdout: &str) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let mut section = false;
    for line in stdout.lines() {
        if line.starts_with("Unlinked opened evaluation sources") {
            section = !line.contains(": none");
            continue;
        }
        if section && line.starts_with("  ") && !line.starts_with("    ") {
            ids.insert(line.split_whitespace().next().unwrap().to_owned());
        }
    }
    ids
}

#[test]
fn query_unlinked_opened_evaluation_sources_matches_ask_evaluations() {
    let dir = fixture_dir("bundles/so101-evaluation-sources");
    let intent = intent_path("unlinked_opened_evaluation_sources");
    let ask = success(priora(&["ask-evaluations", dir.as_str()]));
    let rows = query_rows(&dir, &intent);
    let ask_ids = unlinked_evaluation_ids_from_ask(&ask);
    let query_ids: BTreeSet<_> = rows
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(query_ids, ask_ids);
}

fn unlinked_hardware_ids_from_ask(stdout: &str) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let mut section = false;
    for line in stdout.lines() {
        if line.starts_with("Unlinked opened hardware validation sources") {
            section = !line.contains(": none");
            continue;
        }
        if section && line.starts_with("  ") && !line.starts_with("    ") {
            ids.insert(line.split_whitespace().next().unwrap().to_owned());
        }
    }
    ids
}

fn hardware_absence_from_ask(stdout: &str) -> (String, String, String) {
    let mut section = false;
    let mut id = String::new();
    let mut statement = String::new();
    let mut source = String::new();
    for line in stdout.lines() {
        if line.starts_with("Real-hardware validation absence") {
            section = !line.contains("not recorded");
            continue;
        }
        if line.starts_with("Unlinked opened hardware") {
            break;
        }
        if !section {
            continue;
        }
        if line.starts_with("  ") && !line.starts_with("    ") {
            id = line.split_whitespace().next().unwrap().to_owned();
        }
        if let Some(text) = line.strip_prefix("    statement: ") {
            statement = text.to_owned();
        }
        if let Some(text) = line.strip_prefix("    asserting_source: ") {
            source = text.to_owned();
        }
    }
    assert!(!id.is_empty(), "expected an absence row in ask output");
    (id, statement, source)
}

/// Regression guard: the recorded `so101-hardware-validations` bundle links no
/// real-hardware validation rows; structured linked facts must still match
/// `ask-hardware-validations` exactly (empty on both sides).
#[test]
fn query_hardware_validations_linked_regression_guard_matches_ask_hardware_on_bundle() {
    let dir = fixture_dir("bundles/so101-hardware-validations");
    let intent = intent_path("hardware_validations_on_robot");
    let ask = success(priora(&["ask-hardware-validations", dir.as_str()]));
    let rows = query_rows(&dir, &intent);
    let ask_facts = hardware_linked_facts_from_ask(&ask);
    let query_facts = hardware_linked_facts_from_query(&rows);
    assert_eq!(
        query_facts, ask_facts,
        "linked hardware rows must match ask-hardware-validations exactly"
    );
    assert!(
        ask_facts.is_empty(),
        "this fixture intentionally has no linked validations; non-empty coverage needs a bundle with a linked record"
    );
}

#[test]
fn query_real_hardware_validation_absence_matches_ask_hardware_on_bundle() {
    let dir = fixture_dir("bundles/so101-hardware-validations");
    let intent = intent_path("real_hardware_validation_absence_on_robot");
    let ask = success(priora(&["ask-hardware-validations", dir.as_str()]));
    let rows = query_rows(&dir, &intent);
    assert_eq!(rows.len(), 1, "expected one absence row from query");
    let row = &rows[0];
    let (ask_id, ask_statement, ask_source) = hardware_absence_from_ask(&ask);
    assert_eq!(row["id"].as_str().unwrap(), ask_id);
    assert_eq!(row["statement"].as_str().unwrap(), ask_statement);
    assert_eq!(relationship_source(row), ask_source);
    let checked = row["checked_source_count"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            row["checked_source_count"]
                .as_i64()
                .map(|count| count.to_string())
        })
        .unwrap_or_default();
    assert_eq!(checked, "8");
}

/// The query-help example intent without `traverse` must compile like the other
/// committed intents and stay aligned with its release-binary golden file.
#[test]
fn the_in_process_compile_equals_golden_query_help_all_datasets() {
    const NAME: &str = "query_help_all_datasets";
    let ontology_path = Path::new(MANIFEST).join("ontology/lineage.native.yaml");
    let ontology =
        load_ontology_from_path(&ontology_path).expect("the committed ontology should load");
    let engine = ontographia_core::engine::Engine::new(ontology);
    let raw = fs::read_to_string(intent_path(NAME)).expect("query_help intent should be readable");
    let intent: Value = serde_json::from_str(&raw).expect("query_help intent should be JSON");
    let emitted = engine
        .build_from_json(&intent, ontographia_core::emit::Dialect::Cypher25)
        .expect("query_help intent should compile");
    let compiled = serde_json::json!({"query": emitted.query, "params": emitted.params});
    let golden_path = Path::new(MANIFEST)
        .join("tests/golden/intents")
        .join(format!("{NAME}.compiled.json"));
    let golden_raw = fs::read_to_string(&golden_path)
        .expect("query_help golden should be readable and non-empty");
    assert!(
        !golden_raw.trim().is_empty(),
        "query_help golden must contain a real compile snapshot"
    );
    let golden: Value =
        serde_json::from_str(&golden_raw).expect("query_help golden should be valid JSON");
    assert_eq!(
        compiled, golden,
        "the in-process compile must equal the golden file"
    );
    let query = golden["query"]
        .as_str()
        .expect("query_help golden should carry a query string");
    assert!(
        query.contains("MATCH (dataset:Dataset)"),
        "query_help must match Dataset nodes without traverse:\n{query}"
    );
    assert!(
        !query.contains("traverse"),
        "query_help must not invent a traverse step:\n{query}"
    );
}

#[test]
fn query_unlinked_opened_hardware_validation_sources_matches_ask_hardware() {
    let dir = fixture_dir("bundles/so101-hardware-validations");
    let intent = intent_path("unlinked_opened_hardware_validation_sources");
    let ask = success(priora(&["ask-hardware-validations", dir.as_str()]));
    let rows = query_rows(&dir, &intent);
    let ask_ids = unlinked_hardware_ids_from_ask(&ask);
    let query_ids: BTreeSet<_> = rows
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(query_ids, ask_ids);
    assert_eq!(query_ids.len(), 8);
}
