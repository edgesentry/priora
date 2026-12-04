use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::SerializedFileReader;
use parquet::file::writer::SerializedFileWriter;
use parquet::record::reader::RowIter;
use parquet::record::Field;
use parquet::schema::parser::parse_message_type;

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
                        other => panic!("unexpected field {other:?}"),
                    };
                    (name.clone(), value)
                })
                .collect()
        })
        .collect()
}

fn write_parquet_rows(path: &Path, rows: &[TableRow]) {
    let columns: Vec<String> = rows
        .iter()
        .flat_map(|row| row.iter().map(|(name, _)| name.clone()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let fields: Vec<String> = columns
        .iter()
        .map(|name| format!("OPTIONAL BYTE_ARRAY {name} (UTF8);"))
        .collect();
    let schema = parse_message_type(&format!("message priora {{ {} }}", fields.join(" ")))
        .expect("parquet schema");
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .build();
    let file = fs::File::create(path).expect("create parquet");
    let mut writer =
        SerializedFileWriter::new(file, Arc::new(schema), Arc::new(props)).expect("writer");
    let mut group = writer.next_row_group().expect("row group");
    for column in &columns {
        let mut column_writer = group.next_column().expect("column").expect("column slot");
        let (mut batch, mut levels) = (Vec::new(), Vec::new());
        for row in rows {
            match row
                .iter()
                .find(|(name, _)| name == column)
                .and_then(|(_, value)| value.as_ref())
            {
                Some(text) => {
                    batch.push(ByteArray::from(text.as_str()));
                    levels.push(1);
                }
                None => levels.push(0),
            }
        }
        column_writer
            .typed::<ByteArrayType>()
            .write_batch(&batch, Some(&levels), None)
            .expect("write batch");
        column_writer.close().expect("close column");
    }
    group.close().expect("close group");
    writer.close().expect("close writer");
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
                .any(|(k, v)| k == "id" && v.as_deref() == Some("3"))
        })
        .expect("dataset 3")
        .clone();
    for (k, v) in &mut local_node {
        match k.as_str() {
            "id" => *v = Some("local:zz-dataset-probe".to_owned()),
            "label" => *v = Some("local pin of 3".to_owned()),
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
            row.iter()
                .any(|(k, v)| k == "from" && v.as_deref() == Some("3"))
        })
        .expect("dataset 3 edge")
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

#[test]
fn emit_refuses_local_overlay_rows() {
    let temp = TempDir::new("emit-refuse-overlay");
    let input = temp.path().join("local-snapshot.json");
    let raw = fs::read_to_string(fixture("snapshot.json"))
        .expect("snapshot fixture")
        .replace("\"id\": \"2\"", "\"id\": \"local:zz-dataset-probe\"");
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
