use std::fs;

use crate::ask_search::{compile_unlinked_intents, UNLINKED_INTENTS};
use crate::cli::run;
use crate::json::{text, Json};
use crate::live::{pins_manifest, TempDirGuard, PINNED_REPOSITORY_IDS};
use crate::parquet::{
    conflicts_table, edges_table, nodes_table, read_table, row_text, write_table,
};
use crate::rebuild::rebuild_document;
use crate::search::{
    asset_admission, dataset_pins, github_repositories_search_url, github_repository_entries,
    hf_dataset_entries, hf_datasets_search_url, load_committed_search, load_search_definition,
    render_notes, repo_pins, safe_repository_id, Admission, FetchOutcome, FetchedDataset,
    FetchedRepo, SearchNote, GITHUB_REPOSITORIES_CEILING, HUGGINGFACE_DATASETS_CEILING,
};

use super::support::*;

// ---- live-search/ask-search: the widened slice (issue #46) ----

#[test]
fn the_committed_search_definition_loads_within_the_hard_ceilings() {
    // The named committed public search: the two finite query strings and
    // numeric caps, at or under the hard ceilings, so one run stays far
    // under the unauthenticated limits.
    let path = format!("{}/searches/so101.json", env!("CARGO_MANIFEST_DIR"));
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("the committed search should be readable: {error}"));
    let definition =
        load_search_definition(&raw, &path).expect("the committed search should validate");
    assert_eq!(definition.hf_query, "so101");
    assert_eq!(
        definition.github_query,
        "so101 urdf in:name,description,readme"
    );
    assert!(
        definition.hf_datasets > 0 && definition.hf_datasets <= HUGGINGFACE_DATASETS_CEILING,
        "the dataset cap must sit between 1 and the hard ceiling"
    );
    assert!(
        definition.github_repos > 0 && definition.github_repos <= GITHUB_REPOSITORIES_CEILING,
        "the repository cap must sit between 1 and the hard ceiling"
    );
    // The committed search loads through the same path the command reads.
    let committed = load_committed_search().expect("the committed search should load");
    assert_eq!(committed.hf_datasets, definition.hf_datasets);
    assert_eq!(committed.github_repos, definition.github_repos);
}

#[test]
fn a_search_definition_with_missing_zero_or_over_cap_values_is_refused() {
    // Missing, empty, zero, fractional, negative, non-numeric, and
    // over-cap values are all refused, never clamped.
    let valid = r#"{
  "huggingface": {"query": "so101", "datasets": 10},
  "github": {"query": "so101 urdf in:name,description,readme", "repositories": 3}
}"#;
    load_search_definition(valid, "searches/so101.json").expect("the valid shape should load");

    let cases: [(&str, &str); 11] = [
        (
            "no huggingface search",
            r#"{"github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "no github search",
            r#"{"huggingface": {"query": "q", "datasets": 10}}"#,
        ),
        (
            "no dataset query",
            r#"{"huggingface": {"datasets": 10}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "an empty dataset query",
            r#"{"huggingface": {"query": "", "datasets": 10}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "no dataset cap",
            r#"{"huggingface": {"query": "q"}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "a zero dataset cap",
            r#"{"huggingface": {"query": "q", "datasets": 0}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "an over-cap dataset value",
            r#"{"huggingface": {"query": "q", "datasets": 11}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "an over-cap repository value",
            r#"{"huggingface": {"query": "q", "datasets": 10}, "github": {"query": "q", "repositories": 4}}"#,
        ),
        (
            "a string cap",
            r#"{"huggingface": {"query": "q", "datasets": "10"}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "a fractional cap",
            r#"{"huggingface": {"query": "q", "datasets": 1.5}, "github": {"query": "q", "repositories": 3}}"#,
        ),
        (
            "a negative cap",
            r#"{"huggingface": {"query": "q", "datasets": -1}, "github": {"query": "q", "repositories": 3}}"#,
        ),
    ];
    for (label, bad) in cases {
        let error = load_search_definition(bad, "searches/so101.json")
            .err()
            .unwrap_or_else(|| panic!("'{label}' must be refused"));
        for needle in ["error:", "searches/so101.json"] {
            assert!(error.contains(needle), "'{label}' must be named: {error}");
        }
        if label.contains("over-cap dataset") {
            assert!(error.contains("over the hard ceiling of 10"), "{error}");
        }
        if label.contains("over-cap repository") {
            assert!(error.contains("over the hard ceiling of 3"), "{error}");
        }
        if label.contains("zero") {
            assert!(error.contains("cap of 0"), "{error}");
        }
    }
}

