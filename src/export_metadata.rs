//! Deterministic offline exporters for W3C DCAT, MLCommons Croissant JSON-LD, and W3C PROV-O.
//!
//! All ontology class and property mappings are read from `ontology/lineage.linkml.yaml`
//! through `LinkmlMetadataMapping` rather than hard-coded here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use parquet::basic::Type as PhysicalType;
use parquet::file::reader::{FileReader, SerializedFileReader};
use serde_json::{Map, Value};

use crate::bundle::{load_bundle, Bundle, TABLES};
use crate::embedded::guard_output_not_committed_fixtures;
use crate::metadata_mapping::LinkmlMetadataMapping;
use crate::parquet::TableRow;
use crate::sha256::hex_digest;
use crate::skipped::SKIPPED_FILE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataFormat {
    Dcat,
    Croissant,
    Prov,
    DataPackage,
}

impl MetadataFormat {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "dcat" => Ok(Self::Dcat),
            "croissant" => Ok(Self::Croissant),
            "prov" => Ok(Self::Prov),
            "datapackage" => Ok(Self::DataPackage),
            _ => Err(format!(
                "error: unknown export-metadata --format '{value}'; allowed values are 'dcat', 'croissant', 'prov', and 'datapackage'\n"
            )),
        }
    }
}

/// Export metadata for a bundle directory using the committed `ontology/lineage.linkml.yaml`.
pub fn export_metadata(
    bundle_dir: &str,
    format: MetadataFormat,
    out_path: Option<&str>,
    base_url: Option<&str>,
) -> Result<String, String> {
    let mapping = LinkmlMetadataMapping::load_committed()?;
    let rendered =
        export_metadata_with_mapping_and_base_url(bundle_dir, format, &mapping, base_url)?;
    if let Some(target) = out_path {
        guard_output_not_committed_fixtures(target, "export-metadata")?;
        if let Some(parent) = Path::new(target).parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|err| {
                    format!("error: cannot create parent directory for '{target}': {err}")
                })?;
            }
        }
        fs::write(target, rendered.as_bytes())
            .map_err(|err| format!("error: cannot write metadata file '{target}': {err}"))?;
        return Ok(format!("Wrote {target}\n"));
    }
    Ok(rendered)
}

/// Export metadata for a bundle directory using an arbitrary LinkML YAML schema string.
pub fn export_metadata_with_schema(
    bundle_dir: &str,
    format: MetadataFormat,
    linkml_yaml: &str,
) -> Result<String, String> {
    export_metadata_with_schema_and_base_url(bundle_dir, format, linkml_yaml, None)
}

/// Export metadata for a bundle directory using an arbitrary LinkML YAML schema string
/// and an optional snapshot-level distribution base URL.
pub fn export_metadata_with_schema_and_base_url(
    bundle_dir: &str,
    format: MetadataFormat,
    linkml_yaml: &str,
    base_url: Option<&str>,
) -> Result<String, String> {
    let mapping = LinkmlMetadataMapping::parse_yaml(linkml_yaml)?;
    export_metadata_with_mapping_and_base_url(bundle_dir, format, &mapping, base_url)
}

/// Export metadata for a bundle directory using a parsed `LinkmlMetadataMapping`.
pub fn export_metadata_with_mapping(
    bundle_dir: &str,
    format: MetadataFormat,
    mapping: &LinkmlMetadataMapping,
) -> Result<String, String> {
    export_metadata_with_mapping_and_base_url(bundle_dir, format, mapping, None)
}

/// Export metadata for a bundle directory using a parsed `LinkmlMetadataMapping`
/// and an optional snapshot-level distribution base URL.
pub fn export_metadata_with_mapping_and_base_url(
    bundle_dir: &str,
    format: MetadataFormat,
    mapping: &LinkmlMetadataMapping,
    base_url: Option<&str>,
) -> Result<String, String> {
    let validated_base_url = match base_url {
        Some(raw) => {
            let trimmed = raw.trim().trim_end_matches('/');
            if trimmed.is_empty() {
                return Err("error: '--base-url' must not be empty".to_owned());
            }
            Some(trimmed)
        }
        None => None,
    };
    let bundle = load_bundle(bundle_dir)?;
    let dir = Path::new(bundle_dir);
    match format {
        MetadataFormat::Dcat => export_dcat(&bundle, dir, mapping, validated_base_url),
        MetadataFormat::Croissant => export_croissant(&bundle, dir, mapping),
        MetadataFormat::Prov => export_prov(&bundle, mapping, env!("CARGO_PKG_VERSION")),
        MetadataFormat::DataPackage => {
            crate::datapackage::export_datapackage(&bundle, dir, validated_base_url)
        }
    }
}

