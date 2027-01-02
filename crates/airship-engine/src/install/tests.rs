use super::*;
use crate::{
    decisions::DecisionLimits,
    operations::{InspectionScope, random_hex},
    storage::{DbReply, DbRequest, SystemClock, Writer},
};
use std::{os::unix::fs::MetadataExt, sync::Arc};

type TestResult = Result<(), Box<dyn std::error::Error>>;
struct Fixture {
    root: PathBuf,
    paths: Paths,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("airship-install-{}", random_hex(16)?));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let paths = Paths::resolve(&root.join("airship"), fs::metadata(&root)?.uid())?;
        Ok(Self { root, paths })
    }
    fn writer(&self) -> storage::Result<Writer> {
        Writer::open(
            self.paths.clone(),
            "box-a".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )
    }
    fn request(&self) -> Request {
        Request {
            authorization: Authorization {
                principal_key: "external:fixture".into(),
                asker_key: "fixture".into(),
                policy_revision: 0,
                inspect: InspectionScope::External,
            },
            options: Options {
                scheduler: Some(false),
                ..Options::default()
            },
            resources: vec![Resource {
                path: "fixture/framework.json".into(),
                bytes: b"{}".to_vec(),
                executable: false,
            }],
            terminfo: Vec::new(),
            user_home: self.root.clone(),
            executable: "/fixture/bin/airship".into(),
            dry_run: false,
            manager: Arc::new(manager::NativeServiceManager),
            tmux_executable: None,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn apply(writer: &Writer, request: Request) -> Result<Value, Box<dyn std::error::Error>> {
    match writer.submit_blocking(DbRequest::Install(request))? {
        DbReply::Installed(result) => result.map_err(|e| e.message.into()),
        _ => Err("unexpected reply".into()),
    }
}

struct RecoveryManager {
    paths: Paths,
    observed: std::sync::Mutex<Option<manager::Inspection>>,
    calls: std::sync::Mutex<Vec<manager::Action>>,
}

impl manager::ServiceManager for RecoveryManager {
    fn preflight(&self) -> std::io::Result<()> {
        Ok(())
    }
    fn inspect(
        &self,
        definition: &manager::OwnedDefinition,
    ) -> std::io::Result<manager::Inspection> {
        Ok(self
            .observed
            .lock()
            .map_err(|_| std::io::Error::other("inspection"))?
            .clone()
            .unwrap_or(manager::Inspection {
                loaded: true,
                enabled: true,
                active: false,
                pid: None,
                definition_current: true,
                loaded_path: Some(definition.path.clone()),
                owner_uid: Some(definition.uid),
            }))
    }
    fn request(&self, _: manager::OwnedDefinition, action: manager::Action) -> std::io::Result<()> {
        let _owner = self.paths.acquire_owner().map_err(std::io::Error::other)?;
        self.calls
            .lock()
            .map_err(|_| std::io::Error::other("calls"))?
            .push(action);
        Ok(())
    }
}

#[test]
fn recovery_starts_only_recorded_inactive_service_after_releasing_owner() -> TestResult {
    let fixture = Fixture::new()?;
    let recorder = Arc::new(RecoveryManager {
        paths: fixture.paths.clone(),
        observed: Default::default(),
        calls: Default::default(),
    });
    let writer = fixture.writer()?;
    let mut request = fixture.request();
    request.options.scheduler = Some(true);
    request.manager = recorder.clone();
    request.tmux_executable = Some(fixture.root.join("bin/tmux"));
    apply(&writer, request)?;
    let uid = fs::metadata(fixture.paths.home())?.uid();
    assert!(
        !recovery::start_registered(fixture.paths.home(), uid, recorder.as_ref(), false)
            .map_err(|e| e.message)?
    );
    assert!(recorder.calls.lock().map_err(|_| "calls")?.is_empty());
    drop(writer);
    assert!(
        recovery::start_registered(fixture.paths.home(), uid, recorder.as_ref(), false)
            .map_err(|e| e.message)?
    );
    assert_eq!(
        *recorder.calls.lock().map_err(|_| "calls")?,
        vec![manager::Action::Start]
    );
    recorder.calls.lock().map_err(|_| "calls")?.clear();
    *recorder.observed.lock().map_err(|_| "inspection")? = Some(manager::Inspection::default());
    assert!(
        recovery::start_registered(fixture.paths.home(), uid, recorder.as_ref(), false)
            .map_err(|e| e.message)?
    );
    assert_eq!(
        *recorder.calls.lock().map_err(|_| "calls")?,
        vec![manager::Action::Register, manager::Action::Start]
    );
    recorder.calls.lock().map_err(|_| "calls")?.clear();
    let saved = state(fixture.paths.home())?.ok_or("installation")?;
    let registration = saved
        .outside
        .iter()
        .find(|r| r.label == "party.airship.service" || r.label == "airship.service")
        .ok_or("registration")?;
    *recorder.observed.lock().map_err(|_| "inspection")? = Some(manager::Inspection {
        loaded: true,
        enabled: true,
        active: true,
        pid: Some(42),
        definition_current: true,
        loaded_path: Some(registration.path.clone()),
        owner_uid: Some(uid),
    });
    assert!(
        !recovery::start_registered(fixture.paths.home(), uid, recorder.as_ref(), false)
            .map_err(|e| e.message)?
    );
    assert!(recorder.calls.lock().map_err(|_| "calls")?.is_empty());
    recorder
        .observed
        .lock()
        .map_err(|_| "inspection")?
        .as_mut()
        .ok_or("inspection")?
        .owner_uid = Some(uid.saturating_add(1));
    let failure = recovery::start_registered(fixture.paths.home(), uid, recorder.as_ref(), false)
        .err()
        .ok_or("accepted foreign owner")?;
    assert_eq!(failure.details["reason"], "manager_mismatch");
    fs::write(&registration.path, b"changed")?;
    let failure = recovery::start_registered(fixture.paths.home(), uid, recorder.as_ref(), false)
        .err()
        .ok_or("accepted edited definition")?;
    assert_eq!(failure.details["reason"], "definition_changed");
    assert!(recorder.calls.lock().map_err(|_| "calls")?.is_empty());
    assert_eq!(fs::read(&registration.path)?, b"changed");
    Ok(())
}

#[test]
fn recovery_preserves_no_scheduler_and_missing_installation() -> TestResult {
    let fixture = Fixture::new()?;
    let uid = fs::metadata(fixture.paths.home())?.uid();
    let missing = recovery::start_registered(
        fixture.paths.home(),
        uid,
        &manager::NativeServiceManager,
        false,
    )
    .err()
    .ok_or("started missing install")?;
    assert_eq!(missing.details["reason"], "not_registered");
    let writer = fixture.writer()?;
    apply(&writer, fixture.request())?;
    drop(writer);
    let disabled = recovery::start_registered(
        fixture.paths.home(),
        uid,
        &manager::NativeServiceManager,
        false,
    )
    .err()
    .ok_or("started disabled service")?;
    assert_eq!(disabled.details["reason"], "scheduler_disabled");
    assert!(!fixture.root.join("Library").exists());
    Ok(())
}
#[test]
fn fresh_repeated_init_persists_choice_and_releases_owner() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let script = b"#!/bin/sh\nexit 0\n";
    let request_with_script = || {
        let mut request = fixture.request();
        request.resources.push(Resource {
            path: "fixture/bin/run.sh".into(),
            bytes: script.to_vec(),
            executable: true,
        });
        request
    };
    assert_eq!(apply(&writer, request_with_script())?["scheduler"], false);
    assert_eq!(
        crate::config::Config::load(fixture.paths.home())
            .map_err(|e| e.message)?
            .host,
        "box-a"
    );
    let config = fs::read(fixture.paths.home().join("config.json"))?;
    let mut request = request_with_script();
    request.options.scheduler = None;
    assert_eq!(apply(&writer, request)?["scheduler"], false);
    assert_eq!(fs::read(fixture.paths.home().join("config.json"))?, config);
    let managed = fixture.paths.home().join("lib/frameworks/fixture");
    let document = managed.join("framework.json");
    let executable = managed.join("bin/run.sh");
    assert_eq!(fs::read(&document)?, b"{}");
    assert_eq!(fs::metadata(document)?.mode() & 0o777, 0o600);
    assert_eq!(fs::read(&executable)?, script);
    assert_eq!(fs::metadata(executable)?.mode() & 0o777, 0o700);
    assert!(!fixture.root.join("Library").exists());
    drop(writer);
    assert!(
        !state(fixture.paths.home())?
            .ok_or("missing state")?
            .scheduler
    );
    drop(fixture.writer()?);
    Ok(())
}
#[test]
fn dry_run_lists_outside_files_without_bootstrapping() -> TestResult {
    let fixture = Fixture::new()?;
    let home = fixture.root.join("absent");
    let preview =
        preview(&home, "box-a", &Options::default(), &fixture.root, None).map_err(|e| e.message)?;
    assert_eq!(
        preview["files_outside_home"]
            .as_array()
            .ok_or("no files")?
            .len(),
        4
    );
    assert!(!home.exists());
    let writer = fixture.writer()?;
    let mut request = fixture.request();
    request.dry_run = true;
    apply(&writer, request)?;
    assert!(!fixture.paths.home().join("config.json").exists());
    assert!(!fixture.paths.home().join("lib").exists());
    Ok(())
}
#[test]
fn unowned_edited_and_symlink_resources_are_preserved() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    apply(&writer, fixture.request())?;
    let path = fixture
        .paths
        .home()
        .join("lib/frameworks/fixture/framework.json");
    fs::write(&path, b"edited")?;
    assert!(apply(&writer, fixture.request()).is_err());
    assert_eq!(fs::read(&path)?, b"edited");
    fs::remove_file(&path)?;
    std::os::unix::fs::symlink(fixture.root.join("unrelated"), &path)?;
    assert!(apply(&writer, fixture.request()).is_err());
    assert!(!fixture.root.join("unrelated").exists());
    Ok(())
}
#[test]
fn native_registration_and_unit_requests_fail_before_publication() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut request = fixture.request();
    request.options.scheduler = Some(true);
    assert!(writer.submit_blocking(DbRequest::Install(request)).is_err());
    assert!(!fixture.paths.home().join("config.json").exists());
    let mut request = fixture.request();
    request.authorization.inspect = InspectionScope::Unit("box-a:unit".into());
    assert!(writer.submit_blocking(DbRequest::Install(request)).is_err());
    assert!(!fixture.paths.home().join("config.json").exists());
    Ok(())
}

