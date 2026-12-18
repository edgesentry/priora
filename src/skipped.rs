use std::fs;
use std::path::Path;

use crate::parquet::{
    read_table, read_table_bytes, read_table_column_names, read_table_column_names_bytes,
    table_with_production_columns_named, write_table, TableRow,
};
use crate::search::{asset_admission, Admission};

pub const SKIPPED_FILE: &str = "skipped.parquet";
const COLUMNS: [&str; 3] = ["id", "source_url", "reason"];

// The complete, closed set of collection skip reasons. Only these stable
// codes reach Parquet; upstream diagnostics and README details never do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkipReason {
    MissingMetadataFile,
    UnsupportedRepoType,
    SearchTruncated,
    UnconfirmedRobotType,
    OversizedRemoteFile,
    TimedOutRemoteRequest,
    TransientTransportError,
    UnavailableRemoteItem,
    InvalidUtf8RemoteFile,
}

impl SkipReason {
    pub const ALL: [Self; 9] = [
        Self::MissingMetadataFile,
        Self::UnsupportedRepoType,
        Self::SearchTruncated,
        Self::UnconfirmedRobotType,
        Self::OversizedRemoteFile,
        Self::TimedOutRemoteRequest,
        Self::TransientTransportError,
        Self::UnavailableRemoteItem,
        Self::InvalidUtf8RemoteFile,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MissingMetadataFile => "missing_metadata_file",
            Self::UnsupportedRepoType => "unsupported_repo_type",
            Self::SearchTruncated => "search_truncated",
            Self::UnconfirmedRobotType => "unconfirmed_robot_type",
            Self::OversizedRemoteFile => "oversized_remote_file",
            Self::TimedOutRemoteRequest => "timed_out_remote_request",
            Self::TransientTransportError => "transient_transport_error",
            Self::UnavailableRemoteItem => "unavailable_remote_item",
            Self::InvalidUtf8RemoteFile => "invalid_utf8_remote_file",
        }
    }

    pub fn parse(code: &str) -> Result<Self, String> {
        match code {
            "missing_metadata_file" => Ok(Self::MissingMetadataFile),
            "unsupported_repo_type" => Ok(Self::UnsupportedRepoType),
            "search_truncated" => Ok(Self::SearchTruncated),
            "unconfirmed_robot_type" => Ok(Self::UnconfirmedRobotType),
            "oversized_remote_file" => Ok(Self::OversizedRemoteFile),
            "timed_out_remote_request" => Ok(Self::TimedOutRemoteRequest),
            "transient_transport_error" => Ok(Self::TransientTransportError),
            "unavailable_remote_item" => Ok(Self::UnavailableRemoteItem),
            "invalid_utf8_remote_file" => Ok(Self::InvalidUtf8RemoteFile),
            _ => Err(format!("unknown skipped reason code '{code}'")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedCandidate {
    pub id: String,
    pub source_url: String,
    pub reason: SkipReason,
}

impl SkippedCandidate {
    pub fn new(
        id: impl Into<String>,
        source_url: impl Into<String>,
        reason: SkipReason,
    ) -> Result<Self, String> {
        let candidate = Self {
            id: id.into(),
            source_url: source_url.into(),
            reason,
        };
        for (column, value) in [
            ("id", candidate.id.as_str()),
            ("source_url", candidate.source_url.as_str()),
        ] {
            if value.is_empty() {
                return Err(format!(
                    "error: skipped candidate has an empty '{column}' string"
                ));
            }
        }
        Ok(candidate)
    }

    // Raw strings are accepted only at validation boundaries. Parsing the
    // closed reason code here keeps free-form text out of the typed writer.
    pub fn from_strings(id: &str, source_url: &str, reason: &str) -> Result<Self, String> {
        let reason = SkipReason::parse(reason)?;
        Self::new(id, source_url, reason)
    }

    fn dataset(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            source_url: format!("https://huggingface.co/datasets/{id}"),
            reason: SkipReason::MissingMetadataFile,
        }
    }

    fn repository(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            source_url: format!("https://github.com/{id}"),
            reason: SkipReason::UnsupportedRepoType,
        }
    }
}

// Offline collection predicates used by search.rs and deterministic tests.
// Fatal API/README fetches stay in search.rs; these functions see only a
// successfully fetched candidate's metadata/admission evidence.
pub fn dataset_skip(id: &str, card: Option<&str>, info: Option<&str>) -> Option<SkippedCandidate> {
    (card.is_none() || info.is_none()).then(|| SkippedCandidate::dataset(id))
}

pub fn repository_skip(id: &str, readme: &str) -> Option<SkippedCandidate> {
    (!matches!(asset_admission(readme), Admission::Asset(_)))
        .then(|| SkippedCandidate::repository(id))
}

fn candidate_sort_key(candidate: &SkippedCandidate) -> (&str, &str, &str) {
    (
        candidate.id.as_str(),
        candidate.reason.as_str(),
        candidate.source_url.as_str(),
    )
}

// Write the optional sidecar beside the graph tables. No skips means no
// sidecar, including removing one left by an earlier collection into OUT_DIR.
pub fn write_skipped_table(out_dir: &str, skips: &[SkippedCandidate]) -> Result<(), String> {
    let path = Path::new(out_dir).join(SKIPPED_FILE);
    if skips.is_empty() {
        return match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "error: cannot remove stale skipped table '{}': {error}",
                path.display()
            )),
        };
    }
    let mut skips = skips.to_vec();
    skips.sort_by(|left, right| candidate_sort_key(left).cmp(&candidate_sort_key(right)));
    let mut rows = Vec::with_capacity(skips.len());
    for skip in skips {
        let checked = SkippedCandidate::new(skip.id, skip.source_url, skip.reason)?;
        rows.push(vec![
            ("id".to_owned(), Some(checked.id)),
            ("source_url".to_owned(), Some(checked.source_url)),
            (
                "reason".to_owned(),
                Some(checked.reason.as_str().to_owned()),
            ),
        ]);
    }
    let present = COLUMNS.map(str::to_owned).to_vec();
    let table = table_with_production_columns_named(SKIPPED_FILE, &present, &rows)?;
    write_table(&path.to_string_lossy(), &table)
}

