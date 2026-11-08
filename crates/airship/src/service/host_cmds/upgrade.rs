use super::*;

async fn upgrade_request(
    service: &Service,
    request: airship_engine::host::deploy::upgrade::Request,
) -> Result<Value, ErrorRecord> {
    use airship_engine::{host::deploy::upgrade, transport::inventory};
    use std::sync::atomic::Ordering;
    let preparing = matches!(&request, upgrade::Request::Prepare { .. });
    let finishing = matches!(&request, upgrade::Request::Finish { .. });
    let _tick = if preparing {
        Some(service.tick_gate.lock().await)
    } else {
        None
    };
    if preparing {
        service
            .maintenance
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| error("busy", "host maintenance is already active"))?;
        service.upgrade_maintenance.store(true, Ordering::Release);
    }
    let result = inventory::request(&service.writer, inventory::Request::Upgrade(request))
        .await
        .map_err(|failure| match failure {
            storage::Error::InvalidRequest("upgrade_active_moves") => error(
                "move_in_progress",
                "resolve active moves before upgrading this host",
            ),
            storage::Error::InvalidRequest("upgrade_uncertain_operations") => {
                let mut e = error(
                    "operation_outcome_unknown",
                    "resolve unfinished or uncertain operations before upgrading this host",
                );
                e.hint = Some("airship operation ls --state unknown".into());
                e
            }
            other => storage_error(other),
        })
        .and_then(|reply| match reply {
            inventory::Reply::Deployment(value) => Ok(value),
            _ => Err(error("internal", "unexpected upgrade writer reply")),
        });
    if preparing && result.is_err() || finishing && result.is_ok() {
        service.upgrade_maintenance.store(false, Ordering::Release);
        service.maintenance.store(false, Ordering::Release);
    }
    result
}

pub(in crate::service) async fn upgrade_control(
    service: &Service,
    caller: &VerifiedCaller,
    body: &Value,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    use airship_engine::host::deploy::upgrade;
    authorized_deployment(caller)?;
    let airship_engine::identity::VerificationEvidence::Delegated(evidence) =
        caller.verification_evidence()
    else {
        return Err(error(
            "delegation_invalid",
            "upgrade preparation requires the enrolled controller",
        ));
    };
    let document = Document::load(&service.home)?;
    let enrolled = airship_engine::config::document::read(&document.path)?;
    if document.controller
        || enrolled["controller"] != evidence.binding().origin.identity.host
        || body["self"] != service.host
    {
        return Err(error(
            "delegation_invalid",
            "upgrade does not match the enrolled controller and destination",
        ));
    }
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    let request = if body["phase"] == "prepare" {
        let key =
            key.ok_or_else(|| error("bad_args", "upgrade preparation requires a request key"))?;
        upgrade::Request::Prepare {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            artifact: body["artifact"]
                .as_str()
                .ok_or_else(|| error("invalid_value", "upgrade artifact is missing"))?
                .into(),
            token: body["token"]
                .as_str()
                .ok_or_else(|| error("invalid_value", "upgrade token is missing"))?
                .into(),
        }
    } else if body["phase"] == "finish" {
        upgrade::Request::Finish {
            authorization,
            operation: body["operation"]
                .as_str()
                .ok_or_else(|| error("invalid_value", "upgrade operation is missing"))?
                .into(),
            token: body["token"]
                .as_str()
                .ok_or_else(|| error("invalid_value", "upgrade token is missing"))?
                .into(),
            succeeded: body["succeeded"]
                .as_bool()
                .ok_or_else(|| error("invalid_value", "upgrade result is missing"))?,
        }
    } else {
        return Err(error("invalid_value", "invalid upgrade phase"));
    };
    Ok((upgrade_request(service, request).await?, None))
}

