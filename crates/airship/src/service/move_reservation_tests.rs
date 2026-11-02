use super::*;
use airship_engine::{
    transport::{self, inventory},
    units as managed,
};
use std::{fs, os::unix::fs::symlink};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

async fn service(home: &Path, host: &str) -> TestResult<(Arc<Service>, transport::Enrollment)> {
    let uid = NativeProcessInspector
        .inspect(std::process::id())?
        .identity
        .uid;
    let paths = Paths::resolve(home, uid)?;
    fs::write(
        home.join("config.json"),
        serde_json::to_vec(&json!({
            "self":host,"controller":"box-c","framework":"none",
            "hosts":{"box-a":{"ssh":"box-a"},"box-b":{"ssh":"box-b"},"box-c":{"ssh":"box-c"}}
        }))?,
    )?;
    let writer = Arc::new(Writer::open(
        paths.clone(),
        host.into(),
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )?);
    let inventory::Reply::Identity(enrollment) =
        inventory::request(&writer, inventory::Request::InitializeIdentity).await?
    else {
        return Err("fixture enrollment missing".into());
    };
    let roots = Arc::new(std::sync::RwLock::new(Vec::new()));
    let units =
        super::super::units::initialize(paths, writer.clone(), roots.clone(), "none".into())
            .map_err(|failure| failure.message)?;
    let (stop, _) = watch::channel(false);
    Ok((
        Arc::new(Service {
            writer,
            home: home.into(),
            host: host.into(),
            uid,
            roots,
            units: Some(units),
            generation: enrollment.endpoint.generation.clone(),
            stop,
            ingress: Arc::new(Semaphore::new(8 * 1024 * 1024)),
            jobs: Default::default(),
            tick_gate: Default::default(),
            maintenance: false.into(),
            maintenance_owner: false,
            identity_maintenance: false.into(),
            upgrade_maintenance: false.into(),
            config_retry: false.into(),
            uninstall: Default::default(),
        }),
        enrollment,
    ))
}

