#![cfg(target_os = "macos")]

use airship_engine::{
    host::{
        process::{NativeProcessInspector, ProcessInspector},
        supervisor::{Registry, Request},
        tmux::{Client, Hosting, Socket},
    },
    paths::Paths,
};
use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn wait(mut condition: impl FnMut() -> io::Result<bool>) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if condition()? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other("terminal fixture deadline"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn command(args: &[&str]) -> io::Result<Value> {
    let root = PathBuf::from(
        std::env::var_os("AIRSHIP_SUPERVISOR_FIXTURE")
            .ok_or_else(|| io::Error::other("missing fixture"))?,
    );
    let output = root.join("cli.stdout");
    let errors = root.join("cli.stderr");
    let mut child = Command::new(env!("CARGO_BIN_EXE_airship"))
        .arg("--json")
        .args(args)
        .stdin(Stdio::null())
        .stdout(fs::File::create(&output)?)
        .stderr(fs::File::create(&errors)?)
        .spawn()?;
    let waited = wait(|| Ok(child.try_wait()?.is_some()));
    if let Err(error) = waited {
        child.kill()?;
        child.wait()?;
        return Err(error);
    }
    let value: Value = serde_json::from_slice(
        fs::read(output)?
            .split(|byte| *byte == b'\n')
            .rfind(|line| !line.is_empty())
            .ok_or_else(|| io::Error::other("missing CLI reply"))?,
    )
    .map_err(|error| {
        io::Error::other(format!(
            "{args:?}: {error}: {}",
            fs::read_to_string(&errors).unwrap_or_default()
        ))
    })?;
    if value["ok"] != true {
        return Err(io::Error::other(format!("{args:?}: {value}")));
    }
    Ok(value["data"].clone())
}

struct Cleanup {
    registry: Registry,
    daemon: Child,
}

fn attached_terminal(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::{Read, Write};
    let pair = native_pty_system().openpty(PtySize::default())?;
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_airship"));
    command.args(["attach", "fixture"]);
    command.env("TERM", "xterm-256color");
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let mut child = pair.slave.spawn_command(command)?;
    drop(pair.slave);
    let output = root.join("attach.output");
    let captured = output.clone();
    let drain = std::thread::spawn(move || -> io::Result<()> {
        let mut file = fs::File::create(captured)?;
        let mut buffer = [0; 4096];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(length) => file.write_all(&buffer[..length])?,
            }
        }
        Ok(())
    });
    let result = (|| {
        wait(|| Ok(fs::read_to_string(&output).is_ok_and(|text| text.contains("hello terminal"))))?;
        pair.master.resize(PtySize {
            rows: 32,
            cols: 110,
            ..PtySize::default()
        })?;
        writer.write_all(b"@reply typed through attach\r")?;
        writer.flush()?;
        wait(|| {
            Ok(fs::read_to_string(&output).is_ok_and(|text| text.contains("typed through attach")))
        })?;
        wait(|| {
            let state: Value = serde_json::from_slice(&fs::read(
                airship_engine::config::home().join("units/fixture/stub-state.json"),
            )?)?;
            Ok(state["status"] == "idle" && state["last_message"] == "typed through attach")
        })?;
        writer.write_all(&[0x1d])?;
        writer.flush()?;
        wait(|| Ok(child.try_wait()?.is_some()))?;
        Ok::<_, Box<dyn std::error::Error>>(())
    })();
    if result.is_err() {
        child.kill()?;
    }
    child.wait()?;
    drop(writer);
    drop(pair.master);
    drain.join().map_err(|_| "attach drain failed")??;
    result?;
    let output = fs::read_to_string(output)?;
    assert!(output.contains("\x1b[?1049h"));
    assert!(output.contains("\x1b[?1049l"));
    Ok(())
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Ok(receipts) = self.registry.receipts() {
            for receipt in receipts {
                if let Ok(server) = Client::new(
                    PathBuf::from("/fixture/unused-tmux"),
                    Socket::Name("fixture".into()),
                    Default::default(),
                ) {
                    let _ = server
                        .managed(Hosting::Unregistered)
                        .confirm_stopped_tree(&receipt.child);
                }
                let _ = wait(|| {
                    Ok(self
                        .registry
                        .request(&receipt.launch, Request::Status)
                        .is_ok_and(|reply| reply.dead))
                });
                let _ = self.registry.request(&receipt.launch, Request::Close);
                let _ = wait(|| Ok(self.registry.receipt(&receipt.launch).is_err()));
                if NativeProcessInspector
                    .inspect(receipt.owner.pid)
                    .is_ok_and(|process| process.identity == receipt.owner)
                {
                    let _ = nix::sys::signal::kill(
                        nix::unistd::Pid::from_raw(receipt.owner.pid as i32),
                        nix::sys::signal::Signal::SIGTERM,
                    );
                }
            }
        }
        if self.daemon.try_wait().is_ok_and(|status| status.is_none()) {
            let _ = self.daemon.kill();
        }
        let _ = self.daemon.wait();
    }
}

