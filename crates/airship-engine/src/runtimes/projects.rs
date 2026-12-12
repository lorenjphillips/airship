use super::ReadAdapter;
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const DIRECTORY_ENTRIES: usize = 4096;
const HEAD_BYTES: u64 = 64 * 1024;

fn modified(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn children(directory: &Path) -> Vec<PathBuf> {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .take(DIRECTORY_ENTRIES)
        .map(|entry| entry.path())
        .collect()
}

fn newest_first(directory: &Path) -> Vec<PathBuf> {
    let mut entries = children(directory);
    entries.sort();
    entries.reverse();
    entries
}

fn transcript(path: &Path) -> bool {
    path.extension().is_some_and(|kind| kind == "jsonl")
}

fn working_directory(path: &Path) -> Option<String> {
    let mut head = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(HEAD_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    let text = String::from_utf8_lossy(&head);
    let start = text.find("\"cwd\":")? + 6;
    serde_json::Deserializer::from_str(text[start..].trim_start())
        .into_iter::<String>()
        .next()?
        .ok()
        .filter(|cwd| cwd.starts_with('/'))
}

fn folders(config: &Path, limit: usize) -> Vec<(PathBuf, u64)> {
    let mut folders: Vec<_> = children(&config.join("projects"))
        .into_iter()
        .filter(|path| path.is_dir())
        .map(|path| {
            let at = modified(&path);
            (path, at)
        })
        .collect();
    folders.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
    folders.truncate(limit);
    folders
        .into_iter()
        .filter_map(|(folder, _)| {
            children(&folder)
                .into_iter()
                .filter(|path| transcript(path))
                .map(|path| {
                    let at = modified(&path);
                    (path, at)
                })
                .max_by_key(|(_, at)| *at)
        })
        .collect()
}

fn rollouts(config: &Path, limit: usize) -> Vec<(PathBuf, u64)> {
    let mut files = Vec::new();
    for year in newest_first(&config.join("sessions")) {
        for month in newest_first(&year) {
            for day in newest_first(&month) {
                for file in newest_first(&day) {
                    if files.len() >= limit {
                        return files;
                    }
                    if transcript(&file) {
                        let at = modified(&file);
                        files.push((file, at));
                    }
                }
            }
        }
    }
    files
}

impl ReadAdapter {
    pub fn project_history(self, config: &Path, limit: usize) -> Vec<(String, u64)> {
        let files = match self {
            Self::Antigravity => Vec::new(),
            Self::Claude => folders(config, limit),
            Self::Codex => rollouts(config, limit),
        };
        let mut latest: BTreeMap<String, u64> = BTreeMap::new();
        for (file, at) in files {
            if let Some(cwd) = working_directory(&file) {
                let entry = latest.entry(cwd).or_default();
                *entry = (*entry).max(at);
            }
        }
        latest.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let path = std::env::temp_dir().join(format!(
                "airship-history-{}-{}",
                std::process::id(),
                crate::operations::random_hex(8)?
            ));
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn histories_yield_working_directories_within_the_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let claude = fixture.0.join("claude");
        for (folder, cwd) in [
            ("-fixture-one", "/fixture/one"),
            ("-fixture-two", "/fixture/two"),
        ] {
            fs::create_dir_all(claude.join("projects").join(folder))?;
            fs::write(
                claude.join("projects").join(folder).join("session.jsonl"),
                format!(
                    "{{\"type\":\"summary\"}}\n{{\"type\":\"user\",\"cwd\": \"{cwd}\",\"message\":{{}}}}\n"
                ),
            )?;
        }
        fs::create_dir_all(claude.join("projects/-empty"))?;
        fs::write(claude.join("projects/-empty/notes.txt"), "\"cwd\":\"/no\"")?;
        let found = ReadAdapter::Claude.project_history(&claude, 10);
        assert_eq!(
            found.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
            ["/fixture/one", "/fixture/two"]
        );
        assert!(found.iter().all(|row| row.1 > 0));
        assert_eq!(ReadAdapter::Claude.project_history(&claude, 0).len(), 0);

        let codex = fixture.0.join("codex");
        for (day, name, cwd) in [
            ("2026/01/02", "rollout-a.jsonl", "/fixture/old"),
            ("2026/03/04", "rollout-b.jsonl", "/fixture/new"),
            ("2026/03/04", "rollout-c.jsonl", "relative"),
        ] {
            fs::create_dir_all(codex.join("sessions").join(day))?;
            fs::write(
                codex.join("sessions").join(day).join(name),
                format!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"s\",\"cwd\":\"{cwd}\"}}}}\n"
                ),
            )?;
        }
        let found = ReadAdapter::Codex.project_history(&codex, 10);
        assert_eq!(
            found.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
            ["/fixture/new", "/fixture/old"]
        );
        let newest = ReadAdapter::Codex.project_history(&codex, 2);
        assert_eq!(newest.len(), 1);
        assert_eq!(newest[0].0, "/fixture/new");
        assert!(
            ReadAdapter::Codex
                .project_history(&fixture.0.join("absent"), 10)
                .is_empty()
        );
        Ok(())
    }
}
