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
    os::unix::fs::PermissionsExt,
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
    let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(20))?;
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
    let airship = bin.join("airship");
    let fake = bin.join("airship-fake-runtime");
    #[cfg(target_os = "macos")]
    let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
    #[cfg(target_os = "linux")]
    let tmux = PathBuf::from("/opt/offline/usr/bin/tmux");
    require(
        airship.is_file() && fake.is_file() && tmux.is_file(),
        "build delivery fixture binaries before test-delivery",
    )?;
    let executables = vec![
        airship.clone(),
        fake.clone(),
        tmux.clone(),
        "/bin/sh".into(),
        "/bin/bash".into(),
        "/usr/bin/env".into(),
        "/bin/cat".into(),
        "/bin/sleep".into(),
    ];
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
        let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(180))?;
        require(
            status.success(),
            format!(
                "contained delivery failed: {}; {}; evidence {}",
                fs::read_to_string(output)?,
                fs::read_to_string(errors)?,
                fixture.root().display()
            ),
        )?;
    }
    #[cfg(target_os = "linux")]
    fixture.run(
        Path::new("/bin/sh"),
        &[
            "-c".into(),
            format!(
                "PATH={}/bin:/opt/offline/usr/bin:/usr/bin:/bin exec {} delivery-scenario {} {}",
                quote(fixture.root()),
                quote(&exe),
                quote(&airship),
                quote(&tmux)
            )
            .into(),
        ],
        Duration::from_secs(180),
        "delivery",
    )?;
    fixture.cleanup()?;
    println!(
        "contained first-message readiness, stale-launch refusal, one native input/reply and exact persisted session passed; answer Stop relay, non-replay, ready-gated outbox, queue CAS, attachments, forgery and operator resolution passed; 2 startup trust flows, 4 messages, 0 duplicates, 4 startup login/picker screens passed"
    );
    Ok(())
}

pub fn scenario(args: &[String]) -> io::Result<()> {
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
    require(args.len() == 2, "invalid delivery scenario arguments")?;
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
    let mut command = Command::new(executable);
    command
        .args(["service", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(root.join("service.stderr"))?);
    let _daemon = OwnedChild::spawn(&mut command)?;
    wait(|| Ok(cli(executable, &["ls"]).ok().map(|_| ())))?;
    first_message_scenario(root, executable, tmux)?;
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
                "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} --startup-trust \"$@\"\n",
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

fn first_message_scenario(root: &Path, executable: &Path, tmux: &Path) -> io::Result<()> {
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    let directory = root.join("first-message");
    fs::write(
        root.join("bin/codex"),
        format!(
            "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate codex --session-on-input \"$@\"\n",
            quote(&directory),
            quote(&fake)
        ),
    )?;
    let started = cli(
        executable,
        &[
            "start",
            "first-message",
            "--runtime",
            "codex",
            "--idle",
            "--cwd",
            root.to_str().ok_or_else(|| io::Error::other("cwd"))?,
        ],
    )?;
    require(
        started["unit"]["session_id"].is_null(),
        "fresh start invented a session",
    )?;
    cli(
        executable,
        &[
            "wait",
            "first-message",
            "--until",
            "ready",
            "--timeout",
            "5",
        ],
    )?;
    let shown = cli(executable, &["show", "first-message"])?;
    require(
        shown["unit"]["session_id"].is_null() && shown["unit"]["observation_complete"] == false,
        "ready invented a session or complete transcript",
    )?;
    let runtime_home = root.join("home/.codex/sessions");
    require(
        fs::read_dir(&runtime_home)?.next().is_none(),
        "runtime created a rollout before input",
    )?;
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
    let stale = envelope(
        executable,
        &["send", "first-message", "--text", "must not deliver"],
    )?;
    require(
        stale["ok"] == false && !directory.join("stub-received.jsonl").exists(),
        "stale launch delivered input",
    )?;
    stamp(launch)?;
    let text = "@reply first native reply";
    let sent = cli(
        executable,
        &["send", "first-message", "--text", text, "--queue"],
    )?;
    let message = sent["message_id"].clone();
    let shown = wait(|| {
        let shown = cli(executable, &["show", "first-message"])?;
        Ok((shown["unit"]["session_id"].is_string()
            && shown["unit"]["observation_complete"] == true)
            .then_some(shown))
    })?;
    let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
    require(
        shown["unit"]["session_id"] == state["session_id"]
            && shown["spec"]["session_id"] == state["session_id"],
        "native session binding was not persisted exactly",
    )?;
    wait(|| {
        let transcript = cli(executable, &["transcript", "first-message"])?;
        let events = transcript["events"]
            .as_array()
            .ok_or_else(|| io::Error::other("transcript events"))?;
        require(
            events
                .iter()
                .filter(|event| event["kind"] == "user" && event["text"] == text)
                .count()
                <= 1,
            "duplicate native first message",
        )?;
        Ok((events
            .iter()
            .any(|event| event["kind"] == "user" && event["text"] == text)
            && events.iter().any(|event| {
                event["kind"] == "assistant" && event["text"] == "first native reply"
            }))
        .then_some(()))
    })?;
    for _ in 0..3 {
        cli(executable, &["tick", "--fast"])?;
    }
    let queue = cli(executable, &["queue", "ls", "first-message"])?;
    require(
        queue["messages"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["id"] == message
                    && row["status"] == "delivered"
                    && row["session_id"] == state["session_id"]
            })
        }),
        format!("first delivery not confirmed: {queue}"),
    )?;
    let received = fs::read_to_string(directory.join("stub-received.jsonl"))?;
    require(received.lines().count() == 1, "first message replayed")?;
    cli(executable, &["stop", "first-message"])?;
    println!(
        "first message: ready without session, one input, native reply, exact persisted session"
    );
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
