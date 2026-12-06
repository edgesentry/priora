use std::fs;
use std::path::{Path, PathBuf};

use saphyr::{LoadableYamlNode, Scalar, Yaml};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("priora-template-pins-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temporary directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ExtractedUses {
    path: PathBuf,
    value: String,
}

fn strip_action_quotes_and_comment(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if let Some(rest) = trimmed.strip_prefix('\'') {
        let (inner, after) = rest.split_once('\'')?;
        let trailing = after.trim_start();
        if trailing.is_empty() || trailing.starts_with('#') {
            return Some(inner);
        }
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let (inner, after) = rest.split_once('"')?;
        let trailing = after.trim_start();
        if trailing.is_empty() || trailing.starts_with('#') {
            return Some(inner);
        }
        return None;
    }
    let token = trimmed.split_whitespace().next().unwrap_or("");
    Some(token.split('#').next().unwrap_or(""))
}

fn template_action_ref_is_pinned(value: &str) -> bool {
    let Some(action) = strip_action_quotes_and_comment(value) else {
        return false;
    };
    if action.is_empty() {
        return false;
    }
    if (action.starts_with("./") || action.starts_with("../")) && !action.contains('@') {
        return true;
    }
    let Some((name, sha)) = action.rsplit_once('@') else {
        return false;
    };
    if name.contains("://") || name.chars().any(char::is_whitespace) {
        return false;
    }
    let mut segments = name.split('/');
    let owner = segments.next().unwrap_or("");
    let repo = segments.next().unwrap_or("");
    if owner.is_empty() || repo.is_empty() {
        return false;
    }
    sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn collect_yaml_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .expect("templates directory")
        .map(|entry| entry.expect("template entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_yaml_files(&path, out);
        } else {
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if ext == "yml" || ext == "yaml" {
                out.push(path);
            }
        }
    }
}

fn collect_uses_from_yaml(node: &Yaml<'_>, path: &Path, out: &mut Vec<ExtractedUses>) {
    match node {
        Yaml::Mapping(map) => {
            for (key, val) in map {
                let is_uses = matches!(key, Yaml::Value(Scalar::String(k)) if k == "uses");
                if is_uses {
                    let value = match val {
                        Yaml::Value(Scalar::String(s)) => s.trim().to_owned(),
                        _ => String::new(),
                    };
                    out.push(ExtractedUses {
                        path: path.to_path_buf(),
                        value,
                    });
                }
                collect_uses_from_yaml(val, path, out);
            }
        }
        Yaml::Sequence(seq) => {
            for item in seq {
                collect_uses_from_yaml(item, path, out);
            }
        }
        _ => {}
    }
}

