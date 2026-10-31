use super::{Runner, Spec};
use crate::{paths::Paths, storage};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn invalid(reason: &'static str) -> storage::Error {
    storage::Error::InvalidRequest(reason)
}

pub fn is_plain(spec: &Spec) -> bool {
    spec.runner
        .as_ref()
        .is_some_and(|runner| runner.specification["kind"] == "command")
}

pub fn resolve_command(argv: &[String], cwd: &Path, path: &OsStr) -> storage::Result<Vec<String>> {
    let command = argv
        .first()
        .filter(|command| !command.is_empty())
        .ok_or(invalid("command_required"))?;
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err(invalid("command_argument"));
    }
    let resolved = if command.contains('/') {
        let candidate = Path::new(command);
        if candidate.is_absolute() {
            candidate.to_owned()
        } else {
            cwd.join(candidate)
        }
    } else {
        std::env::split_paths(path)
            .map(|directory| {
                if directory.is_absolute() {
                    directory
                } else {
                    cwd.join(directory)
                }
            })
            .map(|directory| directory.join(command))
            .find(|candidate| executable(candidate))
            .ok_or(invalid("command_not_found"))?
    };
    if !executable(&resolved) {
        return Err(invalid("command_not_found"));
    }
    let mut argv = argv.to_owned();
    argv[0] = resolved.to_str().ok_or(invalid("command_path"))?.into();
    Ok(argv)
}

fn executable(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

pub fn git(executable: &Path, cwd: &Path, args: &[&str]) -> storage::Result<String> {
    let mut child = Command::new(executable)
        .args([
            "--no-optional-locks",
            "-c",
            "core.hooksPath=/dev/null",
            "-C",
        ])
        .arg(cwd)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut output = child.stdout.take().ok_or(invalid("git_output"))?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let count = output.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            if bytes.len() + count > 65536 {
                return Err(io::Error::other("git output exceeds limit"));
            }
            bytes.extend_from_slice(&chunk[..count]);
        }
        Ok::<_, io::Error>(bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "git operation timed out",
                ));
            }
            Err(failure) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(failure);
            }
        }
    };
    let bytes = reader.join().map_err(|_| invalid("git_output"))??;
    if !status?.success() {
        return Err(invalid("git_operation_failed"));
    }
    String::from_utf8(bytes)
        .map(|text| text.trim().to_owned())
        .map_err(|_| invalid("git_output"))
}

pub fn workspace(
    paths: &Paths,
    name: &str,
    key: &str,
    source: &Path,
    base: &str,
    git_executable: &Path,
) -> storage::Result<Value> {
    if !super::valid_name(name)
        || key.len() != 32
        || !key.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid("worktree_identity"));
    }
    let root = git(git_executable, source, &["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(root).canonicalize()?;
    let base = git(
        git_executable,
        &root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
    )?;
    if ![40, 64].contains(&base.len()) || !base.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid("worktree_base"));
    }
    let branch = format!("airship/{name}-{key}");
    let path = paths.home().join("worktrees").join(format!("{name}-{key}"));
    Ok(json!({"source":root,"path":path,"branch":branch,"base":base,"git":git_executable}))
}

pub fn prepare(paths: &Paths, spec: &Spec) -> storage::Result<()> {
    if !is_plain(spec) {
        return Ok(());
    }
    let runner = spec.runner.as_ref().ok_or(invalid("command_required"))?;
    let workspace = &runner.specification["worktree"];
    if workspace.is_null() {
        return Ok(());
    }
    paths.validate()?;
    let directory = paths.home().join("worktrees");
    match fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(failure) if failure.kind() == io::ErrorKind::AlreadyExists => {}
        Err(failure) => return Err(failure.into()),
    }
    let metadata = fs::symlink_metadata(&directory)?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != fs::metadata(paths.home())?.uid()
        || metadata.mode() & 0o077 != 0
    {
        return Err(invalid("worktree_directory"));
    }
    let field = |key: &str| workspace[key].as_str().ok_or(invalid("worktree_spec"));
    let path = Path::new(field("path")?);
    if path.parent() != Some(directory.as_path()) || spec.cwd != field("path")? {
        return Err(invalid("worktree_path"));
    }
    let source = Path::new(field("source")?);
    let executable = Path::new(field("git")?);
    if fs::symlink_metadata(path).is_ok() {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(invalid("worktree_directory"));
        }
        let branch = git(
            executable,
            path,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
        )?;
        let common = git(
            executable,
            path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let expected = git(
            executable,
            source,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        if branch != field("branch")?
            || Path::new(&common).canonicalize()? != Path::new(&expected).canonicalize()?
        {
            return Err(invalid("worktree_identity"));
        }
        return Ok(());
    }
    git(
        executable,
        source,
        &[
            "worktree",
            "add",
            "-b",
            field("branch")?,
            "--",
            field("path")?,
            field("base")?,
        ],
    )?;
    Ok(())
}

