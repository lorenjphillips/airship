use super::{Spec, Unit, plain::git};
use crate::{paths::Paths, storage};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Intent {
    source: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub base: String,
    #[serde(default)]
    pub detach: bool,
    #[serde(default)]
    existing_branch: bool,
    git: PathBuf,
    common: PathBuf,
    common_identity: (u64, u64),
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub base: Option<String>,
    pub branch: Option<String>,
    #[serde(default)]
    pub detach: bool,
    #[serde(default)]
    pub fetch: Vec<String>,
}

impl Intent {
    pub(crate) fn source(&self) -> &Path {
        &self.source
    }
}

fn invalid(reason: &'static str) -> storage::Error {
    storage::Error::InvalidRequest(reason)
}

fn common(executable: &Path, source: &Path) -> storage::Result<PathBuf> {
    Ok(PathBuf::from(git(
        executable,
        source,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?)
    .canonicalize()?)
}

pub fn resolve(
    paths: &Paths,
    name: &str,
    source: &Path,
    base: Option<&str>,
    branch: Option<&str>,
    executable: &Path,
) -> storage::Result<Intent> {
    resolve_request(
        paths,
        name,
        source,
        &Request {
            base: base.map(String::from),
            branch: branch.map(String::from),
            ..Request::default()
        },
        executable,
    )
}

pub fn resolve_request(
    paths: &Paths,
    name: &str,
    source: &Path,
    request: &Request,
    executable: &Path,
) -> storage::Result<Intent> {
    let base = request.base.as_deref();
    let branch = request.branch.as_deref();
    if request.detach && branch.is_some() {
        return Err(invalid("worktree_branch"));
    }
    if request.fetch.len() > 1
        || request
            .fetch
            .iter()
            .any(|reference| !reference.starts_with("refs/") || reference.contains([':', '*']))
    {
        return Err(invalid("worktree_fetch"));
    }
    paths.validate()?;
    if !super::valid_name(name) || !executable.is_absolute() {
        return Err(invalid("worktree_identity"));
    }
    let source = PathBuf::from(git(executable, source, &["rev-parse", "--show-toplevel"])?)
        .canonicalize()?;
    let common = common(executable, &source)?;
    let metadata = fs::metadata(&common)?;
    let repo_root = if common.file_name().is_some_and(|name| name == ".git") {
        common.parent().unwrap_or(&source)
    } else {
        &source
    };
    let repo = repo_root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| super::valid_name(name))
        .map(String::from)
        .unwrap_or_else(|| {
            format!(
                "repo-{}",
                &crate::operations::hash(common.as_os_str().as_encoded_bytes())[..12]
            )
        });
    let path = paths.worktrees().join(repo).join(name);
    for parent in [
        paths.worktrees(),
        path.parent().ok_or(invalid("worktree_path"))?.to_owned(),
    ] {
        match fs::symlink_metadata(parent) {
            Ok(metadata) => validate_directory(&metadata, fs::metadata(paths.home())?.uid())?,
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => {}
            Err(failure) => return Err(failure.into()),
        }
    }
    if fs::symlink_metadata(&path).is_ok() {
        return Err(invalid("worktree_exists"));
    }
    let branch = branch
        .map(String::from)
        .unwrap_or_else(|| format!("airship/{name}"));
    if branch.starts_with('-') || branch.is_empty() {
        return Err(invalid("worktree_branch"));
    }
    git(
        executable,
        &source,
        &["check-ref-format", &format!("refs/heads/{branch}")],
    )?;
    let existing_branch = !request.detach
        && !git(
            executable,
            &source,
            &[
                "for-each-ref",
                "--format=%(refname)",
                &format!("refs/heads/{branch}"),
            ],
        )?
        .is_empty();
    if existing_branch && request.fetch.is_empty() {
        return Err(invalid("worktree_exists"));
    }
    let fetched = if let Some(reference) = request.fetch.first() {
        git(executable, &source, &["check-ref-format", reference])?;
        let target = format!(
            "refs/airship/workspaces/{}",
            crate::operations::hash(path.as_os_str().as_encoded_bytes())
        );
        git(
            executable,
            &source,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--",
                "origin",
                &format!("+{reference}:{target}"),
            ],
        )?;
        let commit = git(
            executable,
            &source,
            &["rev-parse", "--verify", &format!("{target}^{{commit}}")],
        )?;
        git(executable, &source, &["update-ref", "-d", &target, &commit])?;
        Some(commit)
    } else {
        None
    };
    let base = match base {
        Some("FETCH_HEAD") if fetched.is_some() => fetched.unwrap_or_default(),
        Some(base) => base.to_owned(),
        None => {
            let remotes = git(executable, &source, &["remote"])?;
            let remotes = remotes.lines().collect::<Vec<_>>();
            let remote = if remotes.contains(&"origin") {
                "origin"
            } else if remotes.len() == 1 {
                remotes[0]
            } else {
                return Err(invalid("worktree_default_base"));
            };
            git(
                executable,
                &source,
                &[
                    "symbolic-ref",
                    "--quiet",
                    &format!("refs/remotes/{remote}/HEAD"),
                ],
            )
            .map_err(|_| invalid("worktree_default_base"))?
        }
    };
    let base = git(
        executable,
        &source,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
    )?;
    if ![40, 64].contains(&base.len()) || !base.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid("worktree_base"));
    }
    if existing_branch {
        let head = git(
            executable,
            &source,
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        )?;
        if head != base {
            return Err(invalid("worktree_branch_diverged"));
        }
    }
    Ok(Intent {
        source,
        path,
        branch: if request.detach {
            String::new()
        } else {
            branch
        },
        base,
        detach: request.detach,
        existing_branch,
        git: executable.to_owned(),
        common,
        common_identity: (metadata.dev(), metadata.ino()),
    })
}

