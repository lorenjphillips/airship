mod recovery;

use super::{Options, executable, percentile};
use airship_engine::{
    decisions::DecisionLimits,
    host::process::{NativeProcessInspector, ProcessInspector},
    paths::Paths,
    storage::{DbReply, DbRequest, SystemClock, Writer},
    transport::inventory::{Reply, Request},
};
use airship_protocol::ipc::{self, Message, Record};
use nix::sys::time::TimeValLike;
use ownership::OwnedChild;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::{self, Read, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use xtask::process_ownership as ownership;
use xtask::safety::Fixture;

fn require(condition: bool, message: impl std::fmt::Display) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message.to_string()))
    }
}

pub(super) fn environment() -> io::Result<()> {
    println!(
        "{}",
        serde_json::to_string(&std::env::vars().collect::<BTreeMap<_, _>>())?
    );
    Ok(())
}

fn workspace_payload() -> Vec<u8> {
    (0..1024 * 1024).map(|index| (index % 251) as u8).collect()
}

fn shell(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"))
}

struct FixtureProcesses(Vec<airship_engine::host::process::ProcessIdentity>);

impl FixtureProcesses {
    fn record(&mut self, root: &Path, parent: u32) -> io::Result<()> {
        for name in ["service-0.pid", "service-1.pid", "tmux-0.pid", "tmux-1.pid"] {
            let path = root.join(name);
            if !path.is_file() {
                continue;
            }
            let pid: u32 = fs::read_to_string(path)?
                .parse()
                .map_err(io::Error::other)?;
            if self.0.iter().any(|identity| identity.pid == pid) {
                continue;
            }
            if let Ok(process) = NativeProcessInspector.inspect(pid) {
                require(
                    process.parent_pid == parent,
                    "fixture process is not a worker child",
                )?;
                self.0.push(process.identity);
            }
        }
        Ok(())
    }
}
impl Drop for FixtureProcesses {
    fn drop(&mut self) {
        for identity in &self.0 {
            if NativeProcessInspector
                .inspect(identity.pid)
                .is_ok_and(|current| current.identity == *identity)
            {
                let result = Command::new("/bin/kill")
                    .args(["-KILL", &identity.pid.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                if !result.is_ok_and(|status| status.success()) {
                    eprintln!("fixture PID {} cleanup failed", identity.pid);
                }
            }
        }
    }
}

pub(super) fn run(options: &Options, binary: &Path, workspace: &Path) -> io::Result<()> {
    let xtask = std::env::current_exe()?.canonicalize()?;
    let tmux = executable(OsStr::new("tmux"))?;
    let mut fixture = Fixture::new(&[
        binary.into(),
        xtask.clone(),
        tmux.clone(),
        "/bin/sh".into(),
        "/bin/bash".into(),
        "/usr/bin/env".into(),
        "/bin/sleep".into(),
        "/bin/cat".into(),
        "/usr/sbin/lsof".into(),
        "/usr/sbin/sysctl".into(),
        "/usr/bin/memory_pressure".into(),
    ])?;
    let pinned = fixture.root().join("airship-release");
    fs::copy(binary, &pinned)?;
    fs::set_permissions(&pinned, fs::Permissions::from_mode(0o700))?;
    fixture.allow_fixture_executable(&pinned)?;
    let binary_digest = airship_engine::operations::hash(&fs::read(&pinned)?);
    let binary = pinned.as_path();
    let wrapper = fixture.root().join("bin/tmux");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\ncase \"$*\" in *peer*new-session*|*peer*respawn-pane*) if test -f {}; then exit 42; fi;; esac\nexec {} -N \"$@\"\n",
            shell(&fixture.root().join("tmux-calls.log")),
            shell(&fixture.root().join("fail-destination-start")),
            shell(&tmux)
        ),
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
    fixture.allow_fixture_executable(&wrapper)?;
    symlink(&xtask, fixture.root().join("bin/ssh"))?;
    symlink("/bin/sh", fixture.root().join("bin/sh"))?;
    if options.case == "move-recovery" {
        for runtime in ["claude", "codex"] {
            let shim = fixture.root().join("bin").join(runtime);
            let help = if runtime == "claude" {
                "--permission-mode --permission-prompts --resume --session-id"
            } else {
                "--config --sandbox --ask-for-approval --cd resume"
            };
            fs::write(
                &shim,
                format!(
                    "#!/bin/sh\ncase \"$*\" in '--version') printf '%s\\n' '{} 9.9.9'; exit 0;; '--help'|'login --help') printf '%s\\n' {}; exit 0;; 'auth status --json') printf '%s\\n' '{{\"loggedIn\":true}}'; exit 0;; 'login status') printf '%s\\n' 'Logged in using ChatGPT'; exit 0;; 'debug models') printf '%s\\n' '{{\"models\":[]}}'; exit 0;; esac\ncase \"$HOME\" in *peer) if test -f {}; then exec {} _stub-tui --emulate {} \"$@\" -- '@dialog trust'; fi;; esac\nexec {} _stub-tui --emulate {} \"$@\"\n",
                    runtime,
                    shell(Path::new(help)),
                    shell(&fixture.root().join("destination-trust")),
                    shell(binary),
                    runtime,
                    shell(binary),
                    runtime
                ),
            )?;
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
            fixture.allow_fixture_executable(&shim)?;
        }
    }
    let probe = fixture.run_measured(
        xtask.as_os_str(),
        &["bench".into(), "--environment".into()],
        Duration::from_secs(5),
    )?;
    require(
        probe.status.success(),
        "benchmark containment environment probe failed",
    )?;
    let environment: BTreeMap<String, String> = serde_json::from_slice(&probe.stdout)?;
    let profiles = fs::read_dir(fixture.root())?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "sb"))
        .collect::<Vec<_>>();
    require(
        profiles.len() == 1,
        "benchmark containment profile ambiguous",
    )?;
    let profile = fixture.root().join("bench.sb");
    fs::write(
        &profile,
        format!(
            "{}\n(allow file-write* (literal \"/dev/null\"))\n(allow signal (target same-sandbox))\n(allow mach-lookup (global-name \"com.apple.FSEvents\"))\n",
            fs::read_to_string(&profiles[0])?
        ),
    )?;
    let seconds =
        options
            .seconds
            .unwrap_or(if matches!(options.case.as_str(), "idle" | "idle-one") {
                600
            } else {
                90
            });
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .arg("-f")
        .arg(profile)
        .arg(&xtask)
        .args(["bench", "--worker"])
        .arg(binary)
        .arg(&tmux)
        .arg(&options.case)
        .arg(options.samples.to_string())
        .arg(options.warmup.to_string())
        .arg(seconds.to_string())
        .env_clear()
        .envs(environment)
        .env("SHELL", "/bin/sh")
        .current_dir(fixture.root())
        .stdin(Stdio::null())
        .stdout(fs::File::create(fixture.root().join("bench.stdout"))?)
        .stderr(fs::File::create(fixture.root().join("bench.stderr"))?);
    eprintln!(
        "bench {}: disposable evidence {}",
        options.case,
        fixture.root().display()
    );
    let mut worker = OwnedChild::spawn(&mut command)?;
    let pid = worker.child.id();
    let mut processes = FixtureProcesses(Vec::new());
    fs::write(fixture.root().join("worker.pid"), pid.to_string())?;
    let deadline = Instant::now()
        + Duration::from_secs(match options.case.as_str() {
            "idle" | "idle-one" => 660,
            "slow-subscriber" => 120,
            _ => 600,
        });
    loop {
        processes.record(fixture.root(), pid)?;
        if worker.child.try_wait()?.is_some() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "benchmark group deadline; evidence {}",
                    fixture.root().display()
                ),
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
    let status = worker.wait(Duration::from_secs(1))?;
    eprint!(
        "{}",
        fs::read_to_string(fixture.root().join("bench.stderr"))?
    );
    require(
        status.success(),
        format!("benchmark failed; evidence {}", fixture.root().display()),
    )?;
    let mut report: Value = serde_json::from_slice(&fs::read(fixture.root().join("report.json"))?)?;
    let commit = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(workspace)
        .stdin(Stdio::null())
        .output()?;
    require(
        commit.status.success(),
        "benchmark source revision unavailable",
    )?;
    report["source_commit"] = json!(String::from_utf8_lossy(&commit.stdout).trim());
    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(workspace)
        .stdin(Stdio::null())
        .output()?;
    require(
        dirty.status.success(),
        "benchmark worktree status unavailable",
    )?;
    report["workspace_dirty"] = json!(!dirty.stdout.is_empty());
    report["binary_sha256"] = json!(binary_digest);
    report["binary_origin"] = json!(if options.binary.is_some() {
        "provided-build-profile-unverified"
    } else {
        "cargo-release"
    });
    report["platform"] = json!(std::env::consts::OS);
    report["arch"] = json!(std::env::consts::ARCH);
    report["method"] = json!({"containment":"inherited macOS sandbox; disposable HOME and explicit sockets; service-manager guard enabled", "terminal":"private foreground tmux server; synthetic native stub runtimes", "clock":"monotonic Instant", "percentiles":"linear interpolation at (n-1)*q", "cli":"spawn through reap and JSON decoding; 50 us polling; fresh process per request", "resources":"Darwin per-process rusage; CPU and wakeup deltas; live RSS and descriptor count", "cache":"warm filesystem; no cache purge", "supervisors":"tmux terminal path; native supervisor not enabled", "remote":"two disposable same-host services; contained SSH stdio fixture; production mutually authenticated bridge; no physical LAN claim"});
    if options.case == "move-recovery" {
        report["method"]["terminal"] = json!(
            "synthetic runtime executables through production Claude and Codex adapters on distinct account homes"
        );
    }
    let retain = report["remote"]["moves"]["complete"] == false;
    if retain {
        report["fixture_evidence"] = json!(fixture.root());
    }
    let text = format!("{}\n", serde_json::to_string_pretty(&report)?);
    if let Some(path) = &options.json {
        fs::write(path, text)?;
    } else {
        print!("{text}");
    }
    if retain { Ok(()) } else { fixture.cleanup() }
}

