use serde_json::Value;

use crate::embedded::PUBLISH_ALLOWLIST_JSON;
use crate::parquet::TableRow;
use crate::skipped::{SkipReason, SKIPPED_FILE};

fn column_text<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(name, _)| name == column)
        .and_then(|(_, value)| value.as_deref())
}

fn row_id(table: &str, row: &TableRow) -> String {
    let id = |column| column_text(row, column).unwrap_or("<unknown>");
    match table {
        "nodes.parquet" | SKIPPED_FILE => id("id").to_owned(),
        "conflicts.parquet" => id("conflict_id").to_owned(),
        "search-index.parquet" => id("id").to_owned(),
        "edges.parquet" => format!("{} -[{}]-> {}", id("from"), id("relation"), id("to")),
        _ => "<unknown>".to_owned(),
    }
}

fn check_table(
    table: &str,
    rows: &[TableRow],
    rules: &Value,
    default_max_len: usize,
    violations: &mut Vec<String>,
) {
    let columns = rules["columns"]
        .as_object()
        .expect("embedded publish allow-list table columns");
    for row in rows {
        let id = row_id(table, row);
        for (column, value) in row {
            let Some(rule) = columns.get(column) else {
                violations.push(format!(
                    "{table}: row '{id}' column '{column}' is not on the publish allow-list"
                ));
                continue;
            };
            let limit = rule["max_len"].as_u64().map_or(default_max_len, |limit| {
                usize::try_from(limit).expect("publish allow-list limit fits in usize")
            });
            if let Some(value) = value {
                let length = value.chars().count();
                if length > limit {
                    violations.push(format!(
                        "{table}: row '{id}' column '{column}' has {length} characters, limit is {limit}"
                    ));
                }
                if table == SKIPPED_FILE && column == "reason" && SkipReason::parse(value).is_err()
                {
                    violations.push(format!(
                        "{table}: row '{id}' column 'reason' has unknown reason code '{value}'"
                    ));
                }
                if let Some(required) = rule["requires"].as_str() {
                    if !column_text(row, required).is_some_and(|text| !text.is_empty()) {
                        violations.push(format!(
                            "{table}: row '{id}' column '{column}' requires '{required}' to be non-null and non-empty"
                        ));
                    }
                }
            }
        }
    }
}

pub(crate) fn search_index_violations(rows: &[TableRow]) -> Vec<String> {
    let allowlist: Value = serde_json::from_str(PUBLISH_ALLOWLIST_JSON)
        .expect("embedded publish allow-list must be valid JSON");
    let default_max_len = allowlist["default_max_len"]
        .as_u64()
        .and_then(|limit| usize::try_from(limit).ok())
        .expect("embedded publish allow-list default_max_len");
    let mut violations = Vec::new();
    check_table(
        "search-index.parquet",
        rows,
        &allowlist["tables"]["search-index.parquet"],
        default_max_len,
        &mut violations,
    );
    violations
}

