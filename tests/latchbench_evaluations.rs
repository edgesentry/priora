use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::Field;

type Row = Vec<(String, Option<String>)>;
const R: &str = "2026-12-02T09:50:16Z";
const S: &str = "https://github.com/UD-Y/latchbench/tree/2bcf73de934389b70f99f9b3f36f77a6e87aff90";
const NODE_COLUMNS: [&str; 13] = [
    "id",
    "kind",
    "environment_version",
    "format",
    "label",
    "license",
    "license_raw",
    "metric",
    "model_version",
    "retrieved_at",
    "score",
    "seed",
    "source_url",
];

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("priora-latchbench-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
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
    assert!(output.stderr.is_empty(), "successful command wrote stderr");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(output.status.code(), Some(2), "stdout: {:?}", output.stdout);
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(needle), "missing {needle:?}:\n{stderr}");
}

fn read_rows(path: &Path) -> Vec<Row> {
    let file = fs::File::open(path).expect("table file");
    let reader = SerializedFileReader::new(file).expect("Parquet table");
    RowIter::from_file_into(Box::new(reader))
        .map(|row| {
            row.expect("table row")
                .get_column_iter()
                .map(|(name, field)| {
                    let value = match field {
                        Field::Str(value) => Some(value.clone()),
                        Field::Null => None,
                        other => panic!("unexpected cell {other:?}"),
                    };
                    (name.clone(), value)
                })
                .collect()
        })
        .collect()
}

fn cell<'a>(row: &'a Row, name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.as_deref())
}

fn expected_node(id: &str, kind: &str, label: &str, properties: &[(&str, &str)]) -> Row {
    NODE_COLUMNS
        .into_iter()
        .map(|name| {
            let value = match name {
                "id" => Some(id),
                "kind" => Some(kind),
                "label" => Some(label),
                "retrieved_at" => Some(R),
                "source_url" => Some(S),
                _ => properties
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| *value),
            };
            (name.to_owned(), value.map(str::to_owned))
        })
        .collect()
}

fn expected_edge(from: &str, to: &str, relation: &str) -> Row {
    ["from", "to", "relation", "asserting_source", "retrieved_at"]
        .into_iter()
        .zip([from, to, relation, S, R])
        .map(|(name, value)| (name.to_owned(), Some(value.to_owned())))
        .collect()
}

#[test]
fn ask_evaluations_matches_the_golden_byte_for_byte() {
    let bundle = fixture("bundles/latchbench-so101");
    let out = success(priora(&["ask-evaluations", &bundle.display().to_string()]));
    assert_eq!(
        out,
        fs::read_to_string(fixture("latchbench-expected.txt")).expect("golden answer")
    );
}

#[test]
fn collector_reproduces_the_bundle_and_exact_recorded_cells() {
    let temp = TempDir::new("collector");
    let collected = temp.0.join("collected");
    let bundled = temp.0.join("bundled");
    let records = fixture("evaluation-candidate-records.json");
    let out = success(priora(&[
        "collect-latchbench",
        &records.display().to_string(),
        &collected.display().to_string(),
    ]));
    assert_eq!(
        out,
        format!(
            "Collected latchbench-github: nodes 4, edges 3, conflicts 0 -> {}\n",
            collected.display()
        )
    );
    success(priora(&[
        "bundle",
        &collected.display().to_string(),
        &bundled.display().to_string(),
        "latchbench-so101",
    ]));
    assert_eq!(fs::read_dir(&bundled).expect("bundle directory").count(), 4);
    for name in [
        "manifest.json",
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
    ] {
        assert_eq!(
            fs::read(bundled.join(name)).expect("bundled file"),
            fs::read(fixture("bundles/latchbench-so101").join(name)).expect("fixture file"),
            "{name}"
        );
    }

    let nodes = read_rows(&collected.join("nodes.parquet"));
    let expected = vec![
        expected_node("SO-101", "Robot", "SO-101", &[]),
        expected_node(
            "gr00t-n1.7-latchbench-finetunes",
            "Model",
            "GR00T N1.7 fine-tunes v0 and v1 (LatchBench README)",
            &[],
        ),
        expected_node(
            "isaaclab-so101",
            "SimulationAsset",
            "isaaclab-so101 12a3ecc (IsaacLab-Arena aa36f19)",
            &[("format", "Isaac Lab environment")],
        ),
        expected_node(
            "latchbench-so101-rj45-insertion",
            "SimulationEvaluation",
            "LatchBench SO-101 RJ45 insertion (Isaac Lab-Arena)",
            &[
                (
                    "environment_version",
                    "IsaacLab-Arena aa36f19 (Isaac Lab submodule bb0c8e1 , Isaac Sim 6.1.0.0) and isaaclab-so101 12a3ecc",
                ),
                ("license", "Apache-2.0"),
                ("license_raw", "License Apache-2.0."),
                ("metric", "telemetry-vs-oracle gap-closure"),
                ("model_version", "GR00T N1.7 v0 and v1 fine-tunes"),
            ],
        ),
    ];
    assert_eq!(nodes, expected);
    let edges = read_rows(&collected.join("edges.parquet"));
    assert_eq!(
        edges,
        vec![
            expected_edge(
                "gr00t-n1.7-latchbench-finetunes",
                "latchbench-so101-rj45-insertion",
                "evaluated_in"
            ),
            expected_edge("isaaclab-so101", "SO-101", "describes"),
            expected_edge(
                "latchbench-so101-rj45-insertion",
                "isaaclab-so101",
                "run_on"
            ),
        ]
    );
    assert!(read_rows(&collected.join("conflicts.parquet")).is_empty());
    let evaluation = nodes
        .iter()
        .find(|row| cell(row, "id") == Some("latchbench-so101-rj45-insertion"))
        .expect("evaluation row");
    assert_eq!(cell(evaluation, "seed"), None);
    assert_eq!(cell(evaluation, "score"), None);
    for value in nodes
        .iter()
        .chain(&edges)
        .flatten()
        .filter_map(|(_, value)| value.as_deref())
    {
        for other in [
            "so101-bench",
            "nvidia-so101",
            "lerobot-so101",
            "davidlinjiahao",
        ] {
            assert!(!value.contains(other), "unexpected {other:?} in {value:?}");
        }
    }
}

