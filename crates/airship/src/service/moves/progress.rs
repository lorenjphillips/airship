use super::*;

async fn transition(
    service: &Service,
    current: &Record,
    phase: moves::Phase,
    to: State,
    evidence: moves::Evidence,
    launch: Option<String>,
) -> Result<(), ErrorRecord> {
    let step = moves::Step {
        key: moves::StepKey {
            move_id: current.binding.id.clone(),
            role: current.role,
            phase,
            phase_epoch: 1,
        },
        driver: current.driver.clone(),
        expected_revision: current.revision,
        to,
        launch_id: launch,
        evidence,
    };
    if current.role == Role::Destination && current.binding.destination != service.host {
        let source = record(service, &current.binding.id, Role::Source).await?;
        if phase == moves::Phase::Transfer {
            transfer(service, &source).await?;
        }
        remote(
            service,
            &source,
            phase_command(phase, current.role),
            json!({"step":step}),
            None,
        )
        .await?;
        return Ok(());
    }
    test_fault(service, &current.binding.id, phase, "before")?;
    let Reply::Attempt { attempt, replay } =
        moves::request(&service.writer, Request::Intent(Box::new(step)))
            .await
            .map_err(failure)?
    else {
        return Err(error("internal", "move intent reply missing"));
    };
    Box::pin(resolve_effect(service, *attempt, replay)).await
}

fn start_rejected(phase: moves::Phase, failure: &ErrorRecord) -> bool {
    use airship_protocol::errors::ExitKind;
    phase == moves::Phase::Start
        && matches!(
            failure.kind,
            ExitKind::Usage | ExitKind::NotFound | ExitKind::Refused | ExitKind::NoCapacity
        )
        && failure.code != "operation_outcome_unknown"
}

pub(super) async fn resolve_effect(
    service: &Service,
    attempt: moves::Attempt,
    replay: bool,
) -> Result<(), ErrorRecord> {
    let _input = if matches!(attempt.step.evidence, moves::Evidence::GoPrepared { .. })
        || attempt.step.key.phase == moves::Phase::Verify
    {
        Some(
            service
                .units
                .as_ref()
                .ok_or_else(|| error("internal", "unit context unavailable"))?
                .move_input_gate
                .lock()
                .await,
        )
    } else {
        None
    };
    let attempt = if _input.is_some() {
        Box::pin(view(service, &attempt.step.key.move_id))
            .await?
            .attempts
            .into_iter()
            .find(|current| current.step.key == attempt.step.key)
            .ok_or_else(|| error("internal", "move input step unavailable"))?
    } else {
        attempt
    };
    if attempt.outcome == moves::Outcome::Completed {
        return Ok(());
    }
    if attempt.outcome == moves::Outcome::Failed {
        return Err(error(
            "preflight_failed",
            attempt.failure.as_deref().unwrap_or("move step failed"),
        ));
    }
    let source = record(service, &attempt.step.key.move_id, Role::Source).await?;
    let destination = record(service, &attempt.step.key.move_id, Role::Destination).await?;
    let result = if attempt.step.key.phase == moves::Phase::Verify {
        Box::pin(verify_destination(
            service,
            &source,
            &destination,
            &attempt.step,
        ))
        .await
    } else {
        Box::pin(effect(
            service,
            &source,
            &destination,
            &attempt.step,
            replay,
        ))
        .await
    };
    let (outcome, evidence, message) = match &result {
        Ok(evidence) => (moves::Outcome::Completed, evidence.clone(), None),
        Err(failure) => {
            let rejected = start_rejected(attempt.step.key.phase, failure);
            (
                if matches!(
                    attempt.step.key.phase,
                    moves::Phase::Quiesce
                        | moves::Phase::Snapshot
                        | moves::Phase::Transfer
                        | moves::Phase::Prepare
                ) || attempt.step.key.phase == moves::Phase::Verify
                    && (failure.message.starts_with("resumed session is blocked")
                        || SystemClock.now().saturating_sub(destination.updated) > 60)
                    || rejected
                {
                    moves::Outcome::Failed
                } else {
                    moves::Outcome::Unknown
                },
                moves::Evidence::None,
                Some(
                    if rejected {
                        format!("start rejected ({}): {}", failure.code, failure.message)
                    } else {
                        landing::explained(&source, &failure.message)
                    }
                    .chars()
                    .take(4096)
                    .collect::<String>(),
                ),
            )
        }
    };
    let fault_id = attempt.step.key.move_id.clone();
    let fault_phase = attempt.step.key.phase;
    moves::request(
        &service.writer,
        Request::Resolve {
            key: attempt.step.key,
            driver: source.driver.clone(),
            outcome: outcome.clone(),
            failure: message,
            evidence: Box::new(evidence),
        },
    )
    .await
    .map_err(failure)?;
    if outcome == moves::Outcome::Failed
        && fault_phase == moves::Phase::Quiesce
        && matches!(source.state, State::Leased | State::Quiescing)
    {
        cancel_source(service, &record(service, &fault_id, Role::Source).await?).await?;
        cancel_destination(service, &destination).await?;
    }
    test_fault(service, &fault_id, fault_phase, "after")?;
    result.map(|_| ())
}

