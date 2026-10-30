#[cfg(target_os = "macos")]
use crate::safety::Fixture;
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
#[path = "service_linux.rs"]
mod linux;
use airship_engine::{
    decisions::DecisionLimits,
    host::process::{NativeProcessInspector, ProcessIdentity, ProcessInspector},
    identity::{ManagedRoot, Restrictions},
    paths::Paths,
    storage::{Clock, DbReply, DbRequest, LaunchRoot, SystemClock, Writer},
};
use airship_protocol::{
    CommandId,
    ipc::{self, Invocation, Message, Record},
    public::Envelope,
};
#[cfg(target_os = "linux")]
use linux::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    future::Future,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{MetadataExt, symlink},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    pin::pin,
    process::{Child, Command, Output, Stdio},
    sync::{Arc, mpsc},
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};

fn require(value: bool, message: &str) -> io::Result<()> {
    if value {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}
fn io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}
fn block_on<F: Future>(future: F) -> F::Output {
    struct Signal(thread::Thread);
    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Signal(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::park_timeout(Duration::from_secs(1)),
        }
    }
}

struct ChildGuard {
    child: Child,
    identity: ProcessIdentity,
}
impl ChildGuard {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = command.spawn()?;
        let identity = NativeProcessInspector.inspect(child.id())?.identity;
        Ok(Self { child, identity })
    }
    fn kill(&mut self) -> io::Result<()> {
        if self.child.try_wait()?.is_none() {
            require(
                NativeProcessInspector.inspect(self.child.id())?.identity == self.identity,
                "owned child identity changed",
            )?;
            self.child.kill()?;
            self.child.wait()?;
        }
        Ok(())
    }
    fn wait(&mut self) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait()? {
                if !status.success() {
                    let mut stderr = String::new();
                    if let Some(stream) = self.child.stderr.take() {
                        stream.take(8192).read_to_string(&mut stderr)?;
                    }
                    return Err(io_error(format!("owned child failed: {status}: {stderr}")));
                }
                return Ok(());
            }
            require(Instant::now() < deadline, "owned child timeout")?;
            thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

fn home() -> io::Result<PathBuf> {
    std::env::var_os("AIRSHIP_HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io_error("fixture home missing"))
}
fn command(binary: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}
fn capture(command: &mut Command) -> io::Result<Output> {
    let mut child = ChildGuard::spawn(command)?;
    let stdout = child
        .child
        .stdout
        .take()
        .ok_or_else(|| io_error("capture stdout missing"))?;
    let stderr = child
        .child
        .stderr
        .take()
        .ok_or_else(|| io_error("capture stderr missing"))?;
    let read = |stream: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            stream.take(2 * 1024 * 1024).read_to_end(&mut bytes)?;
            Ok::<_, io::Error>(bytes)
        })
    };
    let stdout = read(Box::new(stdout));
    let stderr = read(Box::new(stderr));
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            return Err(io_error("capture deadline exceeded"));
        }
        thread::sleep(Duration::from_millis(1));
    };
    Ok(Output {
        status,
        stdout: stdout
            .join()
            .map_err(|_| io_error("stdout reader failed"))??,
        stderr: stderr
            .join()
            .map_err(|_| io_error("stderr reader failed"))??,
    })
}

