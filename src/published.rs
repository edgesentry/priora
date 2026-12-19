use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use serde_json::Value;

use crate::ask_search::ask_search_parquet_dir;
use crate::bundle::{validate_snapshot_id, TABLES};
use crate::http_bundle::{fetch_static_bytes, validate_static_bundle_url};
use crate::parquet::{read_table, read_table_bytes_with_columns, TableRow};
use crate::schema::{is_utc_second_datetime, UTC_SECOND_DATETIME_RULE};
use crate::schema_version::embedded_schema_version;
use crate::search_index::{
    parse_index, render_index_answer, INDEX_FILE, INDEX_FORMAT, INDEX_VERSION,
};
use crate::sha256::hex_digest;
use crate::skipped::{read_skipped_bytes, read_skipped_table, SKIPPED_FILE};

pub const DEFAULT_SNAPSHOT_BASE_URL: &str = "https://snapshots.edgesentry.io";
const SNAPSHOT_READER_VERSION: &str = "0.3.0";
const FILES: [&str; 4] = [
    "manifest.json",
    "nodes.parquet",
    "edges.parquet",
    "conflicts.parquet",
];

#[derive(Clone, Copy)]
pub(crate) struct PublishedOptions<'a> {
    pub(crate) offline: bool,
    pub(crate) base_url: Option<&'a str>,
    pub(crate) cache_dir: Option<&'a str>,
}

#[derive(Clone)]
pub(crate) struct IndexPointer {
    pub(crate) snapshot_id: String,
    pub(crate) snapshot_path: String,
    pub(crate) sha256: String,
    pub(crate) format: String,
    pub(crate) index_format_version: String,
}

pub(crate) struct ResolvedSnapshot {
    pub(crate) dir: PathBuf,
    pub(crate) cache: PathBuf,
    pub(crate) base_url: Option<String>,
}

struct Pointer {
    snapshot_id: String,
    snapshot_path: String,
    hashes: BTreeMap<String, String>,
    index: Option<IndexPointer>,
}

type SnapshotFiles = Vec<(String, Vec<u8>)>;

fn field<'a>(doc: &'a Value, key: &str, label: &str) -> Result<&'a str, String> {
    doc.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("error: {label} has no '{key}' string\n"))
}

fn numeric_version_cmp(left: &str, right: &str) -> Option<Ordering> {
    fn parts(version: &str) -> Option<Vec<&str>> {
        version
            .split('.')
            .map(|part| {
                if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                let trimmed = part.trim_start_matches('0');
                Some(if trimmed.is_empty() { "0" } else { trimmed })
            })
            .collect()
    }
    let left = parts(left)?;
    let right = parts(right)?;
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or("0");
        let b = right.get(index).copied().unwrap_or("0");
        let ordering = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
        if ordering != Ordering::Equal {
            return Some(ordering);
        }
    }
    Some(Ordering::Equal)
}

fn check_compatibility(doc: &Value, label: &str, schema_notice: bool) -> Result<(), String> {
    let major = field(doc, "data_format_major", label)?;
    if major != "1" {
        return Err(format!(
            "error: unsupported published snapshot data_format_major '{major}'; only major 1 is supported\n"
        ));
    }
    let minimum = field(doc, "min_priora_version", label)?;
    let package = env!("CARGO_PKG_VERSION");
    let reader = if numeric_version_cmp(package, SNAPSHOT_READER_VERSION) == Some(Ordering::Less) {
        SNAPSHOT_READER_VERSION
    } else {
        package
    };
    match numeric_version_cmp(reader, minimum) {
        Some(Ordering::Less) => {
            return Err(format!(
                "error: INCOMPATIBLE: this snapshot needs priora >= {minimum}; update priora\n"
            ))
        }
        None => {
            return Err(format!(
                "error: INCOMPATIBLE: invalid min_priora_version '{minimum}'; expected a numeric dotted version\n"
            ))
        }
        _ => {}
    }
    let schema = field(doc, "schema_version", label)?;
    let valid_schema = schema
        .strip_prefix("schema-sha256:")
        .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    if !valid_schema {
        return Err(
            "error: INCOMPATIBLE: schema_version must be 'schema-sha256:' followed by 64 hexadecimal characters\n"
                .to_owned(),
        );
    }
    let embedded = embedded_schema_version();
    if schema_notice && !schema.eq_ignore_ascii_case(&embedded) {
        eprintln!(
            "notice: published snapshot schema differs from the embedded schema; continuing with data format major 1"
        );
    }
    Ok(())
}