fn columns_error(source: &str, actual: &[String]) -> String {
    format!(
        "error: invalid skipped table '{source}': expected columns id, source_url, reason in that order; found {}",
        actual.join(", ")
    )
}

fn check_columns(source: &str, actual: &[String]) -> Result<(), String> {
    if actual == COLUMNS {
        Ok(())
    } else {
        Err(columns_error(source, actual))
    }
}

fn parse_rows(rows: &[TableRow], source: &str) -> Result<Vec<SkippedCandidate>, String> {
    let mut skips = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let columns = row.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
        check_columns(source, &columns)?;
        let value = |column: &str| {
            row.iter()
                .find(|(name, _)| name == column)
                .and_then(|(_, value)| value.as_deref())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    format!(
                        "error: invalid skipped table '{source}': row {} has a missing or empty '{column}' string",
                        index + 1
                    )
                })
        };
        let id = value("id")?;
        let source_url = value("source_url")?;
        let reason = value("reason")?;
        let skip = SkippedCandidate::from_strings(id, source_url, reason).map_err(|error| {
            format!("error: invalid skipped table '{source}': row '{id}': {error}")
        })?;
        skips.push(skip);
    }
    skips.sort_by(|left, right| candidate_sort_key(left).cmp(&candidate_sort_key(right)));
    Ok(skips)
}

// Missing means no skips. A present file is always schema- and value-checked,
// including a zero-row file whose rows alone could not reveal its columns.
pub fn read_skipped_table(parquet_dir: &str) -> Result<Vec<SkippedCandidate>, String> {
    let path = Path::new(parquet_dir).join(SKIPPED_FILE);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let source = path.to_string_lossy().into_owned();
    check_columns(&source, &read_table_column_names(&source)?)?;
    parse_rows(&read_table(&source)?, &source)
}

