use std::collections::{BTreeMap, BTreeSet};

use crate::ask_search::column;
use crate::bundle::{BUNDLE_CELL_LIMIT, LOCAL_OVERLAY_PREFIX};
use crate::conflict::ConditionStatus;
use crate::json::{json_string, Json, Parser};
use crate::parquet::TableRow;

// ---- conditions: local scene premises versus ingested public info.json fields ----
//
// A local overlay may state scene conditions (fps, camera keys, action and
// state names) beside its required pin. The rebuild ingests the same
// premises from each pinned Dataset info.json onto the node, keeping the
// raw source text plus a typed numeric column for fps, and this module
// compares the two sides. Every judgement is deterministic and
// conservative: a name matches only on exact string equality or exact
// equality through the overlay's explicit alias map, a list premise is
// matched only when the local names and the published names are the same
// set (no extra published name, no duplicate local name standing for one
// published name, no partial local list, and an empty local list only
// against an empty published list), a near miss is printed
// as a candidate line under an unconfirmed row, and a premise no recorded
// info.json asserts is unconfirmed with a reason, never matched. No robot
// or dataset id is hard-coded here: every id and value comes from the
// bundle rows and the overlay the caller supplied.

// The premises an overlay may state, in the fixed report order.
pub(crate) const PREMISES: [&str; 4] = ["fps", "camera_keys", "action_names", "state_names"];

// The premises a user may state that no recorded info.json asserts. The
// report always prints them as unconfirmed with a reason.
pub(crate) const UNASSERTED_PREMISES: [&str; 4] =
    ["units", "camera_extrinsics", "joint_ranges", "frames"];

// Every key the conditions object accepts.
const ALLOWED_KEYS: [&str; 9] = [
    "fps",
    "camera_keys",
    "action_names",
    "state_names",
    "aliases",
    "units",
    "camera_extrinsics",
    "joint_ranges",
    "frames",
];

// The node properties the rebuild ingests from a pinned info.json. A Dataset
// row that carries any of them is an ingested dataset for the report.
const INGESTED_PROPERTIES: [&str; 13] = [
    "fps",
    "fps_typed",
    "camera_keys",
    "action_names",
    "action_names_omitted",
    "action_names_count",
    "action_names_bytes",
    "action_shape",
    "state_names",
    "state_names_omitted",
    "state_names_count",
    "state_names_bytes",
    "state_shape",
];

// The parsed `conditions` object of one overlay.
pub(crate) struct Conditions {
    fps: Option<String>,
    camera_keys: Option<Vec<String>>,
    action_names: Option<Vec<String>>,
    state_names: Option<Vec<String>>,
    aliases: BTreeMap<String, String>,
    unasserted: Vec<(String, String)>,
}

impl Conditions {
    // The local names a stated list premise carries.
    fn names(&self, premise: &str) -> Option<&[String]> {
        match premise {
            "camera_keys" => self.camera_keys.as_deref(),
            "action_names" => self.action_names.as_deref(),
            "state_names" => self.state_names.as_deref(),
            _ => None,
        }
    }
}

fn number_text(value: &Json) -> Option<&str> {
    match value {
        Json::Num(number) => Some(number),
        _ => None,
    }
}

// A finite f64 the number text states, or none: the comparison of a numeric
// premise goes through this parse, never through the raw text.
fn typed_number(raw: &str) -> Option<f64> {
    let value: f64 = raw.parse().ok()?;
    value.is_finite().then_some(value)
}

// The typed numeric column text: one rendering per f64, so a number always
// carries the same text whatever form the source wrote it in.
fn typed_number_text(raw: &str) -> Option<String> {
    typed_number(raw).map(|value| format!("{value}"))
}

// One list value as a compact JSON string: the form both the ingested node
// property and a report line use, so the two sides always render alike.
fn json_array_text(elements: &[String]) -> String {
    format!("[{}]", elements.join(","))
}

fn json_string_array_text(names: &[String]) -> String {
    json_array_text(
        &names
            .iter()
            .map(|name| json_string(name))
            .collect::<Vec<_>>(),
    )
}

// A near miss: two names equal after keeping only ASCII letters and digits
// and lowercasing them. One simple deterministic rule, documented in
// `--help` and `priora schema`; a candidate never counts as a match.
fn normalized(name: &str) -> String {
    name.bytes()
        .filter(|byte| byte.is_ascii_alphanumeric())
        .map(|byte| (byte as char).to_ascii_lowercase())
        .collect()
}

