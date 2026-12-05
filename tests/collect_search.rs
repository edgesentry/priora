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
            "priora-collect-search-{}-{tag}",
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

fn collect(parquet_dir: &Path, bundle_dir: &Path, snapshot_id: &str) -> Output {
    priora(&[
        "collect-search",
        &parquet_dir.display().to_string(),
        &bundle_dir.display().to_string(),
        snapshot_id,
    ])
}

fn collect_live(bundle_dir: &Path, snapshot_id: &str) -> Output {
    priora(&[
        "collect-search",
        "live",
        &bundle_dir.display().to_string(),
        snapshot_id,
    ])
}

fn copy_live_search_tables(dest: &Path) {
    fs::create_dir(dest).expect("parquet directory");
    for table in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        fs::copy(fixture("live-search").join(table), dest.join(table)).expect("parquet copy");
    }
}

fn read_parquet_rows(path: &Path) -> Vec<TableRow> {
    let file = fs::File::open(path).expect("open parquet");
    let reader = SerializedFileReader::new(file).expect("read parquet");
    let mut rows = Vec::new();
    for row in RowIter::from_file_into(Box::new(reader)) {
        let row = row.expect("parquet row");
        rows.push(
            row.get_column_iter()
                .map(|(name, field)| {
                    let value = match field {
                        Field::Str(text) => Some(text.clone()),
                        Field::Null => None,
                        other => panic!("unexpected field {other:?}"),
                    };
                    (name.clone(), value)
                })
                .collect(),
        );
    }
    rows
}

fn write_parquet_rows(path: &Path, rows: &[TableRow]) {
    let mut columns: BTreeSet<String> = BTreeSet::new();
    for row in rows {
        for (name, _) in row {
            columns.insert(name.clone());
        }
    }
    let columns: Vec<String> = columns.into_iter().collect();
    let fields: Vec<String> = columns
        .iter()
        .map(|name| format!("OPTIONAL BYTE_ARRAY {name} (UTF8);"))
        .collect();
    let schema = parse_message_type(&format!("message priora {{ {} }}", fields.join(" ")))
        .expect("parquet schema");
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .build();
    let file = fs::File::create(path).expect("create parquet");
    let mut writer =
        SerializedFileWriter::new(file, Arc::new(schema), Arc::new(props)).expect("writer");
    let mut group = writer.next_row_group().expect("row group");
    for column in &columns {
        let mut column_writer = group.next_column().expect("column").expect("column slot");
        let mut batch = Vec::new();
        let mut levels = Vec::new();
        for row in rows {
            let value = row
                .iter()
                .find(|(name, _)| name == column)
                .and_then(|(_, value)| value.as_ref());
            match value {
                Some(text) => {
                    batch.push(ByteArray::from(text.as_str()));
                    levels.push(1);
                }
                None => levels.push(0),
            }
        }
        column_writer
            .typed::<ByteArrayType>()
            .write_batch(&batch, Some(&levels), None)
            .expect("write batch");
        column_writer.close().expect("close column");
    }
    group.close().expect("close group");
    writer.close().expect("close writer");
}

fn set_column(row: &mut TableRow, column: &str, value: &str) {
    if let Some((_, cell)) = row.iter_mut().find(|(name, _)| name == column) {
        *cell = Some(value.to_owned());
    } else {
        row.push((column.to_owned(), Some(value.to_owned())));
    }
}

#[test]
fn recorded_collect_search_reproduces_committed_bundle() {
    let temp = TempDir::new("recorded");
    let parquet = fixture("live-search");
    let out = temp.0.join("bundle");
    assert_eq!(
        success(collect(&parquet, &out, "so101-search")),
        format!(
            "Collected so101-search: nodes 13, edges 5, conflicts 2 -> {}\n",
            out.display()
        )
    );
    for name in [
        "manifest.json",
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
    ] {
        assert_eq!(
            fs::read(out.join(name)).expect("collected file"),
            fs::read(fixture("bundles/so101-search").join(name)).expect("fixture bundle file"),
            "{name}"
        );
    }
}

#[test]
fn compare_after_recorded_collect_matches_golden() {
    let temp = TempDir::new("compare");
    let collected = temp.0.join("collected");
    success(collect(&fixture("live-search"), &collected, "so101-search"));
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/bundles/compare-expected.txt"
    ));
    assert_eq!(
        success(priora(&[
            "compare",
            &fixture("bundles/so101-pinned").display().to_string(),
            &collected.display().to_string(),
        ])),
        expected
    );
}

