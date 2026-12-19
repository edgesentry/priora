use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use ontographia_core::intent::{AggregateFn, Direction, FilterOp, Intent, TraverseStep};
use relate::Value;

use crate::ask::load_graph;
use crate::intent_compile::compile_intent_value_for_robot;
use crate::parquet::{is_typed_integer_column, read_edge_table, read_table, TableRow};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CheckValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(u64),
    String(String),
    List(Vec<CheckValue>),
}

impl CheckValue {
    fn from_relate(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(flag) => Self::Bool(*flag),
            Value::Int(number) => Self::Int(*number),
            Value::Float(number) => Self::Float(number.to_bits()),
            Value::String(text) => Self::String(text.to_string()),
            Value::List(items) => Self::List(items.iter().map(Self::from_relate).collect()),
            other => Self::String(format!("{other:?}")),
        }
    }

    fn from_json(value: &serde_json::Value) -> Result<Self, String> {
        match value {
            serde_json::Value::Null => Ok(Self::Null),
            serde_json::Value::Bool(flag) => Ok(Self::Bool(*flag)),
            serde_json::Value::String(text) => Ok(Self::String(text.clone())),
            serde_json::Value::Number(number) => {
                if let Some(int) = number.as_i64() {
                    Ok(Self::Int(int))
                } else {
                    number
                        .as_f64()
                        .map(|float| Self::Float(float.to_bits()))
                        .ok_or_else(|| {
                            format!("error: unsupported numeric filter value '{number}'")
                        })
                }
            }
            serde_json::Value::Array(items) => items
                .iter()
                .map(Self::from_json)
                .collect::<Result<Vec<_>, _>>()
                .map(Self::List),
            serde_json::Value::Object(_) => {
                Err("error: object filter values are not supported in demo questions".to_owned())
            }
        }
    }

    fn numeric(&self) -> Option<f64> {
        match self {
            Self::Int(number) => Some(*number as f64),
            Self::Float(bits) => Some(f64::from_bits(*bits)),
            _ => None,
        }
    }
}

fn compare_values(left: &CheckValue, right: &CheckValue) -> Option<Ordering> {
    match (left, right) {
        (CheckValue::Null, CheckValue::Null) => Some(Ordering::Equal),
        (CheckValue::Bool(a), CheckValue::Bool(b)) => Some(a.cmp(b)),
        (CheckValue::String(a), CheckValue::String(b)) => Some(a.cmp(b)),
        (CheckValue::List(a), CheckValue::List(b)) => Some(a.cmp(b)),
        _ => left
            .numeric()
            .and_then(|a| right.numeric().map(|b| a.partial_cmp(&b)))?,
    }
}

fn cell<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
}

fn row_value(row: &TableRow, column: &str) -> CheckValue {
    let Some(text) = cell(row, column) else {
        return CheckValue::Null;
    };
    if is_typed_integer_column(column) {
        if let Ok(number) = text.parse::<i64>() {
            return CheckValue::Int(number);
        }
    }
    CheckValue::String(text.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Bound {
    Node(usize),
    Relationship(usize),
}

type Bindings = BTreeMap<String, Bound>;

struct DirectGraph<'a> {
    nodes: &'a [TableRow],
    edges: &'a [TableRow],
    ids: BTreeMap<String, usize>,
    // Adjacency: endpoint id -> indexes of edges leaving/entering it. Without
    // these a traversal scans every edge per node, which is quadratic on the
    // large snapshot.
    out_edges: BTreeMap<String, Vec<usize>>,
    in_edges: BTreeMap<String, Vec<usize>>,
}

impl<'a> DirectGraph<'a> {
    fn new(nodes: &'a [TableRow], edges: &'a [TableRow]) -> Result<Self, String> {
        let mut ids = BTreeMap::new();
        for (index, row) in nodes.iter().enumerate() {
            let id = cell(row, "id")
                .ok_or_else(|| format!("error: node table row {} has no id", index + 1))?;
            if ids.insert(id.to_owned(), index).is_some() {
                return Err(format!(
                    "error: demo checker requires unique node ids; duplicate '{id}'"
                ));
            }
        }
        let mut out_edges: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut in_edges: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, row) in edges.iter().enumerate() {
            if let Some(from) = cell(row, "from") {
                out_edges.entry(from.to_owned()).or_default().push(index);
            }
            if let Some(to) = cell(row, "to") {
                in_edges.entry(to.to_owned()).or_default().push(index);
            }
        }
        Ok(Self {
            nodes,
            edges,
            ids,
            out_edges,
            in_edges,
        })
    }

    fn candidate_edges(&self, node: usize, direction: Direction) -> Vec<usize> {
        let Some(id) = self.id(node) else {
            return Vec::new();
        };
        let mut indexes = Vec::new();
        if matches!(direction, Direction::Out | Direction::Both) {
            if let Some(found) = self.out_edges.get(id) {
                indexes.extend(found.iter().copied());
            }
        }
        if matches!(direction, Direction::In | Direction::Both) {
            if let Some(found) = self.in_edges.get(id) {
                indexes.extend(found.iter().copied());
            }
        }
        indexes
    }

    fn node_index(&self, id: &str) -> Option<usize> {
        self.ids.get(id).copied()
    }

    fn kind(&self, index: usize) -> Option<&'a str> {
        cell(&self.nodes[index], "kind")
    }

    fn id(&self, index: usize) -> Option<&'a str> {
        cell(&self.nodes[index], "id")
    }

    fn edge_cell(&self, index: usize, column: &str) -> Option<&'a str> {
        cell(&self.edges[index], column)
    }
}

