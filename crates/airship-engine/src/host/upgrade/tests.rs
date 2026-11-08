use super::*;
use crate::{
    decisions::DecisionLimits,
    install::{Registration, State, manager},
    storage::{Clock, SystemClock, Writer},
};
use std::{
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    root: PathBuf,
    paths: Paths,
    artifact: Artifact,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("airship-upgrade-{}", random_hex(16)?));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let uid = fs::metadata(&root)?.uid();
        let paths = Paths::resolve(&root.join("home"), uid)?;
        let writer = Writer::open(
            paths.clone(),
            "box-b".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?;
        drop(writer);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(paths.home().join("bin"))?;
        fs::write(paths.home().join("bin/airship"), b"old-native-fixture")?;
        fs::set_permissions(
            paths.home().join("bin/airship"),
            fs::Permissions::from_mode(0o700),
        )?;
        let (backend, label) = if cfg!(target_os = "macos") {
            (Backend::Launchd, "party.airship.service")
        } else {
            (Backend::Systemd, "airship.service")
        };
        let definition = manager::definition(
            backend,
            label,
            &[
                paths
                    .home()
                    .join("bin/airship")
                    .to_string_lossy()
                    .into_owned(),
                "service".into(),
                "run".into(),
            ],
            paths.home(),
        )?;
        let path = root.join("service-definition");
        fs::write(&path, &definition)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let state = State {
            scheduler: true,
            outside: vec![Registration {
                path,
                digest: manager::digest(definition.as_bytes()),
                label: label.into(),
            }],
            ..State::default()
        };
        let owner = paths.acquire_owner()?;
        let connection = rw(&paths)?;
        connection.execute(
            "INSERT INTO installation(singleton,content) VALUES(1,?1)",
            [serde_json::to_string(&state)?],
        )?;
        connection.execute("INSERT INTO units(id,name,host,spec,launch_id,session_id,pane,phase,revision,started,operation_id) VALUES('unit-fixture','fixture','box-b','{}','launch-fixture','session-fixture','%987','live',1,1,'op-unit')",[])?;
        connection.execute("INSERT INTO launch_roots(launch_id,unit_id,pid,native_start,boot_id,uid,gid,restrictions,created_at) VALUES('launch-fixture','unit-fixture',9876,'fixture-start','fixture-boot',1000,1000,'{}',1)",[])?;
        connection.execute("INSERT INTO unit_session_state(unit,payload) VALUES('unit-fixture',?1)",[json!({"runner_process":"fixture-runner-start","authentication_bootstrap":"fixture-context"}).to_string()])?;
        drop(connection);
        drop(owner);
        let bytes = b"new-native-fixture".to_vec();
        let artifact = Artifact {
            sha256: hash(&bytes),
            bytes,
            source: root.join("artifact"),
        };
        Ok(Self {
            root,
            paths,
            artifact,
        })
    }
    fn auth(&self) -> Authorization {
        Authorization {
            principal_key: "external:box-b:fixture".into(),
            asker_key: "fixture".into(),
            policy_revision: 0,
            inspect: InspectionScope::External,
        }
    }
    fn request(&self) -> storage::Result<Request> {
        let connection = ro(&self.paths)?;
        let generation =
            connection.query_row("SELECT generation FROM meta WHERE singleton=1", [], |r| {
                r.get(0)
            })?;
        Ok(Request::Prepare {
            authorization: self.auth(),
            generation,
            key: RequestKey::generate(SystemClock.now())?,
            artifact: self.artifact.sha256.clone(),
            token: "a".repeat(64),
        })
    }
    fn prepare(&self) -> Result<Permit, Box<dyn std::error::Error>> {
        let owner = self.paths.acquire_owner()?;
        let mut connection = rw(&self.paths)?;
        let reply = apply(
            &mut connection,
            &self.paths,
            self.request()?,
            SystemClock.now(),
        )?;
        drop(connection);
        drop(owner);
        Ok(serde_json::from_value(reply)?)
    }
    fn unit(&self) -> storage::Result<Value> {
        let connection = ro(&self.paths)?;
        let unit: (String, String, String, String) = connection.query_row(
            "SELECT launch_id,session_id,pane,phase FROM units WHERE id='unit-fixture'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let process: (u64, String, String) = connection.query_row(
            "SELECT pid,native_start,boot_id FROM launch_roots WHERE launch_id='launch-fixture'",
            [],
            |r| Ok((crate::storage::unsigned(r, 0)?, r.get(1)?, r.get(2)?)),
        )?;
        let session: String = connection.query_row(
            "SELECT payload FROM unit_session_state WHERE unit='unit-fixture'",
            [],
            |r| r.get(0),
        )?;
        Ok(json!({"unit":unit,"process":process,"session":session}))
    }
    fn finish(&self, permit: &Permit, succeeded: bool) -> storage::Result<Value> {
        let owner = self.paths.acquire_owner()?;
        let mut connection = rw(&self.paths)?;
        let value = apply(
            &mut connection,
            &self.paths,
            Request::Finish {
                authorization: self.auth(),
                operation: permit.operation.clone(),
                token: permit.token.clone(),
                succeeded,
            },
            SystemClock.now(),
        );
        drop(connection);
        drop(owner);
        value
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Manager {
    actions: Mutex<Vec<Action>>,
    definition: OwnedDefinition,
    active: AtomicBool,
    fail_start: AtomicBool,
    inject_blocker: Option<PathBuf>,
}
impl Manager {
    fn new(permit: &Permit) -> Self {
        Self {
            actions: Mutex::new(Vec::new()),
            definition: permit.plan.definition.clone(),
            active: AtomicBool::new(true),
            fail_start: AtomicBool::new(false),
            inject_blocker: None,
        }
    }
}
impl ServiceManager for Manager {
    fn preflight(&self) -> io::Result<()> {
        Ok(())
    }
    fn inspect(&self, definition: &OwnedDefinition) -> io::Result<manager::Inspection> {
        assert_eq!(definition.path, self.definition.path);
        assert!(!definition.label.contains("tmux"));
        Ok(manager::Inspection {
            loaded: self.active.load(Ordering::SeqCst),
            active: self.active.load(Ordering::SeqCst),
            definition_current: true,
            loaded_path: Some(definition.path.clone()),
            owner_uid: Some(definition.uid),
            ..manager::Inspection::default()
        })
    }
    fn request(&self, definition: OwnedDefinition, action: Action) -> io::Result<()> {
        assert_eq!(definition.path, self.definition.path);
        assert_eq!(definition.label, self.definition.label);
        self.actions
            .lock()
            .map_err(|_| io::Error::other("fixture lock"))?
            .push(action);
        match action {
            Action::Stop => {
                self.active.store(false, Ordering::SeqCst);
                if let Some(database) = &self.inject_blocker {
                    let connection = Connection::open(database).map_err(io::Error::other)?;
                    connection.execute("INSERT INTO move_records(id,role,state,revision,payload,terminal,updated_at) VALUES('mv-fixture','source','waiting',1,'{}',0,1)",[]).map_err(io::Error::other)?;
                }
            }
            Action::Start => {
                if self.fail_start.swap(false, Ordering::SeqCst) {
                    return Err(io::Error::other("fixture start failure"));
                }
                self.active.store(true, Ordering::SeqCst);
            }
            Action::Register => {}
            _ => return Err(io::Error::other("unexpected manager action")),
        }
        Ok(())
    }
}
struct ProbeFixture {
    version_ok: bool,
    fail_new_ready: bool,
    fail_all_ready: bool,
    new_hash: String,
}
impl Probe for ProbeFixture {
    fn version(&self, _: &Path, _: &Path) -> Result<String, ErrorRecord> {
        if self.version_ok {
            Ok("9.1.0".into())
        } else {
            Err(error("version_skew", "fixture incompatible version"))
        }
    }
    fn ready(&self, plan: &Plan) -> Result<(), ErrorRecord> {
        if self.fail_all_ready
            || (self.fail_new_ready
                && read(&plan.home.join("bin/airship"), MAX_ARTIFACT)
                    .is_ok_and(|bytes| hash(&bytes) == self.new_hash))
        {
            Err(error("version_skew", "fixture handshake mismatch"))
        } else {
            Ok(())
        }
    }
}
fn probe(fixture: &Fixture) -> ProbeFixture {
    ProbeFixture {
        version_ok: true,
        fail_new_ready: false,
        fail_all_ready: false,
        new_hash: fixture.artifact.sha256.clone(),
    }
}

#[test]
fn upgrade_swaps_verified_bytes_and_preserves_native_unit_identity() -> TestResult {
    let fixture = Fixture::new()?;
    let before = fixture.unit()?;
    let permit = fixture.prepare()?;
    stage_local(fixture.paths.home(), &fixture.artifact)
        .map_err(|e| io::Error::other(e.message))?;
    let manager = Manager::new(&permit);
    let result = execute(&permit, false, &manager, &probe(&fixture))
        .map_err(|e| io::Error::other(e.message))?;
    assert_eq!(result["version"], "9.1.0");
    assert_eq!(
        fs::read(fixture.paths.home().join("bin/airship"))?,
        fixture.artifact.bytes
    );
    assert_eq!(fs::read(previous(&permit))?, b"old-native-fixture");
    assert_eq!(before, fixture.unit()?);
    let finished = fixture.finish(&permit, true)?;
    assert_eq!(finished["version"], "9.1.0");
    assert!(manager.active.load(Ordering::SeqCst));
    assert!(!pending(fixture.paths.home())?);
    let actions = manager.actions.lock().map_err(|_| "fixture lock")?;
    assert_eq!(actions.first(), Some(&Action::Stop));
    assert_eq!(actions.last(), Some(&Action::Start));
    Ok(())
}

#[test]
fn failed_handshake_restores_previous_bytes_and_service() -> TestResult {
    let fixture = Fixture::new()?;
    let before = fixture.unit()?;
    let permit = fixture.prepare()?;
    stage_local(fixture.paths.home(), &fixture.artifact)
        .map_err(|e| io::Error::other(e.message))?;
    let manager = Manager::new(&permit);
    let mut probe = probe(&fixture);
    probe.fail_new_ready = true;
    let failure = execute(&permit, false, &manager, &probe)
        .err()
        .ok_or("expected rollback")?;
    assert_eq!(failure.details["rolled_back"], true);
    assert_eq!(
        fs::read(fixture.paths.home().join("bin/airship"))?,
        b"old-native-fixture"
    );
    assert_eq!(before, fixture.unit()?);
    assert!(manager.active.load(Ordering::SeqCst));
    assert_eq!(fixture.finish(&permit, false)?["rolled_back"], true);
    assert!(execute(&permit, false, &manager, &probe).is_err());
    Ok(())
}

#[test]
fn failed_manager_start_restores_the_previous_service() -> TestResult {
    let fixture = Fixture::new()?;
    let permit = fixture.prepare()?;
    stage_local(fixture.paths.home(), &fixture.artifact)
        .map_err(|e| io::Error::other(e.message))?;
    let manager = Manager::new(&permit);
    manager.fail_start.store(true, Ordering::SeqCst);
    let failure = execute(&permit, false, &manager, &probe(&fixture))
        .err()
        .ok_or("expected failed start")?;
    assert_eq!(failure.details["rolled_back"], true);
    assert_eq!(
        fs::read(fixture.paths.home().join("bin/airship"))?,
        b"old-native-fixture"
    );
    assert!(manager.active.load(Ordering::SeqCst));
    fixture.finish(&permit, false)?;
    Ok(())
}

#[test]
fn unconfirmed_rollback_keeps_the_operation_unknown_and_fenced() -> TestResult {
    let fixture = Fixture::new()?;
    let permit = fixture.prepare()?;
    stage_local(fixture.paths.home(), &fixture.artifact)
        .map_err(|e| io::Error::other(e.message))?;
    let manager = Manager::new(&permit);
    let mut probe = probe(&fixture);
    probe.fail_all_ready = true;
    let failure = execute(&permit, false, &manager, &probe)
        .err()
        .ok_or("expected unknown rollback")?;
    assert_eq!(failure.details["rolled_back"], false);
    assert_eq!(failure.details["outcome"], "unknown");
    assert!(pending(fixture.paths.home())?);
    assert_eq!(
        fs::read(fixture.paths.home().join("bin/airship"))?,
        b"old-native-fixture"
    );
    assert!(execute(&permit, false, &manager, &probe).is_err());
    Ok(())
}

#[test]
fn checksum_and_version_failures_do_not_stop_the_service() -> TestResult {
    let fixture = Fixture::new()?;
    let permit = fixture.prepare()?;
    let path = stage_local(fixture.paths.home(), &fixture.artifact)
        .map_err(|e| io::Error::other(e.message))?;
    let manager = Manager::new(&permit);
    fs::write(&path, b"changed")?;
    assert!(execute(&permit, false, &manager, &probe(&fixture)).is_err());
    fs::write(&path, &fixture.artifact.bytes)?;
    let mut probe = probe(&fixture);
    probe.version_ok = false;
    assert_eq!(
        execute(&permit, false, &manager, &probe)
            .err()
            .map(|e| e.code),
        Some("version_skew".into())
    );
    assert!(
        manager
            .actions
            .lock()
            .map_err(|_| "fixture lock")?
            .is_empty()
    );
    fixture.finish(&permit, false)?;
    Ok(())
}

#[test]
fn active_move_records_survive_recovery_upgrade_preparation() -> TestResult {
    let fixture = Fixture::new()?;
    let owner = fixture.paths.acquire_owner()?;
    let mut connection = rw(&fixture.paths)?;
    connection.execute("INSERT INTO move_records(id,role,state,revision,payload,terminal,updated_at) VALUES('mv-fixture','source','waiting',1,'{}',0,1)", [])?;
    let permit = apply(
        &mut connection,
        &fixture.paths,
        fixture.request()?,
        SystemClock.now(),
    )?;
    assert!(permit["operation"].is_string());
    let saved: (String, i64) = connection.query_row(
        "SELECT state,revision FROM move_records WHERE id='mv-fixture'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(saved, ("waiting".into(), 1));
    drop(connection);
    drop(owner);
    Ok(())
}

#[test]
fn unknown_operations_refuse_upgrade_intent() -> TestResult {
    let fixture = Fixture::new()?;
    let owner = fixture.paths.acquire_owner()?;
    let mut connection = rw(&fixture.paths)?;
    connection.execute("DELETE FROM move_records", [])?;
    connection.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,kind,phase,outcome,revision,created_at,updated_at,policy_revision) SELECT generation,'op-unknown','key-unknown',1,'fixture','digest','send','failed','unknown',1,1,1,0 FROM meta",[])?;
    assert!(matches!(
        apply(
            &mut connection,
            &fixture.paths,
            fixture.request()?,
            SystemClock.now()
        ),
        Err(storage::Error::InvalidRequest(
            "upgrade_uncertain_operations"
        ))
    ));
    assert_eq!(
        connection.query_row(
            "SELECT count(*) FROM operations WHERE kind='host upgrade'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    drop(connection);
    drop(owner);
    Ok(())
}

#[test]
fn move_started_during_shutdown_survives_swap_and_service_restart() -> TestResult {
    let fixture = Fixture::new()?;
    let before = fixture.unit()?;
    let permit = fixture.prepare()?;
    stage_local(fixture.paths.home(), &fixture.artifact)
        .map_err(|e| io::Error::other(e.message))?;
    let mut manager = Manager::new(&permit);
    manager.inject_blocker = Some(fixture.paths.database());
    let result = execute(&permit, false, &manager, &probe(&fixture))
        .map_err(|failure| io::Error::other(failure.message))?;
    assert_eq!(result["version"], "9.1.0");
    assert_eq!(
        fs::read(fixture.paths.home().join("bin/airship"))?,
        fixture.artifact.bytes
    );
    assert_eq!(fs::read(previous(&permit))?, b"old-native-fixture");
    assert_eq!(before, fixture.unit()?);
    let connection = ro(&fixture.paths)?;
    let retained: (String, i64, bool) = connection.query_row(
        "SELECT state,revision,terminal FROM move_records WHERE id='mv-fixture'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(retained, ("waiting".into(), 1, false));
    drop(connection);
    assert_eq!(fixture.finish(&permit, true)?["version"], "9.1.0");
    assert!(manager.active.load(Ordering::SeqCst));
    assert!(!pending(fixture.paths.home())?);
    Ok(())
}

#[test]
fn permit_substitution_and_replay_never_reach_the_manager() -> TestResult {
    let fixture = Fixture::new()?;
    let permit = fixture.prepare()?;
    stage_local(fixture.paths.home(), &fixture.artifact)
        .map_err(|e| io::Error::other(e.message))?;
    let manager = Manager::new(&permit);
    let mut changed = permit.clone();
    changed.plan.artifact = "b".repeat(64);
    assert!(execute(&changed, false, &manager, &probe(&fixture)).is_err());
    let mut changed = permit.clone();
    changed.token = "b".repeat(64);
    assert!(execute(&changed, false, &manager, &probe(&fixture)).is_err());
    assert!(
        manager
            .actions
            .lock()
            .map_err(|_| "fixture lock")?
            .is_empty()
    );
    Ok(())
}

#[test]
fn forged_home_and_legacy_selector_never_reach_the_manager() -> TestResult {
    let fixture = Fixture::new()?;
    let permit = fixture.prepare()?;
    let manager = Manager::new(&permit);
    let mut forged = permit.clone();
    forged.plan.home = fixture.root.join("unenrolled");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&forged.plan.home)?;
    assert!(execute(&forged, false, &manager, &probe(&fixture)).is_err());
    assert!(!forged.plan.home.join("run").exists());
    let uid = fs::metadata(fixture.paths.home())?.uid();
    let mut selector =
        crate::migrate::selector::load(fixture.paths.home(), uid)?.ok_or("selector missing")?;
    selector.engine = "legacy".into();
    crate::migrate::selector::save(fixture.paths.home(), &selector)?;
    assert!(execute(&permit, false, &manager, &probe(&fixture)).is_err());
    assert!(
        manager
            .actions
            .lock()
            .map_err(|_| "fixture lock")?
            .is_empty()
    );
    Ok(())
}

struct ReplyRunner(Vec<u8>);
impl Runner for ReplyRunner {
    fn run(&self, _: &SshRoute, _: &str, _: &[u8]) -> Result<Vec<u8>, ErrorRecord> {
        Ok(self.0.clone())
    }
}
#[test]
fn legacy_installation_remedy_is_offline_migration() -> TestResult {
    let route = SshRoute {
        executable: "/fixture/ssh".into(),
        alias: "box-b".into(),
        options: Vec::new(),
        binary: String::new(),
    };
    let target = Target {
        platform: super::super::Platform::LinuxIntel,
        home: "/fixture/worker".into(),
    };
    let legacy = airship_protocol::public::Envelope::success(
        "version",
        "box-b",
        json!({"version":"1.0.0","python":"3","zipapp":true}),
    );
    let response = format!("{}\n{}", "a".repeat(64), serde_json::to_string(&legacy)?);
    let failure = installed(&ReplyRunner(response.into_bytes()), &route, &target)
        .err()
        .ok_or("expected migration refusal")?;
    assert_eq!(failure.code, "migration_required");
    assert_eq!(failure.hint.as_deref(), Some("airship migrate check"));
    assert!(
        installed(&ReplyRunner(b"absent\n".to_vec()), &route, &target)
            .map_err(|e| io::Error::other(e.message))?
            .is_none()
    );
    Ok(())
}
