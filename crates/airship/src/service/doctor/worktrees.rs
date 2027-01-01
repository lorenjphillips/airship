use super::*;
use airship_engine::units::{self as engine, Unit};
use std::{fs, time::Instant};

const LIMIT: Duration = Duration::from_millis(500);

fn warning(detail: &str) -> Check {
    Check::new(
        "storage.worktrees",
        Level::Warn,
        "Managed worktree scan incomplete (size not measured)",
    )
    .detail(detail)
    .remedy("Check access to the managed worktree directory and run airship doctor again.")
}

pub(super) async fn check(service: &Service) -> Option<Check> {
    static SLOTS: Semaphore = Semaphore::const_new(4);
    let root = Paths::worktrees_in(&service.home);
    let deadline = Instant::now() + LIMIT;
    let read = async {
        let permit = SLOTS.try_acquire().map_err(|_| "Worktree scan busy")?;
        let writer = service.writer.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            scan(&root, deadline, |path| {
                let query = units::Selection::Worktree(path.display().to_string());
                let reply = writer
                    .submit_blocking(storage::DbRequest::Units(engine::Request::Select(query)));
                match reply {
                    Ok(storage::DbReply::Units(engine::Reply::Selected(mut rows))) => {
                        Ok(rows.pop())
                    }
                    _ => Err(io::Error::other("Unit ownership unavailable")),
                }
            })
        })
        .await
        .map_err(|_| "Worktree scan failed")?
        .map_err(|_| "Managed worktrees could not be read")
    };
    match tokio::time::timeout(LIMIT, read).await {
        Ok(Ok(check)) => check,
        Ok(Err(reason)) => Some(warning(reason)),
        Err(_) => Some(warning("Worktree scan timed out")),
    }
}

fn present<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn scan(
    root: &Path,
    deadline: Instant,
    lookup: impl Fn(&Path) -> io::Result<Option<Unit>>,
) -> io::Result<Option<Check>> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Ok(metadata) if metadata.is_dir() => {}
        _ => return Err(io::Error::other("invalid worktree root")),
    }
    let mut rows = Vec::new();
    let mut directories = vec![root.to_owned()];
    let mut remaining = 1024;
    'scan: while let Some(directory) = directories.pop() {
        let Some(entries) = present(fs::read_dir(&directory))? else {
            continue;
        };
        for entry in entries {
            if remaining == 0 || rows.len() == 32 || Instant::now() >= deadline {
                rows.push("Worktree scan incomplete (limit reached)".into());
                break 'scan;
            }
            remaining -= 1;
            let Some(entry) = present(entry)? else {
                continue;
            };
            if !present(entry.file_type())?.is_some_and(|kind| kind.is_dir()) {
                continue;
            }
            let path = entry.path();
            match present(fs::symlink_metadata(path.join(".git")))? {
                Some(marker) if marker.is_file() => {}
                None => {
                    if directory == root {
                        directories.push(path);
                    }
                    continue;
                }
                _ => continue,
            }
            let mut row = path.display().to_string();
            if let Some(owner) = lookup(&path)? {
                if owner.closed.is_none() {
                    continue;
                }
                row.push_str(&format!(" ({})", owner.name));
                if let Some(reason) = &owner.diagnostic {
                    row.push(' ');
                    row.extend(reason.chars().take(512));
                }
            }
            rows.push(row);
        }
    }
    Ok((!rows.is_empty()).then(|| {
        Check::new(
            "storage.worktrees",
            Level::Warn,
            "Managed worktrees without an open owner (size not measured)",
        )
        .detail(rows.join("\n"))
        .remedy("Review each worktree and save any local work. Resume the unit if needed or use git worktree remove from its source repository when finished.")
    }))
}