// The premises the rebuild reads out of one pinned info.json, as node
// properties in a fixed order. Only a field the info.json asserts is
// returned; the raw fps number keeps the exact source text and fps_typed
// carries the typed numeric column. List values are stored as JSON
// strings. Every value's asserting source is the info.json the manifest
// records as that dataset's info_json_url, the file these fields were read
// from, and the report prints that URL on each row.
pub(crate) fn ingest_fields(info: &Json) -> Vec<(&'static str, String)> {
    let mut fields = Vec::new();
    if let Some(raw) = info.get("fps").and_then(number_text) {
        if let Some(typed) = typed_number_text(raw) {
            fields.push(("fps", raw.to_owned()));
            fields.push(("fps_typed", typed));
        }
    }
    let Some(features) = info.get("features").and_then(Json::as_obj) else {
        return fields;
    };
    let cameras: Vec<String> = features
        .iter()
        .filter(|(_, feature)| {
            matches!(
                feature.get("dtype").and_then(Json::as_str),
                Some("video") | Some("image")
            )
        })
        .map(|(key, _)| key.clone())
        .collect();
    fields.push(("camera_keys", json_string_array_text(&cameras)));
    for (
        names_property,
        shape_property,
        feature_key,
        omitted_property,
        count_property,
        bytes_property,
    ) in [
        (
            "action_names",
            "action_shape",
            "action",
            "action_names_omitted",
            "action_names_count",
            "action_names_bytes",
        ),
        (
            "state_names",
            "state_shape",
            "observation.state",
            "state_names_omitted",
            "state_names_count",
            "state_names_bytes",
        ),
    ] {
        let Some(feature) = features
            .iter()
            .find(|(key, _)| key.as_str() == feature_key)
            .map(|(_, feature)| feature)
        else {
            continue;
        };
        if let Some(names) = string_array(feature.get("names")) {
            let serialized = json_string_array_text(&names);
            if serialized.len() > BUNDLE_CELL_LIMIT {
                fields.push((omitted_property, "true".to_owned()));
                fields.push((count_property, names.len().to_string()));
                fields.push((bytes_property, serialized.len().to_string()));
            } else {
                fields.push((names_property, serialized));
            }
        }
        if let Some(shape) = feature.get("shape").and_then(Json::as_arr) {
            let dims: Vec<String> = shape
                .iter()
                .filter_map(|value| match value {
                    Json::Num(number) => Some(number.clone()),
                    _ => None,
                })
                .collect();
            fields.push((shape_property, json_array_text(&dims)));
        }
    }
    fields
}

fn string_array(value: Option<&Json>) -> Option<Vec<String>> {
    let items = value?.as_arr()?;
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        names.push(item.as_str()?.to_owned());
    }
    Some(names)
}

fn overlay_string_array(value: &Json, key: &str, path: &str) -> Result<Vec<String>, String> {
    string_array(Some(value)).ok_or_else(|| {
        format!("error: overlay '{path}' conditions '{key}' must be an array of strings")
    })
}

