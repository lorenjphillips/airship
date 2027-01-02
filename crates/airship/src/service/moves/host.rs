use super::*;

pub(in crate::service) async fn host_operation(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    input: Option<&str>,
) -> DispatchResult {
    use airship_engine::{identity::VerificationEvidence, transport::move_scope};
    let Principal::MoveJob { scope } = caller.principal() else {
        return Err(error("delegation_invalid", "move job authority required"));
    };
    let VerificationEvidence::Delegated(evidence) = caller.verification_evidence() else {
        return Err(error(
            "delegation_invalid",
            "move jobs require an authenticated peer channel",
        ));
    };
    let body: move_scope::Body = serde_json::from_str(
        input.ok_or_else(|| error("delegation_invalid", "move body missing"))?,
    )
    .map_err(|_| error("delegation_invalid", "invalid move body"))?;
    if !move_scope::is_host_operation(invocation.command)
        || &body.scope != scope
        || scope.move_id != text(invocation, "id")
        || scope.role != "destination"
        || scope.destination != service.host
        || scope.destination_generation != service.generation
        || evidence.binding().origin.identity.host != scope.source
        || evidence.binding().origin.generation != scope.source_generation
    {
        return Err(error("delegation_invalid", "move job scope mismatch"));
    }
    caller
        .require_verified()
        .map_err(|e| error(e.code(), e.to_string()))?;
    let source: Record = serde_json::from_value(body.payload["controller"].clone())
        .map_err(|_| error("delegation_invalid", "controller record missing"))?;
    if source.role != Role::Source
        || source.driver.host != scope.source
        || source.driver.service_generation != scope.source_generation
        || source.binding.id != scope.move_id
        || source.binding.unit != scope.unit
        || source.binding.source != scope.source
        || source.binding.destination != scope.destination
        || source.binding.source_generation != scope.source_generation
        || source.binding.destination_generation != scope.destination_generation
        || source.revision != scope.phase_epoch
        || source.driver.epoch != scope.driver_epoch
        || source.manifest_sha256 != scope.manifest_sha256
    {
        return Err(error(
            "delegation_invalid",
            "controller receipt differs from job authority",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let _guard = context.gate.lock().await;
    if invocation.command == CommandId::InternalMoveReserve && !body.payload["create"].is_null() {
        let mut create: moves::Create = serde_json::from_value(body.payload["create"].clone())
            .map_err(|_| error("delegation_invalid", "reservation missing"))?;
        if create.role != Role::Destination
            || create.binding != source.binding
            || !same_move_driver(&create.driver, &source.driver)
            || create.spec != source.spec
        {
            return Err(error(
                "delegation_invalid",
                "reservation differs from controller",
            ));
        }
        create.driver = source.driver.clone();
        let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
            Some(&service.host),
            &std::env::var("USER").unwrap_or_default(),
            &service.home,
        )?;
        let saved: airship_engine::units::Unit =
            serde_json::from_value(source.spec["unit"].clone())
                .map_err(|_| error("delegation_invalid", "move unit specification missing"))?;
        if !airship_engine::units::plain::is_plain(&saved.spec)
            && !context.runtimes.contains_key(
                source.spec["session_runtime"]
                    .as_str()
                    .unwrap_or(&saved.spec.runtime),
            )
        {
            return Err(error(
                "runtime_not_installed",
                "destination runtime adapter unavailable",
            ));
        }
        let mut specification = saved.spec.clone();
        apply_landing_options(
            service,
            &raw,
            &mut specification,
            &source.spec["request"]["arguments"],
        )
        .await?;
        let framework = move_framework(service, &saved)?;
        let required = framework
            .roles
            .get(&saved.spec.role)
            .and_then(|role| role.fields.get("permissions"))
            .and_then(|permissions| permissions["requires_unattended"].as_str())
            == Some("required");
        if required && permission_mode(&raw["hosts"][&service.host]["permissions"]) != "unattended"
        {
            return Err(error(
                "preflight_failed",
                "destination permission mode does not satisfy the role",
            ));
        }
        create.slots = raw["hosts"][&service.host]["slots"].as_u64().unwrap_or(2);
        match record(service, &scope.move_id, Role::Destination).await {
            Ok(existing) => {
                if existing.binding != create.binding
                    || existing.spec != create.spec
                    || existing.name != create.destination_name
                {
                    return Err(error(
                        "idempotency_conflict",
                        "move reservation binding changed",
                    ));
                }
            }
            Err(missing) if missing.code == "move_not_found" => {
                moves::request(&service.writer, Request::Create(Box::new(create)))
                    .await
                    .map_err(failure)?;
            }
            Err(problem) => return Err(problem),
        }
    }
    if invocation.command == CommandId::InternalMoveReserve
        && body.payload["create"].is_null()
        && body.payload["precopy"] != true
        && body.payload["reconcile"] != true
        && moves::rollback::ending(&record(service, &scope.move_id, Role::Destination).await?)
    {
        return Err(error("service_unavailable", "destination is finalizing"));
    }
    if let Some(claim) = body.payload.get("claim") {
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        let driver: moves::Driver = serde_json::from_value(claim["driver"].clone())
            .map_err(|_| error("delegation_invalid", "invalid move takeover"))?;
        if !same_move_driver(&driver, &source.driver) {
            return Err(error(
                "delegation_invalid",
                "takeover exceeds controller authority",
            ));
        }
        if invocation.command == CommandId::InternalMoveReserve
            && moves::rollback::ended_before_takeover(&source, &destination)
        {
            return Ok((json!({"record":destination}), None));
        }
        if !same_move_driver(&destination.driver, &driver) {
            moves::request(
                &service.writer,
                Request::Claim {
                    id: scope.move_id.clone(),
                    role: Role::Destination,
                    expected_revision: claim["revision"]
                        .as_u64()
                        .ok_or_else(|| error("delegation_invalid", "takeover revision missing"))?,
                    driver,
                    take_over: true,
                },
            )
            .await
            .map_err(failure)?;
        }
    }
    let forced_rollback = moves::rollback::forced(&source);
    moves::request(&service.writer, Request::Peer(Box::new(source)))
        .await
        .map_err(failure)?;
    if forced_rollback {
        if invocation.command != CommandId::InternalMoveReserve
            || body.payload.get("chunks").is_some()
        {
            return Err(error(
                "move_frozen",
                "forced rollback fenced the destination copy",
            ));
        }
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        if body.payload["reconcile"] == true {
            reconcile_copy(service, &destination).await?;
        }
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        return Ok((json!({"record":destination}), None));
    }
    if invocation.command == CommandId::InternalMoveReserve
        && (!body.payload["create"].is_null() || body.payload["trust"] == true)
    {
        let source = record(service, &scope.move_id, Role::Source).await?;
        if let Err(problem) = Box::pin(trust::prepare(service, &source)).await {
            let destination = record(service, &scope.move_id, Role::Destination).await?;
            abort_local(service, &destination).await?;
            return Err(problem);
        }
    }
    let mut missing = None;
    let mut base = None;
    let mut stage = None;
    if invocation.command == CommandId::InternalMoveReserve && body.payload["precopy"] == true {
        let source = record(service, &scope.move_id, Role::Source).await?;
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        if !matches!(source.state, State::Leased | State::Quiescing)
            || source.freeze.is_some()
            || source.failed_phase.is_some()
            || destination.state != State::Reserved
            || scope.manifest_sha256.is_some()
        {
            return Err(error(
                "delegation_invalid",
                "pre-copy requires an unfrozen reserved move",
            ));
        }
        if let Some(known) = body.payload.get("known") {
            let known = serde_json::from_value(known.clone())
                .map_err(|_| error("delegation_invalid", "invalid list of commits"))?;
            drop(_guard);
            base = Some(Box::pin(offer_history(service, &source, known)).await?);
        } else if body.payload.get("ahead").is_some() {
            drop(_guard);
            stage = Some(ahead::receive(service, &scope.move_id, &body.payload).await?);
        } else {
            let chunks: Vec<airship_engine::transport::move_scope::Chunk> =
                serde_json::from_value(body.payload["chunks"].clone())
                    .map_err(|_| error("delegation_invalid", "invalid pre-copy chunks"))?;
            let cache = move_directory(service, &scope.move_id, "precopy-destination")?;
            moves::transfer::cache_batch(&cache, &chunks).map_err(adapter_error)?;
        }
    } else if invocation.command == CommandId::InternalMoveRecv
        && let Some(inventory) = body.payload.get("inventory")
    {
        let source = record(service, &scope.move_id, Role::Source).await?;
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        if source.state != State::Snapshotted
            || source
                .freeze
                .as_ref()
                .is_none_or(|proof| proof.source_stopped_at == 0)
            || source.manifest_sha256.is_none()
            || destination.state != State::Reserved
        {
            return Err(error(
                "delegation_invalid",
                "final transfer requires a stopped source",
            ));
        }
        let inventory: Vec<moves::transfer::File> = serde_json::from_value(inventory.clone())
            .map_err(|_| error("delegation_invalid", "invalid final inventory"))?;
        let bundle = move_directory(service, &scope.move_id, "bundle")?;
        let cache = move_directory(service, &scope.move_id, "precopy-destination")?;
        missing =
            Some(moves::transfer::reconcile(&bundle, &cache, &inventory).map_err(adapter_error)?);
    } else if invocation.command == CommandId::InternalMoveAbort && body.payload["abort"] == true {
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        abort_local(service, &destination).await?;
    } else if invocation.command == CommandId::InternalMoveRecv
        && let Some(chunks) = body.payload.get("chunks")
    {
        let destination = record(service, &scope.move_id, Role::Destination).await?;
        let source = record(service, &scope.move_id, Role::Source).await?;
        if destination.state != State::Reserved
            || source.state != State::Snapshotted
            || source
                .freeze
                .as_ref()
                .is_none_or(|proof| proof.source_stopped_at == 0)
        {
            return Err(error(
                "delegation_invalid",
                "transfer requires a reserved destination and stopped source",
            ));
        }
        let chunks: Vec<airship_engine::transport::move_scope::Chunk> =
            serde_json::from_value(chunks.clone())
                .map_err(|_| error("delegation_invalid", "invalid transfer chunks"))?;
        let cache = move_directory(service, &scope.move_id, "precopy-destination")?;
        moves::transfer::cache_batch(&cache, &chunks).map_err(adapter_error)?;
    } else if let Some(value) = body.payload.get("step") {
        let step: moves::Step = serde_json::from_value(value.clone())
            .map_err(|_| error("delegation_invalid", "invalid move step"))?;
        let command = phase_command(step.key.phase, step.key.role);
        if step.key.move_id != scope.move_id
            || step.key.role != Role::Destination
            || command != invocation.command
            || step.driver.epoch != scope.driver_epoch
            || step.driver.host != scope.source
            || step.key.phase_epoch == 0
        {
            return Err(error("delegation_invalid", "step exceeds move authority"));
        }
        let Reply::Attempt { attempt, replay } =
            moves::request(&service.writer, Request::Intent(Box::new(step)))
                .await
                .map_err(failure)?
        else {
            return Err(error("internal", "move intent missing"));
        };
        if matches!(attempt.step.evidence, moves::Evidence::GoPrepared { .. })
            || attempt.step.key.phase == moves::Phase::Verify
        {
            drop(_guard);
        }
        Box::pin(resolve_effect(service, *attempt, replay)).await?;
    } else if invocation.command != CommandId::InternalMoveReserve
        && body.payload.get("chunks").is_none()
    {
        return Err(error(
            "delegation_invalid",
            "unsupported move host operation",
        ));
    }
    let destination = record(service, &scope.move_id, Role::Destination).await?;
    Ok((
        json!({"record":destination,"missing":missing,"base":base,"stage":stage}),
        None,
    ))
}

pub(super) fn phase_command(phase: moves::Phase, role: Role) -> CommandId {
    use moves::Phase;
    match phase {
        Phase::Preflight | Phase::Reserve => CommandId::InternalMoveReserve,
        Phase::Quiesce | Phase::Freeze | Phase::Snapshot => CommandId::InternalMoveExport,
        Phase::Transfer => CommandId::InternalMoveRecv,
        Phase::Prepare => CommandId::InternalMovePrepare,
        Phase::Fence => CommandId::InternalMoveFence,
        Phase::Start | Phase::Verify | Phase::Go => CommandId::InternalMoveCommit,
        Phase::Release => CommandId::InternalMoveRelease,
        Phase::Finalize if role == Role::Source => CommandId::InternalMoveCancel,
        Phase::Finalize => CommandId::InternalMoveFinalize,
    }
}

pub(super) async fn remote(
    service: &Service,
    source: &Record,
    command: CommandId,
    payload: Value,
    chunks: Option<Vec<airship_engine::transport::move_scope::Chunk>>,
) -> Result<Record, ErrorRecord> {
    Box::pin(remote_data(service, source, command, payload, chunks))
        .await
        .map(|(record, _)| record)
}

pub(super) async fn remote_data(
    service: &Service,
    source: &Record,
    command: CommandId,
    mut payload: Value,
    chunks: Option<Vec<airship_engine::transport::move_scope::Chunk>>,
) -> Result<(Record, Value), ErrorRecord> {
    use airship_engine::transport::move_scope::Body;
    let mut caller = identity::move_job(&service.writer, &source.binding.id, Role::Destination)
        .await
        .map_err(|e| error(e.code(), e.to_string()))?;
    let Principal::MoveJob { scope } = caller.principal() else {
        return Err(error("delegation_invalid", "move principal missing"));
    };
    if let Some(chunks) = chunks {
        payload["chunks"] = json!(chunks);
    }
    payload["controller"] = json!(source);
    let body = serde_json::to_string(&Body {
        scope: scope.clone(),
        payload,
    })
    .map_err(|e| error("internal", e.to_string()))?;
    let hash = airship_engine::operations::hash(format!("{}:{body}", command.wire()).as_bytes());
    let invocation = Invocation {
        command,
        arguments: json!({"id":source.binding.id})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        options: Default::default(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let mut forward = Box::pin(super::super::bridge::forward(
        service,
        &mut caller,
        invocation,
        airship_protocol::ipc::RequestKey {
            random: hash[..32].into(),
            issued_at: source.created,
        },
        &source.binding.destination,
        Some(body),
        tx,
    ));
    let reply = loop {
        tokio::select! {
            result = &mut forward => break result,
            message = rx.recv() => if let Some((_,ack)) = message { let _ = ack.send(()); },
        }
    };
    let reply = match reply {
        Ok(reply) => reply,
        Err(problem) => {
            transport_failure(service, source, &problem).await?;
            return Err(problem);
        }
    };
    let Message::Reply { envelope, .. } = reply else {
        return Err(error("delegation_invalid", "move host receipt missing"));
    };
    if let Some(failure) = envelope.error {
        if command == CommandId::InternalMoveReserve {
            transport_failure(service, source, &failure).await?;
        }
        return Err(failure);
    }
    let peer: Record = serde_json::from_value(envelope.data["record"].clone())
        .map_err(|_| error("delegation_invalid", "invalid move host receipt"))?;
    if peer.role != Role::Destination || peer.binding != source.binding {
        return Err(error(
            "delegation_invalid",
            "move host receipt binding differs",
        ));
    }
    moves::request(&service.writer, Request::Peer(Box::new(peer.clone())))
        .await
        .map_err(failure)?;
    Ok((peer, envelope.data))
}

pub(super) fn transport_problem(problem: &ErrorRecord) -> bool {
    matches!(
        problem.code.as_str(),
        "unreachable" | "service_unavailable" | "operation_outcome_unknown"
    )
}

async fn transport_failure(
    service: &Service,
    source: &Record,
    problem: &ErrorRecord,
) -> Result<(), ErrorRecord> {
    if source.state == State::Cancelled && source.failed_phase == Some(moves::Phase::Quiesce) {
        return Ok(());
    }
    if !transport_problem(problem) {
        return Ok(());
    }
    let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
        Some(&service.host),
        "",
        &service.home,
    )?;
    moves::request(
        &service.writer,
        Request::TransportFailure {
            id: source.binding.id.clone(),
            driver: source.driver.clone(),
            message: problem.message.clone(),
            window: raw["moves"]["transport_window_s"].as_u64().unwrap_or(600),
        },
    )
    .await
    .map_err(failure)?;
    Ok(())
}

pub(super) async fn claim_destination(
    service: &Service,
    destination: &Record,
    driver: &moves::Driver,
) -> Result<(), ErrorRecord> {
    let claim = Request::Claim {
        id: destination.binding.id.clone(),
        role: Role::Destination,
        expected_revision: destination.revision,
        driver: driver.clone(),
        take_over: !same_move_driver(driver, &destination.driver),
    };
    moves::request(&service.writer, claim)
        .await
        .map_err(failure)?;
    Ok(())
}

pub(super) fn same_move_driver(left: &moves::Driver, right: &moves::Driver) -> bool {
    left.host == right.host
        && left.operation == right.operation
        && left.service_generation == right.service_generation
        && left.epoch == right.epoch
}

pub(in crate::service) async fn forward_live(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: Invocation,
    host: &str,
    body: Option<String>,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> Result<Value, ErrorRecord> {
    let key = match key {
        Some(key) => key,
        None => {
            let key = airship_engine::operations::RequestKey::generate(SystemClock.now())
                .map_err(storage_error)?;
            airship_protocol::ipc::RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            }
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let forward = Box::pin(super::super::bridge::forward(
        service, caller, invocation, key, host, body, tx,
    ));
    tokio::pin!(forward);
    let reply = loop {
        tokio::select! {reply=&mut forward=>break reply?,message=rx.recv()=>if let Some((_,ack))=message {let _=ack.send(());}}
    };
    let Message::Reply { envelope, .. } = reply else {
        return Err(error("delegation_invalid", "controller response missing"));
    };
    if let Some(failure) = envelope.error {
        return Err(failure);
    }
    Ok(envelope.data)
}