fn supervisor_step_windows(
    registry: &Registry,
    receipt: &airship_engine::host::supervisor::Receipt,
) -> Result<(), Box<dyn std::error::Error>> {
    let server = Client::new(
        PathBuf::from("/fixture/unused-tmux"),
        Socket::Name("fixture".into()),
        Default::default(),
    )?
    .managed(Hosting::Unregistered)
    .with_supervisor_registry(registry.clone());
    let parent = server.own(
        &receipt.pane(),
        "fixture",
        &receipt.launch,
        receipt.child.clone(),
    )?;
    let mut children = Vec::new();
    for (id, text) in [
        ("11111111111111111111111111111111", "first step"),
        ("22222222222222222222222222222222", "second step"),
    ] {
        let window = format!("step-{id}");
        let mut recorded = None;
        server.new_step_window_recorded(
            &parent,
            &window,
            &[
                "/bin/bash".into(),
                "-c".into(),
                format!("printf '%s\\n' '{text}'; IFS= read -r line"),
            ],
            |identity| {
                recorded = Some(identity);
                Ok(())
            },
        )?;
        let rows = server.read().panes()?;
        let row = rows
            .iter()
            .find(|row| row.window == window)
            .ok_or("missing step pane")?;
        assert_eq!(row.unit, "fixture");
        assert_eq!(row.session, "fixture");
        assert_eq!(row.launch, receipt.launch);
        assert_ne!(row.id, receipt.pane());
        assert!(recorded.is_some());
        let identity = NativeProcessInspector.inspect(row.pid)?.identity;
        let owned = server.own(&row.id, "fixture", &receipt.launch, identity)?;
        wait(|| {
            Ok(server
                .read()
                .capture(&row.id, 24, false)
                .is_ok_and(|capture| capture.contains(text)))
        })?;
        let intended = std::cell::Cell::new(0);
        assert!(
            server
                .send_literal_attempt(
                    &owned,
                    "forbidden",
                    || Err(airship_engine::host::tmux::Error::GateClosed),
                    || {
                        intended.set(intended.get() + 1);
                        Ok(())
                    }
                )
                .is_err()
        );
        assert_eq!(intended.get(), 0);
        assert!(
            server
                .send_literal_attempt(
                    &owned,
                    "forbidden",
                    || Ok(()),
                    || {
                        intended.set(intended.get() + 1);
                        Err(airship_engine::host::tmux::Error::GateClosed)
                    }
                )
                .is_err()
        );
        assert_eq!(intended.get(), 1);
        assert!(
            !server
                .read()
                .capture(&row.id, 24, false)?
                .contains("forbidden")
        );
        server.send_literal_attempt(
            &owned,
            "one supervised paste",
            || Ok(()),
            || {
                intended.set(intended.get() + 1);
                Ok(())
            },
        )?;
        assert_eq!(intended.get(), 2);
        wait(|| {
            Ok(server
                .read()
                .capture(&row.id, 24, false)
                .map_err(io::Error::other)?
                .contains("one supervised paste"))
        })?;
        assert!(
            server
                .close_step_window(&row.id, "fixture", &receipt.launch, &window)
                .is_err()
        );
        assert!(
            server
                .new_step_window_recorded(&parent, &window, &["/bin/bash".into()], |_| Ok(()))
                .is_err()
        );
        children.push((owned, row.id.clone(), window));
    }
    assert_eq!(
        registry.for_unit("fixture")?.ok_or("missing parent")?.child,
        receipt.child
    );
    assert_eq!(server.read().sessions()?.len(), 1);
    for (owned, pane, window) in children {
        let intended = std::cell::Cell::new(0);
        let result = server.send_literal_attempt(
            &owned,
            "uncertain after intent",
            || Ok(()),
            || {
                intended.set(intended.get() + 1);
                server.stop(&owned)?;
                wait(|| {
                    Ok(server
                        .read()
                        .panes()
                        .map_err(io::Error::other)?
                        .iter()
                        .any(|row| row.id == pane && row.dead))
                })
                .map_err(airship_engine::host::tmux::Error::Io)?;
                Ok(())
            },
        );
        assert_eq!(intended.get(), 1);
        assert!(
            result.is_err_and(|error| error.to_string().contains("supervisor child has exited"))
        );
        assert!(
            server
                .close_step_window(&pane, "fixture", &"f".repeat(32), &window)
                .is_err()
        );
        server.close_step_window(&pane, "fixture", &receipt.launch, &window)?;
        wait(|| {
            Ok(!server
                .read()
                .panes()
                .map_err(io::Error::other)?
                .iter()
                .any(|row| row.id == pane))
        })?;
    }
    assert_eq!(
        NativeProcessInspector.inspect(receipt.child.pid)?.identity,
        receipt.child
    );
    Ok(())
}

