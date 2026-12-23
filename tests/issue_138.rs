//! Issue #138: run overlay, preflight, compare, and query as one offline fixture.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use priora::parquet::{read_table, table_with_production_columns_named, write_table, TableRow};
use serde_json::{json, Value};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

const OVERLAY_ID: &str = "issue-138-mjcf-pin";
const PINNED_ASSET: &str = "robotstudio_so101";
const OLD_UPSTREAM_COMMIT: &str = "aec17bbc256d1a7342d53aaa4950595d4c30b40d";
const NEW_PIN_COMMIT: &str = "608122e9ac330a753735f2e18aee73338e9ac407";
const MENAGERIE_README_URL: &str = "https://github.com/google-deepmind/mujoco_menagerie/blob/3abca2e302625cec9429c49806121ea2855cef81/robotstudio_so101/README.md";
const LATCHBENCH_EVAL_ID: &str = "latchbench-so101-menagerie-mjcf-pin-eval";
const LATCHBENCH_SOURCE_URL: &str =
    "https://github.com/UD-Y/latchbench/tree/2bcf73de934389b70f99f9b3f36f77a6e87aff90";
const UNRESOLVED_CONFLICT_ID: &str = "menagerie-upstream-commit";
const UNRESOLVED_CONFLICT_SUBJECT: &str =
    "upstream commit of mujoco_menagerie robotstudio_so101 MJCF";
const RESOLVED_CONFLICT_ID: &str = "dataset-robot-type";
const RESOLVED_DATASET_ID: &str = "lerobot/svla_so101_pickplace";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("priora-issue-138-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temporary directory");
        Self(path)
    }

    fn copy_bundle(&self, name: &str, tag: &str) -> PathBuf {
        let source = Path::new(MANIFEST).join("fixtures/bundles").join(name);
        let destination = self.0.join(tag);
        fs::create_dir_all(&destination).expect("bundle copy directory");
        for entry in fs::read_dir(source).expect("bundle directory") {
            let entry = entry.expect("bundle entry");
            fs::copy(entry.path(), destination.join(entry.file_name())).expect("copy bundle file");
        }
        destination
    }

    fn write_file(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, body).expect("write test file");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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
    assert!(
        output.stderr.is_empty(),
        "successful run must not write stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn cell<'a>(row: &'a TableRow, name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.as_deref())
}

fn set_cell(row: &mut TableRow, name: &str, value: Option<String>) {
    if let Some((_, slot)) = row.iter_mut().find(|(key, _)| key == name) {
        *slot = value;
    } else {
        row.push((name.to_owned(), value));
    }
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
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("parquet file name");
    let table = table_with_production_columns_named(file_name, &present, rows)
        .expect("production column order");
    write_table(path.to_str().expect("utf-8 path"), &table).expect("write parquet table");
}

fn refresh_manifest(dir: &Path, snapshot_id: &str) {
    let manifest_path = dir.join("manifest.json");
    let mut manifest: Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest JSON");
    manifest["snapshot_id"] = Value::String(snapshot_id.to_owned());
    for table in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        let rows = read_table(dir.join(table).to_str().expect("utf-8 path"))
            .expect("read parquet rows")
            .len() as u64;
        manifest["tables"][table]["rows"] = Value::Number(rows.into());
    }
    fs::write(
        &manifest_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&manifest).expect("serialize manifest")
        ),
    )
    .expect("write manifest");
}

