mod audit;
#[path = "bridge_service.rs"]
mod bridge;
mod checkpoints;
mod config;
mod delivery;
pub(crate) mod doctor;
mod framework;
mod framework_cmds;
pub(crate) mod host_cmds;
pub(crate) mod install;
mod lane_run;
mod moves;
mod observations;
mod placement;
mod repo_cmds;
mod runners;
mod runtime_cmds;
pub(crate) mod server_cmds;
pub(crate) mod session_cmds;
mod sessions;
#[cfg(test)]
mod status_tests;
mod terminal;
mod units;
mod worktrees;
use crate::async_util::{
    Either::{Left, Right},
    race,
};
use crate::wire;
use airship_engine::{
    config::Config,
    decisions::{Asker, CreateDecision, Decision, DecisionInput, DecisionLimits},
    events::{Cursor as EngineCursor, Frame},
    host::process::{NativeProcessInspector, ProcessInspector},
    identity::{self, ManagedRoot, ManagedRoots, PeerCredentials, Principal, VerifiedCaller},
    operations::{Authorization, Operation, RequestKey},
    paths::Paths,
    storage::{self, Clock, DbReply, DbRequest, OperationState, Status, SystemClock, Writer},
};
use airship_protocol::{
    CommandId, catalog,
    ipc::{Cursor, Invocation, Message, OperationId},
    public::{Caller, CallerMay, Envelope, ErrorRecord, Whoami},
};
pub use install::maintenance_owner;
use serde_json::{Value, json};
use std::{
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::{Semaphore, watch},
    task::JoinSet,
};

pub fn error(code: &str, message: impl Into<String>) -> ErrorRecord {
    let message = message.into();
    ErrorRecord::registered(code, &message).unwrap_or_else(|| ErrorRecord::usage(message))
}

pub fn storage_error(failure: storage::Error) -> ErrorRecord {
    let code = match &failure {
        storage::Error::DeliveryCode(code) => code,
        storage::Error::MigrationRequired => "migration_required",
        storage::Error::NotFound => "operation_not_found",
        storage::Error::Refused => "operator_only",
        storage::Error::StoreBusy => "store_busy",
        storage::Error::IdempotencyConflict(_) => "idempotency_conflict",
        storage::Error::AnswerForgery => "answer_forgery",
        storage::Error::AskCap => "ask_cap",
        storage::Error::AskCapHost => "ask_cap_host",
        storage::Error::FieldTooLong(_) => "field_too_long",
        storage::Error::InvalidRequest(_) => "invalid_value",
        storage::Error::Paths(airship_engine::paths::Error::OwnerBusy) => "store_busy",
        _ => "internal",
    };
    let mut record = error(code, failure.to_string());
    if let storage::Error::IdempotencyConflict(reason) = failure {
        record.details = json!({"reason": reason});
    }
    record
}

fn cursor(value: EngineCursor) -> Cursor {
    Cursor {
        generation: value.generation,
        seq: value.seq,
    }
}

fn scope<'a>(host: &'a str, uid: u32, roots: &'a [ManagedRoot]) -> ManagedRoots<'a> {
    ManagedRoots {
        origin_host: host,
        owner_uid: uid,
        roots,
    }
}

struct Service {
    writer: Arc<Writer>,
    home: PathBuf,
    host: String,
    uid: u32,
    roots: Arc<std::sync::RwLock<Vec<ManagedRoot>>>,
    units: Option<units::Context>,
    generation: String,
    stop: watch::Sender<bool>,
    ingress: Arc<Semaphore>,
    jobs: tokio::sync::Mutex<JoinSet<()>>,
    tick_gate: tokio::sync::Mutex<()>,
    maintenance: std::sync::atomic::AtomicBool,
    maintenance_owner: bool,
    identity_maintenance: std::sync::atomic::AtomicBool,
    upgrade_maintenance: std::sync::atomic::AtomicBool,
    config_retry: std::sync::atomic::AtomicBool,
    uninstall: std::sync::Mutex<Option<airship_engine::install::uninstall::Plan>>,
}

pub(crate) fn admit_run(
    home: &Path,
    host: &str,
    inspector: &impl ProcessInspector,
) -> Result<(airship_engine::identity::ProcessSnapshot, Vec<ManagedRoot>), ErrorRecord> {
    let own = inspector
        .inspect(std::process::id())
        .map_err(|e| error("caller_unverified", e.to_string()))?;
    let peer = PeerCredentials {
        uid: own.identity.uid,
        gid: own.gid,
        pid: Some(own.identity.pid),
    };
    let provisional = identity::verify_local(peer, inspector, &scope(host, own.identity.uid, &[]))
        .map_err(|e| error(e.code(), e.to_string()))?;
    provisional
        .require_verified()
        .map_err(|e| error(e.code(), e.to_string()))?;
    let roots = storage::read_launch_roots(home, own.identity.uid)
        .map_err(|failure| error("caller_unverified", failure.to_string()))?
        .iter()
        .map(|root| root.managed())
        .collect::<storage::Result<Vec<_>>>()
        .map_err(storage_error)?;
    let helpers = storage::read_helper_roots(home, own.identity.uid)
        .map_err(|failure| error("caller_unverified", failure.to_string()))?;
    let caller = identity::verify_local_with_helpers(
        peer,
        inspector,
        &scope(host, own.identity.uid, &roots),
        &helpers,
    )
    .map_err(|e| error(e.code(), e.to_string()))?;
    external(&caller)?;
    Ok((own, roots))
}

pub async fn run(home: &Path, config: &Config, dry_run: bool) -> Result<Value, ErrorRecord> {
    run_inner(home, config, dry_run, false).await
}