fn scenario(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    command(&["init", "--no-scheduler", "--framework", "none"])?;
    let home = airship_engine::config::home();
    let paths = Paths::resolve(&home, nix::unistd::geteuid().as_raw())?;
    let registry = Registry::new(paths.clone())
        .with_executable(PathBuf::from(env!("CARGO_BIN_EXE_airship")))?;
    let config_path = home.join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&config_path)?)?;
    assert!(!registry.selected("fixture")?);
    let host = config["self"]
        .as_str()
        .ok_or("missing fixture host")?
        .to_owned();
    config["hosts"][&host]["min_free_pct"] = json!(0);
    config["hosts"][&host]["min_disk_gb"] = json!(0);
    config["terminal"] =
        json!({"backend":"tmux","units":{"fixture":"supervisor","runner":"supervisor"}});
    config["tmux"] = json!({"socket":root.join("unused.sock"),"watch":[]});
    fs::write(&config_path, serde_json::to_vec(&config)?)?;
    assert!(registry.selected("fixture")?);
    assert!(!registry.selected("other")?);
    let daemon = Command::new(env!("CARGO_BIN_EXE_airship"))
        .args(["service", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(root.join("service.stderr"))?)
        .spawn()?;
    let mut cleanup = Cleanup {
        registry: registry.clone(),
        daemon,
    };
    wait(|| Ok(home.join("run/service.sock").exists()))?;
    command(&[
        "start",
        "fixture",
        "--runtime",
        "stub",
        "--idle",
        "--cwd",
        root.to_str().ok_or("invalid fixture root")?,
    ])?;
    wait(|| Ok(registry.for_unit("fixture")?.is_some()))?;
    let receipt = registry
        .for_unit("fixture")?
        .ok_or("missing terminal receipt")?;
    wait(|| {
        Ok(command(&["peek", "fixture"])?
            .get("lines")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row.as_str().is_some_and(|row| row.contains("❯")))
            }))
    })?;
    let attach = command(&["attach", "fixture", "--dry-run"])?;
    assert_eq!(attach["argv"][1], "_terminal-attach");
    let first = registry.request(&receipt.launch, Request::Read { offset: None })?;
    assert!(first.reset);
    command(&["wait", "fixture", "--until", "ready", "--timeout", "5s"])?;
    command(&["send", "fixture", "--text", "@reply hello terminal"])?;
    wait(|| {
        let state: Value =
            serde_json::from_slice(&fs::read(home.join("units/fixture/stub-state.json"))?)?;
        Ok(state["status"] == "idle" && state["last_message"] == "hello terminal")
    })?;
    wait(|| {
        Ok(command(&["peek", "fixture"])?
            .to_string()
            .contains("hello terminal"))
    })?;
    let replay = registry.request(
        &receipt.launch,
        Request::Read {
            offset: Some(first.offset),
        },
    )?;
    assert!(!replay.reset);
    assert!(!replay.bytes.is_empty());
    attached_terminal(root)?;
    supervisor_step_windows(&registry, &receipt)?;
    command(&[
        "lane",
        "run",
        "runner",
        "--cwd",
        root.to_str().ok_or("invalid fixture root")?,
        "--",
        "/bin/bash",
        "-c",
        "IFS= read -r line",
    ])?;
    let runner = registry
        .for_unit("runner")?
        .ok_or("missing supervised runner")?;
    assert_eq!(
        command(&["attach", "runner", "--dry-run"])?["argv"][1],
        "_terminal-attach"
    );
    command(&["close", "runner"])?;
    wait(|| Ok(registry.receipt(&runner.launch).is_err()))?;
    registry.request(
        &receipt.launch,
        Request::Resize {
            rows: 30,
            cols: 100,
        },
    )?;
    assert!(
        registry
            .request(&receipt.launch, Request::Resize { rows: 0, cols: 100 })
            .is_err()
    );
    command(&["wait", "fixture", "--until", "ready", "--timeout", "5s"])?;
    command(&["send", "fixture", "--text", "@busy 30"])?;
    wait(|| {
        let state: Value =
            serde_json::from_slice(&fs::read(home.join("units/fixture/stub-state.json"))?)?;
        Ok(state["status"] == "busy")
    })?;
    wait(|| Ok(command(&["peek", "fixture"])?["activity"] == "working"))?;
    let interrupted = Instant::now();
    command(&["interrupt", "fixture"])?;
    assert!(interrupted.elapsed() < Duration::from_secs(5));
    wait(|| {
        let state: Value =
            serde_json::from_slice(&fs::read(home.join("units/fixture/stub-state.json"))?)?;
        Ok(state["status"] == "idle")
    })?;
    command(&["service", "stop", "--operator"])?;
    wait(|| Ok(cleanup.daemon.try_wait()?.is_some()))?;
    assert_eq!(
        NativeProcessInspector.inspect(receipt.child.pid)?.identity,
        receipt.child
    );
    config["tmux"]["socket"] = json!(root.join("changed-unused.sock"));
    config["terminal"]["units"]["fixture"] = json!("tmux");
    fs::write(&config_path, serde_json::to_vec(&config)?)?;
    cleanup.daemon = Command::new(env!("CARGO_BIN_EXE_airship"))
        .args(["service", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(root.join("service-restart.stderr"))?)
        .spawn()?;
    wait(|| Ok(command(&["peek", "fixture"]).is_ok()))?;
    assert_eq!(
        registry.for_unit("fixture")?.ok_or("lost terminal")?.child,
        receipt.child
    );
    command(&["wait", "fixture", "--until", "ready", "--timeout", "5s"])?;
    command(&["send", "fixture", "--text", "@reply after reconnect"])?;
    wait(|| {
        let state: Value =
            serde_json::from_slice(&fs::read(home.join("units/fixture/stub-state.json"))?)?;
        Ok(state["status"] == "idle" && state["last_message"] == "after reconnect")
    })?;
    wait(|| {
        Ok(command(&["peek", "fixture"])?
            .to_string()
            .contains("after reconnect"))
    })?;
    let step_id = "33333333333333333333333333333333";
    let step_window = format!("step-{step_id}");
    registry.start_step(
        "fixture",
        &receipt.launch,
        &step_window,
        &["/bin/bash".into(), "-c".into(), "IFS= read -r line".into()],
        |_| Ok(()),
    )?;
    let step_before = registry.receipt(step_id)?;
    let session_before = command(&["show", "fixture"])?;
    assert!(session_before["unit"]["session_id"].is_string());
    let rename = command(&["rename", "fixture", "renamed", "--dry-run"])?;
    assert_eq!(rename["dry_run"], true);
    assert!(registry.for_unit("fixture")?.is_some());
    assert!(registry.for_unit("renamed")?.is_none());
    command(&["rename", "fixture", "renamed"])?;
    let renamed = registry
        .for_unit("renamed")?
        .ok_or("missing renamed supervisor")?;
    assert!(registry.for_unit("fixture")?.is_none());
    assert_eq!(renamed.child, receipt.child);
    assert_eq!(renamed.owner, receipt.owner);
    assert_eq!(renamed.launch, receipt.launch);
    assert_eq!(renamed.pane(), receipt.pane());
    let step_after = registry.receipt(step_id)?;
    assert_eq!(step_after.unit, "renamed");
    assert_eq!(step_after.child, step_before.child);
    assert_eq!(step_after.owner, step_before.owner);
    assert_eq!(step_after.pane(), step_before.pane());
    let server = Client::new(
        PathBuf::from("/fixture/unused-tmux"),
        Socket::Name("fixture".into()),
        Default::default(),
    )?
    .managed(Hosting::Unregistered)
    .with_supervisor_registry(registry.clone());
    assert!(
        server
            .own(
                &step_after.pane(),
                "fixture",
                &receipt.launch,
                step_after.child.clone()
            )
            .is_err()
    );
    let owned = server.own(
        &step_after.pane(),
        "renamed",
        &receipt.launch,
        step_after.child.clone(),
    )?;
    server.stop(&owned)?;
    wait(|| Ok(registry.request(step_id, Request::Status)?.dead))?;
    server.close_step_window(&step_after.pane(), "renamed", &receipt.launch, &step_window)?;
    wait(|| Ok(registry.receipt(step_id).is_err()))?;
    assert!(
        home.join(format!("run/pty-{}.sock", receipt.launch))
            .exists()
    );
    assert_eq!(
        command(&["show", "renamed"])?["unit"]["session_id"],
        session_before["unit"]["session_id"]
    );
    assert_eq!(
        command(&["attach", "renamed", "--dry-run"])?["argv"][1],
        "_terminal-attach"
    );
    command(&["wait", "renamed", "--until", "ready", "--timeout", "5s"])?;
    command(&["send", "renamed", "--text", "@reply after rename"])?;
    wait(|| {
        Ok(command(&["peek", "renamed"])?
            .to_string()
            .contains("after rename"))
    })?;
    command(&["stop", "renamed"])?;
    wait(|| Ok(registry.request(&receipt.launch, Request::Status)?.dead))?;
    command(&["restart", "renamed"])?;
    let restarted = registry
        .for_unit("renamed")?
        .ok_or("missing restarted supervisor")?;
    assert_ne!(restarted.launch, receipt.launch);
    assert_ne!(restarted.child, receipt.child);
    assert_eq!(
        command(&["attach", "renamed", "--dry-run"])?["argv"][1],
        "_terminal-attach"
    );
    command(&["wait", "renamed", "--until", "ready", "--timeout", "5s"])?;
    command(&["stop", "renamed"])?;
    wait(|| Ok(registry.request(&restarted.launch, Request::Status)?.dead))?;
    registry.request(&restarted.launch, Request::Close)?;
    wait(|| Ok(registry.for_unit("renamed")?.is_none()))?;
    Ok(())
}

