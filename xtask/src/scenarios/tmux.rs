#[path = "tmux_close.rs"]
mod close;
#[cfg(target_os = "macos")]
use crate::safety::{Fixture, OwnedChild};
#[cfg(target_os = "linux")]
#[path = "tmux_linux.rs"]
mod tmux_linux;
use airship_engine::host::{
    process::{NativeProcessInspector, ProcessInspector},
    tmux::{
        Client, Error, HostedBy, Hosting, HostingManager, ManagedServer, RegisteredOwner, Socket,
    },
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
#[cfg(target_os = "linux")]
use tmux_linux::{Fixture, OwnedChild};

fn require(value: bool, message: &str) -> io::Result<()> {
    if value {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}
fn error(value: impl std::fmt::Display) -> io::Error {
    io::Error::other(value.to_string())
}
fn binary() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?
        .parent()
        .ok_or_else(|| error("missing executable parent"))?
        .join("airship-fake-runtime"))
}
pub fn run_suite() -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
    #[cfg(target_os = "linux")]
    let tmux = PathBuf::from("/opt/offline/usr/bin/tmux");
    require(tmux.is_file(), "PENDING: tmux unavailable")?;
    let fake = binary()?;
    require(
        fake.is_file(),
        "build airship-fake-runtime before test-tmux",
    )?;
    let mut fixture = Fixture::new(&[
        tmux.clone(),
        fake.clone(),
        PathBuf::from("/bin/sh"),
        PathBuf::from("/bin/bash"),
        PathBuf::from("/bin/stty"),
        PathBuf::from("/bin/sleep"),
    ])?;
    let exe = std::env::current_exe()?;
    let wrapper = fixture.root().join("tmux-helper");
    #[cfg(target_os = "macos")]
    let tool_environment = "";
    #[cfg(target_os = "linux")]
    let tool_environment =
        "export LD_LIBRARY_PATH=/opt/offline/usr/lib/aarch64-linux-gnu\nexport SHELL=/bin/sh\n";
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n{tool_environment}printf '%s\\n' \"$@\" >> {}\nexec {} \"$@\"\n",
            quote(&fixture.root().join("helper.argv")),
            quote(&tmux)
        ),
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
    fixture.allow_fixture_executable(&wrapper)?;
    for name in ["single executable", "single ; : > sentinel"] {
        let path = fixture.root().join(name);
        fs::write(
            &path,
            format!(
                "#!/bin/sh\n[ \"$#\" -eq 0 ] || exit 92\nexec {} tmux-scenario --composer {}\n",
                quote(&exe),
                quote(fixture.root())
            ),
        )?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        fixture.allow_fixture_executable(&path)?;
    }
    #[cfg(target_os = "macos")]
    {
        let probe = fixture.run_measured(
            exe.as_os_str(),
            &["tmux-scenario".into(), "--profile-probe".into()],
            Duration::from_secs(10),
        )?;
        require(probe.status.success(), "fixture profile probe failed")?;
        let environment: BTreeMap<String, String> = serde_json::from_slice(&probe.stdout)?;
        let profiles = fs::read_dir(fixture.root())?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<io::Result<Vec<_>>>()?;
        let profiles: Vec<_> = profiles
            .into_iter()
            .filter(|path| path.extension().is_some_and(|extension| extension == "sb"))
            .collect();
        require(profiles.len() == 1, "ambiguous fixture containment profile")?;
        let mut profile = fs::read_to_string(&profiles[0])?;
        profile.push_str(
            "(allow file-write* (literal \"/dev/null\"))\n(allow signal (target same-sandbox))\n",
        );
        let profile_path = fixture.root().join("tmux-sandbox.sb");
        fs::write(&profile_path, profile)?;
        let stdout = fixture.root().join("tmux.stdout");
        let stderr = fixture.root().join("tmux.stderr");
        let mut command = std::process::Command::new("/usr/bin/sandbox-exec");
        command
            .arg("-f")
            .arg(profile_path)
            .arg(exe)
            .arg("tmux-scenario")
            .arg(wrapper)
            .arg(fake)
            .env_clear()
            .envs(environment)
            .current_dir(fixture.root())
            .stdin(std::process::Stdio::null())
            .stdout(fs::File::create(&stdout)?)
            .stderr(fs::File::create(&stderr)?);
        let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(90))?;
        if !status.success() {
            return Err(error(format!(
                "contained tmux scenario failed: {}; {}; evidence {}",
                fs::read_to_string(stdout)?,
                fs::read_to_string(stderr)?,
                fixture.root().display()
            )));
        }
    }
    #[cfg(target_os = "linux")]
    fixture.run(
        &exe,
        &[
            "tmux-scenario".into(),
            wrapper.into_os_string(),
            fake.into_os_string(),
        ],
        Duration::from_secs(90),
        "tmux-passed",
    )?;
    require(
        fixture.root().join("tmux-passed").is_file(),
        "tmux receipt missing",
    )?;
    fixture.cleanup()?;
    #[cfg(target_os = "linux")]
    tmux_linux::runtime_tests()?;
    println!("tmux {} acceptance passed", std::env::consts::OS);
    Ok(())
}
fn wait<T>(mut check: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        require(Instant::now() < until, "tmux observation timeout")?;
        thread::sleep(Duration::from_millis(20));
    }
}
pub fn scenario(args: &[String]) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    tmux_linux::verify()?;
    if args == ["--profile-probe"] {
        println!(
            "{}",
            serde_json::to_string(&std::env::vars().collect::<BTreeMap<_, _>>())?
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--exiting-tree") {
        let root = PathBuf::from(
            args.get(1)
                .ok_or_else(|| error("missing exiting tree root"))?,
        );
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("0.05")
            .stdin(std::process::Stdio::null())
            .spawn()?;
        fs::write(root.join("zombie-child"), child.id().to_string())?;
        wait(|| Ok(root.join("exit-zombie-root").exists().then_some(())))?;
        child.wait()?;
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--tree") {
        let root = PathBuf::from(args.get(2).ok_or_else(|| error("missing tree root"))?);
        let mut child = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "trap '' TERM; exec \"$@\"",
                "tree-child",
                &args[1],
                "--scenario",
            ])
            .arg(root.join("active.json"))
            .spawn()?;
        fs::write(root.join("tree-child"), child.id().to_string())?;
        let _ = child.wait()?;
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--composer") {
        return composer(PathBuf::from(
            args.get(1).ok_or_else(|| error("missing composer root"))?,
        ));
    }
    if args.first().map(String::as_str) == Some("--fallback") {
        let socket = PathBuf::from(
            args.get(2)
                .ok_or_else(|| error("missing fallback socket"))?,
        );
        let server = Client::new(
            PathBuf::from(&args[1]),
            Socket::Path(socket),
            fixture_environment(),
        )
        .map_err(error)?
        .managed(Hosting::Unregistered);
        let was_running = server.read().running().map_err(error)?;
        server.ensure().map_err(error)?;
        require(
            was_running || server.hosted_by().map_err(error)? == Some(HostedBy::Cli),
            "fallback ownership not recorded",
        )?;
        return Ok(());
    }
    require(args.len() == 2, "invalid tmux scenario args")?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| error("missing HOME"))?)
        .canonicalize()?;
    let root = home.parent().ok_or_else(|| error("missing fixture root"))?;
    require(
        root.file_name()
            .is_some_and(|v| v.to_string_lossy().starts_with("as-safe-")),
        "invalid fixture root",
    )?;
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "missing service guard",
    )?;
    let socket = PathBuf::from(
        std::env::var_os("AIRSHIP_TMUX_SOCKET").ok_or_else(|| error("missing explicit socket"))?,
    );
    require(
        socket == root.join("run/tmux.sock") && !socket.exists(),
        "socket outside disposable fixture",
    )?;
    require(std::env::var_os("TMUX").is_none(), "inherited caller TMUX")?;
    let keys = [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "TMPDIR",
        "TMUX_TMPDIR",
        "AIRSHIP_HOME",
        "AIRSHIP_TEST_NO_SERVICES",
    ];
    let environment: BTreeMap<OsString, OsString> = keys
        .iter()
        .filter_map(|key| std::env::var_os(key).map(|value| ((*key).into(), value)))
        .collect();
    let config = root.join("tmux.conf");
    fs::write(
        &config,
        "set -g default-shell /bin/sh\nset -g exit-empty off\n",
    )?;
    let mut server_command = std::process::Command::new(&args[0]);
    server_command
        .args([
            "-S",
            socket.to_str().ok_or_else(|| error("non UTF-8 socket"))?,
            "-D",
            "-f",
            config.to_str().ok_or_else(|| error("non UTF-8 config"))?,
        ])
        .env_clear()
        .envs(&environment)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    let _server = OwnedChild::spawn(&mut server_command)?;
    wait(|| Ok(socket.exists().then_some(())))?;
    hosting_checks(&args[0], &socket, &environment)?;
    require(
        !fs::read_to_string(root.join("helper.argv"))?.contains("start-server"),
        "registered hosting used direct fallback",
    )?;
    let managed = Client::new(PathBuf::from(&args[0]), Socket::Path(socket), environment)
        .map_err(error)?
        .managed(Hosting::Unregistered);
    exited_tree_checks(&managed, root)?;
    close::run(&managed, root)?;
    let scenario = json!({"fixture_root":root,"runtime":"claude","session_id":"session-fixture","receipt":"receipt.json","transcript":"sessions/session.jsonl","clock":["2026-01-01T00:00:00.000Z","2026-01-01T00:00:01.000Z"],"deadline_ms":10000,"steps":[{"action":"screen","screen":{"kind":"ready"}},{"action":"input"},{"action":"assistant","text":"received"},{"action":"exit","code":0,"delay_ms":100}]});
    let path = root.join("scenario.json");
    fs::write(&path, serde_json::to_vec(&scenario)?)?;
    let argv = vec![
        args[1].clone(),
        "--scenario".into(),
        path.display().to_string(),
    ];
    managed
        .new_session("fixture", "launch-fixture", &argv)
        .map_err(error)?;
    require(
        managed.launch_receipt("fixture").map_err(error)? == "launch-fixture",
        "launch receipt mismatch",
    )?;
    let duplicate = managed.new_session("fixture", "launch-fixture", &argv);
    if !matches!(duplicate, Err(Error::DuplicateSession)) {
        let panes = managed.read().panes();
        let capture = panes
            .as_ref()
            .ok()
            .and_then(|rows| rows.first())
            .map(|p| managed.read().capture(&p.id, 40, false));
        return Err(error(format!(
            "duplicate session not refused: {duplicate:?}; panes {panes:?}; capture {capture:?}"
        )));
    }
    let pane = managed
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .next()
        .ok_or_else(|| error("no pane"))?;
    let owned = managed
        .own(
            &pane.id,
            "fixture",
            "launch-fixture",
            NativeProcessInspector.inspect(pane.pid)?.identity,
        )
        .map_err(error)?;
    wait(|| {
        Ok(managed
            .read()
            .capture(&pane.id, 40, false)
            .map_err(error)?
            .contains("synthetic session")
            .then_some(()))
    })?;
    require(
        matches!(
            managed.send_literal(&owned, "forbidden", || Err(Error::GateClosed)),
            Err(Error::GateClosed)
        ),
        "closed gate sent text",
    )?;
    let text = "  exact λ ; $ literal\tfinal;";
    managed
        .send_literal(&owned, text, || Ok(()))
        .map_err(error)?;
    managed
        .send_key(&owned, "Enter", || Ok(()))
        .map_err(error)?;
    wait(|| {
        Ok(managed
            .read()
            .panes()
            .map_err(error)?
            .iter()
            .any(|p| p.id == pane.id && p.dead)
            .then_some(()))
    })?;
    let rows: Vec<Value> = fs::read_to_string(home.join("sessions/session.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    require(
        rows.len() == 2 && rows[0]["message"]["content"][0]["text"] == text,
        "literal input was changed or duplicated",
    )?;
    let receipt: Value = serde_json::from_slice(&fs::read(root.join("receipt.json"))?)?;
    require(
        receipt["env"]["AIRSHIP_LAUNCH"] == "launch-fixture"
            && receipt["env"]["AIRSHIP_TEST_NO_SERVICES"] == "1"
            && receipt["env"]["HOME"] == home.display().to_string(),
        "pane birth environment mismatch",
    )?;
    require(
        managed.kill(&owned).is_err(),
        "dead identity authorized kill",
    )?;
    let mut active = scenario.clone();
    active["receipt"] = json!("active-receipt.json");
    active["transcript"] = json!("sessions/active.jsonl");
    active["steps"] = json!([{"action":"screen","screen":{"kind":"ready"}}, {"action":"hang"}]);
    let active_path = root.join("active.json");
    fs::write(&active_path, serde_json::to_vec(&active)?)?;
    let active_argv = vec![
        args[1].clone(),
        "--scenario".into(),
        active_path.display().to_string(),
    ];
    let mut client_recorded = false;
    managed
        .new_session_recorded("active", "launch-active", &active_argv, |identity| {
            client_recorded = identity.pid > 0 && !identity.boot_id.is_empty();
            Ok(())
        })
        .map_err(error)?;
    require(client_recorded, "launch client identity was not recorded")?;
    let active_pane = managed
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|p| p.session == "active")
        .ok_or_else(|| error("active pane missing"))?;
    let active_owned = managed
        .own(
            &active_pane.id,
            "active",
            "launch-active",
            NativeProcessInspector.inspect(active_pane.pid)?.identity,
        )
        .map_err(error)?;
    let mut wrong_identity = NativeProcessInspector.inspect(active_pane.pid)?.identity;
    wrong_identity.boot_id.push('x');
    require(
        managed
            .own(&active_pane.id, "active", "launch-active", wrong_identity)
            .is_err(),
        "changed identity accepted",
    )?;
    require(
        managed
            .own(
                &active_pane.id,
                "active",
                "wrong-launch",
                NativeProcessInspector.inspect(active_pane.pid)?.identity,
            )
            .is_err(),
        "mismatched launch accepted",
    )?;
    managed
        .respawn(&active_owned, &active_argv)
        .map_err(error)?;
    require(
        managed.kill(&active_owned).is_err(),
        "stale process identity killed a respawn",
    )?;
    let replacement = managed
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|p| p.id == active_pane.id)
        .ok_or_else(|| error("respawned pane missing"))?;
    let replacement_owned = managed
        .own(
            &replacement.id,
            "active",
            "launch-active",
            NativeProcessInspector.inspect(replacement.pid)?.identity,
        )
        .map_err(error)?;
    let native_session = managed
        .read()
        .sessions()
        .map_err(error)?
        .into_iter()
        .find(|session| session.name == "active")
        .ok_or_else(|| error("active session missing"))?
        .id;
    require(
        managed
            .respawn_stopped(
                &replacement.id,
                "active",
                "launch-active",
                "launch-next",
                &active_argv,
                |_| Ok(()),
            )
            .is_err(),
        "live pane accepted stopped respawn",
    )?;
    let outside = NativeProcessInspector.inspect(std::process::id())?.identity;
    managed.stop(&replacement_owned).map_err(error)?;
    require(
        NativeProcessInspector.inspect(std::process::id())?.identity == outside,
        "stop affected unrelated process",
    )?;
    require(
        NativeProcessInspector.inspect(replacement.pid).is_err(),
        "stopped process survived",
    )?;
    let dead = managed
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.id == replacement.id)
        .ok_or_else(|| error("stop deleted pane"))?;
    require(dead.dead, "stop left live pane")?;
    for (pane, receipt) in [
        ("%999999", "launch-active"),
        (replacement.id.as_str(), "wrong-launch"),
    ] {
        require(
            managed
                .respawn_stopped(pane, "active", receipt, "launch-next", &active_argv, |_| {
                    Ok(())
                })
                .is_err(),
            "ambiguous stopped respawn accepted",
        )?;
    }
    managed
        .respawn_stopped(
            &replacement.id,
            "active",
            "launch-active",
            "launch-next",
            &active_argv,
            |_| Ok(()),
        )
        .map_err(error)?;
    require(
        managed.launch_receipt("active").map_err(error)? == "launch-next",
        "replacement receipt missing",
    )?;
    require(
        managed
            .read()
            .sessions()
            .map_err(error)?
            .iter()
            .any(|session| session.name == "active" && session.id == native_session),
        "respawn replaced native tmux session",
    )?;
    let next = managed
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.id == replacement.id)
        .ok_or_else(|| error("replacement missing"))?;
    let next_owned = managed
        .own(
            &next.id,
            "active",
            "launch-next",
            NativeProcessInspector.inspect(next.pid)?.identity,
        )
        .map_err(error)?;
    managed.stop(&next_owned).map_err(error)?;
    managed
        .close_stopped(&next.id, "active", "launch-next")
        .map_err(error)?;
    active["steps"] = json!([{"action":"ignore_sigterm","ms":10000},{"action":"screen","screen":{"kind":"ready"}},{"action":"hang"}]);
    fs::write(&active_path, serde_json::to_vec(&active)?)?;
    let tree_argv = vec![
        "/bin/sh".into(),
        "-c".into(),
        "trap '' TERM; exec \"$@\"".into(),
        "tree-root".into(),
        std::env::current_exe()?.display().to_string(),
        "tmux-scenario".into(),
        "--tree".into(),
        args[1].clone(),
        root.display().to_string(),
    ];
    managed
        .new_session("tree", "launch-regression", &tree_argv)
        .map_err(error)?;
    wait(|| Ok(root.join("tree-child").exists().then_some(())))?;
    let child_pid: u32 = fs::read_to_string(root.join("tree-child"))?
        .parse()
        .map_err(error)?;
    let child_identity = NativeProcessInspector.inspect(child_pid)?.identity;
    let tree_handle = self::owned(&managed, "tree")?;
    let tree_pane = managed
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.session == "tree")
        .ok_or_else(|| error("missing tree pane"))?;
    wait(|| {
        Ok(managed
            .read()
            .capture(&tree_pane.id, 40, false)
            .map_err(error)?
            .contains("synthetic session")
            .then_some(()))
    })?;

    managed.stop(&tree_handle).map_err(error)?;
    require(
        NativeProcessInspector
            .inspect(child_pid)
            .map_or(true, |record| record.identity != child_identity),
        "TERM-resistant descendant survived stop",
    )?;
    managed
        .close_stopped(
            &managed
                .read()
                .panes()
                .map_err(error)?
                .into_iter()
                .find(|pane| pane.session == "tree")
                .ok_or_else(|| error("tree pane deleted"))?
                .id,
            "tree",
            "launch-regression",
        )
        .map_err(error)?;
    stop_birth_checks(&managed, root)?;
    regression_checks(&managed, root)?;
    println!(
        "Existing tmux checks, registered hosting, bracketed stdin paste, exec argv and post-gate identity regressions passed"
    );
    fallback_checks(&args[0], root)?;
    println!("Detached fallback retains native identity across fixture service restart");
    fs::write(root.join("tmux-passed"), "passed")?;
    Ok(())
}

