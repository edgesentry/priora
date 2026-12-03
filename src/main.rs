//! Minimal local CLI: `list` renders a snapshot, `check` validates one against a schema,
//! `emit` writes one back out with deterministic bytes, `rebuild` reconstructs one from
//! local pins with no network, `traverse` walks the lineage graph of a robot id on
//! the in-memory Relate engine, `live` fetches the pinned public sources' metadata
//! into Parquet tables, and `ask` answers the committed Ontographia intents on them.
//! The binary name `priora` is provisional: the product name is undecided.

use std::collections::BTreeMap;
use std::fs;
use std::process::Command;
use std::sync::Arc;

use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::SerializedFileReader;
use parquet::file::writer::SerializedFileWriter;
use parquet::record::reader::RowIter;
use parquet::record::Field;
use parquet::schema::parser::parse_message_type;
use relate::{Database, Value};

const USAGE: &str = "\
priora (provisional CLI name; product name undecided)

Usage: priora [OPTIONS]
       priora list <SNAPSHOT.json>
       priora check <SNAPSHOT.json> <SCHEMA.json>
       priora emit <IN.json> <OUT.json>
       priora rebuild <PINS_DIR> <OUT.json>
       priora traverse <SNAPSHOT.json> <ROBOT_ID>
       priora live <OUT_DIR>
       priora ask <PARQUET_DIR>

Commands:
  list <SNAPSHOT.json>                  List nodes, edges, and conflicts from a local snapshot
  check <SNAPSHOT.json> <SCHEMA.json>   Fail unless the snapshot conforms to the schema (exit 2)
  emit <IN.json> <OUT.json>              Write the snapshot JSON back out, byte-identical on every run
  rebuild <PINS_DIR> <OUT.json>          Rebuild the snapshot from a local pins directory,
                                        with no network, byte-identical on every run
  traverse <SNAPSHOT.json> <ROBOT_ID>   List the SimulationAsset/Dataset/Model nodes linked to a
                                        robot id, each connecting edge's asserting_source, and the
                                        unresolved conflicts, on the in-memory Relate engine
  live <OUT_DIR>                        Fetch metadata only, live and unauthenticated, from the
                                        pinned public sources, write OUT_DIR's three Parquet tables,
                                        then print the answer `ask` prints on them
  ask <PARQUET_DIR>                     No network: load the directory's three Parquet tables into
                                        the in-memory Relate engine, answer the committed
                                        Ontographia intents, and print each link's asserting
                                        source and the unresolved conflicts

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

// ---- rebuild: the snapshot reconstructed from pinned public metadata ----
//
// `rebuild` reads only the local files a pins directory lists and writes the
// snapshot back out with `serialize_snapshot`, the same canonical bytes `emit`
// writes: no clock, no randomness, no network, and the pins are never written.
// The manifest lists each node's identity fields (id, kind, label, source_url,
// retrieved_at, and the info.json or README URL a node records) in snapshot
// order and names the local card, info.json, README, and LICENSE files the
// recorded properties were read from. Every license, codebase_version,
// robot_type, format, upstream SHA, and cited dataset in the output is
// extracted from those pinned bytes, so a changed pin changes the rebuild and
// a missing one fails it.

// The robot the pinned assertions attach their edges to. Both edge rules
// below say which robot that is; the manifest must list it as a Robot node,
// because the rebuild never invents one.
const SO101_ROBOT_ID: &str = "SO-101";

// The Robot the manifest lists, with the GitHub repository its source_url
// points at — what a SimulationAsset README links when it describes the
// robot (TheRobotStudio/SO-ARM100 for the committed pins).
struct PinnedRobot<'a> {
    id: &'a str,
    repo: &'a str,
}

fn manifest_robot(entries: &[Json]) -> Result<PinnedRobot<'_>, String> {
    for entry in entries {
        let Some(id) = entry.get("id").and_then(Json::as_str) else {
            continue;
        };
        if id != SO101_ROBOT_ID || entry.get("kind").and_then(Json::as_str) != Some("Robot") {
            continue;
        }
        let source_url = text(entry, "source_url", &format!("Robot '{id}'"))?;
        return Ok(PinnedRobot {
            id,
            repo: github_repo(source_url),
        });
    }
    Err(format!(
        "error: the manifest lists no Robot '{SO101_ROBOT_ID}' for the pinned assertions to attach to"
    ))
}

// The repository a GitHub tree URL points at, the `owner/name` a README link
// names when it cites that repository.
fn github_repo(source_url: &str) -> &str {
    let rest = source_url
        .strip_prefix("https://github.com/")
        .unwrap_or(source_url);
    rest.split("/tree/").next().unwrap_or(rest)
}

// The bare repository name of a GitHub tree URL: `mujoco_menagerie` for the
// Menagerie asset pin.
fn github_repo_name(source_url: &str) -> &str {
    github_repo(source_url)
        .rsplit('/')
        .next()
        .unwrap_or(source_url)
}

// The `owner/name` a Hugging Face dataset URL points at, as the repository
// name a robot-type conflict's subject carries: `lerobot/svla_so101_pickplace`
// for the dataset 1 pin.
fn dataset_repo_name(source_url: &str) -> &str {
    match source_url.rsplit_once("/datasets/") {
        Some((_, name)) => name.trim_end_matches('/'),
        None => source_url,
    }
}

// Every Dataset the manifest lists, as the repository name a model card's
// front matter must cite to assert a `derived_from` edge to that node.
struct PinnedDataset {
    repo: String,
    id: String,
}

fn manifest_datasets(entries: &[Json]) -> Result<Vec<PinnedDataset>, String> {
    let mut datasets = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if entry.get("kind").and_then(Json::as_str) != Some("Dataset") {
            continue;
        }
        let name = match entry.get("id").and_then(Json::as_str) {
            Some(id) => format!("node '{id}'"),
            None => format!("manifest node #{}", index + 1),
        };
        let id = text(entry, "id", &name)?.to_owned();
        let source_url = text(entry, "source_url", &name)?;
        datasets.push(PinnedDataset {
            repo: dataset_repo_name(source_url).to_owned(),
            id,
        });
    }
    Ok(datasets)
}

// Does the dataset's own name — repository URL or label — say so101?
fn names_so101(source_url: &str, label: &str) -> bool {
    source_url.to_lowercase().contains("so101") || label.to_lowercase().contains("so101")
}

// The YAML front-matter block a Hugging Face card opens with: the text
// between a leading `---` line and the next line that is exactly `---`. A
// leading byte-order mark before the opener is tolerated; a line that
// merely starts with `---` — a markdown rule such as `----`, or `---`
// with trailing text — is not a closer. A card with no such block states
// nothing any rule below reads.
fn front_matter(card: &str) -> Option<&str> {
    let card = card.strip_prefix('\u{FEFF}').unwrap_or(card);
    let body = card.strip_prefix("---\n")?;
    // The byte offset of every line start after the opener, until the
    // first line that closes the block; no closer means no front matter.
    let mut end = 0;
    while end < body.len() {
        let rest = &body[end..];
        if rest.starts_with("---\n") || rest == "---" {
            return Some(&body[..end]);
        }
        end += rest.find('\n').map_or(rest.len(), |newline| newline + 1);
    }
    None
}

// The value a front-matter line's key names, when the line is `key:` or
// `key: value` at any indent.
fn front_matter_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.trim_start()
        .strip_prefix(key)?
        .strip_prefix(':')
        .map(str::trim)
}

// A front-matter value with any surrounding quotes removed; None when
// nothing is left.
fn unquoted(value: &str) -> Option<&str> {
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            value
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        })
        .unwrap_or(value);
    (!value.is_empty()).then_some(value)
}

// The license a card states: the value on the `license:` line of its YAML
// front-matter block, exactly as written (the pinned cards say
// `apache-2.0`, which is not rewritten). No front-matter block, or no license
// line inside it, states no license.
fn card_license(card: &str) -> Option<&str> {
    let body = front_matter(card)?;
    for line in body.lines() {
        if let Some(value) = front_matter_value(line, "license") {
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

// The dataset repositories a model card's front-matter `datasets` names: the
// one value on the `datasets:` line when it is a plain string, or every list
// entry directly under it, each read as a bare repository name or an `id:`
// field's value. A card with no front matter, or no `datasets` key, names
// none.
fn card_datasets(card: &str) -> Vec<&str> {
    let Some(block) = front_matter(card) else {
        return Vec::new();
    };
    let lines: Vec<&str> = block.lines().collect();
    let mut datasets = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let Some(value) = front_matter_value(line, "datasets") else {
            index += 1;
            continue;
        };
        // Plain string form: the repository name is on the `datasets:` line.
        if let Some(name) = unquoted(value) {
            datasets.push(name);
        }
        // List form: the entries directly under the key. The first list
        // item fixes the list's own column — the key's or deeper — and only
        // `- ` items at exactly that column are entries. An item at any
        // other column is a nested sequence under a sibling field of an
        // entry, and names no dataset. The next key at or below the key's
        // own column ends the list.
        let indent = line.len() - line.trim_start().len();
        let mut list_indent: Option<usize> = None;
        index += 1;
        while index < lines.len() {
            let entry = lines[index];
            let trimmed = entry.trim_start();
            let entry_indent = entry.len() - trimmed.len();
            if !trimmed.starts_with("- ") {
                if entry_indent <= indent {
                    break;
                }
                index += 1;
                continue;
            }
            let is_entry = match list_indent {
                None => {
                    list_indent = Some(entry_indent);
                    true
                }
                Some(column) => entry_indent == column,
            };
            index += 1;
            if !is_entry {
                continue;
            }
            if let Some(name) = trimmed.strip_prefix("- ").and_then(dataset_entry) {
                datasets.push(name);
            }
        }
    }
    datasets
}

// One `datasets` list entry: a bare repository name, or an `id:` field's
// value when the entry is a mapping.
fn dataset_entry(item: &str) -> Option<&str> {
    let item = unquoted(item)?;
    match item.strip_prefix("id:") {
        Some(value) => unquoted(value.trim()),
        None => Some(item),
    }
}

// The license a pinned LICENSE file (or, when no license file is listed, a
// README's license statement) states: Apache-2.0 when the text carries the
// Apache License, Version 2.0 header. No other id is guessed.
const APACHE_2_0: &str = "Apache-2.0";

fn apache_license(text: &str) -> Option<&'static str> {
    if text.contains("Apache License") && text.contains("Version 2.0") {
        Some(APACHE_2_0)
    } else {
        None
    }
}

// The upstream commit a README's Overview link names for a file: the 40-hex
// SHA in the `/blob/<sha>/` URL whose path ends at that file. The value is
// read out of the README, never assumed, so a changed pin changes the
// rebuild and a missing link fails it.
fn overview_commit<'a>(readme: &'a str, file: &str) -> Option<&'a str> {
    let bytes = readme.as_bytes();
    let mut from = 0;
    while let Some(found) = readme[from..].find("/blob/") {
        let sha_at = from + found + "/blob/".len();
        let sha_end = sha_at + 40;
        if sha_end > bytes.len() {
            return None;
        }
        let sha = &bytes[sha_at..sha_end];
        if !sha.iter().all(u8::is_ascii_hexdigit) {
            from = sha_at;
            continue;
        }
        // The URL runs on to the next whitespace; its path must name the
        // file for this to be that file's Overview link.
        let rest = &readme[sha_end..];
        let url_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        if rest[..url_end].contains(file) {
            return std::str::from_utf8(sha).ok();
        }
        from = sha_end;
    }
    None
}

