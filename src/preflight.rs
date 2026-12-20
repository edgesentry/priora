use std::collections::BTreeSet;
use std::fs;

use crate::ask::{
    compile_intent_for_robot, compile_intents_for_robot, load_graph, pinned_robot_id, run_intents,
    LinkRow, ModelRow,
};
use crate::ask_search::{column, conflict_groups, disputed_node, ConflictGroup, RecordedClaim};
use crate::bundle::load_bundle;
use crate::compare::{
    changed_unresolved_conflicts, preflight_link_row_entry, preflight_model_row_entry,
    readable_asset_id, section, Key,
};
use crate::conditions::{render_section, Conditions, DatasetScope};
use crate::conflict::{evaluate_conflict, ClaimEvidenceKind, ConflictStatus};
use crate::diff_summary::{DiffEdge, DiffSummary};
use crate::hardware_validations::REAL_HARDWARE_VALIDATION_KIND;
use crate::json::{Json, Parser};
use crate::parquet::{row_text, TableRow};
use crate::robot_profile::DEFAULT_ROBOT_ID;
use crate::runtime::{
    read_runtime, render_runtime_json, render_runtime_section, runtime_rows, ReportHeader, Runtime,
};
use relate::{Connection, Value};

const OVERLAY_FORMAT: &str = "priora-local-overlay";
const EVALUATION_INTENT: &str = "evaluations_on_robot_environment";
const HARDWARE_VALIDATION_RELATION: &str = "validated_in";

pub(crate) type EvaluationRow = (String, String, String, String, String);

struct HardwareValidationLink {
    model: String,
    validation: String,
    source: String,
}

struct Pin {
    asset: String,
    commit: String,
    source_url: String,
}

struct Overlay {
    overlay_id: String,
    pin: Pin,
    conditions: Option<Conditions>,
    runtime: Option<Runtime>,
}

/// What `priora preflight` prints: the additive text report, the replacement-impact
/// summary as JSON, or the runtime report as JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreflightFormat {
    Text,
    Json,
    RuntimeJson,
}

