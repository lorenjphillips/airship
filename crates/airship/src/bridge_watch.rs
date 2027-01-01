use super::*;

const QUEUE_FRAMES: usize = 32;

type Frame = (String, &'static str, Value);

#[derive(Clone)]
struct Queue {
    frames: tokio::sync::mpsc::Sender<Frame>,
    overflow: Arc<tokio::sync::Notify>,
}

impl Queue {
    fn new(hosts: usize) -> (Self, tokio::sync::mpsc::Receiver<Frame>) {
        let (frames, events) = tokio::sync::mpsc::channel(QUEUE_FRAMES + hosts);
        let overflow = Arc::default();
        (Self { frames, overflow }, events)
    }

    fn push(&self, frame: Frame) -> bool {
        use tokio::sync::mpsc::error::TrySendError;
        match self.frames.try_send(frame) {
            Ok(()) | Err(TrySendError::Full((_, "host_beat", _))) => true,
            Err(TrySendError::Full(_)) => {
                self.overflow.notify_one();
                false
            }
            Err(TrySendError::Closed(_)) => false,
        }
    }
}

#[derive(Default)]
struct Remote {
    connection: String,
    cursor: Value,
    heartbeat: bool,
}

impl Remote {
    async fn prepare(
        &mut self,
        channel: &transport::MultiplexedChannel,
        refresh: &mut watch::Receiver<u64>,
        force: &mut bool,
    ) -> Result<Option<transport::ReservedPoll>, transport::Error> {
        if self.connection != channel.connection_id() {
            self.connection = channel.connection_id().to_owned();
            self.heartbeat = channel
                .capabilities()
                .iter()
                .any(|cap| cap == airship_protocol::ipc::STATUS_HEARTBEAT);
            *force = true;
        }
        if !*force && !self.cursor.is_null() {
            if let Some(slot) = reserve(channel, refresh).await? {
                return Ok(Some(slot));
            }
            *force = true;
        }
        *force |= refresh.borrow_and_update().has_changed();
        self.cursor = Value::Null;
        Ok(None)
    }

    fn frame(
        &mut self,
        result: Result<Envelope, ErrorRecord>,
        host: &str,
        force: bool,
        last: &mut Value,
    ) -> (&'static str, Value) {
        if let Ok(reply) = &result
            && reply.ok
        {
            if self.heartbeat
                && !force
                && !last.is_null()
                && self.cursor["snapshot"].is_u64()
                && reply.data == json!({"watch_cursor": self.cursor, "unchanged": true})
            {
                return ("host_beat", Value::Null);
            }
            let cursor = &reply.data["watch_cursor"];
            self.cursor = if cursor["generation"].is_string() && cursor["revision"].is_u64() {
                cursor.clone()
            } else {
                Value::Null
            };
        }
        let frame = watch_frame(result, host, force, true, last);
        if frame.0 == "host_error" {
            self.cursor = Value::Null;
        }
        frame
    }
}

pub(super) async fn reserve(
    channel: &transport::MultiplexedChannel,
    refresh: &mut watch::Receiver<u64>,
) -> Result<Option<transport::ReservedPoll>, transport::Error> {
    match race(
        refresh.changed(),
        tokio::time::timeout(WATCH_DEADLINE, channel.reserve_poll()),
    )
    .await
    {
        Left(_) => Ok(None),
        Right(slot) => slot.map_err(|_| transport::Error::Capacity)?.map(Some),
    }
}

pub(super) async fn poll(
    jobs: &Jobs,
    slot: transport::ReservedPoll,
    request: ForwardRequest,
    caller: VerifiedCaller,
    refresh: &mut watch::Receiver<u64>,
) -> Result<Option<Message>, transport::Error> {
    let (flushed, sent) = tokio::sync::oneshot::channel();
    let (reply, response) = tokio::sync::oneshot::channel();
    jobs.spawn(async move {
        let _ = reply.send(slot.forward(request, &caller, flushed).await);
    })
    .await;
    let result = if sent.await.is_ok() {
        match race(refresh.changed(), response).await {
            Left(_) => return Ok(None),
            Right(result) => result,
        }
    } else {
        response.await
    };
    result
        .map_err(|_| transport::Error::OutcomeUnknown)?
        .map(Some)
}

pub(in crate::service) async fn watch(
    stream: UnixStream,
    service: Arc<Service>,
    caller: VerifiedCaller,
    id: String,
    invocation: Invocation,
) -> io::Result<()> {
    watch_with(
        stream,
        service,
        caller,
        id,
        invocation,
        |service, host| async move { connect_remote(&service, &host).await },
    )
    .await
}

pub(super) async fn watch_with<F>(
    stream: UnixStream,
    service: Arc<Service>,
    mut caller: VerifiedCaller,
    id: String,
    invocation: Invocation,
    connect: impl Fn(Arc<Service>, String) -> F + Clone + Send + Sync + 'static,
) -> io::Result<()>
where
    F: Future<Output = Result<transport::MultiplexedChannel, ErrorRecord>> + Send + 'static,
{
    let invocation = crate::cli::validate_invocation(&invocation)
        .map_err(|failure| io::Error::other(failure.message))?;
    if invocation.command != CommandId::Status || !flag(&invocation, "watch") {
        return Err(io::Error::other("invalid routed subscription"));
    }
    revalidate(&service, &mut caller, &invocation)
        .await
        .map_err(|failure| io::Error::other(failure.message))?;
    let selected = selection(&service, &invocation);
    let hosts = if selected == "all" {
        Config::load(&service.home)
            .map_err(|failure| io::Error::other(failure.message))?
            .hosts
    } else {
        vec![selected]
    };
    let interval = invocation
        .arguments
        .get("interval")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 2.0)
        .unwrap_or(5.0);
    let peer = caller.evidence().map_err(io::Error::other)?.peer;
    let principal = caller.principal().clone();
    let (refresh_tx, refresh) = tokio::sync::watch::channel(0u64);
    let (queue, mut events) = Queue::new(hosts.len());
    let overflow = queue.overflow.clone();
    let mut tasks = JoinSet::new();
    for host in hosts {
        let connect = connect.clone();
        let service = service.clone();
        let principal = principal.clone();
        let queue = queue.clone();
        let mut refresh = refresh.clone();
        let mut invocation = invocation.clone();
        invocation.arguments.remove("watch");
        invocation.arguments.remove("interval");
        invocation.options.insert("host".into(), json!(host));
        tasks.spawn(async move {
            let mut last = Value::Null;
            let presentation = Duration::from_secs_f64(interval);
            let mut changes = service.writer.changes();
            let mut remote = Remote::default();
            let mut ticks = tokio::time::interval(presentation.min(Duration::from_secs(20)));
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut force = true;
            loop {
                let started = tokio::time::Instant::now();
                changes.borrow_and_update();
                let result = async {
                    let (managed, helper_roots) = service.with_helpers(Some(peer)).await?;
                    let mut caller = identity::verify_local_with_helpers(
                        peer,
                        &NativeProcessInspector,
                        &managed,
                        &helper_roots,
                    )
                    .map_err(|failure| error(failure.code(), failure.to_string()))?;
                    if caller.principal() != &principal {
                        return Err(error("caller_unverified", "subscription caller changed"));
                    }
                    revalidate(&service, &mut caller, &invocation).await?;
                    if host == service.host {
                        return Ok(Some(
                            match dispatch(&service, &mut caller, &invocation, None, None).await {
                                Ok(reply) => Envelope::success("status", &host, reply.data),
                                Err(failure) => Envelope::failure("status", &host, failure),
                            },
                        ));
                    }
                    let channel = connect(service.clone(), host.clone()).await?;
                    let slot = remote
                        .prepare(&channel, &mut refresh, &mut force)
                        .await
                        .map_err(|failure| watch_failure(&service, &host, failure))?;
                    revalidate(&service, &mut caller, &invocation).await?;
                    let policy_revision = framework::policy(&service).await?;
                    let key = airship_engine::operations::RequestKey::generate(now())
                        .map_err(storage_error)?;
                    let mut request = invocation.clone();
                    request.arguments.insert("watch".into(), json!(true));
                    request
                        .arguments
                        .insert("interval".into(), json!(interval.min(5.0).to_string()));
                    let request = ForwardRequest {
                        invocation: request,
                        body: Some(remote.cursor.to_string()),
                        request_key: airship_protocol::ipc::RequestKey {
                            random: key.random,
                            issued_at: key.issued_at,
                        },
                        scope: TargetScope {
                            host: host.clone(),
                            unit: None,
                        },
                        remaining: WATCH_DEADLINE,
                        policy_revision,
                    };
                    let response = if let Some(slot) = slot {
                        poll(&service.jobs, slot, request, caller, &mut refresh).await
                    } else {
                        let reply = channel.forward(request, &caller).await;
                        if force && reply.is_ok() {
                            refresh.borrow_and_update();
                        }
                        reply.map(Some)
                    }
                    .map_err(|failure| watch_failure(&service, &host, failure))?;
                    match response {
                        Some(Message::Reply { envelope, .. }) => Ok(Some(envelope)),
                        None => Ok(None),
                        _ => Err(error("delegation_invalid", "invalid watch response")),
                    }
                }
                .await;
                let Some(result) = result.transpose() else {
                    force = true;
                    continue;
                };
                let (kind, data) = remote.frame(result, &host, force, &mut last);
                if !queue.push((host.clone(), kind, data)) {
                    return;
                }
                if host != service.host && remote.cursor.is_object() {
                    let next = started + presentation.min(Duration::from_secs(5));
                    force = kind == "host_beat"
                        && matches!(
                            race(refresh.changed(), tokio::time::sleep_until(next)).await,
                            Left(_)
                        );
                    continue;
                }
                if force {
                    ticks.reset();
                }
                force = match race(refresh.changed(), race(changes.changed(), ticks.tick())).await {
                    Left(Ok(())) => true,
                    Left(Err(_)) | Right(Left(Err(_))) => return,
                    Right(_) => false,
                };
            }
        });
    }
    drop(queue);
    let mut stop = service.stop.subscribe();
    let (mut reader, mut stream) = stream.into_split();
    let (input_tx, mut input) = tokio::sync::mpsc::channel(1);
    let ingress = service.ingress.clone();
    tasks.spawn(async move {
        loop {
            let message = wire::receive_subscription(&mut reader, ingress.clone()).await;
            let closed = message.is_err();
            if input_tx.send(message).await.is_err() || closed {
                return;
            }
        }
    });
    loop {
        let ended = race(stop.changed(), overflow.notified());
        match race(ended, race(events.recv(), input.recv())).await {
            Left(Left(_)) => return Ok(()),
            Left(Right(())) => {
                let resync = Message::ResyncRequired {
                    id,
                    reason: "subscriber fell behind".into(),
                    earliest_cursor: Cursor {
                        generation: service.generation.clone(),
                        seq: 0,
                    },
                };
                return wire::send(&mut stream, resync).await;
            }
            Right(Left(Some((host, kind, data)))) => {
                wire::send(
                    &mut stream,
                    Message::Event {
                        id: id.clone(),
                        cursor: Cursor {
                            generation: service.generation.clone(),
                            seq: 0,
                        },
                        entity_kind: "host".into(),
                        entity_id: host,
                        revision: 0,
                        event_type: kind.into(),
                        data,
                    },
                )
                .await?;
            }
            Right(Left(None)) => return Err(io::Error::other("watch workers ended")),
            Right(Right(Some(Ok((Message::Subscribe { view, .. }, _)))))
                if view == json!({"command":"status","refresh":true}) =>
            {
                refresh_tx.send_modify(|value| *value = value.wrapping_add(1));
            }
            Right(Right(Some(Err(failure)))) => return Err(failure),
            Right(Right(None)) => return Ok(()),
            _ => return Err(io::Error::other("invalid watch refresh")),
        }
    }
}

