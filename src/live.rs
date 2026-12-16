use std::cell::RefCell;
use std::fs;
use std::process::Command;

use crate::ask::ask_parquet_dir;
use crate::json::{obj, serialize_snapshot, string_value, Json, Parser};
use crate::parquet::{conflicts_table, edges_table, nodes_table, write_table};
use crate::rebuild::rebuild_document;

// ---- live: fetch the pinned sources, write Parquet, answer ----
//
// `live` fetches metadata only — the same kinds of files the committed pins
// hold — live and unauthenticated from the six pinned public sources, writes
// them into a temp pins directory with a generated manifest whose URLs are
// sha-pinned in the committed manifest's shape, and lets the existing
// rebuild decide every edge and conflict. It then writes the three Parquet
// tables and answers on them exactly the way `ask` does. Never a video, a
// data shard, or a weight; never a token read or sent.

// The six pinned public sources the fetch resolves and downloads against:
// the GitHub robot and simulation asset, three Hugging Face datasets, and the
// Hugging Face model whose card names one of them.
const SO_ARM100_REPO: &str = "TheRobotStudio/SO-ARM100";
const MENAGERIE_REPO: &str = "google-deepmind/mujoco_menagerie";
const MENAGERIE_ASSET: &str = "robotstudio_so101";
const SVLA_DATASET: &str = "lerobot/svla_so101_pickplace";
const ARASH_DATASET: &str = "arash2060/so101-generalist-pretrain-v1";
const TABLE_DATASET: &str = "youliangtan/so101-table-cleanup";
const SMOLVLA3_MODEL: &str = "DozenDucc/smolvla3";

// The six repository ids the pinned sources live at, GitHub and Hugging Face
// alike: a public-search result matching one of these is a duplicate of what
// `live` already fetches, so `live-search` keeps it out instead of fetching
// and recording the same source twice.
pub(crate) const PINNED_REPOSITORY_IDS: [&str; 6] = [
    SO_ARM100_REPO,
    MENAGERIE_REPO,
    SVLA_DATASET,
    ARASH_DATASET,
    TABLE_DATASET,
    SMOLVLA3_MODEL,
];

// The substitute transport a test may install: one call per URL, the
// same contract `fetch_text` itself keeps.
type HookedFetch = Box<dyn Fn(&str) -> Result<String, String>>;

// The installed substitute, held per thread — a thread-local, never a
// process-global — so a hook can never leak into another test: the guard
// a test binds below restores the curl default when it drops.
thread_local! {
    static HOOKED_FETCH: RefCell<Option<HookedFetch>> = const { RefCell::new(None) };
}

// Fetch one URL to text: the installed hook when a test has installed
// one — canned bodies only, no network — then an installed scheduled-only
// context, else the default unauthenticated curl with a fixed argument vector
// (no shell, no token read or sent), 30 seconds and 5 MB caps. Production
// `live` and `live-search` always use that default, with the same flags as before.
pub(crate) fn fetch_text(url: &str) -> Result<String, String> {
    if let Some(result) = HOOKED_FETCH.with(|hook| {
        let hook = hook.borrow();
        hook.as_ref().map(|fetch| fetch(url))
    }) {
        return result;
    }
    if let Some(result) = crate::scheduled_fetch::scheduled_fetch_text(url) {
        return result;
    }
    let output = Command::new("curl")
        .arg("-fsSL")
        .arg("--max-time")
        .arg("30")
        .arg("--max-filesize")
        .arg("5000000")
        .arg("-A")
        .arg("priora")
        .arg(url)
        .output()
        .map_err(|error| format!("error: cannot run curl for '{url}': {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "error: cannot fetch '{url}': curl exited {}; {}",
            output.status,
            stderr.trim_end()
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| format!("error: '{url}' returned bytes that are not UTF-8"))
}

// Install this thread's substitute transport and return the guard whose
// drop restores the curl default: a test records every URL its run
// fetched and serves canned bodies offline, and no later run — and no
// other test, on any thread — keeps the hook.
#[cfg(test)]
pub(crate) struct FetchHookGuard;

#[cfg(test)]
impl Drop for FetchHookGuard {
    fn drop(&mut self) {
        HOOKED_FETCH.with(|hook| *hook.borrow_mut() = None);
    }
}

#[cfg(test)]
pub(crate) fn install_fetch_hook(
    fetch: impl Fn(&str) -> Result<String, String> + 'static,
) -> FetchHookGuard {
    HOOKED_FETCH.with(|hook| *hook.borrow_mut() = Some(Box::new(fetch)));
    FetchHookGuard
}

// Whether this thread still carries a substitute transport: the
// request-count test reads it to prove a dropped guard kept none.
#[cfg(test)]
pub(crate) fn fetch_hook_installed() -> bool {
    HOOKED_FETCH.with(|hook| hook.borrow().is_some())
}

// A 40-hex commit sha, or an error naming where it came from: the URLs the
// generated manifest pins are only ever a sha the source itself states.
pub(crate) fn hex_sha(sha: &str, url: &str) -> Result<String, String> {
    if sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(sha.to_owned())
    } else {
        Err(format!(
            "error: '{url}' named '{sha}', which is not a 40-hex commit sha"
        ))
    }
}

