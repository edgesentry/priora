use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-compare-bundles-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }

    fn copy_fixture(&self, tag: &str) -> PathBuf {
        let source = fixture("bundles/so101-pinned");
        let destination = self.0.join(tag);
        fs::create_dir(&destination).expect("fixture copy directory");
        for entry in fs::read_dir(source).expect("fixture bundle") {
            let entry = entry.expect("fixture entry");
            fs::copy(entry.path(), destination.join(entry.file_name())).expect("fixture file copy");
        }
        destination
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

fn compare(old: &Path, new: &Path) -> Output {
    priora(&[
        "compare",
        &old.display().to_string(),
        &new.display().to_string(),
    ])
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

fn replace_manifest(dir: &Path, old: &str, new: &str) {
    let path = dir.join("manifest.json");
    let text = fs::read_to_string(&path).expect("manifest");
    assert!(text.contains(old), "manifest must contain {old:?}");
    fs::write(path, text.replace(old, new)).expect("updated manifest");
}

#[test]
fn golden_and_reverse_comparison() {
    let pinned = fixture("bundles/so101-pinned");
    let search = fixture("bundles/so101-search");
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/bundles/compare-expected.txt"
    ));
    assert_eq!(success(compare(&pinned, &search)), expected);

    let reversed = success(compare(&search, &pinned));
    for expected in [
        "Added linked assets: none\n",
        "Added models: none\n",
        "New unresolved conflicts: none\n",
        "No longer recorded conflicts: none\n",
    ] {
        assert!(reversed.contains(expected), "{reversed}");
    }
    assert!(
        reversed.contains(
            "Removed linked assets:\n  uses 1006labs/so101-table-clean-mujoco  1006labs/so101-table-clean-mujoco dataset\n"
        ),
        "{reversed}"
    );
}

#[test]
fn self_comparison_has_no_changes_and_keeps_conflicts() {
    let pinned = fixture("bundles/so101-pinned");
    let out = success(compare(&pinned, &pinned));
    for heading in [
        "Added linked assets",
        "Revision-changed linked assets",
        "Removed linked assets",
        "Added models",
        "Revision-changed models",
        "Removed models",
        "New unresolved conflicts",
        "No longer recorded conflicts",
    ] {
        assert!(
            out.contains(&format!("{heading}: none\n")),
            "{heading}: {out}"
        );
    }
    assert!(
        out.contains("Persistent unresolved conflicts:\n  [dataset-robot-type]"),
        "{out}"
    );
    assert!(out.contains("  [menagerie-upstream-commit]"), "{out}");
}

#[test]
fn bundling_is_deterministic_and_refuses_an_existing_manifest() {
    let temp = TempDir::new("determinism");
    let out = temp.0.join("bundle");
    let args = [
        "bundle",
        &fixture("live").display().to_string(),
        &out.display().to_string(),
        "so101-pinned",
    ];
    assert_eq!(
        success(priora(&args)),
        format!(
            "Bundled so101-pinned: nodes 6, edges 4, conflicts 4 -> {}\n",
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
            fs::read(out.join(name)).expect("bundled file"),
            fs::read(fixture("bundles/so101-pinned").join(name)).expect("fixture file"),
            "{name} differs"
        );
    }
    failure(&priora(&args), "manifest.json");
}

#[test]
fn invalid_bundles_and_snapshot_ids_fail_cleanly() {
    let temp = TempDir::new("invalid-inputs");
    let pinned = fixture("bundles/so101-pinned");

    let missing_manifest = temp.copy_fixture("missing-manifest");
    fs::remove_file(missing_manifest.join("manifest.json")).expect("remove manifest");
    failure(&compare(&missing_manifest, &pinned), "manifest.json");

    let missing_table = temp.copy_fixture("missing-table");
    fs::remove_file(missing_table.join("edges.parquet")).expect("remove table");
    failure(&compare(&missing_table, &pinned), "edges.parquet");

    let wrong_version = temp.copy_fixture("wrong-version");
    replace_manifest(
        &wrong_version,
        "\"format_version\": \"1\"",
        "\"format_version\": \"2\"",
    );
    failure(&compare(&wrong_version, &pinned), "format_version");

    let dropped_conflict = temp.copy_fixture("dropped-conflict");
    replace_manifest(
        &dropped_conflict,
        "\"conflicts.parquet\": {\n      \"rows\": 4",
        "\"conflicts.parquet\": {\n      \"rows\": 5",
    );
    let output = compare(&dropped_conflict, &pinned);
    failure(&output, "conflicts.parquet");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("manifest rows 5, parquet rows 4"),
        "both counts must be named: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let bad_output = temp.0.join("bad-id");
    let output = priora(&[
        "bundle",
        &fixture("live").display().to_string(),
        &bad_output.display().to_string(),
        "bad/id",
    ]);
    failure(&output, "invalid snapshot id");
    assert!(!bad_output.exists(), "bad id must not create a bundle");
}
