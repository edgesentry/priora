use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;

use crate::conflict::{
    evaluate_conflict, schema_evidence_kinds_json, schema_resolution_rules_json, ClaimEvidenceKind,
    ConflictClaim, ConflictStatus,
};
use crate::embedded::load_committed_ontology;
use crate::json::{Json, Parser};
use ontographia_core::com::Datatype;

// Snapshot envelope keys; everything else must be an ontology property or a violation.
const SNAPSHOT_TOP_LEVEL_KEYS: [&str; 3] = ["nodes", "edges", "conflicts"];
const NODE_ENVELOPE_KEYS: [&str; 2] = ["id", "kind"];
const EDGE_ENVELOPE_KEYS: [&str; 5] =
    ["from", "to", "relation", "asserting_source", "retrieved_at"];
pub(crate) const UNRESOLVED_CONFLICT_IDS_KEY: &str = "unresolved_conflict_ids";

// Only the schema.json parts the checker reads: each label's allowed properties
// (name -> datatype) and each relationship's from/to classes. Ontographia emits
// no generic `required` field; retrieved_at is required by the checker itself.
pub(crate) struct ClassSchema {
    properties: Vec<(String, String)>,
}

pub(crate) struct LineageSchema {
    labels: Vec<(String, ClassSchema)>,
    relationships: Vec<(String, Option<String>, Option<String>)>,
}

impl ClassSchema {
    pub(crate) fn datatype(&self, property: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(name, _)| name.as_str() == property)
            .map(|(_, datatype)| datatype.as_str())
    }
}

impl LineageSchema {
    pub(crate) fn class(&self, kind: &str) -> Option<&ClassSchema> {
        self.labels
            .iter()
            .find(|(name, _)| name.as_str() == kind)
            .map(|(_, class)| class)
    }

    pub(crate) fn relationship(&self, name: &str) -> Option<(Option<&str>, Option<&str>)> {
        self.relationships
            .iter()
            .find(|(rel, _, _)| rel.as_str() == name)
            .map(|(_, from, to)| (from.as_deref(), to.as_deref()))
    }
}

pub(crate) struct SnapshotSchemaChecker<'a> {
    schema: &'a LineageSchema,
    seen: HashSet<String>,
    nodes: HashMap<String, Option<String>>,
    violations: Vec<String>,
}

impl<'a> SnapshotSchemaChecker<'a> {
    pub(crate) fn new(schema: &'a LineageSchema) -> Self {
        Self {
            schema,
            seen: HashSet::new(),
            nodes: HashMap::new(),
            violations: Vec::new(),
        }
    }

    pub(crate) fn node(&mut self, node: &Json, index: usize) {
        check_node(
            node,
            index,
            self.schema,
            &mut self.seen,
            &mut self.nodes,
            &mut self.violations,
        );
    }

    pub(crate) fn edge(&mut self, edge: &Json, index: usize) {
        check_edge(edge, index, self.schema, &self.nodes, &mut self.violations);
    }

    pub(crate) fn into_violations(self) -> Vec<String> {
        self.violations
    }
}

pub(crate) fn read_schema(doc: &Json) -> Result<LineageSchema, String> {
    let labels = doc
        .get("labels")
        .and_then(Json::as_obj)
        .ok_or("error: schema is missing a 'labels' object")?;

    let mut schema = LineageSchema {
        labels: Vec::new(),
        relationships: Vec::new(),
    };
    for (name, body) in labels {
        let mut properties = Vec::new();
        if let Some(entries) = body.get("properties").and_then(Json::as_obj) {
            for (property, datatype) in entries {
                if let Some(datatype) = datatype.as_str() {
                    properties.push((property.clone(), datatype.to_owned()));
                }
            }
        }
        schema
            .labels
            .push((name.clone(), ClassSchema { properties }));
    }

    let relationships = doc
        .get("relationship_types")
        .and_then(Json::as_obj)
        .ok_or("error: schema is missing a 'relationship_types' object")?;
    for (name, body) in relationships {
        let from = body
            .get("from_class")
            .and_then(Json::as_str)
            .map(str::to_owned);
        let to = body
            .get("to_class")
            .and_then(Json::as_str)
            .map(str::to_owned);
        schema.relationships.push((name.clone(), from, to));
    }

    Ok(schema)
}

