//! Deterministic no-network checks on the recorded widened live-search
//! Parquet (issue #46).
//!
//! The recording is real: the maintainer runs
//! `cargo run -- live-search /tmp/live46` once from a network-enabled shell,
//! copies the three Parquet files it wrote into `fixtures/live-search/`, and
//! fills `fixtures/live-search-expected.json` with the rows
//! `cargo run -- ask-search fixtures/live-search` printed. Every test below
//! runs the built binary on committed bytes only — no network, no curl
//! spawned. While `fixtures/live-search/` is absent the recorded-slice test
//! skips cleanly with a note on stderr (nothing is `#[ignore]`d): the moment
//! the recording exists it must pass, comparing the binary's parsed rows
//! with the expected file in both directions.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::{Field, Row};
use serde_json::Value;

const MANIFEST_DIR: &str = env!("CARGO_MANIFEST_DIR");
const RECORDING_REL: &str = "fixtures/live-search";
const EXPECTED_REL: &str = "fixtures/live-search-expected.json";
const NARROW_REL: &str = "fixtures/live";

// The robot id the committed intents pin, which a `uses`/`describes` row
// must point at to be linked, and an unlinked row must not.
const SO101_ROBOT_ID: &str = "SO-101";

// ---- running the binary ----

struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

fn priora(args: &[&str]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("failed to run {}: {error}", env!("CARGO_BIN_EXE_priora")));
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn assert_success(run: &Run) {
    assert_eq!(
        run.status.code(),
        Some(0),
        "expected exit status 0; stdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(
        run.stderr, "",
        "a successful run must print nothing on stderr"
    );
}

