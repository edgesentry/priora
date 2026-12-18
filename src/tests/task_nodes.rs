use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::attribution::{
    build_attribution_entries, render_attribution_json, validate_attribution_bytes,
    write_attribution_file, ATTRIBUTION_FILE,
};
use crate::bundle::bundle;
use crate::json::{serialize_snapshot, Json};
use crate::live::TempDirGuard;
use crate::parquet::{
    conflicts_table, edges_table, nodes_table, read_table, write_table, Table, TableRow,
};
use crate::publish_check::publish_violations;
use crate::rebuild::rebuild_scheduled_document;
use crate::task_nodes::MAX_EXPANDED_TASKS_PER_DATASET;

use super::support::check_snapshot_texts;

struct DatasetSpec<'a> {
    id: &'a str,
    retrieved_at: &'a str,
    tasks: Vec<String>,
}

fn spec<'a>(id: &'a str, retrieved_at: &'a str, tasks: Vec<String>) -> DatasetSpec<'a> {
    DatasetSpec {
        id,
        retrieved_at,
        tasks,
    }
}

fn labels(prefix: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("{prefix} {index:02}"))
        .collect()
}

fn write_task_table(path: &str, tasks: &[String]) {
    let rows: Vec<TableRow> = tasks
        .iter()
        .map(|task| vec![("task".to_owned(), Some(task.clone()))])
        .collect();
    let table = Table::from_rows_with_columns(&rows, &["task"]);
    write_table(path, &table).expect("write tasks parquet");
}

fn write_pins(tag: &str, datasets: &[DatasetSpec<'_>]) -> (TempDirGuard, String) {
    let root = format!(
        "{}/priora-task-nodes-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&root);
    let guard = TempDirGuard(root.clone());
    let pins = format!("{root}/pins");
    fs::create_dir_all(&pins).expect("create pins");

    let mut entries = vec![serde_json::json!({
        "id": "SO-101",
        "kind": "Robot",
        "label": "SO-101 test robot",
        "source_url": "https://github.com/TheRobotStudio/SO-ARM100",
        "retrieved_at": "2026-12-05T00:00:00Z"
    })];
    for (position, dataset) in datasets.iter().enumerate() {
        let relative = format!("dataset-{position}");
        let directory = format!("{pins}/{relative}");
        fs::create_dir_all(&directory).expect("create dataset pins");
        fs::write(
            format!("{directory}/info.json"),
            serde_json::json!({ "total_tasks": dataset.tasks.len() }).to_string(),
        )
        .expect("write info.json");
        write_task_table(&format!("{directory}/tasks.parquet"), &dataset.tasks);
        let source_url = format!("https://huggingface.co/datasets/{}", dataset.id);
        entries.push(serde_json::json!({
            "id": dataset.id,
            "kind": "Dataset",
            "label": format!("{} dataset", dataset.id),
            "source_url": source_url,
            "retrieved_at": dataset.retrieved_at,
            "info_json_url": format!("{source_url}/blob/6666666666666666666666666666666666666666/meta/info.json"),
            "info_json": format!("{relative}/info.json"),
            "tasks_parquet": format!("{relative}/tasks.parquet"),
            "tasks_parquet_url": format!("{source_url}/resolve/6666666666666666666666666666666666666666/meta/tasks.parquet")
        }));
    }
    let manifest = serde_json::to_string_pretty(&serde_json::json!({ "nodes": entries }))
        .expect("serialize manifest");
    fs::write(format!("{pins}/manifest.json"), manifest).expect("write manifest");
    (guard, pins)
}

fn rebuild(tag: &str, datasets: &[DatasetSpec<'_>]) -> (TempDirGuard, String, Json) {
    let (guard, pins) = write_pins(tag, datasets);
    let mut notes = Vec::new();
    let doc = rebuild_scheduled_document(&pins, &mut notes).expect("rebuild task pins");
    assert!(notes.is_empty(), "unexpected skip notes: {notes:?}");
    let root = guard.0.clone();
    (guard, root, doc)
}

fn field<'a>(node: &'a Json, key: &str) -> Option<&'a str> {
    node.get(key).and_then(Json::as_str)
}

fn dataset_node<'a>(doc: &'a Json, id: &str) -> &'a Json {
    doc.get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes")
        .iter()
        .find(|node| field(node, "id") == Some(id))
        .expect("dataset node")
}

fn task_nodes(doc: &Json) -> Vec<&Json> {
    doc.get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes")
        .iter()
        .filter(|node| field(node, "kind") == Some("Task"))
        .collect()
}

fn has_task_edges<'a>(doc: &'a Json, from: &str) -> Vec<&'a Json> {
    doc.get("edges")
        .and_then(Json::as_arr)
        .expect("edges")
        .iter()
        .filter(|edge| {
            field(edge, "from") == Some(from) && field(edge, "relation") == Some("has_task")
        })
        .collect()
}

