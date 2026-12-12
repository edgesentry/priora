//! Post-release smoke workflow and script checks (Issue #158).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use saphyr::{LoadableYamlNode, Scalar, Yaml};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-post-release-smoke-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn collect_uses(node: &Yaml<'_>, out: &mut Vec<String>) {
    match node {
        Yaml::Mapping(map) => {
            for (key, val) in map {
                if matches!(key, Yaml::Value(Scalar::String(k)) if k == "uses") {
                    let value = match val {
                        Yaml::Value(Scalar::String(s)) => s.trim().to_owned(),
                        _ => String::new(),
                    };
                    out.push(value);
                }
                collect_uses(val, out);
            }
        }
        Yaml::Sequence(seq) => {
            for item in seq {
                collect_uses(item, out);
            }
        }
        _ => {}
    }
}

fn is_pinned_action_ref(value: &str) -> bool {
    let token = value.split('#').next().unwrap_or("").trim();
    let Some((name, sha)) = token.rsplit_once('@') else {
        return false;
    };
    let mut parts = name.split('/');
    let owner = parts.next().unwrap_or("");
    let repo = parts.next().unwrap_or("");
    !owner.is_empty()
        && !repo.is_empty()
        && !name.contains("://")
        && sha.len() == 40
        && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[test]
fn python_smoke_unit_tests_pass() {
    let root = Path::new(MANIFEST);
    let output = Command::new("python3")
        .current_dir(root)
        .args(["-m", "unittest", "scripts/test_post_release_smoke.py"])
        .output()
        .expect("run python3 unittest");
    assert!(
        output.status.success(),
        "python unit tests failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn smoke_script_passes_on_built_binary_archive_and_fails_on_bad_sha256() {
    let root = Path::new(MANIFEST);
    let tmp = TempDir::new("real-bin");
    let archive = tmp.0.join("priora.tar.gz");
    let sidecar = tmp.0.join("priora.tar.gz.sha256");
    let bin = env!("CARGO_BIN_EXE_priora");

    let pack_script = r#"
import hashlib, sys, tarfile
from pathlib import Path
bin_path, archive_path, sidecar_path = map(Path, sys.argv[1:4])
with tarfile.open(archive_path, "w:gz") as tar:
    tar.add(bin_path, arcname="priora")
digest = hashlib.sha256(archive_path.read_bytes()).hexdigest()
sidecar_path.write_text(f"{digest}  {archive_path.name}\n", encoding="utf-8")
"#;
    let pack = Command::new("python3")
        .args([
            "-c",
            pack_script,
            bin,
            archive.to_str().expect("UTF-8 archive"),
            sidecar.to_str().expect("UTF-8 sidecar"),
        ])
        .output()
        .expect("package priora archive");
    assert!(
        pack.status.success(),
        "packaging failed:\n{}",
        String::from_utf8_lossy(&pack.stderr)
    );

    let tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let smoke_script = root.join("scripts/post-release-smoke.py");
    let ok = Command::new("python3")
        .args([
            smoke_script.to_str().expect("UTF-8 script"),
            "--tag",
            &tag,
            "--archive",
            archive.to_str().expect("UTF-8 archive"),
            "--sha256",
            sidecar.to_str().expect("UTF-8 sidecar"),
            "--fixtures-dir",
            root.to_str().expect("UTF-8 root"),
        ])
        .output()
        .expect("run post-release-smoke.py");
    assert!(
        ok.status.success(),
        "smoke script failed on real binary:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );

    fs::write(&sidecar, format!("{}  priora.tar.gz\n", "0".repeat(64))).expect("corrupt sidecar");
    let bad_sha = Command::new("python3")
        .args([
            smoke_script.to_str().expect("UTF-8 script"),
            "--tag",
            &tag,
            "--archive",
            archive.to_str().expect("UTF-8 archive"),
            "--sha256",
            sidecar.to_str().expect("UTF-8 sidecar"),
            "--fixtures-dir",
            root.to_str().expect("UTF-8 root"),
        ])
        .output()
        .expect("run post-release-smoke.py with wrong sha256");
    assert!(!bad_sha.status.success(), "wrong sha256 must fail");
    let stderr = String::from_utf8_lossy(&bad_sha.stderr);
    assert!(
        stderr.contains("sha256 mismatch"),
        "expected sha256 mismatch error, got:\n{stderr}"
    );
}

#[test]
fn post_release_smoke_workflow_is_pinned_and_minimal() {
    let path = Path::new(MANIFEST).join(".github/workflows/post-release-smoke.yml");
    let text = fs::read_to_string(&path).expect("read post-release-smoke.yml");
    let docs = Yaml::load_from_str(&text).expect("parse post-release-smoke.yml");
    let mut uses = Vec::new();
    for doc in &docs {
        collect_uses(doc, &mut uses);
    }
    assert!(!uses.is_empty(), "workflow must use at least one action");
    for action_ref in &uses {
        assert!(
            is_pinned_action_ref(action_ref),
            "action ref must be pinned to a 40-hex commit SHA: {action_ref}"
        );
    }
    assert!(text.contains("contents: read"));
    assert!(!text.contains("contents: write"));
    assert!(text.contains("ubuntu-latest"));
    assert!(text.contains("macos-15"));
    assert!(!text.contains("macos-14"));
    assert!(text.contains("workflow_dispatch"));
    assert!(text.contains("types: [published]"));
    assert!(!text.contains("secrets.RELEASE_"));
    assert!(!text.contains("secrets.HOMEBREW_"));
    assert!(!text.contains("secrets.PRIORA_"));
}
