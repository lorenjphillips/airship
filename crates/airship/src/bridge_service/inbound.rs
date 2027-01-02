use super::*;

pub(crate) async fn inbound(stream: UnixStream, service: Arc<Service>) -> io::Result<()> {
    let peer = PeerCredentials::from_stream(&stream)?;
    if peer.uid != service.uid {
        return Err(io::Error::other("bridge peer UID mismatch"));
    }
    let context = context(&service)
        .await
        .map_err(|e| io::Error::other(e.message))?;
    let channel = AuthenticatedChannel::accept_enrolled(
        stream,
        &context.identity,
        &context.trust,
        &context.pool,
    )
    .await
    .map_err(io::Error::other)?;
    let authority = channel.authority().clone();
    match race(authority.cancelled(), Box::pin(serve(channel, service))).await {
        Left(()) => Ok(()),
        Right(result) => result,
    }
}

async fn serve(
    mut channel: AuthenticatedChannel<UnixStream>,
    service: Arc<Service>,
) -> io::Result<()> {
    let mut shutdown = service.stop.subscribe();
    loop {
        let request = match race(shutdown.changed(), channel.receive_request()).await {
            Left(_) => return Ok(()),
            Right(request) => request.map_err(io::Error::other)?,
        };
        let mut caller = identity::verify_delegate(&request, &Restrictions::default())
            .map_err(io::Error::other)?;
        let delegated = request.request();
        if let Some(content) = request.upload().cloned() {
            let _lease = super::super::session_cmds::upload::Lease::new(&service.host)
                .map_err(|e| io::Error::other(e.message))?;
            super::super::session_cmds::upload::admit(&service, &mut caller)
                .await
                .map_err(|e| io::Error::other(e.message))?;
            admit_target(&service, delegated)
                .await
                .map_err(|e| io::Error::other(e.message))?;
            let mut file = super::super::session_cmds::upload::spool()?;
            channel
                .receive_upload(&request, &mut file)
                .await
                .map_err(io::Error::other)?;
            super::super::session_cmds::upload::receive(
                &service,
                &mut caller,
                super::super::session_cmds::upload::UploadRequest {
                    key: delegated.request_key.clone(),
                    content,
                    dry_run: delegated.invocation.options.get("dry_run")
                        == Some(&Value::Bool(true)),
                },
                file,
                &mut ReplySink::Delegated(&mut channel, &request),
                delegated.request_key.random.clone(),
            )
            .await?;
            continue;
        }
        let heartbeat = channel
            .capabilities()
            .iter()
            .any(|cap| cap == airship_protocol::ipc::STATUS_HEARTBEAT);
        let (mut requests, responder) = channel.requests().map_err(io::Error::other)?;
        let capacity = Arc::new(Semaphore::new(8));
        let first_permit = capacity
            .clone()
            .acquire_owned()
            .await
            .map_err(io::Error::other)?;
        let (received, mut incoming) = tokio::sync::mpsc::channel(8);
        let mut reader = JoinSet::new();
        reader.spawn(async move {
            loop {
                let Ok(permit) = capacity.clone().acquire_owned().await else {
                    break;
                };
                let request = requests.receive().await;
                let ended = request.is_err();
                if received.send((request, permit)).await.is_err() || ended {
                    break;
                }
            }
        });
        let mut tasks = JoinSet::new();
        let mut next = Some((Ok(request), first_permit));
        loop {
            while tasks.len() >= 8 {
                let result = tasks
                    .join_next()
                    .await
                    .ok_or_else(|| io::Error::other("bridge tasks unavailable"))?;
                result.map_err(io::Error::other)??;
            }
            let (request, connection_permit) = if let Some(request) = next.take() {
                request
            } else if tasks.is_empty() {
                match race(shutdown.changed(), incoming.recv()).await {
                    Left(_) => return Ok(()),
                    Right(Some(request)) => request,
                    Right(None) => return Ok(()),
                }
            } else {
                match race(shutdown.changed(), race(tasks.join_next(), incoming.recv())).await {
                    Left(_) => return Ok(()),
                    Right(Left(Some(result))) => {
                        result.map_err(io::Error::other)??;
                        continue;
                    }
                    Right(Left(None)) => continue,
                    Right(Right(Some(request))) => request,
                    Right(Right(None)) => return Ok(()),
                }
            };
            let request = request.map_err(io::Error::other)?;
            let permit = service
                .ingress
                .clone()
                .try_acquire_owned()
                .map_err(|_| io::Error::other("bridge request capacity exhausted"))?;
            let service = service.clone();
            let responder = responder.clone();
            tasks.spawn(async move {
                let _permit = permit;
                let _connection_permit = connection_permit;
                execute_request(
                    &service,
                    &request,
                    heartbeat,
                    &mut ReplySink::Multiplexed(&responder, &request),
                )
                .await
            });
        }
    }
}