#[test]
fn terminfo_preserves_unowned_and_edited_entries() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let path = fixture.root.join(".terminfo/x/xterm-ghostty");
    fs::create_dir_all(path.parent().ok_or("parent")?)?;
    fs::write(&path, b"unrelated")?;
    let mut request = fixture.request();
    request.terminfo.push(Resource {
        path: "x/xterm-ghostty".into(),
        bytes: b"compiled".to_vec(),
        executable: false,
    });
    apply(&writer, request)?;
    assert_eq!(fs::read(&path)?, b"unrelated");
    fs::remove_file(&path)?;
    let mut request = fixture.request();
    request.terminfo.push(Resource {
        path: "x/xterm-ghostty".into(),
        bytes: b"compiled".to_vec(),
        executable: false,
    });
    apply(&writer, request)?;
    assert_eq!(fs::read(&path)?, b"compiled");
    fs::write(&path, b"edited")?;
    let mut request = fixture.request();
    request.terminfo.push(Resource {
        path: "x/xterm-ghostty".into(),
        bytes: b"new".to_vec(),
        executable: false,
    });
    apply(&writer, request)?;
    assert_eq!(fs::read(path)?, b"edited");
    Ok(())
}

fn remove(
    writer: &Writer,
    keep_data: bool,
    dry_run: bool,
) -> Result<(Value, Option<uninstall::Plan>), Box<dyn std::error::Error>> {
    match writer.submit_blocking(DbRequest::Uninstall(uninstall::Request {
        authorization: Authorization {
            principal_key: "external:fixture".into(),
            asker_key: "fixture".into(),
            policy_revision: 0,
            inspect: InspectionScope::External,
        },
        keep_data,
        dry_run,
        tmux: None,
    }))? {
        DbReply::Uninstalled(result) => result.map_err(|e| e.message.into()),
        _ => Err("unexpected uninstall reply".into()),
    }
}
#[test]
fn uninstall_keeps_data_and_edited_outside_files() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut request = fixture.request();
    request.terminfo.push(Resource {
        path: "x/xterm-ghostty".into(),
        bytes: b"compiled".to_vec(),
        executable: false,
    });
    apply(&writer, request)?;
    let outside = fixture.root.join(".terminfo/x/xterm-ghostty");
    fs::write(&outside, b"edited")?;
    assert!(remove(&writer, true, true)?.1.is_none());
    assert!(!uninstall::pending(fixture.paths.home())?);
    let (data, plan) = remove(&writer, true, false)?;
    assert_eq!(data["kept"], json!([outside]));
    assert!(uninstall::pending(fixture.paths.home())?);
    drop(writer);
    assert!(plan.is_some());
    uninstall::complete(&fixture.paths, &manager::NativeServiceManager)?;
    assert!(fixture.paths.database().is_file());
    assert!(fixture.paths.home().join("config.json").is_file());
    assert!(!fixture.paths.home().join("lib").exists());
    assert!(!fixture.paths.home().join("run").exists());
    assert_eq!(fs::read(outside)?, b"edited");
    Ok(())
}
#[test]
fn uninstall_removes_only_tracked_terminal_file_and_checks_directory_identity() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut request = fixture.request();
    request.terminfo.push(Resource {
        path: "x/xterm-ghostty".into(),
        bytes: b"compiled".to_vec(),
        executable: false,
    });
    apply(&writer, request)?;
    let unrelated = fixture.root.join(".terminfo/x/unrelated");
    fs::write(&unrelated, b"retained")?;
    let (_, plan) = remove(&writer, false, false)?;
    drop(writer);
    let run = fixture.paths.home().join("run");
    fs::rename(&run, fixture.paths.home().join("old-run"))?;
    fs::create_dir(&run)?;
    assert!(plan.ok_or("missing cleanup plan")?.finish().is_err());
    assert!(fixture.paths.database().is_file());
    assert!(fixture.root.join(".terminfo/x/xterm-ghostty").exists());
    assert_eq!(fs::read(unrelated)?, b"retained");
    Ok(())
}

