use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use parquet::file::reader::SerializedFileReader;
use parquet::record::reader::RowIter;
use parquet::record::Field;

type TableRow = Vec<(String, Option<String>)>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "priora-collect-search-{}-{tag}",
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

// In-process loopback static server used by the published-snapshot fetch tests.
// The listener stays bound for the lifetime of the value (no bind-then-drop port race).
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

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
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
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty(), "successful command wrote stderr");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(output: &Output, needle: &str) {
    assert_eq!(output.status.code(), Some(2), "stdout: {:?}", output.stdout);
    assert!(output.stdout.is_empty(), "failed command wrote stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(needle), "missing {needle:?}:\n{stderr}");
}

fn collect(parquet_dir: &Path, bundle_dir: &Path, snapshot_id: &str) -> Output {
    priora(&[
        "collect-search",
        &parquet_dir.display().to_string(),
        &bundle_dir.display().to_string(),
        snapshot_id,
    ])
}

fn collect_live(bundle_dir: &Path, snapshot_id: &str) -> Output {
    priora(&[
        "collect-search",
        "live",
        &bundle_dir.display().to_string(),
        snapshot_id,
    ])
}

fn copy_live_search_tables(dest: &Path) {
    fs::create_dir(dest).expect("parquet directory");
    for table in ["nodes.parquet", "edges.parquet", "conflicts.parquet"] {
        fs::copy(fixture("live-search").join(table), dest.join(table)).expect("parquet copy");
    }
}

fn read_parquet_rows(path: &Path) -> Vec<TableRow> {
    let file = fs::File::open(path).expect("open parquet");
    let reader = SerializedFileReader::new(file).expect("read parquet");
    let mut rows = Vec::new();
    for row in RowIter::from_file_into(Box::new(reader)) {
        let row = row.expect("parquet row");
        rows.push(
            row.get_column_iter()
                .map(|(name, field)| {
                    let value = match field {
                        Field::Str(text) => Some(text.clone()),
                        Field::Null => None,
                        other => panic!("unexpected field {other:?}"),
                    };
                    (name.clone(), value)
                })
                .collect(),
        );
    }
    rows
}

fn write_parquet_rows(path: &Path, rows: &[TableRow]) {
    let mut present = Vec::new();
    for row in rows {
        for (name, _) in row {
            if !present.iter().any(|seen| seen == name) {
                present.push(name.clone());
            }
        }
    }
    let table = priora::parquet::table_with_production_columns_named(
        path.file_name()
            .and_then(|name| name.to_str())
            .expect("parquet file name"),
        &present,
        rows,
    )
    .expect("production column order");
    priora::parquet::write_table(path.to_str().expect("utf-8 path"), &table).expect("write table");
}

fn set_column(row: &mut TableRow, column: &str, value: &str) {
    if let Some((_, cell)) = row.iter_mut().find(|(name, _)| name == column) {
        *cell = Some(value.to_owned());
    } else {
        row.push((column.to_owned(), Some(value.to_owned())));
    }
}

#[test]
fn recorded_collect_search_reproduces_committed_bundle() {
    let temp = TempDir::new("recorded");
    let parquet = fixture("live-search");
    let out = temp.0.join("bundle");
    assert_eq!(
        success(collect(&parquet, &out, "so101-search")),
        format!(
            "Collected so101-search: nodes 13, edges 6, conflicts 2 -> {}\n",
            out.display()
        )
    );
    for name in [
        "manifest.json",
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
    ] {
        assert_eq!(
            fs::read(out.join(name)).expect("collected file"),
            fs::read(fixture("bundles/so101-search").join(name)).expect("fixture bundle file"),
            "{name}"
        );
    }
}

#[test]
fn compare_after_recorded_collect_matches_golden() {
    let temp = TempDir::new("compare");
    let collected = temp.0.join("collected");
    success(collect(&fixture("live-search"), &collected, "so101-search"));
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/bundles/compare-expected.txt"
    ));
    assert_eq!(
        success(priora(&[
            "compare",
            &fixture("bundles/so101-pinned").display().to_string(),
            &collected.display().to_string(),
        ])),
        expected
    );
}

