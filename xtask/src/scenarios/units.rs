#[path = "callbacks.rs"]
mod callbacks;
#[cfg(target_os = "macos")]
#[path = "launchd.rs"]
mod launchd;
#[path = "moves.rs"]
mod moves;
#[path = "unit_recovery.rs"]
mod recovery;
#[path = "runners.rs"]
mod runners;
#[path = "unit_sessions.rs"]
mod sessions;
#[cfg(target_os = "macos")]
use crate::safety::{Fixture, OwnedChild};
#[cfg(target_os = "linux")]
#[path = "tmux_linux.rs"]
mod linux_fixture;
use airship_engine::host::{
    process::{NativeProcessInspector, ProcessInspector},
    tmux::{Client, Hosting, Socket},
};
use airship_protocol::{
    CommandId,
    ipc::{self, Invocation, Message, Record},
};
#[cfg(target_os = "linux")]
use linux_fixture::{Fixture, OwnedChild};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    os::unix::net::UnixStream,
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
pub(super) fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\"'\"'"))
}
#[track_caller]
pub(super) fn wait<T>(mut check: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let caller = std::panic::Location::caller();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        require(
            Instant::now() < until,
            &format!("unit scenario observation timed out at {caller}"),
        )?;
        thread::sleep(Duration::from_millis(20));
    }
}
fn send(stream: &mut UnixStream, message: Message) -> io::Result<()> {
    stream.write_all(&ipc::encode(&Record::new(message)).map_err(error)?)
}
fn receive(stream: &mut UnixStream) -> io::Result<Message> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    require(
        length > 0 && length <= ipc::MAX_FRAME_LEN,
        "invalid unit frame length",
    )?;
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    Ok(ipc::decode_payload(&bytes).map_err(error)?.message)
}
fn connect() -> io::Result<(UnixStream, String)> {
    let home =
        PathBuf::from(std::env::var_os("AIRSHIP_HOME").ok_or_else(|| error("missing home"))?);
    let mut stream = UnixStream::connect(home.join("run/service.sock"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    send(
        &mut stream,
        Message::Hello {
            supported_minor: vec![0],
            host_id: "fixture".into(),
            generation: String::new(),
            capabilities: vec![],
            limits: json!({}),
        },
    )?;
    let Message::Hello { generation, .. } = receive(&mut stream)? else {
        return Err(error("missing hello"));
    };
    Ok((stream, generation))
}
fn request(command: CommandId, arguments: Value, key: &ipc::RequestKey) -> io::Result<UnixStream> {
    let (mut stream, generation) = connect()?;
    send(
        &mut stream,
        Message::Request {
            secret_input: None,
            id: "unit".into(),
            generation,
            request_key: Some(key.clone()),
            timeout_ms: 30000,
            invocation: Invocation {
                command,
                arguments: arguments
                    .as_object()
                    .ok_or_else(|| error("arguments"))?
                    .clone(),
                options: Default::default(),
            },
        },
    )?;
    Ok(stream)
}
fn key() -> io::Result<ipc::RequestKey> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(error)?
        .as_secs();
    let key = airship_engine::operations::RequestKey::generate(now).map_err(error)?;
    Ok(ipc::RequestKey {
        random: key.random,
        issued_at: key.issued_at,
    })
}
fn accepted(stream: &mut UnixStream) -> io::Result<String> {
    let message = receive(stream)?;
    let Message::Accepted { operation_id, .. } = message else {
        return Err(error(format!(
            "effect completed before Accepted: {message:?}"
        )));
    };
    Ok(operation_id.as_str().into())
}
fn reply(stream: &mut UnixStream) -> io::Result<Value> {
    match receive(stream)? {
        Message::Reply { envelope, .. } if envelope.ok => serde_json::to_value(envelope)
            .map(|value| value["data"].clone())
            .map_err(error),
        message => Err(error(format!("unit reply failed: {message:?}"))),
    }
}
fn authority_probe(root: &Path) -> io::Result<()> {
    let airship = PathBuf::from(
        std::env::var_os("AIRSHIP_TEST_CLIENT").ok_or_else(|| error("missing client"))?,
    );
    let (mut stale, stale_generation) = connect()?;
    fs::write(root.join("stale-connection-ready"), "ready")?;
    for index in 0..4 {
        wait(|| Ok(root.join(format!("probe-{index}")).exists().then_some(())))?;
        if index == 1 {
            send(&mut stale,Message::Request {
                    secret_input: None,id:"stale".into(),generation:stale_generation.clone(),request_key:Some(key()?),timeout_ms:30000,
                invocation:Invocation {command:CommandId::Ask,arguments:json!({"question":"Synthetic stale connection","rec":"Refuse revoked launch"}).as_object().ok_or_else(||error("probe arguments"))?.clone(),options:Default::default()}})?;
            let Message::Reply { envelope, .. } = receive(&mut stale)? else {
                return Err(error("stale connection mutation accepted"));
            };
            fs::write(
                root.join("stale-connection.json"),
                serde_json::to_vec(&envelope)?,
            )?;
        }
        let mut command = Command::new(&airship);
        command
            .args(["whoami", "--json"])
            .env_remove("AIRSHIP_UNIT")
            .env_remove("AIRSHIP_LAUNCH")
            .stdin(Stdio::null())
            .stdout(fs::File::create(root.join(format!("whoami-{index}.json")))?)
            .stderr(Stdio::null());
        let _ = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(5))?;
        let mut command = Command::new(&airship);
        command
            .args([
                "ask",
                "--question",
                "Synthetic authority probe",
                "--rec",
                "Refuse stale authority",
                "--json",
            ])
            .env_remove("AIRSHIP_UNIT")
            .env_remove("AIRSHIP_LAUNCH")
            .stdin(Stdio::null())
            .stdout(fs::File::create(root.join(format!("ask-{index}.json")))?)
            .stderr(Stdio::null());
        let _ = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(5))?;
        fs::write(root.join(format!("probed-{index}")), "done")?;
    }
    thread::sleep(Duration::from_secs(30));
    Ok(())
}

