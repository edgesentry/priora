use std::sync::{Arc, Mutex};

use super::scheduled_support::{
    bytes_response, fake_context, fake_context_with_source_caps, fake_time, response,
    scheduled_transport, RequestLog, ResponseMap,
};
use crate::live::{fetch_bytes, fetch_text};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, is_hf_host, scheduled_curl_config,
    ScheduledResponse, ScheduledSource, SourceBudgets,
};
use crate::scheduled_parallel::with_scheduled_context;

const HF_ORIGIN: &str = "https://huggingface.co/datasets/albertwilcox/mesa-all-train-lerobot/resolve/3fb0095613c4b638e20b2278375491b5a45d2642/meta/tasks.parquet";
const HF_CDN: &str = "https://us.aws.cdn.hf.co/xet-bridge-us/meta/tasks.parquet";
const HF_CDN_UPPER: &str = "https://US.AWS.CDN.HF.CO/xet-bridge-us/meta/tasks.parquet";
const HF_LFS: &str = "https://cdn-lfs.huggingface.co/meta/tasks.parquet";
const TOKEN: &str = "scheduled-redirect-secret";

fn request_log() -> RequestLog {
    Arc::new(Mutex::new(Vec::new()))
}

fn redirect_to(location: &str) -> ScheduledResponse {
    let mut moved = response(302, "moved");
    moved.headers = vec![("location".to_owned(), location.to_owned())];
    moved
}

fn request_counts() -> (usize, usize, usize) {
    with_scheduled_context(|context| {
        (
            context.requests,
            context.hf_requests,
            context.github_requests,
        )
    })
    .expect("scheduled context")
}

#[test]
fn hf_host_allowlist_enforces_dns_labels_and_boundaries() {
    for host in [
        "huggingface.co",
        "HUGGINGFACE.CO",
        "cdn-lfs.huggingface.co",
        "CDN-LFS.HUGGINGFACE.CO",
        "us.aws.cdn.hf.co",
        "US.AWS.CDN.HF.CO",
        "cas-bridge.xethub.hf.co",
        "xn--80a.hf.co",
    ] {
        assert!(is_hf_host(host), "{host}");
        assert_eq!(
            ScheduledSource::for_url(&format!("https://{host}/file")),
            ScheduledSource::HuggingFace,
            "{host}"
        );
    }

    for host in [
        "",
        "hf.co",
        ".hf.co",
        "..hf.co",
        ".huggingface.co",
        "evil-hf.co",
        "hf.co.evil.com",
        "evil-huggingface.co",
        "huggingface.co.evil.com",
        "huggingface.co.",
        "us.aws.cdn.hf.co.",
        "us..aws.cdn.hf.co",
        "us_aws.cdn.hf.co",
        "-us.aws.cdn.hf.co",
        "us-.aws.cdn.hf.co",
        "user@us.aws.cdn.hf.co",
        "us.aws.cdn.hf.co:443",
        "us.aws.cdn.hf.co\\evil.example",
        "us.aws.cdn.hf.co ",
        "é.hf.co",
    ] {
        assert!(!is_hf_host(host), "{host}");
    }

    assert_eq!(
        ScheduledSource::for_url("https://US.AWS.CDN.HF.CO?file=tasks.parquet"),
        ScheduledSource::HuggingFace
    );
    assert_eq!(
        ScheduledSource::for_url("https://api.github.com/repos/example/repo"),
        ScheduledSource::GitHub
    );
}

#[test]
fn hf_and_cdn_urls_never_receive_a_scheduled_credential() {
    for url in [
        HF_ORIGIN,
        HF_CDN,
        HF_CDN_UPPER,
        HF_LFS,
        "https://cas-bridge.xethub.hf.co/file",
    ] {
        assert!(
            scheduled_curl_config(url, TOKEN).is_empty(),
            "credential config for {url}"
        );
    }
    assert!(
        scheduled_curl_config("https://api.github.com/repos/example/repo", TOKEN).contains(TOKEN)
    );
}

#[test]
fn hf_cdn_redirects_support_text_bytes_and_case_insensitive_hosts() {
    {
        let mut responses = ResponseMap::new();
        responses.insert(HF_ORIGIN.to_owned(), redirect_to(HF_CDN));
        responses.insert(HF_CDN.to_owned(), response(200, "xet payload"));
        let log = request_log();
        let _response =
            install_scheduled_response_hook(scheduled_transport(responses, Arc::clone(&log)));
        let time = fake_time();
        let _context = install_scheduled_context(fake_context(TOKEN, 2, &time));

        assert_eq!(fetch_text(HF_ORIGIN).expect("HF CDN text"), "xet payload");
        assert_eq!(
            log.lock().unwrap().clone(),
            vec![(HF_ORIGIN.to_owned(), false), (HF_CDN.to_owned(), false),]
        );
        assert_eq!(request_counts(), (2, 2, 0));
    }

    {
        let bytes = vec![0, 159, 146, 150];
        let mut responses = ResponseMap::new();
        responses.insert(HF_ORIGIN.to_owned(), redirect_to(HF_CDN_UPPER));
        responses.insert(HF_CDN_UPPER.to_owned(), bytes_response(200, bytes.clone()));
        let log = request_log();
        let _response =
            install_scheduled_response_hook(scheduled_transport(responses, Arc::clone(&log)));
        let time = fake_time();
        let _context = install_scheduled_context(fake_context(TOKEN, 2, &time));

        assert_eq!(fetch_bytes(HF_ORIGIN).expect("HF CDN bytes"), bytes);
        let seen = log.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                (HF_ORIGIN.to_owned(), false),
                (HF_CDN_UPPER.to_owned(), false),
            ]
        );
        assert!(seen.iter().all(|(_, sends_token)| !sends_token));
    }
}

