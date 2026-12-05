use std::fs;

use crate::cli::run;
use crate::json::{text, Json};

use super::support::*;

// ---- rebuild: the snapshot from pinned metadata (issue #21) ----

#[test]
fn two_rebuilds_from_the_committed_pins_are_byte_identical() {
    let pins = pins_dir();
    let first = temp_path("rebuild-twice-first");
    let second = temp_path("rebuild-twice-second");

    run(&args(&["rebuild", pins.as_str(), first.as_str()]))
        .expect("the first rebuild should succeed");
    run(&args(&["rebuild", pins.as_str(), second.as_str()]))
        .expect("the second rebuild should succeed");
    let first_bytes = fs::read(&first).expect("the first rebuild should be readable");
    let second_bytes = fs::read(&second).expect("the second rebuild should be readable");
    assert!(
        !first_bytes.is_empty(),
        "rebuild must write the snapshot out, not an empty file"
    );
    assert_eq!(
        first_bytes, second_bytes,
        "two rebuilds from the same pins must be byte-identical"
    );

    let _ = fs::remove_file(&first);
    let _ = fs::remove_file(&second);
}

#[test]
fn rebuild_from_the_committed_pins_is_byte_identical_to_the_committed_snapshot() {
    // The committed snapshot stops being only hand-maintained the
    // moment the pinned public metadata it claims to represent rebuilds
    // it exactly, trailing newline included — and a rebuild never
    // writes the pins it read.
    let pins_before = dir_bytes(&pins_dir());
    let out = rebuilt_snapshot("committed");
    let rebuilt = fs::read(&out).expect("the rebuilt snapshot should be readable");
    let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
    assert_eq!(
        rebuilt, committed,
        "rebuild from the committed pins must reproduce the committed bytes exactly"
    );
    assert_eq!(
        dir_bytes(&pins_dir()),
        pins_before,
        "rebuild must not overwrite the pins it reads"
    );
    let _ = fs::remove_file(&out);
}

#[test]
fn the_rebuilt_snapshot_passes_check_against_the_committed_schema() {
    let out = rebuilt_snapshot("check");
    let schema = schema_path();
    let output = run(&args(&["check", out.as_str(), schema.as_str()]))
        .expect("the rebuilt snapshot should conform to the committed schema");
    assert!(output.contains("OK"), "{output}");
    // The counts come from the parsed committed snapshot, not from here.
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
    assert!(
        output.contains(&format!("nodes: {nodes}, edges: {edges}")),
        "{output}"
    );
    let _ = fs::remove_file(&out);
}

#[test]
fn list_emit_and_traverse_on_the_rebuilt_snapshot_succeed() {
    let out = rebuilt_snapshot("reads");
    let listed =
        run(&args(&["list", out.as_str()])).expect("list on the rebuilt snapshot should succeed");
    assert_eq!(
        listed,
        listing(),
        "the rebuilt snapshot must list exactly like the committed fixture"
    );

    let emitted = temp_path("rebuild-reads-emit");
    run(&args(&["emit", out.as_str(), emitted.as_str()]))
        .expect("emit on the rebuilt snapshot should succeed");
    assert_eq!(
        fs::read(&emitted).expect("the emitted file should be readable"),
        fs::read(&out).expect("the rebuilt snapshot should be readable"),
        "emit of the rebuilt snapshot must reproduce its bytes"
    );

    let walked = run(&args(&["traverse", out.as_str(), "SO-101"]))
        .expect("traverse from SO-101 on the rebuilt snapshot should succeed");
    let committed_walk = run(&args(&["traverse", fixture_path().as_str(), "SO-101"]))
        .expect("traverse from SO-101 on the committed fixture should succeed");
    assert_eq!(
        walked, committed_walk,
        "the rebuilt snapshot must walk exactly like the committed fixture"
    );

    let _ = fs::remove_file(&out);
    let _ = fs::remove_file(&emitted);
}