fn exited_tree_checks(server: &ManagedServer, root: &std::path::Path) -> io::Result<()> {
    server
        .new_session(
            "zombie-tree",
            "launch-zombie-tree",
            &[
                std::env::current_exe()?.display().to_string(),
                "tmux-scenario".into(),
                "--exiting-tree".into(),
                root.display().to_string(),
            ],
        )
        .map_err(error)?;
    wait(|| Ok(root.join("zombie-child").exists().then_some(())))?;
    let zombie = owned_launch(server, "zombie-tree", "launch-zombie-tree")?;
    let child: u32 = fs::read_to_string(root.join("zombie-child"))?
        .parse()
        .map_err(error)?;
    wait(|| Ok(NativeProcessInspector.inspect(child).is_err().then_some(())))?;
    server
        .stop(&zombie)
        .map_err(|cause| error(format!("zombie tree stop: {cause}")))?;
    let pane = server
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.session == "zombie-tree")
        .ok_or_else(|| error("zombie pane missing"))?;
    server
        .close_stopped(&pane.id, "zombie-tree", "launch-zombie-tree")
        .map_err(error)?;
    for index in 0..3 {
        let name = format!("exited-{index}");
        let launch = format!("launch-exited-{index}");
        let ready = root.join(format!("{name}-ready"));
        let exit = root.join(format!("{name}-exit"));
        let script = format!(
            "/bin/sleep 0.05 & child=$!; printf ready > {}; wait \"$child\"; while [ ! -f {} ]; do /bin/sleep 0.01; done",
            quote(&ready),
            quote(&exit)
        );
        server
            .new_session(&name, &launch, &["/bin/bash".into(), "-c".into(), script])
            .map_err(error)?;
        wait(|| Ok(ready.exists().then_some(())))?;
        let owned = owned_launch(server, &name, &launch)?;
        if index == 0 {
            fs::write(&exit, "exit")?;
            wait(|| {
                Ok(server
                    .read()
                    .panes()
                    .map_err(error)?
                    .iter()
                    .any(|pane| pane.session == name && pane.dead)
                    .then_some(()))
            })?;
        }
        let mut saved = Vec::new();
        server
            .stop_recorded(&owned, &[], |members| {
                saved = members.to_vec();
                if index == 1 {
                    fs::write(&exit, "exit")?;
                    wait(|| {
                        Ok(server
                            .read()
                            .panes()
                            .map_err(error)?
                            .iter()
                            .any(|pane| pane.session == name && pane.dead)
                            .then_some(()))
                    })?;
                }
                Ok(())
            })
            .map_err(error)?;
        server
            .stop_recorded(&owned, &saved, |_| Ok(()))
            .map_err(error)?;
        let pane = server
            .read()
            .panes()
            .map_err(error)?
            .into_iter()
            .find(|pane| pane.session == name)
            .ok_or_else(|| error("exited pane missing"))?;
        server
            .close_stopped(&pane.id, &name, &launch)
            .map_err(error)?;
    }
    println!("exited tree regression: 4 passed; 0 failed");
    Ok(())
}