// Datatype rules: string/iri/datetime/date need a JSON string, iri must start with
// http:// or https://, datetime must look like YYYY-MM-DDTHH:MM:SS with a Z or a
// numeric offset, and integer/float/boolean need the matching JSON types.
// Datatypes the checker does not model never fail.
pub(crate) fn datatype_violation(value: &Json, datatype: &str) -> Option<&'static str> {
    match datatype {
        "string" | "date" => match value {
            Json::Str(_) => None,
            _ => Some("must be a string"),
        },
        "iri" => match value {
            Json::Str(url) if url.starts_with("http://") || url.starts_with("https://") => None,
            _ => Some("must be an iri string starting with http:// or https://"),
        },
        "datetime" => match value {
            Json::Str(text) if looks_like_datetime(text) => None,
            _ => Some("must be a datetime string like YYYY-MM-DDTHH:MM:SSZ"),
        },
        "integer" => match value {
            Json::Num(number)
                if !number.contains('.') && !number.contains('e') && !number.contains('E') =>
            {
                None
            }
            _ => Some("must be an integer"),
        },
        "float" => match value {
            Json::Num(_) => None,
            _ => Some("must be a number"),
        },
        "boolean" => match value {
            Json::Bool(_) => None,
            _ => Some("must be a boolean"),
        },
        _ => None,
    }
}

pub(crate) fn looks_like_datetime(text: &str) -> bool {
    fn digits(bytes: &[u8]) -> bool {
        !bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit)
    }

    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return false;
    }
    let head = &bytes[..19];
    let shape = digits(&head[0..4])
        && head[4] == b'-'
        && digits(&head[5..7])
        && head[7] == b'-'
        && digits(&head[8..10])
        && head[10] == b'T'
        && digits(&head[11..13])
        && head[13] == b':'
        && digits(&head[14..16])
        && head[16] == b':'
        && digits(&head[17..19]);
    if !shape {
        return false;
    }

    // Trailing 'Z' or a numeric offset like +09:00, +0900, or +09.
    match bytes[19] {
        b'Z' => bytes.len() == 20,
        b'+' | b'-' => {
            let rest = &bytes[20..];
            match rest.len() {
                2 | 4 => digits(rest),
                5 => digits(&rest[0..2]) && rest[2] == b':' && digits(&rest[3..5]),
                _ => false,
            }
        }
        _ => false,
    }
}

pub(crate) const UTC_SECOND_DATETIME_RULE: &str =
    "must be a UTC datetime string like YYYY-MM-DDTHH:MM:SSZ";

// retrieved_at values use one fixed UTC text form so lexical ordering is chronological.
pub(crate) fn is_utc_second_datetime(text: &str) -> bool {
    if text.len() != 20 || !looks_like_datetime(text) {
        return false;
    }
    let number = |start: usize, end: usize| text[start..end].parse::<u32>().ok();
    let Some(year) = number(0, 4) else {
        return false;
    };
    let Some(month) = number(5, 7) else {
        return false;
    };
    let Some(day) = number(8, 10) else {
        return false;
    };
    let Some(hour) = number(11, 13) else {
        return false;
    };
    let Some(minute) = number(14, 16) else {
        return false;
    };
    let Some(second) = number(17, 19) else {
        return false;
    };
    let leap_year = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap_year => 29,
        2 => 28,
        _ => return false,
    };
    day >= 1 && day <= days_in_month && hour < 24 && minute < 60 && second < 60
}

fn conformance_violations(doc: &Json, schema: &LineageSchema) -> Vec<String> {
    let mut violations = Vec::new();

    let Json::Obj(entries) = doc else {
        return vec!["snapshot must be a JSON object".to_owned()];
    };
    for (key, value) in entries {
        if !SNAPSHOT_TOP_LEVEL_KEYS.contains(&key.as_str()) {
            violations.push(format!("unknown top-level key '{key}'"));
        } else if !matches!(value, Json::Arr(_)) {
            violations.push(format!("top-level '{key}' must be an array"));
        }
    }

    // First node kind by id, for edge endpoint checks.
    let mut nodes: HashMap<String, Option<String>> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(items) = doc.get("nodes").and_then(Json::as_arr) {
        for (index, node) in items.iter().enumerate() {
            check_node(node, index, schema, &mut seen, &mut nodes, &mut violations);
        }
    }

    if let Some(items) = doc.get("edges").and_then(Json::as_arr) {
        for (index, edge) in items.iter().enumerate() {
            check_edge(edge, index, schema, &nodes, &mut violations);
        }
    }

    if let Some(items) = doc.get("conflicts").and_then(Json::as_arr) {
        for (index, conflict) in items.iter().enumerate() {
            check_conflict(conflict, index, &mut violations);
        }
    }

    violations
}

