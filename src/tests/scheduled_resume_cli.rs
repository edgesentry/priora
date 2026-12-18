use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::collect_search::{
    collect_search, collect_search_scheduled_with_options, parse_scheduled_options,
};
use crate::scheduled::{
    load_scheduled_definition, ScheduledDefinition, ScheduledStopReason, SCHEDULED_REQUEST_CAP,
};
use crate::scheduled_fetch::{install_scheduled_context, install_scheduled_response_hook};

use super::scheduled_resume::*;
use super::scheduled_support::*;

// ---- CLI options and definition max_items ----

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn scheduled_cli_options_parse_in_any_order_and_reject_bad_combinations() {
    let input = args(&[
        "collect-search",
        "scheduled",
        "bundle",
        "snap",
        "--state-dir",
        "state",
        "--max-items",
        "12",
        "--definition",
        "def.json",
    ]);
    let parsed = parse_scheduled_options(&input).expect("options in any order");
    assert_eq!(parsed.definition, Some("def.json"));
    assert_eq!(parsed.max_items, Some(12));
    assert_eq!(parsed.state_dir, Some("state"));

    let plain = args(&["collect-search", "scheduled", "bundle", "snap"]);
    let none = parse_scheduled_options(&plain).expect("no options");
    assert_eq!(none.definition, None);
    assert_eq!(none.max_items, None);
    assert_eq!(none.state_dir, None);

    for (values, needle) in [
        (
            vec!["collect-search", "scheduled", "bundle"],
            "needs exactly three arguments",
        ),
        (
            vec![
                "collect-search",
                "scheduled",
                "bundle",
                "snap",
                "--max-items",
            ],
            "'--max-items' needs an argument",
        ),
        (
            vec![
                "collect-search",
                "scheduled",
                "bundle",
                "snap",
                "--state-dir",
            ],
            "'--state-dir' needs an argument",
        ),
        (
            vec![
                "collect-search",
                "scheduled",
                "bundle",
                "snap",
                "--max-items",
                "0",
            ],
            "positive whole number",
        ),
        (
            vec![
                "collect-search",
                "scheduled",
                "bundle",
                "snap",
                "--max-items",
                "-3",
            ],
            "positive whole number",
        ),
        (
            vec![
                "collect-search",
                "scheduled",
                "bundle",
                "snap",
                "--max-items",
                "many",
            ],
            "positive whole number",
        ),
        (
            vec![
                "collect-search",
                "scheduled",
                "bundle",
                "snap",
                "--max-items",
                "2",
                "--max-items",
                "3",
            ],
            "'--max-items' is given more than once",
        ),
        (
            vec![
                "collect-search",
                "scheduled",
                "bundle",
                "snap",
                "--state-dir",
                "a",
                "--state-dir",
                "b",
            ],
            "'--state-dir' is given more than once",
        ),
        (
            vec![
                "collect-search",
                "scheduled",
                "bundle",
                "snap",
                "--resume",
                "a",
            ],
            "unexpected collect-search option '--resume'",
        ),
    ] {
        let error = parse_scheduled_options(&args(&values)).expect_err("invalid options");
        assert!(error.contains(needle), "missing {needle:?}: {error}");
    }

    for mode in ["live", "parquet-dir"] {
        for flag in ["--max-items", "--state-dir", "--definition"] {
            let error = collect_search(&args(&[
                "collect-search",
                mode,
                "bundle",
                "snap",
                flag,
                "1",
            ]))
            .expect_err("scheduled-only option on another mode");
            assert!(
                error.contains(&format!(
                    "'{flag}' applies only to 'collect-search scheduled'"
                )),
                "{error}"
            );
        }
    }
}