fn stop_birth_checks(server: &ManagedServer, root: &std::path::Path) -> io::Result<()> {
    let script = root.join("fork-on-term.sh");
    let born = root.join("late-child");
    fs::write(
        &script,
        format!(
            "trap 'trap \"\" TERM; /bin/sh -c \"trap \\\"\\\" TERM; exec /bin/sleep 8\" & child=$!; printf %s \"$child\" > {}; wait \"$child\"' TERM\nprintf ready\nwhile :; do /bin/sleep 0.05; done\n",
            quote(&born)
        ),
    )?;
    server
        .new_session(
            "late-child",
            "launch-late-child",
            &["/bin/bash".into(), script.display().to_string()],
        )
        .map_err(error)?;
    let pane = wait(|| {
        Ok(server
            .read()
            .panes()
            .map_err(error)?
            .into_iter()
            .find(|pane| pane.session == "late-child"))
    })?;
    wait(|| {
        Ok(server
            .read()
            .capture(&pane.id, 40, false)
            .map_err(error)?
            .contains("ready")
            .then_some(()))
    })?;
    let root_identity = NativeProcessInspector.inspect(pane.pid)?.identity;
    let owned = server
        .own(
            &pane.id,
            "late-child",
            "launch-late-child",
            root_identity.clone(),
        )
        .map_err(error)?;
    let mut stale = root_identity.clone();
    stale.boot_id = "00000000-0000-0000-0000-000000000000".into();
    require(
        server.confirm_stopped_tree(&stale).is_err()
            && NativeProcessInspector.inspect(pane.pid)?.identity == root_identity,
        "stale identity signalled replacement",
    )?;
    server.stop(&owned).map_err(error)?;
    let child: u32 = fs::read_to_string(&born)?.parse().map_err(error)?;
    require(
        NativeProcessInspector.inspect(child).is_err(),
        "child forked after traversal survived confirmed stop",
    )?;
    server
        .close_stopped(&pane.id, "late-child", "launch-late-child")
        .map_err(error)?;
    let script = root.join("orphan.sh");
    let exit = root.join("exit-root");
    let child_file = root.join("orphan-child");
    fs::write(
        &script,
        format!(
            "/bin/sleep 6 &\nprintf %s \"$!\" > {}\nwhile [ ! -f {} ]; do /bin/sleep 0.02; done\n",
            quote(&child_file),
            quote(&exit)
        ),
    )?;
    server
        .new_session(
            "orphan",
            "launch-orphan",
            &["/bin/bash".into(), script.display().to_string()],
        )
        .map_err(error)?;
    wait(|| Ok(child_file.exists().then_some(())))?;
    let pane = server
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.session == "orphan")
        .ok_or_else(|| error("orphan pane missing"))?;
    let identity = NativeProcessInspector.inspect(pane.pid)?.identity;
    let owned = server
        .own(&pane.id, "orphan", "launch-orphan", identity.clone())
        .map_err(error)?;
    let child: u32 = fs::read_to_string(child_file)?.parse().map_err(error)?;
    let child_identity = NativeProcessInspector.inspect(child)?.identity;
    fs::write(exit, "exit")?;
    wait(|| {
        Ok(server
            .read()
            .panes()
            .map_err(error)?
            .iter()
            .any(|pane| pane.session == "orphan" && pane.dead)
            .then_some(()))
    })?;
    let stopped = server.stop(&owned);
    require(
        !NativeProcessInspector
            .inspect(child)
            .is_ok_and(|record| record.identity == child_identity)
            || matches!(stopped, Err(Error::StopUnconfirmed(_))),
        "dead pane skipped live descendant verification",
    )?;
    let stopped = server.confirm_stopped_tree(&identity);
    if stopped.is_ok() {
        require(
            NativeProcessInspector
                .inspect(child)
                .map_or(true, |record| record.identity != child_identity),
            "dead-root survivor escaped confirmation",
        )?;
    } else {
        require(
            matches!(stopped, Err(Error::StopUnconfirmed(_))),
            "untyped survivor fence",
        )?;
        wait(|| {
            Ok(NativeProcessInspector
                .inspect(child)
                .map_or(true, |record| record.identity != child_identity)
                .then_some(()))
        })?;
        server.confirm_stopped_tree(&identity).map_err(error)?;
    }
    server
        .close_stopped(&pane.id, "orphan", "launch-orphan")
        .map_err(error)?;
    Ok(())
}

