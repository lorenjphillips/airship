use super::*;
use airship_engine::transport::{
    AuthenticatedChannel, ChannelPool, Enrollment, ForwardRequest, ServiceIdentity, TrustStore,
};
use airship_protocol::ipc::TargetScope;
use std::os::unix::fs::DirBuilderExt;

pub(in crate::service) type TestResult<T = ()> =
    Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(in crate::service) struct Fixture(pub(in crate::service) PathBuf);
impl Fixture {
    pub(in crate::service) fn new() -> TestResult<Self> {
        let root = std::env::temp_dir().join(format!("cross-host-{}", units::new_launch_id()?));
        std::fs::DirBuilder::new().mode(0o700).create(&root)?;
        Ok(Self(root))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
pub(in crate::service) fn failure(error: ErrorRecord) -> io::Error {
    io::Error::other(format!("{}: {}", error.code, error.message))
}
pub(in crate::service) fn local(
    uid: u32,
    host: &str,
    unit: &str,
    launch: &str,
) -> TestResult<VerifiedCaller> {
    let inspector = super::super::status_tests::Inspector(uid);
    Ok(identity::verify_local(
        PeerCredentials {
            uid,
            gid: uid,
            pid: Some(42),
        },
        &inspector,
        &scope(
            host,
            uid,
            &[ManagedRoot {
                process: inspector.inspect(42)?.identity,
                unit_id: unit.into(),
                launch_id: launch.into(),
                restrictions: identity::Restrictions::default(),
                known_descendants: Vec::new(),
            }],
        ),
    )?)
}
#[test]
fn whoami_reports_what_a_unit_may_do() -> TestResult {
    let caller = local(42, "host-test", "planner", "launch")?;
    let shown = super::super::public::public_whoami(&caller, "host-test").map_err(failure)?;
    let may = |right: &str| shown["may"][right] == true;
    assert!(may("start") && may("move") && may("send") && may("ask"));
    assert!(!may("answer") && !may("ask_as") && !may("change_permissions"));
    Ok(())
}

pub(in crate::service) async fn delegated(
    root: &Path,
    metadata: bool,
    restrictions: identity::Restrictions,
) -> TestResult<(
    VerifiedCaller,
    AuthenticatedChannel<tokio::io::DuplexStream>,
    AuthenticatedChannel<tokio::io::DuplexStream>,
)> {
    let uid = std::fs::metadata(root)?.uid();
    let a = ServiceIdentity::generate(
        &Paths::resolve(&root.join("origin"), uid)?,
        "origin",
        "generation-a",
    )?;
    let b = ServiceIdentity::generate(
        &Paths::resolve(&root.join("destination"), uid)?,
        "destination",
        "generation-b",
    )?;
    let ta = TrustStore::new(&a);
    let tb = TrustStore::new(&b);
    ta.enroll(Enrollment {
        endpoint: b.endpoint().clone(),
        certificate: b.certificate(),
    })?;
    tb.enroll(Enrollment {
        endpoint: a.endpoint().clone(),
        certificate: a.certificate(),
    })?;
    let (left, right) = tokio::io::duplex(65536);
    let pool_a = ChannelPool::new();
    let pool_b = ChannelPool::new();
    let (origin, destination) = tokio::join!(
        AuthenticatedChannel::connect(left, &a, &ta, &b.endpoint().identity, &pool_a),
        AuthenticatedChannel::accept_enrolled(right, &b, &tb, &pool_b),
    );
    let mut origin = origin?;
    let mut destination = destination?;
    let mut caller = local(uid, "origin", "parent-unit", "parent-launch")?;
    caller.narrow(&identity::CallerHints {
        restrictions,
        ..Default::default()
    });
    if metadata {
        caller.bind_served_unit(identity::ServedUnit {
            origin_host: Some("origin".into()),
            unit_id: "parent-unit".into(),
            launch_id: "parent-launch".into(),
            parent: Some("ancestor".into()),
        })?;
    }
    let (response, verified) = tokio::join!(
        origin.forward(
            ForwardRequest {
                invocation: invocation(root),
                body: None,
                request_key: request_key()?,
                scope: TargetScope {
                    host: "destination".into(),
                    unit: None
                },
                remaining: Duration::from_secs(20),
                policy_revision: 0,
            },
            &caller
        ),
        async {
            let request = destination.receive_request().await?;
            let verified = identity::verify_delegate(&request, &identity::Restrictions::default())?;
            destination
                .respond(
                    &request,
                    Message::Reply {
                        id: request.request().request_key.random.clone(),
                        exit: 0,
                        envelope: Envelope::success("start", "destination", json!({})),
                        operation_id: None,
                    },
                )
                .await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(verified)
        }
    );
    response?;
    Ok((verified?, origin, destination))
}
pub(in crate::service) fn request_key() -> TestResult<airship_protocol::ipc::RequestKey> {
    Ok(airship_protocol::ipc::RequestKey {
        random: units::new_launch_id()?,
        issued_at: now(),
    })
}
pub(in crate::service) fn invocation(root: &Path) -> Invocation {
    Invocation {
        command: CommandId::Start,
        arguments: serde_json::Map::from_iter([
            ("role".into(), json!("agent")),
            ("name".into(), json!("child")),
            ("runtime".into(), json!("stub")),
            ("cwd".into(), json!(root)),
        ]),
        options: Default::default(),
    }
}
pub(in crate::service) async fn service(root: &Path) -> TestResult<Service> {
    service_on(root, "destination").await
}

pub(in crate::service) async fn service_on(root: &Path, host: &str) -> TestResult<Service> {
    service_at(root, host, Arc::new(SystemClock)).await
}

pub(in crate::service) async fn service_at(
    root: &Path,
    host: &str,
    clock: Arc<dyn storage::Clock>,
) -> TestResult<Service> {
    let uid = std::fs::metadata(root)?.uid();
    let paths = Paths::resolve(&root.join("service"), uid)?;
    let writer = Arc::new(Writer::open(
        paths.clone(),
        host.into(),
        clock,
        DecisionLimits::default(),
    )?);
    std::fs::write(
        paths.home().join("config.json"),
        serde_json::to_vec(&json!({
            "framework":"none","hosts":{host:{"slots":20,"min_free_pct":0,"min_disk_gb":0,"permissions":{"mode":"ask"}}}
        }))?,
    )?;
    let roots = Arc::new(RwLock::new(Vec::new()));
    let context = Context {
        launcher: Launcher {
            writer: writer.clone(),
            paths: paths.clone(),
            roots: roots.clone(),
            server: Client::new(
                "/fixture/tmux".into(),
                Socket::Path(root.join("tmux.sock")),
                Default::default(),
            )?
            .managed(Hosting::Unregistered),
        },
        observers: Default::default(),
        framework: "none".into(),
        gate: Default::default(),
        signing_out: Default::default(),
        move_input_gate: Default::default(),
        inputs: Default::default(),
        lane_passes: Default::default(),
        held: Default::default(),
        finished: Default::default(),
        reconciled: Default::default(),
        audit: Default::default(),
        authority: Default::default(),
        snapshot: Default::default(),
        list: Default::default(),
        runtimes: BTreeMap::from([(
            "stub".into(),
            Arc::new(airship_engine::runtimes::stub::Stub {
                executable: root.join("synthetic-runtime"),
            }) as Arc<dyn Runtime + Send + Sync>,
        )]),
        read_adapters: Default::default(),
    };
    let DbReply::Status(status) = writer.submit(DbRequest::ReadStatus).await? else {
        return Err("status missing".into());
    };
    let (stop, _) = watch::channel(false);
    Ok(Service {
        writer,
        home: paths.home().into(),
        host: host.into(),
        uid,
        roots,
        units: Some(context),
        generation: status.cursor.generation,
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
    })
}
pub(in crate::service) fn run(future: impl std::future::Future<Output = TestResult>) -> TestResult {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(guarded(future))
}

pub(super) async fn guarded(work: impl std::future::Future<Output = TestResult>) -> TestResult {
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (alarm, expired) = tokio::sync::oneshot::channel();
    let timer = std::thread::Builder::new().spawn(move || {
        if stopped.recv_timeout(crate::service::tests::HANG_GUARD)
            == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        {
            let _ = alarm.send(());
        }
    })?;
    let result = race(work, expired).await;
    drop(stop);
    timer.join().map_err(|_| "hang guard panicked")?;
    match result {
        Left(result) => result,
        Right(_) => Err("service test exceeded the wall clock limit".into()),
    }
}

#[test]
fn delegated_unit_start_records_origin_parent_and_preserves_local_lookup() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let (mut caller, _origin, _destination) =
            delegated(&fixture.0, true, Default::default()).await?;
        let served = served_unit(&service, &caller)
            .await
            .map_err(failure)?
            .ok_or("served unit missing")?;
        assert_eq!(served.origin_host.as_deref(), Some("origin"));
        assert_eq!(served.launch_id, "parent-launch");
        assert_eq!(served.parent.as_deref(), Some("ancestor"));
        let (_, receipt) = dispatch(
            &service,
            &mut caller,
            &invocation(&fixture.0),
            Some(request_key()?),
        )
        .await
        .map_err(failure)?;
        assert!(receipt.is_some());
        let saved = snapshot(&service).await.map_err(failure)?;
        let unit = saved.units.first().ok_or("child missing")?;
        assert_eq!(unit.spec.parent.as_deref(), Some("origin:parent-unit"));
        assert_eq!(unit.spec.permissions, "ask");
        let local_identity = local(service.uid, &service.host, &unit.id, &unit.launch_id)?;
        let served = served_unit(&service, &local_identity)
            .await
            .map_err(failure)?
            .ok_or("local served missing")?;
        assert_eq!(served.origin_host, None);
        assert_eq!(served.unit_id, unit.id);
        assert_eq!(served.launch_id, unit.launch_id);
        assert_eq!(served.parent, unit.spec.parent);
        for (id, launch) in [
            (unit.id.as_str(), "stale"),
            ("unknown", unit.launch_id.as_str()),
        ] {
            let local = local(service.uid, &service.host, id, launch)?;
            assert_eq!(
                served_unit(&service, &local)
                    .await
                    .err()
                    .map(|error| error.code),
                Some("caller_unverified".into())
            );
        }
        let process = NativeProcessInspector.inspect(std::process::id())?;
        let managed = ManagedRoot {
            process: process.identity.clone(),
            unit_id: unit.id.clone(),
            launch_id: unit.launch_id.clone(),
            restrictions: Default::default(),
            known_descendants: Vec::new(),
        };
        units::request(
            &service.writer,
            Request::Receipt {
                launch: unit.launch_id.clone(),
                pane: "%1".into(),
                root: storage::LaunchRoot::from_managed(&managed, process.gid, now()),
            },
        )
        .await?;
        let mut local_identity = identity::verify_local(
            PeerCredentials {
                uid: service.uid,
                gid: process.gid,
                pid: Some(process.identity.pid),
            },
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &[managed]),
        )?;
        assert!(matches!(local_identity.principal(), Principal::Unit { .. }));
        let mut local_start = invocation(&fixture.0);
        local_start
            .arguments
            .insert("name".into(), json!("local-child"));
        dispatch(
            &service,
            &mut local_identity,
            &local_start,
            Some(request_key()?),
        )
        .await
        .map_err(failure)?;
        let saved = snapshot(&service).await.map_err(failure)?;
        let local_child = saved
            .units
            .iter()
            .find(|unit| unit.name == "local-child")
            .ok_or("local child missing")?;
        assert_eq!(local_child.spec.parent.as_ref(), Some(&unit.id));
        Ok(())
    })
}