pub(super) async fn advance(service: &Service, id: &str) -> Result<(), ErrorRecord> {
    use moves::{Evidence, Phase};
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let _guard = context.gate.lock().await;
    let view = view(service, id).await?;
    let asked = view.quiesced();
    let source = view
        .source
        .ok_or_else(|| error("move_not_found", "source move record missing"))?;
    let source = if source.binding.source == service.host {
        recover_rollback_transition(service, source, &view.attempts).await?
    } else {
        source
    };
    if moves::rollback::forced(&source) {
        if source.binding.source == service.host {
            if source.state == State::RollingBack {
                return rollback_launch(service, &source).await;
            }
            if source.state == State::RolledBack {
                return reconcile_rollback(service, &source).await;
            }
        } else {
            return Ok(());
        }
    }
    if source.binding.source == service.host
        && source.failed_phase == Some(Phase::Quiesce)
        && matches!(
            source.state,
            State::Leased | State::Quiescing | State::Cancelled
        )
        && view
            .attempts
            .iter()
            .any(|attempt| attempt.outcome == moves::Outcome::Failed)
    {
        if source.state != State::Cancelled {
            cancel_source(service, &source).await?;
        }
        if let Some(destination) = view.destination.as_ref() {
            cancel_destination(service, destination).await?;
        }
        return Ok(());
    }
    if source.binding.source == service.host && source.report["transport"]["since"].is_number() {
        let since = source.report["transport"]["since"]
            .as_u64()
            .unwrap_or(SystemClock.now());
        let window = source.report["transport"]["window"].as_u64().unwrap_or(600);
        if airship_engine::awake::elapsed(since, SystemClock.now()) >= window
            && matches!(source.state, State::Frozen | State::Snapshotted)
        {
            let Reply::Record(restoring) = moves::request(
                &service.writer,
                Request::SelfHeal {
                    id: id.into(),
                    revision: source.revision,
                    stale_before: source.driver.beat,
                },
            )
            .await
            .map_err(failure)?
            else {
                return Err(error("internal", "transport rollback missing"));
            };
            return rollback_launch(service, &restoring).await;
        }
        if airship_engine::awake::elapsed(since, SystemClock.now()) >= window
            && matches!(source.state, State::Leased | State::Quiescing)
        {
            return cancel_source(service, &source).await;
        }
        if source.report["transport"]["next"]
            .as_u64()
            .is_some_and(|next| next > SystemClock.now())
        {
            return Ok(());
        }
    }
    let destination = match view.destination {
        Some(destination) => destination,
        None if !source.state.terminal() => {
            let saved: airship_engine::units::Unit =
                serde_json::from_value(source.spec["unit"].clone())
                    .map_err(|failure| error("internal", failure.to_string()))?;
            let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
                Some(&service.host),
                &std::env::var("USER").unwrap_or_default(),
                &service.home,
            )?;
            let host = &raw["hosts"][&service.host];
            let create = moves::Create {
                binding: source.binding.clone(),
                role: Role::Destination,
                driver: source.driver.clone(),
                spec: source.spec.clone(),
                report: source.report.clone(),
                expected_unit_revision: Some(saved.revision),
                destination_name: source.spec["request"]["arguments"]["rename"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .unwrap_or(&source.name)
                    .into(),
                weight: saved.spec.weight,
                slots: host["slots"].as_u64().unwrap_or(2),
                heavy_slots: host["heavy_slots"].as_u64().unwrap_or(1),
            };
            if source.binding.destination != service.host {
                remote(
                    service,
                    &source,
                    CommandId::InternalMoveReserve,
                    json!({"create":create}),
                    None,
                )
                .await?
            } else {
                match moves::request(&service.writer, Request::Create(Box::new(create)))
                    .await
                    .map_err(failure)?
                {
                    Reply::Record(record) => *record,
                    _ => return Err(error("internal", "destination recovery response missing")),
                }
            }
        }
        None => return Ok(()),
    };
    if ahead::pending(service, &source) {
        return Ok(());
    }
    let destination =
        if source.binding.source == service.host && source.binding.destination != service.host {
            remote(
                service,
                &source,
                CommandId::InternalMoveReserve,
                if same_move_driver(&source.driver, &destination.driver) {
                    json!({})
                } else {
                    json!({"claim":{"revision":destination.revision,"driver":source.driver}})
                },
                None,
            )
            .await?
        } else {
            destination
        };
    if source.binding.source == service.host
        && source.binding.destination == service.host
        && !destination.state.terminal()
        && !same_move_driver(&source.driver, &destination.driver)
    {
        moves::request(
            &service.writer,
            Request::Claim {
                id: id.into(),
                role: Role::Destination,
                expected_revision: destination.revision,
                driver: source.driver.clone(),
                take_over: true,
            },
        )
        .await
        .map_err(failure)?;
        return Ok(());
    }
    if source.binding.source == service.host && !source.state.terminal() {
        if source.state == State::RollingBack {
            return rollback(service, &source).await;
        }
        if destination.failed_phase == Some(Phase::Start)
            || destination.report["effect_outcome"] == "failed"
            || view
                .attempts
                .iter()
                .any(|attempt| attempt.outcome == moves::Outcome::Failed)
        {
            if matches!(source.state, State::Leased | State::Quiescing) {
                cancel_source(service, &source).await?;
                cancel_destination(service, &destination).await?;
                return Ok(());
            }
            if !matches!(
                destination.state,
                State::Verified | State::Live | State::Committed
            ) {
                return rollback(service, &source).await;
            }
        }
    }
    if destination.binding.destination == service.host
        && (destination.failed_phase == Some(Phase::Start)
            || destination.report["effect_outcome"] == "failed")
    {
        return Ok(());
    }
    if let Some(attempt) = view.attempts.into_iter().find(|attempt| {
        matches!(
            attempt.outcome,
            moves::Outcome::Intended | moves::Outcome::Unknown
        )
    }) {
        if matches!(attempt.step.evidence, Evidence::GoPrepared { .. })
            || attempt.step.key.phase == Phase::Verify
        {
            drop(_guard);
        }
        return Box::pin(resolve_effect(service, attempt, true)).await;
    }
    if destination.binding.destination == service.host
        && SystemClock.now().saturating_sub(source.driver.beat) < 120
        && !source.state.terminal()
        && destination
            .expires
            .is_some_and(|expires| expires < SystemClock.now().saturating_add(3600))
        && !destination.state.terminal()
    {
        moves::request(
            &service.writer,
            Request::Claim {
                id: id.into(),
                role: Role::Destination,
                expected_revision: destination.revision,
                driver: destination.driver.clone(),
                take_over: false,
            },
        )
        .await
        .map_err(failure)?;
        return Ok(());
    }
    if source.binding.source != service.host
        && source.state != State::Committing
        && source.state != State::Released
    {
        return Ok(());
    }
    match source.state {
        State::Leased => {
            let evidence = if source.spec["strategy"] == "handoff" {
                let saved = unit(service, &source.binding.unit).await?;
                let (_, _, ready) = native(service, &saved, false).await?;
                if !ready {
                    return wait_reason(service, &source, "waiting for idle before handoff").await;
                }
                transcript_evidence(service,&saved,format!("Prepare to move hosts. Write a concise handoff to {} with in-flight work, blockers, open decisions and exact next steps, then end your turn. Your transcript will travel with the handoff.",source.spec["handoff_path"].as_str().unwrap_or_default())).await?
            } else {
                Evidence::None
            };
            if matches!(evidence, Evidence::GoPrepared { .. }) {
                drop(_guard);
            }
            return transition(
                service,
                &source,
                Phase::Quiesce,
                State::Quiescing,
                evidence,
                None,
            )
            .await;
        }
        State::Quiescing => {
            if let Err(problem) = Box::pin(trust::ensure(service, &source, &destination)).await {
                wait_reason(service, &source, &problem.message).await?;
                return Err(problem);
            }
            if source.spec["strategy"] == "handoff" {
                let path = Path::new(
                    source.spec["handoff_path"]
                        .as_str()
                        .ok_or_else(|| error("internal", "handoff path missing"))?,
                );
                if handoff_stamp(path) == source.spec["handoff_before"] || !path.is_file() {
                    let asked = asked.unwrap_or(source.created);
                    if airship_engine::awake::elapsed(asked, SystemClock.now()) > 300 {
                        cancel_source(service, &source).await?;
                        cancel_destination(service, &destination).await?;
                        return Ok(());
                    }
                    return wait_reason(service, &source, "waiting for the handoff file").await;
                }
            }
            let saved = unit(service, &source.binding.unit).await?;
            let readiness = if source.spec["session_ref"]["id"].is_null() {
                empty_session(service, &saved).await
            } else {
                native(service, &saved, false).await
            };
            let (_, _, ready) = match readiness {
                Ok(ready) => ready,
                Err(failure) if failure.kind == airship_protocol::errors::ExitKind::NotReady => {
                    return wait_reason(service, &source, &failure.message).await;
                }
                Err(failure) => return Err(failure),
            };
            if !ready && source.spec["request"]["arguments"]["when"] != "now" {
                return wait_reason(service, &source, "waiting for turn end").await;
            }
            if let Err(problem) = ahead::sendable(service, &source, &saved.spec.cwd).await {
                return refuse_stop(service, &source, problem).await;
            }
            return transition(
                service,
                &source,
                Phase::Freeze,
                State::Frozen,
                Evidence::None,
                None,
            )
            .await;
        }
        State::Frozen => {
            return transition(
                service,
                &source,
                Phase::Snapshot,
                State::Snapshotted,
                Evidence::None,
                None,
            )
            .await;
        }
        State::Cancelled | State::RolledBack => return Ok(()),
        State::RollingBack => return rollback_launch(service, &source).await,
        _ => {}
    }
    if matches!(destination.state, State::Starting | State::Verified)
        && source.spec["runner"] != true
        && source.spec["command"] != true
    {
        drop(_guard);
    }
    Box::pin(advance_destination(service, id, source, destination)).await
}

