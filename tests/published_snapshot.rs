use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use priora::parquet::{
    read_table, table_with_named_columns, table_with_production_columns_named, write_table,
};
use priora::sha256::hex_digest;
use serde_json::Value;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-published-{}-{}-{tag}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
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

struct StaticServer {
    addr: String,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl StaticServer {
    fn start(root: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local static server");
        listener.set_nonblocking(true).expect("nonblocking server");
        let addr = listener.local_addr().expect("server address").to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::clone(&stop);
        let log = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => serve_one(stream, &root, &log),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            stop,
            requests,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("request log").clone()
    }

    fn clear_requests(&self) {
        self.requests.lock().expect("request log").clear();
    }
}

impl Drop for StaticServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_one(mut stream: TcpStream, root: &Path, log: &Arc<Mutex<Vec<String>>>) {
    let _ = stream.set_nonblocking(false);
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request = String::new();
    if reader.read_line(&mut request).unwrap_or(0) == 0 {
        return;
    }
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" || header == "\n" {
            break;
        }
    }
    let target = request.split_whitespace().nth(1).unwrap_or("").to_owned();
    log.lock().expect("request log").push(target.clone());
    let relative = target.trim_start_matches('/');
    let valid = !relative.is_empty()
        && !relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if request.starts_with("GET ") && valid {
        if let Ok(bytes) = fs::read(root.join(relative)) {
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(&bytes);
            return;
        }
    }
    let _ = write!(
        stream,
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
}

fn fixture(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(name)
        .display()
        .to_string()
}

fn intent() -> String {
    fixture("intents/datasets_using_robot.json")
}

fn priora_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_priora"));
    for key in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "PRIORA_SNAPSHOT_BASE_URL",
        "PRIORA_CACHE_DIR",
    ] {
        command.env_remove(key);
    }
    command
}

fn priora(args: &[&str]) -> Output {
    priora_command().args(args).output().expect("run priora")
}

fn success(output: Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "unexpected stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(
        output.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty(), "failed query wrote stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(needle), "missing {needle:?}:\n{stderr}");
}

fn query(base: &str, cache: &Path, offline: bool) -> Output {
    let cache = cache.display().to_string();
    let intent = intent();
    let mut args = vec!["query", "--base-url", base, "--cache-dir", &cache];
    if offline {
        args.push("--offline");
    }
    args.push(&intent);
    priora(&args)
}

fn publish(temp: &TempDir) -> (PathBuf, StaticServer) {
    let remote = temp.0.join("remote");
    success(priora(&[
        "publish-layout",
        &fixture("fixtures/bundles/so101-search"),
        &remote.display().to_string(),
    ]));
    let server = StaticServer::start(remote.clone());
    (remote, server)
}

fn pointer_path(root: &Path) -> PathBuf {
    root.join("v1/latest/manifest.json")
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("JSON file")).expect("valid JSON")
}

fn write_json(path: &Path, doc: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(doc).expect("serialize JSON");
    bytes.push(b'\n');
    fs::write(path, &bytes).expect("write JSON");
    bytes
}

fn edit_pointer(root: &Path, edit: impl FnOnce(&mut Value)) {
    let path = pointer_path(root);
    let mut pointer = read_json(&path);
    edit(&mut pointer);
    write_json(&path, &pointer);
}

fn remote_snapshot(root: &Path) -> PathBuf {
    let pointer = read_json(&pointer_path(root));
    root.join("v1")
        .join(pointer["snapshot_path"].as_str().expect("snapshot path"))
}

fn cached_snapshot(cache: &Path) -> PathBuf {
    let pointer = read_json(&cache.join("v1/latest.json"));
    cache
        .join("v1")
        .join(pointer["snapshot_path"].as_str().expect("snapshot path"))
}

