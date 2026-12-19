use std::process::Command;

use crate::bundle::{load_bundle, load_bundle_with, Bundle};
use crate::compare::{compare_loaded_bundles, CompareFormat};
use crate::parquet::read_table_bytes;

const MAX_STATIC_FILE_BYTES: usize = 50_000_000;
const DISALLOWED_STATIC_HOSTS: [&str; 4] = [
    "github.com",
    "githubusercontent.com",
    "huggingface.co",
    "hf.co",
];

fn url_scheme(source: &str) -> Option<&str> {
    let (scheme, _) = source.split_once("://")?;
    if !scheme.is_empty()
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        Some(scheme)
    } else {
        None
    }
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn extract_host<'a>(authority: &'a str, url: &str) -> Result<&'a str, String> {
    if authority.is_empty() {
        return Err(format!("error: static bundle URL '{url}' has no host"));
    }
    if authority.contains('@') {
        return Err(format!(
            "error: static bundle URL '{url}' must not include credentials"
        ));
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return Err(format!(
                "error: static bundle URL '{url}' has an unclosed IPv6 host"
            ));
        };
        if host.is_empty() {
            return Err(format!("error: static bundle URL '{url}' has no host"));
        }
        if let Some(port) = after.strip_prefix(':') {
            if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(format!(
                    "error: static bundle URL '{url}' has an invalid port"
                ));
            }
        } else if !after.is_empty() {
            return Err(format!(
                "error: static bundle URL '{url}' has an invalid authority"
            ));
        }
        return Ok(host);
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if host.is_empty() {
        return Err(format!("error: static bundle URL '{url}' has no host"));
    }
    if let Some(port) = port {
        if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!(
                "error: static bundle URL '{url}' has an invalid port"
            ));
        }
    }
    Ok(host)
}

pub(crate) fn validate_static_bundle_url(url: &str) -> Result<String, String> {
    if url
        .bytes()
        .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(format!(
            "error: static bundle URL '{url}' contains whitespace or control characters"
        ));
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(format!("error: invalid static bundle URL '{url}'"));
    };
    let lower_scheme = scheme.to_ascii_lowercase();
    if lower_scheme != "http" && lower_scheme != "https" {
        return Err(format!(
            "error: unsupported URL scheme '{scheme}' in '{url}': use a local directory or an http:// or https:// static bundle URL"
        ));
    }
    if rest.contains('?') {
        return Err(format!(
            "error: static bundle URL '{url}' must not contain a query string (no query endpoint)"
        ));
    }
    if rest.contains('#') {
        return Err(format!(
            "error: static bundle URL '{url}' must not contain a fragment"
        ));
    }
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let host = extract_host(authority, url)?;
    let lower_host = host.trim_end_matches('.').to_ascii_lowercase();
    if DISALLOWED_STATIC_HOSTS
        .iter()
        .any(|domain| host_matches_domain(&lower_host, domain))
    {
        return Err(format!(
            "error: static bundle URL '{url}' targets disallowed host '{lower_host}': static bundle loading does not contact GitHub or Hugging Face"
        ));
    }
    if path
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(format!(
            "error: static bundle URL '{url}' must not contain '.' or '..' path segments"
        ));
    }
    let trimmed_path = path.trim_end_matches('/');
    Ok(format!("{lower_scheme}://{authority}{trimmed_path}"))
}