fn property_value(
    graph: &DirectGraph<'_>,
    bindings: &Bindings,
    alias: &str,
    property: &str,
) -> CheckValue {
    match bindings.get(alias) {
        Some(Bound::Node(index)) => row_value(&graph.nodes[*index], property),
        Some(Bound::Relationship(index)) => row_value(&graph.edges[*index], property),
        None => CheckValue::Null,
    }
}

fn filter_matches(
    graph: &DirectGraph<'_>,
    bindings: &Bindings,
    alias: &str,
    property: &str,
    op: FilterOp,
    value: &serde_json::Value,
) -> Result<bool, String> {
    let actual = property_value(graph, bindings, alias, property);
    let expected = CheckValue::from_json(value)?;
    if actual == CheckValue::Null {
        return Ok(false);
    }
    Ok(match op {
        FilterOp::Eq => compare_values(&actual, &expected) == Some(Ordering::Equal),
        FilterOp::Neq => {
            compare_values(&actual, &expected).is_some_and(|ordering| ordering != Ordering::Equal)
        }
        FilterOp::Lt => compare_values(&actual, &expected) == Some(Ordering::Less),
        FilterOp::Lte => {
            compare_values(&actual, &expected).is_some_and(|ordering| ordering != Ordering::Greater)
        }
        FilterOp::Gt => compare_values(&actual, &expected) == Some(Ordering::Greater),
        FilterOp::Gte => {
            compare_values(&actual, &expected).is_some_and(|ordering| ordering != Ordering::Less)
        }
        FilterOp::In => match expected {
            CheckValue::List(items) => items
                .iter()
                .any(|item| compare_values(&actual, item) == Some(Ordering::Equal)),
            _ => false,
        },
        FilterOp::Contains => match (&actual, &expected) {
            (CheckValue::String(haystack), CheckValue::String(needle)) => haystack.contains(needle),
            _ => false,
        },
    })
}

fn step_neighbor(
    graph: &DirectGraph<'_>,
    edge_index: usize,
    current_node: usize,
    direction: Direction,
) -> Option<usize> {
    let current_id = graph.id(current_node)?;
    let from = graph.edge_cell(edge_index, "from")?;
    let to = graph.edge_cell(edge_index, "to")?;
    let neighbor = match direction {
        Direction::Out if from == current_id => to,
        Direction::In if to == current_id => from,
        Direction::Both if from == current_id => to,
        Direction::Both if to == current_id => from,
        _ => return None,
    };
    graph.node_index(neighbor)
}

fn traverse_pattern(
    graph: &DirectGraph<'_>,
    steps: &[TraverseStep],
    step_index: usize,
    current_alias: &str,
    bindings: Bindings,
    used_relationships: &mut BTreeSet<usize>,
    out: &mut Vec<Bindings>,
) {
    if step_index == steps.len() {
        out.push(bindings);
        return;
    }
    let Some(Bound::Node(current_node)) = bindings.get(current_alias).copied() else {
        return;
    };
    let step = &steps[step_index];
    for edge_index in graph.candidate_edges(current_node, step.direction) {
        let edge = &graph.edges[edge_index];
        if cell(edge, "relation") != Some(step.relationship.as_str())
            || used_relationships.contains(&edge_index)
        {
            continue;
        }
        let Some(neighbor) = step_neighbor(graph, edge_index, current_node, step.direction) else {
            continue;
        };
        if graph.kind(neighbor) != Some(step.to.class.as_str()) {
            continue;
        }
        let mut next = bindings.clone();
        next.insert(step.to.alias.clone(), Bound::Node(neighbor));
        if let Some(alias) = &step.alias {
            next.insert(alias.clone(), Bound::Relationship(edge_index));
        }
        used_relationships.insert(edge_index);
        traverse_pattern(
            graph,
            steps,
            step_index + 1,
            &step.to.alias,
            next,
            used_relationships,
            out,
        );
        used_relationships.remove(&edge_index);
    }
}

