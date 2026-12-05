//! The Release workflow starts from main with an optional bump input, computes
//! the next version with the committed script, and keeps the publish and tap
//! guards.

use std::fs;
use std::path::Path;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

fn release_workflow() -> String {
    fs::read_to_string(Path::new(MANIFEST).join(".github/workflows/release.yml"))
        .expect("read .github/workflows/release.yml")
}

fn top_level_section<'a>(text: &'a str, name: &str) -> &'a str {
    let header = format!("{name}:");
    let start = text
        .lines()
        .position(|line| line == header)
        .unwrap_or_else(|| panic!("missing top-level '{name}:' in release.yml"));
    let lines: Vec<&str> = text.lines().collect();
    let end = start
        + 1
        + lines[start + 1..]
            .iter()
            .position(|line| !line.is_empty() && !line.starts_with(' ') && !line.starts_with('#'))
            .unwrap_or(lines.len() - start - 1);
    let begin = text
        .lines()
        .take(start)
        .map(|line| line.len() + 1)
        .sum::<usize>();
    let stop = text
        .lines()
        .take(end)
        .map(|line| line.len() + 1)
        .sum::<usize>()
        .min(text.len());
    &text[begin..stop]
}

fn job_block(jobs: &str, name: &str) -> String {
    let header = format!("  {name}:");
    let lines: Vec<&str> = jobs.lines().collect();
    let start = lines
        .iter()
        .position(|line| *line == header)
        .unwrap_or_else(|| panic!("missing job '{name}' in release.yml"));
    let end = start
        + 1
        + lines[start + 1..]
            .iter()
            .position(|line| {
                line.starts_with("  ") && !line.starts_with("    ") && !line.starts_with("  #")
            })
            .unwrap_or(lines.len() - start - 1);
    lines[start..end].join("\n")
}

fn parse_needs(job: &str) -> Vec<String> {
    for line in job.lines() {
        let trimmed = line.trim();
        let Some(value) = trimmed.strip_prefix("needs:") else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let value = value.trim_start_matches('[').trim_end_matches(']');
        return value
            .split(',')
            .map(|item| item.trim().to_owned())
            .filter(|item| !item.is_empty())
            .collect();
    }
    Vec::new()
}

fn workflow_dispatch_section(on: &str) -> String {
    let lines: Vec<&str> = on.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.trim() == "workflow_dispatch:")
        .unwrap_or_else(|| panic!("missing workflow_dispatch in release.yml"));
    let end = start
        + 1
        + lines[start + 1..]
            .iter()
            .position(|line| {
                let trimmed = line.trim();
                (!line.starts_with(' ') && !line.starts_with('\t') && !trimmed.is_empty())
                    || (line.starts_with("  ")
                        && !line.starts_with("    ")
                        && !line.starts_with("  #")
                        && trimmed.ends_with(':')
                        && trimmed != "workflow_dispatch:")
            })
            .unwrap_or(lines.len() - start - 1);
    lines[start..end].join("\n")
}

