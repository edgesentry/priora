use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Barrier};
use std::thread;

use parquet::basic::Compression;
use parquet::file::reader::{FileReader, SerializedFileReader};
use priora::sha256::hex_digest;
use serde_json::Value;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-publish-layout-{}-{tag}",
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

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn fixture(name: &str) -> PathBuf {
    root().join("fixtures").join(name)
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
    assert!(output.stderr.is_empty(), "successful command wrote stderr");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(needle), "missing {needle:?}:\n{stderr}");
}

fn publish(bundle: &Path, out: &Path) -> Output {
    priora(&[
        "publish-layout",
        bundle.to_str().expect("UTF-8 bundle path"),
        out.to_str().expect("UTF-8 output path"),
    ])
}

fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, files: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).expect("read tree") {
            let path = entry.expect("tree entry").path();
            if path.is_dir() {
                walk(base, &path, files);
            } else {
                let name = path
                    .strip_prefix(base)
                    .expect("tree prefix")
                    .to_string_lossy()
                    .replace('\\', "/");
                files.insert(name, fs::read(&path).expect("tree file"));
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(dir, dir, &mut files);
    files
}

fn copy_bundle(source: &Path, destination: &Path) {
    fs::create_dir(destination).expect("bundle copy directory");
    for entry in fs::read_dir(source).expect("bundle source") {
        let entry = entry.expect("bundle source entry");
        fs::copy(entry.path(), destination.join(entry.file_name())).expect("bundle file copy");
    }
}

fn json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("JSON file")).expect("parse JSON")
}

fn write_json(path: &Path, value: &Value) {
    let mut bytes = serde_json::to_vec_pretty(value).expect("serialize JSON");
    bytes.push(b'\n');
    fs::write(path, bytes).expect("write JSON");
}

fn assert_manifest_checksums(manifest_path: &Path, snapshot_dir: &Path) {
    let manifest = json(manifest_path);
    for (name, entry) in manifest["files"].as_object().expect("files object") {
        let actual = hex_digest(&fs::read(snapshot_dir.join(name)).expect("checksummed file"));
        assert_eq!(entry["sha256"].as_str(), Some(actual.as_str()), "{name}");
    }
}

