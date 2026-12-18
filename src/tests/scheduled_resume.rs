use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::bundle::bundle;
use crate::live::TempDirGuard;
use crate::parquet::read_table;
use crate::scheduled::{
    scheduled_search_write_parquet_with_state, ScheduledCollectionResult, ScheduledDefinition,
    ScheduledMenagerie, ScheduledQuery, ScheduledStopReason, SCHEDULED_REQUEST_CAP,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, ScheduledContextGuard,
    ScheduledResponse, ScheduledResponseHookGuard,
};
use crate::scheduled_parallel::override_scheduled_fetch_window_size;
use crate::search::github_repositories_query_url;
use crate::skipped::{read_skipped_table, SkipReason, SkippedCandidate};

use super::scheduled_support::*;
use super::support::{github_readme_api_url, github_readme_json, github_readme_json_bytes};

pub(super) const DATASET_SHA: &str = DATASET_SHA_FOR_TESTS;
pub(super) const MODEL_SHA: &str = "7777777777777777777777777777777777777777";
pub(super) const REPO_SHA: &str = "8888888888888888888888888888888888888888";
pub(super) const MENAGERIE_SHA: &str = "9999999999999999999999999999999999999999";

// "observation.images." followed by GBK bytes of the CJK feature name that
// aborted Attempt 8 of the large scheduled snapshot build.
pub(super) fn gbk_bytes() -> Vec<u8> {
    let mut bytes = b"{\"features\": {\"observation.images.".to_vec();
    bytes.extend_from_slice(&[0xbb, 0xfa, 0xd0, 0xb5, 0xb1, 0xdb]);
    bytes.extend_from_slice(b"\": {}}}");
    bytes
}

pub(super) fn gbk_text_bytes(prefix: &str) -> Vec<u8> {
    let mut bytes = prefix.as_bytes().to_vec();
    bytes.extend_from_slice(&[0xbb, 0xfa, 0xd0, 0xb5, 0xb1, 0xdb]);
    bytes.push(b'\n');
    bytes
}

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

