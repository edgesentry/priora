use std::fs;
use std::sync::{Arc, Mutex};

use crate::collect_search::{collect_search_scheduled, resolve_scheduled_definition};
use crate::live::TempDirGuard;
use crate::parquet::read_table;
use crate::scheduled::scheduled_search_write_parquet_with_definition;
use crate::scheduled::{
    load_scheduled_definition, ScheduledDefinition, ScheduledMenagerie, ScheduledQuery,
    SCHEDULED_REQUEST_CAP,
};
use crate::scheduled_definition::{
    LARGE_GITHUB_REPOSITORIES_CEILING, LARGE_GITHUB_REQUEST_CAP, LARGE_HF_DATASETS_CEILING,
    LARGE_HF_DATASET_SEARCHES, LARGE_HF_MODELS_CEILING, LARGE_HF_REQUEST_CAP,
    LARGE_LISTING_PAGE_SIZE, LARGE_MENAGERIE_ASSETS_CEILING, LARGE_MENAGERIE_REQUEST_CAP,
    LARGE_REQUEST_CAP,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, oversized_error, ScheduledResponse,
};
use crate::search::{GITHUB_REPOSITORIES_CEILING, HUGGINGFACE_DATASETS_CEILING};
use crate::skipped::{read_skipped_table, SkipReason, SkippedCandidate};

use super::scheduled_support::{
    fake_context, fake_time, response, scheduled_transport, ResponseMap,
};
use super::support::offline_fetch_bodies;

fn base_responses() -> ResponseMap {
    offline_fetch_bodies()
        .into_iter()
        .map(|(url, body)| (url, response(200, body)))
        .collect()
}