#[test]
fn collect_search_rejects_invented_ungrounded_edge() {
    let temp = TempDir::new("ungrounded");
    let parquet = temp.0.join("parquet");
    copy_live_search_tables(&parquet);
    let edges_path = parquet.join("edges.parquet");
    let mut edges = read_parquet_rows(&edges_path);
    set_column(
        &mut edges[0],
        "asserting_source",
        "https://example.com/invented-ungrounded-assertion",
    );
    write_parquet_rows(&edges_path, &edges);
    let out = temp.0.join("out");
    failure(
        &collect(&parquet, &out, "bad-edge"),
        "not recorded on either endpoint",
    );
    assert!(
        !out.exists(),
        "invalid parquet must not create a bundle directory"
    );
}

#[test]
fn collect_search_rejects_invalid_parquet_before_writing_bundle() {
    let temp = TempDir::new("invalid-parquet");
    let parquet = temp.0.join("parquet");
    copy_live_search_tables(&parquet);
    let conflicts_path = parquet.join("conflicts.parquet");
    let mut conflicts = read_parquet_rows(&conflicts_path);
    for row in &mut conflicts {
        if row
            .iter()
            .find(|(name, _)| name == "conflict_id")
            .and_then(|(_, value)| value.as_deref())
            == Some("dataset-robot-type")
        {
            set_column(row, "status", "unresolved");
        }
    }
    write_parquet_rows(&conflicts_path, &conflicts);
    let out = temp.0.join("out");
    failure(
        &collect(&parquet, &out, "bad-conflict"),
        "does not match evidence-kind resolution rule",
    );
    assert!(
        !out.exists(),
        "invalid parquet must not create a bundle directory"
    );
}

#[test]
fn collected_bundle_keeps_resolved_conflict_without_the_old_menagerie_conflict() {
    let temp = TempDir::new("conflicts-out");
    let out = temp.0.join("bundle");
    success(collect(&fixture("live-search"), &out, "so101-search"));
    let conflicts = read_parquet_rows(&out.join("conflicts.parquet"));
    let ids: Vec<String> = conflicts
        .iter()
        .filter_map(|row| {
            row.iter()
                .find(|(name, _)| name == "conflict_id")
                .and_then(|(_, value)| value.clone())
        })
        .collect();
    assert!(
        ids.iter().any(|id| id == "dataset-robot-type"),
        "collect-search output must keep the resolved conflict: {ids:?}"
    );
    assert!(
        !ids.iter().any(|id| id == "menagerie-upstream-commit"),
        "different README commit roles must not be bundled as a conflict: {ids:?}"
    );
}

#[test]
fn refuses_existing_bundle_manifest() {
    let temp = TempDir::new("exists");
    let parquet = fixture("live-search");
    let out = temp.0.join("bundle");
    success(collect(&parquet, &out, "so101-search"));
    failure(&collect(&parquet, &out, "so101-search"), "manifest.json");
}

#[test]
fn missing_parquet_table_fails_cleanly() {
    let temp = TempDir::new("missing-table");
    let parquet = temp.0.join("parquet");
    fs::create_dir(&parquet).expect("parquet directory");
    fs::copy(
        fixture("live-search").join("nodes.parquet"),
        parquet.join("nodes.parquet"),
    )
    .expect("nodes copy");
    failure(
        &collect(&parquet, &temp.0.join("out"), "missing-table"),
        "edges.parquet",
    );
}

#[test]
fn wrong_argument_count_fails_cleanly() {
    for (args, needle) in [
        (
            vec!["collect-search"],
            "'collect-search' needs exactly three arguments",
        ),
        (
            vec!["collect-search", "a"],
            "'collect-search' needs exactly three arguments",
        ),
        (
            vec!["collect-search", "a", "b"],
            "'collect-search' needs exactly three arguments",
        ),
        (
            vec!["collect-search", "a", "b", "c", "d"],
            "'collect-search' needs exactly three arguments",
        ),
        (
            vec!["collect-search", "live"],
            "'collect-search' needs exactly three arguments",
        ),
        (
            vec!["collect-search", "live", "a"],
            "'collect-search' needs exactly three arguments",
        ),
    ] {
        failure(&priora(&args), needle);
    }
}

#[test]
fn refuses_writing_into_fixtures() {
    let inside = fixture("bundles").join("must-not-write-here");
    failure(
        &collect(&fixture("live-search"), &inside, "blocked"),
        "fixtures/",
    );
    assert!(!inside.exists());
}

#[test]
fn live_mode_refuses_fixtures_output_directory() {
    failure(
        &collect_live(&fixture("bundles").join("blocked-live"), "snap"),
        "fixtures/",
    );
}

#[test]
fn workflow_template_is_documented_for_manual_push() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates/collect-search-schedule.yml");
    let text =
        fs::read_to_string(&path).expect("workflow template must be committed for manual push");
    assert!(
        text.contains("collect-search"),
        "template must name the scheduled-collection command"
    );
    assert!(
        text.contains("paths:") && text.contains(".github/workflows/"),
        "template must tell maintainers to push the workflow file themselves"
    );
    assert!(
        text.ends_with('\n'),
        "workflow template must end with a trailing newline"
    );
}
