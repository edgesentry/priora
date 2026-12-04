//! Issue #88: an installed `priora` binary must run `schema` and `query` outside the source tree.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

fn golden(path: &str) -> String {
    fs::read_to_string(Path::new(MANIFEST).join(path))
        .unwrap_or_else(|error| panic!("read golden '{path}': {error}"))
}

fn priora_in(cwd: &Path, bin: &Path, args: &[&str]) -> Output {
    Command::new(bin)
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run copied priora binary")
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "successful run must not write stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

struct TempTree(PathBuf);

impl TempTree {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-installed-binary-{}-{tag}-{}",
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

#[test]
fn copied_binary_runs_schema_and_query_outside_the_repository() {
    let tree = TempTree::new("outside-repo");
    let bin_src = Path::new(env!("CARGO_BIN_EXE_priora"));
    let bin = tree.path().join("priora");
    fs::copy(bin_src, &bin).expect("copy priora binary");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod binary");
    }

    let bundle_src = Path::new(MANIFEST).join("fixtures/bundles/so101-search");
    let bundle = tree.path().join("bundle");
    copy_dir_recursive(&bundle_src, &bundle);

    let intent_src = Path::new(MANIFEST).join("intents/datasets_using_robot.json");
    let intent = tree.path().join("datasets_using_robot.json");
    fs::copy(&intent_src, &intent).expect("copy intent");

    let schema_out = success(priora_in(tree.path(), &bin, &["schema"]));
    let expected_schema = golden("tests/golden/schema/committed.json");
    assert_eq!(schema_out, expected_schema);

    let query_out = success(priora_in(
        tree.path(),
        &bin,
        &[
            "query",
            &bundle.display().to_string(),
            &intent.display().to_string(),
        ],
    ));
    assert!(
        query_out.trim_start().starts_with('['),
        "query must print a JSON array:\n{query_out}"
    );
    assert!(
        query_out.contains("\"source\""),
        "query rows must carry relationship source under as_name:\n{query_out}"
    );
}
