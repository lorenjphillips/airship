use super::{
    command,
    session::{self, error},
};
use crate::runtimes::AdapterError;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    time::Duration,
};

type Result<T> = std::result::Result<T, AdapterError>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    pub sha256: Option<String>,
    pub bytes: u64,
    pub executable: bool,
    pub link: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub entries: Vec<Entry>,
    pub head: Option<String>,
    pub bundle_sha256: Option<String>,
    pub index_sha256: Option<String>,
    pub bytes: u64,
}

fn git(cwd: &Path, args: &[OsString]) -> Result<Vec<u8>> {
    let mut arguments = words(&[
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
    ]);
    arguments.extend_from_slice(args);
    let output = command::run(
        Path::new("/usr/bin/git"),
        &arguments,
        Some(cwd),
        Duration::from_secs(30),
        32 * 1024 * 1024,
    )
    .map_err(error)?;
    if !output.status.success() {
        return Err(error(format!(
            "workspace git helper failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(output.stdout)
}

fn words(values: &[&str]) -> Vec<OsString> {
    values.iter().map(Into::into).collect()
}

fn contained_link(path: &Path, link: &Path) -> Result<()> {
    if link.is_absolute() {
        return Err(error("absolute workspace symlinks require home remapping"));
    }
    let mut depth = path.parent().map_or(0, |path| path.components().count());
    for component in link.components() {
        match component {
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if depth > 0 => depth -= 1,
            _ => return Err(error("workspace symlink escapes its root")),
        }
    }
    Ok(())
}

fn walk(
    root: &Path,
    path: &Path,
    entries: &mut Vec<Entry>,
    bytes: &mut u64,
    bundle: &Path,
    leave: &BTreeSet<String>,
) -> Result<()> {
    if entries.len() >= 10000 {
        return Err(error("workspace file count exceeds transfer bound"));
    }
    let metadata = fs::symlink_metadata(root.join(path)).map_err(error)?;
    if metadata.file_type().is_symlink() {
        let link = fs::read_link(root.join(path)).map_err(error)?;
        if link.is_absolute() {
            return Err(error("absolute workspace symlinks require home remapping"));
        }
        let parent = path.parent().unwrap_or(Path::new(""));
        let mut depth = parent.components().count();
        for component in link.components() {
            match component {
                std::path::Component::Normal(_) => depth += 1,
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir if depth > 0 => depth -= 1,
                _ => return Err(error("workspace symlink escapes its root")),
            }
        }
        entries.push(Entry {
            path: path.into(),
            sha256: None,
            bytes: 0,
            executable: false,
            link: Some(link),
        });
    } else if metadata.is_dir() {
        if root.join(path).join(".git").exists() {
            if leave.contains("ws.nested_repo") || leave.contains("git.submodule_dirty") {
                return Ok(());
            }
            return Err(error(
                "nested repositories require explicit leave selection",
            ));
        }
        if path.file_name().is_some_and(|name| {
            name == ".git" || name == "node_modules" || name == "target" || name == ".venv"
        }) || root.join(path).join("CACHEDIR.TAG").exists()
        {
            return Ok(());
        }
        let mut children: Vec<_> = fs::read_dir(root.join(path))
            .map_err(error)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<_>>()
            .map_err(error)?;
        children.sort();
        for child in children {
            walk(root, &path.join(child), entries, bytes, bundle, leave)?;
        }
    } else if metadata.is_file() {
        if metadata.len() > 10 * 1024 * 1024 {
            return Err(error("workspace file exceeds transfer bound"));
        }
        let data = session::read(root, path)?;
        *bytes = bytes
            .checked_add(data.len() as u64)
            .ok_or_else(|| error("workspace byte count overflow"))?;
        if *bytes > 500 * 1024 * 1024 {
            return Err(error("workspace exceeds transfer bound"));
        }
        let digest = crate::operations::hash(&data);
        let cache = bundle
            .parent()
            .map(|parent| parent.join("precopy").join(&digest));
        let target = Path::new("files").join(path);
        let cached = cache
            .as_ref()
            .filter(|cached| cached.exists())
            .filter(|cached| {
                session::read(cached.parent().unwrap_or(bundle), Path::new(&digest))
                    .is_ok_and(|bytes| bytes == data)
            });
        if let Some(cached) = cached {
            if let Some(parent) = target.parent() {
                session::directory(bundle, parent)?;
            }
            match fs::hard_link(cached, bundle.join(&target)) {
                Ok(()) => {}
                Err(_) => {
                    session::put(bundle, &target, &data)?;
                }
            }
        } else {
            session::put(bundle, &target, &data)?;
        }
        entries.push(Entry {
            path: path.into(),
            sha256: Some(crate::operations::hash(&data)),
            bytes: data.len() as u64,
            executable: metadata.mode() & 0o111 != 0,
            link: None,
        });
    } else {
        return Err(error("special workspace file cannot be carried"));
    }
    Ok(())
}

pub fn snapshot(source: &Path, bundle: &Path) -> Result<Manifest> {
    snapshot_with_leaves(source, bundle, &BTreeSet::new())
}

pub fn snapshot_with_leaves(
    source: &Path,
    bundle: &Path,
    leave: &BTreeSet<String>,
) -> Result<Manifest> {
    let source = source.canonicalize().map_err(error)?;
    let bundle = bundle.canonicalize().map_err(error)?;
    if bundle.starts_with(&source) {
        return Err(error("move bundle must be outside the source workspace"));
    }
    let git_workspace = source.join(".git").try_exists().map_err(error)?;
    let mut manifest = Manifest {
        entries: vec![],
        head: None,
        bundle_sha256: None,
        index_sha256: None,
        bytes: 0,
    };
    if git_workspace {
        let top = git(&source, &words(&["rev-parse", "--show-toplevel"]))?;
        if Path::new(String::from_utf8(top).map_err(error)?.trim())
            .canonicalize()
            .map_err(error)?
            != source
        {
            return Err(error("move requires the repository workspace root"));
        }
        let directory = git(&source, &words(&["rev-parse", "--absolute-git-dir"]))?;
        let directory = PathBuf::from(String::from_utf8(directory).map_err(error)?.trim());
        for marker in [
            "index.lock",
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "rebase-merge",
            "rebase-apply",
            "BISECT_LOG",
        ] {
            if directory.join(marker).exists() {
                return Err(error("workspace has an active git operation"));
            }
        }
        let head = String::from_utf8(git(&source, &words(&["rev-parse", "HEAD"]))?)
            .map_err(error)?
            .trim()
            .to_owned();
        if head.len() != 40 && head.len() != 64 {
            return Err(error("workspace HEAD is invalid"));
        }
        let archive = bundle.join("history.bundle");
        let args = vec![
            "bundle".into(),
            "create".into(),
            archive.as_os_str().into(),
            "--all".into(),
            "HEAD".into(),
        ];
        if !archive.exists() {
            git(&source, &args)?;
        }
        let archive_bytes = session::read(&bundle, Path::new("history.bundle"))?;
        manifest.bundle_sha256 = Some(crate::operations::hash(&archive_bytes));
        let index = git(
            &source,
            &words(&[
                "diff",
                "--cached",
                "--binary",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                "HEAD",
                "--",
            ]),
        )?;
        session::put(&bundle, Path::new("index.patch"), &index)?;
        manifest.index_sha256 = Some(crate::operations::hash(&index));
        manifest.head = Some(head);
    }
    let mut children: Vec<_> = fs::read_dir(&source)
        .map_err(error)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<_>>()
        .map_err(error)?;
    children.sort();
    for child in children {
        if child != ".git" {
            walk(
                &source,
                Path::new(&child),
                &mut manifest.entries,
                &mut manifest.bytes,
                &bundle,
                leave,
            )?;
        }
    }
    if git_workspace {
        let tracked = git(&source, &words(&["ls-files", "-z"]))?;
        for path in tracked
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
        {
            use std::os::unix::ffi::OsStrExt;
            let path = Path::new(std::ffi::OsStr::from_bytes(path));
            if source.join(path).join(".git").exists()
                && (leave.contains("git.submodule_dirty") || leave.contains("ws.nested_repo"))
            {
                continue;
            }
            if source.join(path).try_exists().map_err(error)?
                && !manifest.entries.iter().any(|entry| entry.path == path)
            {
                return Err(error("tracked workspace file was excluded from carry"));
            }
        }
    }
    session::put(
        &bundle,
        Path::new("workspace.json"),
        &serde_json::to_vec(&manifest).map_err(error)?,
    )?;
    Ok(manifest)
}

pub fn load(bundle: &Path) -> Result<Manifest> {
    let manifest: Manifest =
        serde_json::from_slice(&session::read(bundle, Path::new("workspace.json"))?)
            .map_err(error)?;
    if manifest.head.as_ref().is_some_and(|head| {
        !matches!(head.len(), 40 | 64) || !head.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) || manifest.head.is_some() != manifest.bundle_sha256.is_some()
        || manifest.head.is_some() != manifest.index_sha256.is_some()
    {
        return Err(error("workspace git manifest is invalid"));
    }
    if manifest.entries.len() > 10000 || manifest.bytes > 500 * 1024 * 1024 {
        return Err(error("workspace manifest exceeds transfer bound"));
    }
    let mut seen = BTreeSet::new();
    let mut total = 0u64;
    for entry in &manifest.entries {
        session::relative(&entry.path)?;
        if entry
            .path
            .components()
            .any(|component| component.as_os_str() == ".git")
            || !seen.insert(entry.path.clone())
        {
            return Err(error("invalid workspace entry"));
        }
        for parent in entry
            .path
            .ancestors()
            .skip(1)
            .filter(|path| !path.as_os_str().is_empty())
        {
            if manifest.entries.iter().any(|entry| entry.path == parent) {
                return Err(error("workspace entry overlaps a parent file"));
            }
        }
        if let Some(link) = &entry.link {
            contained_link(&entry.path, link)?;
        }
        if let Some(digest) = &entry.sha256 {
            let bytes = session::read(bundle, &Path::new("files").join(&entry.path))?;
            if bytes.len() as u64 != entry.bytes
                || &crate::operations::hash(&bytes) != digest
                || entry.link.is_some()
            {
                return Err(error("workspace entry digest mismatch"));
            }
            total = total
                .checked_add(entry.bytes)
                .ok_or_else(|| error("workspace byte count overflow"))?;
        } else if entry.link.is_none() {
            return Err(error("workspace entry has no content"));
        }
    }
    if total != manifest.bytes {
        return Err(error("workspace manifest total mismatch"));
    }
    for (path, digest) in [
        ("history.bundle", &manifest.bundle_sha256),
        ("index.patch", &manifest.index_sha256),
    ] {
        if let Some(digest) = digest
            && &crate::operations::hash(&session::read(bundle, Path::new(path))?) != digest
        {
            return Err(error("workspace git artifact digest mismatch"));
        }
    }
    Ok(manifest)
}

pub fn digest(manifest: &Manifest) -> Result<String> {
    Ok(crate::operations::hash(
        &serde_json::to_vec(manifest).map_err(error)?,
    ))
}

pub fn prepare(bundle: &Path, destination: &Path, manifest_digest: &str) -> Result<Manifest> {
    let manifest = load(bundle)?;
    if digest(&manifest)? != manifest_digest {
        return Err(error("workspace manifest identity mismatch"));
    }
    if !destination.exists() {
        return Err(error(
            "destination provenance must be persisted before creation",
        ));
    }
    let metadata = fs::symlink_metadata(destination).map_err(error)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(error("destination workspace changed type"));
    }
    if fs::read_dir(destination).map_err(error)?.next().is_some() {
        return Err(error(
            "destination workspace is not empty; inspect persisted prepare intent",
        ));
    }
    if let Some(head) = &manifest.head {
        git(destination, &words(&["init", "--quiet"]))?;
        git(
            destination,
            &[
                "fetch".into(),
                "--no-tags".into(),
                bundle.join("history.bundle").into_os_string(),
                head.into(),
            ],
        )?;
        git(
            destination,
            &words(&["checkout", "--quiet", "--detach", head]),
        )?;
        if !session::read(bundle, Path::new("index.patch"))?.is_empty() {
            git(
                destination,
                &[
                    "apply".into(),
                    "--cached".into(),
                    bundle.join("index.patch").into_os_string(),
                ],
            )?;
        }
        let tracked = git(
            destination,
            &words(&["ls-tree", "-r", "--name-only", "-z", "HEAD"]),
        )?;
        for path in tracked
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
        {
            use std::os::unix::ffi::OsStrExt;
            let path = Path::new(std::ffi::OsStr::from_bytes(path));
            if !manifest.entries.iter().any(|entry| entry.path == path)
                && destination.join(path).symlink_metadata().is_ok()
            {
                fs::remove_file(destination.join(path)).map_err(error)?;
            }
        }
    }
    for entry in &manifest.entries {
        if let Some(parent) = entry
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            session::directory(destination, parent)?;
        }
        let target = destination.join(&entry.path);
        if let Some(link) = &entry.link {
            if target.symlink_metadata().is_ok() {
                fs::remove_file(&target).map_err(error)?;
            }
            symlink(link, &target).map_err(error)?;
        } else {
            let bytes = session::read(bundle, &Path::new("files").join(&entry.path))?;
            if target.symlink_metadata().is_ok() {
                fs::remove_file(&target).map_err(error)?;
            }
            session::put(destination, &entry.path, &bytes)?;
            fs::set_permissions(
                &target,
                fs::Permissions::from_mode(if entry.executable { 0o700 } else { 0o600 }),
            )
            .map_err(error)?;
        }
    }
    verify(destination, &manifest)?;
    Ok(manifest)
}

pub fn verify(workspace: &Path, manifest: &Manifest) -> Result<()> {
    for entry in &manifest.entries {
        if let Some(link) = &entry.link {
            if &fs::read_link(workspace.join(&entry.path)).map_err(error)? != link {
                return Err(error("workspace symlink mismatch"));
            }
        } else {
            let bytes = session::read(workspace, &entry.path)?;
            if Some(crate::operations::hash(&bytes)).as_ref() != entry.sha256.as_ref()
                || bytes.len() as u64 != entry.bytes
            {
                return Err(error("prepared workspace digest mismatch"));
            }
        }
    }
    if let Some(head) = &manifest.head {
        let actual =
            String::from_utf8(git(workspace, &words(&["rev-parse", "HEAD"]))?).map_err(error)?;
        if actual.trim() != head {
            return Err(error("prepared workspace HEAD changed"));
        }
        let staged = git(
            workspace,
            &words(&[
                "diff",
                "--cached",
                "--binary",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                "HEAD",
                "--",
            ]),
        )?;
        if Some(crate::operations::hash(&staged)).as_ref() != manifest.index_sha256.as_ref() {
            return Err(error("prepared workspace index differs"));
        }
        let tracked = git(workspace, &words(&["ls-files", "-z"]))?;
        for path in tracked
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
        {
            use std::os::unix::ffi::OsStrExt;
            let path = Path::new(std::ffi::OsStr::from_bytes(path));
            if !manifest.entries.iter().any(|entry| entry.path == path)
                && workspace.join(path).symlink_metadata().is_ok()
            {
                return Err(error("prepared workspace retained a deleted tracked file"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn directory_round_trip_detects_corruption_and_preserves_source() -> Result<()> {
        let root = std::env::temp_dir()
            .canonicalize()
            .map_err(error)?
            .join(format!(
                "airship-workspace-{}",
                crate::operations::random_hex(8).map_err(error)?
            ));
        fs::create_dir(&root).map_err(error)?;
        let source = session::directory(&root, Path::new("source"))?;
        let bundle = session::directory(&root, Path::new("bundle"))?;
        let dest = session::directory(&root, Path::new("destination"))?;
        session::put(&source, Path::new("file name"), b"exact bytes\n")?;
        symlink("file name", source.join("link")).map_err(error)?;
        let manifest = snapshot(&source, &bundle)?;
        prepare(&bundle, &dest, &digest(&manifest)?)?;
        verify(&source, &manifest)?;
        verify(&dest, &manifest)?;
        assert!(prepare(&bundle, &dest, &digest(&manifest)?).is_err());
        fs::write(bundle.join("files/file name"), b"corrupt").map_err(error)?;
        assert!(load(&bundle).is_err());
        assert_eq!(
            fs::read(source.join("file name")).map_err(error)?,
            b"exact bytes\n"
        );
        fs::remove_dir_all(root).map_err(error)?;
        Ok(())
    }
}

pub fn bundle_digest(bundle: &Path) -> Result<String> {
    let manifest = load(bundle)?;
    let session_bytes = session::read(bundle, Path::new("session.json"))?;
    let blob: session::SessionBlob = serde_json::from_slice(&session_bytes).map_err(error)?;
    if blob.files.len() > 4096 {
        return Err(error("session manifest exceeds file count bound"));
    }
    for entry in &blob.files {
        let bytes = session::read(bundle, &Path::new("session").join(&entry.path))?;
        if bytes.len() as u64 != entry.bytes || crate::operations::hash(&bytes) != entry.sha256 {
            return Err(error("session manifest digest mismatch"));
        }
    }
    let mut files = Vec::new();
    for path in super::transfer::files(bundle)? {
        let bytes = session::read(bundle, &path)?;
        files.push((path, crate::operations::hash(&bytes)));
    }
    Ok(crate::operations::hash(
        &serde_json::to_vec(&(manifest, blob, files)).map_err(error)?,
    ))
}

pub fn precopy(source: &Path, cache: &Path) -> Result<u64> {
    let until = std::time::Instant::now() + Duration::from_secs(3);
    fn copy(
        root: &Path,
        path: &Path,
        cache: &Path,
        until: std::time::Instant,
        bytes: &mut u64,
        count: &mut usize,
    ) -> Result<()> {
        if *bytes >= 32 * 1024 * 1024 || *count >= 2000 || std::time::Instant::now() >= until {
            return Ok(());
        }
        for entry in fs::read_dir(root.join(path)).map_err(error)? {
            let entry = entry.map_err(error)?;
            *count += 1;
            if *count > 2000 || std::time::Instant::now() >= until {
                break;
            }
            let relative = path.join(entry.file_name());
            let metadata = fs::symlink_metadata(entry.path()).map_err(error)?;
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                if !matches!(
                    entry.file_name().to_str(),
                    Some(".git" | "node_modules" | ".venv" | "target" | "vendor" | "deps")
                ) {
                    copy(root, &relative, cache, until, bytes, count)?;
                }
            } else if metadata.is_file()
                && metadata.len() <= 10 * 1024 * 1024
                && bytes.saturating_add(metadata.len()) <= 32 * 1024 * 1024
            {
                if let Ok(data) = session::read(root, &relative) {
                    let digest = crate::operations::hash(&data);
                    session::put(cache, Path::new(&digest), &data)?;
                    *bytes += data.len() as u64;
                }
            }
        }
        Ok(())
    }
    let mut bytes = 0;
    copy(source, Path::new(""), cache, until, &mut bytes, &mut 0)?;
    Ok(bytes)
}
