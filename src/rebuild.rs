use std::fs;

use crate::conflict::{conflict_json, ClaimEvidenceKind, ConflictClaim};
use crate::front_matter::{
    apache_license, card_datasets, card_license, derivation_commits, overview_commit,
    push_license_fields,
};
use crate::json::{obj, serialize_snapshot, string_value, text, Json, Parser};
use crate::parquet::read_tasks_parquet;
use crate::robot_profile::{
    matching_name_profiles, profile_by_id, profile_for_robot_type, RobotProfile,
};
use crate::sha256::hex_digest;
use crate::skipped::{SkipReason, SkippedCandidate};

// ---- rebuild: the snapshot reconstructed from pinned public metadata ----
//
// `rebuild` reads only the local files a pins directory lists and writes the
// snapshot back out with `serialize_snapshot`, the same canonical bytes `emit`
// writes: no clock, no randomness, no network, and the pins are never written.
// The manifest lists each node's identity fields (id, kind, label, source_url,
// retrieved_at, and the info.json or README URL a node records) in snapshot
// order and names the local card, info.json, README, and LICENSE files the
// recorded properties were read from. Every license, codebase_version,
// robot_type, format, upstream SHA, and cited dataset in the output is
// extracted from those pinned bytes, so a changed pin changes the rebuild and
// a missing one fails it.

// The Robots the manifest lists, to which source-stated assertions attach.
// The manifest must list at least one Robot node, because rebuild never invents one.
struct PinnedRobot<'a> {
    id: &'a str,
}

fn manifest_robots(entries: &[Json]) -> Result<Vec<PinnedRobot<'_>>, String> {
    let mut robots = Vec::new();
    for entry in entries {
        let Some(id) = entry.get("id").and_then(Json::as_str) else {
            continue;
        };
        if entry.get("kind").and_then(Json::as_str) != Some("Robot") {
            continue;
        }
        text(entry, "source_url", &format!("Robot '{id}'"))?;
        robots.push(PinnedRobot { id });
    }
    if robots.is_empty() {
        return Err(
            "error: the manifest lists no Robot node for the pinned assertions to attach to"
                .to_owned(),
        );
    }
    Ok(robots)
}

// The repository a GitHub tree URL points at, the `owner/name` a README link
// names when it cites that repository.
fn github_repo(source_url: &str) -> &str {
    let rest = source_url
        .strip_prefix("https://github.com/")
        .unwrap_or(source_url);
    rest.split("/tree/").next().unwrap_or(rest)
}

// The bare repository name of a GitHub tree URL: `mujoco_menagerie` for the
// Menagerie asset pin.
fn github_repo_name(source_url: &str) -> &str {
    github_repo(source_url)
        .rsplit('/')
        .next()
        .unwrap_or(source_url)
}

// The `owner/name` a Hugging Face dataset URL points at, as the repository
// name a robot-type conflict's subject carries.
fn dataset_repo_name(source_url: &str) -> &str {
    match source_url.rsplit_once("/datasets/") {
        Some((_, name)) => name.trim_end_matches('/'),
        None => source_url,
    }
}

// Every Dataset the manifest lists, as the repository name a model card's
// front matter must cite to assert a `derived_from` edge to that node.
struct PinnedDataset {
    repo: String,
    id: String,
}

fn manifest_datasets(entries: &[Json]) -> Result<Vec<PinnedDataset>, String> {
    let mut datasets = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if entry.get("kind").and_then(Json::as_str) != Some("Dataset") {
            continue;
        }
        let name = match entry.get("id").and_then(Json::as_str) {
            Some(id) => format!("node '{id}'"),
            None => format!("manifest node #{}", index + 1),
        };
        let id = text(entry, "id", &name)?.to_owned();
        let source_url = text(entry, "source_url", &name)?;
        datasets.push(PinnedDataset {
            repo: dataset_repo_name(source_url).to_owned(),
            id,
        });
    }
    Ok(datasets)
}

