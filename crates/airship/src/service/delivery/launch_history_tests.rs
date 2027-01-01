use super::*;
use crate::service::units::{
    completion_tests::{launch_with, transition},
    start_tests::local,
};
use engine_units::{Request as UnitRequest, request as update};

async fn one_closed_unit_with_10001_launches() -> TestResult<(Fixture, u64, Service, Unit)> {
    let root = std::env::temp_dir().join(airship_engine::operations::random_hex(8)?);
    fs::create_dir(&root)?;
    let fixture = Fixture(root);
    let started = now();
    let open = || service_at(&fixture.0, "destination", Arc::new(Fixed(started)));
    let service = open().await?;
    let old = launch_with(&service, "past", None, 42, |_| {}).await?;
    transition(&service, &old, "closed").await?;
    let database = service.home.join("state/control.sqlite3");
    drop(service);
    let db = rusqlite::Connection::open(database)?;
    db.execute_batch(
        "WITH RECURSIVE ids(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM ids WHERE i<10000)
         INSERT INTO launch_roots SELECT 'old-'||i,id,42,'ticks:'||i,'fixture',1000,1000,'[null,false,false]',1 FROM ids CROSS JOIN units;
         INSERT INTO unit_launches(id,operation_id,unit_id,phase,root_launch,created_at)
         SELECT r.launch_id,u.operation_id,u.id,'released',r.launch_id,1 FROM launch_roots r JOIN units u ON u.id=r.unit_id WHERE r.launch_id LIKE 'old-%';
         INSERT INTO unit_stop_evidence SELECT id,'[]' FROM unit_launches;"
    )?;
    drop(db);
    let service = open().await?;
    Ok((fixture, started, service, old))
}

async fn whoami(service: &Arc<Service>) -> TestResult<Value> {
    let socket = service.home.join("run/service.sock");
    let listener = UnixListener::bind(&socket)?;
    let serve = async {
        let (stream, _) = listener.accept().await?;
        let admission = lifecycle::Admission::new(
            Arc::new(Semaphore::new(1)).try_acquire_owned()?,
            Arc::new(Semaphore::new(1)),
        );
        connection(stream, service.clone(), admission).await?;
        TestResult::Ok(())
    };
    let request = crate::client::request(
        &service.home,
        Invocation {
            command: CommandId::Whoami,
            arguments: Default::default(),
            options: Default::default(),
        },
    );
    let (served, answer) = tokio::join!(serve, request);
    served?;
    fs::remove_file(socket)?;
    answer.map_err(|error| failure(error).into())
}

#[tokio::test]
async fn connections_keep_authority_across_10001_launches_of_one_closed_unit() -> TestResult {
    let (fixture, started, service, _) = one_closed_unit_with_10001_launches().await?;
    let service = Arc::new(service);
    let external = whoami(&service).await?;
    assert_eq!(external["may"]["answer"], true);
    admit_run(&service.home, &service.host, &NativeProcessInspector).map_err(failure)?;
    let conversation = Conversation::start(
        fixture,
        started,
        Arc::try_unwrap(service).map_err(|_| "service held")?,
        None,
    )
    .await?;
    let service = &conversation.service;
    let managed = whoami(service).await?;
    assert_eq!(managed["caller"]["kind"], "unit");
    let caller = local(service.uid, &service.host, "fixture", "launch")?;
    let launch = engine_units::new_launch_id()?;
    let restart = engine_units::Begin {
        authorization: Authorization::for_caller(&caller, false, None)?,
        generation: service.generation.clone(),
        key: RequestKey::generate(started)?,
        command: "restart".into(),
        payload: json!({"name":"probe"}),
        name: "probe".into(),
        launch_id: launch.clone(),
        slots: 20,
        spec: None,
        settled: None,
        dry_run: false,
    };
    let engine_units::Reply::Accepted { unit, .. } =
        update(&service.writer, UnitRequest::Begin(Box::new(restart))).await?
    else {
        return Err("restart refused".into());
    };
    assert_eq!(whoami(service).await?["caller"]["kind"], "unit");
    for phase in ["stopped", "closed"] {
        transition(service, &unit, phase).await?;
        refused(service).await?;
        if phase == "stopped" {
            update(
                &service.writer,
                UnitRequest::Replace {
                    unit: unit.id.clone(),
                    operation: unit.operation_id.clone(),
                    launch: launch.clone(),
                    permissions: unit.spec.permissions.clone(),
                },
            )
            .await?;
            refused(service).await?;
        }
    }
    Ok(())
}

