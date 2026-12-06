use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::scheduled::ScheduledQuery;
use crate::scheduled_fetch::{ScheduledContext, ScheduledResponse};
use crate::search::{github_repositories_query_url, hf_datasets_query_url};

use super::support::{offline_fetch_bodies, APACHE_HEADER};

pub(super) const RETRIEVED: &str = "2026-12-05T00:00:00Z";
pub(super) const CONFLICT_DATASET: &str = "recorded/so101";
pub(super) const MISSING_DATASET: &str = "recorded/so101-missing-info";
pub(super) const SHARED_DATASET: &str = "recorded/so101-shared";
pub(super) const SEARCH_MODEL: &str = "recorded/so101-model";
pub(super) const SEARCH_ASSET: &str = "recorded/so101-urdf";
pub(super) const UNSUPPORTED_REPO: &str = "recorded/so101-notes";
pub(super) const SHARED_REPO: &str = "recorded/so101-shared-repo";
pub(super) const PINNED_DUPLICATE: &str = "lerobot/svla_so101_pickplace";

pub(super) const DATASET_SHA_FOR_TESTS: &str = DATASET_SHA;
const DATASET_SHA: &str = "6666666666666666666666666666666666666666";
const MODEL_SHA: &str = "7777777777777777777777777777777777777777";
const REPO_SHA: &str = "8888888888888888888888888888888888888888";
const CARD: &str = "---\nlicense: apache-2.0\n---\n# Recorded dataset\n";

pub(super) type ResponseMap = BTreeMap<String, ScheduledResponse>;
pub(super) type RequestLog = Rc<RefCell<Vec<(String, bool)>>>;

#[derive(Debug)]
pub(super) struct FakeTime {
    pub(super) now: u64,
    pub(super) sleeps: Vec<u64>,
}

pub(super) type SharedTime = Rc<RefCell<FakeTime>>;

pub(super) fn fake_time() -> SharedTime {
    Rc::new(RefCell::new(FakeTime {
        now: 1_800_000_000,
        sleeps: Vec::new(),
    }))
}

pub(super) fn fake_context(
    token: &str,
    request_budget: usize,
    time: &SharedTime,
) -> ScheduledContext {
    let clock = Rc::clone(time);
    let sleeper = Rc::clone(time);
    ScheduledContext::for_test(
        token,
        request_budget,
        RETRIEVED,
        move || clock.borrow().now,
        move |seconds| {
            let mut time = sleeper.borrow_mut();
            time.now += seconds;
            time.sleeps.push(seconds);
        },
    )
}

pub(super) fn response(status: u16, body: impl Into<String>) -> ScheduledResponse {
    ScheduledResponse {
        status,
        headers: Vec::new(),
        body: body.into(),
    }
}

fn with_headers(mut response: ScheduledResponse, headers: &[(&str, &str)]) -> ScheduledResponse {
    response.headers = headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    response
}

fn serve(map: &mut ResponseMap, url: String, body: String) {
    map.insert(url, response(200, body));
}

fn base_responses() -> ResponseMap {
    offline_fetch_bodies()
        .into_iter()
        .map(|(url, body)| (url, response(200, body)))
        .collect()
}

