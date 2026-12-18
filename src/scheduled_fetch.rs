use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::live::TempDirGuard;
use crate::scheduled::SCHEDULED_TIMEOUT_MAX_RETRIES;
pub(crate) use crate::scheduled_parallel::{install_scheduled_context, ScheduledContext};
#[cfg(test)]
pub(crate) use crate::scheduled_parallel::{
    install_scheduled_response_hook, ScheduledContextGuard, ScheduledResponseHookGuard,
};
use crate::scheduled_parallel::{
    scheduled_context_installed, scheduled_timeout_skip_cap,
    scheduled_transient_transport_skip_cap, scheduled_unavailable_item_skip_cap,
    with_scheduled_context,
};

// ---- scheduled-only HTTP: token scope, retries, and two hard budgets ----
//
// `live::fetch_text` reaches this module only while the current thread has a
// scheduled context. Without that context, client live and live-search keep
// their original unauthenticated curl path and their original test hook.

const MAX_ATTEMPTS: usize = 3;
const OVERSIZED_MARKER: &str = "scheduled response over the 5000000-byte file-size cap";
const TIMEOUT_MARKER: &str = "scheduled remote request timed out";
const TRANSIENT_TRANSPORT_MARKER: &str =
    "scheduled remote request failed with a transient transport error";
const INVALID_UTF8_MARKER: &str = "returned bytes that are not UTF-8";
static NEXT_CURL_TEMP: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn oversized_error(url: &str) -> String {
    format!("error: cannot fetch '{url}': {OVERSIZED_MARKER}")
}

pub(crate) fn is_oversized_error(error: &str) -> bool {
    error.contains(OVERSIZED_MARKER)
}

pub(crate) fn timeout_error(url: &str) -> String {
    format!("error: cannot fetch '{url}': {TIMEOUT_MARKER}")
}

pub(crate) fn is_timeout_error(error: &str) -> bool {
    error.contains(TIMEOUT_MARKER)
}

// Maps a failed curl exit status to its scheduled marker error. Exit 28 is a
// timeout, exit 63 is the file-size cap, and exits 6, 7, 35, 52 and 56 are
// transient DNS/transport failures. Every other exit keeps the raw message.
pub(crate) fn curl_exit_error(url: &str, code: Option<i32>) -> Option<String> {
    match code {
        Some(28) => Some(timeout_error(url)),
        Some(63) => Some(oversized_error(url)),
        Some(6 | 7 | 35 | 52 | 56) => Some(transient_transport_error(url)),
        _ => None,
    }
}

pub(crate) fn transient_transport_error(url: &str) -> String {
    format!("error: cannot fetch '{url}': {TRANSIENT_TRANSPORT_MARKER}")
}

pub(crate) fn is_transient_transport_error(error: &str) -> bool {
    error.contains(TRANSIENT_TRANSPORT_MARKER)
}

pub(crate) fn is_invalid_utf8_error(error: &str) -> bool {
    error.contains(INVALID_UTF8_MARKER)
}

pub(crate) fn is_wall_clock_budget_error(error: &str) -> bool {
    error.contains("wall-clock budget")
}

pub(crate) fn clear_wall_clock_fatal_error() {
    with_scheduled_context(|context| {
        if context
            .fatal_error
            .as_deref()
            .is_some_and(is_wall_clock_budget_error)
        {
            context.fatal_error = None;
        }
    });
}

pub(crate) fn scheduled_wall_clock_exceeded() -> bool {
    with_scheduled_context(|context| {
        (context.now)().saturating_sub(context.started_at) >= context.wall_clock_budget_secs
    })
    .unwrap_or(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScheduledSource {
    HuggingFace,
    GitHub,
    MujocoMenagerie,
}

impl ScheduledSource {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::HuggingFace => "huggingface",
            Self::GitHub => "github",
            Self::MujocoMenagerie => "mujoco_menagerie",
        }
    }

    pub(crate) fn for_url(url: &str) -> Self {
        if url_host(url).is_some_and(is_hf_host) {
            Self::HuggingFace
        } else if url.contains("/google-deepmind/mujoco_menagerie/")
            && !url.contains("robotstudio_so101")
        {
            Self::MujocoMenagerie
        } else {
            Self::GitHub
        }
    }
}

