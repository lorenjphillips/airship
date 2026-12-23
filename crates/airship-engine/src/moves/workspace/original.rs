use super::{
    Manifest, Result, bundle_digest, carried_paths, git, git_output, history, load,
    repository_root,
    session::{self, error},
    tracking, verify, words,
};
use crate::moves::arrival::{self, CALLED_OFF, PUT_BACK};
use airship_protocol::ipc::bulk::Content;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    time::Instant,
};

pub const FOLDER: &str = "original";
const JOURNAL: &str = "journal.json";
const LANDED: &str = "landed";
const REFLOG: &str = "airship: the session returned";
const CHANGES: usize = 20_000;

type Step<'a> = &'a mut dyn FnMut() -> Result<()>;

pub struct Left<'a> {
    pub folder: &'a Path,
    pub bundle: &'a Path,
    pub digest: &'a str,
}

pub struct Arriving<'a> {
    pub prepared: &'a Path,
    pub bundle: &'a Path,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Shape {
    content: Option<Content>,
    link: Option<PathBuf>,
    executable: bool,
}

#[derive(Serialize, Deserialize)]
struct Change {
    path: PathBuf,
    before: Option<Shape>,
    after: Option<Shape>,
}

#[derive(Serialize, Deserialize)]
struct Reference {
    name: String,
    before: Option<String>,
    after: String,
}

#[derive(Serialize, Deserialize)]
struct Head {
    branch: Option<String>,
    commit: String,
}

#[derive(Serialize, Deserialize)]
struct Repository {
    before: Head,
    after: Head,
    references: Vec<Reference>,
    settings: Vec<(String, String)>,
    index: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Journal {
    folder: PathBuf,
    identity: (u64, u64),
    changes: Vec<Change>,
    emptied: BTreeMap<PathBuf, u32>,
    created: BTreeSet<PathBuf>,
    repository: Option<Repository>,
}

fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn identity(folder: &Path) -> Result<(u64, u64)> {
    let found = fs::symlink_metadata(folder).map_err(error)?;
    if !found.is_dir() {
        return Err(error("is not a folder"));
    }
    Ok((found.dev(), found.ino()))
}

fn shape(root: &Path, path: &Path) -> Result<Option<Shape>> {
    session::relative(path)?;
    let target = root.join(path);
    let missing = [ErrorKind::NotFound, ErrorKind::NotADirectory];
    let found = match fs::symlink_metadata(&target) {
        Err(failure) if missing.contains(&failure.kind()) => return Ok(None),
        Ok(found) if found.is_dir() => return Ok(None),
        found => found.map_err(error)?,
    };
    let parent = target.parent().ok_or_else(|| error("has no parent"))?;
    if parent.canonicalize().map_err(error)? != parent {
        return Err(error(format!("reaches {} through a link", path.display())));
    }
    let link = found.is_symlink().then(|| fs::read_link(&target));
    Ok(Some(Shape {
        content: match link {
            Some(_) => None,
            None => arrival::content(root, path)?,
        },
        executable: link.is_none() && found.mode() & 0o111 != 0,
        link: link.transpose().map_err(error)?,
    }))
}

pub fn unchanged(left: &Left<'_>) -> Result<Manifest> {
    let (folder, bundle) = (left.folder, left.bundle);
    if !present(folder) {
        return Err(error("no longer exists"));
    }
    if folder.canonicalize().ok().as_deref() != Some(folder) {
        return Err(error("is reached through a link"));
    }
    if !present(bundle) {
        return Err(error(
            "cannot be compared, because the copy kept when the session left is gone",
        ));
    }
    if identity(folder)?.0 != identity(bundle)?.0 {
        return Err(error("is on another disk"));
    }
    if bundle_digest(bundle).ok().as_deref() != Some(left.digest) {
        return Err(error(
            "cannot be compared, because the copy kept when the session left is damaged",
        ));
    }
    let manifest = load(bundle)?;
    let same = || -> Result<bool> {
        verify(folder, &manifest)?;
        if repository_root(folder)?.is_some() {
            git::idle(folder)?;
        }
        let known: BTreeSet<_> = carried(&manifest).collect();
        let (git, found) = carried_paths(folder, &BTreeSet::from(["ws.nested_repo".into()]))?;
        let mut added = found.iter().filter(|path| !known.contains(path));
        Ok(git == manifest.head.is_some()
            && added.all(|path| path.file_name() == Some(OsStr::new(".DS_Store"))))
    };
    match same() {
        Ok(true) => Ok(manifest),
        _ => Err(error(
            "has changed since the session left, or cannot be read",
        )),
    }
}

fn listed(folder: &Path, manifest: &Manifest) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    if manifest.head.is_none() {
        return Ok(BTreeMap::new());
    }
    let output = git(folder, &words(&["ls-files", "--stage", "-z"]))?;
    let records = output.split(|byte| *byte == 0);
    let entries = records.filter_map(|record| {
        let tab = record.iter().position(|byte| *byte == b'\t')?;
        let path = PathBuf::from(OsStr::from_bytes(&record[tab + 1..]));
        Some((path, record[..tab].to_vec()))
    });
    Ok(entries.collect())
}

