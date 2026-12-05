//! Issue #135: query rows carry the unresolved conflicts that touch them.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType};
use parquet::file::properties::WriterProperties;
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::parser::parse_message_type;
use serde_json::{json, Value};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");
const UNRESOLVED_ID: &str = "dataset-robot-type-cleanup";
const RESOLVED_ID: &str = "dataset-robot-type";
const DISPUTED_DATASET: &str = "youliangtan/so101-table-cleanup";
const RESOLVED_DATASET: &str = "lerobot/svla_so101_pickplace";
const OTHER_DATASET: &str = "arash2060/so101-generalist-pretrain-v1";
const CLEANUP_INFO_URL: &str = "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/f9b5e3f004d4dceee8bc8efbaf55cd013e46b707/meta/info.json";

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

fn failure(output: &Output, needle: &str) {
    assert_eq!(
        output.status.code(),
        Some(2),
        "expected exit 2, got {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(needle),
        "stderr must mention {needle:?}:\n{stderr}"
    );
}

struct TempPath(PathBuf);

impl TempPath {
    fn file(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("priora-issue-135-{}-{name}", std::process::id()));
        let _ = fs::remove_file(&path);
        Self(path)
    }

    fn dir(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-issue-135-dir-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_conflicts_parquet(path: &Path, rows: &[[Option<&str>; 9]]) {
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
    ];
    let fields: Vec<String> = columns
        .iter()
        .map(|name| format!("OPTIONAL BYTE_ARRAY {name} (UTF8);"))
        .collect();
    let schema = parse_message_type(&format!("message priora {{ {}}}", fields.join(" ")))
        .expect("parquet schema");
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .build();
    let file = fs::File::create(path).expect("create parquet");
    let mut writer =
        SerializedFileWriter::new(file, Arc::new(schema), Arc::new(props)).expect("parquet writer");
    let mut group = writer.next_row_group().expect("row group");
    for col_idx in 0..columns.len() {
        let mut column = group.next_column().expect("next col").expect("col");
        let mut batch = Vec::new();
        let mut levels = Vec::new();
        for row in rows {
            match row[col_idx] {
                Some(text) => {
                    batch.push(ByteArray::from(text));
                    levels.push(1i16);
                }
                None => levels.push(0i16),
            }
        }
        column
            .typed::<ByteArrayType>()
            .write_batch(&batch, Some(&levels), None)
            .expect("write batch");
        column.close().expect("close col");
    }
    group.close().expect("close group");
    writer.close().expect("close writer");
}

fn write_string_table(path: &Path, rows: &[priora::parquet::TableRow]) {
    assert!(!rows.is_empty(), "nodes table must not be empty");
    let columns: Vec<String> = rows[0].iter().map(|(name, _)| name.clone()).collect();
    let fields: Vec<String> = columns
        .iter()
        .map(|name| format!("OPTIONAL BYTE_ARRAY {name} (UTF8);"))
        .collect();
    let schema = parse_message_type(&format!("message priora {{ {}}}", fields.join(" ")))
        .expect("parquet schema");
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .build();
    let file = fs::File::create(path).expect("create parquet");
    let mut writer =
        SerializedFileWriter::new(file, Arc::new(schema), Arc::new(props)).expect("parquet writer");
    let mut group = writer.next_row_group().expect("row group");
    for (col_idx, name) in columns.iter().enumerate() {
        let mut column = group.next_column().expect("next col").expect("col");
        let mut batch = Vec::new();
        let mut levels = Vec::new();
        for row in rows {
            assert_eq!(row[col_idx].0, *name, "column order");
            match &row[col_idx].1 {
                Some(text) => {
                    batch.push(ByteArray::from(text.as_str()));
                    levels.push(1i16);
                }
                None => levels.push(0i16),
            }
        }
        column
            .typed::<ByteArrayType>()
            .write_batch(&batch, Some(&levels), None)
            .expect("write batch");
        column.close().expect("close col");
    }
    group.close().expect("close group");
    writer.close().expect("close writer");
}

fn set_node_label(path: &Path, node_id: &str, label: &str) {
    let mut rows =
        priora::parquet::read_table(path.to_str().expect("utf8 path")).expect("read nodes");
    let mut found = false;
    for row in &mut rows {
        let id = row
            .iter()
            .find(|(key, _)| key == "id")
            .and_then(|(_, value)| value.as_deref());
        if id == Some(node_id) {
            for (key, value) in row.iter_mut() {
                if key == "label" {
                    *value = Some(label.to_owned());
                    found = true;
                }
            }
        }
    }
    assert!(found, "missing node {node_id}");
    write_string_table(path, &rows);
}

