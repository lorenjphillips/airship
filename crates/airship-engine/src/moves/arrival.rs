use super::session::{self, error};
use crate::runtimes::AdapterError;
use airship_protocol::ipc::bulk::Content;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, AdapterError>;

const JOURNAL: &str = "journal.json";
pub(super) const CALLED_OFF: &str = "called-off";
pub(super) const PUT_BACK: &str = "put-back";
const NAMED: &str = "named.json";

pub struct Place<'a> {
    pub config: &'a Path,
    pub cwd: &'a Path,
    pub same_host: bool,
}

#[derive(Clone, Debug)]
pub struct Arriving {
    pub path: PathBuf,
    pub content: Option<Content>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Placed {
    path: PathBuf,
    before: Option<Content>,
    after: Option<Content>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    root: PathBuf,
    files: Vec<Placed>,
}

fn open(root: &Path, path: &Path) -> Result<Option<File>> {
    session::relative(path)?;
    let path = root.join(path);
    match fs::symlink_metadata(&path) {
        Err(failure) if failure.kind() == ErrorKind::NotFound => return Ok(None),
        Err(failure) => return Err(error(failure)),
        Ok(metadata) if !metadata.is_file() => {
            return Err(error("destination session file is not regular"));
        }
        Ok(_) => {}
    }
    if path.canonicalize().map_err(error)? != path {
        return Err(error("session path follows a symlink"));
    }
    OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
        .map(Some)
        .map_err(error)
}

pub fn content(root: &Path, path: &Path) -> Result<Option<Content>> {
    open(root, path)?
        .map(|mut file| Content::read(&mut file, u64::MAX).map_err(error))
        .transpose()
}

pub fn head(root: &Path, path: &Path, bytes: u64) -> Result<Option<Content>> {
    open(root, path)?
        .map(|file| Content::read(&mut file.take(bytes), u64::MAX).map_err(error))
        .transpose()
}

#[derive(Debug, Serialize, Deserialize)]
struct Named {
    root: PathBuf,
    path: PathBuf,
    id: String,
    before: Option<String>,
    after: String,
}

fn identity(path: &Path) -> Result<Option<(u64, u64)>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some((metadata.dev(), metadata.ino()))),
        Err(failure) if failure.kind() == ErrorKind::NotFound => Ok(None),
        Err(failure) => Err(error(failure)),
    }
}

fn same_file(left: &Path, right: &Path) -> Result<bool> {
    let left = identity(left)?;
    Ok(left.is_some() && left == identity(right)?)
}

fn still_placed(target: &Path, mark: &Path) -> Result<bool> {
    Ok(identity(target)?
        .zip(identity(mark)?)
        .is_some_and(|(target, mark)| target == mark || target.0 != mark.0))
}

fn folder(root: &Path, path: &Path) -> Result<PathBuf> {
    match path.parent().filter(|path| !path.as_os_str().is_empty()) {
        Some(parent) => session::directory(root, parent),
        None => Ok(root.into()),
    }
}

fn settle(folder: &Path) -> Result<()> {
    File::open(folder)
        .and_then(|folder| folder.sync_all())
        .map_err(error)
}

