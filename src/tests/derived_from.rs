use std::fs;

use crate::cli::run;
use crate::json::{serialize_snapshot, text, Json};
use crate::live::TempDirGuard;
use crate::parquet::{conflicts_table, edges_table, nodes_table, write_table};

use super::support::*;

// ---- a Model derived from a pinned dataset (issue #45) ----

// The inline pins the model edge rules are tested on: one Robot, one
// Dataset whose repository a model card may cite, and one Model whose
// card is the test's argument. Synthetic bytes only, never committed.
const MODEL_PINS_MANIFEST: &str = r#"{
  "nodes": [
    {
      "id": "SO-101",
      "kind": "Robot",
      "label": "SO-101 follower arm (synthetic)",
      "source_url": "https://github.com/TheRobotStudio/SO-ARM100/tree/141aea7bcac2744d92998e30268c413202a56f96",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "license_file": "robot/LICENSE"
    },
    {
      "id": "d1",
      "kind": "Dataset",
      "label": "youliangtan/so101-table-cleanup dataset (synthetic)",
      "source_url": "https://huggingface.co/datasets/youliangtan/so101-table-cleanup",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "info_json_url": "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/0123456789abcdef0123456789abcdef01234567/meta/info.json",
      "card": "d1/README.md",
      "info_json": "d1/info.json"
    },
    {
      "id": "m1",
      "kind": "Model",
      "label": "DozenDucc/smolvla3 model (synthetic)",
      "source_url": "https://huggingface.co/DozenDucc/smolvla3",
      "retrieved_at": "2026-12-01T10:38:30Z",
      "card": "m1/README.md",
      "card_url": "https://huggingface.co/DozenDucc/smolvla3/blob/0123456789abcdef0123456789abcdef01234567/README.md"
    }
  ]
}"#;

const MODEL_CARD_URL: &str =
    "https://huggingface.co/DozenDucc/smolvla3/blob/0123456789abcdef0123456789abcdef01234567/README.md";
const MODEL_DATASET_INFO_URL: &str = "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/0123456789abcdef0123456789abcdef01234567/meta/info.json";

// The pinned files the manifest above names, except the model card,
// which each test supplies.
const CARD_DATASETS_ID_LIST: &str = "\
---
license: apache-2.0
datasets:
  - id: youliangtan/so101-table-cleanup
config: default
---
";
const CARD_DATASETS_NAME_LIST: &str = "\
---
license: apache-2.0
datasets:
- youliangtan/so101-table-cleanup
---
";
const CARD_DATASETS_UNRELATED: &str = "\
---
license: apache-2.0
datasets: someone/another-dataset
---
";
// A `datasets` list whose entry carries a sibling field with a nested
// list of its own: the bullets under an entry's `configs:` are metadata
// about that entry, not further datasets, whatever name they carry.
const CARD_DATASETS_NESTED_LIST: &str = "\
---
license: apache-2.0
datasets:
  - id: someone/another-dataset
configs:
  - youliangtan/so101-table-cleanup
---
";
const CARD_DATASETS_NESTED_LIST_SAME_COLUMN: &str = "\
---
license: apache-2.0
datasets:
- id: someone/another-dataset
  configs:
  - youliangtan/so101-table-cleanup
---
";
// A valid `id:` list whose entry carries a nested list naming an
// unrelated dataset: the entry still names the pinned one, once.
const CARD_DATASETS_ID_LIST_NESTED: &str = "\
---
license: apache-2.0
datasets:
  - id: youliangtan/so101-table-cleanup
configs:
  - someone/another-dataset
---
";
const CARD_NO_FRONT_MATTER: &str = "# smolvla3\n\nA pick policy.\n";

// Front-matter delimiters a real card may present without stating a
// block: a byte-order mark before the opener, and closers a markdown
// rule writes but YAML does not.
const CARD_BOM_STRING: &str =
    "\u{FEFF}---\nlicense: apache-2.0\ndatasets: youliangtan/so101-table-cleanup\n---\n";
const CARD_RULE_CLOSER: &str = "\
---
license: apache-2.0
datasets: youliangtan/so101-table-cleanup
----
";
const CARD_TEXT_CLOSER: &str = "\
---
license: apache-2.0
datasets: youliangtan/so101-table-cleanup
--- trailing text
";

