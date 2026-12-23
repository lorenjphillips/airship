use super::session;
use crate::host::process::{NativeProcessInspector, ProcessInspector};
use crate::runtimes::AdapterError;
use nix::{
    fcntl::{AtFlags, OFlag, openat, readlinkat},
    sys::stat::{Mode, SFlag, fstatat},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Component, Path, PathBuf},
};

type Result<T> = std::result::Result<T, AdapterError>;

pub const REMEDY: &str = "Choose a new empty folder under your destination home or temporary directory, or use the managed checkout";

#[derive(Clone, Debug)]
pub struct Landing {
    pub path: PathBuf,
    pub missing: bool,
}

#[derive(Serialize, Deserialize)]
struct Ownership {
    path: PathBuf,
    device: u64,
    inode: u64,
    #[serde(default)]
    created: bool,
}

fn error(value: impl std::fmt::Display) -> AdapterError {
    AdapterError {
        code: "preflight_failed".into(),
        message: format!("{value}. {REMEDY}"),
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(value) => Ok(Some(value)),
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(failure) => Err(error(failure)),
    }
}

fn directory(path: &Path) -> Result<()> {
    let value = fs::symlink_metadata(path).map_err(error)?;
    if !value.is_dir() || value.file_type().is_symlink() {
        return Err(error("Destination must be a directory without symlinks"));
    }
    Ok(())
}

pub(crate) fn directory_handle(path: &Path) -> Result<File> {
    if !path.is_absolute() {
        return Err(error("Workspace root must be absolute"));
    }
    descend(&File::open("/").map_err(error)?, path)
}

pub(crate) fn descend(root: &File, path: &Path) -> Result<File> {
    let mut directory = root.try_clone().map_err(error)?;
    for part in path.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => {
                directory = File::from(
                    openat(
                        &directory,
                        name,
                        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                        Mode::empty(),
                    )
                    .map_err(error)?,
                );
            }
            _ => return Err(error("Workspace root contains traversal")),
        }
    }
    Ok(directory)
}

pub(crate) fn contained(root: &Path, path: &Path) -> Result<PathBuf> {
    session::relative(path)?;
    let mut directories = vec![Some(directory_handle(root)?)];
    let mut resolved = PathBuf::new();
    let mut pending: VecDeque<_> = path
        .components()
        .map(|part| part.as_os_str().to_owned())
        .collect();
    let mut links = 0;
    let mut inspected = 0;
    while let Some(part) = pending.pop_front() {
        inspected += 1;
        if inspected > 4096 {
            return Err(error("Workspace path resolution bound reached"));
        }
        if part == "." {
            continue;
        }
        if part == ".." {
            if directories.len() == 1 {
                return Err(error("Workspace symlink escapes its root"));
            }
            directories.pop();
            resolved.pop();
            continue;
        }
        let parent = directories.last().and_then(Option::as_ref);
        let metadata = match parent {
            Some(parent) => match fstatat(parent, part.as_os_str(), AtFlags::AT_SYMLINK_NOFOLLOW) {
                Ok(metadata) => Some(metadata),
                Err(nix::errno::Errno::ENOENT) => None,
                Err(failure) => return Err(error(failure)),
            },
            None => None,
        };
        let kind = metadata.map(|metadata| SFlag::from_bits_truncate(metadata.st_mode));
        if kind == Some(SFlag::S_IFLNK) {
            links += 1;
            if links > 40 {
                return Err(error("Workspace symlink cycle or expansion bound reached"));
            }
            let parent = parent.ok_or_else(|| error("Workspace symlink parent missing"))?;
            let link = PathBuf::from(readlinkat(parent, part.as_os_str()).map_err(error)?);
            if link.is_absolute() {
                return Err(error("Workspace symlink escapes its root"));
            }
            for component in link.components().rev() {
                pending.push_front(component.as_os_str().to_owned());
            }
            continue;
        }
        let child = if kind == Some(SFlag::S_IFDIR) {
            let parent = parent.ok_or_else(|| error("Workspace directory parent missing"))?;
            Some(File::from(
                openat(
                    parent,
                    part.as_os_str(),
                    OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                    Mode::empty(),
                )
                .map_err(error)?,
            ))
        } else {
            if kind.is_some() && !pending.is_empty() {
                return Err(error("Workspace path traverses a nondirectory"));
            }
            None
        };
        directories.push(child);
        resolved.push(part);
    }
    Ok(root.join(resolved))
}

