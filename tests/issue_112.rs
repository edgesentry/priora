use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use priora::parquet::{
    read_table, read_table_column_names, table_with_production_columns_named, write_table, TableRow,
};
use priora::sha256::hex_digest;
use priora::skipped::{
    dataset_skip, read_skipped_table, repository_skip, write_skipped_table, SkipReason,
    SkippedCandidate, SKIPPED_FILE,
};
use serde_json::Value;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-issue-112-{}-{}-{tag}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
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

fn path(path: &Path) -> &str {
    path.to_str().expect("UTF-8 test path")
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
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "successful command wrote stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 stdout")
}

fn failure(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn copy_files(source: &Path, destination: &Path, names: &[&str]) {
    fs::create_dir(destination).expect("copy destination");
    for name in names {
        fs::copy(source.join(name), destination.join(name)).expect("copy fixture file");
    }
}

fn copy_tables(destination: &Path) {
    copy_files(
        &root().join("fixtures/live-search"),
        destination,
        &["nodes.parquet", "edges.parquet", "conflicts.parquet"],
    );
}

fn copy_bundle(destination: &Path) {
    let source = root().join("fixtures/bundles/so101-search");
    fs::create_dir(destination).expect("bundle destination");
    for entry in fs::read_dir(source).expect("fixture bundle") {
        let entry = entry.expect("fixture bundle entry");
        fs::copy(entry.path(), destination.join(entry.file_name())).expect("copy bundle file");
    }
}

fn candidate(id: &str, source_url: &str, reason: SkipReason) -> SkippedCandidate {
    SkippedCandidate::new(id, source_url, reason).expect("valid skipped candidate")
}

fn write_raw_skipped_with_columns(file_path: &Path, rows: &[TableRow], present: &[String]) {
    let table = table_with_production_columns_named(SKIPPED_FILE, present, rows)
        .expect("raw skipped table schema");
    write_table(path(file_path), &table).expect("write raw skipped table");
}

fn write_raw_skipped(path: &Path, rows: &[TableRow]) {
    let mut present = Vec::new();
    for row in rows {
        for (name, _) in row {
            if !present.contains(name) {
                present.push(name.clone());
            }
        }
    }
    write_raw_skipped_with_columns(path, rows, &present);
}

fn raw_row(id: &str, source_url: &str, reason: &str) -> TableRow {
    vec![
        ("id".to_owned(), Some(id.to_owned())),
        ("source_url".to_owned(), Some(source_url.to_owned())),
        ("reason".to_owned(), Some(reason.to_owned())),
    ]
}

fn json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("JSON file")).expect("valid JSON")
}

fn ask(dir: &Path) -> Output {
    priora(&["ask-search", path(dir)])
}

fn publish(bundle: &Path, out: &Path) -> Output {
    priora(&["publish-layout", path(bundle), path(out)])
}

