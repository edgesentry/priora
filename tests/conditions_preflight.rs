//! Epic N follow-ups on the recorded conditions bundle: the typed fps_typed
//! Parquet column, exact set-equality list matching, and a full-golden default
//! compare. Every case is offline and deterministic.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use parquet::basic::Type as PhysicalType;
use parquet::file::reader::{FileReader, SerializedFileReader};

type TableRow = Vec<(String, Option<String>)>;

const CONDITIONS_BUNDLE: &str = "bundles/so101-conditions";
const CONDITIONS_OVERLAY: &str = "overlays/so101-conditions.json";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-conditions-preflight-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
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

fn preflight(bundle: &Path, overlay: &Path) -> String {
    success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]))
}

// ---- the typed fps_typed column is a real Parquet DOUBLE ----

#[test]
fn the_conditions_nodes_parquet_records_fps_typed_as_a_physical_double_column() {
    // The recorded bundle's nodes table must carry the typed numeric column
    // as a physical Parquet DOUBLE while fps stays a UTF-8 BYTE_ARRAY string,
    // so no reader ever has to guess a number out of raw text.
    let path = fixture(CONDITIONS_BUNDLE).join("nodes.parquet");
    let reader = SerializedFileReader::new(fs::File::open(&path).expect("open nodes.parquet"))
        .expect("read nodes.parquet metadata");
    let schema = reader.metadata().file_metadata().schema_descr();
    let column = |name: &str| {
        (0..schema.num_columns())
            .map(|index| schema.column(index))
            .find(|column| column.name() == name)
            .unwrap_or_else(|| panic!("nodes.parquet must carry a '{name}' column"))
    };
    assert_eq!(
        column("fps_typed").physical_type(),
        PhysicalType::DOUBLE,
        "fps_typed must be a typed numeric Parquet column"
    );
    assert_eq!(column("fps").physical_type(), PhysicalType::BYTE_ARRAY);
    assert_eq!(
        column("fps").converted_type(),
        parquet::basic::ConvertedType::UTF8
    );
    assert!(column("fps_typed").logical_type_ref().is_none());
}

#[test]
fn the_typed_fps_column_round_trips_through_the_public_writer_and_reader() {
    // A nodes-shaped table written through the production writer keeps its
    // fps_typed text through a write-read-write cycle, byte-identical, and
    // the raw fps text stays untouched beside it.
    let temp = TempDir::new("typed-column-roundtrip");
    let rows: Vec<TableRow> = vec![
        row_of("org/one-dataset", "30"),
        row_of("org/two-datasets", "30.0"),
    ];
    let table = priora::parquet::table_with_production_columns_named(
        "nodes.parquet",
        &[
            "id".to_owned(),
            "kind".to_owned(),
            "fps".to_owned(),
            "fps_typed".to_owned(),
        ],
        &rows,
    )
    .expect("production column order");
    let first = temp.path().join("first.nodes.parquet");
    priora::parquet::write_table(&first.display().to_string(), &table).expect("write table");

    let read_back = priora::parquet::read_table(&first.display().to_string()).expect("read table");
    assert_eq!(read_back.len(), 2);
    let cell = |row: &TableRow, name: &str| {
        row.iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.clone())
    };
    for row in &read_back {
        assert_eq!(cell(row, "fps_typed").as_deref(), Some("30"));
    }
    assert_eq!(cell(&read_back[0], "fps").as_deref(), Some("30"));
    assert_eq!(cell(&read_back[1], "fps").as_deref(), Some("30.0"));

    // The rewrite of what was read is byte-identical: one deterministic
    // rendering per f64 both ways.
    let table = priora::parquet::table_with_production_columns_named(
        "nodes.parquet",
        &[
            "id".to_owned(),
            "kind".to_owned(),
            "fps".to_owned(),
            "fps_typed".to_owned(),
        ],
        &read_back,
    )
    .expect("production column order");
    let second = temp.path().join("second.nodes.parquet");
    priora::parquet::write_table(&second.display().to_string(), &table).expect("rewrite table");
    assert_eq!(
        fs::read(&first).expect("first bytes"),
        fs::read(&second).expect("second bytes"),
        "a write-read-write cycle must reproduce the same Parquet bytes"
    );
}

