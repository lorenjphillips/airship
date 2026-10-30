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
        let invocation = &delegated.invocation;
        let result = match admit_target(&service, delegated).await {
            Ok(invocation) => {
                dispatch(
                    &service,
                    &mut caller,
                    &invocation,
                    Some(delegated.request_key.clone()),
                    delegated.body.as_deref(),
                )
                .await
            }
            Err(failure) => Err(failure),
        };
        finish(
            &service,
            result,
            delegated.request_key.random.clone(),
            invocation.command.wire(),
            &mut ReplySink::Delegated(&mut channel, &request),
        )
        .await?;
    }
}

async fn admit_target(
    service: &Service,
    request: &airship_protocol::ipc::DelegatedRequest,
) -> Result<Invocation, ErrorRecord> {
    let mut invocation = request.invocation.clone();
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
        let unit = snapshot
            .units
            .iter()
            .find(|unit| unit.closed.is_none() && (unit.id == name || unit.name == name))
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
) -> Result<AuthenticatedChannel<transport::ssh::SshStream>, ErrorRecord> {
    let context = context(service).await?;
    let peer = context.trust.enrollment(host).map_err(failure)?;
    let stream = ssh(&service.home, host, &peer)?.spawn().map_err(failure)?;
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
    revalidate(service, caller, &invocation).await?;
    let mut channel = connect_remote(service, host).await?;
    revalidate(service, caller, &invocation).await?;
    let policy_revision = framework::policy(service).await?;
    channel
        .forward_observed(
            ForwardRequest {
                invocation,
                body,
                request_key: key,
                scope: TargetScope {
                    host: host.into(),
                    unit: None,
                },
                remaining: Duration::from_secs(30),
                policy_revision,
            },
            caller,
            move |message| {
                let accepted = accepted.clone();
                async move {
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
        .map_err(failure)
}

fn selection(service: &Service, invocation: &Invocation) -> String {
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == invocation.command);
    if spec.is_some_and(|spec| spec.host_flag == HostFlag::Param) {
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

pub(super) fn is_remote(service: &Service, invocation: &Invocation) -> bool {
    selection(service, invocation) != service.host
}

pub(super) async fn route(
    service: &Arc<Service>,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    id: &str,
    stream: &mut UnixStream,
) -> io::Result<bool> {
    let host = selection(service, invocation);
    if host == service.host {
        return Ok(false);
    }
    let invocation = match crate::cli::validate_invocation(invocation) {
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
    let result = async {
        revalidate(service, caller, &invocation).await?;
        if host == "auto" {
            return Err(ErrorRecord::not_implemented(
                "capacity-based host placement",
            ));
        }
        let key = key.ok_or_else(|| error("invalid_value", "forwarding requires request key"))?;
        if host == "all" {
            return fanout(service, caller, &invocation, key).await;
        }
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let request = forward(service, caller, invocation.clone(), key, &host, None, tx);
        let mut request = std::pin::pin!(request);
        loop {
            match race(request.as_mut(), rx.recv()).await {
                Left(result) => {
                    return match result? {
                        Message::Reply { envelope, .. } => Ok(envelope),
                        _ => Err(error("delegation_invalid", "invalid remote reply")),
                    };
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
                    return match request.await? {
                        Message::Reply { envelope, .. } => Ok(envelope),
                        _ => Err(error("delegation_invalid", "invalid remote reply")),
                    };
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
) -> Result<Envelope, ErrorRecord> {
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == invocation.command)
        .ok_or_else(|| error("bad_args", "unknown command"))?;
    if spec.scope != Scope::Fanout || spec.effects != airship_protocol::catalog::Effect::Read {
        return Err(error("invalid_value", "command cannot fan out"));
    }
    let config = Config::load(&service.home)?;
    let mut data = match invocation.command {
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
    let peer = caller
        .evidence()
        .map_err(|e| error(e.code(), e.to_string()))?
        .peer;
    let principal = caller.principal().clone();
    let mut tasks = JoinSet::new();
    let permits = Arc::new(Semaphore::new(8));
    let order = config.hosts.clone();
    for host in config.hosts {
        let permits = permits.clone();
        let service = service.clone();
        let mut invocation = invocation.clone();
        let key = key.clone();
        let principal = principal.clone();
        invocation.options.insert("host".into(), json!(host));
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
                    return Ok(
                        match dispatch(&service, &mut caller, &invocation, Some(key), None).await {
                            Ok((value, _)) => {
                                Envelope::success(invocation.command.wire(), &host, value)
                            }
                            Err(failure) => {
                                Envelope::failure(invocation.command.wire(), &host, failure)
                            }
                        },
                    );
                }
                let (tx, _rx) = tokio::sync::mpsc::channel(8);
                match forward(&service, &mut caller, invocation, key, &host, None, tx).await {
                    Ok(Message::Reply { envelope, .. }) => Ok(envelope),
                    Ok(_) => Err(error("delegation_invalid", "invalid remote reply")),
                    Err(failure) => Err(failure),
                }
            }
            .await;
            (host, result)
        });
    }
    let mut results = BTreeMap::new();
    while let Some(result) = tasks.join_next().await {
        let (host, result) = result.map_err(|e| error("internal", e.to_string()))?;
        results.insert(host, result);
    }
    let mut warnings = Vec::new();
    for host in order {
        let result = results
            .remove(&host)
            .ok_or_else(|| error("internal", "host result missing"))?;
        let (mut envelope, reachable) = match result {
            Ok(envelope) => (envelope, true),
            Err(failure) => (
                Envelope::failure(invocation.command.wire(), &host, failure),
                false,
            ),
        };
        if let Some(failure) = &envelope.error {
            errors.insert(host.clone(), failure.clone());
            if invocation.command == CommandId::Status {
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
    let mut envelope = Envelope::success(invocation.command.wire(), &service.host, data);
    envelope.warnings = warnings;
    if !errors.is_empty() {
        let mut failure = error("partial", "some hosts failed");
        failure.details = json!({"hosts":errors});
        envelope.ok = false;
        envelope.error = Some(failure);
    }
    Ok(envelope)
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;
