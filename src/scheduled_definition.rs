use crate::json::{Json, Parser};
use crate::scheduled::{
    SCHEDULED_GITHUB_REPOSITORIES_CEILING, SCHEDULED_GITHUB_REQUEST_CAP, SCHEDULED_GITHUB_SEARCHES,
    SCHEDULED_HF_DATASETS_CEILING, SCHEDULED_HF_DATASET_SEARCHES, SCHEDULED_HF_MODELS_CEILING,
    SCHEDULED_HF_MODEL_SEARCHES, SCHEDULED_HF_REQUEST_CAP, SCHEDULED_MENAGERIE_ASSETS_CEILING,
    SCHEDULED_MENAGERIE_REQUEST_CAP, SCHEDULED_REQUEST_CAP, SCHEDULED_WALL_CLOCK_BUDGET,
};
use crate::search::safe_repository_id;

// ---- scheduled search definition parsing ----
//
// A definition is a bounded crawl plan: per-source query lists with item
// limits plus per-source and total request caps. Two ceiling profiles exist:
// the medium profile of the committed so101 definition (its ceilings are the
// request-arithmetic constants) and the large profile of the one-time large
// snapshot crawl. Every value is validated and every ceiling refuses
// overflow; nothing is clamped to make an over-budget definition look valid.

// Large-profile ceilings: the large crawl reaches tens of thousands of
// datasets across many robot families within one counted request budget. The
// request arithmetic mirrors the medium profile: four requests per dataset
// (API record, README, info.json and tasks.parquet), two per model (API
// record and README), three per GitHub repository (HEAD, README and
// LICENSE), and two per menagerie asset (README and LICENSE), plus the pinned
// sources, listing pages, and per-source redirect/retry headroom. Each
// Hugging Face resolver file costs one redirect hop that is counted against
// the request budget. A conservative 100-entry listing page keeps the budget
// valid when a host paginates a larger requested limit; the extra query count
// covers partial pages.
pub(crate) const LARGE_HF_DATASET_SEARCHES: usize = 32;
pub(crate) const LARGE_HF_MODEL_SEARCHES: usize = 12;
pub(crate) const LARGE_GITHUB_SEARCHES: usize = 12;
pub(crate) const LARGE_HF_DATASETS_CEILING: usize = 22_000;
pub(crate) const LARGE_HF_MODELS_CEILING: usize = 1_500;
pub(crate) const LARGE_GITHUB_REPOSITORIES_CEILING: usize = 120;
pub(crate) const LARGE_MENAGERIE_ASSETS_CEILING: usize = 100;

pub(crate) const LARGE_LISTING_PAGE_SIZE: usize = 100;

const fn listing_pages_upper_bound(items: usize, queries: usize) -> usize {
    items.div_ceil(LARGE_LISTING_PAGE_SIZE) + queries
}

pub(crate) const LARGE_HF_DATASET_LISTING_REQUESTS: usize =
    listing_pages_upper_bound(LARGE_HF_DATASETS_CEILING, LARGE_HF_DATASET_SEARCHES);
pub(crate) const LARGE_HF_MODEL_LISTING_REQUESTS: usize =
    listing_pages_upper_bound(LARGE_HF_MODELS_CEILING, LARGE_HF_MODEL_SEARCHES);
pub(crate) const LARGE_GITHUB_REPOSITORY_LISTING_REQUESTS: usize =
    listing_pages_upper_bound(LARGE_GITHUB_REPOSITORIES_CEILING, LARGE_GITHUB_SEARCHES);

// Hugging Face transport, split into API and resolver requests exactly as
// the medium profile is. The four pinned API records and seven pinned
// resolver files are part of every scheduled run.
pub(crate) const LARGE_HF_API_REQUESTS: usize = 4
    + LARGE_HF_DATASET_LISTING_REQUESTS
    + LARGE_HF_MODEL_LISTING_REQUESTS
    + LARGE_HF_DATASETS_CEILING
    + LARGE_HF_MODELS_CEILING;
pub(crate) const LARGE_HF_RESOLVER_REQUESTS: usize =
    7 + 3 * LARGE_HF_DATASETS_CEILING + LARGE_HF_MODELS_CEILING;
