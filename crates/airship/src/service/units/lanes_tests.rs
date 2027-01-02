use super::super::bridge::{SEARCH_PATHS, inbound};
use super::completion_tests::{launch, launch_with, quiet, quieted};
use super::start_tests::{Fixture, TestResult, failure, invocation, request_key, run, service_on};
use super::*;
use airship_engine::{
    transport::inventory,
    units::{Unit, lineage},
};
use std::os::unix::fs::PermissionsExt;

pub(super) struct Pair {
    pub(super) origin: Arc<Service>,
    pub(super) peer: Arc<Service>,
    pub(super) restart_clock: Option<Timer>,
    link: PathBuf,
    route: SearchPath,
}

struct SearchPath(PathBuf);

impl Drop for SearchPath {
    fn drop(&mut self) {
        if let Ok(mut paths) = SEARCH_PATHS.lock() {
            paths.remove(&self.0);
        }
    }
}

pub(super) async fn enrollment(
    service: &Service,
) -> TestResult<airship_engine::transport::Enrollment> {
    let request = inventory::Request::InitializeIdentity;
    let inventory::Reply::Identity(identity) = inventory::request(&service.writer, request).await?
    else {
        return Err("fixture identity missing".into());
    };
    Ok(identity)
}

pub(super) async fn pair(root: &Path) -> TestResult<Pair> {
    pair_at(root, Arc::new(storage::SystemClock)).await
}

pub(super) async fn pair_at(root: &Path, clock: Arc<dyn storage::Clock>) -> TestResult<Pair> {
    pair_with_clocks(root, clock, Arc::new(storage::SystemClock)).await
}

type Timer = Arc<dyn storage::Clock>;
pub(super) async fn pair_with_clocks(root: &Path, origin: Timer, peer: Timer) -> TestResult<Pair> {
    let mut services = Vec::new();
    for (host, clock) in [("origin", origin), ("peer", peer)] {
        let home = root.join(host);
        std::fs::create_dir(&home)?;
        let mut service = quieted(
            super::start_tests::service_at(&home, host, clock).await?,
            &home,
        )?;
        std::fs::write(
            service.home.join("config.json"),
            serde_json::to_vec(
                &json!({"self":host,"controller":host,"framework":"none","hosts":{
                "origin":{"ssh":"origin","slots":20,"min_free_pct":0,"min_disk_gb":0},
                "peer":{"ssh":"peer","slots":20,"min_free_pct":0,"min_disk_gb":0}}}),
            )?,
        )?;
        let identity = enrollment(&service).await?;
        service.generation = identity.endpoint.generation.clone();
        services.push((Arc::new(service), identity));
    }
    let [(origin, first), (peer, second)] =
        <[_; 2]>::try_from(services).map_err(|_| "two services")?;
    for (service, other) in [(&origin, second), (&peer, first)] {
        inventory::request(&service.writer, inventory::Request::Enroll(other)).await?;
    }
    let link = root.join("link");
    let ssh = root.join("bin/ssh");
    std::fs::create_dir(root.join("bin"))?;
    std::fs::write(
        &ssh,
        format!("#!/bin/sh\nexec /usr/bin/nc -U '{}'\n", link.display()),
    )?;
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700))?;
    SEARCH_PATHS
        .lock()
        .map_err(|_| "search paths poisoned")?
        .insert(origin.home.clone(), root.join("bin"));
    let route = SearchPath(origin.home.clone());
    Ok(Pair {
        origin,
        peer,
        restart_clock: None,
        link,
        route,
    })
}