pub fn run_suite() -> io::Result<()> {
    #[cfg(target_os = "macos")]
    suite("launchd")?;
    suite("full")
}

#[cfg(target_os = "macos")]
pub fn run_launchd_suite() -> io::Result<()> {
    suite("launchd")
}

#[cfg(target_os = "macos")]
pub fn run_launchd_move_suite() -> io::Result<()> {
    suite("launchd-move")
}

fn suite(mode: &str) -> io::Result<()> {
    let launchd_only = mode != "full";
    let exe = std::env::current_exe()?;
    let bin = exe
        .parent()
        .ok_or_else(|| error("missing executable parent"))?;
    let airship = bin.join("airship");
    let fake = bin.join("airship-fake-runtime");
    #[cfg(target_os = "macos")]
    let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
    #[cfg(target_os = "linux")]
    let tmux = PathBuf::from("/opt/offline/usr/bin/tmux");
    require(
        airship.is_file() && fake.is_file() && tmux.is_file(),
        "build airship and fake runtime before test-units; tmux is required",
    )?;
    let executables = vec![
        airship.clone(),
        fake.clone(),
        tmux.clone(),
        "/bin/sh".into(),
        "/bin/bash".into(),
        "/usr/bin/env".into(),
        "/bin/sleep".into(),
        "/bin/cat".into(),
        "/bin/mv".into(),
        "/usr/bin/false".into(),
    ];
    #[cfg(target_os = "macos")]
    let executables = executables
        .into_iter()
        .chain([
            PathBuf::from("/usr/sbin/lsof"),
            PathBuf::from("/usr/sbin/sysctl"),
            PathBuf::from("/usr/bin/memory_pressure"),
        ])
        .collect::<Vec<_>>();
    let mut fixture = Fixture::new(&executables)?;
    callbacks::prepare(fixture.root(), &fixture.root().join("home/.airship"), &exe)?;
    runners::prepare(fixture.root(), &fixture.root().join("home/.airship"))?;
    for name in [
        "runner.sh",
        "interpreter",
        "probe.sh",
        "crash.sh",
        "hang.sh",
        "guarded.sh",
        "changing.sh",
    ] {
        fixture.allow_fixture_executable(
            &fixture
                .root()
                .join("home/.airship/frameworks/callbacks")
                .join(name),
        )?;
    }
    for tool in ["git", "sh"] {
        fixture.allow_fixture_executable(&fixture.root().join("bin").join(tool))?;
    }
    let codex = fixture.root().join("bin/codex");
    fs::write(
        &codex,
        format!(
            "#!/bin/sh\nexec {} units-scenario --session-runtime {}\n",
            quote(&exe),
            quote(fixture.root())
        ),
    )?;
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700))?;
    fixture.allow_fixture_executable(&codex)?;
    let shim = fixture.root().join("bin/claude");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nif [ -f {} ]; then exec {} units-scenario --session-runtime {} {}; fi\nif [ -f {} ]; then exec {} units-scenario --helper-parent-ask {}; fi\nif [ -f {} ]; then exec {} units-scenario --orphan-runtime {}; fi\nif [ -f {} ]; then AIRSHIP_TEST_CLIENT={} exec {} units-scenario --authority-probe {}; fi\nexec {} --scenario {} \"$@\"\n",
            quote(&fixture.root().join("binding-runtime")),
            quote(&exe),
            quote(fixture.root()),
            quote(&airship),
            quote(&fixture.root().join("helper-ask-runtime")),
            quote(&exe),
            quote(fixture.root()),
            quote(&fixture.root().join("orphan-runtime")),
            quote(&exe),
            quote(fixture.root()),
            quote(&fixture.root().join("authority-runtime")),
            quote(&airship),
            quote(&exe),
            quote(fixture.root()),
            quote(&fake),
            quote(&fixture.root().join("runtime.json"))
        ),
    )?;
    let move_dispatch = format!(
        "if [ -f {} ]; then exec {} units-scenario --move-runtime {} {} \"$@\"; fi\n",
        quote(&fixture.root().join("move-runtime")),
        quote(&exe),
        quote(fixture.root()),
        quote(&fake)
    );
    let shim_text = fs::read_to_string(&shim)?.replacen(
        "#!/bin/sh\n",
        &format!("#!/bin/sh\n{move_dispatch}"),
        1,
    );
    fs::write(&shim, shim_text)?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    fixture.allow_fixture_executable(&shim)?;
    #[cfg(target_os = "macos")]
    let tool_environment = "";
    #[cfg(target_os = "linux")]
    let tool_environment =
        "export LD_LIBRARY_PATH=/opt/offline/usr/lib/aarch64-linux-gnu\nexport SHELL=/bin/sh\n";
    let wrapper = fixture.root().join("bin/tmux");
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
{tool_environment}
{cutpoints}
stop_window=0
stop_option=0
for argument do
 [ "$argument" != -w ] || stop_window=1
 [ "$argument" != remain-on-exit ] || stop_option=1
