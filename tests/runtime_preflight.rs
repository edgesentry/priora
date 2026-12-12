//! Epic O: a local runtime overlay compared with public source-asserted
//! versions through priora preflight. Every case is offline and deterministic.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const E1_BUNDLE: &str = "bundles/so101-search-e1";
const RUNTIME_OVERLAY: &str = "overlays/so101-runtime.json";
const LATCHBENCH: &str = "IsaacLab-Arena aa36f19 (Isaac Lab submodule bb0c8e1 , Isaac Sim 6.1.0.0) and isaaclab-so101 12a3ecc";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-runtime-preflight-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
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

// Every run points the proxies at a closed local port, so a network call
// would fail the command instead of reaching the internet.
fn priora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .env("http_proxy", "http://127.0.0.1:1")
        .env("https_proxy", "http://127.0.0.1:1")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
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
    String::from_utf8(output.stdout).expect("UTF-8 stdout")
}

fn path_text(path: &Path) -> String {
    path.display().to_string()
}

fn preflight(bundle: &Path, overlay: &Path, json: bool) -> String {
    let bundle = path_text(bundle);
    let overlay = path_text(overlay);
    let mut args = vec!["preflight"];
    if json {
        args.push("--runtime-json");
    }
    args.push(&bundle);
    args.push(&overlay);
    success(priora(&args))
}

fn write_overlay(temp: &TempDir, tag: &str, contents: &str) -> PathBuf {
    let path = temp.0.join(format!("{tag}.json"));
    fs::write(&path, contents).expect("write overlay");
    path
}

fn with_runtime(base: &str, runtime: &str) -> String {
    let trimmed = base.trim_end();
    let body = trimmed.strip_suffix('}').expect("overlay object");
    format!("{},\n  \"runtime\": {runtime}\n}}\n", body.trim_end())
}

fn e1_overlay_with(runtime: &str) -> String {
    let base = fs::read_to_string(fixture(RUNTIME_OVERLAY)).expect("runtime overlay");
    let doc_end = base.find(",\n  \"runtime\"").expect("runtime key");
    with_runtime(&format!("{}\n}}", &base[..doc_end]), runtime)
}

fn json_rows(report: &str) -> Vec<serde_json::Value> {
    let doc: serde_json::Value = serde_json::from_str(report).expect("report JSON");
    doc["rows"].as_array().expect("rows").clone()
}

fn find_row<'a>(rows: &'a [serde_json::Value], node: &str, premise: &str) -> &'a serde_json::Value {
    rows.iter()
        .find(|row| row["node"]["id"] == node && row["premise"] == premise)
        .unwrap_or_else(|| panic!("no row {node} {premise}"))
}

#[test]
fn the_committed_runtime_overlay_reproduces_the_json_and_text_goldens_byte_for_byte() {
    let bundle = fixture(E1_BUNDLE);
    let overlay = fixture(RUNTIME_OVERLAY);
    let expected_json = fs::read_to_string(fixture("overlays/preflight-runtime-expected.json"))
        .expect("json golden");
    let expected_text = fs::read_to_string(fixture("overlays/preflight-runtime-expected.txt"))
        .expect("text golden");
    let first = preflight(&bundle, &overlay, true);
    assert_eq!(first, expected_json);
    assert_eq!(
        preflight(&bundle, &overlay, true),
        first,
        "second run must be byte-identical"
    );
    let text = preflight(&bundle, &overlay, false);
    assert_eq!(text, expected_text);
    assert_eq!(preflight(&bundle, &overlay, false), text);
    // A runtime-only overlay invents no scene-premise rows.
    assert!(!text.contains("Local scene conditions"), "{text}");

    let rows = json_rows(&first);
    // codebase_version exact match: v3.0 against a v3.0 dataset.
    let exact = find_row(
        &rows,
        "arash2060/so101-generalist-pretrain-v1",
        "codebase_version",
    );
    assert_eq!(exact["status"], "matched");
    assert_eq!(exact["public"], "v3.0");
    assert_eq!(exact["asserting_source"], "https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1/blob/d9fd943b692b8c10ad07017377f65162a9d3d661/meta/info.json");
    // codebase_version mismatch: v3.0 against a v2.1 dataset.
    let mismatch = find_row(&rows, "youliangtan/so101-table-cleanup", "codebase_version");
    assert_eq!(mismatch["status"], "mismatched");
    assert_eq!(mismatch["public"], "v2.1");
    // An explicit alias produces a match against the LatchBench string.
    let alias = find_row(
        &rows,
        "latchbench-so101-rj45-insertion",
        "environment_version",
    );
    assert_eq!(alias["status"], "matched");
    assert_eq!(alias["public"], LATCHBENCH);
    assert_eq!(
        alias["alias"],
        format!("latchbench-rj45-env -> {LATCHBENCH}")
    );
    assert_eq!(
        alias["asserting_source"],
        "https://github.com/UD-Y/latchbench/tree/2bcf73de934389b70f99f9b3f36f77a6e87aff90"
    );
    // A bare simulator version is unconfirmed against that same evaluation:
    // no public property stores it, so it has no public value and no source.
    let bare = find_row(&rows, "latchbench-so101-rj45-insertion", "isaac_sim");
    assert_eq!(bare["status"], "unconfirmed");
    assert!(
        bare.get("public").is_none() && bare.get("asserting_source").is_none(),
        "{bare}"
    );
    // Every comparable node is reported: 7 datasets with codebase_version and
    // 2 evaluations with environment_version.
    let mut nodes: Vec<String> = rows
        .iter()
        .map(|row| row["node"]["id"].as_str().expect("id").to_owned())
        .collect();
    nodes.dedup();
    assert_eq!(nodes.len(), 9, "{nodes:?}");
}

