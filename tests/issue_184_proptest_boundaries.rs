//! Deterministic proptest boundary coverage for untrusted inputs (issue #184).
//!
//! Three boundaries are exercised end to end through the public library and CLI
//! surface:
//!
//! 1. Local overlay JSON parsing (`preflight`): arbitrary or malformed overlay
//!    text, unknown fields, type mismatches, and invalid `overlay_id` / commit
//!    formats never panic and always reject invalid shapes with an error exit.
//! 2. Parquet deserialization (`parquet`): arbitrary, truncated, or corrupted
//!    byte slices never panic in table reading, and invalid data returns an
//!    `Err`.
//! 3. Bundle integrity (`bundle`): tampered stored conflict statuses or
//!    resolutions, and any forbidden `local:` prefix, are always rejected when
//!    a bundle is loaded.
//!
//! The seed, RNG algorithm, case budget, and shrink budget are fixed, so runs
//! are reproducible and PROPTEST_* environment variables cannot change them.
//! Failure persistence is off: a run never writes regression files into the
//! working tree, and a shrunk counterexample is printed instead.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed};
use serde_json::{json, Value};

use priora::conflict::{evaluate_conflict, ClaimEvidenceKind, ConflictClaim, ConflictStatus};
use priora::parquet::{
    read_table, read_table_column_names, table_with_named_columns, write_table, TableRow,
};

const SEED: u64 = 184;
const CASES: u32 = 96;
const MAX_SHRINK_ITERS: u32 = 1024;
const OVERLAY_FORMAT: &str = "priora-local-overlay";
const PARQUET_MAGIC_LEN: usize = 4;
const BUNDLE_FILES: [&str; 4] = [
    "manifest.json",
    "nodes.parquet",
    "edges.parquet",
    "conflicts.parquet",
];

fn config() -> Config {
    Config {
        cases: CASES,
        rng_algorithm: RngAlgorithm::ChaCha,
        rng_seed: RngSeed::Fixed(SEED),
        failure_persistence: None,
        max_shrink_iters: MAX_SHRINK_ITERS,
        ..Config::default()
    }
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_seq() -> u64 {
    TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
}

struct TempFile(PathBuf);

impl TempFile {
    fn write(tag: &str, bytes: &[u8]) -> (String, Self) {
        let path = std::env::temp_dir().join(format!(
            "priora-issue184-{tag}-{}-{}",
            std::process::id(),
            temp_seq()
        ));
        fs::write(&path, bytes).expect("write temp file");
        (path.display().to_string(), Self(path))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-issue184-dir-{tag}-{}-{}",
            std::process::id(),
            temp_seq()
        ));
        fs::create_dir_all(&path).expect("create temp directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn display(&self) -> String {
        self.0.display().to_string()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(rel)
}

fn priora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .expect("run priora")
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The process must finish with a normal exit code, write nothing to stdout,
/// and report an `error:` on stderr without panicking.
fn assert_clean_failure(output: &Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(2),
        "stdout: {}\nstderr: {}",
        stdout_text(output),
        stderr_text(output)
    );
    let stdout = stdout_text(output);
    assert!(
        stdout.is_empty(),
        "stdout must stay empty on failure: {stdout}"
    );
    let stderr = stderr_text(output);
    assert!(
        !stderr.contains("panicked"),
        "the CLI panicked instead of failing cleanly:\n{stderr}"
    );
    assert!(
        stderr.contains("error:"),
        "expected an 'error:' message on stderr:\n{stderr}"
    );
    stderr
}

fn assert_success(output: &Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        stderr_text(output)
    );
    assert!(
        stderr_text(output).is_empty(),
        "successful command wrote stderr: {}",
        stderr_text(output)
    );
    stdout_text(output)
}

// ---------------------------------------------------------------------------
// Boundary 1: local overlay JSON parsing (src/preflight.rs)
// ---------------------------------------------------------------------------

fn pinned_bundle() -> String {
    fixture("bundles/so101-pinned").display().to_string()
}

fn pinned_overlay_path() -> String {
    fixture("overlays/so101-mjcf-pin.json")
        .display()
        .to_string()
}

