use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType, DoubleType, Int64Type};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::file::writer::SerializedFileWriter;
use parquet::record::reader::RowIter;
use parquet::record::Field;
use parquet::schema::parser::parse_message_type;

use crate::conflict::ClaimEvidenceKind;
use crate::json::{text, Json};

// ---- parquet: priora's graph tables and optional skip sidecar ----
//
// `live` writes what it fetched as three flat Parquet tables and `ask` reads
// them back: nodes (id, kind, and every property column the nodes carry, all
// nullable strings except the one typed numeric column), edges (from, to,
// relation, asserting_source, retrieved_at), and conflicts (one row per claim:
// conflict_id, subject, status, claim_value, claim_source_url, so no claim is lost). Rows
// are sorted before writing and the writer adds no clock, so the same fetched
// data writes the same bytes.

// The one column the tables carry as a typed number rather than a UTF-8
// string: the nodes writer emits it as an optional Parquet DOUBLE parsed
// from the stored numeric text, and every reader renders the DOUBLE back
// to the same deterministic text, so the string pipeline never sees a
// different value. Any other non-string column is an error, as today.
const TYPED_NUMBER_COLUMN: &str = "fps_typed";

// Columns the tables carry as typed 64-bit integers rather than UTF-8 strings:
// the nodes writer emits them as optional Parquet INT64 parsed from the stored
// integer text, and every reader renders the INT64 back to base-10 text.
pub(crate) const TYPED_INTEGER_COLUMNS: [&str; 2] = ["total_episodes", "total_tasks"];

pub(crate) fn is_typed_integer_column(name: &str) -> bool {
    TYPED_INTEGER_COLUMNS.contains(&name)
}

fn typed_integer(raw: &str) -> Option<i64> {
    raw.parse().ok()
}

// The deterministic text a typed numeric cell carries: one shortest
// round-trip rendering per f64, so a number written 30 and the same
// number written 30.0 both read back as "30".
fn typed_number_text(value: f64) -> String {
    format!("{value}")
}

// The f64 a typed numeric cell's text states, or none: the writer parses
// the stored text and refuses anything but a finite number.
fn typed_number(raw: &str) -> Option<f64> {
    let value: f64 = raw.parse().ok()?;
    value.is_finite().then_some(value)
}

// One table as columns of nullable strings: every column carries one value
// per row, in the fixed column order the caller chose.
pub struct Table {
    columns: Vec<(String, Vec<Option<String>>)>,
}

impl Table {
    #[allow(dead_code)]
    pub(crate) fn from_rows(rows: &[TableRow]) -> Self {
        let names = rows
            .first()
            .map(|row| {
                row.iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Self::from_rows_with_columns(rows, &names)
    }

    pub(crate) fn from_rows_with_columns(rows: &[TableRow], names: &[&str]) -> Self {
        let columns = names
            .iter()
            .map(|name| {
                let values = rows
                    .iter()
                    .map(|row| {
                        row.iter()
                            .find(|(column, _)| column == name)
                            .and_then(|(_, value)| value.clone())
                    })
                    .collect();
                ((*name).to_owned(), values)
            })
            .collect();
        Self { columns }
    }
}

// One Parquet row as read back: column name to nullable string value, in
// file column order.
pub type TableRow = Vec<(String, Option<String>)>;

pub(crate) fn table_rows(table: &Table) -> Vec<TableRow> {
    let row_count = table
        .columns
        .first()
        .map(|(_, values)| values.len())
        .unwrap_or(0);
    (0..row_count)
        .map(|row_index| {
            table
                .columns
                .iter()
                .map(|(name, values)| {
                    (
                        name.clone(),
                        values.get(row_index).and_then(|value| value.clone()),
                    )
                })
                .collect()
        })
        .collect()
}

// The value a table row's column carries, or an error naming the row: a
// missing column or a null cell never reaches the graph or the answer.
pub(crate) fn row_text<'a>(
    row: &'a [(String, Option<String>)],
    column: &str,
    name: &str,
) -> Result<&'a str, String> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
        .ok_or_else(|| format!("error: {name} is missing a '{column}' string"))
}

