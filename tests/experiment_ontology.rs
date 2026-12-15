//! Offline deterministic CI tests for Issue #193: experiment side of the LinkML lineage ontology
//! (`robot_type`, `total_episodes`, `total_tasks`, `tasks_parquet_url`, `Task`, `has_task`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ontographia_adapters::load_ontology_from_path;
use ontographia_core::com::{Datatype, RelDirection};
use priora::parquet::{table_with_production_columns_named, write_table, TableRow};
use priora::sha256::hex_digest;
use serde_json::Value;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

/// Pre-Issue-#193 `schema.json` SHA-256 (at base commit `1fa50c0`), used to verify that
/// existing published v1 snapshots carrying an older `schema_version` still load cleanly.
const PRE_193_SCHEMA_SHA256: &str =
    "82cf3662a795b3421a47076e5c57d887f097c3fab57e9342c1a3752f57eb1238";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-experiment-ontology-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temporary directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn priora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .expect("run priora")
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "successful run must not write stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn row(fields: &[(&str, Option<&str>)]) -> TableRow {
    fields
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
        .collect()
}

fn write_parquet_table(dir: &Path, file_name: &str, present: &[&str], rows: &[TableRow]) {
    let present: Vec<String> = present.iter().map(|s| (*s).to_owned()).collect();
    let table = table_with_production_columns_named(file_name, &present, rows)
        .expect("production column order");
    write_table(dir.join(file_name).to_str().expect("UTF-8 path"), &table).expect("write parquet");
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dir");
    for entry in fs::read_dir(src).expect("read dir") {
        let entry = entry.expect("dir entry");
        let target = dst.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

#[test]
fn experiment_ontology_declares_dataset_fields_task_class_and_has_task_in_linkml_and_schema() {
    let ontology_path = Path::new(MANIFEST).join("ontology/lineage.linkml.yaml");
    let ontology = load_ontology_from_path(&ontology_path).expect("load LinkML lineage schema");
    assert_eq!(ontology.source.format.as_deref(), Some("linkml"));

    let dataset_props: BTreeMap<&str, &Datatype> = ontology
        .properties_for_class("Dataset")
        .into_iter()
        .map(|p| (p.name.as_str(), &p.datatype))
        .collect();
    assert_eq!(dataset_props.get("robot_type"), Some(&&Datatype::String));
    assert_eq!(
        dataset_props.get("total_episodes"),
        Some(&&Datatype::Integer)
    );
    assert_eq!(dataset_props.get("total_tasks"), Some(&&Datatype::Integer));
    assert_eq!(dataset_props.get("info_json_url"), Some(&&Datatype::Iri));
    assert_eq!(
        dataset_props.get("tasks_parquet_url"),
        Some(&&Datatype::Iri)
    );

    assert!(
        ontology.classes.iter().any(|c| c.name == "Task"),
        "LinkML ontology must define Task class"
    );
    let task_props: BTreeMap<&str, &Datatype> = ontology
        .properties_for_class("Task")
        .into_iter()
        .map(|p| (p.name.as_str(), &p.datatype))
        .collect();
    assert_eq!(task_props.get("id"), Some(&&Datatype::String));
    assert_eq!(task_props.get("label"), Some(&&Datatype::String));
    assert_eq!(task_props.get("source_url"), Some(&&Datatype::Iri));
    assert_eq!(task_props.get("retrieved_at"), Some(&&Datatype::DateTime));

    let has_task = ontology
        .relationships
        .iter()
        .find(|r| r.name == "has_task")
        .expect("LinkML ontology must define has_task relationship");
    assert_eq!(has_task.from_class.as_deref(), Some("Dataset"));
    assert_eq!(has_task.to_class.as_deref(), Some("Task"));
    assert_eq!(has_task.direction, RelDirection::Out);
    assert_eq!(has_task.properties.len(), 2);
    let has_task_props: BTreeMap<&str, (&Datatype, bool)> = has_task
        .properties
        .iter()
        .map(|p| (p.name.as_str(), (&p.datatype, p.required)))
        .collect();
    assert_eq!(
        has_task_props.get("asserting_source"),
        Some(&(&Datatype::Iri, true))
    );
    assert_eq!(
        has_task_props.get("retrieved_at"),
        Some(&(&Datatype::DateTime, true))
    );

    // `priora schema` must expose all experiment fields, Task, has_task, and asserting-source notes.
    let stdout = success(priora(&["schema"]));
    let schema: Value = serde_json::from_str(stdout.trim()).expect("priora schema JSON");
    let dataset_schema = &schema["labels"]["Dataset"]["properties"];
    assert_eq!(dataset_schema["robot_type"], "string");
    assert_eq!(dataset_schema["total_episodes"], "integer");
    assert_eq!(dataset_schema["total_tasks"], "integer");
    assert_eq!(dataset_schema["info_json_url"], "iri");
    assert_eq!(dataset_schema["tasks_parquet_url"], "iri");

    let task_schema = &schema["labels"]["Task"]["properties"];
    assert_eq!(task_schema["id"], "string");
    assert_eq!(task_schema["label"], "string");
    assert_eq!(task_schema["source_url"], "iri");
    assert_eq!(task_schema["retrieved_at"], "datetime");

    let has_task_schema = &schema["relationship_types"]["has_task"];
    assert_eq!(has_task_schema["from_class"], "Dataset");
    assert_eq!(has_task_schema["to_class"], "Task");
    assert_eq!(has_task_schema["properties"]["asserting_source"], "iri");
    assert_eq!(has_task_schema["properties"]["retrieved_at"], "datetime");

    let notes = &schema["property_notes"];
    for field in ["robot_type", "total_episodes", "total_tasks"] {
        let note = notes[field]
            .as_str()
            .unwrap_or_else(|| panic!("property_notes must document {field}"));
        assert!(
            note.contains("info_json_url"),
            "property_notes.{field} must name info_json_url as asserting source: {note}"
        );
    }

    // Publish allow-list must require info_json_url for every meta/info.json experiment property.
    let allowlist: Value = serde_json::from_str(
        &fs::read_to_string(Path::new(MANIFEST).join("ontology/publish-allowlist.json"))
            .expect("read allow-list"),
    )
    .expect("parse allow-list");
    let node_cols = &allowlist["tables"]["nodes.parquet"]["columns"];
    for field in ["robot_type", "total_episodes", "total_tasks"] {
        assert_eq!(
            node_cols[field]["requires"], "info_json_url",
            "publish allow-list must require info_json_url for {field}"
        );
    }
    assert_eq!(node_cols["tasks_parquet_url"]["max_len"], 512);
}

#[test]
fn experiment_snapshot_collects_publishes_and_queries_robot_type_counts_and_tasks_on_relate() {
    let temp = TempDir::new("relate-roundtrip");
    let input = temp.0.join("input");
    fs::create_dir_all(&input).expect("input dir");

    let ds_large_info = "https://huggingface.co/datasets/org/aloha_pick/blob/rev1/meta/info.json";
    let ds_large_tasks =
        "https://huggingface.co/datasets/org/aloha_pick/blob/rev1/meta/tasks.parquet";
    let ds_small_info = "https://huggingface.co/datasets/org/so101_stack/blob/rev2/meta/info.json";
    let ds_small_tasks =
        "https://huggingface.co/datasets/org/so101_stack/blob/rev2/meta/tasks.parquet";

    let nodes = vec![
        row(&[
            ("id", Some("org/aloha_pick")),
            ("kind", Some("Dataset")),
            ("label", Some("aloha_pick")),
            (
                "source_url",
                Some("https://huggingface.co/datasets/org/aloha_pick"),
            ),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
            ("info_json_url", Some(ds_large_info)),
            ("tasks_parquet_url", Some(ds_large_tasks)),
            ("robot_type", Some("aloha")),
            ("total_episodes", Some("120")),
            ("total_tasks", Some("2")),
        ]),
        row(&[
            ("id", Some("org/so101_stack")),
            ("kind", Some("Dataset")),
            ("label", Some("so101_stack")),
            (
                "source_url",
                Some("https://huggingface.co/datasets/org/so101_stack"),
            ),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
            ("info_json_url", Some(ds_small_info)),
            ("tasks_parquet_url", Some(ds_small_tasks)),
            ("robot_type", Some("so101_follower")),
            ("total_episodes", Some("50")),
            ("total_tasks", Some("1")),
        ]),
        row(&[
            ("id", Some("task:pick-cube")),
            ("kind", Some("Task")),
            ("label", Some("Pick up the red cube")),
            ("source_url", Some(ds_large_tasks)),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
        ]),
        row(&[
            ("id", Some("task:place-bin")),
            ("kind", Some("Task")),
            ("label", Some("Place cube into bin")),
            ("source_url", Some(ds_large_tasks)),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
        ]),
    ];
    let edges = vec![
        row(&[
            ("from", Some("org/aloha_pick")),
            ("to", Some("task:pick-cube")),
            ("relation", Some("has_task")),
            ("asserting_source", Some(ds_large_tasks)),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
        ]),
        row(&[
            ("from", Some("org/aloha_pick")),
            ("to", Some("task:place-bin")),
            ("relation", Some("has_task")),
            ("asserting_source", Some(ds_large_tasks)),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
        ]),
        // Shared Task node linked from a second dataset using that dataset's own tasks_parquet_url.
        row(&[
            ("from", Some("org/so101_stack")),
            ("to", Some("task:pick-cube")),
            ("relation", Some("has_task")),
            ("asserting_source", Some(ds_small_tasks)),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
        ]),
    ];

    write_parquet_table(
        &input,
        "nodes.parquet",
        &[
            "id",
            "kind",
            "label",
            "source_url",
            "retrieved_at",
            "info_json_url",
            "tasks_parquet_url",
            "robot_type",
            "total_episodes",
            "total_tasks",
        ],
        &nodes,
    );
    write_parquet_table(
        &input,
        "edges.parquet",
        &["from", "to", "relation", "asserting_source", "retrieved_at"],
        &edges,
    );
    write_parquet_table(
        &input,
        "conflicts.parquet",
        &[
            "conflict_id",
            "subject",
            "status",
            "claim_value",
            "claim_source_url",
            "claim_evidence_kind",
            "resolution_rule",
            "resolved_value",
            "resolved_source_url",
        ],
        &[],
    );

    let bundle = temp.0.join("bundle");
    let tree = temp.0.join("tree");
    success(priora(&[
        "collect-search",
        input.to_str().expect("input"),
        bundle.to_str().expect("bundle"),
        "exp-test",
    ]));
    success(priora(&[
        "publish-layout",
        bundle.to_str().expect("bundle"),
        tree.to_str().expect("tree"),
    ]));
    let published_dir = tree.join("v1/snapshots/exp-test");

    // 1) Query Dataset experiment counts with a numeric integer filter (120 >= 100; 50 must not match).
    let counts_intent = temp.0.join("counts_intent.json");
    fs::write(
        &counts_intent,
        r#"{
  "start": { "class": "Dataset", "alias": "d" },
  "filter": [
    { "alias": "d", "property": "total_episodes", "op": "gte", "value": 100 }
  ],
  "return": [
    { "alias": "d", "property": "id", "as_name": "dataset" },
    { "alias": "d", "property": "robot_type", "as_name": "robot_type" },
    { "alias": "d", "property": "total_episodes", "as_name": "episodes" },
    { "alias": "d", "property": "total_tasks", "as_name": "tasks" },
    { "alias": "d", "property": "info_json_url", "as_name": "asserting_source" }
  ]
}"#,
    )
    .expect("write counts intent");
    let counts_out = success(priora(&[
        "query",
        published_dir.to_str().expect("published_dir"),
        counts_intent.to_str().expect("counts_intent"),
    ]));
    let count_rows: Vec<Value> = serde_json::from_str(counts_out.trim()).expect("counts JSON");
    assert_eq!(count_rows.len(), 1, "only total_episodes >= 100 must match");
    assert_eq!(count_rows[0]["dataset"], "org/aloha_pick");
    assert_eq!(count_rows[0]["robot_type"], "aloha");
    assert_eq!(count_rows[0]["episodes"], 120);
    assert_eq!(count_rows[0]["tasks"], 2);
    assert_eq!(count_rows[0]["asserting_source"], ds_large_info);

    // 2) Query named tasks via Dataset -[:has_task]-> Task, returning edge asserting_source.
    let tasks_intent = temp.0.join("tasks_intent.json");
    fs::write(
        &tasks_intent,
        r#"{
  "start": { "class": "Dataset", "alias": "d" },
  "traverse": [{
    "relationship": "has_task",
    "direction": "out",
    "alias": "link",
    "to": { "class": "Task", "alias": "t" }
  }],
  "return": [
    { "alias": "d", "property": "id", "as_name": "dataset" },
    { "alias": "t", "property": "label", "as_name": "task" },
    { "alias": "link", "property": "asserting_source", "as_name": "source" }
  ]
}"#,
    )
    .expect("write tasks intent");
    let tasks_out = success(priora(&[
        "query",
        published_dir.to_str().expect("published_dir"),
        tasks_intent.to_str().expect("tasks_intent"),
    ]));
    let mut task_rows: Vec<(String, String, String)> =
        serde_json::from_str::<Vec<Value>>(tasks_out.trim())
            .expect("tasks JSON")
            .into_iter()
            .map(|r| {
                (
                    r["dataset"].as_str().expect("dataset").to_owned(),
                    r["task"].as_str().expect("task").to_owned(),
                    r["source"].as_str().expect("source").to_owned(),
                )
            })
            .collect();
    task_rows.sort();
    assert_eq!(
        task_rows,
        vec![
            (
                "org/aloha_pick".to_owned(),
                "Pick up the red cube".to_owned(),
                ds_large_tasks.to_owned(),
            ),
            (
                "org/aloha_pick".to_owned(),
                "Place cube into bin".to_owned(),
                ds_large_tasks.to_owned(),
            ),
            (
                "org/so101_stack".to_owned(),
                "Pick up the red cube".to_owned(),
                ds_small_tasks.to_owned(),
            ),
        ]
    );

    // 3) Missing asserting source on Dataset experiment fields must be refused before bundling.
    let bad_info_dir = temp.0.join("bad-missing-info-url");
    fs::create_dir_all(&bad_info_dir).expect("bad_info_dir");
    let bad_nodes = vec![row(&[
        ("id", Some("org/no_source")),
        ("kind", Some("Dataset")),
        ("label", Some("no_source")),
        (
            "source_url",
            Some("https://huggingface.co/datasets/org/no_source"),
        ),
        ("retrieved_at", Some("2026-12-15T00:00:00Z")),
        ("robot_type", Some("aloha")),
        ("total_episodes", Some("10")),
    ])];
    write_parquet_table(
        &bad_info_dir,
        "nodes.parquet",
        &[
            "id",
            "kind",
            "label",
            "source_url",
            "retrieved_at",
            "robot_type",
            "total_episodes",
        ],
        &bad_nodes,
    );
    write_parquet_table(
        &bad_info_dir,
        "edges.parquet",
        &["from", "to", "relation", "asserting_source", "retrieved_at"],
        &[],
    );
    write_parquet_table(
        &bad_info_dir,
        "conflicts.parquet",
        &[
            "conflict_id",
            "subject",
            "status",
            "claim_value",
            "claim_source_url",
            "claim_evidence_kind",
            "resolution_rule",
            "resolved_value",
            "resolved_source_url",
        ],
        &[],
    );
    let refused = priora(&[
        "collect-search",
        bad_info_dir.to_str().expect("bad_info_dir"),
        temp.0.join("bad-bundle").to_str().expect("bad-bundle"),
        "bad-info",
    ]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("info_json_url"),
        "stderr: {}",
        String::from_utf8_lossy(&refused.stderr)
    );

    // 4) A has_task edge whose asserting_source cites info_json_url instead of tasks_parquet_url
    // must be refused.
    let bad_task_dir = temp.0.join("bad-task-source");
    fs::create_dir_all(&bad_task_dir).expect("bad_task_dir");
    let bad_task_edges = vec![row(&[
        ("from", Some("org/aloha_pick")),
        ("to", Some("task:pick-cube")),
        ("relation", Some("has_task")),
        ("asserting_source", Some(ds_large_info)),
        ("retrieved_at", Some("2026-12-15T00:00:00Z")),
    ])];
    write_parquet_table(
        &bad_task_dir,
        "nodes.parquet",
        &[
            "id",
            "kind",
            "label",
            "source_url",
            "retrieved_at",
            "info_json_url",
            "tasks_parquet_url",
            "robot_type",
            "total_episodes",
            "total_tasks",
        ],
        &nodes,
    );
    write_parquet_table(
        &bad_task_dir,
        "edges.parquet",
        &["from", "to", "relation", "asserting_source", "retrieved_at"],
        &bad_task_edges,
    );
    write_parquet_table(
        &bad_task_dir,
        "conflicts.parquet",
        &[
            "conflict_id",
            "subject",
            "status",
            "claim_value",
            "claim_source_url",
            "claim_evidence_kind",
            "resolution_rule",
            "resolved_value",
            "resolved_source_url",
        ],
        &[],
    );
    let refused_task = priora(&[
        "collect-search",
        bad_task_dir.to_str().expect("bad_task_dir"),
        temp.0
            .join("bad-task-bundle")
            .to_str()
            .expect("bad-task-bundle"),
        "bad-task",
    ]);
    assert_eq!(refused_task.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&refused_task.stderr).contains("has_task"),
        "stderr: {}",
        String::from_utf8_lossy(&refused_task.stderr)
    );
}

