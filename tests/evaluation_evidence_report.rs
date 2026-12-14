//! Offline tests for Epic P (`priora ask-evaluations --json`, Issue #160).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use priora::parquet::{read_table, read_table_column_names, table_with_named_columns, write_table};
use serde_json::Value;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");
const MODEL_ID: &str = "gr00t-n1.7-latchbench-finetunes";
const ROBOT_ID: &str = "SO-101";
const LATCHBENCH_ENV_VERSION: &str = "IsaacLab-Arena aa36f19 (Isaac Lab submodule bb0c8e1 , Isaac Sim 6.1.0.0) and isaaclab-so101 12a3ecc";
const LATCHBENCH_METRIC: &str = "telemetry-vs-oracle gap-closure";
const LATCHBENCH_SOURCE: &str =
    "https://github.com/UD-Y/latchbench/tree/2bcf73de934389b70f99f9b3f36f77a6e87aff90";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-evaluation-evidence-{}-{tag}",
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

fn fixture(name: &str) -> PathBuf {
    Path::new(MANIFEST).join("fixtures").join(name)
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
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "successful command wrote stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(output.status.code(), Some(2), "stdout: {:?}", output.stdout);
    assert!(
        output.stdout.is_empty(),
        "failed command wrote stdout:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(needle), "missing {needle:?}:\n{stderr}");
}

#[test]
fn evaluation_evidence_report_matches_golden_and_is_byte_identical() {
    let bundle = fixture("bundles/so101-evaluation-sources")
        .display()
        .to_string();
    let args = [
        "ask-evaluations",
        "--json",
        "--model",
        MODEL_ID,
        "--robot",
        ROBOT_ID,
        &bundle,
    ];
    let first = success(priora(&args));
    let second = success(priora(&args));
    assert_eq!(first, second, "second run must be byte-identical");

    let expected = fs::read_to_string(fixture("so101-evaluations-evidence-expected.json"))
        .expect("golden evidence JSON");
    assert_eq!(first, expected, "JSON output must match committed golden");

    // Flags with `=` and after positional produce identical bytes.
    let alt = success(priora(&[
        "ask-evaluations",
        &bundle,
        "--json",
        &format!("--model={MODEL_ID}"),
        &format!("--robot={ROBOT_ID}"),
    ]));
    assert_eq!(alt, first);

    let doc: Value = serde_json::from_str(&first).expect("valid JSON");
    assert_eq!(doc["format"], "priora-evaluation-evidence");
    assert_eq!(doc["format_version"], "1");
    assert_eq!(doc["snapshot_id"], "so101-evaluation-sources");
    assert_eq!(doc["model"], MODEL_ID);
    assert_eq!(doc["robot"], ROBOT_ID);

    let linked = doc["linked_evaluations"]
        .as_array()
        .expect("linked_evaluations array");
    assert_eq!(linked.len(), 1);
    let row = &linked[0];
    assert_eq!(row["model"], MODEL_ID);
    assert_eq!(row["evaluation"], "latchbench-so101-rj45-insertion");
    assert_eq!(row["environment"], "isaaclab-so101");
    assert_eq!(row["model_version"], "GR00T N1.7 v0 and v1 fine-tunes");
    assert_eq!(row["environment_version"], LATCHBENCH_ENV_VERSION);
    assert_eq!(row["metric"], LATCHBENCH_METRIC);
    assert_eq!(row["seed_absent"], true);
    assert!(row.get("seed").is_none(), "absent seed key must be omitted");
    assert_eq!(row["score_absent"], true);
    assert!(
        row.get("score").is_none(),
        "absent score key must be omitted"
    );
    assert_eq!(row["asserting_source"], LATCHBENCH_SOURCE);

    let unlinked = doc["unlinked_sources"]
        .as_array()
        .expect("unlinked_sources array");
    assert_eq!(unlinked.len(), 7);
    for source in unlinked {
        assert!(
            source.get("model").is_none(),
            "unlinked source must stay robot-scoped, not attributed to a model: {source}"
        );
        assert!(source["source_url"].as_str().is_some_and(|u| !u.is_empty()));
    }
    let lerobot = unlinked
        .iter()
        .find(|item| item["id"] == "lerobot-so101-tabletop-mujoco")
        .expect("lerobot-so101-tabletop-mujoco in unlinked_sources");
    assert_eq!(lerobot["missing_required_field"], "model_version");
    let bench = unlinked
        .iter()
        .find(|item| item["id"] == "so101-bench-github")
        .expect("so101-bench-github in unlinked_sources");
    assert_eq!(
        bench["missing_required_field"],
        "robot-specific environment version"
    );
}

#[test]
fn latchbench_only_bundle_reports_empty_unlinked_sources() {
    let bundle = fixture("bundles/latchbench-so101").display().to_string();
    let out = success(priora(&[
        "ask-evaluations",
        "--json",
        "--model",
        MODEL_ID,
        "--robot",
        ROBOT_ID,
        &bundle,
    ]));
    let doc: Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(doc["linked_evaluations"].as_array().unwrap().len(), 1);
    assert_eq!(doc["unlinked_sources"].as_array().unwrap().len(), 0);
}

#[test]
fn known_pair_with_no_linked_evaluation_and_unlinked_sources_exits_0() {
    let temp = TempDir::new("known-unlinked-pair");
    let tables = temp.0.join("tables");
    let bundled = temp.0.join("bundle");
    fs::create_dir_all(&tables).expect("tables dir");

    let src = fixture("bundles/so101-evaluation-sources");
    let nodes_path = src.join("nodes.parquet").display().to_string();
    let column_names = read_table_column_names(&nodes_path).expect("node columns");
    let mut nodes = read_table(&nodes_path).expect("nodes");

    let mut second_model = nodes
        .iter()
        .find(|row| {
            row.iter()
                .any(|(k, v)| k == "kind" && v.as_deref() == Some("Model"))
        })
        .expect("existing model row")
        .clone();
    for (k, v) in &mut second_model {
        if k == "id" {
            *v = Some("known-unlinked-model".to_owned());
        } else if k == "label" {
            *v = Some("Known unlinked model".to_owned());
        }
    }
    nodes.push(second_model);

    let name_refs: Vec<&str> = column_names.iter().map(String::as_str).collect();
    write_table(
        &tables.join("nodes.parquet").display().to_string(),
        &table_with_named_columns(&name_refs, &nodes),
    )
    .expect("write nodes");
    fs::copy(src.join("edges.parquet"), tables.join("edges.parquet")).expect("copy edges");
    fs::copy(
        src.join("conflicts.parquet"),
        tables.join("conflicts.parquet"),
    )
    .expect("copy conflicts");

    success(priora(&[
        "bundle",
        &tables.display().to_string(),
        &bundled.display().to_string(),
        "so101-eval-two-models",
    ]));

    let out = success(priora(&[
        "ask-evaluations",
        "--json",
        "--model",
        "known-unlinked-model",
        "--robot",
        ROBOT_ID,
        &bundled.display().to_string(),
    ]));
    let doc: Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(doc["model"], "known-unlinked-model");
    assert_eq!(doc["robot"], ROBOT_ID);
    assert!(doc["linked_evaluations"].as_array().unwrap().is_empty());
    assert_eq!(doc["unlinked_sources"].as_array().unwrap().len(), 7);
}

#[test]
fn search_only_bundle_fails_closed_in_json_and_text_modes() {
    let search_bundle = fixture("bundles/so101-search").display().to_string();
    for args in [
        vec![
            "ask-evaluations",
            "--json",
            "--model",
            MODEL_ID,
            "--robot",
            ROBOT_ID,
            &search_bundle,
        ],
        vec!["ask-evaluations", &search_bundle],
    ] {
        let output = priora(&args);
        failure(&output, "not an evaluation bundle");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("no public evaluation") && !stderr.contains(": none"),
            "search-only bundle must fail closed, not report empty evidence:\n{stderr}"
        );
    }
}

