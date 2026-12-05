//! End-to-end tests for the built `priora` binary (issue #33): `list`,
//! `check`, `emit`, and `traverse` run as real child processes against the
//! committed fixture and schema, asserting the exit status, the stdout, and
//! the stderr of each run. Every expectation is derived from the committed
//! files at test time — no hard-coded node or edge counts, and no assumption
//! that the edge list is empty or has any particular length. Temp files
//! live under the shared temp directory, one unique name per test, and are
//! removed on drop. No network access, and no other program is spawned.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use serde_json::Value;

const MANIFEST_DIR: &str = env!("CARGO_MANIFEST_DIR");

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
    assert!(
        run.status.success(),
        "expected exit status 0, got {:?}; stderr:\n{}",
        run.status.code(),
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
        "expected exit status 2, got {:?}; stdout:\n{}\nstderr:\n{}",
        run.status.code(),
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

// ---- temp files, cleaned up by drop even when an assertion fails ----

struct TempFile(PathBuf);

impl TempFile {
    fn path_only(tag: &str) -> Self {
        Self(std::env::temp_dir().join(format!("priora-e2e-{}-{tag}.json", std::process::id())))
    }

    fn with_contents(tag: &str, contents: &str) -> Self {
        let file = Self::path_only(tag);
        fs::write(file.0.as_path(), contents)
            .unwrap_or_else(|error| panic!("failed to write {}: {error}", file.0.display()));
        file
    }

    fn arg(&self) -> String {
        self.0.display().to_string()
    }

    fn path(&self) -> &Path {
        self.0.as_path()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.as_path());
    }
}

// ---- the committed files, read and derived at test time ----

fn fixture_path() -> PathBuf {
    PathBuf::from(MANIFEST_DIR).join("fixtures/snapshot.json")
}

fn fixture_arg() -> String {
    fixture_path().display().to_string()
}

fn schema_arg() -> String {
    PathBuf::from(MANIFEST_DIR)
        .join("schema.json")
        .display()
        .to_string()
}

fn fixture() -> Value {
    let text = fs::read_to_string(fixture_path())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", fixture_path().display()));
    serde_json::from_str(&text).expect("the committed fixture should be valid JSON")
}

fn nodes(doc: &Value) -> &[Value] {
    doc.get("nodes")
        .and_then(Value::as_array)
        .expect("the fixture must carry a nodes array")
        .as_slice()
}

fn edges(doc: &Value) -> &[Value] {
    doc.get("edges")
        .and_then(Value::as_array)
        .expect("the fixture must carry an edges array")
        .as_slice()
}

fn node_text<'a>(node: &'a Value, key: &str) -> &'a str {
    node.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a committed node must carry '{key}' as a string"))
}

fn edge_text<'a>(edge: &'a Value, key: &str) -> &'a str {
    edge.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a committed edge must carry '{key}' as a string"))
}

fn conflict_text<'a>(conflict: &'a Value, key: &str) -> &'a str {
    conflict
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a committed conflict must carry '{key}' as a string"))
}

/// The exact conflicts text `list` and `traverse` print, rebuilt from the
/// fixture's own JSON so the tests never string-match the committed bytes.
fn conflicts_block(doc: &Value) -> String {
    let conflicts = doc
        .get("conflicts")
        .and_then(Value::as_array)
        .expect("the fixture must carry a conflicts array");
    let mut out = String::from("Conflicts:\n");
    for conflict in conflicts {
        let id = conflict_text(conflict, "id");
        let subject = conflict_text(conflict, "subject");
        let status = conflict_text(conflict, "status");
        out.push_str(&format!("  [{id}] {subject}\n    status: {status}\n"));
        if let Some(rule) = conflict.get("resolution_rule").and_then(Value::as_str) {
            out.push_str(&format!("    resolution_rule: {rule}\n"));
        }
        if let Some(value) = conflict.get("resolved_value").and_then(Value::as_str) {
            out.push_str(&format!("    resolved_value: {value}\n"));
        }
        if let Some(source) = conflict.get("resolved_source_url").and_then(Value::as_str) {
            out.push_str(&format!("    resolved_source_url: {source}\n"));
        }
        for claim in conflict
            .get("claims")
            .and_then(Value::as_array)
            .expect("every committed conflict must carry a claims array")
        {
            out.push_str(&format!(
                "    claim: {}\n      source_url: {}\n",
                conflict_text(claim, "value"),
                conflict_text(claim, "source_url")
            ));
            if let Some(evidence_kind) = claim.get("evidence_kind").and_then(Value::as_str) {
                out.push_str(&format!("      evidence_kind: {evidence_kind}\n"));
            }
        }
    }
    out
}