// The upstream commit a README's MJCF derivation names at its first step:
// the 40-hex SHA after the literal `commit SHA` marker, read out of the
// README like the Overview commit.
fn step_one_commit(readme: &str) -> Option<&str> {
    let bytes = readme.as_bytes();
    let mut from = 0;
    while let Some(found) = readme[from..].find("commit SHA") {
        let mut at = from + found + "commit SHA".len();
        while bytes.get(at) == Some(&b' ') {
            at += 1;
        }
        let sha_end = at + 40;
        if sha_end > bytes.len() {
            return None;
        }
        let sha = &bytes[at..sha_end];
        if sha.iter().all(u8::is_ascii_hexdigit) {
            return std::str::from_utf8(sha).ok();
        }
        from = at;
    }
    None
}

// Object and string builders so the reconstructed nodes, edges, and
// conflicts read in snapshot key order.
fn obj(entries: Vec<(&str, Json)>) -> Json {
    Json::Obj(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

fn string_value(value: &str) -> Json {
    Json::Str(value.to_owned())
}

// One pinned file, read out of the pins directory exactly as committed.
fn read_pin(pins_dir: &str, relative: &str) -> Result<String, String> {
    let path = format!("{pins_dir}/{relative}");
    fs::read_to_string(&path)
        .map_err(|error| format!("error: cannot read pinned file '{path}': {error}"))
}

// A Dataset node from its manifest entry plus the pinned card and info.json.
// The license is the card's front-matter value exactly as written and the
// codebase_version the info.json's own string; a robot_type of
// so101_follower asserts a `uses` edge to the Robot, a robot_type of
// so100_follower asserts nothing, and a so100_follower on a dataset whose own
// name says so101 is the recorded disagreement, not an assertion.
fn rebuild_dataset(
    pins_dir: &str,
    entry: &Json,
    name: &str,
    robot: &PinnedRobot<'_>,
    edges: &mut Vec<Json>,
    conflicts: &mut Vec<Json>,
) -> Result<Json, String> {
    let id = text(entry, "id", name)?;
    let label = text(entry, "label", name)?;
    let source_url = text(entry, "source_url", name)?;
    let retrieved_at = text(entry, "retrieved_at", name)?;
    let info_json_url = text(entry, "info_json_url", name)?;
    let card = read_pin(pins_dir, text(entry, "card", name)?)?;
    let info_path = text(entry, "info_json", name)?;
    let info_raw = read_pin(pins_dir, info_path)?;
    let info = Parser::new(&info_raw).parse().map_err(|error| {
        format!("error: invalid pinned info.json '{pins_dir}/{info_path}': {error}")
    })?;

    let mut fields = vec![
        ("id", string_value(id)),
        ("label", string_value(label)),
        ("kind", string_value("Dataset")),
        ("source_url", string_value(source_url)),
        ("retrieved_at", string_value(retrieved_at)),
    ];
    if let Some(license) = card_license(&card) {
        fields.push(("license", string_value(license)));
    }
    fields.push(("info_json_url", string_value(info_json_url)));
    if let Some(version) = info.get("codebase_version").and_then(Json::as_str) {
        fields.push(("codebase_version", string_value(version)));
    }

    if let Some(robot_type) = info.get("robot_type").and_then(Json::as_str) {
        if robot_type == "so101_follower" {
            edges.push(obj(vec![
                ("from", string_value(id)),
                ("to", string_value(robot.id)),
                ("relation", string_value("uses")),
                ("asserting_source", string_value(info_json_url)),
            ]));
        }
        if robot_type == "so100_follower" && names_so101(source_url, label) {
            conflicts.push(obj(vec![
                ("id", string_value("dataset-robot-type")),
                (
                    "subject",
                    string_value(&format!("robot type of {}", dataset_repo_name(source_url))),
                ),
                ("status", string_value("unresolved")),
                (
                    "claims",
                    Json::Arr(vec![
                        obj(vec![
                            (
                                "value",
                                string_value("SO-101 (repository name implies SO-101)"),
                            ),
                            ("source_url", string_value(source_url)),
                        ]),
                        obj(vec![
                            (
                                "value",
                                string_value(&format!(
                                    "{robot_type} (meta/info.json declares robot_type {robot_type})"
                                )),
                            ),
                            ("source_url", string_value(info_json_url)),
                        ]),
                    ]),
                ),
            ]));
        }
    }
    Ok(obj(fields))
}

// A Model node from its manifest entry plus the pinned README card. The
// license is the card's front-matter value exactly as written. The card
// asserts a `derived_from` edge to each Dataset the manifest lists whose
// repository it names in its front matter — no name, or a name no manifest
// Dataset carries, asserts nothing — and each edge's asserting_source is the
// card's blob URL the manifest records, so a derivation is asserted only
// where a public source states it. No weights are read, ever.
fn rebuild_model(
    pins_dir: &str,
    entry: &Json,
    name: &str,
    datasets: &[PinnedDataset],
    edges: &mut Vec<Json>,
) -> Result<Json, String> {
    let id = text(entry, "id", name)?;
    let label = text(entry, "label", name)?;
    let source_url = text(entry, "source_url", name)?;
    let retrieved_at = text(entry, "retrieved_at", name)?;
    let card_url = text(entry, "card_url", name)?;
    let card = read_pin(pins_dir, text(entry, "card", name)?)?;

    let mut fields = vec![
        ("id", string_value(id)),
        ("label", string_value(label)),
        ("kind", string_value("Model")),
        ("source_url", string_value(source_url)),
        ("retrieved_at", string_value(retrieved_at)),
    ];
    if let Some(license) = card_license(&card) {
        fields.push(("license", string_value(license)));
    }

    let named = card_datasets(&card);
    for dataset in datasets {
        if !named.contains(&dataset.repo.as_str()) {
            continue;
        }
        edges.push(obj(vec![
            ("from", string_value(id)),
            ("to", string_value(&dataset.id)),
            ("relation", string_value("derived_from")),
            ("asserting_source", string_value(card_url)),
        ]));
    }
    Ok(obj(fields))
}

// A Robot node from its manifest entry plus the pinned LICENSE file: the
// license is recorded only when the pinned text states one.
fn rebuild_robot(pins_dir: &str, entry: &Json, name: &str) -> Result<Json, String> {
    let id = text(entry, "id", name)?;
    let label = text(entry, "label", name)?;
    let source_url = text(entry, "source_url", name)?;
    let retrieved_at = text(entry, "retrieved_at", name)?;
    let license_text = read_pin(pins_dir, text(entry, "license_file", name)?)?;

    let mut fields = vec![
        ("id", string_value(id)),
        ("label", string_value(label)),
        ("kind", string_value("Robot")),
        ("source_url", string_value(source_url)),
        ("retrieved_at", string_value(retrieved_at)),
    ];
    if let Some(license) = apache_license(&license_text) {
        fields.push(("license", string_value(license)));
    }
    Ok(obj(fields))
}

// A SimulationAsset node from its manifest entry plus the pinned README and
// LICENSE file. The README states the format (MJCF) and the license; its
// Overview link and MJCF derivation step 1 must each name the upstream
// commit the description derives from — one README citing two different
// commits is the recorded disagreement, neither picked as a winner, and a
// missing citation fails the rebuild. When the README names the Robot and
// links the Robot's own repository, it `describes` that Robot, asserted by
// the tree URL the manifest records.
fn rebuild_simulation_asset(
    pins_dir: &str,
    entry: &Json,
    name: &str,
    robot: &PinnedRobot<'_>,
    edges: &mut Vec<Json>,
    conflicts: &mut Vec<Json>,
) -> Result<Json, String> {
    let id = text(entry, "id", name)?;
    let label = text(entry, "label", name)?;
    let source_url = text(entry, "source_url", name)?;
    let retrieved_at = text(entry, "retrieved_at", name)?;
    let readme = read_pin(pins_dir, text(entry, "readme", name)?)?;

    let mut license = None;
    if let Some(license_path) = entry.get("license_file").and_then(Json::as_str) {
        license = apache_license(&read_pin(pins_dir, license_path)?);
    }
    if license.is_none() {
        license = apache_license(&readme);
    }
    let stated_format = readme.contains("MJCF").then_some("MJCF");

    let mut fields = vec![
        ("id", string_value(id)),
        ("label", string_value(label)),
        ("kind", string_value("SimulationAsset")),
        ("source_url", string_value(source_url)),
        ("retrieved_at", string_value(retrieved_at)),
    ];
    if let Some(license) = license {
        fields.push(("license", string_value(license)));
    }
    if let Some(asset_format) = stated_format {
        fields.push(("format", string_value(asset_format)));
    }

    if readme.contains("The Robot Studio SO101 robot") && readme.contains(robot.repo) {
        edges.push(obj(vec![
            ("from", string_value(id)),
            ("to", string_value(robot.id)),
            ("relation", string_value("describes")),
            ("asserting_source", string_value(source_url)),
        ]));
    }

    let overview = overview_commit(&readme, "so101_new_calib.xml").ok_or_else(|| {
        format!("error: {name}'s pinned README does not link 'so101_new_calib.xml' at an upstream commit")
    })?;
    let step_one = step_one_commit(&readme).ok_or_else(|| {
        format!(
            "error: {name}'s pinned README does not name a commit SHA at MJCF derivation step 1"
        )
    })?;
    if overview != step_one {
        let readme_url = text(entry, "readme_url", name)?;
        let subject = match stated_format {
            Some(asset_format) => format!(
                "upstream commit of {} {id} {asset_format}",
                github_repo_name(source_url)
            ),
            None => format!("upstream commit of {} {id}", github_repo_name(source_url)),
        };
        conflicts.push(obj(vec![
            ("id", string_value("menagerie-upstream-commit")),
            ("subject", string_value(&subject)),
            ("status", string_value("unresolved")),
            (
                "claims",
                Json::Arr(vec![
                    obj(vec![
                        (
                            "value",
                            string_value(&format!(
                                "{overview} (Overview link to so101_new_calib.xml)"
                            )),
                        ),
                        ("source_url", string_value(readme_url)),
                    ]),
                    obj(vec![
                        (
                            "value",
                            string_value(&format!("{step_one} (MJCF derivation step 1)")),
                        ),
                        ("source_url", string_value(readme_url)),
                    ]),
                ]),
            ),
        ]));
    }
    Ok(obj(fields))
}

// `rebuild` reads the manifest, walks its nodes in order, and writes the
// reconstructed snapshot with `serialize_snapshot`. It reads only files the
// manifest lists under the pins directory, adds no clock or randomness, and
// writes only the output path, so two runs on the same pins are
// byte-identical. Like `emit`, success prints nothing and every error leaves
// no output file behind. `live` reuses the same rules through
// `rebuild_document`, so no linkability or conflict judgement lives anywhere
// else.
fn rebuild_snapshot(pins_dir: &str, output_path: &str) -> Result<String, String> {
    let doc = rebuild_document(pins_dir)?;
    let out = serialize_snapshot(&doc);
    fs::write(output_path, out)
        .map_err(|error| format!("error: cannot write snapshot '{output_path}': {error}"))?;
    Ok(String::new())
}

// The snapshot document the rebuild rules produce for one pins directory.
fn rebuild_document(pins_dir: &str) -> Result<Json, String> {
    let manifest_path = format!("{pins_dir}/manifest.json");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("error: cannot read pins manifest '{manifest_path}': {error}"))?;
    let manifest = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid pins manifest '{manifest_path}': {error}"))?;
    let entries = manifest
        .get("nodes")
        .and_then(Json::as_arr)
        .ok_or_else(|| {
            format!("error: pins manifest '{manifest_path}' is missing a 'nodes' array")
        })?;
    let robot = manifest_robot(entries)?;
    let datasets = manifest_datasets(entries)?;

    let mut nodes: Vec<Json> = Vec::new();
    let mut edges: Vec<Json> = Vec::new();
    let mut conflicts: Vec<Json> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let name = match entry.get("id").and_then(Json::as_str) {
            Some(id) => format!("node '{id}'"),
            None => format!("manifest node #{}", index + 1),
        };
        let node = match text(entry, "kind", &name)? {
            "Dataset" => {
                rebuild_dataset(pins_dir, entry, &name, &robot, &mut edges, &mut conflicts)?
            }
            "Model" => rebuild_model(pins_dir, entry, &name, &datasets, &mut edges)?,
            "Robot" => rebuild_robot(pins_dir, entry, &name)?,
            "SimulationAsset" => rebuild_simulation_asset(
                pins_dir,
                entry,
                &name,
                &robot,
                &mut edges,
                &mut conflicts,
            )?,
            other => {
                return Err(format!(
                    "error: {name} has kind '{other}', which the rebuild rules do not cover"
                ))
            }
        };
        nodes.push(node);
    }

    let doc = obj(vec![
        ("nodes", Json::Arr(nodes)),
        ("edges", Json::Arr(edges)),
        ("conflicts", Json::Arr(conflicts)),
    ]);
    Ok(doc)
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

// ---- parquet: priora's three tables ----
//
// `live` writes what it fetched as three flat Parquet tables and `ask` reads
// them back: nodes (id, kind, and every property column the nodes carry, all
// nullable strings), edges (from, to, relation, asserting_source), and
// conflicts (one row per claim: conflict_id, subject, status, claim_value,
// claim_source_url, so no claim is lost). Rows are sorted before writing and
// the writer adds no clock, so the same fetched data writes the same bytes.

// One table as columns of nullable strings: every column carries one value
// per row, in the fixed column order the caller chose.
struct Table {
    columns: Vec<(String, Vec<Option<String>>)>,
}

// One Parquet row as read back: column name to nullable string value, in
// file column order.
type TableRow = Vec<(String, Option<String>)>;

// The value a table row's column carries, or an error naming the row: a
// missing column or a null cell never reaches the graph or the answer.
fn row_text<'a>(
    row: &'a [(String, Option<String>)],
    column: &str,
    name: &str,
) -> Result<&'a str, String> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
        .ok_or_else(|| format!("error: {name} is missing a '{column}' string"))
}

