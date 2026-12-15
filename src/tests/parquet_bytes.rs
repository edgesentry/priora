use std::fs;

use crate::json::Parser;
use crate::live::TempDirGuard;
use crate::parquet::{
    edges_table, read_edge_table, read_table, read_table_column_names, table_rows,
    table_with_production_columns_named, write_table, TableRow,
};

#[test]
fn recorded_fixture_parquet_matches_production_writer_bytes() {
    // Every committed recorded Parquet table except the explicit Snappy read
    // fixture must be byte-identical to reading it and writing it back through
    // the production writer, so a later re-record cannot diverge on column
    // order or encoding.
    let fixtures = format!("{}/fixtures", env!("CARGO_MANIFEST_DIR"));
    let mut paths = Vec::new();
    visit_parquet_files(std::path::Path::new(&fixtures), &mut paths);
    paths.sort();
    assert!(
        !paths.is_empty(),
        "the fixtures tree must contain recorded Parquet tables"
    );
    let scratch = format!(
        "{}/priora-production-parquet-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _guard = TempDirGuard(scratch.clone());
    fs::create_dir_all(&scratch).expect("create rewrite scratch");
    let mut mismatches = Vec::new();
    for path in &paths {
        let relative_path = path.strip_prefix(&fixtures).expect("fixture path");
        if is_explicit_snappy_read_fixture(relative_path) {
            continue;
        }
        let relative = relative_path.display().to_string();
        let path_str = path.to_str().expect("utf-8 path");
        let rows = read_table(path_str)
            .unwrap_or_else(|error| panic!("cannot read fixtures/{relative}: {error}"));
        let present = read_table_column_names(path_str)
            .unwrap_or_else(|error| panic!("cannot read columns of fixtures/{relative}: {error}"));
        let table = table_with_production_columns_named(
            path.file_name()
                .and_then(|name| name.to_str())
                .expect("file name"),
            &present,
            &rows,
        )
        .unwrap_or_else(|error| panic!("fixtures/{relative}: {error}"));
        let rewritten = format!("{scratch}/{}", relative.replace('/', "__"));
        if let Some(parent) = std::path::Path::new(&rewritten).parent() {
            fs::create_dir_all(parent).expect("rewrite parent");
        }
        write_table(&rewritten, &table)
            .unwrap_or_else(|error| panic!("cannot rewrite fixtures/{relative}: {error}"));
        let committed = fs::read(path).expect("committed bytes");
        let produced = fs::read(&rewritten).expect("produced bytes");
        if committed != produced {
            mismatches.push(format!("fixtures/{relative}"));
        }
    }
    assert!(
        mismatches.is_empty(),
        "these recorded tables are not byte-identical to a production-writer rewrite: {}",
        mismatches.join(", ")
    );
}

// Identity of the committed Snappy read fixture, compared by path
// components so a backslash-separated relative path still matches.
fn is_explicit_snappy_read_fixture(relative: &std::path::Path) -> bool {
    const EXPECTED: &[&str] = &["bundles", "so101-search-snappy", "conflicts.parquet"];
    let mut parts = Vec::new();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return false;
        };
        let Some(name) = name.to_str() else {
            return false;
        };
        // On hosts where '\' is not a separator, a Windows-style display
        // string is a single Normal component; split it so the match is
        // independent of the host separator.
        parts.extend(name.split('\\').filter(|part| !part.is_empty()));
    }
    parts == EXPECTED
}

#[test]
fn explicit_snappy_read_fixture_matches_slash_and_backslash_relative_paths() {
    assert!(is_explicit_snappy_read_fixture(std::path::Path::new(
        "bundles/so101-search-snappy/conflicts.parquet"
    )));
    assert!(
        is_explicit_snappy_read_fixture(std::path::Path::new(
            r"bundles\so101-search-snappy\conflicts.parquet"
        )),
        "a backslash-separated relative path must match"
    );
    let mut pushed = std::path::PathBuf::new();
    pushed.push("bundles");
    pushed.push("so101-search-snappy");
    pushed.push("conflicts.parquet");
    assert!(is_explicit_snappy_read_fixture(&pushed));
    assert!(!is_explicit_snappy_read_fixture(std::path::Path::new(
        "bundles/so101-search/conflicts.parquet"
    )));
    assert!(!is_explicit_snappy_read_fixture(std::path::Path::new(
        "bundles/so101-search-snappy/nodes.parquet"
    )));
}

#[test]
fn edges_table_rejects_edge_json_without_retrieved_at() {
    let doc = Parser::new(
        r#"{"edges":[{"from":"a","to":"b","relation":"uses","asserting_source":"https://example.com/source"}]}"#,
    )
    .parse()
    .expect("edge JSON");
    let error = match edges_table(&doc) {
        Ok(_) => panic!("an edge JSON without retrieved_at must be rejected"),
        Err(error) => error,
    };
    assert!(error.contains("edge 1"), "{error}");
    assert!(error.contains("retrieved_at"), "{error}");
}

fn edge_row(retrieved_at: &str) -> TableRow {
    [
        ("from", "a"),
        ("to", "b"),
        ("relation", "uses"),
        ("asserting_source", "https://example.com/source"),
        ("retrieved_at", retrieved_at),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), Some(value.to_owned())))
    .collect()
}

#[test]
fn production_edge_sort_includes_retrieved_at() {
    let rows = vec![
        edge_row("2026-12-01T10:38:31Z"),
        edge_row("2026-12-01T10:38:30Z"),
    ];
    let present = ["from", "to", "relation", "asserting_source", "retrieved_at"]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let table = table_with_production_columns_named("edges.parquet", &present, &rows)
        .expect("production edge table");
    let sorted = table_rows(&table);
    assert_eq!(
        sorted[0]
            .iter()
            .find(|(key, _)| key == "retrieved_at")
            .and_then(|(_, value)| value.as_deref()),
        Some("2026-12-01T10:38:30Z")
    );
}

fn visit_parquet_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).expect("read fixtures") {
        let entry = entry.expect("entry");
        let path = entry.path();
        if path.is_dir() {
            visit_parquet_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("parquet") {
            out.push(path);
        }
    }
}

#[test]
fn read_edge_table_rejects_an_empty_table_without_the_retrieved_at_column() {
    let scratch = format!(
        "{}/priora-empty-legacy-edges-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _guard = TempDirGuard(scratch.clone());
    fs::create_dir_all(&scratch).expect("create scratch");
    let path = format!("{scratch}/edges.parquet");
    let table = crate::parquet::table_with_named_columns(
        &["from", "to", "relation", "asserting_source"],
        &[],
    );
    write_table(&path, &table).expect("write column-less edges");
    let error = read_edge_table(&path).expect_err("an edges table without retrieved_at must fail");
    assert!(error.contains("retrieved_at"), "{error}");
}
