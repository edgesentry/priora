//! Issues #97 and #98: the release script renders a binary Homebrew formula
//! and inserts the tap README row deterministically.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

const VERSION: &str = "1.2.3";
const MACOS_URL: &str =
    "https://github.com/edgesentry/priora/releases/download/v1.2.3/priora-1.2.3-macos-arm64.tar.gz";
const LINUX_URL: &str =
    "https://github.com/edgesentry/priora/releases/download/v1.2.3/priora-1.2.3-linux-x86_64.tar.gz";
const MACOS_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LINUX_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct TempTree(PathBuf);

impl TempTree {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-render-tap-{}-{tag}-{}",
            std::process::id(),
            tag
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

fn script() -> PathBuf {
    Path::new(MANIFEST).join("scripts/render-tap-formula.py")
}

fn fixture(name: &str) -> PathBuf {
    Path::new(MANIFEST).join("tests/fixtures").join(name)
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(output: Output) -> String {
    assert_ne!(
        output.status.code(),
        Some(0),
        "expected failure, stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn render(formula: &Path, readme: &Path) -> Output {
    render_with(formula, readme, VERSION, MACOS_URL, MACOS_SHA, LINUX_URL, LINUX_SHA)
}

fn render_with(
    formula: &Path,
    readme: &Path,
    version: &str,
    macos_url: &str,
    macos_sha: &str,
    linux_url: &str,
    linux_sha: &str,
) -> Output {
    Command::new("python3")
        .arg(script())
        .args([
            "--formula",
            formula.to_str().expect("formula path"),
            "--readme",
            readme.to_str().expect("readme path"),
            "--version",
            version,
            "--macos-url",
            macos_url,
            "--macos-sha256",
            macos_sha,
            "--linux-url",
            linux_url,
            "--linux-sha256",
            linux_sha,
        ])
        .output()
        .expect("run render-tap-formula.py")
}

#[test]
fn renders_binary_formula_and_inserts_readme_row() {
    let tree = TempTree::new("render");
    let formula = tree.path().join("Formula/priora.rb");
    let readme = tree.path().join("README.md");
    fs::copy(fixture("tap-readme.md"), &readme).expect("copy README fixture");
    fs::create_dir_all(formula.parent().unwrap()).expect("formula dir");
    fs::copy(fixture("priora-source-formula.rb"), &formula).expect("copy source formula");

    let stdout = success(render(&formula, &readme));
    assert!(stdout.contains("wrote"), "stdout: {stdout}");
    assert!(stdout.contains("readme inserted"), "stdout: {stdout}");

    let got = fs::read_to_string(&formula).expect("read formula");
    let expected = fs::read_to_string(fixture("priora-formula.golden.rb")).expect("golden");
    assert_eq!(got, expected);

    assert!(
        !got.contains("depends_on \"rust\""),
        "binary formula must not depend on rust"
    );
    assert!(
        !got.contains("archive/refs/tags"),
        "binary formula must not use the source tarball"
    );
    assert!(got.contains("on_macos"), "missing on_macos");
    assert!(got.contains("on_arm"), "missing on_arm");
    assert!(got.contains("on_linux"), "missing on_linux");
    assert!(got.contains("on_intel"), "missing on_intel");
    assert!(got.contains(MACOS_URL) && got.contains(MACOS_SHA));
    assert!(got.contains(LINUX_URL) && got.contains(LINUX_SHA));
    assert_eq!(got.matches("url \"").count(), 2);
    assert_eq!(got.matches("sha256 \"").count(), 2);
    assert!(
        got.contains("assert_match \"schema\"") && got.contains("assert_match \"query\""),
        "brew test must check schema and query"
    );

    let new_readme = fs::read_to_string(&readme).expect("read README");
    let old_readme = fs::read_to_string(fixture("tap-readme.md")).expect("fixture README");
    assert!(new_readme.contains("[`priora`](Formula/priora.rb)"));
    assert_eq!(new_readme.matches("[`priora`]").count(), 1);
    let lines: Vec<_> = new_readme.lines().collect();
    let onto = lines
        .iter()
        .position(|line| line.starts_with("| [`ontographia`]"))
        .expect("ontographia row");
    assert!(
        lines[onto + 1].starts_with("| [`priora`]"),
        "priora row must follow ontographia, got {:?}",
        &lines[onto..onto.saturating_add(3).min(lines.len())]
    );
    let mut restored = lines.to_vec();
    restored.remove(onto + 1);
    let restored = if new_readme.ends_with('\n') {
        format!("{}\n", restored.join("\n"))
    } else {
        restored.join("\n")
    };
    assert_eq!(restored, old_readme, "README changed besides the inserted row");

    // Idempotent rerun.
    let before_formula = fs::read(&formula).expect("formula bytes");
    let before_readme = fs::read(&readme).expect("readme bytes");
    let stdout = success(render(&formula, &readme));
    assert!(stdout.contains("readme unchanged"), "stdout: {stdout}");
    assert_eq!(fs::read(&formula).expect("formula bytes"), before_formula);
    assert_eq!(fs::read(&readme).expect("readme bytes"), before_readme);
}

#[test]
fn rejects_invalid_inputs_without_writing() {
    let tree = TempTree::new("reject");
    let formula = tree.path().join("priora.rb");
    let readme = tree.path().join("README.md");
    fs::copy(fixture("tap-readme.md"), &readme).expect("copy README");

    let stderr = failure(render_with(
        &formula,
        &readme,
        "v1.2.3",
        MACOS_URL,
        MACOS_SHA,
        LINUX_URL,
        LINUX_SHA,
    ));
    assert!(stderr.contains("must not start with v"), "stderr: {stderr}");
    assert!(!formula.exists(), "formula should not be written on error");

    let stderr = failure(render_with(
        &formula,
        &readme,
        VERSION,
        MACOS_URL,
        "not-a-sha",
        LINUX_URL,
        LINUX_SHA,
    ));
    assert!(stderr.contains("64-character hex"), "stderr: {stderr}");
    assert!(!formula.exists());

    let stderr = failure(render_with(
        &formula,
        &readme,
        VERSION,
        MACOS_URL,
        MACOS_SHA,
        LINUX_URL,
        MACOS_SHA,
    ));
    assert!(stderr.contains("must differ"), "stderr: {stderr}");
    assert!(!formula.exists());

    let blank = tree.path().join("no-onto.md");
    fs::write(&blank, "# Tap\n\n| Formula | Description |\n|---------|-------------|\n| [`eds`](Formula/eds.rb) | x |\n")
        .expect("write README without ontographia");
    let stderr = failure(render(&formula, &blank));
    assert!(
        stderr.contains("expected exactly one ontographia table row"),
        "stderr: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&blank).expect("readme"),
        "# Tap\n\n| Formula | Description |\n|---------|-------------|\n| [`eds`](Formula/eds.rb) | x |\n"
    );
}
