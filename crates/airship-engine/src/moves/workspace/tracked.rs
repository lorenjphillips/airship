use super::{
    Result, git, nested_boundary, paths,
    session::{self, error},
    words,
};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) const FILE_LIMIT: u64 = 10 * 1024 * 1024;

pub(crate) fn oversized(path: &Path, bytes: u64) -> String {
    format!(
        "{} is {} MiB; a file that is not stored in the project's history as it is can be at most {} MiB",
        path.display(),
        bytes.div_ceil(1024 * 1024),
        FILE_LIMIT / (1024 * 1024)
    )
}

pub(super) fn portable_checkout(source: &Path) -> Result<()> {
    let links = git(
        source,
        &words(&[
            "config",
            "--bool",
            "--default",
            "true",
            "--get",
            "core.symlinks",
        ]),
    )?;
    if links.trim_ascii() != b"true" {
        return Err(error(
            "Workspace checkout turns symbolic links into files (core.symlinks). Turn this setting off and check the files out again before moving.",
        ));
    }
    Ok(())
}

pub(super) struct Tracked {
    pub sha256: String,
    pub rewritten: BTreeSet<PathBuf>,
}

impl Tracked {
    fn filters(&self, source: &Path) -> Result<BTreeMap<String, PathBuf>> {
        let mut filters = BTreeMap::new();
        let rewritten: Vec<_> = self.rewritten.iter().collect();
        for batch in rewritten.chunks(500) {
            let mut args = words(&["check-attr", "-z", "filter", "--"]);
            args.extend(batch.iter().map(|path| path.as_os_str().to_owned()));
            let output = git(source, &args)?;
            let mut fields = output.split(|byte| *byte == 0);
            while let (Some(path), Some(_), Some(name)) =
                (fields.next(), fields.next(), fields.next())
            {
                let name = String::from_utf8_lossy(name).into_owned();
                if !matches!(name.as_str(), "unspecified" | "unset" | "set") {
                    filters
                        .entry(name)
                        .or_insert_with(|| OsStr::from_bytes(path).into());
                }
            }
        }
        Ok(filters)
    }

    pub(super) fn require_known_filters(&self, source: &Path) -> Result<()> {
        match self
            .filters(source)?
            .into_iter()
            .find(|(name, _)| name != "lfs")
        {
            Some((name, path)) => Err(error(format!(
                "{} differs from its stored version and uses the Git filter {}, which the destination may not have. It could be committed there unfiltered. Commit the file or turn the filter off before moving.",
                path.display(),
                name.escape_default()
            ))),
            None => Ok(()),
        }
    }

    pub(super) fn converted(&self, source: &Path) -> Result<bool> {
        if self.rewritten.is_empty() {
            return Ok(false);
        }
        if self.filters(source)?.contains_key("lfs") {
            return Ok(true);
        }
        let modified = git(
            source,
            &words(&["diff", "--name-only", "--no-ext-diff", "-z", "--"]),
        )?;
        let modified: BTreeSet<_> = paths(&modified).collect();
        Ok(!self.rewritten.is_subset(&modified))
    }
}

enum Blob {
    Sha1(Sha1),
    Sha256(Sha256),
}

impl Blob {
    fn new(id: &[u8], bytes: u64) -> Self {
        let header = format!("blob {bytes}\0");
        if id.len() == 64 {
            Self::Sha256(Sha256::new_with_prefix(header))
        } else {
            Self::Sha1(Sha1::new_with_prefix(header))
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha1(digest) => digest.update(bytes),
            Self::Sha256(digest) => digest.update(bytes),
        }
    }

