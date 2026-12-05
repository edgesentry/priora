use std::collections::BTreeMap;
use std::fs;

use relate::Value;

use crate::ask::{compile_intent, load_graph, relate_value, CompiledIntent};
use crate::bundle::{load_bundle, validate_bundle_rows};
use crate::embedded::{
    committed_intent_json, committed_intent_path_label, load_committed_ontology,
};
use crate::front_matter::{clamp_license_raw, normalize_license};
use crate::json::{obj, string_value, text, Json, Parser};
use crate::parquet::{
    conflicts_table, edges_table, nodes_table, table_rows, write_table, Table, TableRow,
};

const RECORD_ID: &str = "latchbench-github";
const RECORD_URL: &str = "https://github.com/UD-Y/latchbench";
const INTENT: &str = "evaluations_on_robot_environment";
const UNLINKED_INTENT: &str = "unlinked_opened_evaluation_sources";
const OPENED_EVALUATION_SOURCE_KIND: &str = "OpenedEvaluationSource";
const GENERIC_SIMULATOR_SOURCE: &str = "so101-bench-github";
const OPENED_EVALUATION_SOURCE_IDS: &[&str] = &[
    "davidlinjiahao-so101-mujoco-pickplace",
    "latchbench-github",
    "lerobot-so101-tabletop-mujoco",
    "nvidia-so101-sim-evaluation",
    "so101-bench-arxiv",
    "so101-bench-github",
    "so101-bench-leaderboard",
    "so101-bench-project",
];

const MODEL_VERSION: &str = "GR00T N1.7 v0 and v1 fine-tunes";
const ENVIRONMENT_VERSION: &str = "IsaacLab-Arena aa36f19 (Isaac Lab submodule bb0c8e1 , Isaac Sim 6.1.0.0) and isaaclab-so101 12a3ecc";
const LICENSE_VALUE: &str = "Apache-2.0";
const METRIC: &str = "telemetry-vs-oracle gap-closure";

// Each emitted edge relation must be justified by every phrase appearing in the record corpus.
const DOCUMENTED_RELATIONSHIPS: &[(&str, &[&str])] = &[
    (
        "evaluated_in",
        &["GR00T N1.7 fine-tunes", "Isaac Lab-Arena benchmark"],
    ),
    ("run_on", &["isaaclab-so101 12a3ecc", "RJ45 insertion"]),
    (
        "describes",
        &["SO-101 RJ45 insertion", "isaaclab-so101 12a3ecc"],
    ),
];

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

fn record_corpus(record: &Json) -> String {
    [
        page_text(record, &["contains"]),
        page_text(record, &["license", "as_on_page"]),
        page_text(
            record,
            &["provenance_fields", "model_version", "as_on_page"],
        ),
        page_text(
            record,
            &[
                "provenance_fields",
                "environment_or_asset_version",
                "as_on_page",
            ],
        ),
    ]
    .join("\n")
}

fn require_stated(corpus: &str, value: &str, cause: &str) -> Result<(), String> {
    require(corpus.contains(value), cause)
}

fn require_documented_relationships(corpus: &str) -> Result<(), String> {
    for (relation, phrases) in DOCUMENTED_RELATIONSHIPS {
        for phrase in *phrases {
            require_stated(
                corpus,
                phrase,
                &format!("does not document the '{relation}' relationship"),
            )?;
        }
    }
    Ok(())
}

fn record_id(record: &Json) -> Result<&str, String> {
    record
        .get("id")
        .and_then(Json::as_str)
        .ok_or_else(|| "error: a record has no string id".to_owned())
}

fn refuse_unmodeled_provenance_flags(record: &Json) -> Result<(), String> {
    refuse_unmodeled_provenance_flags_for(record, RECORD_ID)
}

fn refuse_unmodeled_provenance_flags_for(record: &Json, id: &str) -> Result<(), String> {
    for (name, message) in [
        ("seed", "states a seed, which this collector does not model"),
        (
            "score",
            "states a score, which this collector does not model",
        ),
    ] {
        if matches!(
            field(record, &["provenance_fields", name]).and_then(|field| field.get("present")),
            Some(Json::Bool(true))
        ) {
            return Err(format!("error: {id} {message}"));
        }
    }
    Ok(())
}

