// Property tests for conflict resolution and the snapshot conflict JSON (issue #178).

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;

use super::proptest_support::config;
use crate::conflict::{
    conflict_json, evaluate_conflict, ClaimEvidenceKind, ConflictClaim, ConflictStatus,
    DECLARED_OVER_NAME_INFERRED_RULE,
};
use crate::json::{serialize_snapshot, Json};
use crate::schema::{check_texts, COMMITTED_SCHEMA_JSON};

fn arb_claim() -> impl Strategy<Value = ConflictClaim> {
    (
        select(vec!["so101", "so100", "koch", ""]),
        select(vec!["https://example.test/a", "https://example.test/b"]),
        select(ClaimEvidenceKind::ALL.to_vec()),
    )
        .prop_map(|(value, source_url, evidence_kind)| ConflictClaim {
            value: value.to_owned(),
            source_url: source_url.to_owned(),
            evidence_kind,
        })
}

fn arb_claims() -> impl Strategy<Value = Vec<ConflictClaim>> {
    vec(arb_claim(), 0..7)
}

fn count(claims: &[ConflictClaim], kind: ClaimEvidenceKind) -> usize {
    claims
        .iter()
        .filter(|claim| claim.evidence_kind == kind)
        .count()
}

// The conflict as a one-conflict snapshot the schema checker can read.
fn snapshot_with(claims: &[ConflictClaim]) -> String {
    let conflict = conflict_json("conflict-1", "robot_type", claims);
    serialize_snapshot(&Json::Obj(vec![(
        "conflicts".to_owned(),
        Json::Arr(vec![conflict]),
    )]))
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn outcome_is_the_same_after_reversing_or_rotating_the_claims(claims in arb_claims()) {
        let mut reversed = claims.clone();
        reversed.reverse();
        let mut rotated = claims.clone();
        if !rotated.is_empty() {
            rotated.rotate_left(1);
        }
        let expected = evaluate_conflict(&claims);
        prop_assert_eq!(evaluate_conflict(&reversed), expected.clone());
        prop_assert_eq!(evaluate_conflict(&rotated), expected);
    }

    #[test]
    fn outcome_is_the_same_for_a_random_shuffle(
        (claims, shuffled) in arb_claims().prop_flat_map(|claims| {
            let shuffled = Just(claims.clone()).prop_shuffle();
            (Just(claims), shuffled)
        }),
    ) {
        prop_assert_eq!(evaluate_conflict(&shuffled), evaluate_conflict(&claims));
    }

    // Independent oracle: resolved exactly when one declared claim is joined only by
    // name-inferred claims (at least one), and the winner is the declared claim.
    #[test]
    fn resolved_only_under_the_documented_evidence_kind_rule(claims in arb_claims()) {
        let declared = count(&claims, ClaimEvidenceKind::DeclaredStructuredField);
        let prose = count(&claims, ClaimEvidenceKind::StatedInProse);
        let inferred = count(&claims, ClaimEvidenceKind::InferredFromName);
        let outcome = evaluate_conflict(&claims);
        if declared == 1 && prose == 0 && inferred >= 1 {
            prop_assert_eq!(outcome.status, ConflictStatus::Resolved);
            prop_assert_eq!(outcome.resolution_rule, Some(DECLARED_OVER_NAME_INFERRED_RULE));
            let winner = claims
                .iter()
                .find(|claim| claim.evidence_kind == ClaimEvidenceKind::DeclaredStructuredField)
                .expect("one declared claim");
            prop_assert_eq!(outcome.resolved_value.as_deref(), Some(winner.value.as_str()));
            prop_assert_eq!(outcome.resolved_source_url.as_deref(), Some(winner.source_url.as_str()));
        } else {
            prop_assert_eq!(outcome.status, ConflictStatus::Unresolved);
            prop_assert!(outcome.resolution_rule.is_none());
            prop_assert!(outcome.resolved_value.is_none());
            prop_assert!(outcome.resolved_source_url.is_none());
        }
    }

    #[test]
    fn evaluation_is_repeatable(claims in arb_claims()) {
        prop_assert_eq!(evaluate_conflict(&claims), evaluate_conflict(&claims));
    }

    // Reordering claims reorders only the claims array: the resolution fields are unchanged.
    #[test]
    fn conflict_json_resolution_fields_ignore_claim_order(claims in arb_claims()) {
        let mut reversed = claims.clone();
        reversed.reverse();
        let resolution = |doc: &Json| {
            ["status", "resolution_rule", "resolved_value", "resolved_source_url"]
                .map(|key| doc.get(key).map(|value| format!("{value:?}")))
        };
        let forward = conflict_json("c", "robot_type", &claims);
        let backward = conflict_json("c", "robot_type", &reversed);
        prop_assert_eq!(resolution(&forward), resolution(&backward));
        prop_assert_eq!(
            serialize_snapshot(&conflict_json("c", "robot_type", &claims)),
            serialize_snapshot(&forward)
        );
    }

    // Every emitted conflict agrees with the schema checker, and a flipped status is caught.
    #[test]
    fn emitted_conflicts_conform_and_a_flipped_status_is_rejected(claims in arb_claims()) {
        let snapshot = snapshot_with(&claims);
        let verdict = check_texts(&snapshot, COMMITTED_SCHEMA_JSON);
        prop_assert!(verdict.is_ok(), "emitted conflict must conform: {verdict:?}");

        let flipped = if evaluate_conflict(&claims).status == ConflictStatus::Resolved {
            snapshot.replace("\"status\": \"resolved\"", "\"status\": \"unresolved\"")
        } else {
            snapshot.replace("\"status\": \"unresolved\"", "\"status\": \"resolved\"")
        };
        prop_assert_ne!(&flipped, &snapshot);
        let rejected = check_texts(&flipped, COMMITTED_SCHEMA_JSON);
        prop_assert!(
            rejected.as_ref().err().is_some_and(|message| message.contains("does not match")),
            "flipped status must be rejected: {rejected:?}"
        );
    }
}