fn overlay_template() -> Value {
    let text =
        fs::read_to_string(fixture("overlays/so101-mjcf-pin.json")).expect("overlay fixture");
    serde_json::from_str(&text).expect("valid overlay fixture")
}

fn valid_document(overlay_id: &str, commit: &str) -> Value {
    let mut doc = overlay_template();
    doc["overlay_id"] = json!(overlay_id);
    doc["pin"]["commit"] = json!(commit);
    doc
}

const INVALID_VARIANTS: usize = 30;

/// Every variant is an overlay document that `read_overlay` must reject.
fn invalid_document(variant: usize, noise: &str) -> Value {
    match variant {
        0 => return json!([noise]),
        1 => return json!(format!("scalar {noise}")),
        2 => return json!(42),
        3 => return Value::Null,
        _ => {}
    }
    let mut doc = overlay_template();
    let mut object = doc
        .as_object_mut()
        .expect("overlay template is an object")
        .clone();
    match variant {
        4 => {
            object.insert(format!("unknown_top_{noise}"), json!(noise));
        }
        5 => {
            object
                .get_mut("pin")
                .and_then(Value::as_object_mut)
                .expect("pin object")
                .insert(format!("unknown_pin_{noise}"), json!(noise));
        }
        6 => {
            object.insert("format".to_owned(), json!(format!("wrong-{noise}")));
        }
        7 => {
            object.insert("format_version".to_owned(), json!(format!("wrong-{noise}")));
        }
        8 => {
            object.insert("overlay_id".to_owned(), json!(format!("bad id {noise}")));
        }
        9 => {
            object.insert("overlay_id".to_owned(), json!(""));
        }
        10 => {
            object.insert(
                "overlay_id".to_owned(),
                json!(format!("オーバーレイ{noise}")),
            );
        }
        11 => {
            object.insert("overlay_id".to_owned(), json!(format!("nested/id-{noise}")));
        }
        12 => {
            object
                .get_mut("pin")
                .and_then(Value::as_object_mut)
                .expect("pin object")
                .insert(
                    "commit".to_owned(),
                    json!("0123456789abcdef0123456789abcdef0123456"),
                );
        }
        13 => {
            object
                .get_mut("pin")
                .and_then(Value::as_object_mut)
                .expect("pin object")
                .insert(
                    "commit".to_owned(),
                    json!("0123456789abcdef0123456789abcdef012345678"),
                );
        }
        14 => {
            object
                .get_mut("pin")
                .and_then(Value::as_object_mut)
                .expect("pin object")
                .insert(
                    "commit".to_owned(),
                    json!("0123456789ABCDEF0123456789abcdef01234567"),
                );
        }
        15 => {
            object
                .get_mut("pin")
                .and_then(Value::as_object_mut)
                .expect("pin object")
                .insert(
                    "commit".to_owned(),
                    json!("g123456789abcdef0123456789abcdef0123456"),
                );
        }
        16 => {
            object
                .get_mut("pin")
                .and_then(Value::as_object_mut)
                .expect("pin object")
                .insert(
                    "source_url".to_owned(),
                    json!(format!("http://example.test/{noise}")),
                );
        }
        17 => {
            object.insert("format".to_owned(), json!(7));
        }
        18 => {
            object.insert("format_version".to_owned(), json!(1));
        }
        19 => {
            object.insert("overlay_id".to_owned(), json!(42));
        }
        20 => {
            object.insert("pin".to_owned(), Value::Null);
        }
        21 => {
            object.insert("pin".to_owned(), json!(3));
        }
        22 => {
            object
                .get_mut("pin")
                .and_then(Value::as_object_mut)
                .expect("pin object")
                .insert("asset".to_owned(), json!(9));
        }
        23 => {
            object
                .get_mut("pin")
                .and_then(Value::as_object_mut)
                .expect("pin object")
                .insert("commit".to_owned(), json!(40));
        }
        24 => {
            object
                .get_mut("pin")
                .and_then(Value::as_object_mut)
                .expect("pin object")
                .insert("source_url".to_owned(), json!(8));
        }
        25 => {
            object.remove("format");
        }
        26 => {
            object.remove("pin");
        }
        27 => {
            object.insert(
                "conditions".to_owned(),
                json!(format!("not-object-{noise}")),
            );
        }
        28 => {
            object.insert("runtime".to_owned(), json!(noise));
        }
        _ => {
            object.insert(
                "conditions".to_owned(),
                json!({ format!("unknown_condition_{noise}"): noise }),
            );
        }
    }
    Value::Object(object)
}

