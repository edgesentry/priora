use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("priora-bundle-{}-{tag}", std::process::id()));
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
            "Bundled so101-pinned: nodes 6, edges 4, conflicts 2 -> {}\n",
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
fn invalid_snapshot_id_fails_cleanly() {
    let temp = TempDir::new("bad-id");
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
