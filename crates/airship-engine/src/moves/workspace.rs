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
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some(
            "node_modules"
                | ".venv"
                | "venv"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".ruff_cache"
                | ".tox"
                | ".nox"
                | ".turbo"
                | ".next"
                | ".nuxt"
                | ".svelte-kit"
                | ".parcel-cache"
                | ".cache"
                | "dist"
                | "build"
                | "out"
                | "coverage"
                | ".gradle"
                | ".build"
                | "DerivedData"
                | "Pods"
                | ".terraform"
                | ".dart_tool"
                | "target"
                | "vendor"
                | "deps"
                | "_build"
        )
    ) || path.join("CACHEDIR.TAG").exists()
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
        for record in fields.chunks_exact(3) {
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

    struct Fixture {
        root: PathBuf,
        source: PathBuf,
        bundle: PathBuf,
        destination: PathBuf,
    }

    impl Fixture {
        fn new() -> Result<Self> {
            let root = std::env::temp_dir()
                .canonicalize()
                .map_err(error)?
                .join(format!(
                    "airship-portable-{}",
                    crate::operations::random_hex(8).map_err(error)?
                ));
            fs::create_dir(&root).map_err(error)?;
            Ok(Self {
                source: session::directory(&root, Path::new("source"))?,
                bundle: session::directory(&root, Path::new("bundle"))?,
                destination: session::directory(&root, Path::new("destination"))?,
                root,
            })
        }

        fn init(&self) -> Result<()> {
            git(&self.source, &words(&["init", "--quiet", "-b", "work"]))?;
            git(&self.source, &words(&["config", "user.name", "Fixture"]))?;
            git(
                &self.source,
                &words(&["config", "user.email", "fixture@example.invalid"]),
            )?;
            Ok(())
        }

        fn put(&self, path: &str, bytes: &[u8]) -> Result<()> {
            if let Some(parent) = Path::new(path)
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
            {
                session::directory(&self.source, parent)?;
            }
            fs::write(self.source.join(path), bytes).map_err(error)
        }

        fn commit(&self) -> Result<()> {
            git(&self.source, &words(&["add", "--all"]))?;
            git(
                &self.source,
                &words(&["commit", "--quiet", "-m", "Fixture work"]),
            )?;
            Ok(())
        }

        fn land(&self) -> Result<Manifest> {
            let manifest = snapshot(&self.source, &self.bundle)?;
            verify(&self.source, &manifest)?;
            prepare(&self.bundle, &self.destination, &digest(&manifest)?)?;
            Ok(manifest)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn portable_git_delta_round_trip_preserves_index_worktree_and_unpushed_history() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        for name in [
            "clean",
            "staged",
            "unstaged",
            "both",
            "deleted",
            "staged-delete",
            "rename\nold",
            "executable",
        ] {
            f.put(name, b"committed\n")?;
        }
        f.commit()?;
        git(&f.source, &words(&["branch", "unrelated"]))?;
        git(&f.source, &words(&["tag", "unrelated-tag"]))?;
        f.put("unpushed", b"local commit\n")?;
        f.commit()?;
        f.put("staged", b"staged\n")?;
        f.put("both", b"index\n")?;
        git(&f.source, &words(&["add", "staged", "both"]))?;
        f.put("both", b"working\n")?;
        f.put("unstaged", b"unstaged\n")?;
        f.put("new file\nname", b"untracked\n")?;
        fs::remove_file(f.source.join("deleted")).map_err(error)?;
        git(&f.source, &words(&["rm", "staged-delete"]))?;
        git(&f.source, &words(&["mv", "rename\nold", "rename\nnew"]))?;
        fs::set_permissions(
            f.source.join("executable"),
            fs::Permissions::from_mode(0o700),
        )
        .map_err(error)?;
        let manifest = f.land()?;
        assert!(!f.bundle.join("files/clean").exists());
        assert!(!f.bundle.join("files/unpushed").exists());
        assert_eq!(
            fs::read(f.destination.join("clean")).map_err(error)?,
            b"committed\n"
        );
        assert_eq!(
            fs::read(f.destination.join("unpushed")).map_err(error)?,
            b"local commit\n"
        );
        assert_eq!(
            git(
                &f.source,
                &words(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])
            )?,
            git(
                &f.destination,
                &words(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])
            )?
        );
        let refs = git(
            &f.source,
            &[
                "bundle".into(),
                "list-heads".into(),
                f.bundle.join("history.bundle").into_os_string(),
            ],
        )?;
        let refs = String::from_utf8(refs).map_err(error)?;
        assert!(refs.contains("refs/heads/work"));
        assert!(!refs.contains("unrelated"));
        assert!(git(&f.source, &words(&["remote"]))?.is_empty());
        fs::write(f.destination.join("clean"), b"changed after landing\n").map_err(error)?;
        assert!(verify(&f.destination, &manifest).is_err());
        Ok(())
    }

    #[test]
    fn portable_large_tracked_tree_carries_only_tiny_delta() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put("large", &vec![b'x'; 11 * 1024 * 1024])?;
        f.put("large-deleted", &vec![b'x'; 40 * 1024 * 1024])?;
        for index in 0..10010 {
            f.put(&format!("tree/{index}"), b"unchanged\n")?;
        }
        f.put("edit", b"before\n")?;
        f.commit()?;
        f.put("edit", b"after\n")?;
        fs::remove_file(f.source.join("large-deleted")).map_err(error)?;
        let checks = super::super::options::workspace_checks(&f.source, &f.root);
        assert_eq!(
            checks
                .iter()
                .find(|check| check["id"] == "ws.carry_size")
                .map(|check| check["level"].as_str()),
            Some(Some("pass"))
        );
        let manifest = f.land()?;
        assert_eq!(manifest.entries.len(), 1);
        assert_eq!(manifest.bytes, 6);
        assert!(!f.bundle.join("files/large").exists());
        assert_eq!(
            fs::metadata(f.destination.join("large"))
                .map_err(error)?
                .len(),
            11 * 1024 * 1024
        );
        Ok(())
    }

    #[test]
    fn portable_ignored_secrets_are_names_only_and_precopy_excludes_them() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put(
            ".gitignore",
            b".env*\n*.pem\n*.key\n.npmrc\n.netrc\nignored/\noutput/\n",
        )?;
        f.commit()?;
        let names = [
            ".env",
            ".env.local",
            "private.pem",
            "private.key",
            ".npmrc",
            ".netrc",
            "ignored/nested/.env",
        ];
        for name in names {
            let path = f.source.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(error)?;
            }
            symlink("/unreadable-secret-fixture", &path).map_err(error)?;
        }
        f.put("output/large", &vec![b'x'; 11 * 1024 * 1024])?;
        f.put("work", b"tiny\n")?;
        f.put("node_modules/dependency", b"rebuild dependency\n")?;
        f.put("build/generated", b"rebuild output\n")?;
        let cache = session::directory(&f.root, Path::new("cache"))?;
        assert_eq!(precopy(&f.source, &cache)?, 5);
        let checks = super::super::options::workspace_checks(&f.source, &f.root);
        let report = checks
            .iter()
            .find(|check| check["id"] == "ws.ignored")
            .ok_or_else(|| error("missing ignored check"))?
            .to_string();
        let manifest = f.land()?;
        let serialized = serde_json::to_value(&manifest).map_err(error)?;
        for name in names {
            assert!(report.contains(name));
            assert!(
                serialized["delta"]["ignored_secrets"]
                    .as_array()
                    .is_some_and(|paths| paths.contains(&serde_json::json!(name)))
            );
            assert!(f.destination.join(name).symlink_metadata().is_err());
        }
        assert!(
            !serde_json::to_string(&manifest)
                .map_err(error)?
                .contains("unreadable-secret-fixture")
        );
        assert_eq!(manifest.entries.len(), 1);
        assert_eq!(manifest.bytes, 5);
        assert!(!f.destination.join("node_modules").exists());
        assert!(!f.destination.join("build").exists());
        Ok(())
    }

    #[test]
    fn portable_multiple_repositories_refuse_even_with_leave() -> Result<()> {
        let f = Fixture::new()?;
        for path in ["one/.git", "group/two/.git"] {
            fs::create_dir_all(f.source.join(path)).map_err(error)?;
        }
        let checks = super::super::options::workspace_checks(&f.source, &f.root);
        let check = checks
            .iter()
            .find(|check| check["id"] == "ws.multiple_repos")
            .ok_or_else(|| error("missing multi-repo check"))?;
        assert_eq!(check["level"], "fail");
        assert_eq!(check["leavable"], false);
        let failure = snapshot_with_leaves(
            &f.source,
            &f.bundle,
            &BTreeSet::from(["ws.nested_repo".into()]),
        )
        .expect_err("multi repo must refuse");
        assert_eq!(failure.code, "preflight_failed");
        assert_eq!(
            failure.message,
            "This folder holds 2 repositories. Start the unit in one of them, or move a single project."
        );
        Ok(())
    }

    #[test]
    fn portable_file_directory_and_symlink_transitions_round_trip() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put("to-dir", b"old\n")?;
        f.put("to-file/child", b"old\n")?;
        f.put("to-link", b"old\n")?;
        symlink("to-link", f.source.join("from-link")).map_err(error)?;
        f.commit()?;
        fs::remove_file(f.source.join("to-dir")).map_err(error)?;
        f.put("to-dir/child", b"new\n")?;
        fs::remove_dir_all(f.source.join("to-file")).map_err(error)?;
        f.put("to-file", b"new\n")?;
        fs::remove_file(f.source.join("to-link")).map_err(error)?;
        symlink("to-file", f.source.join("to-link")).map_err(error)?;
        fs::remove_file(f.source.join("from-link")).map_err(error)?;
        f.put("from-link", b"new\n")?;
        f.land()?;
        Ok(())
    }
    #[test]
    fn portable_second_review_repository_subdirectory_never_uses_directory_carry() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put("subdir/work", b"committed\n")?;
        f.put(".gitignore", b"subdir/.env\n")?;
        f.commit()?;
        f.put("subdir/.env", b"ignored secret\n")?;
        fs::set_permissions(f.source.join("subdir/.env"), fs::Permissions::from_mode(0))
            .map_err(error)?;
        let cache = session::directory(&f.root, Path::new("cache"))?;
        for failure in [
            precopy(&f.source.join("subdir"), &cache).expect_err("subdirectory must refuse"),
            snapshot(&f.source.join("subdir"), &f.bundle).expect_err("subdirectory must refuse"),
        ] {
            assert!(
                failure.message.contains("repository workspace root"),
                "{failure:?}"
            );
        }
        assert!(fs::read_dir(cache).map_err(error)?.next().is_none());
        assert!(fs::read_dir(&f.bundle).map_err(error)?.next().is_none());
        Ok(())
    }

    #[test]
    fn portable_second_review_nested_repositories_never_enter_precopy() -> Result<()> {
        for outer_git in [false, true] {
            for linked in [false, true] {
                let f = Fixture::new()?;
                f.put("work", b"outer work\n")?;
                if outer_git {
                    f.init()?;
                    f.commit()?;
                    f.put("work", b"outer edit\n")?;
                }
                let project = f.source.join("project");
                if linked {
                    let repo = session::directory(&f.root, Path::new("repository"))?;
                    git(&repo, &words(&["init", "--quiet"]))?;
                    git(
                        &repo,
                        &words(&[
                            "-c",
                            "user.name=Fixture",
                            "-c",
                            "user.email=fixture@example.invalid",
                            "commit",
                            "--allow-empty",
                            "--quiet",
                            "-m",
                            "Fixture work",
                        ]),
                    )?;
                    git(
                        &repo,
                        &[
                            "worktree".into(),
                            "add".into(),
                            "--detach".into(),
                            project.as_os_str().into(),
                        ],
                    )?;
                } else {
                    fs::create_dir(&project).map_err(error)?;
                    git(&project, &words(&["init", "--quiet"]))?;
                }
                fs::write(project.join(".gitignore"), b".env\n").map_err(error)?;
                fs::write(project.join(".env"), b"nested secret\n").map_err(error)?;
                fs::set_permissions(project.join(".env"), fs::Permissions::from_mode(0))
                    .map_err(error)?;
                let cache = session::directory(&f.root, Path::new("cache"))?;
                precopy(&f.source, &cache)?;
                let cached = fs::read_dir(&cache)
                    .map_err(error)?
                    .collect::<std::io::Result<Vec<_>>>()
                    .map_err(error)?;
                assert_eq!(cached.len(), 1);
                let expected = if outer_git {
                    b"outer edit\n"
                } else {
                    b"outer work\n"
                };
                assert!(cache.join(crate::operations::hash(expected)).is_file());
                let manifest = snapshot_with_leaves(
                    &f.source,
                    &f.bundle,
                    &BTreeSet::from(["ws.nested_repo".into()]),
                )?;
                assert_eq!(manifest.entries.len(), 1);
                assert_eq!(manifest.entries[0].path, Path::new("work"));
                assert!(!f.bundle.join("files/project").exists());
            }
        }
        Ok(())
    }

    #[test]
    fn portable_second_review_composed_links_refuse_at_source() -> Result<()> {
        for tracked in [false, true] {
            for outside_exists in [false, true] {
                let f = Fixture::new()?;
                if tracked {
                    f.init()?;
                }
                symlink(".", f.source.join("inward")).map_err(error)?;
                symlink("inward/../outside", f.source.join("escape")).map_err(error)?;
                if outside_exists {
                    fs::write(f.root.join("outside"), b"outside secret\n").map_err(error)?;
                    fs::set_permissions(f.root.join("outside"), fs::Permissions::from_mode(0))
                        .map_err(error)?;
                }
                if tracked {
                    f.commit()?;
                }
                assert!(snapshot(&f.source, &f.bundle).is_err());
                assert!(!f.bundle.join("history.bundle").exists());
            }
        }
        Ok(())
    }

    fn historic_link_manifest(f: &Fixture, tracked: bool) -> Result<Manifest> {
        let mut manifest = Manifest {
            delta: None,
            entries: vec![],
            head: None,
            bundle_sha256: None,
            index_sha256: None,
            bytes: 0,
        };
        if tracked {
            let head = String::from_utf8(git(&f.source, &words(&["rev-parse", "HEAD"]))?)
                .map_err(error)?
                .trim()
                .to_owned();
            git(
                &f.source,
                &[
                    "bundle".into(),
                    "create".into(),
                    f.bundle.join("history.bundle").into_os_string(),
                    "HEAD".into(),
                ],
            )?;
            manifest.head = Some(head);
            manifest.bundle_sha256 = Some(crate::operations::hash(&session::read(
                &f.bundle,
                Path::new("history.bundle"),
            )?));
            session::put(&f.bundle, Path::new("index.patch"), b"")?;
            manifest.index_sha256 = Some(crate::operations::hash(b""));
            manifest.delta = Some(Delta {
                deleted: vec![],
                ignored_secrets: vec![],
                worktree_sha256: worktree_digest(&f.source)?,
                tracked_sha256: Some(tracked_digest(&f.source)?),
                branch: None,
            });
        } else {
            for name in ["inward", "escape"] {
                manifest.entries.push(Entry {
                    path: name.into(),
                    sha256: None,
                    bytes: 0,
                    executable: false,
                    link: Some(fs::read_link(f.source.join(name)).map_err(error)?),
                });
            }
        }
        fs::write(
            f.bundle.join("workspace.json"),
            serde_json::to_vec(&manifest).map_err(error)?,
        )
        .map_err(error)?;
        Ok(manifest)
    }

    #[test]
    fn portable_second_review_landing_resolves_clean_and_carried_link_graphs() -> Result<()> {
        for tracked in [false, true] {
            for outside_exists in [false, true] {
                let f = Fixture::new()?;
                if tracked {
                    f.init()?;
                }
                symlink(".", f.source.join("inward")).map_err(error)?;
                symlink("inward/../outside", f.source.join("escape")).map_err(error)?;
                if outside_exists {
                    fs::write(f.root.join("outside"), b"outside secret\n").map_err(error)?;
                    fs::set_permissions(f.root.join("outside"), fs::Permissions::from_mode(0))
                        .map_err(error)?;
                }
                if tracked {
                    f.commit()?;
                }
                let manifest = historic_link_manifest(&f, tracked)?;
                assert!(verify(&f.source, &manifest).is_err());
                assert!(prepare(&f.bundle, &f.destination, &digest(&manifest)?).is_err());
                assert!(
                    fs::read_dir(&f.destination)
                        .map_err(error)?
                        .next()
                        .is_none()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn portable_second_review_old_delta_requires_new_source_snapshot() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put("clean", b"committed\n")?;
        f.commit()?;
        let mut manifest = snapshot(&f.source, &f.bundle)?;
        git(&f.source, &words(&["config", "core.autocrlf", "true"]))?;
        fs::remove_file(f.source.join("clean")).map_err(error)?;
        git(&f.source, &words(&["checkout", "--", "clean"]))?;
        assert_eq!(
            fs::read(f.source.join("clean")).map_err(error)?,
            b"committed\r\n"
        );
        manifest
            .delta
            .as_mut()
            .ok_or_else(|| error("missing delta"))?
            .tracked_sha256 = None;
        let bytes = serde_json::to_vec(&manifest).map_err(error)?;
        assert!(!String::from_utf8_lossy(&bytes).contains("tracked_sha256"));
        fs::write(f.bundle.join("workspace.json"), &bytes).map_err(error)?;
        let failure = prepare(&f.bundle, &f.destination, &digest(&manifest)?)
            .expect_err("legacy delta must refuse");
        assert!(failure.message.contains("ws.tracked_fingerprint"));
        assert!(failure.message.contains("source"));
        assert!(verify(&f.source, &manifest).is_err());
        assert!(
            fs::read_dir(&f.destination)
                .map_err(error)?
                .next()
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn portable_second_review_legacy_crlf_refuses_before_artifacts() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put(".gitattributes", b"clean crlf\n")?;
        f.put("clean", b"committed\n")?;
        f.commit()?;
        git(&f.source, &words(&["config", "core.eol", "crlf"]))?;
        git(&f.source, &words(&["config", "core.autocrlf", "false"]))?;
        fs::remove_file(f.source.join("clean")).map_err(error)?;
        git(&f.source, &words(&["checkout", "--", "clean"]))?;
        assert_eq!(
            fs::read(f.source.join("clean")).map_err(error)?,
            b"committed\r\n"
        );
        assert!(git(&f.source, &words(&["status", "--porcelain=v1", "-z"]))?.is_empty());
        let checks = super::super::options::workspace_checks(&f.source, &f.root);
        assert!(
            checks
                .iter()
                .any(|check| check["id"] == "ws.carry_size" && check["level"] == "fail")
        );
        assert!(snapshot(&f.source, &f.bundle).is_err());
        assert!(fs::read_dir(&f.bundle).map_err(error)?.next().is_none());
        Ok(())
    }

    #[test]
    fn portable_second_review_failed_verification_never_populates_destination() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put("clean", b"committed\n")?;
        f.commit()?;
        let original = snapshot(&f.source, &f.bundle)?;
        let mut manifest = original.clone();
        manifest
            .delta
            .as_mut()
            .ok_or_else(|| error("missing delta"))?
            .tracked_sha256 = Some("0".repeat(64));
        fs::write(
            f.bundle.join("workspace.json"),
            serde_json::to_vec(&manifest).map_err(error)?,
        )
        .map_err(error)?;
        assert!(prepare(&f.bundle, &f.destination, &digest(&manifest)?).is_err());
        assert!(
            fs::read_dir(&f.destination)
                .map_err(error)?
                .next()
                .is_none()
        );
        fs::write(
            f.bundle.join("workspace.json"),
            serde_json::to_vec(&original).map_err(error)?,
        )
        .map_err(error)?;
        prepare(&f.bundle, &f.destination, &digest(&original)?)?;
        verify(&f.destination, &original)?;
        Ok(())
    }

    #[test]
    fn portable_second_review_full_legacy_snapshot_remains_verified() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put("clean", b"committed\n")?;
        f.commit()?;
        let mut manifest = snapshot(&f.source, &f.bundle)?;
        manifest.delta = None;
        snapshot_entry(
            &f.source,
            Path::new("clean"),
            &mut manifest.entries,
            &mut manifest.bytes,
            &f.bundle,
        )?;
        fs::write(
            f.bundle.join("workspace.json"),
            serde_json::to_vec(&manifest).map_err(error)?,
        )
        .map_err(error)?;
        prepare(&f.bundle, &f.destination, &digest(&manifest)?)?;
        verify(&f.destination, &manifest)?;
        fs::write(f.destination.join("clean"), b"changed\n").map_err(error)?;
        assert!(verify(&f.destination, &manifest).is_err());
        Ok(())
    }

    #[test]
    fn portable_review_ignored_index_removals_never_read_replacements() -> Result<()> {
        for rename in [false, true] {
            let f = Fixture::new()?;
            f.init()?;
            f.put(".env", b"placeholder\n")?;
            f.commit()?;
            if rename {
                git(&f.source, &words(&["mv", ".env", "placeholder"]))?;
            } else {
                git(&f.source, &words(&["rm", "--cached", ".env"]))?;
            }
            f.put(".gitignore", b".env\n")?;
            f.put(".env", b"private replacement\n")?;
            fs::set_permissions(f.source.join(".env"), fs::Permissions::from_mode(0))
                .map_err(error)?;
            let cache = session::directory(&f.root, Path::new("cache"))?;
            precopy(&f.source, &cache)?;
            assert!(
                !cache
                    .join(crate::operations::hash(b"private replacement\n"))
                    .exists()
            );
            let checks = super::super::options::workspace_checks(&f.source, &f.root);
            assert!(
                checks
                    .iter()
                    .any(|check| check["id"] == "ws.ignored" && check.to_string().contains(".env"))
            );
            let manifest = f.land()?;
            let delta = manifest.delta.ok_or_else(|| error("missing delta"))?;
            assert!(delta.deleted.contains(&PathBuf::from(".env")));
            assert!(delta.ignored_secrets.contains(&PathBuf::from(".env")));
            assert!(!f.bundle.join("files/.env").exists());
            assert!(!f.destination.join(".env").exists());
            assert!(
                manifest
                    .entries
                    .iter()
                    .all(|entry| entry.path != Path::new(".env"))
            );
        }
        Ok(())
    }

    #[test]
    fn portable_review_crlf_and_filters_refuse_before_freeze() -> Result<()> {
        for filter in [false, true] {
            let f = Fixture::new()?;
            f.init()?;
            f.put("clean", b"committed\n")?;
            if filter {
                f.put(".gitattributes", b"clean filter=fixture\n")?;
                git(
                    &f.source,
                    &words(&["config", "filter.fixture.clean", "cat"]),
                )?;
                git(
                    &f.source,
                    &words(&["config", "filter.fixture.smudge", "cat"]),
                )?;
            }
            f.commit()?;
            if !filter {
                git(&f.source, &words(&["config", "core.autocrlf", "true"]))?;
                fs::remove_file(f.source.join("clean")).map_err(error)?;
                git(&f.source, &words(&["checkout", "--", "clean"]))?;
                assert_eq!(
                    fs::read(f.source.join("clean")).map_err(error)?,
                    b"committed\r\n"
                );
            }
            assert!(git(&f.source, &words(&["status", "--porcelain=v1", "-z"]))?.is_empty());
            let checks = super::super::options::workspace_checks(&f.source, &f.root);
            assert!(
                checks
                    .iter()
                    .any(|check| check["id"] == "ws.carry_size" && check["level"] == "fail")
            );
            let failure =
                snapshot(&f.source, &f.bundle).expect_err("transformation must refuse early");
            assert!(failure.message.contains("transformation"));
            assert!(!f.bundle.join("history.bundle").exists());
        }
        Ok(())
    }

    #[test]
    fn portable_review_filemode_false_preserves_and_verifies_actual_tree() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put("clean", b"committed\n")?;
        f.commit()?;
        git(&f.source, &words(&["config", "core.filemode", "false"]))?;
        fs::set_permissions(f.source.join("clean"), fs::Permissions::from_mode(0o700))
            .map_err(error)?;
        let manifest = f.land()?;
        assert_ne!(
            fs::metadata(f.destination.join("clean"))
                .map_err(error)?
                .mode()
                & 0o111,
            0
        );
        git(
            &f.destination,
            &words(&["config", "core.filemode", "false"]),
        )?;
        fs::set_permissions(
            f.destination.join("clean"),
            fs::Permissions::from_mode(0o600),
        )
        .map_err(error)?;
        assert!(verify(&f.destination, &manifest).is_err());
        Ok(())
    }

    #[test]
    fn portable_review_clean_tree_verification_ignores_git_normalization() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put("clean", b"committed\n")?;
        f.commit()?;
        let manifest = f.land()?;
        git(&f.destination, &words(&["config", "core.autocrlf", "true"]))?;
        fs::remove_file(f.destination.join("clean")).map_err(error)?;
        git(&f.destination, &words(&["checkout", "--", "clean"]))?;
        assert!(git(&f.destination, &words(&["status", "--porcelain=v1", "-z"]))?.is_empty());
        assert!(verify(&f.destination, &manifest).is_err());
        Ok(())
    }

    #[test]
    fn portable_review_linked_worktree_groups_refuse_even_with_leave() -> Result<()> {
        for mixed in [false, true] {
            let f = Fixture::new()?;
            let repo = session::directory(&f.root, Path::new("repository"))?;
            git(&repo, &words(&["init", "--quiet"]))?;
            git(
                &repo,
                &words(&[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "commit",
                    "--allow-empty",
                    "--quiet",
                    "-m",
                    "Fixture work",
                ]),
            )?;
            for name in ["one", "two"] {
                let path = f.source.join(name);
                if mixed && name == "two" {
                    fs::create_dir(&path).map_err(error)?;
                    git(&path, &words(&["init", "--quiet"]))?;
                } else {
                    git(
                        &repo,
                        &[
                            "worktree".into(),
                            "add".into(),
                            "--detach".into(),
                            path.into_os_string(),
                        ],
                    )?;
                }
            }
            assert_eq!(repository_count(&f.source)?, 2);
            let checks = super::super::options::workspace_checks(&f.source, &f.root);
            assert!(checks.iter().any(|check| check["id"] == "ws.multiple_repos"
                && check["level"] == "fail"
                && check["leavable"] == false));
            for leave in [BTreeSet::new(), BTreeSet::from(["ws.nested_repo".into()])] {
                let failure = snapshot_with_leaves(&f.source, &f.bundle, &leave)
                    .expect_err("linked worktrees must refuse");
                assert_eq!(failure.code, "preflight_failed");
                assert_eq!(failure.message, multiple_repositories(2));
            }
        }
        Ok(())
    }

    #[test]
    fn portable_review_intent_to_add_refuses_before_freeze() -> Result<()> {
        let f = Fixture::new()?;
        f.init()?;
        f.put("clean", b"committed\n")?;
        f.commit()?;
        f.put("new", b"pending\n")?;
        git(&f.source, &words(&["add", "-N", "new"]))?;
        let checks = super::super::options::workspace_checks(&f.source, &f.root);
        assert!(
            checks
                .iter()
                .any(|check| check["id"] == "ws.carry_size" && check["level"] == "fail")
        );
        let failure = snapshot(&f.source, &f.bundle).expect_err("intent-to-add must refuse early");
        assert!(failure.message.contains("intent-to-add"));
        assert!(!f.bundle.join("history.bundle").exists());
        Ok(())
    }

    #[test]
    fn portable_hidden_index_changes_refuse_before_carry() -> Result<()> {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let f = Fixture::new()?;
            f.init()?;
            f.put("work", b"committed\n")?;
            f.commit()?;
            git(&f.source, &words(&["update-index", flag, "work"]))?;
            f.put("work", b"hidden edit\n")?;
            assert!(git(&f.source, &words(&["status", "--porcelain=v1", "-z"]))?.is_empty());
            let checks = super::super::options::workspace_checks(&f.source, &f.root);
            assert_eq!(
                checks
                    .iter()
                    .find(|check| check["id"] == "ws.carry_size")
                    .map(|check| check["level"].as_str()),
                Some(Some("fail"))
            );
            let failure = snapshot(&f.source, &f.bundle).expect_err("hidden changes must refuse");
            assert!(failure.message.contains("index flags"));
            assert_eq!(
                fs::read(f.source.join("work")).map_err(error)?,
                b"hidden edit\n"
            );
        }
        Ok(())
    }
}
