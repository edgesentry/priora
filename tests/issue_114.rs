//! Issue #114: claim evidence kinds and declared-over-name-inferred conflict resolution.

use std::collections::BTreeSet;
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
use priora::conflict::{
    evaluate_conflict, ClaimEvidenceKind, ConflictClaim, DECLARED_OVER_NAME_INFERRED_RULE,
};
use serde_json::Value;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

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
    assert!(
        output.stderr.is_empty(),
        "successful run must not write stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(
        output.status.code(),
        Some(2),
        "expected exit 2, got {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(needle),
        "stderr must mention {needle:?}:\n{stderr}"
    );
}

fn fixture_path(rel: &str) -> String {
    Path::new(MANIFEST)
        .join("fixtures")
        .join(rel)
        .display()
        .to_string()
}

struct TempPath(PathBuf);

impl TempPath {
    fn file(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("priora-issue-114-{}-{name}", std::process::id()));
        let _ = fs::remove_file(&path);
        Self(path)
    }

    fn dir(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-issue-114-dir-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_conflicts_parquet(path: &Path, rows: &[[Option<&str>; 9]]) {
    let columns = [
        "conflict_id",
        "subject",
        "status",
        "claim_value",
        "claim_source_url",
        "claim_evidence_kind",
        "resolution_rule",
        "resolved_value",
        "resolved_source_url",
    ];
    let fields: Vec<String> = columns
        .iter()
        .map(|name| format!("OPTIONAL BYTE_ARRAY {name} (UTF8);"))
        .collect();
    let schema = parse_message_type(&format!("message priora {{ {}}}", fields.join(" ")))
        .expect("parquet schema");
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .build();
    let file = fs::File::create(path).expect("create parquet");
    let mut writer =
        SerializedFileWriter::new(file, Arc::new(schema), Arc::new(props)).expect("parquet writer");
    let mut group = writer.next_row_group().expect("row group");
    for col_idx in 0..columns.len() {
        let mut column = group.next_column().expect("next col").expect("col");
        let mut batch = Vec::new();
        let mut levels = Vec::new();
        for row in rows {
            match row[col_idx] {
                Some(text) => {
                    batch.push(ByteArray::from(text));
                    levels.push(1i16);
                }
                None => levels.push(0i16),
            }
        }
        column
            .typed::<ByteArrayType>()
            .write_batch(&batch, Some(&levels), None)
            .expect("write batch");
        column.close().expect("close col");
    }
    group.close().expect("close group");
    writer.close().expect("close writer");
}

#[test]
fn every_claim_carries_an_evidence_kind_from_the_fixed_enum() {
    let valid_kinds: BTreeSet<&str> = ClaimEvidenceKind::ALL
        .iter()
        .map(|kind| kind.as_str())
        .collect();
    assert!(valid_kinds.contains("declared_structured_field"));
    assert!(valid_kinds.contains("stated_in_prose"));
    assert!(valid_kinds.contains("inferred_from_name"));

    // 1. Rebuilt snapshot from pinned fixtures carries a valid evidence_kind on every claim.
    let out = TempPath::file("rebuilt-snapshot.json");
    success(priora(&[
        "rebuild",
        fixture_path("pins").as_str(),
        out.0.to_str().unwrap(),
    ]));
    let doc: Value =
        serde_json::from_str(&fs::read_to_string(&out.0).expect("read snapshot")).expect("json");
    let conflicts = doc["conflicts"].as_array().expect("conflicts array");
    assert!(!conflicts.is_empty());
    for conflict in conflicts {
        let claims = conflict["claims"].as_array().expect("claims array");
        assert!(!claims.is_empty());
        for claim in claims {
            let kind = claim["evidence_kind"]
                .as_str()
                .expect("every claim must carry evidence_kind");
            assert!(
                valid_kinds.contains(kind),
                "unexpected evidence_kind {kind:?}"
            );
        }
    }

    // 2. Committed Parquet conflict tables carry a valid claim_evidence_kind on every row.
    for rel in ["live/conflicts.parquet", "live-search/conflicts.parquet"] {
        let file = fs::File::open(fixture_path(rel)).expect("open conflicts.parquet");
        let reader = SerializedFileReader::new(file).expect("parquet reader");
        let mut count = 0usize;
        for row in RowIter::from_file_into(Box::new(reader)).map(|row| row.expect("row")) {
            let kind = row
                .get_column_iter()
                .find(|(name, _)| *name == "claim_evidence_kind")
                .and_then(|(_, field)| match field {
                    Field::Str(text) => Some(text.as_str()),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing claim_evidence_kind in {rel}"));
            assert!(
                valid_kinds.contains(kind),
                "unexpected claim_evidence_kind {kind:?} in {rel}"
            );
            count += 1;
        }
        assert!(count >= 4, "expected conflict rows in {rel}");
    }

    // 3. `priora check` rejects an unknown evidence_kind.
    let mut bad_doc = doc;
    bad_doc["conflicts"][0]["claims"][0]["evidence_kind"] =
        Value::String("guessed_from_vibes".to_owned());
    let bad_path = TempPath::file("bad-evidence-kind.json");
    fs::write(&bad_path.0, serde_json::to_string_pretty(&bad_doc).unwrap()).expect("write bad");
    let schema_path = Path::new(MANIFEST).join("schema.json");
    failure(
        &priora(&[
            "check",
            bad_path.0.to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ]),
        "unknown evidence_kind 'guessed_from_vibes'",
    );
}

#[test]
fn declared_claim_resolves_name_inferred_conflict_preserving_provenance() {
    // 1. Rebuild from pinned fixtures resolves dataset-robot-type in favour of meta/info.json.
    let out = TempPath::file("resolved-snapshot.json");
    success(priora(&[
        "rebuild",
        fixture_path("pins").as_str(),
        out.0.to_str().unwrap(),
    ]));
    let doc: Value =
        serde_json::from_str(&fs::read_to_string(&out.0).expect("read snapshot")).expect("json");
    let conflict = doc["conflicts"]
        .as_array()
        .expect("conflicts")
        .iter()
        .find(|c| c["id"].as_str() == Some("dataset-robot-type"))
        .expect("dataset-robot-type conflict");
    assert_eq!(conflict["status"].as_str(), Some("resolved"));
    assert_eq!(
        conflict["resolution_rule"].as_str(),
        Some(DECLARED_OVER_NAME_INFERRED_RULE)
    );
    assert_eq!(
        conflict["resolved_value"].as_str(),
        Some("so100_follower (meta/info.json declares robot_type so100_follower)")
    );
    assert_eq!(
        conflict["resolved_source_url"].as_str(),
        Some("https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json")
    );
    let claims = conflict["claims"].as_array().expect("claims");
    assert_eq!(claims.len(), 2, "both claims must be kept for provenance");
    let kinds: BTreeSet<&str> = claims
        .iter()
        .map(|c| c["evidence_kind"].as_str().expect("evidence_kind"))
        .collect();
    assert_eq!(
        kinds,
        BTreeSet::from(["declared_structured_field", "inferred_from_name"])
    );

    // Name-based inference must never override a declared value to invent a `uses` edge.
    let has_svla_uses = doc["edges"].as_array().expect("edges").iter().any(|edge| {
        edge["from"].as_str() == Some("lerobot/svla_so101_pickplace")
            && edge["relation"].as_str() == Some("uses")
    });
    assert!(
        !has_svla_uses,
        "name-inferred SO-101 must never invent a uses edge for svla_so101_pickplace"
    );

    // 2. `priora query` exposes status=resolved, resolution_rule, resolved_value, and both claims.
    let intent_path = TempPath::file("query-resolved-conflict.json");
    fs::write(
        &intent_path.0,
        r#"{
  "start": { "class": "Conflict", "alias": "c" },
  "filter": [
    { "alias": "c", "property": "id", "op": "eq", "value": "dataset-robot-type" }
  ],
  "return": [
    { "alias": "c", "property": "status", "as_name": "status" },
    { "alias": "c", "property": "resolution_rule", "as_name": "resolution_rule" },
    { "alias": "c", "property": "resolved_value", "as_name": "resolved_value" },
    { "alias": "c", "property": "resolved_source_url", "as_name": "resolved_source_url" },
    { "alias": "c", "property": "claim_value", "as_name": "claim_value" },
    { "alias": "c", "property": "claim_evidence_kind", "as_name": "claim_evidence_kind" }
  ]
}"#,
    )
    .expect("write intent");
    let stdout = success(priora(&[
        "query",
        fixture_path("live-search").as_str(),
        intent_path.0.to_str().unwrap(),
    ]));
    let rows: Vec<Value> = serde_json::from_str(stdout.trim()).expect("json rows");
    assert_eq!(rows.len(), 2, "both claims must be queryable: {rows:?}");
    for row in &rows {
        assert_eq!(row["status"].as_str(), Some("resolved"));
        assert_eq!(
            row["resolution_rule"].as_str(),
            Some(DECLARED_OVER_NAME_INFERRED_RULE)
        );
        assert_eq!(
            row["resolved_value"].as_str(),
            Some("so100_follower (meta/info.json declares robot_type so100_follower)")
        );
    }
    let query_kinds: BTreeSet<&str> = rows
        .iter()
        .map(|row| row["claim_evidence_kind"].as_str().expect("evidence_kind"))
        .collect();
    assert_eq!(
        query_kinds,
        BTreeSet::from(["declared_structured_field", "inferred_from_name"])
    );

    // 3. `priora ask-search` no longer lists dataset-robot-type as unresolved, while keeping
    //    svla_so101_pickplace flagged as an unlinked SO-101-named candidate.
    let ask_out = success(priora(&[
        "ask-search",
        fixture_path("live-search").as_str(),
    ]));
    let (head, unresolved) = ask_out
        .split_once("Unresolved conflicts:\n")
        .expect("unresolved conflicts section");
    assert!(
        head.contains("lerobot/svla_so101_pickplace"),
        "svla dataset should still appear in unlinked candidates:\n{head}"
    );
    assert!(
        !unresolved.contains("[dataset-robot-type]"),
        "resolved dataset-robot-type must not appear under Unresolved conflicts:\n{unresolved}"
    );
}

#[test]
fn two_disagreeing_declared_claims_stay_unresolved() {
    // 1. Direct rule check: two declared_structured_field claims stay unresolved.
    let claims = [
        ConflictClaim {
            value: "so100_follower (meta/info.json declares robot_type so100_follower)".to_owned(),
            source_url:
                "https://huggingface.co/datasets/example/dual-declared/blob/aaaa/meta/info.json"
                    .to_owned(),
            evidence_kind: ClaimEvidenceKind::DeclaredStructuredField,
        },
        ConflictClaim {
            value: "so101_follower (dataset_card.yaml declares robot_type so101_follower)"
                .to_owned(),
            source_url: "https://huggingface.co/datasets/example/dual-declared/blob/aaaa/README.md"
                .to_owned(),
            evidence_kind: ClaimEvidenceKind::DeclaredStructuredField,
        },
    ];
    let outcome = evaluate_conflict(&claims);
    assert_eq!(outcome.status, "unresolved");
    assert_eq!(outcome.resolution_rule, None);
    assert_eq!(outcome.resolved_value, None);
    assert_eq!(outcome.resolved_source_url, None);

    // 2. Snapshot check: two declared claims pass `priora check` as `unresolved` and fail as `resolved`.
    let snapshot_unresolved = r#"{
  "nodes": [
    {
      "id": "example/dual-declared",
      "label": "example/dual-declared dataset",
      "kind": "Dataset",
      "source_url": "https://huggingface.co/datasets/example/dual-declared",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "info_json_url": "https://huggingface.co/datasets/example/dual-declared/blob/aaaa/meta/info.json"
    }
  ],
  "edges": [],
  "conflicts": [
    {
      "id": "dataset-robot-type",
      "subject": "robot type of example/dual-declared",
      "status": "unresolved",
      "claims": [
        {
          "value": "so100_follower (meta/info.json declares robot_type so100_follower)",
          "source_url": "https://huggingface.co/datasets/example/dual-declared/blob/aaaa/meta/info.json",
          "evidence_kind": "declared_structured_field"
        },
        {
          "value": "so101_follower (dataset_card.yaml declares robot_type so101_follower)",
          "source_url": "https://huggingface.co/datasets/example/dual-declared/blob/aaaa/README.md",
          "evidence_kind": "declared_structured_field"
        }
      ]
    }
  ]
}"#;
    let ok_path = TempPath::file("two-declared-unresolved.json");
    fs::write(&ok_path.0, snapshot_unresolved).expect("write ok snapshot");
    let schema_path = Path::new(MANIFEST).join("schema.json");
    let check_out = success(priora(&[
        "check",
        ok_path.0.to_str().unwrap(),
        schema_path.to_str().unwrap(),
    ]));
    assert!(check_out.starts_with("OK:"), "{check_out}");

    let snapshot_falsely_resolved = snapshot_unresolved.replace(
        "\"status\": \"unresolved\",",
        "\"status\": \"resolved\",\n      \"resolution_rule\": \"declared_structured_field_over_inferred_from_name\",\n      \"resolved_value\": \"so100_follower (meta/info.json declares robot_type so100_follower)\",\n      \"resolved_source_url\": \"https://huggingface.co/datasets/example/dual-declared/blob/aaaa/meta/info.json\",",
    );
    let bad_path = TempPath::file("two-declared-resolved.json");
    fs::write(&bad_path.0, snapshot_falsely_resolved).expect("write bad snapshot");
    failure(
        &priora(&[
            "check",
            bad_path.0.to_str().unwrap(),
            schema_path.to_str().unwrap(),
        ]),
        "does not match evidence-kind resolution rule (expected status 'unresolved')",
    );

    // 3. Parquet + `priora bundle` + `priora ask` keep two disagreeing declared claims unresolved.
    let parquet_dir = TempPath::dir("two-declared-parquet");
    for name in ["nodes.parquet", "edges.parquet"] {
        fs::copy(
            Path::new(MANIFEST).join("fixtures/live").join(name),
            parquet_dir.0.join(name),
        )
        .expect("copy table");
    }
    write_conflicts_parquet(
        &parquet_dir.0.join("conflicts.parquet"),
        &[
            [
                Some("dataset-robot-type"),
                Some("robot type of example/dual-declared"),
                Some("unresolved"),
                Some("so100_follower (meta/info.json declares robot_type so100_follower)"),
                Some("https://huggingface.co/datasets/example/dual-declared/blob/aaaa/meta/info.json"),
                Some("declared_structured_field"),
                None,
                None,
                None,
            ],
            [
                Some("dataset-robot-type"),
                Some("robot type of example/dual-declared"),
                Some("unresolved"),
                Some("so101_follower (dataset_card.yaml declares robot_type so101_follower)"),
                Some("https://huggingface.co/datasets/example/dual-declared/blob/aaaa/README.md"),
                Some("declared_structured_field"),
                None,
                None,
                None,
            ],
        ],
    );

    let bundle_dir = TempPath::dir("two-declared-bundle");
    let _ = fs::remove_dir_all(&bundle_dir.0);
    success(priora(&[
        "bundle",
        parquet_dir.0.to_str().unwrap(),
        bundle_dir.0.to_str().unwrap(),
        "two-declared-test",
    ]));
    let ask_out = success(priora(&["ask", bundle_dir.0.to_str().unwrap()]));
    assert!(
        ask_out.contains("[dataset-robot-type] robot type of example/dual-declared"),
        "two declared claims must stay in Unresolved conflicts:\n{ask_out}"
    );
    assert!(ask_out.contains("status: unresolved"), "{ask_out}");
}

#[test]
fn two_disagreeing_prose_claims_stay_unresolved() {
    let out = TempPath::file("prose-snapshot.json");
    success(priora(&[
        "rebuild",
        fixture_path("pins").as_str(),
        out.0.to_str().unwrap(),
    ]));
    let doc: Value =
        serde_json::from_str(&fs::read_to_string(&out.0).expect("read snapshot")).expect("json");
    let conflict = doc["conflicts"]
        .as_array()
        .expect("conflicts")
        .iter()
        .find(|c| c["id"].as_str() == Some("menagerie-upstream-commit"))
        .expect("menagerie-upstream-commit conflict");
    assert_eq!(conflict["status"].as_str(), Some("unresolved"));
    assert!(conflict.get("resolution_rule").is_none());
    let claims = conflict["claims"].as_array().expect("claims");
    assert_eq!(claims.len(), 2);
    for claim in claims {
        assert_eq!(claim["evidence_kind"].as_str(), Some("stated_in_prose"));
    }
}

#[test]
fn schema_lists_evidence_kinds_and_resolution_rule() {
    let stdout = success(priora(&["schema"]));
    let doc: Value = serde_json::from_str(stdout.trim()).expect("schema json");

    let kinds = doc["claim_evidence_kinds"]
        .as_array()
        .expect("schema must list claim_evidence_kinds");
    let kind_names: BTreeSet<&str> = kinds
        .iter()
        .map(|entry| {
            assert!(
                entry["description"].as_str().is_some_and(|d| !d.is_empty()),
                "each evidence kind must have a description: {entry}"
            );
            entry["kind"].as_str().expect("kind string")
        })
        .collect();
    assert_eq!(
        kind_names,
        BTreeSet::from([
            "declared_structured_field",
            "stated_in_prose",
            "inferred_from_name",
        ])
    );

    let rules = doc["conflict_resolution_rules"]
        .as_array()
        .expect("schema must list conflict_resolution_rules");
    assert!(
        rules.iter().any(|rule| {
            rule["rule"].as_str() == Some(DECLARED_OVER_NAME_INFERRED_RULE)
                && rule["when"].as_str().is_some_and(|s| !s.is_empty())
                && rule["outcome"].as_str().is_some_and(|s| !s.is_empty())
        }),
        "schema must document {DECLARED_OVER_NAME_INFERRED_RULE}: {rules:?}"
    );

    let conflict_props = doc["labels"]["Conflict"]["properties"]
        .as_object()
        .expect("Conflict properties");
    assert_eq!(
        conflict_props
            .get("claim_evidence_kind")
            .and_then(Value::as_str),
        Some("string")
    );
    assert_eq!(
        conflict_props
            .get("resolution_rule")
            .and_then(Value::as_str),
        Some("string")
    );
    assert_eq!(
        conflict_props.get("resolved_value").and_then(Value::as_str),
        Some("string")
    );
    assert_eq!(
        conflict_props
            .get("resolved_source_url")
            .and_then(Value::as_str),
        Some("iri")
    );
}