fn parse_pointer(bytes: &[u8], label: &str, schema_notice: bool) -> Result<Pointer, String> {
    let doc: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("error: invalid {label}: {error}\n"))?;
    let format = field(&doc, "format", label)?;
    if format != "priora-snapshot-pointer" {
        return Err(format!(
            "error: unsupported published snapshot format '{format}'\n"
        ));
    }
    check_compatibility(&doc, label, schema_notice)?;

    let snapshot_id = field(&doc, "snapshot_id", label)?.to_owned();
    validate_snapshot_id(&snapshot_id)?;
    let snapshot_path = field(&doc, "snapshot_path", label)?.to_owned();
    if snapshot_path != format!("snapshots/{snapshot_id}") {
        return Err(format!(
            "error: invalid snapshot_path '{snapshot_path}': expected 'snapshots/{snapshot_id}'\n"
        ));
    }
    let files = doc
        .get("files")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("error: {label} has no 'files' object\n"))?;
    let mut hashes = BTreeMap::new();
    let names = FILES
        .into_iter()
        .chain(files.contains_key(SKIPPED_FILE).then_some(SKIPPED_FILE));
    for name in names {
        let hash = files
            .get(name)
            .and_then(|entry| entry.get("sha256"))
            .and_then(Value::as_str)
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(|| format!("error: {label} has no valid sha256 for '{name}'\n"))?;
        hashes.insert(name.to_owned(), hash.to_owned());
    }
    let index = files.get(INDEX_FILE).map(|entry| IndexPointer {
        snapshot_id: snapshot_id.clone(),
        snapshot_path: snapshot_path.clone(),
        sha256: entry
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        format: entry
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        index_format_version: entry
            .get("index_format_version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    });
    Ok(Pointer {
        snapshot_id,
        snapshot_path,
        hashes,
        index,
    })
}

fn file_names(pointer: &Pointer) -> Vec<&'static str> {
    let mut names = FILES.to_vec();
    if pointer.hashes.contains_key(SKIPPED_FILE) {
        names.push(SKIPPED_FILE);
    }
    names
}

fn file<'a>(files: &'a SnapshotFiles, name: &str) -> &'a [u8] {
    files
        .iter()
        .find(|(file, _)| file == name)
        .map(|(_, bytes)| bytes.as_slice())
        .expect("all snapshot files are present")
}

fn verify_pointer_hashes(pointer: &Pointer, files: &SnapshotFiles) -> Result<(), String> {
    for (name, bytes) in files {
        let expected = &pointer.hashes[name];
        let actual = hex_digest(bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "error: sha256 mismatch for published snapshot '{name}': expected {expected}, got {actual}\n"
            ));
        }
    }
    Ok(())
}

fn verify_snapshot_manifest(
    pointer: &Pointer,
    files: &SnapshotFiles,
    schema_notice: bool,
) -> Result<(), String> {
    let doc: Value = serde_json::from_slice(file(files, "manifest.json"))
        .map_err(|error| format!("error: invalid published snapshot manifest: {error}\n"))?;
    let label = "published snapshot manifest";
    let format = field(&doc, "format", label)?;
    if format != "priora-snapshot" {
        return Err(format!(
            "error: unsupported published snapshot format '{format}'\n"
        ));
    }
    check_compatibility(&doc, label, schema_notice)?;
    if field(&doc, "snapshot_id", label)? != pointer.snapshot_id {
        return Err(
            "error: published snapshot manifest metadata does not match its pointer\n".to_owned(),
        );
    }
    let entries = doc
        .get("files")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("error: {label} has no 'files' object\n"))?;
    let mut tables = TABLES.to_vec();
    if pointer.hashes.contains_key(SKIPPED_FILE) {
        tables.push(SKIPPED_FILE);
    }
    for table in tables {
        let entry = entries
            .get(table)
            .ok_or_else(|| format!("error: {label} has no entry for '{table}'\n"))?;
        let expected = entry
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("error: {label} has no sha256 for '{table}'\n"))?;
        let actual = hex_digest(file(files, table));
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "error: sha256 mismatch for '{table}' in snapshot manifest: expected {expected}, got {actual}\n"
            ));
        }
        let expected_rows = entry
            .get("rows")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("error: {label} has no row count for '{table}'\n"))?;
        let row_count = if table == SKIPPED_FILE {
            read_skipped_bytes(file(files, table), table)?.len()
        } else {
            let (rows, columns) = read_table_bytes_with_columns(file(files, table), table)?;
            if table == "edges.parquet" {
                if !columns.iter().any(|column| column == "retrieved_at") {
                    return Err(
                        "error: published snapshot edges.parquet is missing the required edge retrieved_at column\n"
                            .to_owned(),
                    );
                }
                for (index, row) in rows.iter().enumerate() {
                    let retrieved_at = row
                        .iter()
                        .find(|(column, _)| column == "retrieved_at")
                        .and_then(|(_, value)| value.as_deref());
                    if !retrieved_at.is_some_and(is_utc_second_datetime) {
                        return Err(format!(
                            "error: published snapshot edge {} retrieved_at {UTC_SECOND_DATETIME_RULE}\n",
                            index + 1
                        ));
                    }
                }
            }
            rows.len()
        };
        if row_count as u64 != expected_rows {
            return Err(format!(
                "error: table '{table}' row count mismatch: manifest rows {expected_rows}, parquet rows {row_count}\n"
            ));
        }
    }
    Ok(())
}