fn listing(ids: &[&str]) -> String {
    let entries = ids
        .iter()
        .map(|id| format!(r#"{{"id":"{id}","private":false,"gated":false}}"#))
        .collect::<Vec<_>>();
    format!("[{}]", entries.join(","))
}

fn github_listing(ids: &[&str]) -> String {
    let entries = ids
        .iter()
        .map(|id| format!(r#"{{"full_name":"{id}"}}"#))
        .collect::<Vec<_>>();
    format!(r#"{{"items":[{}]}}"#, entries.join(","))
}

fn serve_dataset_listing(map: &mut ResponseMap, query: &ScheduledQuery, ids: &[&str], next: bool) {
    let url = hf_datasets_query_url(&query.query, query.limit);
    let mut response = response(200, listing(ids));
    if next {
        response = with_headers(
            response,
            &[(
                "link",
                "<https://huggingface.co/api/datasets?search=so101&page=2>; rel=\"next\"",
            )],
        );
    }
    map.insert(url, response);
}

fn serve_model_listing(map: &mut ResponseMap, query: &ScheduledQuery, ids: &[&str]) {
    let url = format!(
        "https://huggingface.co/api/models?search={}&limit={}&sort=downloads&direction=-1",
        crate::search::encode_query(&query.query),
        query.limit
    );
    serve(map, url, listing(ids));
}

fn serve_github_listing(map: &mut ResponseMap, query: &ScheduledQuery, ids: &[&str]) {
    serve(
        map,
        github_repositories_query_url(&query.query, query.limit),
        github_listing(ids),
    );
}

fn serve_dataset(map: &mut ResponseMap, id: &str, info: Option<&str>) {
    serve(
        map,
        format!("https://huggingface.co/api/datasets/{id}"),
        format!(r#"{{"sha":"{DATASET_SHA}"}}"#),
    );
    serve(
        map,
        format!("https://huggingface.co/datasets/{id}/resolve/{DATASET_SHA}/README.md"),
        CARD.to_owned(),
    );
    map.insert(
        format!("https://huggingface.co/datasets/{id}/resolve/{DATASET_SHA}/meta/info.json"),
        response(200, info.unwrap_or("{}")),
    );
}

fn serve_missing_info_dataset(map: &mut ResponseMap, id: &str) {
    serve_dataset(map, id, None);
    map.insert(
        format!("https://huggingface.co/datasets/{id}/resolve/{DATASET_SHA}/meta/info.json"),
        response(404, "missing"),
    );
}

fn serve_model(map: &mut ResponseMap, id: &str, card: &str) {
    serve(
        map,
        format!("https://huggingface.co/api/models/{id}"),
        format!(r#"{{"sha":"{MODEL_SHA}"}}"#),
    );
    serve(
        map,
        format!("https://huggingface.co/{id}/resolve/{MODEL_SHA}/README.md"),
        card.to_owned(),
    );
}

fn serve_repository(map: &mut ResponseMap, id: &str, format: Option<&str>) {
    serve(
        map,
        format!("https://api.github.com/repos/{id}/commits/HEAD"),
        format!(r#"{{"sha":"{REPO_SHA}"}}"#),
    );
    let readme = match format {
        Some(format) => format!("{format} model for SO-101.\n"),
        None => "Build notes for SO-101.\n".to_owned(),
    };
    serve(
        map,
        format!("https://raw.githubusercontent.com/{id}/{REPO_SHA}/README.md"),
        readme,
    );
    serve(
        map,
        format!("https://raw.githubusercontent.com/{id}/{REPO_SHA}/LICENSE"),
        APACHE_HEADER.to_owned(),
    );
}

fn query(query: &str, limit: usize) -> ScheduledQuery {
    ScheduledQuery {
        query: query.to_owned(),
        limit,
    }
}

// Every listing is at its committed cap, all 55 + 15 + 16 search ids are
// distinct and disjoint from the pinned six, and every optional file succeeds.
pub(super) fn full_cap_scheduled_responses() -> ResponseMap {
    let mut map = base_responses();
    for (text, limit, prefix) in [
        ("so101", 40, "scheduled-so101/dataset"),
        ("so100", 15, "scheduled-so100/dataset"),
    ] {
        let query = query(text, limit);
        let ids = (0..limit)
            .map(|index| format!("{prefix}-{index:02}"))
            .collect::<Vec<_>>();
        let refs = ids.iter().map(String::as_str).collect::<Vec<_>>();
        serve_dataset_listing(&mut map, &query, &refs, false);
        for id in ids {
            serve_dataset(&mut map, &id, Some("{}"));
        }
    }

    let model_query = query("so101", 15);
    let models = (0..15)
        .map(|index| format!("scheduled-models/model-{index:02}"))
        .collect::<Vec<_>>();
    let refs = models.iter().map(String::as_str).collect::<Vec<_>>();
    serve_model_listing(&mut map, &model_query, &refs);
    for id in models {
        serve_model(&mut map, &id, "---\nlicense: apache-2.0\n---\n# Model\n");
    }

    for (text, prefix, format) in [
        (
            "so101 urdf in:name,description,readme",
            "scheduled-urdf/asset",
            "URDF",
        ),
        (
            "so101 mjcf in:name,description,readme",
            "scheduled-mjcf/asset",
            "MJCF",
        ),
    ] {
        let query = query(text, 8);
        let repos = (0..8)
            .map(|index| format!("{prefix}-{index:02}"))
            .collect::<Vec<_>>();
        let refs = repos.iter().map(String::as_str).collect::<Vec<_>>();
        serve_github_listing(&mut map, &query, &refs);
        for id in repos {
            serve_repository(&mut map, &id, Some(format));
        }
    }
    map
}

// The small byte-stable recording adds one explicitly SO-101-named
// so100_follower
// conflict, one missing-info skip, one model derivation, two search assets,
// one unsupported repository, both duplicate forms, and one truncated listing.
pub(super) fn recorded_scheduled_responses() -> ResponseMap {
    let mut map = base_responses();
    serve_dataset_listing(
        &mut map,
        &query("so101", 40),
        &[
            PINNED_DUPLICATE,
            CONFLICT_DATASET,
            MISSING_DATASET,
            SHARED_DATASET,
        ],
        true,
    );
    serve_dataset_listing(&mut map, &query("so100", 15), &[SHARED_DATASET], false);
    serve_dataset(
        &mut map,
        CONFLICT_DATASET,
        Some(r#"{"robot_type":"so100_follower"}"#),
    );
    serve_missing_info_dataset(&mut map, MISSING_DATASET);
    serve_dataset(&mut map, SHARED_DATASET, Some("{}"));

    serve_model_listing(&mut map, &query("so101", 15), &[SEARCH_MODEL]);
    serve_model(
        &mut map,
        SEARCH_MODEL,
        &format!("---\nlicense: apache-2.0\ndatasets:\n  - {CONFLICT_DATASET}\n---\n# Model\n"),
    );

    serve_github_listing(
        &mut map,
        &query("so101 urdf in:name,description,readme", 8),
        &[SEARCH_ASSET, UNSUPPORTED_REPO, SHARED_REPO],
    );
    serve_github_listing(
        &mut map,
        &query("so101 mjcf in:name,description,readme", 8),
        &[SHARED_REPO],
    );
    serve_repository(&mut map, SEARCH_ASSET, Some("URDF"));
    serve_repository(&mut map, UNSUPPORTED_REPO, None);
    serve_repository(&mut map, SHARED_REPO, Some("MJCF"));
    map
}

pub(super) fn scheduled_transport(
    responses: ResponseMap,
    log: RequestLog,
) -> impl Fn(&str, bool) -> Result<ScheduledResponse, String> {
    move |url, sends_token| {
        log.borrow_mut().push((url.to_owned(), sends_token));
        responses.get(url).cloned().ok_or_else(|| {
            format!("error: the scheduled offline transport has no response for '{url}'")
        })
    }
}
