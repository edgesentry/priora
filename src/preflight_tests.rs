use super::*;
use crate::ask::compile_intents;
use crate::bundle::load_bundle;
fn fixture_overlay() -> Overlay {
    let path = format!(
        "{}/fixtures/overlays/so101-mjcf-pin.json",
        env!("CARGO_MANIFEST_DIR")
    );
    read_overlay(&path).expect("committed overlay fixture")
}

fn search_bundle() -> crate::bundle::Bundle {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    load_bundle(&dir).expect("so101-search bundle")
}

fn run_preflight_on_joined(bundle: &crate::bundle::Bundle, overlay: &Overlay) -> String {
    let intents = compile_intents().expect("intents");
    let robot_id = pinned_robot_id(&intents).expect("robot");
    let groups = conflict_groups(&bundle.conflicts).expect("groups");
    let (joined_nodes, joined_edges) =
        join_bundle(&bundle.nodes, &bundle.edges, &groups, overlay, &robot_id).expect("join");
    let mut conn = load_graph(&joined_nodes, &joined_edges).expect("graph");
    let (links, models) = run_intents(&mut conn, &intents).expect("intents run");
    let evaluation_rows = query_evaluation_rows(&mut conn, crate::robot_profile::DEFAULT_ROBOT_ID)
        .expect("evaluations");
    render_preflight(PreflightReport {
        snapshot_id: &bundle.snapshot_id,
        robot_id: &robot_id,
        overlay,
        bundle_nodes: &bundle.nodes,
        bundle_edges: &bundle.edges,
        links: &links,
        models: &models,
        evaluation_rows: &evaluation_rows,
        groups: &groups,
    })
    .expect("render")
}

#[test]
fn search_bundle_reports_no_affected_evaluations_and_no_hardware_rows() {
    let out = run_preflight_on_joined(&search_bundle(), &fixture_overlay());
    assert!(
        out.contains("Affected public simulation evaluation links: none\n"),
        "{out}"
    );
    assert!(
        out.contains("Public real-hardware validation links in the recorded bundle: none\n"),
        "{out}"
    );
    assert!(
        !out.contains("latchbench-so101-rj45-insertion"),
        "must not fabricate evaluation links:\n{out}"
    );
}

#[test]
fn search_bundle_without_evaluation_rows_reports_explicit_hardware_absence() {
    let out = run_preflight_on_joined(&search_bundle(), &fixture_overlay());
    assert!(
        out.contains("Public real-hardware validation links in the recorded bundle: none\n"),
        "{out}"
    );
}