// The `sha` field a JSON API response states.
pub(crate) fn response_sha(url: &str, text: &str) -> Result<String, String> {
    let doc = Parser::new(text)
        .parse()
        .map_err(|error| format!("error: invalid JSON from '{url}': {error}"))?;
    let sha = doc
        .get("sha")
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: '{url}' states no 'sha' string"))?;
    hex_sha(sha, url)
}

// The `sha` of the first commit a GitHub commits-with-path listing returns:
// the latest commit touching the asset.
fn first_response_sha(url: &str, text: &str) -> Result<String, String> {
    let doc = Parser::new(text)
        .parse()
        .map_err(|error| format!("error: invalid JSON from '{url}': {error}"))?;
    let sha = doc
        .as_arr()
        .and_then(|commits| commits.first())
        .and_then(|commit| commit.get("sha"))
        .and_then(Json::as_str)
        .ok_or_else(|| format!("error: '{url}' lists no commit with a 'sha'"))?;
    hex_sha(sha, url)
}

// The real fetch time in UTC, as the `retrieved_at` the generated manifest
// records: the only clock `live` and `live-search` write anywhere.
pub(crate) fn utc_now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0);
    iso_from_unix_secs(secs)
}

// Unix seconds as UTC YYYY-MM-DDTHH:MM:SSZ.
pub(crate) fn iso_from_unix_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let time = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3600,
        (time % 3600) / 60,
        time % 60
    )
}

// The civil date of a Unix day (Howard Hinnant's civil_from_days).
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

pub(crate) fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
    if let Some(result) = HOOKED_FETCH.with(|hook| {
        let hook = hook.borrow();
        hook.as_ref()
            .map(|fetch| fetch(url).map(String::into_bytes))
    }) {
        return result;
    }
    if let Some(result) = crate::scheduled_fetch::scheduled_fetch_bytes(url) {
        return result;
    }
    let output = Command::new("curl")
        .arg("-fsSL")
        .arg("--max-time")
        .arg("30")
        .arg("--max-filesize")
        .arg("5000000")
        .arg("-A")
        .arg("priora")
        .arg(url)
        .output()
        .map_err(|error| format!("error: cannot run curl for '{url}': {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "error: cannot fetch '{url}': curl exited {}; {}",
            output.status,
            stderr.trim_end()
        ));
    }
    Ok(output.stdout)
}

// Write one fetched file into the temp pins directory.
pub(crate) fn write_pin(pins_dir: &str, relative: &str, contents: &str) -> Result<(), String> {
    write_pin_bytes(pins_dir, relative, contents.as_bytes())
}

// Write one fetched binary file into the temp pins directory.
pub(crate) fn write_pin_bytes(
    pins_dir: &str,
    relative: &str,
    contents: &[u8],
) -> Result<(), String> {
    let path = format!("{pins_dir}/{relative}");
    if let Some(dir) = std::path::Path::new(&path).parent() {
        fs::create_dir_all(dir).map_err(|error| {
            format!(
                "error: cannot create the pins directory '{}': {error}",
                dir.display()
            )
        })?;
    }
    fs::write(&path, contents)
        .map_err(|error| format!("error: cannot write the fetched pin '{path}': {error}"))
}

