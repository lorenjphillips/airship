use super::*;

pub(super) async fn admit_adoption(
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
        .at_policy(super::super::framework::policy(service).await?);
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

pub(super) async fn adopt(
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
        .iter()
        .filter(|unit| unit.closed.is_none() && unit.pane.as_deref() == Some(pane))
        .cloned()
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
    let environment = ["HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "GEMINI_HOME"]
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
        .at_policy(super::super::framework::policy(service).await?);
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
            settled: None,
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
            settled: None,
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
