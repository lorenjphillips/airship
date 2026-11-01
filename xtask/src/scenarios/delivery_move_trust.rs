use super::*;

fn configuration(root: &Path) -> PathBuf {
    root.join("home/.claude.json")
}

fn load(path: &Path) -> io::Result<Value> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(failure) if failure.kind() == io::ErrorKind::NotFound => Ok(json!({})),
        Err(failure) => Err(failure),
    }
}

fn save(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec_pretty(value)?)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

fn unchanged(executable: &Path, name: &str, before: &Value) -> io::Result<()> {
    let after = cli(executable, &["show", name])?;
    for key in ["id", "launch_id", "pane", "session_id"] {
        require(
            after["unit"][key] == before["unit"][key],
            format!("trust refusal changed source {key}"),
        )?;
    }
    cli(
        executable,
        &["wait", name, "--until", "ready", "--timeout", "15"],
    )?;
    Ok(())
}

pub(super) fn run(
    root: &Path,
    executable: &Path,
    runtime: &str,
    name: &str,
    shim: &Path,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let original = fs::read_to_string(shim)?;
    let config = configuration(root);
    let previous = load(&config)?;
    let before = cli(executable, &["show", name])?;
    let existing = root.join(format!("existing-{runtime}"));
    fs::create_dir(&existing)?;
    let refused = envelope(
        executable,
        &[
            "move",
            name,
            "--to",
            "local",
            "--workspace",
            &existing.display().to_string(),
            "--detach",
        ],
    )?;
    require(
        refused["ok"] == false && refused["error"]["code"] == "preflight_failed",
        format!("untrusted existing folder accepted: {refused}"),
    )?;
    unchanged(executable, name, &before)?;
    require(
        load(&config)? == previous,
        "pre-existing folder caused a trust write",
    )?;
    require(
        fs::read_dir(&existing)?.next().is_none(),
        "preflight wrote to an existing folder",
    )?;
    if runtime == "claude" {
        save(&config, &previous)?;
        fs::set_permissions(&config, fs::Permissions::from_mode(0o400))?;
        let refused = envelope(executable, &["move", name, "--to", "local", "--detach"])?;
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))?;
        require(
            refused["ok"] == false && refused["error"]["code"] == "preflight_failed",
            format!("unwritable config accepted: {refused}"),
        )?;
        unchanged(executable, name, &before)?;
        require(
            load(&config)? == previous,
            "failed trust write changed configuration",
        )?;
    }
    if runtime == "codex" {
        fs::write(
            shim,
            original.replacen("#!/bin/sh\n", "#!/bin/sh\n[ \"$1\" = -c ] && exit 64\n", 1),
        )?;
        let refused = envelope(executable, &["move", name, "--to", "local", "--detach"])?;
        fs::write(shim, &original)?;
        require(
            refused["ok"] == false && refused["error"]["code"] == "preflight_failed",
            format!("unsupported trust launch configuration accepted: {refused}"),
        )?;
        unchanged(executable, name, &before)?;
    }
    for already_trusted in [false, true] {
        if runtime != "claude" && already_trusted {
            continue;
        }
        let workspace = root.join(format!("rollback-{runtime}-{already_trusted}"));
        let mut prior = load(&config)?;
        if already_trusted {
            prior["projects"][workspace.to_string_lossy().as_ref()] =
                json!({"hasTrustDialogAccepted":true,"retained":42});
            save(&config, &prior)?;
        }
        let source_cwd = before["unit"]["spec"]["cwd"].as_str().unwrap_or("");
        let source_cwd = if source_cwd.is_empty() {
            root.join("first-workspace")
        } else {
            PathBuf::from(source_cwd)
        };
        let injection = format!(
            "if [ \"$PWD\" != {} ]; then set -- --workspace-trust --startup-login \"$@\"; fi\n",
            quote(&source_cwd)
        );
        fs::write(
            shim,
            original.replacen(
                "AIRSHIP_STUB_UNIT_DIR=",
                &(injection + "AIRSHIP_STUB_UNIT_DIR="),
                1,
            ),
        )?;
        let accepted = cli(
            executable,
            &[
                "move",
                name,
                "--to",
                "local",
                "--workspace",
                &workspace.display().to_string(),
                "--detach",
            ],
        )?;
        let id = accepted["move_id"]
            .as_str()
            .ok_or_else(|| io::Error::other("rollback Move ID missing"))?;
        let result = std::thread::scope(|scope| {
            let first = scope.spawn(|| envelope(executable, &["move", "resume", id]));
            let second = envelope(executable, &["move", "resume", id]);
            let first = first
                .join()
                .map_err(|_| io::Error::other("Move rollback worker failed"))??;
            let second = second?;
            require(
                second["error"]["code"] == "move_rolled_back",
                format!("concurrent rollback changed the result: {second}"),
            )?;
            Ok::<_, io::Error>(first)
        })?;
        require(
            result["error"]["code"] == "move_rolled_back",
            format!("strict destination dialog did not roll back: {result}"),
        )?;
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let record = cli(executable, &["move", "show", id])?;
            if record["src_record"]["state"] == "rolled_back"
                && record["dst_record"]["state"] == "aborted"
            {
                break;
            }
            require(
                Instant::now() < deadline,
                format!("trust rollback did not finish: {record}"),
            )?;
            thread::sleep(Duration::from_millis(200));
        }
        let record = cli(executable, &["move", "show", id])?;
        let trust_count = record["dst_record"]["report"]["created"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["kind"] == "trust")
            .count();
        require(
            trust_count == usize::from(runtime == "claude" && !already_trusted),
            "rollback creation journal differs from prior trust",
        )?;
        require(
            load(&config)? == prior,
            "rollback changed pre-existing config or retained its added trust",
        )?;
        cli(
            executable,
            &["wait", name, "--until", "ready", "--timeout", "15"],
        )?;
        let restored = cli(executable, &["show", name])?;
        require(
            restored["unit"]["session_id"] == before["unit"]["session_id"],
            "rollback changed the source conversation",
        )?;
        require(
            paste_recovery::received(&root.join("first-message"))?.len() == 1,
            "failed verification submitted continuation",
        )?;
        restart_fixture_service(root, executable, daemon)?;
        let _ = envelope(executable, &["move", "resume", id])?;
        require(
            load(&config)? == prior,
            "restart repeated cleanup against pre-existing trust",
        )?;
    }
    fs::write(shim, original)?;
    println!(
        "Move trust {runtime}: existing-folder refusal before freeze, strict dialog rollback, exact cleanup, preserved prior trust and original session, zero continuation input on rollback"
    );
    move_continuation::run(root, executable, runtime, name, shim, false, daemon)
}