/// The error text a rejected invalid shape must carry, so a weakened guard
/// cannot silently fall through to a later, unrelated failure.
fn expected_error_needle(variant: usize) -> &'static str {
    match variant {
        4 | 5 => "unexpected field",
        6 => "expected 'priora-local-overlay'",
        7 => "expected '1'",
        8..=11 => "invalid overlay_id",
        12..=15 => "must be exactly 40 lowercase hex characters",
        16 => "must start with https://",
        17 | 25 => "no 'format' string",
        18 => "no 'format_version' string",
        19 => "no 'overlay_id' string",
        20 | 21 | 26 => "no 'pin' object",
        22 => "no 'asset' string",
        23 => "no 'commit' string",
        24 => "no 'source_url' string",
        27 | 29 => "conditions",
        28 => "runtime",
        _ => "error:",
    }
}

fn run_preflight_overlay(text: &str) -> Output {
    let (overlay, _guard) = TempFile::write("overlay", text.as_bytes());
    priora(&["preflight", &pinned_bundle(), &overlay])
}

fn run_preflight(bundle: &str, overlay: &str) -> Output {
    priora(&["preflight", bundle, overlay])
}

#[test]
fn overlay_invalid_shape_catalog_is_rejected() {
    for variant in 0..INVALID_VARIANTS {
        let text = serde_json::to_string(&invalid_document(variant, "fixed"))
            .expect("serialize invalid overlay");
        let output = run_preflight_overlay(&text);
        let stderr = assert_clean_failure(&output);
        let needle = expected_error_needle(variant);
        assert!(
            stderr.contains(needle),
            "variant {variant} must report {needle:?}:\n{stderr}"
        );
    }
}

