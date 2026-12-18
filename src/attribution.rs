//! Source attribution sidecar (`attribution.json`) for published snapshots.
//!
//! Names every upstream catalog and collected dataset-level source node alongside
//! its public `source_url` and asserted license (`"unasserted"` when the upstream
//! source declares no license — never guessed). Shared `Task` nodes are omitted.
//! Carries only short, bounded metadata and never dataset files, videos, weights,
//! or page bodies.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::json::{obj, serialize_snapshot, string_value, Json, Parser};
use crate::parquet::TableRow;

pub const ATTRIBUTION_FILE: &str = "attribution.json";
const ATTRIBUTION_FORMAT: &str = "priora-attribution";
const ATTRIBUTION_VERSION: &str = "1";
const MAX_FIELD_LEN: usize = 256;
const MAX_URL_LEN: usize = 512;

/// Upstream public catalogs queried by the scheduled collection.
const CATALOG_SOURCES: &[(&str, &str, &str)] = &[
    (
        "Hugging Face Hub (LeRobot datasets and models)",
        "https://huggingface.co",
        "per-repository (see source entries)",
    ),
    (
        "GitHub public repositories",
        "https://github.com",
        "per-repository (see source entries)",
    ),
    (
        "MuJoCo Menagerie",
        "https://github.com/google-deepmind/mujoco_menagerie",
        "Apache-2.0",
    ),
    (
        "TheRobotStudio/SO-ARM100",
        "https://github.com/TheRobotStudio/SO-ARM100",
        "Apache-2.0",
    ),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionEntry {
    pub id: String,
    pub kind: String,
    pub source_url: String,
    pub license: String,
    pub license_raw: Option<String>,
}

fn cell<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(name, _)| name == column)
        .and_then(|(_, value)| value.as_deref())
        .filter(|value| !value.is_empty())
}

fn is_https_url(url: &str) -> bool {
    url.starts_with("https://")
        && url.len() > "https://".len()
        && !url
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
}

/// Build deterministic attribution entries from the collected `nodes.parquet` rows.
pub fn build_attribution_entries(nodes: &[TableRow]) -> Result<Vec<AttributionEntry>, String> {
    let mut by_id: BTreeMap<String, AttributionEntry> = BTreeMap::new();
    for row in nodes {
        let Some(id) = cell(row, "id") else {
            continue;
        };
        let Some(kind) = cell(row, "kind") else {
            continue;
        };
        if kind == "Task" {
            continue;
        }
        let Some(source_url) = cell(row, "source_url") else {
            continue;
        };
        if !is_https_url(source_url) {
            return Err(format!(
                "error: attribution entry '{id}' has non-https source_url '{source_url}'"
            ));
        }
        let license = cell(row, "license").unwrap_or("unasserted").to_owned();
        let license_raw = cell(row, "license_raw").map(str::to_owned);
        by_id.insert(
            id.to_owned(),
            AttributionEntry {
                id: id.to_owned(),
                kind: kind.to_owned(),
                source_url: source_url.to_owned(),
                license,
                license_raw,
            },
        );
    }
    Ok(by_id.into_values().collect())
}

/// Serialize the full `attribution.json` document deterministically.
pub fn render_attribution_json(nodes: &[TableRow]) -> Result<String, String> {
    let entries = build_attribution_entries(nodes)?;
    let catalogs = CATALOG_SOURCES
        .iter()
        .map(|(name, source_url, license)| {
            obj(vec![
                ("name", string_value(name)),
                ("source_url", string_value(source_url)),
                ("license", string_value(license)),
            ])
        })
        .collect::<Vec<_>>();
    let sources = entries
        .into_iter()
        .map(|entry| {
            let mut fields = vec![
                ("id", string_value(&entry.id)),
                ("kind", string_value(&entry.kind)),
                ("source_url", string_value(&entry.source_url)),
                ("license", string_value(&entry.license)),
            ];
            if let Some(raw) = entry.license_raw {
                fields.push(("license_raw", string_value(&raw)));
            }
            obj(fields)
        })
        .collect::<Vec<_>>();
    let doc = obj(vec![
        ("format", string_value(ATTRIBUTION_FORMAT)),
        ("version", string_value(ATTRIBUTION_VERSION)),
        ("catalogs", Json::Arr(catalogs)),
        ("sources", Json::Arr(sources)),
    ]);
    Ok(serialize_snapshot(&doc))
}

