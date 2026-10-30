use super::session;
use crate::{runtimes::AdapterError, transport::move_scope::Chunk};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, AdapterError>;

pub fn files(root: &Path) -> Result<Vec<PathBuf>> {
    fn walk(
        root: &Path,
        relative: &Path,
        result: &mut Vec<PathBuf>,
        total: &mut u64,
    ) -> Result<()> {
        let mut entries = fs::read_dir(root.join(relative))
            .map_err(session::error)?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(session::error)?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = relative.join(entry.file_name());
            let metadata = fs::symlink_metadata(entry.path()).map_err(session::error)?;
            if metadata.file_type().is_symlink() {
                return Err(session::error("bundle contains a symlink"));
            }
            if metadata.is_dir() {
                walk(root, &path, result, total)?;
            } else if metadata.is_file() {
                *total = total
                    .checked_add(metadata.len())
                    .ok_or_else(|| session::error("bundle size overflow"))?;
                if *total > 500 * 1024 * 1024
                    || metadata.len() > 100 * 1024 * 1024
                    || result.len() >= 20000
                {
                    return Err(session::error("bundle transfer bound reached"));
                }
                result.push(path);
            } else {
                return Err(session::error("bundle contains a special file"));
            }
        }
        Ok(())
    }
    let mut result = Vec::new();
    walk(root, Path::new(""), &mut result, &mut 0)?;
    Ok(result)
}

pub fn receive(root: &Path, path: &Path, chunk: &Chunk) -> Result<()> {
    session::relative(path)?;
    if chunk.total > 100 * 1024 * 1024
        || chunk.bytes.len() > 128 * 1024
        || chunk
            .offset
            .checked_add(chunk.bytes.len() as u64)
            .is_none_or(|end| end > chunk.total)
        || crate::operations::hash(&chunk.bytes) != chunk.sha256
    {
        return Err(session::error("invalid bundle chunk"));
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        session::directory(root, parent)?;
    }
    let destination = root.join(path);
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&destination)
        .map_err(session::error)?;
    let length = file.metadata().map_err(session::error)?.len();
    let end = chunk.offset + chunk.bytes.len() as u64;
    if length > chunk.total || chunk.offset > length {
        return Err(session::error("out-of-order bundle chunk"));
    }
    file.seek(SeekFrom::Start(chunk.offset))
        .map_err(session::error)?;
    if chunk.offset < length {
        if end > length {
            return Err(session::error("overlapping bundle chunk"));
        }
        let mut previous = vec![0; chunk.bytes.len()];
        file.read_exact(&mut previous).map_err(session::error)?;
        if previous != chunk.bytes {
            return Err(session::error("bundle chunk replay differs"));
        }
    } else {
        file.write_all(&chunk.bytes).map_err(session::error)?;
        file.sync_all().map_err(session::error)?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct File {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
}

pub fn inventory(root: &Path) -> Result<Vec<File>> {
    files(root)?
        .into_iter()
        .map(|path| {
            let bytes = session::read(root, &path)?;
            Ok(File {
                path,
                sha256: crate::operations::hash(&bytes),
                bytes: bytes.len() as u64,
            })
        })
        .collect()
}

pub fn cache_chunk(cache: &Path, digest: &str, chunk: &Chunk) -> Result<()> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(session::error("invalid pre-copy digest"));
    }
    receive(cache, Path::new(digest), chunk)?;
    if chunk.offset + chunk.bytes.len() as u64 == chunk.total
        && crate::operations::hash(&session::read(cache, Path::new(digest))?) != digest
    {
        return Err(session::error("pre-copy content digest mismatch"));
    }
    files(cache)?;
    Ok(())
}

