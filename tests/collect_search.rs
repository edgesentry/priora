use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::Field;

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
    let mut present = Vec::new();
    for row in rows {
        for (name, _) in row {
            if !present.iter().any(|seen| seen == name) {
                present.push(name.clone());
            }
        }
    }
    let table = priora::parquet::table_with_production_columns_named(
        path.file_name()
            .and_then(|name| name.to_str())
            .expect("parquet file name"),
        &present,
        rows,
    )
    .expect("production column order");
    priora::parquet::write_table(path.to_str().expect("utf-8 path"), &table).expect("write table");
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
            "Collected so101-search: nodes 13, edges 6, conflicts 2 -> {}\n",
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
    for command in ["collect-search", "publish-layout", "publish-upload-plan"] {
        assert!(text.contains(command), "template must run {command}");
    }
    assert!(
        text.contains("paths:") && text.contains(".github/workflows/"),
        "template must tell maintainers to push the workflow file themselves"
    );
    assert!(text.contains("cron: '0 6 * * 1'"));
    assert!(text.contains("#43") && text.contains("#46"));
    assert!(!text.contains("cargo run") && !text.contains("dtolnay/rust-toolchain"));
    assert!(text.contains("https://github.com/edgesentry/priora/releases"));
    assert!(text.contains("PRIORA_VERSION") && text.contains(".sha256"));
    assert!(
        text.contains("type: boolean") && text.contains("default: false"),
        "manual upload must be a boolean input that defaults to false"
    );
    assert!(
        text.contains("github.event_name == 'workflow_dispatch' && inputs.upload"),
        "the real upload must be gated to an explicit manual request"
    );
    assert!(text.contains("aws") && text.contains("--endpoint-url"));
    assert!(
        text.contains("plan[\"objects\"]"),
        "upload must consume plan order"
    );
    for name in [
        "OBJECT_STORE_ACCESS_KEY_ID",
        "OBJECT_STORE_SECRET_ACCESS_KEY",
        "OBJECT_STORE_ENDPOINT",
        "OBJECT_STORE_BUCKET",
    ] {
        let reference = format!("${{{{ secrets.{name} }}}}");
        assert!(
            text.contains(&reference),
            "missing secret reference {reference}"
        );
        for line in text.lines().filter(|line| line.contains(name)) {
            assert!(
                line.contains(&reference),
                "secret name {name} must occur only in its secrets context: {line}"
            );
        }
    }
    for forbidden in ["AKIA", "-----BEGIN", "r2.cloudflarestorage.com"] {
        assert!(
            !text.contains(forbidden),
            "template contains a secret-like or account-specific value"
        );
    }
    assert!(
        !text.contains("so101-scheduled"),
        "the collect-search snapshot id must not be a fixed literal"
    );
    assert!(
        text.contains("github.run_id") && text.contains("github.run_attempt"),
        "the snapshot id must be derived from the workflow run id and attempt"
    );
    assert!(
        text.contains("date -u +%Y%m%d"),
        "the snapshot id must include a UTC date from the workflow run"
    );
    assert!(
        text.ends_with('\n'),
        "workflow template must end with a trailing newline"
    );
}

fn template_text() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates/collect-search-schedule.yml");
    fs::read_to_string(&path).expect("workflow template")
}

fn emit_static_bundle_script(template: &str) -> String {
    let marker = "- name: Emit static bundle\n";
    let start = template.find(marker).expect("Emit static bundle step");
    let rest = &template[start + marker.len()..];
    let end = rest.find("\n    - ").unwrap_or(rest.len());
    let step = &rest[..end];
    if let Some((_, block)) = step.split_once("run: |\n") {
        block
            .lines()
            .map(|line| line.strip_prefix("        ").unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n")
    } else if let Some((_, line)) = step.split_once("run: ") {
        line.trim().to_owned()
    } else {
        panic!("Emit static bundle step has no run script");
    }
}

fn snapshot_id_from_template(date: &str, run_id: &str, attempt: &str) -> String {
    let script = emit_static_bundle_script(&template_text());
    let temp = TempDir::new(&format!("id-{run_id}-{attempt}"));
    let bin = temp.0.join("bin");
    fs::create_dir(&bin).expect("stub bin");
    let date_stub = bin.join("date");
    fs::write(
        &date_stub,
        "#!/bin/sh\nif [ \"$1\" = \"-u\" ] && [ \"$2\" = \"+%Y%m%d\" ]; then\n  printf '%s\\n' \"$STUB_DATE\"\n  exit 0\nfi\necho \"unexpected date arguments: $*\" >&2\nexit 1\n",
    )
    .expect("date stub");
    let priora_stub = bin.join("priora");
    let recorded = temp.0.join("snapshot-id");
    fs::write(
        &priora_stub,
        format!(
            "#!/bin/sh\nprintf '%s' \"$4\" > \"{}\"\n",
            recorded.display()
        ),
    )
    .expect("priora stub");
    for path in [&date_stub, &priora_stub] {
        let mut permissions = fs::metadata(path).expect("stub metadata").permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            permissions.set_mode(0o755);
            fs::set_permissions(path, permissions).expect("executable stub");
        }
    }
    let mut path = bin.to_string_lossy().into_owned();
    path.push(':');
    path.push_str(&std::env::var("PATH").unwrap_or_default());
    let status = Command::new("bash")
        .arg("-c")
        .arg(script)
        .env("PATH", path)
        .env("STUB_DATE", date)
        .env("RUN_ID", run_id)
        .env("RUN_ATTEMPT", attempt)
        .status()
        .expect("run collect step");
    assert!(status.success(), "collect step script failed: {status}");
    fs::read_to_string(&recorded).expect("recorded snapshot id")
}