fn export_dcat(
    bundle: &Bundle,
    bundle_dir: &Path,
    mapping: &LinkmlMetadataMapping,
    base_url: Option<&str>,
) -> Result<String, String> {
    let mut out = String::new();
    write_turtle_prefixes(&mut out, &mapping.prefixes);

    let snap_iri = snapshot_iri(mapping, &bundle.snapshot_id);
    let catalog_iri = format!("{snap_iri}#catalog");
    let dcat = &mapping.dcat;

    let mut datasets: Vec<&TableRow> = bundle
        .nodes
        .iter()
        .filter(|row| cell(row, "kind") == Some("Dataset"))
        .collect();
    datasets.sort_by_key(|row| cell(row, "id").unwrap_or(""));

    let tables = present_parquet_tables(bundle_dir);

    // Snapshot-level dcat:Catalog
    writeln!(
        out,
        "{} a {} ;",
        turtle_iri(&catalog_iri),
        dcat.catalog_class
    )
    .unwrap();
    writeln!(
        out,
        "    {} {} ;",
        dcat.identifier_slot,
        turtle_literal(&bundle.snapshot_id)
    )
    .unwrap();
    write!(
        out,
        "    {} {}",
        dcat.catalog_dataset_slot,
        turtle_iri(&snap_iri)
    )
    .unwrap();
    for ds in &datasets {
        if let Some(id) = cell(ds, "id") {
            let ds_iri = dataset_iri(&snap_iri, id);
            write!(out, ",\n        {}", turtle_iri(&ds_iri)).unwrap();
        }
    }
    writeln!(out, " .\n").unwrap();

    // Snapshot as a whole (dcat:Dataset) with its Parquet table distributions
    writeln!(out, "{} a {} ;", turtle_iri(&snap_iri), dcat.dataset_class).unwrap();
    write!(
        out,
        "    {} {}",
        dcat.identifier_slot,
        turtle_literal(&bundle.snapshot_id)
    )
    .unwrap();
    if !tables.is_empty() {
        writeln!(out, " ;").unwrap();
        write!(out, "    {} ", dcat.dataset_distribution_slot).unwrap();
        for (idx, table) in tables.iter().enumerate() {
            let dist_iri = format!("{snap_iri}/distributions/{table}");
            if idx > 0 {
                write!(out, ",\n        ").unwrap();
            }
            write!(out, "{}", turtle_iri(&dist_iri)).unwrap();
        }
    }
    writeln!(out, " .\n").unwrap();

    for table in &tables {
        let dist_iri = format!("{snap_iri}/distributions/{table}");
        writeln!(
            out,
            "{} a {} ;",
            turtle_iri(&dist_iri),
            dcat.distribution_class
        )
        .unwrap();
        writeln!(
            out,
            "    {} {} ;",
            dcat.identifier_slot,
            turtle_literal(table)
        )
        .unwrap();
        if let Some(base) = base_url {
            let access_url = format!("{base}/{table}");
            writeln!(
                out,
                "    {} {} ;",
                dcat.media_type_slot,
                turtle_literal("application/vnd.apache.parquet")
            )
            .unwrap();
            writeln!(
                out,
                "    {} {} .\n",
                dcat.access_url_slot,
                turtle_iri(&access_url)
            )
            .unwrap();
        } else {
            writeln!(
                out,
                "    {} {} .\n",
                dcat.media_type_slot,
                turtle_literal("application/vnd.apache.parquet")
            )
            .unwrap();
        }
    }

    // Each Dataset node in the snapshot
    for ds in &datasets {
        let Some(id) = cell(ds, "id") else {
            continue;
        };
        let ds_iri = dataset_iri(&snap_iri, id);
        let label = cell(ds, "label");
        let source_url = cell(ds, "source_url");
        let license = cell(ds, "license");
        let retrieved_at = cell(ds, "retrieved_at");
        let info_json_url = cell(ds, "info_json_url");
        let tasks_parquet_url = cell(ds, "tasks_parquet_url");

        let mut dists: Vec<(String, &str, Option<&str>, Option<&str>)> = Vec::new();
        if let Some(url) = info_json_url {
            dists.push((
                format!("{ds_iri}#distribution-info-json"),
                url,
                None,
                Some("application/json"),
            ));
        }
        if let Some(url) = tasks_parquet_url {
            dists.push((
                format!("{ds_iri}#distribution-tasks-parquet"),
                url,
                Some(url),
                Some("application/vnd.apache.parquet"),
            ));
        }
        if dists.is_empty() {
            if let Some(url) = source_url {
                dists.push((format!("{ds_iri}#distribution-source"), url, None, None));
            }
        }

        let mut predicates: Vec<String> = Vec::new();
        predicates.push(format!("{} {}", dcat.identifier_slot, turtle_literal(id)));
        if let Some(label) = label {
            predicates.push(format!("{} {}", dcat.title_slot, turtle_literal(label)));
        }
        if let Some(url) = source_url {
            predicates.push(format!("{} {}", dcat.landing_page_slot, turtle_iri(url)));
        }
        if let Some(lic) = license {
            predicates.push(format!("{} {}", dcat.license_slot, turtle_literal(lic)));
        }
        if let Some(ts) = retrieved_at {
            predicates.push(format!(
                "{} {}^^xsd:dateTime",
                dcat.issued_slot,
                turtle_literal(ts)
            ));
        }
        for (dist_iri, _, _, _) in &dists {
            predicates.push(format!(
                "{} {}",
                dcat.dataset_distribution_slot,
                turtle_iri(dist_iri)
            ));
        }

        writeln!(out, "{} a {} ;", turtle_iri(&ds_iri), dcat.dataset_class).unwrap();
        for (idx, pred) in predicates.iter().enumerate() {
            let sep = if idx + 1 == predicates.len() {
                " ."
            } else {
                " ;"
            };
            writeln!(out, "    {pred}{sep}").unwrap();
        }
        writeln!(out).unwrap();

        for (dist_iri, access_url, download_url, media_type) in &dists {
            let mut dist_preds = vec![format!(
                "{} {}",
                dcat.access_url_slot,
                turtle_iri(access_url)
            )];
            if let Some(dl) = download_url {
                dist_preds.push(format!("{} {}", dcat.download_url_slot, turtle_iri(dl)));
            }
            if let Some(mt) = media_type {
                dist_preds.push(format!("{} {}", dcat.media_type_slot, turtle_literal(mt)));
            }
            if let Some(lic) = license {
                dist_preds.push(format!("{} {}", dcat.license_slot, turtle_literal(lic)));
            }
            writeln!(
                out,
                "{} a {} ;",
                turtle_iri(dist_iri),
                dcat.distribution_class
            )
            .unwrap();
            for (idx, pred) in dist_preds.iter().enumerate() {
                let sep = if idx + 1 == dist_preds.len() {
                    " ."
                } else {
                    " ;"
                };
                writeln!(out, "    {pred}{sep}").unwrap();
            }
            writeln!(out).unwrap();
        }
    }

    Ok(out)
}

