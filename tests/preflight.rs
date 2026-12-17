use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::Field;

type TableRow = Vec<(String, Option<String>)>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("priora-preflight-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }

    fn copy_bundle(&self, name: &str) -> PathBuf {
        let source = fixture(&format!("bundles/{name}"));
        let destination = self.0.join(name);
        fs::create_dir(&destination).expect("bundle copy directory");
        for entry in fs::read_dir(&source).expect("bundle fixture") {
            let entry = entry.expect("bundle entry");
            fs::copy(entry.path(), destination.join(entry.file_name())).expect("bundle file copy");
        }
        destination
    }

    fn path(&self) -> &Path {
        &self.0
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

fn priora_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run priora in directory")
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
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

fn file_hashes(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for entry in fs::read_dir(root).expect("read bundle dir") {
        let entry = entry.expect("bundle entry");
        let path = entry.path();
        if path.is_file() {
            out.insert(
                path.file_name().unwrap().into(),
                fs::read(&path).expect("read bundle file"),
            );
        }
    }
    out
}

fn dir_file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn live_collected_bundle_preflight_prints_readable_asset_ids_not_numeric_indexes() {
    let bundle = fixture("bundles/live-collected-mixed");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let out = success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]));
    assert!(
        out.contains("uses arash2060/so101-generalist-pretrain-v1  arash2060/so101-generalist-pretrain-v1 dataset"),
        "{out}"
    );
    assert!(
        out.contains(
            "uses youliangtan/so101-table-cleanup  youliangtan/so101-table-cleanup dataset"
        ),
        "{out}"
    );
    assert!(
        out.contains("derived_from: youliangtan/so101-table-cleanup"),
        "{out}"
    );
    assert!(
        !out.contains("\n  uses 2 "),
        "numeric manifest indexes must not appear as link targets:\n{out}"
    );
    assert!(
        !out.contains("\n  uses 3 "),
        "numeric manifest indexes must not appear as link targets:\n{out}"
    );
    assert!(
        !out.contains("derived_from: 3\n"),
        "derived_from must name the dataset repo id:\n{out}"
    );
}

#[test]
fn golden_cli_matches_committed_expected_output() {
    let bundle = fixture("bundles/so101-search");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/preflight-expected.txt"
    ));
    assert_eq!(
        success(priora(&[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ])),
        expected
    );
}

#[test]
fn so101_pinned_bundle_cli_matches_committed_golden_output() {
    let bundle = fixture("bundles/so101-pinned");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/preflight-expected-pinned.txt"
    ));
    assert_eq!(
        success(priora(&[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ])),
        expected
    );
}

#[test]
fn preflight_leaves_bundle_and_overlay_bytes_unchanged() {
    let temp = TempDir::new("read-only");
    let bundle = temp.copy_bundle("so101-search");
    let overlay_src = fixture("overlays/so101-mjcf-pin.json");
    let overlay = temp.path().join("overlay.json");
    fs::copy(&overlay_src, &overlay).expect("copy overlay");
    let before_bundle = file_hashes(&bundle);
    let overlay_before = fs::read(&overlay).expect("overlay bytes");
    let empty_cwd = temp.path().join("empty-cwd");
    fs::create_dir(&empty_cwd).expect("empty cwd");
    success(priora_in(
        &empty_cwd,
        &[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ],
    ));
    assert_eq!(file_hashes(&bundle), before_bundle);
    assert_eq!(fs::read(&overlay).expect("overlay after"), overlay_before);
    assert!(dir_file_names(&empty_cwd).is_empty());
}

#[test]
fn preflight_does_not_leak_local_overlay_into_later_bundle() {
    let temp = TempDir::new("bundle-after-preflight");
    let bundle = temp.copy_bundle("so101-search");
    let probe_overlay = temp.path().join("probe.json");
    let raw = fs::read_to_string(fixture("overlays/so101-mjcf-pin.json")).expect("overlay fixture");
    let raw = raw
        .replace("so101-mjcf-pin-example", "zz-local-probe")
        .replace(
            "608122e9ac330a753735f2e18aee73338e9ac407",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        );
    fs::write(&probe_overlay, raw).expect("probe overlay");
    success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &probe_overlay.display().to_string(),
    ]));
    let out_bundle = temp.path().join("out-bundle");
    success(priora(&[
        "bundle",
        &fixture("live").display().to_string(),
        &out_bundle.display().to_string(),
        "preflight-leak-check",
    ]));
    let needles = ["zz-local-probe", "local:", "aaaaaaaaaaaaaaaa"];
    for entry in fs::read_dir(&out_bundle).expect("out bundle files") {
        let path = entry.expect("entry").path();
        let bytes = fs::read(&path).expect("read produced bundle file");
        for needle in needles {
            assert!(
                !bytes
                    .windows(needle.len())
                    .any(|window| window == needle.as_bytes()),
                "{} must not contain {needle:?}",
                path.display()
            );
        }
    }
}

#[test]
fn cli_refusals_exit_two_with_empty_stdout() {
    let bundle = fixture("bundles/so101-search");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    failure(
        &priora(&[
            "preflight",
            "/no/such/bundle",
            &overlay.display().to_string(),
        ]),
        "manifest",
    );
    failure(
        &priora(&[
            "preflight",
            &bundle.display().to_string(),
            "/no/such/overlay.json",
        ]),
        "overlay",
    );
    failure(
        &priora(&["preflight", &bundle.display().to_string()]),
        "preflight",
    );
}

