use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::Field;
use serde_json::Value;

type TableRow = Vec<(String, Option<String>)>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-preflight-json-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }

    fn copy_bundle(&self, tag: &str) -> PathBuf {
        let source = fixture("bundles/so101-search-e1");
        let destination = self.0.join(tag);
        fs::create_dir(&destination).expect("bundle copy directory");
        for entry in fs::read_dir(&source).expect("bundle fixture") {
            let entry = entry.expect("bundle entry");
            fs::copy(entry.path(), destination.join(entry.file_name())).expect("bundle file copy");
        }
        destination
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
}

fn priora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .expect("run priora")
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty(), "successful command wrote stderr");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(output.status.code(), Some(2), "stdout: {:?}", output.stdout);
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(needle), "missing {needle:?}:\n{stderr}");
}

fn preflight_json(bundle: &Path, overlay: &Path) -> Value {
    let stdout = success(priora(&[
        "preflight",
        "--format",
        "json",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]));
    serde_json::from_str(stdout.trim()).expect("preflight --format json must print one JSON value")
}

fn edge<'a>(list: &'a [Value], from: &str, to: &str, relation: &str) -> Option<&'a Value> {
    list.iter().find(|item| {
        item.get("from").and_then(Value::as_str) == Some(from)
            && item.get("to").and_then(Value::as_str) == Some(to)
            && item.get("relation").and_then(Value::as_str) == Some(relation)
    })
}

fn conflict<'a>(list: &'a [Value], id: &str) -> Option<&'a Value> {
    list.iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
}

fn cell<'a>(row: &'a TableRow, name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.as_deref())
}

fn read_parquet_rows(path: &Path) -> Vec<TableRow> {
    let file = fs::File::open(path).expect("open parquet");
    let reader = SerializedFileReader::new(file).expect("read parquet");
    RowIter::from_file_into(Box::new(reader))
        .map(|row| {
            row.expect("parquet row")
                .get_column_iter()
                .map(|(name, field)| {
                    let value = match field {
                        Field::Str(text) => Some(text.clone()),
                        Field::Null => None,
                        other => panic!("unexpected field {other:?}"),
                    };
                    (name.clone(), value)
                })
                .collect()
        })
        .collect()
}

fn write_parquet_rows(path: &Path, rows: &[TableRow]) {
    let mut present = Vec::new();
    for row in rows {
        for (name, _) in row {
            if !present.iter().any(|seen| seen == name) {
                present.push(name.clone());
            }
        }
    }
    let table = priora::parquet::table_with_production_columns_named(
        path.file_name()
            .and_then(|name| name.to_str())
            .expect("parquet file name"),
        &present,
        rows,
    )
    .expect("production column order");
    priora::parquet::write_table(path.to_str().expect("utf-8 path"), &table).expect("write table");
}

fn refresh_manifest(dir: &Path, snapshot_id: &str) {
    let path = dir.join("manifest.json");
    let mut manifest: Value =
        serde_json::from_str(&fs::read_to_string(&path).expect("read manifest"))
            .expect("manifest JSON");
    manifest["snapshot_id"] = Value::String(snapshot_id.to_owned());
    for table in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        let rows = read_parquet_rows(&dir.join(table)).len() as u64;
        manifest["tables"][table]["rows"] = Value::Number(rows.into());
    }
    fs::write(
        &path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&manifest).expect("serialize manifest")
        ),
    )
    .expect("manifest");
}

struct ClaimSpec<'a> {
    value: &'a str,
    source: &'a str,
    evidence_kind: &'a str,
}

fn conflict_row(
    subject: &str,
    status: &str,
    claim: ClaimSpec<'_>,
    resolution: Option<(&str, &str, &str)>,
) -> TableRow {
    let (rule, resolved_value, resolved_source) = resolution
        .map_or((None, None, None), |(rule, value, source)| {
            (Some(rule), Some(value), Some(source))
        });
    vec![
        (
            "conflict_id".to_owned(),
            Some("menagerie-upstream-commit".to_owned()),
        ),
        ("subject".to_owned(), Some(subject.to_owned())),
        ("status".to_owned(), Some(status.to_owned())),
        ("claim_value".to_owned(), Some(claim.value.to_owned())),
        ("claim_source_url".to_owned(), Some(claim.source.to_owned())),
        (
            "claim_evidence_kind".to_owned(),
            Some(claim.evidence_kind.to_owned()),
        ),
        ("resolution_rule".to_owned(), rule.map(str::to_owned)),
        (
            "resolved_value".to_owned(),
            resolved_value.map(str::to_owned),
        ),
        (
            "resolved_source_url".to_owned(),
            resolved_source.map(str::to_owned),
        ),
    ]
}