#[test]
fn the_committed_search_fetches_through_the_pinned_request_urls() {
    // The two request shapes the run fetches per: the Hugging Face dataset
    // search the issue pins, capped and sorted by downloads, and the
    // GitHub repository search with spaces encoded as `+`.
    let definition = load_committed_search().expect("the committed search should load");
    assert_eq!(
        hf_datasets_search_url(&definition),
        "https://huggingface.co/api/datasets?search=so101&limit=10&sort=downloads&direction=-1"
    );
    assert_eq!(
        github_repositories_search_url(&definition),
        "https://api.github.com/search/repositories?q=so101+urdf+in:name,description,readme&per_page=3"
    );
}

#[test]
fn search_duplicates_of_the_pinned_sources_are_kept_out() {
    // The six repository ids `live` already fetches: a search result
    // matching one of them is a duplicate the widened slice does not fetch
    // twice, and the listing parsers keep every other id in listing order.
    assert_eq!(
        PINNED_REPOSITORY_IDS,
        [
            "TheRobotStudio/SO-ARM100",
            "google-deepmind/mujoco_menagerie",
            "lerobot/svla_so101_pickplace",
            "arash2060/so101-generalist-pretrain-v1",
            "youliangtan/so101-table-cleanup",
            "DozenDucc/smolvla3",
        ]
    );

    let listing = r#"[
  {"id": "lerobot/svla_so101_pickplace", "private": false, "gated": false},
  {"id": "someone/so101-foo", "private": false, "gated": false},
  {"id": "someone/so101-private", "private": true, "gated": false},
  {"id": "someone/so101-gated", "private": false, "gated": "auto"},
  {"id": "someone/so101-open", "gated": false},
  {"id": "someone/so101-manual", "private": false, "gated": "manual"}
]"#;
    let entries = hf_dataset_entries(listing, "https://example.org/search")
        .expect("the listing should parse");
    // Public and not gated, in listing order: the pinned duplicate stays in
    // the parse — the fetch loop's pinned-id rule is what keeps it out.
    assert_eq!(
        entries,
        [
            "lerobot/svla_so101_pickplace",
            "someone/so101-foo",
            "someone/so101-open",
        ]
    );
    assert!(PINNED_REPOSITORY_IDS.contains(&entries[0].as_str()));

    let repositories = r#"{"items": [
  {"full_name": "google-deepmind/mujoco_menagerie"},
  {"full_name": "someone/so101-urdf"}
]}"#;
    let repos = github_repository_entries(repositories, "https://example.org/search")
        .expect("the repository listing should parse");
    assert_eq!(
        repos,
        ["google-deepmind/mujoco_menagerie", "someone/so101-urdf"]
    );
    assert!(PINNED_REPOSITORY_IDS.contains(&repos[0].as_str()));
}

#[test]
fn a_repository_id_that_cannot_be_a_pins_path_is_refused() {
    // The pins directory is written from the repository ids the public APIs
    // state, so anything that is not plain `owner/name` path segments is
    // refused rather than written under it.
    for bad in [
        "",
        "..",
        "/leading",
        "a/../b",
        "a/./b",
        "a//b",
        "a b",
        "a\\b",
        "héllo/so101",
    ] {
        let error = safe_repository_id(bad, "the search")
            .err()
            .unwrap_or_else(|| panic!("'{bad}' must be refused as a repository id"));
        assert!(error.contains("not a repository id"), "{error}");
    }
    safe_repository_id("someone/so101-foo", "the search")
        .expect("a plain owner/name id is safe as a pins subdirectory");
}