// One node before it becomes a row: id, kind, and each property (null kept as `None`).
type NodeRow = (String, Option<String>, BTreeMap<String, Option<String>>);

// The snapshot's nodes as a table: id and kind first, then every other
// property the nodes carry as one sorted column, rows sorted by id. Only
// string properties are carried, which is all the rebuild ever writes.
pub(crate) fn nodes_table(doc: &Json) -> Result<Table, String> {
    let nodes = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .ok_or("error: the snapshot is missing a 'nodes' array")?;
    let mut rows: Vec<NodeRow> = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        let name = match node.get("id").and_then(Json::as_str) {
            Some(id) => format!("node '{id}'"),
            None => format!("node #{}", index + 1),
        };
        let id = text(node, "id", &name)?.to_owned();
        let kind = node.get("kind").and_then(Json::as_str).map(str::to_owned);
        let mut props = BTreeMap::new();
        if let Some(entries) = node.as_obj() {
            for (key, value) in entries {
                if key == "id" || key == "kind" {
                    continue;
                }
                match value {
                    Json::Str(value) => {
                        props.insert(key.clone(), Some(value.clone()));
                    }
                    Json::Num(number) if is_typed_integer_column(key) && typed_integer(number).is_some() => {
                        props.insert(key.clone(), Some(number.clone()));
                    }
                    Json::Null => {
                        props.insert(key.clone(), None);
                    }
                    _ => {
                        return Err(format!(
                            "error: {name} has a non-string property '{key}', which the Parquet tables do not carry"
                        ))
                    }
                }
            }
        }
        rows.push((id, kind, props));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut names: Vec<String> = rows
        .iter()
        .flat_map(|(_, _, props)| props.keys().cloned())
        .collect();
    names.sort();
    names.dedup();

    let mut columns = vec![
        (
            "id".to_owned(),
            rows.iter().map(|(id, _, _)| Some(id.clone())).collect(),
        ),
        (
            "kind".to_owned(),
            rows.iter().map(|(_, kind, _)| kind.clone()).collect(),
        ),
    ];
    for name in &names {
        columns.push((
            name.clone(),
            rows.iter()
                .map(|(_, _, props)| props.get(name).cloned().unwrap_or(None))
                .collect(),
        ));
    }
    Ok(Table { columns })
}

// The snapshot's edges as a table, rows sorted by from, to, relation,
// asserting_source, and retrieved_at.
pub(crate) fn edges_table(doc: &Json) -> Result<Table, String> {
    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .ok_or("error: the snapshot is missing an 'edges' array")?;
    let mut rows: Vec<[String; 5]> = Vec::new();
    for (index, edge) in edges.iter().enumerate() {
        let name = format!("edge {}", index + 1);
        rows.push([
            text(edge, "from", &name)?.to_owned(),
            text(edge, "to", &name)?.to_owned(),
            text(edge, "relation", &name)?.to_owned(),
            text(edge, "asserting_source", &name)?.to_owned(),
            text(edge, "retrieved_at", &name)?.to_owned(),
        ]);
    }
    rows.sort();
    let columns = ["from", "to", "relation", "asserting_source", "retrieved_at"]
        .into_iter()
        .enumerate()
        .map(|(position, name)| {
            (
                name.to_owned(),
                rows.iter().map(|row| Some(row[position].clone())).collect(),
            )
        })
        .collect();
    Ok(Table { columns })
}