#[test]
fn existing_v1_published_snapshot_with_prior_schema_hash_still_loads_and_queries() {
    let current_schema_sha = hex_digest(
        &fs::read(Path::new(MANIFEST).join("schema.json")).expect("read committed schema.json"),
    );
    assert_ne!(
        current_schema_sha, PRE_193_SCHEMA_SHA256,
        "schema.json must reflect the Issue #193 ontology additions so v1 cross-schema loading is exercised"
    );

    let temp = TempDir::new("v1-compat");
    let cache = temp.0.join("cache");
    copy_dir_recursive(
        &Path::new(MANIFEST).join("tests/golden/publish_layout"),
        &cache,
    );
    let bundle_src = Path::new(MANIFEST).join("fixtures/bundles/so101-search");
    let snapshot_dst = cache.join("v1/snapshots/so101-search");
    for table in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        fs::copy(bundle_src.join(table), snapshot_dst.join(table)).expect("copy v1 table");
    }

    // Stamp both manifests with the pre-193 v1 schema hash and keep checksums consistent.
    let prior_schema_version = format!("schema-sha256:{PRE_193_SCHEMA_SHA256}");
    let snapshot_manifest_path = cache.join("v1/snapshots/so101-search/manifest.json");
    let mut snapshot_manifest: Value =
        serde_json::from_slice(&fs::read(&snapshot_manifest_path).expect("snapshot manifest"))
            .expect("parse snapshot manifest");
    snapshot_manifest["schema_version"] = Value::String(prior_schema_version.clone());
    let snapshot_manifest_bytes = format!(
        "{}\n",
        serde_json::to_string_pretty(&snapshot_manifest).expect("json")
    )
    .into_bytes();
    fs::write(&snapshot_manifest_path, &snapshot_manifest_bytes).expect("write snapshot manifest");

    let pointer_src = cache.join("v1/latest/manifest.json");
    let mut pointer: Value =
        serde_json::from_slice(&fs::read(&pointer_src).expect("pointer manifest"))
            .expect("parse pointer");
    pointer["schema_version"] = Value::String(prior_schema_version);
    pointer["files"]["manifest.json"]["sha256"] =
        Value::String(hex_digest(&snapshot_manifest_bytes));
    let pointer_bytes = format!(
        "{}\n",
        serde_json::to_string_pretty(&pointer).expect("json")
    )
    .into_bytes();
    fs::write(cache.join("v1/latest.json"), &pointer_bytes).expect("write cached pointer");

    let intent = Path::new(MANIFEST).join("intents/datasets_using_robot.json");
    let output = priora(&[
        "query",
        "--cache-dir",
        cache.to_str().expect("cache"),
        "--offline",
        intent.to_str().expect("intent"),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "existing v1 snapshot must load; stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "offline load of existing v1 snapshot must succeed cleanly; stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).expect("query JSON rows");
    assert!(
        !rows.is_empty(),
        "existing v1 snapshot must still return linked datasets"
    );
    assert!(
        rows.iter().all(|row| row["source"]
            .as_str()
            .is_some_and(|s| s.starts_with("https://"))),
        "every returned row from existing v1 snapshot must keep its asserting_source"
    );
}

