use crate::storage::{Result, db, unsigned};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const LIMIT: usize = 2000;
pub(crate) const CANDIDATES: usize = 2 * LIMIT;
const RECENTS: u64 = 500;
const REQUEST_SECONDS: u64 = 7 * 86400;
const PATH_BYTES: usize = 400;
const SKIPPED: [&str; 14] = [
    "Library",
    "Applications",
    "Desktop",
    "Documents",
    "Downloads",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    "node_modules",
    "target",
    "DerivedData",
    "vendor",
    "venv",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    pub cwd: String,
    pub runtime: String,
    pub account: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub uses: u64,
    pub last_used: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub path: String,
    pub name: String,
    pub repository: bool,
    pub branch: Option<String>,
    pub last_used: Option<u64>,
    pub uses: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub depth: usize,
    pub entries: usize,
    pub duration: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            depth: 5,
            entries: 50_000,
            duration: Duration::from_secs(2),
        }
    }
}

pub(crate) fn record(
    connection: &Connection,
    recent: Option<&Recent>,
    request: Option<&str>,
    operation: &str,
    now: u64,
) -> Result<()> {
    if let Some(recent) = recent.filter(|recent| !recent.cwd.is_empty() && recent.cwd.len() <= 4096)
    {
        connection.execute(
            "INSERT INTO launch_recents VALUES(?1,?2,?3,?4,?5,1,?6) ON CONFLICT(cwd) DO UPDATE SET runtime=excluded.runtime,account=excluded.account,model=excluded.model,effort=excluded.effort,uses=uses+1,last_used=excluded.last_used",
            params![recent.cwd, recent.runtime, recent.account, recent.model, recent.effort, db(now)?],
        )?;
        connection.execute(
            "DELETE FROM launch_recents WHERE cwd NOT IN (SELECT cwd FROM launch_recents ORDER BY last_used DESC,cwd LIMIT ?1)",
            [db(RECENTS)?],
        )?;
    }
    if let Some(request) = request {
        connection.execute(
            "DELETE FROM launch_requests WHERE created_at<?1",
            [db(now.saturating_sub(REQUEST_SECONDS))?],
        )?;
        connection.execute(
            "INSERT INTO launch_requests VALUES(?1,?2,?3) ON CONFLICT(request) DO UPDATE SET operation=excluded.operation,created_at=excluded.created_at",
            params![request, operation, db(now)?],
        )?;
    }
    Ok(())
}

pub(crate) fn recents(connection: &Connection) -> Result<Vec<Recent>> {
    let mut statement = connection.prepare(
        "SELECT cwd,runtime,account,model,effort,uses,last_used FROM launch_recents ORDER BY last_used DESC,cwd",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok(Recent {
                cwd: row.get(0)?,
                runtime: row.get(1)?,
                account: row.get(2)?,
                model: row.get(3)?,
                effort: row.get(4)?,
                uses: unsigned(row, 5)?,
                last_used: unsigned(row, 6)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(crate) fn requested(connection: &Connection, request: &str) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT r.operation FROM launch_requests r JOIN operations o ON o.id=r.operation WHERE r.request=?1 AND o.phase NOT IN ('failed','cancelled')",
            [request],
            |row| row.get(0),
        )
        .optional()?)
}

pub fn valid_request(request: &str) -> bool {
    (8..=64).contains(&request.len())
        && request
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn guarded(home: &Path, path: &Path) -> bool {
    path.strip_prefix(home)
        .ok()
        .and_then(|rest| rest.components().next())
        .and_then(|first| first.as_os_str().to_str())
        .is_some_and(|first| SKIPPED[..9].contains(&first))
}

pub fn scan(home: &Path, limits: Limits) -> Vec<PathBuf> {
    let started = Instant::now();
    let mut seen = 0usize;
    let mut found = Vec::new();
    let mut queue = VecDeque::from([(home.to_path_buf(), 0usize)]);
    while let Some((directory, depth)) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        let mut children = Vec::new();
        for entry in entries.flatten() {
            seen += 1;
            if seen > limits.entries || started.elapsed() > limits.duration || found.len() >= LIMIT
            {
                return found;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.')
                || SKIPPED.contains(&name.as_str())
                || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                continue;
            }
            children.push(entry.path());
        }
        children.sort();
        for child in children {
            if fs::symlink_metadata(child.join(".git")).is_ok() {
                found.push(child);
            } else if depth + 1 < limits.depth {
                queue.push_back((child, depth + 1));
            }
        }
    }
    found
}

fn branch(repository: &Path) -> Option<String> {
    let marker = repository.join(".git");
    let directory = if marker.is_dir() {
        marker
    } else {
        let pointer = fs::read_to_string(&marker).ok()?;
        let target = pointer.strip_prefix("gitdir:")?.trim();
        repository.join(target)
    };
    let head = fs::read_to_string(directory.join("HEAD")).ok()?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .filter(|name| !name.is_empty() && name.len() <= 255)
        .map(String::from)
}

fn name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_owned()
}

