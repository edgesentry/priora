use std::fs;

use relate::Value;

use crate::ask::{compile_intent, load_graph, CompiledIntent};
use crate::bundle::load_bundle;
use crate::json::{obj, string_value, text, Json, Parser};
use crate::parquet::{conflicts_table, edges_table, nodes_table, write_table, TableRow};

const RECORD_ID: &str = "latchbench-github";
const RECORD_URL: &str = "https://github.com/UD-Y/latchbench";
const INTENT: &str = "evaluations_on_robot_environment";

fn field<'a>(value: &'a Json, path: &[&str]) -> Option<&'a Json> {
    path.iter().try_fold(value, |value, key| value.get(key))
}

fn page_text<'a>(record: &'a Json, path: &[&str]) -> &'a str {
    field(record, path).and_then(Json::as_str).unwrap_or("")
}

fn require(condition: bool, cause: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(format!("error: {RECORD_ID} {cause}"))
    }
}

fn checked_source(record: &Json) -> Result<(&str, String), String> {
    require(
        matches!(record.get("opened"), Some(Json::Bool(true))),
        "was not opened",
    )?;
    let url = page_text(record, &["url"]);
    require(url == RECORD_URL, "has an unexpected url")?;
    let revision = page_text(record, &["pinned_revision", "value"]);
    require(
        revision.len() == 40
            && revision
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "has no 40-character lowercase hex pinned revision",
    )?;
    require(
        page_text(
            record,
            &["provenance_fields", "model_version", "as_on_page"],
        )
        .contains("GR00T N1.7"),
        "does not state GR00T N1.7",
    )?;
    let environment = page_text(
        record,
        &[
            "provenance_fields",
            "environment_or_asset_version",
            "as_on_page",
        ],
    );
    require(
        environment.contains("isaaclab-so101 12a3ecc")
            && environment.contains("IsaacLab-Arena aa36f19"),
        "does not state both pinned environment versions",
    )?;
    require(
        page_text(record, &["license", "as_on_page"]).contains("Apache-2.0"),
        "does not state Apache-2.0",
    )?;
    require(
        page_text(record, &["contains"]).contains("gap-closure metric"),
        "does not state the gap-closure metric",
    )?;
    // A stated seed is outside this increment; never discard or invent one.
    require(
        matches!(
            field(record, &["provenance_fields", "seed"]).and_then(|seed| seed.get("present")),
            Some(Json::Bool(false))
        ),
        "states a seed, which this collector does not model",
    )?;
    let retrieved_at = text(record, "retrieved_at", "latchbench-github record")
        .map_err(|error| format!("error: {error}"))?;
    Ok((retrieved_at, format!("{url}/tree/{revision}")))
}

fn node(
    id: &str,
    kind: &str,
    label: &str,
    retrieved_at: &str,
    source: &str,
    extra: Vec<(&str, Json)>,
) -> Json {
    let mut fields = vec![
        ("id", string_value(id)),
        ("kind", string_value(kind)),
        ("label", string_value(label)),
        ("source_url", string_value(source)),
        ("retrieved_at", string_value(retrieved_at)),
    ];
    fields.extend(extra);
    obj(fields)
}

fn edge(from: &str, to: &str, relation: &str, source: &str) -> Json {
    obj(vec![
        ("from", string_value(from)),
        ("to", string_value(to)),
        ("relation", string_value(relation)),
        ("asserting_source", string_value(source)),
    ])
}

fn latchbench_document(record: &Json) -> Result<Json, String> {
    let (retrieved, source) = checked_source(record)?;
    let model = "gr00t-n1.7-latchbench-finetunes";
    let evaluation = "latchbench-so101-rj45-insertion";
    let environment = "isaaclab-so101";
    let nodes = vec![
        node("SO-101", "Robot", "SO-101", retrieved, &source, vec![]),
        node(
            model,
            "Model",
            "GR00T N1.7 fine-tunes v0 and v1 (LatchBench README)",
            retrieved,
            &source,
            vec![],
        ),
        node(
            environment,
            "SimulationAsset",
            "isaaclab-so101 12a3ecc (IsaacLab-Arena aa36f19)",
            retrieved,
            &source,
            vec![("format", string_value("Isaac Lab environment"))],
        ),
        node(
            evaluation,
            "SimulationEvaluation",
            "LatchBench SO-101 RJ45 insertion (Isaac Lab-Arena)",
            retrieved,
            &source,
            vec![
                (
                    "model_version",
                    string_value("GR00T N1.7 (v0 and v1 fine-tunes)"),
                ),
                (
                    "environment_version",
                    string_value("isaaclab-so101 12a3ecc; IsaacLab-Arena aa36f19"),
                ),
                ("license", string_value("Apache-2.0")),
                ("metric", string_value("telemetry-vs-oracle gap-closure")),
                ("score", Json::Null),
                ("seed", Json::Null),
            ],
        ),
    ];
    let edges = vec![
        edge(model, evaluation, "evaluated_in", &source),
        edge(evaluation, environment, "run_on", &source),
        edge(environment, "SO-101", "describes", &source),
    ];
    Ok(obj(vec![
        ("nodes", Json::Arr(nodes)),
        ("edges", Json::Arr(edges)),
        ("conflicts", Json::Arr(vec![])),
    ]))
}