#[test]
fn collect_search_rejects_invented_ungrounded_edge() {
    let temp = TempDir::new("ungrounded");
    let parquet = temp.0.join("parquet");
    copy_live_search_tables(&parquet);
    let edges_path = parquet.join("edges.parquet");
    let mut edges = read_parquet_rows(&edges_path);
    set_column(
        &mut edges[0],
        "asserting_source",
        "https://example.com/invented-ungrounded-assertion",
    );
    write_parquet_rows(&edges_path, &edges);
    let out = temp.0.join("out");
    failure(
        &collect(&parquet, &out, "bad-edge"),
        "not recorded on either endpoint",
    );
    assert!(
        !out.exists(),
        "invalid parquet must not create a bundle directory"
    );
}

#[test]
fn collect_search_rejects_invalid_parquet_before_writing_bundle() {
    let temp = TempDir::new("invalid-parquet");
    let parquet = temp.0.join("parquet");
    copy_live_search_tables(&parquet);
    let conflicts_path = parquet.join("conflicts.parquet");
    let mut conflicts = read_parquet_rows(&conflicts_path);
    for row in &mut conflicts {
        if row
            .iter()
            .find(|(name, _)| name == "conflict_id")
            .and_then(|(_, value)| value.as_deref())
            == Some("dataset-robot-type")
        {
            set_column(row, "status", "unresolved");
        }
    }
    write_parquet_rows(&conflicts_path, &conflicts);
    let out = temp.0.join("out");
    failure(
        &collect(&parquet, &out, "bad-conflict"),
        "does not match evidence-kind resolution rule",
    );
    assert!(
        !out.exists(),
        "invalid parquet must not create a bundle directory"
    );
}

#[test]
fn collected_bundle_keeps_resolved_conflict_without_the_old_menagerie_conflict() {
    let temp = TempDir::new("conflicts-out");
    let out = temp.0.join("bundle");
    success(collect(&fixture("live-search"), &out, "so101-search"));
    let conflicts = read_parquet_rows(&out.join("conflicts.parquet"));
    let ids: Vec<String> = conflicts
        .iter()
        .filter_map(|row| {
            row.iter()
                .find(|(name, _)| name == "conflict_id")
                .and_then(|(_, value)| value.clone())
        })
        .collect();
    assert!(
        ids.iter().any(|id| id == "dataset-robot-type"),
        "collect-search output must keep the resolved conflict: {ids:?}"
    );
    assert!(
        !ids.iter().any(|id| id == "menagerie-upstream-commit"),
        "different README commit roles must not be bundled as a conflict: {ids:?}"
    );
}

#[test]
fn refuses_existing_bundle_manifest() {
    let temp = TempDir::new("exists");
    let parquet = fixture("live-search");
    let out = temp.0.join("bundle");
    success(collect(&parquet, &out, "so101-search"));
    failure(&collect(&parquet, &out, "so101-search"), "manifest.json");
}

#[test]
fn missing_parquet_table_fails_cleanly() {
    let temp = TempDir::new("missing-table");
    let parquet = temp.0.join("parquet");
    fs::create_dir(&parquet).expect("parquet directory");
    fs::copy(
        fixture("live-search").join("nodes.parquet"),
        parquet.join("nodes.parquet"),
    )
    .expect("nodes copy");
    failure(
        &collect(&parquet, &temp.0.join("out"), "missing-table"),
        "edges.parquet",
    );
}

