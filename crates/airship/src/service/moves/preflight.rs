use super::*;

fn preflight_remedy(code: &str, remedy: &'static str) -> &'static str {
    match code {
        "busy" | "store_busy" => "Nothing was moved; run the move again in a moment",
        _ => remedy,
    }
}

pub(super) fn move_id(timestamp: u64, name: &str, key: &str) -> String {
    let days = timestamp / 86400;
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    let seconds = timestamp % 86400;
    format!(
        "mv-{year:04}{month:02}{day:02}T{:02}{:02}{:02}-{}-{}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        name.chars().take(32).collect::<String>(),
        key.get(..4).unwrap_or_default()
    )
}

pub(super) async fn apply_landing_options(
    service: &Service,
    config: &Value,
    spec: &mut airship_engine::units::Spec,
    arguments: &Value,
) -> Result<Vec<airship_protocol::public::Warning>, ErrorRecord> {
    let roster = super::super::runtime_cmds::cached_roster(service, &spec.runtime).await?;
    let models: Vec<_> = roster
        .models
        .into_iter()
        .map(|model| airship_engine::config::models::RosterModel {
            id: model.id,
            window: model.window,
            efforts: model.efforts,
        })
        .collect();
    let warnings =
        moves::options::apply_with_roster(config, &service.host, spec, arguments, &models)?;
    if spec.inputs.tier_option
        && let Some(provider) = &spec.launch.provider
    {
        let context = service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "runtime context unavailable"))?;
        let runtime = context
            .runtimes
            .get(&spec.runtime)
            .ok_or_else(|| error("runtime_not_installed", "destination runtime unavailable"))?;
        let metadata = serde_json::from_value(provider.clone()).map_err(|_| {
            error(
                "provider_not_found",
                "invalid destination provider metadata",
            )
        })?;
        airship_engine::runtimes::providers::require_support(runtime.read_adapter(), &metadata)?;
        airship_engine::runtimes::providers::ensure_key(&context.launcher.paths, &metadata.id)
            .map_err(adapter_error)?;
    }
    Ok(warnings)
}

pub(super) async fn destination_facts(
    service: &Service,
    caller: &mut VerifiedCaller,
    host: &str,
    command: CommandId,
    arguments: Value,
) -> Result<Value, ErrorRecord> {
    let invocation = Invocation {
        command,
        arguments: arguments.as_object().cloned().unwrap_or_default(),
        options: Default::default(),
    };
    if host == service.host {
        return match command {
            CommandId::Status => {
                let mut facts = json!({"id":service.host});
                super::super::placement::publish(service, &mut facts).await?;
                Ok(json!({"hosts":[facts]}))
            }
            CommandId::ModelsLs => super::super::runtime_cmds::runtime_reads(service, &invocation)
                .await
                .map(|(facts, _)| facts),
            CommandId::RuntimesSignInStatus => Box::pin(super::super::runtime_cmds::sign_in(
                service,
                caller,
                &invocation,
                None,
            ))
            .await
            .map(|(facts, _)| facts),
            _ => Err(error("internal", "unsupported local move facts request")),
        };
    }
    destination_generation(service, host).await?;
    tokio::time::timeout(
        Duration::from_secs(10),
        super::super::config::remote(service, caller, invocation, host, None),
    )
    .await
    .map_err(|_| error("unreachable", "destination move facts timed out"))?
}

