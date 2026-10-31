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
        Reply::State(state) => Ok(*state),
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
    if state.in_place {
        value["caps"]["refresh"] = json!(false);
        value["caps"]["restart"] = json!(false);
        value["caps_reason"] = json!("adopted in place: reparent to enable");
    }
    let extras = framework_status(service, unit).await?;
    value["framework"] = extras["units"][&unit.name].clone();
    Ok(())
}

pub(super) async fn dispatch(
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
        CommandId::Adopt
            | CommandId::Rename
            | CommandId::Auto
            | CommandId::Release
            | CommandId::HistoryForget
            | CommandId::InternalRehydrate
            | CommandId::Refresh
    ) && invocation.options.get("dry_run") != Some(&Value::Bool(true))
        && let Some(replayed) = replay(service, caller, invocation, key.as_ref()).await?
    {
        return Ok(replayed);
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
        CommandId::Adopt => return admit_adoption(service, caller, invocation, key).await,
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
                    if state(service, &original.id).await?.in_place {
                        server(service, &original)
                            .await?
                            .rename_adoption(&original.name, &original.launch_id, &renamed.name)
                            .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                    } else {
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
                    }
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
                server(service, &original)
                    .await?
                    .on_blocking_pool({
                        let original = original.clone();
                        move |server| server.release_adoption(&original.name, &original.launch_id)
                    })
                    .await
                    .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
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

async fn admit_adoption(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
        return adopt(service, caller, invocation, key).await;
    }
    let key = key.ok_or_else(|| error("idempotency_conflict", "request key required"))?;
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|e| error(e.code(), e.to_string()))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(super::framework::policy(service).await?);
    let reply = session_ops::request(
        &service.writer,
        Request::Mutate(Box::new(Mutation {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random.clone(),
                issued_at: key.issued_at,
            },
            command: "adopt".into(),
            payload: serde_json::to_value(invocation)
                .map_err(|e| error("internal", e.to_string()))?,
            unit: None,
            revision: 0,
            action: Action::Work(json!({"adopt":invocation,"key":key.random})),
            dry_run: false,
        })),
    )
    .await
    .map_err(failure)?;
    match reply {
        Reply::Intent(operation) => {
            let mut receipt = units::receipt(service, operation.clone()).await?;
            receipt.job = Some(operation);
            Ok((Value::Null, Some(receipt)))
        }
        Reply::Complete { operation, result } => {
            Ok((result, Some(units::receipt(service, operation).await?)))
        }
        _ => Err(error("internal", "adoption admission unavailable")),
    }
}

