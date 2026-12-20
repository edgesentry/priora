use std::collections::BTreeMap;

use crate::ask_search::{column, disputed_node, ConflictGroup};
use crate::bundle::LOCAL_OVERLAY_PREFIX;
use crate::conflict::ConflictStatus;
use crate::json::Json;
use crate::parquet::TableRow;

// ---- runtime: local runtime versions versus public source-asserted versions ----
//
// A local overlay may state the runtime versions a user intends to use in an
// optional runtime object beside its pin (and beside Epic N's conditions).
// Only two stored public properties are compared: Dataset codebase_version
// (asserted by the dataset's info_json_url) and SimulationEvaluation
// environment_version (asserted by the evaluation's source_url). A row is
// matched only when the overlay string equals the stored string byte for
// byte, or when the overlay's explicit alias map sends the local string to a
// string that equals it. There is no substring, prefix, range, case-folding,
// or component matching: a stored concatenated string is compared whole.
// Any other overlay key names a property no public source stores, so it is
// always unconfirmed, never matched. Nothing here reads the local machine.

const ALIASES_KEY: &str = "aliases";

/// The node kinds that carry a comparable runtime property.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NodeKind {
    Dataset,
    SimulationEvaluation,
}

impl NodeKind {
    fn from_row(row: &TableRow) -> Option<Self> {
        match column(row, "kind")? {
            "Dataset" => Some(Self::Dataset),
            "SimulationEvaluation" => Some(Self::SimulationEvaluation),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Dataset => "Dataset",
            Self::SimulationEvaluation => "SimulationEvaluation",
        }
    }

    // The one runtime property a node of this kind stores.
    fn premise(self) -> StoredPremise {
        match self {
            Self::Dataset => StoredPremise::CodebaseVersion,
            Self::SimulationEvaluation => StoredPremise::EnvironmentVersion,
        }
    }
}

/// A runtime premise that a public property stores.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum StoredPremise {
    CodebaseVersion,
    EnvironmentVersion,
}

impl StoredPremise {
    const ALL: [Self; 2] = [Self::CodebaseVersion, Self::EnvironmentVersion];

    pub(crate) fn property(self) -> &'static str {
        match self {
            Self::CodebaseVersion => "codebase_version",
            Self::EnvironmentVersion => "environment_version",
        }
    }

    fn kind(self) -> NodeKind {
        match self {
            Self::CodebaseVersion => NodeKind::Dataset,
            Self::EnvironmentVersion => NodeKind::SimulationEvaluation,
        }
    }

    // The node property that records the public source asserting the value.
    fn source_property(self) -> &'static str {
        match self {
            Self::CodebaseVersion => "info_json_url",
            Self::EnvironmentVersion => "source_url",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|premise| premise.property() == key)
    }
}

/// A non-empty version string exactly as the overlay or the public source wrote it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct VersionText(String);

impl VersionText {
    fn parse(raw: &str) -> Option<Self> {
        (!raw.is_empty()).then(|| Self(raw.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// The parsed runtime object of one overlay.
#[derive(Debug)]
pub(crate) struct Runtime {
    stored: BTreeMap<StoredPremise, VersionText>,
    // Keys no public property stores, sorted by key.
    unasserted: BTreeMap<String, VersionText>,
    // Local string -> the public string it means.
    aliases: BTreeMap<VersionText, VersionText>,
}

/// The verdict of one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MatchStatus {
    Matched,
    Mismatched,
    Unconfirmed,
}

impl MatchStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::Mismatched => "mismatched",
            Self::Unconfirmed => "unconfirmed",
        }
    }
}

/// Why a row has its status: carries the evidence each status needs, so an
/// impossible combination (a match with no public value) cannot be built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Exact { public: VersionText, source: String },
    Alias { public: VersionText, source: String },
    Differs { public: VersionText, source: String },
    PublicWithoutSource { public: VersionText },
    PublicMissing,
    NotStored,
}

