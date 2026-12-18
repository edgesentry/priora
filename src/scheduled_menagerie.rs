use crate::json::{obj, string_value, text, Json, Parser};
use crate::live::{fetch_text, response_sha, write_pin};
use crate::scheduled::ScheduledMenagerie;
use crate::scheduled_checkpoint::{listing_key, ScheduledRunState, MUJOCO_MENAGERIE_SOURCE};
use crate::scheduled_fetch::{
    is_invalid_utf8_error, is_wall_clock_budget_error, scheduled_context_failure,
};
use crate::scheduled_items::{
    boundary_stop, note_target_if_reached, record_readme_robot_profiles, wall_clock_error,
};
use crate::scheduled_pages::ListingPages;
use crate::search::{asset_admission, safe_repository_id, Admission};
use crate::skipped::{SkipReason, SkippedCandidate};

// ---- MuJoCo Menagerie asset collection ----
//
// The menagerie crawl lists the repository's asset directories once at one
// pinned revision, then fetches each asset's README and LICENSE at that
// revision. Listing and per-item progress checkpoint exactly like the
// dataset, model, and repository crawls; a fetched directory is never
// re-fetched on resume.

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
        if name.starts_with('.') || name == crate::scheduled::PINNED_MENAGERIE_ASSET {
            continue;
        }
        safe_repository_id(name, url)?;
        dirs.push(name.to_owned());
    }
    Ok(dirs)
}

fn decode_menagerie_entries(
    entries: &[String],
    path: &str,
) -> Result<Vec<(String, String)>, String> {
    let mut decoded = Vec::new();
    for entry in entries {
        let Some((dir, sha)) = entry.rsplit_once('@') else {
            return Err(format!(
                "error: invalid cached MuJoCo Menagerie entry '{entry}' in scheduled checkpoint '{path}'"
            ));
        };
        decoded.push((dir.to_owned(), sha.to_owned()));
    }
    Ok(decoded)
}

fn menagerie_listing(
    state: &mut ScheduledRunState,
    menagerie: &ScheduledMenagerie,
) -> Result<Option<Vec<(String, String)>>, String> {
    let key = listing_key(
        MUJOCO_MENAGERIE_SOURCE,
        &menagerie.repository,
        menagerie.limit,
    );
    if let Some(pages) = state.discovered_listings.get(&key) {
        return decode_menagerie_entries(&pages.entries, "checkpoint.json").map(Some);
    }
    if boundary_stop(state) {
        return Ok(None);
    }
    let repo = &menagerie.repository;
    let head_url = format!("https://api.github.com/repos/{repo}/commits/HEAD");
    let head = match fetch_text(&head_url) {
        Err(error) if wall_clock_error(state, &error) => return Ok(None),
        result => result?,
    };
    let sha = response_sha(&head_url, &head)?;
    let contents_url = format!("https://api.github.com/repos/{repo}/contents");
    let listing = match fetch_text(&contents_url) {
        Err(error) if wall_clock_error(state, &error) => return Ok(None),
        result => result?,
    };
    let dirs = menagerie_asset_dirs(&listing, &contents_url)?;
    let truncated = dirs.len() > menagerie.limit;
    let encoded: Vec<String> = dirs
        .iter()
        .take(menagerie.limit)
        .map(|dir| format!("{dir}@{sha}"))
        .collect();
    state.discovered_listings.insert(
        key.clone(),
        ListingPages {
            entries: encoded,
            truncated,
        },
    );
    state.save_checkpoint()?;
    let pages = &state.discovered_listings[&key];
    decode_menagerie_entries(&pages.entries, "checkpoint.json").map(Some)
}

pub(crate) fn collect_menagerie(
    state: &mut ScheduledRunState,
    menagerie: &ScheduledMenagerie,
    retrieved_at: &str,
) -> Result<(), String> {
    let repo = &menagerie.repository;
    let Some(dirs) = menagerie_listing(state, menagerie)? else {
        return Ok(());
    };
    for (dir, sha) in dirs {
        if boundary_stop(state) {
            break;
        }
        if state.is_resolved(MUJOCO_MENAGERIE_SOURCE, &dir) {
            continue;
        }
        if !state.seen.insert(dir.clone()) {
            continue;
        }
        let readme_raw_url =
            format!("https://raw.githubusercontent.com/{repo}/{sha}/{dir}/README.md");
        let license_raw_url =
            format!("https://raw.githubusercontent.com/{repo}/{sha}/{dir}/LICENSE");
        let tree_url = format!("https://github.com/{repo}/tree/{sha}/{dir}");
        let readme_blob_url = format!("https://github.com/{repo}/blob/{sha}/{dir}/README.md");
        let readme = match fetch_text(&readme_raw_url) {
            Err(error) if is_invalid_utf8_error(&error) => {
                state.notes.push(SkippedCandidate::new(
                    &dir,
                    &readme_blob_url,
                    SkipReason::InvalidUtf8RemoteFile,
                )?);
                state.mark_resolved(MUJOCO_MENAGERIE_SOURCE, &dir);
                state.save_checkpoint()?;
                continue;
            }
            Err(error) if wall_clock_error(state, &error) => break,
            Err(_) => {
                state.notes.push(SkippedCandidate::new(
                    &dir,
                    &tree_url,
                    SkipReason::MissingMetadataFile,
                )?);
                state.mark_resolved(MUJOCO_MENAGERIE_SOURCE, &dir);
                state.save_checkpoint()?;
                continue;
            }
            Ok(readme) => readme,
        };
        let license = match fetch_text(&license_raw_url) {
            Err(error) if wall_clock_error(state, &error) => break,
            result => result.ok(),
        };
        // The asset README was fetched; a wall-clock stop is handled at the
        // next asset boundary after recording this asset.
        if let Some(error) =
            scheduled_context_failure().filter(|error| !is_wall_clock_budget_error(error))
        {
            return Err(error);
        }
        let format = match asset_admission(&readme) {
            Admission::Asset(format) => format,
            Admission::NoName => {
                state.notes.push(SkippedCandidate::new(
                    &dir,
                    &readme_blob_url,
                    SkipReason::UnconfirmedRobotType,
                )?);
                state.mark_resolved(MUJOCO_MENAGERIE_SOURCE, &dir);
                state.save_checkpoint()?;
                continue;
            }
            Admission::NoFormat => {
                state.notes.push(SkippedCandidate::new(
                    &dir,
                    &readme_blob_url,
                    SkipReason::UnsupportedRepoType,
                )?);
                state.mark_resolved(MUJOCO_MENAGERIE_SOURCE, &dir);
                state.save_checkpoint()?;
                continue;
            }
        };
        record_readme_robot_profiles(&readme, state);
        let readme_pin = format!("search/menagerie/{dir}/README.md");
        let license_pin = format!("search/menagerie/{dir}/LICENSE");
        write_pin(&state.pins_dir, &readme_pin, &readme)?;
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
            write_pin(&state.pins_dir, &license_pin, &license_text)?;
            fields.push(("license_file", string_value(&license_pin)));
        }
        fields.push(("readme_url", string_value(&readme_blob_url)));
        state.entries.push(obj(fields));
        state.mark_resolved(MUJOCO_MENAGERIE_SOURCE, &dir);
        note_target_if_reached(state);
        state.save_checkpoint()?;
    }
    Ok(())
}
