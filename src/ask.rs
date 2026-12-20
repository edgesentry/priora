use relate::{Connection, Database, Value};
use std::collections::{BTreeMap, BTreeSet};

use crate::conflict::ConflictStatus;
use crate::embedded::{
    committed_intent_json, committed_intent_path_label, load_committed_ontology,
};
use crate::intent_compile::bind_intent_robot_id;
use crate::parquet::{is_typed_integer_column, read_edge_table, read_table, row_text, TableRow};
use crate::robot_profile::DEFAULT_ROBOT_ID;
use crate::schema::{is_utc_second_datetime, UTC_SECOND_DATETIME_RULE};
use crate::traverse::cypher_ident;

// ---- ask: the committed intents answered on the Parquet tables ----
//
// `ask` is the no-network half of `live`: it reads a Parquet directory's
// three tables, loads nodes and edges into an in-memory Relate graph the
// same way `traverse` loads a snapshot (parameter-bound CREATE per node and
// per edge, `cypher_ident` for labels and relationship types), compiles the
// committed intents under intents/ against the committed ontology with
// Ontographia, executes the parameter-bound Cypher on Relate — one query
// per intent, each row already carrying the asserting source of the edge
// it arrived on — and prints each linked id with the relation that reaches
// it and the URL that asserts it, then the models derived from those
// datasets with the dataset and the URL asserting each derivation, then
// the unresolved conflicts. Neo4j is never used.

// The committed intents, executed in this order. Each starts on the linked
// class and traverses out toward the Robot, filtering the robot by its `id`
// property, which the ontology models for exactly this: the first two take
// one step (Dataset -> Robot, SimulationAsset -> Robot); the third takes two
// (Model -> Dataset -> Robot) and is answered in its own section.
pub(crate) const INTENTS: [&str; 3] = [
    "datasets_using_robot",
    "sim_assets_describing_robot",
    "models_derived_from_robot_datasets",
];

// The relation the models section answers: a Model's `derived_from` edge to a
// Dataset, asserted by the model card that names it.
const DERIVED_FROM: &str = "derived_from";

// The linked rows the three committed intents answer: the relation, the
// linked id, its label, and the URL asserting the link.
pub(crate) type LinkRow = (String, String, String, String);

// The model rows the two-hop intent answers: the model id, its label, the
// dataset it derives from, and the URL asserting the derivation.
pub(crate) type ModelRow = (String, String, String, String);

// One committed intent compiled in-process: the fixed query text and its
// bound params, the relation its first traverse step names (which printed
// section its rows answer), the robot id its `id` filter pins, and — for
// the two-hop intent — the returned column carrying the id of the Dataset
// its first step ends at. The asserting source itself travels inside the
// compiled query: the first traverse step binds its relationship as `link`
// and the RETURN closes with `link.asserting_source AS source`, which
// Ontographia v0.1.11 checks against the relationship property the
// ontology declares, so each returned row already carries the URL that
// asserts the edge it arrived on.
pub(crate) struct CompiledIntent {
    relation: String,
    pub(crate) robot_id: String,
    dataset: Option<usize>,
    pub(crate) query: String,
    pub(crate) params: BTreeMap<String, Value>,
}

// A compiled parameter as a Relate value. The `in` operator binds JSON arrays.
pub(crate) fn relate_param_value(
    value: &serde_json::Value,
    op: Option<ontographia_core::intent::FilterOp>,
) -> Result<Value, String> {
    if matches!(op, Some(ontographia_core::intent::FilterOp::In)) {
        if let Some(items) = value.as_array() {
            let values = items
                .iter()
                .map(relate_scalar_value)
                .collect::<Result<Vec<_>, String>>()?;
            return Ok(Value::List(values.into()));
        }
    }
    relate_scalar_value(value)
}

// A compiled parameter as a Relate value: the committed intents bind only
// scalars unless `in` passes a JSON array.
pub(crate) fn relate_value(value: &serde_json::Value) -> Result<Value, String> {
    relate_scalar_value(value)
}

