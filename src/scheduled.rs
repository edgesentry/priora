use std::collections::BTreeSet;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::attribution::write_attribution_file;
use crate::embedded::{guard_output_not_committed_fixtures, SEARCH_SO101_SCHEDULED_JSON};
use crate::json::{obj, string_value, text, Json, Parser};
use crate::live::{
    fetch_bytes, fetch_text, pinned_pins, pins_manifest, response_sha, write_pin, write_pin_bytes,
    TempDirGuard, PINNED_REPOSITORY_IDS,
};
use crate::parquet::{conflicts_table, edges_table, nodes_table, table_rows, write_table};
use crate::rebuild::rebuild_scheduled_document;
use crate::robot_profile::{profile_by_id, profile_for_robot_type, ROBOT_PROFILES};
use crate::scheduled_fetch::{
    is_oversized_error, is_timeout_error, is_transient_transport_error, record_timeout_skip,
    record_transient_transport_skip, record_unavailable_item_skip, scheduled_context_failure,
    scheduled_fetch_item_text, scheduled_redact_error, scheduled_retrieved_at,
    unavailable_hf_item_status, unavailable_hf_metadata_status,
};
use crate::scheduled_pages::fetch_listing_pages;
use crate::scheduled_parallel::scheduled_try_for_each_window;
use crate::search::{
    asset_admission, ensure_unique_ids, fetch_repository, github_repositories_query_url,
    github_repository_entries, hf_dataset_entries, hf_datasets_query_url, repo_pins,
    safe_repository_id, Admission, FetchOutcome,
};
use crate::skipped::{dataset_skip, write_skipped_table, SkipReason, SkippedCandidate};

// Query-count and item-sum ceilings of searches/so101-scheduled.json. These
// are independent of the client's 10-dataset and 3-repository ceilings.
pub(crate) const SCHEDULED_HF_DATASET_SEARCHES: usize = 3;
pub(crate) const SCHEDULED_HF_MODEL_SEARCHES: usize = 2;
pub(crate) const SCHEDULED_GITHUB_SEARCHES: usize = 2;
pub(crate) const SCHEDULED_HF_DATASETS_CEILING: usize = 40 + 15 + 80;
pub(crate) const SCHEDULED_HF_MODELS_CEILING: usize = 15 + 40;
pub(crate) const SCHEDULED_GITHUB_REPOSITORIES_CEILING: usize = 8 + 8;
pub(crate) const SCHEDULED_MENAGERIE_ASSETS_CEILING: usize = 30;
pub(crate) const SCHEDULED_FETCH_CONCURRENCY: usize = 8;
pub(crate) const SCHEDULED_FETCH_WINDOW_SIZE: usize = 256;
pub(crate) const SCHEDULED_TIMEOUT_MAX_RETRIES: usize = 2;
pub(crate) const SCHEDULED_MAX_TIMEOUT_SKIPS: usize = 25;
pub(crate) const SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS: usize = 25;
pub(crate) const SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS: usize = 100;
const PINNED_MENAGERIE_ASSET: &str = "robotstudio_so101";

// Worst-case transport arithmetic, including the same pinned-six overhead as
// live-search. Raw file requests are deliberately not GitHub REST requests.
pub(crate) const SCHEDULED_MENAGERIE_REST_REQUESTS: usize = 2;
pub(crate) const SCHEDULED_MENAGERIE_RAW_REQUESTS: usize = 2 * SCHEDULED_MENAGERIE_ASSETS_CEILING;
pub(crate) const SCHEDULED_GITHUB_REST_REQUESTS: usize = 2
    + SCHEDULED_GITHUB_SEARCHES
    + SCHEDULED_GITHUB_REPOSITORIES_CEILING
    + SCHEDULED_MENAGERIE_REST_REQUESTS;
pub(crate) const SCHEDULED_HF_API_REQUESTS: usize = 4
    + SCHEDULED_HF_DATASET_SEARCHES
    + SCHEDULED_HF_MODEL_SEARCHES
    + SCHEDULED_HF_DATASETS_CEILING
    + SCHEDULED_HF_MODELS_CEILING;
