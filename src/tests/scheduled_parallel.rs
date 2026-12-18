use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::live::TempDirGuard;
use crate::parquet::read_table;
use crate::scheduled::{
    scheduled_search_write_parquet_with_definition, ScheduledDefinition, ScheduledMenagerie,
    ScheduledQuery, SCHEDULED_FETCH_CONCURRENCY, SCHEDULED_REQUEST_CAP,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, oversized_error, ScheduledResponse,
    ScheduledSource, SourceBudgets,
};
use crate::skipped::{read_skipped_table, SkipReason, SkippedCandidate};

use super::scheduled_support::*;

const DATASET_SHA: &str = DATASET_SHA_FOR_TESTS;

fn dataset_ids(prefix: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("{prefix}-{index:02}"))
        .collect()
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

fn output(tag: &str) -> (String, TempDirGuard) {
    let out = format!(
        "{}/priora-scheduled-parallel-{tag}-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let guard = TempDirGuard(out.clone());
    (out, guard)
}

fn serve(map: &ResponseMap, url: &str) -> Result<ScheduledResponse, String> {
    map.get(url)
        .cloned()
        .ok_or_else(|| format!("error: no parallel test response for '{url}'"))
}

struct FlightGuard<'a>(&'a AtomicUsize);

impl Drop for FlightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn start_flight<'a>(
    active: &'a AtomicUsize,
    maximum: &AtomicUsize,
    delay: Duration,
) -> FlightGuard<'a> {
    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
    maximum.fetch_max(current, Ordering::SeqCst);
    std::thread::sleep(delay);
    FlightGuard(active)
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
        .expect("parallel nodes")
        .iter()
        .filter_map(|row| {
            row.iter()
                .find(|(name, _)| name == "id")
                .and_then(|(_, value)| value.clone())
        })
        .filter(|id| id.starts_with(prefix))
        .collect()
}

#[test]
fn scheduled_collection_runs_bounded_concurrent_dataset_fetches() {
    let count = 16;
    let prefix = "parallel/concurrency";
    let (_ids, responses) = dataset_responses(prefix, count);
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let hook_active = Arc::clone(&active);
    let hook_maximum = Arc::clone(&maximum);
    let _response = install_scheduled_response_hook(move |url, _| {
        let _flight = dataset_api_index(url, prefix)
            .map(|_| start_flight(&hook_active, &hook_maximum, Duration::from_millis(20)));
        serve(&responses, url)
    });
    let time = fake_time();
    let _context =
        install_scheduled_context(fake_context("parallel-token", SCHEDULED_REQUEST_CAP, &time));
    let (out, _guard) = output("concurrency");
    scheduled_search_write_parquet_with_definition(&out, &dataset_definition(count))
        .expect("parallel scheduled collection");
    let maximum = maximum.load(Ordering::SeqCst);
    assert!(maximum > 1, "dataset requests never overlapped");
    assert!(maximum <= SCHEDULED_FETCH_CONCURRENCY);
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(collected_ids(&out, prefix).len(), count);
}

#[test]
fn out_of_order_dataset_completion_preserves_entry_and_skip_order() {
    let count = 16;
    let prefix = "ordered/reversed";
    let (ids, mut responses) = dataset_responses(prefix, count);
    let missing = [2, 7, 11];
    for index in missing {
        responses.insert(
            format!(
                "https://huggingface.co/datasets/{}/resolve/{DATASET_SHA}/meta/info.json",
                ids[index]
            ),
            response(404, "missing"),
        );
    }
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let hook_active = Arc::clone(&active);
    let hook_maximum = Arc::clone(&maximum);
    let _response = install_scheduled_response_hook(move |url, _| {
        let _flight = dataset_api_index(url, prefix).map(|index| {
            start_flight(
                &hook_active,
                &hook_maximum,
                Duration::from_millis(((count - index) * 2) as u64),
            )
        });
        serve(&responses, url)
    });
    let time = fake_time();
    let _context =
        install_scheduled_context(fake_context("ordered-token", SCHEDULED_REQUEST_CAP, &time));
    let (out, _guard) = output("reversed");
    let notes = scheduled_search_write_parquet_with_definition(&out, &dataset_definition(count))
        .expect("out-of-order scheduled collection");

    let expected_ids = ids
        .iter()
        .enumerate()
        .filter(|(index, _)| !missing.contains(index))
        .map(|(_, id)| id.clone())
        .collect::<Vec<_>>();
    assert_eq!(collected_ids(&out, prefix), expected_ids);
    let expected_notes = missing
        .into_iter()
        .map(|index| {
            SkippedCandidate::new(
                &ids[index],
                format!("https://huggingface.co/datasets/{}", ids[index]),
                SkipReason::MissingMetadataFile,
            )
            .expect("missing metadata note")
        })
        .collect::<Vec<_>>();
    assert_eq!(notes, expected_notes);
    assert_eq!(read_skipped_table(&out).expect("parallel skips"), notes);
    assert!(maximum.load(Ordering::SeqCst) > 1);
}

