use super::*;

fn emit(host: &str, kind: &str, data: Option<&Value>) -> io::Result<()> {
    let mut event = json!({"type": kind, "host": host, "ts": service::now()});
    if let Some(data) = data {
        event["data"] = data.clone();
    }
    let line = EventLine {
        schema: airship_protocol::SCHEMA.into(),
        command: "status".into(),
        host: host.into(),
        event,
    };
    let mut output = io::stdout().lock();
    write_event_line(&mut output, &line)
}

pub(super) fn write_event_line(output: &mut impl Write, line: &EventLine) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(line).map_err(io::Error::other)?;
    bytes.push(b'\n');
    output.write_all(&bytes)?;
    output.flush()
}

fn emit_remote(host: &str, kind: &str, data: &Value) -> io::Result<()> {
    let mut event = json!({"type":kind,"host":host,"ts":service::now()});
    match kind {
        "host" => event["data"] = data.clone(),
        "host_error" => {
            event["error"] = data["error"].clone();
            event["reachable"] = data["reachable"].clone();
        }
        _ => {}
    }
    let line = EventLine {
        schema: airship_protocol::SCHEMA.into(),
        command: "status".into(),
        host: host.into(),
        event,
    };
    let mut output = io::stdout().lock();
    write_event_line(&mut output, &line)
}

pub async fn watch(
    home: &Path,
    invocation: &Invocation,
    interval: Duration,
) -> Result<(), ErrorRecord> {
    let (refresh_tx, mut refresh) = tokio::sync::mpsc::channel(1);
    std::thread::Builder::new()
        .name("watch-input".into())
        .spawn(move || {
            let mut line = Vec::new();
            for byte in io::stdin().lock().bytes() {
                let Ok(byte) = byte else {
                    break;
                };
                if byte == b'\n' {
                    if line == b"refresh" {
                        let _ = refresh_tx.try_send(());
                    }
                    line.clear();
                } else if line.len() < 64 {
                    line.push(byte);
                }
            }
        })
        .map_err(|e| error("internal", e.to_string()))?;
    let mut refresh_open = true;
    let mut budget = ResyncBudget::default();
    loop {
        if !watch_once(
            home,
            invocation,
            interval,
            &mut budget,
            &mut refresh,
            &mut refresh_open,
        )
        .await?
        {
            return Ok(());
        }
    }
}

async fn watch_once(
    home: &Path,
    invocation: &Invocation,
    interval: Duration,
    budget: &mut ResyncBudget,
    refresh: &mut tokio::sync::mpsc::Receiver<()>,
    refresh_open: &mut bool,
) -> Result<bool, ErrorRecord> {
    let (mut stream, _, host) = connect(home).await?;
    let routed = invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .is_some_and(|selected| selected != host);
    let view = if routed {
        json!({"command":"status", "invocation":invocation})
    } else {
        json!({"command":"status"})
    };
    wire::send(
        &mut stream,
        Message::Subscribe {
            id: "status".into(),
            view: view.clone(),
            cursor: None,
        },
    )
    .await
    .map_err(|_| unavailable())?;
    let (mut reader, mut stream) = stream.into_split();
    let (tx, mut messages) = tokio::sync::mpsc::channel(8);
    let mut readers = tokio::task::JoinSet::new();
    readers.spawn(async move {
        loop {
            let message = wire::receive_subscription(
                &mut reader,
                std::sync::Arc::new(tokio::sync::Semaphore::new(
                    airship_protocol::ipc::MAX_FRAME_LEN,
                )),
            )
            .await
            .map(|(message, _)| message);
            let closed = message.is_err();
            if tx.send(message).await.is_err() || closed {
                break;
            }
        }
    });
    let mut heartbeat = tokio::time::interval(interval.max(Duration::from_secs(2)));
    heartbeat.tick().await;
    let mut snapshot = Value::Null;
    let mut last = Value::Null;
    loop {
        let refreshed = async {
            if !*refresh_open {
                std::future::pending::<()>().await;
            }
            refresh.recv().await
        };
        match race(messages.recv(), race(refreshed, heartbeat.tick())).await {
            Left(message) => {
                let message = message
                    .ok_or_else(unavailable)?
                    .map_err(|_| unavailable())?;
                let data = match message {
                    Message::Event {
                        entity_id,
                        event_type,
                        data,
                        ..
                    } if routed => {
                        if let Err(failure) = emit_remote(&entity_id, &event_type, &data) {
                            if failure.kind() == io::ErrorKind::BrokenPipe {
                                return Ok(false);
                            }
                            return Err(error("internal", failure.to_string()));
                        }
                        continue;
                    }
                    Message::SnapshotBegin { .. } => {
                        snapshot = Value::Null;
                        continue;
                    }
                    Message::SnapshotChunk { data, .. } => {
                        snapshot = data;
                        continue;
                    }
                    Message::SnapshotEnd { .. } => {
                        budget.completed();
                        complete_status_snapshot(&host, &mut snapshot)?
                    }
                    Message::Event {
                        data, event_type, ..
                    } => {
                        if data == last && event_type != "refresh" {
                            continue;
                        }
                        data
                    }
                    Message::ResyncRequired { .. } => {
                        budget.retry()?;
                        return Ok(true);
                    }
                    _ => continue,
                };
                if let Err(failure) = emit(&host, "host", Some(&data)) {
                    if failure.kind() == io::ErrorKind::BrokenPipe {
                        return Ok(false);
                    }
                    return Err(error("internal", failure.to_string()));
                }
                last = data;
            }
            Right(Left(Some(()))) => {
                wire::send(
                    &mut stream,
                    Message::Subscribe {
                        id: "status".into(),
                        view: json!({"command":"status", "refresh":true}),
                        cursor: None,
                    },
                )
                .await
                .map_err(|_| unavailable())?;
            }
            Right(Left(None)) => *refresh_open = false,
            Right(Right(_)) => {
                if last != Value::Null
                    && let Err(failure) = emit(&host, "host_beat", None)
                {
                    if failure.kind() == io::ErrorKind::BrokenPipe {
                        return Ok(false);
                    }
                    return Err(error("internal", failure.to_string()));
                }
            }
        }
    }
}
