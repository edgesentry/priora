use std::time::{Duration, Instant};

use crate::bundle::validate_bundle_rows;
use crate::parquet::TableRow;

const RETRIEVED: &str = "2026-12-13T00:00:00Z";
const SCALE_ROWS: usize = 50_000;
const DATASETS: usize = SCALE_ROWS / 2;
const TASKS: usize = SCALE_ROWS / 2;

fn cell(name: &str, value: impl Into<String>) -> (String, Option<String>) {
    (name.to_owned(), Some(value.into()))
}

fn dataset_id(index: usize) -> String {
    format!("scale/dataset-{index:05}")
}

fn task_id(index: usize) -> String {
    format!("scale/task-{index:05}")
}

fn tasks_url(dataset: &str) -> String {
    format!("https://example.com/{dataset}/meta/tasks.parquet")
}

fn node_row(id: String, kind: &str) -> TableRow {
    vec![
        cell("id", id.clone()),
        cell("kind", kind),
        cell("source_url", format!("https://example.com/{id}")),
        cell("retrieved_at", RETRIEVED),
    ]
}

fn dataset_row(index: usize) -> TableRow {
    let id = dataset_id(index);
    let mut row = node_row(id.clone(), "Dataset");
    row.push(cell("tasks_parquet_url", tasks_url(&id)));
    row
}

fn edge_row(index: usize) -> TableRow {
    let dataset = dataset_id(index % DATASETS);
    vec![
        cell("from", dataset.clone()),
        cell("to", task_id(index % TASKS)),
        cell("relation", "has_task"),
        cell("asserting_source", tasks_url(&dataset)),
        cell("retrieved_at", RETRIEVED),
    ]
}

fn scale_rows() -> (Vec<TableRow>, Vec<TableRow>, Vec<TableRow>) {
    let mut nodes = Vec::with_capacity(SCALE_ROWS);
    for index in 0..DATASETS {
        nodes.push(dataset_row(index));
    }
    for index in 0..TASKS {
        nodes.push(node_row(task_id(index), "Task"));
    }
    let edges = (0..SCALE_ROWS).map(edge_row).collect();
    (nodes, edges, Vec::new())
}

fn set(row: &mut TableRow, column: &str, value: &str) {
    row.iter_mut()
        .find(|(key, _)| key == column)
        .expect("generated column")
        .1 = Some(value.to_owned());
}

fn assert_within_budget(elapsed: Duration, label: &str) {
    println!("{label} validation time: {elapsed:?}");
    assert!(
        elapsed < Duration::from_secs(2),
        "{label} validation took {elapsed:?}"
    );
}

#[test]
fn valid_rows_validate_at_scale() {
    let (nodes, edges, conflicts) = scale_rows();
    assert_eq!(nodes.len(), SCALE_ROWS);
    assert_eq!(edges.len(), SCALE_ROWS);

    let started = Instant::now();
    let violations = validate_bundle_rows(&nodes, &edges, &conflicts);
    let elapsed = started.elapsed();

    assert_eq!(violations, Vec::<String>::new());
    assert_within_budget(elapsed, "valid scale");
}

#[test]
fn duplicate_ids_and_missing_endpoints_validate_at_scale() {
    let (mut nodes, mut edges, conflicts) = scale_rows();
    nodes.push(nodes[DATASETS].clone());
    set(&mut edges[7], "to", "scale/missing-task");

    let started = Instant::now();
    let violations = validate_bundle_rows(&nodes, &edges, &conflicts);
    let elapsed = started.elapsed();

    assert_eq!(
        violations,
        vec![
            "node 'scale/task-00000': duplicate id 'scale/task-00000'".to_owned(),
            "edge 8: 'to' endpoint 'scale/missing-task' not found".to_owned(),
        ]
    );
    assert_within_budget(elapsed, "invalid scale");
}

fn duplicated_robot() -> TableRow {
    node_row("duplicate/robot".to_owned(), "Robot")
}

#[test]
fn every_later_duplicate_id_is_reported() {
    let nodes = vec![duplicated_robot(), duplicated_robot(), duplicated_robot()];
    let violations = validate_bundle_rows(&nodes, &[], &[]);
    let expected = "node 'duplicate/robot': duplicate id 'duplicate/robot'".to_owned();
    assert_eq!(violations, vec![expected.clone(), expected]);
}

fn simulation_node(id: &str, kind: &str) -> TableRow {
    node_row(id.to_owned(), kind)
}

