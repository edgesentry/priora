use std::collections::{BTreeMap, BTreeSet};

use relate::{Connection, Value};

use crate::ask::{
    compile_intents_for_robot, load_graph, pinned_robot_id, relate_value, render_links_and_models,
    render_unresolved_conflicts, run_intents, LinkRow,
};
use crate::embedded::{
    committed_intent_json, committed_intent_path_label, load_committed_ontology,
};
use crate::intent_compile::bind_intent_robot_id;
use crate::parquet::{read_edge_table, read_table, row_text, TableRow};
use crate::robot_profile::{any_robot_named, matches_robot_name, DEFAULT_ROBOT_ID};
use crate::skipped::{read_skipped_table, render_skipped_section, SkippedCandidate};
use crate::traverse::cypher_ident;

// ---- ask-search: the widened questions on the recorded tables ----
//
// `ask-search` is the no-network half of `live-search`: it reads a Parquet
// directory's three tables, loads nodes and edges into an in-memory Relate
// graph the same way `ask` does, then also loads the recorded conflicts as
// Conflict nodes with a dispute relationship to the node each conflict
// belongs to — a graph representation of the recorded table, never a new
// claim, and nothing that resolves, picks a winner for, or hides a conflict.
// The three committed linked-asset intents answer the earlier question over
// the widened slice, and the committed unlinked intents answer which
// datasets and simulation assets stay unlinked with an unresolved conflict
// and which conflict is why. An optional skipped.parquet sidecar appends its
// fixed-reason collection skips. `live-search` prints this same answer.

// The committed unlinked-with-conflict intents, executed in this order.
pub(crate) const UNLINKED_INTENTS: [&str; 2] = [
    "unlinked_datasets_with_conflict",
    "unlinked_sim_assets_with_conflict",
];

// One committed unlinked intent compiled in-process: the fixed query text
// and its bound params, plus the robot id its not_exists sub-pattern pins.
// The row shape is fixed by validation: the unlinked id and label, then the
// conflict's id and subject.
pub(crate) struct CompiledUnlinkedIntent {
    pub(crate) robot_id: String,
    pub(crate) query: String,
    params: BTreeMap<String, Value>,
}

// A string field of a serde_json intent fragment.
fn intent_str(
    value: &serde_json::Value,
    key: &str,
    path: &str,
    place: &str,
) -> Result<String, String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("error: intent '{path}' names no '{key}' string on {place}"))
}