// The optional `conditions` object of one overlay: validated strictly, so a
// wrong-typed field is an error the caller reports before anything prints.
pub(crate) fn read_conditions(doc: &Json, path: &str) -> Result<Option<Conditions>, String> {
    let Some(conditions_doc) = doc.get("conditions") else {
        return Ok(None);
    };
    let Some(entries) = conditions_doc.as_obj() else {
        return Err(format!(
            "error: overlay '{path}' field 'conditions' must be a JSON object"
        ));
    };
    for (key, _) in entries {
        if !ALLOWED_KEYS.contains(&key.as_str()) {
            return Err(format!(
                "error: overlay '{path}' conditions has unexpected field '{key}'"
            ));
        }
    }
    let mut conditions = Conditions {
        fps: None,
        camera_keys: None,
        action_names: None,
        state_names: None,
        aliases: BTreeMap::new(),
        unasserted: Vec::new(),
    };
    let mut stated: BTreeMap<String, String> = BTreeMap::new();
    for (key, value) in entries {
        match key.as_str() {
            "fps" => {
                let raw = number_text(value).ok_or_else(|| {
                    format!("error: overlay '{path}' conditions 'fps' must be a JSON number")
                })?;
                if typed_number(raw).is_none() {
                    return Err(format!(
                        "error: overlay '{path}' conditions 'fps' '{raw}' is not a finite number"
                    ));
                }
                conditions.fps = Some(raw.to_owned());
            }
            "camera_keys" => {
                conditions.camera_keys = Some(overlay_string_array(value, key, path)?);
            }
            "action_names" => {
                conditions.action_names = Some(overlay_string_array(value, key, path)?);
            }
            "state_names" => {
                conditions.state_names = Some(overlay_string_array(value, key, path)?);
            }
            "aliases" => {
                let Some(mapping) = value.as_obj() else {
                    return Err(format!(
                        "error: overlay '{path}' conditions 'aliases' must be an object mapping a local name to a published name string"
                    ));
                };
                for (local, published) in mapping {
                    let Some(published) = published.as_str() else {
                        return Err(format!(
                            "error: overlay '{path}' conditions 'aliases' must be an object mapping a local name to a published name string"
                        ));
                    };
                    conditions
                        .aliases
                        .insert(local.clone(), published.to_owned());
                }
            }
            "units" | "camera_extrinsics" | "joint_ranges" | "frames" => {
                let rendered = match value {
                    Json::Str(text) => text.clone(),
                    Json::Num(number) => number.clone(),
                    _ => {
                        return Err(format!(
                        "error: overlay '{path}' conditions '{key}' must be a string or a number"
                    ))
                    }
                };
                stated.insert(key.clone(), rendered);
            }
            other => {
                return Err(format!(
                    "error: overlay '{path}' conditions has unexpected field '{other}'"
                ));
            }
        }
    }
    // The unasserted premises report in their fixed order, whatever order
    // the overlay file listed them in.
    for name in UNASSERTED_PREMISES {
        if let Some(rendered) = stated.remove(name) {
            conditions.unasserted.push((name.to_owned(), rendered));
        }
    }
    Ok(Some(conditions))
}

fn list_edge_cost(
    local_name: &str,
    published_name: &str,
    aliases: &BTreeMap<String, String>,
) -> Option<i64> {
    if published_name == local_name {
        Some(0)
    } else if aliases.get(local_name).map(String::as_str) == Some(published_name) {
        Some(1)
    } else {
        None
    }
}

// Order-independent maximum-cardinality matching between local names (in sorted
// order) and published names, preferring exact matches over alias matches.
fn match_list_names(
    sorted_local: &[&str],
    published: &[String],
    aliases: &BTreeMap<String, String>,
) -> (Vec<Option<usize>>, Vec<bool>) {
    let n = sorted_local.len();
    let m = published.len();
    let mut match_l: Vec<Option<usize>> = vec![None; n];
    let mut match_r: Vec<Option<usize>> = vec![None; m];
    if n == 0 || m == 0 {
        return (match_l, vec![false; m]);
    }
    loop {
        let mut dist_l = vec![i64::MAX; n];
        let mut dist_r = vec![i64::MAX; m];
        let mut prev_r_from_l: Vec<Option<usize>> = vec![None; m];
        let mut prev_l_from_r: Vec<Option<usize>> = vec![None; n];
        for (u, matched) in match_l.iter().enumerate() {
            if matched.is_none() {
                dist_l[u] = 0;
            }
        }
        for _ in 0..(n + m) {
            let mut updated = false;
            for (u, &lname) in sorted_local.iter().enumerate() {
                if dist_l[u] == i64::MAX {
                    continue;
                }
                for (v, pname) in published.iter().enumerate() {
                    if match_l[u] == Some(v) {
                        continue;
                    }
                    let Some(cost) = list_edge_cost(lname, pname, aliases) else {
                        continue;
                    };
                    let cand = dist_l[u] + cost;
                    if cand < dist_r[v] {
                        dist_r[v] = cand;
                        prev_r_from_l[v] = Some(u);
                        updated = true;
                    }
                }
            }
            for (v, matched) in match_r.iter().enumerate() {
                if dist_r[v] == i64::MAX {
                    continue;
                }
                let Some(u) = *matched else {
                    continue;
                };
                let rev_cost = if published[v] == sorted_local[u] {
                    0
                } else {
                    -1
                };
                let cand = dist_r[v] + rev_cost;
                if cand < dist_l[u] {
                    dist_l[u] = cand;
                    prev_l_from_r[u] = Some(v);
                    updated = true;
                }
            }
            if !updated {
                break;
            }
        }
        let best_v = match_r
            .iter()
            .enumerate()
            .filter(|(v, matched)| matched.is_none() && dist_r[*v] < i64::MAX)
            .min_by_key(|(v, _)| (dist_r[*v], *v))
            .map(|(v, _)| v);
        let Some(mut v) = best_v else {
            break;
        };
        while let Some(u) = prev_r_from_l[v] {
            let next_v = prev_l_from_r[u];
            match_l[u] = Some(v);
            match_r[v] = Some(u);
            match next_v {
                Some(pv) => v = pv,
                None => break,
            }
        }
    }
    let claimed = match_r.iter().map(Option::is_some).collect();
    (match_l, claimed)
}

