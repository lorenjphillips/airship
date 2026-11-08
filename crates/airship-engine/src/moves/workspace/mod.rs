use super::{
    command, landing,
    session::{self, error},
};
use crate::runtimes::AdapterError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    os::unix::ffi::OsStrExt,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<Delta>,
    pub entries: Vec<Entry>,
    pub head: Option<String>,
    pub bundle_sha256: Option<String>,
    pub index_sha256: Option<String>,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Delta {
    pub deleted: Vec<PathBuf>,
    pub ignored_secrets: Vec<PathBuf>,
    pub worktree_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracked_sha256: Option<String>,
    pub branch: Option<String>,
}

fn paths(bytes: &[u8]) -> impl Iterator<Item = PathBuf> + '_ {
    bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(OsStr::from_bytes(path)))
}

pub(crate) fn generated_directory(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            include_str!("../generated-directories.txt")
                .lines()
                .any(|directory| directory == name)
        })
        || path.join("CACHEDIR.TAG").exists()
}

fn visible_index(source: &Path) -> Result<()> {
    let flags = git(source, &words(&["ls-files", "-v", "-z"]))?;
    if flags.split(|byte| *byte == 0).any(|record| {
        record
            .first()
            .is_some_and(|flag| *flag == b'S' || flag.is_ascii_lowercase())
    }) {
        return Err(error(
            "Workspace uses assume-unchanged or skip-worktree index flags. Clear these flags and materialize the working tree before moving.",
        ));
    }
    let intent = |flag| {
        git(
            source,
            &words(&["diff", "--cached", flag, "--name-only", "-z", "--"]),
        )
    };
    if intent("--ita-visible-in-index")? != intent("--ita-invisible-in-index")? {
        return Err(error(
            "Workspace has intent-to-add index entries. Stage them with git add or remove their intent with git reset before moving.",
        ));
    }
    Ok(())
}

fn repository_marker(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path.join(".git")) {
        Ok(metadata) if metadata.is_dir() || metadata.is_file() => Ok(true),
        Ok(_) => Err(error("workspace repository marker is unsafe")),
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => Ok(path
            .join("HEAD")
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file())
            && path
                .join("objects")
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_dir())
            && path
                .join("refs")
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_dir())),
        Err(failure) => Err(error(failure)),
    }
}

fn repository_root(source: &Path) -> Result<Option<PathBuf>> {
    let probe = git_output(source, &words(&["rev-parse", "--absolute-git-dir"]))?;
    if probe.status.success() {
        let top = git(source, &words(&["rev-parse", "--show-toplevel"]))?;
        let top = PathBuf::from(OsStr::from_bytes(top.strip_suffix(b"\n").unwrap_or(&top)));
        let top = top.canonicalize().map_err(error)?;
        if top != source {
            return Err(error("move requires the repository workspace root"));
        }
        return Ok(Some(top));
    }
    if !probe.stderr.starts_with(b"fatal: not a git repository") {
        return Err(error("workspace repository discovery failed"));
    }
    for ancestor in source.ancestors() {
        if repository_marker(ancestor)? {
            return Err(error("workspace repository boundary could not be verified"));
        }
    }
    Ok(None)
}

fn nested_boundary(root: &Path, path: &Path) -> Result<bool> {
    session::relative(path)?;
    let mut current = root.to_path_buf();
    for part in path.components() {
        if part.as_os_str() == ".git" {
            return Ok(true);
        }
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() => {
                if repository_marker(&current)? {
                    return Ok(true);
                }
            }
            Ok(_) => break,
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => break,
            Err(failure) => return Err(error(failure)),
        }
    }
    Ok(false)
}

