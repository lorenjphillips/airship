use super::*;

pub(super) async fn reparent_existing(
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
        .at_policy(super::super::framework::policy(service).await?);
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
            settled: None,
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

pub(in crate::service) async fn reparent_ready(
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