pub(crate) fn populate(
    destination: &Path,
    prepare: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let destination_handle = directory_handle(destination)?;
    empty(destination)?;
    let parent = destination
        .parent()
        .ok_or_else(|| error("Destination has no parent"))?;
    let parent_handle = directory_handle(parent)?;
    let name = format!(
        ".airship-landing-{}",
        crate::operations::random_hex(16).map_err(error)?
    );
    nix::sys::stat::mkdirat(&parent_handle, name.as_str(), Mode::S_IRWXU).map_err(error)?;
    let staging = parent.join(&name);
    let staging_handle = directory_handle(&staging)?;
    let result = prepare(&staging);
    let current = directory_handle(&staging)?.metadata().map_err(error)?;
    let owned = staging_handle.metadata().map_err(error)?;
    if current.dev() != owned.dev() || current.ino() != owned.ino() {
        return Err(error("Staging directory changed; contents retained"));
    }
    if let Err(failure) = result {
        fs::remove_dir_all(&staging).map_err(error)?;
        return Err(failure);
    }
    let current = directory_handle(destination)?.metadata().map_err(error)?;
    let owned = destination_handle.metadata().map_err(error)?;
    if current.dev() != owned.dev() || current.ino() != owned.ino() {
        return Err(error(
            "Destination changed before publication; verified staging retained",
        ));
    }
    empty(destination)?;
    let children = fs::read_dir(&staging)
        .map_err(error)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(error)?;
    let mut published: Vec<std::ffi::OsString> = Vec::new();
    for child in children {
        let result = rustix::fs::renameat_with(
            &staging_handle,
            child.as_os_str(),
            &destination_handle,
            child.as_os_str(),
            rustix::fs::RenameFlags::NOREPLACE,
        );
        if let Err(failure) = result {
            for child in published.iter().rev() {
                rustix::fs::renameat_with(
                    &destination_handle,
                    child.as_os_str(),
                    &staging_handle,
                    child.as_os_str(),
                    rustix::fs::RenameFlags::NOREPLACE,
                )
                .map_err(error)?;
            }
            return Err(error(format!(
                "Workspace publication failed; verified staging retained: {failure}"
            )));
        }
        published.push(child);
    }
    destination_handle.sync_all().map_err(error)?;
    fs::remove_dir(&staging).map_err(error)?;
    parent_handle.sync_all().map_err(error)?;
    Ok(())
}