#[test]
fn simulation_evaluation_on_local_overlay_environment_is_affected() {
    let bundle = search_bundle();
    let overlay = fixture_overlay();
    let local_id = local_node_id(&overlay.overlay_id);
    let intents = compile_intents().expect("intents");
    let robot_id = pinned_robot_id(&intents).expect("robot");
    let groups = conflict_groups(&bundle.conflicts).expect("groups");
    let (mut joined_nodes, mut joined_edges) =
        join_bundle(&bundle.nodes, &bundle.edges, &groups, &overlay, &robot_id).expect("join");
    let retrieved = "2026-12-02T12:00:00Z";
    let source = "https://github.com/UD-Y/latchbench/tree/2bcf73de934389b70f99f9b3f36f77a6e87aff90";
    let model = "zz-local-env-eval-model";
    let evaluation = "zz-local-env-eval";
    joined_nodes.push(vec![
        ("id".to_owned(), Some(model.to_owned())),
        ("kind".to_owned(), Some("Model".to_owned())),
        (
            "label".to_owned(),
            Some("Synthetic model for local overlay environment eval".to_owned()),
        ),
        ("source_url".to_owned(), Some(source.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ]);
    joined_nodes.push(vec![
        ("id".to_owned(), Some(evaluation.to_owned())),
        ("kind".to_owned(), Some("SimulationEvaluation".to_owned())),
        (
            "label".to_owned(),
            Some("Evaluation run on the local overlay simulation asset only".to_owned()),
        ),
        ("source_url".to_owned(), Some(source.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ]);
    joined_edges.push(vec![
        ("from".to_owned(), Some(model.to_owned())),
        ("to".to_owned(), Some(evaluation.to_owned())),
        ("relation".to_owned(), Some("evaluated_in".to_owned())),
        ("asserting_source".to_owned(), Some(source.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ]);
    joined_edges.push(vec![
        ("from".to_owned(), Some(evaluation.to_owned())),
        ("to".to_owned(), Some(local_id.clone())),
        ("relation".to_owned(), Some("run_on".to_owned())),
        ("asserting_source".to_owned(), Some(source.to_owned())),
        ("retrieved_at".to_owned(), Some(retrieved.to_owned())),
    ]);

    let mut conn = load_graph(&joined_nodes, &joined_edges).expect("graph");
    let (links, models) = run_intents(&mut conn, &intents).expect("intents");
    let evaluation_rows = query_evaluation_rows(&mut conn, crate::robot_profile::DEFAULT_ROBOT_ID)
        .expect("evaluations");
    let out = render_preflight(PreflightReport {
        snapshot_id: &bundle.snapshot_id,
        robot_id: &robot_id,
        overlay: &overlay,
        bundle_nodes: &bundle.nodes,
        bundle_edges: &bundle.edges,
        links: &links,
        models: &models,
        evaluation_rows: &evaluation_rows,
        groups: &groups,
    })
    .expect("render");

    assert!(
        out.contains("Affected public simulation evaluation links:\n  zz-local-env-eval-model"),
        "{out}"
    );
    assert!(
        out.contains(&format!("    environment: {local_id}\n")),
        "{out}"
    );
    assert!(
        !out.contains("    environment: robotstudio_so101\n"),
        "must match local overlay id, not only the pinned public asset id:\n{out}"
    );
}

#[test]
fn so101_mjcf_pin_overlay_fixture_has_single_trailing_newline() {
    let bytes = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-mjcf-pin.json"
    ));
    assert!(
        bytes.ends_with(b"}\n"),
        "overlay fixture must end with a single trailing newline"
    );
}

#[test]
fn golden_matches_committed_expected_output() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let overlay = format!(
        "{}/fixtures/overlays/so101-mjcf-pin.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/preflight-expected.txt"
    ));
    let out = preflight_bundle(&dir, &overlay).expect("preflight");
    assert_eq!(out, expected);
    let again = preflight_bundle(&dir, &overlay).expect("preflight again");
    assert_eq!(again, expected);
}

/// Every production `src/**/*.rs` module linked into the binary except network fetch.
const OFFLINE_PRODUCTION_SOURCES: &[(&str, &str)] = &[
    ("ask.rs", include_str!("ask.rs")),
    ("ask_search.rs", include_str!("ask_search.rs")),
    ("attribution.rs", include_str!("attribution.rs")),
    ("bundle.rs", include_str!("bundle.rs")),
    (
        "bundle_schema_rows.rs",
        include_str!("bundle_schema_rows.rs"),
    ),
    ("cli.rs", include_str!("cli.rs")),
    ("collect_search.rs", include_str!("collect_search.rs")),
    ("compare.rs", include_str!("compare.rs")),
    ("conditions.rs", include_str!("conditions.rs")),
    ("conflict.rs", include_str!("conflict.rs")),
    ("csv_import.rs", include_str!("csv_import.rs")),
    ("datapackage.rs", include_str!("datapackage.rs")),
    ("diff_summary.rs", include_str!("diff_summary.rs")),
    ("demo_check.rs", include_str!("demo_check.rs")),
    ("embedded.rs", include_str!("embedded.rs")),
    ("evaluations/mod.rs", include_str!("evaluations/mod.rs")),
    ("evaluations/ask.rs", include_str!("evaluations/ask.rs")),
    (
        "evaluations/collect.rs",
        include_str!("evaluations/collect.rs"),
    ),
    (
        "evaluations/report.rs",
        include_str!("evaluations/report.rs"),
    ),
    ("export_metadata.rs", include_str!("export_metadata.rs")),
    (
        "hardware_validations/mod.rs",
        include_str!("hardware_validations/mod.rs"),
    ),
    ("front_matter.rs", include_str!("front_matter.rs")),
    ("github_readme.rs", include_str!("github_readme.rs")),
    ("intent_compile.rs", include_str!("intent_compile.rs")),
    ("json.rs", include_str!("json.rs")),
    ("lib.rs", include_str!("lib.rs")),
    ("main.rs", include_str!("main.rs")),
    ("metadata_mapping.rs", include_str!("metadata_mapping.rs")),
    ("parquet.rs", include_str!("parquet.rs")),
    ("parquet_tasks.rs", include_str!("parquet_tasks.rs")),
    ("preflight.rs", include_str!("preflight.rs")),
    ("publish_check.rs", include_str!("publish_check.rs")),
    ("publish_layout.rs", include_str!("publish_layout.rs")),
    (
        "publish_upload_plan.rs",
        include_str!("publish_upload_plan.rs"),
    ),
    ("query.rs", include_str!("query.rs")),
    ("rebuild.rs", include_str!("rebuild.rs")),
    ("robot_profile.rs", include_str!("robot_profile.rs")),
    ("runtime.rs", include_str!("runtime.rs")),
    ("render.rs", include_str!("render.rs")),
    ("schema.rs", include_str!("schema.rs")),
    ("schema_version.rs", include_str!("schema_version.rs")),
    ("scheduled.rs", include_str!("scheduled.rs")),
    (
        "scheduled_definition.rs",
        include_str!("scheduled_definition.rs"),
    ),
    (
        "scheduled_checkpoint.rs",
        include_str!("scheduled_checkpoint.rs"),
    ),
    ("scheduled_items.rs", include_str!("scheduled_items.rs")),
    (
        "scheduled_menagerie.rs",
        include_str!("scheduled_menagerie.rs"),
    ),
    ("scheduled_pages.rs", include_str!("scheduled_pages.rs")),
    (
        "scheduled_parallel.rs",
        include_str!("scheduled_parallel.rs"),
    ),
    ("search.rs", include_str!("search.rs")),
    ("sha256.rs", include_str!("sha256.rs")),
    ("skipped.rs", include_str!("skipped.rs")),
    ("snapshot_stats.rs", include_str!("snapshot_stats.rs")),
    ("table_counts.rs", include_str!("table_counts.rs")),
    ("task_nodes.rs", include_str!("task_nodes.rs")),
    ("typed_columns.rs", include_str!("typed_columns.rs")),
    ("traverse.rs", include_str!("traverse.rs")),
];

const NETWORK_API_NEEDLES: &[&str] = &[
    concat!("std", "::net"),
    concat!("std", "::process::Command"),
    "Command::new",
];

const ALLOWED_MANIFEST_DEPS: &[&str] = &[
    "relate",
    "ontographia-core",
    "ontographia-adapters",
    "parquet",
    "serde_json",
    "saphyr",
    "csv",
];

const FORBIDDEN_MANIFEST_DEPS: &[&str] = &[
    "reqwest",
    "ureq",
    "hyper",
    "curl",
    "surf",
    "isahc",
    "attohttpc",
    "tokio",
];

fn skip_line_comment(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize) -> usize {
    i += 2;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    i
}

fn skip_quoted_string(bytes: &[u8], mut i: usize) -> usize {
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
        } else if bytes[i] == b'"' {
            return i + 1;
        } else {
            i += 1;
        }
    }
    i
}

