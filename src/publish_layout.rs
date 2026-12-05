use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::bundle::{load_bundle, validate_snapshot_id, TABLES};
use crate::embedded::{SCHEMA_JSON, SNAPSHOT_COMPAT_JSON};
use crate::json::{obj, serialize_snapshot, string_value, Json, Parser};
use crate::parquet::read_table;
use crate::publish_check::publish_violations;
use crate::sha256::hex_digest;
use crate::skipped::{read_skipped_table, SKIPPED_FILE};

pub const DATA_FORMAT_MAJOR: &str = "1";

static TEMPORARY_COUNTER: AtomicU64 = AtomicU64::new(0);

fn staging_name(snapshot_id: &str) -> String {
    format!(
        ".tmp-{snapshot_id}-{}-{}",
        std::process::id(),
        TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

struct Table {
    name: &'static str,
    bytes: Vec<u8>,
    rows: usize,
}

struct OutputFile {
    name: &'static str,
    bytes: Vec<u8>,
}

fn checksum(bytes: &[u8], rows: Option<usize>) -> Json {
    let mut fields = vec![("sha256", string_value(&hex_digest(bytes)))];
    if let Some(rows) = rows {
        fields.push(("rows", Json::Num(rows.to_string())));
    }
    obj(fields)
}

fn metadata(
    format: &str,
    snapshot_id: &str,
    schema: &str,
    minimum: &str,
) -> Vec<(&'static str, Json)> {
    vec![
        ("format", string_value(format)),
        ("data_format_major", string_value(DATA_FORMAT_MAJOR)),
        ("snapshot_id", string_value(snapshot_id)),
        ("schema_version", string_value(schema)),
        ("min_priora_version", string_value(minimum)),
    ]
}

fn schema_version() -> String {
    format!("schema-sha256:{}", hex_digest(SCHEMA_JSON.as_bytes()))
}

fn min_priora_version() -> Result<String, String> {
    let doc = Parser::new(SNAPSHOT_COMPAT_JSON).parse().map_err(|error| {
        format!("error: invalid embedded snapshot compatibility metadata: {error}")
    })?;
    doc.get("min_priora_version")
        .and_then(Json::as_str)
        .filter(|version| !version.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            "error: embedded snapshot compatibility metadata has no 'min_priora_version' string"
                .to_owned()
        })
}

fn manifests(snapshot_id: &str, tables: &[Table]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let schema = schema_version();
    let minimum = min_priora_version()?;
    let mut snapshot = metadata("priora-snapshot", snapshot_id, &schema, &minimum);
    snapshot.push((
        "files",
        obj(tables
            .iter()
            .map(|table| (table.name, checksum(&table.bytes, Some(table.rows))))
            .collect()),
    ));
    let snapshot = serialize_snapshot(&obj(snapshot)).into_bytes();

    let mut pointer = metadata("priora-snapshot-pointer", snapshot_id, &schema, &minimum);
    pointer.push((
        "snapshot_path",
        string_value(&format!("snapshots/{snapshot_id}")),
    ));
    let mut files = vec![("manifest.json", checksum(&snapshot, None))];
    files.extend(
        tables
            .iter()
            .map(|table| (table.name, checksum(&table.bytes, None))),
    );
    pointer.push(("files", obj(files)));
    let pointer = serialize_snapshot(&obj(pointer)).into_bytes();
    Ok((snapshot, pointer))
}

fn verify_snapshot(dir: &Path, files: &[OutputFile]) -> Result<(), String> {
    for file in files {
        let path = dir.join(file.name);
        if !fs::read(&path).is_ok_and(|actual| actual == file.bytes) {
            return Err(format!(
                "error: immutable snapshot file '{}' differs from the requested publication\n",
                path.display()
            ));
        }
    }
    let entries = fs::read_dir(dir).map_err(|error| {
        format!(
            "error: cannot inspect immutable snapshot directory '{}': {error}\n",
            dir.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "error: cannot inspect immutable snapshot directory '{}': {error}\n",
                dir.display()
            )
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !files.iter().any(|file| file.name == name) {
            return Err(format!(
                "error: immutable snapshot file '{}' is not part of the requested publication\n",
                entry.path().display()
            ));
        }
    }
    Ok(())
}

fn create_staging_dir(parent: &Path, snapshot_id: &str) -> Result<PathBuf, String> {
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "error: cannot create snapshots directory '{}': {error}\n",
            parent.display()
        )
    })?;
    let dir = parent.join(staging_name(snapshot_id));
    if let Err(error) = fs::create_dir(&dir) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(format!(
                "error: cannot create snapshot staging directory '{}': {error}\n",
                dir.display()
            ));
        }
        fs::remove_dir_all(&dir).map_err(|error| {
            format!(
                "error: cannot replace snapshot staging directory '{}': {error}\n",
                dir.display()
            )
        })?;
        fs::create_dir(&dir).map_err(|error| {
            format!(
                "error: cannot create snapshot staging directory '{}': {error}\n",
                dir.display()
            )
        })?;
    }
    Ok(dir)
}

