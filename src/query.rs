use relate::{Connection, Value};

use crate::ask::load_graph;
use crate::ask_search::load_conflicts;
use crate::intent_compile::{compile_intent_file, explain_json};
use crate::parquet::read_table;

fn intent_starts_on_conflict(intent: &serde_json::Value) -> bool {
    intent
        .get("start")
        .and_then(|start| start.get("class"))
        .and_then(serde_json::Value::as_str)
        == Some("Conflict")
}

fn open_graph(parquet_dir: &str, intent: &serde_json::Value) -> Result<Connection, String> {
    let nodes = read_table(&format!("{parquet_dir}/nodes.parquet"))?;
    let edges = read_table(&format!("{parquet_dir}/edges.parquet"))?;
    let conflicts = read_table(&format!("{parquet_dir}/conflicts.parquet"))?;
    let mut conn = load_graph(&nodes, &edges)?;
    if intent_starts_on_conflict(intent) {
        let _groups = load_conflicts(&mut conn, &nodes, &conflicts)?;
    }
    Ok(conn)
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

fn rows_to_json(columns: &[String], rows: &[Vec<Value>]) -> String {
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
            serde_json::Value::Object(object)
        })
        .collect();
    serde_json::to_string(&out).expect("JSON rows should serialize")
}

fn run_compiled(
    compiled: &crate::intent_compile::CompiledQuery,
    parquet_dir: &str,
) -> Result<String, String> {
    let mut conn = open_graph(parquet_dir, &compiled.intent)?;
    let returned = conn
        .query_with_params(&compiled.query, compiled.params.clone())
        .map_err(|error| format!("error: the intent query failed: {error}"))?;
    Ok(format!(
        "{}\n",
        rows_to_json(&returned.header.columns, &returned.rows)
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
