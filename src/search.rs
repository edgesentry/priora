use std::fs;

use crate::ask_search::ask_search_parquet_dir;
use crate::embedded::{guard_output_not_committed_fixtures, SEARCH_SO101_JSON};
use crate::github_readme::parse_github_readme;
use crate::json::{obj, string_value, text, Json, Parser};
use crate::live::{
    fetch_text, pinned_pins, pins_manifest, response_sha, utc_now_iso, write_pin, TempDirGuard,
    PINNED_REPOSITORY_IDS,
};
use crate::parquet::{conflicts_table, edges_table, nodes_table, write_table};
use crate::rebuild::rebuild_document;
use crate::robot_profile::any_robot_named_in_text;
use crate::skipped::{dataset_skip, repository_skip, write_skipped_table, SkippedCandidate};

// ---- live-search: the named committed public search widening the slice ----
//
// `live-search` fetches metadata only, live and unauthenticated, per the one
// committed search definition under `searches/`: the six pinned sources
// `live` already fetches, widened by the search's Hugging Face datasets and
// GitHub repositories — capped, public, never gated, deduplicated against
// the pinned six. The fetched bytes land in a temp pins directory with a
// generated manifest in the committed manifest's shape, the existing rebuild
// rules decide every edge and conflict from them, the three Parquet tables
// go to OUT_DIR with an optional fixed-reason skipped.parquet sidecar, and
// the answer prints exactly the way `ask-search` does on the recorded tables.
// Never a video, a data shard, or a weight; never a token read or sent; and a
// repository or dataset the search fetched but no rule turns into a node is
// recorded and listed in the run output, never silently dropped.

// Hard ceilings on the committed search's caps, so one `live-search` run
// stays far under the unauthenticated limits (GitHub REST: 60 requests/hour
// per IP; anonymous Hugging Face: 500 API, 3,000 resolver, and 100 page
// requests per IP per 5 minutes). Worst case, with both caps at their
// ceilings and every fetch succeeding, one run makes 57 HTTP requests:
// - 9 GitHub REST API requests: 2 pinned revisions + 1 search + a revision
//   HEAD and a README resolution per search repository;
// - 15 Hugging Face API requests: 4 pinned revisions + 1 search + 10
//   per-dataset revisions;
// - 27 Hugging Face resolver requests: 7 pinned + 2 per search dataset;
// - 6 raw.githubusercontent.com requests: 3 pinned + a LICENSE per search
//   repository.
pub(crate) const HUGGINGFACE_DATASETS_CEILING: usize = 10;
pub(crate) const GITHUB_REPOSITORIES_CEILING: usize = 3;

// The GitHub REST count the worst-case comment above documents — the two
// pinned revisions, the one search, and one revision HEAD plus one README
// resolution per repository at the cap's ceiling — as the named number the
// offline request-count test holds one full-cap run to.
#[cfg(test)]
pub(crate) const GITHUB_REST_REQUESTS_CEILING: usize = 2 + 1 + 2 * GITHUB_REPOSITORIES_CEILING;

// The committed public search's name and the file it lives in; the command
// runs it as committed, never an argument's spelling.
const SEARCH_NAME: &str = "so101";

// One committed search definition: the finite query strings and numeric
// caps the run fetches per, validated when read.
pub(crate) struct SearchDefinition {
    pub(crate) hf_query: String,
    pub(crate) hf_datasets: usize,
    pub(crate) github_query: String,
    pub(crate) github_repos: usize,
}

// A search-definition cap: a whole number from 1 up to the hard ceiling.
fn read_cap(entry: &Json, key: &str, ceiling: usize, path: &str) -> Result<usize, String> {
    let raw = entry
        .get(key)
        .ok_or_else(|| format!("error: search definition '{path}' names no '{key}' cap"))?;
    let Json::Num(number) = raw else {
        return Err(format!(
            "error: search definition '{path}' names a '{key}' cap that is not a number"
        ));
    };
    let value = number.parse::<usize>().map_err(|_| {
        format!(
            "error: search definition '{path}' names a '{key}' cap of {number}, which is not a whole number"
        )
    })?;
    if value == 0 {
        return Err(format!(
            "error: search definition '{path}' names a '{key}' cap of 0; a positive cap is required"
        ));
    }
    if value > ceiling {
        return Err(format!(
            "error: search definition '{path}' names a '{key}' cap of {value}, over the hard ceiling of {ceiling}"
        ));
    }
    Ok(value)
}

