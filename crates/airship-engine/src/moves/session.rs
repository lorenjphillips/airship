use crate::runtimes::AdapterError;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::Duration,
};

type Result<T> = std::result::Result<T, AdapterError>;

pub(crate) fn error(value: impl std::fmt::Display) -> AdapterError {
    AdapterError {
        code: "invalid_value".into(),
        message: value.to_string(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionRef {
    pub id: Option<String>,
    pub config: PathBuf,
    pub files: Vec<PathBuf>,
    pub locks: Vec<PathBuf>,
    pub live_records: Option<PathBuf>,
    pub bytes: u64,
    pub warnings: Vec<String>,
    pub runtime_version: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionFile {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionBlob {
    pub runtime: String,
    pub id: Option<String>,
    pub files: Vec<SessionFile>,
    pub index_line: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CarryStrategy {
    Resume,
    Handoff,
    Fresh,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Carry {
    pub strategy: CarryStrategy,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    bytes: u64,
    seconds: i64,
    nanos: i64,
}

fn stamp(path: &Path) -> Result<Stamp> {
    let metadata = fs::symlink_metadata(path).map_err(error)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(error("session file is not regular"));
    }
    Ok(Stamp {
        device: metadata.dev(),
        inode: metadata.ino(),
        bytes: metadata.len(),
        seconds: metadata.mtime(),
        nanos: metadata.mtime_nsec(),
    })
}

pub(crate) fn relative(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(error("session path must be relative and contained"));
    }
    Ok(())
}

fn root_directory(root: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(root).map_err(error)?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || root.canonicalize().map_err(error)? != root
    {
        return Err(error("session root must be a canonical directory"));
    }
    Ok(())
}

pub fn directory(root: &Path, relative_path: &Path) -> Result<PathBuf> {
    root_directory(root)?;
    relative(relative_path)?;
    let mut current = root.to_path_buf();
    for part in relative_path.components() {
        current.push(part);
        match fs::DirBuilder::new().mode(0o700).create(&current) {
            Ok(()) => {}
            Err(value) if value.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(value) => return Err(error(value)),
        }
        let metadata = fs::symlink_metadata(&current).map_err(error)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(error("session directory changed type"));
        }
    }
    Ok(current)
}

pub fn read(root: &Path, path: &Path) -> Result<Vec<u8>> {
    root_directory(root)?;
    relative(path)?;
    let path = root.join(path);
    if path.canonicalize().map_err(error)? != path {
        return Err(error("session path follows a symlink"));
    }
    let before = stamp(&path)?;
    if before.bytes > 100 * 1024 * 1024 {
        return Err(error("session file exceeds transfer bound"));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&path)
        .map_err(error)?;
    let metadata = file.metadata().map_err(error)?;
    if metadata.dev() != before.device || metadata.ino() != before.inode {
        return Err(error("session file changed identity"));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(before.bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(error)?;
    if bytes.len() as u64 != before.bytes || stamp(&path)? != before {
        return Err(error("session file changed while reading"));
    }
    Ok(bytes)
}

pub fn put(root: &Path, path: &Path, bytes: &[u8]) -> Result<bool> {
    root_directory(root)?;
    relative(path)?;
    if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
        directory(root, parent)?;
    }
    let destination = root.join(path);
    if destination.try_exists().map_err(error)? {
        if read(root, path)? == bytes {
            return Ok(false);
        }
        return Err(error(
            "destination session file differs; retained without overwrite",
        ));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&destination)
        .map_err(error)?;
    file.write_all(bytes).map_err(error)?;
    file.sync_all().map_err(error)?;
    File::open(
        destination
            .parent()
            .ok_or_else(|| error("session parent missing"))?,
    )
    .and_then(|file| file.sync_all())
    .map_err(error)?;
    Ok(true)
}

pub fn export(reference: &SessionRef, runtime: &str, out: &Path) -> Result<SessionBlob> {
    if reference.files.len() > 4096 {
        return Err(error("session file count exceeds transfer bound"));
    }
    let mut total = 0u64;
    let mut files = Vec::new();
    for path in &reference.files {
        let bytes = read(&reference.config, path)?;
        total = total
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| error("session byte count overflow"))?;
        if total > 500 * 1024 * 1024 {
            return Err(error("session transfer exceeds byte bound"));
        }
        put(out, &Path::new("session").join(path), &bytes)?;
        files.push(SessionFile {
            path: path.clone(),
            sha256: crate::operations::hash(&bytes),
            bytes: bytes.len() as u64,
        });
    }
    Ok(SessionBlob {
        runtime: runtime.into(),
        id: reference.id.clone(),
        files,
        index_line: None,
    })
}

pub fn import(
    blob: &SessionBlob,
    bundle: &Path,
    config: &Path,
    map: impl Fn(&Path) -> Result<PathBuf>,
) -> Result<Vec<PathBuf>> {
    let mut created = Vec::new();
    let mut total = 0u64;
    if blob.files.len() > 4096 {
        return Err(error("session file count exceeds transfer bound"));
    }
    for file in &blob.files {
        relative(&file.path)?;
        total = total
            .checked_add(file.bytes)
            .ok_or_else(|| error("session byte count overflow"))?;
        if total > 500 * 1024 * 1024 {
            return Err(error("session transfer exceeds byte bound"));
        }
        let bytes = read(bundle, &Path::new("session").join(&file.path))?;
        if bytes.len() as u64 != file.bytes || crate::operations::hash(&bytes) != file.sha256 {
            return Err(error("session digest mismatch"));
        }
        let target = map(&file.path)?;
        if put(config, &target, &bytes)? {
            created.push(target);
        }
    }
    Ok(created)
}

pub fn verify(
    blob: &SessionBlob,
    config: &Path,
    map: impl Fn(&Path) -> Result<PathBuf>,
) -> Result<()> {
    for file in &blob.files {
        let bytes = read(config, &map(&file.path)?)?;
        if bytes.len() as u64 != file.bytes || crate::operations::hash(&bytes) != file.sha256 {
            return Err(error("imported session digest mismatch"));
        }
    }
    Ok(())
}

pub fn strategy(reference: &SessionRef, idle_resume: bool) -> Result<Carry> {
    if reference.id.is_none() {
        return Ok(Carry {
            strategy: CarryStrategy::Fresh,
            reason: "no established session".into(),
        });
    }
    if reference.files.is_empty() {
        return Err(error("exact session transcript is unavailable"));
    }
    if !idle_resume {
        return Err(error("destination cannot resume without starting a turn"));
    }
    Ok(Carry {
        strategy: CarryStrategy::Resume,
        reason: "exact native session is carried".into(),
    })
}

fn live_record(reference: &SessionRef) -> Result<bool> {
    use crate::host::process::{NativeProcessInspector, ProcessInspector};
    let Some(directory) = &reference.live_records else {
        return Ok(false);
    };
    if !directory.exists() {
        return Ok(false);
    }
    for (index, entry) in fs::read_dir(directory).map_err(error)?.enumerate() {
        if index >= 4096 {
            return Err(error("session process record bound reached"));
        }
        let path = entry.map_err(error)?.path();
        if path.extension().is_none_or(|value| value != "json") {
            continue;
        }
        let Some(pid) = path
            .file_stem()
            .and_then(|value| value.to_str())
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        let Some(parent) = path.parent() else {
            return Err(error("session record parent missing"));
        };
        let Some(name) = path.file_name() else {
            return Err(error("session record name missing"));
        };
        let bytes = read(parent, Path::new(name))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(error)?;
        if value["pid"].as_u64() == Some(u64::from(pid))
            && value["sessionId"].as_str() == reference.id.as_deref()
            && let Ok(process) = NativeProcessInspector.inspect_metadata(pid)
            && process.identity.could_have_written(
                path.metadata()
                    .and_then(|file| file.modified())
                    .map_err(error)?,
            )
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(target_os = "macos")]
fn writers(reference: &SessionRef) -> Result<bool> {
    let paths: Vec<_> = reference
        .files
        .iter()
        .map(|path| reference.config.join(path))
        .chain(reference.locks.iter().cloned())
        .filter(|path| path.exists())
        .collect();
    if paths.is_empty() {
        return Ok(false);
    }
    if paths.len() > 256 {
        return Err(error("session writer inspection path bound reached"));
    }
    let mut args: Vec<std::ffi::OsString> =
        ["-nP", "-F0pafnDi", "--"].iter().map(Into::into).collect();
    args.extend(paths.iter().map(|path| path.as_os_str().to_owned()));
    let output = super::command::run(
        Path::new("/usr/sbin/lsof"),
        &args,
        None,
        Duration::from_secs(2),
        256 * 1024,
    )
    .map_err(error)?;
    if !output.stderr.is_empty() || (!output.status.success() && output.status.code() != Some(1)) {
        return Err(error("session writer inspection unavailable"));
    }
    writer_output(&output.stdout, &paths)
}

#[cfg(target_os = "linux")]
fn writers(reference: &SessionRef) -> Result<bool> {
    use crate::host::process::{NativeProcessInspector, ProcessInspector};
    let targets: Vec<_> = reference
        .files
        .iter()
        .map(|path| reference.config.join(path))
        .chain(reference.locks.iter().cloned())
        .filter(|path| path.exists())
        .map(|path| stamp(&path).map(|stamp| (stamp.device, stamp.inode)))
        .collect::<Result<_>>()?;
    if targets.is_empty() {
        return Ok(false);
    }
    let uid = fs::metadata(&reference.config).map_err(error)?.uid();
    let until = std::time::Instant::now() + Duration::from_secs(2);
    for (index, entry) in fs::read_dir("/proc").map_err(error)?.enumerate() {
        if index >= 65536 || std::time::Instant::now() >= until {
            return Err(error("session writer inspection bound reached"));
        }
        let entry = entry.map_err(error)?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(value) if value.kind() == std::io::ErrorKind::NotFound => continue,
            Err(value) => return Err(error(value)),
        };
        if metadata.uid() != uid {
            continue;
        }
        let before = match NativeProcessInspector.inspect(pid) {
            Ok(process) => process.identity,
            Err(value) if value.kind() == std::io::ErrorKind::NotFound => continue,
            Err(value) => return Err(error(value)),
        };
        let descriptors = match fs::read_dir(entry.path().join("fd")) {
            Ok(descriptors) => descriptors,
            Err(value) if value.kind() == std::io::ErrorKind::NotFound => continue,
            Err(value) => return Err(error(value)),
        };
        for (index, descriptor) in descriptors.enumerate() {
            if index >= 8192 || std::time::Instant::now() >= until {
                return Err(error("session descriptor inspection bound reached"));
            }
            let descriptor = descriptor.map_err(error)?;
            let metadata = match fs::metadata(descriptor.path()) {
                Ok(metadata) => metadata,
                Err(value) if value.kind() == std::io::ErrorKind::NotFound => continue,
                Err(value) => return Err(error(value)),
            };
            if !targets.contains(&(metadata.dev(), metadata.ino())) {
                continue;
            }
            let info = fs::read_to_string(entry.path().join("fdinfo").join(descriptor.file_name()))
                .map_err(error)?;
            let flags = info
                .lines()
                .find_map(|line| line.strip_prefix("flags:"))
                .and_then(|flags| u32::from_str_radix(flags.trim(), 8).ok())
                .ok_or_else(|| error("session descriptor access mode is unknown"))?;
            if NativeProcessInspector.inspect(pid).map_err(error)?.identity != before {
                return Err(error("session writer process changed identity"));
            }
            if flags & 3 != 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn writers(_reference: &SessionRef) -> Result<bool> {
    Err(AdapterError {
        code: "not_implemented".into(),
        message: "native session writer inspection is unavailable on this platform".into(),
    })
}

#[cfg(any(target_os = "macos", test))]
fn writer_output(bytes: &[u8], paths: &[PathBuf]) -> Result<bool> {
    let mut numeric = false;
    let mut access = None;
    let mut target = false;
    let check = |numeric: bool, access: Option<u8>, target: bool| -> Result<bool> {
        if !numeric || !target {
            return Ok(false);
        }
        match access {
            Some(b'r') => Ok(false),
            Some(b'w' | b'u') => Ok(true),
            _ => Err(error("session descriptor access mode is unknown")),
        }
    };
    let mut writing = false;
    for field in bytes.split(|byte| *byte == 0) {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        let Some((&kind, value)) = field.split_first() else {
            continue;
        };
        if matches!(kind, b'p' | b'f') {
            writing |= check(numeric, access, target)?;
            numeric = kind == b'f' && !value.is_empty() && value.iter().all(u8::is_ascii_digit);
            access = None;
            target = false;
        } else if kind == b'a' && value.len() == 1 {
            access = value.first().copied();
        } else if kind == b'n' {
            use std::os::unix::ffi::OsStrExt;
            target = paths.contains(&PathBuf::from(std::ffi::OsStr::from_bytes(value)));
        }
    }
    Ok(writing | check(numeric, access, target)?)
}

pub fn quiescent(reference: &SessionRef) -> Result<()> {
    let before: Vec<_> = reference
        .files
        .iter()
        .map(|path| stamp(&reference.config.join(path)))
        .collect::<Result<_>>()?;
    if live_record(reference)? || writers(reference)? {
        return Err(error("session still has a live writer"));
    }
    std::thread::sleep(Duration::from_secs(2));
    let after: Vec<_> = reference
        .files
        .iter()
        .map(|path| stamp(&reference.config.join(path)))
        .collect::<Result<_>>()?;
    if before != after || live_record(reference)? || writers(reference)? {
        return Err(error("session did not remain quiescent for two seconds"));
    }
    Ok(())
}

pub(crate) fn collect(
    root: &Path,
    relative_path: &Path,
    files: &mut Vec<PathBuf>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    relative(relative_path)?;
    let path = root.join(relative_path);
    let metadata = fs::symlink_metadata(&path).map_err(error)?;
    if metadata.file_type().is_symlink() {
        warnings.push(format!(
            "session sidecar symlink omitted: {}",
            relative_path.display()
        ));
    } else if metadata.is_file() {
        files.push(relative_path.into());
    } else if metadata.is_dir() {
        for entry in fs::read_dir(&path).map_err(error)? {
            if files.len() + warnings.len() >= 4096 {
                return Err(error("session sidecar count bound reached"));
            }
            collect(
                root,
                &relative_path.join(entry.map_err(error)?.file_name()),
                files,
                warnings,
            )?;
        }
    } else {
        return Err(error("special session file cannot be carried"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_only_observers_do_not_prevent_quiescence() -> Result<()> {
        let paths = vec![PathBuf::from("/fixture/session")];
        assert!(!writer_output(
            b"p100\0\nf3\0ar\0n/fixture/session\0",
            &paths
        )?);
        assert!(writer_output(
            b"p100\0\nf3\0ar\0n/fixture/session\0\nf4\0au\0n/fixture/session\0",
            &paths
        )?);
        assert!(writer_output(b"p100\0\nf3\0n/fixture/session\0", &paths).is_err());
        Ok(())
    }
    #[test]
    fn export_import_checks_every_byte_and_never_overwrites_different_history() -> Result<()> {
        let root = std::env::temp_dir()
            .canonicalize()
            .map_err(error)?
            .join(format!(
                "airship-session-{}",
                crate::operations::random_hex(8).map_err(error)?
            ));
        fs::create_dir(&root).map_err(error)?;
        let source = directory(&root, Path::new("source"))?;
        let bundle = directory(&root, Path::new("bundle"))?;
        let destination = directory(&root, Path::new("destination"))?;
        put(
            &source,
            Path::new("sessions/exact.jsonl"),
            b"opaque history\n",
        )?;
        let reference = SessionRef {
            id: Some("exact".into()),
            config: source.clone(),
            files: vec!["sessions/exact.jsonl".into()],
            locks: vec![],
            live_records: None,
            bytes: 15,
            warnings: vec![],
            runtime_version: None,
        };
        let blob = export(&reference, "fixture", &bundle)?;
        assert_eq!(
            import(&blob, &bundle, &destination, |path| Ok(path.into()))?.len(),
            1
        );
        assert!(import(&blob, &bundle, &destination, |path| Ok(path.into()))?.is_empty());
        verify(&blob, &destination, |path| Ok(path.into()))?;
        fs::write(destination.join("sessions/exact.jsonl"), b"changed").map_err(error)?;
        assert!(import(&blob, &bundle, &destination, |path| Ok(path.into())).is_err());
        fs::write(bundle.join("session/sessions/exact.jsonl"), b"corrupt").map_err(error)?;
        assert!(import(&blob, &bundle, &source, |path| Ok(path.into())).is_err());
        assert!(relative(Path::new("../escape")).is_err());
        fs::remove_dir_all(root).map_err(error)?;
        Ok(())
    }
}
