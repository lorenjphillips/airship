use super::*;
use airship_engine::{
    observations::policy::{self, Pending},
    units,
};

pub async fn pending(service: &Service, unit: &str) -> Result<Option<Box<Pending>>, ErrorRecord> {
    match observations::request(
        &service.writer,
        Request::Policy(policy::Request::Read(unit.into())),
    )
    .await
    .map_err(storage_error)?
    {
        Reply::Policy(policy::Reply::Pending(pending)) => Ok(pending),
        _ => Err(error("internal", "unexpected pending policy reply")),
    }
}
pub async fn queue(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot change unit policy",
        ));
    }
    let mut backoff = super::super::retry::Backoff::mutation();
    loop {
        match attempt(service, caller, invocation, key.clone()).await? {
            Ok(queued) => return Ok(queued),
            Err(failure) => {
                if !backoff.again(&failure).await {
                    return Err(super::super::retry::conflict(failure));
                }
            }
        }
    }
}
async fn attempt(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> Result<storage::Result<(Value, Option<Receipt>)>, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let _guard = context.gate.lock().await;
    let policy_revision = super::super::framework::policy(service).await?;
    let name = text(invocation, "target")
        .strip_prefix(&format!("{}:", service.host))
        .unwrap_or(text(invocation, "target"));
    let snapshot = super::super::units::snapshot(service).await?;
    let unit = units::resolve_target(&snapshot.units, name)
        .filter(|unit| unit.closed.is_none())
        .ok_or_else(|| error("unit_not_found", "unit was not found"))?;
    if !unit.accepts_change(&invocation.arguments) {
        return Err(super::super::units::live_conversation_changed());
    }
    let pending = pending(service, &unit.id)
        .await?
        .filter(|pending| pending.outstanding());
    let key = key.ok_or_else(|| error("bad_args", "policy change requires a request key"))?;
    let key = RequestKey {
        random: key.random,
        issued_at: key.issued_at,
    };
    let payload = serde_json::to_value(invocation)
        .map_err(|_| error("internal", "policy serialization failed"))?;
    if pending.is_some() && units::change_is_guarded(&invocation.arguments) {
        let replay = units::request(
            &service.writer,
            units::Request::Replay {
                authorization: Authorization::for_caller(caller, false, None)
                    .map_err(storage_error)?
                    .at_policy(policy_revision),
                generation: service.generation.clone(),
                key: key.clone(),
                command: "set".into(),
                payload: payload.clone(),
            },
        )
        .await
        .map_err(storage_error)?;
        return match replay {
            units::Reply::Complete {
                operation_id,
                result,
            } => {
                let mut receipt = super::super::units::receipt(service, operation_id).await?;
                receipt.policy = Some((unit.id.clone(), key.random));
                Ok(Ok((result, Some(receipt))))
            }
            units::Reply::Missing => Err(error(
                "busy",
                "Review pending settings before changing them.",
            )),
            _ => Err(error("internal", "unexpected policy replay reply")),
        };
    }
    let mut spec = pending
        .map(|pending| pending.spec)
        .unwrap_or_else(|| unit.spec.clone());
    spec.launch.prompt = None;
    if let Some(model) = invocation.arguments.get("model").and_then(Value::as_str) {
        spec.model = Some(model.into());
        spec.launch.model = Some(model.into());
    }
    if let Some(effort) = invocation.arguments.get("effort").and_then(Value::as_str) {
        spec.effort = Some(effort.into());
        spec.launch.effort = Some(effort.into());
    }
    let projection = projection(service, unit).await?;
    if !["model", "effort", "ctx_limit", "provider"]
        .iter()
        .any(|field| invocation.arguments.contains_key(*field))
    {
        return Err(error(
            "invalid_value",
            "a model, effort, context limit or provider is required",
        ));
    }
    use airship_engine::config::models::{self, Limit};
    let adapter = context.read_adapters.get(&spec.runtime).cloned();
    let context_limit = if let Some(percent) = spec
        .inputs
        .ctx_limit_source
        .as_deref()
        .and_then(|source| source.strip_prefix("derived:"))
    {
        Some(Limit::parse(percent)?)
    } else {
        spec.inputs.ctx_limit.map(Limit::Tokens)
    };
    let saved = models::Saved {
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        model_source: spec
            .inputs
            .model_source
            .clone()
            .unwrap_or_else(|| "default".into()),
        effort_source: spec
            .inputs
            .effort_source
            .clone()
            .unwrap_or_else(|| "default".into()),
        context: context_limit,
        context_source: spec.inputs.ctx_limit_source.clone(),
    };
    let overrides = models::Overrides {
        model: invocation
            .arguments
            .get("model")
            .and_then(Value::as_str)
            .map(String::from),
        effort: invocation
            .arguments
            .get("effort")
            .and_then(Value::as_str)
            .map(String::from),
        context: invocation
            .arguments
            .get("ctx_limit")
            .and_then(Value::as_str)
            .map(Limit::parse)
            .transpose()?,
        environment_context: None,
    };
    use airship_engine::runtimes::providers;
    if let Some(id) = invocation.arguments.get("provider").and_then(Value::as_str)
        && spec.launch.provider_id() != Some(id).filter(|id| !id.is_empty())
    {
        spec.launch.provider = if id.is_empty() {
            None
        } else {
            let config = airship_engine::config::document::Document::load(&service.home)?
                .resolved(Some(&service.host), "", &service.home)?;
            Some(providers::launch_metadata(&config, adapter, id)?)
        };
    }
    let current_provider = unit.spec.launch.provider_id();
    let provider = spec.launch.provider_id();
    let custom_provider = provider.is_some();
    let same_model = spec.model == unit.spec.model && provider == current_provider;
    let mut raw = super::super::units::raw_config(&service.home)?;
    if custom_provider {
        if let Some(runtime) = raw["models"][&spec.runtime].as_object_mut() {
            runtime.remove("windows");
        }
        if let Some(runtime) = raw["hosts"][&service.host]["models"][&spec.runtime].as_object_mut()
        {
            runtime.remove("windows");
        }
    }
    if same_model {
        spec.launch.inherit_context_observation(&unit.spec.launch);
    } else if custom_provider
        || current_provider.is_some()
        || spec
            .launch
            .env
            .contains_key("AIRSHIP_CONTEXT_OBSERVATION_RESET")
    {
        let alias_collision = current_provider
            .zip(provider)
            .is_some_and(|(old, new)| old != new && old.replace('-', "_") == new.replace('-', "_"));
        let identity = json!({"model":spec.model,"provider":provider,"provider_alias_collision":alias_collision});
        spec.launch.env.remove("AIRSHIP_OBSERVED_CONTEXT_WINDOW");
        spec.launch.env.insert(
            "AIRSHIP_CONTEXT_OBSERVATION_RESET".into(),
            identity.to_string(),
        );
    }
    let efforts = spec.effort.clone().into_iter().collect::<Vec<_>>();
    let request = models::Request {
        config: &raw,
        host: &service.host,
        runtime: &spec.runtime,
        role: &spec.role,
        tier: spec.tier.as_deref(),
        framework_tier: None,
        overrides: &overrides,
        saved: Some(&saved),
        moving: false,
        policy: models::RuntimePolicy {
            efforts: &efforts,
            default_percent: None,
            window: if same_model {
                projection.data["ctx_window"].as_u64()
            } else {
                None
            },
            window_source: if same_model {
                projection.data["window_source"]
                    .as_str()
                    .unwrap_or("unknown")
            } else {
                "unknown"
            },
            ceiling: None,
            roster: &[],
        },
    };
    let resolved = airship_engine::runtimes::roster::resolve_launch(
        request,
        adapter.filter(|_| !same_model),
        custom_provider,
    )?;
    spec.inputs.ctx_limit = resolved.context_limit;
    spec.inputs.ctx_window = resolved.window;
    spec.inputs.ctx_limit_source = resolved.saved.context_source;
    spec.inputs.window_source = Some(resolved.window_source);
    spec.inputs.model_source = Some(resolved.saved.model_source);
    spec.inputs.effort_source = Some(resolved.saved.effort_source);
    let limits = serde_json::to_value(&spec.inputs)
        .map_err(|_| error("internal", "launch inputs serialization failed"))?;
    super::super::units::validate_policy(service, unit, &spec, &limits).await?;
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let change = policy::Change {
        fence: projection.fence.clone(),
        authorization: Authorization::for_caller(caller, false, None)
            .map_err(storage_error)?
            .at_policy(policy_revision),
        generation: service.generation.clone(),
        key: key.clone(),
        spec,
        limits,
        apply: text(invocation, "apply").into(),
        payload,
        dry_run: invocation.options.get("dry_run") == Some(&Value::Bool(true)),
    };
    let reply = match observations::request(
        &service.writer,
        Request::Policy(policy::Request::Queue(Box::new(change))),
    )
    .await
    {
        Ok(reply) => reply,
        Err(failure) => return Ok(Err(failure)),
    };
    match reply {
        Reply::Policy(policy::Reply::Queued { operation, result }) => {
            let mut receipt = super::super::units::receipt(service, operation).await?;
            receipt.policy = Some((unit.id.clone(), key.random));
            Ok(Ok((result, Some(receipt))))
        }
        Reply::Policy(policy::Reply::Validated) => {
            Ok(Ok((json!({"dry_run":true,"validated":true}), None)))
        }
        _ => Err(error("internal", "unexpected policy admission reply")),
    }
}

