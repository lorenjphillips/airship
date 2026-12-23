use super::ResyncBudget;

use super::*;

#[test]
fn complete_watch_frame_uses_one_write_and_preserves_jsonl()
-> Result<(), Box<dyn std::error::Error>> {
    #[derive(Default)]
    struct Output {
        bytes: Vec<u8>,
        writes: usize,
        flushes: usize,
    }
    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }
    let line = EventLine {
        schema: airship_protocol::SCHEMA.into(),
        command: "status".into(),
        host: "fixture".into(),
        event: json!({"type":"host","host":"fixture","ts":1000,"data":{"units":[{"last_message":"x".repeat(200 * 1024)}]}}),
    };
    let mut output = Output::default();
    write_event_line(&mut output, &line)?;
    assert_eq!(output.writes, 1);
    assert_eq!(output.flushes, 1);
    assert_eq!(output.bytes.last(), Some(&b'\n'));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.bytes)?,
        serde_json::to_value(line)?
    );
    Ok(())
}

#[tokio::test]
async fn overflowed_or_disconnected_watch_reconnects_for_a_snapshot()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!(
        "as-watch-{}",
        airship_engine::operations::random_hex(6)?
    ));
    std::fs::create_dir_all(home.join("run"))?;
    let listener = tokio::net::UnixListener::bind(home.join("run/service.sock"))?;
    let server = async {
        let mut cursors = Vec::new();
        for step in 0..4 {
            let (mut stream, _) = listener.accept().await?;
            let _ = wire::receive(&mut stream).await?;
            let hello = Message::Hello {
                supported_minor: vec![0],
                host_id: "host-fixture".into(),
                generation: "generation-fixture".into(),
                capabilities: vec![],
                limits: json!({}),
            };
            wire::send(&mut stream, hello).await?;
            let Message::Subscribe { id, cursor, .. } = wire::receive(&mut stream).await? else {
                return Err(io::Error::other("expected subscription"));
            };
            cursors.push(cursor);
            if step == 2 {
                let event = Message::Event {
                    id,
                    cursor: airship_protocol::ipc::Cursor {
                        generation: "generation-fixture".into(),
                        seq: 0,
                    },
                    entity_kind: "host".into(),
                    entity_id: "host-fixture".into(),
                    revision: 0,
                    event_type: "host_beat".into(),
                    data: Value::Null,
                };
                wire::send(&mut stream, event).await?;
                continue;
            }
            if step == 3 {
                continue;
            }
            let resync = Message::ResyncRequired {
                id,
                reason: "subscriber fell behind".into(),
                earliest_cursor: airship_protocol::ipc::Cursor {
                    generation: "generation-fixture".into(),
                    seq: 9,
                },
            };
            wire::send(&mut stream, resync).await?;
        }
        Ok::<_, io::Error>(cursors)
    };
    let invocation = Invocation {
        command: CommandId::Status,
        arguments: Default::default(),
        options: serde_json::from_value(json!({"host":"all"}))?,
    };
    let client = async {
        let (_refresh, mut refresh) = tokio::sync::mpsc::channel(1);
        let mut budget = ResyncBudget::default();
        let mut open = true;
        for step in 0..4 {
            let again = watch::watch_once(
                &home,
                &invocation,
                Duration::from_secs(5),
                &mut budget,
                &mut refresh,
                &mut open,
            );
            assert_eq!(again.await.is_ok_and(|again| again), step < 3);
        }
    };
    let (cursors, ()) = tokio::join!(server, client);
    std::fs::remove_dir_all(&home)?;
    assert_eq!(cursors?, [None, None, None, None]);
    Ok(())
}

