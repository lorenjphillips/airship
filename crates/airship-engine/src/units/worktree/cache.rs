use rustix::fs::{self, AtFlags, Dev, Dir, FileType, Mode, OFlags, Stat};
use std::ffi::CStr;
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
        *remaining = remaining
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
    let mut bytes = 0u64;
    for name in names {
        let name = name.as_c_str();
        let entry = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if entry.st_dev != device {
            return Err("mount boundary in cache directory".into());
        }
        if FileType::from_raw_mode(entry.st_mode).is_dir() {
            let child = child_dir(dir, name, &entry)?;
            bytes = bytes.saturating_add(empty_dir(&child, device, depth - 1, remaining)?);
            remove_dir(dir, name, &entry)?;
        } else {
            fs::unlinkat(dir, name, AtFlags::empty())?;
            if entry.st_nlink == 1 && FileType::from_raw_mode(entry.st_mode).is_file() {
                bytes = bytes.saturating_add(
                    u64::try_from(entry.st_blocks)
                        .unwrap_or_default()
                        .saturating_mul(512),
                );
            }
        }
    }
    Ok(bytes)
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

fn check_repositories(
    dir: &OwnedFd,
    device: Dev,
    depth: usize,
    remaining: &mut usize,
    deadline: Instant,
) -> Result<()> {
    if depth == 0 || fs::fstat(dir)?.st_dev != device || Instant::now() >= deadline {
        return Err("ignored directory scan limit or mount boundary reached".into());
    }
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == c"." || name == c".." {
            continue;
        }
        if *remaining == 0 || Instant::now() >= deadline {
            return Err("ignored directory scan limit reached".into());
        }
        *remaining -= 1;
        if name.to_bytes().eq_ignore_ascii_case(b".git") {
            return Err("nested repository in an ignored directory".into());
        }
        if entry.file_type().is_file() {
            continue;
        }
        let stat = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode).is_dir() {
            let child = child_dir(dir, name, &stat)?;
            check_repositories(&child, device, depth - 1, remaining, deadline)?;
        }
    }
    Ok(())
}

pub(super) fn check_ignored(root: &Path, status: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let device = fs::lstat(root)?.st_dev;
    let mut remaining = MAX_ENTRIES;
    for record in status.split_terminator('\0') {
        if let Some(path) = record.strip_prefix("!! ").and_then(|p| p.strip_suffix('/')) {
            let full = root.join(path);
            if full.canonicalize()? != full || !full.starts_with(root) {
                return Err("ignored directory changed".into());
            }
            let dir = fs::open(&full, DIRECTORY, Mode::empty())?;
            check_repositories(&dir, device, MAX_DEPTH, &mut remaining, deadline)?;
        }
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
    notes: Vec<String>,
}

impl Scan<'_> {
    fn visit(&mut self, parent: &OwnedFd, relative: &Path) -> Result<()> {
        let mut names = Vec::new();
        for entry in Dir::read_from(parent)? {
            if self.entries == 0 || Instant::now() >= self.deadline {
                return Err("cache scan limit reached".into());
            }
            self.entries -= 1;
            let entry = entry?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b".." | b".git") {
                continue;
            }
            names.push(name.to_owned());
        }
        for name in names {
            if self.notes.len() >= 32 || Instant::now() >= self.deadline {
                return Err("cache scan limit reached".into());
            }
            let name = name.as_c_str();
            let child = relative.join(std::ffi::OsStr::from_bytes(name.to_bytes()));
            if let Err(error) = self.inspect(parent, name, &child) {
                self.notes
                    .push(format!("Kept {} ({error}).", child.display()));
            }
        }
        Ok(())
    }

    fn inspect(&mut self, parent: &OwnedFd, name: &CStr, relative: &Path) -> Result<()> {
        let stat = fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if !FileType::from_raw_mode(stat.st_mode).is_dir() {
            return Ok(());
        }
        if stat.st_dev != self.identity.st_dev {
            return Err("different device".into());
        }
        let dir = child_dir(parent, name, &stat)?;
        match fs::statat(&dir, ".git", AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => return Ok(()),
            Err(rustix::io::Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
        if !tagged(&dir, stat.st_dev)? {
            if relative.components().count() == 1 {
                self.visit(&dir, relative)?;
            }
            return Ok(());
        }
        let path = relative.to_str().ok_or("non-UTF-8 cache path")?;
        let git = |args: &[&str]| super::git(self.git, self.root, args);
        if !git(&["ls-files", "-z", "--", &format!(":(icase,literal){path}")])?.is_empty() {
            return Err("contains tracked files".into());
        }
        git(&["check-ignore", "--", &format!("./{path}/")])
            .map_err(|_| "Git did not confirm the directory is ignored")?;
        let mut budget = self.remaining;
        check_repositories(&dir, stat.st_dev, MAX_DEPTH, &mut budget, self.deadline)?;
        let full = self.root.join(relative);
        if full.canonicalize()? != full {
            return Err("cache path changed".into());
        }
        same_directory(&self.identity, &fs::lstat(self.root)?)?;
        same_directory(&stat, &fs::lstat(&full)?)?;
        same_directory(&stat, &fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?)?;
        if !tagged(&dir, stat.st_dev)? {
            return Err("cache tag disappeared".into());
        }
        let started = Instant::now();
        let result = empty_dir(&dir, stat.st_dev, MAX_DEPTH, &mut self.remaining);
        self.deadline += started.elapsed();
        let bytes = result?;
        remove_dir(parent, name, &stat)?;
        self.notes
            .push(format!("Removed {path} ({bytes} allocated bytes)."));
        Ok(())
    }
}

pub(super) fn clean(root: &Path, git: &Path, expected: &std::fs::Metadata) -> Result<String> {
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
        entries: 16384,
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
