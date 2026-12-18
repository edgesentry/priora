use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::live::TempDirGuard;
use crate::scheduled::{
    scheduled_search_write_parquet_with_definition, ScheduledDefinition, ScheduledMenagerie,
    ScheduledQuery, SCHEDULED_FETCH_CONCURRENCY, SCHEDULED_REQUEST_CAP,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, ScheduledResponse,
};
use crate::scheduled_parallel::{
    override_scheduled_fetch_window_size, scheduled_try_for_each_window, with_scheduled_context,
};
use crate::skipped::{read_skipped_table, SkipReason, SkippedCandidate};

use super::scheduled_support::*;

const DATASET_SHA: &str = DATASET_SHA_FOR_TESTS;
const MENAGERIE_HEAD: &str =
    "https://api.github.com/repos/google-deepmind/mujoco_menagerie/commits/HEAD";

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
        "{}/priora-scheduled-windows-{tag}-{}",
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
        .ok_or_else(|| format!("error: no scheduled window test response for '{url}'"))
}

fn dataset_api_index(url: &str, prefix: &str) -> Option<usize> {
    let id = url.strip_prefix("https://huggingface.co/api/datasets/")?;
    if !id.starts_with(prefix) {
        return None;
    }
    id.rsplit('-').next()?.parse().ok()
}

fn staged_pins_dir(required_id: &str) -> Option<PathBuf> {
    let prefix = format!("priora-scheduled-search-{}-", std::process::id());
    let required = Path::new("search/hf").join(required_id).join("README.md");
    for entry in fs::read_dir(std::env::temp_dir()).ok()?.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let pins = entry.path().join("pins");
        if pins.join(&required).is_file() {
            return Some(pins);
        }
    }
    None
}

fn snapshot_dataset_pins(ids: &[String]) -> BTreeMap<String, Vec<u8>> {
    let pins = staged_pins_dir(&ids[0]).expect("active scheduled pins directory");
    let mut snapshot = BTreeMap::new();
    for id in ids {
        for name in ["README.md", "info.json", "tasks.parquet"] {
            let relative = Path::new("search/hf").join(id).join(name);
            let path = pins.join(&relative);
            if path.is_file() {
                snapshot.insert(
                    relative.to_string_lossy().into_owned(),
                    fs::read(path).expect("read staged dataset pin"),
                );
            }
        }
    }
    snapshot
}

struct SuccessfulRun {
    out: String,
    notes: Vec<SkippedCandidate>,
    pins: BTreeMap<String, Vec<u8>>,
    _guard: TempDirGuard,
}

fn run_success(
    tag: &str,
    definition: &ScheduledDefinition,
    responses: ResponseMap,
    ids: &[String],
    window_size: usize,
) -> SuccessfulRun {
    let (out, guard) = output(tag);
    let pins = Arc::new(Mutex::new(BTreeMap::new()));
    let hook_pins = Arc::clone(&pins);
    let hook_ids = ids.to_vec();
    let _response = install_scheduled_response_hook(move |url, _| {
        if url == MENAGERIE_HEAD {
            *hook_pins.lock().unwrap() = snapshot_dataset_pins(&hook_ids);
        }
        serve(&responses, url)
    });
    let time = fake_time();
    let _context =
        install_scheduled_context(fake_context("window-token", SCHEDULED_REQUEST_CAP, &time));
    let _window = override_scheduled_fetch_window_size(window_size);
    let notes = scheduled_search_write_parquet_with_definition(&out, definition)
        .expect("windowed scheduled collection");
    assert_eq!(
        read_skipped_table(&out).expect("read windowed skipped rows"),
        notes
    );
    let pins = std::mem::take(&mut *pins.lock().unwrap());
    SuccessfulRun {
        out,
        notes,
        pins,
        _guard: guard,
    }
}

fn assert_same_file(left: &str, right: &str, name: &str) {
    let left_bytes = fs::read(format!("{left}/{name}")).expect("read left output");
    let right_bytes = fs::read(format!("{right}/{name}")).expect("read right output");
    assert!(
        left_bytes == right_bytes,
        "{name} differs between windowed and single-window runs"
    );
}