fn bundle_with_id(root: &Path, snapshot_id: &str) -> PathBuf {
    let source = fixture("bundles/so101-search");
    let destination = root.join(snapshot_id);
    fs::create_dir(&destination).expect("bundle directory");
    for entry in fs::read_dir(&source).expect("fixture bundle") {
        let entry = entry.expect("fixture entry");
        fs::copy(entry.path(), destination.join(entry.file_name())).expect("copy fixture file");
    }
    let manifest_path = destination.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("manifest"))
            .expect("manifest JSON");
    manifest["snapshot_id"] = serde_json::Value::String(snapshot_id.to_owned());
    let mut bytes = serde_json::to_vec_pretty(&manifest).expect("serialize manifest");
    bytes.push(b'\n');
    fs::write(&manifest_path, bytes).expect("write manifest");
    destination
}

fn plan_keys(tree: &Path) -> (Vec<String>, String) {
    let output = priora(&["publish-upload-plan", tree.to_str().expect("UTF-8 tree")]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let document: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("upload plan JSON");
    let objects = document["objects"].as_array().expect("plan objects");
    let keys = objects
        .iter()
        .map(|object| object["key"].as_str().expect("key").to_owned())
        .collect::<Vec<_>>();
    let last = keys.last().expect("latest key").clone();
    (keys, last)
}

fn publish_plan_keys(root: &Path, tag: &str, snapshot_id: &str) -> (Vec<String>, String) {
    let work = root.join(tag);
    fs::create_dir(&work).expect("publish work directory");
    let bundle = bundle_with_id(&work, snapshot_id);
    let tree = work.join("tree");
    let output = priora(&[
        "publish-layout",
        bundle.to_str().expect("UTF-8 bundle"),
        tree.to_str().expect("UTF-8 tree"),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    plan_keys(&tree)
}

#[test]
fn scheduled_runs_get_unique_snapshot_keys_and_the_same_run_is_idempotent() {
    let first_id = snapshot_id_from_template("20260101", "11", "1");
    let second_id = snapshot_id_from_template("20260101", "12", "1");
    let retried_id = snapshot_id_from_template("20260101", "11", "2");
    let same_id = snapshot_id_from_template("20260101", "11", "1");
    assert_eq!(same_id, first_id);
    assert_ne!(first_id, second_id);
    assert_ne!(first_id, retried_id);
    assert!(
        first_id.starts_with("so101-20260101-") && !first_id.starts_with('.'),
        "unexpected snapshot id {first_id}"
    );

    let temp = TempDir::new("unique-keys");
    let (first_keys, first_latest) = publish_plan_keys(&temp.0, "first", &first_id);
    let (second_keys, second_latest) = publish_plan_keys(&temp.0, "second", &second_id);
    let (same_keys, same_latest) = publish_plan_keys(&temp.0, "same", &same_id);

    assert_eq!(first_latest, "v1/latest/manifest.json");
    assert_eq!(second_latest, "v1/latest/manifest.json");
    assert_eq!(same_latest, "v1/latest/manifest.json");
    assert_eq!(first_keys.last(), Some(&first_latest));
    assert_eq!(second_keys.last(), Some(&second_latest));

    let first_snapshots = first_keys[..first_keys.len() - 1].to_vec();
    let second_snapshots = second_keys[..second_keys.len() - 1].to_vec();
    assert!(!first_snapshots.is_empty());
    assert!(first_snapshots
        .iter()
        .all(|key| key.starts_with(&format!("v1/snapshots/{first_id}/"))));
    assert!(second_snapshots
        .iter()
        .all(|key| key.starts_with(&format!("v1/snapshots/{second_id}/"))));
    for key in &first_snapshots {
        assert!(
            !second_snapshots.contains(key),
            "different runs must not share immutable object key {key}"
        );
    }
    let same_snapshots = same_keys[..same_keys.len() - 1].to_vec();
    assert_eq!(same_snapshots, first_snapshots);
}
