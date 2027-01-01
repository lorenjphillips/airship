use super::*;
use airship_engine::host::process::{
    BoundaryProcess, NativeStartIdentity, ProcessIdentity, ProcessSnapshot,
};
use airship_engine::units::{self as engine_units, Begin, Reply, Request, Spec};

pub(super) struct Inspector(pub(super) u32);

impl ProcessInspector for Inspector {
    fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
        Ok(ProcessSnapshot {
            identity: ProcessIdentity {
                boot_id: "fixture-boot".into(),
                pid,
                start: NativeStartIdentity::LinuxTicks(1),
                uid: self.0,
            },
            parent_pid: 1,
            gid: self.0,
            executable: Some("/fixture/client".into()),
        })
    }
    fn inspect_boundary(&self, pid: u32) -> io::Result<BoundaryProcess> {
        Ok(BoundaryProcess {
            identity: (&self.inspect(pid)?.identity).into(),
            parent_pid: 1,
            command: "fixture".into(),
            executable: Some("/fixture/client".into()),
        })
    }
}

#[test]
fn status_and_watch_snapshot_keep_all_units_and_publish_changes()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(engine_units::new_launch_id()?);
    std::fs::create_dir(&root)?;
    let outcome = status_fixture(&root);
    std::fs::remove_dir_all(root)?;
    outcome
}

