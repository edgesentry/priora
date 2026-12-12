use super::*;
use crate::json::Parser;

const LATCHBENCH: &str = "IsaacLab-Arena aa36f19 (Isaac Lab submodule bb0c8e1 , Isaac Sim 6.1.0.0) and isaaclab-so101 12a3ecc";

fn text(raw: &str) -> VersionText {
    VersionText::parse(raw).expect("non-empty")
}

fn row(pairs: &[(&str, &str)]) -> TableRow {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), Some((*value).to_owned())))
        .collect()
}

fn runtime(json: &str) -> Result<Option<Runtime>, String> {
    let doc = Parser::new(json).parse().expect("test JSON parses");
    read_runtime(&doc, "test.json")
}

fn no_aliases() -> BTreeMap<VersionText, VersionText> {
    BTreeMap::new()
}

#[test]
fn exact_string_equality_is_matched_with_its_source() {
    let verdict = compare_stored(
        &text("v3.0"),
        Some("v3.0"),
        Some("https://s"),
        &no_aliases(),
    );
    assert_eq!(verdict.status(), MatchStatus::Matched);
    assert_eq!(
        verdict,
        Verdict::Exact {
            public: text("v3.0"),
            source: "https://s".to_owned()
        }
    );
}

#[test]
fn a_different_string_is_mismatched_never_partially_matched() {
    for (local, public) in [
        ("v3.0", "v2.1"),
        ("v3", "v3.0"),
        ("V3.0", "v3.0"),
        ("v3.0 ", "v3.0"),
        ("Isaac Sim 6.1.0.0", LATCHBENCH),
        ("6.1.0.0", LATCHBENCH),
    ] {
        let verdict = compare_stored(&text(local), Some(public), Some("https://s"), &no_aliases());
        assert_eq!(
            verdict.status(),
            MatchStatus::Mismatched,
            "{local} vs {public}"
        );
    }
}

#[test]
fn an_explicit_alias_matches_only_from_local_to_public() {
    let mut aliases = BTreeMap::new();
    aliases.insert(text("rj45-env"), text(LATCHBENCH));
    let forward = compare_stored(
        &text("rj45-env"),
        Some(LATCHBENCH),
        Some("https://s"),
        &aliases,
    );
    assert!(matches!(forward, Verdict::Alias { .. }), "{forward:?}");
    // The alias is not applied backwards: a local string equal to an alias
    // target compares as itself.
    let mut reverse = BTreeMap::new();
    reverse.insert(text(LATCHBENCH), text("rj45-env"));
    let backward = compare_stored(
        &text("rj45-env"),
        Some(LATCHBENCH),
        Some("https://s"),
        &reverse,
    );
    assert_eq!(backward.status(), MatchStatus::Mismatched);
    // An alias to a different public string does not match.
    let mut other = BTreeMap::new();
    other.insert(text("rj45-env"), text("something else"));
    let wrong = compare_stored(
        &text("rj45-env"),
        Some(LATCHBENCH),
        Some("https://s"),
        &other,
    );
    assert_eq!(wrong.status(), MatchStatus::Mismatched);
}

#[test]
fn a_missing_or_unsourced_public_value_is_unconfirmed() {
    let missing = compare_stored(&text("v3.0"), None, Some("https://s"), &no_aliases());
    assert_eq!(missing, Verdict::PublicMissing);
    assert_eq!(missing.status(), MatchStatus::Unconfirmed);
    assert_eq!(missing.source(), None);
    let empty = compare_stored(&text("v3.0"), Some(""), Some("https://s"), &no_aliases());
    assert_eq!(empty, Verdict::PublicMissing);
    let unsourced = compare_stored(&text("v3.0"), Some("v3.0"), None, &no_aliases());
    assert_eq!(unsourced.status(), MatchStatus::Unconfirmed);
    assert_eq!(unsourced.source(), None);
    assert_eq!(unsourced.public(), Some(&text("v3.0")));
}