/// The robot id the walk anchors on, found by parsing the fixture for a
/// node of kind Robot rather than hard-coding one.
fn robot_id(doc: &Value) -> String {
    nodes(doc)
        .iter()
        .find(|node| node.get("kind").and_then(Value::as_str) == Some("Robot"))
        .and_then(|node| node.get("id").and_then(Value::as_str))
        .unwrap_or_else(|| panic!("the fixture must carry a Robot node so traverse has an anchor"))
        .to_owned()
}

// ---- traverse output parsing ----

/// One listed node: a `  [id] label` line and the three lines under it.
struct LinkedRow {
    id: String,
    kind: String,
    relation: String,
    source: String,
}

/// Split a `traverse` answer into its "Linked from ..." header line, the
/// linked rows (four printed lines each), and the bytes after the
/// "Conflicts:" marker.
fn split_traverse(stdout: &str) -> (String, Vec<LinkedRow>, String) {
    let (linked, conflicts) = stdout
        .split_once("Conflicts:")
        .unwrap_or_else(|| panic!("traverse must end with a conflicts block:\n{stdout}"));
    let mut lines = linked.lines();
    let header = lines
        .next()
        .unwrap_or_else(|| panic!("traverse must start with a 'Linked from' line:\n{stdout}"))
        .to_owned();
    let rest: Vec<&str> = lines.collect();
    assert!(
        rest.len().is_multiple_of(4),
        "each linked node prints exactly four lines, got {rest:?}"
    );
    let mut rows = Vec::new();
    for chunk in rest.chunks(4) {
        let line = chunk[0];
        let named = line
            .strip_prefix("  [")
            .unwrap_or_else(|| panic!("a linked node line must start with '  [': {line:?}"));
        let close = named
            .find(']')
            .unwrap_or_else(|| panic!("a linked node line must close the id bracket: {line:?}"));
        let kind = chunk[1]
            .strip_prefix("    kind: ")
            .unwrap_or_else(|| panic!("a linked node must print its kind: {:?}", chunk[1]));
        let relation = chunk[2]
            .strip_prefix("    relation: ")
            .unwrap_or_else(|| panic!("a linked node must print its relation: {:?}", chunk[2]));
        let source = chunk[3]
            .strip_prefix("    asserting_source: ")
            .unwrap_or_else(|| {
                panic!(
                    "a linked node must print its asserting_source: {:?}",
                    chunk[3]
                )
            });
        rows.push(LinkedRow {
            id: named[..close].to_owned(),
            kind: kind.to_owned(),
            relation: relation.to_owned(),
            source: source.to_owned(),
        });
    }
    (header, rows, format!("Conflicts:{conflicts}"))
}

// ---- the four commands on the committed fixture ----