fn status_fixture(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let uid = std::fs::metadata(root)?.uid();
    let paths = Paths::resolve(&root.join("home"), uid)?;
    let writer = Arc::new(Writer::open(
        paths,
        "fixture-host".into(),
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )?);
    let runtime = crate::client::runtime().map_err(|e| io::Error::other(e.message))?;
    runtime.block_on(async {
        tokio::time::timeout(super::tests::HANG_GUARD, async {
            let (stop, _) = watch::channel(false);
            let service = Service {
                writer, home: root.join("home"), host: "fixture-host".into(), uid,
                roots: Default::default(), units: None, generation: String::new(), stop,
                ingress: Arc::new(Semaphore::new(1024)), jobs: Default::default(), tick_gate: Default::default(),
                completion_schedule: Default::default(),
                maintenance: false.into(), maintenance_owner: false, identity_maintenance: false.into(),
                upgrade_maintenance: false.into(), connections: Default::default(), uninstall: Default::default(),
            };
            let generation = service.status().await.map_err(|e| io::Error::other(e.message))?.cursor.generation;
            let caller = identity::verify_local(PeerCredentials {uid, gid: uid, pid: Some(42)}, &Inspector(uid), &scope("fixture-host", uid, &[]))?;
            let authorization = Authorization::for_caller(&caller, false, Some("fixture"))?;
            let mut first = None;
            for index in 0..24 {
                let name = format!("fixture-{index:03}");
                let spec: Spec = serde_json::from_value(json!({
                    "role":"agent","runtime":"stub","cwd":root,"tier":null,
                    "model":null,"effort":null,"permissions":"ask","framework":"none",
                    "parent":null,"tags":{},"capabilities":[],"oneshot":false,
                    "launch":{"unit":name,"cwd":root,"unit_dir":root,"mode":"tui","model":null,"effort":null,
                        "permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":null,
                        "resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}
                }))?;
                let reply = engine_units::request(&service.writer, Request::Begin(Box::new(Begin {
                    authorization: authorization.clone(), generation: generation.clone(),
                    key: RequestKey::generate(now())?, command: "start".into(), payload: json!({"name":name}),
                    name, spec: Some(Box::new(spec)), launch_id: engine_units::new_launch_id()?,
                    slots: 200, settled: None, dry_run: false,
                }))).await?;
                let Reply::Accepted { unit, .. } = reply else { return Err("unit was not accepted".into()); };
                if first.is_none() { first = Some(*unit); }
            }
            let view = units::view(&service).await.map_err(|e| io::Error::other(e.message))?;
            assert_eq!(view.units.len(), 24);
            let (listed, history) = units::public_view(&service, &Value::Null, view).await.map_err(|e| io::Error::other(e.message))?;
            assert!(history.len() <= 20);
            let first = first.ok_or("missing first unit")?;
            let shared = observations::public_unit(&service, &first).await.map_err(|e| io::Error::other(e.message))?;
            assert_eq!(listed[0], shared);
            let DbReply::Subscription(mut subscription) = service.writer.submit(DbRequest::SnapshotAndSubscribe {
                authorization: authorization.clone(), cursor: None,
            }).await? else { return Err("missing subscription".into()); };
            let mut snapshot = Arc::new(engine_units::view::Snapshot::default());
            loop {
                match subscription.next().await.ok_or("snapshot ended")? {
                    Frame::SnapshotUnits(units) => snapshot = units.into_snapshot(),
                    Frame::SnapshotEnd(_) => break,
                    Frame::SnapshotBegin(_) | Frame::SnapshotChunk(_) => {},
                    _ => return Err("unexpected snapshot frame".into()),
                }
            }
            let mut one_shot = empty_host("fixture-host", vec![], false);
            delivery::status_units(&service, &mut one_shot, None, &Value::Null).await.map_err(|e| io::Error::other(e.message))?;
            assert_eq!(one_shot["units"], json!(listed));
            let mut host = empty_host("fixture-host", vec![], false);
            delivery::status_units(&service, &mut host, Some(snapshot), &Value::Null).await.map_err(|e| io::Error::other(e.message))?;
            assert_eq!(host["units"], one_shot["units"]);
            let mut frame = crate::client::complete_status_snapshot("fixture-host", &mut host).map_err(|e| io::Error::other(e.message))?;
            assert_eq!(frame["units"].as_array().map(Vec::len), Some(24));
            bound_status(&mut frame).map_err(|e| io::Error::other(e.message))?;
            assert_eq!(units::snapshot(&service).await.map_err(|e| io::Error::other(e.message))?.units.len(), 24);
            let shared_first = status_subscription_shared_units(&service.writer, authorization.clone()).await?;
            let _shared_second = status_subscription_shared_units(&service.writer, authorization.clone()).await?;
            let shared_third = status_subscription_shared_units(&service.writer, authorization.clone()).await?;
            assert!(Arc::ptr_eq(&shared_first, &shared_third));
            engine_units::request(&service.writer, Request::Transition {
                unit: first.id.clone(), operation: first.operation_id.clone(), phase: "stopped".into(), diagnostic: None,
            }).await?;
            for kind in ["notification.created", "unit.changed"] {
                assert!(matches!(subscription.next().await, Some(Frame::Event(event)) if event.kind == kind));
            }
            assert_eq!(units::snapshot(&service).await.map_err(|e| io::Error::other(e.message))?.units.iter().find(|unit| unit.id == first.id).map(|unit| unit.phase.as_str()), Some("stopped"));
            for _ in 0..2 {
                let mut updated = status_subscription_units(&service.writer, authorization.clone()).await?;
                assert_eq!(updated.units.len(), 24);
                let unit = updated.units.iter_mut().find(|row| row.unit.id == first.id).ok_or("updated unit missing")?;
                assert_eq!(unit.unit.phase, "stopped");
            }
            let stopped = units::view(&service).await.map_err(|e| io::Error::other(e.message))?;
            let stopped = &stopped.units[0].unit;
            airship_engine::observations::request(&service.writer, airship_engine::observations::Request::Commit {
                projection: Box::new(airship_engine::observations::Projection {
                    fence: airship_engine::observations::Fence {unit:first.id.clone(),launch:first.launch_id.clone(),session:first.session_id.clone(),unit_revision:stopped.revision,revision:0},
                    runtime: "stub".into(), data: json!({"complete":true,"observation":{"activity":"idle","last_message":"synthetic observation"}}),
                }), events: vec![], retain: None, reset: false,
            }).await?;
            let Frame::Event(event) = subscription.next().await.ok_or("observation update missing")? else { return Err("observation update forced resync".into()); };
            assert_eq!(event.kind, "runtime.observed");
            let observed = units::view(&service).await.map_err(|e| io::Error::other(e.message))?;
            assert_eq!(observed.units[0].value["last_message"], "synthetic observation");
            for _ in 0..2 {
                let updated = status_subscription_units(&service.writer, authorization.clone()).await?;
                let unit = updated.units.iter().find(|row| row.unit.id == first.id).ok_or("observed unit missing")?;
                assert_eq!(unit.value["last_message"], "synthetic observation");
            }
            engine_units::request(&service.writer, Request::Transition {
                unit: first.id.clone(), operation: first.operation_id, phase: "launch_unknown".into(), diagnostic: Some("synthetic update".into()),
            }).await?;
            let Frame::Event(event) = subscription.next().await.ok_or("unit update missing")? else { return Err("unit update forced resync".into()); };
            assert_eq!(event.kind, "unit.changed");
            assert_eq!(event.entity_id, first.id);
            let updated = units::view(&service).await.map_err(|e| io::Error::other(e.message))?;
            assert_eq!(updated.units[0].value["reason"], "synthetic update");
            for row in updated.units.into_iter().take(21) {
                engine_units::request(&service.writer, Request::Transition {
                    unit: row.unit.id, operation: row.unit.operation_id, phase: "closed".into(), diagnostic: None,
                }).await?;
            }
            let retained = units::view(&service).await.map_err(|e| io::Error::other(e.message))?;
            assert_eq!(retained.units.len(), 3);
            assert_eq!(retained.history.len(), 20);
            Ok::<_, Box<dyn std::error::Error>>(())
        }).await?
    })
}

async fn status_subscription_units(
    writer: &Writer,
    authorization: Authorization,
) -> Result<engine_units::view::Snapshot, Box<dyn std::error::Error>> {
    Ok(Arc::unwrap_or_clone(
        status_subscription_shared_units(writer, authorization).await?,
    ))
}

async fn status_subscription_shared_units(
    writer: &Writer,
    authorization: Authorization,
) -> Result<Arc<engine_units::view::Snapshot>, Box<dyn std::error::Error>> {
    let DbReply::Subscription(mut subscription) = writer
        .submit(DbRequest::SnapshotAndSubscribe {
            authorization,
            cursor: None,
        })
        .await?
    else {
        return Err("subscription missing".into());
    };
    let mut units = Arc::new(engine_units::view::Snapshot::default());
    loop {
        match subscription.next().await.ok_or("subscription ended")? {
            Frame::SnapshotUnits(snapshot) => units = snapshot.into_snapshot(),
            Frame::SnapshotEnd(_) => return Ok(units),
            Frame::SnapshotBegin(_) | Frame::SnapshotChunk(_) => {}
            _ => return Err("unexpected initial subscription frame".into()),
        }
    }
}

#[tokio::test]
async fn a_routed_status_watch_publishes_writes_without_an_interval_tick()
-> units::start_tests::TestResult {
    use airship_engine::{delivery as outbox, observations as runtime};
    use units::start_tests::{Fixture, TestResult, failure, service};

    async fn frame(reader: &mut UnixStream) -> TestResult<Value> {
        loop {
            let Message::Event {
                event_type, data, ..
            } = wire::receive(reader).await?
            else {
                return Err("status event missing".into());
            };
            if event_type != "host_beat" {
                assert_eq!(event_type, "host", "{data}");
                return Ok(data);
            }
        }
    }

    let fixture = Fixture::new()?;
    let service = Arc::new(service(&fixture.0).await?);
    units::completion_tests::launch_with(&service, "probe", None, 71, |_| {}).await?;
    let saved = units::snapshot(&service).await.map_err(failure)?;
    let unit = saved.units.first().ok_or("missing unit")?;
    let caller = settings::service_caller(&service).await.map_err(failure)?;
    let authorization = Authorization::for_caller(&caller, false, Some("fixture"))?;
    let (mut reader, server) = UnixStream::pair()?;
    let invocation = Invocation {
        command: CommandId::Status,
        arguments: serde_json::from_value(json!({"watch":true,"interval":"20"}))?,
        options: serde_json::from_value(json!({"host":"all"}))?,
    };
    let watch = bridge::watch(server, service.clone(), caller, "status".into(), invocation);
    let exercise = async {
        let initial = frame(&mut reader).await?;
        assert_eq!(initial["units"].as_array().map(Vec::len), Some(1));
        assert_eq!(initial["units"][0]["name"], "probe");
        let revision = initial["units"][0]["queue"]["revision"]
            .as_u64()
            .ok_or("queue revision")?;
        let observe = async |activity: &str| -> TestResult {
            let mut projection = observations::projection(&service, unit)
                .await
                .map_err(failure)?;
            projection.data = json!({"complete":true,"observation":{"activity":activity}});
            runtime::request(
                &service.writer,
                runtime::Request::Commit {
                    projection: Box::new(projection),
                    events: vec![],
                    retain: None,
                    reset: false,
                },
            )
            .await?;
            Ok(())
        };
        observe("idle").await?;
        assert_eq!(frame(&mut reader).await?["units"][0]["activity"], "idle");
        let send = outbox::Mutation {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey::generate(now())?,
            action: outbox::Action::Send {
                unit: unit.id.clone(),
                launch: Some(unit.launch_id.clone()),
                conversation_revision: None,
                text: "turn".into(),
                attachments: vec![],
                draft: false,
            },
            dry_run: false,
            answered_by: None,
        };
        outbox::request(&service.writer, outbox::Request::Mutate(Box::new(send))).await?;
        let queued = frame(&mut reader).await?;
        let queue = &queued["units"][0]["queue"];
        assert!(
            queue["revision"]
                .as_u64()
                .is_some_and(|seen| seen > revision)
        );
        assert_eq!(queue["messages"][0]["text"], "turn");
        observe("working").await?;
        assert_eq!(frame(&mut reader).await?["units"][0]["activity"], "working");
        units::completion_tests::begin(&service, "fresh", None, |_| {}).await?;
        let created = frame(&mut reader).await?;
        let rows = created["units"].as_array().ok_or("units missing")?;
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row["name"] == "fresh"));
        Ok(())
    };
    match super::tests::with_frozen_time(race(watch, exercise)).await? {
        Left(ended) => {
            ended?;
            Err("watch ended before update".into())
        }
        Right(result) => result,
    }
}