fn export_croissant(
    bundle: &Bundle,
    bundle_dir: &Path,
    mapping: &LinkmlMetadataMapping,
) -> Result<String, String> {
    let cr = &mapping.croissant;
    let sc_ns = mapping
        .prefixes
        .get("sc")
        .ok_or_else(|| "error: LinkML schema prefixes missing 'sc'".to_owned())?;
    let cr_ns = mapping
        .prefixes
        .get("cr")
        .ok_or_else(|| "error: LinkML schema prefixes missing 'cr'".to_owned())?;
    let dct_ns = mapping
        .prefixes
        .get("dcterms")
        .ok_or_else(|| "error: LinkML schema prefixes missing 'dcterms'".to_owned())?;

    let mut context = Map::new();
    context.insert("@language".to_owned(), Value::String("en".to_owned()));
    context.insert("@vocab".to_owned(), Value::String(sc_ns.clone()));
    context.insert("citeAs".to_owned(), Value::String("cr:citeAs".to_owned()));
    context.insert("column".to_owned(), Value::String("cr:column".to_owned()));
    context.insert(
        "conformsTo".to_owned(),
        Value::String("dct:conformsTo".to_owned()),
    );
    context.insert("cr".to_owned(), Value::String(cr_ns.clone()));
    context.insert(
        "data".to_owned(),
        serde_json::json!({ "@id": "cr:data", "@type": "@json" }),
    );
    context.insert(
        "dataType".to_owned(),
        serde_json::json!({ "@id": "cr:dataType", "@type": "@vocab" }),
    );
    context.insert("dct".to_owned(), Value::String(dct_ns.clone()));
    context.insert(
        "examples".to_owned(),
        serde_json::json!({ "@id": "cr:examples", "@type": "@json" }),
    );
    context.insert("extract".to_owned(), Value::String("cr:extract".to_owned()));
    context.insert("field".to_owned(), Value::String("cr:field".to_owned()));
    context.insert(
        "fileObject".to_owned(),
        Value::String("cr:fileObject".to_owned()),
    );
    context.insert(
        "fileProperty".to_owned(),
        Value::String("cr:fileProperty".to_owned()),
    );
    context.insert("fileSet".to_owned(), Value::String("cr:fileSet".to_owned()));
    context.insert("format".to_owned(), Value::String("cr:format".to_owned()));
    context.insert(
        "includes".to_owned(),
        Value::String("cr:includes".to_owned()),
    );
    context.insert(
        "isLiveDataset".to_owned(),
        Value::String("cr:isLiveDataset".to_owned()),
    );
    context.insert(
        "jsonPath".to_owned(),
        Value::String("cr:jsonPath".to_owned()),
    );
    context.insert("key".to_owned(), Value::String("cr:key".to_owned()));
    context.insert("md5".to_owned(), Value::String("cr:md5".to_owned()));
    context.insert(
        "parentField".to_owned(),
        Value::String("cr:parentField".to_owned()),
    );
    context.insert("path".to_owned(), Value::String("cr:path".to_owned()));
    context.insert(
        "recordSet".to_owned(),
        Value::String("cr:recordSet".to_owned()),
    );
    context.insert(
        "references".to_owned(),
        Value::String("cr:references".to_owned()),
    );
    context.insert("regex".to_owned(), Value::String("cr:regex".to_owned()));
    context.insert(
        "repeated".to_owned(),
        Value::String("cr:repeated".to_owned()),
    );
    context.insert("replace".to_owned(), Value::String("cr:replace".to_owned()));
    context.insert("sc".to_owned(), Value::String(sc_ns.clone()));
    context.insert(
        "separator".to_owned(),
        Value::String("cr:separator".to_owned()),
    );
    context.insert("source".to_owned(), Value::String("cr:source".to_owned()));
    context.insert(
        "subField".to_owned(),
        Value::String("cr:subField".to_owned()),
    );
    context.insert(
        "transform".to_owned(),
        Value::String("cr:transform".to_owned()),
    );

    let tables = present_parquet_tables(bundle_dir);
    let mut distribution = Vec::new();
    let mut record_sets = Vec::new();

    for table in &tables {
        let path = bundle_dir.join(table);
        let bytes = fs::read(&path)
            .map_err(|err| format!("error: cannot read parquet '{}': {err}", path.display()))?;
        let digest = hex_digest(&bytes);
        let columns = parquet_columns(&path)?;

        let mut file_obj = Map::new();
        file_obj.insert(
            "@type".to_owned(),
            Value::String(cr.file_object_class.clone()),
        );
        file_obj.insert("@id".to_owned(), Value::String((*table).to_owned()));
        file_obj.insert("name".to_owned(), Value::String((*table).to_owned()));
        file_obj.insert("contentUrl".to_owned(), Value::String((*table).to_owned()));
        file_obj.insert(
            "encodingFormat".to_owned(),
            Value::String("application/vnd.apache.parquet".to_owned()),
        );
        file_obj.insert("sha256".to_owned(), Value::String(digest));
        distribution.push(Value::Object(file_obj));

        let stem = table.strip_suffix(".parquet").unwrap_or(table);
        let mut fields = Vec::new();
        for (col_name, physical_fallback) in columns {
            let data_type = mapping.croissant_data_type(&col_name, physical_fallback)?;
            let mut field = Map::new();
            field.insert("@type".to_owned(), Value::String(cr.field_class.clone()));
            field.insert(
                "@id".to_owned(),
                Value::String(format!("{stem}/{col_name}")),
            );
            field.insert("name".to_owned(), Value::String(col_name.clone()));
            field.insert("dataType".to_owned(), Value::String(data_type));
            field.insert(
                "source".to_owned(),
                serde_json::json!({
                    "fileObject": { "@id": table },
                    "extract": { "column": col_name }
                }),
            );
            fields.push(Value::Object(field));
        }

        let mut rs = Map::new();
        rs.insert(
            "@type".to_owned(),
            Value::String(cr.record_set_class.clone()),
        );
        rs.insert("@id".to_owned(), Value::String(stem.to_owned()));
        rs.insert("name".to_owned(), Value::String(stem.to_owned()));
        rs.insert(
            "description".to_owned(),
            Value::String(format!("Parquet table {table}")),
        );
        rs.insert("field".to_owned(), Value::Array(fields));
        record_sets.push(Value::Object(rs));
    }

    let mut root = Map::new();
    root.insert("@context".to_owned(), Value::Object(context));
    root.insert("@type".to_owned(), Value::String(cr.dataset_class.clone()));
    root.insert(
        "conformsTo".to_owned(),
        Value::String(cr.conforms_to.clone()),
    );
    root.insert("name".to_owned(), Value::String(bundle.snapshot_id.clone()));
    root.insert(
        "description".to_owned(),
        Value::String(format!(
            "Priora lineage snapshot {} Parquet tables",
            bundle.snapshot_id
        )),
    );
    root.insert("distribution".to_owned(), Value::Array(distribution));
    root.insert("recordSet".to_owned(), Value::Array(record_sets));

    let mut rendered = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|err| format!("error: cannot serialize Croissant JSON-LD: {err}"))?;
    rendered.push('\n');
    Ok(rendered)
}