fn skip_raw_string(bytes: &[u8], i: usize) -> Option<usize> {
    let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
    let r_pos = if bytes[i] == b'r' && !prev_is_ident {
        i
    } else if matches!(bytes[i], b'b' | b'c')
        && !prev_is_ident
        && i + 1 < bytes.len()
        && bytes[i + 1] == b'r'
    {
        i + 1
    } else {
        return None;
    };
    let mut j = r_pos + 1;
    let mut hashes = 0usize;
    while j < bytes.len() && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if j >= bytes.len() || bytes[j] != b'"' {
        return None;
    }
    j += 1;
    while j < bytes.len() {
        if bytes[j] == b'"' {
            let mut k = j + 1;
            let mut matched = 0usize;
            while matched < hashes && k < bytes.len() && bytes[k] == b'#' {
                matched += 1;
                k += 1;
            }
            if matched == hashes {
                return Some(k);
            }
        }
        j += 1;
    }
    Some(bytes.len())
}

fn skip_char_or_lifetime(source: &str, bytes: &[u8], i: usize) -> usize {
    if i + 1 >= bytes.len() {
        return i + 1;
    }
    if bytes[i + 1] == b'\\' {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'\n' {
            if bytes[j] == b'\\' {
                j = (j + 2).min(bytes.len());
            } else if bytes[j] == b'\'' {
                return j + 1;
            } else {
                j += 1;
            }
        }
        return i + 1;
    }
    if let Some(ch) = source[i + 1..].chars().next() {
        let after = i + 1 + ch.len_utf8();
        if after < bytes.len() && bytes[after] == b'\'' {
            return after + 1;
        }
    }
    i + 1
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i = skip_line_comment(bytes, i);
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i = skip_block_comment(bytes, i);
        } else {
            break;
        }
    }
    i
}

fn skip_non_code_token(source: &str, bytes: &[u8], i: usize) -> Option<usize> {
    if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
        Some(skip_line_comment(bytes, i))
    } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
        Some(skip_block_comment(bytes, i))
    } else if let Some(end) = skip_raw_string(bytes, i) {
        Some(end)
    } else if bytes[i] == b'"' {
        Some(skip_quoted_string(bytes, i))
    } else if bytes[i] == b'\'' {
        Some(skip_char_or_lifetime(source, bytes, i))
    } else {
        None
    }
}

fn read_ident(bytes: &[u8], i: usize) -> Option<(&[u8], usize)> {
    if i >= bytes.len() || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    Some((&bytes[i..j], j))
}

fn item_requires_semicolon(bytes: &[u8], mut i: usize) -> bool {
    i = skip_ws_and_comments(bytes, i);
    if let Some((ident, next)) = read_ident(bytes, i) {
        if ident == b"pub" {
            i = skip_ws_and_comments(bytes, next);
            if i < bytes.len() && bytes[i] == b'(' {
                let mut depth = 1usize;
                i += 1;
                while i < bytes.len() && depth > 0 {
                    match bytes[i] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                i = skip_ws_and_comments(bytes, i);
            }
        }
    }
    let Some((ident, next)) = read_ident(bytes, i) else {
        return false;
    };
    if matches!(ident, b"let" | b"static" | b"type" | b"use") {
        return true;
    }
    if ident == b"const" {
        let after = skip_ws_and_comments(bytes, next);
        if let Some((second, _)) = read_ident(bytes, after) {
            return !matches!(second, b"fn" | b"unsafe" | b"extern");
        }
        return true;
    }
    false
}

fn match_cfg_test_attr(source: &str, bytes: &[u8], i: usize) -> Option<usize> {
    if i + 1 >= bytes.len() || bytes[i] != b'#' || bytes[i + 1] != b'[' {
        return None;
    }
    let mut j = i + 2;
    let mut bracket_depth = 1usize;
    let mut compact = String::new();
    while j < bytes.len() && bracket_depth > 0 {
        if let Some(next) = skip_non_code_token(source, bytes, j) {
            compact.push_str(&source[j..next]);
            j = next;
        } else if bytes[j] == b'[' {
            bracket_depth += 1;
            compact.push('[');
            j += 1;
        } else if bytes[j] == b']' {
            bracket_depth -= 1;
            if bracket_depth > 0 {
                compact.push(']');
            }
            j += 1;
        } else {
            let ch = source[j..].chars().next()?;
            if !ch.is_ascii_whitespace() {
                compact.push(ch);
            }
            j += ch.len_utf8();
        }
    }
    if bracket_depth == 0 && (compact == "cfg(test)" || compact == "cfg(all(test))") {
        Some(j)
    } else {
        None
    }
}

fn skip_cfg_test_item(source: &str, bytes: &[u8], mut i: usize) -> usize {
    loop {
        i = skip_ws_and_comments(bytes, i);
        if i + 1 < bytes.len() && bytes[i] == b'#' && bytes[i + 1] == b'[' {
            i += 2;
            let mut bracket_depth = 1usize;
            while i < bytes.len() && bracket_depth > 0 {
                if let Some(next) = skip_non_code_token(source, bytes, i) {
                    i = next;
                } else if bytes[i] == b'[' {
                    bracket_depth += 1;
                    i += 1;
                } else if bytes[i] == b']' {
                    bracket_depth -= 1;
                    i += 1;
                } else {
                    i += 1;
                }
            }
        } else {
            break;
        }
    }

    let needs_semicolon = item_requires_semicolon(bytes, i);
    let mut brace_depth = 0usize;
    let mut delim_depth = 0usize;
    while i < bytes.len() {
        if let Some(next) = skip_non_code_token(source, bytes, i) {
            i = next;
            continue;
        }
        match bytes[i] {
            b'(' | b'[' => {
                delim_depth += 1;
                i += 1;
            }
            b')' | b']' => {
                if brace_depth == 0 && delim_depth == 0 {
                    break;
                }
                delim_depth -= 1;
                i += 1;
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                if brace_depth == 0 && delim_depth == 0 {
                    break;
                }
                brace_depth -= 1;
                i += 1;
                if brace_depth == 0 && delim_depth == 0 && !needs_semicolon {
                    let next = skip_ws_and_comments(bytes, i);
                    if next >= bytes.len() || !matches!(bytes[next], b',' | b';') {
                        break;
                    }
                }
            }
            b';' | b',' if brace_depth == 0 && delim_depth == 0 => {
                i += 1;
                break;
            }
            _ => i += 1,
        }
    }
    i
}

fn production_rust(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next) = skip_non_code_token(source, bytes, i) {
            out.push_str(&source[i..next]);
            i = next;
            continue;
        }
        if let Some(next) = match_cfg_test_attr(source, bytes, i) {
            i = skip_cfg_test_item(source, bytes, next);
            out.push('\n');
            continue;
        }
        let ch = source[i..].chars().next().expect("valid UTF-8");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_network_api(production: &str) -> Option<&'static str> {
    NETWORK_API_NEEDLES
        .iter()
        .copied()
        .find(|needle| production.contains(needle))
}

