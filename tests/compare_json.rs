use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::Field;
use serde_json::{Map, Value};

type TableRow = Vec<(String, Option<String>)>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("priora-compare-json-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }

    fn copy_fixture(&self, name: &str, tag: &str) -> PathBuf {
        let source = fixture(&format!("bundles/{name}"));
        let destination = self.0.join(tag);
        fs::create_dir(&destination).expect("fixture copy directory");
        for entry in fs::read_dir(source).expect("fixture bundle") {
            let entry = entry.expect("fixture entry");
            fs::copy(entry.path(), destination.join(entry.file_name())).expect("fixture file copy");
        }
        destination
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
}

fn priora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .expect("run priora")
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty(), "successful command wrote stderr");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(output.status.code(), Some(2), "stdout: {:?}", output.stdout);
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(needle), "missing {needle:?}:\n{stderr}");
}

fn cell<'a>(row: &'a TableRow, name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.as_deref())
}

fn read_parquet_rows(path: &Path) -> Vec<TableRow> {
    let file = fs::File::open(path).expect("open parquet");
    let reader = SerializedFileReader::new(file).expect("read parquet");
    RowIter::from_file_into(Box::new(reader))
        .map(|row| {
            row.expect("parquet row")
                .get_column_iter()
                .map(|(name, field)| {
                    let value = match field {
                        Field::Str(text) => Some(text.clone()),
                        Field::Null => None,
                        other => panic!("unexpected field {other:?}"),
                    };
                    (name.clone(), value)
                })
                .collect()
        })
        .collect()
}

fn write_parquet_rows(path: &Path, rows: &[TableRow]) {
    let mut present = Vec::new();
    for row in rows {
        for (name, _) in row {
            if !present.iter().any(|seen| seen == name) {
                present.push(name.clone());
            }
        }
    }
    let table = priora::parquet::table_with_production_columns_named(
        path.file_name()
            .and_then(|name| name.to_str())
            .expect("parquet file name"),
        &present,
        rows,
    )
    .expect("production column order");
    priora::parquet::write_table(path.to_str().expect("utf-8 path"), &table).expect("write table");
}

fn write_manifest(dir: &Path, snapshot_id: &str, nodes: usize, edges: usize, conflicts: usize) {
    fs::write(
        dir.join("manifest.json"),
        format!(
            "{{\n  \"format\": \"priora-static-bundle\",\n  \"format_version\": \"1\",\n  \"snapshot_id\": \"{snapshot_id}\",\n  \"tables\": {{\n    \"nodes.parquet\": {{\n      \"rows\": {nodes}\n    }},\n    \"edges.parquet\": {{\n      \"rows\": {edges}\n    }},\n    \"conflicts.parquet\": {{\n      \"rows\": {conflicts}\n    }}\n  }}\n}}\n"
        ),
    )
    .expect("manifest");
}

fn refresh_manifest(dir: &Path, snapshot_id: &str) {
    let nodes = read_parquet_rows(&dir.join("nodes.parquet")).len();
    let edges = read_parquet_rows(&dir.join("edges.parquet")).len();
    let conflicts = read_parquet_rows(&dir.join("conflicts.parquet")).len();
    write_manifest(dir, snapshot_id, nodes, edges, conflicts);
}

fn compare_json(old: &Path, new: &Path) -> Value {
    let stdout = success(priora(&[
        "compare",
        "--format",
        "json",
        &old.display().to_string(),
        &new.display().to_string(),
    ]));
    serde_json::from_str(stdout.trim()).expect("compare --format json must print one JSON value")
}

fn require_object(value: &Value) -> &Map<String, Value> {
    value
        .as_object()
        .expect("compare --format json must print one JSON object")
}

fn require_array<'a>(object: &'a Map<String, Value>, key: &str) -> &'a Vec<Value> {
    object
        .get(key)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("missing array {key}"))
}

fn edge_matches(item: &Value, from: &str, to: &str, relation: &str) -> bool {
    item.get("from").and_then(Value::as_str) == Some(from)
        && item.get("to").and_then(Value::as_str) == Some(to)
        && item.get("relation").and_then(Value::as_str) == Some(relation)
}

fn find_edge<'a>(list: &'a [Value], from: &str, to: &str, relation: &str) -> &'a Value {
    list.iter()
        .find(|item| edge_matches(item, from, to, relation))
        .unwrap_or_else(|| panic!("missing edge {from} {relation} {to} in {list:?}"))
}

fn conflict_id(item: &Value) -> Option<&str> {
    item.get("id").and_then(Value::as_str)
}

