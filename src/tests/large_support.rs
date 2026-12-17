use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::attribution::write_attribution_file;
use crate::bundle::bundle;
use crate::live::TempDirGuard;
use crate::parquet::{conflicts_table, write_table, Table, TableRow};
use crate::robot_profile::{RobotProfile, ROBOT_PROFILES};
use crate::snapshot_stats::{
    LARGE_MIN_DATASETS, LARGE_MIN_NODES, LARGE_MIN_ROBOTS, LARGE_MIN_SOURCE_ASSERTED_EDGES,
};

pub(super) const RETRIEVED: &str = "2026-12-13T00:00:00Z";
pub(super) const MODELS: usize = 100;
pub(super) const ASSETS: usize = 100;
pub(super) const EVALUATIONS: usize = 100;
pub(super) const LINKED_TASKS: usize = 200;
pub(super) const USES_EDGES: usize =
    LARGE_MIN_SOURCE_ASSERTED_EDGES - MODELS - ASSETS - EVALUATIONS - EVALUATIONS - LINKED_TASKS;
pub(super) const TASKS: usize =
    LARGE_MIN_NODES - LARGE_MIN_DATASETS - LARGE_MIN_ROBOTS - MODELS - ASSETS - EVALUATIONS;

static NEXT_LARGE_TEMP: AtomicUsize = AtomicUsize::new(0);

pub(super) fn large_robots() -> &'static [RobotProfile] {
    assert!(
        ROBOT_PROFILES.len() >= LARGE_MIN_ROBOTS,
        "the configured robot profiles must cover the large gate"
    );
    &ROBOT_PROFILES[..LARGE_MIN_ROBOTS]
}

fn cell(name: &str, value: impl Into<String>) -> (String, Option<String>) {
    (name.to_owned(), Some(value.into()))
}

fn base_row(id: &str, kind: &str, label: &str, source_url: &str) -> TableRow {
    vec![
        cell("id", id),
        cell("kind", kind),
        cell("label", label),
        cell("source_url", source_url),
        cell("retrieved_at", RETRIEVED),
    ]
}

fn edge_row(from: &str, to: &str, relation: &str, source: &str) -> TableRow {
    vec![
        cell("from", from),
        cell("to", to),
        cell("relation", relation),
        cell("asserting_source", source),
        cell("retrieved_at", RETRIEVED),
    ]
}

fn dataset_id(index: usize) -> String {
    format!("synthetic/dataset-{index:05}")
}

fn model_id(index: usize) -> String {
    format!("synthetic/model-{index:03}")
}

fn asset_id(index: usize) -> String {
    format!("synthetic/asset-{index:03}")
}

fn evaluation_id(index: usize) -> String {
    format!("synthetic/evaluation-{index:03}")
}

fn task_id(index: usize) -> String {
    format!("synthetic/task-{index:05}")
}

fn dataset_info_url(id: &str) -> String {
    format!("https://example.com/{id}/meta/info.json")
}

fn model_card_url(id: &str) -> String {
    format!("https://example.com/{id}/blob/synthetic-sha/README.md")
}

fn asset_readme_url(id: &str) -> String {
    format!("https://example.com/{id}/README.md")
}

fn dataset_row(index: usize) -> TableRow {
    let id = dataset_id(index);
    let profile = large_robots()[index % LARGE_MIN_ROBOTS];
    let mut row = base_row(
        &id,
        "Dataset",
        &format!("Synthetic dataset {index:05}"),
        &format!("https://example.com/{id}"),
    );
    row.extend([
        cell("license", "apache-2.0"),
        cell("info_json_url", dataset_info_url(&id)),
        cell("codebase_version", "v3.0"),
        cell("robot_type", profile.declared_robot_types[0]),
        cell("total_episodes", (50 + index % 150).to_string()),
        cell("total_tasks", (1 + index % 4).to_string()),
        cell("fps", "30"),
        cell("fps_typed", "30"),
        cell(
            "action_names",
            if index.is_multiple_of(2) {
                "arm joint positions,gripper"
            } else {
                "whole-body velocity commands"
            },
        ),
        cell("state_names", "joint positions,camera image"),
    ]);
    if index < LINKED_TASKS {
        row.push(cell(
            "tasks_parquet_url",
            format!("https://example.com/{id}/meta/tasks.parquet"),
        ));
    }
    row
}

fn model_row(index: usize) -> TableRow {
    let id = model_id(index);
    let mut row = base_row(
        &id,
        "Model",
        &format!("Synthetic policy model {index:03}"),
        &format!("https://example.com/{id}"),
    );
    row.push(cell("license", "mit"));
    row
}

fn asset_row(index: usize) -> TableRow {
    let id = asset_id(index);
    let source = asset_readme_url(&id);
    let mut row = base_row(
        &id,
        "SimulationAsset",
        &format!("Synthetic simulation asset {index:03}"),
        &format!("https://example.com/{id}"),
    );
    row.extend([
        cell("license", "apache-2.0"),
        cell(
            "format",
            if index.is_multiple_of(2) {
                "MJCF"
            } else {
                "URDF"
            },
        ),
        cell("describes_evidence_kind", "stated_in_prose"),
        cell("describes_asserting_source", source),
    ]);
    row
}

fn evaluation_row(index: usize) -> TableRow {
    let id = evaluation_id(index);
    let mut row = base_row(
        &id,
        "SimulationEvaluation",
        &format!("Synthetic simulation evaluation {index:03}"),
        &format!("https://example.com/{id}"),
    );
    row.extend([
        cell("model_version", format!("v{}", 1 + index % 3)),
        cell("environment_version", format!("env-{}", index % 5)),
        cell("seed", (1000 + index).to_string()),
        cell("metric", "success_rate"),
        cell("score", format!("0.{:02}", 40 + index % 60)),
    ]);
    row
}

