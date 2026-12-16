use std::collections::{BTreeMap, BTreeSet};

use crate::ask::{
    compile_intents, load_graph, pinned_robot_id, run_intents, CompiledIntent, LinkRow, ModelRow,
};
use crate::ask_search::{column, conflict_groups, ConflictGroup};
use crate::bundle::Bundle;
use crate::conflict::{evaluate_conflict, ClaimEvidenceKind, ConflictClaim};
use crate::diff_summary::{DiffClaim, DiffConflict, DiffEdge, DiffSummary};
use crate::parquet::TableRow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompareFormat {
    Text,
    Json,
}

struct DerivedRows {
    links: Vec<LinkRow>,
    models: Vec<ModelRow>,
    conflicts: Vec<ConflictGroup>,
}

fn derive_rows(
    nodes: &[TableRow],
    edges: &[TableRow],
    conflicts: &[TableRow],
    intents: &[CompiledIntent],
) -> Result<DerivedRows, String> {
    let mut graph = load_graph(nodes, edges)?;
    let (links, models) = run_intents(&mut graph, intents)?;
    Ok(DerivedRows {
        links,
        models,
        conflicts: conflict_groups(conflicts)?,
    })
}

pub(crate) type Key = (String, String);

struct Item {
    label: String,
    sources: BTreeSet<String>,
}

type Items = BTreeMap<Key, Item>;

fn insert(items: &mut Items, key: Key, label: &str, source: &str) {
    items
        .entry(key)
        .or_insert_with(|| Item {
            label: label.to_owned(),
            sources: BTreeSet::new(),
        })
        .sources
        .insert(source.to_owned());
}

fn link_items(rows: &[LinkRow]) -> Items {
    let mut items = Items::new();
    for (relation, id, label, source) in rows {
        insert(&mut items, (relation.clone(), id.clone()), label, source);
    }
    items
}

fn model_items(rows: &[ModelRow]) -> Items {
    let mut items = Items::new();
    for (model, label, dataset, source) in rows {
        insert(&mut items, (model.clone(), dataset.clone()), label, source);
    }
    items
}

fn push_sources(out: &mut String, sources: &BTreeSet<String>, prefix: &str) {
    for source in sources {
        out.push_str(&format!("    {prefix}: {source}\n"));
    }
}

fn item_entry(key: &Key, item: &Item, model: bool, old: Option<&Item>) -> String {
    let name = if model {
        key.0.clone()
    } else {
        format!("{} {}", key.0, key.1)
    };
    let mut out = if item.label.is_empty() {
        format!("  {name}\n")
    } else {
        format!("  {name}  {}\n", item.label)
    };
    if model {
        out.push_str(&format!("    derived_from: {}\n", key.1));
    }
    if let Some(old) = old {
        push_sources(&mut out, &old.sources, "old asserting_source");
        push_sources(&mut out, &item.sources, "new asserting_source");
    } else {
        push_sources(&mut out, &item.sources, "asserting_source");
    }
    out
}

// A changed key keeps its new label but prints both complete source sets.
fn diff_items(old: &Items, new: &Items, model: bool) -> [Vec<String>; 3] {
    let mut added = Vec::new();
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    for (key, item) in new {
        match old.get(key) {
            None => added.push(item_entry(key, item, model, None)),
            Some(previous) if previous.sources != item.sources => {
                changed.push(item_entry(key, item, model, Some(previous)))
            }
            _ => {}
        }
    }
    for (key, item) in old {
        if !new.contains_key(key) {
            removed.push(item_entry(key, item, model, None));
        }
    }
    [added, changed, removed]
}

type Conflicts = BTreeMap<Key, Vec<(String, String)>>;

fn conflict_items(groups: &[ConflictGroup]) -> Conflicts {
    let mut items = Conflicts::new();
    for group in groups {
        if group.status != "unresolved" {
            continue;
        }
        let mut claims = group.claim_pairs();
        claims.sort();
        items.insert((group.id.clone(), group.subject.clone()), claims);
    }
    items
}