fn check_conflict(conflict: &Json, index: usize, violations: &mut Vec<String>) {
    let name = match conflict.get("id").and_then(Json::as_str) {
        Some(id) => format!("conflict '{id}'"),
        None => format!("conflict #{}", index + 1),
    };
    let status = conflict
        .get("status")
        .and_then(Json::as_str)
        .and_then(ConflictStatus::parse);
    if status.is_none() {
        violations.push(format!(
            "{name}: 'status' must be 'unresolved' or 'resolved'"
        ));
    }
    let Some(claims_arr) = conflict.get("claims").and_then(Json::as_arr) else {
        violations.push(format!("{name}: missing 'claims' array"));
        return;
    };
    let mut claims = Vec::new();
    for (claim_index, claim) in claims_arr.iter().enumerate() {
        let claim_name = format!("{name} claim {}", claim_index + 1);
        let value = claim.get("value").and_then(Json::as_str);
        let source_url = claim.get("source_url").and_then(Json::as_str);
        let evidence_kind = claim.get("evidence_kind").and_then(Json::as_str);
        if value.is_none() {
            violations.push(format!("{claim_name}: missing 'value'"));
        }
        if source_url.is_none() {
            violations.push(format!("{claim_name}: missing 'source_url'"));
        }
        let parsed_kind = match evidence_kind {
            Some(raw) => match ClaimEvidenceKind::parse(raw) {
                Some(kind) => Some(kind),
                None => {
                    violations.push(format!("{claim_name}: unknown evidence_kind '{raw}'"));
                    None
                }
            },
            None => {
                violations.push(format!("{claim_name}: missing 'evidence_kind'"));
                None
            }
        };
        if let (Some(value), Some(source_url), Some(evidence_kind)) =
            (value, source_url, parsed_kind)
        {
            claims.push(ConflictClaim {
                value: value.to_owned(),
                source_url: source_url.to_owned(),
                evidence_kind,
            });
        }
    }
    if claims.len() == claims_arr.len() {
        let expected = evaluate_conflict(&claims);
        let actual_rule = conflict.get("resolution_rule").and_then(Json::as_str);
        let actual_value = conflict.get("resolved_value").and_then(Json::as_str);
        let actual_source = conflict.get("resolved_source_url").and_then(Json::as_str);
        if status != Some(expected.status)
            || actual_rule != expected.resolution_rule
            || actual_value != expected.resolved_value.as_deref()
            || actual_source != expected.resolved_source_url.as_deref()
        {
            violations.push(format!(
                "{name}: status/resolution does not match evidence-kind resolution rule (expected status '{}')",
                expected.status.as_str()
            ));
        }
    }
}

