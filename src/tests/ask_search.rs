use super::load_conflicts;
use crate::ask::load_graph;
use crate::parquet::TableRow;

const DATASET_URL: &str = "https://huggingface.co/datasets/org/so101_test";
const INFO_URL: &str = "https://huggingface.co/datasets/org/so101_test/resolve/main/info.json";
const EXTERNAL_CLAIM_URL: &str = "https://example.com/unrecorded-so101-claim";
const RETRIEVED: &str = "2026-12-01T10:38:30Z";

fn row(fields: &[(&str, &str)]) -> TableRow {
    fields
        .iter()
        .map(|(key, value)| ((*key).to_owned(), Some((*value).to_owned())))
        .collect()
}

fn dataset_node() -> TableRow {
    row(&[
        ("id", "org/so101_test"),
        ("kind", "Dataset"),
        ("label", "SO-101 test dataset"),
        ("source_url", DATASET_URL),
        ("info_json_url", INFO_URL),
        ("retrieved_at", RETRIEVED),
    ])
}

fn conflict_row(claim_value: &str, claim_source_url: &str) -> TableRow {
    row(&[
        ("conflict_id", "robot-type"),
        ("subject", "robot type of org/so101_test"),
        ("status", "unresolved"),
        ("claim_value", claim_value),
        ("claim_source_url", claim_source_url),
    ])
}

fn dispute_edge_count(conn: &mut relate::Connection) -> i64 {
    let returned = conn
        .query_with_params(
            "MATCH ()-[r:disputes_dataset]->() RETURN count(r) AS edges",
            std::collections::BTreeMap::new(),
        )
        .expect("count dispute edges");
    returned.rows[0][0].as_int().expect("edge count")
}

#[test]
fn dispute_edge_uses_url_owning_node_retrieved_at() {
    let nodes = vec![dataset_node()];
    let claims = vec![
        conflict_row("inferred-so101", DATASET_URL),
        conflict_row("declared-so101", INFO_URL),
    ];
    let mut conn = load_graph(&nodes, &[]).expect("load graph");
    load_conflicts(&mut conn, &nodes, &claims).expect("load conflicts");

    let returned = conn
        .query_with_params(
            "MATCH ()-[r:disputes_dataset]->() RETURN r.retrieved_at AS retrieved_at",
            std::collections::BTreeMap::new(),
        )
        .expect("read dispute edge");
    assert_eq!(returned.rows.len(), 2);
    assert!(
        returned
            .rows
            .iter()
            .all(|row| row[0].as_string() == Some(RETRIEVED)),
        "every dispute edge must carry the URL-owning node's retrieved_at"
    );
}

#[test]
fn dispute_edge_without_url_owning_node_is_rejected() {
    let nodes = vec![dataset_node()];
    let claims = vec![
        conflict_row("inferred-so101", DATASET_URL),
        conflict_row("declared-so101", EXTERNAL_CLAIM_URL),
    ];
    let mut conn = load_graph(&nodes, &[]).expect("load graph");
    let error = match load_conflicts(&mut conn, &nodes, &claims) {
        Ok(_) => panic!("conflict without a URL-owning node must be rejected"),
        Err(error) => error,
    };

    assert!(error.contains("conflict 'robot-type'"), "{error}");
    assert!(error.contains(EXTERNAL_CLAIM_URL), "{error}");
    assert!(error.contains("dispute asserting_source"), "{error}");
    assert_eq!(dispute_edge_count(&mut conn), 0);
}
