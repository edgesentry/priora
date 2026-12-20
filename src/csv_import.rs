//! Strict minimal Frictionless Table Schema CSV importer using the `csv` crate.
//!
//! Supported subset per resource:
//! - `format`: `"csv"`
//! - `path`: local relative path only (rejects absolute paths, `..`, and URLs)
//! - `hash`: required `"sha256:<64-hex>"` verified against file bytes
//! - `schema.fields[]`: `name`, `type` in `string | integer | number | boolean`,
//!   optional `constraints.required` and `constraints.enum`
//! - `schema.primaryKey`: optional single string or array of field names

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use csv::ReaderBuilder;
use serde_json::Value;

use crate::parquet::TableRow;
use crate::sha256::hex_digest;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldType {
    String,
    Integer,
    Number,
    Boolean,
}

impl FieldType {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "string" => Ok(Self::String),
            "integer" => Ok(Self::Integer),
            "number" => Ok(Self::Number),
            "boolean" => Ok(Self::Boolean),
            other => Err(format!(
                "error: unsupported Table Schema field type '{other}'; allowed values are 'string', 'integer', 'number', and 'boolean'"
            )),
        }
    }
}

struct FieldSpec {
    name: String,
    ty: FieldType,
    required: bool,
    enum_values: Option<Vec<Value>>,
}

/// Load and strictly validate one CSV resource declared in a `datapackage.json`.
pub fn import_datapackage_csv_resource(
    datapackage_path: &Path,
    resource_name: &str,
) -> Result<Vec<TableRow>, String> {
    let raw = fs::read_to_string(datapackage_path).map_err(|err| {
        format!(
            "error: cannot read datapackage '{}': {err}",
            datapackage_path.display()
        )
    })?;
    let root: Value = serde_json::from_str(&raw).map_err(|err| {
        format!(
            "error: invalid JSON in datapackage '{}': {err}",
            datapackage_path.display()
        )
    })?;
    let resources = root
        .get("resources")
        .and_then(Value::as_array)
        .ok_or_else(|| "error: datapackage.json must contain a 'resources' array".to_owned())?;
    let resource = resources
        .iter()
        .find(|r| r.get("name").and_then(Value::as_str) == Some(resource_name))
        .ok_or_else(|| {
            format!("error: resource '{resource_name}' not found in datapackage.json")
        })?;

    let format = resource.get("format").and_then(Value::as_str).unwrap_or("");
    if format != "csv" {
        return Err(format!(
            "error: resource '{resource_name}' has format '{format}'; expected 'csv'"
        ));
    }

    let rel_path_str = resource
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("error: resource '{resource_name}' is missing string 'path'"))?;
    let rel_path = validate_safe_relative_path(rel_path_str)?;

    let expected_hash = resource
        .get("hash")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("error: resource '{resource_name}' is missing required 'hash'"))?;
    let expected_hex = expected_hash.strip_prefix("sha256:").ok_or_else(|| {
        format!("error: resource '{resource_name}' hash must use 'sha256:<hex>' format")
    })?;
    if expected_hex.len() != 64
        || !expected_hex
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(format!(
            "error: resource '{resource_name}' has invalid sha256 hash '{expected_hash}'"
        ));
    }

    let base_dir = datapackage_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let csv_path = base_dir.join(rel_path);
    let csv_bytes = fs::read(&csv_path).map_err(|err| {
        format!(
            "error: cannot read CSV resource '{}' at '{}': {err}",
            resource_name,
            csv_path.display()
        )
    })?;
    let actual_hex = hex_digest(&csv_bytes);
    if actual_hex != expected_hex {
        return Err(format!(
            "error: sha256 mismatch for resource '{resource_name}': expected {expected_hex}, got {actual_hex}"
        ));
    }

    let schema = resource
        .get("schema")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("error: resource '{resource_name}' is missing 'schema' object"))?;
    let fields = parse_fields(schema, resource_name)?;
    let primary_key = parse_primary_key(schema, &fields, resource_name)?;

    parse_and_validate_csv(&csv_bytes, &fields, &primary_key, resource_name)
}

