use std::collections::BTreeSet;
use std::fs::{self, DirEntry};
use std::path::{Path, PathBuf};

use crate::bundle::TABLES;
use crate::json::{obj, serialize_snapshot, string_value, Json, Parser};
use crate::sha256::hex_digest;
use crate::skipped::SKIPPED_FILE;

struct Options {
    tree: String,
    prefix: String,
    frozen: BTreeSet<String>,
}

struct PlanObject {
    source: String,
    key: String,
    content_type: &'static str,
    sha256: String,
    bytes: usize,
}

fn argument_error(message: &str) -> String {
    format!("error: {message}\n\n{}", crate::cli::USAGE)
}

fn valid_prefix(prefix: &str) -> bool {
    !prefix.is_empty()
        && !prefix.starts_with('/')
        && prefix
            .split('/')
            .all(|component| !component.is_empty() && component != "." && component != "..")
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut tree = None;
    let mut prefix = String::new();
    let mut frozen = BTreeSet::new();
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--key-prefix" => {
                index += 1;
                let value = args
                    .get(index)
                    .filter(|value| !value.starts_with('-'))
                    .ok_or_else(|| {
                        argument_error("--key-prefix needs a non-empty object-key prefix")
                    })?;
                if !valid_prefix(value) {
                    return Err(argument_error(&format!(
                        "invalid key prefix '{value}': use non-empty relative components without '.' or '..'"
                    )));
                }
                prefix = value.clone();
            }
            "--freeze-major" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| argument_error("--freeze-major needs a major number"))?;
                if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(argument_error(&format!(
                        "invalid frozen major '{value}': use digits only, without a 'v' prefix"
                    )));
                }
                frozen.insert(value.clone());
            }
            flag if flag.starts_with('-') => {
                return Err(argument_error(&format!(
                    "unexpected publish-upload-plan flag '{flag}'"
                )));
            }
            path => {
                if tree.replace(path.to_owned()).is_some() {
                    return Err(argument_error(
                        "'publish-upload-plan' needs exactly one tree directory",
                    ));
                }
            }
        }
        index += 1;
    }
    let tree = tree
        .ok_or_else(|| argument_error("'publish-upload-plan' needs exactly one tree directory"))?;
    Ok(Options {
        tree,
        prefix,
        frozen,
    })
}

fn io_error(action: &str, path: &Path, error: std::io::Error) -> String {
    format!("error: cannot {action} '{}': {error}\n", path.display())
}

fn name(entry: &DirEntry) -> Result<String, String> {
    entry.file_name().into_string().map_err(|_| {
        format!(
            "error: non-UTF-8 path beneath '{}'\n",
            entry.path().display()
        )
    })
}

fn visible_entries(dir: &Path) -> Result<Vec<DirEntry>, String> {
    let entries = fs::read_dir(dir).map_err(|error| io_error("read directory", dir, error))?;
    let mut visible = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| io_error("read directory entry in", dir, error))?;
        let name = name(&entry)?;
        let file_type = entry
            .file_type()
            .map_err(|error| io_error("inspect", &entry.path(), error))?;
        if name.starts_with(".tmp-") && file_type.is_dir() {
            continue;
        }
        if name.starts_with('.') {
            return Err(format!(
                "error: unexpected dot-prefixed entry '{}'\n",
                entry.path().display()
            ));
        }
        visible.push(entry);
    }
    visible.sort_by_key(|entry| entry.file_name());
    Ok(visible)
}

fn major_name(name: &str) -> bool {
    name.strip_prefix('v').is_some_and(|number| {
        !number.is_empty()
            && !number.starts_with('0')
            && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn discover_majors(root: &Path) -> Result<Vec<String>, String> {
    let metadata = fs::metadata(root).map_err(|error| io_error("inspect tree", root, error))?;
    if !metadata.is_dir() {
        return Err(format!(
            "error: publish tree '{}' is not a directory\n",
            root.display()
        ));
    }
    let entries = fs::read_dir(root).map_err(|error| io_error("read tree", root, error))?;
    let mut majors = BTreeSet::new();
    for entry in entries {
        let entry = entry.map_err(|error| io_error("read tree entry in", root, error))?;
        let name = name(&entry)?;
        if entry
            .file_type()
            .map_err(|error| io_error("inspect", &entry.path(), error))?
            .is_dir()
            && major_name(&name)
        {
            majors.insert(name);
        }
    }
    if majors.is_empty() {
        return Err(format!(
            "error: publish tree '{}' contains no data-format majors\n",
            root.display()
        ));
    }
    Ok(majors.into_iter().collect())
}

fn parse_manifest(path: &Path) -> Result<Json, String> {
    let bytes = fs::read(path).map_err(|error| io_error("read manifest", path, error))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| format!("error: manifest '{}' is not UTF-8 JSON\n", path.display()))?;
    Parser::new(text)
        .parse()
        .map_err(|error| format!("error: invalid manifest '{}': {error}\n", path.display()))
}

fn listed_checksum<'a>(
    manifest: &'a Json,
    file: &str,
    path: &Path,
) -> Result<Option<&'a str>, String> {
    let Some(files) = manifest.get("files") else {
        return Ok(None);
    };
    let files = files.as_obj().ok_or_else(|| {
        format!(
            "error: manifest '{}' has a non-object 'files' field\n",
            path.display()
        )
    })?;
    let Some((_, entry)) = files.iter().find(|(name, _)| name == file) else {
        return Ok(None);
    };
    entry
        .get("sha256")
        .and_then(Json::as_str)
        .map(Some)
        .ok_or_else(|| {
            format!(
                "error: manifest '{}' has no sha256 for '{file}'\n",
                path.display()
            )
        })
}

