use super::*;

pub(super) async fn finish_uninstall_request(
    home: &Path,
    invocation: Invocation,
) -> Result<Value, ErrorRecord> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        match request(home, invocation.clone()).await {
            Ok(data) if data["completed"] == true => return Ok(data),
            Ok(_) => {}
            Err(failure)
                if ["service_unavailable", "busy", "store_busy"]
                    .contains(&failure.code.as_str()) => {}
            Err(failure) => return Err(failure),
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(error(
                "service_unavailable",
                "uninstall handoff pending; retry uninstall",
            ));
        }
    }
}

pub(crate) async fn upload(
    home: &Path,
    destination: &str,
    content: airship_protocol::ipc::bulk::Content,
    file: &mut std::fs::File,
    dry_run: bool,
) -> Result<Value, ErrorRecord> {
    let (mut stream, generation, _) = connect(home).await?;
    let key = RequestKey::generate(service::now()).map_err(service::storage_error)?;
    let id = key.random.clone();
    wire::send(
        &mut stream,
        Message::UploadRequest {
            id: id.clone(),
            generation,
            request_key: airship_protocol::ipc::RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            destination: destination.into(),
            content: content.clone(),
            dry_run,
        },
    )
    .await
    .map_err(|_| unavailable())?;
    let ready = wire::receive(&mut stream)
        .await
        .map_err(|_| unavailable())?;
    match ready {
        Message::UploadReady { id: received } if received == id => {}
        Message::Reply { envelope, .. } => {
            return Err(envelope
                .error
                .unwrap_or_else(|| error("internal", "upload refused without an error")));
        }
        _ => {
            return Err(error(
                "delegation_invalid",
                "invalid upload readiness reply",
            ));
        }
    }
    wire::send_binary(&mut stream, &content, file)
        .await
        .map_err(|e| error("unreachable", e.to_string()))?;
    let mut operation = None;
    loop {
        match wire::receive(&mut stream).await {
            Ok(Message::Accepted {
                id: received,
                operation_id,
                ..
            }) if received == id => {
                eprintln!("operation: {}", operation_id.as_str());
                operation = Some(operation_id);
            }
            Ok(Message::Reply {
                id: received,
                envelope,
                ..
            }) if received == id => {
                if envelope.ok {
                    return Ok(envelope.data);
                }
                return Err(envelope
                    .error
                    .unwrap_or_else(|| error("internal", "upload failed without an error")));
            }
            _ => {
                let mut failure = error(
                    "operation_outcome_unknown",
                    "upload connection ended before the result",
                );
                failure.details = json!({"request_key":{"random":id,"issued_at":key.issued_at},"operation_id":operation.as_ref().map(|id|id.as_str()),"inspect":operation.as_ref().map(|id|format!("airship operation show {} --host {destination}",id.as_str()))});
                return Err(failure);
            }
        }
    }
}

pub fn host_upgrade_owner(args: &[String]) -> Option<std::process::ExitCode> {
    if args.first().is_none_or(|arg| arg != "_host-upgrade-owner") {
        return None;
    }
    let result = (|| -> Result<Value, ErrorRecord> {
        if !(args.len() == 1 || args.len() == 2 && args[1] == "--rollback")
            || std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1")
        {
            return Err(error(
                "invalid_value",
                "native upgrade requires an injected fixture runner in tests",
            ));
        }
        let mut input = Vec::new();
        io::stdin()
            .lock()
            .take(64 * 1024 + 1)
            .read_to_end(&mut input)
            .map_err(|_| error("invalid_value", "upgrade permit unavailable"))?;
        if input.len() > 64 * 1024 {
            return Err(error("invalid_value", "upgrade permit exceeds bounds"));
        }
        let permit: airship_engine::host::deploy::upgrade::Permit = serde_json::from_slice(&input)
            .map_err(|_| error("invalid_value", "invalid upgrade permit"))?;
        if permit.plan.home != airship_engine::config::home() {
            return Err(error(
                "invalid_value",
                "upgrade home does not match its permit",
            ));
        }
        airship_engine::host::deploy::upgrade::execute(
            &permit,
            args.len() == 2,
            &airship_engine::install::manager::NativeServiceManager,
            &airship_engine::host::deploy::upgrade::NativeProbe,
        )
    })();
    Some(match result {
        Ok(data) => {
            use std::io::Write;
            std::process::ExitCode::from(u8::from(writeln!(io::stdout().lock(), "{data}").is_err()))
        }
        Err(failure) => {
            eprintln!("native upgrade failed [{}]", failure.code);
            std::process::ExitCode::FAILURE
        }
    })
}