pub(crate) const LARGE_HF_RESOLVER_REDIRECT_HOPS: usize = LARGE_HF_RESOLVER_REQUESTS;
pub(crate) const LARGE_HF_NOMINAL_REQUESTS: usize =
    LARGE_HF_API_REQUESTS + LARGE_HF_RESOLVER_REQUESTS + LARGE_HF_RESOLVER_REDIRECT_HOPS;
pub(crate) const LARGE_HF_HEADROOM: usize = LARGE_HF_NOMINAL_REQUESTS / 10;
pub(crate) const LARGE_HF_REQUEST_CAP: usize = LARGE_HF_NOMINAL_REQUESTS + LARGE_HF_HEADROOM;

// GitHub REST requests are the two pinned revisions, repository search pages,
// and one HEAD per repository. Raw requests are the three pinned files plus
// README and LICENSE per repository. Menagerie traffic is budgeted separately.
pub(crate) const LARGE_GITHUB_NOMINAL_REQUESTS: usize =
    (2 + LARGE_GITHUB_REPOSITORY_LISTING_REQUESTS + LARGE_GITHUB_REPOSITORIES_CEILING)
        + (3 + 2 * LARGE_GITHUB_REPOSITORIES_CEILING);
pub(crate) const LARGE_GITHUB_HEADROOM: usize = LARGE_GITHUB_NOMINAL_REQUESTS / 10;
pub(crate) const LARGE_GITHUB_REQUEST_CAP: usize =
    LARGE_GITHUB_NOMINAL_REQUESTS + LARGE_GITHUB_HEADROOM;

pub(crate) const LARGE_MENAGERIE_REST_REQUESTS: usize = 2;
pub(crate) const LARGE_MENAGERIE_RAW_REQUESTS: usize = 2 * LARGE_MENAGERIE_ASSETS_CEILING;
pub(crate) const LARGE_MENAGERIE_NOMINAL_REQUESTS: usize =
    LARGE_MENAGERIE_REST_REQUESTS + LARGE_MENAGERIE_RAW_REQUESTS;
pub(crate) const LARGE_MENAGERIE_HEADROOM: usize = LARGE_MENAGERIE_NOMINAL_REQUESTS / 10;
pub(crate) const LARGE_MENAGERIE_REQUEST_CAP: usize =
    LARGE_MENAGERIE_NOMINAL_REQUESTS + LARGE_MENAGERIE_HEADROOM;