fn relate_scalar_value(value: &serde_json::Value) -> Result<Value, String> {
    match value {
        serde_json::Value::String(text) => Ok(Value::String(text.as_str().into())),
        serde_json::Value::Bool(flag) => Ok(Value::Bool(*flag)),
        serde_json::Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                Ok(Value::Int(int))
            } else {
                number.as_f64().map(Value::Float).ok_or_else(|| {
                    format!("error: the compiled intents bind no value like '{number}'")
                })
            }
        }
        other => Err(format!(
            "error: the compiled intents bind no structured value like '{other}'"
        )),
    }
}

// Compile the committed intents in-process against the committed ontology.
// The intents and the ontology are committed with the repository, resolved
// relative to the manifest directory so the command runs from anywhere.
fn compile_named_intents_for_robot(
    names: &[&str],
    target_robot_id: &str,
) -> Result<Vec<CompiledIntent>, String> {
    let ontology = load_committed_ontology()?;
    let engine = ontographia_core::engine::Engine::new(ontology);
    names
        .iter()
        .map(|name| {
            let path = committed_intent_path_label(name);
            let raw = committed_intent_json(name)?;
            let raw_intent: serde_json::Value = serde_json::from_str(raw)
                .map_err(|error| format!("error: invalid intent '{path}': {error}"))?;
            let (intent, _) = bind_intent_robot_id(&raw_intent, target_robot_id);
            // The intents' shape is fixed: a chain of traverse steps out from
            // the start class toward the Robot, the first binding its
            // relationship as `link` so its rows can return that edge's
            // asserting_source, and one `id` filter on the Robot pinning the
            // robot. The relation the first step names picks the printed
            // section; the two-hop intent also returns the Dataset id that
            // step ends at, which the models section prints.
            let traverse = intent
                .get("traverse")
                .and_then(serde_json::Value::as_array)
                .filter(|steps| !steps.is_empty())
                .ok_or_else(|| format!("error: intent '{path}' names no traverse step"))?;
            let relation = traverse
                .first()
                .and_then(|step| step.get("relationship"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("error: intent '{path}' names no traverse relationship"))?
                .to_owned();
            let link_alias = traverse
                .first()
                .and_then(|step| step.get("alias"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    format!(
                        "error: intent '{path}' names no alias for its first traverse step's relationship"
                    )
                })?
                .to_owned();
            let filter = intent
                .get("filter")
                .and_then(serde_json::Value::as_array)
                .and_then(|filters| {
                    filters.iter().find(|filter| {
                        filter.get("property").and_then(serde_json::Value::as_str) == Some("id")
                    })
                })
                .ok_or_else(|| format!("error: intent '{path}' has no robot 'id' filter"))?;
            let robot_id = filter
                .get("value")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("error: intent '{path}' pins no robot id string"))?
                .to_owned();
            // The `id` filter must sit on the class the chain ends at — the
            // Robot — so the pinned robot id is what the headings print.
            let filter_alias = filter
                .get("alias")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    format!("error: intent '{path}' names no alias on its robot 'id' filter")
                })?;
            let last_alias = traverse
                .last()
                .and_then(|step| step.get("to"))
                .and_then(|to| to.get("alias"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    format!(
                        "error: intent '{path}' names no alias for its last traverse step's target"
                    )
                })?;
            if filter_alias != last_alias {
                return Err(format!(
                    "error: intent '{path}' filters '{filter_alias}', not the '{last_alias}' its traverse ends at"
                ));
            }
            // The last return column must read the bound relationship's
            // asserting_source, so the row's last value is the edge's own
            // asserting URL.
            let returns = intent
                .get("return")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| format!("error: intent '{path}' names no return columns"))?;
            let source = returns
                .last()
                .ok_or_else(|| format!("error: intent '{path}' names no return columns"))?;
            if source.get("alias").and_then(serde_json::Value::as_str) != Some(link_alias.as_str())
                || source.get("property").and_then(serde_json::Value::as_str)
                    != Some("asserting_source")
            {
                return Err(format!(
                    "error: intent '{path}' does not return its first traverse step's asserting_source last"
                ));
            }
            // The dataset column the two-hop intent returns: the id of the
            // class its first step ends at. None when the intent returns no
            // such column — the one-step intents end at the filtered robot.
            let to_alias = traverse
                .first()
                .and_then(|step| step.get("to"))
                .and_then(|to| to.get("alias"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    format!(
                        "error: intent '{path}' names no alias for its first traverse step's target"
                    )
                })?
                .to_owned();
            let dataset = returns.iter().position(|column| {
                column.get("alias").and_then(serde_json::Value::as_str) == Some(to_alias.as_str())
                    && column.get("property").and_then(serde_json::Value::as_str) == Some("id")
            });
            if relation == DERIVED_FROM && dataset.is_none() {
                return Err(format!(
                    "error: intent '{path}' returns no id for the '{to_alias}' its first traverse step ends at"
                ));
            }
            let emitted = engine
                .build_from_json(&intent, ontographia_core::emit::Dialect::Cypher25)
                .map_err(|error| format!("error: cannot compile intent '{path}': {error}"))?;
            let params = emitted
                .params
                .iter()
                .map(|(name, value)| relate_value(value).map(|value| (name.clone(), value)))
                .collect::<Result<BTreeMap<String, Value>, String>>()?;
            Ok(CompiledIntent {
                relation,
                robot_id,
                dataset,
                query: emitted.query,
                params,
            })
        })
        .collect()
}

