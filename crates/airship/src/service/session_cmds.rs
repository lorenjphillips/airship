use super::*;
use airship_engine::units::{
    self as engine_units,
    session_ops::{self, Action, Mutation, Reply, Request},
};

fn failure(failure: storage::Error) -> ErrorRecord {
    match failure {
        storage::Error::NotFound => {
            error("unit_not_found", "session or history record was not found")
        }
        storage::Error::RevisionChanged => {
            error("busy", "unit changed; inspect it before retrying")
        }
        storage::Error::InvalidRequest("unit_exists") => {
            error("already_exists", "unit name is already in use")
        }
        storage::Error::InvalidRequest("unit_moving") => {
            error("unit_moving", "unit has an active move lease")
        }
        storage::Error::InvalidRequest("not_adoptable") => error(
            "not_adoptable",
            "only in-place adopted units can be released",
        ),
        storage::Error::InvalidRequest("session_outcome_unknown") => error(
            "operation_outcome_unknown",
            "session effect outcome is unknown; inspect operation ls before retrying",
        ),
        other => storage_error(other),
    }
}

async fn unit(service: &Service, target: &str) -> Result<engine_units::Unit, ErrorRecord> {
    let target = if let Some((host, name)) = target.split_once(':') {
        if host != service.host {
            return Err(error("host_not_found", "target belongs to another host"));
        }
        name
    } else {
        target
    };
    units::snapshot(service)
        .await?
        .units
        .into_iter()
        .find(|unit| unit.closed.is_none() && (unit.name == target || unit.id == target))
        .ok_or_else(|| error("unit_not_found", "unit was not found"))
}

pub(super) async fn state(
    service: &Service,
    unit: &str,
) -> Result<session_ops::State, ErrorRecord> {
    match session_ops::request(&service.writer, Request::Read(unit.into()))
        .await
        .map_err(failure)?
    {
        Reply::State(state) => Ok(state),
        _ => Err(error("internal", "unexpected session state reply")),
    }
}

pub(super) async fn decorate(
    service: &Service,
    unit: &engine_units::Unit,
    value: &mut Value,
) -> Result<(), ErrorRecord> {
    let state = state(service, &unit.id).await?;
    value["auto"] = json!(!state.disabled);
    if let Some(origin) = state.origin {
        value["origin"] = json!(origin);
    }
    if let Some(phase) = state.refresh {
        value["refresh"]["phase"] = json!(phase.phase);
    }
    Ok(())
}