fn cli(binary: &Path, args: &[&str]) -> io::Result<Envelope> {
    let output = capture(command(binary).args(args).arg("--json"))?;
    serde_json::from_slice(&output.stdout).map_err(|e| {
        io_error(format!(
            "CLI JSON failed: {e}: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
    })
}
fn start(binary: &Path) -> io::Result<ChildGuard> {
    let mut process = ChildGuard::spawn(command(binary).args(["service", "run", "--json"]))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok((stream, _)) = connect() {
            drop(stream);
            break;
        }
        if let Some(status) = process.child.try_wait()? {
            return Err(io_error(format!("service exited: {status}")));
        }
        require(Instant::now() < deadline, "service readiness timeout")?;
        thread::sleep(Duration::from_millis(10));
    }
    Ok(process)
}
fn send(stream: &mut impl Write, message: Message) -> io::Result<()> {
    stream.write_all(&ipc::encode(&Record::new(message)).map_err(io_error)?)
}
fn receive(stream: &mut impl Read) -> io::Result<Message> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    require(
        length > 0 && length <= ipc::MAX_FRAME_LEN,
        "invalid frame bound",
    )?;
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    Ok(ipc::decode_payload(&bytes).map_err(io_error)?.message)
}
fn connect() -> io::Result<(UnixStream, String)> {
    let mut stream = UnixStream::connect(home()?.join("run/service.sock"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    send(
        &mut stream,
        Message::Hello {
            supported_minor: vec![0],
            host_id: "fixture".into(),
            generation: String::new(),
            capabilities: Vec::new(),
            limits: json!({}),
        },
    )?;
    match receive(&mut stream)? {
        Message::Hello { generation, .. } => Ok((stream, generation)),
        _ => Err(io_error("missing hello")),
    }
}
fn invocation(command: CommandId, arguments: Value) -> io::Result<Invocation> {
    Ok(Invocation {
        command,
        arguments: arguments
            .as_object()
            .ok_or_else(|| io_error("invalid arguments"))?
            .clone(),
        options: Default::default(),
    })
}
fn ask(key: &ipc::RequestKey) -> io::Result<UnixStream> {
    ask_with_options(key, false)
}
fn ask_with_options(key: &ipc::RequestKey, dry_run: bool) -> io::Result<UnixStream> {
    let (mut stream, generation) = connect()?;
    let mut invocation = invocation(
        CommandId::Ask,
        json!({"as_":"sample", "question":"Keep the state?", "rec":"Keep the committed state."}),
    )?;
    invocation.options.insert("dry_run".into(), json!(dry_run));
    send(
        &mut stream,
        Message::Request {
            secret_input: None,
            id: "ask".into(),
            generation,
            request_key: Some(key.clone()),
            timeout_ms: 30000,
            invocation,
        },
    )?;
    Ok(stream)
}
fn key() -> io::Result<ipc::RequestKey> {
    let key =
        airship_engine::operations::RequestKey::generate(SystemClock.now()).map_err(io_error)?;
    Ok(ipc::RequestKey {
        random: key.random,
        issued_at: key.issued_at,
    })
}
fn accepted(stream: &mut UnixStream) -> io::Result<String> {
    match receive(stream)? {
        Message::Accepted { operation_id, .. } => Ok(operation_id.as_str().into()),
        message => Err(io_error(format!("expected accepted: {message:?}"))),
    }
}
fn reply(stream: &mut UnixStream) -> io::Result<Envelope> {
    loop {
        if let Message::Reply { envelope, .. } = receive(stream)? {
            return Ok(envelope);
        }
    }
}
fn tree(path: &Path) -> io::Result<Vec<(PathBuf, u32, Vec<u8>)>> {
    let mut snapshot = Vec::new();
    if !path.exists() {
        return Ok(snapshot);
    }
    let mut entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let metadata = fs::symlink_metadata(entry.path())?;
        let bytes = if metadata.is_file() && !entry.path().ends_with("state/control.sqlite3-shm") {
            fs::read(entry.path())?
        } else {
            Vec::new()
        };
        snapshot.push((entry.path(), metadata.mode(), bytes));
        if metadata.is_dir() {
            snapshot.extend(tree(&entry.path())?);
        }
    }
    Ok(snapshot)
}

fn stop_request(request_key: Option<ipc::RequestKey>, dry_run: bool) -> io::Result<UnixStream> {
    let (mut stream, generation) = connect()?;
    let mut invocation = invocation(CommandId::ServiceStop, json!({"operator":true}))?;
    invocation.options.insert("dry_run".into(), json!(dry_run));
    let request_key = request_key.map(|key| json!({"random":key.random,"issued_at":key.issued_at}));
    let bytes = serde_json::to_vec(&json!({
        "protocol":ipc::PROTOCOL, "kind":"request", "id":"stop", "generation":generation,
        "request_key":request_key, "timeout_ms":30000, "invocation":invocation,
    }))
    .map_err(io_error)?;
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(&bytes)?;
    Ok(stream)
}

fn stop(binary: &Path, service: &mut ChildGuard) -> io::Result<()> {
    require(
        cli(binary, &["service", "stop", "--operator"])?.ok,
        "service stop failed",
    )?;
    service.wait()?;
    require(
        !home()?.join("run/service.sock").exists(),
        "socket remained after shutdown",
    )
}

fn admission_suite(executable: &Path) -> io::Result<()> {
    let directory = executable
        .parent()
        .ok_or_else(|| io_error("binary parent missing"))?
        .join("deps");
    let mut candidates = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|name| name.starts_with("airship-") && !name.contains('.'))
            && entry.path().is_file()
            && entry.metadata()?.mode() & 0o111 != 0
            && fs::read_to_string(entry.path().with_extension("d"))?
                .contains("crates/airship/src/lib.rs")
        {
            candidates.push((entry.metadata()?.modified()?, entry.path()));
        }
    }
    candidates.sort();
    let (_, binary) = candidates
        .last()
        .ok_or_else(|| io_error("build airship library tests before test-service"))?;
    let fixture = Fixture::new(&[
        binary.clone(),
        PathBuf::from("/bin/sh"),
        PathBuf::from("/bin/bash"),
    ])?;
    let hook = fixture
        .root()
        .join("home/.airship/admission/framework-fixture/hook.sh");
    fs::create_dir_all(hook.parent().ok_or_else(|| io_error("hook parent"))?)?;
    fs::write(&hook, "#!/bin/sh\nprintf '%s' malformed\n")?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700))?;
    #[cfg(target_os = "macos")]
    let mut fixture = fixture;
    #[cfg(target_os = "macos")]
    fixture.allow_fixture_executable(&hook)?;
    fs::write(
        fixture.root().join("home/.airship/service-contained"),
        b"admission",
    )?;
    let status = fixture.run(
        binary.as_os_str(),
        &[
            "--ignored".into(),
            "--exact".into(),
            "service::tests::contained_admission_and_stale_launch".into(),
            "--nocapture".into(),
        ],
        Duration::from_secs(20),
    )?;
    if !status.success() {
        for log in fs::read_dir(fixture.root())? {
            let log = log?;
            if log.path().extension().is_some_and(|ext| ext == "log") {
                eprint!("{}", fs::read_to_string(log.path())?);
            }
        }
    }
    require(
        status.success(),
        "contained admission tests failed; evidence retained",
    )?;
    require(
        fixture
            .root()
            .join("home/.airship/service-tests.receipt")
            .is_file(),
        "contained admission receipt missing",
    )?;
    fixture.cleanup()
}