fn carried(manifest: &Manifest) -> impl Iterator<Item = &PathBuf> {
    let deleted = manifest.delta.iter().flat_map(|delta| &delta.deleted);
    let entries = manifest.entries.iter().map(|entry| &entry.path);
    entries.chain(deleted)
}

fn above(path: &Path) -> impl Iterator<Item = &Path> {
    let folders = path.ancestors().skip(1);
    folders.filter(|folder| !folder.as_os_str().is_empty())
}

fn compare(
    folder: &Path,
    left: &Manifest,
    prepared: &Path,
    arrived: &Manifest,
) -> Result<Vec<Change>> {
    let (here, there) = (listed(folder, left)?, listed(prepared, arrived)?);
    let entries: BTreeSet<_> = left.entries.iter().map(|entry| &entry.path).collect();
    let differ = here
        .keys()
        .chain(there.keys())
        .filter(|path| here.get(*path) != there.get(*path));
    let paths: BTreeSet<_> = differ
        .chain(carried(left))
        .chain(carried(arrived))
        .collect();
    if paths.len() > CHANGES {
        return Err(error(format!("differs in more than {CHANGES} files")));
    }
    let mut changes = Vec::new();
    let mut names = BTreeSet::new();
    for path in paths {
        let (before, after) = (shape(folder, path)?, shape(prepared, path)?);
        if before == after {
            continue;
        }
        if before.is_some() && !here.contains_key(path) && !entries.contains(path) {
            return Err(error(format!(
                "has its own {}, which the session also brings",
                path.display()
            )));
        }
        if !names.insert(path.to_string_lossy().to_lowercase()) {
            return Err(error("has a file that was renamed only in letter case"));
        }
        changes.push(Change {
            path: path.clone(),
            before,
            after,
        });
    }
    Ok(changes)
}

fn descends(folder: &Path, old: &str, new: &str) -> Result<bool> {
    let args = words(&["merge-base", "--is-ancestor", old, new]);
    Ok(git_output(folder, &args)?.status.success())
}

