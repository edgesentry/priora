use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::attribution::ATTRIBUTION_FILE;
use crate::embedded::SEARCH_SO101_SCHEDULED_JSON;
use crate::live::{fetch_text, TempDirGuard};
use crate::parquet::read_table;
use crate::scheduled::{
    load_committed_scheduled, load_scheduled_definition, scheduled_search_write_parquet,
    ScheduledMenagerie, ScheduledQuery, SCHEDULED_GITHUB_REPOSITORIES_CEILING,
    SCHEDULED_GITHUB_REST_REQUESTS, SCHEDULED_GITHUB_SEARCHES, SCHEDULED_HF_API_REQUESTS,
    SCHEDULED_HF_DATASETS_CEILING, SCHEDULED_HF_DATASET_SEARCHES, SCHEDULED_HF_MODELS_CEILING,
    SCHEDULED_HF_MODEL_SEARCHES, SCHEDULED_HF_RESOLVER_REQUESTS, SCHEDULED_HTTP_HEADROOM,
    SCHEDULED_HTTP_REQUESTS, SCHEDULED_MENAGERIE_ASSETS_CEILING, SCHEDULED_MENAGERIE_REQUEST_CAP,
    SCHEDULED_NOMINAL_HTTP_REQUESTS, SCHEDULED_RAW_REQUESTS, SCHEDULED_REQUEST_CAP,
    SCHEDULED_WALL_CLOCK_BUDGET,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, scheduled_curl_args,
    scheduled_curl_config, ScheduledContextGuard, ScheduledResponseHookGuard,
};
use crate::search::{
    load_committed_search, load_search_definition, GITHUB_REPOSITORIES_CEILING,
    HUGGINGFACE_DATASETS_CEILING,
};
use crate::skipped::{read_skipped_table, SkipReason, SkippedCandidate};

use super::scheduled_support::*;

const FIRST_URL: &str = "https://api.github.com/repos/TheRobotStudio/SO-ARM100/commits/HEAD";

pub(super) struct OfflineRun {
    pub(super) out: String,
    pub(super) result: Result<Vec<SkippedCandidate>, String>,
    pub(super) log: RequestLog,
    pub(super) time: SharedTime,
    _out_guard: TempDirGuard,
    _response_guard: ScheduledResponseHookGuard,
    _context_guard: ScheduledContextGuard,
}

pub(super) fn run_offline(
    tag: &str,
    responses: ResponseMap,
    token: &str,
    budget: usize,
) -> OfflineRun {
    let out = format!(
        "{}/priora-scheduled-offline-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let out_guard = TempDirGuard(out.clone());
    let log = Arc::new(Mutex::new(Vec::new()));
    let time = fake_time();
    let response_guard =
        install_scheduled_response_hook(scheduled_transport(responses, Arc::clone(&log)));
    let context_guard = install_scheduled_context(fake_context(token, budget, &time));
    let result = scheduled_search_write_parquet(&out);
    OfflineRun {
        out,
        result,
        log,
        time,
        _out_guard: out_guard,
        _response_guard: response_guard,
        _context_guard: context_guard,
    }
}

fn host(url: &str) -> &str {
    let rest = url.strip_prefix("https://").unwrap_or(url);
    &rest[..rest.find('/').unwrap_or(rest.len())]
}

pub(super) fn cell<'a>(row: &'a [(String, Option<String>)], name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(column, _)| column == name)
        .and_then(|(_, value)| value.as_deref())
}