fn matched_bindings(graph: &DirectGraph<'_>, intent: &Intent) -> Result<Vec<Bindings>, String> {
    if !intent.not_exists.is_empty() {
        return Err(
            "error: demo checker does not evaluate not_exists sub-patterns; use positive demo questions"
                .to_owned(),
        );
    }
    let mut matches = Vec::new();
    for (index, node) in graph.nodes.iter().enumerate() {
        if cell(node, "kind") != Some(intent.start.class.as_str()) {
            continue;
        }
        let bindings = BTreeMap::from([(intent.start.alias.clone(), Bound::Node(index))]);
        let mut used = BTreeSet::new();
        traverse_pattern(
            graph,
            &intent.traverse,
            0,
            &intent.start.alias,
            bindings,
            &mut used,
            &mut matches,
        );
    }
    let mut filtered = Vec::new();
    'bindings: for bindings in matches {
        for filter in &intent.filter {
            if !filter_matches(
                graph,
                &bindings,
                &filter.alias,
                &filter.property,
                filter.op,
                &filter.value,
            )? {
                continue 'bindings;
            }
        }
        filtered.push(bindings);
    }
    Ok(filtered)
}

struct ProjectedRow {
    values: Vec<CheckValue>,
    representative: Bindings,
}

fn project_plain(
    graph: &DirectGraph<'_>,
    intent: &Intent,
    matches: Vec<Bindings>,
) -> Result<Vec<ProjectedRow>, String> {
    let mut rows = Vec::new();
    for bindings in matches {
        let mut values = Vec::new();
        for item in &intent.r#return {
            if item.aggregate.is_some() {
                return Err("error: internal projection misuse: aggregate in plain row".to_owned());
            }
            let value = match &item.property {
                Some(property) => property_value(graph, &bindings, &item.alias, property),
                None => return Err(
                    "error: demo checker requires aggregate or property returns, not whole nodes"
                        .to_owned(),
                ),
            };
            values.push(value);
        }
        rows.push(ProjectedRow {
            values,
            representative: bindings,
        });
    }
    Ok(rows)
}

fn project_aggregates(
    graph: &DirectGraph<'_>,
    intent: &Intent,
    matches: Vec<Bindings>,
) -> Result<Vec<ProjectedRow>, String> {
    let mut groups: BTreeMap<Vec<CheckValue>, Vec<Bindings>> = BTreeMap::new();
    for bindings in matches {
        let mut key = Vec::new();
        for item in &intent.r#return {
            if item.aggregate.is_none() {
                let Some(property) = &item.property else {
                    return Err(
                        "error: demo checker requires property grouping keys in aggregate questions"
                            .to_owned(),
                    );
                };
                key.push(property_value(graph, &bindings, &item.alias, property));
            }
        }
        groups.entry(key).or_default().push(bindings);
    }
    let mut rows = Vec::new();
    for (key, grouped) in groups {
        let representative = grouped
            .first()
            .cloned()
            .ok_or_else(|| "error: empty aggregate group".to_owned())?;
        let mut values = Vec::new();
        let mut key_index = 0;
        for item in &intent.r#return {
            match item.aggregate {
                None => {
                    values.push(
                        key.get(key_index)
                            .cloned()
                            .ok_or_else(|| "error: aggregate grouping key missing".to_owned())?,
                    );
                    key_index += 1;
                }
                Some(AggregateFn::Count) => {
                    let count = match &item.property {
                        None => grouped.len(),
                        Some(property) => grouped
                            .iter()
                            .filter(|bindings| {
                                property_value(graph, bindings, &item.alias, property)
                                    != CheckValue::Null
                            })
                            .count(),
                    };
                    values.push(CheckValue::Int(count as i64));
                }
                Some(AggregateFn::Collect) => {
                    return Err(
                        "error: demo checker supports count aggregation; collect is not used in demo questions"
                            .to_owned(),
                    )
                }
            }
        }
        rows.push(ProjectedRow {
            values,
            representative,
        });
    }
    Ok(rows)
}

/// ORDER BY comparison for the independent checker. Relate ranks Null above
/// every other value, so ascending order places Null keys last and
/// descending order places them first.
fn compare_order_keys(left: &CheckValue, right: &CheckValue) -> Ordering {
    match (left, right) {
        (CheckValue::Null, CheckValue::Null) => Ordering::Equal,
        (CheckValue::Null, _) => Ordering::Greater,
        (_, CheckValue::Null) => Ordering::Less,
        _ => compare_values(left, right).unwrap_or(Ordering::Equal),
    }
}