fn provenance_flag_present(record: &Json, name: &str) -> bool {
    matches!(
        field(record, &["provenance_fields", name]).and_then(|field| field.get("present")),
        Some(Json::Bool(true))
    )
}

// docs/so101-linkability.md: only sources that version an SO-101 environment or asset count.
fn robot_specific_environment_recorded(record: &Json) -> bool {
    match record.get("id").and_then(Json::as_str) {
        Some(GENERIC_SIMULATOR_SOURCE) => false,
        Some("lerobot-so101-tabletop-mujoco") | Some(RECORD_ID) => true,
        _ => false,
    }
}

pub(crate) fn missing_required_field(record: &Json) -> &'static str {
    if !provenance_flag_present(record, "model_version") {
        "model_version"
    } else if !provenance_flag_present(record, "environment_or_asset_version") {
        "environment_or_asset_version"
    } else if !robot_specific_environment_recorded(record) {
        "robot-specific environment version"
    } else {
        "linkable simulation evaluation"
    }
}

/// Every opened record except the linkable LatchBench source, keyed by record id.
pub fn opened_unlinked_missing_required_fields(
    records_path: &str,
) -> Result<std::collections::BTreeMap<String, &'static str>, String> {
    let raw = fs::read_to_string(records_path)
        .map_err(|error| format!("error: cannot read records '{records_path}': {error}"))?;
    let records = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid records '{records_path}': {error}"))?;
    let list = records
        .get("records")
        .and_then(Json::as_arr)
        .ok_or_else(|| format!("error: records '{records_path}' has no 'records' array"))?;
    let mut out = std::collections::BTreeMap::new();
    for record in list {
        let id = record_id(record)?;
        if id == RECORD_ID {
            continue;
        }
        if !matches!(record.get("opened"), Some(Json::Bool(true))) {
            return Err(format!("error: record '{id}' was not opened"));
        }
        if out
            .insert(id.to_owned(), missing_required_field(record))
            .is_some()
        {
            return Err(format!("error: records list has duplicate id '{id}'"));
        }
    }
    Ok(out)
}

fn opened_source_label(record: &Json) -> String {
    let text = page_text(record, &["contains"]);
    if text.chars().count() <= 120 {
        return text.to_owned();
    }
    let truncated: String = text.chars().take(117).collect();
    format!("{truncated}…")
}

fn opened_source_url(record: &Json) -> Result<String, String> {
    let id = record_id(record)?;
    let url = page_text(record, &["url"]);
    if url.is_empty() {
        return Err(format!("error: {id} has no url"));
    }
    let revision = record.get("pinned_revision").unwrap_or(&Json::Null);
    if matches!(revision, Json::Null) {
        return Ok(url.to_owned());
    }
    let value = field(revision, &["value"])
        .and_then(Json::as_str)
        .unwrap_or("");
    let kind = field(revision, &["kind"])
        .and_then(Json::as_str)
        .unwrap_or("");
    match kind {
        "git_commit" | "huggingface_sha" => Ok(format!("{url}/tree/{value}")),
        "arxiv_version" => Ok(url.to_owned()),
        other => Err(format!(
            "error: {id} pinned_revision.kind '{other}' is not supported for source_url"
        )),
    }
}

