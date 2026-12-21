use super::*;
use std::fs;
use tokio::net::UnixListener;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "airship-client-{}",
            airship_engine::operations::random_hex(6)?
        ));
        fs::create_dir_all(path.join("run"))?;
        Ok(Self(path))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn hello() -> Message {
    Message::Hello {
        supported_minor: vec![0],
        host_id: "fixture-host".into(),
        generation: "fixture-generation".into(),
        capabilities: vec![],
        limits: json!({}),
    }
}

#[test]
fn missing_socket_retains_connection_stage() -> TestResult {
    let fixture = Fixture::new()?;
    let failure = runtime()
        .map_err(|e| io::Error::other(e.message))?
        .block_on(connect(&fixture.0))
        .err()
        .ok_or("connected")?;
    assert_eq!(failure.code, "service_unavailable");
    assert_eq!(failure.details["stage"], "connect");
    assert_eq!(failure.details["reason"], "socket_missing");
    assert_eq!(failure.details["retryable"], true);
    Ok(())
}

#[test]
fn delayed_hello_completes_without_restarting_owner() -> TestResult {
    let fixture = Fixture::new()?;
    runtime()
        .map_err(|e| io::Error::other(e.message))?
        .block_on(async {
            let listener = UnixListener::bind(fixture.0.join("run/service.sock"))?;
            let server = async {
                let (mut stream, _) = listener.accept().await?;
                let _ = wire::receive(&mut stream).await?;
                tokio::time::sleep(Duration::from_millis(2100)).await;
                wire::send(&mut stream, hello()).await
            };
            let (served, connected) = tokio::join!(server, connect(&fixture.0));
            served?;
            let (_, generation, host) = connected.map_err(|e| io::Error::other(e.message))?;
            assert_eq!(generation, "fixture-generation");
            assert_eq!(host, "fixture-host");
            Ok::<_, Box<dyn std::error::Error>>(())
        })
}

#[test]
fn queued_connection_reports_hello_timeout_and_can_be_cancelled() -> TestResult {
    let fixture = Fixture::new()?;
    runtime()
        .map_err(|e| io::Error::other(e.message))?
        .block_on(async {
            let _listener = UnixListener::bind(fixture.0.join("run/service.sock"))?;
            let failure = connect_with_timeout(&fixture.0, Duration::from_millis(30))
                .await
                .err()
                .ok_or("connected")?;
            assert_eq!(failure.details["stage"], "hello_receive");
            assert_eq!(failure.details["reason"], "timeout");
            assert!(
                tokio::time::timeout(Duration::from_millis(10), connect(&fixture.0))
                    .await
                    .is_err()
            );
            Ok::<_, Box<dyn std::error::Error>>(())
        })
}