impl Pair {
    pub(super) async fn restart(self) -> TestResult<Self> {
        self.origin.stop.send_replace(true);
        self.peer.stop.send_replace(true);
        self.origin.jobs.abort().await;
        self.peer.jobs.abort().await;
        let reopen = async |service: Arc<Service>| -> TestResult<Arc<Service>> {
            let root = service.home.parent().ok_or("fixture root")?.to_owned();
            let raw = std::fs::read(service.home.join("config.json"))?;
            let context = service.units.as_ref().ok_or("missing context")?;
            let server = context.launcher.server.clone();
            let adapters = context.read_adapters.clone();
            let framework = context.framework.clone();
            let host = service.host.clone();
            let mut changes = service.writer.changes();
            drop(service);
            tokio::time::timeout(crate::service::tests::HANG_GUARD, async {
                while changes.changed().await.is_ok() {}
            })
            .await
            .map_err(|_| format!("{host} writer still open"))?;
            let clock = self.restart_clock.clone().filter(|_| host == "peer");
            let clock = clock.unwrap_or_else(|| Arc::new(storage::SystemClock));
            let mut service = super::start_tests::service_at(&root, &host, clock).await?;
            std::fs::write(service.home.join("config.json"), raw)?;
            service.generation = enrollment(&service).await?.endpoint.generation;
            let context = service.units.as_mut().ok_or("missing context")?;
            context.launcher.server = server;
            context.read_adapters = adapters;
            context.framework = framework;
            Ok(Arc::new(service))
        };
        let origin = reopen(self.origin).await?;
        let peer = reopen(self.peer).await?;
        let back = self.link.with_file_name("back");
        if back.exists() {
            std::fs::remove_file(back)?;
        }
        if self.link.exists() {
            std::fs::remove_file(&self.link)?;
        }
        Ok(Self {
            origin,
            peer,
            link: self.link,
            route: self.route,
            restart_clock: None,
        })
    }

    pub(super) async fn connect_origin(&self) -> TestResult<impl Drop + use<>> {
        let route = self.link.parent().ok_or("fixture root")?;
        let ssh = route.join("ssh");
        std::fs::write(
            &ssh,
            "#!/bin/sh\ncd \"${0%/*}\" && exec /usr/bin/nc -U back\n",
        )?;
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700))?;
        serve(&self.origin, UnixListener::bind(route.join("back"))?).await;
        SEARCH_PATHS
            .lock()
            .map_err(|_| "route")?
            .insert(self.peer.home.clone(), route.to_owned());
        Ok(SearchPath(self.peer.home.clone()))
    }

    pub(super) async fn connect(&self) -> TestResult {
        serve(&self.peer, UnixListener::bind(&self.link)?).await;
        Ok(())
    }
}

pub(super) async fn serve(service: &Arc<Service>, listener: UnixListener) {
    let peer = service.clone();
    service
        .jobs
        .spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let served = peer.clone();
                peer.jobs
                    .spawn(async move {
                        let _ = inbound(stream, served).await;
                    })
                    .await;
            }
        })
        .await;
}

#[tokio::test]
async fn restart_waits_for_outstanding_writes_before_reopening_the_home() -> TestResult {
    let fixture = Fixture::new()?;
    let pair = pair(&fixture.0).await?;
    let writer = pair.origin.writer.clone();
    let (restarted, ()) = tokio::join!(
        biased;
        pair.restart(),
        async { drop(writer) }
    );
    let pair = restarted?;
    assert!(
        snapshot(&pair.origin)
            .await
            .map_err(failure)?
            .units
            .is_empty()
    );
    Ok(())
}

async fn started(service: &Service, name: &str, parent: &str, pid: u32) -> TestResult<Unit> {
    let lane = launch(service, name, Some(parent), pid).await?;
    complete_start(service, &lane).await?;
    Ok(lane)
}

pub(super) async fn complete_start(service: &Service, lane: &Unit) -> TestResult {
    let done = Request::Complete {
        unit: lane.id.clone(),
        operation: lane.operation_id.clone(),
        command: "start".into(),
        result: json!({}),
    };
    units::request(&service.writer, done).await?;
    Ok(())
}

pub(super) async fn accept(
    service: &Service,
    target: &str,
    with_lanes: bool,
) -> TestResult<String> {
    accept_command(service, CommandId::Stop, target, with_lanes).await
}

pub(super) async fn accept_command(
    service: &Service,
    command: CommandId,
    target: &str,
    with_lanes: bool,
) -> TestResult<String> {
    let mut caller = session_cmds::service_caller(service).map_err(failure)?;
    let mut stop = lanes::targeting(command, target);
    stop.arguments
        .insert("with_lanes".into(), json!(with_lanes));
    let accepted = dispatch(service, &mut caller, &stop, Some(request_key()?)).await;
    let receipt = accepted.map_err(failure)?.1.ok_or("missing receipt")?;
    let job = receipt.job.ok_or("missing job")?;
    let ready = Request::JobPhase {
        operation: job.clone(),
        from: "accepted".into(),
        phase: "ready".into(),
    };
    units::request(&service.writer, ready).await?;
    Ok(job)
}