// One README line states the asset describes a robot when it carries the whole
// word "description" and any of that robot profile's name spellings.
fn states_robot_description(line: &str, profile: &RobotProfile) -> bool {
    line.split(|character: char| !character.is_ascii_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case("description"))
        && profile.names_text(line)
}

fn overview_commit_for_robots<'a>(
    readme: &'a str,
    robots: &[PinnedRobot<'_>],
) -> (Option<&'a str>, Option<&'static str>) {
    let mut first_model_file = None;
    for robot in robots {
        let Some(profile) = profile_by_id(robot.id) else {
            continue;
        };
        for model_file in profile.overview_model_files {
            if first_model_file.is_none() {
                first_model_file = Some(*model_file);
            }
            if let Some(commit) = overview_commit(readme, model_file) {
                return (Some(commit), Some(*model_file));
            }
        }
    }
    (None, first_model_file)
}

// One pinned file, read out of the pins directory exactly as committed.
fn read_pin(pins_dir: &str, relative: &str) -> Result<String, String> {
    let path = format!("{pins_dir}/{relative}");
    fs::read_to_string(&path)
        .map_err(|error| format!("error: cannot read pinned file '{path}': {error}"))
}

// A Dataset node from its manifest entry plus the pinned card and info.json.
// The license is normalised to SPDX from the card's front-matter value
// (with the raw upstream value kept in license_raw) and the
// codebase_version the info.json's own string; a declared robot_type that
// matches a configured robot profile asserts a `uses` edge to that Robot when
// the manifest lists it, while a dataset whose own name implies a different
// configured robot profile records a `dataset-robot-type` disagreement rather
// than inventing an assertion. A manifest entry without a `card` reads
// no license: the recorded properties stay what the pinned files alone
// assert. The scene conditions the info.json states (fps with its raw
// number text and typed numeric column, camera keys, action and state
// names and shapes) are ingested onto the node, asserted by the
// info.json the manifest records as that dataset's info_json_url.
fn clamp_short(value: &str) -> String {
    value.trim().chars().take(256).collect()
}

fn non_negative_integer_str(value: &Json) -> Option<&str> {
    let Json::Num(number) = value else {
        return None;
    };
    number
        .parse::<i64>()
        .ok()
        .filter(|parsed| *parsed >= 0)
        .map(|_| number.as_str())
}

fn task_node_id(dataset_id: &str, task_index: usize) -> String {
    let digest = hex_digest(dataset_id.as_bytes());
    let short = digest.get(..12).unwrap_or(&digest);
    format!("task:{short}:{task_index}")
}

struct RebuildOutput<'a> {
    include_experiment_metadata: bool,
    extra_nodes: &'a mut Vec<Json>,
    edges: &'a mut Vec<Json>,
    conflicts: &'a mut Vec<Json>,
    notes: Option<&'a mut Vec<SkippedCandidate>>,
}

