use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const EPICS_HEADING: &str = "## Next Vertical-Slice Epics";
const USER_SCENARIO_LABEL: &str = "User scenario:";
const DONE_WHEN_LABEL: &str = "Done when:";
const PREFIX_ROADMAP: &str = include_str!("fixtures/roadmap-before-guard-strengthening.md");
const PRE_EPIC_R_REWRITE_ROADMAP: &str = include_str!("fixtures/roadmap-before-epic-r-rewrite.md");

const D1: &str = "Thin vertical child of Epic D, starting after `#46`. A documented CLI command exports a self-contained static bundle directory (versioned manifest plus `nodes.parquet`, `edges.parquet`, and `conflicts.parquet`). A documented CLI query command loads that static bundle and runs committed Ontographia Intent JSON in-process on Relate. Which public datasets, simulation assets, and derived models are linked to SO-101, and which fetched sources remain unlinked due to unresolved conflicts? Multi-snapshot comparison and scheduled GitHub Actions workflows stay in the second child of Epic D.";
const D2: &str = "Thin vertical child of Epic D, building on the static bundle CLI query slice. A documented scheduled-refresh entrypoint emits a new versioned static bundle. A documented CLI command compares two static bundles client-side and reports added links, revision changes, and persistent unresolved conflicts.";
const F: &str = "A static web application loads a published static metadata bundle directly from static hosting, with zero server-side compute. Queries execute in the browser using Relate WASM from the same committed Ontographia Intent definitions. Given SO-101, the browser UI renders the linked simulation assets, datasets, derived models, each link's asserting source URL, and unresolved conflicts. Deterministic automated checks verify that the browser client returns the same sets as the CLI `ask` command on the same static bundle.";

fn contains_any(text: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|keyword| text.contains(keyword))
}

fn is_epics_heading(line: &str) -> bool {
    match line.strip_prefix(EPICS_HEADING) {
        Some("") => true,
        Some(suffix) => suffix
            .chars()
            .next()
            .is_some_and(|character| character.is_whitespace()),
        None => false,
    }
}

fn numbered_item(line: &str) -> Option<&str> {
    let (number, rest) = line.split_once('.')?;
    if number.is_empty() || !number.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }

    let rest = rest.trim_start();
    (!rest.is_empty()).then_some(rest)
}

fn new_epic(item: &str) -> (String, String) {
    let title = item
        .strip_prefix("**")
        .and_then(|rest| rest.split_once("**"))
        .map(|(title, _)| title)
        .unwrap_or(item);
    let name = title.split(" — ").next().unwrap_or(title).trim();

    (name.to_owned(), item.to_owned())
}

fn load_epics(path: &Path) -> Result<Vec<(String, String)>, String> {
    let roadmap = fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    load_epics_from_str(&roadmap)
}

fn load_epics_from_str(roadmap: &str) -> Result<Vec<(String, String)>, String> {
    let mut found_heading = false;
    let mut in_epics = false;
    let mut epics = Vec::new();
    let mut current: Option<(String, String)> = None;

    for raw_line in roadmap.lines() {
        let line = raw_line.trim();

        if !in_epics {
            if is_epics_heading(line) {
                found_heading = true;
                in_epics = true;
            }
            continue;
        }

        if line.starts_with("## ") {
            break;
        }

        if let Some(item) = numbered_item(line) {
            if let Some(epic) = current.take() {
                epics.push(epic);
            }
            current = Some(new_epic(item));
        } else if let Some((_, text)) = current.as_mut() {
            if !line.is_empty() {
                text.push(' ');
                text.push_str(line);
            }
        }
    }

    if !found_heading {
        return Err(format!("missing `{EPICS_HEADING}` heading"));
    }

    if let Some(epic) = current {
        epics.push(epic);
    }

    if epics.is_empty() {
        return Err(format!("no numbered items under `{EPICS_HEADING}`"));
    }

    Ok(epics)
}

fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    haystack
        .to_ascii_lowercase()
        .find(&needle.to_ascii_lowercase())
}

fn field_after<'a>(text: &'a str, label: &str) -> Option<&'a str> {
    let start = find_ci(text, label)? + label.len();
    let rest = text[start..].trim_start();
    let end = [USER_SCENARIO_LABEL, DONE_WHEN_LABEL]
        .into_iter()
        .filter(|other| !other.eq_ignore_ascii_case(label))
        .filter_map(|other| find_ci(rest, other))
        .min()
        .unwrap_or(rest.len());
    let value = rest[..end].trim();
    (!value.is_empty()).then_some(value)
}

fn title_span(text: &str) -> &str {
    text.strip_prefix("**")
        .and_then(|rest| rest.split_once("**"))
        .map(|(title, _)| title)
        .unwrap_or(text)
}

fn title_release_version(text: &str) -> Option<&str> {
    let title = title_span(text);
    let bytes = title.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'v' {
            let start = index;
            index += 1;
            let mut parts = 0;
            while parts < 3 {
                let part_start = index;
                while index < bytes.len() && bytes[index].is_ascii_digit() {
                    index += 1;
                }
                if index == part_start {
                    break;
                }
                parts += 1;
                if parts == 3 {
                    return Some(&title[start..index]);
                }
                if index < bytes.len() && bytes[index] == b'.' {
                    index += 1;
                } else {
                    break;
                }
            }
        } else {
            index += 1;
        }
    }
    None
}

fn release_violations(epics: &[(String, String)]) -> Vec<String> {
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut violations = Vec::new();
    for (name, text) in epics {
        match title_release_version(text) {
            None => violations.push(format!("{name} has no release version")),
            Some(version) => {
                if let Some(other) = seen.get(version) {
                    violations.push(format!(
                        "{name} shares release version {version} with {other}"
                    ));
                } else {
                    seen.insert(version.to_owned(), name.clone());
                }
            }
        }
    }
    violations
}

fn names_the_user(scenario: &str) -> bool {
    let lower = scenario.to_ascii_lowercase();
    lower.contains("installed user") || lower.contains("a user") || lower.contains("the user")
}

fn contains_priora_command(scenario: &str) -> bool {
    let mut rest = scenario;
    while let Some(open) = rest.find('`') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('`') else {
            break;
        };
        let code = rest[..close].trim();
        if code == "priora" || code.starts_with("priora ") {
            return true;
        }
        rest = &rest[close + 1..];
    }
    false
}

fn user_scenario_violations(name: &str, text: &str) -> Vec<String> {
    let mut violations = Vec::new();
    let Some(scenario) = field_after(text, USER_SCENARIO_LABEL) else {
        violations.push(format!(
            "e: {name} has no {USER_SCENARIO_LABEL} field naming the user and the runnable steps"
        ));
        return violations;
    };
    if !names_the_user(scenario) {
        violations.push(format!(
            "e: {name} {USER_SCENARIO_LABEL} does not name who the user is"
        ));
    }
    if !contains_priora_command(scenario) {
        violations.push(format!(
            "e: {name} {USER_SCENARIO_LABEL} does not name a runnable `priora` command"
        ));
    }
    violations
}

fn epic_q_violations(name: &str, text: &str) -> Vec<String> {
    if name != "Epic Q" {
        return Vec::new();
    }
    let scenario = field_after(text, USER_SCENARIO_LABEL).unwrap_or(text);
    let lower = scenario.to_ascii_lowercase();
    let mut violations = Vec::new();
    if lower.contains("user collects and publishes") {
        violations.push(
            "e: Epic Q makes the user collect and publish instead of fetching a published snapshot"
                .to_owned(),
        );
    }
    let fetches = lower.contains("fetch");
    let published_snapshot = lower.contains("published snapshot");
    let query = contains_command(scenario, "priora query");
    let preflight = contains_command(scenario, "priora preflight");
    if !fetches || !published_snapshot || !query || !preflight {
        violations.push(
            "e: Epic Q user scenario must fetch a published snapshot and run `priora query` and `priora preflight`"
                .to_owned(),
        );
    }
    violations
}