// The snapshot's conflicts as a table with one row per claim, sorted by
// conflict_id, subject, status, claim_value, claim_source_url, claim_evidence_kind,
// resolution_rule, resolved_value, resolved_source_url.
pub(crate) fn conflicts_table(doc: &Json) -> Result<Table, String> {
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .ok_or("error: the snapshot is missing a 'conflicts' array")?;
    let mut rows: Vec<[Option<String>; 9]> = Vec::new();
    for (index, conflict) in conflicts.iter().enumerate() {
        let name = format!("conflict {}", index + 1);
        let conflict_id = text(conflict, "id", &name)?.to_owned();
        let subject = text(conflict, "subject", &name)?.to_owned();
        let status = text(conflict, "status", &name)?.to_owned();
        let resolution_rule = conflict
            .get("resolution_rule")
            .and_then(Json::as_str)
            .map(str::to_owned);
        let resolved_value = conflict
            .get("resolved_value")
            .and_then(Json::as_str)
            .map(str::to_owned);
        let resolved_source_url = conflict
            .get("resolved_source_url")
            .and_then(Json::as_str)
            .map(str::to_owned);
        let claims = conflict
            .get("claims")
            .and_then(Json::as_arr)
            .ok_or_else(|| format!("error: {name} is missing a 'claims' array"))?;
        for (claim_index, claim) in claims.iter().enumerate() {
            let claim_name = format!("claim {} of {name}", claim_index + 1);
            let evidence_kind = text(claim, "evidence_kind", &claim_name)?;
            if ClaimEvidenceKind::parse(evidence_kind).is_none() {
                return Err(format!(
                    "error: {claim_name} has unknown evidence_kind '{evidence_kind}'"
                ));
            }
            rows.push([
                Some(conflict_id.clone()),
                Some(subject.clone()),
                Some(status.clone()),
                Some(text(claim, "value", &claim_name)?.to_owned()),
                Some(text(claim, "source_url", &claim_name)?.to_owned()),
                Some(evidence_kind.to_owned()),
                resolution_rule.clone(),
                resolved_value.clone(),
                resolved_source_url.clone(),
            ]);
        }
    }
    rows.sort();
    let columns = [
        "conflict_id",
        "subject",
        "status",
        "claim_value",
        "claim_source_url",
        "claim_evidence_kind",
        "resolution_rule",
        "resolved_value",
        "resolved_source_url",
    ]
    .into_iter()
    .enumerate()
    .map(|(position, name)| {
        (
            name.to_owned(),
            rows.iter().map(|row| row[position].clone()).collect(),
        )
    })
    .collect();
    Ok(Table { columns })
}

// Write one table as a Parquet file: every column an optional UTF-8 string
// except the typed numeric column, which is an optional DOUBLE parsed from
// its stored text, uncompressed, one row group, no clock. The same table
// always writes the same bytes.
#[allow(dead_code)]
pub(crate) fn remap_table_string_values(
    path: &str,
    map: &BTreeMap<String, String>,
) -> Result<(), String> {
    let rows = read_table(path)?;
    let remapped: Vec<TableRow> = rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|(key, value)| {
                    let value = value.map(|text| map.get(&text).cloned().unwrap_or(text));
                    (key, value)
                })
                .collect()
        })
        .collect();
    write_table(path, &Table::from_rows(&remapped))
}

