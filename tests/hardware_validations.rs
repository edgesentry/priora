use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use priora::hardware_validations::opened_hardware_unlinked_missing_required_fields;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-hardware-validations-{}-{tag}",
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
        "stderr: {}",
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

#[test]
fn ask_hardware_validations_matches_the_golden_byte_for_byte() {
    let bundle = fixture("bundles/so101-hardware-validations");
    let out = success(priora(&[
        "ask-hardware-validations",
        &bundle.display().to_string(),
    ]));
    assert_eq!(
        out,
        fs::read_to_string(fixture("so101-hardware-validations-expected.txt"))
            .expect("golden answer")
    );
}

#[test]
fn collector_reproduces_the_hardware_validation_bundle_byte_for_byte() {
    let temp = TempDir::new("collector");
    let collected = temp.0.join("collected");
    let bundled = temp.0.join("bundled");
    let records = fixture("evaluation-candidate-records.json");
    let out = success(priora(&[
        "collect-hardware-validations",
        &records.display().to_string(),
        &collected.display().to_string(),
    ]));
    assert_eq!(
        out,
        format!(
            "Collected opened hardware validation sources: nodes 10, edges 1, conflicts 0 -> {}\n",
            collected.display()
        )
    );
    success(priora(&[
        "bundle",
        &collected.display().to_string(),
        &bundled.display().to_string(),
        "so101-hardware-validations",
    ]));
    let fixture_bundle = fixture("bundles/so101-hardware-validations");
    for name in [
        "manifest.json",
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
    ] {
        assert_eq!(
            fs::read(bundled.join(name)).expect("bundled file"),
            fs::read(fixture_bundle.join(name)).expect("fixture file"),
            "{name}"
        );
    }
}

#[test]
fn eight_checked_sources_stay_unlinked_for_hardware() {
    let fields = opened_hardware_unlinked_missing_required_fields(
        &fixture("evaluation-candidate-records.json")
            .display()
            .to_string(),
    )
    .expect("missing fields map");
    assert_eq!(fields.len(), 8);
    assert!(fields
        .values()
        .all(|field| *field == "real_hardware_validation_result"));
}

#[test]
fn collect_hardware_validations_rejects_bad_argument_count() {
    failure(
        &priora(&["collect-hardware-validations"]),
        "needs exactly two",
    );
    failure(
        &priora(&["collect-hardware-validations", "a", "b", "c"]),
        "needs exactly two",
    );
}

#[test]
fn ask_hardware_validations_rejects_bad_argument_count() {
    failure(&priora(&["ask-hardware-validations"]), "needs exactly one");
    failure(
        &priora(&["ask-hardware-validations", "a", "b"]),
        "needs exactly one",
    );
}
