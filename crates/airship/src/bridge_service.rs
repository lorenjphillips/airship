use super::*;
use airship_engine::{
    identity::{Restrictions, VerificationEvidence},
    transport::{
        self, AuthenticatedChannel, ForwardRequest,
        inventory::{self, Context, Reply, Request},
        ssh::SshRoute,
    },
};
use airship_protocol::{
    catalog::{HostFlag, Scope},
    ipc::TargetScope,
};
use std::collections::BTreeMap;
#[path = "bridge_routes.rs"]
mod routes;
#[path = "bridge_watch.rs"]
mod watch_hosts;
pub(super) use watch_hosts::watch;

pub(super) struct Listener {
    pub listener: UnixListener,
    path: PathBuf,
    identity: (u64, u64),
}
impl Listener {
    pub fn bind(paths: &Paths) -> Result<Self, ErrorRecord> {
        Self::bind_socket(paths, "bridge.sock")
    }
    pub fn bind_service(paths: &Paths) -> Result<Self, ErrorRecord> {
        Self::bind_socket(paths, "service.sock")
    }
    fn bind_socket(paths: &Paths, name: &str) -> Result<Self, ErrorRecord> {
        paths
            .validate()
            .map_err(|e| error("internal", e.to_string()))?;
        let path = paths.home().join("run").join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata)
                if metadata.file_type().is_socket()
                    && metadata.uid()
                        == std::fs::metadata(paths.home())
                            .map_err(|e| error("internal", e.to_string()))?
                            .uid() =>
            {
                std::fs::remove_file(&path).map_err(|e| error("internal", e.to_string()))?
            }
            Ok(_) => {
                return Err(error(
                    "internal",
                    "service endpoint path is not an owned socket",
                ));
            }
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => {}
            Err(failure) => return Err(error("internal", failure.to_string())),
        }
        let listener = UnixListener::bind(&path).map_err(|e| error("internal", e.to_string()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| error("internal", e.to_string()))?;
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|e| error("internal", e.to_string()))?;
        Ok(Self {
            listener,
            path,
            identity: (metadata.dev(), metadata.ino()),
        })
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        if let Ok(metadata) = std::fs::symlink_metadata(&self.path)
            && (metadata.dev(), metadata.ino()) == self.identity
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn failure(failure: transport::Error) -> ErrorRecord {
    error(failure.code(), failure.to_string())
}

async fn context(service: &Service) -> Result<Context, ErrorRecord> {
    match inventory::request(&service.writer, Request::Open)
        .await
        .map_err(storage_error)?
    {
        Reply::Context(Some(context)) => Ok(context),
        _ => Err(error(
            "delegation_invalid",
            "service identity requires explicit initialization",
        )),
    }
}