#[test]
fn scheduled_definition_has_medium_caps_and_refuses_every_over_ceiling_form() {
    let definition = load_committed_scheduled().expect("committed scheduled definition");
    assert_eq!(
        definition.hf_datasets,
        vec![
            ScheduledQuery {
                query: "so101".to_owned(),
                limit: 40,
            },
            ScheduledQuery {
                query: "so100".to_owned(),
                limit: 15,
            },
            ScheduledQuery {
                query: "lerobot".to_owned(),
                limit: 80,
            },
        ]
    );
    assert_eq!(
        definition.hf_models,
        vec![
            ScheduledQuery {
                query: "so101".to_owned(),
                limit: 15,
            },
            ScheduledQuery {
                query: "lerobot".to_owned(),
                limit: 40,
            },
        ]
    );
    assert_eq!(
        definition.github_repositories,
        vec![
            ScheduledQuery {
                query: "so101 urdf in:name,description,readme".to_owned(),
                limit: 8,
            },
            ScheduledQuery {
                query: "so101 mjcf in:name,description,readme".to_owned(),
                limit: 8,
            },
        ]
    );
    assert_eq!(
        definition.mujoco_menagerie,
        ScheduledMenagerie {
            request_cap: SCHEDULED_MENAGERIE_REQUEST_CAP,
            repository: "google-deepmind/mujoco_menagerie".to_owned(),
            limit: 30,
        }
    );
    assert_eq!(SCHEDULED_HF_DATASET_SEARCHES, 3);
    assert_eq!(SCHEDULED_HF_MODEL_SEARCHES, 2);
    assert_eq!(SCHEDULED_GITHUB_SEARCHES, 2);
    assert_eq!(SCHEDULED_HF_DATASETS_CEILING, 135);
    assert_eq!(SCHEDULED_HF_MODELS_CEILING, 55);
    assert_eq!(SCHEDULED_GITHUB_REPOSITORIES_CEILING, 16);
    assert_eq!(SCHEDULED_MENAGERIE_ASSETS_CEILING, 30);

    let mut document: serde_json::Value =
        serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("scheduled JSON");
    document["huggingface"]["datasets"][0]["limit"] = serde_json::json!(41);
    let error = load_scheduled_definition(&document.to_string(), "over-sum")
        .expect_err("136 datasets must be refused");
    assert!(
        error.contains("135"),
        "error must name the sum ceiling: {error}"
    );

    let mut document: serde_json::Value =
        serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("scheduled JSON");
    let third = document["github"]["repositories"][0].clone();
    document["github"]["repositories"]
        .as_array_mut()
        .expect("repository array")
        .push(third);
    let error = load_scheduled_definition(&document.to_string(), "third-github")
        .expect_err("a third GitHub query must be refused");
    assert!(
        error.contains("query-count ceiling of 2"),
        "error must name the query ceiling: {error}"
    );

    for (limit, expected) in [
        (serde_json::json!(0), "positive"),
        (serde_json::json!(1.5), "whole number"),
    ] {
        let mut document: serde_json::Value =
            serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("scheduled JSON");
        document["huggingface"]["datasets"][0]["limit"] = limit;
        let error = load_scheduled_definition(&document.to_string(), "bad-limit")
            .expect_err("zero and fractional limits must be refused");
        assert!(error.contains(expected), "missing {expected:?}: {error}");
    }

    assert!(load_search_definition(SEARCH_SO101_SCHEDULED_JSON, "scheduled-as-client").is_err());
    assert_eq!(HUGGINGFACE_DATASETS_CEILING, 10);
    assert_eq!(GITHUB_REPOSITORIES_CEILING, 3);
    let client = load_committed_search().expect("unchanged client definition");
    assert_eq!(client.hf_datasets, 10);
    assert_eq!(client.github_repos, 3);
}

#[test]
fn full_cap_scheduled_run_issues_exact_nominal_requests_with_github_only_tokens() {
    let run = run_offline(
        "full-cap",
        full_cap_scheduled_responses(),
        "full-cap-token",
        SCHEDULED_HTTP_REQUESTS,
    );
    run.result.as_ref().expect("full-cap scheduled run");
    let requests = run.log.lock().unwrap();
    let rest = requests
        .iter()
        .filter(|(url, _)| host(url) == "api.github.com")
        .count();
    let hf_api = requests
        .iter()
        .filter(|(url, _)| url.starts_with("https://huggingface.co/api/"))
        .count();
    let resolver = requests
        .iter()
        .filter(|(url, _)| host(url) == "huggingface.co" && url.contains("/resolve/"))
        .count();
    let raw = requests
        .iter()
        .filter(|(url, _)| host(url) == "raw.githubusercontent.com")
        .count();
    assert_eq!(rest, SCHEDULED_GITHUB_REST_REQUESTS);
    assert_eq!(hf_api, SCHEDULED_HF_API_REQUESTS);
    assert_eq!(resolver, SCHEDULED_HF_RESOLVER_REQUESTS);
    assert_eq!(raw, SCHEDULED_RAW_REQUESTS);
    assert_eq!(requests.len(), SCHEDULED_NOMINAL_HTTP_REQUESTS);
    assert_eq!(
        SCHEDULED_HTTP_REQUESTS,
        SCHEDULED_NOMINAL_HTTP_REQUESTS + SCHEDULED_HTTP_HEADROOM
    );
    assert_eq!(SCHEDULED_HTTP_REQUESTS, 950);
    assert!(requests.len() <= SCHEDULED_HTTP_REQUESTS);
    assert_eq!(rest + hf_api + resolver + raw, requests.len());
    for (url, sends_token) in requests.iter() {
        assert_eq!(
            *sends_token,
            host(url) == "api.github.com",
            "token scope was wrong for {url}"
        );
    }
    assert_eq!(SCHEDULED_WALL_CLOCK_BUDGET, 900);
}

