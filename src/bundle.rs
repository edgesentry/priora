use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::attribution::{validate_attribution_bytes, ATTRIBUTION_FILE};
use crate::conflict::{evaluate_conflict, ClaimEvidenceKind, ConflictClaim};
use crate::front_matter::MAX_LICENSE_RAW_LEN;
use crate::json::{obj, serialize_snapshot, string_value, Json, Parser};
use crate::parquet::{is_typed_integer_column, read_table, TableRow};
use crate::robot_profile::matches_resolved_robot;
use crate::schema::{check_texts, is_rfc3339_utc_seconds};
use crate::skipped::SKIPPED_FILE;

const FORMAT: &str = "priora-static-bundle";
pub(crate) const LOCAL_OVERLAY_PREFIX: &str = "local:";
pub(crate) const TABLES: [&str; 3] = ["nodes.parquet", "edges.parquet", "conflicts.parquet"];

pub(crate) struct Bundle {
    pub(crate) snapshot_id: String,
    pub(crate) nodes: Vec<TableRow>,
    pub(crate) edges: Vec<TableRow>,
    pub(crate) conflicts: Vec<TableRow>,
}

fn cell(row: &TableRow, column: &str) -> Json {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
        .map(string_value)
        .unwrap_or(Json::Null)
}

// Conflicts stay out of the schema document: their table shape is checked below.
fn snapshot_json(nodes: &[TableRow], edges: &[TableRow]) -> Json {
    let nodes = nodes
        .iter()
        .map(|row| {
            let mut fields = vec![
                ("id".to_owned(), cell(row, "id")),
                ("kind".to_owned(), cell(row, "kind")),
            ];
            for (key, value) in row {
                if key != "id" && key != "kind" {
                    if let Some(value) = value {
                        let cell_value =
                            if is_typed_integer_column(key) && value.parse::<i64>().is_ok() {
                                Json::Num(value.clone())
                            } else {
                                string_value(value)
                            };
                        fields.push((key.clone(), cell_value));
                    }
                }
            }
            Json::Obj(fields)
        })
        .collect();
    let edges = edges
        .iter()
        .map(|row| {
            let mut fields = vec![
                ("from", cell(row, "from")),
                ("to", cell(row, "to")),
                ("relation", cell(row, "relation")),
                ("asserting_source", cell(row, "asserting_source")),
            ];
            if let Some(retrieved_at) = column_text(row, "retrieved_at") {
                fields.push(("retrieved_at", string_value(retrieved_at)));
            }
            obj(fields)
        })
        .collect();
    obj(vec![
        ("nodes", Json::Arr(nodes)),
        ("edges", Json::Arr(edges)),
        ("conflicts", Json::Arr(Vec::new())),
    ])
}

fn column_text<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
}

fn model_readme_blob_is_recorded(model: &TableRow, asserting_source: &str) -> bool {
    if column_text(model, "kind") != Some("Model") {
        return false;
    }
    let Some(base) = column_text(model, "source_url") else {
        return false;
    };
    asserting_source.starts_with(base)
        && asserting_source.contains("/blob/")
        && asserting_source.ends_with("/README.md")
}

fn edge_asserting_source_is_grounded(
    from_row: Option<&TableRow>,
    to_row: Option<&TableRow>,
    relation: &str,
    source: &str,
) -> bool {
    let mut urls = Vec::new();
    if let Some(row) = from_row {
        urls.extend(node_recorded_urls(row));
        if relation == "derived_from" && model_readme_blob_is_recorded(row, source) {
            return true;
        }
    }
    if let Some(row) = to_row {
        urls.extend(node_recorded_urls(row));
    }
    urls.iter().any(|url| url == source)
}