fn check_node(
    node: &Json,
    index: usize,
    schema: &LineageSchema,
    seen: &mut HashSet<String>,
    nodes: &mut HashMap<String, Option<String>>,
    violations: &mut Vec<String>,
) {
    let id = node.get("id").and_then(Json::as_str);
    let name = match id {
        Some(id) => format!("node '{id}'"),
        None => format!("node #{}", index + 1),
    };

    let mut node_id: Option<String> = None;
    match node.get("id") {
        None => violations.push(format!("{name}: missing 'id'")),
        Some(Json::Str(id)) => {
            if !seen.insert(id.clone()) {
                violations.push(format!("{name}: duplicate id '{id}'"));
            }
            node_id = Some(id.clone());
        }
        Some(_) => violations.push(format!("{name}: 'id' must be a string")),
    }

    let kind = match node.get("kind") {
        None => {
            violations.push(format!("{name}: missing 'kind'"));
            None
        }
        Some(Json::Str(kind)) => Some(kind.clone()),
        Some(_) => {
            violations.push(format!("{name}: 'kind' must be a string"));
            None
        }
    };
    if let Some(id) = node_id {
        nodes.entry(id).or_insert(kind.clone());
    }

    let Some(kind) = kind else { return };
    let Some(class) = schema.class(&kind) else {
        violations.push(format!("{name}: unknown kind '{kind}'"));
        return;
    };
    if let Json::Obj(entries) = node {
        if class.datatype("retrieved_at").is_some()
            && !entries.iter().any(|(key, _)| key == "retrieved_at")
        {
            violations.push(format!("{name}: missing 'retrieved_at'"));
        }
        for (key, value) in entries {
            if NODE_ENVELOPE_KEYS.contains(&key.as_str()) {
                continue;
            }
            match class.datatype(key) {
                None => violations.push(format!("{name}: unknown property '{key}'")),
                Some(datatype) => {
                    if key == "retrieved_at" {
                        if !matches!(value, Json::Str(text) if is_utc_second_datetime(text)) {
                            violations.push(format!(
                                "{name}: property 'retrieved_at' {UTC_SECOND_DATETIME_RULE}"
                            ));
                        }
                    } else if let Some(rule) = datatype_violation(value, datatype) {
                        violations.push(format!("{name}: property '{key}' {rule}"));
                    }
                }
            }
        }
    }
}

fn check_edge(
    edge: &Json,
    index: usize,
    schema: &LineageSchema,
    nodes: &HashMap<String, Option<String>>,
    violations: &mut Vec<String>,
) {
    let name = format!("edge {}", index + 1);
    let from = edge_text(edge, "from", &name, violations);
    let to = edge_text(edge, "to", &name, violations);
    let relation = edge_text(edge, "relation", &name, violations);
    if let Some(retrieved_at) = edge_text(edge, "retrieved_at", &name, violations) {
        if !is_utc_second_datetime(retrieved_at) {
            violations.push(format!("{name}: 'retrieved_at' {UTC_SECOND_DATETIME_RULE}"));
        }
    }

    if let Json::Obj(entries) = edge {
        for (key, _) in entries {
            if !EDGE_ENVELOPE_KEYS.contains(&key.as_str()) {
                violations.push(format!("{name}: unknown key '{key}'"));
            }
        }
    }

    let Some(relation) = relation else { return };
    let Some((from_class, to_class)) = schema.relationship(relation) else {
        violations.push(format!("{name}: unknown relation '{relation}'"));
        return;
    };
    check_endpoint(from, "from", from_class, &name, nodes, violations);
    check_endpoint(to, "to", to_class, &name, nodes, violations);
}

fn edge_text<'a>(
    edge: &'a Json,
    key: &str,
    name: &str,
    violations: &mut Vec<String>,
) -> Option<&'a str> {
    match edge.get(key) {
        None => {
            violations.push(format!("{name}: missing '{key}'"));
            None
        }
        Some(Json::Str(value)) => Some(value),
        Some(_) => {
            violations.push(format!("{name}: '{key}' must be a string"));
            None
        }
    }
}

fn check_endpoint(
    id: Option<&str>,
    side: &str,
    expected: Option<&str>,
    name: &str,
    nodes: &HashMap<String, Option<String>>,
    violations: &mut Vec<String>,
) {
    let Some(id) = id else { return };
    let Some(node_kind) = nodes.get(id) else {
        violations.push(format!("{name}: '{side}' endpoint '{id}' not found"));
        return;
    };
    if let (Some(expected), Some(kind)) = (expected, node_kind.as_deref()) {
        if kind != expected {
            violations.push(format!(
                "{name}: '{side}' endpoint '{id}' has kind '{kind}', expected '{expected}'"
            ));
        }
    }
}

pub(crate) fn parse_schema(schema: &str) -> Result<LineageSchema, String> {
    let schema_doc = Parser::new(schema)
        .parse()
        .map_err(|error| format!("error: invalid schema JSON: {error}"))?;
    read_schema(&schema_doc)
}

pub(crate) fn schema_violation_error(violations: &[String]) -> String {
    let mut message = String::from("error: snapshot does not conform to schema\n");
    for violation in violations {
        message.push_str("  ");
        message.push_str(violation);
        message.push('\n');
    }
    message
}

