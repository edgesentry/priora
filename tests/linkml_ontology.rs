use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use ontographia_adapters::load_ontology_from_path;
use ontographia_core::com::{Datatype, RelDirection};
use ontographia_core::emit::Dialect;
use ontographia_core::engine::Engine;
use ontographia_core::intent::Intent;
use ontographia_core::validate::validate_intent;
use serde_json::Value;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

fn datatype_name(dt: &Datatype) -> &'static str {
    match dt {
        Datatype::String => "string",
        Datatype::Integer => "integer",
        Datatype::Float => "float",
        Datatype::Boolean => "boolean",
        Datatype::Date => "date",
        Datatype::DateTime => "datetime",
        Datatype::Iri => "iri",
    }
}

#[test]
fn linkml_schema_replaces_native_yaml_and_leaves_no_native_references() {
    let root = Path::new(MANIFEST);
    assert!(
        root.join("ontology/lineage.linkml.yaml").is_file(),
        "ontology/lineage.linkml.yaml must exist"
    );
    assert!(
        !root.join("ontology/lineage.native.yaml").exists(),
        "ontology/lineage.native.yaml must be removed"
    );

    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read directory") {
            let path = entry.expect("dir entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_dir() {
                if matches!(name, "target" | ".git") {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if name.ends_with(".native.yaml") {
                panic!("found leftover *.native.yaml file: {}", path.display());
            }
            if path == root.join("tests/linkml_ontology.rs") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            assert!(
                !text.contains("native.yaml") && !text.contains("native_yaml"),
                "found leftover native_yaml/native.yaml reference in {}",
                path.display()
            );
        }
    }
}

#[test]
fn linkml_lineage_schema_produces_expected_canonical_ontology_model() {
    let ontology_path = Path::new(MANIFEST).join("ontology/lineage.linkml.yaml");
    let ontology = load_ontology_from_path(&ontology_path).expect("load LinkML lineage schema");

    assert_eq!(ontology.source.format.as_deref(), Some("linkml"));
    assert_eq!(
        ontology.source.uri.as_deref(),
        Some("https://edgesentry.io/priora/ontology/lineage")
    );
    assert!(ontology.constraints.is_empty());

    let schema_raw = fs::read_to_string(Path::new(MANIFEST).join("schema.json"))
        .expect("read committed schema.json");
    let schema_doc: Value = serde_json::from_str(&schema_raw).expect("parse schema.json");
    let expected_labels = schema_doc["labels"]
        .as_object()
        .expect("schema.json labels");
    let expected_rels = schema_doc["relationship_types"]
        .as_object()
        .expect("schema.json relationship_types");

    let actual_classes: BTreeSet<&str> = ontology.classes.iter().map(|c| c.name.as_str()).collect();
    let expected_class_names: BTreeSet<&str> = expected_labels.keys().map(String::as_str).collect();
    assert_eq!(actual_classes, expected_class_names);

    for (class_name, class_body) in expected_labels {
        let expected_props: BTreeMap<&str, &str> = class_body["properties"]
            .as_object()
            .expect("label properties")
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str().expect("datatype string")))
            .collect();
        let actual_props: BTreeMap<&str, &str> = ontology
            .properties_for_class(class_name)
            .into_iter()
            .map(|p| (p.name.as_str(), datatype_name(&p.datatype)))
            .collect();
        assert_eq!(
            actual_props, expected_props,
            "properties mismatch for class {class_name}"
        );
    }

    let actual_rels: BTreeMap<&str, (&str, &str)> = ontology
        .relationships
        .iter()
        .map(|r| {
            assert_eq!(r.direction, RelDirection::Out);
            assert_eq!(r.properties.len(), 2, "rel {} properties", r.name);
            let props: BTreeMap<&str, (&Datatype, bool)> = r
                .properties
                .iter()
                .map(|prop| (prop.name.as_str(), (&prop.datatype, prop.required)))
                .collect();
            assert_eq!(
                props.get("asserting_source"),
                Some(&(&Datatype::Iri, true)),
                "rel {} asserting_source must be required iri",
                r.name
            );
            assert_eq!(
                props.get("retrieved_at"),
                Some(&(&Datatype::DateTime, true)),
                "rel {} retrieved_at must be required datetime",
                r.name
            );
            (
                r.name.as_str(),
                (
                    r.from_class.as_deref().expect("from_class"),
                    r.to_class.as_deref().expect("to_class"),
                ),
            )
        })
        .collect();
    let expected_rel_map: BTreeMap<&str, (&str, &str)> = expected_rels
        .iter()
        .map(|(name, body)| {
            (
                name.as_str(),
                (
                    body["from_class"].as_str().expect("from_class"),
                    body["to_class"].as_str().expect("to_class"),
                ),
            )
        })
        .collect();
    assert_eq!(actual_rels, expected_rel_map);
}

#[test]
fn linkml_lineage_schema_validates_and_compiles_intents_and_rejects_unknown_rel_prop() {
    let ontology_path = Path::new(MANIFEST).join("ontology/lineage.linkml.yaml");
    let ontology = load_ontology_from_path(&ontology_path).expect("load LinkML lineage schema");

    let valid_raw =
        fs::read_to_string(Path::new(MANIFEST).join("intents/datasets_using_robot.json"))
            .expect("read datasets_using_robot.json");
    let valid_json: Value = serde_json::from_str(&valid_raw).expect("parse intent json");
    let engine = Engine::new(ontology.clone());
    let emitted = engine
        .build_from_json(&valid_json, Dialect::Cypher25)
        .expect("datasets_using_robot must compile against LinkML ontology");
    assert!(emitted.query.contains("link.asserting_source AS source"));

    let invalid_json = serde_json::json!({
        "start": { "class": "Dataset", "alias": "dataset" },
        "traverse": [{
            "relationship": "uses",
            "direction": "out",
            "alias": "link",
            "to": { "class": "Robot", "alias": "robot" }
        }],
        "return": [
            { "alias": "link", "property": "nonexistent_edge_prop", "as_name": "bad" }
        ]
    });
    let invalid_intent: Intent = serde_json::from_value(invalid_json).expect("valid intent shape");
    let err = validate_intent(&ontology, invalid_intent)
        .expect_err("unknown relationship property must fail validation");
    assert!(
        err.to_string().contains("nonexistent_edge_prop"),
        "unexpected error: {err}"
    );
}