pub(super) async fn advance_destination(
    service: &Service,
    id: &str,
    source: Record,
    destination: Record,
) -> Result<(), ErrorRecord> {
    use moves::{Evidence, Phase};
    match destination.state {
        State::Reserved if source.state == State::Snapshotted => {
            transition(
                service,
                &destination,
                Phase::Transfer,
                State::Staged,
                Evidence::None,
                None,
            )
            .await
        }
        State::Staged => {
            transition(
                service,
                &destination,
                Phase::Prepare,
                State::Prepared,
                Evidence::None,
                None,
            )
            .await
        }
        State::Prepared if source.state == State::Snapshotted => {
            transition(
                service,
                &source,
                Phase::Fence,
                State::Committing,
                Evidence::None,
                None,
            )
            .await
        }
        State::Prepared if source.state == State::Committing => {
            let fence = source
                .fence
                .ok_or_else(|| error("move_frozen", "source fence missing"))?;
            let launch = source.spec["launch_id"]
                .as_str()
                .ok_or_else(|| error("internal", "move launch identity missing"))?
                .to_owned();
            transition(
                service,
                &destination,
                Phase::Start,
                State::Starting,
                Evidence::Fence(fence),
                Some(launch),
            )
            .await
        }
        State::Starting if destination.binding.destination != service.host => Ok(()),
        State::Starting => {
            transition(
                service,
                &destination,
                Phase::Verify,
                State::Verified,
                Evidence::None,
                None,
            )
            .await
        }
        State::Verified if destination.binding.destination != service.host => Ok(()),
        State::Verified if source.spec["runner"] == true || source.spec["command"] == true => {
            let saved = unit(service, &source.binding.unit).await?;
            transition(
                service,
                &destination,
                Phase::Go,
                State::Live,
                Evidence::RunnerGoPrepared {
                    launch: saved.launch_id.clone(),
                    text: moves::options::continuation(
                        &source,
                        &saved.spec.cwd,
                        saved.spec.model.as_deref(),
                    ),
                },
                Some(saved.launch_id),
            )
            .await
        }
        State::Verified => {
            use std::os::unix::fs::MetadataExt;
            let saved = unit(service, &source.binding.unit).await?;
            let (reference, _, _) = native(service, &saved, true).await?;
            let path = reference
                .files
                .first()
                .ok_or_else(|| error("preflight_failed", "move transcript missing"))?;
            let path = reference.config.join(path);
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|failure| error("preflight_failed", failure.to_string()))?;
            let mut text =
                moves::options::continuation(&source, &saved.spec.cwd, saved.spec.model.as_deref());
            if source.spec["strategy"] == "handoff" {
                let bundle = artifact(service, id, "bundle")?;
                let handoff = moves::session::read(&bundle, Path::new("handoff.md"))
                    .map_err(adapter_error)?;
                text.push_str(&format!(
                    "\nContinue from this handoff:\n{}\nThe old transcript is retained at {}.",
                    String::from_utf8_lossy(&handoff),
                    service
                        .home
                        .join("units")
                        .join(&destination.name)
                        .join("moves")
                        .join(id)
                        .join("session")
                        .display()
                ));
            } else if source.spec["strategy"] == "fresh"
                && let Some(prompt) = source.spec["unit"]["spec"]["launch"]["prompt"].as_str()
            {
                text.push_str(&format!("\n{prompt}"));
            }
            let evidence = Evidence::GoPrepared {
                launch: saved.launch_id,
                session: saved
                    .session_id
                    .ok_or_else(|| error("preflight_failed", "move session missing"))?,
                source: airship_engine::delivery::Source {
                    path: path.display().to_string(),
                    device: metadata.dev(),
                    inode: metadata.ino(),
                    offset: metadata.len(),
                },
                text,
            };
            transition(
                service,
                &destination,
                Phase::Go,
                State::Live,
                evidence,
                None,
            )
            .await
        }
        State::Live
            if source.state == State::Committing && source.binding.source != service.host =>
        {
            Ok(())
        }
        State::Live if source.state == State::Committing => {
            let proof = moves::DestinationProof {
                binding: destination.binding.clone(),
                manifest_sha256: destination
                    .manifest_sha256
                    .clone()
                    .ok_or_else(|| error("move_frozen", "manifest missing"))?,
                destination_revision: destination.revision,
                state: destination.state,
                process_stopped: false,
            };
            transition(
                service,
                &source,
                Phase::Release,
                State::Released,
                Evidence::Destination(proof),
                None,
            )
            .await
        }
        State::Live if source.state == State::Released => {
            transition(
                service,
                &destination,
                Phase::Finalize,
                State::Committed,
                Evidence::None,
                None,
            )
            .await
        }
        State::Committed | State::Aborted | State::Expired => Ok(()),
        _ => Err(error(
            "move_frozen",
            "move records require explicit recovery",
        )),
    }
}

