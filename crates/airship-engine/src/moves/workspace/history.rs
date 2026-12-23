use super::{
    Manifest, Result, git, git_within, repository_root,
    session::{self, error},
    tracking::{self, Followed, Tracking},
    words,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const RECENT: usize = 400;
const KNOWN: usize = 512;
pub(super) const BASE: usize = 32;
const PLACES: usize = 32;
const OBJECTS: usize = 50_000;
const SEARCH: Duration = Duration::from_secs(8);
const CONFIRM: Duration = Duration::from_secs(15);
const STORE: &str = "history";
const UNFINISHED: &str = "history-unfinished";
const AGREED: &str = "base.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    pub commits: Vec<String>,
    pub folders: Vec<PathBuf>,
}

struct Heads {
    branch: Option<String>,
    tracking: Tracking,
    followed: Vec<Followed>,
    names: Vec<OsString>,
}

pub(super) struct Packed {
    pub branch: Option<String>,
    pub tracking: Tracking,
    pub base: Vec<String>,
    pub sha256: Option<String>,
}

fn hex(value: &OsStr, length: usize) -> bool {
    value.len() == length && value.as_bytes().iter().all(u8::is_ascii_hexdigit)
}

pub(super) fn identities(commits: &[String], most: usize) -> bool {
    commits.len() <= most && commits.iter().all(|commit| hex(OsStr::new(commit), 40))
}

fn lines(output: Vec<u8>) -> Result<Vec<String>> {
    Ok(String::from_utf8(output)
        .map_err(error)?
        .lines()
        .map(String::from)
        .collect())
}

fn listed(cwd: &Path, args: &[&str], names: &[OsString]) -> Result<Vec<String>> {
    let mut args = words(args);
    args.extend_from_slice(names);
    lines(git(cwd, &args)?)
}

fn ask(cwd: &Path, args: &[&str], names: &[OsString], until: Instant) -> Result<Vec<u8>> {
    let mut all = words(&["--no-replace-objects", "-c", "protocol.allow=never"]);
    all.extend(words(args));
    all.extend_from_slice(names);
    let output = git_within(cwd, &all, until.saturating_duration_since(Instant::now()))?;
    output
        .status
        .success()
        .then_some(output.stdout)
        .ok_or_else(|| error("the project's history could not be read"))
}

fn shared_folder(folder: &Path, until: Instant) -> Result<PathBuf> {
    let path = ask(
        folder,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        &[],
        until,
    )?;
    Path::new(OsStr::from_bytes(path.trim_ascii_end()))
        .canonicalize()
        .map_err(error)
}

fn heads(source: &Path) -> Result<Heads> {
    let branch = tracking::current(source)?.filter(|name| name.starts_with("refs/heads/"));
    let (tracking, followed) = tracking::capture(source, branch.as_deref())?;
    let names = std::iter::once("HEAD".into())
        .chain(branch.as_ref().map(OsString::from))
        .chain(followed.iter().map(|entry| (&entry.source).into()))
        .collect();
    Ok(Heads {
        branch,
        tracking,
        followed,
        names,
    })
}

pub fn known(source: &Path, home: &Path) -> Result<Option<Known>> {
    let source = source.canonicalize().map_err(error)?;
    if repository_root(&source)?.is_none() {
        return Ok(None);
    }
    let home = home.canonicalize().map_err(error)?;
    let names = heads(&source)?.names;
    let mut commits = listed(
        &source,
        &["rev-list", &format!("--max-count={RECENT}")],
        &names,
    )?;
    let ancestors = listed(
        &source,
        &["rev-list", "--first-parent", "--max-count=200000", "HEAD"],
        &[],
    )?;
    let mut index = RECENT;
    while let Some(commit) = ancestors.get(index) {
        commits.push(commit.clone());
        index += index / 4;
    }
    commits.extend(listed(
        &source,
        &[
            "for-each-ref",
            "--count=64",
            "--sort=-committerdate",
            "--format=%(objectname)",
            "refs/remotes",
        ],
        &[],
    )?);
    let mut seen = BTreeSet::new();
    commits.retain(|commit| seen.insert(commit.clone()));
    commits.truncate(KNOWN);
    let shared = shared_folder(&source, Instant::now() + CONFIRM)?;
    let main = shared
        .parent()
        .filter(|_| shared.file_name() == Some(OsStr::new(".git")));
    let mut folders: Vec<PathBuf> = std::iter::once(source.as_path())
        .chain(main)
        .filter_map(|folder| folder.strip_prefix(&home).ok())
        .filter(|folder| !folder.as_os_str().is_empty())
        .map(PathBuf::from)
        .collect();
    folders.dedup();
    Ok(Some(Known { commits, folders }))
}

fn present(folder: &Path, commits: &[String], until: Instant) -> Result<Vec<String>> {
    if commits.is_empty() {
        return Ok(Vec::new());
    }
    let commits: Vec<_> = commits.iter().map(OsString::from).collect();
    lines(ask(
        folder,
        &["rev-list", "--no-walk", "--ignore-missing"],
        &commits,
        until,
    )?)
}

