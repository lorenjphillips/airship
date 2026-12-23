use super::*;

pub(in crate::service) async fn server(
    service: &Service,
    unit: &engine_units::Unit,
) -> Result<airship_engine::host::tmux::ManagedServer, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    match state(service, &unit.id).await?.adoption {
        Some(adoption) => context
            .launcher
            .server
            .for_adoption(adoption)
            .map_err(|e| error("not_running", e.to_string())),
        None => Ok(context.launcher.server.clone()),
    }
}

pub(super) async fn resume(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    let snapshot = units::snapshot(service).await?;
    let id = text(invocation, "id");
    let history = units::history(service, Some(id)).await?;
    let history = history
        .iter()
        .find(|history| history.record["id"] == id)
        .ok_or_else(|| error("unit_not_found", "history record was not found"))?;
    if history.record["resumable"] == false {
        return Err(error("not_adoptable", "history record is not resumable"));
    }
    let reply = airship_engine::delivery::request(
        &service.writer,
        airship_engine::delivery::Request::Unsettled(history.unit_id.clone()),
    )
    .await
    .map_err(storage_error)?;
    if !matches!(
        reply,
        airship_engine::delivery::Reply::Result(Value::Bool(false))
    ) {
        return Err(error(
            "busy",
            format!(
                "archived input is pending or uncertain; inspect queue ls {} and its operations before resuming",
                history.unit_id
            ),
        ));
    }
    let session = history.record["session_id"]
        .as_str()
        .filter(|session| !session.is_empty())
        .ok_or_else(|| error("not_adoptable", "history record has no native session"))?;
    let spec = snapshot
        .launches
        .iter()
        .find(|launch| launch.id == history.launch_id)
        .and_then(|launch| launch.applied_spec.clone())
        .or_else(|| {
            snapshot
                .units
                .iter()
                .find(|unit| unit.id == history.unit_id)
                .map(|unit| unit.spec.clone())
        })
        .ok_or_else(|| {
            error(
                "not_adoptable",
                "history record has no saved launch specification",
            )
        })?;
    let name = invocation
        .arguments
        .get("as_")
        .and_then(Value::as_str)
        .or_else(|| history.record["name"].as_str())
        .ok_or_else(|| error("invalid_value", "history name missing"))?;
    start_saved(service, caller, invocation, key, spec, name, session).await
}