pub async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    if caller.restrictions().read_only && invocation.command != CommandId::LaneLs {
        return Err(error(
            "operator_only",
            "read-only callers cannot change sessions",
        ));
    }
    if matches!(
        invocation.command,
        CommandId::Rename
            | CommandId::Auto
            | CommandId::Release
            | CommandId::HistoryForget
            | CommandId::InternalRehydrate
            | CommandId::Refresh
    ) && invocation.options.get("dry_run") != Some(&Value::Bool(true))
    {
        if let Some(replayed) = replay(service, caller, invocation, key.as_ref()).await? {
            return Ok(replayed);
        }
    }
    match invocation.command {
        CommandId::LaneLs | CommandId::LaneStop => {
            let mut alias = invocation.clone();
            alias.command = if invocation.command == CommandId::LaneLs {
                CommandId::Ls
            } else {
                CommandId::Stop
            };
            if invocation.command == CommandId::LaneLs {
                alias.arguments.insert("role".into(), json!("lane"));
            }
            return units::dispatch(service, caller, &alias, key).await;
        }
        CommandId::Reap | CommandId::LaneReap => {
            return reap(service, caller, invocation, key).await;
        }
        CommandId::HistoryResume => return resume(service, caller, invocation, key).await,
        CommandId::Refresh => return refresh(service, caller, invocation, key).await,
        CommandId::InternalRehydrate => return rehydrate(service, caller, invocation, key).await,
        CommandId::InternalClear => {
            let unit = unit(service, text(invocation, "unit")).await?;
            if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
                return Ok((json!({"unit":unit.name,"result":"planned"}), None));
            }
            refresh_pass(service, &unit).await?;
            return Ok((
                json!({"unit":unit.name,"phase":state(service,&unit.id).await?.refresh.map(|cycle|cycle.phase)}),
                None,
            ));
        }
        CommandId::Tick => {
            return Ok((
                health(
                    service,
                    flag(invocation, "fast"),
                    invocation.options.get("dry_run") == Some(&Value::Bool(true)),
                )
                .await?,
                None,
            ));
        }
        _ => {}
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let _guard = context.gate.lock().await;
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let saved = if invocation.command == CommandId::HistoryForget {
        None
    } else {
        Some(unit(service, text(invocation, "target")).await?)
    };
    let mut renamed = saved.clone();
    let action = match invocation.command {
        CommandId::Auto => Action::Auto(text(invocation, "state") == "on"),
        CommandId::Release => Action::Release,
        CommandId::HistoryForget => Action::Forget(text(invocation, "id").into()),
        CommandId::Rename => {
            let name = text(invocation, "new");
            if !engine_units::valid_name(name) {
                return Err(error("invalid_value", "invalid unit name"));
            }
            let unit = renamed
                .as_mut()
                .ok_or_else(|| error("unit_not_found", "unit was not found"))?;
            let old = context.launcher.paths.home().join("units").join(&unit.name);
            let new = context.launcher.paths.home().join("units").join(name);
            if name != unit.name
                && (new.symlink_metadata().is_ok()
                    || context
                        .launcher
                        .server
                        .read()
                        .sessions()
                        .map_err(|e| error("internal", e.to_string()))?
                        .iter()
                        .any(|session| session.name == name))
            {
                return Err(error(
                    "already_exists",
                    "unit directory or session name is already in use",
                ));
            }
            let mut spec =
                serde_json::to_value(&unit.spec).map_err(|e| error("internal", e.to_string()))?;
            remap(&mut spec, &old.to_string_lossy(), &new.to_string_lossy());
            unit.spec =
                serde_json::from_value(spec).map_err(|e| error("internal", e.to_string()))?;
            unit.name = name.into();
            unit.spec.launch.unit = name.into();
            unit.spec
                .launch
                .env
                .insert("AIRSHIP_UNIT".into(), name.into());
            Action::Rename {
                name: name.into(),
                spec: Box::new(unit.spec.clone()),
            }
        }
        _ => return Err(ErrorRecord::not_implemented(invocation.command.wire())),
    };
    let key = key.ok_or_else(|| error("idempotency_conflict", "request key is required"))?;
    let policy = super::framework::policy(service).await?;
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|e| error(e.code(), e.to_string()))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(failure)?
        .at_policy(policy);
    let reply = session_ops::request(
        &service.writer,
        Request::Mutate(Box::new(Mutation {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            command: invocation.command.wire().into(),
            payload: serde_json::to_value(invocation)
                .map_err(|e| error("internal", e.to_string()))?,
            unit: saved.as_ref().map(|unit| unit.id.clone()),
            revision: saved.as_ref().map_or(0, |unit| unit.revision),
            action,
            dry_run,
        })),
    )
    .await
    .map_err(failure)?;
    match reply {
        Reply::Validated => Ok((json!({"dry_run":true,"validated":true}), None)),
        Reply::Complete { operation, result } => {
            Ok((result, Some(units::receipt(service, operation).await?)))
        }
        Reply::Intent(operation) => {
            let original = saved.ok_or_else(|| error("internal", "unit missing"))?;
            let result = if invocation.command == CommandId::Rename {
                let renamed = renamed.ok_or_else(|| error("internal", "renamed unit missing"))?;
                if original.name != renamed.name {
                    context
                        .launcher
                        .server
                        .rename_session(
                            original.pane.as_deref(),
                            &original.name,
                            &original.launch_id,
                            &renamed.name,
                        )
                        .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                    let old = context
                        .launcher
                        .paths
                        .home()
                        .join("units")
                        .join(&original.name);
                    let new = context
                        .launcher
                        .paths
                        .home()
                        .join("units")
                        .join(&renamed.name);
                    if old.exists() {
                        std::fs::rename(&old, &new)
                            .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                        std::os::unix::fs::symlink(&new, &old)
                            .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                    }
                }
                json!({"unit":engine_units::public_unit(&renamed)})
            } else {
                let socket = if original.spec.socket.starts_with('/') {
                    airship_engine::host::tmux::Socket::Path(original.spec.socket.clone().into())
                } else {
                    airship_engine::host::tmux::Socket::Name(original.spec.socket.clone())
                };
                if let Some(pane) = &original.pane {
                    context
                        .launcher
                        .server
                        .read()
                        .at_socket(socket)
                        .map_err(|e| error("operation_outcome_unknown", e.to_string()))?
                        .adopted_pane(
                            pane,
                            &original.name,
                            &original.launch_id,
                            units::snapshot(service)
                                .await?
                                .launches
                                .into_iter()
                                .find(|launch| launch.id == original.launch_id)
                                .and_then(|launch| launch.root)
                                .ok_or_else(|| {
                                    error(
                                        "operation_outcome_unknown",
                                        "adopted pane identity unavailable",
                                    )
                                })?
                                .managed()
                                .map_err(storage_error)?
                                .process,
                        )
                        .map_err(|e| error("operation_outcome_unknown", e.to_string()))?
                        .release()
                        .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                }
                json!({"released":format!("{}:{}",original.host,original.name),"pane":original.pane})
            };
            let Reply::Complete { operation, result } =
                session_ops::request(&service.writer, Request::Finish { operation, result })
                    .await
                    .map_err(failure)?
            else {
                return Err(error("internal", "session completion missing"));
            };
            Ok((result, Some(units::receipt(service, operation).await?)))
        }
        _ => Err(error("internal", "unexpected session mutation reply")),
    }
}