#[test]
fn collection_skip_helpers_and_writer_cover_every_existing_skip_path() {
    let temp = TempDir::new("collection");
    let out = temp.0.join("tables");
    copy_tables(&out);
    let mut skips = Vec::new();
    for (id, card, info) in [
        ("org/dataset-no-card", None, Some("{}")),
        ("org/dataset-no-info", Some("# card"), None),
        ("org/dataset-no-both", None, None),
    ] {
        let skip = dataset_skip(id, card, info).expect("incomplete dataset must be skipped");
        assert_eq!(skip.id, id);
        assert_eq!(
            skip.source_url,
            format!("https://huggingface.co/datasets/{id}")
        );
        assert_eq!(skip.reason, SkipReason::MissingMetadataFile);
        skips.push(skip);
    }
    for (id, readme) in [
        ("org/repo-no-format", "A model of the SO-101 arm."),
        ("org/repo-no-name", "A URDF model of another arm."),
    ] {
        let skip = repository_skip(id, readme).expect("non-asset repository must be skipped");
        assert_eq!(skip.id, id);
        assert_eq!(skip.source_url, format!("https://github.com/{id}"));
        assert_eq!(skip.reason, SkipReason::UnsupportedRepoType);
        skips.push(skip);
    }
    assert!(dataset_skip("org/complete", Some("# card"), Some("{}")).is_none());
    assert!(repository_skip("org/asset", "An MJCF model of SO-101.").is_none());

    skips.reverse();
    write_skipped_table(path(&out), &skips).expect("write skipped sidecar");
    for name in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        SKIPPED_FILE,
    ] {
        assert!(out.join(name).is_file(), "missing {name}");
    }
    assert_eq!(
        read_table_column_names(path(&out.join(SKIPPED_FILE))).expect("sidecar columns"),
        ["id", "source_url", "reason"]
    );
    let read = read_skipped_table(path(&out)).expect("read skipped sidecar");
    let mut expected = skips.clone();
    expected.sort_by(|left, right| {
        (&left.id, left.reason.as_str()).cmp(&(&right.id, right.reason.as_str()))
    });
    assert_eq!(read, expected);
    let raw = read_table(path(&out.join(SKIPPED_FILE))).expect("raw sidecar rows");
    assert_eq!(raw.len(), 5);
    assert!(raw.iter().all(|row| row.len() == 3));
    assert!(raw
        .iter()
        .flatten()
        .all(|(_, value)| value.as_deref().is_some_and(|value| !value.is_empty())));

    let first_bytes = fs::read(out.join(SKIPPED_FILE)).expect("sidecar bytes");
    skips.reverse();
    write_skipped_table(path(&out), &skips).expect("rewrite skipped sidecar");
    assert_eq!(
        fs::read(out.join(SKIPPED_FILE)).expect("rewritten sidecar"),
        first_bytes,
        "input order must not change deterministic bytes"
    );
    let text = String::from_utf8_lossy(&first_bytes);
    for forbidden in [
        "no readable meta/info.json",
        "no readable README.md",
        "README states no MJCF or URDF asset format",
        "README names no SO-101",
        "HTTP/1.1 500",
    ] {
        assert!(
            !text.contains(forbidden),
            "stored free-form text {forbidden:?}"
        );
    }
}

#[test]
fn reason_codes_are_a_closed_two_value_enum_and_raw_text_is_rejected() {
    assert_eq!(
        SkipReason::ALL.map(|reason| reason.as_str()),
        [
            "missing_metadata_file",
            "unsupported_repo_type",
            "search_truncated",
            "unconfirmed_robot_type",
            "oversized_remote_file",
            "timed_out_remote_request",
            "transient_transport_error",
            "unavailable_remote_item",
            "invalid_utf8_remote_file"
        ]
    );
    for reason in SkipReason::ALL {
        assert_eq!(SkipReason::parse(reason.as_str()), Ok(reason));
    }
    for free_form in [
        "no readable meta/info.json",
        "README names no SO-101",
        "HTTP/1.1 500 Internal Server Error",
        "unsupported_repo_type ",
        "fetch_error",
    ] {
        assert!(
            SkipReason::parse(free_form).is_err(),
            "accepted {free_form:?}"
        );
        assert!(
            SkippedCandidate::from_strings(
                "org/rejected",
                "https://github.com/org/rejected",
                free_form
            )
            .is_err(),
            "raw writer input accepted {free_form:?}"
        );
    }
    assert!(SkippedCandidate::new(
        "",
        "https://github.com/org/repo",
        SkipReason::UnsupportedRepoType
    )
    .is_err());
    assert!(SkippedCandidate::new("org/repo", "", SkipReason::UnsupportedRepoType).is_err());
}