async fn start_saved(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    mut spec: engine_units::Spec,
    name: &str,
    session: &str,
) -> DispatchResult {
    if !engine_units::valid_name(name) {
        return Err(error("invalid_value", "invalid unit name"));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    spec.parent = units::lanes::caller_parent(service, caller).await?;
    let _guard = context.gate.lock().await;
    super::super::runtime_cmds::launchable(&spec)?;
    spec.launch.unit = name.into();
    spec.launch.prompt = None;
    spec.launch.resume_id = Some(session.into());
    spec.launch.session_id = Some(session.into());
    spec.launch.env.insert("AIRSHIP_UNIT".into(), name.into());
    spec.socket = match context.launcher.server.socket() {
        airship_engine::host::tmux::Socket::Name(name) => name.clone(),
        airship_engine::host::tmux::Socket::Path(path) => path.display().to_string(),
    };
    let raw = units::raw_config(context.launcher.paths.home())?;
    let host = &raw["hosts"][&service.host];
    let host_mode = host["permissions"]["mode"].as_str().unwrap_or("ask");
    if units::rank(&spec.permissions)
        .zip(units::rank(host_mode))
        .is_none_or(|(unit, host)| unit > host)
    {
        spec.permissions = host_mode.into();
        spec.launch.permission = host_mode.into();
    }
    let runtime = context
        .runtimes
        .get(&spec.runtime)
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?;
    let configured = units::ConfiguredRuntime {
        runtime: runtime.clone(),
        limits: serde_json::to_value(&spec.inputs).map_err(|e| error("internal", e.to_string()))?,
    };
    let launch = engine_units::new_launch_id().map_err(failure)?;
    engine_units::Prepared::validate(
        &context.launcher.paths,
        name,
        &launch,
        &spec,
        &configured,
        true,
    )
    .map_err(|e| error(&e.code, e.message))?;
    let key = key.ok_or_else(|| error("idempotency_conflict", "request key is required"))?;
    let policy = super::super::framework::policy(service).await?;
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|e| error(e.code(), e.to_string()))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(failure)?
        .at_policy(policy);
    let reply = engine_units::request(
        &service.writer,
        engine_units::Request::Begin(Box::new(engine_units::Begin {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            command: "start".into(),
            payload: serde_json::to_value(invocation)
                .map_err(|e| error("internal", e.to_string()))?,
            name: name.into(),
            spec: Some(Box::new(spec)),
            launch_id: launch,
            slots: host["slots"].as_u64().unwrap_or(2),
            heavy_slots: host["heavy_slots"].as_u64().unwrap_or(1),
            settled: None,
            dry_run: invocation.options.get("dry_run") == Some(&Value::Bool(true)),
        })),
    )
    .await
    .map_err(failure)?;
    match reply {
        engine_units::Reply::Validated => Ok((
            json!({"dry_run":true,"validated":true,"session_id":session,"name":name}),
            None,
        )),
        engine_units::Reply::Complete {
            operation_id,
            result,
        } => Ok((result, Some(units::receipt(service, operation_id).await?))),
        engine_units::Reply::Accepted { unit, .. } => {
            let mut receipt = units::receipt(service, unit.operation_id.clone()).await?;
            receipt.job = Some(unit.operation_id.clone());
            Ok((Value::Null, Some(receipt)))
        }
        _ => Err(error("internal", "unexpected resume admission reply")),
    }
}

fn reap_matches(invocation: &Invocation, role: &str, name: &str) -> bool {
    if invocation.command == CommandId::LaneReap {
        role == "lane"
            && invocation
                .arguments
                .get("name")
                .is_none_or(|value| value == name)
    } else {
        let filter = text(invocation, "role");
        filter.is_empty() || role == filter
    }
}

pub(super) async fn reap(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let panes = context
        .launcher
        .server
        .read()
        .on_blocking_pool(|server| server.panes())
        .await
        .map_err(|e| error("internal", e.to_string()))?;
    let mut reaped = Vec::new();
    let mut skipped = Vec::new();
    let parent_key = key.ok_or_else(|| error("idempotency_conflict", "request key is required"))?;
    let snapshot = units::snapshot(service).await?;
    let named = !text(invocation, "name").is_empty();
    for unit in snapshot
        .units
        .iter()
        .filter(|unit| {
            unit.closed.is_none() && reap_matches(invocation, &unit.spec.role, &unit.name)
        })
        .cloned()
    {
        let mut public = engine_units::public_unit(&unit);
        super::super::moves::decorate(service, &unit, &mut public).await?;
        let target = format!("{}:{}", unit.host, unit.name);
        if !public["move"].is_null()
            && !matches!(
                public["move"]["state"].as_str(),
                Some("done" | "rolled_back")
            )
        {
            skipped.push(json!({"unit":target,"reason":"moving"}));
            continue;
        }
        if unit.spec.capabilities.contains("restart") {
            continue;
        }
        let row = panes.iter().find(|row| {
            Some(&row.id) == unit.pane.as_ref()
                && row.unit == unit.name
                && row.launch == unit.launch_id
        });
        if !matches!(unit.phase.as_str(), "live" | "stopped")
            || (unit.phase != "stopped" && row.is_some_and(|row| !row.dead))
        {
            continue;
        }
        if !named
            && unit.spec.role == "lane"
            && unit.phase == "stopped"
            && !units::settle::finished(service, &snapshot, &unit).await?
        {
            skipped.push(json!({"unit":target,"reason":engine_units::lane::INTERRUPTED}));
            continue;
        }
        if let Some(reason) = units::lanes::unsaved(service, &unit, !dry_run).await? {
            skipped.push(json!({"unit":target,"reason":reason}));
            continue;
        }
        if !dry_run {
            match close(service, caller, &unit, &parent_key, None).await {
                Err(failure) if failure.code == "confirmation_required" => {
                    skipped.push(json!({"unit":target,"reason":"lanes running"}));
                    continue;
                }
                Err(failure) if failure.code != "unit_not_found" => return Err(failure),
                _ => {}
            }
        }
        reaped.push(target);
    }
    Ok((json!({"reaped":reaped,"skipped":skipped}), None))
}