#[test]
fn definition_max_items_is_optional_positive_and_validated() {
    let base: serde_json::Value =
        serde_json::from_str(crate::embedded::SEARCH_SO101_SCHEDULED_JSON)
            .expect("medium definition");
    assert_eq!(
        load_scheduled_definition(&base.to_string(), "max-items-test")
            .expect("definition without max_items")
            .max_items,
        None
    );
    let mut with_cap = base.clone();
    with_cap["max_items"] = serde_json::json!(7);
    assert_eq!(
        load_scheduled_definition(&with_cap.to_string(), "max-items-test")
            .expect("definition with max_items")
            .max_items,
        Some(7)
    );
    for (value, needle) in [
        (serde_json::json!(0), "max_items cap of 0"),
        (serde_json::json!("7"), "not a number"),
        (serde_json::json!(-1), "not a positive whole number"),
        (serde_json::json!(1.5), "not a positive whole number"),
    ] {
        let mut bad = base.clone();
        bad["max_items"] = value;
        let error = load_scheduled_definition(&bad.to_string(), "max-items-test")
            .expect_err("invalid max_items");
        assert!(error.contains(needle), "missing {needle:?}: {error}");
    }
}

fn cli_run(
    tag: &str,
    definition: &ScheduledDefinition,
    bundle_dir: &str,
    max_items: Option<usize>,
    state_dir: Option<&str>,
    responses: ResponseMap,
) -> Result<String, String> {
    let log = Arc::new(Mutex::new(Vec::new()));
    let _response_guard =
        install_scheduled_response_hook(scheduled_transport(responses, Arc::clone(&log)));
    let time = fake_time();
    let _context_guard = install_scheduled_context(fake_context(
        "scheduled-resume-token",
        SCHEDULED_REQUEST_CAP,
        &time,
    ));
    let _ = tag;
    collect_search_scheduled_with_options(
        "scheduled-resume-token".to_owned(),
        definition,
        bundle_dir,
        "scheduled-resume-cli",
        max_items,
        state_dir,
    )
}

#[test]
fn cli_max_items_overrides_definition_and_state_dir_resume_replaces_the_partial_bundle() {
    let prefix = "resume-cli/dataset";
    let (ids, responses) = dataset_responses(prefix, 5);
    let (root, _root_guard) = temp_dir("cli");
    let bundle_dir = format!("{root}/bundle");
    let state_dir = format!("{root}/state");
    let mut def = definition(5);
    def.max_items = Some(4);

    let first = cli_run(
        "cli-first",
        &def,
        &bundle_dir,
        Some(2),
        Some(&state_dir),
        responses.clone(),
    )
    .expect("first CLI run stops at --max-items");
    assert!(
        first.contains("scheduled collection stop reason: target_count"),
        "{first}"
    );
    assert_eq!(collected(&bundle_dir, prefix), ids[..2].to_vec());
    assert!(Path::new(&bundle_dir).join("manifest.json").is_file());

    let second = cli_run(
        "cli-second",
        &definition(5),
        &bundle_dir,
        None,
        Some(&state_dir),
        responses.clone(),
    )
    .expect("resumed CLI run replaces the partial bundle");
    assert!(
        second.contains("scheduled collection stop reason: complete"),
        "{second}"
    );
    assert_eq!(collected(&bundle_dir, prefix), ids);

    // Without --state-dir an existing bundle is still refused.
    let refused = cli_run(
        "cli-third",
        &definition(5),
        &bundle_dir,
        None,
        None,
        responses,
    )
    .expect_err("no-overwrite without --state-dir");
    assert!(!refused.is_empty());
    assert_eq!(collected(&bundle_dir, prefix), ids);
}

#[test]
fn definition_max_items_stops_with_target_count() {
    let prefix = "resume-defmax/dataset";
    let (ids, responses) = dataset_responses(prefix, 5);
    let mut def = definition(5);
    def.max_items = Some(3);
    let run = run("defmax", &def, None, responses);
    assert_eq!(run.stop_reason(), ScheduledStopReason::TargetCount);
    assert_eq!(collected(&run.out, prefix), ids[..3].to_vec());
}
