use super::*;

pub(super) fn prepare(root: &Path, home: &Path) -> io::Result<()> {
    let directory = home.join("frameworks/callbacks");
    let manifest = directory.join("framework.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&manifest)?)?;
    document["roles"]["runner"] = json!({"kind":"lane","runtime":"none","run":"runner.sh"});
    document["roles"]["runnerpy"] = json!({"kind":"lane","runtime":"none","run":"runner.py"});
    fs::write(manifest, document.to_string())?;
    let script = r#"#!/bin/sh
printf '%s\n' "$PWD" "$AIRSHIP_SPEC" "$AIRSHIP_UNIT" "$AIRSHIP_FRAMEWORK_DIR" "$AIRSHIP_MODE" "$AIRSHIP_RESUME" > "$AIRSHIP_UNIT_DIR/environment"
"$AIRSHIP_BIN" whoami --json > "$AIRSHIP_UNIT_DIR/identity.tmp" || exit 125
/bin/mv "$AIRSHIP_UNIT_DIR/identity.tmp" "$AIRSHIP_UNIT_DIR/identity.json"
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
    Ok(())
}