// One search-definition query string: non-empty, and URL-encoded when the
// request is built.
fn read_query(entry: &Json, key: &str, path: &str) -> Result<String, String> {
    let query = entry.get(key).and_then(Json::as_str).ok_or_else(|| {
        format!("error: search definition '{path}' names no '{key}' query string")
    })?;
    if query.is_empty() {
        return Err(format!(
            "error: search definition '{path}' names an empty '{key}' query"
        ));
    }
    Ok(query.to_owned())
}

// Read and validate one search definition: missing, zero, fractional, or
// over-cap values are refused, never clamped.
pub(crate) fn load_search_definition(text: &str, path: &str) -> Result<SearchDefinition, String> {
    let doc = Parser::new(text)
        .parse()
        .map_err(|error| format!("error: invalid search definition '{path}': {error}"))?;
    let hf = doc.get("huggingface").ok_or_else(|| {
        format!("error: search definition '{path}' names no 'huggingface' search")
    })?;
    let github = doc
        .get("github")
        .ok_or_else(|| format!("error: search definition '{path}' names no 'github' search"))?;
    Ok(SearchDefinition {
        hf_query: read_query(hf, "query", path)?,
        hf_datasets: read_cap(hf, "datasets", HUGGINGFACE_DATASETS_CEILING, path)?,
        github_query: read_query(github, "query", path)?,
        github_repos: read_cap(github, "repositories", GITHUB_REPOSITORIES_CEILING, path)?,
    })
}

// The committed search, read from the repository so the run fetches exactly
// what is committed, from anywhere the binary is invoked.
pub(crate) fn load_committed_search() -> Result<SearchDefinition, String> {
    let path = format!("searches/{SEARCH_NAME}.json");
    load_search_definition(SEARCH_SO101_JSON, &path)
}

// A query string as a URL parameter: spaces become `+`, every character
// safe in an RFC 3986 query passes through, and the rest is percent-encoded.
pub(crate) fn encode_query(query: &str) -> String {
    let mut out = String::new();
    for byte in query.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b'!'
            | b'$'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b':'
            | b'@' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

// Search request URLs share their encoding with the separately capped scheduled definition.
pub(crate) fn hf_datasets_query_url(query: &str, limit: usize) -> String {
    format!(
        "https://huggingface.co/api/datasets?search={}&limit={}&sort=downloads&direction=-1",
        encode_query(query),
        limit
    )
}

pub(crate) fn hf_datasets_search_url(definition: &SearchDefinition) -> String {
    hf_datasets_query_url(&definition.hf_query, definition.hf_datasets)
}

pub(crate) fn github_repositories_query_url(query: &str, limit: usize) -> String {
    format!(
        "https://api.github.com/search/repositories?q={}&per_page={}",
        encode_query(query),
        limit
    )
}

pub(crate) fn github_repositories_search_url(definition: &SearchDefinition) -> String {
    github_repositories_query_url(&definition.github_query, definition.github_repos)
}

// A repository id the public APIs state — `owner/name` on both hosts — is
// safe as a pins subdirectory only when it is plain path segments, so
// anything with a traversal segment, a leading separator, or characters
// outside the ids' own alphabet is refused rather than written.
pub(crate) fn safe_repository_id(repo: &str, origin: &str) -> Result<(), String> {
    let invalid = repo.is_empty()
        || repo.starts_with('/')
        || repo
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
        || !repo
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/'));
    if invalid {
        Err(format!(
            "error: {origin} named '{repo}', which is not a repository id the pins directory can carry"
        ))
    } else {
        Ok(())
    }
}

// The dataset repositories a Hugging Face search listing returns: the ids,
// in listing order, of the first entries that are public and not gated.
pub(crate) fn hf_dataset_entries(listing: &str, url: &str) -> Result<Vec<String>, String> {
    let doc = Parser::new(listing)
        .parse()
        .map_err(|error| format!("error: invalid JSON from '{url}': {error}"))?;
    let entries = doc
        .as_arr()
        .ok_or_else(|| format!("error: '{url}' returned no dataset array"))?;
    let mut repos = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let name = format!("dataset search entry {}", index + 1);
        let repo = text(entry, "id", &name)?;
        safe_repository_id(repo, url)?;
        // Public: the listing's `private` flag is absent or false. Not
        // gated: `gated` is absent or false — `auto` and `manual` both gate
        // access behind acceptance, and anything unreadable counts as
        // gated rather than fetched.
        let private = matches!(entry.get("private"), Some(Json::Bool(true)));
        let gated = match entry.get("gated") {
            None | Some(Json::Bool(false)) => false,
            Some(Json::Bool(true)) => true,
            Some(Json::Str(value)) => value != "false",
            Some(_) => true,
        };
        if !private && !gated {
            repos.push(repo.to_owned());
        }
    }
    Ok(repos)
}

