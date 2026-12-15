use std::fs;

use relate::Value;

use crate::cli::{run, usage_text};
use crate::json::Parser;
use crate::traverse::node_params;

use super::support::*;

// ---- traverse: the Relate walk (issue #8) ----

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
      "asserting_source": "https://example.org/claims/d1-uses-so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "from": "m1",
      "to": "d1",
      "relation": "derived_from",
      "asserting_source": "https://example.org/claims/m1-derived-from-d1",
      "retrieved_at": "2026-12-01T10:38:30Z"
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
fn traverse_rejects_edge_non_z_retrieved_at() {
    let original = concat!(
        "\"asserting_source\": \"https://example.org/claims/d1-uses-so101\",\n",
        "      \"retrieved_at\": \"2026-12-01T10:38:30Z\""
    );
    let changed = original.replace("Z\"", "+00:00\"");
    let snapshot = WALK_SNAPSHOT.replacen(original, &changed, 1);
    assert_ne!(snapshot, WALK_SNAPSHOT);
    let path = temp_path("walk-edge-non-z-retrieved-at");
    fs::write(&path, snapshot).expect("write malformed-edge snapshot");
    let error = run(&args(&["traverse", path.as_str(), "SO-101"]))
        .expect_err("an edge with an offset retrieved_at must not load");
    assert!(error.contains("edge 1"), "{error}");
    assert!(error.contains("retrieved_at"), "{error}");
    assert!(error.contains("UTC datetime"), "{error}");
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
         \"asserting_source\": \"https://example.com/claims/s1-describes-so101\", \
         \"retrieved_at\": \"2026-12-01T10:38:30Z\"}",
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
      "asserting_source": "https://example.org/claims/d1-uses-so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "from": "d2",
      "to": "SO-101",
      "relation": "uses",
      "asserting_source": "https://example.org/claims/d2-uses-so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "from": "m1",
      "to": "d1",
      "relation": "derived_from",
      "asserting_source": "https://example.org/claims/m1-derived-from-d1",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "from": "m1",
      "to": "d2",
      "relation": "derived_from",
      "asserting_source": "https://example.org/claims/m1-derived-from-d2",
      "retrieved_at": "2026-12-01T10:38:30Z"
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
