use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::live::TempDirGuard;
use crate::parquet::read_table;
use crate::scheduled::{
    scheduled_search_write_parquet_with_definition, ScheduledDefinition, ScheduledMenagerie,
    ScheduledQuery, SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS, SCHEDULED_REQUEST_CAP,
    SCHEDULED_TIMEOUT_MAX_RETRIES,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, transient_transport_error,
    ScheduledContextGuard, ScheduledResponse, ScheduledResponseHookGuard,
};
use crate::scheduled_parallel::{
    override_scheduled_fetch_window_size, override_scheduled_transient_transport_skip_cap,
    with_scheduled_context, ScheduledFetchWindowGuard, ScheduledTransientTransportSkipCapGuard,
};
use crate::skipped::{read_skipped_table, SkipReason, SkippedCandidate};

use super::scheduled_support::*;

const DATASET_SHA: &str = DATASET_SHA_FOR_TESTS;
const MODEL_SHA: &str = "7777777777777777777777777777777777777777";

struct TransportRun {
    out: String,
    result: Result<Vec<SkippedCandidate>, String>,
    attempts: Arc<Mutex<BTreeMap<String, usize>>>,
    log: Arc<Mutex<Vec<(String, bool)>>>,
    time: SharedTime,
    _response_guard: ScheduledResponseHookGuard,
    _context_guard: ScheduledContextGuard,
    _window_guard: ScheduledFetchWindowGuard,
    _cap_guard: ScheduledTransientTransportSkipCapGuard,
    _out_guard: TempDirGuard,
}

impl TransportRun {
    fn attempts(&self, url: &str) -> usize {
        self.attempts.lock().unwrap().get(url).copied().unwrap_or(0)
    }

    fn attempt_sum(&self) -> usize {
        self.attempts.lock().unwrap().values().sum()
    }

    fn requests(&self) -> usize {
        with_scheduled_context(|context| context.requests).expect("scheduled context")
    }

    fn transient_transport_skips(&self) -> usize {
        with_scheduled_context(|context| context.transient_transport_skips)
            .expect("scheduled context")
    }

