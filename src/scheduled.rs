use std::collections::BTreeSet;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::embedded::{guard_output_not_committed_fixtures, SEARCH_SO101_SCHEDULED_JSON};
use crate::json::{obj, string_value, Json, Parser};
use crate::live::{
    fetch_text, pinned_pins, pins_manifest, response_sha, write_pin, TempDirGuard,
    PINNED_REPOSITORY_IDS,
};
use crate::parquet::{conflicts_table, edges_table, nodes_table, write_table};
use crate::rebuild::rebuild_document;
use crate::scheduled_fetch::{
    scheduled_context_failure, scheduled_listing_has_next, scheduled_redact_error,
    scheduled_retrieved_at,
};
use crate::search::{
    dataset_pins, ensure_unique_ids, fetch_dataset, fetch_repository,
    github_repositories_query_url, github_repository_entries, hf_dataset_entries,
    hf_datasets_query_url, repo_pins, FetchOutcome,
};
use crate::skipped::{write_skipped_table, SkipReason, SkippedCandidate};

// Query-count and item-sum ceilings of searches/so101-scheduled.json. These
// are independent of the client's 10-dataset and 3-repository ceilings.
pub(crate) const SCHEDULED_HF_DATASET_SEARCHES: usize = 2;
pub(crate) const SCHEDULED_HF_MODEL_SEARCHES: usize = 1;
pub(crate) const SCHEDULED_GITHUB_SEARCHES: usize = 2;
pub(crate) const SCHEDULED_HF_DATASETS_CEILING: usize = 40 + 15;
pub(crate) const SCHEDULED_HF_MODELS_CEILING: usize = 15;
pub(crate) const SCHEDULED_GITHUB_REPOSITORIES_CEILING: usize = 8 + 8;

// Worst-case transport arithmetic, including the same pinned-six overhead as
// live-search. Raw file requests are deliberately not GitHub REST requests.
pub(crate) const SCHEDULED_GITHUB_REST_REQUESTS: usize =
    2 + SCHEDULED_GITHUB_SEARCHES + SCHEDULED_GITHUB_REPOSITORIES_CEILING;
pub(crate) const SCHEDULED_HF_API_REQUESTS: usize = 4
    + SCHEDULED_HF_DATASET_SEARCHES
    + SCHEDULED_HF_MODEL_SEARCHES
    + SCHEDULED_HF_DATASETS_CEILING
    + SCHEDULED_HF_MODELS_CEILING;
pub(crate) const SCHEDULED_HF_RESOLVER_REQUESTS: usize =
    7 + 2 * SCHEDULED_HF_DATASETS_CEILING + SCHEDULED_HF_MODELS_CEILING;
pub(crate) const SCHEDULED_RAW_REQUESTS: usize = 3 + 2 * SCHEDULED_GITHUB_REPOSITORIES_CEILING;
pub const SCHEDULED_NOMINAL_HTTP_REQUESTS: usize = SCHEDULED_GITHUB_REST_REQUESTS
    + SCHEDULED_HF_API_REQUESTS
    + SCHEDULED_HF_RESOLVER_REQUESTS
    + SCHEDULED_RAW_REQUESTS;
// Headroom for same-host HTTP redirects and transient/rate-limit retries so a
// full-cap run does not abort on the first redirect hop or retry.
pub(crate) const SCHEDULED_HTTP_HEADROOM: usize = 136;
pub const SCHEDULED_HTTP_REQUESTS: usize =
    SCHEDULED_NOMINAL_HTTP_REQUESTS + SCHEDULED_HTTP_HEADROOM;
/// Named request cap for the scheduled search definition (`searches/so101-scheduled.json`).
pub const SCHEDULED_REQUEST_CAP: usize = SCHEDULED_HTTP_REQUESTS;