pub(in crate::service) async fn poll(service: &Service) -> Result<(), ErrorRecord> {
    let Reply::Records(records) =
        moves::request(&service.writer, Request::List { active_only: false })
            .await
            .map_err(failure)?
    else {
        return Err(error("internal", "unexpected move job list"));
    };
    let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
        Some(&service.host),
        "",
        &service.home,
    )?;
    cleanup::schedule(service, &records, &raw).await;
    let mut ids = std::collections::BTreeSet::new();
    for record in records {
        if record.role == Role::Destination
            && matches!(
                record.state,
                State::Reserved | State::Staged | State::Prepared
            )
            && record
                .expires
                .is_some_and(|expires| expires <= SystemClock.now())
        {
            if let Some(context) = &service.units {
                let _guard = context.gate.lock().await;
                let view = view(service, &record.binding.id).await?;
                if view.attempts.iter().any(|attempt| {
                    attempt.step.key.role == Role::Destination
                        && matches!(
                            attempt.outcome,
                            moves::Outcome::Intended | moves::Outcome::Unknown
                        )
                }) {
                    let _ = abort_local(service, &record).await;
                } else if Box::pin(trust::cleanup(service, &record)).await.is_ok() {
                    let _ = conversation::withdraw(service, &record).await;
                    let _ = pure_transition(
                        service,
                        &record,
                        moves::Phase::Finalize,
                        State::Expired,
                        moves::Evidence::None,
                    )
                    .await;
                }
            }
            continue;
        }
        if !record.state.terminal()
            || moves::rollback::pending(&record)
            || record.role == Role::Source
                && record.state == State::Cancelled
                && record.failed_phase == Some(moves::Phase::Quiesce)
                && view(service, &record.binding.id)
                    .await?
                    .destination
                    .is_some_and(|peer| !peer.state.terminal())
            || record.state == State::Released
                && view(service, &record.binding.id)
                    .await?
                    .destination
                    .is_some_and(|peer| peer.state != State::Committed)
        {
            ids.insert(record.binding.id);
        }
    }
    for id in ids.into_iter().take(16) {
        if let Ok(source) = record(service, &id, Role::Source).await
            && source.binding.source == service.host
            && matches!(source.state, State::Frozen | State::Snapshotted)
            && moves::rollback::abandoned(
                source.driver.beat,
                SystemClock.now(),
                raw["moves"]["self_heal_min"].as_u64().unwrap_or(30),
                airship_engine::awake::elapsed,
            )
        {
            if let Some(context) = &service.units {
                let _guard = context.gate.lock().await;
                if let Ok(Reply::Record(restoring)) = moves::request(
                    &service.writer,
                    Request::SelfHeal {
                        id: id.clone(),
                        revision: source.revision,
                        stale_before: source.driver.beat,
                    },
                )
                .await
                {
                    let _ = rollback_launch(service, &restoring).await;
                }
            }
            continue;
        }
        if let Err(failure) = Box::pin(advance(service, &id)).await
            && failure.kind == airship_protocol::errors::ExitKind::NotReady
            && !transport_problem(&failure)
        {
            let source = record(service, &id, Role::Source).await?;
            if source.binding.source == service.host
                && matches!(source.state, State::Leased | State::Quiescing)
            {
                wait_reason(service, &source, &failure.message).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_start_rejections_are_terminal_and_transport_faults_are_not() {
        let rejected = error("invalid_value", "pane");
        assert!(start_rejected(moves::Phase::Start, &rejected));
        assert!(start_rejected(
            moves::Phase::Start,
            &error("operator_only", "refused")
        ));
        assert!(!start_rejected(moves::Phase::Verify, &rejected));
        for code in ["internal", "unreachable", "operation_outcome_unknown"] {
            assert!(!start_rejected(moves::Phase::Start, &error(code, "fault")));
        }
    }
}
