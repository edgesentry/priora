use std::path::{Component, Path, PathBuf};

// ---- build-time embedded repository assets (no run-time reads from CARGO_MANIFEST_DIR) ----

pub(crate) const ONTOLOGY_NATIVE_YAML: &str = include_str!("../ontology/lineage.native.yaml");

pub(crate) const SCHEMA_JSON: &str = include_str!("../schema.json");

pub(crate) const SEARCH_SO101_JSON: &str = include_str!("../searches/so101.json");

/// Intent JSON with `traverse`, printed in `priora query --help`.
pub const QUERY_HELP_TRAVERSE_INTENT_EXAMPLE: &str =
    include_str!("../intents/datasets_using_robot.json");

/// Intent JSON without `traverse`, printed in `priora query --help`.
pub const QUERY_HELP_UNLINKED_INTENT_EXAMPLE: &str =
    include_str!("../intents/query_help_all_datasets.json");

/// Back-compat alias: the traverse example from `query --help`.
pub const QUERY_HELP_INTENT_EXAMPLE: &str = QUERY_HELP_TRAVERSE_INTENT_EXAMPLE;

/// Absolute path to committed `fixtures/` at build time; used only to refuse writes into
/// the repository's recordings during development (no filesystem access required).
pub(crate) const COMMITTED_FIXTURES_ABS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures");

pub(crate) fn load_committed_ontology() -> Result<ontographia_core::com::CanonicalOntology, String>
{
    ontographia_adapters::load_ontology(
        ONTOLOGY_NATIVE_YAML.as_bytes(),
        Some("ontology/lineage.native.yaml"),
    )
    .map_err(|error| format!("error: cannot load the committed ontology: {error}"))
}

pub(crate) fn committed_intent_json(name: &str) -> Result<&'static str, String> {
    Ok(match name {
        "datasets_using_robot" => include_str!("../intents/datasets_using_robot.json"),
        "sim_assets_describing_robot" => {
            include_str!("../intents/sim_assets_describing_robot.json")
        }
        "models_derived_from_robot_datasets" => {
            include_str!("../intents/models_derived_from_robot_datasets.json")
        }
        "unlinked_datasets_with_conflict" => {
            include_str!("../intents/unlinked_datasets_with_conflict.json")
        }
        "unlinked_sim_assets_with_conflict" => {
            include_str!("../intents/unlinked_sim_assets_with_conflict.json")
        }
        "unlinked_opened_evaluation_sources" => {
            include_str!("../intents/unlinked_opened_evaluation_sources.json")
        }
        "unlinked_opened_hardware_validation_sources" => {
            include_str!("../intents/unlinked_opened_hardware_validation_sources.json")
        }
        "evaluations_on_robot_environment" => {
            include_str!("../intents/evaluations_on_robot_environment.json")
        }
        "hardware_validations_on_robot" => {
            include_str!("../intents/hardware_validations_on_robot.json")
        }
        "real_hardware_validation_absence_on_robot" => {
            include_str!("../intents/real_hardware_validation_absence_on_robot.json")
        }
        other => {
            return Err(format!(
                "error: no embedded committed intent named '{other}'"
            ));
        }
    })
}

pub(crate) fn committed_intent_path_label(name: &str) -> String {
    format!("intents/{name}.json")
}

pub(crate) fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

pub(crate) fn output_target_path(out_dir: &str) -> PathBuf {
    let raw = Path::new(out_dir);
    let target = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(out_dir))
            .unwrap_or_else(|_| raw.to_path_buf())
    };
    normalize_lexical_path(&target)
}

/// Refuse output directories inside the committed `fixtures/` tree.
pub(crate) fn guard_output_not_committed_fixtures(
    out_dir: &str,
    command: &str,
) -> Result<(), String> {
    let fixtures = Path::new(COMMITTED_FIXTURES_ABS);
    let normalized = output_target_path(out_dir);
    if normalized == fixtures || normalized.starts_with(fixtures) {
        return Err(format!(
            "error: '{out_dir}' is inside the committed 'fixtures/' directory; {command} writes only to an output directory of its own"
        ));
    }
    Ok(())
}
