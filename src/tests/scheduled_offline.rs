use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use crate::embedded::SEARCH_SO101_SCHEDULED_JSON;
use crate::live::{fetch_text, TempDirGuard};
use crate::parquet::read_table;
use crate::scheduled::{
    load_committed_scheduled, load_scheduled_definition, scheduled_search_write_parquet,
    ScheduledQuery, SCHEDULED_GITHUB_REPOSITORIES_CEILING, SCHEDULED_GITHUB_REST_REQUESTS,
    SCHEDULED_GITHUB_SEARCHES, SCHEDULED_HF_API_REQUESTS, SCHEDULED_HF_DATASETS_CEILING,
    SCHEDULED_HF_DATASET_SEARCHES, SCHEDULED_HF_MODELS_CEILING, SCHEDULED_HF_MODEL_SEARCHES,
    SCHEDULED_HF_RESOLVER_REQUESTS, SCHEDULED_HTTP_REQUESTS, SCHEDULED_RAW_REQUESTS,
    SCHEDULED_WALL_CLOCK_BUDGET,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, scheduled_curl_config,
    ScheduledContextGuard, ScheduledResponseHookGuard,
};
use crate::search::{
    load_committed_search, load_search_definition, GITHUB_REPOSITORIES_CEILING,
    HUGGINGFACE_DATASETS_CEILING,
};
use crate::skipped::{read_skipped_table, SkipReason, SkippedCandidate};

use super::scheduled_support::*;

const FIRST_URL: &str = "https://api.github.com/repos/TheRobotStudio/SO-ARM100/commits/HEAD";

struct OfflineRun {
    out: String,
    result: Result<Vec<SkippedCandidate>, String>,
    log: RequestLog,
    time: SharedTime,
    _out_guard: TempDirGuard,
    _response_guard: ScheduledResponseHookGuard,
    _context_guard: ScheduledContextGuard,
}

