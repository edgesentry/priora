use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::attribution::{validate_attribution_bytes, ATTRIBUTION_FILE};
use crate::bundle::{bundle, validate_bundle_rows};
use crate::embedded::SEARCH_SO101_SCHEDULED_JSON;
use crate::live::TempDirGuard;
use crate::parquet::read_table;
use crate::publish_check::publish_violations;
use crate::publish_layout::publish_layout;
use crate::publish_upload_plan::publish_upload_plan;
use crate::scheduled::{
    load_committed_scheduled, load_scheduled_definition, scheduled_search_write_parquet,
    ScheduledQuery, SCHEDULED_GITHUB_NOMINAL_REQUESTS, SCHEDULED_GITHUB_REQUEST_CAP,
    SCHEDULED_HF_NOMINAL_REQUESTS, SCHEDULED_HF_REQUEST_CAP, SCHEDULED_HTTP_REQUESTS,
    SCHEDULED_MENAGERIE_NOMINAL_REQUESTS, SCHEDULED_MENAGERIE_REQUEST_CAP,
    SCHEDULED_NOMINAL_HTTP_REQUESTS, SCHEDULED_REQUEST_CAP,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, ScheduledSource, SourceBudgets,
};
use crate::search::{
    load_committed_search, GITHUB_REPOSITORIES_CEILING, HUGGINGFACE_DATASETS_CEILING,
};
use crate::skipped::SkipReason;

use super::scheduled_offline::{cell, run_offline};
use super::scheduled_support::*;

#[test]
fn private_repository_results_are_dropped_without_naming_them() {
    let mut responses = recorded_scheduled_responses();
    let urdf = ScheduledQuery {
        query: "so101 urdf in:name,description,readme".to_owned(),
        limit: 8,
    };
    responses.insert(
        crate::search::github_repositories_query_url(&urdf.query, urdf.limit),
        response(
            200,
            format!(
                r#"{{"items":[{{"full_name":"{SEARCH_ASSET}","private":false}},{{"full_name":"secret-org/private-so101","private":true}},{{"full_name":"../private/escape","private":true}}]}}"#
            ),
        ),
    );
    let run = run_offline(
        "private-repo",
        responses,
        "private-token",
        SCHEDULED_HTTP_REQUESTS,
    );
    run.result
        .as_ref()
        .expect("private entries are dropped, not fatal");
    for (url, _) in run.log.lock().unwrap().iter() {
        assert!(
            !url.contains("secret-org") && !url.contains("escape"),
            "{url}"
        );
    }
    for file in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "skipped.parquet",
    ] {
        let bytes = fs::read(Path::new(&run.out).join(file)).expect("output file");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains("secret-org") && !text.contains("escape"),
            "{file}"
        );
    }
}

#[test]
fn scheduled_definition_names_its_request_cap_and_holds_recorded_full_cap_run() {
    let definition = load_committed_scheduled().expect("committed scheduled definition");
    assert_eq!(definition.request_cap, SCHEDULED_REQUEST_CAP);
    assert_eq!(SCHEDULED_REQUEST_CAP, SCHEDULED_HTTP_REQUESTS);

    let mut missing_cap: serde_json::Value =
        serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("scheduled JSON");
    missing_cap
        .as_object_mut()
        .expect("object root")
        .remove("request_cap");
    let err = load_scheduled_definition(&missing_cap.to_string(), "missing-cap")
        .expect_err("missing request_cap must be refused");
    assert!(err.contains("request_cap"), "{err}");

    let mut over_cap: serde_json::Value =
        serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("scheduled JSON");
    over_cap["request_cap"] = serde_json::json!(SCHEDULED_REQUEST_CAP + 1);
    let err = load_scheduled_definition(&over_cap.to_string(), "over-cap")
        .expect_err("over-ceiling request_cap must be refused");
    assert!(
        err.contains(&SCHEDULED_REQUEST_CAP.to_string()),
        "error must name the cap constant: {err}"
    );

    let run = run_offline(
        "named-request-cap",
        full_cap_scheduled_responses(),
        "cap-token",
        definition.request_cap,
    );
    run.result.as_ref().expect("full-cap run within named cap");
    let total = run.log.lock().unwrap().len();
    assert_eq!(total, SCHEDULED_NOMINAL_HTTP_REQUESTS);
    assert!(
        total <= SCHEDULED_REQUEST_CAP,
        "full-cap run made {total} requests, over SCHEDULED_REQUEST_CAP ({SCHEDULED_REQUEST_CAP})"
    );
}

