use std::collections::{BTreeMap, BTreeSet};

use relate::{Connection, Value};

use crate::ask::load_graph;
use crate::ask_search::{column, conflict_groups, disputed_node, load_conflicts};
use crate::intent_compile::{compile_intent_file, explain_json};
use crate::parquet::{read_table, TableRow};
use crate::schema::UNRESOLVED_CONFLICT_IDS_KEY;

fn intent_starts_on_conflict(intent: &serde_json::Value) -> bool {
    intent
        .get("start")
        .and_then(|start| start.get("class"))
        .and_then(serde_json::Value::as_str)
        == Some("Conflict")
}

struct OpenGraph {
    connection: Connection,
    nodes: Vec<TableRow>,
    conflicts: Vec<TableRow>,
}

fn open_graph(parquet_dir: &str, intent: &serde_json::Value) -> Result<OpenGraph, String> {
    let nodes = read_table(&format!("{parquet_dir}/nodes.parquet"))?;
    let edges = read_table(&format!("{parquet_dir}/edges.parquet"))?;
    let conflicts = read_table(&format!("{parquet_dir}/conflicts.parquet"))?;
    let mut conn = load_graph(&nodes, &edges)?;
    if intent_starts_on_conflict(intent) {
        let _groups = load_conflicts(&mut conn, &nodes, &conflicts)?;
    }
    Ok(OpenGraph {
        connection: conn,
        nodes,
        conflicts,
    })
}

fn relate_value_to_json(value: &Value) -> serde_json::Value {
    if let Some(text) = value.as_string() {
        return serde_json::Value::String(text.to_owned());
    }
    if let Some(flag) = value.as_bool() {
        return serde_json::Value::Bool(flag);
    }
    if let Some(number) = value.as_int() {
        return serde_json::Value::Number(number.into());
    }
    if let Some(number) = value.as_number() {
        return serde_json::Number::from_f64(number)
            .map_or(serde_json::Value::Null, serde_json::Value::Number);
    }
    serde_json::Value::Null
}

fn unresolved_conflicts_by_node(
    nodes: &[TableRow],
    conflicts: &[TableRow],
) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut by_node: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for group in conflict_groups(conflicts)? {
        if group.status != "unresolved" {
            continue;
        }
        let Some((node, _)) = disputed_node(nodes, &group) else {
            continue;
        };
        let Some(node_id) = column(node, "id") else {
            continue;
        };
        by_node
            .entry(node_id.to_owned())
            .or_default()
            .push(group.id.clone());
    }
    for ids in by_node.values_mut() {
        ids.sort();
        ids.dedup();
    }
    Ok(by_node)
}

fn node_identity_as_names(intent: &serde_json::Value) -> BTreeSet<String> {
    intent
        .get("return")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|column| {
            (column.get("property").and_then(serde_json::Value::as_str) == Some("id"))
                .then(|| column.get("as_name").and_then(serde_json::Value::as_str))
                .flatten()
                .map(str::to_owned)
        })
        .collect()
}

fn rows_to_json(
    columns: &[String],
    rows: &[Vec<Value>],
    conflicts_by_node: &BTreeMap<String, Vec<String>>,
    identity_columns: &BTreeSet<String>,
) -> String {
    let out: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            let mut object = serde_json::Map::new();
            for (index, column) in columns.iter().enumerate() {
                let cell = row
                    .get(index)
                    .map(relate_value_to_json)
                    .unwrap_or(serde_json::Value::Null);
                object.insert(column.clone(), cell);
            }
            let mut conflict_ids = BTreeSet::new();
            for (index, column) in columns.iter().enumerate() {
                if !identity_columns.contains(column) {
                    continue;
                }
                let Some(cell) = row.get(index).and_then(Value::as_string) else {
                    continue;
                };
                if let Some(ids) = conflicts_by_node.get(cell) {
                    conflict_ids.extend(ids.iter().cloned());
                }
            }
            object.insert(
                UNRESOLVED_CONFLICT_IDS_KEY.to_owned(),
                serde_json::Value::Array(
                    conflict_ids
                        .into_iter()
                        .map(serde_json::Value::String)
                        .collect(),
                ),
            );
            serde_json::Value::Object(object)
        })
        .collect();
    serde_json::to_string(&out).expect("JSON rows should serialize")
}

fn run_compiled(
    compiled: &crate::intent_compile::CompiledQuery,
    parquet_dir: &str,
) -> Result<String, String> {
    let OpenGraph {
        connection: mut conn,
        nodes,
        conflicts,
    } = open_graph(parquet_dir, &compiled.intent)?;
    let returned = conn
        .query_with_params(&compiled.query, compiled.params.clone())
        .map_err(|error| format!("error: the intent query failed: {error}"))?;
    let conflicts_by_node = unresolved_conflicts_by_node(&nodes, &conflicts)?;
    Ok(format!(
        "{}\n",
        rows_to_json(
            &returned.header.columns,
            &returned.rows,
            &conflicts_by_node,
            &node_identity_as_names(&compiled.intent),
        )
    ))
}

pub(crate) fn explain_parquet_dir(parquet_dir: &str, intent_path: &str) -> Result<String, String> {
    let _ = parquet_dir;
    let compiled = compile_intent_file(intent_path)?;
    explain_json(&compiled)
}

pub(crate) fn query_parquet_dir(parquet_dir: &str, intent_path: &str) -> Result<String, String> {
    let compiled = compile_intent_file(intent_path)?;
    run_compiled(&compiled, parquet_dir)
}
