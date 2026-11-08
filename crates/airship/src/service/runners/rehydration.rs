use super::*;

async fn rehydrate_hook(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    framework: &Framework,
    root: &Path,
) -> Result<Value, ErrorRecord> {
    let Some(entry) = framework
        .entry_point("/move/rehydrate/exec")
        .map_err(|failure| error(&failure.code, failure.message))?
    else {
        return Ok(json!({"jobs":[],"replace":false,"notes":[]}));
    };
    let key = "dependency:framework-hook";
    if let Some(saved) = read(service, unit, key).await?
        && saved.phase == "finished"
    {
        return saved
            .result
            .ok_or_else(|| error("internal", "rehydrate hook receipt missing"));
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
    admit(caller, unit, &step, RunnerRoute::Rehydrate)?;
    if step.phase != "intent" {
        return Err(error(
            "busy",
            "framework rehydrate delivery is uncertain; inspect its saved job before retrying",
        ));
    }
    step = transition(service, caller, &step, "running", None).await?;
    let raw = units::raw_config(&service.home)?;
    let python = raw["hosts"][&service.host]["frameworks"]["python"]
        .as_str()
        .or_else(|| raw["frameworks"]["python"].as_str())
        .map(PathBuf::from);
    let context = framework::context(&service.home, &service.host, python)?;
    let writer = service.writer.clone();
    let request = json!({"api":1,"hook":"move.rehydrate","core":{"version":airship_protocol::VERSION},"framework":{"name":framework.source,"version":framework.document["version"],"dir":entry.directory},"input":{"root":root,"unit":unit.name},"dry_run":false});
    let scope = identity::CallbackScope {
        framework_label: unit.spec.framework.clone(),
        served: Some(identity::ServedUnit {
            origin_host: None,
            unit_id: unit.id.clone(),
            launch_id: unit.launch_id.clone(),
            parent: unit.spec.parent.clone(),
        }),
    };
    let restrictions = caller.restrictions().clone();
    let cancelled = service.stop.subscribe();
    let timeout = framework.document["move"]["rehydrate"]["timeout_s"]
        .as_u64()
        .unwrap_or(900)
        .clamp(1, 900);
    let job_id = engine_units::new_launch_id().map_err(step_error)?;
    let result = tokio::task::spawn_blocking(move || {
        framework::dispatch(
            &writer,
            &context,
            framework::Hook {
                entry: &entry,
                hook: "move.rehydrate",
                id: "runner-rehydrate",
                job_id,
                request,
                scope,
                restrictions,
                timeout: Duration::from_secs(timeout),
                cancelled,
            },
        )
        .map(framework::Outcome::value)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))??;
    transition(service, caller, &step, "finished", Some(result.clone())).await?;
    Ok(result)
}
pub(super) async fn trusted_rehydrate(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    root: &Path,
) -> Result<bool, ErrorRecord> {
    let record = dependency(
        service,
        caller,
        unit,
        "dependency:repo-roots",
        root,
        &[
            "git".into(),
            "rev-list".into(),
            "--max-parents=0".into(),
            "HEAD".into(),
        ],
    )
    .await?;
    if record["exit"] != 0 {
        return Ok(false);
    }
    let mut roots = record["last_message"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect::<Vec<_>>();
    roots.sort();
    roots.truncate(3);
    if roots.is_empty()
        || roots.iter().any(|root| {
            ![40, 64].contains(&root.len()) || !root.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return Ok(false);
    }
    let identity = json!({"roots":roots,"root":root,"name":root.file_name().map(|name|name.to_string_lossy()),"remotes":{}});
    let DbReply::Repos(saved) = service
        .writer
        .submit(DbRequest::Repos(airship_engine::repos::Request::List))
        .await
        .map_err(step_error)?
    else {
        return Err(error("internal", "repository trust records unavailable"));
    };
    Ok(saved["repos"].as_array().is_some_and(|rows| {
        rows.iter().any(|row| {
            row["path"] == json!(root) && row["identity"] == identity && row["trusted"] == true
        })
    }))
}
pub(super) async fn rehydrate(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    unit: &Unit,
) -> Result<Value, ErrorRecord> {
    let requested = Path::new(text(invocation, "dir"));
    let requested = if requested.is_absolute() {
        requested.to_owned()
    } else {
        Path::new(&unit.spec.cwd).join(requested)
    };
    let root = requested
        .canonicalize()
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    let cwd = Path::new(&unit.spec.cwd)
        .canonicalize()
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    if root != cwd {
        return Err(error(
            "exec_outside_runner",
            "rehydrate must target the runner's own workspace",
        ));
    }
    let tracking = dependency(
        service,
        caller,
        unit,
        "dependency:tracked",
        &root,
        &["git".into(), "ls-files".into(), "-z".into()],
    )
    .await?;
    let mut jobs = Vec::new();
    let mut notes = Vec::new();
    if tracking["exit"] != 0 {
        return Ok(json!({"jobs":[],"notes":["tracked dependency discovery failed"],"ok":false}));
    }
    let files = tracking["last_message"]
        .as_str()
        .unwrap_or_default()
        .split('\0')
        .filter(|value| !value.is_empty())
        .map(String::from)
        .collect::<Vec<_>>();
    let mut detected = detectors(&root, &files)?;
    let framework = active_framework(service, unit)?;
    let settings = &framework.document["move"]["rehydrate"];
    if let Some(repository) =
        repository_dependencies(service, caller, unit, &root, &mut notes).await?
    {
        detected = repository;
    } else {
        if settings["mode"] == "off" {
            return Ok(json!({"jobs":[],"notes":notes,"ok":true}));
        }
        if settings["mode"] == "replace" {
            detected.clear();
        }
        detected.extend(extra_dependencies(&root, &settings["jobs"])?);
        let hook = rehydrate_hook(service, caller, unit, &framework, &root).await?;
        if hook["replace"] == true {
            detected.clear();
        }
        detected.extend(extra_dependencies(&root, &hook["jobs"])?);
        if let Some(values) = hook["notes"].as_array() {
            notes.extend(values.iter().filter_map(Value::as_str).map(String::from));
        }
    }
    if root.join("mise.toml").exists() || root.join(".tool-versions").exists() {
        let argv=vec!["/bin/sh".into(),"-c".into(),"if command -v mise >/dev/null 2>&1; then exec mise install; elif command -v asdf >/dev/null 2>&1; then exec asdf install; fi".into()];
        let result =
            dependency(service, caller, unit, "dependency:toolchain", &root, &argv).await?;
        jobs.push(json!({"id":"dependency:toolchain","cmd":argv,"dir":root,"ok":result["exit"]==0,"last_line":result["last_message"].as_str().unwrap_or_default().lines().last().unwrap_or_default()}));
    }
    if !detected.is_empty() {
        let launcher = &service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "unit context unavailable"))?
            .launcher;
        let directory = launcher
            .paths
            .home()
            .join("units")
            .join(&unit.name)
            .join("dependency-jobs");
        match fs::DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => {}
            Err(failure) if failure.kind() == io::ErrorKind::AlreadyExists => {}
            Err(failure) => return Err(error("internal", failure.to_string())),
        }
        let metadata = fs::symlink_metadata(&directory)
            .map_err(|failure| error("internal", failure.to_string()))?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != service.uid
            || metadata.mode() & 0o077 != 0
        {
            return Err(error(
                "invalid_value",
                "dependency artifacts must be an owned private directory",
            ));
        }
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        if !Path::new(&shell).is_absolute() {
            return Err(error(
                "invalid_value",
                "dependency login shell must be absolute",
            ));
        }
        let mut script = String::from("umask 077\n");
        for (index, job) in detected.iter().enumerate() {
            let command = job
                .argv
                .iter()
                .map(|arg| shell_quote(arg))
                .collect::<Vec<_>>()
                .join(" ");
            let command = if matches!(job.argv.first().map(String::as_str), Some("pnpm" | "yarn")) {
                format!(
                    "if command -v {} >/dev/null 2>&1; then exec {}; else exec corepack {}; fi",
                    shell_quote(&job.argv[0]),
                    command,
                    command
                )
            } else {
                format!("exec {command}")
            };
            let path = directory.join(index.to_string());
            let exit = shell_quote(&path.with_extension("exit").display().to_string());
            let temporary = shell_quote(&path.with_extension("pending").display().to_string());
            script.push_str(&format!("if [ ! -f {exit} ]; then (cd {} && {} -l -c {}) > {} 2>&1; code=$?; printf '%s\\n' \"$code\" > {temporary}; /bin/mv {temporary} {exit}; fi &\n",shell_quote(&job.directory.display().to_string()),shell_quote(&shell),shell_quote(&command),shell_quote(&path.with_extension("output").display().to_string())));
            if index % 2 == 1 {
                script.push_str("wait\n");
            }
        }
        script.push_str("wait\n");
        let batch = dependency(
            service,
            caller,
            unit,
            "dependency:jobs",
            &root,
            &["/bin/bash".into(), "-c".into(), script],
        )
        .await?;
        for (index, job) in detected.iter().enumerate() {
            let path = directory.join(index.to_string());
            let exit = fs::read_to_string(path.with_extension("exit"))
                .ok()
                .and_then(|value| value.trim().parse::<i32>().ok());
            let mut output = Vec::new();
            if let Ok(mut file) = fs::File::open(path.with_extension("output")) {
                let length = file
                    .metadata()
                    .map_err(|failure| error("internal", failure.to_string()))?
                    .len();
                file.seek(SeekFrom::Start(length.saturating_sub(65536)))
                    .and_then(|_| file.take(65536).read_to_end(&mut output))
                    .map_err(|failure| error("internal", failure.to_string()))?;
            }
            let text = String::from_utf8_lossy(&output);
            jobs.push(json!({"id":format!("dependency:{index}"),"cmd":job.argv,"dir":job.directory,"ok":exit==Some(0),"exit":exit.unwrap_or(124),"last_line":text.lines().last().unwrap_or_default()}));
        }
        if batch["timed_out"] == true {
            notes.push("Dependency batch reached its bounded execution deadline".into());
        }
    }

    Ok(json!({"ok":jobs.iter().all(|job|job["ok"]==true),"jobs":jobs,"notes":notes}))
}
pub(super) async fn provider(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    unit: &Unit,
) -> Result<Value, ErrorRecord> {
    let key = option(invocation, "key").ok_or_else(|| {
        error(
            "exec_outside_runner",
            "provider execution requires its saved unfinished step key",
        )
    })?;
    let step = read(service, unit, key)
        .await?
        .ok_or_else(|| error("exec_outside_runner", "provider step is not recorded"))?;
    let id = option(invocation, "id").unwrap_or_default();
    admit(
        caller,
        unit,
        &step,
        RunnerRoute::ProviderStep { key, provider: id },
    )?;
    Ok(json!({"accepted":true}))
}
