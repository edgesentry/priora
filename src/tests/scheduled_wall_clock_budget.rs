use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::embedded::SEARCH_SO101_SCHEDULED_JSON;
use crate::live::fetch_text;
use crate::scheduled::{
    load_committed_scheduled, load_scheduled_definition, ScheduledDefinition,
    SCHEDULED_WALL_CLOCK_BUDGET,
};
use crate::scheduled_fetch::{
    install_scheduled_context, install_scheduled_response_hook, ScheduledContext, ScheduledResponse,
};

use super::scheduled_support::{fake_context, fake_time, response, SharedTime};

const URL: &str = "https://huggingface.co/api/datasets/wall-clock/probe";

fn medium_document() -> serde_json::Value {
    serde_json::from_str(SEARCH_SO101_SCHEDULED_JSON).expect("medium scheduled JSON")
}

fn large_document() -> serde_json::Value {
    let path = format!(
        "{}/searches/large-scheduled.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&fs::read_to_string(path).expect("read large scheduled JSON"))
        .expect("large scheduled JSON")
}

fn parse(document: &serde_json::Value) -> Result<ScheduledDefinition, String> {
    load_scheduled_definition(&document.to_string(), "wall-clock-test")
}

fn retry_context(time: &SharedTime, budget: u64, elapsed: u64) -> ScheduledContext {
    let started_at = time.lock().unwrap().now.saturating_sub(elapsed);
    let mut context = fake_context("wall-clock-token", 10, time);
    context.started_at = started_at;
    context.wall_clock_budget_secs = budget;
    context
}

fn retry_after(wait: u64) -> ScheduledResponse {
    let mut limited = response(429, "limited");
    limited.headers = vec![("retry-after".to_owned(), wait.to_string())];
    limited
}

#[test]
fn omitted_budget_defaults_to_900_for_medium_and_large_definitions() {
    let medium = load_committed_scheduled().expect("committed medium definition");
    assert_eq!(medium.wall_clock_budget_secs, SCHEDULED_WALL_CLOCK_BUDGET);
    assert_eq!(medium.wall_clock_budget_secs, 900);

    let mut large = large_document();
    large
        .as_object_mut()
        .expect("large object")
        .remove("wall_clock_budget_secs");
    let large = parse(&large).expect("large definition without a custom budget");
    assert_eq!(large.wall_clock_budget_secs, 900);
}

#[test]
fn profile_caps_accept_custom_budgets_up_to_their_ceilings() {
    let mut medium = medium_document();
    medium["profile"] = serde_json::json!("medium");
    medium["wall_clock_budget_secs"] = serde_json::json!(900);
    assert_eq!(
        parse(&medium).expect("medium cap").wall_clock_budget_secs,
        900
    );

    for budget in [3600, 7200] {
        let mut large = large_document();
        large["wall_clock_budget_secs"] = serde_json::json!(budget);
        assert_eq!(
            parse(&large)
                .expect("large custom budget")
                .wall_clock_budget_secs,
            budget
        );
    }
}

#[test]
fn zero_and_over_cap_budgets_name_the_value_and_profile_cap() {
    for (mut document, expected_value, expected_cap) in [
        (medium_document(), "0 seconds", "900 seconds"),
        (medium_document(), "901 seconds", "900 seconds"),
        (large_document(), "7201 seconds", "7200 seconds"),
    ] {
        let value = expected_value
            .split_whitespace()
            .next()
            .expect("numeric test value")
            .parse::<u64>()
            .expect("whole test value");
        document["wall_clock_budget_secs"] = serde_json::json!(value);
        let error = parse(&document).expect_err("invalid wall-clock budget");
        assert!(error.contains("wall_clock_budget_secs"), "{error}");
        assert!(error.contains(expected_value), "{error}");
        assert!(error.contains(expected_cap), "{error}");
    }
}

#[test]
fn fractional_string_and_negative_budgets_are_rejected() {
    for (value, expected) in [
        (serde_json::json!(1.5), "whole number"),
        (serde_json::json!("3600"), "not a number"),
        (serde_json::json!(-1), "whole number"),
    ] {
        let mut document = medium_document();
        document["wall_clock_budget_secs"] = value;
        let error = parse(&document).expect_err("malformed wall-clock budget");
        assert!(error.contains(expected), "missing {expected:?}: {error}");
    }
}

#[test]
fn committed_large_definition_uses_a_sixty_minute_budget() {
    let definition = parse(&large_document()).expect("committed large definition");
    assert_eq!(definition.wall_clock_budget_secs, 3600);
}

#[test]
fn configured_budget_allows_a_wait_beyond_the_old_default_and_sleeps() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let hook_attempts = Arc::clone(&attempts);
    let _response_guard = install_scheduled_response_hook(move |_, sends_token| {
        assert!(!sends_token);
        let attempt = hook_attempts.fetch_add(1, Ordering::SeqCst);
        Ok(if attempt == 0 {
            retry_after(64)
        } else {
            response(200, "recovered")
        })
    });
    let time = fake_time();
    let _context_guard = install_scheduled_context(retry_context(&time, 3600, 1000));

    assert_eq!(
        fetch_text(URL).expect("retry fits custom budget"),
        "recovered"
    );
    assert_eq!(time.lock().unwrap().sleeps, [64]);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[test]
fn exceeding_the_configured_budget_fails_without_sleeping() {
    for (budget, elapsed, wait, expected) in [
        (
            900,
            890,
            64,
            "error: scheduled collection cannot wait 64s for 'https://huggingface.co/api/datasets/wall-clock/probe' within its 15-minute wall-clock budget (900 seconds)",
        ),
        (
            1200,
            1190,
            64,
            "error: scheduled collection cannot wait 64s for 'https://huggingface.co/api/datasets/wall-clock/probe' within its 20-minute wall-clock budget (1200 seconds)",
        ),
        (
            1201,
            1200,
            2,
            "error: scheduled collection cannot wait 2s for 'https://huggingface.co/api/datasets/wall-clock/probe' within its wall-clock budget (1201 seconds)",
        ),
    ] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let hook_attempts = Arc::clone(&attempts);
        let _response_guard = install_scheduled_response_hook(move |_, _| {
            hook_attempts.fetch_add(1, Ordering::SeqCst);
            Ok(retry_after(wait))
        });
        let time = fake_time();
        let _context_guard = install_scheduled_context(retry_context(&time, budget, elapsed));

        let error = fetch_text(URL).expect_err("retry exceeds wall-clock budget");
        assert_eq!(error, expected);
        assert!(time.lock().unwrap().sleeps.is_empty());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }
}