#[test]
fn init_permission_change_records_audit_with_framework_publication() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut request = fixture.request();
    request.options.permissions = Some("unattended".into());
    assert!(apply(&writer, request).is_err());
    assert!(!fixture.paths.home().join("config.json").exists());
    let mut request = fixture.request();
    request.options.permissions = Some("unattended".into());
    request.options.confirmation = Some("unattended box-a".into());
    apply(&writer, request)?;
    let connection = rusqlite::Connection::open_with_flags(
        fixture.paths.database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let count: i64 =
        connection.query_row("SELECT count(*) FROM permission_audit", [], |r| r.get(0))?;
    assert_eq!(count, 1);
    assert_eq!(
        Document::load(fixture.paths.home())
            .map_err(|e| e.message)?
            .raw["hosts"]["box-a"]["permissions"]["mode"],
        "unattended"
    );
    Ok(())
}

#[test]
fn init_migrates_placeholder_without_changing_named_identity() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.paths.home().join("config.json"),
        br#"{"self":"local","hosts":{"local":{"label":"kept"}}}"#,
    )?;
    let writer = Writer::open(
        fixture.paths.clone(),
        "local".into(),
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )?;
    let mut request = fixture.request();
    request.options.controller_id = Some("box-a".into());
    let result = apply(&writer, request)?;
    assert_eq!(result["controller_renamed"], json!(["local", "box-a"]));
    assert_eq!(
        Document::load(fixture.paths.home())
            .map_err(|e| e.message)?
            .raw["hosts"]["box-a"]["label"],
        "kept"
    );
    drop(writer);
    let writer = fixture.writer()?;
    apply(&writer, fixture.request())?;
    let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
        return Err("status reply".into());
    };
    assert_eq!(status.host_identity, "box-a");
    Ok(())
}