// Each scheduled dataset fetches README.md, meta/info.json, and optional meta/tasks.parquet.
pub(crate) const SCHEDULED_HF_RESOLVER_REQUESTS: usize =
    7 + 3 * SCHEDULED_HF_DATASETS_CEILING + SCHEDULED_HF_MODELS_CEILING;
pub(crate) const SCHEDULED_RAW_REQUESTS: usize =
    3 + 2 * SCHEDULED_GITHUB_REPOSITORIES_CEILING + SCHEDULED_MENAGERIE_RAW_REQUESTS;

/// Per-source nominal request counts for a full-cap scheduled run.
pub const SCHEDULED_HF_NOMINAL_REQUESTS: usize =
    SCHEDULED_HF_API_REQUESTS + SCHEDULED_HF_RESOLVER_REQUESTS;
pub const SCHEDULED_GITHUB_NOMINAL_REQUESTS: usize =
    (2 + SCHEDULED_GITHUB_SEARCHES + SCHEDULED_GITHUB_REPOSITORIES_CEILING)
        + (3 + 2 * SCHEDULED_GITHUB_REPOSITORIES_CEILING);
pub const SCHEDULED_MENAGERIE_NOMINAL_REQUESTS: usize =
    SCHEDULED_MENAGERIE_REST_REQUESTS + SCHEDULED_MENAGERIE_RAW_REQUESTS;

pub const SCHEDULED_NOMINAL_HTTP_REQUESTS: usize = SCHEDULED_GITHUB_REST_REQUESTS
    + SCHEDULED_HF_API_REQUESTS
    + SCHEDULED_HF_RESOLVER_REQUESTS
    + SCHEDULED_RAW_REQUESTS;

// Per-source headroom for same-host HTTP redirects and transient/rate-limit retries.
pub(crate) const SCHEDULED_HF_HEADROOM: usize = 114;
pub(crate) const SCHEDULED_GITHUB_HEADROOM: usize = 25;
pub(crate) const SCHEDULED_MENAGERIE_HEADROOM: usize = 28;
pub(crate) const SCHEDULED_HTTP_HEADROOM: usize =
    SCHEDULED_HF_HEADROOM + SCHEDULED_GITHUB_HEADROOM + SCHEDULED_MENAGERIE_HEADROOM;

/// Named per-source request caps for the scheduled search definition.
pub const SCHEDULED_HF_REQUEST_CAP: usize = SCHEDULED_HF_NOMINAL_REQUESTS + SCHEDULED_HF_HEADROOM;
pub const SCHEDULED_GITHUB_REQUEST_CAP: usize =
    SCHEDULED_GITHUB_NOMINAL_REQUESTS + SCHEDULED_GITHUB_HEADROOM;
pub const SCHEDULED_MENAGERIE_REQUEST_CAP: usize =
    SCHEDULED_MENAGERIE_NOMINAL_REQUESTS + SCHEDULED_MENAGERIE_HEADROOM;

pub const SCHEDULED_HTTP_REQUESTS: usize =
    SCHEDULED_NOMINAL_HTTP_REQUESTS + SCHEDULED_HTTP_HEADROOM;
/// Named total request cap for the scheduled search definition (`searches/so101-scheduled.json`).
pub const SCHEDULED_REQUEST_CAP: usize = SCHEDULED_HTTP_REQUESTS;

// Fifteen minutes is a policy ceiling for rate-limit waits, not a measured
// runtime target. The token variable is required; there is no anonymous mode.
pub(crate) const SCHEDULED_WALL_CLOCK_BUDGET: u64 = 15 * 60;
pub(crate) const SCHEDULED_TOKEN_ENV: &str = "PRIORA_GITHUB_TOKEN";

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

pub(crate) use crate::scheduled_definition::{
    load_scheduled_definition, ScheduledDefinition, ScheduledMenagerie, ScheduledQuery,
};

