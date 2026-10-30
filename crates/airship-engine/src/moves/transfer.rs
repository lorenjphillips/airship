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

#[cfg(test)]
mod tests {
    use super::*;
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