fn contains_command(text: &str, command: &str) -> bool {
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('`') else {
            break;
        };
        if rest[..close].trim() == command {
            return true;
        }
        rest = &rest[close + 1..];
    }
    false
}

fn epic_r_violations(name: &str, text: &str) -> Vec<String> {
    if name != "Epic R" {
        return Vec::new();
    }
    let mut violations = Vec::new();
    let done_when = field_after(text, DONE_WHEN_LABEL).unwrap_or_default();
    let done_lower = done_when.to_ascii_lowercase();
    for (needle, what) in [
        ("deterministic rule", "a committed deterministic rule"),
        ("unconfirmed", "the unconfirmed tag for undecidable pages"),
        ("never guessed", "that an undecidable page is never guessed"),
        ("source url", "a source URL on every tag"),
    ] {
        if !done_lower.contains(needle) {
            violations.push(format!(
                "e: Epic R {DONE_WHEN_LABEL} must state {what} (missing `{needle}`)"
            ));
        }
    }
    let text_lower = text.to_ascii_lowercase();
    for (needle, what) in [
        ("app layer", "the separate app layer"),
        ("out of scope", "that the app layer is out of scope"),
    ] {
        if !text_lower.contains(needle) {
            violations.push(format!(
                "e: Epic R must state the boundary with {what} (missing `{needle}`)"
            ));
        }
    }
    violations
}

fn slice_violations(name: &str, text: &str) -> Vec<String> {
    const COLLECTION: &[&str] = &["collect", "fetch", "ingest", "ontology", "schedule"];
    const STATIC: &[&str] = &[
        "static parquet",
        "static bundle",
        "static file",
        "static public bundle",
        "manifest",
        "publish",
    ];
    const CLIENT: &[&str] = &[
        "relate",
        "ontographia",
        "intent",
        "client-side",
        "query",
        "join",
    ];
    const ANSWER: &[&str] = &["report", "answer", "deterministic", "check", "visible"];
    const CAPABILITIES: &[&str] = &[
        "trend",
        "compare",
        "between two",
        "revision change",
        "simulation evaluation",
        "real-hardware validation",
        "local-only",
        "preflight",
        "seed",
    ];
    const CLIENT_QUALIFIERS: &[&str] = &["cli", "client-side", "relate in-process"];
    const DEFERRALS: &[&str] = &[
        "stay in the second child",
        "stay in the next child",
        "stay in the later child",
        "building on the static bundle cli query slice",
    ];

    let lower = text.to_lowercase();
    let mut violations = Vec::new();

    let layers = [COLLECTION, STATIC, CLIENT, ANSWER]
        .into_iter()
        .filter(|keywords| contains_any(&lower, keywords))
        .count();
    if layers < 3 {
        violations.push(format!(
            "a: {name} covers only {layers} of the 4 vertical-slice layers; at least 3 are required"
        ));
    }

    if !contains_any(&lower, CAPABILITIES) {
        violations.push(format!(
            "b: {name} has no required next-slice capability keyword"
        ));
    }

    let cli_parity = lower.contains("same") && lower.contains("as the cli `ask` command");
    let unqualified_browser = (lower.contains("browser") || lower.contains("web"))
        && !contains_any(&lower, CLIENT_QUALIFIERS);
    if cli_parity || unqualified_browser {
        violations.push(format!(
            "c: {name} uses prohibited CLI parity wording or an unqualified browser/web slice"
        ));
    }

    if contains_any(&lower, DEFERRALS) {
        violations.push(format!(
            "d: {name} defers required scope to a later child or builds on an earlier slice"
        ));
    }

    violations
}

