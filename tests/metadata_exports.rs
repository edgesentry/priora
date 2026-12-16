//! Deterministic offline CI tests for Issue #196:
//! W3C DCAT, MLCommons Croissant JSON-LD, and W3C PROV-O exports driven by
//! vocabulary mappings declared in `ontology/lineage.linkml.yaml`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use priora::export_metadata::{
    export_metadata_with_schema, validate_croissant_offline, MetadataFormat,
};
use priora::metadata_mapping::LinkmlMetadataMapping;
use priora::parquet::{
    read_table, read_table_column_names, table_with_production_columns_named, write_table,
};
use rio_api::model::{Subject, Term};
use rio_api::parser::TriplesParser;
use rio_turtle::TurtleParser;
use serde_json::Value;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const DCAT_CATALOG: &str = "http://www.w3.org/ns/dcat#Catalog";
const DCAT_DATASET: &str = "http://www.w3.org/ns/dcat#Dataset";
const DCAT_DISTRIBUTION: &str = "http://www.w3.org/ns/dcat#Distribution";
const DCAT_DATASET_PRED: &str = "http://www.w3.org/ns/dcat#dataset";
const DCAT_DISTRIBUTION_PRED: &str = "http://www.w3.org/ns/dcat#distribution";
const DCAT_LANDING_PAGE: &str = "http://www.w3.org/ns/dcat#landingPage";
const DCAT_ACCESS_URL: &str = "http://www.w3.org/ns/dcat#accessURL";
const DCAT_MEDIA_TYPE: &str = "http://www.w3.org/ns/dcat#mediaType";
const DCTERMS_IDENTIFIER: &str = "http://purl.org/dc/terms/identifier";
const DCTERMS_TITLE: &str = "http://purl.org/dc/terms/title";
const DCTERMS_LICENSE: &str = "http://purl.org/dc/terms/license";
const DCTERMS_ISSUED: &str = "http://purl.org/dc/terms/issued";
const PROV_ENTITY: &str = "http://www.w3.org/ns/prov#Entity";
const PROV_ACTIVITY: &str = "http://www.w3.org/ns/prov#Activity";
const PROV_SOFTWARE_AGENT: &str = "http://www.w3.org/ns/prov#SoftwareAgent";
const PROV_WAS_DERIVED_FROM: &str = "http://www.w3.org/ns/prov#wasDerivedFrom";
const PROV_WAS_GENERATED_BY: &str = "http://www.w3.org/ns/prov#wasGeneratedBy";
const PROV_USED: &str = "http://www.w3.org/ns/prov#used";
const PROV_GENERATED_AT_TIME: &str = "http://www.w3.org/ns/prov#generatedAtTime";
const PROV_WAS_ASSOCIATED_WITH: &str = "http://www.w3.org/ns/prov#wasAssociatedWith";
const PROV_STARTED_AT_TIME: &str = "http://www.w3.org/ns/prov#startedAtTime";
const PROV_ENDED_AT_TIME: &str = "http://www.w3.org/ns/prov#endedAtTime";
const PROV_VALUE: &str = "http://www.w3.org/ns/prov#value";
const SCHEMA_SOFTWARE_VERSION: &str = "https://schema.org/softwareVersion";
const XSD_DATE_TIME: &str = "http://www.w3.org/2001/XMLSchema#dateTime";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum RdfObject {
    Iri(String),
    Literal {
        value: String,
        datatype: Option<String>,
    },
    Blank(String),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RdfTriple {
    subject: String,
    predicate: String,
    object: RdfObject,
}

fn parse_turtle(turtle: &str) -> Vec<RdfTriple> {
    let mut triples = Vec::new();
    let mut parser = TurtleParser::new(Cursor::new(turtle.as_bytes()), None);
    parser
        .parse_all(&mut |triple| -> Result<(), rio_turtle::TurtleError> {
            let subject = match triple.subject {
                Subject::NamedNode(n) => n.iri.to_owned(),
                Subject::BlankNode(b) => format!("_:{}", b.id),
                Subject::Triple(_) => "<embedded-triple>".to_owned(),
            };
            let predicate = triple.predicate.iri.to_owned();
            let object = match triple.object {
                Term::NamedNode(n) => RdfObject::Iri(n.iri.to_owned()),
                Term::BlankNode(b) => RdfObject::Blank(b.id.to_owned()),
                Term::Literal(lit) => match lit {
                    rio_api::model::Literal::Simple { value } => RdfObject::Literal {
                        value: value.to_owned(),
                        datatype: None,
                    },
                    rio_api::model::Literal::LanguageTaggedString { value, .. } => {
                        RdfObject::Literal {
                            value: value.to_owned(),
                            datatype: None,
                        }
                    }
                    rio_api::model::Literal::Typed { value, datatype } => RdfObject::Literal {
                        value: value.to_owned(),
                        datatype: Some(datatype.iri.to_owned()),
                    },
                },
                Term::Triple(_) => RdfObject::Blank("embedded-triple".to_owned()),
            };
            triples.push(RdfTriple {
                subject,
                predicate,
                object,
            });
            Ok(())
        })
        .expect("exported Turtle must parse cleanly");
    triples
}

fn has_triple(triples: &[RdfTriple], subject: &str, predicate: &str, object: &RdfObject) -> bool {
    triples
        .iter()
        .any(|t| t.subject == subject && t.predicate == predicate && &t.object == object)
}

fn subjects_of_type<'a>(triples: &'a [RdfTriple], class_iri: &str) -> BTreeSet<&'a str> {
    triples
        .iter()
        .filter(|t| {
            t.predicate == RDF_TYPE && matches!(&t.object, RdfObject::Iri(iri) if iri == class_iri)
        })
        .map(|t| t.subject.as_str())
        .collect()
}