pub(crate) fn is_unavailable_http_error(error: &str) -> bool {
    ["HTTP status 401", "HTTP status 403", "HTTP status 404"]
        .iter()
        .any(|status| error.contains(status))
}

fn is_hf_listing_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let Some(path_start) = rest.find('/') else {
        return false;
    };
    let path = rest[path_start..]
        .split(['?', '#'])
        .next()
        .unwrap_or_default();
    matches!(path, "/api/datasets" | "/api/models")
}

fn is_hf_item_url(url: &str) -> bool {
    ScheduledSource::for_url(url) == ScheduledSource::HuggingFace && !is_hf_listing_url(url)
}

pub(crate) fn unavailable_hf_item_status(url: &str, error: &str) -> bool {
    is_hf_item_url(url) && is_unavailable_http_error(error)
}

pub(crate) fn unavailable_hf_metadata_status(url: &str, error: &str) -> bool {
    is_hf_item_url(url)
        && ["HTTP status 401", "HTTP status 403"]
            .iter()
            .any(|status| error.contains(status))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SourceBudgets {
    pub(crate) huggingface: usize,
    pub(crate) github: usize,
    pub(crate) mujoco_menagerie: usize,
}

impl SourceBudgets {
    #[cfg(test)]
    pub(crate) const fn scheduled_default() -> Self {
        Self {
            huggingface: crate::scheduled::SCHEDULED_HF_REQUEST_CAP,
            github: crate::scheduled::SCHEDULED_GITHUB_REQUEST_CAP,
            mujoco_menagerie: crate::scheduled::SCHEDULED_MENAGERIE_REQUEST_CAP,
        }
    }

    #[cfg(test)]
    pub(crate) const fn uniform(budget: usize) -> Self {
        Self {
            huggingface: budget,
            github: budget,
            mujoco_menagerie: budget,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScheduledResponse {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
    pub(crate) raw_bytes: Option<Vec<u8>>,
}

impl ScheduledResponse {
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.raw_bytes.unwrap_or_else(|| self.body.into_bytes())
    }
}

fn valid_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

pub(crate) fn is_hf_host(host: &str) -> bool {
    if !valid_hostname(host) {
        return false;
    }
    let host = host.to_ascii_lowercase();
    host == "huggingface.co"
        || host
            .strip_suffix(".huggingface.co")
            .is_some_and(|subdomain| !subdomain.is_empty())
        || host
            .strip_suffix(".hf.co")
            .is_some_and(|subdomain| !subdomain.is_empty())
}

fn url_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..end];
    valid_hostname(host).then_some(host)
}

fn sends_token(url: &str, token: &str) -> bool {
    !token.is_empty() && url_host(url) == Some("api.github.com")
}

fn curl_config_escape(token: &str) -> String {
    let mut escaped = String::new();
    for character in token.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            other => escaped.push(other),
        }
    }
    escaped
}

// Curl reads credentials from stdin, never argv. Other hosts get an empty
// config, so the token is scoped to exactly api.github.com.
pub(crate) fn scheduled_curl_config(url: &str, token: &str) -> String {
    if sends_token(url, token) {
        format!(
            "header = \"Authorization: Bearer {}\"\n",
            curl_config_escape(token)
        )
    } else {
        String::new()
    }
}