async fn adopt(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    use airship_engine::host::tmux::Socket;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let role = text(invocation, "role");
    let role = if role.is_empty() { "agent" } else { role };
    let reparent = flag(invocation, "reparent");
    if role == "orchestrator" && !reparent {
        return Err(error(
            "role_requires_reparent",
            "this role requires --reparent",
        ));
    }
    let target = text(invocation, "pane")
        .strip_prefix(&format!("{}:", service.host))
        .unwrap_or(text(invocation, "pane"));
    let (socket, pane) = target
        .rsplit_once(':')
        .ok_or_else(|| error("invalid_value", "adoption requires server:%pane"))?;
    let socket = if socket.starts_with('/') {
        Socket::Path(socket.into())
    } else {
        Socket::Name(socket.into())
    };
    for existing in units::snapshot(service)
        .await?
        .units
        .into_iter()
        .filter(|unit| unit.closed.is_none() && unit.pane.as_deref() == Some(pane))
    {
        if state(service, &existing.id)
            .await?
            .adoption
            .as_ref()
            .is_some_and(|adoption| adoption.socket == socket)
        {
            if !reparent {
                return Err(error("already_exists", "pane is already adopted"));
            }
            return reparent_existing(service, caller, invocation, key, existing).await;
        }
    }
    let foreign = context
        .launcher
        .server
        .read()
        .at_socket(socket.clone())
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    let adapters = context.read_adapters.clone();
    let environment = ["HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let runtime_home = invocation
        .arguments
        .get("runtime_home")
        .and_then(Value::as_str)
        .map(std::path::PathBuf::from);
    let pane_name = pane.to_owned();
    let discovered = tokio::task::spawn_blocking(move || {
        let mut found = Vec::new();
        for adapter in adapters.values() {
            if let Some(discovered) = adapter
                .discover_adoption(&foreign, &pane_name, &environment, runtime_home.as_deref())
                .map_err(|failure| error(&failure.code, failure.message))?
            {
                found.push(discovered);
            }
        }
        if found.len() != 1 {
            return Err(error(
                "not_adoptable",
                "exact pane runtime and session are unavailable; use --runtime-home PATH for a private runtime home or send a first prompt, then retry",
            ));
        }
        found
            .pop()
            .ok_or_else(|| error("not_adoptable", "runtime unavailable"))
    })
    .await
    .map_err(|_| error("internal", "adoption discovery failed"))??;
    let source_warnings = if reparent {
        context
            .launcher
            .server
            .read()
            .at_socket(socket.clone())
            .map_err(|e| error("not_adoptable", e.to_string()))?
            .adoption_warnings(&discovered.adoption)
            .map_err(|e| error("not_adoptable", e.to_string()))?
    } else {
        Vec::new()
    };
    let mut name = text(invocation, "as_").to_owned();
    if name.is_empty() {
        name = format!("adopted-{}", discovered.adoption.runtime.pid);
    }
    if !engine_units::valid_name(&name) {
        return Err(error("invalid_value", "invalid adopted unit name"));
    }
    let mut start = Invocation {command:CommandId::Start,arguments:json!({"name":name,"runtime":discovered.runtime,"role":role,"cwd":discovered.cwd,"resume":discovered.session}).as_object().cloned().ok_or_else(||error("internal","adoption invocation unavailable"))?,options:invocation.options.clone()};
    start.arguments.insert("idle".into(), json!(true));
    let mut spec = units::adoption_spec(service, caller, &start).await?;
    spec.model = discovered.observed["model"].as_str().map(String::from);
    spec.effort = discovered.observed["effort"].as_str().map(String::from);
    spec.launch.model = spec.model.clone();
    spec.launch.effort = spec.effort.clone();
    spec.launch.unit = name.clone();
    spec.launch.session_id = Some(discovered.session.clone());
    spec.launch.resume_id = Some(discovered.session.clone());
    spec.launch.env.extend(discovered.environment.clone());
    spec.launch.env.insert("AIRSHIP_UNIT".into(), name.clone());
    spec.launch.prompt = None;
    let replacement = spec.clone();
    spec.socket = match &socket {
        Socket::Name(name) => name.clone(),
        Socket::Path(path) => path.display().to_string(),
    };
    spec.permissions = discovered.observed["permission"]
        .as_str()
        .unwrap_or("ask")
        .into();
    spec.launch.permission = spec.permissions.clone();
    spec.capabilities.remove("refresh");
    spec.capabilities.remove("restart");
    if reparent && !flag(invocation, "force") {
        let timeout = invocation
            .arguments
            .get("wait")
            .and_then(|value| {
                value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
            })
            .unwrap_or(0)
            .min(14400);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
        loop {
            let adapter = context
                .read_adapters
                .get(&discovered.runtime)
                .copied()
                .ok_or_else(|| error("not_adoptable", "runtime adapter unavailable"))?;
            let adopted = context
                .launcher
                .server
                .for_adoption(discovered.adoption.clone())
                .map_err(|failure| error("not_adoptable", failure.to_string()))?;
            let saved = discovered.adoption.clone();
            let frame = adopted
                .on_blocking_pool(move |server| {
                    let rows = server.read().panes()?;
                    let row = rows
                        .iter()
                        .find(|row| row.id == saved.pane)
                        .ok_or(airship_engine::host::tmux::Error::IdentityChanged)?;
                    saved.verify(row)?;
                    server.read().capture(&saved.pane, 120, false)
                })
                .await
                .map_err(|failure| error("not_adoptable", failure.to_string()))?;
            let mut observed = airship_engine::runtimes::Observation {
                activity: "unknown".into(),
                reason: String::new(),
                since: None,
                blocked: None,
                draft: String::new(),
                turn_active: None,
                session_id: Some(discovered.session.clone()),
                transcript: Some(discovered.transcript.clone()),
                ctx_tokens: None,
                last_message: String::new(),
                model_seen: None,
            };
            adapter.delivery_screen(&frame, &mut observed, now() as i64);
            if observed.activity == "idle"
                && observed.blocked.is_none()
                && observed.draft.is_empty()
                && observed.turn_active != Some(true)
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(error("busy", "pane is busy; use --wait or --force"));
            }
            tokio::time::sleep(
                Duration::from_secs(10)
                    .min(deadline.saturating_duration_since(tokio::time::Instant::now())),
            )
            .await;
        }
    }
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let key = key.ok_or_else(|| error("idempotency_conflict", "request key required"))?;
    let raw = units::raw_config(&service.home)?;
    let host = &raw["hosts"][&service.host];
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(super::framework::policy(service).await?);
    let _guard = context.gate.lock().await;
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let launch = engine_units::new_launch_id().map_err(storage_error)?;
    spec.launch.session_id = None;
    let reply = engine_units::request(
        &service.writer,
        engine_units::Request::Begin(Box::new(engine_units::Begin {
            authorization: authorization.clone(),
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random.clone(),
                issued_at: key.issued_at,
            },
            command: "adopt".into(),
            payload: serde_json::to_value(invocation)
                .map_err(|failure| error("internal", failure.to_string()))?,
            name: name.clone(),
            spec: Some(Box::new(spec)),
            launch_id: launch.clone(),
            slots: host["slots"].as_u64().unwrap_or(2),
            heavy_slots: host["heavy_slots"].as_u64().unwrap_or(1),
            dry_run,
        })),
    )
    .await
    .map_err(failure)?;
    let adopted = match reply {
        engine_units::Reply::Validated => {
            return Ok((
                json!({"dry_run":true,"unit":name,"session_id":discovered.session,"mode":if reparent{"reparent"}else{"in_place"}}),
                None,
            ));
        }
        engine_units::Reply::Complete {
            operation_id,
            result,
        } => return Ok((result, Some(units::receipt(service, operation_id).await?))),
        engine_units::Reply::Accepted {
            unit,
            replay: false,
            ..
        } => *unit,
        _ => {
            return Err(error(
                "operation_outcome_unknown",
                "adoption intent exists; inspect operation before retrying",
            ));
        }
    };
    session_ops::request(
        &service.writer,
        Request::Adopted {
            unit: adopted.id.clone(),
            launch: launch.clone(),
            adoption: discovered.adoption.clone(),
        },
    )
    .await
    .map_err(failure)?;
    let managed = context
        .launcher
        .server
        .for_adoption(discovered.adoption.clone())
        .map_err(|failure| error("not_adoptable", failure.to_string()))?;
    let saved = adopted.clone();
    let host_id = service.host.clone();
    managed
        .on_blocking_pool(move |server| server.adopt(&saved.name, &saved.launch_id, &host_id))
        .await
        .map_err(|failure| error("operation_outcome_unknown", failure.to_string()))?;
    let process = NativeProcessInspector
        .inspect(discovered.adoption.runtime.pid)
        .map_err(|failure| error("not_adoptable", failure.to_string()))?;
    let root = storage::LaunchRoot::from_managed(
        &identity::ManagedRoot {
            process: discovered.adoption.runtime.clone(),
            unit_id: adopted.id.clone(),
            launch_id: launch.clone(),
            restrictions: identity::Restrictions {
                capabilities: Some(adopted.spec.capabilities.clone()),
                ..Default::default()
            },
            known_descendants: Vec::new(),
        },
        process.gid,
        now(),
    );
    engine_units::request(
        &service.writer,
        engine_units::Request::Receipt {
            launch: launch.clone(),
            pane: pane.into(),
            root: root.clone(),
        },
    )
    .await
    .map_err(failure)?;
    let live = unit(service, &adopted.id).await?;
    engine_units::request(
        &service.writer,
        engine_units::Request::BindSession {
            unit: live.id.clone(),
            launch: launch.clone(),
            revision: live.revision,
            expected: None,
            session: discovered.session.clone(),
            runtime: discovered.runtime.clone(),
            pane: pane.into(),
            root,
            evidence: engine_units::SessionEvidence::Adopted {
                path: discovered.evidence.clone(),
                pane_pid: discovered.adoption.pane_root.pid,
                runtime_pid: discovered.adoption.runtime.pid,
            },
        },
    )
    .await
    .map_err(failure)?;
    let result = json!({"unit":name,"target":format!("{}:{name}",service.host),"session_id":discovered.session,"mode":"in_place","from":{"server":adopted.spec.socket,"pane_id":pane}});
    if !reparent {
        engine_units::request(
            &service.writer,
            engine_units::Request::Complete {
                unit: live.id.clone(),
                operation: adopted.operation_id.clone(),
                command: "adopt".into(),
                result: result.clone(),
            },
        )
        .await
        .map_err(failure)?;
        return Ok((
            result,
            Some(units::receipt(service, adopted.operation_id).await?),
        ));
    }
    let mut replacement = replacement;
    replacement.tags.insert(
        "adoption_force".into(),
        flag(invocation, "force").to_string(),
    );
    replacement.socket = match context.launcher.server.socket() {
        Socket::Name(name) => name.clone(),
        Socket::Path(path) => path.display().to_string(),
    };
    let restart = engine_units::request(
        &service.writer,
        engine_units::Request::Begin(Box::new(engine_units::Begin {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: session_key(&key.random, &live.id),
                issued_at: key.issued_at,
            },
            command: "restart".into(),
            payload: json!({"adoption":adopted.operation_id,"arguments":{"target":live.id}}),
            name: name.clone(),
            spec: Some(Box::new(replacement)),
            launch_id: engine_units::new_launch_id().map_err(failure)?,
            slots: host["slots"].as_u64().unwrap_or(2),
            heavy_slots: host["heavy_slots"].as_u64().unwrap_or(1),
            dry_run: false,
        })),
    )
    .await
    .map_err(failure)?;
    let engine_units::Reply::Accepted {
        unit: restarting, ..
    } = restart
    else {
        return Err(error(
            "operation_outcome_unknown",
            "replacement registration unavailable",
        ));
    };
    arm_unit_job(service, &restarting.operation_id).await?;
    units::execute_job(service, &restarting.operation_id).await?;
    let released = context
        .launcher
        .server
        .for_adoption(discovered.adoption)
        .map_err(|failure| error("internal", failure.to_string()))?;
    released
        .release_adoption(&adopted.name, &adopted.launch_id)
        .map_err(|failure| error("operation_outcome_unknown", failure.to_string()))?;
    let result = json!({"unit":name,"target":format!("{}:{name}",service.host),"session_id":discovered.session,"mode":"reparent","_warnings":source_warnings,"from":{"server":adopted.spec.socket,"pane_id":pane}});
    session_ops::request(
        &service.writer,
        Request::AdoptionComplete {
            operation: adopted.operation_id.clone(),
            replacement: restarting.operation_id.clone(),
            result: result.clone(),
        },
    )
    .await
    .map_err(failure)?;
    Ok((
        result,
        Some(units::receipt(service, adopted.operation_id).await?),
    ))
}