#[test]
fn supervisor_stub_terminal_contained() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(root) = std::env::var_os("AIRSHIP_SUPERVISOR_FIXTURE") {
        return scenario(Path::new(&root));
    }
    let root = PathBuf::from("/tmp").join(format!("as-pty-{}", std::process::id()));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
    fs::create_dir(root.join("home"))?;
    let binary = std::env::current_exe()?;
    let quote = |path: &Path| -> io::Result<String> {
        let value = path
            .to_str()
            .ok_or_else(|| io::Error::other("invalid fixture path"))?;
        if value.contains(['"', '\\', '\n', '\r']) {
            return Err(io::Error::other("invalid profile path"));
        }
        Ok(format!("\"{value}\""))
    };
    let profile = root.join("profile.sb");
    fs::write(
        &profile,
        format!(
            "(version 1)\n(deny default)\n(allow file-read* sysctl-read process-info* process-fork)\n(allow signal (target same-sandbox))\n(allow file-write* (subpath {}) (literal \"/dev/null\"))\n(allow network-bind network-inbound (local unix-socket (subpath {})))\n(allow network-outbound (remote unix-socket (subpath {})))\n(allow pseudo-tty)\n(allow file-read* file-write* file-ioctl (literal \"/dev/ptmx\") (literal \"/dev/tty\") (regex #\"^/dev/ttys[0-9]+$\"))\n(allow process-exec (literal {}) (literal {}) (literal \"/bin/bash\") (literal \"/usr/bin/env\") (literal \"/usr/bin/id\") (literal \"/bin/hostname\") (literal \"/usr/sbin/lsof\") (literal \"/usr/sbin/sysctl\") (literal \"/usr/bin/memory_pressure\"))\n",
            quote(&root)?,
            quote(&root)?,
            quote(&root)?,
            quote(&binary)?,
            quote(Path::new(env!("CARGO_BIN_EXE_airship")))?
        ),
    )?;
    let mut child = Command::new("/usr/bin/sandbox-exec")
        .arg("-f")
        .arg(&profile)
        .arg(&binary)
        .args([
            "--exact",
            "supervisor_stub_terminal_contained",
            "--nocapture",
        ])
        .env_clear()
        .env("HOME", root.join("home"))
        .env("AIRSHIP_HOME", root.join("airship"))
        .env("TMPDIR", &root)
        .env("PATH", "/usr/bin:/bin:/usr/sbin")
        .env("SHELL", "/bin/sh")
        .env("AIRSHIP_TEST", "1")
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .env("AIRSHIP_SUPERVISOR_FIXTURE", &root)
        .stdin(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(format!("terminal fixture failed; evidence {}", root.display()).into());
            }
            fs::remove_dir_all(&root)?;
            return Ok(());
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(format!("terminal fixture timed out; evidence {}", root.display()).into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
