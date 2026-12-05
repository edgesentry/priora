use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use priora::sha256::hex_digest;
use serde_json::Value;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-publish-upload-plan-{}-{tag}",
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
    String::from_utf8(output.stdout).expect("UTF-8 stdout")
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(needle), "missing {needle:?}:\n{stderr}");
}

fn plan(tree: &Path) -> Output {
    priora(&["publish-upload-plan", tree.to_str().expect("UTF-8 tree")])
}

fn publish(temp: &TempDir) -> PathBuf {
    let tree = temp.0.join("tree");
    success(priora(&[
        "publish-layout",
        root()
            .join("fixtures/bundles/so101-search")
            .to_str()
            .expect("UTF-8 fixture"),
        tree.to_str().expect("UTF-8 tree"),
    ]));
    tree
}

fn copy_dir(source: &Path, destination: &Path) {
    fs::create_dir(destination).expect("copy directory");
    for entry in fs::read_dir(source).expect("source directory") {
        let entry = entry.expect("source entry");
        let target = destination.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

fn dual_tree(temp: &TempDir) -> PathBuf {
    let tree = publish(temp);
    copy_dir(&tree.join("v1"), &tree.join("v2"));
    tree
}

fn document(output: &str) -> Value {
    serde_json::from_str(output).expect("upload plan JSON")
}

fn objects(document: &Value) -> &[Value] {
    document["objects"].as_array().expect("plan objects")
}

#[test]
fn golden_plan_has_exact_bytes_checksums_types_and_latest_last() {
    let temp = TempDir::new("golden");
    let tree = publish(&temp);
    let output = success(plan(&tree));
    assert_eq!(
        output,
        include_str!("golden/publish_upload_plan/so101-search.json")
    );
    let document = document(&output);
    assert_eq!(document["format"], "priora-upload-plan");
    assert_eq!(document["key_prefix"], "");
    assert_eq!(document["frozen_majors"], serde_json::json!([]));
    let objects = objects(&document);
    assert_eq!(objects.len(), 6);
    for object in objects {
        let source = object["source"].as_str().expect("source");
        assert!(
            source.starts_with("v1/snapshots/so101-search/") || source == "v1/latest/manifest.json"
        );
        let bytes = fs::read(tree.join(source)).expect("planned source");
        assert_eq!(object["sha256"], hex_digest(&bytes));
        assert_eq!(object["bytes"], bytes.len());
        assert_eq!(object["key"], source);
        let expected_type = if source.ends_with(".json") {
            "application/json"
        } else {
            assert!(source.ends_with(".parquet"));
            "application/vnd.apache.parquet"
        };
        assert_eq!(object["content_type"], expected_type);
    }
    let sources = objects
        .iter()
        .map(|object| object["source"].as_str().expect("source"))
        .collect::<Vec<_>>();
    for name in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "manifest.json",
        "search-index.parquet",
    ] {
        assert!(sources.contains(&format!("v1/snapshots/so101-search/{name}").as_str()));
    }
    assert_eq!(sources.last(), Some(&"v1/latest/manifest.json"));
    assert!(sources[..sources.len() - 1]
        .iter()
        .all(|source| source.starts_with("v1/snapshots/")));
}

#[test]
fn repeated_plans_are_byte_identical() {
    let temp = TempDir::new("idempotence");
    let tree = publish(&temp);
    assert_eq!(success(plan(&tree)), success(plan(&tree)));
}

#[test]
fn dual_write_puts_all_snapshots_before_both_latest_pointers() {
    let temp = TempDir::new("dual");
    let tree = dual_tree(&temp);
    let document = document(&success(plan(&tree)));
    let objects = objects(&document);
    assert_eq!(objects.len(), 12);
    let keys = objects
        .iter()
        .map(|object| object["key"].as_str().expect("key"))
        .collect::<Vec<_>>();
    for major in ["v1", "v2"] {
        assert_eq!(
            keys.iter()
                .filter(|key| key.starts_with(&format!("{major}/snapshots/so101-search/")))
                .count(),
            5
        );
        assert!(keys.contains(&format!("{major}/latest/manifest.json").as_str()));
    }
    assert!(keys[..keys.len() - 2]
        .iter()
        .all(|key| key.contains("/snapshots/")));
    assert_eq!(
        &keys[keys.len() - 2..],
        ["v1/latest/manifest.json", "v2/latest/manifest.json"]
    );
}

#[test]
fn freezing_old_major_writes_only_the_new_major() {
    let temp = TempDir::new("freeze");
    let tree = dual_tree(&temp);
    let output = success(priora(&[
        "publish-upload-plan",
        "--freeze-major",
        "1",
        tree.to_str().expect("UTF-8 tree"),
    ]));
    let document = document(&output);
    assert_eq!(document["frozen_majors"], serde_json::json!(["1"]));
    let objects = objects(&document);
    assert_eq!(objects.len(), 6);
    assert!(objects
        .iter()
        .all(|object| { !object["key"].as_str().expect("key").starts_with("v1/") }));
    assert_eq!(
        objects
            .iter()
            .filter(|object| object["key"]
                .as_str()
                .expect("key")
                .starts_with("v2/snapshots/so101-search/"))
            .count(),
        5
    );
    assert_eq!(
        objects.last().expect("latest")["key"],
        "v2/latest/manifest.json"
    );
}

#[test]
fn key_prefix_and_freeze_flags_combine_and_reject_invalid_prefixes() {
    let temp = TempDir::new("prefix");
    let tree = dual_tree(&temp);
    let output = success(priora(&[
        "publish-upload-plan",
        "--key-prefix",
        "path/prefix",
        tree.to_str().expect("UTF-8 tree"),
        "--freeze-major",
        "2",
        "--freeze-major",
        "2",
    ]));
    let document = document(&output);
    assert_eq!(document["key_prefix"], "path/prefix");
    assert_eq!(document["frozen_majors"], serde_json::json!(["2"]));
    let objects = objects(&document);
    for object in objects {
        let source = object["source"].as_str().expect("source");
        assert!(source.starts_with("v1/"));
        assert_eq!(object["key"], format!("path/prefix/{source}"));
    }
    assert_eq!(
        objects.last().expect("latest")["key"],
        "path/prefix/v1/latest/manifest.json"
    );
    for prefix in ["/abs", "..", "path//prefix", "", "path/./prefix"] {
        failure(
            &priora(&[
                "publish-upload-plan",
                tree.to_str().expect("UTF-8 tree"),
                "--key-prefix",
                prefix,
            ]),
            "invalid key prefix",
        );
    }
}

#[test]
fn invalid_trees_flags_and_arity_exit_two() {
    let temp = TempDir::new("invalid");
    let tree = publish(&temp);
    let path = tree.to_str().expect("UTF-8 tree");
    for args in [
        vec!["publish-upload-plan"],
        vec!["publish-upload-plan", path, "extra"],
        vec!["publish-upload-plan", path, "--unknown"],
        vec!["publish-upload-plan", path, "--key-prefix"],
        vec![
            "publish-upload-plan",
            path,
            "--key-prefix",
            "--freeze-major",
        ],
        vec!["publish-upload-plan", path, "--freeze-major", "v1"],
        vec!["publish-upload-plan", path, "--freeze-major"],
    ] {
        failure(&priora(&args), "error:");
    }
    failure(&plan(&temp.0.join("missing")), "error:");
    let empty = temp.0.join("empty");
    fs::create_dir(&empty).expect("empty tree");
    failure(&plan(&empty), "no data-format majors");
    failure(
        &priora(&["publish-upload-plan", path, "--freeze-major", "1"]),
        "every discovered major is frozen",
    );
    fs::remove_file(tree.join("v1/latest/manifest.json")).expect("remove latest pointer");
    failure(&plan(&tree), "manifest");
}

#[test]
fn hidden_staging_is_skipped_but_other_dot_entries_fail() {
    let temp = TempDir::new("hidden");
    let tree = publish(&temp);
    for relative in [
        ".tmp-root",
        "v1/.tmp-major",
        "v1/snapshots/.tmp-snapshot",
        "v1/snapshots/so101-search/.tmp-file-set",
        "v1/latest/.tmp-pointer",
    ] {
        let directory = tree.join(relative);
        fs::create_dir_all(&directory).expect("staging directory");
        fs::write(directory.join("ignored.bin"), b"partial").expect("staging file");
    }
    let output = success(plan(&tree));
    assert!(!output.contains(".tmp-"));
    fs::write(tree.join("v1/.unexpected"), b"unexpected").expect("dot entry");
    failure(&plan(&tree), "dot-prefixed");
}

#[test]
fn checksum_mismatch_and_unexpected_files_are_rejected() {
    let temp = TempDir::new("checksums");
    let tree = publish(&temp);
    let table = tree.join("v1/snapshots/so101-search/nodes.parquet");
    let original = fs::read(&table).expect("table bytes");
    fs::write(&table, b"changed").expect("change table");
    failure(&plan(&tree), "sha256 mismatch");
    fs::write(&table, original).expect("restore table");
    fs::write(tree.join("v1/snapshots/so101-search/notes.txt"), b"notes")
        .expect("unexpected extension");
    failure(&plan(&tree), "exactly");
}

#[test]
fn help_documents_the_offline_plan_contract() {
    for flag in ["--help", "-h"] {
        let help = success(priora(&["publish-upload-plan", flag]));
        for required in [
            "priora-upload-plan",
            "latest",
            "last",
            "--freeze-major",
            "--key-prefix",
            "no network",
            "no credentials",
            "v1/",
            "v2/",
            "dual-writes",
        ] {
            assert!(help.contains(required), "help is missing {required:?}");
        }
    }
}

#[test]
fn publish_implementation_has_no_network_or_subprocess_escape() {
    let source = fs::read_to_string(root().join("src/publish_upload_plan.rs"))
        .expect("publish upload plan source");
    for forbidden in ["std::net", "TcpStream", "Command::new", "http", "curl"] {
        assert!(
            !source.contains(forbidden),
            "publish_upload_plan.rs contains forbidden token {forbidden:?}"
        );
    }
}

const INDEX_FILE: &str = "search-index.parquet";

fn snapshot_dir(tree: &Path) -> PathBuf {
    tree.join("v1/snapshots/so101-search")
}

fn edit_json(path: &Path, edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut document: Value =
        serde_json::from_slice(&fs::read(path).expect("read JSON")).expect("parse JSON");
    edit(&mut document);
    let bytes = serde_json::to_vec_pretty(&document).expect("serialize JSON");
    fs::write(path, &bytes).expect("write JSON");
    bytes
}

#[test]
fn a_listed_but_missing_search_index_is_refused() {
    let temp = TempDir::new("index-missing");
    let tree = publish(&temp);
    fs::remove_file(snapshot_dir(&tree).join(INDEX_FILE)).expect("remove index");
    failure(&plan(&tree), "list search-index.parquet in its manifest");
}

#[test]
fn an_unlisted_search_index_is_refused_even_when_the_pointer_still_matches() {
    let temp = TempDir::new("index-unlisted");
    let tree = publish(&temp);
    let manifest = snapshot_dir(&tree).join("manifest.json");
    let bytes = edit_json(&manifest, |document| {
        document["files"]
            .as_object_mut()
            .expect("files")
            .remove(INDEX_FILE);
    });
    edit_json(&tree.join("v1/latest/manifest.json"), |document| {
        let files = document["files"].as_object_mut().expect("files");
        files.remove(INDEX_FILE);
        files["manifest.json"]["sha256"] = Value::String(hex_digest(&bytes));
    });
    failure(&plan(&tree), "list search-index.parquet in its manifest");
}

#[test]
fn a_search_index_with_a_wrong_checksum_is_refused_and_a_listed_one_is_planned() {
    let temp = TempDir::new("index-checksum");
    let tree = publish(&temp);
    let planned = document(&success(plan(&tree)));
    let entry = objects(&planned)
        .iter()
        .find(|object| {
            object["source"]
                .as_str()
                .is_some_and(|s| s.ends_with(INDEX_FILE))
        })
        .expect("index is planned");
    let bytes = fs::read(snapshot_dir(&tree).join(INDEX_FILE)).expect("index");
    assert_eq!(entry["sha256"].as_str(), Some(hex_digest(&bytes).as_str()));
    let mut tampered = bytes;
    tampered.push(0);
    fs::write(snapshot_dir(&tree).join(INDEX_FILE), tampered).expect("tamper index");
    failure(&plan(&tree), "sha256 mismatch");
}
