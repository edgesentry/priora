use crate::bundle::validate_bundle_rows;
use crate::bundle_schema_rows::schema_row_violations;
use crate::json::{obj, string_value, Json};
use crate::parquet::{is_typed_boolean_column, is_typed_integer_column, read_table, TableRow};
use crate::schema::{check_snapshot_json, schema_violation_error};

type Rows = (Vec<TableRow>, Vec<TableRow>, Vec<TableRow>);

fn rows(name: &str) -> Rows {
    let dir = format!("{}/fixtures/bundles/{name}", env!("CARGO_MANIFEST_DIR"));
    let read = |table| read_table(&format!("{dir}/{table}.parquet")).expect("recorded table");
    (read("nodes"), read("edges"), read("conflicts"))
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

fn column_text<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
}

fn json_cell(row: &TableRow, column: &str) -> Json {
    column_text(row, column)
        .map(string_value)
        .unwrap_or(Json::Null)
}

fn legacy_snapshot_json(nodes: &[TableRow], edges: &[TableRow]) -> Json {
    let nodes = nodes
        .iter()
        .map(|row| {
            let mut fields = vec![
                ("id".to_owned(), json_cell(row, "id")),
                ("kind".to_owned(), json_cell(row, "kind")),
            ];
            for (key, value) in row {
                if key != "id" && key != "kind" {
                    if let Some(value) = value {
                        let cell_value = if is_typed_boolean_column(key)
                            && matches!(value.as_str(), "true" | "false")
                        {
                            Json::Bool(value == "true")
                        } else if is_typed_integer_column(key) && value.parse::<i64>().is_ok() {
                            Json::Num(value.clone())
                        } else {
                            string_value(value)
                        };
                        fields.push((key.clone(), cell_value));
                    }
                }
            }
            Json::Obj(fields)
        })
        .collect();
    let edges = edges
        .iter()
        .map(|row| {
            let mut fields = Vec::new();
            for key in ["from", "to", "relation", "asserting_source", "retrieved_at"] {
                if let Some(value) = column_text(row, key) {
                    fields.push((key, string_value(value)));
                }
            }
            obj(fields)
        })
        .collect();
    obj(vec![
        ("nodes", Json::Arr(nodes)),
        ("edges", Json::Arr(edges)),
        ("conflicts", Json::Arr(Vec::new())),
    ])
}

fn error_lines(result: Result<String, String>) -> Vec<String> {
    match result {
        Ok(_) => Vec::new(),
        Err(message) => message
            .lines()
            .skip(1)
            .map(|line| line.trim_start().to_owned())
            .collect(),
    }
}

fn remove_column(row: &mut TableRow, column: &str) {
    if let Some(index) = row.iter().position(|(key, _)| key == column) {
        row.remove(index);
    }
}

fn comparison_cell(name: &str, value: &str) -> (String, Option<String>) {
    (name.to_owned(), Some(value.to_owned()))
}

fn comparison_node(id: &str, kind: &str) -> TableRow {
    vec![
        comparison_cell("id", id),
        comparison_cell("kind", kind),
        comparison_cell("source_url", "https://example.com/source"),
        comparison_cell("retrieved_at", "2026-12-13T00:00:00Z"),
    ]
}

fn comparison_edge(from: &str, to: &str) -> TableRow {
    vec![
        comparison_cell("from", from),
        comparison_cell("to", to),
        comparison_cell("relation", "has_task"),
        comparison_cell("asserting_source", "https://example.com/source"),
        comparison_cell("retrieved_at", "2026-12-13T00:00:00Z"),
    ]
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

#[test]
fn row_schema_check_matches_document_schema_check() {
    let mut dataset = comparison_node("dataset", "Dataset");
    dataset.push(comparison_cell(
        "tasks_parquet_url",
        "https://example.com/tasks.parquet",
    ));
    dataset.push(comparison_cell("total_episodes", "42"));
    dataset.push(comparison_cell("total_tasks", "not-an-integer"));
    dataset.push(comparison_cell("mystery", "x"));
    dataset.push(comparison_cell("tasks_omitted", "true"));
    dataset.push(comparison_cell("state_names_count", "abc"));
    let mut bad_boolean = comparison_node("bad-boolean", "Dataset");
    bad_boolean.push(comparison_cell("tasks_omitted", "yes"));
    bad_boolean.push(comparison_cell("state_names_omitted", "yes"));

    let mut missing_id = comparison_node("missing-id", "Task");
    remove_column(&mut missing_id, "id");
    let mut null_kind = comparison_node("null-kind", "Task");
    set_null(&mut null_kind, "kind");
    let duplicate = comparison_node("duplicate", "Task");
    let newline_endpoint = comparison_node("line\nbreak", "Task");
    let nodes = vec![
        dataset,
        missing_id,
        null_kind,
        duplicate.clone(),
        duplicate,
        newline_endpoint,
        bad_boolean,
    ];

    let valid_edge = comparison_edge("dataset", "duplicate");
    let mut missing_time = comparison_edge("dataset", "duplicate");
    remove_column(&mut missing_time, "retrieved_at");
    let mut null_relation = comparison_edge("dataset", "duplicate");
    set_null(&mut null_relation, "relation");
    let newline_missing_edge = comparison_edge("dataset", "missing\nnode");
    let edges = vec![
        valid_edge,
        missing_time,
        null_relation,
        newline_missing_edge,
    ];

    let document = legacy_snapshot_json(&nodes, &edges);
    let document_lines = error_lines(check_snapshot_json(&document, crate::embedded::SCHEMA_JSON));
    let row_violations = schema_row_violations(&nodes, &edges, crate::embedded::SCHEMA_JSON)
        .expect("committed schema");
    let row_lines = error_lines(Err(schema_violation_error(&row_violations)));
    for needle in [
        "property 'total_tasks' must be an integer",
        "unknown property 'mystery'",
        "'id' must be a string",
        "'kind' must be a string",
        "duplicate id 'duplicate'",
        "edge 2: missing 'retrieved_at'",
        "edge 3: missing 'relation'",
        "property 'tasks_omitted' must be a boolean",
        "property 'state_names_omitted' must be a boolean",
        "property 'state_names_count' must be an integer",
    ] {
        assert!(
            document_lines.iter().any(|line| line.contains(needle)),
            "missing {needle:?} in {document_lines:?}"
        );
    }
    assert!(
        !document_lines
            .iter()
            .any(|line| line.contains("total_episodes")),
        "typed integer value was not preserved as a number: {document_lines:?}"
    );
    assert_eq!(row_lines, document_lines);
}