async fn phase(service: &Service, name: &str) -> TestResult<String> {
    let saved = snapshot(service).await.map_err(failure)?;
    let unit = saved.units.iter().find(|unit| unit.name == name);
    Ok(unit.ok_or("missing unit")?.phase.clone())
}

#[test]
fn unflagged_stop_spares_live_lanes_on_a_host_that_was_silent_when_checked() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let pair = pair(&fixture.0).await?;
        let owner = launch(&pair.origin, "planner", None, 71).await?;
        started(&pair.peer, "far", &format!("origin:{}", owner.id), 72).await?;
        let job = accept(&pair.origin, "planner", false).await?;
        let early = execute_job(&pair.origin, &job).await;
        assert!(early.is_err_and(|refused| refused.code == "busy"));
        assert_eq!(phase(&pair.origin, "planner").await?, "stop_intent");
        assert_eq!(
            lanes::owed(&pair.origin).await.map_err(failure)?,
            [job.as_str()]
        );
        pair.connect().await?;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::time::resume();
        let result = run_job(&pair.origin, &job).await.map_err(failure)?;
        let left = json!([{"unit":"peer:far","reason":lanes::RUNNING}]);
        assert_eq!(result["left_lanes"], left, "{result}");
        assert!(result["stopped_lanes"].is_null());
        assert_eq!(phase(&pair.origin, "planner").await?, "stopped");
        assert_eq!(phase(&pair.peer, "far").await?, "live");
        assert!(lanes::owed(&pair.origin).await.map_err(failure)?.is_empty());
        Ok(())
    })
}

