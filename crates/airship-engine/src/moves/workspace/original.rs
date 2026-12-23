mod repository;

use super::{
    Manifest, Result, bundle_digest, carried_paths, git, load, repository_root,
    session::{self, error},
    verify, words,
};
use crate::moves::{
    arrival::{self, CALLED_OFF, PUT_BACK},
    landing,
};
use airship_protocol::ipc::bulk::Content;
use repository::{AFTER, BEFORE, Repository};
use rustix::fs::{AtFlags, Mode, RenameFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::{self, File},
    io::ErrorKind,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
};

pub const FOLDER: &str = "original";
const JOURNAL: &str = "journal.json";
const LANDED: &str = "landed";
const CHANGES: usize = 20_000;

type Step<'a> = &'a mut dyn FnMut() -> Result<()>;
type InUse<'a> = &'a dyn Fn(&Path) -> Result<bool>;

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
struct Journal {
    folder: PathBuf,
    inode: u64,
    changes: Vec<Change>,
    emptied: BTreeMap<PathBuf, u32>,
    created: BTreeSet<PathBuf>,
    repository: Option<Repository>,
}

struct Side {
    path: PathBuf,
    root: File,
}

impl Side {
    fn open(path: PathBuf) -> Result<Self> {
        let root = landing::directory_handle(&path)?;
        Ok(Self { path, root })
    }

    fn vault(vault: &Path, name: &str) -> Result<Self> {
        Self::open(session::directory(vault, Path::new(name))?)
    }

    fn identity(&self) -> Result<(u64, u64)> {
        let found = self.root.metadata().map_err(error)?;
        Ok((found.dev(), found.ino()))
    }

    fn within<'p>(&self, path: &'p Path) -> Result<(File, &'p OsStr)> {
        let parts = path.parent().zip(path.file_name());
        let found = parts.map(|(parent, name)| (landing::descend(&self.root, parent), name));
        match found {
            Some((Ok(parent), name)) => Ok((parent, name)),
            _ => Err(error(format!("cannot reach {}", path.display()))),
        }
    }

    fn inode(&self, path: &Path) -> Option<(rustix::fs::Dev, u64)> {
        let (parent, name) = self.within(path).ok()?;
        let found = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        Some((found.st_dev, found.st_ino))
    }

    fn has(&self, path: &Path) -> bool {
        self.inode(path).is_some()
    }

    fn give(&self, path: &Path, to: &Self) -> Result<()> {
        self.pass(path, to, RenameFlags::NOREPLACE)
    }

    fn pass(&self, path: &Path, to: &Self, flags: RenameFlags) -> Result<()> {
        let ((from, name), (to, _)) = (self.within(path)?, to.within(path)?);
        rustix::fs::renameat_with(from, name, to, name, flags)
            .map_err(|failure| error(format!("cannot take {}: {failure}", path.display())))
    }

    fn make(&self, folder: &Path, mode: u32) -> Result<()> {
        let (parent, name) = self.within(folder)?;
        match rustix::fs::mkdirat(parent, name, Mode::RWXU) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(failure) => return Err(error(failure)),
        }
        landing::descend(&self.root, folder)?
            .set_permissions(fs::Permissions::from_mode(mode))
            .map_err(error)
    }

    fn remove_empty(&self, folder: &Path) -> Result<()> {
        let (parent, name) = self.within(folder)?;
        rustix::fs::unlinkat(parent, name, AtFlags::REMOVEDIR).map_err(error)
    }
}

impl Journal {
    fn read(vault: &Path) -> Result<Option<Self>> {
        if !present(&vault.join(JOURNAL)) {
            return Ok(None);
        }
        let bytes = session::read(vault, Path::new(JOURNAL))?;
        serde_json::from_slice(&bytes).map(Some).map_err(error)
    }

    fn open(&self, vault: &Path) -> Result<Side> {
        let folder = Side::open(self.folder.clone())
            .map_err(|failure| error(format!("cannot be opened: {}", failure.message)))?;
        let disk = fs::symlink_metadata(vault).map_err(error)?.dev();
        if folder.identity()? != (disk, self.inode) {
            return Err(error("was replaced by another folder meanwhile"));
        }
        Ok(folder)
    }

