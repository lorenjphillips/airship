use super::*;

pub(super) async fn unused_native_session(
    service: &Service,
    unit: &units::Unit,
) -> Result<(), ErrorRecord> {
    let session = unit.session_id.clone();
    let adapter = *service
        .units
        .as_ref()
        .and_then(|context| context.read_adapters.get(&unit.spec.runtime))
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?;
    let config = adapter.config_home(&unit.spec.launch.env);
    let cwd = std::path::PathBuf::from(&unit.spec.cwd);
    let started = unit.started;
    let absent = tokio::task::spawn_blocking(move || {
        adapter.session_uncreated(&config, session.as_deref(), &cwd, started)
    })
    .await
    .map_err(|_| error("internal", "native conversation check failed"))?
    .map_err(unit_error)?;
    if !absent {
        return Err(error(
            "busy",
            "A native conversation may already exist; wait for exact session observation before restarting. Pending input is preserved.",
        ));
    }
    Ok(())
}

async fn phase(
    service: &Service,
    operation: &str,
    from: &str,
    phase: &str,
) -> Result<(), ErrorRecord> {
    units::request(
        &service.writer,
        Request::JobPhase {
            operation: operation.into(),
            from: from.into(),
            phase: phase.into(),
        },
    )
    .await
    .map_err(unit_error)?;
    Ok(())
}

pub(super) fn runnable(job: &units::Job, units: &[units::Unit]) -> bool {
    !["accepted", "finished", "cancelled"].contains(&job.phase.as_str())
        && units.iter().any(|unit| {
            unit.id == job.unit
                && unit.operation_id == job.operation
                && (unit.closed.is_none() || job.command == "close")
        })
}

pub async fn run_job(service: &Service, operation: &str) -> Result<Value, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let outcome = match super::lanes::remote_pass(service, operation).await {
        Ok(()) => {
            let _guard = context.gate.lock().await;
            execute_job(service, operation).await
        }
        Err(failure) => Err(failure),
    };
    outcome.map_err(|failure| {
        let mut unknown=error("operation_outcome_unknown",failure.message);
        unknown.details=json!({"operation_id":operation,"inspect":format!("airship operation show {operation}"),"cause":failure.code});
        unknown
    })
}

pub(in crate::service) async fn execute_job(
    service: &Service,
    operation: &str,
) -> Result<Value, ErrorRecord> {
    attempt(service, operation, &mut BTreeSet::new()).await
}