#[tokio::test]
async fn status_returns_while_a_foreign_socket_is_held_then_publishes_one_change()
-> units::start_tests::TestResult {
    use airship_engine::{
        host::tmux::{Client, Hosting, Socket},
        runtimes::ReadAdapter,
    };
    use std::{
        os::unix::fs::PermissionsExt,
        process::{Child, Command, Stdio},
    };
    use tokio::{io::AsyncWriteExt, net::UnixListener, time};

    if std::env::var_os("AIRSHIP_TEST_FOREIGN_PANE").is_some() {
        std::thread::park_timeout(super::tests::HANG_GUARD);
        return Ok(());
    }
    struct Runtime(Child);
    impl Drop for Runtime {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let fixture = units::start_tests::Fixture::new()?;
    let root = &fixture.0;
    let path = root.join("s");
    let listener = UnixListener::bind(&path)?;
    let mut service = units::start_tests::service_on(root, "fixture-host").await?;
    std::fs::write(
        service.home.join("config.json"),
        serde_json::to_vec(&json!({
            "framework":"none",
            "tmux":{"watch":[path]},
            "hosts":{"fixture-host":{"slots":20,"min_free_pct":0,"min_disk_gb":0}}
        }))?,
    )?;
    let executable = root.join("claude");
    std::fs::copy(std::env::current_exe()?, &executable)?;
    let runtime = Runtime(
        Command::new(executable)
            .arg("status_returns_while_a_foreign_socket_is_held_then_publishes_one_change")
            .env_clear()
            .env("HOME", root)
            .env("AIRSHIP_TEST_FOREIGN_PANE", "1")
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let tmux = root.join("tmux");
    std::fs::write(
        &tmux,
        r#"#!/bin/sh
[ "$1" = -S ] && [ "$2" = "$HOME/s" ] || exit 0
case "$3" in
    list-panes) exec nc -d -U "$2" ;;
    capture-pane) cat <<'SCREEN'
Shell command
  printf hello
Do you want to proceed?
❯ 1. Yes, proceed
  2. No, cancel
Enter to confirm · Esc to cancel
SCREEN
    ;;
esac
"#,
    )?;
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o700))?;
    let context = service.units.as_mut().ok_or("unit context missing")?;
    context.launcher.server = Client::new(
        tmux,
        Socket::Path(root.join("m")),
        [
            ("HOME".into(), root.as_os_str().into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("AIRSHIP_TEST_NO_SERVICES".into(), "1".into()),
        ]
        .into(),
    )?
    .managed(Hosting::Unregistered);
    context
        .read_adapters
        .insert("claude".into(), ReadAdapter::Claude);

    let own = NativeProcessInspector.inspect(std::process::id())?;
    let peer = PeerCredentials {
        uid: own.identity.uid,
        gid: own.gid,
        pid: Some(own.identity.pid),
    };
    let caller = || {
        identity::verify_local(
            peer,
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &[]),
        )
    };
    let status = async || {
        let mut caller = caller()?;
        let invocation = Invocation {
            command: CommandId::Status,
            arguments: json!({"brief":true})
                .as_object()
                .cloned()
                .ok_or("invalid status fixture")?,
            options: Default::default(),
        };
        let reply = dispatch(&service, &mut caller, &invocation, None, None)
            .await
            .map_err(units::start_tests::failure)?;
        if let Some(failure) = reply.failure {
            return Err(units::start_tests::failure(failure).into());
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(reply.data["hosts"][0]["events"].clone())
    };
    assert_eq!(status().await?, json!([]));
    let (mut held, _) = time::timeout(super::tests::HANG_GUARD, listener.accept()).await??;

    super::tests::with_frozen_time(async {
        time::advance(Duration::from_secs(11)).await;
        let (left, right) = tokio::join!(status(), status());
        assert_eq!(left?, json!([]));
        assert_eq!(right?, json!([]));

        let DbReply::Subscription(mut subscription) = service
            .writer
            .submit(DbRequest::SnapshotAndSubscribe {
                authorization: read_authorization(&caller()?),
                cursor: None,
            })
            .await?
        else {
            return Err("subscription missing".into());
        };
        while !matches!(
            subscription.next().await.ok_or("snapshot ended")?,
            Frame::SnapshotEnd(_)
        ) {}

        let row = format!("%1|{}|fixture|0||sample|shell||||80|24\n", runtime.0.id());
        held.write_all(row.as_bytes()).await?;
        held.shutdown().await?;
        drop(held);
        let frame = subscription.next().await;
        assert!(matches!(frame, Some(Frame::ResyncRequired)));
        service.jobs.drain().await;

        let events = status().await?;
        assert_eq!(events.as_array().map(Vec::len), Some(1));
        assert_eq!(events[0]["unit"], format!("{}:%1", path.display()));
        assert_eq!(events[0]["type"], "blocked");
        assert_eq!(
            listener
                .into_std()?
                .accept()
                .err()
                .map(|error| error.kind()),
            Some(io::ErrorKind::WouldBlock)
        );
        Ok(())
    })
    .await?
}

