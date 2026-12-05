use std::fs;

use crate::cli::run;
use crate::json::{serialize_snapshot, Parser};

use super::support::*;

#[test]
fn two_emits_of_the_committed_fixture_are_byte_identical() {
    let fixture = fixture_path();
    let first = temp_path("twice-first");
    let second = temp_path("twice-second");

    run(&args(&["emit", fixture.as_str(), first.as_str()])).expect("the first emit should succeed");
    run(&args(&["emit", fixture.as_str(), second.as_str()]))
        .expect("the second emit should succeed");
    let first_bytes = fs::read(&first).expect("the first emitted file should be readable");
    let second_bytes = fs::read(&second).expect("the second emitted file should be readable");
    assert!(
        !first_bytes.is_empty(),
        "emit must write the snapshot out, not an empty file"
    );
    assert_eq!(
        first_bytes, second_bytes,
        "two emits of the same input must be byte-identical"
    );

    // The bytes on disk must come from the serializer, so a fresh
    // serialization of the same parse is compared against them directly.
    let raw = fs::read_to_string(&fixture).expect("committed fixture should be readable");
    let doc = Parser::new(&raw)
        .parse()
        .expect("committed fixture should be valid JSON");
    assert_eq!(
        first_bytes.as_slice(),
        serialize_snapshot(&doc).as_bytes(),
        "the emitted file must equal a fresh serialization of the same parse"
    );

    let _ = fs::remove_file(&first);
    let _ = fs::remove_file(&second);
}

#[test]
fn emit_of_the_committed_fixture_is_byte_identical_to_the_committed_file() {
    let emitted = emitted_fixture("identity");
    let emitted_bytes = fs::read(&emitted).expect("emitted file should be readable");
    let fixture_bytes = fs::read(fixture_path()).expect("committed fixture should be readable");
    assert_eq!(
        emitted_bytes, fixture_bytes,
        "emit of the committed fixture must reproduce the committed bytes exactly"
    );
    let _ = fs::remove_file(&emitted);
}

#[test]
fn emitted_snapshot_passes_check_against_the_committed_schema() {
    let emitted = emitted_fixture("check");
    let schema = schema_path();
    let output = run(&args(&["check", emitted.as_str(), schema.as_str()]))
        .expect("the emitted snapshot should conform to the committed schema");
    assert!(output.contains("OK"), "{output}");
    let _ = fs::remove_file(&emitted);
}

#[test]
fn listing_the_emitted_snapshot_keeps_the_committed_facts() {
    let emitted = emitted_fixture("listing");
    let output = run(&args(&["list", emitted.as_str()]))
        .expect("the emitted snapshot should list like the committed fixture");

    assert_eq!(
        output,
        listing(),
        "the emitted snapshot must list exactly like the committed fixture"
    );
    assert!(output.contains("kind: Dataset"), "{output}");
    assert!(output.contains("kind: Robot"), "{output}");
    assert!(output.contains("kind: SimulationAsset"), "{output}");
    assert!(
        output.contains(&format!("  [{ARASH_DATASET}] --uses--> [SO-101]")),
        "{output}"
    );
    assert!(
        output.contains(&format!("    asserting_source: {DATASET2_INFO_URL}\n")),
        "{output}"
    );
    assert!(
        output.contains(&format!("  [{ASSET_ID}] --describes--> [SO-101]")),
        "{output}"
    );
    assert!(
        output.contains(&format!("    asserting_source: {MENAGERIE_README_URL}\n")),
        "{output}"
    );
    assert!(output.contains("status: resolved"), "{output}");
    assert!(output.contains(REPO_URL), "{output}");
    assert!(output.contains(INFO_URL), "{output}");
    assert_eq!(
        output.matches("license:").count(),
        committed_license_count(),
        "{output}"
    );
    assert!(!output.to_ascii_lowercase().contains("winner"), "{output}");
    assert!(
        !output.to_ascii_lowercase().contains("unspecified"),
        "{output}"
    );
    let _ = fs::remove_file(&emitted);
}

#[test]
fn emit_without_two_paths_is_an_error() {
    let error = run(&args(&["emit"])).expect_err("emit with no paths should fail");
    assert!(error.contains("needs exactly two local paths"), "{error}");
    assert!(error.contains("Usage:"), "{error}");

    let error = run(&args(&["emit", "snapshot.json"])).expect_err("emit with one path should fail");
    assert!(error.contains("needs exactly two local paths"), "{error}");

    let error = run(&args(&["emit", "a.json", "b.json", "c.json"]))
        .expect_err("emit with three paths should fail");
    assert!(error.contains("needs exactly two local paths"), "{error}");
}

#[test]
fn emit_with_a_missing_input_is_an_error() {
    let out = temp_path("missing-input");
    let error = run(&args(&[
        "emit",
        "fixtures/does-not-exist.json",
        out.as_str(),
    ]))
    .expect_err("emit with a missing input should fail");
    assert!(error.contains("cannot read snapshot"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed emit must not create the output file"
    );
}

#[test]
fn emit_with_invalid_json_is_an_error() {
    let bad = temp_path("invalid-input");
    fs::write(&bad, "{\"nodes\": [").expect("the temp input should be writable");
    let out = temp_path("invalid-output");
    let error = run(&args(&["emit", bad.as_str(), out.as_str()]))
        .expect_err("emit with invalid JSON should fail");
    assert!(error.contains("invalid snapshot"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed emit must not create the output file"
    );
    let _ = fs::remove_file(&bad);
}

#[test]
fn emit_into_a_missing_directory_is_an_error() {
    let fixture = fixture_path();
    let out = format!(
        "{}/priora-emit-{}-no-such-dir/out.json",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let error = run(&args(&["emit", fixture.as_str(), out.as_str()]))
        .expect_err("emit into a missing directory should fail");
    assert!(error.contains("cannot write snapshot"), "{error}");
}