#[test]
fn injected_manager_registers_tracked_definitions_after_bootstrap_releases_ownership() -> TestResult
{
    struct Manager {
        paths: Paths,
        calls: std::sync::Mutex<Vec<manager::Action>>,
    }
    impl manager::ServiceManager for Manager {
        fn preflight(&self) -> std::io::Result<()> {
            Ok(())
        }
        fn request(
            &self,
            _: manager::OwnedDefinition,
            action: manager::Action,
        ) -> std::io::Result<()> {
            let _owner = self.paths.acquire_owner().map_err(std::io::Error::other)?;
            self.calls
                .lock()
                .map_err(|_| std::io::Error::other("calls"))?
                .push(action);
            Ok(())
        }
    }
    let fixture = Fixture::new()?;
    let manager = Arc::new(Manager {
        paths: fixture.paths.clone(),
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let writer = fixture.writer()?;
    let mut request = fixture.request();
    request.options.scheduler = Some(true);
    request.manager = manager.clone();
    request.tmux_executable = Some(fixture.root.join("bin/tmux"));
    apply(&writer, request)?;
    drop(writer);
    let state = state(fixture.paths.home())?.ok_or("state missing")?;
    assert!(state.scheduler);
    assert!(!manager::activate(
        &state,
        fs::metadata(fixture.paths.home())?.uid(),
        manager.as_ref(),
        false
    )?);
    assert_eq!(
        manager
            .calls
            .lock()
            .map_err(|_| "calls")?
            .iter()
            .filter(|a| **a == manager::Action::Register)
            .count(),
        2
    );
    assert_eq!(
        manager
            .calls
            .lock()
            .map_err(|_| "calls")?
            .iter()
            .filter(|a| **a == manager::Action::Start)
            .count(),
        1
    );
    let contents = fs::read_to_string(
        &state
            .outside
            .iter()
            .find(|r| r.label.contains("tmux"))
            .ok_or("tmux definition")?
            .path,
    )?;
    let (flag, value) = match socket(&fixture.paths, &fixture.root).map_err(|e| e.message)? {
        crate::host::tmux::Socket::Name(name) => ("-L", name),
        crate::host::tmux::Socket::Path(path) => ("-S", path.display().to_string()),
    };
    assert!(contents.contains(flag));
    assert!(contents.contains(&value));
    Ok(())
}

#[test]
fn uninstall_handoff_requires_writer_release_and_preserves_work() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    apply(&writer, fixture.request())?;
    let work = fixture.paths.home().join("worktrees/fixture");
    fs::create_dir_all(&work)?;
    fs::write(work.join("uncommitted"), b"retain unique work")?;
    let preview =
        uninstall::preview(fixture.paths.home(), false, false)?.map_err(|error| error.message)?;
    assert_eq!(
        preview["preserved_work"],
        json!([fixture.paths.home().join("worktrees")])
    );
    assert!(!uninstall::pending(fixture.paths.home())?);
    let (data, plan) = remove(&writer, false, false)?;
    assert_eq!(data["completed"], false);
    assert_eq!(
        data["preserved_work"],
        json!([fixture.paths.home().join("worktrees")])
    );
    assert!(plan.is_some());
    assert!(matches!(
        uninstall::complete(&fixture.paths, &manager::NativeServiceManager),
        Err(storage::Error::Paths(crate::paths::Error::OwnerBusy))
    ));
    assert!(fixture.paths.database().is_file());
    drop(writer);
    let result = uninstall::complete(&fixture.paths, &manager::NativeServiceManager)?;
    assert_eq!(result["completed"], true);
    assert_eq!(fs::read(work.join("uncommitted"))?, b"retain unique work");
    assert!(!fixture.paths.database().exists());
    Ok(())
}

#[test]
fn uninstall_fences_writer_jobs_and_releases_owner_without_dropping_handle() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    apply(&writer, fixture.request())?;
    remove(&writer, true, false)?;
    assert!(matches!(
        writer.submit_blocking(DbRequest::Units(crate::units::Request::PendingJobs))?,
        DbReply::Units(crate::units::Reply::PendingJobs(0))
    ));
    assert!(matches!(
        writer.submit_blocking(DbRequest::Units(crate::units::Request::Launch {
            unit: "absent".into(), launch: "missing".into()
        }))?,
        DbReply::Units(crate::units::Reply::Launch(record)) if record.launch.is_none()
    ));
    assert!(matches!(
        writer.submit_blocking(DbRequest::RotateGeneration),
        Err(storage::Error::StoreBusy)
    ));
    assert!(matches!(
        writer.submit_blocking(DbRequest::UninstallHandoff)?,
        DbReply::Maintained
    ));
    drop(writer);
    let result = uninstall::complete(&fixture.paths, &manager::NativeServiceManager)?;
    assert_eq!(result["completed"], true);
    Ok(())
}

