use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::SerializedFileReader;
use parquet::file::writer::SerializedFileWriter;
use parquet::record::reader::RowIter;
use parquet::record::Field;
use parquet::schema::parser::parse_message_type;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "priora-compare-http-{}-{seq}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }

    fn copy_bundle(&self, fixture_name: &str, dest_name: &str) -> PathBuf {
        let source = fixture(&format!("bundles/{fixture_name}"));
        let dest = self.0.join(dest_name);
        fs::create_dir(&dest).expect("bundle copy directory");
        for entry in fs::read_dir(source).expect("fixture bundle") {
            let entry = entry.expect("fixture entry");
            fs::copy(entry.path(), dest.join(entry.file_name())).expect("copy bundle file");
        }
        dest
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

enum Route {
    Dir(PathBuf),
    Redirect(String),
}

struct StaticServer {
    addr: String,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    handle: Option<JoinHandle<()>>,
}

impl StaticServer {
    fn start(routes: Vec<(&str, Route)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local static server");
        listener
            .set_nonblocking(true)
            .expect("nonblocking static server");
        let addr = listener.local_addr().expect("server addr").to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let routes: Vec<(String, Route)> = routes
            .into_iter()
            .map(|(prefix, route)| (prefix.to_owned(), route))
            .collect();

        let stop_flag = Arc::clone(&stop);
        let log = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        serve_one(stream, &routes, &log);
                    }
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

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn requests(&self) -> Vec<(String, String)> {
        self.requests.lock().expect("request log").clone()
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

fn serve_one(
    mut stream: TcpStream,
    routes: &[(String, Route)],
    log: &Arc<Mutex<Vec<(String, String)>>>,
) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" || header == "\n" {
            break;
        }
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let target = parts.next().unwrap_or("").to_owned();
    log.lock()
        .expect("request log")
        .push((method.clone(), target.clone()));

    if method != "GET" {
        let _ = write!(
            stream,
            "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        return;
    }
    for (prefix, route) in routes {
        if let Some(rest) = target.strip_prefix(prefix.as_str()) {
            match route {
                Route::Redirect(location) => {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    return;
                }
                Route::Dir(dir) => {
                    let rel = rest.strip_prefix('/').unwrap_or("");
                    if !rel.is_empty() && !rel.contains('/') && !rel.contains("..") {
                        if let Ok(bytes) = fs::read(dir.join(rel)) {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                bytes.len()
                            );
                            let _ = stream.write_all(&bytes);
                            return;
                        }
                    }
                }
            }
        }
    }
    let _ = write!(
        stream,
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
}

fn priora(args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_priora"));
    for key in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        cmd.env_remove(key);
    }
    cmd.args(args).output().expect("run priora")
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
    assert_eq!(
        output.status.code(),
        Some(2),
        "stdout: {:?}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(needle), "missing {needle:?}:\n{stderr}");
}

fn replace_in_parquet(path: &Path, from: &str, to: &str) {
    let file = fs::File::open(path).expect("open parquet");
    let reader = SerializedFileReader::new(file).expect("read parquet");
    let mut columns: Vec<(String, Vec<Option<String>>)> = Vec::new();
    for row in RowIter::from_file_into(Box::new(reader)) {
        let row = row.expect("parquet row");
        if columns.is_empty() {
            for (name, _) in row.get_column_iter() {
                columns.push((name.clone(), Vec::new()));
            }
        }
        for ((_, values), (_, field)) in columns.iter_mut().zip(row.get_column_iter()) {
            let cell = match field {
                Field::Str(text) => Some(text.replace(from, to)),
                Field::Null => None,
                other => panic!("unexpected field {other:?}"),
            };
            values.push(cell);
        }
    }
    let fields: Vec<String> = columns
        .iter()
        .map(|(name, _)| format!("OPTIONAL BYTE_ARRAY {name} (UTF8);"))
        .collect();
    let schema = parse_message_type(&format!("message priora {{ {}}}", fields.join(" ")))
        .expect("parquet schema");
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .build();
    let out = fs::File::create(path).expect("create parquet");
    let mut writer =
        SerializedFileWriter::new(out, Arc::new(schema), Arc::new(props)).expect("parquet writer");
    let mut group = writer.next_row_group().expect("row group");
    for (_, values) in &columns {
        let mut col = group.next_column().expect("next col").expect("col");
        let mut batch = Vec::new();
        let mut levels = Vec::new();
        for value in values {
            match value {
                Some(text) => {
                    batch.push(ByteArray::from(text.as_str()));
                    levels.push(1i16);
                }
                None => levels.push(0i16),
            }
        }
        col.typed::<ByteArrayType>()
            .write_batch(&batch, Some(&levels), None)
            .expect("write batch");
        col.close().expect("close col");
    }
    group.close().expect("close group");
    writer.close().expect("close writer");
}

#[test]
fn http_compare_matches_local_directory_compare_and_requests_only_static_files() {
    let pinned = fixture("bundles/so101-pinned");
    let search = fixture("bundles/so101-search");
    let server = StaticServer::start(vec![
        ("/so101-pinned", Route::Dir(pinned.clone())),
        ("/so101-search", Route::Dir(search.clone())),
    ]);

    let local_out = success(priora(&[
        "compare",
        &pinned.display().to_string(),
        &search.display().to_string(),
    ]));
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/bundles/compare-expected.txt"
    ));
    assert_eq!(local_out, expected);

    let http_out = success(priora(&[
        "compare",
        &server.url("/so101-pinned/"),
        &server.url("/so101-search"),
    ]));
    assert_eq!(http_out, local_out);

    let local_json = success(priora(&[
        "compare",
        "--format=json",
        &pinned.display().to_string(),
        &search.display().to_string(),
    ]));
    let http_json = success(priora(&[
        "compare",
        &server.url("/so101-pinned"),
        &server.url("/so101-search"),
        "--format",
        "json",
    ]));
    assert_eq!(http_json, local_json);

    let requests = server.requests();
    assert!(
        requests.iter().all(|(method, _)| method == "GET"),
        "expected only GET requests, got {requests:?}"
    );
    let paths: BTreeSet<String> = requests.into_iter().map(|(_, path)| path).collect();
    let expected_paths: BTreeSet<String> = [
        "/so101-pinned/manifest.json",
        "/so101-pinned/nodes.parquet",
        "/so101-pinned/edges.parquet",
        "/so101-pinned/conflicts.parquet",
        "/so101-search/manifest.json",
        "/so101-search/nodes.parquet",
        "/so101-search/edges.parquet",
        "/so101-search/conflicts.parquet",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(paths, expected_paths);

    let local_rev = success(priora(&[
        "compare",
        &search.display().to_string(),
        &pinned.display().to_string(),
    ]));
    let http_rev = success(priora(&[
        "compare",
        &server.url("/so101-search"),
        &server.url("/so101-pinned"),
    ]));
    assert_eq!(http_rev, local_rev);
}

#[test]
fn http_compare_reports_revision_changes_matching_local_compare() {
    let temp = TempDir::new("revision-change");
    let pinned = fixture("bundles/so101-pinned");
    let revised = temp.copy_bundle("so101-pinned", "so101-revised");
    let old_sha = "d9fd943b692b8c10ad07017377f65162a9d3d661";
    let new_sha = "0000000000000000000000000000000000000000";
    replace_in_parquet(&revised.join("nodes.parquet"), old_sha, new_sha);
    replace_in_parquet(&revised.join("edges.parquet"), old_sha, new_sha);
    let manifest_path = revised.join("manifest.json");
    let manifest = fs::read_to_string(&manifest_path).expect("manifest");
    fs::write(
        &manifest_path,
        manifest.replace("\"so101-pinned\"", "\"so101-revised\""),
    )
    .expect("write revised manifest");

    let server = StaticServer::start(vec![
        ("/old", Route::Dir(pinned.clone())),
        ("/new", Route::Dir(revised.clone())),
    ]);

    let local_out = success(priora(&[
        "compare",
        &pinned.display().to_string(),
        &revised.display().to_string(),
    ]));
    let http_out = success(priora(&[
        "compare",
        &server.url("/old"),
        &server.url("/new"),
    ]));
    assert_eq!(http_out, local_out);
    assert!(
        http_out.contains(
            "Revision-changed linked assets:\n  uses arash2060/so101-generalist-pretrain-v1",
        ),
        "{http_out}"
    );
    assert!(http_out.contains("old asserting_source:"), "{http_out}");
    assert!(http_out.contains(old_sha), "{http_out}");
    assert!(http_out.contains("new asserting_source:"), "{http_out}");
    assert!(http_out.contains(new_sha), "{http_out}");
    assert!(!http_out.contains("[dataset-robot-type]"), "{http_out}");
    assert!(
        http_out.contains("Persistent unresolved conflicts: none\n"),
        "{http_out}"
    );
    assert!(
        !http_out.contains("[menagerie-upstream-commit]"),
        "{http_out}"
    );
    assert_eq!(server.requests().len(), 8);
}

#[test]
fn http_compare_supports_mixed_local_and_http_sources() {
    let pinned = fixture("bundles/so101-pinned");
    let search = fixture("bundles/so101-search");
    let server = StaticServer::start(vec![
        ("/so101-pinned", Route::Dir(pinned.clone())),
        ("/so101-search", Route::Dir(search.clone())),
    ]);
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/bundles/compare-expected.txt"
    ));

    let http_then_local = success(priora(&[
        "compare",
        &server.url("/so101-pinned"),
        &search.display().to_string(),
    ]));
    assert_eq!(http_then_local, expected);

    let local_then_http = success(priora(&[
        "compare",
        &pinned.display().to_string(),
        &server.url("/so101-search"),
    ]));
    assert_eq!(local_then_http, expected);
    assert_eq!(server.requests().len(), 8);
}