fn is_ingested_dataset(row: &TableRow) -> bool {
    column(row, "kind") == Some("Dataset")
        && INGESTED_PROPERTIES
            .iter()
            .any(|property| column(row, property).is_some())
}

// One premise row for one dataset, in the fixed layout the report documents.
struct Row {
    status: ConditionStatus,
    local: String,
    published: Option<String>,
    reason: Option<String>,
    notes: Vec<String>,
    source: Option<String>,
}

fn render_row(out: &mut String, premise: &str, row: &Row, overlay_id: &str) {
    out.push_str(&format!("    {premise}: {}\n", row.status.as_str()));
    out.push_str(&format!("      local: {}\n", row.local));
    if let Some(published) = &row.published {
        out.push_str(&format!("      published: {published}\n"));
    }
    if let Some(reason) = &row.reason {
        out.push_str(&format!("      reason: {reason}\n"));
    }
    for note in &row.notes {
        out.push_str(note);
    }
    match row.source.as_deref() {
        Some(source) => out.push_str(&format!("      asserting_source: {source}\n")),
        None => out.push_str("      asserting_source: none\n"),
    }
    out.push_str(&format!(
        "      overlay: {LOCAL_OVERLAY_PREFIX}{overlay_id}\n"
    ));
}

fn fps_row(
    row: &TableRow,
    local: &str,
    dataset_id: &str,
    overlay_id: &str,
) -> (ConditionStatus, String) {
    let typed = column(row, "fps_typed");
    let published = typed.and_then(typed_number);
    let local_typed = typed_number(local);
    let (status, published_text, reason) = match (typed, published, local_typed) {
        // The comparison uses the typed values, so a number written 30 and
        // the same number written 30.0 are equal, and a different number is
        // a mismatch.
        (Some(typed), Some(published), Some(local_value)) => {
            let status = if local_value == published {
                ConditionStatus::Matched
            } else {
                ConditionStatus::Mismatched
            };
            let published_text = match column(row, "fps") {
                Some(raw) => format!("{typed} (raw: {raw})"),
                None => typed.to_owned(),
            };
            (status, Some(published_text), None)
        }
        _ => {
            let reason = if column(row, "fps").is_some() {
                "the recorded fps carries no typed numeric column".to_owned()
            } else {
                format!("no recorded info.json asserts fps for {dataset_id}")
            };
            (ConditionStatus::Unconfirmed, None, Some(reason))
        }
    };
    let mut out = String::new();
    render_row(
        &mut out,
        "fps",
        &Row {
            status,
            local: local.to_owned(),
            published: published_text,
            reason,
            notes: Vec::new(),
            source: column(row, "info_json_url").map(str::to_owned),
        },
        overlay_id,
    );
    (status, out)
}

// The stored list value read back into names: the ingested property is a
// JSON string the rebuild wrote, so it always parses; a hand-written table
// whose value does not is unconfirmed, never guessed.
fn stored_names(stored: &str) -> Option<Vec<String>> {
    let parsed = Parser::new(stored).parse().ok()?;
    let items = parsed.as_arr()?;
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        names.push(item.as_str()?.to_owned());
    }
    Some(names)
}

fn omitted_names_reason(premise: &str, row: &TableRow) -> Option<String> {
    let flag = format!("{premise}_omitted");
    if column(row, &flag) != Some("true") {
        return None;
    }
    let count_key = format!("{premise}_count");
    let count = column(row, &count_key)
        .map(|count| format!("; recorded count: {count}"))
        .unwrap_or_default();
    Some(format!(
        "the recorded list was omitted because it exceeded the 2,000-byte limit{count}"
    ))
}