#[test]
fn uninstall_maintenance_keeps_authority_reads_available_after_restart() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    apply(&writer, fixture.request())?;
    remove(&writer, true, false)?;
    drop(writer);
    let maintenance = fixture.writer()?;
    let DbReply::UnitsRevision(before) = maintenance.submit_blocking(DbRequest::UnitsRevision)?
    else {
        return Err("missing authority revision".into());
    };
    assert!(matches!(
        maintenance.submit_blocking(DbRequest::Units(crate::units::Request::VerificationRoots(crate::units::RootQuery::Pids(vec![42]))))?,
        DbReply::Units(crate::units::Reply::VerificationRoots(roots)) if roots.is_empty()
    ));
    assert!(matches!(
        maintenance.submit_blocking(DbRequest::Units(crate::units::Request::PendingJobs))?,
        DbReply::Units(crate::units::Reply::PendingJobs(0))
    ));
    assert!(matches!(
        maintenance.submit_blocking(DbRequest::Units(crate::units::Request::Launch {
            unit: "absent".into(), launch: "missing".into()
        }))?,
        DbReply::Units(crate::units::Reply::Launch(record)) if record.launch.is_none()
    ));
    assert!(matches!(
        maintenance.submit_blocking(DbRequest::UnitsRevision)?,
        DbReply::UnitsRevision(after) if after == before
    ));
    assert!(matches!(
        maintenance.submit_blocking(DbRequest::RotateGeneration),
        Err(storage::Error::StoreBusy)
    ));
    assert!(matches!(
        maintenance.submit_blocking(DbRequest::UninstallHandoff)?,
        DbReply::Maintained
    ));
    drop(maintenance);
    let result = uninstall::complete(&fixture.paths, &manager::NativeServiceManager)?;
    assert_eq!(result["completed"], true);
    assert!(fixture.paths.database().is_file());
    assert!(fixture.paths.home().join("config.json").is_file());
    assert!(!fixture.paths.home().join("run").exists());
    Ok(())
}

