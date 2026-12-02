//! Cross-checks docs/so101-linkability.md against the opened-page records.
//! The doc is binding: this test fails if its table or counts drift from
//! fixtures/evaluation-candidate-records.json.

use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

const DOC_REL: &str = "docs/so101-linkability.md";
const RECORDS_REL: &str = "fixtures/evaluation-candidate-records.json";
const TABLE_HEADING: &str = "## Per-source table";
const COUNTED_SOURCE_HEADING: &str = "## Why only LatchBench counts";
const COUNTS_PREFIX: &str = "Counts over the eight records";
const OUT_OF_SCOPE: &str = "Ingest of evaluation results is out of scope.";
const COUNTED_SOURCE_ID: &str = "latchbench-github";
const MODEL_VERSION: &str = "model_version";
const ENV_ASSET_VERSION: &str = "environment_or_asset_version";
const SEED: &str = "seed";
const TABLE_COLUMNS: &[&str] = &[
    "id",
    "contents",
    "license",
    "model version",
    "env/asset version",
    "seed",
    "pinned revision",
];

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn load_text(rel: &str) -> String {
    let path = fixture_path(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

fn load_records_list() -> Vec<Value> {
    let text = load_text(RECORDS_REL);
    let root: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} is not valid JSON: {e}", RECORDS_REL));
    root.get("records")
        .and_then(Value::as_array)
        .expect("records must be an array")
        .clone()
}

fn record_id(record: &Value, index: usize) -> &str {
    record
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("records[{index}].id must be a string"))
}

/// The lines of the doc section under `heading`, up to the next `## ` heading.
fn section_lines<'a>(doc: &'a str, heading: &str) -> Vec<&'a str> {
    let start = doc
        .lines()
        .position(|line| line.starts_with(heading))
        .unwrap_or_else(|| panic!("the doc must contain the heading {heading}"));
    doc.lines()
        .skip(start + 1)
        .take_while(|line| !line.starts_with("## "))
        .collect()
}

/// The `|`-delimited cells of one markdown table line, trimmed.
fn table_cells(line: &str) -> Vec<&str> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect()
}

fn yes_no(present: bool) -> &'static str {
    if present {
        "yes"
    } else {
        "no"
    }
}

fn license_present(record: &Value, id: &str) -> bool {
    record
        .pointer("/license/present")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| panic!("record {id}: license.present must be a boolean"))
}

fn provenance_present(record: &Value, field: &str, id: &str) -> bool {
    record
        .pointer(&format!("/provenance_fields/{field}/present"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            panic!("record {id}: provenance_fields.{field}.present must be a boolean")
        })
}

fn pinned_revision_value<'a>(record: &'a Value, id: &str) -> Option<&'a str> {
    let revision = record.get("pinned_revision").unwrap_or_else(|| {
        panic!("record {id}: pinned_revision is required for an opened page (null or object)")
    });
    if revision.is_null() {
        return None;
    }
    Some(
        revision
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("record {id}: pinned_revision.value must be a string")),
    )
}

#[test]
fn linkability_doc_table_matches_records() {
    let doc = load_text(DOC_REL);
    let records = load_records_list();
    assert!(!records.is_empty(), "the records list must not be empty");

    let mut table_lines: Vec<&str> = section_lines(&doc, TABLE_HEADING)
        .into_iter()
        .filter(|line| line.starts_with('|'))
        .collect();
    assert!(
        table_lines.len() >= 2,
        "the per-source table needs a header row and a separator row"
    );
    let header_cells = table_cells(table_lines.remove(0));
    assert_eq!(
        header_cells.as_slice(),
        TABLE_COLUMNS,
        "the table header must name the expected columns"
    );
    let separator_cells = table_cells(table_lines.remove(0));
    assert!(
        separator_cells
            .iter()
            .all(|cell| !cell.is_empty() && cell.chars().all(|c| c == '-')),
        "the row after the header must be the |---| separator, got {separator_cells:?}"
    );

    let rows: Vec<Vec<&str>> = table_lines.iter().map(|line| table_cells(line)).collect();
    for cells in &rows {
        assert_eq!(
            cells.len(),
            TABLE_COLUMNS.len(),
            "every data row must have {} cells, got {cells:?}",
            TABLE_COLUMNS.len()
        );
    }

    let mut row_ids: Vec<&str> = rows.iter().map(|cells| cells[0]).collect();
    let mut record_ids: Vec<&str> = records
        .iter()
        .enumerate()
        .map(|(i, record)| record_id(record, i))
        .collect();
    row_ids.sort_unstable();
    record_ids.sort_unstable();
    assert_eq!(
        row_ids, record_ids,
        "the table must have exactly one row per record id (no extras, no duplicates)"
    );

    let record_by_id: HashMap<&str, &Value> = records
        .iter()
        .enumerate()
        .map(|(i, record)| (record_id(record, i), record))
        .collect();
    for cells in &rows {
        let id = cells[0];
        let record = record_by_id
            .get(id)
            .copied()
            .unwrap_or_else(|| panic!("the records must contain a record for {id}"));

        let contents = cells[1];
        assert!(
            !contents.is_empty(),
            "record {id}: contents cell must be non-empty"
        );
        assert!(
            !contents.contains('\n') && !contents.contains('\r'),
            "record {id}: contents cell must be a single line"
        );

        if license_present(record, id) {
            assert!(
                cells[2].starts_with("yes"),
                "record {id}: license cell must start with 'yes' when license.present is true, got {:?}",
                cells[2]
            );
        } else {
            assert_eq!(
                cells[2], "no",
                "record {id}: license cell must be exactly 'no' when license.present is false"
            );
        }

        for (cell, field) in [
            (cells[3], MODEL_VERSION),
            (cells[4], ENV_ASSET_VERSION),
            (cells[5], SEED),
        ] {
            assert_eq!(
                cell,
                yes_no(provenance_present(record, field, id)),
                "record {id}: {field} cell must be 'yes'/'no' matching provenance_fields.{field}.present"
            );
        }

        let pinned_cell = cells[6];
        match pinned_revision_value(record, id) {
            None => assert_eq!(
                pinned_cell, "-",
                "record {id}: pinned revision cell must be '-' when pinned_revision is null, got {pinned_cell:?}"
            ),
            Some(value) => {
                assert!(
                    !pinned_cell.is_empty(),
                    "record {id}: pinned revision cell must be non-empty when pinned_revision is set"
                );
                assert!(
                    pinned_cell.len() <= 12,
                    "record {id}: pinned revision cell must be at most 12 characters, got {pinned_cell:?}"
                );
                assert!(
                    value.starts_with(pinned_cell),
                    "record {id}: pinned revision cell {pinned_cell:?} must be a prefix of pinned_revision.value {value:?}"
                );
            }
        }
    }
}

