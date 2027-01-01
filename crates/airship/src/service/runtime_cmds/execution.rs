use super::*;

pub async fn unit_commands(service: &Service, invocation: &Invocation) -> DispatchResult {
    let name = text(invocation, "target");
    let name = name
        .strip_prefix(&format!("{}:", service.host))
        .unwrap_or(name);
    let unit = airship_engine::units::resolve_target(&units::snapshot(service).await?.units, name)
        .filter(|unit| unit.closed.is_none())
        .cloned()
        .ok_or_else(|| error("unit_not_found", "unit was not found"))?;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let Some(adapter) = context.read_adapters.get(&unit.spec.runtime).copied() else {
        if roster::no_runtime(&unit.spec.runtime) {
            return Ok((
                json!({"unit":unit.name,"host":service.host,"runtime":null,"cwd":unit.spec.cwd,"commands":[],"mid_message":false}),
                None,
            ));
        }
        return Err(error(
            "runtime_not_installed",
            "unit runtime adapter is unavailable",
        ));
    };
    let tools = runtime_tools(service, &unit.spec.runtime, adapter, false).await?;
    if tools["installed"] != true {
        return Err(error(
            "runtime_not_installed",
            "unit runtime is not installed",
        ));
    }
    let version = tools["version"].as_str().unwrap_or_default().to_owned();
    let digest = document::digest(&json!({"runtime":unit.spec.runtime,"cwd":unit.spec.cwd}))?;
    let key = format!("commands:{digest}");
    let mut data = if !flag(invocation, "refresh") {
        runtime_cache(
            service,
            roster::CacheRequest::Get {
                key: key.clone(),
                version: Some(version.clone()),
                max_age: 30,
            },
        )
        .await?
    } else {
        None
    };
    if data.is_none() {
        let environment = native_environment(service).await?;
        let cwd = PathBuf::from(&unit.spec.cwd);
        let (argv, input) = roster::discovery_request(adapter, &cwd);
        let (launcher, executable) = probe_context(service)?;
        let spec = airship_engine::host::probe::Spec {
            argv,
            cwd: cwd.clone(),
            environment: BTreeMap::new(),
            timeout_ms: 12000,
            byte_limit: 2 * 1024 * 1024,
            terminal: false,
            code_pipe: false,
            read_environment: Vec::new(),
            keep_tail: false,
            input: Some(input),
        };
        let output = airship_engine::host::probe::run(
            launcher.server.clone(),
            &launcher.paths,
            &executable,
            spec,
        )
        .await
        .map_err(|_| error("timeout", "native command metadata probe failed"))?;
        let discovered = tokio::task::spawn_blocking(move || {
            roster::discovery(adapter, &cwd, &environment, &output.stdout)
        })
        .await
        .map_err(|_| error("timeout", "native command metadata worker failed"))??;
        runtime_cache(
            service,
            roster::CacheRequest::Put {
                key,
                version,
                data: discovered.clone(),
            },
        )
        .await?;
        data = Some(discovered);
    }
    let mut data = data.ok_or_else(|| error("internal", "command metadata is unavailable"))?;
    data["unit"] = json!(unit.name);
    data["host"] = json!(service.host);
    data["runtime"] = json!(unit.spec.runtime);
    data["cwd"] = json!(unit.spec.cwd);
    Ok((data, None))
}

pub(super) fn provider_execution_identity(
    service: &Service,
    caller: &VerifiedCaller,
) -> Result<
    (
        String,
        String,
        airship_engine::host::process::ProcessIdentity,
    ),
    ErrorRecord,
> {
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot execute a provider launch",
        ));
    }
    let Principal::Unit {
        unit_id,
        launch_id,
        origin_host,
        ..
    } = caller.principal()
    else {
        return Err(error(
            "not_managed",
            "provider executor requires a saved managed launch",
        ));
    };
    if origin_host != &service.host {
        return Err(error(
            "not_managed",
            "provider executor requires local launch identity",
        ));
    }
    let evidence = caller
        .evidence()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let peer = evidence
        .ancestry
        .first()
        .filter(|process| Some(process.identity.pid) == evidence.peer.pid)
        .map(|process| process.identity.clone())
        .ok_or_else(|| error("caller_unverified", "provider execution peer is unverified"))?;
    Ok((unit_id.clone(), launch_id.clone(), peer))
}
pub(in crate::service) async fn provider_execution(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> Result<airship_engine::runtimes::providers::ExecutionPermit, ErrorRecord> {
    let (unit, launch, peer) = provider_execution_identity(service, caller)?;
    let argv = invocation
        .arguments
        .get("argv")
        .and_then(Value::as_array)
        .ok_or_else(|| error("bad_args", "provider execution requires saved runtime argv"))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(String::from)
                .ok_or_else(|| error("bad_args", "invalid runtime argv"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    match provider_request(
        service,
        airship_engine::runtimes::providers::Request::Execution {
            authorization,
            unit,
            launch,
            step: invocation
                .arguments
                .get("key")
                .and_then(Value::as_str)
                .map(String::from),
            peer,
            provider: text(invocation, "id").into(),
            argv,
        },
    )
    .await?
    {
        airship_engine::runtimes::providers::Reply::Execution(permit) => Ok(permit),
        _ => Err(error("internal", "unexpected provider execution permit")),
    }
}

pub(super) async fn provider_remote(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: Invocation,
    host: &str,
    secret: Option<airship_protocol::ipc::SecretInput>,
    key: airship_protocol::ipc::RequestKey,
) -> Result<Value, ErrorRecord> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let forwarded = bridge::forward_secret(
        service,
        caller,
        bridge::ForwardInput {
            invocation,
            key,
            body: None,
        },
        host,
        secret,
        tx,
    );
    let mut forwarded = Box::pin(forwarded);
    loop {
        match race(forwarded.as_mut(), rx.recv()).await {
            Left(reply) => {
                return match reply? {
                    Message::Reply { envelope, .. } if envelope.ok => Ok(envelope.data),
                    Message::Reply { envelope, .. } => Err(envelope
                        .error
                        .unwrap_or_else(|| error("internal", "remote provider request failed"))),
                    _ => Err(error("delegation_invalid", "unexpected provider reply")),
                };
            }
            Right(Some((_, ack))) => {
                let _ = ack.send(());
            }
            Right(None) => {
                return Err(error(
                    "operation_outcome_unknown",
                    "remote provider result is unknown; inspect before retrying",
                ));
            }
        }
    }
}
