use super::*;

pub(super) fn check(
    binary: &Path,
    root: &Path,
    server: &airship_engine::host::tmux::ManagedServer,
    profile_move: bool,
) -> io::Result<()> {
    use airship_engine::install::manager::{Backend, definition};
    let home =
        PathBuf::from(std::env::var_os("HOME").ok_or_else(|| error("fixture HOME missing"))?);
    let airship_home = PathBuf::from(
        std::env::var_os("AIRSHIP_HOME").ok_or_else(|| error("fixture AIRSHIP_HOME missing"))?,
    );
    cli(binary, &["init", "--no-scheduler"])?;
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin)?;
    for name in ["tmux", "claude", "codex"] {
        std::os::unix::fs::symlink(root.join("bin").join(name), bin.join(name))?;
    }
    let mut scripts = Vec::new();
    for name in ["claude", "codex"] {
        let path = root.join("bin").join(name);
        scripts.push((path.clone(), fs::read(&path)?));
        fs::write(
            &path,
            format!(
                "#!/bin/sh\ncase \"$1\" in --version|--help) exec {} _stub-tui \"$@\";; *) exit 1;; esac\n",
                quote(binary)
            ),
        )?;
    }
    let tmux_wrapper = root.join("bin/tmux");
    let original_tmux = fs::read_to_string(&tmux_wrapper)?;
    scripts.push((tmux_wrapper.clone(), original_tmux.as_bytes().to_vec()));
    fs::write(
        &tmux_wrapper,
        original_tmux.replacen(
            "#!/bin/sh\n",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\n",
                quote(&root.join("launchd-tmux.log"))
            ),
            1,
        ),
    )?;
    let argv = vec![binary.display().to_string(), "service".into(), "run".into()];
    let rendered = definition(
        Backend::Launchd,
        "party.airship.service",
        &argv,
        &airship_home,
    )?;
    fs::write(root.join("launchd.plist"), &rendered)?;
    let plist = plist::Value::from_reader(std::io::Cursor::new(rendered)).map_err(error)?;
    let values = plist
        .as_dictionary()
        .ok_or_else(|| error("launchd dictionary missing"))?;
    let arguments = values
        .get("ProgramArguments")
        .and_then(plist::Value::as_array)
        .ok_or_else(|| error("launchd arguments missing"))?
        .iter()
        .map(|value| {
            value
                .as_string()
                .map(str::to_owned)
                .ok_or_else(|| error("invalid launchd argument"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let environment = values
        .get("EnvironmentVariables")
        .and_then(plist::Value::as_dictionary)
        .ok_or_else(|| error("launchd environment missing"))?;
    let mut command = Command::new(&arguments[0]);
    command
        .args(&arguments[1..])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(root.join("launchd.stderr"))?);
    for (key, value) in environment {
        command.env(
            key,
            value
                .as_string()
                .ok_or_else(|| error("invalid launchd environment"))?,
        );
    }
    for key in [
        "AIRSHIP_TEST_NO_SERVICES",
        "AIRSHIP_TMUX_SOCKET",
        "TMPDIR",
        "TMUX_TMPDIR",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let mut tmux_probe = Command::new("tmux");
    tmux_probe
        .arg("-V")
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null());
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            tmux_probe.env(key, value);
        }
    }
    let version = tmux_probe.output()?;
    require(
        version.status.success()
            && airship_engine::doctor::version_at_least(
                &String::from_utf8_lossy(&version.stdout),
                (3, 2),
            ),
        "launchd environment did not find tmux",
    )?;
    let mut daemon = OwnedChild::spawn(&mut command)?;
    let outcome: io::Result<()> = (|| {
        let workspace = root.join("launchd-workspace");
        fs::create_dir(&workspace)?;
        fs::write(workspace.join("work.txt"), b"synthetic launchd workspace\n")?;
        wait(|| {
            Ok(cli_envelope(binary, &["ls"])
                .ok()
                .filter(|value| value["ok"] == true))
        })?;
        cli(
            binary,
            &[
                "start",
                "launchd-fixture",
                "--runtime",
                "stub",
                "--cwd",
                workspace
                    .to_str()
                    .ok_or_else(|| error("fixture path encoding"))?,
                "--idle",
            ],
        )?;
        wait(|| {
            Ok(
                (cli(binary, &["show", "launchd-fixture"])?["unit"]["activity"] == "idle")
                    .then_some(()),
            )
        })?;
        for _ in 0..3 {
            let envelope = cli_envelope(binary, &["doctor"])?;
            fs::write(
                root.join("launchd-doctor.json"),
                serde_json::to_vec_pretty(&envelope)?,
            )?;
            let checks = envelope["data"]["checks"]
                .as_array()
                .ok_or_else(|| error("doctor checks missing"))?;
            require(
                checks
                    .iter()
                    .any(|row| row["id"] == "runtime.claude" && row["level"] == "pass"),
                "launchd PATH did not find the synthetic runtime",
            )?;
            require(
                server
                    .read()
                    .panes()
                    .map_err(error)?
                    .iter()
                    .all(|pane| pane.session == "launchd-fixture"),
                "runtime probe left a scratch pane",
            )?;
        }
        if profile_move {
            move_profile(binary, root, &airship_home)?;
        }
        cli(binary, &["stop", "launchd-fixture"])?;
        cli(binary, &["close", "launchd-fixture"])?;
        Ok(())
    })();
    let stopped = cli(binary, &["service", "stop", "--operator"]);
    if stopped.is_ok() {
        require(
            daemon.wait(Duration::from_secs(10))?.success(),
            "launchd service shutdown failed",
        )?;
    }
    for (path, bytes) in scripts {
        fs::write(path, bytes)?;
    }
    outcome?;
    stopped?;
    println!(
        "launchd environment: rendered plist, bare PATH, stub lifecycle, three runtime probe cleanup passes and clean shutdown passed"
    );
    Ok(())
}