pub(crate) fn load_committed_scheduled() -> Result<ScheduledDefinition, String> {
    load_scheduled_definition(SEARCH_SO101_SCHEDULED_JSON, "searches/so101-scheduled.json")
}

fn record_outcome(
    outcome: FetchOutcome,
    pins_dir: &str,
    entries: &mut Vec<Json>,
    notes: &mut Vec<SkippedCandidate>,
) -> Result<(), String> {
    match outcome {
        FetchOutcome::Node { entry, pins } => {
            for (relative, contents) in pins {
                write_pin(pins_dir, &relative, &contents)?;
            }
            entries.push(entry);
        }
        FetchOutcome::Note(note) => notes.push(note),
    }
    Ok(())
}

fn record_truncation(
    notes: &mut Vec<SkippedCandidate>,
    id: String,
    url: &str,
    truncated: bool,
) -> Result<(), String> {
    if truncated {
        notes.push(SkippedCandidate::new(id, url, SkipReason::SearchTruncated)?);
    }
    Ok(())
}

#[derive(Default)]
struct ScheduledItemOutcome {
    entry: Option<Json>,
    notes: Vec<SkippedCandidate>,
    text_pins: Vec<(String, String)>,
    byte_pins: Vec<(String, Vec<u8>)>,
    robot_ids: Vec<&'static str>,
}

impl ScheduledItemOutcome {
    fn note(note: SkippedCandidate) -> Self {
        Self {
            notes: vec![note],
            ..Self::default()
        }
    }
}

fn retryable_transport_error(error: &str) -> bool {
    is_timeout_error(error) || is_transient_transport_error(error)
}

fn transport_item_outcome(
    id: &str,
    url: &str,
    error: &str,
) -> Result<ScheduledItemOutcome, String> {
    let reason = if is_timeout_error(error) {
        record_timeout_skip(url)?;
        SkipReason::TimedOutRemoteRequest
    } else {
        record_transient_transport_skip(url)?;
        SkipReason::TransientTransportError
    };
    Ok(ScheduledItemOutcome::note(SkippedCandidate::new(
        id, url, reason,
    )?))
}

fn unavailable_item_outcome(id: &str, url: &str) -> Result<ScheduledItemOutcome, String> {
    record_unavailable_item_skip(url)?;
    Ok(ScheduledItemOutcome::note(SkippedCandidate::new(
        id,
        url,
        SkipReason::UnavailableRemoteItem,
    )?))
}

fn optional_metadata<T>(result: Result<T, String>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.contains("HTTP status 404") => Ok(None),
        Err(error) => Err(error),
    }
}

fn record_item_outcome(
    outcome: ScheduledItemOutcome,
    pins_dir: &str,
    referenced_robots: &mut BTreeSet<&'static str>,
    entries: &mut Vec<Json>,
    notes: &mut Vec<SkippedCandidate>,
) -> Result<(), String> {
    if let Some(error) = scheduled_context_failure() {
        return Err(error);
    }
    notes.extend(outcome.notes);
    referenced_robots.extend(outcome.robot_ids);
    for (relative, contents) in outcome.text_pins {
        write_pin(pins_dir, &relative, &contents)?;
    }
    for (relative, contents) in outcome.byte_pins {
        write_pin_bytes(pins_dir, &relative, &contents)?;
    }
    if let Some(entry) = outcome.entry {
        entries.push(entry);
    }
    Ok(())
}

fn dataset_robot_profile(info_raw: &str) -> Option<&'static str> {
    let info = Parser::new(info_raw).parse().ok()?;
    let robot_type = info.get("robot_type").and_then(Json::as_str)?;
    profile_for_robot_type(robot_type).map(|profile| profile.id)
}

fn record_readme_robot_profiles(readme: &str, referenced_robots: &mut BTreeSet<&'static str>) {
    for profile in ROBOT_PROFILES {
        if profile.names_text(readme) {
            referenced_robots.insert(profile.id);
        }
    }
}