fn write_upstream_conflict(dir: &Path, resolved: bool) {
    let subject = "upstream commit of mujoco_menagerie robotstudio_so101 MJCF";
    let source = "https://github.com/google-deepmind/mujoco_menagerie/blob/3abca2e302625cec9429c49806121ea2855cef81/robotstudio_so101/README.md";
    let inferred = "1111111111111111111111111111111111111111";
    let declared = "aec17bbc256d1a7342d53aaa4950595d4c30b40d";
    let mut rows = read_parquet_rows(&dir.join("conflicts.parquet"));
    rows.retain(|row| cell(row, "conflict_id") != Some("menagerie-upstream-commit"));
    if resolved {
        let resolution = Some((
            "declared_structured_field_over_inferred_from_name",
            declared,
            source,
        ));
        rows.push(conflict_row(
            subject,
            "resolved",
            ClaimSpec {
                value: inferred,
                source,
                evidence_kind: "inferred_from_name",
            },
            resolution,
        ));
        rows.push(conflict_row(
            subject,
            "resolved",
            ClaimSpec {
                value: declared,
                source,
                evidence_kind: "declared_structured_field",
            },
            resolution,
        ));
    } else {
        rows.push(conflict_row(
            subject,
            "unresolved",
            ClaimSpec {
                value: inferred,
                source,
                evidence_kind: "inferred_from_name",
            },
            None,
        ));
        rows.push(conflict_row(
            subject,
            "unresolved",
            ClaimSpec {
                value: "2222222222222222222222222222222222222222",
                source,
                evidence_kind: "inferred_from_name",
            },
            None,
        ));
    }
    write_parquet_rows(&dir.join("conflicts.parquet"), &rows);
    refresh_manifest(dir, "so101-preflight-conflict-case");
}

#[test]
fn json_summary_matches_committed_fixture_and_documents_replacement_impact() {
    let bundle = fixture("bundles/so101-search-e1");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let stdout = success(priora(&[
        "preflight",
        "--format",
        "json",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]));
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/preflight-json-expected.json"
    ));
    assert_eq!(stdout, expected);
    assert_eq!(
        success(priora(&[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
            "--format=json",
        ])),
        expected,
        "--format=json must be accepted after the positional arguments"
    );

    let doc: Value = serde_json::from_str(stdout.trim()).expect("one JSON object");
    let object = doc.as_object().expect("top-level object");
    assert_eq!(object.len(), 3, "the shared shape has exactly three lists");
    for key in ["added_edges", "removed_edges", "new_or_changed_conflicts"] {
        assert!(object[key].is_array(), "{key} must be an array");
    }

    let added = object["added_edges"].as_array().expect("added_edges");
    assert_eq!(
        added.len(),
        1,
        "the join introduces one copied edge: {added:?}"
    );
    let copied = edge(added, "local:so101-mjcf-pin-example", "SO-101", "describes")
        .expect("copied describes edge on the local pin");
    assert_eq!(
        copied.get("asserting_source").and_then(Value::as_str),
        Some("https://github.com/google-deepmind/mujoco_menagerie/blob/3abca2e302625cec9429c49806121ea2855cef81/robotstudio_so101/README.md")
    );
    assert!(copied.get("old_asserting_source").is_none());

    let removed = object["removed_edges"].as_array().expect("removed_edges");
    assert_eq!(
        removed.len(),
        1,
        "only the non-recreated incident edge is lost: {removed:?}"
    );
    let lost = edge(
        removed,
        "latchbench-so101-menagerie-mjcf-pin-eval",
        "robotstudio_so101",
        "run_on",
    )
    .expect("incident run_on edge not reproduced on the local pin");
    assert_eq!(
        lost.get("asserting_source").and_then(Value::as_str),
        Some("https://github.com/UD-Y/latchbench/tree/2bcf73de934389b70f99f9b3f36f77a6e87aff90")
    );
    assert!(
        edge(removed, "robotstudio_so101", "SO-101", "describes").is_none(),
        "the re-created describes edge must not be reported as removed: {removed:?}"
    );

    let conflicts = object["new_or_changed_conflicts"]
        .as_array()
        .expect("new_or_changed_conflicts");
    let raised = conflict(conflicts, "menagerie-upstream-commit")
        .expect("the pin commit raises the upstream-commit conflict");
    assert_eq!(
        raised.get("subject").and_then(Value::as_str),
        Some("upstream commit of mujoco_menagerie robotstudio_so101 MJCF")
    );
    let claims = raised["claims"].as_array().expect("conflict claims");
    for value in [
        "608122e9ac330a753735f2e18aee73338e9ac407",
        "aec17bbc256d1a7342d53aaa4950595d4c30b40d",
    ] {
        assert!(
            claims.iter().any(|claim| {
                claim.get("value").and_then(Value::as_str) == Some(value)
                    && claim.get("asserting_source").and_then(Value::as_str) == Some(
                        "https://github.com/google-deepmind/mujoco_menagerie/blob/3abca2e302625cec9429c49806121ea2855cef81/robotstudio_so101/README.md",
                    )
            }),
            "claim {value} with asserting_source missing: {claims:?}"
        );
    }
    assert!(
        conflict(conflicts, "dataset-robot-type").is_none(),
        "the resolved fixture conflict must not be an unresolved introduction: {conflicts:?}"
    );
}

