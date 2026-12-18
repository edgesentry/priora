use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use crate::cli::run;
use crate::json::{text, Json};
use crate::live::{fetch_hook_installed, install_fetch_hook, pins_manifest, TempDirGuard};
use crate::parquet::{conflicts_table, edges_table, nodes_table, write_table};
use crate::rebuild::rebuild_document;
use crate::robot_profile::matches_robot_name;
use crate::search::{
    dataset_pins, github_repositories_search_url, live_search_fetch_and_answer,
    load_committed_search, repo_pins, FetchOutcome, FetchedRepo, GITHUB_REST_REQUESTS_CEILING,
};

use super::support::*;

// ---- the #57 follow-up: offline request budgets and dispute-edge rules ----

// The host of an https URL: between the scheme and the first '/'.
fn url_host(url: &str) -> &str {
    let rest = url.strip_prefix("https://").unwrap_or(url);
    &rest[..rest.find('/').unwrap_or(rest.len())]
}

#[test]
fn a_full_cap_offline_live_search_stays_within_the_documented_request_budget() {
    // The whole live-search fetch path — the six pinned sources, the ten
    // datasets and three repositories a full-cap search takes, the
    // rebuild, the tables, and the answer — against a fake transport that
    // records every URL and serves canned bodies. No network: a URL the
    // canned bodies do not carry fails the run instead of reaching curl.
    let out_dir = format!(
        "{}/priora-live-search-offline-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _out = TempDirGuard(out_dir.clone());

    let recorded = Rc::new(RefCell::new(Vec::new()));
    let guard = install_fetch_hook(offline_transport(offline_fetch_bodies(), recorded.clone()));
    let answer = live_search_fetch_and_answer(&out_dir)
        .expect("the offline full-cap live-search run should answer");
    let first_run: Vec<String> = recorded.borrow().clone();

    // The answer proves the fetch path ran all the way through: the
    // linked rows the pinned sources assert and the unlinked rows the
    // search-fetched conflicted assets add.
    assert!(answer.contains("Linked to SO-101"), "{answer}");
    assert!(answer.contains("Unlinked but named SO-101:\n"), "{answer}");
    assert!(answer.contains("someone/so101-urdf-a"), "{answer}");

    // The documented ceiling, held as a count over the recorded URLs
    // whose host is api.github.com.
    let mut rest_requests: Vec<String> = first_run
        .iter()
        .filter(|url| url_host(url) == "api.github.com")
        .cloned()
        .collect();
    assert!(
        rest_requests.len() <= GITHUB_REST_REQUESTS_CEILING,
        "one full-cap live-search run issued {} GitHub REST requests, over the documented \
         ceiling of {}: {rest_requests:?}",
        rest_requests.len(),
        GITHUB_REST_REQUESTS_CEILING,
    );

    // The nine requests the worst-case comment documents, exactly: the
    // two pinned revisions, the one search, and one revision HEAD plus one
    // README resolution per repository at the cap's ceiling.
    let definition = load_committed_search().expect("the committed search should load");
    let mut expected_rest = vec![
        "https://api.github.com/repos/TheRobotStudio/SO-ARM100/commits/HEAD".to_owned(),
        "https://api.github.com/repos/google-deepmind/mujoco_menagerie/commits?path=robotstudio_so101&per_page=1"
            .to_owned(),
        github_repositories_search_url(&definition),
        "https://api.github.com/repos/someone/so101-urdf-a/commits/HEAD".to_owned(),
        "https://api.github.com/repos/someone/so101-urdf-b/commits/HEAD".to_owned(),
        "https://api.github.com/repos/someone/so101-urdf-c/commits/HEAD".to_owned(),
        github_readme_api_url("someone/so101-urdf-a", WIDENED_ASSET_SHA),
        github_readme_api_url("someone/so101-urdf-b", WIDENED_ASSET_SHA),
        github_readme_api_url("someone/so101-urdf-c", WIDENED_ASSET_SHA),
    ];
    rest_requests.sort();
    expected_rest.sort();
    assert_eq!(
        rest_requests, expected_rest,
        "the full-cap run must issue exactly the GitHub REST requests the worst-case comment documents"
    );

    // raw.githubusercontent.com file fetches are recorded — the three
    // pinned files plus a LICENSE per search repository — but their host
    // is not api.github.com, so none of them counted against the REST
    // ceiling above.
    let raw_files = first_run
        .iter()
        .filter(|url| url_host(url) == "raw.githubusercontent.com")
        .count();
    assert_eq!(
        raw_files, 6,
        "the documented raw file fetches, none of them a REST request"
    );

    // The rest of the documented worst case, held the same way: the
    // Hugging Face API and resolver requests the run stays within.
    let hf_api = first_run
        .iter()
        .filter(|url| url.starts_with("https://huggingface.co/api/"))
        .count();
    assert_eq!(
        hf_api, 15,
        "4 pinned revisions + 1 search + 10 per-dataset revisions"
    );
    let hf_resolver = first_run
        .iter()
        .filter(|url| url_host(url) == "huggingface.co" && url.contains("/resolve/"))
        .count();
    assert_eq!(hf_resolver, 27, "7 pinned + 2 per search dataset");
    assert_eq!(
        first_run.len(),
        57,
        "the whole documented worst case: 9 GitHub REST + 15 Hugging Face API + 27 resolver + 6 raw"
    );

    // The guard's drop restores the curl default, so no later run can
    // keep the fake fetcher.
    drop(guard);
    assert!(
        !fetch_hook_installed(),
        "a dropped guard must restore the curl default, so a second run cannot keep the fake fetcher"
    );

    // The second run, after the first guard dropped, answers through a
    // fresh fake of its own — not the one the first run used: the second
    // recording matches the first URL for URL, and the first recording
    // never grew.
    let recorded_again = Rc::new(RefCell::new(Vec::new()));
    let guard = install_fetch_hook(offline_transport(
        offline_fetch_bodies(),
        recorded_again.clone(),
    ));
    let answer_again = live_search_fetch_and_answer(&out_dir)
        .expect("the second offline full-cap run should answer");
    drop(guard);
    let second_run: Vec<String> = recorded_again.borrow().clone();
    assert_eq!(
        second_run, first_run,
        "the second run must fetch through its own fake, recording the same deterministic requests"
    );
    assert_eq!(
        recorded.borrow().len(),
        first_run.len(),
        "the first run's recording must not grow while the second run fetches"
    );
    assert!(
        !fetch_hook_installed(),
        "the second guard's drop restores the curl default too"
    );
    assert!(
        answer_again.contains("Unlinked but named SO-101:\n"),
        "{answer_again}"
    );
}

// A repository README whose own text is the only place SO-101 is named:
// the admission evidence the graph keeps, while the repository's own URL
// and label carry neither spelling. Like the search-fetched URDF page it
// cites two different derivation source commits, so the rebuild records the
// upstream-commit conflict while no edge ever touches the asset.
const UNNAMED_ASSET_README: &str = "\
# someone/robot-description\n\
\n\
A URDF model for the SO-101 arm.\n\
\n\
## Overview\n\
\n\
Derived from the [publicly available\n\
URDF](https://github.com/TheRobotStudio/SO-ARM100/blob/3333333333333333333333333333333333333333/Simulation/SO101/so101_new_calib.xml#L1).\n\
\n\
## derivation steps\n\
\n\
1. Copied `so101_new_calib.xml` (commit SHA 4444444444444444444444444444444444444444).\n\
2. Copied `so101_new_calib.xml` again (commit SHA 5555555555555555555555555555555555555555).\n\
";

// A repository README that also names the robot the manifest lists, so
// the asset it admits carries a `describes` edge: linked, its own
// upstream-commit conflict notwithstanding — a linked asset may never
// appear in the unlinked section.
const LINKED_ASSET_README: &str = "\
# someone/linked-asset\n\
\n\
A URDF description for the SO-101 arm, describing The Robot Studio SO101 robot (TheRobotStudio/SO-ARM100).\n\
\n\
## Overview\n\
\n\
Derived from the [publicly available\n\
URDF](https://github.com/TheRobotStudio/SO-ARM100/blob/3333333333333333333333333333333333333333/Simulation/SO101/so101_new_calib.xml#L1).\n\
\n\
## derivation steps\n\
\n\
1. Copied `so101_new_calib.xml` (commit SHA 4444444444444444444444444444444444444444).\n\
2. Copied `so101_new_calib.xml` again (commit SHA 5555555555555555555555555555555555555555).\n\
";

// One widened scenario taken from its fetched nodes through the rebuild
// to the recorded-table answer: write the pins under the temp pins
// directory, write the manifest over the robot entry plus the fetched
// nodes, rebuild, tabulate the three tables, and answer `ask-search` on
// them — (the rebuilt document, the answer) — with the whole temp
// directory removed on every exit.
fn widened_scenario(tag: &str, fetched: Vec<Json>, pins: Vec<(String, String)>) -> (Json, String) {
    let (dir, pins_dir, mut entries) = widened_pins(tag);
    let _guard = TempDirGuard(dir.clone());
    write_pins(&pins_dir, &pins);
    entries.extend(fetched);
    fs::write(format!("{pins_dir}/manifest.json"), pins_manifest(entries))
        .expect("the widened manifest should be writable");
    let doc = rebuild_document(&pins_dir).expect("the widened pins should rebuild");

    let out_dir = format!("{dir}/tables");
    fs::create_dir_all(&out_dir).expect("the temp table directory should be creatable");
    write_table(
        &format!("{out_dir}/nodes.parquet"),
        &nodes_table(&doc).expect("the nodes should tabulate"),
    )
    .expect("the nodes table should write");
    write_table(
        &format!("{out_dir}/edges.parquet"),
        &edges_table(&doc).expect("the edges should tabulate"),
    )
    .expect("the edges table should write");
    write_table(
        &format!("{out_dir}/conflicts.parquet"),
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");
    let answer = run(&args(&["ask-search", out_dir.as_str()]))
        .expect("ask-search on the widened tables should answer");
    (doc, answer)
}

#[test]
fn a_readme_named_asset_without_the_spelling_still_gets_its_dispute_edge() {
    // A SimulationAsset admitted only because its README names SO-101 —
    // its own URL and label carry neither spelling — records an
    // unresolved conflict, and the dispute edge must still be drawn, or
    // the asset would vanish from the unlinked-with-conflict answer. A
    // linked asset (one with a `describes` edge) stays out of that
    // section, its own conflict notwithstanding.
    let unnamed = FetchedRepo {
        full_name: "someone/robot-description".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme_path: "README.md".to_owned(),
        readme: UNNAMED_ASSET_README.to_owned(),
        license: None,
    };
    let FetchOutcome::Node { entry, pins } = repo_pins(&unnamed, RETRIEVED) else {
        panic!("a README that names SO-101 and states a format must make an asset node");
    };
    // The premise: the node's own URL and label name no SO-101 spelling.
    let source_url = text(&entry, "source_url", "entry").expect("source_url");
    let label = text(&entry, "label", "entry").expect("label");
    assert!(
        !matches_robot_name("SO-101", source_url, label),
        "the premise: neither '{source_url}' nor '{label}' names SO-101"
    );
    let mut fetched = vec![entry];
    let mut all_pins = pins;

    let linked = FetchedRepo {
        full_name: "someone/linked-asset".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme_path: "README.md".to_owned(),
        readme: LINKED_ASSET_README.to_owned(),
        license: None,
    };
    let FetchOutcome::Node { entry, pins } = repo_pins(&linked, RETRIEVED) else {
        panic!("the linked asset's README should make an asset node too");
    };
    fetched.push(entry);
    all_pins.extend(pins);

    let (doc, answer) = widened_scenario("dispute-asset", fetched, all_pins);

    // The rebuild: both assets record the upstream-commit disagreement,
    // and only the linked one carries an edge.
    let subjects: Vec<&str> = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array")
        .iter()
        .map(|conflict| text(conflict, "subject", "conflict").expect("subject"))
        .collect();
    assert!(
        subjects.contains(&"upstream commit of robot-description someone/robot-description URDF"),
        "the README-named asset records its upstream-commit conflict: {subjects:?}"
    );
    assert!(
        subjects.contains(&"upstream commit of linked-asset someone/linked-asset URDF"),
        "the linked asset records its own: {subjects:?}"
    );
    let edge_facts: Vec<(&str, &str, &str)> = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array")
        .iter()
        .map(|edge| {
            (
                text(edge, "from", "edge").expect("from"),
                text(edge, "to", "edge").expect("to"),
                text(edge, "relation", "edge").expect("relation"),
            )
        })
        .collect();
    assert_eq!(
        edge_facts,
        vec![("someone/linked-asset", "SO-101", "describes")],
        "the linked asset describes the robot; no edge may touch the README-named asset"
    );

    // The answer: the dispute edge is drawn to the asset the conflict
    // identifies, so it appears unlinked with its conflict, while the
    // linked asset stays in the linked section only.
    let (_, unlinked) = answer
        .split_once("Unlinked but named SO-101:\n")
        .expect("the answer carries the unlinked section");
    let unlinked = unlinked
        .split_once("Unresolved conflicts:")
        .expect("the conflicts close the answer")
        .0;
    assert!(
        unlinked.contains("someone/robot-description"),
        "the README-named asset must appear in the unlinked-with-conflict answer:\n{unlinked}"
    );
    assert!(
        unlinked.contains(
            "[menagerie-upstream-commit] upstream commit of robot-description someone/robot-description URDF"
        ),
        "its dispute edge draws the conflict it carries:\n{unlinked}"
    );
    assert!(
        !unlinked.contains("someone/linked-asset"),
        "a linked asset may never be listed unlinked:\n{unlinked}"
    );
    assert!(
        answer.contains("describes someone/linked-asset"),
        "the linked asset stays in the linked section:\n{answer}"
    );
}

#[test]
fn a_hyphenated_so_101_dataset_gets_its_conflict_and_dispute_edge() {
    // A dataset whose own name uses the hyphenated `so-101` spelling —
    // the matcher the dataset rule and the dispute-edge rule now share —
    // with `robot_type` so100_follower: the rebuild records the
    // dataset-robot-type disagreement, the dispute edge is drawn, and
    // the unlinked answer lists the row.
    let teleop = fetched_dataset("someone/so-101-teleop", "so100_follower");
    let FetchOutcome::Node { entry, pins } = dataset_pins(&teleop, RETRIEVED) else {
        panic!("a readable card and info.json must make a node");
    };
    let source_url = text(&entry, "source_url", "entry").expect("source_url");
    let label = text(&entry, "label", "entry").expect("label");
    assert!(
        matches_robot_name("SO-101", source_url, label),
        "the hyphenated spelling must name SO-101: '{source_url}' / '{label}'"
    );

    let (doc, answer) = widened_scenario("dispute-dataset", vec![entry], pins);

    // The rebuild records the disagreement the dataset's own name makes,
    // both claims with it, and no edge touches the dataset: a conflict is
    // not an assertion.
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array");
    let conflict = conflicts
        .iter()
        .find(|conflict| {
            text(conflict, "id", "conflict")
                .map(|id| id == "dataset-robot-type")
                .unwrap_or(false)
        })
        .expect("the hyphenated dataset's robot-type conflict must be recorded");
    assert_eq!(
        text(conflict, "subject", "conflict").expect("subject"),
        "robot type of someone/so-101-teleop"
    );
    assert_eq!(
        text(conflict, "status", "conflict").expect("status"),
        "resolved"
    );
    assert_eq!(
        text(conflict, "resolution_rule", "conflict").expect("resolution_rule"),
        "declared_structured_field_over_inferred_from_name"
    );
    let claims = conflict
        .get("claims")
        .and_then(Json::as_arr)
        .expect("claims array");
    assert_eq!(claims.len(), 2, "both claims stay recorded");
    assert!(
        doc.get("edges")
            .and_then(Json::as_arr)
            .expect("edges array")
            .is_empty(),
        "a conflict claim must not turn into an edge"
    );

    // The answer: the hyphenated dataset stays unlinked (name-inferred SO-101
    // never overrides the declared so100_follower value) and appears as an
    // unlinked SO-101-named candidate.
    let (_, unlinked) = answer
        .split_once("Unlinked but named SO-101:\n")
        .expect("the answer carries the unlinked section");
    let unlinked = unlinked
        .split_once("Unresolved conflicts:")
        .expect("the conflicts close the answer")
        .0;
    assert!(
        unlinked.contains("someone/so-101-teleop"),
        "the hyphenated dataset must appear in the unlinked section:\n{unlinked}"
    );
}