fn write_table_with<W: std::io::Write + Send>(
    table: &Table,
    source: &str,
    output: impl FnOnce() -> Result<W, String>,
) -> Result<(), String> {
    let rows = table
        .columns
        .first()
        .map(|(_, values)| values.len())
        .unwrap_or(0);
    let fields: Vec<String> = table
        .columns
        .iter()
        .map(|(name, _)| {
            if name.as_str() == TYPED_NUMBER_COLUMN {
                format!("OPTIONAL DOUBLE {name};")
            } else if is_typed_integer_column(name.as_str()) {
                format!("OPTIONAL INT64 {name};")
            } else {
                format!("OPTIONAL BYTE_ARRAY {name} (UTF8);")
            }
        })
        .collect();
    let schema = parse_message_type(&format!("message priora {{ {}}}", fields.join(" ")))
        .map_err(|error| format!("error: invalid Parquet schema for '{source}': {error}"))?;
    // Typed numeric and integer columns are parsed from their stored text
    // before any output is created, so an invalid value is refused without
    // leaving a partial file behind.
    for (name, values) in &table.columns {
        if name.as_str() == TYPED_NUMBER_COLUMN {
            for value in values.iter().flatten() {
                if typed_number(value).is_none() {
                    return Err(format!(
                        "error: cannot write column '{name}' of '{source}': '{value}' is not a finite number"
                    ));
                }
            }
        } else if is_typed_integer_column(name.as_str()) {
            for value in values.iter().flatten() {
                if typed_integer(value).is_none() {
                    return Err(format!(
                        "error: cannot write column '{name}' of '{source}': '{value}' is not a 64-bit integer"
                    ));
                }
            }
        }
    }
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .build();
    let mut writer = SerializedFileWriter::new(output()?, Arc::new(schema), Arc::new(props))
        .map_err(|error| format!("error: cannot write parquet '{source}': {error}"))?;
    let mut group = writer
        .next_row_group()
        .map_err(|error| format!("error: cannot write parquet '{source}': {error}"))?;
    for (name, values) in &table.columns {
        let mut column = group
            .next_column()
            .map_err(|error| format!("error: cannot write parquet '{source}': {error}"))?
            .ok_or_else(|| format!("error: cannot write column '{name}' of '{source}'"))?;
        if name.as_str() == TYPED_NUMBER_COLUMN {
            // The typed numeric column stores real f64 values parsed from
            // the stored text, never the text itself.
            let mut batch: Vec<f64> = Vec::with_capacity(rows);
            let mut levels: Vec<i16> = Vec::with_capacity(rows);
            for value in values {
                match value {
                    Some(text) => {
                        let number = typed_number(text).ok_or_else(|| {
                            format!(
                                "error: cannot write column '{name}' of '{source}': '{text}' is not a finite number"
                            )
                        })?;
                        batch.push(number);
                        levels.push(1);
                    }
                    None => levels.push(0),
                }
            }
            column
                .typed::<DoubleType>()
                .write_batch(&batch, Some(&levels), None)
                .map_err(|error| {
                    format!("error: cannot write column '{name}' of '{source}': {error}")
                })?;
        } else if is_typed_integer_column(name.as_str()) {
            let mut batch: Vec<i64> = Vec::with_capacity(rows);
            let mut levels: Vec<i16> = Vec::with_capacity(rows);
            for value in values {
                match value {
                    Some(text) => {
                        let number = typed_integer(text).ok_or_else(|| {
                            format!(
                                "error: cannot write column '{name}' of '{source}': '{text}' is not a 64-bit integer"
                            )
                        })?;
                        batch.push(number);
                        levels.push(1);
                    }
                    None => levels.push(0),
                }
            }
            column
                .typed::<Int64Type>()
                .write_batch(&batch, Some(&levels), None)
                .map_err(|error| {
                    format!("error: cannot write column '{name}' of '{source}': {error}")
                })?;
        } else {
            let mut batch: Vec<ByteArray> = Vec::with_capacity(rows);
            let mut levels: Vec<i16> = Vec::with_capacity(rows);
            for value in values {
                match value {
                    Some(value) => {
                        batch.push(ByteArray::from(value.as_str()));
                        levels.push(1);
                    }
                    None => levels.push(0),
                }
            }
            column
                .typed::<ByteArrayType>()
                .write_batch(&batch, Some(&levels), None)
                .map_err(|error| {
                    format!("error: cannot write column '{name}' of '{source}': {error}")
                })?;
        }
        column.close().map_err(|error| {
            format!("error: cannot write column '{name}' of '{source}': {error}")
        })?;
    }
    group
        .close()
        .map_err(|error| format!("error: cannot write parquet '{source}': {error}"))?;
    writer
        .close()
        .map_err(|error| format!("error: cannot write parquet '{source}': {error}"))?;
    Ok(())
}

pub fn write_table(path: &str, table: &Table) -> Result<(), String> {
    write_table_with(table, path, || {
        fs::File::create(path)
            .map_err(|error| format!("error: cannot create parquet '{path}': {error}"))
    })
}

pub(crate) fn write_table_bytes(table: &Table, source: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    write_table_with(table, source, || Ok(&mut bytes))?;
    Ok(bytes)
}

