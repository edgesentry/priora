use crate::ask_search::conflict_groups;
use crate::bundle::validate_bundle_rows;
use crate::conflict::{
    evaluate_conflict, ClaimEvidenceKind, ConditionStatus, ConflictClaim, ConflictStatus,
};
use crate::json::Parser;
use crate::parquet::{conflicts_table, TableRow};
use crate::schema::{check_texts, COMMITTED_SCHEMA_JSON};

fn expect_err<T>(result: Result<T, String>, message: &str) -> String {
    match result {
        Ok(_) => panic!("{message}"),
        Err(error) => error,
    }
}

fn conflict_row(status: &str, evidence_kind: Option<&str>) -> TableRow {
    vec![
        ("conflict_id".to_owned(), Some("c1".to_owned())),
        (
            "subject".to_owned(),
            Some("robot type of org/dataset".to_owned()),
        ),
        ("status".to_owned(), Some(status.to_owned())),
        ("claim_value".to_owned(), Some("declared".to_owned())),
        (
            "claim_source_url".to_owned(),
            Some("https://example.org/info.json".to_owned()),
        ),
        (
            "claim_evidence_kind".to_owned(),
            evidence_kind.map(str::to_owned),
        ),
    ]
}

fn snapshot_json(status: &str, evidence_kind: &str) -> String {
    format!(
        r#"{{
  "nodes": [],
  "edges": [],
  "conflicts": [
    {{
      "id": "c1",
      "subject": "robot type of org/dataset",
      "status": "{status}",
      "claims": [
        {{
          "value": "declared",
          "source_url": "https://example.org/info.json",
          "evidence_kind": "{evidence_kind}"
        }}
      ]
    }}
  ]
}}"#
    )
}

fn resolved_snapshot_json() -> String {
    r#"{
  "nodes": [],
  "edges": [],
  "conflicts": [
    {
      "id": "c1",
      "subject": "robot type of org/dataset",
      "status": "resolved",
      "resolution_rule": "declared_structured_field_over_inferred_from_name",
      "resolved_value": "declared",
      "resolved_source_url": "https://example.org/info.json",
      "claims": [
        {
          "value": "declared",
          "source_url": "https://example.org/info.json",
          "evidence_kind": "declared_structured_field"
        },
        {
          "value": "inferred",
          "source_url": "https://example.org/dataset",
          "evidence_kind": "inferred_from_name"
        }
      ]
    }
  ]
}"#
    .to_owned()
}

#[test]
fn condition_status_parses_and_round_trips_every_allowed_value() {
    assert_eq!(ConditionStatus::ALL.len(), 3);
    for status in ConditionStatus::ALL {
        assert_eq!(ConditionStatus::parse(status.as_str()), Some(status));
    }
    let rendered: Vec<&str> = ConditionStatus::ALL.iter().map(|s| s.as_str()).collect();
    assert_eq!(rendered, ["matched", "mismatched", "unconfirmed"]);
}

#[test]
fn condition_status_rejects_unknown_value_without_bucketing_to_unconfirmed() {
    for raw in ["unknown", "unmatched", "Matched", "matched ", ""] {
        let parsed = ConditionStatus::parse(raw);
        assert_eq!(
            parsed, None,
            "unknown condition status {raw:?} must be rejected"
        );
        assert_ne!(
            parsed,
            Some(ConditionStatus::Unconfirmed),
            "unknown condition status {raw:?} must not be counted as unconfirmed"
        );
    }
}

#[test]
fn conflict_status_parses_and_round_trips_every_allowed_value() {
    assert_eq!(ConflictStatus::ALL.len(), 2);
    for status in ConflictStatus::ALL {
        assert_eq!(ConflictStatus::parse(status.as_str()), Some(status));
    }
    let rendered: Vec<&str> = ConflictStatus::ALL.iter().map(|s| s.as_str()).collect();
    assert_eq!(rendered, ["resolved", "unresolved"]);
}

#[test]
fn conflict_status_rejects_unknown_value() {
    for raw in ["unknown", "resolvedd", "RESOLVED", "unresolved ", ""] {
        assert_eq!(
            ConflictStatus::parse(raw),
            None,
            "unknown conflict status {raw:?} must be rejected"
        );
    }
}

#[test]
fn conflict_outcome_carries_the_closed_status_enum() {
    let declared = ConflictClaim {
        value: "declared".to_owned(),
        source_url: "https://example.org/info.json".to_owned(),
        evidence_kind: ClaimEvidenceKind::DeclaredStructuredField,
    };
    let inferred = ConflictClaim {
        value: "inferred".to_owned(),
        source_url: "https://example.org/dataset".to_owned(),
        evidence_kind: ClaimEvidenceKind::InferredFromName,
    };
    let prose = ConflictClaim {
        value: "prose".to_owned(),
        source_url: "https://example.org/README.md".to_owned(),
        evidence_kind: ClaimEvidenceKind::StatedInProse,
    };
    assert_eq!(
        evaluate_conflict(&[declared.clone(), inferred]).status,
        ConflictStatus::Resolved
    );
    assert_eq!(
        evaluate_conflict(&[declared, prose]).status,
        ConflictStatus::Unresolved
    );
}