fn newest(folder: &Path, commits: &[String], until: Instant) -> Result<Vec<String>> {
    if commits.is_empty() {
        return Ok(Vec::new());
    }
    let alone: Vec<_> = commits
        .iter()
        .map(|commit| format!("{commit}^!").into())
        .collect();
    lines(ask(
        folder,
        &["rev-list", &format!("--max-count={BASE}")],
        &alone,
        until,
    )?)
}

fn whole(folder: &Path, until: Instant) -> Result<PathBuf> {
    let shared = shared_folder(folder, until)?;
    let objects = shared.join("objects");
    let partial = names(&objects.join("pack"))?
        .iter()
        .any(|name| Path::new(name).extension() == Some(OsStr::new("promisor")));
    if partial || shared.join("shallow").exists() || objects.join("info/alternates").exists() {
        return Err(error("this copy of the project is not whole"));
    }
    Ok(shared)
}

pub fn offer(moved: &Path, known: &Known, home: &Path, recent: &[PathBuf]) -> Result<Vec<String>> {
    if !identities(&known.commits, KNOWN) || known.folders.len() > 2 {
        return Err(error("the source's list of commits is invalid"));
    }
    for folder in &known.folders {
        session::relative(folder)?;
    }
    let until = Instant::now() + SEARCH;
    let store = moved.join(STORE);
    if store.exists() {
        return newest(&store, &present(&store, &known.commits, until)?, until);
    }
    let home = home.canonicalize().map_err(error)?;
    let named = known
        .folders
        .iter()
        .map(|folder| home.join(folder))
        .filter(|folder| folder.canonicalize().is_ok_and(|real| real == *folder))
        .map(|folder| (folder, true));
    let mut seen = BTreeSet::new();
    let mut best: Option<(PathBuf, Vec<String>)> = None;
    for (folder, named) in named
        .chain(recent.iter().map(|folder| (folder.clone(), false)))
        .take(PLACES)
    {
        let Ok(shared) = whole(&folder, until) else {
            continue;
        };
        if named && !shared.starts_with(&home) || !seen.insert(shared.clone()) {
            continue;
        }
        let found = present(&shared, &known.commits, until).unwrap_or_default();
        let complete = found.len() == known.commits.len();
        if found.len() > best.as_ref().map_or(0, |(_, found)| found.len()) {
            best = Some((shared, found));
        }
        if complete {
            break;
        }
    }
    let Some((shared, found)) = best else {
        return Ok(Vec::new());
    };
    let base = keep(&shared.join("objects"), moved, &found);
    if base.is_err() {
        let _ = discard(moved);
    }
    base
}

fn keep(objects: &Path, moved: &Path, found: &[String]) -> Result<Vec<String>> {
    discard(moved)?;
    let unfinished = session::directory(moved, Path::new(UNFINISHED))?;
    git(
        &unfinished,
        &words(&["init", "--quiet", "--bare", "--template="]),
    )?;
    share(objects, &unfinished.join("objects"), false)?;
    let until = Instant::now() + CONFIRM;
    let base = newest(&unfinished, &present(&unfinished, found, until)?, until)?;
    let names: Vec<_> = base.iter().map(OsString::from).collect();
    ask(
        &unfinished,
        &["rev-list", "--objects", "--quiet"],
        &names,
        until,
    )?;
    fs::rename(&unfinished, moved.join(STORE)).map_err(error)?;
    Ok(base)
}

pub fn agree(moved: &Path, known: &Known, base: &[String]) -> Result<()> {
    if base.len() > BASE || !base.iter().all(|commit| known.commits.contains(commit)) {
        return Err(error("the destination answered with unknown commits"));
    }
    match fs::remove_file(moved.join(AGREED)) {
        Err(failure) if failure.kind() != io::ErrorKind::NotFound => return Err(error(failure)),
        _ => {}
    }
    session::put(
        moved,
        Path::new(AGREED),
        &serde_json::to_vec(base).map_err(error)?,
    )?;
    Ok(())
}

pub fn agreed(moved: &Path) -> Result<Vec<String>> {
    if !moved.join(AGREED).exists() {
        return Ok(Vec::new());
    }
    serde_json::from_slice(&session::read(moved, Path::new(AGREED))?).map_err(error)
}

