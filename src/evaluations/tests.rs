use std::fs;

use relate::Value;

use crate::ask::{compile_intent, load_graph};
use crate::bundle::validate_bundle_rows;
use crate::json::{Json, Parser};
use crate::parquet::{read_table, table_rows, Table, TableRow};

use super::ask::{answer_rows, compile_unlinked_opened_evaluation_intent, render_answer};
use super::collect::{
    latchbench_document, opened_evaluation_tables_from_records, record_corpus,
    write_opened_evaluation_bundle, DOCUMENTED_RELATIONSHIPS, MODEL_VERSION, RECORD_ID,
};
use super::{INTENT, OPENED_EVALUATION_SOURCE_KIND};

type Rows = (Vec<TableRow>, Vec<TableRow>, Vec<TableRow>);
const NONE: &str = "Simulation evaluations linked to SO-101 (Ontographia intent on Relate, bundle latchbench-so101): none\n";

fn recorded() -> Rows {
    let dir = format!(
        "{}/fixtures/bundles/latchbench-so101",
        env!("CARGO_MANIFEST_DIR")
    );
    let read = |name| read_table(&format!("{dir}/{name}.parquet")).expect("recorded table");
    (read("nodes"), read("edges"), read("conflicts"))
}

fn column<'a>(row: &'a TableRow, name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.as_deref())
}

fn set(row: &mut TableRow, name: &str, value: Option<&str>) {
    row.iter_mut()
        .find(|(key, _)| key == name)
        .expect("recorded column")
        .1 = value.map(str::to_owned);
}

fn answer(rows: &Rows) -> String {
    let intent = compile_intent(INTENT).expect("committed evaluation intent");
    answer_rows(&rows.0, &rows.1, "latchbench-so101", &intent).expect("evaluation answer")
}

fn add_second_model(rows: &mut Rows, linked: bool) {
    let mut model = rows
        .0
        .iter()
        .find(|row| column(row, "kind") == Some("Model"))
        .expect("recorded model")
        .clone();
    set(&mut model, "id", Some("second-model"));
    set(&mut model, "label", Some("Second model"));
    rows.0.push(model);
    if linked {
        let mut link = rows
            .1
            .iter()
            .find(|row| column(row, "relation") == Some("evaluated_in"))
            .expect("recorded evaluation link")
            .clone();
        set(&mut link, "from", Some("second-model"));
        rows.1.push(link);
    }
}

#[test]
fn answer_requires_every_source_asserted_link() {
    let out = answer(&recorded());
    assert!(
        out.contains("  gr00t-n1.7-latchbench-finetunes  GR00T N1.7 fine-tunes"),
        "{out}"
    );
    assert_eq!(
        out.lines()
            .filter(|line| line.starts_with("  ") && !line.starts_with("    "))
            .count(),
        1
    );
    for relation in ["evaluated_in", "run_on", "describes"] {
        let mut rows = recorded();
        rows.1
            .retain(|row| column(row, "relation") != Some(relation));
        assert_eq!(answer(&rows), NONE, "without {relation}");
    }
}

#[test]
fn model_is_listed_only_through_an_evaluated_in_edge() {
    let mut rows = recorded();
    add_second_model(&mut rows, false);
    let out = answer(&rows);
    assert!(!out.contains("second-model"), "{out}");

    let mut rows = recorded();
    add_second_model(&mut rows, true);
    let out = answer(&rows);
    assert!(
        out.contains(
            "  second-model  Second model\n    evaluation: latchbench-so101-rj45-insertion\n"
        ),
        "{out}"
    );
    assert_eq!(
        out.matches(&format!("    model_version: {MODEL_VERSION}\n"))
            .count(),
        2
    );
}

#[test]
fn returned_provenance_is_never_filled_in() {
    let mut rows = recorded();
    let evaluation = rows
        .0
        .iter_mut()
        .find(|row| column(row, "kind") == Some("SimulationEvaluation"))
        .expect("evaluation");
    set(evaluation, "seed", Some("seed-17"));
    let out = answer(&rows);
    assert!(out.contains("    seed: seed-17\n"), "{out}");
    assert!(!out.contains("    seed: missing\n"), "{out}");

    let mut rows = recorded();
    let evaluation = rows
        .0
        .iter_mut()
        .find(|row| column(row, "kind") == Some("SimulationEvaluation"))
        .expect("evaluation");
    set(evaluation, "license", None);
    assert!(answer(&rows).contains("    license: missing\n"));

    let mut rows = recorded();
    let link = rows
        .1
        .iter_mut()
        .find(|row| column(row, "relation") == Some("evaluated_in"))
        .expect("link");
    set(
        link,
        "asserting_source",
        Some("https://example.com/changed"),
    );
    assert!(answer(&rows).contains("    asserting_source: https://example.com/changed\n"));
}