fn task_facts(doc: &Json) -> Vec<(String, String, String, String)> {
    task_nodes(doc)
        .into_iter()
        .map(|node| {
            (
                field(node, "id").expect("id").to_owned(),
                field(node, "label").expect("label").to_owned(),
                field(node, "source_url").expect("source_url").to_owned(),
                field(node, "retrieved_at")
                    .expect("retrieved_at")
                    .to_owned(),
            )
        })
        .collect()
}

fn cell<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(name, _)| name == column)
        .and_then(|(_, value)| value.as_deref())
}

fn write_graph_tables(doc: &Json, root: &str) -> (Vec<TableRow>, Vec<TableRow>, Vec<TableRow>) {
    let dir = format!("{root}/tables");
    fs::create_dir_all(&dir).expect("create tables");
    write_table(
        &format!("{dir}/nodes.parquet"),
        &nodes_table(doc).expect("nodes table"),
    )
    .expect("write nodes");
    write_table(
        &format!("{dir}/edges.parquet"),
        &edges_table(doc).expect("edges table"),
    )
    .expect("write edges");
    write_table(
        &format!("{dir}/conflicts.parquet"),
        &conflicts_table(doc).expect("conflicts table"),
    )
    .expect("write conflicts");
    (
        read_table(&format!("{dir}/nodes.parquet")).expect("read nodes"),
        read_table(&format!("{dir}/edges.parquet")).expect("read edges"),
        read_table(&format!("{dir}/conflicts.parquet")).expect("read conflicts"),
    )
}

#[test]
fn boundary_task_count_expands_every_distinct_task() {
    let dataset_id = "recorded/boundary";
    let tasks = labels("boundary task", MAX_EXPANDED_TASKS_PER_DATASET);
    let (_guard, _root, doc) = rebuild(
        "boundary",
        &[spec(dataset_id, "2026-12-05T00:00:21Z", tasks)],
    );

    assert_eq!(task_nodes(&doc).len(), MAX_EXPANDED_TASKS_PER_DATASET);
    assert_eq!(
        has_task_edges(&doc, dataset_id).len(),
        MAX_EXPANDED_TASKS_PER_DATASET
    );
    let dataset = dataset_node(&doc, dataset_id);
    assert!(dataset.get("tasks_omitted").is_none());
    assert!(matches!(dataset.get("total_tasks"), Some(Json::Num(count)) if count == "50"));
}

#[test]
fn over_threshold_omits_all_tasks_and_still_publishes_the_dataset() {
    let dataset_id = "recorded/over-limit";
    let tasks = labels("over limit task", MAX_EXPANDED_TASKS_PER_DATASET + 1);
    let (_guard, root, doc) = rebuild(
        "over-limit",
        &[spec(dataset_id, "2026-12-05T00:00:22Z", tasks)],
    );

    assert!(task_nodes(&doc).is_empty());
    assert!(doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges")
        .iter()
        .all(|edge| field(edge, "relation") != Some("has_task")));
    let dataset = dataset_node(&doc, dataset_id);
    assert!(matches!(
        dataset.get("tasks_omitted"),
        Some(Json::Bool(true))
    ));
    assert!(matches!(dataset.get("total_tasks"), Some(Json::Num(count)) if count == "51"));
    let tasks_url = field(dataset, "tasks_parquet_url").expect("tasks_parquet_url");
    assert!(tasks_url.ends_with("/meta/tasks.parquet"), "{tasks_url}");

    let snapshot = serialize_snapshot(&doc);
    check_snapshot_texts(&snapshot).expect("schema check");
    let (nodes, edges, conflicts) = write_graph_tables(&doc, &root);
    let row = nodes
        .iter()
        .find(|row| cell(row, "id") == Some(dataset_id))
        .expect("dataset row");
    assert_eq!(cell(row, "tasks_omitted"), Some("true"));
    assert_eq!(cell(row, "total_tasks"), Some("51"));
    assert_eq!(cell(row, "tasks_parquet_url"), Some(tasks_url));
    assert!(
        publish_violations(&nodes, &edges, &conflicts, &[]).is_empty(),
        "publish allow-list violations"
    );
    let bundle_dir = format!("{root}/bundle");
    bundle(&format!("{root}/tables"), &bundle_dir, "task-cap-test").expect("bundle");
    assert!(Path::new(&bundle_dir).join("manifest.json").is_file());
}

