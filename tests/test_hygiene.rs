//! Integration-test hygiene guards (not issue-specific).

use std::fs;
use std::path::Path;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

#[test]
fn integration_tests_never_call_set_current_dir() {
    let tests_dir = Path::new(MANIFEST).join("tests");
    for entry in fs::read_dir(&tests_dir).expect("tests directory") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        if path.file_name().and_then(|name| name.to_str()) == Some("test_hygiene.rs") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("test source");
        assert!(
            !text.contains(".set_current_dir("),
            "{} must not change the process current directory in tests",
            path.display()
        );
    }
}