#[test]
fn overlay_malformed_text_catalog_is_rejected() {
    let valid = serde_json::to_string(&overlay_template()).expect("serialize valid overlay");
    for text in [
        "",
        " ",
        "{",
        "}",
        "{\"format\":",
        "null",
        "true",
        "42",
        "\"text\"",
        "[]",
        "{}",
        "{,}",
        "{\"a\":1,}",
        &format!("{valid}{valid}"),
        &format!("{{\"format\":\"{OVERLAY_FORMAT}\",}}"),
        "\u{0}\u{1f}\u{7f}",
    ] {
        let output = run_preflight_overlay(text);
        let stderr = assert_clean_failure(&output);
        assert!(
            !stderr.contains("panicked"),
            "malformed overlay text must not panic:\n{stderr}"
        );
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn overlay_arbitrary_text_never_panics(chars in vec(any::<char>(), 0..300)) {
        let text: String = chars.into_iter().collect();
        let output = run_preflight_overlay(&text);
        let code = output.status.code();
        prop_assert!(code == Some(0) || code == Some(2), "unexpected exit: {code:?}");
        let stderr = stderr_text(&output);
        prop_assert!(
            !stderr.contains("panicked"),
            "the CLI panicked on arbitrary overlay text:\n{stderr}"
        );
        if code == Some(2) {
            prop_assert!(
                stderr.contains("error:"),
                "failed run must report an error:\n{stderr}"
            );
            prop_assert!(stdout_text(&output).is_empty(), "stdout on failure:\n{}", stdout_text(&output));
        }
    }

    #[test]
    fn overlay_invalid_shapes_are_rejected(
        variant in 0usize..INVALID_VARIANTS,
        noise in "[a-z0-9]{0,12}",
    ) {
        let text = serde_json::to_string(&invalid_document(variant, &noise))
            .expect("serialize invalid overlay");
        let output = run_preflight_overlay(&text);
        let stderr = assert_clean_failure(&output);
        let needle = expected_error_needle(variant);
        prop_assert!(
            stderr.contains(needle),
            "variant {variant} must report {needle:?}:\n{stderr}"
        );
    }

    #[test]
    fn overlay_valid_shapes_are_accepted(
        overlay_id in "[a-z0-9]{1,12}",
        commit in "[0-9a-f]{40}",
    ) {
        let overlay_id = format!("issue184-{overlay_id}");
        let text = serde_json::to_string(&valid_document(&overlay_id, &commit))
            .expect("serialize valid overlay");
        let (path, _guard) = TempFile::write("overlay-valid", text.as_bytes());
        let output = run_preflight(&pinned_bundle(), &path);
        let stdout = assert_success(&output);
        prop_assert!(
            stdout.starts_with(&format!("Preflight {overlay_id} on bundle")),
            "report must name the overlay:\n{stdout}"
        );
    }
}

// ---------------------------------------------------------------------------
// Boundary 2: Parquet deserialization (src/parquet.rs)
// ---------------------------------------------------------------------------

fn valid_parquet_rows() -> Vec<TableRow> {
    vec![
        vec![
            ("id".to_owned(), Some("asset-one".to_owned())),
            ("kind".to_owned(), Some("Dataset".to_owned())),
            ("label".to_owned(), Some("first asset".to_owned())),
        ],
        vec![
            ("id".to_owned(), Some("asset-two".to_owned())),
            ("kind".to_owned(), Some("SimulationAsset".to_owned())),
            ("label".to_owned(), None),
        ],
    ]
}

fn valid_parquet_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let rows = valid_parquet_rows();
        let table = table_with_named_columns(&["id", "kind", "label"], &rows);
        let (path, guard) = TempFile::write("parquet-valid", b"");
        write_table(&path, &table).expect("write valid parquet");
        let bytes = fs::read(&path).expect("read valid parquet back");
        drop(guard);
        bytes
    })
}

fn read_both(path: &str) -> (Result<Vec<TableRow>, String>, Result<Vec<String>, String>) {
    (read_table(path), read_table_column_names(path))
}

#[test]
fn parquet_valid_writer_bytes_read_back_ok() {
    let (path, _guard) = TempFile::write("parquet-readback", valid_parquet_bytes());
    let (rows, names) = read_both(&path);
    assert_eq!(rows.expect("valid rows must read").len(), 2);
    assert_eq!(
        names.expect("valid column names must read"),
        vec!["id", "kind", "label"]
    );
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn parquet_arbitrary_bytes_never_panic(bytes in vec(any::<u8>(), 0..512)) {
        let (path, _guard) = TempFile::write("parquet-arbitrary", &bytes);
        let (rows, names) = read_both(&path);
        if bytes.len() < PARQUET_MAGIC_LEN {
            prop_assert!(rows.is_err(), "short byte slice must be invalid");
            prop_assert!(names.is_err(), "short byte slice must be invalid");
        }
    }

    #[test]
    fn parquet_truncated_valid_bytes_return_error(len in 0usize..valid_parquet_bytes().len()) {
        let truncated = &valid_parquet_bytes()[..len];
        prop_assert!(truncated.len() < valid_parquet_bytes().len());
        let (path, _guard) = TempFile::write("parquet-truncated", truncated);
        let (rows, names) = read_both(&path);
        prop_assert!(rows.is_err(), "truncated rows unexpectedly read: {rows:?}");
        prop_assert!(names.is_err(), "truncated columns unexpectedly read: {names:?}");
        let (full_path, _full_guard) = TempFile::write("parquet-truncated-untouched", valid_parquet_bytes());
        let (full_rows, full_names) = read_both(&full_path);
        prop_assert!(full_rows.is_ok(), "untouched bytes must still read: {full_rows:?}");
        prop_assert!(full_names.is_ok(), "untouched bytes must still read: {full_names:?}");
    }

    #[test]
    fn parquet_corrupted_bytes_never_panic(
        flip in any::<proptest::sample::Index>(),
        bit in 0u8..8,
    ) {
        let mut corrupted = valid_parquet_bytes().to_vec();
        let at = flip.index(corrupted.len());
        corrupted[at] ^= 1 << bit;
        let (path, _guard) = TempFile::write("parquet-corrupted", &corrupted);
        let (rows, names) = read_both(&path);
        let touches_magic = at < PARQUET_MAGIC_LEN || at + PARQUET_MAGIC_LEN > corrupted.len();
        if touches_magic {
            prop_assert!(rows.is_err(), "corrupted Parquet magic must be invalid: {rows:?}");
            prop_assert!(names.is_err(), "corrupted Parquet magic must be invalid: {names:?}");
        }
        let (full_path, _full_guard) = TempFile::write("parquet-corrupted-untouched", valid_parquet_bytes());
        let (full_rows, full_names) = read_both(&full_path);
        prop_assert!(full_rows.is_ok(), "untouched bytes must still read: {full_rows:?}");
        prop_assert!(full_names.is_ok(), "untouched bytes must still read: {full_names:?}");
    }
}