fn read_parquet_rows(path: &Path) -> Vec<TableRow> {
    let file = fs::File::open(path).expect("open parquet");
    let reader = SerializedFileReader::new(file).expect("read parquet");
    RowIter::from_file_into(Box::new(reader))
        .map(|row| {
            row.expect("parquet row")
                .get_column_iter()
                .map(|(name, field)| {
                    let value = match field {
                        Field::Str(text) => Some(text.clone()),
                        Field::Null => None,
                        Field::Double(value) if name == "fps_typed" => Some(format!("{value}")),
                        other => panic!("unexpected field {other:?}"),
                    };
                    (name.clone(), value)
                })
                .collect()
        })
        .collect()
}

fn write_parquet_rows(path: &Path, rows: &[TableRow]) {
    let mut present = Vec::new();
    for row in rows {
        for (name, _) in row {
            if !present.iter().any(|seen| seen == name) {
                present.push(name.clone());
            }
        }
    }
    let table = priora::parquet::table_with_production_columns_named(
        path.file_name()
            .and_then(|name| name.to_str())
            .expect("parquet file name"),
        &present,
        rows,
    )
    .expect("production column order");
    priora::parquet::write_table(path.to_str().expect("utf-8 path"), &table).expect("write table");
}

fn assert_no_needles_in_path(path: &Path, needles: &[&str]) {
    let files: Vec<PathBuf> = if path.is_dir() {
        fs::read_dir(path)
            .expect("read output dir")
            .map(|entry| entry.expect("entry").path())
            .filter(|p| p.is_file())
            .collect()
    } else {
        vec![path.to_path_buf()]
    };
    assert!(!files.is_empty(), "{} produced no files", path.display());
    for file in files {
        let bytes = fs::read(&file).expect("read output file");
        for needle in needles {
            assert!(
                !bytes
                    .windows(needle.len())
                    .any(|window| window == needle.as_bytes()),
                "{} must not contain {needle:?}",
                file.display()
            );
        }
    }
}

#[test]
fn dataset_revision_overlay_cli_matches_committed_golden_output() {
    let bundle = fixture("bundles/so101-search");
    let overlay = fixture("overlays/so101-dataset-revision.json");
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/preflight-dataset-expected.txt"
    ));
    assert_eq!(
        success(priora(&[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ])),
        expected
    );
}

#[test]
fn dataset_revision_overlay_pinned_bundle_cli_matches_committed_golden_output() {
    let bundle = fixture("bundles/so101-pinned");
    let overlay = fixture("overlays/so101-dataset-revision.json");
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/preflight-dataset-expected-pinned.txt"
    ));
    assert_eq!(
        success(priora(&[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ])),
        expected
    );
}

#[test]
fn dataset_revision_preflight_leaves_bundle_unchanged_and_runs_offline() {
    let temp = TempDir::new("dataset-read-only");
    let bundle = temp.copy_bundle("so101-search");
    let overlay = temp.path().join("dataset-overlay.json");
    fs::copy(fixture("overlays/so101-dataset-revision.json"), &overlay).expect("copy overlay");
    let before_bundle = file_hashes(&bundle);
    let overlay_before = fs::read(&overlay).expect("overlay bytes");
    let empty_cwd = temp.path().join("empty-cwd");
    fs::create_dir(&empty_cwd).expect("empty cwd");

    let stub_bin = temp.path().join("stub-bin");
    fs::create_dir(&stub_bin).expect("stub bin");
    let marker = temp.path().join("curl-invoked");
    let curl_stub = stub_bin.join("curl");
    fs::write(
        &curl_stub,
        format!(
            "#!/bin/sh\necho invoked > '{}'\nexit 99\n",
            marker.display()
        ),
    )
    .expect("write curl stub");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&curl_stub, fs::Permissions::from_mode(0o755)).expect("chmod stub");
    }

    let output = Command::new(env!("CARGO_BIN_EXE_priora"))
        .current_dir(&empty_cwd)
        .env("PATH", &stub_bin)
        .env("http_proxy", "http://127.0.0.1:1")
        .env("https_proxy", "http://127.0.0.1:1")
        .args([
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ])
        .output()
        .expect("run priora preflight");
    let stdout = success(output);
    assert!(stdout.contains("local:so101-dataset-revision-example"));
    assert!(!marker.exists(), "preflight must never invoke curl");
    assert_eq!(file_hashes(&bundle), before_bundle);
    assert_eq!(fs::read(&overlay).expect("overlay after"), overlay_before);
    assert!(dir_file_names(&empty_cwd).is_empty());
}

#[test]
fn dataset_revision_overlay_does_not_leak_into_any_documented_export_path() {
    let temp = TempDir::new("dataset-export-leak");
    let bundle = temp.copy_bundle("so101-search");
    let probe_overlay = temp.path().join("probe-dataset.json");
    let raw = fs::read_to_string(fixture("overlays/so101-dataset-revision.json"))
        .expect("dataset overlay fixture")
        .replace("so101-dataset-revision-example", "zz-dataset-probe")
        .replace(
            "f9b5e3f004d4dceee8bc8efbaf55cd013e46b707",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        );
    fs::write(&probe_overlay, raw).expect("write probe overlay");
    let out = success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &probe_overlay.display().to_string(),
    ]));
    assert!(out.contains("local:zz-dataset-probe"), "{out}");

    let bundle_out = temp.path().join("bundle-out");
    success(priora(&[
        "bundle",
        &fixture("live-search").display().to_string(),
        &bundle_out.display().to_string(),
        "export-leak-check",
    ]));
    let collect_out = temp.path().join("collect-search-out");
    success(priora(&[
        "collect-search",
        &fixture("live-search").display().to_string(),
        &collect_out.display().to_string(),
        "scheduled-leak-check",
    ]));
    let emit_out = temp.path().join("emit-out.json");
    success(priora(&[
        "emit",
        &fixture("snapshot.json").display().to_string(),
        &emit_out.display().to_string(),
    ]));
    let rebuild_out = temp.path().join("rebuild-out.json");
    success(priora(&[
        "rebuild",
        &fixture("pins").display().to_string(),
        &rebuild_out.display().to_string(),
    ]));
    let latchbench_out = temp.path().join("latchbench-out");
    success(priora(&[
        "collect-latchbench",
        &fixture("evaluation-candidate-records.json")
            .display()
            .to_string(),
        &latchbench_out.display().to_string(),
    ]));
    let evaluations_out = temp.path().join("collect-evaluations-out");
    success(priora(&[
        "collect-evaluations",
        &fixture("evaluation-candidate-records.json")
            .display()
            .to_string(),
        &evaluations_out.display().to_string(),
    ]));

    let needles = ["zz-dataset-probe", "local:", "bbbbbbbbbbbbbbbb"];
    for target in [
        &bundle_out,
        &collect_out,
        &emit_out,
        &rebuild_out,
        &latchbench_out,
        &evaluations_out,
    ] {
        assert_no_needles_in_path(target, &needles);
    }
}

