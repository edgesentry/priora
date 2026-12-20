use std::collections::{BTreeMap, BTreeSet};

use relate::{Connection, Value};

use crate::ask::load_graph;
use crate::ask_search::{column, conflict_groups, disputed_node, load_conflicts};
use crate::conflict::ConflictStatus;
use crate::intent_compile::{compile_intent_file_for_robot, explain_json};
use crate::parquet::{read_edge_table, read_table, TableRow};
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
    let edges = read_edge_table(&format!("{parquet_dir}/edges.parquet"))?;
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
        if group.status != ConflictStatus::Unresolved {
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

pub(crate) fn explain_parquet_dir_for_robot(
    parquet_dir: &str,
    intent_path: &str,
    robot_id: Option<&str>,
) -> Result<String, String> {
    let _ = parquet_dir;
    let compiled = compile_intent_file_for_robot(intent_path, robot_id)?;
    explain_json(&compiled)
}

#[cfg(test)]
pub(crate) fn explain_parquet_dir(parquet_dir: &str, intent_path: &str) -> Result<String, String> {
    explain_parquet_dir_for_robot(parquet_dir, intent_path, None)
}

pub(crate) fn query_parquet_dir_for_robot(
    parquet_dir: &str,
    intent_path: &str,
    robot_id: Option<&str>,
) -> Result<String, String> {
    let compiled = compile_intent_file_for_robot(intent_path, robot_id)?;
    run_compiled(&compiled, parquet_dir)
}

#[cfg(test)]
pub(crate) fn query_parquet_dir(parquet_dir: &str, intent_path: &str) -> Result<String, String> {
    query_parquet_dir_for_robot(parquet_dir, intent_path, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_helpers_and_rows_to_json_track_conflicts_on_identity_columns() {
        let conflict_intent = serde_json::json!({
            "start": { "class": "Conflict" },
            "return": [
                { "property": "id", "as_name": "node_id" },
                { "property": "name", "as_name": "node_name" }
            ]
        });
        assert!(intent_starts_on_conflict(&conflict_intent));
        let robot_intent = serde_json::json!({ "start": { "class": "Robot" } });
        assert!(!intent_starts_on_conflict(&robot_intent));

        let identity_cols = node_identity_as_names(&conflict_intent);
        assert_eq!(identity_cols, BTreeSet::from(["node_id".to_owned()]));

        let nodes = vec![vec![
            ("id".to_owned(), Some("ds:1".to_owned())),
            (
                "source_url".to_owned(),
                Some("https://example.org/1".to_owned()),
            ),
        ]];
        let conflicts = vec![
            vec![
                ("conflict_id".to_owned(), Some("c:unresolved".to_owned())),
                ("subject".to_owned(), Some("ds:1".to_owned())),
                ("status".to_owned(), Some("unresolved".to_owned())),
                ("claim_value".to_owned(), Some("v1".to_owned())),
                (
                    "claim_source_url".to_owned(),
                    Some("https://example.org/1".to_owned()),
                ),
            ],
            vec![
                ("conflict_id".to_owned(), Some("c:resolved".to_owned())),
                ("subject".to_owned(), Some("ds:1".to_owned())),
                ("status".to_owned(), Some("resolved".to_owned())),
                ("claim_value".to_owned(), Some("v2".to_owned())),
                (
                    "claim_source_url".to_owned(),
                    Some("https://example.org/2".to_owned()),
                ),
            ],
        ];
        let by_node = unresolved_conflicts_by_node(&nodes, &conflicts).expect("by_node");
        assert_eq!(
            by_node,
            BTreeMap::from([("ds:1".to_owned(), vec!["c:unresolved".to_owned()])])
        );

        let columns = vec!["node_id".to_owned(), "node_name".to_owned()];
        let rows = vec![vec![
            Value::String("ds:1".into()),
            Value::String("ds:1".into()),
        ]];
        let json_out = rows_to_json(&columns, &rows, &by_node, &identity_cols);
        let parsed: serde_json::Value = serde_json::from_str(&json_out).expect("valid json");
        assert_eq!(
            parsed[0][UNRESOLVED_CONFLICT_IDS_KEY],
            serde_json::json!(["c:unresolved"])
        );
        // Non-identity column alone must not attach conflict ids.
        let non_id_cols = BTreeSet::from(["other".to_owned()]);
        let json_no_id = rows_to_json(&columns, &rows, &by_node, &non_id_cols);
        let parsed_no_id: serde_json::Value =
            serde_json::from_str(&json_no_id).expect("valid json");
        assert_eq!(
            parsed_no_id[0][UNRESOLVED_CONFLICT_IDS_KEY],
            serde_json::json!([])
        );
    }

    #[test]
    fn explain_parquet_dir_returns_compiled_json_for_committed_intent() {
        let intent_path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/intents/datasets_using_robot.json"
        );
        let out = explain_parquet_dir("unused", intent_path).expect("explain succeeds");
        assert!(!out.trim().is_empty());
        assert_ne!(out.trim(), "xyzzy");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid explain JSON");
        assert!(parsed.get("cypher").is_some() || parsed.get("query").is_some());
    }
}