fn export_prov(
    bundle: &Bundle,
    mapping: &LinkmlMetadataMapping,
    tool_version: &str,
) -> Result<String, String> {
    let mut out = String::new();
    write_turtle_prefixes(&mut out, &mapping.prefixes);

    let prov = &mapping.prov;
    let base = mapping.schema_id.trim_end_matches('/');
    let snap_iri = snapshot_iri(mapping, &bundle.snapshot_id);
    let activity_iri = format!("{snap_iri}#extraction");
    let tool_iri = format!("{base}/tools/priora/{}", percent_encode(tool_version));

    // Collect every distinct source URL referenced by nodes and edges.
    let mut used_urls: BTreeSet<&str> = BTreeSet::new();
    for node in &bundle.nodes {
        for col in ["source_url", "info_json_url", "tasks_parquet_url"] {
            if let Some(url) = cell(node, col) {
                if !url.is_empty() {
                    used_urls.insert(url);
                }
            }
        }
    }
    for edge in &bundle.edges {
        if let Some(url) = cell(edge, "asserting_source") {
            if !url.is_empty() {
                used_urls.insert(url);
            }
        }
    }

    // Min/max node retrieved_at timestamps already present in the snapshot
    let mut min_retrieved_at: Option<&str> = None;
    let mut max_retrieved_at: Option<&str> = None;
    for node in &bundle.nodes {
        if let Some(ts) = cell(node, "retrieved_at").filter(|s| !s.is_empty()) {
            min_retrieved_at = Some(match min_retrieved_at {
                Some(cur) if cur <= ts => cur,
                _ => ts,
            });
            max_retrieved_at = Some(match max_retrieved_at {
                Some(cur) if cur >= ts => cur,
                _ => ts,
            });
        }
    }

    // Tool software agent
    writeln!(
        out,
        "{} a {} ;",
        turtle_iri(&tool_iri),
        prov.software_agent_class
    )
    .unwrap();
    writeln!(
        out,
        "    {} {} ;",
        prov.identifier_slot,
        turtle_literal("priora")
    )
    .unwrap();
    writeln!(
        out,
        "    {} {} ;",
        prov.label_slot,
        turtle_literal(&format!("priora {tool_version}"))
    )
    .unwrap();
    writeln!(
        out,
        "    {} {} .\n",
        prov.software_version_slot,
        turtle_literal(tool_version)
    )
    .unwrap();

    // Extraction activity
    writeln!(
        out,
        "{} a {} ;",
        turtle_iri(&activity_iri),
        prov.activity_class
    )
    .unwrap();
    writeln!(
        out,
        "    {} {} ;",
        prov.identifier_slot,
        turtle_literal(&bundle.snapshot_id)
    )
    .unwrap();
    if let (Some(started), Some(ended)) = (min_retrieved_at, max_retrieved_at) {
        writeln!(
            out,
            "    {} {}^^xsd:dateTime ;",
            prov.started_at_time_slot,
            turtle_literal(started)
        )
        .unwrap();
        writeln!(
            out,
            "    {} {}^^xsd:dateTime ;",
            prov.ended_at_time_slot,
            turtle_literal(ended)
        )
        .unwrap();
    }
    write!(
        out,
        "    {} {}",
        prov.was_associated_with_slot,
        turtle_iri(&tool_iri)
    )
    .unwrap();
    if !used_urls.is_empty() {
        writeln!(out, " ;").unwrap();
        write!(out, "    {} ", prov.used_slot).unwrap();
        for (idx, url) in used_urls.iter().enumerate() {
            if idx > 0 {
                write!(out, ",\n        ").unwrap();
            }
            write!(out, "{}", turtle_iri(url)).unwrap();
        }
    }
    writeln!(out, " .\n").unwrap();

    // Snapshot entity
    writeln!(out, "{} a {} ;", turtle_iri(&snap_iri), prov.entity_class).unwrap();
    writeln!(
        out,
        "    {} {} ;",
        prov.identifier_slot,
        turtle_literal(&bundle.snapshot_id)
    )
    .unwrap();
    writeln!(
        out,
        "    {} {} .\n",
        prov.was_generated_by_slot,
        turtle_iri(&activity_iri)
    )
    .unwrap();

    // Source entities
    for url in &used_urls {
        writeln!(out, "{} a {} .", turtle_iri(url), prov.entity_class).unwrap();
    }
    if !used_urls.is_empty() {
        writeln!(out).unwrap();
    }

    // Node entities (sorted by id)
    let mut nodes: Vec<&TableRow> = bundle.nodes.iter().collect();
    nodes.sort_by_key(|row| cell(row, "id").unwrap_or(""));
    for node in nodes {
        let Some(id) = cell(node, "id") else {
            continue;
        };
        let kind = cell(node, "kind").unwrap_or("Entity");
        let entity_class = mapping.prov_entity_class_for(kind);
        let n_iri = node_iri(&snap_iri, id);

        let mut preds = vec![
            format!("{} {}", prov.identifier_slot, turtle_literal(id)),
            format!(
                "{} {}",
                prov.was_generated_by_slot,
                turtle_iri(&activity_iri)
            ),
        ];
        if let Some(label) = cell(node, "label") {
            preds.push(format!("{} {}", prov.label_slot, turtle_literal(label)));
        }
        if let Some(url) = cell(node, "source_url") {
            preds.push(format!(
                "{} {}",
                prov.was_derived_from_slot,
                turtle_iri(url)
            ));
        }
        if let Some(ts) = cell(node, "retrieved_at") {
            preds.push(format!(
                "{} {}^^xsd:dateTime",
                prov.generated_at_time_slot,
                turtle_literal(ts)
            ));
        }
        if let Some(url) = cell(node, "info_json_url") {
            preds.push(format!(
                "{} {}",
                prov.had_primary_source_slot,
                turtle_iri(url)
            ));
        }
        if let Some(url) = cell(node, "tasks_parquet_url") {
            preds.push(format!(
                "{} {}",
                prov.had_primary_source_slot,
                turtle_iri(url)
            ));
        }

        writeln!(
            out,
            "{} a {entity_class}, priora:{kind} ;",
            turtle_iri(&n_iri)
        )
        .unwrap();
        for (idx, pred) in preds.iter().enumerate() {
            let sep = if idx + 1 == preds.len() { " ." } else { " ;" };
            writeln!(out, "    {pred}{sep}").unwrap();
        }
        writeln!(out).unwrap();
    }

    // Edge entities (sorted deterministically)
    let mut edges: Vec<(&str, &str, &str, &str)> = bundle
        .edges
        .iter()
        .filter_map(|row| {
            Some((
                cell(row, "from")?,
                cell(row, "relation")?,
                cell(row, "to")?,
                cell(row, "asserting_source")?,
            ))
        })
        .collect();
    edges.sort();

    for (from, relation, to, asserting_source) in edges {
        let key = format!("{from}\0{relation}\0{to}\0{asserting_source}");
        let edge_hash = &hex_digest(key.as_bytes())[..16];
        let e_iri = format!("{snap_iri}/edges/{edge_hash}");
        let from_iri = node_iri(&snap_iri, from);
        let to_iri = node_iri(&snap_iri, to);

        writeln!(out, "{} a {} ;", turtle_iri(&e_iri), prov.entity_class).unwrap();
        writeln!(
            out,
            "    {} {} ;",
            prov.identifier_slot,
            turtle_literal(&format!("{from} -{relation}-> {to}"))
        )
        .unwrap();
        writeln!(
            out,
            "    {} {} ;",
            prov.was_generated_by_slot,
            turtle_iri(&activity_iri)
        )
        .unwrap();
        writeln!(
            out,
            "    {} {},\n        {},\n        {} .\n",
            prov.was_derived_from_slot,
            turtle_iri(asserting_source),
            turtle_iri(&from_iri),
            turtle_iri(&to_iri)
        )
        .unwrap();

        if let Some(rel_uri) = mapping.slot_uri(relation) {
            writeln!(
                out,
                "{} {rel_uri} {} .\n",
                turtle_iri(&from_iri),
                turtle_iri(&to_iri)
            )
            .unwrap();
        }
    }

    Ok(out)
}

