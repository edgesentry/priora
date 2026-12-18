// A tiny JSON reader keeps the CLI dependency-free: no crates to fetch and no network use.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(value) => Some(value),
            _ => None,
        }
    }

    pub(crate) fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(values) => Some(values),
            _ => None,
        }
    }

    pub(crate) fn as_obj(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(entries) => Some(entries),
            _ => None,
        }
    }
}

pub(crate) fn utf8_width(byte: u8) -> Option<usize> {
    match byte {
        0x00..=0x7f => Some(1),
        0xc0..=0xdf => Some(2),
        0xe0..=0xef => Some(3),
        0xf0..=0xf7 => Some(4),
        _ => None,
    }
}

// Maximum nesting of arrays and objects the reader accepts. The recursive reader,
// the writer, and the drop of a parsed value all use one stack frame per level.
// The deepest committed fixture nests 6 levels, while an unoptimized build on a
// 2 MiB thread stack overflows at about 1,300 nested objects, so 128 leaves a
// wide margin on both sides and matches the common default of serde_json.
pub(crate) const MAX_NESTING_DEPTH: usize = 128;

pub(crate) struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    pub(crate) fn parse(mut self) -> Result<Json, String> {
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

    // Enter one array or object level, refusing input nested deeper than the limit
    // before recursing, so deep input returns an error instead of overflowing the stack.
    fn enter_container(&mut self) -> Result<(), String> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(format!(
                "JSON nesting exceeds the maximum depth of {MAX_NESTING_DEPTH} at byte {}",
                self.pos
            ));
        }
        self.depth += 1;
        Ok(())
    }

    fn array(&mut self) -> Result<Json, String> {
        self.enter_container()?;
        let result = self.array_items();
        self.depth -= 1;
        result
    }

    fn array_items(&mut self) -> Result<Json, String> {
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
        self.enter_container()?;
        let result = self.object_entries();
        self.depth -= 1;
        result
    }

    fn object_entries(&mut self) -> Result<Json, String> {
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

pub(crate) fn text<'a>(value: &'a Json, key: &str, place: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| format!("missing '{key}' in {place}"))
}

// Deterministic JSON writer: the mirror of the parser above. Objects keep their
// input key order and arrays their input order (the parser stores both in Vecs,
// never in a HashMap), numbers keep their source text, and the shape is fixed:
// two-space indent, ": " after each key, empty arrays and objects inline, and a
// single newline at EOF. No timestamp, hostname, or random id is added, so the
// same parse always yields the same bytes.
pub(crate) fn json_string(text: &str) -> String {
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

pub(crate) fn write_json(value: &Json, indent: usize, out: &mut String) {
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

pub(crate) fn serialize_snapshot(doc: &Json) -> String {
    let mut out = String::new();
    write_json(doc, 0, &mut out);
    out.push('\n');
    out
}

// Object and string builders so the reconstructed nodes, edges, and
// conflicts read in snapshot key order.
pub(crate) fn obj(entries: Vec<(&str, Json)>) -> Json {
    Json::Obj(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

pub(crate) fn string_value(value: &str) -> Json {
    Json::Str(value.to_owned())
}
