//! The release bump script must follow the edgesentry-rs commit rule, honour
//! an explicit bump override, and reuse the current version when there is no
//! previous tag.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

fn script() -> PathBuf {
    Path::new(MANIFEST).join("scripts/compute-next-version.py")
}

fn run(current: &str, last_tag: Option<&str>, commits: &str, bump: &str) -> Output {
    let mut command = Command::new("python3");
    command.arg(script());
    command.args(["--current-version", current, "--bump", bump]);
    match last_tag {
        Some(tag) => {
            command.args(["--last-tag", tag]);
        }
        None => {
            command.args(["--last-tag", ""]);
        }
    }
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().expect("spawn compute-next-version.py");
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(commits.as_bytes())
        .expect("write commits");
    child.wait_with_output().expect("wait")
}

fn fields(output: &Output) -> BTreeMap<String, String> {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            Some((key.to_owned(), value.to_owned()))
        })
        .collect()
}

fn expect(
    current: &str,
    last_tag: Option<&str>,
    commits: &str,
    bump: &str,
    next: &str,
    kind: &str,
) {
    let got = fields(&run(current, last_tag, commits, bump));
    assert_eq!(
        (
            got.get("next_version").map(String::as_str),
            got.get("bump_kind").map(String::as_str),
            got.get("current_version").map(String::as_str)
        ),
        (Some(next), Some(kind), Some(current)),
        "current={current} last_tag={last_tag:?} bump={bump} commits={commits:?} got={got:?}"
    );
}

