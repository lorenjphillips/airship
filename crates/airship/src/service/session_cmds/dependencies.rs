use super::*;

pub(super) fn dependency_plan(root: &Path) -> io::Result<Vec<Value>> {
    let git = units::executable("git");
    let capture = |args: &[&str]| -> io::Result<String> {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let output = session_ops::run_command(&git, &args, root, Duration::from_secs(10))?;
        if !output.status.success() {
            return Err(io::Error::other("git read failed"));
        }
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let repository = capture(&["rev-parse", "--show-toplevel"]).is_ok();
    if repository {
        let head = capture(&["rev-parse", "--verify", "HEAD^{commit}"])?;
        let upstream = capture(&["rev-parse", "--abbrev-ref", "@{upstream}"])
            .or_else(|_| capture(&["symbolic-ref", "refs/remotes/origin/HEAD"]));
        let base = match upstream {
            Ok(upstream) => {
                capture(&["merge-base", "HEAD", upstream.trim()]).unwrap_or_else(|_| head.clone())
            }
            Err(_) => head,
        };
        let base = base.trim();
        if let Ok(config) = capture(&["show", &format!("{base}:.airship/move.json")]) {
            let config: Value = serde_json::from_str(&config).map_err(io::Error::other)?;
            if let Some(jobs) = config.get("rehydrate") {
                let jobs = jobs.as_array().ok_or_else(|| {
                    io::Error::other("rehydrate configuration requires argv arrays")
                })?;
                return jobs
                    .iter()
                    .enumerate()
                    .map(|(index, args)| {
                        let args = args
                            .as_array()
                            .filter(|args| !args.is_empty() && args.iter().all(Value::is_string))
                            .ok_or_else(|| {
                                io::Error::other(
                                    "rehydrate configuration requires nonempty argv arrays",
                                )
                            })?;
                        Ok(json!({"id":format!("repo-{index}"),"dir":".","argv":args}))
                    })
                    .collect();
            }
        }
        if capture(&["cat-file", "-e", &format!("{base}:.airship/rehydrate")]).is_ok() {
            return Err(io::Error::other(
                "repository rehydrate script requires a trusted executable job contract",
            ));
        }
    }
    let mut files = Vec::new();
    if repository {
        files = capture(&["ls-files", "-z"])?
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .collect();
    } else {
        dependency_files(root, root, &mut files)?;
    }
    files.sort();
    let mut jobs = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for file in files {
        if jobs.len() >= 1024 {
            return Err(io::Error::other("dependency job limit exceeded"));
        }
        let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let directory = file.parent().unwrap_or(Path::new("."));
        if root
            .join(&file)
            .symlink_metadata()?
            .file_type()
            .is_symlink()
        {
            continue;
        }
        let argv: Vec<String> = match name {
            "pnpm-lock.yaml" => vec!["pnpm", "install", "--frozen-lockfile"],
            "package-lock.json" => vec!["npm", "ci"],
            "yarn.lock" => vec![
                "yarn",
                "install",
                if root.join(directory).join(".yarnrc.yml").is_file() {
                    "--immutable"
                } else {
                    "--frozen-lockfile"
                },
            ],
            "bun.lock" | "bun.lockb" => vec!["bun", "install", "--frozen-lockfile"],
            "uv.lock" => vec!["uv", "sync", "--frozen"],
            "poetry.lock" => vec!["poetry", "install", "--no-interaction", "--sync"],
            "Pipfile.lock" => vec!["pipenv", "sync"],
            "Gemfile.lock" => vec!["bundle", "install"],
            "composer.lock" => vec!["composer", "install", "--no-interaction"],
            "mix.lock" => vec!["mix", "deps.get"],
            "pubspec.lock" => vec!["dart", "pub", "get"],
            _ => Vec::new(),
        }
        .into_iter()
        .map(String::from)
        .collect();
        if name.starts_with("requirements") && name.ends_with(".txt") {
            if seen.insert((directory.to_owned(), "python-venv".to_owned())) {
                jobs.push(json!({"id":format!("{}:venv",file.display()),"dir":directory,"argv":["python3","-m","venv",".venv"]}));
            }
            jobs.push(
                json!({"id":file,"dir":directory,"argv":[".venv/bin/pip","install","-r",name]}),
            );
        } else if !argv.is_empty() && seen.insert((directory.to_owned(), argv.join("\0"))) {
            jobs.push(json!({"id":file,"dir":directory,"argv":argv}));
        }
    }
    Ok(jobs)
}

pub(super) fn dependency_files(
    root: &Path,
    directory: &Path,
    files: &mut Vec<PathBuf>,
) -> io::Result<()> {
    if files.len() > 50000 || directory.components().count() > root.components().count() + 32 {
        return Err(io::Error::other("workspace scan limit exceeded"));
    }
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            if [
                ".git",
                "node_modules",
                "target",
                ".venv",
                "vendor",
                "deps",
                ".dart_tool",
            ]
            .iter()
            .any(|name| entry.file_name() == *name)
            {
                continue;
            }
            dependency_files(root, &path, files)?;
        } else if kind.is_file() {
            files.push(
                path.strip_prefix(root)
                    .map_err(io::Error::other)?
                    .to_owned(),
            );
        }
    }
    Ok(())
}
