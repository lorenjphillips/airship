use super::*;

pub(crate) fn bootstrap_input(
    home: &Path,
    request: &Invocation,
) -> Result<Option<airship_engine::host::deploy::Bootstrap>, ErrorRecord> {
    if !flag(request, "host_mode") || flag(request, "dry_run") {
        return Ok(None);
    }
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut input = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open("/dev/stdin")
        .map_err(|_| error("invalid_value", "bootstrap input is unavailable"))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut bytes = Vec::new();
    loop {
        let mut buffer = [0; 8192];
        match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => bytes.extend_from_slice(&buffer[..count]),
            Err(failure) if failure.kind() == io::ErrorKind::Interrupted => continue,
            Err(failure) if failure.kind() == io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    if bytes.is_empty() {
                        return Ok(None);
                    }
                    return Err(error("invalid_value", "bootstrap input deadline exceeded"));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => return Err(error("invalid_value", "bootstrap input could not be read")),
        }
        if bytes.len() > 1024 * 1024 {
            return Err(error("invalid_value", "bootstrap input exceeds limit"));
        }
    }
    if bytes.is_empty() {
        return Ok(None);
    }
    let payload: airship_engine::host::deploy::Bootstrap = serde_json::from_slice(&bytes)
        .map_err(|_| error("invalid_value", "invalid host bootstrap payload"))?;
    payload.validate(home)?;
    if ["scheduler", "no_scheduler", "unattended"]
        .iter()
        .any(|name| flag(request, name))
        || ["framework", "permissions", "confirm"]
            .iter()
            .any(|name| !text(request, name).is_empty())
    {
        return Err(error(
            "invalid_value",
            "bootstrap preserves controller settings and service-manager choice",
        ));
    }
    Ok(Some(payload))
}

pub(super) fn authorized_deployment(caller: &VerifiedCaller) -> Result<(), ErrorRecord> {
    external(caller)?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot deploy hosts",
        ));
    }
    Ok(())
}

pub(crate) fn deployment_route(
    home: &Path,
    alias: &str,
) -> Result<airship_engine::transport::ssh::SshRoute, ErrorRecord> {
    if !ssh::valid_alias(alias) {
        return Err(error("invalid_value", "invalid deployment SSH alias"));
    }
    let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|path| path.is_absolute())
        .map(|path| path.join("ssh"))
        .find(|path| path.is_file())
        .ok_or_else(|| error("unreachable", "SSH executable is unavailable"))?;
    Ok(airship_engine::transport::ssh::SshRoute {
        executable,
        alias: alias.into(),
        binary: String::new(),
        options: vec![
            "-o".into(),
            "ControlMaster=auto".into(),
            "-o".into(),
            "ControlPersist=60".into(),
            "-o".into(),
            format!("ControlPath={}/run/cm-%C", home.display()),
        ],
    })
}

async fn deployment_publication(
    service: &Service,
    caller: &mut VerifiedCaller,
    id: &str,
) -> Result<Value, ErrorRecord> {
    use airship_engine::{
        config::write::{Action, Request},
        framework::{Loader, publish},
    };
    revalidate_mutation(service, caller).await?;
    let reply = service
        .writer
        .submit(DbRequest::ConfigWrite(Request {
            authorization: Authorization::for_caller(caller, false, None)
                .map_err(storage_error)?
                .at_policy(framework::policy(service).await?),
            generation: service.generation.clone(),
            key: RequestKey::generate(SystemClock.now()).map_err(storage_error)?,
            action: Action::Push {
                host: Some(id.into()),
            },
            dry_run: false,
        }))
        .await
        .map_err(storage_error)?;
    match reply {
        DbReply::ConfigWritten(result) => match result {
            Ok(_) => {}
            Err(failure) if failure.code == "partial" => {}
            Err(failure) => return Err(failure),
        },
        _ => return Err(error("internal", "unexpected deployment publication reply")),
    }
    let reply = service
        .writer
        .submit(DbRequest::ConfigControl(
            airship_engine::config::control::Request::PendingPush,
        ))
        .await
        .map_err(storage_error)?;
    let DbReply::ConfigControlled(rows) = reply else {
        return Err(error("internal", "unexpected publication inventory reply"));
    };
    let row = rows
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["host"] == id)
        .ok_or_else(|| error("internal", "deployment publication is missing"))?;
    let mut body: Value = serde_json::from_str(
        row["body"]
            .as_str()
            .ok_or_else(|| error("internal", "deployment publication has no body"))?,
    )
    .map_err(|_| error("internal", "invalid deployment publication"))?;
    let settings = &body["settings"];
    let active = settings["framework"]
        .as_str()
        .unwrap_or("default")
        .to_owned();
    let mut loader = Loader::new(&service.home);
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.setting_overrides = settings["framework_settings"].clone();
    let loaded = loader
        .load(&active, &settings["framework_overrides"])
        .map_err(|failure| error(&failure.code, failure.message))?;
    let chain = publish::chain(&loader, &loaded)
        .map_err(|failure| error(&failure.code, failure.message))?;
    body["framework_sync"] = json!(publish::Sync {
        active,
        entries: chain
    });
    Ok(body)
}