#[test]
fn bundle_and_collect_search_refuse_local_overlay_rows() {
    let temp = TempDir::new("refuse-overlay-rows");
    let parquet = temp.path().join("contaminated");
    fs::create_dir(&parquet).expect("parquet dir");
    for table in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        fs::copy(fixture("live-search").join(table), parquet.join(table)).expect("copy table");
    }

    let nodes_path = parquet.join("nodes.parquet");
    let mut nodes = read_parquet_rows(&nodes_path);
    let mut local_node = nodes
        .iter()
        .find(|row| {
            row.iter()
                .any(|(k, v)| k == "id" && v.as_deref() == Some("youliangtan/so101-table-cleanup"))
        })
        .expect("youliangtan/so101-table-cleanup dataset")
        .clone();
    for (k, v) in &mut local_node {
        match k.as_str() {
            "id" => *v = Some("local:zz-dataset-probe".to_owned()),
            "label" => *v = Some("local pin of youliangtan/so101-table-cleanup".to_owned()),
            _ => {}
        }
    }
    nodes.push(local_node);
    write_parquet_rows(&nodes_path, &nodes);

    let edges_path = parquet.join("edges.parquet");
    let mut edges = read_parquet_rows(&edges_path);
    let mut local_edge = edges
        .iter()
        .find(|row| {
            row.iter().any(|(k, v)| {
                k == "from" && v.as_deref() == Some("youliangtan/so101-table-cleanup")
            })
        })
        .expect("youliangtan/so101-table-cleanup edge")
        .clone();
    for (k, v) in &mut local_edge {
        if k == "from" {
            *v = Some("local:zz-dataset-probe".to_owned());
        }
    }
    edges.push(local_edge);
    write_parquet_rows(&edges_path, &edges);

    let bundle_out = temp.path().join("bundle-out");
    failure(
        &priora(&[
            "bundle",
            &parquet.display().to_string(),
            &bundle_out.display().to_string(),
            "leaked",
        ]),
        "local:",
    );
    assert!(
        !bundle_out.exists(),
        "bundle must not create output directory for local overlay rows"
    );

    let collect_out = temp.path().join("collect-out");
    failure(
        &priora(&[
            "collect-search",
            &parquet.display().to_string(),
            &collect_out.display().to_string(),
            "leaked",
        ]),
        "local:",
    );
    assert!(
        !collect_out.exists(),
        "collect-search must not create output directory for local overlay rows"
    );
}

const LATCHBENCH_SOURCE: &str =
    "https://github.com/UD-Y/latchbench/tree/2bcf73de934389b70f99f9b3f36f77a6e87aff90";

const HARDWARE_SOURCE: &str = "https://so101-bench.github.io/leaderboard/";
const AFFECTED_HW_MODEL: &str = "DozenDucc/smolvla3";
const AFFECTED_HW_VALIDATION: &str = "preflight-dozenducc-real-hardware-validation";
const UNRELATED_HW_MODEL: &str = "gr00t-n1.7-latchbench-finetunes";
const UNRELATED_HW_VALIDATION: &str = "preflight-gr00t-real-hardware-validation";