fn is_valid_https_url(url: &str) -> bool {
    if url
        .bytes()
        .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let Some((authority, _path)) = rest.split_once('/') else {
        return false;
    };
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('?')
        || authority.contains('#')
    {
        return false;
    }
    let host = if let Some(ipv6_rest) = authority.strip_prefix('[') {
        let Some((host, after)) = ipv6_rest.split_once(']') else {
            return false;
        };
        if host.is_empty() || !host.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return false;
        }
        if let Some(port) = after.strip_prefix(':') {
            if port.is_empty() || port.parse::<u16>().is_err() {
                return false;
            }
        } else if !after.is_empty() {
            return false;
        }
        host
    } else {
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        if let Some(port) = port {
            if port.is_empty() || port.parse::<u16>().is_err() {
                return false;
            }
        }
        host
    };
    !host.is_empty()
        && !host.starts_with('.')
        && !host.contains("..")
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':'))
}

fn node_recorded_urls(row: &TableRow) -> Vec<String> {
    row.iter()
        .filter_map(|(column, value)| {
            if column == "id" || column == "kind" {
                return None;
            }
            value
                .as_deref()
                .filter(|text| text.starts_with("https://"))
                .map(|url| url.to_owned())
        })
        .collect()
}

// A robot-type conflict blocks a `uses` edge unless a declared claim resolved it
// to the target robot profile.
fn robot_type_disputed(conflicts: &[TableRow], subject: &str, target_robot: &str) -> bool {
    conflicts
        .iter()
        .filter(|row| column_text(row, "subject") == Some(subject))
        .any(|row| {
            let resolved_to_target = column_text(row, "status") == Some("resolved")
                && column_text(row, "resolved_value")
                    .is_some_and(|value| matches_resolved_robot(target_robot, value));
            !resolved_to_target
        })
}

// Evaluation-record assets carry no describes claim of their own: the record that names the
// evaluation also names the environment it ran on, so the `describes` edge shares the source
// of the `run_on` edge from a SimulationEvaluation node to the asset.
fn is_evaluation_record_asset(
    nodes: &[TableRow],
    edges: &[TableRow],
    asset: &str,
    source: &str,
) -> bool {
    edges.iter().any(|edge| {
        column_text(edge, "relation") == Some("run_on")
            && column_text(edge, "to") == Some(asset)
            && column_text(edge, "asserting_source") == Some(source)
            && nodes.iter().any(|node| {
                column_text(node, "id") == column_text(edge, "from")
                    && column_text(node, "kind") == Some("SimulationEvaluation")
            })
    })
}