pub(crate) fn check_snapshot_json(doc: &Json, schema: &str) -> Result<String, String> {
    let lineage = parse_schema(schema)?;
    let violations = conformance_violations(doc, &lineage);
    if violations.is_empty() {
        let nodes = doc
            .get("nodes")
            .and_then(Json::as_arr)
            .map(|nodes| nodes.len())
            .unwrap_or(0);
        let edges = doc
            .get("edges")
            .and_then(Json::as_arr)
            .map(|edges| edges.len())
            .unwrap_or(0);
        return Ok(format!(
            "OK: snapshot conforms to schema (nodes: {nodes}, edges: {edges})\n"
        ));
    }
    Err(schema_violation_error(&violations))
}

pub(crate) fn check_texts(snapshot: &str, schema: &str) -> Result<String, String> {
    let doc = Parser::new(snapshot)
        .parse()
        .map_err(|error| format!("error: invalid snapshot JSON: {error}"))?;
    check_snapshot_json(&doc, schema)
}

/// Committed ontology schema JSON for snapshot `check`.
pub const COMMITTED_SCHEMA_JSON: &str = crate::embedded::SCHEMA_JSON;

fn schema_datatype_name(datatype: &Datatype) -> &'static str {
    match datatype {
        Datatype::String => "string",
        Datatype::Integer => "integer",
        Datatype::Float => "float",
        Datatype::Boolean => "boolean",
        Datatype::Date => "date",
        Datatype::DateTime => "datetime",
        Datatype::Iri => "iri",
    }
}