fn pointer_snapshot(pointer: &Json, path: &Path) -> Result<String, String> {
    let relative = pointer
        .get("snapshot_path")
        .and_then(Json::as_str)
        .ok_or_else(|| {
            format!(
                "error: latest pointer '{}' has no snapshot_path\n",
                path.display()
            )
        })?;
    let id = relative
        .strip_prefix("snapshots/")
        .filter(|id| !id.is_empty() && !id.starts_with('.') && !id.contains('/'));
    id.map(str::to_owned).ok_or_else(|| {
        format!(
            "error: latest pointer '{}' has an invalid snapshot_path\n",
            path.display()
        )
    })
}

fn content_type(source: &str) -> Result<&'static str, String> {
    if source.ends_with(".json") {
        Ok("application/json")
    } else if source.ends_with(".parquet") {
        Ok("application/vnd.apache.parquet")
    } else {
        Err(format!(
            "error: unsupported content type for plan object '{source}'\n"
        ))
    }
}

fn plan_object(
    root: &Path,
    source: String,
    prefix: &str,
    manifests: &[(&Json, &Path)],
) -> Result<PlanObject, String> {
    let path = root.join(&source);
    let bytes = fs::read(&path).map_err(|error| io_error("read plan object", &path, error))?;
    let sha256 = hex_digest(&bytes);
    let file = Path::new(&source)
        .file_name()
        .and_then(|name| name.to_str())
        .expect("plan object file name");
    for (manifest, manifest_path) in manifests {
        if let Some(expected) = listed_checksum(manifest, file, manifest_path)? {
            if sha256 != expected {
                return Err(format!(
                    "error: sha256 mismatch for '{source}': manifest lists {expected}, actual {sha256}\n"
                ));
            }
        }
    }
    let key = if prefix.is_empty() {
        source.clone()
    } else {
        format!("{prefix}/{source}")
    };
    Ok(PlanObject {
        content_type: content_type(&source)?,
        source,
        key,
        sha256,
        bytes: bytes.len(),
    })
}

fn require_directory(entry: &DirEntry) -> Result<(), String> {
    if entry
        .file_type()
        .map_err(|error| io_error("inspect", &entry.path(), error))?
        .is_dir()
    {
        Ok(())
    } else {
        Err(format!(
            "error: expected directory '{}'\n",
            entry.path().display()
        ))
    }
}

fn snapshot_objects(
    root: &Path,
    major: &str,
    snapshots_dir: &Path,
    pointer: &Json,
    pointer_path: &Path,
    pointer_target: &str,
    prefix: &str,
) -> Result<Vec<PlanObject>, String> {
    let entries = visible_entries(snapshots_dir)?;
    if entries.is_empty() {
        return Err(format!(
            "error: snapshots directory '{}' is empty\n",
            snapshots_dir.display()
        ));
    }
    let mut objects = Vec::new();
    let mut found_pointer_target = false;
    for snapshot in entries {
        require_directory(&snapshot)?;
        let id = name(&snapshot)?;
        let snapshot_path = snapshot.path();
        let manifest_path = snapshot_path.join("manifest.json");
        let manifest = parse_manifest(&manifest_path)?;
        let is_pointer_target = id == pointer_target;
        found_pointer_target |= is_pointer_target;
        let mut expected = TABLES.to_vec();
        expected.push("manifest.json");
        if snapshot_path
            .join(crate::search_index::INDEX_FILE)
            .is_file()
        {
            expected.push(crate::search_index::INDEX_FILE);
        }
        expected.sort_unstable();
        let actual = visible_entries(&snapshot_path)?;
        for entry in &actual {
            if !entry
                .file_type()
                .map_err(|error| io_error("inspect", &entry.path(), error))?
                .is_file()
            {
                return Err(format!(
                    "error: expected regular file '{}'\n",
                    entry.path().display()
                ));
            }
        }
        let actual = actual.iter().map(name).collect::<Result<Vec<_>, _>>()?;
        let has_skipped = actual.iter().any(|file| file == SKIPPED_FILE);
        let lists_skipped = listed_checksum(&manifest, SKIPPED_FILE, &manifest_path)?.is_some();
        if has_skipped != lists_skipped {
            return Err(format!(
                "error: snapshot '{}' must list skipped.parquet in its manifest if and only if the file is present\n",
                snapshot_path.display()
            ));
        }
        if has_skipped {
            expected.push(SKIPPED_FILE);
            expected.sort_unstable();
        }
        if actual != expected {
            return Err(format!(
                "error: snapshot '{}' must contain exactly the three Parquet tables, optional skipped.parquet and search-index.parquet, and manifest.json\n",
                snapshot_path.display()
            ));
        }
        for file in expected {
            let source = format!("{major}/snapshots/{id}/{file}");
            let mut manifests = vec![(&manifest, manifest_path.as_path())];
            if is_pointer_target {
                manifests.push((pointer, pointer_path));
            }
            objects.push(plan_object(root, source, prefix, &manifests)?);
        }
    }
    if !found_pointer_target {
        return Err(format!(
            "error: latest pointer '{}' names a missing snapshot\n",
            pointer_path.display()
        ));
    }
    Ok(objects)
}