#[test]
fn wrong_argument_count_fails_cleanly() {
    for (args, needle) in [
        (
            vec!["collect-search"],
            "'collect-search' needs exactly three arguments",
        ),
        (
            vec!["collect-search", "a"],
            "'collect-search' needs exactly three arguments",
        ),
        (
            vec!["collect-search", "a", "b"],
            "'collect-search' needs exactly three arguments",
        ),
        (
            vec!["collect-search", "a", "b", "c", "d"],
            "'collect-search' needs exactly three arguments",
        ),
        (
            vec!["collect-search", "live"],
            "'collect-search' needs exactly three arguments",
        ),
        (
            vec!["collect-search", "live", "a"],
            "'collect-search' needs exactly three arguments",
        ),
    ] {
        failure(&priora(&args), needle);
    }
}

#[test]
fn refuses_writing_into_fixtures() {
    let inside = fixture("bundles").join("must-not-write-here");
    failure(
        &collect(&fixture("live-search"), &inside, "blocked"),
        "fixtures/",
    );
    assert!(!inside.exists());
}

#[test]
fn live_mode_refuses_fixtures_output_directory() {
    failure(
        &collect_live(&fixture("bundles").join("blocked-live"), "snap"),
        "fixtures/",
    );
}

#[test]
fn scheduled_mode_requires_a_nonempty_token_before_curl_or_bundle_creation() {
    for empty in [false, true] {
        let mode = if empty { "empty" } else { "unset" };
        let temp = TempDir::new(&format!("scheduled-token-{mode}"));
        let bin = temp.0.join("bin");
        fs::create_dir(&bin).expect("stub bin");
        let marker = temp.0.join("curl-called");
        write_stub(
            &bin.join("curl"),
            &format!("#!/bin/sh\nprintf called > \"{}\"\n", marker.display()),
        );
        let bundle = temp.0.join("bundle");
        let mut command = Command::new(env!("CARGO_BIN_EXE_priora"));
        command
            .args([
                "collect-search",
                "scheduled",
                bundle.to_str().expect("UTF-8 bundle"),
                "scheduled-test",
            ])
            .env("PATH", &bin);
        if empty {
            command.env("PRIORA_GITHUB_TOKEN", "");
        } else {
            command.env_remove("PRIORA_GITHUB_TOKEN");
        }
        let output = command.output().expect("run scheduled priora");
        failure(
            &output,
            "collect-search scheduled requires PRIORA_GITHUB_TOKEN; it does not fall back to unauthenticated GitHub REST",
        );
        assert!(!marker.exists(), "{mode} token invoked curl");
        assert!(!bundle.exists(), "{mode} token created a bundle");
    }
}