/// Offline structural and Parquet-schema validator for MLCommons Croissant 1.0 JSON-LD.
/// Makes no network calls and requires an inline JSON-LD `@context` object.
pub fn validate_croissant_offline(croissant_json: &str, bundle_dir: &Path) -> Result<(), String> {
    let doc: Value = serde_json::from_str(croissant_json)
        .map_err(|err| format!("Croissant JSON parse error: {err}"))?;
    let root = doc
        .as_object()
        .ok_or_else(|| "Croissant document must be a JSON object".to_owned())?;

    // 1. Offline @context must be an inline object (never a remote URL string).
    let ctx = root
        .get("@context")
        .and_then(Value::as_object)
        .ok_or_else(|| "Croissant @context must be an inline JSON object (offline)".to_owned())?;
    for required_ctx_key in [
        "@vocab",
        "cr",
        "sc",
        "dct",
        "conformsTo",
        "recordSet",
        "field",
        "fileObject",
        "source",
        "extract",
        "column",
        "dataType",
    ] {
        if !ctx.contains_key(required_ctx_key) {
            return Err(format!(
                "Croissant @context is missing required key '{required_ctx_key}'"
            ));
        }
    }

    // 2. Dataset-level required metadata.
    let ds_type = root
        .get("@type")
        .and_then(Value::as_str)
        .ok_or_else(|| "Croissant root missing @type".to_owned())?;
    if ds_type != "sc:Dataset" && ds_type != "https://schema.org/Dataset" {
        return Err(format!(
            "Croissant root @type must be sc:Dataset, got '{ds_type}'"
        ));
    }
    let conforms_to = root
        .get("conformsTo")
        .and_then(Value::as_str)
        .ok_or_else(|| "Croissant root missing conformsTo".to_owned())?;
    if conforms_to != "http://mlcommons.org/croissant/1.0" {
        return Err(format!(
            "Croissant conformsTo must be 'http://mlcommons.org/croissant/1.0', got '{conforms_to}'"
        ));
    }
    let name = root
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Croissant root missing non-empty name".to_owned())?;
    let _ = name;

    // 3. Distribution (cr:FileObject) validation against actual Parquet files on disk.
    let dists = root
        .get("distribution")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "Croissant distribution must be a non-empty array".to_owned())?;

    let mut file_columns: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for dist in dists {
        let obj = dist
            .as_object()
            .ok_or_else(|| "Croissant distribution entry must be an object".to_owned())?;
        let ty = obj.get("@type").and_then(Value::as_str).unwrap_or("");
        if ty != "cr:FileObject" {
            return Err(format!(
                "Croissant distribution @type must be 'cr:FileObject', got '{ty}'"
            ));
        }
        let id = obj
            .get("@id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Croissant FileObject missing @id".to_owned())?;
        let content_url = obj
            .get("contentUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Croissant FileObject '{id}' missing contentUrl"))?;
        let encoding = obj
            .get("encodingFormat")
            .and_then(Value::as_str)
            .unwrap_or("");
        if encoding != "application/vnd.apache.parquet" {
            return Err(format!(
                "Croissant FileObject '{id}' encodingFormat must be 'application/vnd.apache.parquet', got '{encoding}'"
            ));
        }
        let expected_sha = obj
            .get("sha256")
            .and_then(Value::as_str)
            .filter(|s| s.len() == 64)
            .ok_or_else(|| format!("Croissant FileObject '{id}' missing 64-hex sha256"))?;

        let file_path = bundle_dir.join(content_url);
        let bytes = fs::read(&file_path).map_err(|err| {
            format!(
                "Croissant FileObject '{id}' references unreadable file '{}': {err}",
                file_path.display()
            )
        })?;
        let actual_sha = hex_digest(&bytes);
        if actual_sha != expected_sha {
            return Err(format!(
                "Croissant FileObject '{id}' sha256 mismatch: expected {expected_sha}, actual {actual_sha}"
            ));
        }
        let cols: BTreeSet<String> = parquet_columns(&file_path)?
            .into_iter()
            .map(|(col, _)| col)
            .collect();
        if file_columns.insert(id.to_owned(), cols).is_some() {
            return Err(format!("duplicate Croissant FileObject @id '{id}'"));
        }
    }

    // 4. RecordSet & Field validation against Parquet schemas.
    let allowed_types: BTreeSet<&str> = [
        "sc:Text",
        "sc:URL",
        "sc:DateTime",
        "sc:Integer",
        "sc:Float",
        "sc:Boolean",
        "sc:Date",
    ]
    .into_iter()
    .collect();

    let record_sets = root
        .get("recordSet")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "Croissant recordSet must be a non-empty array".to_owned())?;

    let mut seen_rs_ids = BTreeSet::new();
    let mut covered_columns: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for rs in record_sets {
        let rs_obj = rs
            .as_object()
            .ok_or_else(|| "Croissant recordSet entry must be an object".to_owned())?;
        let rs_type = rs_obj.get("@type").and_then(Value::as_str).unwrap_or("");
        if rs_type != "cr:RecordSet" {
            return Err(format!(
                "Croissant recordSet @type must be 'cr:RecordSet', got '{rs_type}'"
            ));
        }
        let rs_id = rs_obj
            .get("@id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Croissant RecordSet missing @id".to_owned())?;
        if !seen_rs_ids.insert(rs_id.to_owned()) {
            return Err(format!("duplicate Croissant RecordSet @id '{rs_id}'"));
        }
        let fields = rs_obj
            .get("field")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                format!("Croissant RecordSet '{rs_id}' missing non-empty field array")
            })?;

        let mut seen_field_ids = BTreeSet::new();
        for field in fields {
            let f_obj = field
                .as_object()
                .ok_or_else(|| format!("Croissant field in '{rs_id}' must be an object"))?;
            let f_type = f_obj.get("@type").and_then(Value::as_str).unwrap_or("");
            if f_type != "cr:Field" {
                return Err(format!(
                    "Croissant field @type must be 'cr:Field', got '{f_type}'"
                ));
            }
            let f_id = f_obj
                .get("@id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("Croissant field in '{rs_id}' missing @id"))?;
            if !seen_field_ids.insert(f_id.to_owned()) {
                return Err(format!("duplicate Croissant Field @id '{f_id}'"));
            }
            let dt = f_obj.get("dataType").and_then(Value::as_str).unwrap_or("");
            if !allowed_types.contains(dt) {
                return Err(format!(
                    "Croissant Field '{f_id}' has unsupported dataType '{dt}'"
                ));
            }
            let source = f_obj
                .get("source")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("Croissant Field '{f_id}' missing source object"))?;
            let file_id = source
                .get("fileObject")
                .and_then(|v| v.get("@id"))
                .and_then(Value::as_str)
                .ok_or_else(|| format!("Croissant Field '{f_id}' missing source.fileObject.@id"))?;
            let col = source
                .get("extract")
                .and_then(|v| v.get("column"))
                .and_then(Value::as_str)
                .ok_or_else(|| format!("Croissant Field '{f_id}' missing source.extract.column"))?;
            let valid_cols = file_columns.get(file_id).ok_or_else(|| {
                format!("Croissant Field '{f_id}' references unknown FileObject '{file_id}'")
            })?;
            if !valid_cols.contains(col) {
                return Err(format!(
                    "Croissant Field '{f_id}' references missing column '{col}' in '{file_id}'"
                ));
            }
            covered_columns
                .entry(file_id.to_owned())
                .or_default()
                .insert(col.to_owned());
        }
    }

    for (file_id, expected_cols) in &file_columns {
        let actual_cols = covered_columns.get(file_id).cloned().unwrap_or_default();
        if actual_cols != *expected_cols {
            return Err(format!(
                "Croissant RecordSets do not cover all columns of '{file_id}': expected {expected_cols:?}, got {actual_cols:?}"
            ));
        }
    }

    Ok(())
}