fn dataset_outcome(repo: &str, retrieved_at: &str) -> Result<ScheduledItemOutcome, String> {
    let api_url = format!("https://huggingface.co/api/datasets/{repo}");
    let api_body = match scheduled_fetch_item_text(&api_url) {
        Err(error) if retryable_transport_error(&error) => {
            return transport_item_outcome(repo, &api_url, &error);
        }
        Err(error) if is_oversized_error(&error) => {
            return Ok(ScheduledItemOutcome::note(SkippedCandidate::new(
                repo,
                &api_url,
                SkipReason::OversizedRemoteFile,
            )?));
        }
        Err(error) if unavailable_hf_item_status(&api_url, &error) => {
            return unavailable_item_outcome(repo, &api_url);
        }
        result => result?,
    };
    let sha = response_sha(&api_url, &api_body)?;
    let card_url = format!("https://huggingface.co/datasets/{repo}/resolve/{sha}/README.md");
    let card_result = scheduled_fetch_item_text(&card_url);
    let info_url = format!("https://huggingface.co/datasets/{repo}/resolve/{sha}/meta/info.json");
    let info_result = scheduled_fetch_item_text(&info_url);
    if let Some(error) = scheduled_context_failure() {
        return Err(error);
    }
    let unavailable_metadata_url = [(&card_result, &card_url), (&info_result, &info_url)]
        .into_iter()
        .find_map(|(result, url)| match result {
            Err(error) if unavailable_hf_metadata_status(url, error) => Some(url),
            _ => None,
        });
    if let Some(url) = unavailable_metadata_url {
        return unavailable_item_outcome(repo, url);
    }
    let transport_metadata_failure = [(&card_result, &card_url), (&info_result, &info_url)]
        .into_iter()
        .find_map(|(result, url)| match result {
            Err(error) if retryable_transport_error(error) => Some((url, error)),
            _ => None,
        });
    if let Some((url, error)) = transport_metadata_failure {
        return transport_item_outcome(repo, url, error);
    }
    let oversized_metadata_url = [(&card_result, &card_url), (&info_result, &info_url)]
        .into_iter()
        .find_map(|(result, url)| match result {
            Err(error) if is_oversized_error(error) => Some(url),
            _ => None,
        });
    if let Some(url) = oversized_metadata_url {
        return Ok(ScheduledItemOutcome::note(SkippedCandidate::new(
            repo,
            url,
            SkipReason::OversizedRemoteFile,
        )?));
    }
    let card = optional_metadata(card_result)?;
    let info = optional_metadata(info_result)?;
    let tasks_url =
        format!("https://huggingface.co/datasets/{repo}/resolve/{sha}/meta/tasks.parquet");
    let mut outcome = ScheduledItemOutcome::default();
    let tasks_result = fetch_bytes(&tasks_url);
    if let Some(error) = scheduled_context_failure() {
        return Err(error);
    }
    let tasks_bytes = match tasks_result {
        Err(error) if retryable_transport_error(&error) => {
            return transport_item_outcome(repo, &tasks_url, &error);
        }
        Err(error) if is_oversized_error(&error) => {
            outcome.notes.push(SkippedCandidate::new(
                format!("{repo}/meta/tasks.parquet"),
                &tasks_url,
                SkipReason::OversizedRemoteFile,
            )?);
            None
        }
        Err(error) if unavailable_hf_metadata_status(&tasks_url, &error) => {
            return unavailable_item_outcome(repo, &tasks_url);
        }
        result => optional_metadata(result)?,
    };

    if let Some(skip) = dataset_skip(repo, card.as_deref(), info.as_deref()) {
        return Ok(ScheduledItemOutcome::note(skip));
    }
    let (Some(card), Some(info)) = (card, info) else {
        unreachable!("dataset_skip covers every missing metadata combination")
    };
    if let Some(profile) = dataset_robot_profile(&info) {
        outcome.robot_ids.push(profile);
    }
    let card_pin = format!("search/hf/{repo}/README.md");
    let info_pin = format!("search/hf/{repo}/info.json");
    outcome.text_pins = vec![(card_pin.clone(), card), (info_pin.clone(), info)];
    let mut fields = vec![
        ("id", string_value(repo)),
        ("kind", string_value("Dataset")),
        ("label", string_value(&format!("{repo} dataset"))),
        (
            "source_url",
            string_value(&format!("https://huggingface.co/datasets/{repo}")),
        ),
        ("retrieved_at", string_value(retrieved_at)),
        (
            "info_json_url",
            string_value(&format!(
                "https://huggingface.co/datasets/{repo}/blob/{sha}/meta/info.json"
            )),
        ),
        ("card", string_value(&card_pin)),
        ("info_json", string_value(&info_pin)),
    ];
    if let Some(bytes) = tasks_bytes {
        let tasks_pin = format!("search/hf/{repo}/tasks.parquet");
        outcome.byte_pins.push((tasks_pin.clone(), bytes));
        fields.push(("tasks_parquet", string_value(&tasks_pin)));
        fields.push((
            "tasks_parquet_url",
            string_value(&format!(
                "https://huggingface.co/datasets/{repo}/blob/{sha}/meta/tasks.parquet"
            )),
        ));
    }
    outcome.entry = Some(obj(fields));
    Ok(outcome)
}

