use super::*;

const IDENTITY: [&str; 4] = [
    "unit_id",
    "launch_id",
    "conversation_revision",
    "session_id",
];

fn write(line: serde_json::Result<Value>) -> Result<bool, ErrorRecord> {
    let mut output = io::stdout().lock();
    let result = line
        .and_then(|line| serde_json::to_writer(&mut output, &line))
        .map_err(io::Error::other)
        .and_then(|()| output.write_all(b"\n"))
        .and_then(|()| output.flush());
    match result {
        Ok(()) => Ok(true),
        Err(failure) if failure.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(failure) => Err(error("internal", failure.to_string())),
    }
}

fn emit(data: &Value, kind: &str, event: Value) -> Result<bool, ErrorRecord> {
    let host = data["host"].as_str().unwrap_or_default();
    write(serde_json::to_value(EventLine {
        schema: airship_protocol::SCHEMA.into(),
        command: "transcript".into(),
        host: host.into(),
        event: json!({"type":kind,"unit":data["unit"],"host":host,"data":event}),
    }))
}

fn identity(data: &Value) -> Value {
    IDENTITY
        .iter()
        .map(|key| ((*key).to_owned(), data[*key].clone()))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn terminal_reason(data: &Value) -> bool {
    data["reason"]
        .as_str()
        .is_some_and(|reason| !matches!(reason, "session_unknown" | "transcript_missing"))
}

fn pause(idle: u32) -> Duration {
    Duration::from_millis(match idle {
        0..=20 => 250,
        21..=120 => 500,
        _ => 1000,
    })
}

pub(super) async fn run(home: &Path, mut invocation: Invocation) -> Result<Value, ErrorRecord> {
    if ["full", "session", "around", "before", "after"]
        .iter()
        .any(|name| {
            invocation
                .arguments
                .get(*name)
                .and_then(Value::as_str)
                .is_some_and(|value| !value.is_empty())
        })
    {
        return Err(error(
            "bad_args",
            "follow reads the latest page of the current conversation",
        ));
    }
    invocation.arguments.remove("follow");
    let mut data = request(home, invocation.clone()).await?;
    if let (Some(host), Some(unit)) = (data["host"].as_str(), data["unit_id"].as_str()) {
        invocation
            .arguments
            .insert("target".into(), json!(format!("{host}:{unit}")));
    }
    let page = airship_protocol::public::Envelope::success(
        "transcript",
        data["host"].as_str().unwrap_or_default(),
        data.clone(),
    );
    if !write(serde_json::to_value(page))? || terminal_reason(&data) {
        return Ok(Value::Null);
    }
    if let Some(page) = data.as_object_mut() {
        page.remove("events");
    }
    let (closed_tx, mut closed) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("transcript-stdin".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            let mut byte = [0u8; 1];
            loop {
                match input.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(failure) if failure.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = closed_tx.send(());
        })
        .map_err(|_| error("internal", "transcript input monitor unavailable"))?;
    let mut idle = 0u32;
    let mut failures = 0u32;
    loop {
        if matches!(
            race(&mut closed, tokio::time::sleep(pause(idle))).await,
            Left(_)
        ) {
            return Ok(Value::Null);
        }
        let mut next = invocation.clone();
        if let Some(cursor) = data["cursor"].as_str() {
            next.arguments.insert("after".into(), json!(cursor));
        }
        let mut next = match race(&mut closed, request(home, next)).await {
            Left(_) => return Ok(Value::Null),
            Right(Ok(next)) => next,
            Right(Err(failure)) => {
                failures += 1;
                let transient = matches!(
                    failure.code.as_str(),
                    "unreachable"
                        | "service_unavailable"
                        | "timeout"
                        | "store_busy"
                        | "busy"
                        | "revision_changed"
                );
                if failures > 5 || !transient {
                    return Err(failure);
                }
                idle = idle.max(121);
                continue;
            }
        };
        failures = 0;
        let events = next["events"].take();
        let events = events.as_array().map(Vec::as_slice).unwrap_or_default();
        let replaced = identity(&next) != identity(&data) || next["reset"] == true;
        if replaced && !emit(&next, "transcript_reset", identity(&next))? {
            return Ok(Value::Null);
        }
        for event in events {
            if !emit(&next, "transcript", event.clone())? {
                return Ok(Value::Null);
            }
        }
        if terminal_reason(&next) {
            return Ok(Value::Null);
        }
        idle = if events.is_empty() && !replaced {
            idle.saturating_add(1)
        } else {
            0
        };
        data = next;
    }
}