fn hardware_validation_extension() -> (Vec<TableRow>, Vec<TableRow>) {
    let retrieved = "2026-12-02T09:50:16Z";
    let affected_validation_row = vec![
        (
            "id".to_owned(),
            Some(AFFECTED_HW_VALIDATION.to_owned()),
        ),
        (
            "kind".to_owned(),
            Some("RealHardwareValidation".to_owned()),
        ),
        (
            "label".to_owned(),
            Some(
                "real-hardware pick-and-place validation on SO-101 follower arm (recorded public source)"
                    .to_owned(),
            ),
        ),
        ("source_url".to_owned(), Some(HARDWARE_SOURCE.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
        (
            "model_version".to_owned(),
            Some("act-so101-v3 checkpoint".to_owned()),
        ),
        (
            "hardware_version".to_owned(),
            Some("SO-101 follower arm hardware revision 2.1".to_owned()),
        ),
        ("license".to_owned(), Some("Apache-2.0".to_owned())),
    ];
    let unrelated_model_row = vec![
        ("id".to_owned(), Some(UNRELATED_HW_MODEL.to_owned())),
        ("kind".to_owned(), Some("Model".to_owned())),
        (
            "label".to_owned(),
            Some("GR00T N1.7 fine-tunes (unrelated to preflight pin)".to_owned()),
        ),
        ("source_url".to_owned(), Some(HARDWARE_SOURCE.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ];
    let unrelated_validation_row = vec![
        ("id".to_owned(), Some(UNRELATED_HW_VALIDATION.to_owned())),
        ("kind".to_owned(), Some("RealHardwareValidation".to_owned())),
        (
            "label".to_owned(),
            Some("Unrelated hardware validation row".to_owned()),
        ),
        ("source_url".to_owned(), Some(HARDWARE_SOURCE.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
        ("model_version".to_owned(), Some("GR00T N1.7 v0".to_owned())),
        (
            "hardware_version".to_owned(),
            Some("SO-101 follower arm hardware revision 9.9".to_owned()),
        ),
    ];
    let affected_in = vec![
        ("from".to_owned(), Some(AFFECTED_HW_MODEL.to_owned())),
        ("to".to_owned(), Some(AFFECTED_HW_VALIDATION.to_owned())),
        ("relation".to_owned(), Some("validated_in".to_owned())),
        (
            "asserting_source".to_owned(),
            Some(HARDWARE_SOURCE.to_owned()),
        ),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ];
    let unrelated_in = vec![
        ("from".to_owned(), Some(UNRELATED_HW_MODEL.to_owned())),
        ("to".to_owned(), Some(UNRELATED_HW_VALIDATION.to_owned())),
        ("relation".to_owned(), Some("validated_in".to_owned())),
        (
            "asserting_source".to_owned(),
            Some(HARDWARE_SOURCE.to_owned()),
        ),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ];
    let performed_on = vec![
        ("from".to_owned(), Some(AFFECTED_HW_VALIDATION.to_owned())),
        ("to".to_owned(), Some("SO-101".to_owned())),
        ("relation".to_owned(), Some("performed_on".to_owned())),
        (
            "asserting_source".to_owned(),
            Some(HARDWARE_SOURCE.to_owned()),
        ),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ];
    (
        vec![
            affected_validation_row,
            unrelated_model_row,
            unrelated_validation_row,
        ],
        vec![affected_in, unrelated_in, performed_on],
    )
}

fn manifest_counts(rows: &[TableRow], column: &str) -> String {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for row in rows {
        if let Some(value) = row
            .iter()
            .find(|(key, _)| key == column)
            .and_then(|(_, value)| value.as_deref())
        {
            *counts.entry(value.to_owned()).or_insert(0) += 1;
        }
    }
    counts
        .iter()
        .map(|(key, count)| format!("    \"{key}\": {count}"))
        .collect::<Vec<_>>()
        .join(",\n")
}

fn write_so101_search_e1_bundle(dest: &Path) {
    fs::create_dir_all(dest).expect("fixture dir");
    for table in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        fs::copy(
            fixture("bundles/so101-search").join(table),
            dest.join(table),
        )
        .expect("copy table");
    }
    let mut nodes = read_parquet_rows(&dest.join("nodes.parquet"));
    let mut edges = read_parquet_rows(&dest.join("edges.parquet"));
    let (extra_nodes, extra_edges) = menagerie_evaluation_extension();
    nodes.extend(extra_nodes);
    edges.extend(extra_edges);
    write_parquet_rows(&dest.join("nodes.parquet"), &nodes);
    write_parquet_rows(&dest.join("edges.parquet"), &edges);
    fs::write(
        dest.join("manifest.json"),
        format!(
            r#"{{
  "format": "priora-static-bundle",
  "format_version": "1",
  "snapshot_id": "so101-search-e1",
  "node_counts": {{
{node_counts}
  }},
  "edge_counts": {{
{edge_counts}
  }},
  "tables": {{
    "nodes.parquet": {{
      "rows": {nodes}
    }},
    "edges.parquet": {{
      "rows": {edges}
    }},
    "conflicts.parquet": {{
      "rows": 2
    }}
  }}
}}
"#,
            nodes = nodes.len(),
            edges = edges.len(),
            node_counts = manifest_counts(&nodes, "kind"),
            edge_counts = manifest_counts(&edges, "relation")
        ),
    )
    .expect("manifest");
}

fn write_so101_search_hardware_preflight_bundle(dest: &Path) {
    fs::create_dir_all(dest).expect("fixture dir");
    for table in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        fs::copy(
            fixture("bundles/so101-search").join(table),
            dest.join(table),
        )
        .expect("copy table");
    }
    let mut nodes = read_parquet_rows(&dest.join("nodes.parquet"));
    let mut edges = read_parquet_rows(&dest.join("edges.parquet"));
    let (extra_nodes, extra_edges) = hardware_validation_extension();
    nodes.extend(extra_nodes);
    edges.extend(extra_edges);
    write_parquet_rows(&dest.join("nodes.parquet"), &nodes);
    write_parquet_rows(&dest.join("edges.parquet"), &edges);
    fs::write(
        dest.join("manifest.json"),
        format!(
            r#"{{
  "format": "priora-static-bundle",
  "format_version": "1",
  "snapshot_id": "so101-search-hardware-preflight",
  "node_counts": {{
{node_counts}
  }},
  "edge_counts": {{
{edge_counts}
  }},
  "tables": {{
    "nodes.parquet": {{
      "rows": {nodes}
    }},
    "edges.parquet": {{
      "rows": {edges}
    }},
    "conflicts.parquet": {{
      "rows": 2
    }}
  }}
}}
"#,
            nodes = nodes.len(),
            edges = edges.len(),
            node_counts = manifest_counts(&nodes, "kind"),
            edge_counts = manifest_counts(&edges, "relation")
        ),
    )
    .expect("manifest");
}