pub(crate) fn read_skipped_bytes(
    bytes: &[u8],
    source: &str,
) -> Result<Vec<SkippedCandidate>, String> {
    // Zero-row files have no row cells to infer columns from, so the
    // schema is checked from the Parquet metadata before reading rows.
    check_columns(source, &read_table_column_names_bytes(bytes, source)?)?;
    parse_rows(&read_table_bytes(bytes, source)?, source)
}

// The answer deliberately omits source URLs: those remain available in the
// sidecar, while this short section carries only stable ids and reason codes.
pub fn render_skipped_section(skips: &[SkippedCandidate]) -> String {
    if skips.is_empty() {
        return String::new();
    }
    let mut skips = skips.to_vec();
    skips.sort_by(|left, right| candidate_sort_key(left).cmp(&candidate_sort_key(right)));
    let mut out = "Skipped during collection:\n".to_owned();
    for skip in skips {
        out.push_str(&format!("  {}  {}\n", skip.id, skip.reason.as_str()));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("priora-skipped-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn sort_key_orders_by_id_then_reason_then_source_url_and_renders_section() {
        let c1 = SkippedCandidate::new(
            "a".to_owned(),
            "https://example.org/2".to_owned(),
            SkipReason::MissingMetadataFile,
        )
        .expect("c1");
        let c2 = SkippedCandidate::new(
            "a".to_owned(),
            "https://example.org/1".to_owned(),
            SkipReason::MissingMetadataFile,
        )
        .expect("c2");
        let c3 = SkippedCandidate::new(
            "a".to_owned(),
            "https://example.org/1".to_owned(),
            SkipReason::UnsupportedRepoType,
        )
        .expect("c3");
        let c4 = SkippedCandidate::new(
            "b".to_owned(),
            "https://example.org/1".to_owned(),
            SkipReason::MissingMetadataFile,
        )
        .expect("c4");

        assert!(candidate_sort_key(&c2) < candidate_sort_key(&c1));
        assert!(candidate_sort_key(&c1) < candidate_sort_key(&c3));
        assert!(candidate_sort_key(&c3) < candidate_sort_key(&c4));

        assert_eq!(render_skipped_section(&[]), "");
        let rendered = render_skipped_section(&[c4.clone(), c1.clone()]);
        assert!(rendered.starts_with("Skipped during collection:\n"));
        assert!(rendered.find("  a  ").expect("a") < rendered.find("  b  ").expect("b"));
    }

    #[test]
    fn write_and_read_skipped_bytes_round_trip_and_check_columns() {
        let dir = temp_dir("roundtrip");
        let skips = vec![SkippedCandidate::new(
            "org/ds".to_owned(),
            "https://example.org/ds".to_owned(),
            SkipReason::MissingMetadataFile,
        )
        .expect("valid candidate")];

        write_skipped_table(&dir.to_string_lossy(), &skips).expect("write skipped table");
        let bytes = fs::read(dir.join(SKIPPED_FILE)).expect("read skipped.parquet");
        let parsed = read_skipped_bytes(&bytes, SKIPPED_FILE).expect("read_skipped_bytes");
        assert_eq!(parsed, skips);

        let err = check_columns("bad.parquet", &["id".to_owned(), "reason".to_owned()])
            .expect_err("wrong columns must fail");
        assert!(err.contains("expected columns id, source_url, reason"));
        assert!(err.contains("id, reason"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_write_refuses_non_not_found_removal_error() {
        let dir = temp_dir("remove-dir-err");
        fs::create_dir_all(dir.join(SKIPPED_FILE)).expect("create dir at skipped.parquet");
        let err = write_skipped_table(&dir.to_string_lossy(), &[])
            .expect_err("removing a directory as a file must fail");
        assert!(err.contains("cannot remove stale skipped table"));
        let _ = fs::remove_dir_all(&dir);
    }
}
