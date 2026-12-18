use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::json::{serialize_snapshot, Json, Parser};
use crate::live::TempDirGuard;
use crate::scheduled::{ScheduledDefinition, ScheduledStopReason};
use crate::scheduled_pages::ListingPages;
use crate::sha256::hex_digest;
use crate::skipped::SkippedCandidate;

pub(crate) const HF_DATASETS_SOURCE: &str = "hf_datasets";
pub(crate) const HF_MODELS_SOURCE: &str = "hf_models";
pub(crate) const GITHUB_REPOSITORIES_SOURCE: &str = "github_repositories";
pub(crate) const MUJOCO_MENAGERIE_SOURCE: &str = "mujoco_menagerie";

const CHECKPOINT_FILE: &str = "checkpoint.json";
const CHECKPOINT_SCHEMA_VERSION: &str = "1";
static NEXT_STATE_TEMP: AtomicUsize = AtomicUsize::new(0);
static NEXT_CHECKPOINT_TEMP: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn listing_key(source: &str, query: &str, limit: usize) -> String {
    format!("{source}:{query}:{limit}")
}

pub(crate) fn item_key(source: &str, id: &str) -> String {
    format!("{source}:{id}")
}

fn number(value: usize) -> Json {
    Json::Num(value.to_string())
}

fn text(value: &str) -> Json {
    Json::Str(value.to_owned())
}

fn string_array(values: impl IntoIterator<Item = String>) -> Json {
    Json::Arr(values.into_iter().map(Json::Str).collect())
}

fn query_json(query: &crate::scheduled::ScheduledQuery) -> Json {
    Json::Obj(vec![
        ("query".to_owned(), text(&query.query)),
        ("limit".to_owned(), number(query.limit)),
    ])
}

fn queries_json(queries: &[crate::scheduled::ScheduledQuery]) -> Json {
    Json::Arr(queries.iter().map(query_json).collect())
}

// The resume identity is the crawl plan itself: sources, queries, limits,
// budgets, and caps. The target item count is deliberately absent so a later
// invocation may widen, narrow, or omit it without invalidating fetched data.
fn canonical_definition(definition: &ScheduledDefinition) -> Json {
    Json::Obj(vec![
        ("request_cap".to_owned(), number(definition.request_cap)),
        (
            "wall_clock_budget_secs".to_owned(),
            Json::Num(definition.wall_clock_budget_secs.to_string()),
        ),
        (
            "hf_request_cap".to_owned(),
            number(definition.hf_request_cap),
        ),
        (
            "github_request_cap".to_owned(),
            number(definition.github_request_cap),
        ),
        (
            "huggingface".to_owned(),
            Json::Obj(vec![
                ("datasets".to_owned(), queries_json(&definition.hf_datasets)),
                ("models".to_owned(), queries_json(&definition.hf_models)),
            ]),
        ),
        (
            "github".to_owned(),
            Json::Obj(vec![(
                "repositories".to_owned(),
                queries_json(&definition.github_repositories),
            )]),
        ),
        (
            "mujoco_menagerie".to_owned(),
            Json::Obj(vec![
                (
                    "request_cap".to_owned(),
                    number(definition.mujoco_menagerie.request_cap),
                ),
                (
                    "repository".to_owned(),
                    text(&definition.mujoco_menagerie.repository),
                ),
                (
                    "limit".to_owned(),
                    number(definition.mujoco_menagerie.limit),
                ),
            ]),
        ),
    ])
}

pub(crate) fn scheduled_definition_sha256(definition: &ScheduledDefinition) -> String {
    hex_digest(serialize_snapshot(&canonical_definition(definition)).as_bytes())
}

struct CheckpointData {
    pinned_ready: bool,
    pinned_entries: Vec<Json>,
    discovered_listings: BTreeMap<String, ListingPages>,
    resolved_items: BTreeSet<String>,
    entries: Vec<Json>,
    notes: Vec<SkippedCandidate>,
    referenced_robots: BTreeSet<String>,
}

impl CheckpointData {
    fn empty() -> Self {
        Self {
            pinned_ready: false,
            pinned_entries: Vec::new(),
            discovered_listings: BTreeMap::new(),
            resolved_items: BTreeSet::new(),
            entries: Vec::new(),
            notes: Vec::new(),
            referenced_robots: BTreeSet::new(),
        }
    }
}