// The repositories a GitHub search listing returns: the `full_name` of every
// item, in listing order.
pub(crate) fn github_repository_entries(listing: &str, url: &str) -> Result<Vec<String>, String> {
    let doc = Parser::new(listing)
        .parse()
        .map_err(|error| format!("error: invalid JSON from '{url}': {error}"))?;
    let items = doc
        .get("items")
        .and_then(Json::as_arr)
        .ok_or_else(|| format!("error: '{url}' returned no repository items array"))?;
    let mut repos = Vec::new();
    for (index, item) in items.iter().enumerate() {
        // A repository the listing marks private is never part of this
        // public-only collection: dropped before its name is read or can be
        // echoed in an error.
        if matches!(item.get("private"), Some(Json::Bool(true))) {
            continue;
        }
        let name = format!("repository search entry {}", index + 1);
        let full_name = text(item, "full_name", &name)?;
        safe_repository_id(full_name, url)?;
        repos.push(full_name.to_owned());
    }
    Ok(repos)
}

// The source-stated evidence a repository README must carry for the
// repository to enter the graph as a SimulationAsset — the same kind the
// Menagerie rule reads: the README states the asset's format, MJCF or URDF,
// and names SO-101 in any of its spellings.
pub(crate) enum Admission {
    Asset(&'static str),
    NoFormat,
    NoName,
}

pub(crate) fn asset_admission(readme: &str) -> Admission {
    let format = if readme.contains("MJCF") {
        "MJCF"
    } else if readme.contains("URDF") {
        "URDF"
    } else {
        return Admission::NoFormat;
    };
    // The shared name matcher, so a spelling the dataset rule accepts can
    // never differ from the one a repository README admits on.
    if any_robot_named_in_text(readme) {
        Admission::Asset(format)
    } else {
        Admission::NoName
    }
}

// One dataset the search fetched, at the revision its own API states: the
// card and the meta/info.json the revision carries, each None when that
// revision has no readable one.
pub(crate) struct FetchedDataset {
    pub(crate) repo: String,
    pub(crate) sha: String,
    pub(crate) card: Option<String>,
    pub(crate) info: Option<String>,
}

// One repository the search fetched, at the revision its own API states:
// the README the revision carries, and the LICENSE when it carries a
// readable one.
pub(crate) struct FetchedRepo {
    pub(crate) full_name: String,
    pub(crate) sha: String,
    pub(crate) readme_path: String,
    pub(crate) readme: String,
    pub(crate) license: Option<String>,
}

// What one fetched source became: its manifest entry plus the pins its
// recorded values are read from, or the fixed-reason skip that keeps it
// visible in the sidecar and run output.
pub(crate) enum FetchOutcome {
    Node {
        entry: Json,
        pins: Vec<(String, String)>,
    },
    Note(SkippedCandidate),
}

// One fetched dataset as a manifest entry with its pins — the pinned-pins
// shape a search-fetched dataset takes — or the fixed metadata-file skip.
// The manifest names the card and info.json files,
// and their URLs are the sha-pinned blob and resolver URLs the source itself
// states.
pub(crate) fn dataset_pins(fetched: &FetchedDataset, retrieved_at: &str) -> FetchOutcome {
    if let Some(skip) = dataset_skip(
        &fetched.repo,
        fetched.card.as_deref(),
        fetched.info.as_deref(),
    ) {
        return FetchOutcome::Note(skip);
    }
    let (Some(card), Some(info)) = (&fetched.card, &fetched.info) else {
        unreachable!("dataset_skip covers every missing metadata combination")
    };
    let card_pin = format!("search/hf/{}/README.md", fetched.repo);
    let info_pin = format!("search/hf/{}/info.json", fetched.repo);
    let entry = obj(vec![
        ("id", string_value(&fetched.repo)),
        ("kind", string_value("Dataset")),
        ("label", string_value(&format!("{} dataset", fetched.repo))),
        (
            "source_url",
            string_value(&format!("https://huggingface.co/datasets/{}", fetched.repo)),
        ),
        ("retrieved_at", string_value(retrieved_at)),
        (
            "info_json_url",
            string_value(&format!(
                "https://huggingface.co/datasets/{}/blob/{}/meta/info.json",
                fetched.repo, fetched.sha
            )),
        ),
        ("card", string_value(&card_pin)),
        ("info_json", string_value(&info_pin)),
    ]);
    FetchOutcome::Node {
        entry,
        pins: vec![(card_pin, card.clone()), (info_pin, info.clone())],
    }
}

// One fetched repository as a manifest entry with its pins — the
// Menagerie-asset shape a search-fetched repository takes, its license file
// recorded only when the revision carries a readable one — or the fixed
// unsupported-repository skip. No edge is ever invented here: the rebuild
// decides every edge from the pinned bytes.
pub(crate) fn repo_pins(fetched: &FetchedRepo, retrieved_at: &str) -> FetchOutcome {
    if let Some(skip) = repository_skip(&fetched.full_name, &fetched.readme) {
        return FetchOutcome::Note(skip);
    }
    let Admission::Asset(format) = asset_admission(&fetched.readme) else {
        unreachable!("repository_skip covers both non-asset admissions")
    };
    let readme_pin = format!("search/github/{}/README.md", fetched.full_name);
    let license_pin = format!("search/github/{}/LICENSE", fetched.full_name);
    let mut fields = vec![
        ("id", string_value(&fetched.full_name)),
        ("kind", string_value("SimulationAsset")),
        (
            "label",
            string_value(&format!(
                "{} simulation asset ({format})",
                fetched.full_name
            )),
        ),
        (
            "source_url",
            string_value(&format!(
                "https://github.com/{}/tree/{}",
                fetched.full_name, fetched.sha
            )),
        ),
        ("retrieved_at", string_value(retrieved_at)),
        ("readme", string_value(&readme_pin)),
    ];
    let mut pins = vec![(readme_pin, fetched.readme.clone())];
    if let Some(license) = &fetched.license {
        fields.push(("license_file", string_value(&license_pin)));
        pins.push((license_pin, license.clone()));
    }
    fields.push((
        "readme_url",
        string_value(&format!(
            "https://github.com/{}/blob/{}/{}",
            fetched.full_name, fetched.sha, fetched.readme_path
        )),
    ));
    FetchOutcome::Node {
        entry: obj(fields),
        pins,
    }
}

// One Hugging Face dataset the search listing named, fetched at its current
// API revision through the same fetch_text transport the pinned fetch uses:
// the revision's sha, then the README and meta/info.json at that sha through
// the resolver, each kept only when the revision carries a readable one.
pub(crate) fn fetch_dataset(repo: &str) -> Result<FetchedDataset, String> {
    let api_url = format!("https://huggingface.co/api/datasets/{repo}");
    let sha = response_sha(&api_url, &fetch_text(&api_url)?)?;
    let card_url = format!("https://huggingface.co/datasets/{repo}/resolve/{sha}/README.md");
    let card = fetch_text(&card_url).ok();
    let info_url = format!("https://huggingface.co/datasets/{repo}/resolve/{sha}/meta/info.json");
    let info = fetch_text(&info_url).ok();
    Ok(FetchedDataset {
        repo: repo.to_owned(),
        sha,
        card,
        info,
    })
}

// One GitHub repository the search listing named, fetched at its current
// API revision: the revision's sha, then the README through GitHub's README
// endpoint — which resolves the file's actual spelling and extension — and
// the LICENSE at that sha through raw.githubusercontent.com. The README is
// the admission evidence itself, so a revision without a readable one fails
// the fetch; a revision without a readable LICENSE simply records no license
// file.
pub(crate) fn fetch_repository(full_name: &str) -> Result<FetchedRepo, String> {
    let head_url = format!("https://api.github.com/repos/{full_name}/commits/HEAD");
    let sha = response_sha(&head_url, &fetch_text(&head_url)?)?;
    let readme_url = format!("https://api.github.com/repos/{full_name}/readme?ref={sha}");
    let readme = parse_github_readme(&fetch_text(&readme_url)?, &readme_url)?;
    let license_url = format!("https://raw.githubusercontent.com/{full_name}/{sha}/LICENSE");
    let license = fetch_text(&license_url).ok();
    Ok(FetchedRepo {
        full_name: full_name.to_owned(),
        sha,
        readme_path: readme.path,
        readme: readme.text,
        license,
    })
}

// Fetch per the committed search and write the search half of the temp pins
// directory, appending manifest entries to the pinned six and returning the
// fetch notes. Duplicates of the pinned six are kept out rather than
// fetched twice; the listing requests are already capped by their own URLs,
// and the caps are enforced here again.
fn search_pins(
    pins_dir: &str,
    definition: &SearchDefinition,
    retrieved_at: &str,
    entries: &mut Vec<Json>,
) -> Result<Vec<SkippedCandidate>, String> {
    let mut notes = Vec::new();

    let hf_url = hf_datasets_search_url(definition);
    let listing = fetch_text(&hf_url)?;
    let datasets = hf_dataset_entries(&listing, &hf_url)?;
    let mut taken = 0;
    for repo in datasets {
        if taken == definition.hf_datasets {
            break;
        }
        if PINNED_REPOSITORY_IDS.contains(&repo.as_str()) {
            continue;
        }
        taken += 1;
        let fetched = fetch_dataset(&repo)?;
        match dataset_pins(&fetched, retrieved_at) {
            FetchOutcome::Node { entry, pins } => {
                for (relative, contents) in pins {
                    write_pin(pins_dir, &relative, &contents)?;
                }
                entries.push(entry);
            }
            FetchOutcome::Note(note) => notes.push(note),
        }
    }

    let github_url = github_repositories_search_url(definition);
    let listing = fetch_text(&github_url)?;
    let repos = github_repository_entries(&listing, &github_url)?;
    let mut taken = 0;
    for full_name in repos {
        if taken == definition.github_repos {
            break;
        }
        if PINNED_REPOSITORY_IDS.contains(&full_name.as_str()) {
            continue;
        }
        taken += 1;
        let fetched = fetch_repository(&full_name)?;
        match repo_pins(&fetched, retrieved_at) {
            FetchOutcome::Node { entry, pins } => {
                for (relative, contents) in pins {
                    write_pin(pins_dir, &relative, &contents)?;
                }
                entries.push(entry);
            }
            FetchOutcome::Note(note) => notes.push(note),
        }
    }
    Ok(notes)
}

// Every manifest entry id must be unique: the widened slice lists nodes from
// two hosts, and a duplicate id would attach one source's edges to the
// other's node in the graph.
pub(crate) fn ensure_unique_ids(entries: &[Json]) -> Result<(), String> {
    let mut seen: Vec<&str> = Vec::new();
    for entry in entries {
        let id = text(entry, "id", "manifest entry")?;
        if seen.contains(&id) {
            return Err(format!(
                "error: the widened slice lists two nodes with id '{id}'"
            ));
        }
        seen.push(id);
    }
    Ok(())
}

// `live-search` writes only OUT_DIR, and never under the repository's
// committed `fixtures/` — the recordings there are committed by hand. The
// check is lexical and runs before the first fetch, so refusing costs no
// network.
fn guard_not_fixtures(out_dir: &str) -> Result<(), String> {
    guard_output_not_committed_fixtures(out_dir, "live-search")
}

// Fetch the widened slice into a temp pins directory, rebuild through the
// existing rebuild rules, and write the three Parquet tables into OUT_DIR.
// Writes the fixed-reason skip sidecar and returns the collected skips.
pub(crate) fn live_search_write_parquet(out_dir: &str) -> Result<Vec<SkippedCandidate>, String> {
    guard_not_fixtures(out_dir)?;
    let definition = load_committed_search()?;
    let temp = format!(
        "{}/priora-live-search-{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    let _ = fs::remove_dir_all(&temp);
    let pins_dir = format!("{temp}/pins");
    let _temp_dir = TempDirGuard(temp);
    fs::create_dir_all(&pins_dir).map_err(|error| {
        format!("error: cannot create the temp pins directory '{pins_dir}': {error}")
    })?;
    let retrieved_at = utc_now_iso();

    // The widened slice: the six pinned sources first, in the committed
    // manifest's order, then every additional source the search fetched.
    let mut entries = pinned_pins(&pins_dir, &retrieved_at)?;
    let notes = search_pins(&pins_dir, &definition, &retrieved_at, &mut entries)?;
    ensure_unique_ids(&entries)?;
    write_pin(&pins_dir, "manifest.json", &pins_manifest(entries))?;

    let doc = rebuild_document(&pins_dir)?;
    fs::create_dir_all(out_dir).map_err(|error| {
        format!("error: cannot create the output directory '{out_dir}': {error}")
    })?;
    write_table(&format!("{out_dir}/nodes.parquet"), &nodes_table(&doc)?)?;
    write_table(&format!("{out_dir}/edges.parquet"), &edges_table(&doc)?)?;
    write_table(
        &format!("{out_dir}/conflicts.parquet"),
        &conflicts_table(&doc)?,
    )?;
    write_skipped_table(out_dir, &notes)?;
    Ok(notes)
}

// `live-search`: fetch the widened slice into a temp pins directory, rebuild
// through the existing rebuild rules, write the three Parquet tables into
// OUT_DIR, then answer on OUT_DIR exactly the way `ask-search` does, including
// the persisted skip section. A failed fetch or rebuild leaves no output
// directory behind, and the temp pins directory is removed on every exit —
// a `?` error return included — by the guard bound below.
pub(crate) fn live_search_fetch_and_answer(out_dir: &str) -> Result<String, String> {
    live_search_write_parquet(out_dir)?;
    ask_search_parquet_dir(out_dir)
}
