use super::*;

pub async fn status(home: &Path, host: &str) -> Result<Value, ErrorRecord> {
    let owner = match std::fs::File::open(home.join("run/owner.lock")) {
        Ok(file) => file,
        Err(failure) if failure.kind() == io::ErrorKind::NotFound => {
            return Ok(json!({"running": false, "ready":false,"state":"stopped", "host": host}));
        }
        Err(failure) => return Err(error("internal", failure.to_string())),
    };
    match owner.try_lock() {
        Ok(()) => {
            return Ok(json!({"running": false,"ready":false,"state":"stopped", "host": host}));
        }
        Err(std::fs::TryLockError::WouldBlock) => {}
        Err(failure) => return Err(error("internal", failure.to_string())),
    }
    match greet(home, Duration::from_secs(5)).await {
        Ok((_, generation, connected_host, limits)) if connected_host == host => Ok(
            json!({"running": true,"ready":true,"state":"ready", "host": host, "generation": generation, "socket": home.join("run/service.sock"), "schema_version": 2, "peers": limits.get("peers").filter(|peers| peers.is_array()).cloned().unwrap_or_else(|| json!([]))}),
        ),
        Ok(_) => Ok(
            json!({"running":true,"ready":false,"state":"failed","host":host,"connection_error":connection_failure("hello_receive", "host_mismatch", false)}),
        ),
        Err(failure) => Ok(
            json!({"running": true,"ready":false,"state":if failure.details["retryable"] == true {"connecting"} else {"failed"}, "host": host,"connection_error":failure}),
        ),
    }
}

