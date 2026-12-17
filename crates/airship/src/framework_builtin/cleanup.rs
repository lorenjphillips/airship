use super::ProcessHost;
use rustix::fs::{self, AtFlags, Dev, Dir, FileType, Mode, OFlags, Stat};
use std::ffi::CStr;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::Duration;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const MAX_DEPTH: usize = 64;
const MAX_ENTRIES: usize = 1_000_000;
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

fn same_directory(a: &Stat, b: &Stat) -> Result<()> {
    if (a.st_dev, a.st_ino) != (b.st_dev, b.st_ino) {
        return Err("directory identity changed".into());
    }
    Ok(())
}

fn worktree_dir(path: &Path) -> Result<OwnedFd> {
    if path.canonicalize()? != path {
        return Err("managed worktree path changed".into());
    }
    let dir = fs::open(path, DIRECTORY, Mode::empty())?;
    same_directory(&fs::fstat(&dir)?, &fs::stat(".")?)?;
    Ok(dir)
}

fn child_dir(parent: &OwnedFd, name: &CStr, expected: &Stat) -> Result<OwnedFd> {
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

fn remove_dir(parent: &OwnedFd, name: &CStr, expected: &Stat) -> Result<()> {
    same_directory(
        expected,
        &fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?,
    )?;
    fs::unlinkat(parent, name, AtFlags::REMOVEDIR)?;
    Ok(())
}

fn empty_dir(dir: &OwnedFd, device: Dev, depth: usize, remaining: &mut usize) -> Result<()> {
    if depth == 0 {
        return Err("target directory depth limit exceeded".into());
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
            .ok_or("target entry limit exceeded")?;
        names.push(name.to_owned());
    }
    for name in names {
        let name = name.as_c_str();
        let entry = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if entry.st_dev != device {
            return Err("mount boundary in target directory".into());
        }
        if FileType::from_raw_mode(entry.st_mode).is_dir() {
            let child = child_dir(dir, name, &entry)?;
            empty_dir(&child, device, depth - 1, remaining)?;
            remove_dir(dir, name, &entry)?;
        } else {
            fs::unlinkat(dir, name, AtFlags::empty())?;
        }
    }
    Ok(())
}

pub(super) fn clean_lane_target(host: &mut ProcessHost) -> Result<()> {
    let path = &host.directory;
    let root = worktree_dir(path)?;
    let device = fs::fstat(&root)?.st_dev;
    let target = path.join("target");
    let metadata = match fs::lstat(&target) {
        Ok(metadata) => metadata,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if !FileType::from_raw_mode(metadata.st_mode).is_dir() {
        return Ok(());
    }
    if metadata.st_dev != device {
        return Err("target is on another device".into());
    }
    let dir = child_dir(&root, c"target", &metadata)?;
    let regular = |parent: &OwnedFd, name: &str| {
        fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|entry| FileType::from_raw_mode(entry.st_mode).is_file())
    };
    if !regular(&root, ".git") || !(regular(&root, "Cargo.toml") || regular(&dir, "CACHEDIR.TAG")) {
        return Ok(());
    }
    let args = ["git", "ls-files", "--", ":(icase)target"].map(String::from);
    let bounded = std::mem::replace(&mut host.bounded, true);
    let tracked = host.command(&args, None, Some(Duration::from_secs(10)));
    host.bounded = bounded;
    let tracked = tracked?;
    if tracked.code != 0 {
        return Err("could not check tracked files".into());
    }
    if tracked.stdout.is_empty() {
        let root = worktree_dir(&host.directory)?;
        same_directory(&metadata, &fs::lstat(&target)?)?;
        let mut remaining = MAX_ENTRIES;
        empty_dir(&dir, device, MAX_DEPTH, &mut remaining)?;
        remove_dir(&root, c"target", &metadata)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framework_builtin::Capture;

    #[test]
    fn walk_removes_a_large_directory_with_an_exact_budget() -> Result<()> {
        const FILES: usize = 2048;
        let target = Capture::new()?;
        let deps = target.0.join("deps");
        std::fs::create_dir(&deps)?;
        for index in 0..FILES {
            std::fs::File::create(deps.join(format!("libartifact-{index:016x}.rlib")))?;
        }
        let dir = fs::open(&target.0, DIRECTORY, Mode::empty())?;
        let device = fs::fstat(&dir)?.st_dev;
        let mut short_budget = FILES;
        assert!(empty_dir(&dir, device, 2, &mut short_budget).is_err());
        assert_eq!(std::fs::read_dir(&deps)?.count(), FILES);

        let mut budget = FILES + 1;
        empty_dir(&dir, device, 2, &mut budget)?;
        assert_eq!(budget, 0);
        assert!(!deps.try_exists()?);
        Ok(())
    }

    #[test]
    fn walk_stops_before_crossing_devices_or_exceeding_limits() -> Result<()> {
        let target = Capture::new()?;
        let child = target.0.join("child");
        std::fs::create_dir(&child)?;
        let keep = child.join("keep");
        std::fs::write(&keep, "outside")?;
        let dir = fs::open(&target.0, DIRECTORY, Mode::empty())?;
        let device = fs::fstat(&dir)?.st_dev;
        for (expected, depth, mut budget) in [(device ^ 1, 2, 2), (device, 1, 2), (device, 2, 1)] {
            assert!(empty_dir(&dir, expected, depth, &mut budget).is_err());
            assert_eq!(std::fs::read_to_string(&keep)?, "outside");
        }
        let mut budget = 2;
        empty_dir(&dir, device, 2, &mut budget)?;
        assert!(!child.exists());
        Ok(())
    }
}