pub(crate) fn validate_bundle_rows(
    nodes: &[TableRow],
    edges: &[TableRow],
    conflicts: &[TableRow],
) -> Vec<String> {
    let snapshot = serialize_snapshot(&snapshot_json(nodes, edges));
    let schema = crate::embedded::SCHEMA_JSON;
    let mut violations = match check_texts(&snapshot, schema) {
        Ok(_) => Vec::new(),
        Err(message) => message
            .lines()
            .skip(1)
            .map(|line| line.trim_start().to_owned())
            .collect(),
    };

    for row in nodes {
        let id = column_text(row, "id").unwrap_or("<unknown>");
        if let Some(retrieved_at) = column_text(row, "retrieved_at") {
            if !is_rfc3339_utc_seconds(retrieved_at) {
                let message = format!(
                    "node '{id}': property 'retrieved_at' must be a datetime in RFC 3339 UTC with trailing Z (YYYY-MM-DDTHH:MM:SSZ)"
                );
                if !violations.contains(&message) {
                    violations.push(message);
                }
            }
        }
        if let Some(license_raw) = column_text(row, "license_raw") {
            if license_raw.chars().count() > MAX_LICENSE_RAW_LEN {
                violations.push(format!(
                    "node '{id}': license_raw exceeds maximum length of {MAX_LICENSE_RAW_LEN} characters"
                ));
            }
        }
        if column_text(row, "kind") == Some("Dataset") {
            let info_url = column_text(row, "info_json_url");
            let has_info_url = info_url.is_some_and(is_valid_https_url);
            if let Some(url) = info_url {
                if !is_valid_https_url(url) {
                    violations.push(format!(
                        "node '{id}': 'info_json_url' must be an https:// URL with a host and path"
                    ));
                }
            }
            for field in ["robot_type", "total_episodes", "total_tasks"] {
                if column_text(row, field).is_some() && !has_info_url {
                    violations.push(format!(
                        "node '{id}': '{field}' requires an https:// 'info_json_url' asserting source"
                    ));
                }
            }
        }
    }

    for (index, row) in edges.iter().enumerate() {
        match column_text(row, "retrieved_at") {
            None => violations.push(format!("edge {}: missing 'retrieved_at'", index + 1)),
            Some(retrieved_at) if !is_rfc3339_utc_seconds(retrieved_at) => {
                let message = format!(
                    "edge {}: 'retrieved_at' must be a datetime in RFC 3339 UTC with trailing Z (YYYY-MM-DDTHH:MM:SSZ)",
                    index + 1
                );
                if !violations.contains(&message) {
                    violations.push(message);
                }
            }
            Some(_) => {}
        }
        let source = column_text(row, "asserting_source").unwrap_or("");
        if !source.starts_with("https://") {
            violations.push(format!(
                "edge {}: asserting_source must be non-empty and start with https://",
                index + 1
            ));
            continue;
        }
        let from = column_text(row, "from").unwrap_or("");
        let to = column_text(row, "to").unwrap_or("");
        if from.starts_with(LOCAL_OVERLAY_PREFIX) || to.starts_with(LOCAL_OVERLAY_PREFIX) {
            violations.push(format!(
                "edge {}: endpoint carries forbidden local overlay prefix '{LOCAL_OVERLAY_PREFIX}'",
                index + 1
            ));
        }
        let relation = column_text(row, "relation").unwrap_or("");
        let from_row = nodes
            .iter()
            .find(|row| column_text(row, "id") == Some(from));
        let to_row = nodes.iter().find(|row| column_text(row, "id") == Some(to));
        if !edge_asserting_source_is_grounded(from_row, to_row, relation, source) {
            violations.push(format!(
                "edge {}: asserting_source '{source}' is not recorded on either endpoint",
                index + 1
            ));
            continue;
        }
        let unbacked_reason = match relation {
            "uses" => {
                let declared =
                    from_row.and_then(|row| column_text(row, "info_json_url")) == Some(source);
                let subject = format!("robot type of {from}");
                if !declared {
                    Some("asserting_source does not equal the from-node's info_json_url")
                } else if robot_type_disputed(conflicts, &subject, to) {
                    Some("the from-node's robot type is disputed")
                } else {
                    None
                }
            }
            "describes" => {
                let kind = from_row.and_then(|row| column_text(row, "describes_evidence_kind"));
                let backed = match kind {
                    Some(kind) => {
                        matches!(
                            ClaimEvidenceKind::parse(kind),
                            Some(
                                ClaimEvidenceKind::DeclaredStructuredField
                                    | ClaimEvidenceKind::StatedInProse
                            )
                        ) && from_row.and_then(|row| column_text(row, "describes_asserting_source"))
                            == Some(source)
                    }
                    None => is_evaluation_record_asset(nodes, edges, from, source),
                };
                if backed {
                    None
                } else {
                    Some("missing matching declared or stated describes evidence")
                }
            }
            "has_task" => {
                let backed =
                    from_row.and_then(|row| column_text(row, "tasks_parquet_url")) == Some(source);
                if backed {
                    None
                } else {
                    Some("asserting_source does not equal the Dataset's tasks_parquet_url")
                }
            }
            _ => None,
        };
        if let Some(reason) = unbacked_reason {
            violations.push(format!(
                "edge {}: '{relation}' edge from '{from}' is not backed by a declared or stated claim ({reason})",
                index + 1
            ));
        }
    }
    type ConflictGroupKey = (String, String);
    type ConflictMeta = (String, Option<String>, Option<String>, Option<String>);
    let mut conflict_groups: BTreeMap<ConflictGroupKey, (ConflictMeta, Vec<ConflictClaim>)> =
        BTreeMap::new();
    for (index, row) in conflicts.iter().enumerate() {
        let value = |column| {
            row.iter()
                .find(|(key, _)| key == column)
                .and_then(|(_, value)| value.as_deref())
        };
        let status = value("status");
        if !matches!(status, Some("unresolved" | "resolved")) {
            violations.push(format!(
                "conflict row {}: status must be 'unresolved' or 'resolved'",
                index + 1
            ));
        }
        for column in [
            "conflict_id",
            "subject",
            "claim_value",
            "claim_source_url",
            "claim_evidence_kind",
        ] {
            if value(column).is_none() {
                violations.push(format!(
                    "conflict row {}: '{column}' must be non-null",
                    index + 1
                ));
            }
        }
        let parsed_kind = match value("claim_evidence_kind") {
            Some(raw) => match ClaimEvidenceKind::parse(raw) {
                Some(kind) => Some(kind),
                None => {
                    violations.push(format!(
                        "conflict row {}: unknown claim_evidence_kind '{raw}'",
                        index + 1
                    ));
                    None
                }
            },
            None => None,
        };
        if let Some(id) = value("conflict_id") {
            if id.starts_with(LOCAL_OVERLAY_PREFIX) {
                violations.push(format!(
                    "conflict row {}: conflict_id '{id}' carries forbidden local overlay prefix '{LOCAL_OVERLAY_PREFIX}'",
                    index + 1
                ));
            }
        }
        if let (
            Some(id),
            Some(subject),
            Some(status),
            Some(claim_value),
            Some(claim_source_url),
            Some(evidence_kind),
        ) = (
            value("conflict_id"),
            value("subject"),
            status,
            value("claim_value"),
            value("claim_source_url"),
            parsed_kind,
        ) {
            let meta = (
                status.to_owned(),
                value("resolution_rule").map(str::to_owned),
                value("resolved_value").map(str::to_owned),
                value("resolved_source_url").map(str::to_owned),
            );
            let claim = ConflictClaim {
                value: claim_value.to_owned(),
                source_url: claim_source_url.to_owned(),
                evidence_kind,
            };
            let key = (id.to_owned(), subject.to_owned());
            match conflict_groups.get_mut(&key) {
                Some((existing_meta, claims)) => {
                    if *existing_meta != meta {
                        violations.push(format!(
                            "conflict row {}: conflict '{id}' has inconsistent status/resolution metadata across claim rows",
                            index + 1
                        ));
                    }
                    claims.push(claim);
                }
                None => {
                    conflict_groups.insert(key, (meta, vec![claim]));
                }
            }
        }
    }
    for ((id, _), ((status, rule, resolved_value, resolved_source_url), claims)) in conflict_groups
    {
        let expected = evaluate_conflict(&claims);
        if status != expected.status
            || rule.as_deref() != expected.resolution_rule
            || resolved_value != expected.resolved_value
            || resolved_source_url != expected.resolved_source_url
        {
            violations.push(format!(
                "conflict '{id}': status/resolution does not match evidence-kind resolution rule (expected status '{}')",
                expected.status
            ));
        }
    }
    for (index, row) in nodes.iter().enumerate() {
        if let Some(id) = column_text(row, "id") {
            if id.starts_with(LOCAL_OVERLAY_PREFIX) {
                violations.push(format!(
                    "node {}: id '{id}' carries forbidden local overlay prefix '{LOCAL_OVERLAY_PREFIX}'",
                    index + 1
                ));
            }
        }
        for (column, value) in row {
            if column == "id" || column == "kind" {
                continue;
            }
            let Some(value) = value else { continue };
            let lower = column.to_ascii_lowercase();
            if lower.contains("video") || lower.contains("weights") {
                violations.push(format!(
                    "node {}: property '{column}' names forbidden video/weights metadata",
                    index + 1
                ));
            }
            if value.len() > 2000 {
                violations.push(format!(
                    "node {}: property '{column}' is {} bytes; the limit is 2000",
                    index + 1,
                    value.len()
                ));
            }
        }
    }
    violations
}