#[test]
fn full_cap_scheduled_run_absorbs_redirect_hops_within_http_budget() {
    let mut responses = full_cap_scheduled_responses();
    let moved = "https://api.github.com/repos/TheRobotStudio/SO-ARM100/commits/moved";
    let original = responses
        .insert(
            FIRST_URL.to_owned(),
            redirect_to("/repos/TheRobotStudio/SO-ARM100/commits/moved"),
        )
        .expect("pinned first URL response");
    responses.insert(moved.to_owned(), original);

    let run = run_offline(
        "full-cap-redirect",
        responses,
        "full-cap-redirect-token",
        SCHEDULED_HTTP_REQUESTS,
    );
    run.result
        .as_ref()
        .expect("redirect hop should fit within SCHEDULED_HTTP_REQUESTS headroom");
    assert_eq!(
        run.log.lock().unwrap().len(),
        SCHEDULED_NOMINAL_HTTP_REQUESTS + 1
    );
}

#[test]
fn request_budget_fails_before_attempt_n_plus_one_and_leaves_no_output() {
    // Seven fails in the pinned prefix. `SCHEDULED_NOMINAL_HTTP_REQUESTS - 1`
    // is subtler: the final attempt is an optional LICENSE, whose helper maps
    // errors to None; the retained scheduled fatal error must still fail.
    for (tag, budget) in [
        ("small-budget", 7),
        ("last-optional-budget", SCHEDULED_NOMINAL_HTTP_REQUESTS - 1),
    ] {
        let run = run_offline(tag, full_cap_scheduled_responses(), "budget-token", budget);
        let error = run.result.as_ref().expect_err("budget must fail");
        assert!(
            error.contains(&format!("{budget}-request HTTP budget")),
            "{error}"
        );
        assert_eq!(run.log.lock().unwrap().len(), budget);
        assert!(!Path::new(&run.out).exists());
    }
}

#[test]
fn retry_after_beyond_the_wall_clock_budget_fails_without_sleep_or_output() {
    let mut responses = recorded_scheduled_responses();
    let mut limited = response(429, "limited");
    limited.headers = vec![("retry-after".to_owned(), "1000".to_owned())];
    responses.insert(FIRST_URL.to_owned(), limited);
    let run = run_offline("long-retry-after", responses, "wall-token", 20);
    let error = run.result.as_ref().expect_err("long wait must fail");
    assert!(error.contains("15-minute"), "{error}");
    assert!(error.contains("900"), "{error}");
    assert!(run.time.lock().unwrap().sleeps.is_empty());
    assert_eq!(run.log.lock().unwrap().len(), 1);
    assert!(!Path::new(&run.out).exists());
}

#[test]
fn github_reset_beyond_the_wall_clock_budget_fails_without_sleep_or_output() {
    let mut responses = recorded_scheduled_responses();
    let mut limited = response(403, "limited");
    limited.headers = vec![
        ("x-ratelimit-remaining".to_owned(), "0".to_owned()),
        ("x-ratelimit-reset".to_owned(), "1800001000".to_owned()),
    ];
    responses.insert(FIRST_URL.to_owned(), limited);
    let run = run_offline("long-reset", responses, "wall-token", 20);
    let error = run.result.as_ref().expect_err("long reset must fail");
    assert!(error.contains("15-minute"), "{error}");
    assert!(run.time.lock().unwrap().sleeps.is_empty());
    assert_eq!(run.log.lock().unwrap().len(), 1);
    assert!(!Path::new(&run.out).exists());
}

