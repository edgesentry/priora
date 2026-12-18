use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::live::TempDirGuard;
use crate::parquet::read_table;
use crate::scheduled::{
    scheduled_search_write_parquet_with_definition, ScheduledDefinition, ScheduledMenagerie,
    ScheduledQuery, SCHEDULED_MAX_TIMEOUT_SKIPS, SCHEDULED_REQUEST_CAP,
    SCHEDULED_TIMEOUT_MAX_RETRIES,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, timeout_error,
    ScheduledContextGuard, ScheduledResponse, ScheduledResponseHookGuard,
};
use crate::scheduled_parallel::{
    override_scheduled_fetch_window_size, override_scheduled_timeout_skip_cap,
    with_scheduled_context, ScheduledFetchWindowGuard, ScheduledTimeoutSkipCapGuard,
};
use crate::skipped::{read_skipped_table, SkipReason, SkippedCandidate};

use super::scheduled_support::*;

const DATASET_SHA: &str = DATASET_SHA_FOR_TESTS;
const MODEL_SHA: &str = "7777777777777777777777777777777777777777";

struct TimeoutRun {
    out: String,
    result: Result<Vec<SkippedCandidate>, String>,
    attempts: Arc<Mutex<BTreeMap<String, usize>>>,
    log: Arc<Mutex<Vec<String>>>,
    time: SharedTime,
    _response_guard: ScheduledResponseHookGuard,
    _context_guard: ScheduledContextGuard,
    _window_guard: ScheduledFetchWindowGuard,
    _cap_guard: ScheduledTimeoutSkipCapGuard,
    _out_guard: TempDirGuard,
}

impl TimeoutRun {
    fn attempts(&self, url: &str) -> usize {
        self.attempts.lock().unwrap().get(url).copied().unwrap_or(0)
    }

    fn requests(&self) -> usize {
        with_scheduled_context(|context| context.requests).expect("scheduled context")
    }