#[test]
fn stop_preserves_the_first_failure_and_allows_terminal_recovery() -> TestResult {
    for map in [storage_error, unit_error] {
        for cause in [
            storage::Error::StoreBusy,
            storage::Error::IdempotencyConflict("request_changed"),
            storage::Error::RevisionChanged,
            storage::Error::InvalidRequest("stop_unconfirmed"),
            storage::Error::Io(io::Error::new(io::ErrorKind::TimedOut, "tree still alive")),
        ] {
            let mut expected = match &cause {
                storage::Error::StoreBusy => map(storage::Error::StoreBusy),
                storage::Error::IdempotencyConflict(reason) => {
                    map(storage::Error::IdempotencyConflict(reason))
                }
                storage::Error::RevisionChanged => map(storage::Error::RevisionChanged),
                storage::Error::InvalidRequest(reason) => {
                    map(storage::Error::InvalidRequest(reason))
                }
                storage::Error::Io(error) => map(storage::Error::Io(io::Error::new(
                    error.kind(),
                    error.to_string(),
                ))),
                _ => return Err("unexpected fixture".into()),
            };
            if let storage::Error::Io(error) = &cause
                && expected.code == "internal"
            {
                expected.message = error.to_string();
            }
            let actual = map(storage::Error::Stop {
                step: "confirming process tree stopped",
                cause: Box::new(cause),
            });
            assert_eq!(actual.code, expected.code);
            assert_eq!(actual.kind, expected.kind);
            assert_eq!(actual.details, expected.details);
            assert_eq!(actual.hint, expected.hint);
            assert!(actual.message.contains("confirming process tree stopped"));
            assert!(actual.message.ends_with(&expected.message));
        }
    }
    run(async {
        let fixture = Fixture::new()?;
        let mut service = quieted(service_on(&fixture.0, "origin").await?, &fixture.0)?;
        let terminal = fixture.0.join("terminal");
        std::fs::write(
            &terminal,
            "#!/bin/sh\ncase \"$*\" in *list-panes*) echo forced-pane-read >&2; exit 1;; esac\n",
        )?;
        std::fs::set_permissions(&terminal, std::fs::Permissions::from_mode(0o700))?;
        service
            .units
            .as_mut()
            .ok_or("missing context")?
            .launcher
            .server = Client::new(
            terminal,
            Socket::Path(fixture.0.join("private.sock")),
            Default::default(),
        )?
        .managed(Hosting::Unregistered);
        launch(&service, "planner", None, 71).await?;
        let job = accept(&service, "planner", false).await?;
        let failure = run_job(&service, &job)
            .await
            .err()
            .ok_or("stop unexpectedly succeeded")?;
        assert_eq!(failure.code, "operation_outcome_unknown");
        assert!(
            failure.message.contains("reading terminal state"),
            "{}",
            failure.message
        );
        assert!(
            failure.message.contains("forced-pane-read"),
            "{}",
            failure.message
        );
        let saved = snapshot(&service)
            .await
            .map_err(super::start_tests::failure)?;
        let unit = saved
            .units
            .iter()
            .find(|unit| unit.name == "planner")
            .ok_or("missing unit")?;
        assert_eq!(unit.phase, "launch_unknown");
        assert!(
            unit.diagnostic
                .as_deref()
                .is_some_and(|text| text.contains("forced-pane-read"))
        );
        for (name, pid, step) in [
            (
                "tree",
                std::process::id(),
                "confirming process tree stopped",
            ),
            ("write", 71, "persisting stopped state"),
            ("recovered", 71, ""),
            ("refused", 71, ""),
        ] {
            let fixture = Fixture::new()?;
            let mut service = quieted(service_on(&fixture.0, "origin").await?, &fixture.0)?;
            launch(&service, name, None, pid).await?;
            let mut unit = snapshot(&service)
                .await
                .map_err(super::start_tests::failure)?
                .units
                .iter()
                .find(|unit| unit.name == name)
                .cloned()
                .ok_or("missing unit")?;
            if name == "write" {
                unit.operation_id = "stale-operation".into();
            }
            if matches!(name, "recovered" | "refused") {
                let terminal = fixture.0.join("terminal");
                let marker = fixture.0.join("read");
                std::fs::write(
                    &terminal,
                    format!(
                        "#!/bin/sh\ncase \"$*\" in\n*list-panes*) if [ ! -f '{marker}' ]; then /usr/bin/touch '{marker}'; echo forced-pane-read >&2; exit 1; fi; echo '%71|71|fixture|1|0|{name}|{name}|{name}|{launch}||80|24';;\n*show-environment*) echo 'AIRSHIP_LAUNCH={launch}';;\nesac\n",
                        marker = marker.display(),
                        launch = unit.launch_id,
                    ),
                )?;
                std::fs::set_permissions(&terminal, std::fs::Permissions::from_mode(0o700))?;
                service
                    .units
                    .as_mut()
                    .ok_or("missing context")?
                    .launcher
                    .server = Client::new(
                    terminal,
                    Socket::Path(fixture.0.join("private.sock")),
                    Default::default(),
                )?
                .managed(Hosting::Unregistered);
            }
            let launcher = service
                .units
                .as_ref()
                .ok_or("missing context")?
                .launcher
                .clone();
            if name == "refused" {
                std::fs::write(fixture.0.join("read"), "")?;
                let refused = std::sync::atomic::AtomicBool::new(false);
                service.writer.on_submission(Box::new(move |request| {
                    if matches!(request, DbRequest::Units(Request::Transition { phase, .. }) if phase == "stopped")
                        && !refused.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        return Err(storage::Error::StoreBusy);
                    }
                    Ok(())
                }))?;
            }
            let result = tokio::task::spawn_blocking(move || launcher.stop(&unit)).await?;
            if name == "recovered" {
                result?;
                assert_eq!(phase(&service, name).await?, "stopped");
            } else if name == "refused" {
                assert!(matches!(result, Err(storage::Error::StoreBusy)));
                assert_eq!(phase(&service, name).await?, "launch_unknown");
            } else {
                let error = result.err().ok_or("stop unexpectedly succeeded")?;
                assert!(error.to_string().contains(step), "{error}");
                let record = unit_error(error);
                assert!(record.message.contains(step), "{}", record.message);
                assert_eq!(phase(&service, name).await?, "live");
            }
        }
        Ok(())
    })
}

