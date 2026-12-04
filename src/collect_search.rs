use std::fs;
use std::path::{Path, PathBuf};

use crate::bundle::{bundle, validate_bundle_rows};
use crate::live::TempDirGuard;
use crate::parquet::{read_table, TableRow};
use crate::search::live_search_write_parquet;

const TABLES: [&str; 3] = ["nodes.parquet", "edges.parquet", "conflicts.parquet"];

type BundleRows<'a> = (&'a [TableRow], &'a [TableRow], &'a [TableRow]);

// Scheduled metadata refresh for Epic D: run the committed #46 finite public
// search (the same caps and queries as `live-search`, bounded by the
// unauthenticated limits recorded in #43 and #46 — GitHub REST 60 requests per
// hour per IP; anonymous Hugging Face Hub limits dated September 2025 and
// marked subject to change: 500 API, 3,000 resolver, and 100 page requests per
// IP per 5-minute window — or read-only public CI tokens), then emit a versioned
// static bundle (manifest plus the three Parquet tables) with public metadata
// only, no videos, no model weights, asserted edges only, and conflicts left
// unresolved. Push any GitHub Actions schedule workflow from
// `templates/collect-search-schedule.yml` by hand; automated runs do not edit
// workflow files.

fn guard_not_fixtures(bundle_dir: &str) -> Result<(), String> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let target = std::env::current_dir()
        .map(|cwd| cwd.join(bundle_dir))
        .unwrap_or_else(|_| PathBuf::from(bundle_dir));
    let mut normalized = PathBuf::new();
    for component in target.components() {
        match component {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::CurDir => {}
            component => normalized.push(component.as_os_str()),
        }
    }
    if normalized == fixtures || normalized.starts_with(&fixtures) {
        return Err(format!(
            "error: '{bundle_dir}' is inside the committed 'fixtures/' directory; collect-search writes only to an output directory of its own"
        ));
    }
    Ok(())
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

pub(crate) fn collect_search(args: &[String]) -> Result<String, String> {
    if args.len() != 4 {
        return Err(format!(
            "error: 'collect-search' needs exactly three arguments: a Parquet directory or the keyword 'live', a bundle directory, and a snapshot id\n\n{}",
            crate::cli::USAGE
        ));
    }
    if args[1] == "live" {
        return collect_search_live(&args[2], &args[3]);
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
            ("status must be exactly 'unresolved'", |rows| {
                set(&mut rows[2][0], "status", "resolved")
            }),
            ("forbidden video/weights metadata", |rows| {
                rows[0][0].push((
                    "video_url".to_owned(),
                    Some("https://example.com/v".to_owned()),
                ))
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

    #[test]
    fn recorded_search_keeps_known_unresolved_conflicts() {
        let rows = live_search_rows();
        let ids: Vec<String> = rows[2]
            .iter()
            .filter_map(|row| {
                row.iter()
                    .find(|(key, _)| key == "conflict_id")
                    .and_then(|(_, value)| value.clone())
            })
            .collect();
        for conflict_id in ["dataset-robot-type", "menagerie-upstream-commit"] {
            assert!(
                ids.iter().any(|id| id == conflict_id),
                "missing conflict {conflict_id}: {ids:?}"
            );
        }
    }
}