fn ensure_valid(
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

fn bundle_path(dir: &str, name: &str) -> PathBuf {
    Path::new(dir).join(name)
}

fn manifest(snapshot_id: &str, counts: &[usize; 3]) -> Json {
    let tables = TABLES
        .iter()
        .zip(counts.iter())
        .map(|(name, count)| {
            (
                (*name).to_owned(),
                obj(vec![("rows", Json::Num(count.to_string()))]),
            )
        })
        .collect();
    obj(vec![
        ("format", string_value(FORMAT)),
        ("format_version", string_value("1")),
        ("snapshot_id", string_value(snapshot_id)),
        ("tables", Json::Obj(tables)),
    ])
}

pub(crate) fn validate_snapshot_id(snapshot_id: &str) -> Result<(), String> {
    if snapshot_id.is_empty()
        || snapshot_id.starts_with('.')
        || !snapshot_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "error: invalid snapshot id '{snapshot_id}': must start with a letter, digit, '_' or '-' and use only ASCII letters, digits, '.', '_', and '-'"
        ));
    }
    Ok(())
}

pub(crate) fn bundle(
    parquet_dir: &str,
    bundle_dir: &str,
    snapshot_id: &str,
) -> Result<String, String> {
    validate_snapshot_id(snapshot_id)?;
    let nodes = read_table(&bundle_path(parquet_dir, TABLES[0]).to_string_lossy())?;
    let edges = read_table(&bundle_path(parquet_dir, TABLES[1]).to_string_lossy())?;
    let conflicts = read_table(&bundle_path(parquet_dir, TABLES[2]).to_string_lossy())?;
    ensure_valid(parquet_dir, &nodes, &edges, &conflicts)?;

    let manifest_path = bundle_path(bundle_dir, "manifest.json");
    if manifest_path.exists() {
        return Err(format!(
            "error: bundle directory '{bundle_dir}' already contains manifest.json"
        ));
    }
    fs::create_dir_all(bundle_dir).map_err(|error| {
        format!("error: cannot create bundle directory '{bundle_dir}': {error}")
    })?;
    for table in TABLES {
        let source = bundle_path(parquet_dir, table);
        let destination = bundle_path(bundle_dir, table);
        fs::copy(&source, &destination).map_err(|error| {
            format!(
                "error: cannot copy '{}' to '{}': {error}",
                source.display(),
                destination.display()
            )
        })?;
    }
    let skipped_source = bundle_path(parquet_dir, SKIPPED_FILE);
    if skipped_source.is_file() {
        let destination = bundle_path(bundle_dir, SKIPPED_FILE);
        fs::copy(&skipped_source, &destination).map_err(|error| {
            format!(
                "error: cannot copy '{}' to '{}': {error}",
                skipped_source.display(),
                destination.display()
            )
        })?;
    }
    let attribution_source = bundle_path(parquet_dir, ATTRIBUTION_FILE);
    if attribution_source.is_file() {
        let bytes = fs::read(&attribution_source).map_err(|error| {
            format!(
                "error: cannot read '{}': {error}",
                attribution_source.display()
            )
        })?;
        validate_attribution_bytes(&bytes, &attribution_source.display().to_string())?;
        let destination = bundle_path(bundle_dir, ATTRIBUTION_FILE);
        fs::write(&destination, bytes)
            .map_err(|error| format!("error: cannot write '{}': {error}", destination.display()))?;
    }
    let counts = [nodes.len(), edges.len(), conflicts.len()];
    fs::write(
        &manifest_path,
        serialize_snapshot(&manifest(snapshot_id, &counts)),
    )
    .map_err(|error| {
        format!(
            "error: cannot write manifest '{}': {error}",
            manifest_path.display()
        )
    })?;
    Ok(format!(
        "Bundled {snapshot_id}: nodes {}, edges {}, conflicts {} -> {bundle_dir}\n",
        counts[0], counts[1], counts[2]
    ))
}