fn menagerie_evaluation_extension() -> (Vec<TableRow>, Vec<TableRow>) {
    let retrieved = "2026-12-02T12:00:00Z";
    let model = "gr00t-n1.7-latchbench-finetunes";
    let evaluation = "latchbench-so101-menagerie-mjcf-pin-eval";
    let other_evaluation = "latchbench-so101-rj45-insertion";
    let environment = "robotstudio_so101";
    let other_environment = "isaaclab-so101";
    let model_row = vec![
        ("id".to_owned(), Some(model.to_owned())),
        ("kind".to_owned(), Some("Model".to_owned())),
        (
            "label".to_owned(),
            Some("GR00T N1.7 fine-tunes v0 and v1 (LatchBench README)".to_owned()),
        ),
        ("source_url".to_owned(), Some(LATCHBENCH_SOURCE.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ];
    let other_environment_row = vec![
        ("id".to_owned(), Some(other_environment.to_owned())),
        ("kind".to_owned(), Some("SimulationAsset".to_owned())),
        (
            "label".to_owned(),
            Some("isaaclab-so101 12a3ecc (IsaacLab-Arena aa36f19)".to_owned()),
        ),
        ("source_url".to_owned(), Some(LATCHBENCH_SOURCE.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
        (
            "format".to_owned(),
            Some("Isaac Lab environment".to_owned()),
        ),
    ];
    let evaluation_row = vec![
        ("id".to_owned(), Some(evaluation.to_owned())),
        ("kind".to_owned(), Some("SimulationEvaluation".to_owned())),
        (
            "label".to_owned(),
            Some(
                "LatchBench SO-101 evaluation on Menagerie MJCF (recorded public source)"
                    .to_owned(),
            ),
        ),
        ("source_url".to_owned(), Some(LATCHBENCH_SOURCE.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
        (
            "model_version".to_owned(),
            Some("GR00T N1.7 v0 and v1 fine-tunes".to_owned()),
        ),
        (
            "environment_version".to_owned(),
            Some(
                "mujoco_menagerie robotstudio_so101 3abca2e302625cec9429c49806121ea2855cef81"
                    .to_owned(),
            ),
        ),
        ("license".to_owned(), Some("Apache-2.0".to_owned())),
        (
            "metric".to_owned(),
            Some("telemetry-vs-oracle gap-closure".to_owned()),
        ),
    ];
    let other_evaluation_row = vec![
        ("id".to_owned(), Some(other_evaluation.to_owned())),
        ("kind".to_owned(), Some("SimulationEvaluation".to_owned())),
        (
            "label".to_owned(),
            Some("LatchBench SO-101 RJ45 insertion (Isaac Lab-Arena)".to_owned()),
        ),
        ("source_url".to_owned(), Some(LATCHBENCH_SOURCE.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
        (
            "model_version".to_owned(),
            Some("GR00T N1.7 v0 and v1 fine-tunes".to_owned()),
        ),
        (
            "environment_version".to_owned(),
            Some(
                "IsaacLab-Arena aa36f19 (Isaac Lab submodule bb0c8e1 , Isaac Sim 6.1.0.0) and isaaclab-so101 12a3ecc"
                    .to_owned(),
            ),
        ),
        ("license".to_owned(), Some("Apache-2.0".to_owned())),
        (
            "metric".to_owned(),
            Some("telemetry-vs-oracle gap-closure".to_owned()),
        ),
    ];
    let evaluated_in = vec![
        ("from".to_owned(), Some(model.to_owned())),
        ("to".to_owned(), Some(evaluation.to_owned())),
        ("relation".to_owned(), Some("evaluated_in".to_owned())),
        (
            "asserting_source".to_owned(),
            Some(LATCHBENCH_SOURCE.to_owned()),
        ),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ];
    let run_on = vec![
        ("from".to_owned(), Some(evaluation.to_owned())),
        ("to".to_owned(), Some(environment.to_owned())),
        ("relation".to_owned(), Some("run_on".to_owned())),
        (
            "asserting_source".to_owned(),
            Some(LATCHBENCH_SOURCE.to_owned()),
        ),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ];
    let other_evaluated_in = vec![
        ("from".to_owned(), Some(model.to_owned())),
        ("to".to_owned(), Some(other_evaluation.to_owned())),
        ("relation".to_owned(), Some("evaluated_in".to_owned())),
        (
            "asserting_source".to_owned(),
            Some(LATCHBENCH_SOURCE.to_owned()),
        ),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ];
    let other_run_on = vec![
        ("from".to_owned(), Some(other_evaluation.to_owned())),
        ("to".to_owned(), Some(other_environment.to_owned())),
        ("relation".to_owned(), Some("run_on".to_owned())),
        (
            "asserting_source".to_owned(),
            Some(LATCHBENCH_SOURCE.to_owned()),
        ),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ];
    let describes = vec![
        ("from".to_owned(), Some(other_environment.to_owned())),
        ("to".to_owned(), Some("SO-101".to_owned())),
        ("relation".to_owned(), Some("describes".to_owned())),
        (
            "asserting_source".to_owned(),
            Some(LATCHBENCH_SOURCE.to_owned()),
        ),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ];
    (
        vec![
            model_row,
            evaluation_row,
            other_environment_row,
            other_evaluation_row,
        ],
        vec![
            evaluated_in,
            run_on,
            other_evaluated_in,
            other_run_on,
            describes,
        ],
    )
}

#[test]
fn preflight_lists_affected_real_hardware_validation_links() {
    let bundle = fixture("bundles/so101-search-hardware-preflight");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let out = success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]));
    assert!(
        out.contains("Affected public real-hardware validation links:\n"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "  {AFFECTED_HW_MODEL}\n    validation: {AFFECTED_HW_VALIDATION}\n    asserting_source: {HARDWARE_SOURCE}\n"
        )),
        "{out}"
    );
    assert!(
        !out.contains(UNRELATED_HW_VALIDATION),
        "unrelated hardware validation must stay out of the affected section:\n{out}"
    );
    assert!(
        !out.contains("Public real-hardware validation links in the recorded bundle: none\n"),
        "{out}"
    );
}

#[test]
fn preflight_mjcf_pin_on_search_bundle_reports_absent_evaluations_and_hardware() {
    let bundle = fixture("bundles/so101-search");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let out = success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]));
    assert!(
        out.contains("Affected public simulation evaluation links: none\n"),
        "{out}"
    );
    assert!(
        out.contains("Public real-hardware validation links in the recorded bundle: none\n"),
        "{out}"
    );
    assert!(
        !out.contains(LATCHBENCH_SOURCE),
        "must not invent evaluation rows:\n{out}"
    );
}

#[test]
fn so101_search_e1_omits_evaluation_on_other_environments() {
    let bundle = fixture("bundles/so101-search-e1");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let out = success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]));
    assert!(
        out.contains("latchbench-so101-menagerie-mjcf-pin-eval"),
        "{out}"
    );
    assert!(
        !out.contains("latchbench-so101-rj45-insertion"),
        "isaaclab evaluation must stay out of the affected section:\n{out}"
    );
}