#[test]
fn a_repo_readme_states_the_asset_evidence_the_admission_rule_reads() {
    // A repository enters the graph as a SimulationAsset only on the same
    // kind of source-stated evidence the Menagerie rule reads: the README
    // states the asset's format — MJCF or URDF — and names SO-101 in any of
    // its spellings.
    assert!(matches!(
        asset_admission("A robot description (MJCF) of the SO-101 arm."),
        Admission::Asset("MJCF")
    ));
    assert!(matches!(
        asset_admission("URDF model for so101."),
        Admission::Asset("URDF")
    ));
    // MJCF wins when a README states both, like the pinned Menagerie page.
    assert!(matches!(
        asset_admission("MJCF converted from URDF for SO-101."),
        Admission::Asset("MJCF")
    ));
    // A stated format without the name, or a name without a format, is
    // fetched but not an asset.
    assert!(matches!(
        asset_admission("A URDF model of another arm."),
        Admission::NoName
    ));
    assert!(matches!(
        asset_admission("A model of the SO-101 arm."),
        Admission::NoFormat
    ));
}

#[test]
fn a_dataset_without_a_readable_info_json_is_skipped_with_the_reason() {
    // A dataset whose revision carries no readable meta/info.json is listed
    // as skipped with the reason, never silently dropped — and a readable
    // pair becomes a manifest entry with sha-pinned URLs.
    let skipped = FetchedDataset {
        repo: "someone/so101-noinfo".to_owned(),
        sha: WIDENED_DATASET_SHA.to_owned(),
        card: Some("---\nlicense: apache-2.0\n---\n".to_owned()),
        info: None,
    };
    match dataset_pins(&skipped, RETRIEVED) {
        FetchOutcome::Note(SearchNote::SkippedDataset { repo, reason }) => {
            assert_eq!(repo, "someone/so101-noinfo");
            assert_eq!(reason, "no readable meta/info.json");
        }
        FetchOutcome::Note(SearchNote::NotAnAsset { .. }) => {
            panic!("a dataset is never a not-an-asset note")
        }
        FetchOutcome::Node { .. } => panic!("no readable meta/info.json must skip the dataset"),
    }

    let fetched = fetched_dataset("someone/so101-foo", "so100_follower");
    let FetchOutcome::Node { entry, pins } = dataset_pins(&fetched, RETRIEVED) else {
        panic!("a readable card and info.json must make a node");
    };
    assert_eq!(
        text(&entry, "id", "entry").expect("id"),
        "someone/so101-foo"
    );
    assert_eq!(text(&entry, "kind", "entry").expect("kind"), "Dataset");
    assert_eq!(
        text(&entry, "label", "entry").expect("label"),
        "someone/so101-foo dataset"
    );
    assert_eq!(
        text(&entry, "source_url", "entry").expect("source_url"),
        "https://huggingface.co/datasets/someone/so101-foo"
    );
    assert_eq!(
        text(&entry, "info_json_url", "entry").expect("info_json_url"),
        format!(
            "https://huggingface.co/datasets/someone/so101-foo/blob/{WIDENED_DATASET_SHA}/meta/info.json"
        )
    );
    assert_eq!(
        text(&entry, "card", "entry").expect("card"),
        "search/hf/someone/so101-foo/README.md"
    );
    assert_eq!(
        text(&entry, "info_json", "entry").expect("info_json"),
        "search/hf/someone/so101-foo/info.json"
    );
    assert_eq!(pins.len(), 2, "the card and the info.json pins");

    // A dataset whose revision carries no readable card is skipped with
    // that reason too; nothing is fetched as a node without its pins.
    let no_card = FetchedDataset {
        repo: "someone/so101-nocard".to_owned(),
        sha: WIDENED_DATASET_SHA.to_owned(),
        card: None,
        info: Some("{}".to_owned()),
    };
    match dataset_pins(&no_card, RETRIEVED) {
        FetchOutcome::Note(SearchNote::SkippedDataset { reason, .. }) => {
            assert_eq!(reason, "no readable README.md");
        }
        FetchOutcome::Note(SearchNote::NotAnAsset { .. }) => {
            panic!("a dataset is never a not-an-asset note")
        }
        FetchOutcome::Node { .. } => panic!("no readable README.md must skip the dataset"),
    }
}

