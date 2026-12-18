use crate::bundle::validate_bundle_rows;
use crate::parquet::{read_table, TableRow};

type Rows = (Vec<TableRow>, Vec<TableRow>, Vec<TableRow>);

fn rows(name: &str) -> Rows {
    let dir = format!("{}/fixtures/bundles/{name}", env!("CARGO_MANIFEST_DIR"));
    let read = |table| read_table(&format!("{dir}/{table}.parquet")).expect("recorded table");
    (read("nodes"), read("edges"), read("conflicts"))
}

fn column_text<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
}

fn set(row: &mut TableRow, column: &str, value: &str) {
    row.iter_mut()
        .find(|(key, _)| key == column)
        .expect("recorded column")
        .1 = Some(value.to_owned());
}

fn set_null(row: &mut TableRow, column: &str) {
    row.iter_mut()
        .find(|(key, _)| key == column)
        .expect("recorded column")
        .1 = None;
}

fn assert_bad(rows: &Rows, needle: &str) {
    let violations = validate_bundle_rows(&rows.0, &rows.1, &rows.2);
    assert!(
        violations.iter().any(|message| message.contains(needle)),
        "missing {needle:?} in {violations:?}"
    );
}

#[test]
fn recorded_bundles_are_valid() {
    for name in [
        "so101-pinned",
        "so101-search",
        "latchbench-so101",
        "so101-evaluation-sources",
        "so101-hardware-validations",
        "so100-so101-two-robot",
    ] {
        let rows = rows(name);
        assert_eq!(
            validate_bundle_rows(&rows.0, &rows.1, &rows.2),
            Vec::<String>::new()
        );
    }
}

#[test]
fn unknown_node_property_is_rejected() {
    let mut rows = rows("so101-pinned");
    rows.0[0].push(("mystery".to_owned(), Some("x".to_owned())));
    assert_bad(&rows, "unknown property 'mystery'");
}

#[test]
fn empty_edge_source_is_rejected() {
    let mut rows = rows("so101-pinned");
    set(&mut rows.1[0], "asserting_source", "");
    assert_bad(&rows, "asserting_source must be non-empty");
}

#[test]
fn non_https_edge_source_is_rejected() {
    let mut rows = rows("so101-pinned");
    set(
        &mut rows.1[0],
        "asserting_source",
        "http://example.com/claim",
    );
    assert_bad(&rows, "start with https://");
}

#[test]
fn missing_edge_endpoint_is_rejected() {
    let mut rows = rows("so101-pinned");
    set(&mut rows.1[0], "to", "missing-node");
    assert_bad(&rows, "'to' endpoint 'missing-node' not found");
}

#[test]
fn ungrounded_edge_asserting_source_is_rejected() {
    let mut rows = rows("so101-pinned");
    set(
        &mut rows.1[0],
        "asserting_source",
        "https://example.com/invented-ungrounded-assertion",
    );
    assert_bad(&rows, "not recorded on either endpoint");
}

#[test]
fn missing_node_retrieved_at_is_rejected() {
    let mut rows = rows("so101-pinned");
    set_null(&mut rows.0[0], "retrieved_at");
    assert_bad(&rows, "missing retrieved_at");
}

#[test]
fn missing_edge_retrieved_at_is_rejected() {
    let mut rows = rows("so101-pinned");
    set_null(&mut rows.1[0], "retrieved_at");
    assert_bad(&rows, "edge 1: missing retrieved_at");
}

#[test]
fn offset_edge_retrieved_at_is_rejected() {
    let mut rows = rows("so101-pinned");
    set(&mut rows.1[0], "retrieved_at", "2026-12-01T10:38:30+00:00");
    assert_bad(
        &rows,
        "edge 1: retrieved_at must be a UTC datetime string like YYYY-MM-DDTHH:MM:SSZ",
    );
}

#[test]
fn offset_node_retrieved_at_is_rejected() {
    let mut rows = rows("so101-pinned");
    set(&mut rows.0[0], "retrieved_at", "2026-12-01T10:38:30+00:00");
    assert_bad(&rows, "retrieved_at must be a UTC datetime string");
}

#[test]
fn status_that_disagrees_with_claim_evidence_is_rejected() {
    let mut rows = rows("so101-pinned");
    for row in &mut rows.2 {
        if column_text(row, "conflict_id") == Some("dataset-robot-type") {
            set(row, "status", "unresolved");
        }
    }
    assert_bad(&rows, "does not match evidence-kind resolution rule");
}

#[test]
fn video_property_is_rejected() {
    let mut rows = rows("so101-pinned");
    rows.0[0].push((
        "video_url".to_owned(),
        Some("https://example.com/v".to_owned()),
    ));
    assert_bad(&rows, "forbidden video/weights metadata");
}

#[test]
fn local_overlay_rows_are_rejected() {
    let mut node_rows = rows("so101-pinned");
    set(&mut node_rows.0[0], "id", "local:probe");
    assert_bad(&node_rows, "local:");

    let mut edge_rows = rows("so101-pinned");
    set(&mut edge_rows.1[0], "from", "local:probe");
    assert_bad(&edge_rows, "local:");

    let mut conflict_rows = rows("so101-pinned");
    set(&mut conflict_rows.2[0], "conflict_id", "local:probe");
    assert_bad(&conflict_rows, "local:");
}