async fn present(service: &Service) -> Result<bool, ErrorRecord> {
    let Some(context) = service.units.as_ref() else {
        return Ok(true);
    };
    let mut cached = context.observers.policy_presence.lock().await;
    let revision = super::super::units::background_revision(service).await?;
    if let Some((_, present)) = cached.as_ref().filter(|(saved, _)| *saved == revision) {
        return Ok(*present);
    }
    let Reply::Policy(policy::Reply::Presence(present)) =
        observations::request(&service.writer, Request::Policy(policy::Request::Presence))
            .await
            .map_err(storage_error)?
    else {
        return Err(error("internal", "pending policy presence unavailable"));
    };
    *cached = Some((revision, present));
    Ok(present)
}

pub async fn apply(service: &Service, unit: &Unit) -> Result<(), ErrorRecord> {
    if !present(service).await? {
        return Ok(());
    }
    let Some(pending) = pending(service, &unit.id)
        .await?
        .filter(|pending| !pending.applied && pending.failure.is_none() && pending.armed)
    else {
        return Ok(());
    };
    let explicit_restart_applied = unit.launch_id != pending.fence.launch
        && unit.session_id == pending.fence.session
        && unit.spec.model == pending.spec.model
        && unit.spec.effort == pending.spec.effort
        && unit.spec.launch.provider == pending.spec.launch.provider
        && unit.spec.permissions == pending.spec.permissions
        && unit.spec.launch.permission == pending.spec.launch.permission
        && serde_json::to_value(&unit.spec.inputs).map_err(|e| error("internal", e.to_string()))?
            == serde_json::to_value(&pending.spec.inputs)
                .map_err(|e| error("internal", e.to_string()))?;
    if (unit.launch_id == pending.replacement_launch || explicit_restart_applied)
        && unit.phase == "live"
    {
        observations::request(
            &service.writer,
            Request::Policy(policy::Request::Applied {
                unit: unit.id.clone(),
                key: pending.key.random.clone(),
                launch: unit.launch_id.clone(),
            }),
        )
        .await
        .map_err(storage_error)?;
        return Ok(());
    }
    if pending.spec.permissions == unit.spec.permissions
        && pending.spec.launch.permission == unit.spec.launch.permission
        && pending.spec.model == unit.spec.model
        && pending.spec.effort == unit.spec.effort
        && pending.spec.launch.provider == unit.spec.launch.provider
        && service
            .units
            .as_ref()
            .and_then(|context| context.runtimes.get(&unit.spec.runtime))
            .is_some_and(|runtime| runtime.read_adapter().live_context_limit())
    {
        let mut spec = unit.spec.clone();
        spec.inputs = pending.spec.inputs.clone();
        units::request(
            &service.writer,
            units::Request::AppliedSpec {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                revision: unit.revision,
                spec: Box::new(spec),
            },
        )
        .await
        .map_err(storage_error)?;
        observations::request(
            &service.writer,
            Request::Policy(policy::Request::Applied {
                unit: unit.id.clone(),
                key: pending.key.random.clone(),
                launch: unit.launch_id.clone(),
            }),
        )
        .await
        .map_err(storage_error)?;
        return Ok(());
    }
    if unit.launch_id == pending.replacement_launch {
        return Ok(());
    }
    if unit.launch_id != pending.fence.launch || !pending.matches_session(unit) {
        observations::request(&service.writer, Request::Policy(policy::Request::Failed {
            unit: unit.id.clone(), key: pending.key.random.clone(),
            reason: "Model change cleared because the conversation or launch changed; select the model again.".into(),
        })).await.map_err(storage_error)?;
        return Ok(());
    }
    if pending.apply == "next-restart" {
        return Ok(());
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let replay = units::request(
        &service.writer,
        units::Request::Replay {
            authorization: pending.authorization(),
            generation: pending.generation.clone(),
            key: pending.restart_key.clone(),
            command: "restart".into(),
            payload: pending.payload(),
        },
    )
    .await
    .map_err(storage_error)?;
    let accepted = match replay {
        units::Reply::Missing => {
            let projection = projection(service, unit).await?;
            let saved = unit.clone();
            let adapter = context
                .runtimes
                .get(&unit.spec.runtime)
                .map(|runtime| runtime.read_adapter());
            let home = service.home.clone();
            let apply_mode = pending.apply.clone();
            let Some(raw) = tokio::task::spawn_blocking(move || {
                if resumable(&projection, &saved, adapter, &apply_mode) {
                    super::super::units::raw_config(&home).map(Some)
                } else {
                    Ok(None)
                }
            })
            .await
            .map_err(|_| error("internal", "policy proof failed"))??
            else {
                return Ok(());
            };
            if unit.spec.framework_runner()
                && let Some(step) = units::steps::request(
                    &service.writer,
                    units::steps::Request::Current {
                        unit: unit.id.clone(),
                    },
                )
                .await
                .map_err(storage_error)?
                && (pending.apply != "now"
                    || step.launch_id != unit.launch_id
                    || step.runtime != unit.spec.runtime
                    || Some(&step.session_id) != unit.session_id.as_ref())
            {
                return Ok(());
            }
            let mut begin = pending
                .admission(
                    unit,
                    raw["hosts"][&service.host]["slots"].as_u64().unwrap_or(2),
                )
                .map_err(storage_error)?;
            let host_mode = raw["hosts"][&service.host]["permissions"]["mode"]
                .as_str()
                .unwrap_or("ask");
            if let Some(spec) = begin.spec.as_mut() {
                match super::super::runtime_cmds::launchable(service, spec) {
                    Err(failure) if failure.code == "busy" => return Ok(()),
                    result => result?,
                }
                spec.inputs.runtime_capabilities = context
                    .runtimes
                    .get(&spec.runtime)
                    .map(|runtime| runtime.capabilities())
                    .unwrap_or_default();
                let requested = spec.permission_override.as_deref().unwrap_or(host_mode);
                let mode = if super::super::units::rank(requested)
                    .zip(super::super::units::rank(host_mode))
                    .is_some_and(|(unit, host)| unit <= host)
                {
                    requested
                } else {
                    host_mode
                };
                spec.permissions = mode.into();
                spec.launch.permission = mode.into();
            }
            units::request(&service.writer, units::Request::Begin(Box::new(begin)))
                .await
                .map_err(storage_error)?
        }
        reply => reply,
    };
    let operation = match accepted {
        units::Reply::Accepted { unit, .. } => unit.operation_id,
        units::Reply::Complete { operation_id, .. } => operation_id,
        _ => return Err(error("internal", "unexpected policy restart reply")),
    };
    observations::request(
        &service.writer,
        Request::Policy(policy::Request::Operation {
            unit: unit.id.clone(),
            key: pending.key.random.clone(),
            operation: operation.clone(),
        }),
    )
    .await
    .map_err(storage_error)?;
    let snapshot = super::super::units::snapshot(service).await?;
    if snapshot
        .jobs
        .iter()
        .any(|job| job.operation == operation && job.phase == "accepted")
    {
        units::request(
            &service.writer,
            units::Request::JobPhase {
                operation: operation.clone(),
                from: "accepted".into(),
                phase: "ready".into(),
            },
        )
        .await
        .map_err(storage_error)?;
    }
    super::super::units::execute_job(service, &operation).await?;
    Ok(())
}
fn resumable(
    projection: &Projection,
    unit: &Unit,
    adapter: Option<airship_engine::runtimes::ReadAdapter>,
    apply: &str,
) -> bool {
    use std::io::Read;
    if unit.phase != "live"
        || unit.session_id.is_none()
        || unit.spec.framework_runner() && !projection.data["finished"].is_null()
        || projection.data["complete"] != true
        || projection.data["continuation"] == true
        || projection.data["reconciliation"] == true
        || projection.data["degraded"].is_string()
    {
        return false;
    }
    let Ok(observation) = serde_json::from_value::<airship_engine::runtimes::Observation>(
        projection.data["observation"].clone(),
    ) else {
        return false;
    };
    if observation.session_id != unit.session_id
        || (apply != "now"
            && !unit.spec.framework_runner()
            && !adapter.is_some_and(|adapter| adapter.ready(&observation, &projection.data)))
    {
        return false;
    }
    let Some(path) = observation.transcript.as_deref().map(Path::new) else {
        return false;
    };
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    let mut byte = [0];
    metadata.is_file() && metadata.len() > 0 && file.read_exact(&mut byte).is_ok()
}
