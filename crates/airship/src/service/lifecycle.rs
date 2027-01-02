use super::*;
use tokio::time::{Instant, sleep_until, timeout_at};

const CONNECTIONS: usize = 32;
const TURNS: usize = 64;
const REFUSALS: usize = 8;

#[derive(Clone)]
pub(super) struct Control(Arc<std::sync::Mutex<Option<tokio::sync::OwnedSemaphorePermit>>>);
impl Control {
    pub(super) fn release(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
    pub(super) fn held(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }
}

pub(super) struct Admission {
    control: Control,
    turns: Arc<Semaphore>,
    turn: Option<tokio::sync::OwnedSemaphorePermit>,
}
impl Admission {
    pub(super) fn new(control: tokio::sync::OwnedSemaphorePermit, turns: Arc<Semaphore>) -> Self {
        Self {
            control: Control(Arc::new(std::sync::Mutex::new(Some(control)))),
            turns,
            turn: None,
        }
    }
    pub(super) fn control(&self) -> Control {
        self.control.clone()
    }
    pub(super) fn hold(&mut self, invocation: &Invocation) -> Result<(), ErrorRecord> {
        if !matches!(
            invocation.command,
            CommandId::Exec | CommandId::InternalRehydrate
        ) || invocation.options.get("dry_run") == Some(&Value::Bool(true))
        {
            return Ok(());
        }
        let permit = self.turns.clone().try_acquire_owned().map_err(|_| {
            let mut failure = error(
                "busy",
                format!("{TURNS} runner turns are already open on this host; retry when one ends"),
            );
            failure.details = json!({"retryable":true,"retry_after_s":5});
            failure
        })?;
        self.turn = Some(permit);
        drop(self.control.release());
        Ok(())
    }
}

pub(crate) fn overloaded(host: &str, slow: &[Value]) -> Message {
    let longest = if slow.is_empty() {
        String::new()
    } else {
        format!(". Open longest: {}", requests::describe(slow))
    };
    let mut failure = error(
        "service_unavailable",
        format!(
            "All {CONNECTIONS} connections on this host are in use; try again in a moment{longest}"
        ),
    );
    failure.details =
        json!({"stage":"admission","reason":"busy","retryable":true,"open_requests":slow});
    let envelope = Envelope::failure("hello", host, failure);
    Message::Reply {
        id: "hello".into(),
        exit: envelope.exit_code(),
        envelope,
        operation_id: None,
    }
}

async fn refuse_connection(mut stream: UnixStream, service: &Service) {
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        wire::receive(&mut stream).await?;
        wire::send(
            &mut stream,
            overloaded(&service.host, &service.connections.slow()),
        )
        .await
    })
    .await;
}

pub(crate) fn admit_run(
    home: &Path,
    host: &str,
    inspector: &impl ProcessInspector,
) -> Result<airship_engine::identity::ProcessSnapshot, ErrorRecord> {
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
    let caller = verify_offline(peer, inspector, host, Some(home), true)?;
    external(&caller)?;
    Ok(own)
}

pub(super) fn verify_offline(
    peer: PeerCredentials,
    inspector: &impl ProcessInspector,
    host: &str,
    home: Option<&Path>,
    helpers: bool,
) -> Result<VerifiedCaller, ErrorRecord> {
    let Some(home) = home else {
        return identity::verify_local(peer, inspector, &scope(host, peer.uid, &[]))
            .map_err(|e| error(e.code(), e.to_string()));
    };
    let sample = identity::inspect_ancestry(peer, inspector);
    let mut lookup = identity::PeerLookup::new(Some(&sample));
    loop {
        let roots = storage::read_launch_roots(home, peer.uid, &lookup.pids)
            .map_err(|failure| error("caller_unverified", failure.to_string()))?
            .iter()
            .map(|root| root.managed())
            .collect::<storage::Result<Vec<_>>>()
            .map_err(storage_error)?;
        let helpers = if helpers {
            storage::read_helper_roots(home, peer.uid)
                .map_err(|failure| error("caller_unverified", failure.to_string()))?
        } else {
            Vec::new()
        };
        let mut managed = scope(host, peer.uid, &roots);
        managed.lookup = Some(&lookup);
        let result = identity::verify_local_with_helpers(peer, inspector, &managed, &helpers);
        if !lookup.retry() {
            return result.map_err(|e| error(e.code(), e.to_string()));
        }
    }
}

