#![allow(clippy::ptr_arg)] // case functions share one `fn(&mut Vec<_>)` type
//! Issue #147: ontology admission is held while the published graph is built.
//! Every case is offline and starts from a recorded fixture.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType};
use parquet::file::properties::WriterProperties;
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::parser::parse_message_type;

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::Field;

type TableRow = Vec<(String, Option<String>)>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("priora-admission-{}-{tag}", std::process::id()));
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

fn path_arg(path: &Path) -> String {
    path.display().to_string()
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn read_rows(path: &Path) -> Vec<TableRow> {
    let file = fs::File::open(path).expect("open parquet");
    let reader = SerializedFileReader::new(file).expect("read parquet");
    RowIter::from_file_into(Box::new(reader))
        .map(|row| {
            row.expect("parquet row")
                .get_column_iter()
                .map(|(name, field)| match field {
                    Field::Str(text) => (name.clone(), Some(text.clone())),
                    Field::Null => (name.clone(), None),
                    other => panic!("unexpected field {other:?}"),
                })
                .collect()
        })
        .collect()
}

fn write_rows(path: &Path, rows: &[TableRow]) {
    let mut present: Vec<String> = Vec::new();
    for (name, _) in rows.iter().flatten() {
        if !present.contains(name) {
            present.push(name.clone());
        }
    }
    let file = path.file_name().and_then(|n| n.to_str()).expect("name");
    let table = priora::parquet::table_with_production_columns_named(file, &present, rows)
        .expect("production column order");
    priora::parquet::write_table(path.to_str().expect("utf-8 path"), &table).expect("write");
}

/// Writes any string columns, for files that are not one of the three graph tables.
fn write_plain_rows(path: &Path, columns: &[&str], rows: &[TableRow]) {
    let fields = columns
        .iter()
        .map(|name| format!("OPTIONAL BYTE_ARRAY {name} (UTF8);"))
        .collect::<Vec<_>>();
    let schema = parse_message_type(&format!("message index {{ {} }}", fields.join(" ")))
        .expect("parquet schema");
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .build();
    let file = fs::File::create(path).expect("create parquet");
    let mut writer =
        SerializedFileWriter::new(file, Arc::new(schema), Arc::new(props)).expect("writer");
    let mut group = writer.next_row_group().expect("row group");
    for name in columns {
        let mut column = group.next_column().expect("column").expect("slot");
        let values = rows
            .iter()
            .map(|row| text(row, name).map(ByteArray::from))
            .collect::<Vec<_>>();
        let levels = values
            .iter()
            .map(|v| i16::from(v.is_some()))
            .collect::<Vec<_>>();
        let batch = values.into_iter().flatten().collect::<Vec<_>>();
        column
            .typed::<ByteArrayType>()
            .write_batch(&batch, Some(&levels), None)
            .expect("write batch");
        column.close().expect("close column");
    }
    group.close().expect("close group");
    writer.close().expect("close writer");
}

fn set(row: &mut TableRow, column: &str, value: Option<&str>) {
    let value = value.map(str::to_owned);
    match row.iter_mut().find(|(name, _)| name == column) {
        Some((_, cell)) => *cell = value,
        None => row.push((column.to_owned(), value)),
    }
}

fn text<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(name, _)| name == column)
        .and_then(|(_, value)| value.as_deref())
}

fn copy_tables(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("table directory");
    for table in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        fs::copy(from.join(table), to.join(table)).expect("copy table");
    }
}

fn write_manifest(dir: &Path, snapshot_id: &str) {
    let rows = |table: &str| read_rows(&dir.join(table)).len();
    let manifest = format!(
        "{{\n  \"format\": \"priora-static-bundle\",\n  \"format_version\": \"1\",\n  \"snapshot_id\": \"{snapshot_id}\",\n  \"tables\": {{\n    \"nodes.parquet\": {{ \"rows\": {} }},\n    \"edges.parquet\": {{ \"rows\": {} }},\n    \"conflicts.parquet\": {{ \"rows\": {} }}\n  }}\n}}\n",
        rows("nodes.parquet"),
        rows("edges.parquet"),
        rows("conflicts.parquet")
    );
    fs::write(dir.join("manifest.json"), manifest).expect("manifest");
}

