//! Issue #120: Ontographia 0.1.12 and direction-aware `in` / `both` traverse hops.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");
const TABLE: &str = "youliangtan/so101-table-cleanup";

fn priora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .expect("run priora")
}

struct TempIntent(PathBuf);

impl TempIntent {
    fn write(name: &str, body: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-issue-120-{}-{}-{name}.json",
            std::process::id(),
            name
        ));
        fs::write(&path, body).expect("temp intent");
        Self(path)
    }
}

impl Drop for TempIntent {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn fixture_dir(name: &str) -> String {
    Path::new(MANIFEST)
        .join("fixtures")
        .join(name)
        .display()
        .to_string()
}

#[test]
fn cargo_manifest_and_lock_pin_ontographia() {
    let cargo_toml =
        fs::read_to_string(Path::new(MANIFEST).join("Cargo.toml")).expect("read Cargo.toml");
    assert!(
        cargo_toml.contains(
            r#"ontographia-core = { git = "https://github.com/edgesentry/ontographia", rev = "9243376" }"#
        ),
        "Cargo.toml must pin ontographia-core to rev 9243376"
    );
    assert!(
        cargo_toml.contains(
            r#"ontographia-adapters = { git = "https://github.com/edgesentry/ontographia", rev = "9243376" }"#
        ),
        "Cargo.toml must pin ontographia-adapters to rev 9243376"
    );

    let cargo_lock =
        fs::read_to_string(Path::new(MANIFEST).join("Cargo.lock")).expect("read Cargo.lock");
    for crate_name in ["ontographia-core", "ontographia-adapters"] {
        let needle = format!(
            "name = \"{crate_name}\"\nversion = \"0.1.13\"\nsource = \"git+https://github.com/edgesentry/ontographia?rev=9243376#924337699799b8107f23a684e9afe09dd5024d8d\""
        );
        assert!(
            cargo_lock.contains(&needle),
            "Cargo.lock must resolve {crate_name} to rev 9243376"
        );
    }
}

#[test]
fn query_supports_reverse_traverse_both_direction_matching_forward_intent() {
    let dir = fixture_dir("live-search");
    let both_body = format!(
        r#"{{
  "start": {{"class": "Dataset", "alias": "dataset"}},
  "traverse": [{{
    "relationship": "derived_from",
    "direction": "both",
    "to": {{"class": "Model", "alias": "model"}}
  }}],
  "filter": [{{"alias": "dataset", "property": "id", "op": "eq", "value": "{TABLE}"}}],
  "return": [{{"alias": "model", "property": "id", "as_name": "model"}}]
}}"#
    );
    let forward_body = format!(
        r#"{{
  "start": {{"class": "Model", "alias": "model"}},
  "traverse": [{{
    "relationship": "derived_from",
    "direction": "out",
    "to": {{"class": "Dataset", "alias": "dataset"}}
  }}],
  "filter": [{{"alias": "dataset", "property": "id", "op": "eq", "value": "{TABLE}"}}],
  "return": [{{"alias": "model", "property": "id", "as_name": "model"}}]
}}"#
    );
    let both_intent = TempIntent::write("derived-both", &both_body);
    let forward_intent = TempIntent::write("derived-out-both", &forward_body);
    let both_out = priora(&["query", dir.as_str(), both_intent.0.to_str().unwrap()]);
    assert_eq!(
        both_out.status.code(),
        Some(0),
        "reverse traverse (both) must succeed: {}",
        String::from_utf8_lossy(&both_out.stderr)
    );
    let forward_out = priora(&["query", dir.as_str(), forward_intent.0.to_str().unwrap()]);
    assert_eq!(forward_out.status.code(), Some(0));
    let both_rows: Vec<Value> =
        serde_json::from_str(String::from_utf8_lossy(&both_out.stdout).trim()).expect("rows");
    let forward_rows: Vec<Value> =
        serde_json::from_str(String::from_utf8_lossy(&forward_out.stdout).trim()).expect("rows");
    let both_models: BTreeSet<_> = both_rows
        .iter()
        .map(|row| row["model"].as_str().unwrap().to_owned())
        .collect();
    let forward_models: BTreeSet<_> = forward_rows
        .iter()
        .map(|row| row["model"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        !forward_models.is_empty(),
        "fixture must have derived models"
    );
    assert_eq!(
        both_models, forward_models,
        "reverse both traverse must return the same models as forward out"
    );
}

#[test]
fn query_rejects_reverse_traverse_when_range_does_not_match_current_class() {
    let body = r#"{
  "start": {"class": "Robot", "alias": "robot"},
  "traverse": [{
    "relationship": "derived_from",
    "direction": "in",
    "to": {"class": "Model", "alias": "model"}
  }],
  "return": [{"alias": "model", "property": "id", "as_name": "model"}]
}"#;
    let intent = TempIntent::write("derived-in-wrong-range", body);
    let output = priora(&[
        "query",
        fixture_dir("live-search").as_str(),
        intent.0.to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "reverse hop from wrong range class must exit 2; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "compile rejection must not write stdout"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot compile intent"),
        "stderr must report compile failure: {stderr}"
    );
}
