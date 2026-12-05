use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use parquet::data_type::{ByteArray, ByteArrayType};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::SerializedFileReader;
use parquet::file::writer::SerializedFileWriter;
use parquet::record::reader::RowIter;
use parquet::record::Field;
use parquet::schema::parser::parse_message_type;
use priora::sha256::hex_digest;
use serde_json::Value;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
type Row = Vec<(String, Option<String>)>;

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-search-index-{}-{}-{tag}",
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
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local server");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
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
    fn clear(&self) {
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

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(name)
}

fn priora(args: &[&str]) -> Output {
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
    command.args(args).output().expect("run priora")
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
    String::from_utf8(output.stdout).expect("UTF-8 stdout")
}

fn local_answer(dir: &Path) -> String {
    success(priora(&["ask-search", dir.to_str().expect("UTF-8 path")]))
}

fn publish(bundle: &Path, remote: &Path) {
    success(priora(&[
        "publish-layout",
        bundle.to_str().expect("UTF-8 bundle"),
        remote.to_str().expect("UTF-8 remote"),
    ]));
}

fn ask(base: &str, cache: &Path, offline: bool) -> Output {
    let cache = cache.display().to_string();
    let mut args = vec!["ask-search", "--base-url", base, "--cache-dir", &cache];
    if offline {
        args.push("--offline");
    }
    priora(&args)
}

fn query(base: &str, cache: &Path) -> Output {
    priora(&[
        "query",
        "--base-url",
        base,
        "--cache-dir",
        &cache.display().to_string(),
        fixture("intents/datasets_using_robot.json")
            .to_str()
            .expect("UTF-8 intent"),
    ])
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("JSON bytes")).expect("valid JSON")
}

fn write_json(path: &Path, doc: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(doc).expect("JSON serialization");
    bytes.push(b'\n');
    fs::write(path, &bytes).expect("write JSON");
    bytes
}

fn pointer_path(remote: &Path) -> PathBuf {
    remote.join("v1/latest/manifest.json")
}

fn remote_snapshot(remote: &Path) -> PathBuf {
    let pointer = read_json(&pointer_path(remote));
    remote
        .join("v1")
        .join(pointer["snapshot_path"].as_str().expect("snapshot path"))
}

fn cached_snapshot(cache: &Path) -> PathBuf {
    let pointer = read_json(&cache.join("v1/latest.json"));
    cache
        .join("v1")
        .join(pointer["snapshot_path"].as_str().expect("snapshot path"))
}

fn update_index_hashes(remote: &Path) {
    let snapshot = remote_snapshot(remote);
    let index_hash = hex_digest(&fs::read(snapshot.join("search-index.parquet")).expect("index"));
    let manifest_path = snapshot.join("manifest.json");
    let mut manifest = read_json(&manifest_path);
    manifest["files"]["search-index.parquet"]["sha256"] = Value::String(index_hash.clone());
    let manifest_bytes = write_json(&manifest_path, &manifest);
    let pointer_path = pointer_path(remote);
    let mut pointer = read_json(&pointer_path);
    pointer["files"]["manifest.json"]["sha256"] = Value::String(hex_digest(&manifest_bytes));
    pointer["files"]["search-index.parquet"]["sha256"] = Value::String(index_hash);
    write_json(&pointer_path, &pointer);
}