type EdgeKey = (String, String, String);
type RawEdges = BTreeMap<EdgeKey, BTreeSet<String>>;

fn raw_edges(rows: &[TableRow]) -> Result<RawEdges, String> {
    let mut edges = RawEdges::new();
    for (index, row) in rows.iter().enumerate() {
        let required = |name| {
            column(row, name)
                .ok_or_else(|| format!("error: edge row {} has no non-null '{name}'", index + 1))
        };
        let key = (
            required("from")?.to_owned(),
            required("to")?.to_owned(),
            required("relation")?.to_owned(),
        );
        edges
            .entry(key)
            .or_default()
            .insert(required("asserting_source")?.to_owned());
    }
    Ok(edges)
}

fn edge_diff(key: &EdgeKey, source: &str, old_source: Option<String>) -> DiffEdge {
    DiffEdge {
        from: key.0.clone(),
        to: key.1.clone(),
        relation: key.2.clone(),
        asserting_source: source.to_owned(),
        old_asserting_source: old_source,
    }
}

fn raw_edge_diff(
    old: &[TableRow],
    new: &[TableRow],
) -> Result<(Vec<DiffEdge>, Vec<DiffEdge>), String> {
    let old = raw_edges(old)?;
    let new = raw_edges(new)?;
    let mut added = Vec::new();
    let mut removed = Vec::new();

    for (key, new_sources) in &new {
        let Some(old_sources) = old.get(key) else {
            added.extend(
                new_sources
                    .iter()
                    .map(|source| edge_diff(key, source, None)),
            );
            continue;
        };
        if old_sources == new_sources {
            continue;
        }
        if old_sources.len() == 1 && new_sources.len() == 1 {
            let old_source = old_sources.iter().next().expect("one old source");
            let new_source = new_sources.iter().next().expect("one new source");
            added.push(edge_diff(key, new_source, Some(old_source.clone())));
            continue;
        }
        added.extend(
            new_sources
                .difference(old_sources)
                .map(|source| edge_diff(key, source, None)),
        );
        removed.extend(
            old_sources
                .difference(new_sources)
                .map(|source| edge_diff(key, source, None)),
        );
    }
    for (key, old_sources) in &old {
        if !new.contains_key(key) {
            removed.extend(
                old_sources
                    .iter()
                    .map(|source| edge_diff(key, source, None)),
            );
        }
    }
    Ok((added, removed))
}

type ClaimFingerprint = (String, String, Option<String>);

struct ConflictVersion {
    status: String,
    claims: Vec<ClaimFingerprint>,
    summary: DiffConflict,
}

fn unresolved_conflicts(
    groups: &[ConflictGroup],
) -> Result<BTreeMap<Key, ConflictVersion>, String> {
    let mut conflicts = BTreeMap::new();
    for group in groups {
        let mut evaluated_claims = Vec::with_capacity(group.claims.len());
        for claim in &group.claims {
            let raw_kind = claim.evidence_kind.as_deref().ok_or_else(|| {
                format!(
                    "error: conflict '{}' has a claim without claim_evidence_kind",
                    group.id
                )
            })?;
            let evidence_kind = ClaimEvidenceKind::parse(raw_kind).ok_or_else(|| {
                format!(
                    "error: conflict '{}' has unknown claim_evidence_kind '{raw_kind}'",
                    group.id
                )
            })?;
            evaluated_claims.push(ConflictClaim {
                value: claim.value.clone(),
                source_url: claim.source_url.clone(),
                evidence_kind,
            });
        }
        if evaluate_conflict(&evaluated_claims).status != "unresolved" {
            continue;
        }

        let mut claims: Vec<ClaimFingerprint> = group
            .claims
            .iter()
            .map(|claim| {
                (
                    claim.value.clone(),
                    claim.source_url.clone(),
                    claim.evidence_kind.clone(),
                )
            })
            .collect();
        claims.sort();
        let summary = DiffConflict {
            id: group.id.clone(),
            subject: group.subject.clone(),
            claims: claims
                .iter()
                .map(|(value, source, _)| DiffClaim {
                    value: value.clone(),
                    asserting_source: source.clone(),
                })
                .collect(),
        };
        conflicts.insert(
            (group.id.clone(), group.subject.clone()),
            ConflictVersion {
                status: group.status.clone(),
                claims,
                summary,
            },
        );
    }
    Ok(conflicts)
}

