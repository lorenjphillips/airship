use super::*;

pub(in crate::service) async fn health(
    service: &Service,
    fast: bool,
    dry_run: bool,
) -> Result<Value, ErrorRecord> {
    let Ok(mut tick) = service.tick_gate.try_lock() else {
        return Ok(json!({"host":service.host,"fast":fast,"skipped":true,"actions":[]}));
    };
    if !dry_run {
        boxed(|| super::super::observations::poll(service)).await?;
        boxed(|| units::reconcile(service)).await?;
        boxed(|| delivery::reconcile_all(service)).await?;
        boxed(|| delivery::poll(service)).await?;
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
        .iter()
        .filter(|unit| unit.closed.is_none())
        .cloned()
    {
        let original = state(service, &unit.id).await?;
        let mut public = engine_units::public_unit(&unit);
        super::super::moves::decorate(service, &unit, &mut public).await?;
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
        let (mut action, mut next) =
            airship_engine::tick::plan(&unit, &original, dead, moving, now(), fast, policy);
        let target = format!("{}:{}", unit.host, unit.name);
        actions.push(json!({"unit":target,"step":"health","result":action,"dry_run":dry_run}));
        if dry_run || moving {
            continue;
        }
        if original.refresh.is_some() {
            if let Err(failure) = boxed(|| refresh_pass(service, &unit)).await {
                actions.push(
                    json!({"unit":target,"step":"refresh","result":"failed","error":failure}),
                );
            }
            continue;
        }
        if runners::interrupted(service, &unit).await? {
            match runners::record_published(service, &unit).await {
                Ok(true) => continue,
                Ok(false) if original.disabled => {}
                Ok(false) => {
                    (action, next) = airship_engine::tick::resume(&unit, next, now(), policy);
                    actions.push(json!({"unit":target,"step":"resume","result":action}));
                }
                Err(failure) => actions
                    .push(json!({"unit":target,"step":"finish","result":"failed","error":failure})),
            }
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
                .is_some_and(|adapter| {
                    adapter.refresh_mode() == "handoff" && adapter.refresh_unavailable().is_none()
                })
        {
            let projection = super::super::observations::projection(service, &unit).await?;
            if unit
                .spec
                .inputs
                .context_limit(projection.data["ctx_window"].as_u64())
                .zip(airship_engine::observations::context_tokens(
                    &projection.data,
                ))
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
                let key = airship_protocol::ipc::RequestKey {
                    random: key.random,
                    issued_at: key.issued_at,
                };
                match boxed(|| refresh(service, &mut caller, &invocation, Some(key))).await {
                    Ok((_, receipt)) => {
                        if let Some(operation) = receipt.and_then(|receipt| receipt.delivery) {
                            boxed(|| delivery::run_job(service, &operation)).await?;
                        }
                    }
                    Err(failure) => actions.push(
                        json!({"unit":target,"step":"refresh","result":"failed","error":failure}),
                    ),
                }
            }
        }
        if action == airship_engine::tick::Action::Restart
            && let Err(error) = boxed(|| restart(service, &target)).await
        {
            actions.push(json!({"unit":target,"step":"restart","result":"failed","error":error}));
        }
    }
    if !fast {
        let scope = if dry_run {
            framework_jobs::Scope::Plan
        } else {
            framework_jobs::Scope::Every
        };
        let retry =
            boxed(|| framework_pass(service, scope, &mut actions, &mut tick.forwarding)).await?;
        if !dry_run {
            tick.schedule.retry(retry);
        }
    }
    if !dry_run && !fast {
        retire_aliases(service).await?;
        upload_retention(service).await?;
        boxed(|| super::super::moves::poll(service)).await?;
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
        if let Some(scan) = schedule_watched_notifications(service).await {
            scan.await
                .map_err(|_| error("internal", "foreign notification scan stopped"))??;
        }
        boxed(|| notification_channels(service)).await?;
    }
    Ok(json!({"host":service.host,"fast":fast,"actions":actions}))
}

async fn restart(service: &Service, target: &str) -> Result<(), ErrorRecord> {
    let mut caller = service_caller(service)?;
    let key = RequestKey::generate(now()).map_err(failure)?;
    let (_, receipt) = units::dispatch(
        service,
        &mut caller,
        &units::lanes::targeting(CommandId::Restart, target),
        Some(airship_protocol::ipc::RequestKey {
            random: key.random,
            issued_at: key.issued_at,
        }),
    )
    .await?;
    if let Some(operation) = receipt.and_then(|receipt| receipt.job) {
        arm_unit_job(service, &operation).await?;
        boxed(|| units::run_job(service, &operation)).await?;
    }
    Ok(())
}

pub(in crate::service) async fn notification_status(
    service: &Service,
) -> Result<Value, ErrorRecord> {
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