fn mutate_latch(raw: &str, old: &str, new: &str) -> String {
    let start = raw
        .find("\"id\": \"latchbench-github\"")
        .expect("LatchBench record");
    let end = start + raw[start..].find("\n    }").expect("record end");
    assert!(raw[start..end].contains(old), "record must contain {old:?}");
    format!(
        "{}{}{}",
        &raw[..start],
        raw[start..end].replace(old, new),
        &raw[end..]
    )
}

#[test]
fn collector_refuses_unproven_records_without_writing() {
    let temp = TempDir::new("refusals");
    let raw = fs::read_to_string(fixture("evaluation-candidate-records.json")).expect("records");
    for (tag, old, new, cause) in [
        ("absent", "", "", "no 'latchbench-github' record"),
        (
            "unopened",
            "\"opened\": true",
            "\"opened\": false",
            "was not opened",
        ),
        (
            "seed",
            "\"seed\": {\n          \"present\": false\n        }",
            "\"seed\": {\n          \"present\": true\n        }",
            "states a seed",
        ),
        (
            "environment-isaaclab",
            "12a3ecc",
            "deadbeef",
            "environment version verbatim",
        ),
        (
            "environment-arena",
            "IsaacLab-Arena aa36f19",
            "IsaacLab-Arena deadbeef",
            "environment version verbatim",
        ),
        (
            "relationship",
            "GR00T N1.7 fine-tunes",
            "GR00T N9 fine-tunes",
            "evaluated_in",
        ),
        (
            "metric-verbatim",
            "telemetry-vs-oracle gap-closure",
            "gap-closure",
            "gap-closure metric verbatim",
        ),
        (
            "score",
            "\"seed\": {\n          \"present\": false\n        }",
            "\"seed\": {\n          \"present\": false\n        },\n        \"score\": {\n          \"present\": true\n        }",
            "states a score",
        ),
        (
            "revision",
            "2bcf73de934389b70f99f9b3f36f77a6e87aff90",
            "not-40-hex",
            "40-character lowercase hex",
        ),
        (
            "short-revision",
            "2bcf73de934389b70f99f9b3f36f77a6e87aff90",
            "2bcf73de934389b70f99f9b3f36f77a6e87aff9",
            "40-character lowercase hex",
        ),
        (
            "upper-revision",
            "2bcf73de934389b70f99f9b3f36f77a6e87aff90",
            "2BCF73DE934389B70F99F9B3F36F77A6E87AFF90",
            "40-character lowercase hex",
        ),
        (
            "model",
            "GR00T N1.7 v0 and v1 fine-tunes",
            "GR00T N9",
            "model version verbatim",
        ),
        ("license", "Apache-2.0", "MIT", "does not state Apache-2.0"),
        (
            "metric-missing",
            "telemetry-vs-oracle gap-closure",
            "gap metric",
            "gap-closure metric verbatim",
        ),
        (
            "url",
            "https://github.com/UD-Y/latchbench",
            "https://example.com/latchbench",
            "unexpected url",
        ),
    ] {
        let edited = if tag == "absent" {
            raw.replacen(
                "\"id\": \"latchbench-github\"",
                "\"id\": \"another-record\"",
                1,
            )
        } else {
            mutate_latch(&raw, old, new)
        };
        assert_ne!(edited, raw);
        let input = temp.0.join(format!("{tag}.json"));
        let out = temp.0.join(format!("out-{tag}"));
        fs::write(&input, edited).expect("mutated records");
        let output = priora(&[
            "collect-latchbench",
            &input.display().to_string(),
            &out.display().to_string(),
        ]);
        failure(&output, cause);
        assert!(!out.exists(), "{tag} wrote output");
    }
}

#[test]
fn new_commands_reject_bad_argument_counts() {
    for (args, needle) in [
        (
            vec!["collect-latchbench"],
            "'collect-latchbench' needs exactly two arguments",
        ),
        (
            vec!["collect-latchbench", "a", "b", "c"],
            "'collect-latchbench' needs exactly two arguments",
        ),
        (
            vec!["ask-evaluations"],
            "'ask-evaluations' needs exactly one argument",
        ),
        (
            vec!["ask-evaluations", "a", "b"],
            "'ask-evaluations' needs exactly one argument",
        ),
    ] {
        failure(&priora(&args), needle);
    }
}