// Compile the committed unlinked intents in-process against the committed
// ontology, validating the fixed shape the answer reads: a Conflict start,
// one outbound dispute step to the disputed class, the unresolved-status
// filter on the Conflict, a not_exists sub-pattern pinning the robot id its
// linked counterpart pins, and the four return columns in the fixed order.
pub(crate) fn compile_unlinked_intents_for_robot(
    target_robot_id: &str,
) -> Result<Vec<CompiledUnlinkedIntent>, String> {
    let ontology = load_committed_ontology()?;
    let engine = ontographia_core::engine::Engine::new(ontology);
    UNLINKED_INTENTS
        .iter()
        .map(|name| {
            let path = committed_intent_path_label(name);
            let raw = committed_intent_json(name)?;
            let raw_intent: serde_json::Value = serde_json::from_str(raw)
                .map_err(|error| format!("error: invalid intent '{path}': {error}"))?;
            let (intent, _) = bind_intent_robot_id(&raw_intent, target_robot_id);
            let start = intent
                .get("start")
                .ok_or_else(|| format!("error: intent '{path}' names no start class"))?;
            if start.get("class").and_then(serde_json::Value::as_str) != Some("Conflict") {
                return Err(format!(
                    "error: intent '{path}' does not start on the Conflict class"
                ));
            }
            let conflict_alias = intent_str(start, "alias", &path, "its start")?;
            let traverse = intent
                .get("traverse")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| format!("error: intent '{path}' names no traverse step"))?;
            if traverse.len() != 1 {
                return Err(format!(
                    "error: intent '{path}' names {} traverse steps; the dispute edge is one step",
                    traverse.len()
                ));
            }
            let step = &traverse[0];
            if step.get("direction").and_then(serde_json::Value::as_str) != Some("out") {
                return Err(format!(
                    "error: intent '{path}' does not follow its dispute relationship out"
                ));
            }
            let to = step
                .get("to")
                .ok_or_else(|| format!("error: intent '{path}' names no traverse target"))?;
            let node_alias = intent_str(to, "alias", &path, "its traverse target")?;

            // The conflict must be filtered unresolved on the main pattern,
            // so a resolved conflict can never reach the answer.
            let filter = intent
                .get("filter")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| format!("error: intent '{path}' names no filter"))?;
            let unresolved = filter.iter().any(|filter| {
                filter.get("alias").and_then(serde_json::Value::as_str) == Some(conflict_alias.as_str())
                    && filter.get("property").and_then(serde_json::Value::as_str) == Some("status")
                    && filter.get("op").and_then(serde_json::Value::as_str) == Some("eq")
                    && filter.get("value").and_then(serde_json::Value::as_str) == Some("unresolved")
            });
            if !unresolved {
                return Err(format!(
                    "error: intent '{path}' filters no unresolved conflict status"
                ));
            }

            // The robot id the not_exists sub-patterns pin: the same id the
            // linked intents pin, or the widened answer would disagree with
            // itself about which robot it answers for.
            let not_exists = intent
                .get("not_exists")
                .and_then(serde_json::Value::as_array)
                .filter(|subs| !subs.is_empty())
                .ok_or_else(|| format!("error: intent '{path}' names no not_exists sub-pattern"))?;
            let mut robot_id: Option<String> = None;
            for (index, sub) in not_exists.iter().enumerate() {
                let sub_filters = sub
                    .get("filter")
                    .and_then(serde_json::Value::as_array)
                    .ok_or_else(|| format!("error: intent '{path}' names no filter in not_exists[{index}]"))?;
                let pinned = sub_filters
                    .iter()
                    .find(|filter| {
                        filter.get("property").and_then(serde_json::Value::as_str) == Some("id")
                            && filter.get("op").and_then(serde_json::Value::as_str) == Some("eq")
                    })
                    .ok_or_else(|| {
                        format!("error: intent '{path}' pins no robot 'id' filter in not_exists[{index}]")
                    })?;
                let value = pinned
                    .get("value")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        format!("error: intent '{path}' pins no robot id string in not_exists[{index}]")
                    })?;
                match &robot_id {
                    Some(seen) if seen != value => {
                        return Err(format!(
                            "error: intent '{path}' pins different robot ids than '{seen}'"
                        ))
                    }
                    _ => robot_id = Some(value.to_owned()),
                }
            }
            let robot_id =
                robot_id.ok_or_else(|| format!("error: intent '{path}' pins no robot id"))?;

            // The four return columns the row parsing reads, in order.
            let returns = intent
                .get("return")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| format!("error: intent '{path}' names no return columns"))?;
            let expected = [
                (node_alias.as_str(), "id", "id"),
                (node_alias.as_str(), "label", "label"),
                (conflict_alias.as_str(), "id", "conflict_id"),
                (conflict_alias.as_str(), "subject", "conflict_subject"),
            ];
            if returns.len() != expected.len() {
                return Err(format!(
                    "error: intent '{path}' returns {} columns, not the four the answer reads",
                    returns.len()
                ));
            }
            for (index, (alias, property, as_name)) in expected.iter().enumerate() {
                let column = &returns[index];
                let shape = (
                    column.get("alias").and_then(serde_json::Value::as_str),
                    column.get("property").and_then(serde_json::Value::as_str),
                    column.get("as_name").and_then(serde_json::Value::as_str),
                );
                if shape != (Some(*alias), Some(*property), Some(*as_name)) {
                    return Err(format!(
                        "error: intent '{path}' does not return '{alias}.{property}' as '{as_name}' at column {}",
                        index + 1
                    ));
                }
            }

            let emitted = engine
                .build_from_json(&intent, ontographia_core::emit::Dialect::Cypher25)
                .map_err(|error| format!("error: cannot compile intent '{path}': {error}"))?;
            let params = emitted
                .params
                .iter()
                .map(|(name, value)| relate_value(value).map(|value| (name.clone(), value)))
                .collect::<Result<BTreeMap<String, Value>, String>>()?;
            Ok(CompiledUnlinkedIntent {
                robot_id,
                query: emitted.query,
                params,
            })
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn compile_unlinked_intents() -> Result<Vec<CompiledUnlinkedIntent>, String> {
    compile_unlinked_intents_for_robot(DEFAULT_ROBOT_ID)
}

// One claim row recorded in the conflicts table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordedClaim {
    pub(crate) value: String,
    pub(crate) source_url: String,
    pub(crate) evidence_kind: Option<String>,
}