pub fn runner(argv: Vec<String>, workspace: Value) -> Runner {
    Runner {
        argv,
        directory: String::new(),
        specification: json!({"kind":"command","worktree":workspace}),
        login_shell: None,
        failure: None,
    }
}

pub fn plan(
    spec: &Spec,
    root: &Path,
    launch: &str,
) -> storage::Result<crate::runtimes::LaunchPlan> {
    let runner = spec.runner.as_ref().ok_or(invalid("command_required"))?;
    if !is_plain(spec) || runner.argv.is_empty() {
        return Err(invalid("command_required"));
    }
    let result = root.join("result.json");
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\"'\"'"));
    let script = format!(
        "{} < /dev/null\nrc=$?\nfinished=$(/bin/date +%s)\numask 077\nprintf '{{\"launch_id\":\"%s\",\"exit\":%s,\"finished\":%s}}\\n' {} \"$rc\" \"$finished\" > {}\n/bin/mv {} {}\nexit \"$rc\"\n",
        runner
            .argv
            .iter()
            .map(|arg| quote(arg))
            .collect::<Vec<_>>()
            .join(" "),
        quote(launch),
        quote(&result.with_extension("tmp").display().to_string()),
        quote(&result.with_extension("tmp").display().to_string()),
        quote(&result.display().to_string())
    );
    let mut env = spec.launch.env.clone();
    env.insert("AIRSHIP_LAUNCH".into(), launch.into());
    Ok(crate::runtimes::LaunchPlan {
        argv: vec!["/bin/sh".into(), "-c".into(), script],
        env,
        files: Default::default(),
        stdin: Some("/dev/null".into()),
        session_id: None,
        notes: Vec::new(),
        secret_env: Default::default(),
    })
}