async fn move_wait_fixture(
    home: &Path,
    finish_after: Duration,
    disconnect: bool,
    timeout: Value,
) -> Result<airship_protocol::public::Envelope, Box<dyn std::error::Error>> {
    let listener = tokio::net::UnixListener::bind(home.join("run/service.sock"))?;
    let saved = home.join("move-result.json");
    std::fs::write(
        &saved,
        json!({"move_id":"mv-fixture","outcome":"moved","session_id":"session-fixture"})
            .to_string(),
    )?;
    let server: tokio::task::JoinHandle<io::Result<()>> = tokio::spawn(async move {
        let finished = tokio::time::Instant::now() + finish_after;
        let mut disconnects = if disconnect { 2 } else { 0 };
        loop {
            let (mut stream, _) = listener.accept().await?;
            let _ = wire::receive(&mut stream).await?;
            wire::send(
                &mut stream,
                Message::Hello {
                    supported_minor: vec![0],
                    host_id: "host-fixture".into(),
                    generation: "generation-fixture".into(),
                    capabilities: vec![],
                    limits: json!({}),
                },
            )
            .await?;
            let Message::Request { id, invocation, .. } = wire::receive(&mut stream).await? else {
                return Err(io::Error::other("expected wait request"));
            };
            let invocation = crate::cli::validate_invocation(&invocation)
                .map_err(|failure| io::Error::other(failure.message))?;
            assert_eq!(invocation.command, CommandId::MoveWait);
            assert_eq!(invocation.arguments["id"], "mv-fixture");
            if disconnects > 0 {
                disconnects -= 1;
                if disconnects == 0 {
                    let envelope = airship_protocol::public::Envelope::failure(
                        "move wait",
                        "host-fixture",
                        error("operation_outcome_unknown", "bridge connection ended"),
                    );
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
                continue;
            }
            let wait = airship_engine::delivery::wait_duration(invocation.arguments.get("timeout"))
                .map_err(io::Error::other)?;
            tokio::time::sleep_until(finished.min(tokio::time::Instant::now() + wait)).await;
            let envelope = if tokio::time::Instant::now() >= finished {
                airship_protocol::public::Envelope::success(
                    "move wait",
                    "host-fixture",
                    serde_json::from_slice(&std::fs::read(&saved)?)?,
                )
            } else {
                let mut failure = error(
                    "move_in_progress",
                    "move continues as a durable service job",
                );
                failure.details =
                    json!({"move_id":"mv-fixture","outcome":"in_progress","state":"quiescing"});
                airship_protocol::public::Envelope::failure("move wait", "host-fixture", failure)
            };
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
    });
    let result = tokio::time::timeout(
        Duration::from_secs(40),
        request_envelope(
            home,
            Invocation {
                command: CommandId::MoveWait,
                arguments: serde_json::from_value(json!({"id":"mv-fixture","timeout":timeout}))?,
                options: Default::default(),
            },
        ),
    )
    .await;
    server.abort();
    let _ = server.await;
    Ok(result?.map_err(|failure| io::Error::other(failure.message))?)
}

fn move_wait_case(
    finish_after: Duration,
    disconnect: bool,
    timeout: Value,
) -> Result<airship_protocol::public::Envelope, Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!(
        "as-wait-{}",
        airship_engine::operations::random_hex(8)?
    ));
    std::fs::create_dir_all(home.join("run"))?;
    let result = runtime()
        .map_err(|failure| io::Error::other(failure.message))?
        .block_on(move_wait_fixture(&home, finish_after, disconnect, timeout));
    std::fs::remove_dir_all(home)?;
    result
}

#[test]
fn move_wait_reconnects_to_saved_terminal_result() -> Result<(), Box<dyn std::error::Error>> {
    let envelope = move_wait_case(Duration::ZERO, true, json!("45"))?;
    assert!(envelope.ok);
    assert_eq!(envelope.data["outcome"], "moved");
    assert_eq!(envelope.data["session_id"], "session-fixture");
    let attached_late = move_wait_case(Duration::ZERO, false, json!("45"))?;
    assert_eq!(attached_late.data, envelope.data);
    Ok(())
}

#[test]
fn move_wait_timeout_retains_durable_state() -> Result<(), Box<dyn std::error::Error>> {
    let envelope = move_wait_case(Duration::from_secs(60), false, json!("100ms"))?;
    assert_eq!(
        envelope.error.as_ref().map(|failure| failure.code.as_str()),
        Some("move_in_progress")
    );
    assert_eq!(
        envelope
            .error
            .as_ref()
            .map(|failure| &failure.details["state"]),
        Some(&json!("quiescing"))
    );
    Ok(())
}

