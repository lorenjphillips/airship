use super::*;

pub(super) fn observed_context(saved: &mut airship_engine::units::Unit, projection: &Value) {
    if projection["window_source"] == "observed"
        && let Some(window) = projection["ctx_window"]
            .as_u64()
            .filter(|window| *window > 0)
    {
        saved.spec.inputs.ctx_window = Some(window);
        saved.spec.inputs.window_source = Some("observed".into());
        saved
            .spec
            .launch
            .env
            .insert("AIRSHIP_OBSERVED_CONTEXT_WINDOW".into(), window.to_string());
    }
}

pub(super) fn framework_preflight_checks(checks: &[Value]) -> Vec<Value> {
    checks
        .iter()
        .cloned()
        .map(|mut extra| {
            let id = extra["id"].as_str().unwrap_or("preflight");
            let id = if id.starts_with("framework.") {
                id.to_owned()
            } else {
                format!("framework.{id}")
            };
            extra["id"] = json!(id);
            extra["area"] = json!("framework");
            extra["leavable"] = json!(true);
            if !matches!(
                extra["level"].as_str(),
                Some("pass" | "info" | "warn" | "wait" | "fail")
            ) {
                extra["level"] = json!("fail");
                extra["title"] = json!("Framework returned an invalid preflight level");
            }
            if !extra["remedy"].is_string() {
                extra["remedy"] = json!(format!("Resolve the framework check or use --leave {id}"));
            }
            extra
        })
        .collect()
}

pub(super) fn destination_environment(
    environment: &mut BTreeMap<String, String>,
    destination: &BTreeMap<String, String>,
) {
    for key in [
        "HOME",
        "USER",
        "LOGNAME",
        "PATH",
        "TMPDIR",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "GEMINI_HOME",
        airship_engine::runtimes::accounts::VARIABLE,
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_DIRS",
        "XDG_DATA_DIRS",
    ] {
        environment.remove(key);
        if let Some(value) = destination.get(key) {
            environment.insert(key.into(), value.clone());
        }
    }
}

pub(super) fn destination_session(
    spec: &Value,
    original: Option<&str>,
    exact_resume: bool,
) -> Option<String> {
    if exact_resume {
        original.map(String::from)
    } else {
        spec.get("destination_session_id")
            .and_then(Value::as_str)
            .map(String::from)
    }
}

fn fill(
    home: &Path,
    requested: Option<&str>,
    workspace: &Path,
    moved: &Path,
    bundle: &Path,
) -> Result<(), ErrorRecord> {
    if let Some(requested) = requested {
        let prepared = moves::landing::prepare(home, &destination_home()?, requested, moved)
            .map_err(adapter_error)?;
        if prepared != workspace {
            return Err(error(
                "preflight_failed",
                "Destination folder changed during prepare",
            ));
        }
    } else {
        moves::landing::created(workspace, moved).map_err(adapter_error)?;
    }
    let manifest = moves::workspace::load(bundle).map_err(adapter_error)?;
    if std::fs::read_dir(workspace)
        .map_err(|failure| error("internal", failure.to_string()))?
        .next()
        .is_none()
    {
        let digest = moves::workspace::digest(&manifest).map_err(adapter_error)?;
        moves::workspace::prepare(bundle, workspace, &digest).map_err(adapter_error)?;
    } else {
        moves::workspace::verify(workspace, &manifest).map_err(adapter_error)?;
    }
    let _ = moves::workspace::history::discard(moved);
    Ok(())
}