// The inline model pins rebuilt and parsed: the manifest above, its three
// pinned files, and the argument as the model's card. The guard removes
// the temp pins directory on every exit, so nothing leaks.
fn rebuilt_model_pins(tag: &str, card: &str) -> Json {
    let dir = format!(
        "{}/priora-model-pins-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _pins = TempDirGuard(dir.clone());
    for sub in ["robot", "d1", "m1"] {
        fs::create_dir_all(format!("{dir}/{sub}"))
            .expect("the inline pins subdirectory should be creatable");
    }
    fs::write(format!("{dir}/robot/LICENSE"), APACHE_HEADER)
        .expect("the pinned LICENSE should be writable");
    fs::write(format!("{dir}/d1/README.md"), MODEL_DATASET_CARD)
        .expect("the pinned dataset card should be writable");
    fs::write(format!("{dir}/d1/info.json"), MODEL_DATASET_INFO)
        .expect("the pinned info.json should be writable");
    fs::write(format!("{dir}/m1/README.md"), card)
        .expect("the pinned model card should be writable");
    fs::write(format!("{dir}/manifest.json"), MODEL_PINS_MANIFEST)
        .expect("the inline pins manifest should be writable");

    let out = format!("{dir}/snapshot.json");
    run(&args(&["rebuild", dir.as_str(), out.as_str()]))
        .expect("the inline model pins should rebuild");
    parsed_file(&out)
}

// The (from, to, asserting_source) triples of the `derived_from` edges a
// rebuilt snapshot asserts.
fn derived_from_edges(doc: &Json) -> Vec<(String, String, String)> {
    doc.get("edges")
        .and_then(Json::as_arr)
        .expect("edges array")
        .iter()
        .filter(|edge| edge.get("relation").and_then(Json::as_str) == Some("derived_from"))
        .map(|edge| {
            (
                text(edge, "from", "edge").expect("from").to_owned(),
                text(edge, "to", "edge").expect("to").to_owned(),
                text(edge, "asserting_source", "edge")
                    .expect("asserting_source")
                    .to_owned(),
            )
        })
        .collect()
}

#[test]
fn a_card_naming_a_pinned_dataset_as_a_string_asserts_derived_from() {
    let doc = rebuilt_model_pins("string", CARD_DATASETS_STRING);
    assert_eq!(
        derived_from_edges(&doc),
        vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
        "the string form must assert one derived_from edge to the manifest's dataset"
    );
}

#[test]
fn a_card_naming_a_pinned_dataset_in_a_list_asserts_derived_from() {
    // Both list shapes a Hugging Face card writes: a bare repository name
    // per entry, and a mapping whose `id` field carries it.
    for (tag, card) in [
        ("name-list", CARD_DATASETS_NAME_LIST),
        ("id-list", CARD_DATASETS_ID_LIST),
    ] {
        let doc = rebuilt_model_pins(tag, card);
        assert_eq!(
            derived_from_edges(&doc),
            vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
            "the list form must assert one derived_from edge to the manifest's dataset"
        );
    }
}

#[test]
fn a_card_naming_an_unrelated_dataset_asserts_no_edge() {
    let doc = rebuilt_model_pins("unrelated", CARD_DATASETS_UNRELATED);
    assert!(
        derived_from_edges(&doc).is_empty(),
        "a name no manifest Dataset carries is not an assertion"
    );
}

#[test]
fn a_nested_list_under_a_sibling_key_asserts_no_edge() {
    // A `configs:` bullet list under a `datasets` entry is metadata
    // about that entry: the pinned dataset it names is not a second
    // dataset the card cites, in either list shape.
    for (tag, card) in [
        ("nested", CARD_DATASETS_NESTED_LIST),
        ("nested-same-column", CARD_DATASETS_NESTED_LIST_SAME_COLUMN),
    ] {
        let doc = rebuilt_model_pins(tag, card);
        assert!(
            derived_from_edges(&doc).is_empty(),
            "a nested list under a sibling key of a datasets entry may not assert the edge its name implies"
        );
    }
}

#[test]
fn a_nested_list_neither_hides_nor_duplicates_the_entry_edge() {
    // The valid `id:` list form still asserts its one edge when the
    // entry also carries a nested list: the entry counts once, and the
    // nested bullets count not at all.
    let doc = rebuilt_model_pins("id-list-nested", CARD_DATASETS_ID_LIST_NESTED);
    assert_eq!(
        derived_from_edges(&doc),
        vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
        "the entry's own id must assert exactly one derived_from edge, nested bullets neither added nor removed"
    );
}

#[test]
fn a_card_without_front_matter_asserts_no_edge() {
    let doc = rebuilt_model_pins("no-front-matter", CARD_NO_FRONT_MATTER);
    assert!(
        derived_from_edges(&doc).is_empty(),
        "no front matter names no dataset, so no edge may be invented"
    );
}

#[test]
fn a_card_with_a_leading_bom_asserts_derived_from() {
    // A byte-order mark before the opener is an exporter's artifact,
    // not a statement: the block behind it still counts.
    let doc = rebuilt_model_pins("bom", CARD_BOM_STRING);
    assert_eq!(
        derived_from_edges(&doc),
        vec![("m1".to_owned(), "d1".to_owned(), MODEL_CARD_URL.to_owned())],
        "a card whose front matter sits behind a byte-order mark still asserts its edge"
    );
}

#[test]
fn a_card_without_an_exact_front_matter_closer_asserts_no_edge() {
    // A markdown rule, or `---` with trailing text, opens no block's
    // end: nothing between them is front matter.
    for (tag, card) in [
        ("rule-closer", CARD_RULE_CLOSER),
        ("text-closer", CARD_TEXT_CLOSER),
    ] {
        let doc = rebuilt_model_pins(tag, card);
        assert!(
            derived_from_edges(&doc).is_empty(),
            "a closer that is not exactly --- delimits no front matter, so no edge may be invented"
        );
    }
}

#[test]
fn a_rebuilt_model_node_carries_the_ontology_properties_and_conforms() {
    let doc = rebuilt_model_pins("check", CARD_DATASETS_STRING);
    // The Model node: the property names the other kinds use, each value
    // from the manifest or the pinned card, and no other property.
    let model = node_with_id(&doc, "m1");
    assert_eq!(text(model, "kind", "node").expect("kind"), "Model");
    assert_eq!(
        text(model, "label", "node").expect("label"),
        "DozenDucc/smolvla3 model (synthetic)"
    );
    assert_eq!(
        text(model, "source_url", "node").expect("source_url"),
        "https://huggingface.co/DozenDucc/smolvla3"
    );
    assert_eq!(
        text(model, "retrieved_at", "node").expect("retrieved_at"),
        RETRIEVED
    );
    assert_eq!(
        text(model, "license", "node").expect("license"),
        "Apache-2.0"
    );
    assert_eq!(
        text(model, "license_raw", "node").expect("license_raw"),
        "apache-2.0"
    );
    let model = model
        .as_obj()
        .expect("the node should be an object")
        .iter()
        .map(|(key, _)| key.as_str())
        .collect::<Vec<&str>>();
    assert_eq!(
        model,
        [
            "id",
            "label",
            "kind",
            "source_url",
            "retrieved_at",
            "license",
            "license_raw"
        ],
        "a Model node may carry no property the ontology does not model"
    );

    // The whole rebuilt snapshot, Model included, passes the committed
    // check, and the dataset keeps its own `uses` edge.
    let output = check_snapshot_texts(&serialize_snapshot(&doc))
        .expect("a snapshot with a rebuilt Model should conform to the committed schema");
    assert!(output.contains("OK"), "{output}");
    assert!(output.contains("nodes: 3, edges: 2"), "{output}");
    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array");
    assert_eq!(edges.len(), 2, "only the uses and derived_from edges");
}

#[test]
fn ask_answers_the_models_derived_from_a_pinned_dataset() {
    // End to end on the inline pins: the two-hop compiled intent runs on
    // Relate and returns the `derived_from` edge's own asserting source
    // on each row, and the answer prints the models section after the
    // linked section and before the unresolved conflicts.
    let doc = rebuilt_model_pins("ask", CARD_DATASETS_STRING);
    let dir = format!(
        "{}/priora-ask-{}-models",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _tables = TempDirGuard(dir.clone());
    fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
    write_table(
        &format!("{dir}/nodes.parquet"),
        &nodes_table(&doc).expect("the nodes should tabulate"),
    )
    .expect("the nodes table should write");
    write_table(
        &format!("{dir}/edges.parquet"),
        &edges_table(&doc).expect("the edges should tabulate"),
    )
    .expect("the edges table should write");
    write_table(
        &format!("{dir}/conflicts.parquet"),
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");

    let answer = run(&args(&["ask", dir.as_str()]))
        .expect("ask on the inline model pins' Parquet should answer");
    let expected = [
        "Linked to SO-101 (Ontographia intents on Relate):",
        "  uses      d1  youliangtan/so101-table-cleanup dataset (synthetic)",
        &format!("    asserting_source: {MODEL_DATASET_INFO_URL}"),
        "Models derived from datasets linked to SO-101:",
        "  m1  DozenDucc/smolvla3 model (synthetic)",
        "    derived_from: d1",
        &format!("    asserting_source: {MODEL_CARD_URL}"),
        "Unresolved conflicts:",
        "  none",
    ]
    .join("\n")
        + "\n";
    assert_eq!(
        answer, expected,
        "the models section must name the model, the dataset, and the URL that asserts it"
    );
}