pub fn run_suite() -> io::Result<()> {
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "service guard missing",
    )?;
    let executable = std::env::current_exe()?.canonicalize()?;
    let binary = executable
        .parent()
        .ok_or_else(|| io_error("binary parent missing"))?
        .join("airship");
    require(binary.is_file(), "build airship before test-service")?;
    admission_suite(&executable)?;
    let fixture = Fixture::new(std::slice::from_ref(&binary))?;
    let receipt = fixture.root().join("service.receipt");
    #[cfg(target_os = "macos")]
    let result = fixture.run_measured(
        executable.as_os_str(),
        &[
            "service-scenario".into(),
            binary.into_os_string(),
            receipt.clone().into_os_string(),
        ],
        Duration::from_secs(90),
    )?;
    #[cfg(target_os = "macos")]
    let status = result.status;
    #[cfg(target_os = "linux")]
    let status = fixture.run(
        executable.as_os_str(),
        &[
            "service-scenario".into(),
            binary.into_os_string(),
            receipt.clone().into_os_string(),
        ],
        Duration::from_secs(90),
    )?;
    if !status.success() {
        #[cfg(target_os = "macos")]
        eprint!("{}", String::from_utf8_lossy(&result.stderr));
        for entry in fs::read_dir(fixture.root())? {
            let entry = entry?;
            if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "log")
            {
                eprint!("{}", fs::read_to_string(entry.path())?);
            }
        }
        return Err(io_error(format!(
            "service scenario failed; evidence retained at {}",
            fixture.root().display()
        )));
    }
    println!("{}", fs::read_to_string(receipt)?);
    fixture.cleanup()?;
    println!("{} service scenarios passed", std::env::consts::OS);
    Ok(())
}