#[test]
fn linkability_doc_names_one_counted_source() {
    let doc = load_text(DOC_REL);
    let records = load_records_list();

    assert!(
        doc.lines().any(|line| line.starts_with("**Answer: Yes")),
        "the doc must contain a line starting with '**Answer: Yes'"
    );

    assert!(
        section_lines(&doc, COUNTED_SOURCE_HEADING)
            .iter()
            .any(|line| line.contains(COUNTED_SOURCE_ID)),
        "the {COUNTED_SOURCE_HEADING} section must name {COUNTED_SOURCE_ID} as the counting source"
    );

    let counted = records
        .iter()
        .find(|record| record.get("id").and_then(Value::as_str) == Some(COUNTED_SOURCE_ID))
        .unwrap_or_else(|| panic!("the records must contain {COUNTED_SOURCE_ID}"));
    assert!(
        provenance_present(counted, MODEL_VERSION, COUNTED_SOURCE_ID),
        "record {COUNTED_SOURCE_ID}: provenance_fields.{MODEL_VERSION}.present must be true"
    );
    assert!(
        provenance_present(counted, ENV_ASSET_VERSION, COUNTED_SOURCE_ID),
        "record {COUNTED_SOURCE_ID}: provenance_fields.{ENV_ASSET_VERSION}.present must be true"
    );
}

#[test]
fn linkability_doc_counts_match_records() {
    let doc = load_text(DOC_REL);
    let records = load_records_list();

    let mut license_count = 0;
    let mut model_count = 0;
    let mut env_count = 0;
    let mut seed_count = 0;
    let mut together_count = 0;
    for (i, record) in records.iter().enumerate() {
        let id = record_id(record, i);
        let model = provenance_present(record, MODEL_VERSION, id);
        let env = provenance_present(record, ENV_ASSET_VERSION, id);
        license_count += usize::from(license_present(record, id));
        model_count += usize::from(model);
        env_count += usize::from(env);
        seed_count += usize::from(provenance_present(record, SEED, id));
        together_count += usize::from(model && env);
    }

    let counts_line = doc
        .lines()
        .find(|line| line.starts_with(COUNTS_PREFIX))
        .unwrap_or_else(|| panic!("the doc must contain a line starting with '{COUNTS_PREFIX}'"));

    for (label, count) in [
        ("license", license_count),
        ("model version", model_count),
        ("environment or asset version", env_count),
        ("seed", seed_count),
    ] {
        let expected = format!("{label} {count}");
        assert!(
            counts_line.contains(expected.as_str()),
            "the counts line must state '{label} {count}': {counts_line}"
        );
    }
    let expected = format!("together: {together_count}");
    assert!(
        counts_line.contains(expected.as_str()),
        "the counts line must state 'together: {together_count}': {counts_line}"
    );
}

#[test]
fn linkability_doc_scope_statement_is_present() {
    let doc = load_text(DOC_REL);

    assert!(
        doc.contains(OUT_OF_SCOPE),
        "the doc must contain the sentence '{OUT_OF_SCOPE}'"
    );

    // "guess" is only allowed as part of "guessing" ("without guessing").
    let without_guessing = doc.to_lowercase().replace("guessing", "");
    assert!(
        !without_guessing.contains("guess"),
        "the doc must not use 'guess' outside the phrase 'guessing'"
    );
}