    fn is(self, id: &[u8]) -> bool {
        match self {
            Self::Sha1(digest) => hex(&digest.finalize()),
            Self::Sha256(digest) => hex(&digest.finalize()),
        }
        .as_bytes()
            == id
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn tracked(source: &Path) -> Result<Tracked> {
    let mut rewritten = BTreeSet::new();
    let tracked = git(source, &words(&["ls-files", "--stage", "-z"]))?;
    let until = std::time::Instant::now() + Duration::from_secs(30);
    let mut digest = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    for (count, record) in tracked
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .enumerate()
    {
        if count >= 100000 || std::time::Instant::now() >= until {
            return Err(error("tracked workspace inspection bound reached"));
        }
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or_else(|| error("invalid tracked workspace record"))?;
        let path = Path::new(OsStr::from_bytes(&record[tab + 1..]));
        session::relative(path)?;
        let id = record[..tab]
            .split(|byte| *byte == b' ')
            .nth(1)
            .ok_or_else(|| error("invalid tracked workspace record"))?;
        digest.update((path.as_os_str().len() as u64).to_le_bytes());
        digest.update(path.as_os_str().as_bytes());
        if record.starts_with(b"160000 ") {
            digest.update(b"gitlink");
            continue;
        }
        if nested_boundary(source, path)? {
            return Err(error("tracked path crosses a nested repository boundary"));
        }
        let absolute = source.join(path);

        let metadata = match fs::symlink_metadata(&absolute) {
            Ok(metadata) => metadata,
            Err(failure)
                if matches!(
                    failure.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                digest.update(b"missing");
                continue;
            }
            Err(failure) => return Err(error(failure)),
        };
        if absolute
            .parent()
            .ok_or_else(|| error("missing tracked parent"))?
            .canonicalize()
            .map_err(error)?
            != absolute
                .parent()
                .ok_or_else(|| error("missing tracked parent"))?
        {
            return Err(error("tracked path follows a parent symlink"));
        }
        if metadata.file_type().is_symlink() {
            let link = fs::read_link(&absolute).map_err(error)?;
            digest.update(b"link");
            digest.update((link.as_os_str().len() as u64).to_le_bytes());
            digest.update(link.as_os_str().as_bytes());
            let mut blob = Blob::new(id, link.as_os_str().len() as u64);
            blob.update(link.as_os_str().as_bytes());
            if !blob.is(id) {
                rewritten.insert(path.into());
            }
        } else if metadata.is_file() {
            digest.update(b"file");
            digest.update([u8::from(metadata.mode() & 0o111 != 0)]);
            digest.update(metadata.len().to_le_bytes());
            total = total
                .checked_add(metadata.len())
                .ok_or_else(|| error("tracked byte count overflow"))?;
            if total > 10 * 1024 * 1024 * 1024 {
                return Err(error("tracked workspace byte inspection bound reached"));
            }
            let mut file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NOFOLLOW)
                .open(&absolute)
                .map_err(error)?;
            let opened = file.metadata().map_err(error)?;
            if opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
                return Err(error("tracked file changed identity"));
            }
            let mut bytes = 0u64;
            let mut blob = Blob::new(id, metadata.len());
            loop {
                if std::time::Instant::now() >= until {
                    return Err(error("tracked workspace inspection deadline reached"));
                }
                let count = file.read(&mut buffer).map_err(error)?;
                if count == 0 {
                    break;
                }
                bytes += count as u64;
                if bytes > metadata.len() {
                    return Err(error("tracked file changed while reading"));
                }
                digest.update(&buffer[..count]);
                blob.update(&buffer[..count]);
            }
            if bytes != metadata.len() {
                return Err(error("tracked file changed while reading"));
            }
            if !blob.is(id) {
                rewritten.insert(path.into());
            }
        } else if metadata.is_dir() {
            digest.update(b"directory");
        } else {
            return Err(error("special tracked workspace file cannot be carried"));
        }
        let after = fs::symlink_metadata(&absolute).map_err(error)?;
        let stamp = |value: &fs::Metadata| {
            (
                value.dev(),
                value.ino(),
                value.mode(),
                value.len(),
                value.mtime(),
                value.mtime_nsec(),
                value.ctime(),
                value.ctime_nsec(),
            )
        };
        if stamp(&metadata) != stamp(&after) {
            return Err(error("tracked file changed while reading"));
        }
    }
    Ok(Tracked {
        sha256: hex(&digest.finalize()),
        rewritten,
    })
}
