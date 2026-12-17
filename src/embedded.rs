use std::fs;
use std::path::{Component, Path, PathBuf};

// ---- build-time embedded repository assets (no run-time reads from CARGO_MANIFEST_DIR) ----

pub(crate) const ONTOLOGY_LINKML_YAML: &str = include_str!("../ontology/lineage.linkml.yaml");

pub(crate) const SCHEMA_JSON: &str = include_str!("../schema.json");

pub(crate) const SNAPSHOT_COMPAT_JSON: &str = include_str!("../ontology/snapshot-compat.json");

pub(crate) const PUBLISH_ALLOWLIST_JSON: &str = include_str!("../ontology/publish-allowlist.json");

pub(crate) const SEARCH_SO101_JSON: &str = include_str!("../searches/so101.json");

pub(crate) const SEARCH_SO101_SCHEDULED_JSON: &str =
    include_str!("../searches/so101-scheduled.json");

/// Intent JSON with `traverse`, printed in `priora query --help`.
pub const QUERY_HELP_TRAVERSE_INTENT_EXAMPLE: &str =
    include_str!("../intents/datasets_using_robot.json");

/// Intent JSON without `traverse`, printed in `priora query --help`.
pub const QUERY_HELP_UNLINKED_INTENT_EXAMPLE: &str =
    include_str!("../intents/query_help_all_datasets.json");

/// Back-compat alias: the traverse example from `query --help`.
pub const QUERY_HELP_INTENT_EXAMPLE: &str = QUERY_HELP_TRAVERSE_INTENT_EXAMPLE;