fn repository(
    folder: &Path,
    left: &Manifest,
    prepared: &Path,
    arrived: &Manifest,
) -> Result<Option<Repository>> {
    let (Some(from), Some(to)) = (&left.head, &arrived.head) else {
        return match (&left.head, &arrived.head) {
            (None, None) => Ok(None),
            _ => Err(error("is a Git project on only one of the two Macs")),
        };
    };
    let delta = arrived.delta.as_ref();
    let branch = delta.and_then(|delta| delta.branch.clone());
    let tracking = delta.and_then(|delta| delta.tracking.clone());
    let mut tracking = tracking.unwrap_or_default();
    let mut remotes = Vec::new();
    for remote in std::mem::take(&mut tracking.remotes) {
        let key = format!("remote.{}.url", remote.name);
        if tracking::values(folder, &key)? == remote.fetch {
            remotes.push(remote.name);
        }
    }
    tracking.refs.retain(|entry| {
        let owned = |name| entry.name.starts_with(&format!("refs/remotes/{name}/"));
        remotes.iter().any(owned)
    });
    let quiet = "--quiet --no-tags --no-auto-maintenance --no-recurse-submodules";
    let mut args = words(&["fetch", "--no-write-fetch-head"]);
    args.extend(quiet.split(' ').map(Into::into));
    args.push(prepared.into());
    args.push("HEAD".into());
    args.extend(tracking.refs.iter().map(|entry| (&entry.name).into()));
    let until = Instant::now() + history::LANDING;
    git::git_while(folder, &args, &|| Instant::now() < until)?;

    let current = tracking::current(folder)?;
    let mut references = Vec::new();
    let mut settings = Vec::new();
    if let Some(name) = &branch {
        let short = name.strip_prefix("refs/heads/").unwrap_or(name);
        let before = tracking::commit(folder, name)?;
        if current.as_ref() != Some(name) {
            let open = git(folder, &words(&["worktree", "list", "--porcelain"]))?;
            let line = format!("branch {name}");
            if String::from_utf8_lossy(&open).lines().any(|it| it == line) {
                return Err(error(format!("has {short} open in another worktree")));
            }
            if let Some(before) = &before
                && !descends(folder, before, to)?
            {
                return Err(error(format!("has other commits on {short}")));
            }
        }
        references.push(Reference {
            name: name.clone(),
            before,
            after: to.clone(),
        });
        if let Some(upstream) = &tracking.upstream
            && remotes.contains(&upstream.remote)
        {
            for (key, value) in [("remote", &upstream.remote), ("merge", &upstream.branch)] {
                let key = format!("branch.{short}.{key}");
                if tracking::values(folder, &key)?.is_empty() {
                    settings.push((key, value.clone()));
                }
            }
        }
    }
    for entry in tracking.refs {
        let before = tracking::commit(folder, &entry.name)?;
        let newer = match &before {
            Some(before) => descends(folder, before, &entry.commit)?,
            None => true,
        };
        if newer {
            references.push(Reference {
                name: entry.name,
                before,
                after: entry.commit,
            });
        }
    }
    references.retain(|entry| entry.before.as_ref() != Some(&entry.after));
    let index = words(&["rev-parse", "--path-format=absolute", "--git-path", "index"]);
    let index = git(folder, &index)?;
    Ok(Some(Repository {
        before: Head {
            branch: current,
            commit: from.clone(),
        },
        after: Head {
            branch,
            commit: to.clone(),
        },
        references,
        settings,
        index: OsStr::from_bytes(index.trim_ascii_end()).into(),
    }))
}

fn plan(
    vault: &Path,
    left: &Left<'_>,
    arriving: &Arriving<'_>,
    arrived: &Manifest,
) -> Result<Journal> {
    let manifest = unchanged(left)?;
    let folder = left.folder;
    let changes = compare(folder, &manifest, arriving.prepared, arrived)?;
    let repository = repository(folder, &manifest, arriving.prepared, arrived)?;
    let mut emptied = BTreeMap::new();
    let mut created = BTreeSet::new();
    for change in &changes {
        for name in above(&change.path) {
            let found = fs::symlink_metadata(folder.join(name)).ok();
            match found.filter(fs::Metadata::is_dir) {
                Some(found) if change.before.is_some() => {
                    emptied.insert(name.into(), found.mode() & 0o7777);
                }
                None if change.after.is_some() => {
                    created.insert(name.into());
                }
                _ => {}
            }
        }
    }
    if let Some(repository) = &repository {
        fs::copy(&repository.index, vault.join("index")).map_err(error)?;
    }
    let journal = Journal {
        folder: folder.into(),
        identity: identity(folder)?,
        changes,
        emptied,
        created,
        repository,
    };
    stage(vault, &journal, arriving.prepared)?;
    verify(folder, &manifest).map_err(|_| error("changed while the session was arriving"))?;
    Ok(journal)
}

fn kept(vault: &Path, kind: &str, path: &Path) -> Result<PathBuf> {
    let name = Path::new(kind).join(path);
    if let Some(parent) = name.parent() {
        session::directory(vault, parent)?;
    }
    Ok(vault.join(name))
}

fn place(from: &Path, to: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(error)
}

fn update(folder: &Path, reference: &[&str]) -> Result<()> {
    let args = [&["update-ref", "-m", REFLOG], reference].concat();
    git(folder, &words(&args)).map(|_| ())
}

fn point(folder: &Path, head: &Head) -> Result<()> {
    match &head.branch {
        Some(branch) => git(folder, &words(&["symbolic-ref", "HEAD", branch])).map(|_| ()),
        None => update(folder, &["--no-deref", "HEAD", &head.commit]),
    }
}

