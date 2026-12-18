use crate::json::{obj, string_value, Json};
use crate::parquet::{is_typed_boolean_column, is_typed_integer_column, TableRow};
use crate::schema::{parse_schema, SnapshotSchemaChecker};

pub(crate) fn column_text<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
}

fn cell(row: &TableRow, column: &str) -> Json {
    column_text(row, column)
        .map(string_value)
        .unwrap_or(Json::Null)
}

pub(crate) fn node_row_json(row: &TableRow) -> Json {
    let mut fields = vec![
        ("id".to_owned(), cell(row, "id")),
        ("kind".to_owned(), cell(row, "kind")),
    ];
    for (key, value) in row {
        if key != "id" && key != "kind" {
            if let Some(value) = value {
                let cell_value =
                    if is_typed_boolean_column(key) && matches!(value.as_str(), "true" | "false") {
                        Json::Bool(value == "true")
                    } else if is_typed_integer_column(key) && value.parse::<i64>().is_ok() {
                        Json::Num(value.clone())
                    } else {
                        string_value(value)
                    };
                fields.push((key.clone(), cell_value));
            }
        }
    }
    Json::Obj(fields)
}

pub(crate) fn edge_row_json(row: &TableRow) -> Json {
    let mut fields = Vec::new();
    for key in ["from", "to", "relation", "asserting_source", "retrieved_at"] {
        if let Some(value) = column_text(row, key) {
            fields.push((key, string_value(value)));
        }
    }
    obj(fields)
}

pub(crate) fn schema_row_violations(
    nodes: &[TableRow],
    edges: &[TableRow],
    schema_text: &str,
) -> Result<Vec<String>, String> {
    let schema = parse_schema(schema_text)?;
    let mut checker = SnapshotSchemaChecker::new(&schema);
    for (index, row) in nodes.iter().enumerate() {
        checker.node(&node_row_json(row), index);
    }
    for (index, row) in edges.iter().enumerate() {
        checker.edge(&edge_row_json(row), index);
    }
    Ok(checker.into_violations())
}