fn quote(path: &std::path::Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"))
}
fn fixture_environment() -> BTreeMap<OsString, OsString> {
    [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "TMPDIR",
        "TMUX_TMPDIR",
        "AIRSHIP_HOME",
        "AIRSHIP_TEST_NO_SERVICES",
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value)))
    .collect()
}
fn composer(root: PathBuf) -> io::Result<()> {
    require(
        root.join("home") == std::env::var_os("HOME").ok_or_else(|| error("missing HOME"))?,
        "composer outside fixture",
    )?;
    let status = std::process::Command::new("/bin/stty")
        .args(["raw", "-echo"])
        .status()?;
    require(status.success(), "composer terminal setup failed")?;
    io::stdout().write_all(b"\x1b[?2004h")?;
    io::stdout().flush()?;
    fs::write(root.join("composer.bin"), b"")?;
    fs::write(
        root.join("composer-state"),
        serde_json::to_vec(&json!({"bytes":0,"submissions":0}))?,
    )?;
    fs::write(root.join("composer-ready"), b"ready")?;
    let mut input = io::stdin().lock();
    let mut body = Vec::new();
    let mut pasted = false;
    let mut submissions = 0;
    loop {
        let mut byte = [0];
        input.read_exact(&mut byte)?;
        match byte[0] {
            27 => {
                let mut sequence = [0; 5];
                input.read_exact(&mut sequence)?;
                match &sequence {
                    b"[200~" => pasted = true,
                    b"[201~" => {
                        pasted = false;
                        fs::write(root.join("composer.bin"), &body)?;
                        fs::write(
                            root.join("composer-state"),
                            serde_json::to_vec(
                                &json!({"bytes":body.len(), "submissions":submissions}),
                            )?,
                        )?;
                    }
                    _ => return Err(error("unexpected composer escape sequence")),
                }
            }
            b'\r' | b'\n' if !pasted => {
                submissions += 1;
                fs::write(
                    root.join("composer-state"),
                    serde_json::to_vec(&json!({"bytes":body.len(), "submissions":submissions}))?,
                )?;
            }
            value => body.push(value),
        }
    }
}
fn owned(server: &ManagedServer, name: &str) -> io::Result<airship_engine::host::tmux::OwnedPane> {
    owned_launch(server, name, "launch-regression")
}
fn owned_launch(
    server: &ManagedServer,
    name: &str,
    launch: &str,
) -> io::Result<airship_engine::host::tmux::OwnedPane> {
    let pane = server
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.session == name)
        .ok_or_else(|| error("missing regression pane"))?;
    server
        .own(
            &pane.id,
            name,
            launch,
            NativeProcessInspector.inspect(pane.pid)?.identity,
        )
        .map_err(error)
}
fn state(root: &std::path::Path, bytes: usize, submissions: usize) -> io::Result<()> {
    wait(|| {
        let value = fs::read(root.join("composer-state"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        Ok(value
            .filter(|value| value["bytes"] == bytes && value["submissions"] == submissions)
            .map(|_| ()))
    })
}
fn regression_checks(server: &ManagedServer, root: &std::path::Path) -> io::Result<()> {
    for (index, name) in ["single executable", "single ; : > sentinel"]
        .into_iter()
        .enumerate()
    {
        let unit = format!("regression-{index}");
        let argv = vec![root.join(name).display().to_string()];
        let _ = fs::remove_file(root.join("composer-ready"));
        server
            .new_session(&unit, "launch-regression", &argv)
            .map_err(error)?;
        wait(|| Ok(root.join("composer-ready").exists().then_some(())))?;
        let handle = owned(server, &unit)?;
        let intended = std::cell::Cell::new(0);
        require(
            matches!(
                server.send_literal_attempt(
                    &handle,
                    "forbidden",
                    || Err(Error::GateClosed),
                    || {
                        intended.set(intended.get() + 1);
                        Ok(())
                    }
                ),
                Err(Error::GateClosed)
            ),
            "pre-paste refusal reached transport",
        )?;
        require(intended.get() == 0, "paste intent preceded readiness")?;
        require(
            matches!(
                server.send_literal_attempt(
                    &handle,
                    "forbidden",
                    || Ok(()),
                    || {
                        intended.set(intended.get() + 1);
                        Err(Error::GateClosed)
                    }
                ),
                Err(Error::GateClosed)
            ),
            "refused paste intent reached transport",
        )?;
        state(root, 0, 0)?;
        require(intended.get() == 1, "paste intent callback repeated")?;
        let text = "first\nsecond";
        server
            .send_literal_attempt(
                &handle,
                text,
                || Ok(()),
                || {
                    intended.set(intended.get() + 1);
                    Ok(())
                },
            )
            .map_err(error)?;
        require(intended.get() == 2, "successful paste intent repeated")?;
        state(root, text.len(), 0)?;
        require(
            fs::read(root.join("composer.bin"))? == text.as_bytes(),
            "multiline composer payload changed",
        )?;
        server
            .send_key(&handle, "Enter", || Ok(()))
            .map_err(error)?;
        state(root, text.len(), 1)?;
        let audit = fs::read_to_string(root.join("helper.argv"))?;
        require(
            !audit.contains("first") && !audit.contains("second"),
            "body exposed in helper argv",
        )?;
        let _ = fs::remove_file(root.join("composer-ready"));
        server.respawn(&handle, &argv).map_err(error)?;
        wait(|| Ok(root.join("composer-ready").exists().then_some(())))?;
        let replacement = owned(server, &unit)?;
        require(
            !root.join("sentinel").exists(),
            "shell metacharacter side effect",
        )?;
        if index == 0 {
            let large = "x".repeat(16 * 1024 * 1024);
            server
                .send_literal(&replacement, &large, || Ok(()))
                .map_err(error)?;
            state(root, large.len(), 0)?;
            require(
                fs::read(root.join("composer.bin"))? == large.as_bytes(),
                "large stdin payload changed",
            )?;
            server
                .send_key(&replacement, "Enter", || Ok(()))
                .map_err(error)?;
            state(root, large.len(), 1)?;
            require(
                !fs::read_to_string(root.join("helper.argv"))?.contains(&"x".repeat(1024)),
                "large body exposed in helper argv",
            )?;
        }
        for key in [false, true] {
            let handle = owned(server, &unit)?;
            let _ = fs::remove_file(root.join("composer-ready"));
            let _ = fs::remove_file(root.join("composer-state"));
            let _ = fs::remove_file(root.join("composer.bin"));
            let replacement_server = server.clone();
            let ready = || replacement_server.respawn(&handle, &argv);
            let result = if key {
                server.send_key(&handle, "Enter", ready)
            } else {
                server.send_literal(&handle, "forbidden", ready)
            };
            require(
                matches!(result, Err(Error::IdentityChanged)),
                "ready gate respawn accepted stale ownership",
            )?;
            wait(|| Ok(root.join("composer-ready").exists().then_some(())))?;
            let current = owned(server, &unit)?;
            server
                .send_literal(&current, "probe", || Ok(()))
                .map_err(error)?;
            state(root, 5, 0)?;
            require(
                fs::read(root.join("composer.bin"))? == b"probe",
                "replacement received stale input",
            )?;
        }
        server.kill(&owned(server, &unit)?).map_err(error)?;
    }
    Ok(())
}

struct Recorder {
    calls: Mutex<Vec<(RegisteredOwner, Socket)>>,
    executable: PathBuf,
    environment: BTreeMap<OsString, OsString>,
    children: Mutex<Vec<OwnedChild>>,
    start: bool,
}
impl HostingManager for Recorder {
    fn request_start(
        &self,
        owner: RegisteredOwner,
        socket: &Socket,
    ) -> airship_engine::host::tmux::Result<()> {
        self.calls
            .lock()
            .map_err(|_| Error::Invalid("recorder poisoned"))?
            .push((owner, socket.clone()));
        if !self.start {
            return Ok(());
        }
        let Socket::Path(path) = socket else {
            return Err(Error::Invalid("fixture socket must be a path"));
        };
        let mut command = std::process::Command::new(&self.executable);
        command
            .args([
                "-S",
                path.to_str().ok_or(Error::Invalid("socket encoding"))?,
                "-D",
                "-f",
                "/dev/null",
            ])
            .env_clear()
            .envs(&self.environment)
            .stdin(std::process::Stdio::null());
        self.children
            .lock()
            .map_err(|_| Error::Invalid("recorder poisoned"))?
            .push(OwnedChild::spawn(&mut command)?);
        Ok(())
    }
}
fn hosting_checks(
    executable: &str,
    live_socket: &std::path::Path,
    environment: &BTreeMap<OsString, OsString>,
) -> io::Result<()> {
    for owner in [
        RegisteredOwner::App,
        RegisteredOwner::LaunchAgent,
        RegisteredOwner::Systemd,
    ] {
        let socket = Socket::Path(live_socket.with_file_name(format!("registered-{owner:?}.sock")));
        let client =
            Client::new(executable.into(), socket.clone(), environment.clone()).map_err(error)?;
        let refused = client.clone().managed(Hosting::Registered(owner));
        require(
            matches!(refused.ensure(), Err(Error::HostingUnavailable)),
            "registered owner bypassed refusing manager",
        )?;
        let recorder = Arc::new(Recorder {
            calls: Mutex::new(Vec::new()),
            executable: executable.into(),
            environment: environment.clone(),
            children: Mutex::new(Vec::new()),
            start: true,
        });
        let server = client.managed_with_hosting(Hosting::Registered(owner), recorder.clone());
        server.ensure().map_err(error)?;
        require(
            server.hosted_by().map_err(error)? == Some(HostedBy::Registered(owner)),
            "registered host record missing",
        )?;
        require(
            *recorder.calls.lock().map_err(error)? == vec![(owner, socket)],
            "registered manager request mismatch",
        )?;
    }
    let recorder = Arc::new(Recorder {
        calls: Mutex::new(Vec::new()),
        executable: executable.into(),
        environment: environment.clone(),
        children: Mutex::new(Vec::new()),
        start: false,
    });
    let absent = Client::new(
        executable.into(),
        Socket::Path(live_socket.with_file_name("absent.sock")),
        environment.clone(),
    )
    .map_err(error)?
    .managed_with_hosting(Hosting::Registered(RegisteredOwner::App), recorder.clone());
    let started = Instant::now();
    require(
        matches!(absent.ensure(), Err(Error::Deadline)),
        "missing registered socket did not reach deadline",
    )?;
    require(
        started.elapsed() < Duration::from_secs(5),
        "registered socket deadline exceeded bound",
    )?;
    require(
        recorder.calls.lock().map_err(error)?.len() == 1,
        "registered owner request repeated",
    )?;
    Ok(())
}
fn fallback_checks(executable: &str, root: &std::path::Path) -> io::Result<()> {
    let socket = root.join("run/fallback.sock");
    let mut identity = None;
    for _ in 0..2 {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command
            .args([
                "tmux-scenario",
                "--fallback",
                executable,
                socket.to_str().ok_or_else(|| error("socket encoding"))?,
            ])
            .env_clear()
            .envs(fixture_environment())
            .stdin(std::process::Stdio::null());
        let mut service = OwnedChild::spawn(&mut command)?;
        require(
            service.wait(Duration::from_secs(15))?.success(),
            "fixture service failed",
        )?;
        let output = std::process::Command::new(executable)
            .args([
                "-S",
                socket.to_str().ok_or_else(|| error("socket encoding"))?,
                "display-message",
                "-p",
                "#{pid}",
            ])
            .env_clear()
            .envs(fixture_environment())
            .stdin(std::process::Stdio::null())
            .output()?;
        require(
            output.status.success(),
            "fallback server did not survive service exit",
        )?;
        let pid = String::from_utf8(output.stdout)
            .map_err(error)?
            .trim()
            .parse()
            .map_err(error)?;
        let current = NativeProcessInspector.inspect(pid)?.identity;
        if let Some(previous) = &identity {
            require(
                previous == &current,
                "fallback server identity changed on service restart",
            )?;
        }
        identity = Some(current);
    }
    let status = std::process::Command::new(executable)
        .args([
            "-S",
            socket.to_str().ok_or_else(|| error("socket encoding"))?,
            "set-option",
            "-g",
            "exit-empty",
            "on",
        ])
        .env_clear()
        .envs(fixture_environment())
        .stdin(std::process::Stdio::null())
        .status()?;
    require(status.success(), "owned fallback teardown failed")
}