#[test]
fn claim_evidence_kind_parses_and_round_trips_every_allowed_value() {
    assert_eq!(ClaimEvidenceKind::ALL.len(), 3);
    for kind in ClaimEvidenceKind::ALL {
        assert_eq!(ClaimEvidenceKind::parse(kind.as_str()), Some(kind));
    }
    let rendered: Vec<&str> = ClaimEvidenceKind::ALL.iter().map(|k| k.as_str()).collect();
    assert_eq!(
        rendered,
        [
            "declared_structured_field",
            "stated_in_prose",
            "inferred_from_name"
        ]
    );
}

#[test]
fn claim_evidence_kind_rejects_unknown_value() {
    for raw in [
        "unknown",
        "declared_structured_feild",
        "Declared_Structured_Field",
        "stated_in_prose ",
        "",
    ] {
        assert_eq!(
            ClaimEvidenceKind::parse(raw),
            None,
            "unknown claim evidence kind {raw:?} must be rejected"
        );
    }
}

#[test]
fn parquet_row_boundary_parses_allowed_conflict_status_and_evidence_kind() {
    for status in ConflictStatus::ALL {
        let groups = conflict_groups(&[conflict_row(
            status.as_str(),
            Some("declared_structured_field"),
        )])
        .expect("allowed status must parse");
        assert_eq!(groups[0].status, status);
    }
    for kind in ClaimEvidenceKind::ALL {
        let groups = conflict_groups(&[conflict_row("unresolved", Some(kind.as_str()))])
            .expect("allowed evidence kind must parse");
        assert_eq!(groups[0].claims[0].evidence_kind, Some(kind));
    }
}

#[test]
fn parquet_row_boundary_rejects_unknown_conflict_status() {
    for raw in ["unknown", "resolvedd", "RESOLVED"] {
        let error = expect_err(
            conflict_groups(&[conflict_row(raw, Some("declared_structured_field"))]),
            "unknown status must be rejected",
        );
        assert!(
            error.contains("unknown status") && error.contains(raw),
            "error must name the unknown status: {error}"
        );
    }
}

#[test]
fn parquet_row_boundary_rejects_unknown_claim_evidence_kind() {
    for raw in ["unknown", "declared_structured_feild", "STATED_IN_PROSE"] {
        let error = expect_err(
            conflict_groups(&[conflict_row("unresolved", Some(raw))]),
            "unknown evidence kind must be rejected",
        );
        assert!(
            error.contains("unknown claim_evidence_kind") && error.contains(raw),
            "error must name the unknown evidence kind: {error}"
        );
    }
}

#[test]
fn snapshot_json_boundary_accepts_allowed_status_and_rejects_unknown_values() {
    let unresolved = snapshot_json("unresolved", "declared_structured_field");
    let doc = Parser::new(&unresolved).parse().expect("snapshot JSON");
    assert!(conflicts_table(&doc).is_ok());
    assert!(check_texts(&unresolved, COMMITTED_SCHEMA_JSON).is_ok());

    let resolved = resolved_snapshot_json();
    let doc = Parser::new(&resolved).parse().expect("snapshot JSON");
    assert!(conflicts_table(&doc).is_ok());
    assert!(check_texts(&resolved, COMMITTED_SCHEMA_JSON).is_ok());

    let bad_status = snapshot_json("resolvedd", "declared_structured_field");
    let doc = Parser::new(&bad_status).parse().expect("snapshot JSON");
    let error = expect_err(conflicts_table(&doc), "unknown status must be rejected");
    assert!(
        error.contains("unknown status") && error.contains("resolvedd"),
        "{error}"
    );
    let error = check_texts(&bad_status, COMMITTED_SCHEMA_JSON)
        .expect_err("unknown status must fail snapshot check");
    assert!(
        error.contains("'status' must be 'unresolved' or 'resolved'"),
        "{error}"
    );

    let bad_kind = snapshot_json("unresolved", "declared_structured_feild");
    let doc = Parser::new(&bad_kind).parse().expect("snapshot JSON");
    let error = expect_err(
        conflicts_table(&doc),
        "unknown evidence kind must be rejected",
    );
    assert!(
        error.contains("unknown evidence_kind") && error.contains("declared_structured_feild"),
        "{error}"
    );
    let error = check_texts(&bad_kind, COMMITTED_SCHEMA_JSON)
        .expect_err("unknown evidence kind must fail snapshot check");
    assert!(error.contains("unknown evidence_kind"), "{error}");
}

#[test]
fn bundle_validation_accepts_allowed_status_and_rejects_unknown_values() {
    let valid = [conflict_row(
        "unresolved",
        Some("declared_structured_field"),
    )];
    let violations = validate_bundle_rows(&[], &[], &valid);
    assert!(violations.is_empty(), "{violations:?}");

    for raw in ["unknown", "resolvedd", "RESOLVED"] {
        let rows = [conflict_row(raw, Some("declared_structured_field"))];
        let violations = validate_bundle_rows(&[], &[], &rows);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("status must be 'unresolved' or 'resolved'")),
            "unknown bundle status {raw:?} must be rejected: {violations:?}"
        );
    }

    for raw in ["unknown", "declared_structured_feild", "STATED_IN_PROSE"] {
        let rows = [conflict_row("unresolved", Some(raw))];
        let violations = validate_bundle_rows(&[], &[], &rows);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("unknown claim_evidence_kind") && v.contains(raw)),
            "unknown bundle evidence kind {raw:?} must be rejected: {violations:?}"
        );
    }
}