fn describe(home: &Path, path: &str, last_used: Option<u64>) -> Option<Project> {
    let location = Path::new(path);
    if !location.is_absolute() || path.len() > PATH_BYTES {
        return None;
    }
    let inspect = !guarded(home, location);
    if inspect && !location.is_dir() {
        return None;
    }
    let repository = inspect && fs::symlink_metadata(location.join(".git")).is_ok();
    Some(Project {
        path: path.to_owned(),
        name: name(path),
        repository,
        branch: if repository { branch(location) } else { None },
        last_used,
        uses: 0,
    })
}

pub fn index(home: &Path, used: &[(String, u64)], limits: Limits) -> Vec<Project> {
    let mut latest: BTreeMap<&str, u64> = BTreeMap::new();
    for (path, at) in used {
        let entry = latest.entry(path.as_str()).or_default();
        *entry = (*entry).max(*at);
    }
    let mut ranked: Vec<_> = latest.iter().map(|(path, at)| (*path, *at)).collect();
    ranked.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(right.0)));
    let mut projects: Vec<Project> = Vec::new();
    for (path, at) in ranked.into_iter().take(CANDIDATES) {
        if projects.len() >= LIMIT {
            break;
        }
        projects.extend(describe(home, path, Some(at).filter(|at| *at > 0)));
    }
    let known: BTreeSet<String> = projects
        .iter()
        .map(|project| project.path.clone())
        .collect();
    for repository in scan(home, limits) {
        if projects.len() >= LIMIT {
            break;
        }
        if let Some(path) = repository.to_str().filter(|path| !known.contains(*path)) {
            projects.extend(describe(home, path, None));
        }
    }
    projects
}