fn collect_datasets(
    pins_dir: &str,
    queries: &[ScheduledQuery],
    retrieved_at: &str,
    seen: &mut BTreeSet<String>,
    referenced_robots: &mut BTreeSet<&'static str>,
    entries: &mut Vec<Json>,
    notes: &mut Vec<SkippedCandidate>,
) -> Result<(), String> {
    for query in queries {
        let url = hf_datasets_query_url(&query.query, query.limit);
        let pages = fetch_listing_pages(&url, query.limit, hf_dataset_entries)?;
        record_truncation(
            notes,
            format!("huggingface/datasets?search={}", query.query),
            &url,
            pages.truncated,
        )?;
        let repos: Vec<_> = pages
            .entries
            .into_iter()
            .filter(|repo| seen.insert(repo.clone()))
            .collect();
        scheduled_try_for_each_window(
            &repos,
            |_, repo| dataset_outcome(repo, retrieved_at),
            |outcome| record_item_outcome(outcome, pins_dir, referenced_robots, entries, notes),
        )?;
    }
    Ok(())
}

fn model_outcome(
    id: &str,
    sha: &str,
    card: Option<String>,
    retrieved_at: &str,
) -> Result<ScheduledItemOutcome, String> {
    let Some(card) = card else {
        return Ok(ScheduledItemOutcome::note(SkippedCandidate::new(
            id,
            format!("https://huggingface.co/{id}"),
            SkipReason::MissingMetadataFile,
        )?));
    };
    let card_pin = format!("search/hf-models/{id}/README.md");
    let entry = obj(vec![
        ("id", string_value(id)),
        ("kind", string_value("Model")),
        ("label", string_value(&format!("{id} model"))),
        (
            "source_url",
            string_value(&format!("https://huggingface.co/{id}")),
        ),
        ("retrieved_at", string_value(retrieved_at)),
        ("card", string_value(&card_pin)),
        (
            "card_url",
            string_value(&format!("https://huggingface.co/{id}/blob/{sha}/README.md")),
        ),
    ]);
    Ok(ScheduledItemOutcome {
        entry: Some(entry),
        text_pins: vec![(card_pin, card)],
        ..ScheduledItemOutcome::default()
    })
}