// Fifteen minutes is a policy ceiling for rate-limit waits, not a measured
// runtime target. The token variable is required; there is no anonymous mode.
pub(crate) const SCHEDULED_WALL_CLOCK_BUDGET: u64 = 15 * 60;
pub(crate) const SCHEDULED_TOKEN_ENV: &str = "PRIORA_GITHUB_TOKEN";

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ScheduledQuery {
    pub(crate) query: String,
    pub(crate) limit: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ScheduledDefinition {
    pub(crate) request_cap: usize,
    pub(crate) hf_datasets: Vec<ScheduledQuery>,
    pub(crate) hf_models: Vec<ScheduledQuery>,
    pub(crate) github_repositories: Vec<ScheduledQuery>,
}

fn read_query(entry: &Json, path: &str) -> Result<String, String> {
    let query = entry.get("query").and_then(Json::as_str).ok_or_else(|| {
        format!("error: scheduled search definition '{path}' names no 'query' string")
    })?;
    if query.is_empty() {
        return Err(format!(
            "error: scheduled search definition '{path}' names an empty 'query'"
        ));
    }
    Ok(query.to_owned())
}

fn read_limit(entry: &Json, path: &str) -> Result<usize, String> {
    let raw = entry.get("limit").ok_or_else(|| {
        format!("error: scheduled search definition '{path}' names no 'limit' cap")
    })?;
    let Json::Num(number) = raw else {
        return Err(format!(
            "error: scheduled search definition '{path}' names a 'limit' cap that is not a number"
        ));
    };
    let value = number.parse::<usize>().map_err(|_| {
        format!(
            "error: scheduled search definition '{path}' names a 'limit' cap of {number}, which is not a whole number"
        )
    })?;
    if value == 0 {
        return Err(format!(
            "error: scheduled search definition '{path}' names a 'limit' cap of 0; a positive cap is required"
        ));
    }
    Ok(value)
}

fn read_queries(
    parent: &Json,
    key: &str,
    query_ceiling: usize,
    sum_ceiling: usize,
    path: &str,
) -> Result<Vec<ScheduledQuery>, String> {
    let entries = parent.get(key).and_then(Json::as_arr).ok_or_else(|| {
        format!("error: scheduled search definition '{path}' names no '{key}' query array")
    })?;
    if entries.len() > query_ceiling {
        return Err(format!(
            "error: scheduled search definition '{path}' names {} '{key}' queries, over the query-count ceiling of {query_ceiling}",
            entries.len()
        ));
    }
    let mut queries = Vec::new();
    let mut sum = 0usize;
    for entry in entries {
        let limit = read_limit(entry, path)?;
        sum = sum.checked_add(limit).ok_or_else(|| {
            format!(
                "error: scheduled search definition '{path}' names '{key}' limits over the hard ceiling of {sum_ceiling}"
            )
        })?;
        queries.push(ScheduledQuery {
            query: read_query(entry, path)?,
            limit,
        });
    }
    if sum > sum_ceiling {
        return Err(format!(
            "error: scheduled search definition '{path}' names '{key}' limits summing to {sum}, over the hard ceiling of {sum_ceiling}"
        ));
    }
    Ok(queries)
}

fn read_request_cap(doc: &Json, path: &str) -> Result<usize, String> {
    let raw = doc.get("request_cap").ok_or_else(|| {
        format!("error: scheduled search definition '{path}' names no 'request_cap'")
    })?;
    let Json::Num(number) = raw else {
        return Err(format!(
            "error: scheduled search definition '{path}' names a 'request_cap' that is not a number"
        ));
    };
    let value = number.parse::<usize>().map_err(|_| {
        format!(
            "error: scheduled search definition '{path}' names a 'request_cap' of {number}, which is not a whole number"
        )
    })?;
    if value == 0 {
        return Err(format!(
            "error: scheduled search definition '{path}' names a 'request_cap' of 0; a positive cap is required"
        ));
    }
    if value > SCHEDULED_REQUEST_CAP {
        return Err(format!(
            "error: scheduled search definition '{path}' names a 'request_cap' of {value}, over the hard ceiling of {SCHEDULED_REQUEST_CAP}"
        ));
    }
    Ok(value)
}

// Every entry is validated and every ceiling refuses overflow; no value is
// clamped to make an over-budget definition appear valid.
pub(crate) fn load_scheduled_definition(
    text: &str,
    path: &str,
) -> Result<ScheduledDefinition, String> {
    let doc = Parser::new(text)
        .parse()
        .map_err(|error| format!("error: invalid scheduled search definition '{path}': {error}"))?;
    let request_cap = read_request_cap(&doc, path)?;
    let hf = doc.get("huggingface").ok_or_else(|| {
        format!("error: scheduled search definition '{path}' names no 'huggingface' search")
    })?;
    let github = doc.get("github").ok_or_else(|| {
        format!("error: scheduled search definition '{path}' names no 'github' search")
    })?;
    Ok(ScheduledDefinition {
        request_cap,
        hf_datasets: read_queries(
            hf,
            "datasets",
            SCHEDULED_HF_DATASET_SEARCHES,
            SCHEDULED_HF_DATASETS_CEILING,
            path,
        )?,
        hf_models: read_queries(
            hf,
            "models",
            SCHEDULED_HF_MODEL_SEARCHES,
            SCHEDULED_HF_MODELS_CEILING,
            path,
        )?,
        github_repositories: read_queries(
            github,
            "repositories",
            SCHEDULED_GITHUB_SEARCHES,
            SCHEDULED_GITHUB_REPOSITORIES_CEILING,
            path,
        )?,
    })
}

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
) -> Result<(), String> {
    if scheduled_listing_has_next() {
        notes.push(SkippedCandidate::new(id, url, SkipReason::SearchTruncated)?);
    }
    Ok(())
}

