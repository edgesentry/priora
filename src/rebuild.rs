use std::fs;

use crate::front_matter::{
    apache_license, card_datasets, card_license, normalize_license, overview_commit,
    step_one_commit,
};
use crate::json::{obj, serialize_snapshot, string_value, text, Json, Parser};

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

// The robot the pinned assertions attach their edges to. Both edge rules
// below say which robot that is; the manifest must list it as a Robot node,
// because the rebuild never invents one.
const SO101_ROBOT_ID: &str = "SO-101";

// The Robot the manifest lists, with the GitHub repository its source_url
// points at — what a SimulationAsset README links when it describes the
// robot (TheRobotStudio/SO-ARM100 for the committed pins).
struct PinnedRobot<'a> {
    id: &'a str,
    repo: &'a str,
}

fn manifest_robot(entries: &[Json]) -> Result<PinnedRobot<'_>, String> {
    for entry in entries {
        let Some(id) = entry.get("id").and_then(Json::as_str) else {
            continue;
        };
        if id != SO101_ROBOT_ID || entry.get("kind").and_then(Json::as_str) != Some("Robot") {
            continue;
        }
        let source_url = text(entry, "source_url", &format!("Robot '{id}'"))?;
        return Ok(PinnedRobot {
            id,
            repo: github_repo(source_url),
        });
    }
    Err(format!(
        "error: the manifest lists no Robot '{SO101_ROBOT_ID}' for the pinned assertions to attach to"
    ))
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
// name a robot-type conflict's subject carries: `lerobot/svla_so101_pickplace`
// for the dataset 1 pin.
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

// Does a text name SO-101 in either of its spellings, `so101` or
// `so-101`, case folded? One matcher serves every rule that reads a
// name — the dataset rule below, the repository admission rule, and the
// dispute-edge rule — so the spellings cannot drift apart again.
pub(crate) fn names_so101_text(text: &str) -> bool {
    let lowered = text.to_lowercase();
    lowered.contains("so101") || lowered.contains("so-101")
}

// Does the dataset's own name — repository URL or label — say so101, in
// either spelling? The same rule the conflict recording uses, so a
// dispute edge the widened answer follows only ever reaches a node whose
// own name says so101.
pub(crate) fn names_so101(source_url: &str, label: &str) -> bool {
    names_so101_text(source_url) || names_so101_text(label)
}

// Record normalised `license` (when the raw upstream string maps to a known
// SPDX identifier) and `license_raw` (the raw upstream string for provenance).
fn push_license_fields(fields: &mut Vec<(&'static str, Json)>, raw: Option<&str>) {
    let Some(raw) = raw else {
        return;
    };
    if let Some(normalized) = normalize_license(raw) {
        fields.push(("license", string_value(normalized)));
    }
    fields.push(("license_raw", string_value(raw)));
}

// One pinned file, read out of the pins directory exactly as committed.
fn read_pin(pins_dir: &str, relative: &str) -> Result<String, String> {
    let path = format!("{pins_dir}/{relative}");
    fs::read_to_string(&path)
        .map_err(|error| format!("error: cannot read pinned file '{path}': {error}"))
}

// A Dataset node from its manifest entry plus the pinned card and info.json.
// The license is the card's front-matter value exactly as written and the
// codebase_version the info.json's own string; a robot_type of
// so101_follower asserts a `uses` edge to the Robot, a robot_type of
// so100_follower asserts nothing, and a so100_follower on a dataset whose
// own name says so101 — in either spelling — is the recorded
// disagreement, not an assertion.
fn rebuild_dataset(
    pins_dir: &str,
    entry: &Json,
    name: &str,
    robot: &PinnedRobot<'_>,
    edges: &mut Vec<Json>,
    conflicts: &mut Vec<Json>,
) -> Result<Json, String> {
    let id = text(entry, "id", name)?;
    let label = text(entry, "label", name)?;
    let source_url = text(entry, "source_url", name)?;
    let retrieved_at = text(entry, "retrieved_at", name)?;
    let info_json_url = text(entry, "info_json_url", name)?;
    let card = read_pin(pins_dir, text(entry, "card", name)?)?;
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
    push_license_fields(&mut fields, card_license(&card));
    fields.push(("info_json_url", string_value(info_json_url)));
    if let Some(version) = info.get("codebase_version").and_then(Json::as_str) {
        fields.push(("codebase_version", string_value(version)));
    }

    if let Some(robot_type) = info.get("robot_type").and_then(Json::as_str) {
        if robot_type == "so101_follower" {
            edges.push(obj(vec![
                ("from", string_value(id)),
                ("to", string_value(robot.id)),
                ("relation", string_value("uses")),
                ("asserting_source", string_value(info_json_url)),
            ]));
        }
        if robot_type == "so100_follower" && names_so101(source_url, label) {
            conflicts.push(obj(vec![
                ("id", string_value("dataset-robot-type")),
                (
                    "subject",
                    string_value(&format!("robot type of {}", dataset_repo_name(source_url))),
                ),
                ("status", string_value("unresolved")),
                (
                    "claims",
                    Json::Arr(vec![
                        obj(vec![
                            (
                                "value",
                                string_value("SO-101 (repository name implies SO-101)"),
                            ),
                            ("source_url", string_value(source_url)),
                        ]),
                        obj(vec![
                            (
                                "value",
                                string_value(&format!(
                                    "{robot_type} (meta/info.json declares robot_type {robot_type})"
                                )),
                            ),
                            ("source_url", string_value(info_json_url)),
                        ]),
                    ]),
                ),
            ]));
        }
    }
    Ok(obj(fields))
}

// A Model node from its manifest entry plus the pinned README card. The
// license is the card's front-matter value exactly as written. The card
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
        ]));
    }
    Ok(obj(fields))
}

