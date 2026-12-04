//! Issue #94: refusing writes under `fixtures/` must not depend on the build machine path.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

struct TempTree(PathBuf);

impl TempTree {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-fixtures-guard-{}-{tag}-{}",
            MANIFEST.replace('/', "-"),
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temp tree");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_dir_recursive(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create destination directory");
    for entry in fs::read_dir(from).expect("read source directory") {
        let entry = entry.expect("directory entry");
        let dest = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir_recursive(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), &dest).expect("copy file");
        }
    }
}

fn copy_minimal_build_tree(dest: &Path) {
    for rel in ["Cargo.toml", "Cargo.lock", "schema.json"] {
        fs::copy(Path::new(MANIFEST).join(rel), dest.join(rel)).expect("copy file");
    }
    for dir in ["src", "ontology", "intents", "searches", "third_party"] {
        copy_dir_recursive(&Path::new(MANIFEST).join(dir), &dest.join(dir));
    }
}

fn build_priora_in(checkout: &Path) -> PathBuf {
    let status = Command::new("cargo")
        .current_dir(checkout)
        .env("CARGO_TARGET_DIR", checkout.join("target"))
        .args(["build", "-q", "--bin", "priora"])
        .status()
        .expect("cargo build");
    assert!(
        status.success(),
        "cargo build in alternate checkout must succeed"
    );
    checkout.join("target/debug/priora")
}

#[test]
fn binary_built_in_another_checkout_refuses_fixtures_under_this_repository() {
    let tree = TempTree::new("alternate-build");
    let build_root = tree.path().join("build-checkout");
    fs::create_dir_all(&build_root).expect("build checkout");
    copy_minimal_build_tree(&build_root);

    let bin = build_priora_in(&build_root);
    let stale_fixtures = build_root.join("fixtures");
    let cwd_fixtures = Path::new(MANIFEST).join("fixtures");
    assert_ne!(
        stale_fixtures, cwd_fixtures,
        "test needs distinct build-time and run-time checkout paths"
    );

    let probe = "fixtures/issue-94-cross-build-guard-probe";
    let probe_abs = Path::new(MANIFEST).join(probe);
    assert!(
        !probe_abs.exists(),
        "probe directory must not exist before the refused run"
    );

    let output = Command::new(&bin)
        .current_dir(MANIFEST)
        .args(["live-search", probe])
        .output()
        .expect("run alternate-build priora");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "must refuse before fetch; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("inside the committed 'fixtures/' directory"),
        "stderr:\n{stderr}"
    );
    assert!(
        !probe_abs.exists(),
        "refused run must leave no directory under fixtures/"
    );
}

#[test]
fn refuses_absolute_fixtures_path_when_cwd_is_outside_any_checkout() {
    let outside = TempTree::new("outside-cwd");
    let probe = Path::new(MANIFEST).join(format!(
        "fixtures/issue-94-absolute-outside-cwd-probe-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&probe);
    assert!(
        !probe.exists(),
        "probe directory must not exist before the refused run"
    );
    assert!(
        !priora_repository_root_from_temp(outside.path()),
        "temp cwd must not look like a priora checkout"
    );

    let bin = Path::new(env!("CARGO_BIN_EXE_priora"));
    let output = Command::new(bin)
        .current_dir(outside.path())
        .args([
            "live-search",
            probe.to_str().expect("absolute fixtures probe"),
        ])
        .output()
        .expect("run priora from outside checkout");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "must refuse before fetch; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("inside the committed 'fixtures/' directory"),
        "stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("cannot fetch"),
        "refusal must run before any network fetch:\n{stderr}"
    );
    assert!(
        !probe.exists(),
        "refused run must leave no directory under fixtures/"
    );
    let _ = fs::remove_dir_all(&probe);
}

fn priora_repository_root_from_temp(dir: &Path) -> bool {
    dir.join("fixtures").is_dir()
        && dir.join("intents").is_dir()
        && dir.join("Cargo.toml").is_file()
}
