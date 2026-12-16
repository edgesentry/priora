use crate::cli::run;
use crate::json::Json;

use super::support::*;

// ---- `describes`: a SimulationAsset can be linked (issue #18) ----

// The committed fixture grown in memory into a `describes` snapshot: the
// committed nodes — the committed Robot SO-101 stays the describes
// endpoint — plus a synthetic SimulationAsset s1, and the committed
// edges plus the caller-supplied `edge`. Appending through a JSON parse
// rather than a string replace keeps the helper working now that the
// committed edges array is not empty. Like every mutated_fixture build
// this notices fixture drift and writes no new data file.

#[test]
fn simulation_asset_describing_a_robot_conforms() {
    // The relationship issue #18 adds: a SimulationAsset linked to a
    // Robot by `describes` is schema-conformant end to end.
    let snapshot = describes_snapshot(
        "{\"from\": \"s1\", \"to\": \"SO-101\", \"relation\": \"describes\", \
         \"asserting_source\": \"https://example.com/claims/s1-describes-so101\", \
         \"retrieved_at\": \"2026-12-01T10:38:30Z\"}",
    );
    let output = check_snapshot_texts(&snapshot)
        .expect("a SimulationAsset linked to a Robot with `describes` should conform");
    assert!(output.contains("OK"), "{output}");
    // The grown snapshot is the committed fixture plus one synthetic node
    // and one supplied edge, so the check counts follow from it.
    let doc = committed_doc();
    let nodes = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes array")
        .len();
    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array")
        .len();
    let expected_counts = format!("nodes: {}, edges: {}", nodes + 1, edges + 1);
    assert!(output.contains(&expected_counts), "{output}");
}

#[test]
fn describes_in_the_reverse_direction_fails_the_check() {
    // `describes` runs SimulationAsset -> Robot only, so the reversed
    // edge fails with the endpoint-kind message on both endpoints.
    let snapshot = describes_snapshot(
        "{\"from\": \"SO-101\", \"to\": \"s1\", \"relation\": \"describes\", \
         \"asserting_source\": \"https://example.com/claims/so101-described-by-s1\", \
         \"retrieved_at\": \"2026-12-01T10:38:30Z\"}",
    );
    let error = check_snapshot_texts(&snapshot)
        .expect_err("a Robot -> SimulationAsset `describes` edge must fail the check");
    assert!(
        error.contains("'from' endpoint 'SO-101' has kind 'Robot', expected 'SimulationAsset'"),
        "{error}"
    );
    assert!(
        error.contains("'to' endpoint 's1' has kind 'SimulationAsset', expected 'Robot'"),
        "{error}"
    );
}

#[test]
fn describes_from_a_dataset_fails_the_check() {
    // The from-class of `describes` is SimulationAsset, so the committed
    // Dataset node cannot use it even with a Robot on the to side.
    let snapshot = describes_snapshot(&format!(
        "{{\"from\": \"{SVLA_DATASET}\", \"to\": \"SO-101\", \"relation\": \"describes\", \
             \"asserting_source\": \"https://example.com/claims/svla-describes-so101\", \
             \"retrieved_at\": \"2026-12-01T10:38:30Z\"}}"
    ));
    let error = check_snapshot_texts(&snapshot)
        .expect_err("a Dataset -> Robot `describes` edge must fail the check");
    assert!(
        error.contains(&format!(
            "'from' endpoint '{SVLA_DATASET}' has kind 'Dataset', expected 'SimulationAsset'"
        )),
        "{error}"
    );
}

#[test]
fn a_relation_name_near_describes_is_still_unknown() {
    // Adding `describes` opens exactly one name: a near miss still fails
    // as an unknown relation, so the check did not grow looser.
    let snapshot = describes_snapshot(
        "{\"from\": \"s1\", \"to\": \"SO-101\", \"relation\": \"described_by\", \
         \"asserting_source\": \"https://example.com/claims/s1-describes-so101\", \
         \"retrieved_at\": \"2026-12-01T10:38:30Z\"}",
    );
    let error = check_snapshot_texts(&snapshot)
        .expect_err("a relation name other than `describes` must fail the check");
    assert!(error.contains("unknown relation 'described_by'"), "{error}");
}

