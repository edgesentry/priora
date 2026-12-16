//! Public real-hardware validation ingest and pre-design answers (Epic E3 / issue #64).
//!
//! ## Stable graph kinds (for downstream bundles such as preflight)
//!
//! - `RealHardwareValidation` — a source-asserted real-hardware validation row.
//! - `RealHardwareValidationAbsence` — explicit record that no opened source in the run
//!   asserts a linkable validation (checked source count and statement are on the node).
//! - `OpenedHardwareValidationSource` — an opened candidate page with no linkable validation.
//!
//! ## `RealHardwareValidation` properties
//!
//! Shared node fields: `id`, `label`, `source_url`, `retrieved_at`, `license`, `license_raw`.
//! Validation provenance (absent values stay null in Parquet): `model_version`,
//! `hardware_version`, `seed`, `metric`, `score`.
//!
//! ## Relationships (each carries `asserting_source` and `retrieved_at`)
//!
//! - `validated_in`: `Model` → `RealHardwareValidation`
//! - `performed_on`: `RealHardwareValidation` → `Robot`
//! - `documents_absence_for`: `RealHardwareValidationAbsence` → `Robot`

use std::collections::BTreeMap;
use std::fs;

use relate::Value;

use crate::ask::{compile_intent, load_graph, relate_value};
use crate::bundle::{load_bundle, validate_bundle_rows};
use crate::embedded::{
    committed_intent_json, committed_intent_path_label, load_committed_ontology,
};
use crate::front_matter::{clamp_license_raw, normalize_license};
use crate::json::{obj, string_value, text, Json, Parser};
use crate::parquet::{
    conflicts_table, edges_table, nodes_table, table_rows, write_table, Table, TableRow,
};

/// Ontographia class name for a linked real-hardware validation node.
pub const REAL_HARDWARE_VALIDATION_KIND: &str = "RealHardwareValidation";
/// Ontographia class name for the explicit absence node when nothing in the run links.
pub const REAL_HARDWARE_VALIDATION_ABSENCE_KIND: &str = "RealHardwareValidationAbsence";
/// Ontographia class name for an opened page that does not assert a linkable validation.
pub const OPENED_HARDWARE_VALIDATION_SOURCE_KIND: &str = "OpenedHardwareValidationSource";

const HARDWARE_INTENT: &str = "hardware_validations_on_robot";
const ABSENCE_INTENT: &str = "real_hardware_validation_absence_on_robot";
const UNLINKED_INTENT: &str = "unlinked_opened_hardware_validation_sources";
const ROBOT_ID: &str = "SO-101";

/// Public URL for the committed evaluation-candidate records fixture (main branch path).
pub const RECORDED_RUN_SOURCE: &str = concat!(
    "https://github.com/edgesentry/priora/blob/main/",
    "fixtures/evaluation-candidate-records.json"
);

const OPENED_HARDWARE_VALIDATION_SOURCE_IDS: &[&str] = &[
    "davidlinjiahao-so101-mujoco-pickplace",
    "latchbench-github",
    "lerobot-so101-tabletop-mujoco",
    "nvidia-so101-sim-evaluation",
    "so101-bench-arxiv",
    "so101-bench-github",
    "so101-bench-leaderboard",
    "so101-bench-project",
];

const ABSENCE_ID: &str = "so101-real-hardware-validation-absence";
const ABSENCE_LABEL: &str =
    "No opened public source in the recorded run asserts a linkable real-hardware validation";
const ABSENCE_STATEMENT: &str = "Checked eight opened public evaluation-candidate pages; none asserts both a model version and a robot-specific hardware version for a real-hardware validation result.";

const RECORDED_CHECKED_SOURCE_COUNT: &str = "8";

fn field<'a>(value: &'a Json, path: &[&str]) -> Option<&'a Json> {
    path.iter().try_fold(value, |value, key| value.get(key))
}

fn page_text<'a>(record: &'a Json, path: &[&str]) -> &'a str {
    field(record, path).and_then(Json::as_str).unwrap_or("")
}

