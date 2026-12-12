use crate::runtimes::{ReadBudget, ReadInput};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::SystemTime,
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

pub fn discover(home: &Path, budget: &mut ReadBudget) -> Vec<(String, SystemTime)> {
    let mut sessions = Vec::new();
    if let Ok(entries) = fs::read_dir(home.join("antigravity-cli/conversations")) {
        for entry in entries.take(4096).flatten() {
            if !budget.available() {
                break;
            }
            budget.consume(1);
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "db") {
                continue;
            }
            if let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|id| valid_id(id))
                && entry.file_type().is_ok_and(|kind| kind.is_file())
                && let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified())
            {
                sessions.push((id.to_owned(), modified));
            }
        }
    }
    sessions.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    sessions
}

pub fn selected(input: &ReadInput<'_>, budget: &mut ReadBudget) -> Option<String> {
    if !input.running {
        return None;
    }
    let mut sessions = discover(input.config, budget)
        .into_iter()
        .filter_map(|(id, _)| {
            if input
                .expected_session
                .is_some_and(|expected| expected != id)
            {
                return None;
            }
            let expected = path(input.config, &id)?;
            let metadata = fs::symlink_metadata(&expected).ok()?;
            input
                .opened
                .iter()
                .any(|file| {
                    input.processes.contains(&file.process)
                        && file.path == expected
                        && metadata.dev() == file.device
                        && metadata.ino() == file.inode
                })
                .then_some(id)
        });
    let first = sessions.next()?;
    sessions.next().is_none().then_some(first)
}
