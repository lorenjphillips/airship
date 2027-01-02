use super::*;

pub(super) async fn pure_transition(
    service: &Service,
    record: &Record,
    phase: moves::Phase,
    to: State,
    evidence: moves::Evidence,
) -> Result<(), ErrorRecord> {
    let step = moves::Step {
        key: moves::StepKey {
            move_id: record.binding.id.clone(),
            role: record.role,
            phase,
            phase_epoch: 2,
        },
        driver: record.driver.clone(),
        expected_revision: record.revision,
        to,
        launch_id: None,
        evidence,
    };
    if record.role == Role::Destination && record.binding.destination != service.host {
        let source = self::record(service, &record.binding.id, Role::Source).await?;
        remote(
            service,
            &source,
            phase_command(phase, record.role),
            json!({"step":step}),
            None,
        )
        .await?;
        return Ok(());
    }
    moves::request(&service.writer, Request::Intent(Box::new(step.clone())))
        .await
        .map_err(failure)?;
    resolve_pure(service, record, &step).await
}

async fn resolve_pure(
    service: &Service,
    record: &Record,
    step: &moves::Step,
) -> Result<(), ErrorRecord> {
    moves::request(
        &service.writer,
        Request::Resolve {
            key: step.key.clone(),
            driver: record.driver.clone(),
            outcome: moves::Outcome::Completed,
            failure: None,
            evidence: Box::new(step.evidence.clone()),
        },
    )
    .await
    .map_err(failure)?;
    Ok(())
}

pub(super) async fn recover_finalization(
    service: &Service,
    destination: &Record,
    attempts: &[moves::Attempt],
) -> Result<bool, ErrorRecord> {
    let Some(attempt) = attempts.iter().find(|attempt| {
        attempt.step.key.role == Role::Destination
            && attempt.step.key.phase == moves::Phase::Finalize
            && matches!(attempt.step.to, State::Aborted | State::Expired)
    }) else {
        return Ok(false);
    };
    match attempt.outcome {
        moves::Outcome::Intended => resolve_pure(service, destination, &attempt.step).await?,
        moves::Outcome::Completed => {}
        moves::Outcome::Unknown | moves::Outcome::Failed => {
            return Err(error(
                "move_frozen",
                "destination finalization was not confirmed",
            ));
        }
    }
    Ok(true)
}