fn major_objects(
    root: &Path,
    major: &str,
    prefix: &str,
) -> Result<(Vec<PlanObject>, PlanObject), String> {
    let major_dir = root.join(major);
    let mut snapshots_dir = None;
    let mut latest_dir = None;
    for entry in visible_entries(&major_dir)? {
        match name(&entry)?.as_str() {
            "snapshots" => {
                require_directory(&entry)?;
                snapshots_dir = Some(entry.path());
            }
            "latest" => {
                require_directory(&entry)?;
                latest_dir = Some(entry.path());
            }
            _ => {
                return Err(format!(
                    "error: unexpected entry beneath major '{}'\n",
                    entry.path().display()
                ));
            }
        }
    }
    let snapshots_dir = snapshots_dir
        .ok_or_else(|| format!("error: major '{major}' has no snapshots directory\n"))?;
    let latest_dir =
        latest_dir.ok_or_else(|| format!("error: major '{major}' has no latest directory\n"))?;
    let latest = visible_entries(&latest_dir)?;
    if latest.len() != 1 || name(&latest[0])? != "manifest.json" {
        return Err(format!(
            "error: latest directory '{}' must contain only manifest.json\n",
            latest_dir.display()
        ));
    }
    if !latest[0]
        .file_type()
        .map_err(|error| io_error("inspect", &latest[0].path(), error))?
        .is_file()
    {
        return Err(format!(
            "error: latest pointer '{}' is not a regular file\n",
            latest[0].path().display()
        ));
    }
    let pointer_path = latest_dir.join("manifest.json");
    let pointer = parse_manifest(&pointer_path)?;
    let pointer_target = pointer_snapshot(&pointer, &pointer_path)?;
    let snapshots = snapshot_objects(
        root,
        major,
        &snapshots_dir,
        &pointer,
        &pointer_path,
        &pointer_target,
        prefix,
    )?;
    let latest = plan_object(root, format!("{major}/latest/manifest.json"), prefix, &[])?;
    Ok((snapshots, latest))
}

fn build_plan(options: &Options) -> Result<String, String> {
    let root = PathBuf::from(&options.tree);
    let majors = discover_majors(&root)?;
    let active = majors
        .iter()
        .filter(|major| !options.frozen.contains(&major[1..]))
        .collect::<Vec<_>>();
    if active.is_empty() {
        return Err(
            "error: every discovered major is frozen; the plan would be empty\n".to_owned(),
        );
    }
    let mut snapshots = Vec::new();
    let mut latest = Vec::new();
    for major in active {
        let (mut major_snapshots, pointer) = major_objects(&root, major, &options.prefix)?;
        snapshots.append(&mut major_snapshots);
        latest.push(pointer);
    }
    snapshots.sort_by(|left, right| left.key.cmp(&right.key));
    latest.sort_by(|left, right| left.key.cmp(&right.key));
    let objects = snapshots
        .iter()
        .chain(&latest)
        .map(|object| {
            obj(vec![
                ("source", string_value(&object.source)),
                ("key", string_value(&object.key)),
                ("content_type", string_value(object.content_type)),
                ("sha256", string_value(&object.sha256)),
                ("bytes", Json::Num(object.bytes.to_string())),
            ])
        })
        .collect::<Vec<_>>();
    if objects.is_empty() {
        return Err("error: upload plan would contain no objects\n".to_owned());
    }
    let plan = obj(vec![
        ("format", string_value("priora-upload-plan")),
        ("key_prefix", string_value(&options.prefix)),
        (
            "frozen_majors",
            Json::Arr(
                options
                    .frozen
                    .iter()
                    .map(|major| string_value(major))
                    .collect(),
            ),
        ),
        ("objects", Json::Arr(objects)),
    ]);
    Ok(serialize_snapshot(&plan))
}

pub(crate) fn publish_upload_plan(args: &[String]) -> Result<String, String> {
    let options = parse_options(args)?;
    build_plan(&options)
}