#[test]
fn unknown_model_or_robot_id_exits_2() {
    let bundle = fixture("bundles/so101-evaluation-sources")
        .display()
        .to_string();
    failure(
        &priora(&[
            "ask-evaluations",
            "--json",
            "--model",
            "unknown-model-id",
            "--robot",
            ROBOT_ID,
            &bundle,
        ]),
        "unknown model id 'unknown-model-id'",
    );
    failure(
        &priora(&[
            "ask-evaluations",
            "--json",
            "--model",
            MODEL_ID,
            "--robot",
            "UNKNOWN-ROBOT",
            &bundle,
        ]),
        "unknown robot id 'UNKNOWN-ROBOT'",
    );
}

#[test]
fn invalid_arguments_exit_2() {
    let bundle = fixture("bundles/so101-evaluation-sources")
        .display()
        .to_string();
    for (args, needle) in [
        (
            vec!["ask-evaluations", "--json", &bundle],
            "requires '--model <MODEL_ID>' and '--robot <ROBOT_ID>'",
        ),
        (
            vec!["ask-evaluations", "--json", "--model", MODEL_ID, &bundle],
            "requires '--model <MODEL_ID>' and '--robot <ROBOT_ID>'",
        ),
        (
            vec!["ask-evaluations", "--json", "--robot", ROBOT_ID, &bundle],
            "requires '--model <MODEL_ID>' and '--robot <ROBOT_ID>'",
        ),
        (
            vec![
                "ask-evaluations",
                "--model",
                MODEL_ID,
                "--robot",
                ROBOT_ID,
                &bundle,
            ],
            "require '--json'",
        ),
        (
            vec![
                "ask-evaluations",
                "--json",
                "--model",
                "",
                "--robot",
                ROBOT_ID,
                &bundle,
            ],
            "must not be empty",
        ),
        (
            vec![
                "ask-evaluations",
                "--json",
                "--model",
                MODEL_ID,
                "--model",
                "other",
                "--robot",
                ROBOT_ID,
                &bundle,
            ],
            "duplicate '--model'",
        ),
        (
            vec!["ask-evaluations", "--unknown-flag", &bundle],
            "unexpected ask-evaluations option",
        ),
    ] {
        failure(&priora(&args), needle);
    }
}

#[test]
fn default_text_output_stays_byte_identical_to_goldens() {
    let so101 = success(priora(&[
        "ask-evaluations",
        &fixture("bundles/so101-evaluation-sources")
            .display()
            .to_string(),
    ]));
    assert_eq!(
        so101,
        fs::read_to_string(fixture("so101-evaluations-expected.txt")).expect("so101 golden")
    );

    let latchbench = success(priora(&[
        "ask-evaluations",
        &fixture("bundles/latchbench-so101").display().to_string(),
    ]));
    assert_eq!(
        latchbench,
        fs::read_to_string(fixture("latchbench-expected.txt")).expect("latchbench golden")
    );
}

#[test]
fn ask_evaluations_help_documents_json_shape_and_exit_codes() {
    for flag in ["--help", "-h"] {
        let out = success(priora(&["ask-evaluations", flag]));
        for needle in [
            "--json",
            "--model",
            "--robot",
            "priora-evaluation-evidence",
            "linked_evaluations",
            "unlinked_sources",
            "seed_absent",
            "score_absent",
            "missing_required_field",
            "asserting_source",
            "search-only",
            "exit 2",
        ] {
            assert!(out.contains(needle), "help missing {needle:?}:\n{out}");
        }
    }
}
