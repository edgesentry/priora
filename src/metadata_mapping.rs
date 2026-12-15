//! Reads DCAT, Croissant, and PROV-O mappings declared in `ontology/lineage.linkml.yaml`.
//!
//! No vocabulary URIs or CURIEs are hard-coded here; every prefix, class mapping,
//! slot mapping, and export annotation is loaded directly from the LinkML YAML schema.

use std::collections::BTreeMap;

use saphyr::{LoadableYamlNode, Scalar, Yaml};

use crate::embedded::ONTOLOGY_LINKML_YAML;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassMapping {
    pub class_uri: Option<String>,
    pub mappings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotMapping {
    pub range: Option<String>,
    pub slot_uri: Option<String>,
    pub mappings: Vec<String>,
    pub relationship_property_datatypes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DcatMapping {
    pub catalog_class: String,
    pub dataset_class: String,
    pub distribution_class: String,
    pub catalog_dataset_slot: String,
    pub dataset_distribution_slot: String,
    pub access_url_slot: String,
    pub download_url_slot: String,
    pub landing_page_slot: String,
    pub license_slot: String,
    pub title_slot: String,
    pub identifier_slot: String,
    pub media_type_slot: String,
    pub issued_slot: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CroissantMapping {
    pub conforms_to: String,
    pub dataset_class: String,
    pub file_object_class: String,
    pub record_set_class: String,
    pub field_class: String,
    pub data_type_map: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvMapping {
    pub entity_class: String,
    pub activity_class: String,
    pub software_agent_class: String,
    pub was_derived_from_slot: String,
    pub was_generated_by_slot: String,
    pub used_slot: String,
    pub generated_at_time_slot: String,
    pub started_at_time_slot: String,
    pub ended_at_time_slot: String,
    pub had_primary_source_slot: String,
    pub was_associated_with_slot: String,
    pub software_version_slot: String,
    pub label_slot: String,
    pub identifier_slot: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkmlMetadataMapping {
    pub schema_id: String,
    pub default_range: String,
    pub prefixes: BTreeMap<String, String>,
    pub classes: BTreeMap<String, ClassMapping>,
    pub slots: BTreeMap<String, SlotMapping>,
    pub dcat: DcatMapping,
    pub croissant: CroissantMapping,
    pub prov: ProvMapping,
}

impl LinkmlMetadataMapping {
    /// Load mappings from the committed `ontology/lineage.linkml.yaml`.
    pub fn load_committed() -> Result<Self, String> {
        Self::parse_yaml(ONTOLOGY_LINKML_YAML)
    }

    /// Parse DCAT, Croissant, and PROV-O mappings from a LinkML YAML document.
    pub fn parse_yaml(yaml_text: &str) -> Result<Self, String> {
        let docs = Yaml::load_from_str(yaml_text)
            .map_err(|err| format!("error: cannot parse LinkML YAML: {err}"))?;
        let root = docs
            .first()
            .ok_or_else(|| "error: LinkML YAML document is empty".to_owned())?;
        let root_map = yaml_mapping(root, "LinkML root")?;

        let schema_id = required_string(root_map, "id", "LinkML root")?;
        let default_range =
            optional_string(root_map, "default_range").unwrap_or_else(|| "string".to_owned());

        let prefixes_node = lookup(root_map, "prefixes")
            .ok_or_else(|| "error: LinkML schema is missing 'prefixes'".to_owned())?;
        let prefixes = string_map(prefixes_node, "prefixes")?;

        let classes = parse_classes(root_map)?;
        let slots = parse_slots(root_map)?;

        let annotations_node = lookup(root_map, "annotations")
            .ok_or_else(|| "error: LinkML schema is missing 'annotations'".to_owned())?;
        let annotations_map = yaml_mapping(annotations_node, "annotations")?;

        let dcat = parse_dcat(annotations_map, &classes, &slots)?;
        let croissant = parse_croissant(annotations_map, &classes)?;
        let prov = parse_prov(annotations_map, &slots)?;

        let mapping = Self {
            schema_id,
            default_range,
            prefixes,
            classes,
            slots,
            dcat,
            croissant,
            prov,
        };
        mapping.validate_curies()?;
        Ok(mapping)
    }

    /// Expand a CURIE (using declared `prefixes`) or return an absolute `http(s)` IRI unchanged.
    pub fn expand_curie(&self, term: &str) -> Result<String, String> {
        if term.starts_with("http://") || term.starts_with("https://") {
            return Ok(term.to_owned());
        }
        let (prefix, local) = term.split_once(':').ok_or_else(|| {
            format!("error: LinkML mapping term '{term}' is neither an IRI nor a CURIE")
        })?;
        let base = self.prefixes.get(prefix).ok_or_else(|| {
            format!("error: LinkML mapping term '{term}' uses undeclared prefix '{prefix}'")
        })?;
        Ok(format!("{base}{local}"))
    }

    /// Resolve the PROV entity class for a LinkML class name from its declared `mappings`,
    /// falling back to the schema-level `prov_export.entity_class`.
    pub fn prov_entity_class_for(&self, class_name: &str) -> &str {
        self.classes
            .get(class_name)
            .and_then(|class| {
                class
                    .mappings
                    .iter()
                    .find(|term| term.starts_with("prov:"))
                    .map(String::as_str)
            })
            .unwrap_or(self.prov.entity_class.as_str())
    }

    /// Resolve a relationship slot's declared `slot_uri` (e.g. `derived_from` -> `prov:wasDerivedFrom`).
    pub fn slot_uri(&self, slot_name: &str) -> Option<&str> {
        self.slots
            .get(slot_name)
            .and_then(|slot| slot.slot_uri.as_deref())
    }

    /// Resolve the Croissant `dataType` CURIE for a Parquet column using the Parquet physical
    /// type (when numeric/boolean) and the LinkML slot's `range` (or relationship property
    /// datatype) via `croissant_export.data_type_map`.
    pub fn croissant_data_type(
        &self,
        column: &str,
        parquet_physical_range: &str,
    ) -> Result<String, String> {
        let range = if parquet_physical_range != "string" {
            parquet_physical_range
        } else {
            self.slots
                .get(column)
                .and_then(|slot| slot.range.as_deref())
                .filter(|range| self.croissant.data_type_map.contains_key(*range))
                .or_else(|| self.relationship_property_datatype(column))
                .unwrap_or(parquet_physical_range)
        };

        self.croissant
            .data_type_map
            .get(range)
            .or_else(|| self.croissant.data_type_map.get(&self.default_range))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "error: LinkML croissant_export.data_type_map has no mapping for range '{range}'"
                )
            })
    }

    fn relationship_property_datatype(&self, property: &str) -> Option<&str> {
        self.slots.values().find_map(|slot| {
            slot.relationship_property_datatypes
                .get(property)
                .map(String::as_str)
        })
    }

    fn validate_curies(&self) -> Result<(), String> {
        let terms = [
            &self.dcat.catalog_class,
            &self.dcat.dataset_class,
            &self.dcat.distribution_class,
            &self.dcat.catalog_dataset_slot,
            &self.dcat.dataset_distribution_slot,
            &self.dcat.access_url_slot,
            &self.dcat.download_url_slot,
            &self.dcat.landing_page_slot,
            &self.dcat.license_slot,
            &self.dcat.title_slot,
            &self.dcat.identifier_slot,
            &self.dcat.media_type_slot,
            &self.dcat.issued_slot,
            &self.croissant.dataset_class,
            &self.croissant.file_object_class,
            &self.croissant.record_set_class,
            &self.croissant.field_class,
            &self.prov.entity_class,
            &self.prov.activity_class,
            &self.prov.software_agent_class,
            &self.prov.was_derived_from_slot,
            &self.prov.was_generated_by_slot,
            &self.prov.used_slot,
            &self.prov.generated_at_time_slot,
            &self.prov.started_at_time_slot,
            &self.prov.ended_at_time_slot,
            &self.prov.had_primary_source_slot,
            &self.prov.was_associated_with_slot,
            &self.prov.software_version_slot,
            &self.prov.label_slot,
            &self.prov.identifier_slot,
        ];
        for term in terms {
            self.expand_curie(term)?;
        }
        for dt in self.croissant.data_type_map.values() {
            self.expand_curie(dt)?;
        }
        Ok(())
    }
}

fn parse_classes(root: &saphyr::Mapping<'_>) -> Result<BTreeMap<String, ClassMapping>, String> {
    let classes_node = lookup(root, "classes")
        .ok_or_else(|| "error: LinkML schema is missing 'classes'".to_owned())?;
    let classes_map = yaml_mapping(classes_node, "classes")?;
    let mut out = BTreeMap::new();
    for (key, val) in classes_map {
        let name = yaml_string(key, "class name")?;
        let body = yaml_mapping(val, &format!("classes.{name}"))?;
        out.insert(
            name,
            ClassMapping {
                class_uri: optional_string(body, "class_uri"),
                mappings: optional_string_list(body, "mappings")?,
            },
        );
    }
    Ok(out)
}

fn parse_slots(root: &saphyr::Mapping<'_>) -> Result<BTreeMap<String, SlotMapping>, String> {
    let slots_node = lookup(root, "slots")
        .ok_or_else(|| "error: LinkML schema is missing 'slots'".to_owned())?;
    let slots_map = yaml_mapping(slots_node, "slots")?;
    let mut out = BTreeMap::new();
    for (key, val) in slots_map {
        let name = yaml_string(key, "slot name")?;
        let body = yaml_mapping(val, &format!("slots.{name}"))?;
        let mut relationship_property_datatypes = BTreeMap::new();
        if let Some(rel_props) = lookup(body, "annotations")
            .and_then(|node| yaml_mapping(node, "slot annotations").ok())
            .and_then(|map| lookup(map, "relationship_properties"))
            .and_then(|node| yaml_mapping(node, "relationship_properties").ok())
        {
            for (prop_key, prop_val) in rel_props {
                if let (Ok(prop_name), Ok(prop_body)) = (
                    yaml_string(prop_key, "relationship property"),
                    yaml_mapping(prop_val, "relationship property body"),
                ) {
                    if let Some(datatype) = optional_string(prop_body, "datatype") {
                        relationship_property_datatypes.insert(prop_name, datatype);
                    }
                }
            }
        }
        out.insert(
            name,
            SlotMapping {
                range: optional_string(body, "range"),
                slot_uri: optional_string(body, "slot_uri"),
                mappings: optional_string_list(body, "mappings")?,
                relationship_property_datatypes,
            },
        );
    }
    Ok(out)
}

fn parse_dcat(
    annotations: &saphyr::Mapping<'_>,
    classes: &BTreeMap<String, ClassMapping>,
    slots: &BTreeMap<String, SlotMapping>,
) -> Result<DcatMapping, String> {
    let section = lookup(annotations, "dcat_export")
        .ok_or_else(|| "error: LinkML annotations missing 'dcat_export'".to_owned())?;
    let map = yaml_mapping(section, "annotations.dcat_export")?;

    let dataset_class = classes
        .get("Dataset")
        .and_then(|c| c.class_uri.clone())
        .or_else(|| optional_string(map, "dataset_class"))
        .ok_or_else(|| {
            "error: LinkML schema is missing Dataset class_uri / dcat_export.dataset_class"
                .to_owned()
        })?;

    let identifier_slot = slot_uri_or(slots, "id", map, "identifier_slot")?;
    let title_slot = slot_uri_or(slots, "label", map, "title_slot")?;
    let landing_page_slot = slot_uri_or(slots, "source_url", map, "landing_page_slot")?;
    let license_slot = slot_uri_or(slots, "license", map, "license_slot")?;
    let access_url_slot = slot_uri_or(slots, "info_json_url", map, "access_url_slot")?;
    let download_url_slot = slot_uri_or(slots, "tasks_parquet_url", map, "download_url_slot")?;
    let issued_slot = slot_mapping_with_prefix(slots, "retrieved_at", "dcterms:")
        .or_else(|| optional_string(map, "issued_slot"))
        .ok_or_else(|| "error: LinkML schema is missing dcat_export.issued_slot".to_owned())?;

    Ok(DcatMapping {
        catalog_class: required_string(map, "catalog_class", "annotations.dcat_export")?,
        dataset_class,
        distribution_class: required_string(map, "distribution_class", "annotations.dcat_export")?,
        catalog_dataset_slot: required_string(
            map,
            "catalog_dataset_slot",
            "annotations.dcat_export",
        )?,
        dataset_distribution_slot: required_string(
            map,
            "dataset_distribution_slot",
            "annotations.dcat_export",
        )?,
        access_url_slot,
        download_url_slot,
        landing_page_slot,
        license_slot,
        title_slot,
        identifier_slot,
        media_type_slot: required_string(map, "media_type_slot", "annotations.dcat_export")?,
        issued_slot,
    })
}

fn parse_croissant(
    annotations: &saphyr::Mapping<'_>,
    classes: &BTreeMap<String, ClassMapping>,
) -> Result<CroissantMapping, String> {
    let section = lookup(annotations, "croissant_export")
        .ok_or_else(|| "error: LinkML annotations missing 'croissant_export'".to_owned())?;
    let map = yaml_mapping(section, "annotations.croissant_export")?;

    let dataset_class = classes
        .get("Dataset")
        .and_then(|c| c.mappings.iter().find(|m| m.starts_with("sc:")).cloned())
        .or_else(|| optional_string(map, "dataset_class"))
        .ok_or_else(|| {
            "error: LinkML schema is missing croissant_export.dataset_class".to_owned()
        })?;

    let data_type_node = lookup(map, "data_type_map")
        .ok_or_else(|| "error: LinkML croissant_export is missing 'data_type_map'".to_owned())?;
    let data_type_map = string_map(data_type_node, "annotations.croissant_export.data_type_map")?;

    Ok(CroissantMapping {
        conforms_to: required_string(map, "conforms_to", "annotations.croissant_export")?,
        dataset_class,
        file_object_class: required_string(
            map,
            "file_object_class",
            "annotations.croissant_export",
        )?,
        record_set_class: required_string(map, "record_set_class", "annotations.croissant_export")?,
        field_class: required_string(map, "field_class", "annotations.croissant_export")?,
        data_type_map,
    })
}

fn parse_prov(
    annotations: &saphyr::Mapping<'_>,
    slots: &BTreeMap<String, SlotMapping>,
) -> Result<ProvMapping, String> {
    let section = lookup(annotations, "prov_export")
        .ok_or_else(|| "error: LinkML annotations missing 'prov_export'".to_owned())?;
    let map = yaml_mapping(section, "annotations.prov_export")?;

    let was_derived_from_slot = slot_uri_or(slots, "derived_from", map, "was_derived_from_slot")?;
    let generated_at_time_slot = slot_uri_or(slots, "retrieved_at", map, "generated_at_time_slot")?;
    let had_primary_source_slot = slot_mapping_with_prefix(slots, "info_json_url", "prov:")
        .or_else(|| optional_string(map, "had_primary_source_slot"))
        .ok_or_else(|| {
            "error: LinkML schema is missing prov_export.had_primary_source_slot".to_owned()
        })?;
    let label_slot = slot_mapping_with_prefix(slots, "label", "rdfs:")
        .or_else(|| optional_string(map, "label_slot"))
        .ok_or_else(|| "error: LinkML schema is missing prov_export.label_slot".to_owned())?;
    let identifier_slot = slot_uri_or(slots, "id", map, "identifier_slot")?;

    Ok(ProvMapping {
        entity_class: required_string(map, "entity_class", "annotations.prov_export")?,
        activity_class: required_string(map, "activity_class", "annotations.prov_export")?,
        software_agent_class: required_string(
            map,
            "software_agent_class",
            "annotations.prov_export",
        )?,
        was_derived_from_slot,
        was_generated_by_slot: required_string(
            map,
            "was_generated_by_slot",
            "annotations.prov_export",
        )?,
        used_slot: required_string(map, "used_slot", "annotations.prov_export")?,
        generated_at_time_slot,
        started_at_time_slot: required_string(
            map,
            "started_at_time_slot",
            "annotations.prov_export",
        )?,
        ended_at_time_slot: required_string(map, "ended_at_time_slot", "annotations.prov_export")?,
        had_primary_source_slot,
        was_associated_with_slot: required_string(
            map,
            "was_associated_with_slot",
            "annotations.prov_export",
        )?,
        software_version_slot: required_string(
            map,
            "software_version_slot",
            "annotations.prov_export",
        )?,
        label_slot,
        identifier_slot,
    })
}

fn slot_uri_or(
    slots: &BTreeMap<String, SlotMapping>,
    slot_name: &str,
    annotation_map: &saphyr::Mapping<'_>,
    annotation_key: &str,
) -> Result<String, String> {
    slots
        .get(slot_name)
        .and_then(|s| s.slot_uri.clone())
        .or_else(|| optional_string(annotation_map, annotation_key))
        .ok_or_else(|| {
            format!(
                "error: LinkML schema is missing slot_uri on '{slot_name}' and '{annotation_key}'"
            )
        })
}

fn slot_mapping_with_prefix(
    slots: &BTreeMap<String, SlotMapping>,
    slot_name: &str,
    prefix: &str,
) -> Option<String> {
    slots.get(slot_name).and_then(|slot| {
        slot.mappings
            .iter()
            .find(|term| term.starts_with(prefix))
            .cloned()
    })
}

fn lookup<'a>(map: &'a saphyr::Mapping<'a>, key: &str) -> Option<&'a Yaml<'a>> {
    map.iter().find_map(|(k, v)| match k {
        Yaml::Value(Scalar::String(name)) if name == key => Some(v),
        _ => None,
    })
}

fn yaml_mapping<'a>(node: &'a Yaml<'a>, label: &str) -> Result<&'a saphyr::Mapping<'a>, String> {
    match node {
        Yaml::Mapping(map) => Ok(map),
        _ => Err(format!("error: expected YAML mapping for {label}")),
    }
}