fn read_rows(path: &Path) -> Vec<Row> {
    let reader = SerializedFileReader::new(fs::File::open(path).expect("open Parquet"))
        .expect("read Parquet");
    RowIter::from_file_into(Box::new(reader))
        .map(|row| {
            row.expect("Parquet row")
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

fn write_rows(path: &Path, rows: &[Row]) {
    let columns = rows[0]
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let fields = columns
        .iter()
        .map(|name| format!("OPTIONAL BYTE_ARRAY {name} (UTF8);"))
        .collect::<Vec<_>>();
    let schema = parse_message_type(&format!("message priora {{ {} }}", fields.join(" ")))
        .expect("Parquet schema");
    let props = WriterProperties::builder()
        .set_compression(parquet::basic::Compression::UNCOMPRESSED)
        .build();
    let file = fs::File::create(path).expect("create Parquet");
    let mut writer =
        SerializedFileWriter::new(file, Arc::new(schema), Arc::new(props)).expect("Parquet writer");
    let mut group = writer.next_row_group().expect("row group");
    for name in columns {
        let mut column = group.next_column().expect("column").expect("column slot");
        let mut batch = Vec::new();
        let mut levels = Vec::new();
        for row in rows {
            match row
                .iter()
                .find(|(column, _)| column == &name)
                .and_then(|(_, value)| value.as_ref())
            {
                Some(text) => {
                    batch.push(ByteArray::from(text.as_str()));
                    levels.push(1);
                }
                None => levels.push(0),
            }
        }
        column
            .typed::<ByteArrayType>()
            .write_batch(&batch, Some(&levels), None)
            .expect("write batch");
        column.close().expect("close column");
    }
    group.close().expect("close group");
    writer.close().expect("close writer");
}

fn cell<'a>(row: &'a Row, name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(column, _)| column == name)
        .and_then(|(_, value)| value.as_deref())
}

fn set(row: &mut Row, name: &str, value: Option<&str>) {
    row.iter_mut()
        .find(|(column, _)| column == name)
        .expect("column")
        .1 = value.map(str::to_owned);
}

fn copy_tables(destination: &Path) {
    fs::create_dir(destination).expect("table copy directory");
    for name in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        fs::copy(
            fixture(&format!("fixtures/bundles/so101-search/{name}")),
            destination.join(name),
        )
        .expect("copy table");
    }
}

