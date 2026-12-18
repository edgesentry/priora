use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;

use crate::parquet::{
    read_table, read_table_column_names, read_table_file, write_table, Table, TableRow,
};

#[allow(dead_code)]
pub(crate) fn remap_table_string_values(
    path: &str,
    map: &BTreeMap<String, String>,
) -> Result<(), String> {
    let rows = read_table(path)?;
    let remapped: Vec<TableRow> = rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|(key, value)| {
                    let value = value.map(|text| map.get(&text).cloned().unwrap_or(text));
                    (key, value)
                })
                .collect()
        })
        .collect();
    write_table(path, &Table::from_rows(&remapped))
}

static TEMP_PARQUET_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn stage_parquet_bytes(bytes: &[u8], source: &str) -> Result<(PathBuf, TempFileGuard), String> {
    let seq = TEMP_PARQUET_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "priora-parquet-{}-{seq}.parquet",
        std::process::id()
    ));
    fs::write(&path, bytes)
        .map_err(|error| format!("error: cannot stage parquet '{source}': {error}"))?;
    Ok((path.clone(), TempFileGuard(path)))
}

// Read one fetched Parquet table from bytes via a private temp file cleaned up on Drop.
pub(crate) fn read_table_bytes(bytes: &[u8], source: &str) -> Result<Vec<TableRow>, String> {
    read_table_bytes_with_columns(bytes, source).map(|(rows, _)| rows)
}

pub(crate) fn read_table_bytes_with_columns(
    bytes: &[u8],
    source: &str,
) -> Result<(Vec<TableRow>, Vec<String>), String> {
    let (path, _guard) = stage_parquet_bytes(bytes, source)?;
    let file = fs::File::open(&path)
        .map_err(|error| format!("error: cannot read staged parquet '{source}': {error}"))?;
    read_table_file(file, source)
}

// Column names in file schema order, including tables that have no rows.
pub(crate) fn read_table_column_names_bytes(
    bytes: &[u8],
    source: &str,
) -> Result<Vec<String>, String> {
    let (path, _guard) = stage_parquet_bytes(bytes, source)?;
    read_table_column_names(path.to_str().ok_or_else(|| {
        format!("error: cannot read staged parquet '{source}': path is not UTF-8")
    })?)
}

/// Read `(task_index, task_label)` entries from a LeRobot `meta/tasks.parquet` file.
///
/// Accepts either an explicit `task` string column or pandas's `__index_level_0__`
/// string index column, paired with an optional integer `task_index` column.
pub(crate) fn read_tasks_parquet(path: &str) -> Result<Vec<(usize, String)>, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("error: cannot open tasks parquet '{path}': {error}"))?;
    let reader = SerializedFileReader::new(file)
        .map_err(|error| format!("error: invalid tasks parquet '{path}': {error}"))?;
    let rows = reader
        .get_row_iter(None)
        .map_err(|error| format!("error: cannot read rows from tasks parquet '{path}': {error}"))?;
    let mut tasks: BTreeMap<usize, String> = BTreeMap::new();
    for (row_idx, row) in rows.enumerate() {
        let row =
            row.map_err(|error| format!("error: invalid row in tasks parquet '{path}': {error}"))?;
        let mut task_col: Option<&str> = None;
        let mut index_level_col: Option<&str> = None;
        let mut task_index: Option<usize> = None;
        for (name, field) in row.get_column_iter() {
            match (name.as_str(), field) {
                ("task", Field::Str(value)) => task_col = Some(value.as_str()),
                ("__index_level_0__", Field::Str(value)) => index_level_col = Some(value.as_str()),
                ("task_index", Field::Long(n)) if *n >= 0 => {
                    task_index = usize::try_from(*n).ok();
                }
                ("task_index", Field::Int(n)) if *n >= 0 => {
                    task_index = usize::try_from(*n).ok();
                }
                ("task_index", Field::ULong(n)) => {
                    task_index = usize::try_from(*n).ok();
                }
                ("task_index", Field::UInt(n)) => {
                    task_index = usize::try_from(*n).ok();
                }
                _ => {}
            }
        }
        let Some(raw_label) = task_col.or(index_level_col) else {
            continue;
        };
        let trimmed = raw_label.trim();
        if trimmed.is_empty() {
            continue;
        }
        let bounded: String = trimmed.chars().take(256).collect();
        let idx = task_index.unwrap_or(row_idx);
        tasks.entry(idx).or_insert(bounded);
    }
    Ok(tasks.into_iter().collect())
}
