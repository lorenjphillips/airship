use airship::framework_builtin::invocation;
use airship_engine::framework::EntryPoint;
use std::path::{Path, PathBuf};

#[test]
fn native_invocations_are_executable_owned() -> Result<(), Box<dyn std::error::Error>> {
    for mode in airship_framework_default::NATIVE_MODES {
        let entry = EntryPoint {
            builtin: Some((*mode).into()),
            path: PathBuf::new(),
            directory: PathBuf::from("/fixture"),
            framework: "default@1.0.0".into(),
        };
        let invocation = invocation(
            &entry,
            Path::new("/fixture/airship"),
            None,
            std::ffi::OsStr::new(""),
        )?;
        assert_eq!(invocation.program, Path::new("/fixture/airship"));
        assert_eq!(invocation.arguments, ["--framework-builtin", mode]);
    }
    let entry = EntryPoint {
        builtin: Some("unknown".into()),
        path: PathBuf::new(),
        directory: PathBuf::from("/fixture"),
        framework: "fixture@1.0.0".into(),
    };
    assert_eq!(
        invocation(
            &entry,
            Path::new("/fixture/airship"),
            None,
            std::ffi::OsStr::new("")
        )
        .err()
        .ok_or("unknown accepted")?
        .code,
        "framework_hook_failed"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn native_reference_black_box_parity() -> Result<(), Box<dyn std::error::Error>> {
    use std::fs;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let binary = Path::new(env!("CARGO_BIN_EXE_airship")).canonicalize()?;
    let python_output = Command::new("python3.12")
        .args(["-c", "import sys; print(sys.executable)"])
        .stdin(Stdio::null())
        .output()?;
    if !python_output.status.success() {
        return Err("reference interpreter unavailable".into());
    }
    let python = PathBuf::from(String::from_utf8(python_output.stdout)?.trim()).canonicalize()?;
    let fixture = std::env::temp_dir().join(format!("airship-builtin-test-{}", std::process::id()));
    fs::create_dir(&fixture)?;
    let fixture = fixture.canonicalize()?;
    let profile = fixture.join("profile.sb");
    let quote = |path: &Path| -> Result<String, Box<dyn std::error::Error>> {
        let path = path.to_str().ok_or("invalid fixture path")?;
        if path.contains(['\n', '\r', '"', '\\']) {
            return Err("invalid profile path".into());
        }
        Ok(format!("\"{path}\""))
    };
    fs::write(
        &profile,
        format!(
            "(version 1)\n(deny default)\n(allow file-read* sysctl-read process-info* process-fork signal)\n(allow file-write* (subpath {}) (literal \"/dev/null\"))\n(allow process-exec (literal {}) (literal {}) (literal \"/bin/sh\") (literal \"/bin/bash\") (literal \"/bin/cat\") (literal \"/bin/kill\") (literal \"/usr/bin/mkfifo\") (subpath {}))\n",
            quote(&fixture)?,
            quote(&python)?,
            quote(&binary)?,
            quote(&fixture)?
        ),
    )?;
    let output = fs::File::create(fixture.join("stdout"))?;
    let errors = fs::File::create(fixture.join("stderr"))?;
    let mut child = Command::new("/usr/bin/sandbox-exec")
        .arg("-f")
        .arg(&profile)
        .arg(&python)
        .arg("-c")
        .arg(include_str!("builtin_reference.py"))
        .arg(&root)
        .arg(&binary)
        .env_clear()
        .env("TMPDIR", &fixture)
        .env("HOME", &fixture)
        .env("AIRSHIP_HOME", fixture.join(".airship"))
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(errors)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(
                format!("contained parity deadline; evidence {}", fixture.display()).into(),
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let errors = fs::read_to_string(fixture.join("stderr"))?;
    let output = fs::read_to_string(fixture.join("stdout"))?;
    if !status.success() {
        return Err(format!(
            "contained parity failed: {errors}\n{output}\nevidence {}",
            fixture.display()
        )
        .into());
    }
    let receipt: serde_json::Value = serde_json::from_str(&output)?;
    assert!(receipt["cases"].as_u64().is_some_and(|n| n >= 100));
    assert_eq!(receipt["recovery_cases"], 12);
    assert_eq!(receipt["uncertain_delivery_cases"], 2);
    assert!(receipt["intended_differences"].get("PR_FAIL").is_none());
    eprintln!("{output}");
    fs::remove_dir_all(fixture)?;
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn native_failure_boundaries_contained() -> Result<(), Box<dyn std::error::Error>> {
    use std::fs;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    if let Some(root) = std::env::var_os("AIRSHIP_BUILTIN_BOUNDARY_FIXTURE") {
        return boundary_cases(Path::new(&root));
    }
    let root =
        std::env::temp_dir().join(format!("airship-builtin-boundary-{}", std::process::id()));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let binary = std::env::current_exe()?.canonicalize()?;
    let quote = |path: &Path| -> Result<String, Box<dyn std::error::Error>> {
        let path = path.to_str().ok_or("invalid path")?;
        if path.contains(['\n', '\r', '"', '\\']) {
            return Err("invalid profile path".into());
        }
        Ok(format!("\"{path}\""))
    };
    let profile = root.join("profile.sb");
    fs::write(
        &profile,
        format!(
            "(version 1)\n(deny default)\n(allow file-read* sysctl-read process-info* process-fork signal)\n(allow file-write* (subpath {}) (literal \"/dev/null\"))\n(allow process-exec (literal {}) (literal \"/bin/sh\") (literal \"/bin/bash\") (literal \"/bin/sleep\") (literal \"/bin/kill\") (literal \"/usr/bin/mkfifo\") (subpath {}))\n",
            quote(&root)?,
            quote(&binary)?,
            quote(&root)?
        ),
    )?;
    let mut child = Command::new("/usr/bin/sandbox-exec")
        .arg("-f")
        .arg(profile)
        .arg(binary)
        .args([
            "--exact",
            "native_failure_boundaries_contained",
            "--nocapture",
        ])
        .env_clear()
        .env("HOME", &root)
        .env("AIRSHIP_HOME", root.join(".airship"))
        .env("TMPDIR", &root)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .env("AIRSHIP_BUILTIN_BOUNDARY_FIXTURE", &root)
        .stdin(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(
                    format!("native boundary tests failed; evidence {}", root.display()).into(),
                );
            }
            break;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(format!("native boundary deadline; evidence {}", root.display()).into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn boundary_cases(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use airship::framework_builtin::dispatch;
    use airship_engine::framework::hooks::Context;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    let mut environment = BTreeMap::new();
    for key in ["HOME", "TMPDIR"] {
        environment.insert(key.into(), root.as_os_str().into());
    }
    for key in ["AIRSHIP_UNIT", "TMUX", "TMUX_PANE"] {
        environment.insert(key.into(), "forged".into());
    }
    let context = Context {
        home: root.join(".airship"),
        airship_bin: root.join("airship"),
        host: "fixture-host".into(),
        path: root.as_os_str().into(),
        python: None,
        environment,
    };
    let entry = EntryPoint {
        builtin: Some("default.roles".into()),
        path: PathBuf::new(),
        directory: root.to_owned(),
        framework: "default@1.0.0".into(),
    };
    let request = json!({"api":1,"hook":"role.resolve","settings":{},"input":{"role":"build","ref":"3","caller":{"cwd":root}},"state":{}});
    let gh = root.join("gh");
    fs::write(
        &gh,
        "#!/bin/sh\n[ \"${AIRSHIP_TEST_NO_SERVICES:-}\" = 1 ] || exit 3\n[ -z \"${AIRSHIP_UNIT:-}${TMUX:-}${TMUX_PANE:-}\" ] || exit 4\nprintf '{\"title\":\"Synthetic\",\"body\":\"\",\"labels\":[]}'\n",
    )?;
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700))?;
    let reply = dispatch(
        &entry,
        "role.resolve",
        &request,
        &context,
        Duration::from_secs(2),
    )
    .map_err(|e| e.failure)?;
    assert_eq!(reply.response["result"]["vars"]["title"], "Synthetic");
    let mut huge = request.clone();
    huge["input"]["ref"] = json!("x".repeat(1024 * 1024));
    assert!(
        dispatch(
            &entry,
            "role.resolve",
            &huge,
            &context,
            Duration::from_secs(2)
        )
        .is_err()
    );
    let tick = EntryPoint {
        builtin: Some("default.ticks".into()),
        ..entry.clone()
    };
    let state = json!({"api":1,"hook":"tick.check","id":"lane-done","input":{},"state":{"retained":"x".repeat(65536)}});
    assert!(
        dispatch(
            &tick,
            "tick.check",
            &state,
            &context,
            Duration::from_secs(2)
        )
        .is_err()
    );
    for body in [
        "exit 2\n",
        "printf garbage\n",
        "printf '[]'\n",
        "i=0; while [ \"$i\" -lt 120000 ]; do printf 'xxxxxxxxxx'; i=$((i+1)); done\n",
        "/bin/sleep 30 &\nprintf '%s' \"$!\" > child.pid\nwait\n",
    ] {
        fs::write(&gh, format!("#!/bin/sh\n{body}"))?;
        let started = Instant::now();
        let failure = dispatch(
            &entry,
            "role.resolve",
            &request,
            &context,
            Duration::from_millis(100),
        )
        .err()
        .ok_or("failed helper accepted")?;
        assert_eq!(failure.failure.code, "framework_hook_failed");
        assert!(started.elapsed() < Duration::from_secs(2));
    }
    for ending in [
        "printf '{\"title\":\"Synthetic\",\"body\":\"\",\"labels\":[]}'",
        "exit 2",
        "printf garbage",
    ] {
        fs::write(
            &gh,
            format!("#!/bin/sh\n/bin/sleep 30 &\nprintf '%s' \"$!\" > child.pid\n{ending}\n"),
        )?;
        let reply = dispatch(
            &entry,
            "role.resolve",
            &request,
            &context,
            Duration::from_secs(2),
        );
        assert_eq!(reply.is_ok(), ending.starts_with("printf '{"));
        let pid = fs::read_to_string(root.join("child.pid"))?;
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let alive = std::process::Command::new("/bin/kill")
                .args(["-0", pid.trim()])
                .stdin(std::process::Stdio::null())
                .output()?
                .status
                .success();
            if !alive {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "owned descendant survived helper exit"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fs::write(&gh, "#!/bin/sh\n/bin/sleep 30\n")?;
    for (mode, hook, input) in [
        (
            "default.move",
            "move.preflight",
            json!({"side":"src","spec":{"cwd":root}}),
        ),
        (
            "default.status",
            "status.collect",
            json!({"units":[{"name":"lane","repo":{"remote":"fixture/repo"},"cwd":root}]}),
        ),
    ] {
        let target = EntryPoint {
            builtin: Some(mode.into()),
            ..entry.clone()
        };
        let request = json!({"api":1,"hook":hook,"settings":{},"input":input,"now":0});
        assert!(
            dispatch(
                &target,
                hook,
                &request,
                &context,
                Duration::from_millis(100)
            )
            .is_err()
        );
    }
    if root.join("child.pid").exists() {
        let pid: u32 = fs::read_to_string(root.join("child.pid"))?.parse()?;
        let gone = std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .output()?;
        assert!(!gone.status.success(), "owned descendant remains live");
        assert!(String::from_utf8_lossy(&gone.stderr).contains("No such process"));
    }
    for state in [json!(42), json!({"owner":42})] {
        let request = json!({"api":1,"hook":"tick.check","id":"lane-done","state":state,"input":{"units":[{"name":"owner","role":"orchestrator"}]}});
        assert!(
            dispatch(
                &tick,
                "tick.check",
                &request,
                &context,
                Duration::from_secs(2)
            )
            .is_err()
        );
    }
    fs::create_dir(root.join("prompts"))?;
    fs::write(
        root.join("prompts/tick-idle.md"),
        " Customized framework nudge.\n",
    )?;
    let custom = json!({"api":1,"hook":"tick.check","id":"idle","now":100000,"settings":{},"input":{"units":[{"name":"owner","role":"orchestrator","activity":"idle","since":0}]}});
    let reply = dispatch(
        &tick,
        "tick.check",
        &custom,
        &context,
        Duration::from_secs(2),
    )
    .map_err(|e| e.failure)?;
    assert_eq!(
        reply.response["result"]["actions"][0]["text"],
        "Customized framework nudge."
    );
    let template = root.join("prompts/tick-idle.md");
    fs::write(&template, vec![b'x'; 1024 * 1024 + 1])?;
    let oversized = dispatch(
        &tick,
        "tick.check",
        &custom,
        &context,
        Duration::from_millis(100),
    )
    .err()
    .ok_or("oversized template accepted")?;
    assert!(oversized.failure.message.contains("template exceeds"));
    fs::remove_file(&template)?;
    assert!(
        std::process::Command::new("/usr/bin/mkfifo")
            .arg(&template)
            .stdin(std::process::Stdio::null())
            .status()?
            .success()
    );
    let started = Instant::now();
    let fifo = dispatch(
        &tick,
        "tick.check",
        &custom,
        &context,
        Duration::from_millis(100),
    )
    .err()
    .ok_or("FIFO template accepted")?;
    assert!(fifo.failure.message.contains("regular file"));
    assert!(started.elapsed() < Duration::from_secs(1));
    fs::remove_file(&template)?;
    let deadline = dispatch(&tick, "tick.check", &custom, &context, Duration::ZERO)
        .err()
        .ok_or("expired hook accepted")?;
    assert_eq!(deadline.failure.code, "framework_hook_failed");
    assert!(deadline.failure.message.contains("timed out"));
    let empty = json!({"api":1,"hook":"status.collect","now":0,"settings":{},"input":{"units":[]}});
    let status = EntryPoint {
        builtin: Some("default.status".into()),
        ..entry
    };
    let reply = dispatch(
        &status,
        "status.collect",
        &empty,
        &context,
        Duration::from_secs(2),
    )
    .map_err(|e| e.failure)?;
    assert_eq!(
        reply.response["result"]["host"]["chips"],
        Value::Array(vec![])
    );
    Ok(())
}
