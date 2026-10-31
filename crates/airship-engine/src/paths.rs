use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    OwnerBusy,
    InvalidPath,
    Substituted,
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Io(_) => "home path IO failure",
            Self::OwnerBusy => "home already has an owner",
            Self::Substituted => "home path identity changed",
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

pub fn account_home() -> std::io::Result<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "destination home is unavailable",
        )
    })?;
    if !home.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "destination home must be absolute",
        ));
    }
    Ok(home)
}

pub fn working_directory(
    home: &Path,
    requested: Option<&str>,
    base: &Path,
) -> std::io::Result<PathBuf> {
    let path = if requested.is_none() {
        base.to_path_buf()
    } else if requested.is_some_and(|value| value.is_empty() || value == "~") {
        home.to_path_buf()
    } else if let Some(relative) = requested.and_then(|value| value.strip_prefix("~/")) {
        home.join(relative.trim_start_matches('/'))
    } else if requested.is_some_and(|value| value.starts_with('~')) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "use ~ for the destination account home or an absolute folder path",
        ));
    } else if Path::new(requested.unwrap_or_default()).is_absolute() {
        PathBuf::from(requested.unwrap_or_default())
    } else {
        base.join(requested.unwrap_or_default())
    };
    let path = path.canonicalize()?;
    if !path.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotADirectory,
            "working folder is not a directory",
        ));
    }
    Ok(path)
}

#[derive(Clone, Debug)]
pub struct Paths {
    home: PathBuf,
    owner_uid: u32,
    directories: [(u64, u64); 3],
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
        let directories = [home.clone(), home.join("run"), home.join("state")]
            .map(|path| fs::symlink_metadata(path).map(|metadata| identity(&metadata)));
        let [home_id, run_id, state_id] = directories;
        Ok(Self {
            home,
            owner_uid,
            directories: [home_id?, run_id?, state_id?],
        })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub(crate) fn helper_socket(&self) -> Result<PathBuf> {
        self.validate()?;
        let nonce = crate::operations::random_hex(12).map_err(|_| Error::InvalidPath)?;
        Ok(self.home.join("run").join(nonce))
    }

    pub(crate) fn secrets(&self) -> PathBuf {
        self.home.join("secrets")
    }

    pub fn session_index(&self) -> PathBuf {
        self.home.join("state/transcripts.sqlite3")
    }

    pub fn database(&self) -> PathBuf {
        self.home.join("state/control.sqlite3")
    }

    pub fn checkpoints(&self) -> PathBuf {
        self.home.join("checkpoints")
    }

    pub fn worktrees(&self) -> PathBuf {
        self.home.join("worktrees")
    }

    pub(crate) fn wal(&self) -> PathBuf {
        self.database_sidecar("-wal")
    }

    fn database_sidecar(&self, suffix: &str) -> PathBuf {
        let mut path = self.database().into_os_string();
        path.push(suffix);
        PathBuf::from(path)
    }

    pub fn validate(&self) -> Result<()> {
        for (path, expected) in [&self.home, &self.home.join("run"), &self.home.join("state")]
            .into_iter()
            .zip(self.directories)
        {
            let metadata = fs::symlink_metadata(path)?;
            if identity(&metadata) != expected {
                return Err(Error::Substituted);
            }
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
        let directory = File::open(&self.home)?;
        lock(&directory)?;
        self.validate()?;
        let file = private_file(&self.home.join("run/owner.lock"), self.owner_uid)?;
        lock(&file)?;
        let owner = OwnerLock {
            file,
            directory,
            paths: self.clone(),
            fenced: AtomicBool::new(false),
        };
        owner.validate()?;
        Ok(owner)
    }
}

pub struct OwnerLock {
    file: File,
    directory: File,
    paths: Paths,
    fenced: AtomicBool,
}

impl OwnerLock {
    pub fn validate(&self) -> Result<()> {
        if self.fenced.load(Ordering::Acquire) {
            return Err(Error::Substituted);
        }
        let result = self.validate_identity();
        if result.is_err() {
            self.fenced.store(true, Ordering::Release);
        }
        result
    }

    fn validate_identity(&self) -> Result<()> {
        self.paths.validate()?;
        let named = fs::symlink_metadata(self.paths.home.join("run/owner.lock"))?;
        if identity(&self.file.metadata()?) != identity(&named)
            || identity(&self.directory.metadata()?) != self.paths.directories[0]
            || !named.is_file()
            || named.file_type().is_symlink()
            || named.nlink() != 1
            || named.uid() != self.paths.owner_uid
            || named.mode() & 0o077 != 0
        {
            return Err(Error::Substituted);
        }
        Ok(())
    }
}

fn identity(metadata: &fs::Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

fn lock(file: &File) -> Result<()> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(Error::OwnerBusy),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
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