fn remove_staging_dir(dir: &Path) -> Result<(), String> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "error: cannot remove snapshot staging directory '{}': {error}\n",
            dir.display()
        )),
    }
}

fn write_snapshot(dir: &Path, files: &[OutputFile]) -> Result<(), String> {
    for file in files {
        let path = dir.join(file.name);
        fs::write(&path, &file.bytes).map_err(|error| {
            format!(
                "error: cannot write snapshot file '{}': {error}\n",
                path.display()
            )
        })?;
        let actual = fs::read(&path).map_err(|error| {
            format!(
                "error: cannot verify staged snapshot file '{}': {error}\n",
                path.display()
            )
        })?;
        if actual != file.bytes {
            return Err(format!(
                "error: staged snapshot file '{}' differs after writing\n",
                path.display()
            ));
        }
    }
    Ok(())
}

fn write_pointer(dir: &Path, bytes: &[u8]) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|error| {
        format!(
            "error: cannot create pointer directory '{}': {error}\n",
            dir.display()
        )
    })?;
    let destination = dir.join("manifest.json");
    let temporary = dir.join(format!(
        ".manifest.json.{}.{}.tmp",
        std::process::id(),
        TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = fs::write(&temporary, bytes).and_then(|_| fs::rename(&temporary, &destination));
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "error: cannot update pointer '{}': {error}\n",
            destination.display()
        ));
    }
    Ok(())
}