async fn quiet_reply(
    home: &Path,
    command: CommandId,
    dry_run: bool,
    quiet: Duration,
) -> Result<(Result<Value, ErrorRecord>, Duration), Box<dyn std::error::Error>> {
    let listener = tokio::net::UnixListener::bind(home.join("run/service.sock"))?;
    let server: tokio::task::JoinHandle<io::Result<()>> = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let _ = wire::receive(&mut stream).await?;
        wire::send(
            &mut stream,
            Message::Hello {
                supported_minor: vec![0],
                host_id: "host-fixture".into(),
                generation: "generation-fixture".into(),
                capabilities: vec![],
                limits: json!({}),
            },
        )
        .await?;
        let Message::Request { id, .. } = wire::receive(&mut stream).await? else {
            return Err(io::Error::other("expected runner request"));
        };
        tokio::time::sleep(quiet).await;
        let envelope = airship_protocol::public::Envelope::success(
            command.wire(),
            "host-fixture",
            json!({"key":"agent","exit":0,"last_message":"Synthetic completion"}),
        );
        wire::send(
            &mut stream,
            Message::Reply {
                id,
                exit: envelope.exit_code(),
                envelope,
                operation_id: None,
            },
        )
        .await
    });
    let started = tokio::time::Instant::now();
    let result = request(
        home,
        Invocation {
            command,
            arguments: Default::default(),
            options: serde_json::from_value(json!({"dry_run":dry_run}))?,
        },
    )
    .await;
    let waited = started.elapsed();
    server.abort();
    let _ = server.await;
    Ok((result, waited))
}

#[test]
fn runner_step_replies_outlive_the_ordinary_response_deadline()
-> Result<(), Box<dyn std::error::Error>> {
    let quiet = Duration::from_secs(3 * 60 * 60);
    for (command, dry_run) in [
        (CommandId::Exec, false),
        (CommandId::InternalRehydrate, false),
        (CommandId::Exec, true),
    ] {
        let home = std::env::temp_dir().join(format!(
            "as-step-{}",
            airship_engine::operations::random_hex(8)?
        ));
        std::fs::create_dir_all(home.join("run"))?;
        let outcome = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()?
            .block_on(quiet_reply(&home, command, dry_run, quiet));
        std::fs::remove_dir_all(home)?;
        let (result, waited) = outcome?;
        if dry_run {
            assert_eq!(
                result.err().map(|failure| failure.code),
                Some("operation_outcome_unknown".into())
            );
            assert_eq!(waited, Duration::from_secs(30));
        } else {
            let data = result.map_err(|failure| io::Error::other(failure.message))?;
            assert_eq!(data["last_message"], "Synthetic completion");
            assert_eq!(waited, quiet);
        }
    }
    Ok(())
}

