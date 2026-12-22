use super::*;

pub(super) fn explain(caller: &VerifiedCaller, mut failure: ErrorRecord) -> ErrorRecord {
    if failure.code == "caller_unverified"
        && let Some(refusal) = caller.refusal()
    {
        failure.message = refusal.message().into();
        if !failure.details.is_object() {
            failure.details = json!({});
        }
        failure.details["reason"] = json!(format!("{refusal:?}"));
        failure.hint.get_or_insert_with(|| {
            "Run `airship whoami` from the same place to see how the service classifies this caller.".into()
        });
    }
    failure
}

pub(super) fn refused(
    command: &str,
    host: &str,
    caller: &VerifiedCaller,
    failure: ErrorRecord,
) -> Envelope {
    Envelope::failure(command, host, explain(caller, failure))
}

pub(super) fn external(caller: &VerifiedCaller) -> Result<(), ErrorRecord> {
    caller
        .require_verified()
        .map_err(|e| explain(caller, error(e.code(), e.to_string())))?;
    match caller.principal() {
        Principal::External { .. } => Ok(()),
        Principal::Unit { .. } => Err(error(
            "operator_only",
            "command requires the operator and this caller is a managed unit; run it from the app or a terminal outside managed panes",
        )),
        _ => Err(error(
            "operator_only",
            "command requires verified external authority",
        )),
    }
}