pub(super) async fn inbound(stream: UnixStream, service: Arc<Service>) -> io::Result<()> {
    let peer = PeerCredentials::from_stream(&stream)?;
    if peer.uid != service.uid {
        return Err(io::Error::other("bridge peer UID mismatch"));
    }
    let context = context(&service)
        .await
        .map_err(|e| io::Error::other(e.message))?;
    let mut channel = AuthenticatedChannel::accept_enrolled(
        stream,
        &context.identity,
        &context.trust,
        &context.pool,
    )
    .await
    .map_err(io::Error::other)?;
    let mut shutdown = service.stop.subscribe();
    loop {
        let request = match race(shutdown.changed(), channel.receive_request()).await {
            Left(_) => return Ok(()),
            Right(request) => request.map_err(io::Error::other)?,
        };
        let mut caller = identity::verify_delegate(&request, &Restrictions::default())
            .map_err(io::Error::other)?;
        let delegated = request.request();
        if let Some(content) = request.upload().cloned() {
            let _lease = super::session_cmds::upload::Lease::new(&service.host)
                .map_err(|e| io::Error::other(e.message))?;
            super::session_cmds::upload::admit(&service, &mut caller)
                .await
                .map_err(|e| io::Error::other(e.message))?;
            admit_target(&service, delegated)
                .await
                .map_err(|e| io::Error::other(e.message))?;
            let mut file = super::session_cmds::upload::spool()?;
            channel
                .receive_upload(&request, &mut file)
                .await
                .map_err(io::Error::other)?;
            super::session_cmds::upload::receive(
                &service,
                &mut caller,
                super::session_cmds::upload::UploadRequest {
                    key: delegated.request_key.clone(),
                    content,
                    dry_run: delegated.invocation.options.get("dry_run")
                        == Some(&Value::Bool(true)),
                },
                file,
                &mut ReplySink::Delegated(&mut channel, &request),
                delegated.request_key.random.clone(),
            )
            .await?;
            continue;
        }
        let (mut requests, responder) = channel.requests().map_err(io::Error::other)?;
        let capacity = Arc::new(Semaphore::new(8));
        let first_permit = capacity
            .clone()
            .acquire_owned()
            .await
            .map_err(io::Error::other)?;
        let (received, mut incoming) = tokio::sync::mpsc::channel(8);
        let mut reader = JoinSet::new();
        reader.spawn(async move {
            loop {
                let Ok(permit) = capacity.clone().acquire_owned().await else {
                    break;
                };
                let request = requests.receive().await;
                let ended = request.is_err();
                if received.send((request, permit)).await.is_err() || ended {
                    break;
                }
            }
        });
        let mut tasks = JoinSet::new();
        let mut next = Some((Ok(request), first_permit));
        loop {
            while tasks.len() >= 8 {
                let result = tasks
                    .join_next()
                    .await
                    .ok_or_else(|| io::Error::other("bridge tasks unavailable"))?;
                result.map_err(io::Error::other)??;
            }
            let (request, connection_permit) = if let Some(request) = next.take() {
                request
            } else if tasks.is_empty() {
                match race(shutdown.changed(), incoming.recv()).await {
                    Left(_) => return Ok(()),
                    Right(Some(request)) => request,
                    Right(None) => return Ok(()),
                }
            } else {
                match race(shutdown.changed(), race(tasks.join_next(), incoming.recv())).await {
                    Left(_) => return Ok(()),
                    Right(Left(Some(result))) => {
                        result.map_err(io::Error::other)??;
                        continue;
                    }
                    Right(Left(None)) => continue,
                    Right(Right(Some(request))) => request,
                    Right(Right(None)) => return Ok(()),
                }
            };
            let request = request.map_err(io::Error::other)?;
            let permit = service
                .ingress
                .clone()
                .try_acquire_owned()
                .map_err(|_| io::Error::other("bridge request capacity exhausted"))?;
            let service = service.clone();
            let responder = responder.clone();
            tasks.spawn(async move {
                let _permit = permit;
                let _connection_permit = connection_permit;
                execute_request(
                    &service,
                    &request,
                    &mut ReplySink::Multiplexed(&responder, &request),
                )
                .await
            });
        }
    }
}

async fn execute_request(
    service: &Arc<Service>,
    request: &transport::DelegatedCaller,
    sink: &mut ReplySink<'_>,
) -> io::Result<()> {
    let mut caller =
        identity::verify_delegate(request, &Restrictions::default()).map_err(io::Error::other)?;
    let delegated = request.request();
    let invocation = &delegated.invocation;
    let result = match admit_target(service, delegated).await {
        Ok(invocation) => {
            let provider = matches!(
                invocation.command,
                CommandId::ProvidersAdd | CommandId::ProvidersKey
            );
            let secret = if provider {
                transport::provider_input::decode(&invocation, delegated.body.as_deref())
                    .map_err(failure)
            } else {
                Ok(None)
            };
            match secret {
                Ok(secret) => {
                    dispatch_secret(
                        service,
                        &mut caller,
                        &invocation,
                        Some(delegated.request_key.clone()),
                        if provider {
                            None
                        } else {
                            delegated.body.as_deref()
                        },
                        secret,
                    )
                    .await
                }
                Err(failure) => Err(failure),
            }
        }
        Err(failure) => Err(failure),
    };
    finish(
        service,
        result,
        delegated.request_key.random.clone(),
        invocation.command.wire(),
        sink,
    )
    .await?;
    Ok(())
}

async fn admit_target(
    service: &Service,
    request: &airship_protocol::ipc::DelegatedRequest,
) -> Result<Invocation, ErrorRecord> {
    let mut invocation = request.invocation.clone();
    if matches!(
        request.caller.principal,
        airship_protocol::ipc::DelegatedPrincipal::MoveJob { .. }
    ) {
        transport::move_scope::admit(request).map_err(failure)?;
        return Ok(invocation);
    }
    if let Some(expected) = &request.scope.unit {
        let target = text(&invocation, "target");
        let name = match target.split_once(':') {
            Some((host, name)) if host == service.host => name,
            Some(_) => {
                return Err(error(
                    "delegation_invalid",
                    "target host exceeds delegated scope",
                ));
            }
            None => target,
        };
        if name.is_empty() {
            return Err(error("delegation_invalid", "unit scope requires a target"));
        }
        let snapshot = units::snapshot(service).await?;
        let unit = airship_engine::units::resolve_target(&snapshot.units, name)
            .filter(|unit| unit.closed.is_none())
            .ok_or_else(|| error("unit_not_found", "delegated target was not found"))?;
        if &unit.id != expected {
            return Err(error(
                "delegation_invalid",
                "target exceeds delegated unit scope",
            ));
        }
        invocation.arguments.insert("target".into(), json!(unit.id));
    }
    Ok(invocation)
}

