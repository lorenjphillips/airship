use super::*;

pub(super) fn prepare(root: &Path, home: &Path) -> io::Result<()> {
    let directory = home.join("frameworks/callbacks");
    let manifest = directory.join("framework.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&manifest)?)?;
    document["roles"]["runner"] = json!({"kind":"lane","runtime":"none","run":"runner.sh"});
    document["roles"]["runnerpy"] = json!({"kind":"lane","runtime":"none","run":"runner.py"});
    document["roles"]["runnerexec"] = json!({"kind":"lane","runtime":"codex","run":"runner.sh","permissions":{"allow":{"access":"read","bash":[]}}});
    document["roles"]["gate"] =
        json!({"$merge":true,"resolve":null,"cwd":null,"weight":null,"permissions":{},"flags":[]});
    document["settings"]["gate.command"] = json!({"type":"string","default":r#"printf '%s\n' run >> "$AIRSHIP_UNIT_DIR/gate-runs"; while [ ! -f "$AIRSHIP_UNIT_DIR/release-gate" ]; do /bin/sleep 0.02; done"#});
    fs::write(manifest, document.to_string())?;
    fs::create_dir_all(root.join("bin"))?;
    let git = root.join("bin/git");
    fs::write(
        &git,
        r#"#!/bin/sh
case "$*" in
 *ls-files*) printf '%s\n' tracked >> "$AIRSHIP_HOME/units/$AIRSHIP_UNIT/dependency-discovery"; exit 0 ;;
 *rev-parse*) printf '%s\n' 0123456789012345678901234567890123456789 ;;
 *symbolic-ref*) printf '%s\n' refs/remotes/origin/main ;;
 *) exit 125 ;;
esac
"#,
    )?;
    fs::set_permissions(git, fs::Permissions::from_mode(0o700))?;
    let shell = root.join("bin/sh");
    fs::write(&shell, "#!/bin/sh\nexec /bin/sh \"$@\"\n")?;
    fs::set_permissions(shell, fs::Permissions::from_mode(0o700))?;
    let script = r#"#!/bin/sh
printf '%s\n' "$PWD" "$AIRSHIP_SPEC" "$AIRSHIP_UNIT" "$AIRSHIP_FRAMEWORK_DIR" "$AIRSHIP_MODE" "$AIRSHIP_RESUME" > "$AIRSHIP_UNIT_DIR/environment"
"$AIRSHIP_BIN" whoami --json > "$AIRSHIP_UNIT_DIR/identity.tmp" || exit 125
/bin/mv "$AIRSHIP_UNIT_DIR/identity.tmp" "$AIRSHIP_UNIT_DIR/identity.json"
if [ "$AIRSHIP_UNIT" = "step-fixture" ]; then
 while ! "$AIRSHIP_BIN" exec --key agent --access read --prompt 'Synthetic runner turn' --last-message "$AIRSHIP_UNIT_DIR/last-message" --json > "$AIRSHIP_UNIT_DIR/exec-reply.tmp"; do /bin/sleep 0.1; done
 /bin/mv "$AIRSHIP_UNIT_DIR/exec-reply.tmp" "$AIRSHIP_UNIT_DIR/exec-reply.json"
 "$AIRSHIP_BIN" exec --key agent --prompt 'Completed-key retry' --json > "$AIRSHIP_UNIT_DIR/cached-reply.json" || exit 125
 printf '{"completed":["agent"]}' > "$AIRSHIP_UNIT_DIR/runner.json"
 "$AIRSHIP_BIN" _provider-exec fixture --key agent -- codex >/dev/null 2>&1 && exit 125
 "$AIRSHIP_BIN" _finish another-runner --json >/dev/null 2>&1 && exit 125
 printf '{"status":"done","summary":"synthetic runner completed"}' > "$AIRSHIP_UNIT_DIR/result.json"
 "$AIRSHIP_BIN" _finish "$AIRSHIP_UNIT" --json > "$AIRSHIP_UNIT_DIR/finish-reply.tmp" || exit 125
 /bin/mv "$AIRSHIP_UNIT_DIR/finish-reply.tmp" "$AIRSHIP_UNIT_DIR/finish-reply.json" || exit 125
fi
if [ ! -f "$AIRSHIP_UNIT_DIR/runner.json" ]; then
 printf '{"completed":["prepare"]}' > "$AIRSHIP_UNIT_DIR/runner.json"