pub(super) async fn changed_status(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    body: Option<&str>,
    heartbeat: bool,
) -> Result<DispatchReply, ErrorRecord> {
    let mut changes = service.writer.changes();
    let requested: Value = body
        .and_then(|body| serde_json::from_str(body).ok())
        .unwrap_or(Value::Null);
    let current = json!({"generation":service.generation,"revision":*changes.borrow_and_update()});
    let mut timed_out = false;
    if requested["generation"] == current["generation"]
        && requested["revision"] == current["revision"]
    {
        let interval = invocation
            .arguments
            .get("interval")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value >= 2.0)
            .unwrap_or(5.0)
            .min(5.0);
        timed_out = tokio::time::timeout(Duration::from_secs_f64(interval), changes.changed())
            .await
            .is_err();
    }
    let cursor = json!({"generation":service.generation,"revision":*changes.borrow_and_update()});
    let mut invocation = invocation.clone();
    invocation.arguments.remove("watch");
    invocation.arguments.remove("interval");
    if heartbeat {
        let requested = if timed_out && cursor == current {
            &requested
        } else {
            &Value::Null
        };
        return dispatch::dispatch_watch(service, caller, &invocation, requested).await;
    }
    let mut reply = dispatch(service, caller, &invocation, None, None).await?;
    reply.data["watch_cursor"] = cursor;
    Ok(reply)
}

