use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::rc::Rc;

use relate::Value;

use crate::ask::{compile_intents, INTENTS};
use crate::ask_search::{compile_unlinked_intents, UNLINKED_INTENTS};
use crate::cli::{run, usage_text};
use crate::conflict::ClaimEvidenceKind;
use crate::json::{serialize_snapshot, text, Json, Parser};
use crate::live::{
    fetch_hook_installed, install_fetch_hook, pins_manifest, TempDirGuard, PINNED_REPOSITORY_IDS,
};
use crate::parquet::{
    conflicts_table, edges_table, nodes_table, read_table, read_table_column_names, row_text,
    table_with_production_columns_named, write_table,
};
use crate::rebuild::{names_so101, rebuild_document};
use crate::schema::check_texts;
use crate::search::{
    asset_admission, dataset_pins, github_repositories_search_url, github_repository_entries,
    hf_dataset_entries, hf_datasets_search_url, live_search_fetch_and_answer,
    load_committed_search, load_search_definition, render_notes, repo_pins, safe_repository_id,
    Admission, FetchOutcome, FetchedDataset, FetchedRepo, SearchNote, GITHUB_REPOSITORIES_CEILING,
    GITHUB_REST_REQUESTS_CEILING, HUGGINGFACE_DATASETS_CEILING,
};
use crate::traverse::node_params;

const REPO_URL: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace";
const INFO_URL: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json";
const RETRIEVED: &str = "2026-12-01T10:38:30Z";

// The pinned public values issue #19 commits: the SO-ARM100 repository
// Robot whose LICENSE states Apache-2.0, and the arash2060 pretrain
// dataset whose info.json declares robot_type so101_follower and so
// asserts the single `uses` edge. Both were retrieved together, so one
// retrieval time covers both new nodes.
const ROBOT_URL: &str =
    "https://github.com/TheRobotStudio/SO-ARM100/tree/141aea7bcac2744d92998e30268c413202a56f96";
const ROBOT_LABEL: &str = "SO-101 follower arm (SO-ARM100 open hardware repository)";
const DATASET2_URL: &str = "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1";
const DATASET2_INFO_URL: &str = "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1/blob/d9fd943b692b8c10ad07017377f65162a9d3d661/meta/info.json";
const SVLA_DATASET: &str = "lerobot/svla_so101_pickplace";
const ARASH_DATASET: &str = "arash2060/so101-generalist-pretrain-v1";
const PINNED_RETRIEVED: &str = "2026-12-02T02:28:25Z";

// The pinned public values issue #20 commits: the Menagerie
// robotstudio_so101 SimulationAsset — a robot description (MJCF) whose
// README and directory LICENSE state Apache License 2.0 — describing the
// SO-ARM100 Robot already committed. Its Overview-linked and derivation
// source commits are separate properties, both asserted by that README.
const ASSET_ID: &str = "robotstudio_so101";
const ASSET_LABEL: &str = "The Robot Studio SO101 Description (MJCF)";
const ASSET_RETRIEVED: &str = "2026-12-02T10:02:43Z";
const MENAGERIE_TREE_URL: &str = "https://github.com/google-deepmind/mujoco_menagerie/tree/79a68d43c43bf2a2b281495be4c0fe7759506db2/robotstudio_so101";
const MENAGERIE_README_URL: &str = "https://github.com/google-deepmind/mujoco_menagerie/blob/79a68d43c43bf2a2b281495be4c0fe7759506db2/robotstudio_so101/README.md";

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn fixture_path() -> String {
    format!("{}/fixtures/snapshot.json", env!("CARGO_MANIFEST_DIR"))
}

fn schema_path() -> String {
    format!("{}/schema.json", env!("CARGO_MANIFEST_DIR"))
}

// Unique per-test tags plus the process id keep parallel tests inside one
// `cargo test` run, and concurrent `cargo test` runs, from colliding in the
// shared temp directory.
fn temp_path(tag: &str) -> String {
    format!(
        "{}/priora-emit-{}-{tag}.json",
        std::env::temp_dir().display(),
        std::process::id()
    )
}

// Emit the committed fixture once and return the path of the emitted file.
fn emitted_fixture(tag: &str) -> String {
    let fixture = fixture_path();
    let out = temp_path(tag);
    run(&args(&["emit", fixture.as_str(), out.as_str()]))
        .expect("emit of the committed fixture should succeed");
    out
}

fn listing() -> String {
    let path = fixture_path();
    run(&args(&["list", path.as_str()])).expect("committed fixture should list")
}

// Build a mutated snapshot from the committed fixture so the check tests
// also notice fixture drift. No mutations are written to disk.
fn mutated_fixture(replacements: &[(&str, &str)]) -> String {
    let mut text =
        fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
    for (from, to) in replacements {
        assert!(
            text.contains(from),
            "committed fixture must contain '{from}'"
        );
        text = text.replace(from, to);
    }
    text
}

fn check_snapshot_texts(snapshot: &str) -> Result<String, String> {
    let schema = fs::read_to_string(schema_path()).expect("committed schema should be readable");
    check_texts(snapshot, &schema)
}

// The committed fixture, parsed once for a test that pins its facts.
fn committed_doc() -> Json {
    let raw = fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
    Parser::new(&raw)
        .parse()
        .expect("committed fixture should be valid JSON")
}

// How many committed nodes record a license; the listing must print
// exactly that many `license:` lines, neither more nor fewer.
fn committed_license_count() -> usize {
    committed_doc()
        .get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes array")
        .iter()
        .filter(|node| node.get("license").is_some())
        .count()
}

#[test]
fn help_prints_usage() {
    let output = run(&args(&["--help"])).expect("--help should succeed");
    assert!(output.contains("Usage: priora"), "{output}");
    assert!(output.contains("priora list"), "{output}");
    assert!(output.contains("priora check"), "{output}");
    assert!(output.contains("priora emit"), "{output}");
    assert!(output.contains("priora rebuild"), "{output}");
    assert!(output.contains("priora traverse"), "{output}");
    // Help wins over the rebuild arity check too.
    let output =
        run(&args(&["rebuild", "--help"])).expect("rebuild --help should print usage and succeed");
    assert_eq!(output, usage_text());
}

#[test]
fn short_help_prints_usage() {
    let output = run(&args(&["-h"])).expect("-h should succeed");
    assert_eq!(output, usage_text());
}

#[test]
fn no_args_prints_usage() {
    assert_eq!(run(&[]).expect("no args should succeed"), usage_text());
}

