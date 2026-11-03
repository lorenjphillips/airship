use super::{command, session};
use crate::runtimes::AdapterError;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

type Result<T> = std::result::Result<T, AdapterError>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Job {
    pub directory: PathBuf,
    pub argv: Vec<String>,
}

pub const SCAN_BOUND: usize = 20000;

pub fn plan(root: &Path) -> Result<Vec<Job>> {
    scan(root)?.ok_or_else(|| session::error("dependency detector bound reached"))
}

pub fn scan(root: &Path) -> Result<Option<Vec<Job>>> {
    fn walk(
        root: &Path,
        relative: &Path,
        jobs: &mut BTreeMap<(PathBuf, String), Job>,
        count: &mut usize,
    ) -> Result<bool> {
        for entry in fs::read_dir(root.join(relative)).map_err(session::error)? {
            let entry = entry.map_err(session::error)?;
            *count += 1;
            if *count > SCAN_BOUND {
                return Ok(false);
            }
            let metadata = fs::symlink_metadata(entry.path()).map_err(session::error)?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if metadata.is_dir() {
                if !matches!(
                    name.as_ref(),
                    ".git"
                        | "node_modules"
                        | ".venv"
                        | "venv"
                        | "target"
                        | "vendor"
                        | "deps"
                        | ".dart_tool"
                        | ".yarn"
                        | "__pycache__"
                ) && !walk(root, &relative.join(entry.file_name()), jobs, count)?
                {
                    return Ok(false);
                }
                continue;
            }
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                continue;
            }
            let directory = root.join(relative);
            let has = |name: &str| directory.join(name).exists();
            if name.starts_with("requirements") && name.ends_with(".txt") && has(".venv/pyvenv.cfg")
            {
                let config = fs::read_to_string(directory.join(".venv/pyvenv.cfg"))
                    .map_err(session::error)?;
                let version = config
                    .lines()
                    .find_map(|line| line.strip_prefix("version = "))
                    .map(|version| version.split('.').take(2).collect::<Vec<_>>().join("."))
                    .filter(|version| {
                        version
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || byte == b'.')
                    })
                    .ok_or_else(|| session::error("source virtual environment version missing"))?;
                let script = format!(
                    "python{version} -m venv .venv && .venv/bin/pip install -r '{}'",
                    name.replace('\'', "'\"'\"'")
                );
                jobs.entry((relative.into(), "python".into()))
                    .or_insert(Job {
                        directory: relative.into(),
                        argv: vec!["/bin/sh".into(), "-c".into(), script],
                    });
                continue;
            }
            let argv: Vec<&str> = match name.as_ref() {
                "pnpm-lock.yaml" if has("node_modules") => {
                    vec!["pnpm", "install", "--frozen-lockfile"]
                }
                "package-lock.json" if has("node_modules") => vec!["npm", "ci"],
                "yarn.lock" if has("node_modules") || has(".yarn/install-state.gz") => {
                    if has(".yarnrc.yml") {
                        vec!["yarn", "install", "--immutable"]
                    } else {
                        vec!["yarn", "install", "--frozen-lockfile"]
                    }
                }
                "bun.lock" | "bun.lockb" if has("node_modules") => {
                    vec!["bun", "install", "--frozen-lockfile"]
                }
                "uv.lock" if has(".venv") => {
                    if fs::read_to_string(directory.join("pyproject.toml"))
                        .unwrap_or_default()
                        .contains("[tool.uv.workspace]")
                    {
                        vec!["uv", "sync", "--frozen", "--all-packages"]
                    } else {
                        vec!["uv", "sync", "--frozen"]
                    }
                }
                "poetry.lock" if has(".venv") => {
                    vec!["poetry", "install", "--no-interaction", "--sync"]
                }
                "Pipfile.lock" if has(".venv") => vec!["pipenv", "sync"],
                "Gemfile.lock" if has("vendor/bundle") || has(".bundle/config") => {
                    vec!["bundle", "install"]
                }
                "composer.lock" if has("vendor") => vec!["composer", "install", "--no-interaction"],
                "mix.lock" if has("deps") => vec!["mix", "deps.get"],
                "pubspec.lock" if has(".dart_tool") => vec!["dart", "pub", "get"],
                _ => continue,
            };
            let candidate = Job {
                directory: relative.into(),
                argv: argv.into_iter().map(String::from).collect(),
            };
            let category = match candidate.argv[0].as_str() {
                "pnpm" | "npm" | "yarn" | "bun" => "node",
                "uv" | "poetry" | "pipenv" => "python",
                other => other,
            }
            .to_owned();
            let key = (relative.to_path_buf(), category);
            let rank = |job: &Job| match job.argv[0].as_str() {
                "pnpm" | "uv" => 0,
                "yarn" | "poetry" => 1,
                "bun" | "pipenv" => 2,
                _ => 3,
            };
            if jobs
                .get(&key)
                .is_none_or(|prior| rank(&candidate) < rank(prior))
            {
                jobs.insert(key, candidate);
            }
        }
        Ok(true)
    }
    let mut jobs = BTreeMap::new();
    Ok(walk(root, Path::new(""), &mut jobs, &mut 0)?.then(|| jobs.into_values().collect()))
}

