use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use priora::evaluations::opened_unlinked_missing_required_fields;

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::Field;
type Row = Vec<(String, Option<String>)>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-so101-evaluations-{}-{tag}",
            std::process::id()
        ));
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

#[test]
fn ask_evaluations_matches_the_so101_sources_golden_byte_for_byte() {
    let bundle = fixture("bundles/so101-evaluation-sources");
    let out = success(priora(&["ask-evaluations", &bundle.display().to_string()]));
    assert_eq!(
        out,
        fs::read_to_string(fixture("so101-evaluations-expected.txt")).expect("golden answer")
    );
}

#[test]
fn collector_reproduces_the_so101_evaluation_bundle_byte_for_byte() {
    let temp = TempDir::new("collector");
    let collected = temp.0.join("collected");
    let bundled = temp.0.join("bundled");
    let records = fixture("evaluation-candidate-records.json");
    let out = success(priora(&[
        "collect-evaluations",
        &records.display().to_string(),
        &collected.display().to_string(),
    ]));
    assert_eq!(
        out,
        format!(
            "Collected opened evaluation sources: nodes 11, edges 3, conflicts 0 -> {}\n",
            collected.display()
        )
    );
    success(priora(&[
        "bundle",
        &collected.display().to_string(),
        &bundled.display().to_string(),
        "so101-evaluation-sources",
    ]));
    let fixture_bundle = fixture("bundles/so101-evaluation-sources");
    for name in [
        "manifest.json",
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
    ] {
        assert_eq!(
            fs::read(bundled.join(name)).expect("bundled file"),
            fs::read(fixture_bundle.join(name)).expect("fixture file"),
            "{name}"
        );
    }
}

#[test]
fn missing_required_field_matches_the_linkability_writeup_for_each_opened_source() {
    let records = fixture("evaluation-candidate-records.json");
    let expected = opened_unlinked_missing_required_fields(&records.display().to_string())
        .expect("opened unlinked fields from the records fixture");
    let nodes = read_rows(&fixture("bundles/so101-evaluation-sources/nodes.parquet"));
    let mut committed: BTreeMap<&str, &str> = BTreeMap::new();
    for row in &nodes {
        if cell(row, "kind") != Some("OpenedEvaluationSource") {
            continue;
        }
        let id = cell(row, "id").expect("OpenedEvaluationSource node id");
        let field = cell(row, "missing_required_field")
            .expect("OpenedEvaluationSource missing_required_field");
        assert_eq!(cell(row, "seed"), None, "{id}");
        assert_eq!(cell(row, "score"), None, "{id}");
        assert!(
            committed.insert(id, field).is_none(),
            "duplicate OpenedEvaluationSource node {id}"
        );
    }
    assert_eq!(
        committed.len(),
        expected.len(),
        "the bundle must carry one unlinked node per non-LatchBench opened record"
    );
    assert_eq!(
        committed
            .iter()
            .map(|(id, field)| ((*id).to_owned(), *field))
            .collect::<BTreeMap<_, _>>(),
        expected
    );
}

#[test]
fn unlinked_sources_include_so101_bench_github_but_no_edge_links_it() {
    let nodes = read_rows(&fixture("bundles/so101-evaluation-sources/nodes.parquet"));
    let edges = read_rows(&fixture("bundles/so101-evaluation-sources/edges.parquet"));
    let bench = nodes
        .iter()
        .find(|row| cell(row, "id") == Some("so101-bench-github"))
        .expect("so101-bench-github node");
    assert_eq!(
        cell(bench, "kind"),
        Some("OpenedEvaluationSource"),
        "so101-bench-github must stay an unlinked source node"
    );
    assert_eq!(
        cell(bench, "missing_required_field"),
        Some("robot-specific environment version")
    );
    for row in &edges {
        for value in row.iter().filter_map(|(_, value)| value.as_deref()) {
            assert!(
                !value.contains("so101-bench-github"),
                "no edge may name so101-bench-github as a linked evaluation endpoint: {value:?}"
            );
        }
    }
    assert!(
        !edges
            .iter()
            .any(|row| cell(row, "relation") == Some("evaluated_in")
                && nodes.iter().any(|node| {
                    cell(node, "id") == Some("so101-bench-github")
                        && (cell(node, "id") == cell(row, "from")
                            || cell(node, "id") == cell(row, "to"))
                })),
        "so101-bench-github must not participate in evaluated_in"
    );
}

#[test]
fn only_latchbench_is_linked_through_evaluated_in_edges() {
    let nodes = read_rows(&fixture("bundles/so101-evaluation-sources/nodes.parquet"));
    let edges = read_rows(&fixture("bundles/so101-evaluation-sources/edges.parquet"));
    let evaluated_in: HashSet<_> = edges
        .iter()
        .filter(|row| cell(row, "relation") == Some("evaluated_in"))
        .filter_map(|row| cell(row, "from"))
        .collect();
    assert_eq!(evaluated_in.len(), 1);
    assert!(evaluated_in.contains("gr00t-n1.7-latchbench-finetunes"));
    for row in &nodes {
        if cell(row, "kind") == Some("OpenedEvaluationSource") {
            let id = cell(row, "id").unwrap_or_default();
            assert!(
                !evaluated_in.contains(id),
                "unlinked source {id} must not have an evaluated_in edge"
            );
        }
    }
}

fn mutate_record(raw: &str, record_id: &str, old: &str, new: &str) -> String {
    let start = raw
        .find(&format!("\"id\": \"{record_id}\""))
        .unwrap_or_else(|| panic!("record {record_id}"));
    let end = start + raw[start..].find("\n    }").expect("record end");
    assert!(
        raw[start..end].contains(old),
        "record {record_id} must contain {old:?}"
    );
    format!(
        "{}{}{}",
        &raw[..start],
        raw[start..end].replace(old, new),
        &raw[end..]
    )
}

#[test]
fn collector_refuses_a_stated_seed_on_any_opened_record_without_writing() {
    let temp = TempDir::new("seed");
    let raw = fs::read_to_string(fixture("evaluation-candidate-records.json")).expect("records");
    let edited = mutate_record(
        &raw,
        "so101-bench-project",
        "\"seed\": {\n          \"present\": false\n        }",
        "\"seed\": {\n          \"present\": true\n        }",
    );
    let input = temp.0.join("seed.json");
    let out = temp.0.join("out");
    fs::write(&input, edited).expect("mutated records");
    failure(
        &priora(&[
            "collect-evaluations",
            &input.display().to_string(),
            &out.display().to_string(),
        ]),
        "states a seed",
    );
    assert!(!out.exists());
}

#[test]
fn new_commands_reject_bad_argument_counts() {
    for (args, needle) in [
        (
            vec!["collect-evaluations"],
            "'collect-evaluations' needs exactly two arguments",
        ),
        (
            vec!["collect-evaluations", "a", "b", "c"],
            "'collect-evaluations' needs exactly two arguments",
        ),
    ] {
        failure(&priora(&args), needle);
    }
}
