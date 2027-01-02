use super::{
    Manifest, Result, ahead,
    git::{Going, git, git_while, git_within, words},
    repository_root,
    session::{self, error},
    tracking::{self, Followed, Tracking},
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
pub const PLACES: usize = 32;
const OBJECTS: usize = 50_000;
const SEARCH: Duration = Duration::from_secs(8);
const CONFIRM: Duration = Duration::from_secs(15);
const STORE: &str = "history";
const UNFINISHED: &str = "history-unfinished";
const SETTLED: &str = "base.json";
pub(super) const LANDING: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    pub commits: Vec<String>,
    pub folders: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    pub base: Vec<String>,
    pub problem: Option<String>,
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

fn without(base: &[String]) -> Vec<OsString> {
    base.iter()
        .map(|commit| format!("^{commit}").into())
        .collect()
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

fn confirmed(folder: &Path, commits: &[String]) -> Result<Vec<String>> {
    let until = Instant::now() + CONFIRM;
    let base = newest(folder, &present(folder, commits, until)?, until)?;
    if !base.is_empty() {
        let names: Vec<_> = base.iter().map(OsString::from).collect();
        ask(folder, &["rev-list", "--objects", "--quiet"], &names, until)?;
    }
    Ok(base)
}

pub fn missing(source: &Path, base: &[String]) -> Result<u64> {
    if !identities(base, BASE) {
        return Err(error("the destination's list of commits is invalid"));
    }
    if repository_root(source)?.is_none() {
        return Ok(0);
    }
    let mut names = heads(source)?.names;
    names.extend(without(&present(source, base, Instant::now() + CONFIRM)?));
    listed(source, &["rev-list", "--objects", "--disk-usage"], &names)?
        .first()
        .and_then(|size| size.trim().parse().ok())
        .ok_or_else(|| error("the size of the project's history is unknown"))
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

fn valid(known: &Known) -> Result<()> {
    if !identities(&known.commits, KNOWN) || known.folders.len() > 2 {
        return Err(error("the source's list of commits is invalid"));
    }
    known
        .folders
        .iter()
        .try_for_each(|folder| session::relative(folder))
}

fn best(
    known: &Known,
    home: &Path,
    recent: &[PathBuf],
    until: Instant,
) -> Result<Option<(PathBuf, Vec<String>)>> {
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
    Ok(best)
}

pub fn held(known: &Known, home: &Path, recent: &[PathBuf]) -> Result<Vec<String>> {
    valid(known)?;
    let until = Instant::now() + SEARCH;
    match best(known, home, recent, until)? {
        Some((shared, found)) => newest(&shared, &found, until),
        None => Ok(Vec::new()),
    }
}

pub fn offer(moved: &Path, known: &Known, home: &Path, recent: &[PathBuf]) -> Result<Vec<String>> {
    valid(known)?;
    let store = moved.join(STORE);
    if store.exists() {
        return confirmed(&store, &known.commits);
    }
    let Some((shared, found)) = best(known, home, recent, Instant::now() + SEARCH)? else {
        return Ok(Vec::new());
    };
    let base = keep(&shared.join("objects"), moved, &found);
    if base.is_err() {
        let _ = discard(moved);
    }
    base
}

fn empty(moved: &Path) -> Result<PathBuf> {
    remove(moved, &[STORE, UNFINISHED])?;
    let unfinished = session::directory(moved, Path::new(UNFINISHED))?;
    git(
        &unfinished,
        &words(&["init", "--quiet", "--bare", "--template="]),
    )?;
    Ok(unfinished)
}

fn keep(objects: &Path, moved: &Path, found: &[String]) -> Result<Vec<String>> {
    let unfinished = empty(moved)?;
    share(objects, &unfinished.join("objects"), false)?;
    let base = confirmed(&unfinished, found)?;
    if base.is_empty() {
        return Err(error("this copy of the project changed"));
    }
    fs::rename(&unfinished, moved.join(STORE)).map_err(error)?;
    Ok(base)
}

pub(super) fn store(moved: &Path) -> Result<PathBuf> {
    let store = moved.join(STORE);
    if !store.exists() {
        fs::rename(empty(moved)?, &store).map_err(error)?;
    }
    Ok(store)
}

pub fn agree(known: &Known, base: &[String]) -> Result<()> {
    if base.len() > BASE || !base.iter().all(|commit| known.commits.contains(commit)) {
        return Err(error("the destination answered with unknown commits"));
    }
    Ok(())
}

pub fn settle(moved: &Path, settled: &Settled) -> Result<()> {
    match fs::remove_file(moved.join(SETTLED)) {
        Err(failure) if failure.kind() != io::ErrorKind::NotFound => return Err(error(failure)),
        _ => {}
    }
    session::put(
        moved,
        Path::new(SETTLED),
        &serde_json::to_vec(settled).map_err(error)?,
    )?;
    Ok(())
}

pub fn settled(moved: &Path) -> Result<Option<Settled>> {
    if !moved.join(SETTLED).exists() {
        return Ok(None);
    }
    serde_json::from_slice(&session::read(moved, Path::new(SETTLED))?).map_err(error)
}

pub(super) fn bundle(
    source: &Path,
    archive: &Path,
    base: &[String],
    going: Going,
) -> Result<Vec<String>> {
    let mut args = words(&["bundle", "create"]);
    args.push(archive.into());
    args.extend(heads(source)?.names);
    args.extend(without(base));
    git_while(source, &args, going)?;
    let tips: BTreeSet<_> = contents(source, archive)?
        .into_iter()
        .map(|(_, commit)| commit)
        .collect();
    Ok(tips.into_iter().take(BASE).collect())
}

pub(super) fn pack(source: &Path, bundle: &Path, base: &[String]) -> Result<Packed> {
    let Heads {
        branch,
        mut tracking,
        followed,
        mut names,
    } = heads(source)?;
    let base = present(source, base, Instant::now() + CONFIRM)?;
    let without = without(&base);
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
    let archive = bundle.join("history.bundle");
    let archive = manifest
        .bundle_sha256
        .is_some()
        .then_some(archive.as_path());
    let until = Instant::now() + LANDING;
    fetch(destination, archive, base, &|| Instant::now() < until)
}

pub(super) fn fetch(
    repository: &Path,
    archive: Option<&Path>,
    base: &[String],
    going: Going,
) -> Result<()> {
    let held: Vec<_> = (0..base.len())
        .map(|index| format!("refs/airship/base/{index}"))
        .collect();
    for (name, commit) in held.iter().zip(base) {
        git(repository, &words(&["update-ref", name, commit]))?;
    }
    if let Some(archive) = archive {
        let commits: BTreeSet<OsString> = contents(repository, archive)?
            .into_iter()
            .map(|(_, commit)| commit.into())
            .collect();
        let mut args = words(&["fetch", "--no-tags", "--no-auto-maintenance"]);
        args.push(archive.into());
        args.extend(commits);
        git_while(repository, &args, going)?;
    }
    for name in &held {
        git(repository, &words(&["update-ref", "-d", name]))?;
    }
    Ok(())
}

pub fn discard(moved: &Path) -> Result<()> {
    remove(moved, &[STORE, UNFINISHED, ahead::FOLDER])
}

pub(super) fn remove(moved: &Path, names: &[&str]) -> Result<()> {
    for name in names {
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