#[test]
fn moved_owner_reports_and_stops_the_lanes_it_left_on_another_host() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let pair = pair(&fixture.0).await?;
        pair.connect().await?;
        let owner = launch(&pair.origin, "planner", None, 71).await?;
        started(&pair.peer, "left-behind", &owner.id, 72).await?;
        started(&pair.peer, "older", &format!("gone-host:{}", owner.id), 73).await?;
        started(&pair.peer, "unrelated", "u-other", 74).await?;
        let mut caller = session_cmds::service_caller(&pair.origin).map_err(failure)?;
        let stop = lanes::targeting(CommandId::Stop, "planner");
        let refused = dispatch(&pair.origin, &mut caller, &stop, Some(request_key()?)).await;
        let refused = refused.err().ok_or("stop was not refused")?;
        assert_eq!(refused.code, "confirmation_required");
        assert_eq!(refused.details["running_lanes"], 2);
        let job = accept(&pair.origin, "planner", true).await?;
        let result = run_job(&pair.origin, &job).await.map_err(failure)?;
        assert_eq!(result["stopped_lanes"].as_array().map(Vec::len), Some(2));
        for (name, expected) in [
            ("left-behind", "stopped"),
            ("older", "stopped"),
            ("unrelated", "live"),
        ] {
            assert_eq!(phase(&pair.peer, name).await?, expected);
        }
        Ok(())
    })
}

#[test]
fn failed_remote_stop_is_reported_and_does_not_hold_the_owner() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let pair = pair(&fixture.0).await?;
        pair.connect().await?;
        let owner = launch(&pair.origin, "planner", None, 71).await?;
        started(&pair.peer, "stuck", &format!("origin:{}", owner.id), 72).await?;
        accept(&pair.peer, "stuck", false).await?;
        let job = accept(&pair.origin, "planner", true).await?;
        let result = run_job(&pair.origin, &job).await.map_err(failure)?;
        assert_eq!(result["left_lanes"][0]["unit"], "peer:stuck", "{result}");
        assert_eq!(phase(&pair.origin, "planner").await?, "stopped");
        Ok(())
    })
}

#[test]
fn forwarded_lane_run_records_the_launching_unit_as_owner() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let pair = pair(&fixture.0).await?;
        pair.connect().await?;
        let mut external = session_cmds::service_caller(&pair.origin).map_err(failure)?;
        let start = invocation(&fixture.0);
        dispatch(&pair.origin, &mut external, &start, Some(request_key()?))
            .await
            .map_err(failure)?;
        let saved = snapshot(&pair.origin).await.map_err(failure)?;
        let owner = saved.units.first().ok_or("missing owner")?;
        let process = NativeProcessInspector.inspect(std::process::id())?;
        let managed = ManagedRoot {
            process: process.identity.clone(),
            unit_id: owner.id.clone(),
            launch_id: owner.launch_id.clone(),
            restrictions: Default::default(),
            known_descendants: Vec::new(),
        };
        let receipt = Request::Receipt {
            launch: owner.launch_id.clone(),
            pane: "%1".into(),
            root: storage::LaunchRoot::from_managed(&managed, process.gid, now()),
        };
        units::request(&pair.origin.writer, receipt).await?;
        let mut caller = identity::verify_local(
            PeerCredentials {
                uid: pair.origin.uid,
                gid: process.gid,
                pid: Some(process.identity.pid),
            },
            &NativeProcessInspector,
            &scope(&pair.origin.host, pair.origin.uid, &[managed]),
        )?;
        let mut run = lanes::targeting(CommandId::LaneRun, "");
        run.arguments = serde_json::from_value(
            json!({"name":"remote-check","cwd":pair.peer.home,"argv":["/usr/bin/true"]}),
        )?;
        let _ = super::super::config::remote(&pair.origin, &mut caller, run, "peer", None).await;
        let saved = snapshot(&pair.peer).await.map_err(failure)?;
        let lane = saved.units.iter().find(|unit| unit.name == "remote-check");
        let parent = lane.ok_or("lane was not launched")?.spec.parent.clone();
        assert_eq!(parent, Some(format!("origin:{}", owner.id)));
        assert_eq!(parent.as_deref().map(lineage::unit_id), Some(&*owner.id));
        Ok(())
    })
}

