//! Offline deterministic tests for `priora query <dir> <intent.json>` (issue #82).

use std::collections::BTreeSet;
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

fn asserting_source(row: &Value) -> &str {
    row.get("asserting_source")
        .or_else(|| row.get("source"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("row must carry asserting_source: {row}"))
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
            let source = asserting_source(row).to_owned();
            (relation.to_owned(), id, source)
        })
        .collect()
}

#[test]
fn query_wrong_argument_count_exits_two() {
    failure(&priora(&["query"]), "needs exactly two");
    failure(
        &priora(&["query", fixture_dir("live").as_str()]),
        "needs exactly two",
    );
}

#[test]
fn query_rejects_intent_that_does_not_fit_the_ontology() {
    let intent = TempIntent::write(
        "invalid",
        r#"{
  "start": {"class": "NotInOntology", "alias": "x"},
  "return": [{"alias": "x", "property": "id", "as_name": "id"}]
}"#,
    );
    failure(
        &priora(&[
            "query",
            fixture_dir("live").as_str(),
            intent.0.to_str().unwrap(),
        ]),
        "cannot compile intent",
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
        "query must return the same uses rows and asserting_source values as ask"
    );
    for row in &rows {
        assert!(
            !asserting_source(row).is_empty(),
            "each row must carry asserting_source"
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
                asserting_source(row).to_owned(),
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

#[test]
fn query_unlinked_sim_assets_intent_matches_ask_search_on_live_search_fixture() {
    let dir = fixture_dir("live-search");
    if !Path::new(&dir).is_dir() {
        eprintln!("skipping: fixtures/live-search not committed");
        return;
    }
    let intent = intent_path("unlinked_sim_assets_with_conflict");
    let ask_search = success(priora(&["ask-search", dir.as_str()]));
    let rows = query_rows(&dir, &intent);
    // The recorded widened slice pins one unlinked dataset, not a simulation asset.
    assert!(
        rows.is_empty(),
        "the sim-asset unlinked intent should match ask-search's empty sim-asset unlinked rows"
    );
    assert!(
        !ask_search.contains("Unlinked but named SO-101:\n  robotstudio"),
        "sanity: the recording should not list unlinked sim assets"
    );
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
    assert!(
        !rows.is_empty(),
        "the latchbench bundle should answer the evaluation intent"
    );
    for row in &rows {
        let source = asserting_source(row);
        assert!(
            ask.contains(source),
            "ask-evaluations must assert the same source URL as query for {row}"
        );
    }
    let mut ask_models = BTreeSet::new();
    let mut eval_section = false;
    for line in ask.lines() {
        if line.starts_with("Simulation evaluations linked to ") {
            eval_section = !line.contains(": none");
            continue;
        }
        if line.starts_with("Unlinked opened") {
            break;
        }
        if eval_section && line.starts_with("  ") && !line.starts_with("    ") {
            ask_models.insert(line.split_whitespace().next().unwrap().to_owned());
        }
    }
    let query_models: BTreeSet<_> = rows
        .iter()
        .map(|row| row["model"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(query_models, ask_models);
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

#[test]
fn query_hardware_validations_intent_matches_ask_hardware_on_bundle() {
    let dir = fixture_dir("bundles/so101-hardware-validations");
    let intent = intent_path("hardware_validations_on_robot");
    let ask = success(priora(&["ask-hardware-validations", dir.as_str()]));
    let rows = query_rows(&dir, &intent);
    assert!(
        rows.is_empty(),
        "the recorded bundle has no linked real-hardware validations"
    );
    assert!(
        ask.contains("Real-hardware validations linked to SO-101"),
        "ask-hardware-validations should print the linked section"
    );
    assert!(
        ask.contains(": none\n"),
        "linked hardware section should be empty on this fixture"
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
    assert_eq!(asserting_source(row), ask_source);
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