pub(super) async fn run_inner(
    home: &Path,
    config: &Config,
    dry_run: bool,
    maintenance_owner: bool,
) -> Result<Value, ErrorRecord> {
    let (own, roots) = admit_run(home, &config.host, &NativeProcessInspector)?;
    airship_engine::migrate::selector::admission(home, own.identity.uid).map_err(storage_error)?;
    if dry_run {
        match std::fs::File::open(home) {
            Ok(directory) => {
                directory.try_lock().map_err(|failure| match failure {
                    std::fs::TryLockError::WouldBlock => {
                        error("store_busy", "home already has an owner")
                    }
                    std::fs::TryLockError::Error(failure) => error("internal", failure.to_string()),
                })?;
                let lock_path = home.join("run/owner.lock");
                match std::fs::symlink_metadata(&lock_path) {
                    Ok(metadata)
                        if metadata.is_file()
                            && !metadata.file_type().is_symlink()
                            && metadata.uid() == own.identity.uid
                            && metadata.nlink() == 1 =>
                    {
                        let lock = std::fs::File::open(lock_path)
                            .map_err(|failure| error("internal", failure.to_string()))?;
                        lock.try_lock().map_err(|failure| match failure {
                            std::fs::TryLockError::WouldBlock => {
                                error("store_busy", "home already has an owner")
                            }
                            std::fs::TryLockError::Error(failure) => {
                                error("internal", failure.to_string())
                            }
                        })?;
                    }
                    Ok(_) => return Err(error("internal", "invalid owner lock path")),
                    Err(failure) if failure.kind() == io::ErrorKind::NotFound => {}
                    Err(failure) => return Err(error("internal", failure.to_string())),
                }
            }
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => {}
            Err(failure) => return Err(error("internal", failure.to_string())),
        }
        return Ok(
            json!({"dry_run": true, "validated": true, "command": "service run", "would_initialize": !home.join("state/control.sqlite3").exists(), "would_listen": true}),
        );
    }
    let paths =
        Paths::resolve(home, own.identity.uid).map_err(|e| error("internal", e.to_string()))?;
    let identity_pending = airship_engine::transport::rename::pending_target(paths.home())
        .map_err(storage_error)?
        .is_some();
    let decision_config = units::raw_config(home)?;
    let decision_limit = |key: &str, default: u32| -> Result<u32, ErrorRecord> {
        decision_config["decisions"]
            .get(key)
            .map_or(Ok(default), |value| {
                value
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or_else(|| {
                        error(
                            "config_invalid",
                            "decision limit must be an unsigned integer",
                        )
                    })
            })
    };
    let decision_limits = DecisionLimits {
        max_open: decision_limit("max_open", 5)?,
        max_open_external: decision_limit("max_open_external", 20)?,
    };
    if airship_engine::install::uninstall::pending(paths.home()).map_err(storage_error)?
        != maintenance_owner
    {
        return Err(error(
            "busy",
            "uninstall maintenance is pending; finish uninstall or explicitly initialize the retained home",
        ));
    }
    let writer = Arc::new(
        Writer::open(
            paths.clone(),
            config.host.clone(),
            Arc::new(SystemClock),
            decision_limits,
        )
        .map_err(storage_error)?,
    );
    let upgrade_pending =
        airship_engine::host::deploy::upgrade::pending(paths.home()).map_err(storage_error)?;
    if !maintenance_owner && !identity_pending && !upgrade_pending {
        airship_engine::framework::jobs::request(
            &writer,
            airship_engine::framework::jobs::Request::Recover,
        )
        .await
        .map_err(storage_error)?;
    }
    let generation = match writer
        .submit(DbRequest::ReadStatus)
        .await
        .map_err(storage_error)?
    {
        DbReply::Status(status) => status.cursor.generation,
        _ => return Err(error("internal", "unexpected startup status")),
    };
    airship_engine::transport::inventory::request(
        &writer,
        airship_engine::transport::inventory::Request::Open,
    )
    .await
    .map_err(storage_error)?;
    writer
        .submit(DbRequest::Maintain)
        .await
        .map_err(storage_error)?;
    let (stop, mut shutdown) = watch::channel(false);
    let roots = Arc::new(std::sync::RwLock::new(roots));
    let unit_context = units::initialize(
        paths.clone(),
        writer.clone(),
        roots.clone(),
        config.framework.clone(),
    )?;
    if !maintenance_owner && !identity_pending && !upgrade_pending {
        let reconciler = unit_context.launcher.clone();
        tokio::task::spawn_blocking(move || reconciler.reconcile())
            .await
            .map_err(|failure| error("internal", failure.to_string()))?
            .map_err(storage_error)?;
    }
    let service = Arc::new(Service {
        writer,
        home: paths.home().to_path_buf(),
        host: config.host.clone(),
        uid: own.identity.uid,
        roots,
        units: Some(unit_context),
        generation: generation.clone(),
        ingress: Arc::new(Semaphore::new(8 * 1024 * 1024)),
        jobs: tokio::sync::Mutex::new(JoinSet::new()),
        tick_gate: tokio::sync::Mutex::new(()),
        maintenance: std::sync::atomic::AtomicBool::new(
            maintenance_owner || identity_pending || upgrade_pending,
        ),
        maintenance_owner,
        identity_maintenance: std::sync::atomic::AtomicBool::new(identity_pending),
        upgrade_maintenance: std::sync::atomic::AtomicBool::new(upgrade_pending),
        config_retry: std::sync::atomic::AtomicBool::new(false),
        uninstall: std::sync::Mutex::new(None),
        stop,
    });
    service
        .jobs
        .lock()
        .await
        .spawn(checkpoints::run(service.clone()));
    let periodic_service = service.clone();
    let mut periodic_stop = service.stop.subscribe();
    let mut periodic = tokio::spawn(async move {
        let maintenance_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut last_health = tokio::time::Instant::now();
        let mut last_full = last_health;
        let mut health_interval = Duration::from_secs(60);
        let mut full_interval = Duration::from_secs(600);
        let mut background = audit::Background::default();
        loop {
            match race(
                periodic_stop.changed(),
                tokio::time::sleep(Duration::from_millis(250)),
            )
            .await
            {
                Left(_) => break,
                Right(_) => {
                    if periodic_service
                        .maintenance
                        .load(std::sync::atomic::Ordering::Acquire)
                    {
                        if periodic_service.maintenance_owner
                            && tokio::time::Instant::now() >= maintenance_deadline
                        {
                            periodic_service.stop.send_replace(true);
                            break;
                        }
                        continue;
                    }
                    let _ = background.moves(&periodic_service).await;
                    let _ = units::reconcile(&periodic_service).await;
                    let _ = background.delivery(&periodic_service).await;
                    let _ = config::notify(&periodic_service).await;
                    let _ = background.tags(&periodic_service).await;
                    if !periodic_service
                        .config_retry
                        .swap(true, std::sync::atomic::Ordering::AcqRel)
                    {
                        let worker = periodic_service.clone();
                        periodic_service.jobs.lock().await.spawn(async move {
                            let _ = config::retry(&worker).await;
                            worker
                                .config_retry
                                .store(false, std::sync::atomic::Ordering::Release);
                        });
                    }
                    if last_health.elapsed() >= health_interval {
                        last_health = tokio::time::Instant::now();
                        let fast = last_full.elapsed() < full_interval;
                        if !fast {
                            last_full = last_health;
                        }
                        let _ = session_cmds::health(&periodic_service, fast, false).await;
                        if let Ok(raw) = units::raw_config(&periodic_service.home) {
                            health_interval = Duration::from_secs(
                                raw["tick"]["fast_seconds"].as_u64().unwrap_or(60).max(1),
                            );
                            full_interval = Duration::from_secs(
                                raw["tick"]["every_minutes"]
                                    .as_u64()
                                    .unwrap_or(10)
                                    .max(1)
                                    .saturating_mul(60),
                            );
                        }
                    }
                }
            }
        }
    });
    let listener = bridge::Listener::bind_service(&paths)?;
    let bridge_listener = bridge::Listener::bind(&paths)?;
    let admission = Arc::new(Semaphore::new(32));
    let mut tasks = JoinSet::new();
    tasks.spawn(observations::run(service.clone()));
    let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| error("internal", e.to_string()))?;
    let stopped_by = loop {
        let completed = async {
            if tasks.is_empty() {
                std::future::pending::<()>().await;
            }
            tasks.join_next().await
        };
        match race(
            signal.recv(),
            race(
                shutdown.changed(),
                race(
                    completed,
                    race(
                        listener.listener.accept(),
                        bridge_listener.listener.accept(),
                    ),
                ),
            ),
        )
        .await
        {
            Left(_) => break "signal",
            Right(Left(_)) => break "stop",
            Right(Right(Left(_))) => {}
            Right(Right(Right(accepted))) => {
                let (accepted, delegated) = match accepted {
                    Left(accepted) => (accepted, false),
                    Right(accepted) => (accepted, true),
                };
                let (stream, _) = accepted.map_err(|e| error("internal", e.to_string()))?;
                if let Ok(permit) = admission.clone().try_acquire_owned() {
                    let service = service.clone();
                    tasks.spawn(async move {
                        let _permit = permit;
                        let _ = if delegated {
                            bridge::inbound(stream, service).await
                        } else {
                            connection(stream, service).await
                        };
                    });
                }
            }
        }
    };
    drop(listener);
    drop(bridge_listener);
    service.stop.send_replace(true);
    let drained = tokio::time::timeout(
        Duration::from_secs(10),
        drain(&mut tasks, &service.jobs, &mut periodic),
    )
    .await;
    if drained.is_err() {
        periodic.abort();
        let mut jobs = service.jobs.lock().await;
        jobs.abort_all();
        while jobs.join_next().await.is_some() {}
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
    let pending_operations = if maintenance_owner {
        0
    } else {
        service
            .writer
            .submit(DbRequest::Maintain)
            .await
            .map_err(storage_error)?;
        units::snapshot(&service)
            .await?
            .jobs
            .iter()
            .filter(|job| job.phase != "finished")
            .count()
    };
    drop(service);
    Ok(
        json!({"stopped_by": stopped_by, "generation": generation, "pending_operations": pending_operations}),
    )
}

async fn drain(
    tasks: &mut JoinSet<()>,
    jobs: &tokio::sync::Mutex<JoinSet<()>>,
    periodic: &mut tokio::task::JoinHandle<()>,
) {
    while tasks.join_next().await.is_some() {}
    let _ = periodic.await;
    let mut jobs = jobs.lock().await;
    while jobs.join_next().await.is_some() {}
}

fn external(caller: &VerifiedCaller) -> Result<(), ErrorRecord> {
    caller
        .require_verified()
        .map_err(|e| error(e.code(), e.to_string()))?;
    if !matches!(caller.principal(), Principal::External { .. }) {
        return Err(error(
            "operator_only",
            "command requires verified external authority",
        ));
    }
    Ok(())
}

