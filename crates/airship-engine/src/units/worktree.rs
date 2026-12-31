use super::{
    Spec, Unit,
    plain::{git, remote_git},
};
use crate::{paths::Paths, storage};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Intent {
    pub source: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub base: String,
    #[serde(default)]
    pub detach: bool,
    #[serde(default)]
    existing_branch: bool,
    #[serde(default)]
    pub compare: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_fetch_started: Option<u64>,
    #[serde(default)]
    pub disposable: bool,
    #[serde(default)]
    reuse: bool,
    git: PathBuf,
    common: PathBuf,
    pub common_identity: (u64, u64),
}

#[derive(Clone, Debug)]
struct Pin {
    head: String,
    compare: Option<String>,
    default_fetch_started: Option<u64>,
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
    #[serde(default)]
    pub compare: Option<String>,
    #[serde(skip)]
    pub reuse: bool,
    #[serde(skip)]
    pinned: Option<Pin>,
}

const DEFAULT_BASE: &str = "@default";

impl Request {
    pub fn role(base: Option<String>, branch: Option<String>, detach: bool, reuse: bool) -> Self {
        Self {
            base: base.or_else(|| Some(DEFAULT_BASE.into())),
            branch: branch.filter(|_| !detach),
            detach,
            reuse,
            ..Self::default()
        }
    }

    fn validate(&self) -> storage::Result<()> {
        if self.detach && self.branch.is_some() {
            return Err(invalid("worktree_branch"));
        }
        if self.base.as_deref() == Some(DEFAULT_BASE)
            && (!self.fetch.is_empty() || self.compare.is_some())
        {
            return Err(invalid("worktree_fetch"));
        }
        if self.fetch.len() > 1
            || self
                .fetch
                .iter()
                .any(|reference| !reference.starts_with("refs/") || reference.contains([':', '*']))
            || (self.base.as_deref() == Some("FETCH_HEAD") && self.fetch.is_empty())
            || self
                .compare
                .as_ref()
                .is_some_and(|compare| self.fetch.is_empty() || compare.starts_with('-'))
        {
            return Err(invalid("worktree_fetch"));
        }
        Ok(())
    }
}

impl Intent {
    pub(crate) fn source(&self) -> &Path {
        &self.source
    }

    pub fn runner_base(&self) -> Option<&str> {
        if self.detach || self.reuse {
            self.compare.as_deref()
        } else {
            Some(&self.base)
        }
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

pub fn common_identity(executable: &Path, source: &Path) -> storage::Result<(u64, u64)> {
    let metadata = fs::metadata(common(executable, source)?)?;
    Ok((metadata.dev(), metadata.ino()))
}

struct Location {
    source: PathBuf,
    common: PathBuf,
    identity: (u64, u64),
    path: PathBuf,
}

fn locate(
    paths: &Paths,
    name: &str,
    source: &Path,
    executable: &Path,
) -> storage::Result<Location> {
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
    Ok(Location {
        source,
        common,
        identity: (metadata.dev(), metadata.ino()),
        path,
    })
}

fn default_branch(executable: &Path, source: &Path) -> storage::Result<String> {
    let head = match git(
        executable,
        source,
        &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
    ) {
        Ok(head) => head,
        Err(_) => remote_git(
            executable,
            source,
            &["ls-remote", "--symref", "--", "origin", "HEAD"],
        )
        .map_err(|_| invalid("worktree_default_base"))?
        .lines()
        .find_map(|line| {
            line.strip_prefix("ref: ")?
                .strip_suffix("\tHEAD")
                .map(String::from)
        })
        .ok_or(invalid("worktree_default_base"))?,
    };
    head.strip_prefix("refs/remotes/origin/")
        .or_else(|| head.strip_prefix("refs/heads/"))
        .filter(|branch| !branch.is_empty() && !branch.starts_with('-'))
        .map(String::from)
        .ok_or(invalid("worktree_default_base"))
}

const PRIVATE_REFS: &str = "refs/airship/workspaces/";
const PRIVATE_REF_SECONDS: u64 = 3600;

fn private_refs(path: &Path, now: u64) -> [String; 2] {
    let hash = crate::operations::hash(path.as_os_str().as_encoded_bytes());
    [
        format!("{PRIVATE_REFS}{now}-{hash}"),
        format!("{PRIVATE_REFS}{now}-{hash}-base"),
    ]
}

fn sweep_private_refs(executable: &Path, source: &Path, now: u64) -> storage::Result<()> {
    let names = git(
        executable,
        source,
        &["for-each-ref", "--format=%(refname)", PRIVATE_REFS],
    )?;
    for name in names.lines() {
        let started = name
            .strip_prefix(PRIVATE_REFS)
            .and_then(|name| name.split('-').next())
            .and_then(|started| started.parse::<u64>().ok());
        if started.is_none_or(|started| started.saturating_add(PRIVATE_REF_SECONDS) < now) {
            let _ = git(executable, source, &["update-ref", "-d", name]);
        }
    }
    Ok(())
}

struct PrivateRefs<'a> {
    git: &'a Path,
    source: &'a Path,
    names: [String; 2],
}

impl Drop for PrivateRefs<'_> {
    fn drop(&mut self) {
        for name in &self.names {
            let _ = git(self.git, self.source, &["update-ref", "-d", name]);
        }
    }
}