#[test]
fn golden_tree_checksums_pointer_and_committed_compatibility() {
    let temp = TempDir::new("golden");
    let bundle = fixture("bundles/so101-search");
    let out = temp.0.join("out");
    assert_eq!(
        success(publish(&bundle, &out)),
        format!(
            "Published so101-search: v1/latest -> v1/snapshots/so101-search (5 files) -> {}\n",
            out.display()
        )
    );
    let files = tree(&out);
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "v1/latest/manifest.json",
            "v1/snapshots/so101-search/conflicts.parquet",
            "v1/snapshots/so101-search/edges.parquet",
            "v1/snapshots/so101-search/manifest.json",
            "v1/snapshots/so101-search/nodes.parquet",
            "v1/snapshots/so101-search/search-index.parquet",
        ]
    );
    let snapshot_dir = out.join("v1/snapshots/so101-search");
    let pointer_path = out.join("v1/latest/manifest.json");
    let snapshot_path = snapshot_dir.join("manifest.json");
    assert_eq!(
        fs::read_to_string(&pointer_path).expect("pointer"),
        include_str!("golden/publish_layout/v1/latest/manifest.json")
    );
    assert_eq!(
        fs::read_to_string(&snapshot_path).expect("snapshot manifest"),
        include_str!("golden/publish_layout/v1/snapshots/so101-search/manifest.json")
    );
    for name in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        assert_eq!(
            fs::read(snapshot_dir.join(name)).expect("published table"),
            fs::read(bundle.join(name)).expect("fixture table"),
            "{name} was not copied byte-for-byte"
        );
    }

    let pointer = json(&pointer_path);
    let snapshot = json(&snapshot_path);
    let compatibility = json(&root().join("ontology/snapshot-compat.json"));
    let minimum = compatibility["min_priora_version"]
        .as_str()
        .expect("committed minimum version");
    let parts = minimum.split('.').collect::<Vec<_>>();
    assert_eq!(parts.len(), 3);
    assert!(parts
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())));
    let schema = {
        let schema_json = fs::read(root().join("schema.json")).expect("schema.json");
        let linkml = fs::read(root().join("ontology/lineage.linkml.yaml")).expect("LinkML schema");
        let mut input = b"priora-schema-version-v1\0".to_vec();
        for part in [&schema_json, &linkml] {
            input.extend_from_slice(&(part.len() as u64).to_be_bytes());
            input.extend_from_slice(part);
        }
        format!("schema-sha256:{}", hex_digest(&input))
    };
    for doc in [&pointer, &snapshot] {
        for field in [
            "format",
            "data_format_major",
            "snapshot_id",
            "schema_version",
            "min_priora_version",
        ] {
            assert!(
                doc.get(field)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty()),
                "missing non-empty {field}"
            );
        }
        assert_eq!(doc["schema_version"].as_str(), Some(schema.as_str()));
        assert_eq!(doc["min_priora_version"].as_str(), Some(minimum));
        let entries = doc["files"].as_object().expect("files object");
        assert!(!entries.is_empty());
        for (name, entry) in entries {
            let expected = hex_digest(&fs::read(snapshot_dir.join(name)).expect("named file"));
            assert_eq!(entry["sha256"].as_str(), Some(expected.as_str()), "{name}");
        }
    }
    assert_eq!(
        pointer["files"].as_object().map(|files| files.len()),
        Some(5)
    );
    let snapshot_files = snapshot["files"].as_object().expect("snapshot files");
    assert_eq!(snapshot_files.len(), 4);
    assert!(snapshot_files
        .values()
        .all(|entry| entry["rows"].as_u64().is_some()));
    assert_eq!(snapshot_files["nodes.parquet"]["rows"], 13);
    let index_entry = &snapshot_files["search-index.parquet"];
    assert_eq!(index_entry["rows"], snapshot_files["nodes.parquet"]["rows"]);
    assert_eq!(index_entry["format"], "priora-search-index");
    assert_eq!(index_entry["index_format_version"], "1");
    assert_eq!(
        pointer["files"]["search-index.parquet"]["format"],
        "priora-search-index"
    );
    assert_eq!(
        pointer["files"]["search-index.parquet"]["index_format_version"],
        "1"
    );
    let relative = pointer["snapshot_path"].as_str().expect("snapshot_path");
    assert_eq!(relative, "snapshots/so101-search");
    let resolved = out.join("v1").join(relative);
    assert!(resolved.starts_with(out.join("v1")) && resolved.is_dir());
    assert_eq!(resolved, snapshot_dir);
    assert_eq!(
        pointer["files"]["manifest.json"]["sha256"].as_str(),
        Some(
            hex_digest(&fs::read(resolved.join("manifest.json")).expect("resolved manifest"))
                .as_str()
        )
    );
}

#[test]
fn snappy_compressed_conflicts_are_read_and_published() {
    let temp = TempDir::new("snappy");
    let bundle = fixture("bundles/so101-search-snappy");
    let reader = SerializedFileReader::new(
        fs::File::open(bundle.join("conflicts.parquet")).expect("Snappy fixture"),
    )
    .expect("Snappy fixture metadata");
    assert!(reader
        .metadata()
        .row_groups()
        .iter()
        .flat_map(|group| group.columns())
        .all(|column| column.compression() == Compression::SNAPPY));

    let out = temp.0.join("out");
    assert_eq!(
        success(publish(&bundle, &out)),
        format!(
            "Published so101-search-snappy: v1/latest -> v1/snapshots/so101-search-snappy (5 files) -> {}\n",
            out.display()
        )
    );
    let snapshot = out.join("v1/snapshots/so101-search-snappy");
    assert!(out.join("v1/latest/manifest.json").is_file());
    assert_eq!(
        fs::read(snapshot.join("conflicts.parquet")).expect("published Snappy table"),
        fs::read(bundle.join("conflicts.parquet")).expect("fixture Snappy table")
    );
    assert_manifest_checksums(&snapshot.join("manifest.json"), &snapshot);
}