#[test]
fn workflow_template_is_documented_for_manual_push() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates/collect-search-schedule.yml");
    let text =
        fs::read_to_string(&path).expect("workflow template must be committed for manual push");
    for command in [
        "collect-search scheduled",
        "publish-layout",
        "publish-upload-plan",
    ] {
        assert!(text.contains(command), "template must run {command}");
    }
    let token_secret = "${{ secrets.PRIORA_COLLECT_GITHUB_TOKEN }}";
    assert!(text.contains("PRIORA_GITHUB_TOKEN: ${{ secrets.PRIORA_COLLECT_GITHUB_TOKEN }}"));
    assert!(text.contains(": \"${PRIORA_GITHUB_TOKEN:?the PRIORA_COLLECT_GITHUB_TOKEN secret is required; scheduled collection does not run unauthenticated}\""));
    for line in text
        .lines()
        .filter(|line| line.contains("PRIORA_COLLECT_GITHUB_TOKEN"))
    {
        assert!(
            line.contains(token_secret) || line.contains("${PRIORA_GITHUB_TOKEN:?"),
            "secret name occurs outside its secrets reference or shell guard: {line}"
        );
    }
    assert!(!text.contains("collect-search live"));
    for token_like in ["ghp_", "github_pat_"] {
        assert!(!text.contains(token_like));
    }
    assert!(
        text.contains("paths:") && text.contains(".github/workflows/"),
        "template must tell maintainers to push the workflow file themselves"
    );
    assert!(text.contains("cron: '0 6 * * 1'"));
    assert!(text.contains("#43") && text.contains("#46"));
    assert!(!text.contains("cargo run") && !text.contains("dtolnay/rust-toolchain"));
    assert!(text.contains("https://github.com/edgesentry/priora/releases"));
    assert!(text.contains("PRIORA_VERSION") && text.contains(".sha256"));
    assert!(
        text.contains("type: boolean") && text.contains("default: false"),
        "manual upload must be a boolean input that defaults to false"
    );
    assert!(
        text.contains("github.event_name == 'workflow_dispatch' && inputs.upload"),
        "the real upload must be gated to an explicit manual request"
    );
    assert!(text.contains("aws") && text.contains("--endpoint-url"));
    assert!(
        text.contains("plan[\"objects\"]"),
        "upload must consume plan order"
    );
    for name in [
        "OBJECT_STORE_ACCESS_KEY_ID",
        "OBJECT_STORE_SECRET_ACCESS_KEY",
        "OBJECT_STORE_ENDPOINT",
        "OBJECT_STORE_BUCKET",
    ] {
        let reference = format!("${{{{ secrets.{name} }}}}");
        assert!(
            text.contains(&reference),
            "missing secret reference {reference}"
        );
        for line in text.lines().filter(|line| line.contains(name)) {
            assert!(
                line.contains(&reference),
                "secret name {name} must occur only in its secrets context: {line}"
            );
        }
    }
    for forbidden in ["AKIA", "-----BEGIN", "r2.cloudflarestorage.com"] {
        assert!(
            !text.contains(forbidden),
            "template contains a secret-like or account-specific value"
        );
    }
    assert!(text.contains("searches/so101-scheduled.json"));
    assert!(
        !text.contains("SNAPSHOT_ID=\"so101-scheduled"),
        "the collect-search snapshot id must not be a fixed literal"
    );
    assert!(
        text.contains("github.run_id") && text.contains("github.run_attempt"),
        "the snapshot id must be derived from the workflow run id and attempt"
    );
    assert!(
        text.contains("date -u +%Y%m%d"),
        "the snapshot id must include a UTC date from the workflow run"
    );
    assert!(
        text.ends_with('\n'),
        "workflow template must end with a trailing newline"
    );
}

fn template_action_ref_is_pinned(value: &str) -> bool {
    let action = value.split_whitespace().next().unwrap_or("");
    let Some((_, sha)) = action.rsplit_once('@') else {
        return false;
    };
    sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[test]
fn template_actions_are_pinned_to_a_full_length_commit_sha() {
    assert!(
        !template_action_ref_is_pinned("actions/upload-artifact@v4"),
        "a moving major tag must fail the pin check"
    );
    assert!(!template_action_ref_is_pinned(
        "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa0"
    ));
    assert!(!template_action_ref_is_pinned(
        "actions/upload-artifact@EA165F8D65B6E75B540449E92B4886F43607FA02"
    ));
    assert!(template_action_ref_is_pinned(
        "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4.6.2"
    ));

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let mut checked = 0usize;
    for entry in fs::read_dir(&dir).expect("templates directory") {
        let path = entry.expect("template entry").path();
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        if ext != "yml" && ext != "yaml" {
            continue;
        }
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') {
                continue;
            }
            let without_list = trimmed.strip_prefix("- ").unwrap_or(trimmed).trim_start();
            let Some(rest) = without_list.strip_prefix("uses:") else {
                continue;
            };
            let value = rest.trim();
            assert!(
                template_action_ref_is_pinned(value),
                "{}:{}: uses is not pinned to a 40-hex commit SHA: {value}",
                path.display(),
                idx + 1
            );
            checked += 1;
        }
    }
    assert!(
        checked > 0,
        "templates must contain at least one uses entry to pin"
    );
}

fn template_text() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates/collect-search-schedule.yml");
    fs::read_to_string(&path).expect("workflow template")
}