async fn revalidate(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> Result<(), ErrorRecord> {
    if let VerificationEvidence::Delegated(evidence) = caller.verification_evidence() {
        let (target, _) = evidence
            .doctor_peer()
            .map_err(|_| error("delegation_invalid", "onward forwarding is refused"))?;
        if transport::doctor_scope::plain(invocation, target) {
            return Ok(());
        }
        return Err(error(
            "delegation_invalid",
            "only the requested terminal doctor probe may be forwarded",
        ));
    }
    if !matches!(
        caller.verification_evidence(),
        VerificationEvidence::Local(_)
    ) {
        return Err(error("delegation_invalid", "onward forwarding is refused"));
    }
    caller
        .revalidate_with_helpers(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
            &framework::roots(service).await?,
        )
        .map_err(|e| error(e.code(), e.to_string()))?;
    caller
        .require_verified()
        .map_err(|e| error(e.code(), e.to_string()))?;
    if matches!(caller.principal(), Principal::Helper { .. }) {
        airship_engine::operations::authorize_callback(caller, invocation, None)
            .map_err(storage_error)?;
        if !matches!(
            invocation.command,
            CommandId::Status
                | CommandId::Ls
                | CommandId::Show
                | CommandId::Whoami
                | CommandId::Guide
                | CommandId::Transcript
                | CommandId::DecisionsLs
                | CommandId::DecisionsGet
        ) {
            return Err(error(
                "operator_only",
                "remote helper callbacks are read only",
            ));
        }
    }
    Ok(())
}

fn ssh(home: &Path, host: &str, peer: &transport::Enrollment) -> Result<SshRoute, ErrorRecord> {
    let document = airship_engine::config::document::Document::load(home)?;
    let alias = document.raw["hosts"][host]["ssh"]
        .as_str()
        .ok_or_else(|| error("host_not_found", "host has no SSH route"))?
        .to_owned();
    let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|path| path.is_absolute())
        .map(|path| path.join("ssh"))
        .find(|path| path.is_file())
        .ok_or_else(|| error("unreachable", "SSH executable unavailable"))?;
    Ok(SshRoute {
        executable,
        alias,
        options: vec![
            "-o".into(),
            "ControlMaster=auto".into(),
            "-o".into(),
            "ControlPersist=60".into(),
            "-o".into(),
            format!("ControlPath={}/run/cm-%C", home.display()),
        ],
        binary: format!("{}/bin/airship", peer.endpoint.identity.home),
    })
}

async fn connect_remote(
    service: &Service,
    host: &str,
) -> Result<transport::MultiplexedChannel, ErrorRecord> {
    connect_with_context(service, host, context(service).await?, false).await
}

async fn connect_with_context(
    service: &Service,
    host: &str,
    context: Context,
    bulk: bool,
) -> Result<transport::MultiplexedChannel, ErrorRecord> {
    let peer = context.trust.enrollment(host).map_err(failure)?;
    ssh(&service.home, host, &peer)?
        .connect_persistent(
            &context.identity,
            &context.trust,
            &peer.endpoint.identity,
            &context.pool,
            bulk,
        )
        .await
        .map_err(failure)
}

fn bulk_request(invocation: &Invocation, body: Option<&str>) -> bool {
    body.is_some_and(|body| body.len() > 32768)
        || matches!(
            invocation.command,
            CommandId::Peek
                | CommandId::Transcript
                | CommandId::Search
                | CommandId::InternalMoveExport
                | CommandId::InternalMoveSend
                | CommandId::InternalMoveRecv
                | CommandId::InternalMovePrepare
                | CommandId::InternalUpload
        )
}

async fn connect_upload(
    service: &Service,
    host: &str,
) -> Result<AuthenticatedChannel<transport::ssh::SshStream>, ErrorRecord> {
    let context = context(service).await?;
    let peer = context.trust.enrollment(host).map_err(failure)?;
    let stream = ssh(&service.home, host, &peer)?
        .spawn_in_home(Path::new(&peer.endpoint.identity.home))
        .map_err(failure)?;
    AuthenticatedChannel::connect(
        stream,
        &context.identity,
        &context.trust,
        &peer.endpoint.identity,
        &context.pool,
    )
    .await
    .map_err(failure)
}