fn rebuild_dataset(
    pins_dir: &str,
    entry: &Json,
    name: &str,
    robots: &[PinnedRobot<'_>],
    out: &mut RebuildOutput<'_>,
) -> Result<Json, String> {
    let id = text(entry, "id", name)?;
    let label = text(entry, "label", name)?;
    let source_url = text(entry, "source_url", name)?;
    let retrieved_at = text(entry, "retrieved_at", name)?;
    let info_json_url = text(entry, "info_json_url", name)?;
    let info_path = text(entry, "info_json", name)?;
    let info_raw = read_pin(pins_dir, info_path)?;
    let info = Parser::new(&info_raw).parse().map_err(|error| {
        format!("error: invalid pinned info.json '{pins_dir}/{info_path}': {error}")
    })?;

    let mut fields = vec![
        ("id", string_value(id)),
        ("label", string_value(label)),
        ("kind", string_value("Dataset")),
        ("source_url", string_value(source_url)),
        ("retrieved_at", string_value(retrieved_at)),
    ];
    // The card is optional: a recorded pin with no README card asserts no
    // license, and none is invented for it.
    match entry.get("card") {
        None => {}
        Some(Json::Str(card_path)) => {
            let card = read_pin(pins_dir, card_path)?;
            push_license_fields(&mut fields, card_license(&card));
        }
        Some(_) => {
            return Err(format!("error: {name} has a 'card' that is not a string"));
        }
    }
    fields.push(("info_json_url", string_value(info_json_url)));
    if let Some(version) = info.get("codebase_version").and_then(Json::as_str) {
        fields.push(("codebase_version", string_value(version)));
    }
    for (property, value) in crate::conditions::ingest_fields(&info) {
        fields.push((property, string_value(&value)));
    }
    if out.include_experiment_metadata {
        if let Some(robot_type) = info
            .get("robot_type")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            fields.push(("robot_type", string_value(&clamp_short(robot_type))));
        }
        if let Some(total_episodes) = info
            .get("total_episodes")
            .and_then(non_negative_integer_str)
        {
            fields.push(("total_episodes", Json::Num(total_episodes.to_owned())));
        }
        if let Some(total_tasks) = info.get("total_tasks").and_then(non_negative_integer_str) {
            fields.push(("total_tasks", Json::Num(total_tasks.to_owned())));
        }
        if let (Some(tasks_path), Some(tasks_url)) = (
            entry.get("tasks_parquet").and_then(Json::as_str),
            entry.get("tasks_parquet_url").and_then(Json::as_str),
        ) {
            let full_path = format!("{pins_dir}/{tasks_path}");
            if let Ok(tasks) = read_tasks_parquet(&full_path) {
                fields.push(("tasks_parquet_url", string_value(tasks_url)));
                for (task_index, task_label) in tasks {
                    let task_id = task_node_id(id, task_index);
                    out.extra_nodes.push(obj(vec![
                        ("id", string_value(&task_id)),
                        ("label", string_value(&task_label)),
                        ("kind", string_value("Task")),
                        ("source_url", string_value(tasks_url)),
                        ("retrieved_at", string_value(retrieved_at)),
                    ]));
                    out.edges.push(obj(vec![
                        ("from", string_value(id)),
                        ("to", string_value(&task_id)),
                        ("relation", string_value("has_task")),
                        ("asserting_source", string_value(tasks_url)),
                        ("retrieved_at", string_value(retrieved_at)),
                    ]));
                }
            }
        }
    }

    if let Some(robot_type) = info.get("robot_type").and_then(Json::as_str) {
        let declared_profile = profile_for_robot_type(robot_type);
        if let Some(profile) = declared_profile {
            if let Some(robot) = robots.iter().find(|robot| robot.id == profile.id) {
                out.edges.push(obj(vec![
                    ("from", string_value(id)),
                    ("to", string_value(robot.id)),
                    ("relation", string_value("uses")),
                    ("asserting_source", string_value(info_json_url)),
                    ("retrieved_at", string_value(retrieved_at)),
                ]));
            }
        } else if out.include_experiment_metadata && !robot_type.trim().is_empty() {
            if let Some(skip_notes) = out.notes.as_deref_mut() {
                skip_notes.push(SkippedCandidate::new(
                    id,
                    info_json_url,
                    SkipReason::UnconfirmedRobotType,
                )?);
            }
        }
        if declared_profile.is_some() {
            for named_profile in matching_name_profiles(source_url, label) {
                if declared_profile.is_some_and(|profile| profile.id == named_profile.id) {
                    continue;
                }
                out.conflicts.push(conflict_json(
                    "dataset-robot-type",
                    &format!("robot type of {}", dataset_repo_name(source_url)),
                    &[
                        ConflictClaim {
                            value: format!(
                                "{} (repository name implies {})",
                                named_profile.id, named_profile.id
                            ),
                            source_url: source_url.to_owned(),
                            evidence_kind: ClaimEvidenceKind::InferredFromName,
                        },
                        ConflictClaim {
                            value: format!(
                                "{robot_type} (meta/info.json declares robot_type {robot_type})"
                            ),
                            source_url: info_json_url.to_owned(),
                            evidence_kind: ClaimEvidenceKind::DeclaredStructuredField,
                        },
                    ],
                ));
            }
        }
    }
    Ok(obj(fields))
}