#[test]
fn existing_small_snapshot_fixtures_and_goldens_stay_byte_identical() {
    // Confirm this test runs against the updated ontology (with Task) while existing
    // small-snapshot fixtures and query goldens remain byte-identical.
    let schema_stdout = success(priora(&["schema"]));
    let schema: Value = serde_json::from_str(schema_stdout.trim()).expect("schema JSON");
    assert!(
        schema["labels"].get("Task").is_some(),
        "ontology must include Task"
    );

    let pinned_files = [
        (
            "fixtures/snapshot.json",
            "353f551c6177523f03827caa5c303fd94cb1e2d70735e71d0b54f164679c8009",
        ),
        (
            "fixtures/live/nodes.parquet",
            "777699581e07284ea2031865fb43303da3f0370a1bf2c62a00f91bede39fb2a2",
        ),
        (
            "fixtures/live/edges.parquet",
            "eed804e21f1c7412dae029bb7eeaa050ed41126f7dfc4e49bf6cd4978e1449a7",
        ),
        (
            "fixtures/live/conflicts.parquet",
            "fe9b7e35151c21df8ceb92891e6049520b4c1eb3365b5ad2b59b9fb6bbfd4cbe",
        ),
        (
            "fixtures/bundles/so101-pinned/nodes.parquet",
            "777699581e07284ea2031865fb43303da3f0370a1bf2c62a00f91bede39fb2a2",
        ),
        (
            "fixtures/bundles/so100-so101-two-robot/nodes.parquet",
            "6f82f0f6580fefa7f2aea126bd5813d131a2ddf92a9d6ba9194cfa68f8dcb8d1",
        ),
        (
            "tests/golden/query/datasets_using_robot-live.json",
            "b343ec5e260c3bb61115809f399d918583ecf2912e70cffd362e1dad94755172",
        ),
    ];
    for (rel, expected_sha) in pinned_files {
        let bytes =
            fs::read(Path::new(MANIFEST).join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        assert_eq!(
            hex_digest(&bytes),
            expected_sha,
            "existing small-snapshot fixture/golden {rel} changed"
        );
    }

    // Re-running `priora query` on the existing small snapshot still reproduces its golden byte-for-byte.
    let live_dir = Path::new(MANIFEST).join("fixtures/live");
    let intent = Path::new(MANIFEST).join("intents/datasets_using_robot.json");
    let actual = success(priora(&[
        "query",
        live_dir.to_str().expect("live dir"),
        intent.to_str().expect("intent"),
    ]));
    let expected = fs::read_to_string(
        Path::new(MANIFEST).join("tests/golden/query/datasets_using_robot-live.json"),
    )
    .expect("read query golden");
    assert_eq!(actual, expected);
}

#[test]
fn info_json_url_must_be_parseable_https_url_with_host_and_path() {
    let temp = TempDir::new("info-url-validation");
    let cases = [
        ("bare-https", "https://"),
        (
            "http-scheme",
            "http://huggingface.co/datasets/org/aloha_pick/blob/rev1/meta/info.json",
        ),
        ("missing-path", "https://huggingface.co"),
        ("whitespace-in-host", "https://not a host/meta/info.json"),
        ("empty-host-with-port", "https://:8080/meta/info.json"),
        ("malformed", "not-a-url"),
    ];

    for (tag, bad_url) in cases {
        let dir = temp.0.join(tag);
        fs::create_dir_all(&dir).expect("case dir");
        let nodes = vec![row(&[
            ("id", Some("org/bad_info_url")),
            ("kind", Some("Dataset")),
            ("label", Some("bad_info_url")),
            (
                "source_url",
                Some("https://huggingface.co/datasets/org/bad_info_url"),
            ),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
            ("info_json_url", Some(bad_url)),
            ("robot_type", Some("aloha")),
            ("total_episodes", Some("10")),
        ])];
        write_parquet_table(
            &dir,
            "nodes.parquet",
            &[
                "id",
                "kind",
                "label",
                "source_url",
                "retrieved_at",
                "info_json_url",
                "robot_type",
                "total_episodes",
            ],
            &nodes,
        );
        write_parquet_table(
            &dir,
            "edges.parquet",
            &["from", "to", "relation", "asserting_source", "retrieved_at"],
            &[],
        );
        write_parquet_table(
            &dir,
            "conflicts.parquet",
            &[
                "conflict_id",
                "subject",
                "status",
                "claim_value",
                "claim_source_url",
                "claim_evidence_kind",
                "resolution_rule",
                "resolved_value",
                "resolved_source_url",
            ],
            &[],
        );
        let refused = priora(&[
            "collect-search",
            dir.to_str().expect("case dir"),
            temp.0
                .join(format!("bundle-{tag}"))
                .to_str()
                .expect("bundle dir"),
            "bad-info-url",
        ]);
        assert_eq!(
            refused.status.code(),
            Some(2),
            "case '{tag}' ({bad_url}) must be refused; stdout:\n{}",
            String::from_utf8_lossy(&refused.stdout)
        );
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("info_json_url"),
            "case '{tag}' ({bad_url}) stderr must mention info_json_url:\n{}",
            String::from_utf8_lossy(&refused.stderr)
        );
    }
}