// Compile one committed intent for a caller-supplied robot id.
pub(crate) fn compile_intent_for_robot(
    name: &str,
    robot_id: &str,
) -> Result<CompiledIntent, String> {
    compile_named_intents_for_robot(&[name], robot_id)?
        .into_iter()
        .next()
        .ok_or_else(|| format!("error: intent '{name}' did not compile"))
}

// Compile one committed intent through exactly the same validation as `ask`.
pub(crate) fn compile_intent(name: &str) -> Result<CompiledIntent, String> {
    compile_intent_for_robot(name, DEFAULT_ROBOT_ID)
}

pub(crate) fn compile_intents_for_robot(robot_id: &str) -> Result<Vec<CompiledIntent>, String> {
    compile_named_intents_for_robot(&INTENTS, robot_id)
}

pub(crate) fn compile_intents() -> Result<Vec<CompiledIntent>, String> {
    compile_intents_for_robot(DEFAULT_ROBOT_ID)
}

// The conflicts table rendered in the `render_conflicts` style: one block
// per (conflict_id, subject) in sorted order, one claim line per table row,
// only the unresolved ones — so no claim the fetch recorded is lost.
pub(crate) fn render_unresolved_conflicts(rows: &[TableRow]) -> Result<String, String> {
    let mut blocks: BTreeMap<(String, String), Vec<(String, String)>> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        let name = format!("conflict row {}", index + 1);
        let conflict_id = row_text(row, "conflict_id", &name)?;
        let subject = row_text(row, "subject", &name)?;
        let raw_status = row_text(row, "status", &name)?;
        let status = ConflictStatus::parse(raw_status)
            .ok_or_else(|| format!("error: {name} has unknown status '{raw_status}'"))?;
        let claim_value = row_text(row, "claim_value", &name)?;
        let claim_source = row_text(row, "claim_source_url", &name)?;
        if status != ConflictStatus::Unresolved {
            continue;
        }
        blocks
            .entry((conflict_id.to_owned(), subject.to_owned()))
            .or_default()
            .push((claim_value.to_owned(), claim_source.to_owned()));
    }
    if blocks.is_empty() {
        return Ok("Unresolved conflicts:\n  none\n".to_owned());
    }
    let mut out = String::from("Unresolved conflicts:\n");
    for ((conflict_id, subject), claims) in blocks {
        out.push_str(&format!("  [{conflict_id}] {subject}\n"));
        out.push_str("    status: unresolved\n");
        let mut claims = claims;
        claims.sort();
        for (value, source) in claims {
            out.push_str(&format!("    claim: {value}\n      source_url: {source}\n"));
        }
    }
    Ok(out)
}

fn edge_retrieved_at<'a>(row: &'a TableRow, name: &str) -> Result<&'a str, String> {
    let retrieved_at = row_text(row, "retrieved_at", name)?;
    if !is_utc_second_datetime(retrieved_at) {
        return Err(format!(
            "error: {name} retrieved_at {UTC_SECOND_DATETIME_RULE}"
        ));
    }
    Ok(retrieved_at)
}