fn object_iris<'a>(triples: &'a [RdfTriple], subject: &str, predicate: &str) -> BTreeSet<&'a str> {
    triples
        .iter()
        .filter(|t| t.subject == subject && t.predicate == predicate)
        .filter_map(|t| match &t.object {
            RdfObject::Iri(iri) => Some(iri.as_str()),
            _ => None,
        })
        .collect()
}

fn object_literals<'a>(
    triples: &'a [RdfTriple],
    subject: &str,
    predicate: &str,
) -> BTreeSet<(&'a str, Option<&'a str>)> {
    triples
        .iter()
        .filter(|t| t.subject == subject && t.predicate == predicate)
        .filter_map(|t| match &t.object {
            RdfObject::Literal { value, datatype } => Some((value.as_str(), datatype.as_deref())),
            _ => None,
        })
        .collect()
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-metadata-exports-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temporary directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn priora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .expect("run priora")
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "successful run must not write stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn bundle_path(name: &str) -> String {
    format!("{MANIFEST}/fixtures/bundles/{name}")
}

#[test]
fn dcat_export_parses_as_rdf_and_checks_catalog_datasets_distributions_and_values() {
    let bundle = bundle_path("so101-pinned");
    let first = success(priora(&["export-metadata", "--format", "dcat", &bundle]));
    let second = success(priora(&["export-metadata", "--format=dcat", &bundle]));
    assert_eq!(first, second, "DCAT export must be byte-deterministic");

    let triples = parse_turtle(&first);

    // Snapshot-level dcat:Catalog
    let catalogs = subjects_of_type(&triples, DCAT_CATALOG);
    assert_eq!(catalogs.len(), 1, "expected exactly one dcat:Catalog");
    let catalog_iri = *catalogs.iter().next().unwrap();
    assert!(
        object_literals(&triples, catalog_iri, DCTERMS_IDENTIFIER)
            .contains(&("so101-pinned", None)),
        "dcat:Catalog must carry snapshot identifier"
    );

    // Snapshot as a whole + 3 Dataset nodes = 4 dcat:Dataset resources
    let datasets = subjects_of_type(&triples, DCAT_DATASET);
    assert_eq!(
        datasets.len(),
        4,
        "expected snapshot dataset + 3 dataset nodes"
    );
    let catalog_datasets = object_iris(&triples, catalog_iri, DCAT_DATASET_PRED);
    assert_eq!(
        catalog_datasets, datasets,
        "dcat:Catalog must link every dcat:Dataset via dcat:dataset"
    );

    // Map each dcat:Dataset by its dcterms:identifier
    let mut by_id: BTreeMap<&str, &str> = BTreeMap::new();
    for &ds in &datasets {
        let ids = object_literals(&triples, ds, DCTERMS_IDENTIFIER);
        let id = ids.iter().next().expect("dataset identifier").0;
        by_id.insert(id, ds);
    }

    // Check snapshot dataset distributions (nodes.parquet, edges.parquet, conflicts.parquet)
    let snap_ds = *by_id.get("so101-pinned").expect("snapshot dcat:Dataset");
    let snap_dists = object_iris(&triples, snap_ds, DCAT_DISTRIBUTION_PRED);
    assert_eq!(
        snap_dists.len(),
        3,
        "snapshot must expose 3 parquet distributions"
    );
    let mut table_names = BTreeSet::new();
    for dist in snap_dists {
        assert!(has_triple(
            &triples,
            dist,
            RDF_TYPE,
            &RdfObject::Iri(DCAT_DISTRIBUTION.to_owned())
        ));
        assert!(
            object_literals(&triples, dist, DCAT_MEDIA_TYPE)
                .contains(&("application/vnd.apache.parquet", None)),
            "snapshot distribution must declare Parquet mediaType"
        );
        assert!(
            object_iris(&triples, dist, DCAT_ACCESS_URL).is_empty(),
            "snapshot distribution must omit dcat:accessURL when --base-url is not given"
        );
        for (name, _) in object_literals(&triples, dist, DCTERMS_IDENTIFIER) {
            table_names.insert(name);
        }
    }
    assert_eq!(
        table_names,
        BTreeSet::from(["nodes.parquet", "edges.parquet", "conflicts.parquet"])
    );

    // Check each Dataset node's license, landing page, issued timestamp, and distribution access URL
    let expected_datasets = [
        (
            "arash2060/so101-generalist-pretrain-v1",
            "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1",
            "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1/blob/d9fd943b692b8c10ad07017377f65162a9d3d661/meta/info.json",
            "apache-2.0",
        ),
        (
            "lerobot/svla_so101_pickplace",
            "https://huggingface.co/datasets/lerobot/svla_so101_pickplace",
            "https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json",
            "apache-2.0",
        ),
        (
            "youliangtan/so101-table-cleanup",
            "https://huggingface.co/datasets/youliangtan/so101-table-cleanup",
            "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/f9b5e3f004d4dceee8bc8efbaf55cd013e46b707/meta/info.json",
            "apache-2.0",
        ),
    ];

    for (id, landing_page, access_url, license) in expected_datasets {
        let ds = *by_id
            .get(id)
            .unwrap_or_else(|| panic!("missing Dataset '{id}' in DCAT export"));
        assert!(
            object_iris(&triples, ds, DCAT_LANDING_PAGE).contains(landing_page),
            "Dataset '{id}' missing dcat:landingPage {landing_page}"
        );
        assert!(
            object_literals(&triples, ds, DCTERMS_LICENSE).contains(&(license, None)),
            "Dataset '{id}' missing dcterms:license {license}"
        );
        assert!(
            !object_literals(&triples, ds, DCTERMS_TITLE).is_empty(),
            "Dataset '{id}' missing dcterms:title"
        );
        assert!(
            object_literals(&triples, ds, DCTERMS_ISSUED)
                .iter()
                .any(|(_, dt)| *dt == Some(XSD_DATE_TIME)),
            "Dataset '{id}' missing xsd:dateTime dcterms:issued"
        );

        let dists = object_iris(&triples, ds, DCAT_DISTRIBUTION_PRED);
        assert_eq!(dists.len(), 1, "Dataset '{id}' expected 1 distribution");
        let dist = *dists.iter().next().unwrap();
        assert!(has_triple(
            &triples,
            dist,
            RDF_TYPE,
            &RdfObject::Iri(DCAT_DISTRIBUTION.to_owned())
        ));
        assert!(
            object_iris(&triples, dist, DCAT_ACCESS_URL).contains(access_url),
            "Dataset '{id}' distribution missing dcat:accessURL {access_url}"
        );
        assert!(
            object_literals(&triples, dist, DCTERMS_LICENSE).contains(&(license, None)),
            "Dataset '{id}' distribution missing dcterms:license {license}"
        );
    }

    // Verify --out writes identical bytes and refuses writing into fixtures/
    let tmp = TempDir::new("dcat-out");
    let out_file = tmp.0.join("catalog.ttl");
    let msg = success(priora(&[
        "export-metadata",
        "--format",
        "dcat",
        &bundle,
        "--out",
        out_file.to_str().unwrap(),
    ]));
    assert!(msg.contains("Wrote "));
    assert_eq!(fs::read_to_string(&out_file).unwrap(), first);

    let refused = priora(&[
        "export-metadata",
        "--format",
        "dcat",
        &bundle,
        "--out",
        &format!("{MANIFEST}/fixtures/should-not-write.ttl"),
    ]);
    assert_eq!(refused.status.code(), Some(2));
}