const WATCH_DEADLINE: Duration = Duration::from_secs(8);

fn watch_failure(service: &Service, host: &str, cause: transport::Error) -> ErrorRecord {
    watch_failure_record(&service.home, host, cause)
}

fn watch_failure_record(home: &Path, host: &str, cause: transport::Error) -> ErrorRecord {
    let record = match cause {
        transport::Error::Deadline
        | transport::Error::Io(_)
        | transport::Error::Revoked
        | transport::Error::OutcomeUnknown => {
            error("unreachable", format!("host stopped answering: {cause}"))
        }
        other => failure(other),
    };
    if record.code == "unreachable" {
        health::record(home, host, Some(&record));
    }
    record
}

#[cfg(test)]
pub(super) fn frame_kind(
    result: Result<Envelope, ErrorRecord>,
    host: &str,
    last: &mut Value,
) -> &'static str {
    watch_frame(result, host, false, true, last).0
}

fn watch_frame(
    result: Result<Envelope, ErrorRecord>,
    host: &str,
    force: bool,
    present: bool,
    last: &mut Value,
) -> (&'static str, Value) {
    let (kind, data) = match result {
        Ok(mut envelope) if envelope.ok => {
            match envelope
                .data
                .get_mut("hosts")
                .and_then(Value::as_array_mut)
                .and_then(|rows| rows.iter_mut().find(|row| row["id"] == host))
            {
                Some(data) if force || data != last => ("host", data.take()),
                Some(_) => ("host_beat", Value::Null),
                None => (
                    "host_error",
                    json!({"reachable":true,"error":error("delegation_invalid","status response omitted selected host")}),
                ),
            }
        }
        Ok(envelope) => (
            "host_error",
            json!({"reachable":true,"error":envelope.error}),
        ),
        Err(failure) => ("host_error", json!({"reachable":false,"error":failure})),
    };
    if present {
        match kind {
            "host" => *last = data.clone(),
            "host_error" => *last = Value::Null,
            _ => {}
        }
    }
    (kind, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn slow_subscriber_overflows_its_own_queue_without_blocking_the_host() {
        let (slow, _unread) = Queue::new(1);
        let (other, mut read) = Queue::new(1);
        for revision in 0..QUEUE_FRAMES + 1 {
            assert!(slow.push(("box-a".into(), "host", json!(revision))));
        }
        assert!(slow.push(("box-a".into(), "host_beat", Value::Null)));
        assert!(!slow.push(("box-a".into(), "host", json!("late"))));
        slow.overflow.notified().await;
        assert!(other.push(("box-a".into(), "host", Value::Null)));
        assert_eq!(read.recv().await.map(|frame| frame.1), Some("host"));
    }

    #[test]
    fn stalled_status_forward_marks_the_host_unreachable() -> Result<(), Box<dyn std::error::Error>>
    {
        let home = std::env::temp_dir().join(format!(
            "as-stalled-{}",
            airship_engine::operations::random_hex(8)?
        ));
        let record = watch_failure_record(&home, "box-b", transport::Error::OutcomeUnknown);
        assert_eq!(record.code, "unreachable");
        assert_eq!(health::peers(&home)[0]["reachable"], false);
        let refused = watch_failure_record(&home, "box-c", transport::Error::Capacity);
        assert_ne!(refused.code, "unreachable");
        Ok(())
    }

    fn frame(units: Value) -> Result<Envelope, ErrorRecord> {
        Ok(Envelope::success(
            "status",
            "box-a",
            json!({"hosts":[{"id":"box-a","units":units}]}),
        ))
    }

    #[test]
    fn recovery_after_presented_error_is_a_full_frame() {
        let mut last = Value::Null;
        assert_eq!(
            watch_frame(frame(json!([])), "box-a", true, true, &mut last).0,
            "host"
        );
        assert_eq!(
            watch_frame(frame(json!([])), "box-a", false, true, &mut last).0,
            "host_beat"
        );
        let failed = watch_frame(
            Err(error("transport", "offline")),
            "box-a",
            false,
            true,
            &mut last,
        );
        assert_eq!(failed.0, "host_error");
        assert_eq!(failed.1["reachable"], false);
        let (kind, data) = watch_frame(frame(json!([])), "box-a", false, true, &mut last);
        assert_eq!(kind, "host");
        assert_eq!(data["id"], "box-a");
        assert_eq!(
            watch_frame(frame(json!([])), "box-a", false, true, &mut last).0,
            "host_beat"
        );
    }

    #[test]
    fn unpresented_error_keeps_the_presented_frame() {
        let mut last = Value::Null;
        watch_frame(frame(json!([])), "box-a", true, true, &mut last);
        watch_frame(
            Err(error("transport", "offline")),
            "box-a",
            false,
            false,
            &mut last,
        );
        assert_eq!(
            watch_frame(frame(json!([])), "box-a", false, true, &mut last).0,
            "host_beat"
        );
    }
}
