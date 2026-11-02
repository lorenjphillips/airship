#[cfg(test)]
#[path = "client_reliability_tests.rs"]
mod reliability_tests;
#[path = "service/delivery/follow.rs"]
mod transcript_follow;
use crate::{
    async_util::{
        Either::{Left, Right},
        race,
    },
    service::{self, error},
    wire,
};
use airship_engine::operations::RequestKey;
use airship_protocol::{
    CommandId,
    ipc::{Invocation, Message},
    public::{ErrorRecord, EventLine},
};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};
use tokio::net::UnixStream;

pub fn runtime() -> Result<tokio::runtime::Runtime, ErrorRecord> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .enable_all()
        .build()
        .map_err(|e| error("internal", e.to_string()))
}

fn unavailable() -> ErrorRecord {
    connection_failure("transport", "disconnected", true)
}

fn connection_failure(stage: &str, reason: &str, retryable: bool) -> ErrorRecord {
    let mut failure = error(
        "service_unavailable",
        format!("host service {stage} failed ({reason})"),
    );
    failure.details = json!({"stage":stage,"reason":reason,"retryable":retryable});
    failure.hint = Some("Reconnect with airship service ensure --operator; inspect persistent failures with airship doctor --json".into());
    failure
}

fn connection_io(stage: &str, failure: io::Error) -> ErrorRecord {
    let (reason, retryable) = match failure.kind() {
        io::ErrorKind::NotFound => ("socket_missing", true),
        io::ErrorKind::ConnectionRefused => ("connection_refused", true),
        io::ErrorKind::PermissionDenied => ("permission_denied", false),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ("timeout", true),
        io::ErrorKind::UnexpectedEof
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::BrokenPipe => ("disconnected", true),
        _ => ("invalid_transport", false),
    };
    connection_failure(stage, reason, retryable)
}

pub(crate) async fn connect(home: &Path) -> Result<(UnixStream, String, String), ErrorRecord> {
    connect_with_timeout(home, Duration::from_secs(5)).await
}

async fn connect_with_timeout(
    home: &Path,
    timeout: Duration,
) -> Result<(UnixStream, String, String), ErrorRecord> {
    let mut stream =
        tokio::time::timeout(timeout, UnixStream::connect(home.join("run/service.sock")))
            .await
            .map_err(|_| connection_failure("connect", "timeout", true))?
            .map_err(|failure| connection_io("connect", failure))?;
    let peer = airship_engine::identity::PeerCredentials::from_stream(&stream)
        .map_err(|failure| connection_io("peer", failure))?;
    if peer.uid != nix::unistd::Uid::effective().as_raw() || peer.pid.is_none() {
        return Err(connection_failure("peer", "owner_mismatch", false));
    }
    tokio::time::timeout(
        timeout,
        wire::send(
            &mut stream,
            Message::Hello {
                supported_minor: vec![0],
                host_id: String::new(),
                generation: String::new(),
                capabilities: Vec::new(),
                limits: json!({}),
            },
        ),
    )
    .await
    .map_err(|_| connection_failure("hello_send", "timeout", true))?
    .map_err(|failure| connection_io("hello_send", failure))?;
    let hello = tokio::time::timeout(timeout, wire::receive(&mut stream))
        .await
        .map_err(|_| connection_failure("hello_receive", "timeout", true))?
        .map_err(|failure| connection_io("hello_receive", failure))?;
    match hello {
        Message::Hello {
            generation,
            host_id,
            supported_minor,
            ..
        } if !generation.is_empty()
            && airship_engine::config::valid_id(&host_id)
            && supported_minor.contains(&0) =>
        {
            Ok((stream, generation, host_id))
        }
        Message::Reply { envelope, .. } if !envelope.ok => {
            let mut failure = envelope
                .error
                .ok_or_else(|| connection_failure("hello_receive", "invalid_reply", false))?;
            if failure.code == "service_unavailable" && failure.details["retryable"] == true {
                return Err(failure);
            }
            failure.details =
                json!({"stage":"authentication","reason":failure.code,"retryable":false});
            failure.hint = Some("Run airship doctor --json from the local signed-in session to inspect service access".into());
            Err(failure)
        }
        _ => Err(connection_failure("hello_receive", "invalid_reply", false)),
    }
}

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
    match connect(home).await {
        Ok((_, generation, connected_host)) if connected_host == host => Ok(
            json!({"running": true,"ready":true,"state":"ready", "host": host, "generation": generation, "socket": home.join("run/service.sock"), "schema_version": 2}),
        ),
        Ok(_) => Ok(
            json!({"running":true,"ready":false,"state":"failed","host":host,"connection_error":connection_failure("hello_receive", "host_mismatch", false)}),
        ),
        Err(failure) => Ok(
            json!({"running": true,"ready":false,"state":if failure.details["retryable"] == true {"connecting"} else {"failed"}, "host": host,"connection_error":failure}),
        ),
    }
}

