use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    OwnerBusy,
    InvalidPath,
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Io(_) => "home path IO failure",
            Self::OwnerBusy => "home already has an owner",
            Self::InvalidPath => "home path ownership or type is invalid",
        })
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug)]
pub struct Paths {
    home: PathBuf,
    owner_uid: u32,
}

impl Paths {
    pub fn from_env(default_home: &Path, owner_uid: u32) -> Result<Self> {
        Self::resolve(
            &std::env::var_os("AIRSHIP_HOME")
                .map_or_else(|| default_home.to_owned(), PathBuf::from),
            owner_uid,
        )
    }

    pub fn resolve(home: &Path, owner_uid: u32) -> Result<Self> {
        if !home.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(home)?;
        }
        let home = home.canonicalize()?;
        private_directory(&home, owner_uid)?;
        for name in ["run", "state"] {
            private_directory(&home.join(name), owner_uid)?;
        }
        Ok(Self { home, owner_uid })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn database(&self) -> PathBuf {
        self.home.join("state/control.sqlite3")
    }

    pub(crate) fn wal(&self) -> PathBuf {
        self.database_sidecar("-wal")
    }

    fn database_sidecar(&self, suffix: &str) -> PathBuf {
        let mut path = self.database().into_os_string();
        path.push(suffix);
        PathBuf::from(path)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        for path in [&self.home, &self.home.join("run"), &self.home.join("state")] {
            let metadata = fs::symlink_metadata(path)?;
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || metadata.uid() != self.owner_uid
                || metadata.mode() & 0o077 != 0
            {
                return Err(Error::InvalidPath);
            }
        }
        Ok(())
    }

    pub(crate) fn prepare_database(&self) -> Result<()> {
        self.validate()?;
        private_file(&self.database(), self.owner_uid)?;
        for suffix in ["-wal", "-shm"] {
            let path = self.database_sidecar(suffix);
            if path.try_exists()? {
                private_file(&path, self.owner_uid)?;
            }
        }
        Ok(())
    }

    pub fn acquire_owner(&self) -> Result<OwnerLock> {
        self.validate()?;
        let file = private_file(&self.home.join("run/owner.lock"), self.owner_uid)?;
        match file.try_lock() {
            Ok(()) => Ok(OwnerLock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(Error::OwnerBusy),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

pub struct OwnerLock {
    _file: File,
}

fn private_directory(path: &Path, uid: u32) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() || metadata.uid() != uid {
        return Err(Error::InvalidPath);
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn private_file(path: &Path, uid: u32) -> Result<File> {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && (!metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != uid
            || metadata.nlink() != 1)
    {
        return Err(Error::InvalidPath);
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if opened.uid() != uid
        || opened.ino() != named.ino()
        || opened.dev() != named.dev()
        || named.file_type().is_symlink()
        || opened.nlink() != 1
    {
        return Err(Error::InvalidPath);
    }
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}