pub fn scenario(args: &[String]) -> io::Result<()> {
    require(args.len() == 2, "invalid service scenario arguments")?;
    let binary = Path::new(&args[0]);
    let receipt = Path::new(&args[1]);
    let home = home()?;
    let root = home
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io_error("fixture root missing"))?;
    require(receipt.starts_with(root), "receipt escaped fixture")?;
    require(
        cli(binary, &["status", "--brief"])?
            .error
            .is_some_and(|error| error.code == "service_unavailable"),
        "absent service read did not fail",
    )?;
    for args in [
        vec!["help"],
        vec!["version"],
        vec!["commands"],
        vec!["schema", "whoami"],
    ] {
        require(cli(binary, &args)?.ok, "offline discovery failed")?;
    }
    let fresh_home = root.join("dry-home");
    let before = tree(root)?;
    let dry = capture(command(binary).env("AIRSHIP_HOME", &fresh_home).args([
        "service",
        "run",
        "--dry-run",
        "--json",
    ]))?;
    let dry: Envelope = serde_json::from_slice(&dry.stdout).map_err(io_error)?;
    require(
        dry.ok && dry.data["validated"] == true,
        "fresh run dry-run failed",
    )?;
    require(tree(root)? == before, "run dry-run changed fixture tree")?;
    let mut service = start(binary)?;
    require(
        fs::metadata(home.join("run/service.sock"))?.mode() & 0o777 == 0o600,
        "socket permissions wrong",
    )?;
    let socket_identity = fs::metadata(home.join("run/service.sock"))?.ino();
    let duplicate = cli(binary, &["service", "run"])?;
    require(!duplicate.ok, "second owner started")?;
    let alias = root.join("home-alias");
    symlink(&home, &alias)?;
    let output = capture(
        command(binary)
            .env("AIRSHIP_HOME", &alias)
            .args(["service", "run", "--json"]),
    )?;
    require(!output.status.success(), "symlinked second owner started")?;
    require(
        fs::metadata(home.join("run/service.sock"))?.ino() == socket_identity,
        "loser replaced live socket",
    )?;
    require(
        cli(binary, &["whoami"])?.data["caller"]["verified"] == true,
        "external caller unverified",
    )?;
    let before = tree(&home)?;
    require(
        cli(binary, &["service", "run", "--dry-run"])?
            .error
            .is_some_and(|failure| failure.code == "store_busy"),
        "run dry-run missed owner",
    )?;
    require(tree(&home)? == before, "busy run dry-run changed home")?;
    require(
        cli(binary, &["service", "stop", "--operator", "--dry-run"])?.ok,
        "stop CLI dry-run failed",
    )?;
    require(tree(&home)? == before, "stop CLI dry-run changed home")?;
    let mut direct = stop_request(Some(key()?), true)?;
    require(reply(&mut direct)?.ok, "stop IPC dry-run failed")?;
    require(tree(&home)? == before, "stop IPC dry-run changed home")?;
    for request_key in [
        None,
        Some(ipc::RequestKey {
            random: "bad".into(),
            issued_at: SystemClock.now(),
        }),
    ] {
        let mut direct = stop_request(request_key, false)?;
        let denied = match reply(&mut direct) {
            Ok(envelope) => envelope
                .error
                .is_some_and(|failure| failure.code == "invalid_value"),
            Err(_) => true,
        };
        require(denied, "stop accepted missing or malformed key")?;
    }
    require(
        cli(binary, &["status", "--brief"])?.ok,
        "dry-run or invalid stop shut down service",
    )?;
    require(
        fs::metadata(home.join("run/service.sock"))?.ino() == socket_identity,
        "dry-run replaced running socket",
    )?;
    let request_key = key()?;
    let mut dry = ask_with_options(&request_key, true)?;
    match receive(&mut dry)? {
        Message::Reply { envelope, .. } => require(
            envelope.ok && envelope.data["validated"] == true,
            "dry-run failed",
        )?,
        _ => return Err(io_error("dry-run accepted an operation")),
    }
    require(
        cli(binary, &["operation", "ls", "--state", "all"])?.data["operations"] == json!([]),
        "dry-run created an operation",
    )?;
    require(
        cli(binary, &["status"])?.data["hosts"][0]["decisions"] == json!([]),
        "dry-run created a decision",
    )?;
    let invalid = cli(
        binary,
        &[
            "ask",
            "--as",
            "sample",
            "--question",
            &"q".repeat(201),
            "--rec",
            "Keep it.",
            "--dry-run",
        ],
    )?;
    require(!invalid.ok, "dry-run skipped semantic validation")?;
    let mut stream = ask(&request_key)?;
    let operation = accepted(&mut stream)?;
    service.kill()?;
    drop(stream);
    service = start(binary)?;
    let mut retried = ask(&request_key)?;
    require(
        accepted(&mut retried)? == operation,
        "retry changed operation",
    )?;
    require(reply(&mut retried)?.ok, "retry failed")?;
    require(
        cli(binary, &["operation", "show", &operation])?.ok,
        "operation recovery failed",
    )?;
    let mut reused = stop_request(Some(request_key.clone()), false)?;
    require(
        reply(&mut reused)?
            .error
            .is_some_and(|failure| failure.code == "idempotency_conflict"),
        "stop reused an ask request key",
    )?;
    require(
        cli(binary, &["status", "--brief"])?.ok,
        "conflicting stop shut down service",
    )?;
    let listed = cli(binary, &["operation", "ls", "--state", "all"])?;
    require(
        listed.data["operations"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1),
        "duplicate operation after crash",
    )?;
    let status = cli(binary, &["status"])?;
    require(
        status.data["hosts"][0]["decisions"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1),
        "duplicate decision after crash",
    )?;
    let (mut subscription, _) = connect()?;
    send(
        &mut subscription,
        Message::Subscribe {
            id: "status".into(),
            view: json!({"command":"status"}),
            cursor: None,
        },
    )?;
    let concurrent_key = key()?;
    let mut concurrent = ask(&concurrent_key)?;
    let _ = accepted(&mut concurrent)?;
    require(reply(&mut concurrent)?.ok, "concurrent ask failed")?;
    let watermark = loop {
        match receive(&mut subscription)? {
            Message::SnapshotEnd { watermark, .. } => break watermark,
            Message::SnapshotBegin { .. } | Message::SnapshotChunk { .. } => {}
            message => return Err(io_error(format!("unexpected snapshot frame {message:?}"))),
        }
    };
    let (mut replay, _) = connect()?;
    send(
        &mut replay,
        Message::Subscribe {
            id: "replay".into(),
            view: json!({"command":"status"}),
            cursor: Some(ipc::Cursor {
                generation: watermark.generation.clone(),
                seq: 0,
            }),
        },
    )?;
    let replay_key = key()?;
    let mut racing = ask(&replay_key)?;
    let _ = accepted(&mut racing)?;
    require(reply(&mut racing)?.ok, "replay racing ask failed")?;
    let mut sequences = Vec::new();
    while sequences.len() < 6 {
        match receive(&mut replay)? {
            Message::Event { cursor, .. } => sequences.push(cursor.seq),
            Message::CaughtUp { .. } => {}
            message => return Err(io_error(format!("unexpected replay frame {message:?}"))),
        }
    }
    require(
        sequences == vec![1, 2, 3, 4, 5, 6],
        "replay/live handoff missing or duplicated a commit",
    )?;
    drop(subscription);
    drop(replay);
    let mut watcher = ChildGuard::spawn(
        command(binary)
            .args(["status", "--watch", "--interval", "2", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped()),
    )?;
    let stdout = watcher
        .child
        .stdout
        .take()
        .ok_or_else(|| io_error("watch stdout missing"))?;
    let (line_tx, line_rx) = mpsc::sync_channel(8);
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });
    let line = line_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(io_error)??;
    let frame: Value = serde_json::from_str(&line).map_err(io_error)?;
    require(
        frame["event"]["type"] == "host" && frame.get("ok").is_none(),
        "watch did not emit full public frame",
    )?;
    watcher
        .child
        .stdin
        .as_mut()
        .ok_or_else(|| io_error("watch stdin missing"))?
        .write_all(b"refresh\n")?;
    let refreshed: Value = serde_json::from_str(
        &line_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(io_error)??,
    )
    .map_err(io_error)?;
    require(
        refreshed["event"]["type"] == "host",
        "watch refresh missing",
    )?;
    drop(watcher.child.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let beat: Value = serde_json::from_str(
            &line_rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|failure| io_error(format!("watch after EOF: {failure}")))??,
        )
        .map_err(io_error)?;
        match beat["event"]["type"].as_str() {
            Some("host_beat") => break,
            Some("host") => require(
                beat["event"]["data"].is_object(),
                "invalid host update after EOF",
            )?,
            _ => return Err(io_error(format!("invalid watch frame after EOF: {beat}"))),
        }
    }
    require(watcher.child.try_wait()?.is_none(), "watch stopped on EOF")?;
    watcher.kill()?;
    let lost_receipt = root.join("lost.receipt");
    let mut lost = ChildGuard::spawn(
        command(&std::env::current_exe()?)
            .arg("service-lost")
            .arg(&lost_receipt),
    )?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !lost_receipt.exists() {
        require(Instant::now() < deadline, "lost client acceptance timeout")?;
        thread::sleep(Duration::from_millis(10));
    }
    lost.kill()?;
    let lost_operation = fs::read_to_string(lost_receipt)?;
    require(
        cli(binary, &["operation", "show", &lost_operation])?.ok,
        "fresh CLI could not recover lost response",
    )?;
    require(
        cli(binary, &["operation", "ls", "--state", "all"])?.data["operations"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == lost_operation)),
        "fresh CLI could not discover lost response",
    )?;
    for mode in ["show", "ls"] {
        let ready = root.join(format!("held-{mode}.ready"));
        let go = root.join(format!("held-{mode}.go"));
        let done = root.join(format!("held-{mode}.done"));
        let mut connector = ChildGuard::spawn(
            command(&std::env::current_exe()?)
                .arg("service-lost")
                .arg("connector")
                .arg(mode)
                .arg(&operation)
                .arg(&ready)
                .arg(&go)
                .arg(&done),
        )?;
        connector.wait()?;
        require(ready.exists(), "connector did not leave held socket")?;
        let pid: u32 = fs::read_to_string(&ready)?.parse().map_err(io_error)?;
        let holder = NativeProcessInspector.inspect(pid)?.identity;
        fs::write(&go, b"send")?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done.exists()
            || NativeProcessInspector
                .inspect(pid)
                .is_ok_and(|now| now.identity == holder)
        {
            require(
                Instant::now() < deadline,
                "held descriptor client teardown deadline",
            )?;
            thread::sleep(Duration::from_millis(10));
        }
        require(
            fs::read(&done)? == b"denied",
            "dead connector retained protected scope",
        )?;
    }
    let mut samples = Vec::new();
    for _ in 0..100 {
        let start = Instant::now();
        require(cli(binary, &["status", "--brief"])?.ok, "warm brief failed")?;
        samples.push(start.elapsed().as_micros());
    }
    samples.sort_unstable();
    let stop_key = key()?;
    let mut stopping = stop_request(Some(stop_key.clone()), false)?;
    let stop_operation = accepted(&mut stopping)?;
    drop(stopping);
    service.wait()?;
    service = start(binary)?;
    let recovered = cli(binary, &["operation", "show", &stop_operation])?;
    require(
        recovered.ok
            && recovered.data["operation"]["command"] == "service stop"
            && recovered.data["operation"]["result"]["stopped"] == true,
        "lost stop reply was not inspectable after restart",
    )?;
    let mut duplicate_stop = stop_request(Some(stop_key), false)?;
    require(
        accepted(&mut duplicate_stop)? == stop_operation,
        "stop retry changed operation",
    )?;
    require(reply(&mut duplicate_stop)?.ok, "stop retry failed")?;
    require(
        cli(binary, &["status", "--brief"])?.ok,
        "stop retry repeated shutdown",
    )?;
    stop(binary, &mut service)?;
    let before = tree(&home)?;
    require(
        cli(binary, &["service", "run", "--dry-run"])?.ok,
        "stopped run dry-run failed",
    )?;
    require(tree(&home)? == before, "stopped run dry-run changed home")?;
    let executable = std::env::current_exe()?;
    let ready = root.join("managed.ready");
    let done = root.join("managed.done");
    let mut managed = ChildGuard::spawn(
        command(&executable)
            .arg("service-managed")
            .arg(binary)
            .arg(&ready)
            .arg(&done),
    )?;
    let snapshot = NativeProcessInspector.inspect(managed.child.id())?;
    let paths = Paths::resolve(&home, snapshot.identity.uid).map_err(io_error)?;
    let writer = Writer::open(
        paths,
        "local".into(),
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )
    .map_err(io_error)?;
    let registered = LaunchRoot::from_managed(
        &ManagedRoot {
            process: snapshot.identity,
            unit_id: "unit-test".into(),
            launch_id: "launch-test".into(),
            restrictions: Restrictions::default(),
            known_descendants: Vec::new(),
        },
        snapshot.gid,
        SystemClock.now(),
    );
    require(
        matches!(
            block_on(writer.submit(DbRequest::RegisterLaunchRoot(registered))).map_err(io_error)?,
            DbReply::LaunchRootRegistered
        ),
        "offline launch registration failed",
    )?;
    drop(writer);
    let before = tree(&home)?;
    fs::write(&ready, b"startup")?;
    let startup_done = ready.with_extension("startup");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !startup_done.exists() {
        require(Instant::now() < deadline, "managed startup deadline")?;
        thread::sleep(Duration::from_millis(10));
    }
    require(
        tree(&home)? == before,
        "managed startup refusal changed home",
    )?;
    service = start(binary)?;
    fs::write(&ready, b"ready")?;
    managed.wait()?;
    require(
        fs::read_to_string(&done)? == "managed denied",
        "managed denial receipt missing",
    )?;
    stop(binary, &mut service)?;
    fs::write(
        receipt,
        format!(
            "{} contained service: offline discovery, ownership/symlink, crash retry, operation recovery, replay/live handoff, public watch refresh/EOF, managed startup denial, admission fingerprints, lifecycle dry-runs, dead connector protected reads, durable stop recovery passed; warm status --brief 100 samples p50={}us p95={}us (information only)",
            std::env::consts::OS,
            samples[49],
            samples[94]
        ),
    )
}