#[test]
fn a_repository_without_asset_evidence_is_fetched_but_not_an_asset() {
    // A repository whose README states no asset format, or names no SO-101,
    // is listed as fetched but not an asset; an admitted one becomes a
    // SimulationAsset entry with its evidence pins, its license file
    // recorded only when the revision carries a readable one.
    let plain = FetchedRepo {
        full_name: "someone/plain-repo".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: "Just some code.".to_owned(),
        license: Some(APACHE_HEADER.to_owned()),
    };
    match repo_pins(&plain, RETRIEVED) {
        FetchOutcome::Note(SearchNote::NotAnAsset { repo, reason }) => {
            assert_eq!(repo, "someone/plain-repo");
            assert_eq!(reason, "README states no MJCF or URDF asset format");
        }
        FetchOutcome::Note(SearchNote::SkippedDataset { .. }) => {
            panic!("a repository is never a skipped-dataset note")
        }
        FetchOutcome::Node { .. } => panic!("no asset format means not an asset"),
    }

    let no_name = FetchedRepo {
        full_name: "someone/other-urdf".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: "A URDF model of another arm.".to_owned(),
        license: None,
    };
    match repo_pins(&no_name, RETRIEVED) {
        FetchOutcome::Note(SearchNote::NotAnAsset { reason, .. }) => {
            assert_eq!(reason, "README names no SO-101");
        }
        FetchOutcome::Note(SearchNote::SkippedDataset { .. }) => {
            panic!("a repository is never a skipped-dataset note")
        }
        FetchOutcome::Node { .. } => panic!("no SO-101 name means not an asset"),
    }

    let admitted = FetchedRepo {
        full_name: "someone/so101-urdf".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: WIDENED_ASSET_README.to_owned(),
        license: None,
    };
    let FetchOutcome::Node { entry, pins } = repo_pins(&admitted, RETRIEVED) else {
        panic!("a README with format and name must make an asset node");
    };
    assert_eq!(
        text(&entry, "id", "entry").expect("id"),
        "someone/so101-urdf"
    );
    assert_eq!(
        text(&entry, "kind", "entry").expect("kind"),
        "SimulationAsset"
    );
    assert_eq!(
        text(&entry, "label", "entry").expect("label"),
        "someone/so101-urdf simulation asset (URDF)"
    );
    assert_eq!(
        text(&entry, "source_url", "entry").expect("source_url"),
        format!("https://github.com/someone/so101-urdf/tree/{WIDENED_ASSET_SHA}")
    );
    assert_eq!(
        text(&entry, "readme", "entry").expect("readme"),
        "search/github/someone/so101-urdf/README.md"
    );
    assert!(
        entry.get("license_file").is_none(),
        "no readable LICENSE means no license file is recorded"
    );
    assert_eq!(
        text(&entry, "readme_url", "entry").expect("readme_url"),
        format!("https://github.com/someone/so101-urdf/blob/{WIDENED_ASSET_SHA}/README.md")
    );
    assert_eq!(pins.len(), 1, "the README pin only");

    // With a readable LICENSE the license file is recorded with its pin.
    let licensed = FetchedRepo {
        license: Some(APACHE_HEADER.to_owned()),
        ..admitted
    };
    let FetchOutcome::Node { entry, pins } = repo_pins(&licensed, RETRIEVED) else {
        panic!("the licensed asset should still make a node");
    };
    assert_eq!(
        text(&entry, "license_file", "entry").expect("license_file"),
        "search/github/someone/so101-urdf/LICENSE"
    );
    assert_eq!(pins.len(), 2, "the README and LICENSE pins");
}

#[test]
fn the_fetch_notes_render_sorted_and_never_reach_parquet() {
    // The fetch-time facts print after the answer, sorted by repository id,
    // skipped datasets first; they are fetch-time facts no Parquet table
    // carries, so `ask-search` never prints them.
    let notes = [
        SearchNote::NotAnAsset {
            repo: "someone/plain-b".to_owned(),
            reason: "README states no MJCF or URDF asset format".to_owned(),
        },
        SearchNote::SkippedDataset {
            repo: "someone/so101-noinfo-b".to_owned(),
            reason: "no readable meta/info.json".to_owned(),
        },
        SearchNote::SkippedDataset {
            repo: "someone/so101-noinfo-a".to_owned(),
            reason: "no readable meta/info.json".to_owned(),
        },
        SearchNote::NotAnAsset {
            repo: "someone/plain-a".to_owned(),
            reason: "README names no SO-101".to_owned(),
        },
    ];
    assert_eq!(
        render_notes(&notes),
        "Skipped datasets:\n  \
         someone/so101-noinfo-a: no readable meta/info.json\n  \
         someone/so101-noinfo-b: no readable meta/info.json\n\
         Fetched but not assets:\n  \
         someone/plain-a: README names no SO-101\n  \
         someone/plain-b: README states no MJCF or URDF asset format\n"
    );
    assert_eq!(render_notes(&[]), "", "no notes print no sections");
}