// A Robot node from its manifest entry plus the pinned LICENSE file: the
// license is recorded only when the pinned text states one.
fn rebuild_robot(pins_dir: &str, entry: &Json, name: &str) -> Result<Json, String> {
    let id = text(entry, "id", name)?;
    let label = text(entry, "label", name)?;
    let source_url = text(entry, "source_url", name)?;
    let retrieved_at = text(entry, "retrieved_at", name)?;
    let license_text = read_pin(pins_dir, text(entry, "license_file", name)?)?;

    let mut fields = vec![
        ("id", string_value(id)),
        ("label", string_value(label)),
        ("kind", string_value("Robot")),
        ("source_url", string_value(source_url)),
        ("retrieved_at", string_value(retrieved_at)),
    ];
    push_license_fields(&mut fields, apache_license(&license_text));
    Ok(obj(fields))
}

// A SimulationAsset node from its manifest entry plus the pinned README and
// LICENSE file. The README states the format (MJCF or URDF) and the license;
// when it carries the Menagerie derivation citations, its Overview link and
// MJCF derivation step 1 must each name the upstream commit the description
// derives from — one README citing two different commits is the recorded
// disagreement, neither picked as a winner, and one citation without the
// other fails the rebuild. When the README names the Robot and links the
// Robot's own repository, it `describes` that Robot, asserted by the tree
// URL the manifest records.
fn rebuild_simulation_asset(
    pins_dir: &str,
    entry: &Json,
    name: &str,
    robot: &PinnedRobot<'_>,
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
    // search admits a repository only on that evidence plus a name for
    // SO-101, so both spellings can appear on a widened slice.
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

    if readme.contains("The Robot Studio SO101 robot") && readme.contains(robot.repo) {
        edges.push(obj(vec![
            ("from", string_value(id)),
            ("to", string_value(robot.id)),
            ("relation", string_value("describes")),
            ("asserting_source", string_value(source_url)),
        ]));
    }

    // The Menagerie derivation citations: a README that links
    // so101_new_calib.xml at an upstream commit and names a commit SHA at
    // MJCF derivation step 1 cites the derivation twice, and two different
    // SHAs on one page are the recorded disagreement — neither picked as a
    // winner. A README that cites neither marker (a search-fetched URDF
    // asset's page, say) asserts no derivation pair, so there is no
    // disagreement to record and no citation to require; one marker
    // without the other is exactly the missing citation that fails the
    // rebuild.
    let overview = overview_commit(&readme, "so101_new_calib.xml");
    let step_one = step_one_commit(&readme);
    match (overview, step_one) {
        (None, None) => {}
        (Some(overview), Some(step_one)) => {
            if overview != step_one {
                let readme_url = text(entry, "readme_url", name)?;
                let subject = match stated_format {
                    Some(asset_format) => format!(
                        "upstream commit of {} {id} {asset_format}",
                        github_repo_name(source_url)
                    ),
                    None => format!("upstream commit of {} {id}", github_repo_name(source_url)),
                };
                conflicts.push(obj(vec![
                    ("id", string_value("menagerie-upstream-commit")),
                    ("subject", string_value(&subject)),
                    ("status", string_value("unresolved")),
                    (
                        "claims",
                        Json::Arr(vec![
                            obj(vec![
                                (
                                    "value",
                                    string_value(&format!(
                                        "{overview} (Overview link to so101_new_calib.xml)"
                                    )),
                                ),
                                ("source_url", string_value(readme_url)),
                            ]),
                            obj(vec![
                                (
                                    "value",
                                    string_value(&format!(
                                        "{step_one} (MJCF derivation step 1)"
                                    )),
                                ),
                                ("source_url", string_value(readme_url)),
                            ]),
                        ]),
                    ),
                ]));
            }
        }
        (None, Some(_)) => {
            return Err(format!(
                "error: {name}'s pinned README does not link 'so101_new_calib.xml' at an upstream commit"
            ))
        }
        (Some(_), None) => {
            return Err(format!(
                "error: {name}'s pinned README does not name a commit SHA at MJCF derivation step 1"
            ))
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
    let robot = manifest_robot(entries)?;
    let datasets = manifest_datasets(entries)?;

    let mut nodes: Vec<Json> = Vec::new();
    let mut edges: Vec<Json> = Vec::new();
    let mut conflicts: Vec<Json> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let name = match entry.get("id").and_then(Json::as_str) {
            Some(id) => format!("node '{id}'"),
            None => format!("manifest node #{}", index + 1),
        };
        let node = match text(entry, "kind", &name)? {
            "Dataset" => {
                rebuild_dataset(pins_dir, entry, &name, &robot, &mut edges, &mut conflicts)?
            }
            "Model" => rebuild_model(pins_dir, entry, &name, &datasets, &mut edges)?,
            "Robot" => rebuild_robot(pins_dir, entry, &name)?,
            "SimulationAsset" => rebuild_simulation_asset(
                pins_dir,
                entry,
                &name,
                &robot,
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

    let doc = obj(vec![
        ("nodes", Json::Arr(nodes)),
        ("edges", Json::Arr(edges)),
        ("conflicts", Json::Arr(conflicts)),
    ]);
    Ok(doc)
}