// ---------------------------------------------------------------------------
// Boundary 3: bundle integrity (src/bundle.rs, validate_bundle_rows)
// ---------------------------------------------------------------------------

fn copy_pinned_bundle(tag: &str) -> (TempDir, String) {
    let dir = TempDir::new(tag);
    for name in BUNDLE_FILES {
        fs::copy(
            fixture(&format!("bundles/so101-pinned/{name}")),
            dir.path().join(name),
        )
        .expect("copy bundle file");
    }
    let path = dir.display();
    (dir, path)
}

fn column_text<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
}

fn set_cell(row: &mut TableRow, column: &str, value: &str) {
    row.iter_mut()
        .find(|(key, _)| key == column)
        .unwrap_or_else(|| panic!("recorded column '{column}'"))
        .1 = Some(value.to_owned());
}

fn table_path(bundle: &str, table: &str) -> String {
    format!("{bundle}/{table}.parquet")
}

fn read_table_rows(bundle: &str, table: &str) -> (Vec<TableRow>, Vec<String>) {
    let path = table_path(bundle, table);
    let rows = read_table(&path).expect("recorded bundle table");
    let columns = read_table_column_names(&path).expect("recorded bundle columns");
    (rows, columns)
}

fn rewrite_table(bundle: &str, table: &str, columns: &[String], rows: &[TableRow]) {
    let names: Vec<&str> = columns.iter().map(String::as_str).collect();
    let rebuilt = table_with_named_columns(&names, rows);
    write_table(&table_path(bundle, table), &rebuilt).expect("rewrite bundle table");
}

fn conflict_group_key(conflicts: &[TableRow]) -> (String, String) {
    let first = conflicts.first().expect("fixture conflict row");
    (
        column_text(first, "conflict_id")
            .expect("fixture conflict_id")
            .to_owned(),
        column_text(first, "subject")
            .expect("fixture subject")
            .to_owned(),
    )
}

fn in_group(row: &TableRow, key: &(String, String)) -> bool {
    column_text(row, "conflict_id") == Some(key.0.as_str())
        && column_text(row, "subject") == Some(key.1.as_str())
}

fn group_claims(conflicts: &[TableRow], key: &(String, String)) -> Vec<ConflictClaim> {
    conflicts
        .iter()
        .filter(|row| in_group(row, key))
        .map(|row| ConflictClaim {
            value: column_text(row, "claim_value")
                .expect("fixture claim value")
                .to_owned(),
            source_url: column_text(row, "claim_source_url")
                .expect("fixture claim source")
                .to_owned(),
            evidence_kind: ClaimEvidenceKind::parse(
                column_text(row, "claim_evidence_kind").expect("fixture evidence kind"),
            )
            .expect("valid fixture evidence kind"),
        })
        .collect()
}