#[test]
fn many_conflicted_datasets_record_unique_sorted_conflicts() {
    // Three synthetic so100_follower datasets whose own names say so101: the
    // conflict kind repeats, every (id, subject) pair is unique per
    // subject, and the Parquet conflicts table stays sorted.
    let (dir, pins_dir, mut entries) = widened_pins("many-conflicts");
    let _guard = TempDirGuard(dir);
    for repo in ["someone/so101-a", "someone/so101-b", "someone/so101-c"] {
        let fetched = fetched_dataset(repo, "so100_follower");
        let FetchOutcome::Node { entry, pins } = dataset_pins(&fetched, RETRIEVED) else {
            panic!("a readable dataset must make a node");
        };
        write_pins(&pins_dir, &pins);
        entries.push(entry);
    }
    fs::write(format!("{pins_dir}/manifest.json"), pins_manifest(entries))
        .expect("the widened manifest should be writable");
    let doc = rebuild_document(&pins_dir).expect("the widened pins should rebuild");

    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array");
    assert_eq!(conflicts.len(), 3, "one conflict per conflicted dataset");
    let pairs: Vec<(&str, &str)> = conflicts
        .iter()
        .map(|conflict| {
            (
                text(conflict, "id", "conflict").expect("conflict id"),
                text(conflict, "subject", "conflict").expect("subject"),
            )
        })
        .collect();
    for (id, _) in &pairs {
        assert_eq!(
            *id, "dataset-robot-type",
            "one conflict kind, many subjects"
        );
    }
    let mut unique = pairs.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        pairs.len(),
        "the (id, subject) pairs are unique"
    );
    assert_eq!(
        pairs[1].1, "robot type of someone/so101-b",
        "the subject carries the dataset's own repository name"
    );

    // The Parquet conflicts table stays deterministic: one row per claim,
    // sorted by all five columns.
    let table_path = format!(
        "{}/priora-conflicts-{}-many.parquet",
        std::env::temp_dir().display(),
        std::process::id()
    );
    write_table(
        &table_path,
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");
    let rows = read_table(&table_path).expect("the conflicts table should read back");
    let keys: Vec<[String; 5]> = rows
        .iter()
        .map(|row| {
            [
                row_text(row, "conflict_id", "row")
                    .expect("conflict_id")
                    .to_owned(),
                row_text(row, "subject", "row").expect("subject").to_owned(),
                row_text(row, "status", "row").expect("status").to_owned(),
                row_text(row, "claim_value", "row")
                    .expect("claim_value")
                    .to_owned(),
                row_text(row, "claim_source_url", "row")
                    .expect("claim_source_url")
                    .to_owned(),
            ]
        })
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "the conflicts table must stay sorted");
    assert_eq!(keys.len(), 6, "three conflicts, two claims each");
    let _ = fs::remove_file(&table_path);
}