impl Verdict {
    pub(crate) fn status(&self) -> MatchStatus {
        match self {
            Self::Exact { .. } | Self::Alias { .. } => MatchStatus::Matched,
            Self::Differs { .. } => MatchStatus::Mismatched,
            Self::PublicWithoutSource { .. } | Self::PublicMissing | Self::NotStored => {
                MatchStatus::Unconfirmed
            }
        }
    }

    fn public(&self) -> Option<&VersionText> {
        match self {
            Self::Exact { public, .. }
            | Self::Alias { public, .. }
            | Self::Differs { public, .. }
            | Self::PublicWithoutSource { public } => Some(public),
            Self::PublicMissing | Self::NotStored => None,
        }
    }

    fn source(&self) -> Option<&str> {
        match self {
            Self::Exact { source, .. }
            | Self::Alias { source, .. }
            | Self::Differs { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// One report row: one public node, one premise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RuntimeRow {
    pub(crate) node_id: String,
    pub(crate) node_kind: NodeKind,
    pub(crate) premise: String,
    pub(crate) local: VersionText,
    pub(crate) verdict: Verdict,
    pub(crate) unresolved_conflict_ids: Vec<String>,
}

impl RuntimeRow {
    fn alias_line(&self) -> Option<String> {
        match &self.verdict {
            Verdict::Alias { public, .. } => {
                Some(format!("{} -> {}", self.local.as_str(), public.as_str()))
            }
            _ => None,
        }
    }

    fn reason(&self) -> Option<String> {
        match &self.verdict {
            Verdict::PublicWithoutSource { .. } => Some(format!(
                "the recorded {} carries no asserting source URL, so it cannot be confirmed",
                self.premise
            )),
            Verdict::PublicMissing => Some(format!(
                "no public source asserts {} for {}",
                self.premise, self.node_id
            )),
            Verdict::NotStored => Some(format!(
                "no public property stores {}; priora compares only Dataset codebase_version and SimulationEvaluation environment_version, each as one whole string",
                self.premise
            )),
            _ => None,
        }
    }
}

fn invalid(path: &str, detail: &str) -> String {
    format!("error: overlay '{path}' runtime {detail}")
}

// The optional runtime object of one overlay, validated strictly so a
// wrong-typed value exits 2 before anything prints.
pub(crate) fn read_runtime(doc: &Json, path: &str) -> Result<Option<Runtime>, String> {
    let Some(runtime_doc) = doc.get("runtime") else {
        return Ok(None);
    };
    let entries = runtime_doc
        .as_obj()
        .ok_or_else(|| format!("error: overlay '{path}' field 'runtime' must be a JSON object"))?;
    let mut runtime = Runtime {
        stored: BTreeMap::new(),
        unasserted: BTreeMap::new(),
        aliases: BTreeMap::new(),
    };
    for (key, value) in entries {
        if key.is_empty() {
            return Err(invalid(path, "has an empty key"));
        }
        if key == ALIASES_KEY {
            let mapping = value.as_obj().ok_or_else(|| {
                invalid(
                    path,
                    "'aliases' must be an object mapping a local version string to the public version string it means",
                )
            })?;
            for (local, public) in mapping {
                let local = VersionText::parse(local)
                    .ok_or_else(|| invalid(path, "'aliases' has an empty local string"))?;
                let public = public
                    .as_str()
                    .and_then(VersionText::parse)
                    .ok_or_else(|| {
                        invalid(
                            path,
                            &format!(
                                "'aliases' value for '{}' must be a non-empty string",
                                local.as_str()
                            ),
                        )
                    })?;
                runtime.aliases.insert(local, public);
            }
            continue;
        }
        let text = value
            .as_str()
            .and_then(VersionText::parse)
            .ok_or_else(|| invalid(path, &format!("'{key}' must be a non-empty string")))?;
        match StoredPremise::from_key(key) {
            Some(premise) => {
                runtime.stored.insert(premise, text);
            }
            None => {
                runtime.unasserted.insert(key.clone(), text);
            }
        }
    }
    if runtime.stored.is_empty() && runtime.unasserted.is_empty() {
        return Err(invalid(path, "states no runtime version"));
    }
    Ok(Some(runtime))
}

// Exact string equality, or exact equality after the explicit alias map.
pub(crate) fn compare_stored(
    local: &VersionText,
    public: Option<&str>,
    source: Option<&str>,
    aliases: &BTreeMap<VersionText, VersionText>,
) -> Verdict {
    let Some(public) = public.and_then(VersionText::parse) else {
        return Verdict::PublicMissing;
    };
    let Some(source) = source.filter(|source| !source.is_empty()) else {
        return Verdict::PublicWithoutSource { public };
    };
    let source = source.to_owned();
    if *local == public {
        Verdict::Exact { public, source }
    } else if aliases.get(local) == Some(&public) {
        Verdict::Alias { public, source }
    } else {
        Verdict::Differs { public, source }
    }
}

fn unresolved_ids_for(nodes: &[TableRow], groups: &[ConflictGroup], node_id: &str) -> Vec<String> {
    let mut ids: Vec<String> = groups
        .iter()
        .filter(|group| group.status == ConflictStatus::Unresolved)
        .filter(|group| {
            disputed_node(nodes, group).is_some_and(|(row, _)| column(row, "id") == Some(node_id))
        })
        .map(|group| group.id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

// Every row of the runtime report, sorted by node kind then node id. A node
// is comparable when it stores its kind's runtime property; the pinned asset
// is also reported when it is a Dataset, so a missing codebase_version shows
// as unconfirmed instead of disappearing.
pub(crate) fn runtime_rows(
    nodes: &[TableRow],
    groups: &[ConflictGroup],
    runtime: &Runtime,
    pin_asset: &str,
) -> Vec<RuntimeRow> {
    let mut targets: Vec<(NodeKind, &str, &TableRow)> = nodes
        .iter()
        .filter_map(|row| {
            let kind = NodeKind::from_row(row)?;
            let id = column(row, "id")?;
            if id.starts_with(LOCAL_OVERLAY_PREFIX) {
                return None;
            }
            let comparable = column(row, kind.premise().property()).is_some();
            (comparable || (kind == NodeKind::Dataset && id == pin_asset))
                .then_some((kind, id, row))
        })
        .collect();
    targets.sort_by(|left, right| (left.0, left.1).cmp(&(right.0, right.1)));
    targets.dedup_by(|left, right| (left.0, left.1) == (right.0, right.1));

    let mut rows = Vec::new();
    for (kind, id, row) in targets {
        let conflicts = unresolved_ids_for(nodes, groups, id);
        let mut push = |premise: String, local: &VersionText, verdict: Verdict| {
            rows.push(RuntimeRow {
                node_id: id.to_owned(),
                node_kind: kind,
                premise,
                local: local.clone(),
                verdict,
                unresolved_conflict_ids: conflicts.clone(),
            });
        };
        for (premise, local) in &runtime.stored {
            if premise.kind() != kind {
                continue;
            }
            let verdict = compare_stored(
                local,
                column(row, premise.property()),
                column(row, premise.source_property()),
                &runtime.aliases,
            );
            push(premise.property().to_owned(), local, verdict);
        }
        for (key, local) in &runtime.unasserted {
            push(key.clone(), local, Verdict::NotStored);
        }
    }
    rows
}

fn counts(rows: &[RuntimeRow]) -> (usize, usize, usize) {
    rows.iter()
        .fold((0, 0, 0), |(m, x, u), row| match row.verdict.status() {
            MatchStatus::Matched => (m + 1, x, u),
            MatchStatus::Mismatched => (m, x + 1, u),
            MatchStatus::Unconfirmed => (m, x, u + 1),
        })
}

// The text section preflight appends after its existing report (and after
// the conditions section when the overlay states conditions too).
pub(crate) fn render_runtime_section(rows: &[RuntimeRow], overlay_id: &str) -> String {
    let mut out = format!(
        "Local runtime versions versus public source-asserted versions (overlay {LOCAL_OVERLAY_PREFIX}{overlay_id}):\n"
    );
    out.push_str("  compared: Dataset codebase_version (asserting_source info_json_url), SimulationEvaluation environment_version (asserting_source source_url); exact string or explicit alias only\n");
    if rows.is_empty() {
        out.push_str("  no node in this bundle stores a runtime property the overlay states\n");
        return out;
    }
    let mut index = 0;
    while index < rows.len() {
        let first = &rows[index];
        let end = rows[index..]
            .iter()
            .position(|row| row.node_id != first.node_id || row.node_kind != first.node_kind)
            .map_or(rows.len(), |offset| index + offset);
        let group = &rows[index..end];
        let (matched, mismatched, unconfirmed) = counts(group);
        out.push_str(&format!(
            "  {} {}\n",
            first.node_kind.as_str(),
            first.node_id
        ));
        out.push_str(&format!(
            "    summary: matched={matched} mismatched={mismatched} unconfirmed={unconfirmed}\n"
        ));
        for id in &first.unresolved_conflict_ids {
            out.push_str(&format!("    unresolved_conflict: {id}\n"));
        }
        for row in group {
            out.push_str(&format!(
                "    {}: {}\n",
                row.premise,
                row.verdict.status().as_str()
            ));
            out.push_str(&format!("      local: {}\n", row.local.as_str()));
            if let Some(public) = row.verdict.public() {
                out.push_str(&format!("      public: {}\n", public.as_str()));
            }
            if let Some(alias) = row.alias_line() {
                out.push_str(&format!("      alias: {alias}\n"));
            }
            if let Some(reason) = row.reason() {
                out.push_str(&format!("      reason: {reason}\n"));
            }
            if let Some(source) = row.verdict.source() {
                out.push_str(&format!("      asserting_source: {source}\n"));
            }
            out.push_str(&format!(
                "      overlay: {LOCAL_OVERLAY_PREFIX}{overlay_id}\n"
            ));
        }
        index = end;
    }
    out
}

/// The identity fields of a JSON runtime report.
pub(crate) struct ReportHeader<'a> {
    pub(crate) snapshot_id: &'a str,
    pub(crate) robot_id: &'a str,
    pub(crate) overlay_id: &'a str,
}

// The JSON form of the runtime report: one object, deterministic key order,
// optional fields omitted when absent.
pub(crate) fn render_runtime_json(
    header: &ReportHeader<'_>,
    rows: &[RuntimeRow],
) -> Result<String, String> {
    let (matched, mismatched, unconfirmed) = counts(rows);
    let json_rows: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            let mut object = serde_json::Map::new();
            object.insert(
                "node".to_owned(),
                serde_json::json!({"id": row.node_id, "kind": row.node_kind.as_str()}),
            );
            object.insert("premise".to_owned(), row.premise.clone().into());
            object.insert("status".to_owned(), row.verdict.status().as_str().into());
            object.insert("local".to_owned(), row.local.as_str().into());
            if let Some(public) = row.verdict.public() {
                object.insert("public".to_owned(), public.as_str().into());
            }
            if let Some(alias) = row.alias_line() {
                object.insert("alias".to_owned(), alias.into());
            }
            if let Some(source) = row.verdict.source() {
                object.insert("asserting_source".to_owned(), source.into());
            }
            if let Some(reason) = row.reason() {
                object.insert("reason".to_owned(), reason.into());
            }
            object.insert(
                "unresolved_conflict_ids".to_owned(),
                row.unresolved_conflict_ids.clone().into(),
            );
            serde_json::Value::Object(object)
        })
        .collect();
    let doc = serde_json::json!({
        "format": "priora-runtime-preflight",
        "format_version": "1",
        "snapshot_id": header.snapshot_id,
        "robot_id": header.robot_id,
        "overlay": format!("{LOCAL_OVERLAY_PREFIX}{}", header.overlay_id),
        "summary": {"matched": matched, "mismatched": mismatched, "unconfirmed": unconfirmed},
        "rows": json_rows,
    });
    let text = serde_json::to_string_pretty(&doc)
        .map_err(|error| format!("error: cannot serialize runtime report JSON: {error}"))?;
    Ok(format!("{text}\n"))
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