fn opened_evaluation_source_node(record: &Json) -> Result<Json, String> {
    let id = record_id(record)?;
    if !matches!(record.get("opened"), Some(Json::Bool(true))) {
        return Err(format!("error: {id} was not opened"));
    }
    refuse_unmodeled_provenance_flags_for(record, id)?;
    let retrieved_at =
        text(record, "retrieved_at", id).map_err(|error| format!("error: {error}"))?;
    let source_url = opened_source_url(record).map_err(|error| format!("error: {id} {error}"))?;
    Ok(node(
        id,
        OPENED_EVALUATION_SOURCE_KIND,
        &opened_source_label(record),
        retrieved_at,
        &source_url,
        vec![
            (
                "missing_required_field",
                string_value(missing_required_field(record)),
            ),
            ("seed", Json::Null),
            ("score", Json::Null),
        ],
    ))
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
    let corpus = record_corpus(record);
    for (value, cause) in [
        (MODEL_VERSION, "does not state the model version verbatim"),
        (
            ENVIRONMENT_VERSION,
            "does not state the environment version verbatim",
        ),
        (LICENSE_VALUE, "does not state Apache-2.0"),
        (METRIC, "does not state the gap-closure metric verbatim"),
    ] {
        require_stated(&corpus, value, cause)?;
    }
    require_documented_relationships(&corpus)?;
    refuse_unmodeled_provenance_flags(record)?;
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
    let raw_license = page_text(record, &["license", "as_on_page"]);
    let license_raw = if raw_license.is_empty() {
        LICENSE_VALUE
    } else {
        raw_license
    };
    let normalized_license = normalize_license(license_raw).unwrap_or(LICENSE_VALUE);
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
                ("model_version", string_value(MODEL_VERSION)),
                ("environment_version", string_value(ENVIRONMENT_VERSION)),
                ("license", string_value(normalized_license)),
                ("license_raw", string_value(&clamp_license_raw(license_raw))),
                ("metric", string_value(METRIC)),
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

fn refuse_invalid_collected_tables(
    place: &str,
    nodes: &[TableRow],
    edges: &[TableRow],
    conflicts: &[TableRow],
) -> Result<(), String> {
    let violations = validate_bundle_rows(nodes, edges, conflicts);
    if violations.is_empty() {
        return Ok(());
    }
    let mut message = format!("error: invalid bundle rows in '{place}'\n");
    for violation in violations {
        message.push_str(&format!("  {violation}\n"));
    }
    Err(message)
}

fn opened_evaluation_tables_from_records(
    records_path: &str,
) -> Result<(Table, Table, Table, usize, usize), String> {
    let raw = fs::read_to_string(records_path)
        .map_err(|error| format!("error: cannot read records '{records_path}': {error}"))?;
    let records = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid records '{records_path}': {error}"))?;
    let list = records
        .get("records")
        .and_then(Json::as_arr)
        .ok_or("error: records file has no 'records' array")?;
    let mut by_id: BTreeMap<&str, &Json> = BTreeMap::new();
    for record in list {
        let id = record_id(record)?;
        if by_id.insert(id, record).is_some() {
            return Err(format!("error: records list has duplicate id '{id}'"));
        }
    }
    for id in OPENED_EVALUATION_SOURCE_IDS {
        by_id
            .get(id)
            .ok_or_else(|| format!("error: records list has no '{id}' record"))?;
    }
    if by_id.len() != OPENED_EVALUATION_SOURCE_IDS.len() {
        return Err(format!(
            "error: records list must contain exactly the {} opened evaluation sources",
            OPENED_EVALUATION_SOURCE_IDS.len()
        ));
    }

    let mut json_nodes = Vec::new();
    let mut json_edges = Vec::new();
    for id in OPENED_EVALUATION_SOURCE_IDS {
        let record = by_id[id];
        if *id == RECORD_ID {
            let doc = latchbench_document(record)?;
            let Json::Obj(fields) = doc else {
                return Err("error: latchbench document has no object root".to_owned());
            };
            for (name, value) in fields {
                match (name.as_str(), value) {
                    ("nodes", Json::Arr(rows)) => json_nodes.extend(rows),
                    ("edges", Json::Arr(rows)) => json_edges.extend(rows),
                    _ => {}
                }
            }
        } else {
            json_nodes.push(opened_evaluation_source_node(record)?);
        }
    }
    let node_count = json_nodes.len();
    let edge_count = json_edges.len();

    let doc = obj(vec![
        ("nodes", Json::Arr(json_nodes)),
        ("edges", Json::Arr(json_edges)),
        ("conflicts", Json::Arr(vec![])),
    ]);
    let nodes = nodes_table(&doc)?;
    let edges = edges_table(&doc)?;
    let conflicts = conflicts_table(&doc)?;
    Ok((nodes, edges, conflicts, node_count, edge_count))
}

fn write_opened_evaluation_bundle(
    out_dir: &str,
    nodes: &Table,
    edges: &Table,
    conflicts: &Table,
    node_count: usize,
    edge_count: usize,
) -> Result<String, String> {
    let node_rows = table_rows(nodes);
    let edge_rows = table_rows(edges);
    let conflict_rows = table_rows(conflicts);
    refuse_invalid_collected_tables(
        "collect-evaluations",
        &node_rows,
        &edge_rows,
        &conflict_rows,
    )?;
    fs::create_dir_all(out_dir)
        .map_err(|error| format!("error: cannot create output directory '{out_dir}': {error}"))?;
    write_table(&format!("{out_dir}/nodes.parquet"), nodes)?;
    write_table(&format!("{out_dir}/edges.parquet"), edges)?;
    write_table(&format!("{out_dir}/conflicts.parquet"), conflicts)?;
    Ok(format!(
        "Collected opened evaluation sources: nodes {node_count}, edges {edge_count}, conflicts 0 -> {out_dir}\n"
    ))
}

pub(crate) fn collect_evaluations(records_path: &str, out_dir: &str) -> Result<String, String> {
    let (nodes, edges, conflicts, node_count, edge_count) =
        opened_evaluation_tables_from_records(records_path)?;
    write_opened_evaluation_bundle(out_dir, &nodes, &edges, &conflicts, node_count, edge_count)
}

pub(crate) struct CompiledUnlinkedEvaluationIntent {
    pub(crate) query: String,
    pub(crate) params: BTreeMap<String, Value>,
}

pub(crate) fn compile_unlinked_opened_evaluation_intent(
) -> Result<CompiledUnlinkedEvaluationIntent, String> {
    let ontology = load_committed_ontology()?;
    let engine = ontographia_core::engine::Engine::new(ontology);
    let path = committed_intent_path_label(UNLINKED_INTENT);
    let raw = committed_intent_json(UNLINKED_INTENT)?;
    let intent: serde_json::Value = serde_json::from_str(raw)
        .map_err(|error| format!("error: invalid intent '{path}': {error}"))?;
    if intent
        .get("start")
        .and_then(|start| start.get("class"))
        .and_then(serde_json::Value::as_str)
        != Some(OPENED_EVALUATION_SOURCE_KIND)
    {
        return Err(format!(
            "error: intent '{path}' does not start on the {OPENED_EVALUATION_SOURCE_KIND} class"
        ));
    }
    let returns = intent
        .get("return")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("error: intent '{path}' names no return columns"))?;
    const RETURN_COLUMNS: [&str; 6] = [
        "id",
        "label",
        "source_url",
        "missing_required_field",
        "seed",
        "score",
    ];
    let aliases: Vec<&str> = returns
        .iter()
        .map(|column| {
            column
                .get("as_name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("error: intent '{path}' return column has no as_name"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if aliases != RETURN_COLUMNS {
        return Err(format!(
            "error: intent '{path}' return aliases must be {RETURN_COLUMNS:?}, got {aliases:?}"
        ));
    }
    let emitted = engine
        .build_from_json(&intent, ontographia_core::emit::Dialect::Cypher25)
        .map_err(|error| format!("error: cannot compile intent '{path}': {error}"))?;
    let params = emitted
        .params
        .iter()
        .map(|(name, value)| relate_value(value).map(|value| (name.clone(), value)))
        .collect::<Result<BTreeMap<String, Value>, String>>()?;
    Ok(CompiledUnlinkedEvaluationIntent {
        query: emitted.query,
        params,
    })
}

fn render_unlinked_sources(snapshot_id: &str, columns: &[String], rows: &[Vec<Value>]) -> String {
    let heading = format!(
        "Unlinked opened evaluation sources (Ontographia intent on Relate, bundle {snapshot_id})"
    );
    if rows.is_empty() {
        return format!("{heading}: none\n");
    }
    let mut out = format!("{heading}:\n");
    for row in rows {
        out.push_str(&format!(
            "  {}  {}\n",
            row_text_by_column(row, columns, "id"),
            row_text_by_column(row, columns, "label")
        ));
        out.push_str(&format!(
            "    source_url: {}\n",
            row_text_by_column(row, columns, "source_url")
        ));
        out.push_str(&format!(
            "    missing_required_field: {}\n",
            row_text_by_column(row, columns, "missing_required_field")
        ));
        for name in ["seed", "score"] {
            out.push_str(&format!("    {name}: {}\n", provenance(row, columns, name)));
        }
    }
    out
}

fn unlinked_answer_rows(
    nodes: &[TableRow],
    edges: &[TableRow],
    snapshot_id: &str,
    intent: &CompiledUnlinkedEvaluationIntent,
) -> Result<String, String> {
    let mut graph = load_graph(nodes, edges)?;
    let returned = graph
        .query_with_params(&intent.query, intent.params.clone())
        .map_err(|error| {
            format!("error: the unlinked opened evaluation intent query failed: {error}")
        })?;
    Ok(render_unlinked_sources(
        snapshot_id,
        &returned.header.columns,
        &returned.rows,
    ))
}

fn bundle_lists_unlinked_sources(nodes: &[TableRow]) -> bool {
    nodes.iter().any(|row| {
        row.iter().any(|(key, value)| {
            key == "kind" && value.as_deref() == Some(OPENED_EVALUATION_SOURCE_KIND)
        })
    })
}

fn row_text_by_column<'a>(row: &'a [Value], columns: &[String], name: &str) -> &'a str {
    let index = columns
        .iter()
        .position(|column| column == name)
        .unwrap_or(columns.len());
    row.get(index).and_then(Value::as_string).unwrap_or("")
}