fn render_json_compare(old: &Bundle, new: &Bundle) -> Result<String, String> {
    let (added_edges, removed_edges) = raw_edge_diff(&old.edges, &new.edges)?;
    let old_conflicts = unresolved_conflicts(&conflict_groups(&old.conflicts)?)?;
    let new_conflicts = unresolved_conflicts(&conflict_groups(&new.conflicts)?)?;
    let mut changed_conflicts = Vec::new();
    for (key, version) in new_conflicts {
        let changed = match old_conflicts.get(&key) {
            None => true,
            Some(previous) => {
                previous.status != version.status || previous.claims != version.claims
            }
        };
        if changed {
            changed_conflicts.push(version.summary);
        }
    }
    let summary = DiffSummary {
        added_edges,
        removed_edges,
        new_or_changed_conflicts: changed_conflicts,
    };
    Ok(format!("{}\n", summary.to_json_string()?))
}

pub(crate) fn link_row_entry(relation: &str, id: &str, label: &str, source: &str) -> String {
    let key = (relation.to_owned(), id.to_owned());
    let item = Item {
        label: label.to_owned(),
        sources: std::iter::once(source.to_owned()).collect(),
    };
    item_entry(&key, &item, false, None)
}

pub(crate) fn model_row_entry(model: &str, label: &str, dataset: &str, source: &str) -> String {
    let key = (model.to_owned(), dataset.to_owned());
    let item = Item {
        label: label.to_owned(),
        sources: std::iter::once(source.to_owned()).collect(),
    };
    item_entry(&key, &item, true, None)
}

fn huggingface_repo_name(source_url: &str) -> Option<String> {
    let rest = source_url.strip_prefix("https://huggingface.co/")?;
    let rest = rest.strip_prefix("datasets/").unwrap_or(rest);
    let mut parts = rest.split('/');
    let owner = parts.next().filter(|part| !part.is_empty())?;
    let repo = parts.next().filter(|part| !part.is_empty())?;
    Some(format!("{owner}/{repo}"))
}

fn github_tree_repo_name(source_url: &str) -> Option<String> {
    let rest = source_url.strip_prefix("https://github.com/")?;
    let repo = rest.split('/').take(2).collect::<Vec<_>>().join("/");
    repo.contains('/').then_some(repo)
}

fn readable_id_from_label(label: &str) -> Option<String> {
    label
        .strip_suffix(" dataset")
        .or_else(|| label.strip_suffix(" model"))
        .filter(|name| name.contains('/'))
        .map(str::to_owned)
}

// The stable repo-style id a node row names in source metadata when the graph
// stores a numeric manifest index (pinned rebuild) rather than owner/name.
pub(crate) fn readable_asset_id(nodes: &[TableRow], internal_id: &str) -> String {
    if internal_id.starts_with("local:") || internal_id.contains('/') {
        return internal_id.to_owned();
    }
    if !internal_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return internal_id.to_owned();
    }
    let Some(row) = nodes
        .iter()
        .find(|row| column(row, "id") == Some(internal_id))
    else {
        return internal_id.to_owned();
    };
    if let Some(url) = column(row, "source_url") {
        if let Some(name) = huggingface_repo_name(url).or_else(|| github_tree_repo_name(url)) {
            return name;
        }
    }
    column(row, "label")
        .and_then(readable_id_from_label)
        .unwrap_or_else(|| internal_id.to_owned())
}

pub(crate) fn preflight_link_row_entry(
    nodes: &[TableRow],
    relation: &str,
    id: &str,
    label: &str,
    source: &str,
) -> String {
    link_row_entry(relation, &readable_asset_id(nodes, id), label, source)
}

