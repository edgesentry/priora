//! Minimal local CLI: `list` renders a snapshot, `check` validates one against a schema,
//! `emit` writes one back out with deterministic bytes, and `traverse` walks the lineage
//! graph of a robot id on the in-memory Relate engine.
//! The binary name `priora` is provisional: the product name is undecided.

use std::collections::BTreeMap;
use std::fs;

use relate::{Database, Value};

const USAGE: &str = "\
priora (provisional CLI name; product name undecided)

Usage: priora [OPTIONS]
       priora list <SNAPSHOT.json>
       priora check <SNAPSHOT.json> <SCHEMA.json>
       priora emit <IN.json> <OUT.json>
       priora traverse <SNAPSHOT.json> <ROBOT_ID>

Commands:
  list <SNAPSHOT.json>                  List nodes, edges, and conflicts from a local snapshot
  check <SNAPSHOT.json> <SCHEMA.json>   Fail unless the snapshot conforms to the schema (exit 2)
  emit <IN.json> <OUT.json>              Write the snapshot JSON back out, byte-identical on every run
  traverse <SNAPSHOT.json> <ROBOT_ID>   List the SimulationAsset/Dataset/Model nodes linked to a
                                        robot id, each connecting edge's asserting_source, and the
                                        unresolved conflicts, on the in-memory Relate engine

Options:
  -h, --help     Print usage and exit
  -V, --version  Print version and exit
";

// Snapshot envelope keys; everything else must be an ontology property or a violation.
const SNAPSHOT_TOP_LEVEL_KEYS: [&str; 3] = ["nodes", "edges", "conflicts"];
const NODE_ENVELOPE_KEYS: [&str; 2] = ["id", "kind"];
const EDGE_ENVELOPE_KEYS: [&str; 4] = ["from", "to", "relation", "asserting_source"];

// A tiny JSON reader keeps the CLI dependency-free: no crates to fetch and no network use.
#[allow(dead_code)]
#[derive(Debug)]
enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(value) => Some(value),
            _ => None,
        }
    }

    fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(values) => Some(values),
            _ => None,
        }
    }

    fn as_obj(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(entries) => Some(entries),
            _ => None,
        }
    }
}

fn utf8_width(byte: u8) -> Option<usize> {
    match byte {
        0x00..=0x7f => Some(1),
        0xc0..=0xdf => Some(2),
        0xe0..=0xef => Some(3),
        0xf0..=0xf7 => Some(4),
        _ => None,
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn parse(mut self) -> Result<Json, String> {
        self.space();
        let value = self.value()?;
        self.space();
        if self.pos != self.bytes.len() {
            return Err(format!("unexpected trailing data at byte {}", self.pos));
        }
        Ok(value)
    }

    fn space(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.space();
        match self.bytes.get(self.pos).copied() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Json::Str),
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(format!("invalid JSON at byte {}", self.pos)),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(())
        } else {
            Err(format!("invalid JSON at byte {}", self.pos))
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        while let Some(byte) = self.bytes.get(self.pos).copied() {
            if byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E') {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(Json::Num(
            String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned(),
        ))
    }

    fn string(&mut self) -> Result<String, String> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        loop {
            let byte = *self
                .bytes
                .get(self.pos)
                .ok_or_else(|| "unterminated JSON string".to_owned())?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escaped = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| "unterminated JSON escape".to_owned())?;
                    self.pos += 1;
                    match escaped {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let end = self.pos + 4;
                            if end > self.bytes.len() {
                                return Err("truncated unicode escape".to_owned());
                            }
                            let digits = std::str::from_utf8(&self.bytes[self.pos..end])
                                .map_err(|_| "bad unicode escape".to_owned())?;
                            let code = u32::from_str_radix(digits, 16)
                                .map_err(|_| "bad unicode escape".to_owned())?;
                            let ch = char::from_u32(code)
                                .ok_or_else(|| "bad unicode escape".to_owned())?;
                            out.push(ch);
                            self.pos = end;
                        }
                        _ => return Err(format!("unknown JSON escape at byte {}", self.pos - 1)),
                    }
                }
                b if b < 0x80 => out.push(b as char),
                byte => {
                    let width = utf8_width(byte)
                        .ok_or_else(|| "invalid UTF-8 in JSON string".to_owned())?;
                    let start = self.pos - 1;
                    let end = start + width;
                    if end > self.bytes.len() {
                        return Err("invalid UTF-8 in JSON string".to_owned());
                    }
                    let piece = std::str::from_utf8(&self.bytes[start..end])
                        .map_err(|_| "invalid UTF-8 in JSON string".to_owned())?;
                    out.push_str(piece);
                    self.pos = end;
                }
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.pos += 1; // [
        let mut items = Vec::new();
        loop {
            self.space();
            match self.bytes.get(self.pos).copied() {
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                Some(b',') => self.pos += 1,
                None => return Err("unterminated JSON array".to_owned()),
                _ => items.push(self.value()?),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.pos += 1; // {
        let mut entries = Vec::new();
        loop {
            self.space();
            match self.bytes.get(self.pos).copied() {
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(entries));
                }
                Some(b',') => self.pos += 1,
                None => return Err("unterminated JSON object".to_owned()),
                _ => {}
            }
            self.space();
            if self.bytes.get(self.pos).copied() != Some(b'"') {
                return Err(format!("expected object key at byte {}", self.pos));
            }
            let key = self.string()?;
            self.space();
            if self.bytes.get(self.pos).copied() != Some(b':') {
                return Err(format!("expected ':' at byte {}", self.pos));
            }
            self.pos += 1;
            let value = self.value()?;
            entries.push((key, value));
        }
    }
}

fn text<'a>(value: &'a Json, key: &str, place: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| format!("missing '{key}' in {place}"))
}