pub(crate) fn publish_layout(bundle_dir: &str, out_dir: &str) -> Result<String, String> {
    let mut raw = Vec::new();
    for name in TABLES {
        let path = Path::new(bundle_dir).join(name);
        raw.push(read_table(&path.to_string_lossy())?);
    }
    let skipped_path = Path::new(bundle_dir).join(SKIPPED_FILE);
    let skipped = read_skipped_table(bundle_dir)?;
    let skipped_raw = if skipped_path.is_file() {
        read_table(&skipped_path.to_string_lossy())?
    } else {
        Vec::new()
    };
    let violations = publish_violations(&raw[0], &raw[1], &raw[2], &skipped_raw);
    if !violations.is_empty() {
        let mut message =
            "error: publish allow-list violations (ontology/publish-allowlist.json):\n".to_owned();
        for violation in violations {
            message.push_str(&format!("  {violation}\n"));
        }
        return Err(message);
    }

    let bundle = load_bundle(bundle_dir)?;
    validate_snapshot_id(&bundle.snapshot_id)?;
    let counts = [
        bundle.nodes.len(),
        bundle.edges.len(),
        bundle.conflicts.len(),
    ];
    let mut tables = Vec::new();
    for (name, rows) in TABLES.into_iter().zip(counts) {
        let path = Path::new(bundle_dir).join(name);
        let bytes = fs::read(&path)
            .map_err(|error| format!("error: cannot read table '{}': {error}\n", path.display()))?;
        tables.push(Table { name, bytes, rows });
    }
    if skipped_path.is_file() {
        let bytes = fs::read(&skipped_path).map_err(|error| {
            format!(
                "error: cannot read table '{}': {error}\n",
                skipped_path.display()
            )
        })?;
        tables.push(Table {
            name: SKIPPED_FILE,
            bytes,
            rows: skipped.len(),
        });
    }
    let (snapshot_manifest, pointer) = manifests(&bundle.snapshot_id, &tables)?;

    let major = Path::new(out_dir).join(format!("v{DATA_FORMAT_MAJOR}"));
    let snapshots_dir = major.join("snapshots");
    let snapshot_dir = snapshots_dir.join(&bundle.snapshot_id);
    let mut files: Vec<OutputFile> = tables
        .into_iter()
        .map(|table| OutputFile {
            name: table.name,
            bytes: table.bytes,
        })
        .collect();
    files.push(OutputFile {
        name: "manifest.json",
        bytes: snapshot_manifest,
    });
    let staging_dir = create_staging_dir(&snapshots_dir, &bundle.snapshot_id)?;
    let result = (|| {
        write_snapshot(&staging_dir, &files)?;
        if snapshot_dir.exists() {
            verify_snapshot(&snapshot_dir, &files)?;
        } else {
            match fs::rename(&staging_dir, &snapshot_dir) {
                Ok(()) => {}
                Err(_) if snapshot_dir.exists() => verify_snapshot(&snapshot_dir, &files)?,
                Err(error) => {
                    return Err(format!(
                        "error: cannot publish snapshot directory '{}' as '{}': {error}\n",
                        staging_dir.display(),
                        snapshot_dir.display()
                    ));
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = remove_staging_dir(&staging_dir);
        return Err(error);
    }
    remove_staging_dir(&staging_dir)?;
    write_pointer(&major.join("latest"), &pointer)?;

    Ok(format!(
        "Published {}: v{DATA_FORMAT_MAJOR}/latest -> v{DATA_FORMAT_MAJOR}/snapshots/{} ({} files) -> {out_dir}\n",
        bundle.snapshot_id,
        bundle.snapshot_id,
        files.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_names_are_unique_hidden_and_scoped_to_the_snapshot() {
        let first = staging_name("unit-snapshot");
        let second = staging_name("unit-snapshot");
        assert_ne!(first, second);
        for name in [first, second] {
            assert!(name.starts_with(".tmp-"));
            assert!(name.contains("unit-snapshot"));
        }
    }

    #[test]
    fn snapshot_ids_starting_with_a_dot_are_rejected() {
        for id in [".", "..", ".hidden"] {
            let error = validate_snapshot_id(id).expect_err("hidden snapshot id");
            assert!(error.contains("must start with a letter, digit, '_' or '-'"));
        }
        assert!(validate_snapshot_id("visible.snapshot").is_ok());
    }

    #[test]
    fn manifests_describe_the_exact_table_bytes() {
        let tables = TABLES
            .into_iter()
            .enumerate()
            .map(|(index, name)| Table {
                name,
                bytes: vec![index as u8; index + 1],
                rows: index,
            })
            .collect::<Vec<_>>();
        let (snapshot, pointer) = manifests("unit-snapshot", &tables).expect("manifests");
        let snapshot_doc = Parser::new(std::str::from_utf8(&snapshot).expect("UTF-8"))
            .parse()
            .expect("snapshot JSON");
        let pointer_doc = Parser::new(std::str::from_utf8(&pointer).expect("UTF-8"))
            .parse()
            .expect("pointer JSON");
        for table in &tables {
            for doc in [&snapshot_doc, &pointer_doc] {
                assert_eq!(
                    doc.get("files")
                        .and_then(|files| files.get(table.name))
                        .and_then(|file| file.get("sha256"))
                        .and_then(Json::as_str),
                    Some(hex_digest(&table.bytes).as_str())
                );
            }
        }
        assert_eq!(
            pointer_doc
                .get("files")
                .and_then(|files| files.get("manifest.json"))
                .and_then(|file| file.get("sha256"))
                .and_then(Json::as_str),
            Some(hex_digest(&snapshot).as_str())
        );
    }
}
