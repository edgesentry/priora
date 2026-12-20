//! Issue #114 schema assertions for evidence kinds and the resolution rule.

use std::collections::BTreeSet;
use std::process::{Command, Output};

use priora::conflict::DECLARED_OVER_NAME_INFERRED_RULE;
use serde_json::Value;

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
