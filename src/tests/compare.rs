use super::*;
use crate::parquet::read_table;

type Rows = (Vec<TableRow>, Vec<TableRow>, Vec<TableRow>);

fn recorded() -> Rows {
    let dir = format!(
        "{}/fixtures/bundles/so101-pinned",
        env!("CARGO_MANIFEST_DIR")
    );
    let read = |table| read_table(&format!("{dir}/{table}.parquet")).expect("recorded table");
    let mut conflicts = read("conflicts");
    conflicts.retain(|row| column(row, "conflict_id") != Some("menagerie-upstream-commit"));
    // Keep these compare-rendering tests independent of the committed
    // README, whose distinct commit roles are no longer a conflict.
    // Two synthetic derivation citations supply a valid unresolved group.
    for (step, sha) in [
        (1, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        (2, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
    ] {
        conflicts.push(vec![
            (
                "conflict_id".to_owned(),
                Some("menagerie-upstream-commit".to_owned()),
            ),
            (
                "subject".to_owned(),
                Some("upstream commit of synthetic asset MJCF".to_owned()),
            ),
            ("status".to_owned(), Some("unresolved".to_owned())),
            (
                "claim_value".to_owned(),
                Some(format!("{sha} (MJCF derivation step {step})")),
            ),
            (
                "claim_source_url".to_owned(),
                Some("https://example.org/asset/README.md".to_owned()),
            ),
            (
                "claim_evidence_kind".to_owned(),
                Some("stated_in_prose".to_owned()),
            ),
            ("resolution_rule".to_owned(), None),
            ("resolved_value".to_owned(), None),
            ("resolved_source_url".to_owned(), None),
        ]);
    }
    (read("nodes"), read("edges"), conflicts)
}

fn column<'a>(row: &'a TableRow, name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.as_deref())
}

fn set(row: &mut TableRow, name: &str, value: &str) {
    row.iter_mut()
        .find(|(key, _)| key == name)
        .expect("recorded column")
        .1 = Some(value.to_owned());
}

fn revise(row: &mut TableRow, old_sha: &str) -> (String, String) {
    let old = column(row, "asserting_source").expect("source").to_owned();
    let new = old.replace(old_sha, &"0".repeat(40));
    assert_ne!(old, new, "the recorded source must contain {old_sha}");
    set(row, "asserting_source", &new);
    (old, new)
}

#[test]
fn readable_asset_id_maps_numeric_manifest_indexes_to_repo_names() {
    let (nodes, _, _) = recorded();
    assert_eq!(
        readable_asset_id(&nodes, "arash2060/so101-generalist-pretrain-v1"),
        "arash2060/so101-generalist-pretrain-v1"
    );
    assert_eq!(
        readable_asset_id(&nodes, "youliangtan/so101-table-cleanup"),
        "youliangtan/so101-table-cleanup"
    );
    assert_eq!(
        readable_asset_id(&nodes, "robotstudio_so101"),
        "robotstudio_so101"
    );
    assert_eq!(
        readable_asset_id(&nodes, "DozenDucc/smolvla3"),
        "DozenDucc/smolvla3"
    );
}

// Synthetic by design: the recorded pinned rows are mutated in memory, never written.
fn changed(mutate: impl FnOnce(&mut Rows)) -> String {
    let old = recorded();
    let mut new = (old.0.clone(), old.1.clone(), old.2.clone());
    mutate(&mut new);
    let intents = compile_intents().expect("committed intents");
    let old = derive_rows(&old.0, &old.1, &old.2, &intents).expect("old derived rows");
    let new = derive_rows(&new.0, &new.1, &new.2, &intents).expect("new derived rows");
    render_compare("old", "new", "SO-101", &old, &new)
}

#[test]
fn multi_source_change_reports_only_new_and_old_sources() {
    let row = |source: &str| {
        vec![
            ("from".to_owned(), Some("from".to_owned())),
            ("to".to_owned(), Some("to".to_owned())),
            ("relation".to_owned(), Some("uses".to_owned())),
            ("asserting_source".to_owned(), Some(source.to_owned())),
            (
                "retrieved_at".to_owned(),
                Some("2026-12-01T10:38:30Z".to_owned()),
            ),
        ]
    };
    let old = vec![row("shared"), row("old-only")];
    let new = vec![row("shared"), row("new-only")];
    let (added, removed) = raw_edge_diff(&old, &new).expect("raw edge diff");
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].asserting_source, "new-only");
    assert_eq!(added[0].old_asserting_source, None);
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].asserting_source, "old-only");
    assert_eq!(removed[0].old_asserting_source, None);
}