/// A recorded input with one table rewritten by `change`.
fn tampered(
    root: &Path,
    from: &Path,
    table: &str,
    change: impl FnOnce(&mut Vec<TableRow>),
) -> PathBuf {
    let dir = root.join("input");
    copy_tables(from, &dir);
    let mut rows = read_rows(&dir.join(table));
    change(&mut rows);
    write_rows(&dir.join(table), &rows);
    dir
}

type Change = fn(&mut Vec<TableRow>);

fn unknown_kind(rows: &mut Vec<TableRow>) {
    set(&mut rows[0], "kind", Some("Spaceship"));
}

fn unknown_property(rows: &mut Vec<TableRow>) {
    set(&mut rows[0], "internal_note", Some("not published"));
}

fn unknown_relation(rows: &mut Vec<TableRow>) {
    set(&mut rows[0], "relation", Some("owns"));
}

fn edge_without_source(rows: &mut Vec<TableRow>) {
    set(&mut rows[0], "asserting_source", None);
}

fn edge_with_blank_source(rows: &mut Vec<TableRow>) {
    set(&mut rows[0], "asserting_source", Some(""));
}

fn resolved_without_declared_field(rows: &mut Vec<TableRow>) {
    let row = rows
        .iter_mut()
        .find(|row| text(row, "claim_evidence_kind") == Some("declared_structured_field"))
        .expect("a declared claim in the recorded input");
    set(row, "claim_evidence_kind", Some("inferred_from_name"));
}

struct Case {
    table: &'static str,
    tag: &'static str,
    change: Change,
    collect_needle: &'static str,
    publish_needle: &'static str,
}

const NAME_ONLY: &str = "is not backed by a declared or stated claim";
const SVLA_INFO_JSON: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json";

fn edge(from: &str, relation: &str, source: &str) -> TableRow {
    [
        ("from", from),
        ("to", "SO-101"),
        ("relation", relation),
        ("asserting_source", source),
    ]
    .map(|(name, value)| (name.to_owned(), Some(value.to_owned())))
    .to_vec()
}

fn name_only_uses_edge(rows: &mut Vec<TableRow>) {
    let dataset = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace";
    rows.push(edge("lerobot/svla_so101_pickplace", "uses", dataset));
}

fn disputed_uses_edge(rows: &mut Vec<TableRow>) {
    rows.push(edge("lerobot/svla_so101_pickplace", "uses", SVLA_INFO_JSON));
}

fn name_only_describes_edge(rows: &mut Vec<TableRow>) {
    let asset = "https://github.com/neka-nat/kinpy/tree/e19b6ed7674c1cb63de0809c5f7441d5d2aca71a";
    rows.push(edge("neka-nat/kinpy", "describes", asset));
}

const REFUSED_CASES: [Case; 9] = [
    Case {
        table: "nodes.parquet",
        tag: "unknown-kind",
        change: unknown_kind,
        collect_needle: "unknown kind 'Spaceship'",
        publish_needle: "unknown kind 'Spaceship'",
    },
    Case {
        table: "nodes.parquet",
        tag: "unknown-property",
        change: unknown_property,
        collect_needle: "unknown property 'internal_note'",
        publish_needle: "column 'internal_note' is not on the publish allow-list",
    },
    Case {
        table: "edges.parquet",
        tag: "unknown-relation",
        change: unknown_relation,
        collect_needle: "unknown relation 'owns'",
        publish_needle: "unknown relation 'owns'",
    },
    Case {
        table: "edges.parquet",
        tag: "no-source",
        change: edge_without_source,
        collect_needle: "asserting_source must be non-empty",
        publish_needle: "asserting_source must be non-empty",
    },
    Case {
        table: "edges.parquet",
        tag: "blank-source",
        change: edge_with_blank_source,
        collect_needle: "asserting_source must be non-empty",
        publish_needle: "asserting_source must be non-empty",
    },
    Case {
        table: "conflicts.parquet",
        tag: "resolved-without-field",
        change: resolved_without_declared_field,
        collect_needle: "does not match evidence-kind resolution rule",
        publish_needle: "does not match evidence-kind resolution rule",
    },
    Case {
        table: "edges.parquet",
        tag: "name-only-uses",
        change: name_only_uses_edge,
        collect_needle: NAME_ONLY,
        publish_needle: NAME_ONLY,
    },
    Case {
        table: "edges.parquet",
        tag: "disputed-uses",
        change: disputed_uses_edge,
        collect_needle: NAME_ONLY,
        publish_needle: NAME_ONLY,
    },
    Case {
        table: "edges.parquet",
        tag: "name-only-describes",
        change: name_only_describes_edge,
        collect_needle: NAME_ONLY,
        publish_needle: NAME_ONLY,
    },
];