#[tokio::test]
async fn start_sends_the_prompt_file_content_to_the_selected_host()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!(
        "as-prompt-{}",
        airship_engine::operations::random_hex(6)?
    ));
    std::fs::create_dir_all(home.join("run"))?;
    let path = home.join("prompt.md");
    let start = || -> serde_json::Result<Invocation> {
        Ok(Invocation {
            command: CommandId::Start,
            arguments: serde_json::from_value(json!({"name":"sample","prompt_file":path}))?,
            options: serde_json::from_value(json!({"host":"box-b"}))?,
        })
    };
    let missing = request(&home, start()?).await;
    let limit = airship_engine::operations::OPERATION_LIMIT;
    std::fs::write(&path, "é".repeat(limit / 2 + 1))?;
    let oversized = request(&home, start()?).await;
    std::fs::write(&path, "First line\nSecond line café\n")?;
    let listener = tokio::net::UnixListener::bind(home.join("run/service.sock"))?;
    let server = async {
        let (mut stream, _) = listener.accept().await?;
        let _ = wire::receive(&mut stream).await?;
        let hello = Message::Hello {
            supported_minor: vec![0],
            host_id: "host-fixture".into(),
            generation: "generation-fixture".into(),
            capabilities: vec![],
            limits: json!({}),
        };
        wire::send(&mut stream, hello).await?;
        let Message::Request { id, invocation, .. } = wire::receive(&mut stream).await? else {
            return Err(io::Error::other("expected start request"));
        };
        let envelope = airship_protocol::public::Envelope::failure(
            "start",
            "host-fixture",
            service::storage_error(airship_engine::storage::Error::InvalidRequest(
                "operation_size",
            )),
        );
        let reply = Message::Reply {
            id,
            exit: envelope.exit_code(),
            envelope,
            operation_id: None,
        };
        wire::send(&mut stream, reply).await?;
        Ok(invocation)
    };
    let (sent, refused) = tokio::time::timeout(Duration::from_secs(10), async {
        Ok::<_, serde_json::Error>(tokio::join!(server, request(&home, start()?)))
    })
    .await??;
    std::fs::remove_dir_all(&home)?;
    let failure = missing.err().ok_or("a missing prompt file was accepted")?;
    assert_eq!(failure.code, "invalid_value");
    assert!(failure.message.contains(&path.display().to_string()));
    for refusal in [oversized, refused] {
        let failure = refusal.err().ok_or("an oversized prompt was accepted")?;
        assert_eq!(failure.code, "content_too_large");
        assert!(failure.message.contains(&path.display().to_string()));
        assert_eq!(failure.details["limit"], limit);
        assert!(failure.hint.is_some());
    }
    let sent = sent?;
    assert_eq!(sent.options["host"], "box-b");
    assert_eq!(sent.arguments["prompt"], "First line\nSecond line café\n");
    assert!(!sent.arguments.contains_key("prompt_file"));
    Ok(())
}

async fn restarted_service(
    home: &Path,
    replies: Vec<Option<airship_protocol::public::Envelope>>,
) -> io::Result<Vec<bool>> {
    let socket = home.join("run/service.sock");
    let mut again = Vec::new();
    for reply in replies {
        let listener = tokio::net::UnixListener::bind(&socket)?;
        let (mut stream, _) = listener.accept().await?;
        let _ = wire::receive(&mut stream).await?;
        wire::send(
            &mut stream,
            Message::Hello {
                supported_minor: vec![0],
                host_id: "host-fixture".into(),
                generation: "generation-fixture".into(),
                capabilities: vec![],
                limits: json!({}),
            },
        )
        .await?;
        let Message::Request { id, invocation, .. } = wire::receive(&mut stream).await? else {
            return Err(io::Error::other("expected runner request"));
        };
        again.push(invocation.arguments.contains_key("again"));
        if let Some(envelope) = reply {
            let reply = Message::Reply {
                id,
                exit: envelope.exit_code(),
                envelope,
                operation_id: None,
            };
            wire::send(&mut stream, reply).await?;
        } else {
            tokio::time::sleep(RESTART_WAIT * 6).await;
        }
        drop((stream, listener));
        std::fs::remove_file(&socket)?;
        tokio::time::sleep(Duration::from_secs(90)).await;
    }
    Ok(again)
}