#[test]
fn authentication_and_invalid_hello_are_not_transient() -> TestResult {
    let fixture = Fixture::new()?;
    runtime()
        .map_err(|e| io::Error::other(e.message))?
        .block_on(async {
            let listener = UnixListener::bind(fixture.0.join("run/service.sock"))?;
            for message in [
                Message::Reply {
                    id: "hello".into(),
                    exit: 5,
                    envelope: airship_protocol::public::Envelope::failure(
                        "hello",
                        "fixture-host",
                        error("caller_unverified", "identity verification failed"),
                    ),
                    operation_id: None,
                },
                Message::UploadReady {
                    id: "invalid".into(),
                },
            ] {
                let server = async {
                    let (mut stream, _) = listener.accept().await?;
                    let _ = wire::receive(&mut stream).await?;
                    wire::send(&mut stream, message.clone()).await
                };
                let (served, connected) = tokio::join!(server, connect(&fixture.0));
                served?;
                let failure = connected.err().ok_or("accepted invalid hello")?;
                assert_eq!(failure.details["retryable"], false);
                assert_eq!(
                    failure.details["stage"],
                    if matches!(message, Message::Reply { .. }) {
                        "authentication"
                    } else {
                        "hello_receive"
                    }
                );
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        })
}

#[test]
fn an_overloaded_service_is_retried_by_safe_reads() -> TestResult {
    let fixture = Fixture::new()?;
    runtime()
        .map_err(|e| io::Error::other(e.message))?
        .block_on(async {
            let listener = UnixListener::bind(fixture.0.join("run/service.sock"))?;
            let server = async {
                for index in 0..2 {
                    let (mut stream, _) = listener.accept().await?;
                    let _ = wire::receive(&mut stream).await?;
                    if index == 0 {
                        wire::send(&mut stream, crate::service::overloaded("fixture-host")).await?;
                        continue;
                    }
                    wire::send(&mut stream, hello()).await?;
                    let Message::Request { id, .. } = wire::receive(&mut stream).await? else {
                        return Err(io::Error::other("request"));
                    };
                    wire::send(
                        &mut stream,
                        Message::Reply {
                            id,
                            exit: 0,
                            envelope: airship_protocol::public::Envelope::success(
                                "whoami",
                                "fixture-host",
                                json!({"recovered":true}),
                            ),
                            operation_id: None,
                        },
                    )
                    .await?;
                }
                Ok::<_, io::Error>(())
            };
            let request = request_envelope(
                &fixture.0,
                Invocation {
                    command: CommandId::Whoami,
                    arguments: Default::default(),
                    options: Default::default(),
                },
            );
            let (served, response) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(server, request)
            })
            .await?;
            served?;
            let response = response.map_err(|e| io::Error::other(e.message))?;
            assert_eq!(response.data["recovered"], true);
            Ok::<_, Box<dyn std::error::Error>>(())
        })
}

#[test]
fn safe_read_reconnects_with_fresh_generation_after_disconnect() -> TestResult {
    let fixture = Fixture::new()?;
    runtime()
        .map_err(|e| io::Error::other(e.message))?
        .block_on(async {
            let listener = UnixListener::bind(fixture.0.join("run/service.sock"))?;
            let server = async {
                let mut keys = Vec::new();
                for index in 0..2 {
                    let (mut stream, _) = listener.accept().await?;
                    let _ = wire::receive(&mut stream).await?;
                    let mut greeting = hello();
                    if let Message::Hello { generation, .. } = &mut greeting {
                        *generation = format!("generation-{index}");
                    }
                    wire::send(&mut stream, greeting).await?;
                    let Message::Request {
                        id,
                        generation,
                        invocation,
                        ..
                    } = wire::receive(&mut stream).await?
                    else {
                        return Err(io::Error::other("request"));
                    };
                    assert_eq!(generation, format!("generation-{index}"));
                    assert_eq!(invocation.command, CommandId::Whoami);
                    keys.push(id.clone());
                    if index == 1 {
                        wire::send(
                            &mut stream,
                            Message::Reply {
                                id,
                                exit: 0,
                                envelope: airship_protocol::public::Envelope::success(
                                    "whoami",
                                    "fixture-host",
                                    json!({"recovered":true}),
                                ),
                                operation_id: None,
                            },
                        )
                        .await?;
                    }
                }
                assert_ne!(keys[0], keys[1]);
                Ok::<_, io::Error>(())
            };
            let request = request_envelope(
                &fixture.0,
                Invocation {
                    command: CommandId::Whoami,
                    arguments: Default::default(),
                    options: Default::default(),
                },
            );
            let (served, response) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(server, request)
            })
            .await?;
            served?;
            assert_eq!(
                response.map_err(|e| io::Error::other(e.message))?.data["recovered"],
                true
            );
            Ok::<_, Box<dyn std::error::Error>>(())
        })
}