pub(super) async fn connection(
    mut stream: UnixStream,
    service: Arc<Service>,
    mut admission: lifecycle::Admission,
) -> io::Result<()> {
    let peer = PeerCredentials::from_stream(&stream)?;
    let verified = async {
        let roots = service.current_roots().await?;
        identity::verify_local_with_helpers(
            peer,
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &roots),
            &framework::roots(&service).await?,
        )
        .map_err(|failure| {
            error(
                failure.code(),
                "service caller identity could not be verified",
            )
        })
    }
    .await;
    let mut caller = match verified {
        Ok(caller) => caller,
        Err(failure) => {
            let envelope = Envelope::failure("hello", &service.host, failure);
            return wire::send(
                &mut stream,
                Message::Reply {
                    id: "hello".into(),
                    exit: envelope.exit_code(),
                    envelope,
                    operation_id: None,
                },
            )
            .await;
        }
    };
    let hello = tokio::time::timeout(
        Duration::from_secs(2),
        wire::receive_charged(&mut stream, service.ingress.clone()),
    )
    .await
    .map_err(io::Error::other)??;
    if !matches!(hello.0, Message::Hello { .. }) {
        return Err(io::Error::other("expected hello"));
    }
    drop(hello);
    wire::send(
        &mut stream,
        Message::Hello {
            supported_minor: vec![0],
            host_id: service.host.clone(),
            generation: service.generation.clone(),
            capabilities: vec!["status".into(), "operations".into()],
            limits: json!({"frame_bytes": 1048576, "schema_version": 2, "peers": bridge::health::peers(&service.home)}),
        },
    )
    .await?;
    let mut shutdown = service.stop.subscribe();
    let (message, _charge) = match race(
        tokio::time::timeout(
            Duration::from_secs(30),
            wire::receive_charged(&mut stream, service.ingress.clone()),
        ),
        shutdown.changed(),
    )
    .await
    {
        Left(message) => message.map_err(io::Error::other)??,
        Right(_) => return Ok(()),
    };
    match message {
        Message::UploadRequest {
            id,
            generation,
            request_key,
            destination,
            content,
            dry_run,
        } => {
            let admission = async {
                if generation != service.generation {
                    let mut failure = error("idempotency_conflict", "database generation changed");
                    failure.details = json!({"reason":"generation"});
                    return Err(failure);
                }
                content.validate(airship_protocol::ipc::bulk::BINARY_LIMIT).map_err(|failure| {
                    let mut record = error("upload_too_large", failure.to_string());
                    record.details = json!({"bytes":content.bytes,"limit":airship_protocol::ipc::bulk::BINARY_LIMIT}); record
                })?;
                session_cmds::upload::admit(&service, &mut caller).await?;
                if destination != service.host && !Config::load(&service.home)?.hosts.contains(&destination) { return Err(error("host_not_found", "upload destination is not configured")); }
                let lease = session_cmds::upload::Lease::new(&destination)?;
                let file = session_cmds::upload::spool().map_err(|e| error("internal", e.to_string()))?;
                Ok((lease, file))
            }.await;
            let (_lease, mut file) = match admission {
                Ok(admission) => admission,
                Err(failure) => {
                    let envelope =
                        Envelope::failure("_upload", &service.host, explain(&caller, failure));
                    return wire::send(
                        &mut stream,
                        Message::Reply {
                            id,
                            exit: envelope.exit_code(),
                            envelope,
                            operation_id: None,
                        },
                    )
                    .await;
                }
            };
            wire::send(&mut stream, Message::UploadReady { id: id.clone() }).await?;
            wire::receive_binary(&mut stream, &content, &mut file, service.ingress.clone()).await?;
            if destination == service.host {
                session_cmds::upload::receive(
                    &service,
                    &mut caller,
                    session_cmds::upload::UploadRequest {
                        key: request_key,
                        content,
                        dry_run,
                    },
                    file,
                    &mut ReplySink::Local(&mut stream),
                    id,
                )
                .await?;
            } else {
                bridge::upload(
                    &service,
                    &mut caller,
                    session_cmds::upload::UploadRequest {
                        key: request_key,
                        content,
                        dry_run,
                    },
                    &destination,
                    &mut file,
                    &mut stream,
                    &id,
                )
                .await?;
            }
        }
        Message::Request {
            id,
            generation,
            request_key,
            timeout_ms,
            invocation,
            secret_input,
        } => {
            let command = invocation.command.wire();
            if invocation.command == CommandId::Status
                && invocation.options.get("dry_run") != Some(&Value::Bool(true))
                && !service
                    .maintenance
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                let worker = service.clone();
                service
                    .jobs
                    .spawn(async move {
                        let _ = session_cmds::collect_status(&worker).await;
                    })
                    .await;
            }
            if timeout_ms > 0
                && timeout_ms <= 30000
                && generation == service.generation
                && bridge::route(
                    &service,
                    &mut caller,
                    &invocation,
                    request_key.clone(),
                    secret_input.as_ref(),
                    &id,
                    &mut stream,
                )
                .await?
            {
                return Ok(());
            }
            let result = if timeout_ms == 0 || timeout_ms > 30000 {
                Err(error("invalid_value", "request timeout outside bounds"))
            } else if generation != service.generation {
                let mut failure = error("idempotency_conflict", "database generation changed");
                failure.details = json!({"reason": "generation"});
                Err(failure)
            } else if let Err(failure) = admission.hold(&invocation) {
                Err(failure)
            } else {
                dispatch_secret(
                    &service,
                    &mut caller,
                    &invocation,
                    request_key,
                    None,
                    secret_input,
                )
                .await
            };
            if invocation.command == CommandId::InternalProviderExec && result.is_ok() {
                match runtime_cmds::provider_execution(&service, &caller, &invocation).await {
                    Ok(permit) => {
                        wire::send(
                            &mut stream,
                            Message::ProviderExecution {
                                id,
                                argv: permit.argv,
                                key_env: permit.key_env,
                                env: permit.env,
                                secret_input: permit.secret,
                            },
                        )
                        .await?
                    }
                    Err(failure) => {
                        let envelope = Envelope::failure(command, &service.host, failure);
                        wire::send(
                            &mut stream,
                            Message::Reply {
                                id,
                                exit: envelope.exit_code(),
                                envelope,
                                operation_id: None,
                            },
                        )
                        .await?;
                    }
                }
            } else {
                finish(
                    &service,
                    result,
                    id,
                    command,
                    &mut ReplySink::Local(&mut stream),
                )
                .await?;
            }
        }
        Message::Subscribe {
            id,
            view,
            cursor: requested,
        } => {
            if view.get("invocation").is_some() {
                let invocation: Invocation =
                    serde_json::from_value(view["invocation"].clone()).map_err(io::Error::other)?;
                return bridge::watch(stream, service, caller, id, invocation).await;
            }
            if view != json!({"command": "status"}) {
                return Err(io::Error::other("unknown subscription view"));
            }
            if caller.verified() {
                caller
                    .revalidate(
                        &NativeProcessInspector,
                        &scope(
                            &service.host,
                            service.uid,
                            &service
                                .current_roots()
                                .await
                                .map_err(|failure| io::Error::other(failure.message))?,
                        ),
                    )
                    .map_err(io::Error::other)?;
            }
            let authorization = read_authorization(&caller);
            let reply = service
                .writer
                .submit(DbRequest::SnapshotAndSubscribe {
                    authorization,
                    cursor: requested.map(|c| EngineCursor {
                        generation: c.generation,
                        seq: c.seq,
                    }),
                })
                .await
                .map_err(io::Error::other)?;
            let DbReply::Subscription(mut subscription) = reply else {
                return Err(io::Error::other("unexpected subscription result"));
            };
            let (mut reader, mut stream) = stream.into_split();
            let (incoming_tx, mut incoming) = tokio::sync::mpsc::channel(1);
            let mut readers = JoinSet::new();
            let ingress = service.ingress.clone();
            readers.spawn(async move {
                loop {
                    let message = wire::receive_subscription(&mut reader, ingress.clone()).await;
                    let closed = message.is_err();
                    if incoming_tx.send(message).await.is_err() || closed {
                        break;
                    }
                }
            });
            let mut snapshot_decisions = Vec::new();
            let mut snapshot_units = Arc::new(airship_engine::units::view::Snapshot::default());
            loop {
                let frame = match race(
                    shutdown.changed(),
                    race(subscription.next(), incoming.recv()),
                )
                .await
                {
                    Left(_) => return Ok(()),
                    Right(Left(frame)) => frame,
                    Right(Right(message)) => {
                        match message
                            .ok_or_else(|| io::Error::other("subscription input closed"))??
                            .0
                        {
                            Message::Subscribe { view, .. }
                                if view == json!({"command": "status", "refresh": true}) =>
                            {
                                let status = service
                                    .status()
                                    .await
                                    .map_err(|e| io::Error::other(e.message))?;
                                wire::send(
                                    &mut stream,
                                    Message::Event {
                                        id: id.clone(),
                                        cursor: cursor(status.cursor.clone()),
                                        entity_kind: "host".into(),
                                        entity_id: service.host.clone(),
                                        revision: status.cursor.seq,
                                        event_type: "refresh".into(),
                                        data: delivery::host_status(&service, &status, false)
                                            .await
                                            .map_err(|failure| io::Error::other(failure.message))?,
                                    },
                                )
                                .await?;
                                continue;
                            }
                            _ => return Err(io::Error::other("invalid subscription input")),
                        }
                    }
                };
                let Some(frame) = frame else {
                    return Ok(());
                };
                let message = match frame {
                    Frame::SnapshotBegin(watermark) => Message::SnapshotBegin {
                        id: id.clone(),
                        generation: watermark.generation.clone(),
                        watermark: cursor(watermark),
                    },
                    Frame::SnapshotChunk(decisions) => {
                        snapshot_decisions.extend(decisions);
                        continue;
                    }
                    Frame::SnapshotUnits(units) => {
                        snapshot_units = units.into_snapshot();
                        continue;
                    }
                    Frame::SnapshotEnd(watermark) => {
                        let status = Status {
                            host_identity: service.host.clone(),
                            cursor: watermark.clone(),
                            clock_floor: 0,
                            clock_lag: false,
                            decisions: std::mem::take(&mut snapshot_decisions),
                        };
                        let data = match delivery::host_status_with_view(
                            &service,
                            &status,
                            false,
                            Some(std::mem::take(&mut snapshot_units)),
                        )
                        .await
                        {
                            Ok(data) => data,
                            Err(failure) => {
                                wire::send(
                                    &mut stream,
                                    Message::ResyncRequired {
                                        id: id.clone(),
                                        reason: failure.message,
                                        earliest_cursor: cursor(watermark),
                                    },
                                )
                                .await?;
                                return Ok(());
                            }
                        };
                        wire::send(
                            &mut stream,
                            Message::SnapshotChunk {
                                id: id.clone(),
                                chunk_index: 0,
                                data,
                            },
                        )
                        .await?;
                        Message::SnapshotEnd {
                            id: id.clone(),
                            watermark: cursor(watermark),
                        }
                    }
                    Frame::CaughtUp(c) | Frame::Checkpoint(c) => Message::CaughtUp {
                        id: id.clone(),
                        cursor: cursor(c),
                    },
                    Frame::Event(event) => {
                        let status = service
                            .status()
                            .await
                            .map_err(|e| io::Error::other(e.message))?;
                        Message::Event {
                            id: id.clone(),
                            cursor: cursor(event.cursor.clone()),
                            entity_kind: if event.kind == "service.stop_requested" {
                                "service"
                            } else {
                                "host"
                            }
                            .into(),
                            entity_id: event.entity_id.clone(),
                            revision: event.revision,
                            event_type: event.kind.clone(),
                            data: delivery::host_status(&service, &status, false)
                                .await
                                .map_err(|failure| io::Error::other(failure.message))?,
                        }
                    }
                    Frame::ResyncRequired => Message::ResyncRequired {
                        id: id.clone(),
                        reason: "subscription bounds exceeded".into(),
                        earliest_cursor: Cursor {
                            generation: service.generation.clone(),
                            seq: 0,
                        },
                    },
                };
                let resync = send_watch_frame(&mut stream, message).await?;
                if resync {
                    return Ok(());
                }
            }
        }
        _ => return Err(io::Error::other("expected request or subscription")),
    }
    Ok(())
}