#[test]
fn normalized_tasks_share_nodes_and_within_dataset_duplicates_do_not_count_twice() {
    let first_id = "recorded/alpha-shared";
    let second_id = "recorded/zeta-shared";
    let mut first_tasks = labels("shared task", 45);
    for index in 0..10 {
        first_tasks.push(format!("  SHARED\tTASK   {index:02}  "));
    }
    assert_eq!(first_tasks.len(), 55);
    let second_tasks = (0..5)
        .map(|index| format!("shared   TASK {index:02}"))
        .collect();
    let (_guard, _root, doc) = rebuild(
        "sharing",
        &[
            spec(first_id, "2026-12-05T00:00:23Z", first_tasks),
            spec(second_id, "2026-12-05T00:00:24Z", second_tasks),
        ],
    );

    assert_eq!(task_nodes(&doc).len(), 45);
    let first_edges = has_task_edges(&doc, first_id);
    let second_edges = has_task_edges(&doc, second_id);
    assert_eq!(first_edges.len(), 45);
    assert_eq!(second_edges.len(), 5);
    let first_pairs: BTreeSet<_> = first_edges
        .iter()
        .map(|edge| (field(edge, "from"), field(edge, "to")))
        .collect();
    assert_eq!(first_pairs.len(), 45, "duplicate has_task edge");
    let shared_targets: BTreeSet<_> = first_edges
        .iter()
        .take(5)
        .filter_map(|edge| field(edge, "to"))
        .collect();
    for edge in second_edges {
        let target = field(edge, "to").expect("target");
        assert!(shared_targets.contains(target), "unshared target {target}");
    }
    assert!(dataset_node(&doc, first_id).get("tasks_omitted").is_none());
    assert!(dataset_node(&doc, second_id).get("tasks_omitted").is_none());
}

#[test]
fn task_metadata_is_deterministic_across_dataset_order() {
    let alpha_id = "recorded/alpha-owner";
    let zeta_id = "recorded/zeta-owner";
    let alpha_tasks = vec!["Owner Task".to_owned(), "alpha only".to_owned()];
    let zeta_tasks = vec!["  owner\tTASK  ".to_owned(), "zeta only".to_owned()];
    let forward = [
        spec(alpha_id, "2026-12-05T00:00:25Z", alpha_tasks.clone()),
        spec(zeta_id, "2026-12-05T00:00:26Z", zeta_tasks.clone()),
    ];
    let reverse = [
        spec(zeta_id, "2026-12-05T00:00:26Z", zeta_tasks),
        spec(alpha_id, "2026-12-05T00:00:25Z", alpha_tasks),
    ];
    let (_forward_guard, _forward_root, forward_doc) = rebuild("forward-order", &forward);
    let (_reverse_guard, _reverse_root, reverse_doc) = rebuild("reverse-order", &reverse);

    let forward_facts = task_facts(&forward_doc);
    assert_eq!(forward_facts, task_facts(&reverse_doc));
    let shared = forward_facts
        .iter()
        .find(|(_, label, _, _)| label == "Owner Task")
        .expect("shared task");
    assert!(shared.2.contains(alpha_id), "canonical source: {shared:?}");
    assert_eq!(shared.3, "2026-12-05T00:00:25Z");
}

#[test]
fn attribution_excludes_shared_tasks_and_rejects_task_entries() {
    let dataset_id = "recorded/attribution";
    let tasks = labels("attribution task", 3);
    let (_guard, root, doc) = rebuild(
        "attribution",
        &[spec(dataset_id, "2026-12-05T00:00:27Z", tasks)],
    );
    assert_eq!(task_nodes(&doc).len(), 3);
    let (nodes, edges, conflicts) = write_graph_tables(&doc, &root);

    let entries = build_attribution_entries(&nodes).expect("attribution entries");
    assert!(entries.iter().any(|entry| entry.kind == "Dataset"));
    assert!(entries.iter().all(|entry| entry.kind != "Task"));
    let text = render_attribution_json(&nodes).expect("render attribution");
    validate_attribution_bytes(text.as_bytes(), ATTRIBUTION_FILE).expect("validate attribution");

    let mut wrong: serde_json::Value = serde_json::from_str(&text).expect("parse attribution");
    wrong["sources"][0]["kind"] = serde_json::json!("Task");
    let error = validate_attribution_bytes(wrong.to_string().as_bytes(), "wrong-attribution")
        .expect_err("Task attribution entry must be rejected");
    assert!(error.contains("kind 'Task'"), "{error}");

    let tables = format!("{root}/tables");
    write_attribution_file(&tables, &nodes).expect("write attribution");
    let bundle_dir = format!("{root}/bundle");
    bundle(&tables, &bundle_dir, "task-attribution-test").expect("bundle");
    assert!(Path::new(&bundle_dir).join(ATTRIBUTION_FILE).is_file());
    assert!(publish_violations(&nodes, &edges, &conflicts, &[]).is_empty());
}