/// Write `attribution.json` into `out_dir`.
pub fn write_attribution_file(out_dir: &str, nodes: &[TableRow]) -> Result<(), String> {
    let text = render_attribution_json(nodes)?;
    validate_attribution_bytes(text.as_bytes(), ATTRIBUTION_FILE)?;
    let path = Path::new(out_dir).join(ATTRIBUTION_FILE);
    fs::write(&path, text)
        .map_err(|error| format!("error: cannot write '{}': {error}", path.display()))
}

fn check_bounded_str<'a>(
    item: &'a Json,
    field: &str,
    max_len: usize,
    context: &str,
) -> Result<&'a str, String> {
    let value = item
        .get(field)
        .and_then(Json::as_str)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("error: {context} is missing a non-empty '{field}' string"))?;
    let length = value.chars().count();
    if length > max_len {
        return Err(format!(
            "error: {context} field '{field}' has {length} characters, limit is {max_len}"
        ));
    }
    Ok(value)
}

/// Validate `attribution.json` bytes before bundling or publishing.
pub fn validate_attribution_bytes(bytes: &[u8], source: &str) -> Result<(), String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| format!("error: invalid attribution file '{source}': not UTF-8"))?;
    let doc = Parser::new(text)
        .parse()
        .map_err(|error| format!("error: invalid attribution file '{source}': {error}"))?;
    let format = check_bounded_str(&doc, "format", MAX_FIELD_LEN, source)?;
    if format != ATTRIBUTION_FORMAT {
        return Err(format!(
            "error: invalid attribution file '{source}': expected format '{ATTRIBUTION_FORMAT}', found '{format}'"
        ));
    }
    let version = check_bounded_str(&doc, "version", MAX_FIELD_LEN, source)?;
    if version != ATTRIBUTION_VERSION {
        return Err(format!(
            "error: invalid attribution file '{source}': expected version '{ATTRIBUTION_VERSION}', found '{version}'"
        ));
    }
    let catalogs = doc.get("catalogs").and_then(Json::as_arr).ok_or_else(|| {
        format!("error: invalid attribution file '{source}': missing 'catalogs' array")
    })?;
    if catalogs.is_empty() {
        return Err(format!(
            "error: invalid attribution file '{source}': 'catalogs' array must not be empty"
        ));
    }
    for (index, item) in catalogs.iter().enumerate() {
        let context = format!("{source} catalog #{}", index + 1);
        check_bounded_str(item, "name", MAX_FIELD_LEN, &context)?;
        let url = check_bounded_str(item, "source_url", MAX_URL_LEN, &context)?;
        if !is_https_url(url) {
            return Err(format!(
                "error: {context} source_url '{url}' must start with https://"
            ));
        }
        check_bounded_str(item, "license", MAX_FIELD_LEN, &context)?;
    }
    let sources = doc.get("sources").and_then(Json::as_arr).ok_or_else(|| {
        format!("error: invalid attribution file '{source}': missing 'sources' array")
    })?;
    for (index, item) in sources.iter().enumerate() {
        let context = format!("{source} source #{}", index + 1);
        let Some(entries) = item.as_obj() else {
            return Err(format!("error: {context} must be a JSON object"));
        };
        for (key, _) in entries {
            if !matches!(
                key.as_str(),
                "id" | "kind" | "source_url" | "license" | "license_raw"
            ) {
                return Err(format!(
                    "error: {context} carries forbidden attribution field '{key}'"
                ));
            }
        }
        check_bounded_str(item, "id", MAX_FIELD_LEN, &context)?;
        let kind = check_bounded_str(item, "kind", MAX_FIELD_LEN, &context)?;
        if kind == "Task" {
            return Err(format!(
                "error: {context} has kind 'Task'; shared task nodes are not attribution entries"
            ));
        }
        let url = check_bounded_str(item, "source_url", MAX_URL_LEN, &context)?;
        if !is_https_url(url) {
            return Err(format!(
                "error: {context} source_url '{url}' must start with https://"
            ));
        }
        check_bounded_str(item, "license", MAX_FIELD_LEN, &context)?;
        if let Some(raw) = item.get("license_raw") {
            let Some(text) = raw.as_str() else {
                return Err(format!("error: {context} 'license_raw' must be a string"));
            };
            if text.chars().count() > MAX_FIELD_LEN {
                return Err(format!(
                    "error: {context} field 'license_raw' exceeds {MAX_FIELD_LEN} characters"
                ));
            }
        }
    }
    Ok(())
}