fn provenance_flag_present(record: &Json, name: &str) -> bool {
    matches!(
        field(record, &["provenance_fields", name]).and_then(|field| field.get("present")),
        Some(Json::Bool(true))
    )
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
            &["provenance_fields", "hardware_version", "as_on_page"],
        ),
        page_text(
            record,
            &[
                "provenance_fields",
                "real_hardware_validation_result",
                "as_on_page",
            ],
        ),
    ]
    .join("\n")
}

fn record_id(record: &Json) -> Result<&str, String> {
    record
        .get("id")
        .and_then(Json::as_str)
        .ok_or_else(|| "error: a record has no string id".to_owned())
}

fn require(condition: bool, id: &str, cause: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(format!("error: {id} {cause}"))
    }
}

fn refuse_unmodeled_provenance_flags(record: &Json, id: &str) -> Result<(), String> {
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

/// Simulation-only pages version MuJoCo or Isaac assets, not physical hardware revisions.
fn robot_specific_hardware_recorded(record: &Json) -> bool {
    if !provenance_flag_present(record, "hardware_version") {
        return false;
    }
    let corpus = record_corpus(record).to_ascii_lowercase();
    let id = record.get("id").and_then(Json::as_str).unwrap_or("");
    if id == "lerobot-so101-tabletop-mujoco"
        || id == "davidlinjiahao-so101-mujoco-pickplace"
        || id == "latchbench-github"
    {
        return false;
    }
    let anti_sim = [
        "mujoco simulation",
        "in simulation",
        "isaac lab",
        "isaac sim",
    ];
    if anti_sim.iter().any(|needle| corpus.contains(needle)) {
        return false;
    }
    corpus.contains("follower") || corpus.contains("so-arm") || corpus.contains("hardware")
}

fn asserts_linkable_real_hardware_validation(record: &Json) -> bool {
    provenance_flag_present(record, "real_hardware_validation_result")
        && provenance_flag_present(record, "model_version")
        && robot_specific_hardware_recorded(record)
}

pub(crate) fn missing_hardware_link_field(record: &Json) -> &'static str {
    if !provenance_flag_present(record, "real_hardware_validation_result") {
        "real_hardware_validation_result"
    } else if !provenance_flag_present(record, "model_version") {
        "model_version"
    } else if !provenance_flag_present(record, "hardware_version") {
        "hardware_version"
    } else if !robot_specific_hardware_recorded(record) {
        "robot-specific hardware version"
    } else {
        "linkable real-hardware validation"
    }
}

pub fn opened_hardware_unlinked_missing_required_fields(
    records_path: &str,
) -> Result<BTreeMap<String, &'static str>, String> {
    let raw = fs::read_to_string(records_path)
        .map_err(|error| format!("error: cannot read records '{records_path}': {error}"))?;
    let records = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid records '{records_path}': {error}"))?;
    let list = records
        .get("records")
        .and_then(Json::as_arr)
        .ok_or_else(|| format!("error: records '{records_path}' has no 'records' array"))?;
    let mut out = BTreeMap::new();
    for record in list {
        let id = record_id(record)?;
        if !OPENED_HARDWARE_VALIDATION_SOURCE_IDS.contains(&id) {
            continue;
        }
        if !matches!(record.get("opened"), Some(Json::Bool(true))) {
            return Err(format!("error: record '{id}' was not opened"));
        }
        if asserts_linkable_real_hardware_validation(record) {
            continue;
        }
        if out
            .insert(id.to_owned(), missing_hardware_link_field(record))
            .is_some()
        {
            return Err(format!("error: records list has duplicate id '{id}'"));
        }
    }
    for id in OPENED_HARDWARE_VALIDATION_SOURCE_IDS {
        if !out.contains_key(*id) && !linkable_record_in_list(list, id) {
            return Err(format!("error: records list has no opened record '{id}'"));
        }
    }
    Ok(out)
}