#[test]
fn compiled_unlinked_opened_evaluation_intent_matches_its_golden() {
    let intent = compile_unlinked_opened_evaluation_intent().expect("compiled unlinked intent");
    let golden: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/golden/intents/unlinked_opened_evaluation_sources.compiled.json"
    )))
    .expect("compiled golden");
    assert_eq!(
        intent.query,
        golden["query"].as_str().expect("golden query")
    );
    let params = golden["params"].as_object().expect("golden params");
    assert_eq!(intent.params.len(), params.len());
    for (name, expected) in params {
        assert_eq!(
            intent.params.get(name).and_then(Value::as_string),
            expected.as_str(),
            "{name}"
        );
    }
    assert!(intent
        .query
        .contains("MATCH (source:OpenedEvaluationSource)"));
}

#[test]
fn compiled_evaluation_intent_matches_its_golden() {
    let intent = compile_intent(INTENT).expect("compiled intent");
    let golden: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/golden/intents/evaluations_on_robot_environment.compiled.json"
    )))
    .expect("compiled golden");
    assert_eq!(
        intent.query,
        golden["query"].as_str().expect("golden query")
    );
    let params = golden["params"].as_object().expect("golden params");
    assert_eq!(intent.params.len(), params.len());
    for (name, expected) in params {
        assert_eq!(
            intent.params.get(name).and_then(Value::as_string),
            expected.as_str(),
            "{name}"
        );
    }
    assert!(intent.query.contains("-[link:evaluated_in]->"));
    assert!(intent.query.contains("link.asserting_source AS source"));
    const EVALUATION_RETURN_COLUMNS: [&str; 11] = [
        "model",
        "model_label",
        "evaluation",
        "model_version",
        "environment_version",
        "license",
        "seed",
        "metric",
        "score",
        "environment",
        "source",
    ];
    let return_tail = intent
        .query
        .split("RETURN ")
        .nth(1)
        .and_then(|tail| tail.split("ORDER BY").next())
        .expect("compiled RETURN");
    let columns: Vec<&str> = return_tail
        .split(',')
        .map(|part| {
            part.split_whitespace()
                .next_back()
                .expect("RETURN column alias")
        })
        .collect();
    assert_eq!(columns, EVALUATION_RETURN_COLUMNS);
}

