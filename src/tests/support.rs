use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::rc::Rc;

use crate::cli::run;
use crate::json::{json_string, Json, Parser};
use crate::schema::check_texts;
use crate::search::{
    github_repositories_search_url, hf_datasets_search_url, load_committed_search, FetchedDataset,
};

pub(super) const REPO_URL: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace";
pub(super) const INFO_URL: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json";
pub(super) const RETRIEVED: &str = "2026-12-01T10:38:30Z";

// The pinned public values issue #19 commits: the SO-ARM100 repository
// Robot whose LICENSE states Apache-2.0, and the arash2060 pretrain
// dataset whose info.json declares robot_type so101_follower and so
// asserts the single `uses` edge. Both were retrieved together, so one
// retrieval time covers both new nodes.
pub(super) const ROBOT_URL: &str =
    "https://github.com/TheRobotStudio/SO-ARM100/tree/141aea7bcac2744d92998e30268c413202a56f96";
pub(super) const ROBOT_LABEL: &str = "SO-101 follower arm (SO-ARM100 open hardware repository)";
pub(super) const DATASET2_URL: &str =
    "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1";
pub(super) const DATASET2_INFO_URL: &str = "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1/blob/d9fd943b692b8c10ad07017377f65162a9d3d661/meta/info.json";
pub(super) const SVLA_DATASET: &str = "lerobot/svla_so101_pickplace";
pub(super) const ARASH_DATASET: &str = "arash2060/so101-generalist-pretrain-v1";
pub(super) const PINNED_RETRIEVED: &str = "2026-12-02T02:28:25Z";

// The pinned public values issue #20 commits: the Menagerie
// robotstudio_so101 SimulationAsset — a robot description (MJCF) whose
// README and directory LICENSE state Apache License 2.0 — describing the
// SO-ARM100 Robot already committed. Its Overview-linked and derivation
// source commits are separate properties, both asserted by that README.
pub(super) const ASSET_ID: &str = "robotstudio_so101";
pub(super) const ASSET_LABEL: &str = "The Robot Studio SO101 Description (MJCF)";
pub(super) const ASSET_RETRIEVED: &str = "2026-12-02T10:02:43Z";
pub(super) const MENAGERIE_TREE_URL: &str = "https://github.com/google-deepmind/mujoco_menagerie/tree/79a68d43c43bf2a2b281495be4c0fe7759506db2/robotstudio_so101";
pub(super) const MENAGERIE_README_URL: &str = "https://github.com/google-deepmind/mujoco_menagerie/blob/79a68d43c43bf2a2b281495be4c0fe7759506db2/robotstudio_so101/README.md";

pub(super) fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

pub(super) fn fixture_path() -> String {
    format!("{}/fixtures/snapshot.json", env!("CARGO_MANIFEST_DIR"))
}

pub(super) fn schema_path() -> String {
    format!("{}/schema.json", env!("CARGO_MANIFEST_DIR"))
}

// Unique per-test tags plus the process id keep parallel tests inside one
// `cargo test` run, and concurrent `cargo test` runs, from colliding in the
// shared temp directory.
pub(super) fn temp_path(tag: &str) -> String {
    format!(
        "{}/priora-emit-{}-{tag}.json",
        std::env::temp_dir().display(),
        std::process::id()
    )
}

// Emit the committed fixture once and return the path of the emitted file.
pub(super) fn emitted_fixture(tag: &str) -> String {
    let fixture = fixture_path();
    let out = temp_path(tag);
    run(&args(&["emit", fixture.as_str(), out.as_str()]))
        .expect("emit of the committed fixture should succeed");
    out
}

pub(super) fn listing() -> String {
    let path = fixture_path();
    run(&args(&["list", path.as_str()])).expect("committed fixture should list")
}

// Build a mutated snapshot from the committed fixture so the check tests
// also notice fixture drift. No mutations are written to disk.
pub(super) fn mutated_fixture(replacements: &[(&str, &str)]) -> String {
    let mut text =
        fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
    for (from, to) in replacements {
        assert!(
            text.contains(from),
            "committed fixture must contain '{from}'"
        );
        text = text.replace(from, to);
    }
    text
}

pub(super) fn check_snapshot_texts(snapshot: &str) -> Result<String, String> {
    let schema = fs::read_to_string(schema_path()).expect("committed schema should be readable");
    check_texts(snapshot, &schema)
}