fn read_table_file(file: fs::File, source: &str) -> Result<(Vec<TableRow>, Vec<String>), String> {
    let reader = SerializedFileReader::new(file)
        .map_err(|error| format!("error: invalid parquet '{source}': {error}"))?;
    let schema = reader.metadata().file_metadata().schema_descr();
    let columns = (0..schema.num_columns())
        .map(|index| schema.column(index).name().to_owned())
        .collect();
    let mut rows = Vec::new();
    for row in RowIter::from_file_into(Box::new(reader)) {
        let row =
            row.map_err(|error| format!("error: invalid parquet row in '{source}': {error}"))?;
        let mut out = Vec::new();
        for (name, field) in row.get_column_iter() {
            let value = match field {
                Field::Str(text) => Some(text.clone()),
                Field::Null => None,
                // The typed numeric column reads back as its deterministic
                // text form, so the string pipeline sees exactly the value
                // the writer parsed. Any other non-string column stays an
                // error, as today.
                Field::Double(value) if name.as_str() == TYPED_NUMBER_COLUMN => {
                    Some(typed_number_text(*value))
                }
                Field::Long(value) if is_typed_integer_column(name.as_str()) => {
                    Some(value.to_string())
                }
                other => {
                    return Err(format!(
                        "error: parquet '{source}' column '{name}' must be a string or null, not {other:?}"
                    ))
                }
            };
            out.push((name.clone(), value));
        }
        rows.push(out);
    }
    Ok((rows, columns))
}

// Column names and row order the production writers use: nodes are id, kind,
// then every other property name sorted, rows sorted by id then kind; edges
// are from, to, relation, asserting_source, retrieved_at, rows sorted on
// those five strings; conflicts use the fixed nine-column claim layout, rows sorted;
// skipped uses id, source_url, reason, rows sorted by id then reason.
pub fn table_with_production_columns_named(
    file_name: &str,
    present: &[String],
    rows: &[TableRow],
) -> Result<Table, String> {
    let kind = production_table_kind(file_name).ok_or_else(|| {
        format!("error: '{file_name}' is not a nodes, edges, conflicts, or skipped Parquet table")
    })?;
    let names = production_column_order(kind, present)?;
    let mut rows = rows.to_vec();
    sort_rows_for_production(kind, &mut rows);
    let columns = names
        .into_iter()
        .map(|name| {
            let values = rows
                .iter()
                .map(|row| {
                    row.iter()
                        .find(|(column, _)| column == &name)
                        .and_then(|(_, value)| value.clone())
                })
                .collect();
            (name, values)
        })
        .collect();
    Ok(Table { columns })
}

// Caller-chosen column order, including empty tables. Production writers
// go through table_with_production_columns_named; this keeps the given
// names and order so a fixture can represent an invalid sidecar schema.
pub fn table_with_named_columns(names: &[&str], rows: &[TableRow]) -> Table {
    let columns = names
        .iter()
        .map(|name| {
            let values = rows
                .iter()
                .map(|row| {
                    row.iter()
                        .find(|(column, _)| column == name)
                        .and_then(|(_, value)| value.clone())
                })
                .collect();
            ((*name).to_owned(), values)
        })
        .collect();
    Table { columns }
}

fn production_table_kind(file_name: &str) -> Option<&'static str> {
    let name = std::path::Path::new(file_name)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(file_name);
    match name {
        "nodes.parquet" => Some("nodes"),
        "edges.parquet" => Some("edges"),
        "conflicts.parquet" => Some("conflicts"),
        "skipped.parquet" => Some("skipped"),
        _ => None,
    }
}

fn production_column_order(kind: &str, present: &[String]) -> Result<Vec<String>, String> {
    let has = |name: &str| present.iter().any(|column| column == name);
    match kind {
        "nodes" => {
            let mut rest: Vec<String> = present
                .iter()
                .filter(|name| *name != "id" && *name != "kind")
                .cloned()
                .collect();
            rest.sort();
            let mut names = Vec::new();
            if has("id") {
                names.push("id".to_owned());
            }
            if has("kind") {
                names.push("kind".to_owned());
            }
            names.extend(rest);
            Ok(names)
        }
        "edges" => {
            let mut names = Vec::new();
            for name in ["from", "to", "relation", "asserting_source", "retrieved_at"] {
                if has(name) {
                    names.push(name.to_owned());
                }
            }
            let mut rest: Vec<String> = present
                .iter()
                .filter(|name| {
                    !matches!(
                        name.as_str(),
                        "from" | "to" | "relation" | "asserting_source" | "retrieved_at"
                    )
                })
                .cloned()
                .collect();
            rest.sort();
            names.extend(rest);
            Ok(names)
        }
        "skipped" => {
            let mut names = Vec::new();
            for name in ["id", "source_url", "reason"] {
                if has(name) {
                    names.push(name.to_owned());
                }
            }
            let mut rest: Vec<String> = present
                .iter()
                .filter(|name| !matches!(name.as_str(), "id" | "source_url" | "reason"))
                .cloned()
                .collect();
            rest.sort();
            names.extend(rest);
            Ok(names)
        }
        "conflicts" => {
            let mut names = Vec::new();
            for name in [
                "conflict_id",
                "subject",
                "status",
                "claim_value",
                "claim_source_url",
                "claim_evidence_kind",
                "resolution_rule",
                "resolved_value",
                "resolved_source_url",
            ] {
                if has(name) {
                    names.push(name.to_owned());
                }
            }
            let mut rest: Vec<String> = present
                .iter()
                .filter(|name| {
                    !matches!(
                        name.as_str(),
                        "conflict_id"
                            | "subject"
                            | "status"
                            | "claim_value"
                            | "claim_source_url"
                            | "claim_evidence_kind"
                            | "resolution_rule"
                            | "resolved_value"
                            | "resolved_source_url"
                    )
                })
                .cloned()
                .collect();
            rest.sort();
            names.extend(rest);
            Ok(names)
        }
        other => Err(format!("error: unknown Parquet table kind '{other}'")),
    }
}