pub(crate) struct ScheduledRunState {
    pub(crate) pins_dir: String,
    pub(crate) max_items: Option<usize>,
    pub(crate) pinned_ready: bool,
    pub(crate) pinned_entries: Vec<Json>,
    pub(crate) discovered_listings: BTreeMap<String, ListingPages>,
    pub(crate) resolved_items: BTreeSet<String>,
    pub(crate) entries: Vec<Json>,
    pub(crate) notes: Vec<SkippedCandidate>,
    pub(crate) referenced_robots: BTreeSet<String>,
    pub(crate) seen: BTreeSet<String>,
    pub(crate) stop_reason: Option<ScheduledStopReason>,
    state_dir: Option<String>,
    definition_sha256: String,
    _temp_guard: Option<TempDirGuard>,
}

impl ScheduledRunState {
    pub(crate) fn collected_items(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn target_reached(&self) -> bool {
        self.max_items
            .is_some_and(|max_items| self.collected_items() >= max_items)
    }

    pub(crate) fn is_resolved(&self, source: &str, id: &str) -> bool {
        self.resolved_items.contains(&item_key(source, id))
    }

    pub(crate) fn mark_resolved(&mut self, source: &str, id: &str) {
        self.resolved_items.insert(item_key(source, id));
    }

    pub(crate) fn save_checkpoint(&mut self) -> Result<(), String> {
        let Some(state_dir) = &self.state_dir else {
            return Ok(());
        };
        fs::create_dir_all(state_dir).map_err(|error| {
            format!("error: cannot create scheduled state directory '{state_dir}': {error}")
        })?;
        let checkpoint = format!("{state_dir}/{CHECKPOINT_FILE}");
        let serial = NEXT_CHECKPOINT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temporary = format!("{checkpoint}.tmp.{}.{serial}", std::process::id());
        let raw = serialize_snapshot(&self.checkpoint_json());
        let write_result = (|| {
            let mut file = fs::File::create(&temporary).map_err(|error| {
                format!("error: cannot write scheduled checkpoint '{temporary}': {error}")
            })?;
            file.write_all(raw.as_bytes()).map_err(|error| {
                format!("error: cannot write scheduled checkpoint '{temporary}': {error}")
            })?;
            file.sync_all().map_err(|error| {
                format!("error: cannot sync scheduled checkpoint '{temporary}': {error}")
            })?;
            fs::rename(&temporary, &checkpoint).map_err(|error| {
                format!(
                    "error: cannot replace scheduled checkpoint '{checkpoint}' atomically: {error}"
                )
            })?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        write_result
    }

    fn checkpoint_json(&self) -> Json {
        let listings = self
            .discovered_listings
            .iter()
            .map(|(key, pages)| {
                (
                    key.clone(),
                    Json::Obj(vec![
                        (
                            "entries".to_owned(),
                            string_array(pages.entries.iter().cloned()),
                        ),
                        ("truncated".to_owned(), Json::Bool(pages.truncated)),
                    ]),
                )
            })
            .collect();
        let notes = self
            .notes
            .iter()
            .map(|note| {
                Json::Obj(vec![
                    ("id".to_owned(), text(&note.id)),
                    ("source_url".to_owned(), text(&note.source_url)),
                    ("reason".to_owned(), text(note.reason.as_str())),
                ])
            })
            .collect();
        let stop_reason = self
            .stop_reason
            .map(ScheduledStopReason::as_str)
            .unwrap_or("in_progress");
        Json::Obj(vec![
            ("schema_version".to_owned(), Json::Num("1".to_owned())),
            (
                "definition_sha256".to_owned(),
                text(&self.definition_sha256),
            ),
            ("stop_reason".to_owned(), text(stop_reason)),
            ("pinned_ready".to_owned(), Json::Bool(self.pinned_ready)),
            (
                "pinned_entries".to_owned(),
                Json::Arr(self.pinned_entries.clone()),
            ),
            ("discovered_listings".to_owned(), Json::Obj(listings)),
            (
                "resolved_items".to_owned(),
                string_array(self.resolved_items.iter().cloned()),
            ),
            ("entries".to_owned(), Json::Arr(self.entries.clone())),
            ("notes".to_owned(), Json::Arr(notes)),
            (
                "referenced_robots".to_owned(),
                string_array(self.referenced_robots.iter().cloned()),
            ),
        ])
    }
}

fn required<'a>(doc: &'a Json, key: &str, path: &str) -> Result<&'a Json, String> {
    doc.get(key)
        .ok_or_else(|| format!("error: invalid scheduled checkpoint '{path}': missing '{key}'"))
}

fn required_bool(doc: &Json, key: &str, path: &str) -> Result<bool, String> {
    match required(doc, key, path)? {
        Json::Bool(value) => Ok(*value),
        _ => Err(format!(
            "error: invalid scheduled checkpoint '{path}': '{key}' is not a boolean"
        )),
    }
}

fn required_array<'a>(doc: &'a Json, key: &str, path: &str) -> Result<&'a [Json], String> {
    required(doc, key, path)?.as_arr().ok_or_else(|| {
        format!("error: invalid scheduled checkpoint '{path}': '{key}' is not an array")
    })
}

