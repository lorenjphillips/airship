use super::*;

const SESSION: &str = "87654321-4321-4321-8321-123456789abc";

pub(super) fn runtime(root: &Path, fake: &Path, arguments: &[String]) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "move runtime requires service guard",
    )?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| error("move runtime home"))?)
        .canonicalize()?;
    let root = root.canonicalize()?;
    require(
        home.starts_with(&root)
            && root
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-")),
        "move runtime escaped fixture",
    )?;
    let cwd = std::env::current_dir()?.canonicalize()?;
    require(cwd.starts_with(&root), "move runtime cwd escaped fixture")?;
    let slug = airship_engine::runtimes::claude::session::project_key(&cwd)
        .ok_or_else(|| error("move project slug"))?;
    let relative = Path::new(".claude/projects")
        .join(slug)
        .join(format!("{SESSION}.jsonl"));
    let transcript = home.join(&relative);
    fs::create_dir_all(
        transcript
            .parent()
            .ok_or_else(|| error("move transcript parent"))?,
    )?;
    if !transcript.exists() {
        fs::write(
            &transcript,
            format!(
                "{}\n",
                json!({"type":"assistant","uuid":"fixture-baseline","sessionId":SESSION,"fake_sequence":1,"isSidechain":false,"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Synthetic history before moving"}]}})
            ),
        )?;
    }
    let records = home.join(".claude/sessions");
    fs::create_dir_all(&records)?;
    fs::write(records.join(format!("{}.json",std::process::id())),json!({"pid":std::process::id(),"sessionId":SESSION,"tmux":{"pane":std::env::var("TMUX_PANE").unwrap_or_default()},"status":"idle"}).to_string())?;
    let launch = std::env::var("AIRSHIP_LAUNCH").map_err(error)?;
    require(
        launch.len() == 32 && launch.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "move launch identity",
    )?;
    let scenario = root.join(format!("move-{launch}.json"));
    fs::write(&scenario,json!({"fixture_root":root,"runtime":"claude","session_id":SESSION,"receipt":format!("move-{launch}.receipt.json"),"transcript":relative,"clock":["2030-01-01T00:00:00Z","2030-01-01T00:00:01Z","2030-01-01T00:00:02Z"],"deadline_ms":60000,"steps":[{"action":"hook","event":"SessionStart"},{"action":"screen","screen":{"kind":"ready"}},{"action":"input"},{"action":"assistant","text":"Synthetic move continuation received"},{"action":"hook","event":"Stop"},{"action":"screen","screen":{"kind":"ready"}},{"action":"hang"}]}).to_string())?;
    Err(Command::new(fake)
        .arg("--scenario")
        .arg(scenario)
        .args(arguments)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .exec())
}