pub(super) async fn recover_destination(
    service: &Service,
    view: &View,
) -> Result<bool, ErrorRecord> {
    use airship_engine::units::move_hooks::DESTINATION_ABORTED;
    let Some(destination) = view.destination.as_ref().filter(|d| {
        d.binding.destination == service.host
            && !d.state.terminal()
            && !moves::rollback::quarantined(d)
    }) else {
        return Ok(false);
    };
    if recover_finalization(service, destination, &view.attempts).await? {
        return Ok(true);
    }
    if let Some(launch) = &destination.destination_launch
        && matches!(destination.state, State::Prepared | State::Starting)
        && destination.binding.source != service.host
        && let Some(unit) = units::by_id(service, &destination.binding.unit).await?
        && unit.launch_id == *launch
        && unit.closed.is_some()
        && unit.diagnostic.as_deref() == Some(DESTINATION_ABORTED)
    {
        Box::pin(abort_local(service, destination)).await?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn expiry_due(destination: &Record) -> bool {
    destination.role == Role::Destination
        && !moves::rollback::quarantined(destination)
        && matches!(
            destination.state,
            State::Reserved | State::Staged | State::Prepared
        )
        && destination
            .expires
            .is_some_and(|expires| expires <= SystemClock.now())
}

pub(super) async fn expire(service: &Service, id: &str) -> Result<(), ErrorRecord> {
    let view = view(service, id).await?;
    let Some(destination) = view.destination.as_ref().filter(|d| expiry_due(d)) else {
        return Ok(());
    };
    if recover_destination(service, &view).await? {
        return Ok(());
    }
    if view.attempts.iter().any(|attempt| {
        attempt.step.key.role == Role::Destination
            && matches!(
                attempt.outcome,
                moves::Outcome::Intended | moves::Outcome::Unknown
            )
    }) {
        return abort_local(service, destination).await;
    }
    Box::pin(trust::cleanup(service, destination)).await?;
    let _ = conversation::withdraw(service, destination).await;
    pure_transition(
        service,
        destination,
        moves::Phase::Finalize,
        State::Expired,
        moves::Evidence::None,
    )
    .await
}

pub(super) async fn refuse_stop(
    service: &Service,
    source: &Record,
    problem: ErrorRecord,
) -> Result<(), ErrorRecord> {
    let step = moves::Step {
        key: moves::StepKey {
            move_id: source.binding.id.clone(),
            role: source.role,
            phase: moves::Phase::Freeze,
            phase_epoch: 1,
        },
        driver: source.driver.clone(),
        expected_revision: source.revision,
        to: State::Frozen,
        launch_id: None,
        evidence: moves::Evidence::None,
    };
    let refused = Request::Resolve {
        key: step.key.clone(),
        driver: step.driver.clone(),
        outcome: moves::Outcome::Failed,
        failure: Some(problem.message.chars().take(1000).collect()),
        evidence: Box::new(moves::Evidence::None),
    };
    for request in [Request::Intent(Box::new(step)), refused] {
        moves::request(&service.writer, request)
            .await
            .map_err(failure)?;
    }
    Ok(())
}

pub(super) async fn cancel_source(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    pure_transition(
        service,
        source,
        moves::Phase::Finalize,
        State::Cancelled,
        moves::Evidence::None,
    )
    .await
}

pub(super) async fn cancel_destination(
    service: &Service,
    destination: &Record,
) -> Result<(), ErrorRecord> {
    if destination.state.terminal() {
        return Ok(());
    }
    if destination.binding.destination != service.host {
        let source = record(service, &destination.binding.id, Role::Source).await?;
        remote(
            service,
            &source,
            CommandId::InternalMoveAbort,
            json!({"abort":true}),
            None,
        )
        .await?;
        Ok(())
    } else {
        abort_local(service, destination).await
    }
}

pub(super) async fn recover_rollback_transition(
    service: &Service,
    mut source: Record,
    attempts: &[moves::Attempt],
) -> Result<Record, ErrorRecord> {
    if let Some(attempt) = pending_source(attempts)
        && matches!(
            attempt.step.to,
            State::RollingBack | State::RolledBack | State::Cancelled
        )
    {
        resolve_pure(service, &source, &attempt.step).await?;
        source = record(service, &source.binding.id, Role::Source).await?;
    }
    Ok(source)
}

pub(super) fn pending_source(attempts: &[moves::Attempt]) -> Option<&moves::Attempt> {
    attempts.iter().find(|attempt| {
        attempt.step.key.role == Role::Source
            && matches!(
                attempt.outcome,
                moves::Outcome::Intended | moves::Outcome::Unknown
            )
    })
}

pub(super) async fn reconcile_ended(
    service: &Service,
    context: &units::Context,
    guard: tokio::sync::MutexGuard<'_, ()>,
    mut source: Record,
    attempts: &[moves::Attempt],
) -> Result<(), ErrorRecord> {
    if source.state != State::RollingBack
        && let Some(attempt) = pending_source(attempts)
    {
        let _input;
        if attempt.step.to == State::Quiescing
            && matches!(attempt.step.evidence, moves::Evidence::GoPrepared { .. })
        {
            drop(guard);
            _input = context.move_input_gate.lock().await;
            let current = view(service, &source.binding.id).await?;
            if pending_source(&current.attempts).is_none_or(|a| a.step.key != attempt.step.key) {
                return Ok(());
            }
            Box::pin(deliver(service, &source, &attempt.step, true)).await?;
        }
        if attempt.step.to == State::Frozen {
            let launcher = context.launcher.clone();
            let binding = &source.binding;
            let saved =
                units::launch_record(service, &binding.unit, &binding.source_launch).await?;
            if tokio::task::spawn_blocking(move || launcher.root_gone_or_step_stopped(&saved))
                .await
                .map_err(|e| error("internal", e.to_string()))?
                .map_err(storage_error)?
            {
                return Box::pin(resolve_effect(service, attempt.clone(), true)).await;
            }
        } else if !matches!(
            attempt.step.to,
            State::Quiescing | State::Snapshotted | State::Committing
        ) {
            return Err(error("move_frozen", "unresolved source effect"));
        }
        let failed = Request::Resolve {
            key: attempt.step.key.clone(),
            driver: source.driver.clone(),
            outcome: moves::Outcome::Failed,
            failure: Some("destination aborted or expired".into()),
            evidence: Box::new(moves::Evidence::None),
        };
        let Reply::Attempt { attempt, .. } = moves::request(&service.writer, failed)
            .await
            .map_err(failure)?
        else {
            return Err(error("internal", "move outcome missing"));
        };
        source = attempt.record;
    }
    if matches!(source.state, State::Leased | State::Quiescing) {
        cancel_source(service, &source).await
    } else {
        rollback(service, &source).await
    }
}

pub(super) async fn rollback_destination_down(
    service: &Service,
    source: &Record,
    host: &str,
) -> Result<(), ErrorRecord> {
    if host != source.binding.destination || host == source.binding.source {
        return Err(error(
            "preflight_failed",
            "destination-down host must match the remote move destination",
        ));
    }
    if source.binding.source != service.host {
        return Err(error(
            "preflight_failed",
            "forced rollback must run on the source service",
        ));
    }
    let recovered = recover_rollback_transition(
        service,
        source.clone(),
        &view(service, &source.binding.id).await?.attempts,
    )
    .await?;
    let source = &recovered;
    if source.state == State::RolledBack {
        return if moves::rollback::forced(source) {
            Ok(())
        } else {
            Err(error(
                "preflight_failed",
                "move already rolled back without a destination-down fence",
            ))
        };
    }
    if source.state == State::RollingBack && moves::rollback::forced(source) {
        return rollback_launch(service, source).await;
    }
    if !matches!(
        source.state,
        State::Frozen | State::Snapshotted | State::Committing
    ) {
        return Err(error(
            "preflight_failed",
            "source retained state is unavailable for forced rollback",
        ));
    }
    if view(service, &source.binding.id)
        .await?
        .attempts
        .iter()
        .any(|attempt| {
            attempt.step.key.role == Role::Source
                && matches!(
                    attempt.outcome,
                    moves::Outcome::Intended | moves::Outcome::Unknown
                )
        })
    {
        return Err(error(
            "move_frozen",
            "unknown source effects require reconciliation before forced rollback",
        ));
    }
    pure_transition(
        service,
        source,
        moves::Phase::Freeze,
        State::RollingBack,
        moves::Evidence::ForcedDestinationDown { host: host.into() },
    )
    .await?;
    rollback_launch(
        service,
        &record(service, &source.binding.id, Role::Source).await?,
    )
    .await
}

pub(super) async fn reconcile_rollback(
    service: &Service,
    source: &Record,
) -> Result<(), ErrorRecord> {
    if !moves::rollback::pending(source) {
        return Ok(());
    }
    let Reply::Record(source) = moves::request(
        &service.writer,
        Request::Reconcile {
            id: source.binding.id.clone(),
        },
    )
    .await
    .map_err(failure)?
    else {
        return Err(error("internal", "rollback reconciliation record missing"));
    };
    if source.report["reconciliation"]["winner"] == source.binding.destination {
        reconcile_copy(service, &source).await?;
    }
    let source = record(service, &source.binding.id, Role::Source).await?;
    remote(
        service,
        &source,
        CommandId::InternalMoveReserve,
        json!({"reconcile":true}),
        None,
    )
    .await?;
    if source.report["reconciliation"]["winner"].is_string() {
        let salvage = source.report["reconciliation"]["salvage"]
            .as_str()
            .map(String::from);
        moves::request(
            &service.writer,
            Request::Reconciled {
                id: source.binding.id.clone(),
                role: Role::Source,
                salvage,
                stopped: source.report["reconciliation"]["stopped"] == true,
            },
        )
        .await
        .map_err(failure)?;
    }
    Ok(())
}

pub(super) async fn reconcile_copy(service: &Service, copy: &Record) -> Result<(), ErrorRecord> {
    if copy.report["reconciliation"]["status"] == "complete"
        || copy.report["reconciliation"]["stopped"] == true
    {
        return Ok(());
    }
    let source = record(service, &copy.binding.id, Role::Source).await?;
    let Some(winner) = source.report["reconciliation"]["winner"].as_str() else {
        return Ok(());
    };
    let losing = winner != service.host;
    let salvage = if losing {
        if !moves::rollback::quarantined(copy) {
            return Err(error("move_frozen", "losing copy is not fenced"));
        }
        let saved = unit(service, &copy.binding.unit).await?;
        let path = move_directory(
            service,
            &copy.binding.id,
            &format!(
                "salvage-{}",
                airship_engine::operations::random_hex(8).map_err(storage_error)?
            ),
        )?;
        let workspace = PathBuf::from(&saved.spec.cwd);
        let target = path.clone();
        tokio::task::spawn_blocking(move || {
            moves::workspace::snapshot(&workspace, &target).map_err(adapter_error)?;
            moves::workspace::load(&target).map_err(adapter_error)?;
            Ok::<_, ErrorRecord>(())
        })
        .await
        .map_err(|e| error("internal", e.to_string()))??;
        let launcher = service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "unit context unavailable"))?
            .launcher
            .clone();
        tokio::task::spawn_blocking(move || launcher.stop(&saved))
            .await
            .map_err(|e| error("internal", e.to_string()))?
            .map_err(storage_error)?;
        Some(path.display().to_string())
    } else {
        None
    };
    moves::request(
        &service.writer,
        Request::Reconciled {
            id: copy.binding.id.clone(),
            role: copy.role,
            salvage,
            stopped: losing,
        },
    )
    .await
    .map_err(failure)?;
    Ok(())
}