#[test]
fn croissant_export_describes_parquet_tables_and_validates_offline() {
    for bundle_name in ["so101-pinned", "so101-conditions", "so100-so101-two-robot"] {
        let bundle = bundle_path(bundle_name);
        let first = success(priora(&[
            "export-metadata",
            "--format",
            "croissant",
            &bundle,
        ]));
        let second = success(priora(&["export-metadata", &bundle, "--format=croissant"]));
        assert_eq!(
            first, second,
            "Croissant export for {bundle_name} must be deterministic"
        );

        validate_croissant_offline(&first, Path::new(&bundle)).unwrap_or_else(|err| {
            panic!("offline Croissant validation failed for {bundle_name}: {err}")
        });

        let doc: Value = serde_json::from_str(&first).expect("valid JSON");
        assert_eq!(doc["@type"], "sc:Dataset");
        assert_eq!(doc["conformsTo"], "http://mlcommons.org/croissant/1.0");
        assert_eq!(doc["name"], bundle_name);

        let record_sets = doc["recordSet"].as_array().expect("recordSet array");
        let rs_by_id: BTreeMap<&str, &Value> = record_sets
            .iter()
            .map(|rs| (rs["@id"].as_str().expect("rs @id"), rs))
            .collect();
        for expected in ["nodes", "edges", "conflicts"] {
            assert!(
                rs_by_id.contains_key(expected),
                "{bundle_name} Croissant missing recordSet '{expected}'"
            );
        }

        // Check specific LinkML-derived field dataTypes on nodes and edges
        let node_fields: BTreeMap<&str, &str> = rs_by_id["nodes"]["field"]
            .as_array()
            .expect("nodes fields")
            .iter()
            .map(|f| {
                (
                    f["name"].as_str().expect("field name"),
                    f["dataType"].as_str().expect("field dataType"),
                )
            })
            .collect();
        assert_eq!(node_fields.get("id"), Some(&"sc:Text"));
        assert_eq!(node_fields.get("source_url"), Some(&"sc:URL"));
        assert_eq!(node_fields.get("retrieved_at"), Some(&"sc:DateTime"));
        if bundle_name == "so101-conditions" {
            assert_eq!(node_fields.get("fps_typed"), Some(&"sc:Float"));
        }

        let edge_fields: BTreeMap<&str, &str> = rs_by_id["edges"]["field"]
            .as_array()
            .expect("edges fields")
            .iter()
            .map(|f| {
                (
                    f["name"].as_str().expect("field name"),
                    f["dataType"].as_str().expect("field dataType"),
                )
            })
            .collect();
        assert_eq!(edge_fields.get("from"), Some(&"sc:Text"));
        assert_eq!(edge_fields.get("to"), Some(&"sc:Text"));
        assert_eq!(edge_fields.get("relation"), Some(&"sc:Text"));
        assert_eq!(edge_fields.get("asserting_source"), Some(&"sc:URL"));
        assert_eq!(edge_fields.get("retrieved_at"), Some(&"sc:DateTime"));
    }

    // Negative check: offline validator must reject a tampered sha256 or remote @context
    let bundle = bundle_path("so101-pinned");
    let valid = success(priora(&[
        "export-metadata",
        "--format",
        "croissant",
        &bundle,
    ]));
    let mut bad_sha: Value = serde_json::from_str(&valid).unwrap();
    bad_sha["distribution"][0]["sha256"] = Value::String("0".repeat(64));
    let err = validate_croissant_offline(&bad_sha.to_string(), Path::new(&bundle))
        .expect_err("wrong sha256 must fail offline Croissant validation");
    assert!(err.contains("sha256 mismatch"), "unexpected error: {err}");

    let mut remote_ctx: Value = serde_json::from_str(&valid).unwrap();
    remote_ctx["@context"] = Value::String("https://mlcommons.org/croissant/1.0".to_owned());
    let err = validate_croissant_offline(&remote_ctx.to_string(), Path::new(&bundle))
        .expect_err("remote @context URL must fail offline Croissant validation");
    assert!(
        err.contains("inline JSON object"),
        "unexpected error: {err}"
    );
}

