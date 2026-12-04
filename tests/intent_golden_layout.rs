//! Layout guard: runtime intents stay in `intents/`; compiled goldens live under
//! `tests/golden/intents/` only.

use std::fs;
use std::path::{Path, PathBuf};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn is_compiled_golden_name(name: &str) -> bool {
    name.ends_with(".compiled.json")
}

fn runtime_intent_files(intents_dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(intents_dir)
        .unwrap_or_else(|error| panic!("intents directory should exist: {error}"))
        .filter_map(|entry| {
            let entry = entry.expect("intent directory entry");
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                return None;
            }
            let name = path
                .file_name()
                .expect("intent file name")
                .to_string_lossy();
            if is_compiled_golden_name(&name) {
                return None;
            }
            Some(path)
        })
        .collect();
    paths.sort();
    paths
}

#[test]
fn runtime_intents_live_only_under_intents_with_goldens_beside_tests() {
    let intents_dir = manifest_dir().join("intents");
    let golden_dir = manifest_dir().join("tests/golden/intents");

    for entry in fs::read_dir(&intents_dir).expect("intents directory") {
        let path = entry.expect("intent directory entry").path();
        let name = path
            .file_name()
            .expect("intent path file name")
            .to_string_lossy();
        assert!(
            !is_compiled_golden_name(&name),
            "intents/ must not contain compiled goldens: {}",
            path.display()
        );
    }

    let runtime = runtime_intent_files(&intents_dir);
    assert!(
        !runtime.is_empty(),
        "intents/ should list at least one runtime intent JSON file"
    );
    for intent in runtime {
        let stem = intent
            .file_stem()
            .expect("runtime intent file stem")
            .to_string_lossy();
        let golden = golden_dir.join(format!("{stem}.compiled.json"));
        assert!(
            golden.is_file(),
            "missing golden for runtime intent {} (expected {})",
            intent.display(),
            golden.display()
        );
    }
}

#[test]
fn compiled_intent_golden_files_end_with_a_trailing_newline() {
    let golden_dir = manifest_dir().join("tests/golden/intents");
    for entry in fs::read_dir(&golden_dir).expect("golden intents directory") {
        let path = entry.expect("golden directory entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
        assert!(
            text.ends_with('\n'),
            "compiled golden must end with a trailing newline: {}",
            path.display()
        );
    }
}