fn epic_violations(name: &str, text: &str) -> Vec<String> {
    let mut violations = slice_violations(name, text);
    violations.extend(user_scenario_violations(name, text));
    violations.extend(epic_q_violations(name, text));
    violations.extend(epic_r_violations(name, text));
    violations
}

fn roadmap_violations(epics: &[(String, String)]) -> Vec<String> {
    let mut violations = release_violations(epics);
    violations.extend(
        epics
            .iter()
            .flat_map(|(name, text)| epic_violations(name, text)),
    );
    violations
}

fn six_epic_roadmap(bodies: [&str; 6]) -> String {
    let names = ["Epic N", "Epic O", "Epic P", "Epic Q", "Epic M", "Epic R"];
    let versions = [
        "v0.1.8", "v0.1.9", "v0.1.10", "v0.1.11", "v0.1.12", "v0.1.13",
    ];
    let mut out = String::from("# Roadmap\n\n## Next Vertical-Slice Epics\n\n");
    for (index, ((name, version), body)) in names.iter().zip(versions).zip(bodies).enumerate() {
        out.push_str(&format!(
            "{}. **{name} — sample title ({version})**: {body}\n",
            index + 1
        ));
    }
    out
}

const VALID_BODY: &str = "User scenario: An installed user fetches a published snapshot and runs `priora query` and `priora preflight` to get a deterministic report they can compare. Done when: the path is golden-tested.";

const R_BODY_COMPLETE: &str = "User scenario: An installed user runs `priora query` and gets rows with an environment tag and its source URL. Done when: a committed deterministic rule table tags each page, anything undecidable is unconfirmed and never guessed, and every tag carries its source URL. Boundary: the ranked report belongs to a separate app layer that is out of scope for priora releases.";
const R_BODY_WITHOUT_RULE: &str = "User scenario: An installed user runs `priora query` and gets rows with an environment tag and its source URL. Done when: tags are golden-tested, anything undecidable is unconfirmed and never guessed, and every tag carries its source URL. Boundary: the ranked report belongs to a separate app layer that is out of scope for priora releases.";
const R_BODY_WITHOUT_UNCONFIRMED: &str = "User scenario: An installed user runs `priora query` and gets rows with an environment tag and its source URL. Done when: a committed deterministic rule table tags each page, anything undecidable is never guessed, and every tag carries its source URL. Boundary: the ranked report belongs to a separate app layer that is out of scope for priora releases.";
const R_BODY_WITHOUT_NEVER_GUESSED: &str = "User scenario: An installed user runs `priora query` and gets rows with an environment tag and its source URL. Done when: a committed deterministic rule table tags each page, anything undecidable is unconfirmed, and every tag carries its source URL. Boundary: the ranked report belongs to a separate app layer that is out of scope for priora releases.";
const R_BODY_WITHOUT_SOURCE_URL: &str = "User scenario: An installed user runs `priora query` and gets rows with an environment tag. Done when: a committed deterministic rule table tags each page and anything undecidable is unconfirmed and never guessed. Boundary: the ranked report belongs to a separate app layer that is out of scope for priora releases.";
const R_BODY_WITHOUT_BOUNDARY: &str = "User scenario: An installed user runs `priora query` and gets rows with an environment tag and its source URL. Done when: a committed deterministic rule table tags each page, anything undecidable is unconfirmed and never guessed, and every tag carries its source URL.";
const R_BODY_WITH_APP_LAYER_IN_SCOPE: &str = "User scenario: An installed user runs `priora query` and gets rows with an environment tag and its source URL. Done when: a committed deterministic rule table tags each page, anything undecidable is unconfirmed and never guessed, and every tag carries its source URL. Boundary: the ranked report belongs to a separate app layer.";

