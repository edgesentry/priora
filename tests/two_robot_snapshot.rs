//! Deterministic offline CI tests for Epic Q / Issue #164:
//! querying a second robot (SO-100 and SO-101) from the same published snapshot.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let serial = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "priora-two-robot-{}-{tag}-{serial}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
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

fn priora(args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_priora"));
    for key in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "PRIORA_SNAPSHOT_BASE_URL",
        "PRIORA_CACHE_DIR",
    ] {
        cmd.env_remove(key);
    }
    cmd.args(args).output().expect("run priora")
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit 0, stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "unexpected stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 stdout")
}

fn production_code(source: &str) -> &str {
    match source.find("#[cfg(test)]") {
        Some(offset) => &source[..offset],
        None => source,
    }
}

#[test]
fn no_so101_literal_in_validation_or_rebuild_outside_robot_profile() {
    let root = Path::new(MANIFEST);
    let profile_path = root.join("src/robot_profile.rs");
    assert!(
        profile_path.is_file(),
        "expected robot profile file at {}",
        profile_path.display()
    );
    let profile_source = fs::read_to_string(&profile_path).expect("read src/robot_profile.rs");
    assert!(
        profile_source.contains("\"SO-100\"") && profile_source.contains("\"SO-101\""),
        "src/robot_profile.rs must define both SO-100 and SO-101 profiles"
    );

    let forbidden = ["so-101", "so101", "so_101", "so 101"];
    let checked_files = [
        "src/rebuild.rs",
        "src/bundle.rs",
        "src/schema.rs",
        "src/publish_check.rs",
    ];
    let mut violations = Vec::new();
    for rel in checked_files {
        let source =
            fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        let prod = production_code(&source);
        for (line_no, line) in prod.lines().enumerate() {
            let lower = line.to_ascii_lowercase();
            for needle in forbidden {
                if lower.contains(needle) {
                    violations.push(format!(
                        "{rel}:{}: contains '{needle}': {line}",
                        line_no + 1
                    ));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "SO-101 literals must live only in src/robot_profile.rs:\n{}",
        violations.join("\n")
    );
}

#[test]
fn committed_intents_carry_no_hardcoded_robot_id_literals_and_bind_caller_robot() {
    let root = Path::new(MANIFEST);
    let intents_dir = root.join("intents");
    let forbidden = ["so-101", "so101", "so-100", "so100"];
    let mut intent_count = 0;
    for entry in fs::read_dir(&intents_dir).expect("read intents/") {
        let path = entry.expect("intent entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        intent_count += 1;
        let text = fs::read_to_string(&path).expect("read intent");
        let lower = text.to_ascii_lowercase();
        for needle in forbidden {
            assert!(
                !lower.contains(needle),
                "committed intent {} must not hardcode robot literal '{needle}'",
                path.display()
            );
        }
    }
    assert!(intent_count >= 10, "expected all committed intents");

    let datasets_intent = root.join("intents/datasets_using_robot.json");
    let datasets_intent_str = datasets_intent.to_str().expect("utf-8 path");
    for robot in ["SO-100", "SO-101"] {
        let explained = success(priora(&[
            "query",
            "--explain",
            "--robot",
            robot,
            datasets_intent_str,
        ]));
        let doc: Value = serde_json::from_str(&explained).expect("explain JSON");
        assert_eq!(doc["params"]["param_0"].as_str(), Some(robot));
    }

    let unparameterized = root.join("intents/query_help_all_datasets.json");
    let out = priora(&[
        "query",
        "--explain",
        "--robot",
        "SO-100",
        unparameterized.to_str().expect("utf-8 path"),
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("$robot_id"),
        "expected clear error when --robot is passed to an intent without $robot_id"
    );
}

fn render_two_robot_transcript(bundle: &Path, robot: &str, overlay: &Path) -> String {
    let root = Path::new(MANIFEST);
    let bundle_str = bundle.to_str().expect("utf-8 bundle");
    let overlay_str = overlay.to_str().expect("utf-8 overlay");
    let mut parts = String::new();
    let ask_out = success(priora(&["ask-search", "--robot", robot, bundle_str]));
    parts.push_str(&format!("== ask-search --robot {robot}\n{ask_out}"));
    for intent_name in [
        "datasets_using_robot.json",
        "sim_assets_describing_robot.json",
    ] {
        let intent_path = root.join("intents").join(intent_name);
        let query_out = success(priora(&[
            "query",
            "--robot",
            robot,
            bundle_str,
            intent_path.to_str().expect("utf-8 intent"),
        ]));
        parts.push_str(&format!(
            "== query --robot {robot} {intent_name}\n{query_out}"
        ));
    }
    let preflight_out = success(priora(&[
        "preflight",
        "--robot",
        robot,
        bundle_str,
        overlay_str,
    ]));
    parts.push_str(&format!("== preflight --robot {robot}\n{preflight_out}"));
    parts
}

#[test]
fn two_robot_bundle_matches_goldens_for_each_robot_and_answers_from_one_published_snapshot() {
    let root = Path::new(MANIFEST);
    let bundle = root.join("fixtures/bundles/so100-so101-two-robot");

    for (robot, slug, overlay_rel) in [
        (
            "SO-100",
            "so100",
            "fixtures/overlays/so100-menagerie-pin.json",
        ),
        (
            "SO-101",
            "so101",
            "fixtures/overlays/so101-two-robot-menagerie-pin.json",
        ),
    ] {
        let actual = render_two_robot_transcript(&bundle, robot, &root.join(overlay_rel));
        let golden_path = root.join(format!("tests/golden/two_robot/{slug}.txt"));
        let expected = fs::read_to_string(&golden_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", golden_path.display()));
        assert_eq!(
            actual,
            expected,
            "two-robot golden mismatch for {robot} ({})",
            golden_path.display()
        );
    }

    // Publish the two-robot bundle into an immutable v1 tree and seed the offline cache
    // layout (`v1/latest.json` alongside `v1/snapshots/<id>/...`) to query BOTH robots
    // offline from that exact same published snapshot.
    let published = TempDir::new("published-v1");
    success(priora(&[
        "publish-layout",
        bundle.to_str().expect("utf-8 bundle"),
        published.path().to_str().expect("utf-8 tree"),
    ]));
    fs::copy(
        published.path().join("v1/latest/manifest.json"),
        published.path().join("v1/latest.json"),
    )
    .expect("seed cached latest.json");

    let cache = published.path().to_str().expect("utf-8 cache");
    let datasets_intent = root.join("intents/datasets_using_robot.json");
    let sim_intent = root.join("intents/sim_assets_describing_robot.json");

    let so100_ds: Value = serde_json::from_str(&success(priora(&[
        "query",
        "--offline",
        "--cache-dir",
        cache,
        "--robot",
        "SO-100",
        datasets_intent.to_str().expect("utf-8"),
    ])))
    .expect("SO-100 datasets JSON");
    let so100_ids: Vec<&str> = so100_ds
        .as_array()
        .expect("array")
        .iter()
        .map(|r| r["id"].as_str().expect("id"))
        .collect();
    assert_eq!(
        so100_ids,
        vec!["lerobot/svla_so101_pickplace", "recorded/so100-pick-cube"]
    );
    for row in so100_ds.as_array().expect("array") {
        assert!(
            row["source"]
                .as_str()
                .is_some_and(|s| s.starts_with("https://")),
            "every row must carry its asserting_source: {row}"
        );
    }

    let so101_ds: Value = serde_json::from_str(&success(priora(&[
        "query",
        "--offline",
        "--cache-dir",
        cache,
        "--robot",
        "SO-101",
        datasets_intent.to_str().expect("utf-8"),
    ])))
    .expect("SO-101 datasets JSON");
    let so101_ids: Vec<&str> = so101_ds
        .as_array()
        .expect("array")
        .iter()
        .map(|r| r["id"].as_str().expect("id"))
        .collect();
    assert_eq!(so101_ids, vec!["arash2060/so101-generalist-pretrain-v1"]);

    // Both robots' simulation assets expose their unresolved conflicts on the same snapshot.
    for (robot, expected_asset) in [
        ("SO-100", "robotstudio_so100"),
        ("SO-101", "robotstudio_so101"),
    ] {
        let sim_rows: Value = serde_json::from_str(&success(priora(&[
            "query",
            "--offline",
            "--cache-dir",
            cache,
            "--robot",
            robot,
            sim_intent.to_str().expect("utf-8"),
        ])))
        .expect("sim assets JSON");
        let arr = sim_rows.as_array().expect("array");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["id"].as_str(), Some(expected_asset));
        assert!(arr[0]["source"]
            .as_str()
            .is_some_and(|s| s.starts_with("https://")));
        assert_eq!(
            arr[0]["unresolved_conflict_ids"],
            serde_json::json!(["menagerie-upstream-commit"])
        );
    }
}

#[test]
fn published_layout_schema_version_matches_current_golden_and_loads() {
    let root = Path::new(MANIFEST);
    let compat: Value = serde_json::from_str(
        &fs::read_to_string(root.join("ontology/snapshot-compat.json")).expect("compat"),
    )
    .expect("compat JSON");
    assert_eq!(compat["min_priora_version"].as_str(), Some("0.3.0"));

    let golden_latest: Value = serde_json::from_str(
        &fs::read_to_string(root.join("tests/golden/publish_layout/v1/latest/manifest.json"))
            .expect("golden v1 latest manifest"),
    )
    .expect("golden v1 latest JSON");
    assert_eq!(golden_latest["data_format_major"].as_str(), Some("1"));
    assert_eq!(golden_latest["min_priora_version"].as_str(), Some("0.3.0"));

    // Publish the migrated so101-search fixture, then verify its schema version
    // matches the regenerated golden.
    let cache = TempDir::new("existing-v1-cache");
    success(priora(&[
        "publish-layout",
        root.join("fixtures/bundles/so101-search")
            .to_str()
            .expect("utf-8"),
        cache.path().to_str().expect("utf-8"),
    ]));
    fs::copy(
        cache.path().join("v1/latest/manifest.json"),
        cache.path().join("v1/latest.json"),
    )
    .expect("seed cached latest.json");
    let published_latest: Value = serde_json::from_str(
        &fs::read_to_string(cache.path().join("v1/latest/manifest.json"))
            .expect("published latest"),
    )
    .expect("published latest JSON");
    assert_eq!(
        published_latest["schema_version"], golden_latest["schema_version"],
        "golden latest schema_version must match the schema hash published now"
    );

    let out = success(priora(&[
        "query",
        "--offline",
        "--cache-dir",
        cache.path().to_str().expect("utf-8"),
        root.join("intents/datasets_using_robot.json")
            .to_str()
            .expect("utf-8"),
    ]));
    let rows: Value = serde_json::from_str(&out).expect("v1 query rows");
    assert!(
        !rows.as_array().expect("array").is_empty(),
        "published snapshot must load and return SO-101 datasets"
    );
}

#[test]
fn dataset_robot_type_conflict_is_produced_from_robot_profile_for_svla() {
    let root = Path::new(MANIFEST);
    let tmp = TempDir::new("rebuild-profile-conflict");

    // 1. Existing single-robot pins rebuild stays byte-identical to fixtures/snapshot.json.
    let single_out = tmp.path().join("single.json");
    success(priora(&[
        "rebuild",
        root.join("fixtures/pins").to_str().expect("utf-8"),
        single_out.to_str().expect("utf-8"),
    ]));
    assert_eq!(
        fs::read_to_string(&single_out).expect("read single"),
        fs::read_to_string(root.join("fixtures/snapshot.json")).expect("read golden snapshot"),
        "existing SO-101 snapshot rebuild must stay byte-identical"
    );

    // 2. Two-robot pins rebuild still produces dataset-robot-type for lerobot/svla_so101_pickplace
    //    from the robot profile, keeps it unlinked from SO-101, and links it to SO-100.
    let two_out = tmp.path().join("two-robot.json");
    success(priora(&[
        "rebuild",
        root.join("fixtures/pins-two-robot")
            .to_str()
            .expect("utf-8"),
        two_out.to_str().expect("utf-8"),
    ]));
    let doc: Value =
        serde_json::from_str(&fs::read_to_string(&two_out).expect("read two-robot")).expect("JSON");
    let conflict = doc["conflicts"]
        .as_array()
        .expect("conflicts")
        .iter()
        .find(|c| {
            c["id"].as_str() == Some("dataset-robot-type")
                && c["subject"].as_str() == Some("robot type of lerobot/svla_so101_pickplace")
        })
        .expect("dataset-robot-type conflict for lerobot/svla_so101_pickplace must be recorded");
    assert_eq!(conflict["claims"].as_array().expect("claims").len(), 2);

    let edges = doc["edges"].as_array().expect("edges");
    assert!(
        !edges.iter().any(|e| {
            e["from"].as_str() == Some("lerobot/svla_so101_pickplace")
                && e["to"].as_str() == Some("SO-101")
        }),
        "svla_so101_pickplace must never link to SO-101"
    );
    assert!(
        edges.iter().any(|e| {
            e["from"].as_str() == Some("lerobot/svla_so101_pickplace")
                && e["to"].as_str() == Some("SO-100")
                && e["relation"].as_str() == Some("uses")
        }),
        "svla_so101_pickplace links to SO-100 from declared robot_type so100_follower"
    );
}

#[test]
fn scheduled_search_definition_names_the_scheduled_request_cap_constant() {
    let root = Path::new(MANIFEST);
    let raw = fs::read_to_string(root.join("searches/so101-scheduled.json"))
        .expect("read searches/so101-scheduled.json");
    let doc: Value = serde_json::from_str(&raw).expect("scheduled JSON");
    assert_eq!(
        doc["request_cap"].as_u64(),
        Some(priora::scheduled::SCHEDULED_REQUEST_CAP as u64),
        "searches/so101-scheduled.json must name request_cap == SCHEDULED_REQUEST_CAP"
    );
}