fn find_conflict<'a>(list: &'a [Value], id: &str) -> &'a Value {
    list.iter()
        .find(|item| conflict_id(item) == Some(id))
        .unwrap_or_else(|| panic!("missing conflict {id} in {list:?}"))
}

fn https_values(row: &TableRow) -> Vec<String> {
    row.iter()
        .filter_map(|(key, value)| {
            if key == "id" || key == "kind" {
                return None;
            }
            value
                .as_deref()
                .filter(|text| text.starts_with("https://"))
                .map(str::to_owned)
        })
        .collect()
}

fn node_by_id<'a>(nodes: &'a [TableRow], id: &str) -> &'a TableRow {
    nodes
        .iter()
        .find(|row| cell(row, "id") == Some(id))
        .unwrap_or_else(|| panic!("missing node {id}"))
}

#[allow(clippy::too_many_arguments)]
fn conflict_claim(
    id: &str,
    subject: &str,
    status: &str,
    value: &str,
    source_url: &str,
    evidence_kind: &str,
    resolution_rule: Option<&str>,
    resolved_value: Option<&str>,
    resolved_source_url: Option<&str>,
) -> TableRow {
    vec![
        ("conflict_id".to_owned(), Some(id.to_owned())),
        ("subject".to_owned(), Some(subject.to_owned())),
        ("status".to_owned(), Some(status.to_owned())),
        ("claim_value".to_owned(), Some(value.to_owned())),
        ("claim_source_url".to_owned(), Some(source_url.to_owned())),
        (
            "claim_evidence_kind".to_owned(),
            Some(evidence_kind.to_owned()),
        ),
        (
            "resolution_rule".to_owned(),
            resolution_rule.map(str::to_owned),
        ),
        (
            "resolved_value".to_owned(),
            resolved_value.map(str::to_owned),
        ),
        (
            "resolved_source_url".to_owned(),
            resolved_source_url.map(str::to_owned),
        ),
    ]
}

fn assert_claim_sources(item: &Value, expected: &[(&str, &str)]) {
    let subject = item
        .get("subject")
        .and_then(Value::as_str)
        .expect("conflict item must include subject");
    assert!(!subject.is_empty(), "conflict subject must be non-empty");
    let claims = item
        .get("claims")
        .and_then(Value::as_array)
        .expect("conflict item must include a claims array that carries each claim's source");
    let got: Vec<(&str, &str)> = claims
        .iter()
        .map(|claim| {
            let value = claim
                .get("value")
                .and_then(Value::as_str)
                .expect("claim must include value");
            let source = claim
                .get("asserting_source")
                .and_then(Value::as_str)
                .expect("claim must include asserting_source");
            (value, source)
        })
        .collect();
    assert_eq!(got, expected, "claims for {}", conflict_id(item).unwrap());
}

#[test]
fn json_compare_prints_three_named_lists() {
    let pinned = fixture("bundles/so101-pinned");
    let search = fixture("bundles/so101-search");
    let doc = compare_json(&pinned, &search);
    let object = require_object(&doc);
    assert_eq!(
        object.keys().len(),
        3,
        "summary must be exactly the three shared lists: {object:?}"
    );
    let added = require_array(object, "added_edges");
    let removed = require_array(object, "removed_edges");
    let conflicts = require_array(object, "new_or_changed_conflicts");
    assert!(
        removed.is_empty(),
        "pinned->search removes no edges: {removed:?}"
    );
    assert!(
        conflicts.is_empty(),
        "pinned->search introduces no unresolved conflict changes: {conflicts:?}"
    );
    assert!(
        added.iter().any(|item| edge_matches(
            item,
            "1006labs/so101-table-clean-mujoco",
            "SO-101",
            "uses"
        ) && item
            .get("asserting_source")
            .and_then(Value::as_str)
            .is_some()),
        "added_edges must include the search uses edge: {added:?}"
    );
    assert!(
        added.iter().any(|item| edge_matches(
            item,
            "legalaspro/so101-ros-physical-ai",
            "SO-101",
            "describes"
        )),
        "added_edges must include the search describes edge: {added:?}"
    );
}