/// Merge relationship property datatypes from the committed LinkML ontology into otg `schema.json`.
pub(crate) fn agent_lineage_schema_json() -> Result<serde_json::Value, String> {
    let mut doc: serde_json::Value = serde_json::from_str(COMMITTED_SCHEMA_JSON)
        .map_err(|error| format!("error: committed schema.json is invalid JSON: {error}"))?;
    let ontology = load_committed_ontology()?;
    let relationship_types = doc
        .get_mut("relationship_types")
        .and_then(|value| value.as_object_mut())
        .ok_or("error: committed schema.json is missing relationship_types")?;
    for relationship in &ontology.relationships {
        if relationship.properties.is_empty() {
            continue;
        }
        let Some(body) = relationship_types.get_mut(&relationship.name) else {
            continue;
        };
        let Some(body) = body.as_object_mut() else {
            continue;
        };
        let props: BTreeMap<String, String> = relationship
            .properties
            .iter()
            .map(|property| {
                (
                    property.name.clone(),
                    schema_datatype_name(&property.datatype).to_owned(),
                )
            })
            .collect();
        body.insert(
            "properties".to_owned(),
            serde_json::Value::Object(
                props
                    .into_iter()
                    .map(|(key, value)| (key, serde_json::Value::String(value)))
                    .collect(),
            ),
        );
    }
    if let Some(root) = doc.as_object_mut() {
        root.insert(
            "claim_evidence_kinds".to_owned(),
            schema_evidence_kinds_json(),
        );
        root.insert(
            "conflict_resolution_rules".to_owned(),
            schema_resolution_rules_json(),
        );
        root.insert(
            "query_row_reserved_keys".to_owned(),
            serde_json::json!({
                (UNRESOLVED_CONFLICT_IDS_KEY): {
                    "type": "array",
                    "items": "string",
                    "rule": "Always present on every query row. Lists the ids of unresolved conflicts that touch a node or edge returned in the row. Resolved conflicts are not listed. An empty array means no such conflict."
                }
            }),
        );
        root.insert(
            "diff_summary".to_owned(),
            serde_json::json!({
                "description": "Shared three-list JSON summary. compare --format json is a raw two-bundle edges-table diff. preflight --format json uses this shape for replacement impact: what would be gained and lost if the pin replaced the public asset, while its in-memory join and default text stay additive.",
                "added_edges": {
                    "meaning": "Raw edges or asserting sources present only in the new bundle; a single-source change is one addition and is not also removed.",
                    "fields": {
                        "from": "Raw edge from endpoint.",
                        "to": "Raw edge to endpoint.",
                        "relation": "Raw edge relation.",
                        "asserting_source": "Asserting source in the new bundle.",
                        "old_asserting_source": "Optional old asserting source, present only when an edge in both bundles changed its single source."
                    }
                },
                "removed_edges": {
                    "meaning": "Raw edges or asserting sources present only in the old bundle.",
                    "fields": {
                        "from": "Raw edge from endpoint.",
                        "to": "Raw edge to endpoint.",
                        "relation": "Raw edge relation.",
                        "asserting_source": "Asserting source in the old bundle."
                    }
                },
                "new_or_changed_conflicts": {
                    "meaning": "Unresolved conflicts introduced in the new bundle or changed in claim set or status; conflicts resolved by the evidence-kind rule are omitted.",
                    "fields": {
                        "id": "Conflict identifier.",
                        "subject": "Conflict subject.",
                        "claims": {
                            "value": "Claim value.",
                            "asserting_source": "Claim source from the conflicts table claim_source_url field."
                        }
                    }
                },
                "preflight_replacement_view": {
                    "not_a_joined_table_dump": "This is not a dump of the joined tables: preflight --format json reports replacement impact only; the in-memory join and default text report stay additive.",
                    "added_edges": "Edges the additive join introduces on local:<overlay_id>.",
                    "removed_edges": "Bundle edges whose from or to is the pinned asset id and that are not re-created on the local pin. A copied uses or describes edge that is re-created on the local pin is added on the local id and must not appear as removed on the public id.",
                    "new_or_changed_conflicts": "For a SimulationAsset pin, pin.commit is a declared_structured_field claim about the asset upstream commit, asserted by pin.source_url. It is added to the pinned asset's recorded menagerie-upstream-commit conflict, or introduces that conflict against the asset's single recorded upstream_commit when they differ. Claims are re-evaluated under the evidence-kind rule; only unresolved conflicts introduced or changed by the replacement are listed and resolved conflicts are omitted."
                }
            }),
        );
        root.insert(
            "property_notes".to_owned(),
            serde_json::json!({
                "license": "normalised to SPDX identifier (e.g. Apache-2.0); raw upstream value is kept in license_raw; unknown or missing licences are null",
                "robot_type": "robot_type stated by a dataset's meta/info.json; asserting source is info_json_url",
                "total_episodes": "episode count stated by a dataset's meta/info.json; asserting source is info_json_url",
                "total_tasks": "task count stated by a dataset's meta/info.json; asserting source is info_json_url",
                "tasks_omitted": "true when a dataset's distinct normalized tasks exceed MAX_EXPANDED_TASKS_PER_DATASET (50), so Task nodes and has_task edges are omitted while total_tasks and tasks_parquet_url remain on the Dataset node",
                "tasks_parquet_url": "meta/tasks.parquet URL asserting the tasks a dataset names via has_task edges",
                "action_names_omitted": "true when the serialized action_names value exceeded the 2,000-byte bundle cell limit and the list was omitted; asserting source is info_json_url",
                "action_names_count": "number of action names in an omitted serialized action_names list; asserting source is info_json_url",
                "action_names_bytes": "byte length of an omitted serialized action_names value; asserting source is info_json_url",
                "state_names_omitted": "true when the serialized state_names value exceeded the 2,000-byte bundle cell limit and the list was omitted; asserting source is info_json_url",
                "state_names_count": "number of state names in an omitted serialized state_names list; asserting source is info_json_url",
                "state_names_bytes": "byte length of an omitted serialized state_names value; asserting source is info_json_url"
            }),
        );
        root.insert(
            "overlay_conditions".to_owned(),
            serde_json::json!({
                "description": "The optional conditions object of a priora-local-overlay format_version 1 overlay, compared with the Dataset nodes whose recorded meta/info.json fields the rebuild ingested. preflight appends one deterministic section after its existing report: per ingested dataset (sorted by id), per stated premise in the fixed order below, one row. The pin stays required, so a pin-only overlay prints no section and keeps its existing bytes.",
                "premises": {
                    "fps": "a JSON number; the ingested node keeps the raw source text in fps and compares through the typed numeric column fps_typed, so 30 and 30.0 are equal and a different number is mismatched",
                    "camera_keys": "an array of strings; the ingested value lists the info.json feature keys whose dtype is video or image, as published",
                    "action_names": "an array of strings; the ingested value lists the info.json action feature names",
                    "state_names": "an array of strings; the ingested value lists the info.json observation.state feature names"
                },
                "aliases": "an optional object mapping a local name to the published name it means; a name matches only on exact string equality or exact equality after applying this map, never substring, prefix, case-folding, or fuzzy matching",
                "list_matching": "a list premise (camera_keys, action_names, state_names) is matched only when, after exact/alias matching, the local names and the published names are the same set: every local name claims one published name, no published name is claimed twice, no published name is left uncovered, and an empty local list matches only an empty published list; otherwise the row is unconfirmed with near-miss candidates or mismatched",
                "candidate_rule": "a published name equal to a local name after keeping only ASCII letters and digits and lowercasing them (case and punctuation differences) is a near miss, printed as a candidate line under an unconfirmed row, never matched; a row with any plainly different local or published name is mismatched and carries no candidates",
                "unasserted_premises": {
                    "order": ["units", "camera_extrinsics", "joint_ranges", "frames"],
                    "value": "a string or a number each",
                    "report": "always unconfirmed with a reason; no recorded info.json asserts these premises, so a user-stated value is never matched"
                },
                "row_fields": {
                    "status": "matched, mismatched, or unconfirmed",
                    "local": "the value the overlay states (lists as compact JSON)",
                    "published": "the value the dataset's recorded info.json asserts, with the raw fps text in parentheses for fps",
                    "alias": "one line per local name that matched through the alias map",
                    "candidate": "one line per near-miss published name, only under an unconfirmed row",
                    "reason": "why a row is unconfirmed (a premise the source asserts nothing for, or a near miss)",
                    "asserting_source": "the dataset's recorded info_json_url, the public source the premise was checked against; none only when the dataset row records no info_json_url",
                    "overlay": "local:<overlay_id>"
                }
            }),
        );
        root.insert(
            "overlay_runtime".to_owned(),
            serde_json::json!({
                "description": "The optional runtime object of a priora-local-overlay format_version 1 overlay: local runtime version strings compared with the version strings public sources assert. preflight appends one deterministic section after everything else (after the conditions section when both are stated); --runtime-json prints only this report as one JSON object. A pin-only or conditions-only overlay prints no runtime section and keeps its existing bytes.",
                "values": "each runtime key maps to a non-empty string; aliases is an optional object mapping a local version string to the public version string it means",
                "compared_properties": {
                    "codebase_version": "Dataset codebase_version, for every Dataset that stores it and the pinned Dataset; asserting_source is the dataset's info_json_url",
                    "environment_version": "SimulationEvaluation environment_version, for every SimulationEvaluation that stores it; asserting_source is the evaluation's source_url"
                },
                "matching": "matched only on exact string equality, or exact equality after the alias map; otherwise mismatched. A stored concatenated string is compared whole: no substring, prefix, range, case-folding, or component matching",
                "unconfirmed": "a missing public value (no asserting_source), a public value with no recorded source URL, and any runtime key that names no stored public property (for example a bare simulator version) are unconfirmed, never matched",
                "row_fields": {
                    "node": "{id, kind}: the public Dataset or SimulationEvaluation",
                    "premise": "the runtime key",
                    "status": "matched, mismatched, or unconfirmed",
                    "local": "the overlay string",
                    "public": "the stored public string, when present",
                    "alias": "local -> public, only when the alias map produced the match",
                    "asserting_source": "the public source URL, only when the public value exists",
                    "reason": "why the row is unconfirmed",
                    "unresolved_conflict_ids": "unresolved conflicts disputing that node; they stay visible and never change a status"
                }
            }),
        );
    }
    Ok(doc)
}

pub(crate) fn print_committed_lineage_schema() -> Result<String, String> {
    let doc = agent_lineage_schema_json()?;
    let text = serde_json::to_string(&doc)
        .map_err(|error| format!("error: cannot serialize lineage schema JSON: {error}"))?;
    Ok(format!("{text}\n"))
}

pub(crate) fn check_snapshot(snapshot_path: &str, schema_path: &str) -> Result<String, String> {
    let snapshot = fs::read_to_string(snapshot_path)
        .map_err(|error| format!("error: cannot read snapshot '{snapshot_path}': {error}"))?;
    let schema = fs::read_to_string(schema_path)
        .map_err(|error| format!("error: cannot read schema '{schema_path}': {error}"))?;
    check_texts(&snapshot, &schema)
}