fn remap(value: &mut Value, old: &str, new: &str) {
    match value {
        Value::String(text) => *text = text.replace(old, new),
        Value::Array(values) => {
            for value in values {
                remap(value, old, new);
            }
        }
        Value::Object(values) => {
            for value in values.values_mut() {
                remap(value, old, new);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rename_remaps_nested_launch_paths() {
        let mut value = json!({"argv":["/fixture/units/old/launch/runner"],"env":{"AIRSHIP_UNIT_DIR":"/fixture/units/old/launch"},"other":4});
        remap(&mut value, "/fixture/units/old", "/fixture/units/new");
        assert_eq!(value["argv"][0], "/fixture/units/new/launch/runner");
        assert_eq!(
            value["env"]["AIRSHIP_UNIT_DIR"],
            "/fixture/units/new/launch"
        );
        assert_eq!(value["other"], 4);
    }
}

async fn resume(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    let snapshot = units::snapshot(service).await?;
    let history = snapshot
        .history
        .iter()
        .find(|history| history.record["id"] == text(invocation, "id"))
        .ok_or_else(|| error("unit_not_found", "history record was not found"))?;
    if history.record["resumable"] == false {
        return Err(error("not_adoptable", "history record is not resumable"));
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
    let _guard = context.gate.lock().await;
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
    let policy = super::framework::policy(service).await?;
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

async fn reap(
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
    let role = if invocation.command == CommandId::LaneReap {
        "lane"
    } else {
        text(invocation, "role")
    };
    let parent_key = key.ok_or_else(|| error("idempotency_conflict", "request key is required"))?;
    for unit in units::snapshot(service)
        .await?
        .units
        .into_iter()
        .filter(|unit| unit.closed.is_none() && (role.is_empty() || unit.spec.role == role))
    {
        let mut public = engine_units::public_unit(&unit);
        super::moves::decorate(service, &unit, &mut public).await?;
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
        if !dry_run {
            let mut close = invocation.clone();
            close.command = CommandId::Close;
            close.arguments = json!({"target":target})
                .as_object()
                .cloned()
                .ok_or_else(|| error("internal", "close arguments unavailable"))?;
            let child = airship_protocol::ipc::RequestKey {
                random: session_key(&parent_key.random, &unit.id),
                issued_at: parent_key.issued_at,
            };
            let (_, receipt) = units::dispatch(service, caller, &close, Some(child)).await?;
            if let Some(operation) = receipt.and_then(|receipt| receipt.job) {
                arm_unit_job(service, &operation).await?;
                units::run_job(service, &operation).await?;
            }
        }
        reaped.push(target);
    }
    Ok((json!({"reaped":reaped,"skipped":skipped}), None))
}

fn session_key(parent: &str, unit: &str) -> String {
    session_ops::child_key(parent, unit)
}

async fn arm_unit_job(service: &Service, operation: &str) -> Result<(), ErrorRecord> {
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

fn service_caller(service: &Service) -> Result<VerifiedCaller, ErrorRecord> {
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

pub(super) async fn health(
    service: &Service,
    fast: bool,
    dry_run: bool,
) -> Result<Value, ErrorRecord> {
    if !dry_run {
        super::observations::poll(service).await?;
        units::reconcile(service).await?;
        delivery::reconcile_all(service).await?;
        delivery::poll(service).await?;
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let panes = context
        .launcher
        .server
        .read()
        .on_blocking_pool(|server| server.panes())
        .await
        .map_err(|e| error("internal", e.to_string()))?;
    let raw = units::raw_config(context.launcher.paths.home())?;
    let policy = airship_engine::tick::Policy {
        restart_after: raw["tick"]["restart_after_minutes"]
            .as_u64()
            .unwrap_or(30)
            .saturating_mul(60),
        max_restarts: raw["tick"]["max_restarts"].as_u64().unwrap_or(3).min(100) as usize,
        ..Default::default()
    };
    let mut actions = Vec::new();
    for unit in units::snapshot(service)
        .await?
        .units
        .into_iter()
        .filter(|unit| unit.closed.is_none())
    {
        let original = state(service, &unit.id).await?;
        let mut public = engine_units::public_unit(&unit);
        super::moves::decorate(service, &unit, &mut public).await?;
        let moving = !public["move"].is_null()
            && !matches!(
                public["move"]["state"].as_str(),
                Some("done" | "rolled_back")
            );
        let dead = unit.phase == "stopped"
            || !panes.iter().any(|pane| {
                Some(&pane.id) == unit.pane.as_ref()
                    && pane.unit == unit.name
                    && pane.launch == unit.launch_id
                    && !pane.dead
            });
        let (action, next) =
            airship_engine::tick::plan(&unit, &original, dead, moving, now(), fast, policy);
        let target = format!("{}:{}", unit.host, unit.name);
        actions.push(json!({"unit":target,"step":"health","result":action,"dry_run":dry_run}));
        if dry_run || moving {
            continue;
        }
        if original.refresh.is_some() {
            if let Err(failure) = refresh_pass(service, &unit).await {
                actions.push(
                    json!({"unit":target,"step":"refresh","result":"failed","error":failure}),
                );
            }
            continue;
        }
        if serde_json::to_value(&original).map_err(|e| error("internal", e.to_string()))?
            != serde_json::to_value(&next).map_err(|e| error("internal", e.to_string()))?
        {
            session_ops::request(
                &service.writer,
                Request::Health {
                    unit: unit.id.clone(),
                    launch: unit.launch_id.clone(),
                    revision: unit.revision,
                    state: next.clone(),
                },
            )
            .await
            .map_err(failure)?;
        }
        if !fast
            && !dead
            && !original.disabled
            && now() >= original.cooldown_until
            && unit.spec.capabilities.contains("refresh")
            && context
                .read_adapters
                .get(&unit.spec.runtime)
                .is_some_and(|adapter| adapter.refresh_mode() == "handoff")
        {
            let projection = super::observations::projection(service, &unit).await?;
            if unit
                .spec
                .inputs
                .ctx_limit
                .zip(projection.data["ctx_tokens"].as_u64())
                .is_some_and(|(limit, tokens)| tokens >= limit)
            {
                let mut caller = service_caller(service)?;
                let key = RequestKey::generate(now()).map_err(failure)?;
                let invocation = Invocation {
                    command: CommandId::Refresh,
                    arguments: json!({"target":unit.id})
                        .as_object()
                        .cloned()
                        .ok_or_else(|| error("internal", "refresh arguments unavailable"))?,
                    options: Default::default(),
                };
                match refresh(
                    service,
                    &mut caller,
                    &invocation,
                    Some(airship_protocol::ipc::RequestKey {
                        random: key.random,
                        issued_at: key.issued_at,
                    }),
                )
                .await
                {
                    Ok((_, receipt)) => {
                        if let Some(operation) = receipt.and_then(|receipt| receipt.delivery) {
                            delivery::run_job(service, &operation).await?;
                        }
                    }
                    Err(failure) => actions.push(
                        json!({"unit":target,"step":"refresh","result":"failed","error":failure}),
                    ),
                }
            }
        }
        if action == airship_engine::tick::Action::Restart {
            let mut caller = service_caller(service)?;
            let invocation = Invocation {
                command: CommandId::Restart,
                arguments: json!({"target":target})
                    .as_object()
                    .cloned()
                    .ok_or_else(|| error("internal", "restart arguments unavailable"))?,
                options: Default::default(),
            };
            let key = RequestKey::generate(now()).map_err(failure)?;
            let result = units::dispatch(
                service,
                &mut caller,
                &invocation,
                Some(airship_protocol::ipc::RequestKey {
                    random: key.random,
                    issued_at: key.issued_at,
                }),
            )
            .await;
            match result {
                Ok((_, Some(receipt))) => {
                    if let Some(operation) = receipt.job {
                        arm_unit_job(service, &operation).await?;
                        units::run_job(service, &operation).await?;
                    }
                }
                Ok(_) => {}
                Err(error) => actions
                    .push(json!({"unit":target,"step":"restart","result":"failed","error":error})),
            }
        }
    }
    if !dry_run && !fast {
        super::moves::poll(service).await?;
        airship_engine::notifications::request(
            &service.writer,
            airship_engine::notifications::Request::Maintain {
                decision_days: raw["decisions"]["keep_days"].as_u64().unwrap_or(90),
            },
        )
        .await
        .map_err(storage_error)?;
    }
    Ok(json!({"host":service.host,"fast":fast,"actions":actions}))
}

pub(super) async fn notification_status(service: &Service) -> Result<Value, ErrorRecord> {
    match airship_engine::notifications::request(
        &service.writer,
        airship_engine::notifications::Request::Read { after: 0 },
    )
    .await
    .map_err(storage_error)?
    {
        airship_engine::notifications::Reply::Events(events) => Ok(json!(events)),
        _ => Err(error("internal", "notification projection unavailable")),
    }
}

fn framework_for(
    service: &Service,
    unit: &engine_units::Unit,
) -> Result<airship_engine::framework::Framework, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let raw = units::raw_config(context.launcher.paths.home())?;
    let mut loader = airship_engine::framework::Loader::new(context.launcher.paths.home());
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.setting_overrides = raw["framework_settings"].clone();
    let name = unit
        .spec
        .framework
        .split('@')
        .next()
        .unwrap_or(&context.framework);
    let framework = loader.active(name, &raw["framework_overrides"]);
    if let Some(failure) = &framework.failure {
        return Err(error(&failure.code, failure.message.clone()));
    }
    Ok(framework)
}

fn refresh_variables(
    service: &Service,
    unit: &engine_units::Unit,
    framework: &airship_engine::framework::Framework,
) -> Value {
    let mut public = engine_units::public_unit(unit);
    public["unit_dir"] = json!(service.home.join("units").join(&unit.name));
    public["handoff_path"] = json!(
        service
            .home
            .join("units")
            .join(&unit.name)
            .join("handoff.md")
    );
    json!({"unit":public,"host":{"id":service.host},"settings":framework.values,"k":0,"lim":unit.spec.inputs.ctx_limit.unwrap_or(0)/1000})
}

fn refresh_text(
    service: &Service,
    unit: &engine_units::Unit,
    framework: &airship_engine::framework::Framework,
    kind: &str,
    handoff: &str,
) -> Result<String, ErrorRecord> {
    let mut variables = refresh_variables(service, unit, framework);
    variables["unit"]["handoff_path"] = json!(handoff);
    let source=framework.read_text(&format!("/refresh/{kind}")).map_err(|e|error(&e.code,e.message))?.unwrap_or_else(||if kind=="request" {
        "Context refresh: write your handoff to {{unit.handoff_path}} now with in-flight work, blockers, open decisions, and exact next steps, then end your turn. Airship clears context and resumes you from it.".into()
    } else {"Context was refreshed by Airship. Continue from your handoff.".into()});
    airship_engine::framework::render(&source, &variables).map_err(|e| error(&e.code, e.message))
}

async fn refresh(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    let saved = unit(service, text(invocation, "target")).await?;
    if !saved.spec.capabilities.contains("refresh") {
        return Err(error("no_refresh_cap", "unit has no refresh capability"));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let adapter = context
        .read_adapters
        .get(&saved.spec.runtime)
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?;
    if adapter.refresh_mode() == "compact" {
        let mut send = send_invocation(
            &saved,
            &adapter.refresh_input(""),
            flag(invocation, "queue"),
        );
        send.options = invocation.options.clone();
        let (result, receipt) = delivery::dispatch(service, caller, &send, key).await?;
        return Ok((
            json!({"unit":format!("{}:{}",saved.host,saved.name),"mode":"compact","phase":"requested","delivery":result}),
            receipt,
        ));
    }
    let previous = state(service, &saved.id).await?;
    if let Some(cycle) = previous.refresh {
        return Ok((
            json!({"unit":format!("{}:{}",saved.host,saved.name),"mode":"handoff","phase":cycle.phase}),
            None,
        ));
    }
    let framework = framework_for(service, &saved)?;
    let variables = refresh_variables(service, &saved, &framework);
    let path = framework.document["refresh"]["handoff_path"]
        .as_str()
        .unwrap_or("{{unit.unit_dir}}/handoff.md");
    let handoff = airship_engine::framework::render(path, &variables)
        .map_err(|e| error(&e.code, e.message))?;
    let request = refresh_text(service, &saved, &framework, "request", &handoff)?;
    if engine_units::answer_forgery(&request) {
        return Err(error(
            "answer_forgery",
            "refresh text contains a reserved answer marker",
        ));
    }
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let key = key.ok_or_else(|| error("idempotency_conflict", "request key is required"))?;
    let cycle = session_ops::Cycle {
        id: key.random.clone(),
        launch: saved.launch_id.clone(),
        session: saved.session_id.clone(),
        phase: "handoff_intent".into(),
        started: now(),
        operation: None,
        handoff_before: handoff_stamp(Path::new(&handoff)),
        handoff,
        asks: 0,
    };
    let policy = super::framework::policy(service).await?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(failure)?
        .at_policy(policy);
    let reply = session_ops::request(
        &service.writer,
        Request::Mutate(Box::new(Mutation {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random.clone(),
                issued_at: key.issued_at,
            },
            command: "refresh".into(),
            payload: serde_json::to_value(invocation)
                .map_err(|e| error("internal", e.to_string()))?,
            unit: Some(saved.id.clone()),
            revision: saved.revision,
            action: Action::Refresh(cycle.clone()),
            dry_run,
        })),
    )
    .await
    .map_err(failure)?;
    if matches!(reply, Reply::Validated) {
        return Ok((
            json!({"unit":format!("{}:{}",saved.host,saved.name),"mode":"handoff","phase":"planned"}),
            None,
        ));
    }
    let send = send_invocation(&saved, &adapter.refresh_input(&request), true);
    let (result, receipt) = delivery::dispatch(
        service,
        caller,
        &send,
        Some(airship_protocol::ipc::RequestKey {
            random: session_key(&cycle.id, "handoff"),
            issued_at: key.issued_at,
        }),
    )
    .await?;
    let mut next = cycle.clone();
    next.phase = "handoff".into();
    next.operation = receipt
        .as_ref()
        .and_then(|receipt| receipt.delivery.clone());
    transition_refresh(service, &saved, &cycle, Some(next), 0).await?;
    Ok((
        json!({"unit":format!("{}:{}",saved.host,saved.name),"mode":"handoff","phase":"handoff","delivery":result}),
        receipt,
    ))
}

fn send_invocation(unit: &engine_units::Unit, text: &str, queue: bool) -> Invocation {
    let mut arguments = serde_json::Map::new();
    arguments.insert("target".into(), json!(unit.id));
    arguments.insert("text".into(), json!(text));
    arguments.insert("queue".into(), json!(queue));
    Invocation {
        command: CommandId::Send,
        arguments,
        options: Default::default(),
    }
}

async fn transition_refresh(
    service: &Service,
    unit: &engine_units::Unit,
    current: &session_ops::Cycle,
    next: Option<session_ops::Cycle>,
    cooldown_until: u64,
) -> Result<(), ErrorRecord> {
    session_ops::request(
        &service.writer,
        Request::Refresh {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            expected: Some(format!("{}:{}", current.id, current.phase)),
            cycle: next,
            cooldown_until,
        },
    )
    .await
    .map_err(failure)?;
    Ok(())
}

async fn refresh_pass(service: &Service, unit: &engine_units::Unit) -> Result<(), ErrorRecord> {
    let Some(cycle) = state(service, &unit.id).await?.refresh else {
        return Ok(());
    };
    if cycle.launch != unit.launch_id {
        return Err(error("busy", "refresh belongs to an earlier launch"));
    }
    let framework = framework_for(service, unit)?;
    let timeout = framework.document["refresh"]["clear_timeout_s"]
        .as_u64()
        .unwrap_or(900);
    if now() > cycle.started.saturating_add(timeout) {
        return transition_refresh(
            service,
            unit,
            &cycle,
            None,
            now().saturating_add(
                framework.document["refresh"]["giveup_cooldown_s"]
                    .as_u64()
                    .unwrap_or(1800),
            ),
        )
        .await;
    }
    if cycle.phase.ends_with("_intent") {
        return Err(error(
            "operation_outcome_unknown",
            "refresh submission intent has no confirmed admission; inspect operation ls",
        ));
    }
    if cycle.phase == "clearing" && unit.session_id != cycle.session {
        let mut text = format!("You are unit {} on {}.\n", unit.name, unit.host);
        let mut file = std::fs::File::open(&cycle.handoff)
            .map_err(|e| error("invalid_value", e.to_string()))?;
        let mut body = String::new();
        std::io::Read::read_to_string(
            &mut std::io::Read::take(&mut file, 1024 * 1024 + 1),
            &mut body,
        )
        .map_err(|e| error("invalid_value", e.to_string()))?;
        if body.len() > 1024 * 1024 {
            return Err(error("content_too_large", "handoff exceeds 1 MiB"));
        }
        text.push_str("=== Latest handoff ===\n");
        text.push_str(&body);
        text.push('\n');
        text.push_str(&refresh_text(
            service,
            unit,
            &framework,
            "resume",
            &cycle.handoff,
        )?);
        return refresh_send(service, unit, &cycle, "resuming", &text).await;
    }
    let queue = match airship_engine::delivery::request(
        &service.writer,
        airship_engine::delivery::Request::Queue(unit.id.clone()),
    )
    .await
    .map_err(storage_error)?
    {
        airship_engine::delivery::Reply::Queue(queue) => queue,
        _ => return Err(error("internal", "refresh queue unavailable")),
    };
    let delivered = cycle.operation.as_ref().is_some_and(|operation| {
        queue
            .messages
            .iter()
            .any(|message| &message.operation == operation && message.status == "delivered")
    });
    if !delivered {
        return Ok(());
    }
    if cycle.phase == "resuming" {
        return transition_refresh(
            service,
            unit,
            &cycle,
            None,
            now().saturating_add(
                framework.document["refresh"]["cooldown_s"]
                    .as_u64()
                    .unwrap_or(600),
            ),
        )
        .await;
    }
    let (reason, _) = delivery::gate(service, unit).await?;
    if !reason.is_empty() {
        return Ok(());
    }
    if cycle.phase == "handoff" {
        let fresh = handoff_stamp(Path::new(&cycle.handoff)) != cycle.handoff_before
            && std::fs::metadata(&cycle.handoff).is_ok_and(|metadata| {
                metadata.is_file()
                    && metadata
                        .modified()
                        .ok()
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .is_some_and(|time| time.as_secs() >= cycle.started)
            });
        if !fresh {
            if cycle.asks
                >= framework.document["refresh"]["max_asks"]
                    .as_u64()
                    .unwrap_or(2)
            {
                return transition_refresh(service, unit, &cycle, None, now().saturating_add(1800))
                    .await;
            }
            return refresh_send(
                service,
                unit,
                &cycle,
                "handoff",
                &refresh_text(service, unit, &framework, "request", &cycle.handoff)?,
            )
            .await;
        }
        if framework
            .entry_point("/refresh/busy_probe/exec")
            .map_err(|e| error(&e.code, e.message))?
            .is_some()
        {
            if refresh_busy(service, unit, &framework).await? {
                return Ok(());
            }
        }
        let adapter = service
            .units
            .as_ref()
            .and_then(|context| context.read_adapters.get(&unit.spec.runtime))
            .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?;
        let clear = adapter
            .clear_input()
            .ok_or_else(|| error("no_refresh_cap", "runtime has no clear operation"))?;
        return refresh_send(service, unit, &cycle, "clearing", clear).await;
    }
    Ok(())
}

async fn refresh_send(
    service: &Service,
    unit: &engine_units::Unit,
    cycle: &session_ops::Cycle,
    phase: &str,
    text: &str,
) -> Result<(), ErrorRecord> {
    let mut intent = cycle.clone();
    intent.phase = format!("{phase}_intent");
    intent.operation = None;
    transition_refresh(service, unit, cycle, Some(intent.clone()), 0).await?;
    let mut caller = service_caller(service)?;
    let send = send_invocation(unit, text, true);
    let (_, receipt) = delivery::dispatch(
        service,
        &mut caller,
        &send,
        Some(airship_protocol::ipc::RequestKey {
            random: session_key(&cycle.id, &format!("{phase}:{}", cycle.asks)),
            issued_at: now(),
        }),
    )
    .await?;
    let mut next = intent.clone();
    next.phase = phase.into();
    next.asks += 1;
    next.operation = receipt
        .as_ref()
        .and_then(|receipt| receipt.delivery.clone());
    transition_refresh(service, unit, &intent, Some(next), 0).await?;
    if let Some(operation) = receipt.and_then(|receipt| receipt.delivery) {
        delivery::run_job(service, &operation).await?;
    }
    Ok(())
}

async fn refresh_busy(
    service: &Service,
    unit: &engine_units::Unit,
    framework: &airship_engine::framework::Framework,
) -> Result<bool, ErrorRecord> {
    let Some(entry) = framework
        .entry_point("/refresh/busy_probe/exec")
        .map_err(|e| error(&e.code, e.message))?
    else {
        return Ok(false);
    };
    let home = service.home.clone();
    let host = service.host.clone();
    let writer = service.writer.clone();
    let unit = unit.clone();
    let timeout = Duration::from_secs(
        framework.document["refresh"]["busy_probe"]["timeout_s"]
            .as_u64()
            .unwrap_or(10)
            .min(60),
    );
    let cancelled = service.stop.subscribe();
    let id = format!(
        "refresh-{}",
        engine_units::new_launch_id().map_err(failure)?
    );
    let framework_name = framework.document["name"]
        .as_str()
        .unwrap_or("framework")
        .to_owned();
    tokio::task::spawn_blocking(move || {
        let context=super::framework::context(&home,&host,None)?;
        let root=match writer.submit_blocking(DbRequest::Units(engine_units::Request::Read)).map_err(storage_error)? {
            DbReply::Units(engine_units::Reply::Snapshot(snapshot))=>snapshot.launches.into_iter().find(|launch|launch.id==unit.launch_id).and_then(|launch|launch.root).ok_or_else(||error("busy","runtime root unavailable"))?,
            _=>return Err(error("internal","runtime root unavailable")),
        };
        let processes=airship_engine::observations::process::descendants(&root.managed().map_err(storage_error)?.process).map_err(|e|error("busy",e.to_string()))?;
        let processes:Vec<_>=processes.into_iter().map(|process|json!({"pid":process.pid})).collect();
        let result=super::framework::dispatch(&writer,&context,super::framework::Hook {
            entry:&entry,hook:"refresh.busy",id:"refresh",job_id:id,request:json!({"api":1,"hook":"refresh.busy","id":"refresh","now":now(),"input":{"unit":engine_units::public_unit(&unit),"process_tree":processes}}),scope:identity::CallbackScope {framework_label:framework_name,served:Some(identity::ServedUnit{unit_id:unit.id.clone(),launch_id:unit.launch_id.clone(),parent:unit.spec.parent.clone()})},restrictions:identity::Restrictions{read_only:true,..Default::default()},timeout,cancelled,
        })?.value();
        Ok(result["busy"].as_bool().unwrap_or(true))
    }).await.map_err(|e|error("busy",e.to_string()))?
}

async fn rehydrate(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    let directory = PathBuf::from(text(invocation, "dir"))
        .canonicalize()
        .map_err(|e| error("invalid_value", e.to_string()))?;
    if !directory.is_dir() {
        return Err(error("invalid_value", "workspace is not a directory"));
    }
    let plan = dependency_plan(&directory).map_err(|e| error("invalid_value", e.to_string()))?;
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let key = key.ok_or_else(|| error("idempotency_conflict", "request key is required"))?;
    let policy = super::framework::policy(service).await?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(failure)?
        .at_policy(policy);
    let reply = session_ops::request(
        &service.writer,
        Request::Mutate(Box::new(Mutation {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            command: "_rehydrate".into(),
            payload: serde_json::to_value(invocation)
                .map_err(|e| error("internal", e.to_string()))?,
            unit: None,
            revision: 0,
            action: Action::Work(json!({"root":directory,"jobs":plan})),
            dry_run,
        })),
    )
    .await
    .map_err(failure)?;
    match reply {
        Reply::Validated => Ok((json!({"jobs":plan,"ok":true,"dry_run":true}), None)),
        Reply::Complete { operation, result } => {
            Ok((result, Some(units::receipt(service, operation).await?)))
        }
        Reply::Intent(operation) => {
            let mut receipt = units::receipt(service, operation.clone()).await?;
            receipt.job = Some(operation);
            Ok((Value::Null, Some(receipt)))
        }
        _ => Err(error("internal", "rehydration admission unavailable")),
    }
}

fn dependency_plan(root: &Path) -> io::Result<Vec<Value>> {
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

fn dependency_files(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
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

pub(super) async fn run_job(service: &Service, operation: &str) -> Result<Value, ErrorRecord> {
    let Reply::Work(plan) = session_ops::request(&service.writer, Request::Claim(operation.into()))
        .await
        .map_err(failure)?
    else {
        return Err(error("internal", "dependency plan missing"));
    };
    let root = plan["root"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| error("internal", "workspace missing"))?;
    let jobs = plan["jobs"]
        .as_array()
        .cloned()
        .ok_or_else(|| error("internal", "dependency jobs missing"))?;
    let result = tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        for job in jobs {
            let dir = job["dir"].as_str().unwrap_or(".");
            let outcome = (|| -> io::Result<std::process::Output> {
                let cwd = root.join(dir).canonicalize()?;
                if !cwd.starts_with(&root) {
                    return Err(io::Error::other(
                        "dependency directory is outside the workspace",
                    ));
                }
                let args = job["argv"]
                    .as_array()
                    .ok_or_else(|| io::Error::other("dependency argv missing"))?;
                let argv = args
                    .iter()
                    .map(|arg| {
                        arg.as_str()
                            .map(String::from)
                            .ok_or_else(|| io::Error::other("dependency argv invalid"))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                let command = argv
                    .first()
                    .ok_or_else(|| io::Error::other("dependency argv empty"))?;
                let program = if command.contains('/') {
                    cwd.join(command)
                } else {
                    units::executable(command)
                };
                session_ops::run_command(&program, &argv[1..], &cwd, Duration::from_secs(900))
            })();
            let (ok, last_line) = match outcome {
                Ok(output) => {
                    let text = if output.stderr.is_empty() {
                        &output.stdout
                    } else {
                        &output.stderr
                    };
                    (
                        output.status.success(),
                        String::from_utf8_lossy(text)
                            .lines()
                            .last()
                            .unwrap_or("")
                            .chars()
                            .take(160)
                            .collect::<String>(),
                    )
                }
                Err(failure) => (false, failure.to_string()),
            };
            results.push(json!({"id":job["id"],"cmd":job["argv"],"ok":ok,"last_line":last_line}));
        }
        json!({"ok":results.iter().all(|job|job["ok"]==true),"jobs":results})
    })
    .await
    .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
    session_ops::request(
        &service.writer,
        Request::WorkResult {
            operation: operation.into(),
            result: result.clone(),
        },
    )
    .await
    .map_err(failure)?;
    Ok(result)
}

#[cfg(test)]
mod dependency_tests {
    use super::*;
    #[test]
    fn scan_skips_dependency_caches_and_symlinks() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "airship-dependency-fixture-{}",
            engine_units::new_launch_id().map_err(io::Error::other)?
        ));
        std::fs::create_dir(&root)?;
        let result = (|| {
            std::fs::create_dir(root.join("node_modules"))?;
            std::fs::write(root.join("node_modules/package-lock.json"), b"{}")?;
            std::fs::create_dir(root.join("project"))?;
            std::fs::write(root.join("project/uv.lock"), b"")?;
            std::os::unix::fs::symlink(root.join("project"), root.join("linked"))?;
            let mut files = Vec::new();
            dependency_files(&root, &root, &mut files)?;
            assert_eq!(files, vec![PathBuf::from("project/uv.lock")]);
            Ok(())
        })();
        std::fs::remove_dir_all(&root)?;
        result
    }
}

pub(crate) fn controller_upload(
    config: &airship_engine::config::Config,
    invocation: &Invocation,
) -> Result<Value, ErrorRecord> {
    let host = invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .filter(|host| !host.is_empty())
        .unwrap_or(&config.host);
    if host != config.host && !config.hosts.iter().any(|configured| configured == host) {
        return Err(error(
            "host_not_found",
            "upload destination is not configured",
        ));
    }
    let inputs = invocation
        .arguments
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| error("bad_args", "upload requires local files or directories"))?;
    let mut sources = Vec::new();
    let mut names = Vec::new();
    let mut total = 0u64;
    let mut entries = 0usize;
    for input in inputs {
        let input = input
            .as_str()
            .ok_or_else(|| error("invalid_value", "upload source must be a path"))?;
        let path = if input == "~" {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        } else if let Some(suffix) = input.strip_prefix("~/") {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(suffix)
        } else {
            PathBuf::from(input)
        };
        let path = std::path::absolute(path).map_err(|e| error("invalid_value", e.to_string()))?;
        let metadata = std::fs::metadata(&path).map_err(|e| {
            let mut failure = error(
                if e.kind() == io::ErrorKind::NotFound {
                    "upload_source_missing"
                } else {
                    "invalid_value"
                },
                "upload source is unavailable",
            );
            failure.details = json!({"path":path});
            failure
        })?;
        if !metadata.is_file() && !metadata.is_dir() {
            return Err(error(
                "invalid_value",
                "upload source must be a regular file or directory",
            ));
        }
        upload_size(&path, true, &mut total, &mut entries)?;
        names.push(upload_name(&path, metadata.is_dir(), &names)?);
        sources.push(path);
    }
    if sources.is_empty() {
        return Err(error("bad_args", "upload requires at least one source"));
    }
    if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
        return Ok(json!({"host":host,"dir":null,"paths":[],"bytes":total,"names":names}));
    }
    if host == config.host {
        return Ok(json!({"host":host,"dir":null,"paths":sources}));
    }
    Err(ErrorRecord::not_implemented(
        "authenticated binary upload stream",
    ))
}

fn upload_name(path: &Path, directory: bool, names: &[String]) -> Result<String, ErrorRecord> {
    let base = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("upload");
    if base.contains(['\\', '\0', '\n']) {
        return Err(error("invalid_value", "upload name is invalid"));
    }
    let stem = if directory {
        base
    } else {
        Path::new(base)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or(base)
    };
    let suffix = if directory {
        String::new()
    } else {
        Path::new(base)
            .extension()
            .and_then(|name| name.to_str())
            .map(|extension| format!(".{extension}"))
            .unwrap_or_default()
    };
    let mut name = base.to_owned();
    let mut count = 2;
    while names.contains(&name) {
        name = format!("{stem} ({count}){suffix}");
        count += 1;
    }
    Ok(name)
}

fn upload_size(
    path: &Path,
    top: bool,
    total: &mut u64,
    entries: &mut usize,
) -> Result<(), ErrorRecord> {
    const LIMIT: u64 = 512 * 1024 * 1024;
    *entries += 1;
    if *entries > 100000 || path.components().count() > 256 {
        return Err(error("invalid_value", "upload contains too many entries"));
    }
    let metadata = if top {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    }
    .map_err(|e| error("invalid_value", e.to_string()))?;
    if metadata.is_file() {
        *total = total
            .checked_add(metadata.len())
            .ok_or_else(|| error("upload_too_large", "upload size overflow"))?;
        if *total > LIMIT {
            let mut failure = error("upload_too_large", "upload exceeds 512 MiB");
            failure.details = json!({"bytes":total,"limit":LIMIT});
            return Err(failure);
        }
    } else if metadata.is_dir() {
        for entry in std::fs::read_dir(path).map_err(|e| error("invalid_value", e.to_string()))? {
            upload_size(
                &entry
                    .map_err(|e| error("invalid_value", e.to_string()))?
                    .path(),
                false,
                total,
                entries,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod upload_tests {
    use super::*;
    #[test]
    fn duplicate_names_keep_the_suffix_and_directory_name() -> Result<(), Box<dyn std::error::Error>>
    {
        let names = vec!["sample.txt".into(), "sample (2).txt".into()];
        assert_eq!(
            upload_name(Path::new("/fixture/sample.txt"), false, &names)
                .map_err(|e| io::Error::other(e.message))?,
            "sample (3).txt"
        );
        assert_eq!(
            upload_name(Path::new("/fixture/sample.txt"), true, &names)
                .map_err(|e| io::Error::other(e.message))?,
            "sample.txt (2)"
        );
        Ok(())
    }
}

async fn replay(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    key: Option<&airship_protocol::ipc::RequestKey>,
) -> Result<Option<(Value, Option<Receipt>)>, ErrorRecord> {
    let key = key.ok_or_else(|| error("idempotency_conflict", "request key is required"))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(failure)?
        .at_policy(super::framework::policy(service).await?);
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

fn handoff_stamp(path: &Path) -> Option<(u64, u64, u64, i64, i64)> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    ))
}