fn carried_paths(source: &Path, leave: &BTreeSet<String>) -> Result<(bool, BTreeSet<PathBuf>)> {
    let git_workspace = repository_root(source)?.is_some();
    let leave_nested = leave.contains("ws.nested_repo") || leave.contains("git.submodule_dirty");
    let mut selected = BTreeSet::new();
    if git_workspace {
        for path in changed_paths(source)? {
            if nested_boundary(source, &path)? {
                if !leave_nested {
                    return Err(error(
                        "nested repositories require explicit leave selection",
                    ));
                }
            } else {
                selected.insert(path);
            }
        }
    } else {
        let count = repository_count(source)?;
        if count > 1 {
            return Err(AdapterError {
                code: "preflight_failed".into(),
                message: multiple_repositories(count),
            });
        }
        let mut pending = vec![PathBuf::new()];
        let until = std::time::Instant::now() + Duration::from_secs(5);
        let mut inspected = 0;
        while let Some(path) = pending.pop() {
            let directory = source.join(&path);
            if !path.as_os_str().is_empty() {
                if repository_marker(&directory)? {
                    if !leave_nested {
                        return Err(error(
                            "nested repositories require explicit leave selection",
                        ));
                    }
                    continue;
                }
                if generated_directory(&directory) {
                    continue;
                }
            }
            for entry in fs::read_dir(directory).map_err(error)? {
                inspected += 1;
                if inspected > 100000 || std::time::Instant::now() >= until {
                    return Err(error("workspace path inspection bound reached"));
                }
                let entry = entry.map_err(error)?;
                if entry.file_name() == ".git" {
                    continue;
                }
                let relative = path.join(entry.file_name());
                if entry.file_type().map_err(error)?.is_dir() {
                    pending.push(relative);
                } else {
                    selected.insert(relative);
                }
            }
        }
    }
    Ok((git_workspace, selected))
}

pub(crate) fn changed_paths(source: &Path) -> Result<BTreeSet<PathBuf>> {
    repository_root(source)?;
    visible_index(source)?;
    portable_checkout(source)?;
    tracked_digest(source)?;
    let ignored = ignored_paths(source)?;
    let status = git(
        source,
        &words(&["status", "--porcelain=v1", "-z", "--untracked-files=all"]),
    )?;
    let mut records = status
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty());
    let mut changed = BTreeSet::new();
    while let Some(record) = records.next() {
        if record.len() < 4 || record[2] != b' ' {
            return Err(error("invalid workspace status record"));
        }
        let path = PathBuf::from(OsStr::from_bytes(&record[3..]));
        session::relative(&path)?;
        if &record[..2] == b"??"
            && path
                .ancestors()
                .skip(1)
                .filter(|path| !path.as_os_str().is_empty())
                .any(|path| generated_directory(&source.join(path)))
        {
            continue;
        }
        changed.insert(path);
        if record[..2].iter().any(|byte| matches!(byte, b'R' | b'C')) {
            let original = records
                .next()
                .ok_or_else(|| error("missing rename source"))?;
            let path = PathBuf::from(OsStr::from_bytes(original));
            session::relative(&path)?;
            changed.insert(path);
        }
    }
    changed.retain(|path| !ignored.iter().any(|ignored| path.starts_with(ignored)));
    Ok(changed)
}

fn ignored_paths(source: &Path) -> Result<BTreeSet<PathBuf>> {
    Ok(paths(&git(
        source,
        &words(&[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ]),
    )?)
    .collect())
}

fn portable_checkout(source: &Path) -> Result<()> {
    for (key, default) in [("core.autocrlf", "false"), ("core.symlinks", "true")] {
        let value = git(
            source,
            &words(&["config", "--default", default, "--get", key]),
        )?;
        if String::from_utf8_lossy(&value).trim() != default {
            return Err(error(format!(
                "Workspace checkout transformation {key} is unsupported. Normalize the working tree and disable the transformation before moving."
            )));
        }
    }
    let tracked: Vec<_> = paths(&git(source, &words(&["ls-files", "-z"]))?).collect();
    if tracked.len() > 100000 {
        return Err(error("tracked workspace inspection bound reached"));
    }
    let until = std::time::Instant::now() + Duration::from_secs(30);
    for batch in tracked.chunks(128) {
        if std::time::Instant::now() >= until {
            return Err(error("tracked attribute inspection deadline reached"));
        }
        let mut args = words(&["check-attr", "--all", "-z", "--"]);
        args.extend(batch.iter().map(|path| path.as_os_str().to_owned()));
        let attributes = git(source, &args)?;
        let fields: Vec<_> = attributes.split(|byte| *byte == 0).collect();
        for record in fields.as_chunks::<3>().0 {
            if matches!(
                record[1],
                b"filter" | b"text" | b"eol" | b"working-tree-encoding" | b"ident" | b"crlf"
            ) && !matches!(record[2], b"unset" | b"unspecified")
            {
                return Err(error(
                    "Workspace checkout transformation attributes are unsupported, including Git LFS. Normalize the working tree and remove filter, text, eol, crlf, working-tree-encoding and ident transformations before moving.",
                ));
            }
        }
    }
    Ok(())
}

