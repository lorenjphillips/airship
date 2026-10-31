use airship_protocol::public::{ErrorRecord, FolderEntry, FolderPage};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize)]
struct Cursor {
    host: String,
    path: String,
    stamp: (u64, u64, i64, i64),
    after: String,
}

fn error(message: impl Into<String>) -> ErrorRecord {
    let mut failure = ErrorRecord::registered("invalid_value", message)
        .unwrap_or_else(|| ErrorRecord::usage("Folder is unavailable"));
    failure.hint = Some(
        "Refresh this folder, choose Home, or enter an existing folder on the selected host."
            .into(),
    );
    failure
}

fn stamp(path: &Path) -> Result<(u64, u64, i64, i64), ErrorRecord> {
    let metadata = fs::metadata(path).map_err(|failure| error(failure.to_string()))?;
    Ok((
        metadata.dev(),
        metadata.ino(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    ))
}

fn display(path: &Path) -> Result<String, ErrorRecord> {
    let text = path
        .to_str()
        .ok_or_else(|| error("Folder path is not valid UTF-8"))?;
    if text.len() > 4096 {
        return Err(error("Folder path exceeds 4096 bytes"));
    }
    Ok(text.into())
}

pub fn browse(
    host: &str,
    home: &Path,
    requested: &str,
    cursor: Option<&str>,
    limit: usize,
) -> Result<FolderPage, ErrorRecord> {
    if !(1..=200).contains(&limit) || requested.len() > 4096 {
        return Err(error(
            "Use a page limit from 1 to 200 and a path up to 4096 bytes",
        ));
    }
    let directory = crate::paths::working_directory(home, Some(requested), home)
        .map_err(|failure| error(format!("Folder unavailable: {failure}")))?;
    let path = display(&directory)?;
    let stamp = stamp(&directory)?;
    let cursor = cursor
        .map(|value| {
            if value.len() > 32 * 1024 {
                return Err(error("Folder cursor is too large; refresh the folder"));
            }
            let cursor: Cursor = serde_json::from_str(value)
                .map_err(|_| error("Folder cursor is invalid; refresh the folder"))?;
            if cursor.host != host || cursor.path != path || cursor.stamp != stamp {
                return Err(error("Folder changed; refresh before loading more folders"));
            }
            Ok(cursor)
        })
        .transpose()?;
    let started = Instant::now();
    let mut entries = BTreeMap::new();
    for (index, entry) in fs::read_dir(&directory)
        .map_err(|failure| error(format!("Cannot browse this folder: {failure}")))?
        .enumerate()
    {
        if index >= 20_000 || started.elapsed() > Duration::from_secs(2) {
            return Err(error(
                "Folder listing is too large; enter a more specific folder path",
            ));
        }
        let entry = entry.map_err(|failure| error(failure.to_string()))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if cursor.as_ref().is_some_and(|cursor| name <= cursor.after) {
            continue;
        }
        let kind = entry
            .file_type()
            .map_err(|failure| error(failure.to_string()))?;
        if !kind.is_dir() && !(kind.is_symlink() && entry.path().is_dir()) {
            continue;
        }
        entries.insert(name, (entry.path(), kind.is_symlink()));
        if entries.len() > limit + 1 {
            entries.pop_last();
        }
    }
    if self::stamp(&directory)? != stamp {
        return Err(error("Folder changed while browsing; refresh the folder"));
    }
    let mut page = FolderPage {
        host: host.into(),
        home: display(
            &home
                .canonicalize()
                .map_err(|failure| error(failure.to_string()))?,
        )?,
        path: path.clone(),
        parent: directory.parent().map(display).transpose()?,
        entries: Vec::new(),
        next_cursor: None,
    };
    let mut bytes = 0;
    for (name, (path, symlink)) in entries {
        let entry = FolderEntry {
            name,
            path: display(&path)?,
            repository: !symlink && fs::symlink_metadata(path.join(".git")).is_ok(),
            symlink,
        };
        let size = serde_json::to_vec(&entry)
            .map_err(|failure| error(failure.to_string()))?
            .len();
        if page.entries.len() >= limit || bytes + size > 256 * 1024 {
            page.next_cursor = page
                .entries
                .last()
                .map(|last| {
                    serde_json::to_string(&Cursor {
                        host: page.host.clone(),
                        path: page.path.clone(),
                        stamp,
                        after: last.name.clone(),
                    })
                })
                .transpose()
                .map_err(|failure| error(failure.to_string()))?;
            break;
        }
        bytes += size;
        page.entries.push(entry);
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let path = std::env::temp_dir().join(format!(
                "airship-folders-{}-{}",
                std::process::id(),
                crate::operations::random_hex(8)?
            ));
            fs::create_dir_all(&path)?;
            Ok(Self(path.canonicalize()?))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn destination_home_does_not_use_source_account_or_airship_storage()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let source = fixture.0.join("source-account");
        let destination = fixture.0.join("destination-account");
        fs::create_dir_all(source.join("project"))?;
        fs::create_dir_all(destination.join("project"))?;
        for requested in ["", "~", "~/"] {
            assert_eq!(
                crate::paths::working_directory(&destination, Some(requested), &source)?,
                destination
            );
        }
        assert_eq!(
            crate::paths::working_directory(&destination, Some("~/project"), &source)?,
            destination.join("project")
        );
        assert_eq!(
            crate::paths::working_directory(&destination, None, &source)?,
            source
        );
        assert_eq!(
            crate::paths::working_directory(&destination, Some("project"), &source)?,
            source.join("project")
        );
        assert!(crate::paths::working_directory(&destination, Some("~/missing"), &source).is_err());
        assert!(
            crate::paths::working_directory(&destination, Some("~source/project"), &source)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn browsing_is_host_local_bounded_and_does_not_read_or_modify_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let home = fixture.0.join("destination-account");
        for name in ["a-project/.git", "b-folder", "c-folder", "empty"] {
            fs::create_dir_all(home.join(name))?;
        }
        fs::write(home.join("draft.txt"), "unsaved exact answer")?;
        let first = browse("box-b", &home, "~", None, 2).map_err(|failure| failure.message)?;
        assert_eq!(first.host, "box-b");
        assert_eq!(
            first.path,
            display(&home).map_err(|failure| failure.message)?
        );
        assert_eq!(
            first
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["a-project", "b-folder"]
        );
        assert!(first.entries[0].repository);
        assert!(browse("box-c", &home, "~", first.next_cursor.as_deref(), 2).is_err());
        let second = browse("box-b", &home, "", first.next_cursor.as_deref(), 2)
            .map_err(|failure| failure.message)?;
        assert_eq!(
            second
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["c-folder", "empty"]
        );
        assert_eq!(second.next_cursor, None);
        assert!(
            browse("box-b", &home, "~/empty", None, 200)
                .map_err(|failure| failure.message)?
                .entries
                .is_empty()
        );
        assert!(browse("box-b", &home, "~/empty", first.next_cursor.as_deref(), 2).is_err());
        fs::create_dir(home.join("new"))?;
        assert!(browse("box-b", &home, "~", first.next_cursor.as_deref(), 2).is_err());
        assert!(browse("box-b", &home, "~/missing", None, 2).is_err());
        assert!(browse("box-b", &home, "~/draft.txt", None, 2).is_err());
        assert!(browse("box-b", &home, "~", None, 201).is_err());
        assert_eq!(
            fs::read_to_string(home.join("draft.txt"))?,
            "unsaved exact answer"
        );
        Ok(())
    }

    #[test]
    fn symlink_navigation_is_explicit_and_returns_canonical_destination()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let home = fixture.0.join("destination-account");
        let external = fixture.0.join("external-project");
        fs::create_dir_all(&home)?;
        fs::create_dir_all(external.join("nested"))?;
        symlink(&external, home.join("linked"))?;
        symlink(home.join("missing"), home.join("broken"))?;
        let page = browse("box-b", &home, "~", None, 200).map_err(|failure| failure.message)?;
        assert_eq!(page.entries.len(), 1);
        assert!(page.entries[0].symlink);
        assert_eq!(
            page.entries[0].path,
            display(&home.join("linked")).map_err(|failure| failure.message)?
        );
        let selected = browse("box-b", &home, &page.entries[0].path, None, 200)
            .map_err(|failure| failure.message)?;
        assert_eq!(
            selected.path,
            display(&external).map_err(|failure| failure.message)?
        );
        assert_eq!(selected.entries[0].name, "nested");
        Ok(())
    }
}