fn tamper_conflict_group(
    conflicts: &mut [TableRow],
    key: &(String, String),
    column: &str,
    value: &str,
) {
    let mut changed = 0;
    for row in conflicts.iter_mut() {
        if in_group(row, key) {
            set_cell(row, column, value);
            changed += 1;
        }
    }
    assert!(changed > 0, "target conflict group must exist");
}

fn assert_bundle_rejected(bundle: &str, needle: &str) {
    let output = run_preflight(bundle, &pinned_overlay_path());
    let stderr = assert_clean_failure(&output);
    assert!(
        stderr.contains("invalid bundle rows"),
        "expected a bundle validation failure:\n{stderr}"
    );
    assert!(stderr.contains(needle), "missing {needle:?} in:\n{stderr}");
}

#[test]
fn bundle_untampered_copy_is_accepted() {
    let (_guard, bundle) = copy_pinned_bundle("untampered");
    let output = run_preflight(&bundle, &pinned_overlay_path());
    assert_success(&output);
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn bundle_tampered_conflict_status_is_rejected(choice in 0usize..4) {
        let (_guard, bundle) = copy_pinned_bundle("tamper-status");
        let (mut conflicts, columns) = read_table_rows(&bundle, "conflicts");
        let key = conflict_group_key(&conflicts);
        let expected = evaluate_conflict(&group_claims(&conflicts, &key));
        let options = if expected.status == ConflictStatus::Resolved {
            ["unresolved", "invented", "", "RESOLVED"]
        } else {
            ["resolved", "invented", "", "UNRESOLVED"]
        };
        let tampered = options[choice];
        prop_assert_ne!(tampered, expected.status.as_str());
        tamper_conflict_group(&mut conflicts, &key, "status", tampered);
        rewrite_table(&bundle, "conflicts", &columns, &conflicts);
        assert_bundle_rejected(&bundle, "status");
    }

    #[test]
    fn bundle_tampered_resolution_is_rejected(
        field in 0usize..3,
        suffix in "[a-z0-9]{0,10}",
    ) {
        let (_guard, bundle) = copy_pinned_bundle("tamper-resolution");
        let (mut conflicts, columns) = read_table_rows(&bundle, "conflicts");
        let key = conflict_group_key(&conflicts);
        let expected = evaluate_conflict(&group_claims(&conflicts, &key));
        let columns_names = ["resolution_rule", "resolved_value", "resolved_source_url"];
        let expected_values = [
            expected.resolution_rule.map(str::to_owned),
            expected.resolved_value.clone(),
            expected.resolved_source_url.clone(),
        ];
        let replacement = match expected_values[field].as_deref() {
            Some(base) => format!("{base}#tampered-{suffix}"),
            None => format!("tampered-{suffix}"),
        };
        tamper_conflict_group(&mut conflicts, &key, columns_names[field], &replacement);
        rewrite_table(&bundle, "conflicts", &columns, &conflicts);
        assert_bundle_rejected(&bundle, "status/resolution does not match");
    }

    #[test]
    fn bundle_local_prefix_is_rejected(
        placement in 0usize..4,
        suffix in vec(any::<char>(), 0..12),
    ) {
        let (_guard, bundle) = copy_pinned_bundle("local-prefix");
        let local: String = format!("local:{}", suffix.into_iter().collect::<String>());
        match placement {
            0 => {
                let (mut nodes, columns) = read_table_rows(&bundle, "nodes");
                set_cell(&mut nodes[0], "id", &local);
                rewrite_table(&bundle, "nodes", &columns, &nodes);
            }
            1 | 2 => {
                let (mut edges, columns) = read_table_rows(&bundle, "edges");
                set_cell(&mut edges[0], if placement == 1 { "from" } else { "to" }, &local);
                rewrite_table(&bundle, "edges", &columns, &edges);
            }
            _ => {
                let (mut conflicts, columns) = read_table_rows(&bundle, "conflicts");
                set_cell(&mut conflicts[0], "conflict_id", &local);
                rewrite_table(&bundle, "conflicts", &columns, &conflicts);
            }
        }
        assert_bundle_rejected(&bundle, "forbidden local overlay prefix");
    }
}
