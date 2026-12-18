use crate::bundle::{bundle, validate_bundle_rows};
use crate::embedded::guard_output_not_committed_fixtures;
use crate::live::TempDirGuard;
use crate::parquet::{read_table, TableRow};
use crate::scheduled::{
    load_committed_scheduled, load_scheduled_definition,
    scheduled_search_write_parquet_with_definition, ScheduledDefinition,
};
use crate::scheduled_fetch::{install_scheduled_context, ScheduledContext, SourceBudgets};
use crate::search::live_search_write_parquet;
use std::fs;

const TABLES: [&str; 3] = ["nodes.parquet", "edges.parquet", "conflicts.parquet"];

type BundleRows<'a> = (&'a [TableRow], &'a [TableRow], &'a [TableRow]);

// Scheduled metadata refresh uses its own Medium definition, scoped token,
// request/wall-clock budgets, and skip sidecar, then emits the same versioned
// static bundle shape. Client live-search remains unauthenticated and capped.
// Push any GitHub Actions schedule workflow from
// `templates/collect-search-schedule.yml` by hand; automated runs do not edit
// workflow files.

fn guard_not_fixtures(bundle_dir: &str) -> Result<(), String> {
    guard_output_not_committed_fixtures(bundle_dir, "collect-search")
}

fn read_parquet_dir(parquet_dir: &str) -> Result<[Vec<TableRow>; 3], String> {
    let nodes = read_table(&format!("{parquet_dir}/{}", TABLES[0]))?;
    let edges = read_table(&format!("{parquet_dir}/{}", TABLES[1]))?;
    let conflicts = read_table(&format!("{parquet_dir}/{}", TABLES[2]))?;
    Ok([nodes, edges, conflicts])
}

fn refuse_invalid_parquet(place: &str, rows: BundleRows<'_>) -> Result<(), String> {
    let violations = validate_bundle_rows(rows.0, rows.1, rows.2);
    if violations.is_empty() {
        return Ok(());
    }
    let mut message = format!("error: invalid bundle rows in '{place}'\n");
    for violation in violations {
        message.push_str(&format!("  {violation}\n"));
    }
    Err(message)
}

pub(crate) fn collect_search_from_parquet(
    parquet_dir: &str,
    bundle_dir: &str,
    snapshot_id: &str,
) -> Result<String, String> {
    guard_not_fixtures(bundle_dir)?;
    let [nodes, edges, conflicts] = read_parquet_dir(parquet_dir)?;
    refuse_invalid_parquet(parquet_dir, (&nodes, &edges, &conflicts))?;
    bundle(parquet_dir, bundle_dir, snapshot_id)
        .map(|summary| summary.replace("Bundled ", "Collected "))
}