#[test]
fn another_data_format_major_is_untouched() {
    let temp = TempDir::new("other-major");
    let out = temp.0.join("out");
    let sentinel = out.join("v2/future/sentinel.bin");
    fs::create_dir_all(sentinel.parent().expect("sentinel parent")).expect("v2 directory");
    fs::write(&sentinel, b"future major\0bytes").expect("v2 sentinel");
    let before = tree(&out.join("v2"));
    success(publish(&fixture("bundles/so101-search"), &out));
    assert_eq!(tree(&out.join("v2")), before);
}

#[test]
fn a_new_snapshot_moves_the_pointer_without_touching_the_previous_snapshot() {
    let temp = TempDir::new("second-snapshot");
    let out = temp.0.join("out");
    success(publish(&fixture("bundles/so101-search"), &out));
    let first = out.join("v1/snapshots/so101-search");
    let first_bytes = tree(&first);
    let old_pointer = fs::read(out.join("v1/latest/manifest.json")).expect("old pointer");
    success(publish(&fixture("bundles/so101-search-e1"), &out));
    assert_eq!(tree(&first), first_bytes);
    assert!(out
        .join("v1/snapshots/so101-search-e1/manifest.json")
        .is_file());
    let pointer_path = out.join("v1/latest/manifest.json");
    assert_ne!(fs::read(&pointer_path).expect("new pointer"), old_pointer);
    let pointer = json(&pointer_path);
    assert_eq!(pointer["snapshot_id"].as_str(), Some("so101-search-e1"));
    assert_eq!(
        pointer["snapshot_path"].as_str(),
        Some("snapshots/so101-search-e1")
    );
}

#[test]
fn republishing_is_idempotent_but_changed_table_bytes_are_rejected() {
    let temp = TempDir::new("immutable");
    let out = temp.0.join("out");
    let bundle = fixture("bundles/so101-search");
    success(publish(&bundle, &out));
    let first = out.join("v1/snapshots/so101-search");
    let first_bytes = tree(&first);
    success(publish(&bundle, &out));
    assert_eq!(tree(&first), first_bytes);
    let before_conflict = tree(&out);

    let changed = temp.0.join("changed");
    copy_bundle(&fixture("bundles/so101-search-e1"), &changed);
    let manifest_path = changed.join("manifest.json");
    let mut manifest = json(&manifest_path);
    manifest["snapshot_id"] = Value::String("so101-search".to_owned());
    write_json(&manifest_path, &manifest);
    failure(&publish(&changed, &out), "nodes.parquet");
    assert_eq!(tree(&out), before_conflict);
}

#[test]
fn an_invalid_bundle_exits_two_and_writes_nothing() {
    let temp = TempDir::new("invalid");
    let bundle = temp.0.join("bundle");
    copy_bundle(&fixture("bundles/so101-search"), &bundle);
    let manifest_path = bundle.join("manifest.json");
    let mut manifest = json(&manifest_path);
    let rows = manifest["tables"]["nodes.parquet"]["rows"]
        .as_u64()
        .expect("node row count");
    manifest["tables"]["nodes.parquet"]["rows"] = Value::from(rows + 1);
    write_json(&manifest_path, &manifest);
    let out = temp.0.join("out");
    failure(&publish(&bundle, &out), "row count mismatch");
    assert!(!out.exists(), "invalid input created output");
}

