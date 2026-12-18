use std::collections::BTreeSet;
use std::fs;

use crate::attribution::write_attribution_file;
use crate::embedded::{guard_output_not_committed_fixtures, SEARCH_SO101_SCHEDULED_JSON};
use crate::json::{obj, string_value, Json};
use crate::live::{pinned_pins, pins_manifest, write_pin, PINNED_REPOSITORY_IDS};
use crate::parquet::{conflicts_table, edges_table, nodes_table, table_rows, write_table};
use crate::rebuild::rebuild_scheduled_document;
use crate::robot_profile::profile_by_id;
use crate::scheduled_checkpoint::{prepare_scheduled_state, ScheduledRunState};
use crate::scheduled_fetch::{
    clear_wall_clock_fatal_error, is_wall_clock_budget_error, scheduled_context_failure,
    scheduled_redact_error, scheduled_retrieved_at,
};
use crate::scheduled_items::{collect_datasets, collect_models, collect_repositories};
use crate::scheduled_menagerie::collect_menagerie;
use crate::search::ensure_unique_ids;
use crate::skipped::{write_skipped_table, SkippedCandidate};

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
pub(crate) const PINNED_MENAGERIE_ASSET: &str = "robotstudio_so101";

// Worst-case transport arithmetic, including the same pinned-six overhead as
// live-search. Raw file requests are deliberately not GitHub REST requests.
pub(crate) const SCHEDULED_MENAGERIE_REST_REQUESTS: usize = 2;
pub(crate) const SCHEDULED_MENAGERIE_RAW_REQUESTS: usize = 2 * SCHEDULED_MENAGERIE_ASSETS_CEILING;
pub(crate) const SCHEDULED_GITHUB_REST_REQUESTS: usize = 2
    + SCHEDULED_GITHUB_SEARCHES
    + 2 * SCHEDULED_GITHUB_REPOSITORIES_CEILING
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
    3 + SCHEDULED_GITHUB_REPOSITORIES_CEILING + SCHEDULED_MENAGERIE_RAW_REQUESTS;

/// Per-source nominal request counts for a full-cap scheduled run.
pub const SCHEDULED_HF_NOMINAL_REQUESTS: usize =
    SCHEDULED_HF_API_REQUESTS + SCHEDULED_HF_RESOLVER_REQUESTS;
pub const SCHEDULED_GITHUB_NOMINAL_REQUESTS: usize =
    (2 + SCHEDULED_GITHUB_SEARCHES + 2 * SCHEDULED_GITHUB_REPOSITORIES_CEILING)
        + (3 + SCHEDULED_GITHUB_REPOSITORIES_CEILING);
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

pub(crate) use crate::scheduled_definition::{
    load_scheduled_definition, ScheduledDefinition, ScheduledMenagerie, ScheduledQuery,
};

pub(crate) fn load_committed_scheduled() -> Result<ScheduledDefinition, String> {
    load_scheduled_definition(SEARCH_SO101_SCHEDULED_JSON, "searches/so101-scheduled.json")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScheduledStopReason {
    Complete,
    WallClockBudget,
    TargetCount,
}

impl ScheduledStopReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::WallClockBudget => "wall_clock_budget",
            Self::TargetCount => "target_count",
        }
    }
}

#[derive(Debug)]
pub(crate) struct ScheduledCollectionResult {
    #[cfg(test)]
    pub(crate) notes: Vec<SkippedCandidate>,
    pub(crate) stop_reason: ScheduledStopReason,
}