fn stage(vault: &Path, journal: &Journal, prepared: &Path) -> Result<()> {
    let usual = fs::symlink_metadata(&journal.folder).map_err(error)?.mode();
    if present(&vault.join("placed")) {
        fs::remove_dir_all(vault.join("placed")).map_err(error)?;
    }
    for change in &journal.changes {
        let Some(after) = &change.after else {
            continue;
        };
        let new = kept(vault, "placed", &change.path)?;
        if let Some(link) = &after.link {
            symlink(link, &new).map_err(error)?;
            continue;
        }
        fs::copy(prepared.join(&change.path), &new).map_err(error)?;
        let old = fs::symlink_metadata(journal.folder.join(&change.path)).ok();
        let mode = old
            .filter(fs::Metadata::is_file)
            .map_or(usual, |old| old.mode());
        let run = if after.executable {
            (mode & 0o444) >> 2
        } else {
            0
        };
        let mode = fs::Permissions::from_mode(mode & 0o666 | run);
        fs::set_permissions(&new, mode).map_err(error)?;
    }
    Ok(())
}

fn turn(folder: &Path, repository: &Repository, bundle: &Path, step: Step) -> Result<()> {
    for entry in &repository.references {
        step()?;
        let before = entry.before.as_deref().unwrap_or_default();
        update(folder, &[&entry.name, &entry.after, before])?;
    }
    step()?;
    point(folder, &repository.after)?;
    for (key, value) in &repository.settings {
        step()?;
        git(folder, &words(&["config", "--add", key, value]))?;
    }
    step()?;
    let commit = &repository.after.commit;
    git(folder, &words(&["read-tree", "-i", "-m", commit]))?;
    if !session::read(bundle, Path::new("index.patch"))?.is_empty() {
        let mut args = words(&["apply", "--cached"]);
        args.push(bundle.join("index.patch").into());
        git(folder, &args)?;
    }
    step()?;
    git_output(folder, &words(&["update-index", "-q", "--refresh"])).map(|_| ())
}

fn turn_back(vault: &Path, folder: &Path, repository: &Repository) -> Result<()> {
    point(folder, &repository.before)?;
    for entry in repository.references.iter().rev() {
        if tracking::commit(folder, &entry.name)? == entry.before {
            continue;
        }
        match &entry.before {
            Some(before) => update(folder, &[&entry.name, before, &entry.after])?,
            None => update(folder, &["-d", &entry.name, &entry.after])?,
        }
    }
    for (key, value) in &repository.settings {
        if tracking::values(folder, key)? == [value.clone()] {
            git(folder, &words(&["config", "--unset-all", key]))?;
        }
    }
    let staged = repository.index.with_extension("airship");
    fs::copy(vault.join("index"), &staged).map_err(error)?;
    fs::rename(&staged, &repository.index).map_err(error)
}

fn bring(
    vault: &Path,
    journal: &Journal,
    bundle: &Path,
    arrived: &Manifest,
    step: Step,
) -> Result<()> {
    let folder = &journal.folder;
    let brought = || journal.changes.iter().filter(|it| it.after.is_some());
    for change in journal.changes.iter().filter(|it| it.before.is_some()) {
        step()?;
        let aside = kept(vault, "before", &change.path)?;
        fs::rename(folder.join(&change.path), aside).map_err(error)?;
        if shape(&vault.join("before"), &change.path)? != change.before {
            return Err(error("changed while the session was arriving"));
        }
    }
    let needed: BTreeSet<_> = brought().flat_map(|it| above(&it.path)).collect();
    for name in journal.emptied.keys().rev() {
        if !needed.contains(name.as_path()) {
            let _ = fs::remove_dir(folder.join(name));
        }
    }
    let usual = fs::symlink_metadata(folder).map_err(error)?.permissions();
    for name in &journal.created {
        step()?;
        let name = folder.join(name);
        fs::create_dir(&name).map_err(error)?;
        fs::set_permissions(name, usual.clone()).map_err(error)?;
    }
    for change in brought() {
        step()?;
        let new = vault.join("placed").join(&change.path);
        place(&new, &folder.join(&change.path))?;
    }
    if let Some(repository) = &journal.repository {
        turn(folder, repository, bundle, step)?;
    }
    step()?;
    verify(folder, arrived)?;
    arrival::write(vault, Path::new(LANDED), b"")
}

fn journal(vault: &Path) -> Result<Option<Journal>> {
    if !present(&vault.join(JOURNAL)) {
        return Ok(None);
    }
    let bytes = session::read(vault, Path::new(JOURNAL))?;
    serde_json::from_slice(&bytes).map(Some).map_err(error)
}

