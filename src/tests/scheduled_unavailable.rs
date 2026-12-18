use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::live::TempDirGuard;
use crate::parquet::read_table;
use crate::scheduled::{
    scheduled_search_write_parquet_with_definition, ScheduledDefinition, ScheduledMenagerie,
    ScheduledQuery, SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS, SCHEDULED_REQUEST_CAP,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, ScheduledContextGuard,
    ScheduledResponse, ScheduledResponseHookGuard,
};
use crate::scheduled_parallel::{
    override_scheduled_fetch_window_size, override_scheduled_unavailable_item_skip_cap,
    with_scheduled_context, ScheduledFetchWindowGuard, ScheduledUnavailableItemSkipCapGuard,
};
use crate::search::github_repositories_query_url;
use crate::skipped::{read_skipped_table, SkipReason, SkippedCandidate};

use super::scheduled_support::*;

const DATASET_SHA: &str = DATASET_SHA_FOR_TESTS;
const MODEL_SHA: &str = "7777777777777777777777777777777777777777";

struct UnavailableRun {
    out: String,
    result: Result<Vec<SkippedCandidate>, String>,
    attempts: Arc<Mutex<BTreeMap<String, usize>>>,
    log: Arc<Mutex<Vec<(String, bool)>>>,
    _response_guard: ScheduledResponseHookGuard,
    _context_guard: ScheduledContextGuard,
    _window_guard: ScheduledFetchWindowGuard,
    _cap_guard: ScheduledUnavailableItemSkipCapGuard,
    _out_guard: TempDirGuard,
}

impl UnavailableRun {
    fn attempts(&self, url: &str) -> usize {
        self.attempts.lock().unwrap().get(url).copied().unwrap_or(0)
    }

    fn unavailable_item_skips(&self) -> usize {
        with_scheduled_context(|context| context.unavailable_item_skips).expect("scheduled context")
    }

    fn sends_token(&self, url: &str) -> bool {
        self.log
            .lock()
            .unwrap()
            .iter()
            .find(|(logged, _)| logged == url)
            .map(|(_, sends_token)| *sends_token)
            .expect("URL was requested")
    }
}

