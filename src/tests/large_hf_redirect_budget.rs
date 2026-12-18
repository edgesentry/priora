use std::fs;

use crate::scheduled::{
    load_scheduled_definition, ScheduledDefinition, ScheduledQuery, SCHEDULED_HF_REQUEST_CAP,
};
use crate::scheduled_definition::{
    LARGE_HF_HEADROOM, LARGE_HF_NOMINAL_REQUESTS, LARGE_HF_REQUEST_CAP,
    LARGE_HF_RESOLVER_REDIRECT_HOPS, LARGE_LISTING_PAGE_SIZE, LARGE_REQUEST_CAP,
};

const LARGE_PATH: &str = "searches/large-scheduled.json";
const MEDIUM_PATH: &str = "searches/so101-scheduled.json";

fn read_committed(path: &str) -> String {
    let full_path = format!("{}/{path}", env!("CARGO_MANIFEST_DIR"));
    fs::read_to_string(full_path).expect("read committed scheduled definition")
}

fn load_large() -> ScheduledDefinition {
    load_scheduled_definition(&read_committed(LARGE_PATH), LARGE_PATH)
        .expect("the committed large definition must parse")
}

#[test]
fn large_hf_budget_includes_one_redirect_per_resolver_file() {
    assert_eq!(LARGE_HF_RESOLVER_REDIRECT_HOPS, 67_507);
    assert_eq!(LARGE_HF_NOMINAL_REQUESTS, 158_797);
    assert_eq!(LARGE_HF_HEADROOM, 15_879);
    assert_eq!(LARGE_HF_REQUEST_CAP, 174_676);
    assert_eq!(LARGE_REQUEST_CAP, 175_314);
}

#[test]
fn committed_large_definition_uses_the_redirect_inclusive_caps() {
    let definition = load_large();

    assert_eq!(definition.hf_request_cap, 174_676);
    assert_eq!(definition.request_cap, 175_314);
    assert_eq!(definition.github_request_cap, 416);
    assert_eq!(definition.mujoco_menagerie.request_cap, 222);
    assert_eq!(definition.wall_clock_budget_secs, 3600);
}

#[test]
fn large_profile_refuses_caps_one_above_the_redirect_inclusive_ceilings() {
    let text = read_committed(LARGE_PATH);

    let mut over_hf: serde_json::Value = serde_json::from_str(&text).expect("large JSON");
    over_hf["huggingface"]["request_cap"] = serde_json::json!(174_677);
    let error = load_scheduled_definition(&over_hf.to_string(), "large-over-hf-cap")
        .expect_err("a huggingface request_cap of 174677 must be refused");
    assert!(error.contains("huggingface"), "{error}");
    assert!(error.contains("174677"), "{error}");
    assert!(error.contains("174676"), "{error}");

    let mut over_total: serde_json::Value = serde_json::from_str(&text).expect("large JSON");
    over_total["request_cap"] = serde_json::json!(175_315);
    let error = load_scheduled_definition(&over_total.to_string(), "large-over-total-cap")
        .expect_err("a total request_cap of 175315 must be refused");
    assert!(error.contains("total"), "{error}");
    assert!(error.contains("175315"), "{error}");
    assert!(error.contains("175314"), "{error}");
}

fn listing_pages(queries: &[ScheduledQuery]) -> usize {
    queries
        .iter()
        .map(|query| query.limit.div_ceil(LARGE_LISTING_PAGE_SIZE))
        .sum()
}

#[test]
fn committed_large_redirect_inclusive_arithmetic_fits_the_hf_cap() {
    let definition = load_large();
    let dataset_items: usize = definition.hf_datasets.iter().map(|query| query.limit).sum();
    let model_items: usize = definition.hf_models.iter().map(|query| query.limit).sum();

    let api_requests = 4
        + dataset_items
        + model_items
        + listing_pages(&definition.hf_datasets)
        + listing_pages(&definition.hf_models);
    let resolver_files = 7 + 3 * dataset_items + model_items;
    let hf_requests = api_requests + 2 * resolver_files;

    assert!(
        hf_requests <= definition.hf_request_cap,
        "large definition needs {hf_requests} Hugging Face requests including redirects, over {}",
        definition.hf_request_cap
    );
}

#[test]
fn medium_profile_still_refuses_an_hf_cap_above_its_ceiling() {
    let text = read_committed(MEDIUM_PATH);
    let lower = load_scheduled_definition(&text, MEDIUM_PATH)
        .expect("the committed medium definition must parse");
    assert_eq!(lower.hf_request_cap, SCHEDULED_HF_REQUEST_CAP);

    let mut over: serde_json::Value = serde_json::from_str(&text).expect("medium JSON");
    over.as_object_mut().expect("object").remove("profile");
    over["huggingface"]["request_cap"] = serde_json::json!(SCHEDULED_HF_REQUEST_CAP + 1);
    let error = load_scheduled_definition(&over.to_string(), "medium-over-hf-cap")
        .expect_err("an over-ceiling medium huggingface request_cap must be refused");
    assert!(error.contains("huggingface"), "{error}");
    assert!(error.contains("781"), "{error}");
    assert!(error.contains("780"), "{error}");
}
