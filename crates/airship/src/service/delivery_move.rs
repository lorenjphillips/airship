use super::*;
use airship_engine::moves::{Evidence as MoveEvidence, Step};

pub(in crate::service) async fn move_trust(
    service: &Service,
    unit: &Unit,
    step: &Step,
) -> Result<(), ErrorRecord> {
    let trust = delivery::controls::MoveTrust {
        key: step.key.clone(),
        driver: step.driver.clone(),
        revision: step.expected_revision,
        directory: unit.spec.cwd.clone().into(),
        policy_revision: None,
    };
    let (_, frame, observed, _) =
        Box::pin(control_frame_scoped(service, unit, Some(&trust))).await?;
    let Reply::Result(prior) = request(
        service,
        Request::Control(delivery::controls::Request::MoveFind(
            step.key.move_id.clone(),
        )),
    )
    .await?
    else {
        return Err(error("internal", "move trust lookup unavailable"));
    };
    let runtime = adapter(service, unit)?;
    let now = SystemClock.now() as i64;
    if prior.is_null()
        && observed.blocked.is_some()
        && let Some(problem) = runtime.sign_in_blocked(&frame, now)
    {
        return Err(error(&problem.code, problem.message));
    }
    let blocked = observed
        .blocked
        .as_ref()
        .filter(|blocked| blocked.kind != "login" || runtime.move_blocked(&frame, now).is_some());
    let (choice, fingerprint) = if !prior.is_null() {
        let prior: delivery::controls::Step = serde_json::from_value(prior)
            .map_err(|_| error("internal", "move trust receipt invalid"))?;
        (prior.choice, prior.fingerprint)
    } else if let Some(blocked) = blocked {
        if blocked.kind != "trust" {
            return Err(error(
                "preflight_failed",
                format!("resumed session is blocked by {}", blocked.kind),
            ));
        }
        let choice = runtime.move_trust_choice(&frame, &trust.directory).ok_or_else(|| error("busy", "destination trust path or selection is unverified; waiting for a complete frame without sending a key"))?;
        (Some(choice), blocked.fingerprint.clone())
    } else {
        return Ok(());
    };
    Box::pin(run_control_scoped(
        service,
        &unit.operation_id,
        unit,
        "dialog",
        choice,
        &fingerprint,
        Some(&trust),
    ))
    .await
    .map(|_| ())
    .map_err(|failure| {
        error(
            "preflight_failed",
            format!("resumed session is blocked by trust; {}", failure.message),
        )
    })
}