// Fetch the six pinned sources' metadata at their current revisions, write
// them into the temp pins directory — the same kinds of files the committed
// pins hold — and return their manifest entries in the committed order, one
// real retrieval time covering the whole fetch. Every URL is sha-pinned.
pub(crate) fn pinned_pins(pins_dir: &str, retrieved_at: &str) -> Result<Vec<Json>, String> {
    let head_url = format!("https://api.github.com/repos/{SO_ARM100_REPO}/commits/HEAD");
    let so_arm100_sha = response_sha(&head_url, &fetch_text(&head_url)?)?;
    let menagerie_url = format!(
        "https://api.github.com/repos/{MENAGERIE_REPO}/commits?path={MENAGERIE_ASSET}&per_page=1"
    );
    let menagerie_sha = first_response_sha(&menagerie_url, &fetch_text(&menagerie_url)?)?;
    let svla_url = format!("https://huggingface.co/api/datasets/{SVLA_DATASET}");
    let svla_sha = response_sha(&svla_url, &fetch_text(&svla_url)?)?;
    let arash_url = format!("https://huggingface.co/api/datasets/{ARASH_DATASET}");
    let arash_sha = response_sha(&arash_url, &fetch_text(&arash_url)?)?;
    let table_url = format!("https://huggingface.co/api/datasets/{TABLE_DATASET}");
    let table_sha = response_sha(&table_url, &fetch_text(&table_url)?)?;
    let model_url = format!("https://huggingface.co/api/models/{SMOLVLA3_MODEL}");
    let model_sha = response_sha(&model_url, &fetch_text(&model_url)?)?;

    let robot_license = fetch_text(&format!(
        "https://raw.githubusercontent.com/{SO_ARM100_REPO}/{so_arm100_sha}/LICENSE"
    ))?;
    let asset_readme = fetch_text(&format!(
        "https://raw.githubusercontent.com/{MENAGERIE_REPO}/{menagerie_sha}/{MENAGERIE_ASSET}/README.md"
    ))?;
    let asset_license = fetch_text(&format!(
        "https://raw.githubusercontent.com/{MENAGERIE_REPO}/{menagerie_sha}/{MENAGERIE_ASSET}/LICENSE"
    ))?;
    let svla_card = fetch_text(&format!(
        "https://huggingface.co/datasets/{SVLA_DATASET}/resolve/{svla_sha}/README.md"
    ))?;
    let svla_info = fetch_text(&format!(
        "https://huggingface.co/datasets/{SVLA_DATASET}/resolve/{svla_sha}/meta/info.json"
    ))?;
    let arash_card = fetch_text(&format!(
        "https://huggingface.co/datasets/{ARASH_DATASET}/resolve/{arash_sha}/README.md"
    ))?;
    let arash_info = fetch_text(&format!(
        "https://huggingface.co/datasets/{ARASH_DATASET}/resolve/{arash_sha}/meta/info.json"
    ))?;
    let table_card = fetch_text(&format!(
        "https://huggingface.co/datasets/{TABLE_DATASET}/resolve/{table_sha}/README.md"
    ))?;
    let table_info = fetch_text(&format!(
        "https://huggingface.co/datasets/{TABLE_DATASET}/resolve/{table_sha}/meta/info.json"
    ))?;
    let model_card = fetch_text(&format!(
        "https://huggingface.co/{SMOLVLA3_MODEL}/resolve/{model_sha}/README.md"
    ))?;

    write_pin(pins_dir, "so-arm100/LICENSE", &robot_license)?;
    write_pin(
        pins_dir,
        &format!("{MENAGERIE_ASSET}/README.md"),
        &asset_readme,
    )?;
    write_pin(
        pins_dir,
        &format!("{MENAGERIE_ASSET}/LICENSE"),
        &asset_license,
    )?;
    write_pin(pins_dir, "svla_so101_pickplace/README.md", &svla_card)?;
    write_pin(pins_dir, "svla_so101_pickplace/info.json", &svla_info)?;
    write_pin(
        pins_dir,
        "so101-generalist-pretrain-v1/README.md",
        &arash_card,
    )?;
    write_pin(
        pins_dir,
        "so101-generalist-pretrain-v1/info.json",
        &arash_info,
    )?;
    write_pin(pins_dir, "so101-table-cleanup/README.md", &table_card)?;
    write_pin(pins_dir, "so101-table-cleanup/info.json", &table_info)?;
    write_pin(pins_dir, "smolvla3/README.md", &model_card)?;

    Ok(vec![
            obj(vec![
                ("id", string_value(SVLA_DATASET)),
                ("kind", string_value("Dataset")),
                ("label", string_value("lerobot/svla_so101_pickplace dataset")),
                (
                    "source_url",
                    string_value(&format!("https://huggingface.co/datasets/{SVLA_DATASET}")),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                (
                    "info_json_url",
                    string_value(&format!(
                        "https://huggingface.co/datasets/{SVLA_DATASET}/blob/{svla_sha}/meta/info.json"
                    )),
                ),
                ("card", string_value("svla_so101_pickplace/README.md")),
                ("info_json", string_value("svla_so101_pickplace/info.json")),
            ]),
            obj(vec![
                ("id", string_value("SO-101")),
                ("kind", string_value("Robot")),
                (
                    "label",
                    string_value("SO-101 follower arm (SO-ARM100 open hardware repository)"),
                ),
                (
                    "source_url",
                    string_value(&format!("https://github.com/{SO_ARM100_REPO}/tree/{so_arm100_sha}")),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                ("license_file", string_value("so-arm100/LICENSE")),
            ]),
            obj(vec![
                ("id", string_value(ARASH_DATASET)),
                ("kind", string_value("Dataset")),
                (
                    "label",
                    string_value("arash2060/so101-generalist-pretrain-v1 dataset"),
                ),
                (
                    "source_url",
                    string_value(&format!("https://huggingface.co/datasets/{ARASH_DATASET}")),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                (
                    "info_json_url",
                    string_value(&format!(
                        "https://huggingface.co/datasets/{ARASH_DATASET}/blob/{arash_sha}/meta/info.json"
                    )),
                ),
                ("card", string_value("so101-generalist-pretrain-v1/README.md")),
                ("info_json", string_value("so101-generalist-pretrain-v1/info.json")),
            ]),
            obj(vec![
                ("id", string_value(TABLE_DATASET)),
                ("kind", string_value("Dataset")),
                (
                    "label",
                    string_value("youliangtan/so101-table-cleanup dataset"),
                ),
                (
                    "source_url",
                    string_value(&format!(
                        "https://huggingface.co/datasets/{TABLE_DATASET}"
                    )),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                (
                    "info_json_url",
                    string_value(&format!(
                        "https://huggingface.co/datasets/{TABLE_DATASET}/blob/{table_sha}/meta/info.json"
                    )),
                ),
                ("card", string_value("so101-table-cleanup/README.md")),
                ("info_json", string_value("so101-table-cleanup/info.json")),
            ]),
            obj(vec![
                ("id", string_value(MENAGERIE_ASSET)),
                ("kind", string_value("SimulationAsset")),
                (
                    "label",
                    string_value("The Robot Studio SO101 Description (MJCF)"),
                ),
                (
                    "source_url",
                    string_value(&format!(
                        "https://github.com/{MENAGERIE_REPO}/tree/{menagerie_sha}/{MENAGERIE_ASSET}"
                    )),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                ("readme", string_value(&format!("{MENAGERIE_ASSET}/README.md"))),
                ("license_file", string_value(&format!("{MENAGERIE_ASSET}/LICENSE"))),
                (
                    "readme_url",
                    string_value(&format!(
                        "https://github.com/{MENAGERIE_REPO}/blob/{menagerie_sha}/{MENAGERIE_ASSET}/README.md"
                    )),
                ),
            ]),
            obj(vec![
                ("id", string_value(SMOLVLA3_MODEL)),
                ("kind", string_value("Model")),
                (
                    "label",
                    string_value(&format!("{SMOLVLA3_MODEL} model")),
                ),
                (
                    "source_url",
                    string_value(&format!("https://huggingface.co/{SMOLVLA3_MODEL}")),
                ),
                ("retrieved_at", string_value(retrieved_at)),
                ("card", string_value("smolvla3/README.md")),
                (
                    "card_url",
                    string_value(&format!(
                        "https://huggingface.co/{SMOLVLA3_MODEL}/blob/{model_sha}/README.md"
                    )),
                ),
            ]),
    ])
}

// The generated manifest for a temp pins directory: one `nodes` array in the
// caller's entry order, in the committed manifest's shape.
pub(crate) fn pins_manifest(entries: Vec<Json>) -> String {
    serialize_snapshot(&obj(vec![("nodes", Json::Arr(entries))]))
}

// Write the temp pins directory for the six pinned sources: their fetched
// pins plus a generated manifest in the committed manifest's shape.
fn live_pins(pins_dir: &str, retrieved_at: &str) -> Result<(), String> {
    let entries = pinned_pins(pins_dir, retrieved_at)?;
    write_pin(pins_dir, "manifest.json", &pins_manifest(entries))
}

// `live`: fetch into a temp pins directory, rebuild through the existing
// rebuild rules, write the three Parquet tables into OUT_DIR, then answer on
// OUT_DIR exactly the way `ask` does. A failed fetch or rebuild leaves no
// output directory behind, and the temp pins directory is removed on every
// exit — a `?` error return included — by the guard bound below.

// The temp directory a step owns and must not leak: removed, with everything
// under it, when the guard drops. Binding one before the first fallible step
// makes every later `?` return clean the directory up on the way out.
pub(crate) struct TempDirGuard(pub(crate) String);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn live_fetch_and_answer(out_dir: &str) -> Result<String, String> {
    let temp = format!(
        "{}/priora-live-{}",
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
    live_pins(&pins_dir, &retrieved_at)?;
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
    ask_parquet_dir(out_dir)
}