#[test]
fn json_compare_covers_added_removed_and_source_changed_edges() {
    let temp = TempDir::new("edge-cases");
    let old = temp.copy_fixture("so101-pinned", "old");
    let new = temp.copy_fixture("so101-pinned", "new");

    let mut nodes = read_parquet_rows(&new.join("nodes.parquet"));
    let mut edges = read_parquet_rows(&new.join("edges.parquet"));

    let removed = edges
        .iter()
        .find(|row| cell(row, "relation") == Some("derived_from"))
        .cloned()
        .expect("pinned bundle has a derived_from edge");
    let removed_from = cell(&removed, "from").expect("from").to_owned();
    let removed_to = cell(&removed, "to").expect("to").to_owned();
    let removed_source = cell(&removed, "asserting_source")
        .expect("asserting_source")
        .to_owned();
    edges.retain(|row| cell(row, "relation") != Some("derived_from"));

    let changed = edges
        .iter_mut()
        .find(|row| {
            cell(row, "from") == Some("youliangtan/so101-table-cleanup")
                && cell(row, "to") == Some("SO-101")
                && cell(row, "relation") == Some("uses")
        })
        .expect("pinned uses edge to youliangtan/so101-table-cleanup");
    let changed_from = cell(changed, "from").expect("from").to_owned();
    let changed_to = cell(changed, "to").expect("to").to_owned();
    let old_source = cell(changed, "asserting_source")
        .expect("asserting_source")
        .to_owned();
    let mut candidates = https_values(node_by_id(&nodes, &changed_from));
    candidates.extend(https_values(node_by_id(&nodes, &changed_to)));
    let new_source = candidates
        .into_iter()
        .find(|url| url != &old_source)
        .expect("endpoint must record a second https URL for the source change");
    let changed_node = nodes
        .iter_mut()
        .find(|row| cell(row, "id") == Some(changed_from.as_str()))
        .expect("changed dataset node");
    let info_json_url = changed_node
        .iter_mut()
        .find(|(key, _)| key == "info_json_url")
        .expect("changed dataset info_json_url");
    info_json_url.1 = Some(new_source.clone());
    if let Some((_, value)) = changed
        .iter_mut()
        .find(|(key, _)| key == "asserting_source")
    {
        *value = Some(new_source.clone());
    }

    let added_from = "lerobot/svla_so101_pickplace";
    let added_to = "SO-101";
    let added_relation = "uses";
    let added_source = https_values(node_by_id(&nodes, added_from))
        .into_iter()
        .find(|url| url.contains("meta/info.json"))
        .or_else(|| {
            https_values(node_by_id(&nodes, added_from))
                .into_iter()
                .next()
        })
        .expect("lerobot dataset node records an asserting URL");
    let added_retrieved_at = cell(node_by_id(&nodes, added_from), "retrieved_at")
        .expect("lerobot dataset node records retrieved_at")
        .to_owned();
    assert!(
        !edges.iter().any(|row| cell(row, "from") == Some(added_from)
            && cell(row, "to") == Some(added_to)
            && cell(row, "relation") == Some(added_relation)),
        "added edge must not already exist"
    );
    edges.push(vec![
        ("from".to_owned(), Some(added_from.to_owned())),
        ("to".to_owned(), Some(added_to.to_owned())),
        ("relation".to_owned(), Some(added_relation.to_owned())),
        ("asserting_source".to_owned(), Some(added_source.clone())),
        ("retrieved_at".to_owned(), Some(added_retrieved_at.clone())),
    ]);

    let disputed_subject = format!("robot type of {added_from}");
    let mut conflicts = read_parquet_rows(&new.join("conflicts.parquet"));
    conflicts.retain(|row| cell(row, "subject") != Some(disputed_subject.as_str()));
    write_parquet_rows(&new.join("conflicts.parquet"), &conflicts);
    write_parquet_rows(&new.join("nodes.parquet"), &nodes);
    write_parquet_rows(&new.join("edges.parquet"), &edges);
    refresh_manifest(&new, "so101-pinned-new");

    let doc = compare_json(&old, &new);
    let object = require_object(&doc);
    let added = require_array(object, "added_edges");
    let removed_list = require_array(object, "removed_edges");

    let added_item = find_edge(added, added_from, added_to, added_relation);
    assert_eq!(
        added_item.get("asserting_source").and_then(Value::as_str),
        Some(added_source.as_str())
    );
    assert!(
        added_item.get("old_asserting_source").is_none(),
        "a newly added edge must not carry old_asserting_source: {added_item}"
    );

    let removed_item = find_edge(removed_list, &removed_from, &removed_to, "derived_from");
    assert_eq!(
        removed_item.get("asserting_source").and_then(Value::as_str),
        Some(removed_source.as_str())
    );

    let changed_item = find_edge(added, &changed_from, &changed_to, "uses");
    assert_eq!(
        changed_item.get("asserting_source").and_then(Value::as_str),
        Some(new_source.as_str())
    );
    assert_eq!(
        changed_item
            .get("old_asserting_source")
            .and_then(Value::as_str),
        Some(old_source.as_str())
    );
    assert!(
        !removed_list
            .iter()
            .any(|item| edge_matches(item, &changed_from, &changed_to, "uses")),
        "a source-changed edge stays out of removed_edges: {removed_list:?}"
    );
}