#[test]
fn dot_snapshot_ids_are_rejected_by_bundle_and_publish_layout() {
    let temp = TempDir::new("dot-snapshot-ids");
    let source = fixture("bundles/so101-search");
    for (tag, id) in [("dot", "."), ("dotdot", "..")] {
        let bundle = temp.0.join(format!("bundle-{tag}"));
        copy_bundle(&source, &bundle);
        let manifest_path = bundle.join("manifest.json");
        let mut manifest = json(&manifest_path);
        manifest["snapshot_id"] = Value::String(id.to_owned());
        write_json(&manifest_path, &manifest);

        let out = temp.0.join(format!("out-{tag}"));
        let before = tree(&temp.0);
        failure(
            &publish(&bundle, &out),
            &format!("invalid snapshot id '{id}'"),
        );
        assert_eq!(tree(&temp.0), before);
        assert!(
            !out.exists()
                || fs::read_dir(&out)
                    .expect("output directory")
                    .next()
                    .is_none(),
            "invalid snapshot id created output"
        );

        let bundled = temp.0.join(format!("b-{tag}"));
        let before = tree(&temp.0);
        failure(
            &priora(&[
                "bundle",
                source.to_str().expect("UTF-8 fixture path"),
                bundled.to_str().expect("UTF-8 bundle path"),
                id,
            ]),
            &format!("invalid snapshot id '{id}'"),
        );
        assert_eq!(tree(&temp.0), before);
        assert!(
            !bundled.exists()
                || fs::read_dir(&bundled)
                    .expect("bundle output directory")
                    .next()
                    .is_none(),
            "invalid snapshot id created a bundle"
        );
    }
}

#[test]
fn stale_staging_and_pointer_files_do_not_block_publishing() {
    let temp = TempDir::new("stale-staging");
    let bundle = fixture("bundles/so101-search");
    let out = temp.0.join("out");
    let stale = out.join("v1/snapshots/.tmp-so101-search-1-0");
    fs::create_dir_all(&stale).expect("stale staging directory");
    fs::write(stale.join("nodes.parquet"), b"partial").expect("stale staging file");
    let stale_pointer = out.join("v1/latest/.manifest.json.1.tmp");
    fs::create_dir_all(stale_pointer.parent().expect("pointer parent")).expect("latest directory");
    fs::write(&stale_pointer, b"stale pointer").expect("stale pointer file");

    success(publish(&bundle, &out));
    let snapshot_dir = out.join("v1/snapshots/so101-search");
    assert_eq!(
        tree(&snapshot_dir)
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "conflicts.parquet",
            "edges.parquet",
            "manifest.json",
            "nodes.parquet",
            "search-index.parquet",
        ]
    );
    assert_eq!(
        fs::read_to_string(snapshot_dir.join("manifest.json")).expect("snapshot manifest"),
        include_str!("golden/publish_layout/v1/snapshots/so101-search/manifest.json")
    );
    assert_eq!(
        fs::read_to_string(out.join("v1/latest/manifest.json")).expect("pointer"),
        include_str!("golden/publish_layout/v1/latest/manifest.json")
    );
    for name in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        assert_eq!(
            fs::read(snapshot_dir.join(name)).expect("published table"),
            fs::read(bundle.join(name)).expect("fixture table")
        );
    }
    assert_eq!(
        fs::read(stale.join("nodes.parquet")).expect("untouched stale staging file"),
        b"partial"
    );
    assert_eq!(
        fs::read(&stale_pointer).expect("untouched stale pointer"),
        b"stale pointer"
    );

    let before = tree(&out);
    success(publish(&bundle, &out));
    assert_eq!(tree(&out), before, "second publication was not idempotent");
}