fn directory(path: &Path, uid: u32) -> storage::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(failure) if failure.kind() == io::ErrorKind::AlreadyExists => {}
        Err(failure) => return Err(failure.into()),
    }
    validate_directory(&fs::symlink_metadata(path)?, uid)
}

fn validate_directory(metadata: &fs::Metadata, uid: u32) -> storage::Result<()> {
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != uid
        || metadata.mode() & 0o077 != 0
    {
        return Err(invalid("worktree_directory"));
    }
    Ok(())
}

pub fn prepare(paths: &Paths, spec: &Spec) -> storage::Result<()> {
    let Some(intent) = &spec.worktree else {
        return Ok(());
    };
    paths.validate()?;
    let root = paths.worktrees();
    let parent = intent.path.parent().ok_or(invalid("worktree_path"))?;
    if parent.parent() != Some(root.as_path())
        || !parent
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(super::valid_name)
        || !intent
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(super::valid_name)
        || Path::new(&spec.cwd) != intent.path
        || spec.launch.cwd != spec.cwd
    {
        return Err(invalid("worktree_path"));
    }
    let uid = fs::metadata(paths.home())?.uid();
    directory(&root, uid)?;
    directory(parent, uid)?;
    let actual_common = common(&intent.git, &intent.source)?;
    let metadata = fs::metadata(&actual_common)?;
    if actual_common != intent.common || (metadata.dev(), metadata.ino()) != intent.common_identity
    {
        return Err(invalid("worktree_identity"));
    }
    match fs::symlink_metadata(&intent.path) {
        Ok(metadata) => {
            if !metadata.is_dir() || metadata.file_type().is_symlink() || metadata.uid() != uid {
                return Err(invalid("worktree_directory"));
            }
            let branch = if intent.detach {
                let head = git(
                    &intent.git,
                    &intent.path,
                    &["rev-parse", "--verify", "HEAD"],
                )?;
                let symbolic = git(
                    &intent.git,
                    &intent.path,
                    &["rev-parse", "--symbolic-full-name", "HEAD"],
                )?;
                if head != intent.base || symbolic != "HEAD" {
                    return Err(invalid("worktree_identity"));
                }
                intent.branch.clone()
            } else {
                git(
                    &intent.git,
                    &intent.path,
                    &["symbolic-ref", "--quiet", "--short", "HEAD"],
                )?
            };
            let top = PathBuf::from(git(
                &intent.git,
                &intent.path,
                &["rev-parse", "--show-toplevel"],
            )?)
            .canonicalize()?;
            let admin = PathBuf::from(git(
                &intent.git,
                &intent.path,
                &["rev-parse", "--path-format=absolute", "--git-dir"],
            )?)
            .canonicalize()?;
            let backlink = fs::read_to_string(admin.join("gitdir"))?;
            if branch != intent.branch
                || top != intent.path
                || common(&intent.git, &intent.path)? != intent.common
                || !fs::symlink_metadata(intent.path.join(".git"))?.is_file()
                || Path::new(backlink.trim()).canonicalize()? != intent.path.join(".git")
                || admin.join("locked").try_exists()?
                || admin.join("index.lock").try_exists()?
                || !fs::symlink_metadata(admin.join("index"))?.is_file()
            {
                return Err(invalid("worktree_identity"));
            }
        }
        Err(failure) if failure.kind() == io::ErrorKind::NotFound => {
            let path = intent.path.to_str().ok_or(invalid("worktree_path"))?;
            let args = if intent.detach {
                vec!["worktree", "add", "--detach", "--", path, &intent.base]
            } else if intent.existing_branch {
                let head = git(
                    &intent.git,
                    &intent.source,
                    &[
                        "rev-parse",
                        "--verify",
                        &format!("refs/heads/{}", intent.branch),
                    ],
                )?;
                if head != intent.base {
                    return Err(invalid("worktree_branch_diverged"));
                }
                vec!["worktree", "add", "--", path, &intent.branch]
            } else {
                vec![
                    "worktree",
                    "add",
                    "-b",
                    &intent.branch,
                    "--",
                    path,
                    &intent.base,
                ]
            };
            git(&intent.git, &intent.source, &args)?;
        }
        Err(failure) => return Err(failure.into()),
    }
    Ok(())
}

pub fn owned_path(spec: &Spec) -> Option<&Path> {
    spec.worktree
        .as_ref()
        .map(|intent| intent.path.as_path())
        .or_else(|| {
            spec.runner.as_ref()?.specification["worktree"]["path"]
                .as_str()
                .map(Path::new)
        })
}

pub fn sharing_owner<'a>(
    cwd: &Path,
    units: &'a [Unit],
    live: &[String],
) -> io::Result<Option<&'a Unit>> {
    let cwd = cwd.canonicalize()?;
    for unit in units
        .iter()
        .filter(|unit| unit.closed.is_none() && unit.phase == "live" && live.contains(&unit.id))
    {
        if let Some(path) = owned_path(&unit.spec) {
            match path.canonicalize() {
                Ok(path) if cwd.starts_with(&path) => return Ok(Some(unit)),
                Ok(_) => {}
                Err(failure) if failure.kind() == io::ErrorKind::NotFound => {}
                Err(failure) => return Err(failure),
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