fn collect_models(
    pins_dir: &str,
    queries: &[ScheduledQuery],
    retrieved_at: &str,
    seen: &mut BTreeSet<String>,
    referenced_robots: &mut BTreeSet<&'static str>,
    entries: &mut Vec<Json>,
    notes: &mut Vec<SkippedCandidate>,
) -> Result<(), String> {
    for query in queries {
        let url = format!(
            "https://huggingface.co/api/models?search={}&limit={}&sort=downloads&direction=-1",
            crate::search::encode_query(&query.query),
            query.limit
        );
        // Model listings carry the same id/private/gated fields as datasets.
        let pages = fetch_listing_pages(&url, query.limit, hf_dataset_entries)?;
        record_truncation(
            notes,
            format!("huggingface/models?search={}", query.query),
            &url,
            pages.truncated,
        )?;
        let ids: Vec<_> = pages
            .entries
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect();
        scheduled_try_for_each_window(
            &ids,
            |_, id| {
                let api_url = format!("https://huggingface.co/api/models/{id}");
                let api_body = match scheduled_fetch_item_text(&api_url) {
                    Err(error) if retryable_transport_error(&error) => {
                        return transport_item_outcome(id, &api_url, &error);
                    }
                    Err(error) if is_oversized_error(&error) => {
                        return Ok(ScheduledItemOutcome::note(SkippedCandidate::new(
                            id.as_str(),
                            &api_url,
                            SkipReason::OversizedRemoteFile,
                        )?));
                    }
                    Err(error) if unavailable_hf_item_status(&api_url, &error) => {
                        return unavailable_item_outcome(id, &api_url);
                    }
                    result => result?,
                };
                let sha = response_sha(&api_url, &api_body)?;
                let card_url = format!("https://huggingface.co/{id}/resolve/{sha}/README.md");
                let card_result = scheduled_fetch_item_text(&card_url);
                if let Some(error) = scheduled_context_failure() {
                    return Err(error);
                }
                let card = match card_result {
                    Err(error) if retryable_transport_error(&error) => {
                        return transport_item_outcome(id, &card_url, &error);
                    }
                    Err(error) if is_oversized_error(&error) => None,
                    Err(error) if unavailable_hf_metadata_status(&card_url, &error) => {
                        return unavailable_item_outcome(id, &card_url);
                    }
                    result => optional_metadata(result)?,
                };
                model_outcome(id, &sha, card, retrieved_at)
            },
            |outcome| record_item_outcome(outcome, pins_dir, referenced_robots, entries, notes),
        )?;
    }
    Ok(())
}

fn collect_repositories(
    pins_dir: &str,
    queries: &[ScheduledQuery],
    retrieved_at: &str,
    seen: &mut BTreeSet<String>,
    referenced_robots: &mut BTreeSet<&'static str>,
    entries: &mut Vec<Json>,
    notes: &mut Vec<SkippedCandidate>,
) -> Result<(), String> {
    for query in queries {
        let url = github_repositories_query_url(&query.query, query.limit);
        let pages = fetch_listing_pages(&url, query.limit, github_repository_entries)?;
        record_truncation(
            notes,
            format!("github/repositories?q={}", query.query),
            &url,
            pages.truncated,
        )?;
        for full_name in pages.entries {
            if !seen.insert(full_name.clone()) {
                continue;
            }
            let fetched = fetch_repository(&full_name)?;
            record_readme_robot_profiles(&fetched.readme, referenced_robots);
            record_outcome(repo_pins(&fetched, retrieved_at), pins_dir, entries, notes)?;
        }
    }
    Ok(())
}

fn menagerie_asset_dirs(listing: &str, url: &str) -> Result<Vec<String>, String> {
    let doc = Parser::new(listing)
        .parse()
        .map_err(|error| format!("error: invalid JSON from '{url}': {error}"))?;
    let items = doc
        .as_arr()
        .ok_or_else(|| format!("error: '{url}' returned no contents array"))?;
    let mut dirs = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if item.get("type").and_then(Json::as_str) != Some("dir") {
            continue;
        }
        let label = format!("menagerie entry {}", index + 1);
        let name = text(item, "name", &label)?;
        if name.starts_with('.') || name == PINNED_MENAGERIE_ASSET {
            continue;
        }
        safe_repository_id(name, url)?;
        dirs.push(name.to_owned());
    }
    Ok(dirs)
}

