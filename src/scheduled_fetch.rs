use std::cell::RefCell;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::live::{utc_now_iso, TempDirGuard};
use crate::scheduled::SCHEDULED_WALL_CLOCK_BUDGET;

// ---- scheduled-only HTTP: token scope, retries, and two hard budgets ----
//
// `live::fetch_text` reaches this module only while the current thread has a
// scheduled context. Without that context, client live and live-search keep
// their original unauthenticated curl path and their original test hook.

const MAX_ATTEMPTS: usize = 3;
const OVERSIZED_MARKER: &str = "scheduled response over the 5000000-byte file-size cap";
static NEXT_CURL_TEMP: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn oversized_error(url: &str) -> String {
    format!("error: cannot fetch '{url}': {OVERSIZED_MARKER}")
}

pub(crate) fn is_oversized_error(error: &str) -> bool {
    error.contains(OVERSIZED_MARKER)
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
        if url_host(url) == Some("huggingface.co") {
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

type Now = Box<dyn Fn() -> u64>;
type Sleeper = Box<dyn Fn(u64)>;

pub(crate) struct ScheduledContext {
    token: String,
    request_budget: usize,
    requests: usize,
    source_budgets: SourceBudgets,
    hf_requests: usize,
    github_requests: usize,
    menagerie_requests: usize,
    started_at: u64,
    now: Now,
    sleep: Sleeper,
    retrieved_at: String,
    last_headers: Vec<(String, String)>,
    fatal_error: Option<String>,
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

impl ScheduledContext {
    pub(crate) fn production(
        token: String,
        request_budget: usize,
        source_budgets: SourceBudgets,
    ) -> Self {
        let now = unix_seconds();
        Self {
            token,
            request_budget,
            requests: 0,
            source_budgets,
            hf_requests: 0,
            github_requests: 0,
            menagerie_requests: 0,
            started_at: now,
            now: Box::new(unix_seconds),
            sleep: Box::new(|seconds| std::thread::sleep(Duration::from_secs(seconds))),
            retrieved_at: utc_now_iso(),
            last_headers: Vec::new(),
            fatal_error: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        token: &str,
        request_budget: usize,
        retrieved_at: &str,
        now: impl Fn() -> u64 + 'static,
        sleep: impl Fn(u64) + 'static,
    ) -> Self {
        Self::for_test_with_source_caps(
            token,
            request_budget,
            SourceBudgets::uniform(request_budget),
            retrieved_at,
            now,
            sleep,
        )
    }

    #[cfg(test)]
    pub(crate) fn for_test_with_source_caps(
        token: &str,
        request_budget: usize,
        source_budgets: SourceBudgets,
        retrieved_at: &str,
        now: impl Fn() -> u64 + 'static,
        sleep: impl Fn(u64) + 'static,
    ) -> Self {
        let started_at = now();
        Self {
            token: token.to_owned(),
            request_budget,
            requests: 0,
            source_budgets,
            hf_requests: 0,
            github_requests: 0,
            menagerie_requests: 0,
            started_at,
            now: Box::new(now),
            sleep: Box::new(sleep),
            retrieved_at: retrieved_at.to_owned(),
            last_headers: Vec::new(),
            fatal_error: None,
        }
    }
}

thread_local! {
    static SCHEDULED_CONTEXT: RefCell<Option<ScheduledContext>> = const { RefCell::new(None) };
}

pub(crate) struct ScheduledContextGuard {
    previous: Option<ScheduledContext>,
}

impl Drop for ScheduledContextGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SCHEDULED_CONTEXT.with(|context| {
            *context.borrow_mut() = previous;
        });
    }
}

pub(crate) fn install_scheduled_context(context: ScheduledContext) -> ScheduledContextGuard {
    let previous = SCHEDULED_CONTEXT.with(|slot| slot.replace(Some(context)));
    ScheduledContextGuard { previous }
}

#[cfg(test)]
type ScheduledResponseHook = Box<dyn Fn(&str, bool) -> Result<ScheduledResponse, String>>;

#[cfg(test)]
thread_local! {
    static SCHEDULED_RESPONSE_HOOK: RefCell<Option<ScheduledResponseHook>> =
        const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct ScheduledResponseHookGuard {
    previous: Option<ScheduledResponseHook>,
}

#[cfg(test)]
impl Drop for ScheduledResponseHookGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SCHEDULED_RESPONSE_HOOK.with(|hook| {
            *hook.borrow_mut() = previous;
        });
    }
}

#[cfg(test)]
pub(crate) fn install_scheduled_response_hook(
    hook: impl Fn(&str, bool) -> Result<ScheduledResponse, String> + 'static,
) -> ScheduledResponseHookGuard {
    let previous = SCHEDULED_RESPONSE_HOOK.with(|slot| slot.replace(Some(Box::new(hook))));
    ScheduledResponseHookGuard { previous }
}

fn url_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let end = rest.find('/').unwrap_or(rest.len());
    Some(&rest[..end])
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
    // same-host hop itself.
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
        if output.status.code() == Some(63) {
            return Err(oversized_error(url));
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
    if let Some(result) = SCHEDULED_RESPONSE_HOOK.with(|hook| {
        let hook = hook.borrow();
        hook.as_ref()
            .map(|response| response(url, sends_token(url, token)))
    }) {
        return result;
    }
    curl_fetch(url, token)
}

fn begin_attempt(url: &str) -> Result<String, String> {
    SCHEDULED_CONTEXT.with(|slot| {
        let mut slot = slot.borrow_mut();
        let context = slot
            .as_mut()
            .expect("scheduled_fetch checks the context before fetching");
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
}

fn remember_headers(headers: &[(String, String)]) {
    let normalized = headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect();
    SCHEDULED_CONTEXT.with(|slot| {
        if let Some(context) = slot.borrow_mut().as_mut() {
            context.last_headers = normalized;
        }
    });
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
    SCHEDULED_CONTEXT.with(|slot| {
        if let Some(context) = slot.borrow_mut().as_mut() {
            context.fatal_error = Some(error.to_owned());
        }
    });
}

pub(crate) fn scheduled_context_failure() -> Option<String> {
    SCHEDULED_CONTEXT.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|context| context.fatal_error.clone())
    })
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

fn sleep_before_retry(url: &str, response: &ScheduledResponse) -> Result<(), String> {
    let (wait, elapsed) = SCHEDULED_CONTEXT.with(|slot| {
        let context = slot.borrow();
        let context = context.as_ref().expect("scheduled context");
        let now = (context.now)();
        (
            rate_limit_wait(response, now),
            now.saturating_sub(context.started_at),
        )
    });
    if elapsed.saturating_add(wait) > SCHEDULED_WALL_CLOCK_BUDGET {
        let error = format!(
            "error: scheduled collection cannot wait {wait}s for '{url}' within its 15-minute wall-clock budget ({SCHEDULED_WALL_CLOCK_BUDGET} seconds)"
        );
        remember_fatal(&error);
        return Err(error);
    }
    SCHEDULED_CONTEXT.with(|slot| {
        let context = slot.borrow();
        (context.as_ref().expect("scheduled context").sleep)(wait);
    });
    Ok(())
}

const MAX_REDIRECT_HOPS: usize = 3;

// The next URL of a redirect: same host only, https only, never to another
// host, so the token cannot travel and per-host accounting stays valid.
fn redirect_target(url: &str, response: &ScheduledResponse) -> Result<String, String> {
    let host = url_host(url).unwrap_or_default();
    let location = header(response, "location").unwrap_or_default();
    let target = if location.starts_with('/') && !location.starts_with("//") {
        format!("https://{host}{location}")
    } else if url_host(location) == Some(host) && !host.is_empty() {
        location.to_owned()
    } else {
        return Err(format!(
            "error: cannot fetch '{url}': refusing a redirect that leaves the host or uses a non-https location"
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
        String::from_utf8(bytes)
            .map_err(|_| format!("error: '{first_url}' returned bytes that are not UTF-8"))
    } else {
        Ok(response.body)
    }
}

fn fetch_scheduled_bytes(first_url: &str) -> Result<Vec<u8>, String> {
    Ok(fetch_scheduled_response(first_url)?.into_bytes())
}

pub(crate) fn scheduled_fetch_text(url: &str) -> Option<Result<String, String>> {
    let installed = SCHEDULED_CONTEXT.with(|slot| slot.borrow().is_some());
    installed.then(|| fetch_scheduled(url))
}

pub(crate) fn scheduled_fetch_bytes(url: &str) -> Option<Result<Vec<u8>, String>> {
    let installed = SCHEDULED_CONTEXT.with(|slot| slot.borrow().is_some());
    installed.then(|| fetch_scheduled_bytes(url))
}

pub(crate) fn scheduled_redact_error(error: String) -> String {
    SCHEDULED_CONTEXT.with(|slot| {
        slot.borrow()
            .as_ref()
            .map_or(error.clone(), |context| redact_token(error, &context.token))
    })
}

pub(crate) fn scheduled_retrieved_at() -> Result<String, String> {
    SCHEDULED_CONTEXT.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|context| context.retrieved_at.clone())
            .ok_or_else(|| "error: scheduled collection has no scheduled fetch context".to_owned())
    })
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
    SCHEDULED_CONTEXT.with(|slot| {
        let context = slot.borrow();
        let context = context.as_ref()?;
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
}