#[test]
fn so101_search_e1_preflight_reports_affected_menagerie_evaluation() {
    let bundle = fixture("bundles/so101-search-e1");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let expected =
        fs::read_to_string(fixture("overlays/preflight-e1-expected.txt")).expect("e1 golden");
    assert_eq!(
        success(priora(&[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ])),
        expected
    );
}

#[test]
fn evaluation_preflight_leaves_bundle_bytes_unchanged_and_runs_offline() {
    let temp = TempDir::new("e1-read-only");
    let bundle = temp.copy_bundle("so101-search-e1");
    let overlay_src = fixture("overlays/so101-mjcf-pin.json");
    let overlay = temp.path().join("overlay.json");
    fs::copy(&overlay_src, &overlay).expect("copy overlay");
    let before_bundle = file_hashes(&bundle);
    success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]));
    assert_eq!(file_hashes(&bundle), before_bundle);
}

#[test]
#[ignore]
fn write_so101_search_e1_fixture_to_disk() {
    let out_dir = fixture("bundles/so101-search-e1");
    let _ = fs::remove_dir_all(&out_dir);
    write_so101_search_e1_bundle(&out_dir);
}

#[test]
#[ignore]
fn write_so101_search_hardware_preflight_fixture_to_disk() {
    let out_dir = fixture("bundles/so101-search-hardware-preflight");
    let _ = fs::remove_dir_all(&out_dir);
    write_so101_search_hardware_preflight_bundle(&out_dir);
}

#[test]
fn committed_so101_search_e1_fixture_matches_regenerated_tables() {
    let temp = TempDir::new("e1-fixture-parity");
    let generated = temp.path().join("so101-search-e1");
    write_so101_search_e1_bundle(&generated);
    for name in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "manifest.json",
    ] {
        let committed = fixture("bundles/so101-search-e1").join(name);
        let built = generated.join(name);
        assert_eq!(
            fs::read(&committed).expect("committed bytes"),
            fs::read(&built).expect("regenerated bytes"),
            "{name}"
        );
    }
}

#[test]
fn committed_so101_search_hardware_preflight_fixture_matches_regenerated_tables() {
    let temp = TempDir::new("hardware-fixture-parity");
    let generated = temp.path().join("so101-search-hardware-preflight");
    write_so101_search_hardware_preflight_bundle(&generated);
    for name in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "manifest.json",
    ] {
        let committed = fixture("bundles/so101-search-hardware-preflight").join(name);
        let built = generated.join(name);
        assert_eq!(
            fs::read(&committed).expect("committed bytes"),
            fs::read(&built).expect("regenerated bytes"),
            "{name}"
        );
    }
}

#[test]
fn emit_refuses_local_overlay_rows() {
    let temp = TempDir::new("emit-refuse-overlay");
    let input = temp.path().join("local-snapshot.json");
    let raw = fs::read_to_string(fixture("snapshot.json"))
        .expect("snapshot fixture")
        .replace(
            "\"id\": \"arash2060/so101-generalist-pretrain-v1\"",
            "\"id\": \"local:zz-dataset-probe\"",
        );
    fs::write(&input, raw).expect("write local snapshot");
    let out = temp.path().join("emitted.json");
    failure(
        &priora(&[
            "emit",
            &input.display().to_string(),
            &out.display().to_string(),
        ]),
        "local:",
    );
    assert!(
        !out.exists(),
        "emit must not write an output snapshot containing local overlay rows"
    );
}

// ---- Epic N #163: local scene conditions versus recorded public datasets ----

const CONDITIONS_BUNDLE: &str = "bundles/so101-conditions";
const CONDITIONS_OVERLAY: &str = "overlays/so101-conditions.json";
const CONDITIONS_GOLDEN: &str = "overlays/preflight-conditions-expected.txt";
const CONDITIONS_SECTION_HEADING: &str = "Local scene conditions versus recorded datasets";

fn conditions_expected() -> String {
    fs::read_to_string(fixture(CONDITIONS_GOLDEN)).expect("conditions golden")
}

fn conditions_preflight() -> String {
    let bundle = fixture(CONDITIONS_BUNDLE);
    let overlay = fixture(CONDITIONS_OVERLAY);
    success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]))
}

#[test]
fn conditions_overlay_cli_matches_committed_golden_output() {
    let expected = conditions_expected();
    assert_eq!(conditions_preflight(), expected);
    // A second run is byte-identical: no clock, no randomness, no writes.
    assert_eq!(conditions_preflight(), expected);
}