pub(super) async fn close(
    service: &Service,
    caller: &mut VerifiedCaller,
    unit: &engine_units::Unit,
    key: &airship_protocol::ipc::RequestKey,
    settled: Option<&str>,
) -> Result<(), ErrorRecord> {
    let close = units::lanes::targeting(CommandId::Close, &unit.id);
    let child = airship_protocol::ipc::RequestKey {
        random: session_key(&key.random, &unit.id),
        issued_at: key.issued_at,
    };
    let (_, receipt) =
        units::dispatch_settled(service, caller, &close, Some(child), settled).await?;
    if let Some(operation) = receipt.and_then(|receipt| receipt.job) {
        arm_unit_job(service, &operation).await?;
        units::run_job(service, &operation).await?;
    }
    Ok(())
}

pub(super) fn session_key(parent: &str, unit: &str) -> String {
    session_ops::child_key(parent, unit)
}

pub(super) async fn arm_unit_job(service: &Service, operation: &str) -> Result<(), ErrorRecord> {
    if units::snapshot(service)
        .await?
        .jobs
        .iter()
        .any(|job| job.operation == operation && job.phase == "accepted")
    {
        engine_units::request(
            &service.writer,
            engine_units::Request::JobPhase {
                operation: operation.into(),
                from: "accepted".into(),
                phase: "ready".into(),
            },
        )
        .await
        .map_err(failure)?;
    }
    Ok(())
}

pub(in crate::service) fn service_caller(service: &Service) -> Result<VerifiedCaller, ErrorRecord> {
    let current = NativeProcessInspector
        .inspect(std::process::id())
        .map_err(|e| error("caller_unverified", e.to_string()))?;
    identity::verify_local(
        PeerCredentials {
            uid: current.identity.uid,
            gid: current.gid,
            pid: Some(current.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&service.host, service.uid, &[]),
    )
    .map_err(|e| error(e.code(), e.to_string()))
}

pub(super) async fn replay(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    key: Option<&airship_protocol::ipc::RequestKey>,
) -> Result<Option<(Value, Option<Receipt>)>, ErrorRecord> {
    let key = key.ok_or_else(|| error("idempotency_conflict", "request key is required"))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(failure)?
        .at_policy(super::super::framework::policy(service).await?);
    let result = engine_units::request(
        &service.writer,
        engine_units::Request::Replay {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random.clone(),
                issued_at: key.issued_at,
            },
            command: invocation.command.wire().into(),
            payload: serde_json::to_value(invocation)
                .map_err(|e| error("internal", e.to_string()))?,
        },
    )
    .await;
    match result {
        Ok(engine_units::Reply::Missing) => Ok(None),
        Ok(engine_units::Reply::Complete {
            operation_id,
            result,
        }) => Ok(Some((
            result,
            Some(units::receipt(service, operation_id).await?),
        ))),
        Ok(_) | Err(storage::Error::NotFound) => Err(error(
            "operation_outcome_unknown",
            "session operation is unfinished; inspect operation ls",
        )),
        Err(error) => Err(failure(error)),
    }
}

pub(super) fn handoff_stamp(path: &Path) -> Option<(u64, u64, u64, i64, i64)> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    ))
}
