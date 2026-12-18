use std::fs;

use crate::bundle::validate_bundle_rows;
use crate::bundle_schema_rows::node_row_json;
use crate::conditions::{read_conditions, render_section};
use crate::json::{serialize_snapshot, Json};
use crate::live::TempDirGuard;
use crate::parquet::{
    conflicts_table, edges_table, nodes_table, read_table, write_table, TableRow,
};
use crate::publish_check::publish_violations;
use crate::rebuild::{rebuild_document, rebuild_scheduled_document};

use super::support::check_snapshot_texts;

fn serialized_names(names: &[String]) -> String {
    let rendered = names
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!("[{rendered}]")
}

fn boundary_names(bytes: usize) -> Vec<String> {
    let mut names: Vec<String> = (0..100).map(|index| format!("n{index:016}")).collect();
    if bytes == 2000 {
        names[99] = "x".repeat(16);
    }
    assert_eq!(serialized_names(&names).len(), bytes);
    names
}

fn write_name_pins(
    tag: &str,
    action_names: Option<Vec<String>>,
    state_names: Option<Vec<String>>,
) -> (TempDirGuard, String, String) {
    let root = format!(
        "{}/priora-oversized-names-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&root);
    let guard = TempDirGuard(root.clone());
    let pins = format!("{root}/pins");
    fs::create_dir_all(format!("{pins}/robot")).expect("create robot pins");
    fs::create_dir_all(format!("{pins}/dataset")).expect("create dataset pins");
    fs::write(
        format!("{pins}/robot/LICENSE"),
        "Apache License\nVersion 2.0, January 2004\n",
    )
    .expect("write license");

    let mut features = serde_json::Map::new();
    if let Some(names) = action_names {
        features.insert(
            "action".to_owned(),
            serde_json::json!({"dtype": "float32", "shape": [1], "names": names}),
        );
    }
    if let Some(names) = state_names {
        features.insert(
            "observation.state".to_owned(),
            serde_json::json!({"dtype": "float32", "shape": [1], "names": names}),
        );
    }
    let info = serde_json::json!({"features": serde_json::Value::Object(features)});
    fs::write(format!("{pins}/dataset/info.json"), info.to_string()).expect("write info.json");

    let source_url = "https://huggingface.co/datasets/recorded/oversized";
    let manifest = serde_json::json!({
        "nodes": [
            {
                "id": "SO-101",
                "kind": "Robot",
                "label": "SO-101 test robot",
                "source_url": "https://github.com/TheRobotStudio/SO-ARM100",
                "retrieved_at": "2026-12-05T00:00:00Z",
                "license_file": "robot/LICENSE"
            },
            {
                "id": "recorded/oversized",
                "kind": "Dataset",
                "label": "oversized names dataset",
                "source_url": source_url,
                "retrieved_at": "2026-12-05T00:00:01Z",
                "info_json_url": format!("{source_url}/blob/6666666666666666666666666666666666666666/meta/info.json"),
                "info_json": "dataset/info.json"
            }
        ]
    });
    fs::write(
        format!("{pins}/manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");
    (guard, root, pins)
}

fn dataset_node(doc: &Json) -> &Json {
    doc.get("nodes")
        .and_then(Json::as_arr)
        .expect("nodes")
        .iter()
        .find(|node| node.get("id").and_then(Json::as_str) == Some("recorded/oversized"))
        .expect("dataset node")
}

fn assert_number(node: &Json, key: &str, expected: usize) {
    assert!(
        matches!(node.get(key), Some(Json::Num(value)) if value == &expected.to_string()),
        "{key} must be {expected}: {node:?}"
    );
}

fn assert_rebuilt_name_metadata(doc: &Json, property: &str, serialized: &str, bytes: usize) {
    let node = dataset_node(doc);
    let omitted = format!("{property}_omitted");
    let count = format!("{property}_count");
    let byte_count = format!("{property}_bytes");
    if bytes == 2000 {
        assert_eq!(
            node.get(property).and_then(Json::as_str),
            Some(serialized),
            "a 2,000-byte serialized list must be preserved"
        );
        for key in [&omitted, &count, &byte_count] {
            assert!(node.get(key).is_none(), "{key} must be absent");
        }
    } else {
        assert!(node.get(property).is_none(), "{property} must be omitted");
        assert!(
            matches!(node.get(&omitted), Some(Json::Bool(true))),
            "{omitted} must be true: {node:?}"
        );
        assert_number(node, &count, 100);
        assert_number(node, &byte_count, bytes);
    }
    assert_eq!(
        node.get("info_json_url").and_then(Json::as_str),
        Some("https://huggingface.co/datasets/recorded/oversized/blob/6666666666666666666666666666666666666666/meta/info.json"),
        "info_json_url remains the provenance link"
    );
}

#[test]
fn exactly_2000_bytes_is_kept_and_2001_bytes_is_omitted_for_action_and_state() {
    for (property, action_first) in [("action_names", true), ("state_names", false)] {
        for bytes in [2000, 2001] {
            let names = boundary_names(bytes);
            let serialized = serialized_names(&names);
            let (action, state) = if action_first {
                (Some(names), None)
            } else {
                (None, Some(names))
            };
            let tag = format!("{property}-{bytes}");
            let (_guard, _root, pins) = write_name_pins(&tag, action, state);

            let plain = rebuild_document(&pins).expect("plain rebuild");
            assert_rebuilt_name_metadata(&plain, property, &serialized, bytes);
            let mut notes = Vec::new();
            let scheduled =
                rebuild_scheduled_document(&pins, &mut notes).expect("scheduled rebuild");
            assert!(notes.is_empty(), "unexpected skip notes: {notes:?}");
            assert_rebuilt_name_metadata(&scheduled, property, &serialized, bytes);

            if bytes == 2001 {
                check_snapshot_texts(&serialize_snapshot(&scheduled)).expect("schema check");
            }
        }
    }
}

fn cell<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(name, _)| name == column)
        .and_then(|(_, value)| value.as_deref())
}

