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

fn emit_remote(host: &str, kind: &str, data: Value) -> io::Result<()> {
    let mut event = json!({"type":kind,"host":host,"ts":service::now()});
    match kind {
        "host" => event["data"] = data,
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

pub(super) async fn watch_once(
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
            view,
            cursor: None,
        },
    )
    .await
    .map_err(|_| unavailable())?;
    let (mut reader, mut stream) = stream.into_split();
    let mut heartbeat = None;
    let mut snapshot = Value::Null;
    let mut last = Value::Null;
    let mut presented = false;
    loop {
        let next = next_message(
            &mut reader,
            &mut stream,
            refresh,
            refresh_open,
            &mut heartbeat,
            &host,
        )
        .await;
        let message = match next {
            Ok(Some(message)) => message,
            Ok(None) => return Ok(false),
            Err(failure) if presented && failure.code == unavailable().code => {
                tokio::time::sleep(Duration::from_secs(1)).await;
                return Ok(true);
            }
            Err(failure) => return Err(failure),
        };
        let data = match message {
            Message::Event {
                entity_id,
                event_type,
                data,
                ..
            } if routed => {
                budget.completed();
                if let Err(failure) = emit_remote(&entity_id, &event_type, data) {
                    if failure.kind() == io::ErrorKind::BrokenPipe {
                        return Ok(false);
                    }
                    return Err(error("internal", failure.to_string()));
                }
                presented = true;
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
        presented = true;

        if !routed && heartbeat.is_none() {
            heartbeat = Some(watch_heartbeat(interval));
        }
    }
}

async fn next_message(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    refresh: &mut tokio::sync::mpsc::Receiver<()>,
    refresh_open: &mut bool,
    heartbeat: &mut Option<tokio::time::Interval>,
    host: &str,
) -> Result<Option<Message>, ErrorRecord> {
    let mut incoming = std::pin::pin!(wire::receive_waiting(reader));
    loop {
        tokio::select! {
            message = &mut incoming => return message.map(Some).map_err(|_| unavailable()),
            requested = refresh.recv(), if *refresh_open => {
                if requested.is_none() {
                    *refresh_open = false;
                    continue;
                }
                wire::send(
                    stream,
                    Message::Subscribe {
                        id: "status".into(),
                        view: json!({"command":"status", "refresh":true}),
                        cursor: None,
                    },
                )
                .await
                .map_err(|_| unavailable())?;
            }

            _ = async {
                match heartbeat {
                    Some(timer) => { timer.tick().await; }
                    None => std::future::pending().await,
                }
            } => {
                if let Err(failure) = emit(host, "host_beat", None) {
                    if failure.kind() == io::ErrorKind::BrokenPipe {
                        return Ok(None);
                    }
                    return Err(error("internal", failure.to_string()));
                }
            }
        }
    }
}

fn watch_heartbeat(interval: Duration) -> tokio::time::Interval {
    let period = interval.max(Duration::from_secs(2));
    let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn slow_watch_output_skips_missed_heartbeats() {
    let mut heartbeat = watch_heartbeat(Duration::from_secs(2));
    tokio::time::advance(Duration::from_secs(60)).await;
    let mut ready = 0;
    while tokio::time::timeout(Duration::ZERO, heartbeat.tick())
        .await
        .is_ok()
    {
        ready += 1;
    }
    assert_eq!(ready, 1);
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn watch_refresh_preserves_partial_frame_and_stdin_eof_does_not_disconnect()
-> Result<(), Box<dyn std::error::Error>> {
    use airship_protocol::ipc::{Record, encode};
    use tokio::io::AsyncWriteExt;

    let message = Message::SnapshotChunk {
        id: "status".into(),
        chunk_index: 0,
        data: json!({"units":[]}),
    };
    let bytes = encode(&Record::new(message.clone()))?;
    let (mut server, client) = tokio::io::duplex(4096);
    let (mut reader, mut writer) = tokio::io::split(client);
    let (tx, mut refresh) = tokio::sync::mpsc::channel(1);
    let mut open = true;
    let mut heartbeat = None;
    server.write_all(&bytes[..2]).await?;
    let peer = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        tx.send(()).await?;
        drop(tx);
        let request = wire::receive(&mut server).await?;
        assert!(
            matches!(request, Message::Subscribe { view, .. } if view == json!({"command":"status","refresh":true}))
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
        server.write_all(&bytes[2..]).await?;
        server.shutdown().await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (sent, received) = tokio::join!(
        peer,
        next_message(
            &mut reader,
            &mut writer,
            &mut refresh,
            &mut open,
            &mut heartbeat,
            "fixture"
        )
    );
    sent?;
    assert_eq!(received, Ok(Some(message)));
    assert!(!open);
    assert!(
        next_message(
            &mut reader,
            &mut writer,
            &mut refresh,
            &mut open,
            &mut heartbeat,
            "fixture"
        )
        .await
        .is_err()
    );
    Ok(())
}
