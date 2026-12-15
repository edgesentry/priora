use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::attribution::{validate_attribution_bytes, ATTRIBUTION_FILE};
use crate::bundle::{load_bundle, validate_snapshot_id, TABLES};
use crate::embedded::{SCHEMA_JSON, SNAPSHOT_COMPAT_JSON};
use crate::json::{obj, serialize_snapshot, string_value, Json, Parser};
use crate::parquet::read_table;
use crate::publish_check::{publish_violations, search_index_violations};
use crate::search_index::{build_index, INDEX_FILE, INDEX_FORMAT, INDEX_VERSION};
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
    rows: Option<usize>,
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

fn table_checksum(table: &Table, include_rows: bool) -> Json {
    let mut fields = vec![("sha256", string_value(&hex_digest(&table.bytes)))];
    if include_rows {
        if let Some(rows) = table.rows {
            fields.push(("rows", Json::Num(rows.to_string())));
        }
    }
    if table.name == INDEX_FILE {
        fields.push(("format", string_value(INDEX_FORMAT)));
        fields.push(("index_format_version", string_value(INDEX_VERSION)));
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
            .map(|table| (table.name, table_checksum(table, true)))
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
            .map(|table| (table.name, table_checksum(table, false))),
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
    let (index_rows, index_bytes) = build_index(&bundle.nodes, &bundle.edges, &bundle.conflicts)?;
    let violations = search_index_violations(&index_rows);
    if !violations.is_empty() {
        let mut message =
            "error: publish allow-list violations (ontology/publish-allowlist.json):\n".to_owned();
        for violation in violations {
            message.push_str(&format!("  {violation}\n"));
        }
        return Err(message);
    }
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
        tables.push(Table {
            name,
            bytes,
            rows: Some(rows),
        });
    }
    tables.push(Table {
        name: INDEX_FILE,
        bytes: index_bytes,
        rows: Some(index_rows.len()),
    });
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
            rows: Some(skipped.len()),
        });
    }
    let attribution_path = Path::new(bundle_dir).join(ATTRIBUTION_FILE);
    if attribution_path.is_file() {
        let bytes = fs::read(&attribution_path).map_err(|error| {
            format!(
                "error: cannot read '{}': {error}\n",
                attribution_path.display()
            )
        })?;
        validate_attribution_bytes(&bytes, &attribution_path.display().to_string())
            .map_err(|error| format!("{error}\n"))?;
        tables.push(Table {
            name: ATTRIBUTION_FILE,
            bytes,
            rows: None,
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

pub mod search_index {
    use std::collections::BTreeSet;

    use crate::ask::{
        compile_intents, pinned_robot_id, render_links_and_models, render_unresolved_conflicts,
        LinkRow, ModelRow,
    };
    use crate::ask_search::{
        column, conflict_groups, render_unlinked_rows, search_sections, UnlinkedRow,
    };
    use crate::parquet::{read_table_bytes_with_columns, write_table_bytes, Table, TableRow};
    use crate::skipped::{render_skipped_section, SkippedCandidate};

    pub(crate) const INDEX_FILE: &str = "search-index.parquet";
    pub(crate) const INDEX_FORMAT: &str = "priora-search-index";
    pub(crate) const INDEX_VERSION: &str = "1";
    pub(crate) const INDEX_COLUMNS: [&str; 11] = [
        "id",
        "kind",
        "label",
        "license",
        "source_url",
        "search_section",
        "search_rank",
        "link_relation",
        "derived_from",
        "asserting_source",
        "unresolved_conflicts",
    ];

    fn owned(row: &TableRow, name: &str) -> Option<String> {
        column(row, name).map(str::to_owned)
    }

    fn index_row(
        node: &TableRow,
        section: &str,
        rank: usize,
        label: Option<String>,
        answer: [Option<String>; 4],
    ) -> TableRow {
        let [relation, derived_from, asserting_source, conflicts] = answer;
        let values = [
            owned(node, "id"),
            owned(node, "kind"),
            label,
            owned(node, "license"),
            owned(node, "source_url"),
            Some(section.to_owned()),
            Some(format!("{rank:06}")),
            relation,
            derived_from,
            asserting_source,
            conflicts,
        ];
        INDEX_COLUMNS
            .into_iter()
            .zip(values)
            .map(|(name, value)| (name.to_owned(), value))
            .collect()
    }

    fn node<'a>(nodes: &'a [TableRow], id: &str) -> Result<&'a TableRow, String> {
        nodes
            .iter()
            .find(|row| column(row, "id") == Some(id))
            .ok_or_else(|| format!("error: answered node '{id}' is absent from nodes.parquet"))
    }

    pub(crate) fn build_index(
        nodes: &[TableRow],
        edges: &[TableRow],
        conflicts: &[TableRow],
    ) -> Result<(Vec<TableRow>, Vec<u8>), String> {
        let sections = search_sections(nodes, edges, conflicts)?;
        let mut rows = Vec::new();
        let mut answered = BTreeSet::new();

        for (rank, (relation, id, label, source)) in sections.links.iter().enumerate() {
            answered.insert(id.clone());
            rows.push(index_row(
                node(nodes, id)?,
                "linked",
                rank,
                Some(label.clone()),
                [Some(relation.clone()), None, Some(source.clone()), None],
            ));
        }
        for (rank, (id, label, dataset, source)) in sections.models.iter().enumerate() {
            answered.insert(id.clone());
            rows.push(index_row(
                node(nodes, id)?,
                "model",
                rank,
                Some(label.clone()),
                [None, Some(dataset.clone()), Some(source.clone()), None],
            ));
        }
        for (rank, (id, label, conflict_id, subject)) in sections.unlinked.iter().enumerate() {
            answered.insert(id.clone());
            let flagged = if conflict_id.is_empty() {
                None
            } else {
                Some(
                    serde_json::to_string(&[(conflict_id, subject)]).map_err(|error| {
                        format!("error: cannot encode search index conflict: {error}")
                    })?,
                )
            };
            rows.push(index_row(
                node(nodes, id)?,
                "unlinked",
                rank,
                Some(label.clone()),
                [None, None, None, flagged],
            ));
        }

        let mut others = nodes
            .iter()
            .filter(|row| column(row, "id").is_none_or(|id| !answered.contains(id)))
            .collect::<Vec<_>>();
        others.sort_by(|left, right| column(left, "id").cmp(&column(right, "id")));
        for (rank, row) in others.into_iter().enumerate() {
            rows.push(index_row(
                row,
                "other",
                rank,
                owned(row, "label"),
                [None, None, None, None],
            ));
        }

        let table = Table::from_rows_with_columns(&rows, &INDEX_COLUMNS);
        let bytes = write_table_bytes(&table, INDEX_FILE)?;
        Ok((rows, bytes))
    }

    fn invalid(error: String) -> String {
        format!(
            "error: invalid search index: {}",
            error.trim().trim_start_matches("error: ")
        )
    }

    fn conflict_pairs(raw: &str) -> Result<Vec<(String, String)>, String> {
        serde_json::from_str(raw).map_err(|error| {
            format!("error: invalid search index unresolved_conflicts JSON: {error}")
        })
    }

    pub(crate) fn parse_index(bytes: &[u8]) -> Result<Vec<TableRow>, String> {
        let (rows, columns) = read_table_bytes_with_columns(bytes, INDEX_FILE).map_err(invalid)?;
        let expected = INDEX_COLUMNS.map(str::to_owned).to_vec();
        if columns != expected {
            return Err(format!(
                "error: invalid search index columns: expected [{}], got [{}]",
                expected.join(", "),
                columns.join(", ")
            ));
        }
        for (position, row) in rows.iter().enumerate() {
            let name = format!("search index row {}", position + 1);
            let section = column(row, "search_section")
                .filter(|section| matches!(*section, "linked" | "model" | "unlinked" | "other"))
                .ok_or_else(|| format!("error: {name} has an unknown search_section"))?;
            let rank = column(row, "search_rank").unwrap_or("");
            if rank.len() != 6 || !rank.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(format!("error: {name} has an invalid search_rank '{rank}'"));
            }
            match (section, column(row, "unresolved_conflicts")) {
                ("unlinked", Some(raw)) => {
                    conflict_pairs(raw)?;
                }
                ("unlinked", None) => {}
                (_, Some(_)) => {
                    return Err(format!(
                        "error: {name} has unresolved_conflicts outside the unlinked section"
                    ));
                }
                (_, None) => {}
            }
        }
        Ok(rows)
    }

    fn ordered_rows<'a>(rows: &'a [TableRow], section: &str) -> Vec<&'a TableRow> {
        let mut selected = rows
            .iter()
            .filter(|row| column(row, "search_section") == Some(section))
            .collect::<Vec<_>>();
        selected.sort_by_key(|row| column(row, "search_rank").unwrap_or(""));
        selected
    }

    pub(crate) fn render_index_answer(
        index_rows: &[TableRow],
        conflicts_rows: &[TableRow],
        skipped: &[SkippedCandidate],
    ) -> Result<String, String> {
        let robot_id = pinned_robot_id(&compile_intents()?)?;
        let links = ordered_rows(index_rows, "linked")
            .into_iter()
            .map(|row| {
                (
                    column(row, "link_relation").unwrap_or("").to_owned(),
                    column(row, "id").unwrap_or("").to_owned(),
                    column(row, "label").unwrap_or("").to_owned(),
                    column(row, "asserting_source").unwrap_or("").to_owned(),
                )
            })
            .collect::<Vec<LinkRow>>();
        let models = ordered_rows(index_rows, "model")
            .into_iter()
            .map(|row| {
                (
                    column(row, "id").unwrap_or("").to_owned(),
                    column(row, "label").unwrap_or("").to_owned(),
                    column(row, "derived_from").unwrap_or("").to_owned(),
                    column(row, "asserting_source").unwrap_or("").to_owned(),
                )
            })
            .collect::<Vec<ModelRow>>();

        let mut unlinked = Vec::<UnlinkedRow>::new();
        for row in ordered_rows(index_rows, "unlinked") {
            let id = column(row, "id").unwrap_or("").to_owned();
            let label = column(row, "label").unwrap_or("").to_owned();
            if let Some(raw) = column(row, "unresolved_conflicts") {
                for (conflict_id, subject) in conflict_pairs(raw)? {
                    unlinked.push((id.clone(), label.clone(), conflict_id, subject));
                }
            } else {
                unlinked.push((id, label, String::new(), String::new()));
            }
        }
        let groups = conflict_groups(conflicts_rows)?;
        let mut out = render_links_and_models(&robot_id, &links, &models);
        out.push_str(&render_unlinked_rows(&robot_id, &unlinked, &groups));
        out.push_str(&render_unresolved_conflicts(conflicts_rows)?);
        out.push_str(&render_skipped_section(skipped));
        Ok(out)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::parquet::read_table;

        fn built_rows() -> Vec<TableRow> {
            let dir = format!(
                "{}/fixtures/bundles/so101-search",
                env!("CARGO_MANIFEST_DIR")
            );
            let read = |name| read_table(&format!("{dir}/{name}.parquet")).expect("fixture table");
            build_index(&read("nodes"), &read("edges"), &read("conflicts"))
                .expect("index")
                .0
        }

        fn encode(rows: &[TableRow], columns: &[&str]) -> Vec<u8> {
            write_table_bytes(&Table::from_rows_with_columns(rows, columns), INDEX_FILE)
                .expect("index bytes")
        }

        #[test]
        fn parser_rejects_bad_schema_sections_ranks_and_conflict_json() {
            assert!(parse_index(b"not parquet").is_err());
            let rows = built_rows();
            let mut names = INDEX_COLUMNS.to_vec();
            names.push("unexpected");
            let mut unknown = rows.clone();
            unknown[0].push(("unexpected".to_owned(), Some("x".to_owned())));
            assert!(parse_index(&encode(&unknown, &names))
                .expect_err("unknown column")
                .contains("columns"));

            let set = |rows: &mut Vec<TableRow>, section: &str, column_name: &str, value: &str| {
                let row = rows
                    .iter_mut()
                    .find(|row| column(row, "search_section") == Some(section))
                    .expect("section row");
                row.iter_mut()
                    .find(|(name, _)| name == column_name)
                    .expect("column")
                    .1 = Some(value.to_owned());
            };
            let mut bad_section = rows.clone();
            set(&mut bad_section, "linked", "search_section", "future");
            assert!(parse_index(&encode(&bad_section, &INDEX_COLUMNS)).is_err());
            let mut bad_rank = rows.clone();
            set(&mut bad_rank, "linked", "search_rank", "1");
            assert!(parse_index(&encode(&bad_rank, &INDEX_COLUMNS)).is_err());
            let mut bad_json = rows;
            set(
                &mut bad_json,
                "unlinked",
                "unresolved_conflicts",
                "not json",
            );
            assert!(parse_index(&encode(&bad_json, &INDEX_COLUMNS)).is_err());
        }
    }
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
                rows: Some(index),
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