fn run_offline(tag: &str, responses: ResponseMap, token: &str, budget: usize) -> OfflineRun {
    let out = format!(
        "{}/priora-scheduled-offline-{}-{tag}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let out_guard = TempDirGuard(out.clone());
    let log = Rc::new(RefCell::new(Vec::new()));
    let time = fake_time();
    let response_guard =
        install_scheduled_response_hook(scheduled_transport(responses, Rc::clone(&log)));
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

fn cell<'a>(row: &'a [(String, Option<String>)], name: &str) -> Option<&'a str> {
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
        ]
    );
    assert_eq!(
        definition.hf_models,
        vec![ScheduledQuery {
            query: "so101".to_owned(),
            limit: 15,
        }]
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
    assert_eq!(SCHEDULED_HF_DATASET_SEARCHES, 2);
    assert_eq!(SCHEDULED_HF_MODEL_SEARCHES, 1);
    assert_eq!(SCHEDULED_GITHUB_SEARCHES, 2);
    assert_eq!(SCHEDULED_HF_DATASETS_CEILING, 55);
    assert_eq!(SCHEDULED_HF_MODELS_CEILING, 15);
    assert_eq!(SCHEDULED_GITHUB_REPOSITORIES_CEILING, 16);

    let mut document: serde_json::Value =
        serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("scheduled JSON");
    document["huggingface"]["datasets"][0]["limit"] = serde_json::json!(41);
    let error = load_scheduled_definition(&document.to_string(), "over-sum")
        .expect_err("56 datasets must be refused");
    assert!(
        error.contains("55"),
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
fn full_cap_scheduled_run_issues_exactly_264_requests_with_github_only_tokens() {
    let run = run_offline(
        "full-cap",
        full_cap_scheduled_responses(),
        "full-cap-token",
        SCHEDULED_HTTP_REQUESTS,
    );
    run.result.as_ref().expect("full-cap scheduled run");
    let requests = run.log.borrow();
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
    assert_eq!(rest, 20);
    assert_eq!(rest, SCHEDULED_GITHUB_REST_REQUESTS);
    assert_eq!(hf_api, 77);
    assert_eq!(hf_api, SCHEDULED_HF_API_REQUESTS);
    assert_eq!(resolver, 132);
    assert_eq!(resolver, SCHEDULED_HF_RESOLVER_REQUESTS);
    assert_eq!(raw, 35);
    assert_eq!(raw, SCHEDULED_RAW_REQUESTS);
    assert_eq!(requests.len(), 264);
    assert_eq!(requests.len(), SCHEDULED_HTTP_REQUESTS);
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
fn request_budget_fails_before_attempt_n_plus_one_and_leaves_no_output() {
    // Seven fails in the pinned prefix. 263 is subtler: attempt 264 would be
    // the final optional LICENSE, whose existing helper maps errors to None;
    // the retained scheduled fatal error must still fail the whole run.
    for (tag, budget) in [("small-budget", 7), ("last-optional-budget", 263)] {
        let run = run_offline(tag, full_cap_scheduled_responses(), "budget-token", budget);
        let error = run.result.as_ref().expect_err("budget must fail");
        assert!(
            error.contains(&format!("{budget}-request HTTP budget")),
            "{error}"
        );
        assert_eq!(run.log.borrow().len(), budget);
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
    assert!(run.time.borrow().sleeps.is_empty());
    assert_eq!(run.log.borrow().len(), 1);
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
    assert!(run.time.borrow().sleeps.is_empty());
    assert_eq!(run.log.borrow().len(), 1);
    assert!(!Path::new(&run.out).exists());
}

#[test]
fn one_rate_limit_sleeps_exactly_retry_after_then_succeeds() {
    let url = "https://huggingface.co/api/datasets/rate-limit-probe";
    let attempts = Rc::new(RefCell::new(0usize));
    let hook_attempts = Rc::clone(&attempts);
    let _response = install_scheduled_response_hook(move |_, sends_token| {
        assert!(!sends_token);
        *hook_attempts.borrow_mut() += 1;
        if *hook_attempts.borrow() == 1 {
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
    assert_eq!(*attempts.borrow(), 2);
    assert_eq!(time.borrow().sleeps, [5]);
}

#[test]
fn zero_or_past_rate_limit_waits_still_sleep_at_least_one_second() {
    // A retry-after of 0 and a reset already in the past must not turn the
    // retries into a tight loop.
    let attempts = Rc::new(RefCell::new(0usize));
    let hook_attempts = Rc::clone(&attempts);
    let _response = install_scheduled_response_hook(move |_, _| {
        *hook_attempts.borrow_mut() += 1;
        let mut limited = response(
            if *hook_attempts.borrow() == 1 {
                429
            } else {
                403
            },
            "limited",
        );
        limited.headers = if *hook_attempts.borrow() == 1 {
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
    assert_eq!(*attempts.borrow(), 3);
    assert_eq!(time.borrow().sleeps, [1, 1]);
}

#[test]
fn three_rate_limits_fail_after_two_nonzero_sleeps_and_three_attempts() {
    let attempts = Rc::new(RefCell::new(0usize));
    let hook_attempts = Rc::clone(&attempts);
    let _response = install_scheduled_response_hook(move |_, _| {
        *hook_attempts.borrow_mut() += 1;
        Ok(response(429, "limited"))
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context("rate-token", 10, &time));
    let error = fetch_text("https://huggingface.co/api/datasets/always-limited")
        .expect_err("three attempts must fail");
    assert!(error.contains("3 attempts"), "{error}");
    assert_eq!(*attempts.borrow(), 3);
    assert_eq!(time.borrow().sleeps, [60, 60]);
    assert!(time.borrow().sleeps.iter().all(|seconds| *seconds >= 1));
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
        3,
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
        ])
    );
    assert_eq!(
        read_skipped_table(&run.out).expect("read recorded skips"),
        *notes
    );
    assert!(notes.iter().all(|note| note.id != SHARED_DATASET));
    assert!(notes.iter().all(|note| note.id != SHARED_REPO));
    assert!(notes.iter().all(|note| note.id != PINNED_DUPLICATE));

    let requests = run.log.borrow();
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
    assert!(requests.iter().all(|(url, _)| !url.contains("page=2")));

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

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/scheduled-search");
    let regenerate = std::env::var("PRIORA_WRITE_SCHEDULED_FIXTURE")
        .ok()
        .as_deref()
        == Some("1");
    if regenerate {
        fs::create_dir_all(&fixture).expect("create scheduled fixture directory");
    }
    for table in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "skipped.parquet",
    ] {
        let actual = fs::read(format!("{}/{table}", run.out)).expect("generated table");
        if regenerate {
            fs::write(fixture.join(table), actual).expect("write scheduled fixture");
        } else {
            assert_eq!(
                actual,
                fs::read(fixture.join(table)).expect("committed scheduled fixture"),
                "{table} differs from the committed scheduled fixture"
            );
        }
    }
}