fn step_script(template: &str, name: &str) -> String {
    let marker = format!("- name: {name}\n");
    let start = template
        .find(&marker)
        .unwrap_or_else(|| panic!("{name} step"));
    let rest = &template[start + marker.len()..];
    let end = rest.find("\n    - ").unwrap_or(rest.len());
    let step = &rest[..end];
    if let Some((_, block)) = step.split_once("run: |\n") {
        block
            .lines()
            .map(|line| line.strip_prefix("        ").unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n")
    } else if let Some((_, line)) = step.split_once("run: ") {
        line.trim().to_owned()
    } else {
        panic!("{name} step has no run script");
    }
}

fn write_stub(path: &Path, body: &str) {
    fs::write(path, body).expect("stub");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("executable stub");
    }
}

const DATE_STUB: &str = "#!/bin/sh\nif [ \"$1\" = \"-u\" ] && [ \"$2\" = \"+%Y%m%d\" ]; then\n  printf '%s\\n' \"$STUB_DATE\"\n  exit 0\nfi\necho \"unexpected date arguments: $*\" >&2\nexit 1\n";

fn snapshot_id_from_template(date: &str, run_id: &str, attempt: &str) -> String {
    let script = step_script(&template_text(), "Emit static bundle");
    let temp = TempDir::new(&format!("id-{run_id}-{attempt}"));
    let bin = temp.0.join("bin");
    fs::create_dir(&bin).expect("stub bin");
    write_stub(&bin.join("date"), DATE_STUB);
    let recorded = temp.0.join("snapshot-id");
    write_stub(
        &bin.join("priora"),
        &format!(
            "#!/bin/sh\nprintf '%s' \"$4\" > \"{}\"\n",
            recorded.display()
        ),
    );
    let mut path = bin.to_string_lossy().into_owned();
    path.push(':');
    path.push_str(&std::env::var("PATH").unwrap_or_default());
    let status = Command::new("bash")
        .arg("-c")
        .arg(script)
        .env("PATH", path)
        .env("STUB_DATE", date)
        .env("RUN_ID", run_id)
        .env("RUN_ATTEMPT", attempt)
        .env("PRIORA_GITHUB_TOKEN", "snapshot-id-test-token")
        .status()
        .expect("run collect step");
    assert!(status.success(), "collect step script failed: {status}");
    fs::read_to_string(&recorded).expect("recorded snapshot id")
}

#[test]
fn token_guard_is_the_first_step_and_stops_the_job_before_any_install_or_binary() {
    let template = template_text();
    let first = template
        .split("    steps:\n    - name: ")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .expect("first step name");
    assert_eq!(
        first, "Require scheduled token",
        "the token guard must be the first step"
    );
    assert!(
        template.find("- name: Require scheduled token")
            < template.find("- name: Install released priora"),
        "the guard must precede the install step"
    );

    let temp = TempDir::new("token-guard-first");
    let bin = temp.0.join("bin");
    fs::create_dir(&bin).expect("stub bin");
    let marker = temp.0.join("network-or-binary-called");
    for name in ["curl", "priora", "tar", "install"] {
        write_stub(
            &bin.join(name),
            &format!("#!/bin/sh\nprintf called > \"{}\"\n", marker.display()),
        );
    }
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let script = step_script(&template, "Require scheduled token");
    let run = |token: Option<&str>| {
        let mut command = Command::new("bash");
        command
            .arg("-c")
            .arg(&script)
            .env("PATH", &path)
            .env_remove("PRIORA_GITHUB_TOKEN");
        if let Some(token) = token {
            command.env("PRIORA_GITHUB_TOKEN", token);
        }
        command.output().expect("run token guard step")
    };

    for token in [None, Some("")] {
        let output = run(token);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("PRIORA_COLLECT_GITHUB_TOKEN")
                && stderr.contains("scheduled collection does not run unauthenticated"),
            "unexpected guard stderr: {stderr}"
        );
        assert!(
            !marker.exists(),
            "token guard ran curl, priora, or an installer"
        );
    }
    let output = run(Some("guard-sentinel"));
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("guard-sentinel"));
    assert!(!marker.exists());
}

