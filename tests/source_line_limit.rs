//! Enforce the 1,500-line ceiling on tracked Rust sources and verify no split unit tests are lost.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");
const MAX_SOURCE_LINES: usize = 1500;

fn tracked_rust_files(repo_root: &Path) -> Vec<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["ls-files", "--", "src", "tests"])
        .output()
        .expect("git ls-files should run");
    assert!(
        output.status.success(),
        "git ls-files failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("git ls-files output should be UTF-8")
        .lines()
        .filter(|rel| rel.ends_with(".rs"))
        .map(|rel| repo_root.join(rel))
        .collect()
}

fn count_lines(path: &Path) -> usize {
    let bytes =
        fs::read(path).unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
    bytes.iter().filter(|&&b| b == b'\n').count()
}

fn check_line_limit(repo_root: &Path, files: &[PathBuf]) -> Result<(), String> {
    let mut violations = Vec::new();
    for path in files {
        let lines = count_lines(path);
        if lines > MAX_SOURCE_LINES {
            let display_path = path
                .strip_prefix(repo_root)
                .unwrap_or(path)
                .display()
                .to_string();
            violations.push(format!(
                "{display_path}: {lines} lines (limit {MAX_SOURCE_LINES})"
            ));
        }
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Rust source files exceed {MAX_SOURCE_LINES} lines:\n{}",
            violations.join("\n")
        ))
    }
}

fn extract_test_names_from_source(source: &str, out: &mut BTreeSet<String>) {
    let mut pending_test = false;
    for raw_line in source.lines() {
        let line = raw_line.trim();
        if line == "#[test]" {
            pending_test = true;
            continue;
        }
        if !pending_test {
            continue;
        }
        if line.is_empty() || line.starts_with("//") || line.starts_with("#[") {
            continue;
        }
        let after_fn = line
            .strip_prefix("fn ")
            .or_else(|| line.strip_prefix("pub fn "))
            .or_else(|| line.strip_prefix("async fn "));
        if let Some(rest) = after_fn {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                out.insert(name);
            }
        }
        pending_test = false;
    }
}

fn check_preserved_test_names(expected: &[String], found: &BTreeSet<String>) -> Result<(), String> {
    let missing: Vec<&str> = expected
        .iter()
        .map(String::as_str)
        .filter(|name| !found.contains(*name))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "missing {} expected unit test(s):\n{}",
            missing.len(),
            missing.join("\n")
        ))
    }
}

#[test]
fn tracked_rust_sources_stay_within_line_limit() {
    let root = Path::new(MANIFEST);
    let files = tracked_rust_files(root);
    assert!(
        !files.is_empty(),
        "expected tracked Rust files under src/ and tests/"
    );
    if let Err(err) = check_line_limit(root, &files) {
        panic!("{err}");
    }
}

#[test]
fn line_limit_checker_accepts_1500_lines_and_rejects_1501_lines() {
    let tmp_dir =
        std::env::temp_dir().join(format!("priora-line-limit-test-{}", std::process::id()));
    fs::create_dir_all(&tmp_dir).expect("create temp dir");

    let ok_file = tmp_dir.join("ok_1500.rs");
    fs::write(&ok_file, "fn x() {}\n".repeat(MAX_SOURCE_LINES)).expect("write 1500-line file");
    assert_eq!(count_lines(&ok_file), MAX_SOURCE_LINES);
    check_line_limit(&tmp_dir, std::slice::from_ref(&ok_file)).expect("1500-line file must pass");

    let too_long_file = tmp_dir.join("too_long_1501.rs");
    fs::write(&too_long_file, "fn x() {}\n".repeat(MAX_SOURCE_LINES + 1))
        .expect("write 1501-line file");
    assert_eq!(count_lines(&too_long_file), MAX_SOURCE_LINES + 1);
    let err = check_line_limit(&tmp_dir, std::slice::from_ref(&too_long_file))
        .expect_err("1501-line file must fail");
    assert!(
        err.contains("too_long_1501.rs") && err.contains("1501"),
        "unexpected error: {err}"
    );

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn all_split_unit_tests_are_preserved() {
    let root = Path::new(MANIFEST);
    let fixture_path = root.join("tests/fixtures/tests_rs_test_names.txt");
    let expected: Vec<String> = fs::read_to_string(&fixture_path)
        .expect("tests_rs_test_names.txt should be readable")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    assert_eq!(expected.len(), 106, "expected 106 test names in fixture");

    let mut found = BTreeSet::new();
    for path in tracked_rust_files(root) {
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        extract_test_names_from_source(&source, &mut found);
    }

    if let Err(err) = check_preserved_test_names(&expected, &found) {
        panic!("{err}");
    }
}

#[test]
fn test_name_checker_rejects_missing_test_name() {
    let expected = vec!["alpha_test".to_owned(), "beta_test".to_owned()];
    let mut found = BTreeSet::new();
    found.insert("alpha_test".to_owned());

    let err =
        check_preserved_test_names(&expected, &found).expect_err("missing test name must fail");
    assert!(err.contains("beta_test"), "unexpected error: {err}");
}