#[test]
fn multi_window_collection_matches_single_window_output_and_pin_bytes() {
    let count = 13;
    let prefix = "windows/equivalence";
    let (ids, mut responses) = dataset_responses(prefix, count);
    {
        let _window = override_scheduled_fetch_window_size(4);
        let mut applied = Vec::new();
        scheduled_try_for_each_window(
            &ids,
            |index, _| Ok(index),
            |index| {
                applied.push(index);
                Ok(())
            },
        )
        .expect("ordered window application");
        assert_eq!(applied, (0..count).collect::<Vec<_>>());
    }
    responses.insert(
        format!(
            "https://huggingface.co/datasets/{}/resolve/{DATASET_SHA}/meta/info.json",
            ids[5]
        ),
        response(404, "missing"),
    );
    responses.insert(
        format!(
            "https://huggingface.co/datasets/{}/resolve/{DATASET_SHA}/meta/info.json",
            ids[9]
        ),
        response(200, r#"{"robot_type":"so100_follower"}"#),
    );
    responses.insert(
        format!(
            "https://huggingface.co/datasets/{}/resolve/{DATASET_SHA}/meta/tasks.parquet",
            ids[2]
        ),
        bytes_response(200, sample_tasks_parquet_bytes(&["Pick up the red cube"])),
    );

    let windowed = run_success(
        "equivalence-windowed",
        &dataset_definition(count),
        responses.clone(),
        &ids,
        4,
    );
    let single = run_success(
        "equivalence-single",
        &dataset_definition(count),
        responses,
        &ids,
        count,
    );

    for name in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "skipped.parquet",
    ] {
        assert_same_file(&windowed.out, &single.out, name);
    }
    assert_eq!(windowed.notes, single.notes);
    assert_eq!(windowed.notes.len(), 1);
    assert_eq!(windowed.notes[0].reason, SkipReason::MissingMetadataFile);
    assert_eq!(windowed.pins, single.pins);
    assert_eq!(windowed.pins.len(), (count - 1) * 2 + 1);
}

#[test]
fn first_window_pins_are_on_disk_before_the_second_window_starts() {
    let count = 12;
    let prefix = "windows/flush";
    let (ids, responses) = dataset_responses(prefix, count);
    let later_fetch_seen = Arc::new(AtomicBool::new(false));
    let first_window_flushed = Arc::new(AtomicBool::new(false));
    let hook_seen = Arc::clone(&later_fetch_seen);
    let hook_flushed = Arc::clone(&first_window_flushed);
    let hook_ids = ids.clone();
    let _response = install_scheduled_response_hook(move |url, _| {
        if dataset_api_index(url, prefix).is_some_and(|index| index >= 4)
            && !hook_seen.swap(true, Ordering::SeqCst)
        {
            let flushed = staged_pins_dir(&hook_ids[0]).is_some_and(|pins| {
                hook_ids[..4].iter().all(|id| {
                    ["README.md", "info.json"]
                        .iter()
                        .all(|name| pins.join("search/hf").join(id).join(name).is_file())
                })
            });
            hook_flushed.store(flushed, Ordering::SeqCst);
        }
        serve(&responses, url)
    });
    let time = fake_time();
    let _context =
        install_scheduled_context(fake_context("flush-token", SCHEDULED_REQUEST_CAP, &time));
    let _window = override_scheduled_fetch_window_size(4);
    let (out, _guard) = output("flush");
    scheduled_search_write_parquet_with_definition(&out, &dataset_definition(count))
        .expect("flushed scheduled collection");

    assert!(later_fetch_seen.load(Ordering::SeqCst));
    assert!(
        first_window_flushed.load(Ordering::SeqCst),
        "window zero pins were not flushed before window one began"
    );
}

