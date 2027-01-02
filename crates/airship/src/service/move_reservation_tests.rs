use super::*;
use airship_engine::{
    transport::{self, inventory},
    units as managed,
};
use std::fs;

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
            completion_schedule: Default::default(),
            maintenance: false.into(),
            maintenance_owner: false,
            identity_maintenance: false.into(),
            upgrade_maintenance: false.into(),
            connections: Default::default(),
            uninstall: Default::default(),
        }),
        enrollment,
    ))
}

pub(in crate::service) async fn bound_unit(
    service: &Service,
    runtime: &str,
) -> TestResult<managed::Unit> {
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
            settled: None,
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

#[tokio::test]
async fn tier_option_requires_a_compatible_provider_and_local_key_on_the_destination() -> TestResult
{
    use airship_engine::secrets;
    use airship_protocol::ipc::SecretInput;
    let home = std::env::temp_dir().join(format!(
        "tier-move-{}",
        airship_engine::operations::random_hex(8)?
    ));
    fs::create_dir_all(&home)?;
    let (service, _) = service(&home, "box-b").await?;
    let mut spec = bound_unit(&service, "stub").await?.spec;
    let provider = json!({"id":"relay","name":"Relay","base_url":"https://example.invalid","wire_api":"anthropic"});
    spec.tier = Some("review".into());
    spec.inputs.tier_option = true;
    spec.launch.provider = Some(provider.clone());
    let config =
        json!({"providers":{"relay":provider},"models":{"stub":{"default":{"provider":""}}}});
    let mut incompatible = config.clone();
    incompatible["providers"]["relay"]["wire_api"] = json!("responses");
    let result =
        apply_landing_options(&service, &incompatible, &mut spec.clone(), &json!({})).await;
    assert_eq!(
        result.err().map(|e| e.code),
        Some("provider_unsupported".into())
    );
    let result = apply_landing_options(&service, &config, &mut spec.clone(), &json!({})).await;
    assert_eq!(
        result.err().map(|e| e.code),
        Some("provider_key_missing".into())
    );
    let caller = settings::service_caller(&service)
        .await
        .map_err(|e| e.message)?;
    let change = secrets::Mutation {
        authorization: Authorization::for_caller(&caller, true, None)?,
        generation: service.generation.clone(),
        key: RequestKey::generate(SystemClock.now())?,
        id: "relay".into(),
        value: Some(SecretInput::new("synthetic-value".into())?),
        dry_run: false,
    };
    service
        .writer
        .submit(DbRequest::Secrets(secrets::Request::Change(change)))
        .await?;
    apply_landing_options(&service, &config, &mut spec, &json!({}))
        .await
        .map_err(|e| e.message)?;
    assert_eq!(spec.launch.provider_id(), Some("relay"));
    drop(service);
    fs::remove_dir_all(home)?;
    Ok(())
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
        .iter()
        .find(|launch| launch.id == unit.launch_id)
        .cloned()
        .and_then(|launch| launch.root)
        .ok_or("launch root missing")?;
    let mut once = true;
    let roots = service
        .current_roots_checked(&[77], || {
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
    tokio::time::pause();
    let context = service.units.as_ref().ok_or("context missing")?;
    let change = |revision: u32| {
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
    };
    let mut reads = 0;
    let settled = service
        .current_roots_checked(&[77], || {
            reads += 1;
            let changed = (reads <= 8).then(|| change(reads));
            async move {
                match changed {
                    Some(changed) => changed.await,
                    None => Ok(()),
                }
            }
        })
        .await
        .map_err(|failure| failure.message)?;
    assert_eq!(reads, 9);
    assert!(settled.iter().any(|root| root.unit_id == unit.id));
    *context.authority.lock().await = None;
    let started = tokio::time::Instant::now();
    let (unstable, lock_wait) = tokio::join!(
        service.current_roots_checked(&[77], || {
            reads += 1;
            change(reads)
        }),
        async {
            drop(context.authority.lock().await);
            started.elapsed()
        }
    );
    let failure = unstable.err().ok_or("unstable ownership was published")?;
    let waited = started.elapsed();
    assert!(waited >= OWNERSHIP_DEADLINE);
    assert!(waited < OWNERSHIP_DEADLINE + Duration::from_millis(10));
    assert!(lock_wait < OWNERSHIP_DEADLINE);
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