fn parse_headers(text: &str) -> Vec<(String, String)> {
    // -L may dump more than one response header block. Only the final block
    // belongs to the body and status returned below.
    let mut headers = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with("HTTP/") {
            headers.clear();
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    headers
}

// The fixed curl argument vector, kept pure so a test can pin every flag.
pub(crate) fn scheduled_curl_args(
    url: &str,
    headers_path: &std::path::Path,
    body_path: &std::path::Path,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    // `-q` must stay first: curl then ignores the user's default config file.
    // Redirects are never followed by curl; the caller follows and counts each
    // permitted hop itself.
    for flag in [
        "-q",
        "-sS",
        "--max-redirs",
        "0",
        "--max-time",
        "30",
        "--max-filesize",
        "5000000",
        "-A",
        "priora",
        "-D",
    ] {
        args.push(flag.into());
    }
    args.push(headers_path.into());
    args.push("-o".into());
    args.push(body_path.into());
    for flag in ["-w", "%{http_code}", "-K", "-"] {
        args.push(flag.into());
    }
    args.push(url.into());
    args
}

fn curl_fetch(url: &str, token: &str) -> Result<ScheduledResponse, String> {
    let serial = NEXT_CURL_TEMP.fetch_add(1, Ordering::Relaxed);
    let temp = std::env::temp_dir().join(format!(
        "priora-scheduled-http-{}-{serial}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&temp);
    let temp_text = temp.to_string_lossy().into_owned();
    let _temp_guard = TempDirGuard(temp_text.clone());
    fs::create_dir_all(&temp)
        .map_err(|error| format!("error: cannot create scheduled HTTP temp directory: {error}"))?;
    let headers_path = temp.join("headers.txt");
    let body_path = temp.join("body.bin");

    let mut child = Command::new("curl")
        .args(scheduled_curl_args(url, &headers_path, &body_path))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("error: cannot run curl for '{url}': {error}"))?;
    let config = scheduled_curl_config(url, token);
    child
        .stdin
        .take()
        .ok_or_else(|| format!("error: cannot open curl config stdin for '{url}'"))?
        .write_all(config.as_bytes())
        .map_err(|error| format!("error: cannot write curl config for '{url}': {error}"))?;
    let output = child
        .wait_with_output()
        .map_err(|error| format!("error: cannot wait for curl for '{url}': {error}"))?;
    if !output.status.success() {
        if let Some(error) = curl_exit_error(url, output.status.code()) {
            return Err(error);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "error: cannot fetch '{url}': curl exited {}; {}",
            output.status,
            stderr.trim_end()
        ));
    }
    let status = String::from_utf8(output.stdout)
        .map_err(|_| format!("error: curl returned a non-UTF-8 status for '{url}'"))?
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("error: curl returned an invalid HTTP status for '{url}'"))?;
    let header_text = fs::read_to_string(&headers_path)
        .map_err(|error| format!("error: cannot read curl headers for '{url}': {error}"))?;
    let body_bytes = fs::read(&body_path)
        .map_err(|error| format!("error: cannot read curl body for '{url}': {error}"))?;
    let (body, raw_bytes) = match String::from_utf8(body_bytes) {
        Ok(text) => (text, None),
        Err(error) => (String::new(), Some(error.into_bytes())),
    };
    Ok(ScheduledResponse {
        status,
        headers: parse_headers(&header_text),
        body,
        raw_bytes,
    })
}

fn transport(url: &str, token: &str) -> Result<ScheduledResponse, String> {
    #[cfg(test)]
    if let Some(result) =
        crate::scheduled_parallel::scheduled_response(url, sends_token(url, token))
    {
        return result;
    }
    curl_fetch(url, token)
}

fn begin_attempt(url: &str) -> Result<String, String> {
    with_scheduled_context(|context| {
        if let Some(error) = &context.fatal_error {
            return Err(error.clone());
        }
        if context.requests == context.request_budget {
            let error = format!(
                "error: scheduled collection exceeds its {}-request HTTP budget",
                context.request_budget
            );
            context.fatal_error = Some(error.clone());
            return Err(error);
        }
        let source = ScheduledSource::for_url(url);
        let (source_count, source_budget) = match source {
            ScheduledSource::HuggingFace => {
                (&mut context.hf_requests, context.source_budgets.huggingface)
            }
            ScheduledSource::GitHub => {
                (&mut context.github_requests, context.source_budgets.github)
            }
            ScheduledSource::MujocoMenagerie => (
                &mut context.menagerie_requests,
                context.source_budgets.mujoco_menagerie,
            ),
        };
        if *source_count == source_budget {
            let error = format!(
                "error: scheduled collection exceeds its {source_budget}-request {} HTTP budget",
                source.as_str()
            );
            context.fatal_error = Some(error.clone());
            return Err(error);
        }
        context.requests += 1;
        *source_count += 1;
        Ok(context.token.clone())
    })
    .expect("scheduled_fetch checks the context before fetching")
}

