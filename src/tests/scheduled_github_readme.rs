use std::fs;
use std::path::Path;

use crate::github_readme::decode_base64;
use crate::parquet::read_table;
use crate::scheduled::{ScheduledDefinition, ScheduledQuery, ScheduledStopReason};
use crate::scheduled_checkpoint::{prepare_scheduled_state, scheduled_definition_sha256};
use crate::scheduled_parallel::with_scheduled_context;
use crate::search::github_repositories_query_url;
use crate::skipped::{SkipReason, SkippedCandidate};

use super::scheduled_resume::{
    assert_valid_bundle, checkpoint, collected, definition as resume_definition, run, skips,
    temp_dir, Run, REPO_SHA,
};
use super::scheduled_support::{base_responses, response, serve_menagerie_root, ResponseMap};
use super::support::{github_readme_api_url, github_readme_json, APACHE_HEADER};

type RepoSpec = (String, String, String);

fn github_definition(count: usize) -> ScheduledDefinition {
    let mut definition = resume_definition(0);
    definition.github_repositories = vec![ScheduledQuery {
        query: "robots".to_owned(),
        limit: count,
    }];
    definition
}

fn repo_head_url(id: &str) -> String {
    format!("https://api.github.com/repos/{id}/commits/HEAD")
}

fn repo_license_url(id: &str) -> String {
    format!("https://raw.githubusercontent.com/{id}/{REPO_SHA}/LICENSE")
}