fn build_hypothesis_bundle(temp: &TempDir) -> PathBuf {
    let new_dir = temp.copy_bundle("so101-search-e1", "new-bundle");

    let mut nodes = read_table(new_dir.join("nodes.parquet").to_str().expect("utf-8 path"))
        .expect("read nodes.parquet");
    let template = nodes
        .iter()
        .find(|row| cell(row, "id") == Some(PINNED_ASSET))
        .cloned()
        .expect("robotstudio_so101 node in bundle");
    let retrieved_at = cell(&template, "retrieved_at")
        .expect("retrieved_at on template node")
        .to_owned();

    let mut pinned_node = template;
    set_cell(&mut pinned_node, "id", Some(OVERLAY_ID.to_owned()));
    set_cell(
        &mut pinned_node,
        "label",
        Some(format!("local pin of {PINNED_ASSET} at {NEW_PIN_COMMIT}")),
    );
    set_cell(
        &mut pinned_node,
        "source_url",
        Some(format!(
            "https://github.com/google-deepmind/mujoco_menagerie/tree/{NEW_PIN_COMMIT}/robotstudio_so101"
        )),
    );
    set_cell(
        &mut pinned_node,
        "upstream_commit",
        Some(NEW_PIN_COMMIT.to_owned()),
    );
    set_cell(
        &mut pinned_node,
        "upstream_commit_asserting_source",
        Some(MENAGERIE_README_URL.to_owned()),
    );
    set_cell(
        &mut pinned_node,
        "describes_evidence_kind",
        Some("stated_in_prose".to_owned()),
    );
    set_cell(
        &mut pinned_node,
        "describes_asserting_source",
        Some(MENAGERIE_README_URL.to_owned()),
    );
    nodes.push(pinned_node);
    write_parquet_rows(&new_dir.join("nodes.parquet"), &nodes);

    let mut edges = read_table(new_dir.join("edges.parquet").to_str().expect("utf-8 path"))
        .expect("read edges.parquet");
    let before_edges = edges.len();
    edges.retain(|row| {
        !(cell(row, "from") == Some(LATCHBENCH_EVAL_ID)
            && cell(row, "to") == Some(PINNED_ASSET)
            && cell(row, "relation") == Some("run_on"))
    });
    assert_eq!(
        edges.len(),
        before_edges - 1,
        "must remove the single incident run_on edge not recreated on the pin"
    );
    edges.push(vec![
        ("from".to_owned(), Some(OVERLAY_ID.to_owned())),
        ("to".to_owned(), Some("SO-101".to_owned())),
        ("relation".to_owned(), Some("describes".to_owned())),
        (
            "asserting_source".to_owned(),
            Some(MENAGERIE_README_URL.to_owned()),
        ),
        ("retrieved_at".to_owned(), Some(retrieved_at)),
    ]);
    write_parquet_rows(&new_dir.join("edges.parquet"), &edges);

    let mut conflicts = read_table(
        new_dir
            .join("conflicts.parquet")
            .to_str()
            .expect("utf-8 path"),
    )
    .expect("read conflicts.parquet");
    assert!(
        conflicts.iter().any(|row| {
            cell(row, "conflict_id") == Some(RESOLVED_CONFLICT_ID)
                && cell(row, "status") == Some("resolved")
        }),
        "fixture must include the resolved dataset-robot-type conflict"
    );
    for (value, evidence_kind) in [
        (OLD_UPSTREAM_COMMIT, "stated_in_prose"),
        (NEW_PIN_COMMIT, "declared_structured_field"),
    ] {
        conflicts.push(vec![
            (
                "conflict_id".to_owned(),
                Some(UNRESOLVED_CONFLICT_ID.to_owned()),
            ),
            (
                "subject".to_owned(),
                Some(UNRESOLVED_CONFLICT_SUBJECT.to_owned()),
            ),
            ("status".to_owned(), Some("unresolved".to_owned())),
            ("claim_value".to_owned(), Some(value.to_owned())),
            (
                "claim_source_url".to_owned(),
                Some(MENAGERIE_README_URL.to_owned()),
            ),
            (
                "claim_evidence_kind".to_owned(),
                Some(evidence_kind.to_owned()),
            ),
            ("resolution_rule".to_owned(), None),
            ("resolved_value".to_owned(), None),
            ("resolved_source_url".to_owned(), None),
        ]);
    }
    write_parquet_rows(&new_dir.join("conflicts.parquet"), &conflicts);

    refresh_manifest(&new_dir, "so101-search-e1-issue-138-hypothesis");
    new_dir
}

