use std::collections::BTreeMap;

use relate::Value;

use crate::ask::{compile_intent, load_graph, relate_value, CompiledIntent};
use crate::bundle::load_bundle;
use crate::embedded::{
    committed_intent_json, committed_intent_path_label, load_committed_ontology,
};
use crate::parquet::TableRow;

use super::report::require_evaluation_bundle;
use super::{INTENT, OPENED_EVALUATION_SOURCE_KIND, UNLINKED_INTENT};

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

pub(super) fn bundle_lists_unlinked_sources(nodes: &[TableRow]) -> bool {
    nodes.iter().any(|row| {
        row.iter().any(|(key, value)| {
            key == "kind" && value.as_deref() == Some(OPENED_EVALUATION_SOURCE_KIND)
        })
    })
}

pub(super) fn row_text_by_column<'a>(row: &'a [Value], columns: &[String], name: &str) -> &'a str {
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

pub(super) fn render_answer(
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
pub(super) fn answer_rows(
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
    require_evaluation_bundle(&bundle)?;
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
