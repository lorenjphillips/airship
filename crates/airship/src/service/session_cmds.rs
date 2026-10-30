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
        value["refresh"]["phase"] = json!(phase);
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
                        .release_tags(pane, &original.name, &original.launch_id)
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
    Ok(json!({"actions":actions}))
}