pub(crate) fn fetch_static_bytes(url: &str) -> Result<Vec<u8>, String> {
    let output = Command::new("curl")
        .arg("-sS")
        .arg("--proto")
        .arg("=http,https")
        .arg("--max-time")
        .arg("30")
        .arg("--max-filesize")
        .arg(MAX_STATIC_FILE_BYTES.to_string())
        .arg("-A")
        .arg("priora")
        .arg("-w")
        .arg("\n%{http_code}")
        .arg("--")
        .arg(url)
        .output()
        .map_err(|error| format!("error: cannot run curl for '{url}': {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "error: cannot fetch '{url}': curl exited {}; {}",
            output.status,
            stderr.trim_end()
        ));
    }
    let Some(split) = output.stdout.iter().rposition(|&byte| byte == b'\n') else {
        return Err(format!(
            "error: cannot fetch '{url}': missing HTTP status code"
        ));
    };
    let body = &output.stdout[..split];
    let code_text = std::str::from_utf8(&output.stdout[split + 1..])
        .map_err(|_| format!("error: cannot fetch '{url}': invalid HTTP status code"))?;
    let status = code_text
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("error: cannot fetch '{url}': invalid HTTP status '{code_text}'"))?;
    if (300..400).contains(&status) {
        return Err(format!(
            "error: cannot fetch '{url}': HTTP {status} redirect is not followed for static bundles"
        ));
    }
    if status != 200 {
        return Err(format!("error: cannot fetch '{url}': HTTP {status}"));
    }
    if body.len() > MAX_STATIC_FILE_BYTES {
        return Err(format!(
            "error: static bundle file '{url}' exceeds {MAX_STATIC_FILE_BYTES} bytes"
        ));
    }
    Ok(body.to_vec())
}

fn load_http_bundle(url: &str) -> Result<Bundle, String> {
    let base = validate_static_bundle_url(url)?;
    let manifest_url = format!("{base}/manifest.json");
    let manifest_bytes = fetch_static_bytes(&manifest_url)?;
    let manifest_raw = String::from_utf8(manifest_bytes)
        .map_err(|_| format!("error: manifest '{manifest_url}' is not UTF-8"))?;
    load_bundle_with(&base, &manifest_url, &manifest_raw, |table| {
        let table_url = format!("{base}/{table}");
        let bytes = fetch_static_bytes(&table_url)?;
        let rows = read_table_bytes(&bytes, &table_url)?;
        Ok((table_url, rows))
    })
}

fn load_bundle_source(source: &str) -> Result<Bundle, String> {
    if let Some(scheme) = url_scheme(source) {
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            return load_http_bundle(source);
        }
        return Err(format!(
            "error: unsupported URL scheme '{scheme}' in '{source}': use a local directory or an http:// or https:// static bundle URL"
        ));
    }
    load_bundle(source)
}

pub(crate) fn compare_bundle_sources(
    old_source: &str,
    new_source: &str,
    format: CompareFormat,
) -> Result<String, String> {
    let old = load_bundle_source(old_source)?;
    let new = load_bundle_source(new_source)?;
    compare_loaded_bundles(&old, &new, format)
}

#[cfg(test)]
mod tests {
    use super::validate_static_bundle_url;

    #[test]
    fn static_bundle_url_validation_accepts_static_hosts_and_rejects_disallowed_ones() {
        assert_eq!(
            validate_static_bundle_url("http://127.0.0.1:8080/so101-pinned/").expect("valid"),
            "http://127.0.0.1:8080/so101-pinned"
        );
        assert_eq!(
            validate_static_bundle_url("HTTPS://[::1]:8080/bundles/v1").expect("valid ipv6"),
            "https://[::1]:8080/bundles/v1"
        );
        assert_eq!(
            validate_static_bundle_url("https://edgesentry.github.io/priora/v1/")
                .expect("github pages static host allowed"),
            "https://edgesentry.github.io/priora/v1"
        );
        for (url, needle) in [
            ("https://api.github.com/repos/x/y", "GitHub or Hugging Face"),
            ("https://github.com./x/y", "GitHub or Hugging Face"),
            (
                "https://raw.githubusercontent.com/x/y/main",
                "GitHub or Hugging Face",
            ),
            (
                "https://huggingface.co/datasets/x/y",
                "GitHub or Hugging Face",
            ),
            ("https://cdn.hf.co/x/y", "GitHub or Hugging Face"),
            ("http://127.0.0.1:8080/a?q=1", "query"),
            ("http://127.0.0.1:8080/a#top", "fragment"),
            ("http://user:pass@127.0.0.1:8080/a", "credentials"),
            ("http://127.0.0.1:8080/a/../b", "path segments"),
        ] {
            let err = validate_static_bundle_url(url).expect_err(url);
            assert!(err.contains(needle), "{url}: {err}");
        }
    }
}