pub fn resolve(home: &Path, user_home: &Path, requested: &str) -> Result<PathBuf> {
    if requested.is_empty()
        || requested.contains('\0')
        || requested.split('/').any(|part| matches!(part, "." | ".."))
    {
        return Err(error("Destination path is empty or contains traversal"));
    }
    let path = if let Some(relative) = requested.strip_prefix("~/") {
        user_home.join(relative)
    } else {
        PathBuf::from(requested)
    };
    if !path.is_absolute() {
        return Err(error("Destination path must be absolute or start with ~/"));
    }
    let mut ancestor = PathBuf::new();
    let mut missing = false;
    for component in path.components() {
        ancestor.push(component);
        if !missing {
            if let Some(value) = metadata(&ancestor)? {
                if value.file_type().is_symlink() {
                    if cfg!(target_os = "macos")
                        && matches!(ancestor.to_str(), Some("/tmp" | "/var"))
                    {
                        ancestor = ancestor.canonicalize().map_err(error)?;
                    } else {
                        return Err(error("Destination path contains a symlink"));
                    }
                }
                directory(&ancestor)?;
            } else {
                missing = true;
            }
        }
    }
    let mut existing = ancestor.as_path();
    while metadata(existing)?.is_none() {
        existing = existing
            .parent()
            .ok_or_else(|| error("Destination has no existing ancestor"))?;
    }
    let canonical = existing.canonicalize().map_err(error)?;
    let relative = ancestor.strip_prefix(existing).map_err(error)?;
    let path = if relative.as_os_str().is_empty() {
        canonical
    } else {
        canonical.join(relative)
    };
    let roots: Vec<_> = [
        user_home.to_path_buf(),
        std::env::temp_dir(),
        PathBuf::from("/tmp"),
    ]
    .into_iter()
    .filter_map(|root| root.canonicalize().ok())
    .collect();
    let Some(root) = roots
        .iter()
        .filter(|root| path.starts_with(root))
        .max_by_key(|root| root.components().count())
    else {
        return Err(error(
            "Destination is outside the supported home and temporary roots",
        ));
    };
    let relative = path.strip_prefix(root).map_err(error)?;
    if relative.as_os_str().is_empty()
        || (root == &user_home.canonicalize().map_err(error)?
            && relative.components().next().is_some_and(|part| {
                part.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("Library")
            }))
        || relative.components().any(|part| match part {
            Component::Normal(name) => name.to_string_lossy().starts_with('.'),
            _ => true,
        })
    {
        return Err(error("Destination is a protected root or hidden directory"));
    }
    let home = home.canonicalize().map_err(error)?;
    if path.starts_with(&home) || home.starts_with(&path) {
        return Err(error("Destination overlaps Airship state"));
    }
    Ok(path)
}

pub fn inspect(home: &Path, user_home: &Path, requested: &str) -> Result<Landing> {
    let path = resolve(home, user_home, requested)?;
    let missing = metadata(&path)?.is_none();
    if !missing {
        empty(&path)?;
        if fs::symlink_metadata(&path).map_err(error)?.uid()
            != fs::metadata(home).map_err(error)?.uid()
        {
            return Err(error("Destination folder belongs to another user"));
        }
    }
    Ok(Landing { path, missing })
}

fn empty(path: &Path) -> Result<()> {
    directory(path)?;
    if let Some(entry) = fs::read_dir(path).map_err(error)?.next() {
        entry.map_err(error)?;
        return Err(error(
            "Destination folder is not empty; existing checkouts cannot be replaced",
        ));
    }
    Ok(())
}

pub fn owned(
    home: &Path,
    user_home: &Path,
    requested: &str,
    move_directory: &Path,
) -> Result<PathBuf> {
    let path = resolve(home, user_home, requested)?;
    created(&path, move_directory)?;
    Ok(path)
}

pub fn created(path: &Path, move_directory: &Path) -> Result<bool> {
    let owned: Ownership = serde_json::from_slice(&session::read(
        move_directory,
        Path::new("workspace-owner.json"),
    )?)
    .map_err(error)?;
    directory(path)?;
    let current = fs::symlink_metadata(path).map_err(error)?;
    if owned.path != path
        || owned.device != current.dev()
        || owned.inode != current.ino()
        || path.canonicalize().ok().as_deref() != Some(path)
    {
        return Err(error("Destination folder changed since prepare"));
    }
    Ok(owned.created)
}

pub fn prepare(
    home: &Path,
    user_home: &Path,
    requested: &str,
    move_directory: &Path,
) -> Result<PathBuf> {
    let path = resolve(home, user_home, requested)?;
    if move_directory.join("workspace-owner.json").exists() {
        return owned(home, user_home, requested, move_directory);
    }
    inspect(home, user_home, requested)?;
    prepare_path(&path, move_directory)
}