#[test]
fn concurrent_workers_never_overspend_total_or_huggingface_budgets() {
    let count = 16;
    let prefix = "budget/concurrent";
    let (_ids, responses) = dataset_responses(prefix, count);
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let log = Arc::new(Mutex::new(Vec::new()));
    let hook_active = Arc::clone(&active);
    let hook_maximum = Arc::clone(&maximum);
    let hook_log = Arc::clone(&log);
    let _response = install_scheduled_response_hook(move |url, sends_token| {
        hook_log.lock().unwrap().push((url.to_owned(), sends_token));
        let _flight = dataset_api_index(url, prefix)
            .map(|_| start_flight(&hook_active, &hook_maximum, Duration::from_millis(15)));
        serve(&responses, url)
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context_with_source_caps(
        "budget-parallel-token",
        40,
        SourceBudgets {
            huggingface: 18,
            github: 100,
            mujoco_menagerie: 100,
        },
        &time,
    ));
    let (out, _guard) = output("budget");
    let error = scheduled_search_write_parquet_with_definition(&out, &dataset_definition(count))
        .expect_err("small shared budgets must fail");
    assert!(
        error.contains("18-request huggingface HTTP budget"),
        "{error}"
    );
    let requests = log.lock().unwrap();
    let hf_requests = requests
        .iter()
        .filter(|(url, _)| ScheduledSource::for_url(url) == ScheduledSource::HuggingFace)
        .count();
    assert!(requests.len() <= 40);
    assert!(hf_requests <= 18);
    assert!(maximum.load(Ordering::SeqCst) > 1);
    assert!(!Path::new(&out).exists());
}

#[test]
fn parallel_oversized_remote_file_skips_only_that_dataset() {
    let count = 6;
    let prefix = "oversized/parallel";
    let (ids, responses) = dataset_responses(prefix, count);
    let oversized_url = format!("https://huggingface.co/api/datasets/{}", ids[2]);
    let hook_oversized = oversized_url.clone();
    let _response = install_scheduled_response_hook(move |url, _| {
        if url == hook_oversized {
            return Err(oversized_error(url));
        }
        serve(&responses, url)
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context(
        "oversized-parallel-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let (out, _guard) = output("oversized");
    let notes = scheduled_search_write_parquet_with_definition(&out, &dataset_definition(count))
        .expect("oversized item must not abort parallel collection");
    let expected =
        vec![
            SkippedCandidate::new(&ids[2], &oversized_url, SkipReason::OversizedRemoteFile)
                .expect("oversized note"),
        ];
    assert_eq!(notes, expected);
    let remaining = ids
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != 2)
        .map(|(_, id)| id.clone())
        .collect::<Vec<_>>();
    assert_eq!(collected_ids(&out, prefix), remaining);
}

#[test]
fn parallel_fatal_transport_error_aborts_collection() {
    let count = 6;
    let prefix = "fatal/parallel";
    let (ids, responses) = dataset_responses(prefix, count);
    let fatal_url = format!("https://huggingface.co/api/datasets/{}", ids[2]);
    let hook_fatal = fatal_url.clone();
    let _response = install_scheduled_response_hook(move |url, _| {
        if url == hook_fatal {
            return Err("error: simulated parallel fatal transport failure".to_owned());
        }
        serve(&responses, url)
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context(
        "fatal-parallel-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let (out, _guard) = output("fatal");
    let error = scheduled_search_write_parquet_with_definition(&out, &dataset_definition(count))
        .expect_err("fatal transport error must abort parallel collection");
    assert!(
        error.contains("simulated parallel fatal transport failure"),
        "{error}"
    );
    assert!(!Path::new(&out).exists());
}
