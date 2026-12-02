//! Deterministic no-network checks on the recorded live Parquet (issue #44).
//!
//! The recording is real: the caller ran `cargo run -- live /tmp/live44` once
//! from a network-enabled shell, copied the three Parquet files it wrote into
//! `fixtures/live/`, and saved the exact stdout to recording-stdout.txt; `ask`
//! on that directory prints those very bytes. Every test below runs the built
//! binary on the committed Parquet only — no network, no curl spawned.

use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::{Field, Row};

const MANIFEST_DIR: &str = env!("CARGO_MANIFEST_DIR");

// The (relation, linked id, asserting source) rows the recording printed,
// copied from recording-stdout.txt: the Menagerie asset `describes` the
// SO-101 Robot and the arash2060 dataset `uses` it, each with the URL that
// asserts the link. No `uses` row for the svla dataset node id "1".
const RECORDED_ROWS: [(&str, &str, &str); 2] = [
    (
        "describes",
        "robotstudio_so101",
        "https://github.com/google-deepmind/mujoco_menagerie/tree/3abca2e302625cec9429c49806121ea2855cef81/robotstudio_so101",
    ),
    (
        "uses",
        "2",
        "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1/blob/d9fd943b692b8c10ad07017377f65162a9d3d661/meta/info.json",
    ),
];