#[test]
fn one_rate_limit_sleeps_exactly_retry_after_then_succeeds() {
    let url = "https://huggingface.co/api/datasets/rate-limit-probe";
    let attempts = Arc::new(Mutex::new(0usize));
    let hook_attempts = Arc::clone(&attempts);
    let _response = install_scheduled_response_hook(move |_, sends_token| {
        assert!(!sends_token);
        *hook_attempts.lock().unwrap() += 1;
        if *hook_attempts.lock().unwrap() == 1 {
            let mut limited = response(429, "limited");
            limited.headers = vec![("retry-after".to_owned(), "5".to_owned())];
            Ok(limited)
        } else {
            Ok(response(200, "recovered"))
        }
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context("rate-token", 10, &time));
    assert_eq!(fetch_text(url).expect("retry succeeds"), "recovered");
    assert_eq!(*attempts.lock().unwrap(), 2);
    assert_eq!(time.lock().unwrap().sleeps, [5]);
}

#[test]
fn zero_or_past_rate_limit_waits_still_sleep_at_least_one_second() {
    // A retry-after of 0 and a reset already in the past must not turn the
    // retries into a tight loop.
    let attempts = Arc::new(Mutex::new(0usize));
    let hook_attempts = Arc::clone(&attempts);
    let _response = install_scheduled_response_hook(move |_, _| {
        *hook_attempts.lock().unwrap() += 1;
        let mut limited = response(
            if *hook_attempts.lock().unwrap() == 1 {
                429
            } else {
                403
            },
            "limited",
        );
        limited.headers = if *hook_attempts.lock().unwrap() == 1 {
            vec![("retry-after".to_owned(), "0".to_owned())]
        } else {
            vec![
                ("x-ratelimit-remaining".to_owned(), "0".to_owned()),
                ("x-ratelimit-reset".to_owned(), "1".to_owned()),
            ]
        };
        Ok(limited)
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context("rate-token", 10, &time));
    let error = fetch_text("https://huggingface.co/api/datasets/zero-wait")
        .expect_err("three limited attempts must fail");
    assert!(error.contains("3 attempts"), "{error}");
    assert_eq!(*attempts.lock().unwrap(), 3);
    assert_eq!(time.lock().unwrap().sleeps, [1, 1]);
}

#[test]
fn three_rate_limits_fail_after_two_nonzero_sleeps_and_three_attempts() {
    let attempts = Arc::new(Mutex::new(0usize));
    let hook_attempts = Arc::clone(&attempts);
    let _response = install_scheduled_response_hook(move |_, _| {
        *hook_attempts.lock().unwrap() += 1;
        Ok(response(429, "limited"))
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context("rate-token", 10, &time));
    let error = fetch_text("https://huggingface.co/api/datasets/always-limited")
        .expect_err("three attempts must fail");
    assert!(error.contains("3 attempts"), "{error}");
    assert_eq!(*attempts.lock().unwrap(), 3);
    assert_eq!(time.lock().unwrap().sleeps, [60, 60]);
    assert!(time
        .lock()
        .unwrap()
        .sleeps
        .iter()
        .all(|seconds| *seconds >= 1));
}

#[test]
fn scheduled_token_is_scoped_redacted_and_absent_from_all_output_files() {
    let sentinel = "sentinel-token-value-156";
    let github = scheduled_curl_config(FIRST_URL, sentinel);
    assert!(github.contains(sentinel));
    assert!(github.starts_with("header = \"Authorization: Bearer "));
    for url in [
        "https://huggingface.co/api/datasets/example",
        "https://raw.githubusercontent.com/example/repo/HEAD/README.md",
        "https://api.github.com.evil.example/repos/example",
    ] {
        assert!(!scheduled_curl_config(url, sentinel).contains(sentinel));
    }

    let mut responses = recorded_scheduled_responses();
    responses.insert(
        format!("https://api.github.com/repos/{UNSUPPORTED_REPO}/commits/HEAD"),
        response(500, format!("upstream accidentally echoed {sentinel}")),
    );
    let failed = run_offline("token-error", responses, sentinel, SCHEDULED_HTTP_REQUESTS);
    let error = failed.result.as_ref().expect_err("GitHub failure");
    assert!(!error.contains(sentinel), "error leaked the token");
    assert!(!Path::new(&failed.out).exists());
    drop(failed);

    let succeeded = run_offline(
        "token-output",
        recorded_scheduled_responses(),
        sentinel,
        SCHEDULED_HTTP_REQUESTS,
    );
    succeeded.result.as_ref().expect("successful scheduled run");
    fn check_tree(path: &Path, sentinel: &[u8]) {
        if path.is_dir() {
            for entry in fs::read_dir(path).expect("output directory") {
                check_tree(&entry.expect("entry").path(), sentinel);
            }
        } else {
            let bytes = fs::read(path).expect("output file");
            assert!(
                !bytes
                    .windows(sentinel.len())
                    .any(|window| window == sentinel),
                "{} contains the token",
                path.display()
            );
        }
    }
    check_tree(Path::new(&succeeded.out), sentinel.as_bytes());
}

#[test]
fn recorded_scheduled_slice_matches_committed_fixture_and_admission_rules() {
    let run = run_offline(
        "recorded-fixture",
        recorded_scheduled_responses(),
        "recorded-token",
        SCHEDULED_HTTP_REQUESTS,
    );
    let notes = run.result.as_ref().expect("recorded scheduled run");
    assert_eq!(
        notes.len(),
        5,
        "duplicates must not add skip rows: {notes:?}"
    );
    let reasons = notes
        .iter()
        .map(|note| note.reason)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        reasons,
        BTreeSet::from([
            SkipReason::MissingMetadataFile,
            SkipReason::UnsupportedRepoType,
            SkipReason::SearchTruncated,
            SkipReason::UnconfirmedRobotType,
        ])
    );
    assert_eq!(
        read_skipped_table(&run.out).expect("read recorded skips"),
        *notes
    );
    assert!(notes.iter().all(|note| note.id != SHARED_DATASET));
    assert!(notes.iter().all(|note| note.id != SHARED_REPO));
    assert!(notes.iter().all(|note| note.id != PINNED_DUPLICATE));

    let requests = run.log.lock().unwrap();
    for url in [
        format!("https://huggingface.co/api/datasets/{SHARED_DATASET}"),
        format!("https://api.github.com/repos/{SHARED_REPO}/commits/HEAD"),
        format!("https://huggingface.co/api/datasets/{PINNED_DUPLICATE}"),
    ] {
        assert_eq!(
            requests.iter().filter(|(seen, _)| seen == &url).count(),
            1,
            "duplicate id was fetched more than once: {url}"
        );
    }
    // The truncated so101 listing's next cursor is followed exactly once; the
    // missing second page is a recorded SearchTruncated note, not a failure.
    assert_eq!(
        requests
            .iter()
            .filter(|(url, _)| url.contains("page=2"))
            .count(),
        1,
        "the next cursor must be followed exactly once: {requests:?}"
    );

    let conflicts = read_table(&format!("{}/conflicts.parquet", run.out)).expect("conflicts");
    assert!(conflicts.iter().any(|row| {
        cell(row, "subject") == Some("robot type of recorded/so101")
            && cell(row, "claim_value").is_some_and(|claim| claim.contains("so100_follower"))
    }));
    let edges = read_table(&format!("{}/edges.parquet", run.out)).expect("edges");
    assert!(edges.iter().any(|edge| {
        cell(edge, "from") == Some(SEARCH_MODEL)
            && cell(edge, "to") == Some(CONFLICT_DATASET)
            && cell(edge, "relation") == Some("derived_from")
    }));
    for repo in [SEARCH_ASSET, SHARED_REPO, UNSUPPORTED_REPO] {
        assert!(edges.iter().all(|edge| {
            cell(edge, "from") != Some(repo)
                || !matches!(cell(edge, "relation"), Some("uses" | "describes"))
        }));
    }

    // Two offline scheduled runs on the same recorded responses must be byte-identical.
    let second = run_offline(
        "recorded-fixture-second",
        recorded_scheduled_responses(),
        "recorded-token",
        SCHEDULED_HTTP_REQUESTS,
    );
    second
        .result
        .as_ref()
        .expect("second recorded scheduled run");
    for file in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "skipped.parquet",
        ATTRIBUTION_FILE,
    ] {
        let first_bytes = fs::read(format!("{}/{file}", run.out)).expect("first generated file");
        let second_bytes =
            fs::read(format!("{}/{file}", second.out)).expect("second generated file");
        assert_eq!(
            first_bytes, second_bytes,
            "{file} differed across two deterministic scheduled runs"
        );
    }
}

#[test]
fn widened_scheduled_edges_carry_asserting_fetch_retrieved_at() {
    let run = run_offline(
        "edge-retrieved-at",
        recorded_scheduled_responses(),
        "edge-retrieved-token",
        SCHEDULED_REQUEST_CAP,
    );
    run.result.as_ref().expect("widened recorded scheduled run");
    let nodes = read_table(&format!("{}/nodes.parquet", run.out)).expect("nodes");
    let edges = read_table(&format!("{}/edges.parquet", run.out)).expect("edges");
    assert!(!edges.is_empty(), "widened scheduled run must emit edges");
    for edge in &edges {
        let from = cell(edge, "from").expect("edge from");
        let origin = nodes
            .iter()
            .find(|node| cell(node, "id") == Some(from))
            .unwrap_or_else(|| panic!("edge origin '{from}' must be recorded"));
        assert_eq!(
            cell(edge, "retrieved_at"),
            cell(origin, "retrieved_at"),
            "edge retrieved_at must equal its origin node's retrieved_at: {edge:?}"
        );
    }
    for relation in ["has_task", "uses", "derived_from", "describes"] {
        assert!(
            edges
                .iter()
                .any(|edge| cell(edge, "relation") == Some(relation)),
            "widened scheduled run must emit at least one {relation} edge"
        );
    }
}

fn hook_log() -> RequestLog {
    Arc::new(Mutex::new(Vec::new()))
}

fn redirect_to(location: &str) -> crate::scheduled_fetch::ScheduledResponse {
    let mut moved = response(302, "moved");
    moved.headers = vec![("location".to_owned(), location.to_owned())];
    moved
}

#[test]
fn curl_never_reads_default_config_or_follows_redirects_itself() {
    let args = scheduled_curl_args(FIRST_URL, Path::new("/headers.txt"), Path::new("/body.bin"))
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        args.first().map(String::as_str),
        Some("-q"),
        "-q must be the first argument so no default curl config is read: {args:?}"
    );
    for forbidden in ["-L", "-sSL", "--location", "--location-trusted"] {
        assert!(
            !args.iter().any(|arg| arg == forbidden),
            "{forbidden}: {args:?}"
        );
    }
    assert!(
        args.windows(2).any(|pair| pair == ["--max-redirs", "0"]),
        "{args:?}"
    );
    assert_eq!(args.last().map(String::as_str), Some(FIRST_URL));
    assert!(!args.iter().any(|arg| arg.contains("Bearer")), "{args:?}");
}