pub(super) async fn preflight_probe(
    service: &Service,
    request: &Value,
) -> Result<Value, ErrorRecord> {
    let saved: airship_engine::units::Unit = serde_json::from_value(request["unit"].clone())
        .map_err(|_| error("invalid_value", "Invalid probe unit"))?;
    let source: moves::preflight::Source = serde_json::from_value(request["source"].clone())
        .map_err(|_| error("invalid_value", "Invalid source preflight facts"))?;
    if source.tools.len() > 64
        || source.ports.len() > 128
        || source
            .tools
            .iter()
            .any(|tool| !moves::preflight::probe_tool(tool))
    {
        return Err(error(
            "invalid_value",
            "Preflight probe exceeds supported tool or port bounds",
        ));
    }
    let id = request["move_id"]
        .as_str()
        .ok_or_else(|| error("invalid_value", "Probe move identity missing"))?;
    let requested = request["workspace"].as_str();
    let raw = units::raw_config(&service.home)?;
    let mut loader = airship_engine::framework::Loader::new(&service.home);
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.setting_overrides = raw["framework_settings"].clone();
    let framework = loader.active(
        saved.spec.framework.split('@').next().unwrap_or("none"),
        &raw["framework_overrides"],
    );
    let workspace_mode = source.workspace_mode.clone();
    let required = moves::preflight::requirements(&framework.document, &saved.spec.role);
    if required.len() > 64 {
        return Err(error(
            "invalid_value",
            "Destination framework exceeds command probe bound",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "Runtime context unavailable"))?;
    let mut environment: BTreeMap<_, _> = std::env::vars().collect();
    if saved.host == service.host {
        environment.extend(saved.spec.launch.env.clone());
    }
    let config = context
        .runtimes
        .get(&saved.spec.runtime)
        .map(|runtime| {
            runtime.configure_environment(
                &service.home.join("units").join(&saved.name),
                &mut environment,
            );
            runtime.read_adapter().config_home(&environment)
        })
        .unwrap_or_else(|| service.home.clone());
    let runtime = context.runtimes.get(&saved.spec.runtime);
    let arriving = async {
        let runtime = runtime.map(|runtime| &**runtime);
        let original = match requested {
            None => original::candidate(service, &saved, runtime, &environment).await,
            Some(_) => None,
        };
        let original = match original {
            Some(original) => Some(original.compared().await),
            None => None,
        };
        let returns = original.as_ref().filter(|it| it.refused.is_none());
        let workspace = match (requested, returns) {
            (Some(path), _) => destination_home().and_then(|home| {
                moves::landing::inspect(&service.home, &home, path).map_err(adapter_error)
            }),
            (None, Some(original)) => Ok(moves::landing::Landing {
                missing: false,
                path: original.path.clone(),
            }),
            (None, None) => {
                artifact(service, id, "workspace").map(|path| moves::landing::Landing {
                    missing: !path.exists(),
                    path,
                })
            }
        };
        let landing = workspace.as_ref().ok().map(|it| it.path.clone());
        let earlier_copy = conversation::earlier(
            runtime.map(|runtime| runtime.read_adapter()),
            &config,
            landing.as_deref(),
            saved.host == service.host,
            &request["conversation"],
        );
        let earlier_copy = earlier_copy.await;
        (original, workspace, landing, earlier_copy)
    };
    let held = size::held(service, &saved.id, &request["history"]);
    let ((original, workspace, landing, earlier_copy), history) =
        Box::pin(async { tokio::join!(arriving, held) }).await;
    let returns = original.as_ref().filter(|it| it.refused.is_none());
    let trust_check = match (&workspace, runtime) {
        (Ok(workspace), Some(runtime))
            if returns.is_none() && !airship_engine::units::plain::is_plain(&saved.spec) =>
        {
            let inspected = runtime
                .move_trust_probe(&environment, &workspace.path, workspace.missing)
                .map_err(adapter_error);
            match inspected {
                Ok(()) => moves::options::check(
                    "session.trust",
                    "pass",
                    "Destination trust can be prepared before freeze",
                    "",
                ),
                Err(failure) => moves::options::check(
                    "session.trust",
                    "fail",
                    failure.message,
                    "Repair destination runtime trust before moving",
                ),
            }
        }
        _ if returns.is_some() => moves::options::check(
            "session.trust",
            "pass",
            "The session ran in this folder before",
            "",
        ),
        _ if airship_engine::units::plain::is_plain(&saved.spec) => moves::options::check(
            "session.trust",
            "pass",
            "Command launch requires no native folder trust",
            "",
        ),
        _ => moves::options::check(
            "session.trust",
            "fail",
            "Destination runtime trust could not be inspected",
            "Restore destination runtime and path inspection",
        ),
    };
    let mcp_files = context
        .runtimes
        .get(&saved.spec.runtime)
        .map(|runtime| runtime.read_adapter().mcp_config_files(&config))
        .unwrap_or_default();
    let home = service.home.clone();
    let requirements = framework.document["requires"]["commands"].clone();
    let mut facts = tokio::task::spawn_blocking(move || {
        moves::preflight::probe(&home, &mcp_files, &source, &required, &requirements)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?;
    facts["trust_check"] = trust_check;
    facts["earlier_copy"] = earlier_copy;
    facts["history"] = history;
    facts["lands_at"] = json!(landing);
    facts["workspace_missing"] = json!(workspace.as_ref().ok().map(|workspace| workspace.missing));
    facts["workspace_explicit"] = json!(requested.is_some());
    let note = original.as_ref().filter(|it| it.refused.is_some());
    let note = note.map(original::Original::note).unwrap_or_default();
    facts["workspace_check"] = match (workspace, returns) {
        (Ok(_), Some(original)) => original.check(),
        (Ok(workspace), None) => moves::options::check(
            "dest.path",
            "info",
            format!(
                "Destination checkout: {}{}{note}",
                workspace.path.display(),
                if workspace.missing {
                    " (created during prepare)"
                } else {
                    " (empty folder)"
                }
            ),
            moves::landing::REMEDY,
        ),
        (Err(failure), _) => {
            moves::options::check("dest.path", "fail", failure.message, moves::landing::REMEDY)
        }
    };
    let mut checks = Vec::new();
    if landing.is_some()
        && (framework.document["move"]["preflight"]["exec"].is_object()
            || framework.document["move"]["preflight"]["exec"].is_string())
    {
        let result = super::super::session_cmds::framework_hook(service,&framework,"/move/preflight/exec","move.preflight","move-check",json!({"side":"dst","unit":airship_engine::units::public_unit(&saved),"spec":saved.spec,"process_tree":[],"cwd":landing,"repo":{},"mode":workspace_mode}),framework.document["move"]["preflight"]["timeout_s"].as_u64().unwrap_or(10).clamp(1,10)).await;
        match result {
            Ok(result)=>checks.extend(result["checks"].as_array().into_iter().flatten().cloned()),
            Err(failure)=>checks.push(moves::options::check("framework.preflight","fail",failure.message,preflight_remedy(&failure.code,"Repair the destination framework preflight hook or use --leave framework.preflight"))),
        }
    }
    for check in &mut checks {
        let id = check["id"].as_str().unwrap_or("preflight");
        check["id"] = json!(if id.starts_with("framework.") {
            id.to_owned()
        } else {
            format!("framework.{id}")
        });
        check["area"] = json!("framework");
        check["leavable"] = json!(true);
        if !matches!(
            check["level"].as_str(),
            Some("pass" | "info" | "warn" | "wait" | "fail")
        ) {
            check["level"] = json!("fail");
        }
    }
    checks.push(moves::options::check(
        "framework.destination",
        if framework.failure.is_some() {
            "fail"
        } else {
            "pass"
        },
        format!(
            "Destination framework {}: {}",
            saved.spec.framework,
            framework
                .failure
                .as_ref()
                .map(|failure| failure.message.as_str())
                .unwrap_or("requirements inspected")
        ),
        "Restore the configured destination framework",
    ));
    facts["framework_checks"] = json!(checks);
    Ok(facts)
}

pub(in crate::service) async fn inspect_preflight(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> Result<PreflightInspection, ErrorRecord> {
    let target = text(invocation, "target");
    if let Some((host, name)) = target.split_once(':')
        && host != service.host
    {
        let probe = Invocation {
            command: CommandId::InternalMoveCheckSource,
            arguments: json!({"id":name}).as_object().cloned().unwrap_or_default(),
            options: Default::default(),
        };
        let data = Box::pin(forward_live(
            service,
            caller,
            probe,
            host,
            Some(json!(invocation).to_string()),
            None,
        ))
        .await?;
        let source = PreflightInspection::decode(&data)?;
        if source.saved.host != host || (source.saved.name != name && source.saved.id != name) {
            return Err(error(
                "delegation_invalid",
                "source inspection target differs",
            ));
        }
        return Ok(source);
    }
    let name = target
        .strip_prefix(&format!("{}:", service.host))
        .unwrap_or(target);
    let mut saved =
        airship_engine::units::resolve_target(&units::snapshot(service).await?.units, name)
            .filter(|unit| unit.closed.is_none())
            .cloned()
            .ok_or_else(|| error("unit_not_found", "move target is unavailable"))?;
    if service.home.starts_with(Path::new(&saved.spec.cwd)) {
        return Err(error(
            "preflight_failed",
            "source workspace contains managed state; choose a separate workspace",
        ));
    }
    if saved.phase != "live" && invocation.command != CommandId::MoveCheck {
        return Err(error("not_running", "move requires a live unit"));
    }
    let (on_move, _) = move_policy(service, &saved)?;
    if on_move == "refuse" && invocation.command != CommandId::MoveCheck {
        return Err(error("preflight_failed", "the unit role refuses moves"));
    }

    if let Some(name) = invocation
        .arguments
        .get("rename")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        && !airship_engine::units::valid_name(name)
    {
        return Err(error("invalid_value", "invalid destination name"));
    }
    for leave in moves::options::leaves(invocation.arguments.get("leave").unwrap_or(&Value::Null)) {
        if !matches!(leave.as_str(), "ws.nested_repo" | "git.submodule_dirty")
            && !leave.starts_with("framework.")
        {
            return Err(error(
                "preflight_failed",
                "only declared leavable checks may be left behind",
            ));
        }
    }
    let native_result = if saved.session_id.is_none() && saved.spec.runner.is_none() {
        empty_session(service, &saved).await
    } else {
        native(service, &saved, false).await
    };
    let (reference, identity, ready, native_failure) = match native_result {
        Ok((reference, identity, ready)) => (reference, identity, ready, None),
        Err(failure) if invocation.command == CommandId::MoveCheck => (
            moves::session::SessionRef {
                id: None,
                config: service.home.clone(),
                files: Vec::new(),
                locks: Vec::new(),
                live_records: None,
                bytes: 0,
                warnings: Vec::new(),
                runtime_version: None,
            },
            String::new(),
            false,
            Some(failure),
        ),
        Err(failure) => return Err(failure),
    };
    let projection = super::super::observations::projection(service, &saved)
        .await?
        .data;
    observed_context(&mut saved, &projection);
    let workspace = PathBuf::from(&saved.spec.cwd);
    let home = service.home.clone();
    let workspace_checks =
        tokio::task::spawn_blocking(move || moves::options::workspace_checks(&workspace, &home))
            .await
            .map_err(|failure| error("internal", failure.to_string()))?;
    let framework = move_framework(service, &saved)?;
    let root = units::snapshot(service)
        .await?
        .launches
        .iter()
        .find(|launch| launch.id == saved.launch_id)
        .cloned()
        .and_then(|launch| launch.root);
    let tree = if let Some(root) =
        root.filter(|_| native_failure.is_none() && saved.phase == "live")
    {
        tokio::task::spawn_blocking(move || {
            let managed = root.managed().map_err(storage_error)?;
            let members = airship_engine::observations::process::descendants(&managed.process).map_err(|failure|error("preflight_failed",failure.to_string()))?;
            members.into_iter().map(|identity| {
                let process = NativeProcessInspector.inspect(identity.pid).map_err(|failure|error("preflight_failed",failure.to_string()))?;
                if process.identity != identity { return Err(error("preflight_failed","Source process identity changed during preflight")); }
                let (argv,cwd) = airship_engine::observations::process::launch_details(&identity).map_err(|failure|error("preflight_failed",failure.to_string()))?;
                Ok(json!({"pid":identity.pid,"argv":argv,"cwd":cwd,"executable":process.executable}))
            }).collect::<Result<Vec<_>,ErrorRecord>>()
        }).await.map_err(|failure|error("internal",failure.to_string()))??
    } else {
        Vec::new()
    };
    let trust = service
        .writer
        .submit(DbRequest::Repos(airship_engine::repos::Request::List))
        .await
        .map_err(storage_error)?;
    let repo_identity =
        airship_engine::repos::inspect(&units::executable("git"), Path::new(&saved.spec.cwd))
            .await
            .ok();
    let trusted = match (trust, repo_identity) {
        (airship_engine::storage::DbReply::Repos(value), Some((path, identity))) => {
            value["repos"].as_array().into_iter().flatten().any(|repo| {
                repo["path"].as_str() == path.to_str()
                    && repo["identity"] == identity
                    && repo["trusted"] == true
            })
        }
        _ => false,
    };
    let root = PathBuf::from(&saved.spec.cwd);
    let config = reference.config.clone();
    let mcp_files = service
        .units
        .as_ref()
        .and_then(|context| context.runtimes.get(&saved.spec.runtime))
        .map(|runtime| runtime.read_adapter().mcp_config_files(&config))
        .unwrap_or_default();
    let document = framework.document.clone();
    let processes = tree.clone();
    let after = flag(invocation, "after_blockers");
    let auxiliary = tokio::task::spawn_blocking(move || {
        moves::preflight::inspect(&root, &mcp_files, &document, &processes, trusted, after)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
    .map_err(adapter_error)?;
    let folder = PathBuf::from(&saved.spec.cwd);
    let user_home = destination_home()?;
    let known = move || moves::workspace::history::known(&folder, &user_home);
    let history = size::within(known).await.flatten();
    let framework_checks = if framework.document["move"]["preflight"]["exec"].is_object()
        || framework.document["move"]["preflight"]["exec"].is_string()
    {
        let result = if tree.is_empty() || native_failure.is_some() {
            Err(error(
                "preflight_failed",
                "Source process ownership unavailable for framework preflight",
            ))
        } else {
            super::super::session_cmds::framework_hook(service,&framework,"/move/preflight/exec","move.preflight","move-check",json!({"side":"src","unit":airship_engine::units::public_unit(&saved),"spec":saved.spec,"process_tree":tree,"cwd":saved.spec.cwd,"repo":{},"mode":if Path::new(&saved.spec.cwd).join(".git").exists(){"git"}else{"directory"}}),framework.document["move"]["preflight"]["timeout_s"].as_u64().unwrap_or(10).clamp(1,10)).await
        };
        match result {
            Ok(result) => result["checks"].as_array().cloned().unwrap_or_default(),
            Err(failure) => vec![moves::options::check(
                "framework.preflight",
                "fail",
                failure.message,
                preflight_remedy(
                    &failure.code,
                    "Repair the framework preflight hook or use --leave framework.preflight",
                ),
            )],
        }
    } else {
        Vec::new()
    };
    let move_id = if let Some(id) = invocation.options.get("move_id").and_then(Value::as_str) {
        id.to_owned()
    } else {
        format!(
            "mv-check-{}",
            airship_engine::units::new_launch_id().map_err(storage_error)?
        )
    };
    let carry = if reference.id.is_none() {
        moves::session::strategy(&reference, true).map_err(adapter_error)?
    } else {
        let context = service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "unit context unavailable"))?;
        let runtime = context
            .runtimes
            .get(&saved.spec.runtime)
            .or_else(|| {
                saved
                    .spec
                    .runner
                    .as_ref()
                    .and_then(|_| context.runtimes.values().next())
            })
            .ok_or_else(|| error("runtime_not_installed", "session runtime unavailable"))?;
        runtime
            .carry_strategy(&reference, runtime.idle_resume())
            .map_err(adapter_error)?
    };
    let moving = airship_engine::units::move_hooks::moving(&service.writer, &saved.id)
        .await
        .map_err(storage_error)?;
    Ok(PreflightInspection {
        moving,
        on_move,
        framework: framework.document,
        carry,
        saved,
        reference,
        identity,
        ready,
        native_failure,
        projection,
        workspace: workspace_checks,
        auxiliary,
        history,
        framework_checks,
        move_id,
    })
}

pub(super) async fn preflight(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> Result<
    (
        airship_engine::units::Unit,
        moves::session::SessionRef,
        String,
        Value,
    ),
    ErrorRecord,
> {
    let source = Box::pin(inspect_preflight(service, caller, invocation)).await?;
    preflight_destination(service, caller, invocation, &source).await
}