// One recorded conflict as the graph carries it: the (id, subject) pair the
// claims are grouped under, the status, any resolution provenance, and the
// claims in table order.
pub(crate) struct ConflictGroup {
    pub(crate) id: String,
    pub(crate) subject: String,
    pub(crate) status: String,
    pub(crate) resolution_rule: Option<String>,
    pub(crate) resolved_value: Option<String>,
    pub(crate) resolved_source_url: Option<String>,
    pub(crate) claims: Vec<RecordedClaim>,
}

impl ConflictGroup {
    pub(crate) fn claim_pairs(&self) -> Vec<(String, String)> {
        self.claims
            .iter()
            .map(|claim| (claim.value.clone(), claim.source_url.clone()))
            .collect()
    }
}

// The conflicts table grouped by (conflict_id, subject): the table is
// sorted, so the groups come out in sorted order and each group's claims
// keep the table's row order.
pub(crate) fn conflict_groups(rows: &[TableRow]) -> Result<Vec<ConflictGroup>, String> {
    let mut groups: Vec<ConflictGroup> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let name = format!("conflict row {}", index + 1);
        let id = row_text(row, "conflict_id", &name)?.to_owned();
        let subject = row_text(row, "subject", &name)?.to_owned();
        let status = row_text(row, "status", &name)?.to_owned();
        let claim_value = row_text(row, "claim_value", &name)?.to_owned();
        let claim_source = row_text(row, "claim_source_url", &name)?.to_owned();
        let evidence_kind = column(row, "claim_evidence_kind").map(str::to_owned);
        let resolution_rule = column(row, "resolution_rule").map(str::to_owned);
        let resolved_value = column(row, "resolved_value").map(str::to_owned);
        let resolved_source_url = column(row, "resolved_source_url").map(str::to_owned);
        let claim = RecordedClaim {
            value: claim_value,
            source_url: claim_source,
            evidence_kind,
        };
        match groups
            .iter_mut()
            .find(|group| group.id == id && group.subject == subject)
        {
            Some(group) => group.claims.push(claim),
            None => groups.push(ConflictGroup {
                id,
                subject,
                status,
                resolution_rule,
                resolved_value,
                resolved_source_url,
                claims: vec![claim],
            }),
        }
    }
    Ok(groups)
}

// One column of a table row as a string, when the row carries it.
pub(crate) fn column<'a>(row: &'a TableRow, name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.as_deref())
}

// The node a recorded conflict disputes, found from the recorded rows alone:
// the one node whose recorded URL properties carry one of the conflict's
// claim source URLs (the dataset-robot-type kind, whose two claims are the
// dataset's own source_url and info_json_url), else the SimulationAsset
// whose node id the subject names in its second token (the
// menagerie-upstream-commit kind, whose subject the rebuild writes as
// "upstream commit of {repository} {id}" with the asset's format last).
// None when no node matches: the conflict stays recorded and printed, with
// no dispute edge to follow.
pub(crate) fn disputed_node<'a>(
    nodes: &'a [TableRow],
    group: &ConflictGroup,
) -> Option<(&'a TableRow, &'a str)> {
    let mut matched: Vec<&'a TableRow> = nodes
        .iter()
        .filter(|row| {
            row.iter().any(|(key, value)| {
                key.ends_with("_url")
                    && value
                        .as_deref()
                        .is_some_and(|url| group.claims.iter().any(|claim| claim.source_url == url))
            })
        })
        .collect();
    if matched.len() == 1 {
        let node = matched.remove(0);
        return Some((node, column(node, "kind").unwrap_or("")));
    }
    if let Some(rest) = group.subject.strip_prefix("upstream commit of ") {
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        if tokens.len() >= 2 {
            let id = tokens[1];
            if let Some(node) = nodes.iter().find(|row| {
                column(row, "id") == Some(id) && column(row, "kind") == Some("SimulationAsset")
            }) {
                return Some((node, "SimulationAsset"));
            }
        }
    }
    None
}