#[test]
fn roadmap_has_exactly_six_violation_free_epics() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/roadmap.md");
    let epics = load_epics(&path).expect("roadmap epics should load");
    let names: Vec<&str> = epics.iter().map(|(name, _)| name.as_str()).collect();

    assert_eq!(epics.len(), 6, "roadmap should contain exactly six epics");
    assert_eq!(
        names,
        ["Epic N", "Epic O", "Epic P", "Epic Q", "Epic M", "Epic R"]
    );

    let failures = roadmap_violations(&epics);
    assert!(
        failures.is_empty(),
        "roadmap epic rule failures: {failures:#?}"
    );
}

#[test]
fn prefix_roadmap_fails_the_strengthened_guard() {
    let epics = load_epics_from_str(PREFIX_ROADMAP).expect("prefix roadmap should parse");
    let failures = roadmap_violations(&epics);
    assert!(
        failures.iter().any(|failure| failure.contains("Epic Q")
            && failure.contains("collect and publish")),
        "prefix Epic Q should be rejected for making the user collect and publish, got {failures:?}"
    );
    assert!(
        failures
            .iter()
            .any(|failure| failure.contains("no User scenario:")),
        "prefix roadmap should be rejected for missing User scenario fields, got {failures:?}"
    );
}

#[test]
fn missing_or_shared_release_versions_are_rejected() {
    let missing = six_epic_roadmap([
        VALID_BODY,
        VALID_BODY,
        VALID_BODY,
        VALID_BODY,
        "User scenario: An installed user runs `priora query`. Done when: tested.",
        VALID_BODY,
    ]);
    let missing = missing.replace(" (v0.1.12)", "");
    let epics = load_epics_from_str(&missing).expect("fixture should parse");
    let failures = release_violations(&epics);
    assert!(
        failures
            .iter()
            .any(|failure| failure.contains("Epic M") && failure.contains("no release version")),
        "a missing release version should fail, got {failures:?}"
    );

    let shared = six_epic_roadmap([VALID_BODY; 6]);
    let shared = shared.replace("v0.1.12", "v0.1.8");
    let epics = load_epics_from_str(&shared).expect("fixture should parse");
    let failures = release_violations(&epics);
    assert!(
        failures.iter().any(|failure| failure.contains("Epic M")
            && failure.contains("shares release version v0.1.8")
            && failure.contains("Epic N")),
        "a shared release version should fail, got {failures:?}"
    );
}

#[test]
fn keyword_only_text_without_a_user_scenario_field_is_rejected() {
    let body =
        "collect, publish, query, report, compare. A deterministic preflight check is visible.";
    let violations = user_scenario_violations("Epic X", body);
    assert!(
        violations
            .iter()
            .any(|violation| violation.contains("no User scenario:")),
        "keyword-only text should fail, got {violations:?}"
    );
    assert!(
        slice_violations("Epic X", body).is_empty(),
        "this fixture should still pass the older keyword-only slice checks, got {:?}",
        slice_violations("Epic X", body)
    );
}

#[test]
fn user_scenario_must_name_the_user_and_a_command() {
    let no_user = "User scenario: run `priora query` on a published snapshot and print a report. Done when: tested.";
    let violations = user_scenario_violations("Epic X", no_user);
    assert!(
        violations
            .iter()
            .any(|violation| violation.contains("does not name who the user is")),
        "a scenario without a user should fail, got {violations:?}"
    );

    let no_command =
        "User scenario: An installed user looks at the published snapshot. Done when: tested.";
    let violations = user_scenario_violations("Epic X", no_command);
    assert!(
        violations
            .iter()
            .any(|violation| violation.contains("does not name a runnable")),
        "a scenario without a command should fail, got {violations:?}"
    );
}

#[test]
fn rejected_drafts_are_flagged_by_the_expected_rules() {
    for (name, draft, expected_rule) in [("D1", D1, "d:"), ("D2", D2, "d:"), ("F", F, "c:")] {
        let violations = slice_violations(name, draft);
        assert!(
            !violations.is_empty(),
            "{name} should have at least one violation"
        );
        assert!(
            violations
                .iter()
                .any(|violation| violation.starts_with(expected_rule)),
            "{name} should trigger rule {expected_rule}, got {violations:?}"
        );
    }
}