fn create(path: &Path, bytes: &[u8]) -> Result<()> {
    match fs::remove_file(path) {
        Err(failure) if failure.kind() != ErrorKind::NotFound => return Err(error(failure)),
        _ => {}
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
        .map_err(error)?;
    file.write_all(bytes).map_err(error)?;
    file.sync_all().map_err(error)
}

fn swap(root: &Path, path: &Path, fill: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    session::relative(path)?;
    let folder = folder(root, path)?;
    let mut name = std::ffi::OsString::from(".");
    name.push(
        path.file_name()
            .ok_or_else(|| error("session name missing"))?,
    );
    name.push(".arriving");
    let staged = folder.join(name);
    fill(&staged)?;
    fs::rename(&staged, root.join(path)).map_err(error)?;
    settle(&folder)
}

pub(super) fn write(root: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    swap(root, path, |staged| create(staged, bytes))
}

fn keep(root: &Path, path: &Path, vault: &Path, kind: &str) -> Result<()> {
    let kept = Path::new(kind).join(path);
    let folder = folder(vault, &kept)?;
    let target = vault.join(&kept);
    if same_file(&root.join(path), &target)? {
        return Ok(());
    }
    if fs::hard_link(root.join(path), &target).is_err() {
        write(vault, &kept, &session::read(root, path)?)?;
    }
    settle(&folder)
}

fn journal(vault: &Path) -> Result<Option<Journal>> {
    if !vault.join(JOURNAL).try_exists().map_err(error)? {
        return Ok(None);
    }
    serde_json::from_slice(&session::read(vault, Path::new(JOURNAL))?)
        .map(Some)
        .map_err(error)
}

pub(super) fn hold(vault: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(vault.join("lock"))
        .map_err(error)?;
    file.lock().map_err(error)?;
    Ok(file)
}

pub fn place(
    vault: &Path,
    root: &Path,
    arriving: &[Arriving],
    load: impl Fn(usize) -> Result<Vec<u8>>,
) -> Result<()> {
    if arriving.is_empty() {
        return Ok(());
    }
    let _held = hold(vault)?;
    if vault.join(CALLED_OFF).try_exists().map_err(error)? {
        return Err(error("this move was called off before the session arrived"));
    }
    let journal = match journal(vault)? {
        Some(journal) => {
            let same =
                journal.root == root
                    && journal.files.len() == arriving.len()
                    && journal.files.iter().zip(arriving).all(|(placed, file)| {
                        placed.path == file.path && placed.after == file.content
                    });
            if !same {
                return Err(error("files already placed for this move differ"));
            }
            journal
        }
        None => {
            let files = arriving
                .iter()
                .map(|file| {
                    Ok(Placed {
                        path: file.path.clone(),
                        before: content(root, &file.path)?,
                        after: file.content.clone(),
                    })
                })
                .collect::<Result<_>>()?;
            let journal = Journal {
                root: root.into(),
                files,
            };
            let bytes = serde_json::to_vec(&journal).map_err(error)?;
            write(vault, Path::new(JOURNAL), &bytes)?;
            journal
        }
    };
    for (index, file) in journal.files.iter().enumerate() {
        let target = root.join(&file.path);
        let kept = vault.join("before").join(&file.path);
        let current = content(root, &file.path)?;
        let settled = current == file.after
            && (file.before.is_none()
                || file.before != file.after
                || kept.exists() && !same_file(&target, &kept)?);
        if settled {
            continue;
        }
        if current != file.before {
            return Err(error(
                "a destination file changed while the session was arriving",
            ));
        }
        if file.before.is_some() {
            keep(root, &file.path, vault, "before")?;
        }
        let Some(after) = &file.after else {
            fs::remove_file(&target).map_err(error)?;
            settle(&folder(root, &file.path)?)?;
            continue;
        };
        let bytes = load(index)?;
        if Content::of(&bytes) != *after {
            return Err(error("session digest mismatch"));
        }
        let mark = Path::new("placed").join(&file.path);
        folder(vault, &mark)?;
        let mark = vault.join(mark);
        create(&mark, &bytes)?;
        swap(root, &file.path, |staged| {
            let _ = fs::remove_file(staged);
            fs::hard_link(&mark, staged).or_else(|_| create(staged, &bytes))
        })?;
    }
    Ok(())
}

pub fn undo(vault: &Path, ran: bool) -> Result<()> {
    let _held = hold(vault)?;
    let mut outcome = if vault.join(CALLED_OFF).try_exists().map_err(error)? {
        Ok(())
    } else {
        write(vault, Path::new(CALLED_OFF), b"")
    };
    if vault.join(PUT_BACK).try_exists().map_err(error)? {
        return outcome;
    }
    let journal = journal(vault)?.unwrap_or_default();
    let mut owned = true;
    for file in &journal.files {
        outcome = outcome.and(
            put_back(vault, &journal.root, file, ran).map(|restored| owned = owned && restored),
        );
    }
    if owned {
        outcome = outcome.and(name_back(vault));
    }
    outcome?;
    write(vault, Path::new(PUT_BACK), b"")
}

fn latest(root: &Path, path: &Path, id: &str) -> Result<Option<String>> {
    if !root.join(path).try_exists().map_err(error)? {
        return Ok(None);
    }
    let bytes = session::read(root, path)?;
    if !bytes.is_empty() && bytes.last() != Some(&b'\n') {
        return Err(error("session index has an incomplete native write"));
    }
    let mut latest = None;
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let row: Value = serde_json::from_slice(line).map_err(error)?;
        if row["id"].as_str() == Some(id) {
            latest = Some(line);
        }
    }
    latest
        .map(|line| String::from_utf8(line.to_vec()).map_err(error))
        .transpose()
}