pub(super) async fn background_loop<F: Future<Output = Result<bool, ErrorRecord>>>(
    service: &Arc<Service>,
    mut stop: watch::Receiver<bool>,
    tick: Duration,
    mut reconcile: impl FnMut() -> F,
) {
    let maintenance_deadline = Instant::now() + Duration::from_secs(30);
    let in_maintenance = || {
        service
            .maintenance
            .load(std::sync::atomic::Ordering::Acquire)
    };
    let mut last_health = Instant::now();
    let mut last_full = last_health;
    let (mut health_interval, mut full_interval) = health_intervals(&service.home)
        .unwrap_or((Duration::from_secs(60), Duration::from_secs(600)));
    let mut background = audit::Background::default();
    let mut retry: Option<tokio::task::AbortHandle> = None;
    let mut sweep: Option<tokio::task::AbortHandle> = None;
    let mut lanes: Option<tokio::task::AbortHandle> = None;
    let mut starting = true;
    let idle = tick * 4;
    let mut delay = refusal_delay(tick);
    let mut changes = service.writer.work_changes();
    let mut earliest = Instant::now() + tick;
    let mut deadline = earliest;
    loop {
        if service.maintenance_owner && in_maintenance() && Instant::now() < maintenance_deadline {
            earliest = earliest.min(maintenance_deadline);
            deadline = deadline.min(maintenance_deadline);
        }
        let wake = async {
            if deadline > earliest {
                let _ = timeout_at(deadline, changes.changed()).await;
            }
            if Instant::now() < earliest {
                sleep_until(earliest).await;
            }
        };
        if matches!(race(stop.changed(), wake).await, Left(_)) {
            break;
        }
        changes.borrow_and_update();
        airship_engine::awake::observe();
        service.connections.stall.progress();
        if in_maintenance() {
            let now = Instant::now();
            if service.maintenance_owner && now >= maintenance_deadline {
                service.stop.send_replace(true);
                break;
            }
            earliest = now + tick;
            deadline = now + idle;
            continue;
        }
        let moving = background.moves(service).await;
        let urgent = reconcile().await;
        let owed = if lanes.as_ref().is_none_or(|worker| worker.is_finished()) {
            units::lanes::owed(service).await
        } else {
            Ok(Vec::new())
        };
        let lane_error = match owed {
            Ok(operations) if !operations.is_empty() => {
                let worker = service.clone();
                let pass = async move {
                    for operation in operations {
                        let _ = units::lanes::remote_pass(&worker, &operation).await;
                    }
                };
                lanes = Some(service.jobs.spawn(pass).await);
                None
            }
            other => other.err(),
        };
        let delivering = background.delivery(service).await;
        let notices = background.notices(service).await;
        let tagging = background.tags(service).await;
        let reporting = background.completions(service).await;
        let checks = [moving, urgent, tagging];
        let refused = checks
            .iter()
            .filter_map(|check| check.as_ref().err())
            .chain(delivering.as_ref().err())
            .chain(lane_error.as_ref())
            .chain(notices.as_ref().err())
            .chain(reporting.as_ref().err())
            .any(|failure| failure.code == "store_busy");
        if retry.as_ref().is_none_or(|worker| worker.is_finished()) {
            let worker = service.clone();
            retry = Some(
                service
                    .jobs
                    .spawn(async move {
                        let _ = config::retry(&worker).await;
                    })
                    .await,
            );
        }
        service.jobs.reap().await;
        let reporting = reporting.unwrap_or(false);
        if !reporting {
            let resume = std::mem::take(&mut starting) && runners::any_marked(service).await;
            if resume || last_health.elapsed() >= health_interval {
                last_health = Instant::now();
                let fast = last_full.elapsed() < full_interval;
                if !fast {
                    last_full = last_health;
                }
                let _ = boxed(|| session_cmds::health(service, fast, false)).await;
                if sweep.as_ref().is_none_or(|worker| worker.is_finished()) {
                    let worker = service.clone();
                    let pass = async move {
                        let _ = session_cmds::sweep(&worker, now()).await;
                    };
                    sweep = Some(service.jobs.spawn(pass).await);
                }
                if let Ok(intervals) = health_intervals(&service.home) {
                    (health_interval, full_interval) = intervals;
                }
            }
        }
        if refused {
            earliest = Instant::now() + delay.next();
            deadline = earliest;
        } else {
            delay.reset();
            let finished = Instant::now();
            earliest = finished + tick;
            if checks.into_iter().any(|check| check.unwrap_or(true)) || delivering.is_err() {
                deadline = earliest;
            } else {
                deadline = background.next_deadline(service, finished + idle);
                if !reporting && let Some(health) = last_health.checked_add(health_interval) {
                    deadline = deadline.min(health);
                }
                if let Ok(Some(retry)) = delivering {
                    deadline = deadline.min(retry);
                }
            }
        }
    }
}