fn bundle_with_id(root: &Path, snapshot_id: &str) -> PathBuf {
    let source = fixture("bundles/so101-search");
    let destination = root.join(snapshot_id);
    fs::create_dir(&destination).expect("bundle directory");
    for entry in fs::read_dir(&source).expect("fixture bundle") {
        let entry = entry.expect("fixture entry");
        fs::copy(entry.path(), destination.join(entry.file_name())).expect("copy fixture file");
    }
    let manifest_path = destination.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("manifest"))
            .expect("manifest JSON");
    manifest["snapshot_id"] = serde_json::Value::String(snapshot_id.to_owned());
    let mut bytes = serde_json::to_vec_pretty(&manifest).expect("serialize manifest");
    bytes.push(b'\n');
    fs::write(&manifest_path, bytes).expect("write manifest");
    destination
}

fn plan_keys(tree: &Path) -> (Vec<String>, String) {
    let output = priora(&["publish-upload-plan", tree.to_str().expect("UTF-8 tree")]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let document: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("upload plan JSON");
    let objects = document["objects"].as_array().expect("plan objects");
    let keys = objects
        .iter()
        .map(|object| object["key"].as_str().expect("key").to_owned())
        .collect::<Vec<_>>();
    let last = keys.last().expect("latest key").clone();
    (keys, last)
}

fn publish_plan_keys(root: &Path, tag: &str, snapshot_id: &str) -> (Vec<String>, String) {
    let work = root.join(tag);
    fs::create_dir(&work).expect("publish work directory");
    let bundle = bundle_with_id(&work, snapshot_id);
    let tree = work.join("tree");
    let output = priora(&[
        "publish-layout",
        bundle.to_str().expect("UTF-8 bundle"),
        tree.to_str().expect("UTF-8 tree"),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    plan_keys(&tree)
}

#[test]
fn scheduled_runs_get_unique_snapshot_keys_and_the_same_run_is_idempotent() {
    let first_id = snapshot_id_from_template("20260101", "11", "1");
    let second_id = snapshot_id_from_template("20260101", "12", "1");
    let retried_id = snapshot_id_from_template("20260101", "11", "2");
    let same_id = snapshot_id_from_template("20260101", "11", "1");
    assert_eq!(same_id, first_id);
    assert_ne!(first_id, second_id);
    assert_ne!(first_id, retried_id);
    assert!(
        first_id.starts_with("so101-20260101-") && !first_id.starts_with('.'),
        "unexpected snapshot id {first_id}"
    );

    let temp = TempDir::new("unique-keys");
    let (first_keys, first_latest) = publish_plan_keys(&temp.0, "first", &first_id);
    let (second_keys, second_latest) = publish_plan_keys(&temp.0, "second", &second_id);
    let (same_keys, same_latest) = publish_plan_keys(&temp.0, "same", &same_id);

    assert_eq!(first_latest, "v1/latest/manifest.json");
    assert_eq!(second_latest, "v1/latest/manifest.json");
    assert_eq!(same_latest, "v1/latest/manifest.json");
    assert_eq!(first_keys.last(), Some(&first_latest));
    assert_eq!(second_keys.last(), Some(&second_latest));

    let first_snapshots = first_keys[..first_keys.len() - 1].to_vec();
    let second_snapshots = second_keys[..second_keys.len() - 1].to_vec();
    assert!(!first_snapshots.is_empty());
    assert!(first_snapshots
        .iter()
        .all(|key| key.starts_with(&format!("v1/snapshots/{first_id}/"))));
    assert!(second_snapshots
        .iter()
        .all(|key| key.starts_with(&format!("v1/snapshots/{second_id}/"))));
    for key in &first_snapshots {
        assert!(
            !second_snapshots.contains(key),
            "different runs must not share immutable object key {key}"
        );
    }
    let same_snapshots = same_keys[..same_keys.len() - 1].to_vec();
    assert_eq!(same_snapshots, first_snapshots);
}

// The scheduled path's recorded tables, including every closed skip reason.
fn write_recorded_collection(dest: &Path) -> Vec<String> {
    fs::create_dir(dest).expect("scheduled parquet directory");
    for table in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "skipped.parquet",
    ] {
        fs::copy(fixture("scheduled-search").join(table), dest.join(table))
            .expect("scheduled parquet copy");
    }
    read_parquet_rows(&dest.join("skipped.parquet"))
        .iter()
        .map(|row| {
            row.iter()
                .find(|(name, _)| name == "id")
                .and_then(|(_, value)| value.clone())
                .expect("scheduled skip id")
        })
        .collect()
}

fn assert_tree_lacks_bytes(root: &Path, needle: &[u8]) {
    if root.is_dir() {
        for entry in fs::read_dir(root).expect("published tree") {
            assert_tree_lacks_bytes(&entry.expect("tree entry").path(), needle);
        }
    } else {
        let bytes = fs::read(root).expect("published file");
        assert!(
            !bytes.windows(needle.len()).any(|window| window == needle),
            "{} contains the sentinel token",
            root.display()
        );
    }
}

fn listed_sha256(manifest: &Path, file: &str) -> String {
    let doc: serde_json::Value =
        serde_json::from_slice(&fs::read(manifest).expect("manifest")).expect("manifest JSON");
    doc["files"][file]["sha256"]
        .as_str()
        .unwrap_or_else(|| panic!("{} lists no {file}", manifest.display()))
        .to_owned()
}

#[test]
fn scheduled_template_publishes_fetches_queries_and_searches_a_recorded_collection_offline() {
    let temp = TempDir::new("scheduled-fixture");
    let root = &temp.0;
    let recorded = root.join("recorded");
    let skipped_ids = write_recorded_collection(&recorded);
    let bin = root.join("bin");
    let tmp = root.join("tmp");
    fs::create_dir(&bin).expect("stub bin");
    fs::create_dir(&tmp).expect("TMPDIR");
    write_stub(&bin.join("date"), DATE_STUB);
    // Only the network collection is replaced; every other command is the real binary.
    let real = env!("CARGO_BIN_EXE_priora");
    write_stub(
        &bin.join("priora"),
        &format!(
            "#!/bin/sh\nif [ \"$1\" = collect-search ] && [ \"$2\" = scheduled ]; then\n  exec \"{real}\" collect-search \"{}\" \"$3\" \"$4\"\nfi\nexec \"{real}\" \"$@\"\n",
            recorded.display()
        ),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let template = template_text();
    let sentinel = "sentinel-template-token-156";
    for step in [
        "Emit static bundle",
        "Publish snapshot tree",
        "Print dry-run upload plan",
    ] {
        let script = step_script(&template, step)
            .replace("/tmp/so101-", &format!("{}/so101-", root.display()));
        let mut command = Command::new("bash");
        for key in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            command.env_remove(key);
        }
        let output = command
            .args(["-c", &script])
            .env_remove("PRIORA_SNAPSHOT_BASE_URL")
            .env_remove("PRIORA_CACHE_DIR")
            .envs([("PATH", path.as_str()), ("STUB_DATE", "20260101")])
            .envs([("RUN_ID", "7"), ("RUN_ATTEMPT", "1"), ("KEY_PREFIX", "")])
            .env("PRIORA_GITHUB_TOKEN", sentinel)
            .env("TMPDIR", &tmp)
            .output()
            .expect("run template step");
        assert_eq!(
            output.status.code(),
            Some(0),
            "{step} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "{step} wrote unexpected stderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        for stream in [&output.stdout, &output.stderr] {
            assert!(
                !String::from_utf8_lossy(stream).contains(sentinel),
                "{step} leaked the sentinel token"
            );
        }
    }

    let snapshot_id = "so101-20260101-7-1";
    let published = root.join("so101-published");
    let tree = published.join("v1");
    let snapshot = tree.join("snapshots").join(snapshot_id);
    let mut files = fs::read_dir(&snapshot)
        .expect("snapshot directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("name")
        })
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(
        files,
        [
            "conflicts.parquet",
            "edges.parquet",
            "manifest.json",
            "nodes.parquet",
            "search-index.parquet",
            "skipped.parquet"
        ]
    );
    for file in ["search-index.parquet", "skipped.parquet"] {
        let digest = priora::sha256::hex_digest(&fs::read(snapshot.join(file)).expect("bytes"));
        assert_eq!(listed_sha256(&snapshot.join("manifest.json"), file), digest);
        assert_eq!(
            listed_sha256(&tree.join("latest/manifest.json"), file),
            digest
        );
    }
    let (keys, latest) = plan_keys(&published);
    assert_eq!(latest, "v1/latest/manifest.json");
    for file in [
        "nodes.parquet",
        "edges.parquet",
        "conflicts.parquet",
        "search-index.parquet",
        "skipped.parquet",
    ] {
        let key = format!("v1/snapshots/{snapshot_id}/{file}");
        assert!(keys[..keys.len() - 1].contains(&key), "plan lacks {key}");
    }
    assert_tree_lacks_bytes(root, sentinel.as_bytes());

    // Keep the listener bound for the rest of the test; offline runs still pass --base-url.
    let server = StaticServer::start(published);
    let base = server.url();
    let cache = root.join("cache");
    let cache = cache.to_str().expect("UTF-8 cache");
    let bundle = root
        .join("so101-bundle")
        .to_str()
        .expect("UTF-8 bundle")
        .to_owned();
    let intent = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("intents/datasets_using_robot.json")
        .to_str()
        .expect("UTF-8 intent")
        .to_owned();

    let schema = success(priora(&["schema"]));
    assert!(!schema.is_empty(), "schema must print the committed schema");

    let local_query = success(priora(&["query", &bundle, &intent]));
    let published_query = success(priora(&[
        "query",
        "--base-url",
        &base,
        "--cache-dir",
        cache,
        &intent,
    ]));
    assert_eq!(published_query, local_query);

    let local_ask = success(priora(&["ask-search", &bundle]));
    let published_ask = success(priora(&[
        "ask-search",
        "--base-url",
        &base,
        "--cache-dir",
        cache,
    ]));
    assert_eq!(published_ask, local_ask);
    assert!(
        published_ask.contains("Skipped during collection:"),
        "{published_ask}"
    );
    for id in skipped_ids {
        assert!(
            published_ask.contains(&id),
            "answer lacks skipped {id}:\n{published_ask}"
        );
    }
    let requests = server.requests();
    assert!(
        requests
            .iter()
            .any(|path| path.ends_with("/search-index.parquet")),
        "the published answer did not fetch the index:\n{requests:?}"
    );
    assert!(
        requests.iter().all(|path| path.starts_with("/v1/")),
        "a request left the v1 prefix:\n{requests:?}"
    );

    server.clear_requests();
    let offline_query = success(priora(&[
        "query",
        "--offline",
        "--base-url",
        &base,
        "--cache-dir",
        cache,
        &intent,
    ]));
    let offline_ask = success(priora(&[
        "ask-search",
        "--offline",
        "--base-url",
        &base,
        "--cache-dir",
        cache,
    ]));
    assert_eq!(offline_query, local_query);
    assert_eq!(offline_ask, local_ask);
    assert!(
        server.requests().is_empty(),
        "an --offline run contacted the published tree: {:?}",
        server.requests()
    );
}
