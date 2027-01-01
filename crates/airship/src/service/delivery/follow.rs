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

fn identity(data: &Value) -> Value {
    IDENTITY
        .iter()
        .map(|key| ((*key).to_owned(), data[*key].clone()))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn detail(data: &Value) -> (Vec<Value>, Value) {
    let live = &data["live"];
    let tools = live["tools"].as_array().cloned().unwrap_or_default();
    (tools, live["reply"].clone())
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

pub(super) async fn run(home: &Path, invocation: Invocation) -> Result<Value, ErrorRecord> {
    let (closed_tx, closed) = tokio::sync::oneshot::channel();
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
    follow(
        invocation,
        closed,
        |invocation| request(home, invocation),
        write,
    )
    .await
}

async fn follow<F: Future<Output = Result<Value, ErrorRecord>>>(
    mut invocation: Invocation,
    mut closed: tokio::sync::oneshot::Receiver<()>,
    mut request: impl FnMut(Invocation) -> F,
    mut write: impl FnMut(serde_json::Result<Value>) -> Result<bool, ErrorRecord>,
) -> Result<Value, ErrorRecord> {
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
    let mut data = request(invocation.clone()).await?;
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
    let mut shown = detail(&data);
    let mut idle = 0u32;
    let mut failures = 0u32;
    let mut last = None;
    loop {
        if let Some(started) = last {
            let interval = if failures == 0 && (data["follow_waited"] == true || idle == 0) {
                Duration::from_millis(40)
            } else {
                pause(idle)
            };
            if matches!(
                race(&mut closed, tokio::time::sleep_until(started + interval)).await,
                Left(_)
            ) {
                return Ok(Value::Null);
            }
        }
        last = Some(tokio::time::Instant::now());
        let mut next = invocation.clone();
        next.arguments.insert("follow".into(), json!(true));
        if let Some(cursor) = data["cursor"].as_str() {
            next.arguments.insert("after".into(), json!(cursor));
        }
        if data["live"]["revision"].is_u64() {
            let revision = data["live"]["revision"].clone();
            next.options.insert("live".into(), revision);
        }
        let mut next = match race(&mut closed, request(next)).await {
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
                        | "queue_full"
                        | "delegation_invalid"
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
        let line = |kind: &str, field: &str, event: Value| {
            let host = next["host"].as_str().unwrap_or_default();
            let mut event = json!({"type":kind,"unit":next["unit"],"host":host,field:event});
            if let Some(tokens) = next.get("turn_output_tokens") {
                event["turn_output_tokens"] = tokens.clone();
            }
            serde_json::to_value(EventLine {
                schema: airship_protocol::SCHEMA.into(),
                command: "transcript".into(),
                host: host.into(),
                event,
            })
        };
        if replaced {
            shown = Default::default();
            let mut reset = identity(&next);
            if data["reason"] == "session_unknown"
                && data["cursor"].is_null()
                && next["reset"] != true
            {
                reset["before"] = next["before"].clone();
                reset["reason"] = next["reason"].clone();
                reset["events"] = json!([]);
            }
            if !write(line("transcript_reset", "data", reset))? {
                return Ok(Value::Null);
            }
        }
        for event in events {
            if !write(line("transcript", "data", event.clone()))? {
                return Ok(Value::Null);
            }
        }
        let current = detail(&next);
        let moved = current != shown && next["live"].is_object();
        if moved {
            shown = current;
            if !write(line("transcript_live", "live", next["live"].clone()))? {
                return Ok(Value::Null);
            }
        }
        if terminal_reason(&next) {
            return Ok(Value::Null);
        }
        idle = if events.is_empty() && !replaced && !moved {
            idle.saturating_add(1)
        } else {
            0
        };
        data = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use airship_engine::{delivery::transcript::Window, runtimes::ReadAdapter};
    use std::{cell::RefCell, rc::Rc};

    const SESSION: &str = "12345678-1234-4234-8234-123456789abc";

    fn append(path: &Path, records: &[Value]) -> io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        for record in records {
            writeln!(file, "{record}")?;
        }
        Ok(())
    }

    fn read(path: &Path, invocation: &Invocation, launch: &str) -> Result<Value, ErrorRecord> {
        let window = match invocation.arguments.get("after").and_then(Value::as_str) {
            Some(cursor) => Window::After(cursor, 200),
            None => Window::Tail(200),
        };
        let mut data = json!({"unit":"planner","unit_id":"unit-fixture","launch_id":launch,"conversation_revision":1,"host":"studio","runtime":"claude","session_id":SESSION});
        let page = ReadAdapter::Claude
            .read_transcript(path, SESSION, window)
            .map_err(|failure| error("internal", failure.to_string()))?
            .page();
        for (key, value) in page.as_object().into_iter().flatten() {
            data[key] = value.clone();
        }
        Ok(data)
    }

    #[tokio::test]
    async fn first_session_supplies_binding_before_deltas() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_open, closed) = tokio::sync::oneshot::channel();
        let invocation = Invocation {
            command: CommandId::Transcript,
            arguments: serde_json::from_value(json!({"target":"planner","follow":true}))?,
            options: Default::default(),
        };
        let mut lines = Vec::new();
        follow(invocation, closed, |request| {
            let page = if request.arguments.contains_key("follow") {
                json!({"unit_id":"unit","launch_id":"launch","conversation_revision":0,"session_id":SESSION,"before":"token","events":[{"id":"first","kind":"user"}]})
            } else {
                json!({"unit_id":"unit","launch_id":"launch","conversation_revision":0,"reason":"session_unknown","events":[]})
            };
            async move { Ok(page) }
        }, |line| {
            lines.push(line.map_err(|failure| error("internal", failure.to_string()))?);
            Ok(lines.len() < 3)
        }).await.map_err(|failure| failure.message)?;
        assert_eq!(lines[1]["event"]["type"], "transcript_reset");
        assert_eq!(lines[1]["event"]["data"]["session_id"], SESSION);
        assert_eq!(lines[1]["event"]["data"]["events"], json!([]));
        assert_eq!(lines[1]["event"]["data"]["before"], "token");
        assert_eq!(lines[2]["event"]["data"]["id"], "first");
        Ok(())
    }

    #[tokio::test]
    async fn follow_prints_one_page_then_only_cursor_deltas()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-follow-{}",
            airship_engine::operations::random_hex(16)?
        ));
        std::fs::create_dir(&root)?;
        let path = root.join("session.jsonl");
        let text = |id: &str, body: &str| json!({"type":"user","sessionId":SESSION,"uuid":id,"timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"text","text":body}]}});
        append(
            &path,
            &[
                text("first", "first"),
                json!({"type":"assistant","sessionId":SESSION,"uuid":"call","timestamp":"2026-01-01T00:00:00Z","message":{"id":"reply","usage":{"output_tokens":12},"content":[{"type":"tool_use","id":"tool-a","name":"Bash","input":{"command":"printf fixture"}}]}}),
            ],
        )?;
        let (closed_tx, closed) = tokio::sync::oneshot::channel();
        let mut closed_tx = Some(closed_tx);
        let requests = Rc::new(RefCell::new(Vec::new()));
        let lines = Rc::new(RefCell::new(Vec::new()));
        let seen = requests.clone();
        let source = path.clone();
        let mut invocation = Invocation {
            command: CommandId::Transcript,
            arguments: serde_json::from_value(json!({"target":"planner","follow":true}))?,
            options: Default::default(),
        };
        let written = lines.clone();
        let result = follow(
            invocation.clone(),
            closed,
            move |invocation| {
                let call = seen.borrow().len();
                seen.borrow_mut().push(invocation.arguments.clone());
                let result = (|| {
                    match call {
                        1 => {}
                        2 => append(
                            &source,
                            &[
                                text("second", "second"),
                                json!({"type":"user","sessionId":SESSION,"uuid":"result","timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"tool_result","tool_use_id":"tool-a","content":"done"}]}}),
                            ],
                        )
                        .map_err(|failure| error("internal", failure.to_string()))?,
                        3 => return read(&source, &invocation, "launch-next"),
                        4 => {
                            closed_tx.take();
                        }
                        _ => {}
                    }
                    read(&source, &invocation, "launch-fixture")
                })();
                async move { result }
            },
            move |line| {
                written
                    .borrow_mut()
                    .push(line.map_err(|failure| error("internal", failure.to_string()))?);
                Ok(true)
            },
        )
        .await;
        std::fs::remove_dir_all(&root)?;
        assert_eq!(result.map_err(|failure| failure.message)?, Value::Null);
        let lines = lines.take();
        let requests = requests.take();
        assert_eq!(lines[0]["ok"], true);
        assert_eq!(lines[0]["data"]["events"].as_array().map(Vec::len), Some(2));
        let cursor = lines[0]["data"]["cursor"].clone();
        assert!(requests[0].get("after").is_none() && requests[0].get("follow").is_none());
        assert_eq!(requests[1]["after"], cursor);
        assert_eq!(requests[1]["follow"], true);
        assert_eq!(requests[1]["target"], "studio:unit-fixture");
        assert_eq!(requests[2]["after"], cursor);
        assert_ne!(requests[3]["after"], cursor);
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1]["event"]["type"], "transcript");
        assert_eq!(lines[1]["event"]["data"]["text"], "second");
        assert_eq!(
            lines[2]["event"]["data"]["id"],
            lines[0]["data"]["events"][1]["id"]
        );
        assert_eq!(lines[2]["event"]["data"]["tool"]["status"], "ok");
        assert_eq!(lines[0]["data"]["turn_output_tokens"], 12);
        for line in &lines[1..3] {
            assert_eq!(line["event"]["turn_output_tokens"], 0);
            assert!(line["event"].get("ts").is_none());
            assert!(line["event"]["data"].get("unit_id").is_none());
            assert!(line["event"]["data"].get("session_id").is_none());
        }
        assert_eq!(lines[3]["event"]["type"], "transcript_reset");
        assert!(lines[3]["event"]["data"].get("events").is_none());
        assert_eq!(lines[3]["event"]["data"]["launch_id"], "launch-next");
        invocation.arguments.insert("full".into(), json!("event"));
        let (_open, closed) = tokio::sync::oneshot::channel();
        let refused = follow(
            invocation,
            closed,
            |_| async { Ok(Value::Null) },
            |_| Ok(true),
        )
        .await;
        assert_eq!(
            refused.err().map(|failure| failure.code),
            Some("bad_args".into())
        );
        Ok(())
    }
}