fn assert_offline_module_has_no_network_api(source: &str, module: &str) {
    let production = production_rust(source);
    if let Some(needle) = find_network_api(&production) {
        panic!("offline module {module} must not use network API {needle:?}");
    }
}

const MANIFEST_DIR_NEEDLE: &str = "env!(\"CARGO_MANIFEST_DIR\")";

#[test]
fn offline_production_modules_do_not_read_the_source_tree_via_manifest_dir() {
    for (module, source) in OFFLINE_PRODUCTION_SOURCES {
        if *module == "embedded.rs" {
            continue;
        }
        let production = production_rust(source);
        assert!(
            !production.contains(MANIFEST_DIR_NEEDLE),
            "offline production module {module} must not build paths from CARGO_MANIFEST_DIR; embed assets instead"
        );
    }
}

#[test]
fn offline_scan_refuses_forbidden_call_after_cfg_test_helper() {
    let source = concat!(
        "pub fn before() {}\n",
        "#[cfg(test)]\n",
        "pub(crate) const TEST_CEILING: usize = 1;\n",
        "#[cfg(test)]\n",
        "pub(crate) fn test_helper() {\n",
        "    let _ = ",
        "Command::new",
        "(\"curl\");\n",
        "}\n",
        "pub fn after() {\n",
        "    let _ = ",
        "Command::new",
        "(\"curl\");\n",
        "}\n",
    );
    let err = find_network_api(&production_rust(source))
        .expect("forbidden call after #[cfg(test)] helper must be caught");
    assert_eq!(err, "Command::new");
    let clean_after_helper = concat!(
        "pub fn before() {}\n",
        "#[cfg(test)]\n",
        "pub(crate) fn test_helper() {\n",
        "    let _ = ",
        "Command::new",
        "(\"curl\");\n",
        "}\n",
        "pub fn after() -> usize { 1 }\n",
    );
    assert_eq!(find_network_api(&production_rust(clean_after_helper)), None);
}

#[test]
fn offline_scan_handles_comma_terminated_cfg_test_items() {
    let struct_field = concat!(
        "struct S {\n",
        "    #[cfg(test)]\n",
        "    test_only: u32,\n",
        "    prod: u32,\n",
        "}\n",
        "pub fn after() {\n",
        "    let _ = ",
        "Command::new",
        "(\"curl\");\n",
        "}\n",
    );
    assert_eq!(
        find_network_api(&production_rust(struct_field)),
        Some("Command::new")
    );

    let enum_variant = concat!(
        "enum E {\n",
        "    #[cfg(test)]\n",
        "    TestStruct { x: u32 },\n",
        "    Prod,\n",
        "}\n",
        "pub fn after() {\n",
        "    let _ = ",
        "Command::new",
        "(\"curl\");\n",
        "}\n",
    );
    assert_eq!(
        find_network_api(&production_rust(enum_variant)),
        Some("Command::new")
    );

    let match_arm = concat!(
        "pub fn f(x: u8) {\n",
        "    match x {\n",
        "        #[cfg(test)]\n",
        "        0 => 1,\n",
        "        _ => { let _ = ",
        "Command::new",
        "(\"curl\"); }\n",
        "    }\n",
        "}\n",
    );
    assert_eq!(
        find_network_api(&production_rust(match_arm)),
        Some("Command::new")
    );

    let clean_match_arm = concat!(
        "pub fn f(x: u8) -> u8 {\n",
        "    match x {\n",
        "        #[cfg(test)]\n",
        "        0 => { let _ = ",
        "Command::new",
        "(\"curl\"); 1 },\n",
        "        _ => 2,\n",
        "    }\n",
        "}\n",
    );
    assert_eq!(find_network_api(&production_rust(clean_match_arm)), None);
}

#[test]
fn offline_scan_ignores_cfg_test_marker_inside_raw_c_string() {
    let source = concat!(
        "pub fn before() {\n",
        "    let _ = cr#\"prefix \" #[cfg(test)]\"#;\n",
        "}\n",
        "pub fn after() {\n",
        "    let _ = ",
        "Command::new",
        "(\"curl\");\n",
        "}\n",
    );
    assert_eq!(
        find_network_api(&production_rust(source)),
        Some("Command::new")
    );
}