#[test]
fn unchanged_status_is_reused_until_the_store_changes() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(engine_units::new_launch_id()?);
    std::fs::create_dir(&root)?;
    let outcome = memo_fixture(&root);
    std::fs::remove_dir_all(root)?;
    outcome
}

fn memo_fixture(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let uid = std::fs::metadata(root)?.uid();
    let paths = Paths::resolve(&root.join("home"), uid)?;
    let writer = Arc::new(Writer::open(
        paths,
        "fixture-host".into(),
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )?);
    let runtime = crate::client::runtime().map_err(|e| io::Error::other(e.message))?;
    runtime.block_on(async {
        let (stop, _) = watch::channel(false);
        let service = Service {
            writer,
            home: root.join("home"),
            host: "fixture-host".into(),
            uid,
            roots: Default::default(),
            units: None,
            generation: String::new(),
            stop,
            ingress: Arc::new(Semaphore::new(1024)),
            jobs: Default::default(),
            tick_gate: Default::default(),
            completion_schedule: Default::default(),
            maintenance: false.into(),
            maintenance_owner: false,
            identity_maintenance: false.into(),
            upgrade_maintenance: false.into(),
            connections: Default::default(),
            uninstall: Default::default(),
        };
        let builds = std::sync::atomic::AtomicUsize::new(0);
        let build = || async {
            Ok(json!({"build": builds.fetch_add(1, std::sync::atomic::Ordering::Relaxed)}))
        };
        let message = |failure: ErrorRecord| io::Error::other(failure.message);
        for _ in 0..3 {
            let (memo, _) = status_memo::reuse(&service, false, build)
                .await
                .map_err(message)?;
            assert_eq!(memo.host["build"], 0);
        }
        let (brief, _) = status_memo::reuse(&service, true, build)
            .await
            .map_err(message)?;
        assert_eq!(brief.host["build"], 1);
        airship_engine::notifications::request(
            &service.writer,
            airship_engine::notifications::Request::AppSeen,
        )
        .await?;
        status_memo::reuse(&service, false, || async {
            let (refreshed, _) = status_memo::reuse(&service, false, build).await?;
            assert_eq!(refreshed.host["build"], 2);
            Ok(json!({"build":"late"}))
        })
        .await
        .map_err(message)?;
        let (reused, _) = status_memo::reuse(&service, false, build)
            .await
            .map_err(message)?;
        assert_eq!(reused.host["build"], 2);
        assert!(status_memo::app_seen_due(&service.home));
        assert!(!status_memo::app_seen_due(&service.home));
        Ok(())
    })
}