fn remember_headers(headers: &[(String, String)]) {
    let normalized = headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect();
    with_scheduled_context(|context| context.last_headers = normalized);
}

fn header<'a>(response: &'a ScheduledResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn rate_limited(response: &ScheduledResponse) -> bool {
    response.status == 429
        || (response.status == 403
            && (header(response, "x-ratelimit-remaining") == Some("0")
                || header(response, "retry-after").is_some()))
}

fn remember_fatal(error: &str) {
    with_scheduled_context(|context| context.fatal_error = Some(error.to_owned()));
}

pub(crate) fn scheduled_context_failure() -> Option<String> {
    with_scheduled_context(|context| context.fatal_error.clone()).flatten()
}

fn redact_token(error: String, token: &str) -> String {
    if token.is_empty() {
        error
    } else {
        error.replace(token, "[redacted]")
    }
}

fn rate_limit_wait(response: &ScheduledResponse, now: u64) -> u64 {
    if let Some(seconds) =
        header(response, "retry-after").and_then(|value| value.parse::<u64>().ok())
    {
        return seconds.max(1);
    }
    if let Some(reset) =
        header(response, "x-ratelimit-reset").and_then(|value| value.parse::<u64>().ok())
    {
        return reset.saturating_sub(now).max(1);
    }
    60
}

fn sleep_outside_context_lock(wait: u64) {
    let sleeper =
        with_scheduled_context(|context| context.sleep.clone()).expect("scheduled context");
    sleeper(wait);
}

fn check_retry_wait(url: &str, wait: u64, elapsed: u64) -> Result<(), String> {
    let budget = with_scheduled_context(|context| context.wall_clock_budget_secs)
        .expect("scheduled context");
    if elapsed.saturating_add(wait) > budget {
        let budget_text = if budget % 60 == 0 {
            format!("{}-minute wall-clock budget", budget / 60)
        } else {
            "wall-clock budget".to_owned()
        };
        let error = format!(
            "error: scheduled collection cannot wait {wait}s for '{url}' within its {budget_text} ({budget} seconds)"
        );
        remember_fatal(&error);
        return Err(error);
    }
    Ok(())
}

fn sleep_before_retry(url: &str, response: &ScheduledResponse) -> Result<(), String> {
    let (wait, elapsed) = with_scheduled_context(|context| {
        let now = (context.now)();
        let wait = rate_limit_wait(response, now).max(context.retry_not_before.saturating_sub(now));
        context.retry_not_before = context.retry_not_before.max(now.saturating_add(wait));
        (wait, now.saturating_sub(context.started_at))
    })
    .expect("scheduled context");
    check_retry_wait(url, wait, elapsed)?;
    sleep_outside_context_lock(wait);
    Ok(())
}

fn wait_for_shared_retry(url: &str) -> Result<(), String> {
    let (wait, elapsed) = with_scheduled_context(|context| {
        let now = (context.now)();
        (
            context.retry_not_before.saturating_sub(now),
            now.saturating_sub(context.started_at),
        )
    })
    .expect("scheduled context");
    if wait == 0 {
        return Ok(());
    }
    check_retry_wait(url, wait, elapsed)?;
    sleep_outside_context_lock(wait);
    Ok(())
}

const MAX_REDIRECT_HOPS: usize = 3;

