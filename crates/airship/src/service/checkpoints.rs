use super::*;
use airship_engine::{checkpoints as engine, moves::transfer, transport::move_scope::Chunk};
use std::collections::BTreeSet;

fn failure(error: airship_engine::runtimes::AdapterError) -> ErrorRecord {
    super::error(&error.code, error.message)
}
fn invocation(command: CommandId) -> Invocation {
    Invocation {
        command,
        arguments: Default::default(),
        options: Default::default(),
    }
}
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, airship_engine::runtimes::AdapterError> + Send + 'static,
) -> Result<T, ErrorRecord> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| error("internal", "checkpoint worker failed"))?
        .map_err(failure)
}
fn retained_path(service: &Service) -> Result<PathBuf, ErrorRecord> {
    Paths::resolve(&service.home, service.uid)
        .map(|paths| paths.checkpoints())
        .map_err(|e| error("invalid_value", e.to_string()))
}
fn root(service: &Service) -> Result<PathBuf, ErrorRecord> {
    let paths = Paths::resolve(&service.home, service.uid)
        .map_err(|e| error("invalid_value", e.to_string()))?;
    engine::open(&paths).map_err(failure)
}
async fn exclusions(service: &Service) -> Result<Vec<PathBuf>, ErrorRecord> {
    let mut paths = vec![service.home.clone()];
    let units = units::snapshot(service).await?;
    if let Some(context) = &service.units {
        let mut environments = units
            .units
            .iter()
            .map(|unit| unit.spec.launch.env.clone())
            .collect::<Vec<_>>();
        environments.push(Default::default());
        for mut env in environments {
            if !env.contains_key("HOME")
                && let Some(home) = std::env::var_os("HOME")
            {
                env.insert("HOME".into(), home.to_string_lossy().into_owned());
            }
            for adapter in context.read_adapters.values() {
                let path = adapter.config_home(&env);
                if !path.is_absolute() {
                    return Err(error(
                        "invalid_value",
                        "checkpoint runtime homes must use absolute paths",
                    ));
                }
                paths.push(path.canonicalize().unwrap_or(path));
            }
        }
    }
    Ok(paths)
}
async fn capture(service: &Service, target: &str) -> Result<engine::Summary, ErrorRecord> {
    let unit =
        airship_engine::units::resolve_target(&units::snapshot(service).await?.units, target)
            .filter(|unit| unit.closed.is_none())
            .cloned()
            .ok_or_else(|| error("unit_not_found", "checkpoint unit was not found"))?;
    let metadata = engine::Metadata {
        source: service.host.clone(),
        unit: unit.name.clone(),
        unit_id: unit.id.clone(),
        launch_id: unit.launch_id.clone(),
        session_id: unit.session_id.clone(),
        runtime: unit.spec.runtime.clone(),
        captured_at: SystemClock.now(),
    };
    let excluded = exclusions(service).await?;
    let root = root(service)?;
    blocking(move || {
        let _lock = engine::lock(&root)?;
        engine::capture(&root, Path::new(&unit.spec.cwd), metadata, &excluded)
    })
    .await
}
async fn remote(
    service: &Service,
    caller: &mut VerifiedCaller,
    source: &str,
    mut request: Invocation,
) -> Result<Value, ErrorRecord> {
    request.options.insert("host".into(), json!(source));
    if request.command == CommandId::CheckpointLs {
        request.arguments.insert("operator".into(), json!(true));
    }
    let key = airship_engine::operations::RequestKey::generate(SystemClock.now())
        .map_err(storage_error)?;
    let key = airship_protocol::ipc::RequestKey {
        random: key.random,
        issued_at: key.issued_at,
    };
    let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
    let forwarding = bridge::forward(service, caller, request, key, source, None, sender);
    let mut forwarding = std::pin::pin!(forwarding);
    loop {
        let reply = match race(forwarding.as_mut(), receiver.recv()).await {
            Left(result) => Some(result?),
            Right(Some((_, ack))) => {
                let _ = ack.send(());
                None
            }
            Right(None) => Some(forwarding.as_mut().await?),
        };
        if let Some(reply) = reply {
            return match reply {
                Message::Reply { envelope, .. } if envelope.ok => Ok(envelope.data),
                Message::Reply { envelope, .. } => Err(envelope.error.unwrap_or_else(|| {
                    error("unreachable", "checkpoint peer did not return a result")
                })),
                _ => Err(error(
                    "delegation_invalid",
                    "checkpoint peer omitted final response",
                )),
            };
        }
    }
}
async fn sync(
    service: &Service,
    caller: &mut VerifiedCaller,
    source: &str,
) -> Result<Vec<engine::Summary>, ErrorRecord> {
    external(caller)?;
    if source == service.host
        || !Config::load(&service.home)?
            .hosts
            .iter()
            .any(|host| host == source)
    {
        return Err(error(
            "host_not_found",
            "checkpoint source must be another enrolled inventory host",
        ));
    }
    let root = root(service)?;
    let lock = engine::lock(&root).map_err(failure)?;
    let response = remote(service, caller, source, invocation(CommandId::CheckpointLs)).await?;
    let candidates: Vec<engine::Summary> = serde_json::from_value(response["checkpoints"].clone())
        .map_err(|_| error("invalid_value", "peer checkpoint listing is invalid"))?;
    if candidates.len() > engine::MAX_COUNT {
        return Err(error(
            "content_too_large",
            "peer checkpoint count exceeds bound",
        ));
    }
    let existing = engine::list(&root, SystemClock.now())
        .map_err(failure)?
        .into_iter()
        .map(|s| s.id)
        .collect::<BTreeSet<_>>();
    let mut results = Vec::new();
    let mut bytes = 0u64;
    let mut units = BTreeSet::new();
    for candidate in candidates {
        if candidate.metadata.source != source
            || existing.contains(&candidate.id)
            || !units.insert(candidate.metadata.unit_id.clone())
        {
            continue;
        }
        if results.len() >= 4 || bytes.saturating_add(candidate.bytes) > engine::MAX_BYTES {
            break;
        }
        let mut request = invocation(CommandId::InternalCheckpointExport);
        request.arguments.insert("id".into(), json!(candidate.id));
        let receipt: engine::Receipt = serde_json::from_value(
            remote(service, caller, source, request.clone()).await?["receipt"].clone(),
        )
        .map_err(|_| error("invalid_value", "peer checkpoint receipt invalid"))?;
        engine::validate_receipt(&receipt).map_err(failure)?;
        if receipt.metadata.source != source
            || receipt.bytes != candidate.bytes
            || format!(
                "cp-{}",
                airship_engine::operations::hash(
                    &serde_json::to_vec(&receipt)
                        .map_err(|_| error("internal", "receipt encoding failed"))?
                )
            ) != candidate.id
        {
            return Err(error(
                "invalid_value",
                "peer checkpoint receipt identity mismatch",
            ));
        }
        let import_root = root.clone();
        let import_receipt = receipt.clone();
        let target = blocking(move || engine::begin_import(&import_root, &import_receipt)).await?;
        for (index, file) in receipt.files.iter().enumerate() {
            let mut offset = 0;
            loop {
                request
                    .arguments
                    .insert("file".into(), json!(index.to_string()));
                request
                    .arguments
                    .insert("offset".into(), json!(offset.to_string()));
                let response = remote(service, caller, source, request.clone()).await?;
                let data: Vec<u8> = serde_json::from_value(response["bytes"].clone())
                    .map_err(|_| error("invalid_value", "peer checkpoint chunk is invalid"))?;
                if data.len() > engine::CHUNK_BYTES
                    || offset + data.len() as u64 > file.bytes
                    || (data.is_empty() && offset < file.bytes)
                {
                    return Err(error(
                        "invalid_value",
                        "peer checkpoint chunk exceeds bounds or made no progress",
                    ));
                }
                let size = data.len() as u64;
                let target = target.clone();
                let path = file.path.clone();
                let total = file.bytes;
                blocking(move || {
                    transfer::receive(
                        &target,
                        &path,
                        &Chunk {
                            offset,
                            total,
                            sha256: airship_engine::operations::hash(&data),
                            bytes: data,
                        },
                    )
                })
                .await?;
                offset += size;
                if offset == file.bytes {
                    break;
                }
            }
        }
        let root_copy = root.clone();
        let target_copy = target.clone();
        let id = candidate.id.clone();
        results.push(
            blocking(move || engine::finish_import(&root_copy, &target_copy, &receipt, &id))
                .await?,
        );
        bytes += candidate.bytes;
    }
    drop(lock);
    Ok(results)
}
pub(super) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    request: &Invocation,
) -> DispatchResult {
    external(caller)?;
    if matches!(
        request.command,
        CommandId::CheckpointCapture | CommandId::CheckpointSync | CommandId::CheckpointRestore
    ) && (caller.restrictions().read_only || caller.restrictions().oneshot)
    {
        return Err(error(
            "operator_only",
            "restricted caller cannot mutate recovery checkpoints",
        ));
    }
    let now = SystemClock.now();
    let mut result = match request.command {
        CommandId::CheckpointCapture => {
            json!({"checkpoints":[capture(service,text(request,"target")).await?]})
        }
        CommandId::CheckpointLs => {
            let root = retained_path(service)?;
            json!({"checkpoints":blocking(move ||engine::list(&root,now)).await?})
        }
        CommandId::CheckpointSync => {
            json!({"checkpoints":tokio::time::timeout(Duration::from_secs(120),sync(service,caller,text(request,"source"))).await.map_err(|_|error("busy","checkpoint pull timed out; incomplete transfer is retained for inspection"))??})
        }
        CommandId::CheckpointRestore => {
            let root = root(service)?;
            let id = text(request, "id").to_owned();
            let destination = PathBuf::from(text(request, "destination"));
            let excluded = exclusions(service).await?;
            let restored = blocking(move || {
                let _lock = engine::lock(&root)?;
                engine::restore(&root, &id, &destination, &excluded)
            })
            .await?;
            json!({"checkpoints":[restored],"destination":text(request,"destination")})
        }
        CommandId::InternalCheckpointExport => {
            let root = retained_path(service)?;
            let id = text(request, "id").to_owned();
            if request.arguments.contains_key("file") {
                let index = text(request, "file").parse::<usize>().map_err(|_| {
                    error("invalid_value", "checkpoint file index must be nonnegative")
                })?;
                let offset = if request.arguments.contains_key("offset") {
                    text(request, "offset").parse::<u64>().map_err(|_| {
                        error("invalid_value", "checkpoint offset must be nonnegative")
                    })?
                } else {
                    0
                };
                json!({"bytes":blocking(move ||engine::chunk(&root,&id,index,offset)).await?})
            } else {
                json!({"receipt":blocking(move ||engine::export(&root,&id)).await?})
            }
        }
        _ => return Err(error("bad_args", "unknown checkpoint command")),
    };
    if let Some(summaries) = result["checkpoints"].as_array_mut() {
        for summary in summaries {
            summary["age_seconds"] =
                json!(now.saturating_sub(summary["captured_at"].as_u64().unwrap_or(0)));
        }
    }
    Ok((result, None))
}
async fn background_caller(service: &Service) -> Result<VerifiedCaller, ErrorRecord> {
    let own = NativeProcessInspector
        .inspect(std::process::id())
        .map_err(|e| error("caller_unverified", e.to_string()))?;
    let peer = PeerCredentials {
        uid: own.identity.uid,
        gid: own.gid,
        pid: Some(own.identity.pid),
    };
    let (launch_roots, helper_roots) = service.with_helpers(Some(peer)).await?;
    let caller = identity::verify_local_with_helpers(
        peer,
        &NativeProcessInspector,
        &launch_roots,
        &helper_roots,
    )
    .map_err(|e| error(e.code(), e.to_string()))?;
    external(&caller)?;
    Ok(caller)
}
async fn pass(service: &Service) -> Result<(), ErrorRecord> {
    if service
        .maintenance
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Ok(());
    }
    let config = airship_engine::config::document::Document::load(&service.home)?.resolved(
        Some(&service.host),
        "",
        &service.home,
    )?;
    let settings = &config["checkpoints"];
    if settings["enabled"] != true {
        return Ok(());
    }
    let root = root(service)?;
    let previous = blocking(move || engine::list(&root, SystemClock.now())).await?;
    let interval = settings["interval_seconds"]
        .as_u64()
        .unwrap_or(300)
        .clamp(60, 86400);
    let units = settings["units"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(4);
    for name in units {
        if previous.iter().any(|s| {
            s.metadata.source == service.host && s.metadata.unit == name && s.age_seconds < interval
        }) {
            continue;
        }
        let _ = capture(service, name).await;
    }
    if settings["pull_hosts"]
        .as_array()
        .is_none_or(|hosts| hosts.is_empty())
    {
        return Ok(());
    }
    let mut caller = background_caller(service).await?;
    for host in settings["pull_hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(8)
    {
        if *service.stop.borrow() {
            break;
        }
        let _ =
            tokio::time::timeout(Duration::from_secs(120), sync(service, &mut caller, host)).await;
    }
    Ok(())
}
pub(super) async fn run(service: Arc<Service>) {
    let mut stop = service.stop.subscribe();
    loop {
        if *stop.borrow() {
            break;
        }
        match race(stop.changed(), pass(&service)).await {
            Left(_) => break,
            Right(_) => {}
        }
        match race(stop.changed(), tokio::time::sleep(Duration::from_secs(60))).await {
            Left(_) => break,
            Right(_) => {}
        }
    }
}