pub(super) async fn forward(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: Invocation,
    key: airship_protocol::ipc::RequestKey,
    host: &str,
    body: Option<String>,
    accepted: tokio::sync::mpsc::Sender<(Message, tokio::sync::oneshot::Sender<()>)>,
) -> Result<Message, ErrorRecord> {
    forward_with_context(
        service,
        caller,
        ForwardInput {
            invocation,
            key,
            body,
        },
        host,
        accepted,
        None,
    )
    .await
}

pub(super) struct ForwardInput {
    pub invocation: Invocation,
    pub key: airship_protocol::ipc::RequestKey,
    pub body: Option<String>,
}

pub(super) async fn forward_with_context(
    service: &Service,
    caller: &mut VerifiedCaller,
    input: ForwardInput,
    host: &str,
    accepted: tokio::sync::mpsc::Sender<(Message, tokio::sync::oneshot::Sender<()>)>,
    alternate: Option<Context>,
) -> Result<Message, ErrorRecord> {
    let ForwardInput {
        invocation,
        key,
        body,
    } = input;
    if matches!(caller.principal(), Principal::MoveJob { .. }) {
        identity::revalidate_move_job(&service.writer, caller, invocation.command, body.as_deref())
            .await
            .map_err(|e| error(e.code(), e.to_string()))?;
    } else {
        revalidate(service, caller, &invocation).await?;
    }
    delivery::require_staged_remote_attachments(&invocation)?;
    let alternate_origin = alternate
        .as_ref()
        .map(|context| context.identity.endpoint().identity.host.clone());
    if alternate_origin.is_some()
        && (invocation.command != CommandId::InternalHostApply
            || !matches!(caller.principal(), Principal::External { .. })
            || body
                .as_deref()
                .and_then(|value| serde_json::from_str::<Value>(value).ok())
                .is_none_or(|body| {
                    body["schema"] != "airship/controller-rename/v1" || body["phase"] != "migrate"
                }))
    {
        return Err(error(
            "delegation_invalid",
            "replacement identity is scoped to controller migration",
        ));
    }
    let bulk = bulk_request(&invocation, body.as_deref());
    let channel = connect_with_context(
        service,
        host,
        match alternate {
            Some(context) => context,
            None => context(service).await?,
        },
        bulk,
    )
    .await?;
    if matches!(caller.principal(), Principal::MoveJob { .. }) {
        identity::revalidate_move_job(&service.writer, caller, invocation.command, body.as_deref())
            .await
            .map_err(|e| error(e.code(), e.to_string()))?;
    } else {
        revalidate(service, caller, &invocation).await?;
    }
    if invocation.command == CommandId::MoveCheck
        && body
            .as_deref()
            .and_then(|body| serde_json::from_str::<serde_json::Value>(body).ok())
            .is_some_and(|body| body["schema"] == "airship/move-probe/v1")
        && !channel
            .capabilities()
            .iter()
            .any(|capability| capability == "move-preflight-v1")
    {
        return Err(error(
            "version_skew",
            "Peer lacks move preflight probe capability; upgrade its service",
        ));
    }
    let rotated_caller = if let Some(origin) = alternate_origin {
        let roots = service.current_roots().await?;
        let mut verified = identity::verify_local_with_helpers(
            caller
                .evidence()
                .map_err(|e| error(e.code(), e.to_string()))?
                .peer,
            &NativeProcessInspector,
            &scope(&origin, service.uid, &roots),
            &framework::roots(service).await?,
        )
        .map_err(|e| error(e.code(), e.to_string()))?;
        external(&verified)?;
        verified.narrow(&identity::CallerHints {
            restrictions: caller.restrictions().clone(),
            ..Default::default()
        });
        Some(verified)
    } else {
        None
    };
    let policy_revision = framework::policy(service).await?;
    if matches!(caller.principal(), Principal::Unit { .. })
        && matches!(invocation.command, CommandId::Start | CommandId::Lane)
    {
        let mut served = units::served_unit(service, caller)
            .await?
            .ok_or_else(|| error("caller_unverified", "served unit unavailable"))?;
        served.origin_host = Some(service.host.clone());
        caller
            .bind_served_unit(served)
            .map_err(|failure| error(failure.code(), failure.to_string()))?;
        revalidate(service, caller, &invocation).await?;
    }
    let remaining =
        if let VerificationEvidence::Delegated(evidence) = caller.verification_evidence() {
            evidence
                .doctor_peer()
                .map_err(|_| error("delegation_invalid", "doctor probe scope expired"))?
                .1
                .min(Duration::from_secs(25))
        } else {
            airship_engine::moves::response_timeout(invocation.command, &invocation.arguments)
                .map_err(crate::service::storage_error)?
                .unwrap_or(Duration::from_secs(30))
        };
    let operation = Arc::new(tokio::sync::Mutex::new(None));
    let observed = operation.clone();
    let retained_key = key.clone();
    let result = channel
        .forward_observed(
            ForwardRequest {
                invocation,
                body,
                request_key: key,
                scope: TargetScope {
                    host: host.into(),
                    unit: None,
                },
                remaining: remaining.saturating_sub(Duration::from_millis(10)),
                policy_revision,
            },
            rotated_caller.as_ref().unwrap_or(caller),
            move |message| {
                let accepted = accepted.clone();
                let observed = observed.clone();
                async move {
                    if let Message::Accepted { operation_id, .. } = &message {
                        *observed.lock().await = Some(operation_id.clone());
                    }
                    let (sent, received) = tokio::sync::oneshot::channel();
                    accepted
                        .send((message, sent))
                        .await
                        .map_err(|_| transport::Error::OutcomeUnknown)?;
                    received.await.map_err(|_| transport::Error::OutcomeUnknown)
                }
            },
        )
        .await
        .map_err(failure);
    let operation = operation.lock().await;
    match result {
        Ok(Message::Reply {
            id,
            exit,
            mut envelope,
            operation_id,
        }) => {
            if let Some(failure) = &mut envelope.error {
                retain_inspection(
                    failure,
                    operation_id.as_ref().or(operation.as_ref()),
                    &retained_key,
                    host,
                );
            }
            Ok(Message::Reply {
                id,
                exit,
                envelope,
                operation_id,
            })
        }
        Ok(other) => Ok(other),
        Err(mut failure) => {
            retain_inspection(&mut failure, operation.as_ref(), &retained_key, host);
            Err(failure)
        }
    }
}