pub(super) fn run(
    root: &Path,
    airship: &Path,
    daemon: &mut OwnedChild,
    server: &airship_engine::host::tmux::ManagedServer,
) -> io::Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| error("move fixture home"))?)
        .canonicalize()?;
    let source = root.join("move-source");
    fs::create_dir(&source)?;
    fs::write(source.join("work.txt"), b"byte exact workspace\n")?;
    fs::write(source.join(".env"), b"SYNTHETIC_SETTING=fixture\n")?;
    fs::write(root.join("move-runtime"), "enabled")?;
    cli(
        airship,
        &[
            "start",
            "move-smoke",
            "--runtime",
            "claude",
            "--resume",
            SESSION,
            "--idle",
            "--cwd",
            source.to_str().ok_or_else(|| error("move source path"))?,
        ],
    )?;
    wait(|| {
        Ok(
            cli(airship, &["move", "check", "move-smoke", "--to", "local"])
                .ok()
                .map(|_| ()),
        )
    })?;
    let before = cli(airship, &["show", "move-smoke"])?;
    let moved = cli(
        airship,
        &["move", "move-smoke", "--to", "local", "--detach"],
    )?;
    let id = moved["move_id"]
        .as_str()
        .ok_or_else(|| error("move ID missing"))?;
    let until = Instant::now() + Duration::from_secs(35);
    let inspected = loop {
        let shown = cli(airship, &["move", "show", id])?;
        if shown["dst_record"]["state"] == "committed" {
            break shown;
        }
        require(
            Instant::now() < until,
            &format!("same-host move did not commit: {shown}"),
        )?;
        thread::sleep(Duration::from_millis(100));
    };
    let after = cli(airship, &["show", "move-smoke"])?;
    require(
        before["unit"]["session_id"] == SESSION && after["unit"]["session_id"] == SESSION,
        "same-host move changed native session",
    )?;
    require(
        before["unit"]["launch_id"] != after["unit"]["launch_id"],
        "same-host move reused process launch identity",
    )?;
    require(
        inspected["src_record"]["state"] == "released",
        "source did not release after live receipt",
    )?;
    let destination = PathBuf::from(
        after["unit"]["cwd"]
            .as_str()
            .or(after["spec"]["cwd"].as_str())
            .ok_or_else(|| error("moved workspace path"))?,
    );
    require(
        destination != source
            && fs::read(destination.join("work.txt"))? == fs::read(source.join("work.txt"))?,
        "move workspace bytes differ",
    )?;
    require(
        fs::read(destination.join(".env"))? == fs::read(source.join(".env"))?,
        "move lost ignored file",
    )?;
    let slug = airship_engine::runtimes::claude::session::project_key(&destination)
        .ok_or_else(|| error("destination session slug"))?;
    let transcript = home
        .join(".claude/projects")
        .join(slug)
        .join(format!("{SESSION}.jsonl"));
    let bytes = fs::read(&transcript)?;
    let events: Vec<Value> = bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(serde_json::from_slice)
        .collect::<Result<_, _>>()?;
    require(
        events
            .iter()
            .any(|event| event["uuid"] == "fixture-baseline"),
        "move lost original native history",
    )?;
    require(
        events
            .iter()
            .filter(|event| event["type"] == "user")
            .count()
            == 1,
        "move continuation was not delivered exactly once",
    )?;
    let resumed = cli(airship, &["move", "resume", id])?;
    require(
        resumed["outcome"] == "moved" && fs::read(&transcript)? == bytes,
        "terminal resume replayed continuation",
    )?;
    let launch = after["unit"]["launch_id"]
        .as_str()
        .ok_or_else(|| error("destination launch missing"))?;
    let receipt: Value =
        serde_json::from_slice(&fs::read(root.join(format!("move-{launch}.receipt.json")))?)?;
    require(
        receipt["session_id"] == SESSION && receipt["resumed"] == true,
        "fake runtime did not resume exact native session",
    )?;
    cli(airship, &["close", "move-smoke"])?;
    crash_matrix(root, airship, daemon, server)?;
    fs::remove_file(root.join("move-runtime"))?;
    Ok(())
}

fn fault_service(executable: &Path, root: &Path, fault: &str) -> io::Result<OwnedChild> {
    let mut command = Command::new(executable);
    command
        .args(["service", "run"])
        .env("SHELL", "/bin/sh")
        .env("AIRSHIP_TEST", "1")
        .env("AIRSHIP_MOVE_FAULT", fault)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(
            fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(root.join("move-crashes.stderr"))?,
        );
    let child = OwnedChild::spawn(&mut command)?;
    wait(|| Ok(cli(executable, &["ls"]).ok().map(|_| ())))?;
    Ok(child)
}

