use crate::storage::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    pub format: u32,
    pub home_identity: String,
    pub engine: String,
    pub migration_epoch: u64,
    pub generation: String,
}

pub(crate) fn home_identity(home: &Path) -> Result<String> {
    let metadata = fs::symlink_metadata(home)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(Error::MigrationRequired);
    }
    Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
}

pub(crate) fn read(home: &Path, relative: &str, uid: u32) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(home) {
        Ok(metadata)
            if metadata.is_dir() && !metadata.file_type().is_symlink() && metadata.uid() == uid => {
        }
        Ok(_) => return Err(Error::MigrationRequired),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let path = home.join(relative);
    let mut parent = path.parent();
    while let Some(directory) = parent.filter(|directory| *directory != home) {
        let metadata = fs::symlink_metadata(directory)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() || metadata.uid() != uid {
            return Err(Error::MigrationRequired);
        }
        parent = directory.parent();
    }
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.nlink() != 1
        || metadata.uid() != uid
        || metadata.mode() & 0o077 != 0
        || metadata.len() > 1024 * 1024
    {
        return Err(Error::MigrationRequired);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)?;
    let same = |other: &fs::Metadata| {
        metadata.dev() == other.dev()
            && metadata.ino() == other.ino()
            && metadata.len() == other.len()
            && metadata.mtime() == other.mtime()
            && metadata.mtime_nsec() == other.mtime_nsec()
            && metadata.ctime() == other.ctime()
            && metadata.ctime_nsec() == other.ctime_nsec()
    };
    if !same(&file.metadata()?) {
        return Err(Error::MigrationRequired);
    }
    let mut bytes = Vec::new();
    (&file).take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != metadata.len()
        || !same(&file.metadata()?)
        || !same(&fs::symlink_metadata(path)?)
    {
        return Err(Error::MigrationRequired);
    }
    Ok(Some(bytes))
}

pub fn load(home: &Path, uid: u32) -> Result<Option<Selector>> {
    let Some(bytes) = read(home, "engine.json", uid)? else {
        return Ok(None);
    };
    let selector: Selector = serde_json::from_slice(&bytes)?;
    if selector.format != 1
        || selector.home_identity != home_identity(home)?
        || !["legacy", "migrating", "rust"].contains(&selector.engine.as_str())
        || selector.generation.len() != 32
        || !selector
            .generation
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(Error::MigrationRequired);
    }
    Ok(Some(selector))
}

pub(crate) fn publish(home: &Path, relative: &str, bytes: &[u8]) -> Result<()> {
    let destination = home.join(relative);
    let parent = destination.parent().ok_or(Error::MigrationRequired)?;
    let temporary = parent.join(format!(".migration-{}", crate::operations::random_hex(16)?));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, &destination)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

pub(crate) fn save(home: &Path, selector: &Selector) -> Result<()> {
    publish(home, "engine.json", &serde_json::to_vec(selector)?)
}

pub fn admission(home: &Path, uid: u32) -> Result<Option<Selector>> {
    let selector = load(home, uid)?;
    if let Some(selector) = &selector {
        if selector.engine != "rust"
            || !crate::storage::migration_accepted(home, uid, Some(selector))?
        {
            return Err(Error::MigrationRequired);
        }
    } else {
        for relative in ["install.json", "repos.json"] {
            if fs::symlink_metadata(home.join(relative)).is_ok() {
                return Err(Error::MigrationRequired);
            }
        }
        for relative in [
            "state",
            "units",
            "decisions",
            "history",
            "transcripts",
            "moves",
            "jobs",
        ] {
            match fs::symlink_metadata(home.join(relative)) {
                Ok(metadata)
                    if !metadata.is_dir()
                        || metadata.file_type().is_symlink()
                        || metadata.uid() != uid =>
                {
                    return Err(Error::MigrationRequired);
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            }
            match fs::read_dir(home.join(relative)) {
                Ok(mut entries) => {
                    if entries.next().is_some() {
                        return Err(Error::MigrationRequired);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(selector)
}