fn retain_inspection(
    failure: &mut ErrorRecord,
    operation: Option<&OperationId>,
    key: &airship_protocol::ipc::RequestKey,
    host: &str,
) {
    if operation.is_none() && failure.code != "operation_outcome_unknown" {
        return;
    }
    if !failure.details.is_object() {
        failure.details = json!({});
    }
    failure.details["request_key"] = json!(key);
    failure.details["operation_id"] = json!(operation.map(OperationId::as_str));
    failure.details["inspect"] = json!(operation.map_or_else(
        || format!("airship operation ls --host {host}"),
        |id| format!("airship operation show {} --host {host}", id.as_str())
    ));
}

fn selection(service: &Service, invocation: &Invocation) -> String {
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == invocation.command);
    if spec.is_some_and(|spec| {
        spec.host_flag == HostFlag::Param && invocation.command != CommandId::Search
            || spec.scope == Scope::Controller
    }) {
        return service.host.clone();
    }
    invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .or_else(|| {
            if matches!(invocation.command, CommandId::Peek | CommandId::Attach) {
                return super::terminal::target_host(text(invocation, "target"));
            }
            text(invocation, "target")
                .split_once(':')
                .map(|(host, _)| host)
        })
        .unwrap_or(&service.host)
        .into()
}

pub(super) async fn route(
    service: &Arc<Service>,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    secret_input: Option<&airship_protocol::ipc::SecretInput>,
    id: &str,
    stream: &mut UnixStream,
) -> io::Result<bool> {
    let mut invocation = match crate::cli::validate_invocation(invocation) {
        Ok(invocation) => invocation,
        Err(failure) => {
            reply(
                stream,
                id,
                Envelope::failure(invocation.command.wire(), &service.host, failure),
            )
            .await?;
            return Ok(true);
        }
    };
    let automatic = invocation.options.get("host").and_then(Value::as_str) == Some("auto");
    let host = match routes::resolve(service, caller, &invocation).await {
        Ok(host) => host,
        Err(failure) => {
            reply(
                stream,
                id,
                Envelope::failure(invocation.command.wire(), &service.host, failure),
            )
            .await?;
            return Ok(true);
        }
    };
    if automatic {
        invocation.options.insert("host".into(), json!(host));
    }
    if host == service.host {
        if automatic {
            let result = dispatch_secret(
                service,
                caller,
                &invocation,
                key,
                None,
                secret_input.cloned(),
            )
            .await;
            finish(
                service,
                result,
                id.into(),
                invocation.command.wire(),
                &mut ReplySink::Local(stream),
            )
            .await?;
            return Ok(true);
        }
        return Ok(false);
    }
    let result = async {
        revalidate(service, caller, &invocation).await?;
        delivery::require_staged_remote_attachments(&invocation)?;
        if host != "all" && !Config::load(&service.home)?.hosts.contains(&host) {
            return Err(error("host_not_found", "host is absent from the inventory"));
        }
        let body = transport::provider_input::encode(&invocation, secret_input).map_err(failure)?;
        if host == "all" && body.is_some() {
            return Err(error(
                "bad_args",
                "provider secret input requires one explicit host",
            ));
        }
        let key = key.ok_or_else(|| error("invalid_value", "forwarding requires request key"))?;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let request = async {
            if host == "all" {
                return fanout(service, caller, &invocation, key, tx).await;
            }
            match forward(service, caller, invocation.clone(), key, &host, body, tx).await? {
                Message::Reply { envelope, .. } => Ok(envelope),
                _ => Err(error("delegation_invalid", "invalid remote reply")),
            }
        };
        let mut request = std::pin::pin!(request);
        loop {
            match race(request.as_mut(), rx.recv()).await {
                Left(result) => {
                    return result;
                }
                Right(Some((mut message, delivered))) => {
                    if let Message::Accepted { id: request_id, .. } = &mut message {
                        *request_id = id.into();
                    }
                    wire::send(stream, message)
                        .await
                        .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                    let _ = delivered.send(());
                }
                Right(None) => {
                    return request.await;
                }
            }
        }
    }
    .await;
    let envelope = result
        .unwrap_or_else(|failure| Envelope::failure(invocation.command.wire(), &host, failure));
    reply(stream, id, envelope).await?;
    Ok(true)
}

