use std::collections::BTreeMap;
use std::fs;

use crate::bundle::validate_bundle_rows;
use crate::front_matter::{clamp_license_raw, normalize_license};
use crate::json::{obj, string_value, text, Json, Parser};
use crate::parquet::{
    conflicts_table, edges_table, nodes_table, table_rows, write_table, Table, TableRow,
};

use super::OPENED_EVALUATION_SOURCE_KIND;

pub(super) const RECORD_ID: &str = "latchbench-github";
const RECORD_URL: &str = "https://github.com/UD-Y/latchbench";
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

pub(super) const MODEL_VERSION: &str = "GR00T N1.7 v0 and v1 fine-tunes";
const ENVIRONMENT_VERSION: &str = "IsaacLab-Arena aa36f19 (Isaac Lab submodule bb0c8e1 , Isaac Sim 6.1.0.0) and isaaclab-so101 12a3ecc";
const LICENSE_VALUE: &str = "Apache-2.0";
const METRIC: &str = "telemetry-vs-oracle gap-closure";

// Each emitted edge relation must be justified by every phrase appearing in the record corpus.
pub(super) const DOCUMENTED_RELATIONSHIPS: &[(&str, &[&str])] = &[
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

pub(super) fn record_corpus(record: &Json) -> String {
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

fn edge(from: &str, to: &str, relation: &str, source: &str, retrieved_at: &str) -> Json {
    obj(vec![
        ("from", string_value(from)),
        ("to", string_value(to)),
        ("relation", string_value(relation)),
        ("asserting_source", string_value(source)),
        ("retrieved_at", string_value(retrieved_at)),
    ])
}

pub(super) fn latchbench_document(record: &Json) -> Result<Json, String> {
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
        edge(model, evaluation, "evaluated_in", &source, retrieved),
        edge(evaluation, environment, "run_on", &source, retrieved),
        edge(environment, "SO-101", "describes", &source, retrieved),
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

pub(super) fn opened_evaluation_tables_from_records(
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

pub(super) fn write_opened_evaluation_bundle(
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
