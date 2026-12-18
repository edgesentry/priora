use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use crate::conflict::ClaimEvidenceKind;
use crate::json::{Json, Parser};
use crate::live::{install_fetch_hook, pins_manifest, TempDirGuard};
use crate::parquet::{conflicts_table, edges_table, nodes_table, write_table};
use crate::rebuild::rebuild_document;
use crate::search::{repo_pins, FetchOutcome, FetchedRepo};

use super::support::*;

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
        readme_path: "README.md".to_owned(),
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