#[test]
fn has_task_edge_must_cite_linking_datasets_own_tasks_parquet_url_while_shared_task_passes() {
    let temp = TempDir::new("has-task-source");
    let ds_large_info = "https://huggingface.co/datasets/org/aloha_pick/blob/rev1/meta/info.json";
    let ds_large_tasks =
        "https://huggingface.co/datasets/org/aloha_pick/blob/rev1/meta/tasks.parquet";
    let ds_small_info = "https://huggingface.co/datasets/org/so101_stack/blob/rev2/meta/info.json";
    let ds_small_tasks =
        "https://huggingface.co/datasets/org/so101_stack/blob/rev2/meta/tasks.parquet";

    let nodes = vec![
        row(&[
            ("id", Some("org/aloha_pick")),
            ("kind", Some("Dataset")),
            ("label", Some("aloha_pick")),
            (
                "source_url",
                Some("https://huggingface.co/datasets/org/aloha_pick"),
            ),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
            ("info_json_url", Some(ds_large_info)),
            ("tasks_parquet_url", Some(ds_large_tasks)),
            ("robot_type", Some("aloha")),
        ]),
        row(&[
            ("id", Some("org/so101_stack")),
            ("kind", Some("Dataset")),
            ("label", Some("so101_stack")),
            (
                "source_url",
                Some("https://huggingface.co/datasets/org/so101_stack"),
            ),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
            ("info_json_url", Some(ds_small_info)),
            ("tasks_parquet_url", Some(ds_small_tasks)),
            ("robot_type", Some("so101_follower")),
        ]),
        row(&[
            ("id", Some("task:pick-cube")),
            ("kind", Some("Task")),
            ("label", Some("Pick up the red cube")),
            ("source_url", Some(ds_large_tasks)),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
        ]),
    ];

    let write_case = |dir: &Path, edges: &[TableRow]| {
        fs::create_dir_all(dir).expect("case dir");
        write_parquet_table(
            dir,
            "nodes.parquet",
            &[
                "id",
                "kind",
                "label",
                "source_url",
                "retrieved_at",
                "info_json_url",
                "tasks_parquet_url",
                "robot_type",
            ],
            &nodes,
        );
        write_parquet_table(
            dir,
            "edges.parquet",
            &["from", "to", "relation", "asserting_source", "retrieved_at"],
            edges,
        );
        write_parquet_table(
            dir,
            "conflicts.parquet",
            &[
                "conflict_id",
                "subject",
                "status",
                "claim_value",
                "claim_source_url",
                "claim_evidence_kind",
                "resolution_rule",
                "resolved_value",
                "resolved_source_url",
            ],
            &[],
        );
    };

    // Legitimate shared-task case: each Dataset links the shared Task using its own tasks_parquet_url.
    let shared_dir = temp.0.join("shared-ok");
    write_case(
        &shared_dir,
        &[
            row(&[
                ("from", Some("org/aloha_pick")),
                ("to", Some("task:pick-cube")),
                ("relation", Some("has_task")),
                ("asserting_source", Some(ds_large_tasks)),
                ("retrieved_at", Some("2026-12-15T00:00:00Z")),
            ]),
            row(&[
                ("from", Some("org/so101_stack")),
                ("to", Some("task:pick-cube")),
                ("relation", Some("has_task")),
                ("asserting_source", Some(ds_small_tasks)),
                ("retrieved_at", Some("2026-12-15T00:00:00Z")),
            ]),
        ],
    );
    success(priora(&[
        "collect-search",
        shared_dir.to_str().expect("shared_dir"),
        temp.0
            .join("shared-bundle")
            .to_str()
            .expect("shared-bundle"),
        "shared-ok",
    ]));

    // Spoofed case: org/so101_stack links task:pick-cube using org/aloha_pick's tasks_parquet_url
    // (which equals Task.source_url, not org/so101_stack's own tasks_parquet_url).
    let spoofed_dir = temp.0.join("spoofed-task-source");
    write_case(
        &spoofed_dir,
        &[row(&[
            ("from", Some("org/so101_stack")),
            ("to", Some("task:pick-cube")),
            ("relation", Some("has_task")),
            ("asserting_source", Some(ds_large_tasks)),
            ("retrieved_at", Some("2026-12-15T00:00:00Z")),
        ])],
    );
    let refused = priora(&[
        "collect-search",
        spoofed_dir.to_str().expect("spoofed_dir"),
        temp.0
            .join("spoofed-bundle")
            .to_str()
            .expect("spoofed-bundle"),
        "spoofed-task",
    ]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("has_task"),
        "stderr: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
}