pub(super) async fn finish(
    service: &Arc<Service>,
    result: ReplyResult,
    id: String,
    command: &str,
    sink: &mut ReplySink<'_>,
) -> io::Result<()> {
    let (envelope, operation_id) = match result {
        Ok(DispatchReply {
            mut data,
            receipt,
            warnings,
            failure,
        }) => {
            if let Some(receipt) = &receipt {
                let sent = sink
                    .send(Message::Accepted {
                        id: id.clone(),
                        operation_id: receipt.operation.clone(),
                        cursor: receipt.cursor.clone(),
                    })
                    .await;
                if receipt.shutdown {
                    service.stop.send_replace(true);
                }
                sent?;
                if let Some(operation) = &receipt.delivery {
                    let armed = delivery::arm(service, operation).await;
                    let worker = service.clone();
                    let operation = operation.clone();
                    let (completed, outcome) = tokio::sync::oneshot::channel();
                    let result = if let Err(failure) = armed {
                        Err(failure)
                    } else {
                        service
                            .jobs
                            .spawn(async move {
                                let _ =
                                    completed.send(delivery::run_job(&worker, &operation).await);
                            })
                            .await;
                        if receipt.delivery_async {
                            Ok(None)
                        } else {
                            outcome.await.map_err(io::Error::other)?.map(Some)
                        }
                    };
                    match result {
                        Ok(None) => {}
                        Ok(Some(result)) => {
                            data = if command == "refresh" {
                                let mut refresh = data.clone();
                                refresh["delivery"] = result;
                                refresh
                            } else {
                                result
                            };
                        }
                        Err(mut failure) => {
                            if !failure.details.is_object() {
                                failure.details = json!({});
                            }
                            failure.details["operation_id"] = json!(receipt.operation.as_str());
                            failure.details["inspect"] = json!(format!(
                                "airship operation show {}",
                                receipt.operation.as_str()
                            ));
                            let envelope =
                                delivery::failure_envelope(command, &service.host, failure);
                            return sink
                                .send(Message::Reply {
                                    id,
                                    exit: envelope.exit_code(),
                                    envelope,
                                    operation_id: Some(receipt.operation.clone()),
                                })
                                .await;
                        }
                    }
                }
                if let Some((unit, key)) = &receipt.policy {
                    airship_engine::observations::request(
                        &service.writer,
                        airship_engine::observations::Request::Policy(
                            airship_engine::observations::policy::Request::Arm {
                                unit: unit.clone(),
                                key: key.clone(),
                            },
                        ),
                    )
                    .await
                    .map_err(io::Error::other)?;
                }
                if let Some((unit, _)) = &receipt.policy {
                    let snapshot = units::snapshot(service)
                        .await
                        .map_err(|failure| io::Error::other(failure.message))?;
                    if let Some(unit) = snapshot.units.iter().find(|row| &row.id == unit) {
                        observations::request_input_observation(service, unit)
                            .map_err(|failure| io::Error::other(failure.message))?;
                    }
                }
                if let Some(operation) = &receipt.job {
                    let current = units::snapshot(service)
                        .await
                        .map_err(|failure| io::Error::other(failure.message))?;
                    if current
                        .jobs
                        .iter()
                        .any(|job| job.operation == *operation && job.phase == "accepted")
                    {
                        let advanced = airship_engine::units::request(
                            &service.writer,
                            airship_engine::units::Request::JobPhase {
                                operation: operation.clone(),
                                from: "accepted".into(),
                                phase: "ready".into(),
                            },
                        )
                        .await;
                        match advanced {
                            Ok(_) | Err(storage::Error::RevisionChanged) => {}
                            Err(failure) => return Err(io::Error::other(failure)),
                        }
                    }
                    let worker = service.clone();
                    let operation = operation.clone();
                    let (completed, outcome) = tokio::sync::oneshot::channel();
                    let rehydrate_job = matches!(command, "_rehydrate" | "adopt");
                    service
                        .jobs
                        .spawn(async move {
                            let result = if rehydrate_job {
                                session_cmds::run_job(&worker, &operation).await
                            } else {
                                units::run_job(&worker, &operation).await
                            };
                            let _ = completed.send(result);
                        })
                        .await;
                    let outcome = outcome.await.map_err(io::Error::other)?;
                    match outcome {
                        Ok(result) => data = result,
                        Err(failure) => {
                            let envelope = Envelope::failure(command, &service.host, failure);
                            return sink
                                .send(Message::Reply {
                                    id,
                                    exit: envelope.exit_code(),
                                    envelope,
                                    operation_id: Some(receipt.operation.clone()),
                                })
                                .await;
                        }
                    }
                }
            }
            let mut envelope = if let Some(failure) = failure {
                let mut envelope = Envelope::failure(command, &service.host, failure);
                envelope.data = data;
                envelope
            } else if command == "doctor" {
                doctor::envelope(&service.host, data)
            } else {
                Envelope::success(command, &service.host, data)
            };
            envelope.warnings.extend(warnings);
            (envelope, receipt.map(|receipt| receipt.operation))
        }
        Err(failure) => {
            let retained = (command == "host approve")
                .then(|| failure.details.get("data").cloned())
                .flatten();
            let mut envelope = delivery::failure_envelope(command, &service.host, failure);
            if let Some(data) = retained {
                envelope.data = data;
            }
            (envelope, None)
        }
    };
    let envelope =
        match wire::validate_content(&serde_json::to_value(&envelope).map_err(io::Error::other)?) {
            Ok(()) => envelope,
            Err(failure) => Envelope::failure(command, &service.host, failure),
        };
    sink.send(Message::Reply {
        id,
        exit: envelope.exit_code(),
        envelope,
        operation_id,
    })
    .await?;
    Ok(())
}

async fn send_watch_frame(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    message: Message,
) -> io::Result<bool> {
    let resync = matches!(message, Message::ResyncRequired { .. });
    wire::send(stream, message).await?;
    Ok(resync)
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn stalled_watch_write_ends_after_one_frame_deadline() {
    let (mut stream, _unread) = tokio::io::duplex(16);
    let start = tokio::time::Instant::now();
    let result = send_watch_frame(
        &mut stream,
        Message::Event {
            id: "status".into(),
            cursor: Cursor {
                generation: "generation".into(),
                seq: 1,
            },
            entity_kind: "host".into(),
            entity_id: "studio".into(),
            revision: 1,
            event_type: "runtime.observed".into(),
            data: json!({"units":[]}),
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(start.elapsed(), Duration::from_secs(30));
}