fn mixed_fixture(name: &str) -> TempPath {
    let dir = TempPath::dir(name);
    for table in ["nodes.parquet", "edges.parquet"] {
        fs::copy(
            Path::new(MANIFEST).join("fixtures/live").join(table),
            dir.0.join(table),
        )
        .expect("copy live table");
    }

    const SVLA_INFO: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json";
    const SVLA_SOURCE: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace";
    const CLEANUP_SOURCE: &str = "https://huggingface.co/datasets/youliangtan/so101-table-cleanup";
    const RESOLVED_VALUE: &str =
        "so100_follower (meta/info.json declares robot_type so100_follower)";

    write_conflicts_parquet(
        &dir.0.join("conflicts.parquet"),
        &[
            [
                Some(RESOLVED_ID),
                Some("robot type of lerobot/svla_so101_pickplace"),
                Some("resolved"),
                Some(RESOLVED_VALUE),
                Some(SVLA_INFO),
                Some("declared_structured_field"),
                Some("declared_structured_field_over_inferred_from_name"),
                Some(RESOLVED_VALUE),
                Some(SVLA_INFO),
            ],
            [
                Some(RESOLVED_ID),
                Some("robot type of lerobot/svla_so101_pickplace"),
                Some("resolved"),
                Some("SO-101 (repository name implies SO-101)"),
                Some(SVLA_SOURCE),
                Some("inferred_from_name"),
                Some("declared_structured_field_over_inferred_from_name"),
                Some(RESOLVED_VALUE),
                Some(SVLA_INFO),
            ],
            [
                Some(UNRESOLVED_ID),
                Some("robot type of youliangtan/so101-table-cleanup"),
                Some("unresolved"),
                Some(RESOLVED_VALUE),
                Some(CLEANUP_INFO_URL),
                Some("declared_structured_field"),
                None,
                None,
                None,
            ],
            [
                Some(UNRESOLVED_ID),
                Some("robot type of youliangtan/so101-table-cleanup"),
                Some("unresolved"),
                Some("so101_follower (dataset metadata declares robot_type so101_follower)"),
                Some(CLEANUP_SOURCE),
                Some("declared_structured_field"),
                None,
                None,
                None,
            ],
        ],
    );
    dir
}

fn write_intent(name: &str, body: &str) -> TempPath {
    let path = TempPath::file(name);
    fs::write(&path.0, body).expect("write intent");
    path
}

fn query_rows(dir: &TempPath, intent: &TempPath) -> Vec<Value> {
    let stdout = success(priora(&[
        "query",
        dir.0.to_str().unwrap(),
        intent.0.to_str().unwrap(),
    ]));
    serde_json::from_str(stdout.trim()).expect("query rows JSON")
}

fn all_datasets_intent(name: &str) -> TempPath {
    write_intent(
        name,
        r#"{
  "start": {"class": "Dataset", "alias": "dataset"},
  "return": [
    {"alias": "dataset", "property": "id", "as_name": "id"},
    {"alias": "dataset", "property": "label", "as_name": "label"}
  ],
  "order_by": {"alias": "id", "descending": false}
}"#,
    )
}

fn row<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("missing row for {id}: {rows:?}"))
}

#[test]
fn every_row_has_the_reserved_array_and_disputed_node_and_edge_rows_are_marked() {
    let fixture = mixed_fixture("node-and-edge-rows");
    let rows = query_rows(
        &fixture,
        &all_datasets_intent("all-datasets-node-and-edge.json"),
    );
    assert!(!rows.is_empty());
    for row in &rows {
        assert!(
            row.get("unresolved_conflict_ids")
                .is_some_and(Value::is_array),
            "every row must carry an unresolved_conflict_ids array: {row}"
        );
    }

    let disputed = row(&rows, DISPUTED_DATASET);
    assert_eq!(disputed["unresolved_conflict_ids"], json!([UNRESOLVED_ID]));
    assert_eq!(
        disputed["label"].as_str(),
        Some("youliangtan/so101-table-cleanup dataset")
    );
    assert_eq!(
        row(&rows, OTHER_DATASET)["unresolved_conflict_ids"],
        json!([])
    );
    assert_eq!(
        row(&rows, RESOLVED_DATASET)["label"].as_str(),
        Some("lerobot/svla_so101_pickplace dataset")
    );
    assert_eq!(
        row(&rows, OTHER_DATASET)["label"].as_str(),
        Some("arash2060/so101-generalist-pretrain-v1 dataset")
    );

    let intent = write_intent(
        "disputed-uses-edge.json",
        r#"{
  "start": {"class": "Dataset", "alias": "dataset"},
  "traverse": [{
    "relationship": "uses",
    "direction": "out",
    "alias": "link",
    "to": {"class": "Robot", "alias": "robot"}
  }],
  "filter": [
    {"alias": "dataset", "property": "id", "op": "eq", "value": "youliangtan/so101-table-cleanup"},
    {"alias": "robot", "property": "id", "op": "eq", "value": "SO-101"}
  ],
  "return": [
    {"alias": "dataset", "property": "id", "as_name": "from"},
    {"alias": "robot", "property": "id", "as_name": "to"},
    {"alias": "dataset", "property": "label", "as_name": "label"},
    {"alias": "link", "property": "asserting_source", "as_name": "source"}
  ]
}"#,
    );
    let rows = query_rows(&fixture, &intent);
    assert_eq!(rows.len(), 1, "expected the cleanup uses edge: {rows:?}");
    assert_eq!(rows[0]["from"].as_str(), Some(DISPUTED_DATASET));
    assert_eq!(rows[0]["to"].as_str(), Some("SO-101"));
    assert_eq!(rows[0]["source"].as_str(), Some(CLEANUP_INFO_URL));
    assert_eq!(
        rows[0]["label"].as_str(),
        Some("youliangtan/so101-table-cleanup dataset")
    );
    assert_eq!(rows[0]["unresolved_conflict_ids"], json!([UNRESOLVED_ID]));
}