pub(crate) fn publish_violations(
    nodes: &[TableRow],
    edges: &[TableRow],
    conflicts: &[TableRow],
    skipped: &[TableRow],
) -> Vec<String> {
    let allowlist: Value = serde_json::from_str(PUBLISH_ALLOWLIST_JSON)
        .expect("embedded publish allow-list must be valid JSON");
    let default_max_len = allowlist["default_max_len"]
        .as_u64()
        .and_then(|limit| usize::try_from(limit).ok())
        .expect("embedded publish allow-list default_max_len");
    let tables = allowlist["tables"]
        .as_object()
        .expect("embedded publish allow-list tables");
    let mut violations = Vec::new();
    for (table, rows) in [
        ("nodes.parquet", nodes),
        ("edges.parquet", edges),
        ("conflicts.parquet", conflicts),
        (SKIPPED_FILE, skipped),
    ] {
        check_table(
            table,
            rows,
            tables.get(table).expect("allow-listed bundle table"),
            default_max_len,
            &mut violations,
        );
    }
    violations
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::embedded::SCHEMA_JSON;
    use crate::parquet::read_table;

    fn row(fields: &[(&str, Option<&str>)]) -> TableRow {
        fields
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
            .collect()
    }

    fn set(row: &mut TableRow, column: &str, value: &str) {
        row.iter_mut()
            .find(|(name, _)| name == column)
            .expect("test column")
            .1 = Some(value.to_owned());
    }

    fn bundle_dirs() -> Vec<PathBuf> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/bundles");
        let mut dirs = fs::read_dir(root)
            .expect("bundle fixtures")
            .map(|entry| entry.expect("bundle fixture").path())
            .filter(|path| path.join("manifest.json").is_file())
            .collect::<Vec<_>>();
        dirs.sort();
        dirs
    }

    fn recorded_rows(dir: &Path, table: &str) -> Vec<TableRow> {
        read_table(dir.join(table).to_str().expect("UTF-8 path")).expect("recorded table")
    }

    #[test]
    fn character_limits_include_exact_boundaries() {
        let mut node = row(&[
            ("id", Some("robot:test")),
            ("kind", Some("Robot")),
            ("label", Some(&"é".repeat(256))),
            ("source_url", Some(&"u".repeat(512))),
        ]);
        assert!(publish_violations(&[node.clone()], &[], &[], &[]).is_empty());

        set(&mut node, "label", &"x".repeat(257));
        assert_eq!(
            publish_violations(&[node.clone()], &[], &[], &[]),
            ["nodes.parquet: row 'robot:test' column 'label' has 257 characters, limit is 256"]
        );
        set(&mut node, "label", "short");
        set(&mut node, "source_url", &"u".repeat(513));
        assert_eq!(
            publish_violations(&[node], &[], &[], &[]),
            ["nodes.parquet: row 'robot:test' column 'source_url' has 513 characters, limit is 512"]
        );

        let conflict = row(&[
            ("conflict_id", Some("conflict:test")),
            ("claim_value", Some(&"x".repeat(257))),
            ("claim_source_url", Some("https://example.com/claim")),
        ]);
        assert_eq!(
            publish_violations(&[], &[], &[conflict], &[]),
            ["conflicts.parquet: row 'conflict:test' column 'claim_value' has 257 characters, limit is 256"]
        );
    }

    #[test]
    fn search_index_allowlist_rejects_unknown_and_overlength_columns() {
        let mut index = row(&[
            ("id", Some("dataset:test")),
            ("kind", Some("Dataset")),
            ("label", Some("dataset")),
            ("license", None),
            ("source_url", Some("https://example.com/dataset")),
            ("search_section", Some("unlinked")),
            ("search_rank", Some("000000")),
            ("link_relation", None),
            ("derived_from", None),
            ("asserting_source", None),
            (
                "unresolved_conflicts",
                Some("[[\"conflict:test\",\"subject\"]]"),
            ),
        ]);
        assert!(search_index_violations(&[index.clone()]).is_empty());
        index[10].1 = Some("x".repeat(2049));
        assert_eq!(
            search_index_violations(&[index.clone()]),
            ["search-index.parquet: row 'dataset:test' column 'unresolved_conflicts' has 2049 characters, limit is 2048"]
        );
        index[10].1 = None;
        index.push(("unexpected".to_owned(), Some("x".to_owned())));
        assert!(search_index_violations(&[index])[0].contains("not on the publish allow-list"));
    }

    #[test]
    fn excerpt_columns_require_their_sources() {
        let conflict = row(&[
            ("conflict_id", Some("conflict:test")),
            ("claim_value", Some("short claim")),
            ("claim_source_url", Some("")),
        ]);
        assert_eq!(
            publish_violations(&[], &[], &[conflict], &[]),
            ["conflicts.parquet: row 'conflict:test' column 'claim_value' requires 'claim_source_url' to be non-null and non-empty"]
        );
        let node = row(&[
            ("id", Some("robot:test")),
            ("license_raw", Some("Apache-2.0")),
            ("source_url", None),
        ]);
        assert_eq!(
            publish_violations(&[node], &[], &[], &[]),
            ["nodes.parquet: row 'robot:test' column 'license_raw' requires 'source_url' to be non-null and non-empty"]
        );

        let node_claim = row(&[
            ("id", Some("conflict:node")),
            ("kind", Some("Conflict")),
            ("claim_value", Some("short claim")),
            ("claim_source_url", Some("")),
        ]);
        assert_eq!(
            publish_violations(&[node_claim], &[], &[], &[]),
            ["nodes.parquet: row 'conflict:node' column 'claim_value' requires 'claim_source_url' to be non-null and non-empty"]
        );

        let node_resolved = row(&[
            ("id", Some("conflict:node")),
            ("kind", Some("Conflict")),
            ("resolved_value", Some("short resolved")),
            ("resolved_source_url", None),
        ]);
        assert_eq!(
            publish_violations(&[node_resolved], &[], &[], &[]),
            ["nodes.parquet: row 'conflict:node' column 'resolved_value' requires 'resolved_source_url' to be non-null and non-empty"]
        );

        let conflict_resolved = row(&[
            ("conflict_id", Some("conflict:test")),
            ("resolved_value", Some("short resolved")),
            ("resolved_source_url", Some("")),
        ]);
        assert_eq!(
            publish_violations(&[], &[], &[conflict_resolved], &[]),
            ["conflicts.parquet: row 'conflict:test' column 'resolved_value' requires 'resolved_source_url' to be non-null and non-empty"]
        );
    }

    #[test]
    fn excerpt_columns_on_every_table_require_their_sources() {
        let expected = [
            ("claim_value", "claim_source_url"),
            ("resolved_value", "resolved_source_url"),
            ("license_raw", "source_url"),
        ];
        let doc: Value = serde_json::from_str(PUBLISH_ALLOWLIST_JSON).expect("allow-list JSON");
        for (table_name, table) in doc["tables"].as_object().expect("tables") {
            let columns = table["columns"].as_object().expect("columns");
            for (column, required) in expected {
                if !columns.contains_key(column) {
                    continue;
                }
                assert_eq!(
                    columns[column]["requires"].as_str(),
                    Some(required),
                    "{table_name}.{column} must require {required}"
                );
            }
        }
    }

    #[test]
    fn allowlist_is_well_formed() {
        let doc: Value = serde_json::from_str(PUBLISH_ALLOWLIST_JSON).expect("allow-list JSON");
        let default = doc["default_max_len"].as_u64().expect("default_max_len");
        assert!(default > 0);
        for (table_name, table) in doc["tables"].as_object().expect("tables") {
            let columns = table["columns"].as_object().expect("columns");
            assert!(!columns.is_empty(), "{table_name} has no columns");
            for (column_name, rule) in columns {
                if let Some(limit) = rule.get("max_len") {
                    let limit = limit.as_u64().expect("integer max_len");
                    assert!(limit > default, "{table_name}.{column_name} URL limit");
                }
                if let Some(required) = rule.get("requires") {
                    let required = required.as_str().expect("string requires");
                    assert!(
                        columns.contains_key(required),
                        "{table_name}.{column_name} requires unlisted {required}"
                    );
                }
            }
        }
    }

    #[test]
    fn node_columns_match_schema_and_recorded_bundles_pass() {
        let allowlist: Value = serde_json::from_str(PUBLISH_ALLOWLIST_JSON).expect("allow-list");
        let actual = allowlist["tables"]["nodes.parquet"]["columns"]
            .as_object()
            .expect("node columns")
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        let schema: Value = serde_json::from_str(SCHEMA_JSON).expect("schema");
        let mut expected = BTreeSet::from(["id".to_owned(), "kind".to_owned()]);
        for label in schema["labels"].as_object().expect("labels").values() {
            expected.extend(
                label["properties"]
                    .as_object()
                    .expect("label properties")
                    .keys()
                    .cloned(),
            );
        }
        assert_eq!(actual, expected);

        let mut recorded = BTreeSet::new();
        for dir in bundle_dirs() {
            let nodes = recorded_rows(&dir, "nodes.parquet");
            let edges = recorded_rows(&dir, "edges.parquet");
            let conflicts = recorded_rows(&dir, "conflicts.parquet");
            assert_eq!(
                publish_violations(&nodes, &edges, &conflicts, &[]),
                Vec::<String>::new(),
                "{}",
                dir.display()
            );
            for row in &nodes {
                recorded.extend(row.iter().map(|(column, _)| column.clone()));
                if column_text(row, "license_raw").is_some() {
                    assert!(
                        column_text(row, "source_url").is_some_and(|url| !url.is_empty()),
                        "license_raw without source_url in {}",
                        dir.display()
                    );
                }
            }
        }
        assert!(
            recorded.is_subset(&actual),
            "recorded columns missing from allow-list: {:?}",
            recorded.difference(&actual)
        );
    }

    #[test]
    fn every_recorded_edge_has_an_asserting_source() {
        for dir in bundle_dirs() {
            for row in recorded_rows(&dir, "edges.parquet") {
                assert!(
                    column_text(&row, "asserting_source").is_some_and(|source| !source.is_empty()),
                    "empty asserting_source in {}",
                    dir.display()
                );
            }
        }
    }
}
