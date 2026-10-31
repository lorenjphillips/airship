use super::*;
use std::collections::BTreeMap;

fn emit(data: &Value, kind: &str, mut event: Value) -> Result<bool, ErrorRecord> {
    let host = data["host"].as_str().unwrap_or_default();
    for key in [
        "unit_id",
        "launch_id",
        "conversation_revision",
        "session_id",
    ] {
        event[key] = data[key].clone();
    }
    let line = EventLine {
        schema: airship_protocol::SCHEMA.into(),
        command: "transcript".into(),
        host: host.into(),
        event: json!({"type":kind,"unit":data["unit"],"host":host,"ts":service::now(),"data":event}),
    };
    let mut output = io::stdout().lock();
    let result = serde_json::to_writer(&mut output, &line)
        .map_err(io::Error::other)
        .and_then(|()| output.write_all(b"\n"))
        .and_then(|()| output.flush());
    match result {
        Ok(()) => Ok(true),
        Err(failure) if failure.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(failure) => Err(error("internal", failure.to_string())),
    }
}

fn scope(data: &Value) -> &str {
    data["cursor"]
        .as_str()
        .and_then(|cursor| cursor.split_once(':'))
        .map_or("", |(scope, _)| scope)
}

fn terminal_reason(data: &Value) -> bool {
    data["reason"]
        .as_str()
        .is_some_and(|reason| !matches!(reason, "session_unknown" | "transcript_missing"))
}

fn same_conversation(left: &Value, right: &Value) -> bool {
    [
        "unit_id",
        "launch_id",
        "conversation_revision",
        "session_id",
    ]
    .iter()
    .all(|key| left[key] == right[key])
}

pub(super) async fn run(home: &Path, mut invocation: Invocation) -> Result<Value, ErrorRecord> {
    if invocation
        .arguments
        .get("full")
        .and_then(Value::as_str)
        .is_some_and(|full| !full.is_empty())
    {
        return Err(error("bad_args", "full is incompatible with follow"));
    }
    if ["session", "around"].iter().any(|name| {
        invocation
            .arguments
            .get(*name)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
    }) {
        return Err(error(
            "bad_args",
            "session and around are incompatible with follow",
        ));
    }
    invocation.arguments.remove("follow");
    let mut data = request(home, invocation.clone()).await?;
    if let (Some(host), Some(unit)) = (data["host"].as_str(), data["unit_id"].as_str()) {
        invocation
            .arguments
            .insert("target".into(), json!(format!("{host}:{unit}")));
    }
    let mut seen = BTreeMap::new();
    let mut anchor = None;
    for event in data["events"].as_array().into_iter().flatten() {
        let id = event["id"].as_str().unwrap_or_default().to_owned();
        if anchor.is_none() {
            anchor = Some(id.clone());
        }
        seen.insert(id, event.clone());
        if !emit(&data, "transcript", event.clone())? {
            return Ok(Value::Null);
        }
    }
    if terminal_reason(&data) {
        return Ok(Value::Null);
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
    invocation.arguments.remove("before");
    invocation.arguments.remove("around");
    loop {
        if matches!(
            race(&mut closed, tokio::time::sleep(Duration::from_millis(500))).await,
            Left(_)
        ) {
            return Ok(Value::Null);
        }
        let next = match race(&mut closed, request(home, invocation.clone())).await {
            Left(_) => return Ok(Value::Null),
            Right(result) => result?,
        };
        let length = |data: &Value| {
            data["cursor"]
                .as_str()
                .and_then(|cursor| cursor.split(':').nth(1))
                .and_then(|length| length.parse::<u64>().ok())
                .unwrap_or(0)
        };
        let reset = !same_conversation(&next, &data)
            || !scope(&data).is_empty()
                && (scope(&next) != scope(&data) || length(&next) < length(&data));
        if reset {
            if !emit(
                &next,
                "transcript_reset",
                json!({"session_id":next["session_id"]}),
            )? {
                return Ok(Value::Null);
            }
            seen.clear();
            anchor = None;
        }
        let mut page = next.clone();
        let mut events = page["events"].as_array().cloned().unwrap_or_default();
        while !reset
            && anchor
                .as_ref()
                .is_some_and(|anchor| !events.iter().any(|event| event["id"] == *anchor))
        {
            let Some(before) = page["before"].as_str() else {
                break;
            };
            let mut older = invocation.clone();
            older.arguments.insert("before".into(), json!(before));
            page = match race(&mut closed, request(home, older)).await {
                Left(_) => return Ok(Value::Null),
                Right(result) => result?,
            };
            if !same_conversation(&page, &next) || scope(&page) != scope(&next) {
                break;
            }
            let mut previous = page["events"].as_array().cloned().unwrap_or_default();
            previous.extend(events);
            events = previous;
        }
        if !reset
            && anchor
                .as_ref()
                .is_some_and(|anchor| !events.iter().any(|event| event["id"] == *anchor))
        {
            if !emit(
                &next,
                "transcript_reset",
                json!({"session_id":next["session_id"]}),
            )? {
                return Ok(Value::Null);
            }
            seen.clear();
            anchor = None;
        }
        if terminal_reason(&next) {
            return Ok(Value::Null);
        }
        let start = anchor
            .as_ref()
            .and_then(|anchor| events.iter().position(|event| event["id"] == *anchor))
            .unwrap_or(0);
        if anchor.is_none() {
            anchor = events
                .first()
                .and_then(|event| event["id"].as_str())
                .map(String::from);
        }
        for event in events.into_iter().skip(start) {
            let id = event["id"].as_str().unwrap_or_default().to_owned();
            if seen.get(&id) != Some(&event) {
                if !emit(&next, "transcript", event.clone())? {
                    return Ok(Value::Null);
                }
                seen.insert(id, event);
            }
        }
        if seen.len() > 100_000 {
            return Err(error(
                "store_busy",
                "transcript follow retention limit reached",
            ));
        }
        data = next;
    }
}