#[test]
fn resolved_conflict_ids_are_absent_while_unresolved_conflict_ids_are_present() {
    let fixture = mixed_fixture("resolved-and-unresolved");
    let rows = query_rows(&fixture, &all_datasets_intent("all-datasets-resolved.json"));

    let disputed_ids = row(&rows, DISPUTED_DATASET)["unresolved_conflict_ids"]
        .as_array()
        .expect("unresolved id array");
    assert_eq!(disputed_ids, &vec![json!(UNRESOLVED_ID)]);
    assert!(!disputed_ids.contains(&json!(RESOLVED_ID)));

    let resolved_ids = row(&rows, RESOLVED_DATASET)["unresolved_conflict_ids"]
        .as_array()
        .expect("resolved row array");
    assert!(resolved_ids.is_empty());
    assert!(!resolved_ids.contains(&json!(RESOLVED_ID)));
    assert_eq!(
        row(&rows, OTHER_DATASET)["unresolved_conflict_ids"],
        json!([])
    );
}

#[test]
fn schema_documents_the_reserved_query_row_key_and_unresolved_only_rule() {
    let doc: Value =
        serde_json::from_str(success(priora(&["schema"])).trim()).expect("schema JSON");
    let reserved = doc["query_row_reserved_keys"]["unresolved_conflict_ids"]
        .as_object()
        .expect("query_row_reserved_keys.unresolved_conflict_ids");
    assert_eq!(reserved.get("type").and_then(Value::as_str), Some("array"));
    assert_eq!(
        reserved.get("items").and_then(Value::as_str),
        Some("string")
    );
    assert_eq!(
        reserved.get("rule").and_then(Value::as_str),
        Some("Always present on every query row. Lists the ids of unresolved conflicts that touch a node or edge returned in the row. Resolved conflicts are not listed. An empty array means no such conflict.")
    );
}

#[test]
fn reserved_return_as_name_is_rejected_at_compile_time_for_query_and_explain() {
    let intent = write_intent(
        "reserved-as-name.json",
        r#"{
  "start": {"class": "Dataset", "alias": "dataset"},
  "return": [
    {"alias": "dataset", "property": "id", "as_name": "unresolved_conflict_ids"}
  ]
}"#,
    );
    let dir = Path::new(MANIFEST).join("fixtures/live");
    let expected = "return as_name 'unresolved_conflict_ids' is reserved and cannot be used as a return as_name";
    failure(
        &priora(&["query", dir.to_str().unwrap(), intent.0.to_str().unwrap()]),
        expected,
    );
    failure(
        &priora(&[
            "query",
            "--explain",
            dir.to_str().unwrap(),
            intent.0.to_str().unwrap(),
        ]),
        expected,
    );
}

#[test]
fn a_label_equal_to_a_disputed_node_id_does_not_mark_an_undisputed_row() {
    let fixture = mixed_fixture("spoofed-label");
    set_node_label(
        &fixture.0.join("nodes.parquet"),
        OTHER_DATASET,
        DISPUTED_DATASET,
    );
    let rows = query_rows(
        &fixture,
        &all_datasets_intent("all-datasets-spoofed-label.json"),
    );

    let spoofed = row(&rows, OTHER_DATASET);
    assert_eq!(spoofed["label"].as_str(), Some(DISPUTED_DATASET));
    assert_eq!(spoofed["id"].as_str(), Some(OTHER_DATASET));
    assert_eq!(spoofed["unresolved_conflict_ids"], json!([]));
    assert!(!spoofed["unresolved_conflict_ids"]
        .as_array()
        .expect("array")
        .contains(&json!(UNRESOLVED_ID)));

    assert_eq!(
        row(&rows, DISPUTED_DATASET)["unresolved_conflict_ids"],
        json!([UNRESOLVED_ID])
    );
    assert_eq!(
        row(&rows, RESOLVED_DATASET)["unresolved_conflict_ids"],
        json!([])
    );
}
