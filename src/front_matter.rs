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
// front-matter block, exactly as written (for example `apache-2.0`). No
// front-matter block, or no license line inside it, states no license.
pub(crate) fn card_license(card: &str) -> Option<&str> {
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

// Small, explicit mapping from upstream licence spellings to SPDX identifiers.
// Unrecognised or ambiguous strings return None so they stay null in the
// normalised column and are never guessed.
pub(crate) const MAX_LICENSE_RAW_LEN: usize = 256;

pub(crate) fn clamp_license_raw(raw: &str) -> String {
    raw.chars().take(MAX_LICENSE_RAW_LEN).collect()
}

pub(crate) fn push_license_fields(
    fields: &mut Vec<(&'static str, crate::json::Json)>,
    raw: Option<&str>,
) {
    let Some(raw) = raw.filter(|s| !s.is_empty()) else {
        return;
    };
    if let Some(normalized) = normalize_license(raw) {
        fields.push(("license", crate::json::string_value(normalized)));
    }
    fields.push((
        "license_raw",
        crate::json::string_value(&clamp_license_raw(raw)),
    ));
}

pub(crate) fn normalize_license(raw: &str) -> Option<&'static str> {
    let key = raw
        .trim()
        .trim_matches(|ch| ch == '"' || ch == '\'')
        .trim()
        .to_ascii_lowercase();
    match key.as_str() {
        "apache-2.0" => Some("Apache-2.0"),
        "mit" => Some("MIT"),
        "bsd-3-clause" => Some("BSD-3-Clause"),
        "bsd-2-clause" => Some("BSD-2-Clause"),
        "isc" => Some("ISC"),
        "mpl-2.0" => Some("MPL-2.0"),
        "cc-by-4.0" => Some("CC-BY-4.0"),
        "cc-by-sa-4.0" => Some("CC-BY-SA-4.0"),
        "cc0-1.0" => Some("CC0-1.0"),
        "unlicense" => Some("Unlicense"),
        "gpl-3.0-only" => Some("GPL-3.0-only"),
        "gpl-3.0-or-later" => Some("GPL-3.0-or-later"),
        "gpl-2.0-only" => Some("GPL-2.0-only"),
        "gpl-2.0-or-later" => Some("GPL-2.0-or-later"),
        "lgpl-3.0-only" => Some("LGPL-3.0-only"),
        "lgpl-3.0-or-later" => Some("LGPL-3.0-or-later"),
        "agpl-3.0-only" => Some("AGPL-3.0-only"),
        "agpl-3.0-or-later" => Some("AGPL-3.0-or-later"),
        _ => None,
    }
}

// The dataset repositories a model card's front-matter `datasets` names: the
// one value on the `datasets:` line when it is a plain string, or every list
// entry directly under it, each read as a bare repository name or an `id:`
// field's value. A card with no front matter, or no `datasets` key, names
// none.
pub(crate) fn card_datasets(card: &str) -> Vec<&str> {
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

pub(crate) fn apache_license(text: &str) -> Option<&'static str> {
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
pub(crate) fn overview_commit<'a>(readme: &'a str, file: &str) -> Option<&'a str> {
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

// The upstream commits a README's MJCF derivation steps name: every 40-hex
// SHA after a literal `commit SHA` marker, in README order. Keeping every
// citation lets the rebuild distinguish one derivation source from two
// disagreeing derivation sources; the Overview link is a separate fact.
pub(crate) fn derivation_commits(readme: &str) -> Vec<&str> {
    let bytes = readme.as_bytes();
    let mut commits = Vec::new();
    let mut from = 0;
    while let Some(found) = readme[from..].find("commit SHA") {
        let mut at = from + found + "commit SHA".len();
        while bytes.get(at) == Some(&b' ') {
            at += 1;
        }
        let sha_end = at + 40;
        if sha_end > bytes.len() {
            break;
        }
        let sha = &bytes[at..sha_end];
        if sha.iter().all(u8::is_ascii_hexdigit) {
            if let Ok(sha) = std::str::from_utf8(sha) {
                commits.push(sha);
            }
            from = sha_end;
        } else {
            from = at;
        }
    }
    commits
}
