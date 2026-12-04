//! Format checks for the opened-page records (issue #24).
//! Network fetches stay out of this test so CI does not depend on live sites.

use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

const RECORDS_REL: &str = "fixtures/evaluation-candidate-records.json";
const SOURCES_REL: &str = "fixtures/evaluation-candidate-sources.json";
const ALLOWED_ROOT_KEYS: &[&str] = &["comment", "records"];
const ALLOWED_RECORD_KEYS: &[&str] = &[
    "id",
    "url",
    "opened",
    "http_status",
    "retrieved_at",
    "effective_url",
    "pinned_revision",
    "contains",
    "license",
    "provenance_fields",
];
const UNOPENED_ONLY_KEYS: &[&str] = &["could_not_open"];
const OPENED_ONLY_KEYS: &[&str] = &[
    "contains",
    "license",
    "provenance_fields",
    "pinned_revision",
];
const FORBIDDEN_RECORD_KEYS: &[&str] = &[
    "linkable",
    "can_be_linked",
    "success_rate",
    "results",
    "content",
];
const ALLOWED_FLAG_KEYS: &[&str] = &["present", "as_on_page"];
const PROVENANCE_FIELD_KEYS: &[&str] = &[
    "model_version",
    "environment_or_asset_version",
    "hardware_version",
    "real_hardware_validation_result",
    "seed",
    "license",
];
const ALLOWED_REVISION_KEYS: &[&str] = &["value", "kind", "source_url", "source_retrieved_at"];
const PINNED_REVISION_KINDS: &[&str] = &["git_commit", "huggingface_sha", "arxiv_version"];

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn load_fixture(rel: &str) -> Value {
    let path = fixture_path(rel);
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} is not valid JSON: {e}", path.display()))
}

fn load_records_list() -> Vec<Value> {
    load_fixture(RECORDS_REL)
        .get("records")
        .and_then(Value::as_array)
        .expect("records must be an array")
        .clone()
}

fn require_one_line_field(value: &str, field: &str, id: &str) {
    assert!(!value.is_empty(), "record {id}: {field} must be non-empty");
    assert!(
        !value.contains('\n') && !value.contains('\r'),
        "record {id}: {field} must be a single line"
    );
    assert_eq!(
        value,
        value.trim(),
        "record {id}: {field} must not have leading or trailing whitespace"
    );
}

fn require_https_url(url: &str, field: &str, id: &str) {
    assert!(
        url.starts_with("https://"),
        "record {id}: {field} must start with https://"
    );
    assert!(
        !url.contains(char::is_whitespace),
        "record {id}: {field} must not contain whitespace"
    );
    let rest = &url["https://".len()..];
    assert!(!rest.is_empty(), "record {id}: {field} has no host");
    assert!(
        !rest.contains("://"),
        "record {id}: {field} must not contain a second scheme"
    );
}

fn is_iso_utc(value: &str) -> bool {
    let b = value.as_bytes();
    if b.len() != 20 {
        return false;
    }
    let digits = |start: usize, end: usize| (start..end).all(|i| b[i].is_ascii_digit());
    let number = |start: usize| (b[start] - b'0') as u32 * 10 + (b[start + 1] - b'0') as u32;
    digits(0, 4)
        && b[4] == b'-'
        && digits(5, 7)
        && b[7] == b'-'
        && digits(8, 10)
        && b[10] == b'T'
        && digits(11, 13)
        && b[13] == b':'
        && digits(14, 16)
        && b[16] == b':'
        && digits(17, 19)
        && b[19] == b'Z'
        && (1..=12).contains(&number(5))
        && (1..=31).contains(&number(8))
        && number(11) <= 23
        && number(14) <= 59
        && number(17) <= 59
}

fn require_iso_utc(value: &str, field: &str, id: &str) {
    assert!(
        is_iso_utc(value),
        "record {id}: {field} must match YYYY-MM-DDTHH:MM:SSZ, got {value:?}"
    );
}

fn require_flag_object(value: &Value, label: &str, id: &str) {
    let obj = value
        .as_object()
        .unwrap_or_else(|| panic!("record {id}: {label} must be an object"));
    for key in obj.keys() {
        assert!(
            ALLOWED_FLAG_KEYS.contains(&key.as_str()),
            "record {id}: {label} has unexpected key {key}"
        );
    }
    let present = obj
        .get("present")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| panic!("record {id}: {label}.present must be a boolean"));
    if present {
        let text = obj
            .get("as_on_page")
            .and_then(Value::as_str)
            .unwrap_or_else(|| {
                panic!("record {id}: {label}.as_on_page must be a string when present is true")
            });
        require_one_line_field(text, &format!("{label}.as_on_page"), id);
    } else {
        assert!(
            obj.get("as_on_page").is_none(),
            "record {id}: {label} must not carry as_on_page when present is false"
        );
    }
}