pub fn fetch(
    paths: &Paths,
    name: &str,
    source: &Path,
    request: &mut Request,
    executable: &Path,
) -> storage::Result<()> {
    request.validate()?;
    let default = request.base.as_deref() == Some(DEFAULT_BASE);
    if request.fetch.is_empty() && !default {
        return Ok(());
    }
    let location = locate(paths, name, source, executable)?;
    if default {
        let branch = default_branch(executable, &location.source)?;
        request.fetch = vec![format!("refs/heads/{branch}")];
        request.base = Some("FETCH_HEAD".into());
    }
    let reference = request.fetch.first().ok_or(invalid("worktree_fetch"))?;
    git(
        executable,
        &location.source,
        &["check-ref-format", reference],
    )?;
    let now = storage::Clock::now(&storage::SystemClock);
    let _ = sweep_private_refs(executable, &location.source, now);
    let refs = PrivateRefs {
        git: executable,
        source: &location.source,
        names: private_refs(&location.path, now),
    };
    let mut refspecs = vec![format!("+{reference}:{}", refs.names[0])];
    if let Some(compare) = &request.compare {
        let compare = format!("refs/heads/{compare}");
        git(
            executable,
            &location.source,
            &["check-ref-format", &compare],
        )?;
        refspecs.push(format!("+{compare}:{}", refs.names[1]));
    }
    let mut args = vec![
        "fetch",
        "--no-tags",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--",
        "origin",
    ];
    args.extend(refspecs.iter().map(String::as_str));
    let default_fetch_started = default.then(|| storage::Clock::now(&storage::SystemClock));
    remote_git(executable, &location.source, &args)?;
    let head = git(
        executable,
        &location.source,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", refs.names[0]),
        ],
    )?;
    let compare = match request.compare {
        Some(_) => Some(git(
            executable,
            &location.source,
            &["merge-base", &refs.names[1], &head],
        )?),
        None => default.then(|| head.clone()),
    };
    request.pinned = Some(Pin {
        head,
        compare,
        default_fetch_started,
    });
    Ok(())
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
    request.validate()?;
    if !request.fetch.is_empty() && request.pinned.is_none() {
        return Err(invalid("worktree_fetch"));
    }
    let Location {
        source,
        common,
        identity,
        path,
    } = locate(paths, name, source, executable)?;
    let branch = request
        .branch
        .clone()
        .unwrap_or_else(|| format!("airship/{name}"));
    if branch.starts_with('-') || branch.is_empty() {
        return Err(invalid("worktree_branch"));
    }
    let reference = format!("refs/heads/{branch}");
    git(executable, &source, &["check-ref-format", &reference])?;
    let existing_branch = !request.detach
        && !git(
            executable,
            &source,
            &["for-each-ref", "--format=%(refname)", &reference],
        )?
        .is_empty();
    let reuse = existing_branch && request.reuse;
    if existing_branch && request.fetch.is_empty() && !request.reuse {
        return Err(invalid("worktree_exists"));
    }
    if existing_branch
        && git(executable, &source, &["worktree", "list", "--porcelain"])?
            .lines()
            .any(|line| line.strip_prefix("branch ") == Some(reference.as_str()))
    {
        return Err(invalid("worktree_branch_checked_out"));
    }
    let base = match (request.base.as_deref(), &request.pinned) {
        (Some("FETCH_HEAD"), Some(pin)) => pin.head.clone(),
        (Some("FETCH_HEAD" | DEFAULT_BASE), None) => return Err(invalid("worktree_fetch")),
        (Some(base), _) => base.to_owned(),
        (None, _) => {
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
    let tip = if existing_branch {
        Some(git(
            executable,
            &source,
            &["rev-parse", "--verify", &reference],
        )?)
    } else {
        None
    };
    if !reuse && tip.as_ref().is_some_and(|tip| tip != &base) {
        return Err(invalid("worktree_branch_diverged"));
    }
    let compare = request
        .pinned
        .as_ref()
        .and_then(|pin| pin.compare.clone())
        .or_else(|| request.fetch.is_empty().then(|| base.clone()));
    Ok(Intent {
        source,
        path,
        branch: if request.detach {
            String::new()
        } else {
            branch
        },
        base: if reuse { tip.unwrap_or(base) } else { base },
        detach: request.detach,
        existing_branch,
        compare,
        default_fetch_started: request
            .pinned
            .as_ref()
            .and_then(|pin| pin.default_fetch_started),
        disposable: false,
        reuse,
        git: executable.to_owned(),
        common,
        common_identity: identity,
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
            let _ = git(
                &intent.git,
                &intent.source,
                &["worktree", "remove", "--", path],
            );
            let reference = format!("refs/heads/{}", intent.branch);
            let existing = !intent.detach
                && !git(
                    &intent.git,
                    &intent.source,
                    &["for-each-ref", "--format=%(refname)", &reference],
                )?
                .is_empty();
            let args = if intent.detach {
                vec!["worktree", "add", "--detach", "--", path, &intent.base]
            } else if existing {
                git(
                    &intent.git,
                    &intent.source,
                    &["merge-base", "--is-ancestor", &intent.base, &reference],
                )
                .map_err(|_| invalid("worktree_branch_diverged"))?;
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

pub fn branch(spec: &Spec) -> Option<&str> {
    let intent = spec.worktree.as_ref().filter(|intent| !intent.detach);
    intent.map(|intent| &*intent.branch).or_else(|| {
        spec.runner.as_ref()?.specification["worktree"]["branch"]
            .as_str()
            .filter(|_| spec.worktree.is_none())
    })
}

fn confirmed_push(home: &Path, unit: &Unit) -> Option<String> {
    let intent = unit.spec.worktree.as_ref()?;
    if !intent.disposable || intent.detach || !unit.spec.framework_runner() {
        return None;
    }
    let path = home.join("units").join(&unit.name).join("runner.json");
    let bytes = crate::runtimes::roster::read_native_file(&path).ok()?;
    let state: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let push = &state["push_intent"];
    if state["unit_id"] != unit.id
        || state["steps"]["push"]["branch"] != intent.branch
        || push["remote"] != "origin"
        || push["ref"] != format!("refs/heads/{}", intent.branch)
    {
        return None;
    }
    push["oid"].as_str().map(String::from)
}

pub fn unsaved(home: &Path, unit: &Unit) -> storage::Result<Option<String>> {
    unsaved_work(&unit.spec, confirmed_push(home, unit).as_deref())
}

fn unsaved_work(spec: &Spec, pushed: Option<&str>) -> storage::Result<Option<String>> {
    let plain = spec
        .runner
        .as_ref()
        .map(|runner| &runner.specification["worktree"])
        .filter(|_| super::plain::is_plain(spec));
    let field = |key: &str| plain.and_then(|tree| tree[key].as_str());
    let intent = spec.worktree.as_ref().filter(|intent| intent.disposable);
    let (executable, path, base) = match (intent, field("git"), field("path"), field("base")) {
        (Some(intent), ..) => (&*intent.git, &*intent.path, &*intent.base),
        (_, Some(git), Some(path), Some(base)) => (Path::new(git), Path::new(path), base),
        _ => return Ok(None),
    };
    if fs::symlink_metadata(path).is_err() {
        return Ok(None);
    }
    let changed = git(
        executable,
        path,
        &["status", "--porcelain", "--untracked-files=all"],
    )?;
    let head = git(executable, path, &["rev-parse", "HEAD"])?;
    let work = if !changed.is_empty() {
        "uncommitted changes"
    } else if !published(executable, path, &head, base, pushed)? {
        "unpushed commits"
    } else {
        return Ok(None);
    };
    Ok(Some(format!(
        "Workspace {} was kept because it has {work}.",
        path.display()
    )))
}

fn published(
    executable: &Path,
    cwd: &Path,
    commit: &str,
    base: &str,
    pushed: Option<&str>,
) -> storage::Result<bool> {
    if commit == base || Some(commit) == pushed {
        return Ok(true);
    }
    let args = [
        "for-each-ref",
        "--count=1",
        "--contains",
        commit,
        "refs/remotes",
    ];
    Ok(!git(executable, cwd, &args)?.is_empty())
}

pub fn cleanup(paths: &Paths, unit: &Unit) -> storage::Result<Option<String>> {
    let spec = &unit.spec;
    let Some(intent) = spec.worktree.as_ref().filter(|intent| intent.disposable) else {
        return Ok(None);
    };
    let path = intent.path.to_str().ok_or(invalid("worktree_path"))?;
    let (executable, source) = (&intent.git, &intent.source);
    let receipt = confirmed_push(paths.home(), unit);
    let pushed = receipt.as_deref();
    let present = fs::symlink_metadata(&intent.path).is_ok();
    if present {
        prepare(paths, spec)?;
        if let Some(kept) = unsaved_work(spec, pushed)? {
            return Ok(Some(kept));
        }
    }
    let removal = git(executable, source, &["worktree", "remove", "--", path]);
    if present {
        removal?;
    }
    if intent.detach || intent.existing_branch {
        return Ok(None);
    }
    let reference = format!("refs/heads/{}", intent.branch);
    let Ok(tip) = git(executable, source, &["rev-parse", "--verify", &reference]) else {
        return Ok(None);
    };
    if !published(executable, source, &tip, &intent.base, pushed)? {
        return Ok(Some(format!(
            "Branch {} was kept because it has unpushed commits.",
            intent.branch
        )));
    }
    git(executable, source, &["update-ref", "-d", &reference, &tip])?;
    Ok(None)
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
