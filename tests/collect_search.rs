use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

#[test]
fn recorded_collect_search_reproduces_committed_bundle() {
    let temp = TempDir::new("recorded");
    let parquet = fixture("live-search");
    let out = temp.0.join("bundle");
    assert_eq!(
        success(collect(&parquet, &out, "so101-search")),
        format!(
            "Collected so101-search: nodes 13, edges 5, conflicts 4 -> {}\n",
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
}