// Load the nodes and edges tables into a fresh in-memory Relate graph, the
// same way `traverse` loads a snapshot: one parameter-bound CREATE per node
// (the kind as the label, `id` included since the ontology models it and
// the intents filter on it) and one MATCH+CREATE per edge, on the nodes'
// `id` properties. All values travel as the one `$props` parameter, so
// table data never enters the Cypher text. An edge whose endpoints do not
// exist matches nothing, like `traverse`.
pub(crate) fn load_graph(nodes: &[TableRow], edges: &[TableRow]) -> Result<Connection, String> {
    let db = Database::open(":memory:")
        .map_err(|error| format!("error: cannot open the in-memory graph: {error}"))?;
    let mut conn = db
        .connect()
        .map_err(|error| format!("error: cannot connect to the in-memory graph: {error}"))?;

    let mut id_kinds = BTreeMap::new();
    let mut kinds = BTreeSet::new();
    for row in nodes {
        if let Some(id) = row
            .iter()
            .find(|(key, _)| key == "id")
            .and_then(|(_, value)| value.as_deref())
        {
            if let Some(kind) = row
                .iter()
                .find(|(key, _)| key == "kind")
                .and_then(|(_, value)| value.as_deref())
            {
                id_kinds.insert(id.to_owned(), kind.to_owned());
                kinds.insert(kind.to_owned());
            }
        }
    }
    for kind in &kinds {
        let query = format!(
            "CREATE INDEX priora_{}_id IF NOT EXISTS FOR (n:{}) ON (n.id)",
            kind.replace(|character: char| !character.is_ascii_alphanumeric(), "_"),
            cypher_ident(kind)
        );
        conn.query(&query).map_err(|error| {
            format!("error: cannot create the graph id index for '{kind}': {error}")
        })?;
    }

    let mut node_rows: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut unlabeled_nodes = Vec::new();
    for (index, row) in nodes.iter().enumerate() {
        let name = match row.iter().find(|(key, _)| key == "id") {
            Some((_, Some(id))) => format!("node '{id}'"),
            _ => format!("node #{}", index + 1),
        };
        let id = row_text(row, "id", &name)?;
        let mut props = BTreeMap::from([("id".to_owned(), Value::String(id.into()))]);
        let mut kind = None;
        for (column, value) in row {
            if column == "id" {
                continue;
            }
            match (column.as_str(), value) {
                ("kind", Some(kind_value)) => kind = Some(kind_value.clone()),
                (col, Some(text)) if is_typed_integer_column(col) => {
                    let number = text.parse::<i64>().map_err(|_| {
                        format!(
                            "error: {name} column '{col}' must be a 64-bit integer, not '{text}'"
                        )
                    })?;
                    props.insert(column.clone(), Value::Int(number));
                }
                (_, Some(text)) => {
                    props.insert(column.clone(), Value::String(text.as_str().into()));
                }
                (_, None) => {}
            }
        }
        let props = Value::map(props);
        match kind {
            Some(kind) => node_rows.entry(kind).or_default().push(props),
            None => unlabeled_nodes.push(props),
        }
    }
    for (kind, rows) in node_rows {
        let query = format!(
            "UNWIND $rows AS props CREATE (n:{}) SET n = props",
            cypher_ident(&kind)
        );
        let params = BTreeMap::from([("rows".to_owned(), Value::List(rows.into()))]);
        conn.query_with_params(&query, params).map_err(|error| {
            format!("error: cannot load '{kind}' nodes into the graph: {error}")
        })?;
    }
    if !unlabeled_nodes.is_empty() {
        let params = BTreeMap::from([("rows".to_owned(), Value::List(unlabeled_nodes.into()))]);
        conn.query_with_params("UNWIND $rows AS props CREATE (n) SET n = props", params)
            .map_err(|error| {
                format!("error: cannot load unlabeled nodes into the graph: {error}")
            })?;
    }

    let mut edge_rows: BTreeMap<(String, String, String), Vec<Value>> = BTreeMap::new();
    for (index, row) in edges.iter().enumerate() {
        let name = format!("edge {}", index + 1);
        let from = row_text(row, "from", &name)?;
        let to = row_text(row, "to", &name)?;
        let relation = row_text(row, "relation", &name)?;
        let source = row_text(row, "asserting_source", &name)?;
        let retrieved_at = edge_retrieved_at(row, &name)?;
        let key = (
            relation.to_owned(),
            id_kinds.get(from).cloned().unwrap_or_default(),
            id_kinds.get(to).cloned().unwrap_or_default(),
        );
        edge_rows.entry(key).or_default().push(Value::List(
            vec![
                Value::String(from.into()),
                Value::String(to.into()),
                Value::String(source.into()),
                Value::String(retrieved_at.into()),
            ]
            .into(),
        ));
    }
    for ((relation, from_kind, to_kind), rows) in edge_rows {
        let endpoint = |kind: &str, variable: &str, position: usize| {
            if kind.is_empty() {
                format!("({variable} {{id: row[{position}]}})")
            } else {
                format!(
                    "({variable}:{} {{id: row[{position}]}})",
                    cypher_ident(kind)
                )
            }
        };
        let query = format!(
            "UNWIND $rows AS row MATCH {}, {} \
             CREATE (a)-[:{} {{asserting_source: row[2], retrieved_at: row[3]}}]->(b)",
            endpoint(&from_kind, "a", 0),
            endpoint(&to_kind, "b", 1),
            cypher_ident(&relation)
        );
        let params = BTreeMap::from([("rows".to_owned(), Value::List(rows.into()))]);
        conn.query_with_params(&query, params).map_err(|error| {
            format!("error: cannot load '{relation}' edges into the graph: {error}")
        })?;
    }
    Ok(conn)
}

