use super::*;

pub(super) fn prepare(root: &Path, home: &Path, executable: &Path) -> io::Result<()> {
    let directory = home.join("frameworks/callbacks");
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("framework.json"),json!({"api":1,"name":"callbacks","summary":"Synthetic callback authority","extends":"default","version":"1.0.0","requires_core":">=1.0,<2","roles":{"callback":{"kind":"orchestrator","resolve":"probe.sh"},"crash":{"kind":"orchestrator","resolve":"crash.sh"},"hang":{"kind":"orchestrator","resolve":"hang.sh"}}}).to_string())?;
    fs::write(
        directory.join("probe.sh"),
        format!(
            "#!/bin/sh\n/bin/cat > {}\nAIRSHIP_UNIT=forged AIRSHIP_LAUNCH=forged AIRSHIP_CAPS=all {} units-scenario --callback-probe {} || exit 125\nif [ -f {} ]; then printf '%s' '{{\"api\":1,\"ok\":true,\"result\":{{\"refuse\":{{\"code\":\"fixture_refusal\",\"message\":\"fixture refused\"}}}}}}'; else printf '%s' '{{\"api\":1,\"ok\":true,\"result\":{{\"parent\":\"forged-parent\"}},\"state\":{{\"saved\":true}},\"log\":[\"credential=synthetic-sensitive\"]}}'; fi\n",
            quote(&root.join("helper-request.json")),
            quote(executable),
            quote(root),
            quote(&root.join("refuse-helper"))
        ),
    )?;
    fs::write(
        directory.join("crash.sh"),
        "#!/bin/sh\nprintf '%s' 'credential=synthetic-sensitive' >&2\nprintf '%s' malformed\n",
    )?;
    fs::write(
        directory.join("hang.sh"),
        format!(
            "#!/bin/sh\nprintf ready > {}\n/bin/sleep 90\n",
            quote(&root.join("helper-hung"))
        ),
    )?;
    for name in ["probe.sh", "crash.sh", "hang.sh"] {
        fs::set_permissions(directory.join(name), fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
fn call(command: CommandId, arguments: Value) -> io::Result<Value> {
    let mut stream = request(command, arguments, &key()?)?;
    match receive(&mut stream)? {
        Message::Reply { envelope, .. } => serde_json::to_value(envelope).map_err(error),
        message => Err(error(format!(
            "callback unexpectedly accepted: {message:?}"
        ))),
    }
}
pub(super) fn probe(root: &Path) -> io::Result<()> {
    for command in [
        CommandId::Status,
        CommandId::Ls,
        CommandId::Whoami,
        CommandId::Guide,
    ] {
        let reply = call(command, json!({}))?;
        require(
            reply["ok"] == true,
            &format!("callback read {} failed: {reply}", command.wire()),
        )?;
        if command == CommandId::Whoami {
            require(
                reply["data"]["callback"]["job_id"].is_string()
                    && reply["data"]["may"]["answer"] == false
                    && reply["data"]["may"]["start"] == false
                    && reply["data"]["may"]["change_permissions"] == false,
                "forged environment broadened helper identity",
            )?;
            fs::write(root.join("helper-whoami.json"), reply.to_string())?;
        }
    }
    let shown = call(CommandId::Show, json!({"target":"fixture"}))?;
    require(
        shown["ok"] == true || shown["error"]["code"] == "unit_not_found",
        "show did not retain ordinary visibility",
    )?;
    for (command, arguments) in [
        (
            CommandId::Answer,
            json!({"id":"fixture","text":"synthetic","operator":true}),
        ),
        (
            CommandId::ConfigSet,
            json!({"key":"permissions.mode","value":"unattended"}),
        ),
        (CommandId::ProvidersRm, json!({"id":"fixture"})),
        (
            CommandId::HostSet,
            json!({"id":"local","permissions":"unattended"}),
        ),
        (CommandId::InternalFinish, json!({"unit":"fixture"})),
        (CommandId::InternalRehydrate, json!({"dir":root})),
        (
            CommandId::Move,
            json!({"target":"fixture","to":"elsewhere"}),
        ),
        (CommandId::Start, json!({"name":"escaped"})),
        (
            CommandId::Start,
            json!({"name":"escaped","cap":"+inbox,+restart"}),
        ),
        (CommandId::Stop, json!({"target":"fixture"})),
        (
            CommandId::Send,
            json!({"target":"fixture","text":"synthetic","queue":true}),
        ),
    ] {
        let reply = call(command, arguments)?;
        require(
            reply["ok"] == false && reply["error"]["code"] == "operator_only",
            &format!("helper denial {} failed: {reply}", command.wire()),
        )?;
    }
    let executable = PathBuf::from(
        std::env::var_os("AIRSHIP_BIN").ok_or_else(|| error("missing callback executable"))?,
    );
    let reply = cli_envelope(&executable, &["whoami"])?;
    require(
        reply["data"]["callback"]["job_id"].is_string() && reply["data"]["may"]["answer"] == false,
        "CLI callback lost Helper authority",
    )?;
    fs::write(root.join("helper-probed"), "passed")?;
    Ok(())
}
pub(super) fn exercise(executable: &Path, root: &Path) -> io::Result<()> {
    require(
        root.join("helper-probed").exists(),
        "resolver did not complete synchronous callbacks before start",
    )?;
    let captured_request: Value =
        serde_json::from_slice(&fs::read(root.join("helper-request.json"))?)?;
    require(
        captured_request["input"]["caller"]["unit"].is_null(),
        "external resolver acquired a unit parent",
    )?;
    let shown = cli(executable, &["show", "fixture"])?;
    require(
        shown["unit"]["parent"].is_null(),
        "resolver output changed immutable parent",
    )?;
    fs::write(root.join("refuse-helper"), "refuse")?;
    let refusal = cli_envelope(
        executable,
        &["start", "refused", "--role", "callback", "--idle"],
    )?;
    require(
        refusal["error"]["code"] == "role_refused"
            && refusal["error"]["details"]["framework_code"] == "fixture_refusal",
        &format!("resolver refusal policy failed: {refusal}"),
    )?;
    fs::remove_file(root.join("refuse-helper"))?;
    let captured: Value = serde_json::from_slice(&fs::read(root.join("helper-request.json"))?)?;
    require(
        captured["state"]["saved"] == true,
        "hook state was not returned transactionally",
    )?;
    let builtin = cli_envelope(
        executable,
        &["start", "fixture", "--role", "orchestrator", "--idle"],
    )?;
    require(
        builtin["error"]["code"] == "already_exists",
        &format!("executable builtin resolver failed: {builtin}"),
    )?;
    let failed = cli_envelope(
        executable,
        &["start", "crashed", "--role", "crash", "--idle"],
    )?;
    require(
        failed["error"]["code"] == "framework_hook_failed"
            && !failed.to_string().contains("synthetic-sensitive"),
        "malformed resolver leaked its stderr or wrong isolation",
    )?;
    let home = PathBuf::from(std::env::var_os("AIRSHIP_HOME").ok_or_else(|| error("home"))?);
    let own = NativeProcessInspector.inspect(std::process::id())?;
    let roots =
        airship_engine::storage::read_helper_roots(&home, own.identity.uid).map_err(error)?;
    require(
        roots.len() >= 5 && roots.iter().all(|root| !root.active),
        "completed hook authority was not durably revoked",
    )?;
    struct Reject;
    impl airship_engine::framework::hooks::Admission for Reject {
        fn register(&mut self, _pid: u32) -> Result<(), airship_engine::framework::Failure> {
            Err(airship_engine::framework::Failure {
                code: "framework_hook_failed".into(),
                message: "fixture registration rejected".into(),
                hint: "fixture".into(),
            })
        }
    }
    fs::remove_file(root.join("helper-probed"))?;
    let context = airship_engine::framework::hooks::Context {
        home: home.clone(),
        airship_bin: executable.into(),
        host: "local".into(),
        path: std::env::var_os("PATH").unwrap_or_default(),
        python: None,
        environment: std::env::vars_os().collect(),
    };
    let entry = airship_engine::framework::EntryPoint {
        path: home.join("frameworks/callbacks/probe.sh"),
        directory: home.join("frameworks/callbacks"),
        builtin: None,
        framework: "callbacks@1".into(),
    };
    let invocation =
        airship_engine::framework::hooks::invocation(&entry, None, &context.path).map_err(error)?;
    let refused = airship_engine::framework::hooks::dispatch_admitted(
        invocation,
        &entry,
        "role.resolve",
        &json!({"api":1}),
        &context,
        Duration::from_secs(1),
        &mut Reject,
    );
    require(
        refused.is_err() && !root.join("helper-probed").exists(),
        "registration failure released callback code",
    )?;
    fs::write(
        root.join("callbacks-passed"),
        "G0-CB-01 local existing service reads/denials; G0-CB-02 callback reentrancy and bounded timeout",
    )?;
    Ok(())
}

pub(super) fn deadline(executable: &Path, root: &Path) -> io::Result<()> {
    let mut hanging = request(
        CommandId::Start,
        json!({"name":"hung","role":"hang","idle":true}),
        &key()?,
    )?;
    hanging.set_read_timeout(Some(Duration::from_secs(75)))?;
    wait(|| Ok(root.join("helper-hung").exists().then_some(())))?;
    let started = Instant::now();
    cli(executable, &["status", "--brief"])?;
    cli(
        executable,
        &[
            "ask",
            "--as",
            "fixture",
            "--question",
            "Synthetic independent mutation",
            "--rec",
            "Continue",
        ],
    )?;
    require(
        started.elapsed() < Duration::from_secs(5),
        "waiting hook stalled unrelated reads or mutations",
    )?;
    let Message::Reply { envelope, .. } = receive(&mut hanging)? else {
        return Err(error("hung resolver accepted a launch"));
    };
    require(
        !envelope.ok
            && envelope
                .error
                .as_ref()
                .is_some_and(|failure| failure.code == "framework_hook_failed"),
        "hung resolver did not time out",
    )?;
    Ok(())
}