fn dataset_definition(count: usize) -> ScheduledDefinition {
    ScheduledDefinition {
        request_cap: SCHEDULED_REQUEST_CAP,
        wall_clock_budget_secs: crate::scheduled::SCHEDULED_WALL_CLOCK_BUDGET,
        hf_request_cap: SCHEDULED_REQUEST_CAP,
        github_request_cap: SCHEDULED_REQUEST_CAP,
        hf_datasets: vec![ScheduledQuery {
            query: "robots".to_owned(),
            limit: count,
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

fn model_definition(count: usize) -> ScheduledDefinition {
    let mut definition = dataset_definition(count);
    definition.hf_datasets.clear();
    definition.hf_models = vec![ScheduledQuery {
        query: "robots".to_owned(),
        limit: count,
    }];
    definition
}

fn github_definition() -> ScheduledDefinition {
    let mut definition = dataset_definition(1);
    definition.hf_datasets.clear();
    definition.github_repositories = vec![ScheduledQuery {
        query: "robots".to_owned(),
        limit: 1,
    }];
    definition
}

fn ids(prefix: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("{prefix}-{index:02}"))
        .collect()
}

fn dataset_listing_url(count: usize) -> String {
    format!(
        "https://huggingface.co/api/datasets?search=robots&limit={count}&sort=downloads&direction=-1"
    )
}

fn model_listing_url(count: usize) -> String {
    format!(
        "https://huggingface.co/api/models?search=robots&limit={count}&sort=downloads&direction=-1"
    )
}

fn dataset_api_url(id: &str) -> String {
    format!("https://huggingface.co/api/datasets/{id}")
}

fn model_api_url(id: &str) -> String {
    format!("https://huggingface.co/api/models/{id}")
}

fn metadata_url(id: &str, name: &str) -> String {
    format!("https://huggingface.co/datasets/{id}/resolve/{DATASET_SHA}/{name}")
}

fn model_card_url(id: &str) -> String {
    format!("https://huggingface.co/{id}/resolve/{MODEL_SHA}/README.md")
}

fn dataset_responses(prefix: &str, count: usize) -> (Vec<String>, ResponseMap) {
    let ids = ids(prefix, count);
    let refs = ids.iter().map(String::as_str).collect::<Vec<_>>();
    let mut responses = base_responses();
    serve_menagerie_root(&mut responses, &[]);
    responses.insert(dataset_listing_url(count), response(200, listing(&refs)));
    for id in &ids {
        serve_dataset(&mut responses, id, Some("{}"), None);
    }
    (ids, responses)
}

fn model_responses(prefix: &str, count: usize) -> (Vec<String>, ResponseMap) {
    let ids = ids(prefix, count);
    let refs = ids.iter().map(String::as_str).collect::<Vec<_>>();
    let mut responses = base_responses();
    serve_menagerie_root(&mut responses, &[]);
    responses.insert(model_listing_url(count), response(200, listing(&refs)));
    for id in &ids {
        responses.insert(
            model_api_url(id),
            response(200, format!(r#"{{"sha":"{MODEL_SHA}"}}"#)),
        );
        responses.insert(
            model_card_url(id),
            response(200, "---\nlicense: apache-2.0\n---\n# Model\n"),
        );
    }
    (ids, responses)
}

fn dataset_api_index(url: &str, prefix: &str) -> Option<usize> {
    let id = url.strip_prefix("https://huggingface.co/api/datasets/")?;
    if !id.starts_with(prefix) {
        return None;
    }
    id.rsplit('-').next()?.parse().ok()
}

fn collected_ids(out: &str, prefix: &str) -> Vec<String> {
    read_table(&format!("{out}/nodes.parquet"))
        .expect("unavailable test nodes")
        .iter()
        .filter_map(|row| {
            row.iter()
                .find(|(name, _)| name == "id")
                .and_then(|(_, value)| value.clone())
        })
        .filter(|id| id.starts_with(prefix))
        .collect()
}

fn run_case(
    tag: &str,
    definition: &ScheduledDefinition,
    responses: ResponseMap,
    window_size: usize,
    unavailable_item_skip_cap: usize,
    intercept: impl Fn(&str, usize) -> Option<Result<ScheduledResponse, String>> + Send + Sync + 'static,
) -> UnavailableRun {
    let out = format!(
        "{}/priora-scheduled-unavailable-{tag}-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let out_guard = TempDirGuard(out.clone());
    let attempts = Arc::new(Mutex::new(BTreeMap::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let hook_attempts = Arc::clone(&attempts);
    let hook_log = Arc::clone(&log);
    let response_guard = install_scheduled_response_hook(move |url, sends_token| {
        hook_log.lock().unwrap().push((url.to_owned(), sends_token));
        let attempt = {
            let mut attempts = hook_attempts.lock().unwrap();
            let attempt = attempts.entry(url.to_owned()).or_default();
            *attempt += 1;
            *attempt
        };
        if let Some(result) = intercept(url, attempt) {
            return result;
        }
        responses
            .get(url)
            .cloned()
            .ok_or_else(|| format!("error: no scheduled unavailable test response for '{url}'"))
    });
    let time = fake_time();
    let context_guard = install_scheduled_context(fake_context(
        "scheduled-unavailable-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let window_guard = override_scheduled_fetch_window_size(window_size);
    let cap_guard = override_scheduled_unavailable_item_skip_cap(unavailable_item_skip_cap);
    let result = scheduled_search_write_parquet_with_definition(&out, definition);
    UnavailableRun {
        out,
        result,
        attempts,
        log,
        _response_guard: response_guard,
        _context_guard: context_guard,
        _window_guard: window_guard,
        _cap_guard: cap_guard,
        _out_guard: out_guard,
    }
}

fn unavailable_note(id: &str, url: &str) -> SkippedCandidate {
    SkippedCandidate::new(id, url, SkipReason::UnavailableRemoteItem).expect("unavailable note")
}

fn assert_fatal_without_output(run: &UnavailableRun, status: u16) {
    let error = run
        .result
        .as_ref()
        .expect_err("unavailable status must fail closed");
    assert!(error.contains(&format!("HTTP status {status}")), "{error}");
    assert_eq!(run.unavailable_item_skips(), 0);
    assert!(!Path::new(&run.out).exists());
}

#[test]
fn dataset_api_unavailable_statuses_skip_one_item_across_original_window_order() {
    for status in [401, 403, 404] {
        let count = 10;
        let prefix = format!("unavailable/dataset-{status}");
        let (ids, responses) = dataset_responses(&prefix, count);
        let target = dataset_api_url(&ids[1]);
        let hook_target = target.clone();
        let run = run_case(
            &format!("dataset-api-{status}"),
            &dataset_definition(count),
            responses,
            3,
            SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
            move |url, _| (url == hook_target).then(|| Ok(response(status, "unavailable"))),
        );

        let notes = run
            .result
            .as_ref()
            .unwrap_or_else(|error| panic!("dataset API {status} must skip: {error}"))
            .clone();
        let expected = vec![unavailable_note(&ids[1], &target)];
        assert_eq!(notes, expected);
        assert_eq!(notes[0].reason.as_str(), "unavailable_remote_item");
        assert_eq!(read_skipped_table(&run.out).expect("read skips"), expected);
        let remaining = ids
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != 1)
            .map(|(_, id)| id.clone())
            .collect::<Vec<_>>();
        assert_eq!(collected_ids(&run.out, &prefix), remaining);
        for id in &ids {
            assert_eq!(run.attempts(&dataset_api_url(id)), 1);
        }
        assert_eq!(run.unavailable_item_skips(), 1);
    }
}

#[test]
fn model_api_401_skips_only_that_model() {
    let prefix = "unavailable/model-api";
    let (ids, responses) = model_responses(prefix, 3);
    let target = model_api_url(&ids[1]);
    let hook_target = target.clone();
    let run = run_case(
        "model-api",
        &model_definition(3),
        responses,
        1,
        SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
        move |url, _| (url == hook_target).then(|| Ok(response(401, "private"))),
    );

    let expected = vec![unavailable_note(&ids[1], &target)];
    assert_eq!(run.result.as_ref().expect("model skip"), &expected);
    assert_eq!(
        read_skipped_table(&run.out).expect("read model skip"),
        expected
    );
    assert_eq!(
        collected_ids(&run.out, prefix),
        [ids[0].clone(), ids[2].clone()]
    );
    assert_eq!(run.unavailable_item_skips(), 1);
}

#[test]
fn optional_metadata_404_preserves_missing_file_behavior() {
    for name in ["README.md", "meta/info.json", "meta/tasks.parquet"] {
        let prefix = format!("unavailable/missing-{}", name.replace('/', "-"));
        let (ids, responses) = dataset_responses(&prefix, 1);
        let target = metadata_url(&ids[0], name);
        let hook_target = target.clone();
        let run = run_case(
            &format!("missing-{}", name.replace('/', "-")),
            &dataset_definition(1),
            responses,
            1,
            SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
            move |url, _| (url == hook_target).then(|| Ok(response(404, "missing"))),
        );

        let notes = run
            .result
            .as_ref()
            .expect("404 metadata is optional")
            .clone();
        assert_eq!(run.unavailable_item_skips(), 0, "wrong skip for {name}");
        if name == "meta/tasks.parquet" {
            assert!(notes.is_empty());
            assert_eq!(collected_ids(&run.out, &prefix), ids);
            let rows = read_table(&format!("{}/nodes.parquet", run.out)).expect("read nodes");
            let row = rows
                .iter()
                .find(|row| {
                    row.iter().any(|(column, value)| {
                        column == "id" && value.as_deref() == Some(ids[0].as_str())
                    })
                })
                .expect("dataset row");
            assert!(row.iter().all(|(column, _)| column != "tasks_parquet"));
        } else {
            let expected = vec![SkippedCandidate::new(
                &ids[0],
                format!("https://huggingface.co/datasets/{}", ids[0]),
                SkipReason::MissingMetadataFile,
            )
            .expect("missing metadata note")];
            assert_eq!(notes, expected, "wrong note for {name}");
            assert_eq!(
                read_skipped_table(&run.out).expect("read missing note"),
                expected
            );
            assert!(collected_ids(&run.out, &prefix).is_empty());
        }
    }
}

#[test]
fn model_readme_404_remains_missing_but_401_or_403_skips_unavailable() {
    let prefix = "unavailable/model-missing-card";
    let (ids, responses) = model_responses(prefix, 1);
    let target = model_card_url(&ids[0]);
    let hook_target = target.clone();
    let missing = run_case(
        "model-missing-card",
        &model_definition(1),
        responses,
        1,
        SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
        move |url, _| (url == hook_target).then(|| Ok(response(404, "missing"))),
    );
    let notes = missing.result.as_ref().expect("missing model card").clone();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].reason, SkipReason::MissingMetadataFile);
    assert_eq!(missing.unavailable_item_skips(), 0);

    for status in [401, 403] {
        let prefix = format!("unavailable/model-card-{status}");
        let (ids, responses) = model_responses(&prefix, 1);
        let target = model_card_url(&ids[0]);
        let hook_target = target.clone();
        let run = run_case(
            &format!("model-card-{status}"),
            &model_definition(1),
            responses,
            1,
            SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
            move |url, _| (url == hook_target).then(|| Ok(response(status, "unavailable"))),
        );
        let expected = vec![unavailable_note(&ids[0], &target)];
        assert_eq!(
            run.result.as_ref().expect("unavailable model card"),
            &expected
        );
        assert_eq!(run.unavailable_item_skips(), 1);
        assert!(collected_ids(&run.out, &prefix).is_empty());
    }
}

#[test]
fn dataset_metadata_401_and_403_skip_the_dataset_with_the_metadata_url() {
    for status in [401, 403] {
        for name in ["README.md", "meta/info.json", "meta/tasks.parquet"] {
            let prefix = format!("unavailable/metadata-{status}-{}", name.replace('/', "-"));
            let (ids, responses) = dataset_responses(&prefix, 1);
            let target = metadata_url(&ids[0], name);
            let hook_target = target.clone();
            let run = run_case(
                &format!("metadata-{status}-{}", name.replace('/', "-")),
                &dataset_definition(1),
                responses,
                1,
                SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
                move |url, _| (url == hook_target).then(|| Ok(response(status, "unavailable"))),
            );

            let expected = vec![unavailable_note(&ids[0], &target)];
            let notes = run
                .result
                .as_ref()
                .unwrap_or_else(|error| panic!("metadata {name} {status} must skip: {error}"))
                .clone();
            assert_eq!(notes, expected);
            assert_eq!(
                read_skipped_table(&run.out).expect("read metadata skip"),
                expected
            );
            assert_eq!(run.unavailable_item_skips(), 1);
            assert!(collected_ids(&run.out, &prefix).is_empty());
        }
    }
}

#[test]
fn third_unavailable_item_beyond_cap_stops_all_later_windows() {
    assert_eq!(SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS, 100);
    let count = 8;
    let prefix = "unavailable/cap";
    let (ids, responses) = dataset_responses(prefix, count);
    let targets = ids[..3]
        .iter()
        .map(|id| dataset_api_url(id))
        .collect::<Vec<_>>();
    let hook_targets = targets.clone();
    let later_calls = Arc::new(AtomicUsize::new(0));
    let hook_later = Arc::clone(&later_calls);
    let run = run_case(
        "cap",
        &dataset_definition(count),
        responses,
        2,
        2,
        move |url, _| {
            if dataset_api_index(url, prefix).is_some_and(|index| index >= 4) {
                hook_later.fetch_add(1, Ordering::SeqCst);
            }
            hook_targets
                .iter()
                .any(|target| target == url)
                .then(|| Ok(response(401, "private")))
        },
    );

    let error = run
        .result
        .as_ref()
        .expect_err("third unavailable item must abort");
    assert!(
        error.contains("2-item unavailable-item-skip cap"),
        "{error}"
    );
    for target in &targets {
        assert_eq!(run.attempts(target), 1, "wrong attempts for {target}");
    }
    assert_eq!(later_calls.load(Ordering::SeqCst), 0);
    assert_eq!(run.unavailable_item_skips(), 3);
    assert!(!Path::new(&run.out).exists());
}

#[test]
fn listing_unavailable_statuses_fail_closed_on_first_and_later_pages() {
    for status in [401, 403, 404] {
        let prefix = format!("unavailable/listing-first-{status}");
        let (ids, responses) = dataset_responses(&prefix, 2);
        let first_url = dataset_listing_url(2);
        let hook_first = first_url.clone();
        let first = run_case(
            &format!("listing-first-{status}"),
            &dataset_definition(2),
            responses,
            2,
            SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
            move |url, _| (url == hook_first).then(|| Ok(response(status, "unavailable"))),
        );
        assert_fatal_without_output(&first, status);
        assert_eq!(first.attempts(&first_url), 1);
        assert!(ids
            .iter()
            .all(|id| first.attempts(&dataset_api_url(id)) == 0));

        let prefix = format!("unavailable/listing-second-{status}");
        let (ids, mut responses) = dataset_responses(&prefix, 2);
        let next_url = "https://huggingface.co/api/datasets?search=robots&page=2";
        let mut first_page = response(200, listing(&[&ids[0]]));
        first_page.headers = vec![("link".to_owned(), format!("<{next_url}>; rel=\"next\""))];
        responses.insert(first_url.clone(), first_page);
        let second = run_case(
            &format!("listing-second-{status}"),
            &dataset_definition(2),
            responses,
            2,
            SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
            move |url, _| (url == next_url).then(|| Ok(response(status, "unavailable"))),
        );
        assert_fatal_without_output(&second, status);
        assert_eq!(second.attempts(&first_url), 1);
        assert_eq!(
            second.attempts("https://huggingface.co/api/datasets?search=robots&page=2"),
            1
        );
        assert!(ids
            .iter()
            .all(|id| second.attempts(&dataset_api_url(id)) == 0));
    }
}

#[test]
fn authenticated_github_listing_unavailable_statuses_fail_closed() {
    for status in [401, 403, 404] {
        let mut responses = base_responses();
        serve_menagerie_root(&mut responses, &[]);
        let target = github_repositories_query_url("robots", 1);
        let hook_target = target.clone();
        let run = run_case(
            &format!("github-listing-{status}"),
            &github_definition(),
            responses,
            1,
            SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
            move |url, _| (url == hook_target).then(|| Ok(response(status, "unavailable"))),
        );
        assert_fatal_without_output(&run, status);
        assert_eq!(run.attempts(&target), 1);
        assert!(run.sends_token(&target));
    }
}

#[test]
fn hf_dataset_api_500_still_aborts_and_stops_later_windows() {
    let count = 8;
    let prefix = "unavailable/server-error";
    let (ids, responses) = dataset_responses(prefix, count);
    let target = dataset_api_url(&ids[1]);
    let hook_target = target.clone();
    let later_calls = Arc::new(AtomicUsize::new(0));
    let hook_later = Arc::clone(&later_calls);
    let run = run_case(
        "server-error",
        &dataset_definition(count),
        responses,
        2,
        SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
        move |url, _| {
            if dataset_api_index(url, prefix).is_some_and(|index| index >= 2) {
                hook_later.fetch_add(1, Ordering::SeqCst);
            }
            (url == hook_target).then(|| Ok(response(500, "server error")))
        },
    );

    assert_fatal_without_output(&run, 500);
    assert_eq!(run.attempts(&target), 1);
    assert_eq!(later_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn authenticated_github_repository_item_unavailable_statuses_skip_the_repository() {
    let repo = "unavailable-gh/asset";
    for status in [401, 403, 404] {
        let mut responses = base_responses();
        serve_menagerie_root(&mut responses, &[]);
        let listing = github_repositories_query_url("robots", 1);
        responses.insert(
            listing.clone(),
            response(200, format!(r#"{{"items":[{{"full_name":"{repo}"}}]}}"#)),
        );
        let target = format!("https://api.github.com/repos/{repo}/commits/HEAD");
        responses.insert(target.clone(), response(status, "unavailable"));
        let run = run_case(
            &format!("github-item-{status}"),
            &github_definition(),
            responses,
            1,
            SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
            |_, _| None,
        );
        let expected = vec![unavailable_note(repo, &target)];
        assert_eq!(
            run.result
                .as_ref()
                .unwrap_or_else(|error| panic!("GitHub item {status} must skip: {error}")),
            &expected
        );
        assert_eq!(
            read_skipped_table(&run.out).expect("read GitHub item skip"),
            expected
        );
        assert_eq!(run.unavailable_item_skips(), 1);
        assert_eq!(run.attempts(&listing), 1);
        assert_eq!(run.attempts(&target), 1);
        assert!(run.sends_token(&target));
    }
}
