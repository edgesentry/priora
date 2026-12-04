use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("priora-missing-input-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory should be creatable");
        Self { path }
    }

    fn copy_fixture(&self, name: &str) -> PathBuf {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join(name);
        let destination = self.path.join(name);
        copy_dir(&source, &destination);
        destination
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn copy_dir(source: &Path, destination: &Path) {
    fs::create_dir(destination).expect("fixture copy directory should be creatable");
    for entry in fs::read_dir(source).expect("fixture directory should be readable") {
        let entry = entry.expect("fixture directory entry should be readable");
        let target = destination.join(entry.file_name());
        if entry
            .file_type()
            .expect("fixture entry type should be readable")
            .is_dir()
        {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("fixture file should be copyable");
        }
    }
}

fn assert_failure(output: &Output, missing_file: &str) {
    assert_eq!(
        output.status.code(),
        Some(2),
        "expected exit code 2, got {:?}; stdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "a failed command must not print an answer:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(missing_file),
        "stderr must name the missing file {missing_file:?}:\n{stderr}"
    );
}

fn assert_ask_rejects_missing_table(tag: &str, table: &str) {
    let temp = TempDir::new(tag);
    let live = temp.copy_fixture("live");
    fs::remove_file(live.join(table)).expect("copied Parquet table should be removable");

    let output = Command::new(env!("CARGO_BIN_EXE_priora"))
        .arg("ask")
        .arg(&live)
        .output()
        .expect("failed to run priora ask");

    assert_failure(&output, table);
}

#[test]
fn ask_fails_when_nodes_parquet_is_missing() {
    assert_ask_rejects_missing_table("ask-missing-nodes", "nodes.parquet");
}

#[test]
fn ask_fails_when_edges_parquet_is_missing() {
    assert_ask_rejects_missing_table("ask-missing-edges", "edges.parquet");
}

#[test]
fn ask_fails_when_conflicts_parquet_is_missing() {
    assert_ask_rejects_missing_table("ask-missing-conflicts", "conflicts.parquet");
}

#[test]
fn rebuild_fails_without_creating_output_when_a_listed_pin_is_missing() {
    let temp = TempDir::new("rebuild-missing-pin");
    let pins = temp.copy_fixture("pins");
    let missing_pin = "so101-generalist-pretrain-v1/info.json";
    fs::remove_file(pins.join(missing_pin)).expect("copied pin should be removable");
    let output_path = temp.path.join("OUT.json");

    let output = Command::new(env!("CARGO_BIN_EXE_priora"))
        .arg("rebuild")
        .arg(&pins)
        .arg(&output_path)
        .output()
        .expect("failed to run priora rebuild");

    assert_failure(&output, missing_pin);
    assert!(
        !output_path.exists(),
        "a failed rebuild must not create OUT.json"
    );
}