#[test]
fn read_runtime_sorts_premises_and_keeps_raw_strings() {
    let parsed = runtime(r#"{"runtime":{"zeta":"1","environment_version":" raw  text ","codebase_version":"v3.0","aliases":{"a":"b"}}}"#)
        .expect("valid")
        .expect("present");
    let stored: Vec<_> = parsed
        .stored
        .iter()
        .map(|(p, v)| (p.property(), v.as_str()))
        .collect();
    assert_eq!(
        stored,
        vec![
            ("codebase_version", "v3.0"),
            ("environment_version", " raw  text ")
        ]
    );
    assert_eq!(parsed.unasserted.keys().collect::<Vec<_>>(), vec!["zeta"]);
    assert_eq!(parsed.aliases.get(&text("a")), Some(&text("b")));
    assert!(runtime(r#"{"pin":{}}"#).expect("valid").is_none());
}

#[test]
fn read_runtime_rejects_wrong_types_and_empty_strings() {
    for bad in [
        r#"{"runtime":[]}"#,
        r#"{"runtime":"v3.0"}"#,
        r#"{"runtime":{}}"#,
        r#"{"runtime":{"codebase_version":3}}"#,
        r#"{"runtime":{"codebase_version":""}}"#,
        r#"{"runtime":{"codebase_version":["v3.0"]}}"#,
        r#"{"runtime":{"codebase_version":"v3.0","aliases":[]}}"#,
        r#"{"runtime":{"codebase_version":"v3.0","aliases":{"a":1}}}"#,
        r#"{"runtime":{"codebase_version":"v3.0","aliases":{"a":""}}}"#,
        r#"{"runtime":{"codebase_version":"v3.0","aliases":{"":"b"}}}"#,
        r#"{"runtime":{"aliases":{"a":"b"}}}"#,
    ] {
        let error = runtime(bad).expect_err(bad);
        assert!(
            error.starts_with("error: overlay 'test.json'"),
            "{bad}: {error}"
        );
    }
}

fn nodes() -> Vec<TableRow> {
    vec![
        row(&[
            ("id", "ds/b"),
            ("kind", "Dataset"),
            ("codebase_version", "v2.1"),
            ("info_json_url", "https://hf/b/info.json"),
        ]),
        row(&[
            ("id", "ds/a"),
            ("kind", "Dataset"),
            ("codebase_version", "v3.0"),
            ("info_json_url", "https://hf/a/info.json"),
        ]),
        row(&[
            ("id", "ds/pinned"),
            ("kind", "Dataset"),
            ("info_json_url", "https://hf/p/info.json"),
        ]),
        row(&[
            ("id", "ds/unversioned"),
            ("kind", "Dataset"),
            ("info_json_url", "https://hf/u/info.json"),
        ]),
        row(&[
            ("id", "eval/x"),
            ("kind", "SimulationEvaluation"),
            ("environment_version", LATCHBENCH),
            ("source_url", "https://gh/x"),
        ]),
        row(&[
            ("id", "asset/s"),
            ("kind", "SimulationAsset"),
            ("source_url", "https://gh/s"),
        ]),
    ]
}

#[test]
fn rows_cover_every_comparable_node_and_the_pinned_dataset_in_sorted_order() {
    let parsed = runtime(r#"{"runtime":{"codebase_version":"v3.0","environment_version":"Isaac Sim 6.1.0.0","isaac_sim":"6.1.0.0"}}"#)
        .expect("valid")
        .expect("present");
    let rows = runtime_rows(&nodes(), &[], &parsed, "ds/pinned");
    let summary: Vec<_> = rows
        .iter()
        .map(|r| (r.node_id.as_str(), r.premise.as_str(), r.verdict.status()))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("ds/a", "codebase_version", MatchStatus::Matched),
            ("ds/a", "isaac_sim", MatchStatus::Unconfirmed),
            ("ds/b", "codebase_version", MatchStatus::Mismatched),
            ("ds/b", "isaac_sim", MatchStatus::Unconfirmed),
            ("ds/pinned", "codebase_version", MatchStatus::Unconfirmed),
            ("ds/pinned", "isaac_sim", MatchStatus::Unconfirmed),
            ("eval/x", "environment_version", MatchStatus::Mismatched),
            ("eval/x", "isaac_sim", MatchStatus::Unconfirmed),
        ]
    );
    // A bare component is never matched against the whole stored string,
    // and a key no public property stores never carries a source.
    assert!(rows
        .iter()
        .filter(|r| r.premise == "isaac_sim")
        .all(|r| r.verdict == Verdict::NotStored && r.verdict.source().is_none()));
    let pinned = &rows[4];
    assert_eq!(pinned.verdict, Verdict::PublicMissing);
    let rendered = render_runtime_section(&rows, "o");
    assert!(rendered.contains("  Dataset ds/pinned\n    summary: matched=0 mismatched=0 unconfirmed=2\n    codebase_version: unconfirmed\n      local: v3.0\n      reason: no public source asserts codebase_version for ds/pinned\n      overlay: local:o\n"), "{rendered}");
}

#[test]
fn unresolved_conflicts_stay_visible_without_changing_a_status() {
    let conflict_rows = vec![
        row(&[
            ("conflict_id", "c1"),
            ("subject", "robot of ds/a"),
            ("status", "unresolved"),
            ("claim_value", "SO-101"),
            ("claim_source_url", "https://hf/a/info.json"),
        ]),
        row(&[
            ("conflict_id", "c1"),
            ("subject", "robot of ds/a"),
            ("status", "unresolved"),
            ("claim_value", "SO-100"),
            ("claim_source_url", "https://hf/a/README.md"),
        ]),
        row(&[
            ("conflict_id", "c2"),
            ("subject", "robot of ds/b"),
            ("status", "resolved"),
            ("claim_value", "SO-101"),
            ("claim_source_url", "https://hf/b/info.json"),
        ]),
    ];
    let groups = crate::ask_search::conflict_groups(&conflict_rows).expect("groups");
    let parsed = runtime(r#"{"runtime":{"codebase_version":"v3.0"}}"#)
        .expect("valid")
        .expect("present");
    let rows = runtime_rows(&nodes(), &groups, &parsed, "none");
    let a = rows.iter().find(|r| r.node_id == "ds/a").expect("ds/a row");
    assert_eq!(a.unresolved_conflict_ids, vec!["c1".to_owned()]);
    assert_eq!(a.verdict.status(), MatchStatus::Matched);
    let b = rows.iter().find(|r| r.node_id == "ds/b").expect("ds/b row");
    assert!(b.unresolved_conflict_ids.is_empty());
    let rendered = render_runtime_section(&rows, "o");
    assert!(rendered.contains("  Dataset ds/a\n    summary: matched=1 mismatched=0 unconfirmed=0\n    unresolved_conflict: c1\n"), "{rendered}");
    let json = render_runtime_json(
        &ReportHeader {
            snapshot_id: "s",
            robot_id: "R",
            overlay_id: "o",
        },
        &rows,
    )
    .expect("json");
    assert!(
        json.contains("\"unresolved_conflict_ids\": [\n        \"c1\"\n      ]"),
        "{json}"
    );
}

#[test]
fn an_overlay_with_only_unmatched_kinds_prints_an_empty_section() {
    let parsed = runtime(r#"{"runtime":{"environment_version":"x"}}"#)
        .expect("valid")
        .expect("present");
    let only_datasets: Vec<TableRow> = nodes()
        .into_iter()
        .filter(|r| column(r, "kind") == Some("Dataset"))
        .collect();
    let rows = runtime_rows(&only_datasets, &[], &parsed, "none");
    assert!(rows.is_empty());
    assert!(render_runtime_section(&rows, "o")
        .ends_with("  no node in this bundle stores a runtime property the overlay states\n"));
}
