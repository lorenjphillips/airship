use super::*;

pub(super) fn framework_for(
    service: &Service,
    unit: &engine_units::Unit,
) -> Result<airship_engine::framework::Framework, ErrorRecord> {
    load_framework(service, unit.spec.framework.split('@').next())
}

pub(super) fn load_framework(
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

pub(super) async fn refresh(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    let saved = unit(service, text(invocation, "target")).await?;
    if !saved.spec.capabilities.contains("refresh") {
        return Err(error("no_refresh_cap", "unit has no refresh capability"));
    }
    let guarded = engine_units::change_is_guarded(&invocation.arguments);
    if guarded {
        if !saved.accepts_change(&invocation.arguments) {
            return Err(error("busy", "The conversation changed before refresh"));
        }
        let current = state(service, &saved.id).await?;
        if current.in_place {
            return Err(error("no_refresh_cap", "In-place sessions cannot refresh"));
        }
        if current.refresh.is_some() {
            return Err(failure(storage::Error::InvalidRequest("refresh_active")));
        }
        if current.cooldown_until > now() {
            return Err(failure(storage::Error::InvalidRequest("refresh_cooling")));
        }
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let adapter = context
        .read_adapters
        .get(&saved.spec.runtime)
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?;
    let input = |text: &str, queue| {
        let mut send = send_invocation(&saved, &adapter.refresh_input(text), queue);
        if guarded {
            send.arguments
                .insert("launch_id".into(), json!(saved.launch_id));
            send.arguments.insert(
                "conversation_revision".into(),
                json!(saved.conversation_revision.to_string()),
            );
        }
        send
    };
    if adapter.refresh_mode() == "compact" {
        let mut send = input("", flag(invocation, "queue"));
        send.options = invocation.options.clone();
        let (result, receipt) = delivery::dispatch(service, caller, &send, key).await?;
        return Ok((
            json!({"unit":format!("{}:{}",saved.host,saved.name),"mode":"compact","phase":"requested","delivery":result}),
            receipt,
        ));
    }
    if adapter.clear_input().is_some() {
        return Err(error(
            "busy",
            "Automatic conversation replacement is unavailable before a verified input boundary for the new conversation; refresh stopped before clearing and preserves all work",
        ));
    }
    if guarded && !flag(invocation, "queue") {
        let (reason, _) = delivery::gate(service, &saved).await?;
        if !reason.is_empty() {
            return Err(error(&reason, "Refresh requires an idle session"));
        }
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
    let policy = super::super::framework::policy(service).await?;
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
    let operation = match reply {
        Reply::Intent(operation) => operation,
        Reply::Complete { operation, result } => {
            return Ok((result, Some(units::receipt(service, operation).await?)));
        }
        _ => return Err(error("internal", "refresh admission unavailable")),
    };
    let uncertain = |cause: ErrorRecord| {
        let mut failure = error(
            "operation_outcome_unknown",
            "Refresh was recorded but handoff delivery is unconfirmed",
        );
        failure.details = json!({"operation_id":operation,"cause":cause.code,"inspect":format!("airship operation show {operation}")});
        failure
    };
    let send = input(&request, true);
    let (result, receipt) = delivery::dispatch(
        service,
        caller,
        &send,
        Some(airship_protocol::ipc::RequestKey {
            random: session_key(&cycle.id, "handoff"),
            issued_at: key.issued_at,
        }),
    )
    .await
    .map_err(uncertain)?;
    let mut next = cycle.clone();
    next.phase = "handoff".into();
    next.operation = receipt
        .as_ref()
        .and_then(|receipt| receipt.delivery.clone());
    transition_refresh(service, &saved, &cycle, Some(next), 0)
        .await
        .map_err(uncertain)?;
    Ok((
        json!({"unit":format!("{}:{}",saved.host,saved.name),"mode":"handoff","phase":"handoff","delivery":result}),
        receipt,
    ))
}

pub(super) fn send_invocation(unit: &engine_units::Unit, text: &str, queue: bool) -> Invocation {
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

pub(super) async fn refresh_pass(
    service: &Service,
    unit: &engine_units::Unit,
) -> Result<(), ErrorRecord> {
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
        return Err(error(
            "busy",
            "The native conversation changed; the original handoff and delivery state are preserved for inspection",
        ));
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
        return Err(error(
            "busy",
            "Refresh stopped before replacing the native conversation; the handoff and queued input are preserved",
        ));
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
        let context=super::super::framework::context(&home,&host,None)?;
        let root=match writer.submit_blocking(DbRequest::Units(engine_units::Request::Read)).map_err(storage_error)? {
            DbReply::Units(engine_units::Reply::Snapshot(snapshot))=>snapshot.launches.into_iter().find(|launch|launch.id==unit.launch_id).and_then(|launch|launch.root).ok_or_else(||error("busy","runtime root unavailable"))?,
            _=>return Err(error("internal","runtime root unavailable")),
        };
        let processes=airship_engine::observations::process::descendants(&root.managed().map_err(storage_error)?.process).map_err(|e|error("busy",e.to_string()))?;
        let processes:Vec<_>=processes.into_iter().map(|process|json!({"pid":process.pid})).collect();
        let result=super::super::framework::dispatch(&writer,&context,super::super::framework::Hook {
            entry:&entry,hook:"refresh.busy",id:"refresh",job_id:id,request:json!({"api":1,"hook":"refresh.busy","id":"refresh","now":now(),"input":{"unit":engine_units::public_unit(&unit),"process_tree":processes}}),scope:identity::CallbackScope {framework_label:framework_name,served:Some(identity::ServedUnit{origin_host:None,unit_id:unit.id.clone(),launch_id:unit.launch_id.clone(),parent:unit.spec.parent.clone()})},restrictions:identity::Restrictions{read_only:true,..Default::default()},timeout,cancelled,
        })?.value();
        Ok(result["busy"].as_bool().unwrap_or(true))
    }).await.map_err(|e|error("busy",e.to_string()))?
}

pub(super) async fn rehydrate(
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
    let policy = super::super::framework::policy(service).await?;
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
