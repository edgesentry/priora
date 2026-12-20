// Deterministic property tests for bundle validation boundaries (issue #184).

use std::sync::OnceLock;

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed};

use super::proptest_support::config as support_config;
use crate::bundle::{load_bundle, validate_bundle_rows};
use crate::conflict::{evaluate_conflict, ClaimEvidenceKind, ConflictClaim, ConflictStatus};
use crate::parquet::TableRow;

type Rows = (Vec<TableRow>, Vec<TableRow>, Vec<TableRow>);

fn config() -> Config {
    Config {
        cases: 96,
        rng_seed: RngSeed::Fixed(184),
        ..support_config()
    }
}

fn fixture_rows() -> &'static Rows {
    static ROWS: OnceLock<Rows> = OnceLock::new();
    ROWS.get_or_init(|| {
        let dir = format!(
            "{}/fixtures/bundles/so101-pinned",
            env!("CARGO_MANIFEST_DIR")
        );
        let bundle = load_bundle(&dir).expect("recorded so101-pinned bundle");
        let rows = (bundle.nodes, bundle.edges, bundle.conflicts);
        let violations = validate_bundle_rows(&rows.0, &rows.1, &rows.2);
        assert!(
            violations.is_empty(),
            "baseline fixture must be valid: {violations:?}"
        );
        rows
    })
}

fn column_text<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
}

fn set(row: &mut TableRow, column: &str, value: &str) {
    row.iter_mut()
        .find(|(key, _)| key == column)
        .unwrap_or_else(|| panic!("recorded column '{column}'"))
        .1 = Some(value.to_owned());
}

fn target_key(conflicts: &[TableRow]) -> (String, String) {
    let first = conflicts.first().expect("fixture conflict row");
    (
        column_text(first, "conflict_id")
            .expect("fixture conflict_id")
            .to_owned(),
        column_text(first, "subject")
            .expect("fixture subject")
            .to_owned(),
    )
}

fn mutate_conflict_group(
    conflicts: &mut [TableRow],
    key: &(String, String),
    column: &str,
    value: &str,
) {
    let mut changed = 0;
    for row in conflicts {
        if column_text(row, "conflict_id") == Some(key.0.as_str())
            && column_text(row, "subject") == Some(key.1.as_str())
        {
            set(row, column, value);
            changed += 1;
        }
    }
    assert!(changed > 0, "target conflict group must exist");
}

fn group_claims(conflicts: &[TableRow], key: &(String, String)) -> Vec<ConflictClaim> {
    conflicts
        .iter()
        .filter(|row| {
            column_text(row, "conflict_id") == Some(key.0.as_str())
                && column_text(row, "subject") == Some(key.1.as_str())
        })
        .map(|row| ConflictClaim {
            value: column_text(row, "claim_value")
                .expect("fixture claim value")
                .to_owned(),
            source_url: column_text(row, "claim_source_url")
                .expect("fixture claim source")
                .to_owned(),
            evidence_kind: ClaimEvidenceKind::parse(
                column_text(row, "claim_evidence_kind").expect("fixture evidence kind"),
            )
            .expect("valid fixture evidence kind"),
        })
        .collect()
}

fn assert_baseline_is_clean(rows: &Rows) {
    let violations = validate_bundle_rows(&rows.0, &rows.1, &rows.2);
    assert!(
        violations.is_empty(),
        "unchanged baseline must stay valid: {violations:?}"
    );
}

fn arb_suffix() -> impl Strategy<Value = String> {
    vec(any::<char>(), 0..12).prop_map(|chars| chars.into_iter().collect())
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn bundle_tampered_conflict_status_is_rejected(choice in 0usize..4) {
        let baseline = fixture_rows();
        let mut rows = baseline.clone();
        assert_baseline_is_clean(&rows);
        let key = target_key(&rows.2);
        let expected = evaluate_conflict(&group_claims(&rows.2, &key));
        let options = if expected.status == ConflictStatus::Resolved {
            ["unresolved", "invented", "", "RESOLVED"]
        } else {
            ["resolved", "invented", "", "UNRESOLVED"]
        };
        let tampered = options[choice];
        prop_assert_ne!(tampered, expected.status.as_str());
        mutate_conflict_group(&mut rows.2, &key, "status", tampered);
        let violations = validate_bundle_rows(&rows.0, &rows.1, &rows.2);
        prop_assert!(
            !violations.is_empty(),
            "tampered status '{tampered}' must produce a violation"
        );
    }

    #[test]
    fn bundle_tampered_resolution_is_rejected(
        field in 0usize..3,
        suffix in "[a-z0-9]{0,10}",
    ) {
        let baseline = fixture_rows();
        let mut rows = baseline.clone();
        assert_baseline_is_clean(&rows);
        let key = target_key(&rows.2);
        let expected = evaluate_conflict(&group_claims(&rows.2, &key));
        let columns = ["resolution_rule", "resolved_value", "resolved_source_url"];
        let expected_values = [
            expected.resolution_rule.map(str::to_owned),
            expected.resolved_value.clone(),
            expected.resolved_source_url.clone(),
        ];
        let replacement = match expected_values[field].as_deref() {
            Some(base) => format!("{base}#tampered-{suffix}"),
            None => format!("tampered-{suffix}"),
        };
        mutate_conflict_group(&mut rows.2, &key, columns[field], &replacement);
        let violations = validate_bundle_rows(&rows.0, &rows.1, &rows.2);
        prop_assert!(
            !violations.is_empty(),
            "tampered '{}' must produce a violation",
            columns[field]
        );
    }

    #[test]
    fn bundle_local_prefix_is_rejected(
        placement in 0usize..4,
        suffix in arb_suffix(),
    ) {
        let baseline = fixture_rows();
        let mut rows = baseline.clone();
        assert_baseline_is_clean(&rows);
        let local = format!("local:{suffix}");
        match placement {
            0 => set(&mut rows.0[0], "id", &local),
            1 => set(&mut rows.1[0], "from", &local),
            2 => set(&mut rows.1[0], "to", &local),
            _ => set(&mut rows.2[0], "conflict_id", &local),
        }
        let violations = validate_bundle_rows(&rows.0, &rows.1, &rows.2);
        prop_assert!(
            violations
                .iter()
                .any(|message| message.contains("forbidden local overlay prefix")),
            "placement {placement} must report the forbidden local: prefix in {violations:?}"
        );
    }
}