#[test]
fn list_prints_every_committed_node_edge_and_conflict_with_zero_exit() {
    let doc = fixture();
    let fixture = fixture_arg();
    let run = priora(&["list", fixture.as_str()]);
    assert_success(&run);

    // The three sections print in this order.
    let nodes_at = run
        .stdout
        .find("Nodes:\n")
        .expect("list must print a Nodes section");
    let edges_at = run
        .stdout
        .find("Edges:\n")
        .expect("list must print an Edges section");
    let conflicts_at = run
        .stdout
        .find("Conflicts:\n")
        .expect("list must print a Conflicts section");
    assert!(
        nodes_at < edges_at && edges_at < conflicts_at,
        "the sections printed out of order:\n{}",
        run.stdout
    );

    // Every node prints its `[id] label` header inside the Nodes section, in
    // fixture order — however many nodes the fixture carries.
    let mut cursor = nodes_at;
    for node in nodes(&doc) {
        let id = node_text(node, "id");
        let label = node_text(node, "label");
        let header = if label.is_empty() {
            format!("  [{id}]\n")
        } else {
            format!("  [{id}] {label}\n")
        };
        let at = run.stdout[cursor..edges_at]
            .find(header.as_str())
            .unwrap_or_else(|| {
                panic!(
                    "list must print the node header {header:?} in fixture order:\n{}",
                    run.stdout
                )
            })
            + cursor;
        cursor = at + header.len();
    }

    // Each node's kind prints exactly once per node that carries it.
    let mut kind_counts: Vec<(String, usize)> = Vec::new();
    for node in nodes(&doc) {
        if let Some(kind) = node.get("kind").and_then(Value::as_str) {
            match kind_counts.iter_mut().find(|(name, _)| name == kind) {
                Some((_, count)) => *count += 1,
                None => kind_counts.push((kind.to_owned(), 1)),
            }
        }
    }
    for (kind, count) in &kind_counts {
        let needle = format!("    kind: {kind}\n");
        assert_eq!(
            run.stdout.matches(needle.as_str()).count(),
            *count,
            "each node of kind {kind} must print one kind line:\n{}",
            run.stdout
        );
    }

    // Every committed edge prints its two-line block inside the Edges
    // section, in fixture order — however many edges the fixture carries.
    let mut cursor = edges_at;
    for edge in edges(&doc) {
        let from = edge_text(edge, "from");
        let to = edge_text(edge, "to");
        let relation = edge_text(edge, "relation");
        let source = edge_text(edge, "asserting_source");
        let block = format!("  [{from}] --{relation}--> [{to}]\n    asserting_source: {source}\n");
        let at = run.stdout[cursor..conflicts_at]
            .find(block.as_str())
            .unwrap_or_else(|| {
                panic!(
                    "list must print the edge {from} --{relation}--> {to} in fixture order:\n{}",
                    run.stdout
                )
            })
            + cursor;
        cursor = at + block.len();
    }

    // The conflicts close the listing exactly as the fixture dictates.
    assert!(
        run.stdout.ends_with(conflicts_block(&doc).as_str()),
        "the conflicts block must match the fixture:\n{}",
        run.stdout
    );
}

#[test]
fn check_of_the_committed_fixture_against_the_committed_schema_passes() {
    let doc = fixture();
    let fixture = fixture_arg();
    let schema = schema_arg();
    let run = priora(&["check", fixture.as_str(), schema.as_str()]);
    assert_success(&run);
    let expected = format!(
        "OK: snapshot conforms to schema (nodes: {}, edges: {})\n",
        nodes(&doc).len(),
        edges(&doc).len()
    );
    assert_eq!(
        run.stdout, expected,
        "check must report the fixture's own node and edge counts"
    );
}

#[test]
fn emit_reproduces_the_committed_bytes_identically_across_two_runs() {
    let fixture = fixture_arg();
    let first = TempFile::path_only("emit-reproduces-first");
    let second = TempFile::path_only("emit-reproduces-second");

    let run_one = priora(&["emit", fixture.as_str(), first.arg().as_str()]);
    assert_success(&run_one);
    assert_eq!(
        run_one.stdout, "",
        "emit writes its output to the file, printing nothing"
    );

    let run_two = priora(&["emit", fixture.as_str(), second.arg().as_str()]);
    assert_success(&run_two);
    assert_eq!(run_two.stdout, "");

    let first_bytes = fs::read(first.path()).expect("the first emitted file should be readable");
    let second_bytes = fs::read(second.path()).expect("the second emitted file should be readable");
    let fixture_bytes = fs::read(fixture_path()).expect("the committed fixture should be readable");
    assert!(
        !first_bytes.is_empty(),
        "emit must write the snapshot out, not an empty file"
    );
    assert_eq!(
        first_bytes, second_bytes,
        "two emits of the same input must agree byte for byte"
    );
    assert_eq!(
        first_bytes, fixture_bytes,
        "emit must reproduce the committed fixture's exact bytes"
    );
}