fn verify_files(
    pointer: &Pointer,
    files: &SnapshotFiles,
    schema_notice: bool,
) -> Result<(), String> {
    verify_pointer_hashes(pointer, files)?;
    verify_snapshot_manifest(pointer, files, schema_notice)
}

fn snapshot_dir(cache: &Path, pointer: &Pointer) -> PathBuf {
    cache
        .join("v1")
        .join("snapshots")
        .join(&pointer.snapshot_id)
}

fn read_files(dir: &Path, pointer: &Pointer) -> Result<SnapshotFiles, String> {
    file_names(pointer)
        .into_iter()
        .map(|name| {
            let path = dir.join(name);
            fs::read(&path)
                .map(|bytes| (name.to_owned(), bytes))
                .map_err(|error| {
                    format!("error: cannot read cached '{}': {error}\n", path.display())
                })
        })
        .collect()
}

fn cached_for_pointer(cache: &Path, pointer: &Pointer) -> Result<PathBuf, String> {
    let dir = snapshot_dir(cache, pointer);
    let files = read_files(&dir, pointer)?;
    verify_files(pointer, &files, false)?;
    Ok(dir)
}

fn load_cached(cache: &Path) -> Result<PathBuf, String> {
    let path = cache.join("v1/latest.json");
    let bytes = fs::read(&path)
        .map_err(|error| format!("error: cannot read cached '{}': {error}\n", path.display()))?;
    let pointer = parse_pointer(&bytes, "cached latest.json", false)?;
    cached_for_pointer(cache, &pointer)
}

pub(crate) fn cached_index_pointer(cache: &Path) -> Result<Option<IndexPointer>, String> {
    let path = cache.join("v1/latest.json");
    let bytes = fs::read(&path)
        .map_err(|error| format!("error: cannot read cached '{}': {error}\n", path.display()))?;
    Ok(parse_pointer(&bytes, "cached latest.json", false)?.index)
}

fn reusable_cached_file(cache: &Path, pointer: &Pointer, name: &str) -> Option<Vec<u8>> {
    let expected = pointer.hashes.get(name)?;
    let mut dirs = vec![snapshot_dir(cache, pointer)];
    if let Ok(bytes) = fs::read(cache.join("v1/latest.json")) {
        if let Ok(previous) = parse_pointer(&bytes, "cached latest.json", false) {
            let previous_dir = snapshot_dir(cache, &previous);
            if previous_dir != dirs[0] {
                dirs.push(previous_dir);
            }
        }
    }
    for dir in dirs {
        if let Ok(bytes) = fs::read(dir.join(name)) {
            if hex_digest(&bytes).eq_ignore_ascii_case(expected) {
                return Some(bytes);
            }
        }
    }
    None
}

fn fetch_files(cache: &Path, base: &str, pointer: &Pointer) -> Result<SnapshotFiles, String> {
    let prefix = format!("{base}/v1/{}", pointer.snapshot_path);
    let mut files = Vec::new();
    for name in file_names(pointer) {
        if let Some(bytes) = reusable_cached_file(cache, pointer, name) {
            files.push((name.to_owned(), bytes));
            continue;
        }
        let url = format!("{prefix}/{name}");
        files.push((name.to_owned(), fetch_static_bytes(&url)?));
    }
    Ok(files)
}