fn collect_menagerie(
    pins_dir: &str,
    menagerie: &ScheduledMenagerie,
    retrieved_at: &str,
    seen: &mut BTreeSet<String>,
    referenced_robots: &mut BTreeSet<&'static str>,
    entries: &mut Vec<Json>,
    notes: &mut Vec<SkippedCandidate>,
) -> Result<(), String> {
    let repo = &menagerie.repository;
    let head_url = format!("https://api.github.com/repos/{repo}/commits/HEAD");
    let sha = response_sha(&head_url, &fetch_text(&head_url)?)?;
    let contents_url = format!("https://api.github.com/repos/{repo}/contents");
    let listing = fetch_text(&contents_url)?;
    let dirs = menagerie_asset_dirs(&listing, &contents_url)?;
    let mut taken = 0;
    for dir in dirs {
        if taken == menagerie.limit {
            break;
        }
        if !seen.insert(dir.clone()) {
            continue;
        }
        taken += 1;
        let readme_raw_url =
            format!("https://raw.githubusercontent.com/{repo}/{sha}/{dir}/README.md");
        let license_raw_url =
            format!("https://raw.githubusercontent.com/{repo}/{sha}/{dir}/LICENSE");
        let readme = fetch_text(&readme_raw_url).ok();
        let license = fetch_text(&license_raw_url).ok();
        let tree_url = format!("https://github.com/{repo}/tree/{sha}/{dir}");
        let readme_blob_url = format!("https://github.com/{repo}/blob/{sha}/{dir}/README.md");

        let Some(readme) = readme else {
            notes.push(SkippedCandidate::new(
                &dir,
                &tree_url,
                SkipReason::MissingMetadataFile,
            )?);
            continue;
        };
        let format = match asset_admission(&readme) {
            Admission::Asset(format) => format,
            Admission::NoName => {
                notes.push(SkippedCandidate::new(
                    &dir,
                    &readme_blob_url,
                    SkipReason::UnconfirmedRobotType,
                )?);
                continue;
            }
            Admission::NoFormat => {
                notes.push(SkippedCandidate::new(
                    &dir,
                    &readme_blob_url,
                    SkipReason::UnsupportedRepoType,
                )?);
                continue;
            }
        };
        record_readme_robot_profiles(&readme, referenced_robots);
        let readme_pin = format!("search/menagerie/{dir}/README.md");
        let license_pin = format!("search/menagerie/{dir}/LICENSE");
        write_pin(pins_dir, &readme_pin, &readme)?;
        let mut fields = vec![
            ("id", string_value(&dir)),
            ("kind", string_value("SimulationAsset")),
            (
                "label",
                string_value(&format!("{dir} simulation asset ({format})")),
            ),
            ("source_url", string_value(&tree_url)),
            ("retrieved_at", string_value(retrieved_at)),
            ("readme", string_value(&readme_pin)),
        ];
        if let Some(license_text) = license {
            write_pin(pins_dir, &license_pin, &license_text)?;
            fields.push(("license_file", string_value(&license_pin)));
        }
        fields.push(("readme_url", string_value(&readme_blob_url)));
        entries.push(obj(fields));
    }
    Ok(())
}

fn materialize_referenced_robots(
    referenced_robots: &BTreeSet<&'static str>,
    retrieved_at: &str,
    entries: &mut Vec<Json>,
) {
    let existing_ids: BTreeSet<String> = entries
        .iter()
        .filter_map(|entry| entry.get("id").and_then(Json::as_str).map(str::to_owned))
        .collect();
    for robot_id in referenced_robots {
        if existing_ids.contains(*robot_id) {
            continue;
        }
        let Some(profile) = profile_by_id(robot_id) else {
            continue;
        };
        entries.push(obj(vec![
            ("id", string_value(profile.id)),
            ("kind", string_value("Robot")),
            ("label", string_value(profile.label)),
            ("source_url", string_value(profile.source_url)),
            ("retrieved_at", string_value(retrieved_at)),
        ]));
    }
}