fn listing(ids: &[&str]) -> String {
    let entries = ids
        .iter()
        .map(|id| format!(r#"{{"id":"{id}","private":false,"gated":false}}"#))
        .collect::<Vec<_>>();
    format!("[{}]", entries.join(","))
}

fn listing_response(ids: &[&str], next_url: Option<&str>) -> ScheduledResponse {
    let mut page = response(200, listing(ids));
    if let Some(next) = next_url {
        page.headers
            .push(("link".to_owned(), format!("<{next}>; rel=\"next\"")));
    }
    page
}

fn serve_dataset(map: &mut ResponseMap, id: &str) {
    let sha = "6666666666666666666666666666666666666666";
    map.insert(
        format!("https://huggingface.co/api/datasets/{id}"),
        response(200, format!(r#"{{"sha":"{sha}"}}"#)),
    );
    map.insert(
        format!("https://huggingface.co/datasets/{id}/resolve/{sha}/README.md"),
        response(200, "---\nlicense: apache-2.0\n---\n# Recorded dataset\n"),
    );
    map.insert(
        format!("https://huggingface.co/datasets/{id}/resolve/{sha}/meta/info.json"),
        response(200, "{}"),
    );
    map.insert(
        format!("https://huggingface.co/datasets/{id}/resolve/{sha}/meta/tasks.parquet"),
        response(404, "missing"),
    );
}

fn serve_menagerie_root_empty(map: &mut ResponseMap) {
    let sha = "9999999999999999999999999999999999999999";
    map.insert(
        "https://api.github.com/repos/google-deepmind/mujoco_menagerie/commits/HEAD".to_owned(),
        response(200, format!(r#"{{"sha":"{sha}"}}"#)),
    );
    map.insert(
        "https://api.github.com/repos/google-deepmind/mujoco_menagerie/contents".to_owned(),
        response(200, "[]"),
    );
}

fn pagination_definition(limit: usize) -> ScheduledDefinition {
    ScheduledDefinition {
        request_cap: SCHEDULED_REQUEST_CAP,
        wall_clock_budget_secs: crate::scheduled::SCHEDULED_WALL_CLOCK_BUDGET,
        hf_request_cap: SCHEDULED_REQUEST_CAP,
        github_request_cap: SCHEDULED_REQUEST_CAP,
        hf_datasets: vec![ScheduledQuery {
            query: "robots".to_owned(),
            limit,
        }],
        hf_models: Vec::new(),
        github_repositories: Vec::new(),
        mujoco_menagerie: ScheduledMenagerie {
            request_cap: SCHEDULED_REQUEST_CAP,
            repository: "google-deepmind/mujoco_menagerie".to_owned(),
            limit: 1,
        },
        max_items: None,
    }
}

fn page1_url(limit: usize) -> String {
    format!(
        "https://huggingface.co/api/datasets?search=robots&limit={limit}&sort=downloads&direction=-1"
    )
}

const PAGE2_URL: &str = "https://huggingface.co/api/datasets?search=robots&cursor=second";
const PAGE3_URL: &str = "https://huggingface.co/api/datasets?search=robots&cursor=third";

fn pagination_responses(limit: usize, page2_next: Option<&str>) -> ResponseMap {
    let mut map = base_responses();
    serve_menagerie_root_empty(&mut map);
    map.insert(
        page1_url(limit),
        listing_response(&["paginated/alpha", "paginated/beta"], Some(PAGE2_URL)),
    );
    map.insert(
        PAGE2_URL.to_owned(),
        listing_response(&["paginated/gamma", "paginated/delta"], page2_next),
    );
    for id in [
        "paginated/alpha",
        "paginated/beta",
        "paginated/gamma",
        "paginated/delta",
    ] {
        serve_dataset(&mut map, id);
    }
    map
}

fn run_definition(
    tag: &str,
    definition: &ScheduledDefinition,
    responses: ResponseMap,
) -> (
    String,
    Vec<crate::skipped::SkippedCandidate>,
    Vec<(String, bool)>,
    TempDirGuard,
) {
    let out = format!(
        "{}/priora-large-scheduled-{tag}-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let guard = TempDirGuard(out.clone());
    let log = Arc::new(Mutex::new(Vec::new()));
    let time = fake_time();
    let _response_guard =
        install_scheduled_response_hook(scheduled_transport(responses, Arc::clone(&log)));
    let _context_guard = install_scheduled_context(fake_context(
        "pagination-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let notes = scheduled_search_write_parquet_with_definition(&out, definition)
        .expect("pagination definition run must succeed");
    let requests = log.lock().unwrap().clone();
    (out, notes, requests, guard)
}

fn node_ids(out: &str) -> Vec<String> {
    read_table(&format!("{out}/nodes.parquet"))
        .expect("nodes")
        .iter()
        .filter_map(|row| {
            row.iter()
                .find(|(key, _)| key == "id")
                .and_then(|(_, value)| value.clone())
        })
        .collect()
}

#[test]
fn pagination_follows_the_next_cursor_to_page_two() {
    let (out, notes, requests, _guard) = run_definition(
        "follows-next",
        &pagination_definition(4),
        pagination_responses(4, None),
    );
    assert!(
        requests.iter().any(|(url, _)| url == PAGE2_URL),
        "page 2 must be fetched; stopping after page 1 fails this test: {requests:?}"
    );
    let ids = node_ids(&out);
    for id in [
        "paginated/alpha",
        "paginated/beta",
        "paginated/gamma",
        "paginated/delta",
    ] {
        assert!(ids.iter().any(|seen| seen == id), "missing {id}: {ids:?}");
    }
    assert!(
        notes
            .iter()
            .all(|note| note.reason != SkipReason::SearchTruncated),
        "an exhausted listing is not truncated: {notes:?}"
    );
}

#[test]
fn pagination_stops_at_the_item_cap_and_records_truncation() {
    let (out, notes, requests, _guard) = run_definition(
        "stops-at-cap",
        &pagination_definition(3),
        pagination_responses(3, Some(PAGE3_URL)),
    );
    assert!(requests.iter().any(|(url, _)| url == PAGE2_URL));
    assert!(
        requests.iter().all(|(url, _)| url != PAGE3_URL),
        "the cap must stop pagination before page 3: {requests:?}"
    );
    let ids = node_ids(&out);
    assert!(ids.iter().any(|seen| seen == "paginated/gamma"));
    assert!(
        !ids.iter().any(|seen| seen == "paginated/delta"),
        "the fourth item is over the cap: {ids:?}"
    );
    assert!(
        notes
            .iter()
            .any(|note| note.reason == SkipReason::SearchTruncated),
        "stopping at the cap with more pages must record truncation: {notes:?}"
    );
    let _ = out;
}

fn oversized_definition() -> ScheduledDefinition {
    ScheduledDefinition {
        request_cap: SCHEDULED_REQUEST_CAP,
        wall_clock_budget_secs: crate::scheduled::SCHEDULED_WALL_CLOCK_BUDGET,
        hf_request_cap: SCHEDULED_REQUEST_CAP,
        github_request_cap: SCHEDULED_REQUEST_CAP,
        hf_datasets: vec![ScheduledQuery {
            query: "robots".to_owned(),
            limit: 3,
        }],
        hf_models: Vec::new(),
        github_repositories: Vec::new(),
        mujoco_menagerie: ScheduledMenagerie {
            request_cap: SCHEDULED_REQUEST_CAP,
            repository: "google-deepmind/mujoco_menagerie".to_owned(),
            limit: 1,
        },
        max_items: None,
    }
}

fn oversized_responses() -> ResponseMap {
    let mut map = base_responses();
    serve_menagerie_root_empty(&mut map);
    map.insert(
        page1_url(3),
        listing_response(
            &["oversized/alpha", "oversized/beta", "oversized/gamma"],
            None,
        ),
    );
    serve_dataset(&mut map, "oversized/alpha");
    serve_dataset(&mut map, "oversized/gamma");
    map
}

fn beta_api_url() -> String {
    "https://huggingface.co/api/datasets/oversized/beta".to_owned()
}

fn gamma_tasks_url() -> String {
    "https://huggingface.co/datasets/oversized/gamma/resolve/6666666666666666666666666666666666666666/meta/tasks.parquet".to_owned()
}

type OversizedRun = (
    String,
    Result<Vec<SkippedCandidate>, String>,
    Vec<(String, bool)>,
    TempDirGuard,
);

fn run_oversized_transport_case(tag: &str, beta_is_oversized: bool) -> OversizedRun {
    let out = format!(
        "{}/priora-oversized-scheduled-{tag}-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let guard = TempDirGuard(out.clone());
    let log = Arc::new(Mutex::new(Vec::new()));
    let time = fake_time();
    let beta_api = beta_api_url();
    let gamma_tasks = gamma_tasks_url();
    let transport = scheduled_transport(oversized_responses(), Arc::clone(&log));
    let intercept_log = Arc::clone(&log);
    let _response_guard = install_scheduled_response_hook(move |url, sends_token| {
        if url == beta_api.as_str() {
            intercept_log
                .lock()
                .unwrap()
                .push((url.to_owned(), sends_token));
            return Err(if beta_is_oversized {
                oversized_error(url)
            } else {
                "error: simulated non-oversized transport failure".to_owned()
            });
        }
        if url == gamma_tasks.as_str() {
            intercept_log
                .lock()
                .unwrap()
                .push((url.to_owned(), sends_token));
            return Err(oversized_error(url));
        }
        transport(url, sends_token)
    });
    let _context_guard = install_scheduled_context(fake_context(
        "oversized-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let result = scheduled_search_write_parquet_with_definition(&out, &oversized_definition());
    let requests = log.lock().unwrap().clone();
    (out, result, requests, guard)
}

fn request_count(requests: &[(String, bool)], url: &str) -> usize {
    requests.iter().filter(|(seen, _)| seen == url).count()
}

#[test]
fn oversized_dataset_records_are_skipped_without_aborting_scheduled_collection() {
    let (out, result, requests, _guard) = run_oversized_transport_case("skip", true);
    let notes = result.expect("oversized remote files must be skips, not fatal errors");
    let expected = vec![
        SkippedCandidate::new(
            "oversized/beta",
            beta_api_url(),
            SkipReason::OversizedRemoteFile,
        )
        .expect("beta skip"),
        SkippedCandidate::new(
            "oversized/gamma/meta/tasks.parquet",
            gamma_tasks_url(),
            SkipReason::OversizedRemoteFile,
        )
        .expect("tasks skip"),
    ];
    assert_eq!(notes, expected);
    assert_eq!(
        read_skipped_table(&out).expect("persisted skipped rows"),
        expected
    );
    assert_eq!(request_count(&requests, &beta_api_url()), 1);
    assert_eq!(request_count(&requests, &gamma_tasks_url()), 1);

    let rows = read_table(&format!("{out}/nodes.parquet")).expect("nodes");
    let ids = rows
        .iter()
        .filter_map(|row| {
            row.iter()
                .find(|(key, _)| key == "id")
                .and_then(|(_, value)| value.clone())
        })
        .collect::<Vec<_>>();
    assert!(ids.iter().any(|id| id == "oversized/alpha"));
    assert!(ids.iter().any(|id| id == "oversized/gamma"));
    assert!(!ids.iter().any(|id| id == "oversized/beta"));
    let gamma = rows
        .iter()
        .find(|row| {
            row.iter()
                .find(|(key, _)| key == "id")
                .and_then(|(_, value)| value.as_deref())
                == Some("oversized/gamma")
        })
        .expect("gamma dataset node");
    assert!(!gamma.iter().any(|(key, value)| {
        (key == "tasks_parquet" || key == "tasks_parquet_url") && value.is_some()
    }));
}

#[test]
fn a_non_oversized_dataset_transport_error_still_aborts_scheduled_collection() {
    let (_out, result, _requests, _guard) = run_oversized_transport_case("fatal", false);
    let error = result.expect_err("a generic transport error must remain fatal");
    assert!(
        error.contains("simulated non-oversized transport failure"),
        "{error}"
    );
}

#[test]
fn large_scheduled_definition_parses_and_reaches_the_large_item_volumes() {
    let path = format!(
        "{}/searches/large-scheduled.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = fs::read_to_string(&path).expect("read large definition");
    let definition = load_scheduled_definition(&text, "searches/large-scheduled.json")
        .expect("the committed large definition must parse");
    let dataset_items: usize = definition.hf_datasets.iter().map(|query| query.limit).sum();
    assert!(
        dataset_items >= 10_000,
        "the large definition must be able to yield >= 10,000 datasets, got {dataset_items}"
    );
    assert!(definition.hf_datasets.len() >= 10);
    assert!(!definition.hf_models.is_empty());
    assert!(!definition.github_repositories.is_empty());
    assert!(definition.mujoco_menagerie.limit >= 50);
    assert!(dataset_items <= LARGE_HF_DATASETS_CEILING);
    assert!(definition.hf_datasets.len() <= LARGE_HF_DATASET_SEARCHES);
    let model_items: usize = definition.hf_models.iter().map(|query| query.limit).sum();
    assert!(model_items <= LARGE_HF_MODELS_CEILING);
    let repo_items: usize = definition
        .github_repositories
        .iter()
        .map(|query| query.limit)
        .sum();
    assert!(repo_items <= LARGE_GITHUB_REPOSITORIES_CEILING);
    assert!(definition.mujoco_menagerie.limit <= LARGE_MENAGERIE_ASSETS_CEILING);
    let total_items = dataset_items + model_items + repo_items + definition.mujoco_menagerie.limit;
    assert!(
        (20_000..=30_000).contains(&total_items),
        "the large definition targets 20,000–30,000 nodes, got {total_items}"
    );
    assert_eq!(definition.hf_request_cap, LARGE_HF_REQUEST_CAP);
    assert_eq!(definition.github_request_cap, LARGE_GITHUB_REQUEST_CAP);
    assert_eq!(
        definition.mujoco_menagerie.request_cap,
        LARGE_MENAGERIE_REQUEST_CAP
    );
    assert_eq!(definition.request_cap, LARGE_REQUEST_CAP);
    assert_eq!(
        definition.hf_request_cap
            + definition.github_request_cap
            + definition.mujoco_menagerie.request_cap,
        definition.request_cap,
        "the large definition's total cap is exactly its per-source caps"
    );
}

fn listing_pages(queries: &[ScheduledQuery]) -> usize {
    queries
        .iter()
        .map(|query| query.limit.div_ceil(LARGE_LISTING_PAGE_SIZE))
        .sum()
}

#[test]
fn large_definition_full_cap_request_arithmetic_fits_the_named_source_caps() {
    let path = format!(
        "{}/searches/large-scheduled.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = fs::read_to_string(&path).expect("read large definition");
    let definition = load_scheduled_definition(&text, "searches/large-scheduled.json")
        .expect("the committed large definition must parse");
    let dataset_items: usize = definition.hf_datasets.iter().map(|query| query.limit).sum();
    let model_items: usize = definition.hf_models.iter().map(|query| query.limit).sum();
    let repository_items: usize = definition
        .github_repositories
        .iter()
        .map(|query| query.limit)
        .sum();

    let hf_api_requests = 4
        + dataset_items
        + model_items
        + listing_pages(&definition.hf_datasets)
        + listing_pages(&definition.hf_models);
    let hf_resolver_requests = 7 + 3 * dataset_items + model_items;
    let hf_requests = hf_api_requests + 2 * hf_resolver_requests;
    let github_requests =
        2 + 3 + 3 * repository_items + listing_pages(&definition.github_repositories);
    let menagerie_requests = 2 + 2 * definition.mujoco_menagerie.limit;

    assert!(
        hf_requests <= LARGE_HF_REQUEST_CAP,
        "large definition needs {hf_requests} Hugging Face requests, over {LARGE_HF_REQUEST_CAP}"
    );
    assert!(
        github_requests <= LARGE_GITHUB_REQUEST_CAP,
        "large definition needs {github_requests} GitHub requests, over {LARGE_GITHUB_REQUEST_CAP}"
    );
    assert!(
        menagerie_requests <= LARGE_MENAGERIE_REQUEST_CAP,
        "large definition needs {menagerie_requests} menagerie requests, over {LARGE_MENAGERIE_REQUEST_CAP}"
    );
    assert!(hf_requests + github_requests + menagerie_requests <= LARGE_REQUEST_CAP);

    assert_eq!(HUGGINGFACE_DATASETS_CEILING, 10);
    assert_eq!(GITHUB_REPOSITORIES_CEILING, 3);
}

#[test]
fn large_profile_caps_are_enforced_on_every_over_ceiling_form() {
    let path = format!(
        "{}/searches/large-scheduled.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = fs::read_to_string(&path).expect("read large definition");

    let mut over: serde_json::Value = serde_json::from_str(&text).expect("large JSON");
    over["huggingface"]["datasets"][0]["limit"] = serde_json::json!(LARGE_HF_DATASETS_CEILING);
    let err = load_scheduled_definition(&over.to_string(), "large-over-sum")
        .expect_err("dataset limits over the large ceiling must be refused");
    assert!(
        err.contains(&LARGE_HF_DATASETS_CEILING.to_string()),
        "{err}"
    );

    let mut over: serde_json::Value = serde_json::from_str(&text).expect("large JSON");
    over["huggingface"]["request_cap"] = serde_json::json!(LARGE_HF_REQUEST_CAP + 1);
    let err = load_scheduled_definition(&over.to_string(), "large-over-hf-cap")
        .expect_err("an over-ceiling large huggingface request_cap must be refused");
    assert!(err.contains(&LARGE_HF_REQUEST_CAP.to_string()), "{err}");

    let mut over: serde_json::Value = serde_json::from_str(&text).expect("large JSON");
    over["request_cap"] = serde_json::json!(LARGE_REQUEST_CAP + 1);
    let err = load_scheduled_definition(&over.to_string(), "large-over-total-cap")
        .expect_err("an over-ceiling large total request_cap must be refused");
    assert!(err.contains(&LARGE_REQUEST_CAP.to_string()), "{err}");

    let mut unknown: serde_json::Value = serde_json::from_str(&text).expect("large JSON");
    unknown["profile"] = serde_json::json!("huge");
    let err = load_scheduled_definition(&unknown.to_string(), "unknown-profile")
        .expect_err("an unknown profile must be refused");
    assert!(err.contains("unknown 'profile'"), "{err}");

    // The medium profile keeps its small ceilings: the large file's volumes
    // are refused when the large profile marker is removed.
    let mut medium: serde_json::Value = serde_json::from_str(&text).expect("large JSON");
    medium.as_object_mut().expect("object").remove("profile");
    let err = load_scheduled_definition(&medium.to_string(), "large-as-medium")
        .expect_err("large volumes must be refused under the medium profile");
    assert!(err.contains("950"), "{err}");
}

#[test]
fn definition_option_selects_the_named_file_and_reports_missing_files() {
    let committed = resolve_scheduled_definition(None).expect("default committed definition");
    assert_eq!(committed.hf_datasets.len(), 3);
    assert_eq!(committed.request_cap, 950);

    let err = resolve_scheduled_definition(Some("searches/no-such-definition.json"))
        .expect_err("a missing definition file must be an error");
    assert!(err.contains("no-such-definition.json"), "{err}");

    let path = format!(
        "{}/searches/large-scheduled.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let large = resolve_scheduled_definition(Some(&path)).expect("large definition by path");
    assert!(large.hf_datasets.len() > committed.hf_datasets.len());
    assert!(large.request_cap > committed.request_cap);
}

fn copy_large_definition(
    tag: &str,
    mutate: impl Fn(&mut serde_json::Value),
) -> (String, TempDirGuard) {
    let source = format!(
        "{}/searches/large-scheduled.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(source).expect("large JSON")).expect("parse");
    mutate(&mut document);
    let dir = format!(
        "{}/priora-definition-{tag}-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create definition dir");
    let path = format!("{dir}/definition.json");
    fs::write(&path, document.to_string()).expect("write definition copy");
    (path, TempDirGuard(dir))
}

#[test]
fn definition_option_end_to_end_uses_the_selected_file() {
    // A two-query custom copy of the large definition: the end-to-end
    // scheduled run must follow exactly the selected file's queries.
    let (path, _definition_guard) = copy_large_definition("end-to-end", |document| {
        document["huggingface"]["datasets"] = serde_json::json!([
            { "query": "robots", "limit": 4 }
        ]);
        document["huggingface"]["models"] = serde_json::json!([]);
        document["github"]["repositories"] = serde_json::json!([]);
    });
    let definition = resolve_scheduled_definition(Some(&path)).expect("selected definition");
    assert_eq!(definition.hf_datasets.len(), 1);
    assert_eq!(definition.hf_datasets[0].query, "robots");

    let out = format!(
        "{}/priora-definition-run-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let _out_guard = TempDirGuard(out.clone());
    let log = Arc::new(Mutex::new(Vec::new()));
    let _response_guard = install_scheduled_response_hook(scheduled_transport(
        pagination_responses(4, None),
        Arc::clone(&log),
    ));
    collect_search_scheduled(
        "definition-token".to_owned(),
        &definition,
        &format!("{out}/bundle"),
        "definition-test-snapshot",
    )
    .expect("end-to-end scheduled collect with the selected definition");
    let requests = log.lock().unwrap();
    let first_page = page1_url(4);
    assert!(
        requests.iter().any(|(url, _)| url == &first_page),
        "the selected definition's query must be fetched: {requests:?}"
    );
    assert!(
        requests.iter().any(|(url, _)| url == PAGE2_URL),
        "pagination must reach page 2 in the end-to-end run: {requests:?}"
    );
    let ids = node_ids(&format!("{out}/bundle"));
    assert!(
        ids.iter().any(|seen| seen == "paginated/gamma"),
        "page-2 dataset must reach the bundle: {ids:?}"
    );
}
