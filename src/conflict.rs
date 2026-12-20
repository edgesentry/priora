use crate::json::{obj, string_value, Json};

/// Closed vocabulary of recorded conflict statuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConflictStatus {
    Resolved,
    Unresolved,
}

impl ConflictStatus {
    pub const ALL: [ConflictStatus; 2] = [ConflictStatus::Resolved, ConflictStatus::Unresolved];

    pub const fn as_str(self) -> &'static str {
        match self {
            ConflictStatus::Resolved => "resolved",
            ConflictStatus::Unresolved => "unresolved",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "resolved" => Some(ConflictStatus::Resolved),
            "unresolved" => Some(ConflictStatus::Unresolved),
            _ => None,
        }
    }
}

/// Closed vocabulary of one conditions report row's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConditionStatus {
    Matched,
    Mismatched,
    Unconfirmed,
}

impl ConditionStatus {
    pub const ALL: [ConditionStatus; 3] = [
        ConditionStatus::Matched,
        ConditionStatus::Mismatched,
        ConditionStatus::Unconfirmed,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ConditionStatus::Matched => "matched",
            ConditionStatus::Mismatched => "mismatched",
            ConditionStatus::Unconfirmed => "unconfirmed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "matched" => Some(ConditionStatus::Matched),
            "mismatched" => Some(ConditionStatus::Mismatched),
            "unconfirmed" => Some(ConditionStatus::Unconfirmed),
            _ => None,
        }
    }
}

/// Fixed enum of how a conflict claim's value was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClaimEvidenceKind {
    DeclaredStructuredField,
    StatedInProse,
    InferredFromName,
}

impl ClaimEvidenceKind {
    pub const ALL: [ClaimEvidenceKind; 3] = [
        ClaimEvidenceKind::DeclaredStructuredField,
        ClaimEvidenceKind::StatedInProse,
        ClaimEvidenceKind::InferredFromName,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ClaimEvidenceKind::DeclaredStructuredField => "declared_structured_field",
            ClaimEvidenceKind::StatedInProse => "stated_in_prose",
            ClaimEvidenceKind::InferredFromName => "inferred_from_name",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "declared_structured_field" => Some(ClaimEvidenceKind::DeclaredStructuredField),
            "stated_in_prose" => Some(ClaimEvidenceKind::StatedInProse),
            "inferred_from_name" => Some(ClaimEvidenceKind::InferredFromName),
            _ => None,
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            ClaimEvidenceKind::DeclaredStructuredField => {
                "Explicit value declared in a structured metadata file or field (for example meta/info.json robot_type)."
            }
            ClaimEvidenceKind::StatedInProse => {
                "Explicit value stated in human-written prose or documentation (for example a repository README)."
            }
            ClaimEvidenceKind::InferredFromName => {
                "Value inferred from a repository or asset name; never overrides a declared value."
            }
        }
    }
}

/// Resolution rule identifier when a declared structured field resolves a name-inferred disagreement.
pub const DECLARED_OVER_NAME_INFERRED_RULE: &str =
    "declared_structured_field_over_inferred_from_name";

/// One claim participating in a recorded conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictClaim {
    pub value: String,
    pub source_url: String,
    pub evidence_kind: ClaimEvidenceKind,
}

/// Deterministic outcome of applying the conflict resolution rule to a conflict's claims.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictOutcome {
    pub status: ConflictStatus,
    pub resolution_rule: Option<&'static str>,
    pub resolved_value: Option<String>,
    pub resolved_source_url: Option<String>,
}

/// Evaluate a conflict's claims under the fixed evidence-kind resolution rule.
///
/// Only when exactly one claim is `declared_structured_field` and every disagreeing claim
/// is `inferred_from_name` is the conflict resolved in favour of the declared claim.
/// Two disagreeing declared claims (or any other combination) stay `unresolved`.
pub fn evaluate_conflict(claims: &[ConflictClaim]) -> ConflictOutcome {
    let declared: Vec<&ConflictClaim> = claims
        .iter()
        .filter(|claim| claim.evidence_kind == ClaimEvidenceKind::DeclaredStructuredField)
        .collect();
    let has_inferred = claims
        .iter()
        .any(|claim| claim.evidence_kind == ClaimEvidenceKind::InferredFromName);
    let all_others_inferred = claims
        .iter()
        .filter(|claim| claim.evidence_kind != ClaimEvidenceKind::DeclaredStructuredField)
        .all(|claim| claim.evidence_kind == ClaimEvidenceKind::InferredFromName);

    if declared.len() == 1 && has_inferred && all_others_inferred {
        let winner = declared[0];
        ConflictOutcome {
            status: ConflictStatus::Resolved,
            resolution_rule: Some(DECLARED_OVER_NAME_INFERRED_RULE),
            resolved_value: Some(winner.value.clone()),
            resolved_source_url: Some(winner.source_url.clone()),
        }
    } else {
        ConflictOutcome {
            status: ConflictStatus::Unresolved,
            resolution_rule: None,
            resolved_value: None,
            resolved_source_url: None,
        }
    }
}