// The committed fixture, parsed once for a test that pins its facts.
pub(super) fn committed_doc() -> Json {
    let raw = fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
    Parser::new(&raw)
        .parse()
        .expect("committed fixture should be valid JSON")
}

// How many committed nodes record a license; the listing must print
// exactly that many `license:` lines, neither more nor fewer.
pub(super) fn committed_license_count() -> usize {
    committed_doc()
        .get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes array")
        .iter()
        .filter(|node| node.get("license").is_some())
        .count()
}

// The committed pins: the manifest plus the pinned card, info.json,
// README, and LICENSE files the snapshot's recorded values came from.
pub(super) fn pins_dir() -> String {
    format!("{}/fixtures/pins", env!("CARGO_MANIFEST_DIR"))
}

// Every file under a directory, relative path to bytes, for before and
// after equality checks that a rebuild never writes its own inputs.
pub(super) fn dir_bytes(dir: &str) -> Vec<(String, Vec<u8>)> {
    fn walk(dir: &std::path::Path, prefix: &str, files: &mut Vec<(String, Vec<u8>)>) {
        for entry in fs::read_dir(dir).expect("the directory should be readable") {
            let entry = entry.expect("a directory entry should be readable");
            let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
            let path = entry.path();
            if path.is_dir() {
                walk(&path, &name, files);
            } else {
                files.push((
                    name.clone(),
                    fs::read(&path).expect("a file should be readable"),
                ));
            }
        }
    }
    let mut files = Vec::new();
    walk(std::path::Path::new(dir), "", &mut files);
    files.sort();
    files
}

// The committed pins copied into a fresh temp directory, so a test can
// mutate one pinned file and prove the rebuild reads its inputs. The
// committed pin under fixtures/pins/ is never written, so it stays
// byte-for-byte identical throughout — which is also why the tests can
// run in parallel threads.
pub(super) fn copied_pins(tag: &str) -> String {
    let to = format!(
        "{}/priora-pins-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
        fs::create_dir_all(to).expect("the temp pins directory should be creatable");
        for entry in fs::read_dir(from).expect("the pins directory should be readable") {
            let entry = entry.expect("a pins entry should be readable");
            let target = to.join(entry.file_name());
            let is_dir = entry
                .file_type()
                .expect("a pins entry type should be readable")
                .is_dir();
            if is_dir {
                copy_dir(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), &target).expect("a pinned file should be copyable");
            }
        }
    }
    copy_dir(std::path::Path::new(&pins_dir()), std::path::Path::new(&to));
    to
}

// Rebuild the committed pins to a fresh temp file and return its path.
pub(super) fn rebuilt_snapshot(tag: &str) -> String {
    let pins = pins_dir();
    let out = temp_path(tag);
    run(&args(&["rebuild", pins.as_str(), out.as_str()]))
        .expect("rebuild of the committed pins should succeed");
    out
}

// A JSON file on disk, parsed once, so tests pin facts by id instead of
// string-matching the file's shape.
pub(super) fn parsed_file(path: &str) -> Json {
    let raw = fs::read_to_string(path).expect("the file should be readable");
    Parser::new(&raw)
        .parse()
        .expect("the file should be valid JSON")
}

// The node carrying this id in a parsed snapshot document.
pub(super) fn node_with_id<'a>(doc: &'a Json, id: &str) -> &'a Json {
    doc.get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes array")
        .iter()
        .find(|node| node.get("id").and_then(Json::as_str) == Some(id))
        .unwrap_or_else(|| panic!("node '{id}' must be in the snapshot"))
}

// The Overview-linked and derivation source commits the pinned Menagerie
// README cites; the rebuild must read both out of its text, never assume them.
pub(super) const OVERVIEW_SHA: &str = "608122e9ac330a753735f2e18aee73338e9ac407";
pub(super) const DERIVATION_SHA: &str = "aec17bbc256d1a7342d53aaa4950595d4c30b40d";