fn yaml_string(node: &Yaml<'_>, label: &str) -> Result<String, String> {
    match node {
        Yaml::Value(Scalar::String(text)) => Ok(text.to_string()),
        _ => Err(format!("error: expected YAML string for {label}")),
    }
}

fn optional_string(map: &saphyr::Mapping<'_>, key: &str) -> Option<String> {
    lookup(map, key).and_then(|node| match node {
        Yaml::Value(Scalar::String(text)) => Some(text.to_string()),
        _ => None,
    })
}

fn required_string(map: &saphyr::Mapping<'_>, key: &str, label: &str) -> Result<String, String> {
    optional_string(map, key)
        .ok_or_else(|| format!("error: missing required string '{key}' in {label}"))
}

fn optional_string_list(map: &saphyr::Mapping<'_>, key: &str) -> Result<Vec<String>, String> {
    let Some(node) = lookup(map, key) else {
        return Ok(Vec::new());
    };
    let Yaml::Sequence(items) = node else {
        return Err(format!("error: expected YAML sequence for '{key}'"));
    };
    items
        .iter()
        .map(|item| yaml_string(item, key))
        .collect::<Result<Vec<_>, _>>()
}

fn string_map(node: &Yaml<'_>, label: &str) -> Result<BTreeMap<String, String>, String> {
    let map = yaml_mapping(node, label)?;
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let key = yaml_string(k, label)?;
        let val = yaml_string(v, &format!("{label}.{key}"))?;
        out.insert(key, val);
    }
    Ok(out)
}