pub(super) fn pack(source: &Path, bundle: &Path, base: &[String]) -> Result<Packed> {
    let Heads {
        branch,
        mut tracking,
        followed,
        mut names,
    } = heads(source)?;
    let base = present(source, base, Instant::now() + CONFIRM)?;
    let without: Vec<OsString> = base
        .iter()
        .map(|commit| format!("^{commit}").into())
        .collect();
    names.extend_from_slice(&without);
    let archive = bundle.join("history.bundle");
    let missing =
        base.is_empty() || !listed(source, &["rev-list", "--max-count=1"], &names)?.is_empty();
    if missing && !archive.exists() {
        let mut args = words(&["bundle", "create"]);
        args.push(archive.as_os_str().into());
        args.extend(names);
        git(source, &args)?;
    }
    let bundled = if missing {
        contents(source, &archive)?
    } else {
        Vec::new()
    };
    tracking.refs = tracking::recorded(source, &bundled, &followed, &without)?;
    let sha256 = missing
        .then(|| session::read(bundle, Path::new("history.bundle")))
        .transpose()?
        .map(|bytes| crate::operations::hash(&bytes));
    Ok(Packed {
        branch,
        tracking,
        base,
        sha256,
    })
}

fn contents(cwd: &Path, archive: &Path) -> Result<Vec<(String, String)>> {
    Ok(listed(cwd, &["bundle", "list-heads"], &[archive.into()])?
        .iter()
        .filter_map(|line| line.split_once(' '))
        .map(|(commit, name)| (name.into(), commit.into()))
        .collect())
}

pub(super) fn land(bundle: &Path, destination: &Path, manifest: &Manifest) -> Result<()> {
    git(destination, &words(&["init", "--quiet"]))?;
    let base = manifest
        .delta
        .as_ref()
        .map(|delta| delta.base.as_slice())
        .unwrap_or_default();
    if !base.is_empty() {
        let moved = bundle
            .parent()
            .ok_or_else(|| error("move folder is missing"))?;
        share(
            &moved.join(STORE).join("objects"),
            &destination.join(".git/objects"),
            true,
        )?;
    }
    let held: Vec<_> = (0..base.len())
        .map(|index| format!("refs/airship/base/{index}"))
        .collect();
    for (name, commit) in held.iter().zip(base) {
        git(destination, &words(&["update-ref", name, commit]))?;
    }
    if manifest.bundle_sha256.is_some() {
        let archive = bundle.join("history.bundle");
        let commits: BTreeSet<OsString> = contents(destination, &archive)?
            .into_iter()
            .map(|(_, commit)| commit.into())
            .collect();
        let mut args = words(&["fetch", "--no-tags", "--no-auto-maintenance"]);
        args.push(archive.into_os_string());
        args.extend(commits);
        git(destination, &args)?;
    }
    for name in &held {
        git(destination, &words(&["update-ref", "-d", name]))?;
    }
    Ok(())
}

pub fn discard(moved: &Path) -> Result<()> {
    for name in [STORE, UNFINISHED] {
        match fs::remove_dir_all(moved.join(name)) {
            Err(failure) if failure.kind() != io::ErrorKind::NotFound => {
                return Err(error(failure));
            }
            _ => {}
        }
    }
    Ok(())
}

fn names(folder: &Path) -> Result<BTreeSet<OsString>> {
    match fs::read_dir(folder) {
        Ok(entries) => entries
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<_>>()
            .map_err(error),
        Err(failure) if failure.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(failure) => Err(error(failure)),
    }
}

fn packs(objects: &Path) -> Result<BTreeSet<OsString>> {
    let mut names = names(&objects.join("pack"))?;
    names.retain(|name| {
        name.as_bytes()
            .strip_prefix(b"pack-")
            .and_then(|name| name.strip_suffix(b".idx"))
            .is_some_and(|name| hex(OsStr::from_bytes(name), 40))
    });
    Ok(names)
}

fn share(from: &Path, to: &Path, copy: bool) -> Result<()> {
    let mut last = error("the project's history kept changing");
    for _ in 0..3 {
        let before = packs(from)?;
        match link(from, to, &before, copy) {
            Ok(()) if packs(from)? == before => return Ok(()),
            Ok(()) => {}
            Err(failure) => last = failure,
        }
    }
    Err(last)
}

fn link(from: &Path, to: &Path, packs: &BTreeSet<OsString>, copy: bool) -> Result<()> {
    let mut count = 0;
    let mut place = |path: PathBuf| -> Result<()> {
        count += 1;
        let source = from.join(&path);
        if count > OBJECTS || !fs::symlink_metadata(&source).map_err(error)?.is_file() {
            return Err(error("the project's history cannot be shared"));
        }
        if let Some(parent) = path.parent() {
            session::directory(to, parent)?;
        }
        match fs::hard_link(&source, to.join(&path)) {
            Err(failure) if failure.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(failure) if copy && failure.kind() == io::ErrorKind::CrossesDevices => {
                fs::copy(&source, to.join(&path)).map(|_| ())
            }
            outcome => outcome,
        }
        .map_err(error)
    };
    for folder in names(from)? {
        if hex(&folder, 2) {
            for object in names(&from.join(&folder))? {
                if hex(&object, 38) {
                    place(Path::new(&folder).join(object))?;
                }
            }
        }
    }
    for index in packs {
        for kind in ["pack", "rev", "idx"] {
            let path = Path::new("pack").join(index).with_extension(kind);
            if kind != "rev" || from.join(&path).exists() {
                place(path)?;
            }
        }
    }
    Ok(())
}