/// Error paths exit 2, print the message on stderr, and print nothing on
/// stdout — the contract the in-process tests cannot see.
fn assert_error(run: &Run, needle: &str) {
    assert_eq!(
        run.status.code(),
        Some(2),
        "expected exit status 2; stdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(run.stdout, "", "an error must print nothing on stdout");
    assert!(
        run.stderr.contains(needle),
        "stderr must mention {needle:?}:\n{}",
        run.stderr
    );
}

fn recording_dir() -> PathBuf {
    PathBuf::from(MANIFEST_DIR).join(RECORDING_REL)
}

// ---- one unlinked row the answer prints ----

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct UnlinkedRow {
    id: String,
    label: String,
    conflict_id: String,
    subject: String,
    claims: Vec<(String, String)>,
}

// The unlinked-but-named-SO-101 rows an answer's section lists: a 2-space row
// header carries the unlinked id and label, then the conflict line names the
// conflict id in brackets and the subject, then each claim with its
// source_url. The deeper-prefixed lines are matched first so a row header
// never swallows them.
fn unlinked_rows(answer: &str) -> BTreeSet<UnlinkedRow> {
    let mut rows = BTreeSet::new();
    let Some((_, rest)) = answer.split_once("Unlinked but named ") else {
        return rows;
    };
    let rest = rest.split_once('\n').map(|(_, tail)| tail).unwrap_or("");
    let mut current: Option<UnlinkedRow> = None;
    for line in rest.lines() {
        if line.starts_with("Unresolved conflicts:") {
            break;
        }
        if let Some(conflict) = line.strip_prefix("    conflict: [") {
            let close = conflict
                .find(']')
                .unwrap_or_else(|| panic!("a conflict line must close its id bracket: {line:?}"));
            if let Some(row) = current.as_mut() {
                row.conflict_id = conflict[..close].to_owned();
                row.subject = conflict[close + 2..].to_owned();
            }
        } else if let Some(claim) = line.strip_prefix("    claim: ") {
            if let Some(row) = current.as_mut() {
                row.claims.push((claim.to_owned(), String::new()));
            }
        } else if let Some(source) = line.strip_prefix("      source_url: ") {
            if let Some(row) = current.as_mut() {
                if let Some(last) = row.claims.last_mut() {
                    last.1 = source.to_owned();
                }
            }
        } else if let Some(row_line) = line.strip_prefix("  ") {
            if let Some(row) = current.take() {
                rows.insert(row);
            }
            let (id, label) = match row_line.split_once("  ") {
                Some((id, label)) => (id.to_owned(), label.to_owned()),
                None => (row_line.to_owned(), String::new()),
            };
            current = Some(UnlinkedRow {
                id,
                label,
                conflict_id: String::new(),
                subject: String::new(),
                claims: Vec::new(),
            });
        }
    }
    if let Some(row) = current.take() {
        rows.insert(row);
    }
    rows
}

// The (relation, linked id, asserting source) rows an answer's `Linked to`
// section lists. The recorded node ids carry no spaces, so a 2-space row
// header's first two whitespace-delimited fields are the relation and the
// linked id, and the 4-space line under it carries the asserting source.
fn linked_rows(answer: &str) -> BTreeSet<(String, String, String)> {
    let mut rows = BTreeSet::new();
    let mut pair: Option<(&str, &str)> = None;
    for line in answer.lines() {
        if line.starts_with("Unresolved conflicts:")
            || line.starts_with("Models derived from datasets linked to")
            || line.starts_with("Unlinked but named ")
        {
            break;
        }
        if let Some(source) = line.strip_prefix("    asserting_source: ") {
            if let Some((relation, id)) = pair.take() {
                rows.insert((relation.to_owned(), id.to_owned(), source.to_owned()));
            }
        } else if let Some(rest) = line.strip_prefix("  ") {
            let mut fields = rest.split_whitespace();
            pair = match (fields.next(), fields.next()) {
                (Some(relation), Some(id)) => Some((relation, id)),
                _ => None,
            };
        }
    }
    rows
}

// The (model, dataset, asserting source) rows an answer's models section
// lists: a 2-space row header's first two fields are the model id and label,
// and the 4-space lines under it carry the dataset and the asserting source.
// The unlinked section that follows is parsed by unlinked_rows instead.
fn model_rows(answer: &str) -> BTreeSet<(String, String, String)> {
    let mut rows = BTreeSet::new();
    let mut model: Option<String> = None;
    let mut dataset: Option<String> = None;
    let mut in_models = false;
    for line in answer.lines() {
        if line.starts_with("Unresolved conflicts:") || line.starts_with("Unlinked but named ") {
            break;
        }
        if line.starts_with("Models derived from datasets linked to") {
            in_models = true;
            continue;
        }
        if !in_models {
            continue;
        }
        if let Some(value) = line.strip_prefix("    derived_from: ") {
            dataset = Some(value.to_owned());
        } else if let Some(source) = line.strip_prefix("    asserting_source: ") {
            if let (Some(model), Some(dataset)) = (model.take(), dataset.take()) {
                rows.insert((model, dataset, source.to_owned()));
            }
        } else if let Some(rest) = line.strip_prefix("  ") {
            model = rest.split("  ").next().map(str::to_owned);
            dataset = None;
        }
    }
    rows
}

// ---- reading the recording's own tables, with the same parquet crate ----

fn column<'a>(row: &'a Row, name: &str) -> &'a str {
    row.get_column_iter()
        .find(|(key, _)| key.as_str() == name)
        .and_then(|(_, field)| match field {
            Field::Str(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the table must carry a '{name}' string"))
}

fn table_rows(dir: &str, name: &str) -> Vec<Row> {
    let path = format!("{dir}/{name}.parquet");
    let file =
        fs::File::open(&path).unwrap_or_else(|error| panic!("cannot open '{path}': {error}"));
    let reader = SerializedFileReader::new(file)
        .unwrap_or_else(|error| panic!("cannot read '{path}': {error}"));
    RowIter::from_file_into(Box::new(reader))
        .map(|row| row.unwrap_or_else(|error| panic!("invalid parquet row in '{path}': {error}")))
        .collect()
}

// Every `uses`/`describes` edge the recording's edges.parquet asserts
// toward the pinned robot: the linked rows the intents must return exactly.
fn edges_toward_robot(dir: &str) -> BTreeSet<(String, String, String)> {
    table_rows(dir, "edges")
        .into_iter()
        .filter(|row| {
            matches!(column(row, "relation"), "uses" | "describes")
                && column(row, "to") == SO101_ROBOT_ID
        })
        .map(|row| {
            (
                column(&row, "relation").to_owned(),
                column(&row, "from").to_owned(),
                column(&row, "asserting_source").to_owned(),
            )
        })
        .collect()
}

// The ids edges.parquet links to the robot: a node listed here may never
// appear in the unlinked section.
fn linked_ids(dir: &str) -> BTreeSet<String> {
    edges_toward_robot(dir)
        .into_iter()
        .map(|(_, id, _)| id)
        .collect()
}

// One recorded conflict group: the (id, subject) pair with its status and
// its claims in table order.
struct ConflictGroup {
    id: String,
    subject: String,
    status: String,
    claims: Vec<(String, String)>,
}

fn conflict_groups(dir: &str) -> Vec<ConflictGroup> {
    let mut groups: Vec<ConflictGroup> = Vec::new();
    for row in table_rows(dir, "conflicts") {
        let id = column(&row, "conflict_id").to_owned();
        let subject = column(&row, "subject").to_owned();
        let status = column(&row, "status").to_owned();
        let claim = (
            column(&row, "claim_value").to_owned(),
            column(&row, "claim_source_url").to_owned(),
        );
        match groups
            .iter_mut()
            .find(|group| group.id == id && group.subject == subject)
        {
            Some(group) => group.claims.push(claim),
            None => groups.push(ConflictGroup {
                id,
                subject,
                status,
                claims: vec![claim],
            }),
        }
    }
    groups
}

// Every `derived_from` edge the recording asserts, for the models check.
fn derived_from_edges(dir: &str) -> BTreeSet<(String, String, String)> {
    table_rows(dir, "edges")
        .into_iter()
        .filter(|row| column(row, "relation") == "derived_from")
        .map(|row| {
            (
                column(&row, "from").to_owned(),
                column(&row, "to").to_owned(),
                column(&row, "asserting_source").to_owned(),
            )
        })
        .collect()
}

// ---- the expected rows the maintainer fills from the recording ----

fn expect_str(entry: &Value, key: &str, place: &str) -> String {
    entry
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{place} must carry '{key}' as a string"))
        .to_owned()
}

fn expect_only(entry: &Value, keys: &[&str], place: &str) {
    let object = entry
        .as_object()
        .unwrap_or_else(|| panic!("{place} must be an object"));
    for key in object.keys() {
        assert!(
            keys.contains(&key.as_str()),
            "{place} carries unexpected key '{key}'; the file's shape is fixed"
        );
    }
}

// The expected rows the maintainer pins: linked, model, and unlinked sets.
type ExpectedRows = (
    BTreeSet<(String, String, String)>,
    BTreeSet<(String, String, String)>,
    BTreeSet<UnlinkedRow>,
);

fn expected_rows() -> ExpectedRows {
    let path = PathBuf::from(MANIFEST_DIR).join(EXPECTED_REL);
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
    let root: Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{} is not valid JSON: {error}", path.display()));
    expect_only(
        &root,
        &["comment", "linked", "models", "unlinked"],
        EXPECTED_REL,
    );

    let mut linked = BTreeSet::new();
    for (index, entry) in root
        .get("linked")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{EXPECTED_REL} must carry a 'linked' array"))
        .iter()
        .enumerate()
    {
        let place = format!("{EXPECTED_REL} linked[{index}]");
        expect_only(entry, &["relation", "id", "source"], &place);
        linked.insert((
            expect_str(entry, "relation", &place),
            expect_str(entry, "id", &place),
            expect_str(entry, "source", &place),
        ));
    }

    let mut models = BTreeSet::new();
    for (index, entry) in root
        .get("models")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{EXPECTED_REL} must carry a 'models' array"))
        .iter()
        .enumerate()
    {
        let place = format!("{EXPECTED_REL} models[{index}]");
        expect_only(entry, &["model", "dataset", "source"], &place);
        models.insert((
            expect_str(entry, "model", &place),
            expect_str(entry, "dataset", &place),
            expect_str(entry, "source", &place),
        ));
    }

    let mut unlinked = BTreeSet::new();
    for (index, entry) in root
        .get("unlinked")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{EXPECTED_REL} must carry an 'unlinked' array"))
        .iter()
        .enumerate()
    {
        let place = format!("{EXPECTED_REL} unlinked[{index}]");
        expect_only(
            entry,
            &["id", "label", "conflict_id", "subject", "claims"],
            &place,
        );
        let mut claims = Vec::new();
        if let Some(claim_array) = entry.get("claims").and_then(Value::as_array) {
            for (claim_index, claim) in claim_array.iter().enumerate() {
                let claim_place = format!("{place} claims[{claim_index}]");
                expect_only(claim, &["value", "source_url"], &claim_place);
                claims.push((
                    expect_str(claim, "value", &claim_place),
                    expect_str(claim, "source_url", &claim_place),
                ));
            }
        }
        unlinked.insert(UnlinkedRow {
            id: expect_str(entry, "id", &place),
            label: expect_str(entry, "label", &place),
            conflict_id: entry
                .get("conflict_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            subject: entry
                .get("subject")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            claims,
        });
    }
    (linked, models, unlinked)
}

// ---- the recorded widened slice ----

/// `ask-search` on the recorded widened Parquet answers exactly the rows the
/// expected file pins — linked rows, model rows, and unlinked-with-conflict
/// rows, compared in both directions — invents no link the Parquet does not
/// assert, lists no linked node as unlinked, and lists no conflict as
/// resolved. Skips cleanly, with a note on stderr, only while the recording
/// is not committed yet.
#[test]
fn ask_search_answers_exactly_the_recorded_widened_rows() {
    let dir = recording_dir();
    if !dir.is_dir() {
        eprintln!(
            "skipping: {RECORDING_REL}/ is not committed yet; record the live run \
             (`cargo run -- live-search /tmp/live46` from a network-enabled shell), copy \
             its three Parquet files into {RECORDING_REL}/, and fill {EXPECTED_REL} \
             from `cargo run -- ask-search {RECORDING_REL}`"
        );
        return;
    }
    let dir_arg = dir.display().to_string();
    let run = priora(&["ask-search", dir_arg.as_str()]);
    assert_success(&run);

    // The exact row sets, in both directions.
    let (linked, models, unlinked) = expected_rows();
    assert_eq!(
        linked_rows(&run.stdout),
        linked,
        "the recorded linked rows must match {EXPECTED_REL} exactly, extra and missing both fail"
    );
    assert_eq!(
        model_rows(&run.stdout),
        models,
        "the recorded model rows must match {EXPECTED_REL} exactly, extra and missing both fail"
    );
    assert_eq!(
        unlinked_rows(&run.stdout),
        unlinked,
        "the recorded unlinked-with-conflict rows must match {EXPECTED_REL} exactly, extra and missing both fail"
    );

    // The compiled queries return the asserted links and invent no edge: the
    // linked rows are exactly the `uses`/`describes` edges the recording's
    // own edges.parquet asserts toward the pinned robot.
    assert_eq!(
        linked_rows(&run.stdout),
        edges_toward_robot(&dir_arg),
        "the linked section must answer exactly the asserted uses/describes edges"
    );

    // Never a linked node in the unlinked section, on either side: no
    // unlinked row's id carries a link, and no linked id carries an
    // unlinked row.
    let linked_ids = linked_ids(&dir_arg);
    for row in unlinked_rows(&run.stdout) {
        assert!(
            !linked_ids.contains(&row.id),
            "unlinked row '{}' is linked by edges.parquet; a linked node may never be listed as unlinked",
            row.id
        );
        assert!(
            !linked.iter().any(|(_, id, _)| *id == row.id),
            "unlinked row '{}' also answers as linked; the sections disagree",
            row.id
        );
    }

    // Never a conflict listed as resolved, and never one invented: every
    // unlinked row's conflict is recorded unresolved with exactly the
    // claims the row prints.
    let groups = conflict_groups(&dir_arg);
    for row in unlinked_rows(&run.stdout) {
        if row.conflict_id.is_empty() {
            continue;
        }
        let group = groups
            .iter()
            .find(|group| group.id == row.conflict_id && group.subject == row.subject);
        let group = group.unwrap_or_else(|| {
            panic!(
                "unlinked row '{}' names conflict '{}' the recording does not carry",
                row.id, row.conflict_id
            )
        });
        assert_eq!(
            group.status, "unresolved",
            "conflict '{}' may never be listed as resolved",
            row.conflict_id
        );
        assert_eq!(
            row.claims, group.claims,
            "unlinked row '{}' must print exactly the recorded claims of its conflict",
            row.id
        );
    }

    // The models section invents no derivation: every model row is a
    // `derived_from` edge the recording asserts, whose dataset is linked.
    let derived = derived_from_edges(&dir_arg);
    for (model, dataset, source) in model_rows(&run.stdout) {
        assert!(
            derived.contains(&(model.clone(), dataset.clone(), source.clone())),
            "model row ({model}, {dataset}, {source}) asserts no edge the recording carries"
        );
        assert!(
            linked_ids.contains(&dataset),
            "model row ({model}, {dataset}, {source}) answers for a dataset no edge links to {SO101_ROBOT_ID}"
        );
    }
}

/// `ask-search` on the committed narrow recording (issue #44's
/// `fixtures/live`) keeps `ask`'s linked, model, and conflict sections
/// byte-identical and adds exactly the one unlinked-with-conflict row the
/// recording carries: the svla dataset, named SO-101 by its own repository,
/// unlinked because its robot_type stays an unresolved conflict.
#[test]
fn ask_search_on_the_narrow_recording_adds_only_the_unlinked_section() {
    let dir = PathBuf::from(MANIFEST_DIR)
        .join(NARROW_REL)
        .display()
        .to_string();
    let ask = priora(&["ask", dir.as_str()]);
    assert_success(&ask);
    let search = priora(&["ask-search", dir.as_str()]);
    assert_success(&search);

    let (ask_head, ask_conflicts) = ask
        .stdout
        .split_once("Unresolved conflicts:")
        .unwrap_or_else(|| panic!("ask must end with the conflicts:\n{}", ask.stdout));
    let (search_head, search_conflicts) = search
        .stdout
        .split_once("Unresolved conflicts:")
        .unwrap_or_else(|| panic!("ask-search must end with the conflicts:\n{}", search.stdout));
    assert_eq!(
        ask_conflicts, search_conflicts,
        "the conflicts section must stay exactly what ask prints"
    );

    // The one unlinked row the narrow recording carries, copied from its
    // recorded stdout: dataset node "1", whose robot-type conflict stays
    // unresolved.
    let unlinked = "Unlinked but named SO-101:\n  \
                    lerobot/svla_so101_pickplace  lerobot/svla_so101_pickplace dataset\n    \
                    conflict: [dataset-robot-type] robot type of lerobot/svla_so101_pickplace\n    \
                    claim: SO-101 (repository name implies SO-101)\n      \
                    source_url: https://huggingface.co/datasets/lerobot/svla_so101_pickplace\n    \
                    claim: so100_follower (meta/info.json declares robot_type so100_follower)\n      \
                    source_url: https://huggingface.co/datasets/lerobot/svla_so101_pickplace/blob/f641879e22172be7e8161d5e6c1503c2d2feb657/meta/info.json\n";
    assert_eq!(
        search_head,
        format!("{ask_head}{unlinked}"),
        "ask-search must equal ask's sections plus exactly the one unlinked row"
    );
}

/// `ask-search` with the wrong argument count exits 2 with usage on stderr.
#[test]
fn ask_search_with_the_wrong_argument_count_exits_two() {
    for args in [vec!["ask-search"], vec!["ask-search", "a", "b"]] {
        let run = priora(&args);
        assert_error(&run, "needs exactly one argument");
        assert!(
            run.stderr.contains("Usage: priora"),
            "an argument-count error must include the usage text:\n{}",
            run.stderr
        );
    }
}

/// `ask-search` on a directory that does not exist exits 2, prints the error
/// on stderr, and prints nothing on stdout.
#[test]
fn ask_search_on_a_missing_directory_exits_two() {
    let missing = format!(
        "{}/fixtures/live-search-{}-does-not-exist",
        MANIFEST_DIR,
        std::process::id()
    );
    let run = priora(&["ask-search", missing.as_str()]);
    assert_error(&run, "cannot read parquet");
}

/// `live-search` with the wrong argument count exits 2 with usage on stderr.
#[test]
fn live_search_with_the_wrong_argument_count_exits_two() {
    for args in [vec!["live-search"], vec!["live-search", "a", "b"]] {
        let run = priora(&args);
        assert_error(&run, "needs exactly one argument");
        assert!(
            run.stderr.contains("Usage: priora"),
            "an argument-count error must include the usage text:\n{}",
            run.stderr
        );
    }
}

/// `live-search` refuses an output directory inside the committed
/// `fixtures/` before any fetch — the refusal is offline, and no directory
/// is created.
#[test]
fn live_search_refuses_to_write_into_fixtures_before_any_fetch() {
    let inside = format!("{RECORDING_REL}/guard-{}", std::process::id());
    let run = priora(&["live-search", inside.as_str()]);
    assert_error(&run, "is inside the committed 'fixtures/' directory");
    assert!(
        !PathBuf::from(MANIFEST_DIR).join(&inside).exists(),
        "the refused run must leave no directory behind"
    );
}