async fn execute_request(
    service: &Arc<Service>,
    request: &transport::DelegatedCaller,
    heartbeat: bool,
    sink: &mut ReplySink<'_>,
) -> io::Result<()> {
    let mut caller =
        identity::verify_delegate(request, &Restrictions::default()).map_err(io::Error::other)?;
    let delegated = request.request();
    let invocation = &delegated.invocation;
    let result = match admit_target(service, delegated).await {
        Ok(invocation) if invocation.command == CommandId::Status && flag(&invocation, "watch") => {
            watch_hosts::changed_status(
                service,
                &mut caller,
                &invocation,
                delegated.body.as_deref(),
                heartbeat,
            )
            .await
        }
        Ok(invocation) => {
            let provider = matches!(
                invocation.command,
                CommandId::ProvidersAdd | CommandId::ProvidersKey
            );
            let secret = if provider {
                transport::provider_input::decode(&invocation, delegated.body.as_deref())
                    .map_err(failure)
            } else {
                Ok(None)
            };
            match secret {
                Ok(secret) => {
                    dispatch_secret(
                        service,
                        &mut caller,
                        &invocation,
                        Some(delegated.request_key.clone()),
                        if provider {
                            None
                        } else {
                            delegated.body.as_deref()
                        },
                        secret,
                    )
                    .await
                }
                Err(failure) => Err(failure),
            }
        }
        Err(failure) => Err(failure),
    };
    finish(
        service,
        result,
        delegated.request_key.random.clone(),
        invocation.command.wire(),
        sink,
    )
    .await?;
    Ok(())
}

async fn admit_target(
    service: &Service,
    request: &airship_protocol::ipc::DelegatedRequest,
) -> Result<Invocation, ErrorRecord> {
    let mut invocation = request.invocation.clone();
    if matches!(
        request.caller.principal,
        airship_protocol::ipc::DelegatedPrincipal::MoveJob { .. }
    ) {
        transport::move_scope::admit(request).map_err(failure)?;
        return Ok(invocation);
    }
    if let Some(expected) = &request.scope.unit {
        let target = text(&invocation, "target");
        let name = match target.split_once(':') {
            Some((host, name)) if host == service.host => name,
            Some(_) => {
                return Err(error(
                    "delegation_invalid",
                    "target host exceeds delegated scope",
                ));
            }
            None => target,
        };
        if name.is_empty() {
            return Err(error("delegation_invalid", "unit scope requires a target"));
        }
        let snapshot = units::snapshot(service).await?;
        let unit = airship_engine::units::resolve_target(&snapshot.units, name)
            .filter(|unit| unit.closed.is_none())
            .ok_or_else(|| error("unit_not_found", "delegated target was not found"))?;
        if &unit.id != expected {
            return Err(error(
                "delegation_invalid",
                "target exceeds delegated unit scope",
            ));
        }
        invocation.arguments.insert("target".into(), json!(unit.id));
    }
    Ok(invocation)
}

pub(super) async fn revalidate(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> Result<(), ErrorRecord> {
    if let VerificationEvidence::Delegated(evidence) = caller.verification_evidence() {
        let (target, _) = evidence
            .doctor_peer()
            .map_err(|_| error("delegation_invalid", "onward forwarding is refused"))?;
        if transport::doctor_scope::plain(invocation, target) {
            return Ok(());
        }
        return Err(error(
            "delegation_invalid",
            "only the requested terminal doctor probe may be forwarded",
        ));
    }
    if !matches!(
        caller.verification_evidence(),
        VerificationEvidence::Local(_)
    ) {
        return Err(error("delegation_invalid", "onward forwarding is refused"));
    }
    service.revalidate(caller, CallerCheck::Helpers).await?;
    caller
        .require_verified()
        .map_err(|e| error(e.code(), e.to_string()))?;
    if matches!(caller.principal(), Principal::Helper { .. }) {
        airship_engine::operations::authorize_callback(caller, invocation, None)
            .map_err(storage_error)?;
        if !matches!(
            invocation.command,
            CommandId::Status
                | CommandId::Ls
                | CommandId::Show
                | CommandId::Whoami
                | CommandId::Guide
                | CommandId::Transcript
                | CommandId::DecisionsLs
                | CommandId::DecisionsGet
        ) {
            return Err(error(
                "operator_only",
                "remote helper callbacks are read only",
            ));
        }
    }
    Ok(())
}