pub(super) fn describes_snapshot(edge: &str) -> String {
    let raw = fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
    let mut doc: serde_json::Value =
        serde_json::from_str(&raw).expect("committed fixture should be valid JSON");
    let nodes = doc
        .get_mut("nodes")
        .and_then(serde_json::Value::as_array_mut)
        .expect("committed fixture should have a nodes array");
    nodes.push(serde_json::json!({
        "id": "s1",
        "label": "so101 pick-place scene (synthetic)",
        "kind": "SimulationAsset",
        "source_url": "https://example.com/assets/so101-scene",
        "retrieved_at": RETRIEVED,
        "format": "urdf",
    }));
    let edge: serde_json::Value =
        serde_json::from_str(edge).expect("the supplied edge should be valid JSON");
    let edges = doc
        .get_mut("edges")
        .and_then(serde_json::Value::as_array_mut)
        .expect("committed fixture should have an edges array");
    edges.push(edge);
    serde_json::to_string_pretty(&doc).expect("the grown snapshot should serialize")
}

// The committed fixture's conflict, exactly as `list` prints it; the walk
// answers must keep this block byte-identical, including its resolved status.
pub(super) fn committed_conflicts_block() -> String {
    let mut lines = vec![
        "Conflicts:".to_owned(),
        "  [dataset-robot-type] robot type of lerobot/svla_so101_pickplace".to_owned(),
        "    status: resolved".to_owned(),
        "    resolution_rule: declared_structured_field_over_inferred_from_name".to_owned(),
        "    resolved_value: so100_follower (meta/info.json declares robot_type so100_follower)"
            .to_owned(),
        format!("    resolved_source_url: {INFO_URL}"),
        "    claim: SO-101 (repository name implies SO-101)".to_owned(),
    ];
    lines.push(format!("      source_url: {REPO_URL}"));
    lines.push("      evidence_kind: inferred_from_name".to_owned());
    lines.push(
        "    claim: so100_follower (meta/info.json declares robot_type so100_follower)".to_owned(),
    );
    lines.push(format!("      source_url: {INFO_URL}"));
    lines.push("      evidence_kind: declared_structured_field".to_owned());
    lines.join("\n") + "\n"
}

// The committed snapshot has no unresolved conflicts for `ask` to print.
pub(super) fn unresolved_conflicts_block() -> String {
    "Unresolved conflicts:\n  none\n".to_owned()
}

pub(super) const APACHE_HEADER: &str = "Apache License\nVersion 2.0\n";
pub(super) const MODEL_DATASET_CARD: &str = "\
---
license: apache-2.0
---
";
pub(super) const MODEL_DATASET_INFO: &str =
    "{\"codebase_version\": \"v3.0\", \"robot_type\": \"so101_follower\"}";

// The front matter forms a model card's `datasets` may take.
pub(super) const CARD_DATASETS_STRING: &str = "\
---
license: apache-2.0
datasets: youliangtan/so101-table-cleanup
---
";

// The synthetic shas the widened tests pin their fetched revisions at, none
// of them a sha any committed pin carries.
pub(super) const WIDENED_DATASET_SHA: &str = "1111111111111111111111111111111111111111";
pub(super) const WIDENED_ASSET_SHA: &str = "2222222222222222222222222222222222222222";
pub(super) const WIDENED_DERIVATION_SHA: &str = "4444444444444444444444444444444444444444";
pub(super) const WIDENED_SECOND_DERIVATION_SHA: &str = "5555555555555555555555555555555555555555";

// A search-shaped Robot manifest entry: the same shape the pinned fetch
// writes, so the widened tests run the rebuild and the answer on a manifest
// as `live-search` generates it.
pub(super) const WIDENED_ROBOT_ENTRY: &str = r#"{
  "id": "SO-101",
  "kind": "Robot",
  "label": "SO-101 follower arm (synthetic)",
  "source_url": "https://github.com/TheRobotStudio/SO-ARM100/tree/141aea7bcac2744d92998e30268c413202a56f96",
  "retrieved_at": "2026-12-01T10:38:30Z",
  "license_file": "robot/LICENSE"
}"#;

// A search-fetched repository README that states a URDF asset format, names
// SO-101, and cites two different derivation source commits — a conflict the
// rebuild records and never resolves, with no edge asserted for the asset.
pub(super) const WIDENED_ASSET_README: &str = "\
# someone/so101-urdf\n\
\n\
A URDF model for the SO-101 arm.\n\
\n\
## Overview\n\
\n\
Derived from the [publicly available\n\
URDF](https://github.com/TheRobotStudio/SO-ARM100/blob/3333333333333333333333333333333333333333/Simulation/SO101/so101_new_calib.xml#L1).\n\
\n\
## derivation steps\n\
\n\
1. Copied `so101_new_calib.xml` (commit SHA 4444444444444444444444444444444444444444).\n\
2. Copied `so101_new_calib.xml` again (commit SHA 5555555555555555555555555555555555555555).\n\
";