#[test]
fn prov_export_parses_as_rdf_and_checks_node_and_edge_provenance() {
    let bundle = bundle_path("so101-pinned");
    let first = success(priora(&["export-metadata", "--format", "prov", &bundle]));
    let second = success(priora(&["export-metadata", "--format=prov", &bundle]));
    assert_eq!(first, second, "PROV-O export must be byte-deterministic");

    let triples = parse_turtle(&first);

    // Tool software agent with exact crate version
    let agents = subjects_of_type(&triples, PROV_SOFTWARE_AGENT);
    assert_eq!(agents.len(), 1, "expected 1 prov:SoftwareAgent");
    let tool_iri = *agents.iter().next().unwrap();
    assert!(
        object_literals(&triples, tool_iri, DCTERMS_IDENTIFIER).contains(&("priora", None)),
        "SoftwareAgent must carry identifier 'priora'"
    );
    assert!(
        object_literals(&triples, tool_iri, SCHEMA_SOFTWARE_VERSION)
            .contains(&(env!("CARGO_PKG_VERSION"), None)),
        "SoftwareAgent must carry exact tool version via schema:softwareVersion"
    );
    assert!(
        object_literals(&triples, tool_iri, PROV_VALUE).is_empty(),
        "SoftwareAgent must not use prov:value for tool version"
    );

    // Extraction activity
    let activities = subjects_of_type(&triples, PROV_ACTIVITY);
    assert_eq!(activities.len(), 1, "expected 1 prov:Activity");
    let activity_iri = *activities.iter().next().unwrap();
    assert!(
        object_literals(&triples, activity_iri, DCTERMS_IDENTIFIER)
            .contains(&("so101-pinned", None)),
        "extraction activity must carry snapshot id"
    );
    assert!(
        object_iris(&triples, activity_iri, PROV_WAS_ASSOCIATED_WITH).contains(tool_iri),
        "extraction activity must link to tool agent via prov:wasAssociatedWith"
    );
    let used_urls = object_iris(&triples, activity_iri, PROV_USED);
    assert!(
        used_urls.contains("https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1")
            && used_urls.contains(
                "https://huggingface.co/DozenDucc/smolvla3/blob/cf30e8f10940fcc0dd63c40b0fa15db21f878b91/README.md"
            )
            && used_urls.contains(
                "https://github.com/TheRobotStudio/SO-ARM100/tree/141aea7bcac2744d92998e30268c413202a56f96"
            ),
        "extraction activity must record prov:used for node and edge source URLs"
    );

    // All entities (snapshot + 6 nodes + 4 edges + distinct source URLs)
    let entities = subjects_of_type(&triples, PROV_ENTITY);
    let snap_iri = entities
        .iter()
        .copied()
        .find(|iri| iri.ends_with("/snapshots/so101-pinned"))
        .expect("snapshot prov:Entity");
    assert!(
        object_iris(&triples, snap_iri, PROV_WAS_GENERATED_BY).contains(activity_iri),
        "snapshot entity must link to extraction activity via prov:wasGeneratedBy"
    );

    // Check every node entity (6 nodes in so101-pinned)
    let node_entities: Vec<&str> = entities
        .iter()
        .copied()
        .filter(|iri| iri.contains("/nodes/"))
        .collect();
    assert_eq!(
        node_entities.len(),
        6,
        "expected 6 node prov:Entity resources"
    );
    for node_iri in &node_entities {
        assert!(
            object_iris(&triples, node_iri, PROV_WAS_GENERATED_BY).contains(activity_iri),
            "node {node_iri} missing prov:wasGeneratedBy"
        );
        assert!(
            !object_iris(&triples, node_iri, PROV_WAS_DERIVED_FROM).is_empty(),
            "node {node_iri} missing prov:wasDerivedFrom source URL"
        );
        assert!(
            object_literals(&triples, node_iri, PROV_GENERATED_AT_TIME)
                .iter()
                .any(|(ts, dt)| *ts == "2026-12-03T03:59:35Z" && *dt == Some(XSD_DATE_TIME)),
            "node {node_iri} missing fetch time prov:generatedAtTime"
        );
    }

    // Check every edge entity (4 edges in so101-pinned)
    let edge_entities: Vec<&str> = entities
        .iter()
        .copied()
        .filter(|iri| iri.contains("/edges/"))
        .collect();
    assert_eq!(
        edge_entities.len(),
        4,
        "expected 4 edge prov:Entity resources"
    );
    for edge_iri in &edge_entities {
        assert!(
            object_iris(&triples, edge_iri, PROV_WAS_GENERATED_BY).contains(activity_iri),
            "edge {edge_iri} missing prov:wasGeneratedBy"
        );
        let derived = object_iris(&triples, edge_iri, PROV_WAS_DERIVED_FROM);
        assert!(
            derived
                .iter()
                .any(|u| u.starts_with("https://huggingface.co/")
                    || u.starts_with("https://github.com/")),
            "edge {edge_iri} missing asserting_source prov:wasDerivedFrom"
        );
        assert!(
            derived.iter().filter(|u| u.contains("/nodes/")).count() == 2,
            "edge {edge_iri} must derive from both endpoint node entities"
        );
    }

    // Direct derived_from relationship slot_uri (Model -> Dataset)
    let model_iri = node_entities
        .iter()
        .copied()
        .find(|iri| iri.ends_with("/nodes/DozenDucc%2Fsmolvla3"))
        .expect("model node entity");
    let dataset_iri = node_entities
        .iter()
        .copied()
        .find(|iri| iri.ends_with("/nodes/youliangtan%2Fso101-table-cleanup"))
        .expect("dataset node entity");
    assert!(
        has_triple(
            &triples,
            model_iri,
            PROV_WAS_DERIVED_FROM,
            &RdfObject::Iri(dataset_iri.to_owned())
        ),
        "derived_from edge must also emit direct prov:wasDerivedFrom between Model and Dataset"
    );
}