pub(super) async fn server(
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
    let Ok(_tick_guard) = service.tick_gate.try_lock() else {
        return Ok(json!({"host":service.host,"fast":fast,"skipped":true,"actions":[]}));
    };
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
        let unit_panes = if original.adoption.is_some() {
            server(service, &unit)
                .await?
                .read()
                .on_blocking_pool(|server| server.panes())
                .await
                .map_err(|e| error("not_running", e.to_string()))?
        } else {
            panes.clone()
        };
        let dead = unit.phase == "stopped"
            || !unit_panes.iter().any(|pane| {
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
                    state: Box::new(next.clone()),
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
    if !fast {
        framework_pass(service, dry_run, &mut actions).await?;
    }
    if !dry_run && !fast {
        retire_aliases(service).await?;
        upload_retention(service).await?;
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
    if !dry_run {
        watched_notifications(service).await?;
        notification_channels(service).await?;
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
    load_framework(service, unit.spec.framework.split('@').next())
}

fn load_framework(
    service: &Service,
    name: Option<&str>,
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
    let name = name.unwrap_or(&context.framework);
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
            && refresh_busy(service, unit, &framework).await?
        {
            return Ok(());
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
    if let Some(invocation) = plan.get("adopt") {
        let invocation: Invocation = serde_json::from_value(invocation.clone())
            .map_err(|e| error("internal", e.to_string()))?;
        let mut caller = service_caller(service)?;
        let key = airship_protocol::ipc::RequestKey {
            random: session_key(
                plan["key"]
                    .as_str()
                    .ok_or_else(|| error("internal", "adoption request key unavailable"))?,
                "adopt",
            ),
            issued_at: now(),
        };
        let result = adopt(service, &mut caller, &invocation, Some(key)).await;
        match result {
            Ok((result, _)) => {
                session_ops::request(
                    &service.writer,
                    Request::WorkResult {
                        operation: operation.into(),
                        result: result.clone(),
                    },
                )
                .await
                .map_err(failure)?;
                return Ok(result);
            }
            Err(error) => {
                session_ops::request(
                    &service.writer,
                    Request::WorkFailure {
                        operation: operation.into(),
                        error: serde_json::to_value(&error)
                            .map_err(|e| super::error("internal", e.to_string()))?,
                    },
                )
                .await
                .map_err(failure)?;
                return Err(error);
            }
        }
    }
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
    home: &Path,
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
    let mut archive = upload::archive(&sources, &names)?;
    let content = upload::content(&mut archive)?;
    crate::client::runtime()?.block_on(crate::client::upload(
        home,
        host,
        content,
        &mut archive,
        false,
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

pub(crate) mod upload {
    use super::*;
    use airship_protocol::ipc::bulk::{self, Content};
    use std::{
        fs::{self, File, OpenOptions},
        io::{Read, Seek, Write},
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };

    static DESTINATIONS: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    pub struct Lease(String);
    impl Lease {
        pub fn new(destination: &str) -> Result<Self, ErrorRecord> {
            let mut destinations = DESTINATIONS
                .lock()
                .map_err(|_| error("store_busy", "upload admission unavailable"))?;
            if destinations.len() >= 2 || destinations.contains(destination) {
                return Err(error("store_busy", "upload transfer budget exhausted"));
            }
            destinations.insert(destination.into());
            Ok(Self(destination.into()))
        }
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            if let Ok(mut destinations) = DESTINATIONS.lock() {
                destinations.remove(&self.0);
            }
        }
    }

    pub fn spool() -> io::Result<File> {
        let path = std::env::temp_dir().join(format!(
            "airship-upload-{}",
            engine_units::new_launch_id().map_err(io::Error::other)?
        ));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        fs::remove_file(path)?;
        Ok(file)
    }

    fn invalid(message: impl ToString) -> ErrorRecord {
        error("invalid_value", message.to_string())
    }
    pub fn content(file: &mut File) -> Result<Content, ErrorRecord> {
        file.rewind().map_err(invalid)?;
        let content = Content::read(file, bulk::BINARY_LIMIT).map_err(|failure| {
            let mut record = error(
                if matches!(failure, bulk::Error::TooLarge) {
                    "upload_too_large"
                } else {
                    "invalid_value"
                },
                failure.to_string(),
            );
            record.details = json!({"limit":bulk::BINARY_LIMIT});
            record
        })?;
        file.rewind().map_err(invalid)?;
        Ok(content)
    }

    fn octal(field: &mut [u8], value: u64) -> io::Result<()> {
        let text = format!("{value:0width$o}", width = field.len() - 1);
        if text.len() >= field.len() {
            return Err(io::Error::other("tar number exceeds field"));
        }
        field.fill(0);
        field[..text.len()].copy_from_slice(text.as_bytes());
        Ok(())
    }
    fn header(name: &str, size: u64, directory: bool) -> io::Result<[u8; 512]> {
        let mut block = [0; 512];
        if name.len() <= 100 {
            block[..name.len()].copy_from_slice(name.as_bytes());
        } else {
            let (prefix, leaf) = name
                .rsplit_once('/')
                .ok_or_else(|| io::Error::other("tar path exceeds field"))?;
            if prefix.len() > 155 || leaf.len() > 100 {
                return Err(io::Error::other("tar path exceeds field"));
            }
            block[..leaf.len()].copy_from_slice(leaf.as_bytes());
            block[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
        }
        octal(&mut block[100..108], if directory { 0o700 } else { 0o600 })?;
        octal(&mut block[124..136], size)?;
        block[148..156].fill(b' ');
        block[156] = if directory { b'5' } else { b'0' };
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        let checksum: u64 = block.iter().map(|b| u64::from(*b)).sum();
        octal(&mut block[148..155], checksum)?;
        block[155] = b' ';
        Ok(block)
    }

    fn checksum(block: &mut [u8; 512]) -> io::Result<()> {
        block[148..156].fill(b' ');
        let sum = block.iter().map(|b| u64::from(*b)).sum();
        octal(&mut block[148..155], sum)?;
        block[155] = b' ';
        Ok(())
    }
    fn pax_record(key: &str, value: &str) -> String {
        let suffix = format!(" {key}={value}\n");
        let mut length = suffix.len() + 1;
        loop {
            let next = suffix.len() + length.to_string().len();
            if next == length {
                return format!("{length}{suffix}");
            }
            length = next;
        }
    }
    fn pax(bytes: &[u8]) -> io::Result<(Option<String>, Option<u64>)> {
        let mut rest = bytes;
        let mut path = None;
        let mut size = None;
        let mut keys = std::collections::BTreeSet::new();
        while !rest.is_empty() {
            let space = rest
                .iter()
                .position(|b| *b == b' ')
                .ok_or_else(|| io::Error::other("invalid pax length"))?;
            let length: usize = std::str::from_utf8(&rest[..space])
                .map_err(io::Error::other)?
                .parse()
                .map_err(io::Error::other)?;
            if length <= space + 2 || length > rest.len() || rest[length - 1] != b'\n' {
                return Err(io::Error::other("invalid pax record"));
            }
            let record =
                std::str::from_utf8(&rest[space + 1..length - 1]).map_err(io::Error::other)?;
            let (key, value) = record
                .split_once('=')
                .ok_or_else(|| io::Error::other("invalid pax value"))?;
            if !keys.insert(key.to_owned()) {
                return Err(io::Error::other("duplicate pax key"));
            }
            match key {
                "path" => {
                    relative(value)?;
                    path = Some(value.to_owned());
                }
                "size" => {
                    if !value.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(io::Error::other("invalid pax size"));
                    }
                    size = Some(value.parse().map_err(io::Error::other)?);
                }
                "mtime" | "atime" | "ctime" | "uid" | "gid" | "uname" | "gname" | "charset" => {}
                _ => return Err(io::Error::other("unsupported pax key")),
            }
            rest = &rest[length..];
        }
        Ok((path, size))
    }

    fn pack_entry(
        file: &mut File,
        source: &Path,
        name: &str,
        top: bool,
        count: &mut usize,
    ) -> io::Result<()> {
        *count += 1;
        if *count > 100_000 || source.components().count() > 256 {
            return Err(io::Error::other("upload has too many entries"));
        }
        let meta = if top {
            fs::metadata(source)?
        } else {
            fs::symlink_metadata(source)?
        };
        if !meta.is_file() && !meta.is_dir() {
            return Ok(());
        }
        let size = if meta.is_file() { meta.len() } else { 0 };
        let padded = size
            .checked_add(511)
            .ok_or_else(|| io::Error::other("upload size overflow"))?
            / 512
            * 512;
        if file.stream_position()?.saturating_add(512 + padded + 1024) > bulk::BINARY_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "upload tar exceeds 512 MiB",
            ));
        }
        let block = match header(name, size, meta.is_dir()) {
            Ok(block) => block,
            Err(_) => {
                let body = pax_record("path", name);
                let padded = body.len().div_ceil(512) * 512;
                if file
                    .stream_position()?
                    .saturating_add(1024 + padded as u64 + size.div_ceil(512) * 512 + 1024)
                    > bulk::BINARY_LIMIT
                {
                    return Err(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        "upload tar exceeds 512 MiB",
                    ));
                }
                let mut extension = header("PaxHeaders/content", body.len() as u64, false)?;
                extension[156] = b'x';
                checksum(&mut extension)?;
                file.write_all(&extension)?;
                file.write_all(body.as_bytes())?;
                file.write_all(&vec![0; padded - body.len()])?;
                header("content", size, meta.is_dir())?
            }
        };
        file.write_all(&block)?;
        if meta.is_dir() {
            let mut entries = fs::read_dir(source)?.collect::<io::Result<Vec<_>>>()?;
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let leaf = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| io::Error::other("upload name is not UTF-8"))?;
                if leaf.contains(['\\', '\n']) {
                    return Err(io::Error::other("upload name is invalid"));
                }
                pack_entry(file, &entry.path(), &format!("{name}/{leaf}"), false, count)?;
            }
        } else {
            let mut input = File::open(source)?;
            let same = |other: &fs::Metadata| {
                meta.dev() == other.dev()
                    && meta.ino() == other.ino()
                    && meta.len() == other.len()
                    && meta.mtime() == other.mtime()
                    && meta.mtime_nsec() == other.mtime_nsec()
                    && meta.ctime() == other.ctime()
                    && meta.ctime_nsec() == other.ctime_nsec()
            };
            if !same(&input.metadata()?) {
                return Err(io::Error::other("upload source changed"));
            }
            let copied = io::copy(&mut (&mut input).take(size), file)?;
            if copied != size || !same(&input.metadata()?) {
                return Err(io::Error::other("upload source changed"));
            }
            file.write_all(&vec![0; (padded - size) as usize])?;
        }
        Ok(())
    }

    pub fn archive(sources: &[PathBuf], names: &[String]) -> Result<File, ErrorRecord> {
        let mut file = spool().map_err(invalid)?;
        let mut count = 0;
        for (source, name) in sources.iter().zip(names) {
            pack_entry(&mut file, source, name, true, &mut count).map_err(|failure| {
                if failure.kind() == io::ErrorKind::FileTooLarge {
                    let mut record = error("upload_too_large", "upload tar exceeds 512 MiB");
                    record.details = json!({"limit":bulk::BINARY_LIMIT});
                    record
                } else {
                    invalid(failure)
                }
            })?;
        }
        file.write_all(&[0; 1024]).map_err(invalid)?;
        file.rewind().map_err(invalid)?;
        Ok(file)
    }

    fn number(bytes: &[u8]) -> io::Result<u64> {
        let text = std::str::from_utf8(bytes)
            .map_err(io::Error::other)?
            .trim_matches(['\0', ' ']);
        if text.is_empty() {
            return Ok(0);
        }
        if !text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
            return Err(io::Error::other("invalid tar number"));
        }
        u64::from_str_radix(text, 8).map_err(io::Error::other)
    }
    fn name(bytes: &[u8]) -> io::Result<&str> {
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        std::str::from_utf8(&bytes[..end]).map_err(io::Error::other)
    }
    fn relative(value: &str) -> io::Result<PathBuf> {
        if value.is_empty() || value.contains(['\\', '\0', '\n']) || Path::new(value).is_absolute()
        {
            return Err(io::Error::other("invalid upload path"));
        }
        let mut path = PathBuf::new();
        for component in Path::new(value).components() {
            match component {
                std::path::Component::Normal(part) => path.push(part),
                std::path::Component::CurDir => {}
                _ => return Err(io::Error::other("upload path escapes destination")),
            }
        }
        if path.as_os_str().is_empty() || path.components().count() > 256 {
            return Err(io::Error::other("invalid upload path"));
        }
        Ok(path)
    }

    pub fn unpack(file: &mut File, destination: Option<&Path>) -> io::Result<Vec<String>> {
        file.rewind()?;
        let mut names = Vec::new();
        let mut entries = 0usize;
        let mut total = 0u64;
        let mut seen = std::collections::BTreeSet::new();
        let mut kinds = std::collections::BTreeMap::<PathBuf, bool>::new();
        let mut extended = None;
        loop {
            let mut block = [0; 512];
            file.read_exact(&mut block)?;
            if block == [0; 512] {
                if extended.is_some() {
                    return Err(io::Error::other("orphan tar metadata"));
                }
                file.read_exact(&mut block)?;
                if block != [0; 512] {
                    return Err(io::Error::other("invalid tar terminator"));
                }
                let mut tail = [0; 8192];
                loop {
                    let count = file.read(&mut tail)?;
                    if count == 0 {
                        break;
                    }
                    if tail[..count].iter().any(|b| *b != 0) {
                        return Err(io::Error::other("data follows tar terminator"));
                    }
                }
                return Ok(names);
            }
            entries += 1;
            if entries > 100_000 {
                return Err(io::Error::other("too many tar entries"));
            }
            let expected = number(&block[148..156])?;
            let checksum: u64 = block
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    if (148..156).contains(&i) {
                        32
                    } else {
                        u64::from(*b)
                    }
                })
                .sum();
            if checksum != expected || !matches!(block[156], 0 | b'0' | b'5' | b'x' | b'L') {
                return Err(io::Error::other(
                    "invalid tar checksum or unsupported entry",
                ));
            }
            if matches!(block[156], b'x' | b'L') {
                if extended.is_some() {
                    return Err(io::Error::other("repeated tar metadata"));
                }
                let size = number(&block[124..136])?;
                if size == 0 || size > 64 * 1024 {
                    return Err(io::Error::other("oversized tar metadata"));
                }
                let mut bytes = vec![0; size as usize];
                file.read_exact(&mut bytes)?;
                let mut padding = vec![0; ((512 - size % 512) % 512) as usize];
                file.read_exact(&mut padding)?;
                extended = Some(if block[156] == b'x' {
                    pax(&bytes)?
                } else {
                    let path = name(&bytes)?.to_owned();
                    relative(&path)?;
                    (Some(path), None)
                });
                continue;
            }
            let (extended_path, extended_size) = extended.take().unwrap_or_default();
            let leaf = name(&block[..100])?;
            let prefix = if &block[257..262] == b"ustar" {
                name(&block[345..500])?
            } else {
                ""
            };
            let value = if prefix.is_empty() {
                leaf.to_owned()
            } else {
                format!("{prefix}/{leaf}")
            };
            let value = extended_path.unwrap_or(value);
            let path = relative(&value)?;
            if !seen.insert(path.clone()) {
                return Err(io::Error::other("duplicate upload entry"));
            }
            let directory = block[156] == b'5';
            if kinds.get(&path).is_some_and(|kind| !*kind || !directory) {
                return Err(io::Error::other("conflicting upload entry"));
            }
            kinds.insert(path.clone(), directory);
            for ancestor in path
                .ancestors()
                .skip(1)
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                if kinds.get(ancestor) == Some(&false) {
                    return Err(io::Error::other("upload parent is a file"));
                }
                kinds.insert(ancestor.to_owned(), true);
            }
            let top = path
                .components()
                .next()
                .ok_or_else(|| io::Error::other("empty tar path"))?
                .as_os_str()
                .to_str()
                .ok_or_else(|| io::Error::other("invalid tar name"))?
                .to_owned();
            if !names.contains(&top) {
                names.push(top);
            }
            let size = extended_size.unwrap_or(number(&block[124..136])?);
            total = total
                .checked_add(size)
                .ok_or_else(|| io::Error::other("upload size overflow"))?;
            if total > bulk::BINARY_LIMIT || block[156] == b'5' && size != 0 {
                return Err(io::Error::other("invalid tar size"));
            }
            if let Some(directory) = destination {
                let output = directory.join(&path);
                if block[156] == b'5' {
                    directories(directory, &path)?;
                } else {
                    if let Some(parent) = path.parent() {
                        directories(directory, parent)?;
                    }
                    let mut output = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(output)?;
                    if io::copy(&mut (&mut *file).take(size), &mut output)? != size {
                        return Err(io::Error::other("truncated upload"));
                    }
                    output.sync_all()?;
                }
            } else if block[156] != b'5'
                && io::copy(&mut (&mut *file).take(size), &mut io::sink())? != size
            {
                return Err(io::Error::other("truncated upload"));
            }
            let padding = (512 - size % 512) % 512;
            let mut pad = vec![0; padding as usize];
            file.read_exact(&mut pad)?;
        }
    }
    fn directories(root: &Path, path: &Path) -> io::Result<()> {
        let mut cursor = root.to_owned();
        for component in path.components() {
            cursor.push(component);
            match fs::symlink_metadata(&cursor) {
                Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
                Ok(_) => return Err(io::Error::other("upload parent is not a directory")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::DirBuilder::new().mode(0o700).create(&cursor)?
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn owned_name(name: &str) -> bool {
        let bytes = name.as_bytes();
        bytes.len() == 23
            && bytes[8] == b'T'
            && bytes[15] == b'Z'
            && bytes[16] == b'-'
            && bytes[..8]
                .iter()
                .chain(bytes[9..15].iter())
                .all(u8::is_ascii_digit)
            && bytes[17..]
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    }

    fn stamp(seconds: u64) -> String {
        let days = (seconds / 86400) as i64 + 719468;
        let era = days / 146097;
        let doe = days - era * 146097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let mut year = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = mp + if mp < 10 { 3 } else { -9 };
        year += i64::from(month <= 2);
        format!(
            "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
            seconds / 3600 % 24,
            seconds / 60 % 60,
            seconds % 60
        )
    }
    pub(in crate::service) async fn admit(
        service: &Service,
        caller: &mut VerifiedCaller,
    ) -> Result<(), ErrorRecord> {
        if caller.restrictions().read_only
            || matches!(
                caller.principal(),
                Principal::Helper { .. } | Principal::MoveJob { .. }
            )
        {
            return Err(error("operator_only", "caller cannot upload files"));
        }
        if service
            .maintenance
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(error("busy", "maintenance stopped upload admission"));
        }
        if matches!(
            caller.verification_evidence(),
            identity::VerificationEvidence::Delegated(_)
        ) {
            caller.admit_privileged_mutation(
                &NativeProcessInspector,
                &scope(&service.host, service.uid, &[]),
            )
        } else {
            caller.admit_with_helpers(
                &NativeProcessInspector,
                &scope(&service.host, service.uid, &service.current_roots().await?),
                &framework::roots(service).await?,
            )
        }
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
        Ok(())
    }

    pub(in crate::service) struct UploadRequest {
        pub key: airship_protocol::ipc::RequestKey,
        pub content: Content,
        pub dry_run: bool,
    }

    pub(in crate::service) async fn receive(
        service: &Service,
        caller: &mut VerifiedCaller,
        request: UploadRequest,
        mut file: File,
        sink: &mut ReplySink<'_>,
        id: String,
    ) -> io::Result<()> {
        let UploadRequest {
            key,
            content,
            dry_run,
        } = request;
        let mut accepted = None;
        let result = async {
            admit(service, caller).await?;
            let names = tokio::task::spawn_blocking(move || { let names = unpack(&mut file, None); (file, names) }).await.map_err(invalid)?;
            let (file, names) = names;
            let names = names.map_err(invalid)?;
            if dry_run { return Ok((json!({"host":service.host,"dir":null,"paths":[],"bytes":content.bytes,"names":names}), None)); }
            let root = service.home.join("uploads");
            let dir = root.join(format!("{}-{}", stamp(now()), &engine_units::new_launch_id().map_err(invalid)?[..6]));
            let policy = framework::policy(service).await?;
            let authorization = Authorization::for_caller(caller, false, None).map_err(failure)?.at_policy(policy);
            let reply = session_ops::request(&service.writer, Request::Mutate(Box::new(Mutation {
                authorization, generation: service.generation.clone(), key: RequestKey { random: key.random, issued_at: key.issued_at }, command: "_upload".into(), payload: json!({"content":content}), unit: None, revision: 0, action: Action::Work(json!({"upload":content,"directory":dir})), dry_run: false,
            }))).await.map_err(failure)?;
            let operation = match reply {
                Reply::Complete { operation, result } => return Ok((result, Some(operation))),
                Reply::Intent(operation) => operation,
                _ => return Err(error("internal", "unexpected upload intent")),
            };
            let receipt = units::receipt(service, operation.clone()).await?;
            accepted = Some(receipt.operation.clone());
            sink.send(Message::Accepted { id: id.clone(), operation_id: receipt.operation, cursor: receipt.cursor }).await.map_err(invalid)?;
            admit(service, caller).await?;
            session_ops::request(&service.writer, Request::Claim(operation.clone())).await.map_err(failure)?;
            let host = service.host.clone();
            let data = tokio::task::spawn_blocking(move || -> io::Result<Value> {
                match fs::symlink_metadata(&root) {
                    Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {},
                    Ok(_) => return Err(io::Error::other("upload root is not a directory")),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => fs::DirBuilder::new().mode(0o700).create(&root)?,
                    Err(e) => return Err(e),
                }
                for entry in fs::read_dir(&root)? {
                    let entry = entry?;
                    let meta = entry.metadata()?;
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if owned_name(&name) && entry.file_type()?.is_dir() && !meta.file_type().is_symlink() && meta.modified()?.elapsed().is_ok_and(|age| age.as_secs() > 7 * 86400) { fs::remove_dir_all(entry.path())?; }
                }
                fs::DirBuilder::new().mode(0o700).create(&dir)?;
                let mut file = file;
                let outcome = unpack(&mut file, Some(&dir));
                match outcome {
                    Ok(names) => { File::open(&dir)?.sync_all()?; File::open(&root)?.sync_all()?; Ok(json!({"host":host,"dir":dir,"paths":names.iter().map(|name|dir.join(name)).collect::<Vec<_>>()})) },
                    Err(failure) => { fs::remove_dir_all(&dir)?; Err(failure) },
                }
            }).await.map_err(invalid)?.map_err(invalid)?;
            session_ops::request(&service.writer, Request::WorkResult { operation: operation.clone(), result: data.clone() }).await.map_err(failure)?;
            Ok((data, Some(operation)))
        }.await;
        let (envelope, operation_id) = match result {
            Ok((data, operation)) => (
                Envelope::success("_upload", &service.host, data),
                operation.and_then(|id| OperationId::try_from(id).ok()),
            ),
            Err(mut failure) => {
                if let Some(operation) = &accepted {
                    failure.details = json!({"operation_id":operation.as_str(),"inspect":format!("airship operation show {}", operation.as_str())});
                }
                (
                    Envelope::failure("_upload", &service.host, failure),
                    accepted,
                )
            }
        };
        sink.send(Message::Reply {
            id,
            exit: envelope.exit_code(),
            envelope,
            operation_id,
        })
        .await
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        struct Fixture(PathBuf);
        impl Fixture {
            fn new() -> io::Result<Self> {
                let root = std::env::temp_dir().join(format!(
                    "airship-upload-fixture-{}",
                    engine_units::new_launch_id().map_err(io::Error::other)?
                ));
                fs::DirBuilder::new().mode(0o700).create(&root)?;
                Ok(Self(root))
            }
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn archive_roundtrip_preserves_binary_names_and_independent_links()
        -> Result<(), Box<dyn std::error::Error>> {
            let fixture = Fixture::new()?;
            let source = fixture.0.join("source");
            fs::create_dir(&source)?;
            let bytes: Vec<u8> = (0..1024 * 1024).map(|i| (i % 256) as u8).collect();
            fs::write(source.join("drop test.bin"), &bytes)?;
            fs::hard_link(source.join("drop test.bin"), source.join("independent.bin"))?;
            std::os::unix::fs::symlink("drop test.bin", source.join("skipped"))?;
            let mut archive = archive(
                &[source.clone(), source.join("drop test.bin")],
                &["source".into(), "drop test.bin".into()],
            )
            .map_err(|e| io::Error::other(e.message))?;
            let descriptor = content(&mut archive).map_err(|e| io::Error::other(e.message))?;
            assert!(descriptor.bytes > 2 * 1024 * 1024);
            assert_eq!(unpack(&mut archive, None)?, vec!["source", "drop test.bin"]);
            let destination = fixture.0.join("destination");
            fs::create_dir(&destination)?;
            unpack(&mut archive, Some(&destination))?;
            assert_eq!(fs::read(destination.join("source/drop test.bin"))?, bytes);
            assert_eq!(fs::read(destination.join("source/independent.bin"))?, bytes);
            assert_eq!(fs::read(destination.join("drop test.bin"))?, bytes);
            assert!(!destination.join("source/skipped").exists());
            assert_ne!(
                fs::metadata(destination.join("source/drop test.bin"))?.ino(),
                fs::metadata(destination.join("source/independent.bin"))?.ino()
            );
            Ok(())
        }

        #[test]
        fn extraction_rejects_traversal_links_duplicates_and_truncation() -> io::Result<()> {
            for path in [
                "../outside",
                "/outside",
                "folder/../../outside",
                "folder\\outside",
            ] {
                let mut file = spool()?;
                file.write_all(&header(path, 0, false)?)?;
                file.write_all(&[0; 1024])?;
                assert!(unpack(&mut file, None).is_err());
            }
            let mut file = spool()?;
            file.write_all(&header("same", 0, false)?)?;
            file.write_all(&header("same", 0, false)?)?;
            file.write_all(&[0; 1024])?;
            assert!(unpack(&mut file, None).is_err());
            let mut file = spool()?;
            file.write_all(&header("short", 100, false)?)?;
            file.write_all(b"short")?;
            assert!(unpack(&mut file, None).is_err());
            let mut file = spool()?;
            let mut block = header("link", 0, false)?;
            block[156] = b'2';
            block[148..156].fill(b' ');
            let checksum: u64 = block.iter().map(|b| u64::from(*b)).sum();
            octal(&mut block[148..155], checksum)?;
            block[155] = b' ';
            file.write_all(&block)?;
            file.write_all(&[0; 1024])?;
            assert!(unpack(&mut file, None).is_err());
            Ok(())
        }

        #[test]
        fn pax_paths_roundtrip_and_metadata_cannot_escape() -> Result<(), Box<dyn std::error::Error>>
        {
            let fixture = Fixture::new()?;
            let leaf = "x".repeat(180);
            let source = fixture.0.join(&leaf);
            fs::write(&source, b"long name")?;
            let mut file = archive(&[source], std::slice::from_ref(&leaf))
                .map_err(|e| io::Error::other(e.message))?;
            assert_eq!(unpack(&mut file, None)?, vec![leaf]);
            assert!(pax(pax_record("path", "../outside").as_bytes()).is_err());
            assert!(pax(pax_record("linkpath", "outside").as_bytes()).is_err());
            assert!(pax(b"999 path=safe\n").is_err());
            Ok(())
        }

        #[test]
        fn timestamps_and_destination_admission_are_bounded() -> io::Result<()> {
            assert_eq!(stamp(0), "19700101T000000Z");
            assert!(owned_name("19700101T000000Z-abcdef"));
            assert!(!owned_name("arbitrary-folder-abcdef"));
            let first = Lease::new("fixture-a").map_err(|e| io::Error::other(e.message))?;
            assert!(Lease::new("fixture-a").is_err());
            let second = Lease::new("fixture-b").map_err(|e| io::Error::other(e.message))?;
            assert!(Lease::new("fixture-c").is_err());
            drop(first);
            drop(second);
            Ok(())
        }
    }
}

pub(super) async fn reparent_ready(
    service: &Service,
    unit: &engine_units::Unit,
) -> Result<(), ErrorRecord> {
    let server = server(service, unit).await?;
    let saved = unit.clone();
    let frame = server
        .on_blocking_pool(move |server| {
            let rows = server.read().panes()?;
            let row = rows
                .iter()
                .find(|row| Some(&row.id) == saved.pane.as_ref())
                .ok_or(airship_engine::host::tmux::Error::IdentityChanged)?;
            let state = row.id.clone();
            server.read().capture(&state, 120, false)
        })
        .await
        .map_err(|e| error("not_adoptable", e.to_string()))?;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let adapter = context
        .read_adapters
        .get(&unit.spec.runtime)
        .ok_or_else(|| error("not_adoptable", "runtime unavailable"))?;
    let mut observation = airship_engine::runtimes::Observation {
        activity: "unknown".into(),
        reason: String::new(),
        since: None,
        blocked: None,
        draft: String::new(),
        turn_active: None,
        session_id: unit.session_id.clone(),
        transcript: None,
        ctx_tokens: None,
        last_message: String::new(),
        model_seen: None,
    };
    adapter.delivery_screen(&frame, &mut observation, now() as i64);
    if observation.activity != "idle"
        || observation.blocked.is_some()
        || !observation.draft.is_empty()
        || observation.turn_active == Some(true)
    {
        return Err(error(
            "busy",
            "source pane became busy during replacement preparation",
        ));
    }
    Ok(())
}

pub(super) async fn notification_channels(service: &Service) -> Result<(), ErrorRecord> {
    use airship_engine::notifications::{self, Reply, Request};
    let raw = units::raw_config(&service.home)?;
    for _ in 0..16 {
        let Reply::Claimed(Some((event, seen))) =
            notifications::request(&service.writer, Request::Claim)
                .await
                .map_err(storage_error)?
        else {
            break;
        };
        let home = service.home.clone();
        let config = raw["notify"].clone();
        let seq = event["seq"]
            .as_u64()
            .ok_or_else(|| error("internal", "notification sequence unavailable"))?;
        let delivered = tokio::task::spawn_blocking(move || {
            notifications::channels::deliver(&home, &event, &config, seen, now())
        })
        .await
        .is_ok_and(|result| result.is_ok());
        notifications::request(&service.writer, Request::Finish { seq, delivered })
            .await
            .map_err(storage_error)?;
        if !delivered {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let logs = service.home.join("logs");
            if logs.is_dir()
                && let Ok(mut log) = std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .mode(0o600)
                    .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
                    .open(logs.join("airship.log"))
            {
                let _ = writeln!(
                    log,
                    "notification {seq}: channel delivery failed or is unknown"
                );
            }
        }
    }
    Ok(())
}

pub(super) async fn framework_hook(
    service: &Service,
    framework: &airship_engine::framework::Framework,
    pointer: &str,
    hook: &str,
    id: &str,
    input: Value,
    timeout: u64,
) -> Result<Value, ErrorRecord> {
    let Some(entry) = framework
        .entry_point(pointer)
        .map_err(|failure| error(&failure.code, failure.message))?
    else {
        return Ok(json!({}));
    };
    let context = super::framework::context(&service.home, &service.host, None)?;
    let writer = service.writer.clone();
    let cancelled = service.stop.subscribe();
    let label = framework.document["name"]
        .as_str()
        .unwrap_or("framework")
        .to_owned();
    let hook = hook.to_owned();
    let id = id.to_owned();
    let framework_identity = framework.identity.clone();
    let settings = framework.values.clone();
    tokio::task::spawn_blocking(move || {
        super::framework::dispatch(&writer,&context,super::framework::Hook {entry:&entry,hook:&hook,id:&id,job_id:format!("helper-{}",engine_units::new_launch_id().map_err(storage_error)?),request:json!({"api":1,"hook":hook,"id":id,"now":now(),"dry_run":false,"core":{"version":env!("CARGO_PKG_VERSION")},"framework":{"identity":framework_identity},"settings":settings,"input":input}),scope:identity::CallbackScope {framework_label:label,served:None},restrictions:identity::Restrictions {read_only:true,..Default::default()},timeout:Duration::from_secs(timeout.clamp(1,300)),cancelled}).map(super::framework::Outcome::value)
    }).await.map_err(|_|error("internal","framework tick worker failed"))?
}

async fn framework_due(
    service: &Service,
    framework: &airship_engine::framework::Framework,
    hook: &str,
    id: &str,
    interval: u64,
) -> Result<bool, ErrorRecord> {
    use airship_engine::framework::jobs::{self, Reply, Request};
    Ok(matches!(
        jobs::request(
            &service.writer,
            Request::Due {
                framework: framework.identity.clone(),
                hook: hook.into(),
                hook_id: id.into(),
                interval
            }
        )
        .await
        .map_err(storage_error)?,
        Reply::Due(true)
    ))
}

async fn framework_pass(
    service: &Service,
    dry_run: bool,
    actions: &mut Vec<Value>,
) -> Result<(), ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    let framework = match load_framework(service, None) {
        Ok(framework) => framework,
        Err(failure) => {
            actions.push(json!({"step":"framework","result":"skipped","error":failure}));
            return Ok(());
        }
    };
    let mut candidates = Vec::new();
    let mut last_sent = json!({});
    for unit in snapshot
        .units
        .iter()
        .filter(|unit| unit.closed.is_none() && unit.phase == "live")
    {
        let state = state(service, &unit.id).await?;
        if state.disabled
            || state.refresh.is_some()
            || engine_units::move_hooks::moving(&service.writer, &unit.id)
                .await
                .map_err(storage_error)?
        {
            continue;
        }
        last_sent[&unit.name] = json!(state.framework_sent_at);
        if let Ok((reason, _)) = delivery::gate(service, unit).await
            && reason.is_empty()
        {
            candidates.push(unit.clone());
        }
    }
    let mut sent = std::collections::BTreeSet::new();
    let mut time = "00:00".to_owned();
    if !dry_run {
        let home = service.home.clone();
        if let Ok(Ok(output)) = tokio::task::spawn_blocking(move || {
            session_ops::run_command(
                Path::new("/bin/date"),
                &["+%H:%M".into()],
                &home,
                Duration::from_secs(1),
            )
        })
        .await
            && output.status.success()
        {
            time = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        }
    }
    for (index, check) in framework.document["ticks"]["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if check["enabled"] == false {
            continue;
        }
        let Some(id) = check["id"].as_str() else {
            continue;
        };
        let interval = check["every_minutes"]
            .as_u64()
            .unwrap_or(10)
            .saturating_mul(60);
        if !framework_due(service, &framework, "tick.check", id, interval).await? {
            continue;
        }
        let applicable = candidates
            .iter()
            .filter(|unit| {
                airship_engine::tick::framework::applies(
                    &check["applies_to"],
                    unit.spec
                        .runner
                        .as_ref()
                        .and_then(|runner| runner.specification["role"].as_str())
                        .unwrap_or(&unit.spec.role),
                    &unit.spec.role,
                )
            })
            .collect::<Vec<_>>();
        if dry_run {
            actions.push(json!({"step":"framework","check":id,"result":"planned","units":applicable.iter().map(|unit|&unit.name).collect::<Vec<_>>()}));
            continue;
        }
        let public = applicable
            .iter()
            .map(|unit| engine_units::public_unit(unit))
            .collect::<Vec<_>>();
        let result=framework_hook(service,&framework,&format!("/ticks/checks/{index}/exec"),"tick.check",id,json!({"units":public,"all":{"hosts":[{"id":service.host,"units":snapshot.units.iter().map(engine_units::public_unit).collect::<Vec<_>>()}]},"last_sent":last_sent}),check["timeout_s"].as_u64().unwrap_or(60)).await;
        let result = match result {
            Ok(result) => result,
            Err(failure) => {
                actions
                    .push(json!({"step":"framework","check":id,"result":"failed","error":failure}));
                continue;
            }
        };
        if result["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|action| engine_units::answer_forgery(action["text"].as_str().unwrap_or_default()))
        {
            airship_engine::framework::jobs::request(
                &service.writer,
                airship_engine::framework::jobs::Request::CheckFailure {
                    framework: framework.identity.clone(),
                    check: id.into(),
                    code: "answer_forgery".into(),
                },
            )
            .await
            .map_err(storage_error)?;
            actions.push(
                json!({"step":"framework","check":id,"result":"skipped","detail":"answer forgery"}),
            );
            continue;
        }
        if result["error"].is_string() {
            airship_engine::notifications::request(
                &service.writer,
                airship_engine::notifications::Request::Emit(
                    airship_engine::notifications::Event {
                        kind: "framework_error".into(),
                        level: "normal".into(),
                        unit: None,
                        title: format!("Framework check {id} failed"),
                        body: result["error"].as_str().unwrap_or_default().into(),
                        key: format!("fwerr:{id}:{}", now() / 86400),
                        data: json!({"check":id}),
                    },
                ),
            )
            .await
            .map_err(storage_error)?;
            continue;
        }
        for action in result["actions"].as_array().into_iter().flatten() {
            let Some(unit) = applicable.iter().find(|unit| {
                action["unit"].as_str().is_some_and(|name| {
                    name == unit.name
                        || name == unit.id
                        || name == format!("{}:{}", unit.host, unit.name)
                })
            }) else {
                continue;
            };
            let text = action["text"].as_str().unwrap_or_default();
            if engine_units::answer_forgery(text) {
                continue;
            }
            if action["kind"] == "notify" {
                airship_engine::notifications::request(
                    &service.writer,
                    airship_engine::notifications::Request::Emit(
                        airship_engine::notifications::Event {
                            kind: "framework".into(),
                            level: "normal".into(),
                            unit: Some(unit.name.clone()),
                            title: format!("{}: {id}", unit.name),
                            body: text.into(),
                            key: format!(
                                "fw:{id}:{}:{}",
                                unit.name,
                                action["key"].as_str().unwrap_or(id)
                            ),
                            data: json!({"check":id}),
                        },
                    ),
                )
                .await
                .map_err(storage_error)?;
                continue;
            }
            if action["kind"].as_str().is_some_and(|kind| kind != "send") || sent.contains(&unit.id)
            {
                continue;
            }
            let Some(message) = airship_engine::tick::framework::message(text, &time, id) else {
                continue;
            };
            if !delivery::gate(service, unit)
                .await
                .is_ok_and(|(reason, _)| reason.is_empty())
            {
                continue;
            }
            if session_ops::request(
                &service.writer,
                Request::FrameworkMessage {
                    unit: unit.id.clone(),
                    launch: unit.launch_id.clone(),
                    min_gap: framework.document["ticks"]["min_gap_minutes"]
                        .as_u64()
                        .unwrap_or(20)
                        .saturating_mul(60),
                },
            )
            .await
            .is_err()
            {
                continue;
            }
            sent.insert(unit.id.clone());
            let mut caller = service_caller(service)?;
            let key = RequestKey::generate(now()).map_err(storage_error)?;
            match delivery::dispatch(service,&mut caller,&send_invocation(unit,&message,false),Some(airship_protocol::ipc::RequestKey {random:key.random,issued_at:key.issued_at})).await {
                Ok((_,Some(receipt))) => {if let Some(operation)=receipt.delivery {delivery::run_job(service,&operation).await?;}},
                Ok(_) => {},Err(failure)=>actions.push(json!({"unit":unit.name,"step":"framework","check":id,"result":"dropped","error":failure})),
            }
        }
    }
    if dry_run {
        if !framework.document["status"]["exec"].is_null() {
            actions.push(json!({"step":"status","result":"planned"}));
        }
    } else {
        collect_status(service).await?;
    }
    Ok(())
}

pub(super) async fn collect_status(service: &Service) -> Result<(), ErrorRecord> {
    let framework = load_framework(service, None)?;
    if framework.document["status"]["exec"].is_null() {
        return Ok(());
    }
    let ttl = framework.document["status"]["ttl_s"]
        .as_u64()
        .unwrap_or(120);
    if framework_due(service, &framework, "status.collect", "status", ttl).await? {
        let snapshot = units::snapshot(service).await?;
        let _=framework_hook(service,&framework,"/status/exec","status.collect","status",json!({"units":snapshot.units.iter().filter(|unit|unit.closed.is_none()).map(engine_units::public_unit).collect::<Vec<_>>()}),framework.document["status"]["timeout_s"].as_u64().unwrap_or(60)).await;
    }
    Ok(())
}

async fn retire_aliases(service: &Service) -> Result<(), ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    for unit in &snapshot.units {
        let saved = state(service, &unit.id).await?;
        for (alias, launch) in &saved.alias_launches {
            let Some(root) = snapshot
                .launches
                .iter()
                .find(|saved| saved.id == *launch)
                .and_then(|launch| launch.root.as_ref())
            else {
                continue;
            };
            let root = root.managed().map_err(storage_error)?.process;
            if NativeProcessInspector
                .inspect(root.pid)
                .is_ok_and(|current| current.identity == root)
            {
                continue;
            }
            if !engine_units::valid_name(alias) {
                return Err(error("internal", "invalid retained rename alias"));
            }
            let path = service.home.join("units").join(alias);
            let mut targets = saved
                .aliases
                .iter()
                .map(|name| service.home.join("units").join(name))
                .collect::<Vec<_>>();
            targets.push(service.home.join("units").join(&unit.name));
            let removed = tokio::task::spawn_blocking(move || -> io::Result<bool> {
                match std::fs::symlink_metadata(&path) {
                    Err(failure) if failure.kind() == io::ErrorKind::NotFound => Ok(true),
                    Ok(metadata)
                        if metadata.file_type().is_symlink()
                            && targets.contains(&std::fs::read_link(&path)?) =>
                    {
                        std::fs::remove_file(&path)?;
                        Ok(true)
                    }
                    Ok(_) => Ok(false),
                    Err(failure) => Err(failure),
                }
            })
            .await
            .map_err(|e| error("internal", e.to_string()))?
            .map_err(|e| error("internal", e.to_string()))?;
            if removed {
                session_ops::request(
                    &service.writer,
                    Request::RetireAlias {
                        unit: unit.id.clone(),
                        alias: alias.clone(),
                        launch: launch.clone(),
                    },
                )
                .await
                .map_err(failure)?;
            }
        }
    }
    Ok(())
}

async fn upload_retention(service: &Service) -> Result<(), ErrorRecord> {
    let root = service.home.join("uploads");
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        match std::fs::symlink_metadata(&root) {
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(()),
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => return Err(io::Error::other("upload retention root changed")),
            Err(failure) => return Err(failure),
        }
        for entry in std::fs::read_dir(&root)?.take(10000) {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let valid = name.len() == 23
                && name.as_bytes()[8] == b'T'
                && name.as_bytes()[15] == b'Z'
                && name.as_bytes()[16] == b'-'
                && name[..8]
                    .bytes()
                    .chain(name[9..15].bytes())
                    .all(|byte| byte.is_ascii_digit())
                && name[17..].bytes().all(|byte| byte.is_ascii_hexdigit());
            if !valid {
                continue;
            }
            let metadata = std::fs::symlink_metadata(entry.path())?;
            if metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && metadata
                    .modified()?
                    .elapsed()
                    .is_ok_and(|age| age.as_secs() > 604800)
            {
                std::fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| error("internal", e.to_string()))?
    .map_err(|e| error("internal", e.to_string()))
}

pub(super) async fn framework_status(
    service: &Service,
    unit: &engine_units::Unit,
) -> Result<Value, ErrorRecord> {
    match framework_for(service, unit) {
        Ok(framework) => framework_snapshot(service, &framework).await,
        Err(failure) => Ok(
            json!({"identity":unit.spec.framework,"errors":[failure],"warnings":[],"host":{},"units":{}}),
        ),
    }
}

pub(super) async fn framework_host_status(service: &Service) -> Result<Value, ErrorRecord> {
    match load_framework(service, None) {
        Ok(framework) => framework_snapshot(service, &framework).await,
        Err(failure) => {
            Ok(json!({"identity":null,"errors":[failure],"warnings":[],"host":{},"units":{}}))
        }
    }
}

async fn framework_snapshot(
    service: &Service,
    framework: &airship_engine::framework::Framework,
) -> Result<Value, ErrorRecord> {
    use airship_engine::framework::jobs::{self, Reply, Request};
    let cached = jobs::request(
        &service.writer,
        Request::Cached {
            framework: framework.identity.clone(),
            hook: "status.collect".into(),
            hook_id: "status".into(),
        },
    )
    .await
    .map_err(storage_error)?;
    let Reply::Cached {
        result,
        updated_at,
        failure,
        ..
    } = cached
    else {
        return Err(error("internal", "framework status cache unavailable"));
    };
    let mut errors = Vec::new();
    if let Some(failure) = failure {
        errors.push(json!({"hook":"status.collect","error":failure}));
    }
    for check in framework.document["ticks"]["checks"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(id) = check["id"].as_str() else {
            continue;
        };
        if let Reply::Cached {
            failure: Some(failure),
            ..
        } = jobs::request(
            &service.writer,
            Request::Cached {
                framework: framework.identity.clone(),
                hook: "tick.check".into(),
                hook_id: id.into(),
            },
        )
        .await
        .map_err(storage_error)?
        {
            errors.push(json!({"hook":"tick.check","check":id,"error":failure}));
        }
    }
    Ok(
        json!({"identity":framework.identity,"errors":errors,"warnings":framework.warnings,"stale_s":now().saturating_sub(updated_at),"host":result["host"],"units":result["units"]}),
    )
}

async fn reparent_existing(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    original: engine_units::Unit,
) -> DispatchResult {
    use airship_engine::host::tmux::Socket;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let saved = state(service, &original.id).await?;
    let adoption = saved
        .adoption
        .ok_or_else(|| error("not_adoptable", "unit is not adopted in place"))?;
    let source_warnings = context
        .launcher
        .server
        .read()
        .at_socket(adoption.socket.clone())
        .map_err(|e| error("not_adoptable", e.to_string()))?
        .adoption_warnings(&adoption)
        .map_err(|e| error("not_adoptable", e.to_string()))?;
    let session = original
        .session_id
        .clone()
        .ok_or_else(|| error("not_adoptable", "adopted session unavailable"))?;
    if !text(invocation, "as_").is_empty() && text(invocation, "as_") != original.name {
        return Err(error(
            "invalid_value",
            "rename the adopted unit before reparenting",
        ));
    }
    let start=Invocation {command:CommandId::Start,arguments:json!({"name":original.name,"role":text(invocation,"role"),"runtime":original.spec.runtime,"cwd":original.spec.cwd,"resume":session,"idle":true}).as_object().cloned().ok_or_else(||error("internal","replacement invocation unavailable"))?,options:invocation.options.clone()};
    let mut spec = units::adoption_spec(service, caller, &start).await?;
    spec.inputs = original.spec.inputs.clone();
    spec.model = original.spec.model.clone();
    spec.effort = original.spec.effort.clone();
    spec.launch.model = spec.model.clone();
    spec.launch.effort = spec.effort.clone();
    spec.launch.session_id = Some(session.clone());
    spec.launch.resume_id = Some(session.clone());
    spec.launch.unit = original.name.clone();
    spec.launch
        .env
        .insert("AIRSHIP_UNIT".into(), original.name.clone());
    spec.launch.prompt = None;
    spec.tags.insert(
        "adoption_force".into(),
        flag(invocation, "force").to_string(),
    );
    spec.socket = match context.launcher.server.socket() {
        Socket::Name(name) => name.clone(),
        Socket::Path(path) => path.display().to_string(),
    };
    let timeout = invocation
        .arguments
        .get("wait")
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
        .unwrap_or(0)
        .min(14400);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
    if !flag(invocation, "force") {
        loop {
            match reparent_ready(service, &original).await {
                Ok(()) => break,
                Err(failure)
                    if failure.code == "busy" && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(
                        Duration::from_secs(10)
                            .min(deadline.saturating_duration_since(tokio::time::Instant::now())),
                    )
                    .await
                }
                Err(failure) => return Err(failure),
            }
        }
    }
    let key = key.ok_or_else(|| error("idempotency_conflict", "request key required"))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(super::framework::policy(service).await?);
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let _guard = context.gate.lock().await;
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|e| error(e.code(), e.to_string()))?;
    let reply = session_ops::request(
        &service.writer,
        Request::Mutate(Box::new(Mutation {
            authorization: authorization.clone(),
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random.clone(),
                issued_at: key.issued_at,
            },
            command: "adopt".into(),
            payload: serde_json::to_value(invocation)
                .map_err(|e| error("internal", e.to_string()))?,
            unit: Some(original.id.clone()),
            revision: original.revision,
            action: Action::Work(json!({"reparent":original.id,"source":adoption})),
            dry_run,
        })),
    )
    .await
    .map_err(failure)?;
    let operation = match reply {
        Reply::Validated => {
            return Ok((
                json!({"dry_run":true,"mode":"reparent","unit":original.name,"session_id":session}),
                None,
            ));
        }
        Reply::Complete { operation, result } => {
            return Ok((result, Some(units::receipt(service, operation).await?)));
        }
        Reply::Intent(operation) => operation,
        _ => return Err(error("internal", "replacement intent unavailable")),
    };
    session_ops::request(&service.writer, Request::Claim(operation.clone()))
        .await
        .map_err(failure)?;
    let raw = units::raw_config(&service.home)?;
    let host = &raw["hosts"][&service.host];
    let reply = engine_units::request(
        &service.writer,
        engine_units::Request::Begin(Box::new(engine_units::Begin {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: session_key(&key.random, &original.id),
                issued_at: key.issued_at,
            },
            command: "restart".into(),
            payload: json!({"reparent":operation,"arguments":{"target":original.id}}),
            name: original.name.clone(),
            spec: Some(Box::new(spec)),
            launch_id: engine_units::new_launch_id().map_err(failure)?,
            slots: host["slots"].as_u64().unwrap_or(2),
            heavy_slots: host["heavy_slots"].as_u64().unwrap_or(1),
            dry_run: false,
        })),
    )
    .await
    .map_err(failure)?;
    let engine_units::Reply::Accepted {
        unit: restarting, ..
    } = reply
    else {
        return Err(error(
            "operation_outcome_unknown",
            "replacement registration unavailable",
        ));
    };
    arm_unit_job(service, &restarting.operation_id).await?;
    units::execute_job(service, &restarting.operation_id).await?;
    context
        .launcher
        .server
        .for_adoption(adoption.clone())
        .map_err(|e| error("internal", e.to_string()))?
        .release_adoption(&original.name, &original.launch_id)
        .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
    let result = json!({"unit":original.name,"target":format!("{}:{}",service.host,original.name),"session_id":session,"mode":"reparent","_warnings":source_warnings,"from":{"server":original.spec.socket,"pane_id":adoption.pane}});
    session_ops::request(
        &service.writer,
        Request::WorkResult {
            operation: operation.clone(),
            result: result.clone(),
        },
    )
    .await
    .map_err(failure)?;
    Ok((result, Some(units::receipt(service, operation).await?)))
}