// Load the recorded conflicts into the graph: one Conflict node per
// recorded (id, subject) group, and — only when the disputed node is
// found, under the rule that admitted it (a SimulationAsset was admitted
// by README evidence, a Dataset by its own SO-101 name, in either
// spelling) — the dispute relationship from the conflict to that node,
// carrying as its asserting_source the URL of the claim that disagrees and
// as its retrieved_at the recorded fetch time of the node carrying that URL.
// If no node carries that URL, loading fails rather than borrowing a time.
// Nothing here records a new claim, resolves a conflict, or hides one:
// every conflict stays in the table, while only unresolved conflicts print
// in the unresolved-conflicts section, whatever this edge does.
pub(crate) fn load_conflicts(
    conn: &mut Connection,
    nodes: &[TableRow],
    rows: &[TableRow],
) -> Result<Vec<ConflictGroup>, String> {
    let groups = conflict_groups(rows)?;
    for group in &groups {
        let disputed = disputed_node(nodes, group);
        let dispute_edge = disputed
            .and_then(|(node, kind)| {
                let label = column(node, "label").unwrap_or("");
                let source_url = column(node, "source_url").unwrap_or("");
                let relationship = match kind {
                    "SimulationAsset" => Some("disputes_asset"),
                    "Dataset" if any_robot_named(source_url, label) => Some("disputes_dataset"),
                    _ => None,
                }?;
                let source = group
                    .claims
                    .iter()
                    .rev()
                    .find(|claim| Some(claim.source_url.as_str()) != column(node, "source_url"))
                    .map(|claim| claim.source_url.clone())
                    .or_else(|| group.claims.last().map(|claim| claim.source_url.clone()))?;
                Some((
                    kind.to_owned(),
                    relationship.to_owned(),
                    column(node, "id").unwrap_or("").to_owned(),
                    source,
                ))
            })
            .map(|(kind, relationship, node_id, source)| {
                let Some(retrieved_at) = nodes
                    .iter()
                    .find(|candidate| {
                        candidate
                            .iter()
                            .any(|(_, value)| value.as_deref() == Some(source.as_str()))
                    })
                    .and_then(|candidate| column(candidate, "retrieved_at"))
                else {
                    return Err(format!(
                        "error: conflict '{}' subject '{}': no node carries dispute asserting_source '{}'",
                        group.id, group.subject, source
                    ));
                };
                Ok((
                    kind,
                    relationship,
                    node_id,
                    source,
                    retrieved_at.to_owned(),
                ))
            })
            .transpose()?;

        for claim in &group.claims {
            let mut props = BTreeMap::from([
                ("id".to_owned(), Value::String(group.id.as_str().into())),
                (
                    "subject".to_owned(),
                    Value::String(group.subject.as_str().into()),
                ),
                (
                    "status".to_owned(),
                    Value::String(group.status.as_str().into()),
                ),
                (
                    "claim_value".to_owned(),
                    Value::String(claim.value.as_str().into()),
                ),
                (
                    "claim_source_url".to_owned(),
                    Value::String(claim.source_url.as_str().into()),
                ),
            ]);
            if let Some(evidence_kind) = &claim.evidence_kind {
                props.insert(
                    "claim_evidence_kind".to_owned(),
                    Value::String(evidence_kind.as_str().into()),
                );
            }
            if let Some(rule) = &group.resolution_rule {
                props.insert(
                    "resolution_rule".to_owned(),
                    Value::String(rule.as_str().into()),
                );
            }
            if let Some(value) = &group.resolved_value {
                props.insert(
                    "resolved_value".to_owned(),
                    Value::String(value.as_str().into()),
                );
            }
            if let Some(source_url) = &group.resolved_source_url {
                props.insert(
                    "resolved_source_url".to_owned(),
                    Value::String(source_url.as_str().into()),
                );
            }
            let params = BTreeMap::from([("props".to_owned(), Value::Map(props.into()))]);
            conn.query_with_params("CREATE (n:Conflict $props)", params)
                .map_err(|error| {
                    format!(
                        "error: cannot load conflict '{}' into the graph: {error}",
                        group.id
                    )
                })?;

            let Some((kind, relationship, node_id, edge_source, retrieved_at)) =
                dispute_edge.as_ref()
            else {
                continue;
            };
            let query = format!(
                "MATCH (c:Conflict {{id: $cid, subject: $subj, claim_value: $claim_val, claim_source_url: $claim_src}}), \
                 (n:{} {{id: $node}}) CREATE (c)-[:{} {{asserting_source: $src, retrieved_at: $retrieved_at}}]->(n)",
                cypher_ident(kind),
                cypher_ident(relationship)
            );
            let params = BTreeMap::from([
                ("cid".to_owned(), Value::String(group.id.as_str().into())),
                (
                    "subj".to_owned(),
                    Value::String(group.subject.as_str().into()),
                ),
                (
                    "claim_val".to_owned(),
                    Value::String(claim.value.as_str().into()),
                ),
                (
                    "claim_src".to_owned(),
                    Value::String(claim.source_url.as_str().into()),
                ),
                ("node".to_owned(), Value::String(node_id.as_str().into())),
                ("src".to_owned(), Value::String(edge_source.as_str().into())),
                (
                    "retrieved_at".to_owned(),
                    Value::String(retrieved_at.as_str().into()),
                ),
            ]);
            conn.query_with_params(&query, params).map_err(|error| {
                format!(
                    "error: cannot load the dispute of conflict '{}' into the graph: {error}",
                    group.id
                )
            })?;
        }
    }
    Ok(groups)
}