async fn refused(service: &Arc<Service>) -> TestResult {
    let refused = whoami(service).await?;
    assert_eq!(refused["caller"]["verified"], false);
    assert_eq!(
        refused["caller"]["reason"],
        identity::Refusal::ManagedLaunch.message()
    );
    Ok(())
}

fn local_root(unit: &Unit, started: u64) -> TestResult<LaunchRoot> {
    let process = NativeProcessInspector.inspect(std::process::id())?;
    Ok(LaunchRoot::from_managed(
        &ManagedRoot {
            process: process.identity,
            unit_id: unit.id.clone(),
            launch_id: unit.launch_id.clone(),
            restrictions: Default::default(),
            known_descendants: vec![],
        },
        process.gid,
        started,
    ))
}

#[tokio::test]
async fn closed_stop_members_refuse_detached_callers_until_the_evidence_changes() -> TestResult {
    let (_fixture, started, service, unit) = one_closed_unit_with_10001_launches().await?;
    let service = Arc::new(service);
    let root = local_root(&unit, started)?;
    let record = |evidence| UnitRequest::StopEvidence {
        launch: unit.launch_id.clone(),
        evidence,
    };
    update(
        &service.writer,
        record(json!([{"root":root,"parent":1,"group":2,"session":3}])),
    )
    .await?;
    refused(&service).await?;
    update(&service.writer, record(json!([]))).await?;
    assert_eq!(whoami(&service).await?["may"]["answer"], true);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn session_binding_and_delivery_survive_10001_launches_of_one_closed_unit() -> TestResult {
    let (fixture, started, service, _) = one_closed_unit_with_10001_launches().await?;
    let mut conversation = Conversation::start(fixture, started, service, None).await?;
    let service = &conversation.service;
    let unit = &conversation.unit;
    let transcript = conversation.fixture.0.join("history.jsonl");
    update(
        &service.writer,
        UnitRequest::BindSession {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            revision: unit.revision,
            expected: None,
            session: SESSION.into(),
            runtime: unit.spec.runtime.clone(),
            pane: "%1".into(),
            root: local_root(unit, started)?,
            evidence: engine_units::SessionEvidence::StartingTranscript {
                path: transcript.display().to_string(),
                device: 1,
                inode: 2,
            },
        },
    )
    .await?;
    conversation.unit = find_unit(service, &unit.id).await.map_err(failure)?;
    assert_eq!(conversation.unit.session_id.as_deref(), Some(SESSION));
    conversation.observe("❯ \n", true).await?;
    conversation.enqueue().await?;
    conversation.delivered_once().await
}

#[tokio::test(start_paused = true)]
async fn peer_exiting_during_root_lookup_loses_privileged_access() -> TestResult {
    use std::process::{Command, Stdio};
    let fixture = Fixture::new()?;
    let service = service_at(&fixture.0, "destination", Arc::new(SystemClock)).await?;
    let mut child = Command::new("/bin/cat").stdin(Stdio::piped()).spawn()?;
    let process = NativeProcessInspector.inspect(child.id())?;
    let peer = PeerCredentials {
        uid: service.uid,
        gid: process.gid,
        pid: Some(child.id()),
    };
    let initial = scope(&service.host, service.uid, &[]);
    let mut caller = identity::verify_local(peer, &NativeProcessInspector, &initial)?;
    external(&caller).map_err(failure)?;
    let exit = || {
        let status = child.wait().map_err(|e| error("internal", e.to_string()));
        std::future::ready(status.map(drop))
    };
    let (managed, helper_roots) = service
        .checked_scope(Some(peer), true, exit)
        .await
        .map_err(failure)?;
    assert!(
        caller
            .admit_with_helpers(&NativeProcessInspector, &managed, &helper_roots)
            .is_err()
    );
    assert_eq!(caller.refusal(), Some(identity::Refusal::PeerUnavailable));
    Ok(())
}