pub(super) fn temp_dir(tag: &str) -> (String, TempDirGuard) {
    let serial = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let dir = format!(
        "{}/priora-scheduled-resume-{tag}-{}-{serial}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&dir);
    (dir.clone(), TempDirGuard(dir))
}

pub(super) type Intercept = Arc<
    dyn Fn(&str, usize, &SharedTime) -> Option<Result<ScheduledResponse, String>> + Send + Sync,
>;

pub(super) struct Run {
    pub(super) out: String,
    pub(super) result: Result<ScheduledCollectionResult, String>,
    pub(super) log: Vec<String>,
    time: SharedTime,
    _guards: Vec<TempDirGuard>,
    _response_guard: ScheduledResponseHookGuard,
    _context_guard: ScheduledContextGuard,
}

impl Run {
    pub(super) fn stop_reason(&self) -> ScheduledStopReason {
        self.result
            .as_ref()
            .unwrap_or_else(|error| panic!("scheduled run failed: {error}"))
            .stop_reason
    }

    fn requests(&self, url: &str) -> usize {
        self.log.iter().filter(|logged| *logged == url).count()
    }
}

pub(super) fn run_with(
    tag: &str,
    definition: &ScheduledDefinition,
    state_dir: Option<&str>,
    responses: ResponseMap,
    budget_secs: Option<u64>,
    intercept: Option<Intercept>,
) -> Run {
    let (out, out_guard) = temp_dir(tag);
    let log = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(Mutex::new(BTreeMap::<String, usize>::new()));
    let time = fake_time();
    let hook_log = Arc::clone(&log);
    let hook_time = Arc::clone(&time);
    let response_guard = install_scheduled_response_hook(move |url, _| {
        hook_log.lock().unwrap().push(url.to_owned());
        let attempt = {
            let mut attempts = attempts.lock().unwrap();
            let attempt = attempts.entry(url.to_owned()).or_default();
            *attempt += 1;
            *attempt
        };
        if let Some(intercept) = &intercept {
            if let Some(result) = intercept(url, attempt, &hook_time) {
                return result;
            }
        }
        responses
            .get(url)
            .cloned()
            .ok_or_else(|| format!("error: no scheduled resume test response for '{url}'"))
    });
    let mut context = fake_context("scheduled-resume-token", SCHEDULED_REQUEST_CAP, &time);
    context.wall_clock_budget_secs = budget_secs.unwrap_or(definition.wall_clock_budget_secs);
    let context_guard = install_scheduled_context(context);
    let result = scheduled_search_write_parquet_with_state(&out, definition, state_dir);
    let log = log.lock().unwrap().clone();
    Run {
        out,
        result,
        log,
        time,
        _guards: vec![out_guard],
        _response_guard: response_guard,
        _context_guard: context_guard,
    }
}

pub(super) fn run(
    tag: &str,
    definition: &ScheduledDefinition,
    state_dir: Option<&str>,
    responses: ResponseMap,
) -> Run {
    run_with(tag, definition, state_dir, responses, None, None)
}

pub(super) fn definition(datasets: usize) -> ScheduledDefinition {
    ScheduledDefinition {
        request_cap: SCHEDULED_REQUEST_CAP,
        wall_clock_budget_secs: crate::scheduled::SCHEDULED_WALL_CLOCK_BUDGET,
        hf_request_cap: SCHEDULED_REQUEST_CAP,
        github_request_cap: SCHEDULED_REQUEST_CAP,
        hf_datasets: if datasets == 0 {
            Vec::new()
        } else {
            vec![ScheduledQuery {
                query: "robots".to_owned(),
                limit: datasets,
            }]
        },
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

pub(super) fn ids(prefix: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("{prefix}-{index:02}"))
        .collect()
}

pub(super) fn dataset_listing_url(count: usize) -> String {
    format!(
        "https://huggingface.co/api/datasets?search=robots&limit={count}&sort=downloads&direction=-1"
    )
}

pub(super) fn model_listing_url(count: usize) -> String {
    format!(
        "https://huggingface.co/api/models?search=robots&limit={count}&sort=downloads&direction=-1"
    )
}

pub(super) fn dataset_api_url(id: &str) -> String {
    format!("https://huggingface.co/api/datasets/{id}")
}

pub(super) fn dataset_file_url(id: &str, name: &str) -> String {
    format!("https://huggingface.co/datasets/{id}/resolve/{DATASET_SHA}/{name}")
}

pub(super) fn model_api_url(id: &str) -> String {
    format!("https://huggingface.co/api/models/{id}")
}

pub(super) fn model_card_url(id: &str) -> String {
    format!("https://huggingface.co/{id}/resolve/{MODEL_SHA}/README.md")
}

pub(super) fn repo_readme_url(id: &str) -> String {
    github_readme_api_url(id, REPO_SHA)
}

pub(super) fn menagerie_readme_url(dir: &str) -> String {
    format!(
        "https://raw.githubusercontent.com/google-deepmind/mujoco_menagerie/{MENAGERIE_SHA}/{dir}/README.md"
    )
}

pub(super) fn dataset_responses(prefix: &str, count: usize) -> (Vec<String>, ResponseMap) {
    let ids = ids(prefix, count);
    let mut responses = base_responses();
    serve_menagerie_root(&mut responses, &[]);
    let refs = ids.iter().map(String::as_str).collect::<Vec<_>>();
    responses.insert(dataset_listing_url(count), response(200, listing(&refs)));
    for id in &ids {
        serve_dataset(&mut responses, id, Some("{}"), None);
    }
    (ids, responses)
}

pub(super) fn node_ids(dir: &str) -> Vec<String> {
    let mut ids = read_table(&format!("{dir}/nodes.parquet"))
        .expect("nodes")
        .iter()
        .filter_map(|row| {
            row.iter()
                .find(|(key, _)| key == "id")
                .and_then(|(_, value)| value.clone())
        })
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

pub(super) fn collected(dir: &str, prefix: &str) -> Vec<String> {
    node_ids(dir)
        .into_iter()
        .filter(|id| id.starts_with(prefix))
        .collect()
}

pub(super) fn assert_valid_bundle(tables: &str, tag: &str) -> (String, TempDirGuard) {
    let (bundle_dir, guard) = temp_dir(&format!("bundle-{tag}"));
    bundle(tables, &bundle_dir, "scheduled-resume-test").expect("tables form a valid bundle");
    for file in [
        "manifest.json",
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
    ] {
        assert!(
            Path::new(&bundle_dir).join(file).is_file(),
            "bundle lacks {file}"
        );
    }
    (bundle_dir, guard)
}

pub(super) fn invalid_utf8_note(id: &str, url: &str) -> SkippedCandidate {
    SkippedCandidate::new(id, url, SkipReason::InvalidUtf8RemoteFile).expect("invalid utf8 note")
}

pub(super) fn skips(dir: &str) -> Vec<SkippedCandidate> {
    read_skipped_table(dir).expect("read skipped sidecar")
}

// ---- non-UTF-8 remote files are skipped per item ----

#[test]
pub(super) fn gbk_dataset_info_json_and_readme_are_skipped_while_siblings_are_collected() {
    let prefix = "resume-utf8/dataset";
    let (ids, mut responses) = dataset_responses(prefix, 4);
    responses.insert(
        dataset_file_url(&ids[1], "meta/info.json"),
        bytes_response(200, gbk_bytes()),
    );
    responses.insert(
        dataset_file_url(&ids[2], "README.md"),
        bytes_response(200, gbk_text_bytes("# GBK card ")),
    );
    let run = run("utf8-datasets", &definition(4), None, responses);
    assert_eq!(run.stop_reason(), ScheduledStopReason::Complete);
    assert_eq!(
        collected(&run.out, prefix),
        vec![ids[0].clone(), ids[3].clone()]
    );
    let mut expected = vec![
        invalid_utf8_note(&ids[1], &dataset_file_url(&ids[1], "meta/info.json")),
        invalid_utf8_note(&ids[2], &dataset_file_url(&ids[2], "README.md")),
    ];
    expected.sort_by(|a, b| a.id.cmp(&b.id));
    let recorded = skips(&run.out)
        .into_iter()
        .filter(|note| note.reason == SkipReason::InvalidUtf8RemoteFile)
        .collect::<Vec<_>>();
    assert_eq!(recorded, expected);
    assert_eq!(recorded[0].reason.as_str(), "invalid_utf8_remote_file");
    assert_valid_bundle(&run.out, "utf8-datasets");
}

#[test]
pub(super) fn gbk_model_github_and_menagerie_readmes_are_skipped_while_siblings_are_collected() {
    let mut def = definition(0);
    def.hf_models = vec![ScheduledQuery {
        query: "robots".to_owned(),
        limit: 2,
    }];
    def.github_repositories = vec![ScheduledQuery {
        query: "robots".to_owned(),
        limit: 2,
    }];
    def.mujoco_menagerie.limit = 2;
    let models = ids("resume-utf8/model", 2);
    let repos = ids("resume-utf8/repo", 2);
    let mut responses = base_responses();
    let model_refs = models.iter().map(String::as_str).collect::<Vec<_>>();
    responses.insert(model_listing_url(2), response(200, listing(&model_refs)));
    for id in &models {
        responses.insert(
            model_api_url(id),
            response(200, format!(r#"{{"sha":"{MODEL_SHA}"}}"#)),
        );
        responses.insert(
            model_card_url(id),
            response(200, "---\nlicense: apache-2.0\n---\n# Model\n"),
        );
    }
    responses.insert(
        model_card_url(&models[0]),
        bytes_response(200, gbk_text_bytes("# GBK model ")),
    );
    let repo_refs = repos.iter().map(String::as_str).collect::<Vec<_>>();
    let github_listing = format!(
        r#"{{"items":[{}]}}"#,
        repo_refs
            .iter()
            .map(|id| format!(r#"{{"full_name":"{id}"}}"#))
            .collect::<Vec<_>>()
            .join(",")
    );
    responses.insert(
        github_repositories_query_url("robots", 2),
        response(200, github_listing),
    );
    for id in &repos {
        responses.insert(
            format!("https://api.github.com/repos/{id}/commits/HEAD"),
            response(200, format!(r#"{{"sha":"{REPO_SHA}"}}"#)),
        );
        responses.insert(
            repo_readme_url(id),
            response(
                200,
                github_readme_json("README.md", "URDF model for SO-101.\n"),
            ),
        );
        responses.insert(
            format!("https://raw.githubusercontent.com/{id}/{REPO_SHA}/LICENSE"),
            response(200, super::support::APACHE_HEADER),
        );
    }
    responses.insert(
        repo_readme_url(&repos[0]),
        response(
            200,
            github_readme_json_bytes("README.md", &gbk_text_bytes("URDF ")),
        ),
    );
    serve_menagerie_root(&mut responses, &["gbk_asset", "ok_asset"]);
    for dir in ["gbk_asset", "ok_asset"] {
        responses.insert(
            menagerie_readme_url(dir),
            response(
                200,
                "# ALOHA Description (MJCF)\nMJCF description for ALOHA.\n",
            ),
        );
        responses.insert(
            format!(
                "https://raw.githubusercontent.com/google-deepmind/mujoco_menagerie/{MENAGERIE_SHA}/{dir}/LICENSE"
            ),
            response(200, super::support::APACHE_HEADER),
        );
    }
    responses.insert(
        menagerie_readme_url("gbk_asset"),
        bytes_response(200, gbk_text_bytes("# MJCF ")),
    );

    let run = run("utf8-others", &def, None, responses);
    assert_eq!(run.stop_reason(), ScheduledStopReason::Complete);
    let nodes = node_ids(&run.out);
    for present in [&models[1], &repos[1], &"ok_asset".to_owned()] {
        assert!(nodes.contains(present), "missing {present}: {nodes:?}");
    }
    for absent in [&models[0], &repos[0], &"gbk_asset".to_owned()] {
        assert!(!nodes.contains(absent), "kept {absent}: {nodes:?}");
    }
    let recorded = skips(&run.out)
        .into_iter()
        .filter(|note| note.reason == SkipReason::InvalidUtf8RemoteFile)
        .map(|note| note.id)
        .collect::<Vec<_>>();
    let mut expected = vec![models[0].clone(), repos[0].clone(), "gbk_asset".to_owned()];
    expected.sort();
    let mut recorded = recorded;
    recorded.sort();
    assert_eq!(recorded, expected);
    assert_valid_bundle(&run.out, "utf8-others");
}

// ---- graceful stop on the wall-clock budget or the target item count ----

pub(super) fn checkpoint(state_dir: &str) -> serde_json::Value {
    serde_json::from_str(
        &fs::read_to_string(format!("{state_dir}/checkpoint.json")).expect("checkpoint.json"),
    )
    .expect("checkpoint JSON")
}

#[test]
pub(super) fn max_items_stops_cleanly_with_a_valid_partial_bundle_and_target_count() {
    let prefix = "resume-target/dataset";
    let (ids, responses) = dataset_responses(prefix, 6);
    let mut def = definition(6);
    def.max_items = Some(2);
    let run = run("target", &def, None, responses);
    assert_eq!(run.stop_reason(), ScheduledStopReason::TargetCount);
    assert_eq!(run.stop_reason().as_str(), "target_count");
    assert_eq!(collected(&run.out, prefix), ids[..2].to_vec());
    assert_eq!(run.requests(&dataset_api_url(&ids[2])), 0);
    assert_valid_bundle(&run.out, "target");
}

#[test]
pub(super) fn elapsed_wall_clock_budget_stops_cleanly_with_a_valid_partial_bundle() {
    let prefix = "resume-clock/dataset";
    let (ids, responses) = dataset_responses(prefix, 6);
    let _window_guard = override_scheduled_fetch_window_size(1);
    let intercept: Intercept = Arc::new(|url, _, time| {
        if url.contains("/api/datasets/resume-clock/dataset-") {
            time.lock().unwrap().now += 400;
        }
        None
    });
    let run = run_with(
        "clock",
        &definition(6),
        None,
        responses,
        Some(900),
        Some(intercept),
    );
    assert_eq!(run.stop_reason(), ScheduledStopReason::WallClockBudget);
    assert_eq!(run.stop_reason().as_str(), "wall_clock_budget");
    let kept = collected(&run.out, prefix);
    assert_eq!(kept, ids[..kept.len()].to_vec());
    assert_valid_bundle(&run.out, "clock");
}

#[test]
pub(super) fn retry_wait_beyond_the_remaining_budget_stops_cleanly_after_pinned_sources() {
    let prefix = "resume-retry/dataset";
    let (ids, responses) = dataset_responses(prefix, 6);
    let limited_url = dataset_api_url(&ids[3]);
    let intercept: Intercept = Arc::new(move |url, _, _| {
        if url == limited_url {
            let mut limited = response(429, "limited");
            limited.headers = vec![("retry-after".to_owned(), "5000".to_owned())];
            return Some(Ok(limited));
        }
        None
    });
    let run = run_with(
        "retry",
        &definition(6),
        None,
        responses,
        None,
        Some(intercept),
    );
    assert_eq!(run.stop_reason(), ScheduledStopReason::WallClockBudget);
    assert!(run.time.lock().unwrap().sleeps.is_empty());
    let kept = collected(&run.out, prefix);
    assert!(!kept.contains(&ids[3]));
    assert_valid_bundle(&run.out, "retry");
}

#[test]
pub(super) fn wall_clock_budget_failure_before_pinned_sources_are_staged_stays_fail_closed() {
    let (_, responses) = dataset_responses("resume-pinned/dataset", 2);
    let intercept: Intercept = Arc::new(|url, _, _| {
        if url.contains("api.github.com") || url.contains("huggingface.co/api/") {
            let mut limited = response(429, "limited");
            limited.headers = vec![("retry-after".to_owned(), "5000".to_owned())];
            return Some(Ok(limited));
        }
        None
    });
    let run = run_with(
        "pinned",
        &definition(2),
        None,
        responses,
        None,
        Some(intercept),
    );
    let error = run
        .result
        .as_ref()
        .expect_err("pinned-source budget failure stays fatal");
    assert!(error.contains("wall-clock budget"), "{error}");
    assert!(!Path::new(&run.out).exists());
}

// ---- checkpoint and resume with --state-dir ----

#[test]
pub(super) fn resume_after_a_target_count_stop_fetches_only_the_remaining_items() {
    let prefix = "resume-again/dataset";
    let (ids, responses) = dataset_responses(prefix, 6);
    let (state_dir, _state_guard) = temp_dir("state-target");
    let mut first_def = definition(6);
    first_def.max_items = Some(2);
    let first = run(
        "resume-first",
        &first_def,
        Some(&state_dir),
        responses.clone(),
    );
    assert_eq!(first.stop_reason(), ScheduledStopReason::TargetCount);
    assert_eq!(collected(&first.out, prefix), ids[..2].to_vec());
    assert!(Path::new(&state_dir).join("pins").is_dir());
    assert_eq!(checkpoint(&state_dir)["stop_reason"], "target_count");
    assert_valid_bundle(&first.out, "resume-first");

    let second = run(
        "resume-second",
        &definition(6),
        Some(&state_dir),
        responses.clone(),
    );
    assert_eq!(second.stop_reason(), ScheduledStopReason::Complete);
    assert_eq!(collected(&second.out, prefix), ids);
    assert_eq!(second.requests(&dataset_listing_url(6)), 0);
    for id in &ids[..2] {
        assert_eq!(second.requests(&dataset_api_url(id)), 0, "{id}");
        assert_eq!(
            second.requests(&dataset_file_url(id, "meta/info.json")),
            0,
            "{id}"
        );
    }
    for id in &ids[2..] {
        assert_eq!(second.requests(&dataset_api_url(id)), 1, "{id}");
    }
    assert!(
        second
            .log
            .iter()
            .all(|url| !url.contains("commits/HEAD") || url.contains("mujoco_menagerie")),
        "pinned sources must come from the checkpoint: {:?}",
        second.log
    );
    assert_eq!(checkpoint(&state_dir)["stop_reason"], "complete");

    let uninterrupted = run("resume-full", &definition(6), None, responses);
    assert_eq!(uninterrupted.stop_reason(), ScheduledStopReason::Complete);
    assert_eq!(node_ids(&second.out), node_ids(&uninterrupted.out));
    assert_eq!(skips(&second.out), skips(&uninterrupted.out));
    let (resumed_bundle, _g1) = assert_valid_bundle(&second.out, "resume-second");
    let (full_bundle, _g2) = assert_valid_bundle(&uninterrupted.out, "resume-full");
    assert_eq!(
        fs::read(format!("{resumed_bundle}/nodes.parquet")).unwrap(),
        fs::read(format!("{full_bundle}/nodes.parquet")).unwrap()
    );
}

#[test]
pub(super) fn resume_after_a_wall_clock_stop_continues_from_the_checkpoint() {
    let prefix = "resume-clocked/dataset";
    let (ids, responses) = dataset_responses(prefix, 6);
    let (state_dir, _state_guard) = temp_dir("state-clock");
    let _window_guard = override_scheduled_fetch_window_size(1);
    let intercept: Intercept = Arc::new(|url, _, time| {
        if url.contains("/api/datasets/resume-clocked/dataset-") {
            time.lock().unwrap().now += 400;
        }
        None
    });
    let first = run_with(
        "clocked-first",
        &definition(6),
        Some(&state_dir),
        responses.clone(),
        Some(900),
        Some(intercept),
    );
    assert_eq!(first.stop_reason(), ScheduledStopReason::WallClockBudget);
    let kept = collected(&first.out, prefix);
    assert!(!kept.is_empty() && kept.len() < ids.len(), "{kept:?}");
    assert_eq!(checkpoint(&state_dir)["stop_reason"], "wall_clock_budget");

    let second = run(
        "clocked-second",
        &definition(6),
        Some(&state_dir),
        responses.clone(),
    );
    assert_eq!(second.stop_reason(), ScheduledStopReason::Complete);
    assert_eq!(collected(&second.out, prefix), ids);
    for id in &kept {
        assert_eq!(second.requests(&dataset_api_url(id)), 0, "{id}");
    }
    assert_eq!(second.requests(&dataset_listing_url(6)), 0);
    let uninterrupted = run("clocked-full", &definition(6), None, responses);
    assert_eq!(node_ids(&second.out), node_ids(&uninterrupted.out));
    assert_valid_bundle(&second.out, "clocked-second");
}

#[test]
pub(super) fn resume_with_a_different_definition_fails_closed() {
    let prefix = "resume-mismatch/dataset";
    let (_, responses) = dataset_responses(prefix, 4);
    let (state_dir, _state_guard) = temp_dir("state-mismatch");
    let mut first_def = definition(4);
    first_def.max_items = Some(1);
    let first = run(
        "mismatch-first",
        &first_def,
        Some(&state_dir),
        responses.clone(),
    );
    assert_eq!(first.stop_reason(), ScheduledStopReason::TargetCount);
    let before = fs::read(format!("{state_dir}/checkpoint.json")).unwrap();

    let mut other = definition(4);
    other.hf_datasets[0].query = "other-robots".to_owned();
    let second = run(
        "mismatch-second",
        &other,
        Some(&state_dir),
        responses.clone(),
    );
    let error = second
        .result
        .as_ref()
        .expect_err("definition mismatch must fail closed");
    assert!(error.contains("different scheduled definition"), "{error}");
    assert!(second.log.is_empty(), "{:?}", second.log);
    assert_eq!(
        fs::read(format!("{state_dir}/checkpoint.json")).unwrap(),
        before
    );

    // max_items is not part of the resume identity.
    let mut widened = definition(4);
    widened.max_items = Some(3);
    let third = run("mismatch-widened", &widened, Some(&state_dir), responses);
    assert_eq!(third.stop_reason(), ScheduledStopReason::TargetCount);
    assert_eq!(collected(&third.out, prefix).len(), 3);
}

#[test]
pub(super) fn missing_staged_pin_is_refetched_on_resume() {
    let prefix = "resume-pinloss/dataset";
    let (ids, responses) = dataset_responses(prefix, 4);
    let (state_dir, _state_guard) = temp_dir("state-pinloss");
    let mut first_def = definition(4);
    first_def.max_items = Some(2);
    let first = run(
        "pinloss-first",
        &first_def,
        Some(&state_dir),
        responses.clone(),
    );
    assert_eq!(first.stop_reason(), ScheduledStopReason::TargetCount);
    fs::remove_file(format!("{state_dir}/pins/search/hf/{}/info.json", ids[0]))
        .expect("drop one staged pin");
    let second = run(
        "pinloss-second",
        &definition(4),
        Some(&state_dir),
        responses,
    );
    assert_eq!(second.stop_reason(), ScheduledStopReason::Complete);
    assert_eq!(collected(&second.out, prefix), ids);
    assert_eq!(second.requests(&dataset_api_url(&ids[0])), 1);
    assert_eq!(second.requests(&dataset_api_url(&ids[1])), 0);
}