// Fetch the scheduled definition through the installed scheduled context,
// rebuild with the unchanged source-asserted rules plus #193 experiment fields,
// and emit the graph, skip sidecar, and source attribution only after every
// fetch and the rebuild have succeeded.
fn scheduled_search_write_parquet_inner(
    out_dir: &str,
    definition: &ScheduledDefinition,
) -> Result<Vec<SkippedCandidate>, String> {
    guard_output_not_committed_fixtures(out_dir, "collect-search scheduled")?;
    let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let temp = format!(
        "{}/priora-scheduled-search-{}-{serial}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&temp);
    let pins_dir = format!("{temp}/pins");
    let _temp_dir = TempDirGuard(temp);
    fs::create_dir_all(&pins_dir).map_err(|error| {
        format!("error: cannot create the scheduled temp pins directory '{pins_dir}': {error}")
    })?;
    let retrieved_at = scheduled_retrieved_at()?;
    let mut entries = pinned_pins(&pins_dir, &retrieved_at)?;
    let mut notes = Vec::new();
    let mut referenced_robots = BTreeSet::new();
    let mut seen = PINNED_REPOSITORY_IDS
        .into_iter()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    seen.insert(PINNED_MENAGERIE_ASSET.to_owned());
    collect_datasets(
        &pins_dir,
        &definition.hf_datasets,
        &retrieved_at,
        &mut seen,
        &mut referenced_robots,
        &mut entries,
        &mut notes,
    )?;
    collect_models(
        &pins_dir,
        &definition.hf_models,
        &retrieved_at,
        &mut seen,
        &mut referenced_robots,
        &mut entries,
        &mut notes,
    )?;
    collect_repositories(
        &pins_dir,
        &definition.github_repositories,
        &retrieved_at,
        &mut seen,
        &mut referenced_robots,
        &mut entries,
        &mut notes,
    )?;
    collect_menagerie(
        &pins_dir,
        &definition.mujoco_menagerie,
        &retrieved_at,
        &mut seen,
        &mut referenced_robots,
        &mut entries,
        &mut notes,
    )?;
    // Existing fetch helpers treat optional cards, info.json, tasks.parquet,
    // and LICENSE files as absent on error. A hard budget/rate-limit failure is
    // different: it remains fatal here even when the final optional fetch
    // returned `.ok()`.
    if let Some(error) = scheduled_context_failure() {
        return Err(error);
    }
    materialize_referenced_robots(&referenced_robots, &retrieved_at, &mut entries);
    ensure_unique_ids(&entries)?;
    write_pin(&pins_dir, "manifest.json", &pins_manifest(entries))?;

    let doc = rebuild_scheduled_document(&pins_dir, &mut notes)?;
    let nodes = nodes_table(&doc)?;
    let edges = edges_table(&doc)?;
    let conflicts = conflicts_table(&doc)?;
    fs::create_dir_all(out_dir).map_err(|error| {
        format!("error: cannot create the scheduled output directory '{out_dir}': {error}")
    })?;
    write_table(&format!("{out_dir}/nodes.parquet"), &nodes)?;
    write_table(&format!("{out_dir}/edges.parquet"), &edges)?;
    write_table(&format!("{out_dir}/conflicts.parquet"), &conflicts)?;
    notes.sort_by(|left, right| {
        (
            left.id.as_str(),
            left.reason.as_str(),
            left.source_url.as_str(),
        )
            .cmp(&(
                right.id.as_str(),
                right.reason.as_str(),
                right.source_url.as_str(),
            ))
    });
    write_skipped_table(out_dir, &notes)?;
    write_attribution_file(out_dir, &table_rows(&nodes))?;
    Ok(notes)
}

#[cfg(test)]
pub(crate) fn scheduled_search_write_parquet(
    out_dir: &str,
) -> Result<Vec<SkippedCandidate>, String> {
    let definition = load_committed_scheduled()?;
    scheduled_search_write_parquet_inner(out_dir, &definition).map_err(scheduled_redact_error)
}

pub(crate) fn scheduled_search_write_parquet_with_definition(
    out_dir: &str,
    definition: &ScheduledDefinition,
) -> Result<Vec<SkippedCandidate>, String> {
    scheduled_search_write_parquet_inner(out_dir, definition).map_err(scheduled_redact_error)
}