pub(crate) fn collect_latchbench(records_path: &str, out_dir: &str) -> Result<String, String> {
    let raw = fs::read_to_string(records_path)
        .map_err(|error| format!("error: cannot read records '{records_path}': {error}"))?;
    let records = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid records '{records_path}': {error}"))?;
    let record = records
        .get("records")
        .and_then(Json::as_arr)
        .ok_or("error: records file has no 'records' array")?
        .iter()
        .find(|record| record.get("id").and_then(Json::as_str) == Some(RECORD_ID))
        .ok_or("error: records list has no 'latchbench-github' record")?;
    let doc = latchbench_document(record)?;
    let nodes = nodes_table(&doc)?;
    let edges = edges_table(&doc)?;
    let conflicts = conflicts_table(&doc)?;

    fs::create_dir_all(out_dir)
        .map_err(|error| format!("error: cannot create output directory '{out_dir}': {error}"))?;
    write_table(&format!("{out_dir}/nodes.parquet"), &nodes)?;
    write_table(&format!("{out_dir}/edges.parquet"), &edges)?;
    write_table(&format!("{out_dir}/conflicts.parquet"), &conflicts)?;
    Ok(format!(
        "Collected latchbench-github: nodes 4, edges 3, conflicts 0 -> {out_dir}\n"
    ))
}

fn value(row: &[Value], index: usize) -> &str {
    row.get(index).and_then(Value::as_string).unwrap_or("")
}

fn provenance(row: &[Value], index: usize) -> &str {
    match value(row, index) {
        "" => "missing",
        value => value,
    }
}

fn render_answer(robot_id: &str, snapshot_id: &str, rows: &[Vec<Value>]) -> String {
    let heading = format!(
        "Simulation evaluations linked to {robot_id} (Ontographia intent on Relate, bundle {snapshot_id})"
    );
    if rows.is_empty() {
        return format!("{heading}: none\n");
    }
    let mut out = format!("{heading}:\n");
    for row in rows {
        out.push_str(&format!("  {}  {}\n", value(row, 0), value(row, 1)));
        out.push_str(&format!("    evaluation: {}\n", value(row, 2)));
        out.push_str(&format!("    environment: {}\n", value(row, 9)));
        for (name, index) in [
            ("model_version", 3),
            ("environment_version", 4),
            ("license", 5),
            ("metric", 7),
            ("seed", 6),
            ("score", 8),
        ] {
            out.push_str(&format!("    {name}: {}\n", provenance(row, index)));
        }
        out.push_str(&format!("    asserting_source: {}\n", value(row, 10)));
    }
    out
}

// The answer core reads provenance only from the intent's returned columns.
fn answer_rows(
    nodes: &[TableRow],
    edges: &[TableRow],
    snapshot_id: &str,
    intent: &CompiledIntent,
) -> Result<String, String> {
    let mut graph = load_graph(nodes, edges)?;
    let returned = graph
        .query_with_params(&intent.query, intent.params.clone())
        .map_err(|error| format!("error: the evaluation intent query failed: {error}"))?;
    Ok(render_answer(&intent.robot_id, snapshot_id, &returned.rows))
}

pub(crate) fn ask_evaluations(bundle_dir: &str) -> Result<String, String> {
    let bundle = load_bundle(bundle_dir)?;
    let intent = compile_intent(INTENT)?;
    answer_rows(&bundle.nodes, &bundle.edges, &bundle.snapshot_id, &intent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::validate_bundle_rows;
    use crate::parquet::read_table;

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
            out.matches("    model_version: GR00T N1.7 (v0 and v1 fine-tunes)\n")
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
    fn compiled_evaluation_intent_matches_its_golden() {
        let intent = compile_intent(INTENT).expect("compiled intent");
        let golden: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/intents/evaluations_on_robot_environment.compiled.json"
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
}