pub(super) async fn attempt(
    service: &Service,
    operation: &str,
    attempted: &mut BTreeSet<String>,
) -> Result<Value, ErrorRecord> {
    if !attempted.insert(operation.to_owned()) {
        return Err(error("busy", "waiting for the next reconciliation pass"));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    if context.pace()?.deferred(operation) {
        return Err(error("busy", "waiting for the scheduled unit job retry"));
    }
    let saved = match snapshot(service).await {
        Ok(saved) => saved,
        Err(failure) => {
            context.pace()?.record(operation, Some(&failure));
            return Err(failure);
        }
    };
    let Some(job) = saved
        .jobs
        .iter()
        .find(|job| {
            job.operation == operation && !matches!(job.phase.as_str(), "finished" | "cancelled")
        })
        .cloned()
    else {
        let reply = units::request(
            &service.writer,
            Request::JobResult {
                operation: operation.into(),
            },
        )
        .await
        .map_err(unit_error)?;
        if matches!(reply, Reply::Complete { .. } | Reply::JobCancelled) {
            context.pace()?.record(operation, None);
        }
        return match reply {
            Reply::Complete { result, .. } => Ok(result),
            Reply::JobCancelled => Err(error("busy", "unit job was retired before it finished")),
            _ => Err(error("internal", "unit job missing")),
        };
    };
    if job.phase == "accepted" {
        return Err(error("busy", "operation awaits acceptance delivery"));
    }
    if !runnable(&job, &saved.units) {
        units::request(&service.writer, Request::RetireJobs)
            .await
            .map_err(unit_error)?;
        return Err(error("busy", "unit job generation changed"));
    }
    let unit = saved
        .units
        .iter()
        .find(|unit| unit.id == job.unit && unit.operation_id == operation)
        .cloned()
        .ok_or_else(|| error("busy", "unit job generation changed"))?;
    let result = execute(service, context, job, unit, attempted).await;
    context.pace()?.record(operation, result.as_ref().err());
    result
}

async fn execute(
    service: &Service,
    context: &Context,
    mut job: units::Job,
    mut unit: units::Unit,
    attempted: &mut BTreeSet<String>,
) -> Result<Value, ErrorRecord> {
    let operation = job.operation.as_str();
    let stops = matches!(job.command.as_str(), "stop" | "close");
    let mut lanes = Value::Null;
    if stops {
        super::super::runners::forget_interruption(service, &unit)?;
        lanes = super::lanes::stop(service, operation, &unit, attempted).await?;
    }
    if job.phase == "ready" {
        if matches!(job.command.as_str(), "start" | "restart") {
            let runtime = context
                .runtimes
                .get(&job.spec.runtime)
                .or_else(|| {
                    job.spec
                        .runner
                        .as_ref()
                        .and_then(|_| context.runtimes.values().next())
                })
                .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?
                .clone();
            let limits = serde_json::to_value(&job.spec.inputs)
                .map_err(|_| error("internal", "launch inputs serialization failed"))?;
            let runtime = ConfiguredRuntime { runtime, limits };
            let paths = context.launcher.paths.clone();
            let name = unit.name.clone();
            let saved = job.clone();
            tokio::task::spawn_blocking(move || {
                Prepared::build(
                    &paths,
                    &name,
                    &saved.unit,
                    &saved.launch,
                    &saved.spec,
                    &runtime,
                    (saved.command == "restart" && saved.spec.runner.is_some())
                        || saved.spec.launch.resume_id.is_some(),
                )
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))?
            .map_err(unit_error)?;
        }
        if job.command == "restart"
            && super::super::session_cmds::state(service, &unit.id)
                .await?
                .adoption
                .is_some()
            && job.spec.tags.get("adoption_force").map(String::as_str) != Some("true")
        {
            super::super::session_cmds::reparent_ready(service, &unit).await?;
        }
        phase(service, operation, "ready", "prepared").await?;
        job.phase = "prepared".into();
    }
    if job.phase == "prepared"
        && (stops || (job.command == "restart" && unit.launch_id != job.launch))
    {
        phase(service, operation, "prepared", "stopping").await?;
        job.phase = "stopping".into();
    }
    if job.phase == "stopping"
        && !matches!(
            (job.command.as_str(), unit.phase.as_str()),
            ("close", "closed") | ("stop", "stopped")
        )
    {
        let launcher = context.launcher.clone();
        let saved = unit.clone();
        let close = job.command == "close";
        tokio::task::spawn_blocking(move || {
            if close {
                launcher.close(&saved)
            } else {
                launcher.stop(&saved)
            }
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?
        .map_err(unit_error)?;
        if job.command == "restart" {
            super::accounts::carry_stopped(service, &unit, &job.spec).await?;
            if job.spec.launch.resume_id.is_none()
                && job.spec.runner.is_none()
                && !units::plain::is_plain(&job.spec)
            {
                if !units::conversation::state(&service.writer, &unit.id, &unit.launch_id)
                    .await
                    .map_err(unit_error)?
                    .unused_launch()
                {
                    return Err(error(
                        "busy",
                        "Input or native history appeared before restart; the original conversation and queue are preserved",
                    ));
                }
                unused_native_session(service, &unit).await?;
            }
            units::request(
                &service.writer,
                Request::Replace {
                    unit: unit.id.clone(),
                    operation: operation.into(),
                    launch: job.launch.clone(),
                    permissions: job.spec.permissions.clone(),
                },
            )
            .await
            .map_err(unit_error)?;
            unit.launch_id = job.launch.clone();
            unit.spec = job.spec.clone();
            unit.pane = snapshot(service)
                .await?
                .units
                .iter()
                .find(|saved| saved.id == unit.id)
                .cloned()
                .and_then(|saved| saved.pane);
            job.phase = "prepared".into();
        }
    }
    if matches!(job.command.as_str(), "start" | "restart") {
        if job.phase == "prepared" {
            phase(service, operation, "prepared", "dispatching").await?;
            let stored = snapshot(service)
                .await?
                .launches
                .iter()
                .find(|launch| launch.id == unit.launch_id)
                .cloned()
                .ok_or_else(|| error("internal", "launch missing"))?;
            let prepared = Prepared::restore(&context.launcher.paths, &unit.name, &unit.launch_id)
                .map_err(unit_error)?;
            let launcher = context.launcher.clone();
            let saved = unit.clone();
            tokio::task::spawn_blocking(move || launcher.spawn(&saved, &stored, prepared))
                .await
                .map_err(|failure| error("internal", failure.to_string()))?
                .map_err(unit_error)?;
        } else {
            let launcher = context.launcher.clone();
            tokio::task::spawn_blocking(move || launcher.reconcile())
                .await
                .map_err(|failure| error("internal", failure.to_string()))?
                .map_err(unit_error)?;
        }
    }
    let current = snapshot(service).await?;
    let unit = current
        .units
        .iter()
        .find(|unit| unit.id == job.unit)
        .ok_or_else(|| error("internal", "unit missing"))?;
    if job.command == "restart"
        && unit.phase == "live"
        && unit.launch_id == job.launch
        && let Some(pending) = super::super::observations::policy::pending(service, &unit.id)
            .await?
            .filter(|pending| {
                pending.armed
                    && pending.spec.model == job.spec.model
                    && pending.spec.effort == job.spec.effort
                    && pending.spec.launch.provider == job.spec.launch.provider
            })
    {
        airship_engine::observations::request(
            &service.writer,
            airship_engine::observations::Request::Policy(
                airship_engine::observations::policy::Request::Applied {
                    unit: unit.id.clone(),
                    key: pending.key.random,
                    launch: unit.launch_id.clone(),
                },
            ),
        )
        .await
        .map_err(storage_error)?;
    }
    let mut result = match job.command.as_str() {
        "start" if unit.phase == "live" => units::start_result(unit),
        "restart" if unit.phase == "live" && unit.launch_id == job.launch => {
            json!({"unit":format!("{}:{}",unit.host,unit.name),"session_id":unit.session_id,"resumed":job.spec.launch.resume_id.is_some()})
        }
        "stop" | "close"
            if unit.phase
                == if job.command == "close" {
                    "closed"
                } else {
                    "stopped"
                } =>
        {
            let request = Request::JobHistory {
                operation: operation.into(),
            };
            let Reply::JobHistory(history) = units::request(&service.writer, request)
                .await
                .map_err(unit_error)?
            else {
                return Err(error("internal", "unexpected unit history reply"));
            };
            if job.command == "close" {
                json!({"history":history})
            } else {
                json!({"unit":format!("{}:{}",unit.host,unit.name),"history_id":history["id"]})
            }
        }
        _ => return Err(error("busy", "unit effect remains unconfirmed")),
    };
    if job.command == "close" || stops && super::lanes::may_own_lanes(unit) {
        super::lanes::reap(service, &job, &unit.id, &mut lanes, attempted).await?;
    }
    for (key, value) in lanes.as_object().into_iter().flatten() {
        if value.as_array().is_some_and(|rows| !rows.is_empty()) {
            result[key] = value.clone();
        }
    }
    units::request(
        &service.writer,
        Request::Complete {
            unit: unit.id.clone(),
            operation: operation.into(),
            command: job.command,
            result: result.clone(),
        },
    )
    .await
    .map_err(unit_error)?;
    if stops {
        let _ = context.lane_passes.finish(operation);
    }
    if unit.phase == "live" {
        let _ = super::super::observations::request_input_observation(service, unit);
    }
    Ok(result)
}
