use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::SerializedFileReader;
use parquet::file::writer::SerializedFileWriter;
use parquet::record::reader::RowIter;
use parquet::record::Field;
use parquet::schema::parser::parse_message_type;

type TableRow = Vec<(String, Option<String>)>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-publish-allowlist-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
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

fn failure(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn copy_bundle(destination: &Path) {
    let source = root().join("fixtures/bundles/so101-search");
    fs::create_dir(destination).expect("bundle copy directory");
    for entry in fs::read_dir(source).expect("bundle source") {
        let entry = entry.expect("bundle source entry");
        fs::copy(entry.path(), destination.join(entry.file_name())).expect("bundle file copy");
    }
}

fn read_rows(path: &Path) -> Vec<TableRow> {
    let reader = SerializedFileReader::new(fs::File::open(path).expect("open parquet"))
        .expect("read parquet");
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

fn write_rows(path: &Path, rows: &[TableRow]) {
    let columns = rows
        .iter()
        .flat_map(|row| row.iter().map(|(name, _)| name.clone()))
        .collect::<BTreeSet<_>>();
    let fields = columns
        .iter()
        .map(|name| format!("OPTIONAL BYTE_ARRAY {name} (UTF8);"))
        .collect::<Vec<_>>();
    let schema = parse_message_type(&format!("message priora {{ {} }}", fields.join(" ")))
        .expect("parquet schema");
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .build();
    let file = fs::File::create(path).expect("create parquet");
    let mut writer =
        SerializedFileWriter::new(file, Arc::new(schema), Arc::new(props)).expect("writer");
    let mut group = writer.next_row_group().expect("row group");
    for name in columns {
        let mut column = group.next_column().expect("column").expect("column slot");
        let mut batch = Vec::new();
        let mut levels = Vec::new();
        for row in rows {
            match row
                .iter()
                .find(|(column, _)| column == &name)
                .and_then(|(_, value)| value.as_ref())
            {
                Some(text) => {
                    batch.push(ByteArray::from(text.as_str()));
                    levels.push(1);
                }
                None => levels.push(0),
            }
        }
        column
            .typed::<ByteArrayType>()
            .write_batch(&batch, Some(&levels), None)
            .expect("write batch");
        column.close().expect("close column");
    }
    group.close().expect("close group");
    writer.close().expect("close writer");
}

fn update_rows(path: &Path, update: impl FnOnce(&mut Vec<TableRow>)) {
    let mut rows = read_rows(path);
    update(&mut rows);
    write_rows(path, &rows);
}

fn value<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(name, _)| name == column)
        .and_then(|(_, value)| value.as_deref())
}

fn set(row: &mut TableRow, column: &str, text: &str) {
    if let Some((_, value)) = row.iter_mut().find(|(name, _)| name == column) {
        *value = Some(text.to_owned());
    } else {
        row.push((column.to_owned(), Some(text.to_owned())));
    }
}

fn publish(bundle: &Path, out: &Path) -> Output {
    priora(&[
        "publish-layout",
        bundle.to_str().expect("UTF-8 bundle path"),
        out.to_str().expect("UTF-8 output path"),
    ])
}

#[test]
fn an_extra_node_column_is_refused_before_schema_validation() {
    let temp = TempDir::new("extra-column");
    let bundle = temp.0.join("bundle");
    copy_bundle(&bundle);
    update_rows(&bundle.join("nodes.parquet"), |rows| {
        let robot = rows
            .iter_mut()
            .find(|row| value(row, "id") == Some("SO-101"))
            .expect("SO-101 robot");
        set(robot, "readme_body", "short but not publishable");
    });
    let out = temp.0.join("out");
    let stderr = failure(&publish(&bundle, &out));
    assert!(
        stderr.contains(
            "nodes.parquet: row 'SO-101' column 'readme_body' is not on the publish allow-list"
        ),
        "{stderr}"
    );
    assert!(!out.exists(), "refused input created output");
}

#[test]
fn an_overlong_conflict_claim_is_refused_with_its_id_and_limit() {
    let temp = TempDir::new("long-claim");
    let bundle = temp.0.join("bundle");
    copy_bundle(&bundle);
    let mut id = String::new();
    update_rows(&bundle.join("conflicts.parquet"), |rows| {
        id = value(&rows[0], "conflict_id")
            .expect("conflict id")
            .to_owned();
        set(&mut rows[0], "claim_value", &"x".repeat(257));
    });
    let out = temp.0.join("out");
    let stderr = failure(&publish(&bundle, &out));
    assert!(
        stderr.contains(&format!(
            "conflicts.parquet: row '{id}' column 'claim_value' has 257 characters, limit is 256"
        )),
        "{stderr}"
    );
    assert!(!out.exists(), "refused input created output");
}