// A fresh temp directory for a widened test, with the pins directory's
// robot license pin already written and the robot's manifest entry returned:
// (the directory the guard removes, the pins directory, the first entries).
pub(super) fn widened_pins(tag: &str) -> (String, String, Vec<Json>) {
    let dir = format!(
        "{}/priora-widened-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&dir);
    let pins_dir = format!("{dir}/pins");
    fs::create_dir_all(format!("{pins_dir}/robot"))
        .expect("the temp pins directory should be creatable");
    fs::write(format!("{pins_dir}/robot/LICENSE"), APACHE_HEADER)
        .expect("the robot's license pin should be writable");
    let robot = Parser::new(WIDENED_ROBOT_ENTRY)
        .parse()
        .expect("the robot entry should parse");
    (dir, pins_dir, vec![robot])
}

// One fetched dataset as a synthetic card + info.json pair.
pub(super) fn fetched_dataset(repo: &str, robot_type: &str) -> FetchedDataset {
    FetchedDataset {
        repo: repo.to_owned(),
        sha: WIDENED_DATASET_SHA.to_owned(),
        card: Some("---\nlicense: apache-2.0\n---\n".to_owned()),
        info: Some(format!(
            "{{\"codebase_version\": \"v3.0\", \"robot_type\": \"{robot_type}\"}}"
        )),
    }
}

// Write one FetchOutcome::Node's pins under the temp pins directory.
pub(super) fn write_pins(pins_dir: &str, pins: &[(String, String)]) {
    for (relative, contents) in pins {
        let path = format!("{pins_dir}/{relative}");
        if let Some(dir) = std::path::Path::new(&path).parent() {
            fs::create_dir_all(dir).expect("the fetched pin's directory should be creatable");
        }
        fs::write(&path, contents).expect("the fetched pin should be writable");
    }
}

// The recorded shas the offline fetch-path test pins the six sources'
// revisions at, so the URLs one full-cap run issues are exactly the ones
// the real run does. The five files the committed pins carry are served
// as those committed bytes; the table-cleanup card and info.json and the
// smolvla3 card the committed pins do not carry are the synthetic
// constants the model-edge tests already use.
pub(super) const OFFLINE_ROBOT_SHA: &str = "141aea7bcac2744d92998e30268c413202a56f96";
pub(super) const OFFLINE_MENAGERIE_SHA: &str = "79a68d43c43bf2a2b281495be4c0fe7759506db2";
pub(super) const OFFLINE_SVLA_SHA: &str = "f641879e22172be7e8161d5e6c1503c2d2feb657";
pub(super) const OFFLINE_ARASH_SHA: &str = "d9fd943b692b8c10ad07017377f65162a9d3d661";
pub(super) const OFFLINE_TABLE_SHA: &str = "f9b5e3f004d4dceee8bc8efbaf55cd013e46b707";
pub(super) const OFFLINE_MODEL_SHA: &str = "cf30e8f10940fcc0dd63c40b0fa15db21f878b91";

// One committed pin file, read as the canned body the offline transport
// serves for the URL that pin's own source states.
pub(super) fn committed_pin(relative: &str) -> String {
    fs::read_to_string(format!(
        "{}/fixtures/pins/{relative}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap_or_else(|error| panic!("committed pin '{relative}' should be readable: {error}"))
}

// The dataset search listing the committed search's request gets: the
// first two entries are duplicates of sources `live` already fetches —
// kept out rather than fetched again — followed by ten fresh public
// ungated datasets, so the run takes its full cap of ten after skipping
// the duplicates.
pub(super) fn offline_hf_listing() -> String {
    let mut entries = vec![
        r#"{"id": "lerobot/svla_so101_pickplace", "private": false, "gated": false}"#.to_owned(),
        r#"{"id": "arash2060/so101-generalist-pretrain-v1", "private": false, "gated": false}"#
            .to_owned(),
    ];
    for index in 1..=10 {
        entries.push(format!(
            r#"{{"id": "someone/so101-d{index:02}", "private": false, "gated": false}}"#
        ));
    }
    format!("[\n  {}\n]", entries.join(",\n  "))
}

// The repository search listing the committed search's request gets: two
// pinned duplicates first, then three fresh repositories, so the run
// takes its full cap of three after skipping them. The listing carries
// more items than the request's own per_page: the fetch loop's cap is
// what the run must hold to, and this is the body that takes it fully.
pub(super) fn offline_github_listing() -> String {
    r#"{"items": [
  {"full_name": "TheRobotStudio/SO-ARM100"},
  {"full_name": "google-deepmind/mujoco_menagerie"},
  {"full_name": "someone/so101-urdf-a"},
  {"full_name": "someone/so101-urdf-b"},
  {"full_name": "someone/so101-urdf-c"}
]}"#
    .to_owned()
}

fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = u32::from(*chunk.get(1).unwrap_or(&0));
        let third = u32::from(*chunk.get(2).unwrap_or(&0));
        let bits = (first << 16) | (second << 8) | third;
        out.push(char::from(ALPHABET[(bits >> 18) as usize & 0x3f]));
        out.push(char::from(ALPHABET[(bits >> 12) as usize & 0x3f]));
        out.push(if chunk.len() > 1 {
            char::from(ALPHABET[(bits >> 6) as usize & 0x3f])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(ALPHABET[bits as usize & 0x3f])
        } else {
            '='
        });
    }
    out
}