#[test]
fn widened_scheduled_run_links_only_source_asserted_robots_records_unconfirmed_skips_and_keeps_conflicts_visible(
) {
    let run = run_offline(
        "issue-194-links-and-skips",
        recorded_scheduled_responses(),
        "widened-token",
        SCHEDULED_REQUEST_CAP,
    );
    let notes = run
        .result
        .as_ref()
        .expect("widened recorded scheduled run must succeed");

    let nodes = read_table(&format!("{}/nodes.parquet", run.out)).expect("nodes");
    let edges = read_table(&format!("{}/edges.parquet", run.out)).expect("edges");
    let conflicts = read_table(&format!("{}/conflicts.parquet", run.out)).expect("conflicts");

    let violations = validate_bundle_rows(&nodes, &edges, &conflicts);
    assert!(
        violations.is_empty(),
        "widened scheduled output violated bundle admission rules: {violations:#?}"
    );

    for edge in &edges {
        let source = cell(edge, "asserting_source").expect("asserting_source");
        assert!(
            source.starts_with("https://"),
            "edge asserting_source must be https://: {edge:?}"
        );
    }

    let aloha_ds = nodes
        .iter()
        .find(|row| cell(row, "id") == Some(ALOHA_DATASET))
        .expect("ALOHA dataset node");
    assert_eq!(cell(aloha_ds, "robot_type"), Some("aloha"));
    assert_eq!(cell(aloha_ds, "total_episodes"), Some("50"));
    assert_eq!(cell(aloha_ds, "total_tasks"), Some("2"));
    let tasks_url = cell(aloha_ds, "tasks_parquet_url").expect("tasks_parquet_url");
    assert!(tasks_url.ends_with("/meta/tasks.parquet"), "{tasks_url}");

    assert!(edges.iter().any(|edge| {
        cell(edge, "from") == Some(ALOHA_DATASET)
            && cell(edge, "to") == Some("ALOHA")
            && cell(edge, "relation") == Some("uses")
            && cell(edge, "asserting_source") == cell(aloha_ds, "info_json_url")
    }));
    assert!(edges.iter().any(|edge| {
        cell(edge, "from") == Some(ALOHA_MODEL)
            && cell(edge, "to") == Some(ALOHA_DATASET)
            && cell(edge, "relation") == Some("derived_from")
    }));

    let task_nodes: Vec<_> = nodes
        .iter()
        .filter(|row| cell(row, "kind") == Some("Task"))
        .collect();
    assert_eq!(task_nodes.len(), 2, "expected 2 Task nodes: {task_nodes:?}");
    let task_labels: BTreeSet<&str> = task_nodes
        .iter()
        .filter_map(|row| cell(row, "label"))
        .collect();
    assert_eq!(
        task_labels,
        BTreeSet::from(["Insert peg into socket", "Transfer cube between arms"])
    );
    for task in &task_nodes {
        let task_id = cell(task, "id").expect("task id");
        assert_eq!(cell(task, "source_url"), Some(tasks_url));
        assert!(edges.iter().any(|edge| {
            cell(edge, "from") == Some(ALOHA_DATASET)
                && cell(edge, "to") == Some(task_id)
                && cell(edge, "relation") == Some("has_task")
                && cell(edge, "asserting_source") == Some(tasks_url)
        }));
    }

    assert!(edges.iter().any(|edge| {
        cell(edge, "from") == Some(MENAGERIE_ALOHA)
            && cell(edge, "to") == Some("ALOHA")
            && cell(edge, "relation") == Some("describes")
    }));
    assert!(edges.iter().any(|edge| {
        cell(edge, "from") == Some(MENAGERIE_PANDA_CONFLICT)
            && cell(edge, "to") == Some("Franka-Panda")
            && cell(edge, "relation") == Some("describes")
    }));

    assert!(conflicts.iter().any(|row| {
        cell(row, "conflict_id") == Some("menagerie-upstream-commit")
            && cell(row, "subject").is_some_and(|s| s.contains(MENAGERIE_PANDA_CONFLICT))
            && cell(row, "status") == Some("unresolved")
    }));

    assert!(nodes
        .iter()
        .any(|row| cell(row, "id") == Some(UNKNOWN_ROBOT_DATASET)));
    assert!(edges.iter().all(|edge| {
        cell(edge, "from") != Some(UNKNOWN_ROBOT_DATASET) || cell(edge, "relation") != Some("uses")
    }));
    assert!(edges
        .iter()
        .all(|edge| { cell(edge, "from") != Some(MENAGERIE_UNKNOWN) }));
    assert!(notes.iter().any(|note| {
        note.id == UNKNOWN_ROBOT_DATASET && note.reason == SkipReason::UnconfirmedRobotType
    }));
    assert!(notes.iter().any(|note| {
        note.id == MENAGERIE_UNKNOWN && note.reason == SkipReason::UnconfirmedRobotType
    }));
}

