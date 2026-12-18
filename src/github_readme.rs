use crate::json::{Json, Parser};

pub(crate) struct GithubReadme {
    pub(crate) path: String,
    pub(crate) text: String,
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

// Strict base64 with ASCII whitespace ignored, as GitHub wraps README content
// into lines inside one JSON string. Padding is valid only at the end, and the
// stripped input must consist of complete four-character groups.
pub(crate) fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let stripped: Vec<u8> = input
        .bytes()
        .filter(|byte| !matches!(byte, b'\n' | b'\r' | b' ' | b'\t'))
        .collect();
    if !stripped.len().is_multiple_of(4) {
        return Err("truncated base64 input".to_owned());
    }
    let padding = stripped
        .iter()
        .rev()
        .take_while(|byte| **byte == b'=')
        .count();
    if padding > 2
        || stripped[..stripped.len().saturating_sub(padding)].contains(&b'=')
        || (padding > 0 && stripped.len() < 4)
    {
        return Err("bad base64 padding".to_owned());
    }
    let mut out = Vec::with_capacity(stripped.len() / 4 * 3);
    for chunk in stripped.chunks(4) {
        let mut bits = 0u32;
        for byte in chunk {
            let value = if *byte == b'=' {
                0
            } else {
                base64_value(*byte)
                    .ok_or_else(|| format!("invalid base64 character '{}'", char::from(*byte)))?
            };
            bits = (bits << 6) | u32::from(value);
        }
        let chunk_padding = chunk.iter().filter(|byte| **byte == b'=').count();
        out.push((bits >> 16) as u8);
        if chunk_padding < 2 {
            out.push((bits >> 8) as u8);
        }
        if chunk_padding < 1 {
            out.push(bits as u8);
        }
    }
    Ok(out)
}

fn required_string<'a>(doc: &'a Json, key: &str, url: &str) -> Result<&'a str, String> {
    doc.get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: '{url}' returned no '{key}' string"))
}

// GitHub's README endpoint states the actual path and base64-wrapped bytes.
// The endpoint body itself is UTF-8 JSON; the decoded README bytes must be
// UTF-8 too, in the same error shape other remote text files use.
pub(crate) fn parse_github_readme(body: &str, url: &str) -> Result<GithubReadme, String> {
    let doc = Parser::new(body)
        .parse()
        .map_err(|error| format!("error: invalid JSON from '{url}': {error}"))?;
    let encoding = required_string(&doc, "encoding", url)?;
    if encoding != "base64" {
        return Err(format!(
            "error: '{url}' returned README encoding '{encoding}', not base64"
        ));
    }
    let path = required_string(&doc, "path", url)?;
    if path.is_empty() {
        return Err(format!("error: '{url}' returned an empty README path"));
    }
    let content = required_string(&doc, "content", url)?;
    let bytes = decode_base64(content).map_err(|error| {
        format!("error: '{url}' returned invalid base64 README content: {error}")
    })?;
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("error: '{url}' returned bytes that are not UTF-8"))?;
    Ok(GithubReadme {
        path: path.to_owned(),
        text,
    })
}