async fn bound_unit(service: &Service, runtime: &str) -> TestResult<managed::Unit> {
    let process = NativeProcessInspector.inspect(std::process::id())?;
    let caller = identity::verify_local(
        PeerCredentials {
            uid: service.uid,
            gid: process.gid,
            pid: Some(process.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&service.host, service.uid, &[]),
    )?;
    let session = "87654321-4321-4321-8321-123456789abc";
    let spec = serde_json::from_value(json!({
        "role":"agent","runtime":runtime,"cwd":service.home,"permissions":"ask",
        "framework":"none","tags":{},"capabilities":[],"oneshot":false,
        "launch":{"unit":runtime,"cwd":service.home,"unit_dir":service.home.join(runtime),
            "mode":"tui","permission":"ask","allow":[],"extra_dirs":[],"env":{},
            "session_id":session,"resume_id":session}
    }))?;
    let managed::Reply::Accepted { unit, .. } = managed::request(
        &service.writer,
        managed::Request::Begin(Box::new(managed::Begin {
            authorization: Authorization::for_caller(&caller, false, Some("fixture"))?,
            generation: service.generation.clone(),
            key: RequestKey::generate(SystemClock.now())?,
            command: "start".into(),
            payload: json!({"name":runtime}),
            name: runtime.into(),
            spec: Some(Box::new(spec)),
            launch_id: managed::new_launch_id()?,
            slots: 4,
            heavy_slots: 4,
            dry_run: false,
        })),
    )
    .await?
    else {
        return Err("fixture admission missing".into());
    };
    let root = storage::LaunchRoot {
        launch_id: unit.launch_id.clone(),
        unit_id: unit.id.clone(),
        pid: 77,
        native_start: "ticks:100".into(),
        boot_id: "synthetic-boot".into(),
        uid: service.uid,
        gid: process.gid,
        capabilities: None,
        oneshot: false,
        read_only: false,
        created_at: SystemClock.now(),
    };
    managed::request(
        &service.writer,
        managed::Request::Receipt {
            launch: unit.launch_id.clone(),
            pane: "%1".into(),
            root: root.clone(),
        },
    )
    .await?;
    managed::request(
        &service.writer,
        managed::Request::Transition {
            unit: unit.id.clone(),
            operation: unit.operation_id.clone(),
            phase: "live".into(),
            diagnostic: None,
        },
    )
    .await?;
    managed::request(
        &service.writer,
        managed::Request::Complete {
            unit: unit.id.clone(),
            operation: unit.operation_id.clone(),
            command: "start".into(),
            result: json!({}),
        },
    )
    .await?;
    let saved = super::unit(service, &unit.id)
        .await
        .map_err(|failure| failure.message)?;
    managed::request(
        &service.writer,
        managed::Request::BindSession {
            unit: saved.id.clone(),
            launch: saved.launch_id.clone(),
            revision: saved.revision,
            expected: saved.session_id.clone(),
            session: session.into(),
            runtime: runtime.into(),
            pane: "%1".into(),
            root,
            evidence: managed::SessionEvidence::StartingTranscript {
                path: service.home.join("synthetic.jsonl").display().to_string(),
                device: 1,
                inode: 2,
            },
        },
    )
    .await?;
    super::unit(service, &unit.id)
        .await
        .map_err(|failure| failure.message.into())
}

#[test]
fn trust_cleanup_before_abort_commit_stays_closed_after_service_restart() -> TestResult {
    let home = PathBuf::from(std::env::var_os("AIRSHIP_HOME").ok_or("fixture home missing")?);
    let root = home
        .parent()
        .and_then(Path::parent)
        .ok_or("fixture root missing")?;
    if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
        || !root
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-"))
    {
        return Err("native containment required".into());
    }
    crate::client::runtime().map_err(|failure| failure.message)?.block_on(async {
        let home = root.join("trust-recovery-service");
        let runtime_home = root.join("trust-recovery-runtime");
        fs::create_dir_all(&runtime_home)?;
        let (owner, _) = service(&home, "box-a").await?;
        let mut saved = bound_unit(&owner, "claude").await?;
        saved.spec.launch.env.insert("HOME".into(), runtime_home.display().to_string());
        let id = "mv-trust-recovery";
        let mut create = moves::Create {
            binding:moves::Binding {
                id:id.into(),unit:saved.id.clone(),source:owner.host.clone(),destination:owner.host.clone(),
                source_generation:owner.generation.clone(),destination_generation:owner.generation.clone(),
                source_launch:saved.launch_id.clone(),
            }, role:Role::Source,
            driver:moves::Driver { host:owner.host.clone(),operation:"op-trust-recovery".into(),
                service_generation:owner.generation.clone(),epoch:1,beat:0 },
            spec:json!({"unit":saved,"session_id":saved.session_id,"destination_session_id":saved.session_id,
                "session_runtime":"claude","strategy":"resume","request":{"arguments":{}}}),
            report:json!({"verdict":"ok"}), expected_unit_revision:Some(saved.revision),
            destination_name:"trust-destination".into(), weight:None, slots:4, heavy_slots:4,
        };
        moves::request(&owner.writer, Request::Create(Box::new(create.clone()))).await?;
        let source = record(&owner, id, Role::Source).await.map_err(|failure| failure.message)?;
        create.role = Role::Destination;
        create.spec = source.spec.clone();
        moves::request(&owner.writer, Request::Create(Box::new(create))).await?;
        trust::prepare(&owner, &source).await.map_err(|failure| failure.message)?;
        let workspace = destination_workspace(&owner, id, None).map_err(|failure| failure.message)?;
        let config = runtime_home.join(".claude.json");
        let mut value: Value = serde_json::from_slice(&fs::read(&config)?)?;
        value["projects"][workspace.to_str().ok_or("workspace encoding")?]["hasTrustDialogAccepted"] = json!(false);
        value["later"] = json!("preserved");
        let revoked = serde_json::to_vec(&value)?;
        fs::write(&config, &revoked)?;
        assert!(trust::prepare(&owner, &source).await.is_err());
        let destination = record(&owner, id, Role::Destination).await.map_err(|failure| failure.message)?;
        trust::cleanup(&owner, &destination).await.map_err(|failure| failure.message)?;
        assert_eq!(destination.state, State::Reserved);
        assert_eq!(destination.report["trust_prepared"], true);
        drop(owner);
        let (restarted, _) = service(&home, "box-a").await?;
        let source = record(&restarted, id, Role::Source).await.map_err(|failure| failure.message)?;
        let destination = record(&restarted, id, Role::Destination).await.map_err(|failure| failure.message)?;
        assert_eq!(source.state, State::Leased);
        assert_eq!(destination.state, State::Reserved);
        let failure = trust::prepare(&restarted, &source).await.err().ok_or("interrupted abort reopened trust")?;
        assert_eq!(failure.code, "preflight_failed");
        assert!(failure.message.contains("closed"), "{}", failure.message);
        assert_eq!(fs::read(&config)?, revoked);
        abort_local(&restarted, &destination).await.map_err(|failure| failure.message)?;
        let terminal = record(&restarted, id, Role::Destination).await.map_err(|failure| failure.message)?;
        assert_eq!(terminal.state, State::Aborted);
        abort_local(&restarted, &terminal).await.map_err(|failure| failure.message)?;
        assert_eq!(fs::read(config)?, revoked);
        let current = super::unit(&restarted, &saved.id).await.map_err(|failure| failure.message)?;
        assert_eq!(current.launch_id, saved.launch_id);
        assert_eq!(current.session_id, saved.session_id);
        assert_eq!(current.pane, saved.pane);
        assert_eq!(current.phase, "live");
        println!("cleanup crash point: Reserved survives service restart, preparation refused, Aborted durable, source unchanged");
        Ok(())
    })
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn delegated_reservation_carries_writer_facts_with_offline_controller() -> TestResult {
    let home = PathBuf::from(std::env::var_os("AIRSHIP_HOME").ok_or("fixture home missing")?);
    let root = home
        .parent()
        .and_then(Path::parent)
        .ok_or("fixture root missing")?;
    if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
        || !root
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-"))
    {
        return Err("native containment required".into());
    }
    let binary = std::env::current_exe()?
        .parent()
        .and_then(Path::parent)
        .ok_or("fixture executable directory")?
        .join("airship");
    let runtime = crate::client::runtime().map_err(|failure| failure.message)?;
    runtime.block_on(async {
        let (a, ea) = service(&root.join("reserve-source"), "box-a").await?;
        let (b, eb) = service(&root.join("reserve-destination"), "box-b").await?;
        for (service, peer) in [(&a, eb), (&b, ea)] {
            inventory::request(&service.writer, inventory::Request::Enroll(peer)).await?;
            fs::create_dir(service.home.join("bin"))?;
            symlink(&binary, service.home.join("bin/airship"))?;
        }
        fs::write(root.join("cluster.json"), serde_json::to_vec(&json!({
            "box-a":a.home,"box-b":b.home,"box-c":root.join("offline-controller")
        }))?)?;
        fs::write(root.join("down-box-c"), b"offline")?;
        let listener = super::super::bridge::Listener::bind(&Paths::resolve(&b.home, b.uid)?)
            .map_err(|failure| failure.message)?;
        let mut tasks = JoinSet::new();
        let peer = b.clone();
        tasks.spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                if let Ok((stream, _)) = listener.listener.accept().await {
                    while connections.try_join_next().is_some() {}
                    let service = peer.clone();
                    connections.spawn(async move {
                        let _ = super::super::bridge::inbound(stream, service).await;
                    });
                }
            }
        });
        let mut failures = Vec::new();
        for adapter in ["claude", "codex"] {
            let saved = bound_unit(&a, adapter).await?;
            let id = format!("mv-reserve-{adapter}");
            let create = moves::Create {
                binding:moves::Binding {
                    id:id.clone(),unit:saved.id.clone(),source:a.host.clone(),destination:b.host.clone(),
                    source_generation:a.generation.clone(),destination_generation:b.generation.clone(),
                    source_launch:saved.launch_id.clone(),
                }, role:Role::Source,
                driver:moves::Driver { host:a.host.clone(),operation:format!("op-{adapter}"),
                    service_generation:a.generation.clone(),epoch:1,beat:0 },
                spec:json!({"unit":saved,"session_id":saved.session_id,"destination_session_id":saved.session_id,
                    "session_runtime":adapter,"strategy":"resume","request":{"arguments":{}}}),
                report:json!({"verdict":"ok"}), expected_unit_revision:Some(saved.revision),
                destination_name:saved.name.clone(), weight:None, slots:4, heavy_slots:4,
            };
            let workspace = b.home.join("moves").join(&id).join("workspace");
            fs::create_dir_all(&workspace)?;
            let runtime_home = PathBuf::from(std::env::var_os("HOME").ok_or("fixture runtime home missing")?);
            if adapter == "claude" {
                fs::write(runtime_home.join(".claude.json"), serde_json::to_vec(&json!({"projects":{workspace.to_string_lossy().as_ref():{"hasTrustDialogAccepted":true}}}))?)?;
            } else {
                fs::create_dir_all(runtime_home.join(".codex"))?;
                fs::write(runtime_home.join(".codex/config.toml"), format!("[projects.{}]\ntrust_level = \"trusted\"\n", serde_json::to_string(&workspace.to_string_lossy())?))?;
            }
            let result = reserve(&a, create.clone()).await;
            let source = record(&a, &id, Role::Source).await.map_err(|failure| failure.message)?;
            let mut proposed = create.clone();
            proposed.role = Role::Destination;
            proposed.driver = source.driver.clone();
            let mut original_spec = source.spec.clone();
            original_spec.as_object_mut().ok_or("source spec missing")?.remove("conversation");
            assert_eq!(original_spec, create.spec);
            println!("{adapter}: role={} binding={} driver={} spec={} conversation={}",
                proposed.role == Role::Destination, proposed.binding == source.binding,
                same_move_driver(&proposed.driver, &source.driver), proposed.spec == source.spec,
                source.spec["conversation"]);
            if let Err(failure) = result {
                failures.push(format!("{adapter}: {}: {}", failure.code, failure.message));
                continue;
            }
            let destination = record(&b, &id, Role::Destination).await.map_err(|failure| failure.message)?;
            assert_eq!(source.state, State::Leased);
            assert_eq!(destination.state, State::Reserved);
            assert_eq!(destination.binding, source.binding);
            assert_eq!(destination.spec, source.spec);
            assert_eq!(source.spec["conversation"]["session_id"], json!(saved.session_id));
            assert_eq!(source.spec["conversation"]["transcript_bound"], true);
            assert_eq!(source.spec["unit"]["conversation_revision"], saved.conversation_revision);
            proposed.spec = source.spec.clone();
            let repeated = remote(&a, &source, CommandId::InternalMoveReserve,
                json!({"create":proposed}), None).await.map_err(|failure| failure.message)?;
            assert_eq!(json!(repeated), json!(destination));
            for mismatch in ["role", "binding", "driver", "spec"] {
                let mut altered = proposed.clone();
                match mismatch {
                    "role" => altered.role = Role::Source,
                    "binding" => altered.binding.source_launch = "unrelated-launch".into(),
                    "driver" => altered.driver.epoch += 1,
                    _ => altered.spec["conversation"]["revision"] = json!(saved.conversation_revision + 1),
                }
                let failure = remote(&a, &source, CommandId::InternalMoveReserve,
                    json!({"create":altered}), None).await.err().ok_or("altered reservation accepted")?;
                assert_eq!(failure.code, "delegation_invalid");
                assert_eq!(failure.message, "reservation differs from controller");
                assert_eq!(json!(record(&b, &id, Role::Destination).await.map_err(|failure| failure.message)?), json!(destination));
            }
            let current = super::unit(&a, &saved.id).await.map_err(|failure| failure.message)?;
            assert_eq!(current.launch_id, saved.launch_id);
            assert_eq!(current.session_id, saved.session_id);
            assert_eq!(current.pane, saved.pane);
            assert_eq!(current.phase, "live");
            println!("{adapter}: one destination reservation, exact source conversation, one idempotent replay, four authority refusals");
        }
        assert!(root.join("ssh-used").is_file());
        let attempts = fs::read_to_string(root.join("ssh-attempts"))?;
        assert!(!attempts.is_empty());
        assert!(attempts.lines().all(|host| host == "box-b"), "{attempts}");
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        assert!(failures.is_empty(), "{}", failures.join("; "));
        Ok(())
    })
}