#[test]
fn scheduled_definition_names_per_source_request_caps_and_holds_full_cap_run_to_named_constants() {
    let definition = load_committed_scheduled().expect("committed scheduled definition");
    assert_eq!(definition.hf_request_cap, SCHEDULED_HF_REQUEST_CAP);
    assert_eq!(definition.github_request_cap, SCHEDULED_GITHUB_REQUEST_CAP);
    assert_eq!(
        definition.mujoco_menagerie.request_cap,
        SCHEDULED_MENAGERIE_REQUEST_CAP
    );
    assert_eq!(
        definition.hf_request_cap
            + definition.github_request_cap
            + definition.mujoco_menagerie.request_cap,
        SCHEDULED_REQUEST_CAP
    );

    for (section, ceiling) in [
        ("huggingface", SCHEDULED_HF_REQUEST_CAP),
        ("github", SCHEDULED_GITHUB_REQUEST_CAP),
        ("mujoco_menagerie", SCHEDULED_MENAGERIE_REQUEST_CAP),
    ] {
        let mut over: serde_json::Value =
            serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("scheduled JSON");
        over[section]["request_cap"] = serde_json::json!(ceiling + 1);
        let err = load_scheduled_definition(&over.to_string(), "over-source-cap")
            .expect_err("over-ceiling per-source request_cap must be refused");
        assert!(
            err.contains(&ceiling.to_string()),
            "error for {section} must name ceiling {ceiling}: {err}"
        );
    }

    let out = format!(
        "{}/priora-scheduled-per-source-cap-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let _out_guard = TempDirGuard(out.clone());
    let log = Arc::new(Mutex::new(Vec::new()));
    let time = fake_time();
    let _response = install_scheduled_response_hook(scheduled_transport(
        full_cap_scheduled_responses(),
        Arc::clone(&log),
    ));
    let _context = install_scheduled_context(fake_context_with_source_caps(
        "source-cap-token",
        SCHEDULED_REQUEST_CAP,
        SourceBudgets::scheduled_default(),
        &time,
    ));
    scheduled_search_write_parquet(&out).expect("full-cap run within per-source caps");

    let requests = log.lock().unwrap();
    let hf_count = requests
        .iter()
        .filter(|(url, _)| ScheduledSource::for_url(url) == ScheduledSource::HuggingFace)
        .count();
    let github_count = requests
        .iter()
        .filter(|(url, _)| ScheduledSource::for_url(url) == ScheduledSource::GitHub)
        .count();
    let menagerie_count = requests
        .iter()
        .filter(|(url, _)| ScheduledSource::for_url(url) == ScheduledSource::MujocoMenagerie)
        .count();

    assert_eq!(hf_count, SCHEDULED_HF_NOMINAL_REQUESTS);
    assert!(hf_count <= SCHEDULED_HF_REQUEST_CAP);
    assert_eq!(github_count, SCHEDULED_GITHUB_NOMINAL_REQUESTS);
    assert!(github_count <= SCHEDULED_GITHUB_REQUEST_CAP);
    assert_eq!(menagerie_count, SCHEDULED_MENAGERIE_NOMINAL_REQUESTS);
    assert!(menagerie_count <= SCHEDULED_MENAGERIE_REQUEST_CAP);
    assert_eq!(
        hf_count + github_count + menagerie_count,
        SCHEDULED_NOMINAL_HTTP_REQUESTS
    );
    assert!(requests.len() <= SCHEDULED_REQUEST_CAP);

    let tight_out = format!(
        "{}/priora-scheduled-tight-menagerie-cap-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&tight_out);
    let _tight_guard = TempDirGuard(tight_out.clone());
    let tight_log = Arc::new(Mutex::new(Vec::new()));
    let _tight_response = install_scheduled_response_hook(scheduled_transport(
        full_cap_scheduled_responses(),
        Arc::clone(&tight_log),
    ));
    let _tight_context = install_scheduled_context(fake_context_with_source_caps(
        "tight-cap-token",
        SCHEDULED_REQUEST_CAP,
        SourceBudgets {
            huggingface: SCHEDULED_HF_REQUEST_CAP,
            github: SCHEDULED_GITHUB_REQUEST_CAP,
            mujoco_menagerie: 5,
        },
        &time,
    ));
    let err = scheduled_search_write_parquet(&tight_out)
        .expect_err("tight menagerie cap must fail closed");
    assert!(
        err.contains("5-request mujoco_menagerie HTTP budget"),
        "{err}"
    );
    assert!(!Path::new(&tight_out).exists());

    assert_eq!(HUGGINGFACE_DATASETS_CEILING, 10);
    assert_eq!(GITHUB_REPOSITORIES_CEILING, 3);
    let client = load_committed_search().expect("unchanged client definition");
    assert_eq!(client.hf_datasets, 10);
    assert_eq!(client.github_repos, 3);
}

#[test]
fn widened_scheduled_publication_enforces_allowlist_and_publishes_source_attribution_with_licenses()
{
    let run = run_offline(
        "issue-194-publish-attribution",
        recorded_scheduled_responses(),
        "publish-token",
        SCHEDULED_REQUEST_CAP,
    );
    run.result.as_ref().expect("widened recorded scheduled run");

    let nodes = read_table(&format!("{}/nodes.parquet", run.out)).expect("nodes");
    let edges = read_table(&format!("{}/edges.parquet", run.out)).expect("edges");
    let conflicts = read_table(&format!("{}/conflicts.parquet", run.out)).expect("conflicts");
    let skipped = read_table(&format!("{}/skipped.parquet", run.out)).expect("skipped");

    let violations = publish_violations(&nodes, &edges, &conflicts, &skipped);
    assert!(
        violations.is_empty(),
        "publish allow-list violations: {violations:#?}"
    );

    let attr_path = Path::new(&run.out).join(ATTRIBUTION_FILE);
    let attr_bytes = fs::read(&attr_path).expect("read attribution.json");
    validate_attribution_bytes(&attr_bytes, ATTRIBUTION_FILE).expect("valid attribution");
    let attr: serde_json::Value = serde_json::from_slice(&attr_bytes).expect("parse attribution");
    let catalogs = attr["catalogs"].as_array().expect("catalogs array");
    assert!(catalogs.iter().any(|c| {
        c["source_url"].as_str() == Some("https://github.com/google-deepmind/mujoco_menagerie")
            && c["license"].as_str() == Some("Apache-2.0")
    }));
    let sources = attr["sources"].as_array().expect("sources array");
    assert!(sources.iter().any(|s| {
        s["id"].as_str() == Some(ALOHA_MODEL) && s["license"].as_str() == Some("MIT")
    }));
    assert!(sources.iter().any(|s| {
        s["id"].as_str() == Some(MENAGERIE_ALOHA) && s["license"].as_str() == Some("Apache-2.0")
    }));
    assert!(sources.iter().any(|s| {
        s["id"].as_str() == Some("ALOHA") && s["license"].as_str() == Some("unasserted")
    }));

    let mut bad_attr = attr.clone();
    bad_attr["sources"][0]["page_body"] = serde_json::json!("<html>full body</html>");
    let err = validate_attribution_bytes(bad_attr.to_string().as_bytes(), "bad-attr")
        .expect_err("forbidden attribution field must be rejected");
    assert!(err.contains("forbidden attribution field"), "{err}");

    let bundle_dir = format!("{}-bundle", run.out);
    let published_dir = format!("{}-published", run.out);
    let _bundle_guard = TempDirGuard(bundle_dir.clone());
    let _published_guard = TempDirGuard(published_dir.clone());

    bundle(&run.out, &bundle_dir, "widened-20261215-1").expect("bundle widened snapshot");
    assert!(Path::new(&bundle_dir).join(ATTRIBUTION_FILE).is_file());
    publish_layout(&bundle_dir, &published_dir).expect("publish widened snapshot");
    let snap_dir = Path::new(&published_dir).join("v1/snapshots/widened-20261215-1");
    assert!(snap_dir.join(ATTRIBUTION_FILE).is_file());
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(snap_dir.join("manifest.json")).expect("manifest"))
            .expect("manifest JSON");
    assert!(
        manifest["files"][ATTRIBUTION_FILE]["sha256"]
            .as_str()
            .is_some(),
        "snapshot manifest must checksum attribution.json"
    );
    let plan = publish_upload_plan(&["publish-upload-plan".to_owned(), published_dir.clone()])
        .expect("publish-upload-plan with attribution.json");
    assert!(plan.contains("attribution.json"), "{plan}");
}