pub fn managed(args: &[String]) -> io::Result<()> {
    require(args.len() == 3, "invalid managed arguments")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !Path::new(&args[1]).exists() {
        require(
            Instant::now() < deadline,
            "managed fixture readiness timeout",
        )?;
        thread::sleep(Duration::from_millis(10));
    }
    let binary = Path::new(&args[0]);
    for args in [vec!["service", "run"], vec!["service", "run", "--dry-run"]] {
        let denied = cli(binary, &args)?;
        require(
            denied.error.is_some_and(|failure| {
                failure.code == "operator_only" || failure.code == "caller_unverified"
            }),
            "managed startup admitted",
        )?;
    }
    fs::write(Path::new(&args[1]).with_extension("startup"), b"denied")?;
    while fs::read(&args[1])? != b"ready" {
        require(
            Instant::now() < deadline,
            "managed running readiness timeout",
        )?;
        thread::sleep(Duration::from_millis(10));
    }
    let identity = cli(binary, &["whoami"])?;
    require(
        identity.data["caller"]["kind"] == "unit"
            && identity.data["may"]["answer"] == false
            && identity.data["may"]["change_permissions"] == false,
        "managed caller gained operator rights",
    )?;
    let output = capture(
        command(binary)
            .env_remove("AIRSHIP_UNIT")
            .env_remove("AIRSHIP_LAUNCH")
            .args([
                "answer",
                "d-000000000000",
                "--text",
                "test",
                "--operator",
                "--json",
            ]),
    )?;
    let denied: Envelope = serde_json::from_slice(&output.stdout).map_err(io_error)?;
    require(
        denied.error.is_some_and(|error| {
            error.code == "operator_only" || error.code == "caller_unverified"
        }),
        "managed answer reached dispatch",
    )?;
    let permission = cli(binary, &["host", "set", "local", "--permissions", "auto"])?;
    require(
        permission.error.is_some_and(|error| {
            error.code == "operator_only" || error.code == "caller_unverified"
        }),
        "managed permissions reached dispatch",
    )?;
    let (mut stream, generation) = connect()?;
    let forged = json!({"protocol":"airship-service/1","kind":"request","id":"forged", "generation":generation, "timeout_ms":30000, "caller":{"kind":"external"}, "invocation":{"command":"answer","arguments":{},"options":{}}});
    let bytes = serde_json::to_vec(&forged).map_err(io_error)?;
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(&bytes)?;
    require(receive(&mut stream).is_err(), "forged authority accepted")?;
    fs::write(&args[2], "managed denied")
}