#[test]
fn oversized_status_is_an_explicit_failure() {
    let mut host = empty_host("fixture-host", vec![], false);
    host["units"] = json!([{"name":"x".repeat(256 * 1024)}]);
    assert!(bound_status(&mut host).is_err_and(|failure| failure.code == "store_busy"));
    assert!(crate::client::complete_status_snapshot("fixture-host", &mut Value::Null).is_err());
}

fn sized_unit(name: &str, phase: &str, activity: &str, finished: Option<u64>) -> Value {
    json!({"id":format!("fixture-host:{name}"),"name":name,"host":"fixture-host","phase":phase,
        "activity":activity,"finished":finished,"started":1,"last_message":"m".repeat(2000)})
}

fn unit_names(host: &Value) -> Vec<&str> {
    host["units"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|unit| unit["name"].as_str())
        .collect()
}

#[test]
fn stopped_units_are_omitted_oldest_first_until_the_frame_fits()
-> Result<(), Box<dyn std::error::Error>> {
    let mut host = empty_host("fixture-host", vec![], false);
    let mut units = Vec::new();
    for index in 0..300_u64 {
        let finished = 1000 + (index * 7) % 300;
        units.push(sized_unit(
            &format!("stopped-{finished}"),
            "stopped",
            "stopped",
            Some(finished),
        ));
        if index % 30 == 0 {
            units.push(sized_unit(&format!("live-{index}"), "live", "idle", None));
        }
    }
    units.push(sized_unit("moving", "stopped", "moving", Some(1)));
    host["units"] = json!(units);
    let before = host.clone();
    bound_status(&mut host).map_err(|failure| failure.message)?;

    let size = serde_json::to_vec(&host)?.len();
    assert!(size <= 256 * 1024 && size > 220 * 1024, "{size}");
    let kept = unit_names(&host);
    let omitted = 311 - kept.len() as u64;
    assert!(omitted > 0 && omitted.is_multiple_of(16), "{omitted}");
    assert_eq!(host["stopped_omitted"], omitted);
    let expected: Vec<&str> = unit_names(&before)
        .into_iter()
        .filter(|name| {
            name.strip_prefix("stopped-")
                .and_then(|at| at.parse::<u64>().ok())
                .is_none_or(|at| at >= 1000 + omitted)
        })
        .collect();
    assert_eq!(kept, expected);
    let live = |host: &Value| -> Vec<Value> {
        host["units"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|unit| unit["activity"] != "stopped")
            .cloned()
            .collect()
    };
    assert_eq!(live(&host), live(&before));

    let settled = host.clone();
    bound_status(&mut host).map_err(|failure| failure.message)?;
    assert_eq!(host, settled);
    Ok(())
}