#[test]
fn json_compare_covers_new_changed_unchanged_and_resolved_conflicts() {
    let temp = TempDir::new("conflict-cases");
    let old = temp.copy_fixture("so101-pinned", "old");
    let new = temp.copy_fixture("so101-pinned", "new");

    let stable = [
        conflict_claim(
            "stable-unresolved",
            "stable subject",
            "unresolved",
            "claim-a",
            "https://example.org/stable/a",
            "stated_in_prose",
            None,
            None,
            None,
        ),
        conflict_claim(
            "stable-unresolved",
            "stable subject",
            "unresolved",
            "claim-b",
            "https://example.org/stable/b",
            "stated_in_prose",
            None,
            None,
            None,
        ),
    ];
    let changed_old = [
        conflict_claim(
            "changed-unresolved",
            "changed subject",
            "unresolved",
            "old-claim",
            "https://example.org/changed/old",
            "stated_in_prose",
            None,
            None,
            None,
        ),
        conflict_claim(
            "changed-unresolved",
            "changed subject",
            "unresolved",
            "shared-claim",
            "https://example.org/changed/shared",
            "stated_in_prose",
            None,
            None,
            None,
        ),
    ];
    let changed_new = [
        conflict_claim(
            "changed-unresolved",
            "changed subject",
            "unresolved",
            "new-claim",
            "https://example.org/changed/new",
            "stated_in_prose",
            None,
            None,
            None,
        ),
        conflict_claim(
            "changed-unresolved",
            "changed subject",
            "unresolved",
            "shared-claim",
            "https://example.org/changed/shared",
            "stated_in_prose",
            None,
            None,
            None,
        ),
    ];
    let introduced = [
        conflict_claim(
            "new-unresolved",
            "new subject",
            "unresolved",
            "fresh-a",
            "https://example.org/new/a",
            "stated_in_prose",
            None,
            None,
            None,
        ),
        conflict_claim(
            "new-unresolved",
            "new subject",
            "unresolved",
            "fresh-b",
            "https://example.org/new/b",
            "stated_in_prose",
            None,
            None,
            None,
        ),
    ];
    let resolved_new = [
        conflict_claim(
            "new-resolved",
            "resolved subject",
            "resolved",
            "SO-101 (repository name implies SO-101)",
            "https://example.org/resolved/name",
            "inferred_from_name",
            Some("declared_structured_field_over_inferred_from_name"),
            Some("so100_follower"),
            Some("https://example.org/resolved/declared"),
        ),
        conflict_claim(
            "new-resolved",
            "resolved subject",
            "resolved",
            "so100_follower",
            "https://example.org/resolved/declared",
            "declared_structured_field",
            Some("declared_structured_field_over_inferred_from_name"),
            Some("so100_follower"),
            Some("https://example.org/resolved/declared"),
        ),
    ];

    let mut old_conflicts = read_parquet_rows(&old.join("conflicts.parquet"));
    old_conflicts.extend(stable.iter().cloned());
    old_conflicts.extend(changed_old.iter().cloned());
    write_parquet_rows(&old.join("conflicts.parquet"), &old_conflicts);
    refresh_manifest(&old, "so101-pinned-old");

    let mut new_conflicts = read_parquet_rows(&new.join("conflicts.parquet"));
    new_conflicts.extend(stable.iter().cloned());
    new_conflicts.extend(changed_new.iter().cloned());
    new_conflicts.extend(introduced.iter().cloned());
    new_conflicts.extend(resolved_new.iter().cloned());
    write_parquet_rows(&new.join("conflicts.parquet"), &new_conflicts);
    refresh_manifest(&new, "so101-pinned-new");

    let doc = compare_json(&old, &new);
    let listed = require_array(require_object(&doc), "new_or_changed_conflicts");
    let ids: Vec<&str> = listed.iter().filter_map(conflict_id).collect();
    assert!(
        ids.contains(&"new-unresolved"),
        "new unresolved conflict must be listed: {listed:?}"
    );
    assert!(
        ids.contains(&"changed-unresolved"),
        "changed unresolved conflict must be listed: {listed:?}"
    );
    assert!(
        !ids.contains(&"stable-unresolved"),
        "unchanged unresolved conflict must be omitted: {listed:?}"
    );
    assert!(
        !ids.contains(&"dataset-robot-type"),
        "resolved fixture conflict must be omitted: {listed:?}"
    );
    assert!(
        !ids.contains(&"new-resolved"),
        "a newly recorded resolved conflict is not an unresolved introduction: {listed:?}"
    );
    assert_eq!(
        ids.len(),
        2,
        "only new and changed unresolved conflicts: {ids:?}"
    );

    assert_claim_sources(
        find_conflict(listed, "new-unresolved"),
        &[
            ("fresh-a", "https://example.org/new/a"),
            ("fresh-b", "https://example.org/new/b"),
        ],
    );
    assert_claim_sources(
        find_conflict(listed, "changed-unresolved"),
        &[
            ("new-claim", "https://example.org/changed/new"),
            ("shared-claim", "https://example.org/changed/shared"),
        ],
    );
}