#[test]
fn delegated_unit_start_refuses_missing_proof_and_stricter_policy() -> TestResult {
    run(async {
        for case in 0..3 {
            let fixture = Fixture::new()?;
            let service = service(&fixture.0).await?;
            let (mut caller, _origin, _destination) = delegated(
                &fixture.0,
                case != 0,
                identity::Restrictions {
                    read_only: case == 1,
                    ..Default::default()
                },
            )
            .await?;
            let mut invocation = invocation(&fixture.0);
            if case == 2 {
                invocation
                    .arguments
                    .insert("permissions".into(), json!("unattended"));
            }
            let refusal = dispatch(&service, &mut caller, &invocation, Some(request_key()?))
                .await
                .err()
                .ok_or("start accepted")?;
            assert_eq!(
                refusal.code,
                [
                    "caller_unverified",
                    "operator_only",
                    "permissions_exceed_host"
                ][case]
            );
            assert!(snapshot(&service).await.map_err(failure)?.units.is_empty());
        }
        Ok(())
    })
}

#[test]
fn start_refuses_prompt_paths_and_prompts_over_the_operation_limit() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let (mut caller, _origin, _destination) =
            delegated(&fixture.0, true, Default::default()).await?;
        let path = fixture.0.join("prompt.md");
        std::fs::write(&path, "Synthetic prompt")?;
        let escaped = airship_engine::operations::OPERATION_LIMIT / 2 + 1;
        for (key, value, code) in [
            ("prompt_file", json!(path), "invalid_value"),
            ("prompt", json!("\n".repeat(escaped)), "content_too_large"),
            (
                "prompt",
                json!("x".repeat(9 * 1024 * 1024)),
                "content_too_large",
            ),
        ] {
            for dry_run in [true, false] {
                let mut start = invocation(&fixture.0);
                start.arguments.insert(key.into(), value.clone());
                start.options.insert("dry_run".into(), json!(dry_run));
                let refusal = dispatch(&service, &mut caller, &start, Some(request_key()?))
                    .await
                    .err()
                    .ok_or("start accepted")?;
                assert_eq!(refusal.code, code);
                if code == "content_too_large" {
                    assert_eq!(
                        refusal.details["limit"],
                        airship_engine::operations::OPERATION_LIMIT
                    );
                }
                assert!(refusal.hint.is_some());
            }
        }
        let key = request_key()?;
        let mut start = invocation(&fixture.0);
        start
            .arguments
            .insert("request_id".into(), json!("synthetic-request"));
        start.arguments.insert("prompt".into(), json!(""));
        let metadata = airship_engine::operations::operation_payload(
            "start",
            &serde_json::to_value(&start)?,
            key.issued_at,
        )?;
        let largest = airship_engine::operations::OPERATION_LIMIT - metadata.len();
        for dry_run in [true, false] {
            start.options.insert("dry_run".into(), json!(dry_run));
            start.arguments["prompt"] = json!("x".repeat(largest - 32));
            let refusal = dispatch(&service, &mut caller, &start, Some(key.clone()))
                .await
                .err()
                .ok_or("oversized arguments accepted")?;
            assert_eq!(refusal.code, "content_too_large");
            assert!(refusal.details["limit"].is_null());
            assert!(refusal.hint.is_some());
            assert!(!refusal.message.contains("xxx"));
        }
        assert!(snapshot(&service).await.map_err(failure)?.units.is_empty());
        start.arguments["prompt"] = json!("x".repeat(64 * 1024));
        let mut operations = Vec::new();
        for _ in 0..2 {
            let (_, receipt) = dispatch(&service, &mut caller, &start, Some(key.clone()))
                .await
                .map_err(failure)?;
            operations.push(receipt.ok_or("receipt missing")?.operation);
        }
        assert_eq!(operations[0], operations[1]);
        assert_eq!(snapshot(&service).await.map_err(failure)?.units.len(), 1);
        Ok(())
    })
}