#[test]
fn oversized_live_units_lose_only_their_largest_optional_fields()
-> Result<(), Box<dyn std::error::Error>> {
    let mut host = empty_host("fixture-host", vec![], false);
    let mut chatty = sized_unit("chatty", "live", "idle", None);
    chatty["last_message"] = json!("x".repeat(200 * 1024));
    let mut queued = sized_unit("queued", "live", "working", None);
    queued["queue"] = json!({"messages":[{"id":"a","text":"q".repeat(150 * 1024)}]});
    host["units"] = json!([chatty, queued, sized_unit("ended", "live", "done", Some(5))]);
    bound_status(&mut host).map_err(|failure| failure.message)?;
    assert_eq!(unit_names(&host), ["chatty", "queued"]);
    assert_eq!(host["stopped_omitted"], 1);
    assert!(host["units"][0].get("last_message").is_none());
    assert_eq!(host["units"][0]["fields_omitted"], json!(["last_message"]));
    assert!(host["units"][1].get("fields_omitted").is_none());
    assert!(host["units"][1]["queue"].is_object());

    let mut small = empty_host("fixture-host", vec![], false);
    small["units"] = json!([sized_unit("ended", "stopped", "stopped", Some(5))]);
    let before = small.clone();
    bound_status(&mut small).map_err(|failure| failure.message)?;
    assert_eq!(small, before);
    Ok(())
}