#[test]
fn offline_scan_skips_cfg_test_statement_with_intermediate_block() {
    let source = concat!(
        "pub fn f() {\n",
        "    #[cfg(test)]\n",
        "    let _ = { 1 } + { let _ = ",
        "Command::new",
        "(\"curl\"); 2 };\n",
        "}\n",
        "pub fn clean() -> usize { 1 }\n",
    );
    assert_eq!(find_network_api(&production_rust(source)), None);

    let with_later_call = concat!(
        "pub fn f() {\n",
        "    #[cfg(test)]\n",
        "    pub(crate) const X: usize = { 1 } + { 2 };\n",
        "    let _ = ",
        "Command::new",
        "(\"curl\");\n",
        "}\n",
    );
    assert_eq!(
        find_network_api(&production_rust(with_later_call)),
        Some("Command::new")
    );
}

#[test]
fn offline_scan_handles_cfg_test_whitespace_and_all_variants() {
    let source = concat!(
        "pub fn before() {}\n",
        "#[cfg( test )]\n",
        "fn test_helper() {\n",
        "    let _ = ",
        "Command::new",
        "(\"curl\");\n",
        "}\n",
        "#[cfg(all(test))]\n",
        "fn test_helper_all() {\n",
        "    let _ = ",
        "Command::new",
        "(\"curl\");\n",
        "}\n",
        "pub fn after() -> usize { 1 }\n",
    );
    assert_eq!(find_network_api(&production_rust(source)), None);

    let not_test = concat!(
        "#[cfg(not(test))]\n",
        "pub fn prod() {\n",
        "    let _ = ",
        "Command::new",
        "(\"curl\");\n",
        "}\n",
    );
    assert_eq!(
        find_network_api(&production_rust(not_test)),
        Some("Command::new")
    );
}

#[test]
fn offline_production_modules_make_no_network_api_usage() {
    assert!(
        OFFLINE_PRODUCTION_SOURCES.len() >= 10,
        "the offline scan must cover the preflight dependency graph, not only preflight.rs"
    );
    let names: Vec<_> = OFFLINE_PRODUCTION_SOURCES
        .iter()
        .map(|(name, _)| *name)
        .collect();
    for required in [
        "ask.rs",
        "ask_search.rs",
        "bundle.rs",
        "compare.rs",
        "schema.rs",
    ] {
        assert!(
            names.contains(&required),
            "offline scan must include {required} so preflight-path network use is caught"
        );
    }
    assert!(
        !names.contains(&"live.rs"),
        "live fetch belongs outside the offline module scan"
    );
    for (module, source) in OFFLINE_PRODUCTION_SOURCES {
        assert_offline_module_has_no_network_api(source, module);
    }
}

#[test]
fn manifest_direct_dependencies_are_offline_friendly() {
    let manifest = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    let mut in_deps = false;
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed == "[dependencies]" {
            in_deps = true;
            continue;
        }
        if trimmed.starts_with('[') {
            if in_deps {
                break;
            }
            continue;
        }
        if !in_deps || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let name = trimmed.split('=').next().unwrap().trim();
        assert!(
            ALLOWED_MANIFEST_DEPS.contains(&name),
            "unexpected [dependencies] entry '{name}' for the offline preflight path"
        );
        assert!(
            !FORBIDDEN_MANIFEST_DEPS.contains(&name),
            "forbidden network-oriented dependency '{name}' in Cargo.toml"
        );
    }
}

#[test]
fn unknown_top_level_overlay_field_is_refused() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-mjcf-pin.json"
    ))
    .replace(
        "\"overlay_id\": \"so101-mjcf-pin-example\"",
        "\"overlay_id\": \"so101-mjcf-pin-example\",\n  \"mystery\": \"x\"",
    );
    let tmp = std::env::temp_dir().join(format!(
        "priora-overlay-top-level-extra-{}",
        std::process::id()
    ));
    std::fs::write(&tmp, raw).expect("temp overlay");
    let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("extra top-level");
    assert!(err.contains("unexpected field"), "{err}");
    assert!(err.contains("mystery"), "{err}");
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn unknown_pin_overlay_field_is_refused() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-mjcf-pin.json"
    ))
    .replace(
        "\"commit\": \"608122e9ac330a753735f2e18aee73338e9ac407\"",
        "\"commit\": \"608122e9ac330a753735f2e18aee73338e9ac407\",\n    \"extra\": \"x\"",
    );
    let tmp = std::env::temp_dir().join(format!("priora-overlay-pin-extra-{}", std::process::id()));
    std::fs::write(&tmp, raw).expect("temp overlay");
    let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("extra pin field");
    assert!(err.contains("unexpected field"), "{err}");
    assert!(err.contains("pin"), "{err}");
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn missing_overlay_file_is_refused() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let err = preflight_bundle(&dir, "/no/such/overlay.json").expect_err("missing overlay");
    assert!(err.starts_with("error:"), "{err}");
    assert!(err.contains("overlay"), "{err}");
}