#[test]
fn a_partial_final_snapshot_is_refused_without_replacing_it_or_the_pointer() {
    let temp = TempDir::new("partial-final");
    let bundle = fixture("bundles/so101-search");
    let out = temp.0.join("out");
    let snapshot_dir = out.join("v1/snapshots/so101-search");
    fs::create_dir_all(&snapshot_dir).expect("partial snapshot directory");
    fs::write(snapshot_dir.join("nodes.parquet"), b"truncated").expect("partial table");
    let before = tree(&snapshot_dir);

    // A partial final snapshot is refused as immutable; only this run's staging is removed.
    let output = publish(&bundle, &out);
    let differing = snapshot_dir.join("nodes.parquet");
    failure(
        &output,
        &format!("immutable snapshot file '{}'", differing.display()),
    );
    assert_eq!(tree(&snapshot_dir), before);
    assert!(!out.join("v1/latest/manifest.json").exists());
    let entries = fs::read_dir(out.join("v1/snapshots"))
        .expect("snapshots directory")
        .map(|entry| {
            entry
                .expect("snapshot entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(entries, ["so101-search"]);
}

#[test]
fn concurrent_publishers_are_idempotent_and_leave_no_staging_files() {
    let temp = TempDir::new("concurrent");
    let bundle = fixture("bundles/so101-search");
    for iteration in 0..20 {
        let out = temp.0.join(format!("out-{iteration}"));
        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let barrier = Arc::clone(&barrier);
            let bundle = bundle.clone();
            let out = out.clone();
            handles.push(thread::spawn(move || {
                barrier.wait();
                let args = [
                    "publish-layout".into(),
                    bundle.to_string_lossy().into_owned(),
                    out.to_string_lossy().into_owned(),
                ];
                priora::cli::run(&args)
            }));
        }
        for handle in handles {
            handle
                .join()
                .expect("publisher thread")
                .expect("concurrent publish-layout");
        }

        assert_eq!(
            tree(&out).keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "v1/latest/manifest.json",
                "v1/snapshots/so101-search/conflicts.parquet",
                "v1/snapshots/so101-search/edges.parquet",
                "v1/snapshots/so101-search/manifest.json",
                "v1/snapshots/so101-search/nodes.parquet",
                "v1/snapshots/so101-search/search-index.parquet",
            ]
        );
        let snapshot_dir = out.join("v1/snapshots/so101-search");
        let snapshots = fs::read_dir(out.join("v1/snapshots"))
            .expect("snapshots directory")
            .map(|entry| {
                entry
                    .expect("snapshot entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(snapshots, ["so101-search"]);
        assert_manifest_checksums(&snapshot_dir.join("manifest.json"), &snapshot_dir);
        assert_manifest_checksums(&out.join("v1/latest/manifest.json"), &snapshot_dir);
    }
}

#[test]
fn every_recorded_bundle_publishes_and_remains_loadable_without_modification() {
    let temp = TempDir::new("all-fixtures");
    let bundles = fixture("bundles");
    let before = tree(&bundles);
    let intent = root().join("intents/query_help_all_datasets.json");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let mut count = 0;
    for entry in fs::read_dir(&bundles).expect("bundle fixtures") {
        let bundle = entry.expect("bundle fixture").path();
        if !bundle.join("manifest.json").is_file() {
            continue;
        }
        count += 1;
        let name = bundle.file_name().expect("bundle name").to_string_lossy();
        let out = temp.0.join("published").join(name.as_ref());
        success(publish(&bundle, &out));
        let path = bundle.to_str().expect("UTF-8 fixture path");
        success(priora(&[
            "query",
            path,
            intent.to_str().expect("UTF-8 intent path"),
        ]));
        success(priora(&["compare", path, path]));
        let preflight = priora(&[
            "preflight",
            path,
            overlay.to_str().expect("UTF-8 overlay path"),
        ]);
        if preflight.status.success() {
            success(preflight);
        } else {
            // Some specialised fixtures do not contain this overlay's asset; that refusal is
            // reached only after their bundle has loaded and validated successfully.
            failure(&preflight, "overlay pin asset");
        }
    }
    assert!(count > 1, "no recorded bundles were exercised");
    assert_eq!(tree(&bundles), before);
}

fn skip_line_comment(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize) -> usize {
    i += 2;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    i
}

fn skip_quoted_string(bytes: &[u8], mut i: usize) -> usize {
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
        } else if bytes[i] == b'"' {
            return i + 1;
        } else {
            i += 1;
        }
    }
    i
}

fn skip_raw_string(bytes: &[u8], i: usize) -> Option<usize> {
    let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
    let r_pos = if bytes[i] == b'r' && !prev_is_ident {
        i
    } else if matches!(bytes[i], b'b' | b'c')
        && !prev_is_ident
        && i + 1 < bytes.len()
        && bytes[i + 1] == b'r'
    {
        i + 1
    } else {
        return None;
    };
    let mut j = r_pos + 1;
    let mut hashes = 0usize;
    while j < bytes.len() && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if j >= bytes.len() || bytes[j] != b'"' {
        return None;
    }
    j += 1;
    while j < bytes.len() {
        if bytes[j] == b'"' {
            let mut k = j + 1;
            let mut matched = 0usize;
            while matched < hashes && k < bytes.len() && bytes[k] == b'#' {
                matched += 1;
                k += 1;
            }
            if matched == hashes {
                return Some(k);
            }
        }
        j += 1;
    }
    Some(bytes.len())
}

fn skip_char_or_lifetime(source: &str, bytes: &[u8], i: usize) -> usize {
    if i + 1 >= bytes.len() {
        return i + 1;
    }
    if bytes[i + 1] == b'\\' {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'\n' {
            if bytes[j] == b'\\' {
                j = (j + 2).min(bytes.len());
            } else if bytes[j] == b'\'' {
                return j + 1;
            } else {
                j += 1;
            }
        }
        return i + 1;
    }
    if let Some(ch) = source[i + 1..].chars().next() {
        let after = i + 1 + ch.len_utf8();
        if after < bytes.len() && bytes[after] == b'\'' {
            return after + 1;
        }
    }
    i + 1
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i = skip_line_comment(bytes, i);
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i = skip_block_comment(bytes, i);
        } else {
            break;
        }
    }
    i
}