fn task_row(index: usize) -> TableRow {
    let id = task_id(index);
    base_row(
        &id,
        "Task",
        &format!("Pick and place synthetic object {index:05}"),
        &format!("https://example.com/{id}"),
    )
}

pub(super) fn synthetic_large_rows() -> (Vec<TableRow>, Vec<TableRow>) {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();

    for index in 0..LARGE_MIN_DATASETS {
        nodes.push(dataset_row(index));
    }
    for profile in large_robots() {
        nodes.push(base_row(
            profile.id,
            "Robot",
            profile.label,
            profile.source_url,
        ));
    }
    for index in 0..MODELS {
        nodes.push(model_row(index));
    }
    for index in 0..ASSETS {
        nodes.push(asset_row(index));
    }
    for index in 0..EVALUATIONS {
        nodes.push(evaluation_row(index));
    }
    for index in 0..TASKS {
        nodes.push(task_row(index));
    }

    for index in 0..USES_EDGES {
        let dataset = dataset_id(index);
        let robot = large_robots()[index % LARGE_MIN_ROBOTS].id;
        edges.push(edge_row(
            &dataset,
            robot,
            "uses",
            &dataset_info_url(&dataset),
        ));
    }
    for index in 0..MODELS {
        let model = model_id(index);
        edges.push(edge_row(
            &model,
            &dataset_id(index),
            "derived_from",
            &model_card_url(&model),
        ));
    }
    for index in 0..ASSETS {
        let asset = asset_id(index);
        let robot = large_robots()[(index + 1) % LARGE_MIN_ROBOTS].id;
        edges.push(edge_row(
            &asset,
            robot,
            "describes",
            &asset_readme_url(&asset),
        ));
    }
    for index in 0..EVALUATIONS {
        let evaluation = evaluation_id(index);
        edges.push(edge_row(
            &model_id(index),
            &evaluation,
            "evaluated_in",
            &format!("https://example.com/{evaluation}"),
        ));
        edges.push(edge_row(
            &evaluation,
            &asset_id(index),
            "run_on",
            &format!("https://example.com/{evaluation}"),
        ));
    }
    for index in 0..LINKED_TASKS {
        let dataset = dataset_id(index);
        edges.push(edge_row(
            &dataset,
            &task_id(index),
            "has_task",
            &format!("https://example.com/{dataset}/meta/tasks.parquet"),
        ));
    }

    nodes.sort_by(|left, right| {
        let id = |row: &TableRow| {
            row.iter()
                .find(|(key, _)| key == "id")
                .and_then(|(_, value)| value.as_deref())
                .unwrap_or("")
                .to_owned()
        };
        id(left).cmp(&id(right))
    });
    edges.sort();
    assert_eq!(nodes.len(), LARGE_MIN_NODES);
    assert_eq!(edges.len(), LARGE_MIN_SOURCE_ASSERTED_EDGES);
    (nodes, edges)
}

fn node_columns() -> &'static [&'static str] {
    &[
        "id",
        "kind",
        "label",
        "source_url",
        "retrieved_at",
        "license",
        "info_json_url",
        "tasks_parquet_url",
        "codebase_version",
        "robot_type",
        "total_episodes",
        "total_tasks",
        "fps",
        "fps_typed",
        "action_names",
        "state_names",
        "format",
        "describes_evidence_kind",
        "describes_asserting_source",
        "model_version",
        "environment_version",
        "seed",
        "metric",
        "score",
    ]
}

pub(super) fn write_synthetic_large_bundle(root: &str) -> Result<String, String> {
    let parquet_dir = format!("{root}/parquet");
    let bundle_dir = format!("{root}/bundle");
    fs::create_dir_all(&parquet_dir)
        .map_err(|error| format!("error: cannot create synthetic parquet dir: {error}"))?;
    let (nodes, edges) = synthetic_large_rows();
    let nodes_table = Table::from_rows_with_columns(&nodes, node_columns());
    let edges_table = Table::from_rows_with_columns(
        &edges,
        &["from", "to", "relation", "asserting_source", "retrieved_at"],
    );
    let empty_conflicts = conflicts_table(&crate::json::obj(vec![(
        "conflicts",
        crate::json::Json::Arr(Vec::new()),
    )]))?;
    write_table(&format!("{parquet_dir}/nodes.parquet"), &nodes_table)?;
    write_table(&format!("{parquet_dir}/edges.parquet"), &edges_table)?;
    write_table(
        &format!("{parquet_dir}/conflicts.parquet"),
        &empty_conflicts,
    )?;
    write_attribution_file(&parquet_dir, &nodes)?;
    bundle(&parquet_dir, &bundle_dir, "synthetic-large")?;
    Ok(bundle_dir)
}

pub(super) struct SyntheticLargeDir {
    pub(super) bundle: String,
    _guard: TempDirGuard,
}

pub(super) fn synthetic_large_bundle(tag: &str) -> SyntheticLargeDir {
    let serial = NEXT_LARGE_TEMP.fetch_add(1, Ordering::Relaxed);
    let root = format!(
        "{}/priora-large-synthetic-{tag}-{}-{serial}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&root);
    let bundle = write_synthetic_large_bundle(&root).expect("write synthetic large bundle");
    SyntheticLargeDir {
        _guard: TempDirGuard(root),
        bundle,
    }
}