fn run_on_edge(source: &str) -> TableRow {
    vec![
        cell("from", "duplicate/node"),
        cell("to", "scale/asset"),
        cell("relation", "run_on"),
        cell("asserting_source", source),
        cell("retrieved_at", RETRIEVED),
    ]
}

#[test]
fn first_duplicate_node_id_wins_endpoint_lookup() {
    let first = simulation_node("duplicate/node", "SimulationEvaluation");
    let source = "https://example.com/duplicate/node";
    let nodes = vec![
        first,
        simulation_node("duplicate/node", "SimulationAsset"),
        simulation_node("scale/asset", "SimulationAsset"),
    ];
    let edges = vec![run_on_edge(source)];
    let violations = validate_bundle_rows(&nodes, &edges, &[]);
    assert_eq!(
        violations,
        vec!["node 'duplicate/node': duplicate id 'duplicate/node'".to_owned()]
    );
}

#[test]
fn later_duplicate_node_id_does_not_replace_endpoint_kind() {
    let first = simulation_node("duplicate/node", "SimulationAsset");
    let nodes = vec![
        first,
        simulation_node("duplicate/node", "SimulationEvaluation"),
        simulation_node("scale/asset", "SimulationAsset"),
    ];
    let edges = vec![run_on_edge("https://example.com/duplicate/node")];
    let violations = validate_bundle_rows(&nodes, &edges, &[]);
    assert_eq!(
        violations,
        vec![
            "node 'duplicate/node': duplicate id 'duplicate/node'".to_owned(),
            "edge 1: 'from' endpoint 'duplicate/node' has kind 'SimulationAsset', expected 'SimulationEvaluation'".to_owned(),
        ]
    );
}

#[test]
fn first_duplicate_node_row_grounds_edge_source() {
    let first = node_row("duplicate/model".to_owned(), "Model");
    let mut second = node_row("duplicate/model".to_owned(), "Model");
    set(&mut second, "source_url", "https://example.com/other-model");
    let dataset = node_row("scale/dataset".to_owned(), "Dataset");
    let edge = vec![
        cell("from", "duplicate/model"),
        cell("to", "scale/dataset"),
        cell("relation", "derived_from"),
        cell("asserting_source", "https://example.com/duplicate/model"),
        cell("retrieved_at", RETRIEVED),
    ];

    let violations = validate_bundle_rows(&[first, second, dataset], &[edge], &[]);

    assert_eq!(
        violations,
        vec!["node 'duplicate/model': duplicate id 'duplicate/model'".to_owned()]
    );
}

fn describes_edge(asset: &str, source: &str) -> TableRow {
    vec![
        cell("from", asset),
        cell("to", "scale/robot"),
        cell("relation", "describes"),
        cell("asserting_source", source),
        cell("retrieved_at", RETRIEVED),
    ]
}

fn run_on_from(from: &str, asset: &str, source: &str) -> TableRow {
    vec![
        cell("from", from),
        cell("to", asset),
        cell("relation", "run_on"),
        cell("asserting_source", source),
        cell("retrieved_at", RETRIEVED),
    ]
}

fn sourced_node(id: &str, kind: &str, source: &str) -> TableRow {
    let mut row = node_row(id.to_owned(), kind);
    set(&mut row, "source_url", source);
    row
}

#[test]
fn evaluation_record_describes_needs_run_on_from_simulation_evaluation() {
    let source = "https://example.com/evaluation-record";
    let robot = sourced_node("scale/robot", "Robot", source);
    let asset = sourced_node("scale/asset", "SimulationAsset", source);
    let evaluation = sourced_node("scale/evaluation", "SimulationEvaluation", source);
    let model = sourced_node("scale/model", "Model", source);

    let backed = validate_bundle_rows(
        &[robot.clone(), asset.clone(), evaluation.clone()],
        &[
            run_on_from("scale/evaluation", "scale/asset", source),
            describes_edge("scale/asset", source),
        ],
        &[],
    );
    assert_eq!(backed, Vec::<String>::new());

    let unbacked = validate_bundle_rows(
        &[robot, asset, evaluation, model],
        &[
            run_on_from("scale/model", "scale/asset", source),
            describes_edge("scale/asset", source),
        ],
        &[],
    );
    assert!(
        unbacked
            .iter()
            .any(|message| message
                == "edge 2: 'describes' edge from 'scale/asset' is not backed by a declared or stated claim (missing matching declared or stated describes evidence)"),
        "{unbacked:?}"
    );
}