pub(in crate::service) async fn deploy_one(
    service: &Service,
    caller: &mut VerifiedCaller,
    id: &str,
    key: airship_protocol::ipc::RequestKey,
    dry_run: bool,
    proposal: Option<(&str, u64)>,
) -> Result<Value, ErrorRecord> {
    use airship_engine::{
        host::deploy,
        transport::inventory::{self, Reply, Request},
    };
    authorized_deployment(caller)?;
    let document = Document::load(&service.home)?;
    if !document.controller {
        return Err(error(
            "not_controller",
            "host deployment requires the controller",
        ));
    }
    if id == service.host {
        return deploy_local(service, caller, key, dry_run).await;
    }
    let alias = document.raw["hosts"][id]["ssh"]
        .as_str()
        .ok_or_else(|| error("host_not_found", "host has no SSH route"))?
        .to_owned();
    if dry_run {
        return Ok(json!({"dry_run":true,"host":id,"ssh":alias,"would_deploy":true}));
    }
    if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1") {
        return Err(error(
            "invalid_value",
            "native deployment tests require an injected runner",
        ));
    }
    if service.host == "local" {
        let initialized =
            super::super::install::dispatch(service, caller, &invocation(CommandId::Init)).await?;
        if !initialized.0["controller_renamed"].is_null() {
            let mut failure = error(
                "service_unavailable",
                "controller identity was migrated; deployment must reconnect to the restarted service",
            );
            failure.hint = Some(format!(
                "retry airship host deploy {id} after the service restarts"
            ));
            return Err(failure);
        }
    }
    let controller = match inventory::request(&service.writer, Request::InitializeIdentity)
        .await
        .map_err(storage_error)?
    {
        Reply::Identity(enrollment) => enrollment,
        _ => return Err(error("internal", "unexpected controller enrollment reply")),
    };
    let peers = match inventory::request(&service.writer, Request::List)
        .await
        .map_err(storage_error)?
    {
        Reply::Inventory(records) => {
            let mut peers = std::collections::BTreeMap::new();
            for record in records {
                peers.insert(record.enrollment.endpoint.identity.clone(), record);
            }
            peers
                .into_values()
                .filter(|record| record.state != "revoked")
                .map(|record| record.enrollment)
                .collect::<Vec<_>>()
        }
        _ => return Err(error("internal", "unexpected peer inventory reply")),
    };
    let existing = peers
        .iter()
        .find(|peer| peer.endpoint.identity.host == id)
        .cloned();
    let home = service.home.clone();
    let pinned_home = existing
        .as_ref()
        .map(|peer| peer.endpoint.identity.home.clone());
    let route = deployment_route(&home, &alias)?;
    let (route, target, artifact, installed) = tokio::task::spawn_blocking(move || {
        let target = deploy::discover(&deploy::NativeRunner, &route, pinned_home.as_deref())?;
        let executable = std::env::current_exe()
            .map_err(|_| error("internal", "deployment executable path unavailable"))?;
        let artifact = deploy::resolve_for_executable(
            target.platform,
            &deploy::artifact_directories(&home, &executable),
            &executable,
        )?;
        let installed = deploy::upgrade::installed(&deploy::NativeRunner, &route, &target)?;
        Ok::<_, ErrorRecord>((route, target, artifact, installed))
    })
    .await
    .map_err(|_| error("internal", "artifact discovery task failed"))??;
    revalidate_mutation(service, caller).await?;
    authorized_deployment(caller)?;
    if Document::load(&service.home)?.raw["hosts"][id]["ssh"] != alias {
        return Err(error(
            "preflight_failed",
            "host SSH route changed during deployment discovery",
        ));
    }
    let upgraded = if installed
        .as_ref()
        .is_some_and(|digest| digest != &artifact.sha256)
    {
        if existing.is_none() {
            let mut failure = error(
                "migration_required",
                "the installed host must be natively enrolled before upgrade",
            );
            failure.hint = Some("airship migrate check".into());
            return Err(failure);
        }
        Some(upgrade_remote(service, caller, id, &route, &target, &artifact).await?)
    } else {
        None
    };
    let mut body = deployment_publication(service, caller, id).await?;
    let bootstrap = deploy::Bootstrap {
        schema: "airship/bootstrap/v1".into(),
        home: target.home.clone(),
        document: body.clone(),
        controller,
        peers: peers
            .into_iter()
            .filter(|peer| {
                peer.endpoint.identity.host != id
                    && body["inventory"]
                        .get(&peer.endpoint.identity.host)
                        .is_some()
                    && peer.validate().is_ok()
            })
            .collect(),
    };
    if existing.is_none() {
        bootstrap.validate(Path::new(&target.home))?;
    }
    let intent = match inventory::request(
        &service.writer,
        Request::DeployIntent(Box::new(deploy::Intent {
            authorization: Authorization::for_caller(caller, false, None)
                .map_err(storage_error)?
                .at_policy(framework::policy(service).await?),
            generation: service.generation.clone(),
            key: RequestKey {
                random: airship_engine::operations::hash(format!("{}:{id}", key.random).as_bytes())
                    [..32]
                    .into(),
                issued_at: key.issued_at,
            },
            host: id.into(),
            alias,
            artifact: artifact.sha256.clone(),
            bootstrap,
            proposal: proposal.map(|(id, revision)| (id.to_owned(), revision)),
        })),
    )
    .await
    .map_err(storage_error)?
    {
        Reply::Deployment(data) => data,
        _ => return Err(error("internal", "unexpected deployment intent reply")),
    };
    if !intent["result"].is_null() {
        if intent["result"]["ok"] == true {
            return Ok(intent["result"].clone());
        }
        return Err(serde_json::from_value(intent["result"]["error"].clone())
            .map_err(|_| error("internal", "invalid saved deployment failure"))?);
    }
    let saved: deploy::Bootstrap = serde_json::from_value(intent["bootstrap"].clone())
        .map_err(|_| error("internal", "invalid saved bootstrap intent"))?;
    let result = async {
        let (copied,version) = tokio::task::spawn_blocking(move || {
            deploy::copy(&deploy::NativeRunner,&route,&target,&artifact)?;
            let version=if existing.is_some() {upgrade_version(&route,&target)?} else {deploy::version(&deploy::NativeRunner,&route,&target)?};
            let peer=if existing.is_none() {Some(deploy::bootstrap(&deploy::NativeRunner,&route,&target,&saved)?)} else {None};
            Ok::<_,ErrorRecord>((peer,version))
        }).await.map_err(|_|error("internal","deployment transfer task failed"))??;
        revalidate_mutation(service,caller).await?;
        authorized_deployment(caller)?;
        if let Some(peer)=copied {
            match inventory::request(&service.writer,Request::Enroll(peer)).await.map_err(storage_error)? {
                Reply::Updated=>{},_=>return Err(error("internal","unexpected enrollment commit reply")),
            }
        }
        let deadline=tokio::time::Instant::now()+Duration::from_secs(20);
        loop {
            match remote(service,caller,id,invocation(CommandId::Doctor)).await {
                Ok(envelope) if envelope.data["checks"].is_array()=>break,
                Ok(envelope)=>return Err(envelope.error.unwrap_or_else(||error("delegation_invalid","worker omitted readiness report"))),
                Err(_) if tokio::time::Instant::now()<deadline=>tokio::time::sleep(Duration::from_millis(200)).await,
                Err(failure)=>return Err(failure),
            }
        }
        let mut enrollments=Vec::new();
        if let Reply::Identity(controller)=inventory::request(&service.writer,Request::InitializeIdentity).await.map_err(storage_error)? {enrollments.push(controller);}
        let Reply::Inventory(records)=inventory::request(&service.writer,Request::List).await.map_err(storage_error)? else {return Err(error("internal","unexpected deployment peer inventory reply"));};
        let mut latest=std::collections::BTreeMap::new();
        for record in records {latest.insert(record.enrollment.endpoint.identity.clone(),record);}
        enrollments.extend(latest.into_values().filter(|record|record.state!="revoked" && record.enrollment.endpoint.identity.host!=id && body["inventory"].get(&record.enrollment.endpoint.identity.host).is_some() && record.enrollment.validate().is_ok()).map(|record|record.enrollment));
        body["deployment_peers"]=json!(enrollments);
        let applied=remote_body(service,caller,id,invocation(CommandId::InternalHostApply),Some(body.to_string())).await?;
        if !applied.ok {
            let failure=applied.error.unwrap_or_else(||error("delegation_invalid","worker omitted publication result"));
            if failure.code=="move_in_progress" {
                return Ok(json!({"ok":true,"version":version,"python":null,"framework_digest":null,"upgrade":upgraded,"config_pending":true,"config_error":failure}));
            }
            return Err(failure);
        }
        let mut init=invocation(CommandId::Init);
        init.arguments.insert("host_mode".into(),json!(true));
        let initialized=remote(service,caller,id,init).await?;
        if !initialized.ok {return Err(initialized.error.unwrap_or_else(||error("delegation_invalid","worker initialization failed")));}
        let reply=service.writer.submit(DbRequest::ConfigControl(airship_engine::config::control::Request::PushAcknowledged {host:id.into(),digest:body["digest"].as_str().ok_or_else(||error("internal","publication digest is missing"))?.into()})).await.map_err(storage_error)?;
        if !matches!(reply,DbReply::ConfigControlled(_)) {return Err(error("internal","unexpected publication acknowledgment"));}
        Ok(json!({"ok":true,"version":version,"python":null,"framework_digest":airship_engine::config::document::digest(&body["framework_sync"])?,"upgrade":upgraded}))
    }.await;
    revalidate_mutation(service, caller).await?;
    let saved = match &result {
        Ok(data) => data.clone(),
        Err(failure) => json!({"ok":false,"error":failure}),
    };
    inventory::request(
        &service.writer,
        Request::DeployFinished(deploy::Finished {
            authorization: Authorization::for_caller(caller, false, None)
                .map_err(storage_error)?
                .at_policy(framework::policy(service).await?),
            operation: intent["operation"]
                .as_str()
                .ok_or_else(|| error("internal", "deployment operation is missing"))?
                .into(),
            result: saved,
            succeeded: result.is_ok(),
        }),
    )
    .await
    .map_err(storage_error)?;
    result
}

