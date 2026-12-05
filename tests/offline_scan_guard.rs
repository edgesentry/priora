//! The offline source scan reads each module up to its first test marker. Production code placed
//! after that marker would never be scanned, so no module may define top-level items after it.

use std::fs;
use std::path::{Path, PathBuf};

const MARKER: &str = "#[cfg(test)]";

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read source directory") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

/// Top-level items that follow the first test marker, other than the test module itself.
fn items_after_test_marker(source: &str) -> Vec<String> {
    let Some(start) = source.find(MARKER) else {
        return Vec::new();
    };
    // Only a marker that opens the test module is covered here; a marker on a single helper item
    // earlier in a file is a separate matter.
    if !source[start + MARKER.len()..]
        .trim_start()
        .starts_with("mod ")
    {
        return Vec::new();
    }
    source[start..]
        .lines()
        .filter(|line| {
            let first = line.chars().next();
            first.is_some_and(|c| !c.is_whitespace())
                && !line.starts_with(MARKER)
                && !line.starts_with("mod ")
                && !line.starts_with('}')
                && !line.starts_with("//")
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn no_module_defines_production_items_after_its_first_test_marker() {
    let mut files = Vec::new();
    rust_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    files.sort();
    let mut violations = Vec::new();
    for file in &files {
        let source = fs::read_to_string(file).expect("read source");
        for line in items_after_test_marker(&source) {
            violations.push(format!("{}: {line}", file.display()));
        }
    }
    assert!(
        violations.is_empty(),
        "items after the first test marker escape the offline scan:\n{}",
        violations.join("\n")
    );
}

#[test]
fn the_guard_flags_an_item_placed_after_the_test_module() {
    let source = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\npub mod late {\n}\n";
    assert_eq!(items_after_test_marker(source), ["pub mod late {"]);
    assert!(items_after_test_marker("fn a() {}\n#[cfg(test)]\nmod tests {\n}\n").is_empty());
}

#[test]
fn search_index_production_code_precedes_the_first_test_marker() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/publish_layout.rs"))
            .expect("read publish_layout.rs");
    let marker = source.find(MARKER).expect("test marker");
    for needle in [
        "pub mod search_index",
        "fn build_index",
        "fn render_index_answer",
    ] {
        let at = source
            .find(needle)
            .unwrap_or_else(|| panic!("{needle} is missing"));
        assert!(at < marker, "{needle} is after the first test marker");
    }
}
