use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::time::{Duration, Instant};

use crate::demo_check::{
    compile_demo_intent, demo_check, detect_row_mismatch, evaluate_intent_direct, CheckValue,
};
use crate::embedded::DEMO_INTENTS;
use crate::snapshot_stats::LARGE_MIN_NODES;

use super::large_support::{synthetic_large_bundle, synthetic_large_rows};

fn demo_dir() -> String {
    format!("{}/intents/demo", env!("CARGO_MANIFEST_DIR"))
}

fn demo_question(name: &str) -> &'static str {
    DEMO_INTENTS
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, raw)| *raw)
        .unwrap_or_else(|| panic!("embedded demo question {name}"))
}

fn embedded_questions() -> Vec<(String, String)> {
    DEMO_INTENTS
        .iter()
        .map(|(name, raw)| ((*name).to_owned(), (*raw).to_owned()))
        .collect()
}

fn json_array<'a>(document: &'a serde_json::Value, key: &str) -> Vec<&'a serde_json::Value> {
    document
        .get(key)
        .and_then(serde_json::Value::as_array)
        .map(|items| items.iter().collect())
        .unwrap_or_default()
}

fn class_text(value: &serde_json::Value) -> Option<&str> {
    value.get("class").and_then(serde_json::Value::as_str)
}

fn robot_aliases(document: &serde_json::Value) -> BTreeSet<String> {
    let mut aliases = BTreeSet::new();
    if let Some(start) = document.get("start") {
        if class_text(start) == Some("Robot") {
            if let Some(alias) = start.get("alias").and_then(serde_json::Value::as_str) {
                aliases.insert(alias.to_owned());
            }
        }
    }
    for step in json_array(document, "traverse") {
        if let Some(target) = step.get("to") {
            if class_text(target) == Some("Robot") {
                if let Some(alias) = target.get("alias").and_then(serde_json::Value::as_str) {
                    aliases.insert(alias.to_owned());
                }
            }
        }
    }
    aliases
}

fn robot_ids_in_filters(document: &serde_json::Value) -> BTreeSet<String> {
    let aliases = robot_aliases(document);
    let mut ids = BTreeSet::new();
    for filter in json_array(document, "filter") {
        let alias = filter.get("alias").and_then(serde_json::Value::as_str);
        let property = filter.get("property").and_then(serde_json::Value::as_str);
        if property != Some("id") || !alias.is_some_and(|alias| aliases.contains(alias)) {
            continue;
        }
        match filter.get("value") {
            Some(serde_json::Value::String(id)) => {
                ids.insert(id.clone());
            }
            Some(serde_json::Value::Array(items)) => {
                for item in items.iter().filter_map(serde_json::Value::as_str) {
                    ids.insert(item.to_owned());
                }
            }
            _ => {}
        }
    }
    ids
}

fn class_coverage(document: &serde_json::Value) -> BTreeSet<String> {
    let mut classes = BTreeSet::new();
    if let Some(start) = document.get("start").and_then(class_text) {
        classes.insert(start.to_owned());
    }
    for step in json_array(document, "traverse") {
        if let Some(class) = step.get("to").and_then(class_text) {
            classes.insert(class.to_owned());
        }
    }
    classes
}