fn clear(vault: &Path, folder: &Path, path: &Path) -> Result<()> {
    if present(&folder.join(path)) {
        fs::rename(folder.join(path), kept(vault, "after", path)?).map_err(error)?;
    }
    Ok(())
}

fn restore(vault: &Path) -> Result<()> {
    let Some(journal) = journal(vault)? else {
        return Ok(());
    };
    let folder = &journal.folder;
    if identity(folder)? != journal.identity {
        return Err(error("The original folder was replaced meanwhile"));
    }
    for entry in journal.repository.iter().flat_map(|it| &it.references) {
        let now = tracking::commit(folder, &entry.name)?;
        if now != entry.before && now.as_ref() != Some(&entry.after) {
            return Err(error(format!("{} was changed meanwhile", entry.name)));
        }
    }
    for change in journal.changes.iter().filter(|it| it.after.is_some()) {
        let placed = !present(&vault.join("placed").join(&change.path));
        if placed && shape(folder, &change.path).is_ok_and(|now| now == change.after) {
            fs::remove_file(folder.join(&change.path)).map_err(error)?;
        }
    }
    for name in journal.created.iter().rev() {
        let _ = fs::remove_dir(folder.join(name));
    }
    for (name, mode) in &journal.emptied {
        let target = folder.join(name);
        if !fs::symlink_metadata(&target).is_ok_and(|found| found.is_dir()) {
            clear(vault, folder, name)?;
            fs::create_dir(&target).map_err(error)?;
            fs::set_permissions(&target, fs::Permissions::from_mode(*mode)).map_err(error)?;
        }
    }
    for change in journal.changes.iter().filter(|it| it.before.is_some()) {
        let aside = vault.join("before").join(&change.path);
        if present(&aside) {
            clear(vault, folder, &change.path)?;
            place(&aside, &folder.join(&change.path))?;
        }
    }
    match &journal.repository {
        Some(repository) => turn_back(vault, folder, repository),
        None => Ok(()),
    }
}

pub fn landed(vault: &Path) -> Result<Option<PathBuf>> {
    if !present(&vault.join(LANDED)) || present(&vault.join(PUT_BACK)) {
        return Ok(None);
    }
    Ok(journal(vault)?.map(|journal| journal.folder))
}

pub fn land(
    vault: &Path,
    left: &Left<'_>,
    arriving: &Arriving<'_>,
) -> Result<std::result::Result<(), String>> {
    land_with(vault, left, arriving, &mut || Ok(()))
}

pub(super) fn land_with(
    vault: &Path,
    left: &Left<'_>,
    arriving: &Arriving<'_>,
    step: Step,
) -> Result<std::result::Result<(), String>> {
    let _held = arrival::hold(vault)?;
    if present(&vault.join(CALLED_OFF)) {
        return Err(error("this move was called off before the session arrived"));
    }
    if present(&vault.join(PUT_BACK)) {
        let reason = session::read(vault, Path::new(PUT_BACK))?;
        return Ok(Err(String::from_utf8_lossy(&reason).into()));
    }
    if present(&vault.join(LANDED)) {
        return Ok(Ok(()));
    }
    let outcome = if present(&vault.join(JOURNAL)) {
        Err(error("was being updated when Airship stopped"))
    } else {
        let arrived = load(arriving.bundle)?;
        plan(vault, left, arriving, &arrived).and_then(|journal| {
            let bytes = serde_json::to_vec(&journal).map_err(error)?;
            arrival::write(vault, Path::new(JOURNAL), &bytes)?;
            bring(vault, &journal, arriving.bundle, &arrived, step)
        })
    };
    let Err(failure) = outcome else {
        return Ok(Ok(()));
    };
    restore(vault)?;
    arrival::write(vault, Path::new(PUT_BACK), failure.message.as_bytes())?;
    Ok(Err(failure.message))
}

pub fn undo(vault: &Path) -> Result<()> {
    let _held = arrival::hold(vault)?;
    if !present(&vault.join(CALLED_OFF)) {
        arrival::write(vault, Path::new(CALLED_OFF), b"")?;
    }
    if present(&vault.join(PUT_BACK)) {
        return Ok(());
    }
    restore(vault)?;
    arrival::write(vault, Path::new(PUT_BACK), b"")
}