pub(crate) const LARGE_REQUEST_CAP: usize =
    LARGE_HF_REQUEST_CAP + LARGE_GITHUB_REQUEST_CAP + LARGE_MENAGERIE_REQUEST_CAP;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScheduledQuery {
    pub(crate) query: String,
    pub(crate) limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScheduledMenagerie {
    pub(crate) request_cap: usize,
    pub(crate) repository: String,
    pub(crate) limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScheduledDefinition {
    pub(crate) request_cap: usize,
    pub(crate) wall_clock_budget_secs: u64,
    pub(crate) hf_request_cap: usize,
    pub(crate) github_request_cap: usize,
    pub(crate) hf_datasets: Vec<ScheduledQuery>,
    pub(crate) hf_models: Vec<ScheduledQuery>,
    pub(crate) github_repositories: Vec<ScheduledQuery>,
    pub(crate) mujoco_menagerie: ScheduledMenagerie,
    pub(crate) max_items: Option<usize>,
}

#[derive(Clone, Copy)]
struct CeilingProfile {
    hf_dataset_searches: usize,
    hf_model_searches: usize,
    github_searches: usize,
    hf_datasets: usize,
    hf_models: usize,
    github_repositories: usize,
    menagerie_assets: usize,
    hf_request_cap: usize,
    github_request_cap: usize,
    menagerie_request_cap: usize,
    total_request_cap: usize,
    wall_clock_budget_cap: u64,
}

fn medium_profile() -> CeilingProfile {
    CeilingProfile {
        hf_dataset_searches: SCHEDULED_HF_DATASET_SEARCHES,
        hf_model_searches: SCHEDULED_HF_MODEL_SEARCHES,
        github_searches: SCHEDULED_GITHUB_SEARCHES,
        hf_datasets: SCHEDULED_HF_DATASETS_CEILING,
        hf_models: SCHEDULED_HF_MODELS_CEILING,
        github_repositories: SCHEDULED_GITHUB_REPOSITORIES_CEILING,
        menagerie_assets: SCHEDULED_MENAGERIE_ASSETS_CEILING,
        hf_request_cap: SCHEDULED_HF_REQUEST_CAP,
        github_request_cap: SCHEDULED_GITHUB_REQUEST_CAP,
        menagerie_request_cap: SCHEDULED_MENAGERIE_REQUEST_CAP,
        total_request_cap: SCHEDULED_REQUEST_CAP,
        wall_clock_budget_cap: SCHEDULED_WALL_CLOCK_BUDGET,
    }
}

fn large_profile() -> CeilingProfile {
    CeilingProfile {
        hf_dataset_searches: LARGE_HF_DATASET_SEARCHES,
        hf_model_searches: LARGE_HF_MODEL_SEARCHES,
        github_searches: LARGE_GITHUB_SEARCHES,
        hf_datasets: LARGE_HF_DATASETS_CEILING,
        hf_models: LARGE_HF_MODELS_CEILING,
        github_repositories: LARGE_GITHUB_REPOSITORIES_CEILING,
        menagerie_assets: LARGE_MENAGERIE_ASSETS_CEILING,
        hf_request_cap: LARGE_HF_REQUEST_CAP,
        github_request_cap: LARGE_GITHUB_REQUEST_CAP,
        menagerie_request_cap: LARGE_MENAGERIE_REQUEST_CAP,
        total_request_cap: LARGE_REQUEST_CAP,
        wall_clock_budget_cap: 120 * 60,
    }
}

fn read_profile(doc: &Json, path: &str) -> Result<CeilingProfile, String> {
    let Some(raw) = doc.get("profile") else {
        return Ok(medium_profile());
    };
    let Some(profile) = raw.as_str() else {
        return Err(format!(
            "error: scheduled search definition '{path}' names a 'profile' that is not a string"
        ));
    };
    match profile {
        "medium" => Ok(medium_profile()),
        "large" => Ok(large_profile()),
        other => Err(format!(
            "error: scheduled search definition '{path}' names an unknown 'profile' '{other}'; use 'medium' or 'large'"
        )),
    }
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

fn read_capped_request_cap(
    node: &Json,
    label: &str,
    ceiling: usize,
    path: &str,
) -> Result<usize, String> {
    let raw = node.get("request_cap").ok_or_else(|| {
        format!("error: scheduled search definition '{path}' names no '{label}' request_cap")
    })?;
    let Json::Num(number) = raw else {
        return Err(format!(
            "error: scheduled search definition '{path}' names a '{label}' request_cap that is not a number"
        ));
    };
    let value = number.parse::<usize>().map_err(|_| {
        format!(
            "error: scheduled search definition '{path}' names a '{label}' request_cap of {number}, which is not a whole number"
        )
    })?;
    if value == 0 {
        return Err(format!(
            "error: scheduled search definition '{path}' names a '{label}' request_cap of 0; a positive cap is required"
        ));
    }
    if value > ceiling {
        return Err(format!(
            "error: scheduled search definition '{path}' names a '{label}' request_cap of {value}, over the hard ceiling of {ceiling}"
        ));
    }
    Ok(value)
}

fn read_wall_clock_budget(
    doc: &Json,
    ceilings: &CeilingProfile,
    path: &str,
) -> Result<u64, String> {
    let Some(raw) = doc.get("wall_clock_budget_secs") else {
        return Ok(SCHEDULED_WALL_CLOCK_BUDGET);
    };
    let Json::Num(number) = raw else {
        return Err(format!(
            "error: scheduled search definition '{path}' names a wall_clock_budget_secs that is not a number"
        ));
    };
    let value = number.parse::<u64>().map_err(|_| {
        format!(
            "error: scheduled search definition '{path}' names a wall_clock_budget_secs of {number}, which is not a whole number"
        )
    })?;
    let cap = ceilings.wall_clock_budget_cap;
    if value == 0 {
        return Err(format!(
            "error: scheduled search definition '{path}' names a wall_clock_budget_secs of 0 seconds; a positive budget within the profile cap of {cap} seconds is required"
        ));
    }
    if value > cap {
        return Err(format!(
            "error: scheduled search definition '{path}' names a wall_clock_budget_secs of {value} seconds, over the profile cap of {cap} seconds"
        ));
    }
    Ok(value)
}

fn read_max_items(doc: &Json, path: &str) -> Result<Option<usize>, String> {
    let Some(raw) = doc.get("max_items") else {
        return Ok(None);
    };
    let Json::Num(number) = raw else {
        return Err(format!(
            "error: scheduled search definition '{path}' names a max_items cap that is not a number"
        ));
    };
    let value = number.parse::<usize>().map_err(|_| {
        format!(
            "error: scheduled search definition '{path}' names a max_items cap of {number}, which is not a positive whole number"
        )
    })?;
    if value == 0 {
        return Err(format!(
            "error: scheduled search definition '{path}' names a max_items cap of 0; a positive cap is required"
        ));
    }
    Ok(Some(value))
}

fn read_menagerie(
    doc: &Json,
    ceilings: &CeilingProfile,
    path: &str,
) -> Result<ScheduledMenagerie, String> {
    let menagerie = doc.get("mujoco_menagerie").ok_or_else(|| {
        format!("error: scheduled search definition '{path}' names no 'mujoco_menagerie' search")
    })?;
    let request_cap = read_capped_request_cap(
        menagerie,
        "mujoco_menagerie",
        ceilings.menagerie_request_cap,
        path,
    )?;
    let repository = menagerie
        .get("repository")
        .and_then(Json::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            format!(
                "error: scheduled search definition '{path}' names no 'mujoco_menagerie.repository' string"
            )
        })?;
    safe_repository_id(repository, path)?;
    let limit = read_limit(menagerie, path)?;
    if limit > ceilings.menagerie_assets {
        return Err(format!(
            "error: scheduled search definition '{path}' names a 'mujoco_menagerie' limit of {limit}, over the hard ceiling of {}",
            ceilings.menagerie_assets
        ));
    }
    Ok(ScheduledMenagerie {
        request_cap,
        repository: repository.to_owned(),
        limit,
    })
}

pub(crate) fn load_scheduled_definition(
    text: &str,
    path: &str,
) -> Result<ScheduledDefinition, String> {
    let doc = Parser::new(text)
        .parse()
        .map_err(|error| format!("error: invalid scheduled search definition '{path}': {error}"))?;
    let ceilings = read_profile(&doc, path)?;
    let request_cap = read_capped_request_cap(&doc, "total", ceilings.total_request_cap, path)?;
    let wall_clock_budget_secs = read_wall_clock_budget(&doc, &ceilings, path)?;
    let hf = doc.get("huggingface").ok_or_else(|| {
        format!("error: scheduled search definition '{path}' names no 'huggingface' search")
    })?;
    let github = doc.get("github").ok_or_else(|| {
        format!("error: scheduled search definition '{path}' names no 'github' search")
    })?;
    let hf_request_cap = read_capped_request_cap(hf, "huggingface", ceilings.hf_request_cap, path)?;
    let github_request_cap =
        read_capped_request_cap(github, "github", ceilings.github_request_cap, path)?;
    let mujoco_menagerie = read_menagerie(&doc, &ceilings, path)?;
    let max_items = read_max_items(&doc, path)?;
    let sum_caps = hf_request_cap
        .saturating_add(github_request_cap)
        .saturating_add(mujoco_menagerie.request_cap);
    if sum_caps > request_cap {
        return Err(format!(
            "error: scheduled search definition '{path}' per-source request_caps sum to {sum_caps}, over total request_cap {request_cap}"
        ));
    }
    Ok(ScheduledDefinition {
        request_cap,
        wall_clock_budget_secs,
        hf_request_cap,
        github_request_cap,
        hf_datasets: read_queries(
            hf,
            "datasets",
            ceilings.hf_dataset_searches,
            ceilings.hf_datasets,
            path,
        )?,
        hf_models: read_queries(
            hf,
            "models",
            ceilings.hf_model_searches,
            ceilings.hf_models,
            path,
        )?,
        github_repositories: read_queries(
            github,
            "repositories",
            ceilings.github_searches,
            ceilings.github_repositories,
            path,
        )?,
        mujoco_menagerie,
        max_items,
    })
}
