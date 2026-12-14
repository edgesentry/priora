use relate::Value;

use crate::ask::{compile_intent, load_graph};
use crate::bundle::{load_bundle, Bundle};
use crate::parquet::TableRow;

use super::ask::{
    bundle_lists_unlinked_sources, compile_unlinked_opened_evaluation_intent, row_text_by_column,
};
use super::{INTENT, OPENED_EVALUATION_SOURCE_KIND, SIMULATION_EVALUATION_KIND};

const FORMAT: &str = "priora-evaluation-evidence";
const FORMAT_VERSION: &str = "1";
const ROBOT_KIND: &str = "Robot";
const MODEL_KIND: &str = "Model";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct LinkedEvaluationRow {
    model: String,
    evaluation: String,
    environment: String,
    model_version: String,
    environment_version: String,
    license: Option<String>,
    metric: String,
    seed: Option<String>,
    score: Option<String>,
    asserting_source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct UnlinkedSourceRow {
    id: String,
    source_url: String,
    missing_required_field: String,
}

fn cell<'a>(row: &'a TableRow, name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.as_deref())
}

fn has_node_with_kind_and_id(nodes: &[TableRow], kind: &str, id: &str) -> bool {
    nodes
        .iter()
        .any(|row| cell(row, "kind") == Some(kind) && cell(row, "id") == Some(id))
}

pub(super) fn require_evaluation_bundle(bundle: &Bundle) -> Result<(), String> {
    let has_evaluation_rows = bundle.nodes.iter().any(|row| {
        matches!(
            cell(row, "kind"),
            Some(SIMULATION_EVALUATION_KIND) | Some(OPENED_EVALUATION_SOURCE_KIND)
        )
    });
    if has_evaluation_rows {
        return Ok(());
    }
    Err(format!(
        "error: bundle '{}' is not an evaluation bundle (no {SIMULATION_EVALUATION_KIND} or {OPENED_EVALUATION_SOURCE_KIND} nodes); pass an evaluation bundle produced by 'priora collect-evaluations' or 'priora collect-latchbench', not a search-only bundle\n",
        bundle.snapshot_id
    ))
}

fn non_empty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

fn render_report_json(
    snapshot_id: &str,
    model_id: &str,
    robot_id: &str,
    linked: &[LinkedEvaluationRow],
    unlinked: &[UnlinkedSourceRow],
) -> Result<String, String> {
    let linked_json: Vec<serde_json::Value> = linked
        .iter()
        .map(|row| {
            let mut obj = serde_json::Map::new();
            obj.insert("model".to_owned(), row.model.clone().into());
            obj.insert("evaluation".to_owned(), row.evaluation.clone().into());
            obj.insert("environment".to_owned(), row.environment.clone().into());
            obj.insert("model_version".to_owned(), row.model_version.clone().into());
            obj.insert(
                "environment_version".to_owned(),
                row.environment_version.clone().into(),
            );
            if let Some(license) = &row.license {
                obj.insert("license".to_owned(), license.clone().into());
            }
            obj.insert("metric".to_owned(), row.metric.clone().into());
            match &row.seed {
                Some(seed) => {
                    obj.insert("seed".to_owned(), seed.clone().into());
                    obj.insert("seed_absent".to_owned(), false.into());
                }
                None => {
                    obj.insert("seed_absent".to_owned(), true.into());
                }
            }
            match &row.score {
                Some(score) => {
                    obj.insert("score".to_owned(), score.clone().into());
                    obj.insert("score_absent".to_owned(), false.into());
                }
                None => {
                    obj.insert("score_absent".to_owned(), true.into());
                }
            }
            obj.insert(
                "asserting_source".to_owned(),
                row.asserting_source.clone().into(),
            );
            serde_json::Value::Object(obj)
        })
        .collect();

    let unlinked_json: Vec<serde_json::Value> = unlinked
        .iter()
        .map(|row| {
            let mut obj = serde_json::Map::new();
            obj.insert("id".to_owned(), row.id.clone().into());
            obj.insert("source_url".to_owned(), row.source_url.clone().into());
            obj.insert(
                "missing_required_field".to_owned(),
                row.missing_required_field.clone().into(),
            );
            serde_json::Value::Object(obj)
        })
        .collect();

    let mut root = serde_json::Map::new();
    root.insert("format".to_owned(), FORMAT.into());
    root.insert("format_version".to_owned(), FORMAT_VERSION.into());
    root.insert("snapshot_id".to_owned(), snapshot_id.into());
    root.insert("model".to_owned(), model_id.into());
    root.insert("robot".to_owned(), robot_id.into());
    root.insert(
        "linked_evaluations".to_owned(),
        serde_json::Value::Array(linked_json),
    );
    root.insert(
        "unlinked_sources".to_owned(),
        serde_json::Value::Array(unlinked_json),
    );

    let text = serde_json::to_string_pretty(&serde_json::Value::Object(root))
        .map_err(|error| format!("error: cannot serialize evaluation report JSON: {error}\n"))?;
    Ok(format!("{text}\n"))
}