struct Host {
    home: PathBuf,
    socket: PathBuf,
    service: Option<OwnedChild>,
    server: Option<OwnedChild>,
}

struct Bench {
    root: PathBuf,
    binary: PathBuf,
    tmux: PathBuf,
    hosts: Vec<Host>,
    serial: usize,
    cli_metrics: Vec<Value>,
    subscription_retries: std::cell::Cell<usize>,
}

fn wait(
    mut condition: impl FnMut() -> io::Result<bool>,
    timeout: Duration,
    label: &str,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if condition()? {
            return Ok(());
        }
        require(
            Instant::now() < deadline,
            format!("benchmark deadline: {label}"),
        )?;
        thread::sleep(Duration::from_millis(2));
    }
}

impl Bench {
    fn host_environment(&self, command: &mut Command, host: usize) -> io::Result<()> {
        let user_home = self.hosts[host]
            .home
            .parent()
            .ok_or_else(|| io::Error::other("fixture HOME missing"))?;
        command
            .env("HOME", user_home)
            .env("USER", if host == 0 { "fixture-a" } else { "fixture-b" })
            .env("LOGNAME", if host == 0 { "fixture-a" } else { "fixture-b" })
            .env("CODEX_HOME", user_home.join(".codex"))
            .env("CLAUDE_CONFIG_DIR", user_home.join(".claude"));
        Ok(())
    }

