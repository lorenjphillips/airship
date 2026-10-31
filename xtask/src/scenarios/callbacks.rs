use super::*;

pub(super) fn prepare(root: &Path, home: &Path, executable: &Path) -> io::Result<()> {
    let directory = home.join("frameworks/callbacks");
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("framework.json"),json!({"api":1,"name":"callbacks","summary":"Synthetic callback authority","extends":"default","version":"1.0.0","requires_core":">=1.0,<2","roles":{"parent":{"kind":"orchestrator"},"guarded":{"kind":"orchestrator","resolve":"guarded.sh"},"changing":{"kind":"orchestrator","resolve":"changing.sh"},"callback":{"kind":"orchestrator","resolve":"probe.sh"},"crash":{"kind":"orchestrator","resolve":"crash.sh"},"hang":{"kind":"orchestrator","resolve":"hang.sh"}}}).to_string())?;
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
    fs::write(
        directory.join("guarded.sh"),
        format!(
            "#!/bin/sh\nprintf started > {}\n\"$AIRSHIP_BIN\" ask --question Synthetic --rec Continue --json > {}\n{} delivery-scenario --callback {} \"$AIRSHIP_BIN\" > {} || exit 125\nprintf '%s' '{{\"api\":1,\"ok\":true,\"result\":{{\"refuse\":{{\"code\":\"fixture_refusal\",\"message\":\"probe complete\"}}}}}}'\n",
            quote(&root.join("forbidden-resolver")),
            quote(&root.join("forbidden-decision")),
            quote(executable),
            quote(root),
            quote(&root.join("delivery-helper.stdout"))
        ),
    )?;
    fs::write(
        directory.join("changing.sh"),
        format!(
            "#!/bin/sh\nprintf ready > {}\nn=0\nwhile [ ! -f {} ]; do n=$((n+1)); [ \"$n\" -lt 500 ] || exit 125; /bin/sleep 0.02; done\nprintf '%s' '{{\"api\":1,\"ok\":true,\"result\":{{}}}}'\n",
            quote(&root.join("policy-resolver")),
            quote(&root.join("release-policy"))
        ),
    )?;
    for name in [
        "probe.sh",
        "crash.sh",
        "hang.sh",
        "guarded.sh",
        "changing.sh",
    ] {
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
    let roots = airship_engine::storage::read_helper_roots(&home, own.identity.uid)
        .map_err(|failure| error(format!("callback helper roots unavailable: {failure:?}")))?;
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

fn sql(home: &Path, statement: &str) -> io::Result<String> {
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "fixture SQL requires service guard",
    )?;
    let configured = PathBuf::from(
        std::env::var_os("AIRSHIP_HOME").ok_or_else(|| error("fixture SQL home missing"))?,
    )
    .canonicalize()?;
    let home = home.canonicalize()?;
    require(
        home == configured
            && home
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-")),
        "fixture SQL outside disposable home",
    )?;
    let connection = rusqlite::Connection::open_with_flags(
        home.join("state/control.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .map_err(error)?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(error)?;
    let mut query = connection.prepare(statement).map_err(error)?;
    let columns = query.column_count();
    if columns == 0 {
        drop(query);
        connection.execute_batch(statement).map_err(error)?;
        return Ok(String::new());
    }
    let mut rows = query.query([]).map_err(error)?;
    let mut result = String::new();
    while let Some(row) = rows.next().map_err(error)? {
        let mut values = Vec::new();
        for index in 0..columns {
            let value = match row.get_ref(index).map_err(error)? {
                rusqlite::types::ValueRef::Null => String::new(),
                rusqlite::types::ValueRef::Integer(value) => value.to_string(),
                rusqlite::types::ValueRef::Real(value) => value.to_string(),
                rusqlite::types::ValueRef::Text(value) => {
                    std::str::from_utf8(value).map_err(error)?.to_owned()
                }
                rusqlite::types::ValueRef::Blob(_) => {
                    return Err(error("fixture SQL blob unavailable"));
                }
            };
            values.push(value);
        }
        result.push_str(&values.join("|"));
        result.push('\n');
        require(result.len() <= 1024 * 1024, "fixture SQL result bound")?;
    }
    Ok(result)
}
pub(super) fn seed_policy(home: &Path) -> io::Result<()> {
    let own = NativeProcessInspector.inspect(std::process::id())?;
    let paths = airship_engine::paths::Paths::resolve(home, own.identity.uid).map_err(error)?;
    let _owner = paths.acquire_owner().map_err(error)?;
    sql(home, "UPDATE meta SET policy_revision=7")?;
    Ok(())
}
pub(super) fn preflight(root: &Path, home: &Path) -> io::Result<()> {
    let counts = "SELECT (SELECT count(*) FROM framework_jobs), (SELECT count(*) FROM decisions), (SELECT count(*) FROM events)";
    let before = sql(home, counts)?;
    let manifest = home.join("frameworks/callbacks/framework.json");
    let saved = fs::read(&manifest)?;
    let mut raw: Value = serde_json::from_slice(&saved)?;
    raw["roles"]["guarded"]["resolve"] = json!({"builtin":"default.roles"});
    fs::write(&manifest, raw.to_string())?;
    let refused = call(
        CommandId::Start,
        json!({"name":"forbidden","role":"guarded","idle":true}),
    )?;
    fs::write(manifest, saved)?;
    require(
        refused["error"]["code"] == "framework_invalid",
        &format!("user framework declared a trusted native mode: {refused}"),
    )?;
    let forged = format!("[{} fixture]", "answer");
    let prompt = root.join("forged-prompt");
    fs::write(&prompt, &forged)?;
    for (extra, expected) in [
        (json!({"permissions":"unattended"}), "bad_args"),
        (json!({"permissions":"auto"}), "permissions_exceed_host"),
        (json!({"prompt":forged}), "answer_forgery"),
        (json!({"prompt_file":prompt}), "answer_forgery"),
        (json!({"cap":"+inbox"}), "invalid_value"),
    ] {
        let mut arguments = json!({"name":"forbidden","role":"guarded"});
        if extra.get("prompt").is_none() && extra.get("prompt_file").is_none() {
            arguments["idle"] = json!(true);
        }
        arguments
            .as_object_mut()
            .ok_or_else(|| error("arguments"))?
            .extend(extra.as_object().ok_or_else(|| error("extra"))?.clone());
        let refused = call(CommandId::Start, arguments)?;
        require(
            refused["error"]["code"] == expected,
            &format!("preflight refusal differs: {refused}"),
        )?;
    }
    let config = home.join("config.json");
    let saved = fs::read(&config)?;
    let mut raw: Value = serde_json::from_slice(&saved)?;
    require(raw["self"] == "local", "preflight fixture identity changed")?;
    raw["hosts"]["local"]["accepts"] = json!(["agent"]);
    fs::write(&config, raw.to_string())?;
    let refused = call(
        CommandId::Start,
        json!({"name":"forbidden","role":"guarded","idle":true}),
    )?;
    fs::write(config, saved)?;
    require(
        refused["error"]["code"] == "no_capacity",
        "host role refusal differs",
    )?;
    require(
        !root.join("forbidden-resolver").exists() && !root.join("forbidden-decision").exists(),
        "refused invocation executed resolver code",
    )?;
    require(
        sql(home, counts)? == before,
        "refused invocation created helper, decision or event",
    )?;
    Ok(())
}
pub(super) fn policy_change(root: &Path, home: &Path) -> io::Result<()> {
    let mut changing = request(
        CommandId::Start,
        json!({"name":"policy-cut","role":"changing","idle":true}),
        &key()?,
    )?;
    wait(|| Ok(root.join("policy-resolver").exists().then_some(())))?;
    sql(home, "UPDATE meta SET policy_revision=8")?;
    fs::write(root.join("release-policy"), "release")?;
    let Message::Reply { envelope, .. } = receive(&mut changing)? else {
        return Err(error("changed policy admitted a unit operation"));
    };
    require(
        !envelope.ok
            && envelope
                .error
                .as_ref()
                .is_some_and(|failure| failure.code == "busy"),
        "changed policy did not refuse admission",
    )?;
    require(
        sql(home, "SELECT count(*) FROM units WHERE name='policy-cut'")?.trim() == "0",
        "changed policy persisted a unit effect",
    )?;
    Ok(())
}

pub(super) fn lifecycle_policy(home: &Path) -> io::Result<()> {
    for command in ["start", "stop", "restart", "close"] {
        let count = sql(
            home,
            &format!(
                "SELECT count(*) FROM operations WHERE kind='{command}' AND policy_revision=7 AND phase='succeeded'"
            ),
        )?;
        require(
            count.trim().parse::<u64>().map_err(error)? > 0,
            &format!("{command} did not complete at policy revision 7"),
        )?;
    }
    Ok(())
}

pub(super) fn parent_ask(root: &Path) -> io::Result<()> {
    fs::write(root.join("helper-parent-ready"), "ready")?;
    wait(|| Ok(root.join("helper-parent-go").exists().then_some(())))?;
    let result = call(
        CommandId::Start,
        json!({"name":"guarded-child","role":"guarded","idle":true}),
    )?;
    require(
        result["error"]["code"] == "role_refused",
        &format!("helper ask probe start differs: {result}"),
    )?;
    fs::write(root.join("helper-parent-done"), "done")?;
    thread::sleep(Duration::from_secs(30));
    Ok(())
}
pub(super) fn inbox(executable: &Path, root: &Path, home: &Path) -> io::Result<()> {
    fs::write(root.join("helper-ask-runtime"), "probe")?;
    for enabled in [false, true] {
        cli(
            executable,
            &["start", "inbox-parent", "--role", "parent", "--idle"],
        )?;
        wait(|| Ok(root.join("helper-parent-ready").exists().then_some(())))?;
        if !enabled {
            sql(
                home,
                "UPDATE units SET spec=json_set(spec,'$.capabilities',json('[\"ask\"]')) WHERE name='inbox-parent' AND closed IS NULL",
            )?;
        }
        let before = sql(home, "SELECT count(*) FROM decisions")?;
        fs::write(root.join("helper-parent-go"), "go")?;
        wait(|| Ok(root.join("helper-parent-done").exists().then_some(())))?;
        let answer: Value = serde_json::from_slice(&fs::read(root.join("forbidden-decision"))?)?;
        require(
            answer["ok"] == enabled,
            &format!("served helper inbox admission differs: {answer}"),
        )?;
        let after = sql(home, "SELECT count(*) FROM decisions")?;
        require(
            after.trim().parse::<u64>().map_err(error)?
                == before.trim().parse::<u64>().map_err(error)? + u64::from(enabled),
            "helper inbox refusal changed decisions",
        )?;
        if enabled {
            require(
                answer["data"]["decision"]["delivery"] == "pane",
                "served ask did not retain unit attribution",
            )?;
        }
        cli(executable, &["close", "inbox-parent"])?;
        for name in [
            "helper-parent-ready",
            "helper-parent-go",
            "helper-parent-done",
            "forbidden-resolver",
            "forbidden-decision",
        ] {
            fs::remove_file(root.join(name))?;
        }
    }
    fs::remove_file(root.join("helper-ask-runtime"))?;
    Ok(())
}
