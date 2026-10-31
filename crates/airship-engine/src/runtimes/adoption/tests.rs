use super::*;
use std::{fs, io};

#[test]
fn explicit_home_is_owned_and_adapter_specific() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-adopt-home-{}",
        crate::units::new_launch_id()?
    ));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let uid = root.metadata()?.uid();
    let environment = BTreeMap::from([
        ("HOME".into(), root.join("configured").display().to_string()),
        (
            "CLAUDE_CONFIG_DIR".into(),
            "/fixture/configured-claude".into(),
        ),
        ("CODEX_HOME".into(), "/fixture/configured-codex".into()),
    ]);
    for (adapter, variable, other) in [
        (ReadAdapter::Claude, "CLAUDE_CONFIG_DIR", "CODEX_HOME"),
        (ReadAdapter::Codex, "CODEX_HOME", "CLAUDE_CONFIG_DIR"),
    ] {
        let selected = adapter.adoption_environment(&environment, Some(&root), uid)?;
        assert_eq!(adapter.config_home(&selected), root);
        assert_eq!(selected[other], environment[other]);
        assert_eq!(selected["HOME"], environment["HOME"]);
        assert_ne!(selected[variable], environment[variable]);
        assert_eq!(
            adapter.adoption_environment(&environment, None, uid)?,
            environment
        );
        for path in [Path::new("relative"), &root.join("missing")] {
            assert!(
                adapter
                    .adoption_environment(&environment, Some(path), uid)
                    .is_err()
            );
        }
        assert!(
            adapter
                .adoption_environment(&environment, Some(&root), uid + 1)
                .is_err()
        );
        let file = root.join(variable);
        fs::write(&file, b"fixture")?;
        assert!(
            adapter
                .adoption_environment(&environment, Some(&file), uid)
                .is_err()
        );
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use crate::host::{
        process::ProcessIdentity,
        tmux::{Client, Socket},
    };
    use std::{
        os::unix::fs::PermissionsExt,
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    struct OwnedChild {
        child: Child,
        identity: ProcessIdentity,
    }

    impl OwnedChild {
        fn spawn(command: &mut Command) -> io::Result<Self> {
            let child = command.spawn()?;
            let identity = NativeProcessInspector.inspect(child.id())?.identity;
            Ok(Self { child, identity })
        }

        fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(status) = self.child.try_wait()? {
                    return Ok(status);
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::other("adoption fixture deadline"));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            if self.child.try_wait().ok().flatten().is_none()
                && NativeProcessInspector
                    .inspect(self.child.id())
                    .is_ok_and(|snapshot| snapshot.identity == self.identity)
            {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    #[test]
    fn private_home_adoption_keeps_exact_runtime_binding() -> Result<(), Box<dyn std::error::Error>>
    {
        if std::env::var("AIRSHIP_ADOPTION_RUNTIME_FIXTURE").as_deref() == Ok("1") {
            let _rollout = fs::File::open(
                std::env::var_os("AIRSHIP_ADOPTION_ROLLOUT_FIXTURE")
                    .ok_or_else(|| io::Error::other("missing fixture rollout"))?,
            )?;
            std::thread::sleep(Duration::from_secs(30));
            return Ok(());
        }
        if let Some(root) = std::env::var_os("AIRSHIP_ADOPTION_FIXTURE") {
            return exercise(Path::new(&root));
        }
        let root =
            std::env::temp_dir().join(format!("airship-adopt-{}", crate::units::new_launch_id()?));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let executable = std::env::current_exe()?.canonicalize()?;
        let quoted_root = serde_json::to_string(&root)?;
        let quoted_executable = serde_json::to_string(&executable)?;
        let profile = root.join("adoption.sb");
        fs::write(
            &profile,
            format!(
                "(version 1)\n(deny default)\n(allow file-read* sysctl-read process-info* process-fork)\n(allow signal (target same-sandbox))\n(allow file-write* (subpath {quoted_root}) (literal \"/dev/null\"))\n(allow process-exec (literal {quoted_executable}) (literal \"/bin/sh\") (literal \"/bin/bash\") (literal \"/usr/sbin/lsof\") (subpath {quoted_root}))\n"
            ),
        )?;
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command.arg("-f").arg(profile).arg(executable)
            .args(["--exact", "runtimes::adoption::tests::native::private_home_adoption_keeps_exact_runtime_binding", "--nocapture"])
            .env_clear()
            .env("HOME", root.join("home"))
            .env("AIRSHIP_HOME", root.join("airship"))
            .env("TMPDIR", &root)
            .env("AIRSHIP_ADOPTION_FIXTURE", &root)
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .current_dir(&root)
            .stdin(Stdio::null());
        let status = OwnedChild::spawn(&mut command)?.wait()?;
        assert!(
            status.success(),
            "contained adoption failed; evidence {}",
            root.display()
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    fn exercise(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let cwd = root.join("work");
        fs::create_dir(&cwd)?;
        let environment =
            BTreeMap::from([("HOME".into(), root.join("home").display().to_string())]);
        for (adapter, runtime) in [
            (ReadAdapter::Claude, "claude"),
            (ReadAdapter::Codex, "codex"),
        ] {
            let private = root.join(format!("private-{runtime}"));
            fs::create_dir_all(private.join("sessions"))?;
            let executable = root.join(runtime);
            fs::copy(std::env::current_exe()?, &executable)?;
            let session = "abcdef01-1234-4234-8234-123456789abc";
            let rollout = private
                .join("sessions")
                .join(format!("rollout-fixture-{session}.jsonl"));
            fs::write(
                &rollout,
                format!(
                    "{}\n",
                    json!({"type":"session_meta","payload":{"id":session,"cwd":cwd,"thread_source":"cli"}})
                ),
            )?;
            let mut command = Command::new(&executable);
            command
                .args(["--exact", "runtimes::adoption::tests::native::private_home_adoption_keeps_exact_runtime_binding"])
                .env_clear()
                .env("AIRSHIP_ADOPTION_RUNTIME_FIXTURE", "1")
                .env("AIRSHIP_ADOPTION_ROLLOUT_FIXTURE", &rollout)
                .envs(&environment)
                .env("AIRSHIP_HOME", root.join("airship"))
                .env("AIRSHIP_TEST_NO_SERVICES", "1")
                .current_dir(&cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let child = OwnedChild::spawn(&mut command)?;
            let deadline = Instant::now() + Duration::from_secs(2);
            while !adapter.owns_process(&child.identity) {
                if Instant::now() >= deadline {
                    return Err(io::Error::other("fake runtime did not start").into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let record = private
                .join("sessions")
                .join(format!("{}.json", child.identity.pid));
            fs::write(
                &record,
                serde_json::to_vec(
                    &json!({"pid":child.identity.pid,"sessionId":session,"cwd":cwd,"tmux":{"pane":"%1"}}),
                )?,
            )?;
            let tmux = root.join(format!("tmux-{runtime}"));
            fs::write(
                &tmux,
                format!(
                    "#!/bin/sh\ncase \"$3\" in\nlist-panes) printf '%s\\n' '%1|{}|{runtime}|0||fixture|fixture||||80|24' ;;\ncapture-pane) printf '%s\\n' 'fixture idle' ;;\n*) exit 1 ;;\nesac\n",
                    child.identity.pid
                ),
            )?;
            fs::set_permissions(&tmux, fs::Permissions::from_mode(0o700))?;
            let server = Client::new(
                tmux,
                Socket::Path(root.join("foreign.sock")),
                BTreeMap::from([
                    ("HOME".into(), root.join("home").into_os_string()),
                    ("AIRSHIP_HOME".into(), root.join("airship").into_os_string()),
                ]),
            )?
            .foreign();
            assert!(
                adapter
                    .discover_adoption(&server, "%1", &environment, None)?
                    .is_none()
            );
            let found = adapter
                .discover_adoption(&server, "%1", &environment, Some(&private))?
                .ok_or_else(|| {
                    io::Error::other(format!(
                        "explicit private home was not adopted for {runtime}"
                    ))
                })?;
            assert_eq!(found.session, session);
            assert_eq!(found.adoption.runtime, child.identity);
            assert_eq!(found.cwd.canonicalize()?, cwd);
            let saved: BTreeMap<String, String> =
                serde_json::from_value(serde_json::to_value(&found.environment)?)?;
            assert_eq!(adapter.config_home(&saved), private);
            if runtime == "claude" {
                fs::write(
                    record,
                    serde_json::to_vec(
                        &json!({"pid":child.identity.pid,"sessionId":session,"cwd":cwd,"tmux":{"pane":"%2"}}),
                    )?,
                )?;
            } else {
                fs::write(
                    &rollout,
                    format!(
                        "{}\n",
                        json!({"type":"session_meta","payload":{"id":session,"cwd":cwd,"thread_source":"subagent"}})
                    ),
                )?;
            }
            assert!(
                adapter
                    .discover_adoption(&server, "%1", &environment, Some(&private))?
                    .is_none()
            );
        }
        Ok(())
    }
}