#[test]
fn revision_change_prints_both_link_sources() {
    let mut urls = (String::new(), String::new());
    let out = changed(|new| {
        let edge = new
            .1
            .iter_mut()
            .find(|row| {
                column(row, "relation") == Some("uses")
                    && column(row, "from") == Some("arash2060/so101-generalist-pretrain-v1")
            })
            .expect("recorded link");
        urls = revise(edge, "d9fd943b692b8c10ad07017377f65162a9d3d661");
    });
    assert!(
        out.contains(
            "Revision-changed linked assets:\n  uses arash2060/so101-generalist-pretrain-v1",
        ),
        "{out}"
    );
    assert!(
        out.contains(&format!("    old asserting_source: {}\n", urls.0)),
        "{out}"
    );
    assert!(
        out.contains(&format!("    new asserting_source: {}\n", urls.1)),
        "{out}"
    );
}

#[test]
fn removed_link_is_reported() {
    let out = changed(|new| {
        new.1.retain(|row| {
            !(column(row, "relation") == Some("uses")
                && column(row, "from") == Some("arash2060/so101-generalist-pretrain-v1"))
        });
    });
    assert!(
        out.contains(
            "Removed linked assets:\n  uses arash2060/so101-generalist-pretrain-v1  arash2060/",
        ),
        "{out}"
    );
    assert!(out.contains("Added linked assets: none\n"), "{out}");
}

#[test]
fn model_source_change_prints_both_sources() {
    let mut urls = (String::new(), String::new());
    let out = changed(|new| {
        let edge = new
            .1
            .iter_mut()
            .find(|row| column(row, "relation") == Some("derived_from"))
            .expect("recorded derivation");
        urls = revise(edge, "cf30e8f10940fcc0dd63c40b0fa15db21f878b91");
    });
    assert!(
        out.contains("Revision-changed models:\n  DozenDucc/smolvla3"),
        "{out}"
    );
    assert!(
        out.contains(&format!("    old asserting_source: {}\n", urls.0)),
        "{out}"
    );
    assert!(
        out.contains(&format!("    new asserting_source: {}\n", urls.1)),
        "{out}"
    );
}

#[test]
fn copied_conflict_under_a_new_id_is_new() {
    let out = changed(|new| {
        let copied = new
            .2
            .iter()
            .filter(|row| column(row, "conflict_id") == Some("menagerie-upstream-commit"))
            .cloned()
            .map(|mut row| {
                set(&mut row, "conflict_id", "copied-conflict");
                row
            })
            .collect::<Vec<_>>();
        assert_eq!(copied.len(), 2);
        new.2.extend(copied);
    });
    assert!(
        out.contains("New unresolved conflicts:\n  [copied-conflict]"),
        "{out}"
    );
}

#[test]
fn conflict_only_in_old_rows_is_no_longer_recorded() {
    let out = changed(|new| {
        new.2
            .retain(|row| column(row, "conflict_id") != Some("menagerie-upstream-commit"));
    });
    assert!(
        out.contains("No longer recorded conflicts:\n  [menagerie-upstream-commit]"),
        "{out}"
    );
}

#[test]
fn unchanged_conflicts_are_persistent() {
    let out = changed(|_| {});
    assert!(
        out.contains("Persistent unresolved conflicts:\n  [menagerie-upstream-commit]"),
        "{out}"
    );
    assert!(
        !out.contains("[dataset-robot-type]"),
        "resolved conflict must not appear under unresolved conflicts:\n{out}"
    );
    assert!(out.contains("New unresolved conflicts: none\n"), "{out}");
    assert!(
        out.contains("No longer recorded conflicts: none\n"),
        "{out}"
    );
}

#[test]
fn edited_persistent_conflict_prints_old_claims() {
    let mut original = String::new();
    let out = changed(|new| {
        // Synthetic mutation: only the in-memory new rows are edited.
        let claim = new
            .2
            .iter_mut()
            .find(|row| column(row, "conflict_id") == Some("menagerie-upstream-commit"))
            .expect("recorded conflict claim");
        original = column(claim, "claim_value")
            .expect("recorded claim value")
            .to_owned();
        set(claim, "claim_value", "synthetic upstream commit");
    });
    assert!(
        out.contains("Persistent unresolved conflicts:\n  [menagerie-upstream-commit]"),
        "{out}"
    );
    assert!(
        out.contains("    claim: synthetic upstream commit\n"),
        "{out}"
    );
    assert!(
        out.contains("    claims changed since the old bundle; old claims:\n"),
        "{out}"
    );
    assert!(
        out.contains(&format!("      old claim: {original}\n")),
        "{out}"
    );
    assert_eq!(
        out.matches("claims changed since the old bundle").count(),
        1,
        "{out}"
    );
}

#[test]
fn removed_persistent_conflict_claim_is_reported() {
    let out = changed(|new| {
        // Synthetic mutation: only the in-memory new rows are edited.
        let index = new
            .2
            .iter()
            .position(|row| column(row, "conflict_id") == Some("menagerie-upstream-commit"))
            .expect("recorded conflict claim");
        new.2.remove(index);
    });
    assert_eq!(
        out.matches("claims changed since the old bundle").count(),
        1,
        "{out}"
    );
}
