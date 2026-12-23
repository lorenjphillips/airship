use super::*;

#[test]
fn stable_audits_preserve_storage_and_authority_cache_tracks_launch_revocation()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(units::new_launch_id()?);
    std::fs::create_dir(&root)?;
    let outcome = authority_fixture(&root);
    std::fs::remove_dir_all(root)?;
    outcome
}

fn authority_fixture(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let uid = std::fs::metadata(root)?.uid();
    let paths = Paths::resolve(&root.join("home"), uid)?;
    let writer = Arc::new(Writer::open(
        paths.clone(),
        "fixture".into(),
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )?);
    let roots = Arc::new(RwLock::new(Vec::new()));
    let launcher = Launcher {
        writer: writer.clone(),
        paths,
        roots: roots.clone(),
        server: Client::new(
            "/fixture/tmux".into(),
            Socket::Name("fixture".into()),
            Default::default(),
        )?
        .managed(Hosting::Unregistered),
    };
    let context = Context {
        launcher,
        observers: Default::default(),
        framework: "none".into(),
        gate: Default::default(),
        move_input_gate: Default::default(),
        inputs: Default::default(),
        lane_passes: Default::default(),
        finished: Default::default(),
        reconciled: Default::default(),
        audit: Default::default(),
        authority: Default::default(),
        snapshot: Default::default(),
        runtimes: Default::default(),
        read_adapters: Default::default(),
    };
    let (stop, _) = watch::channel(false);
    let service = Service {
        writer,
        home: root.join("home"),
        host: "fixture".into(),
        uid,
        roots,
        units: Some(context),
        generation: String::new(),
        stop,
        ingress: Arc::new(Semaphore::new(1024)),
        jobs: Default::default(),
        tick_gate: Default::default(),
        maintenance: false.into(),
        maintenance_owner: false,
        identity_maintenance: false.into(),
        upgrade_maintenance: false.into(),
        connections: Default::default(),
        uninstall: Default::default(),
    };
    let runtime = crate::client::runtime().map_err(|failure| io::Error::other(failure.message))?;
    runtime.block_on(async {
        let DbReply::UnitsRevision(before) = service.writer.submit(DbRequest::UnitsRevision).await? else { return Err("revision missing".into()); };
        reconcile(&service).await.map_err(|failure| io::Error::other(failure.message))?;
        let DbReply::UnitsRevision(after) = service.writer.submit(DbRequest::UnitsRevision).await? else { return Err("revision missing".into()); };
        assert_eq!(before, after);
        assert!(service.current_roots().await.map_err(|failure| io::Error::other(failure.message))?.is_empty());
        assert!(service.current_roots().await.map_err(|failure| io::Error::other(failure.message))?.is_empty());
        let caller = identity::verify_local(PeerCredentials { uid, gid: uid, pid: Some(42) }, &super::super::status_tests::Inspector(uid), &scope("fixture", uid, &[]))?;
        let authorization = Authorization::for_caller(&caller, false, Some("fixture"))?;
        let generation = service.status().await.map_err(|failure| io::Error::other(failure.message))?.cursor.generation;
        let spec: Spec = serde_json::from_value(json!({
            "role":"fixture","runtime":"stub","cwd":root,"tier":null,"weight":null,
            "model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":false,
            "launch":{"unit":"fixture","cwd":root,"unit_dir":root,"mode":"tui","model":null,"effort":null,"permission":"ask",
                "allow":[],"brief":null,"prompt":null,"session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}
        }))?;
        let Reply::Accepted { unit, .. } = units::request(&service.writer, Request::Begin(Box::new(Begin {
            authorization, generation, key: RequestKey::generate(now())?, command: "start".into(), payload: json!({"name":"fixture"}),
            name: "fixture".into(), spec: Some(Box::new(spec)), launch_id: units::new_launch_id()?, slots: 10, heavy_slots: 10, settled: None, dry_run: false,
        }))).await? else { return Err("unit missing".into()); };
        units::request(&service.writer, Request::Receipt { launch: unit.launch_id.clone(), pane: "%1".into(), root: storage::LaunchRoot {
            launch_id: unit.launch_id.clone(), unit_id: unit.id.clone(), pid: 42, native_start: "ticks:1".into(), boot_id: "fixture-boot".into(),
            uid, gid: uid, capabilities: None, oneshot: false, read_only: false, created_at: now(),
        }}).await?;
        let accepted = snapshot(&service).await.map_err(|failure| io::Error::other(failure.message))?;
        assert!(matches!(urgency(&accepted), Urgency::Waiting(_)));
        let mut job = accepted.jobs[0].clone();
        assert!(!runnable(&job, &accepted.units));
        job.phase = "stopping".into();
        assert!(runnable(&job, &accepted.units));
        let mut superseded = accepted.units.clone();
        superseded[0].operation_id = "op-later".into();
        assert!(!runnable(&job, &superseded));
        let mut closed = accepted.units.clone();
        closed[0].closed = Some(1);
        assert!(!runnable(&job, &closed));
        job.command = "close".into();
        assert!(runnable(&job, &closed));
        let live = service.current_roots().await.map_err(|failure| io::Error::other(failure.message))?;
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].launch_id, unit.launch_id);
        assert_eq!(service.current_roots().await.map_err(|failure| io::Error::other(failure.message))?, live);
        units::request(&service.writer, Request::Transition { unit: unit.id.clone(), operation: unit.operation_id.clone(), phase: "launch_unknown".into(), diagnostic: None }).await?;
        let revoked = service.current_roots().await.map_err(|failure| io::Error::other(failure.message))?;
        assert_eq!(revoked.len(), 1);
        assert!(revoked[0].launch_id.is_empty());
        Ok(())
    })
}

#[test]
fn unfinished_work_bypasses_the_stable_audit_interval() {
    let start = std::time::Instant::now();
    let mut last = None;
    assert!(reconciliation_due(&mut last, false, start));
    assert!(!reconciliation_due(
        &mut last,
        false,
        start + Duration::from_millis(250)
    ));
    assert!(reconciliation_due(
        &mut last,
        true,
        start + Duration::from_millis(250)
    ));
    assert!(reconciliation_due(
        &mut last,
        true,
        start + Duration::from_millis(500)
    ));
    assert!(!reconciliation_due(
        &mut last,
        false,
        start + Duration::from_secs(5)
    ));
    assert!(reconciliation_due(
        &mut last,
        false,
        start + Duration::from_millis(5500)
    ));
}

#[test]
fn unchanged_waiting_work_stops_being_urgent_and_polling_never_does() {
    let start = std::time::Instant::now();
    let mut pace = Pace::default();
    assert_eq!(pace.due(Urgency::Calm, start), (true, false));
    assert_eq!(
        pace.due(Urgency::Calm, start + Duration::from_millis(250)),
        (false, false)
    );
    assert_eq!(
        pace.due(Urgency::Waiting(1), start + Duration::from_millis(500)),
        (true, true)
    );
    assert_eq!(
        pace.due(Urgency::Waiting(1), start + Duration::from_secs(29)),
        (true, true)
    );
    assert_eq!(
        pace.due(Urgency::Waiting(1), start + Duration::from_secs(31)),
        (false, false)
    );
    assert_eq!(
        pace.due(Urgency::Waiting(1), start + Duration::from_secs(35)),
        (true, false)
    );
    assert_eq!(
        pace.due(Urgency::Waiting(2), start + Duration::from_secs(36)),
        (true, true)
    );
    assert_eq!(
        pace.due(Urgency::Polling, start + Duration::from_secs(600)),
        (true, true)
    );
}
