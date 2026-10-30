use super::{Failure, Framework, Loader, commands};
use crate::{
    paths::{OwnerLock, Paths},
    storage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct File {
    pub bytes: Vec<u8>,
    pub executable: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Directory {
    pub path: PathBuf,
    pub files: BTreeMap<String, File>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChainEntry {
    pub name: String,
    pub source: String,
    pub builtin: bool,
    pub files: BTreeMap<String, File>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Publication {
    pub command: String,
    pub directories: Vec<Directory>,
    pub chain: Vec<ChainEntry>,
    pub select: Option<String>,
    pub host: Option<String>,
    pub result: Value,
}

fn relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}
fn regular(path: &Path) -> Result<File, Failure> {
    let metadata = fs::symlink_metadata(path).map_err(|e| Failure::invalid(e.to_string()))?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() > 1024 * 1024 {
        return Err(Failure::invalid(
            "framework asset must be a bounded regular file",
        ));
    }
    let opened = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| Failure::invalid(e.to_string()))?;
    let actual = opened
        .metadata()
        .map_err(|e| Failure::invalid(e.to_string()))?;
    if actual.dev() != metadata.dev() || actual.ino() != metadata.ino() {
        return Err(Failure::invalid("framework asset changed during reading"));
    }
    let mut bytes = Vec::new();
    opened
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Failure::invalid(e.to_string()))?;
    if bytes.len() > 1024 * 1024 {
        return Err(Failure::invalid("framework asset exceeds size limit"));
    }
    Ok(File {
        bytes,
        executable: metadata.permissions().mode() & 0o111 != 0,
    })
}
fn tree(root: &Path) -> Result<BTreeMap<String, File>, Failure> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    let mut total = 0usize;
    while let Some(directory) = pending.pop() {
        if fs::symlink_metadata(&directory)
            .map_err(|e| Failure::invalid(e.to_string()))?
            .file_type()
            .is_symlink()
        {
            return Err(Failure::invalid(
                "framework directories must not be symlinks",
            ));
        }
        for entry in fs::read_dir(&directory).map_err(|e| Failure::invalid(e.to_string()))? {
            let path = entry.map_err(|e| Failure::invalid(e.to_string()))?.path();
            let metadata =
                fs::symlink_metadata(&path).map_err(|e| Failure::invalid(e.to_string()))?;
            if metadata.is_dir() {
                pending.push(path);
                continue;
            }
            let file = regular(&path)?;
            total = total.saturating_add(file.bytes.len());
            if total > 512 * 1024 || files.len() >= 1024 {
                return Err(Failure::invalid("framework publication exceeds size limit"));
            }
            let name = path
                .strip_prefix(root)
                .map_err(|e| Failure::invalid(e.to_string()))?
                .to_str()
                .ok_or_else(|| Failure::invalid("framework paths must be UTF-8"))?
                .to_owned();
            files.insert(name, file);
        }
    }
    Ok(files)
}
pub fn chain(loader: &Loader<'_>, framework: &Framework) -> Result<Vec<ChainEntry>, Failure> {
    framework
        .chain
        .iter()
        .map(|origin| {
            let name = origin.identity.split('@').next().unwrap_or("").to_owned();
            let builtin = origin
                .directory
                .starts_with(loader.home.join("lib/frameworks"));
            let files = if origin.directory.is_dir() {
                tree(&origin.directory)?
            } else {
                loader
                    .bundled
                    .iter()
                    .filter_map(|(path, bytes)| {
                        path.strip_prefix(&format!("{name}/")).map(|path| {
                            (
                                path.to_owned(),
                                File {
                                    bytes: bytes.to_vec(),
                                    executable: false,
                                },
                            )
                        })
                    })
                    .collect()
            };
            Ok(ChainEntry {
                name,
                source: origin.directory.display().to_string(),
                builtin,
                files,
            })
        })
        .collect()
}
fn clean(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| !key.starts_with('$'))
                .map(|(key, value)| (key.clone(), clean(value)))
                .collect(),
        ),
        Value::Array(rows) => Value::Array(rows.iter().map(clean).collect()),
        _ => value.clone(),
    }
}
fn copy_entries(
    framework: &Framework,
    document: &mut Value,
    pointer: &str,
    files: &mut BTreeMap<String, File>,
) -> Result<(), Failure> {
    if let Some(object) = document.as_object_mut() {
        for (key, value) in object {
            let child = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
            if matches!(
                key.as_str(),
                "exec"
                    | "run"
                    | "resolve"
                    | "file"
                    | "prompt"
                    | "kickoff"
                    | "request"
                    | "resume"
                    | "resume_note"
            ) && (value.is_string() || value.get("builtin").is_some())
            {
                if let Some(entry) = framework.entry_point(&child)? {
                    let mut destination =
                        format!("assets/{}", crate::operations::hash(child.as_bytes()));
                    if let Some(mode) = entry.builtin {
                        if !mode
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                        {
                            return Err(Failure::invalid("invalid native framework mode"));
                        }
                        files.insert(destination.clone(), File { bytes: format!("#!/bin/sh\nexec \"${{AIRSHIP_BIN:?}}\" --framework-builtin '{mode}' \"$@\"\n").into_bytes(), executable: true });
                    } else {
                        let parent = entry
                            .path
                            .parent()
                            .ok_or_else(|| Failure::invalid("framework asset has no parent"))?;
                        let prefix = format!(
                            "assets/{}",
                            crate::operations::hash(parent.as_os_str().as_encoded_bytes())
                        );
                        let basename = entry
                            .path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .ok_or_else(|| Failure::invalid("framework asset has no filename"))?;
                        destination = format!("{prefix}/{basename}");
                        let bytes = framework
                            .repo_assets
                            .get(&entry.path)
                            .or_else(|| framework.assets.get(&entry.path))
                            .cloned();
                        let file = if entry.directory.is_dir() {
                            regular(&entry.path)?
                        } else {
                            File {
                                bytes: bytes.ok_or_else(|| {
                                    Failure::invalid("framework asset is missing")
                                })?,
                                executable: false,
                            }
                        };
                        files.insert(destination.clone(), file);
                        if let Some(parent) = entry
                            .path
                            .parent()
                            .filter(|parent| parent.file_name().is_some_and(|name| name == "bin"))
                        {
                            if parent.is_dir() {
                                for (name, file) in tree(parent)? {
                                    files.entry(format!("{prefix}/{name}")).or_insert(file);
                                }
                            }
                        }
                    }
                    *value = json!(destination);
                    continue;
                }
            }
            copy_entries(framework, value, &child, files)?;
        }
    } else if let Some(rows) = document.as_array_mut() {
        for (index, value) in rows.iter_mut().enumerate() {
            copy_entries(framework, value, &format!("{pointer}/{index}"), files)?;
        }
    }
    Ok(())
}
pub fn scaffold(
    loader: &Loader<'_>,
    parent: &Framework,
    name: &str,
    extends: &str,
    blocks: &[String],
) -> Result<Directory, Failure> {
    if matches!(name, "default" | "none") {
        return Err(Failure::new("reserved_name", "reserved framework name"));
    }
    if !super::validate::name(name) {
        return Err(Failure::invalid("invalid framework name"));
    }
    let mut document = json!({"api":1,"name":name,"version":"0.1.0","summary":"Custom framework","requires_core":">=1.0,<2"});
    if extends != "none" {
        document["extends"] = json!(extends);
    }
    let mut files = BTreeMap::new();
    if !blocks.is_empty() {
        let mut full = parent.document.clone();
        copy_entries(parent, &mut full, "", &mut files)?;
        for block in blocks {
            let mut value =
                commands::block(&full, block).map_err(|e| Failure::invalid(e.message))?;
            if !block.contains('.') {
                value = json!({block:value});
            }
            crate::config::document::merge(&mut document, &clean(&value));
        }
        let used = document.to_string();
        let prefixes: Vec<String> = files
            .keys()
            .filter(|path| used.contains(path.as_str()))
            .filter_map(|path| {
                path.rsplit_once('/')
                    .map(|(parent, _)| format!("{parent}/"))
            })
            .collect();
        files.retain(|path, _| {
            used.contains(path) || prefixes.iter().any(|prefix| path.starts_with(prefix))
        });
    }
    files.insert(
        "framework.json".into(),
        File {
            bytes: serde_json::to_vec_pretty(&document)
                .map_err(|e| Failure::invalid(e.to_string()))?,
            executable: false,
        },
    );
    files.insert(
        "README.md".into(),
        File {
            bytes: format!("# {name}\n\nCustomize framework.json and the copied assets.\n")
                .into_bytes(),
            executable: false,
        },
    );
    Ok(Directory {
        path: loader.home.join("frameworks").join(name),
        files,
    })
}
pub fn eject(framework: &Framework, path: PathBuf) -> Result<Directory, Failure> {
    let mut document = framework.document.clone();
    let mut files = BTreeMap::new();
    copy_entries(framework, &mut document, "", &mut files)?;
    document = clean(&document);
    if let Some(object) = document.as_object_mut() {
        object.remove("extends");
    }
    document["ejected_from"] = json!(framework.identity);
    files.insert(
        "framework.json".into(),
        File {
            bytes: serde_json::to_vec_pretty(&document)
                .map_err(|e| Failure::invalid(e.to_string()))?,
            executable: false,
        },
    );
    Ok(Directory { path, files })
}
fn safe_directories(path: &Path) -> storage::Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(storage::Error::InvalidRequest("framework path"));
    }
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => return Err(storage::Error::InvalidRequest("framework directory")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::DirBuilder::new().mode(0o700).create(&current)?
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn matches(directory: &Directory) -> storage::Result<bool> {
    let actual =
        tree(&directory.path).map_err(|_| storage::Error::InvalidRequest("framework directory"))?;
    Ok(actual.len() == directory.files.len()
        && directory.files.iter().all(|(name, file)| {
            actual.get(name).is_some_and(|actual| {
                actual.bytes == file.bytes && actual.executable == file.executable
            })
        }))
}
pub fn validate_directory(directory: &Directory) -> Result<(), Failure> {
    if !directory.path.is_absolute()
        || directory
            .path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
        || directory.files.len() > 1024
        || !directory.files.contains_key("framework.json")
    {
        return Err(Failure::invalid("invalid framework publication directory"));
    }
    let mut total = 0usize;
    for (name, file) in &directory.files {
        if !relative(Path::new(name)) {
            return Err(Failure::invalid("framework asset escapes directory"));
        }
        total = total.saturating_add(file.bytes.len());
    }
    if total > 512 * 1024 {
        return Err(Failure::invalid("framework publication exceeds size limit"));
    }
    if directory.path.exists()
        && !matches(directory).map_err(|e| Failure::invalid(e.to_string()))?
    {
        return Err(Failure::new(
            "already_exists",
            "framework destination already exists",
        ));
    }
    Ok(())
}
pub fn publish(
    paths: &Paths,
    owner: &OwnerLock,
    operation: &str,
    directories: &[Directory],
) -> storage::Result<()> {
    owner.validate()?;
    for (index, directory) in directories.iter().enumerate() {
        validate_directory(directory)
            .map_err(|_| storage::Error::InvalidRequest("framework publication"))?;
        if directory.path.exists() {
            continue;
        }
        let parent = directory
            .path
            .parent()
            .ok_or(storage::Error::InvalidRequest("framework path"))?;
        safe_directories(parent)?;
        let stage = parent.join(format!(".framework-{operation}-{index}"));
        safe_directories(&stage)?;
        if fs::metadata(&stage)?.uid() != fs::metadata(paths.home())?.uid() {
            return Err(storage::Error::Refused);
        }
        for (name, file) in &directory.files {
            let destination = stage.join(name);
            safe_directories(
                destination
                    .parent()
                    .ok_or(storage::Error::InvalidRequest("framework path"))?,
            )?;
            match fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(if file.executable { 0o700 } else { 0o600 })
                .open(&destination)
            {
                Ok(mut output) => {
                    output.write_all(&file.bytes)?;
                    output.sync_all()?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let existing = regular(&destination)
                        .map_err(|_| storage::Error::InvalidRequest("framework stage"))?;
                    if existing.bytes != file.bytes || existing.executable != file.executable {
                        return Err(storage::Error::RevisionChanged);
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        if !matches(&Directory {
            path: stage.clone(),
            files: directory.files.clone(),
        })? {
            return Err(storage::Error::RevisionChanged);
        }
        fs::File::open(&stage)?.sync_all()?;
        owner.validate()?;
        if directory.path.exists() {
            return Err(storage::Error::RevisionChanged);
        }
        fs::rename(&stage, &directory.path)?;
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

pub fn validate_manifest(directory: &Directory) -> Result<(), Failure> {
    validate_directory(directory)?;
    let file = directory
        .files
        .get("framework.json")
        .ok_or_else(|| Failure::invalid("framework manifest is missing"))?;
    let document: Value =
        serde_json::from_slice(&file.bytes).map_err(|e| Failure::invalid(e.to_string()))?;
    super::validate::manifest(&document, airship_protocol::VERSION, false, &mut Vec::new())?;
    fn walk(value: &Value, files: &BTreeMap<String, File>) -> Result<(), Failure> {
        if let Some(object) = value.as_object() {
            for (key, value) in object {
                if matches!(
                    key.as_str(),
                    "exec"
                        | "run"
                        | "resolve"
                        | "file"
                        | "prompt"
                        | "kickoff"
                        | "request"
                        | "resume"
                        | "resume_note"
                ) && let Some(path) = value.as_str()
                {
                    let file = files.get(path).ok_or_else(|| {
                        Failure::invalid("published framework references a missing asset")
                    })?;
                    if matches!(key.as_str(), "exec" | "run" | "resolve")
                        && !path.ends_with(".py")
                        && (!file.executable || !file.bytes.starts_with(b"#!"))
                    {
                        return Err(Failure::invalid(
                            "published executable needs a shebang and executable mode",
                        ));
                    }
                }
                walk(value, files)?;
            }
        } else if let Some(rows) = value.as_array() {
            for value in rows {
                walk(value, files)?;
            }
        }
        Ok(())
    }
    walk(&document, &directory.files)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publication_rejects_escape_and_conflicting_destination()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-framework-publication-{}",
            crate::operations::random_hex(16)?
        ));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let paths = Paths::resolve(&root, fs::metadata(&root)?.uid())?;
            let owner = paths.acquire_owner()?;
            let mut directory = Directory {
                path: root.join("frameworks/sample"),
                files: BTreeMap::from([(
                    "framework.json".into(),
                    File {
                        bytes: b"{}".to_vec(),
                        executable: false,
                    },
                )]),
            };
            publish(&paths, &owner, "synthetic-operation", &[directory.clone()])?;
            publish(&paths, &owner, "synthetic-operation", &[directory.clone()])?;
            directory.files.insert(
                "../escape".into(),
                File {
                    bytes: vec![],
                    executable: false,
                },
            );
            assert!(validate_directory(&directory).is_err());
            directory.files.remove("../escape");
            directory
                .files
                .get_mut("framework.json")
                .ok_or("manifest")?
                .bytes = b"changed".to_vec();
            assert!(validate_directory(&directory).is_err());
            assert!(!root.join("frameworks/escape").exists());
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
    #[test]
    fn publication_refuses_symlink_parent() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-framework-symlink-{}",
            crate::operations::random_hex(16)?
        ));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let paths = Paths::resolve(&root, fs::metadata(&root)?.uid())?;
            let owner = paths.acquire_owner()?;
            fs::create_dir(root.join("other"))?;
            std::os::unix::fs::symlink(root.join("other"), root.join("link"))?;
            let directory = Directory {
                path: root.join("link/sample"),
                files: BTreeMap::from([(
                    "framework.json".into(),
                    File {
                        bytes: b"{}".to_vec(),
                        executable: false,
                    },
                )]),
            };
            assert!(publish(&paths, &owner, "synthetic-operation", &[directory]).is_err());
            assert!(!root.join("other/sample").exists());
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
}