pub(super) async fn prepare_destination(
    service: &Service,
    source: &Record,
    destination: &Record,
) -> Result<moves::Evidence, ErrorRecord> {
    use moves::Evidence;
    let id = &source.binding.id;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;

    let bundle = artifact(service, id, "bundle")?;
    let requested = source.spec["request"]["arguments"]["workspace"]
        .as_str()
        .map(str::to_owned);
    let workspace = destination_workspace(service, id, requested.as_deref())?;
    let move_dir = move_directory(service, id, "")?;
    let session_vault = move_directory(service, id, "arrival/session")?;
    let same_host = source.binding.source == source.binding.destination;
    let digest = destination
        .manifest_sha256
        .clone()
        .ok_or_else(|| error("preflight_failed", "manifest missing"))?;
    let home = service.home.clone();
    let saved: airship_engine::units::Unit = serde_json::from_value(source.spec["unit"].clone())
        .map_err(|failure| error("internal", failure.to_string()))?;
    let runtime = context
        .runtimes
        .get(
            source.spec["session_runtime"]
                .as_str()
                .unwrap_or(&saved.spec.runtime),
        )
        .cloned();
    let mut environment: BTreeMap<_, _> = std::env::vars().collect();
    if same_host {
        environment.extend(saved.spec.launch.env.clone());
    }
    let config = runtime
        .as_ref()
        .map(|runtime| {
            runtime.configure_environment(
                &service.home.join("units").join(&destination.name),
                &mut environment,
            );
            runtime.read_adapter().config_home(&environment)
        })
        .unwrap_or_else(|| service.home.clone());
    let landed = original::landed(service, id)?;
    let original = match &landed {
        None if requested.is_none() => {
            original::candidate(service, &saved, runtime.as_deref(), &environment).await
        }
        _ => None,
    };
    let handoff = source.spec["strategy"] == "handoff" && saved.spec.runner.is_none();
    let (workspace, original) = tokio::task::spawn_blocking(move || {
        if moves::workspace::bundle_digest(&bundle).map_err(adapter_error)? != digest {
            return Err(error("preflight_failed", "prepare bundle digest mismatch"));
        }
        let mut note = Value::Null;
        let workspace = match (landed, original) {
            (Some(folder), _) => folder,
            (None, original) => {
                original::recover(&move_dir)?;
                fill(&home, requested.as_deref(), &workspace, &move_dir, &bundle)?;
                match original {
                    Some(original) => match original.land(&move_dir, &workspace, &bundle)? {
                        None => original.path,
                        Some(reason) => {
                            note = json!({"path":original.path,"reason":reason});
                            workspace
                        }
                    },
                    None => workspace,
                }
            }
        };
        if !workspace.starts_with(&move_dir) && requested.is_none() {
            let _ = moves::retention::discard(&move_dir, "workspace");
        }
        let blob: moves::session::SessionBlob = serde_json::from_slice(
            &moves::session::read(&bundle, Path::new("session.json")).map_err(adapter_error)?,
        )
        .map_err(|failure| error("preflight_failed", failure.to_string()))?;
        if !blob.files.is_empty() || blob.id.is_some() {
            let runtime = runtime
                .ok_or_else(|| error("runtime_not_installed", "session runtime unavailable"))?;
            let place = moves::arrival::Place {
                config: &config,
                cwd: &workspace,
                same_host,
            };
            let stays = match blob.log().filter(|_| handoff) {
                Some((id, log)) => runtime
                    .read_adapter()
                    .earlier_copy(&place, id, log)
                    .map_err(adapter_error)?
                    .is_some(),
                None => false,
            };
            if !stays {
                runtime
                    .import_session(&blob, &bundle, &place, &session_vault)
                    .map_err(adapter_error)?;
                runtime
                    .verify_session_files(&blob, &config, &workspace)
                    .map_err(adapter_error)?;
            }
        }
        Ok::<_, ErrorRecord>((workspace, note))
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))??;
    let bundle = artifact(service, id, "bundle")?;
    if bundle.join("carry.json").exists() {
        let carry: Value = serde_json::from_slice(
            &moves::session::read(&bundle, Path::new("carry.json")).map_err(adapter_error)?,
        )
        .map_err(|e| error("internal", e.to_string()))?;
        moves::request(
            &service.writer,
            Request::ImportCarry {
                id: id.clone(),
                driver: source.driver.clone(),
                steps: serde_json::from_value(carry["steps"].clone())
                    .map_err(|e| error("internal", e.to_string()))?,
                decisions: serde_json::from_value(carry["decisions"].clone())
                    .map_err(|e| error("internal", e.to_string()))?,
            },
        )
        .await
        .map_err(failure)?;
    }
    let saved: airship_engine::units::Unit = serde_json::from_value(source.spec["unit"].clone())
        .map_err(|e| error("internal", e.to_string()))?;
    if saved.spec.runner.is_some() && source.binding.source != source.binding.destination {
        airship_engine::units::steps::hold(&service.writer, &saved.id, &saved.launch_id, id)
            .await
            .map_err(storage_error)?;
    }
    if source.binding.source != source.binding.destination || source.name != destination.name {
        let unit_dir = service.home.join("units").join(&destination.name);
        moves::session::directory(
            &service.home,
            unit_dir
                .strip_prefix(&service.home)
                .map_err(|e| error("internal", e.to_string()))?,
        )
        .map_err(adapter_error)?;
        let workspace_text = workspace.display().to_string();
        let home_text = service.home.display().to_string();
        let user_home = std::env::var("HOME").unwrap_or_default();
        moves::carry::import(
            &bundle,
            &unit_dir,
            &move_directory(service, id, "arrival/unit")?,
            &[
                (saved.spec.cwd.as_str(), workspace_text.as_str()),
                (
                    source.spec["home"].as_str().unwrap_or_default(),
                    home_text.as_str(),
                ),
                (
                    source.spec["user_home"].as_str().unwrap_or_default(),
                    user_home.as_str(),
                ),
            ],
        )
        .map_err(adapter_error)?;
    }
    if source.spec["strategy"] == "handoff" {
        let history = service
            .home
            .join("units")
            .join(&destination.name)
            .join("moves")
            .join(id)
            .join("session");
        moves::session::directory(
            &service.home,
            history
                .strip_prefix(&service.home)
                .map_err(|e| error("internal", e.to_string()))?,
        )
        .map_err(adapter_error)?;
        let blob: moves::session::SessionBlob = serde_json::from_slice(
            &moves::session::read(&bundle, Path::new("session.json")).map_err(adapter_error)?,
        )
        .map_err(|e| error("internal", e.to_string()))?;
        for file in blob.files {
            let bytes = moves::session::read(&bundle, &Path::new("session").join(&file.path))
                .map_err(adapter_error)?;
            moves::session::put(&history, &file.path, &bytes).map_err(adapter_error)?;
        }
    }
    let returned = original::landed(service, id)?.is_some();
    Ok(Evidence::Prepared {
        workspace_digest: destination
            .manifest_sha256
            .clone()
            .ok_or_else(|| error("preflight_failed", "manifest missing"))?,
        created: destination.report["created"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["kind"] != "workspace")
            .cloned()
            .chain([json!({"kind":"workspace","path":workspace,"source_kept":true,"created":!returned&&destination.report["workspace_created"]==true,"original":original})])
            .collect(),
    })
}

