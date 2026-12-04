use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("priora-preflight-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).expect("temporary directory");
        Self(path)
    }

    fn copy_bundle(&self, name: &str) -> PathBuf {
        let source = fixture(&format!("bundles/{name}"));
        let destination = self.0.join(name);
        fs::create_dir(&destination).expect("bundle copy directory");
        for entry in fs::read_dir(&source).expect("bundle fixture") {
            let entry = entry.expect("bundle entry");
            fs::copy(entry.path(), destination.join(entry.file_name())).expect("bundle file copy");
        }
        destination
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
}

fn priora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .args(args)
        .output()
        .expect("run priora")
}

fn priora_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_priora"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run priora in directory")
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

fn file_hashes(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for entry in fs::read_dir(root).expect("read bundle dir") {
        let entry = entry.expect("bundle entry");
        let path = entry.path();
        if path.is_file() {
            out.insert(
                path.file_name().unwrap().into(),
                fs::read(&path).expect("read bundle file"),
            );
        }
    }
    out
}

fn dir_file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn golden_cli_matches_committed_expected_output() {
    let bundle = fixture("bundles/so101-search");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/preflight-expected.txt"
    ));
    assert_eq!(
        success(priora(&[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ])),
        expected
    );
}

#[test]
fn so101_pinned_bundle_cli_matches_committed_golden_output() {
    let bundle = fixture("bundles/so101-pinned");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    let expected = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/overlays/preflight-expected-pinned.txt"
    ));
    assert_eq!(
        success(priora(&[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ])),
        expected
    );
}

#[test]
fn preflight_leaves_bundle_and_overlay_bytes_unchanged() {
    let temp = TempDir::new("read-only");
    let bundle = temp.copy_bundle("so101-search");
    let overlay_src = fixture("overlays/so101-mjcf-pin.json");
    let overlay = temp.path().join("overlay.json");
    fs::copy(&overlay_src, &overlay).expect("copy overlay");
    let before_bundle = file_hashes(&bundle);
    let overlay_before = fs::read(&overlay).expect("overlay bytes");
    let empty_cwd = temp.path().join("empty-cwd");
    fs::create_dir(&empty_cwd).expect("empty cwd");
    success(priora_in(
        &empty_cwd,
        &[
            "preflight",
            &bundle.display().to_string(),
            &overlay.display().to_string(),
        ],
    ));
    assert_eq!(file_hashes(&bundle), before_bundle);
    assert_eq!(fs::read(&overlay).expect("overlay after"), overlay_before);
    assert!(dir_file_names(&empty_cwd).is_empty());
}

#[test]
fn preflight_does_not_leak_local_overlay_into_later_bundle() {
    let temp = TempDir::new("bundle-after-preflight");
    let bundle = temp.copy_bundle("so101-search");
    let probe_overlay = temp.path().join("probe.json");
    let raw = fs::read_to_string(fixture("overlays/so101-mjcf-pin.json")).expect("overlay fixture");
    let raw = raw
        .replace("so101-mjcf-pin-example", "zz-local-probe")
        .replace(
            "608122e9ac330a753735f2e18aee73338e9ac407",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        );
    fs::write(&probe_overlay, raw).expect("probe overlay");
    success(priora(&[
        "preflight",
        &bundle.display().to_string(),
        &probe_overlay.display().to_string(),
    ]));
    let out_bundle = temp.path().join("out-bundle");
    success(priora(&[
        "bundle",
        &fixture("live").display().to_string(),
        &out_bundle.display().to_string(),
        "preflight-leak-check",
    ]));
    let needles = ["zz-local-probe", "local:", "aaaaaaaaaaaaaaaa"];
    for entry in fs::read_dir(&out_bundle).expect("out bundle files") {
        let path = entry.expect("entry").path();
        let bytes = fs::read(&path).expect("read produced bundle file");
        for needle in needles {
            assert!(
                !bytes
                    .windows(needle.len())
                    .any(|window| window == needle.as_bytes()),
                "{} must not contain {needle:?}",
                path.display()
            );
        }
    }
}

#[test]
fn cli_refusals_exit_two_with_empty_stdout() {
    let bundle = fixture("bundles/so101-search");
    let overlay = fixture("overlays/so101-mjcf-pin.json");
    failure(
        &priora(&[
            "preflight",
            "/no/such/bundle",
            &overlay.display().to_string(),
        ]),
        "manifest",
    );
    failure(
        &priora(&[
            "preflight",
            &bundle.display().to_string(),
            "/no/such/overlay.json",
        ]),
        "overlay",
    );
    failure(
        &priora(&["preflight", &bundle.display().to_string()]),
        "preflight",
    );
}