async fn connection(mut stream: UnixStream, service: Arc<Service>) -> io::Result<()> {
    let peer = PeerCredentials::from_stream(&stream)?;
    let admission = async {
        let roots = service.current_roots().await?;
        identity::verify_local_with_helpers(
            peer,
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &roots),
            &framework::roots(&service).await?,
        )
        .map_err(|failure| {
            error(
                failure.code(),
                "service caller identity could not be verified",
            )
        })
    }
    .await;
    let mut caller = match admission {
        Ok(caller) => caller,
        Err(failure) => {
            let envelope = Envelope::failure("hello", &service.host, failure);
            return wire::send(
                &mut stream,
                Message::Reply {
                    id: "hello".into(),
                    exit: envelope.exit_code(),
                    envelope,
                    operation_id: None,
                },
            )
            .await;
        }
    };
    let hello = tokio::time::timeout(
        Duration::from_secs(2),
        wire::receive_charged(&mut stream, service.ingress.clone()),
    )
    .await
    .map_err(io::Error::other)??;
    if !matches!(hello.0, Message::Hello { .. }) {
        return Err(io::Error::other("expected hello"));
    }
    drop(hello);
    wire::send(
        &mut stream,
        Message::Hello {
            supported_minor: vec![0],
            host_id: service.host.clone(),
            generation: service.generation.clone(),
            capabilities: vec!["status".into(), "operations".into()],
            limits: json!({"frame_bytes": 1048576, "schema_version": 2}),
        },
    )
    .await?;
    let mut shutdown = service.stop.subscribe();
    let (message, _charge) = match race(
        tokio::time::timeout(
            Duration::from_secs(30),
            wire::receive_charged(&mut stream, service.ingress.clone()),
        ),
        shutdown.changed(),
    )
    .await
    {
        Left(message) => message.map_err(io::Error::other)??,
        Right(_) => return Ok(()),
    };
    match message {
        Message::UploadRequest {
            id,
            generation,
            request_key,
            destination,
            content,
            dry_run,
        } => {
            let admission = async {
                if generation != service.generation {
                    let mut failure = error("idempotency_conflict", "database generation changed");
                    failure.details = json!({"reason":"generation"});
                    return Err(failure);
                }
                content.validate(airship_protocol::ipc::bulk::BINARY_LIMIT).map_err(|failure| {
                    let mut record = error("upload_too_large", failure.to_string());
                    record.details = json!({"bytes":content.bytes,"limit":airship_protocol::ipc::bulk::BINARY_LIMIT}); record
                })?;
                session_cmds::upload::admit(&service, &mut caller).await?;
                if destination != service.host && !Config::load(&service.home)?.hosts.contains(&destination) { return Err(error("host_not_found", "upload destination is not configured")); }
                let lease = session_cmds::upload::Lease::new(&destination)?;
                let file = session_cmds::upload::spool().map_err(|e| error("internal", e.to_string()))?;
                Ok((lease, file))
            }.await;
            let (_lease, mut file) = match admission {
                Ok(admission) => admission,
                Err(failure) => {
                    let envelope = Envelope::failure("_upload", &service.host, failure);
                    return wire::send(
                        &mut stream,
                        Message::Reply {
                            id,
                            exit: envelope.exit_code(),
                            envelope,
                            operation_id: None,
                        },
                    )
                    .await;
                }
            };
            wire::send(&mut stream, Message::UploadReady { id: id.clone() }).await?;
            wire::receive_binary(&mut stream, &content, &mut file, service.ingress.clone()).await?;
            if destination == service.host {
                session_cmds::upload::receive(
                    &service,
                    &mut caller,
                    session_cmds::upload::UploadRequest {
                        key: request_key,
                        content,
                        dry_run,
                    },
                    file,
                    &mut ReplySink::Local(&mut stream),
                    id,
                )
                .await?;
            } else {
                bridge::upload(
                    &service,
                    &mut caller,
                    session_cmds::upload::UploadRequest {
                        key: request_key,
                        content,
                        dry_run,
                    },
                    &destination,
                    &mut file,
                    &mut stream,
                    &id,
                )
                .await?;
            }
        }
        Message::Request {
            id,
            generation,
            request_key,
            timeout_ms,
            invocation,
            secret_input,
        } => {
            let command = invocation.command.wire();
            if invocation.command == CommandId::Status
                && invocation.options.get("dry_run") != Some(&Value::Bool(true))
                && !service
                    .maintenance
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                let worker = service.clone();
                let mut jobs = service.jobs.lock().await;
                while jobs.try_join_next().is_some() {}
                jobs.spawn(async move {
                    let _ = session_cmds::collect_status(&worker).await;
                });
            }
            if timeout_ms > 0
                && timeout_ms <= 30000
                && generation == service.generation
                && bridge::route(
                    &service,
                    &mut caller,
                    &invocation,
                    request_key.clone(),
                    secret_input.as_ref(),
                    &id,
                    &mut stream,
                )
                .await?
            {
                return Ok(());
            }
            let result = if timeout_ms == 0 || timeout_ms > 30000 {
                Err(error("invalid_value", "request timeout outside bounds"))
            } else if generation != service.generation {
                let mut failure = error("idempotency_conflict", "database generation changed");
                failure.details = json!({"reason": "generation"});
                Err(failure)
            } else {
                dispatch_secret(
                    &service,
                    &mut caller,
                    &invocation,
                    request_key,
                    None,
                    secret_input,
                )
                .await
            };
            if invocation.command == CommandId::InternalProviderExec && result.is_ok() {
                match runtime_cmds::provider_execution(&service, &caller, &invocation).await {
                    Ok(permit) => {
                        wire::send(
                            &mut stream,
                            Message::ProviderExecution {
                                id,
                                argv: permit.argv,
                                secret_input: permit.secret,
                            },
                        )
                        .await?
                    }
                    Err(failure) => {
                        let envelope = Envelope::failure(command, &service.host, failure);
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
                }
            } else {
                finish(
                    &service,
                    result,
                    id,
                    command,
                    &mut ReplySink::Local(&mut stream),
                )
                .await?;
            }
        }
        Message::Subscribe {
            id,
            view,
            cursor: requested,
        } => {
            if view.get("invocation").is_some() {
                let invocation: Invocation =
                    serde_json::from_value(view["invocation"].clone()).map_err(io::Error::other)?;
                return bridge::watch(stream, service, caller, id, invocation).await;
            }
            if view != json!({"command": "status"}) {
                return Err(io::Error::other("unknown subscription view"));
            }
            if caller.verified() {
                caller
                    .revalidate(
                        &NativeProcessInspector,
                        &scope(
                            &service.host,
                            service.uid,
                            &service
                                .current_roots()
                                .await
                                .map_err(|failure| io::Error::other(failure.message))?,
                        ),
                    )
                    .map_err(io::Error::other)?;
            }
            let authorization = read_authorization(&caller);
            let reply = service
                .writer
                .submit(DbRequest::SnapshotAndSubscribe {
                    authorization,
                    cursor: requested.map(|c| EngineCursor {
                        generation: c.generation,
                        seq: c.seq,
                    }),
                })
                .await
                .map_err(io::Error::other)?;
            let DbReply::Subscription(mut subscription) = reply else {
                return Err(io::Error::other("unexpected subscription result"));
            };
            let (mut reader, mut stream) = stream.into_split();
            let (incoming_tx, mut incoming) = tokio::sync::mpsc::channel(1);
            let mut readers = JoinSet::new();
            let ingress = service.ingress.clone();
            readers.spawn(async move {
                loop {
                    let message = wire::receive_subscription(&mut reader, ingress.clone()).await;
                    let closed = message.is_err();
                    if incoming_tx.send(message).await.is_err() || closed {
                        break;
                    }
                }
            });
            let mut snapshot_decisions = Vec::new();
            let mut snapshot_units = Arc::new(airship_engine::units::view::Snapshot::default());
            loop {
                let frame = match race(
                    shutdown.changed(),
                    race(subscription.next(), incoming.recv()),
                )
                .await
                {
                    Left(_) => return Ok(()),
                    Right(Left(frame)) => frame,
                    Right(Right(message)) => {
                        match message
                            .ok_or_else(|| io::Error::other("subscription input closed"))??
                            .0
                        {
                            Message::Subscribe { view, .. }
                                if view == json!({"command": "status", "refresh": true}) =>
                            {
                                let status = service
                                    .status()
                                    .await
                                    .map_err(|e| io::Error::other(e.message))?;
                                wire::send(
                                    &mut stream,
                                    Message::Event {
                                        id: id.clone(),
                                        cursor: cursor(status.cursor.clone()),
                                        entity_kind: "host".into(),
                                        entity_id: service.host.clone(),
                                        revision: status.cursor.seq,
                                        event_type: "refresh".into(),
                                        data: delivery::host_status(&service, &status, false)
                                            .await
                                            .map_err(|failure| io::Error::other(failure.message))?,
                                    },
                                )
                                .await?;
                                continue;
                            }
                            _ => return Err(io::Error::other("invalid subscription input")),
                        }
                    }
                };
                let Some(frame) = frame else {
                    return Ok(());
                };
                let message = match frame {
                    Frame::SnapshotBegin(watermark) => Message::SnapshotBegin {
                        id: id.clone(),
                        generation: watermark.generation.clone(),
                        watermark: cursor(watermark),
                    },
                    Frame::SnapshotChunk(decisions) => {
                        snapshot_decisions.extend(decisions);
                        continue;
                    }
                    Frame::SnapshotUnits(units) => {
                        snapshot_units = units.into_snapshot();
                        continue;
                    }
                    Frame::SnapshotEnd(watermark) => {
                        let status = Status {
                            host_identity: service.host.clone(),
                            cursor: watermark.clone(),
                            clock_floor: 0,
                            clock_lag: false,
                            decisions: std::mem::take(&mut snapshot_decisions),
                        };
                        let data = match delivery::host_status_with_view(
                            &service,
                            &status,
                            false,
                            Some(std::mem::take(&mut snapshot_units)),
                        )
                        .await
                        {
                            Ok(data) => data,
                            Err(failure) => {
                                wire::send(
                                    &mut stream,
                                    Message::ResyncRequired {
                                        id: id.clone(),
                                        reason: failure.message,
                                        earliest_cursor: cursor(watermark),
                                    },
                                )
                                .await?;
                                return Ok(());
                            }
                        };
                        wire::send(
                            &mut stream,
                            Message::SnapshotChunk {
                                id: id.clone(),
                                chunk_index: 0,
                                data,
                            },
                        )
                        .await?;
                        Message::SnapshotEnd {
                            id: id.clone(),
                            watermark: cursor(watermark),
                        }
                    }
                    Frame::CaughtUp(c) | Frame::Checkpoint(c) => Message::CaughtUp {
                        id: id.clone(),
                        cursor: cursor(c),
                    },
                    Frame::Event(event) => {
                        let status = service
                            .status()
                            .await
                            .map_err(|e| io::Error::other(e.message))?;
                        Message::Event {
                            id: id.clone(),
                            cursor: cursor(event.cursor.clone()),
                            entity_kind: if event.kind == "service.stop_requested" {
                                "service"
                            } else {
                                "host"
                            }
                            .into(),
                            entity_id: event.entity_id.clone(),
                            revision: event.revision,
                            event_type: event.kind.clone(),
                            data: delivery::host_status(&service, &status, false)
                                .await
                                .map_err(|failure| io::Error::other(failure.message))?,
                        }
                    }
                    Frame::ResyncRequired => Message::ResyncRequired {
                        id: id.clone(),
                        reason: "subscription bounds exceeded".into(),
                        earliest_cursor: Cursor {
                            generation: service.generation.clone(),
                            seq: 0,
                        },
                    },
                };
                let resync = matches!(message, Message::ResyncRequired { .. });
                if let Err(failure) = wire::send(&mut stream, message).await {
                    wire::send(
                        &mut stream,
                        Message::ResyncRequired {
                            id: id.clone(),
                            reason: failure.to_string(),
                            earliest_cursor: Cursor {
                                generation: service.generation.clone(),
                                seq: 0,
                            },
                        },
                    )
                    .await?;
                    return Ok(());
                }
                if resync {
                    return Ok(());
                }
            }
        }
        _ => return Err(io::Error::other("expected request or subscription")),
    }
    Ok(())
}