pub(super) fn allocate_destination_session(
    saved: &airship_engine::units::Unit,
    strategy: &str,
    allocate: impl FnOnce() -> Result<Option<String>, ErrorRecord>,
) -> Result<Option<String>, ErrorRecord> {
    if saved.spec.runner.is_some() || saved.spec.oneshot || strategy == "resume" {
        Ok(saved.session_id.clone())
    } else {
        allocate()
    }
}

pub(super) async fn launch_unit(
    service: &Service,
    source: &Record,
    id: &str,
    rollback: bool,
) -> Result<(), ErrorRecord> {
    let saved: airship_engine::units::Unit = serde_json::from_value(source.spec["unit"].clone())
        .map_err(|failure| error("internal", failure.to_string()))?;
    let mut spec = saved.spec.clone();
    if !rollback {
        spec.worktree = None;
        let landed = original::landed(service, &source.binding.id)?;
        let workspace = match &landed {
            Some(folder) => folder.clone(),
            None => destination_workspace(
                service,
                &source.binding.id,
                source.spec["request"]["arguments"]["workspace"].as_str(),
            )?,
        };
        spec.cwd = workspace.display().to_string();
        if let Some(requested) = source.spec["request"]["arguments"]["workspace"].as_str() {
            moves::landing::owned(
                &service.home,
                &destination_home()?,
                requested,
                &artifact(service, &source.binding.id, "")?,
            )
            .map_err(adapter_error)?;
        }
        spec.launch.cwd = spec.cwd.clone();
        spec.launch.move_trust = Some(false);
        if landed.is_some()
            && let Some(original) = original::find(service, &saved).await
        {
            original.resume(service, &mut spec).await;
        }
    } else {
        spec.launch.move_trust = None;
    }
    if source.binding.source != source.binding.destination && !rollback {
        let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
            Some(&service.host),
            &std::env::var("USER").unwrap_or_default(),
            &service.home,
        )?;
        let mode = permission_mode(&raw["hosts"][&service.host]["permissions"]);
        spec.permissions = mode.into();
        spec.permission_override = None;
        spec.launch.permission = mode.into();
        spec.socket = context_socket(service)?;
        let mut destination: BTreeMap<String, String> = std::env::vars().collect();
        let path = airship_engine::config::command_path(
            &service.home,
            std::ffi::OsStr::new(
                destination
                    .get("PATH")
                    .map(String::as_str)
                    .unwrap_or_default(),
            ),
        )?;
        destination.insert(
            "PATH".into(),
            path.to_str()
                .ok_or_else(|| error("config_invalid", "destination PATH is not UTF-8"))?
                .into(),
        );
        destination_environment(&mut spec.launch.env, &destination);
        spec.launch.env.remove("AIRSHIP_HOME");
    }
    if rollback {
        let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
            Some(&service.host),
            "",
            &service.home,
        )?;
        let host = &raw["hosts"][&service.host]["permissions"];
        let host_mode = permission_mode(host);
        let requested = spec.permission_override.as_deref().unwrap_or(host_mode);
        let mode = if units::rank(requested)
            .zip(units::rank(host_mode))
            .is_some_and(|(unit, host)| unit <= host)
        {
            requested
        } else {
            host_mode
        };
        spec.permissions = mode.into();
        spec.launch.permission = mode.into();
    }
    if !rollback {
        let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
            Some(&service.host),
            "",
            &service.home,
        )?;
        Box::pin(apply_landing_options(
            service,
            &raw,
            &mut spec,
            &source.spec["request"]["arguments"],
        ))
        .await?;
        let old_cwd = saved.spec.cwd.as_str();
        let new_cwd = spec.cwd.clone();
        let config: moves::session::SessionRef =
            serde_json::from_value(source.spec["session_ref"].clone())
                .map_err(|e| error("internal", e.to_string()))?;
        spec.launch
            .env
            .retain(|_, value| value != &config.config.display().to_string());
        for value in spec.launch.env.values_mut() {
            if value == old_cwd
                || value
                    .strip_prefix(old_cwd)
                    .is_some_and(|suffix| suffix.starts_with('/'))
            {
                *value = format!("{new_cwd}{}", &value[old_cwd.len()..]);
            }
        }
    }
    if !rollback && let Some(runner) = &mut spec.runner {
        let mut value =
            serde_json::to_value(&*runner).map_err(|e| error("internal", e.to_string()))?;
        moves::options::remap(&mut value, &saved.spec.cwd, &spec.cwd);
        if let Some(home) = source.spec["home"].as_str() {
            moves::options::remap(&mut value, home, &service.home.display().to_string());
        }
        *runner = serde_json::from_value(value).map_err(|e| error("internal", e.to_string()))?;
    }
    if spec.runner.is_some() && !rollback {
        spec.launch.env.insert(
            "AIRSHIP_MOVE_EXEC_KEY".into(),
            source.spec["held_step"]["key"]
                .as_str()
                .unwrap_or_default()
                .into(),
        );
        spec.launch.env.insert(
            "AIRSHIP_MOVE_CONTINUATION".into(),
            moves::options::continuation(source, &spec.cwd, spec.model.as_deref()),
        );
    }
    spec.launch.prompt = None;
    let exact_resume = rollback
        || source.spec["strategy"].as_str().unwrap_or("resume") == "resume"
        || spec.runner.is_some();
    let session = destination_session(&source.spec, saved.session_id.as_deref(), exact_resume);
    spec.launch.resume_id = exact_resume.then(|| session.clone()).flatten();
    spec.launch.session_id = session;
    let name = if rollback {
        source.name.clone()
    } else {
        record(service, &source.binding.id, Role::Destination)
            .await?
            .name
    };
    let name = &name;
    spec.launch.unit = name.clone();
    spec.socket = context_socket(service)?;
    for (key, value) in [
        ("AIRSHIP_HOME", service.home.display().to_string()),
        ("AIRSHIP_HOST", service.host.clone()),
        ("AIRSHIP_UNIT", name.clone()),
        (
            "AIRSHIP_BIN",
            std::env::current_exe()
                .map_err(|e| error("internal", e.to_string()))?
                .display()
                .to_string(),
        ),
    ] {
        spec.launch.env.insert(key.into(), value);
    }
    if !rollback {
        let user_home = std::env::var("HOME").unwrap_or_default();
        let mut value =
            serde_json::to_value(&spec.launch).map_err(|e| error("internal", e.to_string()))?;
        moves::options::remap(&mut value, &saved.spec.cwd, &spec.cwd);
        if let Some(home) = source.spec["user_home"].as_str() {
            moves::options::remap(&mut value, home, &user_home);
        }
        spec.launch =
            serde_json::from_value(value).map_err(|e| error("internal", e.to_string()))?;
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    super::super::runtime_cmds::launchable(service, &spec)?;
    let runtime = context.runtimes.get(&spec.runtime).or_else(|| {
        spec.runner
            .as_ref()
            .and_then(|_| context.runtimes.values().next())
    });
    if !airship_engine::units::plain::is_plain(&spec) {
        let runtime =
            runtime.ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?;
        runtime.configure_environment(&service.home.join("units").join(name), &mut spec.launch.env);
        spec.launch.brief = Some(move_brief(service, &saved, &spec, name)?);
    }
    let Reply::Launch { unit, launch } = moves::request(
        &service.writer,
        Request::UnitLaunch {
            id: source.binding.id.clone(),
            driver: source.driver.clone(),
            launch: id.into(),
            rollback,
            spec: Box::new(spec),
        },
    )
    .await
    .map_err(failure)?
    else {
        return Err(error("internal", "move launch response missing"));
    };
    if source.spec["command"] == true
        && !rollback
        && record(service, &source.binding.id, Role::Destination)
            .await?
            .state
            != State::Verified
    {
        return Ok(());
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let runtime = context
        .runtimes
        .get(&unit.spec.runtime)
        .or_else(|| {
            unit.spec
                .runner
                .as_ref()
                .and_then(|_| context.runtimes.values().next())
        })
        .cloned()
        .map(|runtime| units::ConfiguredRuntime {
            runtime,
            limits: json!(unit.spec.inputs),
        });
    let launcher = context.launcher.clone();
    tokio::task::spawn_blocking(move || {
        if matches!(launch.phase.as_str(), "receipt" | "released" | "client") {
            return launcher
                .receipt(&unit, &launch, launch.phase != "released")
                .map_err(storage_error);
        }
        if launch.phase != "intent" {
            return Err(error(
                "move_frozen",
                "move launch outcome requires native reconciliation",
            ));
        }
        let prepared = if airship_engine::units::plain::is_plain(&unit.spec) {
            airship_engine::units::Prepared::build_plain(
                &launcher.paths,
                &unit.name,
                &unit.launch_id,
                &unit.spec,
            )
            .map_err(storage_error)?
        } else {
            let runtime = runtime
                .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?;
            airship_engine::units::Prepared::build(
                &launcher.paths,
                &unit.name,
                &unit.id,
                &unit.launch_id,
                &unit.spec,
                &runtime,
                exact_resume,
            )
            .map_err(storage_error)?
        };
        launcher
            .spawn(&unit, &launch, prepared)
            .map_err(storage_error)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
}