#[test]
fn schema_check_rejects_edge_missing_retrieved_at() {
    let snapshot = describes_snapshot(
        "{\"from\": \"s1\", \"to\": \"SO-101\", \"relation\": \"describes\", \
         \"asserting_source\": \"https://example.com/claims/s1-describes-so101\"}",
    );
    let error = check_snapshot_texts(&snapshot)
        .expect_err("an edge without retrieved_at must fail the schema check");
    assert!(error.contains("missing 'retrieved_at'"), "{error}");
}

#[test]
fn schema_check_rejects_edge_non_z_retrieved_at() {
    let snapshot = describes_snapshot(
        "{\"from\": \"s1\", \"to\": \"SO-101\", \"relation\": \"describes\", \
         \"asserting_source\": \"https://example.com/claims/s1-describes-so101\", \
         \"retrieved_at\": \"2026-12-01T10:38:30+00:00\"}",
    );
    let error = check_snapshot_texts(&snapshot)
        .expect_err("an edge with an offset retrieved_at must fail the schema check");
    assert!(
        error.contains("'retrieved_at' must be a UTC datetime"),
        "{error}"
    );
}

#[test]
fn datatype_mismatch_fails_the_check() {
    let snapshot = mutated_fixture(&[(
        "\"retrieved_at\": \"2026-12-01T10:38:30Z\"",
        "\"retrieved_at\": \"2026-12-01\"",
    )]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("a malformed datetime must fail the check");
    assert!(
        error.contains("property 'retrieved_at' must be a UTC datetime"),
        "{error}"
    );

    let snapshot = mutated_fixture(&[(
        "\"source_url\": \"https://huggingface.co/datasets/lerobot/svla_so101_pickplace\",",
        "\"source_url\": \"ftp://huggingface.co/datasets/lerobot/svla_so101_pickplace\",",
    )]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("a non-http source_url must fail the check");
    assert!(
        error.contains("property 'source_url' must be an iri"),
        "{error}"
    );
}

#[test]
fn dangling_edge_endpoint_fails_the_check() {
    let snapshot = mutated_fixture(&[("\"to\": \"SO-101\"", "\"to\": \"9\"")]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("a dangling endpoint must fail the check");
    assert!(error.contains("'to' endpoint '9' not found"), "{error}");
}

#[test]
fn unknown_top_level_key_fails_the_check() {
    let snapshot = mutated_fixture(&[("\"conflicts\": [", "\"extra\": true,\n  \"conflicts\": [")]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("an unknown top-level key must fail the check");
    assert!(error.contains("unknown top-level key 'extra'"), "{error}");
}

#[test]
fn missing_schema_file_is_an_error() {
    let fixture = fixture_path();
    let error = run(&args(&[
        "check",
        fixture.as_str(),
        "schema/does-not-exist.json",
    ]))
    .expect_err("a missing schema file must fail");
    assert!(error.contains("cannot read schema"), "{error}");
}

#[test]
fn missing_fixture_is_an_error() {
    let error = run(&args(&["list", "fixtures/does-not-exist.json"]))
        .expect_err("missing fixture should fail");
    assert!(error.contains("cannot read fixture"), "{error}");
}

#[test]
fn check_without_two_paths_is_an_error() {
    let error = run(&args(&["check"])).expect_err("check without paths should fail");
    assert!(error.contains("needs exactly two local paths"), "{error}");
}

#[test]
fn schema_check_rejects_node_missing_retrieved_at() {
    let source = r#""source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace","#;
    let with_time = format!("{source}\n      \"retrieved_at\": \"2026-12-01T10:38:30Z\",");
    let snapshot = mutated_fixture(&[(with_time.as_str(), source)]);
    let error = check_snapshot_texts(&snapshot)
        .expect_err("a node without retrieved_at must fail the schema check");
    assert!(error.contains("missing 'retrieved_at'"), "{error}");
}
