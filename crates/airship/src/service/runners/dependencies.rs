use super::*;
use airship_framework_default::native;

pub(super) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
fn command_plan(unit: &Unit, directory: &Path, argv: &[String]) -> Result<LaunchPlan, ErrorRecord> {
    if argv.is_empty() {
        return Err(error("invalid_value", "empty dependency command"));
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    if !Path::new(&shell).is_absolute() {
        return Err(error(
            "invalid_value",
            "dependency login shell must be absolute",
        ));
    }
    let command = format!(
        "cd {} && exec {}",
        shell_quote(&directory.display().to_string()),
        argv.iter()
            .map(|arg| shell_quote(arg))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut env = unit.spec.launch.env.clone();
    env.insert("AIRSHIP_UNIT".into(), unit.name.clone());
    env.insert("AIRSHIP_LAUNCH".into(), unit.launch_id.clone());
    Ok(LaunchPlan {
        argv: vec![shell, "-l".into(), "-c".into(), command],
        env,
        files: BTreeMap::new(),
        stdin: Some("/dev/null".into()),
        session_id: None,
        notes: Vec::new(),
        secret_env: BTreeMap::new(),
    })
}
pub(super) fn dependency_limit(runner: Option<&engine_units::Runner>) -> Duration {
    runner
        .filter(|runner| native::gate_runner(&runner.argv))
        .map_or(native::REHYDRATE_LIMIT, |runner| {
            native::rehydrate_limit(&runner.specification)
        })
}
pub(super) async fn dependency(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    key: &str,
    directory: &Path,
    argv: &[String],
) -> Result<Value, ErrorRecord> {
    if let Some(saved) = read(service, unit, key).await?
        && saved.phase == "finished"
    {
        return saved
            .result
            .ok_or_else(|| error("internal", "dependency receipt missing"));
    }
    let mut step = begin(
        service,
        caller,
        unit,
        Intent {
            key,
            runtime: "dependency",
            provider: None,
            session: String::new(),
            again: false,
        },
    )
    .await?;
    admit(caller, unit, &step, RunnerRoute::Dependency { key })?;
    if step.phase == "running"
        && step
            .execution
            .as_ref()
            .is_none_or(|execution| execution.stopped)
    {
        step = transition(service, caller, &step, "unfinished", None).await?;
    }
    admit(caller, unit, &step, RunnerRoute::Rehydrate)?;
    if step.phase == "intent" || step.phase == "unfinished" {
        step = transition(service, caller, &step, "running", None).await?;
    }
    if step
        .execution
        .as_ref()
        .is_none_or(|execution| execution.stopped || execution.pending())
    {
        stage(
            service,
            unit,
            &step,
            command_plan(unit, directory, argv)?,
            None,
        )
        .await?;
    }
    let until = tokio::time::Instant::now() + dependency_limit(unit.spec.runner.as_ref());
    let mut shutdown = service.stop.subscribe();
    let mut pause = Duration::from_millis(50);
    loop {
        step = read(service, unit, key)
            .await?
            .ok_or_else(|| error("busy", "dependency step disappeared"))?;
        if step.launch_id != unit.launch_id {
            return Err(error("exec_outside_runner", "dependency launch changed"));
        }
        if step
            .execution
            .as_ref()
            .is_some_and(|execution| execution.stopped)
        {
            return Err(error("not_running", "dependency step was stopped"));
        }
        let expired = tokio::time::Instant::now() >= until;
        if expired || step_exec::exit(&step).map_err(step_error)?.is_some() {
            let (stdout, exit) = step_exec::output(&step).map_err(step_error)?;
            if stdout.len() > 256 * 1024 {
                return Err(error(
                    "content_too_large",
                    "dependency output exceeds 256 KiB",
                ));
            }
            let result = json!({"key":key,"exit":exit.unwrap_or(124),"last_message":stdout,"timed_out":exit.is_none(),"argv":argv,"dir":directory});
            return finish_execution(service, caller, unit, &step, result).await;
        }
        tokio::select! {_=tokio::time::sleep(pause)=>{},_=shutdown.changed()=>return Err(error("service_unavailable","service stopped; retry dependency reconciliation"))}
        pause = (pause + pause / 4).min(Duration::from_secs(1));
    }
}
pub(super) fn detectors(root: &Path, files: &[String]) -> Result<Vec<Dependency>, ErrorRecord> {
    let root = root
        .canonicalize()
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    let mut chosen = BTreeMap::<PathBuf, (usize, Vec<String>)>::new();
    for name in files {
        let relative = Path::new(name);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(error(
                "invalid_value",
                "tracked dependency path escapes workspace",
            ));
        }
        let directory = root.join(relative.parent().unwrap_or(Path::new("")));
        let basename = relative
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if !matches!(
            basename,
            "pnpm-lock.yaml"
                | "package-lock.json"
                | "yarn.lock"
                | "bun.lock"
                | "bun.lockb"
                | "uv.lock"
                | "poetry.lock"
                | "Pipfile.lock"
                | "Gemfile.lock"
                | "composer.lock"
                | "mix.lock"
                | "pubspec.lock"
        ) && !(basename.starts_with("requirements") && basename.ends_with(".txt"))
        {
            continue;
        }
        let real = directory
            .canonicalize()
            .map_err(|failure| error("invalid_value", failure.to_string()))?;
        if !real.starts_with(&root) {
            return Err(error(
                "invalid_value",
                "dependency directory escapes workspace",
            ));
        }
        let (priority, argv): (usize, Vec<&str>) = match basename {
            "pnpm-lock.yaml" => (0, vec!["pnpm", "install", "--frozen-lockfile"]),
            "package-lock.json" => (1, vec!["npm", "ci"]),
            "yarn.lock" => {
                let berry = directory.join(".yarnrc.yml").exists()
                    || fs::read_to_string(directory.join("package.json"))
                        .ok()
                        .and_then(|body| serde_json::from_str::<Value>(&body).ok())
                        .is_some_and(|package| {
                            package["packageManager"].as_str().is_some_and(|value| {
                                value.starts_with("yarn@") && !value.starts_with("yarn@1.")
                            })
                        });
                (
                    2,
                    vec![
                        "yarn",
                        "install",
                        if berry {
                            "--immutable"
                        } else {
                            "--frozen-lockfile"
                        },
                    ],
                )
            }
            "bun.lock" | "bun.lockb" => (3, vec!["bun", "install", "--frozen-lockfile"]),
            "uv.lock" => {
                let workspace =
                    fs::read_to_string(directory.join("pyproject.toml")).is_ok_and(|body| {
                        body.lines()
                            .any(|line| line.trim() == "[tool.uv.workspace]")
                    });
                (
                    4,
                    if workspace {
                        vec!["uv", "sync", "--frozen", "--all-packages"]
                    } else {
                        vec!["uv", "sync", "--frozen"]
                    },
                )
            }
            "poetry.lock" => (5, vec!["poetry", "install", "--no-interaction", "--sync"]),
            "Pipfile.lock" => (6, vec!["pipenv", "sync"]),
            "Gemfile.lock" => (8, vec!["bundle", "install"]),
            "composer.lock" => (9, vec!["composer", "install", "--no-interaction"]),
            "mix.lock" => (10, vec!["mix", "deps.get"]),
            "pubspec.lock" => (
                11,
                vec![
                    if directory.join(".metadata").is_file() {
                        "flutter"
                    } else {
                        "dart"
                    },
                    "pub",
                    "get",
                ],
            ),
            name if name.starts_with("requirements") && name.ends_with(".txt") => {
                (7, vec!["python3", "-m", "venv", ".venv"])
            }
            _ => continue,
        };
        let mut argv = argv.into_iter().map(String::from).collect::<Vec<_>>();
        if priority == 7 {
            let cfg = fs::read_to_string(directory.join(".venv/pyvenv.cfg")).unwrap_or_default();
            let version = cfg
                .lines()
                .find_map(|line| line.strip_prefix("version = "))
                .and_then(|version| {
                    let mut parts = version.split('.');
                    Some(format!("python{}.{}", parts.next()?, parts.next()?))
                })
                .unwrap_or_else(|| "python3".into());
            argv = vec![
                "/bin/sh".into(),
                "-c".into(),
                format!(
                    "{} -m venv .venv && exec .venv/bin/pip install -r {}",
                    shell_quote(&version),
                    shell_quote(basename)
                ),
            ];
        }
        if priority == 7
            && let Some((7, prior)) = chosen.get_mut(&real)
        {
            if let Some(command) = prior.get_mut(2) {
                command.push_str(&format!(" -r {}", shell_quote(basename)));
            }
        } else if chosen.get(&real).is_none_or(|(saved, _)| priority < *saved) {
            chosen.insert(real, (priority, argv));
        }
    }
    Ok(chosen
        .into_iter()
        .map(|(directory, (_, argv))| Dependency { directory, argv })
        .collect())
}
pub(super) async fn repository_dependencies(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    root: &Path,
    notes: &mut Vec<String>,
) -> Result<Option<Vec<Dependency>>, ErrorRecord> {
    if !root.join(".airship/move.json").exists() && !root.join(".airship/rehydrate").exists() {
        return Ok(None);
    }
    let base = dependency(
        service,
        caller,
        unit,
        "dependency:repo-base",
        root,
        &[
            "/bin/sh".into(),
            "-c".into(),
            "git merge-base HEAD '@{upstream}' 2>/dev/null || git rev-parse HEAD".into(),
        ],
    )
    .await?;
    let base = base["last_message"].as_str().unwrap_or_default().trim();
    if ![40, 64].contains(&base.len()) || !base.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        notes.push("Repository dependency configuration has no verified committed base".into());
        return Ok(None);
    }
    let configuration = dependency(
        service,
        caller,
        unit,
        "dependency:repo-config",
        root,
        &[
            "git".into(),
            "show".into(),
            format!("{base}:.airship/move.json"),
        ],
    )
    .await?;
    if configuration["exit"] == 0 {
        let value: Value =
            serde_json::from_str(configuration["last_message"].as_str().unwrap_or_default())
                .map_err(|failure| error("invalid_value", failure.to_string()))?;
        if let Some(jobs) = value["rehydrate"].as_array() {
            if !trusted_rehydrate(service, caller, unit, root).await? {
                notes.push(format!(
                    "Repository dependency commands skipped: airship repo trust {}",
                    root.display()
                ));
                return Ok(None);
            }
            let values = Value::Array(
                jobs.iter()
                    .map(|argv| json!({"dir":".","argv":argv}))
                    .collect(),
            );
            return extra_dependencies(root, &values).map(Some);
        }
    }
    if !root.join(".airship/rehydrate").exists() {
        return Ok(None);
    }
    if !trusted_rehydrate(service, caller, unit, root).await? {
        notes.push(format!(
            "Repository rehydrate executable skipped: airship repo trust {}",
            root.display()
        ));
        return Ok(None);
    }
    let source = dependency(
        service,
        caller,
        unit,
        "dependency:repo-script",
        root,
        &[
            "git".into(),
            "show".into(),
            format!("{base}:.airship/rehydrate"),
        ],
    )
    .await?;
    let mode = dependency(
        service,
        caller,
        unit,
        "dependency:repo-script-mode",
        root,
        &[
            "git".into(),
            "ls-tree".into(),
            base.into(),
            "--".into(),
            ".airship/rehydrate".into(),
        ],
    )
    .await?;
    if source["exit"] != 0
        || mode["exit"] != 0
        || !mode["last_message"]
            .as_str()
            .unwrap_or_default()
            .starts_with("100755 ")
    {
        notes.push(
            "Repository rehydrate executable is absent or not executable at the committed base"
                .into(),
        );
        return Ok(None);
    }
    let launcher = &service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?
        .launcher;
    let path = launcher
        .paths
        .home()
        .join("units")
        .join(&unit.name)
        .join(&unit.launch_id)
        .join("repository-rehydrate");
    durable(
        &path,
        source["last_message"]
            .as_str()
            .unwrap_or_default()
            .as_bytes(),
    )?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
        .map_err(|failure| error("internal", failure.to_string()))?;
    Ok(Some(vec![Dependency {
        directory: root.into(),
        argv: vec![path.display().to_string()],
    }]))
}
pub(super) fn extra_dependencies(
    root: &Path,
    values: &Value,
) -> Result<Vec<Dependency>, ErrorRecord> {
    let mut jobs = Vec::new();
    if let Some(values) = values.as_array() {
        for job in values {
            let relative = Path::new(job["dir"].as_str().unwrap_or("."));
            if relative.is_absolute()
                || relative
                    .components()
                    .any(|component| matches!(component, std::path::Component::ParentDir))
            {
                return Err(error(
                    "framework_invalid",
                    "dependency job escapes workspace",
                ));
            }
            let directory = root
                .join(relative)
                .canonicalize()
                .map_err(|failure| error("invalid_value", failure.to_string()))?;
            if !directory.starts_with(root) {
                return Err(error(
                    "framework_invalid",
                    "dependency job escapes workspace",
                ));
            }
            let argv = job["argv"]
                .as_array()
                .ok_or_else(|| error("framework_invalid", "dependency job requires argv"))?
                .iter()
                .map(|value| {
                    value.as_str().map(String::from).ok_or_else(|| {
                        error("framework_invalid", "dependency argv must be strings")
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            if argv.is_empty() || argv.len() > 256 || argv.iter().any(|value| value.len() > 65536) {
                return Err(error("framework_invalid", "invalid dependency argv bounds"));
            }
            jobs.push(Dependency { directory, argv });
        }
    }
    Ok(jobs)
}