    fn cli(&mut self, host: usize, args: &[&str]) -> io::Result<(Value, f64)> {
        self.serial += 1;
        let out = self.root.join(format!("cli-{}.stdout", self.serial));
        let err = out.with_extension("stderr");
        let mut command = Command::new(&self.binary);
        command
            .args(args)
            .arg("--json")
            .env("AIRSHIP_HOME", &self.hosts[host].home)
            .env(
                "HOME",
                self.hosts[host]
                    .home
                    .parent()
                    .ok_or_else(|| io::Error::other("fixture HOME missing"))?,
            )
            .env(
                "AIRSHIP_SERVICE_SOCKET",
                self.hosts[host].home.join("run/service.sock"),
            )
            .env("AIRSHIP_TMUX_SOCKET", &self.hosts[host].socket)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&out)?)
            .stderr(fs::File::create(&err)?);
        self.host_environment(&mut command, host)?;
        use nix::sys::resource::{UsageWho, getrusage};
        let cpu_before = getrusage(UsageWho::RUSAGE_CHILDREN).map_err(io::Error::other)?;
        let began = Instant::now();
        let mut child = command.spawn()?;
        let deadline = began + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill()?;
                child.wait()?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("CLI deadline: {args:?}"),
                ));
            }
            thread::sleep(Duration::from_micros(50));
        };
        let bytes = fs::read(&out)?;
        let envelope: Value = serde_json::from_slice(&bytes).map_err(|failure| {
            io::Error::other(format!(
                "{failure}: {args:?}: {}: {}",
                String::from_utf8_lossy(&bytes),
                fs::read_to_string(&err).unwrap_or_default()
            ))
        })?;
        let elapsed = began.elapsed().as_secs_f64() * 1000.0;
        let cpu_after = getrusage(UsageWho::RUSAGE_CHILDREN).map_err(io::Error::other)?;
        self.cli_metrics.push(json!({"argv":args,"wall_ms":elapsed,
            "user_cpu_us":cpu_after.user_time().num_microseconds()-cpu_before.user_time().num_microseconds(),
            "system_cpu_us":cpu_after.system_time().num_microseconds()-cpu_before.system_time().num_microseconds(),
            "children_max_rss_high_water_bytes":cpu_after.max_rss(),"direct_children":1,"fds_at_exit":null}));
        require(
            status.success() && envelope["ok"] == true,
            format!("CLI {args:?}: {envelope}; {}", fs::read_to_string(&err)?),
        )?;
        Ok((envelope["data"].clone(), elapsed))
    }

    fn start_host(&mut self, host: usize) -> io::Result<()> {
        let home = self.hosts[host].home.clone();
        self.cli(host, &["init", "--no-scheduler"])?;
        let config = self.root.join(format!("tmux-{host}.conf"));
        fs::write(
            &config,
            "set -g default-shell /bin/sh\nset -g exit-empty off\n",
        )?;
        let mut server = Command::new(&self.tmux);
        server
            .arg("-S")
            .arg(&self.hosts[host].socket)
            .args(["-D", "-f"])
            .arg(config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(
                self.root.join(format!("tmux-{host}.stderr")),
            )?);
        self.host_environment(&mut server, host)?;
        self.hosts[host].server = Some(OwnedChild::spawn(&mut server)?);
        fs::write(
            self.root.join(format!("tmux-{host}.pid")),
            self.hosts[host]
                .server
                .as_ref()
                .ok_or_else(|| io::Error::other("server PID missing"))?
                .child
                .id()
                .to_string(),
        )?;
        wait(
            || Ok(self.hosts[host].socket.exists()),
            Duration::from_secs(10),
            "tmux readiness",
        )?;
        let mut service = Command::new(&self.binary);
        service
            .args(["service", "run", "--json"])
            .env("AIRSHIP_HOME", &home)
            .env(
                "HOME",
                home.parent()
                    .ok_or_else(|| io::Error::other("fixture HOME missing"))?,
            )
            .env("AIRSHIP_SERVICE_SOCKET", home.join("run/service.sock"))
            .env("AIRSHIP_TMUX_SOCKET", &self.hosts[host].socket)
            .stdin(Stdio::null())
            .stdout(fs::File::create(
                self.root.join(format!("service-{host}.stdout")),
            )?)
            .stderr(fs::File::create(
                self.root.join(format!("service-{host}.stderr")),
            )?);
        self.host_environment(&mut service, host)?;
        self.hosts[host].service = Some(OwnedChild::spawn(&mut service)?);
        fs::write(
            self.root.join(format!("service-{host}.pid")),
            self.hosts[host]
                .service
                .as_ref()
                .ok_or_else(|| io::Error::other("service PID missing"))?
                .child
                .id()
                .to_string(),
        )?;
        wait(
            || {
                if let Some(service) = self.hosts[host].service.as_mut() {
                    require(
                        service.child.try_wait()?.is_none(),
                        format!(
                            "service exited: {}",
                            fs::read_to_string(self.root.join(format!("service-{host}.stderr")))?
                        ),
                    )?;
                }
                Ok(home.join("run/bridge.sock").exists())
            },
            Duration::from_secs(15),
            "service readiness",
        )
    }

    fn units(&mut self, count: usize) -> io::Result<Vec<Value>> {
        let workspace = self.root.join("workspace");
        fs::create_dir_all(&workspace)?;
        fs::write(workspace.join("payload.bin"), workspace_payload())?;
        for index in 0..count {
            let name = format!("bench-{index:03}");
            let session = format!("87654321-4321-4321-8321-{index:012}");
            self.cli(
                0,
                &[
                    "start",
                    &name,
                    "--runtime",
                    "stub",
                    "--idle",
                    "--resume",
                    &session,
                    "--cwd",
                    workspace
                        .to_str()
                        .ok_or_else(|| io::Error::other("workspace path"))?,
                ],
            )?;
        }
        let mut units = Vec::new();
        wait(
            || {
                let data = self.cli(0, &["ls"])?.0;
                units = data["units"]
                    .as_array()
                    .cloned()
                    .ok_or_else(|| io::Error::other(format!("ls units missing: {data}")))?;
                let ready = units.len() == count
                    && units.iter().all(|unit| {
                        unit["activity"] == "idle" && unit["observation_complete"] == true
                    });
                if !ready {
                    eprintln!(
                        "bench waiting: {}/{} idle complete",
                        units
                            .iter()
                            .filter(|unit| unit["activity"] == "idle"
                                && unit["observation_complete"] == true)
                            .count(),
                        count
                    );
                }
                Ok(ready)
            },
            Duration::from_secs(180),
            "all synthetic units idle with complete observations",
        )?;
        Ok(units)
    }

    fn footprint(&self) -> io::Result<Value> {
        let mut components = Vec::new();
        for (index, host) in self.hosts.iter().enumerate() {
            for (kind, process) in [("service", &host.service), ("tmux", &host.server)] {
                if let Some(process) = process {
                    let mut usage = resources(process.child.id())?;
                    usage["component"] = json!(kind);
                    usage["host_index"] = json!(index);
                    components.push(usage);
                }
            }
            let database = self.database(index)?;
            let mut query = database.prepare("SELECT r.pid FROM launch_roots r JOIN units u ON u.launch_id=r.launch_id WHERE u.closed IS NULL AND u.phase='live'").map_err(io::Error::other)?;
            for pid in query
                .query_map([], |row| row.get::<_, u32>(0))
                .map_err(io::Error::other)?
            {
                let mut usage = resources(pid.map_err(io::Error::other)?)?;
                usage["component"] = json!("synthetic-runtime");
                usage["host_index"] = json!(index);
                components.push(usage);
            }
        }
        Ok(
            json!({"rss_bytes":components.iter().filter_map(|v|v["rss_bytes"].as_u64()).sum::<u64>(), "airship_rss_bytes":components.iter().filter(|v|v["component"]!="synthetic-runtime").filter_map(|v|v["rss_bytes"].as_u64()).sum::<u64>(), "synthetic_runtime_rss_bytes":components.iter().filter(|v|v["component"]=="synthetic-runtime").filter_map(|v|v["rss_bytes"].as_u64()).sum::<u64>(), "process_count":components.len(), "components":components}),
        )
    }

    fn database(&self, host: usize) -> io::Result<rusqlite::Connection> {
        let connection = rusqlite::Connection::open_with_flags(
            self.hosts[host].home.join("state/control.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(io::Error::other)?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        Ok(connection)
    }

    fn subscribe(&self, host: usize) -> io::Result<UnixStream> {
        self.subscribe_snapshot(host).map(|(stream, _)| stream)
    }
    fn subscribe_snapshot(&self, host: usize) -> io::Result<(UnixStream, Value)> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let attempt = (|| -> io::Result<Option<(UnixStream, Value)>> {
                let mut stream =
                    UnixStream::connect(self.hosts[host].home.join("run/service.sock"))?;
                stream.set_read_timeout(Some(Duration::from_secs(30)))?;
                stream.set_write_timeout(Some(Duration::from_secs(2)))?;
                send(
                    &mut stream,
                    Message::Hello {
                        supported_minor: vec![0],
                        host_id: "bench-client".into(),
                        generation: String::new(),
                        capabilities: vec![],
                        limits: json!({}),
                    },
                )?;
                require(
                    matches!(receive(&mut stream)?, Message::Hello { .. }),
                    "subscriber handshake missing",
                )?;
                send(
                    &mut stream,
                    Message::Subscribe {
                        id: "bench".into(),
                        view: json!({"command":"status"}),
                        cursor: None,
                    },
                )?;
                let mut snapshot = Value::Null;
                loop {
                    match receive(&mut stream)? {
                        Message::SnapshotChunk { data, .. } => snapshot = data,
                        Message::CaughtUp { .. } | Message::SnapshotEnd { .. } => {
                            return Ok(Some((stream, snapshot)));
                        }
                        Message::ResyncRequired { .. } => return Ok(None),
                        _ => {}
                    }
                }
            })();
            match attempt {
                Ok(Some(snapshot)) => return Ok(snapshot),
                Ok(None) => {}
                Err(error) if closed_stream(&error) => {}
                Err(error) => return Err(error),
            }
            self.subscription_retries
                .set(self.subscription_retries.get() + 1);
            require(
                Instant::now() < deadline,
                "subscription snapshot repeatedly invalidated for 30 seconds",
            )?;
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn publication(&self, stream: &mut UnixStream, reconnects: &mut usize) -> io::Result<Value> {
        match receive(stream) {
            Ok(Message::Event { data, .. }) => return Ok(data),
            Ok(Message::ResyncRequired { .. }) => {}
            Ok(_) => return Ok(Value::Null),
            Err(error) if closed_stream(&error) => {}
            Err(error) => return Err(error),
        }
        let (replacement, data) = self.subscribe_snapshot(0)?;
        *stream = replacement;
        *reconnects += 1;
        Ok(data)
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        for host in &mut self.hosts {
            host.service.take();
            host.server.take();
        }
    }
}

fn closed_stream(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
    )
}