    fn restore(&self, vault: &Path, step: Step) -> Result<()> {
        let folder = self.open(vault)?;
        if let Some(repository) = &self.repository {
            repository.hold(vault, &self.folder, BEFORE)?;
        }
        put_back(vault, self, &folder, step)?;
        match &self.repository {
            Some(repository) => repository.turn(vault, &self.folder, BEFORE, step),
            None => Ok(()),
        }
    }

    fn replaced(&self) -> impl Iterator<Item = &Change> {
        self.changes.iter().filter(|it| it.before.is_some())
    }

    fn brought(&self) -> impl Iterator<Item = &Change> {
        self.changes.iter().filter(|it| it.after.is_some())
    }
}

fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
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

fn carried(manifest: &Manifest) -> impl Iterator<Item = &PathBuf> {
    let deleted = manifest.delta.iter().flat_map(|delta| &delta.deleted);
    let entries = manifest.entries.iter().map(|entry| &entry.path);
    entries.chain(deleted)
}

fn above(path: &Path) -> impl Iterator<Item = &Path> {
    let folders = path.ancestors().skip(1);
    folders.filter(|folder| !folder.as_os_str().is_empty())
}

pub fn unchanged(left: &Left<'_>) -> Result<Manifest> {
    let (folder, bundle) = (left.folder, left.bundle);
    let disk = |path: &Path| fs::symlink_metadata(path).ok().map(|found| found.dev());
    let copy = "cannot be compared, because the copy kept when the session left is";
    let here = disk(folder).ok_or_else(|| error("no longer exists"))?;
    if folder.canonicalize().ok().as_deref() != Some(folder) {
        return Err(error("is reached through a link"));
    }
    if here != disk(bundle).ok_or_else(|| error(format!("{copy} gone")))? {
        return Err(error("is on another disk"));
    }
    if bundle_digest(bundle).ok().as_deref() != Some(left.digest) {
        return Err(error(format!("{copy} damaged")));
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

fn compare(
    folder: &Path,
    left: &Manifest,
    prepared: &Path,
    arrived: &Manifest,
) -> Result<Vec<Change>> {
    let (here, there) = (listed(folder, left)?, listed(prepared, arrived)?);
    let entries: BTreeSet<_> = left.entries.iter().map(|entry| &entry.path).collect();
    let tracked = here.keys().chain(there.keys());
    let differ = tracked.filter(|path| here.get(*path) != there.get(*path));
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

fn plan(
    vault: &Path,
    left: &Left<'_>,
    arriving: &Arriving<'_>,
    arrived: &Manifest,
) -> Result<Journal> {
    let manifest = unchanged(left)?;
    let folder = Side::open(left.folder.into())?;
    let mut journal = Journal {
        inode: folder.identity()?.1,
        changes: compare(&folder.path, &manifest, arriving.prepared, arrived)?,
        repository: repository::plan(vault, &folder.path, &manifest, arriving, arrived)?,
        emptied: BTreeMap::new(),
        created: BTreeSet::new(),
        folder: folder.path,
    };
    for change in &journal.changes {
        for name in above(&change.path) {
            let found = fs::symlink_metadata(journal.folder.join(name)).ok();
            match found.filter(fs::Metadata::is_dir) {
                Some(found) if change.before.is_some() => {
                    journal.emptied.insert(name.into(), found.mode() & 0o7777);
                }
                None if change.after.is_some() => {
                    journal.created.insert(name.into());
                }
                _ => {}
            }
        }
    }
    stage(vault, &journal, arriving.prepared)?;
    verify(left.folder, &manifest).map_err(|_| error("changed while the session was arriving"))?;
    Ok(journal)
}

fn emptied(vault: &Path, name: &str) -> Result<PathBuf> {
    if present(&vault.join(name)) {
        fs::remove_dir_all(vault.join(name)).map_err(error)?;
    }
    session::directory(vault, Path::new(name))
}

fn stage(vault: &Path, journal: &Journal, prepared: &Path) -> Result<()> {
    let usual = fs::symlink_metadata(&journal.folder).map_err(error)?.mode();
    emptied(vault, "placed")?;
    let room = |side: &str, path: &Path| {
        let target = Path::new(side).join(path);
        session::directory(vault, target.parent().unwrap_or(Path::new(side)))
            .map(|_| vault.join(&target))
    };
    for change in journal.replaced() {
        room("before", &change.path)?;
    }
    for change in journal.brought() {
        let new = room("placed", &change.path)?;
        if let Some(link) = change.after.as_ref().and_then(|after| after.link.as_ref()) {
            symlink(link, &new).map_err(error)?;
            continue;
        }
        fs::copy(prepared.join(&change.path), &new).map_err(error)?;
        let old = fs::symlink_metadata(journal.folder.join(&change.path)).ok();
        let old = old.filter(fs::Metadata::is_file);
        let mode = old.map_or(usual, |old| old.mode()) & 0o666;
        let runs = change.after.as_ref().is_some_and(|after| after.executable);
        let mode = if runs {
            mode | (mode & 0o444) >> 2
        } else {
            mode
        };
        fs::set_permissions(&new, fs::Permissions::from_mode(mode)).map_err(error)?;
    }
    Ok(())
}

fn bring(vault: &Path, journal: &Journal, arrived: &Manifest, step: Step) -> Result<()> {
    let folder = journal.open(vault)?;
    if let Some(repository) = &journal.repository {
        repository.advance(vault, &journal.folder, step)?;
    }
    let (before, placed) = (Side::vault(vault, "before")?, Side::vault(vault, "placed")?);
    for change in journal.replaced() {
        step()?;
        folder.give(&change.path, &before)?;
        if shape(&before.path, &change.path)? != change.before {
            return Err(error("changed while the session was arriving"));
        }
    }
    let needed: BTreeSet<_> = journal.brought().flat_map(|it| above(&it.path)).collect();
    for name in journal.emptied.keys().rev() {
        if !needed.contains(name.as_path()) {
            let _ = folder.remove_empty(name);
        }
    }
    let usual = folder.root.metadata().map_err(error)?.mode() & 0o7777;
    for name in &journal.created {
        step()?;
        folder.make(name, usual)?;
    }
    for change in journal.brought() {
        step()?;
        placed.give(&change.path, &folder)?;
    }
    if let Some(repository) = &journal.repository {
        repository.turn(vault, &journal.folder, AFTER, step)?;
    }
    step()?;
    verify(&journal.folder, arrived)
}

fn restore(vault: &Path, step: Step) -> Result<()> {
    let Some(journal) = Journal::read(vault)? else {
        return Ok(());
    };
    journal.restore(vault, step).map_err(|failure| {
        if let Some(repository) = &journal.repository {
            let _ = repository.release(vault);
        }
        let folder = journal.folder.display();
        error(format!(
            "{folder} could not be put back: it {}",
            failure.message
        ))
    })
}

fn put_back(vault: &Path, journal: &Journal, folder: &Side, step: Step) -> Result<()> {
    let (before, placed) = (Side::vault(vault, "before")?, Side::vault(vault, "placed")?);
    let later = format!("after/{}", crate::operations::random_hex(8).map_err(error)?);
    let later = Side::vault(vault, &later)?;
    let keep = |path: &Path, from: &Side| -> Result<()> {
        if let Some(parent) = above(path).next() {
            session::directory(&later.path, parent)?;
        }
        from.give(path, &later)
    };
    for change in journal.brought() {
        let path = &change.path;
        let ours = !placed.has(path) && (change.before.is_none() || before.has(path));
        step()?;
        if ours && folder.has(path) {
            folder.give(path, &placed)?;
        }
        step()?;
        let as_brought = || shape(&placed.path, path).is_ok_and(|now| now == change.after);
        if placed.has(path) && !as_brought() {
            keep(path, &placed)?;
        }
    }
    for name in journal.created.iter().rev() {
        step()?;
        let _ = folder.remove_empty(name);
    }
    let waiting = || journal.replaced().filter(|it| before.has(&it.path));
    let needed: BTreeSet<_> = waiting().flat_map(|it| above(&it.path)).collect();
    let emptied = journal.emptied.iter();
    for (name, mode) in emptied.filter(|it| needed.contains(it.0.as_path())) {
        step()?;
        if folder.has(name) && landing::descend(&folder.root, name).is_err() {
            keep(name, folder)?;
        }
        folder.make(name, *mode)?;
    }
    for change in waiting() {
        if folder.has(&change.path) {
            keep(&change.path, folder)?;
        }
        step()?;
        before.give(&change.path, folder)?;
    }
    Ok(())
}

pub fn stands(vault: &Path) -> bool {
    present(&vault.join(LANDED)) && !present(&vault.join(PUT_BACK))
}

pub fn landed(vault: &Path) -> Result<Option<PathBuf>> {
    let Some(journal) = Journal::read(vault)?.filter(|_| stands(vault)) else {
        return Ok(None);
    };
    if let Err(failure) = journal.open(vault) {
        let folder = journal.folder.display();
        return Err(error(format!("{folder} {}", failure.message)));
    }
    Ok(Some(journal.folder))
}

pub fn intact(vault: &Path) -> Result<bool> {
    let changes = Journal::read(vault)?.map(|journal| journal.changes);
    for change in changes.iter().flatten() {
        let sides = [("before", &change.before), ("placed", &change.after)];
        for (side, kept) in sides {
            let now = shape(&vault.join(side), &change.path)?;
            if now.is_some() && now != *kept {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub fn recover(vault: &Path) -> Result<()> {
    if present(&vault.join(JOURNAL)) {
        let _held = arrival::hold(vault)?;
        finish(vault, &mut || Ok(()))?;
    }
    Ok(())
}

fn finish(vault: &Path, step: Step) -> Result<()> {
    let ended = [LANDED, PUT_BACK].map(|name| present(&vault.join(name)));
    if !present(&vault.join(JOURNAL)) || ended.contains(&true) {
        return Ok(());
    }
    restore(vault, step)?;
    let reason = b"was being updated when Airship stopped";
    arrival::write(vault, Path::new(PUT_BACK), reason)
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
    finish(vault, step)?;
    if present(&vault.join(PUT_BACK)) {
        let reason = session::read(vault, Path::new(PUT_BACK))?;
        return Ok(Err(String::from_utf8_lossy(&reason).into()));
    }
    if present(&vault.join(LANDED)) {
        return Ok(Ok(()));
    }
    let arrived = load(arriving.bundle)?;
    let outcome = plan(vault, left, arriving, &arrived).and_then(|journal| {
        let bytes = serde_json::to_vec(&journal).map_err(error)?;
        arrival::write(vault, Path::new(JOURNAL), &bytes)?;
        if let Some(repository) = &journal.repository
            && let Err(busy) = repository.hold(vault, &journal.folder, AFTER)
        {
            fs::remove_file(vault.join(JOURNAL)).map_err(error)?;
            return Err(busy);
        }
        bring(vault, &journal, &arrived, step)?;
        arrival::write(vault, Path::new(LANDED), b"")
    });
    let Err(failure) = outcome else {
        return Ok(Ok(()));
    };
    restore(vault, step)?;
    arrival::write(vault, Path::new(PUT_BACK), failure.message.as_bytes())?;
    Ok(Err(failure.message))
}

pub fn undo(vault: &Path, in_use: InUse) -> Result<()> {
    let _held = arrival::hold(vault)?;
    if !present(&vault.join(CALLED_OFF)) {
        arrival::write(vault, Path::new(CALLED_OFF), b"")?;
    }
    if present(&vault.join(PUT_BACK)) {
        return Ok(());
    }
    if let Some(Journal { folder, .. }) = Journal::read(vault)?.filter(|_| stands(vault))
        && in_use(&folder)?
    {
        let folder = folder.display();
        return Err(error(format!(
            "{folder} could not be put back: it is used by another session"
        )));
    }
    restore(vault, &mut || Ok(()))?;
    arrival::write(vault, Path::new(PUT_BACK), b"")
}
