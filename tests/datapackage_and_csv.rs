use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use priora::csv_import::import_datapackage_csv_resource;
use priora::export_metadata::{export_metadata, MetadataFormat};
use priora::sha256::hex_digest;
use serde_json::{json, Value};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(label: &str) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "priora_datapackage_test_{}_{}_{}",
        std::process::id(),
        seq,
        label
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn export_metadata_datapackage_is_deterministic_and_complete() {
    let bundle_dir = "fixtures/bundles/latchbench-so101";
    let first = export_metadata(bundle_dir, MetadataFormat::DataPackage, None, None).unwrap();
    let second = export_metadata(bundle_dir, MetadataFormat::DataPackage, None, None).unwrap();
    assert_eq!(first, second);

    let parsed: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(
        parsed["$schema"],
        "https://datapackage.org/profiles/2.0/datapackage.json"
    );
    assert_eq!(
        parsed["priora:metadata"]["manifest_format"],
        "priora-static-bundle"
    );
    assert!(parsed["version"]
        .as_str()
        .unwrap()
        .starts_with("schema-sha256:"));

    let resources = parsed["resources"].as_array().unwrap();
    let names: Vec<&str> = resources
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"nodes"));
    assert!(names.contains(&"edges"));
    assert!(names.contains(&"conflicts"));

    for res in resources {
        let hash = res["hash"].as_str().unwrap();
        assert!(hash.starts_with("sha256:") && hash.len() == 71, "{hash}");
        assert_eq!(res["format"], "parquet");
        assert!(res["priora_rows"].as_u64().is_some());
        assert!(res["schema"]["fields"].as_array().is_some());
    }

    let nodes = resources.iter().find(|r| r["name"] == "nodes").unwrap();
    assert_eq!(nodes["schema"]["primaryKey"], json!(["id"]));
    let edges = resources.iter().find(|r| r["name"] == "edges").unwrap();
    assert_eq!(edges["schema"]["foreignKeys"].as_array().unwrap().len(), 2);
}

#[test]
fn export_metadata_datapackage_sets_optional_priora_url() {
    let out = export_metadata(
        "fixtures/bundles/latchbench-so101",
        MetadataFormat::DataPackage,
        None,
        Some("https://example.org/snapshots/s1"),
    )
    .unwrap();
    let parsed: Value = serde_json::from_str(&out).unwrap();
    let nodes = parsed["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "nodes")
        .unwrap();
    assert_eq!(nodes["path"], "nodes.parquet");
    assert_eq!(
        nodes["priora:url"],
        "https://example.org/snapshots/s1/nodes.parquet"
    );
}

#[test]
fn imports_valid_minimal_csv_fixture() {
    let rows = import_datapackage_csv_resource(
        &PathBuf::from("fixtures/datapackage_csv_minimal/datapackage.json"),
        "inspection_items",
    )
    .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0][0],
        ("item_id".to_owned(), Some("ITEM-001".to_owned()))
    );
    assert_eq!(
        rows[1][4],
        ("verified".to_owned(), Some("false".to_owned()))
    );
}

fn write_case(
    dir: &Path,
    csv_body: &str,
    hash_override: Option<&str>,
    path: &str,
    ty: &str,
) -> PathBuf {
    let csv_bytes = csv_body.as_bytes();
    let csv_path = dir.join("data.csv");
    fs::write(&csv_path, csv_bytes).unwrap();
    let hash = match hash_override {
        Some(h) => h.to_owned(),
        None => format!("sha256:{}", hex_digest(csv_bytes)),
    };
    let dp = json!({
        "name": "test-dp",
        "resources": [{
            "name": "items",
            "path": path,
            "format": "csv",
            "hash": hash,
            "schema": {
                "fields": [
                    { "name": "id", "type": "string", "constraints": { "required": true } },
                    { "name": "val", "type": ty, "constraints": { "required": true, "enum": [1, 2, "ok", true] } }
                ],
                "primaryKey": "id"
            }
        }]
    });
    let dp_path = dir.join("datapackage.json");
    fs::write(&dp_path, serde_json::to_string_pretty(&dp).unwrap()).unwrap();
    dp_path
}

#[test]
fn csv_import_rejects_invalid_inputs() {
    let dir = make_temp_dir("neg");

    // SHA-256 mismatch
    let bad_hash = write_case(
        &dir,
        "id,val\nA,1\n",
        Some("sha256:0000000000000000000000000000000000000000000000000000000000000000"),
        "data.csv",
        "integer",
    );
    assert!(import_datapackage_csv_resource(&bad_hash, "items")
        .unwrap_err()
        .contains("sha256 mismatch"));

    // Path traversal
    let trav = write_case(&dir, "id,val\nA,1\n", None, "../secret.csv", "integer");
    assert!(import_datapackage_csv_resource(&trav, "items")
        .unwrap_err()
        .contains("unsafe CSV resource path"));

    // Remote URL
    let remote = write_case(
        &dir,
        "id,val\nA,1\n",
        None,
        "https://example.org/data.csv",
        "integer",
    );
    assert!(import_datapackage_csv_resource(&remote, "items")
        .unwrap_err()
        .contains("unsafe CSV resource path"));

    // Unsupported type
    let bad_ty = write_case(&dir, "id,val\nA,2026-01-01\n", None, "data.csv", "date");
    assert!(import_datapackage_csv_resource(&bad_ty, "items")
        .unwrap_err()
        .contains("unsupported Table Schema field type"));

    // Invalid integer
    let bad_int = write_case(&dir, "id,val\nA,12.3\n", None, "data.csv", "integer");
    assert!(import_datapackage_csv_resource(&bad_int, "items")
        .unwrap_err()
        .contains("invalid integer"));

    // Invalid boolean
    let bad_bool = write_case(&dir, "id,val\nA,yes\n", None, "data.csv", "boolean");
    assert!(import_datapackage_csv_resource(&bad_bool, "items")
        .unwrap_err()
        .contains("invalid boolean"));

    // Enum violation
    let bad_enum = write_case(&dir, "id,val\nA,99\n", None, "data.csv", "integer");
    assert!(import_datapackage_csv_resource(&bad_enum, "items")
        .unwrap_err()
        .contains("not in enum"));

    // Duplicate primaryKey
    let dup_pk = write_case(&dir, "id,val\nA,1\nA,2\n", None, "data.csv", "integer");
    assert!(import_datapackage_csv_resource(&dup_pk, "items")
        .unwrap_err()
        .contains("duplicate primaryKey"));

    // Required field empty
    let req_empty = write_case(&dir, "id,val\nA,\n", None, "data.csv", "integer");
    assert!(import_datapackage_csv_resource(&req_empty, "items")
        .unwrap_err()
        .contains("required field 'val' is empty"));

    // Column count mismatch
    let bad_cols = write_case(&dir, "id,val\nA,1,extra\n", None, "data.csv", "integer");
    assert!(import_datapackage_csv_resource(&bad_cols, "items")
        .unwrap_err()
        .contains("column count mismatch"));

    // Header mismatch
    let bad_hdr = write_case(&dir, "id,other\nA,1\n", None, "data.csv", "integer");
    assert!(import_datapackage_csv_resource(&bad_hdr, "items")
        .unwrap_err()
        .contains("CSV header mismatch"));

    let _ = fs::remove_dir_all(&dir);
}