#[test]
fn delegated_unit_start_rejects_forged_request_identity() {
    for field in [
        "unit",
        "unit_id",
        "launch_id",
        "parent",
        "caller",
        "served_unit",
        "origin_host",
    ] {
        for options in [false, true] {
            let mut forged = invocation(Path::new("/fixture"));
            if options {
                forged.options.insert(field.into(), json!("forged"));
            } else {
                forged.arguments.insert(field.into(), json!("forged"));
            }
            assert!(crate::cli::validate_invocation(&forged).is_err(), "{field}");
        }
    }
}

#[path = "units/accounts_tests.rs"]
mod accounts;

#[test]
fn show_only_returns_finished_receipts_for_the_current_runner_launch() -> TestResult {
    use units::steps::{self, Step};

    run(async {
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        let context = service.units.as_mut().ok_or("missing unit context")?;
        let adapter = context.runtimes["stub"].read_adapter();
        context.read_adapters.insert("stub".into(), adapter);
        let inspector = super::super::status_tests::Inspector(service.uid);
        let mut caller = identity::verify_local(
            PeerCredentials {
                uid: service.uid,
                gid: service.uid,
                pid: Some(42),
            },
            &inspector,
            &scope(&service.host, service.uid, &[]),
        )?;
        let mut begin = Begin {
            authorization: Authorization::for_caller(&caller, false, Some("fixture"))?,
            generation: service.generation.clone(),
            key: RequestKey::generate(now())?,
            command: "start".into(),
            payload: json!({"name":"review"}),
            name: "review".into(),
            spec: Some(Box::new(serde_json::from_value(json!({
                "role":"lane","runtime":"stub","cwd":fixture.0,"permissions":"ask","framework":"none",
                "tags":{},"capabilities":[],"oneshot":true,
                "runner":{"argv":["/fixture/runner"],"directory":fixture.0,"specification":{}},
                "launch":{"unit":"review","cwd":fixture.0,"unit_dir":fixture.0,"mode":"tui",
                    "permission":"ask","allow":[],"extra_dirs":[],"env":{(adapter.home_variable()):fixture.0}}
            }))?)),
            launch_id: units::new_launch_id()?,
            slots: 2,
            settled: None,
            dry_run: false,
        };
        let writer = &service.writer;
        let Reply::Accepted { unit, .. } =
            units::request(writer, Request::Begin(Box::new(begin.clone()))).await?
        else {
            return Err("runner not accepted".into());
        };
        let root = ManagedRoot {
            process: inspector.inspect(42)?.identity,
            unit_id: unit.id.clone(),
            launch_id: unit.launch_id.clone(),
            restrictions: Default::default(),
            known_descendants: vec![],
        };
        units::request(
            writer,
            Request::Receipt {
                launch: unit.launch_id.clone(),
                pane: "%1".into(),
                root: storage::LaunchRoot::from_managed(&root, service.uid, now()),
            },
        )
        .await?;
        let runner = local(service.uid, &service.host, &unit.id, &unit.launch_id)?;
        let authorization = Authorization::for_caller(&runner, false, None)?;
        let show = Invocation {
            command: CommandId::Show,
            arguments: serde_json::Map::from_iter([("target".into(), json!(unit.id))]),
            options: Default::default(),
        };
        let result = json!({"status":"ok","summary":"Checks passed"});
        for finished in [false, true] {
            let mut step = steps::request(
                writer,
                steps::Request::Begin {
                    authorization: authorization.clone(),
                    step: Box::new(Step {
                        policy_revision: 0,
                        revision: 0,
                        unit_id: unit.id.clone(),
                        launch_id: unit.launch_id.clone(),
                        key: "_finish".into(),
                        session_id: String::new(),
                        runtime: "stub".into(),
                        provider: None,
                        phase: "intent".into(),
                        result: None,
                        runner: None,
                        execution: None,
                    }),
                    again: finished,
                },
            )
            .await?
            .ok_or("missing intent")?;
            for phase in ["running", "finished"] {
                step = steps::request(
                    writer,
                    steps::Request::Transition {
                        authorization: authorization.clone(),
                        unit: unit.id.clone(),
                        launch: unit.launch_id.clone(),
                        key: step.key,
                        revision: step.revision,
                        phase: phase.into(),
                        result: (phase == "finished")
                            .then(|| json!({"finished":finished,"result":result})),
                    },
                )
                .await?
                .ok_or("missing step")?;
            }
            let (data, _) = dispatch(&service, &mut caller, &show, None)
                .await
                .map_err(failure)?;
            assert_eq!(
                data["result"],
                if finished {
                    result.clone()
                } else {
                    Value::Null
                }
            );
            assert_eq!(data["unit"]["result"], data["result"]);
            assert_eq!(data["lean"], "off");
        }
        begin.spec.as_mut().ok_or("missing spec")?.launch.lean = true;
        begin.command = "restart".into();
        begin.key = RequestKey::generate(now())?;
        begin.launch_id = units::new_launch_id()?;
        let launch = begin.launch_id.clone();
        let Reply::Accepted { unit: pending, .. } =
            units::request(writer, Request::Begin(Box::new(begin))).await?
        else {
            return Err("restart not accepted".into());
        };
        units::request(
            writer,
            Request::Transition {
                unit: unit.id.clone(),
                operation: pending.operation_id.clone(),
                phase: "stopped".into(),
                diagnostic: None,
            },
        )
        .await?;
        units::request(
            writer,
            Request::Replace {
                unit: unit.id,
                operation: pending.operation_id,
                launch: launch.clone(),
                permissions: "ask".into(),
            },
        )
        .await?;
        let (data, _) = dispatch(&service, &mut caller, &show, None)
            .await
            .map_err(failure)?;
        assert_eq!(data["unit"]["launch_id"], launch);
        assert_eq!(data["result"], Value::Null);
        assert_eq!(data["unit"]["result"], Value::Null);
        assert_eq!(data["lean"], "on");
        let supported = service.units.as_ref().ok_or("unit context")?.runtimes["stub"].clone();
        let unsupported: Arc<dyn Runtime + Send + Sync> =
            Arc::new(airship_engine::runtimes::codex::Codex::default());
        let saved = snapshot(&service).await.map_err(failure)?;
        let unit = saved.units.first().ok_or("missing unit")?;
        let root = ManagedRoot {
            process: inspector.inspect(42)?.identity,
            unit_id: unit.id.clone(),
            launch_id: launch.clone(),
            restrictions: Default::default(),
            known_descendants: vec![],
        };
        units::request(
            &service.writer,
            Request::Receipt {
                launch: launch.clone(),
                pane: "%2".into(),
                root: storage::LaunchRoot::from_managed(&root, service.uid, now()),
            },
        )
        .await?;
        let runner = local(service.uid, &service.host, &unit.id, &launch)?;
        let authorization = Authorization::for_caller(&runner, false, None)?;
        for (lane_adapter, execution_adapter, expected) in [
            (supported.clone(), unsupported.clone(), "unsupported"),
            (unsupported, supported, "on"),
        ] {
            let context = service.units.as_mut().ok_or("unit context")?;
            context.runtimes.insert("stub".into(), lane_adapter);
            context
                .runtimes
                .insert("override".into(), execution_adapter);
            let (data, _) = dispatch(&service, &mut caller, &show, None)
                .await
                .map_err(failure)?;
            assert_eq!(
                data["lean"],
                if expected == "on" {
                    "unsupported"
                } else {
                    "on"
                }
            );
            let mut step = steps::request(
                &service.writer,
                steps::Request::Begin {
                    authorization: authorization.clone(),
                    step: Box::new(Step {
                        policy_revision: 0,
                        revision: 0,
                        unit_id: unit.id.clone(),
                        launch_id: launch.clone(),
                        key: "override".into(),
                        session_id: String::new(),
                        runtime: "override".into(),
                        provider: None,
                        phase: "intent".into(),
                        result: None,
                        runner: None,
                        execution: None,
                    }),
                    again: true,
                },
            )
            .await?
            .ok_or("missing override step")?;
            let (data, _) = dispatch(&service, &mut caller, &show, None)
                .await
                .map_err(failure)?;
            assert_eq!(data["unit"]["runtime"], "stub");
            assert_eq!(data["lean"], expected);
            for phase in ["running", "finished"] {
                step = steps::request(
                    &service.writer,
                    steps::Request::Transition {
                        authorization: authorization.clone(),
                        unit: unit.id.clone(),
                        launch: launch.clone(),
                        key: step.key,
                        revision: step.revision,
                        phase: phase.into(),
                        result: (phase == "finished").then(|| json!({"status":"ok"})),
                    },
                )
                .await?
                .ok_or("missing override transition")?;
            }
        }
        Ok(())
    })
}

