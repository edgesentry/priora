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

use parquet::file::reader::{FileReader, SerializedFileReader};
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
        ("retrieved_at", "2026-12-15T00:00:00Z"),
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
            "5c1e7d0a648820d5d68cc1a17b38e45936e8d3adf2de0a41fafc8e41d941a137",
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

/// The leading columns of a published search index, exactly and in order: the starting set the
/// search-index issue proposes. Every column is an optional UTF-8 string.
const INDEX_LEADING_COLUMNS: [&str; 5] = ["id", "kind", "label", "license", "source_url"];

/// Violations of the published search index rules (empty when the index conforms): a non-empty
/// Parquet file of optional UTF-8 string columns that starts with `INDEX_LEADING_COLUMNS`, has
/// only allow-listed columns within their length limits, and holds exactly one row per node.
fn index_violations(index: &Path, node_ids: &[String]) -> Vec<String> {
    let mut violations = Vec::new();
    let reader = SerializedFileReader::new(fs::File::open(index).expect("open index"))
        .expect("index is a Parquet file");
    let schema = reader.metadata().file_metadata().schema_descr();
    let columns: Vec<String> = schema
        .columns()
        .iter()
        .map(|column| column.name().to_owned())
        .collect();
    if columns.len() < INDEX_LEADING_COLUMNS.len()
        || columns[..INDEX_LEADING_COLUMNS.len()] != INDEX_LEADING_COLUMNS
    {
        violations.push(format!(
            "leading columns are {columns:?}, not {INDEX_LEADING_COLUMNS:?}"
        ));
    }
    for column in schema.columns() {
        let is_text = column.physical_type() == parquet::basic::Type::BYTE_ARRAY
            && column.converted_type() == parquet::basic::ConvertedType::UTF8
            && column.max_def_level() == 1;
        if !is_text {
            violations.push(format!(
                "column '{}' is not an optional UTF-8 string",
                column.name()
            ));
        }
    }
    if violations
        .iter()
        .any(|v| v.contains("not an optional UTF-8 string"))
    {
        return violations; // rows of other types cannot be read as text
    }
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
    let rows = read_rows(index);
    if rows.is_empty() {
        violations.push("the index has no rows".to_owned());
    }
    let mut ids: Vec<String> = rows
        .iter()
        .filter_map(|row| text(row, "id").map(str::to_owned))
        .collect();
    ids.sort();
    ids.dedup();
    let mut expected = node_ids.to_vec();
    expected.sort();
    expected.dedup();
    if ids != expected {
        violations.push(format!(
            "index ids {ids:?} are not the node ids {expected:?}"
        ));
    }
    for (number, row) in rows.iter().enumerate() {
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

fn node_ids(dir: &Path) -> Vec<String> {
    read_rows(&dir.join("nodes.parquet"))
        .iter()
        .filter_map(|row| text(row, "id").map(str::to_owned))
        .collect()
}

#[test]
fn a_published_search_index_follows_the_index_rules() {
    let temp = TempDir::new("index");
    let snapshot = collect_and_publish(&temp.0, &fixture("live-search"), "so101-search");
    let ids = node_ids(&snapshot);
    let index = snapshot.join(INDEX_FILE);
    if index.exists() {
        assert_eq!(index_violations(&index, &ids), Vec::<String>::new());
        let manifest = fs::read_to_string(snapshot.join("manifest.json")).expect("manifest");
        let listed: serde_json::Value = serde_json::from_str(&manifest).expect("manifest JSON");
        let entry = &listed["files"][INDEX_FILE];
        let bytes = fs::read(&index).expect("index bytes");
        assert_eq!(
            entry["sha256"],
            priora::sha256::hex_digest(&bytes),
            "{entry}"
        );
        assert_eq!(entry["rows"], read_rows(&index).len(), "{entry}");
    }
}

fn index_row(id: &str) -> TableRow {
    INDEX_LEADING_COLUMNS
        .iter()
        .map(|column| ((*column).to_owned(), Some(format!("{column}-{id}"))))
        .map(|(column, value)| {
            if column == "id" {
                (column, Some(id.to_owned()))
            } else {
                (column, value)
            }
        })
        .collect()
}

fn write_index(path: &Path, columns: &[&str], rows: &[TableRow]) {
    write_plain_rows(path, columns, rows);
}

fn write_integer_id_index(path: &Path) {
    let schema = parse_message_type(
        "message index { OPTIONAL INT64 id; OPTIONAL BYTE_ARRAY kind (UTF8); OPTIONAL BYTE_ARRAY label (UTF8); OPTIONAL BYTE_ARRAY license (UTF8); OPTIONAL BYTE_ARRAY source_url (UTF8); }",
    )
    .expect("schema");
    let file = fs::File::create(path).expect("create index");
    let props = WriterProperties::builder().build();
    let mut writer =
        SerializedFileWriter::new(file, Arc::new(schema), Arc::new(props)).expect("writer");
    let mut group = writer.next_row_group().expect("row group");
    let mut column = group.next_column().expect("column").expect("slot");
    column
        .typed::<parquet::data_type::Int64Type>()
        .write_batch(&[1], Some(&[1]), None)
        .expect("write ids");
    column.close().expect("close");
    for _ in 0..4 {
        let mut column = group.next_column().expect("column").expect("slot");
        column
            .typed::<ByteArrayType>()
            .write_batch(&[ByteArray::from("x")], Some(&[1]), None)
            .expect("write text");
        column.close().expect("close");
    }
    group.close().expect("close group");
    writer.close().expect("close writer");
}

#[test]
fn the_index_check_refuses_empty_incomplete_mistyped_and_unallowed_indexes() {
    let temp = TempDir::new("index-controls");
    let path = temp.0.join(INDEX_FILE);
    let ids = vec!["a".to_owned(), "b".to_owned()];
    let leading = INDEX_LEADING_COLUMNS;
    let rows = [index_row("a"), index_row("b")];

    write_index(&path, &leading, &rows);
    assert_eq!(index_violations(&path, &ids), Vec::<String>::new());

    let repeated = [index_row("a"), index_row("a"), index_row("b")];
    write_index(&path, &leading, &repeated);
    assert_eq!(index_violations(&path, &ids), Vec::<String>::new());

    write_index(&path, &leading, &[]);
    assert!(index_violations(&path, &ids)
        .iter()
        .any(|v| v.contains("no rows")));

    let missing = ["id", "kind", "license", "source_url"];
    write_index(&path, &missing, &rows);
    assert!(index_violations(&path, &ids)
        .iter()
        .any(|v| v.contains("leading columns")));

    let reordered = ["kind", "id", "label", "license", "source_url"];
    write_index(&path, &reordered, &rows);
    assert!(index_violations(&path, &ids)
        .iter()
        .any(|v| v.contains("leading columns")));

    write_integer_id_index(&path);
    assert!(index_violations(&path, &ids)
        .iter()
        .any(|v| v.contains("not an optional UTF-8 string")));

    let extra = [
        "id",
        "kind",
        "label",
        "license",
        "source_url",
        "readme_body",
    ];
    write_index(&path, &extra, &rows);
    assert!(index_violations(&path, &ids)
        .iter()
        .any(|v| v.contains("'readme_body' is not allow-listed")));

    let mut long = index_row("a");
    set(&mut long, "label", Some(&"x".repeat(257)));
    write_index(&path, &leading, &[long, index_row("b")]);
    assert!(index_violations(&path, &ids)
        .iter()
        .any(|v| v.contains("exceeds 256")));

    write_index(&path, &leading, &[index_row("a")]);
    assert!(index_violations(&path, &ids)
        .iter()
        .any(|v| v.contains("are not the node ids")));
}

#[test]
fn publish_layout_help_states_the_edge_evidence_rule() {
    let help = success(priora(&["publish-layout", "--help"]));
    assert!(
        help.contains("backed by a declared or stated claim"),
        "publish-layout help does not state the edge evidence rule:\n{help}"
    );
}

const SVLA: &str = "lerobot/svla_so101_pickplace";

/// Rewrites the svla robot-type conflict to the given status and claim kinds.
fn svla_conflict(rows: &mut [TableRow], resolved_to: Option<&str>) {
    for row in rows.iter_mut() {
        match resolved_to {
            Some(value) => {
                // The declared claim says `value`; the name claim stays inferred.
                if text(row, "claim_evidence_kind") == Some("declared_structured_field") {
                    set(row, "claim_value", Some(value));
                }
                set(row, "resolved_value", Some(value));
            }
            None => {
                // Two disagreeing declared claims stay unresolved.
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
        }
    }
}

fn uses_edge_with_svla_conflict(root: &Path, resolved_to: Option<&str>) -> PathBuf {
    let input = tampered(root, &fixture("live-search"), "conflicts.parquet", |rows| {
        svla_conflict(rows, resolved_to);
    });
    let edges = input.join("edges.parquet");
    let mut rows = read_rows(&edges);
    let nodes = read_rows(&input.join("nodes.parquet"));
    let retrieved_at = nodes
        .iter()
        .find(|row| text(row, "id") == Some(SVLA))
        .and_then(|row| text(row, "retrieved_at"))
        .expect("svla node retrieved_at");
    let mut uses = edge(SVLA, "uses", SVLA_INFO_JSON);
    set(&mut uses, "retrieved_at", Some(retrieved_at));
    rows.push(uses);
    write_rows(&edges, &rows);
    input
}

#[test]
fn a_robot_type_conflict_resolved_to_so101_does_not_block_a_uses_edge() {
    let temp = TempDir::new("resolved-uses");
    let declared = "so101_follower (meta/info.json declares robot_type so101_follower)";
    let input = uses_edge_with_svla_conflict(&temp.0, Some(declared));
    let snapshot = collect_and_publish(&temp.0, &input, "resolved-uses");
    let published = read_rows(&snapshot.join("edges.parquet"));
    assert!(published
        .iter()
        .any(|row| text(row, "from") == Some(SVLA) && text(row, "relation") == Some("uses")));
}

#[test]
fn an_unresolved_or_non_so101_robot_type_conflict_still_blocks_a_uses_edge() {
    for (tag, resolved_to) in [
        ("unresolved", None),
        (
            "other-robot",
            Some("so100_follower (meta/info.json declares robot_type so100_follower)"),
        ),
    ] {
        let temp = TempDir::new(&format!("blocked-uses-{tag}"));
        let input = uses_edge_with_svla_conflict(&temp.0, resolved_to);
        let output = priora(&[
            "collect-search",
            &path_arg(&input),
            &path_arg(&temp.0.join("bundle")),
            "blocked",
        ]);
        assert_eq!(output.status.code(), Some(2), "{tag}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(NAME_ONLY),
            "{tag}"
        );
    }
}

fn publish_fixture_bundle(root: &Path, name: &str, change: Option<Change>) -> Output {
    let bundle = root.join("bundle");
    copy_tables(&fixture("bundles").join(name), &bundle);
    if let Some(change) = change {
        let mut rows = read_rows(&bundle.join("edges.parquet"));
        change(&mut rows);
        write_rows(&bundle.join("edges.parquet"), &rows);
        write_manifest(&bundle, name);
    } else {
        fs::copy(
            fixture("bundles").join(name).join("manifest.json"),
            bundle.join("manifest.json"),
        )
        .expect("manifest");
    }
    priora(&[
        "publish-layout",
        &path_arg(&bundle),
        &path_arg(&root.join("tree")),
    ])
}

#[test]
fn recorded_evaluation_environments_keep_their_describes_edges() {
    for name in [
        "latchbench-so101",
        "so101-evaluation-sources",
        "so101-search-e1",
    ] {
        let temp = TempDir::new(&format!("evaluation-{name}"));
        success(publish_fixture_bundle(&temp.0, name, None));
    }
}

fn drop_run_on_edges(rows: &mut Vec<TableRow>) {
    rows.retain(|row| text(row, "relation") != Some("run_on"));
}

#[test]
fn a_describes_edge_without_evidence_needs_an_evaluation_record() {
    let temp = TempDir::new("no-evaluation-record");
    let output = publish_fixture_bundle(&temp.0, "latchbench-so101", Some(drop_run_on_edges));
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains(NAME_ONLY));

    // A node that is not an evaluation-record asset, whatever its format says.
    let temp = TempDir::new("plain-asset");
    let input = tampered(&temp.0, &fixture("live-search"), "nodes.parquet", |rows| {
        let node = rows
            .iter_mut()
            .find(|row| text(row, "id") == Some("neka-nat/kinpy"))
            .expect("kinpy node");
        set(node, "format", Some("Docker image"));
    });
    let edges = input.join("edges.parquet");
    let mut rows = read_rows(&edges);
    name_only_describes_edge(&mut rows);
    write_rows(&edges, &rows);
    let output = priora(&[
        "collect-search",
        &path_arg(&input),
        &path_arg(&temp.0.join("bundle")),
        "plain",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains(NAME_ONLY));
}
