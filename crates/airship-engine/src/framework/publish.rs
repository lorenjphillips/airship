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
    pub input: Value,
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
    let mut visited = 0usize;
    while let Some(directory) = pending.pop() {
        visited = visited.saturating_add(1);
        if visited > 4096 || pending.len() > 4096 {
            return Err(Failure::invalid(
                "framework directory count exceeds size limit",
            ));
        }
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
    let builtin_root = loader.home.join("lib/frameworks");
    let builtin_root = builtin_root.canonicalize().unwrap_or(builtin_root);
    framework
        .chain
        .iter()
        .map(|origin| {
            let name = origin.identity.split('@').next().unwrap_or("").to_owned();
            let builtin = origin.directory.starts_with(&builtin_root);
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
            if key == "dir" && pointer.starts_with("/skills/") && value.is_string() {
                let entry = framework
                    .entry_point(&child)?
                    .ok_or_else(|| Failure::invalid("skill directory is missing"))?;
                let destination = if framework.chain.len() == 1 {
                    entry
                        .path
                        .strip_prefix(&entry.directory)
                        .ok()
                        .and_then(Path::to_str)
                        .filter(|path| relative(Path::new(path)))
                        .map(String::from)
                        .ok_or_else(|| Failure::invalid("skill directory escapes framework"))?
                } else {
                    format!("assets/{}", crate::operations::hash(child.as_bytes()))
                };
                let assets = if entry.path.is_dir() {
                    tree(&entry.path)?
                } else {
                    framework
                        .assets
                        .iter()
                        .filter_map(|(path, bytes)| {
                            path.strip_prefix(&entry.path)
                                .ok()
                                .and_then(|path| path.to_str())
                                .map(|path| {
                                    (
                                        path.to_owned(),
                                        File {
                                            bytes: bytes.clone(),
                                            executable: false,
                                        },
                                    )
                                })
                        })
                        .collect()
                };
                if assets.is_empty() {
                    return Err(Failure::invalid("skill directory is missing"));
                }
                for (name, file) in assets {
                    files.insert(format!("{destination}/{name}"), file);
                }
                *value = json!(destination);
                continue;
            }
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
                        let prefix = if framework.chain.len() == 1 {
                            parent
                                .strip_prefix(&entry.directory)
                                .ok()
                                .and_then(Path::to_str)
                                .map(String::from)
                                .ok_or_else(|| {
                                    Failure::invalid("framework asset escapes declaring directory")
                                })?
                        } else {
                            let namespace = format!(
                                "assets/{}",
                                crate::operations::hash(parent.as_os_str().as_encoded_bytes())
                            );
                            if parent.file_name().is_some_and(|name| name == "bin") {
                                format!("{namespace}/bin")
                            } else {
                                namespace
                            }
                        };
                        let basename = entry
                            .path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .ok_or_else(|| Failure::invalid("framework asset has no filename"))?;
                        destination = if prefix.is_empty() {
                            basename.to_owned()
                        } else {
                            format!("{prefix}/{basename}")
                        };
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
                    .filter(|(parent, _)| *parent == "bin" || parent.ends_with("/bin"))
                    .map(|(parent, _)| format!("{parent}/"))
            })
            .collect();
        files.retain(|path, _| {
            used.contains(path)
                || prefixes.iter().any(|prefix| path.starts_with(prefix))
                || Path::new(path)
                    .ancestors()
                    .skip(1)
                    .filter(|parent| parent.components().count() >= 2)
                    .filter_map(Path::to_str)
                    .any(|parent| used.contains(&format!("\"{parent}\"")))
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
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| super::validate::name(name))
        .ok_or_else(|| Failure::invalid("ejection destination must have a valid framework name"))?;
    document["name"] = json!(name);
    document["ejected_from"] = json!(framework.identity);
    for (key, value) in &framework.values {
        document["settings"][key]["default"] = value.clone();
    }
    files.insert(
        "README.md".into(),
        File {
            bytes: format!("# {name}\n").into_bytes(),
            executable: false,
        },
    );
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
                fs::DirBuilder::new().mode(0o700).create(&current)?;
                if let Some(parent) = current.parent() {
                    fs::File::open(parent)?.sync_all()?;
                }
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
    for ancestor in directory.path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(Failure::invalid(
                    "framework publication cannot traverse symlinks",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(Failure::invalid(error.to_string())),
        }
    }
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
        if !relative(Path::new(name))
            || Path::new(name).components().collect::<PathBuf>().to_str() != Some(name.as_str())
            || Path::new(name)
                .ancestors()
                .skip(1)
                .filter_map(Path::to_str)
                .any(|parent| directory.files.contains_key(parent))
        {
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
            if fs::symlink_metadata(&destination).is_ok() {
                let metadata = fs::symlink_metadata(&destination)?;
                if !metadata.is_file()
                    || metadata.nlink() != 1
                    || metadata.uid() != fs::metadata(paths.home())?.uid()
                {
                    return Err(storage::Error::Refused);
                }
            }
            let mut output = fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
                .mode(if file.executable { 0o700 } else { 0o600 })
                .open(&destination)?;
            output.set_permissions(fs::Permissions::from_mode(if file.executable {
                0o700
            } else {
                0o600
            }))?;
            output.write_all(&file.bytes)?;
            output.sync_all()?;
            fs::File::open(
                destination
                    .parent()
                    .ok_or(storage::Error::InvalidRequest("framework path"))?,
            )?
            .sync_all()?;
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
    fn walk(value: &Value, pointer: &str, files: &BTreeMap<String, File>) -> Result<(), Failure> {
        if let Some(object) = value.as_object() {
            for (key, value) in object {
                if key == "dir"
                    && pointer.starts_with("/skills/")
                    && let Some(path) = value.as_str()
                    && !files
                        .keys()
                        .any(|name| name.starts_with(&format!("{path}/")))
                {
                    return Err(Failure::invalid("published skill directory is missing"));
                }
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
                walk(value, &format!("{pointer}/{key}"), files)?;
            }
        } else if let Some(rows) = value.as_array() {
            for (index, value) in rows.iter().enumerate() {
                walk(value, &format!("{pointer}/{index}"), files)?;
            }
        }
        Ok(())
    }
    walk(&document, "", &directory.files)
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
        let root = root.canonicalize()?;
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
            fs::create_dir(root.join("frameworks"))?;
            fs::create_dir(root.join("frameworks/.framework-synthetic-operation-0"))?;
            fs::write(
                root.join("frameworks/.framework-synthetic-operation-0/framework.json"),
                b"{",
            )?;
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
        let root = root.canonicalize()?;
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sync {
    pub active: String,
    pub entries: Vec<ChainEntry>,
}
fn cache_path(entry: &ChainEntry) -> Result<PathBuf, Failure> {
    if !super::validate::name(&entry.name) {
        return Err(Failure::invalid("invalid synchronized framework name"));
    }
    let digest = crate::operations::hash(
        &serde_json::to_vec(&entry.files).map_err(|e| Failure::invalid(e.to_string()))?,
    );
    Ok(PathBuf::from("frameworks/.synced").join(format!("{}@{digest}", entry.name)))
}
pub fn sync_directories(home: &Path, sync: &Sync) -> Result<Vec<Directory>, Failure> {
    if sync.entries.is_empty() || sync.entries.len() > 4 {
        return Err(Failure::invalid("invalid synchronized framework chain"));
    }
    let mut directories = Vec::new();
    let mut total = 0usize;
    let mut names = std::collections::BTreeSet::new();
    for entry in &sync.entries {
        if !names.insert(&entry.name) {
            return Err(Failure::invalid("duplicate synchronized framework"));
        }
        let directory = Directory {
            path: home.join(cache_path(entry)?),
            files: entry.files.clone(),
        };
        validate_directory(&directory)?;
        let manifest: Value = serde_json::from_slice(
            &entry
                .files
                .get("framework.json")
                .ok_or_else(|| Failure::invalid("synchronized manifest missing"))?
                .bytes,
        )
        .map_err(|e| Failure::invalid(e.to_string()))?;
        if manifest["name"] != entry.name {
            return Err(Failure::invalid("synchronized framework name mismatch"));
        }
        total = total.saturating_add(
            entry
                .files
                .values()
                .map(|file| file.bytes.len())
                .sum::<usize>(),
        );
        if total > 512 * 1024 {
            return Err(Failure::invalid("synchronized chain exceeds size limit"));
        }
        directories.push(directory);
        if entry.builtin {
            let builtin = Directory {
                path: home.join("lib/frameworks").join(&entry.name),
                files: entry.files.clone(),
            };
            validate_directory(&builtin)?;
            directories.push(builtin);
        }
    }
    Ok(directories)
}
pub fn publish_sync(
    paths: &Paths,
    owner: &OwnerLock,
    operation: &str,
    sync: &Sync,
) -> storage::Result<()> {
    let directories = sync_directories(paths.home(), sync)
        .map_err(|_| storage::Error::InvalidRequest("framework sync"))?;
    publish(paths, owner, operation, &directories)?;
    let index_path = "frameworks/.synced/index.json";
    let source = crate::config::write::source(&paths.home().join(index_path))?;
    let before = crate::config::write::source_hash(&source);
    let mut index: BTreeMap<String, PathBuf> = source
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()?
        .unwrap_or_default();
    for entry in &sync.entries {
        let target = if entry.builtin {
            PathBuf::from("lib/frameworks").join(&entry.name)
        } else {
            cache_path(entry).map_err(|_| storage::Error::InvalidRequest("framework sync"))?
        };
        index.insert(entry.name.clone(), target.clone());
        index.insert(entry.source.clone(), target.clone());
        if sync
            .entries
            .last()
            .is_some_and(|last| last.name == entry.name)
        {
            index.insert(sync.active.clone(), target);
        }
    }
    crate::config::write::publish_file(
        paths,
        owner,
        index_path,
        operation,
        &before,
        &serde_json::to_string(&index)?,
    )
}
pub(super) fn synchronized(home: &Path, name: &str) -> Result<Option<PathBuf>, Failure> {
    if home.join("config.json").exists() || !home.join("host.json").exists() {
        return Ok(None);
    }
    let bytes = match crate::config::write::source(&home.join("frameworks/.synced/index.json"))
        .map_err(|e| Failure::invalid(e.to_string()))?
    {
        Some(bytes) => bytes,
        None => return Ok(None),
    };
    let index: BTreeMap<String, PathBuf> =
        serde_json::from_slice(&bytes).map_err(|e| Failure::invalid(e.to_string()))?;
    let Some(path) = index.get(name) else {
        return Ok(None);
    };
    if path.components().any(|part| part == Component::ParentDir)
        || !path.is_absolute()
            && (!relative(path)
                || !(path.starts_with("frameworks/.synced") || path.starts_with("lib/frameworks")))
    {
        return Err(Failure::invalid("invalid synchronized framework index"));
    }
    let home = home
        .canonicalize()
        .map_err(|failure| Failure::invalid(failure.to_string()))?;
    let target = home.join(path).canonicalize().map_err(|failure| {
        Failure::new(
            "framework_missing",
            format!("synchronized framework '{name}' is missing: {failure}"),
        )
    })?;
    let relative = target
        .strip_prefix(&home)
        .map_err(|_| Failure::invalid("invalid synchronized framework index"))?;
    if !(relative.starts_with("frameworks/.synced") || relative.starts_with("lib/frameworks")) {
        return Err(Failure::invalid("invalid synchronized framework index"));
    }
    Ok(Some(target))
}

#[cfg(test)]
mod sync_tests {
    use super::*;
    #[test]
    fn synchronized_index_confines_canonical_and_relative_targets()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-framework-index-{}",
            crate::operations::random_hex(16)?
        ));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let home = root.join("home");
            let target = home.join("frameworks/.synced/fixture");
            fs::create_dir_all(&target)?;
            fs::write(home.join("host.json"), b"{}")?;
            let alias = root.join("alias");
            std::os::unix::fs::symlink(&home, &alias)?;
            let index = home.join("frameworks/.synced/index.json");
            for path in [
                PathBuf::from("frameworks/.synced/fixture"),
                target.canonicalize()?,
                alias.join("frameworks/.synced/fixture"),
            ] {
                fs::write(&index, serde_json::to_vec(&json!({"fixture":path}))?)?;
                assert_eq!(
                    synchronized(&alias, "fixture")?
                        .ok_or("missing target")?
                        .canonicalize()?,
                    target.canonicalize()?
                );
            }
            let outside = root.join("outside");
            fs::create_dir(&outside)?;
            std::os::unix::fs::symlink(&outside, home.join("frameworks/.synced/escape"))?;
            for path in [
                outside,
                home.join("frameworks/.synced/escape"),
                PathBuf::from("frameworks/.synced/escape"),
                PathBuf::from("frameworks/.synced/../escape"),
                PathBuf::from("units/fixture"),
            ] {
                fs::write(&index, serde_json::to_vec(&json!({"fixture":path}))?)?;
                assert_eq!(
                    synchronized(&alias, "fixture")
                        .err()
                        .ok_or("unconfined index accepted")?
                        .code,
                    "framework_invalid"
                );
            }
            fs::write(
                &index,
                serde_json::to_vec(&json!({"fixture":"frameworks/.synced/missing"}))?,
            )?;
            assert_eq!(
                synchronized(&alias, "fixture")
                    .err()
                    .ok_or("missing target accepted")?
                    .code,
                "framework_missing"
            );
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
    #[test]
    fn synchronized_chain_retains_inherited_assets_and_source_aliases()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-framework-chain-{}",
            crate::operations::random_hex(16)?
        ));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let paths = Paths::resolve(&root, fs::metadata(&root)?.uid())?;
            let owner = paths.acquire_owner()?;
            fs::write(root.join("host.json"), b"{}")?;
            let parent = json!({"api":1,"name":"base","version":"1.0.0","summary":"Synthetic parent","requires_core":">=1.0,<2","brief":{"sections":[{"id":"rules","file":"rules.md","for":["agent"]}]}});
            let child = json!({"api":1,"name":"child","version":"1.0.0","summary":"Synthetic child","requires_core":">=1.0,<2","extends":"/synthetic/base"});
            let sync = Sync {
                active: "/synthetic/child".into(),
                entries: vec![
                    ChainEntry {
                        name: "base".into(),
                        source: "/synthetic/base".into(),
                        builtin: false,
                        files: BTreeMap::from([
                            (
                                "framework.json".into(),
                                File {
                                    bytes: serde_json::to_vec(&parent)?,
                                    executable: false,
                                },
                            ),
                            (
                                "rules.md".into(),
                                File {
                                    bytes: b"Hello {{unit.name}}".to_vec(),
                                    executable: false,
                                },
                            ),
                        ]),
                    },
                    ChainEntry {
                        name: "child".into(),
                        source: "/synthetic/child".into(),
                        builtin: false,
                        files: BTreeMap::from([(
                            "framework.json".into(),
                            File {
                                bytes: serde_json::to_vec(&child)?,
                                executable: false,
                            },
                        )]),
                    },
                ],
            };
            publish_sync(&paths, &owner, "synthetic-sync", &sync)?;
            let framework = Loader::new(paths.home()).load(&sync.active, &Value::Null)?;
            let identity = framework.identity.clone();
            assert_eq!(
                framework
                    .read_text("/brief/sections/0/file")?
                    .ok_or("asset")?,
                "Hello {{unit.name}}"
            );
            publish_sync(&paths, &owner, "synthetic-sync", &sync)?;
            assert_eq!(
                Loader::new(paths.home())
                    .load("child", &Value::Null)?
                    .identity,
                identity
            );
            assert_eq!(framework.chain.len(), 2);
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
}
