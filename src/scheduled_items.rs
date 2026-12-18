use crate::json::{obj, string_value, Json, Parser};
use crate::live::{fetch_bytes, response_sha, write_pin, write_pin_bytes};
use crate::robot_profile::ROBOT_PROFILES;
use crate::scheduled::{ScheduledQuery, ScheduledStopReason};
use crate::scheduled_checkpoint::{
    listing_key, ScheduledRunState, GITHUB_REPOSITORIES_SOURCE, HF_DATASETS_SOURCE,
    HF_MODELS_SOURCE,
};
use crate::scheduled_fetch::{
    clear_wall_clock_fatal_error, is_invalid_utf8_error, is_oversized_error, is_timeout_error,
    is_transient_transport_error, is_wall_clock_budget_error, record_timeout_skip,
    record_transient_transport_skip, record_unavailable_item_skip, scheduled_context_failure,
    scheduled_fetch_item_text, scheduled_wall_clock_exceeded, unavailable_hf_item_status,
    unavailable_hf_metadata_status,
};
use crate::scheduled_pages::{fetch_listing_pages, ListingPages};
use crate::scheduled_parallel::{scheduled_fetch_window_size, scheduled_try_map};
use crate::search::{
    fetch_repository, github_repositories_query_url, github_repository_entries, hf_dataset_entries,
    hf_datasets_query_url, repo_pins, FetchOutcome,
};
use crate::skipped::{dataset_skip, SkipReason, SkippedCandidate};

#[derive(Default)]
struct ScheduledItemOutcome {
    item_id: String,
    entry: Option<Json>,
    notes: Vec<SkippedCandidate>,
    text_pins: Vec<(String, String)>,
    byte_pins: Vec<(String, Vec<u8>)>,
    robot_ids: Vec<&'static str>,
}

impl ScheduledItemOutcome {
    fn note_for(id: &str, note: SkippedCandidate) -> Self {
        Self {
            item_id: id.to_owned(),
            notes: vec![note],
            ..Self::default()
        }
    }
}

fn note_outcome(id: &str, url: &str, reason: SkipReason) -> Result<ScheduledItemOutcome, String> {
    Ok(ScheduledItemOutcome::note_for(
        id,
        SkippedCandidate::new(id, url, reason)?,
    ))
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
    note_outcome(id, url, reason)
}

fn unavailable_item_outcome(id: &str, url: &str) -> Result<ScheduledItemOutcome, String> {
    record_unavailable_item_skip(url)?;
    note_outcome(id, url, SkipReason::UnavailableRemoteItem)
}