fn crash_matrix(
    root: &Path,
    airship: &Path,
    daemon: &mut OwnedChild,
    server: &airship_engine::host::tmux::ManagedServer,
) -> io::Result<()> {
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "move crash matrix requires containment service guard",
    )?;
    let home =
        PathBuf::from(std::env::var_os("HOME").ok_or_else(|| error("move crash home missing"))?);
    let phases = [
        "preflight",
        "reserve",
        "quiesce",
        "freeze",
        "snapshot",
        "transfer",
        "prepare",
        "fence",
        "start",
        "verify",
        "go",
        "release",
        "finalize",
    ];
    for phase in phases {
        for seam in ["before", "after"] {
            let name = format!("move-crash-{phase}-{seam}");
            let source = root.join(&name);
            fs::create_dir(&source)?;
            let original = format!("Synthetic move source for {phase}:{seam}\n").into_bytes();
            fs::write(source.join("work.txt"), &original)?;
            cli(
                airship,
                &[
                    "start",
                    &name,
                    "--runtime",
                    "claude",
                    "--resume",
                    SESSION,
                    "--idle",
                    "--cwd",
                    source.to_str().ok_or_else(|| error("crash source path"))?,
                ],
            )?;
            wait(|| {
                Ok(cli(airship, &["move", "check", &name, "--to", "local"])
                    .ok()
                    .map(|_| ()))
            })?;
            cli(airship, &["service", "stop", "--operator"])?;
            require(
                daemon.wait(Duration::from_secs(10))?.success(),
                "fixture service failed to stop before injected crash",
            )?;
            *daemon = fault_service(airship, root, &format!("{phase}:service_{seam}"))?;
            let _ = cli_envelope(airship, &["move", &name, "--to", "local", "--detach"]);
            require(
                !daemon.wait(Duration::from_secs(30))?.success(),
                "injected service crash did not terminate fixture",
            )?;
            require(
                fs::read(source.join("work.txt"))? == original,
                "service crash modified the source workspace",
            )?;
            *daemon = service(airship, root)?;
            let moves = cli(airship, &["move", "ls", "--recent"])?;
            let existing = moves["moves"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|record| record["unit"] == name)
                .and_then(|record| record["id"].as_str())
                .map(String::from);
            let id = if let Some(id) = existing {
                id
            } else {
                let data = cli(airship, &["move", &name, "--to", "local", "--detach"])?;
                data["move_id"]
                    .as_str()
                    .ok_or_else(|| error("restarted move ID missing"))?
                    .into()
            };
            let until = Instant::now() + Duration::from_secs(40);
            loop {
                let shown = cli(airship, &["move", "show", &id])?;
                let panes = server.read().panes().map_err(error)?;
                require(
                    panes
                        .iter()
                        .filter(|pane| pane.unit == name && !pane.dead)
                        .count()
                        <= 1,
                    "G1: injected crash produced two live copies",
                )?;
                require(
                    fs::read(source.join("work.txt"))? == original,
                    "G2: source changed before release",
                )?;
                if shown["dst_record"]["state"] == "committed" {
                    break;
                }
                require(
                    Instant::now() < until,
                    &format!("phase crash failed to recover {phase}:{seam}: {shown}"),
                )?;
                thread::sleep(Duration::from_millis(100));
            }
            let after = cli(airship, &["show", &name])?;
            require(
                after["unit"]["session_id"] == SESSION,
                "crash recovery changed the native session",
            )?;
            let destination = after["unit"]["cwd"]
                .as_str()
                .or(after["spec"]["cwd"].as_str())
                .ok_or_else(|| error("crash destination missing"))?;
            require(
                fs::read(Path::new(destination).join("work.txt"))? == original,
                "G3: recovered workspace differs",
            )?;
            let slug =
                airship_engine::runtimes::claude::session::project_key(Path::new(destination))
                    .ok_or_else(|| error("crash destination slug"))?;
            let transcript = home
                .join(".claude/projects")
                .join(slug)
                .join(format!("{SESSION}.jsonl"));
            let bytes = fs::read(&transcript)?;
            let events: Vec<Value> = bytes
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .map(serde_json::from_slice)
                .collect::<Result<_, _>>()?;
            require(
                events
                    .iter()
                    .filter(|event| event["type"] == "user")
                    .count()
                    == 1,
                "crash recovery repeated continuation input",
            )?;
            let launch = after["unit"]["launch_id"].clone();
            let resumed = cli(airship, &["move", "resume", &id])?;
            require(
                resumed["outcome"] == "moved"
                    && cli(airship, &["show", &name])?["unit"]["launch_id"] == launch
                    && fs::read(&transcript)? == bytes,
                "terminal resume changed the outcome or replayed work",
            )?;
            cli(airship, &["close", &name])?;
        }
    }
    Ok(())
}