enum ReplySink<'a> {
    Multiplexed(
        &'a airship_engine::transport::ChannelResponder,
        &'a airship_engine::transport::DelegatedCaller,
    ),
    Local(&'a mut UnixStream),
    Fanout {
        accepted: &'a tokio::sync::mpsc::Sender<(Message, tokio::sync::oneshot::Sender<()>)>,
        envelope: &'a mut Option<Envelope>,
        host: &'a str,
    },
    Delegated(
        &'a mut airship_engine::transport::AuthenticatedChannel<UnixStream>,
        &'a airship_engine::transport::DelegatedCaller,
    ),
}
impl ReplySink<'_> {
    async fn send(&mut self, message: Message) -> io::Result<()> {
        match self {
            Self::Local(stream) => wire::send(*stream, message).await,
            Self::Fanout {
                accepted,
                envelope: result,
                host,
            } => match message {
                Message::Accepted { .. } => {
                    let (sent, received) = tokio::sync::oneshot::channel();
                    accepted
                        .send((message, sent))
                        .await
                        .map_err(|_| io::Error::other("fan-out observer closed"))?;
                    received.await.map_err(io::Error::other)
                }
                Message::Reply {
                    mut envelope,
                    operation_id,
                    ..
                } => {
                    if let Some(failure) = &mut envelope.error
                        && let Some(operation) = operation_id
                    {
                        if !failure.details.is_object() {
                            failure.details = json!({});
                        }
                        failure.details["operation_id"] = json!(operation.as_str());
                        failure.details["inspect"] = json!(format!(
                            "airship operation show {} --host {}",
                            operation.as_str(),
                            host
                        ));
                    }
                    **result = Some(envelope);
                    Ok(())
                }
                _ => Err(io::Error::other("invalid fan-out response")),
            },
            Self::Multiplexed(channel, request) => channel
                .respond(request, message)
                .await
                .map_err(io::Error::other),
            Self::Delegated(channel, request) => channel
                .respond(request, message)
                .await
                .map_err(io::Error::other),
        }
    }
}

async fn finish(
    service: &Arc<Service>,
    result: ReplyResult,
    id: String,
    command: &str,
    sink: &mut ReplySink<'_>,
) -> io::Result<()> {
    let (envelope, operation_id) = match result {
        Ok(DispatchReply {
            mut data,
            receipt,
            warnings,
            failure,
        }) => {
            if let Some(receipt) = &receipt {
                let sent = sink
                    .send(Message::Accepted {
                        id: id.clone(),
                        operation_id: receipt.operation.clone(),
                        cursor: receipt.cursor.clone(),
                    })
                    .await;
                if receipt.shutdown {
                    service.stop.send_replace(true);
                }
                sent?;
                if let Some(operation) = &receipt.delivery {
                    let armed = delivery::arm(service, operation).await;
                    let worker = service.clone();
                    let operation = operation.clone();
                    let (completed, outcome) = tokio::sync::oneshot::channel();
                    let result = if let Err(failure) = armed {
                        Err(failure)
                    } else {
                        let mut jobs = service.jobs.lock().await;
                        while jobs.try_join_next().is_some() {}
                        jobs.spawn(async move {
                            let _ = completed.send(delivery::run_job(&worker, &operation).await);
                        });
                        drop(jobs);
                        if receipt.delivery_async {
                            Ok(None)
                        } else {
                            outcome.await.map_err(io::Error::other)?.map(Some)
                        }
                    };
                    match result {
                        Ok(None) => {}
                        Ok(Some(result)) => {
                            data = if command == "refresh" {
                                let mut refresh = data.clone();
                                refresh["delivery"] = result;
                                refresh
                            } else {
                                result
                            };
                        }
                        Err(mut failure) => {
                            if !failure.details.is_object() {
                                failure.details = json!({});
                            }
                            failure.details["operation_id"] = json!(receipt.operation.as_str());
                            failure.details["inspect"] = json!(format!(
                                "airship operation show {}",
                                receipt.operation.as_str()
                            ));
                            let envelope =
                                delivery::failure_envelope(command, &service.host, failure);
                            return sink
                                .send(Message::Reply {
                                    id,
                                    exit: envelope.exit_code(),
                                    envelope,
                                    operation_id: Some(receipt.operation.clone()),
                                })
                                .await;
                        }
                    }
                }
                if let Some((unit, key)) = &receipt.policy {
                    airship_engine::observations::request(
                        &service.writer,
                        airship_engine::observations::Request::Policy(
                            airship_engine::observations::policy::Request::Arm {
                                unit: unit.clone(),
                                key: key.clone(),
                            },
                        ),
                    )
                    .await
                    .map_err(io::Error::other)?;
                }
                if let Some(operation) = &receipt.job {
                    let current = units::snapshot(service)
                        .await
                        .map_err(|failure| io::Error::other(failure.message))?;
                    if current
                        .jobs
                        .iter()
                        .any(|job| job.operation == *operation && job.phase == "accepted")
                    {
                        let advanced = airship_engine::units::request(
                            &service.writer,
                            airship_engine::units::Request::JobPhase {
                                operation: operation.clone(),
                                from: "accepted".into(),
                                phase: "ready".into(),
                            },
                        )
                        .await;
                        match advanced {
                            Ok(_) | Err(storage::Error::RevisionChanged) => {}
                            Err(failure) => return Err(io::Error::other(failure)),
                        }
                    }
                    let worker = service.clone();
                    let operation = operation.clone();
                    let (completed, outcome) = tokio::sync::oneshot::channel();
                    let rehydrate_job = matches!(command, "_rehydrate" | "adopt");
                    {
                        let mut jobs = service.jobs.lock().await;
                        while jobs.try_join_next().is_some() {}
                        jobs.spawn(async move {
                            let result = if rehydrate_job {
                                session_cmds::run_job(&worker, &operation).await
                            } else {
                                units::run_job(&worker, &operation).await
                            };
                            let _ = completed.send(result);
                        });
                    }
                    let outcome = outcome.await.map_err(io::Error::other)?;
                    match outcome {
                        Ok(result) => data = result,
                        Err(failure) => {
                            let envelope = Envelope::failure(command, &service.host, failure);
                            return sink
                                .send(Message::Reply {
                                    id,
                                    exit: envelope.exit_code(),
                                    envelope,
                                    operation_id: Some(receipt.operation.clone()),
                                })
                                .await;
                        }
                    }
                }
            }
            let mut envelope = if let Some(failure) = failure {
                let mut envelope = Envelope::failure(command, &service.host, failure);
                envelope.data = data;
                envelope
            } else if command == "doctor" {
                doctor::envelope(&service.host, data)
            } else {
                Envelope::success(command, &service.host, data)
            };
            envelope.warnings.extend(warnings);
            (envelope, receipt.map(|receipt| receipt.operation))
        }
        Err(failure) => {
            let retained = (command == "host approve")
                .then(|| failure.details.get("data").cloned())
                .flatten();
            let mut envelope = delivery::failure_envelope(command, &service.host, failure);
            if let Some(data) = retained {
                envelope.data = data;
            }
            (envelope, None)
        }
    };
    let envelope =
        match wire::validate_content(&serde_json::to_value(&envelope).map_err(io::Error::other)?) {
            Ok(()) => envelope,
            Err(failure) => Envelope::failure(command, &service.host, failure),
        };
    sink.send(Message::Reply {
        id,
        exit: envelope.exit_code(),
        envelope,
        operation_id,
    })
    .await?;
    Ok(())
}

impl Service {
    async fn current_roots(&self) -> Result<Vec<ManagedRoot>, ErrorRecord> {
        self.current_roots_checked(|| async { Ok(()) }).await
    }
    async fn current_roots_checked<F, Fut>(
        &self,
        mut after_read: F,
    ) -> Result<Vec<ManagedRoot>, ErrorRecord>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<(), ErrorRecord>>,
    {
        if let Some(context) = &self.units {
            let mut authority = context.authority.lock().await;
            for _ in 0..3 {
                let DbReply::UnitsRevision(revision) = self
                    .writer
                    .submit(DbRequest::UnitsRevision)
                    .await
                    .map_err(storage_error)?
                else {
                    return Err(error("internal", "unexpected authority revision"));
                };
                if let Some((_, roots)) = authority.as_ref().filter(|(saved, _)| *saved == revision)
                {
                    return Ok(roots.clone());
                }
                let launcher = context.launcher.clone();
                let roots = tokio::task::spawn_blocking(move || launcher.verification_roots())
                    .await
                    .map_err(|failure| error("internal", failure.to_string()))?
                    .map_err(storage_error)?;
                after_read().await?;
                let DbReply::UnitsRevision(after) = self
                    .writer
                    .submit(DbRequest::UnitsRevision)
                    .await
                    .map_err(storage_error)?
                else {
                    return Err(error("internal", "unexpected authority revision"));
                };
                if revision == after {
                    *authority = Some((revision, roots.clone()));
                    return Ok(roots);
                }
            }
            let mut failure = error(
                "service_unavailable",
                "Launch ownership is changing during service reconciliation; retry when the service has a stable snapshot.",
            );
            failure.details = json!({"stage":"reconciliation","reason":"launch_ownership_changing","retryable":true});
            failure.hint = Some("Retry after service reconciliation completes.".into());
            Err(failure)
        } else {
            self.roots
                .read()
                .map(|roots| roots.clone())
                .map_err(|_| error("internal", "launch roots unavailable"))
        }
    }
    async fn status(&self) -> Result<Status, ErrorRecord> {
        delivery::reconcile_all(self).await?;
        match self
            .writer
            .submit(DbRequest::ReadStatus)
            .await
            .map_err(storage_error)?
        {
            DbReply::Status(status) => Ok(status),
            _ => Err(error("internal", "unexpected status reply")),
        }
    }
}

fn flag(invocation: &Invocation, name: &str) -> bool {
    invocation
        .arguments
        .get(name)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}
fn text<'a>(invocation: &'a Invocation, name: &str) -> &'a str {
    invocation
        .arguments
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn read_authorization(caller: &VerifiedCaller) -> Authorization {
    Authorization::public_view(caller)
}

struct Receipt {
    operation: OperationId,
    cursor: Cursor,
    shutdown: bool,
    job: Option<String>,
    policy: Option<(String, String)>,
    delivery: Option<String>,
    delivery_async: bool,
}

type DispatchResult = Result<(Value, Option<Receipt>), ErrorRecord>;
type ReplyResult = Result<DispatchReply, ErrorRecord>;

struct DispatchReply {
    data: Value,
    receipt: Option<Receipt>,
    warnings: Vec<airship_protocol::public::Warning>,
    failure: Option<ErrorRecord>,
}