#[test]
fn a_claim_without_its_source_is_refused() {
    let temp = TempDir::new("claim-source");
    let bundle = temp.0.join("bundle");
    copy_bundle(&bundle);
    let mut id = String::new();
    update_rows(&bundle.join("conflicts.parquet"), |rows| {
        id = value(&rows[0], "conflict_id")
            .expect("conflict id")
            .to_owned();
        set(&mut rows[0], "claim_source_url", "");
    });
    let out = temp.0.join("out");
    let stderr = failure(&publish(&bundle, &out));
    assert!(
        stderr.contains(&format!(
            "conflicts.parquet: row '{id}' column 'claim_value' requires 'claim_source_url' to be non-null and non-empty"
        )),
        "{stderr}"
    );
    assert!(!out.exists(), "refused input created output");
}

#[test]
fn publish_length_checks_do_not_change_local_query_or_compare() {
    let temp = TempDir::new("local-only");
    let bundle = temp.0.join("bundle");
    copy_bundle(&bundle);
    update_rows(&bundle.join("nodes.parquet"), |rows| {
        set(&mut rows[0], "label", &"x".repeat(257));
    });
    let path = bundle.to_str().expect("UTF-8 bundle path");
    let stderr = failure(&publish(&bundle, &temp.0.join("out")));
    assert!(
        stderr.contains("column 'label' has 257 characters"),
        "{stderr}"
    );

    let intent = root().join("intents/query_help_all_datasets.json");
    success(priora(&[
        "query",
        path,
        intent.to_str().expect("UTF-8 intent path"),
    ]));
    success(priora(&["compare", path, path]));
}

#[test]
fn a_node_claim_without_its_source_is_refused() {
    let temp = TempDir::new("node-claim-source");
    let bundle = temp.0.join("bundle");
    copy_bundle(&bundle);
    update_rows(&bundle.join("nodes.parquet"), |rows| {
        let robot = rows
            .iter_mut()
            .find(|row| value(row, "id") == Some("SO-101"))
            .expect("SO-101 robot");
        set(robot, "claim_value", "short claim");
        set(robot, "claim_source_url", "");
    });
    let out = temp.0.join("out");
    let stderr = failure(&publish(&bundle, &out));
    assert!(
        stderr.contains(
            "nodes.parquet: row 'SO-101' column 'claim_value' requires 'claim_source_url' to be non-null and non-empty"
        ),
        "{stderr}"
    );
    assert!(!out.exists(), "refused input created output");
}

#[test]
fn a_resolved_value_without_its_source_is_refused() {
    let temp = TempDir::new("resolved-source");
    let bundle = temp.0.join("bundle");
    copy_bundle(&bundle);
    let mut id = String::new();
    update_rows(&bundle.join("conflicts.parquet"), |rows| {
        id = value(&rows[0], "conflict_id")
            .expect("conflict id")
            .to_owned();
        set(&mut rows[0], "resolved_source_url", "");
    });
    let out = temp.0.join("out");
    let stderr = failure(&publish(&bundle, &out));
    assert!(
        stderr.contains(&format!(
            "conflicts.parquet: row '{id}' column 'resolved_value' requires 'resolved_source_url' to be non-null and non-empty"
        )),
        "{stderr}"
    );
    assert!(!out.exists(), "refused input created output");
}

#[test]
fn publish_keeps_edge_retrieved_at_and_rejects_an_unlisted_edge_column() {
    let temp = TempDir::new("edge-retrieved-at");
    let bundle = temp.0.join("bundle");
    copy_bundle(&bundle);
    let edge_path = bundle.join("edges.parquet");
    let before = read_rows(&edge_path);
    assert!(
        before
            .iter()
            .all(|row| value(row, "retrieved_at").is_some()),
        "fixture edges must carry retrieved_at"
    );

    let out = temp.0.join("out");
    success(publish(&bundle, &out));
    let published = read_rows(&out.join("v1/snapshots/so101-search/edges.parquet"));
    assert_eq!(published, before);

    update_rows(&edge_path, |rows| {
        set(&mut rows[0], "mystery", "not publishable");
    });
    let rejected_out = temp.0.join("rejected-out");
    let stderr = failure(&publish(&bundle, &rejected_out));
    assert!(
        stderr.contains("edges.parquet: row")
            && stderr.contains("column 'mystery' is not on the publish allow-list"),
        "{stderr}"
    );
    assert!(!rejected_out.exists(), "refused input created output");
}