#[test]
fn release_workflow_is_one_click_from_main() {
    let text = release_workflow();
    let on = top_level_section(&text, "on");
    let dispatch = workflow_dispatch_section(on);
    assert!(
        dispatch.contains("workflow_dispatch:"),
        "release.yml must be triggered by workflow_dispatch"
    );
    assert!(
        !dispatch.contains("inputs.version")
            && !dispatch.contains("version:")
            && !text.contains("inputs.version")
            && !text.contains("inputs.notes"),
        "version and notes must not be workflow inputs; got:\n{dispatch}"
    );
    // "version:" also appears in comments? We asserted dispatch shouldn't have a
    // version input. The bump input is the only allowed input, optional, default auto.
    assert!(
        dispatch.contains("bump:"),
        "workflow_dispatch may only add an optional bump input; got:\n{dispatch}"
    );
    assert!(
        dispatch.contains("default: auto"),
        "bump must default to auto so Run with no changes still works; got:\n{dispatch}"
    );
    assert!(
        !dispatch.contains("required: true"),
        "workflow_dispatch must have no required inputs so Run on main works with no changes; got:\n{dispatch}"
    );
    for choice in ["auto", "patch", "minor", "major"] {
        assert!(
            dispatch.contains(choice),
            "bump choices must include {choice}; got:\n{dispatch}"
        );
    }

    assert!(
        text.contains("scripts/compute-next-version.py"),
        "the release version must be computed by scripts/compute-next-version.py"
    );
    assert!(
        text.contains("scripts/set-package-version.py"),
        "Cargo.toml and Cargo.lock must be updated by scripts/set-package-version.py"
    );
    assert!(
        text.contains("--generate-notes"),
        "gh release create must use --generate-notes"
    );

    let jobs = top_level_section(&text, "jobs");
    let publish_needs = parse_needs(&job_block(jobs, "publish"));
    assert!(
        publish_needs.iter().any(|name| name == "build"),
        "publish must depend on build; needs={publish_needs:?}"
    );
    let tap_needs = parse_needs(&job_block(jobs, "tap"));
    assert!(
        tap_needs.iter().any(|name| name == "publish"),
        "tap must depend on publish; needs={tap_needs:?}"
    );

    assert!(
        text.contains("GITHUB_REF_NAME") && text.contains("main"),
        "release.yml must refuse to run off main"
    );
    assert!(
        text.contains(r#"${GITHUB_REF_NAME}" != "main""#)
            || text.contains(r#""${GITHUB_REF_NAME}" != "main""#),
        "the main-only guard must compare GITHUB_REF_NAME to main"
    );
    assert!(
        text.contains("chore(release):"),
        "release.yml must skip a second bump when HEAD is already a release commit"
    );
    assert!(
        text.contains("already exists")
            && text.contains("Merge more commits to bump the version before releasing."),
        "release.yml must fail when the computed tag already exists"
    );
    assert!(
        text.contains("RELEASE_APP_ID") && text.contains("RELEASE_APP_PRIVATE_KEY"),
        "the bump commit must be pushed with the same GitHub App secrets as edgesentry-rs"
    );
    assert!(
        text.contains("HOMEBREW_TAP_TOKEN"),
        "the tap job must keep using HOMEBREW_TAP_TOKEN"
    );
    assert!(
        text.contains("ref: ${{ needs.prepare.outputs.tag }}")
            || text.contains("ref: ${{ needs.bump.outputs.tag }}"),
        "build must check out the release tag, not the pre-bump commit"
    );
}

#[test]
fn already_published_release_allows_tap_retry() {
    let text = release_workflow();
    let jobs = top_level_section(&text, "jobs");
    let prepare = job_block(jobs, "prepare");
    let build = job_block(jobs, "build");
    let publish = job_block(jobs, "publish");
    let tap = job_block(jobs, "tap");

    let prepare_blocks_rerun =
        prepare.contains("already published and immutable") && prepare.contains("exit 1");
    assert!(
        !prepare_blocks_rerun,
        "prepare must not exit 1 when the release is already published, so a later tap retry can run"
    );
    assert!(
        prepare.contains("already_published"),
        "prepare must record that the release is already published so later jobs can skip mutations"
    );

    assert!(
        build.contains("already_published"),
        "build must see the already-published flag and skip asset uploads"
    );
    let upload_idx = build
        .find("gh release upload")
        .expect("build must still contain gh release upload for the first-publish path");
    let before_upload = &build[..upload_idx];
    assert!(
        before_upload.contains("already_published")
            || before_upload.contains("IS_DRAFT")
            || before_upload.contains("isDraft"),
        "gh release upload must be guarded so a published release's assets are not changed"
    );

    assert!(
        parse_needs(&publish).iter().any(|name| name == "build"),
        "publish must still depend on build"
    );
    let tap_needs = parse_needs(&tap);
    assert!(
        tap_needs.iter().any(|name| name == "publish"),
        "tap must still depend on publish; needs={tap_needs:?}"
    );
    let tap_runs_if_publish_skipped = tap.contains("skipped")
        && (tap.contains("needs.publish.result") || tap.contains("needs['publish']"));
    let publish_still_runs = !publish.contains("if:")
        || publish.contains("already_published")
        || publish.contains("if: ${{ always() }}");
    assert!(
        tap_runs_if_publish_skipped || publish_still_runs,
        "tap must still run when the release is already published, either because publish is a successful no-op or because tap runs when publish is skipped"
    );
}