fn run_query(dir: &Path, intent_path: &Path) -> Vec<Value> {
    let stdout = success(priora(&[
        "query",
        &dir.display().to_string(),
        &intent_path.display().to_string(),
    ]));
    serde_json::from_str::<Vec<Value>>(stdout.trim()).expect("query must print a JSON array")
}

fn find_row<'a>(rows: &'a [Value], key: &str, expected: &str) -> &'a Value {
    rows.iter()
        .find(|row| row.get(key).and_then(Value::as_str) == Some(expected))
        .unwrap_or_else(|| panic!("missing row with {key}={expected:?} in {rows:?}"))
}

#[test]
fn overlay_preflight_compare_and_query_work_as_one_offline_fixture() {
    let temp = TempDir::new("e2e");
    let old_bundle = temp.copy_bundle("so101-search-e1", "old-bundle");

    // 1. Write a test-local overlay pinning robotstudio_so101 to a new commit.
    let overlay_path = temp.write_file(
        "overlay.json",
        &serde_json::to_string_pretty(&json!({
            "format": "priora-local-overlay",
            "format_version": "1",
            "overlay_id": OVERLAY_ID,
            "pin": {
                "asset": PINNED_ASSET,
                "commit": NEW_PIN_COMMIT,
                "source_url": MENAGERIE_README_URL
            }
        }))
        .expect("serialize overlay"),
    );

    // 2. Run `preflight --format json` against the recorded bundle and assert its three-list summary.
    let preflight_stdout = success(priora(&[
        "preflight",
        "--format",
        "json",
        &old_bundle.display().to_string(),
        &overlay_path.display().to_string(),
    ]));
    let preflight_doc: Value =
        serde_json::from_str(preflight_stdout.trim()).expect("preflight JSON object");
    let expected_preflight = json!({
        "added_edges": [{
            "from": format!("local:{OVERLAY_ID}"),
            "to": "SO-101",
            "relation": "describes",
            "asserting_source": MENAGERIE_README_URL
        }],
        "removed_edges": [{
            "from": LATCHBENCH_EVAL_ID,
            "to": PINNED_ASSET,
            "relation": "run_on",
            "asserting_source": LATCHBENCH_SOURCE_URL
        }],
        "new_or_changed_conflicts": [{
            "id": UNRESOLVED_CONFLICT_ID,
            "subject": UNRESOLVED_CONFLICT_SUBJECT,
            "claims": [
                {
                    "value": NEW_PIN_COMMIT,
                    "asserting_source": MENAGERIE_README_URL
                },
                {
                    "value": OLD_UPSTREAM_COMMIT,
                    "asserting_source": MENAGERIE_README_URL
                }
            ]
        }]
    });
    assert_eq!(preflight_doc, expected_preflight);

    // 3. Build a new bundle representing the same replacement hypothesis and run `compare --format json`.
    let new_bundle = build_hypothesis_bundle(&temp);
    let compare_stdout = success(priora(&[
        "compare",
        "--format",
        "json",
        &old_bundle.display().to_string(),
        &new_bundle.display().to_string(),
    ]));
    let compare_doc: Value =
        serde_json::from_str(compare_stdout.trim()).expect("compare JSON object");
    let expected_compare = json!({
        "added_edges": [{
            "from": OVERLAY_ID,
            "to": "SO-101",
            "relation": "describes",
            "asserting_source": MENAGERIE_README_URL
        }],
        "removed_edges": expected_preflight["removed_edges"],
        "new_or_changed_conflicts": expected_preflight["new_or_changed_conflicts"]
    });
    assert_eq!(compare_doc, expected_compare);
    assert_eq!(compare_doc["removed_edges"], preflight_doc["removed_edges"]);
    assert_eq!(
        compare_doc["new_or_changed_conflicts"],
        preflight_doc["new_or_changed_conflicts"]
    );

    // 4. Query SimulationAssets (node-only and edge-traversing) on the new parquet directory.
    let sim_assets_intent = temp.write_file(
        "sim-assets.json",
        r#"{
  "start": {"class": "SimulationAsset", "alias": "asset"},
  "return": [
    {"alias": "asset", "property": "id", "as_name": "id"},
    {"alias": "asset", "property": "label", "as_name": "label"}
  ],
  "order_by": {"alias": "id", "descending": false}
}"#,
    );
    let asset_rows = run_query(&new_bundle, &sim_assets_intent);
    assert!(!asset_rows.is_empty());
    for row in &asset_rows {
        assert!(
            row.get("unresolved_conflict_ids")
                .is_some_and(Value::is_array),
            "every query row must carry unresolved_conflict_ids array: {row}"
        );
    }
    assert_eq!(
        find_row(&asset_rows, "id", PINNED_ASSET)["unresolved_conflict_ids"],
        json!([UNRESOLVED_CONFLICT_ID])
    );
    assert_eq!(
        find_row(&asset_rows, "id", "isaaclab-so101")["unresolved_conflict_ids"],
        json!([])
    );
    assert_eq!(
        find_row(&asset_rows, "id", OVERLAY_ID)["unresolved_conflict_ids"],
        json!([])
    );

    let describes_intent = temp.write_file(
        "sim-describes.json",
        r#"{
  "start": {"class": "SimulationAsset", "alias": "asset"},
  "traverse": [{
    "relationship": "describes",
    "direction": "out",
    "alias": "link",
    "to": {"class": "Robot", "alias": "robot"}
  }],
  "return": [
    {"alias": "asset", "property": "id", "as_name": "from"},
    {"alias": "robot", "property": "id", "as_name": "to"},
    {"alias": "link", "property": "asserting_source", "as_name": "source"}
  ],
  "order_by": {"alias": "from", "descending": false}
}"#,
    );
    let describes_rows = run_query(&new_bundle, &describes_intent);
    assert_eq!(
        find_row(&describes_rows, "from", PINNED_ASSET)["unresolved_conflict_ids"],
        json!([UNRESOLVED_CONFLICT_ID])
    );
    assert_eq!(
        find_row(&describes_rows, "from", OVERLAY_ID)["unresolved_conflict_ids"],
        json!([])
    );
    assert_eq!(
        find_row(&describes_rows, "from", "isaaclab-so101")["unresolved_conflict_ids"],
        json!([])
    );

    // 5. Query Datasets and Conflicts to verify the resolved conflict is never flagged.
    let datasets_intent = temp.write_file(
        "datasets.json",
        r#"{
  "start": {"class": "Dataset", "alias": "dataset"},
  "return": [
    {"alias": "dataset", "property": "id", "as_name": "id"},
    {"alias": "dataset", "property": "label", "as_name": "label"}
  ],
  "order_by": {"alias": "id", "descending": false}
}"#,
    );
    let dataset_rows = run_query(&new_bundle, &datasets_intent);
    assert_eq!(
        find_row(&dataset_rows, "id", RESOLVED_DATASET_ID)["unresolved_conflict_ids"],
        json!([])
    );

    let conflicts_intent = temp.write_file(
        "conflicts.json",
        r#"{
  "start": {"class": "Conflict", "alias": "conflict"},
  "return": [
    {"alias": "conflict", "property": "id", "as_name": "id"},
    {"alias": "conflict", "property": "status", "as_name": "status"},
    {"alias": "conflict", "property": "claim_evidence_kind", "as_name": "evidence_kind"}
  ],
  "order_by": {"alias": "id", "descending": false}
}"#,
    );
    let conflict_rows = run_query(&new_bundle, &conflicts_intent);
    assert!(
        conflict_rows.iter().any(|row| {
            row["id"] == RESOLVED_CONFLICT_ID
                && row["status"] == "resolved"
                && row["evidence_kind"] == "declared_structured_field"
        }),
        "fixture must carry the resolved conflict under the evidence-kind rule: {conflict_rows:?}"
    );
    assert!(
        conflict_rows
            .iter()
            .any(|row| { row["id"] == UNRESOLVED_CONFLICT_ID && row["status"] == "unresolved" }),
        "fixture must carry the unresolved conflict: {conflict_rows:?}"
    );
}