#[test]
fn an_empty_write_removes_a_leftover_sidecar_without_touching_graph_tables() {
    let temp = TempDir::new("leftover");
    let out = temp.0.join("tables");
    copy_tables(&out);
    let skip = dataset_skip("org/removed", None, None).expect("dataset skip");
    write_skipped_table(path(&out), &[skip]).expect("write initial skip");
    assert!(out.join(SKIPPED_FILE).exists());
    let before = fs::read(out.join("nodes.parquet")).expect("nodes before");
    write_skipped_table(path(&out), &[]).expect("empty write removes stale sidecar");
    assert!(!out.join(SKIPPED_FILE).exists());
    write_skipped_table(path(&out), &[]).expect("absent stale sidecar is a no-op");
    assert_eq!(
        fs::read(out.join("nodes.parquet")).expect("nodes after"),
        before
    );
}

#[test]
fn ask_search_appends_only_sorted_ids_and_fixed_reason_codes() {
    let temp = TempDir::new("ask-valid");
    let fixture = root().join("fixtures/live-search");
    let baseline = success(ask(&fixture));
    assert!(!baseline.contains("Skipped during collection:"));
    let tables = temp.0.join("tables");
    copy_tables(&tables);
    let skips = vec![
        candidate(
            "z-org/plain-repo",
            "https://github.com/z-org/plain-repo",
            SkipReason::UnsupportedRepoType,
        ),
        candidate(
            "a-org/missing-info",
            "https://huggingface.co/datasets/a-org/missing-info",
            SkipReason::MissingMetadataFile,
        ),
    ];
    write_skipped_table(path(&tables), &skips).expect("valid skipped table");
    let answer = success(ask(&tables));
    assert_eq!(
        answer,
        format!(
            "{baseline}Skipped during collection:\n  a-org/missing-info  missing_metadata_file\n  z-org/plain-repo  unsupported_repo_type\n"
        )
    );
    assert!(!answer.contains("https://github.com/z-org/plain-repo"));
    assert!(!answer.contains("https://huggingface.co/datasets/a-org/missing-info"));
    for phrase in [
        "no readable meta/info.json",
        "README states no MJCF",
        "Fetched but not assets:",
        "Skipped datasets:",
    ] {
        assert!(!answer.contains(phrase), "old/free-form note in {answer}");
    }
}

#[test]
fn ask_search_is_byte_identical_without_skips_and_with_a_zero_row_sidecar() {
    let temp = TempDir::new("ask-absent");
    let fixture = root().join("fixtures/live-search");
    let baseline = success(ask(&fixture));
    let tables = temp.0.join("tables");
    copy_tables(&tables);
    assert_eq!(success(ask(&tables)), baseline);
    let present = ["id", "source_url", "reason"].map(str::to_owned).to_vec();
    write_raw_skipped_with_columns(&tables.join(SKIPPED_FILE), &[], &present);
    assert_eq!(success(ask(&tables)), baseline);
}

#[test]
fn ask_search_fails_closed_for_invalid_sidecars() {
    let temp = TempDir::new("ask-invalid");
    let cases: Vec<(&str, Vec<TableRow>, &str)> = vec![
        (
            "unknown-reason",
            vec![raw_row(
                "org/unknown",
                "https://github.com/org/unknown",
                "HTTP/1.1 500 upstream body",
            )],
            "reason",
        ),
        (
            "unexpected-column",
            vec![{
                let mut row = raw_row(
                    "org/extra",
                    "https://github.com/org/extra",
                    "unsupported_repo_type",
                );
                row.push(("upstream_body".to_owned(), Some("free form".to_owned())));
                row
            }],
            "columns",
        ),
        (
            "missing-column",
            vec![vec![
                ("id".to_owned(), Some("org/missing".to_owned())),
                (
                    "reason".to_owned(),
                    Some("unsupported_repo_type".to_owned()),
                ),
            ]],
            "columns",
        ),
        (
            "empty-id",
            vec![raw_row(
                "",
                "https://github.com/org/empty",
                "unsupported_repo_type",
            )],
            "id",
        ),
    ];
    for (tag, rows, needle) in cases {
        let tables = temp.0.join(tag);
        copy_tables(&tables);
        write_raw_skipped(&tables.join(SKIPPED_FILE), &rows);
        let stderr = failure(&ask(&tables));
        assert!(stderr.contains(SKIPPED_FILE), "missing file name: {stderr}");
        assert!(stderr.contains(needle), "missing {needle:?}: {stderr}");
    }
}