#[test]
fn linkml_schema_declares_dcat_croissant_and_prov_mappings_read_by_exporters() {
    let mapping = LinkmlMetadataMapping::load_committed()
        .expect("committed ontology/lineage.linkml.yaml must declare metadata mappings");

    // Verify LinkML class_uri, slot_uri, and mappings directly
    assert_eq!(
        mapping.classes["Dataset"].class_uri.as_deref(),
        Some("dcat:Dataset")
    );
    assert!(mapping.classes["Dataset"]
        .mappings
        .iter()
        .any(|m| m == "prov:Entity"));
    assert!(mapping.classes["Dataset"]
        .mappings
        .iter()
        .any(|m| m == "sc:Dataset"));
    assert_eq!(
        mapping.slots["source_url"].slot_uri.as_deref(),
        Some("dcat:landingPage")
    );
    assert_eq!(
        mapping.slots["license"].slot_uri.as_deref(),
        Some("dcterms:license")
    );
    assert_eq!(
        mapping.slots["info_json_url"].slot_uri.as_deref(),
        Some("dcat:accessURL")
    );
    assert_eq!(
        mapping.slots["retrieved_at"].slot_uri.as_deref(),
        Some("prov:generatedAtTime")
    );
    assert_eq!(
        mapping.slots["derived_from"].slot_uri.as_deref(),
        Some("prov:wasDerivedFrom")
    );

    // Prove exporters read mappings from LinkML rather than hard-coding them:
    // mutate class_uri / slot_uri / annotations in a copy of lineage.linkml.yaml and check outputs.
    let raw_schema = fs::read_to_string(format!("{MANIFEST}/ontology/lineage.linkml.yaml"))
        .expect("read lineage.linkml.yaml");
    let mutated_schema = raw_schema
        .replace("class_uri: dcat:Dataset", "class_uri: dcat:CustomDataset")
        .replace(
            "slot_uri: dcat:landingPage",
            "slot_uri: dcat:customLandingPage",
        )
        .replace(
            "slot_uri: prov:generatedAtTime",
            "slot_uri: prov:customGeneratedAtTime",
        )
        .replace(
            "record_set_class: cr:RecordSet",
            "record_set_class: cr:CustomRecordSet",
        );
    assert_ne!(mutated_schema, raw_schema);

    let bundle = bundle_path("so101-pinned");

    let dcat_out = export_metadata_with_schema(&bundle, MetadataFormat::Dcat, &mutated_schema)
        .expect("DCAT export with mutated schema");
    let dcat_triples = parse_turtle(&dcat_out);
    assert!(
        !subjects_of_type(&dcat_triples, "http://www.w3.org/ns/dcat#CustomDataset").is_empty(),
        "DCAT exporter must read Dataset class_uri from LinkML schema"
    );
    assert!(
        dcat_triples
            .iter()
            .any(|t| t.predicate == "http://www.w3.org/ns/dcat#customLandingPage"),
        "DCAT exporter must read source_url slot_uri from LinkML schema"
    );

    let prov_out = export_metadata_with_schema(&bundle, MetadataFormat::Prov, &mutated_schema)
        .expect("PROV-O export with mutated schema");
    let prov_triples = parse_turtle(&prov_out);
    assert!(
        prov_triples
            .iter()
            .any(|t| t.predicate == "http://www.w3.org/ns/prov#customGeneratedAtTime"),
        "PROV-O exporter must read retrieved_at slot_uri from LinkML schema"
    );

    let croissant_out =
        export_metadata_with_schema(&bundle, MetadataFormat::Croissant, &mutated_schema)
            .expect("Croissant export with mutated schema");
    let croissant_doc: Value = serde_json::from_str(&croissant_out).expect("Croissant JSON");
    assert_eq!(
        croissant_doc["recordSet"][0]["@type"], "cr:CustomRecordSet",
        "Croissant exporter must read record_set_class from LinkML schema"
    );
}