#[test]
fn demo_directory_has_at_least_twenty_compiling_questions_and_is_embedded() {
    let mut disk_names = Vec::new();
    for entry in fs::read_dir(demo_dir()).expect("read intents/demo") {
        let path = entry.expect("demo intent entry").path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("json") {
            disk_names.push(
                path.file_name()
                    .and_then(|name| name.to_str())
                    .expect("utf-8 demo intent name")
                    .to_owned(),
            );
        }
    }
    disk_names.sort();
    assert!(
        disk_names.len() >= 20,
        "at least 20 demo questions are required, found {}",
        disk_names.len()
    );
    let mut embedded_names = DEMO_INTENTS
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect::<Vec<_>>();
    embedded_names.sort();
    assert_eq!(
        disk_names, embedded_names,
        "every committed demo question must be embedded exactly once"
    );
    for (name, embedded) in DEMO_INTENTS {
        let disk =
            fs::read_to_string(format!("{}/{name}", demo_dir())).expect("read demo question");
        assert_eq!(&disk, embedded, "{name} differs from its embedded copy");
        compile_demo_intent(name, embedded).unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

#[test]
fn demo_questions_cover_query_shapes_subjects_and_multiple_robots() {
    let mut single_hop = false;
    let mut multi_hop = false;
    let mut filtered = false;
    let mut aggregated = false;
    let mut classes = BTreeSet::new();
    let mut robot_ids = BTreeSet::new();
    for (name, raw) in DEMO_INTENTS {
        let document: serde_json::Value = serde_json::from_str(raw)
            .unwrap_or_else(|error| panic!("invalid demo intent {name}: {error}"));
        let traverse_len = json_array(&document, "traverse").len();
        single_hop |= traverse_len == 1;
        multi_hop |= traverse_len >= 2;
        filtered |= !json_array(&document, "filter").is_empty();
        aggregated |= json_array(&document, "return")
            .iter()
            .any(|item| item.get("aggregate").is_some());
        classes.extend(class_coverage(&document));
        robot_ids.extend(robot_ids_in_filters(&document));
    }
    assert!(single_hop, "no single-hop demo question");
    assert!(multi_hop, "no multi-hop demo question");
    assert!(filtered, "no filtered demo question");
    assert!(aggregated, "no aggregation demo question");
    for required in ["Robot", "Model", "SimulationAsset", "SimulationEvaluation"] {
        assert!(
            classes.contains(required),
            "demo questions do not cover {required}; classes: {classes:?}"
        );
    }
    assert!(
        robot_ids.len() > 1,
        "demo questions must span more than one robot, found {robot_ids:?}"
    );
}

#[test]
fn demo_questions_match_independent_rows_on_the_large_graph_within_time_budget() {
    let bundle = synthetic_large_bundle("demo-questions");
    let questions = embedded_questions();
    let started = Instant::now();
    let output = demo_check(&bundle.bundle, &questions)
        .expect("every demo question must match its independent Parquet check");
    let elapsed = started.elapsed();
    let mut row_counts = BTreeMap::new();
    for line in output.lines() {
        let Some((label, suffix)) = line.trim().split_once(": ") else {
            continue;
        };
        let Some(count) = suffix.strip_suffix(" rows") else {
            continue;
        };
        row_counts.insert(label.to_owned(), count.parse::<usize>().expect("row count"));
    }
    assert_eq!(
        row_counts.len(),
        questions.len(),
        "demo-check must report one row count per question: {output}"
    );
    for (name, _) in &questions {
        let rows = row_counts
            .get(name)
            .unwrap_or_else(|| panic!("missing demo-check row count for {name}: {output}"));
        assert!(*rows > 0, "demo question {name} returned no rows");
    }
    assert!(
        elapsed < Duration::from_secs(60),
        "loading the >= {LARGE_MIN_NODES}-node graph and running {} demo questions took {elapsed:?}; the indexed graph path must finish well under 60 seconds",
        questions.len()
    );
}

#[test]
fn mutated_demo_expectations_are_detected_as_mismatches() {
    let raw = demo_question("total_dataset_count.json");
    let intent_json: serde_json::Value = serde_json::from_str(raw).expect("total count intent");
    let (nodes, edges) = synthetic_large_rows();
    let correct = evaluate_intent_direct(&nodes, &edges, &intent_json)
        .expect("independent total dataset count");
    assert_eq!(correct.len(), 1, "the total count question returns one row");
    assert!(
        correct[0]
            .iter()
            .any(|value| matches!(value, CheckValue::Int(_))),
        "the total count question must return an integer count: {correct:?}"
    );

    let mut wrong_count = correct.clone();
    for value in &mut wrong_count[0] {
        if let CheckValue::Int(count) = value {
            *count += 1;
        }
    }
    let error = detect_row_mismatch("total_dataset_count.json", &correct, &wrong_count)
        .expect_err("a count mutated by one must be detected");
    assert!(
        error.contains("differ from the independent Parquet check"),
        "{error}"
    );

    let mut extra_row = correct.clone();
    extra_row.push(correct[0].clone());
    let error = detect_row_mismatch("total_dataset_count.json", &correct, &extra_row)
        .expect_err("an extra expected row must be detected");
    assert!(
        error.contains("differ from the independent Parquet check"),
        "{error}"
    );
}

#[test]
fn null_order_keys_sort_last_ascending_and_first_descending_like_relate() {
    let (mut nodes, edges) = synthetic_large_rows();
    // Drop the license of every third model so the per-license count has a Null group.
    let mut model_index = 0;
    for row in nodes.iter_mut() {
        let is_model = row
            .iter()
            .any(|(key, value)| key == "kind" && value.as_deref() == Some("Model"));
        if is_model {
            if model_index % 3 == 0 {
                row.retain(|(key, _)| key != "license");
            }
            model_index += 1;
        }
    }
    assert!(model_index > 0, "synthetic graph must contain models");
    let base: serde_json::Value =
        serde_json::from_str(demo_question("models_per_license_count.json"))
            .expect("models_per_license_count intent");
    let mut conn = crate::ask::load_graph(&nodes, &edges).expect("load synthetic graph");
    for descending in [false, true] {
        let mut intent = base.clone();
        intent["order_by"]["descending"] = serde_json::Value::Bool(descending);
        let raw = intent.to_string();
        let (_, compiled) =
            compile_demo_intent("models_per_license_count.json", &raw).expect("compile intent");
        let relate_rows = crate::demo_check::relate_rows_for(
            &mut conn,
            &compiled,
            "models_per_license_count.json",
        )
        .expect("Relate rows");
        let checker_rows =
            evaluate_intent_direct(&nodes, &edges, &intent).expect("independent checker rows");
        let null_groups = checker_rows
            .iter()
            .filter(|row| row.first() == Some(&CheckValue::Null))
            .count();
        assert_eq!(
            null_groups, 1,
            "expected one Null license group: {checker_rows:?}"
        );
        assert!(
            checker_rows.len() >= 2,
            "expected licensed groups too: {checker_rows:?}"
        );
        let null_position = if descending {
            0
        } else {
            checker_rows.len() - 1
        };
        assert_eq!(
            checker_rows[null_position].first(),
            Some(&CheckValue::Null),
            "checker must place the Null group like Relate (descending={descending}): {checker_rows:?}"
        );
        detect_row_mismatch("models_per_license_count.json", &relate_rows, &checker_rows)
            .unwrap_or_else(|error| panic!("descending={descending}: {error}"));
    }
}

#[test]
fn descending_order_keeps_tied_rows_in_original_order_like_relate() {
    let (nodes, edges) = synthetic_large_rows();
    let mut conn = crate::ask::load_graph(&nodes, &edges).expect("load synthetic graph");
    for descending in [false, true] {
        // Every model shares one license, so all rows tie on the order key.
        let raw = format!(
            r#"{{"start": {{"class": "Model", "alias": "m"}}, "return": [{{"alias": "m", "property": "id", "as_name": "model"}}, {{"alias": "m", "property": "license", "as_name": "license"}}], "order_by": {{"alias": "license", "descending": {descending}}}, "limit": 5}}"#
        );
        let intent: serde_json::Value = serde_json::from_str(&raw).expect("tie intent");
        let (_, compiled) = compile_demo_intent("tie-probe", &raw).expect("compile tie intent");
        let relate_rows =
            crate::demo_check::relate_rows_for(&mut conn, &compiled, "tie-probe").expect("Relate");
        let checker_rows = evaluate_intent_direct(&nodes, &edges, &intent).expect("checker");
        assert_eq!(relate_rows.len(), 5, "limit keeps five tied rows");
        assert!(
            relate_rows
                .iter()
                .all(|row| row.get(1) == relate_rows[0].get(1)),
            "all probed rows must tie on license: {relate_rows:?}"
        );
        detect_row_mismatch("tie-probe", &relate_rows, &checker_rows)
            .unwrap_or_else(|error| panic!("descending={descending}: {error}"));
    }
}