fn optional_metadata<T>(result: Result<T, String>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.contains("HTTP status 404") => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn wall_clock_error(state: &mut ScheduledRunState, error: &str) -> bool {
    if !is_wall_clock_budget_error(error) {
        return false;
    }
    clear_wall_clock_fatal_error();
    state.stop_reason = Some(ScheduledStopReason::WallClockBudget);
    true
}

pub(crate) fn note_target_if_reached(state: &mut ScheduledRunState) {
    if state.target_reached() {
        state.stop_reason = Some(ScheduledStopReason::TargetCount);
    }
}

pub(crate) fn boundary_stop(state: &mut ScheduledRunState) -> bool {
    if state.stop_reason.is_some() {
        return true;
    }
    if scheduled_wall_clock_exceeded() {
        state.stop_reason = Some(ScheduledStopReason::WallClockBudget);
        return true;
    }
    if state.target_reached() {
        state.stop_reason = Some(ScheduledStopReason::TargetCount);
        return true;
    }
    false
}

fn fatal_unless_wall_clock() -> Result<(), String> {
    match scheduled_context_failure() {
        Some(error) if is_wall_clock_budget_error(&error) => Ok(()),
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn record_item_outcome(
    outcome: ScheduledItemOutcome,
    state: &mut ScheduledRunState,
    source: &str,
) -> Result<(), String> {
    fatal_unless_wall_clock()?;
    let item_id = outcome.item_id.clone();
    state.notes.extend(outcome.notes);
    state
        .referenced_robots
        .extend(outcome.robot_ids.into_iter().map(str::to_owned));
    for (relative, contents) in outcome.text_pins {
        write_pin(&state.pins_dir, &relative, &contents)?;
    }
    for (relative, contents) in outcome.byte_pins {
        write_pin_bytes(&state.pins_dir, &relative, &contents)?;
    }
    if let Some(entry) = outcome.entry {
        state.entries.push(entry);
    }
    if !item_id.is_empty() {
        state.mark_resolved(source, &item_id);
    }
    note_target_if_reached(state);
    Ok(())
}

fn record_truncation(
    state: &mut ScheduledRunState,
    id: String,
    url: &str,
    truncated: bool,
) -> Result<(), String> {
    if truncated {
        state
            .notes
            .push(SkippedCandidate::new(id, url, SkipReason::SearchTruncated)?);
    }
    Ok(())
}

fn dataset_robot_profile(info_raw: &str) -> Option<&'static str> {
    let info = Parser::new(info_raw).parse().ok()?;
    let robot_type = info.get("robot_type").and_then(Json::as_str)?;
    crate::robot_profile::profile_for_robot_type(robot_type).map(|profile| profile.id)
}

pub(crate) fn record_readme_robot_profiles(readme: &str, state: &mut ScheduledRunState) {
    for profile in ROBOT_PROFILES {
        if profile.names_text(readme) {
            state.referenced_robots.insert(profile.id.to_owned());
        }
    }
}

fn dataset_outcome(repo: &str, retrieved_at: &str) -> Result<ScheduledItemOutcome, String> {
    let api_url = format!("https://huggingface.co/api/datasets/{repo}");
    let api_body = match scheduled_fetch_item_text(&api_url) {
        Err(error) if is_invalid_utf8_error(&error) => {
            return note_outcome(repo, &api_url, SkipReason::InvalidUtf8RemoteFile);
        }
        Err(error) if retryable_transport_error(&error) => {
            return transport_item_outcome(repo, &api_url, &error);
        }
        Err(error) if is_oversized_error(&error) => {
            return note_outcome(repo, &api_url, SkipReason::OversizedRemoteFile);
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
    if let Some(error) =
        scheduled_context_failure().filter(|error| !is_wall_clock_budget_error(error))
    {
        return Err(error);
    }
    let invalid_utf8_metadata_url = [(&card_result, &card_url), (&info_result, &info_url)]
        .into_iter()
        .find_map(|(result, url)| match result {
            Err(error) if is_invalid_utf8_error(error) => Some(url),
            _ => None,
        });
    if let Some(url) = invalid_utf8_metadata_url {
        return note_outcome(repo, url, SkipReason::InvalidUtf8RemoteFile);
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
        return note_outcome(repo, url, SkipReason::OversizedRemoteFile);
    }
    let card = optional_metadata(card_result)?;
    let info = optional_metadata(info_result)?;
    let tasks_url =
        format!("https://huggingface.co/datasets/{repo}/resolve/{sha}/meta/tasks.parquet");
    let mut outcome = ScheduledItemOutcome {
        item_id: repo.to_owned(),
        ..ScheduledItemOutcome::default()
    };
    let tasks_result = fetch_bytes(&tasks_url);
    if let Some(error) =
        scheduled_context_failure().filter(|error| !is_wall_clock_budget_error(error))
    {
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
        return Ok(ScheduledItemOutcome::note_for(repo, skip));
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

fn fetch_query_listing(
    state: &mut ScheduledRunState,
    source: &str,
    query: &ScheduledQuery,
    url: &str,
    parse: impl Fn(&str, &str) -> Result<Vec<String>, String>,
    truncation_id: String,
) -> Result<Option<ListingPages>, String> {
    if boundary_stop(state) {
        return Ok(None);
    }
    let key = listing_key(source, &query.query, query.limit);
    if let Some(pages) = state.discovered_listings.get(&key) {
        return Ok(Some(pages.clone()));
    }
    let pages = match fetch_listing_pages(url, query.limit, parse) {
        Ok(pages) => pages,
        Err(error) if wall_clock_error(state, &error) => return Ok(None),
        Err(error) => return Err(error),
    };
    record_truncation(state, truncation_id, url, pages.truncated)?;
    state.discovered_listings.insert(key, pages.clone());
    state.save_checkpoint()?;
    Ok(Some(pages))
}

fn pending_items(state: &mut ScheduledRunState, source: &str, ids: Vec<String>) -> Vec<String> {
    let mut pending = Vec::new();
    for id in ids {
        if state.is_resolved(source, &id) {
            continue;
        }
        if !state.seen.insert(id.clone()) {
            continue;
        }
        pending.push(id);
    }
    pending
}

fn collect_windowed_items<F>(
    state: &mut ScheduledRunState,
    source: &str,
    ids: Vec<String>,
    work: F,
) -> Result<(), String>
where
    F: Fn(usize, &String) -> Result<ScheduledItemOutcome, String> + Sync,
{
    let pending = pending_items(state, source, ids);
    if boundary_stop(state) {
        return Ok(());
    }
    let window_size = scheduled_fetch_window_size();
    let mut offset = 0;
    while offset < pending.len() {
        if boundary_stop(state) {
            break;
        }
        let remaining = state
            .max_items
            .map(|max_items| max_items.saturating_sub(state.collected_items()));
        if remaining == Some(0) {
            state.stop_reason = Some(ScheduledStopReason::TargetCount);
            break;
        }
        let mut take = window_size.min(pending.len() - offset);
        if let Some(remaining) = remaining {
            take = take.min(remaining);
        }
        let window = &pending[offset..offset + take];
        let outcomes = scheduled_try_map(window, |index, item| work(offset + index, item));
        let mut failure = None;
        for outcome in outcomes {
            match outcome {
                Ok(outcome) => record_item_outcome(outcome, state, source)?,
                Err(error) if is_wall_clock_budget_error(&error) => {
                    // Keep recording siblings that finished before the stop.
                    failure.get_or_insert(error);
                }
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        offset += take;
        state.save_checkpoint()?;
        if let Some(error) = failure {
            if wall_clock_error(state, &error) {
                state.save_checkpoint()?;
                break;
            }
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) fn collect_datasets(
    state: &mut ScheduledRunState,
    queries: &[ScheduledQuery],
    retrieved_at: &str,
) -> Result<(), String> {
    for query in queries {
        let url = hf_datasets_query_url(&query.query, query.limit);
        let Some(pages) = fetch_query_listing(
            state,
            HF_DATASETS_SOURCE,
            query,
            &url,
            hf_dataset_entries,
            format!("huggingface/datasets?search={}", query.query),
        )?
        else {
            break;
        };
        collect_windowed_items(state, HF_DATASETS_SOURCE, pages.entries, |_, repo| {
            dataset_outcome(repo, retrieved_at)
        })?;
        if state.stop_reason.is_some() {
            break;
        }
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
        return note_outcome(
            id,
            &format!("https://huggingface.co/{id}"),
            SkipReason::MissingMetadataFile,
        );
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
        item_id: id.to_owned(),
        entry: Some(entry),
        text_pins: vec![(card_pin, card)],
        ..ScheduledItemOutcome::default()
    })
}

fn model_item_outcome(id: &str, retrieved_at: &str) -> Result<ScheduledItemOutcome, String> {
    let api_url = format!("https://huggingface.co/api/models/{id}");
    let api_body = match scheduled_fetch_item_text(&api_url) {
        Err(error) if is_invalid_utf8_error(&error) => {
            return note_outcome(id, &api_url, SkipReason::InvalidUtf8RemoteFile);
        }
        Err(error) if retryable_transport_error(&error) => {
            return transport_item_outcome(id, &api_url, &error);
        }
        Err(error) if is_oversized_error(&error) => {
            return note_outcome(id, &api_url, SkipReason::OversizedRemoteFile);
        }
        Err(error) if unavailable_hf_item_status(&api_url, &error) => {
            return unavailable_item_outcome(id, &api_url);
        }
        result => result?,
    };
    let sha = response_sha(&api_url, &api_body)?;
    let card_url = format!("https://huggingface.co/{id}/resolve/{sha}/README.md");
    let card_result = scheduled_fetch_item_text(&card_url);
    if let Some(error) =
        scheduled_context_failure().filter(|error| !is_wall_clock_budget_error(error))
    {
        return Err(error);
    }
    let card = match card_result {
        Err(error) if is_invalid_utf8_error(&error) => {
            return note_outcome(id, &card_url, SkipReason::InvalidUtf8RemoteFile);
        }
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
}

pub(crate) fn collect_models(
    state: &mut ScheduledRunState,
    queries: &[ScheduledQuery],
    retrieved_at: &str,
) -> Result<(), String> {
    for query in queries {
        let url = format!(
            "https://huggingface.co/api/models?search={}&limit={}&sort=downloads&direction=-1",
            crate::search::encode_query(&query.query),
            query.limit
        );
        let Some(pages) = fetch_query_listing(
            state,
            HF_MODELS_SOURCE,
            query,
            &url,
            hf_dataset_entries,
            format!("huggingface/models?search={}", query.query),
        )?
        else {
            break;
        };
        collect_windowed_items(state, HF_MODELS_SOURCE, pages.entries, |_, id| {
            model_item_outcome(id, retrieved_at)
        })?;
        if state.stop_reason.is_some() {
            break;
        }
    }
    Ok(())
}

fn record_fetch_outcome(
    outcome: FetchOutcome,
    state: &mut ScheduledRunState,
    source: &str,
    item_id: &str,
) -> Result<(), String> {
    match outcome {
        FetchOutcome::Node { entry, pins } => {
            for (relative, contents) in pins {
                write_pin(&state.pins_dir, &relative, &contents)?;
            }
            state.entries.push(entry);
        }
        FetchOutcome::Note(note) => state.notes.push(note),
    }
    state.mark_resolved(source, item_id);
    note_target_if_reached(state);
    Ok(())
}

fn url_in_invalid_error<'a>(error: &'a str, fallback: &'a str) -> &'a str {
    for prefix in ["error: '", "error: cannot fetch '"] {
        if let Some(rest) = error.strip_prefix(prefix) {
            if let Some(end) = rest.find('\'') {
                return &rest[..end];
            }
        }
    }
    fallback
}

fn github_error_url<'a>(full_name: &str, error: &'a str) -> Option<&'a str> {
    let url = url_in_invalid_error(error, "");
    let prefix = format!("https://api.github.com/repos/{full_name}/");
    url.starts_with(&prefix).then_some(url)
}

fn github_endpoint_url(full_name: &str, endpoint: &str, url: &str) -> bool {
    let prefix = format!("https://api.github.com/repos/{full_name}/{endpoint}");
    url.strip_prefix(&prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('?'))
}

fn http_status(error: &str) -> Option<u16> {
    let marker = "HTTP status ";
    let start = error.rfind(marker)? + marker.len();
    error[start..].split_whitespace().next()?.parse().ok()
}

fn record_repository_skip(
    state: &mut ScheduledRunState,
    full_name: &str,
    url: &str,
    reason: SkipReason,
) -> Result<(), String> {
    state
        .notes
        .push(SkippedCandidate::new(full_name, url, reason)?);
    state.mark_resolved(GITHUB_REPOSITORIES_SOURCE, full_name);
    state.save_checkpoint()
}

pub(crate) fn collect_repositories(
    state: &mut ScheduledRunState,
    queries: &[ScheduledQuery],
    retrieved_at: &str,
) -> Result<(), String> {
    for query in queries {
        let url = github_repositories_query_url(&query.query, query.limit);
        let Some(pages) = fetch_query_listing(
            state,
            GITHUB_REPOSITORIES_SOURCE,
            query,
            &url,
            github_repository_entries,
            format!("github/repositories?q={}", query.query),
        )?
        else {
            break;
        };
        for full_name in pages.entries {
            if boundary_stop(state) {
                break;
            }
            if state.is_resolved(GITHUB_REPOSITORIES_SOURCE, &full_name) {
                continue;
            }
            if !state.seen.insert(full_name.clone()) {
                continue;
            }
            let fetched = match fetch_repository(&full_name) {
                Err(error) if is_invalid_utf8_error(&error) => {
                    let fallback = format!("https://github.com/{full_name}");
                    let url = url_in_invalid_error(&error, &fallback);
                    state.notes.push(SkippedCandidate::new(
                        &full_name,
                        url,
                        SkipReason::InvalidUtf8RemoteFile,
                    )?);
                    state.mark_resolved(GITHUB_REPOSITORIES_SOURCE, &full_name);
                    state.save_checkpoint()?;
                    continue;
                }
                Err(error) if wall_clock_error(state, &error) => break,
                Err(error) => {
                    let Some(url) = github_error_url(&full_name, &error) else {
                        return Err(error);
                    };
                    let readme_endpoint = github_endpoint_url(&full_name, "readme", url);
                    let head_endpoint = github_endpoint_url(&full_name, "commits/HEAD", url);
                    let status = http_status(&error);
                    if readme_endpoint && status == Some(404) {
                        record_repository_skip(
                            state,
                            &full_name,
                            url,
                            SkipReason::MissingMetadataFile,
                        )?;
                        continue;
                    }
                    let unavailable = (readme_endpoint && matches!(status, Some(401 | 403)))
                        || (head_endpoint && matches!(status, Some(401 | 403 | 404)));
                    if unavailable {
                        record_unavailable_item_skip(url)?;
                        record_repository_skip(
                            state,
                            &full_name,
                            url,
                            SkipReason::UnavailableRemoteItem,
                        )?;
                        continue;
                    }
                    return Err(error);
                }
                Ok(fetched) => fetched,
            };
            // The repository itself was fetched; a sibling wall-clock stop is
            // handled at the next item boundary after recording it.
            if let Some(error) =
                scheduled_context_failure().filter(|error| !is_wall_clock_budget_error(error))
            {
                return Err(error);
            }
            record_readme_robot_profiles(&fetched.readme, state);
            record_fetch_outcome(
                repo_pins(&fetched, retrieved_at),
                state,
                GITHUB_REPOSITORIES_SOURCE,
                &full_name,
            )?;
            state.save_checkpoint()?;
        }
        if state.stop_reason.is_some() {
            break;
        }
    }
    Ok(())
}