#[test]
fn the_writer_refuses_an_fps_typed_value_that_is_not_a_finite_number() {
    // The typed column is parsed from the stored text, never copied as raw
    // bytes: a value that is not a finite number is an error, not a guess.
    let temp = TempDir::new("typed-column-refusal");
    let rows: Vec<TableRow> = vec![vec![
        ("id".to_owned(), Some("org/one-dataset".to_owned())),
        ("kind".to_owned(), Some("Dataset".to_owned())),
        ("fps".to_owned(), Some("30".to_owned())),
        ("fps_typed".to_owned(), Some("not-a-number".to_owned())),
    ]];
    let table =
        priora::parquet::table_with_named_columns(&["id", "kind", "fps", "fps_typed"], &rows);
    let path = temp.path().join("nodes.parquet");
    let error = priora::parquet::write_table(&path.display().to_string(), &table)
        .expect_err("a non-numeric fps_typed value must be refused");
    assert!(
        error.contains("'not-a-number' is not a finite number"),
        "{error}"
    );
    assert!(!path.exists(), "a refused write must leave no file behind");
}

fn row_of(id: &str, raw_fps: &str) -> TableRow {
    vec![
        ("id".to_owned(), Some(id.to_owned())),
        ("kind".to_owned(), Some("Dataset".to_owned())),
        ("fps".to_owned(), Some(raw_fps.to_owned())),
        // The stored numeric text the writer parses into the DOUBLE column:
        // both raw spellings read back as "30".
        ("fps_typed".to_owned(), Some("30".to_owned())),
    ]
}

// ---- list matching is exact set equality after alias expansion ----

fn mutated_overlay(temp: &TempDir, tag: &str, replacements: &[(&str, &str)]) -> PathBuf {
    let raw = fs::read_to_string(fixture(CONDITIONS_OVERLAY)).expect("conditions overlay");
    let mut text = raw;
    for (from, to) in replacements {
        assert!(
            text.contains(from),
            "the committed conditions overlay must contain {from:?}"
        );
        text = text.replace(from, to);
    }
    let path = temp.path().join(format!("{tag}.json"));
    fs::write(&path, text).expect("write mutated overlay");
    path
}

#[test]
fn a_list_premise_with_an_extra_local_name_is_not_matched() {
    // A local name no published list carries keeps the row from matching,
    // whatever the other names do.
    let temp = TempDir::new("extra-local-name");
    let overlay = mutated_overlay(
        &temp,
        "extra-local",
        &[(
            "\"camera_keys\": [\"front\", \"wrist\"]",
            "\"camera_keys\": [\"front\", \"wrist\", \"tail\"]",
        )],
    );
    let out = preflight(&fixture(CONDITIONS_BUNDLE), &overlay);
    assert!(
        !out.contains("    camera_keys: matched\n"),
        "an extra local name must keep the row from matching:\n{out}"
    );
    assert!(out.contains("    camera_keys: mismatched\n"), "{out}");
    assert!(!out.contains("      candidate: tail"), "{out}");
}

#[test]
fn a_partial_local_list_is_not_matched() {
    // Every stated name matches, yet the published lists carry one more
    // camera: the sets differ, so the row is never matched.
    let temp = TempDir::new("partial-local-list");
    let overlay = mutated_overlay(
        &temp,
        "partial-local",
        &[(
            "\"camera_keys\": [\"front\", \"wrist\"]",
            "\"camera_keys\": [\"front\"]",
        )],
    );
    let out = preflight(&fixture(CONDITIONS_BUNDLE), &overlay);
    assert!(
        !out.contains("    camera_keys: matched\n"),
        "a partial local list must keep the row from matching:\n{out}"
    );
    assert!(out.contains("    camera_keys: mismatched\n"), "{out}");
}

#[test]
fn two_local_names_matched_to_one_published_name_is_not_matched() {
    // front and wrist both alias to the same published camera, so the
    // second claim finds nothing free: not a match.
    let temp = TempDir::new("duplicate-claim");
    let overlay = mutated_overlay(
        &temp,
        "duplicate-claim",
        &[(
            "\"wrist\": \"observation.images.wrist\"",
            "\"wrist\": \"observation.images.front\"",
        )],
    );
    let out = preflight(&fixture(CONDITIONS_BUNDLE), &overlay);
    assert!(
        !out.contains("    camera_keys: matched\n"),
        "two local names standing for one published name must not match:\n{out}"
    );
    assert!(out.contains("    camera_keys: mismatched\n"), "{out}");
}

