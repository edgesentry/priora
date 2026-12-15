use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use crate::attribution::{validate_attribution_bytes, ATTRIBUTION_FILE};
use crate::bundle::{bundle, validate_bundle_rows};
use crate::embedded::SEARCH_SO101_SCHEDULED_JSON;
use crate::live::{fetch_text, TempDirGuard};
use crate::parquet::{
    read_table, read_table_column_names, table_with_production_columns_named, write_table,
};
use crate::publish_check::publish_violations;
use crate::publish_layout::publish_layout;
use crate::publish_upload_plan::publish_upload_plan;
use crate::scheduled::{
    load_committed_scheduled, load_scheduled_definition, scheduled_search_write_parquet,
    ScheduledMenagerie, ScheduledQuery, SCHEDULED_GITHUB_NOMINAL_REQUESTS,
    SCHEDULED_GITHUB_REPOSITORIES_CEILING, SCHEDULED_GITHUB_REQUEST_CAP,
    SCHEDULED_GITHUB_REST_REQUESTS, SCHEDULED_GITHUB_SEARCHES, SCHEDULED_HF_API_REQUESTS,
    SCHEDULED_HF_DATASETS_CEILING, SCHEDULED_HF_DATASET_SEARCHES, SCHEDULED_HF_MODELS_CEILING,
    SCHEDULED_HF_MODEL_SEARCHES, SCHEDULED_HF_NOMINAL_REQUESTS, SCHEDULED_HF_REQUEST_CAP,
    SCHEDULED_HF_RESOLVER_REQUESTS, SCHEDULED_HTTP_HEADROOM, SCHEDULED_HTTP_REQUESTS,
    SCHEDULED_MENAGERIE_ASSETS_CEILING, SCHEDULED_MENAGERIE_NOMINAL_REQUESTS,
    SCHEDULED_MENAGERIE_REQUEST_CAP, SCHEDULED_NOMINAL_HTTP_REQUESTS, SCHEDULED_RAW_REQUESTS,
    SCHEDULED_REQUEST_CAP, SCHEDULED_WALL_CLOCK_BUDGET,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, scheduled_curl_args,
    scheduled_curl_config, ScheduledContextGuard, ScheduledResponseHookGuard, ScheduledSource,
    SourceBudgets,
};
use crate::schema::is_rfc3339_utc_seconds;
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
    assert_eq!(run.log.borrow().len(), SCHEDULED_NOMINAL_HTTP_REQUESTS + 1);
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

fn hook_log() -> RequestLog {
    Rc::new(RefCell::new(Vec::new()))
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
    let hook_log = Rc::clone(&log);
    let _response = install_scheduled_response_hook(move |url, sends_token| {
        hook_log.borrow_mut().push((url.to_owned(), sends_token));
        Ok(match url {
            FIRST_URL => redirect_to("/repos/TheRobotStudio/SO-ARM100/commits/moved"),
            _ => response(200, "followed"),
        })
    });
    let time = fake_time();
    let guard = install_scheduled_context(fake_context("redirect-token", 2, &time));
    assert_eq!(fetch_text(FIRST_URL).expect("same-host hop"), "followed");
    let seen = log.borrow().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen
        .iter()
        .all(|(url, token)| url.starts_with("https://api.github.com/") && *token));
    drop(guard);

    log.borrow_mut().clear();
    let _context = install_scheduled_context(fake_context("redirect-token", 1, &time));
    let error = fetch_text(FIRST_URL).expect_err("the hop is over the budget");
    assert!(error.contains("1-request HTTP budget"), "{error}");
    assert_eq!(
        log.borrow().len(),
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
        let hook_log = Rc::clone(&log);
        let target = location.to_owned();
        let _response = install_scheduled_response_hook(move |url, sends_token| {
            hook_log.borrow_mut().push((url.to_owned(), sends_token));
            Ok(redirect_to(&target))
        });
        let time = fake_time();
        let _context = install_scheduled_context(fake_context("redirect-token", 50, &time));
        let error = fetch_text(FIRST_URL).expect_err("off-host redirect");
        assert!(error.contains("redirect"), "{location}: {error}");
        assert!(!error.contains("redirect-token"), "{error}");
        assert_eq!(log.borrow().len(), 1, "{location}: {:?}", log.borrow());
    }

    let log = hook_log();
    let hook_log = Rc::clone(&log);
    let _response = install_scheduled_response_hook(move |url, sends_token| {
        hook_log.borrow_mut().push((url.to_owned(), sends_token));
        Ok(redirect_to("/loop"))
    });
    let time = fake_time();
    let _context = install_scheduled_context(fake_context("redirect-token", 50, &time));
    let error = fetch_text(FIRST_URL).expect_err("redirect loop");
    assert!(error.contains("redirect"), "{error}");
    assert!(log.borrow().len() <= 4, "{:?}", log.borrow());
}