#[test]
fn fatal_transport_error_stops_claims_within_window_and_all_later_windows() {
    let count = 24;
    let prefix = "windows/fatal";
    let (ids, responses) = dataset_responses(prefix, count);
    let api_calls = Arc::new(AtomicUsize::new(0));
    let later_calls = Arc::new(AtomicUsize::new(0));
    let hook_calls = Arc::clone(&api_calls);
    let hook_later = Arc::clone(&later_calls);
    let fatal_url = format!("https://huggingface.co/api/datasets/{}", ids[0]);
    let fatal_seen = Arc::new(AtomicBool::new(false));
    let hook_fatal_seen = Arc::clone(&fatal_seen);
    let _response = install_scheduled_response_hook(move |url, _| {
        if let Some(index) = dataset_api_index(url, prefix) {
            hook_calls.fetch_add(1, Ordering::SeqCst);
            if index >= 16 {
                hook_later.fetch_add(1, Ordering::SeqCst);
            }
            if index > 0 {
                // Hold every other item until item zero has failed, so the
                // stop flag is set before any worker can claim a second item.
                for _ in 0..200 {
                    if hook_fatal_seen.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        if url == fatal_url {
            hook_fatal_seen.store(true, Ordering::SeqCst);
            return Err("error: simulated scheduled window fatal transport failure".to_owned());
        }
        serve(&responses, url)
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context(
        "fatal-window-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let _window = override_scheduled_fetch_window_size(16);
    let (out, _guard) = output("fatal");
    let error = scheduled_search_write_parquet_with_definition(&out, &dataset_definition(count))
        .expect_err("fatal transport error must abort collection");

    assert!(
        error.contains("simulated scheduled window fatal"),
        "{error}"
    );
    let calls = api_calls.load(Ordering::SeqCst);
    assert!(
        calls > 0 && calls < count,
        "unexpected item fetch count {calls}"
    );
    assert!(
        calls <= SCHEDULED_FETCH_CONCURRENCY,
        "workers claimed {calls} items after item zero failed immediately"
    );
    assert_eq!(later_calls.load(Ordering::SeqCst), 0);
    assert!(!Path::new(&out).exists());
}

#[test]
fn budget_exhaustion_in_first_window_prevents_all_later_item_fetches() {
    let count = 12;
    let prefix = "windows/budget";
    let (_ids, responses) = dataset_responses(prefix, count);
    let api_calls = Arc::new(AtomicUsize::new(0));
    let later_calls = Arc::new(AtomicUsize::new(0));
    let selected_budget = Arc::new(AtomicUsize::new(0));
    let hook_calls = Arc::clone(&api_calls);
    let hook_later = Arc::clone(&later_calls);
    let hook_budget = Arc::clone(&selected_budget);
    let hook_listing = listing_url(count);
    let _response = install_scheduled_response_hook(move |url, _| {
        if url == hook_listing {
            with_scheduled_context(|context| {
                let budget = context.requests + 1;
                context.request_budget = budget;
                hook_budget.store(budget, Ordering::SeqCst);
            })
            .expect("scheduled context in response hook");
        }
        if let Some(index) = dataset_api_index(url, prefix) {
            hook_calls.fetch_add(1, Ordering::SeqCst);
            if index >= 4 {
                hook_later.fetch_add(1, Ordering::SeqCst);
            }
        }
        serve(&responses, url)
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context(
        "budget-window-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let _window = override_scheduled_fetch_window_size(4);
    let (out, _guard) = output("budget");
    let error = scheduled_search_write_parquet_with_definition(&out, &dataset_definition(count))
        .expect_err("request budget must abort collection");

    let budget = selected_budget.load(Ordering::SeqCst);
    assert!(budget > 0);
    assert!(
        error.contains(&format!("{budget}-request HTTP budget")),
        "{error}"
    );
    let calls = api_calls.load(Ordering::SeqCst);
    assert_eq!(calls, 1);
    assert!(calls < count);
    assert_eq!(later_calls.load(Ordering::SeqCst), 0);
    assert!(!Path::new(&out).exists());
}