fn required_strings(doc: &Json, key: &str, path: &str) -> Result<Vec<String>, String> {
    let mut values = Vec::new();
    for value in required_array(doc, key, path)? {
        let Some(value) = value.as_str() else {
            return Err(format!(
                "error: invalid scheduled checkpoint '{path}': '{key}' contains a non-string"
            ));
        };
        values.push(value.to_owned());
    }
    Ok(values)
}

fn parse_listings(doc: &Json, path: &str) -> Result<BTreeMap<String, ListingPages>, String> {
    let raw = required(doc, "discovered_listings", path)?;
    let Some(object) = raw.as_obj() else {
        return Err(format!(
            "error: invalid scheduled checkpoint '{path}': 'discovered_listings' is not an object"
        ));
    };
    let mut listings = BTreeMap::new();
    for (key, value) in object {
        let entries = required_strings(value, "entries", path)?;
        let truncated = required_bool(value, "truncated", path)?;
        listings.insert(key.clone(), ListingPages { entries, truncated });
    }
    Ok(listings)
}

fn parse_notes(doc: &Json, path: &str) -> Result<Vec<SkippedCandidate>, String> {
    let mut notes = Vec::new();
    for value in required_array(doc, "notes", path)? {
        let id = value.get("id").and_then(Json::as_str);
        let source_url = value.get("source_url").and_then(Json::as_str);
        let reason = value.get("reason").and_then(Json::as_str);
        let (Some(id), Some(source_url), Some(reason)) = (id, source_url, reason) else {
            return Err(format!(
                "error: invalid scheduled checkpoint '{path}': a note lacks id, source_url, or reason strings"
            ));
        };
        let note = SkippedCandidate::from_strings(id, source_url, reason)
            .map_err(|error| format!("error: invalid scheduled checkpoint '{path}': {error}"))?;
        notes.push(note);
    }
    Ok(notes)
}

fn parse_entries(doc: &Json, key: &str, path: &str) -> Result<Vec<Json>, String> {
    let entries = required_array(doc, key, path)?.to_vec();
    for entry in &entries {
        let id = entry.get("id").and_then(Json::as_str);
        let kind = entry.get("kind").and_then(Json::as_str);
        if id.is_none() || kind.is_none() {
            return Err(format!(
                "error: invalid scheduled checkpoint '{path}': an entry in '{key}' lacks id or kind strings"
            ));
        }
    }
    Ok(entries)
}

fn validate_checkpoint_shape(
    doc: &Json,
    path: &str,
    definition_sha256: &str,
) -> Result<CheckpointData, String> {
    match required(doc, "schema_version", path)? {
        Json::Num(version) if version == CHECKPOINT_SCHEMA_VERSION => {}
        _ => {
            return Err(format!(
            "error: invalid scheduled checkpoint '{path}': unsupported schema_version; expected 1"
        ))
        }
    }
    let stored_hash = required(doc, "definition_sha256", path)?
        .as_str()
        .ok_or_else(|| {
            format!(
                "error: invalid scheduled checkpoint '{path}': 'definition_sha256' is not a string"
            )
        })?;
    if stored_hash != definition_sha256 {
        return Err(format!(
            "error: scheduled checkpoint '{path}' belongs to a different scheduled definition; refusing to resume"
        ));
    }
    match required(doc, "stop_reason", path)?.as_str() {
        Some("in_progress" | "complete" | "wall_clock_budget" | "target_count") => {}
        _ => {
            return Err(format!(
                "error: invalid scheduled checkpoint '{path}': unknown stop_reason"
            ))
        }
    }
    let resolved_vec = required_strings(doc, "resolved_items", path)?;
    let resolved_items: BTreeSet<_> = resolved_vec.iter().cloned().collect();
    let mut sorted = resolved_vec.clone();
    sorted.sort();
    sorted.dedup();
    if resolved_vec != sorted {
        return Err(format!(
            "error: invalid scheduled checkpoint '{path}': resolved_items is not sorted and unique"
        ));
    }
    Ok(CheckpointData {
        pinned_ready: required_bool(doc, "pinned_ready", path)?,
        pinned_entries: parse_entries(doc, "pinned_entries", path)?,
        discovered_listings: parse_listings(doc, path)?,
        resolved_items,
        entries: parse_entries(doc, "entries", path)?,
        notes: parse_notes(doc, path)?,
        referenced_robots: required_strings(doc, "referenced_robots", path)?
            .into_iter()
            .collect(),
    })
}

