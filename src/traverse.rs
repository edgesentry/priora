use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use relate::{Database, Value};

use crate::json::{text, Json, Parser};
use crate::render::render_conflicts;
use crate::schema::{is_utc_second_datetime, UTC_SECOND_DATETIME_RULE};

// ---- traverse: the Relate walk ----
//
// `traverse` answers the snapshot's point: given a robot id (SO-101), which
// public assets are linked to that robot in this snapshot, and where was each
// link asserted? The snapshot is loaded into an in-memory Relate graph — the
// `relate` crate's embedded OpenCypher engine, `Database::open(":memory:")`,
// with no server, no Neo4j, nothing installed, and no network — and the walk
// itself is one Cypher query, so the traversal runs inside the engine.
//
// The robot id is anchored on Robot nodes only. The committed fixture has no
// Robot node at all, so its answer is "none": the SO-101 conflict claim never
// becomes a node, and no Robot is invented from it. Conflicts always print.

// Does any Robot node carry the argument as its snapshot id? `count` answers
// 0 in one row when none does, so the anchor check is one query.
const ANCHOR_QUERY: &str =
    "MATCH (robot:Robot {snapshot_id: $robot}) RETURN count(robot) AS robots";

// The walk: anchor on the Robot, then follow the ontology's direction only,
// out to 3 hops. Both relationships point toward the robot — `uses` is
// Dataset->Robot and `derived_from` is Model->Dataset — so every path from
// the robot to a linked asset runs along incoming edges,
// `(robot)<-[rels*1..3]-(linked)`; the reverse of a relationship is never
// followed, so a Dataset is never listed through a Model. `rels` holds the
// path's edges in robot-to-linked order, so `last(rels)` is the edge incident
// on the listed node: a Dataset is listed with its `uses` URL and a Model
// with its `derived_from` URL. DISTINCT keeps each (linked node, attaching
// relation, asserting_source) once — a Model with two `derived_from` edges is
// two rows, one per connecting edge, each with that edge's source URL, and
// nothing else. `describes` is SimulationAsset -> Robot, so an asset that
// describes the robot is listed with that edge's asserting_source;
// `ORDER BY` makes the listing deterministic.
const WALK_QUERY: &str = "\
    MATCH (robot:Robot {snapshot_id: $robot}) \
    MATCH (robot)<-[rels*1..3]-(linked) \
    WHERE linked:SimulationAsset OR linked:Dataset OR linked:Model \
    RETURN DISTINCT linked.snapshot_id AS id, linked.label AS label, labels(linked) AS kinds, \
           type(last(rels)) AS relation, last(rels).asserting_source AS source \
    ORDER BY id, relation, source";

// Node kinds become Cypher labels and edge relations become relationship
// types, and both come from snapshot data, so they are backtick-quoted with
// any internal backtick doubled.
pub(crate) fn cypher_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

// A snapshot node as a Relate property map: `id` becomes `snapshot_id` (how
// edges and the anchor reference nodes), `kind` becomes the label, and every
// other scalar property is carried over. Arrays, objects, and null are not
// ontology properties (the schema models no such datatypes) and are skipped.
// `snapshot_id` itself is reserved for the node `id`, so a node that already
// carries a JSON property of that name is refused with an error naming it,
// never silently overwritten (issue #14).
pub(crate) fn node_params(node: &Json, name: &str) -> Result<BTreeMap<String, Value>, String> {
    if node.get("snapshot_id").is_some() {
        return Err(format!(
            "error: {name} already has a 'snapshot_id' property, which the load reserves for the node id"
        ));
    }
    let mut props = BTreeMap::new();
    if let Some(entries) = node.as_obj() {
        for (key, value) in entries {
            if key == "id" || key == "kind" {
                continue;
            }
            let value = match value {
                Json::Str(text) => Value::String(text.as_str().into()),
                Json::Bool(flag) => Value::Bool(*flag),
                Json::Num(number) => {
                    if let Ok(int) = number.parse::<i64>() {
                        Value::Int(int)
                    } else {
                        let float = number.parse::<f64>().map_err(|_| {
                            format!("error: {name} has a malformed number in '{key}': {number}")
                        })?;
                        Value::Float(float)
                    }
                }
                Json::Null | Json::Arr(_) | Json::Obj(_) => continue,
            };
            props.insert(key.clone(), value);
        }
    }
    let id = text(node, "id", name)?;
    props.insert("snapshot_id".to_owned(), Value::String(id.into()));
    Ok(props)
}

// The first Cypher label of a `labels()` result: every loaded node carries
// exactly one label, its snapshot kind.
pub(crate) fn first_label(value: &Value) -> Option<&str> {
    match value {
        Value::List(labels) => labels.first().and_then(Value::as_string),
        _ => None,
    }
}