/// Build a canonical snapshot conflict JSON object from its id, subject, and claims.
pub(crate) fn conflict_json(id: &str, subject: &str, claims: &[ConflictClaim]) -> Json {
    let outcome = evaluate_conflict(claims);
    let mut fields = vec![
        ("id", string_value(id)),
        ("subject", string_value(subject)),
        ("status", string_value(outcome.status.as_str())),
    ];
    if let Some(rule) = outcome.resolution_rule {
        fields.push(("resolution_rule", string_value(rule)));
    }
    if let Some(value) = outcome.resolved_value {
        fields.push(("resolved_value", string_value(&value)));
    }
    if let Some(source_url) = outcome.resolved_source_url {
        fields.push(("resolved_source_url", string_value(&source_url)));
    }
    let claim_items = claims
        .iter()
        .map(|claim| {
            obj(vec![
                ("value", string_value(&claim.value)),
                ("source_url", string_value(&claim.source_url)),
                ("evidence_kind", string_value(claim.evidence_kind.as_str())),
            ])
        })
        .collect();
    fields.push(("claims", Json::Arr(claim_items)));
    obj(fields)
}

/// JSON description of all valid claim evidence kinds for `priora schema`.
pub(crate) fn schema_evidence_kinds_json() -> serde_json::Value {
    serde_json::Value::Array(
        ClaimEvidenceKind::ALL
            .iter()
            .map(|kind| {
                let mut entry = serde_json::Map::new();
                entry.insert(
                    "kind".to_owned(),
                    serde_json::Value::String(kind.as_str().to_owned()),
                );
                entry.insert(
                    "description".to_owned(),
                    serde_json::Value::String(kind.description().to_owned()),
                );
                serde_json::Value::Object(entry)
            })
            .collect(),
    )
}

/// JSON description of the conflict resolution rule for `priora schema`.
pub(crate) fn schema_resolution_rules_json() -> serde_json::Value {
    let mut rule = serde_json::Map::new();
    rule.insert(
        "rule".to_owned(),
        serde_json::Value::String(DECLARED_OVER_NAME_INFERRED_RULE.to_owned()),
    );
    rule.insert(
        "when".to_owned(),
        serde_json::Value::String(
            "One claim has evidence_kind declared_structured_field and every disagreeing claim has evidence_kind inferred_from_name."
                .to_owned(),
        ),
    );
    rule.insert(
        "outcome".to_owned(),
        serde_json::Value::String(
            "status=resolved in favour of the declared_structured_field claim, keeping all claims and resolution_rule for provenance. Two disagreeing declared_structured_field claims (or any other combination) stay status=unresolved."
                .to_owned(),
        ),
    );
    serde_json::Value::Array(vec![serde_json::Value::Object(rule)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_kind_descriptions_and_schema_json_are_populated() {
        let descriptions: Vec<&str> = ClaimEvidenceKind::ALL
            .iter()
            .map(|kind| kind.description())
            .collect();
        for description in &descriptions {
            assert!(!description.is_empty());
            assert_ne!(*description, "xyzzy");
        }
        assert_ne!(descriptions[0], descriptions[1]);
        assert_ne!(descriptions[1], descriptions[2]);

        let kinds = schema_evidence_kinds_json();
        let kinds_arr = kinds.as_array().expect("evidence kinds array");
        assert_eq!(kinds_arr.len(), ClaimEvidenceKind::ALL.len());
        assert_eq!(kinds_arr[0]["kind"], "declared_structured_field");
        assert_eq!(
            kinds_arr[0]["description"],
            ClaimEvidenceKind::DeclaredStructuredField.description()
        );

        let rules = schema_resolution_rules_json();
        let rules_arr = rules.as_array().expect("resolution rules array");
        assert_eq!(rules_arr.len(), 1);
        assert_eq!(rules_arr[0]["rule"], DECLARED_OVER_NAME_INFERRED_RULE);
        assert!(rules_arr[0]["when"]
            .as_str()
            .is_some_and(|s| s.contains("declared_structured_field")));
        assert!(rules_arr[0]["outcome"]
            .as_str()
            .is_some_and(|s| s.contains("status=resolved")));
    }
}