fn safe_pin_relative(relative: &str) -> bool {
    !relative.is_empty()
        && !relative.contains('\\')
        && Path::new(relative)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn pin_values(entry: &Json) -> Vec<&str> {
    let mut pins = Vec::new();
    for key in [
        "card",
        "info_json",
        "tasks_parquet",
        "readme",
        "license_file",
    ] {
        if let Some(relative) = entry.get(key).and_then(Json::as_str) {
            pins.push(relative);
        }
    }
    pins
}

fn pins_exist(pins_dir: &str, entry: &Json) -> bool {
    pin_values(entry)
        .into_iter()
        .all(|relative| safe_pin_relative(relative) && Path::new(pins_dir).join(relative).is_file())
}

fn entry_resolution_key(entry: &Json) -> Option<String> {
    let id = entry.get("id").and_then(Json::as_str)?;
    let kind = entry.get("kind").and_then(Json::as_str)?;
    let source = match kind {
        "Dataset" => HF_DATASETS_SOURCE,
        "Model" => HF_MODELS_SOURCE,
        "SimulationAsset" if id.contains('/') => GITHUB_REPOSITORIES_SOURCE,
        "SimulationAsset" => MUJOCO_MENAGERIE_SOURCE,
        _ => return None,
    };
    Some(item_key(source, id))
}

fn validate_cached_pins(pins_dir: &str, data: &mut CheckpointData) {
    if data.pinned_ready
        && !data
            .pinned_entries
            .iter()
            .all(|entry| pins_exist(pins_dir, entry))
    {
        data.pinned_ready = false;
        data.pinned_entries.clear();
    }

    let mut entries = Vec::new();
    for entry in std::mem::take(&mut data.entries) {
        if pins_exist(pins_dir, &entry) {
            entries.push(entry);
            continue;
        }
        if let Some(key) = entry_resolution_key(&entry) {
            data.resolved_items.remove(&key);
        }
        if let Some(id) = entry.get("id").and_then(Json::as_str) {
            let tasks_note = format!("{id}/meta/tasks.parquet");
            data.notes.retain(|note| note.id != tasks_note);
        }
    }
    data.entries = entries;
}

fn load_checkpoint(
    checkpoint: &str,
    definition_sha256: &str,
) -> Result<Option<CheckpointData>, String> {
    if !Path::new(checkpoint).is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(checkpoint).map_err(|error| {
        format!("error: cannot read scheduled checkpoint '{checkpoint}': {error}")
    })?;
    let doc = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid scheduled checkpoint '{checkpoint}': {error}"))?;
    validate_checkpoint_shape(&doc, checkpoint, definition_sha256).map(Some)
}

pub(crate) fn prepare_scheduled_state(
    definition: &ScheduledDefinition,
    state_dir: Option<&str>,
) -> Result<ScheduledRunState, String> {
    let definition_sha256 = scheduled_definition_sha256(definition);
    let (state_root, pins_dir, temp_guard) = if let Some(state_dir) = state_dir {
        (state_dir.to_owned(), format!("{state_dir}/pins"), None)
    } else {
        let serial = NEXT_STATE_TEMP.fetch_add(1, Ordering::Relaxed);
        let root = format!(
            "{}/priora-scheduled-search-{}-{serial}",
            std::env::temp_dir().display(),
            std::process::id()
        );
        let _ = fs::remove_dir_all(&root);
        (
            root.clone(),
            format!("{root}/pins"),
            Some(TempDirGuard(root)),
        )
    };
    fs::create_dir_all(&pins_dir).map_err(|error| {
        format!("error: cannot create the scheduled pins directory '{pins_dir}': {error}")
    })?;

    let mut data = if state_dir.is_some() {
        load_checkpoint(
            &format!("{state_root}/{CHECKPOINT_FILE}"),
            &definition_sha256,
        )?
        .unwrap_or_else(CheckpointData::empty)
    } else {
        CheckpointData::empty()
    };
    validate_cached_pins(&pins_dir, &mut data);

    Ok(ScheduledRunState {
        pins_dir,
        max_items: definition.max_items,
        pinned_ready: data.pinned_ready,
        pinned_entries: data.pinned_entries,
        discovered_listings: data.discovered_listings,
        resolved_items: data.resolved_items,
        entries: data.entries,
        notes: data.notes,
        referenced_robots: data.referenced_robots,
        seen: BTreeSet::new(),
        stop_reason: None,
        state_dir: state_dir.map(str::to_owned),
        definition_sha256,
        _temp_guard: temp_guard,
    })
}