#[test]
fn the_conditions_golden_covers_matched_mismatched_alias_candidate_and_unconfirmed_rows() {
    let out = conditions_preflight();
    assert!(out.contains("    fps: matched\n"), "{out}");
    assert!(
        out.contains("    camera_keys: matched\n"),
        "a matched camera_keys row must exist:\n{out}"
    );
    assert!(
        out.contains("    camera_keys: mismatched\n"),
        "a mismatched row must exist:\n{out}"
    );
    assert!(
        out.contains("      alias: front -> observation.images.front\n"),
        "an alias-matched row must exist:\n{out}"
    );
    assert!(
        out.contains("      candidate: shoulder_pan_pos ~ shoulder_pan.pos\n"),
        "a near-miss candidate line must exist:\n{out}"
    );
    assert!(
        out.contains("    state_names: unconfirmed\n"),
        "a candidate row is unconfirmed, never matched:\n{out}"
    );
    assert!(
        out.contains(
            "    units: unconfirmed\n      local: meters\n      reason: no recorded info.json asserts units\n"
        ),
        "an unasserted premise is unconfirmed with a reason:\n{out}"
    );
    // Every row carries the public source URL and the overlay id.
    assert_eq!(
        out.matches("      overlay: local:so101-conditions-example\n")
            .count(),
        20
    );
    assert_eq!(
        out.matches("/meta/info.json\n      overlay: local:so101-conditions-example\n")
            .count(),
        20,
        "every row carries the asserting info.json URL:\n{out}"
    );
}

#[test]
fn conditions_rows_cover_every_recorded_dataset_sorted_by_id_with_candidates() {
    let out = conditions_preflight();
    let (_, section) = out
        .split_once(CONDITIONS_SECTION_HEADING)
        .expect("conditions section");
    let ids: Vec<usize> = [
        "  1006labs/so101-table-clean-mujoco\n",
        "  arash2060/so101-generalist-pretrain-v1\n",
        "  lerobot/svla_so101_pickplace\n",
        "  youliangtan/so101-table-cleanup\n",
    ]
    .iter()
    .map(|id| {
        section
            .find(id)
            .unwrap_or_else(|| panic!("missing {id} in {section}"))
    })
    .collect();
    assert!(
        ids.windows(2).all(|pair| pair[0] < pair[1]),
        "datasets must be reported sorted by id:\n{section}"
    );
    // Near-miss candidates are listed per dataset, across all of them.
    assert_eq!(out.matches("      candidate: ").count(), 24, "{out}");
    // No row ever claims a robot-specific judgement: the ids come from the
    // bundle rows alone.
    assert!(!out.contains("SO-101\n    fps"), "{out}");
}

#[test]
fn conditions_preflight_runs_offline_and_leaves_every_byte_unchanged() {
    let temp = TempDir::new("conditions-offline");
    let bundle = temp.copy_bundle("so101-conditions");
    let overlay = temp.path().join("conditions-overlay.json");
    fs::copy(fixture(CONDITIONS_OVERLAY), &overlay).expect("copy overlay");
    let before_bundle = file_hashes(&bundle);
    let overlay_before = fs::read(&overlay).expect("overlay bytes");
    let empty_cwd = temp.path().join("empty-cwd");
    fs::create_dir(&empty_cwd).expect("empty cwd");

    // A curl stub that fails the run if anything reaches for the network.
    let stub_bin = temp.path().join("stub-bin");
    fs::create_dir(&stub_bin).expect("stub bin");
    let marker = temp.path().join("curl-invoked");
    let curl_stub = stub_bin.join("curl");
    fs::write(
        &curl_stub,
        format!(
            "#!/bin/sh\necho invoked > '{}'\nexit 99\n",
            marker.display()
        ),
    )
    .expect("write curl stub");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&curl_stub, fs::Permissions::from_mode(0o755)).expect("chmod stub");
    }

    let output = Command::new(env!("CARGO_BIN_EXE_priora"))
        .current_dir(&empty_cwd)
        .env("PATH", &stub_bin)
        .env("http_proxy", "http://127.0.1:1")
        .env("https_proxy", "http://127.0.0.1:1")
        .args([
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ])
        .output()
        .expect("run priora preflight offline");
    let stdout = success(output);
    assert_eq!(stdout, conditions_expected());
    assert!(!marker.exists(), "preflight must never invoke curl");
    assert_eq!(file_hashes(&bundle), before_bundle);
    assert_eq!(fs::read(&overlay).expect("overlay after"), overlay_before);
    assert!(dir_file_names(&empty_cwd).is_empty());
}

#[test]
fn pin_only_overlay_keeps_the_conditions_bundle_output_byte_identical() {
    // The pin stays required and the section purely additive: removing the
    // conditions object reproduces the exact bytes before the section.
    let raw = fs::read_to_string(fixture(CONDITIONS_OVERLAY)).expect("conditions overlay");
    let split = raw.find("  \"conditions\"").expect("conditions block");
    let head = raw[..split].trim_end().trim_end_matches(',');
    let pin_only_raw = format!("{head}\n}}\n");
    let temp = TempDir::new("pin-only-conditions");
    let overlay = temp.path().join("pin-only.json");
    fs::write(&overlay, pin_only_raw).expect("write pin-only overlay");
    let bundle = fixture(CONDITIONS_BUNDLE);
    let out = success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]));
    let expected = conditions_expected();
    let (prefix, _) = expected
        .split_once(CONDITIONS_SECTION_HEADING)
        .expect("the golden carries the conditions section");
    assert_eq!(
        out, prefix,
        "pin-only output must equal the pre-section bytes"
    );
    assert!(!out.contains(CONDITIONS_SECTION_HEADING));
}