// The robot id every committed intent pins; the intents must agree on one.
pub(crate) fn pinned_robot_id(intents: &[CompiledIntent]) -> Result<String, String> {
    let robot_id = intents
        .first()
        .map(|intent| intent.robot_id.clone())
        .ok_or("error: no committed intents to answer")?;
    if intents.iter().any(|intent| intent.robot_id != robot_id) {
        return Err(format!(
            "error: the committed intents pin different robot ids than '{robot_id}'"
        ));
    }
    Ok(robot_id)
}

// Execute the compiled intents once; each returned row already carries the
// asserting source of the edge it arrived on. Rows sort by relation, then
// linked id, then asserting source — and the models by model, dataset, and
// asserting source — so the printed sections are stable.
pub(crate) fn run_intents(
    conn: &mut Connection,
    intents: &[CompiledIntent],
) -> Result<(Vec<LinkRow>, Vec<ModelRow>), String> {
    let mut links: Vec<LinkRow> = Vec::new();
    let mut models: Vec<ModelRow> = Vec::new();
    for intent in intents {
        let returned = conn
            .query_with_params(&intent.query, intent.params.clone())
            .map_err(|error| format!("error: the intent query failed: {error}"))?;
        for row in &returned.rows {
            // Column order is fixed by each intent's RETURN clause: the
            // linked id and label, then — for the two-hop intent — the
            // dataset, then the asserting source last.
            let id = row.first().and_then(Value::as_string).unwrap_or("");
            let label = row.get(1).and_then(Value::as_string).unwrap_or("");
            let source = row.last().and_then(Value::as_string).unwrap_or("");
            if intent.relation == DERIVED_FROM {
                let dataset = intent
                    .dataset
                    .and_then(|index| row.get(index))
                    .and_then(Value::as_string)
                    .unwrap_or("");
                models.push((
                    id.to_owned(),
                    label.to_owned(),
                    dataset.to_owned(),
                    source.to_owned(),
                ));
            } else {
                links.push((
                    intent.relation.clone(),
                    id.to_owned(),
                    label.to_owned(),
                    source.to_owned(),
                ));
            }
        }
    }
    links.sort_by(|a, b| (&a.0, &a.1, &a.3).cmp(&(&b.0, &b.1, &b.3)));
    models.sort_by(|a, b| (&a.0, &a.2, &a.3).cmp(&(&b.0, &b.2, &b.3)));
    Ok((links, models))
}