#[test]
fn index_content_schema_allowlist_and_local_stray_file() {
    let temp = TempDir::new("content");
    let remote = temp.0.join("remote");
    let bundle = fixture("fixtures/bundles/so101-search");
    publish(&bundle, &remote);
    let rows = read_rows(&remote_snapshot(&remote).join("search-index.parquet"));
    assert_eq!(rows.len(), 13);
    let expected_columns = [
        "id",
        "kind",
        "label",
        "license",
        "source_url",
        "search_section",
        "search_rank",
        "link_relation",
        "derived_from",
        "asserting_source",
        "unresolved_conflicts",
    ];
    assert_eq!(
        rows[0]
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        expected_columns
    );
    let allowlist: Value = serde_json::from_str(include_str!("../ontology/publish-allowlist.json"))
        .expect("allow-list");
    let allowed = allowlist["tables"]["search-index.parquet"]["columns"]
        .as_object()
        .expect("index columns")
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    assert_eq!(
        allowed,
        expected_columns.map(str::to_owned).into_iter().collect()
    );
    assert_eq!(
        allowlist["tables"]["search-index.parquet"]["columns"]["unresolved_conflicts"]["max_len"],
        2048
    );

    for (section, count) in [("linked", 5), ("model", 1), ("unlinked", 4), ("other", 3)] {
        let selected = rows
            .iter()
            .filter(|row| cell(row, "search_section") == Some(section))
            .collect::<Vec<_>>();
        assert_eq!(selected.len(), count, "{section}");
        for (rank, row) in selected.into_iter().enumerate() {
            assert_eq!(
                cell(row, "search_rank"),
                Some(format!("{rank:06}").as_str())
            );
        }
    }
    let ids = |section| {
        rows.iter()
            .filter(|row| cell(row, "search_section") == Some(section))
            .map(|row| cell(row, "id").expect("id"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids("linked"),
        [
            "legalaspro/so101-ros-physical-ai",
            "robotstudio_so101",
            "1006labs/so101-table-clean-mujoco",
            "arash2060/so101-generalist-pretrain-v1",
            "youliangtan/so101-table-cleanup",
        ]
    );
    assert_eq!(
        ids("unlinked"),
        [
            "armnet/armnetbench_v01_lerobot_bimanual_so101",
            "armnet/armnetbench_v01_lerobot_so101",
            "kmg0620/so101_bomb_pick_place_v1",
            "lerobot/svla_so101_pickplace",
        ]
    );
    assert_eq!(
        ids("other"),
        [
            "AgRoboticsResearch/Lerobot_ros2",
            "SO-101",
            "neka-nat/kinpy"
        ]
    );
    let model = rows
        .iter()
        .find(|row| cell(row, "search_section") == Some("model"))
        .expect("model row");
    assert_eq!(cell(model, "id"), Some("DozenDucc/smolvla3"));
    assert_eq!(
        cell(model, "derived_from"),
        Some("youliangtan/so101-table-cleanup")
    );
    assert!(cell(model, "asserting_source")
        .is_some_and(|source| source.starts_with("https://huggingface.co/DozenDucc/smolvla3/")));
    let linked = rows
        .iter()
        .find(|row| cell(row, "id") == Some("1006labs/so101-table-clean-mujoco"))
        .expect("linked dataset");
    assert_eq!(cell(linked, "link_relation"), Some("uses"));
    assert!(
        cell(linked, "asserting_source").is_some_and(|source| source.ends_with("/meta/info.json"))
    );
    let asset = rows
        .iter()
        .find(|row| cell(row, "id") == Some("robotstudio_so101"))
        .expect("linked asset");
    assert_eq!(cell(asset, "link_relation"), Some("describes"));
    assert!(cell(asset, "asserting_source")
        .is_some_and(|source| source.starts_with("https://github.com/google-deepmind/")));

    let stray = temp.0.join("stray");
    copy_tables(&stray);
    fs::write(stray.join("search-index.parquet"), b"not an index").expect("stray index");
    assert_eq!(local_answer(&stray), local_answer(&bundle));
}

#[test]
fn published_answers_match_every_recorded_search_table_set() {
    let temp = TempDir::new("equivalence");
    let names = [
        "so101-search",
        "so101-search-e1",
        "so101-search-snappy",
        "so101-search-hardware-preflight",
        "so101-pinned",
        "live-collected-mixed",
    ];
    for name in names {
        let bundle = fixture(&format!("fixtures/bundles/{name}"));
        let remote = temp.0.join(format!("remote-{name}"));
        publish(&bundle, &remote);
        let server = StaticServer::start(remote);
        let cache = temp.0.join(format!("cache-{name}"));
        let output = ask(&server.url(), &cache, false);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            local_answer(&bundle),
            "{name}"
        );
        assert!(output.status.success(), "{name}");
        assert!(output.stderr.is_empty(), "{name}: {:?}", output.stderr);
        assert!(
            server
                .requests()
                .iter()
                .any(|path| path.ends_with("/search-index.parquet")),
            "{name}"
        );
    }

    let recorded = fixture("fixtures/live-search");
    let bundle = temp.0.join("live-search-bundle");
    success(priora(&[
        "bundle",
        recorded.to_str().expect("UTF-8 recording"),
        bundle.to_str().expect("UTF-8 bundle"),
        "live-search-index-test",
    ]));
    let remote = temp.0.join("remote-live-search");
    publish(&bundle, &remote);
    let server = StaticServer::start(remote);
    let output = ask(&server.url(), &temp.0.join("cache-live-search"), false);
    assert_eq!(success(output), local_answer(&recorded));
    assert!(server
        .requests()
        .iter()
        .any(|path| path.ends_with("/search-index.parquet")));
}

#[test]
fn unresolved_conflict_claims_stay_in_conflicts_and_render_from_the_index() {
    let temp = TempDir::new("conflict");
    let tables = temp.0.join("tables");
    copy_tables(&tables);
    let nodes = read_rows(&tables.join("nodes.parquet"));
    let id = "armnet/armnetbench_v01_lerobot_so101";
    let node = nodes
        .iter()
        .find(|row| cell(row, "id") == Some(id))
        .expect("unlinked dataset");
    let source_url = cell(node, "source_url").expect("source URL").to_owned();
    let info_url = cell(node, "info_json_url").expect("info URL").to_owned();
    let conflict_id = "search-index-unresolved";
    let subject = format!("robot type of {id}");
    let conflict_path = tables.join("conflicts.parquet");
    let mut conflicts = read_rows(&conflict_path);
    for (claim_source, claim_value) in [(&source_url, "SO-101"), (&info_url, "so100_follower")] {
        let mut row = conflicts[0].clone();
        set(&mut row, "conflict_id", Some(conflict_id));
        set(&mut row, "subject", Some(&subject));
        set(&mut row, "status", Some("unresolved"));
        set(&mut row, "claim_value", Some(claim_value));
        set(&mut row, "claim_source_url", Some(claim_source));
        set(
            &mut row,
            "claim_evidence_kind",
            Some("declared_structured_field"),
        );
        set(&mut row, "resolution_rule", None);
        set(&mut row, "resolved_value", None);
        set(&mut row, "resolved_source_url", None);
        conflicts.push(row);
    }
    write_rows(&conflict_path, &conflicts);
    let bundle = temp.0.join("bundle");
    success(priora(&[
        "bundle",
        tables.to_str().expect("UTF-8 tables"),
        bundle.to_str().expect("UTF-8 bundle"),
        "search-index-conflict",
    ]));
    let remote = temp.0.join("remote");
    publish(&bundle, &remote);
    let index = read_rows(&remote_snapshot(&remote).join("search-index.parquet"));
    let flagged = index
        .iter()
        .find(|row| cell(row, "id") == Some(id))
        .expect("flagged index row");
    let pairs: Vec<(String, String)> = serde_json::from_str(
        cell(flagged, "unresolved_conflicts").expect("unresolved conflict flag"),
    )
    .expect("conflict pairs");
    assert_eq!(pairs, [(conflict_id.to_owned(), subject.clone())]);

    let expected = local_answer(&bundle);
    assert!(expected.contains(&format!("conflict: [{conflict_id}] {subject}")));
    assert!(expected.contains("claim: SO-101"));
    assert!(expected.contains("claim: so100_follower"));
    let server = StaticServer::start(remote);
    assert_eq!(
        success(ask(&server.url(), &temp.0.join("cache"), false)),
        expected
    );
}

#[test]
fn a_changed_index_label_proves_the_index_produces_the_answer() {
    let temp = TempDir::new("preferred");
    let remote = temp.0.join("remote");
    let bundle = fixture("fixtures/bundles/so101-search");
    publish(&bundle, &remote);
    let index_path = remote_snapshot(&remote).join("search-index.parquet");
    let mut rows = read_rows(&index_path);
    let row = rows
        .iter_mut()
        .find(|row| cell(row, "id") == Some("robotstudio_so101"))
        .expect("index row");
    set(row, "label", Some("LABEL FROM SEARCH INDEX"));
    write_rows(&index_path, &rows);
    update_index_hashes(&remote);
    let server = StaticServer::start(remote);
    let answer = success(ask(&server.url(), &temp.0.join("cache"), false));
    assert!(answer.contains("robotstudio_so101  LABEL FROM SEARCH INDEX"));
    assert_ne!(answer, local_answer(&bundle));
}

fn assert_fallback(output: Output, expected: &str, cache: &Path, quiet: bool) {
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if quiet {
        assert!(stderr.is_empty(), "stderr: {stderr}");
    } else {
        let lines = stderr.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "stderr: {stderr}");
        assert!(
            lines[0].starts_with("notice: search index not used: "),
            "{stderr}"
        );
    }
    assert!(!cached_snapshot(cache).join("search-index.parquet").exists());
}