#[test]
fn bundle_and_collect_search_copy_optional_sidecar_but_do_not_require_or_manifest_it() {
    let temp = TempDir::new("bundle-copy");
    for (index, command) in ["bundle", "collect-search"].into_iter().enumerate() {
        let source = temp.0.join(format!("source-{index}"));
        copy_tables(&source);
        let skip = repository_skip("org/plain", "Just code.").expect("repository skip");
        write_skipped_table(path(&source), &[skip]).expect("write source sidecar");
        let expected = fs::read(source.join(SKIPPED_FILE)).expect("source bytes");
        let bundle = temp.0.join(format!("with-{command}"));
        success(priora(&[
            command,
            path(&source),
            path(&bundle),
            "issue-112",
        ]));
        assert_eq!(
            fs::read(bundle.join(SKIPPED_FILE)).expect("copied sidecar"),
            expected
        );
        let manifest = json(&bundle.join("manifest.json"));
        assert!(manifest["tables"].get(SKIPPED_FILE).is_none());

        let without = temp.0.join(format!("without-{command}"));
        success(priora(&[
            command,
            path(&root().join("fixtures/live-search")),
            path(&without),
            "issue-112-absent",
        ]));
        assert!(!without.join(SKIPPED_FILE).exists());
    }
}

#[test]
fn publish_layout_and_upload_plan_carry_skipped_and_absent_goldens_stay_identical() {
    let temp = TempDir::new("publish-valid");
    let bundle = temp.0.join("bundle");
    copy_bundle(&bundle);
    let skips = vec![
        candidate(
            "org/dataset",
            "https://huggingface.co/datasets/org/dataset",
            SkipReason::MissingMetadataFile,
        ),
        candidate(
            "org/repository",
            "https://github.com/org/repository",
            SkipReason::UnsupportedRepoType,
        ),
    ];
    write_skipped_table(path(&bundle), &skips).expect("bundle sidecar");
    let skipped_bytes = fs::read(bundle.join(SKIPPED_FILE)).expect("bundle sidecar bytes");
    let tree = temp.0.join("tree");
    assert!(success(publish(&bundle, &tree)).contains("(6 files)"));
    let snapshot_dir = tree.join("v1/snapshots/so101-search");
    assert_eq!(
        fs::read(snapshot_dir.join(SKIPPED_FILE)).expect("published sidecar"),
        skipped_bytes,
        "publish must copy skipped.parquet byte-for-byte"
    );
    let snapshot = json(&snapshot_dir.join("manifest.json"));
    let pointer = json(&tree.join("v1/latest/manifest.json"));
    let digest = hex_digest(&skipped_bytes);
    assert_eq!(snapshot["files"][SKIPPED_FILE]["sha256"], digest);
    assert_eq!(snapshot["files"][SKIPPED_FILE]["rows"], 2);
    assert_eq!(pointer["files"][SKIPPED_FILE]["sha256"], digest);
    assert!(pointer["files"][SKIPPED_FILE].get("rows").is_none());

    let plan_output = success(priora(&["publish-upload-plan", path(&tree)]));
    let plan: Value = serde_json::from_str(&plan_output).expect("upload plan JSON");
    let objects = plan["objects"].as_array().expect("plan objects");
    assert_eq!(objects.len(), 7);
    let object = objects
        .iter()
        .find(|object| {
            object["source"]
                .as_str()
                .is_some_and(|source| source.ends_with(SKIPPED_FILE))
        })
        .expect("skipped upload object");
    assert_eq!(object["sha256"], digest);
    assert_eq!(object["bytes"], skipped_bytes.len());
    assert_eq!(object["content_type"], "application/vnd.apache.parquet");
    assert_eq!(
        objects.last().expect("latest")["source"],
        "v1/latest/manifest.json"
    );

    let allowlist = json(&root().join("ontology/publish-allowlist.json"));
    let columns = &allowlist["tables"][SKIPPED_FILE]["columns"];
    assert_eq!(columns["source_url"]["max_len"], 512);
    for name in ["id", "source_url", "reason"] {
        assert!(columns.get(name).is_some(), "allow-list is missing {name}");
    }

    let plain_tree = temp.0.join("plain-tree");
    success(publish(
        &root().join("fixtures/bundles/so101-search"),
        &plain_tree,
    ));
    assert_eq!(
        fs::read_to_string(plain_tree.join("v1/latest/manifest.json")).expect("plain pointer"),
        include_str!("golden/publish_layout/v1/latest/manifest.json")
    );
    assert_eq!(
        fs::read_to_string(plain_tree.join("v1/snapshots/so101-search/manifest.json"))
            .expect("plain snapshot manifest"),
        include_str!("golden/publish_layout/v1/snapshots/so101-search/manifest.json")
    );
    assert_eq!(
        success(priora(&["publish-upload-plan", path(&plain_tree)])),
        include_str!("golden/publish_upload_plan/so101-search.json")
    );
}