// The two sections the committed linked-asset intents answer: the assets
// linked to the robot, each with the URL that asserts the link, then the
// models derived from the linked datasets. `ask` and `ask-search` print
// these byte-identically, so the widened answer only ever grows after
// them.
pub(crate) fn render_links_and_models(
    robot_id: &str,
    links: &[LinkRow],
    models: &[ModelRow],
) -> String {
    let mut out = String::new();
    if links.is_empty() {
        out.push_str(&format!(
            "Linked to {robot_id} (Ontographia intents on Relate): none\n"
        ));
    } else {
        out.push_str(&format!(
            "Linked to {robot_id} (Ontographia intents on Relate):\n"
        ));
        for (relation, id, label, source) in links {
            if label.is_empty() {
                out.push_str(&format!("  {relation:<9} {id}\n"));
            } else {
                out.push_str(&format!("  {relation:<9} {id}  {label}\n"));
            }
            out.push_str(&format!("    asserting_source: {source}\n"));
        }
    }

    // The models the same intents answer one hop further out: each Model's
    // `derived_from` edge, the Dataset it points at, and the URL asserting it.
    if models.is_empty() {
        out.push_str(&format!(
            "Models derived from datasets linked to {robot_id}: none\n"
        ));
    } else {
        out.push_str(&format!(
            "Models derived from datasets linked to {robot_id}:\n"
        ));
        for (model, label, dataset, source) in models {
            if label.is_empty() {
                out.push_str(&format!("  {model}\n"));
            } else {
                out.push_str(&format!("  {model}  {label}\n"));
            }
            out.push_str(&format!("    derived_from: {dataset}\n"));
            out.push_str(&format!("    asserting_source: {source}\n"));
        }
    }
    out
}

// `ask`: answer the committed intents on one Parquet directory for a given robot id, no network.
pub(crate) fn ask_parquet_dir_for_robot(
    parquet_dir: &str,
    robot_id: Option<&str>,
) -> Result<String, String> {
    let nodes = read_table(&format!("{parquet_dir}/nodes.parquet"))?;
    let edges = read_edge_table(&format!("{parquet_dir}/edges.parquet"))?;
    let conflicts = read_table(&format!("{parquet_dir}/conflicts.parquet"))?;

    let mut conn = load_graph(&nodes, &edges)?;
    let target_robot = robot_id.unwrap_or(DEFAULT_ROBOT_ID);
    let intents = compile_intents_for_robot(target_robot)?;
    let robot_id = pinned_robot_id(&intents)?;
    let (links, models) = run_intents(&mut conn, &intents)?;
    let mut out = render_links_and_models(&robot_id, &links, &models);
    out.push_str(&render_unresolved_conflicts(&conflicts)?);
    Ok(out)
}

// `ask`: answer the committed intents on one Parquet directory, no network.
pub(crate) fn ask_parquet_dir(parquet_dir: &str) -> Result<String, String> {
    ask_parquet_dir_for_robot(parquet_dir, None)
}

#[cfg(test)]
mod tests {
    use super::load_graph;
    use crate::parquet::TableRow;

    fn edge_with_retrieved_at(retrieved_at: Option<&str>) -> TableRow {
        let mut row: TableRow = [
            ("from", Some("org/so101_test")),
            ("to", Some("SO-101")),
            ("relation", Some("uses")),
            (
                "asserting_source",
                Some("https://huggingface.co/datasets/org/so101_test"),
            ),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.map(str::to_owned)))
        .collect();
        if let Some(retrieved_at) = retrieved_at {
            row.push(("retrieved_at".to_owned(), Some(retrieved_at.to_owned())));
        }
        row
    }

    #[test]
    fn graph_loading_rejects_missing_empty_or_non_z_edge_retrieved_at() {
        for edge in [
            edge_with_retrieved_at(None),
            edge_with_retrieved_at(Some("")),
            edge_with_retrieved_at(Some("2026-12-01T10:38:30+00:00")),
        ] {
            let error = match load_graph(&[], &[edge]) {
                Ok(_) => panic!("an edge without valid retrieved_at must not load"),
                Err(error) => error,
            };
            assert!(error.contains("edge 1"), "{error}");
            assert!(error.contains("retrieved_at"), "{error}");
        }
    }
}
