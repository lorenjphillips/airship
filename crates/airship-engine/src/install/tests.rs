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
#[test]
fn fresh_repeated_init_persists_choice_and_releases_owner() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    assert_eq!(apply(&writer, fixture.request())?["scheduler"], false);
    assert_eq!(
        crate::config::Config::load(fixture.paths.home())
            .map_err(|e| e.message)?
            .host,
        "box-a"
    );
    let config = fs::read(fixture.paths.home().join("config.json"))?;
    let mut request = fixture.request();
    request.options.scheduler = None;
    assert_eq!(apply(&writer, request)?["scheduler"], false);
    assert_eq!(fs::read(fixture.paths.home().join("config.json"))?, config);
    assert_eq!(
        fs::metadata(
            fixture
                .paths
                .home()
                .join("lib/frameworks/fixture/framework.json")
        )?
        .mode()
            & 0o777,
        0o600
    );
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
    plan.ok_or("missing cleanup plan")?.finish()?;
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
    assert!(!fixture.root.join(".terminfo/x/xterm-ghostty").exists());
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