fn row_cell<'a>(row: &'a TableRow, name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(column, _)| column == name)
        .and_then(|(_, value)| value.as_deref())
}

fn sort_rows_for_production(kind: &str, rows: &mut [TableRow]) {
    match kind {
        "nodes" => rows.sort_by(|left, right| {
            row_cell(left, "id")
                .cmp(&row_cell(right, "id"))
                .then_with(|| row_cell(left, "kind").cmp(&row_cell(right, "kind")))
        }),
        "edges" => rows.sort_by(|left, right| {
            row_cell(left, "from")
                .cmp(&row_cell(right, "from"))
                .then_with(|| row_cell(left, "to").cmp(&row_cell(right, "to")))
                .then_with(|| row_cell(left, "relation").cmp(&row_cell(right, "relation")))
                .then_with(|| {
                    row_cell(left, "asserting_source").cmp(&row_cell(right, "asserting_source"))
                })
                .then_with(|| row_cell(left, "retrieved_at").cmp(&row_cell(right, "retrieved_at")))
        }),
        "skipped" => rows.sort_by(|left, right| {
            row_cell(left, "id")
                .cmp(&row_cell(right, "id"))
                .then_with(|| row_cell(left, "reason").cmp(&row_cell(right, "reason")))
                .then_with(|| row_cell(left, "source_url").cmp(&row_cell(right, "source_url")))
        }),
        "conflicts" => rows.sort_by(|left, right| {
            [
                "conflict_id",
                "subject",
                "status",
                "claim_value",
                "claim_source_url",
                "claim_evidence_kind",
                "resolution_rule",
                "resolved_value",
                "resolved_source_url",
            ]
            .into_iter()
            .map(|name| row_cell(left, name).cmp(&row_cell(right, name)))
            .find(|order| *order != std::cmp::Ordering::Equal)
            .unwrap_or(std::cmp::Ordering::Equal)
        }),
        _ => {}
    }
}

// Read one Parquet file back into rows of nullable strings, in file column
// order: the mirror of write_table.
pub fn read_table(path: &str) -> Result<Vec<TableRow>, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("error: cannot read parquet '{path}': {error}"))?;
    read_table_file(file, path).map(|(rows, _)| rows)
}

// Read the edge table for graph loading. Unlike a bundle inspection, graph
// loading has no legacy edge schema: even an empty table must carry the
// required column, because its absence means edge fetch provenance was not recorded.
pub(crate) fn read_edge_table(path: &str) -> Result<Vec<TableRow>, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("error: cannot read parquet '{path}': {error}"))?;
    let (rows, columns) = read_table_file(file, path)?;
    if !columns.iter().any(|column| column == "retrieved_at") {
        return Err(format!(
            "error: '{path}' is missing the required edge retrieved_at column"
        ));
    }
    Ok(rows)
}