fn overlay_id_valid(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn commit_valid(commit: &str) -> bool {
    commit.len() == 40
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn read_overlay(path: &str) -> Result<Overlay, String> {
    let raw = fs::read_to_string(path)
        .map_err(|error| format!("error: cannot read overlay '{path}': {error}"))?;
    let doc = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid overlay '{path}': {error}"))?;
    let entries = doc
        .as_obj()
        .ok_or_else(|| format!("error: overlay '{path}' must be a JSON object"))?;
    let allowed = [
        "format",
        "format_version",
        "overlay_id",
        "pin",
        "conditions",
        "runtime",
    ];
    for (key, _) in entries {
        if !allowed.contains(&key.as_str()) {
            return Err(format!(
                "error: overlay '{path}' has unexpected field '{key}'"
            ));
        }
    }
    let format = doc
        .get("format")
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: overlay '{path}' has no 'format' string"))?;
    if format != OVERLAY_FORMAT {
        return Err(format!(
            "error: overlay '{path}' has format '{format}', expected '{OVERLAY_FORMAT}'"
        ));
    }
    let version = doc
        .get("format_version")
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: overlay '{path}' has no 'format_version' string"))?;
    if version != "1" {
        return Err(format!(
            "error: overlay '{path}' has format_version '{version}', expected '1'"
        ));
    }
    let overlay_id = doc
        .get("overlay_id")
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: overlay '{path}' has no 'overlay_id' string"))?;
    if !overlay_id_valid(overlay_id) {
        return Err(format!(
            "error: invalid overlay_id '{overlay_id}': use only ASCII letters, digits, '.', '_', and '-'"
        ));
    }
    let pin_doc = doc
        .get("pin")
        .and_then(Json::as_obj)
        .ok_or_else(|| format!("error: overlay '{path}' has no 'pin' object"))?;
    let pin_allowed = ["asset", "commit", "source_url"];
    for (key, _) in pin_doc {
        if !pin_allowed.contains(&key.as_str()) {
            return Err(format!(
                "error: overlay '{path}' pin has unexpected field '{key}'"
            ));
        }
    }
    let asset = doc
        .get("pin")
        .and_then(|pin| pin.get("asset"))
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: overlay '{path}' pin has no 'asset' string"))?
        .to_owned();
    let commit = doc
        .get("pin")
        .and_then(|pin| pin.get("commit"))
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: overlay '{path}' pin has no 'commit' string"))?
        .to_owned();
    if !commit_valid(&commit) {
        return Err(format!(
            "error: overlay '{path}' pin commit '{commit}' must be exactly 40 lowercase hex characters"
        ));
    }
    let source_url = doc
        .get("pin")
        .and_then(|pin| pin.get("source_url"))
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: overlay '{path}' pin has no 'source_url' string"))?
        .to_owned();
    if !source_url.starts_with("https://") {
        return Err(format!(
            "error: overlay '{path}' pin source_url must start with https://"
        ));
    }
    // The optional conditions object is validated here too, so a wrong-typed
    // field is an error before any report prints.
    let conditions = crate::conditions::read_conditions(&doc, path)?;
    let runtime = read_runtime(&doc, path)?;
    Ok(Overlay {
        overlay_id: overlay_id.to_owned(),
        pin: Pin {
            asset,
            commit,
            source_url,
        },
        conditions,
        runtime,
    })
}

fn node_kind(row: &TableRow) -> Option<&str> {
    column(row, "kind")
}

fn local_node_id(overlay_id: &str) -> String {
    format!("local:{overlay_id}")
}

fn pin_edge_source(
    edges: &[TableRow],
    asset: &str,
    relation: &str,
    robot_id: &str,
) -> Option<String> {
    for (index, row) in edges.iter().enumerate() {
        let name = format!("edge {}", index + 1);
        if column(row, "from") == Some(asset)
            && column(row, "relation") == Some(relation)
            && column(row, "to") == Some(robot_id)
        {
            return row_text(row, "asserting_source", &name)
                .ok()
                .map(str::to_owned);
        }
    }
    None
}

fn pin_asset_template<'a>(
    nodes: &'a [TableRow],
    asset: &str,
) -> Result<(&'a TableRow, &'a str), String> {
    nodes
        .iter()
        .find(|row| column(row, "id") == Some(asset))
        .and_then(|row| {
            let kind = node_kind(row)?;
            matches!(kind, "SimulationAsset" | "Dataset").then_some((row, kind))
        })
        .ok_or_else(|| {
            format!(
                "error: overlay pin asset '{asset}' is not a SimulationAsset or Dataset in the bundle"
            )
        })
}

fn dataset_is_disputed(nodes: &[TableRow], groups: &[ConflictGroup], asset: &str) -> bool {
    groups.iter().any(|group| {
        group.status == ConflictStatus::Unresolved
            && disputed_node(nodes, group).is_some_and(|(row, _)| column(row, "id") == Some(asset))
    })
}

fn join_bundle(
    nodes: &[TableRow],
    edges: &[TableRow],
    groups: &[ConflictGroup],
    overlay: &Overlay,
    robot_id: &str,
) -> Result<(Vec<TableRow>, Vec<TableRow>), String> {
    let local_id = local_node_id(&overlay.overlay_id);
    if nodes
        .iter()
        .any(|row| column(row, "id") == Some(local_id.as_str()))
    {
        return Err(format!(
            "error: bundle already contains node id '{local_id}'"
        ));
    }
    let (template, kind) = pin_asset_template(nodes, &overlay.pin.asset)?;
    let relation = if kind == "Dataset" {
        "uses"
    } else {
        "describes"
    };
    let asserting_source = match pin_edge_source(edges, &overlay.pin.asset, relation, robot_id) {
        Some(source) => Some(source),
        None if kind == "Dataset" && dataset_is_disputed(nodes, groups, &overlay.pin.asset) => None,
        None if kind == "Dataset" => {
            return Err(format!(
                "error: pinned dataset '{}' has no public 'uses' edge to robot '{robot_id}' and no unresolved public conflict",
                overlay.pin.asset
            ));
        }
        None => {
            return Err(format!(
                "error: pinned asset '{}' has no public 'describes' edge to robot '{robot_id}'",
                overlay.pin.asset
            ));
        }
    };

    let label = format!(
        "local pin of {} at {}",
        overlay.pin.asset, overlay.pin.commit
    );
    let mut local_row = template.clone();
    for (key, value) in &mut local_row {
        match key.as_str() {
            "id" => *value = Some(local_id.clone()),
            "kind" => *value = Some(kind.to_owned()),
            "label" => *value = Some(label.clone()),
            "source_url" => *value = Some(overlay.pin.source_url.clone()),
            _ => *value = None,
        }
    }

    let mut joined_nodes = nodes.to_vec();
    joined_nodes.push(local_row);
    let mut joined_edges = edges.to_vec();
    if let Some(asserting_source) = asserting_source {
        let mut local_edge = edges
            .iter()
            .find(|row| {
                column(row, "from") == Some(overlay.pin.asset.as_str())
                    && column(row, "relation") == Some(relation)
                    && column(row, "to") == Some(robot_id)
            })
            .ok_or_else(|| {
                format!(
                    "error: pinned asset '{}' has no '{relation}' edge to robot '{robot_id}'",
                    overlay.pin.asset
                )
            })?
            .clone();
        for (key, value) in &mut local_edge {
            match key.as_str() {
                "from" => *value = Some(local_id.clone()),
                "to" => *value = Some(robot_id.to_owned()),
                "relation" => *value = Some(relation.to_owned()),
                "asserting_source" => *value = Some(asserting_source.clone()),
                _ => {}
            }
        }
        joined_edges.push(local_edge);
    }
    Ok((joined_nodes, joined_edges))
}

fn claim_matches_pin(value: &str, pin_commit: &str) -> bool {
    if value == pin_commit {
        return true;
    }
    value
        .strip_prefix(pin_commit)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

fn conflict_entry_pin(key: &Key, claims: &[(String, String)], pin_commit: &str) -> String {
    let mut out = format!("  [{}] {}\n", key.0, key.1);
    let mut sorted = claims.to_vec();
    sorted.sort();
    for (value, source) in sorted {
        out.push_str(&format!("    claim: {value}\n      source_url: {source}\n"));
        if claim_matches_pin(&value, pin_commit) {
            out.push_str("      the pin commit equals this claim; the conflict stays unresolved\n");
        }
    }
    out
}

fn row_text_by_column<'a>(row: &'a [Value], columns: &[String], name: &str) -> &'a str {
    let index = columns
        .iter()
        .position(|column| column == name)
        .unwrap_or(columns.len());
    row.get(index).and_then(Value::as_string).unwrap_or("")
}