fn order_column(intent: &Intent) -> Option<usize> {
    let order = intent.order_by.as_ref()?;
    intent.r#return.iter().position(|item| {
        let as_name_matches = item.as_name.as_deref() == Some(order.alias.as_str());
        let expression_matches = item.alias == order.alias
            && match (&order.property, &item.property) {
                (None, _) => true,
                (Some(left), Some(right)) => left == right,
                (Some(_), None) => false,
            };
        as_name_matches || expression_matches
    })
}

fn apply_output_shape(intent: &Intent, mut rows: Vec<ProjectedRow>) -> Vec<Vec<CheckValue>> {
    if let Some(order) = &intent.order_by {
        // Descending reverses only the key comparison. Like Relate, ties keep
        // their original order in both directions (stable sort), instead of
        // reversing the whole list.
        let directed = |ordering: Ordering| {
            if order.descending {
                ordering.reverse()
            } else {
                ordering
            }
        };
        if let Some(column) = order_column(intent) {
            rows.sort_by(|left, right| {
                directed(compare_order_keys(
                    &left.values[column],
                    &right.values[column],
                ))
            });
        } else if order.property.is_none() {
            rows.sort_by(|left, right| {
                let key = |row: &ProjectedRow| match row.representative.get(&order.alias) {
                    Some(Bound::Node(index)) => (*index as i64, 0i64),
                    Some(Bound::Relationship(index)) => (*index as i64, 1i64),
                    None => (0, 0),
                };
                directed(key(left).cmp(&key(right)))
            });
        }
    }
    let mut values = rows.into_iter().map(|row| row.values).collect::<Vec<_>>();
    if intent.distinct {
        values.dedup();
    }
    if let Some(skip) = intent.skip {
        values = values.into_iter().skip(skip as usize).collect();
    }
    if let Some(limit) = intent.limit {
        values.truncate(limit as usize);
    }
    values
}

pub(crate) fn evaluate_intent_direct(
    nodes: &[TableRow],
    edges: &[TableRow],
    intent_json: &serde_json::Value,
) -> Result<Vec<Vec<CheckValue>>, String> {
    let intent: Intent = serde_json::from_value(intent_json.clone())
        .map_err(|error| format!("error: invalid demo intent JSON: {error}"))?;
    if intent.optional {
        return Err("error: demo checker does not evaluate optional matches".to_owned());
    }
    if intent
        .traverse
        .iter()
        .any(|step| step.min_hops.is_some() || step.max_hops.is_some())
    {
        return Err("error: demo checker does not evaluate variable-length hops".to_owned());
    }
    let graph = DirectGraph::new(nodes, edges)?;
    let matches = matched_bindings(&graph, &intent)?;
    let has_aggregate = intent.r#return.iter().any(|item| item.aggregate.is_some());
    let rows = if has_aggregate {
        project_aggregates(&graph, &intent, matches)?
    } else {
        project_plain(&graph, &intent, matches)?
    };
    Ok(apply_output_shape(&intent, rows))
}

pub(crate) struct DemoQuestionRows {
    pub(crate) relate_rows: Vec<Vec<CheckValue>>,
    pub(crate) checker_rows: Vec<Vec<CheckValue>>,
}

pub(crate) fn relate_rows_for(
    conn: &mut relate::Connection,
    compiled: &crate::intent_compile::CompiledQuery,
    label: &str,
) -> Result<Vec<Vec<CheckValue>>, String> {
    let returned = conn
        .query_with_params(&compiled.query, compiled.params.clone())
        .map_err(|error| format!("error: demo intent '{label}' failed on Relate: {error}"))?;
    Ok(returned
        .rows
        .iter()
        .map(|row| row.iter().map(CheckValue::from_relate).collect())
        .collect())
}

pub(crate) fn compile_demo_intent(
    label: &str,
    raw: &str,
) -> Result<(serde_json::Value, crate::intent_compile::CompiledQuery), String> {
    let intent_json: serde_json::Value = serde_json::from_str(raw)
        .map_err(|error| format!("error: invalid demo intent '{label}': {error}"))?;
    let compiled = compile_intent_value_for_robot(label, &intent_json, None)?;
    Ok((intent_json, compiled))
}