#[test]
fn traverse_from_the_committed_robot_lists_the_edges_reaching_it() {
    let doc = fixture();
    let robot = robot_id(&doc);
    let fixture = fixture_arg();
    let run = priora(&["traverse", fixture.as_str(), robot.as_str()]);
    assert_success(&run);

    let (header, rows, _conflicts) = split_traverse(&run.stdout);

    // The committed edges pointing straight at the robot are the walk's
    // 1-hop answers; with none of them there is no answer at all.
    let into_robot: Vec<&Value> = edges(&doc)
        .iter()
        .filter(|edge| edge.get("to").and_then(Value::as_str) == Some(robot.as_str()))
        .collect();
    if into_robot.is_empty() {
        assert_eq!(
            header,
            format!("Linked from {robot}: none"),
            "with no edge reaching the robot the answer is none"
        );
        assert!(
            rows.is_empty(),
            "no edge reaches the robot, so nothing may be listed"
        );
    } else {
        assert_eq!(header, format!("Linked from {robot}:"));
    }

    // Every listed row restates committed facts: its id is a node id in the
    // fixture, its kind is that node's kind, and its relation and
    // asserting_source come from a committed edge starting at that node.
    for row in &rows {
        let node = nodes(&doc)
            .iter()
            .find(|node| node_text(node, "id") == row.id)
            .unwrap_or_else(|| panic!("traverse listed {} which is not a fixture node id", row.id));
        assert_eq!(
            row.kind,
            node_text(node, "kind"),
            "the kind printed for {} must match the fixture node",
            row.id
        );
        assert!(
            edges(&doc).iter().any(|edge| {
                edge_text(edge, "from") == row.id
                    && edge_text(edge, "relation") == row.relation
                    && edge_text(edge, "asserting_source") == row.source
            }),
            "traverse listed ({}, {}, {}) but no committed edge asserts it",
            row.id,
            row.relation,
            row.source
        );
    }

    // Every edge pointing at the robot is a 1-hop answer, listed with that
    // edge's own relation and asserting_source.
    for edge in &into_robot {
        let from = edge_text(edge, "from");
        let relation = edge_text(edge, "relation");
        let source = edge_text(edge, "asserting_source");
        assert!(
            rows.iter()
                .any(|row| row.id == from && row.relation == relation && row.source == source),
            "the edge {from} --{relation}--> {robot} must be listed"
        );
    }

    // The listing order is deterministic: id, then relation, then source.
    let keys: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|row| (row.id.as_str(), row.relation.as_str(), row.source.as_str()))
        .collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(
        keys, sorted,
        "the listing order must be id, then relation, then source"
    );

    // The conflicts close the answer exactly as the fixture dictates.
    assert!(
        run.stdout.ends_with(conflicts_block(&doc).as_str()),
        "the conflicts block must match the fixture:\n{}",
        run.stdout
    );
}

#[test]
fn traverse_from_an_id_no_committed_robot_carries_answers_none() {
    let doc = fixture();
    // An id no node carries, so the walk's no-anchor branch is pinned
    // without hard-coding an id the fixture might someday add.
    let taken: Vec<&str> = nodes(&doc)
        .iter()
        .map(|node| node_text(node, "id"))
        .collect();
    let mut missing = format!("no-such-robot-{}", std::process::id());
    while taken.contains(&missing.as_str()) {
        missing.push('-');
    }
    let fixture = fixture_arg();
    let run = priora(&["traverse", fixture.as_str(), missing.as_str()]);
    assert_success(&run);
    let expected = format!(
        "Linked from {missing}: none (no Robot node with id '{missing}')\n{}",
        conflicts_block(&doc)
    );
    assert_eq!(
        run.stdout, expected,
        "an unknown robot id must answer none and keep the conflicts"
    );
}

// ---- bad inputs: exit 2, the error on stderr, nothing on stdout ----

#[test]
fn every_command_fails_with_exit_2_when_an_input_file_is_missing() {
    let fixture = fixture_arg();
    let missing = PathBuf::from(MANIFEST_DIR)
        .join(format!(
            "fixtures/does-not-exist-{}.json",
            std::process::id()
        ))
        .display()
        .to_string();
    let out = TempFile::path_only("missing-input-out");

    let run = priora(&["list", missing.as_str()]);
    assert_error(&run, "cannot read fixture");

    let run = priora(&["check", fixture.as_str(), missing.as_str()]);
    assert_error(&run, "cannot read schema");

    let run = priora(&["emit", missing.as_str(), out.arg().as_str()]);
    assert_error(&run, "cannot read snapshot");
    assert!(
        !out.path().exists(),
        "a failed emit must not create the output file"
    );

    let run = priora(&["traverse", missing.as_str(), "SO-101"]);
    assert_error(&run, "cannot read fixture");
}

#[test]
fn invalid_json_fails_with_exit_2_and_the_error_on_stderr_only() {
    let bad = TempFile::with_contents("invalid-json", "{\"nodes\": [ not json");
    let schema = schema_arg();
    let out = TempFile::path_only("invalid-json-out");

    let run = priora(&["list", bad.arg().as_str()]);
    assert_error(&run, "invalid fixture");

    let run = priora(&["check", bad.arg().as_str(), schema.as_str()]);
    assert_error(&run, "invalid snapshot JSON");

    let run = priora(&["emit", bad.arg().as_str(), out.arg().as_str()]);
    assert_error(&run, "invalid snapshot");
    assert!(
        !out.path().exists(),
        "a failed emit must not create the output file"
    );

    let run = priora(&["traverse", bad.arg().as_str(), "SO-101"]);
    assert_error(&run, "invalid fixture");
}