fn collect_problem(case: &Case) -> Option<String> {
    let temp = TempDir::new(&format!("collect-{}", case.tag));
    let input = tampered(&temp.0, &fixture("live-search"), case.table, case.change);
    let out = temp.0.join("bundle");
    let output = priora(&[
        "collect-search",
        &path_arg(&input),
        &path_arg(&out),
        "admission",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.code() != Some(2) || !output.stdout.is_empty() {
        return Some(format!(
            "{}: collect-search exit {:?}",
            case.tag,
            output.status.code()
        ));
    }
    if !stderr.contains(case.collect_needle) {
        return Some(format!("{}: unexpected refusal: {stderr}", case.tag));
    }
    out.exists()
        .then(|| format!("{}: a refused input left a bundle", case.tag))
}

fn publish_problem(case: &Case) -> Option<String> {
    let temp = TempDir::new(&format!("publish-{}", case.tag));
    let bundle = temp.0.join("bundle");
    copy_tables(&fixture("bundles/so101-search"), &bundle);
    let mut rows = read_rows(&bundle.join(case.table));
    (case.change)(&mut rows);
    write_rows(&bundle.join(case.table), &rows);
    write_manifest(&bundle, "admission");
    let out = temp.0.join("tree");
    let output = priora(&["publish-layout", &path_arg(&bundle), &path_arg(&out)]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.code() != Some(2) || !output.stdout.is_empty() {
        return Some(format!(
            "{}: publish-layout exit {:?}",
            case.tag,
            output.status.code()
        ));
    }
    if !stderr.contains(case.publish_needle) {
        return Some(format!("{}: unexpected refusal: {stderr}", case.tag));
    }
    out.exists()
        .then(|| format!("{}: a refused bundle left a published tree", case.tag))
}

#[test]
fn collect_refuses_inadmissible_input_and_writes_no_bundle() {
    let problems: Vec<String> = REFUSED_CASES.iter().filter_map(collect_problem).collect();
    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn publish_layout_refuses_inadmissible_bundles_and_writes_no_snapshot() {
    let problems: Vec<String> = REFUSED_CASES.iter().filter_map(publish_problem).collect();
    assert!(problems.is_empty(), "{problems:#?}");
}

fn published_snapshot(tree: &Path, snapshot_id: &str) -> PathBuf {
    tree.join("v1/snapshots").join(snapshot_id)
}

/// Collect the input, then publish the bundle; returns the published snapshot directory.
fn collect_and_publish(root: &Path, input: &Path, snapshot_id: &str) -> PathBuf {
    let bundle = root.join("bundle");
    let tree = root.join("tree");
    success(priora(&[
        "collect-search",
        &path_arg(input),
        &path_arg(&bundle),
        snapshot_id,
    ]));
    success(priora(&[
        "publish-layout",
        &path_arg(&bundle),
        &path_arg(&tree),
    ]));
    published_snapshot(&tree, snapshot_id)
}

#[test]
fn recorded_input_publishes_byte_identical_tables_that_collect_again() {
    let temp = TempDir::new("round-trip");
    let snapshot = collect_and_publish(&temp.0, &fixture("live-search"), "so101-search");
    for table in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        assert_eq!(
            fs::read(snapshot.join(table)).expect("published table"),
            fs::read(fixture("live-search").join(table)).expect("recorded table"),
            "{table} changed on the way to the published snapshot"
        );
    }
    // A published snapshot is itself a valid input: every row is re-admitted.
    let again = temp.0.join("again");
    success(priora(&[
        "collect-search",
        &path_arg(&snapshot),
        &path_arg(&again),
        "again",
    ]));
}

#[test]
fn unresolved_conflicts_in_the_input_are_published_unresolved() {
    let temp = TempDir::new("unresolved");
    // Two disagreeing declared claims stay unresolved under the rules on main.
    let input = tampered(
        &temp.0,
        &fixture("live-search"),
        "conflicts.parquet",
        |rows| {
            for row in rows.iter_mut() {
                set(row, "status", Some("unresolved"));
                set(
                    row,
                    "claim_evidence_kind",
                    Some("declared_structured_field"),
                );
                for column in ["resolution_rule", "resolved_value", "resolved_source_url"] {
                    set(row, column, None);
                }
            }
        },
    );
    let recorded = read_rows(&input.join("conflicts.parquet"));
    assert!(recorded
        .iter()
        .all(|row| text(row, "status") == Some("unresolved")));
    let snapshot = collect_and_publish(&temp.0, &input, "unresolved");
    let published = read_rows(&snapshot.join("conflicts.parquet"));
    assert_eq!(
        published, recorded,
        "an unresolved conflict was dropped or changed"
    );
}

#[test]
fn recorded_fixture_tables_keep_their_published_bytes() {
    let pinned = [
        (
            "conflicts.parquet",
            "fe9b7e35151c21df8ceb92891e6049520b4c1eb3365b5ad2b59b9fb6bbfd4cbe",
        ),
        (
            "edges.parquet",
            "ba2b4e8e685501c3d2dcdd66a400f4c13551074b388283abb8fe4eb7534cd1fc",
        ),
        (
            "nodes.parquet",
            "07afe83db1b703db7f4db3418a7457fc0edcc29bdbf86d5bbcef362a8c2119fb",
        ),
    ];
    for directory in ["live-search", "bundles/so101-search"] {
        for (table, digest) in pinned {
            let bytes = fs::read(fixture(directory).join(table)).expect("fixture table");
            assert_eq!(
                priora::sha256::hex_digest(&bytes),
                digest,
                "{directory}/{table} changed"
            );
        }
    }
}

const INDEX_FILE: &str = "search-index.parquet";

/// Violations of the publish allow-list in a published search index (empty when it conforms).
fn index_violations(index: &Path) -> Vec<String> {
    let allowlist: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(fixture("..").join("ontology/publish-allowlist.json"))
            .expect("allow-list"),
    )
    .expect("allow-list JSON");
    let tables = &allowlist["tables"];
    let rules = tables.get(INDEX_FILE).unwrap_or(&tables["nodes.parquet"]);
    let default_max = allowlist["default_max_len"]
        .as_u64()
        .expect("default_max_len") as usize;
    let mut violations = Vec::new();
    for (number, row) in read_rows(index).iter().enumerate() {
        for (column, value) in row {
            let Some(rule) = rules["columns"].get(column) else {
                violations.push(format!(
                    "row {number}: column '{column}' is not allow-listed"
                ));
                continue;
            };
            let limit = rule["max_len"]
                .as_u64()
                .map_or(default_max, |max| max as usize);
            if value
                .as_deref()
                .is_some_and(|text| text.chars().count() > limit)
            {
                violations.push(format!("row {number}: column '{column}' exceeds {limit}"));
            }
        }
    }
    violations
}

#[test]
fn a_published_search_index_follows_the_publish_allowlist() {
    let temp = TempDir::new("index");
    let snapshot = collect_and_publish(&temp.0, &fixture("live-search"), "so101-search");
    let index = snapshot.join(INDEX_FILE);
    if index.exists() {
        assert_eq!(index_violations(&index), Vec::<String>::new());
        let manifest = fs::read_to_string(snapshot.join("manifest.json")).expect("manifest");
        let listed: serde_json::Value = serde_json::from_str(&manifest).expect("manifest JSON");
        let entry = &listed["files"][INDEX_FILE];
        assert!(
            entry["sha256"].is_string() && entry["rows"].is_number(),
            "{entry}"
        );
    }
    // The check itself rejects an index with an unknown column or an over-long value.
    let bad = temp.0.join("bad").join(INDEX_FILE);
    fs::create_dir(bad.parent().expect("parent")).expect("directory");
    let row = |column: &str, value: &str| -> TableRow {
        vec![(column.to_owned(), Some(value.to_owned()))]
    };
    write_plain_rows(
        &bad,
        &["id", "readme_body"],
        &[row("id", "robot"), row("readme_body", "text")],
    );
    assert!(index_violations(&bad)
        .iter()
        .all(|violation| violation.contains("'readme_body' is not allow-listed")));
    assert!(!index_violations(&bad).is_empty());
    write_plain_rows(&bad, &["label"], &[row("label", &"x".repeat(257))]);
    assert_eq!(
        index_violations(&bad),
        ["row 0: column 'label' exceeds 256"]
    );
}

#[test]
fn publish_layout_help_states_the_edge_evidence_rule() {
    let help = success(priora(&["publish-layout", "--help"]));
    assert!(
        help.contains("backed by a declared or stated claim"),
        "publish-layout help does not state the edge evidence rule:\n{help}"
    );
}
