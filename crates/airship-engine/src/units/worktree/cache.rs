use rustix::fs::{self, AtFlags, Dev, Dir, FileType, Mode, OFlags, Stat};
use std::ffi::{CStr, OsStr};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const MAX_DEPTH: usize = 64;
pub const MAX_ENTRIES: usize = 1_000_000;
pub const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

pub fn same_directory(a: &Stat, b: &Stat) -> Result<()> {
    if (a.st_dev, a.st_ino) != (b.st_dev, b.st_ino) {
        return Err("directory identity changed".into());
    }
    Ok(())
}

pub fn child_dir(parent: &OwnedFd, name: &CStr, expected: &Stat) -> Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    let dir = fs::openat2(
        parent,
        name,
        DIRECTORY,
        Mode::empty(),
        fs::ResolveFlags::NO_XDEV,
    )?;
    #[cfg(not(target_os = "linux"))]
    let dir = fs::openat(parent, name, DIRECTORY, Mode::empty())?;
    same_directory(expected, &fs::fstat(&dir)?)?;
    Ok(dir)
}

pub fn remove_dir(parent: &OwnedFd, name: &CStr, expected: &Stat) -> Result<()> {
    same_directory(
        expected,
        &fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?,
    )?;
    fs::unlinkat(parent, name, AtFlags::REMOVEDIR)?;
    Ok(())
}

pub fn empty_dir(dir: &OwnedFd, device: Dev, depth: usize, remaining: &mut usize) -> Result<u64> {
    let mut removal = Removal {
        remaining,
        bytes: 0,
        expired: &|| false,
    };
    removal.empty(dir, device, depth)?;
    Ok(removal.bytes)
}

struct Removal<'a> {
    remaining: &'a mut usize,
    bytes: u64,
    expired: &'a dyn Fn() -> bool,
}

impl Removal<'_> {
    fn check(&self) -> Result<()> {
        if (self.expired)() {
            return Err("cache removal time limit reached".into());
        }
        Ok(())
    }

    fn empty(&mut self, dir: &OwnedFd, device: Dev, depth: usize) -> Result<()> {
        self.check()?;
        if depth == 0 {
            return Err("cache directory depth limit exceeded".into());
        }
        let mut names = Vec::new();
        for entry in Dir::read_from(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            self.check()?;
            *self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or("cache entry limit exceeded")?;
            names.push(name.to_owned());
        }
        if let Some(index) = names
            .iter()
            .position(|name| name.as_c_str() == c"CACHEDIR.TAG")
        {
            let last = names.len() - 1;
            names.swap(index, last);
        }
        for name in names {
            self.check()?;
            let name = name.as_c_str();
            let entry = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if entry.st_dev != device {
                return Err("mount boundary in cache directory".into());
            }
            if FileType::from_raw_mode(entry.st_mode).is_dir() {
                let child = child_dir(dir, name, &entry)?;
                self.empty(&child, device, depth - 1)?;
                self.check()?;
                remove_dir(dir, name, &entry)?;
            } else {
                self.check()?;
                fs::unlinkat(dir, name, AtFlags::empty())?;
                if entry.st_nlink == 1 && FileType::from_raw_mode(entry.st_mode).is_file() {
                    self.bytes = self.bytes.saturating_add(
                        u64::try_from(entry.st_blocks)
                            .unwrap_or_default()
                            .saturating_mul(512),
                    );
                }
            }
        }
        Ok(())
    }
}

fn tagged(dir: &OwnedFd, device: Dev) -> Result<bool> {
    const TAG: &str = "CACHEDIR.TAG";
    const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
    let entry = match fs::statat(dir, TAG, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(entry) => entry,
        Err(rustix::io::Errno::NOENT) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if entry.st_dev != device || !FileType::from_raw_mode(entry.st_mode).is_file() {
        return Err("unsafe cache tag".into());
    }
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = fs::openat(dir, TAG, flags, Mode::empty())?;
    same_directory(&entry, &fs::fstat(&file)?)?;
    let mut prefix = Vec::new();
    std::fs::File::from(file)
        .take((SIGNATURE.len() + 2) as u64)
        .read_to_end(&mut prefix)?;
    match prefix.strip_prefix(SIGNATURE) {
        Some([] | [b'\n', ..] | [b'\r', b'\n']) => Ok(true),
        _ => Err("invalid cache signature".into()),
    }
}

struct Repositories<'a> {
    git: Option<&'a Path>,
    device: Dev,
    entries: usize,
    repositories: usize,
    deadline: Instant,
}