fn github_listing(ids: &[String]) -> String {
    let entries = ids
        .iter()
        .map(|id| format!(r#"{{"full_name":"{id}"}}"#))
        .collect::<Vec<_>>();
    format!(r#"{{"items":[{}]}}"#, entries.join(","))
}

fn serve_successful_repository(responses: &mut ResponseMap, id: &str, path: &str, readme: &str) {
    responses.insert(
        repo_head_url(id),
        response(200, format!(r#"{{"sha":"{REPO_SHA}"}}"#)),
    );
    responses.insert(
        github_readme_api_url(id, REPO_SHA),
        response(200, github_readme_json(path, readme)),
    );
    responses.insert(repo_license_url(id), response(200, APACHE_HEADER));
}

fn repository_responses(specs: &[RepoSpec]) -> ResponseMap {
    let mut responses = base_responses();
    serve_menagerie_root(&mut responses, &[]);
    let ids = specs
        .iter()
        .map(|(id, _, _)| id.clone())
        .collect::<Vec<_>>();
    responses.insert(
        github_repositories_query_url("robots", specs.len()),
        response(200, github_listing(&ids)),
    );
    for (id, path, readme) in specs {
        serve_successful_repository(&mut responses, id, path, readme);
    }
    responses
}

fn spec(id: &str, path: &str, readme: &str) -> RepoSpec {
    (id.to_owned(), path.to_owned(), readme.to_owned())
}

fn cell<'a>(row: &'a [(String, Option<String>)], name: &str) -> Option<&'a str> {
    row.iter()
        .find(|(column, _)| column == name)
        .and_then(|(_, value)| value.as_deref())
}

fn node_row<'a>(
    rows: &'a [Vec<(String, Option<String>)>],
    id: &str,
) -> &'a [(String, Option<String>)] {
    rows.iter()
        .find(|row| cell(row, "id") == Some(id))
        .unwrap_or_else(|| panic!("node '{id}' must be collected"))
}

fn table_rows(out: &str) -> Vec<Vec<(String, Option<String>)>> {
    read_table(&format!("{out}/nodes.parquet")).expect("read nodes")
}

fn note(id: &str, url: &str, reason: SkipReason) -> SkippedCandidate {
    SkippedCandidate::new(id, url, reason).expect("skip note")
}

fn request_count(run: &Run, url: &str) -> usize {
    run.log.iter().filter(|logged| *logged == url).count()
}

fn variant_readme(path: &str) -> String {
    format!(
        "URDF model for SO-101 — café robot. {path} carries enough descriptive detail for the encoded response to wrap across lines.\n"
    )
}

#[test]
fn readme_name_and_extension_variants_are_decoded_and_collected() {
    let paths = [
        ("ghreadme/upper", "readme.MD"),
        ("ghreadme/mixed", "ReadMe.md"),
        ("ghreadme/rst", "README.rst"),
    ];
    let specs = paths
        .iter()
        .map(|(id, path)| spec(id, path, &variant_readme(path)))
        .collect::<Vec<_>>();
    let responses = repository_responses(&specs);
    for (id, _) in paths {
        let body = &responses
            .get(&github_readme_api_url(id, REPO_SHA))
            .expect("README endpoint response")
            .body;
        assert!(
            body.contains("\\n"),
            "the encoded fixture must carry line breaks: {body}"
        );
    }
    let (state_dir, _state_guard) = temp_dir("github-readme-variants-state");
    let run = run(
        "github-readme-variants",
        &github_definition(specs.len()),
        Some(&state_dir),
        responses,
    );

    assert_eq!(run.stop_reason(), ScheduledStopReason::Complete);
    let rows = table_rows(&run.out);
    let manifest =
        fs::read_to_string(format!("{state_dir}/pins/manifest.json")).expect("scheduled manifest");
    for (id, path, readme) in &specs {
        let row = node_row(&rows, id);
        assert_eq!(cell(row, "kind"), Some("SimulationAsset"));
        assert!(
            manifest.contains(&format!(
                "\"readme_url\": \"https://github.com/{id}/blob/{REPO_SHA}/{path}\""
            )),
            "manifest lacks the actual README path for {id}: {manifest}"
        );
        let pinned = fs::read_to_string(format!("{state_dir}/pins/search/github/{id}/README.md"))
            .expect("README pin");
        assert_eq!(&pinned, readme, "decoded README bytes differ for {id}");
        assert!(pinned.contains('é') && pinned.contains('—'));
    }
    assert_valid_bundle(&run.out, "github-readme-variants");
}

#[test]
fn missing_readme_skips_one_repository_and_later_repositories_are_collected() {
    let specs = vec![
        spec("ghmissing/first", "README.md", "URDF model for SO-101.\n"),
        spec("ghmissing/missing", "README.md", "URDF model for SO-101.\n"),
        spec("ghmissing/later", "README.md", "MJCF model for SO-101.\n"),
    ];
    let mut responses = repository_responses(&specs);
    let missing_url = github_readme_api_url("ghmissing/missing", REPO_SHA);
    responses.insert(missing_url.clone(), response(404, "missing"));

    let run = run(
        "github-readme-missing",
        &github_definition(specs.len()),
        None,
        responses,
    );
    assert_eq!(run.stop_reason(), ScheduledStopReason::Complete);
    let expected = vec![note(
        "ghmissing/missing",
        &missing_url,
        SkipReason::MissingMetadataFile,
    )];
    assert_eq!(skips(&run.out), expected);
    let kept = collected(&run.out, "ghmissing/");
    assert_eq!(
        kept,
        ["ghmissing/first".to_owned(), "ghmissing/later".to_owned()]
    );
    assert_valid_bundle(&run.out, "github-readme-missing");
}

#[test]
fn unavailable_head_or_readme_statuses_skip_the_repository_and_the_run_continues() {
    for (target_kind, status) in [("head", 404), ("readme", 403)] {
        let prefix = format!("ghunavailable/{target_kind}");
        let missing = format!("{prefix}-missing");
        let later = format!("{prefix}-later");
        let specs = vec![
            spec(&missing, "README.md", "URDF model for SO-101.\n"),
            spec(&later, "README.md", "URDF model for SO-101.\n"),
        ];
        let mut responses = repository_responses(&specs);
        let target = if target_kind == "head" {
            repo_head_url(&missing)
        } else {
            github_readme_api_url(&missing, REPO_SHA)
        };
        responses.insert(target.clone(), response(status, "unavailable"));

        let run = run(
            &format!("github-readme-unavailable-{target_kind}"),
            &github_definition(specs.len()),
            None,
            responses,
        );
        assert_eq!(run.stop_reason(), ScheduledStopReason::Complete);
        let expected = vec![note(&missing, &target, SkipReason::UnavailableRemoteItem)];
        assert_eq!(skips(&run.out), expected);
        assert_eq!(collected(&run.out, &prefix), [later]);
        assert_eq!(
            with_scheduled_context(|context| context.unavailable_item_skips)
                .expect("scheduled context"),
            1
        );
    }
}

#[test]
fn server_error_on_the_readme_endpoint_stays_fatal() {
    let specs = vec![spec(
        "ghfatal/server",
        "README.md",
        "URDF model for SO-101.\n",
    )];
    let mut responses = repository_responses(&specs);
    let target = github_readme_api_url("ghfatal/server", REPO_SHA);
    responses.insert(target.clone(), response(500, "server error"));

    let run = run(
        "github-readme-server-error",
        &github_definition(1),
        None,
        responses,
    );
    let error = run.result.as_ref().expect_err("HTTP 500 must stay fatal");
    assert!(error.contains("HTTP status 500"), "{error}");
    assert_eq!(request_count(&run, &target), 1);
    assert!(!Path::new(&run.out).exists());
}

#[test]
fn exhausted_rate_limit_on_the_readme_endpoint_stays_fatal() {
    let specs = vec![spec(
        "ghfatal/limited",
        "README.md",
        "URDF model for SO-101.\n",
    )];
    let mut responses = repository_responses(&specs);
    let target = github_readme_api_url("ghfatal/limited", REPO_SHA);
    let mut limited = response(403, "limited");
    limited.headers = vec![("retry-after".to_owned(), "1".to_owned())];
    responses.insert(target.clone(), limited);

    let run = run(
        "github-readme-rate-limit",
        &github_definition(1),
        None,
        responses,
    );
    let error = run
        .result
        .as_ref()
        .expect_err("an exhausted rate limit must stay fatal");
    assert!(error.contains("rate limited after 3 attempts"), "{error}");
    assert!(!error.contains("HTTP status 403"), "{error}");
    assert_eq!(request_count(&run, &target), 3);
    assert!(!Path::new(&run.out).exists());
}

#[test]
fn checkpoint_resume_keeps_missing_readme_and_collected_repositories_resolved() {
    let specs = vec![
        spec("ghresume/missing", "README.md", "URDF model for SO-101.\n"),
        spec("ghresume/first", "README.md", "URDF model for SO-101.\n"),
        spec("ghresume/later", "README.md", "MJCF model for SO-101.\n"),
    ];
    let mut responses = repository_responses(&specs);
    let missing_url = github_readme_api_url("ghresume/missing", REPO_SHA);
    responses.insert(missing_url.clone(), response(404, "missing"));
    let (state_dir, _state_guard) = temp_dir("github-readme-resume-state");
    let mut first_definition = github_definition(specs.len());
    first_definition.max_items = Some(1);
    let first = run(
        "github-readme-resume-first",
        &first_definition,
        Some(&state_dir),
        responses.clone(),
    );
    assert_eq!(first.stop_reason(), ScheduledStopReason::TargetCount);
    assert_eq!(checkpoint(&state_dir)["stop_reason"], "target_count");
    assert_eq!(
        skips(&first.out),
        [note(
            "ghresume/missing",
            &missing_url,
            SkipReason::MissingMetadataFile,
        )]
    );

    let second = run(
        "github-readme-resume-second",
        &github_definition(specs.len()),
        Some(&state_dir),
        responses,
    );
    assert_eq!(second.stop_reason(), ScheduledStopReason::Complete);
    assert_eq!(
        collected(&second.out, "ghresume/"),
        ["ghresume/first".to_owned(), "ghresume/later".to_owned()]
    );
    assert_eq!(
        request_count(&second, &github_repositories_query_url("robots", 3)),
        0,
        "the cached listing must be reused"
    );
    for id in ["ghresume/missing", "ghresume/first"] {
        assert_eq!(request_count(&second, &repo_head_url(id)), 0, "{id}");
        assert_eq!(
            request_count(&second, &github_readme_api_url(id, REPO_SHA)),
            0,
            "{id}"
        );
        assert_eq!(request_count(&second, &repo_license_url(id)), 0, "{id}");
    }
    for url in [
        repo_head_url("ghresume/later"),
        github_readme_api_url("ghresume/later", REPO_SHA),
        repo_license_url("ghresume/later"),
    ] {
        assert_eq!(request_count(&second, &url), 1, "{url}");
    }
    assert_eq!(checkpoint(&state_dir)["stop_reason"], "complete");
    assert_valid_bundle(&second.out, "github-readme-resume");
}

#[test]
fn schema_version_one_checkpoint_shape_loads() {
    let definition = github_definition(1);
    let (state_dir, _state_guard) = temp_dir("github-readme-checkpoint-shape");
    let hash = scheduled_definition_sha256(&definition);
    let raw = format!(
        r#"{{
  "schema_version": 1,
  "definition_sha256": "{hash}",
  "stop_reason": "in_progress",
  "pinned_ready": false,
  "pinned_entries": [],
  "discovered_listings": {{}},
  "resolved_items": [],
  "entries": [],
  "notes": [],
  "referenced_robots": []
}}
"#
    );
    fs::create_dir_all(&state_dir).expect("create state directory");
    fs::write(format!("{state_dir}/checkpoint.json"), raw).expect("write checkpoint");
    let state = prepare_scheduled_state(&definition, Some(&state_dir)).expect("checkpoint loads");
    assert!(!state.pinned_ready);
    assert!(state.entries.is_empty());
    assert!(state.resolved_items.is_empty());
}

#[test]
fn base64_decoder_accepts_padding_and_ascii_whitespace() {
    assert_eq!(decode_base64("TWFu").expect("Man"), b"Man");
    assert_eq!(decode_base64("TWE=").expect("Ma"), b"Ma");
    assert_eq!(decode_base64("TQ==").expect("M"), b"M");
    assert_eq!(decode_base64(" TQ\r\n==\t").expect("spaced"), b"M");
    assert_eq!(decode_base64("").expect("empty"), b"");
}

#[test]
fn base64_decoder_rejects_invalid_characters_bad_padding_and_truncation() {
    for input in ["TQ$=", "T-=="] {
        let error = decode_base64(input).expect_err("invalid character");
        assert!(error.contains("invalid base64 character"), "{error}");
    }
    for input in ["T===", "TQ=A", "===="] {
        let error = decode_base64(input).expect_err("bad padding");
        assert!(error.contains("bad base64 padding"), "{error}");
    }
    for input in ["T", "TQ", "TQ=", "TWF"] {
        let error = decode_base64(input).expect_err("truncated input");
        assert!(error.contains("truncated base64 input"), "{error}");
    }
}
