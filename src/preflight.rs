use std::collections::BTreeSet;
use std::fs;

use crate::ask::{
    compile_intent, compile_intents, load_graph, pinned_robot_id, run_intents, LinkRow, ModelRow,
};
use crate::ask_search::{column, conflict_groups, disputed_node, ConflictGroup};
use crate::bundle::load_bundle;
use crate::compare::{
    preflight_link_row_entry, preflight_model_row_entry, readable_asset_id, section, Key,
};
use crate::hardware_validations::REAL_HARDWARE_VALIDATION_KIND;
use crate::json::{Json, Parser};
use crate::parquet::{row_text, TableRow};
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
    let allowed = ["format", "format_version", "overlay_id", "pin"];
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
    Ok(Overlay {
        overlay_id: overlay_id.to_owned(),
        pin: Pin {
            asset,
            commit,
            source_url,
        },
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
        group.status == "unresolved"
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

fn query_evaluation_rows(conn: &mut Connection) -> Result<Vec<EvaluationRow>, String> {
    let intent = compile_intent(EVALUATION_INTENT)?;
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
        if group.status != "unresolved" {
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
    Ok(out)
}

pub(crate) fn preflight_bundle(bundle_dir: &str, overlay_path: &str) -> Result<String, String> {
    let bundle = load_bundle(bundle_dir)?;
    let overlay = read_overlay(overlay_path)?;
    let intents = compile_intents()?;
    let robot_id = pinned_robot_id(&intents)?;
    let groups = conflict_groups(&bundle.conflicts)?;

    let (joined_nodes, joined_edges) =
        join_bundle(&bundle.nodes, &bundle.edges, &groups, &overlay, &robot_id)?;

    let mut conn = load_graph(&joined_nodes, &joined_edges)?;
    let (links, models) = run_intents(&mut conn, &intents)?;
    let evaluation_rows = query_evaluation_rows(&mut conn)?;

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
mod tests {
    use super::*;
    use crate::ask::compile_intents;
    use crate::bundle::load_bundle;
    fn fixture_overlay() -> Overlay {
        let path = format!(
            "{}/fixtures/overlays/so101-mjcf-pin.json",
            env!("CARGO_MANIFEST_DIR")
        );
        read_overlay(&path).expect("committed overlay fixture")
    }

    fn search_bundle() -> crate::bundle::Bundle {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        load_bundle(&dir).expect("so101-search bundle")
    }

    fn run_preflight_on_joined(bundle: &crate::bundle::Bundle, overlay: &Overlay) -> String {
        let intents = compile_intents().expect("intents");
        let robot_id = pinned_robot_id(&intents).expect("robot");
        let groups = conflict_groups(&bundle.conflicts).expect("groups");
        let (joined_nodes, joined_edges) =
            join_bundle(&bundle.nodes, &bundle.edges, &groups, overlay, &robot_id).expect("join");
        let mut conn = load_graph(&joined_nodes, &joined_edges).expect("graph");
        let (links, models) = run_intents(&mut conn, &intents).expect("intents run");
        let evaluation_rows = query_evaluation_rows(&mut conn).expect("evaluations");
        render_preflight(PreflightReport {
            snapshot_id: &bundle.snapshot_id,
            robot_id: &robot_id,
            overlay,
            bundle_nodes: &bundle.nodes,
            bundle_edges: &bundle.edges,
            links: &links,
            models: &models,
            evaluation_rows: &evaluation_rows,
            groups: &groups,
        })
        .expect("render")
    }

    #[test]
    fn search_bundle_reports_no_affected_evaluations_and_no_hardware_rows() {
        let out = run_preflight_on_joined(&search_bundle(), &fixture_overlay());
        assert!(
            out.contains("Affected public simulation evaluation links: none\n"),
            "{out}"
        );
        assert!(
            out.contains("Public real-hardware validation links in the recorded bundle: none\n"),
            "{out}"
        );
        assert!(
            !out.contains("latchbench-so101-rj45-insertion"),
            "must not fabricate evaluation links:\n{out}"
        );
    }

    #[test]
    fn search_bundle_without_evaluation_rows_reports_explicit_hardware_absence() {
        let out = run_preflight_on_joined(&search_bundle(), &fixture_overlay());
        assert!(
            out.contains("Public real-hardware validation links in the recorded bundle: none\n"),
            "{out}"
        );
    }

    #[test]
    fn simulation_evaluation_on_local_overlay_environment_is_affected() {
        let bundle = search_bundle();
        let overlay = fixture_overlay();
        let local_id = local_node_id(&overlay.overlay_id);
        let intents = compile_intents().expect("intents");
        let robot_id = pinned_robot_id(&intents).expect("robot");
        let groups = conflict_groups(&bundle.conflicts).expect("groups");
        let (mut joined_nodes, mut joined_edges) =
            join_bundle(&bundle.nodes, &bundle.edges, &groups, &overlay, &robot_id).expect("join");
        let retrieved = "2026-12-02T12:00:00Z";
        let source =
            "https://github.com/UD-Y/latchbench/tree/2bcf73de934389b70f99f9b3f36f77a6e87aff90";
        let model = "zz-local-env-eval-model";
        let evaluation = "zz-local-env-eval";
        joined_nodes.push(vec![
            ("id".to_owned(), Some(model.to_owned())),
            ("kind".to_owned(), Some("Model".to_owned())),
            (
                "label".to_owned(),
                Some("Synthetic model for local overlay environment eval".to_owned()),
            ),
            ("source_url".to_owned(), Some(source.to_owned())),
            ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
        ]);
        joined_nodes.push(vec![
            ("id".to_owned(), Some(evaluation.to_owned())),
            ("kind".to_owned(), Some("SimulationEvaluation".to_owned())),
            (
                "label".to_owned(),
                Some("Evaluation run on the local overlay simulation asset only".to_owned()),
            ),
            ("source_url".to_owned(), Some(source.to_owned())),
            ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
        ]);
        joined_edges.push(vec![
            ("from".to_owned(), Some(model.to_owned())),
            ("to".to_owned(), Some(evaluation.to_owned())),
            ("relation".to_owned(), Some("evaluated_in".to_owned())),
            ("asserting_source".to_owned(), Some(source.to_owned())),
        ]);
        joined_edges.push(vec![
            ("from".to_owned(), Some(evaluation.to_owned())),
            ("to".to_owned(), Some(local_id.clone())),
            ("relation".to_owned(), Some("run_on".to_owned())),
            ("asserting_source".to_owned(), Some(source.to_owned())),
        ]);

        let mut conn = load_graph(&joined_nodes, &joined_edges).expect("graph");
        let (links, models) = run_intents(&mut conn, &intents).expect("intents");
        let evaluation_rows = query_evaluation_rows(&mut conn).expect("evaluations");
        let out = render_preflight(PreflightReport {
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
        .expect("render");

        assert!(
            out.contains("Affected public simulation evaluation links:\n  zz-local-env-eval-model"),
            "{out}"
        );
        assert!(
            out.contains(&format!("    environment: {local_id}\n")),
            "{out}"
        );
        assert!(
            !out.contains("    environment: robotstudio_so101\n"),
            "must match local overlay id, not only the pinned public asset id:\n{out}"
        );
    }

    #[test]
    fn so101_mjcf_pin_overlay_fixture_has_single_trailing_newline() {
        let bytes = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-mjcf-pin.json"
        ));
        assert!(
            bytes.ends_with(b"}\n"),
            "overlay fixture must end with a single trailing newline"
        );
    }

    #[test]
    fn golden_matches_committed_expected_output() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let overlay = format!(
            "{}/fixtures/overlays/so101-mjcf-pin.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let expected = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/preflight-expected.txt"
        ));
        let out = preflight_bundle(&dir, &overlay).expect("preflight");
        assert_eq!(out, expected);
        let again = preflight_bundle(&dir, &overlay).expect("preflight again");
        assert_eq!(again, expected);
    }

    /// Every production `src/**/*.rs` module linked into the binary except network fetch.
    const OFFLINE_PRODUCTION_SOURCES: &[(&str, &str)] = &[
        ("ask.rs", include_str!("ask.rs")),
        ("ask_search.rs", include_str!("ask_search.rs")),
        ("bundle.rs", include_str!("bundle.rs")),
        ("cli.rs", include_str!("cli.rs")),
        ("collect_search.rs", include_str!("collect_search.rs")),
        ("compare.rs", include_str!("compare.rs")),
        ("conflict.rs", include_str!("conflict.rs")),
        ("diff_summary.rs", include_str!("diff_summary.rs")),
        ("embedded.rs", include_str!("embedded.rs")),
        ("evaluations.rs", include_str!("evaluations.rs")),
        (
            "hardware_validations/mod.rs",
            include_str!("hardware_validations/mod.rs"),
        ),
        ("front_matter.rs", include_str!("front_matter.rs")),
        ("intent_compile.rs", include_str!("intent_compile.rs")),
        ("json.rs", include_str!("json.rs")),
        ("lib.rs", include_str!("lib.rs")),
        ("main.rs", include_str!("main.rs")),
        ("parquet.rs", include_str!("parquet.rs")),
        ("preflight.rs", include_str!("preflight.rs")),
        ("publish_check.rs", include_str!("publish_check.rs")),
        ("publish_layout.rs", include_str!("publish_layout.rs")),
        (
            "publish_upload_plan.rs",
            include_str!("publish_upload_plan.rs"),
        ),
        ("query.rs", include_str!("query.rs")),
        ("rebuild.rs", include_str!("rebuild.rs")),
        ("render.rs", include_str!("render.rs")),
        ("schema.rs", include_str!("schema.rs")),
        ("search.rs", include_str!("search.rs")),
        ("sha256.rs", include_str!("sha256.rs")),
        ("skipped.rs", include_str!("skipped.rs")),
        ("traverse.rs", include_str!("traverse.rs")),
    ];

    const NETWORK_API_NEEDLES: &[&str] = &[
        concat!("std", "::net"),
        concat!("std", "::process::Command"),
        "Command::new",
    ];

    const ALLOWED_MANIFEST_DEPS: &[&str] = &[
        "relate",
        "ontographia-core",
        "ontographia-adapters",
        "parquet",
        "serde_json",
    ];

    const FORBIDDEN_MANIFEST_DEPS: &[&str] = &[
        "reqwest",
        "ureq",
        "hyper",
        "curl",
        "surf",
        "isahc",
        "attohttpc",
        "tokio",
    ];

    fn production_rust_before_tests(source: &str) -> &str {
        #[allow(clippy::useless_concat)]
        let marker = concat!("#[cfg(test)]");
        source.find(marker).map_or(source, |end| &source[..end])
    }

    fn assert_offline_module_has_no_network_api(source: &str, module: &str) {
        let production = production_rust_before_tests(source);
        for needle in NETWORK_API_NEEDLES {
            assert!(
                !production.contains(needle),
                "offline module {module} must not use network API {needle:?}"
            );
        }
    }

    const MANIFEST_DIR_NEEDLE: &str = "env!(\"CARGO_MANIFEST_DIR\")";

    #[test]
    fn offline_production_modules_do_not_read_the_source_tree_via_manifest_dir() {
        for (module, source) in OFFLINE_PRODUCTION_SOURCES {
            if *module == "embedded.rs" {
                continue;
            }
            let production = production_rust_before_tests(source);
            assert!(
                !production.contains(MANIFEST_DIR_NEEDLE),
                "offline production module {module} must not build paths from CARGO_MANIFEST_DIR; embed assets instead"
            );
        }
    }

    #[test]
    fn offline_production_modules_make_no_network_api_usage() {
        assert!(
            OFFLINE_PRODUCTION_SOURCES.len() >= 10,
            "the offline scan must cover the preflight dependency graph, not only preflight.rs"
        );
        let names: Vec<_> = OFFLINE_PRODUCTION_SOURCES
            .iter()
            .map(|(name, _)| *name)
            .collect();
        for required in [
            "ask.rs",
            "ask_search.rs",
            "bundle.rs",
            "compare.rs",
            "schema.rs",
        ] {
            assert!(
                names.contains(&required),
                "offline scan must include {required} so preflight-path network use is caught"
            );
        }
        assert!(
            !names.contains(&"live.rs"),
            "live fetch belongs outside the offline module scan"
        );
        for (module, source) in OFFLINE_PRODUCTION_SOURCES {
            assert_offline_module_has_no_network_api(source, module);
        }
    }

    #[test]
    fn manifest_direct_dependencies_are_offline_friendly() {
        let manifest = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        let mut in_deps = false;
        for line in manifest.lines() {
            let trimmed = line.trim();
            if trimmed == "[dependencies]" {
                in_deps = true;
                continue;
            }
            if trimmed.starts_with('[') {
                if in_deps {
                    break;
                }
                continue;
            }
            if !in_deps || trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let name = trimmed.split('=').next().unwrap().trim();
            assert!(
                ALLOWED_MANIFEST_DEPS.contains(&name),
                "unexpected [dependencies] entry '{name}' for the offline preflight path"
            );
            assert!(
                !FORBIDDEN_MANIFEST_DEPS.contains(&name),
                "forbidden network-oriented dependency '{name}' in Cargo.toml"
            );
        }
    }

    #[test]
    fn unknown_top_level_overlay_field_is_refused() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-mjcf-pin.json"
        ))
        .replace(
            "\"overlay_id\": \"so101-mjcf-pin-example\"",
            "\"overlay_id\": \"so101-mjcf-pin-example\",\n  \"mystery\": \"x\"",
        );
        let tmp = std::env::temp_dir().join(format!(
            "priora-overlay-top-level-extra-{}",
            std::process::id()
        ));
        std::fs::write(&tmp, raw).expect("temp overlay");
        let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("extra top-level");
        assert!(err.contains("unexpected field"), "{err}");
        assert!(err.contains("mystery"), "{err}");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn unknown_pin_overlay_field_is_refused() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-mjcf-pin.json"
        ))
        .replace(
            "\"commit\": \"608122e9ac330a753735f2e18aee73338e9ac407\"",
            "\"commit\": \"608122e9ac330a753735f2e18aee73338e9ac407\",\n    \"extra\": \"x\"",
        );
        let tmp =
            std::env::temp_dir().join(format!("priora-overlay-pin-extra-{}", std::process::id()));
        std::fs::write(&tmp, raw).expect("temp overlay");
        let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("extra pin field");
        assert!(err.contains("unexpected field"), "{err}");
        assert!(err.contains("pin"), "{err}");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn missing_overlay_file_is_refused() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let err = preflight_bundle(&dir, "/no/such/overlay.json").expect_err("missing overlay");
        assert!(err.starts_with("error:"), "{err}");
        assert!(err.contains("overlay"), "{err}");
    }

    #[test]
    fn malformed_overlay_json_is_refused() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let tmp =
            std::env::temp_dir().join(format!("priora-overlay-bad-json-{}", std::process::id()));
        std::fs::write(&tmp, "{ not-json").expect("temp overlay");
        let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("bad json");
        assert!(err.contains("invalid overlay"), "{err}");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn wrong_overlay_format_version_is_refused() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-mjcf-pin.json"
        ))
        .replace("\"format_version\": \"1\"", "\"format_version\": \"2\"");
        let tmp =
            std::env::temp_dir().join(format!("priora-overlay-version-{}", std::process::id()));
        std::fs::write(&tmp, raw).expect("temp overlay");
        let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("wrong version");
        assert!(err.contains("format_version"), "{err}");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn wrong_overlay_format_is_refused() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-mjcf-pin.json"
        ))
        .replace("priora-local-overlay", "priora-wrong-overlay");
        let tmp = std::env::temp_dir().join(format!("priora-overlay-fmt-{}", std::process::id()));
        std::fs::write(&tmp, raw).expect("temp overlay");
        let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("wrong format");
        assert!(err.contains("format"), "{err}");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn removed_describes_edge_on_pinned_asset_is_refused() {
        let bundle = search_bundle();
        let overlay = fixture_overlay();
        let intents = compile_intents().expect("intents");
        let robot_id = pinned_robot_id(&intents).expect("robot");
        let edges: Vec<_> = bundle
            .edges
            .iter()
            .filter(|row| {
                !(column(row, "from") == Some(overlay.pin.asset.as_str())
                    && column(row, "relation") == Some("describes"))
            })
            .cloned()
            .collect();
        let groups = conflict_groups(&bundle.conflicts).expect("groups");
        let err = join_bundle(&bundle.nodes, &edges, &groups, &overlay, &robot_id)
            .expect_err("no describes");
        assert!(err.contains("describes"), "{err}");
    }

    #[test]
    fn existing_local_overlay_id_node_is_refused() {
        let bundle = search_bundle();
        let overlay = fixture_overlay();
        let intents = compile_intents().expect("intents");
        let robot_id = pinned_robot_id(&intents).expect("robot");
        let groups = conflict_groups(&bundle.conflicts).expect("groups");
        let mut nodes = bundle.nodes.clone();
        let (template, _) = pin_asset_template(&nodes, &overlay.pin.asset).expect("asset");
        let mut row = template.clone();
        for (key, value) in &mut row {
            if key == "id" {
                *value = Some(local_node_id(&overlay.overlay_id));
            }
        }
        nodes.push(row);
        let err = join_bundle(&nodes, &bundle.edges, &groups, &overlay, &robot_id)
            .expect_err("duplicate local id");
        assert!(err.contains("already contains"), "{err}");
    }

    #[test]
    fn pin_commit_equals_claim_line_only_on_matching_derivation_claim() {
        let mut bundle = search_bundle();
        bundle
            .conflicts
            .retain(|row| column(row, "conflict_id") != Some("menagerie-upstream-commit"));
        // The committed README no longer supplies this conflict. Add two
        // synthetic derivation citations to exercise claim matching without
        // reintroducing the Overview link as an upstream claim.
        for (step, sha) in [
            (1, "608122e9ac330a753735f2e18aee73338e9ac407"),
            (2, "aec17bbc256d1a7342d53aaa4950595d4c30b40d"),
        ] {
            let mut row = bundle.conflicts[0].clone();
            for (key, value) in &mut row {
                *value = match key.as_str() {
                    "conflict_id" => Some("menagerie-upstream-commit".to_owned()),
                    "subject" => Some(
                        "upstream commit of mujoco_menagerie robotstudio_so101 MJCF".to_owned(),
                    ),
                    "status" => Some("unresolved".to_owned()),
                    "claim_value" => Some(format!("{sha} (MJCF derivation step {step})")),
                    "claim_source_url" => Some("https://github.com/google-deepmind/mujoco_menagerie/blob/3abca2e302625cec9429c49806121ea2855cef81/robotstudio_so101/README.md".to_owned()),
                    "claim_evidence_kind" => Some("stated_in_prose".to_owned()),
                    "resolution_rule" | "resolved_value" | "resolved_source_url" => None,
                    _ => value.clone(),
                };
            }
            bundle.conflicts.push(row);
        }

        let source_url = "https://github.com/google-deepmind/mujoco_menagerie/blob/3abca2e302625cec9429c49806121ea2855cef81/robotstudio_so101/README.md";
        let claim_one = "608122e9ac330a753735f2e18aee73338e9ac407 (MJCF derivation step 1)";
        let claim_two = "aec17bbc256d1a7342d53aaa4950595d4c30b40d (MJCF derivation step 2)";
        let annotated = |claim: &str| {
            format!(
                "    claim: {claim}\n      source_url: {source_url}\n      the pin commit equals this claim; the conflict stays unresolved\n"
            )
        };

        let mut overlay = fixture_overlay();
        overlay.pin.commit = "608122e9ac330a753735f2e18aee73338e9ac407".to_owned();
        let out = run_preflight_on_joined(&bundle, &overlay);
        assert_eq!(
            out.matches("the pin commit equals this claim").count(),
            1,
            "{out}"
        );
        assert!(out.contains(&annotated(claim_one)), "{out}");
        assert!(!out.contains(&annotated(claim_two)), "{out}");

        overlay.pin.commit = "aec17bbc256d1a7342d53aaa4950595d4c30b40d".to_owned();
        let out2 = run_preflight_on_joined(&bundle, &overlay);
        assert_eq!(
            out2.matches("the pin commit equals this claim").count(),
            1,
            "{out2}"
        );
        assert!(out2.contains(&annotated(claim_two)), "{out2}");
        assert!(!out2.contains(&annotated(claim_one)), "{out2}");
        assert!(!out2.contains("Overview link"), "{out2}");
    }

    #[test]
    fn so101_pinned_bundle_matches_committed_golden_output() {
        let pinned_dir = format!(
            "{}/fixtures/bundles/so101-pinned",
            env!("CARGO_MANIFEST_DIR")
        );
        let overlay_path = format!(
            "{}/fixtures/overlays/so101-mjcf-pin.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let expected = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/preflight-expected-pinned.txt"
        ));
        let out = preflight_bundle(&pinned_dir, &overlay_path).expect("pinned preflight");
        assert_eq!(out, expected);
        assert!(!out.contains("1006labs/so101-table-clean-mujoco"), "{out}");
    }

    #[test]
    fn unknown_pin_asset_is_refused() {
        let bundle = search_bundle();
        let mut overlay = fixture_overlay();
        overlay.pin.asset = "missing-sim-asset".to_owned();
        let intents = compile_intents().expect("intents");
        let robot_id = pinned_robot_id(&intents).expect("robot");
        let groups = conflict_groups(&bundle.conflicts).expect("groups");
        let err = join_bundle(&bundle.nodes, &bundle.edges, &groups, &overlay, &robot_id)
            .expect_err("bad asset");
        assert!(err.contains("SimulationAsset"), "{err}");
    }

    #[test]
    fn non_asset_or_dataset_kind_as_pin_is_refused() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let base = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-dataset-revision.json"
        ));
        for asset in ["DozenDucc/smolvla3", "SO-101"] {
            let raw = base.replace(
                "\"asset\": \"youliangtan/so101-table-cleanup\"",
                &format!("\"asset\": \"{asset}\""),
            );
            let tmp = std::env::temp_dir().join(format!(
                "priora-overlay-kind-{}-{}",
                asset.replace('/', "-"),
                std::process::id()
            ));
            std::fs::write(&tmp, raw).expect("temp overlay");
            let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("bad kind");
            assert!(err.contains("SimulationAsset or Dataset"), "{err}");
            let _ = std::fs::remove_file(&tmp);
        }
        let linked_two = base
            .replace(
                "\"asset\": \"youliangtan/so101-table-cleanup\"",
                "\"asset\": \"arash2060/so101-generalist-pretrain-v1\"",
            )
            .replace(
                "f9b5e3f004d4dceee8bc8efbaf55cd013e46b707",
                "d9fd943b692b8c10ad07017377f65162a9d3d661",
            )
            .replace(
                "youliangtan/so101-table-cleanup/blob/f9b5e3f004d4dceee8bc8efbaf55cd013e46b707",
                "arash2060/so101-generalist-pretrain-v1/blob/d9fd943b692b8c10ad07017377f65162a9d3d661",
            );
        let tmp = std::env::temp_dir().join(format!("priora-overlay-ds2-{}", std::process::id()));
        std::fs::write(&tmp, linked_two).expect("temp overlay");
        let out = preflight_bundle(&dir, tmp.to_str().unwrap()).expect("arash dataset pin");
        assert!(out.contains(
            "pins arash2060/so101-generalist-pretrain-v1 at d9fd943b692b8c10ad07017377f65162a9d3d661"
        ));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn dataset_revision_golden_matches_committed_expected_output() {
        let bytes = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-dataset-revision.json"
        ));
        assert!(bytes.ends_with(b"}\n"), "single trailing newline");
        let _no_net = crate::live::install_fetch_hook(|url| {
            panic!("preflight must not call live fetch for {url}")
        });
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let overlay = format!(
            "{}/fixtures/overlays/so101-dataset-revision.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let expected = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/preflight-dataset-expected.txt"
        ));
        let out = preflight_bundle(&dir, &overlay).expect("dataset preflight");
        assert_eq!(out, expected);
        assert_eq!(preflight_bundle(&dir, &overlay).expect("again"), expected);
        assert!(
            !out.contains("derived_from: local:"),
            "must not invent derived_from edge to local overlay"
        );
    }

    #[test]
    fn unlinked_disputed_dataset_pin_reports_conflict_without_inventing_uses_edge() {
        use crate::parquet::{read_table, write_table, Table};

        let src_dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let bundle_dir = std::env::temp_dir().join(format!(
            "priora-bundle-disputed-dataset-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&bundle_dir);
        std::fs::create_dir_all(&bundle_dir).expect("temp bundle dir");
        for name in ["manifest.json", "nodes.parquet", "edges.parquet"] {
            std::fs::copy(format!("{src_dir}/{name}"), bundle_dir.join(name))
                .expect("copy bundle file");
        }
        // Make dataset-robot-type an unresolved conflict between two declared structured fields.
        let mut conflicts = read_table(&format!("{src_dir}/conflicts.parquet")).expect("conflicts");
        for row in &mut conflicts {
            if column(row, "conflict_id") == Some("dataset-robot-type") {
                for (key, value) in row.iter_mut() {
                    match key.as_str() {
                        "status" => *value = Some("unresolved".to_owned()),
                        "claim_evidence_kind" => {
                            *value = Some("declared_structured_field".to_owned())
                        }
                        "resolution_rule" | "resolved_value" | "resolved_source_url" => {
                            *value = None
                        }
                        _ => {}
                    }
                }
            }
        }
        write_table(
            bundle_dir.join("conflicts.parquet").to_str().unwrap(),
            &Table::from_rows(&conflicts),
        )
        .expect("write conflicts");

        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-dataset-revision.json"
        ))
        .replace(
            "so101-dataset-revision-example",
            "so101-disputed-dataset-example",
        )
        .replace(
            "\"asset\": \"youliangtan/so101-table-cleanup\"",
            "\"asset\": \"lerobot/svla_so101_pickplace\"",
        )
        .replace(
            "f9b5e3f004d4dceee8bc8efbaf55cd013e46b707",
            "f641879e22172be7e8161d5e6c1503c2d2feb657",
        )
        .replace(
            "youliangtan/so101-table-cleanup",
            "lerobot/svla_so101_pickplace",
        );
        let tmp =
            std::env::temp_dir().join(format!("priora-overlay-disputed-{}", std::process::id()));
        std::fs::write(&tmp, raw).expect("temp overlay");
        let out = preflight_bundle(bundle_dir.to_str().unwrap(), tmp.to_str().unwrap())
            .expect("disputed dataset pin");
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_dir_all(&bundle_dir);
        assert!(
            !out.contains("  uses lerobot/svla_so101_pickplace "),
            "must not invent a uses edge for the disputed svla dataset:\n{out}"
        );
        let (_, conflicts) = out
            .split_once("Unresolved public conflicts on affected assets:\n")
            .expect("affected conflicts section");
        let (affected, other) = conflicts
            .split_once("Other unresolved public conflicts")
            .expect("other conflicts section");
        assert!(affected.contains("[dataset-robot-type]"), "{out}");
        assert!(
            affected.contains("so100_follower (meta/info.json declares robot_type so100_follower)"),
            "{out}"
        );
        assert!(other.contains(": none\n"), "{out}");
    }

    #[test]
    fn unlinked_undisputed_dataset_pin_is_refused() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-dataset-revision.json"
        ))
        .replace(
            "\"asset\": \"youliangtan/so101-table-cleanup\"",
            "\"asset\": \"armnet/armnetbench_v01_lerobot_so101\"",
        );
        let tmp =
            std::env::temp_dir().join(format!("priora-overlay-unlinked-{}", std::process::id()));
        std::fs::write(&tmp, raw).expect("temp overlay");
        let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("unlinked dataset");
        let _ = std::fs::remove_file(&tmp);
        assert!(err.contains("uses"), "{err}");
    }

    fn production_src_rs_files() -> BTreeSet<String> {
        use std::path::Path;
        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = BTreeSet::new();
        fn walk(dir: &Path, base: &Path, out: &mut BTreeSet<String>) {
            for entry in std::fs::read_dir(dir)
                .unwrap_or_else(|error| panic!("read src directory '{}': {error}", dir.display()))
            {
                let path = entry.expect("src entry").path();
                if path.is_dir() {
                    walk(&path, base, out);
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                    let relative = path
                        .strip_prefix(base)
                        .unwrap_or_else(|error| {
                            panic!("path '{}' is not under src: {error}", path.display())
                        })
                        .to_string_lossy()
                        .into_owned();
                    out.insert(relative);
                }
            }
        }
        walk(&src_dir, &src_dir, &mut files);
        files
    }

    #[test]
    fn offline_production_modules_cover_all_non_live_src_files() {
        let scanned: BTreeSet<&str> = OFFLINE_PRODUCTION_SOURCES
            .iter()
            .map(|(name, _)| *name)
            .collect();
        let excluded = [
            "live.rs",
            "http_bundle.rs",
            "published.rs",
            "tests.rs",
            "helper_tests.rs",
        ];
        for relative in production_src_rs_files() {
            if excluded.contains(&relative.as_str()) {
                continue;
            }
            assert!(
                scanned.contains(relative.as_str()),
                "OFFLINE_PRODUCTION_SOURCES must include src/{relative}"
            );
        }
        for (module, source) in OFFLINE_PRODUCTION_SOURCES {
            if matches!(
                *module,
                "preflight.rs" | "ask.rs" | "ask_search.rs" | "bundle.rs" | "compare.rs"
            ) {
                let prod = production_rust_before_tests(source);
                assert!(
                    !prod.contains("crate::live") && !prod.contains("fetch_text"),
                    "preflight path module {module} must not call live fetch"
                );
            }
        }
    }

    #[test]
    fn commit_must_be_40_lowercase_hex_characters() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let base = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-mjcf-pin.json"
        ));
        for (commit, needle) in [
            ("608122e9ac330a753735f2e18aee73338e9ac40", "40 lowercase"),
            ("608122E9AC330A753735F2E18AEE73338E9AC407", "40 lowercase"),
        ] {
            let raw = base.replace("608122e9ac330a753735f2e18aee73338e9ac407", commit);
            let tmp = std::env::temp_dir().join(format!("priora-overlay-commit-{commit}"));
            std::fs::write(&tmp, raw).expect("temp");
            let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("bad commit");
            assert!(err.contains(needle), "{err}");
            let _ = std::fs::remove_file(&tmp);
        }
    }

    #[test]
    fn overlay_id_charset_is_enforced() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let base = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-mjcf-pin.json"
        ));
        for (overlay_id, needle) in [
            ("\"overlay_id\": \"\"", "overlay_id"),
            ("\"overlay_id\": \"bad/id\"", "overlay_id"),
        ] {
            let raw = base.replace("\"overlay_id\": \"so101-mjcf-pin-example\"", overlay_id);
            let tmp = std::env::temp_dir().join(format!("priora-overlay-id-{needle}"));
            std::fs::write(&tmp, raw).expect("temp");
            let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("bad id");
            assert!(err.contains(needle), "{err}");
            let _ = std::fs::remove_file(&tmp);
        }
    }

    #[test]
    fn non_https_pin_source_url_is_refused() {
        let dir = format!(
            "{}/fixtures/bundles/so101-search",
            env!("CARGO_MANIFEST_DIR")
        );
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/overlays/so101-mjcf-pin.json"
        ))
        .replace("https://github.com", "http://github.com");
        let tmp = std::env::temp_dir().join(format!("priora-overlay-http-{}", std::process::id()));
        std::fs::write(&tmp, raw).expect("temp");
        let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("http source");
        assert!(err.contains("https://"), "{err}");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn missing_bundle_directory_is_refused() {
        let overlay = format!(
            "{}/fixtures/overlays/so101-mjcf-pin.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let err = preflight_bundle("/no/such/bundle-dir", &overlay).expect_err("missing bundle");
        assert!(err.contains("manifest"), "{err}");
    }
}