fn keepalive(stream: &mut UnixStream) -> io::Result<()> {
    send(
        stream,
        Message::Subscribe {
            id: "bench".into(),
            view: json!({"command":"status","refresh":true}),
            cursor: None,
        },
    )
}

fn send(stream: &mut UnixStream, message: Message) -> io::Result<()> {
    stream.write_all(&ipc::encode(&Record::new(message)).map_err(io::Error::other)?)
}
fn receive(stream: &mut UnixStream) -> io::Result<Message> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    require(
        length > 0 && length <= ipc::MAX_FRAME_LEN,
        "benchmark frame length invalid",
    )?;
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    Ok(ipc::decode_payload(&bytes)
        .map_err(io::Error::other)?
        .message)
}

fn stats(values: &[f64], budget: Option<f64>) -> Value {
    let mut sorted = values.to_vec();
    let p95 = percentile(&mut sorted, 0.95);
    json!({"samples":values,"p50":percentile(&mut sorted,0.5),"p95":p95,"p99":percentile(&mut sorted,0.99),"budget":budget,"within_budget":budget.map(|limit| p95 <= limit)})
}

fn cpu_counter_ns(ticks: u64, frequency: u64) -> io::Result<u64> {
    require(frequency > 0, "invalid CPU counter frequency")?;
    u64::try_from(u128::from(ticks) * 1000000000 / u128::from(frequency)).map_err(io::Error::other)
}