pub(super) async fn complete_local_upgrade(
    home: &Path,
    envelope: &mut airship_protocol::public::Envelope,
    invocation: &Invocation,
    key: RequestKey,
) -> Result<(), ErrorRecord> {
    use airship_engine::host::deploy::upgrade;
    let local = envelope.data["hosts"]
        .as_object()
        .and_then(|hosts| {
            hosts
                .iter()
                .find(|(_, row)| row["local_upgrade"].is_object())
        })
        .map(|(id, row)| (id.clone(), row["local_upgrade"].clone()));
    let Some((id, permit)) = local else {
        return Ok(());
    };
    let permit: upgrade::Permit = serde_json::from_value(permit)
        .map_err(|_| error("invalid_value", "invalid local upgrade permit"))?;
    if permit.plan.host != id {
        return Err(error(
            "delegation_invalid",
            "controller upgrade permit target mismatch",
        ));
    }
    let local_host = airship_engine::config::Config::load(home)?.host;
    let execution = if id == local_host {
        if permit.plan.home != home {
            return Err(error(
                "delegation_invalid",
                "local upgrade permit home mismatch",
            ));
        }
        tokio::task::spawn_blocking(move || {
            upgrade::execute(
                &permit,
                false,
                &airship_engine::install::manager::NativeServiceManager,
                &upgrade::NativeProbe,
            )
        })
        .await
    } else {
        let document = airship_engine::config::document::Document::load(home)?;
        let alias = document.raw["hosts"][&id]["ssh"]
            .as_str()
            .ok_or_else(|| error("host_not_found", "controller upgrade SSH route is missing"))?;
        let route = service::host_cmds::deployment_route(home, alias)?;
        tokio::task::spawn_blocking(move || {
            upgrade::invoke(
                &airship_engine::host::deploy::NativeRunner,
                &route,
                &permit,
                false,
            )
        })
        .await
    }
    .map_err(|_| {
        error(
            "operation_outcome_unknown",
            "controller upgrade helper failed",
        )
    })?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    loop {
        if connect(home).await.is_ok() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(error(
                "operation_outcome_unknown",
                "controller upgrade restart could not be verified",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut continuation = invocation.clone();
    continuation.arguments.insert("id".into(), json!(id));
    let mut finalized = Box::pin(request_envelope_key(
        home,
        continuation.clone(),
        Some(key.clone()),
        false,
        None,
    ))
    .await?;
    while !finalized.ok
        && finalized.error.as_ref().is_some_and(|failure| {
            ["unreachable", "service_unavailable", "partial"].contains(&failure.code.as_str())
        })
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(200)).await;
        finalized = Box::pin(request_envelope_key(
            home,
            continuation.clone(),
            Some(key.clone()),
            false,
            None,
        ))
        .await?;
    }
    let confirmed = finalized.ok && finalized.data["hosts"][&id]["ok"] == true;
    if finalized.ok {
        envelope.data["hosts"][&id] = finalized.data["hosts"][&id].clone();
    } else {
        envelope.data["hosts"][&id] = json!({"ok":false,"error":finalized.error});
        if execution.is_ok() {
            return Err(error(
                "operation_outcome_unknown",
                "controller upgrade completion is pending",
            ));
        }
    }
    if let Some(failure) = envelope.error.as_mut() {
        failure.details["data"] = envelope.data.clone();
    }
    if let Err(mut failure) = execution
        && !confirmed
    {
        if !failure.details.is_object() {
            failure.details = json!({});
        }
        failure.details["hosts"] = envelope.data["hosts"].clone();
        return Err(failure);
    }
    Ok(())
}