#[test]
fn help_documents_the_allowlist_and_length_bounds() {
    let help = success(priora(&["publish-layout", "--help"]));
    for required in [
        "ontology/publish-allowlist.json",
        "length-bounded",
        "only ids, relationships, source URLs and short values",
    ] {
        assert!(help.contains(required), "help is missing {required:?}");
    }
}

#[test]
fn bimanual_feature_names_and_camera_keys_above_256_chars_are_published() {
    let temp = TempDir::new("bimanual-feature-names");
    let bundle = temp.0.join("bundle");
    copy_bundle(&bundle);
    let long_list = format!("[\"{}\"]", "left_shoulder_pan.pos,".repeat(13) + "end");
    assert!(long_list.chars().count() > 256 && long_list.chars().count() <= 1024);
    update_rows(&bundle.join("nodes.parquet"), |rows| {
        let dataset = rows
            .iter_mut()
            .find(|row| value(row, "kind") == Some("Dataset"))
            .expect("Dataset node");
        set(dataset, "action_names", &long_list);
        set(dataset, "state_names", &long_list);
        set(dataset, "camera_keys", &long_list);
    });
    let out = temp.0.join("out");
    success(publish(&bundle, &out));
    assert!(out.join("v1/latest/manifest.json").is_file());

    let over_temp = TempDir::new("over-feature-names");
    let over_bundle = over_temp.0.join("bundle");
    copy_bundle(&over_bundle);
    let over_list = "x".repeat(2001);
    let mut dataset_id = String::new();
    update_rows(&over_bundle.join("nodes.parquet"), |rows| {
        let dataset = rows
            .iter_mut()
            .find(|row| value(row, "kind") == Some("Dataset"))
            .expect("Dataset node");
        dataset_id = value(dataset, "id").expect("Dataset id").to_owned();
        set(dataset, "action_names", &over_list);
    });
    let over_out = over_temp.0.join("out");
    let stderr = failure(&publish(&over_bundle, &over_out));
    assert!(
        stderr.contains(&format!(
            "nodes.parquet: row '{dataset_id}' column 'action_names' has 2001 characters, limit is 2000"
        )),
        "{stderr}"
    );
}

#[test]
fn feature_names_between_1025_and_2000_chars_are_published() {
    for (column, length) in [
        ("state_names", 1025),
        ("action_names", 1500),
        ("state_names", 2000),
        ("action_names", 2000),
    ] {
        let temp = TempDir::new(&format!("feature-names-{column}-{length}"));
        let bundle = temp.0.join("bundle");
        copy_bundle(&bundle);
        let names = "x".repeat(length);
        update_rows(&bundle.join("nodes.parquet"), |rows| {
            let dataset = rows
                .iter_mut()
                .find(|row| value(row, "kind") == Some("Dataset"))
                .expect("Dataset node");
            set(dataset, column, &names);
        });
        let out = temp.0.join("out");
        success(publish(&bundle, &out));
        assert!(
            out.join("v1/latest/manifest.json").is_file(),
            "{column} {length}"
        );
    }

    let temp = TempDir::new("over-state-names");
    let bundle = temp.0.join("bundle");
    copy_bundle(&bundle);
    let mut dataset_id = String::new();
    update_rows(&bundle.join("nodes.parquet"), |rows| {
        let dataset = rows
            .iter_mut()
            .find(|row| value(row, "kind") == Some("Dataset"))
            .expect("Dataset node");
        dataset_id = value(dataset, "id").expect("Dataset id").to_owned();
        set(dataset, "state_names", &"x".repeat(2001));
    });
    let stderr = failure(&publish(&bundle, &temp.0.join("out")));
    assert!(
        stderr.contains(&format!(
            "nodes.parquet: row '{dataset_id}' column 'state_names' has 2001 characters, limit is 2000"
        )),
        "{stderr}"
    );
}