#[test]
fn a_widened_search_slice_answers_the_unlinked_with_conflict_rows() {
    // The offline widened slice, assembled through the search builders
    // themselves: one linked dataset, one dataset whose name says so101 while
    // its info.json says so100_follower, one URDF asset citing two
    // different derivation source commits, one skipped dataset, and one repository
    // fetched but not an asset. The rebuild decides every edge and conflict
    // from the pins — no edge for the conflicted dataset, none for the
    // asset — and `ask-search` answers the widened questions on the recorded
    // tables: the linked row, the unlinked-with-conflict rows with both
    // claims, and every unresolved conflict.
    let (dir, pins_dir, mut entries) = widened_pins("answer");
    let _guard = TempDirGuard(dir.clone());
    let mut notes: Vec<SearchNote> = Vec::new();

    let linked = fetched_dataset("someone/so101-linked", "so101_follower");
    let FetchOutcome::Node { entry, pins } = dataset_pins(&linked, RETRIEVED) else {
        panic!("the linked dataset should make a node");
    };
    write_pins(&pins_dir, &pins);
    entries.push(entry);

    let conflicted = fetched_dataset("someone/so100-so101-mix", "so100_follower");
    let FetchOutcome::Node { entry, pins } = dataset_pins(&conflicted, RETRIEVED) else {
        panic!("the conflicted dataset should make a node");
    };
    write_pins(&pins_dir, &pins);
    entries.push(entry);

    let skipped = FetchedDataset {
        repo: "someone/so101-noinfo".to_owned(),
        sha: WIDENED_DATASET_SHA.to_owned(),
        card: Some("---\nlicense: apache-2.0\n---\n".to_owned()),
        info: None,
    };
    match dataset_pins(&skipped, RETRIEVED) {
        FetchOutcome::Note(note) => notes.push(note),
        FetchOutcome::Node { .. } => panic!("no readable info.json must skip the dataset"),
    }

    let asset = FetchedRepo {
        full_name: "someone/so101-urdf".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: WIDENED_ASSET_README.to_owned(),
        license: None,
    };
    let FetchOutcome::Node { entry, pins } = repo_pins(&asset, RETRIEVED) else {
        panic!("the URDF asset should make a node");
    };
    write_pins(&pins_dir, &pins);
    entries.push(entry);

    let plain = FetchedRepo {
        full_name: "someone/plain-repo".to_owned(),
        sha: WIDENED_ASSET_SHA.to_owned(),
        readme: "Just some code.".to_owned(),
        license: Some(APACHE_HEADER.to_owned()),
    };
    match repo_pins(&plain, RETRIEVED) {
        FetchOutcome::Note(note) => notes.push(note),
        FetchOutcome::Node { .. } => panic!("no asset evidence means not an asset"),
    }

    fs::write(format!("{pins_dir}/manifest.json"), pins_manifest(entries))
        .expect("the widened manifest should be writable");
    let doc = rebuild_document(&pins_dir).expect("the widened pins should rebuild");

    // Only the linked dataset's `uses` edge: a conflict never turns into an
    // edge, and the asset's README asserts none.
    let edge_facts: Vec<(&str, &str, &str)> = doc
        .get("edges")
        .and_then(Json::as_arr)
        .expect("edges array")
        .iter()
        .map(|edge| {
            (
                text(edge, "from", "edge").expect("from"),
                text(edge, "relation", "edge").expect("relation"),
                text(edge, "asserting_source", "edge").expect("asserting_source"),
            )
        })
        .collect();
    let linked_info_url = format!(
        "https://huggingface.co/datasets/someone/so101-linked/blob/{WIDENED_DATASET_SHA}/meta/info.json"
    );
    assert_eq!(
        edge_facts,
        vec![("someone/so101-linked", "uses", linked_info_url.as_str())],
        "no edge may touch the conflicted dataset or the unlinked asset"
    );

    // Two conflicts: dataset-robot-type is resolved in favour of the declared
    // structured field, while menagerie-upstream-commit stays unresolved.
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .expect("conflicts array");
    assert_eq!(conflicts.len(), 2);
    for conflict in conflicts {
        let id = text(conflict, "id", "conflict").expect("id");
        let expected_status = if id == "dataset-robot-type" {
            "resolved"
        } else {
            "unresolved"
        };
        assert_eq!(
            text(conflict, "status", "conflict").expect("status"),
            expected_status
        );
        assert!(conflict.get("winner").is_none());
        let claims = conflict
            .get("claims")
            .and_then(Json::as_arr)
            .expect("claims array");
        assert_eq!(claims.len(), 2, "both claims stay recorded");
    }

    // The recorded tables answer the widened questions.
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
    let asset_readme_url =
        format!("https://github.com/someone/so101-urdf/blob/{WIDENED_ASSET_SHA}/README.md");
    let expected = format!(
        "Linked to SO-101 (Ontographia intents on Relate):\n  \
         uses      someone/so101-linked  someone/so101-linked dataset\n    \
         asserting_source: {linked_info_url}\n\
         Models derived from datasets linked to SO-101: none\n\
         Unlinked but named SO-101:\n  \
         someone/so100-so101-mix  someone/so100-so101-mix dataset\n  \
         someone/so101-urdf  someone/so101-urdf simulation asset (URDF)\n    \
         conflict: [menagerie-upstream-commit] upstream commit of so101-urdf someone/so101-urdf URDF\n    \
         claim: {WIDENED_DERIVATION_SHA} (MJCF derivation step 1)\n      \
         source_url: {asset_readme_url}\n    \
         claim: {WIDENED_SECOND_DERIVATION_SHA} (MJCF derivation step 2)\n      \
         source_url: {asset_readme_url}\n\
         Unresolved conflicts:\n  \
         [menagerie-upstream-commit] upstream commit of so101-urdf someone/so101-urdf URDF\n    \
         status: unresolved\n    \
         claim: {WIDENED_DERIVATION_SHA} (MJCF derivation step 1)\n      \
         source_url: {asset_readme_url}\n    \
         claim: {WIDENED_SECOND_DERIVATION_SHA} (MJCF derivation step 2)\n      \
         source_url: {asset_readme_url}\n"
    );
    assert_eq!(
        answer, expected,
        "the widened answer lists the linked row, the unlinked-with-conflict rows with both claims, and the unresolved conflicts"
    );
    // The linked dataset and the Robot itself never appear unlinked: the
    // exact equality above pins it, and this reads it out plainly.
    let (_, unlinked) = answer
        .split_once("Unlinked but named SO-101:\n")
        .expect("the answer carries the unlinked section");
    let unlinked = unlinked
        .split_once("Unresolved conflicts:")
        .expect("the conflicts close the answer")
        .0;
    assert!(
        !unlinked.contains("someone/so101-linked"),
        "a linked dataset may never be listed unlinked:\n{unlinked}"
    );
    assert!(
        !unlinked.contains("SO-101 follower"),
        "the robot itself is not a fetched asset"
    );

    // The fetch notes list the skipped dataset and the not-an-asset
    // repository, sorted, and only `live-search` prints them.
    assert_eq!(
        render_notes(&notes),
        "Skipped datasets:\n  \
         someone/so101-noinfo: no readable meta/info.json\n\
         Fetched but not assets:\n  \
         someone/plain-repo: README states no MJCF or URDF asset format\n"
    );
}