fn query_evaluation_rows(
    conn: &mut Connection,
    robot_id: &str,
) -> Result<Vec<EvaluationRow>, String> {
    let intent = compile_intent_for_robot(EVALUATION_INTENT, robot_id)?;
    let returned = conn
        .query_with_params(&intent.query, intent.params.clone())
        .map_err(|error| format!("error: the evaluation intent query failed: {error}"))?;
    let columns = &returned.header.columns;
    let mut rows = Vec::new();
    for row in &returned.rows {
        rows.push((
            row_text_by_column(row, columns, "model").to_owned(),
            row_text_by_column(row, columns, "model_label").to_owned(),
            row_text_by_column(row, columns, "evaluation").to_owned(),
            row_text_by_column(row, columns, "environment").to_owned(),
            row_text_by_column(row, columns, "source").to_owned(),
        ));
    }
    rows.sort();
    Ok(rows)
}

fn simulation_evaluation_affected(environment: &str, pin_asset: &str, local_id: &str) -> bool {
    environment == pin_asset || environment == local_id
}

fn evaluation_link_entry(
    nodes: &[TableRow],
    model: &str,
    label: &str,
    evaluation: &str,
    environment: &str,
    source: &str,
) -> String {
    let environment = readable_asset_id(nodes, environment);
    let evaluation = readable_asset_id(nodes, evaluation);
    let mut out = format!("  {model}  {label}\n");
    out.push_str(&format!("    evaluation: {evaluation}\n"));
    out.push_str(&format!("    environment: {environment}\n"));
    out.push_str(&format!("    asserting_source: {source}\n"));
    out
}

fn node_id_kinds(nodes: &[TableRow]) -> std::collections::BTreeMap<String, String> {
    let mut kinds = std::collections::BTreeMap::new();
    for row in nodes {
        if let (Some(id), Some(kind)) = (column(row, "id"), column(row, "kind")) {
            kinds.insert(id.to_owned(), kind.to_owned());
        }
    }
    kinds
}