#[test]
fn dataset_pin_recreates_uses_and_loses_the_non_recreated_model_edge() {
    let doc = preflight_json(
        &fixture("bundles/so101-search"),
        &fixture("overlays/so101-dataset-revision.json"),
    );
    let added = doc["added_edges"].as_array().expect("added_edges");
    let copied = edge(
        added,
        "local:so101-dataset-revision-example",
        "SO-101",
        "uses",
    )
    .expect("copied uses edge on the local dataset pin");
    assert_eq!(
        copied.get("asserting_source").and_then(Value::as_str),
        Some("https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/f9b5e3f004d4dceee8bc8efbaf55cd013e46b707/meta/info.json")
    );

    let removed = doc["removed_edges"].as_array().expect("removed_edges");
    assert!(
        edge(
            removed,
            "DozenDucc/smolvla3",
            "youliangtan/so101-table-cleanup",
            "derived_from",
        )
        .is_some(),
        "the incident model edge is not re-created on the local pin: {removed:?}"
    );
    assert!(
        edge(removed, "youliangtan/so101-table-cleanup", "SO-101", "uses").is_none(),
        "the re-created uses edge must not be reported as removed: {removed:?}"
    );
    assert_eq!(
        doc["new_or_changed_conflicts"],
        Value::Array(Vec::new()),
        "a dataset revision pin introduces no upstream-commit conflict"
    );
}

#[test]
fn default_and_explicit_text_output_stay_byte_identical_on_existing_fixtures() {
    let cases = [
        (
            "bundles/so101-search",
            "overlays/so101-mjcf-pin.json",
            "overlays/preflight-expected.txt",
        ),
        (
            "bundles/so101-pinned",
            "overlays/so101-mjcf-pin.json",
            "overlays/preflight-expected-pinned.txt",
        ),
        (
            "bundles/so101-search-e1",
            "overlays/so101-mjcf-pin.json",
            "overlays/preflight-e1-expected.txt",
        ),
        (
            "bundles/so101-search",
            "overlays/so101-dataset-revision.json",
            "overlays/preflight-dataset-expected.txt",
        ),
        (
            "bundles/so101-pinned",
            "overlays/so101-dataset-revision.json",
            "overlays/preflight-dataset-expected-pinned.txt",
        ),
        (
            "bundles/so101-conditions",
            "overlays/so101-conditions.json",
            "overlays/preflight-conditions-expected.txt",
        ),
        (
            "bundles/so101-search-e1",
            "overlays/so101-runtime.json",
            "overlays/preflight-runtime-expected.txt",
        ),
    ];
    for (bundle, overlay, golden) in cases {
        let bundle = fixture(bundle).display().to_string();
        let overlay = fixture(overlay).display().to_string();
        let expected = fs::read_to_string(fixture(golden)).expect("preflight text golden");
        for args in [
            vec!["preflight", bundle.as_str(), overlay.as_str()],
            vec![
                "preflight",
                "--format",
                "text",
                bundle.as_str(),
                overlay.as_str(),
            ],
            vec![
                "preflight",
                bundle.as_str(),
                "--format=text",
                overlay.as_str(),
            ],
        ] {
            assert_eq!(success(priora(&args)), expected, "arguments: {args:?}");
        }
    }
}