pub fn merge(home: &Path, projects: &mut Vec<Project>, recents: &[Recent]) {
    let mut positions: BTreeMap<String, usize> = projects
        .iter()
        .enumerate()
        .map(|(index, project)| (project.path.clone(), index))
        .collect();
    for recent in recents {
        let index = match positions.get(&recent.cwd) {
            Some(index) => *index,
            None => {
                let Some(project) = describe(home, &recent.cwd, None) else {
                    continue;
                };
                projects.push(project);
                positions.insert(recent.cwd.clone(), projects.len() - 1);
                projects.len() - 1
            }
        };
        let project = &mut projects[index];
        project.uses = recent.uses;
        project.last_used = Some(project.last_used.unwrap_or(0).max(recent.last_used));
    }
    projects.sort_by(|left, right| {
        right
            .last_used
            .cmp(&left.last_used)
            .then_with(|| left.path.cmp(&right.path))
    });
    projects.truncate(LIMIT);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
            let path = std::env::temp_dir().join(format!(
                "airship-projects-{}-{}",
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

    fn text(path: &Path) -> String {
        path.display().to_string()
    }

    #[test]
    fn scan_finds_repositories_breadth_first_and_skips_noise()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let home = &fixture.0;
        for directory in [
            "work/alpha/.git",
            "work/alpha/nested/.git",
            "work/group/beta/.git",
            "top/.git",
            ".hidden/secret/.git",
            "Library/cache/.git",
            "Documents/private/.git",
            "work/node_modules/package/.git",
            "a/b/c/d/e/deep/.git",
            "plain/folder",
        ] {
            fs::create_dir_all(home.join(directory))?;
        }
        fs::write(home.join("work/alpha/.git/HEAD"), "ref: refs/heads/main\n")?;
        fs::create_dir_all(home.join("work/linked"))?;
        fs::write(
            home.join("work/linked/.git"),
            "gitdir: ../alpha/.git/worktrees/linked\n",
        )?;
        fs::create_dir_all(home.join("work/alpha/.git/worktrees/linked"))?;
        fs::write(
            home.join("work/alpha/.git/worktrees/linked/HEAD"),
            "ref: refs/heads/feature/one\n",
        )?;
        let found = scan(home, Limits::default());
        assert_eq!(
            found,
            [
                home.join("top"),
                home.join("work/alpha"),
                home.join("work/linked"),
                home.join("work/group/beta"),
            ]
        );
        let projects = index(home, &[], Limits::default());
        assert_eq!(projects.len(), 4);
        assert_eq!(projects[1].name, "alpha");
        assert_eq!(projects[1].branch.as_deref(), Some("main"));
        assert_eq!(projects[2].branch.as_deref(), Some("feature/one"));
        assert!(projects.iter().all(|project| project.repository));
        Ok(())
    }

    #[test]
    fn scan_and_index_are_bounded() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let home = &fixture.0;
        for number in 0..40 {
            fs::create_dir_all(home.join(format!("repo-{number:02}/.git")))?;
        }
        let limited = scan(
            home,
            Limits {
                entries: 10,
                ..Limits::default()
            },
        );
        assert!(limited.is_empty());
        assert!(
            scan(
                home,
                Limits {
                    duration: Duration::ZERO,
                    ..Limits::default()
                }
            )
            .is_empty()
        );
        let used: Vec<_> = (0..LIMIT + 50)
            .map(|number| (format!("{}/repo-{:02}", text(home), number % 40), 1))
            .chain((0..LIMIT + 50).map(|number| (format!("/missing/{number}"), 2)))
            .collect();
        let projects = index(home, &used, Limits::default());
        assert_eq!(projects.len(), 40);
        let mut merged = projects.clone();
        let recents: Vec<_> = (0..LIMIT + 50)
            .map(|number| Recent {
                cwd: text(home),
                runtime: "sample".into(),
                account: "sample:default".into(),
                model: None,
                effort: None,
                uses: number as u64,
                last_used: 9,
            })
            .collect();
        merge(home, &mut merged, &recents);
        assert_eq!(merged.len(), 41);
        assert_eq!(merged[0].path, text(home));
        assert_eq!(merged[0].last_used, Some(9));
        Ok(())
    }

    #[test]
    fn used_directories_rank_first_and_guarded_folders_are_not_inspected()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let home = &fixture.0;
        fs::create_dir_all(home.join("code/app/.git"))?;
        fs::create_dir_all(home.join("notes"))?;
        let guarded = home.join("Documents/absent");
        let used = [
            (text(&home.join("notes")), 50),
            (text(&home.join("code/app")), 70),
            (text(&home.join("code/app")), 60),
            (text(&guarded), 40),
            (text(&home.join("gone")), 90),
            ("relative".to_owned(), 95),
        ];
        let projects = index(home, &used, Limits::default());
        assert_eq!(
            projects
                .iter()
                .map(|project| (project.name.as_str(), project.repository, project.last_used))
                .collect::<Vec<_>>(),
            [
                ("app", true, Some(70)),
                ("notes", false, Some(50)),
                ("absent", false, Some(40)),
            ]
        );
        Ok(())
    }

    #[test]
    fn request_ids_are_plain_tokens() {
        assert!(valid_request("0f8fad5b-d9cb-469f-a165-70867728950e"));
        assert!(!valid_request("short"));
        assert!(!valid_request("has space in the request id"));
        assert!(!valid_request(&"a".repeat(65)));
    }
}