#[test]
fn http_compare_rejects_github_and_huggingface_urls_without_contacting_network() {
    let pinned = fixture("bundles/so101-pinned").display().to_string();
    let blocked = [
        "https://api.github.com/repos/edgesentry/priora",
        "https://github.com/edgesentry/priora",
        "https://raw.githubusercontent.com/edgesentry/priora/main",
        "https://huggingface.co/datasets/lerobot/svla_so101_pickplace",
        "https://hf.co/datasets/lerobot/svla_so101_pickplace",
        "https://API.GITHUB.COM/repos/TheRobotStudio/SO-ARM100",
    ];
    for url in blocked {
        for blocked_first in [true, false] {
            let args: [&str; 3] = if blocked_first {
                ["compare", url, &pinned]
            } else {
                ["compare", &pinned, url]
            };
            let output = Command::new(env!("CARGO_BIN_EXE_priora"))
                .env("PATH", "")
                .args(args)
                .output()
                .expect("run priora");
            failure(&output, "GitHub or Hugging Face");
        }
    }
}

#[test]
fn http_compare_rejects_query_endpoint_urls_redirects_and_unsupported_schemes() {
    let pinned = fixture("bundles/so101-pinned");
    let server = StaticServer::start(vec![
        ("/so101-pinned", Route::Dir(pinned.clone())),
        (
            "/jump-gh",
            Route::Redirect("https://api.github.com/repos/TheRobotStudio/SO-ARM100".to_owned()),
        ),
        (
            "/jump-query",
            Route::Redirect("http://127.0.0.1:9/query?robot=SO-101".to_owned()),
        ),
    ]);

    let query_url = server.url("/so101-pinned?robot=SO-101");
    failure(
        &priora(&["compare", &query_url, &pinned.display().to_string()]),
        "must not contain a query string",
    );
    let frag_url = server.url("/so101-pinned#section");
    failure(
        &priora(&["compare", &frag_url, &pinned.display().to_string()]),
        "must not contain a fragment",
    );
    assert!(
        server.requests().is_empty(),
        "query/fragment URL must be rejected before any HTTP request: {:?}",
        server.requests()
    );

    failure(
        &priora(&[
            "compare",
            &server.url("/jump-gh"),
            &pinned.display().to_string(),
        ]),
        "HTTP 302 redirect is not followed",
    );
    failure(
        &priora(&[
            "compare",
            &server.url("/jump-query"),
            &pinned.display().to_string(),
        ]),
        "HTTP 302 redirect is not followed",
    );
    assert_eq!(
        server.requests(),
        vec![
            ("GET".to_owned(), "/jump-gh/manifest.json".to_owned()),
            ("GET".to_owned(), "/jump-query/manifest.json".to_owned()),
        ]
    );
    failure(
        &priora(&[
            "compare",
            "ftp://127.0.0.1/so101-pinned",
            &pinned.display().to_string(),
        ]),
        "unsupported URL scheme",
    );
}