fn write_latest(cache: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = cache.join("v1");
    fs::create_dir_all(&dir)
        .map_err(|error| format!("error: cannot create cache '{}': {error}\n", dir.display()))?;
    let destination = dir.join("latest.json");
    if fs::read(&destination).is_ok_and(|current| current == bytes) {
        return Ok(());
    }
    let temporary = dir.join(format!(".latest.json.{}.tmp", std::process::id()));
    let result = fs::write(&temporary, bytes).and_then(|_| fs::rename(&temporary, &destination));
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "error: cannot update cached '{}': {error}\n",
            destination.display()
        ));
    }
    Ok(())
}

fn install_files(
    cache: &Path,
    pointer: &Pointer,
    pointer_bytes: &[u8],
    files: &SnapshotFiles,
) -> Result<PathBuf, String> {
    let parent = cache.join("v1/snapshots");
    fs::create_dir_all(&parent).map_err(|error| {
        format!(
            "error: cannot create cache '{}': {error}\n",
            parent.display()
        )
    })?;
    let staging = parent.join(format!(
        ".tmp-{}-{}",
        pointer.snapshot_id,
        std::process::id()
    ));
    let final_dir = snapshot_dir(cache, pointer);
    let backup = parent.join(format!(
        ".old-{}-{}",
        pointer.snapshot_id,
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_dir_all(&backup);
    fs::create_dir(&staging).map_err(|error| {
        format!(
            "error: cannot create cache staging '{}': {error}\n",
            staging.display()
        )
    })?;

    let result = (|| {
        for (name, bytes) in files {
            let path = staging.join(name);
            fs::write(&path, bytes).map_err(|error| {
                format!("error: cannot write cached '{}': {error}\n", path.display())
            })?;
        }
        verify_files(pointer, &read_files(&staging, pointer)?, false)?;
        let had_final = final_dir.exists();
        if had_final {
            fs::rename(&final_dir, &backup).map_err(|error| {
                format!(
                    "error: cannot preserve previous cache '{}': {error}\n",
                    final_dir.display()
                )
            })?;
        }
        if let Err(error) = fs::rename(&staging, &final_dir) {
            if had_final {
                let _ = fs::rename(&backup, &final_dir);
            }
            return Err(format!(
                "error: cannot install cached snapshot '{}': {error}\n",
                final_dir.display()
            ));
        }
        if let Err(error) = write_latest(cache, pointer_bytes) {
            let _ = fs::remove_dir_all(&final_dir);
            if had_final {
                let _ = fs::rename(&backup, &final_dir);
            }
            return Err(error);
        }
        if had_final {
            fs::remove_dir_all(&backup).map_err(|error| {
                format!(
                    "error: cannot remove old cache '{}': {error}\n",
                    backup.display()
                )
            })?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    Ok(final_dir)
}

fn online(cache: &Path, base: &str) -> Result<PathBuf, String> {
    let pointer_url = format!("{base}/v1/latest/manifest.json");
    let pointer_bytes = fetch_static_bytes(&pointer_url)?;
    let pointer = parse_pointer(&pointer_bytes, "published latest pointer", true)?;
    if let Ok(dir) = cached_for_pointer(cache, &pointer) {
        write_latest(cache, &pointer_bytes)?;
        return Ok(dir);
    }
    let files = fetch_files(cache, base, &pointer)?;
    verify_files(&pointer, &files, true)?;
    install_files(cache, &pointer, &pointer_bytes, &files)
}

fn configured_cache(flag: Option<&str>) -> Result<PathBuf, String> {
    if let Some(dir) = flag {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    if let Some(dir) = env::var_os("PRIORA_CACHE_DIR").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = env::var_os("XDG_CACHE_HOME").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir).join("priora"));
    }
    if let Some(home) = env::var_os("HOME").filter(|home| !home.is_empty()) {
        return Ok(PathBuf::from(home).join(".cache/priora"));
    }
    Err("error: no cache directory: set --cache-dir or PRIORA_CACHE_DIR, or set XDG_CACHE_HOME or HOME\n".to_owned())
}

fn configured_base(flag: Option<&str>) -> Result<String, String> {
    let env_url = env::var("PRIORA_SNAPSHOT_BASE_URL").ok();
    configured_base_from(flag, env_url.as_deref())
}

fn configured_base_from(flag: Option<&str>, env_url: Option<&str>) -> Result<String, String> {
    let configured = flag.or(env_url).unwrap_or(DEFAULT_SNAPSHOT_BASE_URL);
    validate_static_bundle_url(configured)
}

fn print_reason(reason: &str) {
    eprint!("{reason}");
    if !reason.ends_with('\n') {
        eprintln!();
    }
}

pub(crate) fn resolve_published_snapshot(
    options: PublishedOptions<'_>,
) -> Result<ResolvedSnapshot, String> {
    let cache = configured_cache(options.cache_dir)?;
    if options.offline {
        let dir = load_cached(&cache).map_err(|error| {
            format!(
                "error: no usable cached snapshot (no cache available): {}\n",
                error.trim().trim_start_matches("error: ")
            )
        })?;
        return Ok(ResolvedSnapshot {
            dir,
            cache,
            base_url: None,
        });
    }
    let base = configured_base(options.base_url)?;
    match online(&cache, &base) {
        Ok(dir) => Ok(ResolvedSnapshot {
            dir,
            cache,
            base_url: Some(base),
        }),
        Err(reason) => match load_cached(&cache) {
            Ok(dir) => {
                print_reason(&reason);
                // The endpoint just failed: do not contact it again for an index.
                Ok(ResolvedSnapshot {
                    dir,
                    cache,
                    base_url: None,
                })
            }
            Err(_) => Err(reason),
        },
    }
}

pub(crate) fn published_snapshot_dir(options: PublishedOptions<'_>) -> Result<PathBuf, String> {
    resolve_published_snapshot(options).map(|snapshot| snapshot.dir)
}

static INDEX_TEMPORARY_COUNTER: AtomicU64 = AtomicU64::new(0);

fn short_error(error: String) -> String {
    error
        .trim()
        .trim_start_matches("error: ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn manifest_index(snapshot_dir: &Path) -> Result<Value, String> {
    let path = snapshot_dir.join("manifest.json");
    let bytes = fs::read(&path).map_err(|error| {
        format!(
            "cannot read snapshot manifest '{}': {error}",
            path.display()
        )
    })?;
    let manifest: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid snapshot manifest: {error}"))?;
    manifest
        .get("files")
        .and_then(|files| files.get(INDEX_FILE))
        .cloned()
        .ok_or_else(|| "snapshot manifest has no search index entry".to_owned())
}

fn check_manifest(
    pointer: &IndexPointer,
    bytes: &[u8],
    rows: usize,
    entry: &Value,
) -> Result<(), String> {
    let text = |name| entry.get(name).and_then(Value::as_str).unwrap_or("");
    if text("format") != INDEX_FORMAT || pointer.format != INDEX_FORMAT {
        return Err("unsupported search index format".to_owned());
    }
    if text("index_format_version") != INDEX_VERSION {
        return Err(format!(
            "unsupported snapshot manifest index_format_version '{}'",
            text("index_format_version")
        ));
    }
    let expected = hex_digest(bytes);
    if !text("sha256").eq_ignore_ascii_case(&pointer.sha256)
        || !expected.eq_ignore_ascii_case(&pointer.sha256)
    {
        return Err(
            "snapshot manifest search index sha256 does not match the pointer or file".to_owned(),
        );
    }
    if entry.get("rows").and_then(Value::as_u64) != Some(rows as u64) {
        return Err("snapshot manifest search index row count mismatch".to_owned());
    }
    Ok(())
}

fn install_index(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if fs::read(path).is_ok_and(|current| current == bytes) {
        return Ok(());
    }
    let temporary = path.with_file_name(format!(
        ".search-index.parquet.{}.{}.tmp",
        std::process::id(),
        INDEX_TEMPORARY_COUNTER.fetch_add(1, AtomicOrdering::Relaxed)
    ));
    let result = fs::write(&temporary, bytes).and_then(|_| fs::rename(&temporary, path));
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "cannot install cached search index '{}': {error}",
            path.display()
        ));
    }
    Ok(())
}

fn load_index(
    snapshot: &ResolvedSnapshot,
    pointer: &IndexPointer,
) -> Result<Vec<TableRow>, String> {
    if snapshot.dir.file_name().and_then(|id| id.to_str()) != Some(pointer.snapshot_id.as_str()) {
        return Err("search index pointer does not match the cached snapshot".to_owned());
    }
    if pointer.index_format_version != INDEX_VERSION {
        return Err(format!(
            "unsupported index_format_version '{}'",
            pointer.index_format_version
        ));
    }
    if pointer.format != INDEX_FORMAT {
        return Err(format!(
            "unsupported search index format '{}'",
            pointer.format
        ));
    }
    if pointer.sha256.len() != 64 || !pointer.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("pointer has an invalid search index sha256".to_owned());
    }

    let path = snapshot.dir.join(INDEX_FILE);
    let on_disk = fs::read(&path).ok();
    let matching = on_disk
        .as_ref()
        .filter(|bytes| hex_digest(bytes).eq_ignore_ascii_case(&pointer.sha256));
    let bytes = if let Some(bytes) = matching {
        bytes.clone()
    } else {
        let Some(base) = snapshot.base_url.as_deref() else {
            return Err(if on_disk.is_some() {
                "cached search index sha256 does not match the pointer".to_owned()
            } else {
                "listed search index is not cached and no endpoint is available".to_owned()
            });
        };
        let url = format!("{base}/v1/{}/{INDEX_FILE}", pointer.snapshot_path);
        let fetched = fetch_static_bytes(&url).map_err(short_error)?;
        let actual = hex_digest(&fetched);
        if !actual.eq_ignore_ascii_case(&pointer.sha256) {
            return Err(format!(
                "search index sha256 mismatch: expected {}, got {actual}",
                pointer.sha256
            ));
        }
        fetched
    };

    let manifest = manifest_index(&snapshot.dir)?;
    let rows = parse_index(&bytes).map_err(short_error)?;
    check_manifest(pointer, &bytes, rows.len(), &manifest)?;
    install_index(&path, &bytes)?;
    Ok(rows)
}