pub(super) async fn ensure(
    home: &Path,
    host: &str,
    invocation: &Invocation,
) -> Result<Value, ErrorRecord> {
    if invocation.arguments.get("operator") != Some(&Value::Bool(true)) {
        return Err(error(
            "operator_only",
            "service recovery requires --operator",
        ));
    }
    let (own, _) = service::admit_run(home, host, &crate::inspector::NativeProcessInspector)?;
    match connect(home).await {
        Ok((_, generation, connected_host)) => {
            if connected_host != host {
                return Err(connection_failure("hello_receive", "host_mismatch", false));
            }
            return Ok(
                json!({"running":true,"ready":true,"state":"ready","host":host,"generation":generation,"started":false}),
            );
        }
        Err(failure) if failure.details["retryable"] != true => return Err(failure),
        Err(_) => {}
    }
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let recovery_home = home.to_owned();
    let started = tokio::task::spawn_blocking(move || {
        airship_engine::install::recovery::start_registered(
            &recovery_home,
            own.identity.uid,
            &airship_engine::install::manager::NativeServiceManager,
            dry_run,
        )
    })
    .await
    .map_err(|_| error("internal", "service recovery worker failed"))??;
    if dry_run {
        return Ok(
            json!({"running":false,"ready":false,"state":"stopped","host":host,"started":false,"dry_run":true}),
        );
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut delay = Duration::from_millis(100);
    loop {
        match connect_with_timeout(
            home,
            deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .min(Duration::from_secs(5)),
        )
        .await
        {
            Ok((_, generation, connected_host)) if connected_host == host => {
                return Ok(
                    json!({"running":true,"ready":true,"state":"ready","host":host,"generation":generation,"started":started}),
                );
            }
            Ok(_) => return Err(connection_failure("hello_receive", "host_mismatch", false)),
            Err(mut failure) => {
                failure.details["host"] = json!(host);
                failure.details["start_requested"] = json!(started);
                if failure.details["retryable"] != true || tokio::time::Instant::now() >= deadline {
                    return Err(failure);
                }
            }
        }
        tokio::time::sleep(
            delay.min(deadline.saturating_duration_since(tokio::time::Instant::now())),
        )
        .await;
        delay = (delay * 2).min(Duration::from_secs(1));
    }
}

pub async fn request(home: &Path, invocation: Invocation) -> Result<Value, ErrorRecord> {
    let envelope = request_envelope(home, invocation).await?;
    if envelope.ok {
        Ok(envelope.data)
    } else {
        Err(envelope
            .error
            .unwrap_or_else(|| error("internal", "service returned no error")))
    }
}

pub(crate) async fn request_envelope(
    home: &Path,
    invocation: Invocation,
) -> Result<airship_protocol::public::Envelope, ErrorRecord> {
    if invocation.command == CommandId::MoveWait {
        return poll_move(home, invocation).await;
    }
    if let Some(runner) = Runner::calling(&invocation) {
        return outlast_restart(home, invocation, &runner).await;
    }
    let retryable = safe_read(&invocation);
    let mut attempt = 0;
    let mut expected_host = None;
    loop {
        let result = request_envelope_key(
            home,
            invocation.clone(),
            None,
            true,
            expected_host.as_deref(),
        )
        .await;
        if retryable
            && attempt < 2
            && result.as_ref().is_err_and(|failure| {
                failure.code == "service_unavailable" && failure.details["retryable"] == true
            })
        {
            if let Err(failure) = &result
                && let Some(host) = failure.details["host"].as_str()
            {
                expected_host = Some(host.to_owned());
            }
            tokio::time::sleep(Duration::from_millis(150 << attempt)).await;
            attempt += 1;
            continue;
        }
        return result;
    }
}

pub(crate) const RESTART_WAIT: Duration = Duration::from_secs(600);
const RECONNECTED: Duration = Duration::from_secs(60);
const LONGEST_ADVISED_WAIT: Duration = Duration::from_secs(15 * 60);

fn advised_wait(failure: &ErrorRecord) -> Duration {
    failure.details["retry_after_s"]
        .as_u64()
        .map_or(Duration::ZERO, Duration::from_secs)
        .min(LONGEST_ADVISED_WAIT)
}

pub(super) struct Runner {
    pub(super) directory: PathBuf,
    pub(super) launch: String,
}

impl Runner {
    fn calling(invocation: &Invocation) -> Option<Self> {
        let waits = runner_step(invocation)
            || matches!(
                invocation.command,
                CommandId::InternalFinish | CommandId::RepoLs
            );
        Some(Self {
            directory: std::env::var_os("AIRSHIP_UNIT_DIR")
                .filter(|_| waits)?
                .into(),
            launch: std::env::var("AIRSHIP_LAUNCH").ok()?,
        })
    }
}

pub(super) async fn outlast_restart(
    home: &Path,
    mut invocation: Invocation,
    runner: &Runner,
) -> Result<airship_protocol::public::Envelope, ErrorRecord> {
    let mut lost = None;
    let mut pause = Duration::from_millis(150);
    loop {
        let attempt = tokio::time::Instant::now();
        let result = request_envelope_key(home, invocation.clone(), None, true, None).await;
        let failure = match &result {
            Ok(envelope) => envelope.error.as_ref(),
            Err(failure) => Some(failure),
        };
        let Some(failure) = failure else {
            return result;
        };
        let refused = failure.details["retryable"] == true;
        let uncertain = failure.details["retryable"].is_null()
            && matches!(
                failure.code.as_str(),
                "service_unavailable" | "operation_outcome_unknown"
            );
        if !refused && !uncertain || !runner.directory.exists() {
            return result;
        }
        if uncertain {
            invocation.arguments.remove("again");
        }
        if attempt.elapsed() >= RECONNECTED {
            lost = None;
            pause = Duration::from_millis(150);
        }
        if lost.get_or_insert_with(tokio::time::Instant::now).elapsed() >= RESTART_WAIT {
            std::fs::write(runner.directory.join(service::INTERRUPTED), &runner.launch)
                .map_err(|failure| error("internal", failure.to_string()))?;
            return Err(connection_failure("reconnect", service::INTERRUPTED, true));
        }
        tokio::time::sleep(pause.max(advised_wait(failure))).await;
        pause = (pause * 2).min(Duration::from_secs(2));
    }
}

pub(super) fn runner_step(invocation: &Invocation) -> bool {
    matches!(
        invocation.command,
        CommandId::Exec | CommandId::InternalRehydrate
    ) && invocation.options.get("dry_run") != Some(&Value::Bool(true))
}

pub(crate) fn safe_read(invocation: &Invocation) -> bool {
    airship_protocol::catalog::find(invocation.command.wire()).is_some_and(|spec| {
        spec.effect_for(&invocation.arguments) == airship_protocol::catalog::Effect::Read
            && !spec.reads_stdin
    })
}

async fn poll_move(
    home: &Path,
    mut invocation: Invocation,
) -> Result<airship_protocol::public::Envelope, ErrorRecord> {
    let timeout = airship_engine::delivery::wait_duration(invocation.arguments.get("timeout"))
        .map_err(service::storage_error)?;
    let timeout = if timeout.is_zero() {
        Duration::from_secs(120)
    } else {
        timeout
    };
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let wait = remaining
            .min(Duration::from_secs(5))
            .max(Duration::from_millis(1));
        invocation
            .arguments
            .insert("timeout".into(), json!(wait.as_secs_f64().to_string()));
        let response = tokio::time::timeout(
            wait + Duration::from_secs(2),
            Box::pin(request_envelope_key(
                home,
                invocation.clone(),
                None,
                false,
                None,
            )),
        )
        .await;
        match response {
            Ok(Ok(envelope))
                if envelope.error.as_ref().is_none_or(|failure| {
                    !matches!(
                        failure.code.as_str(),
                        "service_unavailable" | "operation_outcome_unknown"
                    )
                }) =>
            {
                if envelope
                    .error
                    .as_ref()
                    .is_none_or(|failure| failure.code != "move_in_progress")
                    || tokio::time::Instant::now() >= deadline
                {
                    return Ok(envelope);
                }
            }
            Ok(Err(failure))
                if !matches!(
                    failure.code.as_str(),
                    "service_unavailable" | "operation_outcome_unknown"
                ) =>
            {
                return Err(failure);
            }
            _ => {
                if tokio::time::Instant::now() >= deadline {
                    let mut failure = unavailable();
                    failure.details = json!({"move_id":invocation.arguments.get("id")});
                    failure.hint = Some(
                        "Reconnect to the host service and repeat move wait for this move ID"
                            .into(),
                    );
                    return Err(failure);
                }
                tokio::time::sleep(
                    Duration::from_millis(100)
                        .min(deadline.saturating_duration_since(tokio::time::Instant::now())),
                )
                .await;
            }
        }
    }
}