fn move_profile(binary: &Path, root: &Path, home: &Path) -> io::Result<()> {
    let config: Value = serde_json::from_slice(&fs::read(home.join("config.json"))?)?;
    let destination = config["self"]
        .as_str()
        .ok_or_else(|| error("profile host missing"))?;
    let began = Instant::now();
    let preflight = cli(
        binary,
        &["move", "check", "launchd-fixture", "--to", destination],
    )?;
    let preflight_ms = began.elapsed().as_secs_f64() * 1000.0;
    fs::write(
        root.join("move-preflight.json"),
        serde_json::to_vec_pretty(&preflight)?,
    )?;
    let began = Instant::now();
    let stdout = root.join("move-accept.stdout");
    let mut command = Command::new(binary);
    command
        .args([
            "move",
            "launchd-fixture",
            "--to",
            destination,
            "--detach",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout)?)
        .stderr(fs::File::create(root.join("move-accept.stderr"))?);
    let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(90))?;
    let envelope: Value = serde_json::from_slice(&fs::read(stdout)?)?;
    require(
        status.success() && envelope["ok"] == true,
        &format!("profile move admission failed: {envelope}"),
    )?;
    let accepted = &envelope["data"];
    let accepted_ms = began.elapsed().as_secs_f64() * 1000.0;
    let id = accepted["move_id"]
        .as_str()
        .ok_or_else(|| error("profile move identity missing"))?;
    let connection = rusqlite::Connection::open_with_flags(
        home.join("state/control.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(error)?;
    let mut observations = Vec::new();
    let mut last = String::new();
    let completed = loop {
        let rows = connection.prepare("SELECT role,phase,json_extract(payload,'$.outcome') FROM move_steps WHERE move_id=?1 ORDER BY role,phase").map_err(error)?
            .query_map([id], |row| Ok(json!({"role":row.get::<_,String>(0)?,"phase":row.get::<_,String>(1)?,"outcome":row.get::<_,Option<String>>(2)?}))).map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>().map_err(error)?;
        let encoded = serde_json::to_string(&rows)?;
        if encoded != last {
            observations.push(json!({"ms":began.elapsed().as_secs_f64()*1000.0,"steps":rows}));
            last = encoded;
        }
        let done: bool = connection
            .query_row(
                "SELECT count(*)=2 FROM move_records WHERE id=?1 AND terminal=1",
                [id],
                |row| row.get(0),
            )
            .map_err(error)?;
        if done || began.elapsed() > Duration::from_secs(45) {
            break done;
        }
        thread::sleep(Duration::from_millis(5));
    };
    let shown = cli(binary, &["move", "show", id])?;
    let report = json!({"preflight_ms":preflight_ms,"accepted_ms":accepted_ms,"total_ms":began.elapsed().as_secs_f64()*1000.0,"terminal":completed,"observations":observations,"move":shown});
    fs::write(
        root.join("same-host-move.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    println!("same-host move profile: {report}");
    require(
        completed
            && shown["src_record"]["state"] == "released"
            && shown["dst_record"]["state"] == "committed",
        "same-host profile move did not release",
    )
}