#[test]
fn an_empty_local_list_is_not_matched_against_a_published_list() {
    // No stated name at all is not a match for a dataset that publishes
    // cameras, and the row says so deterministically.
    let temp = TempDir::new("empty-local-list");
    let overlay = mutated_overlay(
        &temp,
        "empty-local",
        &[(
            "\"camera_keys\": [\"front\", \"wrist\"]",
            "\"camera_keys\": []",
        )],
    );
    let out = preflight(&fixture(CONDITIONS_BUNDLE), &overlay);
    assert!(
        !out.contains("    camera_keys: matched\n"),
        "an empty local list must not match a non-empty published list:\n{out}"
    );
    assert!(out.contains("    camera_keys: mismatched\n"), "{out}");
    assert!(
        out.contains("    camera_keys: mismatched\n      local: []\n"),
        "the empty local list prints as the empty JSON list:\n{out}"
    );
    // The other premises keep their own verdicts: only the mutated list
    // premise is affected.
    assert!(out.contains("    fps: matched\n"), "{out}");
    assert!(out.contains("    action_names: matched\n"), "{out}");
    assert!(out.contains("    state_names: unconfirmed\n"), "{out}");
}

// ---- the default compare output on the conditions bundle is a full golden ----

#[test]
fn compare_between_the_search_and_conditions_bundles_matches_the_committed_goldens() {
    // The default text compare keeps its exact shape between two recorded
    // bundles whose datasets carry ingested conditions properties, and no
    // conditions section or column leaks into it: the whole stdout is one
    // committed golden in each direction.
    let old = fixture("bundles/so101-search");
    let new = fixture(CONDITIONS_BUNDLE);
    let forward = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/bundles/compare-conditions-expected.txt"
    ));
    let reverse = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/bundles/compare-conditions-reverse-expected.txt"
    ));
    let forward_out = success(priora(&[
        "compare",
        &old.display().to_string(),
        &new.display().to_string(),
    ]));
    assert_eq!(forward_out, forward);
    let reverse_out = success(priora(&[
        "compare",
        &new.display().to_string(),
        &old.display().to_string(),
    ]));
    assert_eq!(reverse_out, reverse);
    for out in [&forward_out, &reverse_out] {
        assert!(out.starts_with("Compare "), "{out}");
        assert!(!out.contains("fps_typed"), "{out}");
        assert!(!out.contains("Local scene conditions"), "{out}");
    }
    // A second run is byte-identical: no clock, no randomness, no writes.
    assert_eq!(
        success(priora(&[
            "compare",
            &old.display().to_string(),
            &new.display().to_string(),
        ])),
        forward
    );
}

#[test]
fn preflight_conditions_prints_summary_and_scope_deterministically() {
    let bundle = fixture(CONDITIONS_BUNDLE);
    let overlay = fixture(CONDITIONS_OVERLAY);
    let first = preflight(&bundle, &overlay);
    let second = preflight(&bundle, &overlay);
    assert_eq!(first, second, "repeat runs must be byte-identical");

    assert!(
        first.contains(
            "  scope: checks every dataset in this bundle with recorded info.json conditions properties (not only assets linked to SO-101)\n"
        ),
        "{first}"
    );
    assert!(
        first.contains(
            "  1006labs/so101-table-clean-mujoco\n    summary: matched=3 mismatched=0 unconfirmed=2\n"
        ),
        "{first}"
    );
    assert!(
        first.contains(
            "  arash2060/so101-generalist-pretrain-v1\n    summary: matched=2 mismatched=1 unconfirmed=2\n"
        ),
        "{first}"
    );
    assert!(
        first.contains(
            "  lerobot/svla_so101_pickplace\n    scope: not linked to SO-101 in this bundle\n    summary: matched=2 mismatched=1 unconfirmed=2\n"
        ),
        "{first}"
    );
    assert!(
        first.contains(
            "  youliangtan/so101-table-cleanup\n    summary: matched=3 mismatched=0 unconfirmed=2\n"
        ),
        "{first}"
    );
    assert_eq!(
        first
            .matches("    scope: not linked to SO-101 in this bundle\n")
            .count(),
        1,
        "only the unlinked dataset should carry the unlinked marker:\n{first}"
    );
}

#[test]
fn preflight_list_matching_with_reordered_names_produces_identical_verdicts() {
    let temp = TempDir::new("reordered-cameras");
    let overlay = mutated_overlay(
        &temp,
        "reordered",
        &[(
            "\"camera_keys\": [\"front\", \"wrist\"]",
            "\"camera_keys\": [\"wrist\", \"front\"]",
        )],
    );
    let out = preflight(&fixture(CONDITIONS_BUNDLE), &overlay);
    assert_eq!(
        out.matches("    camera_keys: matched\n").count(),
        2,
        "{out}"
    );
    assert_eq!(
        out.matches("      alias: front -> observation.images.front\n      alias: wrist -> observation.images.wrist\n")
            .count(),
        2,
        "alias notes must stay in deterministic order:\n{out}"
    );
}