impl Repositories<'_> {
    fn visit(&mut self, dir: &OwnedFd, path: &Path, depth: usize) -> Result<()> {
        if depth == 0 || fs::fstat(dir)?.st_dev != self.device || Instant::now() >= self.deadline {
            return Err("ignored directory scan limit or mount boundary reached".into());
        }
        for entry in Dir::read_from(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            if self.entries == 0 || Instant::now() >= self.deadline {
                return Err("ignored directory scan limit reached".into());
            }
            self.entries -= 1;
            if name.to_bytes().eq_ignore_ascii_case(b".git") {
                let git = self
                    .git
                    .ok_or("nested repository in an ignored directory")?;
                self.repositories = self
                    .repositories
                    .checked_sub(1)
                    .ok_or("nested repository limit reached")?;
                let marker = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
                let kind = FileType::from_raw_mode(marker.st_mode);
                if name != c".git"
                    || !(kind.is_file() || kind.is_dir())
                    || marker.st_dev != self.device
                    || path.canonicalize()? != path
                {
                    return Err("unsafe nested repository path".into());
                }
                let identity = fs::fstat(dir)?;
                same_directory(&identity, &fs::lstat(path)?)?;
                super::nested::check(git, path, self.deadline)
                    .map_err(|error| format!("nested repository {} ({error})", path.display()))?;
                same_directory(&identity, &fs::lstat(path)?)?;
                same_directory(&marker, &fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?)?;
                continue;
            }
            if entry.file_type().is_file() {
                continue;
            }
            let stat = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if FileType::from_raw_mode(stat.st_mode).is_dir() {
                let child = child_dir(dir, name, &stat)?;
                self.visit(
                    &child,
                    &path.join(OsStr::from_bytes(name.to_bytes())),
                    depth - 1,
                )?;
            }
        }
        Ok(())
    }
}

pub(super) fn check_ignored(git: &Path, root: &Path, status: &str) -> Result<()> {
    let mut scan = Repositories {
        git: Some(git),
        deadline: Instant::now() + Duration::from_secs(2),
        device: fs::lstat(root)?.st_dev,
        entries: MAX_ENTRIES,
        repositories: 32,
    };
    for record in status.split_terminator('\0') {
        if let Some(path) = record.strip_prefix("!! ").and_then(|p| p.strip_suffix('/')) {
            let full = root.join(path);
            if full.canonicalize()? != full || !full.starts_with(root) {
                return Err("ignored directory changed".into());
            }
            let dir = fs::open(&full, DIRECTORY, Mode::empty())?;
            scan.visit(&dir, &full, MAX_DEPTH)?;
        }
    }
    if scan.repositories == 0 || scan.entries == 0 || Instant::now() >= scan.deadline {
        return Err("ignored directory scan limit reached".into());
    }
    Ok(())
}

struct Scan<'a> {
    root: &'a Path,
    git: &'a Path,
    identity: Stat,
    deadline: Instant,
    entries: usize,
    remaining: usize,
    removal_time: Duration,
    removal_clock: &'a dyn Fn() -> Instant,
    notes: Vec<String>,
}