pub(in crate::service) async fn move_continuation(
    service: &Service,
    unit_id: &str,
    step: &Step,
    replay: bool,
) -> Result<MoveEvidence, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let MoveEvidence::GoPrepared {
        launch,
        session,
        source: baseline,
        text,
    } = &step.evidence
    else {
        return Err(error("internal", "move input baseline missing"));
    };
    let mut saved = find_unit(service, unit_id).await?;
    if saved.launch_id != *launch || saved.session_id.as_ref() != Some(session) {
        return Err(error("move_frozen", "move input launch identity changed"));
    }
    let root = units::snapshot(service)
        .await?
        .launches
        .iter()
        .find(|row| row.id == saved.launch_id)
        .cloned()
        .and_then(|row| row.root)
        .ok_or_else(|| error("move_frozen", "move input launch root unavailable"))?
        .managed()
        .map_err(storage_error)?;
    let server = super::super::session_cmds::server(service, &saved).await?;
    let owner = saved.clone();
    tokio::task::spawn_blocking(move || {
        server.own(
            owner.pane.as_deref().unwrap_or_default(),
            &owner.name,
            &owner.launch_id,
            root.process,
        )
    })
    .await
    .map_err(|_| error("internal", "move input ownership worker failed"))?
    .map_err(|_| {
        error(
            "move_frozen",
            "move input pane or process ownership changed",
        )
    })?;
    let Reply::Attempt(mut active) =
        request(service, Request::MoveAttempt(step.key.clone())).await?
    else {
        return Err(error("internal", "move input lookup unavailable"));
    };
    let mut diagnostic = "Move continuation receipt is unknown; input will not be replayed. The verified destination conversation is usable; inspect Terminal before continuing.".to_owned();
    if !replay && active.is_none() {
        let until = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let guard = context.gate.lock().await;
            saved = find_unit(service, unit_id).await?;
            if saved.launch_id != *launch || saved.session_id.as_ref() != Some(session) {
                return Err(error("move_frozen", "move input launch identity changed"));
            }
            let projection = observations::projection(service, &saved).await?;
            let mut intent = prepare_intent(
                service,
                &saved,
                &projection,
                "terminal",
                None,
                Some(text.clone()),
                vec![],
            )
            .await?;
            intent.source = Some(baseline.clone());
            let admitted = request(
                service,
                Request::MoveIntent {
                    step: Box::new(step.clone()),
                    intent: Box::new(intent),
                },
            )
            .await;
            drop(guard);
            match admitted {
                Ok(Reply::Attempt(Some(attempt))) => {
                    input(service, &saved, &projection, &attempt).await?;
                    active = Some(attempt);
                    break;
                }
                Ok(Reply::Attempt(None)) if tokio::time::Instant::now() < until => {
                    observations::request_input_observation(service, &saved)?;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Ok(Reply::Attempt(None)) => {
                    diagnostic = "Move continuation was not attempted because input readiness remained unavailable. The verified destination conversation is usable.".into();
                    break;
                }
                Err(failure) => {
                    diagnostic = format!(
                        "Move continuation was not attempted: {}. The verified destination conversation is usable.",
                        failure.message
                    );
                    break;
                }
                _ => return Err(error("internal", "move input intent reply unavailable")),
            }
        }
    }
    if let Some(attempt) = &active {
        if replay && attempt.input_stage == Some(delivery::InputStage::Reserved) {
            request(
                service,
                Request::NoInputEffect {
                    attempt: attempt.id.clone(),
                    reason:
                        "Move input worker ended before paste; continuation will not be replayed"
                            .into(),
                },
            )
            .await?;
        }
        let until = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            reconcile(service, &saved).await?;
            if let Reply::Receipt(Some(receipt)) =
                request(service, Request::Receipt(attempt.id.clone())).await?
            {
                return Ok(MoveEvidence::Continuation {
                    launch: launch.clone(),
                    session: session.clone(),
                    attempt: Some(attempt.id.clone()),
                    receipt: Some(receipt),
                    reason: None,
                });
            }
            if tokio::time::Instant::now() >= until {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if let Reply::Attempt(Some(current)) =
            request(service, Request::MoveAttempt(step.key.clone())).await?
            && let Some(reason) = current.receipt_diagnostic
        {
            diagnostic = if reason.starts_with("Move continuation") {
                reason
            } else {
                format!(
                    "Move continuation: {reason}. Input will not be replayed; inspect the usable destination conversation before continuing."
                )
            };
        }
        while diagnostic.len() > 4096 {
            let _ = diagnostic.pop();
        }
        request(
            service,
            Request::ReceiptIssue {
                attempt: attempt.id.clone(),
                reason: diagnostic.clone(),
                terminal: true,
            },
        )
        .await?;
        if let Reply::Receipt(Some(receipt)) =
            request(service, Request::Receipt(attempt.id.clone())).await?
        {
            return Ok(MoveEvidence::Continuation {
                launch: launch.clone(),
                session: session.clone(),
                attempt: Some(attempt.id.clone()),
                receipt: Some(receipt),
                reason: None,
            });
        }
    }
    while diagnostic.len() > 4096 {
        let _ = diagnostic.pop();
    }
    Ok(MoveEvidence::Continuation {
        launch: launch.clone(),
        session: session.clone(),
        attempt: active.map(|attempt| attempt.id),
        receipt: None,
        reason: Some(diagnostic),
    })
}