impl DispatchReply {
    fn from_result(result: DispatchResult) -> ReplyResult {
        match result {
            Ok((data, receipt)) => Ok(Self {
                data,
                receipt,
                warnings: Vec::new(),
                failure: None,
            }),
            Err(failure) if failure.details.get("report").is_some() => Ok(Self {
                data: failure.details["report"].clone(),
                receipt: None,
                warnings: Vec::new(),
                failure: Some(failure),
            }),
            Err(failure) => Err(failure),
        }
    }
}

async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
) -> ReplyResult {
    dispatch_secret(service, caller, invocation, key, input, None).await
}

async fn dispatch_secret(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
    secret_input: Option<airship_protocol::ipc::SecretInput>,
) -> ReplyResult {
    let result = dispatch_inner(service, caller, invocation, key, input, secret_input)
        .await
        .map_err(|mut failure| {
            if failure.code == "caller_unverified"
                && let Some(reason) = caller.unverified_reason()
            {
                failure.message = reason.into();
            }
            failure
        });
    let mut reply = DispatchReply::from_result(result)?;
    if framework_cmds::is_read(invocation.command) {
        let home = service.home.clone();
        let host = service.host.clone();
        let invocation = invocation.clone();
        reply.warnings = tokio::task::spawn_blocking(move || {
            framework_cmds::warnings(&home, &host, &invocation)
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?;
    }
    Ok(reply)
}

async fn dispatch_inner(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
    secret_input: Option<airship_protocol::ipc::SecretInput>,
) -> DispatchResult {
    if input.is_some()
        && invocation.command != CommandId::InternalHostApply
        && invocation.command != CommandId::Evacuate
        && !matches!(
            invocation.command,
            CommandId::Move | CommandId::MoveCheck | CommandId::InternalMoveCheckSource
        )
        && !airship_engine::transport::move_scope::is_host_operation(invocation.command)
    {
        return Err(error(
            "delegation_invalid",
            "command does not accept delegated input",
        ));
    }
    wire::validate_content(
        &serde_json::to_value(invocation).map_err(|e| error("internal", e.to_string()))?,
    )?;
    let invocation = &crate::cli::validate_invocation(invocation)?;
    if invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .is_some_and(|host| host != service.host)
        && !matches!(
            invocation.command,
            CommandId::ConfigGet
                | CommandId::ConfigSet
                | CommandId::ConfigUnset
                | CommandId::ConfigPush
                | CommandId::FrameworkUse
                | CommandId::ProvidersAdd
                | CommandId::ProvidersRm
                | CommandId::ModelsUse
                | CommandId::ModelsCtx
        )
    {
        return Err(error(
            "host_not_found",
            "requested host is not this service",
        ));
    }
    if secret_input.is_some()
        && (!matches!(
            invocation.command,
            CommandId::ProvidersAdd | CommandId::ProvidersKey
        ) || !flag(invocation, "stdin")
            || flag(invocation, "dry_run"))
    {
        return Err(error(
            "bad_args",
            "secret input is only accepted for provider stdin writes",
        ));
    }
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == invocation.command)
        .ok_or_else(|| error("bad_args", "unknown command"))?;
    let operator = flag(invocation, "operator");
    let requires_operator = spec.operator_only
        || operator
        || spec.args.iter().any(|arg| {
            (arg.operator_only
                && invocation
                    .arguments
                    .get(arg.name)
                    .is_some_and(|v| v != &Value::Bool(false)))
                || arg
                    .operator_only_values
                    .contains(&text(invocation, arg.name))
        });
    let _authority_guard = if matches!(
        invocation.command,
        CommandId::Ask | CommandId::Answer | CommandId::ServiceStop
    ) && let Some(context) = &service.units
    {
        Some(context.gate.lock().await)
    } else {
        None
    };
    if matches!(caller.principal(), Principal::MoveJob { .. }) {
        caller
            .revalidate(
                &NativeProcessInspector,
                &scope(&service.host, service.uid, &[]),
            )
            .map_err(|e| error(e.code(), e.to_string()))?;
        return Box::pin(moves::host_operation(service, caller, invocation, input)).await;
    }
    let delegated = matches!(
        caller.verification_evidence(),
        identity::VerificationEvidence::Delegated(_)
    );
    if caller.verified()
        || requires_operator
        || matches!(
            invocation.command,
            CommandId::OperationShow | CommandId::OperationLs
        )
    {
        if delegated {
            caller
                .revalidate(
                    &NativeProcessInspector,
                    &scope(&service.host, service.uid, &[]),
                )
                .map_err(|e| error(e.code(), e.to_string()))?;
        } else {
            caller
                .revalidate_with_helpers(
                    &NativeProcessInspector,
                    &scope(&service.host, service.uid, &service.current_roots().await?),
                    &framework::roots(service).await?,
                )
                .map_err(|e| error(e.code(), e.to_string()))?;
        }
    }
    if matches!(caller.principal(), Principal::Helper { .. }) {
        let target = if invocation.command == CommandId::Send {
            let name = text(invocation, "target");
            let name = name
                .strip_prefix(&format!("{}:", service.host))
                .unwrap_or(name);
            airship_engine::units::resolve_target(&units::snapshot(service).await?.units, name)
                .filter(|unit| unit.closed.is_none())
                .map(|unit| unit.id.clone())
        } else {
            None
        };
        airship_engine::operations::authorize_callback(caller, invocation, target.as_deref())
            .map_err(storage_error)?;
    }
    let policy_revision = framework::policy(service).await?;
    if requires_operator {
        external(caller)?;
    }
    if spec.operator_flag
        && !operator
        && (invocation.command != CommandId::Dialog || requires_operator)
    {
        return Err(error(
            if matches!(
                invocation.command,
                CommandId::Answer | CommandId::DecisionsResolve | CommandId::Dialog
            ) {
                "operator_flag_required"
            } else {
                "operator_only"
            },
            "--operator is required",
        ));
    }
    let mutation = matches!(
        invocation.command,
        CommandId::CheckpointCapture
            | CommandId::CheckpointSync
            | CommandId::CheckpointRestore
            | CommandId::Init
            | CommandId::InternalHostApply
            | CommandId::Uninstall
            | CommandId::HostAdd
            | CommandId::HostSet
            | CommandId::HostRm
            | CommandId::HostPropose
            | CommandId::HostApprove
            | CommandId::HostDeploy
            | CommandId::ConfigSet
            | CommandId::ConfigUnset
            | CommandId::ConfigPush
            | CommandId::FrameworkUse
            | CommandId::FrameworkNew
            | CommandId::FrameworkEject
            | CommandId::Ask
            | CommandId::ServerEnsure
            | CommandId::ServerRehost
            | CommandId::SkillInstall
            | CommandId::Tour
            | CommandId::MobileServe
            | CommandId::RepoTrust
            | CommandId::RepoUntrust
            | CommandId::ServiceStop
            | CommandId::Answer
            | CommandId::Start
            | CommandId::Lane
            | CommandId::Stop
            | CommandId::Restart
            | CommandId::Close
            | CommandId::Rename
            | CommandId::Tick
            | CommandId::Reap
            | CommandId::LaneStop
            | CommandId::LaneReap
            | CommandId::HistoryResume
            | CommandId::Refresh
            | CommandId::InternalClear
            | CommandId::InternalRehydrate
            | CommandId::Auto
            | CommandId::Release
            | CommandId::HistoryForget
            | CommandId::Hook
            | CommandId::Set
            | CommandId::ProvidersAdd
            | CommandId::ProvidersKey
            | CommandId::ProvidersRm
            | CommandId::ModelsUse
            | CommandId::ModelsCtx
            | CommandId::InternalProviderExec
            | CommandId::RuntimesSignIn
            | CommandId::InternalSignIn
            | CommandId::Send
            | CommandId::QueueEdit
            | CommandId::QueueCancel
            | CommandId::QueueReorder
            | CommandId::DecisionsResolve
            | CommandId::Interrupt
    ) || spec.effect_for(&invocation.arguments) != spec.effects;
    let upgrade_resume = service
        .upgrade_maintenance
        .load(std::sync::atomic::Ordering::Acquire)
        && ((invocation.command == CommandId::HostDeploy
            && text(invocation, "id") == service.host)
            || (invocation.command == CommandId::InternalHostApply
                && input
                    .and_then(|body| serde_json::from_str::<Value>(body).ok())
                    .is_some_and(|body| {
                        body["schema"] == "airship/host-upgrade/v1" && body["phase"] == "finish"
                    })));
    if mutation
        && !upgrade_resume
        && !(service.maintenance_owner
            && matches!(
                invocation.command,
                CommandId::Uninstall | CommandId::InternalHostApply
            ))
        && !(service
            .identity_maintenance
            .load(std::sync::atomic::Ordering::Acquire)
            && matches!(invocation.command, CommandId::Init | CommandId::HostAdd))
        && service
            .maintenance
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(error(
            "busy",
            "installation maintenance has stopped mutation admission",
        ));
    }
    if mutation {
        if delegated {
            caller
                .admit_privileged_mutation(
                    &NativeProcessInspector,
                    &scope(&service.host, service.uid, &[]),
                )
                .map_err(|e| error(e.code(), e.to_string()))?;
        } else {
            caller
                .admit_with_helpers(
                    &NativeProcessInspector,
                    &scope(&service.host, service.uid, &service.current_roots().await?),
                    &framework::roots(service).await?,
                )
                .map_err(|e| error(e.code(), e.to_string()))?;
        }
    }
    if matches!(
        invocation.command,
        CommandId::CheckpointLs
            | CommandId::CheckpointCapture
            | CommandId::CheckpointSync
            | CommandId::CheckpointRestore
            | CommandId::InternalCheckpointExport
    ) {
        return checkpoints::dispatch(service, caller, invocation).await;
    }
    if invocation.command == CommandId::InternalHostApply {
        return config::apply_host(service, caller, invocation, key, input).await;
    }
    if matches!(
        invocation.command,
        CommandId::ServerStatus
            | CommandId::ServerEnsure
            | CommandId::ServerRehost
            | CommandId::SkillInstall
            | CommandId::Tour
            | CommandId::MobileServe
    ) {
        return server_cmds::dispatch(service, caller, invocation).await;
    }
    if invocation.command == CommandId::Uninstall {
        return install::uninstall(service, caller, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::RepoLs | CommandId::RepoTrust | CommandId::RepoUntrust
    ) {
        return repo_cmds::dispatch(service, caller, invocation).await;
    }
    if invocation.command == CommandId::Folders {
        return repo_cmds::folders(service, invocation).await;
    }
    if invocation.command == CommandId::Init {
        return install::dispatch(service, caller, invocation).await;
    }
    if invocation.command == CommandId::InternalRehydrate
        && matches!(caller.principal(), Principal::Unit { .. })
    {
        return runners::dispatch(service, caller, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::Adopt
            | CommandId::Rename
            | CommandId::Auto
            | CommandId::Release
            | CommandId::HistoryForget
            | CommandId::HistoryResume
            | CommandId::Refresh
            | CommandId::InternalClear
            | CommandId::InternalRehydrate
            | CommandId::Tick
            | CommandId::Reap
            | CommandId::LaneLs
            | CommandId::LaneStop
            | CommandId::LaneReap
    ) {
        return session_cmds::dispatch(service, caller, invocation, key).await;
    }
    if invocation.command == CommandId::LaneRun {
        return lane_run::dispatch(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::Start
            | CommandId::Lane
            | CommandId::Stop
            | CommandId::Restart
            | CommandId::Close
            | CommandId::Ls
            | CommandId::Show
            | CommandId::HistoryLs
    ) {
        return units::dispatch(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::Exec
            | CommandId::InternalFinish
            | CommandId::InternalRehydrate
            | CommandId::InternalProviderExec
    ) {
        return runners::dispatch(service, caller, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::ProvidersKey
            | CommandId::ProvidersLs
            | CommandId::ProvidersModels
            | CommandId::ProvidersAdd
            | CommandId::ProvidersRm
            | CommandId::ProvidersTest
    ) {
        return runtime_cmds::providers(service, caller, invocation, key, secret_input).await;
    }
    if matches!(
        invocation.command,
        CommandId::Peek | CommandId::Wait | CommandId::Attach
    ) {
        return terminal::dispatch(service, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::ModelsUse | CommandId::ModelsCtx
    ) {
        return runtime_cmds::model_write(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::RuntimesSignInStatus | CommandId::RuntimesSignIn | CommandId::InternalSignIn
    ) {
        return runtime_cmds::sign_in(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::RuntimesLs | CommandId::ModelsLs
    ) {
        return runtime_cmds::runtime_reads(service, invocation).await;
    }
    if invocation.command == CommandId::UnitCommands {
        return runtime_cmds::unit_commands(service, invocation).await;
    }
    if invocation.command == CommandId::ModelsDefaults {
        return runtime_cmds::dispatch(service).await;
    }
    if matches!(invocation.command, CommandId::Search | CommandId::Usage)
        || invocation.command == CommandId::Transcript
            && (!text(invocation, "session").is_empty() || !text(invocation, "around").is_empty())
    {
        return sessions::dispatch(service, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::Send
            | CommandId::QueueLs
            | CommandId::QueueEdit
            | CommandId::QueueCancel
            | CommandId::QueueReorder
            | CommandId::Answer
            | CommandId::DecisionsLs
            | CommandId::DecisionsGet
            | CommandId::DecisionsResolve
            | CommandId::Transcript
            | CommandId::Dialog
            | CommandId::Interrupt
    ) {
        return delivery::dispatch(service, caller, invocation, key).await;
    }
    if invocation.command == CommandId::Set {
        return observations::policy::queue(service, caller, invocation, key).await;
    }
    if invocation.command == CommandId::Hook {
        return observations::hook(service, caller, invocation)
            .await
            .inspect_err(|failure| {
                crate::redacted::record(crate::redacted::RuntimeFailure::Hook, failure);
            });
    }
    if matches!(
        invocation.command,
        CommandId::ConfigSet
            | CommandId::ConfigUnset
            | CommandId::ConfigPush
            | CommandId::HostAdd
            | CommandId::HostSet
            | CommandId::HostRm
    ) {
        return config::dispatch(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::TiersLs
            | CommandId::RoleLs
            | CommandId::FrameworkLs
            | CommandId::FrameworkShow
            | CommandId::FrameworkDescribe
            | CommandId::FrameworkUse
            | CommandId::FrameworkNew
            | CommandId::FrameworkEject
            | CommandId::FrameworkDiff
            | CommandId::FrameworkValidate
            | CommandId::FrameworkSettings
    ) {
        return framework_cmds::dispatch(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::Move
            | CommandId::MoveCheck
            | CommandId::MoveLs
            | CommandId::MoveShow
            | CommandId::MoveWait
            | CommandId::MoveResume
            | CommandId::MoveCancel
            | CommandId::MoveRollback
            | CommandId::Evacuate
            | CommandId::InternalMoveShow
            | CommandId::InternalMoveUnits
            | CommandId::InternalMoveCheckSource
    ) {
        return Box::pin(moves::dispatch(service, caller, invocation, key, input)).await;
    }
    if invocation.command == CommandId::Doctor {
        return doctor::dispatch(service, caller, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::HostSetupPrompt
            | CommandId::HostPermissions
            | CommandId::HostCheck
            | CommandId::HostPropose
            | CommandId::HostApprove
            | CommandId::HostDeploy
    ) {
        return host_cmds::dispatch(service, caller, invocation, key).await;
    }
    if invocation.command == CommandId::HostShow {
        return config::show(service, invocation).await;
    }
    let result = match invocation.command {
        CommandId::ConfigGet | CommandId::ConfigValidate | CommandId::HostLs => {
            let home = service.home.clone();
            let invocation = invocation.clone();
            tokio::task::spawn_blocking(move || {
                if invocation.command == CommandId::ConfigValidate {
                    return Ok(airship_engine::config::document::validation(&home));
                }
                let document = airship_engine::config::document::Document::load(&home)?;
                let operator = std::env::var("USER").unwrap_or_default();
                if invocation.command == CommandId::HostLs {
                    airship_engine::config::document::host_list(&document, &operator, &home)
                } else {
                    document.get(
                        invocation.arguments.get("key").and_then(Value::as_str),
                        invocation.options.get("host").and_then(Value::as_str),
                        flag(&invocation, "resolved"),
                        &operator,
                        &home,
                    )
                }
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))??
        }
        CommandId::Status => {
            session_cmds::watched_notifications(service).await?;
            if invocation.options.get("client").and_then(Value::as_str) == Some("app") {
                airship_engine::notifications::request(
                    &service.writer,
                    airship_engine::notifications::Request::AppSeen,
                )
                .await
                .map_err(storage_error)?;
            }
            let status = service.status().await?;
            json!({"hosts": [delivery::host_status(service, &status, flag(invocation, "brief")).await?]})
        }
        CommandId::Whoami => public_whoami(caller, &service.host)?,
        CommandId::Guide => server_cmds::guide(service, caller, invocation)?,
        CommandId::Ask => {
            if caller.restrictions().oneshot {
                return Err(error("lane_cannot_ask", "oneshot units cannot ask"));
            }
            if caller.restrictions().read_only {
                return Err(error("operator_only", "read-only caller cannot ask"));
            }
            let label = text(invocation, "as_");
            if matches!(caller.principal(), Principal::External { .. }) && label.is_empty() {
                return Err(error("as_required", "external ask requires --as"));
            }
            let asker = match caller.principal() {
                Principal::Helper { .. } => {
                    let scope =
                        airship_engine::operations::authorize_callback(caller, invocation, None)
                            .map_err(storage_error)?;
                    if let Some(served) = &scope.served {
                        Asker::Unit {
                            unit: served.unit_id.clone(),
                        }
                    } else {
                        Asker::External {
                            label: scope.framework_label.clone(),
                            caller_host: service.host.clone(),
                            via_unit: None,
                        }
                    }
                }
                Principal::External { origin_host, .. } => Asker::External {
                    label: label.into(),
                    caller_host: origin_host.clone(),
                    via_unit: None,
                },
                Principal::Unit { unit_id, .. } => {
                    let unit = units::snapshot(service)
                        .await?
                        .units
                        .into_iter()
                        .find(|unit| unit.id == *unit_id && unit.closed.is_none())
                        .ok_or_else(|| error("caller_unverified", "unit unavailable"))?;
                    if unit.spec.oneshot {
                        return Err(error("lane_cannot_ask", "oneshot units cannot ask"));
                    }
                    if unit.spec.capabilities.contains("inbox") {
                        Asker::Unit {
                            unit: unit_id.clone(),
                        }
                    } else if label.is_empty() {
                        return Err(error("as_required", "ask without inbox requires --as"));
                    } else {
                        Asker::External {
                            label: label.into(),
                            caller_host: service.host.clone(),
                            via_unit: Some(unit_id.clone()),
                        }
                    }
                }
                _ => {
                    return Err(error(
                        "operator_only",
                        "--as requires verified external caller",
                    ));
                }
            };
            let authorization = Authorization::for_caller(caller, false, Some(label))
                .map_err(storage_error)?
                .at_policy(policy_revision);
            let key = key.ok_or_else(|| error("invalid_value", "mutation requires request key"))?;
            let input = DecisionInput {
                action: None,
                asker,
                question: text(invocation, "question").into(),
                recommendation: text(invocation, "rec").into(),
                context: text(invocation, "context").into(),
                options: invocation
                    .arguments
                    .get("option")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
            };
            let request = CreateDecision {
                authorization,
                generation: service.generation.clone(),
                key: RequestKey {
                    random: key.random,
                    issued_at: key.issued_at,
                },
                expected_policy_revision: policy_revision,
                input,
            };
            if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
                service
                    .writer
                    .submit(DbRequest::ValidateDecision(request))
                    .await
                    .map_err(storage_error)?;
                return Ok((
                    json!({"dry_run": true, "validated": true, "command": "ask"}),
                    None,
                ));
            }
            let reply = service
                .writer
                .submit(DbRequest::CreateDecision(request))
                .await
                .map_err(storage_error)?;
            let DbReply::Committed(receipt) = reply else {
                return Err(error("internal", "unexpected decision reply"));
            };
            let operation = OperationId::try_from(receipt.operation_id.clone())
                .map_err(|e| error("internal", e.to_string()))?;
            return Ok((
                json!({"decision": delivery::public_decision(service, &receipt.result).await?,"delivery":receipt.result.delivery,"hint":if receipt.result.delivery=="poll" {format!("airship decisions get {} --wait 3600",receipt.result.id)}else{format!("the answer arrives as a message starting with [answer {}]",receipt.result.id)}}),
                Some(Receipt {
                    operation,
                    cursor: cursor(receipt.cursor),
                    shutdown: false,
                    job: None,
                    policy: None,
                    delivery: None,
                    delivery_async: false,
                }),
            ));
        }
        CommandId::ServiceStop => {
            let key = key.ok_or_else(|| error("invalid_value", "mutation requires request key"))?;
            let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
            let reply = service
                .writer
                .submit(DbRequest::ServiceStop(storage::ServiceStop {
                    authorization: Authorization::for_caller(caller, true, None)
                        .map_err(storage_error)?
                        .at_policy(policy_revision),
                    generation: service.generation.clone(),
                    key: RequestKey {
                        random: key.random,
                        issued_at: key.issued_at,
                    },
                    dry_run,
                }))
                .await
                .map_err(storage_error)?;
            let DbReply::ServiceStopped { receipt, shutdown } = reply else {
                return Err(error("internal", "unexpected stop reply"));
            };
            if dry_run {
                return Ok((
                    json!({"dry_run": true, "validated": true, "command": "service stop", "would_stop": true, "generation": service.generation}),
                    None,
                ));
            }
            let receipt = receipt.ok_or_else(|| error("internal", "missing stop receipt"))?;
            let operation = OperationId::try_from(receipt.operation_id)
                .map_err(|e| error("internal", e.to_string()))?;
            return Ok((
                receipt.result,
                Some(Receipt {
                    operation,
                    cursor: cursor(receipt.cursor),
                    shutdown,
                    job: None,
                    policy: None,
                    delivery: None,
                    delivery_async: false,
                }),
            ));
        }
        CommandId::OperationShow => {
            let authorization =
                Authorization::for_caller(caller, operator, None).map_err(storage_error)?;
            let reply = service
                .writer
                .submit(DbRequest::LookupOperation {
                    authorization,
                    operation_id: text(invocation, "operation_id").into(),
                })
                .await
                .map_err(storage_error)?;
            let DbReply::Operation(operation) = reply else {
                return Err(error("internal", "unexpected operation reply"));
            };
            json!({"operation": public_operation(operation)?})
        }
        CommandId::OperationLs => {
            let authorization =
                Authorization::for_caller(caller, operator, None).map_err(storage_error)?;
            let state = match text(invocation, "state") {
                "all" => OperationState::All,
                "running" => OperationState::Running,
                _ => OperationState::Unknown,
            };
            let unit = text(invocation, "unit");
            let reply = service
                .writer
                .submit(DbRequest::ListOperations {
                    authorization,
                    state,
                    unit: (!unit.is_empty()).then(|| unit.into()),
                })
                .await
                .map_err(storage_error)?;
            let DbReply::Operations(operations) = reply else {
                return Err(error("internal", "unexpected operation list reply"));
            };
            json!({"operations": operations.into_iter().map(public_operation).collect::<Result<Vec<_>, _>>()?, "state": text(invocation, "state")})
        }
        _ => return Err(ErrorRecord::not_implemented(invocation.command.wire())),
    };
    Ok((result, None))
}

pub fn public_decision(decision: &Decision) -> Value {
    airship_engine::delivery::decision_public(decision, now(), None)
}

fn public_operation(operation: Operation) -> Result<Value, ErrorRecord> {
    let stored = operation
        .result
        .as_deref()
        .map(serde_json::from_str::<Value>)
        .transpose()
        .map_err(|failure| error("internal", failure.to_string()))?;
    let (command, result) = match stored {
        Some(value) if value.get("command").and_then(Value::as_str) == Some("service stop") => {
            let receipt: storage::StopReceipt = serde_json::from_value(value)
                .map_err(|failure| error("internal", failure.to_string()))?;
            ("service stop", Some(receipt.result))
        }
        Some(value)
            if value
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|command| {
                    [
                        "config set",
                        "config unset",
                        "config push",
                        "host add",
                        "host set",
                        "host rm",
                    ]
                    .contains(&command)
                }) =>
        {
            return Ok(
                json!({"id":operation.id,"command":value["command"],"phase":operation.phase,"outcome":operation.outcome,"result":value["result"],"created_at":operation.created_at,"updated_at":operation.updated_at}),
            );
        }
        Some(value)
            if value
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|command| {
                    [
                        "adopt",
                        "start",
                        "stop",
                        "restart",
                        "close",
                        "rename",
                        "auto",
                        "release",
                        "history forget",
                        "refresh",
                        "_rehydrate",
                    ]
                    .contains(&command)
                }) =>
        {
            let command = value["command"].as_str().unwrap_or("start").to_owned();
            return Ok(
                json!({"id":operation.id,"command":command,"phase":operation.phase,"outcome":operation.outcome,"result":value["result"],"error":value["error"],"created_at":operation.created_at,"updated_at":operation.updated_at}),
            );
        }
        Some(value)
            if value.get("decision").is_some()
                || value.get("unit").is_some()
                || value.get("answered").is_some() =>
        {
            return Ok(
                json!({"id":operation.id,"phase":operation.phase,"outcome":operation.outcome,"result":value,"created_at":operation.created_at,"updated_at":operation.updated_at}),
            );
        }
        Some(value) => {
            let receipt: storage::CommitReceipt = serde_json::from_value(value)
                .map_err(|failure| error("internal", failure.to_string()))?;
            (
                "ask",
                Some(json!({"decision": public_decision(&receipt.result)})),
            )
        }
        None => ("ask", None),
    };
    Ok(
        json!({"id": operation.id, "command": command, "phase": operation.phase, "outcome": operation.outcome, "result": result, "created_at": operation.created_at, "updated_at": operation.updated_at}),
    )
}

pub fn empty_host(host: &str, decisions: Vec<Value>, brief: bool) -> Value {
    let mut data = json!({"id": host, "reachable": true, "capacity": {"slots": 0, "used": 0, "available": 0}, "metrics": {}});
    if !brief {
        data["units"] = json!([]);
        data["decisions"] = json!(decisions);
    }
    data
}

pub(crate) fn bound_status(data: &Value) -> Result<(), ErrorRecord> {
    if serde_json::to_vec(data)
        .map_err(|failure| error("internal", failure.to_string()))?
        .len()
        > 256 * 1024
    {
        let mut failure = error("store_busy", "status host frame exceeds 256 KiB");
        failure.hint = Some("airship status --brief".into());
        return Err(failure);
    }
    Ok(())
}

fn host_status(status: &Status, brief: bool) -> Value {
    empty_host(
        &status.host_identity,
        status
            .decisions
            .iter()
            .filter(|decision| {
                matches!(
                    decision.status.as_str(),
                    "open" | "moving" | "delivery_unknown"
                )
            })
            .map(public_decision)
            .collect(),
        brief,
    )
}

pub fn now() -> u64 {
    SystemClock.now()
}

fn public_whoami(caller: &VerifiedCaller, host: &str) -> Result<Value, ErrorRecord> {
    let external = matches!(caller.principal(), Principal::External { .. });
    let verified = caller.verified();
    let unit = match caller.principal() {
        Principal::Unit { unit_id, .. } => Some(unit_id.clone()),
        _ => None,
    };
    let remote_helper = matches!(caller.principal(), Principal::Helper { .. })
        && matches!(
            caller.verification_evidence(),
            identity::VerificationEvidence::Delegated(_)
        );
    let may_ask = verified
        && !caller.restrictions().read_only
        && !caller.restrictions().oneshot
        && caller
            .restrictions()
            .capabilities
            .as_ref()
            .is_none_or(|caps| caps.contains("ask"));
    let mut value = serde_json::to_value(Whoami {
        caller: Caller {
            kind: if unit.is_some() { "unit" } else { "external" }.into(),
            verified,
            host: host.into(),
            unit,
            source: if verified { "ancestry" } else { "none" }.into(),
            client: "cli".into(),
        },
        may: CallerMay {
            ask: may_ask && !remote_helper,
            ask_as: external,
            answer: external,
            start: external,
            send: verified
                && !remote_helper
                && !caller.restrictions().read_only
                && caller
                    .callback_scope()
                    .is_none_or(|scope| scope.served.is_some()),
            move_unit: external,
            change_permissions: external,
        },
    })
    .map_err(|e| error("internal", e.to_string()))?;
    if let Principal::Helper { job_id } = caller.principal() {
        value["callback"] = json!({"job_id":job_id,"scope":caller.callback_scope()});
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    #[test]
    fn shutdown_drains_jobs_submitted_by_the_periodic_worker()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let jobs = Arc::new(tokio::sync::Mutex::new(JoinSet::new()));
            let finished = Arc::new(AtomicBool::new(false));
            let worker_jobs = jobs.clone();
            let worker_finished = finished.clone();
            let mut periodic = tokio::spawn(async move {
                tokio::task::yield_now().await;
                worker_jobs.lock().await.spawn(async move {
                    tokio::task::yield_now().await;
                    worker_finished.store(true, Ordering::Release);
                });
            });
            tokio::time::timeout(
                Duration::from_secs(1),
                drain(&mut JoinSet::new(), &jobs, &mut periodic),
            )
            .await?;
            assert!(finished.load(Ordering::Acquire));
            Ok::<_, Box<dyn std::error::Error>>(())
        })
    }

    #[test]
    fn failed_report_retains_data_and_error() -> Result<(), Box<dyn std::error::Error>> {
        let mut failure = super::error("framework_checks_failed", "invalid framework");
        failure.details = serde_json::json!({"report":{"verdict":"fail","checks":[]}});
        let reply = super::DispatchReply::from_result(Err(failure))
            .map_err(|failure| std::io::Error::other(failure.message))?;
        assert_eq!(reply.data["verdict"], "fail");
        assert_eq!(reply.failure.ok_or("missing error")?.kind.code(), 14);
        assert!(reply.receipt.is_none());
        Ok(())
    }

    use super::*;

    #[test]
    fn unverified_public_identity_has_no_mutation_or_inspection_rights()
    -> Result<(), Box<dyn std::error::Error>> {
        let caller = identity::verify_local(
            PeerCredentials {
                uid: 42,
                gid: 42,
                pid: None,
            },
            &NativeProcessInspector,
            &scope("host-test", 42, &[]),
        )?;
        let public =
            public_whoami(&caller, "host-test").map_err(|error| io::Error::other(error.message))?;
        assert_eq!(public["caller"]["kind"], "external");
        assert_eq!(public["caller"]["verified"], false);
        assert!(
            public["may"]
                .as_object()
                .is_some_and(|rights| rights.values().all(|right| right == false))
        );
        assert_eq!(
            external(&caller).err().map(|error| error.code),
            Some("caller_unverified".into())
        );
        assert!(Authorization::for_caller(&caller, false, None).is_err());
        Ok(())
    }

    #[test]
    fn wire_validation_normalizes_defaults_and_refuses_authority_options()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut invocation = Invocation {
            command: CommandId::OperationLs,
            arguments: Default::default(),
            options: Default::default(),
        };
        let normalized = crate::cli::validate_invocation(&invocation)
            .map_err(|error| io::Error::other(error.message))?;
        assert_eq!(normalized.arguments.get("state"), Some(&json!("unknown")));
        invocation
            .options
            .insert("caller".into(), json!({"kind":"external"}));
        assert!(crate::cli::validate_invocation(&invocation).is_err());
        Ok(())
    }
    use airship_engine::host::process::{BoundaryProcess, ProcessSnapshot};
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::path::PathBuf;

    struct Incomplete;
    impl ProcessInspector for Incomplete {
        fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
            NativeProcessInspector.inspect(pid)
        }
        fn inspect_boundary(&self, _pid: u32) -> io::Result<BoundaryProcess> {
            Err(io::Error::other("incomplete fixture provenance"))
        }
    }

    struct Ssh;
    impl ProcessInspector for Ssh {
        fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
            let mut process = NativeProcessInspector.inspect(pid)?;
            if pid == std::process::id() {
                process.executable = Some("/usr/sbin/sshd".into());
            }
            Ok(process)
        }
        fn inspect_boundary(&self, pid: u32) -> io::Result<BoundaryProcess> {
            let mut process = NativeProcessInspector.inspect_boundary(pid)?;
            if pid == std::process::id() {
                process.executable = Some("/usr/sbin/sshd".into());
            }
            Ok(process)
        }
    }

    fn fingerprint(path: &Path) -> io::Result<u64> {
        fn visit(path: &Path, hash: &mut DefaultHasher) -> io::Result<()> {
            let metadata = std::fs::symlink_metadata(path)?;
            path.hash(hash);
            metadata.mode().hash(hash);
            if metadata.is_file() {
                std::fs::read(path)?.hash(hash);
            } else if metadata.is_dir() {
                let mut entries = std::fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
                entries.sort_by_key(|entry| entry.file_name());
                for entry in entries {
                    visit(&entry.path(), hash)?;
                }
            }
            Ok(())
        }
        let mut hash = DefaultHasher::new();
        visit(path, &mut hash)?;
        Ok(hash.finish())
    }

    #[test]
    #[ignore = "requires contained service fixture"]
    fn contained_admission_and_stale_launch() -> Result<(), Box<dyn std::error::Error>> {
        let root = PathBuf::from(std::env::var_os("AIRSHIP_HOME").ok_or("fixture missing")?);
        if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
            || !root.join("service-contained").is_file()
        {
            return Err("contained service fixture required".into());
        }
        let home = root.join("admission");
        let before = fingerprint(&root)?;
        let failure = admit_run(&home, "local", &Incomplete)
            .err()
            .ok_or("unverified admitted")?;
        assert_eq!(failure.code, "caller_unverified");
        assert_eq!(fingerprint(&root)?, before);
        let failure = admit_run(&home, "local", &Ssh)
            .err()
            .ok_or("SSH admitted")?;
        assert_eq!(failure.code, "caller_unverified");
        assert_eq!(fingerprint(&root)?, before);
        let own = NativeProcessInspector.inspect(std::process::id())?;
        let paths = Paths::resolve(&home, own.identity.uid)?;
        let writer = Writer::open(
            paths.clone(),
            "local".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?;
        framework::contained_policies(&writer, &paths)?;
        let managed = ManagedRoot {
            process: own.identity.clone(),
            unit_id: "fixture-unit".into(),
            launch_id: "fixture-launch".into(),
            restrictions: Default::default(),
            known_descendants: Vec::new(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(writer.submit(DbRequest::RegisterLaunchRoot(
            storage::LaunchRoot::from_managed(&managed, own.gid, now()),
        )))?;
        drop(writer);
        let before = fingerprint(&root)?;
        let failure = admit_run(&home, "local", &NativeProcessInspector)
            .err()
            .ok_or("managed admitted")?;
        assert_eq!(failure.code, "operator_only");
        assert_eq!(fingerprint(&root)?, before);
        let failure = admit_run(&home, "local", &Incomplete)
            .err()
            .ok_or("unverified admitted")?;
        assert_eq!(failure.code, "caller_unverified");
        assert_eq!(fingerprint(&root)?, before);
        let original = managed.clone();
        let mut replacement = managed;
        replacement.launch_id = "replacement-launch".into();
        let writer = Writer::open(
            paths,
            "local".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?;
        let (stop, _) = watch::channel(false);
        let service = Service {
            writer: Arc::new(writer),
            home: home.clone(),
            host: "local".into(),
            uid: own.identity.uid,
            roots: Arc::new(std::sync::RwLock::new(vec![replacement])),
            units: None,
            generation: "fixture-generation".into(),
            stop,
            ingress: Arc::new(Semaphore::new(1024)),
            jobs: tokio::sync::Mutex::new(JoinSet::new()),
            tick_gate: tokio::sync::Mutex::new(()),
            maintenance: std::sync::atomic::AtomicBool::new(false),
            maintenance_owner: false,
            identity_maintenance: std::sync::atomic::AtomicBool::new(false),
            upgrade_maintenance: std::sync::atomic::AtomicBool::new(false),
            config_retry: std::sync::atomic::AtomicBool::new(false),
            uninstall: std::sync::Mutex::new(None),
        };
        let cursor_before = runtime
            .block_on(service.status())
            .map_err(|failure| io::Error::other(failure.message))?
            .cursor;
        for command in [
            CommandId::Start,
            CommandId::Stop,
            CommandId::Restart,
            CommandId::Close,
        ] {
            let mut caller = identity::verify_local(
                PeerCredentials {
                    uid: own.identity.uid,
                    gid: own.gid,
                    pid: Some(own.identity.pid),
                },
                &NativeProcessInspector,
                &scope(
                    "local",
                    own.identity.uid,
                    &service.roots.read().map_err(|_| "roots")?,
                ),
            )?;
            caller.narrow(&identity::CallerHints {
                restrictions: identity::Restrictions {
                    read_only: true,
                    ..Default::default()
                },
                ..Default::default()
            });
            let invocation = Invocation {
                command,
                arguments: if command == CommandId::Start {
                    Default::default()
                } else {
                    json!({"target":"fixture"})
                        .as_object()
                        .ok_or("arguments")?
                        .clone()
                },
                options: Default::default(),
            };
            let failure = runtime
                .block_on(dispatch(&service, &mut caller, &invocation, None, None))
                .err()
                .ok_or("read-only unit mutation admitted")?;
            assert_eq!(failure.code, "operator_only");
        }
        assert_eq!(
            runtime
                .block_on(service.status())
                .map_err(|failure| io::Error::other(failure.message))?
                .cursor,
            cursor_before
        );
        for command in [CommandId::OperationShow, CommandId::OperationLs] {
            let mut caller = identity::verify_local(
                PeerCredentials {
                    uid: own.identity.uid,
                    gid: own.gid,
                    pid: Some(own.identity.pid),
                },
                &NativeProcessInspector,
                &scope("local", own.identity.uid, std::slice::from_ref(&original)),
            )?;
            let arguments = if command == CommandId::OperationShow {
                json!({"operation_id":"op-00000000000000000000000000000000"})
            } else {
                json!({"state":"all"})
            };
            let invocation = Invocation {
                command,
                arguments: arguments.as_object().ok_or("arguments")?.clone(),
                options: Default::default(),
            };
            let failure = runtime
                .block_on(dispatch(&service, &mut caller, &invocation, None, None))
                .err()
                .ok_or("stale launch admitted")?;
            assert_eq!(failure.code, "caller_unverified");
        }
        drop(service);
        std::fs::write(
            root.join("service-tests.receipt"),
            b"admission and stale launch denied",
        )?;
        Ok(())
    }
}