pub fn result(paths: &Paths, unit: &super::Unit) -> storage::Result<Option<Value>> {
    let path = paths
        .home()
        .join("units")
        .join(&unit.name)
        .join(&unit.launch_id)
        .join("result.json");
    let bytes = match crate::runtimes::roster::read_native_file(&path) {
        Ok(bytes) => bytes,
        Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(failure) => return Err(failure.into()),
    };
    if bytes.len() > 4096 {
        return Err(invalid("command_result"));
    }
    let value: Value = serde_json::from_slice(&bytes)?;
    if value["launch_id"] != unit.launch_id
        || value["exit"].as_u64().is_none_or(|exit| exit > 255)
        || value["finished"].as_u64().is_none()
    {
        return Err(invalid("command_result"));
    }
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn specification(argv: Vec<String>) -> Result<Spec, serde_json::Error> {
        serde_json::from_value(json!({
            "role":"lane","runtime":"none","cwd":"/fixture/project","tier":null,"weight":null,"model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":true,
            "launch":{"unit":"command-a","cwd":"/fixture/project","unit_dir":"","mode":"command","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{"AIRSHIP_TEST_NO_SERVICES":"1"}},
            "runner":runner(argv,Value::Null)
        }))
    }

    #[test]
    fn resolve_absolute_relative_and_path_commands_without_executing()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-plain-{}",
            crate::operations::random_hex(16)?
        ));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let bin = root.join("bin");
            fs::create_dir(&bin)?;
            let executable = bin.join("synthetic");
            fs::write(&executable, b"synthetic fixture; never execute")?;
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
            let args = vec!["synthetic".into(), "a b".into(), "$(untrusted)".into()];
            let resolved = resolve_command(&args, &root, OsStr::new("bin"))?;
            assert_eq!(resolved[0], executable.display().to_string());
            assert_eq!(&resolved[1..], &args[1..]);
            assert_eq!(
                resolve_command(&["./bin/synthetic".into()], &root, OsStr::new(""))?[0],
                root.join("./bin/synthetic").display().to_string()
            );
            assert_eq!(
                resolve_command(&[executable.display().to_string()], &root, OsStr::new(""))?[0],
                executable.display().to_string()
            );
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o600))?;
            assert!(resolve_command(&args, &root, OsStr::new("bin")).is_err());
            assert!(resolve_command(&[], &root, OsStr::new("bin")).is_err());
            assert!(resolve_command(&["x\0y".into()], &root, OsStr::new("bin")).is_err());
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn command_plan_closes_stdin_quotes_argv_and_records_launch_exit()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut spec = specification(vec![
            "/fixture/bin/command".into(),
            "a'b".into(),
            "$(untrusted)".into(),
        ])?;
        let plan = plan(&spec, Path::new("/fixture/launch"), &"a".repeat(32))?;
        assert!(is_plain(&spec));
        assert_eq!(plan.stdin.as_deref(), Some("/dev/null"));
        assert!(plan.session_id.is_none());
        assert!(plan.secret_env.is_empty());
        assert!(plan.argv[2].contains("'a'\"'\"'b' '$(untrusted)' < /dev/null"));
        assert!(plan.argv[2].contains("rc=$?"));
        assert!(plan.argv[2].contains("launch_id"));
        assert!(plan.argv[2].contains("/fixture/launch/result.json"));
        assert!(plan.argv[2].ends_with("exit \"$rc\"\n"));
        assert_eq!(plan.env["AIRSHIP_TEST_NO_SERVICES"], "1");
        let public = super::super::public_unit(&super::super::Unit {
            id: "unit-a".into(),
            name: "command-a".into(),
            host: "box-a".into(),
            spec: spec.clone(),
            launch_id: "a".repeat(32),
            session_id: None,
            conversation_revision: 0,
            pane: None,
            phase: "live".into(),
            diagnostic: None,
            revision: 1,
            started: 1,
            closed: None,
            operation_id: "operation-a".into(),
        });
        assert!(public["runtime"].is_null());
        assert_eq!(public["process_kind"], "command");
        spec.runner.as_mut().ok_or("runner missing")?.specification["kind"] = json!("runner");
        assert!(!is_plain(&spec));
        Ok(())
    }
}