#[test]
fn a_403_with_retry_after_is_a_secondary_rate_limit_and_fails_closed() {
    let attempts = Rc::new(RefCell::new(0usize));
    let hook_attempts = Rc::clone(&attempts);
    let _response = install_scheduled_response_hook(move |_, _| {
        *hook_attempts.borrow_mut() += 1;
        if *hook_attempts.borrow() == 1 {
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
    assert_eq!(time.borrow().sleeps, [5]);
    drop(context);
    drop(_response);

    // A plain 403 without any rate-limit header is still an ordinary error.
    let plain = Rc::new(RefCell::new(0usize));
    let plain_attempts = Rc::clone(&plain);
    let _plain = install_scheduled_response_hook(move |_, _| {
        *plain_attempts.borrow_mut() += 1;
        Ok(response(403, "forbidden"))
    });
    let _context = install_scheduled_context(fake_context("rate-token", 10, &time));
    assert!(fetch_text(FIRST_URL)
        .expect_err("forbidden")
        .contains("403"));
    assert_eq!(*plain.borrow(), 1);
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
    let error = run
        .result
        .as_ref()
        .expect_err("the optional README fetch hit a rate limit");
    assert!(error.contains("15-minute"), "{error}");
    assert!(run.time.borrow().sleeps.is_empty());
    assert!(!Path::new(&run.out).exists());
}

#[test]
fn private_repository_results_are_dropped_without_naming_them() {
    let mut responses = recorded_scheduled_responses();
    let urdf = ScheduledQuery {
        query: "so101 urdf in:name,description,readme".to_owned(),
        limit: 8,
    };
    responses.insert(
        crate::search::github_repositories_query_url(&urdf.query, urdf.limit),
        response(
            200,
            format!(
                r#"{{"items":[{{"full_name":"{SEARCH_ASSET}","private":false}},{{"full_name":"secret-org/private-so101","private":true}},{{"full_name":"../private/escape","private":true}}]}}"#
            ),
        ),
    );
    let run = run_offline(
        "private-repo",
        responses,
        "private-token",
        SCHEDULED_HTTP_REQUESTS,
    );
    run.result
        .as_ref()
        .expect("private entries are dropped, not fatal");
    for (url, _) in run.log.borrow().iter() {
        assert!(
            !url.contains("secret-org") && !url.contains("escape"),
            "{url}"
        );
    }
    for file in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "skipped.parquet",
    ] {
        let bytes = fs::read(Path::new(&run.out).join(file)).expect("output file");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains("secret-org") && !text.contains("escape"),
            "{file}"
        );
    }
}

#[test]
fn scheduled_definition_names_its_request_cap_and_holds_recorded_full_cap_run() {
    let definition = load_committed_scheduled().expect("committed scheduled definition");
    assert_eq!(definition.request_cap, SCHEDULED_REQUEST_CAP);
    assert_eq!(SCHEDULED_REQUEST_CAP, SCHEDULED_HTTP_REQUESTS);

    let mut missing_cap: serde_json::Value =
        serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("scheduled JSON");
    missing_cap
        .as_object_mut()
        .expect("object root")
        .remove("request_cap");
    let err = load_scheduled_definition(&missing_cap.to_string(), "missing-cap")
        .expect_err("missing request_cap must be refused");
    assert!(err.contains("request_cap"), "{err}");

    let mut over_cap: serde_json::Value =
        serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("scheduled JSON");
    over_cap["request_cap"] = serde_json::json!(SCHEDULED_REQUEST_CAP + 1);
    let err = load_scheduled_definition(&over_cap.to_string(), "over-cap")
        .expect_err("over-ceiling request_cap must be refused");
    assert!(
        err.contains(&SCHEDULED_REQUEST_CAP.to_string()),
        "error must name the cap constant: {err}"
    );

    let run = run_offline(
        "named-request-cap",
        full_cap_scheduled_responses(),
        "cap-token",
        definition.request_cap,
    );
    run.result.as_ref().expect("full-cap run within named cap");
    let total = run.log.borrow().len();
    assert_eq!(total, SCHEDULED_NOMINAL_HTTP_REQUESTS);
    assert!(
        total <= SCHEDULED_REQUEST_CAP,
        "full-cap run made {total} requests, over SCHEDULED_REQUEST_CAP ({SCHEDULED_REQUEST_CAP})"
    );
}

#[test]
fn widened_scheduled_run_links_only_source_asserted_robots_records_unconfirmed_skips_and_keeps_conflicts_visible(
) {
    let run = run_offline(
        "issue-194-links-and-skips",
        recorded_scheduled_responses(),
        "widened-token",
        SCHEDULED_REQUEST_CAP,
    );
    let notes = run
        .result
        .as_ref()
        .expect("widened recorded scheduled run must succeed");

    let nodes = read_table(&format!("{}/nodes.parquet", run.out)).expect("nodes");
    let edges = read_table(&format!("{}/edges.parquet", run.out)).expect("edges");
    let conflicts = read_table(&format!("{}/conflicts.parquet", run.out)).expect("conflicts");

    // Every emitted node, edge, and conflict must satisfy src/bundle.rs admission rules.
    let violations = validate_bundle_rows(&nodes, &edges, &conflicts);
    assert!(
        violations.is_empty(),
        "widened scheduled output violated bundle admission rules: {violations:#?}"
    );

    // Every edge must carry a public https:// asserting_source.
    for edge in &edges {
        let source = cell(edge, "asserting_source").expect("asserting_source");
        assert!(
            source.starts_with("https://"),
            "edge asserting_source must be https://: {edge:?}"
        );
    }

    // Widened LeRobot dataset beyond SO-100/SO-101 carries #193 fields and links to ALOHA.
    let aloha_ds = nodes
        .iter()
        .find(|row| cell(row, "id") == Some(ALOHA_DATASET))
        .expect("ALOHA dataset node");
    assert_eq!(cell(aloha_ds, "robot_type"), Some("aloha"));
    assert_eq!(cell(aloha_ds, "total_episodes"), Some("50"));
    assert_eq!(cell(aloha_ds, "total_tasks"), Some("2"));
    let tasks_url = cell(aloha_ds, "tasks_parquet_url").expect("tasks_parquet_url");
    assert!(tasks_url.ends_with("/meta/tasks.parquet"), "{tasks_url}");

    assert!(edges.iter().any(|edge| {
        cell(edge, "from") == Some(ALOHA_DATASET)
            && cell(edge, "to") == Some("ALOHA")
            && cell(edge, "relation") == Some("uses")
            && cell(edge, "asserting_source") == cell(aloha_ds, "info_json_url")
    }));
    assert!(edges.iter().any(|edge| {
        cell(edge, "from") == Some(ALOHA_MODEL)
            && cell(edge, "to") == Some(ALOHA_DATASET)
            && cell(edge, "relation") == Some("derived_from")
    }));

    // Tasks extracted from meta/tasks.parquet emit Task nodes and has_task edges backed by tasks_parquet_url.
    let task_nodes: Vec<_> = nodes
        .iter()
        .filter(|row| cell(row, "kind") == Some("Task"))
        .collect();
    assert_eq!(task_nodes.len(), 2, "expected 2 Task nodes: {task_nodes:?}");
    let task_labels: BTreeSet<&str> = task_nodes
        .iter()
        .filter_map(|row| cell(row, "label"))
        .collect();
    assert_eq!(
        task_labels,
        BTreeSet::from(["Insert peg into socket", "Transfer cube between arms"])
    );
    for task in &task_nodes {
        let task_id = cell(task, "id").expect("task id");
        assert_eq!(cell(task, "source_url"), Some(tasks_url));
        assert!(edges.iter().any(|edge| {
            cell(edge, "from") == Some(ALOHA_DATASET)
                && cell(edge, "to") == Some(task_id)
                && cell(edge, "relation") == Some("has_task")
                && cell(edge, "asserting_source") == Some(tasks_url)
        }));
    }

    // Widened MuJoCo Menagerie assets link to known robots via public README assertions.
    assert!(edges.iter().any(|edge| {
        cell(edge, "from") == Some(MENAGERIE_ALOHA)
            && cell(edge, "to") == Some("ALOHA")
            && cell(edge, "relation") == Some("describes")
    }));
    assert!(edges.iter().any(|edge| {
        cell(edge, "from") == Some(MENAGERIE_PANDA_CONFLICT)
            && cell(edge, "to") == Some("Franka-Panda")
            && cell(edge, "relation") == Some("describes")
    }));

    // Unresolved Menagerie derivation conflict stays visible.
    assert!(conflicts.iter().any(|row| {
        cell(row, "conflict_id") == Some("menagerie-upstream-commit")
            && cell(row, "subject").is_some_and(|s| s.contains(MENAGERIE_PANDA_CONFLICT))
            && cell(row, "status") == Some("unresolved")
    }));

    // Unknown robot_type dataset and unknown Menagerie asset stay unlinked and are recorded as unconfirmed.
    assert!(nodes
        .iter()
        .any(|row| cell(row, "id") == Some(UNKNOWN_ROBOT_DATASET)));
    assert!(edges.iter().all(|edge| {
        cell(edge, "from") != Some(UNKNOWN_ROBOT_DATASET) || cell(edge, "relation") != Some("uses")
    }));
    assert!(edges
        .iter()
        .all(|edge| { cell(edge, "from") != Some(MENAGERIE_UNKNOWN) }));
    assert!(notes.iter().any(|note| {
        note.id == UNKNOWN_ROBOT_DATASET && note.reason == SkipReason::UnconfirmedRobotType
    }));
    assert!(notes.iter().any(|note| {
        note.id == MENAGERIE_UNKNOWN && note.reason == SkipReason::UnconfirmedRobotType
    }));
}

#[test]
fn scheduled_definition_names_per_source_request_caps_and_holds_full_cap_run_to_named_constants() {
    let definition = load_committed_scheduled().expect("committed scheduled definition");
    assert_eq!(definition.hf_request_cap, SCHEDULED_HF_REQUEST_CAP);
    assert_eq!(definition.github_request_cap, SCHEDULED_GITHUB_REQUEST_CAP);
    assert_eq!(
        definition.mujoco_menagerie.request_cap,
        SCHEDULED_MENAGERIE_REQUEST_CAP
    );
    assert_eq!(
        definition.hf_request_cap
            + definition.github_request_cap
            + definition.mujoco_menagerie.request_cap,
        SCHEDULED_REQUEST_CAP
    );

    // Per-source request_cap over its named ceiling is refused.
    for (section, ceiling) in [
        ("huggingface", SCHEDULED_HF_REQUEST_CAP),
        ("github", SCHEDULED_GITHUB_REQUEST_CAP),
        ("mujoco_menagerie", SCHEDULED_MENAGERIE_REQUEST_CAP),
    ] {
        let mut over: serde_json::Value =
            serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("scheduled JSON");
        over[section]["request_cap"] = serde_json::json!(ceiling + 1);
        let err = load_scheduled_definition(&over.to_string(), "over-source-cap")
            .expect_err("over-ceiling per-source request_cap must be refused");
        assert!(
            err.contains(&ceiling.to_string()),
            "error for {section} must name ceiling {ceiling}: {err}"
        );
    }

    // Full-cap recorded run stays within every per-source named constant and the total constant.
    let out = format!(
        "{}/priora-scheduled-per-source-cap-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let _out_guard = TempDirGuard(out.clone());
    let log = Rc::new(RefCell::new(Vec::new()));
    let time = fake_time();
    let _response = install_scheduled_response_hook(scheduled_transport(
        full_cap_scheduled_responses(),
        Rc::clone(&log),
    ));
    let _context = install_scheduled_context(fake_context_with_source_caps(
        "source-cap-token",
        SCHEDULED_REQUEST_CAP,
        SourceBudgets::scheduled_default(),
        &time,
    ));
    scheduled_search_write_parquet(&out).expect("full-cap run within per-source caps");

    let requests = log.borrow();
    let hf_count = requests
        .iter()
        .filter(|(url, _)| ScheduledSource::for_url(url) == ScheduledSource::HuggingFace)
        .count();
    let github_count = requests
        .iter()
        .filter(|(url, _)| ScheduledSource::for_url(url) == ScheduledSource::GitHub)
        .count();
    let menagerie_count = requests
        .iter()
        .filter(|(url, _)| ScheduledSource::for_url(url) == ScheduledSource::MujocoMenagerie)
        .count();

    assert_eq!(hf_count, SCHEDULED_HF_NOMINAL_REQUESTS);
    assert!(hf_count <= SCHEDULED_HF_REQUEST_CAP);
    assert_eq!(github_count, SCHEDULED_GITHUB_NOMINAL_REQUESTS);
    assert!(github_count <= SCHEDULED_GITHUB_REQUEST_CAP);
    assert_eq!(menagerie_count, SCHEDULED_MENAGERIE_NOMINAL_REQUESTS);
    assert!(menagerie_count <= SCHEDULED_MENAGERIE_REQUEST_CAP);
    assert_eq!(
        hf_count + github_count + menagerie_count,
        SCHEDULED_NOMINAL_HTTP_REQUESTS
    );
    assert!(requests.len() <= SCHEDULED_REQUEST_CAP);

    // Exceeding one source's cap fails closed even when total budget has headroom.
    let tight_out = format!(
        "{}/priora-scheduled-tight-menagerie-cap-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&tight_out);
    let _tight_guard = TempDirGuard(tight_out.clone());
    let tight_log = Rc::new(RefCell::new(Vec::new()));
    let _tight_response = install_scheduled_response_hook(scheduled_transport(
        full_cap_scheduled_responses(),
        Rc::clone(&tight_log),
    ));
    let _tight_context = install_scheduled_context(fake_context_with_source_caps(
        "tight-cap-token",
        SCHEDULED_REQUEST_CAP,
        SourceBudgets {
            huggingface: SCHEDULED_HF_REQUEST_CAP,
            github: SCHEDULED_GITHUB_REQUEST_CAP,
            mujoco_menagerie: 5,
        },
        &time,
    ));
    let err = scheduled_search_write_parquet(&tight_out)
        .expect_err("tight menagerie cap must fail closed");
    assert!(
        err.contains("5-request mujoco_menagerie HTTP budget"),
        "{err}"
    );
    assert!(!Path::new(&tight_out).exists());

    // Client live-search keeps its current ceilings unchanged.
    assert_eq!(HUGGINGFACE_DATASETS_CEILING, 10);
    assert_eq!(GITHUB_REPOSITORIES_CEILING, 3);
    let client = load_committed_search().expect("client search definition");
    assert_eq!(client.hf_datasets, 10);
    assert_eq!(client.github_repos, 3);
}

#[test]
fn widened_scheduled_publication_enforces_allowlist_and_publishes_source_attribution_with_licenses()
{
    let run = run_offline(
        "issue-194-publish-attribution",
        recorded_scheduled_responses(),
        "publish-token",
        SCHEDULED_REQUEST_CAP,
    );
    run.result.as_ref().expect("widened recorded scheduled run");

    let nodes = read_table(&format!("{}/nodes.parquet", run.out)).expect("nodes");
    let edges = read_table(&format!("{}/edges.parquet", run.out)).expect("edges");
    let conflicts = read_table(&format!("{}/conflicts.parquet", run.out)).expect("conflicts");
    let skipped = read_table(&format!("{}/skipped.parquet", run.out)).expect("skipped");

    // Only allow-listed ids, relationships, source URLs, and bounded short values are emitted.
    let violations = publish_violations(&nodes, &edges, &conflicts, &skipped);
    assert!(
        violations.is_empty(),
        "publish allow-list violations: {violations:#?}"
    );

    // Attribution sidecar is written, valid, and names each catalog and collected source + license.
    let attr_path = Path::new(&run.out).join(ATTRIBUTION_FILE);
    let attr_bytes = fs::read(&attr_path).expect("read attribution.json");
    validate_attribution_bytes(&attr_bytes, ATTRIBUTION_FILE).expect("valid attribution");
    let attr: serde_json::Value = serde_json::from_slice(&attr_bytes).expect("parse attribution");
    let catalogs = attr["catalogs"].as_array().expect("catalogs array");
    assert!(catalogs.iter().any(|c| {
        c["source_url"].as_str() == Some("https://github.com/google-deepmind/mujoco_menagerie")
            && c["license"].as_str() == Some("Apache-2.0")
    }));
    let sources = attr["sources"].as_array().expect("sources array");
    assert!(sources.iter().any(|s| {
        s["id"].as_str() == Some(ALOHA_MODEL) && s["license"].as_str() == Some("MIT")
    }));
    assert!(sources.iter().any(|s| {
        s["id"].as_str() == Some(MENAGERIE_ALOHA) && s["license"].as_str() == Some("Apache-2.0")
    }));
    assert!(sources.iter().any(|s| {
        s["id"].as_str() == Some("ALOHA") && s["license"].as_str() == Some("unasserted")
    }));

    // Forbidden payload fields in attribution are rejected.
    let mut bad_attr = attr.clone();
    bad_attr["sources"][0]["page_body"] = serde_json::json!("<html>full body</html>");
    let err = validate_attribution_bytes(bad_attr.to_string().as_bytes(), "bad-attr")
        .expect_err("forbidden attribution field must be rejected");
    assert!(err.contains("forbidden attribution field"), "{err}");

    // Bundle -> publish-layout -> publish-upload-plan carries attribution.json with SHA-256.
    let bundle_dir = format!("{}-bundle", run.out);
    let published_dir = format!("{}-published", run.out);
    let _bundle_guard = TempDirGuard(bundle_dir.clone());
    let _published_guard = TempDirGuard(published_dir.clone());

    bundle(&run.out, &bundle_dir, "widened-20261215-1").expect("bundle widened snapshot");
    assert!(Path::new(&bundle_dir).join(ATTRIBUTION_FILE).is_file());
    publish_layout(&bundle_dir, &published_dir).expect("publish widened snapshot");
    let snap_dir = Path::new(&published_dir).join("v1/snapshots/widened-20261215-1");
    assert!(snap_dir.join(ATTRIBUTION_FILE).is_file());
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(snap_dir.join("manifest.json")).expect("manifest"))
            .expect("manifest JSON");
    assert!(
        manifest["files"][ATTRIBUTION_FILE]["sha256"]
            .as_str()
            .is_some(),
        "snapshot manifest must checksum attribution.json"
    );
    let plan = publish_upload_plan(&["publish-upload-plan".to_owned(), published_dir.clone()])
        .expect("publish-upload-plan with attribution.json");
    assert!(plan.contains("attribution.json"), "{plan}");
}

#[test]
fn widened_scheduled_run_records_asserting_fetch_retrieved_at_on_every_edge() {
    let custom_retrieved = "2026-12-06T12:34:56Z";
    let out = format!(
        "{}/priora-scheduled-offline-{}-issue-194-edge-retrieved-at",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&out);
    let _guard = TempDirGuard(out.clone());
    let time = fake_time();
    let clock = Rc::clone(&time);
    let sleeper = Rc::clone(&time);
    let _context = install_scheduled_context(crate::scheduled_fetch::ScheduledContext::for_test(
        "edge-time-token",
        SCHEDULED_REQUEST_CAP,
        custom_retrieved,
        move || clock.borrow().now,
        move |seconds| {
            let mut time = sleeper.borrow_mut();
            time.now += seconds;
            time.sleeps.push(seconds);
        },
    ));
    let responses = recorded_scheduled_responses();
    let _hook = install_scheduled_response_hook(move |url, _| {
        responses
            .get(url)
            .cloned()
            .ok_or_else(|| format!("unexpected scheduled URL '{url}'"))
    });

    scheduled_search_write_parquet(&out).expect("widened scheduled run must succeed");
    let nodes = read_table(&format!("{out}/nodes.parquet")).expect("nodes");
    let edges = read_table(&format!("{out}/edges.parquet")).expect("edges");
    assert!(!edges.is_empty(), "widened run must emit edges");

    let relations: BTreeSet<&str> = edges
        .iter()
        .filter_map(|row| cell(row, "relation"))
        .collect();
    assert_eq!(
        relations,
        BTreeSet::from(["uses", "has_task", "derived_from", "describes"]),
        "widened run must cover all four rebuild edge relations"
    );

    for edge in &edges {
        let edge_ts = cell(edge, "retrieved_at").expect("every edge must carry retrieved_at");
        assert!(
            is_rfc3339_utc_seconds(edge_ts),
            "edge retrieved_at must be RFC 3339 UTC with trailing Z: {edge_ts}"
        );
        assert_eq!(
            edge_ts, custom_retrieved,
            "edge must carry the recorded asserting fetch clock: {edge:?}"
        );
        let from_id = cell(edge, "from").expect("from");
        let from_node = nodes
            .iter()
            .find(|node| cell(node, "id") == Some(from_id))
            .expect("from node");
        assert_eq!(
            Some(edge_ts),
            cell(from_node, "retrieved_at"),
            "edge retrieved_at must match its asserting node's retrieved_at"
        );
    }
}

#[test]
fn publish_keeps_edge_retrieved_at_column_and_still_rejects_non_allowlisted_fields() {
    let run = run_offline(
        "issue-194-publish-edge-retrieved-at",
        recorded_scheduled_responses(),
        "publish-edge-token",
        SCHEDULED_REQUEST_CAP,
    );
    run.result.as_ref().expect("widened recorded scheduled run");

    let bundle_dir = format!("{}-bundle", run.out);
    let published_dir = format!("{}-published", run.out);
    let _bundle_guard = TempDirGuard(bundle_dir.clone());
    let _published_guard = TempDirGuard(published_dir.clone());

    bundle(&run.out, &bundle_dir, "widened-edge-time-1").expect("bundle widened snapshot");
    publish_layout(&bundle_dir, &published_dir).expect("publish widened snapshot");

    let published_edges_path =
        format!("{published_dir}/v1/snapshots/widened-edge-time-1/edges.parquet");
    let columns = read_table_column_names(&published_edges_path).expect("published edge columns");
    assert!(
        columns.iter().any(|c| c == "retrieved_at"),
        "published edges.parquet must keep retrieved_at column: {columns:?}"
    );
    let published_edges = read_table(&published_edges_path).expect("published edges");
    assert!(!published_edges.is_empty());
    for edge in &published_edges {
        assert_eq!(cell(edge, "retrieved_at"), Some(RETRIEVED));
    }

    // Mutate the bundle's edges.parquet to add a non-allow-listed column and confirm publish rejects it.
    let mut bad_edges = read_table(&format!("{bundle_dir}/edges.parquet")).expect("bundle edges");
    for row in &mut bad_edges {
        row.push(("internal_note".to_owned(), Some("secret".to_owned())));
    }
    let bad_cols: Vec<String> = [
        "from",
        "to",
        "relation",
        "asserting_source",
        "retrieved_at",
        "internal_note",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let bad_table =
        table_with_production_columns_named("edges.parquet", &bad_cols, &bad_edges).expect("table");
    write_table(&format!("{bundle_dir}/edges.parquet"), &bad_table).expect("write bad edges");

    let bad_published_dir = format!("{}-bad-published", run.out);
    let _bad_published_guard = TempDirGuard(bad_published_dir.clone());
    let err = publish_layout(&bundle_dir, &bad_published_dir)
        .expect_err("non-allow-listed edge column must be rejected");
    assert!(
        err.contains("column 'internal_note' is not on the publish allow-list"),
        "{err}"
    );
}