// A Model node from its manifest entry plus the pinned README card. The
// license is normalised to SPDX from the card's front-matter value (with the
// raw upstream value kept in license_raw). The card
// asserts a `derived_from` edge to each Dataset the manifest lists whose
// repository it names in its front matter — no name, or a name no manifest
// Dataset carries, asserts nothing — and each edge's asserting_source is the
// card's blob URL the manifest records, so a derivation is asserted only
// where a public source states it. No weights are read, ever.
fn rebuild_model(
    pins_dir: &str,
    entry: &Json,
    name: &str,
    datasets: &[PinnedDataset],
    edges: &mut Vec<Json>,
) -> Result<Json, String> {
    let id = text(entry, "id", name)?;
    let label = text(entry, "label", name)?;
    let source_url = text(entry, "source_url", name)?;
    let retrieved_at = text(entry, "retrieved_at", name)?;
    let card_url = text(entry, "card_url", name)?;
    let card = read_pin(pins_dir, text(entry, "card", name)?)?;

    let mut fields = vec![
        ("id", string_value(id)),
        ("label", string_value(label)),
        ("kind", string_value("Model")),
        ("source_url", string_value(source_url)),
        ("retrieved_at", string_value(retrieved_at)),
    ];
    push_license_fields(&mut fields, card_license(&card));

    let named = card_datasets(&card);
    for dataset in datasets {
        if !named.contains(&dataset.repo.as_str()) {
            continue;
        }
        edges.push(obj(vec![
            ("from", string_value(id)),
            ("to", string_value(&dataset.id)),
            ("relation", string_value("derived_from")),
            ("asserting_source", string_value(card_url)),
            ("retrieved_at", string_value(retrieved_at)),
        ]));
    }
    Ok(obj(fields))
}

// A Robot node from its manifest entry plus the optional pinned LICENSE file:
// the license is recorded only when the pinned text states one.
fn rebuild_robot(
    pins_dir: &str,
    entry: &Json,
    name: &str,
    allow_missing_license: bool,
) -> Result<Json, String> {
    let id = text(entry, "id", name)?;
    let label = text(entry, "label", name)?;
    let source_url = text(entry, "source_url", name)?;
    let retrieved_at = text(entry, "retrieved_at", name)?;

    let mut fields = vec![
        ("id", string_value(id)),
        ("label", string_value(label)),
        ("kind", string_value("Robot")),
        ("source_url", string_value(source_url)),
        ("retrieved_at", string_value(retrieved_at)),
    ];
    match entry.get("license_file") {
        Some(Json::Str(license_path)) => {
            let license_text = read_pin(pins_dir, license_path)?;
            push_license_fields(&mut fields, apache_license(&license_text));
        }
        None if allow_missing_license => {}
        _ => {
            let license_text = read_pin(pins_dir, text(entry, "license_file", name)?)?;
            push_license_fields(&mut fields, apache_license(&license_text));
        }
    }
    Ok(obj(fields))
}