pub async fn run(home: &Path, config: &Config, dry_run: bool) -> Result<Value, ErrorRecord> {
    run_inner(home, config, dry_run, false).await
}

pub(crate) async fn run_inner(
    home: &Path,
    config: &Config,
    dry_run: bool,
    maintenance_owner: bool,
) -> Result<Value, ErrorRecord> {
    let own = admit_run(home, &config.host, &NativeProcessInspector)?;
    airship_engine::migrate::selector::admission(home, own.identity.uid).map_err(storage_error)?;
    if dry_run {
        match std::fs::File::open(home) {
            Ok(directory) => {
                directory.try_lock().map_err(|failure| match failure {
                    std::fs::TryLockError::WouldBlock => {
                        error("store_busy", "Home already has an owner")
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
                                error("store_busy", "Home already has an owner")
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
    let roots = Arc::new(std::sync::RwLock::new(Vec::new()));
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
        jobs: Jobs::default(),
        tick_gate: Default::default(),
        completion_schedule: Default::default(),
        maintenance: std::sync::atomic::AtomicBool::new(
            maintenance_owner || identity_pending || upgrade_pending,
        ),
        maintenance_owner,
        identity_maintenance: std::sync::atomic::AtomicBool::new(identity_pending),
        upgrade_maintenance: std::sync::atomic::AtomicBool::new(upgrade_pending),
        connections: Default::default(),
        uninstall: std::sync::Mutex::new(None),
        stop,
    });
    service.jobs.spawn(checkpoints::run(service.clone())).await;
    service.jobs.spawn(titles::run(service.clone())).await;
    service.jobs.spawn(helpers::run(service.clone())).await;
    let worker = service.clone();
    let periodic_stop = service.stop.subscribe();
    let periodic = Jobs::default();
    periodic
        .spawn(async move {
            background_loop(&worker, periodic_stop, tick_period(), || {
                units::reconcile(&worker)
            })
            .await;
        })
        .await;
    let listener = bridge::Listener::bind_service(&paths)?;
    let bridge_listener = bridge::Listener::bind(&paths)?;
    let admission = Arc::new(Semaphore::new(CONNECTIONS));
    let turns = Arc::new(Semaphore::new(TURNS));
    let refusals = Arc::new(Semaphore::new(REFUSALS));
    let mut tasks = JoinSet::new();
    tasks.spawn(observations::run(service.clone()));
    tasks.spawn(launch::run(service.clone()));
    let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| error("internal", e.to_string()))?;
    let _alive = stall::guard(&service).map_err(|e| error("internal", e.to_string()))?;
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
                service
                    .connections
                    .count
                    .store(tasks.len(), std::sync::atomic::Ordering::Release);
                if let Ok(permit) = admission.clone().try_acquire_owned() {
                    let service = service.clone();
                    let turns = turns.clone();
                    tasks.spawn(async move {
                        let _ = if delegated {
                            let _permit = permit;
                            bridge::inbound(stream, service).await
                        } else {
                            connection(stream, service, Admission::new(permit, turns)).await
                        };
                    });
                    continue;
                }
                service.connections.stall.harm();
                if !delegated && let Ok(permit) = refusals.clone().try_acquire_owned() {
                    let service = service.clone();
                    tasks.spawn(async move {
                        let _permit = permit;
                        refuse_connection(stream, &service).await;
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
        drain(&mut tasks, &service.jobs, &periodic),
    )
    .await;
    if drained.is_err() {
        periodic.abort().await;
        service.jobs.abort().await;
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
    if service.connections.stall.restarting() {
        return Err(error(
            "service_unavailable",
            "the service stopped making progress and is restarting",
        ));
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), helpers::remove(&service)).await;
    let pending_operations = if maintenance_owner {
        0
    } else {
        use airship_engine::units::{Reply, Request, request};
        service
            .writer
            .submit(DbRequest::Maintain)
            .await
            .map_err(storage_error)?;
        let Reply::PendingJobs(count) = request(&service.writer, Request::PendingJobs)
            .await
            .map_err(storage_error)?
        else {
            return Err(error("internal", "unexpected pending job count reply"));
        };
        count
    };
    drop(service);
    Ok(
        json!({"stopped_by": stopped_by, "generation": generation, "pending_operations": pending_operations}),
    )
}

pub(super) async fn drain(tasks: &mut JoinSet<()>, jobs: &Jobs, periodic: &Jobs) {
    while tasks.join_next().await.is_some() {}
    periodic.drain().await;
    jobs.drain().await;
}

fn health_intervals(home: &Path) -> Result<(Duration, Duration), ErrorRecord> {
    let tick = &units::raw_config(home)?["tick"];
    let fast = tick["fast_seconds"].as_u64().unwrap_or(60).max(1);
    let full = tick["every_minutes"].as_u64().unwrap_or(10).max(1);
    Ok((
        Duration::from_secs(fast),
        Duration::from_secs(full.saturating_mul(60)),
    ))
}

pub(super) fn refusal_delay(tick: Duration) -> retry::Delay {
    retry::Delay::new(
        (tick * 8).max(Duration::from_secs(1)),
        Duration::from_secs(8),
    )
}

pub(super) fn tick_period() -> Duration {
    Duration::from_millis(
        std::env::var("AIRSHIP_TICK_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map_or(250, |value| value.clamp(1, 60_000)),
    )
}

#[cfg(test)]
#[path = "background_tests.rs"]
mod background_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::units::start_tests::{Fixture, TestResult, service};

    #[tokio::test(start_paused = true)]
    async fn writes_during_a_pass_coalesce_at_the_tick_floor() -> TestResult {
        for relevant in [true, false] {
            let fixture = Fixture::new()?;
            let service = Arc::new(service(&fixture.0).await?);
            let tick = Duration::from_millis(250);
            let start = Instant::now();
            let mut passes = Vec::new();
            background_loop(&service, service.stop.subscribe(), tick, || {
                passes.push(start.elapsed());
                let pass = passes.len();
                if pass == 5 {
                    service.stop.send_replace(true);
                }
                let service = &service;
                async move {
                    if pass <= 3 {
                        for index in 0..12 {
                            let request = if relevant {
                                DbRequest::RegisterLaunchRoot(storage::LaunchRoot {
                                    launch_id: format!("launch-{pass}-{index}"),
                                    unit_id: "fixture".into(),
                                    pid: 42,
                                    native_start: "ticks:1".into(),
                                    boot_id: "fixture".into(),
                                    uid: service.uid,
                                    gid: 20,
                                    capabilities: None,
                                    oneshot: false,
                                    read_only: false,
                                    created_at: 0,
                                })
                            } else {
                                DbRequest::Maintain
                            };
                            service
                                .writer
                                .submit(request)
                                .await
                                .map_err(storage_error)?;
                        }
                        tokio::time::sleep(tick / 2).await;
                    } else if pass == 4 {
                        tokio::time::sleep(tick * 3).await;
                    }
                    Ok(pass == 4)
                }
            })
            .await;
            service.jobs.drain().await;
            let wait = if relevant { tick } else { tick * 4 };
            assert_eq!(passes[0], tick);
            for pair in passes[..4].windows(2) {
                assert_eq!(pair[1] - pair[0], tick / 2 + wait);
            }
            assert_eq!(passes[4] - passes[3], tick * 3 + tick);
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn stop_interrupts_the_wait() -> TestResult {
        let fixture = Fixture::new()?;
        let service = Arc::new(service(&fixture.0).await?);
        let start = Instant::now();
        let tick = Duration::from_millis(250);
        let idle = tokio::sync::Notify::new();
        let mut passes = 0;
        let worker = background_loop(&service, service.stop.subscribe(), tick, || {
            passes += 1;
            if passes == 2 {
                idle.notify_one();
            }
            std::future::ready(Ok(false))
        });
        let stop = async {
            idle.notified().await;
            tokio::time::sleep(tick / 2).await;
            service.stop.send_replace(true);
        };
        tokio::join!(worker, stop);
        service.jobs.drain().await;
        assert_eq!(passes, 2);
        assert_eq!(start.elapsed(), tick * 5 + tick / 2);
        Ok(())
    }

    #[derive(Default)]
    struct Traffic {
        submissions: Vec<Duration>,
        expirations: Vec<Duration>,
        delivery: Vec<Duration>,
    }

    #[tokio::test(start_paused = true)]
    async fn pending_checks_slow_during_refusal_and_recover_on_the_first_success() -> TestResult {
        let fixture = Fixture::new()?;
        let service = Arc::new(service(&fixture.0).await?);
        let stopped = service.stop.subscribe();
        let start = Instant::now();
        let tick = Duration::from_millis(250);
        let traffic = Arc::new(std::sync::Mutex::new(Traffic::default()));
        let log = traffic.clone();
        service.writer.on_submission(Box::new(move |request| {
            let at = start.elapsed();
            let mut log = log.lock().map_err(|_| storage::Error::Closed)?;
            log.submissions.push(at);
            match request {
                DbRequest::Units(airship_engine::units::Request::ExpireAccepted) => {
                    log.expirations.push(at);
                    match at.as_secs() {
                        24..48 => return Err(storage::Error::StoreBusy),
                        55 => return Err(storage::Error::InvalidRequest("unit_moving")),
                        _ => {}
                    }
                }
                DbRequest::Delivery(airship_engine::delivery::Request::WorkUnits) => {
                    log.delivery.push(at)
                }
                _ => {}
            }
            Ok(())
        }))?;
        let mut passes = Vec::new();
        background_loop(&service, stopped, tick, || {
            let at = start.elapsed();
            passes.push(at);
            if at.as_secs() >= 56 {
                service.stop.send_replace(true);
            }
            let service = &service;
            async move {
                if at == tick * 9 || at == Duration::from_secs(26) {
                    let name = format!("pending-{}", at.as_secs());
                    units::completion_tests::begin(service, &name, None, |_| {})
                        .await
                        .map_err(|e| error("internal", e.to_string()))?;
                }
                units::reconcile(service).await
            }
        })
        .await;
        service.jobs.drain().await;
        let log = traffic.lock().map_err(|_| "missing submission log")?;
        assert_eq!(&passes[..3], &[tick, tick * 5, tick * 9]);
        let before = log
            .submissions
            .iter()
            .filter(|at| at.as_secs() < 24)
            .count();
        let during = log
            .submissions
            .iter()
            .filter(|at| (24..48).contains(&at.as_secs()))
            .count();
        assert!(
            during < before,
            "{during} requests during refusal, {before} before"
        );
        assert!(log.delivery.contains(&Duration::from_secs(26)));
        let checks = &log.expirations;
        let (healthy, later) = checks.split_at(checks.partition_point(|at| at.as_secs() < 24));
        let (refused, recovered) = later.split_at(later.partition_point(|at| at.as_secs() < 48));
        assert_eq!(healthy.first(), Some(&(tick * 9)));
        assert!(healthy.windows(2).all(|pair| pair[1] - pair[0] == tick));
        assert_eq!(refused, [24, 26, 30, 38, 46].map(Duration::from_secs));
        assert_eq!(recovered[0], Duration::from_secs(54));
        assert_eq!(recovered.last(), Some(&Duration::from_secs(56)));
        assert!(recovered.windows(2).all(|pair| pair[1] - pair[0] == tick));
        Ok(())
    }
}