fn tracked_digest(source: &Path) -> Result<String> {
    let tracked = git(source, &words(&["ls-files", "--stage", "-z"]))?;
    let until = std::time::Instant::now() + Duration::from_secs(30);
    let mut digest = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    for (count, record) in tracked
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .enumerate()
    {
        if count >= 100000 || std::time::Instant::now() >= until {
            return Err(error("tracked workspace inspection bound reached"));
        }
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or_else(|| error("invalid tracked workspace record"))?;
        let path = Path::new(OsStr::from_bytes(&record[tab + 1..]));
        session::relative(path)?;
        digest.update((path.as_os_str().len() as u64).to_le_bytes());
        digest.update(path.as_os_str().as_bytes());
        if record.starts_with(b"160000 ") {
            digest.update(b"gitlink");
            continue;
        }
        if nested_boundary(source, path)? {
            return Err(error("tracked path crosses a nested repository boundary"));
        }
        let absolute = source.join(path);

        let metadata = match fs::symlink_metadata(&absolute) {
            Ok(metadata) => metadata,
            Err(failure)
                if matches!(
                    failure.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                digest.update(b"missing");
                continue;
            }
            Err(failure) => return Err(error(failure)),
        };
        if absolute
            .parent()
            .ok_or_else(|| error("missing tracked parent"))?
            .canonicalize()
            .map_err(error)?
            != absolute
                .parent()
                .ok_or_else(|| error("missing tracked parent"))?
        {
            return Err(error("tracked path follows a parent symlink"));
        }
        if metadata.file_type().is_symlink() {
            let link = fs::read_link(&absolute).map_err(error)?;
            digest.update(b"link");
            digest.update((link.as_os_str().len() as u64).to_le_bytes());
            digest.update(link.as_os_str().as_bytes());
        } else if metadata.is_file() {
            digest.update(b"file");
            digest.update([u8::from(metadata.mode() & 0o111 != 0)]);
            digest.update(metadata.len().to_le_bytes());
            total = total
                .checked_add(metadata.len())
                .ok_or_else(|| error("tracked byte count overflow"))?;
            if total > 10 * 1024 * 1024 * 1024 {
                return Err(error("tracked workspace byte inspection bound reached"));
            }
            let mut file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NOFOLLOW)
                .open(&absolute)
                .map_err(error)?;
            let opened = file.metadata().map_err(error)?;
            if opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
                return Err(error("tracked file changed identity"));
            }
            let mut bytes = 0u64;
            loop {
                if std::time::Instant::now() >= until {
                    return Err(error("tracked workspace inspection deadline reached"));
                }
                let count = file.read(&mut buffer).map_err(error)?;
                if count == 0 {
                    break;
                }
                bytes += count as u64;
                if bytes > metadata.len() {
                    return Err(error("tracked file changed while reading"));
                }
                digest.update(&buffer[..count]);
            }
            if bytes != metadata.len() {
                return Err(error("tracked file changed while reading"));
            }
        } else if metadata.is_dir() {
            digest.update(b"directory");
        } else {
            return Err(error("special tracked workspace file cannot be carried"));
        }
        let after = fs::symlink_metadata(&absolute).map_err(error)?;
        let stamp = |value: &fs::Metadata| {
            (
                value.dev(),
                value.ino(),
                value.mode(),
                value.len(),
                value.mtime(),
                value.mtime_nsec(),
                value.ctime(),
                value.ctime_nsec(),
            )
        };
        if stamp(&metadata) != stamp(&after) {
            return Err(error("tracked file changed while reading"));
        }
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub(crate) fn ignored_secrets(source: &Path) -> Result<Vec<PathBuf>> {
    let ignored = git(
        source,
        &words(&[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
            "--",
            ":(glob)**/.env",
            ":(glob)**/.env.*",
            ":(glob)**/*.pem",
            ":(glob)**/*.key",
            ":(glob)**/.npmrc",
            ":(glob)**/.netrc",
        ]),
    )?;
    Ok(paths(&ignored)
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                let name = name.as_bytes();
                matches!(name, b".env" | b".npmrc" | b".netrc")
                    || name.starts_with(b".env.")
                    || name.ends_with(b".pem")
                    || name.ends_with(b".key")
            })
        })
        .collect())
}