#[test]
fn malformed_overlay_json_is_refused() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let tmp = std::env::temp_dir().join(format!("priora-overlay-bad-json-{}", std::process::id()));
    std::fs::write(&tmp, "{ not-json").expect("temp overlay");
    let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("bad json");
    assert!(err.contains("invalid overlay"), "{err}");
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn wrong_overlay_format_version_is_refused() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-mjcf-pin.json"
    ))
    .replace("\"format_version\": \"1\"", "\"format_version\": \"2\"");
    let tmp = std::env::temp_dir().join(format!("priora-overlay-version-{}", std::process::id()));
    std::fs::write(&tmp, raw).expect("temp overlay");
    let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("wrong version");
    assert!(err.contains("format_version"), "{err}");
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn wrong_overlay_format_is_refused() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-mjcf-pin.json"
    ))
    .replace("priora-local-overlay", "priora-wrong-overlay");
    let tmp = std::env::temp_dir().join(format!("priora-overlay-fmt-{}", std::process::id()));
    std::fs::write(&tmp, raw).expect("temp overlay");
    let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("wrong format");
    assert!(err.contains("format"), "{err}");
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn removed_describes_edge_on_pinned_asset_is_refused() {
    let bundle = search_bundle();
    let overlay = fixture_overlay();
    let intents = compile_intents().expect("intents");
    let robot_id = pinned_robot_id(&intents).expect("robot");
    let edges: Vec<_> = bundle
        .edges
        .iter()
        .filter(|row| {
            !(column(row, "from") == Some(overlay.pin.asset.as_str())
                && column(row, "relation") == Some("describes"))
        })
        .cloned()
        .collect();
    let groups = conflict_groups(&bundle.conflicts).expect("groups");
    let err =
        join_bundle(&bundle.nodes, &edges, &groups, &overlay, &robot_id).expect_err("no describes");
    assert!(err.contains("describes"), "{err}");
}

#[test]
fn existing_local_overlay_id_node_is_refused() {
    let bundle = search_bundle();
    let overlay = fixture_overlay();
    let intents = compile_intents().expect("intents");
    let robot_id = pinned_robot_id(&intents).expect("robot");
    let groups = conflict_groups(&bundle.conflicts).expect("groups");
    let mut nodes = bundle.nodes.clone();
    let (template, _) = pin_asset_template(&nodes, &overlay.pin.asset).expect("asset");
    let mut row = template.clone();
    for (key, value) in &mut row {
        if key == "id" {
            *value = Some(local_node_id(&overlay.overlay_id));
        }
    }
    nodes.push(row);
    let err = join_bundle(&nodes, &bundle.edges, &groups, &overlay, &robot_id)
        .expect_err("duplicate local id");
    assert!(err.contains("already contains"), "{err}");
}

#[test]
fn pin_commit_equals_claim_line_only_on_matching_derivation_claim() {
    let mut bundle = search_bundle();
    bundle
        .conflicts
        .retain(|row| column(row, "conflict_id") != Some("menagerie-upstream-commit"));
    // The committed README no longer supplies this conflict. Add two
    // synthetic derivation citations to exercise claim matching without
    // reintroducing the Overview link as an upstream claim.
    for (step, sha) in [
        (1, "608122e9ac330a753735f2e18aee73338e9ac407"),
        (2, "aec17bbc256d1a7342d53aaa4950595d4c30b40d"),
    ] {
        let mut row = bundle.conflicts[0].clone();
        for (key, value) in &mut row {
            *value = match key.as_str() {
                "conflict_id" => Some("menagerie-upstream-commit".to_owned()),
                "subject" => Some(
                    "upstream commit of mujoco_menagerie robotstudio_so101 MJCF".to_owned(),
                ),
                "status" => Some("unresolved".to_owned()),
                "claim_value" => Some(format!("{sha} (MJCF derivation step {step})")),
                "claim_source_url" => Some("https://github.com/google-deepmind/mujoco_menagerie/blob/3abca2e302625cec9429c49806121ea2855cef81/robotstudio_so101/README.md".to_owned()),
                "claim_evidence_kind" => Some("stated_in_prose".to_owned()),
                "resolution_rule" | "resolved_value" | "resolved_source_url" => None,
                _ => value.clone(),
            };
        }
        bundle.conflicts.push(row);
    }

    let source_url = "https://github.com/google-deepmind/mujoco_menagerie/blob/3abca2e302625cec9429c49806121ea2855cef81/robotstudio_so101/README.md";
    let claim_one = "608122e9ac330a753735f2e18aee73338e9ac407 (MJCF derivation step 1)";
    let claim_two = "aec17bbc256d1a7342d53aaa4950595d4c30b40d (MJCF derivation step 2)";
    let annotated = |claim: &str| {
        format!(
            "    claim: {claim}\n      source_url: {source_url}\n      the pin commit equals this claim; the conflict stays unresolved\n"
        )
    };

    let mut overlay = fixture_overlay();
    overlay.pin.commit = "608122e9ac330a753735f2e18aee73338e9ac407".to_owned();
    let out = run_preflight_on_joined(&bundle, &overlay);
    assert_eq!(
        out.matches("the pin commit equals this claim").count(),
        1,
        "{out}"
    );
    assert!(out.contains(&annotated(claim_one)), "{out}");
    assert!(!out.contains(&annotated(claim_two)), "{out}");

    overlay.pin.commit = "aec17bbc256d1a7342d53aaa4950595d4c30b40d".to_owned();
    let out2 = run_preflight_on_joined(&bundle, &overlay);
    assert_eq!(
        out2.matches("the pin commit equals this claim").count(),
        1,
        "{out2}"
    );
    assert!(out2.contains(&annotated(claim_two)), "{out2}");
    assert!(!out2.contains(&annotated(claim_one)), "{out2}");
    assert!(!out2.contains("Overview link"), "{out2}");
}

#[test]
fn so101_pinned_bundle_matches_committed_golden_output() {
    let pinned_dir = format!(
        "{}/fixtures/bundles/so101-pinned",
        env!("CARGO_MANIFEST_DIR")
    );
    let overlay_path = format!(
        "{}/fixtures/overlays/so101-mjcf-pin.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/preflight-expected-pinned.txt"
    ));
    let out = preflight_bundle(&pinned_dir, &overlay_path).expect("pinned preflight");
    assert_eq!(out, expected);
    assert!(!out.contains("1006labs/so101-table-clean-mujoco"), "{out}");
}