pub(crate) fn preflight_model_row_entry(
    nodes: &[TableRow],
    model: &str,
    label: &str,
    dataset: &str,
    source: &str,
) -> String {
    model_row_entry(model, label, &readable_asset_id(nodes, dataset), source)
}

pub(crate) fn conflict_entry(key: &Key, claims: &[(String, String)]) -> String {
    let mut out = format!("  [{}] {}\n", key.0, key.1);
    for (value, source) in claims {
        out.push_str(&format!("    claim: {value}\n      source_url: {source}\n"));
    }
    out
}

fn diff_conflicts(old: &Conflicts, new: &Conflicts) -> [Vec<String>; 3] {
    let mut introduced = Vec::new();
    let mut persistent = Vec::new();
    let mut gone = Vec::new();
    for (key, claims) in new {
        if let Some(old_claims) = old.get(key) {
            let mut entry = conflict_entry(key, claims);
            if old_claims != claims {
                entry.push_str("    claims changed since the old bundle; old claims:\n");
                for (value, source) in old_claims {
                    entry.push_str(&format!(
                        "      old claim: {value}\n        source_url: {source}\n"
                    ));
                }
            }
            persistent.push(entry);
        } else {
            introduced.push(conflict_entry(key, claims));
        }
    }
    for (key, claims) in old {
        if !new.contains_key(key) {
            gone.push(conflict_entry(key, claims));
        }
    }
    [introduced, persistent, gone]
}

pub(crate) fn section(out: &mut String, heading: &str, entries: &[String]) {
    if entries.is_empty() {
        out.push_str(&format!("{heading}: none\n"));
        return;
    }
    out.push_str(&format!("{heading}:\n"));
    for entry in entries {
        out.push_str(entry);
    }
}

fn render_compare(
    old_id: &str,
    new_id: &str,
    robot_id: &str,
    old: &DerivedRows,
    new: &DerivedRows,
) -> String {
    let old_links = link_items(&old.links);
    let new_links = link_items(&new.links);
    let old_models = model_items(&old.models);
    let new_models = model_items(&new.models);
    let old_conflicts = conflict_items(&old.conflicts);
    let new_conflicts = conflict_items(&new.conflicts);
    let [links_added, links_changed, links_removed] = diff_items(&old_links, &new_links, false);
    let [models_added, models_changed, models_removed] = diff_items(&old_models, &new_models, true);
    let [conflicts_new, conflicts_persistent, conflicts_gone] =
        diff_conflicts(&old_conflicts, &new_conflicts);

    let mut out =
        format!("Compare {old_id} -> {new_id} for {robot_id} (Ontographia intents on Relate)\n");
    section(&mut out, "Added linked assets", &links_added);
    section(&mut out, "Revision-changed linked assets", &links_changed);
    section(&mut out, "Removed linked assets", &links_removed);
    section(&mut out, "Added models", &models_added);
    section(&mut out, "Revision-changed models", &models_changed);
    section(&mut out, "Removed models", &models_removed);
    section(&mut out, "New unresolved conflicts", &conflicts_new);
    section(
        &mut out,
        "Persistent unresolved conflicts",
        &conflicts_persistent,
    );
    section(&mut out, "No longer recorded conflicts", &conflicts_gone);
    out
}

pub(crate) fn compare_loaded_bundles(
    old: &Bundle,
    new: &Bundle,
    format: CompareFormat,
) -> Result<String, String> {
    if format == CompareFormat::Json {
        return render_json_compare(old, new);
    }
    let intents = compile_intents()?;
    let robot_id = pinned_robot_id(&intents)?;
    let old_rows = derive_rows(&old.nodes, &old.edges, &old.conflicts, &intents)?;
    let new_rows = derive_rows(&new.nodes, &new.edges, &new.conflicts, &intents)?;
    Ok(render_compare(
        &old.snapshot_id,
        &new.snapshot_id,
        &robot_id,
        &old_rows,
        &new_rows,
    ))
}

#[cfg(test)]
mod tests {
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
}