#[test]
fn hf_redirects_allow_lfs_and_multiple_hf_cdn_hops() {
    {
        let mut responses = ResponseMap::new();
        responses.insert(HF_ORIGIN.to_owned(), redirect_to(HF_LFS));
        responses.insert(HF_LFS.to_owned(), response(200, "lfs payload"));
        let log = request_log();
        let _response =
            install_scheduled_response_hook(scheduled_transport(responses, Arc::clone(&log)));
        let time = fake_time();
        let _context = install_scheduled_context(fake_context(TOKEN, 2, &time));

        assert_eq!(fetch_text(HF_ORIGIN).expect("HF LFS text"), "lfs payload");
        assert!(log
            .lock()
            .unwrap()
            .iter()
            .all(|(_, sends_token)| !sends_token));
    }

    {
        let second = "https://cdn-lfs.huggingface.co/hop-two";
        let third = "https://us.aws.cdn.hf.co/hop-three";
        let mut responses = ResponseMap::new();
        responses.insert(HF_ORIGIN.to_owned(), redirect_to(second));
        responses.insert(second.to_owned(), redirect_to(third));
        responses.insert(third.to_owned(), response(200, "multi-hop payload"));
        let log = request_log();
        let _response =
            install_scheduled_response_hook(scheduled_transport(responses, Arc::clone(&log)));
        let time = fake_time();
        let _context = install_scheduled_context(fake_context_with_source_caps(
            TOKEN,
            3,
            SourceBudgets {
                huggingface: 3,
                github: 0,
                mujoco_menagerie: 0,
            },
            &time,
        ));

        assert_eq!(
            fetch_text(HF_ORIGIN).expect("multi-hop HF text"),
            "multi-hop payload"
        );
        let seen = log.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                (HF_ORIGIN.to_owned(), false),
                (second.to_owned(), false),
                (third.to_owned(), false),
            ]
        );
        assert_eq!(request_counts(), (3, 3, 0));
    }
}

#[test]
fn redirected_hf_hops_consume_total_and_huggingface_budgets() {
    for (total_budget, hf_budget, expected_error) in [
        (10, 1, "1-request huggingface HTTP budget"),
        (1, 10, "1-request HTTP budget"),
    ] {
        let mut responses = ResponseMap::new();
        responses.insert(HF_ORIGIN.to_owned(), redirect_to(HF_CDN));
        responses.insert(HF_CDN.to_owned(), response(200, "unreachable"));
        let log = request_log();
        let _response =
            install_scheduled_response_hook(scheduled_transport(responses, Arc::clone(&log)));
        let time = fake_time();
        let _context = install_scheduled_context(fake_context_with_source_caps(
            TOKEN,
            total_budget,
            SourceBudgets {
                huggingface: hf_budget,
                github: 100,
                mujoco_menagerie: 100,
            },
            &time,
        ));

        let error = fetch_text(HF_ORIGIN).expect_err("redirect must exceed its budget");
        assert!(error.contains(expected_error), "{error}");
        assert!(!error.contains(TOKEN), "{error}");
        assert_eq!(
            log.lock().unwrap().clone(),
            vec![(HF_ORIGIN.to_owned(), false)]
        );
        assert_eq!(request_counts(), (1, 1, 0));
    }
}

