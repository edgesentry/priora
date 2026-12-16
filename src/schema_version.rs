use crate::embedded::{ONTOLOGY_LINKML_YAML, SCHEMA_JSON};
use crate::sha256::hex_digest;

pub(crate) fn schema_version_for_parts(schema_json: &str, ontology_linkml_yaml: &str) -> String {
    let parts = [schema_json.as_bytes(), ontology_linkml_yaml.as_bytes()];
    let mut input = b"priora-schema-version-v1\0".to_vec();
    for part in parts {
        input.extend_from_slice(&(part.len() as u64).to_be_bytes());
        input.extend_from_slice(part);
    }
    format!("schema-sha256:{}", hex_digest(&input))
}

pub(crate) fn embedded_schema_version() -> String {
    schema_version_for_parts(SCHEMA_JSON, ONTOLOGY_LINKML_YAML)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELATIONSHIP_RETRIEVED_AT: &str =
        "        retrieved_at:\n          datatype: datetime\n          required: true\n";

    #[test]
    fn edge_property_changes_alter_schema_version() {
        let base = schema_version_for_parts(SCHEMA_JSON, ONTOLOGY_LINKML_YAML);
        assert_eq!(base, embedded_schema_version());
        assert_eq!(
            base,
            schema_version_for_parts(SCHEMA_JSON, ONTOLOGY_LINKML_YAML)
        );
        assert_ne!(
            base,
            format!("schema-sha256:{}", hex_digest(SCHEMA_JSON.as_bytes())),
            "schema_version must not be the hash of schema.json alone"
        );

        let removed_linkml = ONTOLOGY_LINKML_YAML.replacen(RELATIONSHIP_RETRIEVED_AT, "", 1);
        assert_ne!(removed_linkml, ONTOLOGY_LINKML_YAML);
        let removed = schema_version_for_parts(SCHEMA_JSON, &removed_linkml);
        assert_ne!(base, removed, "removing retrieved_at must change the hash");

        let insertion = format!(
            "{RELATIONSHIP_RETRIEVED_AT}        edge_extra:\n          datatype: string\n          required: false\n"
        );
        let added_linkml = ONTOLOGY_LINKML_YAML.replacen(RELATIONSHIP_RETRIEVED_AT, &insertion, 1);
        assert_ne!(added_linkml, ONTOLOGY_LINKML_YAML);
        let added = schema_version_for_parts(SCHEMA_JSON, &added_linkml);
        assert_ne!(base, added, "adding an edge property must change the hash");
        assert_ne!(removed, added);
    }

    #[test]
    fn length_prefixes_prevent_concatenation_collisions() {
        assert_ne!(
            schema_version_for_parts("ab", "c"),
            schema_version_for_parts("a", "bc")
        );
    }
}