#[test]
fn dcat_snapshot_distributions_omit_access_url_unless_base_url_given() {
    let bundle = bundle_path("so101-pinned");

    // 1. Without --base-url, snapshot-level distributions must NOT invent dcat:accessURL.
    let without_base = success(priora(&["export-metadata", "--format", "dcat", &bundle]));
    let triples_without = parse_turtle(&without_base);
    let snap_ds = subjects_of_type(&triples_without, DCAT_DATASET)
        .into_iter()
        .find(|iri| {
            object_literals(&triples_without, iri, DCTERMS_IDENTIFIER)
                .contains(&("so101-pinned", None))
        })
        .expect("snapshot dcat:Dataset");
    for dist in object_iris(&triples_without, snap_ds, DCAT_DISTRIBUTION_PRED) {
        assert!(
            object_iris(&triples_without, dist, DCAT_ACCESS_URL).is_empty(),
            "snapshot distribution {dist} must omit dcat:accessURL without --base-url"
        );
    }

    // 2. With --base-url, snapshot-level distributions emit dcat:accessURL under that base.
    let with_base = success(priora(&[
        "export-metadata",
        "--format",
        "dcat",
        "--base-url",
        "https://cdn.example.org/snapshots/so101-pinned/",
        &bundle,
    ]));
    let triples_with = parse_turtle(&with_base);
    for dist in object_iris(&triples_with, snap_ds, DCAT_DISTRIBUTION_PRED) {
        let table = object_literals(&triples_with, dist, DCTERMS_IDENTIFIER)
            .into_iter()
            .next()
            .expect("distribution identifier")
            .0;
        let expected = format!("https://cdn.example.org/snapshots/so101-pinned/{table}");
        assert!(
            object_iris(&triples_with, dist, DCAT_ACCESS_URL).contains(expected.as_str()),
            "snapshot distribution {dist} missing expected dcat:accessURL {expected}"
        );
    }

    // 3. Empty --base-url is rejected cleanly.
    let empty_base = priora(&[
        "export-metadata",
        "--format",
        "dcat",
        "--base-url=",
        &bundle,
    ]);
    assert_eq!(empty_base.status.code(), Some(2));
}