#[test]
fn ask_search_on_the_committed_pins_lists_the_plain_unlinked_dataset() {
    // The committed pins' own widened answer: the linked rows `ask` prints,
    // the svla dataset as one plain unlinked row (its robot-type conflict is
    // resolved), and no unresolved conflicts.
    let out = rebuilt_snapshot("ask-search-pins");
    let doc = parsed_file(&out);
    let dir = format!(
        "{}/priora-ask-search-{}-pins",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _tables = TempDirGuard(dir.clone());
    fs::create_dir_all(&dir).expect("the temp parquet directory should be creatable");
    write_table(
        &format!("{dir}/nodes.parquet"),
        &nodes_table(&doc).expect("the nodes should tabulate"),
    )
    .expect("the nodes table should write");
    write_table(
        &format!("{dir}/edges.parquet"),
        &edges_table(&doc).expect("the edges should tabulate"),
    )
    .expect("the edges table should write");
    write_table(
        &format!("{dir}/conflicts.parquet"),
        &conflicts_table(&doc).expect("the conflicts should tabulate"),
    )
    .expect("the conflicts table should write");

    let answer = run(&args(&["ask-search", dir.as_str()]))
        .expect("ask-search on the committed pins' tables should answer");
    let expected = format!(
        "Linked to SO-101 (Ontographia intents on Relate):\n  \
         describes {ASSET_ID}  {ASSET_LABEL}\n    \
         asserting_source: {MENAGERIE_README_URL}\n  \
         uses      {ARASH_DATASET}  arash2060/so101-generalist-pretrain-v1 dataset\n    \
         asserting_source: {DATASET2_INFO_URL}\n\
         Models derived from datasets linked to SO-101: none\n\
         Unlinked but named SO-101:\n  \
         {SVLA_DATASET}  lerobot/svla_so101_pickplace dataset\n{}",
        unresolved_conflicts_block()
    );
    assert_eq!(
        answer, expected,
        "ask-search keeps ask's linked rows and adds the plain unlinked row"
    );
    // The linked Menagerie asset never appears unlinked: its `describes`
    // edge keeps it in the linked section.
    let (_, unlinked) = answer
        .split_once("Unlinked but named SO-101:\n")
        .expect("the answer carries the unlinked section");
    let unlinked = unlinked
        .split_once("Unresolved conflicts:")
        .expect("the conflicts close the answer")
        .0;
    assert!(
        !unlinked.contains(ASSET_ID),
        "a linked asset may never be listed unlinked:\n{unlinked}"
    );
    let _ = fs::remove_file(&out);
}

#[test]
fn the_in_process_compile_equals_each_golden_unlinked_intent() {
    // The golden compiled files were written by the v0.1.11 release
    // binary; compiling the same committed intents in-process must agree
    // with them, and each golden query must reach the conflict through the
    // dispute relationship while its NOT EXISTS keeps linked nodes out.
    let ontology_path = format!(
        "{}/ontology/lineage.native.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let ontology = ontographia_adapters::load_ontology_from_path(&ontology_path)
        .expect("the committed ontology should load");
    let engine = ontographia_core::engine::Engine::new(ontology);
    for name in UNLINKED_INTENTS {
        let raw = fs::read_to_string(format!(
            "{}/intents/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|error| panic!("intent '{name}' should be readable: {error}"));
        let intent: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("intent '{name}' should be valid JSON: {error}"));
        let emitted = engine
            .build_from_json(&intent, ontographia_core::emit::Dialect::Cypher25)
            .unwrap_or_else(|error| panic!("intent '{name}' should compile: {error}"));
        let compiled = serde_json::json!({"query": emitted.query, "params": emitted.params});
        let golden_raw = fs::read_to_string(format!(
            "{}/tests/golden/intents/{name}.compiled.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|error| panic!("golden file for '{name}' should be readable: {error}"));
        let golden: serde_json::Value = serde_json::from_str(&golden_raw).unwrap_or_else(|error| {
            panic!("golden file for '{name}' should be valid JSON: {error}")
        });
        assert_eq!(
            compiled, golden,
            "the in-process compile must equal the release-binary golden file"
        );
        let query = golden["query"]
            .as_str()
            .unwrap_or_else(|| panic!("golden file for '{name}' should carry a query string"));
        assert!(
            query.contains("(conflict:Conflict)-[:disputes_"),
            "the golden query for '{name}' must traverse the dispute relationship:\n{query}"
        );
        assert!(
            query.contains("conflict.status = $") && query.contains("NOT EXISTS { MATCH "),
            "the golden query for '{name}' must filter the conflict unresolved and keep linked nodes out:\n{query}"
        );
    }
    let unlinked = compile_unlinked_intents().expect("the committed intents should compile");
    assert_eq!(
        unlinked.len(),
        UNLINKED_INTENTS.len(),
        "one compiled intent per committed unlinked intent"
    );
    for intent in &unlinked {
        assert_eq!(
            intent.robot_id, "SO-101",
            "the unlinked intents pin the same robot"
        );
    }
}

#[test]
fn live_search_and_ask_search_follow_the_arity_conventions() {
    for command in ["live-search", "ask-search"] {
        let error = run(&args(&[command]))
            .err()
            .unwrap_or_else(|| panic!("'{command}' with no argument should fail"));
        assert!(error.contains("needs exactly one argument"), "{error}");
        assert!(error.contains("Usage:"), "{error}");

        let error = run(&args(&[command, "a", "b"]))
            .err()
            .unwrap_or_else(|| panic!("'{command}' with two arguments should fail"));
        assert!(error.contains("needs exactly one argument"), "{error}");
    }

    let error = run(&args(&["ask-search", "fixtures/does-not-exist"]))
        .expect_err("ask-search on a missing directory should fail");
    assert!(error.contains("cannot read parquet"), "{error}");
}

#[test]
fn live_search_refuses_to_write_into_fixtures_before_any_fetch() {
    // The refusal is lexical and runs before the first fetch, so the guard
    // costs no network and leaves no directory behind — including inside
    // `fixtures/`, whose recordings are committed by hand.
    for inside in ["fixtures", "fixtures/live-search-guard", "./fixtures/x"] {
        let error = run(&args(&["live-search", inside]))
            .err()
            .unwrap_or_else(|| panic!("live-search into '{inside}' should fail"));
        assert!(
            error.contains("inside the committed 'fixtures/' directory"),
            "{error}"
        );
    }
    assert!(
        !std::path::Path::new("fixtures/live-search-guard").exists(),
        "the refused run must leave no directory behind"
    );
}