fn skip_non_code_token(source: &str, bytes: &[u8], i: usize) -> Option<usize> {
    if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
        Some(skip_line_comment(bytes, i))
    } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
        Some(skip_block_comment(bytes, i))
    } else if let Some(end) = skip_raw_string(bytes, i) {
        Some(end)
    } else if bytes[i] == b'"' {
        Some(skip_quoted_string(bytes, i))
    } else if bytes[i] == b'\'' {
        Some(skip_char_or_lifetime(source, bytes, i))
    } else {
        None
    }
}

fn read_ident(bytes: &[u8], i: usize) -> Option<(&[u8], usize)> {
    if i >= bytes.len() || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    Some((&bytes[i..j], j))
}

fn item_requires_semicolon(bytes: &[u8], mut i: usize) -> bool {
    i = skip_ws_and_comments(bytes, i);
    if let Some((ident, next)) = read_ident(bytes, i) {
        if ident == b"pub" {
            i = skip_ws_and_comments(bytes, next);
            if i < bytes.len() && bytes[i] == b'(' {
                let mut depth = 1usize;
                i += 1;
                while i < bytes.len() && depth > 0 {
                    match bytes[i] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                i = skip_ws_and_comments(bytes, i);
            }
        }
    }
    let Some((ident, next)) = read_ident(bytes, i) else {
        return false;
    };
    if matches!(ident, b"let" | b"static" | b"type" | b"use") {
        return true;
    }
    if ident == b"const" {
        let after = skip_ws_and_comments(bytes, next);
        if let Some((second, _)) = read_ident(bytes, after) {
            return !matches!(second, b"fn" | b"unsafe" | b"extern");
        }
        return true;
    }
    false
}

fn match_cfg_test_attr(source: &str, bytes: &[u8], i: usize) -> Option<usize> {
    if i + 1 >= bytes.len() || bytes[i] != b'#' || bytes[i + 1] != b'[' {
        return None;
    }
    let mut j = i + 2;
    let mut bracket_depth = 1usize;
    let mut compact = String::new();
    while j < bytes.len() && bracket_depth > 0 {
        if let Some(next) = skip_non_code_token(source, bytes, j) {
            compact.push_str(&source[j..next]);
            j = next;
        } else if bytes[j] == b'[' {
            bracket_depth += 1;
            compact.push('[');
            j += 1;
        } else if bytes[j] == b']' {
            bracket_depth -= 1;
            if bracket_depth > 0 {
                compact.push(']');
            }
            j += 1;
        } else {
            let ch = source[j..].chars().next()?;
            if !ch.is_ascii_whitespace() {
                compact.push(ch);
            }
            j += ch.len_utf8();
        }
    }
    if bracket_depth == 0 && (compact == "cfg(test)" || compact == "cfg(all(test))") {
        Some(j)
    } else {
        None
    }
}

fn skip_cfg_test_item(source: &str, bytes: &[u8], mut i: usize) -> usize {
    loop {
        i = skip_ws_and_comments(bytes, i);
        if i + 1 < bytes.len() && bytes[i] == b'#' && bytes[i + 1] == b'[' {
            i += 2;
            let mut bracket_depth = 1usize;
            while i < bytes.len() && bracket_depth > 0 {
                if let Some(next) = skip_non_code_token(source, bytes, i) {
                    i = next;
                } else if bytes[i] == b'[' {
                    bracket_depth += 1;
                    i += 1;
                } else if bytes[i] == b']' {
                    bracket_depth -= 1;
                    i += 1;
                } else {
                    i += 1;
                }
            }
        } else {
            break;
        }
    }

    let needs_semicolon = item_requires_semicolon(bytes, i);
    let mut brace_depth = 0usize;
    let mut delim_depth = 0usize;
    while i < bytes.len() {
        if let Some(next) = skip_non_code_token(source, bytes, i) {
            i = next;
            continue;
        }
        match bytes[i] {
            b'(' | b'[' => {
                delim_depth += 1;
                i += 1;
            }
            b')' | b']' => {
                if brace_depth == 0 && delim_depth == 0 {
                    break;
                }
                delim_depth -= 1;
                i += 1;
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                if brace_depth == 0 && delim_depth == 0 {
                    break;
                }
                brace_depth -= 1;
                i += 1;
                if brace_depth == 0 && delim_depth == 0 && !needs_semicolon {
                    let next = skip_ws_and_comments(bytes, i);
                    if next >= bytes.len() || !matches!(bytes[next], b',' | b';') {
                        break;
                    }
                }
            }
            b';' | b',' if brace_depth == 0 && delim_depth == 0 => {
                i += 1;
                break;
            }
            _ => i += 1,
        }
    }
    i
}

fn production_rust(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next) = skip_non_code_token(source, bytes, i) {
            out.push_str(&source[i..next]);
            i = next;
            continue;
        }
        if let Some(next) = match_cfg_test_attr(source, bytes, i) {
            i = skip_cfg_test_item(source, bytes, next);
            out.push('\n');
            continue;
        }
        let ch = source[i..].chars().next().expect("valid UTF-8");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_forbidden_publish_token(source: &str) -> Option<&'static str> {
    let production = production_rust(source)
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<String>();
    ["std::net", "TcpStream", "Command::new", "http", "curl"]
        .into_iter()
        .find(|forbidden| production.contains(forbidden))
}