fn demo_question_rows_in_graph(
    nodes: &[TableRow],
    edges: &[TableRow],
    conn: &mut relate::Connection,
    label: &str,
    raw: &str,
) -> Result<DemoQuestionRows, String> {
    let (intent_json, compiled) = compile_demo_intent(label, raw)?;
    let checker_rows = evaluate_intent_direct(nodes, edges, &intent_json)
        .map_err(|error| format!("error: independent check of '{label}' failed: {error}"))?;
    let relate_rows = relate_rows_for(conn, &compiled, label)?;
    Ok(DemoQuestionRows {
        relate_rows,
        checker_rows,
    })
}

pub(crate) fn demo_question_rows(
    bundle_dir: &str,
    label: &str,
    raw: &str,
) -> Result<DemoQuestionRows, String> {
    let nodes = read_table(&format!("{bundle_dir}/nodes.parquet"))?;
    let edges = read_edge_table(&format!("{bundle_dir}/edges.parquet"))?;
    let mut conn = load_graph(&nodes, &edges)?;
    demo_question_rows_in_graph(&nodes, &edges, &mut conn, label, raw)
}

fn render_rows(rows: &[Vec<CheckValue>]) -> String {
    let text = format!("{rows:?}");
    text.chars().take(500).collect()
}

pub(crate) fn detect_row_mismatch(
    intent_path: &str,
    relate_rows: &[Vec<CheckValue>],
    checker_rows: &[Vec<CheckValue>],
) -> Result<(), String> {
    if relate_rows == checker_rows {
        return Ok(());
    }
    Err(format!(
        "error: demo question '{intent_path}' Relate rows differ from the independent Parquet check\nrelate: {}\nchecker: {}",
        render_rows(relate_rows),
        render_rows(checker_rows)
    ))
}

pub(crate) fn check_demo_question(
    bundle_dir: &str,
    label: &str,
    raw: &str,
) -> Result<usize, String> {
    let rows = demo_question_rows(bundle_dir, label, raw)?;
    detect_row_mismatch(label, &rows.relate_rows, &rows.checker_rows)?;
    Ok(rows.relate_rows.len())
}

pub(crate) fn read_demo_questions_dir(demo_dir: &str) -> Result<Vec<(String, String)>, String> {
    let entries = fs::read_dir(demo_dir).map_err(|error| {
        format!("error: cannot read demo intent directory '{demo_dir}': {error}")
    })?;
    let mut paths = entries
        .map(|entry| {
            entry
                .map_err(|error| format!("error: cannot list '{demo_dir}': {error}"))
                .map(|entry| entry.path())
        })
        .collect::<Result<Vec<_>, String>>()?;
    paths.sort();
    paths.retain(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"));
    let mut questions = Vec::new();
    for path in paths {
        let label = path.display().to_string();
        let raw = fs::read_to_string(&path)
            .map_err(|error| format!("error: cannot read demo intent '{label}': {error}"))?;
        questions.push((label, raw));
    }
    Ok(questions)
}

pub(crate) fn demo_check(
    bundle_dir: &str,
    questions: &[(String, String)],
) -> Result<String, String> {
    if questions.is_empty() {
        return Err("error: no demo questions to check\n".to_owned());
    }
    if questions.len() == 1 {
        let (label, raw) = &questions[0];
        let rows = check_demo_question(bundle_dir, label, raw)?;
        return Ok(format!(
            "demo-check: 1 questions passed\n  {label}: {rows} rows\n"
        ));
    }
    let nodes = read_table(&format!("{bundle_dir}/nodes.parquet"))?;
    let edges = read_edge_table(&format!("{bundle_dir}/edges.parquet"))?;
    let mut conn = load_graph(&nodes, &edges)?;
    let mut passed = 0usize;
    let mut lines = Vec::new();
    for (label, raw) in questions {
        let rows = demo_question_rows_in_graph(&nodes, &edges, &mut conn, label, raw)?;
        detect_row_mismatch(label, &rows.relate_rows, &rows.checker_rows)?;
        passed += 1;
        lines.push(format!("  {label}: {} rows", rows.relate_rows.len()));
    }
    Ok(format!(
        "demo-check: {passed} questions passed\n{}\n",
        lines.join("\n")
    ))
}

pub(crate) fn demo_check_cli(args: &[String]) -> Result<String, String> {
    if args.len() != 2 && args.len() != 3 {
        return Err(
            "error: 'demo-check' needs a bundle directory and optionally a demo intent directory\n"
                .to_owned(),
        );
    }
    let questions = if args.len() == 3 {
        read_demo_questions_dir(&args[2])?
    } else {
        crate::embedded::DEMO_INTENTS
            .iter()
            .map(|(name, raw)| ((*name).to_owned(), (*raw).to_owned()))
            .collect()
    };
    demo_check(&args[1], &questions)
}