fn materialize_referenced_robots(
    referenced_robots: &BTreeSet<String>,
    retrieved_at: &str,
    entries: &mut Vec<Json>,
) {
    let existing_ids: BTreeSet<String> = entries
        .iter()
        .filter_map(|entry| entry.get("id").and_then(Json::as_str).map(str::to_owned))
        .collect();
    for robot_id in referenced_robots {
        if existing_ids.contains(robot_id) {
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

fn seed_seen_ids(state: &mut ScheduledRunState) {
    state
        .seen
        .extend(PINNED_REPOSITORY_IDS.into_iter().map(str::to_owned));
    state.seen.insert(PINNED_MENAGERIE_ASSET.to_owned());
    for entry in &state.entries {
        if let Some(id) = entry.get("id").and_then(Json::as_str) {
            state.seen.insert(id.to_owned());
        }
    }
    for note in &state.notes {
        state.seen.insert(note.id.clone());
    }
}

fn finish_fatal_wall_clock(state: &mut ScheduledRunState) -> Result<(), String> {
    let Some(error) = scheduled_context_failure() else {
        return Ok(());
    };
    if !is_wall_clock_budget_error(&error) {
        return Err(error);
    }
    clear_wall_clock_fatal_error();
    state.stop_reason = Some(ScheduledStopReason::WallClockBudget);
    Ok(())
}

fn sort_notes(notes: &mut [SkippedCandidate]) {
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
}

// Fetch the scheduled definition through the installed scheduled context,
// rebuild with the unchanged source-asserted rules plus #193 experiment fields,
// and emit the graph, skip sidecar, and source attribution after collection.
fn scheduled_search_write_parquet_inner(
    out_dir: &str,
    definition: &ScheduledDefinition,
    state_dir: Option<&str>,
) -> Result<ScheduledCollectionResult, String> {
    guard_output_not_committed_fixtures(out_dir, "collect-search scheduled")?;
    let mut state = prepare_scheduled_state(definition, state_dir)?;
    seed_seen_ids(&mut state);
    let retrieved_at = scheduled_retrieved_at()?;
    if !state.pinned_ready {
        // Pinned sources stay fail-closed: budget and transport trouble before
        // the crawl plan is staged aborts without producing a partial bundle.
        let pinned_entries = pinned_pins(&state.pins_dir, &retrieved_at)?;
        state.pinned_entries = pinned_entries;
        state.pinned_ready = true;
        state.save_checkpoint()?;
    }

    collect_datasets(&mut state, &definition.hf_datasets, &retrieved_at)?;
    if state.stop_reason.is_none() {
        collect_models(&mut state, &definition.hf_models, &retrieved_at)?;
    }
    if state.stop_reason.is_none() {
        collect_repositories(&mut state, &definition.github_repositories, &retrieved_at)?;
    }
    if state.stop_reason.is_none() {
        collect_menagerie(&mut state, &definition.mujoco_menagerie, &retrieved_at)?;
    }
    finish_fatal_wall_clock(&mut state)?;

    let stop_reason = state.stop_reason.unwrap_or(ScheduledStopReason::Complete);
    state.stop_reason = Some(stop_reason);
    state.save_checkpoint()?;

    let mut entries = state.pinned_entries.clone();
    entries.extend(state.entries.clone());
    materialize_referenced_robots(&state.referenced_robots, &retrieved_at, &mut entries);
    ensure_unique_ids(&entries)?;
    write_pin(&state.pins_dir, "manifest.json", &pins_manifest(entries))?;

    let mut notes = state.notes.clone();
    sort_notes(&mut notes);
    let doc = rebuild_scheduled_document(&state.pins_dir, &mut notes)?;
    sort_notes(&mut notes);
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
    write_attribution_file(out_dir, &table_rows(&nodes))?;
    Ok(ScheduledCollectionResult {
        #[cfg(test)]
        notes,
        stop_reason,
    })
}

#[cfg(test)]
pub(crate) fn scheduled_search_write_parquet(
    out_dir: &str,
) -> Result<Vec<SkippedCandidate>, String> {
    let definition = load_committed_scheduled()?;
    scheduled_search_write_parquet_inner(out_dir, &definition, None)
        .map(|result| result.notes)
        .map_err(scheduled_redact_error)
}

#[cfg(test)]
pub(crate) fn scheduled_search_write_parquet_with_definition(
    out_dir: &str,
    definition: &ScheduledDefinition,
) -> Result<Vec<SkippedCandidate>, String> {
    scheduled_search_write_parquet_inner(out_dir, definition, None)
        .map(|result| result.notes)
        .map_err(scheduled_redact_error)
}

pub(crate) fn scheduled_search_write_parquet_with_state(
    out_dir: &str,
    definition: &ScheduledDefinition,
    state_dir: Option<&str>,
) -> Result<ScheduledCollectionResult, String> {
    scheduled_search_write_parquet_inner(out_dir, definition, state_dir)
        .map_err(scheduled_redact_error)
}