pub(crate) fn repository_count(source: &Path) -> Result<usize> {
    let mut pending = vec![source.to_path_buf()];
    let mut count = 0;
    let mut inspected = 0;
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while let Some(directory) = pending.pop() {
        if repository_marker(&directory)? {
            count += 1;
            continue;
        }
        for entry in fs::read_dir(directory).map_err(error)? {
            inspected += 1;
            if inspected > 100000 || std::time::Instant::now() >= until {
                return Err(error("repository inspection bound reached"));
            }
            let entry = entry.map_err(error)?;
            if entry.file_type().map_err(error)?.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    Ok(count)
}

pub(crate) fn multiple_repositories(count: usize) -> String {
    format!(
        "This folder holds {count} repositories. Start the unit in one of them, or move a single project."
    )
}

fn validate_tracked_links(source: &Path, leave: &BTreeSet<String>) -> Result<()> {
    let tracked = git(source, &words(&["ls-files", "--stage", "-z"]))?;
    for record in tracked
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or_else(|| error("invalid tracked workspace record"))?;
        let path = Path::new(OsStr::from_bytes(&record[tab + 1..]));
        if !record.starts_with(b"160000 ") {
            if let Ok(link) = fs::read_link(source.join(path)) {
                contained_link(path, &link)?;
                landing::contained(source, path)?;
            }
        } else if record.starts_with(b"160000 ")
            && source.join(path).join(".git").exists()
            && !leave.contains("ws.nested_repo")
            && !leave.contains("git.submodule_dirty")
        {
            return Err(error(
                "nested repositories require explicit leave selection",
            ));
        }
    }
    Ok(())
}

fn worktree_digest(source: &Path) -> Result<String> {
    visible_index(source)?;
    Ok(crate::operations::hash(&git(
        source,
        &words(&[
            "diff",
            "--name-status",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "HEAD",
            "--",
        ]),
    )?))
}

fn git(cwd: &Path, args: &[OsString]) -> Result<Vec<u8>> {
    let output = git_output(cwd, args)?;
    if !output.status.success() {
        return Err(error(format!(
            "workspace git helper failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(output.stdout)
}

fn git_output(cwd: &Path, args: &[OsString]) -> Result<std::process::Output> {
    let mut arguments = words(&[
        "--no-pager",
        "--no-optional-locks",
        "-c",
        "diff.noprefix=false",
        "-c",
        "diff.mnemonicPrefix=false",
        "-c",
        "color.ui=false",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.filemode=true",
    ]);
    arguments.extend_from_slice(args);
    command::run(
        Path::new("/usr/bin/git"),
        &arguments,
        Some(cwd),
        Duration::from_secs(30),
        32 * 1024 * 1024,
    )
    .map_err(error)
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

fn snapshot_entry(
    root: &Path,
    path: &Path,
    entries: &mut Vec<Entry>,
    bytes: &mut u64,
    bundle: &Path,
) -> Result<()> {
    if entries.len() >= 10000 {
        return Err(error("workspace file count exceeds transfer bound"));
    }
    let metadata = fs::symlink_metadata(root.join(path)).map_err(error)?;
    if metadata.file_type().is_symlink() {
        let link = fs::read_link(root.join(path)).map_err(error)?;
        contained_link(path, &link)?;
        landing::contained(root, path)?;
        entries.push(Entry {
            path: path.into(),
            sha256: None,
            bytes: 0,
            executable: false,
            link: Some(link),
        });
    } else if metadata.is_dir() {
        return Err(error("workspace payload path became a directory"));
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
    let (git_workspace, changed) = carried_paths(&source, leave)?;
    for path in &changed {
        if fs::symlink_metadata(source.join(path))
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            landing::contained(&source, path)?;
        }
    }
    let mut manifest = Manifest {
        delta: None,
        entries: vec![],
        head: None,
        bundle_sha256: None,
        index_sha256: None,
        bytes: 0,
    };
    if git_workspace {
        validate_tracked_links(&source, leave)?;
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
        let mut args = vec![
            "bundle".into(),
            "create".into(),
            archive.as_os_str().into(),
            "HEAD".into(),
        ];
        let branch = String::from_utf8(git(
            &source,
            &words(&["rev-parse", "--symbolic-full-name", "HEAD"]),
        )?)
        .map_err(error)?
        .trim()
        .to_owned();
        let branch = branch.starts_with("refs/heads/").then_some(branch);
        if let Some(branch) = &branch {
            args.push(branch.into());
        }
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
        manifest.delta = Some(Delta {
            deleted: paths(&git(
                &source,
                &words(&[
                    "diff",
                    "--cached",
                    "--diff-filter=D",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    "HEAD",
                    "--",
                ]),
            )?)
            .collect(),
            ignored_secrets: ignored_secrets(&source)?,
            worktree_sha256: worktree_digest(&source)?,
            tracked_sha256: Some(tracked_digest(&source)?),
            branch,
        });
    }
    for path in changed {
        match fs::symlink_metadata(source.join(&path)) {
            Err(failure)
                if matches!(
                    failure.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                if let Some(delta) = &mut manifest.delta {
                    delta.deleted.push(path);
                }
            }
            Err(failure) => return Err(error(failure)),
            Ok(metadata) if metadata.is_dir() => {
                if let Some(delta) = &mut manifest.delta {
                    delta.deleted.push(path);
                }
            }
            Ok(_) => snapshot_entry(
                &source,
                &path,
                &mut manifest.entries,
                &mut manifest.bytes,
                &bundle,
            )?,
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
    require_tracked_fingerprint(&manifest)?;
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
    if let Some(delta) = &manifest.delta {
        if manifest.head.is_none() || delta.deleted.len() > 10000 {
            return Err(error("invalid workspace delta"));
        }
        for path in delta.deleted.iter().chain(&delta.ignored_secrets) {
            session::relative(path)?;
            if path.components().any(|part| part.as_os_str() == ".git") {
                return Err(error("invalid workspace delta path"));
            }
        }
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

fn require_tracked_fingerprint(manifest: &Manifest) -> Result<()> {
    if manifest.delta.as_ref().is_some_and(|delta| {
        delta.tracked_sha256.as_ref().is_none_or(|value| {
            value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    }) {
        return Err(AdapterError {
            code: "preflight_failed".into(),
            message: "ws.tracked_fingerprint: This delta has no valid tracked-byte fingerprint. Re-run the move from the source to create a verified snapshot.".into(),
        });
    }
    Ok(())
}

pub fn prepare(bundle: &Path, destination: &Path, manifest_digest: &str) -> Result<Manifest> {
    let manifest = load(bundle)?;
    if digest(&manifest)? != manifest_digest {
        return Err(error("workspace manifest identity mismatch"));
    }
    landing::populate(destination, |staging| {
        prepare_contents(bundle, staging, &manifest)
    })?;
    verify(destination, &manifest)?;
    Ok(manifest)
}

fn prepare_contents(bundle: &Path, destination: &Path, manifest: &Manifest) -> Result<()> {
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
        let deleted = if let Some(delta) = &manifest.delta {
            delta.deleted.clone()
        } else {
            paths(&git(
                destination,
                &words(&["ls-tree", "-r", "--name-only", "-z", "HEAD"]),
            )?)
            .filter(|path| !manifest.entries.iter().any(|entry| entry.path == *path))
            .collect()
        };
        for path in deleted {
            let target = destination.join(&path);
            if target.symlink_metadata().is_ok() {
                if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
                    session::directory(destination, parent)?;
                }
                fs::remove_file(&target).map_err(error)?;
                let mut parent = target.parent();
                while let Some(path) = parent.filter(|path| *path != destination) {
                    if fs::remove_dir(path).is_err() {
                        break;
                    }
                    parent = path.parent();
                }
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
    verify(destination, manifest)
}

pub fn verify(workspace: &Path, manifest: &Manifest) -> Result<()> {
    require_tracked_fingerprint(manifest)?;
    landing::directory_handle(workspace)?;
    for entry in &manifest.entries {
        let resolved = landing::contained(workspace, &entry.path)?;
        if entry.link.is_none() && resolved != workspace.join(&entry.path) {
            return Err(error("workspace file resolves through a symlink"));
        }
        if let Some(link) = &entry.link {
            if &fs::read_link(workspace.join(&entry.path)).map_err(error)? != link {
                return Err(error("workspace symlink mismatch"));
            }
        } else {
            let bytes = session::read(workspace, &entry.path)?;
            if Some(crate::operations::hash(&bytes)).as_ref() != entry.sha256.as_ref()
                || bytes.len() as u64 != entry.bytes
                || (fs::symlink_metadata(workspace.join(&entry.path))
                    .map_err(error)?
                    .mode()
                    & 0o111
                    != 0)
                    != entry.executable
            {
                return Err(error("prepared workspace digest mismatch"));
            }
        }
    }
    if let Some(head) = &manifest.head {
        validate_tracked_links(workspace, &BTreeSet::from(["ws.nested_repo".into()]))?;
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
        if let Some(delta) = &manifest.delta {
            if let Some(expected) = &delta.tracked_sha256
                && tracked_digest(workspace)? != *expected
            {
                return Err(error("prepared workspace tracked bytes or modes differ"));
            }
            if worktree_digest(workspace)? != delta.worktree_sha256 {
                return Err(error("prepared workspace tracked tree differs"));
            }
            let ignored = ignored_paths(workspace)?;
            for path in &delta.deleted {
                if workspace
                    .join(path)
                    .symlink_metadata()
                    .is_ok_and(|metadata| !metadata.is_dir())
                    && !manifest.entries.iter().any(|entry| entry.path == *path)
                    && !ignored.iter().any(|ignored| path.starts_with(ignored))
                {
                    return Err(error("prepared workspace retained a deleted file"));
                }
            }
        } else {
            for path in paths(&git(workspace, &words(&["ls-files", "-z"]))?) {
                if !manifest.entries.iter().any(|entry| entry.path == path)
                    && workspace.join(path).symlink_metadata().is_ok()
                {
                    return Err(error("prepared workspace retained a deleted tracked file"));
                }
            }
        }
    }
    Ok(())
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
    let source = source.canonicalize().map_err(error)?;
    let until = std::time::Instant::now() + Duration::from_secs(3);
    let (_, selected) = carried_paths(&source, &BTreeSet::from(["ws.nested_repo".into()]))?;
    let mut bytes = 0;
    for (count, path) in selected.into_iter().enumerate() {
        if count >= 2000 || std::time::Instant::now() >= until || bytes >= 32 * 1024 * 1024 {
            break;
        }
        let Ok(metadata) = fs::symlink_metadata(source.join(&path)) else {
            continue;
        };
        if metadata.is_file()
            && metadata.len() <= 10 * 1024 * 1024
            && bytes + metadata.len() <= 32 * 1024 * 1024
        {
            let data = session::read(&source, &path)?;
            session::put(cache, Path::new(&crate::operations::hash(&data)), &data)?;
            bytes += data.len() as u64;
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests;