#[test]
fn an_exact_environment_version_matches_the_latchbench_string_without_an_alias() {
    let temp = TempDir::new("exact-env");
    let overlay = write_overlay(
        &temp,
        "exact",
        &e1_overlay_with(&format!("{{\"environment_version\": \"{LATCHBENCH}\"}}")),
    );
    let report = preflight(&fixture(E1_BUNDLE), &overlay, true);
    let rows = json_rows(&report);
    let row = find_row(
        &rows,
        "latchbench-so101-rj45-insertion",
        "environment_version",
    );
    assert_eq!(row["status"], "matched");
    assert!(row.get("alias").is_none(), "{row}");
    assert_eq!(
        find_row(
            &rows,
            "latchbench-so101-menagerie-mjcf-pin-eval",
            "environment_version"
        )["status"],
        "mismatched"
    );
    // An environment-only overlay adds no Dataset rows.
    assert!(
        rows.iter()
            .all(|row| row["node"]["kind"] == "SimulationEvaluation"),
        "{report}"
    );
}

#[test]
fn a_bare_component_is_never_matched_against_the_concatenated_string() {
    let temp = TempDir::new("component");
    for component in ["Isaac Sim 6.1.0.0", "6.1.0.0", "IsaacLab-Arena aa36f19"] {
        let overlay = write_overlay(
            &temp,
            "component",
            &e1_overlay_with(&format!(
                "{{\"environment_version\": \"{component}\", \"isaac_sim\": \"{component}\"}}"
            )),
        );
        let rows = json_rows(&preflight(&fixture(E1_BUNDLE), &overlay, true));
        assert_ne!(
            find_row(
                &rows,
                "latchbench-so101-rj45-insertion",
                "environment_version"
            )["status"],
            "matched",
            "{component}"
        );
        assert_eq!(
            find_row(&rows, "latchbench-so101-rj45-insertion", "isaac_sim")["status"],
            "unconfirmed",
            "{component}"
        );
        assert!(
            rows.iter().all(|row| row["status"] != "matched"),
            "{component}"
        );
    }
}

#[test]
fn one_pinned_dataset_is_reported_against_the_overlay() {
    let temp = TempDir::new("pinned");
    let overlay = write_overlay(
        &temp,
        "pinned",
        r#"{
  "format": "priora-local-overlay",
  "format_version": "1",
  "overlay_id": "pinned-runtime",
  "pin": {
    "asset": "youliangtan/so101-table-cleanup",
    "commit": "f9b5e3f004d4dceee8bc8efbaf55cd013e46b707",
    "source_url": "https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/f9b5e3f004d4dceee8bc8efbaf55cd013e46b707/meta/info.json"
  },
  "runtime": {"codebase_version": "v2.1"}
}
"#,
    );
    let text = preflight(&fixture("bundles/so101-pinned"), &overlay, false);
    assert!(text.contains("  Dataset youliangtan/so101-table-cleanup\n    summary: matched=1 mismatched=0 unconfirmed=0\n    codebase_version: matched\n      local: v2.1\n      public: v2.1\n      asserting_source: https://huggingface.co/datasets/youliangtan/so101-table-cleanup/blob/f9b5e3f004d4dceee8bc8efbaf55cd013e46b707/meta/info.json\n      overlay: local:pinned-runtime\n"), "{text}");
    assert!(text.contains("  Dataset arash2060/so101-generalist-pretrain-v1\n    summary: matched=0 mismatched=1 unconfirmed=0\n"), "{text}");
}

