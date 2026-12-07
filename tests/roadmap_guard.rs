use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const EPICS_HEADING: &str = "## Next Vertical-Slice Epics";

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

#[test]
fn roadmap_has_exactly_five_violation_free_epics() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/roadmap.md");
    let epics = load_epics(&path).expect("roadmap epics should load");
    let names: Vec<&str> = epics.iter().map(|(name, _)| name.as_str()).collect();

    assert_eq!(epics.len(), 5, "roadmap should contain exactly five epics");
    assert_eq!(names, ["Epic N", "Epic O", "Epic P", "Epic Q", "Epic M"]);

    let failures: Vec<String> = epics
        .iter()
        .flat_map(|(name, text)| slice_violations(name, text))
        .collect();
    assert!(
        failures.is_empty(),
        "roadmap epic rule failures: {failures:#?}"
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
