use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use crate::parquet::{read_table, TableRow};
use crate::table_counts::{edge_counts, manifest_counts, node_counts};

pub const LARGE_MIN_NODES: usize = 10_000;
pub const LARGE_MIN_SOURCE_ASSERTED_EDGES: usize = 5_000;
pub const LARGE_MIN_DATASETS: usize = 5_000;
pub const LARGE_MIN_ROBOTS: usize = 20;

fn cell<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
}

fn count_lines(counts: &BTreeMap<String, usize>) -> String {
    let mut out = String::new();
    for (name, count) in counts {
        out.push_str(&format!("  {name}: {count}\n"));
    }
    out
}

fn outside_robots(nodes: &[TableRow]) -> BTreeSet<&str> {
    nodes
        .iter()
        .filter(|row| cell(row, "kind") == Some("Robot"))
        .filter_map(|row| cell(row, "id"))
        .filter(|id| !matches!(*id, "SO-100" | "SO-101"))
        .collect()
}

fn edge_endpoints<'a>(edges: &'a [TableRow], relation: &str) -> Vec<(&'a str, &'a str)> {
    edges
        .iter()
        .filter(|row| cell(row, "relation") == Some(relation))
        .filter_map(|row| match (cell(row, "from"), cell(row, "to")) {
            (Some(from), Some(to)) => Some((from, to)),
            _ => None,
        })
        .collect()
}

fn model_outside_family(edges: &[TableRow], outside: &BTreeSet<&str>) -> bool {
    let dataset_robots: BTreeSet<&str> = edge_endpoints(edges, "uses")
        .into_iter()
        .filter(|(_, robot)| outside.contains(robot))
        .map(|(dataset, _)| dataset)
        .collect();
    edge_endpoints(edges, "derived_from")
        .into_iter()
        .any(|(_, dataset)| dataset_robots.contains(dataset))
}

fn asset_outside_family(edges: &[TableRow], outside: &BTreeSet<&str>) -> bool {
    edge_endpoints(edges, "describes")
        .into_iter()
        .any(|(_, robot)| outside.contains(robot))
}

pub(crate) fn large_failures(nodes: &[TableRow], edges: &[TableRow]) -> Vec<String> {
    let nodes_by_kind = node_counts(nodes);
    let source_asserted = edges
        .iter()
        .filter(|row| cell(row, "asserting_source").is_some_and(|source| !source.is_empty()))
        .count();
    let mut failures = Vec::new();
    if nodes.len() < LARGE_MIN_NODES {
        failures.push(format!("nodes {} < {LARGE_MIN_NODES}", nodes.len()));
    }
    if source_asserted < LARGE_MIN_SOURCE_ASSERTED_EDGES {
        failures.push(format!(
            "source-asserted edges {source_asserted} < {LARGE_MIN_SOURCE_ASSERTED_EDGES}"
        ));
    }
    let datasets = nodes_by_kind.get("Dataset").copied().unwrap_or(0);
    if datasets < LARGE_MIN_DATASETS {
        failures.push(format!("Dataset nodes {datasets} < {LARGE_MIN_DATASETS}"));
    }
    let robots = nodes_by_kind.get("Robot").copied().unwrap_or(0);
    if robots < LARGE_MIN_ROBOTS {
        failures.push(format!("Robot nodes {robots} < {LARGE_MIN_ROBOTS}"));
    }
    let outside = outside_robots(nodes);
    if !model_outside_family(edges, &outside) {
        failures
            .push("no Model is linked to a Dataset using a robot outside SO-100/SO-101".to_owned());
    }
    if !asset_outside_family(edges, &outside) {
        failures.push("no SimulationAsset describes a robot outside SO-100/SO-101".to_owned());
    }
    failures
}

pub(crate) fn snapshot_stats(bundle_dir: &str, require_large: bool) -> Result<String, String> {
    let manifest_path = format!("{bundle_dir}/manifest.json");
    let manifest_raw = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("error: cannot read manifest '{manifest_path}': {error}"))?;
    let (manifest_nodes, manifest_edges) = manifest_counts(&manifest_raw, &manifest_path)?;
    let nodes = read_table(&format!("{bundle_dir}/nodes.parquet"))?;
    let edges = read_table(&format!("{bundle_dir}/edges.parquet"))?;
    let actual_nodes = node_counts(&nodes);
    let actual_edges = edge_counts(&edges);
    if actual_nodes != manifest_nodes {
        return Err(format!(
            "error: manifest node_counts do not match nodes.parquet: manifest {manifest_nodes:?}, table {actual_nodes:?}\n"
        ));
    }
    if actual_edges != manifest_edges {
        return Err(format!(
            "error: manifest edge_counts do not match edges.parquet: manifest {manifest_edges:?}, table {actual_edges:?}\n"
        ));
    }
    if require_large {
        let failures = large_failures(&nodes, &edges);
        if !failures.is_empty() {
            return Err(format!(
                "error: snapshot is not large:\n  {}\n",
                failures.join("\n  ")
            ));
        }
    }
    let source_asserted = edges
        .iter()
        .filter(|row| cell(row, "asserting_source").is_some_and(|source| !source.is_empty()))
        .count();
    let mut out = format!(
        "nodes: {}\nnode_counts:\n{}edges: {}\nsource_asserted_edges: {source_asserted}\nedge_counts:\n{}",
        nodes.len(),
        count_lines(&actual_nodes),
        edges.len(),
        count_lines(&actual_edges)
    );
    if require_large {
        out.push_str("large: pass\n");
    }
    Ok(out)
}

pub(crate) fn snapshot_stats_cli(args: &[String]) -> Result<String, String> {
    let mut require_large = false;
    let mut directories = Vec::new();
    for argument in &args[1..] {
        if argument == "--require-large" {
            if require_large {
                return Err("error: duplicate '--require-large' option\n".to_owned());
            }
            require_large = true;
        } else if argument.starts_with('-') {
            return Err(format!(
                "error: unexpected snapshot-stats option '{argument}'\n"
            ));
        } else {
            directories.push(argument.as_str());
        }
    }
    let [directory] = directories.as_slice() else {
        return Err(
            "error: 'snapshot-stats' needs exactly one argument: a bundle directory\n".to_owned(),
        );
    };
    snapshot_stats(directory, require_large)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, kind: &str) -> TableRow {
        vec![
            ("id".to_owned(), Some(id.to_owned())),
            ("kind".to_owned(), Some(kind.to_owned())),
        ]
    }

    fn edge(from: &str, to: &str, relation: &str) -> TableRow {
        vec![
            ("from".to_owned(), Some(from.to_owned())),
            ("to".to_owned(), Some(to.to_owned())),
            ("relation".to_owned(), Some(relation.to_owned())),
            (
                "asserting_source".to_owned(),
                Some("https://example.test/source".to_owned()),
            ),
        ]
    }

    #[test]
    fn outside_family_linkage_requires_model_and_asset_paths() {
        let nodes = vec![
            node("Unitree-G1", "Robot"),
            node("ds", "Dataset"),
            node("model", "Model"),
            node("asset", "SimulationAsset"),
        ];
        let edges = vec![
            edge("ds", "Unitree-G1", "uses"),
            edge("model", "ds", "derived_from"),
            edge("asset", "Unitree-G1", "describes"),
        ];
        let outside = outside_robots(&nodes);
        assert!(model_outside_family(&edges, &outside));
        assert!(asset_outside_family(&edges, &outside));
        assert!(!model_outside_family(&edges[..1], &outside));
    }
}