async fn reply(stream: &mut UnixStream, id: &str, envelope: Envelope) -> io::Result<()> {
    wire::send(
        stream,
        Message::Reply {
            id: id.into(),
            exit: envelope.exit_code(),
            envelope,
            operation_id: None,
        },
    )
    .await
}

async fn fanout(
    service: &Arc<Service>,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: airship_protocol::ipc::RequestKey,
    accepted: tokio::sync::mpsc::Sender<(Message, tokio::sync::oneshot::Sender<()>)>,
) -> Result<Envelope, ErrorRecord> {
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == invocation.command)
        .ok_or_else(|| error("bad_args", "unknown command"))?;
    if spec.scope != Scope::Fanout {
        return Err(error("invalid_value", "command cannot fan out"));
    }
    let config = Config::load(&service.home)?;
    let peer = caller
        .evidence()
        .map_err(|e| error(e.code(), e.to_string()))?
        .peer;
    let principal = caller.principal().clone();
    let mut tasks = JoinSet::new();
    let permits = Arc::new(Semaphore::new(8));
    let hosts = super::sessions::search_hosts(invocation, config.hosts)?;
    let order = hosts.clone();
    for host in hosts {
        let permits = permits.clone();
        let service = service.clone();
        let Some(mut invocation) = super::sessions::search_invocation(invocation, &host)? else {
            let host = host.clone();
            tasks.spawn(async move { (host.clone(), Ok(Envelope::success("search", &host, json!({"results":[],"complete":true,"before":null,"cursor":null,"warnings":[]})))) });
            continue;
        };
        let key = key.clone();
        let principal = principal.clone();
        let accepted = accepted.clone();
        invocation.options.insert("host".into(), json!(host));
        let search = invocation.command == CommandId::Search;
        tasks.spawn(async move {
            let result = async {
                let _permit = permits
                    .acquire_owned()
                    .await
                    .map_err(|e| error("internal", e.to_string()))?;
                let mut caller = identity::verify_local_with_helpers(
                    peer,
                    &NativeProcessInspector,
                    &scope(&service.host, service.uid, &service.current_roots().await?),
                    &framework::roots(&service).await?,
                )
                .map_err(|e| error(e.code(), e.to_string()))?;
                if caller.principal() != &principal {
                    return Err(error("caller_unverified", "fan-out caller changed"));
                }
                if host == service.host {
                    let result =
                        dispatch(&service, &mut caller, &invocation, Some(key), None).await;
                    let mut envelope = None;
                    finish(
                        &service,
                        result,
                        String::new(),
                        invocation.command.wire(),
                        &mut ReplySink::Fanout {
                            accepted: &accepted,
                            envelope: &mut envelope,
                            host: &host,
                        },
                    )
                    .await
                    .map_err(|failure| error("operation_outcome_unknown", failure.to_string()))?;
                    return envelope.ok_or_else(|| error("internal", "fan-out result missing"));
                }
                match forward(
                    &service,
                    &mut caller,
                    invocation,
                    key,
                    &host,
                    None,
                    accepted,
                )
                .await
                {
                    Ok(Message::Reply { envelope, .. }) => Ok(envelope),
                    Ok(_) => Err(error("delegation_invalid", "invalid remote reply")),
                    Err(failure) => Err(failure),
                }
            };
            let result = if search {
                tokio::time::timeout(Duration::from_secs(8), result)
                    .await
                    .unwrap_or_else(|_| Err(error("timeout", "search host deadline exceeded")))
            } else {
                result.await
            };
            (host, result)
        });
    }
    let mut results = BTreeMap::new();
    while let Some(result) = tasks.join_next().await {
        let (host, result) = result.map_err(|e| error("internal", e.to_string()))?;
        results.insert(host, result);
    }
    if invocation.command == CommandId::Search {
        return super::sessions::aggregate_search(invocation, &service.host, order, results);
    }
    aggregate(invocation.command, &service.host, order, results)
}