// A SimulationAsset node from its manifest entry plus the pinned README and
// LICENSE file. The README states the format (MJCF or URDF) and the license.
// Its Overview-linked commit and MJCF derivation source commit are separate
// facts, each asserted by the README URL the manifest records. Only the
// derivation source is the upstream commit; two different derivation source
// citations are the recorded disagreement, neither picked as a winner. One
// citation form without the other fails the rebuild. A README line containing
// the whole word "description" and a robot profile's name spelling asserts
// `describes` in prose, recorded on the node and grounded in the README URL
// the manifest records.
fn rebuild_simulation_asset(
    pins_dir: &str,
    entry: &Json,
    name: &str,
    robots: &[PinnedRobot<'_>],
    edges: &mut Vec<Json>,
    conflicts: &mut Vec<Json>,
) -> Result<Json, String> {
    let id = text(entry, "id", name)?;
    let label = text(entry, "label", name)?;
    let source_url = text(entry, "source_url", name)?;
    let retrieved_at = text(entry, "retrieved_at", name)?;
    let readme = read_pin(pins_dir, text(entry, "readme", name)?)?;

    let mut license = None;
    if let Some(license_path) = entry.get("license_file").and_then(Json::as_str) {
        license = apache_license(&read_pin(pins_dir, license_path)?);
    }
    if license.is_none() {
        license = apache_license(&readme);
    }
    // The same kind of source-stated evidence the Menagerie rule reads: the
    // README states the asset's format — MJCF first, then URDF — and the
    // search admits a repository only on that evidence plus a configured robot
    // profile name, so both spellings can appear on a widened slice.
    let stated_format = if readme.contains("MJCF") {
        Some("MJCF")
    } else if readme.contains("URDF") {
        Some("URDF")
    } else {
        None
    };

    let mut fields = vec![
        ("id", string_value(id)),
        ("label", string_value(label)),
        ("kind", string_value("SimulationAsset")),
        ("source_url", string_value(source_url)),
        ("retrieved_at", string_value(retrieved_at)),
    ];
    push_license_fields(&mut fields, license);
    if let Some(asset_format) = stated_format {
        fields.push(("format", string_value(asset_format)));
    }

    for robot in robots {
        let Some(profile) = profile_by_id(robot.id) else {
            continue;
        };
        if readme
            .lines()
            .any(|line| states_robot_description(line, profile))
        {
            let readme_url = text(entry, "readme_url", name)?;
            if !fields
                .iter()
                .any(|(key, _)| *key == "describes_evidence_kind")
            {
                fields.push((
                    "describes_evidence_kind",
                    string_value(ClaimEvidenceKind::StatedInProse.as_str()),
                ));
                fields.push(("describes_asserting_source", string_value(readme_url)));
            }
            edges.push(obj(vec![
                ("from", string_value(id)),
                ("to", string_value(robot.id)),
                ("relation", string_value("describes")),
                ("asserting_source", string_value(readme_url)),
                ("retrieved_at", string_value(retrieved_at)),
            ]));
        }
    }

    // The Overview link and derivation citations describe different commits.
    // Record both with their asserting README, but compare only derivation
    // citations with one another: two different derivation sources remain a
    // disagreement. A README that cites neither marker (a search-fetched
    // URDF asset's page, say) asserts neither property; one marker without
    // the other is exactly the missing citation that fails the rebuild.
    let (overview, expected_model_file) = overview_commit_for_robots(&readme, robots);
    let derivations = derivation_commits(&readme);
    match (overview, derivations.as_slice()) {
        (None, []) => {}
        (Some(_), []) => {
            return Err(format!(
                "error: {name}'s pinned README does not name a commit SHA at MJCF derivation step 1"
            ));
        }
        (None, _) => {
            let model_file = expected_model_file.unwrap_or("model XML");
            return Err(format!(
                "error: {name}'s pinned README does not link '{model_file}' at an upstream commit"
            ));
        }
        (Some(overview), derivations) => {
            let readme_url = text(entry, "readme_url", name)?;
            fields.push(("overview_commit", string_value(overview)));
            fields.push(("overview_commit_asserting_source", string_value(readme_url)));

            let mut unique = Vec::new();
            for commit in derivations {
                if !unique.contains(commit) {
                    unique.push(*commit);
                }
            }
            if let [upstream] = unique.as_slice() {
                fields.push(("upstream_commit", string_value(upstream)));
                fields.push(("upstream_commit_asserting_source", string_value(readme_url)));
            } else {
                let subject = match stated_format {
                    Some(asset_format) => format!(
                        "upstream commit of {} {id} {asset_format}",
                        github_repo_name(source_url)
                    ),
                    None => format!("upstream commit of {} {id}", github_repo_name(source_url)),
                };
                let claims: Vec<ConflictClaim> = unique
                    .iter()
                    .enumerate()
                    .map(|(index, commit)| ConflictClaim {
                        value: format!("{commit} (MJCF derivation step {})", index + 1),
                        source_url: readme_url.to_owned(),
                        evidence_kind: ClaimEvidenceKind::StatedInProse,
                    })
                    .collect();
                conflicts.push(conflict_json(
                    "menagerie-upstream-commit",
                    &subject,
                    &claims,
                ));
            }
        }
    }
    Ok(obj(fields))
}

// `rebuild` reads the manifest, walks its nodes in order, and writes the
// reconstructed snapshot with `serialize_snapshot`. It reads only files the
// manifest lists under the pins directory, adds no clock or randomness, and
// writes only the output path, so two runs on the same pins are
// byte-identical. Like `emit`, success prints nothing and every error leaves
// no output file behind. `live` reuses the same rules through
// `rebuild_document`, so no linkability or conflict judgement lives anywhere
// else.
pub(crate) fn rebuild_snapshot(pins_dir: &str, output_path: &str) -> Result<String, String> {
    let doc = rebuild_document(pins_dir)?;
    let out = serialize_snapshot(&doc);
    fs::write(output_path, out)
        .map_err(|error| format!("error: cannot write snapshot '{output_path}': {error}"))?;
    Ok(String::new())
}

// The snapshot document the rebuild rules produce for one pins directory.
pub(crate) fn rebuild_document(pins_dir: &str) -> Result<Json, String> {
    rebuild_document_with_options(pins_dir, false, None)
}

// The snapshot document the scheduled collection rebuilds, including #193
// experiment metadata (`robot_type`, `total_episodes`, `total_tasks`,
// `tasks_parquet_url`, `Task` nodes, `has_task` edges) and recording
// unconfirmed `robot_type` values in `notes` without guessing a Robot link.
pub(crate) fn rebuild_scheduled_document(
    pins_dir: &str,
    notes: &mut Vec<SkippedCandidate>,
) -> Result<Json, String> {
    rebuild_document_with_options(pins_dir, true, Some(notes))
}

fn rebuild_document_with_options(
    pins_dir: &str,
    include_experiment_metadata: bool,
    mut notes: Option<&mut Vec<SkippedCandidate>>,
) -> Result<Json, String> {
    let manifest_path = format!("{pins_dir}/manifest.json");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|error| format!("error: cannot read pins manifest '{manifest_path}': {error}"))?;
    let manifest = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid pins manifest '{manifest_path}': {error}"))?;
    let entries = manifest
        .get("nodes")
        .and_then(Json::as_arr)
        .ok_or_else(|| {
            format!("error: pins manifest '{manifest_path}' is missing a 'nodes' array")
        })?;
    let robots = manifest_robots(entries)?;
    let datasets = manifest_datasets(entries)?;

    let mut nodes: Vec<Json> = Vec::new();
    let mut extra_nodes: Vec<Json> = Vec::new();
    let mut edges: Vec<Json> = Vec::new();
    let mut conflicts: Vec<Json> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let name = match entry.get("id").and_then(Json::as_str) {
            Some(id) => format!("node '{id}'"),
            None => format!("manifest node #{}", index + 1),
        };
        let node = match text(entry, "kind", &name)? {
            "Dataset" => {
                let mut out = RebuildOutput {
                    include_experiment_metadata,
                    extra_nodes: &mut extra_nodes,
                    edges: &mut edges,
                    conflicts: &mut conflicts,
                    notes: notes.as_deref_mut(),
                };
                rebuild_dataset(pins_dir, entry, &name, &robots, &mut out)?
            }
            "Model" => rebuild_model(pins_dir, entry, &name, &datasets, &mut edges)?,
            "Robot" => rebuild_robot(pins_dir, entry, &name, include_experiment_metadata)?,
            "SimulationAsset" => rebuild_simulation_asset(
                pins_dir,
                entry,
                &name,
                &robots,
                &mut edges,
                &mut conflicts,
            )?,
            other => {
                return Err(format!(
                    "error: {name} has kind '{other}', which the rebuild rules do not cover"
                ))
            }
        };
        nodes.push(node);
    }
    nodes.extend(extra_nodes);

    let doc = obj(vec![
        ("nodes", Json::Arr(nodes)),
        ("edges", Json::Arr(edges)),
        ("conflicts", Json::Arr(conflicts)),
    ]);
    Ok(doc)
}