fn execute(
    root: &Path,
    job: &Job,
    environment: &BTreeMap<String, String>,
    timeout: Duration,
    shell: &Path,
) -> Option<String> {
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\"'\"'"));
    let text = job
        .argv
        .iter()
        .map(|value| quote(value))
        .collect::<Vec<_>>()
        .join(" ");
    let text = if job.argv.first().is_some_and(|program| program == "pnpm") {
        format!("if command -v pnpm >/dev/null 2>&1; then {text}; else corepack {text}; fi")
    } else {
        text
    };
    let relative = &job.directory;
    if !relative.as_os_str().is_empty() && session::relative(relative).is_err() {
        return Some("Dependency directory escaped the workspace; installation skipped.".into());
    }
    let directory = root.join(relative);
    if !directory
        .canonicalize()
        .is_ok_and(|path| path.starts_with(root))
    {
        return Some("Dependency directory escaped the workspace; installation skipped.".into());
    }
    let args: Vec<OsString> = vec!["-l".into(), "-c".into(), text.into()];
    match command::run_env(
        shell,
        &args,
        Some(&directory),
        timeout,
        256 * 1024,
        environment,
    ) {
        Ok(output) if output.status.success() => None,
        result => Some(format!(
            "{} failed here ({}); run it before tests.",
            job.argv.join(" "),
            match result {
                Ok(output) => String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .last()
                    .unwrap_or("nonzero exit")
                    .chars()
                    .take(256)
                    .collect::<String>(),
                Err(failure) => failure.to_string(),
            }
        )),
    }
}

pub fn run(
    root: &Path,
    jobs: &[Job],
    environment: &BTreeMap<String, String>,
    timeout: Duration,
) -> Vec<String> {
    let shell = std::env::var_os("SHELL")
        .filter(|value| Path::new(value).is_absolute())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/bin/sh"));
    let mut notes = Vec::new();
    for batch in jobs.chunks(2) {
        let results = std::thread::scope(|scope| {
            let handles: Vec<_> = batch
                .iter()
                .map(|job| {
                    let shell = shell.as_path();
                    scope.spawn(move || execute(root, job, environment, timeout, shell))
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| match handle.join() {
                    Ok(note) => note,
                    Err(_) => Some(
                        "Dependency install worker failed; run dependencies before tests.".into(),
                    ),
                })
                .collect::<Vec<_>>()
        });
        notes.extend(results);
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mirror_rule_requires_the_source_dependency_directory()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-move-deps-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        fs::write(root.join("pnpm-lock.yaml"), b"lockfileVersion: 9\n")?;
        assert!(plan(&root)?.is_empty());
        fs::create_dir(root.join("node_modules"))?;
        assert_eq!(
            plan(&root)?[0].argv,
            vec!["pnpm", "install", "--frozen-lockfile"]
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn scan_reports_the_entry_bound_instead_of_failing()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-move-deps-bound-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        for index in 0..=SCAN_BOUND {
            fs::write(root.join(format!("f{index}")), b"")?;
        }
        assert!(scan(&root)?.is_none());
        assert!(plan(&root).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