#[test]
fn conditions_and_runtime_print_as_additive_sections_and_n_goldens_hold() {
    let temp = TempDir::new("both");
    let base =
        fs::read_to_string(fixture("overlays/so101-conditions.json")).expect("conditions overlay");
    let overlay = write_overlay(
        &temp,
        "both",
        &with_runtime(&base, r#"{"codebase_version": "v2.1"}"#),
    );
    let bundle = fixture("bundles/so101-conditions");
    let conditions_golden =
        fs::read_to_string(fixture("overlays/preflight-conditions-expected.txt"))
            .expect("N golden");
    // The conditions-only overlay keeps its committed N golden.
    assert_eq!(
        preflight(&bundle, &fixture("overlays/so101-conditions.json"), false),
        conditions_golden
    );
    let both = preflight(&bundle, &overlay, false);
    let runtime = both
        .strip_prefix(conditions_golden.as_str())
        .unwrap_or_else(|| panic!("conditions report must stay a byte-identical prefix:\n{both}"));
    assert!(runtime.starts_with("Local runtime versions versus public source-asserted versions (overlay local:so101-conditions-example):\n"), "{runtime}");
    assert!(runtime.contains("  Dataset youliangtan/so101-table-cleanup\n    summary: matched=1 mismatched=0 unconfirmed=0\n"), "{runtime}");
    assert!(runtime.contains("  Dataset lerobot/svla_so101_pickplace\n    summary: matched=0 mismatched=1 unconfirmed=0\n"), "{runtime}");
}

#[test]
fn pin_only_preflight_and_default_compare_stay_unchanged() {
    let pin_only = preflight(
        &fixture(E1_BUNDLE),
        &fixture("overlays/so101-mjcf-pin.json"),
        false,
    );
    assert_eq!(
        pin_only,
        fs::read_to_string(fixture("overlays/preflight-e1-expected.txt")).expect("e1 golden")
    );
    let compare = success(priora(&[
        "compare",
        &path_text(&fixture("bundles/so101-search")),
        &path_text(&fixture(E1_BUNDLE)),
    ]));
    assert!(compare.starts_with("Compare "), "{compare}");
    assert!(
        !compare.contains("runtime") && !compare.contains("codebase_version"),
        "{compare}"
    );
}

#[test]
fn an_invalid_runtime_overlay_exits_2_with_nothing_on_stdout() {
    let temp = TempDir::new("invalid");
    let bundle = path_text(&fixture(E1_BUNDLE));
    let cases = [
        ("array", e1_overlay_with("[]")),
        ("number", e1_overlay_with(r#"{"codebase_version": 3.0}"#)),
        (
            "empty-value",
            e1_overlay_with(r#"{"codebase_version": ""}"#),
        ),
        ("empty-object", e1_overlay_with("{}")),
        (
            "alias-number",
            e1_overlay_with(r#"{"codebase_version": "3.0", "aliases": {"3.0": 3}}"#),
        ),
        ("not-json", "{\"runtime\": ".to_owned()),
    ];
    for (tag, contents) in cases {
        let overlay = path_text(&write_overlay(&temp, tag, &contents));
        for json in [false, true] {
            let mut args = vec!["preflight"];
            if json {
                args.push("--runtime-json");
            }
            args.push(&bundle);
            args.push(&overlay);
            let output = priora(&args);
            assert_eq!(output.status.code(), Some(2), "{tag}");
            assert!(output.stdout.is_empty(), "{tag}");
            assert!(
                String::from_utf8_lossy(&output.stderr).starts_with("error: "),
                "{tag}"
            );
        }
    }
    // --runtime-json needs a runtime object.
    let output = priora(&[
        "preflight",
        "--runtime-json",
        &bundle,
        &path_text(&fixture("overlays/so101-mjcf-pin.json")),
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn help_and_schema_describe_the_runtime_overlay_and_row_shape() {
    let help = success(priora(&["preflight", "--help"]));
    for needle in [
        "--runtime-json",
        "codebase_version",
        "environment_version",
        "info_json_url",
        "source_url",
        "unconfirmed",
        "aliases",
    ] {
        assert!(help.contains(needle), "{needle}");
    }
    let schema: serde_json::Value =
        serde_json::from_str(&success(priora(&["schema"]))).expect("schema JSON");
    let runtime = &schema["overlay_runtime"];
    for field in [
        "node",
        "premise",
        "status",
        "local",
        "public",
        "asserting_source",
    ] {
        assert!(runtime["row_fields"].get(field).is_some(), "{field}");
    }
    assert!(runtime["compared_properties"]
        .get("codebase_version")
        .is_some());
    assert!(runtime["compared_properties"]
        .get("environment_version")
        .is_some());
}