#[test]
fn prov_extraction_activity_records_min_max_node_retrieved_at_for_edges() {
    let tmp = TempDir::new("prov-activity-times");
    let src_bundle = PathBuf::from(bundle_path("so101-pinned"));
    let dst_bundle = tmp.0.join("bundle");
    fs::create_dir_all(&dst_bundle).expect("bundle dir");
    for name in ["manifest.json", "edges.parquet", "conflicts.parquet"] {
        fs::copy(src_bundle.join(name), dst_bundle.join(name)).expect("copy bundle file");
    }

    // Modify one node's retrieved_at to be earlier so min != max across nodes.
    let mut nodes = read_table(src_bundle.join("nodes.parquet").to_str().unwrap()).expect("nodes");
    for col in &mut nodes[0] {
        if col.0 == "retrieved_at" {
            col.1 = Some("2026-12-01T00:00:00Z".to_owned());
        }
    }
    let node_cols = read_table_column_names(src_bundle.join("nodes.parquet").to_str().unwrap())
        .expect("node columns");
    write_table(
        dst_bundle.join("nodes.parquet").to_str().unwrap(),
        &table_with_production_columns_named("nodes.parquet", &node_cols, &nodes)
            .expect("nodes table"),
    )
    .expect("write modified nodes");

    let prov_out = success(priora(&[
        "export-metadata",
        "--format",
        "prov",
        dst_bundle.to_str().unwrap(),
    ]));
    let triples = parse_turtle(&prov_out);

    let activity_iri = *subjects_of_type(&triples, PROV_ACTIVITY)
        .iter()
        .next()
        .expect("extraction prov:Activity");

    assert!(
        object_literals(&triples, activity_iri, PROV_STARTED_AT_TIME)
            .contains(&("2026-12-01T00:00:00Z", Some(XSD_DATE_TIME))),
        "extraction activity must record min node retrieved_at as prov:startedAtTime"
    );
    assert!(
        object_literals(&triples, activity_iri, PROV_ENDED_AT_TIME)
            .contains(&("2026-12-03T03:59:35Z", Some(XSD_DATE_TIME))),
        "extraction activity must record max node retrieved_at as prov:endedAtTime"
    );

    // Edge entities link to the activity via prov:wasGeneratedBy and do not invent generatedAtTime.
    let edge_entities: Vec<&str> = subjects_of_type(&triples, PROV_ENTITY)
        .into_iter()
        .filter(|iri| iri.contains("/edges/"))
        .collect();
    assert!(!edge_entities.is_empty(), "expected edge entities");
    for edge_iri in edge_entities {
        assert!(
            object_iris(&triples, edge_iri, PROV_WAS_GENERATED_BY).contains(activity_iri),
            "edge {edge_iri} must link to extraction activity via prov:wasGeneratedBy"
        );
        assert!(
            object_literals(&triples, edge_iri, PROV_GENERATED_AT_TIME).is_empty(),
            "edge {edge_iri} must not invent prov:generatedAtTime"
        );
    }
}