pub(super) fn github_readme_api_url(id: &str, sha: &str) -> String {
    format!("https://api.github.com/repos/{id}/readme?ref={sha}")
}

pub(super) fn github_readme_json_bytes(path: &str, bytes: &[u8]) -> String {
    let encoded = encode_base64(bytes);
    let mut content = String::new();
    for chunk in encoded.as_bytes().chunks(60) {
        if !content.is_empty() {
            content.push_str("\\n");
        }
        content.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    format!(
        "{{\"name\":{},\"path\":{},\"encoding\":\"base64\",\"content\":\"{content}\"}}\n",
        json_string(name),
        json_string(path)
    )
}

pub(super) fn github_readme_json(path: &str, text: &str) -> String {
    github_readme_json_bytes(path, text.as_bytes())
}

// Every URL one full-cap run fetches, with the body the real run would
// read: the six pinned sources at their recorded shas, then the search
// half's two listings and its ten datasets' and three repositories'
// files. A URL the run fetches that this map does not carry fails the
// fake transport, so the run can never fall through to curl.
pub(super) fn offline_fetch_bodies() -> BTreeMap<String, String> {
    let mut bodies: BTreeMap<String, String> = BTreeMap::new();
    let mut serve = |url: &str, body: String| {
        bodies.insert(url.to_owned(), body);
    };

    // The six pinned sources: two GitHub revision requests, four
    // Hugging Face ones, the robot's LICENSE, the Menagerie asset's two
    // files, the three datasets' cards and info.jsons, and the model
    // card — the same kinds of files the committed pins hold.
    serve(
        "https://api.github.com/repos/TheRobotStudio/SO-ARM100/commits/HEAD",
        format!("{{\"sha\": \"{OFFLINE_ROBOT_SHA}\"}}"),
    );
    serve(
        "https://api.github.com/repos/google-deepmind/mujoco_menagerie/commits?path=robotstudio_so101&per_page=1",
        format!("[{{\"sha\": \"{OFFLINE_MENAGERIE_SHA}\"}}]"),
    );
    serve(
        "https://huggingface.co/api/datasets/lerobot/svla_so101_pickplace",
        format!("{{\"sha\": \"{OFFLINE_SVLA_SHA}\"}}"),
    );
    serve(
        "https://huggingface.co/api/datasets/arash2060/so101-generalist-pretrain-v1",
        format!("{{\"sha\": \"{OFFLINE_ARASH_SHA}\"}}"),
    );
    serve(
        "https://huggingface.co/api/datasets/youliangtan/so101-table-cleanup",
        format!("{{\"sha\": \"{OFFLINE_TABLE_SHA}\"}}"),
    );
    serve(
        "https://huggingface.co/api/models/DozenDucc/smolvla3",
        format!("{{\"sha\": \"{OFFLINE_MODEL_SHA}\"}}"),
    );
    serve(
        &format!(
            "https://raw.githubusercontent.com/TheRobotStudio/SO-ARM100/{OFFLINE_ROBOT_SHA}/LICENSE"
        ),
        committed_pin("so-arm100/LICENSE"),
    );
    serve(
        &format!(
            "https://raw.githubusercontent.com/google-deepmind/mujoco_menagerie/{OFFLINE_MENAGERIE_SHA}/robotstudio_so101/README.md"
        ),
        committed_pin("robotstudio_so101/README.md"),
    );
    serve(
        &format!(
            "https://raw.githubusercontent.com/google-deepmind/mujoco_menagerie/{OFFLINE_MENAGERIE_SHA}/robotstudio_so101/LICENSE"
        ),
        committed_pin("robotstudio_so101/LICENSE"),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/resolve/{OFFLINE_SVLA_SHA}/README.md"
        ),
        committed_pin("svla_so101_pickplace/README.md"),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/resolve/{OFFLINE_SVLA_SHA}/meta/info.json"
        ),
        committed_pin("svla_so101_pickplace/info.json"),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1/resolve/{OFFLINE_ARASH_SHA}/README.md"
        ),
        committed_pin("so101-generalist-pretrain-v1/README.md"),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1/resolve/{OFFLINE_ARASH_SHA}/meta/info.json"
        ),
        committed_pin("so101-generalist-pretrain-v1/info.json"),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/resolve/{OFFLINE_TABLE_SHA}/README.md"
        ),
        MODEL_DATASET_CARD.to_owned(),
    );
    serve(
        &format!(
            "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/resolve/{OFFLINE_TABLE_SHA}/meta/info.json"
        ),
        MODEL_DATASET_INFO.to_owned(),
    );
    serve(
        &format!("https://huggingface.co/DozenDucc/smolvla3/resolve/{OFFLINE_MODEL_SHA}/README.md"),
        CARD_DATASETS_STRING.to_owned(),
    );

    // The search half: the two listing requests, then each fresh
    // dataset's revision, card, and info.json — a plain card and an
    // info.json that declares no robot_type, so no rule asserts anything
    // for them — and each fresh repository's revision, README, and
    // LICENSE.
    let definition = load_committed_search().expect("the committed search should load");
    serve(&hf_datasets_search_url(&definition), offline_hf_listing());
    serve(
        &github_repositories_search_url(&definition),
        offline_github_listing(),
    );
    for index in 1..=10 {
        let repo = format!("someone/so101-d{index:02}");
        serve(
            &format!("https://huggingface.co/api/datasets/{repo}"),
            format!("{{\"sha\": \"{WIDENED_DATASET_SHA}\"}}"),
        );
        serve(
            &format!(
                "https://huggingface.co/datasets/{repo}/resolve/{WIDENED_DATASET_SHA}/README.md"
            ),
            MODEL_DATASET_CARD.to_owned(),
        );
        serve(
            &format!(
                "https://huggingface.co/datasets/{repo}/resolve/{WIDENED_DATASET_SHA}/meta/info.json"
            ),
            "{\"codebase_version\": \"v3.0\"}".to_owned(),
        );
    }
    for repo in [
        "someone/so101-urdf-a",
        "someone/so101-urdf-b",
        "someone/so101-urdf-c",
    ] {
        serve(
            &format!("https://api.github.com/repos/{repo}/commits/HEAD"),
            format!("{{\"sha\": \"{WIDENED_ASSET_SHA}\"}}"),
        );
        serve(
            &github_readme_api_url(repo, WIDENED_ASSET_SHA),
            github_readme_json("README.md", WIDENED_ASSET_README),
        );
        serve(
            &format!("https://raw.githubusercontent.com/{repo}/{WIDENED_ASSET_SHA}/LICENSE"),
            APACHE_HEADER.to_owned(),
        );
    }
    bodies
}

// The fake transport: every URL recorded, every body served out of the
// canned map, and any URL the map does not carry an error — never curl.
pub(super) fn offline_transport(
    bodies: BTreeMap<String, String>,
    log: Rc<RefCell<Vec<String>>>,
) -> impl Fn(&str) -> Result<String, String> {
    move |url| {
        log.borrow_mut().push(url.to_owned());
        bodies.get(url).cloned().ok_or_else(|| {
            format!("error: the offline transport serves no canned body for '{url}'")
        })
    }
}
