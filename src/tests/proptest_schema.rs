// Property tests for schema validation (issue #178): it must never panic and stays deterministic.

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;

use super::proptest_support::{arb_json, arb_text, config};
use crate::json::{serialize_snapshot, Json, Parser};
use crate::schema::{check_texts, datatype_violation, looks_like_datetime, COMMITTED_SCHEMA_JSON};

const DATATYPES: [&str; 9] = [
    "string",
    "iri",
    "datetime",
    "date",
    "integer",
    "float",
    "boolean",
    "unmodelled",
    "",
];

fn committed_labels() -> Vec<String> {
    let schema = Parser::new(COMMITTED_SCHEMA_JSON)
        .parse()
        .expect("committed schema");
    schema
        .get("labels")
        .and_then(Json::as_obj)
        .expect("labels object")
        .iter()
        .map(|(name, _)| name.clone())
        .collect()
}

// Snapshot-shaped documents: real top-level keys, node kinds from the committed
// schema, and arbitrary (often wrongly typed) values inside.
fn arb_snapshot() -> impl Strategy<Value = Json> {
    let node =
        (arb_json(), select(committed_labels()), arb_text()).prop_map(|(extra, kind, id)| {
            let mut entries = vec![
                ("id".to_owned(), Json::Str(id)),
                ("kind".to_owned(), Json::Str(kind)),
            ];
            if let Json::Obj(more) = extra {
                entries.extend(more);
            }
            Json::Obj(entries)
        });
    let item = prop_oneof![node, arb_json()];
    let section = (
        select(vec!["nodes", "edges", "conflicts", "unexpected"]),
        prop_oneof![vec(item, 0..5).prop_map(Json::Arr), arb_json()],
    );
    vec(section, 0..4).prop_map(|sections| {
        Json::Obj(
            sections
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )
    })
}

const DATETIME: &str = "[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(Z|[+-][0-9]{2}|[+-][0-9]{4}|[+-][0-9]{2}:[0-9]{2})";

proptest! {
    #![proptest_config(config())]

    #[test]
    fn check_never_panics_on_arbitrary_snapshot_text(chars in vec(any::<char>(), 0..200)) {
        let text: String = chars.into_iter().collect();
        if let Err(message) = check_texts(&text, COMMITTED_SCHEMA_JSON) {
            prop_assert!(message.starts_with("error:"), "{message}");
        }
    }

    #[test]
    fn check_never_panics_on_arbitrary_json_documents(doc in arb_json()) {
        let verdict = check_texts(&serialize_snapshot(&doc), COMMITTED_SCHEMA_JSON);
        if let Err(message) = &verdict {
            prop_assert!(message.starts_with("error:"), "{message}");
        }
    }

    #[test]
    fn check_never_panics_on_snapshot_shaped_documents_and_is_deterministic(doc in arb_snapshot()) {
        let text = serialize_snapshot(&doc);
        let first = check_texts(&text, COMMITTED_SCHEMA_JSON);
        match &first {
            Ok(message) => prop_assert!(message.starts_with("OK:"), "{message}"),
            Err(message) => prop_assert!(message.starts_with("error:"), "{message}"),
        }
        prop_assert_eq!(check_texts(&text, COMMITTED_SCHEMA_JSON), first);
    }

    #[test]
    fn check_never_panics_on_arbitrary_schema_documents(schema in arb_json()) {
        let snapshot = "{\"nodes\": [], \"edges\": [], \"conflicts\": []}";
        let _ = check_texts(snapshot, &serialize_snapshot(&schema));
    }

    #[test]
    fn datatype_rules_never_panic_on_any_value(
        value in arb_json(),
        datatype in select(DATATYPES.to_vec()),
    ) {
        let first = datatype_violation(&value, datatype);
        prop_assert_eq!(datatype_violation(&value, datatype), first);
    }

    #[test]
    fn datetime_check_never_panics_on_arbitrary_text(text in arb_text(), long in "\\PC{0,40}") {
        let _ = looks_like_datetime(&text);
        let _ = looks_like_datetime(&long);
    }

    #[test]
    fn well_formed_datetimes_are_accepted_and_trailing_junk_rejected(text in DATETIME) {
        prop_assert!(looks_like_datetime(&text));
        let extended = format!("{}x", text);
        prop_assert!(!looks_like_datetime(&extended));
        prop_assert!(!looks_like_datetime(&text[..text.len() - 1]));
    }
}