pub(super) fn ask_evaluations_report_from_bundle(
    bundle: &Bundle,
    model_id: &str,
    robot_id: &str,
) -> Result<String, String> {
    require_evaluation_bundle(bundle)?;
    if !has_node_with_kind_and_id(&bundle.nodes, ROBOT_KIND, robot_id) {
        return Err(format!(
            "error: unknown robot id '{robot_id}' in bundle '{}'\n",
            bundle.snapshot_id
        ));
    }
    if !has_node_with_kind_and_id(&bundle.nodes, MODEL_KIND, model_id) {
        return Err(format!(
            "error: unknown model id '{model_id}' in bundle '{}'\n",
            bundle.snapshot_id
        ));
    }

    let intent = compile_intent(INTENT)?;
    let mut params = intent.params.clone();
    let robot_param_key = params
        .iter()
        .find_map(|(key, value)| {
            (value.as_string() == Some(intent.robot_id.as_str())).then(|| key.clone())
        })
        .ok_or_else(|| "error: evaluation intent has no bound robot id parameter\n".to_owned())?;
    params.insert(robot_param_key, Value::String(robot_id.into()));

    let mut graph = load_graph(&bundle.nodes, &bundle.edges)?;
    let returned = graph
        .query_with_params(&intent.query, params)
        .map_err(|error| format!("error: the evaluation intent query failed: {error}\n"))?;
    let columns = &returned.header.columns;

    let mut linked: Vec<LinkedEvaluationRow> = returned
        .rows
        .iter()
        .filter(|row| row_text_by_column(row, columns, "model") == model_id)
        .map(|row| LinkedEvaluationRow {
            model: row_text_by_column(row, columns, "model").to_owned(),
            evaluation: row_text_by_column(row, columns, "evaluation").to_owned(),
            environment: row_text_by_column(row, columns, "environment").to_owned(),
            model_version: row_text_by_column(row, columns, "model_version").to_owned(),
            environment_version: row_text_by_column(row, columns, "environment_version").to_owned(),
            license: non_empty(row_text_by_column(row, columns, "license")),
            metric: row_text_by_column(row, columns, "metric").to_owned(),
            seed: non_empty(row_text_by_column(row, columns, "seed")),
            score: non_empty(row_text_by_column(row, columns, "score")),
            asserting_source: row_text_by_column(row, columns, "source").to_owned(),
        })
        .collect();
    linked.sort();

    let mut unlinked = Vec::new();
    if bundle_lists_unlinked_sources(&bundle.nodes) {
        let unlinked_intent = compile_unlinked_opened_evaluation_intent()?;
        let unlinked_returned = graph
            .query_with_params(&unlinked_intent.query, unlinked_intent.params.clone())
            .map_err(|error| {
                format!("error: the unlinked opened evaluation intent query failed: {error}\n")
            })?;
        let unlinked_columns = &unlinked_returned.header.columns;
        for row in &unlinked_returned.rows {
            unlinked.push(UnlinkedSourceRow {
                id: row_text_by_column(row, unlinked_columns, "id").to_owned(),
                source_url: row_text_by_column(row, unlinked_columns, "source_url").to_owned(),
                missing_required_field: row_text_by_column(
                    row,
                    unlinked_columns,
                    "missing_required_field",
                )
                .to_owned(),
            });
        }
        unlinked.sort();
    }

    render_report_json(&bundle.snapshot_id, model_id, robot_id, &linked, &unlinked)
}

pub(crate) fn ask_evaluations_report(
    bundle_dir: &str,
    model_id: &str,
    robot_id: &str,
) -> Result<String, String> {
    let bundle = load_bundle(bundle_dir)?;
    ask_evaluations_report_from_bundle(&bundle, model_id, robot_id)
}