pub(crate) fn traverse_snapshot(path: &str, robot_id: &str) -> Result<String, String> {
    let raw = fs::read_to_string(path)
        .map_err(|error| format!("error: cannot read fixture '{path}': {error}"))?;
    let doc = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid fixture '{path}': {error}"))?;

    let db = Database::open(":memory:")
        .map_err(|error| format!("error: cannot open the in-memory graph: {error}"))?;
    let mut conn = db
        .connect()
        .map_err(|error| format!("error: cannot connect to the in-memory graph: {error}"))?;

    // Load nodes: one CREATE per node, `kind` as the label, all values as the
    // one `$props` parameter so snapshot data never enters the Cypher text.
    let mut id_kinds = BTreeMap::new();
    let mut kinds = BTreeSet::new();
    if let Some(nodes) = doc.get("nodes").and_then(Json::as_arr) {
        for node in nodes {
            if let (Some(id), Some(kind)) = (
                node.get("id").and_then(Json::as_str),
                node.get("kind").and_then(Json::as_str),
            ) {
                id_kinds.insert(id.to_owned(), kind.to_owned());
                kinds.insert(kind.to_owned());
            }
        }
    }
    for kind in &kinds {
        let query = format!(
            "CREATE INDEX priora_{}_snapshot_id IF NOT EXISTS FOR (n:{}) ON (n.snapshot_id)",
            kind.replace(|character: char| !character.is_ascii_alphanumeric(), "_"),
            cypher_ident(kind)
        );
        conn.query(&query).map_err(|error| {
            format!("error: cannot create the graph id index for '{kind}': {error}")
        })?;
    }
    if let Some(nodes) = doc.get("nodes").and_then(Json::as_arr) {
        for (index, node) in nodes.iter().enumerate() {
            let name = match node.get("id").and_then(Json::as_str) {
                Some(id) => format!("node '{id}'"),
                None => format!("node #{}", index + 1),
            };
            let props = node_params(node, &name)?;
            let query = match node.get("kind").and_then(Json::as_str) {
                Some(kind) => format!("CREATE (n:{} $props)", cypher_ident(kind)),
                None => "CREATE (n $props)".to_owned(),
            };
            let params = BTreeMap::from([("props".to_owned(), Value::Map(props.into()))]);
            conn.query_with_params(&query, params)
                .map_err(|error| format!("error: cannot load {name} into the graph: {error}"))?;
        }
    }

    // Load edges: one MATCH+CREATE per edge. An edge whose endpoints do not
    // exist (which `check` rejects) matches nothing and contributes no link.
    if let Some(edges) = doc.get("edges").and_then(Json::as_arr) {
        for (index, edge) in edges.iter().enumerate() {
            let name = format!("edge {}", index + 1);
            let from = text(edge, "from", &name)?;
            let to = text(edge, "to", &name)?;
            let relation = text(edge, "relation", &name)?;
            let source = text(edge, "asserting_source", &name)?;
            let retrieved_at = text(edge, "retrieved_at", &name)?;
            if !is_utc_second_datetime(retrieved_at) {
                return Err(format!(
                    "error: {name} retrieved_at {UTC_SECOND_DATETIME_RULE}"
                ));
            }
            let endpoint = |id: &str, variable: &str, parameter: &str| match id_kinds.get(id) {
                Some(kind) => format!(
                    "({variable}:{} {{snapshot_id: ${parameter}}})",
                    cypher_ident(kind)
                ),
                None => format!("({variable} {{snapshot_id: ${parameter}}})"),
            };
            let query = format!(
                "MATCH {}, {} \
                 CREATE (a)-[:{} {{asserting_source: $src, retrieved_at: $retrieved_at}}]->(b)",
                endpoint(from, "a", "from"),
                endpoint(to, "b", "to"),
                cypher_ident(relation)
            );
            let params = BTreeMap::from([
                ("from".to_owned(), Value::String(from.into())),
                ("to".to_owned(), Value::String(to.into())),
                ("src".to_owned(), Value::String(source.into())),
                (
                    "retrieved_at".to_owned(),
                    Value::String(retrieved_at.into()),
                ),
            ]);
            conn.query_with_params(&query, params)
                .map_err(|error| format!("error: cannot load {name} into the graph: {error}"))?;
        }
    }

    let params = BTreeMap::from([("robot".to_owned(), Value::String(robot_id.into()))]);
    let anchored = conn
        .query_with_params(ANCHOR_QUERY, params.clone())
        .map_err(|error| format!("error: the graph walk failed: {error}"))?;
    let robots = anchored
        .rows
        .first()
        .and_then(|row| row.first())
        .and_then(Value::as_int)
        .unwrap_or(0);
    let walked = conn
        .query_with_params(WALK_QUERY, params)
        .map_err(|error| format!("error: the graph walk failed: {error}"))?;

    let mut out = String::new();
    if robots == 0 {
        // No Robot node carries this id, so nothing is linked; the conflict
        // claim that mentions the robot never becomes a node.
        out.push_str(&format!(
            "Linked from {robot_id}: none (no Robot node with id '{robot_id}')\n"
        ));
    } else if walked.rows.is_empty() {
        out.push_str(&format!("Linked from {robot_id}: none\n"));
    } else {
        out.push_str(&format!("Linked from {robot_id}:\n"));
        // Column order is fixed by WALK_QUERY's RETURN clause.
        for row in &walked.rows {
            let id = row[0].as_string().unwrap_or("");
            let label = row[1].as_string().unwrap_or("");
            let kind = first_label(&row[2]).unwrap_or("");
            let relation = row[3].as_string().unwrap_or("");
            let source = row[4].as_string().unwrap_or("");
            if label.is_empty() {
                out.push_str(&format!("  [{id}]\n"));
            } else {
                out.push_str(&format!("  [{id}] {label}\n"));
            }
            out.push_str(&format!("    kind: {kind}\n"));
            out.push_str(&format!("    relation: {relation}\n"));
            out.push_str(&format!("    asserting_source: {source}\n"));
        }
    }
    out.push_str(&render_conflicts(&doc)?);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::Parser;

    #[test]
    fn node_params_omits_id_and_kind_while_preserving_other_properties() {
        let node = Parser::new(r#"{"id":"robot:1","kind":"Robot","name":"SO-101","dof":6}"#)
            .parse()
            .expect("valid node JSON");
        let params = node_params(&node, "node").expect("node_params succeeds");
        assert!(!params.contains_key("id"));
        assert!(!params.contains_key("kind"));
        assert_eq!(
            params.get("name").and_then(Value::as_string),
            Some("SO-101")
        );
        assert_eq!(params.get("dof").and_then(Value::as_int), Some(6));
    }
}