fn render_value(value: &Json) -> String {
    match value {
        Json::Null => "null".to_owned(),
        Json::Bool(true) => "true".to_owned(),
        Json::Bool(false) => "false".to_owned(),
        Json::Num(number) => number.clone(),
        Json::Str(text) => text.clone(),
        Json::Arr(items) => {
            let parts: Vec<String> = items.iter().map(render_value).collect();
            format!("[{}]", parts.join(", "))
        }
        Json::Obj(entries) => {
            let parts: Vec<String> = entries
                .iter()
                .map(|(key, value)| format!("{key}: {}", render_value(value)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

fn render(doc: &Json) -> Result<String, String> {
    let mut out = String::new();

    let nodes = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .ok_or("fixture is missing a 'nodes' array")?;
    out.push_str("Nodes:\n");
    for node in nodes {
        let id = text(node, "id", "node")?;
        let label = text(node, "label", "node")?;
        out.push_str(&format!("  [{id}] {label}\n"));
        // The header line shows id and label; every other key is printed in fixture order.
        if let Json::Obj(entries) = node {
            for (key, value) in entries {
                if key == "id" || key == "label" {
                    continue;
                }
                out.push_str(&format!("    {key}: {}\n", render_value(value)));
            }
        }
    }

    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .ok_or("fixture is missing an 'edges' array")?;
    out.push_str("Edges:\n");
    for edge in edges {
        let from = text(edge, "from", "edge")?;
        let to = text(edge, "to", "edge")?;
        let relation = text(edge, "relation", "edge")?;
        let asserting = text(edge, "asserting_source", "edge")?;
        out.push_str(&format!("  [{from}] --{relation}--> [{to}]\n"));
        out.push_str(&format!("    asserting_source: {asserting}\n"));
    }

    out.push_str(&render_conflicts(doc)?);
    Ok(out)
}

// The conflicts block, printed verbatim by both `list` and `traverse`, so a
// walk answer never differs from a listing in how unresolved conflicts read.
fn render_conflicts(doc: &Json) -> Result<String, String> {
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .ok_or("fixture is missing a 'conflicts' array")?;
    let mut out = String::new();
    out.push_str("Conflicts:\n");
    for conflict in conflicts {
        let id = text(conflict, "id", "conflict")?;
        let subject = text(conflict, "subject", "conflict")?;
        let status = text(conflict, "status", "conflict")?;
        out.push_str(&format!("  [{id}] {subject}\n"));
        out.push_str(&format!("    status: {status}\n"));
        let claims = conflict
            .get("claims")
            .and_then(Json::as_arr)
            .ok_or("conflict is missing a 'claims' array")?;
        for claim in claims {
            let value = text(claim, "value", "claim")?;
            let source = text(claim, "source_url", "claim")?;
            out.push_str(&format!("    claim: {value}\n"));
            out.push_str(&format!("      source_url: {source}\n"));
        }
    }
    Ok(out)
}

// Deterministic JSON writer: the mirror of the parser above. Objects keep their
// input key order and arrays their input order (the parser stores both in Vecs,
// never in a HashMap), numbers keep their source text, and the shape is fixed:
// two-space indent, ": " after each key, empty arrays and objects inline, and a
// single newline at EOF. No timestamp, hostname, or random id is added, so the
// same parse always yields the same bytes.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", control as u32))
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn write_json(value: &Json, indent: usize, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Num(number) => out.push_str(number),
        Json::Str(text) => out.push_str(&json_string(text)),
        Json::Arr(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                out.push_str(&" ".repeat(indent + 2));
                write_json(item, indent + 2, out);
                if index + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&" ".repeat(indent));
            out.push(']');
        }
        Json::Obj(entries) => {
            if entries.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (index, (key, value)) in entries.iter().enumerate() {
                out.push_str(&" ".repeat(indent + 2));
                out.push_str(&json_string(key));
                out.push_str(": ");
                write_json(value, indent + 2, out);
                if index + 1 < entries.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&" ".repeat(indent));
            out.push('}');
        }
    }
}

fn serialize_snapshot(doc: &Json) -> String {
    let mut out = String::new();
    write_json(doc, 0, &mut out);
    out.push('\n');
    out
}

fn list_snapshot(path: &str) -> Result<String, String> {
    let raw = fs::read_to_string(path)
        .map_err(|error| format!("error: cannot read fixture '{path}': {error}"))?;
    let doc = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid fixture '{path}': {error}"))?;
    render(&doc)
}

// `emit` reads a snapshot, parses it once, and writes the serializer's bytes
// back out. It adds nothing, so two runs on the same input write equal files.
fn emit_snapshot(input_path: &str, output_path: &str) -> Result<String, String> {
    let raw = fs::read_to_string(input_path)
        .map_err(|error| format!("error: cannot read snapshot '{input_path}': {error}"))?;
    let doc = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid snapshot '{input_path}': {error}"))?;
    let out = serialize_snapshot(&doc);
    fs::write(output_path, out)
        .map_err(|error| format!("error: cannot write snapshot '{output_path}': {error}"))?;
    Ok(String::new())
}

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
fn cypher_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

// A snapshot node as a Relate property map: `id` becomes `snapshot_id` (how
// edges and the anchor reference nodes), `kind` becomes the label, and every
// other scalar property is carried over. Arrays, objects, and null are not
// ontology properties (the schema models no such datatypes) and are skipped.
// `snapshot_id` itself is reserved for the node `id`, so a node that already
// carries a JSON property of that name is refused with an error naming it,
// never silently overwritten (issue #14).
fn node_params(node: &Json, name: &str) -> Result<BTreeMap<String, Value>, String> {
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
fn first_label(value: &Value) -> Option<&str> {
    match value {
        Value::List(labels) => labels.first().and_then(Value::as_string),
        _ => None,
    }
}

fn traverse_snapshot(path: &str, robot_id: &str) -> Result<String, String> {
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
            let query = format!(
                "MATCH (a {{snapshot_id: $from}}), (b {{snapshot_id: $to}}) \
                 CREATE (a)-[:{} {{asserting_source: $src}}]->(b)",
                cypher_ident(relation)
            );
            let params = BTreeMap::from([
                ("from".to_owned(), Value::String(from.into())),
                ("to".to_owned(), Value::String(to.into())),
                ("src".to_owned(), Value::String(source.into())),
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

// Only the schema.json parts the checker reads: each label's allowed properties
// (name -> datatype) and each relationship's from/to classes. Ontographia emits
// no `required` field, so a missing property never fails the check.
struct ClassSchema {
    properties: Vec<(String, String)>,
}

struct LineageSchema {
    labels: Vec<(String, ClassSchema)>,
    relationships: Vec<(String, Option<String>, Option<String>)>,
}

impl ClassSchema {
    fn datatype(&self, property: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(name, _)| name.as_str() == property)
            .map(|(_, datatype)| datatype.as_str())
    }
}

impl LineageSchema {
    fn class(&self, kind: &str) -> Option<&ClassSchema> {
        self.labels
            .iter()
            .find(|(name, _)| name.as_str() == kind)
            .map(|(_, class)| class)
    }

    fn relationship(&self, name: &str) -> Option<(Option<&str>, Option<&str>)> {
        self.relationships
            .iter()
            .find(|(rel, _, _)| rel.as_str() == name)
            .map(|(_, from, to)| (from.as_deref(), to.as_deref()))
    }
}

fn read_schema(doc: &Json) -> Result<LineageSchema, String> {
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
fn datatype_violation(value: &Json, datatype: &str) -> Option<&'static str> {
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

fn looks_like_datetime(text: &str) -> bool {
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

    // Node ids and kinds in fixture order, for edge endpoint checks.
    let mut nodes: Vec<(String, Option<String>)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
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

    violations
}

fn check_node(
    node: &Json,
    index: usize,
    schema: &LineageSchema,
    seen: &mut Vec<String>,
    nodes: &mut Vec<(String, Option<String>)>,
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
            if seen.iter().any(|seen| seen.as_str() == id) {
                violations.push(format!("{name}: duplicate id '{id}'"));
            } else {
                seen.push(id.to_owned());
            }
            node_id = Some(id.to_owned());
        }
        Some(_) => violations.push(format!("{name}: 'id' must be a string")),
    }

    let kind = match node.get("kind") {
        None => {
            violations.push(format!("{name}: missing 'kind'"));
            None
        }
        Some(Json::Str(kind)) => Some(kind),
        Some(_) => {
            violations.push(format!("{name}: 'kind' must be a string"));
            None
        }
    };
    if let Some(id) = node_id {
        nodes.push((id, kind.map(|kind| kind.to_owned())));
    }

    let Some(kind) = kind else { return };
    let Some(class) = schema.class(kind) else {
        violations.push(format!("{name}: unknown kind '{kind}'"));
        return;
    };
    if let Json::Obj(entries) = node {
        for (key, value) in entries {
            if NODE_ENVELOPE_KEYS.contains(&key.as_str()) {
                continue;
            }
            match class.datatype(key) {
                None => violations.push(format!("{name}: unknown property '{key}'")),
                Some(datatype) => {
                    if let Some(rule) = datatype_violation(value, datatype) {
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
    nodes: &[(String, Option<String>)],
    violations: &mut Vec<String>,
) {
    let name = format!("edge {}", index + 1);
    let from = edge_text(edge, "from", &name, violations);
    let to = edge_text(edge, "to", &name, violations);
    let relation = edge_text(edge, "relation", &name, violations);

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
    nodes: &[(String, Option<String>)],
    violations: &mut Vec<String>,
) {
    let Some(id) = id else { return };
    let Some(node) = nodes.iter().find(|(node_id, _)| node_id.as_str() == id) else {
        violations.push(format!("{name}: '{side}' endpoint '{id}' not found"));
        return;
    };
    if let (Some(expected), Some(kind)) = (expected, node.1.as_deref()) {
        if kind != expected {
            violations.push(format!(
                "{name}: '{side}' endpoint '{id}' has kind '{kind}', expected '{expected}'"
            ));
        }
    }
}

fn check_texts(snapshot: &str, schema: &str) -> Result<String, String> {
    let doc = Parser::new(snapshot)
        .parse()
        .map_err(|error| format!("error: invalid snapshot JSON: {error}"))?;
    let schema_doc = Parser::new(schema)
        .parse()
        .map_err(|error| format!("error: invalid schema JSON: {error}"))?;
    let lineage = read_schema(&schema_doc)?;
    let violations = conformance_violations(&doc, &lineage);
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
    let mut message = String::from("error: snapshot does not conform to schema\n");
    for violation in &violations {
        message.push_str("  ");
        message.push_str(violation);
        message.push('\n');
    }
    Err(message)
}

fn check_snapshot(snapshot_path: &str, schema_path: &str) -> Result<String, String> {
    let snapshot = fs::read_to_string(snapshot_path)
        .map_err(|error| format!("error: cannot read snapshot '{snapshot_path}': {error}"))?;
    let schema = fs::read_to_string(schema_path)
        .map_err(|error| format!("error: cannot read schema '{schema_path}': {error}"))?;
    check_texts(&snapshot, &schema)
}

fn run(args: &[String]) -> Result<String, String> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        return Ok(USAGE.to_owned());
    }
    if args.iter().any(|arg| arg == "-V" || arg == "--version") {
        return Ok(format!("priora {}\n", env!("CARGO_PKG_VERSION")));
    }
    match args.first().map(String::as_str) {
        None => Ok(USAGE.to_owned()),
        Some("list") => {
            if args.len() != 2 {
                return Err(format!(
                    "error: 'list' needs exactly one local fixture path\n\n{USAGE}"
                ));
            }
            list_snapshot(&args[1])
        }
        Some("check") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'check' needs exactly two local paths: a snapshot JSON and a schema JSON\n\n{USAGE}"
                ));
            }
            check_snapshot(&args[1], &args[2])
        }
        Some("emit") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'emit' needs exactly two local paths: an input snapshot JSON and an output snapshot JSON\n\n{USAGE}"
                ));
            }
            emit_snapshot(&args[1], &args[2])
        }
        Some("traverse") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'traverse' needs exactly two arguments: a local snapshot JSON and a robot id\n\n{USAGE}"
                ));
            }
            traverse_snapshot(&args[1], &args[2])
        }
        Some(other) => Err(format!("error: unexpected argument '{other}'\n\n{USAGE}")),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => print!("{output}"),
        Err(message) => {
            eprint!("{message}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod helper_tests;
#[cfg(test)]
mod tests {
    use super::*;

    const REPO_URL: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace";
    const INFO_URL: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json";
    const RETRIEVED: &str = "2026-12-01T10:38:30Z";

    // The pinned public values issue #19 commits: the SO-ARM100 repository
    // Robot whose LICENSE states Apache-2.0, and the arash2060 pretrain
    // dataset whose info.json declares robot_type so101_follower and so
    // asserts the single `uses` edge. Both were retrieved together, so one
    // retrieval time covers both new nodes.
    const ROBOT_URL: &str =
        "https://github.com/TheRobotStudio/SO-ARM100/tree/141aea7bcac2744d92998e30268c413202a56f96";
    const ROBOT_LABEL: &str = "SO-101 follower arm (SO-ARM100 open hardware repository)";
    const DATASET2_URL: &str =
        "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1";
    const DATASET2_INFO_URL: &str = "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1/blob/d9fd943b692b8c10ad07017377f65162a9d3d661/meta/info.json";
    const PINNED_RETRIEVED: &str = "2026-12-02T02:28:25Z";

    // The pinned public values issue #20 commits: the Menagerie
    // robotstudio_so101 SimulationAsset — a robot description (MJCF) whose
    // README and directory LICENSE state Apache License 2.0 — describing the
    // SO-ARM100 Robot already committed, plus the upstream-commit
    // disagreement that same README writes: two different SHAs for the MJCF
    // it derives from, on one page, with no winner.
    const ASSET_ID: &str = "robotstudio_so101";
    const ASSET_LABEL: &str = "The Robot Studio SO101 Description (MJCF)";
    const ASSET_RETRIEVED: &str = "2026-12-02T10:02:43Z";
    const MENAGERIE_TREE_URL: &str = "https://github.com/google-deepmind/mujoco_menagerie/tree/79a68d43c43bf2a2b281495be4c0fe7759506db2/robotstudio_so101";
    const MENAGERIE_README_URL: &str = "https://github.com/google-deepmind/mujoco_menagerie/blob/79a68d43c43bf2a2b281495be4c0fe7759506db2/robotstudio_so101/README.md";
    const OVERVIEW_CLAIM: &str =
        "608122e9ac330a753735f2e18aee73338e9ac407 (Overview link to so101_new_calib.xml)";
    const DERIVATION_CLAIM: &str =
        "aec17bbc256d1a7342d53aaa4950595d4c30b40d (MJCF derivation step 1)";

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn fixture_path() -> String {
        format!("{}/fixtures/snapshot.json", env!("CARGO_MANIFEST_DIR"))
    }

    fn schema_path() -> String {
        format!("{}/schema.json", env!("CARGO_MANIFEST_DIR"))
    }

    // Unique per-test tags plus the process id keep parallel tests inside one
    // `cargo test` run, and concurrent `cargo test` runs, from colliding in the
    // shared temp directory.
    fn temp_path(tag: &str) -> String {
        format!(
            "{}/priora-emit-{}-{tag}.json",
            std::env::temp_dir().display(),
            std::process::id()
        )
    }

    // Emit the committed fixture once and return the path of the emitted file.
    fn emitted_fixture(tag: &str) -> String {
        let fixture = fixture_path();
        let out = temp_path(tag);
        run(&args(&["emit", fixture.as_str(), out.as_str()]))
            .expect("emit of the committed fixture should succeed");
        out
    }

    fn listing() -> String {
        let path = fixture_path();
        run(&args(&["list", path.as_str()])).expect("committed fixture should list")
    }

    // Build a mutated snapshot from the committed fixture so the check tests
    // also notice fixture drift. No mutations are written to disk.
    fn mutated_fixture(replacements: &[(&str, &str)]) -> String {
        let mut text =
            fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
        for (from, to) in replacements {
            assert!(
                text.contains(from),
                "committed fixture must contain '{from}'"
            );
            text = text.replace(from, to);
        }
        text
    }

    fn check_snapshot_texts(snapshot: &str) -> Result<String, String> {
        let schema =
            fs::read_to_string(schema_path()).expect("committed schema should be readable");
        check_texts(snapshot, &schema)
    }

    // The committed fixture, parsed once for a test that pins its facts.
    fn committed_doc() -> Json {
        let raw = fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
        Parser::new(&raw)
            .parse()
            .expect("committed fixture should be valid JSON")
    }

    // How many committed nodes record a license; the listing must print
    // exactly that many `license:` lines, neither more nor fewer.
    fn committed_license_count() -> usize {
        committed_doc()
            .get("nodes")
            .and_then(Json::as_arr)
            .expect("nodes array")
            .iter()
            .filter(|node| node.get("license").is_some())
            .count()
    }

    #[test]
    fn help_prints_usage() {
        let output = run(&args(&["--help"])).expect("--help should succeed");
        assert!(output.contains("Usage: priora"), "{output}");
        assert!(output.contains("priora list"), "{output}");
        assert!(output.contains("priora check"), "{output}");
        assert!(output.contains("priora traverse"), "{output}");
    }

    #[test]
    fn short_help_prints_usage() {
        let output = run(&args(&["-h"])).expect("-h should succeed");
        assert_eq!(output, USAGE);
    }

    #[test]
    fn no_args_prints_usage() {
        assert_eq!(run(&[]).expect("no args should succeed"), USAGE);
    }

    #[test]
    fn version_prints_version() {
        let output = run(&args(&["--version"])).expect("--version should succeed");
        assert!(output.contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn unknown_argument_is_an_error() {
        let error = run(&args(&["--unknown"])).expect_err("unknown arg should fail");
        assert!(error.contains("unexpected argument"));
        assert!(error.contains("Usage:"));
    }

    #[test]
    fn listing_shows_the_committed_nodes_and_edges() {
        let output = listing();
        let expected = format!(
            "Nodes:\n  [1] lerobot/svla_so101_pickplace dataset\n    kind: Dataset\n    \
             source_url: {REPO_URL}\n    retrieved_at: {RETRIEVED}\n    license: apache-2.0\n    \
             info_json_url: {INFO_URL}\n    codebase_version: v3.0\n  [SO-101] {ROBOT_LABEL}\n    \
             kind: Robot\n    source_url: {ROBOT_URL}\n    retrieved_at: {PINNED_RETRIEVED}\n    \
             license: Apache-2.0\n  [2] arash2060/so101-generalist-pretrain-v1 dataset\n    \
             kind: Dataset\n    source_url: {DATASET2_URL}\n    retrieved_at: {PINNED_RETRIEVED}\n    \
             license: apache-2.0\n    info_json_url: {DATASET2_INFO_URL}\n    \
             codebase_version: v3.0\n  [{ASSET_ID}] {ASSET_LABEL}\n    kind: SimulationAsset\n    \
             source_url: {MENAGERIE_TREE_URL}\n    retrieved_at: {ASSET_RETRIEVED}\n    \
             license: Apache-2.0\n    format: MJCF\nEdges:\n  [2] --uses--> [SO-101]\n    \
             asserting_source: {DATASET2_INFO_URL}\n  [{ASSET_ID}] --describes--> [SO-101]\n    \
             asserting_source: {MENAGERIE_TREE_URL}\n{}",
            committed_conflicts_block()
        );
        assert_eq!(output, expected);
    }

    #[test]
    fn listing_shows_conflict_and_both_source_urls() {
        let output = listing();
        assert!(output.contains("Conflicts:"), "{output}");
        assert!(
            output.contains("robot type of lerobot/svla_so101_pickplace"),
            "{output}"
        );
        assert!(
            output.contains("SO-101 (repository name implies SO-101)"),
            "{output}"
        );
        assert!(
            output.contains("so100_follower (meta/info.json declares robot_type so100_follower)"),
            "{output}"
        );
        assert!(output.contains(REPO_URL), "{output}");
        assert!(output.contains(INFO_URL), "{output}");
    }

    #[test]
    fn listing_marks_conflict_unresolved_without_a_winner() {
        let output = listing();
        assert!(output.contains("status: unresolved"), "{output}");
        assert!(!output.to_ascii_lowercase().contains("winner"), "{output}");
    }

    #[test]
    fn license_is_listed_only_when_the_source_states_one() {
        let output = listing();
        // Licenses, each stated by its recorded source: the two dataset
        // cards say apache-2.0, the SO-ARM100 repository's LICENSE file at
        // the pinned commit is the Apache License 2.0, and the Menagerie
        // model README states Apache License 2.0 for its MJCF description.
        // The count comes from the parsed snapshot, so a node whose source
        // states no license never breaks the listing contract.
        assert!(output.contains("license: apache-2.0"), "{output}");
        assert!(output.contains("license: Apache-2.0"), "{output}");
        assert_eq!(
            output.matches("license:").count(),
            committed_license_count(),
            "{output}"
        );
        assert!(
            !output.to_ascii_lowercase().contains("unspecified"),
            "{output}"
        );
    }

    #[test]
    fn committed_fixture_pins_the_committed_nodes_edges_and_their_order() {
        // The committed facts issues #19 and #20 pin: node order 1, SO-101,
        // 2, robotstudio_so101; the SO-ARM100 Robot whose source states its
        // license; the arash2060 dataset that `uses` it; the Menagerie
        // SimulationAsset whose README asserts it `describes` the same
        // Robot; edge order `uses` then `describes`; conflict order
        // dataset-robot-type then menagerie-upstream-commit; and no other
        // node, edge, or conflict.
        let doc = committed_doc();
        let nodes = doc
            .get("nodes")
            .and_then(Json::as_arr)
            .expect("nodes array");
        let ids: Vec<&str> = nodes
            .iter()
            .map(|node| text(node, "id", "node").expect("node id"))
            .collect();
        assert_eq!(
            ids,
            ["1", "SO-101", "2", ASSET_ID],
            "node order is part of the committed bytes"
        );

        let first = &nodes[0];
        assert_eq!(text(first, "kind", "node").expect("kind"), "Dataset");
        assert_eq!(
            text(first, "source_url", "node").expect("source_url"),
            REPO_URL
        );
        assert_eq!(
            text(first, "retrieved_at", "node").expect("retrieved_at"),
            RETRIEVED
        );
        assert_eq!(
            text(first, "info_json_url", "node").expect("info_json_url"),
            INFO_URL
        );
        assert_eq!(
            text(first, "codebase_version", "node").expect("codebase_version"),
            "v3.0"
        );

        let robot = &nodes[1];
        assert_eq!(text(robot, "kind", "node").expect("kind"), "Robot");
        assert_eq!(text(robot, "label", "node").expect("label"), ROBOT_LABEL);
        assert_eq!(
            text(robot, "source_url", "node").expect("source_url"),
            ROBOT_URL
        );
        assert_eq!(
            text(robot, "retrieved_at", "node").expect("retrieved_at"),
            PINNED_RETRIEVED
        );
        // The license is recorded because the source states one; nothing is
        // invented for nodes whose source states none.
        assert_eq!(
            text(robot, "license", "node").expect("license"),
            "Apache-2.0"
        );

        let second = &nodes[2];
        assert_eq!(text(second, "kind", "node").expect("kind"), "Dataset");
        assert_eq!(
            text(second, "label", "node").expect("label"),
            "arash2060/so101-generalist-pretrain-v1 dataset"
        );
        assert_eq!(
            text(second, "source_url", "node").expect("source_url"),
            DATASET2_URL
        );
        assert_eq!(
            text(second, "retrieved_at", "node").expect("retrieved_at"),
            PINNED_RETRIEVED
        );
        assert_eq!(
            text(second, "license", "node").expect("license"),
            "apache-2.0"
        );
        assert_eq!(
            text(second, "info_json_url", "node").expect("info_json_url"),
            DATASET2_INFO_URL
        );
        assert_eq!(
            text(second, "codebase_version", "node").expect("codebase_version"),
            "v3.0"
        );

        // The SimulationAsset the Menagerie tree page asserts: source URL,
        // retrieval time, the license its README states, and the MJCF
        // format. Only these properties; no videos, weights, or meshes.
        let asset = &nodes[3];
        assert_eq!(
            text(asset, "kind", "node").expect("kind"),
            "SimulationAsset"
        );
        assert_eq!(text(asset, "label", "node").expect("label"), ASSET_LABEL);
        assert_eq!(
            text(asset, "source_url", "node").expect("source_url"),
            MENAGERIE_TREE_URL
        );
        assert_eq!(
            text(asset, "retrieved_at", "node").expect("retrieved_at"),
            ASSET_RETRIEVED
        );
        assert_eq!(
            text(asset, "license", "node").expect("license"),
            "Apache-2.0"
        );
        assert_eq!(text(asset, "format", "node").expect("format"), "MJCF");

        // No node resolves the robot-type conflict by carrying a robot_type.
        for node in nodes {
            assert!(
                node.get("robot_type").is_none(),
                "the robot-type conflict must not be resolved by a property"
            );
        }

        // The committed edges, in order and exactly these: the arash2060
        // dataset's `uses` edge and the Menagerie asset's `describes` edge.
        // An edge that picked one of the two cited upstream commits, or
        // touched dataset "1", would fail this pin.
        let edges = doc
            .get("edges")
            .and_then(Json::as_arr)
            .expect("edges array");
        let edge_facts: Vec<(&str, &str, &str, &str)> = edges
            .iter()
            .map(|edge| {
                (
                    text(edge, "from", "edge").expect("from"),
                    text(edge, "to", "edge").expect("to"),
                    text(edge, "relation", "edge").expect("relation"),
                    text(edge, "asserting_source", "edge").expect("asserting_source"),
                )
            })
            .collect();
        assert_eq!(
            edge_facts,
            vec![
                ("2", "SO-101", "uses", DATASET2_INFO_URL),
                (ASSET_ID, "SO-101", "describes", MENAGERIE_TREE_URL),
            ],
            "edge order and facts are part of the committed bytes"
        );

        // The committed conflicts, in order: the dataset's robot type, then
        // the Menagerie upstream commit; neither resolves anything.
        let conflicts = doc
            .get("conflicts")
            .and_then(Json::as_arr)
            .expect("conflicts array");
        let conflict_ids: Vec<&str> = conflicts
            .iter()
            .map(|conflict| text(conflict, "id", "conflict").expect("conflict id"))
            .collect();
        assert_eq!(
            conflict_ids,
            ["dataset-robot-type", "menagerie-upstream-commit"],
            "conflict order is part of the committed bytes"
        );
    }

    #[test]
    fn every_committed_edge_source_is_recorded_on_an_endpoint_node() {
        // An edge may assert only what one of its endpoint nodes records:
        // every asserting_source must be the source_url or info_json_url of
        // the edge's `from` or `to` node, so no committed edge can cite a URL
        // the snapshot does not carry.
        let doc = committed_doc();
        let nodes = doc
            .get("nodes")
            .and_then(Json::as_arr)
            .expect("nodes array");

        fn recorded_urls<'a>(nodes: &'a [Json], id: &str) -> Vec<&'a str> {
            let node = nodes
                .iter()
                .find(|node| {
                    text(node, "id", "node")
                        .map(|found| found == id)
                        .unwrap_or(false)
                })
                .unwrap_or_else(|| panic!("edge endpoint '{id}' must be a committed node"));
            ["source_url", "info_json_url"]
                .iter()
                .filter_map(|key| node.get(key).and_then(Json::as_str))
                .collect()
        }

        let edges = doc
            .get("edges")
            .and_then(Json::as_arr)
            .expect("edges array");
        assert!(
            !edges.is_empty(),
            "the committed fixture must assert at least one edge"
        );
        for edge in edges {
            let from = text(edge, "from", "edge").expect("from");
            let to = text(edge, "to", "edge").expect("to");
            let source = text(edge, "asserting_source", "edge").expect("asserting_source");
            let mut endpoints = recorded_urls(nodes, from);
            endpoints.extend(recorded_urls(nodes, to));
            assert!(
                endpoints.contains(&source),
                "edge '{from}'->'{to}' asserts '{source}', which no endpoint node records"
            );
        }
    }

    #[test]
    fn no_committed_edge_touches_the_dataset_named_in_a_conflict_claim() {
        // A conflict claim is not an assertion: the dataset the committed
        // conflict names (node "1", by either claim URL) must carry no edge,
        // even though the conflict mentions SO-101. That a committed edge's
        // endpoints are Robot/Dataset/Model/SimulationAsset of the ontology
        // is `check`'s job, covered by the conformance test below.
        let doc = committed_doc();
        let nodes = doc
            .get("nodes")
            .and_then(Json::as_arr)
            .expect("nodes array");
        let conflicts = doc
            .get("conflicts")
            .and_then(Json::as_arr)
            .expect("conflicts array");

        let mut named: Vec<&str> = Vec::new();
        for conflict in conflicts {
            let claims = conflict
                .get("claims")
                .and_then(Json::as_arr)
                .expect("claims array");
            for claim in claims {
                let claim_url = text(claim, "source_url", "claim").expect("claim source_url");
                for node in nodes {
                    let id = text(node, "id", "node").expect("node id");
                    let mut recorded = ["source_url", "info_json_url"]
                        .iter()
                        .filter_map(|key| node.get(key).and_then(Json::as_str));
                    if recorded.any(|url| url == claim_url) && !named.contains(&id) {
                        named.push(id);
                    }
                }
            }
        }
        assert_eq!(
            named,
            ["1"],
            "only dataset '1' is named by a conflict claim"
        );

        let edges = doc
            .get("edges")
            .and_then(Json::as_arr)
            .expect("edges array");
        for edge in edges {
            let from = text(edge, "from", "edge").expect("from");
            let to = text(edge, "to", "edge").expect("to");
            assert!(
                !named.contains(&from),
                "a conflict claim names '{from}'; a name is not an assertion, so no edge may touch it"
            );
            assert!(
                !named.contains(&to),
                "a conflict claim names '{to}'; a name is not an assertion, so no edge may touch it"
            );
        }
    }

    #[test]
    fn committed_conflict_stays_unresolved_with_both_claims() {
        let doc = committed_doc();
        let conflicts = doc
            .get("conflicts")
            .and_then(Json::as_arr)
            .expect("conflicts array");
        let conflict = conflicts
            .iter()
            .find(|conflict| {
                text(conflict, "id", "conflict")
                    .map(|id| id == "dataset-robot-type")
                    .unwrap_or(false)
            })
            .expect("the dataset-robot-type conflict must stay committed");
        assert_eq!(
            text(conflict, "status", "conflict").expect("status"),
            "unresolved"
        );
        assert!(conflict.get("winner").is_none());
        let claims = conflict
            .get("claims")
            .and_then(Json::as_arr)
            .expect("claims array");
        assert_eq!(claims.len(), 2);
        let claim_urls: Vec<&str> = claims
            .iter()
            .map(|claim| text(claim, "source_url", "claim").expect("claim source_url"))
            .collect();
        assert!(
            claim_urls.contains(&REPO_URL),
            "the repository claim URL must stay: {claim_urls:?}"
        );
        assert!(
            claim_urls.contains(&INFO_URL),
            "the info.json claim URL must stay: {claim_urls:?}"
        );
        for claim in claims {
            assert!(
                claim.get("winner").is_none(),
                "no claim may be marked as the winner"
            );
        }
    }

    #[test]
    fn menagerie_upstream_commit_conflict_stays_unresolved_with_both_cited_commits() {
        // Issue #20: the Menagerie robotstudio_so101 README cites two
        // different upstream commits for the MJCF it derives from, on one
        // page with no winner, so the disagreement is committed as a second
        // unresolved conflict whose two claims share that README's URL.
        let doc = committed_doc();
        let conflicts = doc
            .get("conflicts")
            .and_then(Json::as_arr)
            .expect("conflicts array");
        let conflict = conflicts
            .iter()
            .find(|conflict| {
                text(conflict, "id", "conflict")
                    .map(|id| id == "menagerie-upstream-commit")
                    .unwrap_or(false)
            })
            .expect("the menagerie-upstream-commit conflict must be committed");
        assert_eq!(
            text(conflict, "subject", "conflict").expect("subject"),
            "upstream commit of mujoco_menagerie robotstudio_so101 MJCF"
        );
        assert_eq!(
            text(conflict, "status", "conflict").expect("status"),
            "unresolved"
        );
        assert!(
            conflict.get("winner").is_none(),
            "neither cited commit may be marked as the winner"
        );
        let claims = conflict
            .get("claims")
            .and_then(Json::as_arr)
            .expect("claims array");
        assert_eq!(claims.len(), 2, "both cited commits must be claimed");
        // In README order: the Overview link first, then derivation step 1.
        let overview = &claims[0];
        assert_eq!(
            text(overview, "value", "claim").expect("claim value"),
            OVERVIEW_CLAIM
        );
        assert_eq!(
            text(overview, "source_url", "claim").expect("claim source_url"),
            MENAGERIE_README_URL
        );
        let derivation = &claims[1];
        assert_eq!(
            text(derivation, "value", "claim").expect("claim value"),
            DERIVATION_CLAIM
        );
        assert_eq!(
            text(derivation, "source_url", "claim").expect("claim source_url"),
            MENAGERIE_README_URL
        );
        for claim in claims {
            assert!(
                claim.get("winner").is_none(),
                "no claim may be marked as the winner"
            );
        }
    }

    #[test]
    fn committed_fixture_conforms_to_the_committed_schema() {
        let fixture = fixture_path();
        let schema = schema_path();
        let output = run(&args(&["check", fixture.as_str(), schema.as_str()]))
            .expect("committed fixture should conform to the committed schema");
        assert!(output.contains("OK"), "{output}");
    }

    #[test]
    fn dataset_without_license_still_conforms() {
        let snapshot = mutated_fixture(&[(",\n      \"license\": \"apache-2.0\"", "")]);
        let output =
            check_snapshot_texts(&snapshot).expect("a missing license must not fail the check");
        assert!(output.contains("OK"), "{output}");
    }

    #[test]
    fn kind_file_is_not_a_schema_label() {
        let snapshot = mutated_fixture(&[("\"kind\": \"Dataset\"", "\"kind\": \"file\"")]);
        let error = check_snapshot_texts(&snapshot).expect_err("a 'file' kind must fail the check");
        assert!(error.contains("unknown kind 'file'"), "{error}");
    }

    #[test]
    fn unknown_kind_fails_the_check() {
        let snapshot = mutated_fixture(&[("\"kind\": \"Dataset\"", "\"kind\": \"Foo\"")]);
        let error =
            check_snapshot_texts(&snapshot).expect_err("an unknown kind must fail the check");
        assert!(error.contains("unknown kind 'Foo'"), "{error}");
    }

    #[test]
    fn unknown_property_fails_the_check() {
        let snapshot = mutated_fixture(&[(
            "\"codebase_version\": \"v3.0\"",
            "\"codebase_version\": \"v3.0\",\n      \"mystery\": \"value\"",
        )]);
        let error =
            check_snapshot_texts(&snapshot).expect_err("an unknown property must fail the check");
        assert!(error.contains("unknown property 'mystery'"), "{error}");
    }

    #[test]
    fn unknown_relationship_fails_the_check() {
        let snapshot = mutated_fixture(&[("\"relation\": \"uses\"", "\"relation\": \"contains\"")]);
        let error = check_snapshot_texts(&snapshot)
            .expect_err("an unknown relationship must fail the check");
        assert!(error.contains("unknown relation 'contains'"), "{error}");
    }

    #[test]
    fn domain_and_range_mismatch_fails_the_check() {
        // The committed `uses` edge with its `from` end pointing at the Robot
        // instead of a Dataset: the relation's domain no longer holds.
        let snapshot = mutated_fixture(&[("\"from\": \"2\"", "\"from\": \"SO-101\"")]);
        let error = check_snapshot_texts(&snapshot)
            .expect_err("a domain/range mismatch must fail the check");
        assert!(
            error.contains("'from' endpoint 'SO-101' has kind 'Robot', expected 'Dataset'"),
            "{error}"
        );
    }

    // ---- `describes`: a SimulationAsset can be linked (issue #18) ----

    // The committed fixture grown in memory into a `describes` snapshot: the
    // committed nodes — the committed Robot SO-101 stays the describes
    // endpoint — plus a synthetic SimulationAsset s1, and the committed
    // edges plus the caller-supplied `edge`. Appending through a JSON parse
    // rather than a string replace keeps the helper working now that the
    // committed edges array is not empty. Like every mutated_fixture build
    // this notices fixture drift and writes no new data file.
    fn describes_snapshot(edge: &str) -> String {
        let raw = fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
        let mut doc: serde_json::Value =
            serde_json::from_str(&raw).expect("committed fixture should be valid JSON");
        let nodes = doc
            .get_mut("nodes")
            .and_then(serde_json::Value::as_array_mut)
            .expect("committed fixture should have a nodes array");
        nodes.push(serde_json::json!({
            "id": "s1",
            "label": "so101 pick-place scene (synthetic)",
            "kind": "SimulationAsset",
            "source_url": "https://example.com/assets/so101-scene",
            "retrieved_at": RETRIEVED,
            "format": "urdf",
        }));
        let edge: serde_json::Value =
            serde_json::from_str(edge).expect("the supplied edge should be valid JSON");
        let edges = doc
            .get_mut("edges")
            .and_then(serde_json::Value::as_array_mut)
            .expect("committed fixture should have an edges array");
        edges.push(edge);
        serde_json::to_string_pretty(&doc).expect("the grown snapshot should serialize")
    }

    #[test]
    fn simulation_asset_describing_a_robot_conforms() {
        // The relationship issue #18 adds: a SimulationAsset linked to a
        // Robot by `describes` is schema-conformant end to end.
        let snapshot = describes_snapshot(
            "{\"from\": \"s1\", \"to\": \"SO-101\", \"relation\": \"describes\", \
             \"asserting_source\": \"https://example.com/claims/s1-describes-so101\"}",
        );
        let output = check_snapshot_texts(&snapshot)
            .expect("a SimulationAsset linked to a Robot with `describes` should conform");
        assert!(output.contains("OK"), "{output}");
        // The grown snapshot is the committed fixture plus one synthetic node
        // and one supplied edge, so the check counts follow from it.
        let doc = committed_doc();
        let nodes = doc
            .get("nodes")
            .and_then(Json::as_arr)
            .expect("nodes array")
            .len();
        let edges = doc
            .get("edges")
            .and_then(Json::as_arr)
            .expect("edges array")
            .len();
        let expected_counts = format!("nodes: {}, edges: {}", nodes + 1, edges + 1);
        assert!(output.contains(&expected_counts), "{output}");
    }

    #[test]
    fn describes_in_the_reverse_direction_fails_the_check() {
        // `describes` runs SimulationAsset -> Robot only, so the reversed
        // edge fails with the endpoint-kind message on both endpoints.
        let snapshot = describes_snapshot(
            "{\"from\": \"SO-101\", \"to\": \"s1\", \"relation\": \"describes\", \
             \"asserting_source\": \"https://example.com/claims/so101-described-by-s1\"}",
        );
        let error = check_snapshot_texts(&snapshot)
            .expect_err("a Robot -> SimulationAsset `describes` edge must fail the check");
        assert!(
            error.contains("'from' endpoint 'SO-101' has kind 'Robot', expected 'SimulationAsset'"),
            "{error}"
        );
        assert!(
            error.contains("'to' endpoint 's1' has kind 'SimulationAsset', expected 'Robot'"),
            "{error}"
        );
    }

    #[test]
    fn describes_from_a_dataset_fails_the_check() {
        // The from-class of `describes` is SimulationAsset, so the committed
        // Dataset node cannot use it even with a Robot on the to side.
        let snapshot = describes_snapshot(
            "{\"from\": \"1\", \"to\": \"SO-101\", \"relation\": \"describes\", \
             \"asserting_source\": \"https://example.com/claims/1-describes-so101\"}",
        );
        let error = check_snapshot_texts(&snapshot)
            .expect_err("a Dataset -> Robot `describes` edge must fail the check");
        assert!(
            error.contains("'from' endpoint '1' has kind 'Dataset', expected 'SimulationAsset'"),
            "{error}"
        );
    }

    #[test]
    fn a_relation_name_near_describes_is_still_unknown() {
        // Adding `describes` opens exactly one name: a near miss still fails
        // as an unknown relation, so the check did not grow looser.
        let snapshot = describes_snapshot(
            "{\"from\": \"s1\", \"to\": \"SO-101\", \"relation\": \"described_by\", \
             \"asserting_source\": \"https://example.com/claims/s1-describes-so101\"}",
        );
        let error = check_snapshot_texts(&snapshot)
            .expect_err("a relation name other than `describes` must fail the check");
        assert!(error.contains("unknown relation 'described_by'"), "{error}");
    }

    #[test]
    fn datatype_mismatch_fails_the_check() {
        let snapshot = mutated_fixture(&[(
            "\"retrieved_at\": \"2026-12-01T10:38:30Z\"",
            "\"retrieved_at\": \"2026-12-01\"",
        )]);
        let error =
            check_snapshot_texts(&snapshot).expect_err("a malformed datetime must fail the check");
        assert!(
            error.contains("property 'retrieved_at' must be a datetime"),
            "{error}"
        );

        let snapshot = mutated_fixture(&[(
            "\"source_url\": \"https://huggingface.co/datasets/lerobot/svla_so101_pickplace\",",
            "\"source_url\": \"ftp://huggingface.co/datasets/lerobot/svla_so101_pickplace\",",
        )]);
        let error =
            check_snapshot_texts(&snapshot).expect_err("a non-http source_url must fail the check");
        assert!(
            error.contains("property 'source_url' must be an iri"),
            "{error}"
        );
    }

    #[test]
    fn dangling_edge_endpoint_fails_the_check() {
        let snapshot = mutated_fixture(&[("\"to\": \"SO-101\"", "\"to\": \"9\"")]);
        let error =
            check_snapshot_texts(&snapshot).expect_err("a dangling endpoint must fail the check");
        assert!(error.contains("'to' endpoint '9' not found"), "{error}");
    }

    #[test]
    fn unknown_top_level_key_fails_the_check() {
        let snapshot =
            mutated_fixture(&[("\"conflicts\": [", "\"extra\": true,\n  \"conflicts\": [")]);
        let error = check_snapshot_texts(&snapshot)
            .expect_err("an unknown top-level key must fail the check");
        assert!(error.contains("unknown top-level key 'extra'"), "{error}");
    }

    #[test]
    fn missing_schema_file_is_an_error() {
        let fixture = fixture_path();
        let error = run(&args(&[
            "check",
            fixture.as_str(),
            "schema/does-not-exist.json",
        ]))
        .expect_err("a missing schema file must fail");
        assert!(error.contains("cannot read schema"), "{error}");
    }

    #[test]
    fn missing_fixture_is_an_error() {
        let error = run(&args(&["list", "fixtures/does-not-exist.json"]))
            .expect_err("missing fixture should fail");
        assert!(error.contains("cannot read fixture"), "{error}");
    }

    #[test]
    fn check_without_two_paths_is_an_error() {
        let error = run(&args(&["check"])).expect_err("check without paths should fail");
        assert!(error.contains("needs exactly two local paths"), "{error}");
    }

    #[test]
    fn two_emits_of_the_committed_fixture_are_byte_identical() {
        let fixture = fixture_path();
        let first = temp_path("twice-first");
        let second = temp_path("twice-second");

        run(&args(&["emit", fixture.as_str(), first.as_str()]))
            .expect("the first emit should succeed");
        run(&args(&["emit", fixture.as_str(), second.as_str()]))
            .expect("the second emit should succeed");
        let first_bytes = fs::read(&first).expect("the first emitted file should be readable");
        let second_bytes = fs::read(&second).expect("the second emitted file should be readable");
        assert!(
            !first_bytes.is_empty(),
            "emit must write the snapshot out, not an empty file"
        );
        assert_eq!(
            first_bytes, second_bytes,
            "two emits of the same input must be byte-identical"
        );

        // The bytes on disk must come from the serializer, so a fresh
        // serialization of the same parse is compared against them directly.
        let raw = fs::read_to_string(&fixture).expect("committed fixture should be readable");
        let doc = Parser::new(&raw)
            .parse()
            .expect("committed fixture should be valid JSON");
        assert_eq!(
            first_bytes.as_slice(),
            serialize_snapshot(&doc).as_bytes(),
            "the emitted file must equal a fresh serialization of the same parse"
        );

        let _ = fs::remove_file(&first);
        let _ = fs::remove_file(&second);
    }

    #[test]
    fn emit_of_the_committed_fixture_is_byte_identical_to_the_committed_file() {
        let emitted = emitted_fixture("identity");
        let emitted_bytes = fs::read(&emitted).expect("emitted file should be readable");
        let fixture_bytes = fs::read(fixture_path()).expect("committed fixture should be readable");
        assert_eq!(
            emitted_bytes, fixture_bytes,
            "emit of the committed fixture must reproduce the committed bytes exactly"
        );
        let _ = fs::remove_file(&emitted);
    }

    #[test]
    fn emitted_snapshot_passes_check_against_the_committed_schema() {
        let emitted = emitted_fixture("check");
        let schema = schema_path();
        let output = run(&args(&["check", emitted.as_str(), schema.as_str()]))
            .expect("the emitted snapshot should conform to the committed schema");
        assert!(output.contains("OK"), "{output}");
        let _ = fs::remove_file(&emitted);
    }

    #[test]
    fn listing_the_emitted_snapshot_keeps_the_committed_facts() {
        let emitted = emitted_fixture("listing");
        let output = run(&args(&["list", emitted.as_str()]))
            .expect("the emitted snapshot should list like the committed fixture");

        assert_eq!(
            output,
            listing(),
            "the emitted snapshot must list exactly like the committed fixture"
        );
        assert!(output.contains("kind: Dataset"), "{output}");
        assert!(output.contains("kind: Robot"), "{output}");
        assert!(output.contains("kind: SimulationAsset"), "{output}");
        assert!(output.contains("  [2] --uses--> [SO-101]"), "{output}");
        assert!(
            output.contains(&format!("    asserting_source: {DATASET2_INFO_URL}\n")),
            "{output}"
        );
        assert!(
            output.contains(&format!("  [{ASSET_ID}] --describes--> [SO-101]")),
            "{output}"
        );
        assert!(
            output.contains(&format!("    asserting_source: {MENAGERIE_TREE_URL}\n")),
            "{output}"
        );
        assert!(output.contains("status: unresolved"), "{output}");
        assert!(output.contains(REPO_URL), "{output}");
        assert!(output.contains(INFO_URL), "{output}");
        assert_eq!(
            output.matches("license:").count(),
            committed_license_count(),
            "{output}"
        );
        assert!(!output.to_ascii_lowercase().contains("winner"), "{output}");
        assert!(
            !output.to_ascii_lowercase().contains("unspecified"),
            "{output}"
        );
        let _ = fs::remove_file(&emitted);
    }

    #[test]
    fn emit_without_two_paths_is_an_error() {
        let error = run(&args(&["emit"])).expect_err("emit with no paths should fail");
        assert!(error.contains("needs exactly two local paths"), "{error}");
        assert!(error.contains("Usage:"), "{error}");

        let error =
            run(&args(&["emit", "snapshot.json"])).expect_err("emit with one path should fail");
        assert!(error.contains("needs exactly two local paths"), "{error}");

        let error = run(&args(&["emit", "a.json", "b.json", "c.json"]))
            .expect_err("emit with three paths should fail");
        assert!(error.contains("needs exactly two local paths"), "{error}");
    }

    #[test]
    fn emit_with_a_missing_input_is_an_error() {
        let out = temp_path("missing-input");
        let error = run(&args(&[
            "emit",
            "fixtures/does-not-exist.json",
            out.as_str(),
        ]))
        .expect_err("emit with a missing input should fail");
        assert!(error.contains("cannot read snapshot"), "{error}");
        assert!(
            !std::path::Path::new(&out).exists(),
            "a failed emit must not create the output file"
        );
    }

    #[test]
    fn emit_with_invalid_json_is_an_error() {
        let bad = temp_path("invalid-input");
        fs::write(&bad, "{\"nodes\": [").expect("the temp input should be writable");
        let out = temp_path("invalid-output");
        let error = run(&args(&["emit", bad.as_str(), out.as_str()]))
            .expect_err("emit with invalid JSON should fail");
        assert!(error.contains("invalid snapshot"), "{error}");
        assert!(
            !std::path::Path::new(&out).exists(),
            "a failed emit must not create the output file"
        );
        let _ = fs::remove_file(&bad);
    }

    #[test]
    fn emit_into_a_missing_directory_is_an_error() {
        let fixture = fixture_path();
        let out = format!(
            "{}/priora-emit-{}-no-such-dir/out.json",
            std::env::temp_dir().display(),
            std::process::id()
        );
        let error = run(&args(&["emit", fixture.as_str(), out.as_str()]))
            .expect_err("emit into a missing directory should fail");
        assert!(error.contains("cannot write snapshot"), "{error}");
    }

    // ---- traverse: the Relate walk (issue #8) ----

    // The committed fixture's conflicts, exactly as `list` prints them; the
    // walk answers must keep this block byte-identical and unresolved.
    fn committed_conflicts_block() -> String {
        let mut lines = vec![
            "Conflicts:".to_owned(),
            "  [dataset-robot-type] robot type of lerobot/svla_so101_pickplace".to_owned(),
            "    status: unresolved".to_owned(),
            "    claim: SO-101 (repository name implies SO-101)".to_owned(),
        ];
        lines.push(format!("      source_url: {REPO_URL}"));
        lines.push(
            "    claim: so100_follower (meta/info.json declares robot_type so100_follower)"
                .to_owned(),
        );
        lines.push(format!("      source_url: {INFO_URL}"));
        // The second committed conflict (issue #20): the two upstream
        // commits the Menagerie README cites for its MJCF, both written on
        // that one README, with no winner.
        lines.push(
            "  [menagerie-upstream-commit] upstream commit of mujoco_menagerie robotstudio_so101 MJCF"
                .to_owned(),
        );
        lines.push("    status: unresolved".to_owned());
        lines.push(format!("    claim: {OVERVIEW_CLAIM}"));
        lines.push(format!("      source_url: {MENAGERIE_README_URL}"));
        lines.push(format!("    claim: {DERIVATION_CLAIM}"));
        lines.push(format!("      source_url: {MENAGERIE_README_URL}"));
        lines.join("\n") + "\n"
    }

    #[test]
    fn traverse_of_the_committed_fixture_lists_both_linked_assets() {
        // The walk over the committed facts: the arash2060 dataset `uses`
        // the SO-101 Robot, asserted by that dataset's own info.json, and
        // the Menagerie SimulationAsset `describes` it, asserted by the tree
        // page that carries the README — in walk order, and nothing else.
        // Dataset "1" is only named by a conflict claim, which asserts no
        // edge, so the walk must not mention it.
        let path = fixture_path();
        let output = run(&args(&["traverse", path.as_str(), "SO-101"]))
            .expect("traverse of the committed fixture should succeed");

        let expected = format!(
            "Linked from SO-101:\n  [2] arash2060/so101-generalist-pretrain-v1 dataset\n    \
             kind: Dataset\n    relation: uses\n    asserting_source: {DATASET2_INFO_URL}\n  \
             [{ASSET_ID}] {ASSET_LABEL}\n    kind: SimulationAsset\n    relation: describes\n    \
             asserting_source: {MENAGERIE_TREE_URL}\n{}",
            committed_conflicts_block()
        );
        assert_eq!(output, expected);
        assert!(
            !output.contains("[1]"),
            "a conflict claim must not turn into a link: {output}"
        );
    }

    #[test]
    fn traverse_from_an_id_no_robot_carries_answers_none() {
        // The committed fixture has a Robot now, so the no-anchor branch is
        // pinned with an id no Robot carries: the answer is none, and no
        // Robot is invented from the conflict claim that mentions SO-101.
        let path = fixture_path();
        let output = run(&args(&["traverse", path.as_str(), "SO-100"]))
            .expect("traverse from an unknown robot id should succeed");
        let expected = format!(
            "Linked from SO-100: none (no Robot node with id 'SO-100')\n{}",
            committed_conflicts_block()
        );
        assert_eq!(output, expected);
    }

    // A check-conformant, test-only snapshot: a Robot SO-101, a Dataset that
    // `uses` it, a Model `derived_from` that Dataset (each edge with its own
    // asserting_source URL), one unlinked SimulationAsset, and the committed
    // fixture's unresolved conflicts. Never committed as the fixture.
    const WALK_SNAPSHOT: &str = r#"{
  "nodes": [
    {
      "id": "SO-101",
      "label": "SO-101 follower arm (synthetic)",
      "kind": "Robot",
      "source_url": "https://example.org/robots/so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "id": "d1",
      "label": "lerobot/svla_so101_pickplace dataset (synthetic walk snapshot)",
      "kind": "Dataset",
      "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "license": "apache-2.0",
      "info_json_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json",
      "codebase_version": "v3.0"
    },
    {
      "id": "m1",
      "label": "act-so101 pick policy (synthetic)",
      "kind": "Model",
      "source_url": "https://example.org/models/act-so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "id": "s1",
      "label": "so101 pick-place scene (synthetic, unlinked)",
      "kind": "SimulationAsset",
      "source_url": "https://example.org/assets/so101-scene",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "format": "urdf"
    }
  ],
  "edges": [
    {
      "from": "d1",
      "to": "SO-101",
      "relation": "uses",
      "asserting_source": "https://example.org/claims/d1-uses-so101"
    },
    {
      "from": "m1",
      "to": "d1",
      "relation": "derived_from",
      "asserting_source": "https://example.org/claims/m1-derived-from-d1"
    }
  ],
  "conflicts": [
    {
      "id": "dataset-robot-type",
      "subject": "robot type of lerobot/svla_so101_pickplace",
      "status": "unresolved",
      "claims": [
        {
          "value": "SO-101 (repository name implies SO-101)",
          "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace"
        },
        {
          "value": "so100_follower (meta/info.json declares robot_type so100_follower)",
          "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json"
        }
      ]
    },
    {
      "id": "menagerie-upstream-commit",
      "subject": "upstream commit of mujoco_menagerie robotstudio_so101 MJCF",
      "status": "unresolved",
      "claims": [
        {
          "value": "608122e9ac330a753735f2e18aee73338e9ac407 (Overview link to so101_new_calib.xml)",
          "source_url": "https://github.com/google-deepmind/mujoco_menagerie/blob/79a68d43c43bf2a2b281495be4c0fe7759506db2/robotstudio_so101/README.md"
        },
        {
          "value": "aec17bbc256d1a7342d53aaa4950595d4c30b40d (MJCF derivation step 1)",
          "source_url": "https://github.com/google-deepmind/mujoco_menagerie/blob/79a68d43c43bf2a2b281495be4c0fe7759506db2/robotstudio_so101/README.md"
        }
      ]
    }
  ]
}"#;

    fn walk_snapshot_path(tag: &str) -> String {
        let path = temp_path(tag);
        fs::write(&path, WALK_SNAPSHOT).expect("the test-only walk snapshot should be writable");
        path
    }

    #[test]
    fn the_walk_snapshot_conforms_to_the_committed_schema() {
        // The walk proof below only counts if its snapshot is legal: the
        // `uses` edge is Dataset -> Robot, the `derived_from` edge is
        // Model -> Dataset, and every property fits the committed schema.
        let path = walk_snapshot_path("walk-check");
        let schema = schema_path();
        let output = run(&args(&["check", path.as_str(), schema.as_str()]))
            .expect("the test-only walk snapshot should conform to the committed schema");
        assert!(output.contains("OK"), "{output}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn traverse_lists_linked_nodes_with_each_edge_source_url() {
        let path = walk_snapshot_path("walk-traverse");
        let output = run(&args(&["traverse", path.as_str(), "SO-101"]))
            .expect("traverse of the walk snapshot should succeed");

        let linked = [
            "Linked from SO-101:",
            "  [d1] lerobot/svla_so101_pickplace dataset (synthetic walk snapshot)",
            "    kind: Dataset",
            "    relation: uses",
            "    asserting_source: https://example.org/claims/d1-uses-so101",
            "  [m1] act-so101 pick policy (synthetic)",
            "    kind: Model",
            "    relation: derived_from",
            "    asserting_source: https://example.org/claims/m1-derived-from-d1",
        ]
        .join("\n")
            + "\n";
        assert_eq!(
            output,
            linked + &committed_conflicts_block(),
            "the walk must list the Dataset and the Model, each with its connecting edge's asserting_source"
        );
        assert!(
            !output.contains("[s1]"),
            "an unlinked SimulationAsset must not be listed: {output}"
        );
        assert!(
            !output.contains("kind: SimulationAsset"),
            "no SimulationAsset link may be invented: {output}"
        );
        assert!(output.contains("status: unresolved"), "{output}");
        assert!(output.contains(REPO_URL), "{output}");
        assert!(output.contains(INFO_URL), "{output}");
        assert!(!output.to_ascii_lowercase().contains("winner"), "{output}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn traverse_lists_a_simulation_asset_that_describes_the_robot() {
        // `describes` points toward the Robot like `uses`, so the directed
        // walk reaches the asset along the incoming edge with no query
        // change and lists it with that edge's relation and source. The
        // committed `uses` edge still lists Dataset "2", ordered first, and
        // the committed `describes` edge lists the Menagerie asset before
        // the synthetic s1 (walk order is id, relation, source).
        let snapshot = describes_snapshot(
            "{\"from\": \"s1\", \"to\": \"SO-101\", \"relation\": \"describes\", \
             \"asserting_source\": \"https://example.com/claims/s1-describes-so101\"}",
        );
        check_snapshot_texts(&snapshot)
            .expect("the walk proof only counts if the describes snapshot conforms");
        let path = temp_path("traverse-describes");
        fs::write(&path, snapshot).expect("the mutated snapshot should be writable");
        let output = run(&args(&["traverse", path.as_str(), "SO-101"]))
            .expect("traverse of a describes snapshot should succeed");
        let linked = [
            "Linked from SO-101:",
            "  [2] arash2060/so101-generalist-pretrain-v1 dataset",
            "    kind: Dataset",
            "    relation: uses",
            &format!("    asserting_source: {DATASET2_INFO_URL}"),
            &format!("  [{ASSET_ID}] {ASSET_LABEL}"),
            "    kind: SimulationAsset",
            "    relation: describes",
            &format!("    asserting_source: {MENAGERIE_TREE_URL}"),
            "  [s1] so101 pick-place scene (synthetic)",
            "    kind: SimulationAsset",
            "    relation: describes",
            "    asserting_source: https://example.com/claims/s1-describes-so101",
        ]
        .join("\n")
            + "\n";
        assert_eq!(
            output,
            linked + &committed_conflicts_block(),
            "the walk must list the committed Dataset and the SimulationAsset, each with its \
             connecting edge's relation and asserting_source"
        );
        let _ = fs::remove_file(&path);
    }

    // A check-conformant, test-only diamond: two Datasets `uses` the Robot
    // SO-101 and one Model is `derived_from` both, so the Robot sits under
    // two 2-hop paths that meet at the Model, plus one unlinked
    // SimulationAsset and the committed fixture's unresolved conflicts. This
    // shape is the directed-walk proof: an undirected walk also reaches d1
    // through d1 <- m1 <- d2 <- robot (and d2 the mirror way), which lists
    // each Dataset a second time with `derived_from` and the Model's
    // asserting URL — the wrong source attributed to the wrong node.
    const WALK_DIAMOND_SNAPSHOT: &str = r#"{
  "nodes": [
    {
      "id": "SO-101",
      "label": "SO-101 follower arm (synthetic)",
      "kind": "Robot",
      "source_url": "https://example.org/robots/so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "id": "d1",
      "label": "lerobot/svla_so101_pickplace dataset (synthetic, diamond)",
      "kind": "Dataset",
      "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "license": "apache-2.0",
      "info_json_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json",
      "codebase_version": "v3.0"
    },
    {
      "id": "d2",
      "label": "so101 mirror dataset (synthetic, diamond)",
      "kind": "Dataset",
      "source_url": "https://example.org/datasets/so101-mirror",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "license": "apache-2.0",
      "info_json_url": "https://example.org/datasets/so101-mirror/meta/info.json",
      "codebase_version": "v3.0"
    },
    {
      "id": "m1",
      "label": "act-so101 pick policy (synthetic, diamond)",
      "kind": "Model",
      "source_url": "https://example.org/models/act-so101",
      "retrieved_at": "2026-12-01T10:38:30Z"
    },
    {
      "id": "s1",
      "label": "so101 pick-place scene (synthetic, unlinked)",
      "kind": "SimulationAsset",
      "source_url": "https://example.org/assets/so101-scene",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "format": "urdf"
    }
  ],
  "edges": [
    {
      "from": "d1",
      "to": "SO-101",
      "relation": "uses",
      "asserting_source": "https://example.org/claims/d1-uses-so101"
    },
    {
      "from": "d2",
      "to": "SO-101",
      "relation": "uses",
      "asserting_source": "https://example.org/claims/d2-uses-so101"
    },
    {
      "from": "m1",
      "to": "d1",
      "relation": "derived_from",
      "asserting_source": "https://example.org/claims/m1-derived-from-d1"
    },
    {
      "from": "m1",
      "to": "d2",
      "relation": "derived_from",
      "asserting_source": "https://example.org/claims/m1-derived-from-d2"
    }
  ],
  "conflicts": [
    {
      "id": "dataset-robot-type",
      "subject": "robot type of lerobot/svla_so101_pickplace",
      "status": "unresolved",
      "claims": [
        {
          "value": "SO-101 (repository name implies SO-101)",
          "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace"
        },
        {
          "value": "so100_follower (meta/info.json declares robot_type so100_follower)",
          "source_url": "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json"
        }
      ]
    },
    {
      "id": "menagerie-upstream-commit",
      "subject": "upstream commit of mujoco_menagerie robotstudio_so101 MJCF",
      "status": "unresolved",
      "claims": [
        {
          "value": "608122e9ac330a753735f2e18aee73338e9ac407 (Overview link to so101_new_calib.xml)",
          "source_url": "https://github.com/google-deepmind/mujoco_menagerie/blob/79a68d43c43bf2a2b281495be4c0fe7759506db2/robotstudio_so101/README.md"
        },
        {
          "value": "aec17bbc256d1a7342d53aaa4950595d4c30b40d (MJCF derivation step 1)",
          "source_url": "https://github.com/google-deepmind/mujoco_menagerie/blob/79a68d43c43bf2a2b281495be4c0fe7759506db2/robotstudio_so101/README.md"
        }
      ]
    }
  ]
}"#;

    fn walk_diamond_snapshot_path(tag: &str) -> String {
        let path = temp_path(tag);
        fs::write(&path, WALK_DIAMOND_SNAPSHOT)
            .expect("the test-only diamond walk snapshot should be writable");
        path
    }

    #[test]
    fn the_diamond_walk_snapshot_conforms_to_the_committed_schema() {
        // The diamond proof below only counts if its snapshot is legal: both
        // `uses` edges are Dataset -> Robot, both `derived_from` edges are
        // Model -> Dataset, and every property fits the committed schema.
        let path = walk_diamond_snapshot_path("diamond-check");
        let schema = schema_path();
        let output = run(&args(&["check", path.as_str(), schema.as_str()]))
            .expect("the test-only diamond snapshot should conform to the committed schema");
        assert!(output.contains("OK"), "{output}");
        assert!(output.contains("nodes: 5, edges: 4"), "{output}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn traverse_of_the_diamond_lists_each_link_once_with_its_own_source() {
        // The directed-walk proof. The walk follows the ontology's direction
        // only (`uses` Dataset -> Robot, `derived_from` Model -> Dataset), so
        // each Dataset is listed once with its own `uses` asserting_source,
        // and the Model is listed once per connecting `derived_from` edge,
        // each with that edge's own URL. The old undirected query failed
        // here: it listed each Dataset a second time with relation
        // `derived_from` and the Model's URL.
        let path = walk_diamond_snapshot_path("diamond-traverse");
        let output = run(&args(&["traverse", path.as_str(), "SO-101"]))
            .expect("traverse of the diamond snapshot should succeed");

        let linked = [
            "Linked from SO-101:",
            "  [d1] lerobot/svla_so101_pickplace dataset (synthetic, diamond)",
            "    kind: Dataset",
            "    relation: uses",
            "    asserting_source: https://example.org/claims/d1-uses-so101",
            "  [d2] so101 mirror dataset (synthetic, diamond)",
            "    kind: Dataset",
            "    relation: uses",
            "    asserting_source: https://example.org/claims/d2-uses-so101",
            "  [m1] act-so101 pick policy (synthetic, diamond)",
            "    kind: Model",
            "    relation: derived_from",
            "    asserting_source: https://example.org/claims/m1-derived-from-d1",
            "  [m1] act-so101 pick policy (synthetic, diamond)",
            "    kind: Model",
            "    relation: derived_from",
            "    asserting_source: https://example.org/claims/m1-derived-from-d2",
        ]
        .join("\n")
            + "\n";
        assert_eq!(
            output,
            linked + &committed_conflicts_block(),
            "the walk must follow ontology direction: each Dataset once with its own uses URL, the Model once per derived_from edge"
        );
        assert!(
            !output.contains("kind: Dataset\n    relation: derived_from"),
            "a Dataset must never be listed through the Model's edge: {output}"
        );
        assert!(
            !output.contains("[s1]"),
            "an unlinked SimulationAsset must not be listed: {output}"
        );
        assert!(
            !output.contains("kind: SimulationAsset"),
            "no SimulationAsset link may be invented: {output}"
        );
        assert!(output.contains("status: unresolved"), "{output}");
        assert!(!output.to_ascii_lowercase().contains("winner"), "{output}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn traverse_of_the_robot_without_asserted_edges_answers_none() {
        // The committed Robot with its asserting edges removed: nothing
        // links to it, so the answer is none — without the no-robot note —
        // and the conflicts still print. The edges are dropped through a
        // JSON parse of the committed fixture, so the test notices fixture
        // drift without string-matching the committed edges' shape.
        let raw = fs::read_to_string(fixture_path()).expect("committed fixture should be readable");
        let mut doc: serde_json::Value =
            serde_json::from_str(&raw).expect("committed fixture should be valid JSON");
        doc["edges"] = serde_json::json!([]);
        let snapshot =
            serde_json::to_string_pretty(&doc).expect("the pruned snapshot should serialize");
        let path = temp_path("walk-no-edges");
        fs::write(&path, snapshot).expect("the pruned snapshot should be writable");
        let output = run(&args(&["traverse", path.as_str(), "SO-101"]))
            .expect("traverse with an unlinked robot should succeed");
        let expected = format!("Linked from SO-101: none\n{}", committed_conflicts_block());
        assert_eq!(output, expected);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn traverse_without_two_arguments_is_an_error() {
        let error = run(&args(&["traverse"])).expect_err("traverse with no arguments should fail");
        assert!(error.contains("needs exactly two arguments"), "{error}");
        assert!(error.contains("Usage:"), "{error}");

        let error = run(&args(&["traverse", "snapshot.json"]))
            .expect_err("traverse with one argument should fail");
        assert!(error.contains("needs exactly two arguments"), "{error}");

        let error = run(&args(&["traverse", "a.json", "SO-101", "extra"]))
            .expect_err("traverse with three arguments should fail");
        assert!(error.contains("needs exactly two arguments"), "{error}");
    }

    #[test]
    fn traverse_with_a_missing_fixture_is_an_error() {
        let error = run(&args(&[
            "traverse",
            "fixtures/does-not-exist.json",
            "SO-101",
        ]))
        .expect_err("traverse with a missing fixture should fail");
        assert!(error.contains("cannot read fixture"), "{error}");
    }

    // ---- snapshot_id is reserved (issue #14) ----

    #[test]
    fn a_node_with_a_json_snapshot_id_property_is_refused_and_named() {
        // The load writes the node `id` into the Relate property
        // `snapshot_id` — how edges and the Robot anchor reference nodes —
        // so a JSON property of that name used to be silently replaced. The
        // load must refuse it instead, naming the node.
        let raw = r#"{"id": "1", "kind": "Dataset", "snapshot_id": "preexisting"}"#;
        let node = Parser::new(raw)
            .parse()
            .expect("the node JSON should parse");
        let error = node_params(&node, "node '1'")
            .expect_err("a JSON 'snapshot_id' property must not be silently overwritten");
        assert!(
            error.contains("node '1'"),
            "the error must name the node: {error}"
        );
        assert!(error.contains("snapshot_id"), "{error}");

        // Without the property, `snapshot_id` still carries the node id.
        let raw = r#"{"id": "1", "kind": "Dataset", "label": "a dataset"}"#;
        let node = Parser::new(raw)
            .parse()
            .expect("the node JSON should parse");
        let props =
            node_params(&node, "node '1'").expect("a node without the property should load");
        assert_eq!(
            props.get("snapshot_id").and_then(Value::as_string),
            Some("1")
        );
    }

    #[test]
    fn traverse_refuses_a_snapshot_whose_node_already_has_snapshot_id() {
        // End to end: the committed fixture's node gains a JSON
        // `snapshot_id` property, and `traverse` must fail the load naming
        // the node rather than overwrite that value with the node id.
        let snapshot = mutated_fixture(&[(
            "\"codebase_version\": \"v3.0\"",
            "\"codebase_version\": \"v3.0\",\n      \"snapshot_id\": \"not-the-node-id\"",
        )]);
        let path = temp_path("traverse-node-snapshot-id");
        fs::write(&path, snapshot).expect("the mutated snapshot should be writable");
        let error = run(&args(&["traverse", path.as_str(), "SO-101"]))
            .expect_err("traverse must refuse to overwrite a JSON 'snapshot_id'");
        assert!(
            error.contains("node '1'"),
            "the error must name the node: {error}"
        );
        assert!(error.contains("snapshot_id"), "{error}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn help_wins_over_an_unknown_argument() {
        // `--bogus --help` must stay a usage print (exit 0), not an error.
        let output = run(&args(&["--bogus", "--help"]))
            .expect("--bogus --help should print usage and succeed");
        assert_eq!(output, USAGE);
    }

    #[test]
    fn the_walk_runs_on_the_relate_in_memory_engine() {
        // `traverse` walks on the `relate` crate's embedded in-memory engine;
        // this pins that engine (and the crate's presence in the build): no
        // server, no Neo4j, no store file, no network.
        let db = relate::Database::open(":memory:").expect("the in-memory engine should open");
        let mut conn = db.connect().expect("a connection should open");
        let result = conn
            .query("CREATE (n:Robot {snapshot_id: 'SO-101'}) RETURN n.snapshot_id AS id")
            .expect("a Cypher statement should run");
        assert_eq!(result.rows[0][0].as_string(), Some("SO-101"));
    }
}