pub(crate) fn load_committed_ontology() -> Result<ontographia_core::com::CanonicalOntology, String>
{
    ontographia_adapters::load_ontology(
        ONTOLOGY_LINKML_YAML.as_bytes(),
        Some("ontology/lineage.linkml.yaml"),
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
        "query_help_all_datasets" => include_str!("../intents/query_help_all_datasets.json"),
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

/// The committed demo questions of intents/demo/, embedded so `demo-check`
/// never reads the source tree at runtime.
pub(crate) const DEMO_INTENTS: &[(&str, &str)] = &[
    (
        "assets_describing_unitree_g1.json",
        include_str!("../intents/demo/assets_describing_unitree_g1.json"),
    ),
    (
        "assets_for_multiple_robots.json",
        include_str!("../intents/demo/assets_for_multiple_robots.json"),
    ),
    (
        "assets_per_format_count.json",
        include_str!("../intents/demo/assets_per_format_count.json"),
    ),
    (
        "count_assets_by_robot.json",
        include_str!("../intents/demo/count_assets_by_robot.json"),
    ),
    (
        "count_datasets_by_robot.json",
        include_str!("../intents/demo/count_datasets_by_robot.json"),
    ),
    (
        "count_evaluations_by_robot.json",
        include_str!("../intents/demo/count_evaluations_by_robot.json"),
    ),
    (
        "count_models_by_robot.json",
        include_str!("../intents/demo/count_models_by_robot.json"),
    ),
    (
        "count_tasks_by_robot.json",
        include_str!("../intents/demo/count_tasks_by_robot.json"),
    ),
    (
        "datasets_for_multiple_robots.json",
        include_str!("../intents/demo/datasets_for_multiple_robots.json"),
    ),
    (
        "datasets_using_aloha.json",
        include_str!("../intents/demo/datasets_using_aloha.json"),
    ),
    (
        "datasets_using_so101.json",
        include_str!("../intents/demo/datasets_using_so101.json"),
    ),
    (
        "datasets_with_gripper_actions.json",
        include_str!("../intents/demo/datasets_with_gripper_actions.json"),
    ),
    (
        "evaluations_for_model_version.json",
        include_str!("../intents/demo/evaluations_for_model_version.json"),
    ),
    (
        "evaluations_on_mjcf_assets.json",
        include_str!("../intents/demo/evaluations_on_mjcf_assets.json"),
    ),
    (
        "experiment_count_by_environment_version.json",
        include_str!("../intents/demo/experiment_count_by_environment_version.json"),
    ),
    (
        "experiment_paths_seed_filter.json",
        include_str!("../intents/demo/experiment_paths_seed_filter.json"),
    ),
    (
        "high_episode_dataset_count_by_robot.json",
        include_str!("../intents/demo/high_episode_dataset_count_by_robot.json"),
    ),
    (
        "models_for_aloha_datasets.json",
        include_str!("../intents/demo/models_for_aloha_datasets.json"),
    ),
    (
        "models_for_so101_datasets.json",
        include_str!("../intents/demo/models_for_so101_datasets.json"),
    ),
    (
        "models_per_license_count.json",
        include_str!("../intents/demo/models_per_license_count.json"),
    ),
    (
        "models_with_high_episode_datasets.json",
        include_str!("../intents/demo/models_with_high_episode_datasets.json"),
    ),
    (
        "simulation_paths_for_franka_panda.json",
        include_str!("../intents/demo/simulation_paths_for_franka_panda.json"),
    ),
    (
        "simulation_paths_for_koch.json",
        include_str!("../intents/demo/simulation_paths_for_koch.json"),
    ),
    (
        "tasks_of_episode_rich_datasets.json",
        include_str!("../intents/demo/tasks_of_episode_rich_datasets.json"),
    ),
    (
        "total_dataset_count.json",
        include_str!("../intents/demo/total_dataset_count.json"),
    ),
    (
        "urdf_simulation_paths_for_unitree.json",
        include_str!("../intents/demo/urdf_simulation_paths_for_unitree.json"),
    ),
];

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

fn cargo_toml_names_priora(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .is_some_and(|text| text.lines().any(|line| line.trim() == "name = \"priora\""))
}

/// The repository root when `dir` is the priora checkout (build-independent markers).
pub(crate) fn is_priora_repository_root(dir: &Path) -> bool {
    dir.join("fixtures").is_dir()
        && dir.join("intents").is_dir()
        && dir.join("Cargo.toml").is_file()
        && cargo_toml_names_priora(&dir.join("Cargo.toml"))
}

/// Walk upward from `start` to find the priora repository root.
pub(crate) fn priora_repository_root_from(start: &Path) -> Option<PathBuf> {
    let mut cursor = Some(start);
    while let Some(dir) = cursor {
        if is_priora_repository_root(dir) {
            return Some(dir.to_path_buf());
        }
        cursor = dir.parent();
    }
    None
}

pub(crate) fn normalized_output_under_fixtures(normalized_output: &Path, repo_root: &Path) -> bool {
    let fixtures = repo_root.join("fixtures");
    normalized_output == fixtures || normalized_output.starts_with(fixtures)
}

/// Refuse output directories inside the committed `fixtures/` tree.
pub(crate) fn guard_output_not_committed_fixtures(
    out_dir: &str,
    command: &str,
) -> Result<(), String> {
    let normalized = output_target_path(out_dir);
    let Some(repo_root) = priora_repository_root_from(&normalized) else {
        return Ok(());
    };
    if normalized_output_under_fixtures(&normalized, &repo_root) {
        return Err(format!(
            "error: '{out_dir}' is inside the committed 'fixtures/' directory; {command} writes only to an output directory of its own"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn discovers_priora_repository_root_from_cargo_manifest_dir() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        assert!(is_priora_repository_root(&manifest));
        assert_eq!(
            priora_repository_root_from(&manifest),
            Some(manifest.clone())
        );
        assert_eq!(
            priora_repository_root_from(&manifest.join("src")),
            Some(manifest)
        );
    }

    #[test]
    fn refuses_fixtures_output_relative_to_discovered_repo_root() {
        // cargo runs unit tests with the manifest directory as cwd; tests in
        // this binary share one process cwd, so none of them may change it.
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for inside in [
            "fixtures",
            "fixtures/live-search-guard-unit",
            "./fixtures/x",
        ] {
            let err = guard_output_not_committed_fixtures(inside, "live-search")
                .expect_err("fixtures output should be refused");
            assert!(
                err.contains("inside the committed 'fixtures/' directory"),
                "{err}"
            );
        }
        let probe = manifest.join("fixtures/live-search-guard-unit");
        assert!(!probe.exists(), "refusal must leave no directory behind");
    }

    #[test]
    fn refuses_absolute_fixtures_path_found_from_the_output_path() {
        // The cwd-outside-any-checkout case runs in a subprocess in
        // tests/fixtures_guard_cross_build.rs; here the root is found from
        // the absolute output path alone.
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

        let probe = manifest.join(format!(
            "fixtures/issue-94-absolute-outside-cwd-unit-probe-{}",
            std::process::id()
        ));
        let probe_text = probe.to_str().expect("absolute probe path");
        let _ = fs::remove_dir_all(&probe);
        assert!(!probe.exists());

        let err = guard_output_not_committed_fixtures(probe_text, "live-search")
            .expect_err("absolute fixtures path must be refused");
        assert!(
            err.contains("inside the committed 'fixtures/' directory"),
            "{err}"
        );
        assert!(!probe.exists());
    }

    #[test]
    fn allows_fixtures_segment_outside_priora_repository() {
        let outside =
            std::env::temp_dir().join(format!("priora-not-a-repo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(outside.join("fixtures")).expect("fixtures dir");
        assert!(!is_priora_repository_root(&outside));
        let anywhere = outside.join("fixtures/anywhere");
        guard_output_not_committed_fixtures(anywhere.to_str().expect("utf-8 path"), "live-search")
            .expect("outside the priora repo, fixtures is an ordinary directory name");
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn unit_tests_never_change_the_shared_process_cwd() {
        // Unit tests run in parallel threads of one process and many use
        // paths relative to the manifest directory, so a cwd change in one
        // test makes others fail at random.
        let needle = ["set_current", "_dir("].concat();
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in fs::read_dir(&src).expect("read src/") {
            let path = entry.expect("src entry").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let text = fs::read_to_string(&path).expect("read source");
            assert!(
                !text.contains(&needle),
                "{} changes the process cwd; run that case in a subprocess instead",
                path.display()
            );
        }
    }

    #[test]
    fn every_committed_intent_json_file_is_embedded() {
        let intents_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("intents");
        let mut names = Vec::new();
        for entry in fs::read_dir(&intents_dir).expect("read intents/") {
            let path = entry.expect("intents entry").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("intent file name");
            names.push(stem.to_owned());
            committed_intent_json(stem).unwrap_or_else(|error| {
                panic!("intents/{stem}.json is committed but not embedded: {error}")
            });
        }
        names.sort();
        assert!(
            names.len() >= 10,
            "expected every intents/*.json file to be checked, found: {names:?}"
        );
    }
}