fn same_row(left: Option<&str>, right: &str) -> Result<bool> {
    let row = |line: &str| serde_json::from_str::<Value>(line).map_err(error);
    Ok(left.map(row).transpose()? == Some(row(right)?))
}

fn append(root: &Path, path: &Path, line: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(root.join(path))
        .map_err(error)?;
    let line = format!("{line}\n");
    if file.write(line.as_bytes()).map_err(error)? != line.len() {
        return Err(error("session index append outcome is unknown"));
    }
    file.sync_all().map_err(error)
}

pub fn name(vault: &Path, root: &Path, path: &Path, id: &str, line: &str) -> Result<()> {
    let _held = hold(vault)?;
    if vault.join(CALLED_OFF).try_exists().map_err(error)? {
        return Err(error("this move was called off before the session arrived"));
    }
    let row: Value = serde_json::from_str(line).map_err(error)?;
    if line.contains(['\n', '\r']) || row["id"].as_str() != Some(id) {
        return Err(error("session index identity mismatch"));
    }
    let before = latest(root, path, id)?;
    if same_row(before.as_deref(), line)? {
        return Ok(());
    }
    let named = Named {
        root: root.into(),
        path: path.into(),
        id: id.into(),
        before,
        after: line.into(),
    };
    let bytes = serde_json::to_vec(&named).map_err(error)?;
    write(vault, Path::new(NAMED), &bytes)?;
    append(root, path, line)
}

fn name_back(vault: &Path) -> Result<()> {
    if !vault.join(NAMED).try_exists().map_err(error)? {
        return Ok(());
    }
    let named: Named =
        serde_json::from_slice(&session::read(vault, Path::new(NAMED))?).map_err(error)?;
    let current = latest(&named.root, &named.path, &named.id)?;
    match &named.before {
        Some(before) if same_row(current.as_deref(), &named.after)? => {
            append(&named.root, &named.path, before)
        }
        _ => Ok(()),
    }
}

fn put_back(vault: &Path, root: &Path, file: &Placed, ran: bool) -> Result<bool> {
    let target = root.join(&file.path);
    let kept = Path::new("before").join(&file.path);
    let set_aside = vault.join(&kept).try_exists().map_err(error)?;
    if file.before.is_some() && !set_aside {
        return Ok(true);
    }
    let current = content(root, &file.path)?;
    let untouched = current == file.after
        && (current.is_none() || still_placed(&target, &vault.join("placed").join(&file.path))?);
    if !ran && !untouched {
        return Ok(false);
    }
    if current.is_some() && current != file.before && current != file.after {
        keep(root, &file.path, vault, "after")?;
    }
    if set_aside {
        if fs::rename(vault.join(&kept), &target).is_err() {
            write(root, &file.path, &session::read(vault, &kept)?)?;
            fs::remove_file(vault.join(&kept)).map_err(error)?;
        }
        return settle(&folder(root, &file.path)?).map(|()| true);
    }
    if current.is_some() {
        fs::remove_file(&target).map_err(error)?;
        let mut parent = target.parent();
        while let Some(folder) = parent.filter(|folder| *folder != root) {
            if fs::remove_dir(folder).is_err() {
                break;
            }
            parent = folder.parent();
        }
        if let Some(folder) = parent {
            settle(folder)?;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