pub fn lost(args: &[String]) -> io::Result<()> {
    if args.first().is_some_and(|arg| arg == "connector") {
        require(args.len() == 6, "invalid connector arguments")?;
        let (stream, generation) = connect()?;
        let input: std::os::fd::OwnedFd = stream.try_clone()?.into();
        let output: std::os::fd::OwnedFd = stream.into();
        let child = Command::new(std::env::current_exe()?)
            .arg("service-lost")
            .arg("held")
            .arg(&args[1])
            .arg(&args[2])
            .arg(&generation)
            .arg(&args[4])
            .arg(&args[5])
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(output))
            .stderr(Stdio::inherit())
            .spawn()?;
        fs::write(&args[3], child.id().to_string())?;
        return Ok(());
    }
    if args.first().is_some_and(|arg| arg == "held") {
        require(args.len() == 6, "invalid held arguments")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !Path::new(&args[4]).exists() {
            require(Instant::now() < deadline, "held descriptor trigger timeout")?;
            thread::sleep(Duration::from_millis(10));
        }
        let invocation = if args[1] == "show" {
            invocation(
                CommandId::OperationShow,
                json!({"operation_id":args[2], "operator":true}),
            )?
        } else {
            invocation(
                CommandId::OperationLs,
                json!({"state":"all", "operator":true}),
            )?
        };
        let mut output = io::stdout().lock();
        send(
            &mut output,
            Message::Request {
                secret_input: None,
                id: "held".into(),
                generation: args[3].clone(),
                request_key: None,
                timeout_ms: 30000,
                invocation,
            },
        )?;
        output.flush()?;
        let denied = match receive(&mut io::stdin().lock()) {
            Ok(Message::Reply { envelope, .. }) => envelope
                .error
                .is_some_and(|failure| failure.code == "caller_unverified"),
            Err(_) => true,
            _ => false,
        };
        require(denied, "dead connector returned protected payload")?;
        return fs::write(&args[5], b"denied");
    }
    require(args.len() == 1, "invalid lost client arguments")?;
    let mut stream = ask(&key()?)?;
    let operation = accepted(&mut stream)?;
    fs::write(&args[0], operation)?;
    thread::sleep(Duration::from_secs(10));
    Err(io_error("lost client was not terminated"))
}