fn manifest_text<'a>(doc: &'a Json, key: &str, path: &str) -> Result<&'a str, String> {
    doc.get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: manifest '{path}' has no '{key}' string"))
}

fn expected_rows(doc: &Json, table: &str, path: &str) -> Result<usize, String> {
    let value = doc
        .get("tables")
        .and_then(|tables| tables.get(table))
        .and_then(|entry| entry.get("rows"));
    match value {
        Some(Json::Num(count)) => count.parse::<usize>().map_err(|_| {
            format!("error: manifest '{path}' has an invalid row count for '{table}'")
        }),
        _ => Err(format!(
            "error: manifest '{path}' has no row count for '{table}'"
        )),
    }
}

fn read_checked_table(
    table: &str,
    manifest: &Json,
    manifest_label: &str,
    read_one: &mut impl FnMut(&str) -> Result<(String, Vec<TableRow>), String>,
) -> Result<Vec<TableRow>, String> {
    let expected = expected_rows(manifest, table, manifest_label)?;
    let (label, rows) = read_one(table)?;
    if rows.len() != expected {
        return Err(format!(
            "error: table '{label}' row count mismatch: manifest rows {expected}, parquet rows {}",
            rows.len()
        ));
    }
    Ok(rows)
}

pub(crate) fn load_bundle_with(
    place: &str,
    manifest_label: &str,
    manifest_raw: &str,
    mut read_one: impl FnMut(&str) -> Result<(String, Vec<TableRow>), String>,
) -> Result<Bundle, String> {
    let doc = Parser::new(manifest_raw)
        .parse()
        .map_err(|error| format!("error: invalid manifest '{manifest_label}': {error}"))?;
    let format = manifest_text(&doc, "format", manifest_label)?;
    if format != FORMAT {
        return Err(format!(
            "error: manifest '{manifest_label}' has format '{format}', expected '{FORMAT}'"
        ));
    }
    let version = manifest_text(&doc, "format_version", manifest_label)?;
    if version != "1" {
        return Err(format!(
            "error: manifest '{manifest_label}' has format_version '{version}', expected '1'"
        ));
    }
    let snapshot_id = manifest_text(&doc, "snapshot_id", manifest_label)?.to_owned();
    let nodes = read_checked_table(TABLES[0], &doc, manifest_label, &mut read_one)?;
    let edges = read_checked_table(TABLES[1], &doc, manifest_label, &mut read_one)?;
    let conflicts = read_checked_table(TABLES[2], &doc, manifest_label, &mut read_one)?;
    ensure_valid(place, &nodes, &edges, &conflicts)?;
    Ok(Bundle {
        snapshot_id,
        nodes,
        edges,
        conflicts,
    })
}