#[tokio::test]
async fn launch_root_recovery_never_publishes_a_stale_authority_snapshot() -> TestResult {
    let home = std::env::temp_dir().join(format!(
        "root-recovery-{}",
        airship_engine::operations::random_hex(8)?
    ));
    fs::create_dir_all(&home)?;
    let (service, _) = service(&home, "box-a").await?;
    let unit = bound_unit(&service, "codex").await?;
    managed::request(
        &service.writer,
        managed::Request::Transition {
            unit: unit.id.clone(),
            operation: unit.operation_id.clone(),
            phase: "launch_unknown".into(),
            diagnostic: Some("synthetic pending reconciliation".into()),
        },
    )
    .await?;
    let current = super::unit(&service, &unit.id)
        .await
        .map_err(|failure| failure.message)?;
    let root = super::super::units::snapshot(&service)
        .await
        .map_err(|failure| failure.message)?
        .launches
        .into_iter()
        .find(|launch| launch.id == unit.launch_id)
        .and_then(|launch| launch.root)
        .ok_or("launch root missing")?;
    let mut once = true;
    let roots = service
        .current_roots_checked(|| {
            let change = std::mem::take(&mut once);
            let writer = service.writer.clone();
            let unit = current.clone();
            let root = root.clone();
            async move {
                if change {
                    managed::request(
                        &writer,
                        managed::Request::Recover {
                            unit: unit.id,
                            operation: unit.operation_id,
                            launch: unit.launch_id,
                            revision: unit.revision,
                            pane: unit.pane.ok_or_else(|| error("internal", "fixture pane"))?,
                            root,
                        },
                    )
                    .await
                    .map_err(storage_error)?;
                }
                Ok(())
            }
        })
        .await
        .map_err(|failure| failure.message)?;
    assert_eq!(
        roots
            .iter()
            .find(|root| root.unit_id == unit.id)
            .ok_or("root missing")?
            .launch_id,
        unit.launch_id
    );
    *service
        .units
        .as_ref()
        .ok_or("context missing")?
        .authority
        .lock()
        .await = None;
    let mut changes = 0;
    let failure = service
        .current_roots_checked(|| {
            changes += 1;
            let revision = changes;
            let writer = service.writer.clone();
            let unit = unit.clone();
            async move {
                managed::request(
                    &writer,
                    managed::Request::Transition {
                        unit: unit.id,
                        operation: unit.operation_id,
                        phase: "live".into(),
                        diagnostic: Some(format!("synthetic reconciliation {revision}")),
                    },
                )
                .await
                .map_err(storage_error)?;
                Ok(())
            }
        })
        .await
        .err()
        .ok_or("unstable ownership was published")?;
    assert_eq!(changes, 3);
    assert_eq!(failure.code, "service_unavailable");
    assert_eq!(failure.details["retryable"], true);
    assert_eq!(failure.details["stage"], "reconciliation");
    let current = super::unit(&service, &unit.id)
        .await
        .map_err(|failure| failure.message)?;
    assert_eq!(current.launch_id, unit.launch_id);
    assert_eq!(current.session_id, unit.session_id);
    assert_eq!(current.pane, unit.pane);
    drop(service);
    fs::remove_dir_all(home)?;
    Ok(())
}