// The snapshot's nodes as a table: id and kind first, then every other
// property the nodes carry as one sorted column, rows sorted by id. Only
// string properties are carried, which is all the rebuild ever writes.
fn nodes_table(doc: &Json) -> Result<Table, String> {
    let nodes = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .ok_or("error: the snapshot is missing a 'nodes' array")?;
    let mut rows: Vec<(String, Option<String>, BTreeMap<String, String>)> = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        let name = match node.get("id").and_then(Json::as_str) {
            Some(id) => format!("node '{id}'"),
            None => format!("node #{}", index + 1),
        };
        let id = text(node, "id", &name)?.to_owned();
        let kind = node.get("kind").and_then(Json::as_str).map(str::to_owned);
        let mut props = BTreeMap::new();
        if let Some(entries) = node.as_obj() {
            for (key, value) in entries {
                if key == "id" || key == "kind" {
                    continue;
                }
                match value {
                    Json::Str(value) => {
                        props.insert(key.clone(), value.clone());
                    }
                    _ => {
                        return Err(format!(
                            "error: {name} has a non-string property '{key}', which the Parquet tables do not carry"
                        ))
                    }
                }
            }
        }
        rows.push((id, kind, props));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut names: Vec<String> = rows
        .iter()
        .flat_map(|(_, _, props)| props.keys().cloned())
        .collect();
    names.sort();
    names.dedup();

    let mut columns = vec![
        (
            "id".to_owned(),
            rows.iter().map(|(id, _, _)| Some(id.clone())).collect(),
        ),
        (
            "kind".to_owned(),
            rows.iter().map(|(_, kind, _)| kind.clone()).collect(),
        ),
    ];
    for name in &names {
        columns.push((
            name.clone(),
            rows.iter()
                .map(|(_, _, props)| props.get(name).cloned())
                .collect(),
        ));
    }
    Ok(Table { columns })
}

// The snapshot's edges as a table, rows sorted by from, to, relation, and
// asserting_source.
fn edges_table(doc: &Json) -> Result<Table, String> {
    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .ok_or("error: the snapshot is missing an 'edges' array")?;
    let mut rows: Vec<[String; 4]> = Vec::new();
    for (index, edge) in edges.iter().enumerate() {
        let name = format!("edge {}", index + 1);
        rows.push([
            text(edge, "from", &name)?.to_owned(),
            text(edge, "to", &name)?.to_owned(),
            text(edge, "relation", &name)?.to_owned(),
            text(edge, "asserting_source", &name)?.to_owned(),
        ]);
    }
    rows.sort();
    let columns = ["from", "to", "relation", "asserting_source"]
        .into_iter()
        .enumerate()
        .map(|(position, name)| {
            (
                name.to_owned(),
                rows.iter().map(|row| Some(row[position].clone())).collect(),
            )
        })
        .collect();
    Ok(Table { columns })
}

// The snapshot's conflicts as a table with one row per claim, sorted by
// conflict_id, subject, claim_value, claim_source_url.
fn conflicts_table(doc: &Json) -> Result<Table, String> {
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .ok_or("error: the snapshot is missing a 'conflicts' array")?;
    let mut rows: Vec<[String; 5]> = Vec::new();
    for (index, conflict) in conflicts.iter().enumerate() {
        let name = format!("conflict {}", index + 1);
        let conflict_id = text(conflict, "id", &name)?.to_owned();
        let subject = text(conflict, "subject", &name)?.to_owned();
        let status = text(conflict, "status", &name)?.to_owned();
        let claims = conflict
            .get("claims")
            .and_then(Json::as_arr)
            .ok_or_else(|| format!("error: {name} is missing a 'claims' array"))?;
        for (claim_index, claim) in claims.iter().enumerate() {
            let claim_name = format!("claim {} of {name}", claim_index + 1);
            rows.push([
                conflict_id.clone(),
                subject.clone(),
                status.clone(),
                text(claim, "value", &claim_name)?.to_owned(),
                text(claim, "source_url", &claim_name)?.to_owned(),
            ]);
        }
    }
    rows.sort();
    let columns = [
        "conflict_id",
        "subject",
        "status",
        "claim_value",
        "claim_source_url",
    ]
    .into_iter()
    .enumerate()
    .map(|(position, name)| {
        (
            name.to_owned(),
            rows.iter().map(|row| Some(row[position].clone())).collect(),
        )
    })
    .collect();
    Ok(Table { columns })
}

// Write one table as a Parquet file: every column an optional UTF-8 string,
// uncompressed, one row group, no clock. The same table always writes the
// same bytes.
fn write_table(path: &str, table: &Table) -> Result<(), String> {
    let rows = table
        .columns
        .first()
        .map(|(_, values)| values.len())
        .unwrap_or(0);
    let fields: Vec<String> = table
        .columns
        .iter()
        .map(|(name, _)| format!("OPTIONAL BYTE_ARRAY {name} (UTF8);"))
        .collect();
    let schema = parse_message_type(&format!("message priora {{ {}}}", fields.join(" ")))
        .map_err(|error| format!("error: invalid Parquet schema for '{path}': {error}"))?;
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .build();
    let file = fs::File::create(path)
        .map_err(|error| format!("error: cannot create parquet '{path}': {error}"))?;
    let mut writer = SerializedFileWriter::new(file, Arc::new(schema), Arc::new(props))
        .map_err(|error| format!("error: cannot write parquet '{path}': {error}"))?;
    let mut group = writer
        .next_row_group()
        .map_err(|error| format!("error: cannot write parquet '{path}': {error}"))?;
    for (name, values) in &table.columns {
        let mut column = group
            .next_column()
            .map_err(|error| format!("error: cannot write parquet '{path}': {error}"))?
            .ok_or_else(|| format!("error: cannot write column '{name}' of '{path}'"))?;
        let mut batch: Vec<ByteArray> = Vec::with_capacity(rows);
        let mut levels: Vec<i16> = Vec::with_capacity(rows);
        for value in values {
            match value {
                Some(value) => {
                    batch.push(ByteArray::from(value.as_str()));
                    levels.push(1);
                }
                None => levels.push(0),
            }
        }
        column
            .typed::<ByteArrayType>()
            .write_batch(&batch, Some(&levels), None)
            .map_err(|error| format!("error: cannot write column '{name}' of '{path}': {error}"))?;
        column
            .close()
            .map_err(|error| format!("error: cannot write column '{name}' of '{path}': {error}"))?;
    }
    group
        .close()
        .map_err(|error| format!("error: cannot write parquet '{path}': {error}"))?;
    writer
        .close()
        .map_err(|error| format!("error: cannot write parquet '{path}': {error}"))?;
    Ok(())
}

// Read one Parquet file back into rows of nullable strings, in file column
// order: the mirror of write_table.
fn read_table(path: &str) -> Result<Vec<TableRow>, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("error: cannot read parquet '{path}': {error}"))?;
    let reader = SerializedFileReader::new(file)
        .map_err(|error| format!("error: invalid parquet '{path}': {error}"))?;
    let mut rows = Vec::new();
    for row in RowIter::from_file_into(Box::new(reader)) {
        let row =
            row.map_err(|error| format!("error: invalid parquet row in '{path}': {error}"))?;
        let mut out = Vec::new();
        for (name, field) in row.get_column_iter() {
            let value = match field {
                Field::Str(text) => Some(text.clone()),
                Field::Null => None,
                other => {
                    return Err(format!(
                        "error: parquet '{path}' column '{name}' must be a string or null, not {other:?}"
                    ))
                }
            };
            out.push((name.clone(), value));
        }
        rows.push(out);
    }
    Ok(rows)
}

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
const INTENTS: [&str; 3] = [
    "datasets_using_robot",
    "sim_assets_describing_robot",
    "models_derived_from_robot_datasets",
];

// The relation the models section answers: a Model's `derived_from` edge to a
// Dataset, asserted by the model card that names it.
const DERIVED_FROM: &str = "derived_from";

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
struct CompiledIntent {
    relation: String,
    robot_id: String,
    dataset: Option<usize>,
    query: String,
    params: BTreeMap<String, Value>,
}

