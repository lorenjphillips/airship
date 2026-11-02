#[path = "delivery_activity.rs"]
mod activity_recovery;
#[path = "delivery_executable.rs"]
mod executable_replacement;
#[path = "delivery_trust.rs"]
mod idle_trust;
#[path = "delivery_launch.rs"]
mod launch_recovery;
#[path = "delivery_move.rs"]
mod move_continuation;
#[path = "delivery_move_trust.rs"]
mod move_trust;
#[path = "delivery_observation.rs"]
mod observation_failure;
#[path = "delivery_paste.rs"]
mod paste_recovery;
#[path = "delivery_grace.rs"]
mod receipt_grace;
#[path = "delivery_retained.rs"]
mod retained;
#[path = "delivery_source.rs"]
mod startup_source;
#[cfg(target_os = "macos")]
use crate::safety::{Fixture, OwnedChild};
#[cfg(target_os = "linux")]
#[path = "tmux_linux.rs"]
mod boundary;
use airship_engine::host::tmux::{Client, Hosting, Socket};
#[cfg(target_os = "linux")]
use boundary::{Fixture, OwnedChild};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
fn require(value: bool, message: impl std::fmt::Display) -> io::Result<()> {
    if value {
        Ok(())
    } else {
        Err(io::Error::other(message.to_string()))
    }
}
fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\"'\"'"))
}
fn wait<T>(mut check: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        require(Instant::now() < until, "delivery observation timed out")?;
        thread::sleep(Duration::from_millis(50));
    }
}
fn envelope(executable: &Path, args: &[&str]) -> io::Result<Value> {
    static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let root =
        PathBuf::from(std::env::var_os("HOME").ok_or_else(|| io::Error::other("missing HOME"))?);
    let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let output = root.join(format!(
        "delivery-cli-{}-{serial}.stdout",
        std::process::id()
    ));
    let errors = output.with_extension("stderr");
    let mut command = Command::new(executable);
    command
        .args(args)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(fs::File::create(&output)?)
        .stderr(fs::File::create(&errors)?);
    let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(40))?;
    let values = serde_json::Deserializer::from_slice(&fs::read(output)?)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()?;
    let value = values
        .into_iter()
        .last()
        .ok_or_else(|| io::Error::other("missing CLI envelope"))?;
    require(
        status.success() == (value["ok"] == true),
        "delivery CLI status/envelope mismatch",
    )?;
    Ok(value)
}
fn cli(executable: &Path, args: &[&str]) -> io::Result<Value> {
    let value = envelope(executable, args)?;
    require(value["ok"] == true, format!("delivery CLI failed: {value}"))?;
    Ok(value["data"].clone())
}
fn complete_transcript(executable: &Path, unit: &str) -> io::Result<Value> {
    let mut page = cli(executable, &["transcript", unit])?;
    if let Some(events) = page["events"].as_array_mut() {
        for event in events
            .iter_mut()
            .filter(|event| event["kind"] == "user" && event["truncated"] == true)
        {
            let id = event["id"]
                .as_str()
                .ok_or_else(|| io::Error::other("truncated event identity"))?;
            let full = cli(executable, &["transcript", unit, "--full", id])?;
            require(
                full["events"][0]["id"] == id && full["events"][0]["truncated"] == false,
                "full native user record unavailable",
            )?;
            *event = full["events"][0].clone();
        }
    }
    Ok(page)
}

fn timestamp(seconds: u64) -> String {
    let days = (seconds / 86400) as i64;
    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    let time = seconds % 86400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

pub fn run_suite() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let bin = exe
        .parent()
        .ok_or_else(|| io::Error::other("missing executable parent"))?;
    let airship = std::env::var_os("AIRSHIP_DELIVERY_CANDIDATE")
        .map(PathBuf::from)
        .unwrap_or_else(|| bin.join("airship"));
    let fake = airship
        .parent()
        .ok_or_else(|| io::Error::other("candidate directory"))?
        .join("airship-fake-runtime");
    #[cfg(target_os = "macos")]
    let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
    #[cfg(target_os = "linux")]
    let tmux = PathBuf::from("/opt/offline/usr/bin/tmux");
    require(
        airship.is_file() && fake.is_file() && tmux.is_file(),
        "build delivery fixture binaries before test-delivery",
    )?;
    let baseline = std::env::var_os("AIRSHIP_DELIVERY_BASELINE").map(PathBuf::from);
    let selection = std::env::var("AIRSHIP_DELIVERY_CASE").ok();
    require(
        selection.as_deref().is_none_or(|case| {
            matches!(
                case,
                "first"
                    | "receipt-grace"
                    | "retained"
                    | "move-activity"
                    | "move-activity-claude"
                    | "move-activity-codex"
                    | "move-activity-restart-claude"
                    | "move-activity-restart-codex"
                    | "move-ready"
                    | "move-receipt"
                    | "move-trust-drawing"
                    | "move-admission"
                    | "move-trust"
                    | "move-continuation"
                    | "move-continuation-claude"
                    | "move-continuation-codex"
                    | "move-continuation-unknown"
                    | "upgrade"
                    | "upgrade-reserved"
                    | "upgrade-launch-unknown"
                    | "executable-replaced"
                    | "executable-replaced-claude"
                    | "executable-replaced-codex"
                    | "load"
                    | "load-busy"
                    | "load-torn"
                    | "load-hook"
                    | "load-negative"
                    | "render"
                    | "render-claude"
                    | "render-codex"
                    | "render-remaining"
                    | "draft"
                    | "draft-claude"
                    | "draft-codex"
                    | "draft-cleared"
                    | "metadata"
                    | "hook-context"
                    | "paste-boundary"
                    | "observer-failure"
                    | "observer-failure-claude"
                    | "observer-failure-codex"
                    | "idle-trust"
                    | "idle-trust-codex-header"
                    | "idle-trust-navigation"
                    | "idle-trust-codex-navigation"
                    | "idle-trust-same-call"
                    | "startup-source"
                    | "startup-source-disappear"
                    | "startup-source-neighbor"
                    | "startup-source-loss"
                    | "startup-source-bound-loss"
                    | "paste-source-claude"
                    | "paste-source-codex"
                    | "clear-command"
                    | "clear-order"
                    | "clear-recovery"
                    | "clear-manual"
                    | "clear-refused"
                    | "legacy"
                    | "legacy-claude"
                    | "legacy-codex"
                    | "source-conflict"
                    | "source-conflict-claude"
                    | "source-conflict-codex"
                    | "header-paste"
                    | "header"
                    | "header-claude"
                    | "header-codex"
                    | "collapsed"
                    | "receipts"
                    | "receipt-recovery"
                    | "receipt-unbound"
                    | "receipt-presubmit"
                    | "launch-recovery"
            )
        }),
        "unsupported delivery case selection",
    )?;
    require(
        selection.is_none()
            || baseline.is_none()
            || selection
                .as_deref()
                .is_some_and(|case| case.starts_with("upgrade")),
        "selected case cannot include upgrade baseline",
    )?;
    require(
        !selection
            .as_deref()
            .is_some_and(|case| case.starts_with("upgrade"))
            || baseline.is_some(),
        "upgrade selection requires an old-service baseline",
    )?;
    let mut executables = vec![
        airship.clone(),
        fake.clone(),
        tmux.clone(),
        "/bin/sh".into(),
        "/bin/bash".into(),
        "/usr/bin/env".into(),
        "/bin/cat".into(),
        "/bin/sleep".into(),
    ];
    if let Some(baseline) = &baseline {
        executables.push(baseline.clone());
    }
    #[cfg(target_os = "macos")]
    let executables = executables
        .into_iter()
        .chain([
            PathBuf::from("/usr/sbin/sysctl"),
            PathBuf::from("/usr/sbin/lsof"),
            PathBuf::from("/usr/bin/memory_pressure"),
        ])
        .collect::<Vec<_>>();
    let mut fixture = Fixture::new(&executables)?;
    if selection
        .as_deref()
        .is_some_and(|case| case.starts_with("executable-replaced"))
    {
        for runtime in ["claude", "codex"] {
            let copied = fixture.root().join(format!("bin/runtime-{runtime}"));
            fs::copy(&fake, &copied)?;
            fs::set_permissions(&copied, fs::Permissions::from_mode(0o700))?;
            fixture.allow_fixture_executable(&copied)?;
        }
    }
    let shim = fixture.root().join("bin/codex");
    fs::write(&shim, "#!/bin/sh\nexit 1\n")?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    fixture.allow_fixture_executable(&shim)?;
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
    #[cfg(target_os = "macos")]
    {
        let wrapper = fixture.root().join("bin/tmux");
        fs::write(
            &wrapper,
            format!("#!/bin/sh\nexec {} -N \"$@\"\n", quote(&tmux)),
        )?;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
        fixture.allow_fixture_executable(&wrapper)?;
        let probe = fixture.run_measured(
            exe.as_os_str(),
            &["delivery-scenario".into(), "--environment".into()],
            Duration::from_secs(5),
        )?;
        require(probe.status.success(), "delivery environment probe failed")?;
        let environment: BTreeMap<String, String> = serde_json::from_slice(&probe.stdout)?;
        let profiles: Vec<_> = fs::read_dir(fixture.root())?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .filter(|path| path.extension().is_some_and(|extension| extension == "sb"))
            .collect();
        require(profiles.len() == 1, "ambiguous delivery sandbox profile")?;
        let profile = fixture.root().join("delivery.sb");
        fs::write(
            &profile,
            format!(
                "{}\n(allow file-write* (literal \"/dev/null\"))\n(allow signal (target same-sandbox))\n",
                fs::read_to_string(&profiles[0])?
            ),
        )?;
        let output = fixture.root().join("delivery.stdout");
        let errors = fixture.root().join("delivery.stderr");
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command
            .arg("-f")
            .arg(profile)
            .arg(&exe)
            .arg("delivery-scenario")
            .arg(&airship)
            .arg(&tmux)
            .env_clear()
            .envs(environment)
            .current_dir(fixture.root())
            .stdin(Stdio::null())
            .stdout(fs::File::create(&output)?)
            .stderr(fs::File::create(&errors)?);
        if let Some(baseline) = &baseline {
            command.arg(baseline);
        }
        if let Some(selection) = &selection {
            command.env("AIRSHIP_DELIVERY_CASE", selection);
        }
        let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(900))?;
        require(
            status.success(),
            format!(
                "contained delivery failed: {}; {}; evidence {}",
                fs::read_to_string(output)?,
                fs::read_to_string(errors)?,
                fixture.root().display()
            ),
        )?;
        print!(
            "{}",
            fs::read_to_string(fixture.root().join("delivery.stdout"))?
        );
    }
    #[cfg(target_os = "linux")]
    fixture.run(
        Path::new("/bin/sh"),
        &[
            "-c".into(),
            format!(
                "AIRSHIP_DELIVERY_CASE={} PATH={}/bin:/opt/offline/usr/bin:/usr/bin:/bin exec {} delivery-scenario {} {} {}",
                selection.as_deref().unwrap_or_default(),
                quote(fixture.root()),
                quote(&exe),
                quote(&airship),
                quote(&tmux),
                baseline.as_deref().map(quote).unwrap_or_default()
            )
            .into(),
        ],
        Duration::from_secs(900),
        "delivery",
    )?;
    fixture.cleanup()?;
    if selection.is_some() {
        println!(
            "contained selected {} cases passed; full delivery suite not run",
            selection.as_deref().unwrap_or_default()
        );
        return Ok(());
    }
    println!(
        "contained first-message readiness, stale-launch refusal, one native input/reply and exact persisted session passed; answer Stop relay, non-replay, ready-gated outbox, queue CAS, attachments, forgery and operator resolution passed; 2 startup trust flows, 4 messages, 0 duplicates, 4 startup login/picker screens passed"
    );
    Ok(())
}

