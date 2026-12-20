//! Deterministic Frictionless Data Package v2.0 (`datapackage.json`) exporter
//! for existing `priora-static-bundle` directories.
//!
//! This complements (and does not replace) `manifest.json` or `publish-layout`.

use std::fs;
use std::path::Path;

use parquet::basic::Type as PhysicalType;
use parquet::file::reader::{FileReader, SerializedFileReader};
use serde_json::{json, Map, Value};

use crate::bundle::{Bundle, TABLES};
use crate::schema_version::embedded_schema_version;
use crate::sha256::hex_digest;
use crate::skipped::SKIPPED_FILE;

const DATAPACKAGE_SCHEMA_V2: &str = "https://datapackage.org/profiles/2.0/datapackage.json";
const PARQUET_MEDIATYPE: &str = "application/vnd.apache.parquet";

pub(crate) fn export_datapackage(
    bundle: &Bundle,
    bundle_dir: &Path,
    base_url: Option<&str>,
) -> Result<String, String> {
    let schema_ver = embedded_schema_version();
    let mut resources = Vec::new();

    let candidates = TABLES.iter().copied().chain(std::iter::once(SKIPPED_FILE));

    for file_name in candidates {
        let path = bundle_dir.join(file_name);
        if !path.is_file() {
            continue;
        }
        resources.push(build_parquet_resource(file_name, &path, base_url)?);
    }

    let mut root = Map::new();
    root.insert(
        "$schema".to_owned(),
        Value::String(DATAPACKAGE_SCHEMA_V2.to_owned()),
    );
    root.insert("name".to_owned(), Value::String(bundle.snapshot_id.clone()));
    root.insert("version".to_owned(), Value::String(schema_ver.clone()));
    root.insert("resources".to_owned(), Value::Array(resources));
    root.insert(
        "priora:metadata".to_owned(),
        json!({
            "manifest_format": "priora-static-bundle",
            "manifest_format_version": "1",
            "schema_version": schema_ver,
            "snapshot_id": bundle.snapshot_id,
        }),
    );

    let mut rendered = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|err| format!("error: cannot serialize datapackage.json: {err}"))?;
    rendered.push('\n');
    Ok(rendered)
}

fn build_parquet_resource(
    file_name: &str,
    path: &Path,
    base_url: Option<&str>,
) -> Result<Value, String> {
    let bytes =
        fs::read(path).map_err(|err| format!("error: cannot read '{}': {err}", path.display()))?;
    let sha256 = hex_digest(&bytes);
    let file = fs::File::open(path)
        .map_err(|err| format!("error: cannot open '{}': {err}", path.display()))?;
    let reader = SerializedFileReader::new(file)
        .map_err(|err| format!("error: invalid Parquet file '{}': {err}", path.display()))?;
    let meta = reader.metadata().file_metadata();
    let row_count = meta.num_rows();
    let fields: Vec<Value> = meta
        .schema_descr()
        .columns()
        .iter()
        .map(|col| {
            let ty = match col.physical_type() {
                PhysicalType::BOOLEAN => "boolean",
                PhysicalType::INT32 | PhysicalType::INT64 => "integer",
                PhysicalType::FLOAT | PhysicalType::DOUBLE => "number",
                _ => "string",
            };
            json!({
                "name": col.name(),
                "type": ty,
            })
        })
        .collect();

    let mut schema = Map::new();
    schema.insert("fields".to_owned(), Value::Array(fields));

    let resource_name = file_name.strip_suffix(".parquet").unwrap_or(file_name);
    if resource_name == "nodes" {
        schema.insert("primaryKey".to_owned(), json!(["id"]));
    } else if resource_name == "edges" {
        schema.insert(
            "foreignKeys".to_owned(),
            json!([
                {
                    "fields": ["from"],
                    "reference": { "resource": "nodes", "fields": ["id"] }
                },
                {
                    "fields": ["to"],
                    "reference": { "resource": "nodes", "fields": ["id"] }
                }
            ]),
        );
    }

    let mut res = Map::new();
    res.insert("name".to_owned(), Value::String(resource_name.to_owned()));
    res.insert("path".to_owned(), Value::String(file_name.to_owned()));
    res.insert("format".to_owned(), Value::String("parquet".to_owned()));
    res.insert(
        "mediatype".to_owned(),
        Value::String(PARQUET_MEDIATYPE.to_owned()),
    );
    res.insert("bytes".to_owned(), json!(bytes.len()));
    res.insert("hash".to_owned(), Value::String(format!("sha256:{sha256}")));
    res.insert("priora_rows".to_owned(), json!(row_count));
    res.insert("schema".to_owned(), Value::Object(schema));
    if let Some(base) = base_url {
        res.insert(
            "priora:url".to_owned(),
            Value::String(format!("{base}/{file_name}")),
        );
    }
    Ok(Value::Object(res))
}