#[test]
fn a_growing_live_message_keeps_the_same_stopped_units() -> Result<(), Box<dyn std::error::Error>> {
    let mut kept = Vec::new();
    for growth in 0..16 {
        let mut host = empty_host("fixture-host", vec![], false);
        let mut live = sized_unit("live", "live", "working", None);
        live["last_message"] = json!("m".repeat(1000 + growth * 500));
        let mut units = vec![live];
        for finished in 1000..1300 {
            let name = format!("stopped-{finished}");
            units.push(sized_unit(&name, "stopped", "stopped", Some(finished)));
        }
        host["units"] = json!(units);
        bound_status(&mut host).map_err(|failure| failure.message)?;
        kept.push(unit_names(&host).join(","));
    }
    kept.dedup();
    assert!(kept.len() <= 2, "{} different kept sets", kept.len());
    Ok(())
}

#[test]
fn finished_lanes_are_omitted_before_older_threads_of_other_roles()
-> Result<(), Box<dyn std::error::Error>> {
    let mut host = empty_host("fixture-host", vec![], false);
    let mut units = Vec::new();
    for index in 0..150_u64 {
        let mut agent = sized_unit(&format!("agent-{index}"), "stopped", "stopped", Some(index));
        agent["role"] = json!("agent");
        let mut lane = sized_unit(
            &format!("lane-{index}"),
            "stopped",
            "done",
            Some(1000 + index),
        );
        lane["role"] = json!("lane");
        lane["caps"] = json!({"restart": index == 0});
        units.extend([agent, lane]);
    }
    host["units"] = json!(units);
    let mut crowded = host.clone();
    bound_status(&mut host).map_err(|failure| failure.message)?;
    let agents_left = host["stopped_omitted"]
        .as_u64()
        .and_then(|omitted| (150 + 149_u64).checked_sub(omitted))
        .and_then(|left| usize::try_from(left).ok())
        .ok_or("missing count")?;
    assert!(agents_left < 150);
    let kept = unit_names(&host);
    assert_eq!(
        kept.iter()
            .filter(|name| name.starts_with("agent-"))
            .count(),
        agents_left
    );
    assert!(kept.contains(&"lane-0"));
    assert!(
        kept.iter()
            .all(|name| name.starts_with("agent-") || *name == "lane-0")
    );

    for unit in crowded["units"].as_array_mut().into_iter().flatten() {
        if unit["role"] == "agent" {
            unit["last_message"] = json!("");
        }
    }
    bound_status(&mut crowded).map_err(|failure| failure.message)?;
    let kept = unit_names(&crowded);
    assert_eq!(
        kept.iter()
            .filter(|name| name.starts_with("agent-"))
            .count(),
        150
    );
    assert!(kept.contains(&"lane-149") && !kept.contains(&"lane-1"));
    Ok(())
}