pub(crate) fn load_bundle(dir: &str) -> Result<Bundle, String> {
    let path = bundle_path(dir, "manifest.json");
    let path_text = path.display().to_string();
    let raw = fs::read_to_string(&path)
        .map_err(|error| format!("error: cannot read manifest '{path_text}': {error}"))?;
    load_bundle_with(dir, &path_text, &raw, |table| {
        let table_path = bundle_path(dir, table);
        let label = table_path.display().to_string();
        let rows = read_table(&label)?;
        Ok((label, rows))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type Rows = (Vec<TableRow>, Vec<TableRow>, Vec<TableRow>);

    fn rows(name: &str) -> Rows {
        let dir = format!("{}/fixtures/bundles/{name}", env!("CARGO_MANIFEST_DIR"));
        let read = |table| read_table(&format!("{dir}/{table}.parquet")).expect("recorded table");
        (read("nodes"), read("edges"), read("conflicts"))
    }

    fn set(row: &mut TableRow, column: &str, value: &str) {
        row.iter_mut()
            .find(|(key, _)| key == column)
            .expect("recorded column")
            .1 = Some(value.to_owned());
    }

    fn assert_bad(rows: &Rows, needle: &str) {
        let violations = validate_bundle_rows(&rows.0, &rows.1, &rows.2);
        assert!(
            violations.iter().any(|message| message.contains(needle)),
            "missing {needle:?} in {violations:?}"
        );
    }

    #[test]
    fn recorded_bundles_are_valid() {
        for name in [
            "so101-pinned",
            "so101-search",
            "latchbench-so101",
            "so101-evaluation-sources",
            "so101-hardware-validations",
            "so100-so101-two-robot",
        ] {
            let rows = rows(name);
            assert_eq!(
                validate_bundle_rows(&rows.0, &rows.1, &rows.2),
                Vec::<String>::new()
            );
        }
    }

    #[test]
    fn unknown_node_property_is_rejected() {
        let mut rows = rows("so101-pinned");
        rows.0[0].push(("mystery".to_owned(), Some("x".to_owned())));
        assert_bad(&rows, "unknown property 'mystery'");
    }

    #[test]
    fn empty_edge_source_is_rejected() {
        let mut rows = rows("so101-pinned");
        set(&mut rows.1[0], "asserting_source", "");
        assert_bad(&rows, "asserting_source must be non-empty");
    }

    #[test]
    fn non_https_edge_source_is_rejected() {
        let mut rows = rows("so101-pinned");
        set(
            &mut rows.1[0],
            "asserting_source",
            "http://example.com/claim",
        );
        assert_bad(&rows, "start with https://");
    }

    #[test]
    fn missing_edge_endpoint_is_rejected() {
        let mut rows = rows("so101-pinned");
        set(&mut rows.1[0], "to", "missing-node");
        assert_bad(&rows, "'to' endpoint 'missing-node' not found");
    }

    #[test]
    fn ungrounded_edge_asserting_source_is_rejected() {
        let mut rows = rows("so101-pinned");
        set(
            &mut rows.1[0],
            "asserting_source",
            "https://example.com/invented-ungrounded-assertion",
        );
        assert_bad(&rows, "not recorded on either endpoint");
    }

    #[test]
    fn status_that_disagrees_with_claim_evidence_is_rejected() {
        let mut rows = rows("so101-pinned");
        for row in &mut rows.2 {
            if column_text(row, "conflict_id") == Some("dataset-robot-type") {
                set(row, "status", "unresolved");
            }
        }
        assert_bad(&rows, "does not match evidence-kind resolution rule");
    }

    #[test]
    fn video_property_is_rejected() {
        let mut rows = rows("so101-pinned");
        rows.0[0].push((
            "video_url".to_owned(),
            Some("https://example.com/v".to_owned()),
        ));
        assert_bad(&rows, "forbidden video/weights metadata");
    }

    #[test]
    fn local_overlay_rows_are_rejected() {
        let mut node_rows = rows("so101-pinned");
        set(&mut node_rows.0[0], "id", "local:probe");
        assert_bad(&node_rows, "local:");

        let mut edge_rows = rows("so101-pinned");
        set(&mut edge_rows.1[0], "from", "local:probe");
        assert_bad(&edge_rows, "local:");

        let mut conflict_rows = rows("so101-pinned");
        set(&mut conflict_rows.2[0], "conflict_id", "local:probe");
        assert_bad(&conflict_rows, "local:");
    }

    #[test]
    fn bundle_validation_rejects_missing_and_non_z_retrieved_at_on_nodes_and_edges() {
        // Missing (null) retrieved_at on an edge must be rejected.
        let mut missing_edge_ts = rows("so101-pinned");
        missing_edge_ts.1[0]
            .iter_mut()
            .find(|(key, _)| key == "retrieved_at")
            .expect("retrieved_at column")
            .1 = None;
        assert_bad(&missing_edge_ts, "missing 'retrieved_at'");

        // Absent retrieved_at column on an edge must be rejected.
        let mut dropped_edge_col = rows("so101-pinned");
        dropped_edge_col.1[0].retain(|(key, _)| key != "retrieved_at");
        assert_bad(&dropped_edge_col, "missing 'retrieved_at'");

        // Non-Z numeric offsets, fractional seconds, lowercase z, and impossible dates on edges.
        for bad in [
            "2026-12-01T10:38:30+00:00",
            "2026-12-01T10:38:30+09:00",
            "2026-12-01T10:38:30-05:00",
            "2026-12-01T10:38:30.000Z",
            "2026-12-01T10:38:30z",
            "2026-02-29T10:38:30Z",
        ] {
            let mut bad_edge = rows("so101-pinned");
            set(&mut bad_edge.1[0], "retrieved_at", bad);
            assert_bad(&bad_edge, "trailing Z");
        }

        // Non-Z numeric offsets and fractional seconds on nodes must also be rejected.
        for bad in [
            "2026-12-01T10:38:30+00:00",
            "2026-12-01T10:38:30+09:00",
            "2026-12-01T10:38:30.123Z",
            "2026-12-01T10:38:30z",
        ] {
            let mut bad_node = rows("so101-pinned");
            set(&mut bad_node.0[0], "retrieved_at", bad);
            assert_bad(&bad_node, "trailing Z");
        }
    }
}