fn provenance<'a>(row: &'a [Value], columns: &[String], name: &str) -> &'a str {
    match row_text_by_column(row, columns, name) {
        "" => "missing",
        value => value,
    }
}

fn render_answer(
    robot_id: &str,
    snapshot_id: &str,
    columns: &[String],
    rows: &[Vec<Value>],
) -> String {
    let heading = format!(
        "Simulation evaluations linked to {robot_id} (Ontographia intent on Relate, bundle {snapshot_id})"
    );
    if rows.is_empty() {
        return format!("{heading}: none\n");
    }
    let mut out = format!("{heading}:\n");
    for row in rows {
        out.push_str(&format!(
            "  {}  {}\n",
            row_text_by_column(row, columns, "model"),
            row_text_by_column(row, columns, "model_label")
        ));
        out.push_str(&format!(
            "    evaluation: {}\n",
            row_text_by_column(row, columns, "evaluation")
        ));
        out.push_str(&format!(
            "    environment: {}\n",
            row_text_by_column(row, columns, "environment")
        ));
        for name in [
            "model_version",
            "environment_version",
            "license",
            "metric",
            "seed",
            "score",
        ] {
            out.push_str(&format!("    {name}: {}\n", provenance(row, columns, name)));
        }
        out.push_str(&format!(
            "    asserting_source: {}\n",
            row_text_by_column(row, columns, "source")
        ));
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
    Ok(render_answer(
        &intent.robot_id,
        snapshot_id,
        &returned.header.columns,
        &returned.rows,
    ))
}

pub(crate) fn ask_evaluations(bundle_dir: &str) -> Result<String, String> {
    let bundle = load_bundle(bundle_dir)?;
    let intent = compile_intent(INTENT)?;
    let mut out = answer_rows(&bundle.nodes, &bundle.edges, &bundle.snapshot_id, &intent)?;
    if bundle_lists_unlinked_sources(&bundle.nodes) {
        let unlinked = compile_unlinked_opened_evaluation_intent()?;
        out.push_str(&unlinked_answer_rows(
            &bundle.nodes,
            &bundle.edges,
            &bundle.snapshot_id,
            &unlinked,
        )?);
    }
    Ok(out)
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
}