// Column names in file schema order, including tables that have no rows.
pub fn read_table_column_names(path: &str) -> Result<Vec<String>, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("error: cannot read parquet '{path}': {error}"))?;
    let reader = SerializedFileReader::new(file)
        .map_err(|error| format!("error: cannot read parquet '{path}': {error}"))?;
    let schema = reader.metadata().file_metadata().schema_descr();
    Ok((0..schema.num_columns())
        .map(|index| schema.column(index).name().to_owned())
        .collect())
}

static TEMP_PARQUET_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn stage_parquet_bytes(bytes: &[u8], source: &str) -> Result<(PathBuf, TempFileGuard), String> {
    let seq = TEMP_PARQUET_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "priora-parquet-{}-{seq}.parquet",
        std::process::id()
    ));
    fs::write(&path, bytes)
        .map_err(|error| format!("error: cannot stage parquet '{source}': {error}"))?;
    Ok((path.clone(), TempFileGuard(path)))
}

// Read one fetched Parquet table from bytes via a private temp file cleaned up on Drop.
pub(crate) fn read_table_bytes(bytes: &[u8], source: &str) -> Result<Vec<TableRow>, String> {
    read_table_bytes_with_columns(bytes, source).map(|(rows, _)| rows)
}

pub(crate) fn read_table_bytes_with_columns(
    bytes: &[u8],
    source: &str,
) -> Result<(Vec<TableRow>, Vec<String>), String> {
    let (path, _guard) = stage_parquet_bytes(bytes, source)?;
    let file = fs::File::open(&path)
        .map_err(|error| format!("error: cannot read staged parquet '{source}': {error}"))?;
    read_table_file(file, source)
}

// Column names in file schema order, including tables that have no rows.
pub(crate) fn read_table_column_names_bytes(
    bytes: &[u8],
    source: &str,
) -> Result<Vec<String>, String> {
    let (path, _guard) = stage_parquet_bytes(bytes, source)?;
    read_table_column_names(path.to_str().ok_or_else(|| {
        format!("error: cannot read staged parquet '{source}': path is not UTF-8")
    })?)
}

/// Read `(task_index, task_label)` entries from a LeRobot `meta/tasks.parquet` file.
///
/// Accepts either an explicit `task` string column or pandas's `__index_level_0__`
/// string index column, paired with an optional integer `task_index` column.
pub(crate) fn read_tasks_parquet(path: &str) -> Result<Vec<(usize, String)>, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("error: cannot open tasks parquet '{path}': {error}"))?;
    let reader = SerializedFileReader::new(file)
        .map_err(|error| format!("error: invalid tasks parquet '{path}': {error}"))?;
    let rows = reader
        .get_row_iter(None)
        .map_err(|error| format!("error: cannot read rows from tasks parquet '{path}': {error}"))?;
    let mut tasks: BTreeMap<usize, String> = BTreeMap::new();
    for (row_idx, row) in rows.enumerate() {
        let row =
            row.map_err(|error| format!("error: invalid row in tasks parquet '{path}': {error}"))?;
        let mut task_col: Option<&str> = None;
        let mut index_level_col: Option<&str> = None;
        let mut task_index: Option<usize> = None;
        for (name, field) in row.get_column_iter() {
            match (name.as_str(), field) {
                ("task", Field::Str(value)) => task_col = Some(value.as_str()),
                ("__index_level_0__", Field::Str(value)) => index_level_col = Some(value.as_str()),
                ("task_index", Field::Long(n)) if *n >= 0 => {
                    task_index = usize::try_from(*n).ok();
                }
                ("task_index", Field::Int(n)) if *n >= 0 => {
                    task_index = usize::try_from(*n).ok();
                }
                ("task_index", Field::ULong(n)) => {
                    task_index = usize::try_from(*n).ok();
                }
                ("task_index", Field::UInt(n)) => {
                    task_index = usize::try_from(*n).ok();
                }
                _ => {}
            }
        }
        let Some(raw_label) = task_col.or(index_level_col) else {
            continue;
        };
        let trimmed = raw_label.trim();
        if trimmed.is_empty() {
            continue;
        }
        let bounded: String = trimmed.chars().take(256).collect();
        let idx = task_index.unwrap_or(row_idx);
        tasks.entry(idx).or_insert(bounded);
    }
    Ok(tasks.into_iter().collect())
}