#[test]
fn a_runner_waits_for_the_service_and_never_repeats_a_delivered_turn()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!(
        "as-lost-{}",
        airship_engine::operations::random_hex(8)?
    ));
    std::fs::create_dir_all(home.join("run"))?;
    let invocation = Invocation {
        command: CommandId::Exec,
        arguments: serde_json::from_value(json!({"key":"agent","again":true}))?,
        options: Default::default(),
    };
    let runner = Runner {
        directory: home.clone(),
        launch: "launch-fixture".into(),
    };
    let mut busy = error("busy", "maintenance");
    busy.details = json!({"retryable":true});
    let envelope = |failure| airship_protocol::public::Envelope::failure("exec", "h", failure);
    let done = airship_protocol::public::Envelope::success("exec", "h", json!({"exit":0}));
    let replies = vec![Some(envelope(busy)), None, Some(done)];
    let outcome = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()?
        .block_on(async {
            let service = tokio::spawn({
                let home = home.clone();
                async move { restarted_service(&home, replies).await }
            });
            let result = outlast_restart(&home, invocation.clone(), &runner).await;
            let again = tokio::time::timeout(RESTART_WAIT, service)
                .await?
                .map_err(io::Error::other)??;
            let marked = home.join(service::INTERRUPTED).exists();
            let started = tokio::time::Instant::now();
            let lost = outlast_restart(&home, invocation, &runner).await;
            Ok::<_, io::Error>((result, again, marked, lost, started.elapsed()))
        });
    let marker = std::fs::read_to_string(home.join(service::INTERRUPTED));
    std::fs::remove_dir_all(home)?;
    let (result, again, marked, lost, waited) = outcome?;
    assert!(result.is_ok_and(|envelope| envelope.ok));
    assert_eq!(again, [true, true, false]);
    assert!(!marked);
    assert!(
        lost.is_err_and(|failure| failure.code == "service_unavailable"
            && failure.details["reason"] == service::INTERRUPTED)
    );
    assert!(waited >= RESTART_WAIT && waited < RESTART_WAIT + Duration::from_secs(5));
    assert_eq!(marker?, "launch-fixture");
    Ok(())
}

#[test]
fn a_runner_waits_as_long_as_the_service_asks_up_to_fifteen_minutes()
-> Result<(), Box<dyn std::error::Error>> {
    for (asked, expected) in [
        (json!(120), 120),
        (json!(86_400), 900),
        (json!(u64::MAX), 900),
    ] {
        let home = std::env::temp_dir().join(format!(
            "as-wait-{}",
            airship_engine::operations::random_hex(8)?
        ));
        std::fs::create_dir_all(home.join("run"))?;
        let invocation = Invocation {
            command: CommandId::Exec,
            arguments: serde_json::from_value(json!({"key":"agent"}))?,
            options: Default::default(),
        };
        let runner = Runner {
            directory: home.clone(),
            launch: "launch-fixture".into(),
        };
        let mut busy = error("busy", "no free turn");
        busy.details = json!({"retryable":true,"retry_after_s":asked});
        let replies = vec![
            Some(airship_protocol::public::Envelope::failure(
                "exec", "h", busy,
            )),
            Some(airship_protocol::public::Envelope::success(
                "exec",
                "h",
                json!({"exit":0}),
            )),
        ];
        let outcome = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()?
            .block_on(async {
                let service = tokio::spawn({
                    let home = home.clone();
                    async move { restarted_service(&home, replies).await }
                });
                tokio::task::yield_now().await;
                let started = tokio::time::Instant::now();
                let result = outlast_restart(&home, invocation, &runner).await;
                let waited = started.elapsed();
                service.await.map_err(io::Error::other)??;
                Ok::<_, io::Error>((result, waited))
            });
        std::fs::remove_dir_all(home)?;
        let (result, waited) = outcome?;
        assert!(result.is_ok_and(|envelope| envelope.ok));
        assert_eq!(waited.as_secs(), expected);
    }
    Ok(())
}

#[test]
fn a_connection_closed_by_a_stopping_service_is_retryable() {
    for kind in [
        io::ErrorKind::NotConnected,
        io::ErrorKind::ConnectionAborted,
        io::ErrorKind::ConnectionReset,
    ] {
        let failure = connection_io("peer", kind.into());
        assert_eq!(failure.details["reason"], "disconnected");
        assert_eq!(failure.details["retryable"], true);
    }
}

#[test]
fn resync_stops_after_three_consecutive_attempts_and_resets_after_snapshot() {
    let mut budget = ResyncBudget::default();
    assert!(budget.retry().is_ok());
    assert!(budget.retry().is_ok());
    budget.completed();
    assert!(budget.retry().is_ok());
    assert!(budget.retry().is_ok());
    let failure = budget.retry().err();
    assert!(failure.is_some_and(|failure| failure.code == "store_busy"
        && failure.hint.as_deref() == Some("airship status --brief")));
}