fi
n=0
while [ "$n" -lt 3000 ]; do n=$((n+1)); /bin/sleep 0.02; done
"#;
    fs::write(directory.join("runner.sh"), script)?;
    fs::write(
        directory.join("runner.py"),
        script.trim_start_matches("#!/bin/sh\n"),
    )?;
    fs::set_permissions(
        directory.join("runner.py"),
        fs::Permissions::from_mode(0o600),
    )?;
    fs::write(
        directory.join("interpreter"),
        format!(
            "#!/bin/sh\nprintf '%s' routed > {}\nexec /bin/sh \"$@\"\n",
            quote(&root.join("interpreter-route"))
        ),
    )?;
    for name in ["runner.sh", "interpreter"] {
        fs::set_permissions(directory.join(name), fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(super) fn exercise(
    airship: &Path,
    root: &Path,
    daemon: &mut OwnedChild,
    server: &airship_engine::host::tmux::ManagedServer,
) -> io::Result<()> {
    let home = root.join("home/.airship");
    let directory = home.join("units/runner-fixture");
    let started = cli(
        airship,
        &[
            "lane",
            "runner",
            "synthetic",
            "--name",
            "runner-fixture",
            "--host",
            "local",
        ],
    )?;
    require(
        started["unit"]["process_kind"] == "runner",
        "runner launch did not retain process kind",
    )?;
    let identity_path = directory.join("identity.json");
    wait(|| Ok(identity_path.exists().then_some(())))?;
    let identity: Value = serde_json::from_slice(&fs::read(&identity_path)?)?;
    require(
        identity["data"]["caller"]["kind"] == "unit"
            && identity["data"]["caller"]["verified"] == true
            && identity["data"].get("callback").is_none(),
        "runner acquired helper or external authority",
    )?;
    let specification: Value = serde_json::from_slice(&fs::read(directory.join("spec.json"))?)?;
    require(
        specification["unit"] == "runner-fixture" && specification["ref"] == "synthetic",
        "runner specification lost role input",
    )?;
    let environment = fs::read_to_string(directory.join("environment"))?;
    require(
        environment.lines().last() == Some("0"),
        "first runner launch was marked resume",
    )?;
    let pane = server
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.session == "runner-fixture")
        .ok_or_else(|| error("runner pane missing"))?;
    let process = NativeProcessInspector.inspect(pane.pid)?.identity;
    let session = server
        .read()
        .sessions()
        .map_err(error)?
        .into_iter()
        .find(|session| session.name == "runner-fixture")
        .ok_or_else(|| error("runner session missing"))?
        .id;
    cli(airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "runner service stop failed",
    )?;
    *daemon = service(airship, root)?;
    require(
        NativeProcessInspector.inspect(pane.pid)?.identity == process,
        "service restart replaced runner process",
    )?;
    cli(airship, &["stop", "runner-fixture"])?;
    fs::remove_file(&identity_path)?;
    cli(airship, &["restart", "runner-fixture"])?;
    wait(|| Ok(identity_path.exists().then_some(())))?;
    require(
        fs::read_to_string(directory.join("environment"))?
            .lines()
            .last()
            == Some("1")
            && fs::read_to_string(directory.join("runner.json"))?
                == "{\"completed\":[\"prepare\"]}",
        "runner restart lost resume environment or checkpoints",
    )?;
    require(
        server
            .read()
            .sessions()
            .map_err(error)?
            .iter()
            .any(|row| row.id == session),
        "runner restart replaced native tmux session",
    )?;
    cli(airship, &["close", "runner-fixture"])?;
    let config = home.join("config.json");
    let original = fs::read(&config)?;
    let mut document: Value = serde_json::from_slice(&original)?;
    document["hosts"]["local"]["frameworks"] =
        json!({"python":home.join("frameworks/callbacks/interpreter")});
    fs::write(&config, document.to_string())?;
    cli(
        airship,
        &[
            "lane",
            "runnerpy",
            "--name",
            "python-fixture",
            "--host",
            "local",
        ],
    )?;
    wait(|| {
        Ok(home
            .join("units/python-fixture/identity.json")
            .exists()
            .then_some(()))
    })?;
    require(
        root.join("interpreter-route").exists(),
        "runner did not use configured interpreter outside PATH",
    )?;
    cli(airship, &["close", "python-fixture"])?;
    document["hosts"]["local"]["frameworks"]["python"] = json!(root.join("absent-interpreter"));
    fs::write(&config, document.to_string())?;
    let failed = cli(
        airship,
        &[
            "lane",
            "runnerpy",
            "--name",
            "missing-interpreter",
            "--host",
            "local",
        ],
    )?;
    require(
        failed["unit"]["activity"] == "failed"
            && failed["unit"]["result"]["error"]["code"] == "hook_interpreter_missing"
            && failed["unit"]["result"]["error"]["hint"].is_string(),
        "runner interpreter failure became an outer refusal or lost remedy",
    )?;
    require(
        !home
            .join("units/missing-interpreter/identity.json")
            .exists(),
        "invalid explicit interpreter fell back to PATH",
    )?;
    cli(airship, &["close", "missing-interpreter"])?;
    fs::write(config, original)?;
    execution(airship, root, daemon, server)?;
    native_gate(airship, root, daemon, server)?;
    Ok(())
}

fn execution(
    airship: &Path,
    root: &Path,
    daemon: &mut OwnedChild,
    server: &airship_engine::host::tmux::ManagedServer,
) -> io::Result<()> {
    let outside = cli_envelope(airship, &["exec", "--prompt", "synthetic"])?;
    require(
        outside["error"]["code"] == "exec_outside_runner",
        "external caller entered runner exec",
    )?;
    let home = root.join("home/.airship");
    let directory = home.join("units/step-fixture");
    let config = home.join("config.json");
    let original_config = fs::read(&config)?;
    let mut settings: Value = serde_json::from_slice(&original_config)?;
    settings["providers"]["fixture"] = json!({"id":"fixture","name":"Synthetic provider","base_url":"https://provider.example.invalid/v1","wire_api":"responses","headers":{},"models":[]});
    fs::write(&config, settings.to_string())?;
    let secrets = home.join("secrets");
    fs::create_dir_all(&secrets)?;
    fs::set_permissions(&secrets, fs::Permissions::from_mode(0o700))?;
    let secret = secrets.join("fixture.key");
    fs::write(&secret, "synthetic-provider-value")?;
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600))?;
    let shim = root.join("bin/codex");
    let original = fs::read(&shim)?;
    fs::write(
        &shim,
        r#"#!/bin/sh
unit_dir="$AIRSHIP_HOME/units/step-fixture"
[ "$AIRSHIP_PROVIDER_KEY" = synthetic-provider-value ] || exit 125
printf '%s\n' injected > "$unit_dir/provider-injected"
printf '%s\n' "$*" >> "$unit_dir/runtime-launches"
printf '%s\n' "$$" > "$unit_dir/runtime-pid"
"$AIRSHIP_BIN" whoami --json > "$unit_dir/step-identity.tmp" || exit 125
/bin/mv "$unit_dir/step-identity.tmp" "$unit_dir/step-identity.json"
printf '%s\n' '{"type":"thread.started","thread_id":"abcdef01-1234-4234-8234-123456789abc"}'
while [ ! -f "$unit_dir/release-runtime" ]; do /bin/sleep 0.02; done
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"Synthetic runner result"}}' '{"type":"turn.completed"}'
"#,
    )?;
    cli(
        airship,
        &[
            "lane",
            "runnerexec",
            "--name",
            "step-fixture",
            "--provider",
            "fixture",
            "--cwd",
            &root.join("home").display().to_string(),
            "--host",
            "local",
        ],
    )?;
    wait(|| Ok(directory.join("step-identity.json").exists().then_some(())))?;
    let identity: Value = serde_json::from_slice(&fs::read(directory.join("step-identity.json"))?)?;
    require(
        identity["data"]["caller"]["kind"] == "unit"
            && identity["data"]["caller"]["verified"] == true
            && identity["data"].get("callback").is_none(),
        "headless step lost Unit authority",
    )?;
    let session = "abcdef01-1234-4234-8234-123456789abc";
    wait(|| {
        Ok(
            (cli(airship, &["show", "step-fixture"])?["unit"]["session_id"] == session)
                .then_some(()),
        )
    })?;
    let pid: u32 = fs::read_to_string(directory.join("runtime-pid"))?
        .trim()
        .parse()
        .map_err(error)?;
    let process = NativeProcessInspector.inspect(pid)?.identity;
    cli(airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "step fixture service stop failed",
    )?;
    require(
        NativeProcessInspector.inspect(pid)?.identity == process,
        "service stop replaced the headless runtime",
    )?;
    *daemon = service(airship, root)?;
    require(
        fs::read_to_string(directory.join("runtime-launches"))?
            .lines()
            .count()
            == 1,
        "service restart launched a duplicate native session",
    )?;
    cli(airship, &["stop", "step-fixture"])?;
    require(
        !NativeProcessInspector
            .inspect(pid)
            .is_ok_and(|current| current.identity == process),
        "unit stop retained its headless runtime",
    )?;
    cli(airship, &["restart", "step-fixture"])?;
    wait(|| {
        Ok((fs::read_to_string(directory.join("runtime-launches"))?
            .lines()
            .count()
            == 2)
            .then_some(()))
    })?;
    let launches = fs::read_to_string(directory.join("runtime-launches"))?;
    require(
        launches
            .lines()
            .last()
            .is_some_and(|line| line.contains("resume") && line.contains(session)),
        "stopped runner did not resume its exact native session",
    )?;
    fs::write(directory.join("release-runtime"), "release")?;
    wait(|| Ok(directory.join("finish-reply.json").exists().then_some(())))?;
    let first: Value = serde_json::from_slice(&fs::read(directory.join("exec-reply.json"))?)?;
    let cached: Value = serde_json::from_slice(&fs::read(directory.join("cached-reply.json"))?)?;
    require(
        first["ok"] == true
            && first["data"]["session_id"] == session
            && first["data"]["last_message"] == "Synthetic runner result"
            && cached["data"] == first["data"],
        "completed runner key lost its saved result",
    )?;
    require(
        fs::read_to_string(directory.join("runtime-launches"))?
            .lines()
            .count()
            == 2,
        "completed runner key launched another process",
    )?;
    require(
        !server
            .read()
            .panes()
            .map_err(error)?
            .iter()
            .any(|pane| pane.session == "step-fixture" && pane.window.starts_with("step-")),
        "completed headless step retained its tmux window",
    )?;
    let finished: Value = serde_json::from_slice(&fs::read(directory.join("finish-reply.json"))?)?;
    require(
        finished["ok"] == true
            && finished["data"]["finished"] == true
            && directory.join("provider-injected").exists(),
        "runner finish or provider secret injection failed",
    )?;
    require(
        !fs::read_to_string(directory.join("runtime-launches"))?
            .contains("synthetic-provider-value"),
        "provider credential entered recorded runtime argv",
    )?;
    cli(airship, &["close", "step-fixture"])?;
    fs::write(config, original_config)?;
    fs::remove_file(secret)?;
    fs::write(shim, original)?;
    Ok(())
}