fn index_notice(reason: &str) {
    eprintln!(
        "notice: search index not used: {}",
        reason.split_whitespace().collect::<Vec<_>>().join(" ")
    );
}

pub(crate) fn ask_search_published(options: PublishedOptions<'_>) -> Result<String, String> {
    let snapshot = resolve_published_snapshot(options)?;
    let Some(pointer) = cached_index_pointer(&snapshot.cache)? else {
        return ask_search_parquet_dir(&snapshot.dir.to_string_lossy());
    };
    let answer = load_index(&snapshot, &pointer).and_then(|rows| {
        let conflicts_path: PathBuf = snapshot.dir.join("conflicts.parquet");
        let conflicts = read_table(&conflicts_path.to_string_lossy())?;
        let skipped = read_skipped_table(&snapshot.dir.to_string_lossy())?;
        render_index_answer(&rows, &conflicts, &skipped)
    });
    match answer {
        Ok(answer) => Ok(answer),
        Err(reason) => {
            let _ = fs::remove_file(snapshot.dir.join(INDEX_FILE));
            index_notice(&short_error(reason));
            ask_search_parquet_dir(&snapshot.dir.to_string_lossy())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{configured_base_from, numeric_version_cmp, DEFAULT_SNAPSHOT_BASE_URL};
    use std::cmp::Ordering;

    #[test]
    fn default_snapshot_base_url_is_real_endpoint() {
        assert_eq!(DEFAULT_SNAPSHOT_BASE_URL, "https://snapshots.edgesentry.io");
        assert!(!DEFAULT_SNAPSHOT_BASE_URL.contains(".invalid"));
    }

    #[test]
    fn configured_base_from_preserves_override_precedence() {
        assert_eq!(
            configured_base_from(None, None).as_deref(),
            Ok("https://snapshots.edgesentry.io")
        );
        assert_eq!(
            configured_base_from(None, Some("https://env.example.org/")).as_deref(),
            Ok("https://env.example.org")
        );
        assert_eq!(
            configured_base_from(
                Some("https://flag.example.org/"),
                Some("https://env.example.org"),
            )
            .as_deref(),
            Ok("https://flag.example.org")
        );
    }

    #[test]
    fn numeric_dotted_versions_compare_by_components() {
        assert_eq!(numeric_version_cmp("0.1.5", "99.0.0"), Some(Ordering::Less));
        assert_eq!(numeric_version_cmp("1.2", "1.2.0"), Some(Ordering::Equal));
        assert_eq!(
            numeric_version_cmp("1.10.0", "1.9.9"),
            Some(Ordering::Greater)
        );
        assert_eq!(numeric_version_cmp("01.002", "1.2"), Some(Ordering::Equal));
        assert_eq!(numeric_version_cmp("1.2", "1.x"), None);
        assert_eq!(numeric_version_cmp("1..2", "1.2"), None);
    }
}