pub(super) async fn request_envelope_key(
    home: &Path,
    mut invocation: Invocation,
    saved_key: Option<RequestKey>,
    allow_upgrade: bool,
    expected_host: Option<&str>,
) -> Result<airship_protocol::public::Envelope, ErrorRecord> {
    let prompt_path = prepare_input(&mut invocation)?;
    wire::validate_content(
        &serde_json::to_value(&invocation).map_err(|e| error("internal", e.to_string()))?,
    )?;
    let secret_input = if matches!(
        invocation.command,
        CommandId::ProvidersAdd | CommandId::ProvidersKey
    ) {
        provider_input(&invocation, &mut io::stdin().lock())?
    } else {
        None
    };
    let adoption = invocation.command == CommandId::Adopt;
    let adoption_options = invocation.options.clone();
    let adoption_wait = invocation
        .arguments
        .get("wait")
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .unwrap_or(0)
        .min(14400);
    let adoption_host = invocation
        .arguments
        .get("pane")
        .and_then(Value::as_str)
        .filter(|pane| pane.matches(':').count() >= 2)
        .and_then(|pane| pane.split(':').next())
        .map(String::from);
    let waited_decision = invocation.command == CommandId::DecisionsGet;
    let asked_as = invocation.command == CommandId::Ask
        && invocation
            .arguments
            .get("as_")
            .and_then(Value::as_str)
            .is_some_and(|label| !label.is_empty());
    let move_timeout =
        airship_engine::moves::response_timeout(invocation.command, &invocation.arguments)
            .map_err(service::storage_error)?;
    let runner_step = runner_step(&invocation);
    let response_timeout = if waited_decision {
        airship_engine::delivery::wait_duration(invocation.arguments.get("wait"))
            .map_err(service::storage_error)?
            .max(Duration::from_secs(25))
            + Duration::from_secs(5)
    } else if let Some(timeout) = move_timeout {
        timeout
    } else if invocation.command == CommandId::HostDeploy {
        Duration::from_secs(900)
    } else {
        Duration::from_secs(30)
    };
    let (mut stream, generation, origin) = connect(home).await?;
    if expected_host.is_some_and(|expected| expected != origin) {
        return Err(connection_failure("hello_receive", "host_mismatch", false));
    }
    let destination = invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .or_else(|| {
            invocation
                .arguments
                .get("target")
                .and_then(Value::as_str)
                .and_then(|target| target.split_once(':').map(|(host, _)| host))
        })
        .filter(|host| *host != origin && *host != "all")
        .map(str::to_owned);
    let inspect = |operation: Option<&airship_protocol::ipc::OperationId>| {
        let command = operation.map_or_else(
            || "airship operation ls".to_owned(),
            |id| format!("airship operation show {}", id.as_str()),
        );
        destination
            .as_ref()
            .map_or(command.clone(), |host| format!("{command} --host {host}"))
    };
    let key = match saved_key {
        Some(key) => key,
        None => RequestKey::generate(service::now()).map_err(service::storage_error)?,
    };
    let upgrade_invocation = invocation.clone();
    let read_only = safe_read(&invocation);
    wire::send(
        &mut stream,
        Message::Request {
            id: key.random.clone(),
            generation,
            request_key: Some(airship_protocol::ipc::RequestKey {
                random: key.random.clone(),
                issued_at: key.issued_at,
            }),
            timeout_ms: 30000,
            invocation,
            secret_input,
        },
    )
    .await
    .map_err(|failure| {
        if read_only {
            let mut failure = connection_io("request_send", failure);
            failure.details["host"] = json!(origin);
            return failure;
        }
        let mut failure = error("operation_outcome_unknown", "request connection ended before delivery could be confirmed");
        failure.details = json!({"request_key":{"random":key.random,"issued_at":key.issued_at},"operation_id":null,"inspect":inspect(None),"stage":"request_send"});
        failure
    })?;
    let mut accepted = None;
    loop {
        let message = if runner_step {
            Ok(wire::receive_waiting(&mut stream).await)
        } else {
            tokio::time::timeout(response_timeout, async {
                if move_timeout.is_some() {
                    wire::receive_waiting(&mut stream).await
                } else {
                    wire::receive(&mut stream).await
                }
            })
            .await
        };
        match message {
            Ok(Ok(Message::Accepted {
                id, operation_id, ..
            })) if id == key.random => {
                if adoption {
                    return poll_adoption(
                        home,
                        &operation_id,
                        adoption_options.clone(),
                        adoption_host.clone(),
                        adoption_wait,
                    )
                    .await;
                }
                eprintln!("operation: {}", operation_id.as_str());
                accepted = Some(operation_id);
            }
            Ok(Ok(Message::Reply {
                id, mut envelope, ..
            })) if id == key.random => {
                if allow_upgrade && upgrade_invocation.command == CommandId::HostDeploy {
                    complete_local_upgrade(home, &mut envelope, &upgrade_invocation, key.clone())
                        .await?;
                }
                if let Some(failure) = &mut envelope.error
                    && (accepted.is_some() || failure.code == "operation_outcome_unknown")
                {
                    if !failure.details.is_object() {
                        failure.details = json!({});
                    }
                    failure.details["request_key"] =
                        json!({"random":key.random,"issued_at":key.issued_at});
                    failure.details["operation_id"] =
                        json!(accepted.as_ref().map(|id| id.as_str()));
                    if failure.details.get("inspect").is_none() {
                        failure.details["inspect"] = json!(inspect(accepted.as_ref()));
                    }
                }
                if let Some(path) = &prompt_path
                    && let Some(failure) = &mut envelope.error
                    && failure.code == "content_too_large"
                {
                    failure.message = format!("prompt file {path}: {}", failure.message);
                }
                if asked_as && envelope.ok && envelope.data["decision"]["asker"]["kind"] == "unit" {
                    envelope.warnings.push(airship_protocol::public::Warning {
                        code: "as_ignored".into(),
                        message: "The inbox unit retains its own decision attribution".into(),
                        hint: None,
                    });
                }
                return Ok(envelope);
            }
            response => {
                if read_only && accepted.is_none() {
                    let mut failure = match response {
                        Err(_) => connection_failure("response", "timeout", true),
                        Ok(Err(failure)) => connection_io("response", failure),
                        _ => connection_failure("response", "invalid_reply", false),
                    };
                    failure.details["host"] = json!(origin);
                    return Err(failure);
                }
                let mut failure = error(
                    "operation_outcome_unknown",
                    "connection ended before a result was received",
                );
                failure.details = json!({"request_key": {"random": key.random, "issued_at": key.issued_at}, "operation_id": accepted.as_ref().map(|id| id.as_str()), "inspect": inspect(accepted.as_ref()),"stage":"response"});
                return Err(failure);
            }
        }
    }
}

