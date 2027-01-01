use super::*;
use crate::service::units::completion_tests::{launch_with, transition};
use engine_units::{Request as UnitRequest, request as update};

async fn whoami(service: &Arc<Service>) -> TestResult<Value> {
    let socket = service.home.join("run/service.sock");
    let listener = UnixListener::bind(&socket)?;
    let serve = async {
        let (stream, _) = listener.accept().await?;
        let permits = Arc::new(Semaphore::new(2));
        let admission = lifecycle::Admission::new(permits.clone().try_acquire_owned()?, permits);
        connection(stream, service.clone(), admission).await?;
        TestResult::Ok(())
    };
    let request = json!({"command":"whoami","arguments":{},"options":{}});
    let client = crate::client::request(&service.home, serde_json::from_value(request)?);
    let (served, answer) = tokio::join!(serve, client);
    served?;
    fs::remove_file(socket)?;
    answer.map_err(|error| failure(error).into())
}

pub(super) async fn seed(service: Service, started: u64, root: &Path) -> TestResult<Service> {
    let old = launch_with(&service, "past", None, 42, |_| {}).await?;
    transition(&service, &old, "closed").await?;
    let database = service.home.join("state/control.sqlite3");
    drop(service);
    let db = rusqlite::Connection::open(&database)?;
    db.execute_batch(
        "WITH RECURSIVE ids(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM ids WHERE i<10000)
         INSERT INTO launch_roots SELECT 'old-'||i,id,2147483647,'ticks:'||i,'fixture',1000,1000,'[null,false,false]',1 FROM ids CROSS JOIN units;
         INSERT INTO unit_launches(id,operation_id,unit_id,phase,root_launch,created_at)
         SELECT r.launch_id,u.operation_id,u.id,'released',r.launch_id,1 FROM launch_roots r JOIN units u ON u.id=r.unit_id WHERE r.launch_id LIKE 'old-%';
         INSERT INTO unit_stop_evidence SELECT id,'[]' FROM unit_launches;
         UPDATE launch_roots SET pid=1,native_start='ticks:2' WHERE boot_id='fixture-boot';"
    )?;
    let process = NativeProcessInspector.inspect(std::process::id())?;
    let detached = ManagedRoot {
        process: process.identity,
        unit_id: old.id,
        launch_id: "old-1".into(),
        restrictions: Default::default(),
        known_descendants: vec![],
    };
    let member = LaunchRoot::from_managed(&detached, process.gid, started);
    let members = json!([{"root":member,"parent":1,"group":2,"session":3}]);
    let payload = members
        .to_string()
        .replace(r#""pid":"#, r#""pid\u0000":17,"pid":"#);
    let write = "UPDATE unit_stop_evidence SET payload=?1 WHERE launch='old-1'";
    db.execute(write, [&payload])?;
    drop(db);
    let service = Arc::new(service_at(root, "destination", Arc::new(Fixed(started))).await?);
    admit_run(&service.home, &service.host, &NativeProcessInspector).map_err(failure)?;
    use crate::service::status_tests::Inspector;
    struct Hidden(Inspector);
    impl ProcessInspector for Hidden {
        fn inspect_boundary(&self, pid: u32) -> io::Result<identity::BoundaryProcess> {
            self.0.inspect_boundary(pid)
        }
        fn inspect(&self, pid: u32) -> io::Result<identity::ProcessSnapshot> {
            if pid == 1 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.0.inspect(pid)
        }
    }
    let uid = service.uid;
    admit_run(&service.home, &service.host, &Inspector(uid)).map_err(failure)?;
    let peer = PeerCredentials {
        uid,
        gid: uid,
        pid: Some(std::process::id()),
    };
    let hidden = Hidden(Inspector(uid));
    let home = Some(service.home.as_path());
    let caller =
        lifecycle::verify_offline(peer, &hidden, &service.host, home, false).map_err(failure)?;
    assert_eq!(caller.refusal(), Some(identity::Refusal::ManagedLaunch));
    let record = |evidence| UnitRequest::StopEvidence {
        launch: detached.launch_id.clone(),
        evidence,
    };
    for write_members in [None, Some(members)] {
        if let Some(members) = write_members {
            let incomplete = json!([{"root":member,"parent":1,"group":2}]);
            update(&service.writer, record(incomplete)).await?;
            assert!(service.current_roots(&[17]).await.is_err());
            rusqlite::Connection::open(&database)?.execute(write, [&payload])?;
            refused(&service).await?;
            update(&service.writer, record(members)).await?;
        }
        let unrelated = service.current_roots(&[17]).await.map_err(failure)?;
        assert!(unrelated.is_empty());
        refused(&service).await?;
        update(&service.writer, record(json!([]))).await?;
        assert_eq!(whoami(&service).await?["may"]["answer"], true);
    }
    Arc::try_unwrap(service).map_err(|_| "service held".into())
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

#[tokio::test]
async fn admission_binding_and_delivery_with_10001_launches_on_one_closed_unit() -> TestResult {
    let conversation = Conversation::with_history(true).await?;
    let service = &conversation.service;
    assert_eq!(whoami(service).await?["caller"]["kind"], "unit");
    assert_eq!(conversation.unit.session_id.as_deref(), Some(SESSION));
    conversation.observe("❯ \n", true).await?;
    conversation.enqueue().await?;
    conversation.delivered_once().await?;
    for phase in ["stopped", "closed"] {
        transition(service, &conversation.unit, phase).await?;
        refused(service).await?;
    }
    Ok(())
}