fn cpu_frequency() -> io::Result<u64> {
    static FREQUENCY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    if let Some(frequency) = FREQUENCY.get() {
        return Ok(*frequency);
    }
    let mut command = Command::new("/usr/sbin/sysctl");
    command
        .args(["-n", "hw.tbfrequency"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = OwnedChild::spawn(&mut command)?;
    require(
        child.wait(Duration::from_secs(2))?.success(),
        "CPU counter frequency unavailable",
    )?;
    let mut output = String::new();
    child
        .child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("frequency stdout missing"))?
        .read_to_string(&mut output)?;
    let frequency = output.trim().parse::<u64>().map_err(io::Error::other)?;
    require(frequency > 0, "invalid CPU counter frequency")?;
    let _ = FREQUENCY.set(frequency);
    Ok(frequency)
}

fn resources(pid: u32) -> io::Result<Value> {
    use libproc::{
        file_info::ListFDs,
        pid_rusage::{RUsageInfoV2, pidrusage},
        proc_pid::listpidinfo,
    };
    let pid = i32::try_from(pid).map_err(io::Error::other)?;
    let usage = pidrusage::<RUsageInfoV2>(pid)
        .map_err(|error| io::Error::other(format!("resource counters for PID {pid}: {error}")))?;
    let frequency = cpu_frequency()?;
    let fds = listpidinfo::<ListFDs>(pid, 4096)
        .map_err(|error| io::Error::other(format!("descriptor counters for PID {pid}: {error}")))?
        .len();
    Ok(
        json!({"pid":pid,"cpu_timebase_hz":frequency,"user_cpu_ticks":usage.ri_user_time,"system_cpu_ticks":usage.ri_system_time,"child_cpu_ticks":usage.ri_child_user_time+usage.ri_child_system_time,"user_cpu_ns":cpu_counter_ns(usage.ri_user_time,frequency)?,"system_cpu_ns":cpu_counter_ns(usage.ri_system_time,frequency)?,"child_cpu_ns":cpu_counter_ns(usage.ri_child_user_time+usage.ri_child_system_time,frequency)?,"rss_bytes":usage.ri_resident_size,"idle_wakeups":usage.ri_pkg_idle_wkups,"interrupt_wakeups":usage.ri_interrupt_wkups,"fds":fds}),
    )
}

fn enrollment(
    home: &Path,
    host: &str,
) -> io::Result<(Writer, airship_engine::transport::Enrollment)> {
    let uid = NativeProcessInspector
        .inspect(std::process::id())?
        .identity
        .uid;
    let writer = Writer::open(
        Paths::resolve(home, uid).map_err(io::Error::other)?,
        host.into(),
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )
    .map_err(io::Error::other)?;
    let DbReply::Transport(Reply::Identity(identity)) = writer
        .submit_blocking(DbRequest::Transport(Request::InitializeIdentity))
        .map_err(io::Error::other)?
    else {
        return Err(io::Error::other("fixture identity missing"));
    };
    Ok((writer, identity))
}

pub(super) fn worker(args: &[String]) -> io::Result<()> {
    require(
        args.len() == 6 && std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "benchmark worker arguments or service guard invalid",
    )?;
    let root = std::env::current_dir()?.canonicalize()?;
    require(
        root.parent() == Some(Path::new("/private/tmp"))
            && root
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-")),
        "benchmark worker requires disposable containment root",
    )?;
    let case = &args[2];
    let samples: usize = args[3].parse().map_err(io::Error::other)?;
    let warmup: usize = args[4].parse().map_err(io::Error::other)?;
    let seconds: u64 = args[5].parse().map_err(io::Error::other)?;
    require(
        (1..=10000).contains(&samples) && warmup <= 10000 && (1..=600).contains(&seconds),
        "invalid worker sample bounds",
    )?;
    let mut bench = Bench {
        root: root.clone(),
        binary: args[0].clone().into(),
        tmux: args[1].clone().into(),
        hosts: Vec::new(),
        serial: 0,
        cli_metrics: Vec::new(),
        subscription_retries: std::cell::Cell::new(0),
    };
    for (index, host) in ["box-a", "box-b"]
        .iter()
        .take(if matches!(case.as_str(), "remote" | "move-recovery") {
            2
        } else {
            1
        })
        .enumerate()
    {
        let home = if index == 0 {
            root.join("home/.airship")
        } else {
            root.join("peer/.airship")
        };
        fs::create_dir_all(&home)?;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
        if case == "move-recovery" {
            for name in [".claude", ".codex"] {
                let runtime = home
                    .parent()
                    .ok_or_else(|| io::Error::other("fixture user home"))?
                    .join(name);
                fs::create_dir_all(&runtime)?;
                fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
            }
        }
        let hosts = if matches!(case.as_str(), "remote" | "move-recovery") {
            json!({"box-a":{"slots":128,"heavy_slots":128,"ssh":"box-a","airship_home":root.join("home/.airship")},"box-b":{"slots":128,"heavy_slots":128,"ssh":"box-b","airship_home":root.join("peer/.airship")}})
        } else {
            json!({"box-a":{"slots":128,"heavy_slots":128}})
        };
        fs::write(
            home.join("config.json"),
            json!({"self":host,"framework":"none","hosts":hosts,"tmux":{"watch":[]}}).to_string(),
        )?;
        let socket = home.join("run/tmux.sock");
        bench.hosts.push(Host {
            home,
            socket,
            service: None,
            server: None,
        });
    }
    if matches!(case.as_str(), "remote" | "move-recovery") {
        let (a, ea) = enrollment(&bench.hosts[0].home, "box-a")?;
        let (b, eb) = enrollment(&bench.hosts[1].home, "box-b")?;
        a.submit_blocking(DbRequest::Transport(Request::Enroll(eb)))
            .map_err(io::Error::other)?;
        b.submit_blocking(DbRequest::Transport(Request::Enroll(ea)))
            .map_err(io::Error::other)?;
        drop(a);
        drop(b);
        fs::write(
            root.join("cluster.json"),
            json!({"box-a":bench.hosts[0].home,"box-b":bench.hosts[1].home}).to_string(),
        )?;
        for host in &bench.hosts {
            fs::create_dir_all(host.home.join("bin"))?;
            symlink(&bench.binary, host.home.join("bin/airship"))?;
        }
    }
    for index in 0..bench.hosts.len() {
        bench.start_host(index)?;
    }
    if matches!(case.as_str(), "remote" | "move-recovery") {
        airship_engine::moves::session::directory(
            &bench.hosts[1].home,
            Path::new("units/bench-000/runtime"),
        )
        .map_err(io::Error::other)?;
    }
    let service_pid = bench.hosts[0]
        .service
        .as_ref()
        .ok_or_else(|| io::Error::other("service PID"))?
        .child
        .id();
    let empty = resources(service_pid)?;
    let units = bench.units(if matches!(case.as_str(), "move-recovery" | "idle-one") {
        1
    } else {
        100
    })?;
    eprintln!("bench {case}: fixture ready");
    let mut report = json!({"profile":"gate0","case":case,"samples":samples,"warmup":warmup,"preheats":3,"empty_service":empty,"idle_service":resources(service_pid)?,"units":units.len()});
    if case == "move-recovery" {
        report["profile"] = json!("functional-move-recovery");
        report["preheats"] = json!(0);
    }
    report["service_rss_budgets"] = json!({"empty_bytes":67108864,"idle_100_bytes":134217728,
        "empty_within_budget":empty["rss_bytes"].as_u64().is_some_and(|rss|rss<=67108864),
        "idle_within_budget":resources(service_pid)?["rss_bytes"].as_u64().is_some_and(|rss|rss<=134217728)});
    match case.as_str() {
        "status-100" => {
            let mut timings = Vec::new();
            for index in 0..(3 + warmup + samples) {
                let (data, elapsed) = bench.cli(0, &["status", "--host", "box-a"])?;
                require(
                    data["hosts"][0]["units"]
                        .as_array()
                        .is_some_and(|units| units.len() == 100),
                    format!("status omitted units: {data}"),
                )?;
                if index >= 3 + warmup {
                    timings.push(elapsed);
                }
            }
            report["wall_ms"] = stats(&timings, Some(25.0));
            let mut frames = Vec::new();
            for index in 0..(3 + warmup + samples) {
                let elapsed = first_watch_frame(&mut bench)?;
                if index >= 3 + warmup {
                    frames.push(elapsed);
                }
            }
            report["watch_first_frame_ms"] = stats(&frames, Some(25.0));
        }
        "observation" => {
            report["publication_ms"] = observation(&mut bench, samples, warmup)?;
        }
        "idle" | "idle-one" => {
            report["idle"] = idle(&mut bench, seconds)?;
        }
        "slow-subscriber" => {
            report["slow_subscriber"] = slow(&mut bench, seconds)?;
        }
        "remote" => {
            report["remote"] = remote(&mut bench, samples, warmup)?;
        }
        "move-recovery" => {
            report["recovery"] = recovery::run(&mut bench)?;
        }
        _ => return Err(io::Error::other("unsupported service benchmark")),
    }
    report["subscription_snapshot_retries"] = json!(bench.subscription_retries.get());
    report["cli_invocations"] = json!(bench.cli_metrics);
    report["components_after"] = bench.footprint()?;
    eprintln!("bench {case}: measurements complete");
    fs::write(
        root.join("report.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    Ok(())
}

fn first_watch_frame(bench: &mut Bench) -> io::Result<f64> {
    bench.serial += 1;
    let out = bench.root.join(format!("watch-{}.jsonl", bench.serial));
    let err = out.with_extension("stderr");
    let mut command = Command::new(&bench.binary);
    command
        .args(["status", "--watch", "--json"])
        .env("AIRSHIP_HOME", &bench.hosts[0].home)
        .env(
            "HOME",
            bench.hosts[0]
                .home
                .parent()
                .ok_or_else(|| io::Error::other("fixture HOME missing"))?,
        )
        .env(
            "AIRSHIP_SERVICE_SOCKET",
            bench.hosts[0].home.join("run/service.sock"),
        )
        .env("AIRSHIP_TMUX_SOCKET", &bench.hosts[0].socket)
        .stdin(Stdio::null())
        .stdout(fs::File::create(&out)?)
        .stderr(fs::File::create(&err)?);
    let began = Instant::now();
    let mut child = OwnedChild::spawn(&mut command)?;
    loop {
        let bytes = fs::read(&out)?;
        require(
            bytes.len() <= 2 * 1024 * 1024,
            "watch output exceeded fixture bound",
        )?;
        if let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
            let frame: Value = serde_json::from_slice(&bytes[..end])?;
            require(
                frame["event"]["data"]["units"]
                    .as_array()
                    .is_some_and(|units| units.len() == 100),
                format!("watch omitted native units: {frame}"),
            )?;
            return Ok(began.elapsed().as_secs_f64() * 1000.0);
        }
        require(
            child.child.try_wait()?.is_none(),
            format!("watch exited before a frame: {}", fs::read_to_string(&err)?),
        )?;
        require(
            began.elapsed() < Duration::from_secs(5),
            "watch first frame deadline",
        )?;
        thread::sleep(Duration::from_micros(50));
    }
}

fn observation(bench: &mut Bench, samples: usize, warmup: usize) -> io::Result<Value> {
    let shown = bench.cli(0, &["show", "bench-000"])?.0;
    let cwd = shown["unit"]["dir"]
        .as_str()
        .or(shown["unit"]["cwd"].as_str())
        .or(shown["spec"]["cwd"].as_str())
        .ok_or_else(|| io::Error::other("unit cwd"))?;
    let session = shown["unit"]["session_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("unit session"))?;
    let slug = airship_engine::runtimes::claude::session::project_key(Path::new(cwd))
        .ok_or_else(|| io::Error::other("transcript slug"))?;
    let transcript = bench.hosts[0]
        .home
        .join("units/bench-000/runtime/projects")
        .join(slug)
        .join(format!("{session}.jsonl"));
    let database = bench.database(0)?;
    let mut stream = bench.subscribe(0)?;
    let mut reconnects = 0;
    let mut timings = Vec::new();
    let mut heartbeat = Instant::now();
    for index in 0..(3 + warmup + samples) {
        if heartbeat.elapsed() > Duration::from_secs(10) {
            if keepalive(&mut stream).is_err() {
                stream = bench.subscribe(0)?;
                reconnects += 1;
            }
            heartbeat = Instant::now();
        }
        let text = format!("Synthetic observation {index}");
        let record = json!({"type":"assistant","uuid":format!("bench-{index}"),"sessionId":session,"message":{"role":"assistant","content":[{"type":"text","text":text}],"stop_reason":"end_turn"}});
        let bytes = format!("{record}\n");
        let mut file = fs::OpenOptions::new().append(true).open(&transcript)?;
        let began = Instant::now();
        file.write_all(bytes.as_bytes())?;
        loop {
            let data = bench.publication(&mut stream, &mut reconnects)?;
            let published = data["units"]
                .as_array()
                .is_some_and(|units| units.iter().any(|unit| unit["last_message"] == text));
            let found: bool = database.query_row("SELECT EXISTS(SELECT 1 FROM runtime_transcript_events WHERE json_extract(payload,'$.text')=?1)", [&text], |row| row.get(0)).map_err(io::Error::other)?;
            if found && published {
                break;
            }
            require(
                began.elapsed() < Duration::from_secs(30),
                "observation publication deadline",
            )?;
        }
        eprintln!(
            "bench observation {index}: {:.3} ms",
            began.elapsed().as_secs_f64() * 1000.0
        );
        if index >= 3 + warmup {
            timings.push(began.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let mut result = stats(&timings, Some(50.0));
    result["resync_reconnects"] = json!(reconnects);
    Ok(result)
}

fn idle(bench: &mut Bench, seconds: u64) -> io::Result<Value> {
    let pid = bench.hosts[0]
        .service
        .as_ref()
        .ok_or_else(|| io::Error::other("service PID"))?
        .child
        .id();
    let calls_before = fs::read_to_string(bench.root.join("tmux-calls.log"))?
        .lines()
        .count();
    let before = resources(pid)?;
    let combined_before = bench.footprint()?;
    let began = Instant::now();
    let mut rss = Vec::new();
    while began.elapsed() < Duration::from_secs(seconds) {
        thread::sleep(Duration::from_secs(1));
        rss.push(
            resources(pid)?["rss_bytes"]
                .as_f64()
                .ok_or_else(|| io::Error::other("service RSS"))?,
        );
    }
    let after = resources(pid)?;
    let combined_after = bench.footprint()?;
    let elapsed = began.elapsed().as_secs_f64();
    let cpu = |v: &Value| {
        v["user_cpu_ns"].as_u64().unwrap_or(0)
            + v["system_cpu_ns"].as_u64().unwrap_or(0)
            + v["child_cpu_ns"].as_u64().unwrap_or(0)
    };
    let percent = (cpu(&after).saturating_sub(cpu(&before))) as f64 / 1e9 / elapsed * 100.0;
    let mut calls = BTreeMap::<String, usize>::new();
    for line in fs::read_to_string(bench.root.join("tmux-calls.log"))?
        .lines()
        .skip(calls_before)
    {
        if let Some(command) = line
            .split_whitespace()
            .skip(2)
            .find(|part| !part.starts_with('-'))
        {
            *calls.entry(command.to_owned()).or_default() += 1;
        }
    }
    Ok(
        json!({"seconds":elapsed,"service_before":before,"service_after":after,"combined_before":combined_before,"combined_after":combined_after,"service_and_reaped_helpers_cpu_percent":percent,"tmux_calls":calls,"cpu_budget_percent":1.0,"within_cpu_budget":percent<1.0,"service_rss_bytes":stats(&rss,Some(128.0*1024.0*1024.0)),"native_supervisor":"not enabled; private tmux terminal path","combined_footprint":"per-component live RSS/CPU/wakeups/fds; tmux terminal path and synthetic runtime roots"}),
    )
}

fn slow(bench: &mut Bench, seconds: u64) -> io::Result<Value> {
    bench.cli(
        0,
        &[
            "send",
            "bench-000",
            "--text",
            "@busy 120\n@reply Synthetic queue producer",
        ],
    )?;
    let queued = bench
        .cli(
            0,
            &[
                "send",
                "bench-000",
                "--queue",
                "--text",
                "Synthetic pending message",
            ],
        )?
        .0;
    let message = queued["message_id"]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("message was not queued: {queued}")))?
        .to_owned();
    let mut revision = queued["revision"]
        .as_u64()
        .ok_or_else(|| io::Error::other("queued revision missing"))?;
    let mut stalled = bench.subscribe(0)?;
    let mut healthy = bench.subscribe(0)?;
    let before = bench.footprint()?;
    let began = Instant::now();
    let mut timings = Vec::new();
    let mut publications = Vec::new();
    let mut events = 0;
    let mut reconnects = 0;
    let mut heartbeat = Instant::now();
    while began.elapsed() < Duration::from_secs(seconds) {
        if heartbeat.elapsed() > Duration::from_secs(10) {
            if keepalive(&mut healthy).is_err() {
                healthy = bench.subscribe(0)?;
                reconnects += 1;
            }
            let _ = keepalive(&mut stalled);
            heartbeat = Instant::now();
        }
        let text = format!(
            "Synthetic queue update {events}: {}",
            "bounded payload ".repeat(500)
        );
        let emitted = Instant::now();
        let (queue, elapsed) = bench.cli(
            0,
            &[
                "queue",
                "edit",
                "bench-000",
                &message,
                "--revision",
                &revision.to_string(),
                "--text",
                &text,
            ],
        )?;
        revision = queue["revision"]
            .as_u64()
            .ok_or_else(|| io::Error::other("edited revision missing"))?;
        require(
            queue["messages"].as_array().is_some_and(|messages| {
                messages.len() <= 21
                    && messages
                        .iter()
                        .filter(|row| row["status"] == "pending")
                        .count()
                        == 1
                    && messages
                        .iter()
                        .any(|row| row["id"] == message && row["status"] == "pending")
            }),
            "slow workload exceeded one pending queue item and bounded delivery history",
        )?;
        timings.push(elapsed);
        events += 1;
        let published = |data: &Value| {
            data["units"].as_array().is_some_and(|units| {
                units.iter().any(|unit| {
                    unit["queue"]["messages"]
                        .as_array()
                        .is_some_and(|messages| {
                            messages
                                .iter()
                                .any(|row| row["id"] == message && row["text"] == text)
                        })
                })
            })
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if published(&bench.publication(&mut healthy, &mut reconnects)?) {
                break;
            }
            require(
                Instant::now() < deadline,
                "healthy subscriber event deadline",
            )?;
        }
        publications.push(emitted.elapsed().as_secs_f64() * 1000.0);
    }
    stalled
        .set_nonblocking(true)
        .map_err(|error| io::Error::other(format!("stalled socket diagnostic: {error}")))?;
    let mut resync = false;
    let mut closed = false;
    let mut drained = 0;
    loop {
        match receive(&mut stalled) {
            Ok(Message::ResyncRequired { .. }) => {
                resync = true;
                break;
            }
            Ok(_) => {
                drained += 1;
            }
            Err(error) => {
                closed = error.kind() == io::ErrorKind::UnexpectedEof;
                break;
            }
        }
    }
    Ok(
        json!({"seconds":began.elapsed().as_secs_f64(),"events":events,
        "healthy_control_ms":stats(&timings,None),"healthy_publication_ms":stats(&publications,None),
        "healthy_resync_reconnects":reconnects,"stalled_resync_received":resync,"stalled_disconnected":closed,"stalled_frames_drained":drained,
        "limitation":"service invalidations can force resync before retention overflow; reports that outcome explicitly",
        "production_bounds":{"queued_events":256,"retained_bytes":1048576,"max_lag_seconds":30,"aggregate_bytes":8388608},
        "components_before":before,"components_after":match bench.footprint() {Ok(usage)=>usage,Err(error)=>json!({"error":error.to_string()})}}),
    )
}

fn remote(bench: &mut Bench, samples: usize, warmup: usize) -> io::Result<Value> {
    let mut local = Vec::new();
    let mut remote = Vec::new();
    for index in 0..(3 + warmup + samples) {
        let (_, l) = bench.cli(1, &["status", "--brief", "--host", "box-b"])?;
        let (_, r) = bench.cli(0, &["status", "--brief", "--host", "box-b"])?;
        if index >= 3 + warmup {
            local.push(l);
            remote.push(r);
        }
    }
    require(
        bench.root.join("ssh-used").exists(),
        "remote bypassed authenticated stdio bridge",
    )?;
    let overhead = remote
        .iter()
        .zip(&local)
        .map(|(r, l)| r - l)
        .collect::<Vec<_>>();
    Ok(
        json!({"local_ms":stats(&local,None),"remote_ms":stats(&remote,None),"overhead_ms":stats(&overhead,Some(100.0)),"rtt_ms":null,"rtt_limitation":"same-host contained stdio transport; physical network RTT unavailable","moves":match move_timings(bench,samples,warmup) {Ok(measured)=>measured,Err(error)=>json!({"error":error.to_string(),"complete":false})}}),
    )
}

fn move_timings(bench: &mut Bench, samples: usize, warmup: usize) -> io::Result<Value> {
    let mut preflight = Vec::new();
    let mut turn_end = Vec::new();
    let mut live = Vec::new();
    let mut provisional = Vec::new();
    let mut raw = Vec::new();
    for index in 0..(3 + warmup + samples) {
        if index > 0 {
            let workspace = bench.root.join("workspace");
            let session_index = 100 + index;
            let session = format!("87654321-4321-4321-8321-{session_index:012}");
            bench.cli(
                0,
                &[
                    "start",
                    "bench-000",
                    "--runtime",
                    "stub",
                    "--idle",
                    "--resume",
                    &session,
                    "--cwd",
                    workspace
                        .to_str()
                        .ok_or_else(|| io::Error::other("move workspace path"))?,
                ],
            )?;
        }
        wait(
            || {
                let shown = bench.cli(0, &["show", "bench-000"])?.0;
                Ok(shown["unit"]["activity"] == "idle"
                    && shown["unit"]["observation_complete"] == true)
            },
            Duration::from_secs(15),
            "move source idle",
        )?;
        let measurement = move_once(bench)?;
        if measurement["complete"] == false {
            return Ok(
                json!({"complete":false,"completed_samples":raw.len(),"partial_attempt":measurement,
                "error":"destination did not become verified and live; inspect partial attempt and retained fixture"}),
            );
        }
        eprintln!("bench remote move {index}: {measurement}");
        if index >= 3 + warmup {
            let number = |key: &str| {
                measurement[key]
                    .as_f64()
                    .ok_or_else(|| io::Error::other(format!("move metric {key} missing")))
            };
            preflight.push(number("preflight_ms")?);
            turn_end.push(number("recorded_turn_end_to_freeze_upper_ms")?);
            live.push(number("freeze_to_verified_live_upper_ms")?);
            provisional.push(number("provisional_destination_ms")?);
            raw.push(measurement);
        }
        bench.cli(0, &["close", "box-b:bench-000"])?;
    }
    Ok(
        json!({"samples":samples,"warmup":warmup,"preheats":3,"workspace_bytes":1048576,
        "preflight_ms":stats(&preflight,Some(5000.0)),
        "recorded_turn_end_to_freeze_upper_ms":stats(&turn_end,Some(2000.0)),
        "freeze_to_verified_live_upper_ms":stats(&live,Some(15000.0)),
        "provisional_destination_ms":stats(&provisional,None),"raw":raw,
        "method":"read-only SQLite observation with 2 ms polling; turn end bounded below by last working observation; freeze bounded below by last absent freeze intent; reports conservative upper latency bounds",
        "transport":"two disposable services over contained authenticated stdio; physical LAN pending"}),
    )
}

fn freeze_started(database: &rusqlite::Connection, id: &str) -> io::Result<bool> {
    database
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM move_steps WHERE move_id=?1 AND json_extract(payload,'$.step.key.phase')='freeze')",
            [id],
            |row| row.get(0),
        )
        .map_err(io::Error::other)
}

fn move_aborted(database: &rusqlite::Connection, id: &str) -> io::Result<bool> {
    database
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM move_records WHERE id=?1 AND role='destination' AND terminal=1 AND state!='\"committed\"')",
            [id],
            |row| row.get(0),
        )
        .map_err(io::Error::other)
}