fn extract_uses_from_dir(dir: &Path) -> Result<Vec<ExtractedUses>, String> {
    let mut files = Vec::new();
    collect_yaml_files(dir, &mut files);
    let mut results = Vec::new();
    for path in files {
        let text =
            fs::read_to_string(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
        let docs = Yaml::load_from_str(&text)
            .map_err(|err| format!("parse YAML {}: {err}", path.display()))?;
        for doc in &docs {
            collect_uses_from_yaml(doc, &path, &mut results);
        }
    }
    Ok(results)
}

fn verify_template_dir_pins(dir: &Path) -> Result<usize, Vec<String>> {
    let entries = extract_uses_from_dir(dir).map_err(|err| vec![err])?;
    let mut errors = Vec::new();
    for entry in &entries {
        if !template_action_ref_is_pinned(&entry.value) {
            errors.push(format!(
                "{}: uses is not pinned to a 40-hex commit SHA: {}",
                entry.path.display(),
                entry.value
            ));
        }
    }
    if errors.is_empty() {
        Ok(entries.len())
    } else {
        Err(errors)
    }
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
    let checked = verify_template_dir_pins(&dir).unwrap_or_else(|errors| {
        panic!("unpinned template actions:\n{}", errors.join("\n"));
    });
    assert!(
        checked > 0,
        "templates must contain at least one uses entry to pin"
    );
}

#[test]
fn extract_uses_covers_nested_flow_tab_multiline_and_ignores_run_blocks() {
    let tmp = TempDir::new("extractor");
    let nested_dir = tmp.0.join("nested");
    fs::create_dir_all(&nested_dir).expect("create nested dir");

    fs::write(
        nested_dir.join("sub.yaml"),
        "jobs:\n  build:\n    steps:\n      - uses: actions/checkout@v4\n",
    )
    .expect("write nested yaml");

    fs::write(
        tmp.0.join("variants.yml"),
        concat!(
            "jobs:\n",
            "  test:\n",
            "    steps:\n",
            "      - { uses: actions/cache@v4 }\n",
            "      -\tuses: actions/setup-node@v4\n",
            "      - uses:\n",
            "          actions/upload-artifact@v4\n",
            "      - uses: >-\n",
            "          actions/download-artifact@v4\n",
            "      - name: script with uses text\n",
            "        run: |\n",
            "          echo 'uses: fake/action@v1'\n",
            "          - uses: fake/list-action@main\n",
        ),
    )
    .expect("write variants yml");

    let extracted = extract_uses_from_dir(&tmp.0).expect("valid YAML fixtures should parse");
    let values: Vec<&str> = extracted.iter().map(|e| e.value.as_str()).collect();
    assert_eq!(
        values.len(),
        5,
        "expected exactly 5 real uses entries (nested, flow, tab, 2x multiline) and 0 from run block; got: {values:?}"
    );
    assert!(values.contains(&"actions/checkout@v4"));
    assert!(values.contains(&"actions/cache@v4"));
    assert!(values.contains(&"actions/setup-node@v4"));
    assert!(values.contains(&"actions/upload-artifact@v4"));
    assert!(values.contains(&"actions/download-artifact@v4"));

    let errors = verify_template_dir_pins(&tmp.0)
        .expect_err("all 5 unpinned uses entries must fail pin verification");
    assert_eq!(errors.len(), 5, "expected 5 pin errors, got: {errors:?}");

    // Malformed YAML must fail verification rather than being silently skipped.
    let bad_yaml_dir = TempDir::new("invalid-yaml");
    fs::write(bad_yaml_dir.0.join("bad.yml"), "steps:\n  - [unclosed\n").expect("write bad yaml");
    let bad_errors = verify_template_dir_pins(&bad_yaml_dir.0)
        .expect_err("malformed YAML must fail verification");
    assert!(
        bad_errors.iter().any(|err| err.contains("parse YAML")),
        "expected YAML parse error, got: {bad_errors:?}"
    );
}

#[test]
fn template_action_ref_is_pinned_handles_quotes_prefixes_and_local_actions() {
    // Quoted 40-hex SHAs must pass (with or without trailing comments).
    assert!(template_action_ref_is_pinned(
        "'actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02'"
    ));
    assert!(template_action_ref_is_pinned(
        "\"actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02\""
    ));
    assert!(template_action_ref_is_pinned(
        "'actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02' # v4.6.2"
    ));
    assert!(template_action_ref_is_pinned(
        "\"actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02\" # v4.6.2"
    ));

    // Empty or malformed owner/repo prefixes must fail.
    assert!(!template_action_ref_is_pinned(
        "@ea165f8d65b6e75b540449e92b4886f43607fa02"
    ));
    assert!(!template_action_ref_is_pinned(
        "repo@ea165f8d65b6e75b540449e92b4886f43607fa02"
    ));
    assert!(!template_action_ref_is_pinned(
        "/repo@ea165f8d65b6e75b540449e92b4886f43607fa02"
    ));
    assert!(!template_action_ref_is_pinned(
        "owner/@ea165f8d65b6e75b540449e92b4886f43607fa02"
    ));

    // Local repository actions (./ or ../ without @) must pass.
    assert!(template_action_ref_is_pinned("./.github/actions/build"));
    assert!(template_action_ref_is_pinned("'./local-action'"));
    assert!(template_action_ref_is_pinned(
        "\"../shared/action\" # local"
    ));

    // Local prefix with @, docker://, empty, tags, short or uppercase SHAs must fail.
    assert!(!template_action_ref_is_pinned("./local-action@v1"));
    assert!(!template_action_ref_is_pinned("docker://alpine:3.19"));
    assert!(!template_action_ref_is_pinned(""));
    assert!(!template_action_ref_is_pinned("\"\""));
    assert!(!template_action_ref_is_pinned("''"));
    assert!(!template_action_ref_is_pinned("actions/checkout@v4"));
    assert!(!template_action_ref_is_pinned(
        "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa0"
    ));
    assert!(!template_action_ref_is_pinned(
        "actions/upload-artifact@EA165F8D65B6E75B540449E92B4886F43607FA02"
    ));
}
