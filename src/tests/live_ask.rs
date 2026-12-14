use std::fs;

use crate::ask::{compile_intents, INTENTS};
use crate::cli::run;
use crate::json::Json;
use crate::live::TempDirGuard;
use crate::parquet::{conflicts_table, edges_table, nodes_table, write_table};
use crate::rebuild::rebuild_document;

use super::support::*;

// ---- live/ask: intents, Parquet, and the answer (issue #44) ----

// The golden compiled files were written by the v0.1.11 release binary;
// compiling the same committed intents in-process must agree with them.
// Each golden query must also bind its first relationship as a variable
// and return that relationship's asserting_source, so the asserting
// source travels inside the intent itself — never a follow-up query.
#[test]
fn the_in_process_compile_equals_each_golden_compiled_intent() {
    let ontology_path = format!(
        "{}/ontology/lineage.linkml.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let ontology = ontographia_adapters::load_ontology_from_path(&ontology_path)
        .expect("the committed ontology should load");
    let engine = ontographia_core::engine::Engine::new(ontology);
    for name in INTENTS {
        let raw = fs::read_to_string(format!(
            "{}/intents/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|error| panic!("intent '{name}' should be readable: {error}"));
        let raw_intent: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("intent '{name}' should be valid JSON: {error}"));
        let (intent, _) = crate::intent_compile::bind_intent_robot_id(
            &raw_intent,
            crate::robot_profile::DEFAULT_ROBOT_ID,
        );
        let emitted = engine
            .build_from_json(&intent, ontographia_core::emit::Dialect::Cypher25)
            .unwrap_or_else(|error| panic!("intent '{name}' should compile: {error}"));
        let compiled = serde_json::json!({"query": emitted.query, "params": emitted.params});
        let golden_raw = fs::read_to_string(format!(
            "{}/tests/golden/intents/{name}.compiled.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|error| panic!("golden file for '{name}' should be readable: {error}"));
        let golden: serde_json::Value = serde_json::from_str(&golden_raw).unwrap_or_else(|error| {
            panic!("golden file for '{name}' should be valid JSON: {error}")
        });
        assert_eq!(
            compiled, golden,
            "the in-process compile must equal the release-binary golden file"
        );
        let query = golden["query"]
            .as_str()
            .unwrap_or_else(|| panic!("golden file for '{name}' should carry a query string"));
        assert!(
            query.contains("-[link:") && query.contains("]->"),
            "the golden query for '{name}' must bind its first relationship as a variable:\n{query}"
        );
        assert!(
            query.contains("link.asserting_source AS source"),
            "the golden query for '{name}' must return the relationship's asserting_source:\n{query}"
        );
    }
}

#[test]
fn the_fixed_followup_edge_source_query_is_gone() {
    // The asserting source now travels inside each compiled intent's own
    // RETURN, so the fixed follow-up query symbol must not remain
    // anywhere in the source, and `ask` runs one query per intent.
    let symbol = ["EDGE", "SOURCE", "QUERY"].join("_");
    let mut pending = vec![format!("{}/src", env!("CARGO_MANIFEST_DIR"))];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)
            .unwrap_or_else(|error| panic!("'{}' should be listable: {error}", dir))
        {
            let path = entry.expect("a src entry should be readable").path();
            if path.is_dir() {
                pending.push(path.display().to_string());
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = fs::read_to_string(&path).unwrap_or_else(|error| {
                    panic!("'{}' should be readable: {error}", path.display())
                });
                assert!(
                    !source.contains(&symbol),
                    "the fixed follow-up edge-source query must not remain in '{}'",
                    path.display()
                );
            }
        }
    }
    let intents = compile_intents().expect("the committed intents should compile");
    assert_eq!(
        intents.len(),
        INTENTS.len(),
        "one compiled intent per committed intent"
    );
    for intent in &intents {
        assert!(
            intent.query.contains("-[link:") && intent.query.contains("link.asserting_source"),
            "each compiled intent must return its bound relationship's asserting_source:\n{}",
            intent.query
        );
    }
}

#[test]
fn two_writes_of_the_same_table_are_byte_identical() {
    // The Parquet writer adds no clock, so the same table always writes
    // the same bytes — the recording on disk is reproducible from the
    // same fetched data.
    let out = rebuilt_snapshot("parquet-twice");
    let doc = parsed_file(&out);
    let tables = [
        (
            "nodes",
            nodes_table(&doc).expect("the nodes should tabulate"),
        ),
        (
            "edges",
            edges_table(&doc).expect("the edges should tabulate"),
        ),
        (
            "conflicts",
            conflicts_table(&doc).expect("the conflicts should tabulate"),
        ),
    ];
    let dir = format!(
        "{}/priora-parquet-{}-twice",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
    for (name, table) in &tables {
        let first = format!("{dir}/{name}.parquet.first");
        let second = format!("{dir}/{name}.parquet.second");
        write_table(&first, table).expect("the first write should succeed");
        write_table(&second, table).expect("the second write should succeed");
        let first_bytes = fs::read(&first).expect("the first table should be readable");
        let second_bytes = fs::read(&second).expect("the second table should be readable");
        assert!(
            !first_bytes.is_empty(),
            "{name} must not write an empty file"
        );
        assert_eq!(
            first_bytes, second_bytes,
            "{name} must write byte-identical bytes on every run"
        );
    }
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_file(&out);
}

#[test]
fn ask_on_parquet_from_the_committed_pins_answers_the_pinned_links() {
    // The no-network end to end: rebuild the committed pins, tabulate to
    // Parquet, and `ask` on that directory. The answer is the two links
    // the committed pins assert, each with the URL that asserts it, and
    // the committed conflicts — never a `uses` row for the dataset whose
    // robot type stays a conflict.
    let out = rebuilt_snapshot("ask-pins");
    let doc = parsed_file(&out);
    let dir = format!(
        "{}/priora-ask-{}-pins",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
    write_table(
        &format!("{dir}/nodes.parquet"),
        &nodes_table(&doc).expect("the nodes should tabulate"),
    )
    .expect("the nodes table should write");
    write_table(
        &format!("{dir}/edges.parquet"),
        &edges_table(&doc).expect("the edges should tabulate"),
    )
    .expect("the edges table should write");
    write_table(
        &format!("{dir}/conflicts.parquet"),
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");

    let answer = run(&args(&["ask", dir.as_str()]))
        .expect("ask on the committed pins' Parquet should answer");
    // Rows sort by relation, then linked id, then asserting source.
    let expected = format!(
        "Linked to SO-101 (Ontographia intents on Relate):\n  \
         describes {ASSET_ID}  {ASSET_LABEL}\n    \
         asserting_source: {MENAGERIE_README_URL}\n  \
         uses      {ARASH_DATASET}  arash2060/so101-generalist-pretrain-v1 dataset\n    \
         asserting_source: {DATASET2_INFO_URL}\n\
         Models derived from datasets linked to SO-101: none\n{}",
        unresolved_conflicts_block()
    );
    assert_eq!(answer, expected);
    assert!(
        !answer.contains(&format!("  uses      {SVLA_DATASET} ")),
        "a conflict claim must not turn into a uses row: {answer}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_file(&out);
}

#[test]
fn ask_without_one_argument_is_an_error() {
    let error = run(&args(&["ask"])).expect_err("ask with no argument should fail");
    assert!(error.contains("needs exactly one argument"), "{error}");
    assert!(error.contains("Usage:"), "{error}");

    let error = run(&args(&["ask", "a", "b"])).expect_err("ask with two arguments should fail");
    assert!(error.contains("needs exactly one argument"), "{error}");

    let error = run(&args(&["live"])).expect_err("live with no argument should fail");
    assert!(error.contains("needs exactly one argument"), "{error}");
    assert!(error.contains("Usage:"), "{error}");
}

#[test]
fn ask_on_a_missing_directory_is_an_error() {
    let error = run(&args(&["ask", "fixtures/does-not-exist"]))
        .expect_err("ask on a missing directory should fail");
    assert!(error.contains("cannot read parquet"), "{error}");
}

#[test]
fn a_failing_live_step_removes_the_temp_pins_directory() {
    // The guard `live_fetch_and_answer` binds before its first fallible
    // step must remove the temp pins directory even when a later step
    // returns an error through `?`. The failure is the real one the
    // rebuild half of `live` reports — a pins directory with no manifest —
    // so no network is needed to exercise the cleanup.
    let dir = format!(
        "{}/priora-live-fail-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(format!("{dir}/pins")).expect("the temp pins directory should be creatable");
    fn guarded_rebuild(dir: &str) -> Result<Json, String> {
        let _temp_dir = TempDirGuard(dir.to_owned());
        rebuild_document(&format!("{dir}/pins"))
    }
    let error = guarded_rebuild(&dir)
        .err()
        .unwrap_or_else(|| panic!("a rebuild with no manifest must fail"));
    assert!(error.contains("cannot read pins manifest"), "{error}");
    assert!(
        !std::path::Path::new(&dir).exists(),
        "a failing step must not leave the temp pins directory behind"
    );
}
