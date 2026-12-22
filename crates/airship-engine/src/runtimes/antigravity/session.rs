use crate::runtimes::ReadInput;
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub fn valid_id(id: &str) -> bool {
    id.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub fn path(home: &Path, id: &str) -> Option<PathBuf> {
    if !valid_id(id) {
        return None;
    }
    let path = home
        .join("antigravity-cli/conversations")
        .join(format!("{id}.db"));
    fs::symlink_metadata(&path).ok()?.is_file().then_some(path)
}

pub fn selected(input: &ReadInput<'_>) -> Option<String> {
    if !input.running {
        return None;
    }
    let sessions: BTreeSet<_> = input
        .opened
        .iter()
        .filter(|file| input.processes.contains(&file.process))
        .filter_map(|file| {
            let id = file.path.file_stem()?.to_str()?;
            if input
                .expected_session
                .is_some_and(|expected| expected != id)
            {
                return None;
            }
            let path = path(input.config, id).filter(|path| *path == file.path)?;
            let metadata = fs::symlink_metadata(path).ok()?;
            (metadata.dev() == file.device && metadata.ino() == file.inode).then(|| id.to_owned())
        })
        .collect();
    let mut sessions = sessions.into_iter();
    let first = sessions.next()?;
    sessions.next().is_none().then_some(first)
}
