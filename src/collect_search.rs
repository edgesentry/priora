use crate::attribution::ATTRIBUTION_FILE;
use crate::bundle::{bundle_validated_rows, validate_bundle_rows};
use crate::embedded::guard_output_not_committed_fixtures;
use crate::live::TempDirGuard;
use crate::parquet::{read_table, TableRow};
use crate::scheduled::{
    load_committed_scheduled, load_scheduled_definition, scheduled_search_write_parquet_with_state,
    ScheduledDefinition,
};
use crate::scheduled_fetch::{install_scheduled_context, ScheduledContext, SourceBudgets};
use crate::search::live_search_write_parquet;
use crate::skipped::SKIPPED_FILE;
use std::fs;
use std::path::Path;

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
    bundle_validated_rows(
        parquet_dir,
        bundle_dir,
        snapshot_id,
        &nodes,
        &edges,
        &conflicts,
    )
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

// A resumed scheduled run re-emits into the same bundle directory: the
// earlier partial bundle's outputs are cleared first so the versioned bundle
// write never trips over its own predecessor. Without `--state-dir` the
// fail-closed no-overwrite behaviour is unchanged.
fn clear_prior_bundle_outputs(bundle_dir: &str) -> Result<(), String> {
    if !Path::new(&format!("{bundle_dir}/manifest.json")).exists() {
        return Ok(());
    }
    for file in [
        "manifest.json",
        TABLES[0],
        TABLES[1],
        TABLES[2],
        SKIPPED_FILE,
        ATTRIBUTION_FILE,
    ] {
        let path = format!("{bundle_dir}/{file}");
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "error: cannot replace existing bundle file '{path}': {error}"
                ))
            }
        }
    }
    Ok(())
}

pub(crate) fn collect_search_scheduled_with_options(
    token: String,
    definition: &ScheduledDefinition,
    bundle_dir: &str,
    snapshot_id: &str,
    max_items: Option<usize>,
    state_dir: Option<&str>,
) -> Result<String, String> {
    guard_not_fixtures(bundle_dir)?;
    if let Some(dir) = state_dir {
        guard_output_not_committed_fixtures(dir, "collect-search scheduled")?;
    }
    let mut definition = definition.clone();
    if let Some(max_items) = max_items {
        definition.max_items = Some(max_items);
    }
    let temp = format!(
        "{}/priora-collect-search-scheduled-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&temp);
    let _guard = TempDirGuard(temp.clone());
    let tables = format!("{temp}/tables");
    let result = {
        let budgets = SourceBudgets {
            huggingface: definition.hf_request_cap,
            github: definition.github_request_cap,
            mujoco_menagerie: definition.mujoco_menagerie.request_cap,
        };
        let mut context = ScheduledContext::production(token, definition.request_cap, budgets);
        context.wall_clock_budget_secs = definition.wall_clock_budget_secs;
        let _context = install_scheduled_context(context);
        scheduled_search_write_parquet_with_state(&tables, &definition, state_dir)?
    };
    if state_dir.is_some() {
        clear_prior_bundle_outputs(bundle_dir)?;
    }
    let summary = collect_search_from_parquet(&tables, bundle_dir, snapshot_id)?;
    Ok(format!(
        "{summary}scheduled collection stop reason: {}\n",
        result.stop_reason.as_str()
    ))
}

#[cfg(test)]
pub(crate) fn collect_search_scheduled(
    token: String,
    definition: &ScheduledDefinition,
    bundle_dir: &str,
    snapshot_id: &str,
) -> Result<String, String> {
    collect_search_scheduled_with_options(token, definition, bundle_dir, snapshot_id, None, None)
}

#[derive(Default, Debug)]
pub(crate) struct ScheduledOptions<'a> {
    pub(crate) definition: Option<&'a str>,
    pub(crate) max_items: Option<usize>,
    pub(crate) state_dir: Option<&'a str>,
}

fn usage_error() -> String {
    format!(
        "error: 'collect-search' needs exactly three arguments: a Parquet directory, 'live', or 'scheduled', a bundle directory, and a snapshot id, plus optional '--definition <PATH>', '--max-items <N>', and '--state-dir <DIR>'\n\n{}",
        crate::cli::USAGE
    )
}

fn parse_max_items(value: &str) -> Result<usize, String> {
    match value.parse::<usize>() {
        Ok(parsed) if parsed >= 1 => Ok(parsed),
        _ => Err(format!(
            "error: '--max-items' needs a positive whole number of items, got '{value}'\n"
        )),
    }
}

// Optional flags of 'collect-search scheduled', in any order after the three
// positional arguments: '--definition <PATH>', '--max-items <N>', and
// '--state-dir <DIR>', each at most once.
pub(crate) fn parse_scheduled_options(args: &[String]) -> Result<ScheduledOptions<'_>, String> {
    if args.len() < 4 {
        return Err(usage_error());
    }
    let mut options = ScheduledOptions::default();
    let mut index = 4;
    while index < args.len() {
        let flag = args[index].as_str();
        if !matches!(flag, "--definition" | "--max-items" | "--state-dir") {
            return Err(format!(
                "error: unexpected collect-search option '{flag}'; the options are '--definition <PATH>', '--max-items <N>', and '--state-dir <DIR>'\n"
            ));
        }
        let Some(value) = args.get(index + 1) else {
            return Err(format!(
                "error: collect-search option '{flag}' needs an argument\n"
            ));
        };
        let duplicate =
            || format!("error: collect-search option '{flag}' is given more than once\n");
        match flag {
            "--definition" => {
                if options.definition.is_some() {
                    return Err(duplicate());
                }
                options.definition = Some(value.as_str());
            }
            "--max-items" => {
                if options.max_items.is_some() {
                    return Err(duplicate());
                }
                options.max_items = Some(parse_max_items(value)?);
            }
            "--state-dir" => {
                if options.state_dir.is_some() {
                    return Err(duplicate());
                }
                options.state_dir = Some(value.as_str());
            }
            _ => unreachable!("the flag match above covers every accepted option"),
        }
        index += 2;
    }
    Ok(options)
}

fn reject_non_scheduled_options(options: &ScheduledOptions<'_>) -> Result<(), String> {
    for (present, flag) in [
        (options.definition.is_some(), "--definition"),
        (options.max_items.is_some(), "--max-items"),
        (options.state_dir.is_some(), "--state-dir"),
    ] {
        if present {
            return Err(format!(
                "error: '{flag}' applies only to 'collect-search scheduled'\n"
            ));
        }
    }
    Ok(())
}

pub(crate) fn collect_search(args: &[String]) -> Result<String, String> {
    let options = parse_scheduled_options(args)?;
    if args[1] == "live" {
        reject_non_scheduled_options(&options)?;
        return collect_search_live(&args[2], &args[3]);
    }
    if args[1] == "scheduled" {
        let definition = resolve_scheduled_definition(options.definition)?;
        let token = std::env::var(crate::scheduled::SCHEDULED_TOKEN_ENV)
            .ok()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                "error: collect-search scheduled requires PRIORA_GITHUB_TOKEN; it does not fall back to unauthenticated GitHub REST\n".to_owned()
            })?;
        return collect_search_scheduled_with_options(
            token,
            &definition,
            &args[2],
            &args[3],
            options.max_items,
            options.state_dir,
        );
    }
    reject_non_scheduled_options(&options)?;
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