#[test]
fn parquet_round_trip_preserves_omission_boolean_and_integer_types() {
    let names = boundary_names(2001);
    let serialized = serialized_names(&names);
    assert_eq!(serialized.len(), 2001);
    let (_guard, root, pins) = write_name_pins("parquet", Some(names.clone()), Some(names));
    let mut notes = Vec::new();
    let doc = rebuild_scheduled_document(&pins, &mut notes).expect("scheduled rebuild");
    let table = nodes_table(&doc).expect("nodes table");
    let path = format!("{root}/nodes.parquet");
    write_table(&path, &table).expect("write nodes");
    let rows = read_table(&path).expect("read nodes");
    let row = rows
        .iter()
        .find(|row| cell(row, "id") == Some("recorded/oversized"))
        .expect("dataset row");
    assert_eq!(cell(row, "action_names_omitted"), Some("true"));
    assert_eq!(cell(row, "action_names_count"), Some("100"));
    assert_eq!(cell(row, "action_names_bytes"), Some("2001"));
    assert_eq!(cell(row, "state_names_omitted"), Some("true"));
    assert_eq!(cell(row, "state_names_count"), Some("100"));
    assert_eq!(cell(row, "state_names_bytes"), Some("2001"));

    let edges_path = format!("{root}/edges.parquet");
    write_table(&edges_path, &edges_table(&doc).expect("edges table")).expect("write edges");
    let conflicts_path = format!("{root}/conflicts.parquet");
    write_table(
        &conflicts_path,
        &conflicts_table(&doc).expect("conflicts table"),
    )
    .expect("write conflicts");
    let edges = read_table(&edges_path).expect("read edges");
    let conflicts = read_table(&conflicts_path).expect("read conflicts");
    assert_eq!(
        validate_bundle_rows(&rows, &edges, &conflicts),
        Vec::<String>::new()
    );
    assert_eq!(
        publish_violations(&rows, &edges, &conflicts, &[]),
        Vec::<String>::new()
    );

    let json = node_row_json(row);
    for key in ["action_names_omitted", "state_names_omitted"] {
        assert!(
            matches!(json.get(key), Some(Json::Bool(true))),
            "{key} must round trip as a boolean"
        );
    }
    for key in [
        "action_names_count",
        "action_names_bytes",
        "state_names_count",
        "state_names_bytes",
    ] {
        assert!(
            matches!(json.get(key), Some(Json::Num(_))),
            "{key} must round trip as an integer"
        );
    }
}

#[test]
fn conditions_report_explains_an_omitted_recorded_list() {
    let overlay = crate::json::Parser::new(
        r#"{"conditions": {"state_names": ["joint_0"]}, "format": "priora-local-overlay"}"#,
    )
    .parse()
    .expect("overlay JSON");
    let conditions = read_conditions(&overlay, "overlay.json")
        .expect("valid conditions")
        .expect("conditions present");
    let row: TableRow = vec![
        ("id".to_owned(), Some("recorded/oversized".to_owned())),
        ("kind".to_owned(), Some("Dataset".to_owned())),
        (
            "info_json_url".to_owned(),
            Some("https://example.com/meta/info.json".to_owned()),
        ),
        ("state_names_omitted".to_owned(), Some("true".to_owned())),
        ("state_names_count".to_owned(), Some("100".to_owned())),
    ];
    let out = render_section(&[row], &conditions, "oversized-test", None);
    assert!(out.contains("    state_names: unconfirmed\n"), "{out}");
    assert!(
        out.contains(
            "reason: the recorded list was omitted because it exceeded the 2,000-byte limit; recorded count: 100"
        ),
        "{out}"
    );
    assert!(
        !out.contains("no recorded info.json asserts state_names"),
        "{out}"
    );
}