pub fn scenario(args: &[String]) -> io::Result<()> {
    if args.first().map(String::as_str) == Some("--replaced-callback") {
        return executable_replacement::callback(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("--paste-gate") {
        return paste_recovery::transport(&args[1..]);
    }
    if args == ["--environment"] {
        println!(
            "{}",
            serde_json::to_string(&std::env::vars().collect::<BTreeMap<_, _>>())?
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--callback") {
        let executable = Path::new(&args[2]);
        let who = cli(executable, &["whoami"])?;
        let served = who["callback"]["scope"]["served"]["unit_id"]
            .as_str()
            .ok_or_else(|| io::Error::other("callback served scope missing"))?;
        cli(executable, &["transcript", served])?;
        let listed = cli(executable, &["decisions", "ls", "--status", "all"])?;
        if let Some(id) = listed["decisions"]
            .as_array()
            .and_then(|decisions| decisions.first())
            .and_then(|decision| decision["id"].as_str())
        {
            cli(executable, &["decisions", "get", id])?;
        }
        let denied = envelope(
            executable,
            &["send", served, "--text", "direct helper input"],
        )?;
        require(
            denied["error"]["code"] == "operator_only",
            "helper acquired immediate send authority",
        )?;
        let queued = cli(
            executable,
            &[
                "send",
                served,
                "--text",
                "served helper queued input",
                "--queue",
            ],
        )?;
        require(
            queued["result"] == "queued",
            "served helper send bypassed readiness",
        )?;
        let cross = envelope(
            executable,
            &["send", "fixture", "--text", "cross helper input", "--queue"],
        )?;
        require(
            cross["error"]["code"] == "operator_only",
            "helper queued to another unit",
        )?;
        fs::write(Path::new(&args[1]).join("delivery-helper-passed"), "passed")?;
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--drop") {
        use airship_protocol::{
            CommandId,
            ipc::{self, Invocation, Message, Record},
        };
        use std::{io::Write, os::unix::net::UnixStream};
        let root = Path::new(&args[1]);
        let mut bytes = Vec::new();
        io::stdin().read_to_end(&mut bytes)?;
        let payload: Value = serde_json::from_slice(&bytes)?;
        let home = PathBuf::from(
            std::env::var_os("AIRSHIP_HOME")
                .ok_or_else(|| io::Error::other("missing service home"))?,
        );
        let mut stream = UnixStream::connect(home.join("run/service.sock"))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let send = |stream: &mut UnixStream, message: Message| -> io::Result<()> {
            stream.write_all(&ipc::encode(&Record::new(message)).map_err(io::Error::other)?)
        };
        let receive = |stream: &mut UnixStream| -> io::Result<Message> {
            let mut length = [0; 4];
            stream.read_exact(&mut length)?;
            let length = u32::from_be_bytes(length) as usize;
            require(
                length > 0 && length <= ipc::MAX_FRAME_LEN,
                "invalid lost-hook frame",
            )?;
            let mut bytes = vec![0; length];
            stream.read_exact(&mut bytes)?;
            Ok(ipc::decode_payload(&bytes)
                .map_err(io::Error::other)?
                .message)
        };
        send(
            &mut stream,
            Message::Hello {
                supported_minor: vec![0],
                host_id: String::new(),
                generation: String::new(),
                capabilities: vec![],
                limits: json!({}),
            },
        )?;
        let Message::Hello { generation, .. } = receive(&mut stream)? else {
            return Err(io::Error::other("lost-hook hello"));
        };
        send(
            &mut stream,
            Message::Request {
                id: "lost-hook".into(),
                generation,
                request_key: None,
                timeout_ms: 5000,
                secret_input: None,
                invocation: Invocation {
                    command: CommandId::Hook,
                    arguments: json!({"runtime":"claude","event":"Stop"})
                        .as_object()
                        .ok_or_else(|| io::Error::other("arguments"))?
                        .clone(),
                    options: json!({"stdin":payload})
                        .as_object()
                        .ok_or_else(|| io::Error::other("options"))?
                        .clone(),
                },
            },
        )?;
        let Message::Reply { envelope, .. } = receive(&mut stream)? else {
            return Err(io::Error::other("lost-hook reply"));
        };
        require(envelope.ok, "lost hook rejected")?;
        let mut evidence = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("lost-hook.jsonl"))?;
        serde_json::to_writer(&mut evidence, &envelope.data)?;
        evidence.write_all(b"\n")?;
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--managed") {
        let root = Path::new(&args[1]);
        let executable = Path::new(&args[2]);
        let mut body = String::new();
        io::stdin().read_to_string(&mut body)?;
        let decision = cli(
            executable,
            &[
                "ask",
                "--question",
                "Which action?",
                "--rec",
                "Keep exact\ninner text",
                "--as",
                "ignored",
            ],
        )?;
        require(
            decision["delivery"] == "pane" && decision["decision"]["asker"]["kind"] == "unit",
            "inbox ask attribution lost",
        )?;
        fs::write(root.join("decision.json"), decision.to_string())?;
        let forbidden = envelope(
            executable,
            &[
                "answer",
                decision["decision"]["id"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("missing decision"))?,
                "--accept",
                "--operator",
            ],
        )?;
        require(
            forbidden["error"]["code"] == "operator_only",
            "managed answer bypassed operator authority",
        )?;
        return Ok(());
    }
    require(
        matches!(args.len(), 2 | 3),
        "invalid delivery scenario arguments",
    )?;
    let home =
        PathBuf::from(std::env::var_os("HOME").ok_or_else(|| io::Error::other("missing HOME"))?)
            .canonicalize()?;
    let root = home
        .parent()
        .ok_or_else(|| io::Error::other("missing fixture root"))?;
    require(
        root.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-")),
        "invalid delivery root",
    )?;
    require(
        std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() == Some(std::ffi::OsStr::new("1")),
        "delivery guard missing",
    )?;
    let executable = Path::new(&args[0]);
    let tmux = Path::new(&args[1]);
    let airship_home = PathBuf::from(
        std::env::var_os("AIRSHIP_HOME").ok_or_else(|| io::Error::other("missing AIRSHIP_HOME"))?,
    );
    fs::set_permissions(&airship_home, fs::Permissions::from_mode(0o700))?;
    fs::write(airship_home.join("config.json"),json!({"self":"local","framework":"none","hosts":{"local":{"slots":4,"heavy_slots":2}},"tmux":{"watch":[]}}).to_string())?;
    let socket = PathBuf::from(
        std::env::var_os("AIRSHIP_TMUX_SOCKET")
            .ok_or_else(|| io::Error::other("missing private socket"))?,
    );
    require(
        socket == root.join("run/tmux.sock") && !socket.exists(),
        "unexpected delivery socket",
    )?;
    let config = root.join("tmux.conf");
    fs::write(
        &config,
        "set -g default-shell /bin/sh\nset -g exit-empty off\n",
    )?;
    let mut command = Command::new(tmux);
    command
        .arg("-S")
        .arg(&socket)
        .args(["-D", "-f"])
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _server = OwnedChild::spawn(&mut command)?;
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
    let server = Client::new(tmux.to_owned(), Socket::Path(socket), environment)
        .map_err(io::Error::other)?
        .managed(Hosting::Unregistered);
    let baseline = args.get(2).map(Path::new);
    let mut command = Command::new(baseline.unwrap_or(executable));
    if std::env::var("AIRSHIP_DELIVERY_CASE").is_ok_and(|case| case.starts_with("move-")) {
        command.env("AIRSHIP_TEST_MOVE_TRUST_RACE", "1");
        command.env("AIRSHIP_TEST_MOVE_ADMISSION_RACE", "1");
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").is_ok_and(|case| case.starts_with("observer-failure"))
    {
        command.env("AIRSHIP_TEST_OBSERVATION_FAULT", "1");
    }
    command
        .args(["service", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(root.join("service.stderr"))?);
    let mut daemon = Some(OwnedChild::spawn(&mut command)?);
    wait(|| Ok(cli(executable, &["ls"]).ok().map(|_| ())))?;
    if std::env::var("AIRSHIP_DELIVERY_CASE").as_deref() == Ok("receipt-grace") {
        return receipt_grace::run(root, executable, &mut daemon);
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").as_deref() == Ok("retained") {
        return retained::run(root, executable, &server, &mut daemon);
    }
    if let Some(baseline) = baseline {
        upgrade_first_message(root, executable, baseline, tmux, &mut daemon)?;
        if std::env::var("AIRSHIP_DELIVERY_CASE").is_ok_and(|case| case.starts_with("upgrade")) {
            return Ok(());
        }
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE")
        .is_ok_and(|case| case.starts_with("executable-replaced"))
    {
        executable_replacement::run(root, executable, &mut daemon)?;
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").is_ok_and(|case| case.starts_with("observer-failure"))
    {
        observation_failure::run(root, executable, &mut daemon)?;
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE")
        .ok()
        .is_some_and(|case| case.starts_with("idle-trust"))
    {
        idle_trust::run(root, executable, &mut daemon)?;
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE")
        .ok()
        .is_some_and(|case| case.starts_with("startup-source"))
    {
        startup_source::run(root, executable, &mut daemon)?;
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE")
        .ok()
        .is_some_and(|case| case.starts_with("paste-"))
    {
        paste_recovery::run(root, executable, tmux, &mut daemon)?;
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("clear-command") {
        submitted_clear_scenario(root, executable, &mut daemon, false)?;
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("clear-manual") {
        cleared_conversation_scenario(root, executable, tmux, &mut daemon)?;
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("clear-refused") {
        unsupported_clear_scenario(root, executable, &mut daemon)?;
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("clear-order") {
        submitted_clear_scenario(root, executable, &mut daemon, true)?;
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("clear-recovery") {
        unsupported_manual_clear_scenario(root, executable, tmux, &mut daemon)?;
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("header-paste") {
        for runtime in ["claude", "codex"] {
            first_message_scenario(root, executable, tmux, runtime, "header-paste", &mut daemon)?;
        }
        return Ok(());
    }
    if let Ok(mode) = std::env::var("AIRSHIP_DELIVERY_CASE")
        && (mode.starts_with("move-continuation")
            || mode.starts_with("move-activity")
            || mode == "move-trust"
            || mode == "move-admission"
            || mode == "move-trust-drawing"
            || mode == "move-receipt")
    {
        for runtime in ["claude", "codex"] {
            if mode.ends_with("-claude") && runtime != "claude"
                || mode.ends_with("-codex") && runtime != "codex"
            {
                continue;
            }
            first_message_scenario(root, executable, tmux, runtime, &mode, &mut daemon)?;
        }
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("move-ready") {
        for runtime in ["claude", "codex"] {
            first_message_scenario(root, executable, tmux, runtime, "move-ready", &mut daemon)?;
        }
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("first") {
        for (runtime, mode) in [("claude", "enabled"), ("codex", "disabled")] {
            first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
        }
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("launch-recovery") {
        for runtime in ["claude", "codex"] {
            for mode in ["recovery-pending", "recovery-unknown"] {
                first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
            }
        }
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("receipt-unbound") {
        for runtime in ["claude", "codex"] {
            for mode in ["receipt-late-limit", "receipt-unbound"] {
                first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
            }
        }
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("receipt-presubmit") {
        for runtime in ["claude", "codex"] {
            for mode in ["presubmit-exact", "presubmit-space", "presubmit-refused"] {
                first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
            }
        }
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("receipt-recovery") {
        for runtime in ["claude", "codex"] {
            for mode in ["receipt-partial", "receipt-unavailable", "receipt-large"] {
                first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
            }
        }
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("receipts") {
        for runtime in ["claude", "codex"] {
            for mode in [
                "collapsed",
                "receipt-mismatch",
                "receipt-multiblock",
                "receipt-limit",
                "receipt-oversize",
            ] {
                first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
            }
        }
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("collapsed") {
        for runtime in ["claude", "codex"] {
            first_message_scenario(root, executable, tmux, runtime, "collapsed", &mut daemon)?;
        }
        return Ok(());
    }
    if let Ok(selection) = std::env::var("AIRSHIP_DELIVERY_CASE")
        && selection.starts_with("source-conflict")
    {
        for runtime in ["claude", "codex"] {
            if selection == "source-conflict" || selection == format!("source-conflict-{runtime}") {
                first_message_scenario(
                    root,
                    executable,
                    tmux,
                    runtime,
                    "render-conflict",
                    &mut daemon,
                )?;
            }
        }
        return Ok(());
    }
    if let Ok(selection) = std::env::var("AIRSHIP_DELIVERY_CASE")
        && selection.starts_with("legacy")
    {
        for runtime in ["claude", "codex"] {
            if selection == "legacy" || selection == format!("legacy-{runtime}") {
                first_message_scenario(
                    root,
                    executable,
                    tmux,
                    runtime,
                    "legacy-unsubmitted",
                    &mut daemon,
                )?;
            }
        }
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("metadata") {
        for runtime in ["claude", "codex"] {
            for mode in ["header-missing", "header-delayed"] {
                first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
            }
        }
        return Ok(());
    }
    if let Ok(selection) = std::env::var("AIRSHIP_DELIVERY_CASE")
        && selection.starts_with("header")
    {
        for runtime in ["claude", "codex"] {
            if selection == "header" || selection == format!("header-{runtime}") {
                first_message_scenario(root, executable, tmux, runtime, "header", &mut daemon)?;
            }
        }
        return Ok(());
    }
    if let Ok(selection) = std::env::var("AIRSHIP_DELIVERY_CASE")
        && selection.starts_with("draft")
    {
        if selection == "draft-cleared" {
            for runtime in ["claude", "codex"] {
                first_message_scenario(
                    root,
                    executable,
                    tmux,
                    runtime,
                    "draft-cleared",
                    &mut daemon,
                )?;
            }
            return Ok(());
        }
        for runtime in ["claude", "codex"] {
            if selection != "draft" && selection != format!("draft-{runtime}") {
                continue;
            }
            for mode in ["draft", "draft-edit", "draft-timeout"] {
                first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
            }
        }
        return Ok(());
    }
    if let Ok(selection) = std::env::var("AIRSHIP_DELIVERY_CASE")
        && selection.starts_with("load")
    {
        let modes: &[&str] = if selection == "load-negative" {
            &[
                "render-edit",
                "render-timeout",
                "render-stale",
                "draft-timeout",
            ]
        } else {
            &["render-busy", "render-torn", "render-hook"]
        };
        for runtime in ["codex", "claude"] {
            for mode in modes {
                if *mode == "render-hook" && runtime != "claude" {
                    continue;
                }
                if matches!(selection.as_str(), "load" | "load-negative")
                    || selection == mode.replace("render", "load")
                {
                    first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
                }
            }
        }
        return Ok(());
    }
    if let Ok(selection) = std::env::var("AIRSHIP_DELIVERY_CASE")
        && selection.starts_with("render")
    {
        for runtime in ["claude", "codex"] {
            if !matches!(selection.as_str(), "render" | "render-remaining")
                && selection != format!("render-{runtime}")
            {
                continue;
            }
            let modes: &[&str] = if selection == "render-remaining" && runtime == "claude" {
                &["render-stale"]
            } else if matches!(selection.as_str(), "render" | "render-remaining") {
                &[
                    "render",
                    "render-narrow",
                    "render-edit",
                    "render-timeout",
                    "render-stale",
                ]
            } else {
                &["render"]
            };
            for mode in modes {
                first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
            }
        }
        return Ok(());
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() != Some("hook-context") {
        for runtime in ["claude", "codex"] {
            unused_restart_scenario(root, executable, runtime, &mut daemon)?;
            unobserved_native_input_scenario(root, executable, tmux, runtime, &mut daemon)?;
        }
        cleared_conversation_scenario(root, executable, tmux, &mut daemon)?;
        for (runtime, mode) in [
            ("claude", "enabled"),
            ("claude", "disabled"),
            ("claude", "delayed"),
            ("codex", "disabled"),
            ("claude", "crash"),
            ("codex", "crash"),
            ("claude", "edit"),
            ("codex", "edit"),
            ("claude", "collapsed"),
            ("codex", "collapsed"),
            ("claude", "receipt-mismatch"),
            ("codex", "receipt-mismatch"),
            ("claude", "receipt-multiblock"),
            ("codex", "receipt-multiblock"),
            ("claude", "receipt-limit"),
            ("codex", "receipt-limit"),
            ("claude", "receipt-oversize"),
            ("codex", "receipt-oversize"),
            ("claude", "receipt-partial"),
            ("codex", "receipt-partial"),
            ("claude", "receipt-unavailable"),
            ("codex", "receipt-unavailable"),
            ("claude", "receipt-large"),
            ("codex", "receipt-large"),
            ("claude", "receipt-late-limit"),
            ("codex", "receipt-late-limit"),
            ("claude", "presubmit-exact"),
            ("codex", "presubmit-exact"),
            ("claude", "presubmit-space"),
            ("codex", "presubmit-space"),
            ("claude", "presubmit-refused"),
            ("codex", "presubmit-refused"),
            ("claude", "receipt-unbound"),
            ("codex", "receipt-unbound"),
            ("claude", "held"),
            ("codex", "held"),
            ("claude", "render"),
            ("codex", "render"),
            ("claude", "render-edit"),
            ("codex", "render-edit"),
            ("claude", "render-timeout"),
            ("codex", "render-timeout"),
            ("claude", "render-stale"),
            ("codex", "render-stale"),
            ("claude", "render-narrow"),
            ("codex", "render-narrow"),
            ("claude", "draft"),
            ("codex", "draft"),
            ("claude", "draft-edit"),
            ("codex", "draft-edit"),
            ("claude", "draft-timeout"),
            ("codex", "draft-timeout"),
            ("claude", "draft-cleared"),
            ("codex", "draft-cleared"),
            ("claude", "recovery-pending"),
            ("codex", "recovery-pending"),
            ("claude", "recovery-unknown"),
            ("codex", "recovery-unknown"),
            ("claude", "header"),
            ("codex", "header"),
        ] {
            first_message_scenario(root, executable, tmux, runtime, mode, &mut daemon)?;
        }
    }
    let session = "12345678-1234-4234-8234-123456789abc";
    let project = airship_engine::runtimes::claude::session::project_key(root)
        .ok_or_else(|| io::Error::other("project key"))?;
    let transcript = PathBuf::from(".claude/projects")
        .join(project)
        .join(format!("{session}.jsonl"));
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let clock: Vec<_> = (0..64)
        .map(|index| timestamp(seconds + index * 5))
        .collect();
    fs::write(root.join("runtime.json"),json!({"fixture_root":root,"runtime":"claude","session_id":session,"receipt":"runtime-receipt.json","transcript":transcript,"clock":clock,"deadline_ms":60000,"hooks":{"SessionStart":[std::env::current_exe()?,"delivery-scenario","--managed",root,executable]},"steps":[{"action":"hook","event":"SessionStart"},{"action":"assistant","text":"initial context"},{"action":"hook","event":"UserPromptSubmit"},{"action":"screen","screen":{"kind":"busy"}},{"action":"sleep","ms":3000},{"action":"assistant","text":"finished initial turn"},{"action":"hook","event":"Stop"},{"action":"sleep","ms":500},{"action":"hook","event":"Stop"},{"action":"screen","screen":{"kind":"ready"}},{"action":"input"},{"action":"hook","event":"UserPromptSubmit"},{"action":"assistant","text":"received queued input"},{"action":"hook","event":"Stop"},{"action":"screen","screen":{"kind":"ready"}},{"action":"input"},{"action":"hook","event":"UserPromptSubmit"},{"action":"assistant","text":"received attachment"},{"action":"hook","event":"Stop"},{"action":"screen","screen":{"kind":"ready"}},{"action":"hang"}]}).to_string())?;
    cli(
        executable,
        &[
            "start",
            "fixture",
            "--idle",
            "--resume",
            session,
            "--runtime",
            "claude",
            "--cap",
            "+inbox",
            "--cwd",
            root.to_str().ok_or_else(|| io::Error::other("root UTF8"))?,
        ],
    )?;
    let decision: Value = wait(|| {
        Ok(fs::read(root.join("decision.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()))
    })?;
    let id = decision["decision"]["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("decision id"))?;
    wait(|| {
        let shown = cli(executable, &["show", "fixture"])?;
        Ok((shown["unit"]["activity"] == "working"
            && shown["unit"]["observation_complete"] == true)
            .then_some(()))
    })?;
    let busy = envelope(executable, &["send", "fixture", "--text", "should wait"])?;
    require(
        busy["error"]["code"] == "busy",
        format!("terminal send bypassed gate: {busy}"),
    )?;
    let queued = cli(
        executable,
        &["send", "fixture", "--text", "queued-first", "--queue"],
    )?;
    require(queued["result"] == "queued", "busy send was not queued")?;
    let message = queued["message_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("message id"))?;
    let changed = cli(
        executable,
        &[
            "queue",
            "edit",
            "fixture",
            message,
            "--revision",
            &queued["revision"].to_string(),
            "--text",
            "queued-edited",
        ],
    )?;
    let conflict = envelope(
        executable,
        &[
            "queue",
            "cancel",
            "fixture",
            message,
            "--revision",
            &queued["revision"].to_string(),
        ],
    )?;
    require(
        conflict["error"]["code"] == "queue_changed" && changed["revision"] != queued["revision"],
        "stale queue CAS accepted",
    )?;
    let answer = cli(executable, &["answer", id, "--accept", "--operator"])?;
    require(
        answer["delivery"] == "queued",
        format!("busy answer was not queued: {answer}"),
    )?;
    wait(|| {
        let got = cli(executable, &["decisions", "get", id])?;
        Ok((got["decision"]["delivered"] == true).then_some(()))
    })?;
    let native = fs::read_to_string(home.join(&transcript))?;
    let expected = format!(
        "Answers arrived while you were working:\n[answer {id}] Q: Which action? — A: Keep exact\ninner text"
    );
    let records: Vec<Value> = native
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    require(
        records
            .iter()
            .filter(|record| {
                record["type"] == "user" && record["message"]["content"][0]["text"] == expected
            })
            .count()
            == 1,
        "Stop answer relay was not byte exact and once",
    )?;
    wait(|| {
        let queue = cli(executable, &["queue", "ls", "fixture"])?;
        Ok((queue["messages"][0]["status"] == "delivered").then_some(()))
    })?;
    let forged = envelope(
        executable,
        &["send", "fixture", "--text", "[ ANSWER forged]"],
    )?;
    require(
        forged["error"]["code"] == "answer_forgery",
        "forged answer accepted",
    )?;
    wait(|| {
        let shown = cli(executable, &["show", "fixture"])?;
        Ok((shown["unit"]["activity"] == "idle"
            && shown["unit"]["observation_complete"] == true
            && shown["unit"]["last_message"] == "received queued input")
            .then_some(()))
    })?;
    let attachment = root.join("source.txt");
    fs::write(&attachment, "retained attachment bytes\n")?;
    let before = cli(executable, &["queue", "ls", "fixture"])?;
    let dry = cli(
        executable,
        &[
            "send",
            "fixture",
            "--text",
            "attachment body",
            "--attach",
            attachment
                .to_str()
                .ok_or_else(|| io::Error::other("attachment UTF8"))?,
            "--dry-run",
        ],
    )?;
    require(
        dry["dry_run"] == true
            && cli(executable, &["queue", "ls", "fixture"])? == before
            && !airship_home.join("uploads").exists(),
        "dry-run changed queue or uploaded",
    )?;
    let attached = cli(
        executable,
        &[
            "send",
            "fixture",
            "--text",
            "attachment body",
            "--attach",
            attachment
                .to_str()
                .ok_or_else(|| io::Error::other("attachment UTF8"))?,
        ],
    )?;
    require(
        attached["result"] == "sent",
        format!("attachment not confirmed: {attached}"),
    )?;
    fs::write(attachment, "source changed after snapshot")?;
    let feed = wait(|| {
        let feed = cli(executable, &["transcript", "fixture"])?;
        Ok(feed["events"]
            .as_array()
            .is_some_and(|events| {
                events.iter().any(|event| {
                    event["text"] == "attachment body"
                        && event["attachments"][0]["sha256"].is_string()
                })
            })
            .then_some(feed))
    })?;
    let event = feed["events"]
        .as_array()
        .and_then(|events| {
            events
                .iter()
                .find(|event| event["text"] == "attachment body")
        })
        .ok_or_else(|| io::Error::other("attachment feed"))?;
    let snapshot = event["attachments"][0]["host_path"]
        .as_str()
        .ok_or_else(|| io::Error::other("snapshot path"))?;
    require(
        fs::read_to_string(snapshot)? == "retained attachment bytes\n",
        "snapshot changed with original",
    )?;
    let page = cli(executable, &["transcript", "fixture", "--tail", "1"])?;
    require(
        page["events"].as_array().map(Vec::len) == Some(1) && page["before"].is_string(),
        "transcript tail did not page",
    )?;
    let before = page["before"]
        .as_str()
        .ok_or_else(|| io::Error::other("transcript before cursor"))?;
    let older = cli(
        executable,
        &["transcript", "fixture", "--tail", "1", "--before", before],
    )?;
    require(
        older["events"][0]["id"] != page["events"][0]["id"],
        "transcript page repeated boundary",
    )?;
    let event_id = event["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("native event id"))?;
    let full = cli(executable, &["transcript", "fixture", "--full", event_id])?;
    require(
        full["events"].as_array().map(Vec::len) == Some(1)
            && full["events"][0]["text"] == "attachment body",
        "full transcript lost receipt join",
    )?;
    let invalid = envelope(executable, &["transcript", "fixture", "--tail", "0"])?;
    require(
        invalid["error"]["code"] == "invalid_value",
        "zero transcript tail accepted",
    )?;
    let output = root.join("follow-eof.jsonl");
    let mut command = Command::new(executable);
    command
        .args(["transcript", "fixture", "--tail", "1", "--follow", "--json"])
        .stdin(Stdio::null())
        .stdout(fs::File::create(&output)?)
        .stderr(Stdio::null());
    require(
        OwnedChild::spawn(&mut command)?
            .wait(Duration::from_secs(5))?
            .success(),
        "transcript follow did not end on EOF",
    )?;
    let lines: Vec<Value> = fs::read_to_string(output)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    require(
        lines.len() == 2 && lines[0]["event"]["type"] == "transcript" && lines[1]["ok"] == true,
        "follow tail/final envelope invalid",
    )?;
    cli(executable, &["stop", "fixture"])?;
    let shown = cli(executable, &["show", "fixture"])?;
    let pane = shown["unit"]["pane_id"].as_str().unwrap_or_default();
    let _ = server.read().capture(pane, 1, false);
    fs::remove_file(root.join("decision.json"))?;
    let session = "abcdef01-1234-4234-8234-123456789abc";
    let project = airship_engine::runtimes::claude::session::project_key(root)
        .ok_or_else(|| io::Error::other("project key"))?;
    let transcript = PathBuf::from(".claude/projects")
        .join(project)
        .join(format!("{session}.jsonl"));
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let clock: Vec<_> = (0..32)
        .map(|index| timestamp(seconds + index * 5))
        .collect();
    fs::write(root.join("runtime.json"),json!({"fixture_root":root,"runtime":"claude","session_id":session,"receipt":"uncertain-receipt.json","transcript":transcript,"clock":clock,"deadline_ms":60000,"hooks":{"SessionStart":[std::env::current_exe()?,"delivery-scenario","--managed",root,executable],"Stop":[std::env::current_exe()?,"delivery-scenario","--drop",root]},"steps":[{"action":"hook","event":"SessionStart"},{"action":"assistant","text":"initial context"},{"action":"hook","event":"UserPromptSubmit"},{"action":"screen","screen":{"kind":"busy"}},{"action":"sleep","ms":3000},{"action":"assistant","text":"uncertain initial turn finished"},{"action":"hook","event":"Stop"},{"action":"sleep","ms":200},{"action":"hook","event":"Stop"},{"action":"screen","screen":{"kind":"ready"}},{"action":"hang"}]}).to_string())?;
    cli(
        executable,
        &[
            "start",
            "uncertain",
            "--idle",
            "--resume",
            session,
            "--runtime",
            "claude",
            "--cap",
            "+inbox",
            "--cwd",
            root.to_str().ok_or_else(|| io::Error::other("root UTF8"))?,
        ],
    )?;
    let decision: Value = wait(|| {
        Ok(fs::read(root.join("decision.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()))
    })?;
    let id = decision["decision"]["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("uncertain decision id"))?;
    cli(executable, &["answer", id, "--accept", "--operator"])?;
    wait(|| {
        let got = cli(executable, &["decisions", "get", id])?;
        Ok((got["decision"]["status"] == "delivery_unknown"
            && got["decision"]["delivered"] == false)
            .then_some(()))
    })?;
    wait(|| {
        let bytes = fs::read_to_string(root.join("lost-hook.jsonl")).unwrap_or_default();
        Ok((bytes.lines().count() >= 2).then_some(()))
    })?;
    let outcomes: Vec<Value> = fs::read_to_string(root.join("lost-hook.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    require(
        outcomes.len() == 2 && !outcomes[0].is_null() && outcomes[1].is_null(),
        "uncertain hook replayed its response",
    )?;
    require(
        !fs::read_to_string(home.join(transcript))?.contains("Answers arrived"),
        "lost hook reached native transcript",
    )?;
    let refused = envelope(executable, &["answer", id, "--accept", "--operator"])?;
    require(
        refused["error"]["code"] == "decision_delivery_unknown",
        "unknown answer could be retried",
    )?;
    let listed = cli(executable, &["decisions", "ls"])?;
    require(
        listed["decisions"]
            .as_array()
            .is_some_and(|decisions| decisions.iter().any(|decision| decision["id"] == id)),
        "unknown missing from attention list",
    )?;
    let resolved = cli(executable, &["decisions", "resolve", id, "--operator"])?;
    require(
        resolved["decision"]["status"] == "resolved" && resolved["decision"]["delivered"] == false,
        "resolve asserted receipt",
    )?;
    cli(executable, &["decisions", "resolve", id, "--operator"])?;
    cli(executable, &["stop", "uncertain"])?;
    let external = cli(
        executable,
        &[
            "ask",
            "--as",
            "external",
            "--question",
            "Outside?",
            "--rec",
            "Poll only",
        ],
    )?;
    let id = external["decision"]["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("external decision"))?;
    let answered = cli(executable, &["answer", id, "--accept", "--operator"])?;
    require(
        answered["delivery"] == "poll",
        "external answer was routed to pane",
    )?;
    let dry = envelope(executable, &["decisions", "get", id, "--dry-run"])?;
    require(
        dry["error"]["code"] == "bad_args",
        "read command accepted dry-run",
    )?;
    let listed = cli(executable, &["decisions", "ls", "--status", "all"])?;
    require(
        listed["decisions"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"] == id && row["delivered"] == false)
        }),
        "rejected dry decision read marked delivery",
    )?;
    let polled = cli(executable, &["decisions", "get", id, "--wait", "1"])?;
    require(
        polled["decision"]["delivered_via"] == "poll",
        "external polling receipt missing",
    )?;
    let batch = cli(
        executable,
        &[
            "ask",
            "--as",
            "batch",
            "--question",
            "Batch?",
            "--rec",
            "Keep recommendation",
        ],
    )?;
    let batch_id = batch["decision"]["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("batch id"))?;
    let mixed = envelope(
        executable,
        &[
            "answer",
            "--accept-all",
            "--ids",
            &format!("{batch_id},d-000000000000"),
            "--operator",
        ],
    )?;
    require(
        mixed["error"]["code"] == "partial"
            && mixed["data"]["answered"] == json!([batch_id])
            && mixed["data"]["skipped"][0]["id"] == "d-000000000000",
        "batch partial result lost successful ids",
    )?;
    let retained = cli(
        executable,
        &[
            "transcript",
            "fixture",
            "--session",
            "12345678-1234-4234-8234-123456789abc",
            "--tail",
            "1",
        ],
    )?;
    require(
        retained["events"].as_array().map(Vec::len) == Some(1),
        "stopped retained transcript unavailable",
    )?;
    if std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("hook-context") {
        println!(
            "hook context: 1 exact native answer receipt, 2 queued input receipts with public replies, dropped hook response remains unknown without replay"
        );
        return Ok(());
    }
    control_scenario(root, executable)?;
    startup_trust_scenario(root, executable)?;
    startup_screen_scenario(root, executable)?;
    fs::write(root.join("delivery-passed"), "passed")?;
    println!("delivery executable scenario passed");
    Ok(())
}

fn control_scenario(root: &Path, executable: &Path) -> io::Result<()> {
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("fixture binary directory"))?
        .join("airship-fake-runtime");
    let directory = root.join("control-tui");
    let shim = root.join("bin/claude");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate claude \"$@\"\n",
            quote(&directory),
            quote(&fake)
        ),
    )?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    cli(
        executable,
        &[
            "start",
            "controls",
            "--runtime",
            "claude",
            "--cwd",
            root.to_str()
                .ok_or_else(|| io::Error::other("fixture cwd"))?,
            "--prompt",
            "@dialog permission",
        ],
    )?;
    let dialog = wait(|| {
        let value = envelope(executable, &["dialog", "controls"])?;
        if value["error"]["code"] == "busy" {
            return Ok(None);
        }
        require(value["ok"] == true, format!("dialog read failed: {value}"))?;
        let data = value["data"].clone();
        Ok(data["blocked"]["fingerprint"].is_string().then_some(data))
    })?;
    require(
        dialog["screen_tail"]
            .as_str()
            .is_some_and(|tail| tail.chars().count() <= 4000),
        "dialog diagnostic tail missing or oversized",
    )?;
    let fingerprint = dialog["blocked"]["fingerprint"]
        .as_str()
        .ok_or_else(|| io::Error::other("dialog fingerprint"))?;
    let unconfirmed = envelope(
        executable,
        &[
            "dialog",
            "controls",
            "--choose",
            "2",
            "--fingerprint",
            fingerprint,
        ],
    )?;
    require(
        unconfirmed["error"]["code"] == "operator_flag_required",
        "dialog choice accepted without operator confirmation",
    )?;
    let stale = envelope(
        executable,
        &[
            "dialog",
            "controls",
            "--choose",
            "2",
            "--fingerprint",
            "stale",
            "--operator",
        ],
    )?;
    require(
        stale["error"]["code"] == "dialog_changed",
        "dialog accepted stale fingerprint",
    )?;
    let dry = cli(
        executable,
        &[
            "dialog",
            "controls",
            "--choose",
            "2",
            "--fingerprint",
            fingerprint,
            "--operator",
            "--dry-run",
        ],
    )?;
    require(dry["dry_run"] == true, "dialog dry run not validated")?;
    let chosen = cli(
        executable,
        &[
            "dialog",
            "controls",
            "--choose",
            "2",
            "--fingerprint",
            fingerprint,
            "--operator",
        ],
    )?;
    require(
        chosen["result"] == "chosen",
        "dialog did not confirm selection",
    )?;
    cli(
        executable,
        &[
            "dialog",
            "controls",
            "--choose",
            "2",
            "--fingerprint",
            fingerprint,
            "--operator",
        ],
    )?;
    let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
    require(
        state["choices"].as_array().map(Vec::len) == Some(1) && state["choices"][0]["choice"] == 2,
        "dialog retry repeated input or chose wrong row",
    )?;
    for _ in 0..2 {
        wait(|| {
            let shown = cli(executable, &["show", "controls"])?;
            Ok((shown["unit"]["activity"] == "idle"
                && shown["unit"]["observation_complete"] == true)
                .then_some(()))
        })?;
        cli(executable, &["send", "controls", "--text", "@busy 20"])?;
        wait(|| {
            let shown = cli(executable, &["show", "controls"])?;
            Ok((shown["unit"]["activity"] == "working").then_some(()))
        })?;
        let interrupted = cli(executable, &["interrupt", "controls"])?;
        require(
            interrupted["result"] == "interrupted",
            "interrupt could not handle a new turn",
        )?;
    }
    wait(|| {
        let shown = cli(executable, &["show", "controls"])?;
        Ok(
            (shown["unit"]["activity"] == "idle" && shown["unit"]["observation_complete"] == true)
                .then_some(()),
        )
    })?;
    let drafted = cli(
        executable,
        &["send", "controls", "--draft", "--text", "draft-body"],
    )?;
    require(
        drafted["result"] == "drafted",
        "draft paste was submitted or not confirmed",
    )?;
    let blocked = envelope(executable, &["send", "controls", "--text", "must wait"])?;
    require(
        blocked["error"]["code"] == "draft_in_input",
        "send overwrote draft",
    )?;
    let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
    require(state["received"] == 3, "draft submitted a native turn")?;
    cli(executable, &["stop", "controls"])?;
    Ok(())
}

fn startup_trust_scenario(root: &Path, executable: &Path) -> io::Result<()> {
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    for (runtime, choice) in [("claude", "2"), ("codex", "1")] {
        let name = format!("trust-{runtime}");
        let directory = root.join(&name);
        let shim = root.join("bin").join(runtime);
        fs::write(
            &shim,
            format!(
                "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} --startup-trust --session-on-input \"$@\"\n",
                quote(&directory),
                quote(&fake)
            ),
        )?;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
        cli(
            executable,
            &[
                "start",
                &name,
                "--runtime",
                runtime,
                "--cwd",
                root.to_str().ok_or_else(|| io::Error::other("cwd"))?,
                "--prompt",
                "startup-once",
            ],
        )?;
        let shown = wait(|| {
            let shown = cli(executable, &["show", &name])?;
            require(
                shown["unit"]["activity"] != "idle",
                format!("startup dialog reported idle: {shown}"),
            )?;
            Ok((shown["unit"]["blocked"]["kind"] == "trust").then_some(shown))
        })?;
        require(
            shown["unit"]["activity"] == "needs_you"
                && shown["unit"]["observation_complete"] == false,
            format!("trust screen did not override missing transcript: {shown}"),
        )?;
        require(
            !directory.join("stub-received.jsonl").exists(),
            "kickoff sent into trust menu",
        )?;
        require(
            envelope(
                executable,
                &["wait", &name, "--until", "ready", "--timeout", "0"],
            )?["ok"]
                == false,
            "trust menu passed ready gate",
        )?;
        let queued = cli(
            executable,
            &["send", &name, "--text", "after-trust-once", "--queue"],
        )?;
        require(queued["result"] == "queued", "blocked send was not queued")?;
        let dialog = cli(executable, &["dialog", &name])?;
        let fingerprint = dialog["blocked"]["fingerprint"]
            .as_str()
            .ok_or_else(|| io::Error::other("trust fingerprint"))?;
        let chosen = cli(
            executable,
            &[
                "dialog",
                &name,
                "--choose",
                choice,
                "--fingerprint",
                fingerprint,
                "--operator",
            ],
        )?;
        require(chosen["cleared"] == true, "trust answer did not clear menu")?;
        wait(|| {
            let shown = cli(executable, &["show", &name])?;
            Ok(
                (shown["unit"]["blocked"].is_null() && shown["unit"]["activity"] == "idle")
                    .then_some(()),
            )
        })?;
        wait(|| {
            let bytes = fs::read(directory.join("stub-received.jsonl")).unwrap_or_default();
            let rows: Vec<Value> = bytes
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .map(serde_json::from_slice)
                .collect::<Result<_, _>>()?;
            let kickoff = rows
                .iter()
                .filter(|row| row["text"] == "startup-once")
                .count();
            let queued = rows
                .iter()
                .filter(|row| row["text"] == "after-trust-once")
                .count();
            require(
                kickoff <= 1 && queued <= 1,
                format!("duplicate startup delivery: {rows:?}"),
            )?;
            Ok((kickoff == 1 && queued == 1).then_some(()))
        })?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
        }
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        require(
            state["received"] == 2 && state["choices"].as_array().map(Vec::len) == Some(1),
            format!("trust or queued input repeated: {state}"),
        )?;
        cli(executable, &["stop", &name])?;
    }
    println!("startup trust: 2 runtimes, 2 trust choices, 4 messages, 0 duplicates");
    Ok(())
}

fn restart_fixture_service(
    root: &Path,
    executable: &Path,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    drop(daemon.take());
    let mut command = Command::new(executable);
    if std::env::var("AIRSHIP_DELIVERY_CASE").is_ok_and(|case| case.starts_with("move-")) {
        command.env("AIRSHIP_TEST_MOVE_TRUST_RACE", "1");
        command.env("AIRSHIP_TEST_MOVE_ADMISSION_RACE", "1");
    }
    if std::env::var("AIRSHIP_DELIVERY_CASE").is_ok_and(|case| case.starts_with("observer-failure"))
    {
        command.env("AIRSHIP_TEST_OBSERVATION_FAULT", "1");
    }
    command
        .args(["service", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(root.join("service-restarted.stderr"))?);
    *daemon = Some(OwnedChild::spawn(&mut command)?);
    wait(|| Ok(cli(executable, &["ls"]).ok().map(|_| ())))
}

fn unsupported_manual_clear_scenario(
    root: &Path,
    executable: &Path,
    tmux: &Path,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let name = "manual-clear-recovery";
    let directory = root.join(name);
    let workspace = root.join("manual-clear-recovery-workspace");
    fs::create_dir_all(&workspace)?;
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    let shim = root.join("bin/codex");
    let saved = fs::read(&shim)?;
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nfor argument in \"$@\"; do [ \"$argument\" = --version ] && exit 0; done\ncase \"$1\" in auth|debug|status|models|--help) exit 0;; login) [ \"$2\" = status ] && exit 0;; esac\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate codex --session-on-input --hooks-disabled --edit-on-paste \"$@\"\n",
            quote(&directory),
            quote(&fake)
        ),
    )?;
    cli(
        executable,
        &[
            "start",
            name,
            "--runtime",
            "codex",
            "--idle",
            "--cwd",
            workspace.to_str().ok_or_else(|| io::Error::other("cwd"))?,
        ],
    )?;
    cli(
        executable,
        &["wait", name, "--until", "ready", "--timeout", "5"],
    )?;
    let started = cli(executable, &["show", name])?;
    let immutable = started["unit"]["unit_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("unit"))?;
    let pane = started["unit"]["pane"]
        .as_str()
        .ok_or_else(|| io::Error::other("pane"))?;
    let key = |args: &[&str]| -> io::Result<()> {
        let mut command = Command::new(tmux);
        command
            .arg("-S")
            .arg(root.join("run/tmux.sock"))
            .args(["send-keys", "-t", pane])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        require(
            OwnedChild::spawn(&mut command)?
                .wait(Duration::from_secs(5))?
                .success(),
            "contained manual input failed",
        )
    };
    key(&["-l", "@reply original recovery reply"])?;
    key(&["Enter"])?;
    wait(|| {
        let transcript = complete_transcript(executable, immutable)?;
        Ok(transcript["events"]
            .as_array()
            .is_some_and(|events| {
                events
                    .iter()
                    .filter(|event| {
                        event["kind"] == "assistant" && event["text"] == "original recovery reply"
                    })
                    .count()
                    == 1
            })
            .then_some(()))
    })?;
    cli(
        executable,
        &["wait", name, "--until", "ready", "--timeout", "5"],
    )?;
    let known = cli(executable, &["show", immutable])?;
    let session = known["unit"]["session_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("known native session"))?;
    let unknown = cli(
        executable,
        &[
            "send",
            immutable,
            "--text",
            "preserve uncertain original input",
            "--queue",
        ],
    )?;
    wait(|| {
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        let queue = cli(executable, &["queue", "ls", immutable])?;
        Ok((state["draft"] == "user edited draft"
            && queue["messages"][0]["status"] == "delivery_unknown")
            .then_some(()))
    })?;
    let pending = cli(
        executable,
        &[
            "send",
            immutable,
            "--text",
            "preserve pending original input",
            "--queue",
        ],
    )?;
    key(&vec!["BSpace"; "user edited draft".len()])?;
    key(&["-l", "/clear"])?;
    key(&["Enter"])?;
    wait(|| {
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        Ok((state["clear_count"] == 1 && state["session_id"] != session).then_some(()))
    })?;
    let unavailable = wait(|| {
        let shown = cli(executable, &["show", immutable])?;
        Ok(shown["unit"]["reason"]
            .as_str()
            .is_some_and(|reason| {
                reason.contains("source")
                    && reason.contains("unavailable")
                    && reason.contains("known")
            })
            .then_some(shown))
    })?;
    require(
        unavailable["unit"]["session_id"] == session
            && unavailable["unit"]["conversation_revision"] == 0,
        "missing replacement source rebound the conversation",
    )?;
    key(&["-l", "@reply untracked native reply"])?;
    key(&["Enter"])?;
    let changed = wait(|| {
        let shown = cli(executable, &["show", immutable])?;
        Ok(shown["unit"]["reason"]
            .as_str()
            .is_some_and(|reason| {
                reason.contains("conversation changed") && reason.contains("known")
            })
            .then_some(shown))
    })?;
    require(
        changed["unit"]["session_id"] == session
            && changed["unit"]["conversation_revision"] == 0
            && changed["unit"]["launch_id"] == known["unit"]["launch_id"],
        "unsupported native change was silently bound",
    )?;
    let mut original_operations = Vec::new();
    for (accepted, unknown_outcome) in [(&unknown, true), (&pending, false)] {
        let operation = cli(
            executable,
            &[
                "operation",
                "show",
                accepted["operation_id"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("operation"))?,
            ],
        )?;
        require(
            operation["operation"]["id"] == accepted["operation_id"]
                && operation["operation"]["phase"]
                    == if unknown_outcome {
                        "delivery_unknown"
                    } else {
                        "succeeded"
                    }
                && operation["operation"]["outcome"]
                    == if unknown_outcome {
                        "unknown"
                    } else {
                        "confirmed"
                    }
                && operation["operation"]["result"]["message_id"] == accepted["message_id"]
                && operation["operation"]["result"]["result"] == "queued",
            "original delivery operation outcome changed",
        )?;
        original_operations.push(operation);
    }
    let preserved = |queue: &Value| -> bool {
        queue["messages"].as_array().is_some_and(|rows| {
            rows.len() == 2
                && rows[0]["id"] == unknown["message_id"]
                && rows[0]["operation"] == unknown["operation_id"]
                && rows[0]["status"] == "delivery_unknown"
                && rows[1]["id"] == pending["message_id"]
                && rows[1]["operation"] == pending["operation_id"]
                && rows[1]["status"] == "pending"
                && rows[0]["text"] == "preserve uncertain original input"
                && rows[1]["text"] == "preserve pending original input"
                && rows
                    .iter()
                    .all(|row| row["attachments"].as_array().is_some_and(Vec::is_empty))
                && rows.iter().all(|row| {
                    row["conversation_revision"] == 0
                        && row["native_event_id"].is_null()
                        && row["control_receipt"].is_null()
                })
        })
    };
    require(
        preserved(&cli(executable, &["queue", "ls", immutable])?),
        "native clear changed original queue ownership",
    )?;
    cli(executable, &["stop", immutable])?;
    restart_fixture_service(root, executable, daemon)?;
    fs::write(
        &shim,
        fs::read_to_string(&shim)?.replace("--edit-on-paste ", ""),
    )?;
    cli(executable, &["restart", immutable])?;
    cli(
        executable,
        &["wait", immutable, "--until", "ready", "--timeout", "25"],
    )?;
    let resumed = cli(executable, &["show", immutable])?;
    let argv: Vec<String> = serde_json::from_slice(&fs::read(directory.join("stub-argv.json"))?)?;
    require(
        resumed["unit"]["session_id"] == session
            && argv
                .windows(2)
                .any(|args| args[0] == "resume" && args[1] == session),
        "restart did not resume the exact known native conversation",
    )?;
    for _ in 0..3 {
        cli(executable, &["tick", "--fast"])?;
    }
    require(
        preserved(&cli(executable, &["queue", "ls", immutable])?),
        "restart retargeted original uncertain work",
    )?;
    let closed = cli(executable, &["close", immutable])?;
    require(
        closed["history"]["unit_id"] == immutable
            && closed["history"]["session_id"] == session
            && closed["history"]["delivery_unsettled"] == true,
        format!("close hid preserved delivery: {closed}"),
    )?;
    require(
        preserved(&cli(executable, &["queue", "ls", immutable])?),
        "closed queue unavailable or altered",
    )?;
    for original in &original_operations {
        require(
            cli(
                executable,
                &[
                    "operation",
                    "show",
                    original["operation"]["id"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("operation"))?,
                ],
            )? == *original,
            "close changed original operation identity or outcome",
        )?;
    }
    let history = closed["history"]["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("history"))?;
    require(
        envelope(executable, &["history", "resume", history])?["error"]["code"] == "busy",
        "history detached uncertain input into another unit",
    )?;
    restart_fixture_service(root, executable, daemon)?;
    require(
        preserved(&cli(executable, &["queue", "ls", immutable])?),
        "archived work changed across service restart",
    )?;
    for original in &original_operations {
        require(
            cli(
                executable,
                &[
                    "operation",
                    "show",
                    original["operation"]["id"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("operation"))?,
                ],
            )? == *original,
            "restart changed archived operation identity or outcome",
        )?;
    }
    require(
        fs::read_to_string(directory.join("stub-enter.jsonl"))?
            .lines()
            .count()
            == 3
            && fs::read_to_string(directory.join("stub-paste.jsonl"))?
                .lines()
                .count()
                == 1,
        "lifecycle recovery added an Enter or replayed a paste",
    )?;
    let transcript = cli(executable, &["transcript", immutable, "--session", session])?;
    require(
        transcript["events"].as_array().is_some_and(|events| {
            events
                .iter()
                .filter(|event| {
                    event["kind"] == "assistant" && event["text"] == "original recovery reply"
                })
                .count()
                == 1
        }),
        "archived original transcript unavailable",
    )?;
    let rows: Vec<Value> = fs::read_to_string(directory.join("stub-received.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    require(
        rows.len() == 2
            && rows[0]["text"] == "@reply original recovery reply"
            && rows[1]["text"] == "@reply untracked native reply",
        "recovery replayed preserved input",
    )?;
    fs::write(shim, saved)?;
    println!(
        "unsupported manual clear: 2manual native inputs, 1native boundary, 0service Enter/receipts/replays, original queue/operations retained, visible unavailable then changed-source diagnosis, Stop/exact Restart/Close and archived public queue/transcript access across service restart"
    );
    Ok(())
}

fn unsupported_clear_scenario(
    root: &Path,
    executable: &Path,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let name = "unsupported-clear";
    let directory = root.join(name);
    let workspace = root.join("unsupported-clear-workspace");
    fs::create_dir_all(&workspace)?;
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    let shim = root.join("bin/codex");
    let saved = fs::read(&shim)?;
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\ncase \"$1\" in auth|debug|status|models|--version|--help) exit 0;; login) [ \"$2\" = status ] && exit 0;; esac\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate codex --session-on-input --hooks-disabled \"$@\"\n",
            quote(&directory),
            quote(&fake)
        ),
    )?;
    cli(
        executable,
        &[
            "start",
            name,
            "--runtime",
            "codex",
            "--idle",
            "--cwd",
            workspace.to_str().ok_or_else(|| io::Error::other("cwd"))?,
        ],
    )?;
    cli(
        executable,
        &["wait", name, "--until", "ready", "--timeout", "5"],
    )?;
    for command in ["/clear", "/new", "/resume exact-session", "/fork"] {
        let refused = envelope(executable, &["send", name, "--text", command, "--queue"])?;
        require(
            refused["ok"] == false
                && refused["error"]["code"] == "invalid_value"
                && refused["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("cannot be authenticated")),
            format!("unsupported conversation command was admitted: {command}: {refused}"),
        )?;
    }
    let queue = cli(executable, &["queue", "ls", name])?;
    let state: Option<Value> = match fs::read(directory.join("stub-state.json")) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes)?),
        Err(failure) if failure.kind() == io::ErrorKind::NotFound => None,
        Err(failure) => return Err(failure),
    };
    require(
        queue["messages"].as_array().is_some_and(Vec::is_empty)
            && !directory.join("stub-received.jsonl").exists()
            && state.as_ref().is_none_or(|state| {
                state["received"] == 0
                    && state["paste_count"].as_u64().unwrap_or(0) == 0
                    && state["enter_count"].as_u64().unwrap_or(0) == 0
                    && state["clear_count"].as_u64().unwrap_or(0) == 0
            }),
        format!("unsupported command caused effects: {state:?} {queue}"),
    )?;
    let mut session = Value::Null;
    for text in [
        "@reply ordinary /clear mention",
        "@reply continued /new mention",
    ] {
        let accepted = cli(executable, &["send", name, "--text", text, "--queue"])?;
        let row = wait(|| {
            let queue = cli(executable, &["queue", "ls", name])?;
            let transcript = complete_transcript(executable, name)?;
            Ok(queue["messages"]
                .as_array()
                .and_then(|rows| {
                    rows.iter().find(|row| {
                        row["id"] == accepted["message_id"]
                            && row["status"] == "delivered"
                            && transcript["events"].as_array().is_some_and(|events| {
                                events
                                    .iter()
                                    .filter(|event| {
                                        event["id"] == row["native_event_id"]
                                            && event["kind"] == "user"
                                            && event["text"] == text
                                    })
                                    .count()
                                    == 1
                                    && events
                                        .iter()
                                        .filter(|event| {
                                            event["kind"] == "assistant"
                                                && event["text"]
                                                    == text.trim_start_matches("@reply ")
                                        })
                                        .count()
                                        == 1
                            })
                    })
                })
                .cloned())
        })?;
        if session.is_null() {
            session = row["session_id"].clone();
            restart_fixture_service(root, executable, daemon)?;
            cli(executable, &["restart", name])?;
            cli(
                executable,
                &["wait", name, "--until", "ready", "--timeout", "25"],
            )?;
        } else {
            require(
                row["session_id"] == session,
                "refused clear changed resume identity",
            )?;
        }
    }
    let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
    require(
        state["received"] == 2
            && state["enter_count"] == 2
            && state["paste_count"] == 2
            && state["session_id"] == session
            && state["clear_count"].as_u64().unwrap_or(0) == 0,
        format!("refusal or mentions duplicated input: {state}"),
    )?;
    cli(executable, &["close", name])?;
    fs::write(shim, saved)?;
    println!(
        "unsupported clear: 4commands refused before admission/paste/Enter, 2ordinary command mentions delivered once with native receipts/public replies, exact resume and service restart, 0duplicates"
    );
    Ok(())
}

fn submitted_clear_scenario(
    root: &Path,
    executable: &Path,
    daemon: &mut Option<OwnedChild>,
    intervening: bool,
) -> io::Result<()> {
    let name = "submitted-clear";
    let directory = root.join(name);
    let workspace = root.join("submitted-clear-workspace");
    fs::create_dir_all(&workspace)?;
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    let shim = root.join("bin/claude");
    let saved = fs::read(&shim)?;
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate claude --session-on-input \"$@\"\n",
            quote(&directory),
            quote(&fake)
        ),
    )?;
    cli(
        executable,
        &[
            "start",
            name,
            "--runtime",
            "claude",
            "--idle",
            "--cwd",
            workspace.to_str().ok_or_else(|| io::Error::other("cwd"))?,
        ],
    )?;
    cli(
        executable,
        &["wait", name, "--until", "ready", "--timeout", "5"],
    )?;
    let send = |text: &str, reply: &str| -> io::Result<Value> {
        let accepted = cli(executable, &["send", name, "--text", text, "--queue"])?;
        wait(|| {
            let queue = cli(executable, &["queue", "ls", name])?;
            let transcript = complete_transcript(executable, name)?;
            Ok(queue["messages"]
                .as_array()
                .and_then(|rows| {
                    rows.iter().find(|row| {
                        row["id"] == accepted["message_id"]
                            && row["status"] == "delivered"
                            && transcript["events"].as_array().is_some_and(|events| {
                                events
                                    .iter()
                                    .filter(|event| {
                                        event["id"] == row["native_event_id"]
                                            && event["kind"] == "user"
                                            && event["text"] == text
                                    })
                                    .count()
                                    == 1
                                    && events
                                        .iter()
                                        .filter(|event| {
                                            event["kind"] == "assistant" && event["text"] == reply
                                        })
                                        .count()
                                        == 1
                            })
                    })
                })
                .cloned())
        })
    };
    if !intervening {
        let refused = envelope(executable, &["send", name, "--text", "/clear", "--queue"])?;
        require(
            refused["ok"] == false
                && refused["error"]["code"] == "busy"
                && cli(executable, &["queue", "ls", name])?["messages"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
                && !directory.join("stub-received.jsonl").exists(),
            "source-less clear admitted input or fabricated evidence",
        )?;
    }
    let seed = send("@reply original clear reply", "original clear reply")?;
    cli(
        executable,
        &["wait", name, "--until", "ready", "--timeout", "5"],
    )?;
    let before = cli(executable, &["show", name])?;
    if intervening {
        fs::write(
            directory.join("clear-intervening-user"),
            b"queued native input",
        )?;
    }
    let accepted = cli(executable, &["send", name, "--text", "/clear", "--queue"])?;
    let changed = wait(|| {
        let shown = cli(executable, &["show", name])?;
        Ok((shown["unit"]["conversation_revision"] == 1
            && shown["unit"]["session_id"] != before["unit"]["session_id"])
            .then_some(shown))
    })?;
    let queue = cli(executable, &["queue", "ls", name])?;
    let row = queue["messages"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == accepted["message_id"]))
        .ok_or_else(|| io::Error::other("clear queue row"))?;
    if intervening {
        require(
            row["status"] == "delivery_unknown"
                && row["control_receipt"].is_null()
                && row["native_event_id"].is_null(),
            format!("unreconciled native user was skipped by clear attribution: {row}"),
        )?;
        restart_fixture_service(root, executable, daemon)?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
        }
        let queue = cli(executable, &["queue", "ls", name])?;
        require(
            queue["messages"].as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["id"] == accepted["message_id"]
                        && row["status"] == "delivery_unknown"
                        && row["control_receipt"].is_null()
                        && row["native_event_id"].is_null()
                })
            }),
            "clear attribution changed after restart",
        )?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        require(
            state["received"] == 2
                && state["clear_count"] == 1
                && state["paste_count"] == 2
                && state["enter_count"] == 2,
            format!("intervening clear replayed: {state}"),
        )?;
        cli(executable, &["stop", name])?;
        fs::write(shim, saved)?;
        println!(
            "clear ordering: 1accepted seed input/receipt/public reply, 1intervening native input without submit hook, 1clear boundary, 0false control receipts/replays across service restart"
        );
        return Ok(());
    }
    require(
        row["status"] == "delivered"
            && row["native_event_id"].is_null()
            && row["operation"] == accepted["operation_id"]
            && row["session_id"] == seed["session_id"]
            && row["conversation_revision"] == 0
            && row["control_receipt"]["kind"] == "clear"
            && row["control_receipt"]["session_id"] == changed["unit"]["session_id"]
            && row["control_receipt"]["conversation_revision"] == 1,
        format!("authenticated submitted clear remained unknown or invented a user receipt: {row}"),
    )?;
    let project = airship_engine::runtimes::claude::session::project_key(&workspace)
        .ok_or_else(|| io::Error::other("project"))?;
    let transcripts = root.join("home/.claude/projects").join(project);
    let current = changed["unit"]["session_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("native identity"))?;
    require(
        !transcripts.join(format!("{current}.jsonl")).exists(),
        "clear invented a new transcript",
    )?;
    restart_fixture_service(root, executable, daemon)?;
    cli(
        executable,
        &["wait", name, "--until", "ready", "--timeout", "5"],
    )?;
    let next = send("@reply after clear reply", "after clear reply")?;
    require(
        next["session_id"] == current && next["conversation_revision"] == 1,
        "post-clear input crossed conversation ownership",
    )?;
    cli(executable, &["restart", name])?;
    cli(
        executable,
        &["wait", name, "--until", "ready", "--timeout", "25"],
    )?;
    let continued = send("@reply resumed clear reply", "resumed clear reply")?;
    require(
        continued["session_id"] == current && continued["conversation_revision"] == 1,
        "clear resume changed conversation",
    )?;
    let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
    let received = fs::read_to_string(directory.join("stub-received.jsonl"))?;
    require(
        state["received"] == 3 && state["clear_count"] == 1 && received.lines().count() == 3,
        format!("clear replayed or became user input: {state}"),
    )?;
    cli(executable, &["close", name])?;
    fs::write(shim, saved)?;
    println!(
        "submitted clear: 1 authenticated control receipt without native user event, 3 native inputs/receipts/public replies, deferred next source, exact resume, service restart, successful close, 0 duplicates"
    );
    Ok(())
}

fn cleared_conversation_scenario(
    root: &Path,
    executable: &Path,
    tmux: &Path,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let name = "verified-clear";
    let directory = root.join(name);
    let workspace = root.join("clear-workspace");
    fs::create_dir_all(&workspace)?;
    let shim = root.join("bin/claude");
    let saved_shim = fs::read(&shim)?;
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate claude --session-on-input --edit-on-paste \"$@\"\n",
            quote(&directory),
            quote(&fake)
        ),
    )?;
    let started = cli(
        executable,
        &[
            "start",
            name,
            "--runtime",
            "claude",
            "--idle",
            "--cap",
            "+refresh",
            "--cwd",
            workspace.to_str().ok_or_else(|| io::Error::other("cwd"))?,
        ],
    )?;
    cli(
        executable,
        &["wait", name, "--until", "ready", "--timeout", "5"],
    )?;
    let old_session = started["unit"]["session_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("assigned session"))?;
    let shown = cli(executable, &["show", name])?;
    let immutable = shown["unit"]["unit_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("unit identity"))?;
    let launch = shown["unit"]["launch_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("launch identity"))?;
    let pane = shown["unit"]["pane"]
        .as_str()
        .ok_or_else(|| io::Error::other("pane"))?;
    require(
        envelope(executable, &["refresh", immutable])?["error"]["code"] == "busy"
            && !directory.join("stub-received.jsonl").exists(),
        "automatic clear was not refused before effects",
    )?;
    let key = |args: &[&str]| -> io::Result<()> {
        let mut command = Command::new(tmux);
        command
            .arg("-S")
            .arg(root.join("run/tmux.sock"))
            .args(["send-keys", "-t", pane])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        require(
            OwnedChild::spawn(&mut command)?
                .wait(Duration::from_secs(5))?
                .success(),
            "contained manual input failed",
        )
    };
    key(&["-l", "@reply clear seed reply"])?;
    key(&["Enter"])?;
    wait(|| {
        let transcript = complete_transcript(executable, immutable)?;
        Ok(transcript["events"]
            .as_array()
            .is_some_and(|events| {
                events
                    .iter()
                    .filter(|event| {
                        event["kind"] == "assistant" && event["text"] == "clear seed reply"
                    })
                    .count()
                    == 1
            })
            .then_some(()))
    })?;
    cli(
        executable,
        &["wait", immutable, "--until", "ready", "--timeout", "5"],
    )?;
    let unknown = cli(
        executable,
        &[
            "send",
            immutable,
            "--text",
            "/clear",
            "--queue",
            "--launch-id",
            launch,
            "--conversation-revision",
            "0",
        ],
    )?;
    wait(|| {
        let bytes = match fs::read(directory.join("stub-state.json")) {
            Ok(bytes) => bytes,
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(failure) => return Err(failure),
        };
        let state: Value = serde_json::from_slice(&bytes)?;
        let queue = cli(executable, &["queue", "ls", immutable])?;
        Ok((state["draft"] == "user edited draft"
            && queue["messages"][0]["status"] == "delivery_unknown")
            .then_some(()))
    })?;
    let pending = cli(
        executable,
        &[
            "send",
            immutable,
            "--text",
            "preserve previous conversation pending input",
            "--queue",
            "--conversation-revision",
            "0",
        ],
    )?;
    key(&vec!["BSpace"; "user edited draft".len()])?;
    key(&["-l", "/clear"])?;
    key(&["Enter"])?;
    let renewed = wait(|| {
        let shown = cli(executable, &["show", immutable])?;
        Ok((shown["unit"]["conversation_revision"] == 1
            && shown["unit"]["session_id"]
                .as_str()
                .is_some_and(|session| session != old_session))
        .then_some(shown))
    })?;
    let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
    require(
        renewed["unit"]["launch_id"] == launch
            && renewed["unit"]["session_id"] == state["session_id"],
        "clear changed launch or invented a native identity",
    )?;
    let project = airship_engine::runtimes::claude::session::project_key(&workspace)
        .ok_or_else(|| io::Error::other("project"))?;
    let transcripts = root.join("home/.claude/projects").join(project);
    let new_session = state["session_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("native cleared identity"))?;
    require(
        transcripts.join(format!("{old_session}.jsonl")).is_file()
            && !transcripts.join(format!("{new_session}.jsonl")).exists(),
        "clear lost original transcript or invented its new transcript",
    )?;
    require(
        cli(executable, &["transcript", immutable])?["events"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "clear invented native transcript events",
    )?;
    require(
        envelope(
            executable,
            &[
                "send",
                immutable,
                "--launch-id",
                launch,
                "--conversation-revision",
                "0",
                "--text",
                "stale captured input",
                "--queue",
            ],
        )?["error"]["code"]
            == "busy",
        "same-launch stale conversation accepted input",
    )?;
    restart_fixture_service(root, executable, daemon)?;
    for _ in 0..3 {
        cli(executable, &["tick", "--fast"])?;
    }
    let queue = cli(executable, &["queue", "ls", immutable])?;
    require(
        queue["messages"].as_array().is_some_and(|rows| {
            rows.len() == 2
                && rows[0]["id"] == unknown["message_id"]
                && rows[0]["status"] == "delivery_unknown"
                && rows[1]["id"] == pending["message_id"]
                && rows[1]["status"] == "pending"
                && rows.iter().all(|row| row["conversation_revision"] == 0)
        }),
        "clear moved or lost earlier accepted input",
    )?;
    let received = fs::read_to_string(directory.join("stub-received.jsonl"))?;
    require(
        received.lines().count() == 1
            && serde_json::from_str::<Value>(&received)?["text"] == "@reply clear seed reply"
            && queue["messages"][0]["native_event_id"].is_null()
            && queue["messages"][0]["control_receipt"].is_null(),
        "old input replayed into the cleared conversation",
    )?;
    require(
        cli(executable, &["show", immutable])?["unit"]["conversation_revision"] == 1,
        "clear revision lost across restart",
    )?;
    for (text, reply) in [
        ("@reply manual clear reply", "manual clear reply"),
        (
            "@reply resumed manual clear reply",
            "resumed manual clear reply",
        ),
    ] {
        cli(
            executable,
            &["wait", immutable, "--until", "ready", "--timeout", "25"],
        )?;
        let accepted = cli(
            executable,
            &[
                "send",
                immutable,
                "--text",
                text,
                "--queue",
                "--conversation-revision",
                "1",
            ],
        )?;
        wait(|| {
            let queue = cli(executable, &["queue", "ls", immutable])?;
            let transcript = complete_transcript(executable, immutable)?;
            Ok(queue["messages"]
                .as_array()
                .is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row["id"] == accepted["message_id"]
                            && row["status"] == "delivered"
                            && row["session_id"] == new_session
                            && row["conversation_revision"] == 1
                            && transcript["events"].as_array().is_some_and(|events| {
                                events
                                    .iter()
                                    .filter(|event| {
                                        event["id"] == row["native_event_id"]
                                            && event["kind"] == "user"
                                            && event["text"] == text
                                    })
                                    .count()
                                    == 1
                                    && events
                                        .iter()
                                        .filter(|event| {
                                            event["kind"] == "assistant" && event["text"] == reply
                                        })
                                        .count()
                                        == 1
                            })
                    })
                })
                .then_some(()))
        })?;
        if reply == "manual clear reply" {
            restart_fixture_service(root, executable, daemon)?;
            fs::write(
                &shim,
                fs::read_to_string(&shim)?.replace("--edit-on-paste ", ""),
            )?;
            cli(executable, &["restart", immutable])?;
            require(
                cli(executable, &["show", immutable])?["unit"]["session_id"] == new_session,
                "manual clear resume changed identity",
            )?;
        }
    }
    let queue = cli(executable, &["queue", "ls", immutable])?;
    require(
        queue["messages"][0]["id"] == unknown["message_id"]
            && queue["messages"][0]["status"] == "delivery_unknown"
            && queue["messages"][0]["control_receipt"].is_null()
            && queue["messages"][1]["id"] == pending["message_id"]
            && queue["messages"][1]["status"] == "pending",
        "manual clear falsely settled or retargeted old input",
    )?;
    let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
    require(
        state["received"] == 3
            && state["clear_count"] == 1
            && state["enter_count"] == 4
            && state["paste_count"] == 3,
        format!("manual clear replayed uncertain input: {state}"),
    )?;
    cli(executable, &["stop", immutable])?;
    fs::write(shim, saved_shim)?;
    println!(
        "manual clear: 1 authentic boundary, 1 manual seed plus2accepted inputs/public replies, 2native receipts, unsubmitted clear stays unknown, 2original queue rows retained, deferred next source, exact resume and service restart, 0replays"
    );
    Ok(())
}

fn unobserved_native_input_scenario(
    root: &Path,
    executable: &Path,
    tmux: &Path,
    runtime: &str,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let name = format!("unobserved-first-{runtime}");
    let directory = root.join(&name);
    let workspace = root.join(format!("{name}-workspace"));
    fs::create_dir_all(&workspace)?;
    let shim = root.join(format!("bin/{runtime}"));
    let saved = fs::read(&shim)?;
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\ncase \"$1\" in auth|debug|status|models|--version|--help) exit 0;; login) [ \"$2\" = status ] && exit 0;; esac\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} --session-on-input --hooks-disabled \"$@\"\n",
            quote(&directory),
            quote(&fake)
        ),
    )?;
    cli(
        executable,
        &[
            "start",
            &name,
            "--runtime",
            runtime,
            "--idle",
            "--cwd",
            workspace.to_str().ok_or_else(|| io::Error::other("cwd"))?,
        ],
    )?;
    cli(
        executable,
        &["wait", &name, "--until", "ready", "--timeout", "5"],
    )?;
    let before = cli(executable, &["show", &name])?;
    let pane = before["unit"]["pane"]
        .as_str()
        .ok_or_else(|| io::Error::other("pane"))?;
    drop(daemon.take());
    for args in [vec!["-l", "@exit 17"], vec!["Enter"]] {
        let mut command = Command::new(tmux);
        command
            .arg("-S")
            .arg(root.join("run/tmux.sock"))
            .args(["send-keys", "-t", pane])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        require(
            OwnedChild::spawn(&mut command)?
                .wait(Duration::from_secs(5))?
                .success(),
            "contained native input failed",
        )?;
    }
    let state = wait(|| {
        let bytes = match fs::read(directory.join("stub-state.json")) {
            Ok(bytes) => bytes,
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(failure) => return Err(failure),
        };
        let state: Value = serde_json::from_slice(&bytes)?;
        Ok((state["received"] == 1 && state["session_id"].is_string()).then_some(state))
    })?;
    let native = state["session_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("native session"))?;
    wait(|| {
        let mut command = Command::new(tmux);
        let output = directory.join("pane-dead");
        command
            .arg("-S")
            .arg(root.join("run/tmux.sock"))
            .args(["display-message", "-p", "-t", pane, "#{pane_dead}"])
            .stdin(Stdio::null())
            .stdout(fs::File::create(&output)?)
            .stderr(Stdio::null());
        require(
            OwnedChild::spawn(&mut command)?
                .wait(Duration::from_secs(5))?
                .success(),
            "native exit inspection failed",
        )?;
        Ok((fs::read(output)? == b"1\n").then_some(()))
    })?;
    restart_fixture_service(root, executable, daemon)?;
    let cached = cli(executable, &["show", &name])?;
    require(
        cached["unit"]["session_id"] == before["unit"]["session_id"]
            && cached["unit"]["observation_complete"] != true,
        "fixture bound unobserved native input before restart",
    )?;
    let refused = envelope(executable, &["restart", &name])?;
    require(
        refused["error"]["code"] == "busy",
        format!("unobserved native conversation restarted: {refused}"),
    )?;
    let after = cli(executable, &["show", &name])?;
    require(
        after["unit"]["launch_id"] == before["unit"]["launch_id"]
            && after["unit"]["session_id"] == before["unit"]["session_id"],
        "restart refusal replaced original identity",
    )?;
    let adapter = match runtime {
        "claude" => airship_engine::runtimes::ReadAdapter::Claude,
        "codex" => airship_engine::runtimes::ReadAdapter::Codex,
        _ => return Err(io::Error::other("native adapter")),
    };
    let config = root.join(format!("home/.{runtime}"));
    let path = adapter
        .retained_transcript(&config, &workspace, native)
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("retained native transcript"))?;
    let transcript = adapter
        .read_transcript(&path, native)
        .map_err(io::Error::other)?;
    require(
        transcript
            .events
            .iter()
            .filter(|event| event["kind"] == "user" && event["text"] == "@exit 17")
            .count()
            == 1,
        "unobserved native input disappeared",
    )?;
    if before["unit"]["session_id"].is_null() {
        let public = cli(executable, &["transcript", &name])?;
        require(
            public["session_id"].is_null()
                && public["events"].as_array().is_some_and(Vec::is_empty),
            "unobserved identity was invented for public transcript",
        )?;
        require(
            envelope(executable, &["transcript", &name, "--session", native])?["error"]["code"]
                == "invalid_value",
            "unbound native identity acquired retained ownership without proof",
        )?;
    } else {
        let public = cli(executable, &["transcript", &name, "--session", native])?;
        require(
            public["events"].as_array().is_some_and(|events| {
                events
                    .iter()
                    .filter(|event| event["kind"] == "user" && event["text"] == "@exit 17")
                    .count()
                    == 1
            }),
            "retained assigned conversation lost public history",
        )?;
    }
    require(
        fs::read_to_string(directory.join("stub-received.jsonl"))?
            .lines()
            .count()
            == 1,
        "unobserved native input replayed",
    )?;
    cli(executable, &["stop", &name])?;
    fs::write(shim, saved)?;
    println!(
        "unobserved input {runtime}: 1 native input while service offline, 1 authentic transcript, unchanged cached identity/launch, 0 fresh restarts/replays"
    );
    Ok(())
}

fn unused_restart_scenario(
    root: &Path,
    executable: &Path,
    runtime: &str,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let name = format!("unused-restart-{runtime}");
    let directory = root.join(&name);
    let workspace = root.join(format!("{name}-workspace"));
    fs::create_dir_all(&workspace)?;
    let shim = root.join(format!("bin/{runtime}"));
    let saved = fs::read(&shim)?;
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    let launch = |crash: bool| {
        format!(
            "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} --session-on-input {} \"$@\"\n",
            quote(&directory),
            quote(&fake),
            if crash { "--crash-before-input" } else { "" }
        )
    };
    fs::write(&shim, launch(true))?;
    let started = cli(
        executable,
        &[
            "start",
            &name,
            "--runtime",
            runtime,
            "--idle",
            "--cwd",
            workspace.to_str().ok_or_else(|| io::Error::other("cwd"))?,
        ],
    )?;
    cli(
        executable,
        &["wait", &name, "--until", "exited", "--timeout", "10"],
    )?;
    require(
        !directory.join("stub-received.jsonl").exists(),
        "crashed unused runtime received input",
    )?;
    let text = "@reply restored unused conversation";
    let accepted = cli(executable, &["send", &name, "--text", text, "--queue"])?;
    let before = cli(executable, &["queue", "ls", &name])?;
    require(
        before["messages"][0]["id"] == accepted["message_id"]
            && before["messages"][0]["status"] == "pending",
        "unused crash did not retain original pending input",
    )?;
    let absent = cli(executable, &["transcript", &name])?;
    require(
        absent["events"].as_array().is_some_and(Vec::is_empty),
        "unused crash invented a transcript",
    )?;
    fs::write(&shim, launch(false))?;
    restart_fixture_service(root, executable, daemon)?;
    let restarted = cli(executable, &["restart", &name])?;
    require(
        restarted["resumed"] == false
            && (started["unit"]["session_id"].is_null()
                || restarted["session_id"] == started["unit"]["session_id"]),
        "unused crash restart resumed or replaced its assigned identity",
    )?;
    wait(|| {
        let shown = cli(executable, &["show", &name])?;
        let queue = cli(executable, &["queue", "ls", &name])?;
        let transcript = cli(executable, &["transcript", &name])?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        Ok((shown["unit"]["session_id"].is_string()
            && shown["unit"]["session_id"] == state["session_id"]
            && shown["spec"]["session_id"] == state["session_id"]
            && queue["messages"][0]["id"] == accepted["message_id"]
            && queue["messages"][0]["status"] == "delivered"
            && transcript["events"].as_array().is_some_and(|events| {
                events
                    .iter()
                    .filter(|event| {
                        event["kind"] == "user"
                            && event["text"] == text
                            && event["id"] == queue["messages"][0]["native_event_id"]
                    })
                    .count()
                    == 1
                    && events
                        .iter()
                        .filter(|event| {
                            event["kind"] == "assistant"
                                && event["text"] == "restored unused conversation"
                        })
                        .count()
                        == 1
            }))
        .then_some(()))
    })?;
    let received = fs::read_to_string(directory.join("stub-received.jsonl"))?;
    require(
        received.lines().count() == 1 && serde_json::from_str::<Value>(&received)?["text"] == text,
        "unused crash input duplicated or changed",
    )?;
    let argv: Vec<String> = serde_json::from_slice(&fs::read(directory.join("stub-argv.json"))?)?;
    require(
        !argv
            .iter()
            .any(|arg| matches!(arg.as_str(), "--resume" | "resume")),
        "unused crash passed a nonexistent conversation to resume",
    )?;
    cli(executable, &["close", &name])?;
    fs::write(shim, saved)?;
    println!(
        "unused restart {runtime}: 0 inputs before crash, same assigned identity, 1 original pending row, 1 native input, 1 receipt, 1 public reply, 0 duplicates"
    );
    Ok(())
}

fn parallel_render_probe(root: &Path, executable: &Path, primary: &Path) -> io::Result<()> {
    let directory = root.join("parallel-render");
    let shim = root.join("bin/claude");
    let original = fs::read(&shim)?;
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate claude --session-on-input --hooks-disabled \"$@\"\n",
            quote(&directory),
            quote(&fake)
        ),
    )?;
    let started = cli(
        executable,
        &["start", "parallel-render", "--idle", "--runtime", "claude"],
    );
    fs::write(&shim, original)?;
    started?;
    cli(
        executable,
        &[
            "wait",
            "parallel-render",
            "--until",
            "ready",
            "--timeout",
            "5",
        ],
    )?;
    cli(
        executable,
        &[
            "send",
            "parallel-render",
            "--text",
            "@reply parallel reply",
            "--queue",
        ],
    )?;
    wait(|| {
        let queue = cli(executable, &["queue", "ls", "parallel-render"])?;
        Ok((queue["messages"][0]["status"] == "delivered").then_some(()))
    })?;
    let primary: Value = serde_json::from_slice(&fs::read(primary.join("stub-state.json"))?)?;
    require(
        primary["status"] == "busy" && primary["received"] == 0,
        "unrelated delivery waited for the busy input",
    )?;
    let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
    let page = complete_transcript(executable, "parallel-render")?;
    require(
        state["received"] == 1
            && state["enter_count"] == 1
            && page["session_id"] == state["session_id"]
            && page["events"].as_array().is_some_and(|events| {
                events
                    .iter()
                    .any(|event| event["kind"] == "assistant" && event["text"] == "parallel reply")
            }),
        "parallel delivery lost its native identity or reply",
    )?;
    cli(executable, &["close", "parallel-render"])?;
    println!(
        "parallel render: 1 native input, 1 receipt, 1 public reply while another input remained busy"
    );
    Ok(())
}

fn first_message_scenario(
    root: &Path,
    executable: &Path,
    tmux: &Path,
    runtime: &str,
    mode: &str,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let name = if mode.starts_with("move-activity") {
        format!("activity-{runtime}")
    } else if mode.starts_with("move-continuation") || mode == "move-trust" {
        format!("move-input-{runtime}-{}", mode.ends_with("unknown"))
    } else {
        format!("first-message-{runtime}-{mode}")
    };
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    let directory = root.join("first-message");
    let workspace = root.join("first-workspace");
    fs::create_dir_all(&workspace)?;
    let shim = root.join(format!("bin/{runtime}"));
    let previous_shim = fs::read(&shim)?;
    let header = matches!(
        mode,
        "header"
            | "legacy-unsubmitted"
            | "header-missing"
            | "header-delayed"
            | "receipt-partial"
            | "receipt-unavailable"
            | "receipt-limit"
            | "receipt-oversize"
            | "presubmit-exact"
            | "presubmit-space"
            | "presubmit-refused"
    );
    let session_option = if header { "" } else { "--session-on-input" };
    let options = match mode {
        "render" | "draft" | "draft-cleared" => "--hooks-disabled --paste-render-delay-ms=3000",
        "render-narrow" => "--hooks-disabled --paste-render-delay-ms=3000 --columns=32",
        "render-edit" | "draft-edit" => {
            "--hooks-disabled --paste-render-delay-ms=3000 --edit-on-paste"
        }
        "render-timeout" | "draft-timeout" => {
            "--hooks-disabled --paste-render-delay-ms=3000 --never-render-paste"
        }
        "render-conflict" => {
            "--hooks-disabled --paste-render-delay-ms=3000 --source-conflict-on-paste"
        }
        "legacy-unsubmitted" => "--hooks-disabled --edit-on-paste --paste-render-delay-ms=3000",
        "render-stale" => "--hooks-disabled --paste-render-delay-ms=3000",
        "render-busy" => "--hooks-disabled --paste-busy-ms=8000",
        "render-hook" => "--paste-busy-ms=8000 --paste-busy-hook",
        "render-torn" => "--hooks-disabled --paste-torn-ms=150",
        "move-ready" if runtime == "codex" => "--hooks-disabled",
        "disabled" | "header" => "--hooks-disabled",
        "header-paste" => "--hooks-disabled --header-on-paste",
        "header-missing" => "--session-record-disabled --startup-hook-missing",
        "header-delayed" => "--session-record-disabled --startup-hook-delayed",
        "delayed" => "--startup-hook-delayed",
        "crash" => "--crash-on-input",
        "edit" => "--edit-on-paste",
        "recovery-unknown" => "--edit-on-paste --hooks-disabled --paste-render-delay-ms=3000",
        "recovery-pending" => "--hooks-disabled",
        "collapsed" => "--collapse-paste --paste-render-delay-ms=3000",
        "receipt-mismatch" => "--hooks-disabled --receipt-case=mismatch",
        "receipt-multiblock" => "--hooks-disabled --receipt-case=multiblock",
        "receipt-limit" | "receipt-late-limit" => "--hooks-disabled --receipt-case=limit",
        "receipt-unbound" => "--hooks-disabled --hold-receipt --receipt-case=unbound",
        "receipt-oversize" => "--hooks-disabled --receipt-case=oversize",
        "receipt-partial" => "--hooks-disabled --receipt-case=partial",
        "receipt-unavailable" => "--hooks-disabled --hold-receipt",
        "receipt-large" => "--hooks-disabled --collapse-paste",
        "presubmit-exact" | "presubmit-space" | "presubmit-refused" => {
            "--paste-render-delay-ms=3000 --never-render-paste"
        }
        "held" => "--hold-receipt --hooks-disabled",
        _ => "",
    };
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\ncase \"$1\" in auth|debug|status|models|--version|--help) exit 0;; login) [ \"$2\" = status ] && exit 0;; esac\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} {session_option} {options} \"$@\"\n",
            quote(&directory),
            quote(&fake)
        ),
    )?;
    let session_directory = root.join("home/.codex/sessions");
    let rollout_files = || -> io::Result<Vec<PathBuf>> {
        let mut paths = match fs::read_dir(&session_directory) {
            Ok(entries) => entries
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<io::Result<Vec<_>>>()?,
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(failure) => return Err(failure),
        };
        paths.sort();
        Ok(paths)
    };
    let before_files = rollout_files()?;
    let started = cli(
        executable,
        &[
            "start",
            &name,
            "--runtime",
            runtime,
            "--idle",
            "--cwd",
            workspace.to_str().ok_or_else(|| io::Error::other("cwd"))?,
        ],
    )?;
    require(
        header || started["unit"]["session_id"].is_null() == (runtime == "codex"),
        "fresh start invented a session",
    )?;
    let mut resize = Command::new(tmux);
    resize
        .arg("-S")
        .arg(root.join("run/tmux.sock"))
        .args([
            "resize-window",
            "-t",
            started["unit"]["pane"]
                .as_str()
                .ok_or_else(|| io::Error::other("fixture pane"))?,
            "-x",
            if mode == "render-narrow" { "32" } else { "80" },
            "-y",
            "60",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    require(
        OwnedChild::spawn(&mut resize)?
            .wait(Duration::from_secs(5))?
            .success(),
        "fixture composer resize failed",
    )?;

    let absent_before_input = || -> io::Result<()> {
        if header {
            return Ok(());
        }
        if runtime == "claude" {
            let session = started["unit"]["session_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("assigned session"))?;
            let project = airship_engine::runtimes::claude::session::project_key(&workspace)
                .ok_or_else(|| io::Error::other("project key"))?;
            require(
                !root
                    .join("home/.claude/projects")
                    .join(project)
                    .join(format!("{session}.jsonl"))
                    .exists(),
                "preallocated transcript created before input",
            )
        } else {
            require(
                rollout_files()? == before_files,
                "rollout created before input",
            )
        }
    };
    absent_before_input()?;
    cli(
        executable,
        &["wait", &name, "--until", "ready", "--timeout", "5"],
    )?;
    absent_before_input()?;
    let mut shown = cli(executable, &["show", &name])?;
    if runtime == "codex" && mode == "disabled" {
        let refused = envelope(executable, &["move", "check", &name, "--to", "local"])?;
        require(
            refused
                .to_string()
                .contains("native conversation is not established"),
            "unused no-ID move did not explain its refusal",
        )?;
        require(
            cli(executable, &["show", &name])?["unit"]["launch_id"] == shown["unit"]["launch_id"],
            "move preflight changed unused launch",
        )?;
    }
    if header {
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        require(
            shown["unit"]["observation_complete"] == true
                && shown["unit"]["session_id"] == state["session_id"]
                && state["received"] == 0,
            "header source was not authentically bound before input",
        )?;
    } else {
        require(
            shown["unit"]["session_id"] == started["unit"]["session_id"]
                && shown["unit"]["observation_complete"] == false,
            "ready invented a session or complete transcript",
        )?;
    }
    require(
        !directory.join("stub-received.jsonl").exists(),
        "runtime received input before send",
    )?;
    let absent = cli(executable, &["transcript", &name])?;
    require(
        if header {
            absent["events"]
                .as_array()
                .is_some_and(|events| events.iter().all(|event| event["kind"] == "notice"))
                && absent["session_id"] == shown["unit"]["session_id"]
        } else {
            absent["events"].as_array().is_some_and(Vec::is_empty)
                && matches!(
                    absent["reason"].as_str(),
                    Some("session_unknown" | "transcript_missing")
                )
        },
        "first transcript exists before input",
    )?;
    restart_fixture_service(root, executable, daemon)?;
    let initial_native = shown["unit"]["session_id"].clone();
    let restarted = cli(executable, &["restart", &name])?;
    shown = cli(executable, &["show", &name])?;
    require(
        restarted["resumed"] == header && shown["unit"]["session_id"] == initial_native,
        "unused restart changed identity or claimed native resume",
    )?;
    cli(
        executable,
        &["wait", &name, "--until", "ready", "--timeout", "5"],
    )?;
    let (input, mut follow_input) = std::io::pipe()?;
    let follow_output = root.join("first-follow.jsonl");
    let mut command = Command::new(executable);
    command
        .args(["transcript", &name, "--follow", "--json"])
        .stdin(Stdio::from(input))
        .stdout(fs::File::create(&follow_output)?)
        .stderr(fs::File::create(root.join("first-follow.stderr"))?);
    let mut follower = OwnedChild::spawn(&mut command)?;
    thread::sleep(Duration::from_millis(700));
    let pane = shown["unit"]["pane"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing pane"))?;
    let launch = shown["unit"]["launch_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing launch"))?;
    let stamp = |launch: &str| -> io::Result<()> {
        let mut command = Command::new(tmux);
        command
            .arg("-S")
            .arg(root.join("run/tmux.sock"))
            .args(["set-option", "-p", "-t", pane, "@airship_launch", launch])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        require(
            OwnedChild::spawn(&mut command)?
                .wait(Duration::from_secs(5))?
                .success(),
            "fixture launch stamp failed",
        )
    };
    stamp("stale-launch")?;
    let stale = envelope(executable, &["send", &name, "--text", "must not deliver"])?;
    require(
        stale["ok"] == false && !directory.join("stub-received.jsonl").exists(),
        "stale launch delivered input",
    )?;
    stamp(launch)?;
    let immutable = shown["unit"]["unit_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("immutable unit target"))?;
    require(
        envelope(
            executable,
            &[
                "send",
                immutable,
                "--launch-id",
                "stale-launch",
                "--text",
                "must not accept",
                "--queue",
            ],
        )?["ok"]
            == false,
        "stale launch accepted queued input",
    )?;
    require(
        cli(executable, &["queue", "ls", immutable])?["messages"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "stale launch changed the queue",
    )?;
    if mode.starts_with("draft") {
        cli(
            executable,
            &["wait", &name, "--until", "ready", "--timeout", "5"],
        )?;
    }
    let first_text = "  leading and trailing  \n\tfn code() {\n\t  value\n}\n@reply first native reply\n@tokens 7\nUnicode input: λ界🙂 café λ界🙂 café λ界🙂 café λ界🙂 café λ界🙂 café λ界🙂 café λ界🙂 café\n> quoted input  \nalpha\nbeta\ngamma\ndelta\nepsilon\nzeta\n";
    let large_text = if mode == "receipt-large" {
        "large complete native input ".repeat(1024)
    } else {
        String::new()
    };
    let payload = format!(
        "{large_text}{first_text}\u{a0}Payload spacing\u{a0}\n/fixture/workspace/{}\n",
        "long-unbroken-segment".repeat(10)
    );
    let text = if mode == "legacy-unsubmitted" {
        "@reply legacy exact reply"
    } else {
        payload.as_str()
    };
    let native_text = if matches!(mode, "collapsed" | "receipt-large") {
        let native = text.replace('\t', "    ");
        if runtime == "codex" {
            native.trim().to_owned()
        } else {
            native
        }
    } else {
        text.to_owned()
    };
    let displayed = native_text.as_str();
    let conversation_revision = shown["unit"]["conversation_revision"]
        .as_u64()
        .ok_or_else(|| io::Error::other("conversation revision missing"))?
        .to_string();
    if mode == "recovery-pending" {
        stamp("held-launch")?;
    }
    let receipt_source = if matches!(mode, "receipt-partial" | "receipt-unavailable") {
        let ready = cli(executable, &["show", immutable])?;
        Some(PathBuf::from(
            ready["unit"]["transcript"]
                .as_str()
                .ok_or_else(|| io::Error::other("ready bound receipt source"))?,
        ))
    } else {
        None
    };
    let acceptance_started = Instant::now();
    let draft = mode.starts_with("draft");
    let sent = envelope(
        executable,
        &[
            "send",
            immutable,
            "--launch-id",
            launch,
            "--conversation-revision",
            &conversation_revision,
            "--text",
            text,
            if draft { "--draft" } else { "--queue" },
        ],
    )?;
    let acceptance_ms = acceptance_started.elapsed().as_millis();
    if sent["ok"] != true && !matches!(mode, "draft-edit" | "draft-timeout") {
        fs::write(
            root.join("first-paste-screen.json"),
            serde_json::to_vec(&envelope(executable, &["peek", &name])?)?,
        )?;
        return Err(io::Error::other(format!("first send failed: {sent}")));
    }
    if !draft {
        require(
            sent["data"]["result"] == "queued"
                && sent["data"]["status"] == "pending"
                && sent["data"]["operation_id"].is_string()
                && sent["data"]["revision"].is_u64(),
            "queued send did not acknowledge durable acceptance independently of native delivery",
        )?;
    } else if mode == "draft" {
        require(
            sent["data"]["result"] == "drafted",
            "delayed draft placement was not confirmed",
        )?;
    }
    if !draft {
        println!(
            "first acceptance {runtime} {mode}: {acceptance_ms} ms, queued pending with operation identity"
        );
    } else {
        println!("draft placement {runtime} {mode}: {acceptance_ms} ms");
    }
    let message = if draft {
        cli(executable, &["queue", "ls", immutable])?["messages"][0]["id"].clone()
    } else {
        sent["data"]["message_id"].clone()
    };
    require(
        message.is_string(),
        "acceptance omitted its message identity",
    )?;
    if mode == "header-paste" {
        wait(|| {
            let state: Value = match fs::read(directory.join("stub-state.json")) {
                Ok(bytes) => serde_json::from_slice(&bytes)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            require(
                state["received"].as_u64().unwrap_or(0) == 0
                    && state["enter_count"].as_u64().unwrap_or(0) == 0,
                "header fixture received Enter before authenticated binding",
            )?;
            let shown = cli(executable, &["show", immutable])?;
            Ok((state["header_on_paste"] == true
                && shown["unit"]["session_id"] == state["session_id"]
                && shown["unit"]["observation_complete"] == true)
                .then_some(()))
        })?;
        fs::write(directory.join("release-header"), b"release")?;
    }
    if mode == "render-hook" {
        wait(|| {
            let state: Value = match fs::read(directory.join("stub-state.json")) {
                Ok(bytes) => serde_json::from_slice(&bytes)?,
                Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(failure) => return Err(failure),
            };
            Ok((state["busy_drawn"] == true).then_some(()))
        })?;
        parallel_render_probe(root, executable, &directory)?;
        wait(|| {
            let connection = rusqlite::Connection::open_with_flags(
                root.join("home/.airship/state/control.sqlite3"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(io::Error::other)?;
            let data: String = connection
                .query_row(
                    "SELECT data FROM runtime_observations WHERE unit=?1",
                    [immutable],
                    |row| row.get(0),
                )
                .map_err(io::Error::other)?;
            let data: Value = serde_json::from_str(&data)?;
            let state: Value =
                serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
            require(
                state["received"] == 0 && state["enter_count"].as_u64().unwrap_or(0) == 0,
                "input crossed the authenticated busy hook",
            )?;
            Ok((data["notify_type"] == "synthetic_render_ready"
                && data["session_id"] == state["session_id"]
                && state["busy_hook_completed"] == true)
                .then_some(()))
        })?;
        fs::write(directory.join("release-ready"), [])?;
    }
    if mode == "receipt-unbound" {
        wait(|| {
            let bytes = match fs::read(directory.join("stub-state.json")) {
                Ok(bytes) => bytes,
                Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(failure) => return Err(failure),
            };
            let state: Value = serde_json::from_slice(&bytes)?;
            Ok((state["received"] == 1 && state["status"] == "busy").then_some(()))
        })?;
        drop(follow_input);
        require(
            follower.wait(Duration::from_secs(5))?.success(),
            "unbound follower did not stop before service restart",
        )?;
        drop(daemon.take());
        fs::write(directory.join("release-receipt"), [])?;
        wait(|| {
            let state: Value =
                serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
            Ok((state["last_message"] == "first native reply").then_some(()))
        })?;
        restart_fixture_service(root, executable, daemon)?;
        let (input, resumed_input) = std::io::pipe()?;
        follow_input = resumed_input;
        let mut resumed_follow = Command::new(executable);
        resumed_follow
            .args(["transcript", &name, "--follow", "--json"])
            .stdin(Stdio::from(input))
            .stdout(fs::File::create(&follow_output)?)
            .stderr(fs::File::create(root.join("first-follow.stderr"))?);
        follower = OwnedChild::spawn(&mut resumed_follow)?;
    }
    if mode == "legacy-unsubmitted" {
        wait(|| {
            let row = cli(executable, &["queue", "ls", immutable])?["messages"][0].clone();
            Ok((row["error"]["details"]["receipt_closed"] == true
                && row.to_string().contains("mismatch persisted"))
            .then_some(()))
        })?;
        let operation = sent["data"]["operation_id"].clone();
        drop(follow_input);
        require(
            follower.wait(Duration::from_secs(5))?.success(),
            "legacy follower did not stop",
        )?;
        drop(daemon.take());
        {
            use std::os::unix::fs::MetadataExt;
            let home = root.join("home/.airship");
            let paths = airship_engine::paths::Paths::resolve(&home, fs::metadata(&home)?.uid())
                .map_err(io::Error::other)?;
            let _owner = paths.acquire_owner().map_err(io::Error::other)?;
            let connection = rusqlite::Connection::open(home.join("state/control.sqlite3"))
                .map_err(io::Error::other)?;
            let attempt: String = connection.query_row(
                "SELECT id FROM delivery_attempts WHERE unit=?1 AND json_extract(payload,'$.message')=?2",
                rusqlite::params![immutable, message.as_str()], |row| row.get(0)
            ).map_err(io::Error::other)?;
            connection.execute(
                "UPDATE delivery_attempts SET payload=json_remove(payload,'$.receipt_rule','$.submit_intended','$.receipt_closed','$.receipt_diagnostic') WHERE id=?1 AND confirmed=0",
                [&attempt]
            ).map_err(io::Error::other)?;
            connection
                .execute(
                    "DELETE FROM delivery_receipt_owners WHERE unit=?1",
                    [immutable],
                )
                .map_err(io::Error::other)?;
            connection.execute("UPDATE delivery_queues SET payload=json_remove(payload,'$.messages[0].error') WHERE unit=?1", [immutable]).map_err(io::Error::other)?;
        }
        restart_fixture_service(root, executable, daemon)?;
        let key = |args: &[&str]| -> io::Result<()> {
            let mut command = Command::new(tmux);
            command
                .arg("-S")
                .arg(root.join("run/tmux.sock"))
                .args(["send-keys", "-t", pane])
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            require(
                OwnedChild::spawn(&mut command)?
                    .wait(Duration::from_secs(5))?
                    .success(),
                "legacy manual input failed",
            )
        };
        key(&vec!["BSpace"; "user edited draft".len()])?;
        let other = "@reply other manual reply";
        for (manual, reply) in [(other, "other manual reply"), (text, "legacy exact reply")] {
            key(&["-l", manual])?;
            key(&["Enter"])?;
            wait(|| {
                let state: Value =
                    serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
                let page = complete_transcript(executable, immutable)?;
                Ok((state["status"] == "idle"
                    && page["events"].as_array().is_some_and(|events| {
                        events
                            .iter()
                            .any(|event| event["kind"] == "user" && event["text"] == manual)
                            && events
                                .iter()
                                .any(|event| event["kind"] == "assistant" && event["text"] == reply)
                    }))
                .then_some(()))
            })?;
        }
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
        }
        let before = cli(executable, &["queue", "ls", immutable])?;
        require(
            before["messages"][0]["status"] == "delivery_unknown"
                && before["messages"][0]["native_event_id"].is_null()
                && before["messages"][0]["error"]["details"]["receipt_closed"] == true,
            "legacy attempt without submit proof claimed later manual input",
        )?;
        restart_fixture_service(root, executable, daemon)?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
        }
        let after = cli(executable, &["queue", "ls", immutable])?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        let received: Vec<Value> = fs::read_to_string(directory.join("stub-received.jsonl"))?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        require(
            after["messages"][0] == before["messages"][0]
                && after["messages"][0]["id"] == message
                && after["messages"][0]["text"] == text
                && after["messages"][0]["operation"] == operation
                && state["paste_count"] == 1
                && state["received"] == 2
                && state["enter_count"] == 2
                && received.len() == 2
                && received[0]["text"] == other
                && received[1]["text"] == text
                && cli(executable, &["show", immutable])?["unit"]["session_id"]
                    == state["session_id"],
            "legacy upgrade changed original work, native identity or replayed input",
        )?;
        cli(executable, &["stop", immutable])?;
        fs::write(&shim, previous_shim)?;
        fs::remove_dir_all(&directory)?;
        println!(
            "legacy upgrade {runtime}: 2 manual inputs, 2 public replies, 0 attempt receipts, 0 service Enter/replay, original queue/operation/session retained across restart"
        );
        return Ok(());
    }
    if mode.starts_with("presubmit-") {
        wait(|| {
            let bytes = match fs::read(directory.join("stub-state.json")) {
                Ok(bytes) => bytes,
                Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(failure) => return Err(failure),
            };
            let state: Value = serde_json::from_slice(&bytes)?;
            Ok((state["render_pending"] == true && state["paste_count"] == 1).then_some(()))
        })?;
        if mode == "presubmit-refused" {
            let until = Instant::now() + Duration::from_secs(35);
            loop {
                let row = cli(executable, &["queue", "ls", immutable])?["messages"][0].clone();
                if row["error"]["details"]["receipt_closed"] == true
                    && row.to_string().contains("deadline expired")
                {
                    break;
                }
                require(
                    Instant::now() < until,
                    "manual input preceded the durable render refusal",
                )?;
                thread::sleep(Duration::from_millis(100));
            }
            require(
                acceptance_started.elapsed() >= Duration::from_secs(30),
                "manual input did not wait for the render deadline",
            )?;
            require(
                !directory.join("stub-received.jsonl").exists(),
                "refused attempt reached Enter",
            )?;
        }
        let manual = if mode == "presubmit-space" {
            format!("{text} ")
        } else {
            text.to_owned()
        };
        let key = |args: &[&str]| -> io::Result<()> {
            let mut command = Command::new(tmux);
            command
                .arg("-S")
                .arg(root.join("run/tmux.sock"))
                .args(["send-keys", "-t", pane])
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            require(
                OwnedChild::spawn(&mut command)?
                    .wait(Duration::from_secs(5))?
                    .success(),
                "manual receipt input failed",
            )
        };
        if mode == "presubmit-space" {
            key(&["-l", " "])?;
        }
        key(&["Enter"])?;
        let transcript = wait(|| {
            let page = cli(executable, &["transcript", immutable])?;
            Ok(page["events"]
                .as_array()
                .is_some_and(|events| {
                    events.iter().any(|event| {
                        event["kind"] == "assistant" && event["text"] == "first native reply"
                    })
                })
                .then_some(page))
        })?;
        let native = cli(executable, &["show", immutable])?["unit"]["session_id"].clone();
        require(
            native.is_string(),
            "manual input has no authentic native identity",
        )?;
        require(
            transcript["events"].as_array().is_some_and(|events| {
                events
                    .iter()
                    .filter(|event| event["kind"] == "user" && event["text"] == manual)
                    .count()
                    == 1
            }),
            "manual public input missing or duplicated",
        )?;
        let before = wait(|| {
            let queue = cli(executable, &["queue", "ls", immutable])?;
            Ok((queue["messages"][0]["status"] == "delivered"
                || queue["messages"][0]["error"]["details"]["receipt_closed"] == true)
                .then_some(queue))
        })?;
        fs::write(
            root.join("receipt-presubmit-queue.json"),
            serde_json::to_vec(&before)?,
        )?;
        require(
            before["messages"][0]["status"] == "delivery_unknown"
                && before["messages"][0]["error"]["details"]["receipt_closed"] == true,
            "manual input confirmed an attempt that never reached Enter",
        )?;
        drop(follow_input);
        require(
            follower.wait(Duration::from_secs(5))?.success(),
            "manual receipt follower did not stop on EOF",
        )?;
        restart_fixture_service(root, executable, daemon)?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
        }
        let after = cli(executable, &["queue", "ls", immutable])?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        let received: Vec<Value> = fs::read_to_string(directory.join("stub-received.jsonl"))?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        require(
            after["messages"][0] == before["messages"][0]
                && after["messages"][0]["id"] == message
                && after["messages"][0]["text"] == text
                && state["paste_count"] == 1
                && state["received"] == 1
                && state["enter_count"] == 1
                && received.len() == 1
                && received[0]["text"] == manual
                && cli(executable, &["show", immutable])?["unit"]["session_id"] == native,
            "manual receipt boundary changed original input or replayed after restart",
        )?;
        cli(executable, &["stop", immutable])?;
        fs::write(&shim, previous_shim)?;
        fs::remove_dir_all(&directory)?;
        println!(
            "first message {runtime} {mode}: 1 paste, 1 raw Enter from manual input, 0 additional Enter, 1 native input, 1 public reply, 0 attempt receipts/replays across service restart"
        );
        return Ok(());
    }
    if mode.starts_with("recovery-") {
        let status = if mode == "recovery-pending" {
            "pending"
        } else {
            "delivery_unknown"
        };
        wait(|| {
            let queue = cli(executable, &["queue", "ls", immutable])?;
            if status == "pending" {
                require(
                    !directory.join("stub-received.jsonl").exists(),
                    "held pending input was submitted",
                )?;
                return Ok((queue["messages"][0]["status"] == status).then_some(()));
            }
            let bytes = match fs::read(directory.join("stub-state.json")) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            let state: Value = serde_json::from_slice(&bytes)?;
            Ok(
                (queue["messages"][0]["status"] == status && state["draft"] == "user edited draft")
                    .then_some(()),
            )
        })?;
        drop(follow_input);
        require(
            follower.wait(Duration::from_secs(5))?.success(),
            "recovery follower did not stop on EOF",
        )?;
        drop(daemon.take());
        stamp(launch)?;
        launch_recovery::run(root, tmux, &name, status)?;
        launch_recovery::adopted_probe(root, &name)?;
        launch_recovery::service_probe(root, executable, tmux, &name, daemon)?;
        let (input, resumed_input) = std::io::pipe()?;
        follow_input = resumed_input;
        let mut resumed_follow = Command::new(executable);
        resumed_follow
            .args(["transcript", &name, "--follow", "--json"])
            .stdin(Stdio::from(input))
            .stdout(fs::File::create(&follow_output)?)
            .stderr(fs::File::create(root.join("first-follow.stderr"))?);
        follower = OwnedChild::spawn(&mut resumed_follow)?;
    }
    if mode == "held" {
        require(
            acceptance_ms < 3000,
            "queued ACK waited for the withheld native receipt",
        )?;
        wait(|| Ok(directory.join("stub-received.jsonl").exists().then_some(())))?;
        absent_before_input()?;
        let queue = cli(executable, &["queue", "ls", immutable])?;
        require(
            queue["messages"][0]["id"] == message
                && queue["messages"][0]["operation"] == sent["data"]["operation_id"]
                && queue["messages"][0]["status"] == "delivering"
                && queue["messages"][0]["text"] == text,
            "withheld receipt lost original armed acceptance",
        )?;
        fs::write(directory.join("release-receipt"), [])?;
    }
    if matches!(mode, "receipt-partial" | "receipt-unavailable") {
        wait(|| Ok(directory.join("stub-received.jsonl").exists().then_some(())))?;
        let source = receipt_source
            .clone()
            .ok_or_else(|| io::Error::other("captured receipt source"))?;
        require(
            source.starts_with(root),
            "receipt fixture source escaped containment",
        )?;
        let moved = source.with_extension("withheld");
        if mode == "receipt-unavailable" {
            fs::rename(&source, &moved)?;
        }
        let expected = if mode == "receipt-partial" {
            "complete record"
        } else {
            "unavailable (NotFound)"
        };
        let unknown = wait(|| {
            let queue = cli(executable, &["queue", "ls", immutable])?;
            Ok(queue["messages"][0]["error"]["message"]
                .as_str()
                .is_some_and(|reason| reason.contains(expected))
                .then_some(queue))
        })?;
        require(
            unknown["messages"][0]["status"] == "delivery_unknown"
                && unknown["messages"][0]["error"]["details"]["receipt_closed"] == false,
            "temporary receipt condition became terminal or confirmed",
        )?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
        }
        require(
            cli(executable, &["queue", "ls", immutable])? == unknown,
            "repeated receipt diagnostic changed queue revision",
        )?;
        drop(follow_input);
        require(
            follower.wait(Duration::from_secs(5))?.success(),
            "receipt recovery follower did not stop before service restart",
        )?;
        restart_fixture_service(root, executable, daemon)?;
        let (input, resumed_input) = std::io::pipe()?;
        follow_input = resumed_input;
        let mut resumed_follow = Command::new(executable);
        resumed_follow
            .args(["transcript", &name, "--follow", "--json"])
            .stdin(Stdio::from(input))
            .stdout(fs::File::create(&follow_output)?)
            .stderr(fs::File::create(root.join("first-follow.stderr"))?);
        follower = OwnedChild::spawn(&mut resumed_follow)?;
        require(
            cli(executable, &["queue", "ls", immutable])? == unknown,
            "temporary receipt diagnostic was lost across restart",
        )?;
        if mode == "receipt-unavailable" {
            fs::rename(&moved, &source)?;
            fs::write(directory.join("release-receipt"), [])?;
        } else {
            fs::write(directory.join("release-partial"), [])?;
        }
        println!(
            "receipt recovery {runtime} {mode}: 1 visible transient diagnostic, 3 stable probes, service restart, original input retained"
        );
    }
    if mode == "render-stale" {
        wait(|| {
            let bytes = match fs::read(directory.join("stub-state.json")) {
                Ok(bytes) => bytes,
                Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(failure) => return Err(failure),
            };
            let state: Value = serde_json::from_slice(&bytes)?;
            Ok((state["render_pending"] == true).then_some(()))
        })?;
        stamp("replacement-launch")?;
        thread::sleep(Duration::from_secs(4));
        stamp(launch)?;
    }
    if matches!(
        mode,
        "edit"
            | "render-edit"
            | "render-timeout"
            | "render-stale"
            | "render-conflict"
            | "draft-edit"
            | "draft-timeout"
            | "recovery-unknown"
    ) {
        let expected_draft = if matches!(
            mode,
            "render-timeout" | "render-stale" | "draft-timeout" | "render-conflict"
        ) {
            text
        } else {
            "user edited draft"
        };
        wait(|| {
            let bytes = match fs::read(directory.join("stub-state.json")) {
                Ok(bytes) => bytes,
                Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(failure) => return Err(failure),
            };
            let state: Value = serde_json::from_slice(&bytes)?;
            Ok((state["draft"] == expected_draft).then_some(()))
        })?;
        if mode == "render-conflict" {
            wait(|| {
                let state: Value =
                    serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
                require(
                    state["received"] == 0 && state["enter_count"].as_u64().unwrap_or(0) == 0,
                    "contradictory native source reached Enter",
                )?;
                let row = cli(executable, &["queue", "ls", &name])?["messages"][0].clone();
                Ok((row["error"]["details"]["receipt_closed"] == true
                    && row.to_string().contains("source"))
                .then_some(()))
            })?;
        }
        if matches!(mode, "render-timeout" | "draft-timeout") {
            let until = Instant::now() + Duration::from_secs(35);
            loop {
                let row = cli(executable, &["queue", "ls", &name])?["messages"][0].clone();
                if row.to_string().contains("deadline expired") {
                    break;
                }
                require(
                    Instant::now() < until,
                    "render timeout did not retain its specific diagnostic",
                )?;
                thread::sleep(Duration::from_millis(100));
            }
        } else if matches!(
            mode,
            "edit" | "render-edit" | "draft-edit" | "recovery-unknown"
        ) {
            wait(|| {
                let queue = cli(executable, &["queue", "ls", &name])?;
                Ok(queue["messages"][0]
                    .to_string()
                    .contains("mismatch persisted")
                    .then_some(()))
            })?;
        } else {
            thread::sleep(Duration::from_secs(1));
        }
        if matches!(mode, "render-timeout" | "draft-timeout") {
            require(
                acceptance_started.elapsed() >= Duration::from_secs(30)
                    && acceptance_started.elapsed() < Duration::from_secs(40),
                "render deadline was not observed within its bounded interval",
            )?;
        }
        require(
            !directory.join("stub-received.jsonl").exists(),
            "unverified draft was submitted",
        )?;
        drop(follow_input);
        follower.wait(Duration::from_secs(5))?;
        restart_fixture_service(root, executable, daemon)?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
        }
        let queue = cli(executable, &["queue", "ls", &name])?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        if mode.starts_with("render") || draft || mode == "recovery-unknown" {
            require(
                state["paste_count"] == 1,
                "unverified input pasted more than once",
            )?;
        }
        require(
            queue["messages"][0]["id"] == message
                && queue["messages"][0]["status"] == "delivery_unknown"
                && state["draft"] == expected_draft
                && state["received"] == 0
                && state["enter_count"].as_u64().unwrap_or(0) == 0
                && !directory.join("stub-received.jsonl").exists(),
            "edited draft or unknown attempt lost across restart",
        )?;
        let closed = cli(executable, &["close", &name])?;
        require(
            closed["history"]["unit_id"] == immutable
                && closed["history"]["delivery_unsettled"] == true
                && cli(executable, &["queue", "ls", immutable])? == queue,
            "close hid or changed edited input",
        )?;
        fs::write(&shim, previous_shim)?;
        fs::remove_dir_all(&directory)?;
        println!(
            "first message {runtime} {mode}: 0 native inputs, 1 preserved draft, 1 unknown attempt, 0 Enter/replays across service restart"
        );
        return Ok(());
    }
    if draft {
        absent_before_input()?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        require(
            state["draft"] == text
                && state["received"] == 0
                && state["paste_count"] == 1
                && state["prefix_drawn"] == true,
            "draft placement changed bytes or submitted input",
        )?;
        require(
            acceptance_ms >= 3000 && !directory.join("stub-received.jsonl").exists(),
            "draft placement ignored delayed render or submitted input",
        )?;
        drop(follow_input);
        require(
            follower.wait(Duration::from_secs(5))?.success(),
            "draft follower did not stop on EOF",
        )?;
        restart_fixture_service(root, executable, daemon)?;
        let (input, resumed_input) = std::io::pipe()?;
        follow_input = resumed_input;
        let mut resumed_follow = Command::new(executable);
        resumed_follow
            .args(["transcript", &name, "--follow", "--json"])
            .stdin(Stdio::from(input))
            .stdout(fs::File::create(&follow_output)?)
            .stderr(fs::File::create(root.join("first-follow.stderr"))?);
        follower = OwnedChild::spawn(&mut resumed_follow)?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
        }
        let retained = cli(executable, &["queue", "ls", immutable])?;
        let row = &retained["messages"][0];
        require(
            row["id"] == message
                && row["status"] == "delivered"
                && row["native_event_id"].is_null()
                && row["text"] == text,
            "draft receipt was lost or invented native input",
        )?;
        let operation = cli(
            executable,
            &[
                "operation",
                "show",
                row["operation"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("draft operation"))?,
            ],
        )?;
        require(
            operation.to_string().contains("drafted"),
            "draft operation result changed across service restart",
        )?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        require(
            state["paste_count"] == 1 && state["draft"] == text && state["received"] == 0,
            "draft was replayed across service restart",
        )?;
        require(
            cli(executable, &["transcript", immutable])?["events"]
                .as_array()
                .is_some_and(Vec::is_empty),
            "draft invented transcript content",
        )?;
        if mode == "draft-cleared" {
            let mut clear = Command::new(tmux);
            clear
                .arg("-S")
                .arg(root.join("run/tmux.sock"))
                .args([
                    "send-keys",
                    "-N",
                    &text.chars().count().to_string(),
                    "-t",
                    pane,
                    "BSpace",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            require(
                OwnedChild::spawn(&mut clear)?
                    .wait(Duration::from_secs(5))?
                    .success(),
                "synthetic operator draft clear failed",
            )?;
            wait(|| {
                let state: Value =
                    serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
                Ok((state["draft"] == "" && state["received"] == 0).then_some(()))
            })?;
            cli(
                executable,
                &["wait", immutable, "--until", "ready", "--timeout", "5"],
            )?;
            let replacement = "@reply replacement native reply\nreplacement after discarded draft";
            let accepted = cli(
                executable,
                &["send", immutable, "--text", replacement, "--queue"],
            )?;
            let replacement_id = accepted["message_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("replacement message ID"))?;
            wait(|| {
                let queue = cli(executable, &["queue", "ls", immutable])?;
                Ok(queue["messages"]
                    .as_array()
                    .is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["id"] == replacement_id
                                && row["status"] == "delivered"
                                && row["native_event_id"].is_string()
                        })
                    })
                    .then_some(()))
            })?;
            let transcript = wait(|| {
                let value = cli(executable, &["transcript", immutable])?;
                Ok(value["events"]
                    .as_array()
                    .is_some_and(|events| {
                        events.iter().any(|event| {
                            event["kind"] == "assistant"
                                && event["text"] == "replacement native reply"
                        })
                    })
                    .then_some(value))
            })?;
            let bootstrap = airship_engine::operations::hash(
                format!(
                    "{}\0fixture-bootstrap",
                    transcript["session_id"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("bootstrap session"))?
                )
                .as_bytes(),
            );
            let bootstrap = &bootstrap[..32];
            require(
                transcript["events"].as_array().is_some_and(|events| {
                    let users: Vec<_> = events.iter().filter(|event| event["kind"] == "user").collect();
                    let context = usize::from(runtime == "codex");
                    users.len() == 1 + context
                        && users.iter().filter(|event| event["text"] == replacement).count() == 1
                        && users.iter().all(|event| event["text"] != text)
                        && users.iter().filter(|event| event["id"] == bootstrap && event["text"] == "synthetic project instructions\nsynthetic environment context").count() == context
                }),
                "discarded draft appeared as native user input or bootstrap identity changed",
            )?;
            let native_event = transcript["events"]
                .as_array()
                .and_then(|events| {
                    events
                        .iter()
                        .find(|event| event["kind"] == "user" && event["text"] == replacement)
                })
                .and_then(|event| event["id"].as_str())
                .ok_or_else(|| io::Error::other("replacement native user event ID"))?;
            let state: Value =
                serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
            let session = state["session_id"].clone();
            require(
                state["received"] == 1
                    && state["paste_count"] == 2
                    && transcript["session_id"] == session
                    && (initial_native.is_null() || initial_native == session),
                "replacement input changed native identity or input count",
            )?;
            drop(follow_input);
            require(
                follower.wait(Duration::from_secs(5))?.success(),
                "draft clear follower EOF",
            )?;
            restart_fixture_service(root, executable, daemon)?;
            for _ in 0..3 {
                cli(executable, &["tick", "--fast"])?;
            }
            let queue = cli(executable, &["queue", "ls", immutable])?;
            require(
                queue["messages"].as_array().is_some_and(|rows| {
                    rows.len() == 2
                        && rows.iter().any(|row| {
                            row["id"] == message
                                && row["operation"] == sent["data"]["operation_id"]
                                && row["draft"] == true
                                && row["text"] == text
                                && row["status"] == "delivered"
                                && row["native_event_id"].is_null()
                        })
                        && rows.iter().any(|row| {
                            row["id"] == replacement_id
                                && row["native_event_id"] == native_event
                                && row["operation"] == accepted["operation_id"]
                                && row["draft"] == false
                        })
                }),
                "draft or replacement receipt changed after service restart",
            )?;
            let state: Value =
                serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
            require(
                state["received"] == 1
                    && state["draft"] == ""
                    && state["session_id"] == session
                    && cli(executable, &["show", immutable])?["unit"]["session_id"] == session
                    && fs::read_to_string(directory.join("stub-received.jsonl"))?
                        .lines()
                        .count()
                        == 1,
                "cleared draft replayed or identity changed after service restart",
            )?;
            cli(executable, &["close", immutable])?;
            fs::write(&shim, previous_shim)?;
            fs::remove_dir_all(&directory)?;
            println!(
                "first message {runtime} draft-cleared: 1 native input, 1 exact receipt, 1 public reply, 1 retained placement without native event, 0 draft replays across service restart"
            );
            return Ok(());
        }
        let mut command = Command::new(tmux);
        command
            .arg("-S")
            .arg(root.join("run/tmux.sock"))
            .args(["send-keys", "-t", pane, "Enter"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        require(
            OwnedChild::spawn(&mut command)?
                .wait(Duration::from_secs(5))?
                .success(),
            "synthetic operator submit failed",
        )?;
    }
    if mode == "crash" {
        wait(|| Ok(directory.join("stub-received.jsonl").exists().then_some(())))?;
        drop(follow_input);
        follower.wait(Duration::from_secs(5))?;
        restart_fixture_service(root, executable, daemon)?;
        cli(executable, &["send", &name, "--text", text, "--queue"])?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
        }
        let queue = cli(executable, &["queue", "ls", &name])?;
        require(
            queue["messages"].as_array().is_some_and(|rows| {
                rows.len() == 2
                    && rows[0]["id"] == message
                    && rows[0]["status"] == "delivery_unknown"
                    && rows[1]["status"] == "pending"
            }),
            format!("uncertainty lost: {queue}"),
        )?;
        require(
            fs::read_to_string(directory.join("stub-received.jsonl"))?
                .lines()
                .count()
                == 1,
            "uncertain input replayed",
        )?;
        let transcript = cli(executable, &["transcript", &name])?;
        require(
            transcript["events"].as_array().is_some_and(Vec::is_empty),
            "unknown input invented transcript",
        )?;
        require(
            envelope(executable, &["restart", &name])?["ok"] == false,
            "unknown first input restarted without an authentic resume target",
        )?;
        let closed = cli(executable, &["close", &name])?;
        require(
            closed["history"]["unit_id"] == immutable
                && closed["history"]["delivery_unsettled"] == true
                && cli(executable, &["queue", "ls", immutable])? == queue,
            "close hid or changed unresolved delivery",
        )?;
        fs::write(&shim, previous_shim)?;
        fs::remove_dir_all(&directory)?;
        println!(
            "first message {runtime} {mode}: 1 native input, 0 receipts, 1 pending retry, 0 replays after service restart"
        );
        return Ok(());
    }
    if matches!(
        mode,
        "receipt-mismatch"
            | "receipt-multiblock"
            | "receipt-limit"
            | "receipt-oversize"
            | "receipt-unbound"
            | "receipt-late-limit"
    ) {
        let unbound =
            mode == "receipt-unbound" || mode == "receipt-late-limit" && runtime == "claude";
        let expected = if unbound {
            if runtime == "claude" {
                "Native receipt source is not authenticated: transcript state bound reached; reconciliation required"
            } else {
                "Native receipt source is not authenticated: transcript store bound reached"
            }
        } else {
            match mode {
                "receipt-mismatch" => "differs from the attempted input",
                "receipt-multiblock" => "unsupported whole-message",
                "receipt-limit" | "receipt-late-limit" => "1024-record inspection limit",
                "receipt-oversize" => "512 KiB inspection limit",
                "receipt-unbound" => "Native receipt source is not authenticated:",
                _ => return Err(io::Error::other("receipt case")),
            }
        };
        let saved = wait(|| {
            let queue = cli(executable, &["queue", "ls", immutable])?;
            let row = &queue["messages"][0];
            Ok((row["status"] == "delivery_unknown"
                && row["error"]["details"]["receipt_closed"] == !unbound
                && row["error"]["message"]
                    .as_str()
                    .is_some_and(|reason| reason.contains(expected)))
            .then_some(queue))
        })?;
        require(
            saved["messages"][0]["error"]["message"]
                .as_str()
                .is_some_and(|reason| reason.contains(expected)),
            format!("wrong native receipt barrier: {saved}"),
        )?;
        if unbound {
            wait(|| {
                let native: Value =
                    serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
                Ok((native["last_message"] == "first native reply").then_some(()))
            })?;
        } else {
            wait(|| {
                let transcript = cli(executable, &["transcript", immutable])?;
                Ok(transcript["events"]
                    .as_array()
                    .is_some_and(|events| {
                        events.iter().any(|event| {
                            event["kind"] == "assistant" && event["text"] == "first native reply"
                        })
                    })
                    .then_some(()))
            })?;
        }
        let shown = cli(executable, &["show", immutable])?;
        let native: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        if unbound {
            require(
                shown["unit"]["session_id"] == started["unit"]["session_id"]
                    && shown["unit"]["observation_complete"] == false,
                "bounded source fabricated binding or completeness",
            )?;
        } else {
            require(
                shown["unit"]["session_id"] == native["session_id"]
                    && shown["spec"]["session_id"] == native["session_id"],
                "receipt barrier changed authentic identity",
            )?;
        }

        drop(follow_input);
        require(
            follower.wait(Duration::from_secs(5))?.success(),
            "receipt follower did not stop",
        )?;
        restart_fixture_service(root, executable, daemon)?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
        }
        let after = if unbound {
            wait(|| {
                let queue = cli(executable, &["queue", "ls", immutable])?;
                Ok(queue["messages"][0]["error"]["message"]
                    .as_str()
                    .is_some_and(|reason| reason.contains(expected))
                    .then_some(queue))
            })?
        } else {
            cli(executable, &["queue", "ls", immutable])?
        };
        require(
            if unbound {
                saved["messages"] == after["messages"]
            } else {
                saved == after
            },
            "receipt attribution or accepted input changed across service restart",
        )?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
            require(
                cli(executable, &["queue", "ls", immutable])? == after,
                "unchanged receipt diagnostic churned the queue",
            )?;
        }
        require(
            after["messages"][0]["text"] == text
                && after["messages"][0]["id"] == message
                && after["messages"][0]["operation"] == sent["data"]["operation_id"]
                && after["messages"][0]["native_event_id"].is_null(),
            "receipt refusal changed accepted payload or claimed native receipt",
        )?;
        let received = fs::read_to_string(directory.join("stub-received.jsonl"))?;
        let rows: Vec<Value> = received
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        require(
            rows.len() == 1 && rows[0]["text"] == text,
            "receipt barrier replayed or altered input",
        )?;
        let closed = cli(executable, &["close", immutable])?;
        require(
            closed["history"]["unit_id"] == immutable
                && closed["history"]["delivery_unsettled"] == true
                && cli(executable, &["queue", "ls", immutable])? == after,
            "close hid or changed receipt uncertainty",
        )?;
        fs::write(&shim, previous_shim)?;
        fs::remove_dir_all(&directory)?;
        if unbound {
            println!(
                "first message {runtime} {mode}: 1 exact native input, 1 retained native reply, public projection unavailable, 0 receipts, incomplete source binding explicitly diagnosed, 0 replays across service restart"
            );
        } else {
            println!(
                "first message {runtime} {mode}: 1 exact native input, 1 public reply, 0 receipts, 1 persisted specific refusal, 0 replays across service restart"
            );
        }

        return Ok(());
    }
    let shown = wait(|| {
        let shown = cli(executable, &["show", &name])?;
        Ok((shown["unit"]["session_id"].is_string()
            && shown["unit"]["observation_complete"] == true)
            .then_some(shown))
    })?;
    let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
    if matches!(mode, "render-busy" | "render-torn" | "render-hook") {
        require(
            state[if mode != "render-torn" {
                "busy_drawn"
            } else {
                "torn_drawn"
            }] == true
                && state["paste_count"] == 1
                && state["enter_count"] == 1
                && state["transition_input_bytes"].as_u64().unwrap_or(0) == 0,
            "transient frame accepted early or duplicate input",
        )?;
    }
    if mode == "render-hook" {
        require(
            state["busy_hook_completed"] == true,
            "readiness hook did not complete",
        )?;
    }
    if matches!(mode, "render" | "render-narrow" | "draft") {
        require(
            state["prefix_drawn"] == true,
            "fixture did not render a partial expected prefix",
        )?;
        require(
            state["render_delay_ms"]
                .as_u64()
                .is_some_and(|ms| ms >= 3000),
            "fixture did not delay paste rendering",
        )?;
    }
    require(
        shown["unit"]["session_id"] == state["session_id"]
            && shown["spec"]["session_id"] == state["session_id"],
        "native session binding was not persisted exactly",
    )?;
    wait(|| {
        let transcript = complete_transcript(executable, &name)?;
        let events = transcript["events"]
            .as_array()
            .ok_or_else(|| io::Error::other("transcript events"))?;
        require(
            events
                .iter()
                .filter(|event| event["kind"] == "user" && event["text"] == displayed)
                .count()
                <= 1,
            "duplicate native first message",
        )?;
        Ok((events
            .iter()
            .any(|event| event["kind"] == "user" && event["text"] == displayed)
            && events.iter().any(|event| {
                event["kind"] == "assistant" && event["text"] == "first native reply"
            }))
        .then_some(()))
    })?;
    for _ in 0..3 {
        cli(executable, &["tick", "--fast"])?;
    }
    let queue = cli(executable, &["queue", "ls", &name])?;
    require(
        queue["messages"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["id"] == message
                    && row["status"] == "delivered"
                    && row["session_id"]
                        == if draft {
                            started["unit"]["session_id"].clone()
                        } else {
                            state["session_id"].clone()
                        }
            })
        }),
        format!("first delivery not confirmed: {queue}"),
    )?;
    let transcript = complete_transcript(executable, immutable)?;
    let receipt = &queue["messages"][0]["native_event_id"];
    require(
        if draft {
            receipt.is_null()
        } else {
            receipt.is_string()
                && transcript["events"].as_array().is_some_and(|events| {
                    events.iter().any(|event| {
                        event["id"] == *receipt
                            && event["kind"] == "user"
                            && event["text"] == displayed
                    })
                })
        },
        "queue receipt did not name the exact native user event",
    )?;
    let received = fs::read_to_string(directory.join("stub-received.jsonl"))?;
    require(received.lines().count() == 1, "first message replayed")?;
    if mode == "move-ready" {
        let ready = cli(executable, &["move", "check", &name, "--to", "local"])?;
        require(
            ready["checks"].as_array().is_some_and(|checks| {
                [
                    "shared.idle",
                    "session.id",
                    "session.exclusive",
                    "unit.adopted",
                ]
                .iter()
                .all(|id| {
                    checks
                        .iter()
                        .any(|row| row["id"] == *id && row["level"] == "pass")
                })
            }),
            format!("empty native composer blocked Move: {ready}"),
        )?;
        let draft = if runtime == "codex" {
            "Ask Codex to do anything"
        } else {
            "Try a synthetic prompt"
        };
        let keys = |arguments: &[&str]| -> io::Result<()> {
            let mut command = Command::new(tmux);
            command
                .arg("-S")
                .arg(root.join("run/tmux.sock"))
                .args(["send-keys", "-t", pane])
                .args(arguments)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            require(
                OwnedChild::spawn(&mut command)?
                    .wait(Duration::from_secs(5))?
                    .success(),
                "fixture draft input failed",
            )
        };
        keys(&["-l", &format!("{draft}x")])?;
        keys(&["BSpace"])?;
        wait(|| {
            let checked = cli(executable, &["move", "check", &name, "--to", "local"])?;
            Ok(checked["checks"]
                .as_array()
                .is_some_and(|checks| {
                    checks.iter().any(|row| {
                        row["id"] == "session.id"
                            && row["level"] == "wait"
                            && row["title"] == "move waits for unsent text in the runtime input box"
                    })
                })
                .then_some(()))
        })?;
        let refused = envelope(
            executable,
            &["move", &name, "--to", "local", "--when", "now"],
        )?;
        require(
            refused["ok"] == false
                && refused["error"]["code"] == "draft_in_input"
                && refused["error"]["kind"] == "not_ready",
            format!("draft Move did not return its wait code: {refused}"),
        )?;
        let preserved = cli(executable, &["show", &name])?;
        let runtime_state: Value =
            serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        require(
            runtime_state["draft"] == draft
                && runtime_state["received"] == 1
                && runtime_state["enter_count"] == 1,
            "draft Move changed unsent text or submitted input",
        )?;
        require(
            preserved["unit"]["session_id"] == shown["unit"]["session_id"]
                && preserved["unit"]["launch_id"] == shown["unit"]["launch_id"]
                && preserved["unit"]["pane"] == shown["unit"]["pane"]
                && fs::read_to_string(directory.join("stub-received.jsonl"))? == received
                && cli(executable, &["queue", "ls", &name])? == queue,
            "draft Move changed source ownership or accepted input",
        )?;
        keys(&vec!["BSpace"; draft.chars().count()])?;
        cli(
            executable,
            &["wait", &name, "--until", "ready", "--timeout", "5"],
        )?;
        println!(
            "Move composer {runtime}: dim placeholder ready, literal placeholder draft waits with draft_in_input, 0 Move effects"
        );
    }
    wait(|| {
        let lines = fs::read_to_string(&follow_output)?;
        let events: Vec<Value> = lines
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        require(
            events.iter().all(|event| {
                event["event"]["data"]["unit_id"] == immutable
                    && event["event"]["data"]["launch_id"] == launch
                    && event["event"]["data"]["conversation_revision"] == 0
                    && event["event"]["data"]["session_id"] == state["session_id"]
            }),
            "follower event crossed its conversation ownership",
        )?;
        Ok((events
            .iter()
            .any(|event| event["event"]["data"]["text"] == "first native reply")
            && events.iter().any(|event| {
                event["event"]["data"]["text"] == displayed
                    || (mode == "receipt-large"
                        && event["event"]["data"]["id"] == *receipt
                        && event["event"]["data"]["truncated"] == true
                        && event["event"]["data"]["text"]
                            .as_str()
                            .is_some_and(|text| displayed.starts_with(text)))
            }))
        .then_some(()))
    })?;
    drop(follow_input);
    require(
        follower.wait(Duration::from_secs(5))?.success(),
        "first follower did not stop on EOF",
    )?;
    if mode.starts_with("move-activity") {
        activity_recovery::run(
            root,
            executable,
            runtime,
            &name,
            &shim,
            mode.contains("-restart-"),
            daemon,
        )?;
        fs::write(&shim, previous_shim)?;
        fs::remove_dir_all(&directory)?;
        return Ok(());
    }
    if mode == "move-trust" {
        move_trust::run(root, executable, runtime, &name, &shim, daemon)?;
        fs::write(&shim, previous_shim)?;
        fs::remove_dir_all(&directory)?;
        return Ok(());
    }
    if mode.starts_with("move-continuation")
        || mode == "move-admission"
        || mode == "move-trust-drawing"
        || mode == "move-receipt"
    {
        move_continuation::run(
            root,
            executable,
            runtime,
            &name,
            &shim,
            mode.ends_with("unknown") || mode == "move-receipt",
            daemon,
        )?;
        fs::write(&shim, previous_shim)?;
        fs::remove_dir_all(&directory)?;
        return Ok(());
    }
    restart_fixture_service(root, executable, daemon)?;
    cli(executable, &["restart", &name])?;
    cli(
        executable,
        &["wait", &name, "--until", "ready", "--timeout", "25"],
    )?;
    let resumed = cli(executable, &["show", &name])?;
    require(
        resumed["unit"]["session_id"] == state["session_id"],
        "restart changed native identity",
    )?;
    let argv: Vec<String> = serde_json::from_slice(&fs::read(directory.join("stub-argv.json"))?)?;
    require(
        argv.windows(2).any(|args| {
            matches!(args[0].as_str(), "--resume" | "resume")
                && args[1] == state["session_id"].as_str().unwrap_or_default()
        }),
        "restart omitted exact resume identity",
    )?;
    let continued_text = "@reply continued native reply";
    let continued = cli(
        executable,
        &["send", &name, "--text", continued_text, "--queue"],
    )?;
    wait(|| {
        let queue = cli(executable, &["queue", "ls", &name])?;
        let transcript = complete_transcript(executable, &name)?;
        Ok((queue["messages"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["id"] == continued["message_id"]
                    && row["status"] == "delivered"
                    && row["session_id"] == state["session_id"]
                    && transcript["events"].as_array().is_some_and(|events| {
                        events.iter().any(|event| {
                            event["id"] == row["native_event_id"]
                                && event["kind"] == "user"
                                && event["text"] == continued_text
                        })
                    })
            })
        }) && transcript["events"].as_array().is_some_and(|rows| {
            [
                ("user", displayed),
                ("assistant", "first native reply"),
                ("user", continued_text),
                ("assistant", "continued native reply"),
            ]
            .iter()
            .all(|(kind, text)| {
                rows.iter()
                    .filter(|event| event["kind"] == *kind && event["text"] == *text)
                    .count()
                    == 1
            })
        }))
        .then_some(()))
    })?;
    let received = fs::read_to_string(directory.join("stub-received.jsonl"))?;
    let rows: Vec<Value> = received
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    require(
        rows.len() == 2
            && rows.iter().filter(|row| row["text"] == text).count() == 1
            && rows
                .iter()
                .filter(|row| row["text"] == continued_text)
                .count()
                == 1,
        "continued native input duplicated",
    )?;
    cli(executable, &["close", &name])?;
    fs::write(&shim, previous_shim)?;
    fs::remove_dir_all(&directory)?;
    if draft {
        println!(
            "first message {runtime} {mode}: 1 verified placement with 0 automatic Enter, 1 explicit operator submit, 1 continued native send, 2 native inputs/replies, 0 duplicates, exact resume, service restart"
        );
    } else {
        println!(
            "first message {runtime} {mode}: 2 native inputs, 2 receipts, 2 replies, 0 duplicates, exact resume, service restart, continuous first follower"
        );
    }
    Ok(())
}

fn startup_screen_scenario(root: &Path, executable: &Path) -> io::Result<()> {
    for (runtime, kind, fixture) in [
        (
            "claude",
            "login",
            include_str!(
                "../../../crates/airship-engine/tests/fixtures/runtimes/screens/claude/login--oauth-expired.json"
            ),
        ),
        (
            "claude",
            "picker",
            include_str!(
                "../../../crates/airship-engine/tests/fixtures/runtimes/screens/claude/picker.json"
            ),
        ),
        (
            "codex",
            "login",
            include_str!(
                "../../../crates/airship-engine/tests/fixtures/runtimes/screens/codex/login--refresh-revoked.json"
            ),
        ),
        (
            "codex",
            "picker",
            include_str!(
                "../../../crates/airship-engine/tests/fixtures/runtimes/screens/codex/picker.json"
            ),
        ),
    ] {
        let name = format!("{runtime}-{kind}");
        let screen = root.join(format!("{name}.screen"));
        let fixture: Value = serde_json::from_str(fixture)?;
        fs::write(
            &screen,
            fixture["screen"]
                .as_str()
                .ok_or_else(|| io::Error::other("screen missing"))?,
        )?;
        let shim = root.join("bin").join(runtime);
        fs::write(
            &shim,
            format!(
                "#!/bin/sh\n/bin/cat {}\nexec /bin/sleep 30\n",
                quote(&screen)
            ),
        )?;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
        cli(
            executable,
            &[
                "start",
                &name,
                "--runtime",
                runtime,
                "--idle",
                "--cwd",
                root.to_str().ok_or_else(|| io::Error::other("cwd"))?,
            ],
        )?;
        let shown = wait(|| {
            let shown = cli(executable, &["show", &name])?;
            require(
                shown["unit"]["activity"] != "idle",
                format!("interactive screen reported idle: {shown}"),
            )?;
            Ok((shown["unit"]["blocked"]["kind"] == kind).then_some(shown))
        })?;
        require(
            shown["unit"]["activity"] == "needs_you"
                && shown["unit"]["observation_complete"] == false,
            format!("interactive screen lost without transcript: {shown}"),
        )?;
        require(
            envelope(
                executable,
                &["wait", &name, "--until", "ready", "--timeout", "0"],
            )?["ok"]
                == false,
            "startup block passed ready gate",
        )?;
        cli(executable, &["stop", &name])?;
    }
    println!("startup screens: 4 login/picker screens blocked without transcripts");
    Ok(())
}

fn upgrade_first_message(
    root: &Path,
    executable: &Path,
    baseline: &Path,
    tmux: &Path,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let selection = std::env::var("AIRSHIP_DELIVERY_CASE").unwrap_or_default();
    let directory = root.join("upgrade-first");
    let shim = root.join("bin/claude");
    let saved_shim = fs::read(&shim)?;
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("candidate parent"))?
        .join("airship-fake-runtime");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate claude --session-on-input --hooks-disabled \"$@\"\n",
            quote(&directory),
            quote(&fake)
        ),
    )?;
    let started = cli(
        baseline,
        &[
            "start",
            "upgrade-first",
            "--runtime",
            "claude",
            "--idle",
            "--cwd",
            root.to_str().ok_or_else(|| io::Error::other("root"))?,
        ],
    )?;
    let session = started["unit"]["session_id"].clone();
    let shown = cli(baseline, &["show", "upgrade-first"])?;
    let launch = shown["unit"]["launch_id"].clone();
    let pane = shown["unit"]["pane"].clone();
    let text = "@reply upgraded native reply";
    let accepted = cli(
        baseline,
        &["send", "upgrade-first", "--text", text, "--queue"],
    )?;
    let before = cli(baseline, &["queue", "ls", "upgrade-first"])?;
    let original_operation = before["messages"][0]["operation"].clone();
    require(
        original_operation.is_string(),
        "old queue operation identity missing",
    )?;
    require(
        before["messages"].as_array().is_some_and(|rows| {
            rows.len() == 1
                && rows[0]["status"] == "pending"
                && rows[0]["id"] == accepted["message_id"]
        }),
        "old service did not preserve pending input",
    )?;
    let transcript = cli(baseline, &["transcript", "upgrade-first"])?;
    require(
        transcript["reason"] == "transcript_missing"
            && !directory.join("stub-received.jsonl").exists(),
        "baseline delivered first input",
    )?;
    let mut preserved = Vec::new();
    for name in ["upgrade-pruned", "upgrade-closed"] {
        fs::write(
            &shim,
            format!(
                "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate claude --session-on-input --hooks-disabled \"$@\"\n",
                quote(&root.join(name)),
                quote(&fake)
            ),
        )?;
        cli(
            baseline,
            &[
                "start",
                name,
                "--runtime",
                "claude",
                "--idle",
                "--cwd",
                root.to_str().ok_or_else(|| io::Error::other("root"))?,
            ],
        )?;
        let queued = cli(
            baseline,
            &["send", name, "--text", "retained legacy input", "--queue"],
        )?;
        preserved.push(queued["message_id"].clone());
    }
    cli(baseline, &["close", "upgrade-closed"])?;
    let history = cli(baseline, &["history", "ls", "--name", "upgrade-closed"])?;
    let history_id = history["records"][0]["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("closed history"))?
        .to_owned();
    let database = root.join("home/.airship/state/control.sqlite3");
    let original_unit;
    {
        let connection = rusqlite::Connection::open_with_flags(
            &database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(io::Error::other)?;
        let exists: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='unit_fresh_launches')",
                [],
                |row| row.get(0),
            )
            .map_err(io::Error::other)?;
        require(
            !exists,
            "upgrade fixture was already initialized by the candidate",
        )?;
        let payload: String = connection.query_row(
            "SELECT q.payload FROM delivery_queues q JOIN units u ON u.id=q.unit WHERE u.name='upgrade-first'",
            [],
            |row| row.get(0),
        ).map_err(io::Error::other)?;
        let payload: Value = serde_json::from_str(&payload)?;
        original_unit = payload["unit"]
            .as_str()
            .ok_or_else(|| io::Error::other("old queue unit identity"))?
            .to_owned();
        require(
            payload["messages"][0]
                .get("conversation_revision")
                .is_none(),
            "upgrade baseline must seed the original unversioned queue row",
        )?;
        fs::write(
            root.join("upgrade-old-queue.json"),
            serde_json::to_vec(&payload)?,
        )?;
    }
    drop(daemon.take());
    let closed_unit;
    {
        let home = root.join("home/.airship");
        let paths = airship_engine::paths::Paths::resolve(&home, fs::metadata(&home)?.uid())
            .map_err(io::Error::other)?;
        let _owner = paths.acquire_owner().map_err(io::Error::other)?;
        let connection = rusqlite::Connection::open(&database).map_err(io::Error::other)?;
        if selection == "upgrade-launch-unknown" {
            connection.execute("UPDATE units SET phase='launch_unknown',diagnostic='Launch evidence is incomplete' WHERE name='upgrade-first'", []).map_err(io::Error::other)?;
        }
        connection.execute("DELETE FROM events WHERE entity_id=(SELECT id FROM units WHERE name='upgrade-pruned')", []).map_err(io::Error::other)?;
        closed_unit = connection
            .query_row(
                "SELECT id FROM units WHERE name='upgrade-closed'",
                [],
                |row| row.get::<_, String>(0),
            )
            .map_err(io::Error::other)?;
    }
    let wrapper = root.join("bin/tmux");
    let saved_wrapper = fs::read(&wrapper)?;
    if selection == "upgrade-reserved" {
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexec {} delivery-scenario --paste-gate {} {} \"$@\"\n",
                quote(&std::env::current_exe()?),
                quote(root),
                quote(tmux)
            ),
        )?;
        fs::write(
            root.join("paste-gate.json"),
            serde_json::to_vec(&json!({
                "unit":original_unit, "mode":"before"
            }))?,
        )?;
    }
    restart_fixture_service(root, executable, daemon)?;
    if selection == "upgrade-reserved" {
        wait(|| Ok(root.join("paste-gate-reached").exists().then_some(())))?;
        let reserved: Value = serde_json::from_slice(&fs::read(root.join("paste-gate-reached"))?)?;
        require(
            reserved["input_stage"] == "reserved" && reserved["submit_intended"] == false,
            "upgrade restart did not stop before the native paste boundary",
        )?;
        fs::write(directory.join("prepaste-busy"), b"busy")?;
        wait(|| {
            Ok(fs::read(directory.join("stub-state.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|state| state["prepaste_busy"] == true)
                .map(|_| ()))
        })?;
        drop(daemon.take());
        fs::write(root.join("paste-gate-abort"), b"abort")?;
        wait(|| Ok(root.join("paste-gate-ended").exists().then_some(())))?;
        fs::remove_file(root.join("paste-gate.json"))?;
        fs::write(&wrapper, &saved_wrapper)?;
        require(
            paste_recovery::received(&directory)?.is_empty(),
            "reserved upgrade attempted input",
        )?;
        {
            let home = root.join("home/.airship");
            let paths = airship_engine::paths::Paths::resolve(&home, fs::metadata(&home)?.uid())
                .map_err(io::Error::other)?;
            let _owner = paths.acquire_owner().map_err(io::Error::other)?;
            let connection = rusqlite::Connection::open(&database).map_err(io::Error::other)?;
            connection.execute("UPDATE delivery_queues SET payload=json_remove(payload,'$.messages[0].conversation_revision') WHERE unit=?1", [&original_unit]).map_err(io::Error::other)?;
            connection.execute("UPDATE delivery_attempts SET payload=json_set(payload,'$.receipt_closed',json('true'),'$.receipt_diagnostic','Paste intent refused changed input ownership; native receipt attribution is closed') WHERE id=?1", [reserved["id"].as_str()]).map_err(io::Error::other)?;
        }
        restart_fixture_service(root, executable, daemon)?;
        let recovered = cli(executable, &["queue", "ls", "upgrade-first"])?;
        let row = &recovered["messages"][0];
        require(
            row["id"] == accepted["message_id"]
                && row["operation"] == original_operation
                && row["status"] == "pending"
                && row["error"]["details"]["input_outcome"] == "not_attempted"
                && row["error"]["message"] == "Service stopped before any native paste request"
                && paste_recovery::received(&directory)?.is_empty(),
            "reserved upgrade did not visibly recover the original unattempted row",
        )?;
        fs::write(
            root.join("upgrade-recovered-queue.json"),
            serde_json::to_vec(&recovered)?,
        )?;
        fs::remove_file(directory.join("prepaste-busy"))?;
    }
    wait(|| {
        let queue = cli(executable, &["queue", "ls", "upgrade-first"])?;
        let transcript = cli(executable, &["transcript", "upgrade-first"])?;
        Ok((queue["messages"][0]["id"] == accepted["message_id"]
            && queue["messages"][0]["status"] == "delivered"
            && queue["messages"][0]["session_id"] == session
            && transcript["events"].as_array().is_some_and(|events| {
                events.iter().any(|event| {
                    event["kind"] == "assistant" && event["text"] == "upgraded native reply"
                })
            }))
        .then_some(()))
    })?;
    let after = cli(executable, &["show", "upgrade-first"])?;
    require(
        after["unit"]["unit_id"] == original_unit
            && after["unit"]["session_id"] == session
            && after["unit"]["launch_id"] == launch
            && after["unit"]["pane"] == pane,
        "upgrade replaced the owned conversation",
    )?;
    let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
    require(
        state["session_id"] == session
            && state["received"] == 1
            && fs::read_to_string(directory.join("stub-received.jsonl"))?
                .lines()
                .count()
                == 1,
        "upgrade duplicated input or bound an invented ID",
    )?;
    let transcript = cli(executable, &["transcript", "upgrade-first"])?;
    let events = transcript["events"]
        .as_array()
        .ok_or_else(|| io::Error::other("upgrade transcript"))?;
    let delivered = cli(executable, &["queue", "ls", "upgrade-first"])?;
    let row = &delivered["messages"][0];
    require(
        row["operation"] == original_operation
            && paste_recovery::joined(
                events,
                &row["native_event_id"],
                text,
                "upgraded native reply",
            ),
        "upgrade input receipt or public reply missing or duplicated",
    )?;
    let connection = rusqlite::Connection::open_with_flags(
        &database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(io::Error::other)?;
    let receipts: i64 = connection
        .query_row(
            "SELECT count(*) FROM delivery_native_receipts WHERE unit=?1",
            [&original_unit],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    require(receipts == 1, "upgrade receipt missing or duplicated")?;
    drop(connection);
    let refused = wait(|| {
        let shown = cli(executable, &["show", "upgrade-pruned"])?;
        Ok((shown["unit"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("Unused launch proof")))
        .then_some(shown))
    })?;
    require(
        refused["unit"]["activity"] == "unknown",
        "pruned legacy launch advertised readiness",
    )?;
    let pruned = cli(executable, &["queue", "ls", "upgrade-pruned"])?;
    require(
        pruned["messages"][0]["id"] == preserved[0]
            && pruned["messages"][0]["status"] == "pending"
            && !root.join("upgrade-pruned/stub-received.jsonl").exists(),
        "pruned launch lost or attempted input",
    )?;
    let archived = cli(executable, &["queue", "ls", &closed_unit])?;
    require(
        archived["messages"][0]["id"] == preserved[1]
            && archived["messages"][0]["status"] == "pending",
        "closed legacy input is not inspectable",
    )?;
    require(
        envelope(
            executable,
            &["history", "resume", &history_id, "--as", "must-not-resume"],
        )?["error"]["code"]
            == "busy",
        "history resume bypassed archived input",
    )?;
    let cancelled = cli(
        executable,
        &[
            "send",
            "upgrade-pruned",
            "--text",
            "cancelled original input",
            "--queue",
        ],
    )?;
    let queued = cli(executable, &["queue", "ls", "upgrade-pruned"])?;
    let row = queued["messages"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == cancelled["message_id"]))
        .ok_or_else(|| io::Error::other("cancelled queue row"))?;
    let operation = row["operation"]
        .as_str()
        .ok_or_else(|| io::Error::other("cancelled operation"))?
        .to_owned();
    require(
        cancelled["operation_id"] == operation,
        "successful acceptance omitted the original send operation",
    )?;
    cli(
        executable,
        &[
            "queue",
            "cancel",
            "upgrade-pruned",
            cancelled["message_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("cancelled message"))?,
            "--revision",
            &queued["revision"].to_string(),
        ],
    )?;
    restart_fixture_service(root, executable, daemon)?;
    let after_restart = cli(executable, &["show", "upgrade-first"])?;
    require(
        after_restart["unit"]["session_id"] == session
            && after_restart["unit"]["launch_id"] == launch
            && after_restart["unit"]["pane"] == pane
            && paste_recovery::received(&directory)?.len() == 1,
        "completed upgrade changed identity or replayed input after restart",
    )?;
    let inspected = cli(executable, &["operation", "show", &operation])?;
    require(
        inspected["operation"]["phase"] == "cancelled"
            && inspected["operation"]["result"]["status"] == "cancelled"
            && inspected["operation"]["result"]["message_id"] == cancelled["message_id"],
        "original send lost authoritative cancellation across restart",
    )?;
    println!(
        "queue cancellation: 1 original send operation durably cancelled, 0 native input, same outcome after service restart"
    );
    cli(executable, &["stop", "upgrade-pruned"])?;
    println!(
        "legacy refusal: 1 pruned launch visibly unknown, 1 closed queue inspectable, 2 original pending rows retained, 0 native inputs, 0 history resume effects"
    );
    cli(executable, &["close", "upgrade-first"])?;
    fs::write(shim, saved_shim)?;
    println!(
        "installed-service {selection}: 1 preserved unversioned pending row, 1 native input, 1 receipt, 1 reply, same launch/pane/session through service restart, 0 duplicates"
    );
    Ok(())
}