fn aggregate(
    command: CommandId,
    origin: &str,
    order: Vec<String>,
    mut results: BTreeMap<String, Result<Envelope, ErrorRecord>>,
) -> Result<Envelope, ErrorRecord> {
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == command)
        .ok_or_else(|| error("bad_args", "unknown command"))?;
    let mut data = match command {
        CommandId::Status => json!({"hosts":[]}),
        CommandId::Ls => json!({"units":[],"other":[]}),
        _ => json!({}),
    };
    if let Some((_, airship_protocol::catalog::DefaultValue::Strings(fields))) = spec
        .defaults
        .iter()
        .find(|(name, _)| *name == "aggregate_fields")
    {
        for field in *fields {
            data[*field] = json!([]);
        }
    }
    let mut errors = BTreeMap::new();
    let mut unreachable = Vec::new();
    let reports = matches!(command, CommandId::Doctor | CommandId::FrameworkValidate);
    let mut worst = 0;
    let mut warnings = Vec::new();
    for host in order {
        let result = results
            .remove(&host)
            .ok_or_else(|| error("internal", "host result missing"))?;
        let (mut envelope, reachable) = match result {
            Ok(envelope) => (envelope, true),
            Err(failure) => (Envelope::failure(command.wire(), &host, failure), false),
        };
        let has_report = reports && reachable && envelope.data["checks"].is_array();
        if reports && !has_report && envelope.error.is_none() {
            envelope.ok = false;
            envelope.error = Some(error("delegation_invalid", "host omitted its check report"));
        }
        if has_report {
            let rank = match envelope.data["verdict"].as_str() {
                Some("fail") => 4,
                Some("wait") => 3,
                Some("warn") => 2,
                _ => 1,
            };
            worst = worst.max(rank);
            let mut report = envelope.data.clone();
            report["host"] = json!(host);
            data.as_object_mut()
                .ok_or_else(|| error("internal", "invalid report aggregate"))?
                .entry("hosts")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or_else(|| error("internal", "invalid report rows"))?
                .push(report);
            if let Some(checks) = envelope.data["checks"].as_array_mut() {
                for check in checks {
                    for field in ["id", "title"] {
                        if let Some(value) = check[field].as_str() {
                            check[field] = json!(format!("{host}.{value}"));
                        }
                    }
                }
            }
        }
        if let Some(failure) = &envelope.error
            && !has_report
        {
            errors.insert(host.clone(), failure.clone());
            if !reachable {
                unreachable.push(host.clone());
            }
            if command == CommandId::Status {
                let mut row = envelope.data["hosts"]
                    .as_array()
                    .and_then(|rows| rows.iter().find(|row| row["id"] == host))
                    .cloned()
                    .unwrap_or_else(|| json!({"id":host,"label":host,"stale_s":null}));
                row["reachable"] = json!(reachable);
                row["error"] = json!(failure);
                envelope.data = json!({"hosts":[row]});
            }
        }
        warnings.extend(
            envelope
                .warnings
                .into_iter()
                .take(20usize.saturating_sub(warnings.len())),
        );
        if let Some(object) = envelope.data.as_object() {
            for (key, value) in object {
                if let Some(rows) = value.as_array() {
                    data.as_object_mut()
                        .ok_or_else(|| error("internal", "invalid aggregate"))?
                        .entry(key)
                        .or_insert_with(|| json!([]))
                        .as_array_mut()
                        .ok_or_else(|| error("internal", "invalid aggregate rows"))?
                        .extend(rows.clone());
                }
            }
        }
    }
    if reports {
        data["verdict"] = json!(match worst {
            4 => "fail",
            3 => "wait",
            2 => "warn",
            _ => "ok",
        });
    }
    let mut envelope = Envelope::success(command.wire(), origin, data);
    envelope.warnings = warnings;
    if !errors.is_empty() {
        let mut failure = error("partial", "some hosts failed");
        failure.details = json!({"hosts":errors});
        if command == CommandId::Doctor {
            failure.details["unreachable"] = json!(unreachable);
        }
        envelope.ok = false;
        envelope.error = Some(failure);
    } else if reports && worst == 4 {
        let code = if command == CommandId::Doctor {
            "requirement_missing"
        } else {
            "framework_checks_failed"
        };
        envelope.ok = false;
        let mut failure = error(code, "host checks failed");
        failure.details = json!({"checks":envelope.data["checks"]});
        envelope.error = Some(failure);
    }
    Ok(envelope)
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;