impl Scan<'_> {
    fn visit(&mut self, parent: &OwnedFd, relative: &Path) -> Result<()> {
        let mut names = Vec::new();
        let mut more = false;
        for entry in Dir::read_from(parent)? {
            if self.entries == 0 || Instant::now() >= self.deadline {
                more = true;
                break;
            }
            self.entries -= 1;
            let entry = entry?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b".." | b".git") {
                continue;
            }
            names.push(name.to_owned());
        }
        let mut descend = Vec::new();
        for name in names {
            if self.removal_time.is_zero() {
                return Ok(());
            }
            if self.notes.len() >= 32 || Instant::now() >= self.deadline {
                return Err("cache scan limit reached".into());
            }
            let child = relative.join(OsStr::from_bytes(name.to_bytes()));
            match self.inspect(parent, &name, &child) {
                Ok(Some(stat)) if relative.as_os_str().is_empty() => {
                    descend.push((name, child, stat))
                }
                Ok(_) => {}
                Err(_) if Instant::now() >= self.deadline => {
                    return Err("cache scan limit reached".into());
                }
                Err(error) => self
                    .notes
                    .push(format!("Kept {} ({error}).", child.display())),
            }
        }
        if more {
            return Err("cache scan limit reached".into());
        }
        for (name, child, stat) in descend {
            if self.removal_time.is_zero() {
                break;
            }
            if self.entries == 0 || self.notes.len() >= 32 || Instant::now() >= self.deadline {
                return Err("cache scan limit reached".into());
            }
            match child_dir(parent, &name, &stat) {
                Ok(dir) => self.visit(&dir, &child)?,
                Err(error) => self
                    .notes
                    .push(format!("Kept {} ({error}).", child.display())),
            }
        }
        Ok(())
    }

    fn inspect(&mut self, parent: &OwnedFd, name: &CStr, relative: &Path) -> Result<Option<Stat>> {
        let stat = fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if !FileType::from_raw_mode(stat.st_mode).is_dir() {
            return Ok(None);
        }
        if stat.st_dev != self.identity.st_dev {
            return Err("different device".into());
        }
        let dir = child_dir(parent, name, &stat)?;
        match fs::statat(&dir, ".git", AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => return Ok(None),
            Err(rustix::io::Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
        if !tagged(&dir, stat.st_dev)? {
            return Ok(Some(stat));
        }
        let path = relative.to_str().ok_or("non-UTF-8 cache path")?;
        let git = |args: &[&str]| {
            let mut command = crate::units::plain::isolated_git(self.git, self.root);
            command.args(args);
            crate::units::plain::run_until(command, self.deadline)
        };
        if !git(&["ls-files", "-z", "--", &format!(":(icase,literal){path}")])?.is_empty() {
            return Err("contains tracked files".into());
        }
        git(&["check-ignore", "--", &format!("./{path}/")])
            .map_err(|_| "Git did not confirm the directory is ignored")?;
        let full = self.root.join(relative);
        Repositories {
            git: None,
            deadline: self.deadline,
            device: stat.st_dev,
            entries: self.remaining,
            repositories: 0,
        }
        .visit(&dir, &full, MAX_DEPTH)?;
        if full.canonicalize()? != full {
            return Err("cache path changed".into());
        }
        same_directory(&self.identity, &fs::lstat(self.root)?)?;
        same_directory(&stat, &fs::lstat(&full)?)?;
        same_directory(&stat, &fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?)?;
        if !tagged(&dir, stat.st_dev)? {
            return Err("cache tag disappeared".into());
        }
        if Instant::now() >= self.deadline {
            return Err("cache scan limit reached".into());
        }
        let started = (self.removal_clock)();
        let deadline = started + self.removal_time;
        let mut removal = Removal {
            remaining: &mut self.remaining,
            bytes: 0,
            expired: &|| (self.removal_clock)() >= deadline,
        };
        let result = removal
            .empty(&dir, stat.st_dev, MAX_DEPTH)
            .and_then(|()| removal.check())
            .and_then(|()| remove_dir(parent, name, &stat));
        let elapsed = (self.removal_clock)() - started;
        self.removal_time = self.removal_time.saturating_sub(elapsed);
        self.deadline += elapsed;
        let bytes = removal.bytes;
        self.notes.push(match result {
            Ok(()) if self.removal_time.is_zero() => format!(
                "Removed {path} ({bytes} allocated bytes). Cache removal time limit reached."
            ),
            Ok(()) => format!("Removed {path} ({bytes} allocated bytes)."),
            Err(error) => format!("Partly removed {path} ({bytes} allocated bytes, {error})."),
        });
        Ok(None)
    }
}

pub(super) fn clean(root: &Path, git: &Path, expected: &std::fs::Metadata) -> Result<String> {
    clean_with(root, git, expected, 16_384, &Instant::now)
}

pub(super) fn clean_with(
    root: &Path,
    git: &Path,
    expected: &std::fs::Metadata,
    entries: usize,
    removal_clock: &dyn Fn() -> Instant,
) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    if root.canonicalize()? != root || !root.join(".git").symlink_metadata()?.is_file() {
        return Err("managed worktree path changed".into());
    }
    let file = std::fs::File::from(fs::open(root, DIRECTORY, Mode::empty())?);
    let actual = file.metadata()?;
    if (actual.dev(), actual.ino()) != (expected.dev(), expected.ino()) {
        return Err("managed worktree identity changed".into());
    }
    let dir = OwnedFd::from(file);
    let mut scan = Scan {
        root,
        git,
        identity: fs::fstat(&dir)?,
        deadline: Instant::now() + Duration::from_secs(10),
        entries,
        removal_time: Duration::from_secs(15),
        removal_clock,
        remaining: MAX_ENTRIES,
        notes: Vec::new(),
    };
    if let Err(error) = scan.visit(&dir, Path::new("")) {
        scan.notes.push(format!("Cache scan incomplete ({error})."));
    }
    if scan.notes.is_empty() {
        return Ok("No eligible caches found.".into());
    }
    Ok(scan.notes.join(" "))
}