fn require_pinned_revision(revision: &Value, id: &str) {
    if revision.is_null() {
        return;
    }
    let rev = revision
        .as_object()
        .unwrap_or_else(|| panic!("record {id}: pinned_revision must be null or an object"));
    for key in rev.keys() {
        assert!(
            ALLOWED_REVISION_KEYS.contains(&key.as_str()),
            "record {id}: pinned_revision has unexpected key {key}"
        );
    }
    for key in ALLOWED_REVISION_KEYS {
        let entry = rev
            .get(*key)
            .unwrap_or_else(|| panic!("record {id}: pinned_revision missing {key}"));
        assert!(
            entry.is_string(),
            "record {id}: pinned_revision.{key} must be a string"
        );
    }
    let value = rev.get("value").and_then(Value::as_str).unwrap();
    assert!(
        !value.is_empty() && !value.contains(char::is_whitespace),
        "record {id}: pinned_revision.value must be non-empty and contain no whitespace"
    );
    let kind = rev.get("kind").and_then(Value::as_str).unwrap();
    assert!(
        PINNED_REVISION_KINDS.contains(&kind),
        "record {id}: pinned_revision.kind must be one of {PINNED_REVISION_KINDS:?}, got {kind:?}"
    );
    let source_url = rev.get("source_url").and_then(Value::as_str).unwrap();
    require_https_url(source_url, "pinned_revision.source_url", id);
    let source_retrieved_at = rev
        .get("source_retrieved_at")
        .and_then(Value::as_str)
        .unwrap();
    require_iso_utc(
        source_retrieved_at,
        "pinned_revision.source_retrieved_at",
        id,
    );
}

#[test]
fn evaluation_candidate_records_root_and_comment_are_valid() {
    let root = load_fixture(RECORDS_REL);
    let obj = root.as_object().expect("root must be a JSON object");
    for key in obj.keys() {
        assert!(
            ALLOWED_ROOT_KEYS.contains(&key.as_str()),
            "unexpected root key {key}"
        );
    }
    for key in ALLOWED_ROOT_KEYS {
        assert!(obj.contains_key(*key), "missing root key {key}");
    }

    let comment = obj
        .get("comment")
        .and_then(Value::as_str)
        .expect("comment must be a string");
    assert!(
        comment.contains("does not judge linkability"),
        "comment must state that the records do not judge linkability"
    );
    assert!(
        comment.contains("does not ingest evaluation results"),
        "comment must state that the records do not ingest evaluation results"
    );
    assert!(
        comment.contains(
            "Nothing is recorded as contents or as a field value that was not on the opened page"
        ),
        "comment must state that nothing is recorded that was not on the opened page"
    );

    obj.get("records")
        .and_then(Value::as_array)
        .expect("records must be an array");
}

#[test]
fn evaluation_candidate_records_match_the_candidate_list() {
    let sources = load_fixture(SOURCES_REL);
    let candidates = sources
        .get("candidates")
        .and_then(Value::as_array)
        .expect("candidates must be an array");
    let records = load_records_list();

    assert_eq!(
        records.len(),
        candidates.len(),
        "the number of records must equal the number of candidates"
    );

    let candidate_ids: HashSet<&str> = candidates
        .iter()
        .filter_map(|c| c.get("id").and_then(Value::as_str))
        .collect();
    let candidate_urls: HashSet<&str> = candidates
        .iter()
        .filter_map(|c| c.get("url").and_then(Value::as_str))
        .collect();

    let mut record_ids = HashSet::new();
    let mut record_urls = HashSet::new();
    for (i, record) in records.iter().enumerate() {
        let record = record
            .as_object()
            .unwrap_or_else(|| panic!("records[{i}] must be an object"));
        let id = record
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("records[{i}].id must be a string"));
        let url = record
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("records[{i}].url must be a string"));
        assert!(
            candidate_ids.contains(id),
            "record id {id} is not on the candidate list"
        );
        assert!(
            candidate_urls.contains(url),
            "record url {url} is not on the candidate list"
        );
        assert!(
            record_ids.insert(id.to_string()),
            "duplicate record id {id}"
        );
        assert!(
            record_urls.insert(url.to_string()),
            "duplicate record url {url}"
        );
    }

    for candidate in candidates {
        let candidate = candidate
            .as_object()
            .expect("each candidate must be an object");
        let id = candidate
            .get("id")
            .and_then(Value::as_str)
            .expect("candidate id must be a string");
        let url = candidate
            .get("url")
            .and_then(Value::as_str)
            .expect("candidate url must be a string");
        let matching: Vec<&Value> = records
            .iter()
            .filter(|r| r.get("url").and_then(Value::as_str) == Some(url))
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "candidate {id} ({url}) must have exactly one record with that url"
        );
        let record_id = matching[0]
            .get("id")
            .and_then(Value::as_str)
            .expect("record id must be a string");
        assert_eq!(
            record_id, id,
            "the record for url {url} must carry the candidate id {id}"
        );
    }
}