fn load_evaluation_records() -> Json {
    let raw = fs::read_to_string(format!(
        "{}/fixtures/evaluation-candidate-records.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("evaluation records fixture");
    Parser::new(&raw)
        .parse()
        .expect("evaluation records fixture parses")
}

fn latchbench_fixture_record(records: &Json) -> &Json {
    records
        .get("records")
        .and_then(Json::as_arr)
        .expect("records array")
        .iter()
        .find(|record| record.get("id").and_then(Json::as_str) == Some(RECORD_ID))
        .expect("latchbench-github record")
}

const EVALUATION_PROVENANCE_KEYS: &[&str] =
    &["model_version", "environment_version", "license", "metric"];

fn evaluation_provenance_strings(doc: &Json) -> Vec<(&'static str, String)> {
    let evaluation = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes")
        .iter()
        .find(|node| node.get("kind").and_then(Json::as_str) == Some("SimulationEvaluation"))
        .expect("evaluation node");
    EVALUATION_PROVENANCE_KEYS
        .iter()
        .filter_map(|key| {
            evaluation
                .get(key)
                .and_then(Json::as_str)
                .map(|value| (*key, value.to_owned()))
        })
        .collect()
}

#[test]
fn every_emitted_evaluation_provenance_value_is_verbatim_in_the_record() {
    let records = load_evaluation_records();
    let record = latchbench_fixture_record(&records);
    let corpus = record_corpus(record);
    let doc = latchbench_document(record).expect("latchbench document");
    for (key, value) in evaluation_provenance_strings(&doc) {
        assert!(
            corpus.contains(&value),
            "{key} value {value:?} is not stated verbatim in the record corpus"
        );
    }
}

fn edit_latchbench_record(raw: &str, old: &str, new: &str) -> String {
    let start = raw
        .find("\"id\": \"latchbench-github\"")
        .expect("LatchBench record");
    let end = start + raw[start..].find("\n    }").expect("record end");
    assert!(raw[start..end].contains(old), "record must contain {old:?}");
    format!(
        "{}{}{}",
        &raw[..start],
        raw[start..end].replace(old, new),
        &raw[end..]
    )
}

#[test]
fn every_emitted_edge_relationship_is_documented_in_the_record() {
    let records = load_evaluation_records();
    let record = latchbench_fixture_record(&records);
    let corpus = record_corpus(record);
    for (relation, phrases) in DOCUMENTED_RELATIONSHIPS {
        for phrase in *phrases {
            assert!(
                corpus.contains(phrase),
                "relation {relation} requires phrase {phrase:?} in the record corpus"
            );
        }
    }
    let doc = latchbench_document(record).expect("document");
    let edges = doc.get("edges").and_then(Json::as_arr).expect("edges");
    assert_eq!(edges.len(), DOCUMENTED_RELATIONSHIPS.len());
    for (relation, _) in DOCUMENTED_RELATIONSHIPS {
        assert!(
            edges
                .iter()
                .any(|edge| { edge.get("relation").and_then(Json::as_str) == Some(*relation) }),
            "missing {relation} edge"
        );
    }
}

#[test]
fn collector_refuses_when_a_documented_relationship_is_not_stated() {
    let raw = fs::read_to_string(format!(
        "{}/fixtures/evaluation-candidate-records.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("evaluation records fixture");
    let phrase = DOCUMENTED_RELATIONSHIPS[0].1[0];
    let edited = edit_latchbench_record(&raw, phrase, "");
    let records = Parser::new(&edited).parse().expect("edited records");
    let record = latchbench_fixture_record(&records);
    assert!(latchbench_document(record).is_err());
}

#[test]
fn collector_refuses_evaluation_provenance_not_stated_verbatim() {
    let raw = fs::read_to_string(format!(
        "{}/fixtures/evaluation-candidate-records.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("evaluation records fixture");
    let edited = edit_latchbench_record(&raw, "telemetry-vs-oracle gap-closure", "gap-closure");
    let records = Parser::new(&edited).parse().expect("edited records");
    let record = latchbench_fixture_record(&records);
    assert!(latchbench_document(record).is_err());
}

#[test]
fn collector_refuses_a_stated_score() {
    let raw = fs::read_to_string(format!(
        "{}/fixtures/evaluation-candidate-records.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("evaluation records fixture");
    let edited = edit_latchbench_record(
        &raw,
        "\"seed\": {\n          \"present\": false\n        }",
        "\"seed\": {\n          \"present\": false\n        },\n        \"score\": {\n          \"present\": true\n        }",
    );
    let records = Parser::new(&edited).parse().expect("edited records");
    let record = latchbench_fixture_record(&records);
    let err = latchbench_document(record).expect_err("score present true must be refused");
    assert!(err.contains("states a score"));
}

#[test]
fn render_answer_reads_return_columns_by_name() {
    let columns = [
        "model",
        "model_label",
        "evaluation",
        "model_version",
        "environment_version",
        "license",
        "seed",
        "metric",
        "score",
        "environment",
        "source",
    ]
    .map(str::to_owned)
    .to_vec();
    let row: Vec<Value> = columns
        .iter()
        .map(|name| Value::String(format!("col-{name}").into()))
        .collect();
    let expected = render_answer("SO-101", "snap", &columns, std::slice::from_ref(&row));
    let mut shuffled_columns = columns.clone();
    let mut shuffled_row = row.clone();
    shuffled_columns.swap(0, 9);
    shuffled_row.swap(0, 9);
    shuffled_columns.swap(3, 7);
    shuffled_row.swap(3, 7);
    assert_eq!(
        render_answer("SO-101", "snap", &shuffled_columns, &[shuffled_row]),
        expected,
        "render_answer must map rows by column name, not position"
    );
}

#[test]
fn evaluation_query_result_columns_match_intent_return_aliases() {
    let intent = compile_intent(INTENT).expect("compiled intent");
    let golden: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/intents/evaluations_on_robot_environment.json"
    )))
    .expect("intent json");
    let expected: Vec<String> = golden["return"]
        .as_array()
        .expect("return array")
        .iter()
        .map(|column| column["as_name"].as_str().expect("as_name").to_owned())
        .collect();
    let rows = recorded();
    let mut graph = load_graph(&rows.0, &rows.1).expect("graph");
    let returned = graph
        .query_with_params(&intent.query, intent.params.clone())
        .expect("query");
    assert_eq!(returned.header.columns, expected);
}

fn evaluation_fixture_tables() -> (Table, Table, Table, usize, usize) {
    let records = format!(
        "{}/fixtures/evaluation-candidate-records.json",
        env!("CARGO_MANIFEST_DIR")
    );
    opened_evaluation_tables_from_records(&records).expect("evaluation fixture tables")
}

#[test]
fn write_opened_evaluation_bundle_refuses_local_overlay_rows() {
    let (nodes, edges, conflicts, node_count, edge_count) = evaluation_fixture_tables();
    let mut node_rows = table_rows(&nodes);
    let opened = node_rows
        .iter_mut()
        .find(|row| column(row, "kind") == Some(OPENED_EVALUATION_SOURCE_KIND))
        .expect("opened evaluation source row");
    for (name, value) in opened {
        if name == "id" {
            *value = Some("local:zz-dataset-probe".to_owned());
        }
    }
    let out_dir = std::env::temp_dir().join(format!(
        "priora-collect-evaluations-refuse-{}",
        std::process::id()
    ));
    let out_path = out_dir.to_str().expect("temp path");
    let _ = fs::remove_dir_all(&out_dir);
    let poisoned_nodes = Table::from_rows(&node_rows);
    let write_err = write_opened_evaluation_bundle(
        out_path,
        &poisoned_nodes,
        &edges,
        &conflicts,
        node_count,
        edge_count,
    )
    .expect_err("collect-evaluations must refuse local overlay rows before writing");
    assert!(write_err.contains("local:"), "{write_err}");
    assert!(
        !out_dir.exists(),
        "collect-evaluations must not create an output directory when validation fails"
    );
}

#[test]
fn bundle_validation_accepts_recorded_rows_and_rejects_bad_properties() {
    let rows = recorded();
    assert_eq!(
        validate_bundle_rows(&rows.0, &rows.1, &rows.2),
        Vec::<String>::new()
    );
    let mut unknown = rows.clone();
    let evaluation = unknown
        .0
        .iter_mut()
        .find(|row| column(row, "kind") == Some("SimulationEvaluation"))
        .expect("evaluation");
    evaluation.push(("mystery".to_owned(), Some("x".to_owned())));
    let violations = validate_bundle_rows(&unknown.0, &unknown.1, &unknown.2);
    assert!(
        violations
            .iter()
            .any(|line| line.contains("unknown property 'mystery'")),
        "{violations:?}"
    );
    let mut weights = rows;
    weights.0[0].push(("model_weights".to_owned(), Some("x".to_owned())));
    let violations = validate_bundle_rows(&weights.0, &weights.1, &weights.2);
    assert!(
        violations
            .iter()
            .any(|line| line.contains("forbidden video/weights metadata")),
        "{violations:?}"
    );
}

#[test]
fn simulation_evaluation_emits_normalised_license_and_license_raw() {
    let records = load_evaluation_records();
    let record = latchbench_fixture_record(&records);
    let doc = latchbench_document(record).expect("latchbench document");
    let evaluation = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes")
        .iter()
        .find(|node| node.get("kind").and_then(Json::as_str) == Some("SimulationEvaluation"))
        .expect("evaluation node");
    assert_eq!(
        evaluation.get("license").and_then(Json::as_str),
        Some("Apache-2.0")
    );
    assert_eq!(
        evaluation.get("license_raw").and_then(Json::as_str),
        Some("License Apache-2.0.")
    );
}

#[test]
fn evidence_report_includes_recorded_seed_and_score_with_absent_false() {
    let mut rows = recorded();
    let evaluation = rows
        .0
        .iter_mut()
        .find(|row| column(row, "kind") == Some("SimulationEvaluation"))
        .expect("evaluation");
    set(evaluation, "seed", Some("seed-42"));
    set(evaluation, "score", Some("0.87"));
    let bundle = crate::bundle::Bundle {
        snapshot_id: "latchbench-so101".to_owned(),
        nodes: rows.0,
        edges: rows.1,
        conflicts: rows.2,
    };
    let out = super::report::ask_evaluations_report_from_bundle(
        &bundle,
        "gr00t-n1.7-latchbench-finetunes",
        "SO-101",
    )
    .expect("report");
    let doc: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    let linked = &doc["linked_evaluations"][0];
    assert_eq!(linked["seed"], "seed-42");
    assert_eq!(linked["seed_absent"], false);
    assert_eq!(linked["score"], "0.87");
    assert_eq!(linked["score_absent"], false);
}

#[test]
fn evidence_report_handles_partial_seed_present_score_absent() {
    let mut rows = recorded();
    let evaluation = rows
        .0
        .iter_mut()
        .find(|row| column(row, "kind") == Some("SimulationEvaluation"))
        .expect("evaluation");
    set(evaluation, "seed", Some("seed-17"));
    let bundle = crate::bundle::Bundle {
        snapshot_id: "latchbench-so101".to_owned(),
        nodes: rows.0,
        edges: rows.1,
        conflicts: rows.2,
    };
    let out = super::report::ask_evaluations_report_from_bundle(
        &bundle,
        "gr00t-n1.7-latchbench-finetunes",
        "SO-101",
    )
    .expect("report");
    let doc: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    let linked = &doc["linked_evaluations"][0];
    assert_eq!(linked["seed"], "seed-17");
    assert_eq!(linked["seed_absent"], false);
    assert!(linked.get("score").is_none());
    assert_eq!(linked["score_absent"], true);
}