pub(crate) fn collect_search_live(bundle_dir: &str, snapshot_id: &str) -> Result<String, String> {
    guard_not_fixtures(bundle_dir)?;
    let temp = format!(
        "{}/priora-collect-search-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&temp);
    let _guard = TempDirGuard(temp.clone());
    let tables = format!("{temp}/tables");
    live_search_write_parquet(&tables)?;
    collect_search_from_parquet(&tables, bundle_dir, snapshot_id)
}

// The scheduled definition: the embedded committed medium crawl by default,
// or any validated definition file named with '--definition'.
pub(crate) fn resolve_scheduled_definition(
    definition_path: Option<&str>,
) -> Result<ScheduledDefinition, String> {
    match definition_path {
        None => load_committed_scheduled(),
        Some(path) => {
            let text = fs::read_to_string(path).map_err(|error| {
                format!("error: cannot read scheduled search definition '{path}': {error}")
            })?;
            load_scheduled_definition(&text, path)
        }
    }
}

pub(crate) fn collect_search_scheduled(
    token: String,
    definition: &ScheduledDefinition,
    bundle_dir: &str,
    snapshot_id: &str,
) -> Result<String, String> {
    guard_not_fixtures(bundle_dir)?;
    let temp = format!(
        "{}/priora-collect-search-scheduled-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&temp);
    let _guard = TempDirGuard(temp.clone());
    let tables = format!("{temp}/tables");
    {
        let budgets = SourceBudgets {
            huggingface: definition.hf_request_cap,
            github: definition.github_request_cap,
            mujoco_menagerie: definition.mujoco_menagerie.request_cap,
        };
        let mut context = ScheduledContext::production(token, definition.request_cap, budgets);
        context.wall_clock_budget_secs = definition.wall_clock_budget_secs;
        let _context = install_scheduled_context(context);
        scheduled_search_write_parquet_with_definition(&tables, definition)?;
    }
    collect_search_from_parquet(&tables, bundle_dir, snapshot_id)
}

fn parse_definition_option(args: &[String]) -> Result<Option<&str>, String> {
    match args.len() {
        4 => Ok(None),
        6 if args[4] == "--definition" => Ok(Some(args[5].as_str())),
        6 => Err(format!(
            "error: unexpected collect-search option '{}'; the only option is '--definition <PATH>'\n",
            args[4]
        )),
        _ => Err(format!(
            "error: 'collect-search' needs exactly three arguments: a Parquet directory, 'live', or 'scheduled', a bundle directory, and a snapshot id, plus an optional '--definition <PATH>'\n\n{}",
            crate::cli::USAGE
        )),
    }
}

pub(crate) fn collect_search(args: &[String]) -> Result<String, String> {
    let definition_path = parse_definition_option(args)?;
    if args[1] == "live" {
        if definition_path.is_some() {
            return Err(
                "error: '--definition' applies only to 'collect-search scheduled'\n".to_owned(),
            );
        }
        return collect_search_live(&args[2], &args[3]);
    }
    if args[1] == "scheduled" {
        let definition = resolve_scheduled_definition(definition_path)?;
        let token = std::env::var(crate::scheduled::SCHEDULED_TOKEN_ENV)
            .ok()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                "error: collect-search scheduled requires PRIORA_GITHUB_TOKEN; it does not fall back to unauthenticated GitHub REST\n".to_owned()
            })?;
        return collect_search_scheduled(token, &definition, &args[2], &args[3]);
    }
    if definition_path.is_some() {
        return Err(
            "error: '--definition' applies only to 'collect-search scheduled'\n".to_owned(),
        );
    }
    collect_search_from_parquet(&args[1], &args[2], &args[3])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parquet::read_table;

    type Rows = [Vec<TableRow>; 3];

    fn rows(name: &str) -> Rows {
        let dir = format!("{}/fixtures/bundles/{name}", env!("CARGO_MANIFEST_DIR"));
        let read = |table| read_table(&format!("{dir}/{table}.parquet")).expect("recorded table");
        [read("nodes"), read("edges"), read("conflicts")]
    }

    fn live_search_rows() -> Rows {
        let dir = format!("{}/fixtures/live-search", env!("CARGO_MANIFEST_DIR"));
        let read = |table| read_table(&format!("{dir}/{table}.parquet")).expect("recorded table");
        [read("nodes"), read("edges"), read("conflicts")]
    }

    fn set(row: &mut TableRow, column: &str, value: &str) {
        row.iter_mut()
            .find(|(key, _)| key == column)
            .expect("recorded column")
            .1 = Some(value.to_owned());
    }

    fn assert_refused(rows: &Rows, needle: &str) {
        let err = refuse_invalid_parquet("recorded", (&rows[0], &rows[1], &rows[2]))
            .expect_err("invalid rows must be refused");
        assert!(err.contains(needle), "missing {needle:?} in {err}");
    }

    #[test]
    fn recorded_search_tables_pass_emit_guards() {
        let rows = live_search_rows();
        assert!(refuse_invalid_parquet("recorded", (&rows[0], &rows[1], &rows[2])).is_ok());
    }

    #[test]
    fn emit_guard_cases() {
        type Mutate = fn(&mut Rows);
        let cases: &[(&str, Mutate)] = &[
            ("unknown property", |rows| {
                rows[0][0].push(("mystery".to_owned(), Some("x".to_owned())))
            }),
            ("asserting_source must be non-empty", |rows| {
                set(&mut rows[1][0], "asserting_source", "")
            }),
            ("start with https://", |rows| {
                set(
                    &mut rows[1][0],
                    "asserting_source",
                    "http://example.com/claim",
                )
            }),
            ("does not match evidence-kind resolution rule", |rows| {
                for row in &mut rows[2] {
                    if row
                        .iter()
                        .find(|(k, _)| k == "conflict_id")
                        .and_then(|(_, v)| v.as_deref())
                        == Some("dataset-robot-type")
                    {
                        set(row, "status", "unresolved");
                    }
                }
            }),
            ("forbidden video/weights metadata", |rows| {
                rows[0][0].push((
                    "video_url".to_owned(),
                    Some("https://example.com/v".to_owned()),
                ))
            }),
            ("forbidden local overlay prefix", |rows| {
                set(&mut rows[0][0], "id", "local:probe")
            }),
            ("not recorded on either endpoint", |rows| {
                set(
                    &mut rows[1][0],
                    "asserting_source",
                    "https://example.com/invented-ungrounded-assertion",
                )
            }),
        ];
        for (needle, mutate) in cases {
            let mut rows = live_search_rows();
            mutate(&mut rows);
            assert_refused(&rows, needle);
        }
    }

    #[test]
    fn missing_edge_endpoint_is_rejected_before_emit() {
        let mut rows = rows("so101-pinned");
        set(&mut rows[1][0], "to", "missing-node");
        assert_refused(&rows, "'to' endpoint 'missing-node' not found");
    }
}