#[test]
fn unknown_pin_asset_is_refused() {
    let bundle = search_bundle();
    let mut overlay = fixture_overlay();
    overlay.pin.asset = "missing-sim-asset".to_owned();
    let intents = compile_intents().expect("intents");
    let robot_id = pinned_robot_id(&intents).expect("robot");
    let groups = conflict_groups(&bundle.conflicts).expect("groups");
    let err = join_bundle(&bundle.nodes, &bundle.edges, &groups, &overlay, &robot_id)
        .expect_err("bad asset");
    assert!(err.contains("SimulationAsset"), "{err}");
}

#[test]
fn non_asset_or_dataset_kind_as_pin_is_refused() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let base = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-dataset-revision.json"
    ));
    for asset in ["DozenDucc/smolvla3", "SO-101"] {
        let raw = base.replace(
            "\"asset\": \"youliangtan/so101-table-cleanup\"",
            &format!("\"asset\": \"{asset}\""),
        );
        let tmp = std::env::temp_dir().join(format!(
            "priora-overlay-kind-{}-{}",
            asset.replace('/', "-"),
            std::process::id()
        ));
        std::fs::write(&tmp, raw).expect("temp overlay");
        let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("bad kind");
        assert!(err.contains("SimulationAsset or Dataset"), "{err}");
        let _ = std::fs::remove_file(&tmp);
    }
    let linked_two = base
        .replace(
            "\"asset\": \"youliangtan/so101-table-cleanup\"",
            "\"asset\": \"arash2060/so101-generalist-pretrain-v1\"",
        )
        .replace(
            "f9b5e3f004d4dceee8bc8efbaf55cd013e46b707",
            "d9fd943b692b8c10ad07017377f65162a9d3d661",
        )
        .replace(
            "youliangtan/so101-table-cleanup/blob/f9b5e3f004d4dceee8bc8efbaf55cd013e46b707",
            "arash2060/so101-generalist-pretrain-v1/blob/d9fd943b692b8c10ad07017377f65162a9d3d661",
        );
    let tmp = std::env::temp_dir().join(format!("priora-overlay-ds2-{}", std::process::id()));
    std::fs::write(&tmp, linked_two).expect("temp overlay");
    let out = preflight_bundle(&dir, tmp.to_str().unwrap()).expect("arash dataset pin");
    assert!(out.contains(
        "pins arash2060/so101-generalist-pretrain-v1 at d9fd943b692b8c10ad07017377f65162a9d3d661"
    ));
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn dataset_revision_golden_matches_committed_expected_output() {
    let bytes = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-dataset-revision.json"
    ));
    assert!(bytes.ends_with(b"}\n"), "single trailing newline");
    let _no_net = crate::live::install_fetch_hook(|url| {
        panic!("preflight must not call live fetch for {url}")
    });
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let overlay = format!(
        "{}/fixtures/overlays/so101-dataset-revision.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/preflight-dataset-expected.txt"
    ));
    let out = preflight_bundle(&dir, &overlay).expect("dataset preflight");
    assert_eq!(out, expected);
    assert_eq!(preflight_bundle(&dir, &overlay).expect("again"), expected);
    assert!(
        !out.contains("derived_from: local:"),
        "must not invent derived_from edge to local overlay"
    );
}

#[test]
fn unlinked_disputed_dataset_pin_reports_conflict_without_inventing_uses_edge() {
    use crate::parquet::{read_table, write_table, Table};

    let src_dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let bundle_dir = std::env::temp_dir().join(format!(
        "priora-bundle-disputed-dataset-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&bundle_dir);
    std::fs::create_dir_all(&bundle_dir).expect("temp bundle dir");
    for name in ["manifest.json", "nodes.parquet", "edges.parquet"] {
        std::fs::copy(format!("{src_dir}/{name}"), bundle_dir.join(name))
            .expect("copy bundle file");
    }
    // Make dataset-robot-type an unresolved conflict between two declared structured fields.
    let mut conflicts = read_table(&format!("{src_dir}/conflicts.parquet")).expect("conflicts");
    for row in &mut conflicts {
        if column(row, "conflict_id") == Some("dataset-robot-type") {
            for (key, value) in row.iter_mut() {
                match key.as_str() {
                    "status" => *value = Some("unresolved".to_owned()),
                    "claim_evidence_kind" => *value = Some("declared_structured_field".to_owned()),
                    "resolution_rule" | "resolved_value" | "resolved_source_url" => *value = None,
                    _ => {}
                }
            }
        }
    }
    write_table(
        bundle_dir.join("conflicts.parquet").to_str().unwrap(),
        &Table::from_rows(&conflicts),
    )
    .expect("write conflicts");

    let raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-dataset-revision.json"
    ))
    .replace(
        "so101-dataset-revision-example",
        "so101-disputed-dataset-example",
    )
    .replace(
        "\"asset\": \"youliangtan/so101-table-cleanup\"",
        "\"asset\": \"lerobot/svla_so101_pickplace\"",
    )
    .replace(
        "f9b5e3f004d4dceee8bc8efbaf55cd013e46b707",
        "f641879e22172be7e8161d5e6c1503c2d2feb657",
    )
    .replace(
        "youliangtan/so101-table-cleanup",
        "lerobot/svla_so101_pickplace",
    );
    let tmp = std::env::temp_dir().join(format!("priora-overlay-disputed-{}", std::process::id()));
    std::fs::write(&tmp, raw).expect("temp overlay");
    let out = preflight_bundle(bundle_dir.to_str().unwrap(), tmp.to_str().unwrap())
        .expect("disputed dataset pin");
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_dir_all(&bundle_dir);
    assert!(
        !out.contains("  uses lerobot/svla_so101_pickplace "),
        "must not invent a uses edge for the disputed svla dataset:\n{out}"
    );
    let (_, conflicts) = out
        .split_once("Unresolved public conflicts on affected assets:\n")
        .expect("affected conflicts section");
    let (affected, other) = conflicts
        .split_once("Other unresolved public conflicts")
        .expect("other conflicts section");
    assert!(affected.contains("[dataset-robot-type]"), "{out}");
    assert!(
        affected.contains("so100_follower (meta/info.json declares robot_type so100_follower)"),
        "{out}"
    );
    assert!(other.contains(": none\n"), "{out}");
}