#[test]
fn version_prints_version() {
    let output = run(&args(&["--version"])).expect("--version should succeed");
    assert!(output.contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn unknown_argument_is_an_error() {
    let error = run(&args(&["--unknown"])).expect_err("unknown arg should fail");
    assert!(error.contains("unexpected argument"));
    assert!(error.contains("Usage:"));
}

#[test]
fn listing_shows_the_committed_nodes_and_edges() {
    let output = listing();
    let expected = format!(
        "Nodes:\n  [{SVLA_DATASET}] lerobot/svla_so101_pickplace dataset\n    kind: Dataset\n    \
         source_url: {REPO_URL}\n    retrieved_at: {RETRIEVED}\n    license: Apache-2.0\n    \
         license_raw: apache-2.0\n    \
         info_json_url: {INFO_URL}\n    codebase_version: v3.0\n  [SO-101] {ROBOT_LABEL}\n    \
         kind: Robot\n    source_url: {ROBOT_URL}\n    retrieved_at: {PINNED_RETRIEVED}\n    \
         license: Apache-2.0\n    license_raw: Apache-2.0\n  [{ARASH_DATASET}] arash2060/so101-generalist-pretrain-v1 dataset\n    \
         kind: Dataset\n    source_url: {DATASET2_URL}\n    retrieved_at: {PINNED_RETRIEVED}\n    \
         license: Apache-2.0\n    license_raw: apache-2.0\n    info_json_url: {DATASET2_INFO_URL}\n    \
         codebase_version: v3.0\n  [{ASSET_ID}] {ASSET_LABEL}\n    kind: SimulationAsset\n    \
         source_url: {MENAGERIE_TREE_URL}\n    retrieved_at: {ASSET_RETRIEVED}\n    \
         license: Apache-2.0\n    license_raw: Apache-2.0\n    format: MJCF\n    describes_evidence_kind: stated_in_prose\n    \
         describes_asserting_source: {MENAGERIE_README_URL}\n    overview_commit: {OVERVIEW_SHA}\n    \
         overview_commit_asserting_source: {MENAGERIE_README_URL}\n    \
         upstream_commit: {DERIVATION_SHA}\n    \
         upstream_commit_asserting_source: {MENAGERIE_README_URL}\nEdges:\n  \
         [{ARASH_DATASET}] --uses--> [SO-101]\n    \
         asserting_source: {DATASET2_INFO_URL}\n  [{ASSET_ID}] --describes--> [SO-101]\n    \
         asserting_source: {MENAGERIE_README_URL}\n{}",
        committed_conflicts_block()
    );
    assert_eq!(output, expected);
}

#[test]
fn listing_shows_conflict_and_both_source_urls() {
    let output = listing();
    assert!(output.contains("Conflicts:"), "{output}");
    assert!(
        output.contains("robot type of lerobot/svla_so101_pickplace"),
        "{output}"
    );
    assert!(
        output.contains("SO-101 (repository name implies SO-101)"),
        "{output}"
    );
    assert!(
        output.contains("so100_follower (meta/info.json declares robot_type so100_follower)"),
        "{output}"
    );
    assert!(output.contains(REPO_URL), "{output}");
    assert!(output.contains(INFO_URL), "{output}");
}

#[test]
fn listing_marks_the_dataset_conflict_resolved_without_a_winner() {
    let output = listing();
    assert!(output.contains("status: resolved"), "{output}");
    assert!(!output.to_ascii_lowercase().contains("winner"), "{output}");
}

#[test]
fn license_is_listed_only_when_the_source_states_one() {
    let output = listing();
    // Licenses, each stated by its recorded source: the two dataset
    // cards say apache-2.0, the SO-ARM100 repository's LICENSE file at
    // the pinned commit is the Apache License 2.0, and the Menagerie
    // model README states Apache License 2.0 for its MJCF description.
    // The count comes from the parsed snapshot, so a node whose source
    // states no license never breaks the listing contract.
    assert!(output.contains("license: Apache-2.0"), "{output}");
    assert!(output.contains("license_raw: apache-2.0"), "{output}");
    assert!(output.contains("license_raw: Apache-2.0"), "{output}");
    assert_eq!(
        output.matches("license:").count(),
        committed_license_count(),
        "{output}"
    );
    assert!(
        !output.to_ascii_lowercase().contains("unspecified"),
        "{output}"
    );
}

#[test]
fn committed_fixture_pins_the_committed_nodes_edges_and_their_order() {
    // The committed facts issues #19 and #20 pin: node order 1, SO-101,
    // 2, robotstudio_so101; the SO-ARM100 Robot whose source states its
    // license; the arash2060 dataset that `uses` it; the Menagerie
    // SimulationAsset whose README asserts it `describes` the same
    // Robot; edge order `uses` then `describes`; the resolved
    // dataset-robot-type conflict; and no other node, edge, or conflict.
    let doc = committed_doc();
    let nodes = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes array");
    let ids: Vec<&str> = nodes
        .iter()
        .map(|node| text(node, "id", "node").expect("node id"))
        .collect();
    assert_eq!(
        ids,
        [SVLA_DATASET, "SO-101", ARASH_DATASET, ASSET_ID],
        "node order is part of the committed bytes"
    );

    let first = &nodes[0];
    assert_eq!(text(first, "kind", "node").expect("kind"), "Dataset");
    assert_eq!(
        text(first, "source_url", "node").expect("source_url"),
        REPO_URL
    );
    assert_eq!(
        text(first, "retrieved_at", "node").expect("retrieved_at"),
        RETRIEVED
    );
    assert_eq!(
        text(first, "info_json_url", "node").expect("info_json_url"),
        INFO_URL
    );
    assert_eq!(
        text(first, "codebase_version", "node").expect("codebase_version"),
        "v3.0"
    );

    let robot = &nodes[1];
    assert_eq!(text(robot, "kind", "node").expect("kind"), "Robot");
    assert_eq!(text(robot, "label", "node").expect("label"), ROBOT_LABEL);
    assert_eq!(
        text(robot, "source_url", "node").expect("source_url"),
        ROBOT_URL
    );
    assert_eq!(
        text(robot, "retrieved_at", "node").expect("retrieved_at"),
        PINNED_RETRIEVED
    );
    // The license is recorded because the source states one; nothing is
    // invented for nodes whose source states none.
    assert_eq!(
        text(robot, "license", "node").expect("license"),
        "Apache-2.0"
    );

    let second = &nodes[2];
    assert_eq!(text(second, "kind", "node").expect("kind"), "Dataset");
    assert_eq!(
        text(second, "label", "node").expect("label"),
        "arash2060/so101-generalist-pretrain-v1 dataset"
    );
    assert_eq!(
        text(second, "source_url", "node").expect("source_url"),
        DATASET2_URL
    );
    assert_eq!(
        text(second, "retrieved_at", "node").expect("retrieved_at"),
        PINNED_RETRIEVED
    );
    assert_eq!(
        text(second, "license", "node").expect("license"),
        "Apache-2.0"
    );
    assert_eq!(
        text(second, "license_raw", "node").expect("license_raw"),
        "apache-2.0"
    );
    assert_eq!(
        text(second, "info_json_url", "node").expect("info_json_url"),
        DATASET2_INFO_URL
    );
    assert_eq!(
        text(second, "codebase_version", "node").expect("codebase_version"),
        "v3.0"
    );

    // The SimulationAsset the Menagerie tree page asserts: source URL,
    // retrieval time, the license and MJCF format its README states, and
    // the distinct Overview and derivation commits with their asserting
    // README. Only these properties; no videos, weights, or meshes.
    let asset = &nodes[3];
    assert_eq!(
        text(asset, "kind", "node").expect("kind"),
        "SimulationAsset"
    );
    assert_eq!(text(asset, "label", "node").expect("label"), ASSET_LABEL);
    assert_eq!(
        text(asset, "source_url", "node").expect("source_url"),
        MENAGERIE_TREE_URL
    );
    assert_eq!(
        text(asset, "retrieved_at", "node").expect("retrieved_at"),
        ASSET_RETRIEVED
    );
    assert_eq!(
        text(asset, "license", "node").expect("license"),
        "Apache-2.0"
    );
    assert_eq!(text(asset, "format", "node").expect("format"), "MJCF");
    assert_eq!(
        text(asset, "describes_evidence_kind", "node").expect("describes_evidence_kind"),
        ClaimEvidenceKind::StatedInProse.as_str()
    );
    assert_eq!(
        text(asset, "describes_asserting_source", "node").expect("describes_asserting_source"),
        MENAGERIE_README_URL
    );
    assert_eq!(
        text(asset, "overview_commit", "node").expect("overview_commit"),
        OVERVIEW_SHA
    );
    assert_eq!(
        text(asset, "overview_commit_asserting_source", "node")
            .expect("overview_commit_asserting_source"),
        MENAGERIE_README_URL
    );
    assert_eq!(
        text(asset, "upstream_commit", "node").expect("upstream_commit"),
        DERIVATION_SHA
    );
    assert_eq!(
        text(asset, "upstream_commit_asserting_source", "node")
            .expect("upstream_commit_asserting_source"),
        MENAGERIE_README_URL
    );

    // No node resolves the robot-type conflict by carrying a robot_type.
    for node in nodes {
        assert!(
            node.get("robot_type").is_none(),
            "the robot-type conflict must not be resolved by a property"
        );
    }

    // The committed edges, in order and exactly these: the arash2060
    // dataset's `uses` edge and the Menagerie asset's `describes` edge.
    // An edge that touched dataset "1" would fail this pin.
    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array");
    let edge_facts: Vec<(&str, &str, &str, &str)> = edges
        .iter()
        .map(|edge| {
            (
                text(edge, "from", "edge").expect("from"),
                text(edge, "to", "edge").expect("to"),
                text(edge, "relation", "edge").expect("relation"),
                text(edge, "asserting_source", "edge").expect("asserting_source"),
            )
        })
        .collect();
    assert_eq!(
        edge_facts,
        vec![
            (ARASH_DATASET, "SO-101", "uses", DATASET2_INFO_URL),
            (ASSET_ID, "SO-101", "describes", MENAGERIE_README_URL),
        ],
        "edge order and facts are part of the committed bytes"
    );

    // The only committed conflict is the dataset's robot type, resolved
    // in favour of its declared structured field.
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array");
    let conflict_ids: Vec<&str> = conflicts
        .iter()
        .map(|conflict| text(conflict, "id", "conflict").expect("conflict id"))
        .collect();
    assert_eq!(
        conflict_ids,
        ["dataset-robot-type"],
        "the resolved dataset conflict is the only committed conflict"
    );
}

#[test]
fn every_committed_edge_source_is_recorded_on_an_endpoint_node() {
    // An edge may assert only what one of its endpoint nodes records:
    // every asserting_source must be a source property of the edge's `from`
    // or `to` node, so no committed edge can cite a URL the snapshot lacks.
    let doc = committed_doc();
    let nodes = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes array");

    fn recorded_urls<'a>(nodes: &'a [Json], id: &str) -> Vec<&'a str> {
        let node = nodes
            .iter()
            .find(|node| {
                text(node, "id", "node")
                    .map(|found| found == id)
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| panic!("edge endpoint '{id}' must be a committed node"));
        ["source_url", "info_json_url", "describes_asserting_source"]
            .iter()
            .filter_map(|key| node.get(key).and_then(Json::as_str))
            .collect()
    }

    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array");
    assert!(
        !edges.is_empty(),
        "the committed fixture must assert at least one edge"
    );
    for edge in edges {
        let from = text(edge, "from", "edge").expect("from");
        let to = text(edge, "to", "edge").expect("to");
        let source = text(edge, "asserting_source", "edge").expect("asserting_source");
        let mut endpoints = recorded_urls(nodes, from);
        endpoints.extend(recorded_urls(nodes, to));
        assert!(
            endpoints.contains(&source),
            "edge '{from}'->'{to}' asserts '{source}', which no endpoint node records"
        );
    }
}

#[test]
fn no_committed_edge_touches_the_dataset_named_in_a_conflict_claim() {
    // A conflict claim is not an assertion: the dataset the committed
    // conflict names (node "1", by either claim URL) must carry no edge,
    // even though the conflict mentions SO-101. That a committed edge's
    // endpoints are Robot/Dataset/Model/SimulationAsset of the ontology
    // is `check`'s job, covered by the conformance test below.
    let doc = committed_doc();
    let nodes = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes array");
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array");

    let mut named: Vec<&str> = Vec::new();
    for conflict in conflicts {
        let claims = conflict
            .get("claims")
            .and_then(Json::as_arr)
            .expect("claims array");
        for claim in claims {
            let claim_url = text(claim, "source_url", "claim").expect("claim source_url");
            for node in nodes {
                let id = text(node, "id", "node").expect("node id");
                let mut recorded = ["source_url", "info_json_url"]
                    .iter()
                    .filter_map(|key| node.get(key).and_then(Json::as_str));
                if recorded.any(|url| url == claim_url) && !named.contains(&id) {
                    named.push(id);
                }
            }
        }
    }
    assert_eq!(
        named,
        [SVLA_DATASET],
        "only the svla dataset is named by a conflict claim"
    );

    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array");
    for edge in edges {
        let from = text(edge, "from", "edge").expect("from");
        let to = text(edge, "to", "edge").expect("to");
        assert!(
            !named.contains(&from),
            "a conflict claim names '{from}'; a name is not an assertion, so no edge may touch it"
        );
        assert!(
            !named.contains(&to),
            "a conflict claim names '{to}'; a name is not an assertion, so no edge may touch it"
        );
    }
}

#[test]
fn committed_dataset_conflict_is_resolved_with_both_claims() {
    let doc = committed_doc();
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array");
    let conflict = conflicts
        .iter()
        .find(|conflict| {
            text(conflict, "id", "conflict")
                .map(|id| id == "dataset-robot-type")
                .unwrap_or(false)
        })
        .expect("the dataset-robot-type conflict must stay committed");
    assert_eq!(
        text(conflict, "status", "conflict").expect("status"),
        "resolved"
    );
    assert_eq!(
        text(conflict, "resolution_rule", "conflict").expect("resolution_rule"),
        "declared_structured_field_over_inferred_from_name"
    );
    assert_eq!(
        text(conflict, "resolved_value", "conflict").expect("resolved_value"),
        "so100_follower (meta/info.json declares robot_type so100_follower)"
    );
    assert_eq!(
        text(conflict, "resolved_source_url", "conflict").expect("resolved_source_url"),
        INFO_URL
    );
    assert!(conflict.get("winner").is_none());
    let claims = conflict
        .get("claims")
        .and_then(Json::as_arr)
        .expect("claims array");
    assert_eq!(claims.len(), 2);
    let claim_urls: Vec<&str> = claims
        .iter()
        .map(|claim| text(claim, "source_url", "claim").expect("claim source_url"))
        .collect();
    assert!(
        claim_urls.contains(&REPO_URL),
        "the repository claim URL must stay: {claim_urls:?}"
    );
    assert!(
        claim_urls.contains(&INFO_URL),
        "the info.json claim URL must stay: {claim_urls:?}"
    );
    let evidence_kinds: Vec<&str> = claims
        .iter()
        .map(|claim| text(claim, "evidence_kind", "claim").expect("claim evidence_kind"))
        .collect();
    assert_eq!(
        evidence_kinds,
        ["inferred_from_name", "declared_structured_field"]
    );
    for claim in claims {
        assert!(
            claim.get("winner").is_none(),
            "no claim may be marked as the winner"
        );
    }
}

#[test]
fn menagerie_commit_roles_are_properties_not_a_conflict() {
    // The Overview link and MJCF derivation step 1 assert different facts.
    // Both keep the README as their asserting source, only the derivation
    // source is upstream, and their different SHAs create no conflict.
    let doc = committed_doc();
    let asset = node_with_id(&doc, ASSET_ID);
    for (property, expected) in [
        ("overview_commit", OVERVIEW_SHA),
        ("overview_commit_asserting_source", MENAGERIE_README_URL),
        ("upstream_commit", DERIVATION_SHA),
        ("upstream_commit_asserting_source", MENAGERIE_README_URL),
    ] {
        assert_eq!(
            text(asset, property, "node").expect("commit property"),
            expected
        );
    }
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array");
    assert!(
        !conflicts.iter().any(|conflict| {
            conflict.get("id").and_then(Json::as_str) == Some("menagerie-upstream-commit")
        }),
        "different commit roles are not competing upstream claims"
    );
}

#[test]
fn committed_fixture_conforms_to_the_committed_schema() {
    let fixture = fixture_path();
    let schema = schema_path();
    let output = run(&args(&["check", fixture.as_str(), schema.as_str()]))
        .expect("committed fixture should conform to the committed schema");
    assert!(output.contains("OK"), "{output}");
}

#[test]
fn dataset_without_license_still_conforms() {
    let snapshot = mutated_fixture(&[(
        ",\n      \"license\": \"Apache-2.0\",\n      \"license_raw\": \"apache-2.0\"",
        "",
    )]);
    let output =
        check_snapshot_texts(&snapshot).expect("a missing license must not fail the check");
    assert!(output.contains("OK"), "{output}");
}

#[test]
fn kind_file_is_not_a_schema_label() {
    let snapshot = mutated_fixture(&[("\"kind\": \"Dataset\"", "\"kind\": \"file\"")]);
    let error = check_snapshot_texts(&snapshot).expect_err("a 'file' kind must fail the check");
    assert!(error.contains("unknown kind 'file'"), "{error}");
}

#[test]
fn unknown_kind_fails_the_check() {
    let snapshot = mutated_fixture(&[("\"kind\": \"Dataset\"", "\"kind\": \"Foo\"")]);
    let error = check_snapshot_texts(&snapshot).expect_err("an unknown kind must fail the check");
    assert!(error.contains("unknown kind 'Foo'"), "{error}");
}

#[test]
fn unknown_property_fails_the_check() {
    let snapshot = mutated_fixture(&[(
        "\"codebase_version\": \"v3.0\"",
        "\"codebase_version\": \"v3.0\",\n      \"mystery\": \"value\"",
    )]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("an unknown property must fail the check");
    assert!(error.contains("unknown property 'mystery'"), "{error}");
}

#[test]
fn unknown_relationship_fails_the_check() {
    let snapshot = mutated_fixture(&[("\"relation\": \"uses\"", "\"relation\": \"contains\"")]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("an unknown relationship must fail the check");
    assert!(error.contains("unknown relation 'contains'"), "{error}");
}

#[test]
fn domain_and_range_mismatch_fails_the_check() {
    // The committed `uses` edge with its `from` end pointing at the Robot
    // instead of a Dataset: the relation's domain no longer holds.
    let snapshot = mutated_fixture(&[(
        "\"from\": \"arash2060/so101-generalist-pretrain-v1\"",
        "\"from\": \"SO-101\"",
    )]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("a domain/range mismatch must fail the check");
    assert!(
        error.contains("'from' endpoint 'SO-101' has kind 'Robot', expected 'Dataset'"),
        "{error}"
    );
}

// ---- `describes`: a SimulationAsset can be linked (issue #18) ----

// The committed fixture grown in memory into a `describes` snapshot: the
// committed nodes — the committed Robot SO-101 stays the describes
// endpoint — plus a synthetic SimulationAsset s1, and the committed
// edges plus the caller-supplied `edge`. Appending through a JSON parse
// rather than a string replace keeps the helper working now that the
// committed edges array is not empty. Like every mutated_fixture build
// this notices fixture drift and writes no new data file.
fn describes_snapshot(edge: &str) -> String {
    let raw = fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
    let mut doc: serde_json::Value =
        serde_json::from_str(&raw).expect("committed fixture should be valid JSON");
    let nodes = doc
        .get_mut("nodes")
        .and_then(serde_json::Value::as_array_mut)
        .expect("committed fixture should have a nodes array");
    nodes.push(serde_json::json!({
        "id": "s1",
        "label": "so101 pick-place scene (synthetic)",
        "kind": "SimulationAsset",
        "source_url": "https://example.com/assets/so101-scene",
        "retrieved_at": RETRIEVED,
        "format": "urdf",
    }));
    let edge: serde_json::Value =
        serde_json::from_str(edge).expect("the supplied edge should be valid JSON");
    let edges = doc
        .get_mut("edges")
        .and_then(serde_json::Value::as_array_mut)
        .expect("committed fixture should have an edges array");
    edges.push(edge);
    serde_json::to_string_pretty(&doc).expect("the grown snapshot should serialize")
}

#[test]
fn simulation_asset_describing_a_robot_conforms() {
    // The relationship issue #18 adds: a SimulationAsset linked to a
    // Robot by `describes` is schema-conformant end to end.
    let snapshot = describes_snapshot(
        "{\"from\": \"s1\", \"to\": \"SO-101\", \"relation\": \"describes\", \
         \"asserting_source\": \"https://example.com/claims/s1-describes-so101\"}",
    );
    let output = check_snapshot_texts(&snapshot)
        .expect("a SimulationAsset linked to a Robot with `describes` should conform");
    assert!(output.contains("OK"), "{output}");
    // The grown snapshot is the committed fixture plus one synthetic node
    // and one supplied edge, so the check counts follow from it.
    let doc = committed_doc();
    let nodes = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes array")
        .len();
    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array")
        .len();
    let expected_counts = format!("nodes: {}, edges: {}", nodes + 1, edges + 1);
    assert!(output.contains(&expected_counts), "{output}");
}

#[test]
fn describes_in_the_reverse_direction_fails_the_check() {
    // `describes` runs SimulationAsset -> Robot only, so the reversed
    // edge fails with the endpoint-kind message on both endpoints.
    let snapshot = describes_snapshot(
        "{\"from\": \"SO-101\", \"to\": \"s1\", \"relation\": \"describes\", \
         \"asserting_source\": \"https://example.com/claims/so101-described-by-s1\"}",
    );
    let error = check_snapshot_texts(&snapshot)
        .expect_err("a Robot -> SimulationAsset `describes` edge must fail the check");
    assert!(
        error.contains("'from' endpoint 'SO-101' has kind 'Robot', expected 'SimulationAsset'"),
        "{error}"
    );
    assert!(
        error.contains("'to' endpoint 's1' has kind 'SimulationAsset', expected 'Robot'"),
        "{error}"
    );
}

#[test]
fn describes_from_a_dataset_fails_the_check() {
    // The from-class of `describes` is SimulationAsset, so the committed
    // Dataset node cannot use it even with a Robot on the to side.
    let snapshot = describes_snapshot(&format!(
        "{{\"from\": \"{SVLA_DATASET}\", \"to\": \"SO-101\", \"relation\": \"describes\", \
             \"asserting_source\": \"https://example.com/claims/svla-describes-so101\"}}"
    ));
    let error = check_snapshot_texts(&snapshot)
        .expect_err("a Dataset -> Robot `describes` edge must fail the check");
    assert!(
        error.contains(&format!(
            "'from' endpoint '{SVLA_DATASET}' has kind 'Dataset', expected 'SimulationAsset'"
        )),
        "{error}"
    );
}

#[test]
fn a_relation_name_near_describes_is_still_unknown() {
    // Adding `describes` opens exactly one name: a near miss still fails
    // as an unknown relation, so the check did not grow looser.
    let snapshot = describes_snapshot(
        "{\"from\": \"s1\", \"to\": \"SO-101\", \"relation\": \"described_by\", \
         \"asserting_source\": \"https://example.com/claims/s1-describes-so101\"}",
    );
    let error = check_snapshot_texts(&snapshot)
        .expect_err("a relation name other than `describes` must fail the check");
    assert!(error.contains("unknown relation 'described_by'"), "{error}");
}

#[test]
fn datatype_mismatch_fails_the_check() {
    let snapshot = mutated_fixture(&[(
        "\"retrieved_at\": \"2026-12-01T10:38:30Z\"",
        "\"retrieved_at\": \"2026-12-01\"",
    )]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("a malformed datetime must fail the check");
    assert!(
        error.contains("property 'retrieved_at' must be a datetime"),
        "{error}"
    );

    let snapshot = mutated_fixture(&[(
        "\"source_url\": \"https://huggingface.co/datasets/lerobot/svla_so101_pickplace\",",
        "\"source_url\": \"ftp://huggingface.co/datasets/lerobot/svla_so101_pickplace\",",
    )]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("a non-http source_url must fail the check");
    assert!(
        error.contains("property 'source_url' must be an iri"),
        "{error}"
    );
}

#[test]
fn dangling_edge_endpoint_fails_the_check() {
    let snapshot = mutated_fixture(&[("\"to\": \"SO-101\"", "\"to\": \"9\"")]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("a dangling endpoint must fail the check");
    assert!(error.contains("'to' endpoint '9' not found"), "{error}");
}

#[test]
fn unknown_top_level_key_fails_the_check() {
    let snapshot = mutated_fixture(&[("\"conflicts\": [", "\"extra\": true,\n  \"conflicts\": [")]);
    let error =
        check_snapshot_texts(&snapshot).expect_err("an unknown top-level key must fail the check");
    assert!(error.contains("unknown top-level key 'extra'"), "{error}");
}

#[test]
fn missing_schema_file_is_an_error() {
    let fixture = fixture_path();
    let error = run(&args(&[
        "check",
        fixture.as_str(),
        "schema/does-not-exist.json",
    ]))
    .expect_err("a missing schema file must fail");
    assert!(error.contains("cannot read schema"), "{error}");
}

#[test]
fn missing_fixture_is_an_error() {
    let error = run(&args(&["list", "fixtures/does-not-exist.json"]))
        .expect_err("missing fixture should fail");
    assert!(error.contains("cannot read fixture"), "{error}");
}

#[test]
fn check_without_two_paths_is_an_error() {
    let error = run(&args(&["check"])).expect_err("check without paths should fail");
    assert!(error.contains("needs exactly two local paths"), "{error}");
}

#[test]
fn two_emits_of_the_committed_fixture_are_byte_identical() {
    let fixture = fixture_path();
    let first = temp_path("twice-first");
    let second = temp_path("twice-second");

    run(&args(&["emit", fixture.as_str(), first.as_str()])).expect("the first emit should succeed");
    run(&args(&["emit", fixture.as_str(), second.as_str()]))
        .expect("the second emit should succeed");
    let first_bytes = fs::read(&first).expect("the first emitted file should be readable");
    let second_bytes = fs::read(&second).expect("the second emitted file should be readable");
    assert!(
        !first_bytes.is_empty(),
        "emit must write the snapshot out, not an empty file"
    );
    assert_eq!(
        first_bytes, second_bytes,
        "two emits of the same input must be byte-identical"
    );

    // The bytes on disk must come from the serializer, so a fresh
    // serialization of the same parse is compared against them directly.
    let raw = fs::read_to_string(&fixture).expect("committed fixture should be readable");
    let doc = Parser::new(&raw)
        .parse()
        .expect("committed fixture should be valid JSON");
    assert_eq!(
        first_bytes.as_slice(),
        serialize_snapshot(&doc).as_bytes(),
        "the emitted file must equal a fresh serialization of the same parse"
    );

    let _ = fs::remove_file(&first);
    let _ = fs::remove_file(&second);
}

#[test]
fn emit_of_the_committed_fixture_is_byte_identical_to_the_committed_file() {
    let emitted = emitted_fixture("identity");
    let emitted_bytes = fs::read(&emitted).expect("emitted file should be readable");
    let fixture_bytes = fs::read(fixture_path()).expect("committed fixture should be readable");
    assert_eq!(
        emitted_bytes, fixture_bytes,
        "emit of the committed fixture must reproduce the committed bytes exactly"
    );
    let _ = fs::remove_file(&emitted);
}

#[test]
fn emitted_snapshot_passes_check_against_the_committed_schema() {
    let emitted = emitted_fixture("check");
    let schema = schema_path();
    let output = run(&args(&["check", emitted.as_str(), schema.as_str()]))
        .expect("the emitted snapshot should conform to the committed schema");
    assert!(output.contains("OK"), "{output}");
    let _ = fs::remove_file(&emitted);
}

#[test]
fn listing_the_emitted_snapshot_keeps_the_committed_facts() {
    let emitted = emitted_fixture("listing");
    let output = run(&args(&["list", emitted.as_str()]))
        .expect("the emitted snapshot should list like the committed fixture");

    assert_eq!(
        output,
        listing(),
        "the emitted snapshot must list exactly like the committed fixture"
    );
    assert!(output.contains("kind: Dataset"), "{output}");
    assert!(output.contains("kind: Robot"), "{output}");
    assert!(output.contains("kind: SimulationAsset"), "{output}");
    assert!(
        output.contains(&format!("  [{ARASH_DATASET}] --uses--> [SO-101]")),
        "{output}"
    );
    assert!(
        output.contains(&format!("    asserting_source: {DATASET2_INFO_URL}\n")),
        "{output}"
    );
    assert!(
        output.contains(&format!("  [{ASSET_ID}] --describes--> [SO-101]")),
        "{output}"
    );
    assert!(
        output.contains(&format!("    asserting_source: {MENAGERIE_README_URL}\n")),
        "{output}"
    );
    assert!(output.contains("status: resolved"), "{output}");
    assert!(output.contains(REPO_URL), "{output}");
    assert!(output.contains(INFO_URL), "{output}");
    assert_eq!(
        output.matches("license:").count(),
        committed_license_count(),
        "{output}"
    );
    assert!(!output.to_ascii_lowercase().contains("winner"), "{output}");
    assert!(
        !output.to_ascii_lowercase().contains("unspecified"),
        "{output}"
    );
    let _ = fs::remove_file(&emitted);
}

#[test]
fn emit_without_two_paths_is_an_error() {
    let error = run(&args(&["emit"])).expect_err("emit with no paths should fail");
    assert!(error.contains("needs exactly two local paths"), "{error}");
    assert!(error.contains("Usage:"), "{error}");

    let error = run(&args(&["emit", "snapshot.json"])).expect_err("emit with one path should fail");
    assert!(error.contains("needs exactly two local paths"), "{error}");

    let error = run(&args(&["emit", "a.json", "b.json", "c.json"]))
        .expect_err("emit with three paths should fail");
    assert!(error.contains("needs exactly two local paths"), "{error}");
}

#[test]
fn emit_with_a_missing_input_is_an_error() {
    let out = temp_path("missing-input");
    let error = run(&args(&[
        "emit",
        "fixtures/does-not-exist.json",
        out.as_str(),
    ]))
    .expect_err("emit with a missing input should fail");
    assert!(error.contains("cannot read snapshot"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed emit must not create the output file"
    );
}

#[test]
fn emit_with_invalid_json_is_an_error() {
    let bad = temp_path("invalid-input");
    fs::write(&bad, "{\"nodes\": [").expect("the temp input should be writable");
    let out = temp_path("invalid-output");
    let error = run(&args(&["emit", bad.as_str(), out.as_str()]))
        .expect_err("emit with invalid JSON should fail");
    assert!(error.contains("invalid snapshot"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed emit must not create the output file"
    );
    let _ = fs::remove_file(&bad);
}

#[test]
fn emit_into_a_missing_directory_is_an_error() {
    let fixture = fixture_path();
    let out = format!(
        "{}/priora-emit-{}-no-such-dir/out.json",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let error = run(&args(&["emit", fixture.as_str(), out.as_str()]))
        .expect_err("emit into a missing directory should fail");
    assert!(error.contains("cannot write snapshot"), "{error}");
}

// ---- rebuild: the snapshot from pinned metadata (issue #21) ----

// The Overview-linked and derivation source commits the pinned Menagerie
// README cites; the rebuild must read both out of its text, never assume them.
const OVERVIEW_SHA: &str = "608122e9ac330a753735f2e18aee73338e9ac407";
const DERIVATION_SHA: &str = "aec17bbc256d1a7342d53aaa4950595d4c30b40d";

// The committed pins: the manifest plus the pinned card, info.json,
// README, and LICENSE files the snapshot's recorded values came from.
fn pins_dir() -> String {
    format!("{}/fixtures/pins", env!("CARGO_MANIFEST_DIR"))
}

// Every file under a directory, relative path to bytes, for before and
// after equality checks that a rebuild never writes its own inputs.
fn dir_bytes(dir: &str) -> Vec<(String, Vec<u8>)> {
    fn walk(dir: &std::path::Path, prefix: &str, files: &mut Vec<(String, Vec<u8>)>) {
        for entry in fs::read_dir(dir).expect("the directory should be readable") {
            let entry = entry.expect("a directory entry should be readable");
            let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
            let path = entry.path();
            if path.is_dir() {
                walk(&path, &name, files);
            } else {
                files.push((
                    name.clone(),
                    fs::read(&path).expect("a file should be readable"),
                ));
            }
        }
    }
    let mut files = Vec::new();
    walk(std::path::Path::new(dir), "", &mut files);
    files.sort();
    files
}

// The committed pins copied into a fresh temp directory, so a test can
// mutate one pinned file and prove the rebuild reads its inputs. The
// committed pin under fixtures/pins/ is never written, so it stays
// byte-for-byte identical throughout — which is also why the tests can
// run in parallel threads.
fn copied_pins(tag: &str) -> String {
    let to = format!(
        "{}/priora-pins-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
        fs::create_dir_all(to).expect("the temp pins directory should be creatable");
        for entry in fs::read_dir(from).expect("the pins directory should be readable") {
            let entry = entry.expect("a pins entry should be readable");
            let target = to.join(entry.file_name());
            let is_dir = entry
                .file_type()
                .expect("a pins entry type should be readable")
                .is_dir();
            if is_dir {
                copy_dir(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), &target).expect("a pinned file should be copyable");
            }
        }
    }
    copy_dir(std::path::Path::new(&pins_dir()), std::path::Path::new(&to));
    to
}

// Rebuild the committed pins to a fresh temp file and return its path.
fn rebuilt_snapshot(tag: &str) -> String {
    let pins = pins_dir();
    let out = temp_path(tag);
    run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect("rebuild of the committed pins should succeed");
    out
}

// A JSON file on disk, parsed once, so tests pin facts by id instead of
// string-matching the file's shape.
fn parsed_file(path: &str) -> Json {
    let raw = fs::read_to_string(path).expect("the file should be readable");
    Parser::new(&raw)
        .parse()
        .expect("the file should be valid JSON")
}

// The node carrying this id in a parsed snapshot document.
fn node_with_id<'a>(doc: &'a Json, id: &str) -> &'a Json {
    doc.get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes array")
        .iter()
        .find(|node| node.get("id").and_then(Json::as_str) == Some(id))
        .unwrap_or_else(|| panic!("node '{id}' must be in the snapshot"))
}

#[test]
fn two_rebuilds_from_the_committed_pins_are_byte_identical() {
    let pins = pins_dir();
    let first = temp_path("rebuild-twice-first");
    let second = temp_path("rebuild-twice-second");

    run(&args(&["rebuild", pins.as_str(), first.as_str()]))
        .expect("the first rebuild should succeed");
    run(&args(&["rebuild", pins.as_str(), second.as_str()]))
        .expect("the second rebuild should succeed");
    let first_bytes = fs::read(&first).expect("the first rebuild should be readable");
    let second_bytes = fs::read(&second).expect("the second rebuild should be readable");
    assert!(
        !first_bytes.is_empty(),
        "rebuild must write the snapshot out, not an empty file"
    );
    assert_eq!(
        first_bytes, second_bytes,
        "two rebuilds from the same pins must be byte-identical"
    );

    let _ = fs::remove_file(&first);
    let _ = fs::remove_file(&second);
}

#[test]
fn rebuild_from_the_committed_pins_is_byte_identical_to_the_committed_snapshot() {
    // The committed snapshot stops being only hand-maintained the
    // moment the pinned public metadata it claims to represent rebuilds
    // it exactly, trailing newline included — and a rebuild never
    // writes the pins it read.
    let pins_before = dir_bytes(&pins_dir());
    let out = rebuilt_snapshot("committed");
    let rebuilt = fs::read(&out).expect("the rebuilt snapshot should be readable");
    let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
    assert_eq!(
        rebuilt, committed,
        "rebuild from the committed pins must reproduce the committed bytes exactly"
    );
    assert_eq!(
        dir_bytes(&pins_dir()),
        pins_before,
        "rebuild must not overwrite the pins it reads"
    );
    let _ = fs::remove_file(&out);
}

#[test]
fn the_rebuilt_snapshot_passes_check_against_the_committed_schema() {
    let out = rebuilt_snapshot("check");
    let schema = schema_path();
    let output = run(&args(&["check", out.as_str(), schema.as_str()]))
        .expect("the rebuilt snapshot should conform to the committed schema");
    assert!(output.contains("OK"), "{output}");
    // The counts come from the parsed committed snapshot, not from here.
    let doc = committed_doc();
    let nodes = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes array")
        .len();
    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array")
        .len();
    assert!(
        output.contains(&format!("nodes: {nodes}, edges: {edges}")),
        "{output}"
    );
    let _ = fs::remove_file(&out);
}

#[test]
fn list_emit_and_traverse_on_the_rebuilt_snapshot_succeed() {
    let out = rebuilt_snapshot("reads");
    let listed =
        run(&args(&["list", out.as_str()])).expect("list on the rebuilt snapshot should succeed");
    assert_eq!(
        listed,
        listing(),
        "the rebuilt snapshot must list exactly like the committed fixture"
    );

    let emitted = temp_path("rebuild-reads-emit");
    run(&args(&["emit", out.as_str(), emitted.as_str()]))
        .expect("emit on the rebuilt snapshot should succeed");
    assert_eq!(
        fs::read(&emitted).expect("the emitted file should be readable"),
        fs::read(&out).expect("the rebuilt snapshot should be readable"),
        "emit of the rebuilt snapshot must reproduce its bytes"
    );

    let walked = run(&args(&["traverse", out.as_str(), "SO-101"]))
        .expect("traverse from SO-101 on the rebuilt snapshot should succeed");
    let committed_walk = run(&args(&["traverse", fixture_path().as_str(), "SO-101"]))
        .expect("traverse from SO-101 on the committed fixture should succeed");
    assert_eq!(
        walked, committed_walk,
        "the rebuilt snapshot must walk exactly like the committed fixture"
    );

    let _ = fs::remove_file(&out);
    let _ = fs::remove_file(&emitted);
}

#[test]
fn rebuild_without_two_arguments_is_an_error() {
    let error = run(&args(&["rebuild"])).expect_err("rebuild with no arguments should fail");
    assert!(error.contains("needs exactly two arguments"), "{error}");
    assert!(error.contains("Usage:"), "{error}");

    let error = run(&args(&["rebuild", "fixtures/pins"]))
        .expect_err("rebuild with one argument should fail");
    assert!(error.contains("needs exactly two arguments"), "{error}");

    let error = run(&args(&["rebuild", "a", "b.json", "c.json"]))
        .expect_err("rebuild with three arguments should fail");
    assert!(error.contains("needs exactly two arguments"), "{error}");
}

#[test]
fn a_failed_rebuild_is_an_error_that_creates_no_output_file() {
    // Every failure mode — a missing pins directory, a pins directory
    // with no manifest, a manifest listing a file the directory does not
    // carry, and invalid JSON in the manifest or a pinned info.json —
    // must be an error, and none may leave an output file behind.
    let out = temp_path("rebuild-missing-dir");
    let error = run(&args(&["rebuild", "fixtures/does-not-exist", out.as_str()]))
        .expect_err("a missing pins directory must fail the rebuild");
    assert!(error.contains("cannot read pins manifest"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed rebuild must not create the output file"
    );

    let empty = format!(
        "{}/priora-pins-{}-empty",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fs::create_dir_all(&empty).expect("the empty pins directory should be creatable");
    let out = temp_path("rebuild-no-manifest");
    let error = run(&args(&["rebuild", empty.as_str(), out.as_str()]))
        .expect_err("a pins directory with no manifest must fail the rebuild");
    assert!(error.contains("cannot read pins manifest"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed rebuild must not create the output file"
    );
    let _ = fs::remove_dir_all(&empty);

    let pins = copied_pins("missing-pin");
    fs::remove_file(format!("{pins}/so101-generalist-pretrain-v1/info.json"))
        .expect("the copied pin should be removable");
    let out = temp_path("rebuild-missing-pin");
    let error = run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect_err("a manifest listing a missing file must fail the rebuild");
    assert!(error.contains("cannot read pinned file"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed rebuild must not create the output file"
    );
    let _ = fs::remove_dir_all(&pins);

    let pins = copied_pins("invalid-manifest");
    fs::write(format!("{pins}/manifest.json"), "{\"nodes\": [")
        .expect("the copied manifest should be writable");
    let out = temp_path("rebuild-invalid-manifest");
    let error = run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect_err("invalid manifest JSON must fail the rebuild");
    assert!(error.contains("invalid pins manifest"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed rebuild must not create the output file"
    );
    let _ = fs::remove_dir_all(&pins);

    let pins = copied_pins("invalid-info");
    fs::write(
        format!("{pins}/so101-generalist-pretrain-v1/info.json"),
        "{\"codebase_version\": ",
    )
    .expect("the copied info.json should be writable");
    let out = temp_path("rebuild-invalid-info");
    let error = run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect_err("invalid pinned info.json must fail the rebuild");
    assert!(error.contains("invalid pinned info.json"), "{error}");
    assert!(
        !std::path::Path::new(&out).exists(),
        "a failed rebuild must not create the output file"
    );
    let _ = fs::remove_dir_all(&pins);
}

#[test]
fn a_mutated_codebase_version_changes_the_rebuild() {
    // The recorded codebase_version must be the pinned info.json's own
    // value: changing it in a copy of the pins must change the rebuild,
    // and the rebuilt node must carry the mutated value.
    let pins = copied_pins("mutant-codebase");
    let info = format!("{pins}/so101-generalist-pretrain-v1/info.json");
    let raw = fs::read_to_string(&info).expect("the pinned info.json copy should be readable");
    assert!(
        raw.contains("\"codebase_version\": \"v3.0\""),
        "the pinned info.json must state the committed codebase_version"
    );
    fs::write(
        &info,
        raw.replace(
            "\"codebase_version\": \"v3.0\"",
            "\"codebase_version\": \"v2.1.0\"",
        ),
    )
    .expect("the mutated info.json copy should be writable");

    let out = temp_path("rebuild-mutant-codebase");
    run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect("the mutated rebuild should still succeed");
    let rebuilt = fs::read(&out).expect("the mutated rebuild should be readable");
    let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
    assert_ne!(
        rebuilt, committed,
        "a changed pinned codebase_version must change the rebuild; equal bytes would mean the value was hardcoded"
    );
    let doc = parsed_file(&out);
    assert_eq!(
        text(
            node_with_id(&doc, ARASH_DATASET),
            "codebase_version",
            "node"
        )
        .expect("codebase_version"),
        "v2.1.0"
    );
    let _ = fs::remove_dir_all(&pins);
    let _ = fs::remove_file(&out);
}

#[test]
fn a_mutated_robot_type_loses_the_uses_edge() {
    // The `uses` edge is the pinned info.json's own assertion: changing
    // dataset 2's robot_type to so100_follower must lose that edge, and
    // no replacement edge may appear for the dataset.
    let pins = copied_pins("mutant-robot-type");
    let info = format!("{pins}/so101-generalist-pretrain-v1/info.json");
    let raw = fs::read_to_string(&info).expect("the pinned info.json copy should be readable");
    assert!(
        raw.contains("\"robot_type\": \"so101_follower\""),
        "the pinned info.json must declare the committed robot_type"
    );
    fs::write(
        &info,
        raw.replace(
            "\"robot_type\": \"so101_follower\"",
            "\"robot_type\": \"so100_follower\"",
        ),
    )
    .expect("the mutated info.json copy should be writable");

    let out = temp_path("rebuild-mutant-robot-type");
    run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect("the mutated rebuild should still succeed");
    let rebuilt = fs::read(&out).expect("the mutated rebuild should be readable");
    let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
    assert_ne!(
        rebuilt, committed,
        "a changed pinned robot_type must change the rebuild; equal bytes would mean the edge was hardcoded"
    );
    let doc = parsed_file(&out);
    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array");
    for edge in edges {
        let from = text(edge, "from", "edge").expect("from");
        let to = text(edge, "to", "edge").expect("to");
        assert!(
            from != ARASH_DATASET && to != ARASH_DATASET,
            "the uses edge from the arash dataset must disappear, and no replacement edge may touch it"
        );
    }
    let _ = fs::remove_dir_all(&pins);
    let _ = fs::remove_file(&out);
}

#[test]
fn a_mutated_overview_sha_changes_only_the_overview_commit() {
    // Both commit properties must be read out of the pinned README:
    // changing the Overview link's SHA in a copy changes only that
    // property, with the derivation source and its upstream role untouched.
    let pins = copied_pins("mutant-sha");
    let readme = format!("{pins}/robotstudio_so101/README.md");
    let raw = fs::read_to_string(&readme).expect("the pinned README copy should be readable");
    assert!(
        raw.contains(OVERVIEW_SHA),
        "the pinned README must cite the committed Overview commit"
    );
    let mutated = "0123456789abcdef0123456789abcdef01234567";
    fs::write(&readme, raw.replace(OVERVIEW_SHA, mutated))
        .expect("the mutated README copy should be writable");

    let out = temp_path("rebuild-mutant-sha");
    run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect("the mutated rebuild should still succeed");
    let rebuilt = fs::read(&out).expect("the mutated rebuild should be readable");
    let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
    assert_ne!(
        rebuilt, committed,
        "a changed pinned upstream SHA must change the rebuild; equal bytes would mean the SHA was hardcoded"
    );
    let doc = parsed_file(&out);
    let asset = node_with_id(&doc, ASSET_ID);
    assert_eq!(
        text(asset, "overview_commit", "node").expect("overview_commit"),
        mutated
    );
    assert_eq!(
        text(asset, "upstream_commit", "node").expect("upstream_commit"),
        DERIVATION_SHA
    );
    assert!(
        !doc.get("conflicts")
            .and_then(Json::as_arr)
            .expect("conflicts array")
            .iter()
            .any(|conflict| conflict.get("id").and_then(Json::as_str)
                == Some("menagerie-upstream-commit")),
        "changing only the Overview-linked commit cannot create an upstream conflict"
    );
    let _ = fs::remove_dir_all(&pins);
    let _ = fs::remove_file(&out);
}

// ---- traverse: the Relate walk (issue #8) ----

// The committed fixture's conflict, exactly as `list` prints it; the walk
// answers must keep this block byte-identical, including its resolved status.
fn committed_conflicts_block() -> String {
    let mut lines = vec![
        "Conflicts:".to_owned(),
        "  [dataset-robot-type] robot type of lerobot/svla_so101_pickplace".to_owned(),
        "    status: resolved".to_owned(),
        "    resolution_rule: declared_structured_field_over_inferred_from_name".to_owned(),
        "    resolved_value: so100_follower (meta/info.json declares robot_type so100_follower)"
            .to_owned(),
        format!("    resolved_source_url: {INFO_URL}"),
        "    claim: SO-101 (repository name implies SO-101)".to_owned(),
    ];
    lines.push(format!("      source_url: {REPO_URL}"));
    lines.push("      evidence_kind: inferred_from_name".to_owned());
    lines.push(
        "    claim: so100_follower (meta/info.json declares robot_type so100_follower)".to_owned(),
    );
    lines.push(format!("      source_url: {INFO_URL}"));
    lines.push("      evidence_kind: declared_structured_field".to_owned());
    lines.join("\n") + "\n"
}

// The committed snapshot has no unresolved conflicts for `ask` to print.
fn unresolved_conflicts_block() -> String {
    "Unresolved conflicts:\n  none\n".to_owned()
}

#[test]
fn traverse_of_the_committed_fixture_lists_both_linked_assets() {
    // The walk over the committed facts: the arash2060 dataset `uses`
    // the SO-101 Robot, asserted by that dataset's own info.json, and
    // the Menagerie SimulationAsset `describes` it in its README, which is
    // the edge's asserting source — in walk order, and nothing else.
    // Dataset "1" is only named by a conflict claim, which asserts no
    // edge, so the walk must not mention it.
    let path = fixture_path();
    let output = run(&args(&["traverse", path.as_str(), "SO-101"]))
        .expect("traverse of the committed fixture should succeed");

    let expected = format!(
        "Linked from SO-101:\n  [{ARASH_DATASET}] arash2060/so101-generalist-pretrain-v1 dataset\n    \
         kind: Dataset\n    relation: uses\n    asserting_source: {DATASET2_INFO_URL}\n  \
         [{ASSET_ID}] {ASSET_LABEL}\n    kind: SimulationAsset\n    relation: describes\n    \
         asserting_source: {MENAGERIE_README_URL}\n{}",
        committed_conflicts_block()
    );
    assert_eq!(output, expected);
    assert!(
        !output.contains(&format!("  [{SVLA_DATASET}]")),
        "a conflict claim must not turn into a link: {output}"
    );
}

#[test]
fn traverse_from_an_id_no_robot_carries_answers_none() {
    // The committed fixture has a Robot now, so the no-anchor branch is
    // pinned with an id no Robot carries: the answer is none, and no
    // Robot is invented from the conflict claim that mentions SO-101.
    let path = fixture_path();
    let output = run(&args(&["traverse", path.as_str(), "SO-100"]))
        .expect("traverse from an unknown robot id should succeed");
    let expected = format!(
        "Linked from SO-100: none (no Robot node with id 'SO-100')\n{}",
        committed_conflicts_block()
    );
    assert_eq!(output, expected);
}

// A check-conformant, test-only snapshot: a Robot SO-101, a Dataset that
// `uses` it, a Model `derived_from` that Dataset (each edge with its own
// asserting_source URL), one unlinked SimulationAsset, and the committed
// fixture's resolved conflict. Never committed as the fixture.
const WALK_SNAPSHOT: &str = r#"{
  "nodes": [
    {
      "id": "SO-101",
      "label": "SO-101 follower arm (synthetic)",
      "kind": "Robot",
      "source_url": "https://example.org/robots/so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "id": "d1",
      "label": "lerobot/svla_so101_pickplace dataset (synthetic walk snapshot)",
      "kind": "Dataset",
      "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "license": "apache-2.0",
      "info_json_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json",
      "codebase_version": "v3.0"
    },
    {
      "id": "m1",
      "label": "act-so101 pick policy (synthetic)",
      "kind": "Model",
      "source_url": "https://example.org/models/act-so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "id": "s1",
      "label": "so101 pick-place scene (synthetic, unlinked)",
      "kind": "SimulationAsset",
      "source_url": "https://example.org/assets/so101-scene",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "format": "urdf"
    }
  ],
  "edges": [
    {
      "from": "d1",
      "to": "SO-101",
      "relation": "uses",
      "asserting_source": "https://example.org/claims/d1-uses-so101"
    },
    {
      "from": "m1",
      "to": "d1",
      "relation": "derived_from",
      "asserting_source": "https://example.org/claims/m1-derived-from-d1"
    }
  ],
  "conflicts": [
    {
      "id": "dataset-robot-type",
      "subject": "robot type of lerobot/svla_so101_pickplace",
      "status": "resolved",
      "resolution_rule": "declared_structured_field_over_inferred_from_name",
      "resolved_value": "so100_follower (meta/info.json declares robot_type so100_follower)",
      "resolved_source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json",
      "claims": [
        {
          "value": "SO-101 (repository name implies SO-101)",
          "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace",
          "evidence_kind": "inferred_from_name"
        },
        {
          "value": "so100_follower (meta/info.json declares robot_type so100_follower)",
          "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json",
          "evidence_kind": "declared_structured_field"
        }
      ]
    }
  ]
}"#;

fn walk_snapshot_path(tag: &str) -> String {
    let path = temp_path(tag);
    fs::write(&path, WALK_SNAPSHOT).expect("the test-only walk snapshot should be writable");
    path
}

#[test]
fn the_walk_snapshot_conforms_to_the_committed_schema() {
    // The walk proof below only counts if its snapshot is legal: the
    // `uses` edge is Dataset -> Robot, the `derived_from` edge is
    // Model -> Dataset, and every property fits the committed schema.
    let path = walk_snapshot_path("walk-check");
    let schema = schema_path();
    let output = run(&args(&["check", path.as_str(), schema.as_str()]))
        .expect("the test-only walk snapshot should conform to the committed schema");
    assert!(output.contains("OK"), "{output}");
    let _ = fs::remove_file(&path);
}

#[test]
fn traverse_lists_linked_nodes_with_each_edge_source_url() {
    let path = walk_snapshot_path("walk-traverse");
    let output = run(&args(&["traverse", path.as_str(), "SO-101"]))
        .expect("traverse of the walk snapshot should succeed");

    let linked = [
        "Linked from SO-101:",
        "  [d1] lerobot/svla_so101_pickplace dataset (synthetic walk snapshot)",
        "    kind: Dataset",
        "    relation: uses",
        "    asserting_source: https://example.org/claims/d1-uses-so101",
        "  [m1] act-so101 pick policy (synthetic)",
        "    kind: Model",
        "    relation: derived_from",
        "    asserting_source: https://example.org/claims/m1-derived-from-d1",
    ]
    .join("\n")
        + "\n";
    assert_eq!(
        output,
        linked + &committed_conflicts_block(),
        "the walk must list the Dataset and the Model, each with its connecting edge's asserting_source"
    );
    assert!(
        !output.contains("[s1]"),
        "an unlinked SimulationAsset must not be listed: {output}"
    );
    assert!(
        !output.contains("kind: SimulationAsset"),
        "no SimulationAsset link may be invented: {output}"
    );
    assert!(output.contains("status: resolved"), "{output}");
    assert!(output.contains(REPO_URL), "{output}");
    assert!(output.contains(INFO_URL), "{output}");
    assert!(!output.to_ascii_lowercase().contains("winner"), "{output}");
    let _ = fs::remove_file(&path);
}

#[test]
fn traverse_lists_a_simulation_asset_that_describes_the_robot() {
    // `describes` points toward the Robot like `uses`, so the directed
    // walk reaches the asset along the incoming edge with no query
    // change and lists it with that edge's relation and source. The
    // committed `uses` edge still lists Dataset "2", ordered first, and
    // the committed `describes` edge lists the Menagerie asset before
    // the synthetic s1 (walk order is id, relation, source).
    let snapshot = describes_snapshot(
        "{\"from\": \"s1\", \"to\": \"SO-101\", \"relation\": \"describes\", \
         \"asserting_source\": \"https://example.com/claims/s1-describes-so101\"}",
    );
    check_snapshot_texts(&snapshot)
        .expect("the walk proof only counts if the describes snapshot conforms");
    let path = temp_path("traverse-describes");
    fs::write(&path, snapshot).expect("the mutated snapshot should be writable");
    let output = run(&args(&["traverse", path.as_str(), "SO-101"]))
        .expect("traverse of a describes snapshot should succeed");
    let linked = format!(
        "Linked from SO-101:\n  [{ARASH_DATASET}] arash2060/so101-generalist-pretrain-v1 dataset\n    \
         kind: Dataset\n    relation: uses\n    asserting_source: {DATASET2_INFO_URL}\n  \
         [{ASSET_ID}] {ASSET_LABEL}\n    kind: SimulationAsset\n    relation: describes\n    \
         asserting_source: {MENAGERIE_README_URL}\n  [s1] so101 pick-place scene (synthetic)\n    \
         kind: SimulationAsset\n    relation: describes\n    \
         asserting_source: https://example.com/claims/s1-describes-so101\n"
    );
    assert_eq!(
        output,
        linked + &committed_conflicts_block(),
        "the walk must list the committed Dataset and the SimulationAsset, each with its \
         connecting edge's relation and asserting_source"
    );
    let _ = fs::remove_file(&path);
}

// A check-conformant, test-only diamond: two Datasets `uses` the Robot
// SO-101 and one Model is `derived_from` both, so the Robot sits under
// two 2-hop paths that meet at the Model, plus one unlinked
// SimulationAsset and the committed fixture's resolved conflict. This
// shape is the directed-walk proof: an undirected walk also reaches d1
// through d1 <- m1 <- d2 <- robot (and d2 the mirror way), which lists
// each Dataset a second time with `derived_from` and the Model's
// asserting URL — the wrong source attributed to the wrong node.
const WALK_DIAMOND_SNAPSHOT: &str = r#"{
  "nodes": [
    {
      "id": "SO-101",
      "label": "SO-101 follower arm (synthetic)",
      "kind": "Robot",
      "source_url": "https://example.org/robots/so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "id": "d1",
      "label": "lerobot/svla_so101_pickplace dataset (synthetic, diamond)",
      "kind": "Dataset",
      "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "license": "apache-2.0",
      "info_json_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json",
      "codebase_version": "v3.0"
    },
    {
      "id": "d2",
      "label": "so101 mirror dataset (synthetic, diamond)",
      "kind": "Dataset",
      "source_url": "https://example.org/datasets/so101-mirror",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "license": "apache-2.0",
      "info_json_url": "https://example.org/datasets/so101-mirror/meta/info.json",
      "codebase_version": "v3.0"
    },
    {
      "id": "m1",
      "label": "act-so101 pick policy (synthetic, diamond)",
      "kind": "Model",
      "source_url": "https://example.org/models/act-so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "id": "s1",
      "label": "so101 pick-place scene (synthetic, unlinked)",
      "kind": "SimulationAsset",
      "source_url": "https://example.org/assets/so101-scene",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "format": "urdf"
    }
  ],
  "edges": [
    {
      "from": "d1",
      "to": "SO-101",
      "relation": "uses",
      "asserting_source": "https://example.org/claims/d1-uses-so101"
    },
    {
      "from": "d2",
      "to": "SO-101",
      "relation": "uses",
      "asserting_source": "https://example.org/claims/d2-uses-so101"
    },
    {
      "from": "m1",
      "to": "d1",
      "relation": "derived_from",
      "asserting_source": "https://example.org/claims/m1-derived-from-d1"
    },
    {
      "from": "m1",
      "to": "d2",
      "relation": "derived_from",
      "asserting_source": "https://example.org/claims/m1-derived-from-d2"
    }
  ],
  "conflicts": [
    {
      "id": "dataset-robot-type",
      "subject": "robot type of lerobot/svla_so101_pickplace",
      "status": "resolved",
      "resolution_rule": "declared_structured_field_over_inferred_from_name",
      "resolved_value": "so100_follower (meta/info.json declares robot_type so100_follower)",
      "resolved_source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json",
      "claims": [
        {
          "value": "SO-101 (repository name implies SO-101)",
          "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace",
          "evidence_kind": "inferred_from_name"
        },
        {
          "value": "so100_follower (meta/info.json declares robot_type so100_follower)",
          "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json",
          "evidence_kind": "declared_structured_field"
        }
      ]
    }
  ]
}"#;

fn walk_diamond_snapshot_path(tag: &str) -> String {
    let path = temp_path(tag);
    fs::write(&path, WALK_DIAMOND_SNAPSHOT)
        .expect("the test-only diamond walk snapshot should be writable");
    path
}

#[test]
fn the_diamond_walk_snapshot_conforms_to_the_committed_schema() {
    // The diamond proof below only counts if its snapshot is legal: both
    // `uses` edges are Dataset -> Robot, both `derived_from` edges are
    // Model -> Dataset, and every property fits the committed schema.
    let path = walk_diamond_snapshot_path("diamond-check");
    let schema = schema_path();
    let output = run(&args(&["check", path.as_str(), schema.as_str()]))
        .expect("the test-only diamond snapshot should conform to the committed schema");
    assert!(output.contains("OK"), "{output}");
    assert!(output.contains("nodes: 5, edges: 4"), "{output}");
    let _ = fs::remove_file(&path);
}

#[test]
fn traverse_of_the_diamond_lists_each_link_once_with_its_own_source() {
    // The directed-walk proof. The walk follows the ontology's direction
    // only (`uses` Dataset -> Robot, `derived_from` Model -> Dataset), so
    // each Dataset is listed once with its own `uses` asserting_source,
    // and the Model is listed once per connecting `derived_from` edge,
    // each with that edge's own URL. The old undirected query failed
    // here: it listed each Dataset a second time with relation
    // `derived_from` and the Model's URL.
    let path = walk_diamond_snapshot_path("diamond-traverse");
    let output = run(&args(&["traverse", path.as_str(), "SO-101"]))
        .expect("traverse of the diamond snapshot should succeed");

    let linked = [
        "Linked from SO-101:",
        "  [d1] lerobot/svla_so101_pickplace dataset (synthetic, diamond)",
        "    kind: Dataset",
        "    relation: uses",
        "    asserting_source: https://example.org/claims/d1-uses-so101",
        "  [d2] so101 mirror dataset (synthetic, diamond)",
        "    kind: Dataset",
        "    relation: uses",
        "    asserting_source: https://example.org/claims/d2-uses-so101",
        "  [m1] act-so101 pick policy (synthetic, diamond)",
        "    kind: Model",
        "    relation: derived_from",
        "    asserting_source: https://example.org/claims/m1-derived-from-d1",
        "  [m1] act-so101 pick policy (synthetic, diamond)",
        "    kind: Model",
        "    relation: derived_from",
        "    asserting_source: https://example.org/claims/m1-derived-from-d2",
    ]
    .join("\n")
        + "\n";
    assert_eq!(
        output,
        linked + &committed_conflicts_block(),
        "the walk must follow ontology direction: each Dataset once with its own uses URL, the Model once per derived_from edge"
    );
    assert!(
        !output.contains("kind: Dataset\n    relation: derived_from"),
        "a Dataset must never be listed through the Model's edge: {output}"
    );
    assert!(
        !output.contains("[s1]"),
        "an unlinked SimulationAsset must not be listed: {output}"
    );
    assert!(
        !output.contains("kind: SimulationAsset"),
        "no SimulationAsset link may be invented: {output}"
    );
    assert!(output.contains("status: resolved"), "{output}");
    assert!(!output.to_ascii_lowercase().contains("winner"), "{output}");
    let _ = fs::remove_file(&path);
}

#[test]
fn traverse_of_the_robot_without_asserted_edges_answers_none() {
    // The committed Robot with its asserting edges removed: nothing
    // links to it, so the answer is none — without the no-robot note —
    // and the conflicts still print. The edges are dropped through a
    // JSON parse of the committed fixture, so the test notices fixture
    // drift without string-matching the committed edges' shape.
    let raw = fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
    let mut doc: serde_json::Value =
        serde_json::from_str(&raw).expect("committed fixture should be valid JSON");
    doc["edges"] = serde_json::json!([]);
    let snapshot =
        serde_json::to_string_pretty(&doc).expect("the pruned snapshot should serialize");
    let path = temp_path("walk-no-edges");
    fs::write(&path, snapshot).expect("the pruned snapshot should be writable");
    let output = run(&args(&["traverse", path.as_str(), "SO-101"]))
        .expect("traverse with an unlinked robot should succeed");
    let expected = format!("Linked from SO-101: none\n{}", committed_conflicts_block());
    assert_eq!(output, expected);
    let _ = fs::remove_file(&path);
}

#[test]
fn traverse_without_two_arguments_is_an_error() {
    let error = run(&args(&["traverse"])).expect_err("traverse with no arguments should fail");
    assert!(error.contains("needs exactly two arguments"), "{error}");
    assert!(error.contains("Usage:"), "{error}");

    let error = run(&args(&["traverse", "snapshot.json"]))
        .expect_err("traverse with one argument should fail");
    assert!(error.contains("needs exactly two arguments"), "{error}");

    let error = run(&args(&["traverse", "a.json", "SO-101", "extra"]))
        .expect_err("traverse with three arguments should fail");
    assert!(error.contains("needs exactly two arguments"), "{error}");
}

#[test]
fn traverse_with_a_missing_fixture_is_an_error() {
    let error = run(&args(&[
        "traverse",
        "fixtures/does-not-exist.json",
        "SO-101",
    ]))
    .expect_err("traverse with a missing fixture should fail");
    assert!(error.contains("cannot read fixture"), "{error}");
}

// ---- snapshot_id is reserved (issue #14) ----

#[test]
fn a_node_with_a_json_snapshot_id_property_is_refused_and_named() {
    // The load writes the node `id` into the Relate property
    // `snapshot_id` — how edges and the Robot anchor reference nodes —
    // so a JSON property of that name used to be silently replaced. The
    // load must refuse it instead, naming the node.
    let raw = r#"{"id": "1", "kind": "Dataset", "snapshot_id": "preexisting"}"#;
    let node = Parser::new(raw)
        .parse()
        .expect("the node JSON should parse");
    let error = node_params(&node, "node '1'")
        .expect_err("a JSON 'snapshot_id' property must not be silently overwritten");
    assert!(
        error.contains("node '1'"),
        "the error must name the node: {error}"
    );
    assert!(error.contains("snapshot_id"), "{error}");

    // Without the property, `snapshot_id` still carries the node id.
    let raw = r#"{"id": "1", "kind": "Dataset", "label": "a dataset"}"#;
    let node = Parser::new(raw)
        .parse()
        .expect("the node JSON should parse");
    let props = node_params(&node, "node '1'").expect("a node without the property should load");
    assert_eq!(
        props.get("snapshot_id").and_then(Value::as_string),
        Some("1")
    );
}

#[test]
fn traverse_refuses_a_snapshot_whose_node_already_has_snapshot_id() {
    // End to end: the committed fixture's node gains a JSON
    // `snapshot_id` property, and `traverse` must fail the load naming
    // the node rather than overwrite that value with the node id.
    let snapshot = mutated_fixture(&[(
        "\"codebase_version\": \"v3.0\"",
        "\"codebase_version\": \"v3.0\",\n      \"snapshot_id\": \"not-the-node-id\"",
    )]);
    let path = temp_path("traverse-node-snapshot-id");
    fs::write(&path, snapshot).expect("the mutated snapshot should be writable");
    let error = run(&args(&["traverse", path.as_str(), "SO-101"]))
        .expect_err("traverse must refuse to overwrite a JSON 'snapshot_id'");
    assert!(
        error.contains(&format!("node '{SVLA_DATASET}'")),
        "the error must name the node: {error}"
    );
    assert!(error.contains("snapshot_id"), "{error}");
    let _ = fs::remove_file(&path);
}

#[test]
fn help_wins_over_an_unknown_argument() {
    // `--bogus --help` must stay a usage print (exit 0), not an error.
    let output =
        run(&args(&["--bogus", "--help"])).expect("--bogus --help should print usage and succeed");
    assert_eq!(output, usage_text());
}

#[test]
fn the_walk_runs_on_the_relate_in_memory_engine() {
    // `traverse` walks on the `relate` crate's embedded in-memory engine;
    // this pins that engine (and the crate's presence in the build): no
    // server, no Neo4j, no store file, no network.
    let db = relate::Database::open(":memory:").expect("the in-memory engine should open");
    let mut conn = db.connect().expect("a connection should open");
    let result = conn
        .query("CREATE (n:Robot {snapshot_id: 'SO-101'}) RETURN n.snapshot_id AS id")
        .expect("a Cypher statement should run");
    assert_eq!(result.rows[0][0].as_string(), Some("SO-101"));
}

// ---- live/ask: intents, Parquet, and the answer (issue #44) ----

// The golden compiled files were written by the v0.1.11 release binary;
// compiling the same committed intents in-process must agree with them.
// Each golden query must also bind its first relationship as a variable
// and return that relationship's asserting_source, so the asserting
// source travels inside the intent itself — never a follow-up query.
#[test]
fn the_in_process_compile_equals_each_golden_compiled_intent() {
    let ontology_path = format!(
        "{}/ontology/lineage.native.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let ontology = ontographia_adapters::load_ontology_from_path(&ontology_path)
        .expect("the committed ontology should load");
    let engine = ontographia_core::engine::Engine::new(ontology);
    for name in INTENTS {
        let raw = fs::read_to_string(format!(
            "{}/intents/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|error| panic!("intent '{name}' should be readable: {error}"));
        let intent: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("intent '{name}' should be valid JSON: {error}"));
        let emitted = engine
            .build_from_json(&intent, ontographia_core::emit::Dialect::Cypher25)
            .unwrap_or_else(|error| panic!("intent '{name}' should compile: {error}"));
        let compiled = serde_json::json!({"query": emitted.query, "params": emitted.params});
        let golden_raw = fs::read_to_string(format!(
            "{}/tests/golden/intents/{name}.compiled.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|error| panic!("golden file for '{name}' should be readable: {error}"));
        let golden: serde_json::Value = serde_json::from_str(&golden_raw).unwrap_or_else(|error| {
            panic!("golden file for '{name}' should be valid JSON: {error}")
        });
        assert_eq!(
            compiled, golden,
            "the in-process compile must equal the release-binary golden file"
        );
        let query = golden["query"]
            .as_str()
            .unwrap_or_else(|| panic!("golden file for '{name}' should carry a query string"));
        assert!(
            query.contains("-[link:") && query.contains("]->"),
            "the golden query for '{name}' must bind its first relationship as a variable:\n{query}"
        );
        assert!(
            query.contains("link.asserting_source AS source"),
            "the golden query for '{name}' must return the relationship's asserting_source:\n{query}"
        );
    }
}

#[test]
fn the_fixed_followup_edge_source_query_is_gone() {
    // The asserting source now travels inside each compiled intent's own
    // RETURN, so the fixed follow-up query symbol must not remain
    // anywhere in the source, and `ask` runs one query per intent.
    let symbol = ["EDGE", "SOURCE", "QUERY"].join("_");
    let mut pending = vec![format!("{}/src", env!("CARGO_MANIFEST_DIR"))];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)
            .unwrap_or_else(|error| panic!("'{}' should be listable: {error}", dir))
        {
            let path = entry.expect("a src entry should be readable").path();
            if path.is_dir() {
                pending.push(path.display().to_string());
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = fs::read_to_string(&path).unwrap_or_else(|error| {
                    panic!("'{}' should be readable: {error}", path.display())
                });
                assert!(
                    !source.contains(&symbol),
                    "the fixed follow-up edge-source query must not remain in '{}'",
                    path.display()
                );
            }
        }
    }
    let intents = compile_intents().expect("the committed intents should compile");
    assert_eq!(
        intents.len(),
        INTENTS.len(),
        "one compiled intent per committed intent"
    );
    for intent in &intents {
        assert!(
            intent.query.contains("-[link:") && intent.query.contains("link.asserting_source"),
            "each compiled intent must return its bound relationship's asserting_source:\n{}",
            intent.query
        );
    }
}

#[test]
fn two_writes_of_the_same_table_are_byte_identical() {
    // The Parquet writer adds no clock, so the same table always writes
    // the same bytes — the recording on disk is reproducible from the
    // same fetched data.
    let out = rebuilt_snapshot("parquet-twice");
    let doc = parsed_file(&out);
    let tables = [
        (
            "nodes",
            nodes_table(&doc).expect("the nodes should tabulate"),
        ),
        (
            "edges",
            edges_table(&doc).expect("the edges should tabulate"),
        ),
        (
            "conflicts",
            conflicts_table(&doc).expect("the conflicts should tabulate"),
        ),
    ];
    let dir = format!(
        "{}/priora-parquet-{}-twice",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
    for (name, table) in &tables {
        let first = format!("{dir}/{name}.parquet.first");
        let second = format!("{dir}/{name}.parquet.second");
        write_table(&first, table).expect("the first write should succeed");
        write_table(&second, table).expect("the second write should succeed");
        let first_bytes = fs::read(&first).expect("the first table should be readable");
        let second_bytes = fs::read(&second).expect("the second table should be readable");
        assert!(
            !first_bytes.is_empty(),
            "{name} must not write an empty file"
        );
        assert_eq!(
            first_bytes, second_bytes,
            "{name} must write byte-identical bytes on every run"
        );
    }
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_file(&out);
}

#[test]
fn ask_on_parquet_from_the_committed_pins_answers_the_pinned_links() {
    // The no-network end to end: rebuild the committed pins, tabulate to
    // Parquet, and `ask` on that directory. The answer is the two links
    // the committed pins assert, each with the URL that asserts it, and
    // the committed conflicts — never a `uses` row for the dataset whose
    // robot type stays a conflict.
    let out = rebuilt_snapshot("ask-pins");
    let doc = parsed_file(&out);
    let dir = format!(
        "{}/priora-ask-{}-pins",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
    write_table(
        &format!("{dir}/nodes.parquet"),
        &nodes_table(&doc).expect("the nodes should tabulate"),
    )
    .expect("the nodes table should write");
    write_table(
        &format!("{dir}/edges.parquet"),
        &edges_table(&doc).expect("the edges should tabulate"),
    )
    .expect("the edges table should write");
    write_table(
        &format!("{dir}/conflicts.parquet"),
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");

    let answer = run(&args(&["ask", dir.as_str()]))
        .expect("ask on the committed pins' Parquet should answer");
    // Rows sort by relation, then linked id, then asserting source.
    let expected = format!(
        "Linked to SO-101 (Ontographia intents on Relate):\n  \
         describes {ASSET_ID}  {ASSET_LABEL}\n    \
         asserting_source: {MENAGERIE_README_URL}\n  \
         uses      {ARASH_DATASET}  arash2060/so101-generalist-pretrain-v1 dataset\n    \
         asserting_source: {DATASET2_INFO_URL}\n\
         Models derived from datasets linked to SO-101: none\n{}",
        unresolved_conflicts_block()
    );
    assert_eq!(answer, expected);
    assert!(
        !answer.contains(&format!("  uses      {SVLA_DATASET} ")),
        "a conflict claim must not turn into a uses row: {answer}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_file(&out);
}

#[test]
fn ask_without_one_argument_is_an_error() {
    let error = run(&args(&["ask"])).expect_err("ask with no argument should fail");
    assert!(error.contains("needs exactly one argument"), "{error}");
    assert!(error.contains("Usage:"), "{error}");

    let error = run(&args(&["ask", "a", "b"])).expect_err("ask with two arguments should fail");
    assert!(error.contains("needs exactly one argument"), "{error}");

    let error = run(&args(&["live"])).expect_err("live with no argument should fail");
    assert!(error.contains("needs exactly one argument"), "{error}");
    assert!(error.contains("Usage:"), "{error}");
}

#[test]
fn ask_on_a_missing_directory_is_an_error() {
    let error = run(&args(&["ask", "fixtures/does-not-exist"]))
        .expect_err("ask on a missing directory should fail");
    assert!(error.contains("cannot read parquet"), "{error}");
}

#[test]
fn a_failing_live_step_removes_the_temp_pins_directory() {
    // The guard `live_fetch_and_answer` binds before its first fallible
    // step must remove the temp pins directory even when a later step
    // returns an error through `?`. The failure is the real one the
    // rebuild half of `live` reports — a pins directory with no manifest —
    // so no network is needed to exercise the cleanup.
    let dir = format!(
        "{}/priora-live-fail-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(format!("{dir}/pins")).expect("the temp pins directory should be creatable");
    fn guarded_rebuild(dir: &str) -> Result<Json, String> {
        let _temp_dir = TempDirGuard(dir.to_owned());
        rebuild_document(&format!("{dir}/pins"))
    }
    let error = guarded_rebuild(&dir)
        .err()
        .unwrap_or_else(|| panic!("a rebuild with no manifest must fail"));
    assert!(error.contains("cannot read pins manifest"), "{error}");
    assert!(
        !std::path::Path::new(&dir).exists(),
        "a failing step must not leave the temp pins directory behind"
    );
}

// ---- a Model derived from a pinned dataset (issue #45) ----

// The inline pins the model edge rules are tested on: one Robot, one
// Dataset whose repository a model card may cite, and one Model whose
// card is the test's argument. Synthetic bytes only, never committed.
const MODEL_PINS_MANIFEST: &str = r#"{
  "nodes": [
    {
      "id": "SO-101",
      "kind": "Robot",
      "label": "SO-101 follower arm (synthetic)",
      "source_url": "https://github.com/TheRobotStudio/SO-ARM100/tree/141aea7bcac2744d92998e30268c413202a56f96",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "license_file": "robot/LICENSE"
    },
    {
      "id": "d1",
      "kind": "Dataset",
      "label": "youliangtan/so101-table-cleanup dataset (synthetic)",
      "source_url": "https://huggingface.co/datasets/youliangtan/so101-table-cleanup",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "info_json_url": "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/0123456789abcdef0123456789abcdef01234567/meta/info.json",
      "card": "d1/README.md",
      "info_json": "d1/info.json"
    },
    {
      "id": "m1",
      "kind": "Model",
      "label": "DozenDucc/smolvla3 model (synthetic)",
      "source_url": "https://huggingface.co/DozenDucc/smolvla3",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "card": "m1/README.md",
      "card_url": "https://huggingface.co/DozenDucc/smolvla3/blob/0123456789abcdef0123456789abcdef01234567/README.md"
    }
  ]
}"#;

const MODEL_CARD_URL: &str =
    "https://huggingface.co/DozenDucc/smolvla3/blob/0123456789abcdef0123456789abcdef01234567/README.md";
const MODEL_DATASET_INFO_URL: &str = "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/0123456789abcdef0123456789abcdef01234567/meta/info.json";

// The pinned files the manifest above names, except the model card,
// which each test supplies.
const APACHE_HEADER: &str = "Apache License\nVersion 2.0\n";
const MODEL_DATASET_CARD: &str = "\
---
license: apache-2.0
---
";
const MODEL_DATASET_INFO: &str =
    "{\"codebase_version\": \"v3.0\", \"robot_type\": \"so101_follower\"}";

// The front matter forms a model card's `datasets` may take.
const CARD_DATASETS_STRING: &str = "\
---
license: apache-2.0
datasets: youliangtan/so101-table-cleanup
---
";
const CARD_DATASETS_ID_LIST: &str = "\
---
license: apache-2.0
datasets:
  - id: youliangtan/so101-table-cleanup
config: default
---
";
const CARD_DATASETS_NAME_LIST: &str = "\
---
license: apache-2.0
datasets:
- youliangtan/so101-table-cleanup
---
";
const CARD_DATASETS_UNRELATED: &str = "\
---
license: apache-2.0
datasets: someone/another-dataset
---
";
// A `datasets` list whose entry carries a sibling field with a nested
// list of its own: the bullets under an entry's `configs:` are metadata
// about that entry, not further datasets, whatever name they carry.
const CARD_DATASETS_NESTED_LIST: &str = "\
---
license: apache-2.0
datasets:
  - id: someone/another-dataset
configs:
  - youliangtan/so101-table-cleanup
---
";
const CARD_DATASETS_NESTED_LIST_SAME_COLUMN: &str = "\
---
license: apache-2.0
datasets:
- id: someone/another-dataset
  configs:
  - youliangtan/so101-table-cleanup
---
";
// A valid `id:` list whose entry carries a nested list naming an
// unrelated dataset: the entry still names the pinned one, once.
const CARD_DATASETS_ID_LIST_NESTED: &str = "\
---
license: apache-2.0
datasets:
  - id: youliangtan/so101-table-cleanup
configs:
  - someone/another-dataset
---
";
const CARD_NO_FRONT_MATTER: &str = "# smolvla3\n\nA pick policy.\n";

// Front-matter delimiters a real card may present without stating a
// block: a byte-order mark before the opener, and closers a markdown
// rule writes but YAML does not.
const CARD_BOM_STRING: &str =
    "\u{FEFF}---\nlicense: apache-2.0\ndatasets: youliangtan/so101-table-cleanup\n---\n";
const CARD_RULE_CLOSER: &str = "\
---
license: apache-2.0
datasets: youliangtan/so101-table-cleanup
----
";
const CARD_TEXT_CLOSER: &str = "\
---
license: apache-2.0
datasets: youliangtan/so101-table-cleanup
--- trailing text
";

// The inline model pins rebuilt and parsed: the manifest above, its three
// pinned files, and the argument as the model's card. The guard removes
// the temp pins directory on every exit, so nothing leaks.
fn rebuilt_model_pins(tag: &str, card: &str) -> Json {
    let dir = format!(
        "{}/priora-model-pins-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _pins = TempDirGuard(dir.clone());
    for sub in ["robot", "d1", "m1"] {
        fs::create_dir_all(format!("{dir}/{sub}"))
            .expect("the inline pins subdirectory should be creatable");
    }
    fs::write(format!("{dir}/robot/LICENSE"), APACHE_HEADER)
        .expect("the pinned LICENSE should be writable");
    fs::write(format!("{dir}/d1/README.md"), MODEL_DATASET_CARD)
        .expect("the pinned dataset card should be writable");
    fs::write(format!("{dir}/d1/info.json"), MODEL_DATASET_INFO)
        .expect("the pinned info.json should be writable");
    fs::write(format!("{dir}/m1/README.md"), card)
        .expect("the pinned model card should be writable");
    fs::write(format!("{dir}/manifest.json"), MODEL_PINS_MANIFEST)
        .expect("the inline pins manifest should be writable");

    let out = format!("{dir}/snapshot.json");
    run(&args(&["rebuild", dir.as_str(), out.as_str()]))
        .expect("the inline model pins should rebuild");
    parsed_file(&out)
}

// The (from, to, asserting_source) triples of the `derived_from` edges a
// rebuilt snapshot asserts.
fn derived_from_edges(doc: &Json) -> Vec<(String, String, String)> {
    doc.get("edges")
        .and_then(Json::as_arr)
        .expect("edges array")
        .iter()
        .filter(|edge| edge.get("relation").and_then(Json::as_str) == Some("derived_from"))
        .map(|edge| {
            (
                text(edge, "from", "edge").expect("from").to_owned(),
                text(edge, "to", "edge").expect("to").to_owned(),
                text(edge, "asserting_source", "edge")
                    .expect("asserting_source")
                    .to_owned(),
            )
        })
        .collect()
}

#[test]
fn a_card_naming_a_pinned_dataset_as_a_string_asserts_derived_from() {
    let doc = rebuilt_model_pins("string", CARD_DATASETS_STRING);
    assert_eq!(
        derived_from_edges(&doc),
        vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
        "the string form must assert one derived_from edge to the manifest's dataset"
    );
}

#[test]
fn a_card_naming_a_pinned_dataset_in_a_list_asserts_derived_from() {
    // Both list shapes a Hugging Face card writes: a bare repository name
    // per entry, and a mapping whose `id` field carries it.
    for (tag, card) in [
        ("name-list", CARD_DATASETS_NAME_LIST),
        ("id-list", CARD_DATASETS_ID_LIST),
    ] {
        let doc = rebuilt_model_pins(tag, card);
        assert_eq!(
            derived_from_edges(&doc),
            vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
            "the list form must assert one derived_from edge to the manifest's dataset"
        );
    }
}

#[test]
fn a_card_naming_an_unrelated_dataset_asserts_no_edge() {
    let doc = rebuilt_model_pins("unrelated", CARD_DATASETS_UNRELATED);
    assert!(
        derived_from_edges(&doc).is_empty(),
        "a name no manifest Dataset carries is not an assertion"
    );
}

#[test]
fn a_nested_list_under_a_sibling_key_asserts_no_edge() {
    // A `configs:` bullet list under a `datasets` entry is metadata
    // about that entry: the pinned dataset it names is not a second
    // dataset the card cites, in either list shape.
    for (tag, card) in [
        ("nested", CARD_DATASETS_NESTED_LIST),
        ("nested-same-column", CARD_DATASETS_NESTED_LIST_SAME_COLUMN),
    ] {
        let doc = rebuilt_model_pins(tag, card);
        assert!(
            derived_from_edges(&doc).is_empty(),
            "a nested list under a sibling key of a datasets entry may not assert the edge its name implies"
        );
    }
}

#[test]
fn a_nested_list_neither_hides_nor_duplicates_the_entry_edge() {
    // The valid `id:` list form still asserts its one edge when the
    // entry also carries a nested list: the entry counts once, and the
    // nested bullets count not at all.
    let doc = rebuilt_model_pins("id-list-nested", CARD_DATASETS_ID_LIST_NESTED);
    assert_eq!(
        derived_from_edges(&doc),
        vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
        "the entry's own id must assert exactly one derived_from edge, nested bullets neither added nor removed"
    );
}

#[test]
fn a_card_without_front_matter_asserts_no_edge() {
    let doc = rebuilt_model_pins("no-front-matter", CARD_NO_FRONT_MATTER);
    assert!(
        derived_from_edges(&doc).is_empty(),
        "no front matter names no dataset, so no edge may be invented"
    );
}

#[test]
fn a_card_with_a_leading_bom_asserts_derived_from() {
    // A byte-order mark before the opener is an exporter's artifact,
    // not a statement: the block behind it still counts.
    let doc = rebuilt_model_pins("bom", CARD_BOM_STRING);
    assert_eq!(
        derived_from_edges(&doc),
        vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
        "a card whose front matter sits behind a byte-order mark still asserts its edge"
    );
}

#[test]
fn a_card_without_an_exact_front_matter_closer_asserts_no_edge() {
    // A markdown rule, or `---` with trailing text, opens no block's
    // end: nothing between them is front matter.
    for (tag, card) in [
        ("rule-closer", CARD_RULE_CLOSER),
        ("text-closer", CARD_TEXT_CLOSER),
    ] {
        let doc = rebuilt_model_pins(tag, card);
        assert!(
            derived_from_edges(&doc).is_empty(),
            "a closer that is not exactly --- delimits no front matter, so no edge may be invented"
        );
    }
}

#[test]
fn a_rebuilt_model_node_carries_the_ontology_properties_and_conforms() {
    let doc = rebuilt_model_pins("check", CARD_DATASETS_STRING);
    // The Model node: the property names the other kinds use, each value
    // from the manifest or the pinned card, and no other property.
    let model = node_with_id(&doc, "m1");
    assert_eq!(text(model, "kind", "node").expect("kind"), "Model");
    assert_eq!(
        text(model, "label", "node").expect("label"),
        "DozenDucc/smolvla3 model (synthetic)"
    );
    assert_eq!(
        text(model, "source_url", "node").expect("source_url"),
        "https://huggingface.co/DozenDucc/smolvla3"
    );
    assert_eq!(
        text(model, "retrieved_at", "node").expect("retrieved_at"),
        RETRIEVED
    );
    assert_eq!(
        text(model, "license", "node").expect("license"),
        "Apache-2.0"
    );
    assert_eq!(
        text(model, "license_raw", "node").expect("license_raw"),
        "apache-2.0"
    );
    let model = model
        .as_obj()
        .expect("the node should be an object")
        .iter()
        .map(|(key, _)| key.as_str())
        .collect::<Vec<&str>>();
    assert_eq!(
        model,
        [
            "id",
            "label",
            "kind",
            "source_url",
            "retrieved_at",
            "license",
            "license_raw"
        ],
        "a Model node may carry no property the ontology does not model"
    );

    // The whole rebuilt snapshot, Model included, passes the committed
    // check, and the dataset keeps its own `uses` edge.
    let output = check_snapshot_texts(&serialize_snapshot(&doc))
        .expect("a snapshot with a rebuilt Model should conform to the committed schema");
    assert!(output.contains("OK"), "{output}");
    assert!(output.contains("nodes: 3, edges: 2"), "{output}");
    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array");
    assert_eq!(edges.len(), 2, "only the uses and derived_from edges");
}

#[test]
fn ask_answers_the_models_derived_from_a_pinned_dataset() {
    // End to end on the inline pins: the two-hop compiled intent runs on
    // Relate and returns the `derived_from` edge's own asserting source
    // on each row, and the answer prints the models section after the
    // linked section and before the unresolved conflicts.
    let doc = rebuilt_model_pins("ask", CARD_DATASETS_STRING);
    let dir = format!(
        "{}/priora-ask-{}-models",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _tables = TempDirGuard(dir.clone());
    fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
    write_table(
        &format!("{dir}/nodes.parquet"),
        &nodes_table(&doc).expect("the nodes should tabulate"),
    )
    .expect("the nodes table should write");
    write_table(
        &format!("{dir}/edges.parquet"),
        &edges_table(&doc).expect("the edges should tabulate"),
    )
    .expect("the edges table should write");
    write_table(
        &format!("{dir}/conflicts.parquet"),
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");

    let answer = run(&args(&["ask", dir.as_str()]))
        .expect("ask on the inline model pins' Parquet should answer");
    let expected = [
        "Linked to SO-101 (Ontographia intents on Relate):",
        "  uses      d1  youliangtan/so101-table-cleanup dataset (synthetic)",
        &format!("    asserting_source: {MODEL_DATASET_INFO_URL}"),
        "Models derived from datasets linked to SO-101:",
        "  m1  DozenDucc/smolvla3 model (synthetic)",
        "    derived_from: d1",
        &format!("    asserting_source: {MODEL_CARD_URL}"),
        "Unresolved conflicts:",
        "  none",
    ]
    .join("\n")
        + "\n";
    assert_eq!(
        answer, expected,
        "the models section must name the model, the dataset, and the URL that asserts it"
    );
}

// ---- live-search/ask-search: the widened slice (issue #46) ----

// The synthetic shas the widened tests pin their fetched revisions at, none
// of them a sha any committed pin carries.
const WIDENED_DATASET_SHA: &str = "1111111111111111111111111111111111111111";
const WIDENED_ASSET_SHA: &str = "2222222222222222222222222222222222222222";
const WIDENED_DERIVATION_SHA: &str = "4444444444444444444444444444444444444444";
const WIDENED_SECOND_DERIVATION_SHA: &str = "5555555555555555555555555555555555555555";

// A search-shaped Robot manifest entry: the same shape the pinned fetch
// writes, so the widened tests run the rebuild and the answer on a manifest
// as `live-search` generates it.
const WIDENED_ROBOT_ENTRY: &str = r#"{
  "id": "SO-101",
  "kind": "Robot",
  "label": "SO-101 follower arm (synthetic)",
  "source_url": "https://github.com/TheRobotStudio/SO-ARM100/tree/141aea7bcac2744d92998e30268c413202a56f96",
  "retrieved_at": "2026-12-01T10:38:30Z",
  "license_file": "robot/LICENSE"
}"#;

// A search-fetched repository README that states a URDF asset format, names
// SO-101, and cites two different derivation source commits — a conflict the
// rebuild records and never resolves, with no edge asserted for the asset.
const WIDENED_ASSET_README: &str = "\
# someone/so101-urdf\n\
\n\
A URDF model for the SO-101 arm.\n\
\n\
## Overview\n\
\n\
Derived from the [publicly available\n\
URDF](https://github.com/TheRobotStudio/SO-ARM100/blob/3333333333333333333333333333333333333333/Simulation/SO101/so101_new_calib.xml#L1).\n\
\n\
## derivation steps\n\
\n\
1. Copied `so101_new_calib.xml` (commit SHA 4444444444444444444444444444444444444444).\n\
2. Copied `so101_new_calib.xml` again (commit SHA 5555555555555555555555555555555555555555).\n\
";

// A fresh temp directory for a widened test, with the pins directory's
// robot license pin already written and the robot's manifest entry returned:
// (the directory the guard removes, the pins directory, the first entries).
fn widened_pins(tag: &str) -> (String, String, Vec<Json>) {
    let dir = format!(
        "{}/priora-widened-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&dir);
    let pins_dir = format!("{dir}/pins");
    fs::create_dir_all(format!("{pins_dir}/robot"))
        .expect("the temp pins directory should be creatable");
    fs::write(format!("{pins_dir}/robot/LICENSE"), APACHE_HEADER)
        .expect("the robot's license pin should be writable");
    let robot = Parser::new(WIDENED_ROBOT_ENTRY)
        .parse()
        .expect("the robot entry should parse");
    (dir, pins_dir, vec![robot])
}

// One fetched dataset as a synthetic card + info.json pair.
fn fetched_dataset(repo: &str, robot_type: &str) -> FetchedDataset {
    FetchedDataset {
        repo: repo.to_owned(),
        sha: WIDENED_DATASET_SHA.to_owned(),
        card: Some("---\nlicense: apache-2.0\n---\n".to_owned()),
        info: Some(format!(
            "{{\"codebase_version\": \"v3.0\", \"robot_type\": \"{robot_type}\"}}"
        )),
    }
}

// Write one FetchOutcome::Node's pins under the temp pins directory.
fn write_pins(pins_dir: &str, pins: &[(String, String)]) {
    for (relative, contents) in pins {
        let path = format!("{pins_dir}/{relative}");
        if let Some(dir) = std::path::Path::new(&path).parent() {
            fs::create_dir_all(dir).expect("the fetched pin's directory should be creatable");
        }
        fs::write(&path, contents).expect("the fetched pin should be writable");
    }
}

#[test]
fn the_committed_search_definition_loads_within_the_hard_ceilings() {
    // The named committed public search: the two finite query strings and
    // numeric caps, at or under the hard ceilings, so one run stays far
    // under the unauthenticated limits.
    let path = format!("{}/searches/so101.json", env!("CARGO_MANIFEST_DIR"));
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("the committed search should be readable: {error}"));
    let definition =
        load_search_definition(&raw, &path).expect("the committed search should validate");
    assert_eq!(definition.hf_query, "so101");
    assert_eq!(
        definition.github_query,
        "so101 urdf in:name,description,readme"
    );
    assert!(
        definition.hf_datasets > 0 && definition.hf_datasets <= HUGGINGFACE_DATASETS_CEILING,
        "the dataset cap must sit between 1 and the hard ceiling"
    );
    assert!(
        definition.github_repos > 0 && definition.github_repos <= GITHUB_REPOSITORIES_CEILING,
        "the repository cap must sit between 1 and the hard ceiling"
    );
    // The committed search loads through the same path the command reads.
    let committed = load_committed_search().expect("the committed search should load");
    assert_eq!(committed.hf_datasets, definition.hf_datasets);
    assert_eq!(committed.github_repos, definition.github_repos);
}

#[test]
fn a_search_definition_with_missing_zero_or_over_cap_values_is_refused() {
    // Missing, empty, zero, fractional, negative, non-numeric, and
    // over-cap values are all refused, never clamped.
    let valid = r#"{
  "huggingface": {"query": "so101", "datasets": 10},
  "github": {"query": "so101 urdf in:name,description,readme", "repositories": 3}
}"#;
    load_search_definition(valid, "searches/so101.json").expect("the valid shape should load");

    let cases: [(&str, &str); 11] = [
        (
            "no huggingface search",
            r#"{"github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "no github search",
            r#"{"huggingface": {"query": "q", "datasets": 10}}"#,
        ),
        (
            "no dataset query",
            r#"{"huggingface": {"datasets": 10}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "an empty dataset query",
            r#"{"huggingface": {"query": "", "datasets": 10}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "no dataset cap",
            r#"{"huggingface": {"query": "q"}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "a zero dataset cap",
            r#"{"huggingface": {"query": "q", "datasets": 0}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "an over-cap dataset value",
            r#"{"huggingface": {"query": "q", "datasets": 11}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "an over-cap repository value",
            r#"{"huggingface": {"query": "q", "datasets": 10}, "github": {"query": "q", "repositories": 4}}"#,
        ),
        (
            "a string cap",
            r#"{"huggingface": {"query": "q", "datasets": "10"}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "a fractional cap",
            r#"{"huggingface": {"query": "q", "datasets": 1.5}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "a negative cap",
            r#"{"huggingface": {"query": "q", "datasets": -1}, "github": {"query": "q", "repositories": 3}}"#,
        ),
    ];
    for (label, bad) in cases {
        let error = load_search_definition(bad, "searches/so101.json")
            .err()
            .unwrap_or_else(|| panic!("'{label}' must be refused"));
        for needle in ["error:", "searches/so101.json"] {
            assert!(error.contains(needle), "'{label}' must be named: {error}");
        }
        if label.contains("over-cap dataset") {
            assert!(error.contains("over the hard ceiling of 10"), "{error}");
        }
        if label.contains("over-cap repository") {
            assert!(error.contains("over the hard ceiling of 3"), "{error}");
        }
        if label.contains("zero") {
            assert!(error.contains("cap of 0"), "{error}");
        }
    }
}

#[test]
fn the_committed_search_fetches_through_the_pinned_request_urls() {
    // The two request shapes the run fetches per: the Hugging Face dataset
    // search the issue pins, capped and sorted by downloads, and the
    // GitHub repository search with spaces encoded as `+`.
    let definition = load_committed_search().expect("the committed search should load");
    assert_eq!(
        hf_datasets_search_url(&definition),
        "https://huggingface.co/api/datasets?search=so101&limit=10&sort=downloads&direction=-1"
    );
    assert_eq!(
        github_repositories_search_url(&definition),
        "https://api.github.com/search/repositories?q=so101+urdf+in:name,description,readme&per_page=3"
    );
}

#[test]
fn search_duplicates_of_the_pinned_sources_are_kept_out() {
    // The six repository ids `live` already fetches: a search result
    // matching one of them is a duplicate the widened slice does not fetch
    // twice, and the listing parsers keep every other id in listing order.
    assert_eq!(
        PINNED_REPOSITORY_IDS,
        [
            "TheRobotStudio/SO-ARM100",
            "google-deepmind/mujoco_menagerie",
            "lerobot/svla_so101_pickplace",
            "arash2060/so101-generalist-pretrain-v1",
            "youliangtan/so101-table-cleanup",
            "DozenDucc/smolvla3",
        ]
    );

    let listing = r#"[
  {"id": "lerobot/svla_so101_pickplace", "private": false, "gated": false},
  {"id": "someone/so101-foo", "private": false, "gated": false},
  {"id": "someone/so101-private", "private": true, "gated": false},
  {"id": "someone/so101-gated", "private": false, "gated": "auto"},
  {"id": "someone/so101-open", "gated": false},
  {"id": "someone/so101-manual", "private": false, "gated": "manual"}
]"#;
    let entries = hf_dataset_entries(listing, "https://example.org/search")
        .expect("the listing should parse");
    // Public and not gated, in listing order: the pinned duplicate stays in
    // the parse — the fetch loop's pinned-id rule is what keeps it out.
    assert_eq!(
        entries,
        [
            "lerobot/svla_so101_pickplace",
            "someone/so101-foo",
            "someone/so101-open",
        ]
    );
    assert!(PINNED_REPOSITORY_IDS.contains(&entries[0].as_str()));

    let repositories = r#"{"items": [
  {"full_name": "google-deepmind/mujoco_menagerie"},
  {"full_name": "someone/so101-urdf"}
]}"#;
    let repos = github_repository_entries(repositories, "https://example.org/search")
        .expect("the repository listing should parse");
    assert_eq!(
        repos,
        ["google-deepmind/mujoco_menagerie", "someone/so101-urdf"]
    );
    assert!(PINNED_REPOSITORY_IDS.contains(&repos[0].as_str()));
}

#[test]
fn a_repository_id_that_cannot_be_a_pins_path_is_refused() {
    // The pins directory is written from the repository ids the public APIs
    // state, so anything that is not plain `owner/name` path segments is
    // refused rather than written under it.
    for bad in [
        "",
        "..",
        "/leading",
        "a/../b",
        "a/./b",
        "a//b",
        "a b",
        "a\\b",
        "héllo/so101",
    ] {
        let error = safe_repository_id(bad, "the search")
            .err()
            .unwrap_or_else(|| panic!("'{bad}' must be refused as a repository id"));
        assert!(error.contains("not a repository id"), "{error}");
    }
    safe_repository_id("someone/so101-foo", "the search")
        .expect("a plain owner/name id is safe as a pins subdirectory");
}

#[test]
fn a_repo_readme_states_the_asset_evidence_the_admission_rule_reads() {
    // A repository enters the graph as a SimulationAsset only on the same
    // kind of source-stated evidence the Menagerie rule reads: the README
    // states the asset's format — MJCF or URDF — and names SO-101 in any of
    // its spellings.
    assert!(matches!(
        asset_admission("A robot description (MJCF) of the SO-101 arm."),
        Admission::Asset("MJCF")
    ));
    assert!(matches!(
        asset_admission("URDF model for so101."),
        Admission::Asset("URDF")
    ));
    // MJCF wins when a README states both, like the pinned Menagerie page.
    assert!(matches!(
        asset_admission("MJCF converted from URDF for SO-101."),
        Admission::Asset("MJCF")
    ));
    // A stated format without the name, or a name without a format, is
    // fetched but not an asset.
    assert!(matches!(
        asset_admission("A URDF model of another arm."),
        Admission::NoName
    ));
    assert!(matches!(
        asset_admission("A model of the SO-101 arm."),
        Admission::NoFormat
    ));
}

#[test]
fn a_dataset_without_a_readable_info_json_is_skipped_with_the_reason() {
    // A dataset whose revision carries no readable meta/info.json is listed
    // as skipped with the reason, never silently dropped — and a readable
    // pair becomes a manifest entry with sha-pinned URLs.
    let skipped = FetchedDataset {
        repo: "someone/so101-noinfo".to_owned(),
        sha: WIDENED_DATASET_SHA.to_owned(),
        card: Some("---\nlicense: apache-2.0\n---\n".to_owned()),
        info: None,
    };
    match dataset_pins(&skipped, RETRIEVED) {
        FetchOutcome::Note(SearchNote::SkippedDataset { repo, reason }) => {
            assert_eq!(repo, "someone/so101-noinfo");
            assert_eq!(reason, "no readable meta/info.json");
        }
        FetchOutcome::Note(SearchNote::NotAnAsset { .. }) => {
            panic!("a dataset is never a not-an-asset note")
        }
        FetchOutcome::Node { .. } => panic!("no readable meta/info.json must skip the dataset"),
    }

    let fetched = fetched_dataset("someone/so101-foo", "so100_follower");
    let FetchOutcome::Node { entry, pins } = dataset_pins(&fetched, RETRIEVED) else {
        panic!("a readable card and info.json must make a node");
    };
    assert_eq!(
        text(&entry, "id", "entry").expect("id"),
        "someone/so101-foo"
    );
    assert_eq!(text(&entry, "kind", "entry").expect("kind"), "Dataset");
    assert_eq!(
        text(&entry, "label", "entry").expect("label"),
        "someone/so101-foo dataset"
    );
    assert_eq!(
        text(&entry, "source_url", "entry").expect("source_url"),
        "https://huggingface.co/datasets/someone/so101-foo"
    );
    assert_eq!(
        text(&entry, "info_json_url", "entry").expect("info_json_url"),
        format!(
            "https://huggingface.co/datasets/someone/so101-foo/blob/{WIDENED_DATASET_SHA}/meta/info.json"
        )
    );
    assert_eq!(
        text(&entry, "card", "entry").expect("card"),
        "search/hf/someone/so101-foo/README.md"
    );
    assert_eq!(
        text(&entry, "info_json", "entry").expect("info_json"),
        "search/hf/someone/so101-foo/info.json"
    );
    assert_eq!(pins.len(), 2, "the card and the info.json pins");

    // A dataset whose revision carries no readable card is skipped with
    // that reason too; nothing is fetched as a node without its pins.
    let no_card = FetchedDataset {
        repo: "someone/so101-nocard".to_owned(),
        sha: WIDENED_DATASET_SHA.to_owned(),
        card: None,
        info: Some("{}".to_owned()),
    };
    match dataset_pins(&no_card, RETRIEVED) {
        FetchOutcome::Note(SearchNote::SkippedDataset { reason, .. }) => {
            assert_eq!(reason, "no readable README.md");
        }
        FetchOutcome::Note(SearchNote::NotAnAsset { .. }) => {
            panic!("a dataset is never a not-an-asset note")
        }
        FetchOutcome::Node { .. } => panic!("no readable README.md must skip the dataset"),
    }
}

#[test]
fn a_repository_without_asset_evidence_is_fetched_but_not_an_asset() {
    // A repository whose README states no asset format, or names no SO-101,
    // is listed as fetched but not an asset; an admitted one becomes a
    // SimulationAsset entry with its evidence pins, its license file
    // recorded only when the revision carries a readable one.
    let plain = FetchedRepo {
        full_name: "someone/plain-repo".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: "Just some code.".to_owned(),
        license: Some(APACHE_HEADER.to_owned()),
    };
    match repo_pins(&plain, RETRIEVED) {
        FetchOutcome::Note(SearchNote::NotAnAsset { repo, reason }) => {
            assert_eq!(repo, "someone/plain-repo");
            assert_eq!(reason, "README states no MJCF or URDF asset format");
        }
        FetchOutcome::Note(SearchNote::SkippedDataset { .. }) => {
            panic!("a repository is never a skipped-dataset note")
        }
        FetchOutcome::Node { .. } => panic!("no asset format means not an asset"),
    }

    let no_name = FetchedRepo {
        full_name: "someone/other-urdf".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: "A URDF model of another arm.".to_owned(),
        license: None,
    };
    match repo_pins(&no_name, RETRIEVED) {
        FetchOutcome::Note(SearchNote::NotAnAsset { reason, .. }) => {
            assert_eq!(reason, "README names no SO-101");
        }
        FetchOutcome::Note(SearchNote::SkippedDataset { .. }) => {
            panic!("a repository is never a skipped-dataset note")
        }
        FetchOutcome::Node { .. } => panic!("no SO-101 name means not an asset"),
    }

    let admitted = FetchedRepo {
        full_name: "someone/so101-urdf".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: WIDENED_ASSET_README.to_owned(),
        license: None,
    };
    let FetchOutcome::Node { entry, pins } = repo_pins(&admitted, RETRIEVED) else {
        panic!("a README with format and name must make an asset node");
    };
    assert_eq!(
        text(&entry, "id", "entry").expect("id"),
        "someone/so101-urdf"
    );
    assert_eq!(
        text(&entry, "kind", "entry").expect("kind"),
        "SimulationAsset"
    );
    assert_eq!(
        text(&entry, "label", "entry").expect("label"),
        "someone/so101-urdf simulation asset (URDF)"
    );
    assert_eq!(
        text(&entry, "source_url", "entry").expect("source_url"),
        format!("https://github.com/someone/so101-urdf/tree/{WIDENED_ASSET_SHA}")
    );
    assert_eq!(
        text(&entry, "readme", "entry").expect("readme"),
        "search/github/someone/so101-urdf/README.md"
    );
    assert!(
        entry.get("license_file").is_none(),
        "no readable LICENSE means no license file is recorded"
    );
    assert_eq!(
        text(&entry, "readme_url", "entry").expect("readme_url"),
        format!("https://github.com/someone/so101-urdf/blob/{WIDENED_ASSET_SHA}/README.md")
    );
    assert_eq!(pins.len(), 1, "the README pin only");

    // With a readable LICENSE the license file is recorded with its pin.
    let licensed = FetchedRepo {
        license: Some(APACHE_HEADER.to_owned()),
        ..admitted
    };
    let FetchOutcome::Node { entry, pins } = repo_pins(&licensed, RETRIEVED) else {
        panic!("the licensed asset should still make a node");
    };
    assert_eq!(
        text(&entry, "license_file", "entry").expect("license_file"),
        "search/github/someone/so101-urdf/LICENSE"
    );
    assert_eq!(pins.len(), 2, "the README and LICENSE pins");
}

#[test]
fn the_fetch_notes_render_sorted_and_never_reach_parquet() {
    // The fetch-time facts print after the answer, sorted by repository id,
    // skipped datasets first; they are fetch-time facts no Parquet table
    // carries, so `ask-search` never prints them.
    let notes = [
        SearchNote::NotAnAsset {
            repo: "someone/plain-b".to_owned(),
            reason: "README states no MJCF or URDF asset format".to_owned(),
        },
        SearchNote::SkippedDataset {
            repo: "someone/so101-noinfo-b".to_owned(),
            reason: "no readable meta/info.json".to_owned(),
        },
        SearchNote::SkippedDataset {
            repo: "someone/so101-noinfo-a".to_owned(),
            reason: "no readable meta/info.json".to_owned(),
        },
        SearchNote::NotAnAsset {
            repo: "someone/plain-a".to_owned(),
            reason: "README names no SO-101".to_owned(),
        },
    ];
    assert_eq!(
        render_notes(&notes),
        "Skipped datasets:\n  \
         someone/so101-noinfo-a: no readable meta/info.json\n  \
         someone/so101-noinfo-b: no readable meta/info.json\n\
         Fetched but not assets:\n  \
         someone/plain-a: README names no SO-101\n  \
         someone/plain-b: README states no MJCF or URDF asset format\n"
    );
    assert_eq!(render_notes(&[]), "", "no notes print no sections");
}

#[test]
fn many_conflicted_datasets_record_unique_sorted_conflicts() {
    // Three synthetic so100_follower datasets whose own names say so101: the
    // conflict kind repeats, every (id, subject) pair is unique per
    // subject, and the Parquet conflicts table stays sorted.
    let (dir, pins_dir, mut entries) = widened_pins("many-conflicts");
    let _guard = TempDirGuard(dir);
    for repo in ["someone/so101-a", "someone/so101-b", "someone/so101-c"] {
        let fetched = fetched_dataset(repo, "so100_follower");
        let FetchOutcome::Node { entry, pins } = dataset_pins(&fetched, RETRIEVED) else {
            panic!("a readable dataset must make a node");
        };
        write_pins(&pins_dir, &pins);
        entries.push(entry);
    }
    fs::write(format!("{pins_dir}/manifest.json"), pins_manifest(entries))
        .expect("the widened manifest should be writable");
    let doc = rebuild_document(&pins_dir).expect("the widened pins should rebuild");

    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array");
    assert_eq!(conflicts.len(), 3, "one conflict per conflicted dataset");
    let pairs: Vec<(&str, &str)> = conflicts
        .iter()
        .map(|conflict| {
            (
                text(conflict, "id", "conflict").expect("conflict id"),
                text(conflict, "subject", "conflict").expect("subject"),
            )
        })
        .collect();
    for (id, _) in &pairs {
        assert_eq!(
            *id, "dataset-robot-type",
            "one conflict kind, many subjects"
        );
    }
    let mut unique = pairs.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        pairs.len(),
        "the (id, subject) pairs are unique"
    );
    assert_eq!(
        pairs[1].1, "robot type of someone/so101-b",
        "the subject carries the dataset's own repository name"
    );

    // The Parquet conflicts table stays deterministic: one row per claim,
    // sorted by all five columns.
    let table_path = format!(
        "{}/priora-conflicts-{}-many.parquet",
        std::env::temp_dir().display(),
        std::process::id()
    );
    write_table(
        &table_path,
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");
    let rows = read_table(&table_path).expect("the conflicts table should read back");
    let keys: Vec<[String; 5]> = rows
        .iter()
        .map(|row| {
            [
                row_text(row, "conflict_id", "row")
                    .expect("conflict_id")
                    .to_owned(),
                row_text(row, "subject", "row").expect("subject").to_owned(),
                row_text(row, "status", "row").expect("status").to_owned(),
                row_text(row, "claim_value", "row")
                    .expect("claim_value")
                    .to_owned(),
                row_text(row, "claim_source_url", "row")
                    .expect("claim_source_url")
                    .to_owned(),
            ]
        })
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "the conflicts table must stay sorted");
    assert_eq!(keys.len(), 6, "three conflicts, two claims each");
    let _ = fs::remove_file(&table_path);
}

#[test]
fn a_widened_search_slice_answers_the_unlinked_with_conflict_rows() {
    // The offline widened slice, assembled through the search builders
    // themselves: one linked dataset, one dataset whose name says so101 while
    // its info.json says so100_follower, one URDF asset citing two
    // different derivation source commits, one skipped dataset, and one repository
    // fetched but not an asset. The rebuild decides every edge and conflict
    // from the pins — no edge for the conflicted dataset, none for the
    // asset — and `ask-search` answers the widened questions on the recorded
    // tables: the linked row, the unlinked-with-conflict rows with both
    // claims, and every unresolved conflict.
    let (dir, pins_dir, mut entries) = widened_pins("answer");
    let _guard = TempDirGuard(dir.clone());
    let mut notes: Vec<SearchNote> = Vec::new();

    let linked = fetched_dataset("someone/so101-linked", "so101_follower");
    let FetchOutcome::Node { entry, pins } = dataset_pins(&linked, RETRIEVED) else {
        panic!("the linked dataset should make a node");
    };
    write_pins(&pins_dir, &pins);
    entries.push(entry);

    let conflicted = fetched_dataset("someone/so100-so101-mix", "so100_follower");
    let FetchOutcome::Node { entry, pins } = dataset_pins(&conflicted, RETRIEVED) else {
        panic!("the conflicted dataset should make a node");
    };
    write_pins(&pins_dir, &pins);
    entries.push(entry);

    let skipped = FetchedDataset {
        repo: "someone/so101-noinfo".to_owned(),
        sha: WIDENED_DATASET_SHA.to_owned(),
        card: Some("---\nlicense: apache-2.0\n---\n".to_owned()),
        info: None,
    };
    match dataset_pins(&skipped, RETRIEVED) {
        FetchOutcome::Note(note) => notes.push(note),
        FetchOutcome::Node { .. } => panic!("no readable info.json must skip the dataset"),
    }

    let asset = FetchedRepo {
        full_name: "someone/so101-urdf".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: WIDENED_ASSET_README.to_owned(),
        license: None,
    };
    let FetchOutcome::Node { entry, pins } = repo_pins(&asset, RETRIEVED) else {
        panic!("the URDF asset should make a node");
    };
    write_pins(&pins_dir, &pins);
    entries.push(entry);

    let plain = FetchedRepo {
        full_name: "someone/plain-repo".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: "Just some code.".to_owned(),
        license: Some(APACHE_HEADER.to_owned()),
    };
    match repo_pins(&plain, RETRIEVED) {
        FetchOutcome::Note(note) => notes.push(note),
        FetchOutcome::Node { .. } => panic!("no asset evidence means not an asset"),
    }

    fs::write(format!("{pins_dir}/manifest.json"), pins_manifest(entries))
        .expect("the widened manifest should be writable");
    let doc = rebuild_document(&pins_dir).expect("the widened pins should rebuild");

    // Only the linked dataset's `uses` edge: a conflict never turns into an
    // edge, and the asset's README asserts none.
    let edge_facts: Vec<(&str, &str, &str)> = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array")
        .iter()
        .map(|edge| {
            (
                text(edge, "from", "edge").expect("from"),
                text(edge, "relation", "edge").expect("relation"),
                text(edge, "asserting_source", "edge").expect("asserting_source"),
            )
        })
        .collect();
    let linked_info_url = format!(
        "https://huggingface.co/datasets/someone/so101-linked/blob/{WIDENED_DATASET_SHA}/meta/info.json"
    );
    assert_eq!(
        edge_facts,
        vec![("someone/so101-linked", "uses", linked_info_url.as_str())],
        "no edge may touch the conflicted dataset or the unlinked asset"
    );

    // Two conflicts: dataset-robot-type is resolved in favour of the declared
    // structured field, while menagerie-upstream-commit stays unresolved.
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array");
    assert_eq!(conflicts.len(), 2);
    for conflict in conflicts {
        let id = text(conflict, "id", "conflict").expect("id");
        let expected_status = if id == "dataset-robot-type" {
            "resolved"
        } else {
            "unresolved"
        };
        assert_eq!(
            text(conflict, "status", "conflict").expect("status"),
            expected_status
        );
        assert!(conflict.get("winner").is_none());
        let claims = conflict
            .get("claims")
            .and_then(Json::as_arr)
            .expect("claims array");
        assert_eq!(claims.len(), 2, "both claims stay recorded");
    }

    // The recorded tables answer the widened questions.
    let out_dir = format!("{dir}/tables");
    fs::create_dir_all(&out_dir).expect("the temp table directory should be creatable");
    write_table(
        &format!("{out_dir}/nodes.parquet"),
        &nodes_table(&doc).expect("the nodes should tabulate"),
    )
    .expect("the nodes table should write");
    write_table(
        &format!("{out_dir}/edges.parquet"),
        &edges_table(&doc).expect("the edges should tabulate"),
    )
    .expect("the edges table should write");
    write_table(
        &format!("{out_dir}/conflicts.parquet"),
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");

    let answer = run(&args(&["ask-search", out_dir.as_str()]))
        .expect("ask-search on the widened tables should answer");
    let asset_readme_url =
        format!("https://github.com/someone/so101-urdf/blob/{WIDENED_ASSET_SHA}/README.md");
    let expected = format!(
        "Linked to SO-101 (Ontographia intents on Relate):\n  \
         uses      someone/so101-linked  someone/so101-linked dataset\n    \
         asserting_source: {linked_info_url}\n\
         Models derived from datasets linked to SO-101: none\n\
         Unlinked but named SO-101:\n  \
         someone/so100-so101-mix  someone/so100-so101-mix dataset\n  \
         someone/so101-urdf  someone/so101-urdf simulation asset (URDF)\n    \
         conflict: [menagerie-upstream-commit] upstream commit of so101-urdf someone/so101-urdf URDF\n    \
         claim: {WIDENED_DERIVATION_SHA} (MJCF derivation step 1)\n      \
         source_url: {asset_readme_url}\n    \
         claim: {WIDENED_SECOND_DERIVATION_SHA} (MJCF derivation step 2)\n      \
         source_url: {asset_readme_url}\n\
         Unresolved conflicts:\n  \
         [menagerie-upstream-commit] upstream commit of so101-urdf someone/so101-urdf URDF\n    \
         status: unresolved\n    \
         claim: {WIDENED_DERIVATION_SHA} (MJCF derivation step 1)\n      \
         source_url: {asset_readme_url}\n    \
         claim: {WIDENED_SECOND_DERIVATION_SHA} (MJCF derivation step 2)\n      \
         source_url: {asset_readme_url}\n"
    );
    assert_eq!(
        answer, expected,
        "the widened answer lists the linked row, the unlinked-with-conflict rows with both claims, and the unresolved conflicts"
    );
    // The linked dataset and the Robot itself never appear unlinked: the
    // exact equality above pins it, and this reads it out plainly.
    let (_, unlinked) = answer
        .split_once("Unlinked but named SO-101:\n")
        .expect("the answer carries the unlinked section");
    let unlinked = unlinked
        .split_once("Unresolved conflicts:")
        .expect("the conflicts close the answer")
        .0;
    assert!(
        !unlinked.contains("someone/so101-linked"),
        "a linked dataset may never be listed unlinked:\n{unlinked}"
    );
    assert!(
        !unlinked.contains("SO-101 follower"),
        "the robot itself is not a fetched asset"
    );

    // The fetch notes list the skipped dataset and the not-an-asset
    // repository, sorted, and only `live-search` prints them.
    assert_eq!(
        render_notes(&notes),
        "Skipped datasets:\n  \
         someone/so101-noinfo: no readable meta/info.json\n\
         Fetched but not assets:\n  \
         someone/plain-repo: README states no MJCF or URDF asset format\n"
    );
}

#[test]
fn ask_search_on_the_committed_pins_lists_the_plain_unlinked_dataset() {
    // The committed pins' own widened answer: the linked rows `ask` prints,
    // the svla dataset as one plain unlinked row (its robot-type conflict is
    // resolved), and no unresolved conflicts.
    let out = rebuilt_snapshot("ask-search-pins");
    let doc = parsed_file(&out);
    let dir = format!(
        "{}/priora-ask-search-{}-pins",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _tables = TempDirGuard(dir.clone());
    fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
    write_table(
        &format!("{dir}/nodes.parquet"),
        &nodes_table(&doc).expect("the nodes should tabulate"),
    )
    .expect("the nodes table should write");
    write_table(
        &format!("{dir}/edges.parquet"),
        &edges_table(&doc).expect("the edges should tabulate"),
    )
    .expect("the edges table should write");
    write_table(
        &format!("{dir}/conflicts.parquet"),
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");

    let answer = run(&args(&["ask-search", dir.as_str()]))
        .expect("ask-search on the committed pins' tables should answer");
    let expected = format!(
        "Linked to SO-101 (Ontographia intents on Relate):\n  \
         describes {ASSET_ID}  {ASSET_LABEL}\n    \
         asserting_source: {MENAGERIE_README_URL}\n  \
         uses      {ARASH_DATASET}  arash2060/so101-generalist-pretrain-v1 dataset\n    \
         asserting_source: {DATASET2_INFO_URL}\n\
         Models derived from datasets linked to SO-101: none\n\
         Unlinked but named SO-101:\n  \
         {SVLA_DATASET}  lerobot/svla_so101_pickplace dataset\n{}",
        unresolved_conflicts_block()
    );
    assert_eq!(
        answer, expected,
        "ask-search keeps ask's linked rows and adds the plain unlinked row"
    );
    // The linked Menagerie asset never appears unlinked: its `describes`
    // edge keeps it in the linked section.
    let (_, unlinked) = answer
        .split_once("Unlinked but named SO-101:\n")
        .expect("the answer carries the unlinked section");
    let unlinked = unlinked
        .split_once("Unresolved conflicts:")
        .expect("the conflicts close the answer")
        .0;
    assert!(
        !unlinked.contains(ASSET_ID),
        "a linked asset may never be listed unlinked:\n{unlinked}"
    );
    let _ = fs::remove_file(&out);
}

#[test]
fn the_in_process_compile_equals_each_golden_unlinked_intent() {
    // The golden compiled files were written by the v0.1.11 release
    // binary; compiling the same committed intents in-process must agree
    // with them, and each golden query must reach the conflict through the
    // dispute relationship while its NOT EXISTS keeps linked nodes out.
    let ontology_path = format!(
        "{}/ontology/lineage.native.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let ontology = ontographia_adapters::load_ontology_from_path(&ontology_path)
        .expect("the committed ontology should load");
    let engine = ontographia_core::engine::Engine::new(ontology);
    for name in UNLINKED_INTENTS {
        let raw = fs::read_to_string(format!(
            "{}/intents/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|error| panic!("intent '{name}' should be readable: {error}"));
        let intent: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("intent '{name}' should be valid JSON: {error}"));
        let emitted = engine
            .build_from_json(&intent, ontographia_core::emit::Dialect::Cypher25)
            .unwrap_or_else(|error| panic!("intent '{name}' should compile: {error}"));
        let compiled = serde_json::json!({"query": emitted.query, "params": emitted.params});
        let golden_raw = fs::read_to_string(format!(
            "{}/tests/golden/intents/{name}.compiled.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|error| panic!("golden file for '{name}' should be readable: {error}"));
        let golden: serde_json::Value = serde_json::from_str(&golden_raw).unwrap_or_else(|error| {
            panic!("golden file for '{name}' should be valid JSON: {error}")
        });
        assert_eq!(
            compiled, golden,
            "the in-process compile must equal the release-binary golden file"
        );
        let query = golden["query"]
            .as_str()
            .unwrap_or_else(|| panic!("golden file for '{name}' should carry a query string"));
        assert!(
            query.contains("(conflict:Conflict)-[:disputes_"),
            "the golden query for '{name}' must traverse the dispute relationship:\n{query}"
        );
        assert!(
            query.contains("conflict.status = $") && query.contains("NOT EXISTS { MATCH "),
            "the golden query for '{name}' must filter the conflict unresolved and keep linked nodes out:\n{query}"
        );
    }
    let unlinked = compile_unlinked_intents().expect("the committed intents should compile");
    assert_eq!(
        unlinked.len(),
        UNLINKED_INTENTS.len(),
        "one compiled intent per committed unlinked intent"
    );
    for intent in &unlinked {
        assert_eq!(
            intent.robot_id, "SO-101",
            "the unlinked intents pin the same robot"
        );
    }
}

#[test]
fn live_search_and_ask_search_follow_the_arity_conventions() {
    for command in ["live-search", "ask-search"] {
        let error = run(&args(&[command]))
            .err()
            .unwrap_or_else(|| panic!("'{command}' with no argument should fail"));
        assert!(error.contains("needs exactly one argument"), "{error}");
        assert!(error.contains("Usage:"), "{error}");

        let error = run(&args(&[command, "a", "b"]))
            .err()
            .unwrap_or_else(|| panic!("'{command}' with two arguments should fail"));
        assert!(error.contains("needs exactly one argument"), "{error}");
    }

    let error = run(&args(&["ask-search", "fixtures/does-not-exist"]))
        .expect_err("ask-search on a missing directory should fail");
    assert!(error.contains("cannot read parquet"), "{error}");
}

#[test]
fn live_search_refuses_to_write_into_fixtures_before_any_fetch() {
    // The refusal is lexical and runs before the first fetch, so the guard
    // costs no network and leaves no directory behind — including inside
    // `fixtures/`, whose recordings are committed by hand.
    for inside in ["fixtures", "fixtures/live-search-guard", "./fixtures/x"] {
        let error = run(&args(&["live-search", inside]))
            .err()
            .unwrap_or_else(|| panic!("live-search into '{inside}' should fail"));
        assert!(
            error.contains("inside the committed 'fixtures/' directory"),
            "{error}"
        );
    }
    assert!(
        !std::path::Path::new("fixtures/live-search-guard").exists(),
        "the refused run must leave no directory behind"
    );
}

// ---- the #57 follow-up: offline request budgets and dispute-edge rules ----

// The recorded shas the offline fetch-path test pins the six sources'
// revisions at, so the URLs one full-cap run issues are exactly the ones
// the real run does. The five files the committed pins carry are served
// as those committed bytes; the table-cleanup card and info.json and the
// smolvla3 card the committed pins do not carry are the synthetic
// constants the model-edge tests already use.
const OFFLINE_ROBOT_SHA: &str = "141aea7bcac2744d92998e30268c413202a56f96";
const OFFLINE_MENAGERIE_SHA: &str = "79a68d43c43bf2a2b281495be4c0fe7759506db2";
const OFFLINE_SVLA_SHA: &str = "f641879e22172be7e8161d5e6c1503c2d2feb657";
const OFFLINE_ARASH_SHA: &str = "d9fd943b692b8c10ad07017377f65162a9d3d661";
const OFFLINE_TABLE_SHA: &str = "f9b5e3f004d4dceee8bc8efbaf55cd013e46b707";
const OFFLINE_MODEL_SHA: &str = "cf30e8f10940fcc0dd63c40b0fa15db21f878b91";

// One committed pin file, read as the canned body the offline transport
// serves for the URL that pin's own source states.
fn committed_pin(relative: &str) -> String {
    fs::read_to_string(format!(
        "{}/fixtures/pins/{relative}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap_or_else(|error| panic!("committed pin '{relative}' should be readable: {error}"))
}

// The dataset search listing the committed search's request gets: the
// first two entries are duplicates of sources `live` already fetches —
// kept out rather than fetched again — followed by ten fresh public
// ungated datasets, so the run takes its full cap of ten after skipping
// the duplicates.
fn offline_hf_listing() -> String {
    let mut entries = vec![
        r#"{"id": "lerobot/svla_so101_pickplace", "private": false, "gated": false}"#.to_owned(),
        r#"{"id": "arash2060/so101-generalist-pretrain-v1", "private": false, "gated": false}"#
            .to_owned(),
    ];
    for index in 1..=10 {
        entries.push(format!(
            r#"{{"id": "someone/so101-d{index:02}", "private": false, "gated": false}}"#
        ));
    }
    format!("[\n  {}\n]", entries.join(",\n  "))
}

// The repository search listing the committed search's request gets: two
// pinned duplicates first, then three fresh repositories, so the run
// takes its full cap of three after skipping them. The listing carries
// more items than the request's own per_page: the fetch loop's cap is
// what the run must hold to, and this is the body that takes it fully.
fn offline_github_listing() -> String {
    r#"{"items": [
  {"full_name": "TheRobotStudio/SO-ARM100"},
  {"full_name": "google-deepmind/mujoco_menagerie"},
  {"full_name": "someone/so101-urdf-a"},
  {"full_name": "someone/so101-urdf-b"},
  {"full_name": "someone/so101-urdf-c"}
]}"#
    .to_owned()
}

// Every URL one full-cap run fetches, with the body the real run would
// read: the six pinned sources at their recorded shas, then the search
// half's two listings and its ten datasets' and three repositories'
// files. A URL the run fetches that this map does not carry fails the
// fake transport, so the run can never fall through to curl.
fn offline_fetch_bodies() -> BTreeMap<String, String> {
    let mut bodies: BTreeMap<String, String> = BTreeMap::new();
    let mut serve = |url: &str, body: String| {
        bodies.insert(url.to_owned(), body);
    };

    // The six pinned sources: two GitHub revision requests, four
    // Hugging Face ones, the robot's LICENSE, the Menagerie asset's two
    // files, the three datasets' cards and info.jsons, and the model
    // card — the same kinds of files the committed pins hold.
    serve(
        "https://api.github.com/repos/TheRobotStudio/SO-ARM100/commits/HEAD",
        format!("{{\"sha\": \"{OFFLINE_ROBOT_SHA}\"}}"),
    );
    serve(
        "https://api.github.com/repos/google-deepmind/mujoco_menagerie/commits?path=robotstudio_so101&per_page=1",
        format!("[{{\"sha\": \"{OFFLINE_MENAGERIE_SHA}\"}}]"),
    );
    serve(
        "https://huggingface.co/api/datasets/lerobot/svla_so101_pickplace",
        format!("{{\"sha\": \"{OFFLINE_SVLA_SHA}\"}}"),
    );
    serve(
        "https://huggingface.co/api/datasets/arash2060/so101-generalist-pretrain-v1",
        format!("{{\"sha\": \"{OFFLINE_ARASH_SHA}\"}}"),
    );
    serve(
        "https://huggingface.co/api/datasets/youliangtan/so101-table-cleanup",
        format!("{{\"sha\": \"{OFFLINE_TABLE_SHA}\"}}"),
    );
    serve(
        "https://huggingface.co/api/models/DozenDucc/smolvla3",
        format!("{{\"sha\": \"{OFFLINE_MODEL_SHA}\"}}"),
    );
    serve(
        &format!(
            "https://raw.githubusercontent.com/TheRobotStudio/SO-ARM100/{OFFLINE_ROBOT_SHA}/LICENSE"
        ),
        committed_pin("so-arm100/LICENSE"),
    );
    serve(
        &format!(
            "https://raw.githubusercontent.com/google-deepmind/mujoco_menagerie/{OFFLINE_MENAGERIE_SHA}/robotstudio_so101/README.md"
        ),
        committed_pin("robotstudio_so101/README.md"),
    );
    serve(
        &format!(
            "https://raw.githubusercontent.com/google-deepmind/mujoco_menagerie/{OFFLINE_MENAGERIE_SHA}/robotstudio_so101/LICENSE"
        ),
        committed_pin("robotstudio_so101/LICENSE"),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/resolve/{OFFLINE_SVLA_SHA}/README.md"
        ),
        committed_pin("svla_so101_pickplace/README.md"),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/resolve/{OFFLINE_SVLA_SHA}/meta/info.json"
        ),
        committed_pin("svla_so101_pickplace/info.json"),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1/resolve/{OFFLINE_ARASH_SHA}/README.md"
        ),
        committed_pin("so101-generalist-pretrain-v1/README.md"),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1/resolve/{OFFLINE_ARASH_SHA}/meta/info.json"
        ),
        committed_pin("so101-generalist-pretrain-v1/info.json"),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/resolve/{OFFLINE_TABLE_SHA}/README.md"
        ),
        MODEL_DATASET_CARD.to_owned(),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/resolve/{OFFLINE_TABLE_SHA}/meta/info.json"
        ),
        MODEL_DATASET_INFO.to_owned(),
    );
    serve(
        &format!("https://huggingface.co/DozenDucc/smolvla3/resolve/{OFFLINE_MODEL_SHA}/README.md"),
        CARD_DATASETS_STRING.to_owned(),
    );

    // The search half: the two listing requests, then each fresh
    // dataset's revision, card, and info.json — a plain card and an
    // info.json that declares no robot_type, so no rule asserts anything
    // for them — and each fresh repository's revision, README, and
    // LICENSE.
    let definition = load_committed_search().expect("the committed search should load");
    serve(&hf_datasets_search_url(&definition), offline_hf_listing());
    serve(
        &github_repositories_search_url(&definition),
        offline_github_listing(),
    );
    for index in 1..=10 {
        let repo = format!("someone/so101-d{index:02}");
        serve(
            &format!("https://huggingface.co/api/datasets/{repo}"),
            format!("{{\"sha\": \"{WIDENED_DATASET_SHA}\"}}"),
        );
        serve(
            &format!(
                "https://huggingface.co/datasets/{repo}/resolve/{WIDENED_DATASET_SHA}/README.md"
            ),
            MODEL_DATASET_CARD.to_owned(),
        );
        serve(
            &format!(
                "https://huggingface.co/datasets/{repo}/resolve/{WIDENED_DATASET_SHA}/meta/info.json"
            ),
            "{\"codebase_version\": \"v3.0\"}".to_owned(),
        );
    }
    for repo in [
        "someone/so101-urdf-a",
        "someone/so101-urdf-b",
        "someone/so101-urdf-c",
    ] {
        serve(
            &format!("https://api.github.com/repos/{repo}/commits/HEAD"),
            format!("{{\"sha\": \"{WIDENED_ASSET_SHA}\"}}"),
        );
        serve(
            &format!("https://raw.githubusercontent.com/{repo}/{WIDENED_ASSET_SHA}/README.md"),
            WIDENED_ASSET_README.to_owned(),
        );
        serve(
            &format!("https://raw.githubusercontent.com/{repo}/{WIDENED_ASSET_SHA}/LICENSE"),
            APACHE_HEADER.to_owned(),
        );
    }
    bodies
}

// The fake transport: every URL recorded, every body served out of the
// canned map, and any URL the map does not carry an error — never curl.
fn offline_transport(
    bodies: BTreeMap<String, String>,
    log: Rc<RefCell<Vec<String>>>,
) -> impl Fn(&str) -> Result<String, String> {
    move |url| {
        log.borrow_mut().push(url.to_owned());
        bodies.get(url).cloned().ok_or_else(|| {
            format!("error: the offline transport serves no canned body for '{url}'")
        })
    }
}

// The host of an https URL: between the scheme and the first '/'.
fn url_host(url: &str) -> &str {
    let rest = url.strip_prefix("https://").unwrap_or(url);
    &rest[..rest.find('/').unwrap_or(rest.len())]
}

#[test]
fn a_full_cap_offline_live_search_stays_within_the_documented_request_budget() {
    // The whole live-search fetch path — the six pinned sources, the ten
    // datasets and three repositories a full-cap search takes, the
    // rebuild, the tables, and the answer — against a fake transport that
    // records every URL and serves canned bodies. No network: a URL the
    // canned bodies do not carry fails the run instead of reaching curl.
    let out_dir = format!(
        "{}/priora-live-search-offline-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _out = TempDirGuard(out_dir.clone());

    let recorded = Rc::new(RefCell::new(Vec::new()));
    let guard = install_fetch_hook(offline_transport(offline_fetch_bodies(), recorded.clone()));
    let answer = live_search_fetch_and_answer(&out_dir)
        .expect("the offline full-cap live-search run should answer");
    let first_run: Vec<String> = recorded.borrow().clone();

    // The answer proves the fetch path ran all the way through: the
    // linked rows the pinned sources assert and the unlinked rows the
    // search-fetched conflicted assets add.
    assert!(answer.contains("Linked to SO-101"), "{answer}");
    assert!(answer.contains("Unlinked but named SO-101:\n"), "{answer}");
    assert!(answer.contains("someone/so101-urdf-a"), "{answer}");

    // The documented ceiling, held as a count over the recorded URLs
    // whose host is api.github.com.
    let mut rest_requests: Vec<String> = first_run
        .iter()
        .filter(|url| url_host(url) == "api.github.com")
        .cloned()
        .collect();
    assert!(
        rest_requests.len() <= GITHUB_REST_REQUESTS_CEILING,
        "one full-cap live-search run issued {} GitHub REST requests, over the documented \
         ceiling of {}: {rest_requests:?}",
        rest_requests.len(),
        GITHUB_REST_REQUESTS_CEILING,
    );

    // The six requests the worst-case comment documents, exactly: the
    // two pinned revisions, the one search, and one revision HEAD per
    // repository at the cap's ceiling.
    let definition = load_committed_search().expect("the committed search should load");
    let mut expected_rest = vec![
        "https://api.github.com/repos/TheRobotStudio/SO-ARM100/commits/HEAD".to_owned(),
        "https://api.github.com/repos/google-deepmind/mujoco_menagerie/commits?path=robotstudio_so101&per_page=1"
            .to_owned(),
        github_repositories_search_url(&definition),
        "https://api.github.com/repos/someone/so101-urdf-a/commits/HEAD".to_owned(),
        "https://api.github.com/repos/someone/so101-urdf-b/commits/HEAD".to_owned(),
        "https://api.github.com/repos/someone/so101-urdf-c/commits/HEAD".to_owned(),
    ];
    rest_requests.sort();
    expected_rest.sort();
    assert_eq!(
        rest_requests, expected_rest,
        "the full-cap run must issue exactly the GitHub REST requests the worst-case comment documents"
    );

    // raw.githubusercontent.com file fetches are recorded — the three
    // pinned files plus a README and a LICENSE per search repository —
    // but their host is not api.github.com, so none of them counted
    // against the REST ceiling above.
    let raw_files = first_run
        .iter()
        .filter(|url| url_host(url) == "raw.githubusercontent.com")
        .count();
    assert_eq!(
        raw_files, 9,
        "the documented raw file fetches, none of them a REST request"
    );

    // The rest of the documented worst case, held the same way: the
    // Hugging Face API and resolver requests the run stays within.
    let hf_api = first_run
        .iter()
        .filter(|url| url.starts_with("https://huggingface.co/api/"))
        .count();
    assert_eq!(
        hf_api, 15,
        "4 pinned revisions + 1 search + 10 per-dataset revisions"
    );
    let hf_resolver = first_run
        .iter()
        .filter(|url| url_host(url) == "huggingface.co" && url.contains("/resolve/"))
        .count();
    assert_eq!(hf_resolver, 27, "7 pinned + 2 per search dataset");
    assert_eq!(
        first_run.len(),
        57,
        "the whole documented worst case: 6 GitHub REST + 15 Hugging Face API + 27 resolver + 9 raw"
    );

    // The guard's drop restores the curl default, so no later run can
    // keep the fake fetcher.
    drop(guard);
    assert!(
        !fetch_hook_installed(),
        "a dropped guard must restore the curl default, so a second run cannot keep the fake fetcher"
    );

    // The second run, after the first guard dropped, answers through a
    // fresh fake of its own — not the one the first run used: the second
    // recording matches the first URL for URL, and the first recording
    // never grew.
    let recorded_again = Rc::new(RefCell::new(Vec::new()));
    let guard = install_fetch_hook(offline_transport(
        offline_fetch_bodies(),
        recorded_again.clone(),
    ));
    let answer_again = live_search_fetch_and_answer(&out_dir)
        .expect("the second offline full-cap run should answer");
    drop(guard);
    let second_run: Vec<String> = recorded_again.borrow().clone();
    assert_eq!(
        second_run, first_run,
        "the second run must fetch through its own fake, recording the same deterministic requests"
    );
    assert_eq!(
        recorded.borrow().len(),
        first_run.len(),
        "the first run's recording must not grow while the second run fetches"
    );
    assert!(
        !fetch_hook_installed(),
        "the second guard's drop restores the curl default too"
    );
    assert!(
        answer_again.contains("Unlinked but named SO-101:\n"),
        "{answer_again}"
    );
}

// A repository README whose own text is the only place SO-101 is named:
// the admission evidence the graph keeps, while the repository's own URL
// and label carry neither spelling. Like the search-fetched URDF page it
// cites two different derivation source commits, so the rebuild records the
// upstream-commit conflict while no edge ever touches the asset.
const UNNAMED_ASSET_README: &str = "\
# someone/robot-description\n\
\n\
A URDF model for the SO-101 arm.\n\
\n\
## Overview\n\
\n\
Derived from the [publicly available\n\
URDF](https://github.com/TheRobotStudio/SO-ARM100/blob/3333333333333333333333333333333333333333/Simulation/SO101/so101_new_calib.xml#L1).\n\
\n\
## derivation steps\n\
\n\
1. Copied `so101_new_calib.xml` (commit SHA 4444444444444444444444444444444444444444).\n\
2. Copied `so101_new_calib.xml` again (commit SHA 5555555555555555555555555555555555555555).\n\
";

// A repository README that also names the robot the manifest lists, so
// the asset it admits carries a `describes` edge: linked, its own
// upstream-commit conflict notwithstanding — a linked asset may never
// appear in the unlinked section.
const LINKED_ASSET_README: &str = "\
# someone/linked-asset\n\
\n\
A URDF description for the SO-101 arm, describing The Robot Studio SO101 robot (TheRobotStudio/SO-ARM100).\n\
\n\
## Overview\n\
\n\
Derived from the [publicly available\n\
URDF](https://github.com/TheRobotStudio/SO-ARM100/blob/3333333333333333333333333333333333333333/Simulation/SO101/so101_new_calib.xml#L1).\n\
\n\
## derivation steps\n\
\n\
1. Copied `so101_new_calib.xml` (commit SHA 4444444444444444444444444444444444444444).\n\
2. Copied `so101_new_calib.xml` again (commit SHA 5555555555555555555555555555555555555555).\n\
";

// One widened scenario taken from its fetched nodes through the rebuild
// to the recorded-table answer: write the pins under the temp pins
// directory, write the manifest over the robot entry plus the fetched
// nodes, rebuild, tabulate the three tables, and answer `ask-search` on
// them — (the rebuilt document, the answer) — with the whole temp
// directory removed on every exit.
fn widened_scenario(tag: &str, fetched: Vec<Json>, pins: Vec<(String, String)>) -> (Json, String) {
    let (dir, pins_dir, mut entries) = widened_pins(tag);
    let _guard = TempDirGuard(dir.clone());
    write_pins(&pins_dir, &pins);
    entries.extend(fetched);
    fs::write(format!("{pins_dir}/manifest.json"), pins_manifest(entries))
        .expect("the widened manifest should be writable");
    let doc = rebuild_document(&pins_dir).expect("the widened pins should rebuild");

    let out_dir = format!("{dir}/tables");
    fs::create_dir_all(&out_dir).expect("the temp table directory should be creatable");
    write_table(
        &format!("{out_dir}/nodes.parquet"),
        &nodes_table(&doc).expect("the nodes should tabulate"),
    )
    .expect("the nodes table should write");
    write_table(
        &format!("{out_dir}/edges.parquet"),
        &edges_table(&doc).expect("the edges should tabulate"),
    )
    .expect("the edges table should write");
    write_table(
        &format!("{out_dir}/conflicts.parquet"),
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");
    let answer = run(&args(&["ask-search", out_dir.as_str()]))
        .expect("ask-search on the widened tables should answer");
    (doc, answer)
}

#[test]
fn a_readme_named_asset_without_the_spelling_still_gets_its_dispute_edge() {
    // A SimulationAsset admitted only because its README names SO-101 —
    // its own URL and label carry neither spelling — records an
    // unresolved conflict, and the dispute edge must still be drawn, or
    // the asset would vanish from the unlinked-with-conflict answer. A
    // linked asset (one with a `describes` edge) stays out of that
    // section, its own conflict notwithstanding.
    let unnamed = FetchedRepo {
        full_name: "someone/robot-description".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: UNNAMED_ASSET_README.to_owned(),
        license: None,
    };
    let FetchOutcome::Node { entry, pins } = repo_pins(&unnamed, RETRIEVED) else {
        panic!("a README that names SO-101 and states a format must make an asset node");
    };
    // The premise: the node's own URL and label name no SO-101 spelling.
    let source_url = text(&entry, "source_url", "entry").expect("source_url");
    let label = text(&entry, "label", "entry").expect("label");
    assert!(
        !names_so101(source_url, label),
        "the premise: neither '{source_url}' nor '{label}' names SO-101"
    );
    let mut fetched = vec![entry];
    let mut all_pins = pins;

    let linked = FetchedRepo {
        full_name: "someone/linked-asset".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: LINKED_ASSET_README.to_owned(),
        license: None,
    };
    let FetchOutcome::Node { entry, pins } = repo_pins(&linked, RETRIEVED) else {
        panic!("the linked asset's README should make an asset node too");
    };
    fetched.push(entry);
    all_pins.extend(pins);

    let (doc, answer) = widened_scenario("dispute-asset", fetched, all_pins);

    // The rebuild: both assets record the upstream-commit disagreement,
    // and only the linked one carries an edge.
    let subjects: Vec<&str> = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array")
        .iter()
        .map(|conflict| text(conflict, "subject", "conflict").expect("subject"))
        .collect();
    assert!(
        subjects.contains(&"upstream commit of robot-description someone/robot-description URDF"),
        "the README-named asset records its upstream-commit conflict: {subjects:?}"
    );
    assert!(
        subjects.contains(&"upstream commit of linked-asset someone/linked-asset URDF"),
        "the linked asset records its own: {subjects:?}"
    );
    let edge_facts: Vec<(&str, &str, &str)> = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array")
        .iter()
        .map(|edge| {
            (
                text(edge, "from", "edge").expect("from"),
                text(edge, "to", "edge").expect("to"),
                text(edge, "relation", "edge").expect("relation"),
            )
        })
        .collect();
    assert_eq!(
        edge_facts,
        vec![("someone/linked-asset", "SO-101", "describes")],
        "the linked asset describes the robot; no edge may touch the README-named asset"
    );

    // The answer: the dispute edge is drawn to the asset the conflict
    // identifies, so it appears unlinked with its conflict, while the
    // linked asset stays in the linked section only.
    let (_, unlinked) = answer
        .split_once("Unlinked but named SO-101:\n")
        .expect("the answer carries the unlinked section");
    let unlinked = unlinked
        .split_once("Unresolved conflicts:")
        .expect("the conflicts close the answer")
        .0;
    assert!(
        unlinked.contains("someone/robot-description"),
        "the README-named asset must appear in the unlinked-with-conflict answer:\n{unlinked}"
    );
    assert!(
        unlinked.contains(
            "[menagerie-upstream-commit] upstream commit of robot-description someone/robot-description URDF"
        ),
        "its dispute edge draws the conflict it carries:\n{unlinked}"
    );
    assert!(
        !unlinked.contains("someone/linked-asset"),
        "a linked asset may never be listed unlinked:\n{unlinked}"
    );
    assert!(
        answer.contains("describes someone/linked-asset"),
        "the linked asset stays in the linked section:\n{answer}"
    );
}

#[test]
fn a_hyphenated_so_101_dataset_gets_its_conflict_and_dispute_edge() {
    // A dataset whose own name uses the hyphenated `so-101` spelling —
    // the matcher the dataset rule and the dispute-edge rule now share —
    // with `robot_type` so100_follower: the rebuild records the
    // dataset-robot-type disagreement, the dispute edge is drawn, and
    // the unlinked answer lists the row.
    let teleop = fetched_dataset("someone/so-101-teleop", "so100_follower");
    let FetchOutcome::Node { entry, pins } = dataset_pins(&teleop, RETRIEVED) else {
        panic!("a readable card and info.json must make a node");
    };
    let source_url = text(&entry, "source_url", "entry").expect("source_url");
    let label = text(&entry, "label", "entry").expect("label");
    assert!(
        names_so101(source_url, label),
        "the hyphenated spelling must name SO-101: '{source_url}' / '{label}'"
    );

    let (doc, answer) = widened_scenario("dispute-dataset", vec![entry], pins);

    // The rebuild records the disagreement the dataset's own name makes,
    // both claims with it, and no edge touches the dataset: a conflict is
    // not an assertion.
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array");
    let conflict = conflicts
        .iter()
        .find(|conflict| {
            text(conflict, "id", "conflict")
                .map(|id| id == "dataset-robot-type")
                .unwrap_or(false)
        })
        .expect("the hyphenated dataset's robot-type conflict must be recorded");
    assert_eq!(
        text(conflict, "subject", "conflict").expect("subject"),
        "robot type of someone/so-101-teleop"
    );
    assert_eq!(
        text(conflict, "status", "conflict").expect("status"),
        "resolved"
    );
    assert_eq!(
        text(conflict, "resolution_rule", "conflict").expect("resolution_rule"),
        "declared_structured_field_over_inferred_from_name"
    );
    let claims = conflict
        .get("claims")
        .and_then(Json::as_arr)
        .expect("claims array");
    assert_eq!(claims.len(), 2, "both claims stay recorded");
    assert!(
        doc.get("edges")
            .and_then(Json::as_arr)
            .expect("edges array")
            .is_empty(),
        "a conflict claim must not turn into an edge"
    );

    // The answer: the hyphenated dataset stays unlinked (name-inferred SO-101
    // never overrides the declared so100_follower value) and appears as an
    // unlinked SO-101-named candidate.
    let (_, unlinked) = answer
        .split_once("Unlinked but named SO-101:\n")
        .expect("the answer carries the unlinked section");
    let unlinked = unlinked
        .split_once("Unresolved conflicts:")
        .expect("the conflicts close the answer")
        .0;
    assert!(
        unlinked.contains("someone/so-101-teleop"),
        "the hyphenated dataset must appear in the unlinked section:\n{unlinked}"
    );
}

#[test]
fn collect_search_live_after_dataset_preflight_leaks_no_overlay() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-dataset-revision.json"
    ))
    .replace("so101-dataset-revision-example", "zz-live-probe")
    .replace(
        "f9b5e3f004d4dceee8bc8efbaf55cd013e46b707",
        "cccccccccccccccccccccccccccccccccccccccc",
    );
    let tmp_overlay = format!(
        "{}/priora-live-probe-overlay-{}.json",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fs::write(&tmp_overlay, raw).expect("write probe overlay");
    let preflight_out =
        crate::preflight::preflight_bundle(&dir, &tmp_overlay).expect("dataset preflight");
    let _ = fs::remove_file(&tmp_overlay);
    assert!(preflight_out.contains("local:zz-live-probe"));

    let out_bundle = format!(
        "{}/priora-collect-search-live-leak-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out_bundle);
    let _guard_dir = TempDirGuard(out_bundle.clone());
    let recorded = Rc::new(RefCell::new(Vec::new()));
    let _fetch = install_fetch_hook(offline_transport(offline_fetch_bodies(), recorded));
    let summary = crate::collect_search::collect_search_live(&out_bundle, "offline-scheduled")
        .expect("offline collect-search live");
    assert!(
        summary.contains("Collected offline-scheduled:"),
        "{summary}"
    );
    for entry in fs::read_dir(&out_bundle).expect("read bundle dir") {
        let path = entry.expect("entry").path();
        let bytes = fs::read(&path).expect("read bundle file");
        for needle in ["zz-live-probe", "local:", "cccccccccccccccc"] {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                "{} must not contain {needle:?}",
                path.display()
            );
        }
    }
}

#[test]
fn normalize_license_maps_explicit_spdx_and_never_guesses_unknowns() {
    use crate::front_matter::normalize_license;

    assert_eq!(normalize_license("apache-2.0"), Some("Apache-2.0"));
    assert_eq!(normalize_license("Apache-2.0"), Some("Apache-2.0"));
    assert_eq!(normalize_license("APACHE-2.0"), Some("Apache-2.0"));
    assert_eq!(normalize_license("\"apache-2.0\""), Some("Apache-2.0"));
    assert_eq!(normalize_license("mit"), Some("MIT"));
    assert_eq!(normalize_license("MIT"), Some("MIT"));
    assert_eq!(normalize_license("bsd-3-clause"), Some("BSD-3-Clause"));
    assert_eq!(normalize_license("cc-by-4.0"), Some("CC-BY-4.0"));

    // Unrecognised or ambiguous strings must stay None (never guessed).
    assert_eq!(normalize_license(""), None);
    assert_eq!(normalize_license("other"), None);
    assert_eq!(normalize_license("unknown"), None);
    assert_eq!(normalize_license("gpl-3.0"), None);
    assert_eq!(normalize_license("custom-vendor-1.0"), None);
}

#[test]
fn collection_normalises_license_and_keeps_raw_column_and_query_matches_both_sources() {
    use crate::json::string_value;

    let dir = format!(
        "{}/priora-license-norm-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&dir);
    let _guard = TempDirGuard(dir.clone());
    let pins_dir = format!("{dir}/pins");
    let parquet_dir = format!("{dir}/parquet");
    fs::create_dir_all(format!("{pins_dir}/so-arm100")).expect("robot pins dir");
    fs::create_dir_all(format!("{pins_dir}/ds-apache")).expect("ds-apache dir");
    fs::create_dir_all(format!("{pins_dir}/ds-unknown")).expect("ds-unknown dir");
    fs::create_dir_all(format!("{pins_dir}/ds-missing")).expect("ds-missing dir");
    fs::create_dir_all(&parquet_dir).expect("parquet dir");

    fs::write(
        format!("{pins_dir}/so-arm100/LICENSE"),
        "Apache License\nVersion 2.0, January 2004\n",
    )
    .expect("robot license");
    fs::write(
        format!("{pins_dir}/ds-apache/README.md"),
        "---\nlicense: apache-2.0\n---\n# Dataset A\n",
    )
    .expect("ds-apache card");
    fs::write(
        format!("{pins_dir}/ds-unknown/README.md"),
        "---\nlicense: custom-vendor-1.0\n---\n# Dataset B\n",
    )
    .expect("ds-unknown card");
    fs::write(
        format!("{pins_dir}/ds-missing/README.md"),
        "# Dataset C without front matter\n",
    )
    .expect("ds-missing card");
    let info_json = r#"{"codebase_version":"v3.0","robot_type":"so101_follower"}"#;
    for ds in ["ds-apache", "ds-unknown", "ds-missing"] {
        fs::write(format!("{pins_dir}/{ds}/info.json"), info_json).expect("info.json");
    }

    let manifest = crate::json::obj(vec![(
        "nodes",
        Json::Arr(vec![
            crate::json::obj(vec![
                ("id", string_value("SO-101")),
                ("kind", string_value("Robot")),
                ("label", string_value("SO-101 robot")),
                (
                    "source_url",
                    string_value("https://github.com/TheRobotStudio/SO-ARM100"),
                ),
                ("retrieved_at", string_value(RETRIEVED)),
                ("license_file", string_value("so-arm100/LICENSE")),
            ]),
            crate::json::obj(vec![
                ("id", string_value("org/ds-apache")),
                ("kind", string_value("Dataset")),
                ("label", string_value("org/ds-apache dataset")),
                (
                    "source_url",
                    string_value("https://huggingface.co/datasets/org/ds-apache"),
                ),
                ("retrieved_at", string_value(RETRIEVED)),
                (
                    "info_json_url",
                    string_value(
                        "https://huggingface.co/datasets/org/ds-apache/blob/0000000000000000000000000000000000000000/meta/info.json",
                    ),
                ),
                ("card", string_value("ds-apache/README.md")),
                ("info_json", string_value("ds-apache/info.json")),
            ]),
            crate::json::obj(vec![
                ("id", string_value("org/ds-unknown")),
                ("kind", string_value("Dataset")),
                ("label", string_value("org/ds-unknown dataset")),
                (
                    "source_url",
                    string_value("https://huggingface.co/datasets/org/ds-unknown"),
                ),
                ("retrieved_at", string_value(RETRIEVED)),
                (
                    "info_json_url",
                    string_value(
                        "https://huggingface.co/datasets/org/ds-unknown/blob/0000000000000000000000000000000000000000/meta/info.json",
                    ),
                ),
                ("card", string_value("ds-unknown/README.md")),
                ("info_json", string_value("ds-unknown/info.json")),
            ]),
            crate::json::obj(vec![
                ("id", string_value("org/ds-missing")),
                ("kind", string_value("Dataset")),
                ("label", string_value("org/ds-missing dataset")),
                (
                    "source_url",
                    string_value("https://huggingface.co/datasets/org/ds-missing"),
                ),
                ("retrieved_at", string_value(RETRIEVED)),
                (
                    "info_json_url",
                    string_value(
                        "https://huggingface.co/datasets/org/ds-missing/blob/0000000000000000000000000000000000000000/meta/info.json",
                    ),
                ),
                ("card", string_value("ds-missing/README.md")),
                ("info_json", string_value("ds-missing/info.json")),
            ]),
        ]),
    )]);
    fs::write(
        format!("{pins_dir}/manifest.json"),
        crate::json::serialize_snapshot(&manifest),
    )
    .expect("manifest.json");

    let doc = crate::rebuild::rebuild_document(&pins_dir).expect("rebuild succeeds");
    let schema_check = check_snapshot_texts(&crate::json::serialize_snapshot(&doc))
        .expect("rebuilt snapshot conforms to schema");
    assert!(schema_check.contains("OK"), "{schema_check}");

    let nodes = crate::parquet::nodes_table(&doc).expect("nodes_table");
    let edges = crate::parquet::edges_table(&doc).expect("edges_table");
    let conflicts = crate::parquet::conflicts_table(&doc).expect("conflicts_table");
    crate::parquet::write_table(&format!("{parquet_dir}/nodes.parquet"), &nodes)
        .expect("write nodes");
    crate::parquet::write_table(&format!("{parquet_dir}/edges.parquet"), &edges)
        .expect("write edges");
    crate::parquet::write_table(&format!("{parquet_dir}/conflicts.parquet"), &conflicts)
        .expect("write conflicts");

    // 1. Parquet stores normalised `license` and raw `license_raw`, keeping unknown/missing `null`.
    let read_nodes =
        crate::parquet::read_table(&format!("{parquet_dir}/nodes.parquet")).expect("read nodes");
    let cell = |id: &str, col: &str| -> Option<String> {
        read_nodes
            .iter()
            .find(|row| {
                row.iter()
                    .any(|(k, v)| k == "id" && v.as_deref() == Some(id))
            })
            .and_then(|row| row.iter().find(|(k, _)| k == col))
            .and_then(|(_, v)| v.clone())
    };
    assert_eq!(
        cell("org/ds-apache", "license").as_deref(),
        Some("Apache-2.0")
    );
    assert_eq!(
        cell("org/ds-apache", "license_raw").as_deref(),
        Some("apache-2.0")
    );
    assert_eq!(cell("SO-101", "license").as_deref(), Some("Apache-2.0"));
    assert_eq!(cell("SO-101", "license_raw").as_deref(), Some("Apache-2.0"));
    assert_eq!(cell("org/ds-unknown", "license"), None);
    assert_eq!(
        cell("org/ds-unknown", "license_raw").as_deref(),
        Some("custom-vendor-1.0")
    );
    assert_eq!(cell("org/ds-missing", "license"), None);
    assert_eq!(cell("org/ds-missing", "license_raw"), None);

    // 2. A filter `license == "Apache-2.0"` returns both the HF dataset (`apache-2.0`) and the robot (`Apache-2.0`),
    //    and excludes unknown/missing licences.
    let dataset_intent_path = format!("{dir}/dataset_apache_intent.json");
    fs::write(
        &dataset_intent_path,
        r#"{
  "start": {"class": "Dataset", "alias": "d"},
  "filter": [{"alias": "d", "property": "license", "op": "eq", "value": "Apache-2.0"}],
  "return": [
    {"alias": "d", "property": "id", "as_name": "id"},
    {"alias": "d", "property": "license", "as_name": "license"},
    {"alias": "d", "property": "license_raw", "as_name": "license_raw"}
  ],
  "order_by": {"alias": "id", "descending": false}
}"#,
    )
    .expect("write dataset intent");
    let dataset_out = crate::query::query_parquet_dir(&parquet_dir, &dataset_intent_path)
        .expect("query dataset intent");
    let dataset_rows: Vec<serde_json::Value> =
        serde_json::from_str(dataset_out.trim()).expect("parse dataset rows");
    assert_eq!(
        dataset_rows.len(),
        1,
        "only ds-apache should match: {dataset_out}"
    );
    assert_eq!(dataset_rows[0]["id"], "org/ds-apache");
    assert_eq!(dataset_rows[0]["license"], "Apache-2.0");
    assert_eq!(dataset_rows[0]["license_raw"], "apache-2.0");

    let robot_intent_path = format!("{dir}/robot_apache_intent.json");
    fs::write(
        &robot_intent_path,
        r#"{
  "start": {"class": "Robot", "alias": "r"},
  "filter": [{"alias": "r", "property": "license", "op": "eq", "value": "Apache-2.0"}],
  "return": [
    {"alias": "r", "property": "id", "as_name": "id"},
    {"alias": "r", "property": "license", "as_name": "license"},
    {"alias": "r", "property": "license_raw", "as_name": "license_raw"}
  ]
}"#,
    )
    .expect("write robot intent");
    let robot_out = crate::query::query_parquet_dir(&parquet_dir, &robot_intent_path)
        .expect("query robot intent");
    let robot_rows: Vec<serde_json::Value> =
        serde_json::from_str(robot_out.trim()).expect("parse robot rows");
    assert_eq!(robot_rows.len(), 1, "robot should match: {robot_out}");
    assert_eq!(robot_rows[0]["id"], "SO-101");
    assert_eq!(robot_rows[0]["license"], "Apache-2.0");
    assert_eq!(robot_rows[0]["license_raw"], "Apache-2.0");

    // 3. Unfiltered Dataset query confirms unknown/missing licences stay JSON `null`.
    let all_datasets_intent_path = format!("{dir}/all_datasets_intent.json");
    fs::write(
        &all_datasets_intent_path,
        r#"{
  "start": {"class": "Dataset", "alias": "d"},
  "return": [
    {"alias": "d", "property": "id", "as_name": "id"},
    {"alias": "d", "property": "license", "as_name": "license"},
    {"alias": "d", "property": "license_raw", "as_name": "license_raw"}
  ],
  "order_by": {"alias": "id", "descending": false}
}"#,
    )
    .expect("write all datasets intent");
    let all_out = crate::query::query_parquet_dir(&parquet_dir, &all_datasets_intent_path)
        .expect("query all datasets");
    let all_rows: Vec<serde_json::Value> =
        serde_json::from_str(all_out.trim()).expect("parse all rows");
    assert_eq!(all_rows.len(), 3);
    // ds-apache
    assert_eq!(all_rows[0]["id"], "org/ds-apache");
    assert_eq!(all_rows[0]["license"], "Apache-2.0");
    assert_eq!(all_rows[0]["license_raw"], "apache-2.0");
    // ds-missing
    assert_eq!(all_rows[1]["id"], "org/ds-missing");
    assert_eq!(all_rows[1]["license"], serde_json::Value::Null);
    assert_eq!(all_rows[1]["license_raw"], serde_json::Value::Null);
    // ds-unknown
    assert_eq!(all_rows[2]["id"], "org/ds-unknown");
    assert_eq!(all_rows[2]["license"], serde_json::Value::Null);
    assert_eq!(all_rows[2]["license_raw"], "custom-vendor-1.0");
}

#[test]
fn so101_ros_physical_ai_prose_description_is_linked_in_ask_search() {
    // Issue #113: legalaspro/so101-ros-physical-ai's README states URDF and
    // SO-101, and its LICENSE states Apache-2.0. Its Full SO-101 description
    // line is prose evidence for `describes`, recorded as stated_in_prose
    // with the README as source; `ask-search` lists the asset as linked.
    assert_so101_ros_physical_ai_linkage(
        "prose",
        "\
# SO-101 ROS Physical AI\n\n\
Complete ROS 2 stack for the SO-101 robot arm in a leader/follower configuration.\n\n\
| **URDF/Xacro Model** | Full SO-101 description with STL meshes |\n\n\
Follow the [LeRobot SO-101 guide](https://huggingface.co/docs/lerobot/so101) to assemble and configure the arms.\n",
        true,
    );
}

#[test]
fn so101_ros_physical_ai_name_only_readme_stays_unlinked_in_ask_search() {
    assert_so101_ros_physical_ai_linkage(
        "name-only",
        "\
# SO-101 ROS Physical AI\n\n\
Complete ROS 2 stack for the SO-101 robot arm in a leader/follower configuration.\n\n\
| **URDF/Xacro Model** | STL meshes |\n\n\
Follow the [LeRobot SO-101 guide](https://huggingface.co/docs/lerobot/so101) to assemble and configure the arms.\n",
        false,
    );
}

fn assert_so101_ros_physical_ai_linkage(tag: &str, readme: &str, expect_describes: bool) {
    let sha = "58318c905a2c61289fa907de85cb8473322fbe68";
    let license = "                                 Apache License\n                           Version 2.0, January 2004\n";
    let fetched = FetchedRepo {
        full_name: "legalaspro/so101-ros-physical-ai".to_owned(),
        sha: sha.to_owned(),
        readme: readme.to_owned(),
        license: Some(license.to_owned()),
    };

    let outcome = repo_pins(&fetched, PINNED_RETRIEVED);
    let FetchOutcome::Node { entry, pins } = outcome else {
        panic!("legalaspro/so101-ros-physical-ai must be admitted as a SimulationAsset");
    };

    // Build a self-contained pins directory with the committed robot +
    // Menagerie asset plus legalaspro/so101-ros-physical-ai, no network.
    let pins_dir = format!(
        "{}/priora-issue-113-pins-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _pins_guard = TempDirGuard(pins_dir.clone());
    fs::create_dir_all(&pins_dir).expect("create temp pins dir");
    let committed_pins = format!("{}/fixtures/pins", env!("CARGO_MANIFEST_DIR"));
    for rel in [
        "so-arm100/README.md",
        "so-arm100/LICENSE",
        "robotstudio_so101/README.md",
        "robotstudio_so101/LICENSE",
    ] {
        let dst = format!("{pins_dir}/{rel}");
        if let Some(parent) = std::path::Path::new(&dst).parent() {
            fs::create_dir_all(parent).expect("create pin parent");
        }
        fs::copy(format!("{committed_pins}/{rel}"), dst).expect("copy committed pin");
    }
    for (rel, body) in &pins {
        let dst = format!("{pins_dir}/{rel}");
        if let Some(parent) = std::path::Path::new(&dst).parent() {
            fs::create_dir_all(parent).expect("create search pin parent");
        }
        fs::write(dst, body).expect("write search pin");
    }

    let manifest_raw = fs::read_to_string(format!("{committed_pins}/manifest.json"))
        .expect("read committed manifest");
    let manifest_doc = Parser::new(&manifest_raw)
        .parse()
        .expect("parse committed manifest");
    let Json::Obj(manifest_fields) = manifest_doc else {
        panic!("manifest must be an object");
    };
    let mut sources = manifest_fields
        .into_iter()
        .find_map(|(k, v)| match (k.as_str(), v) {
            ("nodes", Json::Arr(items)) => Some(items),
            _ => None,
        })
        .expect("manifest nodes")
        .into_iter()
        .filter(|s| {
            matches!(
                s.get("kind").and_then(Json::as_str),
                Some("Robot" | "SimulationAsset")
            )
        })
        .collect::<Vec<_>>();
    sources.push(entry);
    fs::write(format!("{pins_dir}/manifest.json"), pins_manifest(sources))
        .expect("write temp manifest");

    let snapshot = rebuild_document(&pins_dir).expect("rebuild temp pins");

    let nodes = snapshot.get("nodes").and_then(Json::as_arr).expect("nodes");
    let asset_node = nodes
        .iter()
        .find(|n| n.get("id").and_then(Json::as_str) == Some("legalaspro/so101-ros-physical-ai"))
        .expect("SimulationAsset node for legalaspro/so101-ros-physical-ai");
    assert_eq!(
        asset_node.get("kind").and_then(Json::as_str),
        Some("SimulationAsset")
    );
    assert_eq!(
        asset_node.get("format").and_then(Json::as_str),
        Some("URDF")
    );
    assert_eq!(
        asset_node.get("license").and_then(Json::as_str),
        Some("Apache-2.0")
    );

    let menagerie_node = node_with_id(&snapshot, ASSET_ID);
    assert_eq!(
        menagerie_node
            .get("describes_evidence_kind")
            .and_then(Json::as_str),
        Some(ClaimEvidenceKind::StatedInProse.as_str())
    );
    assert_eq!(
        menagerie_node
            .get("describes_asserting_source")
            .and_then(Json::as_str),
        Some(MENAGERIE_README_URL)
    );

    let edges = snapshot.get("edges").and_then(Json::as_arr).expect("edges");
    let menagerie_edge = edges
        .iter()
        .find(|edge| {
            edge.get("from").and_then(Json::as_str) == Some(ASSET_ID)
                && edge.get("to").and_then(Json::as_str) == Some("SO-101")
                && edge.get("relation").and_then(Json::as_str) == Some("describes")
        })
        .expect("robotstudio_so101 still emits describes -> SO-101");
    assert_eq!(
        menagerie_edge
            .get("asserting_source")
            .and_then(Json::as_str),
        Some(MENAGERIE_README_URL)
    );

    let asset_edges: Vec<&Json> = edges
        .iter()
        .filter(|edge| {
            edge.get("from").and_then(Json::as_str) == Some("legalaspro/so101-ros-physical-ai")
        })
        .collect();
    if expect_describes {
        assert_eq!(asset_edges.len(), 1, "the prose statement emits one edge");
        let edge = asset_edges[0];
        assert_eq!(edge.get("to").and_then(Json::as_str), Some("SO-101"));
        assert_eq!(
            edge.get("relation").and_then(Json::as_str),
            Some("describes")
        );
        let readme_url =
            format!("https://github.com/legalaspro/so101-ros-physical-ai/blob/{sha}/README.md");
        assert_eq!(
            edge.get("asserting_source").and_then(Json::as_str),
            Some(readme_url.as_str())
        );
        assert_eq!(
            asset_node
                .get("describes_evidence_kind")
                .and_then(Json::as_str),
            Some(ClaimEvidenceKind::StatedInProse.as_str())
        );
        assert_eq!(
            asset_node
                .get("describes_asserting_source")
                .and_then(Json::as_str),
            Some(readme_url.as_str())
        );
    } else {
        assert!(
            asset_edges.is_empty(),
            "a name-only README must not emit a describes edge"
        );
        assert!(asset_node.get("describes_evidence_kind").is_none());
        assert!(asset_node.get("describes_asserting_source").is_none());
    }

    // Write Parquet tables and run ask-search offline.
    let parquet_dir = format!(
        "{}/priora-issue-113-parquet-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _parquet_guard = TempDirGuard(parquet_dir.clone());
    fs::create_dir_all(&parquet_dir).expect("create temp parquet dir");
    write_table(
        &format!("{parquet_dir}/nodes.parquet"),
        &nodes_table(&snapshot).expect("nodes table"),
    )
    .expect("write nodes.parquet");
    write_table(
        &format!("{parquet_dir}/edges.parquet"),
        &edges_table(&snapshot).expect("edges table"),
    )
    .expect("write edges.parquet");
    write_table(
        &format!("{parquet_dir}/conflicts.parquet"),
        &conflicts_table(&snapshot).expect("conflicts table"),
    )
    .expect("write conflicts.parquet");

    let answer = crate::ask_search::ask_search_parquet_dir(&parquet_dir)
        .expect("ask-search on temp parquet dir");
    let (linked_section, unlinked_tail) = answer
        .split_once("Unlinked but named SO-101:")
        .expect("Unlinked but named SO-101 section");
    let unlinked_section = unlinked_tail
        .split_once("Unresolved conflicts:")
        .map(|(head, _)| head)
        .unwrap_or(unlinked_tail);

    assert!(
        linked_section.contains("describes robotstudio_so101"),
        "robotstudio_so101 must appear in Linked to SO-101:\n{linked_section}"
    );
    if expect_describes {
        assert!(
            linked_section.contains("describes legalaspro/so101-ros-physical-ai"),
            "the prose-describing asset must appear in Linked to SO-101:\n{linked_section}"
        );
        assert!(
            !unlinked_section.contains("legalaspro/so101-ros-physical-ai"),
            "a linked asset must not appear in Unlinked but named SO-101:\n{unlinked_section}"
        );
    } else {
        assert!(
            !linked_section.contains("legalaspro/so101-ros-physical-ai"),
            "a name-only asset must not appear in Linked to SO-101:\n{linked_section}"
        );
        assert!(
            unlinked_section.contains("legalaspro/so101-ros-physical-ai"),
            "a name-only SimulationAsset must appear in Unlinked but named SO-101:\n{unlinked_section}"
        );
    }
    assert!(
        !unlinked_section.contains("robotstudio_so101"),
        "linked SimulationAsset must not appear in Unlinked but named SO-101:\n{unlinked_section}"
    );
}

#[test]
fn rebuild_comments_do_not_claim_license_is_stored_exactly_as_written() {
    let rebuild_src = include_str!("rebuild.rs");
    assert!(
        !rebuild_src.contains("license is the card's front-matter value exactly as written"),
        "src/rebuild.rs still contains stale comment claiming license is stored exactly as written"
    );
    assert!(
        !rebuild_src.contains("The license is the card's front-matter value exactly as written"),
        "src/rebuild.rs still contains stale comment claiming The license is stored exactly as written"
    );
}

#[test]
fn license_raw_is_bounded_to_maximum_length_on_collection_and_validation() {
    use crate::bundle::validate_bundle_rows;

    let dir = format!(
        "{}/priora-license-raw-max-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&dir);
    let _guard = TempDirGuard(dir.clone());
    let pins_dir = format!("{dir}/pins");
    let parquet_dir = format!("{dir}/parquet");
    fs::create_dir_all(format!("{pins_dir}/so-arm100")).expect("robot pins dir");
    fs::create_dir_all(format!("{pins_dir}/ds-long")).expect("ds-long dir");
    fs::create_dir_all(&parquet_dir).expect("parquet dir");

    fs::write(
        format!("{pins_dir}/so-arm100/LICENSE"),
        "Apache License\nVersion 2.0, January 2004\n",
    )
    .expect("robot license");
    fs::write(
        format!("{pins_dir}/so-arm100/README.md"),
        "See [URDF](https://github.com/TheRobotStudio/SO-ARM100/blob/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/Simulation/SO101/so101_new_calib.urdf)\n",
    )
    .expect("robot readme");
    let long_license = "x".repeat(500);
    fs::write(
        format!("{pins_dir}/ds-long/README.md"),
        format!("---\nlicense: {long_license}\n---\n"),
    )
    .expect("ds-long readme");
    fs::write(
        format!("{pins_dir}/ds-long/info.json"),
        r#"{"codebase_version": "v2.0", "robot_type": "so101_follower"}"#,
    )
    .expect("ds-long info.json");

    let manifest = r#"{
  "nodes": [
    {
      "id": "SO-101",
      "kind": "Robot",
      "label": "SO-101",
      "source_url": "https://github.com/TheRobotStudio/SO-ARM100",
      "retrieved_at": "2026-11-29T00:00:00Z",
      "license_file": "so-arm100/LICENSE"
    },
    {
      "id": "org/ds-long",
      "kind": "Dataset",
      "label": "DS Long",
      "source_url": "https://huggingface.co/datasets/org/ds-long",
      "retrieved_at": "2026-11-29T00:00:00Z",
      "info_json_url": "https://huggingface.co/datasets/org/ds-long/blob/0000000000000000000000000000000000000000/meta/info.json",
      "card": "ds-long/README.md",
      "info_json": "ds-long/info.json"
    }
  ]
}"#;
    fs::write(format!("{pins_dir}/manifest.json"), manifest).expect("manifest");
    let doc = crate::rebuild::rebuild_document(&pins_dir).expect("rebuild");
    let nodes = crate::parquet::nodes_table(&doc).expect("nodes_table");
    let ds_row = crate::parquet::table_rows(&nodes)
        .into_iter()
        .find(|row| {
            row.iter()
                .any(|(k, v)| k == "id" && v.as_deref() == Some("org/ds-long"))
        })
        .expect("ds-long row");
    let raw_val = ds_row
        .iter()
        .find(|(k, _)| k == "license_raw")
        .and_then(|(_, v)| v.as_deref())
        .expect("license_raw present");
    assert!(
        raw_val.chars().count() <= 256,
        "license_raw exceeded max length 256: len={}",
        raw_val.chars().count()
    );

    let oversize_row = vec![
        ("id".to_owned(), Some("org/ds-long".to_owned())),
        ("kind".to_owned(), Some("Dataset".to_owned())),
        ("label".to_owned(), Some("DS Long".to_owned())),
        (
            "source_url".to_owned(),
            Some("https://huggingface.co/datasets/org/ds-long".to_owned()),
        ),
        (
            "retrieved_at".to_owned(),
            Some("2026-11-29T00:00:00Z".to_owned()),
        ),
        ("license_raw".to_owned(), Some(long_license)),
        (
            "info_json_url".to_owned(),
            Some("https://huggingface.co/datasets/org/ds-long/raw/main/meta/info.json".to_owned()),
        ),
    ];
    let violations = validate_bundle_rows(&[oversize_row], &[], &[]);
    assert!(
        violations
            .iter()
            .any(|v| v.contains("license_raw") && v.contains("maximum length")),
        "expected license_raw max-length violation, got {violations:?}"
    );
}

#[test]
fn recorded_fixture_parquet_matches_production_writer_bytes() {
    // Every committed recorded Parquet table except the explicit Snappy read
    // fixture must be byte-identical to reading it and writing it back through
    // the production writer, so a later re-record cannot diverge on column
    // order or encoding.
    let fixtures = format!("{}/fixtures", env!("CARGO_MANIFEST_DIR"));
    let mut paths = Vec::new();
    visit_parquet_files(std::path::Path::new(&fixtures), &mut paths);
    paths.sort();
    assert!(
        !paths.is_empty(),
        "the fixtures tree must contain recorded Parquet tables"
    );
    let scratch = format!(
        "{}/priora-production-parquet-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _guard = TempDirGuard(scratch.clone());
    fs::create_dir_all(&scratch).expect("create rewrite scratch");
    let mut mismatches = Vec::new();
    for path in &paths {
        let relative_path = path.strip_prefix(&fixtures).expect("fixture path");
        if is_explicit_snappy_read_fixture(relative_path) {
            continue;
        }
        let relative = relative_path.display().to_string();
        let path_str = path.to_str().expect("utf-8 path");
        let rows = read_table(path_str)
            .unwrap_or_else(|error| panic!("cannot read fixtures/{relative}: {error}"));
        let present = read_table_column_names(path_str)
            .unwrap_or_else(|error| panic!("cannot read columns of fixtures/{relative}: {error}"));
        let table = table_with_production_columns_named(
            path.file_name()
                .and_then(|name| name.to_str())
                .expect("file name"),
            &present,
            &rows,
        )
        .unwrap_or_else(|error| panic!("fixtures/{relative}: {error}"));
        let rewritten = format!("{scratch}/{}", relative.replace('/', "__"));
        if let Some(parent) = std::path::Path::new(&rewritten).parent() {
            fs::create_dir_all(parent).expect("rewrite parent");
        }
        write_table(&rewritten, &table)
            .unwrap_or_else(|error| panic!("cannot rewrite fixtures/{relative}: {error}"));
        let committed = fs::read(path).expect("committed bytes");
        let produced = fs::read(&rewritten).expect("produced bytes");
        if committed != produced {
            mismatches.push(format!("fixtures/{relative}"));
        }
    }
    assert!(
        mismatches.is_empty(),
        "these recorded tables are not byte-identical to a production-writer rewrite: {}",
        mismatches.join(", ")
    );
}

// Identity of the committed Snappy read fixture, compared by path
// components so a backslash-separated relative path still matches.
fn is_explicit_snappy_read_fixture(relative: &std::path::Path) -> bool {
    const EXPECTED: &[&str] = &["bundles", "so101-search-snappy", "conflicts.parquet"];
    let mut parts = Vec::new();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return false;
        };
        let Some(name) = name.to_str() else {
            return false;
        };
        // On hosts where '\' is not a separator, a Windows-style display
        // string is a single Normal component; split it so the match is
        // independent of the host separator.
        parts.extend(name.split('\\').filter(|part| !part.is_empty()));
    }
    parts == EXPECTED
}

#[test]
fn explicit_snappy_read_fixture_matches_slash_and_backslash_relative_paths() {
    assert!(is_explicit_snappy_read_fixture(std::path::Path::new(
        "bundles/so101-search-snappy/conflicts.parquet"
    )));
    assert!(
        is_explicit_snappy_read_fixture(std::path::Path::new(
            r"bundles\so101-search-snappy\conflicts.parquet"
        )),
        "a backslash-separated relative path must match"
    );
    let mut pushed = std::path::PathBuf::new();
    pushed.push("bundles");
    pushed.push("so101-search-snappy");
    pushed.push("conflicts.parquet");
    assert!(is_explicit_snappy_read_fixture(&pushed));
    assert!(!is_explicit_snappy_read_fixture(std::path::Path::new(
        "bundles/so101-search/conflicts.parquet"
    )));
    assert!(!is_explicit_snappy_read_fixture(std::path::Path::new(
        "bundles/so101-search-snappy/nodes.parquet"
    )));
}

fn visit_parquet_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).expect("read fixtures") {
        let entry = entry.expect("entry");
        let path = entry.path();
        if path.is_dir() {
            visit_parquet_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("parquet") {
            out.push(path);
        }
    }
}
