use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use crate::collect_search::{collect_search_scheduled, resolve_scheduled_definition};
use crate::live::TempDirGuard;
use crate::parquet::read_table;
use crate::scheduled::scheduled_search_write_parquet_with_definition;
use crate::scheduled::{
    load_scheduled_definition, ScheduledDefinition, ScheduledMenagerie, ScheduledQuery,
    SCHEDULED_REQUEST_CAP,
};
use crate::scheduled_definition::{
    LARGE_GITHUB_REPOSITORIES_CEILING, LARGE_HF_DATASETS_CEILING, LARGE_HF_DATASET_SEARCHES,
    LARGE_HF_MODELS_CEILING, LARGE_HF_REQUEST_CAP, LARGE_MENAGERIE_ASSETS_CEILING,
    LARGE_REQUEST_CAP,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, ScheduledResponse,
};
use crate::skipped::SkipReason;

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
    let log = Rc::new(RefCell::new(Vec::new()));
    let time = fake_time();
    let _response_guard =
        install_scheduled_response_hook(scheduled_transport(responses, Rc::clone(&log)));
    let _context_guard = install_scheduled_context(fake_context(
        "pagination-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let notes = scheduled_search_write_parquet_with_definition(&out, definition)
        .expect("pagination definition run must succeed");
    let requests = log.borrow().clone();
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
        dataset_items >= 5_000,
        "the large definition must be able to yield >= 5,000 datasets, got {dataset_items}"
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
    assert!(definition.hf_request_cap <= LARGE_HF_REQUEST_CAP);
    assert!(definition.request_cap <= LARGE_REQUEST_CAP);
    assert_eq!(
        definition.hf_request_cap
            + definition.github_request_cap
            + definition.mujoco_menagerie.request_cap,
        definition.request_cap,
        "the large definition's total cap is exactly its per-source caps"
    );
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
    let log = Rc::new(RefCell::new(Vec::new()));
    let _response_guard = install_scheduled_response_hook(scheduled_transport(
        pagination_responses(4, None),
        Rc::clone(&log),
    ));
    collect_search_scheduled(
        "definition-token".to_owned(),
        &definition,
        &format!("{out}/bundle"),
        "definition-test-snapshot",
    )
    .expect("end-to-end scheduled collect with the selected definition");
    let requests = log.borrow();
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
