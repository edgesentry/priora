use crate::cli::{run, usage_text};
use crate::conflict::ClaimEvidenceKind;
use crate::json::{text, Json};

use super::support::*;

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

// The ingested info.json conditions the committed datasets state: both
// share fps, action and state names and shapes, and each keeps its own
// camera keys in published order.
const INGESTED_NAMES: &str = r#"["shoulder_pan.pos","shoulder_lift.pos","elbow_flex.pos","wrist_flex.pos","wrist_roll.pos","gripper.pos"]"#;
const SVLA_CAMERA_KEYS: &str = r#"["observation.images.up","observation.images.side"]"#;
const ARASH_CAMERA_KEYS: &str = r#"["observation.images.base_0_rgb","observation.images.left_wrist_0_rgb","observation.images.right_wrist_0_rgb"]"#;

fn ingested_conditions_lines(camera_keys: &str) -> String {
    format!(
        "fps: 30\n    fps_typed: 30\n    camera_keys: {camera_keys}\n    \
         action_names: {INGESTED_NAMES}\n    action_shape: [6]\n    \
         state_names: {INGESTED_NAMES}\n    state_shape: [6]"
    )
}

#[test]
fn listing_shows_the_committed_nodes_and_edges() {
    let output = listing();
    let expected = format!(
        "Nodes:\n  [{SVLA_DATASET}] lerobot/svla_so101_pickplace dataset\n    kind: Dataset\n    \
         source_url: {REPO_URL}\n    retrieved_at: {RETRIEVED}\n    license: Apache-2.0\n    \
         license_raw: apache-2.0\n    \
         info_json_url: {INFO_URL}\n    codebase_version: v3.0\n    {svla}\n  [SO-101] {ROBOT_LABEL}\n    \
         kind: Robot\n    source_url: {ROBOT_URL}\n    retrieved_at: {PINNED_RETRIEVED}\n    \
         license: Apache-2.0\n    license_raw: Apache-2.0\n  [{ARASH_DATASET}] arash2060/so101-generalist-pretrain-v1 dataset\n    \
         kind: Dataset\n    source_url: {DATASET2_URL}\n    retrieved_at: {PINNED_RETRIEVED}\n    \
         license: Apache-2.0\n    license_raw: apache-2.0\n    info_json_url: {DATASET2_INFO_URL}\n    \
         codebase_version: v3.0\n    {arash}\n  [{ASSET_ID}] {ASSET_LABEL}\n    kind: SimulationAsset\n    \
         source_url: {MENAGERIE_TREE_URL}\n    retrieved_at: {ASSET_RETRIEVED}\n    \
         license: Apache-2.0\n    license_raw: Apache-2.0\n    format: MJCF\n    describes_evidence_kind: stated_in_prose\n    \
         describes_asserting_source: {MENAGERIE_README_URL}\n    overview_commit: {OVERVIEW_SHA}\n    \
         overview_commit_asserting_source: {MENAGERIE_README_URL}\n    \
         upstream_commit: {DERIVATION_SHA}\n    \
         upstream_commit_asserting_source: {MENAGERIE_README_URL}\nEdges:\n  \
         [{ARASH_DATASET}] --uses--> [SO-101]\n    \
         asserting_source: {DATASET2_INFO_URL}\n  [{ASSET_ID}] --describes--> [SO-101]\n    \
         asserting_source: {MENAGERIE_README_URL}\n{conflicts}",
        svla = ingested_conditions_lines(SVLA_CAMERA_KEYS),
        arash = ingested_conditions_lines(ARASH_CAMERA_KEYS),
        conflicts = committed_conflicts_block()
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