// `priora ask fixtures/live`, with its exit asserted.
fn ask_live() -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_priora"))
        .arg("ask")
        .arg(format!("{MANIFEST_DIR}/fixtures/live"))
        .output()
        .unwrap_or_else(|error| panic!("failed to run priora: {error}"));
    assert_eq!(
        output.status.code(),
        Some(0),
        "ask on the recorded Parquet must succeed; stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

// The (relation, linked id, asserting source) rows an answer lists. The
// recorded node ids carry no spaces, so a 2-space row header's first two
// whitespace-delimited fields are the relation and the linked id, and the
// 4-space line under it carries the asserting source.
fn linked_rows(answer: &str) -> BTreeSet<(String, String, String)> {
    let mut rows = BTreeSet::new();
    let mut pair: Option<(&str, &str)> = None;
    for line in answer.lines() {
        if line.starts_with("Unresolved conflicts:") {
            break;
        }
        if let Some(source) = line.strip_prefix("    asserting_source: ") {
            if let Some((relation, id)) = pair.take() {
                rows.insert((relation.to_owned(), id.to_owned(), source.to_owned()));
            }
        } else if let Some(rest) = line.strip_prefix("  ") {
            let mut fields = rest.split_whitespace();
            pair = match (fields.next(), fields.next()) {
                (Some(relation), Some(id)) => Some((relation, id)),
                _ => None,
            };
        }
    }
    rows
}

// One conflicts.parquet row's column as a string: the CLI writes every cell
// as a non-null string, so a missing or null column is a broken file.
fn column<'a>(row: &'a Row, name: &str) -> &'a str {
    row.get_column_iter()
        .find(|(key, _)| key.as_str() == name)
        .and_then(|(_, field)| match field {
            Field::Str(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("conflicts.parquet must carry a '{name}' string"))
}

// The (conflict_id, claim_source_url) pairs conflicts.parquet records with
// status unresolved, read with the same parquet crate the CLI reads with, so
// no conflict count is hard-coded here.
fn unresolved_claim_sources() -> BTreeSet<(String, String)> {
    let path = format!("{MANIFEST_DIR}/fixtures/live/conflicts.parquet");
    let file =
        fs::File::open(&path).unwrap_or_else(|error| panic!("cannot open '{path}': {error}"));
    let reader = SerializedFileReader::new(file)
        .unwrap_or_else(|error| panic!("cannot read parquet '{path}': {error}"));
    let mut pairs = BTreeSet::new();
    for row in RowIter::from_file_into(Box::new(reader)) {
        let row = row.unwrap_or_else(|error| panic!("invalid parquet row in '{path}': {error}"));
        if column(&row, "status") != "unresolved" {
            continue;
        }
        pairs.insert((
            column(&row, "conflict_id").to_owned(),
            column(&row, "claim_source_url").to_owned(),
        ));
    }
    pairs
}

/// `ask` on the recorded Parquet lists exactly the two links the real live
/// fetch recorded, each with its asserting URL — and no `uses` row for the
/// svla dataset node id "1", whose robot-type conflict stays unresolved.
#[test]
fn ask_lists_exactly_the_recorded_link_rows() {
    let rows = linked_rows(&ask_live());
    let expected: BTreeSet<(String, String, String)> = RECORDED_ROWS
        .iter()
        .map(|(relation, id, source)| {
            (
                (*relation).to_owned(),
                (*id).to_owned(),
                (*source).to_owned(),
            )
        })
        .collect();
    assert_eq!(
        rows, expected,
        "the recorded Parquet must answer exactly the two recorded rows"
    );
    assert!(
        !rows
            .iter()
            .any(|(relation, id, _)| relation.as_str() == "uses" && id.as_str() == "1"),
        "the svla dataset (node id \"1\") stays an unresolved conflict; a claim is not an assertion"
    );
}

/// Every unresolved conflict the recording's conflicts.parquet carries stays
/// visible: each conflict id keeps its block and each claim's source_url
/// prints with it. The expectations are read from the Parquet itself.
#[test]
fn ask_prints_every_unresolved_conflict_the_recording_recorded() {
    let answer = ask_live();
    let (_, conflicts) = answer
        .split_once("Unresolved conflicts:")
        .unwrap_or_else(|| panic!("the answer must end with the unresolved conflicts:\n{answer}"));
    let claims = unresolved_claim_sources();
    assert!(
        !claims.is_empty(),
        "the recording must carry at least one unresolved conflict claim"
    );
    for (conflict_id, source_url) in claims {
        assert!(
            conflicts.contains(&format!("  [{conflict_id}]")),
            "unresolved conflict '{conflict_id}' must stay visible:\n{conflicts}"
        );
        assert!(
            conflicts.contains(&format!("      source_url: {source_url}")),
            "claim source '{source_url}' of '{conflict_id}' must stay visible:\n{conflicts}"
        );
    }
}

/// `ask` on a directory that does not exist exits 2, prints the error on
/// stderr, and prints nothing on stdout — the contract the in-process tests
/// cannot see.
#[test]
fn ask_on_a_missing_directory_exits_two() {
    let missing = format!(
        "{}/fixtures/live-{}-does-not-exist",
        MANIFEST_DIR,
        std::process::id()
    );
    let output = Command::new(env!("CARGO_BIN_EXE_priora"))
        .arg("ask")
        .arg(&missing)
        .output()
        .unwrap_or_else(|error| panic!("failed to run priora: {error}"));
    assert_eq!(
        output.status.code(),
        Some(2),
        "a missing Parquet directory must exit 2; stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "",
        "an error must print nothing on stdout"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot read parquet"),
        "stderr must name the missing Parquet file:\n{stderr}"
    );
}

/// `ask` with the wrong number of arguments exits 2 with usage on stderr.
#[test]
fn ask_with_the_wrong_argument_count_exits_two() {
    for args in [vec!["ask"], vec!["ask", "a", "b"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_priora"))
            .args(&args)
            .output()
            .unwrap_or_else(|error| panic!("failed to run priora: {error}"));
        assert_eq!(
            output.status.code(),
            Some(2),
            "ask with {args:?} must exit 2"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "",
            "an error must print nothing on stdout"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("needs exactly one argument"),
            "stderr must name the arity error:\n{stderr}"
        );
        assert!(
            stderr.contains("Usage: priora"),
            "an argument-count error must include the usage text:\n{stderr}"
        );
    }
}