#[test]
fn malformed_and_non_hf_redirects_fail_before_a_second_request() {
    for location in [
        "http://us.aws.cdn.hf.co/xet-bridge-us/file",
        "https://evil-hf.co/file",
        "https://hf.co.evil.com/file",
        "https://evil-huggingface.co/file",
        "https://huggingface.co.evil.com/file",
        "https://hf.co/file",
        "https://.hf.co/file",
        "https://..hf.co/file",
        "https://.huggingface.co/file",
        "https://user@us.aws.cdn.hf.co/file",
        "https://user:pass@us.aws.cdn.hf.co/file",
        "https://us.aws.cdn.hf.co:443/file",
        "https://us.aws.cdn.hf.co:8443/file",
        "https://evil.example/file",
        "https://evil.example?a=.hf.co",
        "https://evil.example?x=.hf.co",
        "https://us.aws.cdn.hf.co./file",
        "https://us..aws.cdn.hf.co/file",
        "https://us_aws.cdn.hf.co/file",
        "https://us.aws.cdn.hf.co\\evil.example/file",
        "https://us.aws.cdn.hf.co /file",
        "https://é.hf.co/file",
    ] {
        assert!(!is_hf_host(location), "{location}");
        let log = request_log();
        let hook_log = Arc::clone(&log);
        let target = location.to_owned();
        let _response = install_scheduled_response_hook(move |url, sends_token| {
            hook_log.lock().unwrap().push((url.to_owned(), sends_token));
            assert_eq!(url, HF_ORIGIN);
            assert!(!sends_token);
            Ok(redirect_to(&target))
        });
        let time = fake_time();
        let _context = install_scheduled_context(fake_context(TOKEN, 10, &time));

        let error = fetch_text(HF_ORIGIN).expect_err("disallowed redirect");
        assert!(error.contains("refusing a redirect"), "{location}: {error}");
        assert!(!error.contains(TOKEN), "{location}: {error}");
        assert_eq!(
            log.lock().unwrap().clone(),
            vec![(HF_ORIGIN.to_owned(), false)],
            "{location}"
        );
    }
}

#[test]
fn hf_origins_and_cdn_hops_cannot_redirect_to_non_hf_hosts() {
    for origin in [HF_ORIGIN, HF_CDN] {
        for target in [
            "https://evil.example/file",
            "https://api.github.com/repos/example/repo",
        ] {
            let log = request_log();
            let hook_log = Arc::clone(&log);
            let location = target.to_owned();
            let _response = install_scheduled_response_hook(move |url, sends_token| {
                hook_log.lock().unwrap().push((url.to_owned(), sends_token));
                assert!(!sends_token);
                if url == origin {
                    Ok(redirect_to(&location))
                } else {
                    Ok(response(200, "unexpected off-host fetch"))
                }
            });
            let time = fake_time();
            let _context = install_scheduled_context(fake_context(TOKEN, 10, &time));

            let error = fetch_text(origin).expect_err("non-HF redirect");
            assert!(error.contains("refusing a redirect"), "{error}");
            assert!(!error.contains(TOKEN), "{error}");
            assert_eq!(log.lock().unwrap().len(), 1, "{origin} -> {target}");
        }
    }
}

#[test]
fn non_hf_origins_cannot_redirect_to_hf_hosts_or_leak_credentials() {
    for origin in [
        "https://api.github.com/repos/example/repo/commits/HEAD",
        "https://github.com/example/repo/archive/HEAD.zip",
    ] {
        for target in [HF_CDN, HF_LFS] {
            let log = request_log();
            let hook_log = Arc::clone(&log);
            let location = target.to_owned();
            let _response = install_scheduled_response_hook(move |url, sends_token| {
                hook_log.lock().unwrap().push((url.to_owned(), sends_token));
                if url == origin {
                    Ok(redirect_to(&location))
                } else {
                    Ok(response(200, "unexpected HF fetch"))
                }
            });
            let time = fake_time();
            let _context = install_scheduled_context(fake_context(TOKEN, 10, &time));

            let error = fetch_text(origin).expect_err("non-HF origin must stay same-host");
            assert!(error.contains("refusing a redirect"), "{error}");
            assert!(!error.contains(TOKEN), "{error}");
            let seen = log.lock().unwrap().clone();
            assert_eq!(seen.len(), 1, "{origin} -> {target}: {seen:?}");
            assert_eq!(seen[0].0, origin);
            assert_eq!(seen[0].1, origin.starts_with("https://api.github.com/"));
            assert!(scheduled_curl_config(target, TOKEN).is_empty());
        }
    }
}

#[test]
fn hf_redirects_stop_after_three_hops() {
    let second = "https://cdn-lfs.huggingface.co/hop-one";
    let third = "https://us.aws.cdn.hf.co/hop-two";
    let fourth = "https://cas-bridge.xethub.hf.co/hop-three";
    let mut responses = ResponseMap::new();
    responses.insert(HF_ORIGIN.to_owned(), redirect_to(second));
    responses.insert(second.to_owned(), redirect_to(third));
    responses.insert(third.to_owned(), redirect_to(fourth));
    responses.insert(fourth.to_owned(), redirect_to(HF_LFS));
    let log = request_log();
    let _response =
        install_scheduled_response_hook(scheduled_transport(responses, Arc::clone(&log)));
    let time = fake_time();
    let _context = install_scheduled_context(fake_context(TOKEN, 10, &time));

    let error = fetch_text(HF_ORIGIN).expect_err("fourth redirect must fail");
    assert!(error.contains("more than 3 redirects"), "{error}");
    assert!(!error.contains(TOKEN), "{error}");
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen.len(), 4, "{seen:?}");
    assert!(seen.iter().all(|(_, sends_token)| !sends_token));
    assert_eq!(request_counts(), (4, 4, 0));
}