#[test]
fn unlinked_undisputed_dataset_pin_is_refused() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-dataset-revision.json"
    ))
    .replace(
        "\"asset\": \"youliangtan/so101-table-cleanup\"",
        "\"asset\": \"armnet/armnetbench_v01_lerobot_so101\"",
    );
    let tmp = std::env::temp_dir().join(format!("priora-overlay-unlinked-{}", std::process::id()));
    std::fs::write(&tmp, raw).expect("temp overlay");
    let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("unlinked dataset");
    let _ = std::fs::remove_file(&tmp);
    assert!(err.contains("uses"), "{err}");
}

fn production_src_rs_files() -> BTreeSet<String> {
    use std::path::Path;
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = BTreeSet::new();
    fn walk(dir: &Path, base: &Path, out: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("read src directory '{}': {error}", dir.display()))
        {
            let path = entry.expect("src entry").path();
            if path.is_dir() {
                walk(&path, base, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                let relative = path
                    .strip_prefix(base)
                    .unwrap_or_else(|error| {
                        panic!("path '{}' is not under src: {error}", path.display())
                    })
                    .to_string_lossy()
                    .into_owned();
                out.insert(relative);
            }
        }
    }
    walk(&src_dir, &src_dir, &mut files);
    files
}

#[test]
fn offline_production_modules_cover_all_non_live_src_files() {
    let scanned: BTreeSet<&str> = OFFLINE_PRODUCTION_SOURCES
        .iter()
        .map(|(name, _)| *name)
        .collect();
    let excluded = [
        "live.rs",
        "scheduled_fetch.rs",
        "http_bundle.rs",
        "published.rs",
        "helper_tests.rs",
        "bundle_tests.rs",
        "preflight_tests.rs",
        "conditions_tests.rs",
        "runtime_tests.rs",
        "evaluations/tests.rs",
    ];
    for relative in production_src_rs_files() {
        if excluded.contains(&relative.as_str())
            || relative.starts_with("tests/")
            || relative.starts_with("tests\\")
        {
            continue;
        }
        assert!(
            scanned.contains(relative.as_str()),
            "OFFLINE_PRODUCTION_SOURCES must include src/{relative}"
        );
    }
    for (module, source) in OFFLINE_PRODUCTION_SOURCES {
        if matches!(
            *module,
            "preflight.rs"
                | "ask.rs"
                | "ask_search.rs"
                | "bundle.rs"
                | "compare.rs"
                | "conditions.rs"
                | "runtime.rs"
        ) {
            let prod = production_rust(source);
            assert!(
                !prod.contains("crate::live") && !prod.contains("fetch_text"),
                "preflight path module {module} must not call live fetch"
            );
        }
    }
}

#[test]
fn commit_must_be_40_lowercase_hex_characters() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let base = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-mjcf-pin.json"
    ));
    for (commit, needle) in [
        ("608122e9ac330a753735f2e18aee73338e9ac40", "40 lowercase"),
        ("608122E9AC330A753735F2E18AEE73338E9AC407", "40 lowercase"),
    ] {
        let raw = base.replace("608122e9ac330a753735f2e18aee73338e9ac407", commit);
        let tmp = std::env::temp_dir().join(format!("priora-overlay-commit-{commit}"));
        std::fs::write(&tmp, raw).expect("temp");
        let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("bad commit");
        assert!(err.contains(needle), "{err}");
        let _ = std::fs::remove_file(&tmp);
    }
}

#[test]
fn overlay_id_charset_is_enforced() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let base = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-mjcf-pin.json"
    ));
    for (overlay_id, needle) in [
        ("\"overlay_id\": \"\"", "overlay_id"),
        ("\"overlay_id\": \"bad/id\"", "overlay_id"),
    ] {
        let raw = base.replace("\"overlay_id\": \"so101-mjcf-pin-example\"", overlay_id);
        let tmp = std::env::temp_dir().join(format!("priora-overlay-id-{needle}"));
        std::fs::write(&tmp, raw).expect("temp");
        let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("bad id");
        assert!(err.contains(needle), "{err}");
        let _ = std::fs::remove_file(&tmp);
    }
}

#[test]
fn non_https_pin_source_url_is_refused() {
    let dir = format!(
        "{}/fixtures/bundles/so101-search",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/so101-mjcf-pin.json"
    ))
    .replace("https://github.com", "http://github.com");
    let tmp = std::env::temp_dir().join(format!("priora-overlay-http-{}", std::process::id()));
    std::fs::write(&tmp, raw).expect("temp");
    let err = preflight_bundle(&dir, tmp.to_str().unwrap()).expect_err("http source");
    assert!(err.contains("https://"), "{err}");
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn missing_bundle_directory_is_refused() {
    let overlay = format!(
        "{}/fixtures/overlays/so101-mjcf-pin.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let err = preflight_bundle("/no/such/bundle-dir", &overlay).expect_err("missing bundle");
    assert!(err.contains("manifest"), "{err}");
}