async fn poll_adoption(
    home: &Path,
    operation: &airship_protocol::ipc::OperationId,
    mut options: serde_json::Map<String, Value>,
    host: Option<String>,
    wait: u64,
) -> Result<airship_protocol::public::Envelope, ErrorRecord> {
    if let Some(host) = host {
        options.insert("host".into(), json!(host));
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait.saturating_add(300));
    loop {
        let invocation = Invocation {
            command: CommandId::OperationShow,
            arguments: json!({"operation_id":operation.as_str()})
                .as_object()
                .cloned()
                .ok_or_else(|| error("internal", "operation lookup unavailable"))?,
            options: options.clone(),
        };
        let envelope = Box::pin(request_envelope(home, invocation)).await?;
        if !envelope.ok {
            return Err(envelope
                .error
                .unwrap_or_else(|| error("internal", "operation lookup failed")));
        }
        let saved = &envelope.data["operation"];
        if saved["phase"] == "succeeded" {
            let mut data = saved["result"].clone();
            let codes = data
                .as_object_mut()
                .and_then(|object| object.remove("_warnings"))
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default();
            let mut result =
                airship_protocol::public::Envelope::success("adopt", &envelope.host, data);
            for code in codes
                .into_iter()
                .filter_map(|code| code.as_str().map(String::from))
            {
                result.warnings.push(airship_protocol::public::Warning {code,message:"The source pane may be controlled by a restart wrapper".into(),hint:Some("Disable its previous supervisor restart before adoption and verify there is exactly one live conversation".into())});
            }
            return Ok(result);
        }
        if saved["phase"] == "failed" {
            let mut failure = serde_json::from_value::<ErrorRecord>(saved["error"].clone())
                .unwrap_or_else(|_| {
                    error(
                        "operation_outcome_unknown",
                        "adoption failed; inspect its operation before retrying",
                    )
                });
            failure.details = json!({"operation_id":operation.as_str(),"inspect":format!("airship operation show {}",operation.as_str())});
            return Err(failure);
        }
        if std::env::args().any(|arg| arg == "--json") {
            let line = EventLine {
                schema: airship_protocol::SCHEMA.into(),
                command: "adopt".into(),
                host: envelope.host.clone(),
                event: json!({"ts":service::now(),"type":"phase","phase":"waiting","host":envelope.host,"operation_id":operation.as_str()}),
            };
            let mut output = io::stdout().lock();
            serde_json::to_writer(&mut output, &line)
                .map_err(|e| error("internal", e.to_string()))?;
            output
                .write_all(b"\n")
                .and_then(|_| output.flush())
                .map_err(|e| error("internal", e.to_string()))?;
        }
        if tokio::time::Instant::now() >= deadline {
            let mut failure = error(
                "operation_outcome_unknown",
                "adoption is still running; inspect its operation",
            );
            failure.details = json!({"operation_id":operation.as_str()});
            return Err(failure);
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}