#[test]
fn evaluation_candidate_records_use_only_allowed_keys() {
    let records = load_records_list();
    assert!(!records.is_empty(), "the records list must not be empty");

    for (i, record) in records.iter().enumerate() {
        let record = record
            .as_object()
            .unwrap_or_else(|| panic!("records[{i}] must be an object"));
        for key in record.keys() {
            assert!(
                !FORBIDDEN_RECORD_KEYS.contains(&key.as_str()),
                "records[{i}] must not claim {key}"
            );
        }

        let opened = record
            .get("opened")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| panic!("records[{i}].opened must be a boolean"));

        if opened {
            for key in record.keys() {
                assert!(
                    ALLOWED_RECORD_KEYS.contains(&key.as_str()),
                    "records[{i}] has unexpected key {key}"
                );
            }
            for key in ALLOWED_RECORD_KEYS {
                assert!(record.contains_key(*key), "records[{i}] missing {key}");
            }
            for key in UNOPENED_ONLY_KEYS {
                assert!(
                    !record.contains_key(*key),
                    "records[{i}] must not claim {key} for an opened page"
                );
            }
        } else {
            for key in record.keys() {
                assert!(
                    ALLOWED_RECORD_KEYS.contains(&key.as_str())
                        || UNOPENED_ONLY_KEYS.contains(&key.as_str()),
                    "records[{i}] has unexpected key {key}"
                );
            }
            for key in ["id", "url", "opened"] {
                assert!(record.contains_key(key), "records[{i}] missing {key}");
            }
            for key in UNOPENED_ONLY_KEYS {
                assert!(
                    record.contains_key(*key),
                    "records[{i}] missing {key} for a page that could not be opened"
                );
            }
            for key in OPENED_ONLY_KEYS {
                assert!(
                    !record.contains_key(*key),
                    "records[{i}] must not claim {key} for a page that could not be opened"
                );
            }
        }
    }
}

#[test]
fn evaluation_candidate_records_field_formats_are_valid() {
    let records = load_records_list();

    for (i, record) in records.iter().enumerate() {
        let record = record
            .as_object()
            .unwrap_or_else(|| panic!("records[{i}] must be an object"));
        let id = record
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("records[{i}].id must be a string"));
        let opened = record
            .get("opened")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| panic!("records[{i}].opened must be a boolean"));

        if !opened {
            let why = record
                .get("could_not_open")
                .and_then(Value::as_str)
                .unwrap_or_else(|| {
                    panic!("record {id}: could_not_open must be a string stating why the page could not be opened")
                });
            require_one_line_field(why, "could_not_open", id);
            if let Some(status) = record.get("http_status") {
                assert!(
                    status.is_u64() || status.is_i64(),
                    "record {id}: http_status must be an integer, the failed status only"
                );
            }
            continue;
        }

        let status = record
            .get("http_status")
            .unwrap_or_else(|| panic!("record {id}: http_status is required for an opened page"));
        assert!(
            status.is_u64() || status.is_i64(),
            "record {id}: http_status must be an integer"
        );

        let retrieved_at = record
            .get("retrieved_at")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("record {id}: retrieved_at must be a string"));
        require_iso_utc(retrieved_at, "retrieved_at", id);

        let effective_url = record
            .get("effective_url")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("record {id}: effective_url must be a string"));
        require_https_url(effective_url, "effective_url", id);

        let contains = record
            .get("contains")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("record {id}: contains must be a string"));
        require_one_line_field(contains, "contains", id);

        let license = record
            .get("license")
            .unwrap_or_else(|| panic!("record {id}: license is required for an opened page"));
        require_flag_object(license, "license", id);

        let provenance = record
            .get("provenance_fields")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("record {id}: provenance_fields must be an object"));
        for key in provenance.keys() {
            assert!(
                PROVENANCE_FIELD_KEYS.contains(&key.as_str()),
                "record {id}: provenance_fields has unexpected key {key}"
            );
        }
        for key in PROVENANCE_FIELD_KEYS {
            assert!(
                provenance.contains_key(*key),
                "record {id}: provenance_fields missing {key}"
            );
        }
        for (name, field) in provenance.iter() {
            require_flag_object(field, &format!("provenance_fields.{name}"), id);
        }

        let revision = record.get("pinned_revision").unwrap_or_else(|| {
            panic!("record {id}: pinned_revision is required for an opened page (null or object)")
        });
        require_pinned_revision(revision, id);
    }
}

#[test]
fn evaluation_candidate_records_committed_run_is_fully_opened() {
    let records = load_records_list();
    assert!(!records.is_empty(), "the records list must not be empty");

    for (i, record) in records.iter().enumerate() {
        let record = record
            .as_object()
            .unwrap_or_else(|| panic!("records[{i}] must be an object"));
        let id = record
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("records[{i}].id must be a string"));
        let opened = record
            .get("opened")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| panic!("records[{i}].opened must be a boolean"));
        assert!(
            opened,
            "record {id}: every URL on the committed candidate list was opened in this run"
        );
        let status = record
            .get("http_status")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| panic!("record {id}: http_status must be an integer"));
        assert_eq!(
            status, 200,
            "record {id}: every URL on the committed candidate list answered HTTP 200"
        );
    }
}