fn recorded_hardware_validation_links(
    nodes: &[TableRow],
    edges: &[TableRow],
) -> Vec<HardwareValidationLink> {
    let kinds = node_id_kinds(nodes);
    let mut links = Vec::new();
    for (index, row) in edges.iter().enumerate() {
        if column(row, "relation") != Some(HARDWARE_VALIDATION_RELATION) {
            continue;
        }
        let name = format!("edge {}", index + 1);
        let Ok(from) = row_text(row, "from", &name) else {
            continue;
        };
        let Ok(to) = row_text(row, "to", &name) else {
            continue;
        };
        let Some(kind) = kinds.get(to) else {
            continue;
        };
        if kind != REAL_HARDWARE_VALIDATION_KIND {
            continue;
        }
        let Ok(source) = row_text(row, "asserting_source", &name) else {
            continue;
        };
        links.push(HardwareValidationLink {
            model: from.to_owned(),
            validation: to.to_owned(),
            source: source.to_owned(),
        });
    }
    links.sort_by(|left, right| {
        (&left.model, &left.validation, &left.source).cmp(&(
            &right.model,
            &right.validation,
            &right.source,
        ))
    });
    links
}

fn hardware_validation_affected(
    link: &HardwareValidationLink,
    affected: &BTreeSet<String>,
) -> bool {
    affected.contains(&link.model) || affected.contains(&link.validation)
}

fn hardware_validation_link_entry(nodes: &[TableRow], link: &HardwareValidationLink) -> String {
    let validation = readable_asset_id(nodes, &link.validation);
    format!(
        "  {}\n    validation: {}\n    asserting_source: {}\n",
        link.model, validation, link.source
    )
}

fn affected_node_ids(
    pin_asset: &str,
    links: &[LinkRow],
    models: &[ModelRow],
    local_id: &str,
) -> BTreeSet<String> {
    let mut ids = BTreeSet::from([pin_asset.to_owned()]);
    for (_, id, _, _) in links {
        if id != local_id {
            ids.insert(id.clone());
        }
    }
    for (model, _, _, _) in models {
        ids.insert(model.clone());
    }
    ids
}

type EdgeFact = (String, String, String, String);

fn edge_fact(row: &TableRow, index: usize) -> Result<EdgeFact, String> {
    let name = format!("edge {}", index + 1);
    Ok((
        row_text(row, "from", &name)?.to_owned(),
        row_text(row, "to", &name)?.to_owned(),
        row_text(row, "relation", &name)?.to_owned(),
        row_text(row, "asserting_source", &name)?.to_owned(),
    ))
}

fn diff_edge(fact: &EdgeFact) -> DiffEdge {
    DiffEdge {
        from: fact.0.clone(),
        to: fact.1.clone(),
        relation: fact.2.clone(),
        asserting_source: fact.3.clone(),
        old_asserting_source: None,
    }
}

fn incident_fact(fact: &EdgeFact, id: &str) -> bool {
    fact.0 == id || fact.1 == id
}

fn recreated_on_local_pin(public: &EdgeFact, local: &EdgeFact, pin: &str, local_id: &str) -> bool {
    let same_relation_and_source = public.2 == local.2 && public.3 == local.3;
    (public.0 == pin && local.0 == local_id && public.1 == local.1 && same_relation_and_source)
        || (public.1 == pin
            && local.1 == local_id
            && public.0 == local.0
            && same_relation_and_source)
}

fn replacement_edge_diff(
    bundle_edges: &[TableRow],
    joined_edges: &[TableRow],
    overlay: &Overlay,
) -> Result<(Vec<DiffEdge>, Vec<DiffEdge>), String> {
    let local_id = local_node_id(&overlay.overlay_id);
    let mut local_facts = BTreeSet::new();
    for (index, row) in joined_edges.iter().enumerate() {
        let fact = edge_fact(row, index)?;
        if incident_fact(&fact, &local_id) {
            local_facts.insert(fact);
        }
    }
    let added: Vec<DiffEdge> = local_facts.iter().map(diff_edge).collect();

    let mut public_facts = BTreeSet::new();
    for (index, row) in bundle_edges.iter().enumerate() {
        let fact = edge_fact(row, index)?;
        if incident_fact(&fact, &overlay.pin.asset) {
            public_facts.insert(fact);
        }
    }
    let removed = public_facts
        .iter()
        .filter(|fact| {
            !local_facts
                .iter()
                .any(|local| recreated_on_local_pin(fact, local, &overlay.pin.asset, &local_id))
        })
        .map(diff_edge)
        .collect();
    Ok((added, removed))
}