fn collect_datasets(
    pins_dir: &str,
    queries: &[ScheduledQuery],
    retrieved_at: &str,
    seen: &mut BTreeSet<String>,
    entries: &mut Vec<Json>,
    notes: &mut Vec<SkippedCandidate>,
) -> Result<(), String> {
    for query in queries {
        let url = hf_datasets_query_url(&query.query, query.limit);
        let listing = fetch_text(&url)?;
        record_truncation(
            notes,
            format!("huggingface/datasets?search={}", query.query),
            &url,
        )?;
        let datasets = hf_dataset_entries(&listing, &url)?;
        let mut taken = 0;
        for repo in datasets {
            if taken == query.limit {
                break;
            }
            if !seen.insert(repo.clone()) {
                continue;
            }
            taken += 1;
            let fetched = fetch_dataset(&repo)?;
            record_outcome(
                dataset_pins(&fetched, retrieved_at),
                pins_dir,
                entries,
                notes,
            )?;
        }
    }
    Ok(())
}

fn model_outcome(
    id: &str,
    sha: &str,
    card: Option<String>,
    retrieved_at: &str,
) -> Result<FetchOutcome, String> {
    let Some(card) = card else {
        return Ok(FetchOutcome::Note(SkippedCandidate::new(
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
    Ok(FetchOutcome::Node {
        entry,
        pins: vec![(card_pin, card)],
    })
}

fn collect_models(
    pins_dir: &str,
    queries: &[ScheduledQuery],
    retrieved_at: &str,
    seen: &mut BTreeSet<String>,
    entries: &mut Vec<Json>,
    notes: &mut Vec<SkippedCandidate>,
) -> Result<(), String> {
    for query in queries {
        let url = format!(
            "https://huggingface.co/api/models?search={}&limit={}&sort=downloads&direction=-1",
            crate::search::encode_query(&query.query),
            query.limit
        );
        let listing = fetch_text(&url)?;
        record_truncation(
            notes,
            format!("huggingface/models?search={}", query.query),
            &url,
        )?;
        // Model listings carry the same id/private/gated fields as datasets.
        let models = hf_dataset_entries(&listing, &url)?;
        let mut taken = 0;
        for id in models {
            if taken == query.limit {
                break;
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            taken += 1;
            let api_url = format!("https://huggingface.co/api/models/{id}");
            let sha = response_sha(&api_url, &fetch_text(&api_url)?)?;
            let card_url = format!("https://huggingface.co/{id}/resolve/{sha}/README.md");
            let card = fetch_text(&card_url).ok();
            record_outcome(
                model_outcome(&id, &sha, card, retrieved_at)?,
                pins_dir,
                entries,
                notes,
            )?;
        }
    }
    Ok(())
}

fn collect_repositories(
    pins_dir: &str,
    queries: &[ScheduledQuery],
    retrieved_at: &str,
    seen: &mut BTreeSet<String>,
    entries: &mut Vec<Json>,
    notes: &mut Vec<SkippedCandidate>,
) -> Result<(), String> {
    for query in queries {
        let url = github_repositories_query_url(&query.query, query.limit);
        let listing = fetch_text(&url)?;
        record_truncation(
            notes,
            format!("github/repositories?q={}", query.query),
            &url,
        )?;
        let repos = github_repository_entries(&listing, &url)?;
        let mut taken = 0;
        for full_name in repos {
            if taken == query.limit {
                break;
            }
            if !seen.insert(full_name.clone()) {
                continue;
            }
            taken += 1;
            let fetched = fetch_repository(&full_name)?;
            record_outcome(repo_pins(&fetched, retrieved_at), pins_dir, entries, notes)?;
        }
    }
    Ok(())
}

// Fetch the scheduled definition through the installed scheduled context,
// rebuild with the unchanged source-asserted rules, and emit the graph plus
// skip sidecar only after every fetch and the rebuild have succeeded.
fn scheduled_search_write_parquet_inner(out_dir: &str) -> Result<Vec<SkippedCandidate>, String> {
    guard_output_not_committed_fixtures(out_dir, "collect-search scheduled")?;
    let definition = load_committed_scheduled()?;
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
    let mut seen = PINNED_REPOSITORY_IDS
        .into_iter()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    collect_datasets(
        &pins_dir,
        &definition.hf_datasets,
        &retrieved_at,
        &mut seen,
        &mut entries,
        &mut notes,
    )?;
    collect_models(
        &pins_dir,
        &definition.hf_models,
        &retrieved_at,
        &mut seen,
        &mut entries,
        &mut notes,
    )?;
    collect_repositories(
        &pins_dir,
        &definition.github_repositories,
        &retrieved_at,
        &mut seen,
        &mut entries,
        &mut notes,
    )?;
    // Existing fetch helpers treat optional cards, info.json, and LICENSE
    // files as absent on error. A hard budget/rate-limit failure is different:
    // it remains fatal here even when the final optional fetch returned `.ok()`.
    if let Some(error) = scheduled_context_failure() {
        return Err(error);
    }
    ensure_unique_ids(&entries)?;
    write_pin(&pins_dir, "manifest.json", &pins_manifest(entries))?;

    let doc = rebuild_document(&pins_dir)?;
    let nodes = nodes_table(&doc)?;
    let edges = edges_table(&doc)?;
    let conflicts = conflicts_table(&doc)?;
    fs::create_dir_all(out_dir).map_err(|error| {
        format!("error: cannot create the scheduled output directory '{out_dir}': {error}")
    })?;
    write_table(&format!("{out_dir}/nodes.parquet"), &nodes)?;
    write_table(&format!("{out_dir}/edges.parquet"), &edges)?;
    write_table(&format!("{out_dir}/conflicts.parquet"), &conflicts)?;
    write_skipped_table(out_dir, &notes)?;
    Ok(notes)
}

pub(crate) fn scheduled_search_write_parquet(
    out_dir: &str,
) -> Result<Vec<SkippedCandidate>, String> {
    scheduled_search_write_parquet_inner(out_dir).map_err(scheduled_redact_error)
}