#[test]
fn uncertain_mutation_is_never_replayed() -> TestResult {
    let fixture = Fixture::new()?;
    runtime()
        .map_err(|e| io::Error::other(e.message))?
        .block_on(async {
            let listener = UnixListener::bind(fixture.0.join("run/service.sock"))?;
            let server = async {
                let (mut stream, _) = listener.accept().await?;
                let _ = wire::receive(&mut stream).await?;
                wire::send(&mut stream, hello()).await?;
                let Message::Request { invocation, .. } = wire::receive(&mut stream).await? else {
                    return Err(io::Error::other("request"));
                };
                assert_eq!(invocation.command, CommandId::Send);
                drop(stream);
                assert!(
                    tokio::time::timeout(Duration::from_millis(500), listener.accept())
                        .await
                        .is_err()
                );
                Ok::<_, io::Error>(())
            };
            let invocation = Invocation {
                command: CommandId::Send,
                arguments: serde_json::from_value(
                    json!({"target":"fixture","text":"exact answer"}),
                )?,
                options: Default::default(),
            };
            let (served, response) = tokio::join!(server, request_envelope(&fixture.0, invocation));
            served?;
            let failure = response.err().ok_or("unexpected success")?;
            assert_eq!(failure.code, "operation_outcome_unknown");
            assert_eq!(failure.details["stage"], "response");
            assert!(failure.details["request_key"]["random"].is_string());
            Ok::<_, Box<dyn std::error::Error>>(())
        })
}

#[test]
fn locked_owner_with_failed_handshake_remains_running_but_not_ready() -> TestResult {
    let fixture = Fixture::new()?;
    let owner = fs::File::create(fixture.0.join("run/owner.lock"))?;
    owner.try_lock()?;
    let status = runtime()
        .map_err(|e| io::Error::other(e.message))?
        .block_on(status(&fixture.0, "fixture-host"))
        .map_err(|e| io::Error::other(e.message))?;
    assert_eq!(status["running"], true);
    assert_eq!(status["ready"], false);
    assert_eq!(status["state"], "connecting");
    assert_eq!(
        status["connection_error"]["details"]["reason"],
        "socket_missing"
    );
    Ok(())
}

#[test]
fn first_launch_returns_missing_registration_without_creating_a_home() -> TestResult {
    let fixture = Fixture::new()?;
    let home = fixture.0.join("absent");
    let invocation = Invocation {
        command: CommandId::ServiceEnsure,
        arguments: serde_json::from_value(json!({"operator":true}))?,
        options: Default::default(),
    };
    let failure = runtime()
        .map_err(|e| io::Error::other(e.message))?
        .block_on(ensure(&home, "fixture-host", &invocation))
        .err()
        .ok_or("started missing installation")?;
    assert_eq!(failure.code, "service_unavailable");
    assert_eq!(failure.details["reason"], "not_registered");
    assert!(!home.exists());
    Ok(())
}