#[test]
fn default_and_text_format_match_committed_compare_fixture() {
    let pinned = fixture("bundles/so101-pinned");
    let search = fixture("bundles/so101-search");
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/bundles/compare-expected.txt"
    ));
    let default = success(priora(&[
        "compare",
        &pinned.display().to_string(),
        &search.display().to_string(),
    ]));
    let text = success(priora(&[
        "compare",
        "--format",
        "text",
        &pinned.display().to_string(),
        &search.display().to_string(),
    ]));
    assert_eq!(default, expected);
    assert_eq!(text, expected);
}

#[test]
fn format_flag_works_after_bundles_and_with_equals() {
    let pinned = fixture("bundles/so101-pinned");
    let search = fixture("bundles/so101-search");
    let expected = compare_json(&pinned, &search);
    for args in [
        vec![
            "compare".to_owned(),
            pinned.display().to_string(),
            search.display().to_string(),
            "--format".to_owned(),
            "json".to_owned(),
        ],
        vec![
            "compare".to_owned(),
            pinned.display().to_string(),
            "--format=json".to_owned(),
            search.display().to_string(),
        ],
        vec![
            "compare".to_owned(),
            pinned.display().to_string(),
            search.display().to_string(),
            "--format=json".to_owned(),
        ],
    ] {
        let references: Vec<&str> = args.iter().map(String::as_str).collect();
        let stdout = success(priora(&references));
        let actual: Value = serde_json::from_str(stdout.trim()).expect("compare JSON");
        assert_eq!(actual, expected, "arguments: {args:?}");
    }

    let text = success(priora(&[
        "compare",
        &pinned.display().to_string(),
        &search.display().to_string(),
        "--format=text",
    ]));
    let default = success(priora(&[
        "compare",
        &pinned.display().to_string(),
        &search.display().to_string(),
    ]));
    assert_eq!(text, default);
}

#[test]
fn unknown_format_exits_two_and_names_allowed_values() {
    let pinned = fixture("bundles/so101-pinned");
    let search = fixture("bundles/so101-search");
    let output = priora(&[
        "compare",
        "--format",
        "yaml",
        &pinned.display().to_string(),
        &search.display().to_string(),
    ]);
    failure(&output, "json");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("text"),
        "allowed values must name text:\n{stderr}"
    );
    assert!(
        stderr.contains("yaml") || stderr.contains("unknown") || stderr.contains("format"),
        "error must mention the rejected value or the flag:\n{stderr}"
    );
}

#[test]
fn help_and_schema_describe_json_lists() {
    let help = success(priora(&["compare", "--help"]));
    for needle in [
        "--format",
        "json",
        "text",
        "added_edges",
        "removed_edges",
        "new_or_changed_conflicts",
        "asserting_source",
    ] {
        assert!(
            help.contains(needle),
            "compare --help must mention {needle}:\n{help}"
        );
    }

    let schema_text = success(priora(&["schema"]));
    let schema: Value =
        serde_json::from_str(schema_text.trim()).expect("schema must be one JSON object");
    let summary = schema
        .get("diff_summary")
        .and_then(Value::as_object)
        .expect("priora schema must describe the shared diff_summary shape");
    let encoded = serde_json::to_string(summary).expect("serialize diff_summary");
    for needle in [
        "added_edges",
        "removed_edges",
        "new_or_changed_conflicts",
        "asserting_source",
        "old_asserting_source",
    ] {
        assert!(
            encoded.contains(needle),
            "diff_summary must mention {needle}: {encoded}"
        );
    }
}