// A compiled parameter as a Relate value: the committed intents bind only
// strings, and anything else is refused rather than silently dropped.
fn relate_value(value: &serde_json::Value) -> Result<Value, String> {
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
fn compile_intents() -> Result<Vec<CompiledIntent>, String> {
    let ontology_path = format!(
        "{}/ontology/lineage.native.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let ontology = ontographia_adapters::load_ontology_from_path(&ontology_path)
        .map_err(|error| format!("error: cannot load the committed ontology: {error}"))?;
    let engine = ontographia_core::engine::Engine::new(ontology);
    INTENTS
        .iter()
        .map(|name| {
            let path = format!("{}/intents/{name}.json", env!("CARGO_MANIFEST_DIR"));
            let raw = fs::read_to_string(&path)
                .map_err(|error| format!("error: cannot read intent '{path}': {error}"))?;
            let intent: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|error| format!("error: invalid intent '{path}': {error}"))?;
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

// The conflicts table rendered in the `render_conflicts` style: one block
// per (conflict_id, subject) in sorted order, one claim line per table row,
// only the unresolved ones — so no claim the fetch recorded is lost.
fn render_unresolved_conflicts(rows: &[TableRow]) -> Result<String, String> {
    let mut blocks: BTreeMap<(String, String), Vec<(String, String)>> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        let name = format!("conflict row {}", index + 1);
        let conflict_id = row_text(row, "conflict_id", &name)?;
        let subject = row_text(row, "subject", &name)?;
        let status = row_text(row, "status", &name)?;
        let claim_value = row_text(row, "claim_value", &name)?;
        let claim_source = row_text(row, "claim_source_url", &name)?;
        if status != "unresolved" {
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

// `ask`: answer the committed intents on one Parquet directory, no network.
fn ask_parquet_dir(parquet_dir: &str) -> Result<String, String> {
    let nodes = read_table(&format!("{parquet_dir}/nodes.parquet"))?;
    let edges = read_table(&format!("{parquet_dir}/edges.parquet"))?;
    let conflicts = read_table(&format!("{parquet_dir}/conflicts.parquet"))?;

    let db = Database::open(":memory:")
        .map_err(|error| format!("error: cannot open the in-memory graph: {error}"))?;
    let mut conn = db
        .connect()
        .map_err(|error| format!("error: cannot connect to the in-memory graph: {error}"))?;

    // Load nodes: one CREATE per node, the kind as the label, the row's
    // columns as the node's properties — `id` included, since the ontology
    // models it and the intents filter on it. All values as the one `$props`
    // parameter, so table data never enters the Cypher text.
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
                (_, Some(text)) => {
                    props.insert(column.clone(), Value::String(text.as_str().into()));
                }
                (_, None) => {}
            }
        }
        let query = match &kind {
            Some(kind) => format!("CREATE (n:{} $props)", cypher_ident(kind)),
            None => "CREATE (n $props)".to_owned(),
        };
        let params = BTreeMap::from([("props".to_owned(), Value::Map(props.into()))]);
        conn.query_with_params(&query, params)
            .map_err(|error| format!("error: cannot load {name} into the graph: {error}"))?;
    }

    // Load edges: one MATCH+CREATE per edge, on the nodes' `id` properties;
    // an edge whose endpoints do not exist matches nothing, like `traverse`.
    for (index, row) in edges.iter().enumerate() {
        let name = format!("edge {}", index + 1);
        let from = row_text(row, "from", &name)?;
        let to = row_text(row, "to", &name)?;
        let relation = row_text(row, "relation", &name)?;
        let source = row_text(row, "asserting_source", &name)?;
        let query = format!(
            "MATCH (a {{id: $from}}), (b {{id: $to}}) \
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

    // Execute the compiled intents once; each returned row already carries
    // the asserting source of the edge it arrived on.
    let intents = compile_intents()?;
    let robot_id = intents
        .first()
        .map(|intent| intent.robot_id.clone())
        .ok_or("error: no committed intents to answer")?;
    if intents.iter().any(|intent| intent.robot_id != robot_id) {
        return Err(format!(
            "error: the committed intents pin different robot ids than '{robot_id}'"
        ));
    }
    let mut links: Vec<(String, String, String, String)> = Vec::new();
    let mut models: Vec<(String, String, String, String)> = Vec::new();
    for intent in &intents {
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

    let mut out = String::new();
    if links.is_empty() {
        out.push_str(&format!(
            "Linked to {robot_id} (Ontographia intents on Relate): none\n"
        ));
    } else {
        out.push_str(&format!(
            "Linked to {robot_id} (Ontographia intents on Relate):\n"
        ));
        for (relation, id, label, source) in &links {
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
        for (model, label, dataset, source) in &models {
            if label.is_empty() {
                out.push_str(&format!("  {model}\n"));
            } else {
                out.push_str(&format!("  {model}  {label}\n"));
            }
            out.push_str(&format!("    derived_from: {dataset}\n"));
            out.push_str(&format!("    asserting_source: {source}\n"));
        }
    }
    out.push_str(&render_unresolved_conflicts(&conflicts)?);
    Ok(out)
}

// ---- live: fetch the pinned sources, write Parquet, answer ----
//
// `live` fetches metadata only — the same kinds of files the committed pins
// hold — live and unauthenticated from the six pinned public sources, writes
// them into a temp pins directory with a generated manifest whose URLs are
// sha-pinned in the committed manifest's shape, and lets the existing
// rebuild decide every edge and conflict. It then writes the three Parquet
// tables and answers on them exactly the way `ask` does. Never a video, a
// data shard, or a weight; never a token read or sent.

// The six pinned public sources the fetch resolves and downloads against:
// the GitHub robot and simulation asset, three Hugging Face datasets, and the
// Hugging Face model whose card names one of them.
const SO_ARM100_REPO: &str = "TheRobotStudio/SO-ARM100";
const MENAGERIE_REPO: &str = "google-deepmind/mujoco_menagerie";
const MENAGERIE_ASSET: &str = "robotstudio_so101";
const SVLA_DATASET: &str = "lerobot/svla_so101_pickplace";
const ARASH_DATASET: &str = "arash2060/so101-generalist-pretrain-v1";
const TABLE_DATASET: &str = "youliangtan/so101-table-cleanup";
const SMOLVLA3_MODEL: &str = "DozenDucc/smolvla3";

// Fetch one URL to text: unauthenticated curl with a fixed argument vector
// (no shell, no token read or sent), 30 seconds and 5 MB caps.
fn fetch_text(url: &str) -> Result<String, String> {
    let output = Command::new("curl")
        .arg("-fsSL")
        .arg("--max-time")
        .arg("30")
        .arg("--max-filesize")
        .arg("5000000")
        .arg("-A")
        .arg("priora")
        .arg(url)
        .output()
        .map_err(|error| format!("error: cannot run curl for '{url}': {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "error: cannot fetch '{url}': curl exited {}; {}",
            output.status,
            stderr.trim_end()
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| format!("error: '{url}' returned bytes that are not UTF-8"))
}

// A 40-hex commit sha, or an error naming where it came from: the URLs the
// generated manifest pins are only ever a sha the source itself states.
fn hex_sha(sha: &str, url: &str) -> Result<String, String> {
    if sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(sha.to_owned())
    } else {
        Err(format!(
            "error: '{url}' named '{sha}', which is not a 40-hex commit sha"
        ))
    }
}

// The `sha` field a JSON API response states.
fn response_sha(url: &str, text: &str) -> Result<String, String> {
    let doc = Parser::new(text)
        .parse()
        .map_err(|error| format!("error: invalid JSON from '{url}': {error}"))?;
    let sha = doc
        .get("sha")
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: '{url}' states no 'sha' string"))?;
    hex_sha(sha, url)
}

// The `sha` of the first commit a GitHub commits-with-path listing returns:
// the latest commit touching the asset.
fn first_response_sha(url: &str, text: &str) -> Result<String, String> {
    let doc = Parser::new(text)
        .parse()
        .map_err(|error| format!("error: invalid JSON from '{url}': {error}"))?;
    let sha = doc
        .as_arr()
        .and_then(|commits| commits.first())
        .and_then(|commit| commit.get("sha"))
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: '{url}' lists no commit with a 'sha'"))?;
    hex_sha(sha, url)
}

// The real fetch time in UTC, as the `retrieved_at` the generated manifest
// records: the only clock `live` writes anywhere.
fn utc_now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0);
    iso_from_unix_secs(secs)
}

// Unix seconds as UTC YYYY-MM-DDTHH:MM:SSZ.
fn iso_from_unix_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let time = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3600,
        (time % 3600) / 60,
        time % 60
    )
}

// The civil date of a Unix day (Howard Hinnant's civil_from_days).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

// Write one fetched file into the temp pins directory.
fn write_pin(pins_dir: &str, relative: &str, contents: &str) -> Result<(), String> {
    let path = format!("{pins_dir}/{relative}");
    if let Some(dir) = std::path::Path::new(&path).parent() {
        fs::create_dir_all(dir).map_err(|error| {
            format!(
                "error: cannot create the pins directory '{}': {error}",
                dir.display()
            )
        })?;
    }
    fs::write(&path, contents)
        .map_err(|error| format!("error: cannot write the fetched pin '{path}': {error}"))
}

// Fetch the six pinned sources' metadata at their current revisions and
// write the temp pins directory: the same kinds of files the committed pins
// hold plus a generated manifest in the committed manifest's shape, every
// URL sha-pinned and one real retrieval time for the whole fetch.
fn live_pins(pins_dir: &str, retrieved_at: &str) -> Result<(), String> {
    let head_url = format!("https://api.github.com/repos/{SO_ARM100_REPO}/commits/HEAD");
    let so_arm100_sha = response_sha(&head_url, &fetch_text(&head_url)?)?;
    let menagerie_url = format!(
        "https://api.github.com/repos/{MENAGERIE_REPO}/commits?path={MENAGERIE_ASSET}&per_page=1"
    );
    let menagerie_sha = first_response_sha(&menagerie_url, &fetch_text(&menagerie_url)?)?;
    let svla_url = format!("https://huggingface.co/api/datasets/{SVLA_DATASET}");
    let svla_sha = response_sha(&svla_url, &fetch_text(&svla_url)?)?;
    let arash_url = format!("https://huggingface.co/api/datasets/{ARASH_DATASET}");
    let arash_sha = response_sha(&arash_url, &fetch_text(&arash_url)?)?;
    let table_url = format!("https://huggingface.co/api/datasets/{TABLE_DATASET}");
    let table_sha = response_sha(&table_url, &fetch_text(&table_url)?)?;
    let model_url = format!("https://huggingface.co/api/models/{SMOLVLA3_MODEL}");
    let model_sha = response_sha(&model_url, &fetch_text(&model_url)?)?;

    let robot_license = fetch_text(&format!(
        "https://raw.githubusercontent.com/{SO_ARM100_REPO}/{so_arm100_sha}/LICENSE"
    ))?;
    let asset_readme = fetch_text(&format!(
        "https://raw.githubusercontent.com/{MENAGERIE_REPO}/{menagerie_sha}/{MENAGERIE_ASSET}/README.md"
    ))?;
    let asset_license = fetch_text(&format!(
        "https://raw.githubusercontent.com/{MENAGERIE_REPO}/{menagerie_sha}/{MENAGERIE_ASSET}/LICENSE"
    ))?;
    let svla_card = fetch_text(&format!(
        "https://huggingface.co/datasets/{SVLA_DATASET}/resolve/{svla_sha}/README.md"
    ))?;
    let svla_info = fetch_text(&format!(
        "https://huggingface.co/datasets/{SVLA_DATASET}/resolve/{svla_sha}/meta/info.json"
    ))?;
    let arash_card = fetch_text(&format!(
        "https://huggingface.co/datasets/{ARASH_DATASET}/resolve/{arash_sha}/README.md"
    ))?;
    let arash_info = fetch_text(&format!(
        "https://huggingface.co/datasets/{ARASH_DATASET}/resolve/{arash_sha}/meta/info.json"
    ))?;
    let table_card = fetch_text(&format!(
        "https://huggingface.co/datasets/{TABLE_DATASET}/resolve/{table_sha}/README.md"
    ))?;
    let table_info = fetch_text(&format!(
        "https://huggingface.co/datasets/{TABLE_DATASET}/resolve/{table_sha}/meta/info.json"
    ))?;
    let model_card = fetch_text(&format!(
        "https://huggingface.co/{SMOLVLA3_MODEL}/resolve/{model_sha}/README.md"
    ))?;

    write_pin(pins_dir, "so-arm100/LICENSE", &robot_license)?;
    write_pin(
        pins_dir,
        &format!("{MENAGERIE_ASSET}/README.md"),
        &asset_readme,
    )?;
    write_pin(
        pins_dir,
        &format!("{MENAGERIE_ASSET}/LICENSE"),
        &asset_license,
    )?;
    write_pin(pins_dir, "svla_so101_pickplace/README.md", &svla_card)?;
    write_pin(pins_dir, "svla_so101_pickplace/info.json", &svla_info)?;
    write_pin(
        pins_dir,
        "so101-generalist-pretrain-v1/README.md",
        &arash_card,
    )?;
    write_pin(
        pins_dir,
        "so101-generalist-pretrain-v1/info.json",
        &arash_info,
    )?;
    write_pin(pins_dir, "so101-table-cleanup/README.md", &table_card)?;
    write_pin(pins_dir, "so101-table-cleanup/info.json", &table_info)?;
    write_pin(pins_dir, "smolvla3/README.md", &model_card)?;

    let manifest = obj(vec![(
        "nodes",
        Json::Arr(vec![
            obj(vec![
                ("id", string_value("1")),
                ("kind", string_value("Dataset")),
                ("label", string_value("lerobot/svla_so101_pickplace dataset")),
                (
                    "source_url",
                    string_value(&format!("https://huggingface.co/datasets/{SVLA_DATASET}")),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                (
                    "info_json_url",
                    string_value(&format!(
                        "https://huggingface.co/datasets/{SVLA_DATASET}/blob/{svla_sha}/meta/info.json"
                    )),
                ),
                ("card", string_value("svla_so101_pickplace/README.md")),
                ("info_json", string_value("svla_so101_pickplace/info.json")),
            ]),
            obj(vec![
                ("id", string_value("SO-101")),
                ("kind", string_value("Robot")),
                (
                    "label",
                    string_value("SO-101 follower arm (SO-ARM100 open hardware repository)"),
                ),
                (
                    "source_url",
                    string_value(&format!("https://github.com/{SO_ARM100_REPO}/tree/{so_arm100_sha}")),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                ("license_file", string_value("so-arm100/LICENSE")),
            ]),
            obj(vec![
                ("id", string_value("2")),
                ("kind", string_value("Dataset")),
                (
                    "label",
                    string_value("arash2060/so101-generalist-pretrain-v1 dataset"),
                ),
                (
                    "source_url",
                    string_value(&format!("https://huggingface.co/datasets/{ARASH_DATASET}")),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                (
                    "info_json_url",
                    string_value(&format!(
                        "https://huggingface.co/datasets/{ARASH_DATASET}/blob/{arash_sha}/meta/info.json"
                    )),
                ),
                ("card", string_value("so101-generalist-pretrain-v1/README.md")),
                ("info_json", string_value("so101-generalist-pretrain-v1/info.json")),
            ]),
            obj(vec![
                ("id", string_value("3")),
                ("kind", string_value("Dataset")),
                (
                    "label",
                    string_value("youliangtan/so101-table-cleanup dataset"),
                ),
                (
                    "source_url",
                    string_value(&format!(
                        "https://huggingface.co/datasets/{TABLE_DATASET}"
                    )),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                (
                    "info_json_url",
                    string_value(&format!(
                        "https://huggingface.co/datasets/{TABLE_DATASET}/blob/{table_sha}/meta/info.json"
                    )),
                ),
                ("card", string_value("so101-table-cleanup/README.md")),
                ("info_json", string_value("so101-table-cleanup/info.json")),
            ]),
            obj(vec![
                ("id", string_value(MENAGERIE_ASSET)),
                ("kind", string_value("SimulationAsset")),
                (
                    "label",
                    string_value("The Robot Studio SO101 Description (MJCF)"),
                ),
                (
                    "source_url",
                    string_value(&format!(
                        "https://github.com/{MENAGERIE_REPO}/tree/{menagerie_sha}/{MENAGERIE_ASSET}"
                    )),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                ("readme", string_value(&format!("{MENAGERIE_ASSET}/README.md"))),
                ("license_file", string_value(&format!("{MENAGERIE_ASSET}/LICENSE"))),
                (
                    "readme_url",
                    string_value(&format!(
                        "https://github.com/{MENAGERIE_REPO}/blob/{menagerie_sha}/{MENAGERIE_ASSET}/README.md"
                    )),
                ),
            ]),
            obj(vec![
                ("id", string_value(SMOLVLA3_MODEL)),
                ("kind", string_value("Model")),
                (
                    "label",
                    string_value(&format!("{SMOLVLA3_MODEL} model")),
                ),
                (
                    "source_url",
                    string_value(&format!("https://huggingface.co/{SMOLVLA3_MODEL}")),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                ("card", string_value("smolvla3/README.md")),
                (
                    "card_url",
                    string_value(&format!(
                        "https://huggingface.co/{SMOLVLA3_MODEL}/blob/{model_sha}/README.md"
                    )),
                ),
            ]),
        ]),
    )]);
    write_pin(pins_dir, "manifest.json", &serialize_snapshot(&manifest))
}

// `live`: fetch into a temp pins directory, rebuild through the existing
// rebuild rules, write the three Parquet tables into OUT_DIR, then answer on
// OUT_DIR exactly the way `ask` does. A failed fetch or rebuild leaves no
// output directory behind, and the temp pins directory is removed on every
// exit — a `?` error return included — by the guard bound below.

// The temp directory a step owns and must not leak: removed, with everything
// under it, when the guard drops. Binding one before the first fallible step
// makes every later `?` return clean the directory up on the way out.
struct TempDirGuard(String);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn live_fetch_and_answer(out_dir: &str) -> Result<String, String> {
    let temp = format!(
        "{}/priora-live-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&temp);
    let pins_dir = format!("{temp}/pins");
    let _temp_dir = TempDirGuard(temp);
    fs::create_dir_all(&pins_dir).map_err(|error| {
        format!("error: cannot create the temp pins directory '{pins_dir}': {error}")
    })?;
    let retrieved_at = utc_now_iso();
    live_pins(&pins_dir, &retrieved_at)?;
    let doc = rebuild_document(&pins_dir)?;

    fs::create_dir_all(out_dir).map_err(|error| {
        format!("error: cannot create the output directory '{out_dir}': {error}")
    })?;
    write_table(&format!("{out_dir}/nodes.parquet"), &nodes_table(&doc)?)?;
    write_table(&format!("{out_dir}/edges.parquet"), &edges_table(&doc)?)?;
    write_table(
        &format!("{out_dir}/conflicts.parquet"),
        &conflicts_table(&doc)?,
    )?;
    ask_parquet_dir(out_dir)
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
        Some("rebuild") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'rebuild' needs exactly two arguments: a local pins directory and an output snapshot JSON\n\n{USAGE}"
                ));
            }
            rebuild_snapshot(&args[1], &args[2])
        }
        Some("traverse") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'traverse' needs exactly two arguments: a local snapshot JSON and a robot id\n\n{USAGE}"
                ));
            }
            traverse_snapshot(&args[1], &args[2])
        }
        Some("live") => {
            if args.len() != 2 {
                return Err(format!(
                    "error: 'live' needs exactly one argument: an output directory\n\n{USAGE}"
                ));
            }
            live_fetch_and_answer(&args[1])
        }
        Some("ask") => {
            if args.len() != 2 {
                return Err(format!(
                    "error: 'ask' needs exactly one argument: a Parquet directory\n\n{USAGE}"
                ));
            }
            ask_parquet_dir(&args[1])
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
        assert!(output.contains("priora emit"), "{output}");
        assert!(output.contains("priora rebuild"), "{output}");
        assert!(output.contains("priora traverse"), "{output}");
        // Help wins over the rebuild arity check too.
        let output = run(&args(&["rebuild", "--help"]))
            .expect("rebuild --help should print usage and succeed");
        assert_eq!(output, USAGE);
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

    // ---- rebuild: the snapshot from pinned metadata (issue #21) ----

    // The two upstream commits the pinned Menagerie README cites; the
    // rebuild must read them out of that README's text, never assume them.
    const OVERVIEW_SHA: &str = "608122e9ac330a753735f2e18aee73338e9ac407";
    const DERIVATION_SHA: &str = "aec17bbc256d1a7342d53aaa4950595d4c30b40d";

    // The committed pins: the manifest plus the pinned card, info.json,
    // README, and LICENSE files the snapshot's recorded values came from.
    fn pins_dir() -> String {
        format!("{}/fixtures/pins", env!("CARGO_MANIFEST_DIR"))
    }

    // Every file under a directory, relative path to bytes, for before and
    // after equality checks that a rebuild never writes its own inputs.
    fn dir_bytes(dir: &str) -> Vec<(String, Vec<u8>)> {
        fn walk(dir: &std::path::Path, prefix: &str, files: &mut Vec<(String, Vec<u8>)>) {
            for entry in fs::read_dir(dir).expect("the directory should be readable") {
                let entry = entry.expect("a directory entry should be readable");
                let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, &name, files);
                } else {
                    files.push((
                        name.clone(),
                        fs::read(&path).expect("a file should be readable"),
                    ));
                }
            }
        }
        let mut files = Vec::new();
        walk(std::path::Path::new(dir), "", &mut files);
        files.sort();
        files
    }

    // The committed pins copied into a fresh temp directory, so a test can
    // mutate one pinned file and prove the rebuild reads its inputs. The
    // committed pin under fixtures/pins/ is never written, so it stays
    // byte-for-byte identical throughout — which is also why the tests can
    // run in parallel threads.
    fn copied_pins(tag: &str) -> String {
        let to = format!(
            "{}/priora-pins-{}-{tag}",
            std::env::temp_dir().display(),
            std::process::id()
        );
        fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
            fs::create_dir_all(to).expect("the temp pins directory should be creatable");
            for entry in fs::read_dir(from).expect("the pins directory should be readable") {
                let entry = entry.expect("a pins entry should be readable");
                let target = to.join(entry.file_name());
                let is_dir = entry
                    .file_type()
                    .expect("a pins entry type should be readable")
                    .is_dir();
                if is_dir {
                    copy_dir(&entry.path(), &target);
                } else {
                    fs::copy(entry.path(), &target).expect("a pinned file should be copyable");
                }
            }
        }
        copy_dir(std::path::Path::new(&pins_dir()), std::path::Path::new(&to));
        to
    }

    // Rebuild the committed pins to a fresh temp file and return its path.
    fn rebuilt_snapshot(tag: &str) -> String {
        let pins = pins_dir();
        let out = temp_path(tag);
        run(&args(&["rebuild", pins.as_str(), out.as_str()]))
            .expect("rebuild of the committed pins should succeed");
        out
    }

    // A JSON file on disk, parsed once, so tests pin facts by id instead of
    // string-matching the file's shape.
    fn parsed_file(path: &str) -> Json {
        let raw = fs::read_to_string(path).expect("the file should be readable");
        Parser::new(&raw)
            .parse()
            .expect("the file should be valid JSON")
    }

    // The node carrying this id in a parsed snapshot document.
    fn node_with_id<'a>(doc: &'a Json, id: &str) -> &'a Json {
        doc.get("nodes")
            .and_then(Json::as_arr)
            .expect("nodes array")
            .iter()
            .find(|node| node.get("id").and_then(Json::as_str) == Some(id))
            .unwrap_or_else(|| panic!("node '{id}' must be in the snapshot"))
    }

    // The conflict carrying this id in a parsed snapshot document.
    fn doc_with_conflict_id<'a>(doc: &'a Json, id: &str) -> &'a Json {
        doc.get("conflicts")
            .and_then(Json::as_arr)
            .expect("conflicts array")
            .iter()
            .find(|conflict| conflict.get("id").and_then(Json::as_str) == Some(id))
            .unwrap_or_else(|| panic!("conflict '{id}' must be in the snapshot"))
    }

    #[test]
    fn two_rebuilds_from_the_committed_pins_are_byte_identical() {
        let pins = pins_dir();
        let first = temp_path("rebuild-twice-first");
        let second = temp_path("rebuild-twice-second");

        run(&args(&["rebuild", pins.as_str(), first.as_str()]))
            .expect("the first rebuild should succeed");
        run(&args(&["rebuild", pins.as_str(), second.as_str()]))
            .expect("the second rebuild should succeed");
        let first_bytes = fs::read(&first).expect("the first rebuild should be readable");
        let second_bytes = fs::read(&second).expect("the second rebuild should be readable");
        assert!(
            !first_bytes.is_empty(),
            "rebuild must write the snapshot out, not an empty file"
        );
        assert_eq!(
            first_bytes, second_bytes,
            "two rebuilds from the same pins must be byte-identical"
        );

        let _ = fs::remove_file(&first);
        let _ = fs::remove_file(&second);
    }

    #[test]
    fn rebuild_from_the_committed_pins_is_byte_identical_to_the_committed_snapshot() {
        // The committed snapshot stops being only hand-maintained the
        // moment the pinned public metadata it claims to represent rebuilds
        // it exactly, trailing newline included — and a rebuild never
        // writes the pins it read.
        let pins_before = dir_bytes(&pins_dir());
        let out = rebuilt_snapshot("committed");
        let rebuilt = fs::read(&out).expect("the rebuilt snapshot should be readable");
        let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
        assert_eq!(
            rebuilt, committed,
            "rebuild from the committed pins must reproduce the committed bytes exactly"
        );
        assert_eq!(
            dir_bytes(&pins_dir()),
            pins_before,
            "rebuild must not overwrite the pins it reads"
        );
        let _ = fs::remove_file(&out);
    }

    #[test]
    fn the_rebuilt_snapshot_passes_check_against_the_committed_schema() {
        let out = rebuilt_snapshot("check");
        let schema = schema_path();
        let output = run(&args(&["check", out.as_str(), schema.as_str()]))
            .expect("the rebuilt snapshot should conform to the committed schema");
        assert!(output.contains("OK"), "{output}");
        // The counts come from the parsed committed snapshot, not from here.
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
        assert!(
            output.contains(&format!("nodes: {nodes}, edges: {edges}")),
            "{output}"
        );
        let _ = fs::remove_file(&out);
    }

    #[test]
    fn list_emit_and_traverse_on_the_rebuilt_snapshot_succeed() {
        let out = rebuilt_snapshot("reads");
        let listed = run(&args(&["list", out.as_str()]))
            .expect("list on the rebuilt snapshot should succeed");
        assert_eq!(
            listed,
            listing(),
            "the rebuilt snapshot must list exactly like the committed fixture"
        );

        let emitted = temp_path("rebuild-reads-emit");
        run(&args(&["emit", out.as_str(), emitted.as_str()]))
            .expect("emit on the rebuilt snapshot should succeed");
        assert_eq!(
            fs::read(&emitted).expect("the emitted file should be readable"),
            fs::read(&out).expect("the rebuilt snapshot should be readable"),
            "emit of the rebuilt snapshot must reproduce its bytes"
        );

        let walked = run(&args(&["traverse", out.as_str(), "SO-101"]))
            .expect("traverse from SO-101 on the rebuilt snapshot should succeed");
        let committed_walk = run(&args(&["traverse", fixture_path().as_str(), "SO-101"]))
            .expect("traverse from SO-101 on the committed fixture should succeed");
        assert_eq!(
            walked, committed_walk,
            "the rebuilt snapshot must walk exactly like the committed fixture"
        );

        let _ = fs::remove_file(&out);
        let _ = fs::remove_file(&emitted);
    }

    #[test]
    fn rebuild_without_two_arguments_is_an_error() {
        let error = run(&args(&["rebuild"])).expect_err("rebuild with no arguments should fail");
        assert!(error.contains("needs exactly two arguments"), "{error}");
        assert!(error.contains("Usage:"), "{error}");

        let error = run(&args(&["rebuild", "fixtures/pins"]))
            .expect_err("rebuild with one argument should fail");
        assert!(error.contains("needs exactly two arguments"), "{error}");

        let error = run(&args(&["rebuild", "a", "b.json", "c.json"]))
            .expect_err("rebuild with three arguments should fail");
        assert!(error.contains("needs exactly two arguments"), "{error}");
    }

    #[test]
    fn a_failed_rebuild_is_an_error_that_creates_no_output_file() {
        // Every failure mode — a missing pins directory, a pins directory
        // with no manifest, a manifest listing a file the directory does not
        // carry, and invalid JSON in the manifest or a pinned info.json —
        // must be an error, and none may leave an output file behind.
        let out = temp_path("rebuild-missing-dir");
        let error = run(&args(&["rebuild", "fixtures/does-not-exist", out.as_str()]))
            .expect_err("a missing pins directory must fail the rebuild");
        assert!(error.contains("cannot read pins manifest"), "{error}");
        assert!(
            !std::path::Path::new(&out).exists(),
            "a failed rebuild must not create the output file"
        );

        let empty = format!(
            "{}/priora-pins-{}-empty",
            std::env::temp_dir().display(),
            std::process::id()
        );
        fs::create_dir_all(&empty).expect("the empty pins directory should be creatable");
        let out = temp_path("rebuild-no-manifest");
        let error = run(&args(&["rebuild", empty.as_str(), out.as_str()]))
            .expect_err("a pins directory with no manifest must fail the rebuild");
        assert!(error.contains("cannot read pins manifest"), "{error}");
        assert!(
            !std::path::Path::new(&out).exists(),
            "a failed rebuild must not create the output file"
        );
        let _ = fs::remove_dir_all(&empty);

        let pins = copied_pins("missing-pin");
        fs::remove_file(format!("{pins}/so101-generalist-pretrain-v1/info.json"))
            .expect("the copied pin should be removable");
        let out = temp_path("rebuild-missing-pin");
        let error = run(&args(&["rebuild", pins.as_str(), out.as_str()]))
            .expect_err("a manifest listing a missing file must fail the rebuild");
        assert!(error.contains("cannot read pinned file"), "{error}");
        assert!(
            !std::path::Path::new(&out).exists(),
            "a failed rebuild must not create the output file"
        );
        let _ = fs::remove_dir_all(&pins);

        let pins = copied_pins("invalid-manifest");
        fs::write(format!("{pins}/manifest.json"), "{\"nodes\": [")
            .expect("the copied manifest should be writable");
        let out = temp_path("rebuild-invalid-manifest");
        let error = run(&args(&["rebuild", pins.as_str(), out.as_str()]))
            .expect_err("invalid manifest JSON must fail the rebuild");
        assert!(error.contains("invalid pins manifest"), "{error}");
        assert!(
            !std::path::Path::new(&out).exists(),
            "a failed rebuild must not create the output file"
        );
        let _ = fs::remove_dir_all(&pins);

        let pins = copied_pins("invalid-info");
        fs::write(
            format!("{pins}/so101-generalist-pretrain-v1/info.json"),
            "{\"codebase_version\": ",
        )
        .expect("the copied info.json should be writable");
        let out = temp_path("rebuild-invalid-info");
        let error = run(&args(&["rebuild", pins.as_str(), out.as_str()]))
            .expect_err("invalid pinned info.json must fail the rebuild");
        assert!(error.contains("invalid pinned info.json"), "{error}");
        assert!(
            !std::path::Path::new(&out).exists(),
            "a failed rebuild must not create the output file"
        );
        let _ = fs::remove_dir_all(&pins);
    }

    #[test]
    fn a_mutated_codebase_version_changes_the_rebuild() {
        // The recorded codebase_version must be the pinned info.json's own
        // value: changing it in a copy of the pins must change the rebuild,
        // and the rebuilt node must carry the mutated value.
        let pins = copied_pins("mutant-codebase");
        let info = format!("{pins}/so101-generalist-pretrain-v1/info.json");
        let raw = fs::read_to_string(&info).expect("the pinned info.json copy should be readable");
        assert!(
            raw.contains("\"codebase_version\": \"v3.0\""),
            "the pinned info.json must state the committed codebase_version"
        );
        fs::write(
            &info,
            raw.replace(
                "\"codebase_version\": \"v3.0\"",
                "\"codebase_version\": \"v2.1.0\"",
            ),
        )
        .expect("the mutated info.json copy should be writable");

        let out = temp_path("rebuild-mutant-codebase");
        run(&args(&["rebuild", pins.as_str(), out.as_str()]))
            .expect("the mutated rebuild should still succeed");
        let rebuilt = fs::read(&out).expect("the mutated rebuild should be readable");
        let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
        assert_ne!(
            rebuilt, committed,
            "a changed pinned codebase_version must change the rebuild; equal bytes would mean the value was hardcoded"
        );
        let doc = parsed_file(&out);
        assert_eq!(
            text(node_with_id(&doc, "2"), "codebase_version", "node").expect("codebase_version"),
            "v2.1.0"
        );
        let _ = fs::remove_dir_all(&pins);
        let _ = fs::remove_file(&out);
    }

    #[test]
    fn a_mutated_robot_type_loses_the_uses_edge() {
        // The `uses` edge is the pinned info.json's own assertion: changing
        // dataset 2's robot_type to so100_follower must lose that edge, and
        // no replacement edge may appear for the dataset.
        let pins = copied_pins("mutant-robot-type");
        let info = format!("{pins}/so101-generalist-pretrain-v1/info.json");
        let raw = fs::read_to_string(&info).expect("the pinned info.json copy should be readable");
        assert!(
            raw.contains("\"robot_type\": \"so101_follower\""),
            "the pinned info.json must declare the committed robot_type"
        );
        fs::write(
            &info,
            raw.replace(
                "\"robot_type\": \"so101_follower\"",
                "\"robot_type\": \"so100_follower\"",
            ),
        )
        .expect("the mutated info.json copy should be writable");

        let out = temp_path("rebuild-mutant-robot-type");
        run(&args(&["rebuild", pins.as_str(), out.as_str()]))
            .expect("the mutated rebuild should still succeed");
        let rebuilt = fs::read(&out).expect("the mutated rebuild should be readable");
        let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
        assert_ne!(
            rebuilt, committed,
            "a changed pinned robot_type must change the rebuild; equal bytes would mean the edge was hardcoded"
        );
        let doc = parsed_file(&out);
        let edges = doc
            .get("edges")
            .and_then(Json::as_arr)
            .expect("edges array");
        for edge in edges {
            let from = text(edge, "from", "edge").expect("from");
            let to = text(edge, "to", "edge").expect("to");
            assert!(
                from != "2" && to != "2",
                "the uses edge from dataset '2' must disappear, and no replacement edge may touch it"
            );
        }
        let _ = fs::remove_dir_all(&pins);
        let _ = fs::remove_file(&out);
    }

    #[test]
    fn a_mutated_upstream_sha_changes_the_rebuild() {
        // Both upstream commits must be read out of the pinned README:
        // changing the Overview link's SHA in a copy must change the
        // rebuilt claim, with the derivation step's SHA untouched.
        let pins = copied_pins("mutant-sha");
        let readme = format!("{pins}/robotstudio_so101/README.md");
        let raw = fs::read_to_string(&readme).expect("the pinned README copy should be readable");
        assert!(
            raw.contains(OVERVIEW_SHA),
            "the pinned README must cite the committed Overview commit"
        );
        let mutated = "0123456789abcdef0123456789abcdef01234567";
        fs::write(&readme, raw.replace(OVERVIEW_SHA, mutated))
            .expect("the mutated README copy should be writable");

        let out = temp_path("rebuild-mutant-sha");
        run(&args(&["rebuild", pins.as_str(), out.as_str()]))
            .expect("the mutated rebuild should still succeed");
        let rebuilt = fs::read(&out).expect("the mutated rebuild should be readable");
        let committed = fs::read(fixture_path()).expect("committed fixture should be readable");
        assert_ne!(
            rebuilt, committed,
            "a changed pinned upstream SHA must change the rebuild; equal bytes would mean the SHA was hardcoded"
        );
        let doc = parsed_file(&out);
        let conflict = doc_with_conflict_id(&doc, "menagerie-upstream-commit");
        let claims = conflict
            .get("claims")
            .and_then(Json::as_arr)
            .expect("claims array");
        assert_eq!(claims.len(), 2, "both cited commits must stay claimed");
        assert_eq!(
            text(&claims[0], "value", "claim").expect("claim value"),
            format!("{mutated} (Overview link to so101_new_calib.xml)")
        );
        assert_eq!(
            text(&claims[1], "value", "claim").expect("claim value"),
            format!("{DERIVATION_SHA} (MJCF derivation step 1)")
        );
        let _ = fs::remove_dir_all(&pins);
        let _ = fs::remove_file(&out);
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

    // The committed conflicts as `ask` prints them: the committed block with
    // the `list` header swapped for `ask`'s.
    fn unresolved_conflicts_block() -> String {
        format!(
            "Unresolved conflicts:\n{}",
            committed_conflicts_block()
                .strip_prefix("Conflicts:\n")
                .expect("the committed block starts with 'Conflicts:'")
        )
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

    // ---- live/ask: intents, Parquet, and the answer (issue #44) ----

    // The golden compiled files were written by the v0.1.11 release binary;
    // compiling the same committed intents in-process must agree with them.
    // Each golden query must also bind its first relationship as a variable
    // and return that relationship's asserting_source, so the asserting
    // source travels inside the intent itself — never a follow-up query.
    #[test]
    fn the_in_process_compile_equals_each_golden_compiled_intent() {
        let ontology_path = format!(
            "{}/ontology/lineage.native.yaml",
            env!("CARGO_MANIFEST_DIR")
        );
        let ontology = ontographia_adapters::load_ontology_from_path(&ontology_path)
            .expect("the committed ontology should load");
        let engine = ontographia_core::engine::Engine::new(ontology);
        for name in INTENTS {
            let raw = fs::read_to_string(format!(
                "{}/intents/{name}.json",
                env!("CARGO_MANIFEST_DIR")
            ))
            .unwrap_or_else(|error| panic!("intent '{name}' should be readable: {error}"));
            let intent: serde_json::Value = serde_json::from_str(&raw)
                .unwrap_or_else(|error| panic!("intent '{name}' should be valid JSON: {error}"));
            let emitted = engine
                .build_from_json(&intent, ontographia_core::emit::Dialect::Cypher25)
                .unwrap_or_else(|error| panic!("intent '{name}' should compile: {error}"));
            let compiled = serde_json::json!({"query": emitted.query, "params": emitted.params});
            let golden_raw = fs::read_to_string(format!(
                "{}/intents/{name}.compiled.json",
                env!("CARGO_MANIFEST_DIR")
            ))
            .unwrap_or_else(|error| panic!("golden file for '{name}' should be readable: {error}"));
            let golden: serde_json::Value =
                serde_json::from_str(&golden_raw).unwrap_or_else(|error| {
                    panic!("golden file for '{name}' should be valid JSON: {error}")
                });
            assert_eq!(
                compiled, golden,
                "the in-process compile must equal the release-binary golden file"
            );
            let query = golden["query"]
                .as_str()
                .unwrap_or_else(|| panic!("golden file for '{name}' should carry a query string"));
            assert!(
                query.contains("-[link:") && query.contains("]->"),
                "the golden query for '{name}' must bind its first relationship as a variable:\n{query}"
            );
            assert!(
                query.contains("link.asserting_source AS source"),
                "the golden query for '{name}' must return the relationship's asserting_source:\n{query}"
            );
        }
    }

    #[test]
    fn the_fixed_followup_edge_source_query_is_gone() {
        // The asserting source now travels inside each compiled intent's own
        // RETURN, so the fixed follow-up query symbol must not remain
        // anywhere in the source, and `ask` runs one query per intent.
        let source = fs::read_to_string(format!("{}/src/main.rs", env!("CARGO_MANIFEST_DIR")))
            .expect("src/main.rs should be readable");
        let symbol = ["EDGE", "SOURCE", "QUERY"].join("_");
        assert!(
            !source.contains(&symbol),
            "the fixed follow-up edge-source query must not remain in src/main.rs"
        );
        let intents = compile_intents().expect("the committed intents should compile");
        assert_eq!(
            intents.len(),
            INTENTS.len(),
            "one compiled intent per committed intent"
        );
        for intent in &intents {
            assert!(
                intent.query.contains("-[link:") && intent.query.contains("link.asserting_source"),
                "each compiled intent must return its bound relationship's asserting_source:\n{}",
                intent.query
            );
        }
    }

    #[test]
    fn two_writes_of_the_same_table_are_byte_identical() {
        // The Parquet writer adds no clock, so the same table always writes
        // the same bytes — the recording on disk is reproducible from the
        // same fetched data.
        let out = rebuilt_snapshot("parquet-twice");
        let doc = parsed_file(&out);
        let tables = [
            (
                "nodes",
                nodes_table(&doc).expect("the nodes should tabulate"),
            ),
            (
                "edges",
                edges_table(&doc).expect("the edges should tabulate"),
            ),
            (
                "conflicts",
                conflicts_table(&doc).expect("the conflicts should tabulate"),
            ),
        ];
        let dir = format!(
            "{}/priora-parquet-{}-twice",
            std::env::temp_dir().display(),
            std::process::id()
        );
        fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
        for (name, table) in &tables {
            let first = format!("{dir}/{name}.parquet.first");
            let second = format!("{dir}/{name}.parquet.second");
            write_table(&first, table).expect("the first write should succeed");
            write_table(&second, table).expect("the second write should succeed");
            let first_bytes = fs::read(&first).expect("the first table should be readable");
            let second_bytes = fs::read(&second).expect("the second table should be readable");
            assert!(
                !first_bytes.is_empty(),
                "{name} must not write an empty file"
            );
            assert_eq!(
                first_bytes, second_bytes,
                "{name} must write byte-identical bytes on every run"
            );
        }
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_file(&out);
    }

    #[test]
    fn ask_on_parquet_from_the_committed_pins_answers_the_pinned_links() {
        // The no-network end to end: rebuild the committed pins, tabulate to
        // Parquet, and `ask` on that directory. The answer is the two links
        // the committed pins assert, each with the URL that asserts it, and
        // the committed conflicts — never a `uses` row for the dataset whose
        // robot type stays a conflict.
        let out = rebuilt_snapshot("ask-pins");
        let doc = parsed_file(&out);
        let dir = format!(
            "{}/priora-ask-{}-pins",
            std::env::temp_dir().display(),
            std::process::id()
        );
        fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
        write_table(
            &format!("{dir}/nodes.parquet"),
            &nodes_table(&doc).expect("the nodes should tabulate"),
        )
        .expect("the nodes table should write");
        write_table(
            &format!("{dir}/edges.parquet"),
            &edges_table(&doc).expect("the edges should tabulate"),
        )
        .expect("the edges table should write");
        write_table(
            &format!("{dir}/conflicts.parquet"),
            &conflicts_table(&doc).expect("the conflicts should tabulate"),
        )
        .expect("the conflicts table should write");

        let answer = run(&args(&["ask", dir.as_str()]))
            .expect("ask on the committed pins' Parquet should answer");
        // Rows sort by relation, then linked id, then asserting source.
        let expected = format!(
            "Linked to SO-101 (Ontographia intents on Relate):\n  \
             describes {ASSET_ID}  {ASSET_LABEL}\n    \
             asserting_source: {MENAGERIE_TREE_URL}\n  \
             uses      2  arash2060/so101-generalist-pretrain-v1 dataset\n    \
             asserting_source: {DATASET2_INFO_URL}\n\
             Models derived from datasets linked to SO-101: none\n{}",
            unresolved_conflicts_block()
        );
        assert_eq!(answer, expected);
        assert!(
            !answer.contains("  uses      1 "),
            "a conflict claim must not turn into a uses row: {answer}"
        );
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_file(&out);
    }

    #[test]
    fn ask_without_one_argument_is_an_error() {
        let error = run(&args(&["ask"])).expect_err("ask with no argument should fail");
        assert!(error.contains("needs exactly one argument"), "{error}");
        assert!(error.contains("Usage:"), "{error}");

        let error = run(&args(&["ask", "a", "b"])).expect_err("ask with two arguments should fail");
        assert!(error.contains("needs exactly one argument"), "{error}");

        let error = run(&args(&["live"])).expect_err("live with no argument should fail");
        assert!(error.contains("needs exactly one argument"), "{error}");
        assert!(error.contains("Usage:"), "{error}");
    }

    #[test]
    fn ask_on_a_missing_directory_is_an_error() {
        let error = run(&args(&["ask", "fixtures/does-not-exist"]))
            .expect_err("ask on a missing directory should fail");
        assert!(error.contains("cannot read parquet"), "{error}");
    }

    #[test]
    fn a_failing_live_step_removes_the_temp_pins_directory() {
        // The guard `live_fetch_and_answer` binds before its first fallible
        // step must remove the temp pins directory even when a later step
        // returns an error through `?`. The failure is the real one the
        // rebuild half of `live` reports — a pins directory with no manifest —
        // so no network is needed to exercise the cleanup.
        let dir = format!(
            "{}/priora-live-fail-{}",
            std::env::temp_dir().display(),
            std::process::id()
        );
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(format!("{dir}/pins"))
            .expect("the temp pins directory should be creatable");
        fn guarded_rebuild(dir: &str) -> Result<Json, String> {
            let _temp_dir = TempDirGuard(dir.to_owned());
            rebuild_document(&format!("{dir}/pins"))
        }
        let error = guarded_rebuild(&dir)
            .err()
            .unwrap_or_else(|| panic!("a rebuild with no manifest must fail"));
        assert!(error.contains("cannot read pins manifest"), "{error}");
        assert!(
            !std::path::Path::new(&dir).exists(),
            "a failing step must not leave the temp pins directory behind"
        );
    }

    // ---- a Model derived from a pinned dataset (issue #45) ----

    // The inline pins the model edge rules are tested on: one Robot, one
    // Dataset whose repository a model card may cite, and one Model whose
    // card is the test's argument. Synthetic bytes only, never committed.
    const MODEL_PINS_MANIFEST: &str = r#"{
  "nodes": [
    {
      "id": "SO-101",
      "kind": "Robot",
      "label": "SO-101 follower arm (synthetic)",
      "source_url": "https://github.com/TheRobotStudio/SO-ARM100/tree/141aea7bcac2744d92998e30268c413202a56f96",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "license_file": "robot/LICENSE"
    },
    {
      "id": "d1",
      "kind": "Dataset",
      "label": "youliangtan/so101-table-cleanup dataset (synthetic)",
      "source_url": "https://huggingface.co/datasets/youliangtan/so101-table-cleanup",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "info_json_url": "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/0123456789abcdef0123456789abcdef01234567/meta/info.json",
      "card": "d1/README.md",
      "info_json": "d1/info.json"
    },
    {
      "id": "m1",
      "kind": "Model",
      "label": "DozenDucc/smolvla3 model (synthetic)",
      "source_url": "https://huggingface.co/DozenDucc/smolvla3",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "card": "m1/README.md",
      "card_url": "https://huggingface.co/DozenDucc/smolvla3/blob/0123456789abcdef0123456789abcdef01234567/README.md"
    }
  ]
}"#;

    const MODEL_CARD_URL: &str =
        "https://huggingface.co/DozenDucc/smolvla3/blob/0123456789abcdef0123456789abcdef01234567/README.md";
    const MODEL_DATASET_INFO_URL: &str = "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/0123456789abcdef0123456789abcdef01234567/meta/info.json";

    // The pinned files the manifest above names, except the model card,
    // which each test supplies.
    const APACHE_HEADER: &str = "Apache License\nVersion 2.0\n";
    const MODEL_DATASET_CARD: &str = "\
---
license: apache-2.0
---
";
    const MODEL_DATASET_INFO: &str =
        "{\"codebase_version\": \"v3.0\", \"robot_type\": \"so101_follower\"}";

    // The front matter forms a model card's `datasets` may take.
    const CARD_DATASETS_STRING: &str = "\
---
license: apache-2.0
datasets: youliangtan/so101-table-cleanup
---
";
    const CARD_DATASETS_ID_LIST: &str = "\
---
license: apache-2.0
datasets:
  - id: youliangtan/so101-table-cleanup
    config: default
---
";
    const CARD_DATASETS_NAME_LIST: &str = "\
---
license: apache-2.0
datasets:
- youliangtan/so101-table-cleanup
---
";
    const CARD_DATASETS_UNRELATED: &str = "\
---
license: apache-2.0
datasets: someone/another-dataset
---
";
    // A `datasets` list whose entry carries a sibling field with a nested
    // list of its own: the bullets under an entry's `configs:` are metadata
    // about that entry, not further datasets, whatever name they carry.
    const CARD_DATASETS_NESTED_LIST: &str = "\
---
license: apache-2.0
datasets:
  - id: someone/another-dataset
    configs:
      - youliangtan/so101-table-cleanup
---
";
    const CARD_DATASETS_NESTED_LIST_SAME_COLUMN: &str = "\
---
license: apache-2.0
datasets:
- id: someone/another-dataset
  configs:
  - youliangtan/so101-table-cleanup
---
";
    // A valid `id:` list whose entry carries a nested list naming an
    // unrelated dataset: the entry still names the pinned one, once.
    const CARD_DATASETS_ID_LIST_NESTED: &str = "\
---
license: apache-2.0
datasets:
  - id: youliangtan/so101-table-cleanup
    configs:
      - someone/another-dataset
---
";
    const CARD_NO_FRONT_MATTER: &str = "# smolvla3\n\nA pick policy.\n";

    // Front-matter delimiters a real card may present without stating a
    // block: a byte-order mark before the opener, and closers a markdown
    // rule writes but YAML does not.
    const CARD_BOM_STRING: &str =
        "\u{FEFF}---\nlicense: apache-2.0\ndatasets: youliangtan/so101-table-cleanup\n---\n";
    const CARD_RULE_CLOSER: &str = "\
---
license: apache-2.0
datasets: youliangtan/so101-table-cleanup
----
";
    const CARD_TEXT_CLOSER: &str = "\
---
license: apache-2.0
datasets: youliangtan/so101-table-cleanup
--- trailing text
";

    // The inline model pins rebuilt and parsed: the manifest above, its three
    // pinned files, and the argument as the model's card. The guard removes
    // the temp pins directory on every exit, so nothing leaks.
    fn rebuilt_model_pins(tag: &str, card: &str) -> Json {
        let dir = format!(
            "{}/priora-model-pins-{}-{tag}",
            std::env::temp_dir().display(),
            std::process::id()
        );
        let _pins = TempDirGuard(dir.clone());
        for sub in ["robot", "d1", "m1"] {
            fs::create_dir_all(format!("{dir}/{sub}"))
                .expect("the inline pins subdirectory should be creatable");
        }
        fs::write(format!("{dir}/robot/LICENSE"), APACHE_HEADER)
            .expect("the pinned LICENSE should be writable");
        fs::write(format!("{dir}/d1/README.md"), MODEL_DATASET_CARD)
            .expect("the pinned dataset card should be writable");
        fs::write(format!("{dir}/d1/info.json"), MODEL_DATASET_INFO)
            .expect("the pinned info.json should be writable");
        fs::write(format!("{dir}/m1/README.md"), card)
            .expect("the pinned model card should be writable");
        fs::write(format!("{dir}/manifest.json"), MODEL_PINS_MANIFEST)
            .expect("the inline pins manifest should be writable");

        let out = format!("{dir}/snapshot.json");
        run(&args(&["rebuild", dir.as_str(), out.as_str()]))
            .expect("the inline model pins should rebuild");
        parsed_file(&out)
    }

    // The (from, to, asserting_source) triples of the `derived_from` edges a
    // rebuilt snapshot asserts.
    fn derived_from_edges(doc: &Json) -> Vec<(String, String, String)> {
        doc.get("edges")
            .and_then(Json::as_arr)
            .expect("edges array")
            .iter()
            .filter(|edge| edge.get("relation").and_then(Json::as_str) == Some("derived_from"))
            .map(|edge| {
                (
                    text(edge, "from", "edge").expect("from").to_owned(),
                    text(edge, "to", "edge").expect("to").to_owned(),
                    text(edge, "asserting_source", "edge")
                        .expect("asserting_source")
                        .to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn a_card_naming_a_pinned_dataset_as_a_string_asserts_derived_from() {
        let doc = rebuilt_model_pins("string", CARD_DATASETS_STRING);
        assert_eq!(
            derived_from_edges(&doc),
            vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
            "the string form must assert one derived_from edge to the manifest's dataset"
        );
    }

    #[test]
    fn a_card_naming_a_pinned_dataset_in_a_list_asserts_derived_from() {
        // Both list shapes a Hugging Face card writes: a bare repository name
        // per entry, and a mapping whose `id` field carries it.
        for (tag, card) in [
            ("name-list", CARD_DATASETS_NAME_LIST),
            ("id-list", CARD_DATASETS_ID_LIST),
        ] {
            let doc = rebuilt_model_pins(tag, card);
            assert_eq!(
                derived_from_edges(&doc),
                vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
                "the list form must assert one derived_from edge to the manifest's dataset"
            );
        }
    }

    #[test]
    fn a_card_naming_an_unrelated_dataset_asserts_no_edge() {
        let doc = rebuilt_model_pins("unrelated", CARD_DATASETS_UNRELATED);
        assert!(
            derived_from_edges(&doc).is_empty(),
            "a name no manifest Dataset carries is not an assertion"
        );
    }

    #[test]
    fn a_nested_list_under_a_sibling_key_asserts_no_edge() {
        // A `configs:` bullet list under a `datasets` entry is metadata
        // about that entry: the pinned dataset it names is not a second
        // dataset the card cites, in either list shape.
        for (tag, card) in [
            ("nested", CARD_DATASETS_NESTED_LIST),
            ("nested-same-column", CARD_DATASETS_NESTED_LIST_SAME_COLUMN),
        ] {
            let doc = rebuilt_model_pins(tag, card);
            assert!(
                derived_from_edges(&doc).is_empty(),
                "a nested list under a sibling key of a datasets entry may not assert the edge its name implies"
            );
        }
    }

    #[test]
    fn a_nested_list_neither_hides_nor_duplicates_the_entry_edge() {
        // The valid `id:` list form still asserts its one edge when the
        // entry also carries a nested list: the entry counts once, and the
        // nested bullets count not at all.
        let doc = rebuilt_model_pins("id-list-nested", CARD_DATASETS_ID_LIST_NESTED);
        assert_eq!(
            derived_from_edges(&doc),
            vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
            "the entry's own id must assert exactly one derived_from edge, nested bullets neither added nor removed"
        );
    }

    #[test]
    fn a_card_without_front_matter_asserts_no_edge() {
        let doc = rebuilt_model_pins("no-front-matter", CARD_NO_FRONT_MATTER);
        assert!(
            derived_from_edges(&doc).is_empty(),
            "no front matter names no dataset, so no edge may be invented"
        );
    }

    #[test]
    fn a_card_with_a_leading_bom_asserts_derived_from() {
        // A byte-order mark before the opener is an exporter's artifact,
        // not a statement: the block behind it still counts.
        let doc = rebuilt_model_pins("bom", CARD_BOM_STRING);
        assert_eq!(
            derived_from_edges(&doc),
            vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
            "a card whose front matter sits behind a byte-order mark still asserts its edge"
        );
    }

    #[test]
    fn a_card_without_an_exact_front_matter_closer_asserts_no_edge() {
        // A markdown rule, or `---` with trailing text, opens no block's
        // end: nothing between them is front matter.
        for (tag, card) in [
            ("rule-closer", CARD_RULE_CLOSER),
            ("text-closer", CARD_TEXT_CLOSER),
        ] {
            let doc = rebuilt_model_pins(tag, card);
            assert!(
                derived_from_edges(&doc).is_empty(),
                "a closer that is not exactly --- delimits no front matter, so no edge may be invented"
            );
        }
    }

    #[test]
    fn a_rebuilt_model_node_carries_the_ontology_properties_and_conforms() {
        let doc = rebuilt_model_pins("check", CARD_DATASETS_STRING);
        // The Model node: the property names the other kinds use, each value
        // from the manifest or the pinned card, and no other property.
        let model = node_with_id(&doc, "m1");
        assert_eq!(text(model, "kind", "node").expect("kind"), "Model");
        assert_eq!(
            text(model, "label", "node").expect("label"),
            "DozenDucc/smolvla3 model (synthetic)"
        );
        assert_eq!(
            text(model, "source_url", "node").expect("source_url"),
            "https://huggingface.co/DozenDucc/smolvla3"
        );
        assert_eq!(
            text(model, "retrieved_at", "node").expect("retrieved_at"),
            RETRIEVED
        );
        assert_eq!(
            text(model, "license", "node").expect("license"),
            "apache-2.0"
        );
        let model = model
            .as_obj()
            .expect("the node should be an object")
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<&str>>();
        assert_eq!(
            model,
            [
                "id",
                "label",
                "kind",
                "source_url",
                "retrieved_at",
                "license"
            ],
            "a Model node may carry no property the ontology does not model"
        );

        // The whole rebuilt snapshot, Model included, passes the committed
        // check, and the dataset keeps its own `uses` edge.
        let output = check_snapshot_texts(&serialize_snapshot(&doc))
            .expect("a snapshot with a rebuilt Model should conform to the committed schema");
        assert!(output.contains("OK"), "{output}");
        assert!(output.contains("nodes: 3, edges: 2"), "{output}");
        let edges = doc
            .get("edges")
            .and_then(Json::as_arr)
            .expect("edges array");
        assert_eq!(edges.len(), 2, "only the uses and derived_from edges");
    }

    #[test]
    fn ask_answers_the_models_derived_from_a_pinned_dataset() {
        // End to end on the inline pins: the two-hop compiled intent runs on
        // Relate and returns the `derived_from` edge's own asserting source
        // on each row, and the answer prints the models section after the
        // linked section and before the unresolved conflicts.
        let doc = rebuilt_model_pins("ask", CARD_DATASETS_STRING);
        let dir = format!(
            "{}/priora-ask-{}-models",
            std::env::temp_dir().display(),
            std::process::id()
        );
        let _tables = TempDirGuard(dir.clone());
        fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
        write_table(
            &format!("{dir}/nodes.parquet"),
            &nodes_table(&doc).expect("the nodes should tabulate"),
        )
        .expect("the nodes table should write");
        write_table(
            &format!("{dir}/edges.parquet"),
            &edges_table(&doc).expect("the edges should tabulate"),
        )
        .expect("the edges table should write");
        write_table(
            &format!("{dir}/conflicts.parquet"),
            &conflicts_table(&doc).expect("the conflicts should tabulate"),
        )
        .expect("the conflicts table should write");

        let answer = run(&args(&["ask", dir.as_str()]))
            .expect("ask on the inline model pins' Parquet should answer");
        let expected = [
            "Linked to SO-101 (Ontographia intents on Relate):",
            "  uses      d1  youliangtan/so101-table-cleanup dataset (synthetic)",
            &format!("    asserting_source: {MODEL_DATASET_INFO_URL}"),
            "Models derived from datasets linked to SO-101:",
            "  m1  DozenDucc/smolvla3 model (synthetic)",
            "    derived_from: d1",
            &format!("    asserting_source: {MODEL_CARD_URL}"),
            "Unresolved conflicts:",
            "  none",
        ]
        .join("\n")
            + "\n";
        assert_eq!(
            answer, expected,
            "the models section must name the model, the dataset, and the URL that asserts it"
        );
    }
}