fn evaluate_recorded_claims(group: &mut ConflictGroup) {
    let claims: Option<Vec<_>> = group
        .claims
        .iter()
        .map(|claim| {
            claim
                .evidence_kind
                .map(|evidence_kind| crate::conflict::ConflictClaim {
                    value: claim.value.clone(),
                    source_url: claim.source_url.clone(),
                    evidence_kind,
                })
        })
        .collect();
    let Some(claims) = claims else {
        return;
    };
    let outcome = evaluate_conflict(&claims);
    group.status = outcome.status;
    group.resolution_rule = outcome.resolution_rule.map(str::to_owned);
    group.resolved_value = outcome.resolved_value;
    group.resolved_source_url = outcome.resolved_source_url;
}

fn overlay_pin_claim(overlay: &Overlay) -> RecordedClaim {
    RecordedClaim {
        value: overlay.pin.commit.clone(),
        source_url: overlay.pin.source_url.clone(),
        evidence_kind: Some(ClaimEvidenceKind::DeclaredStructuredField),
    }
}

fn group_is_upstream_conflict_on_asset(
    nodes: &[TableRow],
    group: &ConflictGroup,
    asset: &str,
) -> bool {
    group.id == "menagerie-upstream-commit"
        && group.subject.starts_with("upstream commit of ")
        && disputed_node(nodes, group).and_then(|(row, _)| column(row, "id")) == Some(asset)
}

fn github_repo_name(source_url: &str) -> &str {
    let rest = source_url
        .strip_prefix("https://github.com/")
        .unwrap_or(source_url);
    let repo = rest.split("/tree/").next().unwrap_or(rest);
    repo.rsplit('/').next().unwrap_or(source_url)
}

fn upstream_conflict_subject(node: &TableRow, asset: &str) -> String {
    let repository = column(node, "source_url")
        .map(github_repo_name)
        .unwrap_or(asset);
    match column(node, "format") {
        Some(format) => format!("upstream commit of {repository} {asset} {format}"),
        None => format!("upstream commit of {repository} {asset}"),
    }
}

fn conflict_group_from_claims(
    id: &str,
    subject: &str,
    claims: Vec<RecordedClaim>,
) -> ConflictGroup {
    let mut group = ConflictGroup {
        id: id.to_owned(),
        subject: subject.to_owned(),
        status: ConflictStatus::Unresolved,
        resolution_rule: None,
        resolved_value: None,
        resolved_source_url: None,
        claims,
    };
    evaluate_recorded_claims(&mut group);
    group
}

fn replacement_conflict_groups(
    nodes: &[TableRow],
    groups: &[ConflictGroup],
    overlay: &Overlay,
) -> Vec<ConflictGroup> {
    let mut replacement = groups.to_vec();
    let pin_claim = overlay_pin_claim(overlay);
    let mut found_upstream_conflict = false;
    for group in &mut replacement {
        if !group_is_upstream_conflict_on_asset(nodes, group, &overlay.pin.asset) {
            continue;
        }
        found_upstream_conflict = true;
        if !group.claims.iter().any(|claim| {
            claim.value == pin_claim.value
                && claim.source_url == pin_claim.source_url
                && claim.evidence_kind == pin_claim.evidence_kind
        }) {
            group.claims.push(pin_claim.clone());
        }
        evaluate_recorded_claims(group);
    }
    if found_upstream_conflict {
        return replacement;
    }

    let Some(node) = nodes
        .iter()
        .find(|row| column(row, "id") == Some(overlay.pin.asset.as_str()))
    else {
        return replacement;
    };
    if column(node, "kind") != Some("SimulationAsset") {
        return replacement;
    }
    let Some(upstream) = column(node, "upstream_commit") else {
        return replacement;
    };
    if upstream == overlay.pin.commit {
        return replacement;
    }
    let Some(source) = column(node, "upstream_commit_asserting_source") else {
        return replacement;
    };
    let public_claim = RecordedClaim {
        value: upstream.to_owned(),
        source_url: source.to_owned(),
        evidence_kind: Some(ClaimEvidenceKind::StatedInProse),
    };
    let subject = upstream_conflict_subject(node, &overlay.pin.asset);
    replacement.push(conflict_group_from_claims(
        "menagerie-upstream-commit",
        &subject,
        vec![public_claim, pin_claim],
    ));
    replacement
}

