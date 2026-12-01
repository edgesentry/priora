//! Minimal local entry point for future commands.
//! The binary name is a deliberate placeholder: the product and CLI name are undecided.

use std::fs;

const USAGE: &str = "\
placeholder-cli (placeholder name; product and CLI name undecided)

Usage: placeholder-cli [OPTIONS]
       placeholder-cli list <SNAPSHOT.json>

Commands:
  list <SNAPSHOT.json>  List nodes, edges, and conflicts from a local fixture snapshot

Options:
  -h, --help     Print usage and exit
  -V, --version  Print version and exit
";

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
        Self { bytes: text.as_bytes(), pos: 0 }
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
        Ok(Json::Num(String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned()))
    }

    fn string(&mut self) -> Result<String, String> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        loop {
            let byte = *self.bytes.get(self.pos).ok_or_else(|| "unterminated JSON string".to_owned())?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escaped = *self.bytes.get(self.pos).ok_or_else(|| "unterminated JSON escape".to_owned())?;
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
                            let digits = std::str::from_utf8(&self.bytes[self.pos..end]).map_err(|_| "bad unicode escape".to_owned())?;
                            let code = u32::from_str_radix(digits, 16).map_err(|_| "bad unicode escape".to_owned())?;
                            let ch = char::from_u32(code).ok_or_else(|| "bad unicode escape".to_owned())?;
                            out.push(ch);
                            self.pos = end;
                        }
                        _ => return Err(format!("unknown JSON escape at byte {}", self.pos - 1)),
                    }
                }
                b if b < 0x80 => out.push(b as char),
                byte => {
                    let width = utf8_width(byte).ok_or_else(|| "invalid UTF-8 in JSON string".to_owned())?;
                    let start = self.pos - 1;
                    let end = start + width;
                    if end > self.bytes.len() {
                        return Err("invalid UTF-8 in JSON string".to_owned());
                    }
                    let piece = std::str::from_utf8(&self.bytes[start..end]).map_err(|_| "invalid UTF-8 in JSON string".to_owned())?;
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
    value.get(key).and_then(Json::as_str).ok_or_else(|| format!("missing '{key}' in {place}"))
}

fn render(doc: &Json) -> Result<String, String> {
    let mut out = String::new();

    let nodes = doc.get("nodes").and_then(Json::as_arr).ok_or("fixture is missing a 'nodes' array")?;
    out.push_str("Nodes:\n");
    for node in nodes {
        let id = text(node, "id", "node")?;
        let label = text(node, "label", "node")?;
        let source = text(node, "source_url", "node")?;
        let retrieved = text(node, "retrieved_at", "node")?;
        out.push_str(&format!("  [{id}] {label}\n"));
        out.push_str(&format!("    source_url: {source}\n"));
        out.push_str(&format!("    retrieved_at: {retrieved}\n"));
        if let Some(license) = node.get("license").and_then(Json::as_str) {
            out.push_str(&format!("    license: {license}\n"));
        }
    }

    let edges = doc.get("edges").and_then(Json::as_arr).ok_or("fixture is missing an 'edges' array")?;
    out.push_str("Edges:\n");
    for edge in edges {
        let from = text(edge, "from", "edge")?;
        let to = text(edge, "to", "edge")?;
        let relation = text(edge, "relation", "edge")?;
        let asserting = text(edge, "asserting_source", "edge")?;
        out.push_str(&format!("  [{from}] --{relation}--> [{to}]\n"));
        out.push_str(&format!("    asserting_source: {asserting}\n"));
    }

    let conflicts = doc.get("conflicts").and_then(Json::as_arr).ok_or("fixture is missing a 'conflicts' array")?;
    out.push_str("Conflicts:\n");
    for conflict in conflicts {
        let id = text(conflict, "id", "conflict")?;
        let subject = text(conflict, "subject", "conflict")?;
        let status = text(conflict, "status", "conflict")?;
        out.push_str(&format!("  [{id}] {subject}\n"));
        out.push_str(&format!("    status: {status}\n"));
        let claims = conflict.get("claims").and_then(Json::as_arr).ok_or("conflict is missing a 'claims' array")?;
        for claim in claims {
            let value = text(claim, "value", "claim")?;
            let source = text(claim, "source_url", "claim")?;
            out.push_str(&format!("    claim: {value}\n"));
            out.push_str(&format!("      source_url: {source}\n"));
        }
    }
    Ok(out)
}