#[test]
fn conditional_writes_do_not_retry_after_a_lost_response() -> TestResult {
    let fixture = Fixture::new()?;
    runtime()
        .map_err(|e| io::Error::other(e.message))?
        .block_on(async {
            let listener = UnixListener::bind(fixture.0.join("run/service.sock"))?;
            for (command, arguments) in [
                (CommandId::Doctor, json!({"canary":true})),
                (CommandId::Doctor, json!({"repair":true})),
                (CommandId::Doctor, json!({"live":true})),
                (
                    CommandId::Dialog,
                    json!({"target":"fixture","choose":"exact answer"}),
                ),
                (
                    CommandId::FrameworkSettings,
                    json!({"key":"setting","value":"exact value"}),
                ),
            ] {
                let invocation = Invocation {
                    command,
                    arguments: serde_json::from_value(arguments)?,
                    options: Default::default(),
                };
                assert!(!safe_read(&invocation));
                let server = async {
                    let (mut stream, _) = listener.accept().await?;
                    let _ = wire::receive(&mut stream).await?;
                    wire::send(&mut stream, hello()).await?;
                    let Message::Request { invocation, .. } = wire::receive(&mut stream).await?
                    else {
                        return Err(io::Error::other("request"));
                    };
                    assert_eq!(invocation.command, command);
                    drop(stream);
                    assert!(
                        tokio::time::timeout(Duration::from_millis(350), listener.accept())
                            .await
                            .is_err()
                    );
                    Ok::<_, io::Error>(())
                };
                let (served, response) =
                    tokio::join!(server, request_envelope(&fixture.0, invocation));
                served?;
                assert_eq!(
                    response.err().ok_or("unexpected success")?.code,
                    "operation_outcome_unknown"
                );
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        })
}

#[test]
fn read_recovery_is_bounded_and_refuses_a_changed_host() -> TestResult {
    for changed_host in [false, true] {
        let fixture = Fixture::new()?;
        runtime()
            .map_err(|e| io::Error::other(e.message))?
            .block_on(async {
                let listener = UnixListener::bind(fixture.0.join("run/service.sock"))?;
                let server = async {
                    for index in 0..if changed_host { 2 } else { 3 } {
                        let (mut stream, _) = listener.accept().await?;
                        let _ = wire::receive(&mut stream).await?;
                        let mut greeting = hello();
                        if changed_host
                            && index == 1
                            && let Message::Hello { host_id, .. } = &mut greeting
                        {
                            *host_id = "other-host".into();
                        }
                        wire::send(&mut stream, greeting).await?;
                        let request = wire::receive(&mut stream).await;
                        if changed_host && index == 1 {
                            assert!(request.is_err());
                        } else {
                            assert!(matches!(request?, Message::Request { .. }));
                        }
                    }
                    assert!(
                        tokio::time::timeout(Duration::from_millis(350), listener.accept())
                            .await
                            .is_err()
                    );
                    Ok::<_, io::Error>(())
                };
                let invocation = Invocation {
                    command: CommandId::Whoami,
                    arguments: Default::default(),
                    options: Default::default(),
                };
                let (served, response) = tokio::time::timeout(Duration::from_secs(3), async {
                    tokio::join!(server, request_envelope(&fixture.0, invocation))
                })
                .await?;
                served?;
                let failure = response.err().ok_or("unexpected success")?;
                assert_eq!(failure.code, "service_unavailable");
                assert_eq!(
                    failure.details["reason"],
                    if changed_host {
                        "host_mismatch"
                    } else {
                        "disconnected"
                    }
                );
                assert_eq!(failure.details["retryable"], !changed_host);
                Ok::<_, Box<dyn std::error::Error>>(())
            })?;
    }
    Ok(())
}

#[test]
fn reconciliation_hello_is_retryable_without_reclassifying_authority_refusals() -> TestResult {
    let fixture = Fixture::new()?;
    runtime()
        .map_err(|failure| io::Error::other(failure.message))?
        .block_on(async {
            let listener = UnixListener::bind(fixture.0.join("run/service.sock"))?;
            for code in ["service_unavailable", "caller_unverified", "delegation_invalid"] {
                let mut failure = error(code, "synthetic service reconciliation");
                failure.details = json!({"stage":"reconciliation","reason":"launch_ownership_changing","retryable":true});
                let message = Message::Reply {
                    id: "hello".into(),
                    exit: failure.kind.code(),
                    envelope: airship_protocol::public::Envelope::failure("hello", "fixture-host", failure),
                    operation_id: None,
                };
                let server = async {
                    let (mut stream, _) = listener.accept().await?;
                    let _ = wire::receive(&mut stream).await?;
                    wire::send(&mut stream, message).await
                };
                let (served, connected) = tokio::join!(server, connect(&fixture.0));
                served?;
                let failure = connected.err().ok_or("unready service accepted")?;
                assert_eq!(failure.code, code);
                assert_eq!(failure.details["retryable"], code == "service_unavailable");
                assert_eq!(failure.details["stage"], if code == "service_unavailable" { "reconciliation" } else { "authentication" });
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        })
}