// The next URL of a redirect: https only, with cross-host hops confined to
// the Hugging Face allowlist so tokens and per-source accounting stay valid.
fn redirect_target(url: &str, response: &ScheduledResponse) -> Result<String, String> {
    let location = header(response, "location").unwrap_or_default();
    let target = if let Some(host) = url_host(url) {
        if location.starts_with('/') && !location.starts_with("//") {
            format!("https://{host}{location}")
        } else if url_host(location).is_some_and(|target_host| {
            host.eq_ignore_ascii_case(target_host) || (is_hf_host(host) && is_hf_host(target_host))
        }) {
            location.to_owned()
        } else {
            return Err(format!(
                "error: cannot fetch '{url}': refusing a redirect to a disallowed host or a non-https location"
            ));
        }
    } else {
        return Err(format!(
            "error: cannot fetch '{url}': refusing a redirect from an invalid https host"
        ));
    };
    Ok(target)
}

fn response_contains_token(response: &ScheduledResponse, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    if response.body.contains(token) {
        return true;
    }
    response.raw_bytes.as_deref().is_some_and(|bytes| {
        let needle = token.as_bytes();
        !needle.is_empty() && bytes.windows(needle.len()).any(|window| window == needle)
    })
}

// One logical fetch. Every HTTP attempt, redirect hops included, is counted
// against the request budget; curl itself never follows a redirect.
fn fetch_scheduled_response(first_url: &str) -> Result<ScheduledResponse, String> {
    let mut current = first_url.to_owned();
    let mut hops = 0;
    let mut attempt = 0;
    loop {
        let url = current.as_str();
        wait_for_shared_retry(url)?;
        attempt += 1;
        let token = begin_attempt(url)?;
        let response = transport(url, &token).map_err(|error| redact_token(error, &token))?;
        remember_headers(&response.headers);
        if response_contains_token(&response, &token) {
            let error = format!(
                "error: '{url}' returned the scheduled credential; refusing to use that response"
            );
            remember_fatal(&error);
            return Err(error);
        }
        if (200..300).contains(&response.status) {
            return Ok(response);
        }
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            hops += 1;
            if hops > MAX_REDIRECT_HOPS {
                return Err(format!(
                    "error: cannot fetch '{first_url}': more than {MAX_REDIRECT_HOPS} redirects"
                ));
            }
            current = redirect_target(url, &response)?;
            continue;
        }
        if rate_limited(&response) {
            if attempt == MAX_ATTEMPTS {
                let error = format!(
                    "error: cannot fetch '{url}': rate limited after {MAX_ATTEMPTS} attempts"
                );
                remember_fatal(&error);
                return Err(error);
            }
            sleep_before_retry(url, &response)?;
            continue;
        }
        return Err(format!(
            "error: cannot fetch '{url}': HTTP status {}",
            response.status
        ));
    }
}

fn fetch_scheduled(first_url: &str) -> Result<String, String> {
    let response = fetch_scheduled_response(first_url)?;
    if let Some(bytes) = response.raw_bytes {
        String::from_utf8(bytes).map_err(|_| format!("error: '{first_url}' {INVALID_UTF8_MARKER}"))
    } else {
        Ok(response.body)
    }
}

fn fetch_scheduled_bytes(first_url: &str) -> Result<Vec<u8>, String> {
    Ok(fetch_scheduled_response(first_url)?.into_bytes())
}

fn sleep_before_transport_retry(url: &str, retries: usize) -> Result<(), String> {
    let wait = (1u64 << (retries - 1)).min(4);
    let elapsed = with_scheduled_context(|context| {
        let now = (context.now)();
        now.saturating_sub(context.started_at)
    })
    .expect("scheduled context");
    check_retry_wait(url, wait, elapsed)?;
    sleep_outside_context_lock(wait);
    Ok(())
}

fn fetch_with_transport_retries<T>(
    url: &str,
    retry_timeouts: bool,
    fetch: impl Fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    let mut retries = 0;
    loop {
        match fetch(url) {
            Err(error)
                if retries < SCHEDULED_TIMEOUT_MAX_RETRIES
                    && (is_transient_transport_error(&error)
                        || (retry_timeouts && is_timeout_error(&error))) =>
            {
                retries += 1;
                if let Some(fatal) = scheduled_context_failure() {
                    return Err(fatal);
                }
                sleep_before_transport_retry(url, retries)?;
            }
            result => return result,
        }
    }
}

