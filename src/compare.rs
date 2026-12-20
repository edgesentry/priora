use std::collections::{BTreeMap, BTreeSet};

use crate::ask::{
    compile_intents, load_graph, pinned_robot_id, run_intents, CompiledIntent, LinkRow, ModelRow,
};
use crate::ask_search::{column, conflict_groups, ConflictGroup};
use crate::bundle::Bundle;
use crate::conflict::{evaluate_conflict, ClaimEvidenceKind, ConflictClaim, ConflictStatus};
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
        if group.status != ConflictStatus::Unresolved {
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

type ClaimFingerprint = (String, String, Option<ClaimEvidenceKind>);

struct ConflictVersion {
    status: ConflictStatus,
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
            let evidence_kind = claim.evidence_kind.ok_or_else(|| {
                format!(
                    "error: conflict '{}' has a claim without claim_evidence_kind",
                    group.id
                )
            })?;
            evaluated_claims.push(ConflictClaim {
                value: claim.value.clone(),
                source_url: claim.source_url.clone(),
                evidence_kind,
            });
        }
        if evaluate_conflict(&evaluated_claims).status != ConflictStatus::Unresolved {
            continue;
        }

        let mut claims: Vec<ClaimFingerprint> = group
            .claims
            .iter()
            .map(|claim| {
                (
                    claim.value.clone(),
                    claim.source_url.clone(),
                    claim.evidence_kind,
                )
            })
            .collect();
        claims.sort_by(|left, right| {
            (
                left.0.as_str(),
                left.1.as_str(),
                left.2.map(ClaimEvidenceKind::as_str),
            )
                .cmp(&(
                    right.0.as_str(),
                    right.1.as_str(),
                    right.2.map(ClaimEvidenceKind::as_str),
                ))
        });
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
                status: group.status,
                claims,
                summary,
            },
        );
    }
    Ok(conflicts)
}

pub(crate) fn changed_unresolved_conflicts(
    old_groups: &[ConflictGroup],
    new_groups: &[ConflictGroup],
) -> Result<Vec<DiffConflict>, String> {
    let old_conflicts = unresolved_conflicts(old_groups)?;
    let new_conflicts = unresolved_conflicts(new_groups)?;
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
    Ok(changed_conflicts)
}

fn render_json_compare(old: &Bundle, new: &Bundle) -> Result<String, String> {
    let (added_edges, removed_edges) = raw_edge_diff(&old.edges, &new.edges)?;
    let changed_conflicts = changed_unresolved_conflicts(
        &conflict_groups(&old.conflicts)?,
        &conflict_groups(&new.conflicts)?,
    )?;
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
#[path = "tests/compare.rs"]
mod tests;