#[test]
fn wrong_typed_conditions_overlay_fields_exit_two() {
    let bundle = fixture(CONDITIONS_BUNDLE);
    let base = fs::read_to_string(fixture(CONDITIONS_OVERLAY)).expect("conditions overlay");
    for (from, to, needle) in [
        (
            "\"fps\": 30",
            "\"fps\": \"30\"",
            "conditions 'fps' must be a JSON number",
        ),
        (
            "\"camera_keys\": [\"front\", \"wrist\"]",
            "\"camera_keys\": \"front\"",
            "conditions 'camera_keys' must be an array of strings",
        ),
        (
            "\"aliases\": {}",
            "\"aliases\": []",
            "conditions 'aliases' must be an object mapping a local name to a published name string",
        ),
        (
            "\"units\": \"meters\"",
            "\"units\": [\"meters\"]",
            "conditions 'units' must be a string or a number",
        ),
        (
            "\"units\": \"meters\"",
            "\"mystery\": \"meters\"",
            "conditions has unexpected field 'mystery'",
        ),
    ] {
        let temp = TempDir::new("wrong-conditions");
        let overlay = temp.path().join("overlay.json");
        let raw = base
            .replace(
                "\"aliases\": {\n      \"front\": \"observation.images.front\",\n      \"wrist\": \"observation.images.wrist\"\n    },",
                "\"aliases\": {},",
            )
            .replace(from, to);
        fs::write(&overlay, raw).expect("write overlay");
        failure(
            &priora(&[
                "preflight",
                &bundle.display().to_string(),
                &overlay.display().to_string(),
            ]),
            needle,
        );
    }
}

#[test]
fn malformed_conditions_overlay_json_exits_two() {
    let bundle = fixture(CONDITIONS_BUNDLE);
    let temp = TempDir::new("bad-conditions");
    let overlay = temp.path().join("overlay.json");
    fs::write(&overlay, "{ not-json").expect("write bad overlay");
    failure(
        &priora(&[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ]),
        "invalid overlay",
    );
}

#[test]
fn recorded_conditions_bundle_datasets_carry_the_typed_fps_column() {
    // The typed numeric column is present on every ingested Dataset node,
    // with the raw source text kept beside it.
    let rows = read_parquet_rows(&fixture(CONDITIONS_BUNDLE).join("nodes.parquet"));
    let cell = |row: &TableRow, name: &str| {
        row.iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.clone())
    };
    let mut datasets = 0;
    for row in &rows {
        if cell(row, "kind").as_deref() != Some("Dataset") {
            continue;
        }
        datasets += 1;
        assert_eq!(cell(row, "fps").as_deref(), Some("30"), "raw fps text");
        assert_eq!(
            cell(row, "fps_typed").as_deref(),
            Some("30"),
            "typed fps column"
        );
        assert!(cell(row, "camera_keys").is_some(), "camera keys ingested");
        assert!(cell(row, "action_names").is_some(), "action names ingested");
        assert!(cell(row, "state_names").is_some(), "state names ingested");
    }
    assert_eq!(
        datasets, 4,
        "every recorded dataset is ingested: {datasets}"
    );
}

#[test]
fn preflight_help_documents_the_conditions_matching_rules() {
    let out = success(priora(&["preflight", "--help"]));
    assert!(out.contains("priora preflight"), "{out}");
    assert!(out.contains("conditions object"), "{out}");
    assert!(
        out.contains("keeping only ASCII letters and digits and lowercasing them"),
        "the near-miss rule must be documented:\n{out}"
    );
    assert!(
        out.contains("fps compares through the ingested typed numeric column (fps_typed)"),
        "the typed comparison must be documented:\n{out}"
    );
    assert!(
        out.contains("exits 2"),
        "the overlay error exit code must be documented:\n{out}"
    );
}

#[test]
fn schema_output_describes_the_overlay_conditions() {
    let out = success(priora(&["schema"]));
    assert!(out.contains("\"overlay_conditions\""), "{out}");
    assert!(
        out.contains("printed as a candidate line under an unconfirmed row, never matched"),
        "{out}"
    );
    assert!(
        out.contains("\"fps_typed\""),
        "the typed column is named: {out}"
    );
}

#[test]
fn compare_default_text_on_the_conditions_bundle_is_unchanged() {
    // The default compare output on a bundle whose datasets carry ingested
    // conditions properties is byte-identical to one committed golden of the
    // whole stdout, and no conditions text appears in it.
    let bundle = fixture(CONDITIONS_BUNDLE).display().to_string();
    let out = success(priora(&["compare", &bundle, &bundle]));
    let golden = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/bundles/compare-conditions-self-expected.txt"
    ));
    assert_eq!(out, golden);
    assert!(!out.contains(CONDITIONS_SECTION_HEADING), "{out}");
    assert!(!out.contains("fps_typed"), "{out}");
}

#[test]
fn the_conditions_bundle_publishes_through_the_allow_listed_columns() {
    // The ingested columns are publish-allow-listed, so the recorded bundle
    // lays out into a v1 snapshot tree offline.
    let temp = TempDir::new("conditions-publish");
    let out = temp.path().join("published");
    let bundle = fixture(CONDITIONS_BUNDLE).display().to_string();
    let printed = success(priora(&[
        "publish-layout",
        &bundle,
        &out.display().to_string(),
    ]));
    assert!(
        printed.contains("v1/snapshots/so101-conditions"),
        "{printed}"
    );
    assert!(out
        .join("v1/snapshots/so101-conditions/nodes.parquet")
        .is_file());
    assert!(out
        .join("v1/snapshots/so101-conditions/search-index.parquet")
        .is_file());
    assert!(out.join("v1/latest/manifest.json").is_file());
}
