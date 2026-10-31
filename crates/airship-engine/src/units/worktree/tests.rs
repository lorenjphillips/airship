use super::*;
use crate::{
    decisions::DecisionLimits,
    operations::{Authorization, InspectionScope, RequestKey},
    storage::{DbReply, DbRequest, SystemClock, Writer},
    units::{Begin, Prepared, Reply, Request, Snapshot, public_unit},
};
use serde_json::json;
use std::{
    os::unix::fs::{PermissionsExt, symlink},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn wait(child: &mut std::process::Child) -> io::Result<std::process::ExitStatus> {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "worktree fixture timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires macOS containment and Git"]
fn start_worktree_lifecycle_is_contained() -> TestResult {
    if !Path::new("/usr/bin/sandbox-exec").is_file() || !Path::new("/usr/bin/git").is_file() {
        return Err("PENDING: native containment or Git unavailable".into());
    }
    let root = std::env::temp_dir().join(format!(
        "airship-start-worktree-{}",
        crate::operations::random_hex(16)?
    ));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let result = (|| -> TestResult {
        let fixture = root.join("fixture");
        fs::create_dir(&fixture)?;
        fs::write(root.join("containment-canary"), b"protected")?;
        let profile = root.join("sandbox.sb");
        fs::write(
            &profile,
            format!(
                "(version 1)\n(allow default)\n(deny network*)\n(deny file-write*)\n(allow file-write* (subpath {}))\n(allow file-write-data (literal \"/dev/null\"))\n",
                serde_json::to_string(&fixture)?
            ),
        )?;
        let mut child = Command::new("/usr/bin/sandbox-exec")
            .arg("-f")
            .arg(&profile)
            .arg(std::env::current_exe()?)
            .args([
                "--exact",
                "units::worktree::tests::start_worktree_fixture_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env("HOME", fixture.join("user"))
            .env("AIRSHIP_HOME", fixture.join("home"))
            .env("AIRSHIP_WORKTREE_FIXTURE", &fixture)
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", &fixture)
            .stdin(Stdio::null())
            .spawn()?;
        if !wait(&mut child)?.success() {
            return Err("contained start worktree fixture failed".into());
        }
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

fn spec(intent: &Intent) -> Result<Spec, serde_json::Error> {
    serde_json::from_value(json!({
        "worktree":intent,"role":"agent","runtime":"stub","cwd":intent.path,
        "tier":null,"weight":null,"model":null,"effort":null,"permissions":"ask",
        "framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":false,
        "launch":{"unit":"worker","cwd":intent.path,"unit_dir":"","mode":"tui",
            "model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,
            "session_id":"fixture-session","resume_id":null,"skills_dir":null,"extra_dirs":[],
            "env":{"AIRSHIP_TEST_NO_SERVICES":"1"}}
    }))
}

fn request(writer: &Writer, request: Request) -> storage::Result<Reply> {
    match writer.submit_blocking(DbRequest::Units(request))? {
        DbReply::Units(reply) => Ok(reply),
        _ => Err(storage::Error::Closed),
    }
}

fn snapshot(writer: &Writer) -> storage::Result<Snapshot> {
    match request(writer, Request::Read)? {
        Reply::Snapshot(snapshot) => Ok(snapshot),
        _ => Err(storage::Error::Closed),
    }
}

#[test]
#[ignore = "only run inside start_worktree_lifecycle_is_contained"]
fn start_worktree_fixture_child() -> TestResult {
    if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1") {
        return Err("fixture isolation required".into());
    }
    let root =
        PathBuf::from(std::env::var_os("AIRSHIP_WORKTREE_FIXTURE").ok_or("fixture required")?)
            .canonicalize()?;
    let user = PathBuf::from(std::env::var_os("HOME").ok_or("fixture HOME required")?);
    if user != root.join("user")
        || PathBuf::from(std::env::var_os("AIRSHIP_HOME").ok_or("fixture home required")?)
            != root.join("home")
    {
        return Err("fixture root mismatch".into());
    }
    let canary = root
        .parent()
        .ok_or("fixture parent required")?
        .join("containment-canary");
    if fs::OpenOptions::new().write(true).open(canary).is_ok() {
        return Err("native containment is not active".into());
    }
    fs::create_dir(&user)?;
    for runtime in [".claude", ".codex"] {
        fs::create_dir(user.join(runtime))?;
    }
    let source = root.join("project");
    fs::create_dir(&source)?;
    let executable = Path::new("/usr/bin/git");
    git(executable, &source, &["init", "--initial-branch=main"])?;
    fs::write(source.join("tracked"), b"base\n")?;
    git(executable, &source, &["add", "tracked"])?;
    git(
        executable,
        &source,
        &[
            "-c",
            "user.name=Fixture Author",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "Fixture base",
        ],
    )?;
    let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
    assert!(resolve(&paths, "worker", &source, None, None, executable).is_err());
    git(
        executable,
        &source,
        &["remote", "add", "origin", "/fixture/unreachable.git"],
    )?;
    git(
        executable,
        &source,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    )?;
    git(
        executable,
        &source,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    )?;
    let intent = resolve(&paths, "worker", &source, None, None, executable)?;
    assert_eq!(intent.path, paths.worktrees().join("project/worker"));
    assert_eq!(intent.branch, "airship/worker");
    assert_eq!(
        intent.base,
        git(executable, &source, &["rev-parse", "HEAD"])?
    );
    assert!(!paths.worktrees().exists());
    let launch_spec = spec(&intent)?;
    let open = || {
        Writer::open(
            paths.clone(),
            "box-b".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )
    };
    let writer = open()?;
    let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
        return Err("status required".into());
    };
    let begin = Begin {
        authorization: Authorization {
            principal_key: "external:box-a:fixture".into(),
            asker_key: "fixture".into(),
            policy_revision: 0,
            inspect: InspectionScope::External,
        },
        generation: status.cursor.generation,
        key: RequestKey::generate(crate::storage::Clock::now(&SystemClock))?,
        command: "start".into(),
        payload: json!({"arguments":{"worktree":true,"cwd":source}}),
        name: "worker".into(),
        spec: Some(Box::new(launch_spec)),
        launch_id: crate::units::new_launch_id()?,
        slots: 4,
        heavy_slots: 2,
        dry_run: true,
    };
    assert!(matches!(
        request(&writer, Request::Begin(Box::new(begin.clone())))?,
        Reply::Validated
    ));
    assert!(!intent.path.exists());
    assert!(snapshot(&writer)?.units.is_empty());
    let mut begin = begin;
    begin.dry_run = false;
    let Reply::Accepted { unit, .. } = request(&writer, Request::Begin(Box::new(begin.clone())))?
    else {
        return Err("accepted unit required".into());
    };
    assert_eq!(unit.host, "box-b");
    assert!(!intent.path.exists());
    request(
        &writer,
        Request::JobPhase {
            operation: unit.operation_id.clone(),
            from: "accepted".into(),
            phase: "ready".into(),
        },
    )?;
    drop(writer);
    let writer = open()?;
    let saved = snapshot(&writer)?;
    assert_eq!(saved.jobs[0].phase, "ready");
    assert_eq!(
        saved.jobs[0]
            .spec
            .worktree
            .as_ref()
            .map(|intent| &intent.base),
        Some(&intent.base)
    );
    fs::write(source.join("tracked"), b"advanced\n")?;
    git(executable, &source, &["add", "tracked"])?;
    git(
        executable,
        &source,
        &[
            "-c",
            "user.name=Fixture Author",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "Advance fixture source",
        ],
    )?;
    git(
        executable,
        &source,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    )?;
    prepare(&paths, &saved.jobs[0].spec)?;
    fs::write(intent.path.join("user-work"), b"preserve\n")?;
    drop(writer);
    let writer = open()?;
    let saved = snapshot(&writer)?;
    assert!(matches!(
        request(&writer, Request::Begin(Box::new(begin)))?,
        Reply::Accepted { replay: true, .. }
    ));
    prepare(&paths, &saved.jobs[0].spec)?;
    let runtime = crate::runtimes::stub::Stub {
        executable: std::env::current_exe()?,
    };
    Prepared::build(
        &paths,
        "worker",
        &unit.launch_id,
        &saved.jobs[0].spec,
        &runtime,
        false,
    )?;
    assert_eq!(
        git(executable, &intent.path, &["rev-parse", "HEAD"])?,
        intent.base
    );
    assert_eq!(fs::read(intent.path.join("user-work"))?, b"preserve\n");
    assert_eq!(public_unit(&unit)["owns_worktree"], true);
    sharing_checks(&root, &unit)?;
    for phase in ["stopped", "closed"] {
        request(
            &writer,
            Request::Transition {
                unit: unit.id.clone(),
                operation: unit.operation_id.clone(),
                phase: phase.into(),
                diagnostic: None,
            },
        )?;
    }
    let archived = snapshot(&writer)?;
    assert_eq!(archived.history[0].record["cwd"], json!(intent.path));
    assert_eq!(archived.history[0].record["owns_worktree"], true);
    let history_spec = archived.launches[0]
        .applied_spec
        .as_ref()
        .ok_or("history spec required")?;
    crate::units::plain::cleanup(&paths, history_spec)?;
    assert_eq!(fs::read(intent.path.join("user-work"))?, b"preserve\n");
    Prepared::build(
        &paths,
        "resumed",
        &crate::units::new_launch_id()?,
        history_spec,
        &runtime,
        true,
    )?;
    assert!(resolve(&paths, "worker", &source, Some("HEAD"), None, executable).is_err());
    assert!(
        resolve(
            &paths,
            "invalid",
            &source,
            Some("missing"),
            None,
            executable
        )
        .is_err()
    );
    assert!(
        resolve(
            &paths,
            "invalid",
            &source,
            Some("HEAD"),
            Some("../escape"),
            executable
        )
        .is_err()
    );
    let custom = resolve(
        &paths,
        "custom",
        &source,
        Some("HEAD"),
        Some("feature/custom"),
        executable,
    )?;
    assert_eq!(custom.branch, "feature/custom");
    let custom_spec = spec(&custom)?;
    prepare(&paths, &custom_spec)?;
    crate::units::plain::cleanup(&paths, &custom_spec)?;
    assert!(custom.path.join("tracked").is_file());
    let admin = PathBuf::from(git(
        executable,
        &custom.path,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )?)
    .canonicalize()?;
    fs::write(admin.join("locked"), b"initializing")?;
    assert!(prepare(&paths, &custom_spec).is_err());
    fs::remove_file(admin.join("locked"))?;
    fs::write(admin.join("index.lock"), b"pending")?;
    assert!(prepare(&paths, &custom_spec).is_err());
    fs::remove_file(admin.join("index.lock"))?;
    prepare(&paths, &custom_spec)?;
    assert!(
        resolve(
            &paths,
            "another",
            &source,
            Some("HEAD"),
            Some("feature/custom"),
            executable
        )
        .is_err()
    );
    git(executable, &custom.path, &["checkout", "--detach"])?;
    assert!(prepare(&paths, &custom_spec).is_err());
    let collision = resolve(&paths, "collision", &source, Some("HEAD"), None, executable)?;
    fs::create_dir(&collision.path)?;
    fs::write(collision.path.join("user-work"), b"untouched")?;
    assert!(prepare(&paths, &spec(&collision)?).is_err());
    assert_eq!(fs::read(collision.path.join("user-work"))?, b"untouched");
    let escape_home = root.join("escape-home");
    let escape_paths = Paths::resolve(&escape_home, fs::metadata(&root)?.uid())?;
    symlink(&source, escape_paths.worktrees())?;
    assert!(
        resolve(
            &escape_paths,
            "escape",
            &source,
            Some("HEAD"),
            None,
            executable
        )
        .is_err()
    );
    fs::set_permissions(
        paths.worktrees().join("project"),
        fs::Permissions::from_mode(0o755),
    )?;
    assert!(prepare(&paths, &custom_spec).is_err());
    Ok(())
}

fn sharing_checks(root: &Path, unit: &Unit) -> TestResult {
    let mut unit = unit.clone();
    unit.phase = "live".into();
    let cwd = PathBuf::from(&unit.spec.cwd);
    fs::create_dir(cwd.join("sub"))?;
    symlink(cwd.join("sub"), root.join("linked-sub"))?;
    let live = vec![unit.id.clone()];
    for selected in [&cwd, &cwd.join("sub"), &root.join("linked-sub")] {
        assert!(sharing_owner(selected, &[unit.clone()], &live)?.is_some());
    }
    let sibling = cwd.with_file_name("worker-other");
    fs::create_dir(&sibling)?;
    assert!(sharing_owner(&sibling, &[unit.clone()], &live)?.is_none());
    assert!(sharing_owner(&cwd, &[unit.clone()], &[])?.is_none());
    unit.phase = "stopped".into();
    assert!(sharing_owner(&cwd, &[unit.clone()], &live)?.is_none());
    unit.phase = "live".into();
    unit.closed = Some(1);
    assert!(sharing_owner(&cwd, &[unit], &live)?.is_none());
    Ok(())
}