done
for argument do
 if [ "$argument" = set-option ] && [ "$stop_window" = 1 ] && [ "$stop_option" = 1 ] && [ -f {} ]; then
  printf '%s\n' "$$" > {}
  n=0
  while [ ! -f {} ]; do
   n=$((n+1)); [ "$n" -lt 500 ] || exit 125
   /bin/sleep 0.02
  done
 fi
 if {{ [ "$argument" = new-session ] || [ "$argument" = respawn-pane ]; }} && [ -f {} ]; then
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
            quote(&fixture.root().join("pause-stop")),
            quote(&fixture.root().join("stop-client")),
            quote(&fixture.root().join("release-stop")),
            quote(&fixture.root().join("pause-spawn")),
            quote(&fixture.root().join("spawn-client")),
            quote(&fixture.root().join("release-spawn")),
            quote(&tmux),
            cutpoints = recovery::wrapper(fixture.root(), &tmux)
        ),
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
    fixture.allow_fixture_executable(&wrapper)?;
    #[cfg(target_os = "macos")]
    {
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
            .arg(mode)
            .env_clear()
            .envs(environment)
            .current_dir(fixture.root())
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout)?)
            .stderr(fs::File::create(&stderr)?);
        let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(900))?;
        require(
            status.success(),
            &format!(
                "unit scenario failed: {}; {}; evidence {}",
                fs::read_to_string(&stdout)?,
                fs::read_to_string(&stderr)?,
                fixture.root().display()
            ),
        )?;
        if launchd_only {
            print!("{}", fs::read_to_string(&stdout)?);
        }
    }
    #[cfg(target_os = "linux")]
    fixture.run(
        &exe,
        &[
            "units-scenario".into(),
            airship.into_os_string(),
            tmux.into_os_string(),
        ],
        Duration::from_secs(900),
        "units-passed",
    )?;
    fixture.cleanup()?;
    if launchd_only {
        println!("contained launchd environment and runtime probe cleanup check passed");
        return Ok(());
    }
    println!(
        "contained unit lifecycle, launch cutpoints, injected manager lifetime and session binding checks passed"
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
pub(super) fn cli(executable: &Path, args: &[&str]) -> io::Result<Value> {
    let envelope = cli_envelope(executable, args)?;
    require(envelope["ok"] == true, &format!("CLI failed: {envelope}"))?;
    Ok(envelope["data"].clone())
}

pub(super) fn service(executable: &Path, root: &Path) -> io::Result<OwnedChild> {
    let mut command = Command::new(executable);
    command
        .args(["service", "run"])
        .env("SHELL", "/bin/sh")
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
    wait(|| Ok(socket.exists().then_some(()))).map_err(|failure| {
        error(format!(
            "{failure}; service startup: {}",
            fs::read_to_string(root.join("service.stderr")).unwrap_or_default()
        ))
    })?;
    let envelope = wait(|| {
        Ok(cli_envelope(executable, &["ls"])
            .ok()
            .filter(|envelope| envelope["ok"] == true))
    })?;
    require(
        envelope["warnings"].as_array().is_some_and(Vec::is_empty),
        &format!("clean service startup emitted warnings: {envelope}"),
    )?;
    let log = fs::read_to_string(root.join("service.stderr"))?;
    require(
        !log.contains("framework_invalid") && !log.contains("invalid synchronized framework index"),
        &format!("clean service startup rejected its framework: {log}"),
    )?;
    Ok(child)
}
pub fn scenario(args: &[String]) -> io::Result<()> {
    if args.first().map(String::as_str) == Some("--move-runtime") {
        return moves::runtime(
            Path::new(args.get(1).ok_or_else(|| error("move runtime root"))?),
            Path::new(args.get(2).ok_or_else(|| error("move fake executable"))?),
            &args[3..],
        );
    }
    if args.first().map(String::as_str) == Some("--session-runtime") {
        return sessions::runtime(
            Path::new(args.get(1).ok_or_else(|| error("session root"))?),
            args.get(2).map(Path::new),
        );
    }
    if args.first().map(String::as_str) == Some("--helper-parent-ask") {
        return callbacks::parent_ask(Path::new(
            args.get(1).ok_or_else(|| error("helper parent root"))?,
        ));
    }
    if args.first().map(String::as_str) == Some("--callback-probe") {
        return callbacks::probe(Path::new(
            args.get(1).ok_or_else(|| error("callback root"))?,
        ));
    }
    if args.first().map(String::as_str) == Some("--orphan-child") {
        let root = Path::new(args.get(1).ok_or_else(|| error("orphan child root"))?);
        fs::write(
            root.join("orphan-runtime-child"),
            std::process::id().to_string(),
        )?;
        let deadline = Instant::now() + Duration::from_secs(12);
        wait(|| Ok(root.join("probe-orphan-child").exists().then_some(())))?;
        for (command, arguments, name) in [
            (CommandId::Whoami, json!({}), "orphan-whoami.json"),
            (
                CommandId::Ask,
                json!({"question":"Synthetic detached caller","rec":"Refuse revoked ancestry"}),
                "orphan-ask.json",
            ),
        ] {
            let mut stream = request(command, arguments, &key()?)?;
            let Message::Reply { envelope, .. } = receive(&mut stream)? else {
                return Err(error("detached caller gained mutation authority"));
            };
            fs::write(root.join(name), serde_json::to_vec(&envelope)?)?;
        }
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--orphan-runtime") {
        let root = Path::new(args.get(1).ok_or_else(|| error("orphan root"))?);
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                &format!(
                    "trap '' HUP TERM; exec {} units-scenario --orphan-child {}",
                    quote(&std::env::current_exe()?),
                    quote(root)
                ),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        wait(|| Ok(root.join("orphan-runtime-child").exists().then_some(())))?;
        if child.try_wait()?.is_some() {
            return Err(error("orphan child exited before root"));
        }
        wait(|| Ok(root.join("exit-orphan-runtime").exists().then_some(())))?;
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--authority-probe") {
        return authority_probe(Path::new(args.get(1).ok_or_else(|| error("probe root"))?));
    }
    require(
        args.len() == 2 || args.len() == 3,
        "invalid unit scenario arguments",
    )?;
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
    fs::write(airship_home.join("config.json"),json!({"self":"local","framework":"callbacks","hosts":{"local":{"slots":8,"heavy_slots":4}},"models":{"claude":{"windows":{"fixture-next":200000}}},"tmux":{"watch":[]}}).to_string())?;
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
        "LD_LIBRARY_PATH",
    ]
    .iter()
    .filter_map(|key| std::env::var_os(key).map(|value| ((*key).into(), value)))
    .collect();
    let server = Client::new(tmux, Socket::Path(socket), environment)
        .map_err(error)?
        .managed(Hosting::Unregistered);
    callbacks::prepare(root, &airship_home, &std::env::current_exe()?)?;
    runners::prepare(root, &airship_home)?;
    #[cfg(target_os = "macos")]
    if args.get(2).is_some_and(|mode| mode.starts_with("launchd")) {
        launchd::check(
            &airship,
            root,
            &server,
            args.get(2).is_some_and(|mode| mode == "launchd-move"),
        )?;
        return Ok(());
    }
    let mut daemon = service(&airship, root)?;
    cli(&airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "fixture service stop failed",
    )?;
    callbacks::seed_policy(&airship_home)?;
    daemon = service(&airship, root)?;
    callbacks::preflight(root, &airship_home)?;
    callbacks::deadline(&airship, root)?;
    fs::write(root.join("pause-spawn"), "hold")?;
    let prompt = home.join("prompt.txt");
    fs::write(&prompt, "initial fixture prompt")?;
    let start_key = key()?;
    let start_args = json!({"name":"fixture","role":"callback","prompt_file":prompt,"resume":session,"runtime":"claude","cwd":home});
    let mut rpc = request(CommandId::Start, start_args.clone(), &start_key)?;
    let operation = accepted(&mut rpc)?;
    require(
        cli(&airship, &["operation", "show", &operation])?["operation"]["result"].is_null(),
        "operation completed before launch dispatch",
    )?;
    wait(|| Ok(root.join("spawn-client").exists().then_some(())))?;
    require(
        !root.join("runtime-receipt.json").exists(),
        "runtime started before accepted launch barrier",
    )?;
    fs::write(root.join("release-spawn"), "release")?;
    let started = reply(&mut rpc)?;
    fs::remove_file(&prompt)?;
    let config_before = fs::read(airship_home.join("config.json"))?;
    fs::write(
        airship_home.join("config.json"),
        "malformed changed configuration",
    )?;
    let mut replay = request(CommandId::Start, start_args, &start_key)?;
    require(
        accepted(&mut replay)? == operation && reply(&mut replay)? == started,
        "replay re-resolved changed inputs",
    )?;
    fs::write(airship_home.join("config.json"), config_before)?;
    for name in ["pause-spawn", "release-spawn", "spawn-client"] {
        fs::remove_file(root.join(name))?;
    }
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
    let hook: Value = wait(|| {
        let text = match fs::read_to_string(root.join("hook-responses.jsonl")) {
            Ok(text) => text,
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(failure) => return Err(failure),
        };
        text.split_once('\n')
            .map(|(line, _)| serde_json::from_str(line).map_err(error))
            .transpose()
    })?;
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
        shown["unit"]["session_id"] == session
            && ["starting", "working", "idle"]
                .iter()
                .any(|activity| shown["unit"]["activity"] == *activity),
        "show lost session",
    )?;
    require(
        cli(&airship, &["ls"])?["units"]
            .as_array()
            .is_some_and(|units| units.len() == 1),
        "ls unit shape differs",
    )?;
    callbacks::exercise(&airship, root)?;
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
    fs::write(root.join("pause-stop"), "hold")?;
    server
        .own(&pane.id, "fixture", &stamp, identity.clone())
        .map_err(error)?;
    require(
        !root.join("stop-client").exists(),
        "metadata update triggered the stop barrier",
    )?;
    let mut stopping = request(CommandId::Stop, json!({"target":"fixture"}), &key()?)?;
    let _ = accepted(&mut stopping)?;
    wait(|| Ok(root.join("stop-client").exists().then_some(())))?;
    require(
        NativeProcessInspector.inspect(pane.pid)?.identity == identity,
        "unit signalled before Accepted stop barrier",
    )?;
    fs::write(root.join("release-stop"), "release")?;
    let stopped = reply(&mut stopping)?;
    for name in ["pause-stop", "release-stop", "stop-client"] {
        fs::remove_file(root.join(name))?;
    }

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
    fs::write(root.join("pause-spawn"), "hold")?;
    let mut restarting = request(CommandId::Restart, json!({"target":"fixture"}), &key()?)?;
    let _ = accepted(&mut restarting)?;
    wait(|| Ok(root.join("spawn-client").exists().then_some(())))?;
    fs::write(root.join("release-spawn"), "release")?;
    let restarted = reply(&mut restarting)?;
    for name in ["pause-spawn", "release-spawn", "spawn-client"] {
        fs::remove_file(root.join(name))?;
    }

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
    fs::write(root.join("pause-stop"), "hold")?;
    let closing_pid = server
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|current| current.id == pane.id)
        .ok_or_else(|| error("closing pane missing"))?
        .pid;
    let closing_identity = NativeProcessInspector.inspect(closing_pid)?.identity;
    let mut closing = request(CommandId::Close, json!({"target":"fixture"}), &key()?)?;
    let _ = accepted(&mut closing)?;
    wait(|| Ok(root.join("stop-client").exists().then_some(())))?;
    require(
        NativeProcessInspector.inspect(closing_pid)?.identity == closing_identity,
        "close signalled before Accepted barrier",
    )?;
    fs::write(root.join("release-stop"), "release")?;
    let closed = reply(&mut closing)?;
    for name in ["pause-stop", "release-stop", "stop-client"] {
        fs::remove_file(root.join(name))?;
    }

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
    runners::exercise(&airship, root, &mut daemon, &server)?;
    daemon = recovery::run(root, &airship, &server, daemon, &args[1], session)?;
    daemon = recovery::managers(root, &airship, &server, daemon, session)?;
    callbacks::lifecycle_policy(&airship_home)?;
    callbacks::policy_change(root, &airship_home)?;
    callbacks::inbox(&airship, root, &airship_home)?;
    fs::write(root.join("pause-spawn"), "hold")?;
    let mut receipt_rpc = request(
        CommandId::Start,
        json!({"name":"receipt-cut","idle":true,"resume":session,"runtime":"claude"}),
        &key()?,
    )?;
    let receipt_operation = accepted(&mut receipt_rpc)?;
    wait(|| Ok(root.join("spawn-client").exists().then_some(())))?;
    let receipt_unit = cli(&airship, &["show", "receipt-cut"])?;
    let receipt_launch = receipt_unit["unit"]["launch_id"]
        .as_str()
        .ok_or_else(|| error("missing receipt launch"))?
        .to_owned();
    let script = airship_home
        .join("units/receipt-cut")
        .join(&receipt_launch)
        .join("launch.sh");
    let original = fs::read_to_string(&script)?;
    fs::write(
        &script,
        format!(
            "n=0\nwhile [ ! -f {} ]; do n=$((n+1)); [ \"$n\" -lt 500 ] || exit 125; /bin/sleep 0.02; done\n{original}",
            quote(&root.join("open-receipt-fifo"))
        ),
    )?;
    fs::write(root.join("release-spawn"), "release")?;
    wait(|| {
        Ok(
            (cli(&airship, &["show", "receipt-cut"])?["unit"]["activity"] != "unknown")
                .then_some(()),
        )
    })?;
    let receipt_pane = server
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.session == "receipt-cut")
        .ok_or_else(|| error("receipt pane missing"))?;
    let receipt_identity = NativeProcessInspector.inspect(receipt_pane.pid)?.identity;
    drop(daemon);
    drop(receipt_rpc);
    daemon = service(&airship, root)?;
    require(
        cli(&airship, &["operation", "show", &receipt_operation])?["operation"]["outcome"]
            == "unknown",
        "receipt cut lost operation",
    )?;
    fs::write(root.join("open-receipt-fifo"), "open")?;
    wait(|| {
        Ok(
            (cli(&airship, &["show", "receipt-cut"])?["unit"]["activity"] != "unknown")
                .then_some(()),
        )
    })?;
    require(
        NativeProcessInspector.inspect(receipt_pane.pid)?.identity == receipt_identity
            && server.launch_receipt("receipt-cut").map_err(error)? == receipt_launch,
        "receipt recovery replaced original pane",
    )?;
    cli(&airship, &["close", "receipt-cut"])?;
    for name in ["pause-spawn", "release-spawn", "spawn-client"] {
        fs::remove_file(root.join(name))?;
    }
    fs::write(root.join("pause-spawn"), "hold")?;
    let crash_key = key()?;
    let mut crash_start = request(
        CommandId::Start,
        json!({"name":"crash","idle":true,"resume":session,"runtime":"claude"}),
        &crash_key,
    )?;
    let crash_operation = accepted(&mut crash_start)?;
    drop(crash_start);
    wait(|| Ok(root.join("spawn-client").exists().then_some(())))?;
    let intent = cli(&airship, &["show", "crash"])?;
    let crash_launch = intent["unit"]["launch_id"].clone();
    drop(daemon);
    daemon = service(&airship, root)?;
    require(
        cli(&airship, &["operation", "show", &crash_operation])?["operation"]["outcome"]
            == "unknown",
        "lost client operation disappeared",
    )?;
    let unknown = cli(&airship, &["show", "crash"])?;
    require(
        unknown["unit"]["activity"] == "unknown" && unknown["unit"]["launch_id"] == crash_launch,
        "inconclusive launch was replaced",
    )?;
    let until = Instant::now() + Duration::from_secs(11);
    while Instant::now() < until {
        thread::sleep(Duration::from_millis(50));
    }
    fs::write(root.join("authority-runtime"), "probe")?;
    fs::write(root.join("release-spawn"), "release")?;
    wait(|| {
        Ok(server
            .read()
            .panes()
            .map_err(error)?
            .into_iter()
            .find(|pane| pane.session == "crash"))
    })?;
    let recovered = wait(|| {
        let unit = cli(&airship, &["show", "crash"])?;
        Ok(unit["unit"]["pane_id"].is_string().then_some(unit))
    })?;
    require(
        recovered["unit"]["launch_id"] == crash_launch
            && recovered["unit"]["session_id"] == session,
        "running service did not reconcile late birth",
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
    fs::write(root.join("probe-0"), "probe")?;
    wait(|| Ok(root.join("probed-0").exists().then_some(())))?;
    let probe: Value = serde_json::from_slice(&fs::read(root.join("whoami-0.json"))?)?;
    require(
        probe["data"]["caller"]["kind"] == "unit" && probe["data"]["caller"]["verified"] == true,
        "live probe lost unit authority",
    )?;

    set_stamp(&args[1], "crash", "foreign-launch")?;
    wait(|| {
        Ok((cli(&airship, &["show", "crash"])?["unit"]["activity"] == "unknown").then_some(()))
    })?;
    require(
        cli(&airship, &["show", "crash"])?["unit"]["activity"] == "unknown"
            && NativeProcessInspector.inspect(live_pane.pid)?.identity == live_identity,
        "mismatched live launch was adopted or killed",
    )?;
    fs::write(root.join("probe-1"), "probe")?;
    wait(|| Ok(root.join("probed-1").exists().then_some(())))?;
    let stale: Value = serde_json::from_slice(&fs::read(root.join("stale-connection.json"))?)?;
    require(
        stale["error"]["code"] == "caller_unverified",
        "previously opened connection retained launch authority",
    )?;
    for name in ["whoami-1.json", "ask-1.json"] {
        let probe: Value = serde_json::from_slice(&fs::read(root.join(name))?)?;
        require(
            probe["data"]["caller"]["verified"] != true
                && (name.starts_with("whoami") || probe["error"]["code"] == "caller_unverified"),
            "mismatched root retained mutation authority",
        )?;
    }
    require(
        cli_envelope(&airship, &["restart", "crash"])?["ok"] == false,
        "restart bypassed ambiguous launch",
    )?;
    cli(&airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "service stop after mismatch check failed",
    )?;
    daemon = service(&airship, root)?;
    fs::write(root.join("probe-2"), "probe")?;
    wait(|| Ok(root.join("probed-2").exists().then_some(())))?;
    let probe: Value = serde_json::from_slice(&fs::read(root.join("ask-2.json"))?)?;
    require(
        probe["error"]["code"] == "caller_unverified",
        "revoked root authorized after restart",
    )?;
    cli(&airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "probe restart stop failed",
    )?;
    fs::remove_file(root.join("authority-runtime"))?;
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
    fs::write(root.join("orphan-runtime"), "orphan")?;
    fs::write(
        airship_home.join("config.json"),
        json!({"self":"local","framework":"none","hosts":{"local":{"slots":1,"heavy_slots":1}}})
            .to_string(),
    )?;
    cli(
        &airship,
        &[
            "start",
            "orphan-unit",
            "--runtime",
            "claude",
            "--resume",
            session,
            "--idle",
        ],
    )?;
    wait(|| Ok(root.join("orphan-runtime-child").exists().then_some(())))?;
    fs::write(root.join("exit-orphan-runtime"), "exit")?;
    wait(|| {
        Ok(server
            .read()
            .panes()
            .map_err(error)?
            .iter()
            .any(|pane| pane.session == "orphan-unit" && pane.dead)
            .then_some(()))
    })?;
    let orphan_pid: u32 = fs::read_to_string(root.join("orphan-runtime-child"))?
        .parse()
        .map_err(error)?;
    let _ = NativeProcessInspector.inspect(orphan_pid)?;
    let stopped = cli_envelope(&airship, &["stop", "orphan-unit"])?;
    require(
        stopped["ok"] == false
            && ["busy", "operation_outcome_unknown"]
                .iter()
                .any(|code| stopped["error"]["code"] == *code),
        &format!("dead pane survivor incorrectly confirmed stopped: {stopped}"),
    )?;
    fs::write(root.join("probe-orphan-child"), "probe")?;
    wait(|| Ok(root.join("orphan-ask.json").exists().then_some(())))?;
    let detached: Value = serde_json::from_slice(&fs::read(root.join("orphan-whoami.json"))?)?;
    require(
        detached["data"]["caller"]["verified"] == false,
        &format!(
            "revoked detached child became an external operator: {}",
            cli(&airship, &["show", "orphan-unit"])?
        ),
    )?;
    let detached: Value = serde_json::from_slice(&fs::read(root.join("orphan-ask.json"))?)?;
    require(
        detached["error"]["code"] == "caller_unverified",
        "revoked detached child retained mutation authority",
    )?;
    let other = cli_envelope(
        &airship,
        &[
            "start",
            "blocked-slot",
            "--runtime",
            "claude",
            "--resume",
            session,
            "--idle",
        ],
    )?;
    require(
        other["error"]["code"] == "no_capacity",
        "survivor released unit reservation",
    )?;
    wait(|| {
        Ok(
            (cli(&airship, &["show", "orphan-unit"])?["unit"]["activity"] == "stopped")
                .then_some(()),
        )
    })?;
    cli(&airship, &["close", "orphan-unit"])?;
    fs::remove_file(root.join("orphan-runtime"))?;
    sessions::run(root, &airship)?;
    moves::run(root, &airship, &mut daemon, &server)?;
    let before = fs::read(root.join("runtime-receipt.json"))?;
    let script = airship_home
        .join("units/fixture")
        .join(&stamp)
        .join("launch.sh");
    server
        .new_session(
            "gate-expiry",
            "launch-gate-expiry",
            &["/bin/bash".into(), script.display().to_string()],
        )
        .map_err(error)?;
    let until = Instant::now() + Duration::from_secs(35);
    loop {
        let panes = server.read().panes().map_err(error)?;
        if panes
            .iter()
            .any(|pane| pane.session == "gate-expiry" && pane.dead)
        {
            break;
        }
        require(
            Instant::now() < until,
            "unreleased FIFO shell waited indefinitely",
        )?;
        thread::sleep(Duration::from_millis(50));
    }
    require(
        fs::read(root.join("runtime-receipt.json"))? == before,
        "expired gate started runtime",
    )?;

    cli(&airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "final service stop failed",
    )?;
    fs::write(root.join("units-passed"), "passed")?;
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