fn names_row(
    premise: &str,
    row: &TableRow,
    local: &[String],
    conditions: &Conditions,
    dataset_id: &str,
    overlay_id: &str,
) -> (ConditionStatus, String) {
    let stored = column(row, premise);
    let mut notes = Vec::new();
    let (status, published, reason) = match stored {
        None => (
            ConditionStatus::Unconfirmed,
            None,
            Some(omitted_names_reason(premise, row).unwrap_or_else(|| {
                format!("no recorded info.json asserts {premise} for {dataset_id}")
            })),
        ),
        Some(stored) => match stored_names(stored) {
            None => (
                ConditionStatus::Unconfirmed,
                Some(stored.to_owned()),
                Some(format!(
                    "the recorded {premise} value is not a readable JSON array of names"
                )),
            ),
            Some(published) => {
                // A list premise is matched only on set equality: after the
                // exact/alias mapping, every local name claims one published
                // name, no published name is claimed twice, and nothing
                // published is left over. An extra published name, a partial
                // local list, two local names standing for one published
                // name, or an empty local list against a non-empty published
                // list is not a match.
                let mut indexed: Vec<(usize, &str)> = local
                    .iter()
                    .enumerate()
                    .map(|(index, name)| (index, name.as_str()))
                    .collect();
                indexed.sort_by(|left, right| left.1.cmp(right.1).then(left.0.cmp(&right.0)));
                let sorted_local: Vec<&str> = indexed.iter().map(|(_, name)| *name).collect();
                let (match_l, claimed) =
                    match_list_names(&sorted_local, &published, &conditions.aliases);
                let mut matched_by_orig = vec![false; local.len()];
                for (u, &(orig_idx, _)) in indexed.iter().enumerate() {
                    if let Some(v) = match_l[u] {
                        matched_by_orig[orig_idx] = true;
                        let lname = sorted_local[u];
                        if published[v] != lname {
                            notes.push(format!("      alias: {lname} -> {}\n", published[v]));
                        }
                    }
                }
                let unmatched: Vec<&String> = local
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| !matched_by_orig[*idx])
                    .map(|(_, name)| name)
                    .collect();
                let uncovered: Vec<&String> = published
                    .iter()
                    .zip(claimed.iter())
                    .filter(|(_, &is_claimed)| !is_claimed)
                    .map(|(name, _)| name)
                    .collect();
                if unmatched.is_empty() && uncovered.is_empty() {
                    (ConditionStatus::Matched, Some(stored.to_owned()), None)
                } else {
                    // Candidate lines appear only under an unconfirmed row:
                    // every unmatched name, local or published, must have a
                    // near miss, and a row with any plainly different name
                    // is a mismatch.
                    let mut candidates: Vec<String> = Vec::new();
                    let mut all_near_miss = true;
                    for name in &unmatched {
                        let mut for_name = Vec::new();
                        for published_name in &published {
                            if normalized(published_name) == normalized(name) {
                                for_name
                                    .push(format!("      candidate: {name} ~ {published_name}\n"));
                            }
                        }
                        if for_name.is_empty() {
                            all_near_miss = false;
                        }
                        candidates.extend(for_name);
                    }
                    // A published name no local name covered is just as
                    // unmatched: it keeps the row unconfirmed only when some
                    // local name is its near miss, and its line prints once.
                    for published_name in &uncovered {
                        let mut for_name = Vec::new();
                        for name in local {
                            if normalized(published_name) == normalized(name) {
                                for_name
                                    .push(format!("      candidate: {name} ~ {published_name}\n"));
                            }
                        }
                        if for_name.is_empty() {
                            all_near_miss = false;
                        }
                        for line in for_name {
                            if !candidates.contains(&line) {
                                candidates.push(line);
                            }
                        }
                    }
                    if all_near_miss {
                        notes.extend(candidates);
                        (
                            ConditionStatus::Unconfirmed,
                            Some(stored.to_owned()),
                            Some(
                                "no local name matches exactly or through an alias; near-miss names are candidates, never matches"
                                    .to_owned(),
                            ),
                        )
                    } else {
                        (ConditionStatus::Mismatched, Some(stored.to_owned()), None)
                    }
                }
            }
        },
    };
    let mut out = String::new();
    render_row(
        &mut out,
        premise,
        &Row {
            status,
            local: json_string_array_text(local),
            published,
            reason,
            notes,
            source: column(row, "info_json_url").map(str::to_owned),
        },
        overlay_id,
    );
    (status, out)
}