pub fn reconcile(root: &Path, cache: &Path, inventory: &[File]) -> Result<Vec<PathBuf>> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut expected = BTreeMap::new();
    let mut total = 0u64;
    for entry in inventory {
        session::relative(&entry.path)?;
        total = total
            .checked_add(entry.bytes)
            .ok_or_else(|| session::error("bundle size overflow"))?;
        if expected.insert(entry.path.clone(), entry).is_some()
            || inventory.len() > 20000
            || entry.bytes > 100 * 1024 * 1024
            || total > 500 * 1024 * 1024
            || entry.sha256.len() != 64
            || !entry
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(session::error("invalid final transfer inventory"));
        }
    }
    for path in expected.keys() {
        if path
            .ancestors()
            .skip(1)
            .any(|parent| expected.contains_key(parent))
        {
            return Err(session::error("transfer inventory overlaps a parent file"));
        }
    }
    for path in files(root)? {
        let bytes = session::read(root, &path)?;
        if expected.get(&path).is_none_or(|entry| {
            entry.bytes != bytes.len() as u64 || entry.sha256 != crate::operations::hash(&bytes)
        }) {
            fs::remove_file(root.join(path)).map_err(session::error)?;
        }
    }
    fn prune(root: &Path) -> Result<()> {
        for entry in fs::read_dir(root).map_err(session::error)? {
            let entry = entry.map_err(session::error)?;
            if entry.file_type().map_err(session::error)?.is_dir() {
                prune(&entry.path())?;
                if fs::read_dir(entry.path())
                    .map_err(session::error)?
                    .next()
                    .is_none()
                {
                    fs::remove_dir(entry.path()).map_err(session::error)?;
                }
            }
        }
        Ok(())
    }
    prune(root)?;
    let mut missing = Vec::new();
    let retained: BTreeSet<_> = inventory
        .iter()
        .map(|entry| entry.sha256.as_str())
        .collect();
    for entry in inventory {
        if root
            .join(&entry.path)
            .try_exists()
            .map_err(session::error)?
        {
            continue;
        }
        let cached = Path::new(&entry.sha256);
        if cache.join(cached).try_exists().map_err(session::error)? {
            let bytes = session::read(cache, cached)?;
            if bytes.len() as u64 != entry.bytes || crate::operations::hash(&bytes) != entry.sha256
            {
                return Err(session::error(
                    "retained pre-copy content differs from final inventory",
                ));
            }
            session::put(root, &entry.path, &bytes)?;
        } else {
            missing.push(entry.path.clone());
        }
    }
    for path in files(cache)? {
        if !path
            .to_str()
            .is_some_and(|digest| retained.contains(digest))
        {
            fs::remove_file(cache.join(path)).map_err(session::error)?;
        }
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn final_inventory_reuses_unchanged_bytes_and_removes_deleted_content()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-precopy-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let source = session::directory(&root, Path::new("source"))?;
        let cache = session::directory(&root, Path::new("cache"))?;
        let destination = session::directory(&root, Path::new("destination"))?;
        for (path, bytes) in [
            ("retained", b"stable".as_slice()),
            ("changed", b"old"),
            ("removed", b"deleted"),
            ("session/turns", b"history"),
        ] {
            session::put(&source, Path::new(path), bytes)?;
            cache_chunk(
                &cache,
                &crate::operations::hash(bytes),
                &Chunk {
                    offset: 0,
                    total: bytes.len() as u64,
                    sha256: crate::operations::hash(bytes),
                    bytes: bytes.to_vec(),
                },
            )?;
        }
        session::put(&destination, Path::new("removed"), b"deleted")?;
        session::put(&destination, Path::new("shape/child"), b"obsolete")?;
        fs::remove_file(source.join("removed"))?;
        fs::write(source.join("changed"), b"new")?;
        session::put(&source, Path::new("added"), b"new file")?;
        session::put(&source, Path::new("shape"), b"now a file")?;
        let final_files = inventory(&source)?;
        let missing = reconcile(&destination, &cache, &final_files)?;
        assert_eq!(
            missing,
            vec![
                PathBuf::from("added"),
                PathBuf::from("changed"),
                PathBuf::from("shape")
            ]
        );
        assert!(!destination.join("removed").exists());
        assert!(!cache.join(crate::operations::hash(b"deleted")).exists());
        assert_eq!(
            session::read(&destination, Path::new("session/turns"))?,
            b"history"
        );
        for path in missing {
            let bytes = session::read(&source, &path)?;
            receive(
                &destination,
                &path,
                &Chunk {
                    offset: 0,
                    total: bytes.len() as u64,
                    sha256: crate::operations::hash(&bytes),
                    bytes,
                },
            )?;
        }
        assert_eq!(inventory(&destination)?, final_files);
        assert!(reconcile(&destination, &cache, &final_files)?.is_empty());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn final_inventory_rejects_corrupt_precopy_and_escaping_paths()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-precopy-invalid-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let cache = session::directory(&root, Path::new("cache"))?;
        let destination = session::directory(&root, Path::new("destination"))?;
        let digest = crate::operations::hash(b"original");
        session::put(&cache, Path::new(&digest), b"tampered")?;
        let file = File {
            path: "file".into(),
            sha256: digest,
            bytes: 8,
        };
        assert!(reconcile(&destination, &cache, &[file.clone()]).is_err());
        assert!(!destination.join("file").exists());
        session::put(&destination, Path::new("sentinel"), b"retained")?;
        assert!(
            reconcile(
                &destination,
                &cache,
                &[File {
                    path: "../escape".into(),
                    ..file
                }]
            )
            .is_err()
        );
        assert_eq!(
            session::read(&destination, Path::new("sentinel"))?,
            b"retained"
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn duplicate_chunks_are_inert_and_differing_replays_fail()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-move-transfer-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        let chunk = Chunk {
            offset: 0,
            total: 3,
            sha256: crate::operations::hash(b"abc"),
            bytes: b"abc".to_vec(),
        };
        receive(&root, Path::new("file"), &chunk)?;
        receive(&root, Path::new("file"), &chunk)?;
        let different = Chunk {
            sha256: crate::operations::hash(b"abd"),
            bytes: b"abd".to_vec(),
            ..chunk.clone()
        };
        assert!(receive(&root, Path::new("file"), &different).is_err());
        assert!(receive(&root, Path::new("../escape"), &chunk).is_err());
        assert!(receive(&root, Path::new("gap"), &Chunk { offset: 1, ..chunk }).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
