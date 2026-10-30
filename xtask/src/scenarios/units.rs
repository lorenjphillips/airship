use crate::safety::{Fixture, OwnedChild};
use airship_engine::host::{
    process::{NativeProcessInspector, ProcessInspector},
    tmux::{Client, Hosting, Socket},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
fn error(value: impl std::fmt::Display) -> io::Error {
    io::Error::other(value.to_string())
}
fn require(value: bool, message: &str) -> io::Result<()> {
    if value { Ok(()) } else { Err(error(message)) }
}
fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\"'\"'"))
}
fn wait<T>(mut check: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        require(
            Instant::now() < until,
            "unit scenario observation timed out",
        )?;
        thread::sleep(Duration::from_millis(20));
    }
}
pub fn run_suite() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let bin = exe
        .parent()
        .ok_or_else(|| error("missing executable parent"))?;
    let airship = bin.join("airship");
    let fake = bin.join("airship-fake-runtime");
    let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
    require(
        airship.is_file() && fake.is_file() && tmux.is_file(),
        "build airship and fake runtime before test-units; tmux is required",
    )?;
    let mut fixture = Fixture::new(&[
        airship.clone(),
        fake.clone(),
        tmux.clone(),
        "/bin/sh".into(),
        "/bin/bash".into(),
        "/usr/bin/env".into(),
        "/bin/sleep".into(),
    ])?;
    let shim = fixture.root().join("bin/claude");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nexec {} --scenario {} \"$@\"\n",
            quote(&fake),
            quote(&fixture.root().join("runtime.json"))
        ),
    )?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    fixture.allow_fixture_executable(&shim)?;
    let wrapper = fixture.root().join("bin/tmux");
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
for argument do
 if [ "$argument" = new-session ] && [ -f {} ]; then
  printf '%s\n' "$$" > {}
  n=0
  while [ ! -f {} ]; do
   n=$((n+1)); [ "$n" -lt 1000 ] || exit 125
   /bin/sleep 0.02
  done
 fi
done
exec {} -N "$@"
"#,
            quote(&fixture.root().join("pause-spawn")),
            quote(&fixture.root().join("spawn-client")),
            quote(&fixture.root().join("release-spawn")),
            quote(&tmux)
        ),
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
    fixture.allow_fixture_executable(&wrapper)?;
    let probe = fixture.run_measured(
        exe.as_os_str(),
        &["tmux-scenario".into(), "--profile-probe".into()],
        Duration::from_secs(10),
    )?;
    require(probe.status.success(), "unit environment probe failed")?;
    let environment: BTreeMap<String, String> = serde_json::from_slice(&probe.stdout)?;
    let profiles = fs::read_dir(fixture.root())?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    let profiles: Vec<_> = profiles
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "sb"))
        .collect();
    require(profiles.len() == 1, "ambiguous unit containment profile")?;
    let mut profile = fs::read_to_string(&profiles[0])?;
    profile.push_str(
        "(allow file-write* (literal \"/dev/null\"))\n(allow signal (target same-sandbox))\n",
    );
    let profile_path = fixture.root().join("units.sb");
    fs::write(&profile_path, profile)?;
    let stdout = fixture.root().join("units.stdout");
    let stderr = fixture.root().join("units.stderr");
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .args(["-f"])
        .arg(profile_path)
        .arg(exe)
        .arg("units-scenario")
        .arg(airship)
        .arg(tmux)
        .env_clear()
        .envs(environment)
        .current_dir(fixture.root())
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout)?)
        .stderr(fs::File::create(&stderr)?);
    let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(120))?;
    require(
        status.success(),
        &format!(
            "unit scenario failed: {}; {}; evidence {}",
            fs::read_to_string(stdout)?,
            fs::read_to_string(stderr)?,
            fixture.root().display()
        ),
    )?;
    fixture.cleanup()?;
    println!(
        "contained unit lifecycle, service restart, restart-session and delayed mid-start service-death and duplicate-start checks passed; remaining crash-window matrix pending"
    );
    Ok(())
}
fn cli_envelope(executable: &Path, args: &[&str]) -> io::Result<Value> {
    static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| error("missing HOME"))?);
    let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stdout = home.join(format!("cli-{serial}.stdout"));
    let stderr = home.join(format!("cli-{serial}.stderr"));
    let mut command = Command::new(executable);
    command
        .args(args)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout)?)
        .stderr(fs::File::create(&stderr)?);
    let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(20))?;
    let envelope: Value = serde_json::from_slice(&fs::read(stdout)?).map_err(|failure| {
        error(format!(
            "CLI parse failed: {failure}: {}",
            fs::read_to_string(stderr).unwrap_or_default()
        ))
    })?;
    require(
        status.success() == (envelope["ok"] == true),
        "CLI exit/envelope mismatch",
    )?;
    Ok(envelope)
}
fn cli(executable: &Path, args: &[&str]) -> io::Result<Value> {
    let envelope = cli_envelope(executable, args)?;
    require(envelope["ok"] == true, &format!("CLI failed: {envelope}"))?;
    Ok(envelope["data"].clone())
}