#[test]
fn http_compare_rejects_invalid_and_missing_remote_bundles() {
    let temp = TempDir::new("invalid-http");
    let pinned = fixture("bundles/so101-pinned");

    let missing_edges = temp.copy_bundle("so101-pinned", "missing-edges");
    fs::remove_file(missing_edges.join("edges.parquet")).expect("remove edges");

    let bad_version = temp.copy_bundle("so101-pinned", "bad-version");
    let manifest = fs::read_to_string(bad_version.join("manifest.json")).expect("manifest");
    fs::write(
        bad_version.join("manifest.json"),
        manifest.replace("\"format_version\": \"1\"", "\"format_version\": \"2\""),
    )
    .expect("write bad version");

    let row_mismatch = temp.copy_bundle("so101-pinned", "row-mismatch");
    let manifest = fs::read_to_string(row_mismatch.join("manifest.json")).expect("manifest");
    fs::write(
        row_mismatch.join("manifest.json"),
        manifest.replace(
            "\"conflicts.parquet\": {\n      \"rows\": 2",
            "\"conflicts.parquet\": {\n      \"rows\": 3",
        ),
    )
    .expect("write mismatch");

    let server = StaticServer::start(vec![
        ("/missing-edges", Route::Dir(missing_edges)),
        ("/bad-version", Route::Dir(bad_version)),
        ("/row-mismatch", Route::Dir(row_mismatch)),
    ]);

    let cases: BTreeMap<&str, (&str, &str)> = BTreeMap::from([
        ("/missing-manifest", ("manifest.json", "404")),
        ("/missing-edges", ("edges.parquet", "404")),
        ("/bad-version", ("format_version", "expected '1'")),
        (
            "/row-mismatch",
            ("conflicts.parquet", "manifest rows 3, parquet rows 2"),
        ),
    ]);
    for (route, (first, second)) in cases {
        let out = priora(&["compare", &server.url(route), &pinned.display().to_string()]);
        failure(&out, first);
        failure(&out, second);
    }

    let requests = server.requests();
    assert!(
        !requests
            .iter()
            .any(|(_, path)| path.starts_with("/bad-version/") && path.ends_with(".parquet")),
        "bad manifest version must stop before fetching parquet tables: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|(_, path)| path.starts_with("/missing-manifest/") && path.ends_with(".parquet")),
        "missing manifest must stop before fetching parquet tables: {requests:?}"
    );
}

#[test]
fn compare_usage_documents_static_http_urls() {
    let help = success(priora(&["--help"]));
    assert!(
        help.contains("static HTTP URLs"),
        "compare usage should document static HTTP URLs:\n{help}"
    );
}