#[test]
fn send_is_refused_only_for_lanes_that_never_read_their_queue() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut service = quiet(&fixture.0).await?;
        let context = service.units.as_mut().ok_or("missing context")?;
        let adapter = airship_engine::runtimes::ReadAdapter::Claude;
        context.read_adapters.insert("stub".into(), adapter);
        let top = launch(&service, "top", None, 71).await?;
        let planner = launch_with(&service, "planner", Some(&top.id), 72, |spec| {
            spec["role"] = json!("orchestrator");
            spec["oneshot"] = json!(false);
            spec["runner"] = Value::Null;
        })
        .await?;
        let interactive = launch_with(&service, "interactive", Some(&planner.id), 73, |spec| {
            spec["runner"] = Value::Null;
        })
        .await?;
        let lane = launch(&service, "lane", Some(&planner.id), 74).await?;
        let nested = launch(&service, "nested", Some(&lane.id), 75).await?;
        let away = launch(&service, "away", Some("absent:u-remote"), 76).await?;
        let orphan = launch(&service, "orphan", Some("u-gone"), 77).await?;
        let mut caller = session_cmds::service_caller(&service).map_err(failure)?;
        let send = |target: &str, queue: bool| {
            let mut send = lanes::targeting(CommandId::Send, target);
            send.arguments.insert("text".into(), json!("change course"));
            send.arguments.insert("queue".into(), json!(queue));
            send
        };
        let planner_id = format!("{}:planner", service.host);
        for (unit, owner) in [
            (&lane, json!(planner_id)),
            (&nested, json!(planner_id)),
            (&away, json!("absent:u-remote")),
            (&orphan, Value::Null),
        ] {
            for queue in [true, false] {
                let key = Some(request_key()?);
                let refused =
                    delivery::dispatch(&service, &mut caller, &send(&unit.name, queue), key).await;
                let refused = refused.err().ok_or("send to a runner lane was accepted")?;
                assert_eq!(refused.code, "lane_cannot_receive", "{}", refused.message);
                assert_eq!(refused.kind, airship_protocol::errors::ExitKind::Refused);
                assert_eq!(refused.details["owner"], owner);
                let hint = refused.hint.ok_or("missing hint")?;
                assert!(owner.as_str().is_none_or(|owner| hint.contains(owner)));
            }
            let read = lanes::targeting(CommandId::QueueLs, &unit.name);
            let queue = delivery::dispatch(&service, &mut caller, &read, None).await;
            assert_eq!(queue.map_err(failure)?.0["messages"], json!([]));
        }
        for unit in [&planner, &interactive] {
            let key = Some(request_key()?);
            let sent =
                delivery::dispatch(&service, &mut caller, &send(&unit.name, true), key).await;
            assert_eq!(sent.map_err(failure)?.0["result"], "queued");
            let read = lanes::targeting(CommandId::QueueLs, &unit.name);
            let queue = delivery::dispatch(&service, &mut caller, &read, None).await;
            let queue = queue.map_err(failure)?.0;
            assert_eq!(queue["messages"][0]["text"], "change course");
        }
        Ok(())
    })
}