fn present_parquet_tables(bundle_dir: &Path) -> Vec<&'static str> {
    let mut tables: Vec<&'static str> = TABLES
        .iter()
        .copied()
        .filter(|name| bundle_dir.join(name).is_file())
        .collect();
    if bundle_dir.join(SKIPPED_FILE).is_file() {
        tables.push(SKIPPED_FILE);
    }
    tables
}

fn parquet_columns(path: &Path) -> Result<Vec<(String, &'static str)>, String> {
    let file = fs::File::open(path)
        .map_err(|err| format!("error: cannot open parquet '{}': {err}", path.display()))?;
    let reader = SerializedFileReader::new(file)
        .map_err(|err| format!("error: invalid parquet '{}': {err}", path.display()))?;
    let descr = reader.metadata().file_metadata().schema_descr();
    let cols = (0..descr.num_columns())
        .map(|i| {
            let col = descr.column(i);
            let fallback = match col.physical_type() {
                PhysicalType::DOUBLE | PhysicalType::FLOAT => "float",
                PhysicalType::INT64 | PhysicalType::INT32 => "integer",
                PhysicalType::BOOLEAN => "boolean",
                _ => "string",
            };
            (col.name().to_owned(), fallback)
        })
        .collect();
    Ok(cols)
}

fn write_turtle_prefixes(out: &mut String, prefixes: &BTreeMap<String, String>) {
    for (prefix, iri) in prefixes {
        writeln!(out, "@prefix {prefix}: {} .", turtle_iri(iri)).unwrap();
    }
    writeln!(out).unwrap();
}