#[test]
fn missing_unsupported_malformed_and_mismatched_indexes_fall_back() {
    let expected = local_answer(&fixture("fixtures/bundles/so101-search"));
    for case in ["missing", "version", "malformed", "checksum"] {
        let temp = TempDir::new(case);
        let remote = temp.0.join("remote");
        publish(&fixture("fixtures/bundles/so101-search"), &remote);
        let snapshot = remote_snapshot(&remote);
        let manifest_path = snapshot.join("manifest.json");
        let pointer_path = pointer_path(&remote);
        match case {
            "missing" => {
                let mut manifest = read_json(&manifest_path);
                manifest["files"]
                    .as_object_mut()
                    .expect("files")
                    .remove("search-index.parquet");
                let bytes = write_json(&manifest_path, &manifest);
                let mut pointer = read_json(&pointer_path);
                pointer["files"]
                    .as_object_mut()
                    .expect("files")
                    .remove("search-index.parquet");
                pointer["files"]["manifest.json"]["sha256"] = Value::String(hex_digest(&bytes));
                write_json(&pointer_path, &pointer);
                fs::remove_file(snapshot.join("search-index.parquet")).expect("remove index");
            }
            "version" => {
                let mut manifest = read_json(&manifest_path);
                manifest["files"]["search-index.parquet"]["index_format_version"] =
                    Value::String("2".to_owned());
                let bytes = write_json(&manifest_path, &manifest);
                let mut pointer = read_json(&pointer_path);
                pointer["files"]["search-index.parquet"]["index_format_version"] =
                    Value::String("2".to_owned());
                pointer["files"]["manifest.json"]["sha256"] = Value::String(hex_digest(&bytes));
                write_json(&pointer_path, &pointer);
            }
            "malformed" => {
                fs::write(snapshot.join("search-index.parquet"), b"not parquet")
                    .expect("bad index");
                update_index_hashes(&remote);
            }
            "checksum" => {
                fs::write(snapshot.join("search-index.parquet"), b"different bytes")
                    .expect("changed index");
            }
            _ => unreachable!(),
        }
        let server = StaticServer::start(remote);
        let cache = temp.0.join("cache");
        let output = ask(&server.url(), &cache, false);
        assert_fallback(output, &expected, &cache, case == "missing");
        if case == "missing" {
            assert!(!server
                .requests()
                .iter()
                .any(|path| path.ends_with("/search-index.parquet")));
        }
    }
}