#[test]
fn every_command_fails_with_exit_2_on_the_wrong_argument_count() {
    let fixture = fixture_arg();
    let schema = schema_arg();

    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec!["list"], "'list' needs exactly one local fixture path"),
        (
            vec!["list", fixture.as_str(), "extra.json"],
            "'list' needs exactly one local fixture path",
        ),
        (vec!["check"], "'check' needs exactly two local paths"),
        (
            vec!["check", fixture.as_str()],
            "'check' needs exactly two local paths",
        ),
        (
            vec!["check", fixture.as_str(), schema.as_str(), "extra.json"],
            "'check' needs exactly two local paths",
        ),
        (vec!["emit"], "'emit' needs exactly two local paths"),
        (
            vec!["emit", fixture.as_str()],
            "'emit' needs exactly two local paths",
        ),
        (
            vec!["emit", fixture.as_str(), "out.json", "extra.json"],
            "'emit' needs exactly two local paths",
        ),
        (vec!["traverse"], "'traverse' needs exactly two arguments"),
        (
            vec!["traverse", fixture.as_str()],
            "'traverse' needs exactly two arguments",
        ),
        (
            vec!["traverse", fixture.as_str(), "SO-101", "extra"],
            "'traverse' needs exactly two arguments",
        ),
    ];
    for (args, needle) in &cases {
        let run = priora(args);
        assert_error(&run, needle);
        assert!(
            run.stderr.contains("Usage: priora"),
            "an argument-count error must include the usage text:\n{}",
            run.stderr
        );
    }
}

#[test]
fn an_unknown_command_fails_with_exit_2_and_usage_on_stderr() {
    let run = priora(&["frobnicate"]);
    assert_error(&run, "unexpected argument 'frobnicate'");
    assert!(
        run.stderr.contains("Usage: priora"),
        "the error must include the usage text:\n{}",
        run.stderr
    );
}

#[test]
fn a_snapshot_that_breaks_the_schema_fails_check_with_exit_2() {
    // One schema violation: the first committed edge's relation becomes a
    // name the schema does not define — or, if the fixture carries no edge
    // at the time, an edge asserting that name is added, so the mutated
    // snapshot always has a violation for `check` to find.
    let mut doc = fixture();
    let doc_edges = doc
        .get_mut("edges")
        .and_then(Value::as_array_mut)
        .expect("the fixture must carry an edges array");
    if doc_edges.is_empty() {
        doc_edges.push(serde_json::json!({
            "from": "no-such-node",
            "to": "also-no-such-node",
            "relation": "not_a_relation",
            "asserting_source": "https://example.com/claims/none",
        }));
    } else {
        doc_edges[0]["relation"] = serde_json::json!("not_a_relation");
    }
    let snapshot = TempFile::with_contents("schema-violation", &doc.to_string());

    let run = priora(&["check", snapshot.arg().as_str(), schema_arg().as_str()]);
    assert_error(&run, "does not conform to schema");
    assert!(
        run.stderr.contains("unknown relation 'not_a_relation'"),
        "the error must name the violation:\n{}",
        run.stderr
    );
}

// ---- --help and --version exit 0 on stdout ----

#[test]
fn help_and_version_exit_zero_printing_on_stdout_only() {
    for flag in ["--help", "-h"] {
        let run = priora(&[flag]);
        assert_success(&run);
        assert!(
            run.stdout.contains("Usage: priora"),
            "help must print the usage on stdout:\n{}",
            run.stdout
        );
        assert!(
            run.stdout.contains("priora traverse"),
            "the usage must list the traverse command:\n{}",
            run.stdout
        );
    }

    // An unknown flag before --help still prints the usage: --help wins.
    let run = priora(&["--bogus", "--help"]);
    assert_success(&run);
    assert!(
        run.stdout.contains("Usage: priora"),
        "--bogus --help must print the usage on stdout:\n{}",
        run.stdout
    );

    for flag in ["--version", "-V"] {
        let run = priora(&[flag]);
        assert_success(&run);
        assert_eq!(
            run.stdout,
            format!("priora {}\n", env!("CARGO_PKG_VERSION"))
        );
    }
}