#[test]
fn turtle_iris_escape_disallowed_iriref_characters() {
    let tmp = TempDir::new("turtle-iri-escape");
    let src_bundle = PathBuf::from(bundle_path("so101-pinned"));
    let dst_bundle = tmp.0.join("bundle");
    fs::create_dir_all(&dst_bundle).expect("bundle dir");
    fs::copy(
        src_bundle.join("manifest.json"),
        dst_bundle.join("manifest.json"),
    )
    .expect("copy manifest");
    fs::copy(
        src_bundle.join("conflicts.parquet"),
        dst_bundle.join("conflicts.parquet"),
    )
    .expect("copy conflicts");

    // Inject '>' into a Dataset node's source_url and info_json_url, and into matching edge asserting_source values.
    let mut nodes = read_table(src_bundle.join("nodes.parquet").to_str().unwrap()).expect("nodes");
    let mut old_url = None;
    let mut old_info_url = None;
    for row in &mut nodes {
        let is_dataset = row
            .iter()
            .any(|(k, v)| k == "kind" && v.as_deref() == Some("Dataset"));
        if is_dataset {
            for (k, v) in row.iter_mut() {
                if k == "source_url" {
                    old_url = v.clone();
                    *v = Some("https://example.org/datasets/my>dataset".to_owned());
                } else if k == "info_json_url" {
                    old_info_url = v.clone();
                    *v = Some("https://example.org/datasets/my>info.json".to_owned());
                }
            }
            break;
        }
    }
    let old_url = old_url.expect("dataset source_url");
    let old_info_url = old_info_url.expect("dataset info_json_url");
    let mut edges = read_table(src_bundle.join("edges.parquet").to_str().unwrap()).expect("edges");
    for row in &mut edges {
        for (k, v) in row.iter_mut() {
            if k == "asserting_source" && v.as_deref() == Some(old_url.as_str()) {
                *v = Some("https://example.org/datasets/my>dataset".to_owned());
            } else if k == "asserting_source" && v.as_deref() == Some(old_info_url.as_str()) {
                *v = Some("https://example.org/datasets/my>info.json".to_owned());
            }
        }
    }

    let node_cols = read_table_column_names(src_bundle.join("nodes.parquet").to_str().unwrap())
        .expect("node columns");
    let edge_cols = read_table_column_names(src_bundle.join("edges.parquet").to_str().unwrap())
        .expect("edge columns");
    write_table(
        dst_bundle.join("nodes.parquet").to_str().unwrap(),
        &table_with_production_columns_named("nodes.parquet", &node_cols, &nodes)
            .expect("nodes table"),
    )
    .expect("write nodes");
    write_table(
        dst_bundle.join("edges.parquet").to_str().unwrap(),
        &table_with_production_columns_named("edges.parquet", &edge_cols, &edges)
            .expect("edges table"),
    )
    .expect("write edges");

    let dcat_out = success(priora(&[
        "export-metadata",
        "--format",
        "dcat",
        dst_bundle.to_str().unwrap(),
    ]));
    let dcat_triples = parse_turtle(&dcat_out);
    assert!(
        dcat_triples.iter().any(|t| {
            matches!(&t.object, RdfObject::Iri(iri) if iri == "https://example.org/datasets/my%3Edataset")
        }),
        "DCAT output must percent-encode '>' in source_url"
    );

    let prov_out = success(priora(&[
        "export-metadata",
        "--format",
        "prov",
        dst_bundle.to_str().unwrap(),
    ]));
    let prov_triples = parse_turtle(&prov_out);
    assert!(
        prov_triples.iter().any(|t| {
            matches!(&t.object, RdfObject::Iri(iri) if iri == "https://example.org/datasets/my%3Edataset")
        }),
        "PROV output must percent-encode '>' in source_url / asserting_source / used list"
    );
}

#[test]
fn prov_software_agent_uses_schema_software_version_from_linkml() {
    let bundle = bundle_path("so101-pinned");
    let prov_out = success(priora(&["export-metadata", "--format", "prov", &bundle]));
    let triples = parse_turtle(&prov_out);

    let agent_iri = *subjects_of_type(&triples, PROV_SOFTWARE_AGENT)
        .iter()
        .next()
        .expect("prov:SoftwareAgent");
    assert!(
        object_literals(&triples, agent_iri, SCHEMA_SOFTWARE_VERSION)
            .contains(&(env!("CARGO_PKG_VERSION"), None)),
        "SoftwareAgent must carry tool version via schema:softwareVersion"
    );
    assert!(
        object_literals(&triples, agent_iri, PROV_VALUE).is_empty(),
        "SoftwareAgent must not emit prov:value"
    );

    // Mutate software_version_slot in LinkML schema and verify exporter follows it.
    let raw_schema = fs::read_to_string(format!("{MANIFEST}/ontology/lineage.linkml.yaml"))
        .expect("read lineage.linkml.yaml");
    let mutated_schema = raw_schema.replace(
        "software_version_slot: sc:softwareVersion",
        "software_version_slot: sc:customSoftwareVersion",
    );
    assert_ne!(mutated_schema, raw_schema);
    let mutated_out = export_metadata_with_schema(&bundle, MetadataFormat::Prov, &mutated_schema)
        .expect("PROV export with mutated schema");
    let mutated_triples = parse_turtle(&mutated_out);
    assert!(
        mutated_triples
            .iter()
            .any(|t| t.predicate == "https://schema.org/customSoftwareVersion"),
        "PROV exporter must read software_version_slot from LinkML schema"
    );
}