pub fn cleanup(paths: &Paths, spec: &Spec) -> storage::Result<()> {
    if !is_plain(spec) {
        return Ok(());
    }
    let workspace = &spec
        .runner
        .as_ref()
        .ok_or(invalid("command_required"))?
        .specification["worktree"];
    if workspace.is_null() {
        return Ok(());
    }
    let field = |key: &str| workspace[key].as_str().ok_or(invalid("worktree_spec"));
    let path = Path::new(field("path")?);
    if !path.exists() {
        return Ok(());
    }
    prepare(paths, spec)?;
    let executable = Path::new(field("git")?);
    let source = Path::new(field("source")?);
    if !git(
        executable,
        path,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored=matching",
        ],
    )?
    .is_empty()
        || git(
            executable,
            source,
            &["merge-base", "--is-ancestor", field("branch")?, "HEAD"],
        )
        .is_err()
    {
        return Ok(());
    }
    git(
        executable,
        source,
        &["worktree", "remove", "--", field("path")?],
    )?;
    git(
        executable,
        source,
        &["branch", "-d", "--", field("branch")?],
    )?;
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod contained_tests {
    use super::*;

    fn wait(child: &mut std::process::Child) -> io::Result<std::process::ExitStatus> {
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "contained command timed out",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "requires macOS containment and Git"]
    fn worktree_command_lifecycle_is_contained() -> Result<(), Box<dyn std::error::Error>> {
        if !Path::new("/usr/bin/sandbox-exec").is_file() || !Path::new("/usr/bin/git").is_file() {
            return Err("PENDING: native containment or Git unavailable".into());
        }
        let root = std::env::temp_dir().join(format!(
            "airship-plain-contained-{}",
            crate::operations::random_hex(16)?
        ));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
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
                    "units::plain::contained_tests::worktree_fixture_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env_clear()
                .env("HOME", fixture.join("user"))
                .env("AIRSHIP_HOME", fixture.join("home"))
                .env("AIRSHIP_PLAIN_FIXTURE", &fixture)
                .env("AIRSHIP_TEST_NO_SERVICES", "1")
                .env("PATH", "/usr/bin:/bin")
                .env("TMPDIR", &fixture)
                .stdin(Stdio::null())
                .spawn()?;
            if !wait(&mut child)?.success() {
                return Err("contained worktree child failed".into());
            }
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    #[ignore = "only run inside worktree_command_lifecycle_is_contained"]
    fn worktree_fixture_child() -> Result<(), Box<dyn std::error::Error>> {
        if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1") {
            return Err("fixture isolation required".into());
        }
        let root = PathBuf::from(
            std::env::var_os("AIRSHIP_PLAIN_FIXTURE").ok_or("contained fixture root required")?,
        )
        .canonicalize()?;
        let home = PathBuf::from(std::env::var_os("HOME").ok_or("fixture HOME required")?);
        if home != root.join("user")
            || std::env::var_os("AIRSHIP_HOME").ok_or("fixture AIRSHIP_HOME required")?
                != root.join("home")
        {
            return Err("fixture root mismatch".into());
        }
        let canary = root
            .parent()
            .ok_or("fixture parent missing")?
            .join("containment-canary");
        if fs::OpenOptions::new().write(true).open(canary).is_ok() {
            return Err("native containment is not active".into());
        }
        fs::create_dir(&home)?;
        let source = root.join("project");
        fs::create_dir(&source)?;
        let executable = Path::new("/usr/bin/git");
        git(executable, &source, &["init", "--initial-branch=main"])?;
        fs::write(source.join("tracked"), b"base\n")?;
        git(executable, &source, &["add", "tracked"])?;
        let commit = |directory: &Path, message: &str| {
            git(
                executable,
                directory,
                &[
                    "-c",
                    "user.name=Fixture Author",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-m",
                    message,
                ],
            )
        };
        commit(&source, "Fixture base")?;
        let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
        let workspace = workspace(
            &paths,
            "command-a",
            &"a".repeat(32),
            &source,
            "HEAD",
            executable,
        )?;
        let destination = PathBuf::from(workspace["path"].as_str().ok_or("worktree path missing")?);
        let mut spec: Spec = serde_json::from_value(json!({
            "role":"lane","runtime":"none","cwd":destination,"tier":null,"weight":null,"model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":true,
            "launch":{"unit":"command-a","cwd":destination,"unit_dir":"","mode":"command","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{"AIRSHIP_TEST_NO_SERVICES":"1"}},
            "runner":runner(vec!["/bin/sh".into(),"-c".into(),"read value && exit 90; exit 7".into()],workspace)
        }))?;
        assert!(!destination.exists());
        prepare(&paths, &spec)?;
        prepare(&paths, &spec)?;
        let launch_root = root.join("launch");
        fs::create_dir(&launch_root)?;
        let plan = plan(&spec, &launch_root, &"b".repeat(32))?;
        let mut child = Command::new(&plan.argv[0])
            .args(&plan.argv[1..])
            .env_clear()
            .envs(&plan.env)
            .current_dir(&destination)
            .stdin(Stdio::null())
            .spawn()?;
        assert_eq!(wait(&mut child)?.code(), Some(7));
        let result: Value = serde_json::from_slice(&fs::read(launch_root.join("result.json"))?)?;
        assert_eq!(result["exit"], 7);
        assert_eq!(result["launch_id"], "b".repeat(32));
        fs::write(destination.join("untracked"), b"preserve\n")?;
        cleanup(&paths, &spec)?;
        assert!(destination.exists());
        fs::remove_file(destination.join("untracked"))?;
        fs::write(destination.join("tracked"), b"unique\n")?;
        git(executable, &destination, &["add", "tracked"])?;
        commit(&destination, "Fixture unique commit")?;
        cleanup(&paths, &spec)?;
        assert!(destination.exists());
        let branch =
            spec.runner.as_ref().ok_or("runner missing")?.specification["worktree"]["branch"]
                .as_str()
                .ok_or("branch missing")?
                .to_owned();
        git(executable, &source, &["merge", "--ff-only", &branch])?;
        cleanup(&paths, &spec)?;
        assert!(!destination.exists());
        assert!(
            git(
                executable,
                &source,
                &["rev-parse", "--verify", &format!("refs/heads/{branch}")]
            )
            .is_err()
        );
        spec.cwd = source.display().to_string();
        assert!(prepare(&paths, &spec).is_err());
        Ok(())
    }
}
