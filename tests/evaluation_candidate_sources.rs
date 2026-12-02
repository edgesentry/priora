//! Format checks for the short candidate-source list (issue #23).
//! Network fetches stay out of this test so CI does not depend on live sites.

use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

const LIST_REL: &str = "fixtures/evaluation-candidate-sources.json";
const MAX_CANDIDATES: usize = 20;
const ALLOWED_ROOT_KEYS: &[&str] = &["comment", "candidates"];
const ALLOWED_ENTRY_KEYS: &[&str] = &["id", "name", "url", "why"];
const FORBIDDEN_ENTRY_KEYS: &[&str] = &[
    "license",
    "contents",
    "content",
    "linkable",
    "can_be_linked",
    "provenance",
    "success_rate",
    "results",
];

fn list_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(LIST_REL)
}

fn load() -> Value {
    let text = fs::read_to_string(list_path())
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", list_path().display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} is not valid JSON: {e}", list_path().display()))
}

fn require_https_url(url: &str, id: &str) {
    assert!(
        url.starts_with("https://"),
        "candidate {id}: url must start with https://"
    );
    assert!(
        !url.contains(char::is_whitespace),
        "candidate {id}: url must not contain whitespace"
    );
    let rest = &url["https://".len()..];
    assert!(!rest.is_empty(), "candidate {id}: url has no host");
    assert!(
        !rest.contains("://"),
        "candidate {id}: url must not contain a second scheme"
    );
}

fn require_one_line_field(value: &str, field: &str, id: &str) {
    assert!(
        !value.is_empty(),
        "candidate {id}: {field} must be non-empty"
    );
    assert!(
        !value.contains('\n') && !value.contains('\r'),
        "candidate {id}: {field} must be a single line"
    );
    assert_eq!(
        value,
        value.trim(),
        "candidate {id}: {field} must not have leading or trailing whitespace"
    );
}

fn require_slug(id: &str) {
    assert!(
        id.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
        "candidate id {id:?} must be a lowercase slug"
    );
    assert!(!id.is_empty() && !id.starts_with('-') && !id.ends_with('-'));
}

#[test]
fn evaluation_candidate_sources_list_is_short_named_and_valid() {
    let root = load();
    let obj = root.as_object().expect("root must be a JSON object");
    for key in obj.keys() {
        assert!(
            ALLOWED_ROOT_KEYS.contains(&key.as_str()),
            "unexpected root key {key}"
        );
    }

    let comment = obj
        .get("comment")
        .and_then(Value::as_str)
        .expect("comment must be a string");
    assert!(
        comment.contains("does not claim what any page contains"),
        "comment must state that the list does not claim page contents"
    );

    let candidates = obj
        .get("candidates")
        .and_then(Value::as_array)
        .expect("candidates must be an array");
    assert!(
        !candidates.is_empty(),
        "the candidate list must not be empty"
    );
    assert!(
        candidates.len() <= MAX_CANDIDATES,
        "the candidate list must stay short (at most {MAX_CANDIDATES} entries), found {}",
        candidates.len()
    );

    let mut ids = HashSet::new();
    let mut urls = HashSet::new();
    for (i, entry) in candidates.iter().enumerate() {
        let entry = entry
            .as_object()
            .unwrap_or_else(|| panic!("candidates[{i}] must be an object"));
        for key in entry.keys() {
            assert!(
                ALLOWED_ENTRY_KEYS.contains(&key.as_str()),
                "candidates[{i}] has unexpected key {key}"
            );
            assert!(
                !FORBIDDEN_ENTRY_KEYS.contains(&key.as_str()),
                "candidates[{i}] must not claim {key}"
            );
        }
        for key in ALLOWED_ENTRY_KEYS {
            assert!(entry.contains_key(*key), "candidates[{i}] missing {key}");
            assert!(
                entry[*key].is_string(),
                "candidates[{i}].{key} must be a string"
            );
        }

        let id = entry["id"].as_str().unwrap();
        let name = entry["name"].as_str().unwrap();
        let url = entry["url"].as_str().unwrap();
        let why = entry["why"].as_str().unwrap();

        require_slug(id);
        require_one_line_field(name, "name", id);
        require_one_line_field(why, "why", id);
        require_https_url(url, id);

        assert!(ids.insert(id.to_string()), "duplicate candidate id {id}");
        assert!(
            urls.insert(url.to_string()),
            "duplicate candidate url {url}"
        );
    }
}
