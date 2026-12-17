use std::fs;

use crate::live::TempDirGuard;
use crate::parquet::TableRow;
use crate::snapshot_stats::{
    large_failures, snapshot_stats, LARGE_MIN_DATASETS, LARGE_MIN_NODES, LARGE_MIN_ROBOTS,
    LARGE_MIN_SOURCE_ASSERTED_EDGES,
};

use super::large_support::{
    synthetic_large_bundle, synthetic_large_rows, write_synthetic_large_bundle,
};

fn cell<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
}

fn remove_one(rows: &[TableRow], predicate: impl Fn(&TableRow) -> bool) -> Vec<TableRow> {
    let index = rows
        .iter()
        .position(predicate)
        .expect("a row matching the removal predicate");
    let mut changed = rows.to_vec();
    changed.remove(index);
    changed
}

fn failure_messages(failures: &[String]) -> String {
    failures.join("\n")
}

#[test]
fn synthetic_large_bundle_passes_exactly_at_every_large_threshold() {
    let (nodes, edges) = synthetic_large_rows();
    assert_eq!(nodes.len(), LARGE_MIN_NODES);
    assert_eq!(edges.len(), LARGE_MIN_SOURCE_ASSERTED_EDGES);
    assert_eq!(
        nodes
            .iter()
            .filter(|row| cell(row, "kind") == Some("Dataset"))
            .count(),
        LARGE_MIN_DATASETS
    );
    assert_eq!(
        nodes
            .iter()
            .filter(|row| cell(row, "kind") == Some("Robot"))
            .count(),
        LARGE_MIN_ROBOTS
    );
    assert_eq!(
        large_failures(&nodes, &edges),
        Vec::<String>::new(),
        "the exact-threshold synthetic graph must pass the large gate"
    );

    let bundle = synthetic_large_bundle("exact");
    let stats = snapshot_stats(&bundle.bundle, true).expect("exact large snapshot passes");
    assert!(stats.contains("large: pass"), "{stats}");
    assert!(
        stats.contains(&format!("nodes: {LARGE_MIN_NODES}")),
        "{stats}"
    );
    assert!(
        stats.contains(&format!(
            "source_asserted_edges: {LARGE_MIN_SOURCE_ASSERTED_EDGES}"
        )),
        "{stats}"
    );
}

#[test]
fn large_gate_fails_one_below_each_threshold() {
    let (nodes, edges) = synthetic_large_rows();

    let fewer_nodes = remove_one(&nodes, |row| cell(row, "kind") == Some("Task"));
    let message = failure_messages(&large_failures(&fewer_nodes, &edges));
    assert!(
        message.contains(&format!(
            "nodes {} < {LARGE_MIN_NODES}",
            LARGE_MIN_NODES - 1
        )),
        "{message}"
    );

    let mut fewer_edges = edges.clone();
    fewer_edges.pop();
    let message = failure_messages(&large_failures(&nodes, &fewer_edges));
    assert!(
        message.contains(&format!(
            "source-asserted edges {} < {LARGE_MIN_SOURCE_ASSERTED_EDGES}",
            LARGE_MIN_SOURCE_ASSERTED_EDGES - 1
        )),
        "{message}"
    );

    let fewer_datasets = remove_one(&nodes, |row| cell(row, "kind") == Some("Dataset"));
    let message = failure_messages(&large_failures(&fewer_datasets, &edges));
    assert!(
        message.contains(&format!(
            "Dataset nodes {} < {LARGE_MIN_DATASETS}",
            LARGE_MIN_DATASETS - 1
        )),
        "{message}"
    );

    let fewer_robots = remove_one(&nodes, |row| cell(row, "kind") == Some("Robot"));
    let message = failure_messages(&large_failures(&fewer_robots, &edges));
    assert!(
        message.contains(&format!(
            "Robot nodes {} < {LARGE_MIN_ROBOTS}",
            LARGE_MIN_ROBOTS - 1
        )),
        "{message}"
    );

    let no_model_outside: Vec<_> = edges
        .iter()
        .filter(|row| cell(row, "relation") != Some("derived_from"))
        .cloned()
        .collect();
    let message = failure_messages(&large_failures(&nodes, &no_model_outside));
    assert!(
        message.contains("no Model is linked to a Dataset using a robot outside SO-100/SO-101"),
        "{message}"
    );

    let no_asset_outside: Vec<_> = edges
        .iter()
        .filter(|row| cell(row, "relation") != Some("describes"))
        .cloned()
        .collect();
    let message = failure_messages(&large_failures(&nodes, &no_asset_outside));
    assert!(
        message.contains("no SimulationAsset describes a robot outside SO-100/SO-101"),
        "{message}"
    );
}

#[test]
fn tampered_manifest_counts_make_snapshot_stats_fail() {
    let bundle = synthetic_large_bundle("tamper");
    let manifest_path = format!("{}/manifest.json", bundle.bundle);
    let original = fs::read_to_string(&manifest_path).expect("manifest");
    let tampered = original.replacen("\"Dataset\": 5000", "\"Dataset\": 4999", 1);
    assert_ne!(tampered, original, "the manifest must carry Dataset count");
    fs::write(&manifest_path, tampered).expect("write tampered manifest");
    let error =
        snapshot_stats(&bundle.bundle, false).expect_err("a wrong manifest node count must fail");
    assert!(
        error.contains("manifest node_counts do not match nodes.parquet"),
        "{error}"
    );
}

#[test]
fn synthetic_large_rebuild_from_same_inputs_is_byte_identical() {
    let first_root = format!(
        "{}/priora-large-rebuild-first-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let second_root = format!(
        "{}/priora-large-rebuild-second-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _first_guard = TempDirGuard(first_root.clone());
    let _second_guard = TempDirGuard(second_root.clone());
    let first = write_synthetic_large_bundle(&first_root).expect("first synthetic bundle");
    let second = write_synthetic_large_bundle(&second_root).expect("second synthetic bundle");
    for file in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "attribution.json",
        "manifest.json",
    ] {
        let first_bytes = fs::read(format!("{first}/{file}")).expect("first file");
        let second_bytes = fs::read(format!("{second}/{file}")).expect("second file");
        assert_eq!(first_bytes, second_bytes, "{file} must be byte-identical");
    }
}