fn native_gate(
    airship: &Path,
    root: &Path,
    daemon: &mut OwnedChild,
    server: &airship_engine::host::tmux::ManagedServer,
) -> io::Result<()> {
    let directory = root.join("home/.airship/units/native-fixture");
    cli(
        airship,
        &[
            "lane",
            "gate",
            "--name",
            "native-fixture",
            "--cwd",
            &root.join("home").display().to_string(),
            "--host",
            "local",
        ],
    )?;
    wait(|| {
        let state: Value = fs::read(directory.join("runner.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Value::Null);
        Ok(
            (state["steps"].get("deps").is_some() && directory.join("gate-runs").exists())
                .then_some(()),
        )
    })?;
    let checkpoint = fs::read(directory.join("runner.json"))?;
    let pane = server
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.session == "native-fixture" && !pane.window.starts_with("step-"))
        .ok_or_else(|| error("native runner pane missing"))?;
    let process = NativeProcessInspector.inspect(pane.pid)?.identity;
    cli(airship, &["service", "stop", "--operator"])?;
    require(
        daemon.wait(Duration::from_secs(10))?.success(),
        "native runner service stop failed",
    )?;
    *daemon = service(airship, root)?;
    require(
        NativeProcessInspector.inspect(pane.pid)?.identity == process
            && fs::read(directory.join("runner.json"))? == checkpoint,
        "service restart changed native runner process or checkpoints",
    )?;
    fs::write(directory.join("release-gate"), "release")?;
    wait(|| Ok(directory.join("result.json").exists().then_some(())))?;
    let result: Value = serde_json::from_slice(&fs::read(directory.join("result.json"))?)?;
    require(
        result["status"] == "done",
        "native gate failed after service restart",
    )?;
    cli(airship, &["stop", "native-fixture"])?;
    fs::remove_file(directory.join("result.json"))?;
    cli(airship, &["restart", "native-fixture"])?;
    wait(|| Ok(directory.join("result.json").exists().then_some(())))?;
    require(
        fs::read_to_string(directory.join("gate-runs"))?
            .lines()
            .count()
            == 1
            && fs::read_to_string(directory.join("dependency-discovery"))?
                .lines()
                .count()
                == 1,
        "native runner replayed its completed command or dependency checkpoint",
    )?;
    cli(airship, &["close", "native-fixture"])?;
    Ok(())
}