#[test]
fn rebuild_without_two_arguments_is_an_error() {
    let error = run(&args(&["rebuild"])).expect_err("rebuild with no arguments should fail");
    assert!(error.contains("needs exactly two arguments"), "{error}");
    assert!(error.contains("Usage:"), "{error}");

    let error = run(&args(&["rebuild", "fixtures/pins"]))
        .expect_err("rebuild with one argument should fail");
    assert!(error.contains("needs exactly two arguments"), "{error}");

    let error = run(&args(&["rebuild", "a", "b.json", "c.json"]))
        .expect_err("rebuild with three arguments should fail");
    assert!(error.contains("needs exactly two arguments"), "{error}");
}

#[test]
fn a_failed_rebuild_is_an_error_that_creates_no_output_file() {
    // Every failure mode — a missing pins directory, a pins directory
    // with no manifest, a manifest listing a file the directory does not
    // carry, and invalid JSON in the manifest or a pinned info.json —
    // must be an error, and none may leave an output file behind.
    let out = temp_path("rebuild-missing-dir");
    let error = run(&args(&["rebuild", "fixtures/does-not-exist", out.as_str()]))
        .expect_err("a missing pins directory must fail the rebuild");
    assert!(error.contains("cannot read pins manifest"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed rebuild must not create the output file"
    );

    let empty = format!(
        "{}/priora-pins-{}-empty",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fs::create_dir_all(&empty).expect("the empty pins directory should be creatable");
    let out = temp_path("rebuild-no-manifest");
    let error = run(&args(&["rebuild", empty.as_str(), out.as_str()]))
        .expect_err("a pins directory with no manifest must fail the rebuild");
    assert!(error.contains("cannot read pins manifest"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed rebuild must not create the output file"
    );
    let _ = fs::remove_dir_all(&empty);

    let pins = copied_pins("missing-pin");
    fs::remove_file(format!("{pins}/so101-generalist-pretrain-v1/info.json"))
        .expect("the copied pin should be removable");
    let out = temp_path("rebuild-missing-pin");
    let error = run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect_err("a manifest listing a missing file must fail the rebuild");
    assert!(error.contains("cannot read pinned file"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed rebuild must not create the output file"
    );
    let _ = fs::remove_dir_all(&pins);

    let pins = copied_pins("invalid-manifest");
    fs::write(format!("{pins}/manifest.json"), "{\"nodes\": [")
        .expect("the copied manifest should be writable");
    let out = temp_path("rebuild-invalid-manifest");
    let error = run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect_err("invalid manifest JSON must fail the rebuild");
    assert!(error.contains("invalid pins manifest"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed rebuild must not create the output file"
    );
    let _ = fs::remove_dir_all(&pins);

    let pins = copied_pins("invalid-info");
    fs::write(
        format!("{pins}/so101-generalist-pretrain-v1/info.json"),
        "{\"codebase_version\": ",
    )
    .expect("the copied info.json should be writable");
    let out = temp_path("rebuild-invalid-info");
    let error = run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect_err("invalid pinned info.json must fail the rebuild");
    assert!(error.contains("invalid pinned info.json"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed rebuild must not create the output file"
    );
    let _ = fs::remove_dir_all(&pins);
}

#[test]
fn a_mutated_codebase_version_changes_the_rebuild() {
    // The recorded codebase_version must be the pinned info.json's own
    // value: changing it in a copy of the pins must change the rebuild,
    // and the rebuilt node must carry the mutated value.
    let pins = copied_pins("mutant-codebase");
    let info = format!("{pins}/so101-generalist-pretrain-v1/info.json");
    let raw = fs::read_to_string(&info).expect("the pinned info.json copy should be readable");
    assert!(
        raw.contains("\"codebase_version\": \"v3.0\""),
        "the pinned info.json must state the committed codebase_version"
    );
    fs::write(
        &info,
        raw.replace(
            "\"codebase_version\": \"v3.0\"",
            "\"codebase_version\": \"v2.1.0\"",
        ),
    )
    .expect("the mutated info.json copy should be writable");

    let out = temp_path("rebuild-mutant-codebase");
    run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect("the mutated rebuild should still succeed");
    let rebuilt = fs::read(&out).expect("the mutated rebuild should be readable");
    let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
    assert_ne!(
        rebuilt, committed,
        "a changed pinned codebase_version must change the rebuild; equal bytes would mean the value was hardcoded"
    );
    let doc = parsed_file(&out);
    assert_eq!(
        text(
            node_with_id(&doc, ARASH_DATASET),
            "codebase_version",
            "node"
        )
        .expect("codebase_version"),
        "v2.1.0"
    );
    let _ = fs::remove_dir_all(&pins);
    let _ = fs::remove_file(&out);
}

#[test]
fn a_mutated_robot_type_loses_the_uses_edge() {
    // The `uses` edge is the pinned info.json's own assertion: changing
    // dataset 2's robot_type to so100_follower must lose that edge, and
    // no replacement edge may appear for the dataset.
    let pins = copied_pins("mutant-robot-type");
    let info = format!("{pins}/so101-generalist-pretrain-v1/info.json");
    let raw = fs::read_to_string(&info).expect("the pinned info.json copy should be readable");
    assert!(
        raw.contains("\"robot_type\": \"so101_follower\""),
        "the pinned info.json must declare the committed robot_type"
    );
    fs::write(
        &info,
        raw.replace(
            "\"robot_type\": \"so101_follower\"",
            "\"robot_type\": \"so100_follower\"",
        ),
    )
    .expect("the mutated info.json copy should be writable");

    let out = temp_path("rebuild-mutant-robot-type");
    run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect("the mutated rebuild should still succeed");
    let rebuilt = fs::read(&out).expect("the mutated rebuild should be readable");
    let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
    assert_ne!(
        rebuilt, committed,
        "a changed pinned robot_type must change the rebuild; equal bytes would mean the edge was hardcoded"
    );
    let doc = parsed_file(&out);
    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array");
    for edge in edges {
        let from = text(edge, "from", "edge").expect("from");
        let to = text(edge, "to", "edge").expect("to");
        assert!(
            from != ARASH_DATASET && to != ARASH_DATASET,
            "the uses edge from the arash dataset must disappear, and no replacement edge may touch it"
        );
    }
    let _ = fs::remove_dir_all(&pins);
    let _ = fs::remove_file(&out);
}

#[test]
fn a_mutated_overview_sha_changes_only_the_overview_commit() {
    // Both commit properties must be read out of the pinned README:
    // changing the Overview link's SHA in a copy changes only that
    // property, with the derivation source and its upstream role untouched.
    let pins = copied_pins("mutant-sha");
    let readme = format!("{pins}/robotstudio_so101/README.md");
    let raw = fs::read_to_string(&readme).expect("the pinned README copy should be readable");
    assert!(
        raw.contains(OVERVIEW_SHA),
        "the pinned README must cite the committed Overview commit"
    );
    let mutated = "0123456789abcdef0123456789abcdef01234567";
    fs::write(&readme, raw.replace(OVERVIEW_SHA, mutated))
        .expect("the mutated README copy should be writable");

    let out = temp_path("rebuild-mutant-sha");
    run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect("the mutated rebuild should still succeed");
    let rebuilt = fs::read(&out).expect("the mutated rebuild should be readable");
    let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
    assert_ne!(
        rebuilt, committed,
        "a changed pinned upstream SHA must change the rebuild; equal bytes would mean the SHA was hardcoded"
    );
    let doc = parsed_file(&out);
    let asset = node_with_id(&doc, ASSET_ID);
    assert_eq!(
        text(asset, "overview_commit", "node").expect("overview_commit"),
        mutated
    );
    assert_eq!(
        text(asset, "upstream_commit", "node").expect("upstream_commit"),
        DERIVATION_SHA
    );
    assert!(
        !doc.get("conflicts")
            .and_then(Json::as_arr)
            .expect("conflicts array")
            .iter()
            .any(|conflict| conflict.get("id").and_then(Json::as_str)
                == Some("menagerie-upstream-commit")),
        "changing only the Overview-linked commit cannot create an upstream conflict"
    );
    let _ = fs::remove_dir_all(&pins);
    let _ = fs::remove_file(&out);
}
