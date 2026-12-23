use super::{
    Result,
    git::Going,
    history::{self, BASE},
    session::{self, error},
};
use crate::{paths::FileLock, transport::move_scope::Chunk};
use airship_protocol::ipc::bulk::Content;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) const FOLDER: &str = "ahead";
const ARCHIVE: &str = "history.bundle";
const PARCEL: &str = "parcel.json";
const OUTCOME: &str = "outcome.json";
const LOCK: &str = "lock";
const MIB: u64 = 1024 * 1024;
const MOST: u64 = 16 * 1024 * MIB;
const SPARE: u64 = 1024 * MIB;
const LIMIT: Duration = Duration::from_secs(1800);
pub const PART: u64 = 4 * MIB;
pub const AFTER_THE_STOP: u64 = 100 * MIB;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parcel {
    pub content: Content,
    pub base: Vec<String>,
    pub tips: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Held(u64),
    Unpacking,
    Unpacked,
    Failed(String),
}

pub fn megabytes(bytes: u64) -> u64 {
    bytes.div_ceil(MIB)
}

pub fn fits(bytes: u64, free: u64) -> Result<()> {
    if bytes > MOST {
        return Err(error(format!(
            "the project's history is {} MB and at most {} MB can be copied",
            megabytes(bytes),
            megabytes(MOST)
        )));
    }
    let needed = bytes * 2 + SPARE;
    if needed > free {
        return Err(error(format!(
            "copying the project's history needs {} MB of free space and {} MB is free",
            megabytes(needed),
            megabytes(free)
        )));
    }
    Ok(())
}

pub fn free(folder: &Path) -> Result<u64> {
    let disk = nix::sys::statvfs::statvfs(folder).map_err(error)?;
    Ok(u64::from(disk.blocks_available()).saturating_mul(disk.fragment_size()))
}

fn room(folder: &Path, bytes: u64) -> Result<()> {
    fits(bytes, free(folder)?)
}

fn folder(moved: &Path) -> Result<PathBuf> {
    session::directory(moved, Path::new(FOLDER))
}

fn lock(folder: &Path) -> Result<Option<FileLock>> {
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(folder.join(LOCK))
        .map_err(error)?;
    match FileLock::try_lock(file) {
        Ok(lock) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(failure)) => Err(error(failure)),
    }
}

fn clear(folder: &Path) -> Result<()> {
    for entry in fs::read_dir(folder).map_err(error)? {
        let entry = entry.map_err(error)?;
        if entry.file_name() != LOCK {
            fs::remove_file(entry.path()).map_err(error)?;
        }
    }
    Ok(())
}

fn saved<T: DeserializeOwned>(folder: &Path, name: &str) -> Option<T> {
    let bytes = session::read(folder, Path::new(name)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn save(folder: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(error)?;
    session::put(folder, Path::new(name), &bytes).map(|_| ())
}

fn content(archive: &Path) -> Result<Content> {
    Content::read(&mut File::open(archive).map_err(error)?, MOST).map_err(error)
}

pub fn gather(moved: &Path, source: &Path, base: &[String], going: Going) -> Result<Parcel> {
    let folder = folder(moved)?;
    let archive = folder.join(ARCHIVE);
    if let Some(parcel) = saved::<Parcel>(&folder, PARCEL)
        && parcel.base == base
        && fs::metadata(&archive).is_ok_and(|file| file.len() == parcel.content.bytes)
    {
        return Ok(parcel);
    }
    clear(&folder)?;
    room(&folder, history::missing(source, base)?)?;
    let until = Instant::now() + LIMIT;
    let tips = history::bundle(source, &archive, base, &|| {
        going() && Instant::now() < until
    })?;
    let parcel = Parcel {
        content: content(&archive)?,
        base: base.into(),
        tips,
    };
    save(&folder, PARCEL, &parcel)?;
    Ok(parcel)
}

pub fn part(moved: &Path, parcel: &Parcel, offset: u64, most: u64) -> Result<Chunk> {
    let mut file = File::open(moved.join(FOLDER).join(ARCHIVE)).map_err(error)?;
    file.seek(SeekFrom::Start(offset)).map_err(error)?;
    let mut bytes = Vec::new();
    file.take(most).read_to_end(&mut bytes).map_err(error)?;
    Ok(Chunk {
        offset,
        total: parcel.content.bytes,
        sha256: crate::operations::hash(&bytes),
        bytes,
    })
}

pub fn accept(moved: &Path, parcel: &Parcel, part: Option<&Chunk>) -> Result<Stage> {
    parcel.content.validate(MOST).map_err(error)?;
    if !history::identities(&parcel.base, BASE) || !history::identities(&parcel.tips, BASE) {
        return Err(error("the source's list of commits is invalid"));
    }
    let folder = folder(moved)?;
    let Some(_lock) = lock(&folder)? else {
        return Ok(Stage::Unpacking);
    };
    if saved::<Parcel>(&folder, PARCEL).as_ref() != Some(parcel) {
        clear(&folder)?;
        if let Err(problem) = room(&folder, parcel.content.bytes) {
            return Ok(Stage::Failed(problem.message));
        }
        save(&folder, PARCEL, parcel)?;
    }
    if let Some(outcome) = saved(&folder, OUTCOME) {
        return Ok(outcome);
    }
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(folder.join(ARCHIVE))
        .map_err(error)?;
    let held = file.metadata().map_err(error)?.len();
    let Some(part) = part.filter(|part| part.offset == held) else {
        return Ok(Stage::Held(held));
    };
    let held = held + part.bytes.len() as u64;
    if held > parcel.content.bytes || crate::operations::hash(&part.bytes) != part.sha256 {
        return Err(error("a part of the project's history arrived damaged"));
    }
    file.write_all(&part.bytes).map_err(error)?;
    Ok(Stage::Held(held))
}

pub fn unpack(moved: &Path, parcel: &Parcel, going: Going) -> Result<()> {
    let folder = folder(moved)?;
    let archive = folder.join(ARCHIVE);
    let Some(_lock) = lock(&folder)? else {
        return Ok(());
    };
    if !archive.exists() || folder.join(OUTCOME).exists() {
        return Ok(());
    }
    let until = Instant::now() + LIMIT;
    let unpacked = content(&archive).and_then(|content| {
        if content != parcel.content {
            return Err(error("the project's history arrived damaged"));
        }
        history::fetch(
            &history::store(moved)?,
            Some(&archive),
            &parcel.base,
            &|| going() && Instant::now() < until,
        )
    });
    let outcome = match unpacked {
        Ok(()) => Stage::Unpacked,
        Err(_) if !going() => return Ok(()),
        Err(problem) => Stage::Failed(problem.message),
    };
    save(&folder, OUTCOME, &outcome)?;
    fs::remove_file(archive).map_err(error)
}

pub fn discard(moved: &Path) -> Result<()> {
    history::remove(moved, &[FOLDER])
}