pub(super) async fn rollback(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    use moves::{Evidence, Phase};
    if source.state == State::RolledBack {
        return Ok(());
    }
    if matches!(source.state, State::Leased | State::Quiescing) {
        return Err(error(
            "preflight_failed",
            "move has not frozen; use move cancel",
        ));
    }
    let view = view(service, &source.binding.id).await?;
    if view.attempts.iter().any(|attempt| {
        attempt.step.key.role == Role::Source
            && matches!(
                attempt.outcome,
                moves::Outcome::Intended | moves::Outcome::Unknown
            )
    }) {
        return Err(error(
            "move_frozen",
            "unknown effects require reconciliation before rollback",
        ));
    }
    let destination = view
        .destination
        .ok_or_else(|| error("move_frozen", "destination record unavailable"))?;
    if matches!(
        destination.state,
        State::Verified | State::Live | State::Committed
    ) {
        return Err(error(
            "preflight_failed",
            "destination verified; finish the move instead of rolling back",
        ));
    }
    cancel_destination(service, &destination).await?;
    let destination = record(service, &source.binding.id, Role::Destination).await?;
    let evidence = if source.state == State::Committing {
        Evidence::Destination(moves::DestinationProof {
            binding: destination.binding.clone(),
            manifest_sha256: destination
                .manifest_sha256
                .clone()
                .ok_or_else(|| error("move_frozen", "manifest missing"))?,
            destination_revision: destination.revision,
            state: destination.state,
            process_stopped: true,
        })
    } else {
        Evidence::None
    };
    if source.state != State::RollingBack {
        pure_transition(service, source, Phase::Freeze, State::RollingBack, evidence).await?;
    }
    rollback_launch(
        service,
        &record(service, &source.binding.id, Role::Source).await?,
    )
    .await
}

pub(super) async fn rollback_launch(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    let launch = source.spec["launch_id"]
        .as_str()
        .ok_or_else(|| error("internal", "rollback launch identity missing"))?;
    let value = u128::from_str_radix(launch, 16)
        .map_err(|_| error("internal", "rollback launch identity invalid"))?
        ^ (1u128 << 127);
    let launch = format!("{value:032x}");
    launch_unit(service, source, &launch, true).await?;
    if source.spec["runner"] != true && source.spec["command"] != true {
        native(service, &unit(service, &source.binding.unit).await?, true).await?;
    }
    moves::request(
        &service.writer,
        Request::Decisions {
            id: source.binding.id.clone(),
            driver: source.driver.clone(),
            restore: true,
        },
    )
    .await
    .map_err(failure)?;
    pure_transition(
        service,
        source,
        moves::Phase::Finalize,
        State::RolledBack,
        moves::Evidence::Restored {
            launch: launch.clone(),
            receipt: format!("native-{launch}"),
        },
    )
    .await
}