pub(super) async fn watched_notifications(service: &Service) -> Result<(), ErrorRecord> {
    let Some(context) = &service.units else {
        return Ok(());
    };
    let raw = units::raw_config(&service.home)?;
    let names = raw["tmux"]["watch"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| vec![json!("default")]);
    for name in names
        .into_iter()
        .filter_map(|name| name.as_str().map(String::from))
        .take(16)
    {
        let socket = if name.starts_with('/') {
            airship_engine::host::tmux::Socket::Path(name.clone().into())
        } else {
            airship_engine::host::tmux::Socket::Name(name.clone())
        };
        let server = context
            .launcher
            .server
            .read()
            .at_socket(socket)
            .map_err(|e| error("invalid_value", e.to_string()))?;
        let adapters = context.read_adapters.values().copied().collect::<Vec<_>>();
        let dialogs = server
            .on_blocking_pool(move |server| {
                let panes = match server.panes() {
                    Ok(panes) => panes,
                    Err(_) => return Ok(Vec::new()),
                };
                let mut dialogs = Vec::new();
                for pane in panes
                    .into_iter()
                    .filter(|pane| pane.unit.is_empty() && pane.launch.is_empty() && !pane.dead)
                    .take(40)
                {
                    let Ok(root) = NativeProcessInspector.inspect(pane.pid) else {
                        continue;
                    };
                    let Ok(tree) =
                        airship_engine::observations::process::descendants(&root.identity)
                    else {
                        continue;
                    };
                    let Some(adapter) = adapters
                        .iter()
                        .find(|adapter| tree.iter().any(|process| adapter.owns_process(process)))
                    else {
                        continue;
                    };
                    let frame = server.capture(&pane.id, 120, false)?;
                    let mut observed = airship_engine::runtimes::Observation {
                        activity: "unknown".into(),
                        reason: String::new(),
                        since: None,
                        blocked: None,
                        draft: String::new(),
                        turn_active: None,
                        session_id: None,
                        transcript: None,
                        ctx_tokens: None,
                        last_message: String::new(),
                        model_seen: None,
                    };
                    adapter.delivery_screen(&frame, &mut observed, now() as i64);
                    dialogs.push((
                        format!("{name}:{}", pane.id),
                        serde_json::to_value(observed.blocked).map_err(|_| {
                            airship_engine::host::tmux::Error::Invalid("blocked projection")
                        })?,
                    ));
                }
                Ok(dialogs)
            })
            .await
            .map_err(|e| error("internal", e.to_string()))?;
        for (unit, blocked) in dialogs {
            airship_engine::notifications::request(
                &service.writer,
                airship_engine::notifications::Request::Blocked { unit, blocked },
            )
            .await
            .map_err(storage_error)?;
        }
    }
    Ok(())
}