#[test]
fn offline_without_the_index_falls_back_and_cached_index_is_fully_reused() {
    let temp = TempDir::new("offline-missing");
    let remote = temp.0.join("remote");
    let bundle = fixture("fixtures/bundles/so101-search");
    publish(&bundle, &remote);
    let server = StaticServer::start(remote);
    let cache = temp.0.join("cache");
    success(query(&server.url(), &cache));
    server.clear();
    let output = ask(&server.url(), &cache, true);
    assert_fallback(output, &local_answer(&bundle), &cache, false);
    assert!(server.requests().is_empty());

    let temp = TempDir::new("reuse");
    let remote = temp.0.join("remote");
    publish(&bundle, &remote);
    let server = StaticServer::start(remote);
    let cache = temp.0.join("cache");
    let expected = success(ask(&server.url(), &cache, false));
    server.clear();
    assert_eq!(success(ask(&server.url(), &cache, true)), expected);
    assert!(server.requests().is_empty());
    assert_eq!(success(ask(&server.url(), &cache, false)), expected);
    assert_eq!(server.requests(), ["/v1/latest/manifest.json"]);
}

#[test]
fn ask_search_cli_rejects_mixed_local_and_published_forms() {
    let output = priora(&[
        "ask-search",
        "--offline",
        fixture("fixtures/bundles/so101-search")
            .to_str()
            .expect("UTF-8 fixture"),
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("local-only"));
    let help = success(priora(&["ask-search", "--help"]));
    assert!(help.contains("priora ask-search [--offline] [--base-url URL] [--cache-dir DIR]"));
    assert!(help.contains("one row per entry"));
}

#[test]
fn published_answer_from_the_index_appends_the_skipped_section() {
    use priora::skipped::{write_skipped_table, SkipReason, SkippedCandidate};

    let temp = TempDir::new("skipped");
    let bundle = temp.0.join("bundle");
    fs::create_dir(&bundle).expect("bundle directory");
    for entry in fs::read_dir(fixture("fixtures/bundles/so101-search")).expect("fixture bundle") {
        let entry = entry.expect("fixture entry");
        fs::copy(entry.path(), bundle.join(entry.file_name())).expect("copy bundle file");
    }
    let skips = [SkippedCandidate::new(
        "org/dataset",
        "https://huggingface.co/datasets/org/dataset",
        SkipReason::MissingMetadataFile,
    )
    .expect("candidate")];
    write_skipped_table(bundle.to_str().expect("UTF-8 bundle"), &skips).expect("sidecar");
    let remote = temp.0.join("remote");
    publish(&bundle, &remote);
    let server = StaticServer::start(remote);
    let output = ask(&server.url(), &temp.0.join("cache"), false);
    let answer = success(output);
    assert!(answer.contains("Skipped during collection"));
    assert_eq!(answer, local_answer(&bundle));
    assert!(server
        .requests()
        .iter()
        .any(|path| path.ends_with("/search-index.parquet")));
}

#[test]
fn a_failed_endpoint_falls_back_to_cached_tables_without_asking_it_for_the_index() {
    let temp = TempDir::new("failed-endpoint");
    let remote = temp.0.join("remote");
    let bundle = fixture("fixtures/bundles/so101-search");
    publish(&bundle, &remote);
    let server = StaticServer::start(remote.clone());
    let cache = temp.0.join("cache");
    success(query(&server.url(), &cache));
    assert!(!cached_snapshot(&cache)
        .join("search-index.parquet")
        .exists());

    fs::remove_file(remote.join("v1/latest/manifest.json")).expect("break the pointer");
    server.clear();
    let output = ask(&server.url(), &cache, false);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        local_answer(&bundle)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let notices = stderr
        .lines()
        .filter(|line| line.starts_with("notice: search index not used: "))
        .count();
    assert_eq!(notices, 1, "stderr: {stderr}");
    assert_eq!(server.requests(), ["/v1/latest/manifest.json"]);
    assert!(!cached_snapshot(&cache)
        .join("search-index.parquet")
        .exists());
}