#[test]
fn unknown_format_exits_two_and_names_json_and_text() {
    let bundle = fixture("bundles/so101-search");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let output = priora(&[
        "preflight",
        "--format",
        "yaml",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]);
    failure(&output, "json");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "error: unknown preflight --format 'yaml'; allowed values are 'json' and 'text'\n"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("text"),
        "allowed values must name text:\n{stderr}"
    );
    assert!(
        stderr.contains("yaml"),
        "rejected value must be named:\n{stderr}"
    );

    let missing = priora(&["preflight", "--format"]);
    failure(&missing, "json");
    assert_eq!(
        String::from_utf8_lossy(&missing.stderr),
        "error: preflight --format needs a value; allowed values are 'json' and 'text'\n"
    );
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.contains("text"),
        "a missing value must still name the allowed values:\n{stderr}"
    );
}

#[test]
fn evidence_kind_rule_filters_a_resolved_replacement_and_reopens_a_two_declared_conflict() {
    let temp = TempDir::new("evidence-cases");
    let overlay = fixture("overlays/so101-mjcf-pin.json");

    let resolved_bundle = temp.copy_bundle("resolved-replacement");
    write_upstream_conflict(&resolved_bundle, false);
    let resolved_doc = preflight_json(&resolved_bundle, &overlay);
    let resolved_conflicts = resolved_doc["new_or_changed_conflicts"]
        .as_array()
        .expect("conflict list");
    assert!(
        conflict(resolved_conflicts, "menagerie-upstream-commit").is_none(),
        "one declared overlay claim over only inferred claims is resolved and must be omitted: {resolved_conflicts:?}"
    );

    let reopened_bundle = temp.copy_bundle("reopened-replacement");
    write_upstream_conflict(&reopened_bundle, true);
    let reopened_doc = preflight_json(&reopened_bundle, &overlay);
    let reopened_conflicts = reopened_doc["new_or_changed_conflicts"]
        .as_array()
        .expect("conflict list");
    let reopened = conflict(reopened_conflicts, "menagerie-upstream-commit").expect(
        "the overlay adds a second disagreeing declared claim, so the conflict is unresolved",
    );
    let values: Vec<&str> = reopened["claims"]
        .as_array()
        .expect("claims")
        .iter()
        .filter_map(|claim| claim.get("value").and_then(Value::as_str))
        .collect();
    for value in [
        "1111111111111111111111111111111111111111",
        "608122e9ac330a753735f2e18aee73338e9ac407",
        "aec17bbc256d1a7342d53aaa4950595d4c30b40d",
    ] {
        assert!(values.contains(&value), "missing claim {value}: {values:?}");
    }
    assert!(
        conflict(reopened_conflicts, "dataset-robot-type").is_none(),
        "the already resolved dataset conflict stays omitted: {reopened_conflicts:?}"
    );
}

#[test]
fn help_and_schema_define_replacement_view_not_a_joined_table_dump() {
    let bundle = fixture("bundles/so101-search");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let help = success(priora(&[
        "preflight",
        "--help",
        &bundle.display().to_string(),
        &overlay.display().to_string(),
    ]));
    for needle in [
        "--format json",
        "replacement impact",
        "not a dump of the joined tables",
        "removed_edges",
        "from` or `to` is",
        "not re-create on the local pin",
        "must not appear as removed",
        "evidence-kind rule",
        "resolved conflicts are",
    ] {
        assert!(
            help.contains(needle),
            "preflight help must mention {needle}:\n{help}"
        );
    }

    let schema_text = success(priora(&["schema"]));
    let schema: Value = serde_json::from_str(schema_text.trim()).expect("schema JSON");
    let encoded = serde_json::to_string(&schema["diff_summary"]).expect("serialize diff_summary");
    for needle in [
        "preflight_replacement_view",
        "not_a_joined_table_dump",
        "not a dump of the joined tables",
        "not re-created on the local pin",
        "copied uses or describes edge",
        "must not appear as removed",
        "evidence-kind rule",
    ] {
        assert!(
            encoded.contains(needle),
            "diff_summary must mention {needle}: {encoded}"
        );
    }
}
