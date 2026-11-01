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
    let units = units::snapshot(service).await?.units;
    if let Some(context) = &service.units {
        let mut environments = units
            .into_iter()
            .map(|u| u.spec.launch.env)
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
    let caller = identity::verify_local_with_helpers(
        PeerCredentials {
            uid: own.identity.uid,
            gid: own.gid,
            pid: Some(own.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&service.host, service.uid, &service.current_roots().await?),
        &framework::roots(service).await?,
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

#[cfg(test)]
mod tests {
    use super::*;
    use airship_engine::{
        host::process::{BoundaryProcess, NativeStartIdentity, ProcessIdentity, ProcessSnapshot},
        units::{Begin, Reply, Request, Spec},
    };
    struct Inspector(u32);
    impl ProcessInspector for Inspector {
        fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
            Ok(ProcessSnapshot {
                identity: ProcessIdentity {
                    boot_id: "fixture-boot".into(),
                    pid,
                    start: NativeStartIdentity::LinuxTicks(1),
                    uid: self.0,
                },
                parent_pid: 1,
                gid: self.0,
                executable: Some("/fixture/client".into()),
            })
        }
        fn inspect_boundary(&self, pid: u32) -> io::Result<BoundaryProcess> {
            Ok(BoundaryProcess {
                identity: (&self.inspect(pid)?.identity).into(),
                parent_pid: 1,
                command: "fixture".into(),
                executable: Some("/fixture/client".into()),
            })
        }
    }
    #[test]
    #[ignore = "requires inherited containment through test-checkpoints"]
    fn periodic_pass_captures_only_opted_in_work_without_starting_a_session()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-checkpoint-service-{}",
            airship_engine::operations::random_hex(8)?
        ));
        std::fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let uid = std::fs::metadata(&root)?.uid();
        let paths = Paths::resolve(&root.join("home"), uid)?;
        let source = root.join("source");
        std::fs::create_dir(&source)?;
        let git = |args: &[&str]| -> io::Result<()> {
            let args = args
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>();
            let mut child = std::process::Command::new("/usr/bin/git")
                .args(args)
                .current_dir(&source)
                .env_clear()
                .env("HOME", root.join("home"))
                .env("PATH", "/usr/bin:/bin")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("AIRSHIP_TEST_NO_SERVICES", "1")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()?;
            let identity = NativeProcessInspector.inspect(child.id())?.identity;
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(status) = child.try_wait()? {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(io::Error::other("fixture Git failed"))
                    };
                }
                if std::time::Instant::now() >= deadline {
                    if NativeProcessInspector.inspect(child.id())?.identity == identity {
                        child.kill()?;
                        child.wait()?;
                    }
                    return Err(io::Error::other("fixture Git timed out"));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        git(&["init", "--quiet"])?;
        std::fs::write(source.join("work"), b"saved\n")?;
        git(&["add", "work"])?;
        git(&[
            "-c",
            "user.name=Airship",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "Initial work",
        ])?;
        let writer = Arc::new(Writer::open(
            paths,
            "local".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?);
        let runtime = crate::client::runtime().map_err(|e| e.message)?;
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(45),async {
                let (stop,_)=watch::channel(false);
                let service=Service {writer,home:root.join("home"),host:"local".into(),uid,roots:Default::default(),units:None,generation:String::new(),stop,ingress:Arc::new(Semaphore::new(1024)),jobs:Default::default(),tick_gate:Default::default(),maintenance:false.into(),maintenance_owner:false,identity_maintenance:false.into(),upgrade_maintenance:false.into(),config_retry:false.into(),uninstall:Default::default()};
                let status=service.status().await.map_err(|e|e.message)?;
                let caller=identity::verify_local(PeerCredentials {uid,gid:uid,pid:Some(42)},&Inspector(uid),&scope("local",uid,&[]))?;
                let spec:Spec=serde_json::from_value(json!({"role":"agent","runtime":"stub","cwd":source,"tier":null,"weight":null,"model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":false,"launch":{"unit":"work","cwd":source,"unit_dir":root,"mode":"tui","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}}))?;
                let reply=airship_engine::units::request(&service.writer,Request::Begin(Box::new(Begin {authorization:Authorization::for_caller(&caller,false,None)?,generation:status.cursor.generation,key:RequestKey::generate(SystemClock.now())?,command:"start".into(),payload:json!({"name":"work"}),name:"work".into(),spec:Some(Box::new(spec)),launch_id:airship_engine::units::new_launch_id()?,slots:2,heavy_slots:1,dry_run:false}))).await?;
                let Reply::Accepted {unit,..}=reply else {return Err("fixture unit not accepted".into());};
                std::fs::write(service.home.join("config.json"),json!({"version":1,"self":"local","hosts":{"local":{}},"checkpoints":{"enabled":false,"units":["work"]}}).to_string())?;
                pass(&service).await.map_err(|e|e.message)?;
                let mut reader=identity::verify_local(PeerCredentials {uid,gid:uid,pid:Some(42)},&Inspector(uid),&scope("local",uid,&[]))?;
                let (listed,_)=dispatch(&service,&mut reader,&invocation(CommandId::CheckpointLs)).await.map_err(|e|e.message)?;
                assert_eq!(listed["checkpoints"],json!([]));
                reader.narrow(&identity::CallerHints {restrictions:identity::Restrictions {read_only:true,..Default::default()},..Default::default()});
                let mut forbidden=invocation(CommandId::CheckpointCapture);forbidden.arguments.insert("target".into(),json!("work"));
                assert_eq!(dispatch(&service,&mut reader,&forbidden).await.err().ok_or("restricted checkpoint capture accepted")?.code,"operator_only");
                assert!(!service.home.join("checkpoints").exists());
                std::fs::write(service.home.join("config.json"),json!({"version":1,"self":"local","hosts":{"local":{}},"checkpoints":{"enabled":true,"units":["work"],"interval_seconds":300}}).to_string())?;
                pass(&service).await.map_err(|e|e.message)?;
                let checkpoint_root=super::root(&service).map_err(|e|e.message)?;
                let saved=engine::list(&checkpoint_root,SystemClock.now())?;
                assert_eq!(saved.len(),1);assert_eq!(saved[0].metadata.unit_id,unit.id);assert!(saved[0].work_only);
                pass(&service).await.map_err(|e|e.message)?;
                assert_eq!(engine::list(&checkpoint_root,SystemClock.now())?.len(),1);
                let after=units::snapshot(&service).await.map_err(|e|e.message)?;
                assert_eq!(after.units.len(),1);assert_eq!(after.units[0].launch_id,unit.launch_id);assert!(after.units[0].session_id.is_none());
                let destination=root.join("restored");
                engine::restore(&checkpoint_root,&saved[0].id,&destination,std::slice::from_ref(&service.home))?;
                assert_eq!(std::fs::read(destination.join("work"))?,b"saved\n");
                Ok::<_,Box<dyn std::error::Error>>(())
            }).await?
        })?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