fn list_snapshot(path: &str) -> Result<String, String> {
    let raw = fs::read_to_string(path).map_err(|error| format!("error: cannot read fixture '{path}': {error}"))?;
    let doc = Parser::new(&raw).parse().map_err(|error| format!("error: invalid fixture '{path}': {error}"))?;
    render(&doc)
}

fn run(args: &[String]) -> Result<String, String> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        return Ok(USAGE.to_owned());
    }
    if args.iter().any(|arg| arg == "-V" || arg == "--version") {
        return Ok(format!("placeholder-cli {}\n", env!("CARGO_PKG_VERSION")));
    }
    match args.first().map(String::as_str) {
        None => Ok(USAGE.to_owned()),
        Some("list") => {
            if args.len() != 2 {
                return Err(format!("error: 'list' needs exactly one local fixture path\n\n{USAGE}"));
            }
            list_snapshot(&args[1])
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
mod tests {
    use super::*;

    const REPO_URL: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace";
    const INFO_URL: &str = "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json";
    const RETRIEVED: &str = "2026-12-01T10:38:30Z";

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn fixture_path() -> String {
        format!("{}/fixtures/snapshot.json", env!("CARGO_MANIFEST_DIR"))
    }

    fn listing() -> String {
        let path = fixture_path();
        run(&args(&["list", path.as_str()])).expect("committed fixture should list")
    }

    #[test]
    fn help_prints_usage() {
        let output = run(&args(&["--help"])).expect("--help should succeed");
        assert!(output.contains("Usage: placeholder-cli"));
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
    fn listing_shows_conflict_and_both_source_urls() {
        let output = listing();
        assert!(output.contains("Conflicts:"), "{output}");
        assert!(output.contains("robot type of lerobot/svla_so101_pickplace"), "{output}");
        assert!(output.contains("SO-101 (repository name implies SO-101)"), "{output}");
        assert!(output.contains("so100_follower (meta/info.json declares robot_type so100_follower)"), "{output}");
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
    fn listing_shows_node_source_url_and_retrieval_time() {
        let output = listing();
        assert!(output.contains("Nodes:"), "{output}");
        assert!(output.contains(&format!("source_url: {REPO_URL}")), "{output}");
        assert!(output.contains(&format!("source_url: {INFO_URL}")), "{output}");
        let stamp = format!("retrieved_at: {RETRIEVED}");
        assert_eq!(output.matches(&stamp).count(), 2, "{output}");
    }

    #[test]
    fn listing_shows_edge_asserting_source() {
        let output = listing();
        assert!(output.contains("Edges:"), "{output}");
        assert!(output.contains("contains"), "{output}");
        assert!(output.contains(&format!("asserting_source: {INFO_URL}")), "{output}");
    }

    #[test]
    fn license_is_listed_only_when_the_source_states_one() {
        let output = listing();
        assert!(output.contains("license: apache-2.0"), "{output}");
        assert_eq!(output.matches("license:").count(), 1, "{output}");
        assert!(!output.to_ascii_lowercase().contains("unspecified"), "{output}");
    }

    #[test]
    fn committed_fixture_has_no_winner_and_no_extra_claims() {
        let raw = fs::read_to_string(fixture_path()).expect("fixture should be readable");
        let doc = Parser::new(&raw).parse().expect("fixture should be valid JSON");
        assert_eq!(doc.get("nodes").and_then(Json::as_arr).map(|nodes| nodes.len()), Some(2));
        assert_eq!(doc.get("edges").and_then(Json::as_arr).map(|edges| edges.len()), Some(1));
        let conflicts = doc.get("conflicts").and_then(Json::as_arr).expect("conflicts array");
        assert_eq!(conflicts.len(), 1);
        let conflict = &conflicts[0];
        assert_eq!(text(conflict, "status", "conflict").expect("status"), "unresolved");
        assert!(conflict.get("winner").is_none());
        let claims = conflict.get("claims").and_then(Json::as_arr).expect("claims array");
        assert_eq!(claims.len(), 2);
        for claim in claims {
            assert!(claim.get("winner").is_none(), "no claim may be marked as the winner");
            assert!(text(claim, "source_url", "claim").is_ok());
        }
        for node in doc.get("nodes").and_then(Json::as_arr).expect("nodes array") {
            assert!(text(node, "source_url", "node").is_ok());
            assert!(text(node, "retrieved_at", "node").is_ok());
        }
    }

    #[test]
    fn missing_fixture_is_an_error() {
        let error = run(&args(&["list", "fixtures/does-not-exist.json"])).expect_err("missing fixture should fail");
        assert!(error.contains("cannot read fixture"), "{error}");
    }
}