#[test]
fn guarded_refresh_refuses_busy_and_cooling_sessions() -> TestResult {
    use crate::service::{session_cmds, settings};
    use airship_engine::units::session_ops;

    run(async {
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        let mut caller = settings::service_caller(&service).await.map_err(failure)?;
        let mut start = invocation(&fixture.0);
        start.arguments.insert("cap".into(), json!("+refresh"));
        dispatch(&service, &mut caller, &start, Some(request_key()?))
            .await
            .map_err(failure)?;
        let saved = snapshot(&service).await.map_err(failure)?;
        let unit = saved.units.first().ok_or("child missing")?;
        let context = service.units.as_mut().ok_or("missing unit context")?;
        context
            .read_adapters
            .insert("stub".into(), airship_engine::runtimes::ReadAdapter::Codex);
        let root = ManagedRoot {
            process: super::super::status_tests::Inspector(service.uid)
                .inspect(42)?
                .identity,
            unit_id: unit.id.clone(),
            launch_id: unit.launch_id.clone(),
            restrictions: Default::default(),
            known_descendants: vec![],
        };
        units::request(
            &service.writer,
            Request::Receipt {
                launch: unit.launch_id.clone(),
                pane: "%1".into(),
                root: storage::LaunchRoot::from_managed(&root, service.uid, now()),
            },
        )
        .await?;
        units::request(
            &service.writer,
            Request::Transition {
                unit: unit.id.clone(),
                operation: unit.operation_id.clone(),
                phase: "live".into(),
                diagnostic: Some("busy".into()),
            },
        )
        .await?;
        let refresh = Invocation {
            command: CommandId::Refresh,
            arguments: serde_json::from_value(json!({"target":unit.id,"launch_id":unit.launch_id,
                "conversation_revision":unit.conversation_revision.to_string()}))?,
            options: Default::default(),
        };
        let refused = session_cmds::dispatch(&service, &mut caller, &refresh, Some(request_key()?))
            .await
            .err()
            .ok_or("busy session accepted")?;
        assert_eq!(refused.code, "busy");
        assert_eq!(refused.message, "input gate closed");
        session_ops::request(
            &service.writer,
            session_ops::Request::Refresh(Box::new(session_ops::Transition {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                expected: None,
                cycle: None,
                cooldown_until: now() + 60,
                ..Default::default()
            })),
        )
        .await?;
        let refused = session_cmds::dispatch(&service, &mut caller, &refresh, Some(request_key()?))
            .await
            .err()
            .ok_or("cooling session accepted")?;
        assert_eq!(refused.code, "busy");
        assert!(refused.message.contains("cooling down"));
        assert!(
            session_cmds::state(&service, &unit.id)
                .await
                .map_err(failure)?
                .refresh
                .is_none()
        );
        Ok(())
    })
}