fn service(executable: &Path, root: &Path) -> io::Result<OwnedChild> {
    let mut command = Command::new(executable);
    command
        .args(["service", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(
            fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(root.join("service.stderr"))?,
        );
    let child = OwnedChild::spawn(&mut command)?;
    let socket = PathBuf::from(
        std::env::var_os("AIRSHIP_HOME").ok_or_else(|| error("missing AIRSHIP_HOME"))?,
    )
    .join("run/service.sock");
    wait(|| Ok(socket.exists().then_some(())))?;
    wait(|| Ok(cli(executable, &["ls"]).ok().map(|_| ())))?;
    Ok(child)
}
pub fn scenario(args: &[String]) -> io::Result<()> {
    require(args.len() == 2, "invalid unit scenario arguments")?;
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "missing service guard",
    )?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| error("missing HOME"))?)
        .canonicalize()?;
    let root = home.parent().ok_or_else(|| error("missing fixture root"))?;
    require(
        root.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-")),
        "invalid unit fixture root",
    )?;
    let airship = PathBuf::from(&args[0]);
    let tmux = PathBuf::from(&args[1]);
    let socket = PathBuf::from(
        std::env::var_os("AIRSHIP_TMUX_SOCKET").ok_or_else(|| error("missing explicit socket"))?,
    );
    require(
        socket == root.join("run/tmux.sock") && !socket.exists(),
        "unit socket outside fixture",
    )?;
    let airship_home = PathBuf::from(
        std::env::var_os("AIRSHIP_HOME").ok_or_else(|| error("missing AIRSHIP_HOME"))?,
    );
    fs::set_permissions(&airship_home, fs::Permissions::from_mode(0o700))?;
    fs::write(airship_home.join("config.json"),json!({"self":"local","framework":"none","hosts":{"local":{"slots":8,"heavy_slots":4}},"tmux":{"watch":[]}}).to_string())?;
    let session = "12345678-1234-4234-8234-123456789abc";
    fs::write(root.join("runtime.json"),json!({"fixture_root":root,"runtime":"claude","session_id":session,"receipt":"runtime-receipt.json","transcript":"sessions/unit.jsonl","clock":["2026-01-01T00:00:00.000Z"],"deadline_ms":60000,"hooks":{"SessionStart":[airship,"whoami","--json"]},"steps":[{"action":"hook","event":"SessionStart"},{"action":"screen","screen":{"kind":"ready"}},{"action":"hang"}]}).to_string())?;
    let config = root.join("tmux.conf");
    fs::write(
        &config,
        "set -g default-shell /bin/sh\nset -g exit-empty off\n",
    )?;
    let mut tmux_command = Command::new(&tmux);
    tmux_command
        .arg("-S")
        .arg(&socket)
        .args(["-D", "-f"])
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _server = OwnedChild::spawn(&mut tmux_command)?;
    wait(|| Ok(socket.exists().then_some(())))?;
    let environment: BTreeMap<OsString, OsString> = [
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
    .iter()
    .filter_map(|key| std::env::var_os(key).map(|value| ((*key).into(), value)))
    .collect();
    let server = Client::new(tmux, Socket::Path(socket), environment)
        .map_err(error)?
        .managed(Hosting::Unregistered);
    let mut daemon = service(&airship, root)?;
    let started = cli(
        &airship,
        &[
            "start",
            "fixture",
            "--prompt",
            "initial fixture prompt",
            "--resume",
            session,
            "--runtime",
            "claude",
            "--cwd",
            home.to_str().ok_or_else(|| error("non UTF-8 home"))?,
        ],
    )?;
    require(
        started["unit"]["session_id"] == session,
        "start changed native session",
    )?;
    wait(|| {
        if root.join("runtime-receipt.json").exists() {
            return Ok(Some(()));
        }
        if let Some(pane) = server
            .read()
            .panes()
            .map_err(error)?
            .into_iter()
            .find(|pane| pane.session == "fixture" && pane.dead)
        {
            return Err(error(format!(
                "runtime exited: {}",
                server.read().capture(&pane.id, 40, false).map_err(error)?
            )));
        }
        Ok(None)
    })?;
    wait(|| Ok(root.join("hook-responses.jsonl").exists().then_some(())))?;
    let hook: Value = serde_json::from_str(
        fs::read_to_string(root.join("hook-responses.jsonl"))?
            .lines()
            .next()
            .ok_or_else(|| error("missing identity hook receipt"))?,
    )?;
    require(
        hook["response"]["data"]["caller"]["kind"] == "unit"
            && hook["response"]["data"]["caller"]["verified"] == true,
        "runtime called service before its root was registered",
    )?;
    let pane = server
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.session == "fixture")
        .ok_or_else(|| error("unit pane missing"))?;
    let identity = NativeProcessInspector.inspect(pane.pid)?.identity;
    let stamp = server.launch_receipt("fixture").map_err(error)?;
    let native_session = server
        .read()
        .sessions()
        .map_err(error)?
        .into_iter()
        .find(|row| row.name == "fixture")
        .ok_or_else(|| error("unit tmux session missing"))?
        .id;
    let shown = cli(&airship, &["show", "fixture"])?;
    require(
        shown["unit"]["session_id"] == session && shown["unit"]["activity"] == "starting",
        "show lost session",
    )?;
    require(
        cli(&airship, &["ls"])?["units"]
            .as_array()
            .is_some_and(|units| units.len() == 1),
        "ls unit shape differs",
    )?;
    cli(&airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "service stop failed",
    )?;
    require(
        NativeProcessInspector.inspect(pane.pid)?.identity == identity,
        "service stop killed unit",
    )?;
    daemon = service(&airship, root)?;
    require(
        cli(&airship, &["show", "fixture"])?["unit"]["session_id"] == session,
        "restart lost unit",
    )?;
    require(
        NativeProcessInspector.inspect(pane.pid)?.identity == identity
            && server.launch_receipt("fixture").map_err(error)? == stamp,
        "service restart replaced unit",
    )?;
    let stopped = cli(&airship, &["stop", "fixture"])?;
    require(
        stopped["history_id"].as_str().is_some(),
        "stop did not archive",
    )?;
    require(
        server
            .read()
            .panes()
            .map_err(error)?
            .iter()
            .any(|row| row.id == pane.id && row.dead),
        "stop deleted pane",
    )?;
    let restarted = cli(&airship, &["restart", "fixture"])?;
    require(
        restarted["session_id"] == session && restarted["resumed"] == true,
        "restart changed session",
    )?;
    wait(|| {
        let receipt: Value = serde_json::from_slice(&fs::read(root.join("runtime-receipt.json"))?)?;
        if receipt["pid"].as_u64() == Some(u64::from(identity.pid)) {
            return Ok(None);
        }
        require(
            receipt["resumed"] == true
                && receipt["argv"]
                    .as_array()
                    .is_some_and(|argv| !argv.iter().any(|arg| arg == "initial fixture prompt")),
            "restart replayed the initial prompt",
        )?;
        Ok(Some(()))
    })?;

    require(
        server.launch_receipt("fixture").map_err(error)? != stamp
            && server
                .read()
                .sessions()
                .map_err(error)?
                .iter()
                .any(|row| row.id == native_session),
        "restart lost tmux identity or launch stamp",
    )?;
    let closed = cli(&airship, &["close", "fixture"])?;
    require(
        closed["history"]["name"] == "fixture" && closed["history"]["id"] != stopped["history_id"],
        "close returned the wrong launch history",
    )?;
    require(
        cli(&airship, &["ls"])?["units"] == json!([]),
        "close kept active unit",
    )?;
    require(
        cli(&airship, &["history", "ls"])?["records"]
            .as_array()
            .is_some_and(|records| records.len() == 2),
        "history rows were lost",
    )?;
    fs::write(root.join("pause-spawn"), "hold")?;
    let mut start_command = Command::new(&airship);
    start_command
        .args([
            "start",
            "crash",
            "--idle",
            "--resume",
            session,
            "--runtime",
            "claude",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(fs::File::create(root.join("crash-start.stdout"))?)
        .stderr(fs::File::create(root.join("crash-start.stderr"))?);
    let mut start = OwnedChild::spawn(&mut start_command)?;
    wait(|| Ok(root.join("spawn-client").exists().then_some(())))?;
    let intent = cli(&airship, &["show", "crash"])?;
    let crash_launch = intent["unit"]["launch_id"].clone();
    drop(daemon);
    require(
        !start.wait(Duration::from_secs(10))?.success(),
        "lost start client reported success",
    )?;
    daemon = service(&airship, root)?;
    let unknown = cli(&airship, &["show", "crash"])?;
    require(
        unknown["unit"]["activity"] == "unknown" && unknown["unit"]["launch_id"] == crash_launch,
        "inconclusive launch was replaced",
    )?;
    let until = Instant::now() + Duration::from_secs(11);
    while Instant::now() < until {
        thread::sleep(Duration::from_millis(50));
    }
    fs::write(root.join("release-spawn"), "release")?;
    wait(|| {
        Ok(server
            .read()
            .panes()
            .map_err(error)?
            .into_iter()
            .find(|pane| pane.session == "crash"))
    })?;
    cli(&airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "service stop after late dispatch failed",
    )?;
    daemon = service(&airship, root)?;
    let recovered = cli(&airship, &["show", "crash"])?;
    require(
        recovered["unit"]["launch_id"] == crash_launch
            && recovered["unit"]["session_id"] == session
            && recovered["unit"]["activity"] == "starting",
        "late birth did not reconcile same launch",
    )?;
    require(
        server
            .read()
            .panes()
            .map_err(error)?
            .iter()
            .filter(|pane| pane.session == "crash")
            .count()
            == 1,
        "late launch duplicated a session",
    )?;
    let live_pane = server
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.session == "crash")
        .ok_or_else(|| error("recovered pane missing"))?;
    let live_identity = NativeProcessInspector.inspect(live_pane.pid)?.identity;
    cli(&airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "service stop before mismatch check failed",
    )?;
    set_stamp(&args[1], "crash", "foreign-launch")?;
    daemon = service(&airship, root)?;
    require(
        cli(&airship, &["show", "crash"])?["unit"]["activity"] == "unknown"
            && NativeProcessInspector.inspect(live_pane.pid)?.identity == live_identity,
        "mismatched live launch was adopted or killed",
    )?;
    require(
        cli_envelope(&airship, &["restart", "crash"])?["ok"] == false,
        "restart bypassed ambiguous launch",
    )?;
    cli(&airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "service stop after mismatch check failed",
    )?;
    set_stamp(
        &args[1],
        "crash",
        crash_launch
            .as_str()
            .ok_or_else(|| error("missing crash launch ID"))?,
    )?;
    daemon = service(&airship, root)?;
    cli(&airship, &["close", "crash"])?;
    fs::remove_file(root.join("pause-spawn"))?;
    let (first, second) = thread::scope(|scope| -> io::Result<_> {
        let first = scope.spawn(|| {
            cli_envelope(
                &airship,
                &[
                    "start",
                    "race",
                    "--resume",
                    session,
                    "--idle",
                    "--runtime",
                    "claude",
                ],
            )
        });
        let second = scope.spawn(|| {
            cli_envelope(
                &airship,
                &[
                    "start",
                    "race",
                    "--resume",
                    session,
                    "--idle",
                    "--runtime",
                    "claude",
                ],
            )
        });
        Ok((
            first.join().map_err(|_| error("race client panicked"))?,
            second.join().map_err(|_| error("race client panicked"))?,
        ))
    })?;
    let outcomes = [first?, second?];
    require(
        outcomes
            .iter()
            .filter(|result| result["ok"] == true)
            .count()
            == 1
            && outcomes
                .iter()
                .any(|result| result["error"]["code"] == "already_exists"),
        "duplicate start race did not refuse one caller",
    )?;
    require(
        server
            .read()
            .panes()
            .map_err(error)?
            .iter()
            .filter(|pane| pane.session == "race")
            .count()
            == 1,
        "duplicate race spawned twice",
    )?;
    cli(&airship, &["close", "race"])?;
    cli(&airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "service stop before framework load failed",
    )?;
    let framework_dir = airship_home.join("frameworks/static-fixture");
    fs::create_dir_all(&framework_dir)?;
    fs::write(framework_dir.join("framework.json"),json!({"api":1,"name":"static-fixture","version":"1.0.0","summary":"Synthetic role and tier fixture","requires_core":">=1.0,<2","roles":{"fixture-role":{"kind":"orchestrator","tier":"fixture-tier"}},"tiers":{"levels":{"fixture-tier":{"model":{"claude":"fixture-model"},"effort":{"*":"high"}}}}}).to_string())?;
    fs::write(airship_home.join("config.json"),json!({"self":"local","framework":"static-fixture","hosts":{"local":{"slots":8,"heavy_slots":4,"tiers":{"fixture-tier":{"claude":{"model":"fixture-override"}}}}}}).to_string())?;
    daemon = service(&airship, root)?;
    let resolved = cli(
        &airship,
        &[
            "start",
            "resolved",
            "--role",
            "fixture-role",
            "--runtime",
            "claude",
            "--resume",
            session,
            "--idle",
        ],
    )?;
    require(
        resolved["unit"]["role"] == "orchestrator"
            && resolved["unit"]["tier"] == "fixture-tier"
            && resolved["unit"]["model"] == "fixture-override"
            && resolved["unit"]["effort"] == "high",
        "loader role/tier resolution or host overlay failed",
    )?;
    cli(&airship, &["close", "resolved"])?;

    cli(&airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "final service stop failed",
    )?;
    Ok(())
}

fn set_stamp(tmux: &str, name: &str, launch: &str) -> io::Result<()> {
    let socket =
        std::env::var_os("AIRSHIP_TMUX_SOCKET").ok_or_else(|| error("missing fixture socket"))?;
    let mut command = Command::new(tmux);
    command
        .arg("-S")
        .arg(socket)
        .args([
            "set-environment",
            "-t",
            &format!("={name}"),
            "AIRSHIP_LAUNCH",
            launch,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    require(
        OwnedChild::spawn(&mut command)?
            .wait(Duration::from_secs(10))?
            .success(),
        "fixture stamp change failed",
    )
}