pub(super) async fn forward_secret(
    service: &Service,
    caller: &mut VerifiedCaller,
    input: ForwardInput,
    host: &str,
    secret_input: Option<airship_protocol::ipc::SecretInput>,
    accepted: tokio::sync::mpsc::Sender<(Message, tokio::sync::oneshot::Sender<()>)>,
) -> Result<Message, ErrorRecord> {
    let ForwardInput {
        invocation,
        key,
        body,
    } = input;
    if body.is_some() && secret_input.is_some() {
        return Err(error(
            "delegation_invalid",
            "provider credentials cannot share a delegated input body",
        ));
    }
    let body = if secret_input.is_some() {
        transport::provider_input::encode(&invocation, secret_input.as_ref()).map_err(failure)?
    } else {
        body
    };
    forward(service, caller, invocation, key, host, body, accepted).await
}

pub(super) async fn upload(
    service: &Service,
    caller: &mut VerifiedCaller,
    request: super::session_cmds::upload::UploadRequest,
    host: &str,
    file: &mut std::fs::File,
    stream: &mut UnixStream,
    id: &str,
) -> io::Result<()> {
    use std::io::Seek;
    let super::session_cmds::upload::UploadRequest {
        key,
        content,
        dry_run,
    } = request;
    let mut accepted_operation = None;
    let result = async {
        let invocation = Invocation {
            command: CommandId::InternalUpload,
            arguments: Default::default(),
            options: serde_json::from_value(json!({"dry_run":dry_run}))
                .map_err(|e| error("internal", e.to_string()))?,
        };
        revalidate(service, caller, &invocation).await?;
        let mut channel = connect_upload(service, host).await?;
        revalidate(service, caller, &invocation).await?;
        file.rewind()
            .map_err(|e| error("internal", e.to_string()))?;
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let request = channel.forward_upload_observed(
            ForwardRequest {
                invocation,
                body: Some(
                    serde_json::to_string(&content)
                        .map_err(|e| error("internal", e.to_string()))?,
                ),
                request_key: key.clone(),
                scope: TargetScope {
                    host: host.into(),
                    unit: None,
                },
                remaining: Duration::from_secs(30),
                policy_revision: framework::policy(service).await?,
            },
            caller,
            content,
            file,
            move |message| {
                let tx = tx.clone();
                async move {
                    let (sent, received) = tokio::sync::oneshot::channel();
                    tx.send((message, sent))
                        .await
                        .map_err(|_| transport::Error::OutcomeUnknown)?;
                    received.await.map_err(|_| transport::Error::OutcomeUnknown)
                }
            },
        );
        let mut request = std::pin::pin!(request);
        loop {
            match race(request.as_mut(), rx.recv()).await {
                Left(result) => return result.map_err(failure),
                Right(Some((message, delivered))) => {
                    if let Message::Accepted { operation_id, .. } = &message {
                        accepted_operation = Some(operation_id.clone());
                    }
                    wire::send(stream, message)
                        .await
                        .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                    let _ = delivered.send(());
                }
                Right(None) => return request.await.map_err(failure),
            }
        }
    }
    .await;
    match result {
        Ok(message) => wire::send(stream, message).await,
        Err(mut failure) => {
            failure.details = json!({"request_key":key,"operation_id":accepted_operation.as_ref().map(|id|id.as_str()),"inspect":accepted_operation.as_ref().map_or_else(||format!("airship operation ls --host {host}"),|id|format!("airship operation show {} --host {host}",id.as_str()))});
            let envelope = Envelope::failure("_upload", host, failure);
            wire::send(
                stream,
                Message::Reply {
                    id: id.into(),
                    exit: envelope.exit_code(),
                    envelope,
                    operation_id: accepted_operation,
                },
            )
            .await
        }
    }
}