#[tokio::test(start_paused = true)]
async fn a_lane_awaiting_acceptance_does_not_delay_its_sibling() -> TestResult {
    let fixture = Fixture::new()?;
    let service = quiet(&fixture.0).await?;
    let owner = launch(&service, "planner", None, 71).await?;
    let waiting = launch(&service, "waiting", Some(&owner.id), 72).await?;
    started(&service, "other", &owner.id, 73).await?;
    let job = accept(&service, "planner", true).await?;
    assert!(run_job(&service, &job).await.is_err());
    assert_eq!(phase(&service, "other").await?, "stopped");
    assert_eq!(phase(&service, "planner").await?, "stop_intent");
    complete_start(&service, &waiting).await?;
    tokio::time::advance(lifecycle::tick_period()).await;
    let result = run_job(&service, &job).await.map_err(failure)?;
    assert_eq!(result["reaped_lanes"], json!(["other", "waiting"]));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn orphaned_stops_leave_named_lanes_and_do_not_hold_the_parent() -> TestResult {
    let fixture = Fixture::new()?;
    let service = quiet(&fixture.0).await?;
    let owner = launch(&service, "planner", None, 71).await?;
    started(&service, "cancelled", &owner.id, 72).await?;
    let intermediate = started(&service, "intermediate", &owner.id, 73).await?;
    started(&service, "missing", &intermediate.id, 74).await?;
    started(&service, "other", &owner.id, 75).await?;
    let asking = started(&service, "asking", &owner.id, 76).await?;
    super::completion_tests::transition(&service, &asking, "stopped").await?;
    let job = accept(&service, "planner", true).await?;
    let note = units::LaneNotes {
        asking: Some("Which port?".into()),
    };
    let close = Request::Cascade {
        operation: job.clone(),
        reap: Some(BTreeMap::from([(asking.id, note)])),
    };
    let Reply::Cascade { pending, .. } = units::request(&service.writer, close).await? else {
        return Err("missing close".into());
    };
    run_job(&service, &pending[0]).await.map_err(failure)?;
    let cascade = Request::Cascade {
        operation: job.clone(),
        reap: None,
    };
    units::request(&service.writer, cascade.clone()).await?;
    let path = Paths::resolve(&service.home, service.uid)?.database();
    drop(service);
    rusqlite::Connection::open(path)?.execute_batch(
        "UPDATE units SET phase='closed',closed=unixepoch() WHERE name='intermediate';
         UPDATE unit_jobs SET phase='cancelled' WHERE operation IN (SELECT operation_id FROM units WHERE name IN ('cancelled','intermediate'));
         DELETE FROM unit_jobs WHERE operation=(SELECT operation_id FROM units WHERE name='missing');"
    )?;
    let service = quiet(&fixture.0).await?;
    let Reply::Cascade { pending, .. } = units::request(&service.writer, cascade).await? else {
        return Err("missing cascade".into());
    };
    assert_eq!(pending.len(), 1);
    drop(service);
    let service = quiet(&fixture.0).await?;
    let result = run_job(&service, &job).await.map_err(failure)?;
    assert_eq!(result["reaped_lanes"], json!(["asking", "other"]));
    assert_eq!(result["asking_lanes"][0]["reason"], "Which port?");
    assert_eq!(result["stopped_lanes"], json!(["destination:other"]));
    let kept = result["kept_lanes"].as_array().ok_or("missing failures")?;
    assert_eq!(kept.len(), 2);
    for (row, name) in kept.iter().zip(["cancelled", "missing"]) {
        assert_eq!(row["unit"], format!("destination:{name}"));
        assert!(row["reason"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(phase(&service, name).await?, "stop_intent");
    }
    assert_eq!(run_job(&service, &job).await.map_err(failure)?, result);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_move_launch_holds_the_parent_until_the_lease_is_released() -> TestResult {
    let fixture = Fixture::new()?;
    let service = quiet(&fixture.0).await?;
    let owner = launch(&service, "planner", None, 71).await?;
    started(&service, "moving", &owner.id, 72).await?;
    started(&service, "other", &owner.id, 73).await?;
    let job = accept(&service, "planner", true).await?;
    let path = Paths::resolve(&service.home, service.uid)?.database();
    drop(service);
    rusqlite::Connection::open(&path)?.execute_batch(
        "INSERT INTO move_unit_leases SELECT id,'move',launch_id,'destination',revision FROM units WHERE name='moving';
         UPDATE units SET phase='launch_intent' WHERE name='moving';",
    )?;
    let service = quiet(&fixture.0).await?;
    assert!(run_job(&service, &job).await.is_err());
    assert_eq!(phase(&service, "other").await?, "stopped");
    assert_eq!(phase(&service, "planner").await?, "stop_intent");
    assert_eq!(phase(&service, "moving").await?, "launch_intent");
    drop(service);
    rusqlite::Connection::open(path)?.execute_batch(
        "UPDATE units SET phase='live' WHERE name='moving';
         DELETE FROM move_unit_leases WHERE move_id='move';",
    )?;
    let service = quiet(&fixture.0).await?;
    let result = run_job(&service, &job).await.map_err(failure)?;
    assert_eq!(result["reaped_lanes"], json!(["moving", "other"]));
    assert!(result.get("kept_lanes").is_none());
    Ok(())
}