#[test]
fn epic_r_done_when_missing_a_classification_requirement_is_rejected() {
    let complete = epic_r_violations("Epic R", R_BODY_COMPLETE);
    assert!(
        complete.is_empty(),
        "a complete Epic R should pass, got {complete:?}"
    );

    for (body, missing) in [
        (R_BODY_WITHOUT_RULE, "deterministic rule"),
        (R_BODY_WITHOUT_UNCONFIRMED, "unconfirmed"),
        (R_BODY_WITHOUT_NEVER_GUESSED, "never guessed"),
        (R_BODY_WITHOUT_SOURCE_URL, "source url"),
    ] {
        let violations = epic_r_violations("Epic R", body);
        assert_eq!(
            violations.len(),
            1,
            "only `{missing}` should be reported, got {violations:?}"
        );
        assert!(
            violations[0].contains(&format!("`{missing}`")),
            "a done-when without `{missing}` should fail on it, got {violations:?}"
        );
        assert!(
            epic_r_violations("Epic M", body).is_empty(),
            "the classification rule must apply only to Epic R"
        );
    }
}

#[test]
fn epic_r_without_the_app_layer_boundary_is_rejected() {
    let missing = epic_r_violations("Epic R", R_BODY_WITHOUT_BOUNDARY);
    for needle in ["app layer", "out of scope"] {
        assert!(
            missing
                .iter()
                .any(|violation| violation.contains(&format!("`{needle}`"))),
            "an Epic R without `{needle}` should fail, got {missing:?}"
        );
    }

    let in_scope = epic_r_violations("Epic R", R_BODY_WITH_APP_LAYER_IN_SCOPE);
    assert_eq!(in_scope.len(), 1, "got {in_scope:?}");
    assert!(
        in_scope[0].contains("`out of scope`"),
        "naming the app layer without excluding it should fail, got {in_scope:?}"
    );
}

#[test]
fn roadmap_before_the_epic_r_rewrite_fails_the_epic_r_guard() {
    let epics = load_epics_from_str(PRE_EPIC_R_REWRITE_ROADMAP).expect("old roadmap should parse");
    let epic_r = epics
        .iter()
        .find(|(name, _)| name == "Epic R")
        .expect("old roadmap should contain Epic R");
    let failures = epic_r_violations(&epic_r.0, &epic_r.1);
    for needle in ["`deterministic rule`", "`app layer`", "`out of scope`"] {
        assert!(
            failures.iter().any(|failure| failure.contains(needle)),
            "the old Epic R should fail on {needle}, got {failures:?}"
        );
    }
}

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(label: &str, contents: &str) -> Self {
        let path = unique_temp_path(label);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("unique temporary file should be created");
        file.write_all(contents.as_bytes())
            .expect("temporary roadmap should be written");
        Self { path }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn unique_temp_path(label: &str) -> PathBuf {
    let sequence = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after the Unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "priora-roadmap-guard-{}-{timestamp}-{sequence}-{label}.md",
        std::process::id()
    ))
}

#[test]
fn missing_path_returns_an_error() {
    let path = unique_temp_path("missing");
    assert!(!path.exists(), "temporary test path should not exist");
    assert!(load_epics(&path).is_err());
}

#[test]
fn roadmap_without_the_epics_heading_returns_an_error() {
    let temp = TempFile::new(
        "no-heading",
        "# Roadmap\n\n## Other work\n\n1. **Epic X**: an unrelated item.\n",
    );
    assert!(load_epics(&temp.path).is_err());
}

#[test]
fn epics_heading_without_numbered_items_returns_an_error() {
    let temp = TempFile::new(
        "no-items",
        "# Roadmap\n\n## Next Vertical-Slice Epics (After `#46`)\n\nNo epics yet.\n\n## Later Collection Scope\n\n1. **Epic X**: outside the section.\n",
    );
    assert!(load_epics(&temp.path).is_err());
}
