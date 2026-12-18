use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::parquet::{write_table, Table, TableRow};
use crate::scheduled::ScheduledQuery;
use crate::scheduled_fetch::{ScheduledContext, ScheduledResponse, SourceBudgets};
use crate::search::{github_repositories_query_url, hf_datasets_query_url};

use super::support::{
    github_readme_api_url, github_readme_json, offline_fetch_bodies, APACHE_HEADER,
};

pub(super) const RETRIEVED: &str = "2026-12-05T00:00:00Z";
pub(super) const CONFLICT_DATASET: &str = "recorded/so101";
pub(super) const MISSING_DATASET: &str = "recorded/so101-missing-info";
pub(super) const SHARED_DATASET: &str = "recorded/so101-shared";
pub(super) const ALOHA_DATASET: &str = "recorded/aloha-sim-insertion";
pub(super) const UNKNOWN_ROBOT_DATASET: &str = "recorded/custom-bot-pick";
pub(super) const SEARCH_MODEL: &str = "recorded/so101-model";
pub(super) const ALOHA_MODEL: &str = "recorded/lerobot-act-aloha";
pub(super) const SEARCH_ASSET: &str = "recorded/so101-urdf";
pub(super) const UNSUPPORTED_REPO: &str = "recorded/so101-notes";
pub(super) const SHARED_REPO: &str = "recorded/so101-shared-repo";
pub(super) const MENAGERIE_ALOHA: &str = "aloha";
pub(super) const MENAGERIE_PANDA_CONFLICT: &str = "franka_emika_panda";
pub(super) const MENAGERIE_UNKNOWN: &str = "unknown_quadruped";
pub(super) const PINNED_DUPLICATE: &str = "lerobot/svla_so101_pickplace";

pub(super) const DATASET_SHA_FOR_TESTS: &str = DATASET_SHA;
const DATASET_SHA: &str = "6666666666666666666666666666666666666666";
const MODEL_SHA: &str = "7777777777777777777777777777777777777777";
const REPO_SHA: &str = "8888888888888888888888888888888888888888";
const MENAGERIE_SHA: &str = "9999999999999999999999999999999999999999";
const CARD: &str = "---\nlicense: apache-2.0\n---\n# Recorded dataset\n";

pub(super) type ResponseMap = BTreeMap<String, ScheduledResponse>;
pub(super) type RequestLog = Arc<Mutex<Vec<(String, bool)>>>;

#[derive(Debug)]
pub(super) struct FakeTime {
    pub(super) now: u64,
    pub(super) sleeps: Vec<u64>,
}

pub(super) type SharedTime = Arc<Mutex<FakeTime>>;

pub(super) fn fake_time() -> SharedTime {
    Arc::new(Mutex::new(FakeTime {
        now: 1_800_000_000,
        sleeps: Vec::new(),
    }))
}

pub(super) fn fake_context(
    token: &str,
    request_budget: usize,
    time: &SharedTime,
) -> ScheduledContext {
    let clock = Arc::clone(time);
    let sleeper = Arc::clone(time);
    ScheduledContext::for_test(
        token,
        request_budget,
        RETRIEVED,
        move || clock.lock().unwrap().now,
        move |seconds| {
            let mut time = sleeper.lock().unwrap();
            time.now += seconds;
            time.sleeps.push(seconds);
        },
    )
}

pub(super) fn fake_context_with_source_caps(
    token: &str,
    request_budget: usize,
    source_budgets: SourceBudgets,
    time: &SharedTime,
) -> ScheduledContext {
    let clock = Arc::clone(time);
    let sleeper = Arc::clone(time);
    ScheduledContext::for_test_with_source_caps(
        token,
        request_budget,
        source_budgets,
        RETRIEVED,
        move || clock.lock().unwrap().now,
        move |seconds| {
            let mut time = sleeper.lock().unwrap();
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
        raw_bytes: None,
    }
}

pub(super) fn bytes_response(status: u16, bytes: Vec<u8>) -> ScheduledResponse {
    ScheduledResponse {
        status,
        headers: Vec::new(),
        body: String::new(),
        raw_bytes: Some(bytes),
    }
}

static NEXT_TASKS_TEMP: AtomicUsize = AtomicUsize::new(0);

pub(super) fn sample_tasks_parquet_bytes(tasks: &[&str]) -> Vec<u8> {
    let rows: Vec<TableRow> = tasks
        .iter()
        .map(|task| vec![("task".to_owned(), Some((*task).to_owned()))])
        .collect();
    let table = Table::from_rows_with_columns(&rows, &["task"]);
    let serial = NEXT_TASKS_TEMP.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "priora-test-tasks-{}-{serial}.parquet",
        std::process::id(),
    ));
    write_table(path.to_str().expect("utf8 path"), &table).expect("write tasks parquet");
    let bytes = fs::read(&path).expect("read tasks parquet");
    let _ = fs::remove_file(&path);
    bytes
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