#[test]
fn same_host_redirect_hops_are_counted_against_the_request_budget() {
    let log = hook_log();
    let hook_log = Arc::clone(&log);
    let _response = install_scheduled_response_hook(move |url, sends_token| {
        hook_log.lock().unwrap().push((url.to_owned(), sends_token));
        Ok(match url {
            FIRST_URL => redirect_to("/repos/TheRobotStudio/SO-ARM100/commits/moved"),
            _ => response(200, "followed"),
        })
    });
    let time = fake_time();
    let guard = install_scheduled_context(fake_context("redirect-token", 2, &time));
    assert_eq!(fetch_text(FIRST_URL).expect("same-host hop"), "followed");
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen
        .iter()
        .all(|(url, token)| url.starts_with("https://api.github.com/") && *token));
    drop(guard);

    log.lock().unwrap().clear();
    let _context = install_scheduled_context(fake_context("redirect-token", 1, &time));
    let error = fetch_text(FIRST_URL).expect_err("the hop is over the budget");
    assert!(error.contains("1-request HTTP budget"), "{error}");
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "a hop past the budget must not be requested"
    );
}

#[test]
fn redirects_never_leave_the_host_downgrade_or_loop() {
    for location in [
        "https://evil.example/steal",
        "https://api.github.com.evil.example/steal",
        "http://api.github.com/downgraded",
    ] {
        let log = hook_log();
        let hook_log = Arc::clone(&log);
        let target = location.to_owned();
        let _response = install_scheduled_response_hook(move |url, sends_token| {
            hook_log.lock().unwrap().push((url.to_owned(), sends_token));
            Ok(redirect_to(&target))
        });
        let time = fake_time();
        let _context = install_scheduled_context(fake_context("redirect-token", 50, &time));
        let error = fetch_text(FIRST_URL).expect_err("off-host redirect");
        assert!(error.contains("redirect"), "{location}: {error}");
        assert!(!error.contains("redirect-token"), "{error}");
        assert_eq!(
            log.lock().unwrap().len(),
            1,
            "{location}: {:?}",
            log.lock().unwrap()
        );
    }

    let log = hook_log();
    let hook_log = Arc::clone(&log);
    let _response = install_scheduled_response_hook(move |url, sends_token| {
        hook_log.lock().unwrap().push((url.to_owned(), sends_token));
        Ok(redirect_to("/loop"))
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context("redirect-token", 50, &time));
    let error = fetch_text(FIRST_URL).expect_err("redirect loop");
    assert!(error.contains("redirect"), "{error}");
    assert!(log.lock().unwrap().len() <= 4, "{:?}", log.lock().unwrap());
}

#[test]
fn a_403_with_retry_after_is_a_secondary_rate_limit_and_fails_closed() {
    let attempts = Arc::new(Mutex::new(0usize));
    let hook_attempts = Arc::clone(&attempts);
    let _response = install_scheduled_response_hook(move |_, _| {
        *hook_attempts.lock().unwrap() += 1;
        if *hook_attempts.lock().unwrap() == 1 {
            let mut limited = response(403, "secondary limit");
            limited.headers = vec![("retry-after".to_owned(), "5".to_owned())];
            Ok(limited)
        } else {
            Ok(response(200, "recovered"))
        }
    });
    let time = fake_time();
    let context = install_scheduled_context(fake_context("rate-token", 10, &time));
    assert_eq!(fetch_text(FIRST_URL).expect("retried"), "recovered");
    assert_eq!(time.lock().unwrap().sleeps, [5]);
    drop(context);
    drop(_response);

    // A plain 403 without any rate-limit header is still an ordinary error.
    let plain = Arc::new(Mutex::new(0usize));
    let plain_attempts = Arc::clone(&plain);
    let _plain = install_scheduled_response_hook(move |_, _| {
        *plain_attempts.lock().unwrap() += 1;
        Ok(response(403, "forbidden"))
    });
    let _context = install_scheduled_context(fake_context("rate-token", 10, &time));
    assert!(fetch_text(FIRST_URL)
        .expect_err("forbidden")
        .contains("403"));
    assert_eq!(*plain.lock().unwrap(), 1);
}

#[test]
fn an_optional_fetch_cannot_swallow_a_secondary_rate_limit() {
    let mut responses = recorded_scheduled_responses();
    let mut limited = response(403, "secondary limit");
    limited.headers = vec![("retry-after".to_owned(), "1000".to_owned())];
    responses.insert(
        format!(
            "https://huggingface.co/datasets/{SHARED_DATASET}/resolve/{}/README.md",
            DATASET_SHA_FOR_TESTS
        ),
        limited,
    );
    let run = run_offline(
        "secondary-limit",
        responses,
        "rate-token",
        SCHEDULED_HTTP_REQUESTS,
    );
    // Since #228 a retry wait that would exceed the wall-clock budget stops the
    // collection gracefully and emits the items collected so far.
    let notes = run
        .result
        .as_ref()
        .expect("the optional README fetch rate limit stops gracefully");
    assert!(run.time.lock().unwrap().sleeps.is_empty());
    assert!(Path::new(&run.out).join("nodes.parquet").exists());
    let ids = read_table(&format!("{}/nodes.parquet", run.out))
        .expect("nodes")
        .iter()
        .filter_map(|row| cell(row, "id").map(str::to_owned))
        .collect::<Vec<_>>();
    assert!(
        !ids.iter().any(|id| id == SHARED_DATASET),
        "rate-limited dataset must not be collected: {ids:?}"
    );
    assert!(
        !notes
            .iter()
            .any(|note| note.id == SHARED_DATASET
                && note.reason == SkipReason::MissingMetadataFile),
        "rate limit must not be recorded as missing metadata: {notes:?}"
    );
}