fn tree_bytes(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn visit(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).expect("read tree") {
            let entry = entry.expect("tree entry");
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if entry.file_type().expect("file type").is_dir() {
                visit(&entry.path(), &format!("{name}/"), out);
            } else {
                out.insert(name, fs::read(entry.path()).expect("tree bytes"));
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, "", &mut out);
    out
}

fn assert_no_staging(cache: &Path) {
    let snapshots = cache.join("v1/snapshots");
    if let Ok(entries) = fs::read_dir(snapshots) {
        for entry in entries {
            let name = entry.expect("snapshot entry").file_name();
            assert!(
                !name.to_string_lossy().starts_with(".tmp-"),
                "stale staging directory: {name:?}"
            );
        }
    }
}

fn local_rows() -> String {
    success(priora(&[
        "query",
        &fixture("fixtures/bundles/so101-search"),
        &intent(),
    ]))
}

#[test]
fn fresh_cache_matches_local_and_offline_reuses_it_without_requests() {
    let temp = TempDir::new("fresh");
    let (_remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    let expected = local_rows();
    assert_eq!(success(query(&server.url(), &cache, false)), expected);
    assert_eq!(server.requests().len(), 5);
    assert!(server
        .requests()
        .iter()
        .all(|path| path.starts_with("/v1/")));
    assert!(!server
        .requests()
        .iter()
        .any(|path| path.ends_with("/search-index.parquet")));
    server.clear_requests();
    assert_eq!(success(query(&server.url(), &cache, true)), expected);
    assert!(server.requests().is_empty());
}

#[test]
fn offline_without_cache_exits_two() {
    let temp = TempDir::new("offline-empty");
    let cache = temp.0.join("missing-cache");
    failure(
        &query("http://127.0.0.1:9", &cache, true),
        "no usable cached snapshot",
    );
    assert!(!cache.join("v1/latest.json").exists());
}

#[test]
fn checksum_failure_preserves_previous_cache_and_writes_none_without_one() {
    let temp = TempDir::new("checksum");
    let (remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    let expected = success(query(&server.url(), &cache, false));
    let snapshot = cached_snapshot(&cache);
    let before_snapshot = tree_bytes(&snapshot);
    let before_latest = fs::read(cache.join("v1/latest.json")).expect("latest");

    let served_table = remote_snapshot(&remote).join("nodes.parquet");
    let mut tampered = fs::read(&served_table).expect("served table");
    tampered.push(0);
    let tampered_hash = hex_digest(&tampered);
    fs::write(&served_table, tampered).expect("tamper served table");
    edit_pointer(&remote, |pointer| {
        pointer["files"]["nodes.parquet"]["sha256"] = Value::String(tampered_hash);
    });

    let output = query(&server.url(), &cache, false);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    assert!(String::from_utf8_lossy(&output.stderr).contains("sha256 mismatch"));
    assert_eq!(tree_bytes(&snapshot), before_snapshot);
    assert_eq!(
        fs::read(cache.join("v1/latest.json")).expect("latest"),
        before_latest
    );
    assert_no_staging(&cache);

    let empty = temp.0.join("empty-cache");
    failure(&query(&server.url(), &empty, false), "sha256 mismatch");
    assert!(!empty.join("v1/latest.json").exists());
    let id = remote_snapshot(&remote)
        .file_name()
        .expect("snapshot id")
        .to_owned();
    assert!(!empty.join("v1/snapshots").join(id).exists());
    assert_no_staging(&empty);
}

#[test]
fn incompatible_version_reports_update_and_keeps_previous_cache() {
    let temp = TempDir::new("version");
    let (remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    let expected = success(query(&server.url(), &cache, false));
    let snapshot = cached_snapshot(&cache);
    let before_snapshot = tree_bytes(&snapshot);
    let before_latest = fs::read(cache.join("v1/latest.json")).expect("latest");
    edit_pointer(&remote, |pointer| {
        pointer["min_priora_version"] = Value::String("99.0.0".to_owned());
    });
    let update = "this snapshot needs priora >= 99.0.0; update priora";

    let output = query(&server.url(), &cache, false);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    assert!(String::from_utf8_lossy(&output.stderr).contains(update));
    assert_eq!(tree_bytes(&snapshot), before_snapshot);
    assert_eq!(
        fs::read(cache.join("v1/latest.json")).expect("latest"),
        before_latest
    );

    let empty = temp.0.join("empty-cache");
    failure(&query(&server.url(), &empty, false), update);
    assert!(!empty.exists(), "incompatible pointer must write no cache");
}

#[test]
fn schema_hash_must_be_well_formed_but_may_differ_within_major_one() {
    let temp = TempDir::new("schema");
    let (remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    edit_pointer(&remote, |pointer| {
        pointer["schema_version"] = Value::String("schema-sha256:nope".to_owned());
    });
    failure(&query(&server.url(), &cache, false), "INCOMPATIBLE");
    assert_eq!(server.requests(), vec!["/v1/latest/manifest.json"]);

    edit_pointer(&remote, |pointer| {
        pointer["schema_version"] = Value::String(format!("schema-sha256:{}", "0".repeat(64)));
    });
    let output = query(&server.url(), &cache, false);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), local_rows());
    assert!(String::from_utf8_lossy(&output.stderr).contains("schema differs"));
}

#[test]
fn additive_published_columns_and_kinds_query_but_bundle_validation_still_rejects() {
    let temp = TempDir::new("additive");
    let (remote, server) = publish(&temp);
    let snapshot = remote_snapshot(&remote);
    let nodes_path = snapshot.join("nodes.parquet");
    let mut rows = read_table(&nodes_path.display().to_string()).expect("nodes");
    for row in &mut rows {
        row.push(("future_property".to_owned(), Some("additive".to_owned())));
    }
    let mut extra = rows[0].clone();
    for (name, value) in &mut extra {
        match name.as_str() {
            "id" => *value = Some("future-node".to_owned()),
            "kind" => *value = Some("FutureKind".to_owned()),
            _ => {}
        }
    }
    rows.push(extra);
    let columns = rows[0]
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let table = table_with_production_columns_named("nodes.parquet", &columns, &rows)
        .expect("additive table");
    write_table(&nodes_path.display().to_string(), &table).expect("rewrite nodes");
    let nodes_hash = hex_digest(&fs::read(&nodes_path).expect("nodes bytes"));

    let snapshot_manifest_path = snapshot.join("manifest.json");
    let mut snapshot_manifest = read_json(&snapshot_manifest_path);
    snapshot_manifest["files"]["nodes.parquet"]["sha256"] = Value::String(nodes_hash.clone());
    snapshot_manifest["files"]["nodes.parquet"]["rows"] = Value::from(rows.len());
    let snapshot_bytes = write_json(&snapshot_manifest_path, &snapshot_manifest);
    edit_pointer(&remote, |pointer| {
        pointer["files"]["manifest.json"]["sha256"] = Value::String(hex_digest(&snapshot_bytes));
        pointer["files"]["nodes.parquet"]["sha256"] = Value::String(nodes_hash);
    });

    let cache = temp.0.join("cache");
    assert_eq!(success(query(&server.url(), &cache, false)), local_rows());
    let rejected = priora(&[
        "bundle",
        &snapshot.display().to_string(),
        &temp.0.join("new-bundle").display().to_string(),
        "additive-test",
    ]);
    failure(&rejected, "future_property");
}

#[test]
fn other_major_is_refused_without_any_request_outside_v1() {
    let temp = TempDir::new("major");
    let (remote, server) = publish(&temp);
    edit_pointer(&remote, |pointer| {
        pointer["data_format_major"] = Value::String("2".to_owned());
    });
    failure(
        &query(&server.url(), &temp.0.join("cache"), false),
        "data_format_major '2'",
    );
    let requests = server.requests();
    assert_eq!(requests, vec!["/v1/latest/manifest.json"]);
    assert!(requests.iter().all(|path| path.starts_with("/v1/")));
    assert!(!requests.iter().any(|path| path.starts_with("/v2/")));
}

#[test]
fn corrupt_cached_file_is_unusable_offline() {
    let temp = TempDir::new("corrupt-cache");
    let (_remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    success(query(&server.url(), &cache, false));
    let table = cached_snapshot(&cache).join("nodes.parquet");
    let mut bytes = fs::read(&table).expect("cached table");
    bytes.push(0);
    fs::write(table, bytes).expect("corrupt cache");
    server.clear_requests();
    failure(
        &query(&server.url(), &cache, true),
        "no usable cached snapshot",
    );
    assert!(server.requests().is_empty());
}

#[test]
fn up_to_date_online_cache_downloads_only_the_pointer() {
    let temp = TempDir::new("up-to-date");
    let (_remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    let expected = success(query(&server.url(), &cache, false));
    server.clear_requests();
    assert_eq!(success(query(&server.url(), &cache, false)), expected);
    assert_eq!(server.requests(), vec!["/v1/latest/manifest.json"]);
}

#[test]
fn default_endpoint_targets_real_url_and_overrides_win_in_order() {
    let temp = TempDir::new("default-endpoint");
    let cache = temp.0.join("cache");
    let bin_dir = temp.0.join("bin");
    fs::create_dir(&bin_dir).expect("create fake bin dir");
    let log_path = temp.0.join("curl-args.txt");
    let fake_curl = bin_dir.join("curl");
    fs::write(
        &fake_curl,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\nexit 22\n",
            log_path.display()
        ),
    )
    .expect("write fake curl");
    #[cfg(unix)]
    fs::set_permissions(&fake_curl, fs::Permissions::from_mode(0o755)).expect("chmod fake curl");

    let output = priora_command()
        .env("PATH", &bin_dir)
        .args([
            "query",
            "--cache-dir",
            &cache.display().to_string(),
            &intent(),
        ])
        .output()
        .expect("run priora");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("placeholder") && !stderr.contains("no published snapshot endpoint"),
        "unexpected placeholder error:\n{stderr}"
    );
    let curl_args = fs::read_to_string(&log_path).expect("fake curl should be invoked");
    assert!(
        curl_args.contains("https://snapshots.edgesentry.io/v1/latest/manifest.json"),
        "expected default endpoint in curl args:\n{curl_args}"
    );
    assert!(
        !curl_args.contains(".invalid"),
        "unexpected .invalid in curl args:\n{curl_args}"
    );
    assert!(!cache.exists());

    // PRIORA_SNAPSHOT_BASE_URL overrides compiled-in default, and --base-url overrides env.
    let (_remote, server) = publish(&temp);
    let env_cache = temp.0.join("env-cache");
    let env_output = priora_command()
        .env("PRIORA_SNAPSHOT_BASE_URL", server.url())
        .args([
            "query",
            "--cache-dir",
            &env_cache.display().to_string(),
            &intent(),
        ])
        .output()
        .expect("run priora with env override");
    let expected = success(env_output);

    server.clear_requests();
    let flag_cache = temp.0.join("flag-cache");
    let flag_output = priora_command()
        .env(
            "PRIORA_SNAPSHOT_BASE_URL",
            "https://env-should-not-win.invalid",
        )
        .args([
            "query",
            "--base-url",
            &server.url(),
            "--cache-dir",
            &flag_cache.display().to_string(),
            &intent(),
        ])
        .output()
        .expect("run priora with --base-url override");
    assert_eq!(success(flag_output), expected);
    assert!(!server.requests().is_empty());

    for subcommand in ["query", "ask-search"] {
        let help = success(priora(&[subcommand, "--help"]));
        assert!(help.contains("https://snapshots.edgesentry.io"));
        assert!(!help.contains("placeholder"));
        assert!(!help.contains("priora-snapshots.invalid"));
    }
}

#[test]
fn one_positional_explain_needs_no_endpoint_and_local_form_rejects_published_flags() {
    let temp = TempDir::new("explain");
    let cache = temp.0.join("cache");
    let output = Command::new(env!("CARGO_BIN_EXE_priora"))
        .env("PATH", "")
        .env_remove("PRIORA_SNAPSHOT_BASE_URL")
        .env_remove("PRIORA_CACHE_DIR")
        .args([
            "query",
            "--explain",
            "--cache-dir",
            &cache.display().to_string(),
            &intent(),
        ])
        .output()
        .expect("run priora");
    let published_explain = success(output);
    let local_explain = success(priora(&[
        "query",
        "--explain",
        &fixture("fixtures/bundles/so101-search"),
        &intent(),
    ]));
    assert_eq!(published_explain, local_explain);
    assert!(!cache.exists());
    failure(
        &priora(&[
            "query",
            "--offline",
            &fixture("fixtures/bundles/so101-search"),
            &intent(),
        ]),
        "two-positional query is local-only",
    );
}

fn edit_snapshot_manifest(root: &Path, edit: impl FnOnce(&mut Value)) {
    let path = remote_snapshot(root).join("manifest.json");
    let mut doc = read_json(&path);
    edit(&mut doc);
    let bytes = write_json(&path, &doc);
    edit_pointer(root, |pointer| {
        pointer["files"]["manifest.json"]["sha256"] = Value::String(hex_digest(&bytes));
    });
}

fn rewrite_table_hashes(root: &Path) {
    let snapshot = remote_snapshot(root);
    let mut snapshot_manifest = read_json(&snapshot.join("manifest.json"));
    for name in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        let hash = hex_digest(&fs::read(snapshot.join(name)).expect("table bytes"));
        snapshot_manifest["files"][name]["sha256"] = Value::String(hash);
    }
    let snapshot_bytes = write_json(&snapshot.join("manifest.json"), &snapshot_manifest);
    edit_pointer(root, |pointer| {
        pointer["files"]["manifest.json"]["sha256"] = Value::String(hex_digest(&snapshot_bytes));
        for name in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
            let hash = hex_digest(&fs::read(snapshot.join(name)).expect("table bytes"));
            pointer["files"][name]["sha256"] = Value::String(hash);
        }
    });
}

#[test]
fn snapshot_manifest_compatibility_is_enforced_like_the_pointer() {
    let update = "this snapshot needs priora >= 99.0.0; update priora";

    let temp = TempDir::new("manifest-version");
    let (remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    let expected = success(query(&server.url(), &cache, false));
    let snapshot = cached_snapshot(&cache);
    let before_snapshot = tree_bytes(&snapshot);
    let before_latest = fs::read(cache.join("v1/latest.json")).expect("latest");
    edit_snapshot_manifest(&remote, |manifest| {
        manifest["min_priora_version"] = Value::String("99.0.0".to_owned());
    });

    let output = query(&server.url(), &cache, false);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(update),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(tree_bytes(&snapshot), before_snapshot);
    assert_eq!(
        fs::read(cache.join("v1/latest.json")).expect("latest"),
        before_latest
    );
    assert_no_staging(&cache);

    let empty = temp.0.join("empty-cache");
    failure(&query(&server.url(), &empty, false), update);
    assert!(!empty.join("v1/latest.json").exists());
    assert_no_staging(&empty);

    let temp = TempDir::new("manifest-schema");
    let (remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    success(query(&server.url(), &cache, false));
    edit_snapshot_manifest(&remote, |manifest| {
        manifest["schema_version"] = Value::String("schema-sha256:nope".to_owned());
    });
    let before_latest = fs::read(cache.join("v1/latest.json")).expect("latest");
    let output = query(&server.url(), &cache, false);
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stderr).contains("INCOMPATIBLE"));
    assert_eq!(
        fs::read(cache.join("v1/latest.json")).expect("latest"),
        before_latest
    );
    let empty = temp.0.join("empty-cache");
    failure(&query(&server.url(), &empty, false), "INCOMPATIBLE");
    assert!(!empty.join("v1/latest.json").exists());

    let temp = TempDir::new("manifest-major");
    let (remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    success(query(&server.url(), &cache, false));
    server.clear_requests();
    edit_snapshot_manifest(&remote, |manifest| {
        manifest["data_format_major"] = Value::String("2".to_owned());
    });
    let output = query(&server.url(), &cache, false);
    assert_eq!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unsupported") && stderr.contains("data_format_major '2'"),
        "stderr:\n{stderr}"
    );
    let empty = temp.0.join("empty-cache");
    failure(
        &query(&server.url(), &empty, false),
        "data_format_major '2'",
    );
    assert!(!empty.join("v1/latest.json").exists());
    let requests = server.requests();
    assert!(requests.iter().all(|path| path.starts_with("/v1/")));
    assert!(!requests.iter().any(|path| path.starts_with("/v2/")));
}

#[test]
fn stale_cache_downloads_only_files_whose_checksum_changed() {
    let temp = TempDir::new("incremental");
    let (remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    success(query(&server.url(), &cache, false));

    let edges = remote_snapshot(&remote).join("edges.parquet");
    let mut rows = read_table(&edges.display().to_string()).expect("edges");
    let source = rows
        .iter_mut()
        .flat_map(|row| row.iter_mut())
        .find(|(name, _)| name == "asserting_source")
        .and_then(|(_, value)| value.as_mut())
        .expect("asserting_source");
    source.push_str("-next");
    let columns = rows[0]
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let table = table_with_production_columns_named("edges.parquet", &columns, &rows)
        .expect("rewritten edges");
    write_table(&edges.display().to_string(), &table).expect("rewrite edges");
    rewrite_table_hashes(&remote);

    server.clear_requests();
    let output = query(&server.url(), &cache, false);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.requests();
    assert!(
        requests.contains(&"/v1/latest/manifest.json".to_owned()),
        "requests: {requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|path| path.ends_with("/manifest.json") && path.contains("/snapshots/")),
        "requests: {requests:?}"
    );
    assert!(
        requests.iter().any(|path| path.ends_with("/edges.parquet")),
        "requests: {requests:?}"
    );
    assert!(
        !requests.iter().any(|path| path.ends_with("/nodes.parquet")),
        "unchanged nodes.parquet was re-fetched: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|path| path.ends_with("/conflicts.parquet")),
        "unchanged conflicts.parquet was re-fetched: {requests:?}"
    );
    assert_no_staging(&cache);
}

fn recorded_h1_remote(temp: &TempDir) -> PathBuf {
    let remote = temp.0.join("remote");
    let snapshot = remote.join("v1/snapshots/so101-search");
    fs::create_dir_all(remote.join("v1/latest")).expect("latest dir");
    fs::create_dir_all(&snapshot).expect("snapshot dir");
    fs::copy(
        fixture("tests/golden/publish_layout/v1/latest/manifest.json"),
        remote.join("v1/latest/manifest.json"),
    )
    .expect("copy recorded pointer");
    fs::copy(
        fixture("tests/golden/publish_layout/v1/snapshots/so101-search/manifest.json"),
        snapshot.join("manifest.json"),
    )
    .expect("copy recorded snapshot manifest");
    for name in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        fs::copy(
            fixture(&format!("fixtures/bundles/so101-search/{name}")),
            snapshot.join(name),
        )
        .expect("copy recorded table");
    }
    remote
}

#[test]
fn recorded_h1_tree_schema_query_and_offline_reuse() {
    let temp = TempDir::new("recorded-h1");
    let remote = recorded_h1_remote(&temp);
    let server = StaticServer::start(remote);
    let cache = temp.0.join("cache");
    let schema = success(priora(&["schema"]));
    let expected_schema =
        fs::read_to_string(fixture("tests/golden/schema/committed.json")).expect("schema golden");
    assert_eq!(schema, expected_schema);
    let expected = local_rows();
    assert_eq!(success(query(&server.url(), &cache, false)), expected);
    assert!(server
        .requests()
        .contains(&"/v1/latest/manifest.json".to_owned()));
    assert!(cache.join("v1/latest.json").exists());
    server.clear_requests();
    assert_eq!(success(query(&server.url(), &cache, true)), expected);
    assert!(server.requests().is_empty());
}

#[test]
fn published_skipped_sidecar_is_fetched_verified_cached_and_answered() {
    use priora::skipped::{write_skipped_table, SkipReason, SkippedCandidate};

    let temp = TempDir::new("skipped-sidecar");
    let bundle = temp.0.join("bundle");
    fs::create_dir(&bundle).expect("bundle directory");
    for entry in fs::read_dir(fixture("fixtures/bundles/so101-search")).expect("fixture bundle") {
        let entry = entry.expect("fixture bundle entry");
        fs::copy(entry.path(), bundle.join(entry.file_name())).expect("copy bundle file");
    }
    let skip = SkippedCandidate::new(
        "org/published-skip",
        "https://github.com/org/published-skip",
        SkipReason::UnsupportedRepoType,
    )
    .expect("valid skipped candidate");
    write_skipped_table(bundle.to_str().expect("UTF-8 bundle"), &[skip]).expect("write sidecar");
    let expected_sidecar = fs::read(bundle.join("skipped.parquet")).expect("bundle sidecar");
    let remote = temp.0.join("remote");
    success(priora(&[
        "publish-layout",
        bundle.to_str().expect("UTF-8 bundle"),
        remote.to_str().expect("UTF-8 remote"),
    ]));
    let server = StaticServer::start(remote);
    let cache = temp.0.join("cache");
    assert_eq!(success(query(&server.url(), &cache, false)), local_rows());
    assert_eq!(
        server.requests().len(),
        6,
        "pointer, manifest, and four tables"
    );
    assert!(server
        .requests()
        .iter()
        .any(|request| request.ends_with("/skipped.parquet")));
    let cached = cached_snapshot(&cache);
    assert_eq!(
        fs::read(cached.join("skipped.parquet")).expect("cached sidecar"),
        expected_sidecar
    );
    let answer = success(priora(&[
        "ask-search",
        cached.to_str().expect("UTF-8 cache"),
    ]));
    assert!(answer
        .ends_with("Skipped during collection:\n  org/published-skip  unsupported_repo_type\n"));
    server.clear_requests();
    assert_eq!(success(query(&server.url(), &cache, true)), local_rows());
    assert!(server.requests().is_empty());
}

#[test]
fn published_snapshot_query_rows_include_unresolved_conflict_ids() {
    let temp = TempDir::new("reserved-key");
    let (_remote, server) = publish(&temp);
    let cache = temp.0.join("cache");
    let stdout = success(query(&server.url(), &cache, false));
    let rows: Vec<Value> = serde_json::from_str(stdout.trim()).expect("JSON rows");
    assert!(!rows.is_empty(), "published query should return rows");
    for row in &rows {
        assert!(
            row.get("unresolved_conflict_ids")
                .is_some_and(Value::is_array),
            "published query rows must include unresolved_conflict_ids: {row}"
        );
    }
}

fn write_zero_row_skipped(path: &Path, columns: &[&str]) {
    let table = table_with_named_columns(columns, &[]);
    write_table(path.to_str().expect("UTF-8 skipped path"), &table).expect("write skipped");
}

fn publish_zero_row_skipped_tree(temp: &TempDir) -> PathBuf {
    let bundle = temp.0.join("bundle");
    fs::create_dir(&bundle).expect("bundle directory");
    for entry in fs::read_dir(fixture("fixtures/bundles/so101-search")).expect("fixture bundle") {
        let entry = entry.expect("fixture bundle entry");
        fs::copy(entry.path(), bundle.join(entry.file_name())).expect("copy bundle file");
    }
    write_zero_row_skipped(
        &bundle.join("skipped.parquet"),
        &["id", "source_url", "reason"],
    );
    let remote = temp.0.join("remote");
    success(priora(&[
        "publish-layout",
        bundle.to_str().expect("UTF-8 bundle"),
        remote.to_str().expect("UTF-8 remote"),
    ]));
    remote
}

fn replace_zero_row_skipped(remote: &Path, columns: &[&str]) {
    let snapshot = remote_snapshot(remote);
    let path = snapshot.join("skipped.parquet");
    write_zero_row_skipped(&path, columns);
    let bytes = fs::read(&path).expect("replaced sidecar");
    let hash = hex_digest(&bytes);
    let mut snapshot_manifest = read_json(&snapshot.join("manifest.json"));
    snapshot_manifest["files"]["skipped.parquet"]["sha256"] = Value::String(hash.clone());
    snapshot_manifest["files"]["skipped.parquet"]["rows"] = Value::from(0_u64);
    let snapshot_bytes = write_json(&snapshot.join("manifest.json"), &snapshot_manifest);
    edit_pointer(remote, |pointer| {
        pointer["files"]["manifest.json"]["sha256"] = Value::String(hex_digest(&snapshot_bytes));
        pointer["files"]["skipped.parquet"]["sha256"] = Value::String(hash);
    });
}

#[test]
fn zero_row_skipped_sidecar_schema_is_checked_before_caching() {
    let valid = TempDir::new("skipped-zero-valid");
    let remote = publish_zero_row_skipped_tree(&valid);
    let server = StaticServer::start(remote);
    let cache = valid.0.join("cache");
    assert_eq!(success(query(&server.url(), &cache, false)), local_rows());
    let cached = cached_snapshot(&cache);
    assert!(cached.join("skipped.parquet").exists());
    let answer = success(priora(&[
        "ask-search",
        cached.to_str().expect("UTF-8 cache"),
    ]));
    assert!(
        !answer.contains("Skipped during collection"),
        "a valid zero-row sidecar must not add a skipped section:\n{answer}"
    );
    assert_no_staging(&cache);

    for (tag, columns) in [
        ("missing-column", &["id", "reason"] as &[&str]),
        (
            "extra-column",
            &["id", "source_url", "reason", "extra"] as &[&str],
        ),
        (
            "reordered-columns",
            &["reason", "id", "source_url"] as &[&str],
        ),
    ] {
        let temp = TempDir::new(tag);
        let remote = publish_zero_row_skipped_tree(&temp);
        replace_zero_row_skipped(&remote, columns);
        let server = StaticServer::start(remote);
        let cache = temp.0.join("cache");
        failure(
            &query(&server.url(), &cache, false),
            "expected columns id, source_url, reason in that order",
        );
        assert!(
            !cache.join("v1/latest.json").exists(),
            "{tag}: latest pointer was written to the cache"
        );
        assert!(
            !cache.join("v1/snapshots/so101-search").exists(),
            "{tag}: snapshot was cached"
        );
        assert_no_staging(&cache);
    }
}