fn expected_link_relation(kind: &str) -> Option<&'static str> {
    match kind {
        "Dataset" => Some("uses"),
        "SimulationAsset" => Some("describes"),
        _ => None,
    }
}

// Dataset and SimulationAsset nodes that name SO-101 in their source URL or
// label, carry no `uses`/`describes` edge to the pinned robot, and are not
// already carried by the unlinked-with-conflict intents.
fn plain_unlinked_named_nodes(
    nodes: &[TableRow],
    edges: &[TableRow],
    links: &[LinkRow],
    already: &BTreeSet<String>,
    robot_id: &str,
) -> Vec<(String, String)> {
    let linked: BTreeSet<(String, String)> = edges
        .iter()
        .filter_map(|row| {
            let relation = column(row, "relation")?;
            let to = column(row, "to")?;
            let from = column(row, "from")?;
            (matches!(relation, "uses" | "describes") && to == robot_id)
                .then(|| (relation.to_owned(), from.to_owned()))
        })
        .chain(
            links
                .iter()
                .filter(|(relation, _, _, _)| matches!(relation.as_str(), "uses" | "describes"))
                .map(|(relation, id, _, _)| (relation.clone(), id.clone())),
        )
        .collect();
    let mut rows = Vec::new();
    for row in nodes {
        let Some(relation) = column(row, "kind").and_then(expected_link_relation) else {
            continue;
        };
        let id = column(row, "id").unwrap_or("");
        let label = column(row, "label").unwrap_or("");
        let source_url = column(row, "source_url").unwrap_or("");
        if !matches_robot_name(robot_id, source_url, label) {
            continue;
        }
        if linked.contains(&(relation.to_owned(), id.to_owned())) || already.contains(id) {
            continue;
        }
        rows.push((id.to_owned(), label.to_owned()));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

// The unlinked-but-named-SO-101 section: datasets and simulation assets
// without a `uses`/`describes` link to the robot. Rows from the committed
// unlinked intents carry an unresolved conflict; other SO-101-named datasets
// and simulation assets from the recording appear with no conflict subsection.
pub(crate) type UnlinkedRow = (String, String, String, String);

fn collect_unlinked_rows(
    conn: &mut Connection,
    intents: &[CompiledUnlinkedIntent],
    robot_id: &str,
    nodes: &[TableRow],
    edges: &[TableRow],
    links: &[LinkRow],
) -> Result<Vec<UnlinkedRow>, String> {
    let linked_to_other_robot: BTreeSet<&str> = edges
        .iter()
        .filter_map(|row| {
            let relation = column(row, "relation")?;
            let to = column(row, "to")?;
            let from = column(row, "from")?;
            (matches!(relation, "uses" | "describes") && to != robot_id).then_some(from)
        })
        .collect();
    let mut rows: Vec<UnlinkedRow> = Vec::new();
    for intent in intents {
        let returned = conn
            .query_with_params(&intent.query, intent.params.clone())
            .map_err(|error| format!("error: the intent query failed: {error}"))?;
        for row in &returned.rows {
            // Column order is fixed by each intent's RETURN clause: the
            // unlinked id and label, then the conflict's id and subject.
            let id = row.first().and_then(Value::as_string).unwrap_or("");
            let label = row.get(1).and_then(Value::as_string).unwrap_or("");
            let conflict_id = row.get(2).and_then(Value::as_string).unwrap_or("");
            let subject = row.get(3).and_then(Value::as_string).unwrap_or("");
            if linked_to_other_robot.contains(id) {
                let source_url = nodes
                    .iter()
                    .find(|node| column(node, "id") == Some(id))
                    .and_then(|node| column(node, "source_url"))
                    .unwrap_or("");
                if !matches_robot_name(robot_id, source_url, label) {
                    continue;
                }
            }
            rows.push((
                id.to_owned(),
                label.to_owned(),
                conflict_id.to_owned(),
                subject.to_owned(),
            ));
        }
    }
    rows.sort_by(|a, b| (&a.0, &a.2, &a.3).cmp(&(&b.0, &b.2, &b.3)));
    rows.dedup();
    let conflict_ids: BTreeSet<String> = rows.iter().map(|(id, _, _, _)| id.clone()).collect();
    for (id, label) in plain_unlinked_named_nodes(nodes, edges, links, &conflict_ids, robot_id) {
        rows.push((id, label, String::new(), String::new()));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(rows)
}

pub(crate) fn render_unlinked_rows(
    robot_id: &str,
    rows: &[UnlinkedRow],
    groups: &[ConflictGroup],
) -> String {
    if rows.is_empty() {
        return format!("Unlinked but named {robot_id}: none\n");
    }
    let mut out = format!("Unlinked but named {robot_id}:\n");
    for (id, label, conflict_id, subject) in rows {
        if label.is_empty() {
            out.push_str(&format!("  {id}\n"));
        } else {
            out.push_str(&format!("  {id}  {label}\n"));
        }
        if conflict_id.is_empty() {
            continue;
        }
        out.push_str(&format!("    conflict: [{conflict_id}] {subject}\n"));
        let group = groups
            .iter()
            .find(|group| group.id == *conflict_id && group.subject == *subject);
        if let Some(group) = group {
            for claim in &group.claims {
                out.push_str(&format!(
                    "    claim: {}\n      source_url: {}\n",
                    claim.value, claim.source_url
                ));
            }
        }
    }
    out
}

pub(crate) struct SearchSections {
    pub(crate) robot_id: String,
    pub(crate) links: Vec<LinkRow>,
    pub(crate) models: Vec<crate::ask::ModelRow>,
    pub(crate) unlinked: Vec<UnlinkedRow>,
    pub(crate) groups: Vec<ConflictGroup>,
}

// Build the answer once so both the local renderer and the search index use
// exactly the same intent execution, sorting, deduplication and plain rows.
pub(crate) fn search_sections_for_robot(
    nodes: &[TableRow],
    edges: &[TableRow],
    conflicts: &[TableRow],
    target_robot_id: &str,
) -> Result<SearchSections, String> {
    let mut conn = load_graph(nodes, edges)?;
    let groups = load_conflicts(&mut conn, nodes, conflicts)?;
    let intents = compile_intents_for_robot(target_robot_id)?;
    let robot_id = pinned_robot_id(&intents)?;
    let unlinked_intents = compile_unlinked_intents_for_robot(target_robot_id)?;
    if unlinked_intents
        .iter()
        .any(|intent| intent.robot_id != robot_id)
    {
        return Err(format!(
            "error: the committed intents pin different robot ids than '{robot_id}'"
        ));
    }
    let (links, models) = run_intents(&mut conn, &intents)?;
    let unlinked = collect_unlinked_rows(
        &mut conn,
        &unlinked_intents,
        &robot_id,
        nodes,
        edges,
        &links,
    )?;
    Ok(SearchSections {
        robot_id,
        links,
        models,
        unlinked,
        groups,
    })
}

pub(crate) fn search_sections(
    nodes: &[TableRow],
    edges: &[TableRow],
    conflicts: &[TableRow],
) -> Result<SearchSections, String> {
    search_sections_for_robot(nodes, edges, conflicts, DEFAULT_ROBOT_ID)
}

pub(crate) fn render_search_sections(
    sections: &SearchSections,
    conflicts: &[TableRow],
    skipped: &[SkippedCandidate],
) -> Result<String, String> {
    let mut out = render_links_and_models(&sections.robot_id, &sections.links, &sections.models);
    out.push_str(&render_unlinked_rows(
        &sections.robot_id,
        &sections.unlinked,
        &sections.groups,
    ));
    out.push_str(&render_unresolved_conflicts(conflicts)?);
    out.push_str(&render_skipped_section(skipped));
    Ok(out)
}

// `ask-search`: answer the widened questions on one Parquet directory, no
// network — the earlier linked-asset question over the widened slice, then
// the unlinked-but-named-SO-101 rows with the unresolved conflict that is
// why, then every unresolved conflict the recording carries.
pub(crate) fn ask_search_parquet_dir_for_robot(
    parquet_dir: &str,
    robot_id: Option<&str>,
) -> Result<String, String> {
    let nodes = read_table(&format!("{parquet_dir}/nodes.parquet"))?;
    let edges = read_edge_table(&format!("{parquet_dir}/edges.parquet"))?;
    let conflicts = read_table(&format!("{parquet_dir}/conflicts.parquet"))?;
    let target_robot = robot_id.unwrap_or(DEFAULT_ROBOT_ID);
    let sections = search_sections_for_robot(&nodes, &edges, &conflicts, target_robot)?;
    render_search_sections(&sections, &conflicts, &read_skipped_table(parquet_dir)?)
}

pub(crate) fn ask_search_parquet_dir(parquet_dir: &str) -> Result<String, String> {
    ask_search_parquet_dir_for_robot(parquet_dir, None)
}

#[cfg(test)]
mod tests {
    use super::load_conflicts;
    use crate::ask::load_graph;
    use crate::parquet::TableRow;

    const DATASET_URL: &str = "https://huggingface.co/datasets/org/so101_test";
    const INFO_URL: &str = "https://huggingface.co/datasets/org/so101_test/resolve/main/info.json";
    const EXTERNAL_CLAIM_URL: &str = "https://example.com/unrecorded-so101-claim";
    const RETRIEVED: &str = "2026-12-01T10:38:30Z";

    fn row(fields: &[(&str, &str)]) -> TableRow {
        fields
            .iter()
            .map(|(key, value)| ((*key).to_owned(), Some((*value).to_owned())))
            .collect()
    }

    fn dataset_node() -> TableRow {
        row(&[
            ("id", "org/so101_test"),
            ("kind", "Dataset"),
            ("label", "SO-101 test dataset"),
            ("source_url", DATASET_URL),
            ("info_json_url", INFO_URL),
            ("retrieved_at", RETRIEVED),
        ])
    }

    fn conflict_row(claim_value: &str, claim_source_url: &str) -> TableRow {
        row(&[
            ("conflict_id", "robot-type"),
            ("subject", "robot type of org/so101_test"),
            ("status", "unresolved"),
            ("claim_value", claim_value),
            ("claim_source_url", claim_source_url),
        ])
    }

    fn dispute_edge_count(conn: &mut relate::Connection) -> i64 {
        let returned = conn
            .query_with_params(
                "MATCH ()-[r:disputes_dataset]->() RETURN count(r) AS edges",
                std::collections::BTreeMap::new(),
            )
            .expect("count dispute edges");
        returned.rows[0][0].as_int().expect("edge count")
    }

    #[test]
    fn dispute_edge_uses_url_owning_node_retrieved_at() {
        let nodes = vec![dataset_node()];
        let claims = vec![
            conflict_row("inferred-so101", DATASET_URL),
            conflict_row("declared-so101", INFO_URL),
        ];
        let mut conn = load_graph(&nodes, &[]).expect("load graph");
        load_conflicts(&mut conn, &nodes, &claims).expect("load conflicts");

        let returned = conn
            .query_with_params(
                "MATCH ()-[r:disputes_dataset]->() RETURN r.retrieved_at AS retrieved_at",
                std::collections::BTreeMap::new(),
            )
            .expect("read dispute edge");
        assert_eq!(returned.rows.len(), 2);
        assert!(
            returned
                .rows
                .iter()
                .all(|row| row[0].as_string() == Some(RETRIEVED)),
            "every dispute edge must carry the URL-owning node's retrieved_at"
        );
    }

    #[test]
    fn dispute_edge_without_url_owning_node_is_rejected() {
        let nodes = vec![dataset_node()];
        let claims = vec![
            conflict_row("inferred-so101", DATASET_URL),
            conflict_row("declared-so101", EXTERNAL_CLAIM_URL),
        ];
        let mut conn = load_graph(&nodes, &[]).expect("load graph");
        let error = match load_conflicts(&mut conn, &nodes, &claims) {
            Ok(_) => panic!("conflict without a URL-owning node must be rejected"),
            Err(error) => error,
        };

        assert!(error.contains("conflict 'robot-type'"), "{error}");
        assert!(error.contains(EXTERNAL_CLAIM_URL), "{error}");
        assert!(error.contains("dispute asserting_source"), "{error}");
        assert_eq!(dispute_edge_count(&mut conn), 0);
    }
}