async fn ensure(home: &Path, host: &str, invocation: &Invocation) -> Result<Value, ErrorRecord> {
    if invocation.arguments.get("operator") != Some(&Value::Bool(true)) {
        return Err(error(
            "operator_only",
            "service recovery requires --operator",
        ));
    }
    let (own, _) = service::admit_run(
        home,
        host,
        &airship_engine::host::process::NativeProcessInspector,
    )?;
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

fn safe_read(invocation: &Invocation) -> bool {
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

async fn request_envelope_key(
    home: &Path,
    mut invocation: Invocation,
    saved_key: Option<RequestKey>,
    allow_upgrade: bool,
    expected_host: Option<&str>,
) -> Result<airship_protocol::public::Envelope, ErrorRecord> {
    prepare_input(&mut invocation)?;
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
        let message = tokio::time::timeout(response_timeout, async {
            if move_timeout.is_some() {
                wire::receive_waiting(&mut stream).await
            } else {
                wire::receive(&mut stream).await
            }
        })
        .await;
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

fn write_event_line(output: &mut impl Write, line: &EventLine) -> io::Result<()> {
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

#[derive(Default)]
struct ResyncBudget(u8);

impl ResyncBudget {
    fn retry(&mut self) -> Result<(), ErrorRecord> {
        self.0 += 1;
        if self.0 >= 3 {
            let mut failure = error(
                "store_busy",
                "status snapshot bounds exceeded after three attempts",
            );
            failure.hint = Some("airship status --brief".into());
            return Err(failure);
        }
        Ok(())
    }

    fn completed(&mut self) {
        self.0 = 0;
    }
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

pub(crate) fn complete_status_snapshot(
    host: &str,
    snapshot: &mut Value,
) -> Result<Value, ErrorRecord> {
    if snapshot["id"] != host || !snapshot["units"].is_array() {
        return Err(error(
            "internal",
            "status snapshot host or units are missing",
        ));
    }
    service::bound_status(snapshot)?;
    Ok(std::mem::take(snapshot))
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

pub fn execute(
    home: &Path,
    config: &airship_engine::config::Config,
    invocation: Invocation,
) -> airship_protocol::public::Envelope {
    let command = invocation.command;
    if command == CommandId::MobileServe
        && invocation.options.get("dry_run") != Some(&Value::Bool(true))
    {
        let result = runtime().and_then(|runtime| {
            runtime.block_on(async {
                let plan = request(home, invocation).await?;
                crate::mobile::serve(home, &config.host, plan).await
            })
        });
        return match result {
            Ok(data) => {
                airship_protocol::public::Envelope::success(command.wire(), &config.host, data)
            }
            Err(failure) => {
                airship_protocol::public::Envelope::failure(command.wire(), &config.host, failure)
            }
        };
    }
    if command == CommandId::Tour && invocation.options.get("dry_run") != Some(&Value::Bool(true)) {
        let result = runtime().and_then(|runtime| {
            runtime.block_on(async {
                request(home, invocation.clone()).await?;
                service::server_cmds::live_tour(home, &config.host, &invocation).await
            })
        });
        return match result {
            Ok(data) => {
                airship_protocol::public::Envelope::success(command.wire(), &config.host, data)
            }
            Err(failure) => {
                let retained = failure.details.get("data").cloned();
                let mut envelope = airship_protocol::public::Envelope::failure(
                    command.wire(),
                    &config.host,
                    failure,
                );
                if let Some(data) = retained {
                    envelope.data = data;
                }
                envelope
            }
        };
    }
    if command == CommandId::Transcript
        && invocation.arguments.get("follow") == Some(&Value::Bool(true))
    {
        return match runtime()
            .and_then(|runtime| runtime.block_on(transcript_follow::run(home, invocation)))
        {
            Ok(data) => {
                airship_protocol::public::Envelope::success(command.wire(), &config.host, data)
            }
            Err(failure) => {
                airship_protocol::public::Envelope::failure(command.wire(), &config.host, failure)
            }
        };
    }
    let envelope = if matches!(
        command,
        CommandId::Init
            | CommandId::Uninstall
            | CommandId::ServiceRun
            | CommandId::ServiceStatus
            | CommandId::ServiceEnsure
            | CommandId::Upload
            | CommandId::InternalUpload
    ) || command == CommandId::Status
        && invocation.arguments.get("watch") == Some(&Value::Bool(true))
    {
        return match run(home, config, invocation) {
            Ok(data) => {
                airship_protocol::public::Envelope::success(command.wire(), &config.host, data)
            }
            Err(error) => {
                airship_protocol::public::Envelope::failure(command.wire(), &config.host, error)
            }
        };
    } else {
        runtime().and_then(|runtime| runtime.block_on(request_envelope(home, invocation)))
    };
    envelope.unwrap_or_else(|failure| {
        airship_protocol::public::Envelope::failure(command.wire(), &config.host, failure)
    })
}

pub fn run(
    home: &Path,
    config: &airship_engine::config::Config,
    invocation: Invocation,
) -> Result<Value, ErrorRecord> {
    if invocation.command == CommandId::Init {
        if let Some(payload) = service::host_cmds::bootstrap_input(home, &invocation)? {
            return service::install::bootstrap_enrolled(home, &invocation, payload);
        }
        let runtime = runtime()?;
        if runtime.block_on(connect(home)).is_ok() {
            return runtime.block_on(request(home, invocation));
        }
        return service::install::bootstrap(home, &invocation);
    }
    if invocation.command == CommandId::Uninstall {
        let runtime = runtime()?;
        if runtime.block_on(connect(home)).is_ok() {
            let data = runtime.block_on(request(home, invocation.clone()))?;
            if data["maintenance"] == true {
                return runtime.block_on(finish_uninstall_request(home, invocation));
            }
            return Ok(data);
        }
        return service::install::offline_uninstall(home, &invocation);
    }
    let runtime = runtime()?;
    match invocation.command {
        CommandId::Upload => service::session_cmds::controller_upload(home, config, &invocation),
        CommandId::InternalUpload => {
            let mut file = service::session_cmds::upload::spool()
                .map_err(|e| error("invalid_value", e.to_string()))?;
            let copied = io::copy(
                &mut io::stdin()
                    .lock()
                    .take(airship_protocol::ipc::bulk::BINARY_LIMIT + 1),
                &mut file,
            )
            .map_err(|e| error("invalid_value", e.to_string()))?;
            if copied > airship_protocol::ipc::bulk::BINARY_LIMIT {
                let mut failure = error("upload_too_large", "upload tar exceeds 512 MiB");
                failure.details =
                    json!({"bytes":copied,"limit":airship_protocol::ipc::bulk::BINARY_LIMIT});
                return Err(failure);
            }
            let content = service::session_cmds::upload::content(&mut file)?;
            runtime.block_on(upload(
                home,
                &config.host,
                content,
                &mut file,
                invocation.options.get("dry_run") == Some(&Value::Bool(true)),
            ))
        }
        CommandId::ServiceRun => runtime.block_on(service::run(
            home,
            config,
            invocation.options.get("dry_run") == Some(&Value::Bool(true)),
        )),
        CommandId::ServiceStatus => runtime.block_on(status(home, &config.host)),
        CommandId::ServiceEnsure => runtime.block_on(ensure(home, &config.host, &invocation)),
        CommandId::Status if invocation.arguments.get("watch") == Some(&Value::Bool(true)) => {
            let interval = invocation
                .arguments
                .get("interval")
                .and_then(Value::as_str)
                .and_then(|text| text.parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value >= 2.0)
                .unwrap_or(5.0);
            runtime.block_on(watch(home, &invocation, Duration::from_secs_f64(interval)))?;
            Ok(Value::Null)
        }
        _ => runtime.block_on(request(home, invocation)),
    }
}

#[cfg(test)]
mod tests {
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
                let Message::Request { id, invocation, .. } = wire::receive(&mut stream).await?
                else {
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
                let wait =
                    airship_engine::delivery::wait_duration(invocation.arguments.get("timeout"))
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
                    airship_protocol::public::Envelope::failure(
                        "move wait",
                        "host-fixture",
                        failure,
                    )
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
                    arguments: serde_json::from_value(
                        json!({"id":"mv-fixture","timeout":timeout}),
                    )?,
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
    fn move_wait_receives_terminal_result_after_thirty_seconds()
    -> Result<(), Box<dyn std::error::Error>> {
        let envelope = move_wait_case(Duration::from_secs(31), false, json!("45"))?;
        assert!(envelope.ok);
        assert_eq!(envelope.data["outcome"], "moved");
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
}

fn prepare_input(invocation: &mut Invocation) -> Result<(), ErrorRecord> {
    if invocation.command == CommandId::LaneRun {
        let cwd = std::env::current_dir()
            .map_err(|failure| error("invalid_value", failure.to_string()))?;
        invocation.options.insert("caller_cwd".into(), json!(cwd));
        if let Some(value) = invocation.arguments.get_mut("cwd")
            && let Some(path) = value.as_str()
        {
            let path = Path::new(path);
            if !path.is_absolute() {
                *value = json!(cwd.join(path));
            }
        }
    }

    if invocation.command == CommandId::Send {
        let path = invocation
            .arguments
            .get("file")
            .and_then(Value::as_str)
            .map(String::from);
        let stdin = invocation.arguments.get("stdin") == Some(&Value::Bool(true))
            || path.as_deref() == Some("-");
        if stdin || path.is_some() {
            let mut text = String::new();
            if stdin {
                io::stdin()
                    .lock()
                    .take(16 * 1024 * 1024 + 1)
                    .read_to_string(&mut text)
            } else {
                std::fs::File::open(path.as_deref().unwrap_or_default())
                    .and_then(|file| file.take(16 * 1024 * 1024 + 1).read_to_string(&mut text))
            }
            .map_err(|_| error("invalid_value", "message input unavailable"))?;
            if text.len() > 16 * 1024 * 1024 {
                let mut failure = error("content_too_large", "message input exceeds 16 MiB");
                failure.details = json!({"limit":airship_protocol::ipc::bulk::TEXT_LIMIT});
                return Err(failure);
            }
            invocation.arguments.remove("file");
            invocation.arguments.remove("stdin");
            invocation.arguments.insert("text".into(), json!(text));
        }
        let cwd = std::env::current_dir()
            .map_err(|failure| error("invalid_value", failure.to_string()))?;
        if let Some(paths) = invocation
            .arguments
            .get_mut("attach")
            .and_then(Value::as_array_mut)
        {
            for path in paths {
                if let Some(value) = path.as_str() {
                    let value = Path::new(value);
                    *path = json!(if value.is_absolute() {
                        value.to_owned()
                    } else {
                        cwd.join(value)
                    });
                }
            }
        }
        if let Some(ranges) = invocation
            .arguments
            .get_mut("attach_range")
            .and_then(Value::as_array_mut)
        {
            for range in ranges {
                if let Some(value) = range.as_str() {
                    let parts: Vec<_> = value.rsplitn(3, ':').collect();
                    if parts.len() == 3 {
                        let path = Path::new(parts[2]);
                        *range = json!(format!(
                            "{}:{}:{}",
                            if path.is_absolute() {
                                path.to_owned()
                            } else {
                                cwd.join(path)
                            }
                            .display(),
                            parts[1],
                            parts[0]
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn provider_input(
    invocation: &Invocation,
    input: &mut impl Read,
) -> Result<Option<airship_protocol::ipc::SecretInput>, ErrorRecord> {
    if !matches!(
        invocation.command,
        CommandId::ProvidersAdd | CommandId::ProvidersKey
    ) || invocation.arguments.get("stdin") != Some(&Value::Bool(true))
        || invocation.options.get("dry_run") == Some(&Value::Bool(true))
    {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    input
        .take(airship_protocol::ipc::MAX_SECRET_INPUT as u64 + 3)
        .read_to_end(&mut bytes)
        .map_err(|_| error("provider_secret_unavailable", "cannot read provider key"))?;
    if bytes.ends_with(b"\n") {
        bytes.pop();
        if bytes.ends_with(b"\r") {
            bytes.pop();
        }
    }
    let value = String::from_utf8(bytes)
        .map_err(|_| error("invalid_value", "invalid provider key input"))?;
    airship_protocol::ipc::SecretInput::new(value)
        .map(Some)
        .map_err(|_| {
            error(
                "invalid_value",
                "provider key must be one nonempty line of at most 8192 bytes",
            )
        })
}

#[cfg(test)]
mod provider_input_tests {
    use super::*;

    #[test]
    fn keys_only_read_stdin_for_explicit_provider_writes() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut invocation = Invocation {
            command: CommandId::ProvidersKey,
            arguments: serde_json::from_value(json!({"id":"example","stdin":true}))?,
            options: Default::default(),
        };
        let mut input: &[u8] = b"synthetic-key\r\n";
        let secret = provider_input(&invocation, &mut input)
            .map_err(|error| error.message)?
            .ok_or("missing input")?;
        assert_eq!(secret.expose(), "synthetic-key");
        assert!(!serde_json::to_string(&invocation)?.contains("synthetic-key"));
        invocation.options.insert("dry_run".into(), json!(true));
        let mut input: &[u8] = b"untouched";
        assert!(
            provider_input(&invocation, &mut input)
                .map_err(|error| error.message)?
                .is_none()
        );
        assert_eq!(input, b"untouched");
        invocation.options.clear();
        let mut input =
            std::io::Cursor::new(vec![b'x'; airship_protocol::ipc::MAX_SECRET_INPUT + 3]);
        assert!(provider_input(&invocation, &mut input).is_err());
        invocation.command = CommandId::ModelsLs;
        let mut input: &[u8] = b"untouched";
        assert!(
            provider_input(&invocation, &mut input)
                .map_err(|error| error.message)?
                .is_none()
        );
        assert_eq!(input, b"untouched");
        Ok(())
    }
}

pub fn provider_exec(args: &[String]) -> Option<std::process::ExitCode> {
    if args.first().map(String::as_str) != Some("_provider-exec") {
        return None;
    }
    let result = (|| {
        let spec = airship_protocol::catalog::COMMANDS
            .iter()
            .find(|spec| spec.id == CommandId::InternalProviderExec)
            .ok_or_else(|| error("internal", "provider executor catalog is unavailable"))?;
        let matches = crate::cli::command_parser(spec)
            .try_get_matches_from(&args[1..])
            .map_err(|_| error("bad_args", "invalid provider execution arguments"))?;
        let invocation = crate::cli::validate_invocation(&crate::cli::invocation(spec, &matches))?;
        let step = invocation.arguments.get("key").is_some();
        let home = std::env::var_os("AIRSHIP_HOME")
            .map(std::path::PathBuf::from)
            .ok_or_else(|| {
                error(
                    "not_managed",
                    "provider executor requires the saved launch home",
                )
            })?;
        let runtime = runtime()?;
        let (argv, secret) = runtime.block_on(async {
            let (mut stream, generation, _) = connect(&home).await?;
            let key = RequestKey::generate(service::now()).map_err(service::storage_error)?;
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
                    invocation: invocation.clone(),
                    secret_input: None,
                },
            )
            .await
            .map_err(|_| unavailable())?;
            match tokio::time::timeout(Duration::from_secs(30), wire::receive(&mut stream))
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?
            {
                Message::ProviderExecution {
                    id,
                    argv,
                    secret_input,
                } if id == key.random => Ok((argv, secret_input)),
                Message::Reply { envelope, .. } => Err(envelope.error.unwrap_or_else(|| {
                    error(
                        "provider_unavailable",
                        "provider execution permit is unavailable",
                    )
                })),
                _ => Err(error(
                    "provider_unavailable",
                    "provider execution permit is unavailable",
                )),
            }
        })?;
        let expected = invocation
            .arguments
            .get("argv")
            .and_then(Value::as_array)
            .ok_or_else(|| error("bad_args", "missing saved runtime argv"))?
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        if argv.is_empty() || !argv.iter().map(String::as_str).eq(expected) {
            return Err(error(
                "provider_unavailable",
                "provider runtime argv changed",
            ));
        }
        let mut command = std::process::Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .env("AIRSHIP_PROVIDER_KEY", secret.expose());
        for name in [
            "AIRSHIP_CALLER",
            "AIRSHIP_FORWARDED",
            "AIRSHIP_ORIGIN_HOST",
            "AIRSHIP_DELEGATED",
        ] {
            command.env_remove(name);
        }
        if !step {
            use std::os::unix::process::CommandExt;
            let _ = command.exec();
            return Err(error(
                "provider_unavailable",
                "provider runtime execution failed",
            ));
        }
        command
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|_| error("provider_unavailable", "provider runtime execution failed"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| error("internal", "provider output pipe is unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| error("internal", "provider error pipe is unavailable"))?;
        let status = std::thread::scope(|scope| {
            let out = scope.spawn(|| {
                airship_engine::runtimes::providers::redact_output(
                    &secret,
                    stdout,
                    io::stdout().lock(),
                )
            });
            let err = scope.spawn(|| {
                airship_engine::runtimes::providers::redact_output(
                    &secret,
                    stderr,
                    io::stderr().lock(),
                )
            });
            let status = child
                .wait()
                .map_err(|_| error("provider_unavailable", "provider runtime execution failed"))?;
            for worker in [out, err] {
                worker
                    .join()
                    .map_err(|_| error("provider_unavailable", "provider output handling failed"))?
                    .map_err(|_| {
                        error("provider_unavailable", "provider output handling failed")
                    })?;
            }
            Ok::<_, ErrorRecord>(status)
        })?;
        use std::os::unix::process::ExitStatusExt;
        Ok(status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or_else(|| {
                status
                    .signal()
                    .and_then(|signal| u8::try_from(128 + signal).ok())
                    .unwrap_or(1)
            }))
    })();
    Some(match result {
        Ok(code) => std::process::ExitCode::from(code),
        Err(failure) => {
            eprintln!("provider execution failed [{}]", failure.code);
            std::process::ExitCode::from(
                airship_protocol::public::Envelope::failure("_provider-exec", "local", failure)
                    .exit_code(),
            )
        }
    })
}

async fn finish_uninstall_request(
    home: &Path,
    invocation: Invocation,
) -> Result<Value, ErrorRecord> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        match request(home, invocation.clone()).await {
            Ok(data) if data["completed"] == true => return Ok(data),
            Ok(_) => {}
            Err(failure)
                if ["service_unavailable", "busy", "store_busy"]
                    .contains(&failure.code.as_str()) => {}
            Err(failure) => return Err(failure),
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(error(
                "service_unavailable",
                "uninstall handoff pending; retry uninstall",
            ));
        }
    }
}

pub(crate) async fn upload(
    home: &Path,
    destination: &str,
    content: airship_protocol::ipc::bulk::Content,
    file: &mut std::fs::File,
    dry_run: bool,
) -> Result<Value, ErrorRecord> {
    let (mut stream, generation, _) = connect(home).await?;
    let key = RequestKey::generate(service::now()).map_err(service::storage_error)?;
    let id = key.random.clone();
    wire::send(
        &mut stream,
        Message::UploadRequest {
            id: id.clone(),
            generation,
            request_key: airship_protocol::ipc::RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            destination: destination.into(),
            content: content.clone(),
            dry_run,
        },
    )
    .await
    .map_err(|_| unavailable())?;
    let ready = wire::receive(&mut stream)
        .await
        .map_err(|_| unavailable())?;
    match ready {
        Message::UploadReady { id: received } if received == id => {}
        Message::Reply { envelope, .. } => {
            return Err(envelope
                .error
                .unwrap_or_else(|| error("internal", "upload refused without an error")));
        }
        _ => {
            return Err(error(
                "delegation_invalid",
                "invalid upload readiness reply",
            ));
        }
    }
    wire::send_binary(&mut stream, &content, file)
        .await
        .map_err(|e| error("unreachable", e.to_string()))?;
    let mut operation = None;
    loop {
        match wire::receive(&mut stream).await {
            Ok(Message::Accepted {
                id: received,
                operation_id,
                ..
            }) if received == id => {
                eprintln!("operation: {}", operation_id.as_str());
                operation = Some(operation_id);
            }
            Ok(Message::Reply {
                id: received,
                envelope,
                ..
            }) if received == id => {
                if envelope.ok {
                    return Ok(envelope.data);
                }
                return Err(envelope
                    .error
                    .unwrap_or_else(|| error("internal", "upload failed without an error")));
            }
            _ => {
                let mut failure = error(
                    "operation_outcome_unknown",
                    "upload connection ended before the result",
                );
                failure.details = json!({"request_key":{"random":id,"issued_at":key.issued_at},"operation_id":operation.as_ref().map(|id|id.as_str()),"inspect":operation.as_ref().map(|id|format!("airship operation show {} --host {destination}",id.as_str()))});
                return Err(failure);
            }
        }
    }
}

pub fn host_upgrade_owner(args: &[String]) -> Option<std::process::ExitCode> {
    if args.first().is_none_or(|arg| arg != "_host-upgrade-owner") {
        return None;
    }
    let result = (|| -> Result<Value, ErrorRecord> {
        if !(args.len() == 1 || args.len() == 2 && args[1] == "--rollback")
            || std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1")
        {
            return Err(error(
                "invalid_value",
                "native upgrade requires an injected fixture runner in tests",
            ));
        }
        let mut input = Vec::new();
        io::stdin()
            .lock()
            .take(64 * 1024 + 1)
            .read_to_end(&mut input)
            .map_err(|_| error("invalid_value", "upgrade permit unavailable"))?;
        if input.len() > 64 * 1024 {
            return Err(error("invalid_value", "upgrade permit exceeds bounds"));
        }
        let permit: airship_engine::host::deploy::upgrade::Permit = serde_json::from_slice(&input)
            .map_err(|_| error("invalid_value", "invalid upgrade permit"))?;
        if permit.plan.home != airship_engine::config::home() {
            return Err(error(
                "invalid_value",
                "upgrade home does not match its permit",
            ));
        }
        airship_engine::host::deploy::upgrade::execute(
            &permit,
            args.len() == 2,
            &airship_engine::install::manager::NativeServiceManager,
            &airship_engine::host::deploy::upgrade::NativeProbe,
        )
    })();
    Some(match result {
        Ok(data) => {
            use std::io::Write;
            std::process::ExitCode::from(u8::from(writeln!(io::stdout().lock(), "{data}").is_err()))
        }
        Err(failure) => {
            eprintln!("native upgrade failed [{}]", failure.code);
            std::process::ExitCode::FAILURE
        }
    })
}

async fn complete_local_upgrade(
    home: &Path,
    envelope: &mut airship_protocol::public::Envelope,
    invocation: &Invocation,
    key: RequestKey,
) -> Result<(), ErrorRecord> {
    use airship_engine::host::deploy::upgrade;
    let local = envelope.data["hosts"]
        .as_object()
        .and_then(|hosts| {
            hosts
                .iter()
                .find(|(_, row)| row["local_upgrade"].is_object())
        })
        .map(|(id, row)| (id.clone(), row["local_upgrade"].clone()));
    let Some((id, permit)) = local else {
        return Ok(());
    };
    let permit: upgrade::Permit = serde_json::from_value(permit)
        .map_err(|_| error("invalid_value", "invalid local upgrade permit"))?;
    if permit.plan.host != id {
        return Err(error(
            "delegation_invalid",
            "controller upgrade permit target mismatch",
        ));
    }
    let local_host = airship_engine::config::Config::load(home)?.host;
    let execution = if id == local_host {
        if permit.plan.home != home {
            return Err(error(
                "delegation_invalid",
                "local upgrade permit home mismatch",
            ));
        }
        tokio::task::spawn_blocking(move || {
            upgrade::execute(
                &permit,
                false,
                &airship_engine::install::manager::NativeServiceManager,
                &upgrade::NativeProbe,
            )
        })
        .await
    } else {
        let document = airship_engine::config::document::Document::load(home)?;
        let alias = document.raw["hosts"][&id]["ssh"]
            .as_str()
            .ok_or_else(|| error("host_not_found", "controller upgrade SSH route is missing"))?;
        let route = service::host_cmds::deployment_route(home, alias)?;
        tokio::task::spawn_blocking(move || {
            upgrade::invoke(
                &airship_engine::host::deploy::NativeRunner,
                &route,
                &permit,
                false,
            )
        })
        .await
    }
    .map_err(|_| {
        error(
            "operation_outcome_unknown",
            "controller upgrade helper failed",
        )
    })?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    loop {
        if connect(home).await.is_ok() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(error(
                "operation_outcome_unknown",
                "controller upgrade restart could not be verified",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut continuation = invocation.clone();
    continuation.arguments.insert("id".into(), json!(id));
    let mut finalized = Box::pin(request_envelope_key(
        home,
        continuation.clone(),
        Some(key.clone()),
        false,
        None,
    ))
    .await?;
    while !finalized.ok
        && finalized.error.as_ref().is_some_and(|failure| {
            ["unreachable", "service_unavailable", "partial"].contains(&failure.code.as_str())
        })
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(200)).await;
        finalized = Box::pin(request_envelope_key(
            home,
            continuation.clone(),
            Some(key.clone()),
            false,
            None,
        ))
        .await?;
    }
    let confirmed = finalized.ok && finalized.data["hosts"][&id]["ok"] == true;
    if finalized.ok {
        envelope.data["hosts"][&id] = finalized.data["hosts"][&id].clone();
    } else {
        envelope.data["hosts"][&id] = json!({"ok":false,"error":finalized.error});
        if execution.is_ok() {
            return Err(error(
                "operation_outcome_unknown",
                "controller upgrade completion is pending",
            ));
        }
    }
    if let Some(failure) = envelope.error.as_mut() {
        failure.details["data"] = envelope.data.clone();
    }
    if let Err(mut failure) = execution
        && !confirmed
    {
        if !failure.details.is_object() {
            failure.details = json!({});
        }
        failure.details["hosts"] = envelope.data["hosts"].clone();
        return Err(failure);
    }
    Ok(())
}