fn render_json_preflight(
    bundle: &crate::bundle::Bundle,
    overlay: &Overlay,
    joined_edges: &[TableRow],
    groups: &[ConflictGroup],
) -> Result<String, String> {
    let (added_edges, removed_edges) = replacement_edge_diff(&bundle.edges, joined_edges, overlay)?;
    let replacement_groups = replacement_conflict_groups(&bundle.nodes, groups, overlay);
    let new_or_changed_conflicts = changed_unresolved_conflicts(groups, &replacement_groups)?;
    let summary = DiffSummary {
        added_edges,
        removed_edges,
        new_or_changed_conflicts,
    };
    Ok(format!("{}\n", summary.to_json_string()?))
}

struct PreflightReport<'a> {
    snapshot_id: &'a str,
    robot_id: &'a str,
    overlay: &'a Overlay,
    bundle_nodes: &'a [TableRow],
    bundle_edges: &'a [TableRow],
    links: &'a [LinkRow],
    models: &'a [ModelRow],
    evaluation_rows: &'a [EvaluationRow],
    groups: &'a [ConflictGroup],
}

fn render_preflight(report: PreflightReport<'_>) -> Result<String, String> {
    let PreflightReport {
        snapshot_id,
        robot_id,
        overlay,
        bundle_nodes,
        bundle_edges,
        links,
        models,
        evaluation_rows,
        groups,
    } = report;
    let local_id = local_node_id(&overlay.overlay_id);
    let mut out = format!(
        "Preflight {} on bundle {} for {robot_id} (Ontographia intents on Relate; local only, nothing written)\n",
        overlay.overlay_id, snapshot_id
    );
    out.push_str("Local pin:\n");
    out.push_str(&format!(
        "  {local_id}  pins {} at {}\n",
        overlay.pin.asset, overlay.pin.commit
    ));
    out.push_str(&format!("    pin source_url: {}\n", overlay.pin.source_url));

    let public_links: Vec<_> = links
        .iter()
        .filter(|(_, id, _, _)| id != &local_id)
        .collect();
    let link_entries: Vec<String> = public_links
        .iter()
        .map(|(relation, id, label, source)| {
            preflight_link_row_entry(bundle_nodes, relation, id, label, source)
        })
        .collect();
    section(
        &mut out,
        &format!("Public assets linked to {robot_id}"),
        &link_entries,
    );

    let model_entries: Vec<String> = models
        .iter()
        .map(|(model, label, dataset, source)| {
            preflight_model_row_entry(bundle_nodes, model, label, dataset, source)
        })
        .collect();
    section(
        &mut out,
        "Public models derived from those datasets",
        &model_entries,
    );

    let affected = affected_node_ids(&overlay.pin.asset, links, models, &local_id);
    let evaluation_entries: Vec<String> = evaluation_rows
        .iter()
        .filter(|(_, _, _, environment, _)| {
            simulation_evaluation_affected(environment, &overlay.pin.asset, &local_id)
        })
        .map(|(model, label, evaluation, environment, source)| {
            evaluation_link_entry(bundle_nodes, model, label, evaluation, environment, source)
        })
        .collect();
    section(
        &mut out,
        "Affected public simulation evaluation links",
        &evaluation_entries,
    );

    let hardware_links = recorded_hardware_validation_links(bundle_nodes, bundle_edges);
    if hardware_links.is_empty() {
        out.push_str("Public real-hardware validation links in the recorded bundle: none\n");
    } else {
        let hardware_entries: Vec<String> = hardware_links
            .iter()
            .filter(|link| hardware_validation_affected(link, &affected))
            .map(|link| hardware_validation_link_entry(bundle_nodes, link))
            .collect();
        section(
            &mut out,
            "Affected public real-hardware validation links",
            &hardware_entries,
        );
    }

    let mut on_asset = Vec::new();
    let mut other = Vec::new();
    for group in groups {
        if group.status != ConflictStatus::Unresolved {
            continue;
        }
        let key = (group.id.clone(), group.subject.clone());
        let disputed = disputed_node(bundle_nodes, group).and_then(|(row, _)| column(row, "id"));
        let attached = disputed.is_some_and(|id| affected.contains(id));
        if attached {
            on_asset.push(conflict_entry_pin(
                &key,
                &group.claim_pairs(),
                &overlay.pin.commit,
            ));
        } else {
            other.push(format!("  [{}] {}\n", group.id, group.subject));
        }
    }
    section(
        &mut out,
        "Unresolved public conflicts on affected assets",
        &on_asset,
    );
    section(
        &mut out,
        "Other unresolved public conflicts (not attached to an affected asset)",
        &other,
    );
    // A pin-only overlay adds nothing here: the conditions section prints
    // only when the overlay states conditions, always after the existing
    // output, so the committed pin-only goldens stay byte-identical.
    if let Some(conditions) = &overlay.conditions {
        let linked_dataset_ids: BTreeSet<String> = public_links
            .iter()
            .map(|(_, id, _, _)| id.clone())
            .collect();
        out.push_str(&render_section(
            bundle_nodes,
            conditions,
            &overlay.overlay_id,
            Some(DatasetScope {
                robot_id,
                linked_dataset_ids: &linked_dataset_ids,
            }),
        ));
    }
    // The runtime section, like the conditions section, prints only when the
    // overlay states it, after everything else, so earlier goldens keep their bytes.
    if let Some(runtime) = &overlay.runtime {
        let rows = runtime_rows(bundle_nodes, groups, runtime, &overlay.pin.asset);
        out.push_str(&render_runtime_section(&rows, &overlay.overlay_id));
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) fn preflight_bundle(bundle_dir: &str, overlay_path: &str) -> Result<String, String> {
    preflight_bundle_with_options(bundle_dir, overlay_path, PreflightFormat::Text, None)
}

pub(crate) fn preflight_bundle_with_options(
    bundle_dir: &str,
    overlay_path: &str,
    format: PreflightFormat,
    robot_id: Option<&str>,
) -> Result<String, String> {
    let bundle = load_bundle(bundle_dir)?;
    let overlay = read_overlay(overlay_path)?;
    let target_robot = robot_id.unwrap_or(DEFAULT_ROBOT_ID);
    let intents = compile_intents_for_robot(target_robot)?;
    let robot_id = pinned_robot_id(&intents)?;
    let groups = conflict_groups(&bundle.conflicts)?;

    let (joined_nodes, joined_edges) =
        join_bundle(&bundle.nodes, &bundle.edges, &groups, &overlay, &robot_id)?;

    let mut conn = load_graph(&joined_nodes, &joined_edges)?;
    let (links, models) = run_intents(&mut conn, &intents)?;
    let evaluation_rows = query_evaluation_rows(&mut conn, &robot_id)?;

    if format == PreflightFormat::RuntimeJson {
        let runtime = overlay.runtime.as_ref().ok_or_else(|| {
            format!("error: --runtime-json needs a runtime object in overlay '{overlay_path}'")
        })?;
        let rows = runtime_rows(&bundle.nodes, &groups, runtime, &overlay.pin.asset);
        return render_runtime_json(
            &ReportHeader {
                snapshot_id: &bundle.snapshot_id,
                robot_id: &robot_id,
                overlay_id: &overlay.overlay_id,
            },
            &rows,
        );
    }
    if format == PreflightFormat::Json {
        return render_json_preflight(&bundle, &overlay, &joined_edges, &groups);
    }

    render_preflight(PreflightReport {
        snapshot_id: &bundle.snapshot_id,
        robot_id: &robot_id,
        overlay: &overlay,
        bundle_nodes: &bundle.nodes,
        bundle_edges: &bundle.edges,
        links: &links,
        models: &models,
        evaluation_rows: &evaluation_rows,
        groups: &groups,
    })
}

#[cfg(test)]
#[path = "preflight_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/proptest_overlay.rs"]
mod proptest_overlay;