    fn timeout_skips(&self) -> usize {
        with_scheduled_context(|context| context.timeout_skips).expect("scheduled context")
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

fn listing_url(count: usize) -> String {
    format!(
        "https://huggingface.co/api/datasets?search=robots&limit={count}&sort=downloads&direction=-1"
    )
}

fn dataset_api_url(id: &str) -> String {
    format!("https://huggingface.co/api/datasets/{id}")
}

fn metadata_url(id: &str, name: &str) -> String {
    format!("https://huggingface.co/datasets/{id}/resolve/{DATASET_SHA}/{name}")
}

fn dataset_ids(prefix: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("{prefix}-{index:02}"))
        .collect()
}

fn dataset_responses(prefix: &str, count: usize) -> (Vec<String>, ResponseMap) {
    let ids = dataset_ids(prefix, count);
    let refs = ids.iter().map(String::as_str).collect::<Vec<_>>();
    let mut responses = base_responses();
    serve_menagerie_root(&mut responses, &[]);
    responses.insert(listing_url(count), response(200, listing(&refs)));
    for id in &ids {
        serve_dataset(&mut responses, id, Some("{}"), None);
    }
    (ids, responses)
}

fn model_definition() -> ScheduledDefinition {
    let mut definition = dataset_definition(1);
    definition.hf_datasets.clear();
    definition.hf_models = vec![ScheduledQuery {
        query: "robots".to_owned(),
        limit: 1,
    }];
    definition
}

fn model_responses(id: &str) -> ResponseMap {
    let mut responses = base_responses();
    serve_menagerie_root(&mut responses, &[]);
    responses.insert(
        "https://huggingface.co/api/models?search=robots&limit=1&sort=downloads&direction=-1"
            .to_owned(),
        response(200, listing(&[id])),
    );
    responses.insert(
        format!("https://huggingface.co/api/models/{id}"),
        response(200, format!(r#"{{"sha":"{MODEL_SHA}"}}"#)),
    );
    responses.insert(
        format!("https://huggingface.co/{id}/resolve/{MODEL_SHA}/README.md"),
        response(200, "---\nlicense: apache-2.0\n---\n# Model\n"),
    );
    responses
}

fn dataset_index(url: &str, prefix: &str) -> Option<usize> {
    let id = url.strip_prefix("https://huggingface.co/api/datasets/")?;
    if !id.starts_with(prefix) {
        return None;
    }
    id.rsplit('-').next()?.parse().ok()
}

fn collected_ids(out: &str, prefix: &str) -> Vec<String> {
    read_table(&format!("{out}/nodes.parquet"))
        .expect("timeout test nodes")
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
    timeout_skip_cap: usize,
    intercept: impl Fn(&str, usize) -> Option<Result<ScheduledResponse, String>> + Send + Sync + 'static,
) -> TimeoutRun {
    let out = format!(
        "{}/priora-scheduled-timeouts-{tag}-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let out_guard = TempDirGuard(out.clone());
    let attempts = Arc::new(Mutex::new(BTreeMap::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let hook_attempts = Arc::clone(&attempts);
    let hook_log = Arc::clone(&log);
    let response_guard = install_scheduled_response_hook(move |url, _| {
        hook_log.lock().unwrap().push(url.to_owned());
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
            .ok_or_else(|| format!("error: no scheduled timeout test response for '{url}'"))
    });
    let time = fake_time();
    let context_guard = install_scheduled_context(fake_context(
        "scheduled-timeout-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let window_guard = override_scheduled_fetch_window_size(window_size);
    let cap_guard = override_scheduled_timeout_skip_cap(timeout_skip_cap);
    let result = scheduled_search_write_parquet_with_definition(&out, definition);
    TimeoutRun {
        out,
        result,
        attempts,
        log,
        time,
        _response_guard: response_guard,
        _context_guard: context_guard,
        _window_guard: window_guard,
        _cap_guard: cap_guard,
        _out_guard: out_guard,
    }
}

#[test]
fn transient_item_timeout_recovers_and_counts_every_attempt() {
    assert_eq!(SCHEDULED_TIMEOUT_MAX_RETRIES, 2);
    assert_eq!(SCHEDULED_MAX_TIMEOUT_SKIPS, 25);
    let prefix = "timeouts/transient";
    let (ids, responses) = dataset_responses(prefix, 1);
    let target = dataset_api_url(&ids[0]);
    let hook_target = target.clone();
    let run = run_case(
        "transient",
        &dataset_definition(1),
        responses,
        1,
        SCHEDULED_MAX_TIMEOUT_SKIPS,
        move |url, attempt| (url == hook_target && attempt <= 2).then(|| Err(timeout_error(url))),
    );

    let notes = run.result.as_ref().expect("transient timeout must recover");
    assert!(notes.is_empty());
    assert!(read_skipped_table(&run.out)
        .expect("read transient skips")
        .is_empty());
    assert_eq!(collected_ids(&run.out, prefix), ids);
    assert_eq!(run.attempts(&target), 3);
    assert_eq!(run.time.lock().unwrap().sleeps, [1, 2]);
    assert_eq!(run.attempts.lock().unwrap().values().sum::<usize>(), 25);
    assert_eq!(run.log.lock().unwrap().len(), 25);
    assert_eq!(run.requests(), 25);
    assert_eq!(run.timeout_skips(), 0);
}

#[test]
fn persistent_item_timeout_skips_one_item_across_original_window_order() {
    let count = 10;
    let prefix = "timeouts/persistent";
    let (ids, responses) = dataset_responses(prefix, count);
    let target = dataset_api_url(&ids[1]);
    let hook_target = target.clone();
    let run = run_case(
        "persistent",
        &dataset_definition(count),
        responses,
        3,
        SCHEDULED_MAX_TIMEOUT_SKIPS,
        move |url, _| (url == hook_target).then(|| Err(timeout_error(url))),
    );

    let notes = run
        .result
        .as_ref()
        .expect("one persistent item timeout must be skipped")
        .clone();
    let expected = vec![
        SkippedCandidate::new(&ids[1], &target, SkipReason::TimedOutRemoteRequest)
            .expect("persistent timeout note"),
    ];
    assert_eq!(notes, expected);
    assert_eq!(
        read_skipped_table(&run.out).expect("read timeout skip"),
        expected
    );
    assert_eq!(notes[0].reason.as_str(), "timed_out_remote_request");
    let remaining = ids
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != 1)
        .map(|(_, id)| id.clone())
        .collect::<Vec<_>>();
    assert_eq!(collected_ids(&run.out, prefix), remaining);
    assert_eq!(run.attempts(&target), 3);
    assert_eq!(run.time.lock().unwrap().sleeps, [1, 2]);
    assert_eq!(run.timeout_skips(), 1);
}

#[test]
fn every_dataset_metadata_timeout_is_not_a_missing_file_skip() {
    let prefix = "timeouts/metadata";
    for name in ["README.md", "meta/info.json", "meta/tasks.parquet"] {
        let (ids, responses) = dataset_responses(prefix, 1);
        let target = metadata_url(&ids[0], name);
        let hook_target = target.clone();
        let tag = name.replace('/', "-");
        let run = run_case(
            &tag,
            &dataset_definition(1),
            responses,
            1,
            SCHEDULED_MAX_TIMEOUT_SKIPS,
            move |url, _| (url == hook_target).then(|| Err(timeout_error(url))),
        );

        let notes = run
            .result
            .as_ref()
            .unwrap_or_else(|error| panic!("{name} timeout must be skipped: {error}"))
            .clone();
        let expected =
            vec![
                SkippedCandidate::new(&ids[0], &target, SkipReason::TimedOutRemoteRequest)
                    .expect("metadata timeout note"),
            ];
        assert_eq!(notes, expected, "wrong skip for {name}");
        assert_ne!(notes[0].reason, SkipReason::MissingMetadataFile);
        assert_eq!(
            read_skipped_table(&run.out).expect("read metadata skip"),
            notes
        );
        assert!(collected_ids(&run.out, prefix).is_empty());
        assert_eq!(run.attempts(&target), 3, "wrong attempts for {name}");
        assert_eq!(run.time.lock().unwrap().sleeps, [1, 2]);
    }
}

#[test]
fn model_api_and_card_timeouts_skip_the_model_with_the_timeout_reason() {
    for kind in ["api", "card"] {
        let id = format!("timeouts/model-{kind}");
        let responses = model_responses(&id);
        let api_url = format!("https://huggingface.co/api/models/{id}");
        let card_url = format!("https://huggingface.co/{id}/resolve/{MODEL_SHA}/README.md");
        let target = if kind == "api" { api_url } else { card_url };
        let hook_target = target.clone();
        let run = run_case(
            &format!("model-{kind}"),
            &model_definition(),
            responses,
            1,
            SCHEDULED_MAX_TIMEOUT_SKIPS,
            move |url, _| (url == hook_target).then(|| Err(timeout_error(url))),
        );

        let notes = run
            .result
            .as_ref()
            .unwrap_or_else(|error| panic!("model {kind} timeout must be skipped: {error}"))
            .clone();
        let expected = vec![
            SkippedCandidate::new(&id, &target, SkipReason::TimedOutRemoteRequest)
                .expect("model timeout note"),
        ];
        assert_eq!(notes, expected);
        assert_eq!(
            read_skipped_table(&run.out).expect("read model skip"),
            notes
        );
        assert!(collected_ids(&run.out, "timeouts/model").is_empty());
        assert_eq!(run.attempts(&target), 3);
        assert_eq!(run.time.lock().unwrap().sleeps, [1, 2]);
    }
}

#[test]
fn listing_timeouts_fail_closed_on_first_and_later_pages_without_retries() {
    let prefix = "timeouts/listing-first";
    let (_ids, responses) = dataset_responses(prefix, 2);
    let first_url = listing_url(2);
    let hook_first = first_url.clone();
    let first = run_case(
        "listing-first",
        &dataset_definition(2),
        responses,
        2,
        SCHEDULED_MAX_TIMEOUT_SKIPS,
        move |url, _| (url == hook_first).then(|| Err(timeout_error(url))),
    );
    assert!(first
        .result
        .as_ref()
        .expect_err("page one must fail")
        .contains("timed out"));
    assert_eq!(first.attempts(&first_url), 1);
    assert!(first.time.lock().unwrap().sleeps.is_empty());
    assert!(dataset_ids(prefix, 2)
        .iter()
        .all(|id| first.attempts(&dataset_api_url(id)) == 0));
    assert!(!Path::new(&first.out).exists());

    let prefix = "timeouts/listing-second";
    let (ids, mut responses) = dataset_responses(prefix, 2);
    let next_url = "https://huggingface.co/api/datasets?search=robots&page=2";
    let mut first_page = response(200, listing(&[&ids[0]]));
    first_page.headers = vec![("link".to_owned(), format!("<{next_url}>; rel=\"next\""))];
    responses.insert(first_url.clone(), first_page);
    let second = run_case(
        "listing-second",
        &dataset_definition(2),
        responses,
        2,
        SCHEDULED_MAX_TIMEOUT_SKIPS,
        move |url, _| (url == next_url).then(|| Err(timeout_error(url))),
    );
    assert!(second
        .result
        .as_ref()
        .expect_err("a later listing timeout must fail")
        .contains("timed out"));
    assert_eq!(second.attempts(&first_url), 1);
    assert_eq!(second.attempts(next_url), 1);
    assert!(second.time.lock().unwrap().sleeps.is_empty());
    assert!(ids
        .iter()
        .all(|id| second.attempts(&dataset_api_url(id)) == 0));
    assert!(!Path::new(&second.out).exists());
}

#[test]
fn non_timeout_transport_error_does_not_retry_or_start_later_windows() {
    let count = 12;
    let prefix = "timeouts/fatal";
    let (ids, responses) = dataset_responses(prefix, count);
    let target = dataset_api_url(&ids[0]);
    let hook_target = target.clone();
    let api_calls = Arc::new(AtomicUsize::new(0));
    let later_calls = Arc::new(AtomicUsize::new(0));
    let hook_calls = Arc::clone(&api_calls);
    let hook_later = Arc::clone(&later_calls);
    let run = run_case(
        "fatal",
        &dataset_definition(count),
        responses,
        4,
        SCHEDULED_MAX_TIMEOUT_SKIPS,
        move |url, _| {
            if let Some(index) = dataset_index(url, prefix) {
                hook_calls.fetch_add(1, Ordering::SeqCst);
                if index >= 4 {
                    hook_later.fetch_add(1, Ordering::SeqCst);
                }
            }
            (url == hook_target)
                .then(|| Err(format!("error: cannot fetch '{url}': curl exited 60")))
        },
    );

    let error = run.result.as_ref().expect_err("curl exit 60 must abort");
    assert!(error.contains("curl exited 60"), "{error}");
    assert_eq!(run.attempts(&target), 1);
    assert!(api_calls.load(Ordering::SeqCst) <= 4);
    assert_eq!(later_calls.load(Ordering::SeqCst), 0);
    assert!(run.time.lock().unwrap().sleeps.is_empty());
    assert_eq!(run.timeout_skips(), 0);
    assert!(!Path::new(&run.out).exists());
}

#[test]
fn third_timeout_skip_beyond_cap_stops_all_later_windows() {
    let count = 8;
    let prefix = "timeouts/cap";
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
            if dataset_index(url, prefix).is_some_and(|index| index >= 4) {
                hook_later.fetch_add(1, Ordering::SeqCst);
            }
            hook_targets
                .iter()
                .any(|target| target == url)
                .then(|| Err(timeout_error(url)))
        },
    );

    let error = run
        .result
        .as_ref()
        .expect_err("third timeout skip must abort");
    assert!(error.contains("2-item timeout-skip cap"), "{error}");
    for target in &targets {
        assert_eq!(run.attempts(target), 3, "wrong attempts for {target}");
    }
    assert_eq!(later_calls.load(Ordering::SeqCst), 0);
    assert_eq!(run.timeout_skips(), 3);
    let sleeps = run.time.lock().unwrap().sleeps.clone();
    assert_eq!(sleeps.len(), 6);
    assert!(sleeps.iter().all(|wait| matches!(wait, 1 | 2)));
    assert!(!Path::new(&run.out).exists());
}