#[test]
fn live_units_lose_every_message_before_any_queue_and_name_what_is_missing()
-> Result<(), Box<dyn std::error::Error>> {
    let mut host = empty_host("fixture-host", vec![], false);
    let units: Vec<Value> = (0..3)
        .map(|index| {
            let mut unit = sized_unit(&format!("live-{index}"), "live", "working", None);
            let size = (100 + index * 10) * 1024;
            unit["queue"] = json!({"revision":index,"messages":[{"id":"a","text":"q".repeat(size),"status":"pending"}]});
            unit
        })
        .collect();
    host["units"] = json!(units);
    bound_status(&mut host).map_err(|failure| failure.message)?;
    assert!(serde_json::to_vec(&host)?.len() <= 256 * 1024);
    let omitted: Vec<&Value> = (0..3)
        .map(|index| &host["units"][index]["fields_omitted"])
        .collect();
    assert_eq!(omitted[0], &json!(["last_message"]));
    assert_eq!(omitted[1], &json!(["last_message"]));
    assert_eq!(omitted[2], &json!(["last_message", "queue"]));
    assert!(host["units"][1]["queue"].is_object() && host["units"][2].get("queue").is_none());
    assert_eq!(host["units"][2]["queue_revision"], 2);
    assert!(host["units"][1].get("queue_revision").is_none());
    Ok(())
}

#[test]
fn an_omitted_queue_still_changes_the_frame_when_its_revision_moves()
-> Result<(), Box<dyn std::error::Error>> {
    let frame = |revision: u64, status: &str| -> Result<Value, String> {
        let mut host = empty_host("fixture-host", vec![], false);
        let mut unit = sized_unit("live", "live", "working", None);
        unit["queue"] = json!({"revision":revision,"messages":[{"id":"a","text":"q".repeat(300 * 1024),"status":status}]});
        host["units"] = json!([unit]);
        bound_status(&mut host).map_err(|failure| failure.message)?;
        Ok(host)
    };
    let delivering = frame(4, "delivering")?;
    assert!(delivering["units"][0].get("queue").is_none());
    assert_eq!(delivering, frame(4, "delivering")?);
    assert_ne!(delivering, frame(5, "delivered")?);
    let mut again = delivering.clone();
    bound_status(&mut again).map_err(|failure| failure.message)?;
    assert_eq!(again, delivering);
    Ok(())
}

tokio::task_local! {
    pub(super) static FRAMEWORK_READS: std::cell::Cell<usize>;
}

mod frameworks;