    fn assert_hf_attempts_are_tokenless(&self) {
        assert!(self
            .log
            .lock()
            .unwrap()
            .iter()
            .filter(|(url, _)| url.starts_with("https://huggingface.co/"))
            .all(|(_, sends_token)| !sends_token));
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

fn model_definition() -> ScheduledDefinition {
    let mut definition = dataset_definition(1);
    definition.hf_datasets.clear();
    definition.hf_models = vec![ScheduledQuery {
        query: "robots".to_owned(),
        limit: 1,
    }];
    definition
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

fn model_api_url(id: &str) -> String {
    format!("https://huggingface.co/api/models/{id}")
}

fn model_card_url(id: &str) -> String {
    format!("https://huggingface.co/{id}/resolve/{MODEL_SHA}/README.md")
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

fn model_responses(id: &str) -> ResponseMap {
    let mut responses = base_responses();
    serve_menagerie_root(&mut responses, &[]);
    responses.insert(
        "https://huggingface.co/api/models?search=robots&limit=1&sort=downloads&direction=-1"
            .to_owned(),
        response(200, listing(&[id])),
    );
    responses.insert(
        model_api_url(id),
        response(200, format!(r#"{{"sha":"{MODEL_SHA}"}}"#)),
    );
    responses.insert(
        model_card_url(id),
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
        .expect("transport test nodes")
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
    transient_transport_skip_cap: usize,
    intercept: impl Fn(&str, usize) -> Option<Result<ScheduledResponse, String>> + Send + Sync + 'static,
) -> TransportRun {
    let out = format!(
        "{}/priora-scheduled-transport-{tag}-{}",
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
            .ok_or_else(|| format!("error: no scheduled transport test response for '{url}'"))
    });
    let time = fake_time();
    let context_guard = install_scheduled_context(fake_context(
        "scheduled-transport-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let window_guard = override_scheduled_fetch_window_size(window_size);
    let cap_guard = override_scheduled_transient_transport_skip_cap(transient_transport_skip_cap);
    let result = scheduled_search_write_parquet_with_definition(&out, definition);
    TransportRun {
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

fn transport_note(id: &str, url: &str) -> SkippedCandidate {
    SkippedCandidate::new(id, url, SkipReason::TransientTransportError).expect("transport note")
}

fn assert_recovered(run: &TransportRun, target: &str, ids: &[String], prefix: &str) {
    assert!(run
        .result
        .as_ref()
        .expect("transient transport failure must recover")
        .is_empty());
    assert_eq!(collected_ids(&run.out, prefix), ids);
    assert_eq!(run.attempts(target), 3);
    assert_eq!(run.time.lock().unwrap().sleeps, [1, 2]);
    assert_eq!(run.requests(), run.attempt_sum());
    assert_eq!(run.log.lock().unwrap().len(), run.attempt_sum());
    assert_eq!(run.transient_transport_skips(), 0);
    run.assert_hf_attempts_are_tokenless();
}

#[test]
fn every_transient_curl_exit_recovers_a_dataset_api_item() {
    assert_eq!(SCHEDULED_TIMEOUT_MAX_RETRIES, 2);
    for exit_code in [6, 7, 35, 52, 56] {
        let prefix = format!("transport/recover-api-{exit_code}");
        let (ids, responses) = dataset_responses(&prefix, 1);
        let target = dataset_api_url(&ids[0]);
        let hook_target = target.clone();
        let run = run_case(
            &format!("recover-api-{exit_code}"),
            &dataset_definition(1),
            responses,
            1,
            SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS,
            move |url, attempt| {
                (url == hook_target && attempt <= 2).then(|| Err(transient_transport_error(url)))
            },
        );
        assert_recovered(&run, &target, &ids, &prefix);
    }
}

#[test]
fn transient_metadata_failure_recovers_and_counts_all_three_attempts() {
    let prefix = "transport/recover-metadata";
    let (ids, responses) = dataset_responses(prefix, 1);
    let target = metadata_url(&ids[0], "meta/info.json");
    let hook_target = target.clone();
    let run = run_case(
        "recover-metadata",
        &dataset_definition(1),
        responses,
        1,
        SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS,
        move |url, attempt| {
            (url == hook_target && attempt <= 2).then(|| Err(transient_transport_error(url)))
        },
    );
    assert_recovered(&run, &target, &ids, prefix);
}

#[test]
fn non_transient_curl_exits_abort_without_retries_or_later_windows() {
    for exit_code in [3, 60] {
        let count = 12;
        let prefix = format!("transport/fatal-{exit_code}");
        let (ids, responses) = dataset_responses(&prefix, count);
        let target = dataset_api_url(&ids[0]);
        let hook_target = target.clone();
        let later_calls = Arc::new(AtomicUsize::new(0));
        let hook_later = Arc::clone(&later_calls);
        let run = run_case(
            &format!("fatal-{exit_code}"),
            &dataset_definition(count),
            responses,
            4,
            SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS,
            move |url, _| {
                if dataset_index(url, &prefix).is_some_and(|index| index >= 4) {
                    hook_later.fetch_add(1, Ordering::SeqCst);
                }
                (url == hook_target).then(|| {
                    Err(format!(
                        "error: cannot fetch '{url}': curl exited exit status: {exit_code}"
                    ))
                })
            },
        );

        let error = run.result.as_ref().expect_err("curl exit must abort");
        assert!(
            error.contains(&format!("exit status: {exit_code}")),
            "{error}"
        );
        assert_eq!(run.attempts(&target), 1);
        assert_eq!(later_calls.load(Ordering::SeqCst), 0);
        assert!(run.time.lock().unwrap().sleeps.is_empty());
        assert_eq!(run.transient_transport_skips(), 0);
        assert!(!Path::new(&run.out).exists());
    }
}

#[test]
fn exhausted_listing_transport_failures_abort_on_first_and_later_pages() {
    for page in [1, 2] {
        let prefix = format!("transport/listing-{page}");
        let (ids, mut responses) = dataset_responses(&prefix, 2);
        let first_url = listing_url(2);
        let next_url = "https://huggingface.co/api/datasets?search=robots&page=2".to_owned();
        if page == 2 {
            let mut first_page = response(200, listing(&[&ids[0]]));
            first_page.headers = vec![("link".to_owned(), format!("<{next_url}>; rel=\"next\""))];
            responses.insert(first_url.clone(), first_page);
        }
        let target = if page == 1 { &first_url } else { &next_url };
        let hook_target = target.clone();
        let run = run_case(
            &format!("listing-{page}"),
            &dataset_definition(2),
            responses,
            2,
            SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS,
            move |url, _| (url == hook_target).then(|| Err(transient_transport_error(url))),
        );

        let error = run.result.as_ref().expect_err("listing must abort");
        assert!(error.contains("transient transport error"), "{error}");
        assert_eq!(run.attempts(target), 3);
        assert_eq!(run.attempts(&first_url), if page == 1 { 3 } else { 1 });
        assert_eq!(run.time.lock().unwrap().sleeps, [1, 2]);
        assert!(ids.iter().all(|id| run.attempts(&dataset_api_url(id)) == 0));
        assert_eq!(run.transient_transport_skips(), 0);
        assert!(!Path::new(&run.out).exists());
        run.assert_hf_attempts_are_tokenless();
    }
}

#[test]
fn exhausted_item_transport_failure_skips_one_item_and_preserves_window_order() {
    let count = 10;
    let prefix = "transport/persistent";
    let (ids, responses) = dataset_responses(prefix, count);
    let target = dataset_api_url(&ids[1]);
    let hook_target = target.clone();
    let run = run_case(
        "persistent",
        &dataset_definition(count),
        responses,
        3,
        SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS,
        move |url, _| (url == hook_target).then(|| Err(transient_transport_error(url))),
    );

    let expected = vec![transport_note(&ids[1], &target)];
    assert_eq!(
        run.result.as_ref().expect("one item must be skipped"),
        &expected
    );
    assert_eq!(
        read_skipped_table(&run.out).expect("read transport skip"),
        expected
    );
    assert_eq!(expected[0].reason.as_str(), "transient_transport_error");
    let remaining = ids
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != 1)
        .map(|(_, id)| id.clone())
        .collect::<Vec<_>>();
    assert_eq!(collected_ids(&run.out, prefix), remaining);
    assert_eq!(run.attempts(&target), 3);
    assert!(ids
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != 1)
        .all(|(_, id)| run.attempts(&dataset_api_url(id)) == 1));
    assert_eq!(run.time.lock().unwrap().sleeps, [1, 2]);
    assert_eq!(run.transient_transport_skips(), 1);
    run.assert_hf_attempts_are_tokenless();
}

#[test]
fn exhausted_dataset_metadata_transport_failures_skip_the_whole_dataset() {
    for name in ["README.md", "meta/info.json", "meta/tasks.parquet"] {
        let prefix = format!("transport/metadata-{}", name.replace('/', "-"));
        let (ids, responses) = dataset_responses(&prefix, 1);
        let target = metadata_url(&ids[0], name);
        let hook_target = target.clone();
        let run = run_case(
            &format!("metadata-{}", name.replace('/', "-")),
            &dataset_definition(1),
            responses,
            1,
            SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS,
            move |url, _| (url == hook_target).then(|| Err(transient_transport_error(url))),
        );

        let expected = vec![transport_note(&ids[0], &target)];
        assert_eq!(
            run.result
                .as_ref()
                .unwrap_or_else(|error| panic!("{name} transport failure must skip: {error}")),
            &expected
        );
        assert_eq!(
            read_skipped_table(&run.out).expect("read metadata transport skip"),
            expected
        );
        assert!(collected_ids(&run.out, &prefix).is_empty());
        assert_eq!(run.attempts(&target), 3);
        assert_eq!(run.time.lock().unwrap().sleeps, [1, 2]);
        assert_eq!(run.transient_transport_skips(), 1);
    }
}

#[test]
fn exhausted_model_api_and_card_transport_failures_skip_the_model() {
    for kind in ["api", "card"] {
        let id = format!("transport/model-{kind}");
        let responses = model_responses(&id);
        let api_url = model_api_url(&id);
        let card_url = model_card_url(&id);
        let target = if kind == "api" { api_url } else { card_url };
        let hook_target = target.clone();
        let run = run_case(
            &format!("model-{kind}"),
            &model_definition(),
            responses,
            1,
            SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS,
            move |url, _| (url == hook_target).then(|| Err(transient_transport_error(url))),
        );

        let expected = vec![transport_note(&id, &target)];
        assert_eq!(
            run.result.as_ref().expect("model must be skipped"),
            &expected
        );
        assert_eq!(
            read_skipped_table(&run.out).expect("read model transport skip"),
            expected
        );
        assert!(collected_ids(&run.out, "transport/model").is_empty());
        assert_eq!(run.attempts(&target), 3);
        assert_eq!(run.time.lock().unwrap().sleeps, [1, 2]);
        assert_eq!(run.transient_transport_skips(), 1);
    }
}

#[test]
fn third_exhausted_item_beyond_cap_stops_later_windows_without_output() {
    assert_eq!(SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS, 25);
    let count = 8;
    let prefix = "transport/cap";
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
                .then(|| Err(transient_transport_error(url)))
        },
    );

    let error = run.result.as_ref().expect_err("third skip must abort");
    assert!(
        error.contains("2-item transient-transport-skip cap"),
        "{error}"
    );
    for target in &targets {
        assert_eq!(run.attempts(target), 3, "wrong attempts for {target}");
    }
    assert_eq!(later_calls.load(Ordering::SeqCst), 0);
    assert_eq!(run.transient_transport_skips(), 3);
    let sleeps = run.time.lock().unwrap().sleeps.clone();
    assert_eq!(sleeps.len(), 6);
    assert!(sleeps.iter().all(|wait| matches!(wait, 1 | 2)));
    assert!(!Path::new(&run.out).exists());
}

#[test]
fn curl_exit_codes_map_to_the_transient_timeout_and_oversized_markers() {
    use crate::scheduled_fetch::{curl_exit_error, is_timeout_error, is_transient_transport_error};
    let url = "https://huggingface.co/api/datasets/transport/exit-map";
    for code in [6, 7, 35, 52, 56] {
        let error = curl_exit_error(url, Some(code)).expect("transient exit maps to a marker");
        assert!(is_transient_transport_error(&error), "exit {code}: {error}");
        assert!(!is_timeout_error(&error), "exit {code}: {error}");
    }
    let timeout = curl_exit_error(url, Some(28)).expect("exit 28 maps to timeout");
    assert!(is_timeout_error(&timeout), "{timeout}");
    let oversized = curl_exit_error(url, Some(63)).expect("exit 63 maps to oversized");
    assert!(crate::scheduled_fetch::is_oversized_error(&oversized));
    for code in [Some(3), Some(22), Some(23), Some(60), Some(1), None] {
        assert_eq!(
            curl_exit_error(url, code),
            None,
            "exit {code:?} must stay raw"
        );
    }
}