pub(crate) fn scheduled_fetch_item_text(url: &str) -> Result<String, String> {
    fetch_with_transport_retries(url, true, fetch_scheduled)
}

pub(crate) fn record_timeout_skip(url: &str) -> Result<(), String> {
    let cap = scheduled_timeout_skip_cap();
    with_scheduled_context(|context| {
        if let Some(error) = &context.fatal_error {
            return Err(error.clone());
        }
        context.timeout_skips += 1;
        if context.timeout_skips > cap {
            let error = format!(
                "error: scheduled collection exceeds its {cap}-item timeout-skip cap at '{url}'"
            );
            context.fatal_error = Some(error.clone());
            return Err(error);
        }
        Ok(())
    })
    .expect("scheduled timeout skips require a scheduled context")
}

pub(crate) fn record_transient_transport_skip(url: &str) -> Result<(), String> {
    let cap = scheduled_transient_transport_skip_cap();
    with_scheduled_context(|context| {
        if let Some(error) = &context.fatal_error {
            return Err(error.clone());
        }
        context.transient_transport_skips += 1;
        if context.transient_transport_skips > cap {
            let error = format!(
                "error: scheduled collection exceeds its {cap}-item transient-transport-skip cap at '{url}'"
            );
            context.fatal_error = Some(error.clone());
            return Err(error);
        }
        Ok(())
    })
    .expect("scheduled transient transport skips require a scheduled context")
}

pub(crate) fn record_unavailable_item_skip(url: &str) -> Result<(), String> {
    let cap = scheduled_unavailable_item_skip_cap();
    with_scheduled_context(|context| {
        if let Some(error) = &context.fatal_error {
            return Err(error.clone());
        }
        context.unavailable_item_skips += 1;
        if context.unavailable_item_skips > cap {
            let error = format!(
                "error: scheduled collection exceeds its {cap}-item unavailable-item-skip cap at '{url}'"
            );
            context.fatal_error = Some(error.clone());
            return Err(error);
        }
        Ok(())
    })
    .expect("scheduled unavailable item skips require a scheduled context")
}

pub(crate) fn scheduled_fetch_text(url: &str) -> Option<Result<String, String>> {
    scheduled_context_installed().then(|| fetch_with_transport_retries(url, false, fetch_scheduled))
}

pub(crate) fn scheduled_fetch_bytes(url: &str) -> Option<Result<Vec<u8>, String>> {
    scheduled_context_installed()
        .then(|| fetch_with_transport_retries(url, true, fetch_scheduled_bytes))
}

pub(crate) fn scheduled_redact_error(error: String) -> String {
    with_scheduled_context(|context| redact_token(error.clone(), &context.token)).unwrap_or(error)
}

pub(crate) fn scheduled_retrieved_at() -> Result<String, String> {
    with_scheduled_context(|context| context.retrieved_at.clone())
        .ok_or_else(|| "error: scheduled collection has no scheduled fetch context".to_owned())
}

fn parse_link_next(value: &str) -> Option<&str> {
    for part in value.split(',') {
        let part = part.trim();
        if !part.contains("rel=\"next\"") {
            continue;
        }
        let start = part.find('<')?;
        let end = part[start + 1..].find('>')?;
        return Some(&part[start + 1..start + 1 + end]);
    }
    None
}

// The `rel="next"` cursor of the most recent listing response, confined to
// the same https host so pagination can never carry the token or the crawl
// to another host. Anything else is no cursor at all.
pub(crate) fn scheduled_next_link(original_url: &str) -> Option<String> {
    with_scheduled_context(|context| {
        let link = context
            .last_headers
            .iter()
            .find(|(name, value)| name == "link" && value.contains("rel=\"next\""))
            .map(|(_, value)| value.clone())?;
        let target = parse_link_next(&link)?;
        if url_host(original_url).is_some() && url_host(target) == url_host(original_url) {
            Some(target.to_owned())
        } else {
            None
        }
    })
    .flatten()
}