fn snapshot_iri(mapping: &LinkmlMetadataMapping, snapshot_id: &str) -> String {
    format!(
        "{}/snapshots/{}",
        mapping.schema_id.trim_end_matches('/'),
        percent_encode(snapshot_id)
    )
}

fn dataset_iri(snap_iri: &str, id: &str) -> String {
    format!("{snap_iri}/datasets/{}", percent_encode(id))
}

fn node_iri(snap_iri: &str, id: &str) -> String {
    format!("{snap_iri}/nodes/{}", percent_encode(id))
}

fn cell<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(k, _)| k == column)
        .and_then(|(_, v)| v.as_deref())
}

/// Format an IRI for Turtle `<...>`, percent-encoding characters disallowed in
/// Turtle 1.1 `IRIREF` (`#x00-#x20`, `#x7F`, `<`, `>`, `"`, `{`, `}`, `|`, `^`, `` ` ``, `\`).
fn turtle_iri(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    let mut buf = [0u8; 4];
    out.push('<');
    for ch in raw.chars() {
        let disallowed = ch <= '\u{20}'
            || ch == '\u{7F}'
            || matches!(ch, '<' | '>' | '"' | '{' | '}' | '|' | '^' | '`' | '\\');
        if disallowed {
            for byte in ch.encode_utf8(&mut buf).as_bytes() {
                let _ = write!(out, "%{byte:02X}");
            }
        } else {
            out.push(ch);
        }
    }
    out.push('>');
    out
}