#[test]
fn registered_uninstall_quiesces_and_verifies_injected_manager_before_completion() -> TestResult {
    struct MaintenanceManager(std::sync::Mutex<Vec<(String, manager::Action)>>);
    impl manager::ServiceManager for MaintenanceManager {
        fn preflight(&self) -> std::io::Result<()> {
            Ok(())
        }
        fn inspect(
            &self,
            definition: &manager::OwnedDefinition,
        ) -> std::io::Result<manager::Inspection> {
            let calls = self
                .0
                .lock()
                .map_err(|_| std::io::Error::other("fixture manager lock"))?;
            if calls.iter().any(|(label, action)| {
                label == &definition.label && *action == manager::Action::Unregister
            }) {
                return Ok(manager::Inspection::default());
            }
            Ok(manager::Inspection {
                loaded: true,
                enabled: true,
                active: false,
                pid: None,
                definition_current: true,
                loaded_path: Some(definition.path.clone()),
                owner_uid: Some(definition.uid),
            })
        }
        fn request(
            &self,
            definition: manager::OwnedDefinition,
            action: manager::Action,
        ) -> std::io::Result<()> {
            self.0
                .lock()
                .map_err(|_| std::io::Error::other("fixture manager lock"))?
                .push((definition.label, action));
            Ok(())
        }
    }
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let manager = Arc::new(MaintenanceManager(std::sync::Mutex::new(Vec::new())));
    let mut request = fixture.request();
    request.options.scheduler = Some(true);
    request.tmux_executable = Some(PathBuf::from("/fixture/bin/tmux"));
    request.manager = manager.clone();
    apply(&writer, request)?;
    remove(&writer, true, false)?;
    drop(writer);
    let completed = uninstall::complete(&fixture.paths, manager.as_ref())?;
    assert_eq!(completed["completed"], true);
    let calls = manager.0.lock().map_err(|_| "fixture manager lock")?;
    let quiesce = calls
        .iter()
        .position(|(label, action)| label.contains("tmux") && *action == manager::Action::Quiesce)
        .ok_or("quiesce missing")?;
    let unregister = calls
        .iter()
        .position(|(label, action)| {
            label.contains("tmux") && *action == manager::Action::Unregister
        })
        .ok_or("unregister missing")?;
    assert!(quiesce < unregister);
    assert!(
        calls.iter().any(
            |(label, action)| !label.contains("tmux") && *action == manager::Action::Unregister
        )
    );
    assert!(fixture.paths.home().join("config.json").exists());
    assert!(!fixture.paths.home().join("run").exists());
    Ok(())
}