fn git(dir: &Path, args: &[&str]) -> Output {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "priora-test")
        .env("GIT_AUTHOR_EMAIL", "priora-test@example.com")
        .env("GIT_COMMITTER_NAME", "priora-test")
        .env("GIT_COMMITTER_EMAIL", "priora-test@example.com")
        .args(args)
        .output()
        .expect("git");
    assert_eq!(
        output.status.code(),
        Some(0),
        "git {args:?}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn expect_from_git_commit(
    current: &str,
    last_tag: &str,
    subject: &str,
    body: &str,
    bump: &str,
    next: &str,
    kind: &str,
) {
    let root = Path::new(MANIFEST).join(format!(
        "target/compute-next-version-git-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("temp git dir");
    git(&root, &["init", "-b", "main"]);
    git(&root, &["config", "user.name", "priora-test"]);
    git(&root, &["config", "user.email", "priora-test@example.com"]);
    fs::write(root.join("README"), "base\n").expect("write base");
    git(&root, &["add", "README"]);
    git(&root, &["commit", "-m", "initial"]);
    git(&root, &["tag", last_tag]);
    fs::write(root.join("README"), "changed\n").expect("write change");
    git(&root, &["add", "README"]);
    git(&root, &["commit", "-m", subject, "-m", body]);
    let output = Command::new("python3")
        .current_dir(&root)
        .arg(script())
        .args([
            "--from-git",
            "--current-version",
            current,
            "--last-tag",
            last_tag,
            "--bump",
            bump,
        ])
        .output()
        .expect("compute-next-version.py --from-git");
    let got = fields(&output);
    let _ = fs::remove_dir_all(&root);
    assert_eq!(
        (
            got.get("next_version").map(String::as_str),
            got.get("bump_kind").map(String::as_str),
            got.get("current_version").map(String::as_str)
        ),
        (Some(next), Some(kind), Some(current)),
        "from-git subject={subject:?} body={body:?} bump={bump} got={got:?}"
    );
}

#[test]
fn no_previous_tag_reuses_the_current_version() {
    expect(
        "0.1.4",
        None,
        "feat: add something\n",
        "auto",
        "0.1.4",
        "initial",
    );
}

#[test]
fn no_previous_tag_ignores_an_explicit_major_override() {
    expect(
        "0.1.4",
        None,
        "feat!: breaking\n",
        "major",
        "0.1.4",
        "initial",
    );
}

#[test]
fn auto_patch_for_fix_and_unconventional_commits() {
    expect(
        "0.1.4",
        Some("v0.1.4"),
        "fix: typo\n",
        "auto",
        "0.1.5",
        "patch",
    );
    expect(
        "0.1.4",
        Some("v0.1.4"),
        "Record prose describes statements with evidence kind and README source\n",
        "auto",
        "0.1.5",
        "patch",
    );
    expect("0.1.4", Some("v0.1.4"), "", "auto", "0.1.5", "patch");
    expect(
        "0.1.4",
        Some("v0.1.4"),
        "docs: typo\n",
        "auto",
        "0.1.5",
        "patch",
    );
}

#[test]
fn auto_minor_for_feat_commits() {
    expect(
        "0.1.4",
        Some("v0.1.4"),
        "fix: typo\n\nfeat: add a flag\n",
        "auto",
        "0.2.0",
        "minor",
    );
    expect(
        "1.2.3",
        Some("v1.2.3"),
        "feat(cli): add a flag\n",
        "auto",
        "1.3.0",
        "minor",
    );
}

#[test]
fn auto_major_for_breaking_change_and_bang_types() {
    expect(
        "0.1.4",
        Some("v0.1.4"),
        "chore: prep\n\nBREAKING CHANGE: drop the old flag\n",
        "auto",
        "1.0.0",
        "major",
    );
    expect(
        "1.2.3",
        Some("v1.2.3"),
        "feat!: rename the command\n",
        "auto",
        "2.0.0",
        "major",
    );
    expect(
        "1.2.3",
        Some("v1.2.3"),
        "fix(parser)!: reject the old syntax\n",
        "auto",
        "2.0.0",
        "major",
    );
}

#[test]
fn explicit_bump_overrides_the_commit_rule() {
    expect(
        "0.1.4",
        Some("v0.1.4"),
        "feat: add a flag\n",
        "patch",
        "0.1.5",
        "patch",
    );
    expect(
        "0.1.4",
        Some("v0.1.4"),
        "feat!: breaking\n\nBREAKING CHANGE: yes\n",
        "patch",
        "0.1.5",
        "patch",
    );
    expect(
        "0.1.4",
        Some("v0.1.4"),
        "fix: typo\n",
        "minor",
        "0.2.0",
        "minor",
    );
    expect(
        "0.1.4",
        Some("v0.1.4"),
        "fix: typo\n",
        "major",
        "1.0.0",
        "major",
    );
    expect(
        "0.1.4",
        Some("v0.1.4"),
        "feat: add a flag\n",
        "auto",
        "0.2.0",
        "minor",
    );
}

#[test]
fn body_only_feat_line_under_a_fix_subject_is_patch() {
    expect_from_git_commit(
        "0.1.4",
        "v0.1.4",
        "fix: typo in the help text",
        "feat: this is only in the body",
        "auto",
        "0.1.5",
        "patch",
    );
}

#[test]
fn body_only_bang_type_under_a_fix_subject_is_patch() {
    expect_from_git_commit(
        "0.1.4",
        "v0.1.4",
        "fix: typo in the help text",
        "feat!: this is only in the body",
        "auto",
        "0.1.5",
        "patch",
    );
}

#[test]
fn breaking_change_footer_under_a_fix_subject_is_still_major() {
    expect_from_git_commit(
        "0.1.4",
        "v0.1.4",
        "fix: typo in the help text",
        "BREAKING CHANGE: drop the old flag",
        "auto",
        "1.0.0",
        "major",
    );
}

#[test]
fn set_package_version_updates_cargo_toml_and_root_lock_entry() {
    let root = Path::new(MANIFEST).join("target/compute-next-version-set");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("temp dir");
    let cargo_toml = root.join("Cargo.toml");
    let cargo_lock = root.join("Cargo.lock");
    fs::write(
        &cargo_toml,
        "[package]\nname = \"priora\"\nversion = \"0.1.4\"\n\n[dependencies]\nrelate = \"1.0.0\"\n",
    )
    .expect("toml");
    fs::write(
        &cargo_lock,
        "# This file is automatically @generated by Cargo.\nversion = 4\n\n[[package]]\nname = \"priora\"\nversion = \"0.1.4\"\ndependencies = [\n \"relate\",\n]\n\n[[package]]\nname = \"relate\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n",
    )
    .expect("lock");
    let output = Command::new("python3")
        .arg(Path::new(MANIFEST).join("scripts/set-package-version.py"))
        .args([
            "0.1.5",
            "--cargo-toml",
            cargo_toml.to_str().unwrap(),
            "--cargo-lock",
            cargo_lock.to_str().unwrap(),
        ])
        .output()
        .expect("set-package-version.py");
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let toml = fs::read_to_string(&cargo_toml).expect("read toml");
    let lock = fs::read_to_string(&cargo_lock).expect("read lock");
    assert!(toml.contains("version = \"0.1.5\""));
    assert!(lock.contains("name = \"priora\"\nversion = \"0.1.5\""));
    assert!(lock.contains("name = \"relate\"\nversion = \"1.0.0\""));
    let _ = fs::remove_dir_all(&root);
}