fn move_once(bench: &mut Bench) -> io::Result<Value> {
    let shown = bench.cli(0, &["show", "bench-000"])?.0;
    let session = shown["unit"]["session_id"].clone();
    let checked = bench.cli(0, &["move", "check", "bench-000", "--to", "box-b"])?;
    require(
        checked.0["verdict"] != "fail",
        format!("move preflight failed: {}", checked.0),
    )?;
    let preflight = checked.1;
    bench.cli(
        0,
        &[
            "send",
            "bench-000",
            "--text",
            "@busy 2\n@reply Synthetic recorded turn end",
        ],
    )?;
    let source = bench.database(0)?;
    let destination = bench.database(1)?;
    wait(
        || {
            let state: String = source.query_row("SELECT data FROM runtime_observations JOIN units ON units.id=runtime_observations.unit WHERE units.closed IS NULL AND units.name='bench-000'", [], |row|row.get(0)).map_err(io::Error::other)?;
            Ok(serde_json::from_str::<Value>(&state)?["state"] == "working")
        },
        Duration::from_secs(2),
        "recorded working turn before move",
    )?;
    let began = Instant::now();
    let moved = bench
        .cli(0, &["move", "bench-000", "--to", "box-b", "--detach"])?
        .0;
    let id = moved["move_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("move id"))?;
    let mut last_working = began;
    let mut last_unfrozen = began;
    let mut ended = false;
    let mut freeze = None;
    let mut precopy_ms = None;
    let payload = workspace_payload();
    let blocks = payload
        .chunks(128 * 1024)
        .map(|block| (airship_engine::operations::hash(block), block))
        .collect::<Vec<_>>();
    let delta = format!("Synthetic final delta {id}\n");
    let cache = bench.hosts[1]
        .home
        .join("moves")
        .join(id)
        .join("precopy-destination");
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let now = Instant::now();
        if !ended {
            let state: String = source.query_row("SELECT data FROM runtime_observations JOIN units ON units.id=runtime_observations.unit WHERE units.closed IS NULL AND units.name='bench-000'", [], |row|row.get(0)).map_err(io::Error::other)?;
            let state: Value = serde_json::from_str(&state)?;
            if state["state"] == "idle" {
                ended = true;
            } else {
                last_working = now;
            }
        }
        if precopy_ms.is_none()
            && blocks.iter().all(|(digest, bytes)| {
                fs::metadata(cache.join(digest))
                    .is_ok_and(|metadata| metadata.len() == bytes.len() as u64)
            })
        {
            for (digest, bytes) in &blocks {
                require(
                    fs::read(cache.join(digest))? == *bytes,
                    "provisional destination bytes differ",
                )?;
            }
            precopy_ms = Some(began.elapsed().as_secs_f64() * 1000.0);
            fs::write(bench.root.join("workspace/delta.txt"), &delta)?;
        }
        let freezing = freeze_started(&source, id)?;
        if freezing && freeze.is_none() {
            require(ended, "freeze intent preceded observed recorded turn end")?;
            require(
                precopy_ms.is_some(),
                "freeze started before destination pre-copy bytes were observed",
            )?;
            freeze = Some(Instant::now());
        } else if !freezing {
            last_unfrozen = now;
        }
        let terminal: bool = destination.query_row("SELECT EXISTS(SELECT 1 FROM move_records WHERE id=?1 AND role='destination' AND state='\"committed\"')",[id],|row|row.get(0)).map_err(io::Error::other)?;
        if terminal {
            break;
        }
        let aborted = move_aborted(&destination, id)?;
        if aborted || Instant::now() >= deadline {
            let diagnostics = |database: &rusqlite::Connection| -> io::Result<Vec<Value>> {
                let mut query=database.prepare("SELECT payload FROM move_steps WHERE move_id=?1 AND json_extract(payload,'$.outcome') IN ('failed','unknown')").map_err(io::Error::other)?;
                query
                    .query_map([id], |row| row.get::<_, String>(0))
                    .map_err(io::Error::other)?
                    .map(|row| {
                        serde_json::from_str(&row.map_err(io::Error::other)?)
                            .map_err(io::Error::other)
                    })
                    .collect()
            };
            return Ok(
                json!({"complete":false,"move_id":id,"preflight_ms":preflight,
                "provisional_destination_ms":precopy_ms,
                "recorded_turn_end_to_freeze_upper_ms":freeze.map(|freeze|freeze.duration_since(last_working).as_secs_f64()*1000.0),
                "freeze_to_verified_live_upper_ms":null,"elapsed_ms":began.elapsed().as_secs_f64()*1000.0,
                "source_attempts":diagnostics(&source)?,"destination_attempts":diagnostics(&destination)?,
                "inspection":bench.cli(0,&["move","show",id])?.0}),
            );
        }
        thread::sleep(Duration::from_millis(2));
    }
    let freeze = freeze.ok_or_else(|| io::Error::other("freeze intent was not observed"))?;
    let shown = bench.cli(0, &["show", "box-b:bench-000"])?.0;
    require(
        shown["unit"]["session_id"] == session,
        "move changed native session",
    )?;
    let landing = Path::new(
        shown["unit"]["dir"]
            .as_str()
            .or(shown["unit"]["cwd"].as_str())
            .or(shown["spec"]["cwd"].as_str())
            .ok_or_else(|| io::Error::other("landing workspace missing"))?,
    );
    require(
        fs::read(landing.join("payload.bin"))? == workspace_payload()
            && fs::read_to_string(landing.join("delta.txt"))? == delta,
        "final delta or pre-copied payload differs",
    )?;
    Ok(
        json!({"complete":true,"preflight_ms":preflight,"provisional_destination_ms":precopy_ms,
        "recorded_turn_end_to_freeze_upper_ms":freeze.duration_since(last_working).as_secs_f64()*1000.0,
        "freeze_to_verified_live_upper_ms":last_unfrozen.elapsed().as_secs_f64()*1000.0,
        "total_ms":began.elapsed().as_secs_f64()*1000.0}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn committed_move_between_polls_is_not_an_abort() -> io::Result<()> {
        let database = rusqlite::Connection::open_in_memory().map_err(io::Error::other)?;
        database
            .execute_batch(
                "CREATE TABLE move_records(id TEXT,role TEXT,state TEXT,terminal INTEGER)",
            )
            .map_err(io::Error::other)?;
        assert!(!move_aborted(&database, "synthetic-move")?);
        for (state, terminal, aborted) in [
            ("prepared", false, false),
            ("committed", true, false),
            ("aborted", true, true),
            ("expired", true, true),
        ] {
            database
                .execute("DELETE FROM move_records", [])
                .map_err(io::Error::other)?;
            database
                .execute(
                    "INSERT INTO move_records VALUES(?1,'destination',?2,?3)",
                    rusqlite::params!["synthetic-move", json!(state).to_string(), terminal],
                )
                .map_err(io::Error::other)?;
            assert_eq!(move_aborted(&database, "synthetic-move")?, aborted);
            assert!(!move_aborted(&database, "another-move")?);
        }
        database
            .execute("UPDATE move_records SET role='source'", [])
            .map_err(io::Error::other)?;
        assert!(!move_aborted(&database, "synthetic-move")?);
        Ok(())
    }

    #[test]
    fn freeze_timing_reads_serialized_phase() -> io::Result<()> {
        let database = rusqlite::Connection::open_in_memory().map_err(io::Error::other)?;
        database
            .execute_batch("CREATE TABLE move_steps(move_id TEXT,phase TEXT,payload TEXT)")
            .map_err(io::Error::other)?;
        database
            .execute(
                "INSERT INTO move_steps VALUES(?1,?2,?3)",
                rusqlite::params![
                    "synthetic-move",
                    "\"freeze\"",
                    json!({"step":{"key":{"phase":"freeze"}}}).to_string()
                ],
            )
            .map_err(io::Error::other)?;
        assert!(freeze_started(&database, "synthetic-move")?);
        assert!(!freeze_started(&database, "another-move")?);
        Ok(())
    }

    #[test]
    fn workspace_has_eight_distinct_precopy_blocks() {
        let payload = workspace_payload();
        assert_eq!(payload.len(), 1048576);
        assert_eq!(
            payload
                .chunks(128 * 1024)
                .map(airship_engine::operations::hash)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            8
        );
    }

    #[test]
    fn mach_cpu_counters_use_reported_frequency() -> io::Result<()> {
        assert_eq!(cpu_counter_ns(24000000, 24000000)?, 1000000000);
        assert_eq!(cpu_counter_ns(1000000000, 1000000000)?, 1000000000);
        assert!(cpu_counter_ns(1, 0).is_err());
        Ok(())
    }
    #[test]
    fn native_cpu_counters_agree_with_self_rusage() -> io::Result<()> {
        use libproc::pid_rusage::{RUsageInfoV2, pidrusage};
        use nix::sys::resource::{UsageWho, getrusage};
        let pid = i32::try_from(std::process::id()).map_err(io::Error::other)?;
        let first = pidrusage::<RUsageInfoV2>(pid).map_err(io::Error::other)?;
        let before = getrusage(UsageWho::RUSAGE_SELF).map_err(io::Error::other)?;
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(200) {
            std::hint::black_box(started.elapsed());
        }
        let after = getrusage(UsageWho::RUSAGE_SELF).map_err(io::Error::other)?;
        let last = pidrusage::<RUsageInfoV2>(pid).map_err(io::Error::other)?;
        let raw =
            last.ri_user_time + last.ri_system_time - first.ri_user_time - first.ri_system_time;
        let actual = cpu_counter_ns(raw, cpu_frequency()?)?;
        let expected = u64::try_from(
            after.user_time().num_microseconds() + after.system_time().num_microseconds()
                - before.user_time().num_microseconds()
                - before.system_time().num_microseconds(),
        )
        .map_err(io::Error::other)?
            * 1000;
        println!(
            "native CPU calibration: raw={raw}, converted_ns={actual}, self_rusage_ns={expected}"
        );
        assert!(actual.abs_diff(expected) < expected / 10);
        Ok(())
    }
    #[test]
    fn budget_comparison_preserves_slow_samples() {
        let result = stats(&[10.0, 30.0, 100.0], Some(25.0));
        assert_eq!(result["p95"], json!(93.0));
        assert_eq!(result["within_budget"], false);
        assert_eq!(result["samples"], json!([10.0, 30.0, 100.0]));
    }
    #[test]
    fn ipc_reader_rejects_oversize_frames() -> io::Result<()> {
        let (mut writer, mut reader) = UnixStream::pair()?;
        writer.write_all(&u32::MAX.to_be_bytes())?;
        assert!(
            receive(&mut reader).is_err_and(|error| error.to_string().contains("frame length"))
        );
        Ok(())
    }
}