#[test]
fn publish_implementation_has_no_network_or_subprocess_escape() {
    for name in ["publish_layout.rs", "sha256.rs"] {
        let source = fs::read_to_string(root().join("src").join(name)).expect("module source");
        if let Some(forbidden) = find_forbidden_publish_token(&source) {
            panic!("{name} contains forbidden token {forbidden:?}");
        }
    }
}

#[test]
fn publish_offline_scan_catches_forbidden_call_after_cfg_test_helper() {
    let source = concat!(
        "pub fn before() {}\n",
        "#[cfg(test)]\n",
        "fn test_helper() { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
        "pub fn after() { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
    );
    assert_eq!(find_forbidden_publish_token(source), Some("Command::new"));
    let clean_after_helper = concat!(
        "pub fn before() {}\n",
        "#[cfg(test)]\n",
        "fn test_helper() { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
        "pub fn after() -> usize { 1 }\n",
    );
    assert_eq!(find_forbidden_publish_token(clean_after_helper), None);
}

#[test]
fn publish_offline_scan_handles_comma_terminated_cfg_test_items() {
    let struct_field = concat!(
        "struct S {\n",
        "    #[cfg(test)]\n",
        "    test_only: u32,\n",
        "    prod: u32,\n",
        "}\n",
        "pub fn after() { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
    );
    assert_eq!(
        find_forbidden_publish_token(struct_field),
        Some("Command::new")
    );

    let enum_variant = concat!(
        "enum E {\n",
        "    #[cfg(test)]\n",
        "    TestStruct { x: u32 },\n",
        "    Prod,\n",
        "}\n",
        "pub fn after() { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
    );
    assert_eq!(
        find_forbidden_publish_token(enum_variant),
        Some("Command::new")
    );

    let match_arm = concat!(
        "pub fn f(x: u8) {\n",
        "    match x {\n",
        "        #[cfg(test)]\n",
        "        0 => 1,\n",
        "        _ => { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
        "    }\n",
        "}\n",
    );
    assert_eq!(
        find_forbidden_publish_token(match_arm),
        Some("Command::new")
    );

    let clean_match_arm = concat!(
        "pub fn f(x: u8) -> u8 {\n",
        "    match x {\n",
        "        #[cfg(test)]\n",
        "        0 => { let _ = ",
        "Command::new",
        "(\"curl\"); 1 },\n",
        "        _ => 2,\n",
        "    }\n",
        "}\n",
    );
    assert_eq!(find_forbidden_publish_token(clean_match_arm), None);
}