pub fn prepare_path(path: &Path, move_directory: &Path) -> Result<PathBuf> {
    let receipt = Path::new("workspace-owner.json");
    if move_directory.join(receipt).exists() {
        created(path, move_directory)?;
        return Ok(path.into());
    }
    let missing = metadata(path)?.is_none();
    if !missing {
        empty(path)?;
    }
    let parent = path
        .parent()
        .ok_or_else(|| error("Destination has no parent"))?;
    let mut existing = parent;
    while metadata(existing)?.is_none() {
        existing = existing
            .parent()
            .ok_or_else(|| error("Destination has no existing ancestor"))?;
    }
    let relative = parent.strip_prefix(existing).map_err(error)?;
    if !relative.as_os_str().is_empty() {
        session::directory(existing, relative)?;
    }
    let created = if missing {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|_| error("Destination appeared or could not be created"))?;
        true
    } else {
        false
    };
    empty(path)?;
    let current = fs::symlink_metadata(path).map_err(error)?;
    if path.canonicalize().ok().as_deref() != Some(path)
        || current.uid()
            != NativeProcessInspector
                .inspect(std::process::id())
                .map_err(error)?
                .identity
                .uid
    {
        return Err(error("Destination directory ownership or path is unsafe"));
    }
    session::put(
        move_directory,
        receipt,
        &serde_json::to_vec(&Ownership {
            path: path.into(),
            device: current.dev(),
            inode: current.ino(),
            created,
        })
        .map_err(error)?,
    )?;
    Ok(path.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    struct Fixture {
        root: PathBuf,
        home: PathBuf,
        state: PathBuf,
        move_directory: PathBuf,
    }
    impl Fixture {
        fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
            let root = std::env::temp_dir().canonicalize()?.join(format!(
                "airship-landing-{}",
                crate::operations::random_hex(8)?
            ));
            let home = root.join("home");
            let state = home.join(".airship");
            let move_directory = state.join("moves/mv-synthetic");
            fs::create_dir_all(&move_directory)?;
            Ok(Self {
                root,
                home,
                state,
                move_directory,
            })
        }
        fn inspect(&self, path: &str) -> Result<Landing> {
            inspect(&self.state, &self.home, path)
        }
        fn prepare(&self, path: &str) -> Result<PathBuf> {
            prepare(&self.state, &self.home, path, &self.move_directory)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn component_resolution_handles_chains_dangling_paths_and_cycles() -> TestResult {
        let f = Fixture::new()?;
        fs::create_dir(f.home.join("directory"))?;
        fs::write(f.home.join("directory/work"), b"work")?;
        symlink("directory", f.home.join("one"))?;
        symlink("one/work", f.home.join("two"))?;
        symlink("missing/../directory/work", f.home.join("dangling"))?;
        symlink("cycle", f.home.join("cycle"))?;
        assert_eq!(
            contained(&f.home, Path::new("two"))?,
            f.home.join("directory/work")
        );
        assert_eq!(
            contained(&f.home, Path::new("dangling"))?,
            f.home.join("directory/work")
        );
        assert!(contained(&f.home, Path::new("cycle")).is_err());
        assert!(directory_handle(&f.home.join("one")).is_err());
        Ok(())
    }

    #[test]
    fn staged_publication_preserves_late_user_content_and_owned_inode() -> TestResult {
        let f = Fixture::new()?;
        let destination = f.prepare("~/checkout")?;
        let before = fs::metadata(&destination)?;
        assert!(
            populate(&destination, |staging| {
                fs::write(staging.join("work"), b"verified").map_err(error)?;
                fs::write(destination.join("work"), b"user content").map_err(error)?;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(fs::read(destination.join("work"))?, b"user content");
        assert_eq!(fs::metadata(&destination)?.ino(), before.ino());
        assert!(created(&destination, &f.move_directory)?);
        Ok(())
    }

    #[test]
    fn missing_folder_check_is_read_only_and_prepare_is_owned_and_repeatable() -> TestResult {
        let f = Fixture::new()?;
        let check = f.inspect("~/projects/new checkout")?;
        assert!(check.missing);
        assert_eq!(check.path, f.home.join("projects/new checkout"));
        assert!(!f.home.join("projects").exists());
        assert!(!f.move_directory.join("workspace-owner.json").exists());
        let path = f.prepare("~/projects/new checkout")?;
        fs::write(path.join("carried.txt"), "synthetic work")?;
        assert_eq!(f.prepare("~/projects/new checkout")?, path);
        assert_eq!(
            f.prepare("~/projects/new checkout")?.as_os_str(),
            check.path.as_os_str()
        );
        assert!(f.inspect("~/projects/new checkout").is_err());
        fs::rename(&path, path.with_extension("original"))?;
        fs::create_dir(&path)?;
        assert!(f.prepare("~/projects/new checkout").is_err());
        assert!(
            owned(
                &f.state,
                &f.home,
                "~/projects/new checkout",
                &f.move_directory
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn existing_empty_folder_is_accepted_but_checkout_is_never_written() -> TestResult {
        let f = Fixture::new()?;
        fs::create_dir(f.home.join("empty"))?;
        assert!(!f.inspect("~/empty")?.missing);
        assert_eq!(f.prepare("~/empty")?, f.home.join("empty"));
        fs::create_dir(f.home.join("clone"))?;
        fs::write(f.home.join("clone/user.txt"), "keep exact bytes")?;
        assert!(f.inspect("~/clone").is_err());
        assert!(f.prepare("~/clone").is_err());
        assert_eq!(
            fs::read(f.home.join("clone/user.txt"))?,
            b"keep exact bytes"
        );
        Ok(())
    }

    #[test]
    fn chosen_folder_import_preserves_carried_bytes_and_refuses_late_occupancy() -> TestResult {
        let f = Fixture::new()?;
        let source = f.root.join("source");
        let bundle = f.root.join("bundle");
        fs::create_dir(&source)?;
        fs::create_dir(&bundle)?;
        fs::write(source.join("work.txt"), b"exact carried work\n")?;
        let manifest = crate::moves::workspace::snapshot(&source, &bundle)?;
        let path = f.prepare("~/new checkout")?;
        crate::moves::workspace::prepare(
            &bundle,
            &path,
            &crate::moves::workspace::digest(&manifest)?,
        )?;
        crate::moves::workspace::verify(&f.prepare("~/new checkout")?, &manifest)?;
        assert_eq!(fs::read(path.join("work.txt"))?, b"exact carried work\n");
        let f = Fixture::new()?;
        let checked = f.inspect("~/late checkout")?;
        fs::create_dir(&checked.path)?;
        fs::write(checked.path.join("user.txt"), "keep")?;
        assert!(f.prepare("~/late checkout").is_err());
        assert_eq!(fs::read(checked.path.join("user.txt"))?, b"keep");
        assert!(!f.move_directory.join("workspace-owner.json").exists());
        Ok(())
    }

    #[test]
    fn rejects_symlinks_files_traversal_and_protected_roots() -> TestResult {
        let f = Fixture::new()?;
        fs::create_dir(f.home.join("directory"))?;
        fs::write(f.home.join("file"), "synthetic")?;
        symlink(f.home.join("directory"), f.home.join("link"))?;
        for path in [
            "",
            "/",
            "relative",
            "~",
            "~/",
            "~/../escape",
            "~/directory/../escape",
            "~/./escape",
            "~/.ssh/new",
            "~/Library/new",
            "~/library/new",
            "~/.airship/new",
            "~/file",
            "~/file/new",
            "~/link",
            "~/link/new",
            "/usr/new",
            "/etc/new",
        ] {
            assert!(f.inspect(path).is_err(), "accepted {path}");
        }
        Ok(())
    }

    #[test]
    fn temporary_aliases_resolve_on_destination_without_creating_paths() -> TestResult {
        let f = Fixture::new()?;
        let canonical = f.root.join("new space;$(literal)");
        let input = canonical.to_string_lossy().into_owned();
        assert_eq!(f.inspect(&input)?.path, canonical);
        assert!(!canonical.exists());
        if cfg!(target_os = "macos") {
            let alias = Path::new("/tmp").join(format!(
                "airship-landing-{}",
                crate::operations::random_hex(8)?
            ));
            assert_eq!(
                f.inspect(&alias.to_string_lossy())?.path,
                Path::new("/private/tmp").join(alias.file_name().ok_or("fixture name")?)
            );
            assert!(!alias.exists());
        }
        Ok(())
    }
}