pub(super) async fn deploy(
    service: &Service,
    caller: &mut VerifiedCaller,
    request: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    authorized_deployment(caller)?;
    if !Document::load(&service.home)?.controller {
        return Err(error(
            "not_controller",
            "host deployment requires the controller",
        ));
    }
    let id = text(request, "id");
    let mut ids = if id == "all" {
        Config::load(&service.home)?.hosts
    } else {
        vec![id.into()]
    };
    ids.sort_by_key(|id| id == &service.host);
    let key = key.ok_or_else(|| error("bad_args", "host deploy requires a request key"))?;
    let mut hosts = serde_json::Map::new();
    let mut failed = false;
    for id in ids {
        if !config_host(service, &id)? {
            return Err(error("host_not_found", "host is absent from inventory"));
        }
        match deploy_one(
            service,
            caller,
            &id,
            key.clone(),
            flag(request, "dry_run"),
            None,
        )
        .await
        {
            Ok(data) => {
                hosts.insert(id, data);
            }
            Err(failure) => {
                failed = true;
                hosts.insert(id,json!({"ok":false,"version":null,"python":null,"framework_digest":null,"error":failure}));
            }
        }
    }
    let data = json!({"hosts":hosts});
    if failed {
        let mut failure = error("partial", "some hosts could not be deployed");
        failure.details = json!({"data":data});
        Err(failure)
    } else {
        Ok((data, None))
    }
}