#[test]
fn launches_of_one_role_at_the_same_moment_all_succeed() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    run(async {
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        let bin = service.home.join("frameworks/sample/bin");
        std::fs::create_dir_all(&bin)?;
        let script = bin.join("resolve");
        std::fs::write(
            &script,
            "#!/bin/sh\ncat >/dev/null\nsleep 0.2\nprintf '{\"api\":1,\"ok\":true,\"result\":{}}'\n",
        )?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        let framework = json!({
            "api":1,"name":"sample","summary":"Synthetic framework","version":"1.0.0",
            "requires_core":">=1.0,<2",
            "roles":{"work":{"kind":"orchestrator","runtime":"stub","resolve":"bin/resolve"}}
        });
        std::fs::write(
            service.home.join("frameworks/sample/framework.json"),
            framework.to_string(),
        )?;
        let config = service.home.join("config.json");
        let mut document: Value = serde_json::from_slice(&std::fs::read(&config)?)?;
        document["framework"] = json!("sample");
        std::fs::write(&config, document.to_string())?;
        service
            .units
            .as_mut()
            .ok_or("unit context missing")?
            .framework = "sample".into();
        let service = Arc::new(service);
        let mut launches = Vec::new();
        for index in 0..6 {
            let origin = Fixture::new()?;
            let (mut caller, left, right) = delegated(&origin.0, true, Default::default()).await?;
            let mut request = invocation(&fixture.0);
            request.arguments.insert("role".into(), json!("work"));
            request
                .arguments
                .insert("name".into(), json!(format!("child-{index}")));
            let service = service.clone();
            launches.push(tokio::spawn(async move {
                let _held = (origin, left, right);
                let key =
                    request_key().map_err(|failure| error("internal", failure.to_string()))?;
                dispatch(&service, &mut caller, &request, Some(key)).await
            }));
        }
        for launch in launches {
            launch.await?.map_err(failure)?;
        }
        let saved = snapshot(&service).await.map_err(failure)?;
        assert_eq!(saved.units.len(), 6);
        Ok(())
    })
}
