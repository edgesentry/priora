use std::collections::BTreeMap;
use std::fs;

use relate::{Connection, Value};

use crate::ask::{
    compile_intents, load_graph, pinned_robot_id, relate_value, render_links_and_models,
    render_unresolved_conflicts, run_intents,
};
use crate::parquet::{read_table, row_text, TableRow};
use crate::rebuild::names_so101;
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
// and which conflict is why. `live-search` prints this same answer, plus the
// fetch-time notes no Parquet table carries.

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
pub(crate) fn compile_unlinked_intents() -> Result<Vec<CompiledUnlinkedIntent>, String> {
    let ontology_path = format!(
        "{}/ontology/lineage.native.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let ontology = ontographia_adapters::load_ontology_from_path(&ontology_path)
        .map_err(|error| format!("error: cannot load the committed ontology: {error}"))?;
    let engine = ontographia_core::engine::Engine::new(ontology);
    UNLINKED_INTENTS
        .iter()
        .map(|name| {
            let path = format!("{}/intents/{name}.json", env!("CARGO_MANIFEST_DIR"));
            let raw = fs::read_to_string(&path)
                .map_err(|error| format!("error: cannot read intent '{path}': {error}"))?;
            let intent: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|error| format!("error: invalid intent '{path}': {error}"))?;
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

// One recorded conflict as the graph carries it: the (id, subject) pair the
// claims are grouped under, the status, and the claims in table order.
pub(crate) struct ConflictGroup {
    pub(crate) id: String,
    pub(crate) subject: String,
    status: String,
    pub(crate) claims: Vec<(String, String)>,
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
        match groups
            .iter_mut()
            .find(|group| group.id == id && group.subject == subject)
        {
            Some(group) => group.claims.push((claim_value, claim_source)),
            None => groups.push(ConflictGroup {
                id,
                subject,
                status,
                claims: vec![(claim_value, claim_source)],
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
                        .is_some_and(|url| group.claims.iter().any(|(_, claim)| claim == url))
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
// carrying as its asserting_source the URL of the claim that disagrees.
// Nothing here records a new claim, resolves a conflict, or hides one:
// every conflict stays in the table and prints in the conflicts section,
// whatever this edge does.
pub(crate) fn load_conflicts(
    conn: &mut Connection,
    nodes: &[TableRow],
    rows: &[TableRow],
) -> Result<Vec<ConflictGroup>, String> {
    let groups = conflict_groups(rows)?;
    for group in &groups {
        let props = BTreeMap::from([
            ("id".to_owned(), Value::String(group.id.as_str().into())),
            (
                "subject".to_owned(),
                Value::String(group.subject.as_str().into()),
            ),
            (
                "status".to_owned(),
                Value::String(group.status.as_str().into()),
            ),
        ]);
        let params = BTreeMap::from([("props".to_owned(), Value::Map(props.into()))]);
        conn.query_with_params("CREATE (n:Conflict $props)", params)
            .map_err(|error| {
                format!(
                    "error: cannot load conflict '{}' into the graph: {error}",
                    group.id
                )
            })?;

        let Some((node, kind)) = disputed_node(nodes, group) else {
            continue;
        };
        // The dispute edge follows the rule that admitted the disputed
        // node: a SimulationAsset entered the graph only because its
        // README named SO-101 — evidence no Parquet table carries, and a
        // spelling its own URL and label need not repeat — so a conflict
        // group identifying one always gets the edge; a Dataset is
        // reached through its own name, which must name SO-101 in either
        // spelling, the same rule the conflict recording itself uses.
        let label = column(node, "label").unwrap_or("");
        let source_url = column(node, "source_url").unwrap_or("");
        let relationship = match kind {
            "SimulationAsset" => "disputes_asset",
            "Dataset" if names_so101(source_url, label) => "disputes_dataset",
            _ => continue,
        };
        // The URL of the claim that disagrees: the last claim whose
        // source_url is not the disputed node's own source_url — the
        // robot_type claim of a dataset-robot-type conflict — or the last
        // claim's URL when every claim shares the node's source_url.
        let source = group
            .claims
            .iter()
            .rev()
            .find(|(_, claim)| Some(claim.as_str()) != column(node, "source_url"))
            .map(|(_, claim)| claim.clone())
            .or_else(|| group.claims.last().map(|(_, claim)| claim.clone()));
        let Some(source) = source else {
            continue;
        };
        let id = column(node, "id").unwrap_or("");
        let query = format!(
            "MATCH (c:Conflict {{id: $cid, subject: $subj}}), (n:{} {{id: $node}}) \
             CREATE (c)-[:{} {{asserting_source: $src}}]->(n)",
            cypher_ident(kind),
            cypher_ident(relationship)
        );
        let params = BTreeMap::from([
            ("cid".to_owned(), Value::String(group.id.as_str().into())),
            (
                "subj".to_owned(),
                Value::String(group.subject.as_str().into()),
            ),
            ("node".to_owned(), Value::String(id.into())),
            ("src".to_owned(), Value::String(source.as_str().into())),
        ]);
        conn.query_with_params(&query, params).map_err(|error| {
            format!(
                "error: cannot load the dispute of conflict '{}' into the graph: {error}",
                group.id
            )
        })?;
    }
    Ok(groups)
}

// The unlinked-with-conflict section: the datasets and simulation assets
// the compiled intents return — named SO-101, unlinked, and carrying an
// unresolved conflict — each with the conflict's id and subject and both
// claim values with their source URLs. Rows sort by id, conflict id, and
// subject, and a node the linked section lists can never appear here: the
// intents' not_exists sub-patterns keep it out.
fn render_unlinked(
    conn: &mut Connection,
    intents: &[CompiledUnlinkedIntent],
    groups: &[ConflictGroup],
    robot_id: &str,
) -> Result<String, String> {
    let mut rows: Vec<(String, String, String, String)> = Vec::new();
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
            rows.push((
                id.to_owned(),
                label.to_owned(),
                conflict_id.to_owned(),
                subject.to_owned(),
            ));
        }
    }
    rows.sort_by(|a, b| (&a.0, &a.2, &a.3).cmp(&(&b.0, &b.2, &b.3)));
    if rows.is_empty() {
        return Ok(format!("Unlinked but named {robot_id}: none\n"));
    }
    let mut out = format!("Unlinked but named {robot_id}:\n");
    for (id, label, conflict_id, subject) in &rows {
        if label.is_empty() {
            out.push_str(&format!("  {id}\n"));
        } else {
            out.push_str(&format!("  {id}  {label}\n"));
        }
        out.push_str(&format!("    conflict: [{conflict_id}] {subject}\n"));
        let group = groups
            .iter()
            .find(|group| group.id == *conflict_id && group.subject == *subject);
        if let Some(group) = group {
            for (value, source) in &group.claims {
                out.push_str(&format!("    claim: {value}\n      source_url: {source}\n"));
            }
        }
    }
    Ok(out)
}

// `ask-search`: answer the widened questions on one Parquet directory, no
// network — the earlier linked-asset question over the widened slice, then
// the unlinked-but-named-SO-101 rows with the unresolved conflict that is
// why, then every unresolved conflict the recording carries.
pub(crate) fn ask_search_parquet_dir(parquet_dir: &str) -> Result<String, String> {
    let nodes = read_table(&format!("{parquet_dir}/nodes.parquet"))?;
    let edges = read_table(&format!("{parquet_dir}/edges.parquet"))?;
    let conflicts = read_table(&format!("{parquet_dir}/conflicts.parquet"))?;

    let mut conn = load_graph(&nodes, &edges)?;
    let groups = load_conflicts(&mut conn, &nodes, &conflicts)?;

    let intents = compile_intents()?;
    let robot_id = pinned_robot_id(&intents)?;
    let unlinked = compile_unlinked_intents()?;
    if unlinked.iter().any(|intent| intent.robot_id != robot_id) {
        return Err(format!(
            "error: the committed intents pin different robot ids than '{robot_id}'"
        ));
    }
    let (links, models) = run_intents(&mut conn, &intents)?;

    let mut out = render_links_and_models(&robot_id, &links, &models);
    out.push_str(&render_unlinked(&mut conn, &unlinked, &groups, &robot_id)?);
    out.push_str(&render_unresolved_conflicts(&conflicts)?);
    Ok(out)
}