pub(super) fn base_responses() -> ResponseMap {
    offline_fetch_bodies()
        .into_iter()
        .map(|(url, body)| (url, response(200, body)))
        .collect()
}

pub(super) fn listing(ids: &[&str]) -> String {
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

fn menagerie_contents_listing(dirs: &[&str]) -> String {
    let entries = dirs
        .iter()
        .map(|dir| format!(r#"{{"name":"{dir}","type":"dir"}}"#))
        .collect::<Vec<_>>();
    format!("[{}]", entries.join(","))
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

pub(super) fn serve_dataset(
    map: &mut ResponseMap,
    id: &str,
    info: Option<&str>,
    tasks: Option<Vec<u8>>,
) {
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
    let tasks_url =
        format!("https://huggingface.co/datasets/{id}/resolve/{DATASET_SHA}/meta/tasks.parquet");
    match tasks {
        Some(bytes) => {
            map.insert(tasks_url, bytes_response(200, bytes));
        }
        None => {
            map.insert(tasks_url, response(404, "missing"));
        }
    }
}

fn serve_missing_info_dataset(map: &mut ResponseMap, id: &str) {
    serve_dataset(map, id, None, None);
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
        github_readme_api_url(id, REPO_SHA),
        github_readme_json("README.md", &readme),
    );
    serve(
        map,
        format!("https://raw.githubusercontent.com/{id}/{REPO_SHA}/LICENSE"),
        APACHE_HEADER.to_owned(),
    );
}

pub(super) fn serve_menagerie_root(map: &mut ResponseMap, dirs: &[&str]) {
    serve(
        map,
        "https://api.github.com/repos/google-deepmind/mujoco_menagerie/commits/HEAD".to_owned(),
        format!(r#"{{"sha":"{MENAGERIE_SHA}"}}"#),
    );
    serve(
        map,
        "https://api.github.com/repos/google-deepmind/mujoco_menagerie/contents".to_owned(),
        menagerie_contents_listing(dirs),
    );
}

fn serve_menagerie_asset(map: &mut ResponseMap, dir: &str, readme: &str, license: Option<&str>) {
    serve(
        map,
        format!(
            "https://raw.githubusercontent.com/google-deepmind/mujoco_menagerie/{MENAGERIE_SHA}/{dir}/README.md"
        ),
        readme.to_owned(),
    );
    let license_url = format!(
        "https://raw.githubusercontent.com/google-deepmind/mujoco_menagerie/{MENAGERIE_SHA}/{dir}/LICENSE"
    );
    match license {
        Some(text) => serve(map, license_url, text.to_owned()),
        None => {
            map.insert(license_url, response(404, "missing"));
        }
    }
}

fn query(query: &str, limit: usize) -> ScheduledQuery {
    ScheduledQuery {
        query: query.to_owned(),
        limit,
    }
}

// Every listing is at its committed cap, all 135 + 55 + 16 + 30 search ids are
// distinct and disjoint from the pinned six, and every optional file succeeds.
pub(super) fn full_cap_scheduled_responses() -> ResponseMap {
    let mut map = base_responses();
    let sample_tasks = sample_tasks_parquet_bytes(&["Pick up the red cube"]);
    for (text, limit, prefix) in [
        ("so101", 40, "scheduled-so101/dataset"),
        ("so100", 15, "scheduled-so100/dataset"),
        ("lerobot", 80, "scheduled-lerobot/dataset"),
    ] {
        let query = query(text, limit);
        let ids = (0..limit)
            .map(|index| format!("{prefix}-{index:02}"))
            .collect::<Vec<_>>();
        let refs = ids.iter().map(String::as_str).collect::<Vec<_>>();
        serve_dataset_listing(&mut map, &query, &refs, false);
        for id in ids {
            serve_dataset(&mut map, &id, Some("{}"), Some(sample_tasks.clone()));
        }
    }

    for (text, limit, prefix) in [
        ("so101", 15, "scheduled-models/so101-model"),
        ("lerobot", 40, "scheduled-models/lerobot-model"),
    ] {
        let model_query = query(text, limit);
        let models = (0..limit)
            .map(|index| format!("{prefix}-{index:02}"))
            .collect::<Vec<_>>();
        let refs = models.iter().map(String::as_str).collect::<Vec<_>>();
        serve_model_listing(&mut map, &model_query, &refs);
        for id in models {
            serve_model(&mut map, &id, "---\nlicense: apache-2.0\n---\n# Model\n");
        }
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

    let menagerie_dirs = (0..30)
        .map(|index| format!("menagerie_aloha_{index:02}"))
        .collect::<Vec<_>>();
    let menagerie_refs = menagerie_dirs
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    serve_menagerie_root(&mut map, &menagerie_refs);
    for dir in menagerie_dirs {
        serve_menagerie_asset(
            &mut map,
            &dir,
            "# ALOHA Description (MJCF)\nMJCF description for ALOHA.\n",
            Some(APACHE_HEADER),
        );
    }
    map
}

// Small byte-stable recording covering SO-100/SO-101 plus widened LeRobot and
// MuJoCo Menagerie sources, #193 experiment fields and tasks.parquet, unconfirmed
// robot_type skips, unresolved Menagerie conflicts, and source attribution.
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
    serve_dataset_listing(
        &mut map,
        &query("lerobot", 80),
        &[ALOHA_DATASET, UNKNOWN_ROBOT_DATASET, SHARED_DATASET],
        false,
    );
    serve_dataset(
        &mut map,
        CONFLICT_DATASET,
        Some(r#"{"robot_type":"so100_follower"}"#),
        None,
    );
    serve_missing_info_dataset(&mut map, MISSING_DATASET);
    serve_dataset(&mut map, SHARED_DATASET, Some("{}"), None);
    serve_dataset(
        &mut map,
        ALOHA_DATASET,
        Some(
            r#"{"codebase_version":"v3.0","robot_type":"aloha","total_episodes":50,"total_tasks":2}"#,
        ),
        Some(sample_tasks_parquet_bytes(&[
            "Insert peg into socket",
            "Transfer cube between arms",
        ])),
    );
    serve_dataset(
        &mut map,
        UNKNOWN_ROBOT_DATASET,
        Some(
            r#"{"codebase_version":"v3.0","robot_type":"unknown_custom_arm_v9","total_episodes":12,"total_tasks":1}"#,
        ),
        None,
    );

    serve_model_listing(&mut map, &query("so101", 15), &[SEARCH_MODEL]);
    serve_model_listing(&mut map, &query("lerobot", 40), &[ALOHA_MODEL]);
    serve_model(
        &mut map,
        SEARCH_MODEL,
        &format!("---\nlicense: apache-2.0\ndatasets:\n  - {CONFLICT_DATASET}\n---\n# Model\n"),
    );
    serve_model(
        &mut map,
        ALOHA_MODEL,
        &format!("---\nlicense: mit\ndatasets:\n  - {ALOHA_DATASET}\n---\n# ALOHA ACT Model\n"),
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

    serve_menagerie_root(
        &mut map,
        &[
            ".github",
            "robotstudio_so101",
            MENAGERIE_ALOHA,
            MENAGERIE_PANDA_CONFLICT,
            MENAGERIE_UNKNOWN,
        ],
    );
    serve_menagerie_asset(
        &mut map,
        MENAGERIE_ALOHA,
        "# ALOHA Description (MJCF)\n\nThis package contains a simplified ALOHA robot description (MJCF).\n",
        Some(APACHE_HEADER),
    );
    serve_menagerie_asset(
        &mut map,
        MENAGERIE_PANDA_CONFLICT,
        concat!(
            "# Franka Emika Panda Description (MJCF)\n\n",
            "## Overview\n\n",
            "This package contains a Franka Emika Panda description derived from ",
            "[panda.xml](https://github.com/frankaemika/franka_ros/blob/1111111111111111111111111111111111111111/panda.xml).\n\n",
            "## URDF -> MJCF derivation steps\n\n",
            "1. Converted from commit SHA 2222222222222222222222222222222222222222\n",
            "2. Updated from commit SHA 3333333333333333333333333333333333333333\n",
        ),
        Some(APACHE_HEADER),
    );
    serve_menagerie_asset(
        &mut map,
        MENAGERIE_UNKNOWN,
        "# Mystery Quadruped Description (MJCF)\n\nThis package contains a Mystery Quadruped description (MJCF).\n",
        Some(APACHE_HEADER),
    );
    map
}

pub(super) fn scheduled_transport(
    responses: ResponseMap,
    log: RequestLog,
) -> impl Fn(&str, bool) -> Result<ScheduledResponse, String> + Send + Sync {
    move |url, sends_token| {
        log.lock().unwrap().push((url.to_owned(), sends_token));
        responses.get(url).cloned().ok_or_else(|| {
            format!("error: the scheduled offline transport has no response for '{url}'")
        })
    }
}
