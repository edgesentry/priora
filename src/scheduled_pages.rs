use crate::live::fetch_text;
use crate::scheduled_fetch::{
    is_timeout_error, is_transient_transport_error, is_unavailable_http_error,
    is_wall_clock_budget_error, scheduled_next_link,
};

// ---- cursor pagination for scheduled listing requests ----
//
// Hugging Face and GitHub listing endpoints truncate long result sets behind
// an RFC 5988 `Link` `rel="next"` cursor. The first page alone is never the
// whole crawl for a large definition, so listing fetches follow the cursor
// until the listing is exhausted or the query's item cap is reached. Every
// page is one counted request against the same per-source budget; when the
// budget is exhausted the fetch error stays fatal, exactly as before.

#[derive(Clone)]
pub(crate) struct ListingPages {
    pub(crate) entries: Vec<String>,
    // A next cursor remained unfollowed (item cap reached) or a page fetch
    // failed: the listing is truncated relative to the full result set.
    pub(crate) truncated: bool,
}

/// Fetch a listing endpoint page by page. `parse` turns one page body into
/// the page's item ids. At most `item_cap` ids are accumulated; pagination
/// stops when the cursor is exhausted, the cap is reached, or a later-page
/// error allows truncation. Timeouts, transient transport failures, and
/// unavailable statuses are fatal on every page.
pub(crate) fn fetch_listing_pages(
    first_url: &str,
    item_cap: usize,
    parse: impl Fn(&str, &str) -> Result<Vec<String>, String>,
) -> Result<ListingPages, String> {
    let mut entries = Vec::new();
    let mut url = first_url.to_owned();
    loop {
        let body = match fetch_text(&url) {
            Ok(body) => body,
            Err(error) => {
                if entries.is_empty()
                    || is_timeout_error(&error)
                    || is_transient_transport_error(&error)
                    || is_unavailable_http_error(&error)
                    || is_wall_clock_budget_error(&error)
                {
                    return Err(error);
                }
                // Other later failures leave a partial first crawl rather than
                // no crawl at all: truncation, not a hard failure.
                return Ok(ListingPages {
                    entries,
                    truncated: true,
                });
            }
        };
        let mut dropped = false;
        for entry in parse(&body, &url)? {
            if entries.len() < item_cap {
                entries.push(entry);
            } else {
                dropped = true;
            }
        }
        if entries.len() >= item_cap {
            let truncated = dropped || scheduled_next_link(&url).is_some();
            return Ok(ListingPages { entries, truncated });
        }
        let Some(next) = scheduled_next_link(&url) else {
            return Ok(ListingPages {
                entries,
                truncated: false,
            });
        };
        if next == url {
            return Ok(ListingPages {
                entries,
                truncated: true,
            });
        }
        url = next;
    }
}