fn turtle_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use rio_api::parser::TriplesParser;
    use rio_turtle::TurtleParser;

    use super::*;

    #[test]
    fn turtle_iri_escapes_spaces_and_angle_brackets_into_parseable_turtle() {
        let mapping = LinkmlMetadataMapping::load_committed().expect("committed mapping");
        let bundle = Bundle {
            snapshot_id: "test-snap".to_owned(),
            nodes: vec![vec![
                ("id".to_owned(), Some("ds-1".to_owned())),
                ("kind".to_owned(), Some("Dataset".to_owned())),
                ("label".to_owned(), Some("ds-1".to_owned())),
                (
                    "source_url".to_owned(),
                    Some("https://example.org/my dataset>v1".to_owned()),
                ),
                (
                    "info_json_url".to_owned(),
                    Some("https://example.org/my info>v1.json".to_owned()),
                ),
                (
                    "retrieved_at".to_owned(),
                    Some("2026-12-03T03:59:35Z".to_owned()),
                ),
            ]],
            edges: vec![vec![
                ("from".to_owned(), Some("ds-1".to_owned())),
                ("relation".to_owned(), Some("derived_from".to_owned())),
                ("to".to_owned(), Some("ds-1".to_owned())),
                (
                    "asserting_source".to_owned(),
                    Some("https://example.org/edge source>v1".to_owned()),
                ),
            ]],
            conflicts: Vec::new(),
        };

        let dcat = export_dcat(&bundle, Path::new("."), &mapping, None).expect("dcat");
        let prov = export_prov(&bundle, &mapping, env!("CARGO_PKG_VERSION")).expect("prov");

        for (label, doc) in [("dcat", &dcat), ("prov", &prov)] {
            let mut parser = TurtleParser::new(Cursor::new(doc.as_bytes()), None);
            parser
                .parse_all(&mut |_| Ok::<(), rio_turtle::TurtleError>(()))
                .unwrap_or_else(|err| panic!("{label} Turtle must parse cleanly: {err}\n{doc}"));
            assert!(
                doc.contains("<https://example.org/my%20dataset%3Ev1>"),
                "{label} must percent-encode space and '>' in source_url"
            );
        }
        assert!(
            prov.contains("<https://example.org/edge%20source%3Ev1>"),
            "prov must percent-encode space and '>' in asserting_source"
        );
    }
}