// The user-stated premises no recorded info.json asserts: one row per
// ingested dataset, carrying the info.json URL the premise was checked
// against, unconfirmed with a reason, never matched.
fn unasserted_row(
    name: &str,
    local: &str,
    row: &TableRow,
    overlay_id: &str,
) -> (ConditionStatus, String) {
    let mut out = String::new();
    render_row(
        &mut out,
        name,
        &Row {
            status: ConditionStatus::Unconfirmed,
            local: local.to_owned(),
            published: None,
            reason: Some(format!("no recorded info.json asserts {name}")),
            notes: Vec::new(),
            source: column(row, "info_json_url").map(str::to_owned),
        },
        overlay_id,
    );
    (ConditionStatus::Unconfirmed, out)
}

pub(crate) struct DatasetScope<'a> {
    pub(crate) robot_id: &'a str,
    pub(crate) linked_dataset_ids: &'a BTreeSet<String>,
}

// The whole conditions section, printed after the existing preflight
// output: per ingested dataset (sorted by id), per stated premise in the
// fixed order, one row; then the user-stated premises no recorded
// info.json asserts. Nothing here reads a file or invents a value: every
// fact comes from the bundle rows and the parsed overlay.
pub(crate) fn render_section(
    nodes: &[TableRow],
    conditions: &Conditions,
    overlay_id: &str,
    scope: Option<DatasetScope<'_>>,
) -> String {
    let mut out = format!(
        "Local scene conditions versus recorded datasets (overlay {LOCAL_OVERLAY_PREFIX}{overlay_id}):\n"
    );
    let mut datasets: Vec<&TableRow> = nodes
        .iter()
        .filter(|row| is_ingested_dataset(row))
        .collect();
    datasets.sort_by_key(|row| column(row, "id").unwrap_or("").to_owned());
    if datasets.is_empty() {
        out.push_str(
            "  no dataset in this bundle carries ingested info.json conditions properties\n",
        );
        return out;
    }
    if let Some(scope) = &scope {
        out.push_str(&format!(
            "  scope: checks every dataset in this bundle with recorded info.json conditions properties (not only assets linked to {})\n",
            scope.robot_id
        ));
    }
    for row in datasets {
        let dataset_id = column(row, "id").unwrap_or("<unknown>").to_owned();
        let mut matched = 0usize;
        let mut mismatched = 0usize;
        let mut unconfirmed = 0usize;
        let mut rows_out = String::new();
        let mut record = |status: ConditionStatus, rendered: &str| {
            match status {
                ConditionStatus::Matched => matched += 1,
                ConditionStatus::Mismatched => mismatched += 1,
                ConditionStatus::Unconfirmed => unconfirmed += 1,
            }
            rows_out.push_str(rendered);
        };
        if let Some(fps) = &conditions.fps {
            let (status, rendered) = fps_row(row, fps, &dataset_id, overlay_id);
            record(status, &rendered);
        }
        for premise in PREMISES {
            if let Some(local) = conditions.names(premise) {
                let (status, rendered) =
                    names_row(premise, row, local, conditions, &dataset_id, overlay_id);
                record(status, &rendered);
            }
        }
        for (name, local) in &conditions.unasserted {
            let (status, rendered) = unasserted_row(name, local, row, overlay_id);
            record(status, &rendered);
        }
        out.push_str(&format!("  {dataset_id}\n"));
        if let Some(scope) = &scope {
            if !scope.linked_dataset_ids.contains(&dataset_id) {
                out.push_str(&format!(
                    "    scope: not linked to {} in this bundle\n",
                    scope.robot_id
                ));
            }
        }
        out.push_str(&format!(
            "    summary: matched={matched} mismatched={mismatched} unconfirmed={unconfirmed}\n"
        ));
        out.push_str(&rows_out);
    }
    out
}

#[cfg(test)]
#[path = "conditions_tests.rs"]
mod tests;