fn linkable_record_in_list(list: &[Json], id: &str) -> bool {
    list.iter()
        .find(|record| record.get("id").and_then(Json::as_str) == Some(id))
        .is_some_and(asserts_linkable_real_hardware_validation)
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

fn opened_hardware_validation_source_node(record: &Json) -> Result<Json, String> {
    let id = record_id(record)?;
    if !matches!(record.get("opened"), Some(Json::Bool(true))) {
        return Err(format!("error: {id} was not opened"));
    }
    refuse_unmodeled_provenance_flags(record, id)?;
    let retrieved_at =
        text(record, "retrieved_at", id).map_err(|error| format!("error: {error}"))?;
    let source_url = opened_source_url(record).map_err(|error| format!("error: {id} {error}"))?;
    Ok(node(
        id,
        OPENED_HARDWARE_VALIDATION_SOURCE_KIND,
        &opened_source_label(record),
        retrieved_at,
        &source_url,
        vec![
            (
                "missing_required_field",
                string_value(missing_hardware_link_field(record)),
            ),
            ("seed", Json::Null),
            ("score", Json::Null),
        ],
    ))
}

fn require_stated(corpus: &str, value: &str, id: &str, cause: &str) -> Result<(), String> {
    require(corpus.contains(value), id, cause)
}

fn validation_document(record: &Json) -> Result<Json, String> {
    let id = record_id(record)?;
    require(
        asserts_linkable_real_hardware_validation(record),
        id,
        "is not a linkable real-hardware validation source",
    )?;
    let corpus = record_corpus(record);
    let model_version = page_text(
        record,
        &["provenance_fields", "model_version", "as_on_page"],
    );
    let hardware_version = page_text(
        record,
        &["provenance_fields", "hardware_version", "as_on_page"],
    );
    let license = page_text(record, &["license", "as_on_page"]);
    require(
        !model_version.is_empty(),
        id,
        "has no model_version as_on_page text",
    )?;
    require(
        !hardware_version.is_empty(),
        id,
        "has no hardware_version as_on_page text",
    )?;
    require_stated(
        &corpus,
        model_version,
        id,
        "does not state the model version verbatim",
    )?;
    require_stated(
        &corpus,
        hardware_version,
        id,
        "does not state the hardware version verbatim",
    )?;
    if provenance_flag_present(record, "license") && !license.is_empty() {
        require_stated(&corpus, license, id, "does not state the license verbatim")?;
    }
    refuse_unmodeled_provenance_flags(record, id)?;
    let retrieved_at =
        text(record, "retrieved_at", id).map_err(|error| format!("error: {error}"))?;
    let source_url = opened_source_url(record)?;
    let validation_id = format!("{id}-real-hardware-validation");
    let model_id = format!("{id}-model");
    let validation_label = page_text(
        record,
        &[
            "provenance_fields",
            "real_hardware_validation_result",
            "as_on_page",
        ],
    );
    let nodes = vec![
        node(
            ROBOT_ID,
            "Robot",
            "SO-101",
            retrieved_at,
            &source_url,
            vec![],
        ),
        node(
            &model_id,
            "Model",
            model_version,
            retrieved_at,
            &source_url,
            vec![],
        ),
        node(
            &validation_id,
            REAL_HARDWARE_VALIDATION_KIND,
            validation_label,
            retrieved_at,
            &source_url,
            vec![
                ("model_version", string_value(model_version)),
                ("hardware_version", string_value(hardware_version)),
                (
                    "license",
                    if license.is_empty() {
                        Json::Null
                    } else if let Some(normalized) = normalize_license(license) {
                        string_value(normalized)
                    } else {
                        Json::Null
                    },
                ),
                (
                    "license_raw",
                    if license.is_empty() {
                        Json::Null
                    } else {
                        string_value(&clamp_license_raw(license))
                    },
                ),
                ("metric", Json::Null),
                ("score", Json::Null),
                ("seed", Json::Null),
            ],
        ),
    ];
    let edges = vec![
        edge(
            &model_id,
            &validation_id,
            "validated_in",
            &source_url,
            retrieved_at,
        ),
        edge(
            &validation_id,
            ROBOT_ID,
            "performed_on",
            &source_url,
            retrieved_at,
        ),
    ];
    Ok(obj(vec![
        ("nodes", Json::Arr(nodes)),
        ("edges", Json::Arr(edges)),
        ("conflicts", Json::Arr(vec![])),
    ]))
}

fn absence_document(retrieved_at: &str) -> Json {
    let nodes = vec![
        node(
            ROBOT_ID,
            "Robot",
            "SO-101",
            retrieved_at,
            RECORDED_RUN_SOURCE,
            vec![],
        ),
        node(
            ABSENCE_ID,
            REAL_HARDWARE_VALIDATION_ABSENCE_KIND,
            ABSENCE_LABEL,
            retrieved_at,
            RECORDED_RUN_SOURCE,
            vec![
                ("statement", string_value(ABSENCE_STATEMENT)),
                (
                    "checked_source_count",
                    string_value(RECORDED_CHECKED_SOURCE_COUNT),
                ),
            ],
        ),
    ];
    let edges = vec![edge(
        ABSENCE_ID,
        ROBOT_ID,
        "documents_absence_for",
        RECORDED_RUN_SOURCE,
        retrieved_at,
    )];
    obj(vec![
        ("nodes", Json::Arr(nodes)),
        ("edges", Json::Arr(edges)),
        ("conflicts", Json::Arr(vec![])),
    ])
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

fn hardware_validation_tables_from_records(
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
    for id in OPENED_HARDWARE_VALIDATION_SOURCE_IDS {
        by_id
            .get(id)
            .ok_or_else(|| format!("error: records list has no '{id}' record"))?;
    }

    let mut json_nodes = Vec::new();
    let mut json_edges = Vec::new();
    let mut any_linkable = false;
    let mut latest_retrieved = "1970-01-01T00:00:00Z";
    for id in OPENED_HARDWARE_VALIDATION_SOURCE_IDS {
        let record = by_id[id];
        if asserts_linkable_real_hardware_validation(record) {
            any_linkable = true;
            let doc = validation_document(record)?;
            let Json::Obj(fields) = doc else {
                return Err("error: validation document has no object root".to_owned());
            };
            for (name, value) in fields {
                match (name.as_str(), value) {
                    ("nodes", Json::Arr(rows)) => json_nodes.extend(rows),
                    ("edges", Json::Arr(rows)) => json_edges.extend(rows),
                    _ => {}
                }
            }
        } else {
            json_nodes.push(opened_hardware_validation_source_node(record)?);
        }
        let retrieved = page_text(record, &["retrieved_at"]);
        if !retrieved.is_empty() && retrieved > latest_retrieved {
            latest_retrieved = retrieved;
        }
    }
    if !any_linkable {
        let doc = absence_document(latest_retrieved);
        let Json::Obj(fields) = doc else {
            return Err("error: absence document has no object root".to_owned());
        };
        for (name, value) in fields {
            match (name.as_str(), value) {
                ("nodes", Json::Arr(rows)) => json_nodes.extend(rows),
                ("edges", Json::Arr(rows)) => json_edges.extend(rows),
                _ => {}
            }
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

fn write_hardware_validation_bundle(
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
        "collect-hardware-validations",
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
        "Collected opened hardware validation sources: nodes {node_count}, edges {edge_count}, conflicts 0 -> {out_dir}\n"
    ))
}

pub(crate) fn collect_hardware_validations(
    records_path: &str,
    out_dir: &str,
) -> Result<String, String> {
    let (nodes, edges, conflicts, node_count, edge_count) =
        hardware_validation_tables_from_records(records_path)?;
    write_hardware_validation_bundle(out_dir, &nodes, &edges, &conflicts, node_count, edge_count)
}

pub(crate) struct CompiledUnlinkedHardwareIntent {
    pub(crate) query: String,
    pub(crate) params: BTreeMap<String, Value>,
}

pub(crate) fn compile_unlinked_opened_hardware_validation_intent(
) -> Result<CompiledUnlinkedHardwareIntent, String> {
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
        != Some(OPENED_HARDWARE_VALIDATION_SOURCE_KIND)
    {
        return Err(format!(
            "error: intent '{path}' does not start on the {OPENED_HARDWARE_VALIDATION_SOURCE_KIND} class"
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
    Ok(CompiledUnlinkedHardwareIntent {
        query: emitted.query,
        params,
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

fn render_hardware_answer(snapshot_id: &str, columns: &[String], rows: &[Vec<Value>]) -> String {
    let heading = format!(
        "Real-hardware validations linked to SO-101 (Ontographia intent on Relate, bundle {snapshot_id})"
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
            "    validation: {}\n",
            row_text_by_column(row, columns, "validation")
        ));
        for name in [
            "model_version",
            "hardware_version",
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

fn render_absence(snapshot_id: &str, columns: &[String], rows: &[Vec<Value>]) -> String {
    let heading = format!(
        "Real-hardware validation absence (Ontographia intent on Relate, bundle {snapshot_id})"
    );
    if rows.is_empty() {
        return format!("{heading}: not recorded\n");
    }
    let mut out = format!("{heading}:\n");
    for row in rows {
        out.push_str(&format!(
            "  {}  {}\n",
            row_text_by_column(row, columns, "id"),
            row_text_by_column(row, columns, "label")
        ));
        out.push_str(&format!(
            "    statement: {}\n",
            row_text_by_column(row, columns, "statement")
        ));
        out.push_str(&format!(
            "    checked_source_count: {}\n",
            row_text_by_column(row, columns, "checked_source_count")
        ));
        out.push_str(&format!(
            "    asserting_source: {}\n",
            row_text_by_column(row, columns, "source")
        ));
    }
    out
}

fn render_unlinked_hardware(snapshot_id: &str, columns: &[String], rows: &[Vec<Value>]) -> String {
    let heading = format!(
        "Unlinked opened hardware validation sources (Ontographia intent on Relate, bundle {snapshot_id})"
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

fn bundle_lists_opened_hardware_sources(nodes: &[TableRow]) -> bool {
    nodes.iter().any(|row| {
        row.iter().any(|(key, value)| {
            key == "kind" && value.as_deref() == Some(OPENED_HARDWARE_VALIDATION_SOURCE_KIND)
        })
    })
}

fn bundle_lists_absence(nodes: &[TableRow]) -> bool {
    nodes.iter().any(|row| {
        row.iter().any(|(key, value)| {
            key == "kind" && value.as_deref() == Some(REAL_HARDWARE_VALIDATION_ABSENCE_KIND)
        })
    })
}

pub(crate) fn ask_hardware_validations(bundle_dir: &str) -> Result<String, String> {
    let bundle = load_bundle(bundle_dir)?;
    let linked = compile_intent(HARDWARE_INTENT)?;
    let mut graph = load_graph(&bundle.nodes, &bundle.edges)?;
    let returned = graph
        .query_with_params(&linked.query, linked.params.clone())
        .map_err(|error| format!("error: the hardware validation intent query failed: {error}"))?;
    let mut out = render_hardware_answer(
        &bundle.snapshot_id,
        &returned.header.columns,
        &returned.rows,
    );
    if bundle_lists_absence(&bundle.nodes) {
        let absence = compile_intent(ABSENCE_INTENT)?;
        let returned = graph
            .query_with_params(&absence.query, absence.params.clone())
            .map_err(|error| {
                format!("error: the hardware validation absence intent query failed: {error}")
            })?;
        out.push_str(&render_absence(
            &bundle.snapshot_id,
            &returned.header.columns,
            &returned.rows,
        ));
    }
    if bundle_lists_opened_hardware_sources(&bundle.nodes) {
        let unlinked = compile_unlinked_opened_hardware_validation_intent()?;
        let returned = graph
            .query_with_params(&unlinked.query, unlinked.params.clone())
            .map_err(|error| {
                format!("error: the unlinked hardware validation intent query failed: {error}")
            })?;
        out.push_str(&render_unlinked_hardware(
            &bundle.snapshot_id,
            &returned.header.columns,
            &returned.rows,
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parquet::read_table;

    type Rows = (Vec<TableRow>, Vec<TableRow>, Vec<TableRow>);

    fn column<'a>(row: &'a TableRow, name: &str) -> Option<&'a str> {
        row.iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.as_deref())
    }

    fn recorded() -> Rows {
        let dir = format!(
            "{}/fixtures/bundles/so101-hardware-validations",
            env!("CARGO_MANIFEST_DIR")
        );
        let read = |name| read_table(&format!("{dir}/{name}.parquet")).expect("recorded table");
        (read("nodes"), read("edges"), read("conflicts"))
    }

    #[test]
    fn collector_emits_explicit_absence_for_recorded_eight_sources() {
        let records = format!(
            "{}/fixtures/evaluation-candidate-records.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let (nodes, edges, _, node_count, edge_count) =
            hardware_validation_tables_from_records(&records).expect("tables");
        assert_eq!(node_count, 10);
        assert_eq!(edge_count, 1);
        let node_rows = table_rows(&nodes);
        assert!(
            node_rows
                .iter()
                .any(|row| column(row, "kind") == Some(REAL_HARDWARE_VALIDATION_ABSENCE_KIND)),
            "absence node missing"
        );
        assert!(
            !node_rows
                .iter()
                .any(|row| column(row, "kind") == Some(REAL_HARDWARE_VALIDATION_KIND)),
            "must not invent a validation"
        );
        assert_eq!(
            node_rows
                .iter()
                .filter(|row| {
                    column(row, "kind") == Some(OPENED_HARDWARE_VALIDATION_SOURCE_KIND)
                })
                .count(),
            8
        );
        let edge_rows = table_rows(&edges);
        assert!(
            edge_rows
                .iter()
                .any(|row| column(row, "relation") == Some("documents_absence_for")),
            "absence edge missing"
        );
    }

    #[test]
    fn collector_refuses_invented_validation_without_robot_hardware_version() {
        let raw = fs::read_to_string(format!(
            "{}/fixtures/evaluation-candidate-records.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("records");
        let start = raw
            .find("\"id\": \"latchbench-github\"")
            .expect("latchbench record");
        let end = start + raw[start..].find("\n    }").expect("record end");
        let edited = format!(
            "{}{}{}",
            &raw[..start],
            raw[start..end].replace(
                "\"real_hardware_validation_result\": {\n          \"present\": false\n        }",
                "\"real_hardware_validation_result\": {\n          \"present\": true,\n          \"as_on_page\": \"GR00T N1.7 fine-tunes evaluated on real SO-101 hardware in Isaac Lab simulation\"\n        }",
            ),
            &raw[end..]
        );
        let path =
            std::env::temp_dir().join(format!("priora-hardware-records-{}", std::process::id()));
        fs::write(&path, &edited).expect("write");
        let path = path.to_str().expect("path");
        let (nodes, _, _, _, _) = hardware_validation_tables_from_records(path).expect("tables");
        let node_rows = table_rows(&nodes);
        assert!(
            !node_rows
                .iter()
                .any(|row| column(row, "kind") == Some(REAL_HARDWARE_VALIDATION_KIND)),
            "must not link without robot-specific hardware version"
        );
    }

    #[test]
    fn compiled_unlinked_hardware_intent_matches_its_golden() {
        let intent =
            compile_unlinked_opened_hardware_validation_intent().expect("compiled unlinked intent");
        let golden: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/golden/intents/unlinked_opened_hardware_validation_sources.compiled.json"
        )))
        .expect("compiled golden");
        assert_eq!(
            intent.query,
            golden["query"].as_str().expect("golden query")
        );
    }

    #[test]
    fn compiled_hardware_validation_intent_matches_its_golden() {
        let intent = compile_intent(HARDWARE_INTENT).expect("compiled intent");
        let golden: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/golden/intents/hardware_validations_on_robot.compiled.json"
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
    }

    #[test]
    fn compiled_absence_intent_matches_its_golden() {
        let intent = compile_intent(ABSENCE_INTENT).expect("compiled intent");
        let golden: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/golden/intents/real_hardware_validation_absence_on_robot.compiled.json"
        )))
        .expect("compiled golden");
        assert_eq!(
            intent.query,
            golden["query"].as_str().expect("golden query")
        );
    }

    #[test]
    fn recorded_bundle_passes_schema_validation() {
        let rows = recorded();
        assert_eq!(
            validate_bundle_rows(&rows.0, &rows.1, &rows.2),
            Vec::<String>::new()
        );
    }

    const RECORDS_FIXTURE_REL: &str = "fixtures/evaluation-candidate-records.json";

    fn linkable_leaderboard_records_json() -> String {
        let raw = fs::read_to_string(format!(
            "{}/{RECORDS_FIXTURE_REL}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("records fixture");
        let start = raw
            .find("\"id\": \"so101-bench-leaderboard\"")
            .expect("leaderboard record");
        let end = start + raw[start..].find("\n    }").expect("record end");
        let linkable = r#"      "id": "so101-bench-leaderboard",
      "url": "https://so101-bench.github.io/leaderboard/",
      "opened": true,
      "http_status": 200,
      "retrieved_at": "2026-12-02T09:50:16Z",
      "effective_url": "https://so101-bench.github.io/leaderboard/",
      "pinned_revision": null,
      "contains": "Leaderboard page documenting a real-hardware pick-and-place validation on an SO-101 follower arm hardware revision 2.1 using policy checkpoint act-so101-v3.",
      "license": { "present": true, "as_on_page": "Apache-2.0" },
      "provenance_fields": {
        "model_version": {
          "present": true,
          "as_on_page": "act-so101-v3 checkpoint"
        },
        "environment_or_asset_version": { "present": false },
        "hardware_version": {
          "present": true,
          "as_on_page": "SO-101 follower arm hardware revision 2.1"
        },
        "real_hardware_validation_result": {
          "present": true,
          "as_on_page": "real-hardware pick-and-place validation on SO-101 follower arm"
        },
        "seed": { "present": false },
        "license": { "present": true, "as_on_page": "Apache-2.0" }
      }"#;
        format!("{}{}{}", &raw[..start], linkable, &raw[end..])
    }

    #[test]
    fn recorded_run_source_matches_committed_evaluation_records_fixture() {
        assert!(
            RECORDED_RUN_SOURCE.ends_with(RECORDS_FIXTURE_REL),
            "RECORDED_RUN_SOURCE must name the evaluation records fixture"
        );
        assert!(
            !RECORDED_RUN_SOURCE.contains("/abf1dd9/"),
            "RECORDED_RUN_SOURCE must not pin a stale commit whose fixture lacks hardware fields"
        );
        let raw = fs::read_to_string(format!(
            "{}/{RECORDS_FIXTURE_REL}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("records fixture");
        assert!(
            raw.contains("hardware_version"),
            "committed records fixture must document hardware_version"
        );
        assert!(
            raw.contains("real_hardware_validation_result"),
            "committed records fixture must document real_hardware_validation_result"
        );
        let root = Parser::new(&raw).parse().expect("records parse");
        for record in root
            .get("records")
            .and_then(Json::as_arr)
            .expect("records array")
        {
            let id = record_id(record).expect("id");
            for name in ["hardware_version", "real_hardware_validation_result"] {
                assert!(
                    field(record, &["provenance_fields", name]).is_some(),
                    "fixture record {id} must define provenance_fields.{name}"
                );
            }
        }
    }

    #[test]
    fn collector_tables_emit_linked_validation_edges_for_assertable_record() {
        let path = std::env::temp_dir().join(format!(
            "priora-hardware-linked-tables-{}",
            std::process::id()
        ));
        fs::write(&path, linkable_leaderboard_records_json()).expect("write records");
        let path = path.to_str().expect("path");
        let (nodes, edges, _, _, _) =
            hardware_validation_tables_from_records(path).expect("tables from linkable record");
        let node_rows = table_rows(&nodes);
        let edge_rows = table_rows(&edges);
        assert!(
            node_rows
                .iter()
                .any(|row| column(row, "kind") == Some(REAL_HARDWARE_VALIDATION_KIND)),
            "expected RealHardwareValidation node in collector output"
        );
        assert!(
            !node_rows
                .iter()
                .any(|row| { column(row, "kind") == Some(REAL_HARDWARE_VALIDATION_ABSENCE_KIND) }),
            "linkable record must not emit an absence node"
        );
        assert!(
            edge_rows
                .iter()
                .any(|row| column(row, "relation") == Some("validated_in")),
            "expected validated_in edge"
        );
        assert!(
            edge_rows
                .iter()
                .any(|row| column(row, "relation") == Some("performed_on")),
            "expected performed_on edge"
        );
    }

    #[test]
    fn collector_refuses_a_stated_score() {
        let raw = fs::read_to_string(format!(
            "{}/fixtures/evaluation-candidate-records.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("records");
        let start = raw
            .find("\"id\": \"latchbench-github\"")
            .expect("latchbench record");
        let end = start + raw[start..].find("\n    }").expect("record end");
        let edited = format!(
            "{}{}{}",
            &raw[..start],
            raw[start..end].replace(
                "\"seed\": {\n          \"present\": false\n        }",
                "\"seed\": {\n          \"present\": false\n        },\n        \"score\": {\n          \"present\": true\n        }",
            ),
            &raw[end..]
        );
        let path =
            std::env::temp_dir().join(format!("priora-hardware-score-{}", std::process::id()));
        fs::write(&path, edited).expect("write");
        let err = match hardware_validation_tables_from_records(path.to_str().expect("path")) {
            Ok(_) => panic!("score present true must be refused"),
            Err(message) => message,
        };
        assert!(err.contains("states a score"), "{err}");
    }

    #[test]
    fn hardware_validation_normalises_license_and_emits_license_raw() {
        let lower_json = linkable_leaderboard_records_json()
            .replace(
                "\"as_on_page\": \"Apache-2.0\"",
                "\"as_on_page\": \"apache-2.0\"",
            )
            .replace(
                "policy checkpoint act-so101-v3.",
                "policy checkpoint act-so101-v3. apache-2.0",
            );
        let path = std::env::temp_dir().join(format!(
            "priora-hardware-license-norm-{}",
            std::process::id()
        ));
        fs::write(&path, lower_json).expect("write records");
        let (nodes, _, _, _, _) =
            hardware_validation_tables_from_records(path.to_str().expect("path"))
                .expect("tables from linkable record");
        let _ = fs::remove_file(&path);
        let node_rows = table_rows(&nodes);
        let validation = node_rows
            .iter()
            .find(|row| column(row, "kind") == Some(REAL_HARDWARE_VALIDATION_KIND))
            .expect("RealHardwareValidation row");
        assert_eq!(column(validation, "license"), Some("Apache-2.0"));
        assert_eq!(column(validation, "license_raw"), Some("apache-2.0"));

        let unknown_json = linkable_leaderboard_records_json()
            .replace(
                "\"as_on_page\": \"Apache-2.0\"",
                "\"as_on_page\": \"custom-vendor-1.0\"",
            )
            .replace(
                "policy checkpoint act-so101-v3.",
                "policy checkpoint act-so101-v3. custom-vendor-1.0",
            );
        let path2 = std::env::temp_dir().join(format!(
            "priora-hardware-license-unknown-{}",
            std::process::id()
        ));
        fs::write(&path2, unknown_json).expect("write unknown records");
        let (nodes2, _, _, _, _) =
            hardware_validation_tables_from_records(path2.to_str().expect("path"))
                .expect("tables from unknown license record");
        let _ = fs::remove_file(&path2);
        let node_rows2 = table_rows(&nodes2);
        let validation2 = node_rows2
            .iter()
            .find(|row| column(row, "kind") == Some(REAL_HARDWARE_VALIDATION_KIND))
            .expect("RealHardwareValidation row");
        assert_eq!(column(validation2, "license"), None);
        assert_eq!(
            column(validation2, "license_raw"),
            Some("custom-vendor-1.0")
        );
    }
}
