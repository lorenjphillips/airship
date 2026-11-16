use airship_protocol::public::{ErrorRecord, FolderEntry, FolderPage};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

fn error(message: impl Into<String>) -> ErrorRecord {
    let mut failure = ErrorRecord::registered("invalid_value", message)
        .unwrap_or_else(|| ErrorRecord::usage("Folder is unavailable"));
    failure.hint = Some(
        "Refresh this folder, choose Home, or enter an existing folder on the selected host."
            .into(),
    );
    failure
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
    prefix: &str,
    limit: usize,
) -> Result<FolderPage, ErrorRecord> {
    if !(1..=200).contains(&limit) || requested.len() > 4096 || prefix.len() > 255 {
        return Err(error(
            "Use a limit from 1 to 200, a path up to 4096 bytes and a prefix up to 255 bytes",
        ));
    }
    let directory = crate::paths::working_directory(home, Some(requested), home)
        .map_err(|failure| error(format!("Folder unavailable: {failure}")))?;
    let prefix = prefix.to_lowercase();
    let started = Instant::now();
    let mut entries = BTreeMap::new();
    let mut truncated = false;
    for (index, entry) in fs::read_dir(&directory)
        .map_err(|failure| error(format!("Cannot browse this folder: {failure}")))?
        .enumerate()
    {
        if index >= 20_000 || started.elapsed() > Duration::from_secs(2) {
            truncated = true;
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.to_lowercase().starts_with(&prefix) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() && !(kind.is_symlink() && entry.path().is_dir()) {
            continue;
        }
        entries.insert(name, (entry.path(), kind.is_symlink()));
        if entries.len() > limit {
            entries.pop_last();
            truncated = true;
        }
    }
    let mut page = FolderPage {
        host: host.into(),
        home: display(
            &home
                .canonicalize()
                .map_err(|failure| error(failure.to_string()))?,
        )?,
        path: display(&directory)?,
        parent: directory.parent().map(display).transpose()?,
        entries: Vec::new(),
        truncated,
    };
    for (name, (path, symlink)) in entries {
        page.entries.push(FolderEntry {
            name,
            path: display(&path)?,
            repository: !symlink && fs::symlink_metadata(path.join(".git")).is_ok(),
            symlink,
        });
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
        let first = browse("box-b", &home, "~", "", 2).map_err(|failure| failure.message)?;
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
        assert!(first.truncated);
        let narrowed = browse("box-b", &home, "", "C-F", 2).map_err(|failure| failure.message)?;
        assert_eq!(
            narrowed
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["c-folder"]
        );
        assert!(!narrowed.truncated);
        assert!(
            browse("box-b", &home, "~/empty", "", 200)
                .map_err(|failure| failure.message)?
                .entries
                .is_empty()
        );
        assert!(browse("box-b", &home, "~/missing", "", 2).is_err());
        assert!(browse("box-b", &home, "~/draft.txt", "", 2).is_err());
        assert!(browse("box-b", &home, "~", "", 201).is_err());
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
        let page = browse("box-b", &home, "~", "", 200).map_err(|failure| failure.message)?;
        assert_eq!(page.entries.len(), 1);
        assert!(page.entries[0].symlink);
        assert_eq!(
            page.entries[0].path,
            display(&home.join("linked")).map_err(|failure| failure.message)?
        );
        let selected = browse("box-b", &home, &page.entries[0].path, "", 200)
            .map_err(|failure| failure.message)?;
        assert_eq!(
            selected.path,
            display(&external).map_err(|failure| failure.message)?
        );
        assert_eq!(selected.entries[0].name, "nested");
        Ok(())
    }
}
