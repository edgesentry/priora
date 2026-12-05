//! `ask-search <PARQUET_DIR>` and local `query <DIR> <INTENT>` stay byte-identical on every
//! committed table set. Goldens come only from running the real commands, never from hand edits.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        .map(|entry| entry.expect("directory entry").path())
        .collect::<Vec<_>>();
    entries.sort();
    entries
}

fn run(args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .expect("run priora");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    (output.status.code(), stdout)
}

fn local_answers(dir: &Path, intents: &[PathBuf]) -> String {
    let dir = dir.to_str().expect("UTF-8 directory");
    let (code, answer) = run(&["ask-search", dir]);
    assert_eq!(code, Some(0), "ask-search {dir} failed");
    let mut text = format!("== ask-search\n{answer}");
    for intent in intents {
        let name = intent
            .file_name()
            .and_then(|name| name.to_str())
            .expect("intent name");
        let (code, rows) = run(&["query", dir, intent.to_str().expect("UTF-8 intent")]);
        let code = code.map_or("signal".to_owned(), |code| code.to_string());
        text.push_str(&format!("== query {name} exit {code}\n{rows}"));
    }
    text
}

#[test]
fn local_ask_search_and_query_match_goldens_on_every_committed_table_set() {
    let root = Path::new(MANIFEST);
    let intents = sorted_entries(&root.join("intents"));
    let mut dirs = vec![root.join("fixtures/live-search")];
    dirs.extend(
        sorted_entries(&root.join("fixtures/bundles"))
            .into_iter()
            .filter(|p| p.is_dir()),
    );
    for dir in dirs {
        let name = dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("name");
        let golden = root.join(format!("tests/golden/local_answers/{name}.txt"));
        let expected = fs::read_to_string(&golden)
            .unwrap_or_else(|error| panic!("{}: {error}", golden.display()));
        assert!(
            local_answers(&dir, &intents) == expected,
            "{} changed; regenerate it only from the real ask-search and query commands",
            golden.display()
        );
    }
}