#[test]
fn publish_offline_scan_ignores_cfg_test_marker_inside_raw_c_string() {
    let source = concat!(
        "pub fn before() {\n",
        "    let _ = cr#\"prefix \" #[cfg(test)]\"#;\n",
        "}\n",
        "pub fn after() { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
    );
    assert_eq!(find_forbidden_publish_token(source), Some("Command::new"));
}

#[test]
fn publish_offline_scan_skips_cfg_test_statement_with_intermediate_block() {
    let source = concat!(
        "pub fn f() {\n",
        "    #[cfg(test)]\n",
        "    let _ = { 1 } + { let _ = ",
        "Command::new",
        "(\"curl\"); 2 };\n",
        "}\n",
        "pub fn clean() -> usize { 1 }\n",
    );
    assert_eq!(find_forbidden_publish_token(source), None);
}

#[test]
fn publish_offline_scan_handles_cfg_test_whitespace_and_all_variants() {
    let source = concat!(
        "pub fn before() {}\n",
        "#[cfg( test )]\n",
        "fn test_helper() { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
        "#[cfg(all(test))]\n",
        "fn test_helper_all() { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
        "pub fn after() -> usize { 1 }\n",
    );
    assert_eq!(find_forbidden_publish_token(source), None);

    let not_test = concat!(
        "#[cfg(not(test))]\n",
        "pub fn prod() { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
    );
    assert_eq!(find_forbidden_publish_token(not_test), Some("Command::new"));
}

#[test]
fn publish_layout_arity_errors_and_help_document_the_contract() {
    for args in [
        vec!["publish-layout"],
        vec!["publish-layout", "one"],
        vec!["publish-layout", "one", "two", "three"],
    ] {
        let output = priora(&args);
        failure(&output, "Usage: priora");
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("publish-layout <BUNDLE_DIR> <OUT_DIR>"));
    }
    let help = success(priora(&["publish-layout", "--help"]));
    for required in [
        "v1/latest/manifest.json",
        "schema_version",
        "min_priora_version",
        "immutable",
    ] {
        assert!(help.contains(required), "help is missing {required:?}");
    }
}