fn validate_safe_relative_path(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.contains("://") || raw.starts_with('/') || raw.starts_with('\\') {
        return Err(format!(
            "error: unsafe CSV resource path '{raw}'; only local relative paths are allowed"
        ));
    }
    if raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':' {
        return Err(format!(
            "error: unsafe CSV resource path '{raw}'; drive-prefixed paths are not allowed"
        ));
    }
    let path = PathBuf::from(raw);
    for comp in path.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "error: unsafe CSV resource path '{raw}'; path traversal and absolute paths are forbidden"
                ));
            }
        }
    }
    Ok(path)
}

fn parse_fields(
    schema: &serde_json::Map<String, Value>,
    resource_name: &str,
) -> Result<Vec<FieldSpec>, String> {
    let raw_fields = schema
        .get("fields")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            format!("error: resource '{resource_name}' schema is missing 'fields' array")
        })?;
    if raw_fields.is_empty() {
        return Err(format!(
            "error: resource '{resource_name}' schema 'fields' must not be empty"
        ));
    }
    let mut seen = BTreeSet::new();
    let mut fields = Vec::with_capacity(raw_fields.len());
    for (idx, item) in raw_fields.iter().enumerate() {
        let obj = item.as_object().ok_or_else(|| {
            format!("error: resource '{resource_name}' schema.fields[{idx}] must be an object")
        })?;
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!(
                    "error: resource '{resource_name}' schema.fields[{idx}] is missing non-empty 'name'"
                )
            })?;
        if !seen.insert(name.to_owned()) {
            return Err(format!(
                "error: duplicate field '{name}' in resource '{resource_name}' schema"
            ));
        }
        let ty_str = obj.get("type").and_then(Value::as_str).ok_or_else(|| {
            format!("error: field '{name}' in resource '{resource_name}' is missing 'type'")
        })?;
        let ty = FieldType::parse(ty_str)?;

        let mut required = false;
        let mut enum_values = None;
        if let Some(constraints) = obj.get("constraints").and_then(Value::as_object) {
            if let Some(req) = constraints.get("required") {
                required = req.as_bool().ok_or_else(|| {
                    format!(
                        "error: field '{name}' constraint 'required' must be boolean in '{resource_name}'"
                    )
                })?;
            }
            if let Some(ev) = constraints.get("enum") {
                let arr = ev.as_array().ok_or_else(|| {
                    format!(
                        "error: field '{name}' constraint 'enum' must be an array in '{resource_name}'"
                    )
                })?;
                enum_values = Some(arr.clone());
            }
        }

        fields.push(FieldSpec {
            name: name.to_owned(),
            ty,
            required,
            enum_values,
        });
    }
    Ok(fields)
}