pub(super) async fn upgrade_remote(
    service: &Service,
    caller: &mut VerifiedCaller,
    id: &str,
    route: &airship_engine::transport::ssh::SshRoute,
    target: &airship_engine::host::deploy::Target,
    artifact: &airship_engine::host::deploy::Artifact,
) -> Result<Value, ErrorRecord> {
    use airship_engine::host::deploy::{self, upgrade};
    let token = airship_engine::operations::random_hex(32).map_err(storage_error)?;
    let body = json!({"schema":"airship/host-upgrade/v1","self":id,"phase":"prepare","artifact":artifact.sha256,"token":token});
    let prepared = remote_body(
        service,
        caller,
        id,
        invocation(CommandId::InternalHostApply),
        Some(body.to_string()),
    )
    .await?;
    if !prepared.ok {
        return Err(prepared
            .error
            .unwrap_or_else(|| error("preflight_failed", "host upgrade preparation failed")));
    }
    let permit: upgrade::Permit = serde_json::from_value(prepared.data)
        .map_err(|_| error("delegation_invalid", "invalid host upgrade permit"))?;
    if permit.plan.host != id
        || permit.plan.home != Path::new(&target.home)
        || permit.plan.artifact != artifact.sha256
        || permit.token != token
    {
        return Err(error(
            "delegation_invalid",
            "host upgrade permit does not match the requested artifact",
        ));
    }
    let route = airship_engine::transport::ssh::SshRoute {
        executable: route.executable.clone(),
        alias: route.alias.clone(),
        options: route.options.clone(),
        binary: route.binary.clone(),
    };
    let target = deploy::Target {
        platform: target.platform,
        home: target.home.clone(),
    };
    let bytes = artifact.bytes.clone();
    let artifact = deploy::Artifact {
        bytes,
        sha256: artifact.sha256.clone(),
        source: artifact.source.clone(),
    };
    let execution_permit = permit.clone();
    let execution = tokio::task::spawn_blocking(move || {
        upgrade::stage(&deploy::NativeRunner, &route, &target, &artifact)?;
        upgrade::invoke(&deploy::NativeRunner, &route, &execution_permit, false)
    })
    .await
    .map_err(|_| error("operation_outcome_unknown", "upgrade helper task failed"))?;
    let verified = match execution {
        Ok(data) => {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            loop {
                match remote(service, caller, id, invocation(CommandId::Whoami)).await {
                    Ok(envelope)
                        if envelope.ok
                            && envelope.schema == airship_protocol::SCHEMA
                            && envelope.host == id =>
                    {
                        break Ok(data);
                    }
                    Ok(envelope) => {
                        break Err(envelope.error.unwrap_or_else(|| {
                            error(
                                "version_skew",
                                "upgraded peer rejected its authenticated handshake",
                            )
                        }));
                    }
                    Err(_) if tokio::time::Instant::now() < deadline => {
                        tokio::time::sleep(Duration::from_millis(200)).await
                    }
                    Err(failure) => break Err(failure),
                }
            }
        }
        Err(failure) => Err(failure),
    };
    let succeeded = verified.is_ok();
    if !succeeded {
        let route = deployment_route(
            &service.home,
            Document::load(&service.home)?.raw["hosts"][id]["ssh"]
                .as_str()
                .ok_or_else(|| error("host_not_found", "upgrade route disappeared"))?,
        )?;
        let permit = permit.clone();
        let _ = tokio::task::spawn_blocking(move || {
            upgrade::invoke(&deploy::NativeRunner, &route, &permit, true)
        })
        .await;
    }
    let finish = json!({"schema":"airship/host-upgrade/v1","self":id,"phase":"finish","operation":permit.operation,"token":permit.token,"succeeded":succeeded});
    let finalized = remote_body(
        service,
        caller,
        id,
        invocation(CommandId::InternalHostApply),
        Some(finish.to_string()),
    )
    .await;
    if succeeded {
        let envelope = finalized?;
        if !envelope.ok {
            return Err(envelope.error.unwrap_or_else(|| {
                error(
                    "operation_outcome_unknown",
                    "upgrade completion could not be recorded",
                )
            }));
        }
    }
    verified
}