#[test]
fn publish_rejects_invalid_reason_extra_column_and_overlong_source_url() {
    let temp = TempDir::new("publish-invalid");
    for (tag, rows, needles) in [
        (
            "unknown",
            vec![raw_row(
                "org/unknown",
                "https://github.com/org/unknown",
                "no readable meta/info.json",
            )],
            vec!["skipped.parquet", "reason", "unknown"],
        ),
        (
            "extra",
            vec![{
                let mut row = raw_row(
                    "org/extra",
                    "https://github.com/org/extra",
                    "unsupported_repo_type",
                );
                row.push(("extra".to_owned(), Some("not allowed".to_owned())));
                row
            }],
            vec!["skipped.parquet", "extra"],
        ),
    ] {
        let bundle = temp.0.join(tag);
        copy_bundle(&bundle);
        write_raw_skipped(&bundle.join(SKIPPED_FILE), &rows);
        let out = temp.0.join(format!("out-{tag}"));
        let stderr = failure(&publish(&bundle, &out));
        for needle in needles {
            assert!(stderr.contains(needle), "missing {needle:?}: {stderr}");
        }
        assert!(!out.exists(), "invalid publish created output");
    }

    let bundle = temp.0.join("long-url");
    copy_bundle(&bundle);
    let id = "org/overlong-source";
    let source_url = format!("https://github.com/{}", "x".repeat(512));
    write_skipped_table(
        path(&bundle),
        &[candidate(id, &source_url, SkipReason::UnsupportedRepoType)],
    )
    .expect("locally valid overlong URL");
    let out = temp.0.join("out-long-url");
    let stderr = failure(&publish(&bundle, &out));
    for needle in [
        "skipped.parquet",
        &format!("row '{id}'"),
        "column 'source_url'",
        "limit is 512",
    ] {
        assert!(stderr.contains(needle), "missing {needle:?}: {stderr}");
    }
    assert!(!out.exists(), "overlong publish created output");
}

#[test]
fn command_help_documents_optional_sidecar_and_answer_section() {
    for command in [
        "live-search",
        "ask-search",
        "publish-layout",
        "publish-upload-plan",
    ] {
        let help = success(priora(&[command, "--help"]));
        assert!(help.contains(SKIPPED_FILE), "{command} help omits sidecar");
        assert!(
            help.contains("Skipped during collection"),
            "{command} help omits answer section"
        );
    }
}