fn parse_primary_key(
    schema: &serde_json::Map<String, Value>,
    fields: &[FieldSpec],
    resource_name: &str,
) -> Result<Vec<usize>, String> {
    let Some(pk) = schema.get("primaryKey") else {
        return Ok(Vec::new());
    };
    let names: Vec<&str> = match pk {
        Value::String(s) => vec![s.as_str()],
        Value::Array(arr) => arr
            .iter()
            .map(|v| {
                v.as_str().ok_or_else(|| {
                    format!(
                        "error: primaryKey entries in resource '{resource_name}' must be strings"
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => {
            return Err(format!(
                "error: primaryKey in resource '{resource_name}' must be a string or array of strings"
            ));
        }
    };
    let mut indices = Vec::with_capacity(names.len());
    for name in names {
        let pos = fields
            .iter()
            .position(|f| f.name == name)
            .ok_or_else(|| {
                format!(
                    "error: primaryKey field '{name}' not declared in resource '{resource_name}' schema"
                )
            })?;
        indices.push(pos);
    }
    Ok(indices)
}

fn parse_and_validate_csv(
    csv_bytes: &[u8],
    fields: &[FieldSpec],
    primary_key: &[usize],
    resource_name: &str,
) -> Result<Vec<TableRow>, String> {
    let mut reader = ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(csv_bytes);

    let headers = reader
        .headers()
        .map_err(|err| format!("error: invalid CSV header in '{resource_name}': {err}"))?;
    let expected_names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
    let actual_names: Vec<&str> = headers.iter().collect();
    if actual_names != expected_names {
        return Err(format!(
            "error: CSV header mismatch in '{resource_name}': expected {expected_names:?}, got {actual_names:?}"
        ));
    }

    let mut rows = Vec::new();
    let mut seen_keys = BTreeSet::new();

    for (row_idx, record_res) in reader.records().enumerate() {
        let row_num = row_idx + 2;
        let record = record_res.map_err(|err| {
            format!("error: malformed CSV record at line {row_num} in '{resource_name}': {err}")
        })?;
        if record.len() != fields.len() {
            return Err(format!(
                "error: column count mismatch at line {row_num} in '{resource_name}': expected {}, got {}",
                fields.len(),
                record.len()
            ));
        }

        let mut row: TableRow = Vec::with_capacity(fields.len());
        for (col_idx, field) in fields.iter().enumerate() {
            let cell = record.get(col_idx).unwrap_or("");
            if cell.is_empty() {
                if field.required {
                    return Err(format!(
                        "error: required field '{}' is empty at line {row_num} in '{resource_name}'",
                        field.name
                    ));
                }
                row.push((field.name.clone(), None));
                continue;
            }
            validate_cell_value(cell, field, row_num, resource_name)?;
            row.push((field.name.clone(), Some(cell.to_owned())));
        }

        if !primary_key.is_empty() {
            let mut key_parts = Vec::with_capacity(primary_key.len());
            for &idx in primary_key {
                let Some(val) = row[idx].1.as_deref() else {
                    return Err(format!(
                        "error: primaryKey field '{}' is empty at line {row_num} in '{resource_name}'",
                        fields[idx].name
                    ));
                };
                key_parts.push(val.to_owned());
            }
            if !seen_keys.insert(key_parts.clone()) {
                return Err(format!(
                    "error: duplicate primaryKey {key_parts:?} at line {row_num} in '{resource_name}'"
                ));
            }
        }

        rows.push(row);
    }

    Ok(rows)
}

fn validate_cell_value(
    cell: &str,
    field: &FieldSpec,
    row_num: usize,
    resource_name: &str,
) -> Result<(), String> {
    let typed = match field.ty {
        FieldType::String => Value::String(cell.to_owned()),
        FieldType::Integer => {
            let n = cell.parse::<i64>().map_err(|_| {
                format!(
                    "error: invalid integer '{cell}' for field '{}' at line {row_num} in '{resource_name}'",
                    field.name
                )
            })?;
            Value::from(n)
        }
        FieldType::Number => {
            let n = cell.parse::<f64>().map_err(|_| {
                format!(
                    "error: invalid number '{cell}' for field '{}' at line {row_num} in '{resource_name}'",
                    field.name
                )
            })?;
            if !n.is_finite() {
                return Err(format!(
                    "error: non-finite number '{cell}' for field '{}' at line {row_num} in '{resource_name}'",
                    field.name
                ));
            }
            serde_json::Number::from_f64(n)
                .map(Value::Number)
                .ok_or_else(|| {
                    format!(
                        "error: invalid number '{cell}' for field '{}' at line {row_num} in '{resource_name}'",
                        field.name
                    )
                })?
        }
        FieldType::Boolean => match cell {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => {
                return Err(format!(
                    "error: invalid boolean '{cell}' for field '{}' at line {row_num} in '{resource_name}'; expected 'true' or 'false'",
                    field.name
                ));
            }
        },
    };

    if let Some(allowed) = &field.enum_values {
        let matched = allowed.iter().any(|candidate| match (&typed, candidate) {
            (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
            _ => &typed == candidate,
        });
        if !matched {
            return Err(format!(
                "error: value '{cell}' for field '{}' at line {row_num} in '{resource_name}' is not in enum {allowed:?}",
                field.name
            ));
        }
    }

    Ok(())
}