pub(super) async fn deploy_local(
    service: &Service,
    caller: &mut VerifiedCaller,
    key: airship_protocol::ipc::RequestKey,
    dry_run: bool,
) -> Result<Value, ErrorRecord> {
    use airship_engine::host::deploy::{self, upgrade};
    if dry_run {
        return Ok(json!({"dry_run":true,"host":service.host,"would_deploy":true,"local":true}));
    }
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    let pending = upgrade_request(
        service,
        upgrade::Request::Pending {
            authorization: authorization.clone(),
        },
    )
    .await?;
    let token =
        airship_engine::operations::hash(format!("{}:{}", key.random, key.issued_at).as_bytes());
    if !pending.is_null() {
        let plan: upgrade::Plan = serde_json::from_value(pending["plan"].clone())
            .map_err(|_| error("internal", "invalid pending upgrade"))?;
        if plan.token_hash != airship_engine::operations::hash(token.as_bytes())
            || !["prepared", "starting", "rollback"]
                .contains(&pending["phase"].as_str().unwrap_or_default())
        {
            return Err(error(
                "operation_outcome_unknown",
                "an earlier host upgrade requires operation inspection",
            ));
        }
        let succeeded = pending["phase"] == "starting";
        return upgrade_request(
            service,
            upgrade::Request::Finish {
                authorization,
                operation: pending["operation"]
                    .as_str()
                    .ok_or_else(|| error("internal", "pending upgrade has no operation"))?
                    .into(),
                token,
                succeeded,
            },
        )
        .await;
    }
    if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1") {
        return Err(error(
            "invalid_value",
            "native deployment tests require injected lifecycle operations",
        ));
    }
    let home = service.home.clone();
    let artifact = tokio::task::spawn_blocking(move || {
        let executable = std::env::current_exe()
            .map_err(|_| error("internal", "deployment executable unavailable"))?;
        let platform = deploy::Platform::parse(std::env::consts::OS, std::env::consts::ARCH)?;
        deploy::resolve_for_executable(
            platform,
            &deploy::artifact_directories(&home, &executable),
            &executable,
        )
    })
    .await
    .map_err(|_| error("internal", "local artifact inspection failed"))??;
    let home = service.home.clone();
    let installed = tokio::task::spawn_blocking(move || deploy::installed_digest(&home))
        .await
        .map_err(|_| error("internal", "controller binary inspection failed"))??;
    if installed == artifact.sha256 {
        return Ok(
            json!({"ok":true,"version":airship_protocol::VERSION,"python":null,"framework_digest":null,"local":true,"upgraded":false}),
        );
    }
    revalidate_mutation(service, caller).await?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    let prepared = upgrade_request(
        service,
        upgrade::Request::Prepare {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            artifact: artifact.sha256.clone(),
            token,
        },
    )
    .await?;
    let permit: upgrade::Permit = serde_json::from_value(prepared.clone())
        .map_err(|_| error("internal", "controller upgrade permit is invalid"))?;
    let home = service.home.clone();
    let staged = tokio::task::spawn_blocking(move || upgrade::stage_local(&home, &artifact))
        .await
        .map_err(|_| {
            error(
                "operation_outcome_unknown",
                "controller upgrade staging task failed",
            )
        })?;
    if let Err(failure) = staged {
        let authorization = Authorization::for_caller(caller, false, None)
            .map_err(storage_error)?
            .at_policy(framework::policy(service).await?);
        let _ = upgrade_request(
            service,
            upgrade::Request::Finish {
                authorization,
                operation: permit.operation,
                token: permit.token,
                succeeded: false,
            },
        )
        .await;
        return Err(failure);
    }
    Ok(json!({"local_upgrade":prepared,"python":null,"framework_digest":null,"local":true}))
}

pub(super) fn upgrade_version(
    route: &airship_engine::transport::ssh::SshRoute,
    target: &airship_engine::host::deploy::Target,
) -> Result<String, ErrorRecord> {
    use airship_engine::host::deploy::{self, Runner};
    let command = format!(
        "AIRSHIP_HOME={} {} version --json",
        deploy::quote(&target.home),
        deploy::quote(&format!("{}/bin/airship", target.home))
    );
    let output = deploy::NativeRunner.run(route, &command, &[])?;
    deploy::native_version_response(&output)
}
