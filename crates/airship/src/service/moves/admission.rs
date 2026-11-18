use super::*;

pub(super) async fn mutate(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    Box::pin(mutate_planned(service, caller, invocation, key, None)).await
}

pub(super) async fn admit_move(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    plan: Option<&Value>,
) -> DispatchResult {
    let key = key.ok_or_else(|| error("bad_args", "move requires a request key"))?;
    if key.random.len() != 32
        || !key.random.bytes().all(|byte| byte.is_ascii_hexdigit())
        || key.issued_at.saturating_add(86400) < SystemClock.now()
        || key.issued_at > SystemClock.now().saturating_add(300)
    {
        return Err(error(
            "idempotency_conflict",
            "invalid or expired move request key",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let target = text(invocation, "target");
    let name = target.rsplit(':').next().unwrap_or(target);
    let id = move_id(key.issued_at, name, &key.random);
    let request = serde_json::to_value(invocation)
        .map_err(|failure| error("internal", failure.to_string()))?;
    let principal = match caller.principal() {
        Principal::Unit { unit_id, .. } => format!("unit:{unit_id}"),
        Principal::External { origin_host, .. } => format!("external:{origin_host}"),
        _ => return Err(error("operator_only", "this caller cannot drive moves")),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        match view(service, &id).await {
            Ok(existing) => {
                let source = existing
                    .source
                    .as_ref()
                    .ok_or_else(|| error("move_frozen", "source record missing"))?;
                if source.spec["request"] != request
                    || source.spec["principal"] != principal
                    || source.spec["launch_id"] != key.random
                {
                    return Err(error("idempotency_conflict", "move request key was reused"));
                }
            }
            Err(missing) if missing.code == "move_not_found" => {
                test_fault(service, &id, moves::Phase::Preflight, "before")?;
                let mut planned = invocation.clone();
                planned.options.insert("move_id".into(), json!(id));
                let (saved, reference, identity, report) = if let Some(plan) = plan {
                    let source = Box::pin(inspect_preflight(service, caller, &planned)).await?;
                    if plan["schema"] != "airship/move-plan/v1"
                        || plan["request"] != json!(invocation)
                        || plan["unit"] != source.saved.id
                        || plan["launch"] != source.saved.launch_id
                        || plan["revision"] != source.saved.revision
                        || plan["report"]["from"] != service.host
                        || plan["report"]["to"] != text(invocation, "to")
                        || plan["report"]["verdict"] == "fail"
                    {
                        return Err(error(
                            "preflight_failed",
                            "source changed since controller preflight; check the move again",
                        ));
                    }
                    if let Some(failure) = source.native_failure {
                        return Err(failure);
                    }
                    let mut local_checks = source.workspace.clone();
                    local_checks.extend(source.auxiliary.checks.clone());
                    local_checks.extend(framework_preflight_checks(&source.framework_checks));
                    if moves::options::finish_checks(
                        &mut local_checks,
                        &json!(invocation.arguments),
                    ) == "fail"
                    {
                        let mut failure = error(
                            "preflight_failed",
                            "source checks changed since controller preflight",
                        );
                        failure.details = json!({"checks":local_checks});
                        return Err(failure);
                    }
                    (
                        source.saved,
                        source.reference,
                        source.identity,
                        plan["report"].clone(),
                    )
                } else {
                    Box::pin(preflight(service, caller, &planned)).await?
                };
                test_fault(service, &id, moves::Phase::Preflight, "after")?;
                if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
                    return Ok((report, None));
                }
                let raw = airship_engine::config::document::Document::load(&service.home)?
                    .resolved(
                        Some(&service.host),
                        &std::env::var("USER").unwrap_or_default(),
                        &service.home,
                    )?;
                let host = &raw["hosts"][&service.host];
                let driver = moves::Driver {
                    host: service.host.clone(),
                    operation: format!("op-{}", key.random),
                    service_generation: service.generation.clone(),
                    epoch: 1,
                    beat: SystemClock.now(),
                };
                let destination = selected_destination(service, invocation, &saved).await?;
                let generation = destination_generation(service, &destination).await?;
                let binding = moves::Binding {
                    id: id.clone(),
                    unit: saved.id.clone(),
                    source: service.host.clone(),
                    destination,
                    source_generation: service.generation.clone(),
                    destination_generation: generation,
                    source_launch: saved.launch_id.clone(),
                };
                let held_step = if saved.spec.runner.is_some() {
                    airship_engine::units::steps::request(
                        &service.writer,
                        airship_engine::units::steps::Request::Current {
                            unit: saved.id.clone(),
                        },
                    )
                    .await
                    .map_err(storage_error)?
                } else {
                    None
                };
                let strategy = report["session"]["strategy"].as_str().unwrap_or("resume");
                let destination_session = allocate_destination_session(&saved, strategy, || {
                    context
                        .runtimes
                        .get(&saved.spec.runtime)
                        .ok_or_else(|| {
                            error("runtime_not_installed", "runtime adapter unavailable")
                        })?
                        .allocate_session()
                        .map_err(adapter_error)
                })?;
                let handoff_path = service
                    .home
                    .join("units")
                    .join(&saved.name)
                    .join("handoff.md");
                let (on_move, resume_note) = move_policy(service, &saved)?;
                let display_title = airship_engine::titles::request(
                    &service.writer,
                    airship_engine::titles::Request::Export(saved.id.clone()),
                )
                .await
                .map_err(storage_error)?;
                let spec = json!({"display_title":display_title,"on_move":on_move,"resume_note":resume_note,"destination_session_id":destination_session,"strategy":strategy,"handoff_path":handoff_path,"handoff_before":handoff_stamp(&handoff_path),"unit":saved,"session_ref":reference,"process_identity":identity,"session_id":saved.session_id,"request":request,"principal":principal,"launch_id":key.random,"session_runtime":held_step.as_ref().map(|step|step.runtime.as_str()).unwrap_or_else(|| if context.runtimes.contains_key(&saved.spec.runtime) { &saved.spec.runtime } else { context.runtimes.keys().next().map(String::as_str).unwrap_or(&saved.spec.runtime) }),"held_step":held_step,"home":service.home,"user_home":std::env::var("HOME").unwrap_or_default(),"orchestrator":saved.spec.role=="orchestrator","runner":saved.spec.runner.is_some() && !airship_engine::units::plain::is_plain(&saved.spec),"command":airship_engine::units::plain::is_plain(&saved.spec) || saved.spec.runner.is_none() && saved.spec.oneshot});
                let create = moves::Create {
                    binding,
                    role: Role::Source,
                    driver,
                    spec,
                    report,
                    expected_unit_revision: Some(saved.revision),
                    destination_name: invocation
                        .arguments
                        .get("rename")
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .unwrap_or(&saved.name)
                        .into(),
                    weight: saved.spec.weight.clone(),
                    slots: host["slots"].as_u64().unwrap_or(2),
                    heavy_slots: host["heavy_slots"].as_u64().unwrap_or(1),
                };
                let _guard = context.gate.lock().await;
                test_fault(service, &id, moves::Phase::Reserve, "before")?;
                #[cfg(debug_assertions)]
                admission_fault::before_reserve(service, &saved).await?;
                caller
                    .revalidate_with_helpers(
                        &NativeProcessInspector,
                        &scope(&service.host, service.uid, &service.current_roots().await?),
                        &framework::roots(service).await?,
                    )
                    .map_err(|failure| error(failure.code(), failure.to_string()))?;
                if !reserve(service, create).await? {
                    drop(_guard);
                    if tokio::time::Instant::now() >= deadline {
                        return Err(error(
                            "busy",
                            "Move admission kept changing before reservation; no Move was admitted. Retry the Move.",
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            }
            Err(failure) => return Err(failure),
        }
        break;
    }
    test_fault(service, &id, moves::Phase::Reserve, "after")?;
    if flag(invocation, "detach")
        || matches!(caller.principal(),Principal::Unit { unit_id,.. } if view(service,&id).await?.source.as_ref().is_some_and(|source|&source.binding.unit==unit_id))
    {
        return Ok((outcome(&view(service, &id).await?, true)?, None));
    }
    wait_move(service, &id, Duration::from_secs(120)).await
}

async fn reserve(service: &Service, mut create: moves::Create) -> Result<bool, ErrorRecord> {
    match moves::request(&service.writer, Request::Create(Box::new(create.clone()))).await {
        Err(storage::Error::RevisionChanged) => return Ok(false),
        Err(problem) => return Err(failure(problem)),
        Ok(_) => (),
    }
    create.role = Role::Destination;
    let source = record(service, &create.binding.id, Role::Source).await?;
    create.driver = source.driver.clone();
    create.spec = source.spec.clone();
    if source.binding.destination == service.host {
        if let Err(failed) =
            moves::request(&service.writer, Request::Create(Box::new(create))).await
        {
            cancel_source(service, &source).await?;
            return Err(failure(failed));
        }
        if let Err(problem) = Box::pin(trust::prepare(service, &source)).await {
            cancel_source(service, &source).await?;
            abort_local(
                service,
                &record(service, &source.binding.id, Role::Destination).await?,
            )
            .await?;
            return Err(problem);
        }
    } else {
        if let Err(problem) = remote(
            service,
            &source,
            CommandId::InternalMoveReserve,
            json!({"create":create}),
            None,
        )
        .await
        {
            if !matches!(
                problem.code.as_str(),
                "unreachable" | "service_unavailable" | "operation_outcome_unknown"
            ) {
                cancel_source(
                    service,
                    &record(service, &source.binding.id, Role::Source).await?,
                )
                .await?;
            }
            return Err(problem);
        }
    }
    Ok(true)
}

pub(super) async fn mutate_planned(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    plan: Option<&Value>,
) -> DispatchResult {
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot mutate moves",
        ));
    }
    if invocation.command == CommandId::Move {
        return Box::pin(admit_move(service, caller, invocation, key, plan)).await;
    }
    let id = text(invocation, "id");
    if invocation.command == CommandId::MoveResume {
        if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
            return Ok((outcome(&view(service, id).await?, false)?, None));
        }
        if flag(invocation, "take_over") {
            let context = service
                .units
                .as_ref()
                .ok_or_else(|| error("internal", "unit context unavailable"))?;
            let _guard = context.gate.lock().await;
            let source = record(service, id, Role::Source).await?;
            if !source.state.terminal() {
                let destination = record(service, id, Role::Destination).await?;
                let mut driver = source.driver.clone();
                if same_move_driver(&source.driver, &destination.driver) {
                    driver.host = service.host.clone();
                    driver.service_generation = service.generation.clone();
                    driver.operation = format!(
                        "op-{}",
                        airship_engine::operations::random_hex(16).map_err(storage_error)?
                    );
                    driver.epoch = driver
                        .epoch
                        .checked_add(1)
                        .ok_or_else(|| error("move_frozen", "move driver epoch exhausted"))?;
                    moves::request(
                        &service.writer,
                        Request::Claim {
                            id: id.into(),
                            role: Role::Source,
                            expected_revision: source.revision,
                            driver: driver.clone(),
                            take_over: true,
                        },
                    )
                    .await
                    .map_err(failure)?;
                }
                if source.binding.destination == service.host
                    && !destination.state.terminal()
                    && !same_move_driver(&destination.driver, &driver)
                {
                    moves::request(
                        &service.writer,
                        Request::Claim {
                            id: id.into(),
                            role: Role::Destination,
                            expected_revision: destination.revision,
                            driver,
                            take_over: true,
                        },
                    )
                    .await
                    .map_err(failure)?;
                }
            }
        }
        Box::pin(advance(service, id)).await?;
        return wait_move(service, id, Duration::from_secs(120)).await;
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let _guard = context.gate.lock().await;
    let source = record(service, id, Role::Source).await?;
    if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
        return Ok((outcome(&view(service, id).await?, false)?, None));
    }
    match invocation.command {
        CommandId::MoveCancel => {
            if !matches!(
                source.state,
                State::Leased | State::Quiescing | State::Cancelled
            ) {
                return Err(error(
                    "preflight_failed",
                    "move has frozen; use move rollback",
                ));
            }
            if source.state != State::Cancelled {
                let view = view(service, id).await?;
                if view.attempts.iter().any(|attempt| {
                    matches!(
                        attempt.outcome,
                        moves::Outcome::Intended | moves::Outcome::Unknown
                    )
                }) {
                    return Err(error(
                        "move_frozen",
                        "freeze effects must be reconciled before cancellation",
                    ));
                }
                cancel_source(service, &source).await?;
                let destination = record(service, id, Role::Destination).await?;
                cancel_destination(service, &destination).await?;
            }
        }
        CommandId::MoveRollback
            if invocation
                .arguments
                .get("dest_down")
                .and_then(Value::as_str)
                .is_some_and(|host| !host.is_empty()) =>
        {
            let host = text(invocation, "dest_down");
            rollback_destination_down(service, &source, host).await?;
        }
        CommandId::MoveRollback => rollback(service, &source).await?,
        _ => return Err(error("not_implemented", "move command is unavailable")),
    }
    Ok((outcome(&view(service, id).await?, false)?, None))
}
