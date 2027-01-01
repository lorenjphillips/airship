use super::*;
use airship_engine::runtimes::ReadAdapter;

async fn account_service(root: &Path) -> TestResult<Service> {
    let mut service = service(root).await?;
    let context = service.units.as_mut().ok_or("unit context missing")?;
    let stub = context.runtimes.remove("stub").ok_or("stub missing")?;
    context.runtimes.insert("claude".into(), stub);
    context
        .read_adapters
        .insert("claude".into(), ReadAdapter::Claude);
    Ok(service)
}

fn command(command: CommandId, arguments: Value) -> Invocation {
    Invocation {
        command,
        arguments: arguments.as_object().cloned().unwrap_or_default(),
        options: Default::default(),
    }
}

fn start(root: &Path, name: &str, account: Option<&str>) -> Invocation {
    let mut start = invocation(root);
    start.arguments.insert("name".into(), json!(name));
    start.arguments.insert("runtime".into(), json!("claude"));
    if let Some(account) = account {
        start.arguments.insert("account".into(), json!(account));
    }
    start
}

async fn accounts(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: Invocation,
) -> Result<Value, ErrorRecord> {
    super::super::super::runtime_cmds::accounts(service, caller, &invocation, request_key().ok())
        .await
        .map(|(data, _)| data)
}

#[test]
fn accounts_select_the_runtime_home_for_new_units() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = account_service(&fixture.0).await?;
        let (mut caller, _origin, _destination) =
            delegated(&fixture.0, true, Default::default()).await?;
        let listed = accounts(
            &service,
            &mut caller,
            command(CommandId::AccountsLs, json!({})),
        )
        .await
        .map_err(failure)?;
        assert_eq!(listed["accounts"].as_array().map(Vec::len), Some(1));
        assert_eq!(listed["accounts"][0]["id"], "claude:default");
        assert_eq!(listed["accounts"][0]["default"], true);
        assert_eq!(listed["accounts"][0]["home"], Value::Null);
        assert_eq!(listed["accounts"][0]["windows"], json!([]));
        let added = accounts(
            &service,
            &mut caller,
            command(
                CommandId::AccountsAdd,
                json!({"runtime":"claude","name":"work"}),
            ),
        )
        .await
        .map_err(failure)?;
        let directory = service.home.join("accounts/claude/work");
        assert_eq!(added["account"]["id"], "claude:work");
        assert_eq!(added["account"]["home"], json!(directory));
        assert_eq!(added["account"]["default"], false);
        assert!(directory.is_dir());
        for (name, account) in [("named", Some("work")), ("plain", None)] {
            dispatch(
                &service,
                &mut caller,
                &start(&fixture.0, name, account),
                Some(request_key()?),
            )
            .await
            .map_err(failure)?;
        }
        let saved = snapshot(&service).await.map_err(failure)?;
        let unit = |name: &str| saved.units.iter().find(|unit| unit.name == name);
        let named = unit("named").ok_or("named unit missing")?;
        assert_eq!(
            named.spec.launch.env.get("CLAUDE_CONFIG_DIR"),
            Some(&directory.display().to_string())
        );
        assert_eq!(units::public_unit(named)["account"], "claude:work");
        let plain = unit("plain").ok_or("plain unit missing")?;
        assert!(!plain.spec.launch.env.contains_key("AIRSHIP_ACCOUNT"));
        assert_eq!(units::public_unit(plain)["account"], "claude:default");
        let refused = dispatch(
            &service,
            &mut caller,
            &start(&fixture.0, "absent", Some("absent")),
            Some(request_key()?),
        )
        .await
        .err()
        .ok_or("unknown account accepted")?;
        assert_eq!(refused.code, "invalid_value");
        accounts(
            &service,
            &mut caller,
            command(CommandId::AccountsDefault, json!({"id":"claude:work"})),
        )
        .await
        .map_err(failure)?;
        dispatch(
            &service,
            &mut caller,
            &start(&fixture.0, "defaulted", None),
            Some(request_key()?),
        )
        .await
        .map_err(failure)?;
        let saved = snapshot(&service).await.map_err(failure)?;
        let defaulted = saved
            .units
            .iter()
            .find(|unit| unit.name == "defaulted")
            .ok_or("defaulted unit missing")?;
        assert_eq!(units::public_unit(defaulted)["account"], "claude:work");
        let busy = accounts(
            &service,
            &mut caller,
            command(CommandId::AccountsRm, json!({"id":"claude:work"})),
        )
        .await
        .err()
        .ok_or("account in use was removed")?;
        assert_eq!(busy.code, "busy");
        assert!(directory.is_dir());
        units::request(
            &service.writer,
            Request::Transition {
                unit: defaulted.id.clone(),
                operation: defaulted.operation_id.clone(),
                phase: "stopped".into(),
                diagnostic: None,
            },
        )
        .await?;
        let stopped = accounts(
            &service,
            &mut caller,
            command(CommandId::AccountsRm, json!({"id":"claude:work"})),
        )
        .await
        .err()
        .ok_or("account of a stopped unit was removed")?;
        assert_eq!(stopped.code, "busy");
        assert!(stopped.message.contains("defaulted"));
        assert!(directory.is_dir());
        accounts(
            &service,
            &mut caller,
            command(
                CommandId::AccountsAdd,
                json!({"runtime":"claude","name":"spare"}),
            ),
        )
        .await
        .map_err(failure)?;
        let removed = accounts(
            &service,
            &mut caller,
            command(CommandId::AccountsRm, json!({"id":"claude:spare"})),
        )
        .await
        .map_err(failure)?;
        assert_eq!(removed["accounts"].as_array().map(Vec::len), Some(2));
        assert!(!service.home.join("accounts/claude/spare").exists());
        Ok(())
    })
}

#[test]
fn restart_account_switch_carries_the_conversation_between_homes() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut service = account_service(&fixture.0).await?;
        let context = service.units.as_mut().ok_or("unit context missing")?;
        context.runtimes.insert(
            "codex".into(),
            Arc::new(airship_engine::runtimes::codex::Codex::default()),
        );
        context
            .read_adapters
            .insert("codex".into(), ReadAdapter::Codex);
        let (mut caller, _origin, _destination) =
            delegated(&fixture.0, true, Default::default()).await?;
        accounts(
            &service,
            &mut caller,
            command(
                CommandId::AccountsAdd,
                json!({"runtime":"claude","name":"work"}),
            ),
        )
        .await
        .map_err(failure)?;
        dispatch(
            &service,
            &mut caller,
            &start(&fixture.0, "talk", None),
            Some(request_key()?),
        )
        .await
        .map_err(failure)?;
        let saved = snapshot(&service).await.map_err(failure)?;
        let unit = saved.units.first().ok_or("unit missing")?;
        let session = unit.session_id.clone().ok_or("session missing")?;
        let origin = super::super::accounts::Origin {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            session: Some(session.clone()),
        };
        let before = ReadAdapter::Claude.config_home(&unit.spec.launch.env);
        let key = airship_engine::runtimes::claude::session::project_key(Path::new(&unit.spec.cwd))
            .ok_or("project key missing")?;
        let transcript = Path::new("projects")
            .join(key)
            .join(format!("{session}.jsonl"));
        let mut untouched = unit.spec.clone();
        account_switch(&service, &mut untouched, &origin, "work", false)
            .await
            .map_err(failure)?;
        std::fs::create_dir_all(before.join(&transcript).parent().ok_or("no parent")?)?;
        std::fs::write(before.join(&transcript), "{\"type\":\"user\"}\n")?;
        let mut spec = unit.spec.clone();
        account_switch(&service, &mut spec, &origin, "work", false)
            .await
            .map_err(failure)?;
        let after = service.home.join("accounts/claude/work");
        assert_eq!(ReadAdapter::Claude.config_home(&spec.launch.env), after);
        assert_eq!(spec.launch.env["AIRSHIP_ACCOUNT"], "claude:work");
        assert_eq!(
            std::fs::read_to_string(after.join(&transcript))?,
            "{\"type\":\"user\"}\n"
        );
        let tail = "{\"type\":\"user\"}\n{\"type\":\"assistant\"}\n{\"type\":\"user\"}\n";
        std::fs::write(before.join(&transcript), tail)?;
        super::super::accounts::carry_stopped(&service, unit, &spec)
            .await
            .map_err(failure)?;
        assert_eq!(std::fs::read_to_string(after.join(&transcript))?, tail);
        std::fs::write(
            after.join(&transcript),
            "{\"type\":\"user\"}\n{\"type\":\"assistant\"}\n",
        )?;
        account_switch(&service, &mut spec, &origin, "default", false)
            .await
            .map_err(failure)?;
        let restored = ReadAdapter::Claude.config_home(&spec.launch.env);
        assert_ne!(restored, after);
        assert!(restored.starts_with(std::fs::canonicalize(&fixture.0)?));
        assert!(!spec.launch.env.contains_key("AIRSHIP_ACCOUNT"));
        assert_eq!(
            std::fs::read_to_string(restored.join(&transcript))?
                .lines()
                .count(),
            2
        );
        let refused = account_switch(&service, &mut spec, &origin, "absent", false)
            .await
            .err()
            .ok_or("unknown account accepted")?;
        assert_eq!(refused.code, "invalid_value");
        assert_eq!(ReadAdapter::Claude.config_home(&spec.launch.env), restored);
        accounts(
            &service,
            &mut caller,
            command(
                CommandId::AccountsAdd,
                json!({"runtime":"codex","name":"spare"}),
            ),
        )
        .await
        .map_err(failure)?;
        let mut other = unit.spec.clone();
        other.runtime = "codex".into();
        let signed_out = account_switch(&service, &mut other, &origin, "spare", false)
            .await
            .err()
            .ok_or("signed-out account accepted")?;
        assert_eq!(signed_out.code, "invalid_value");
        assert!(
            signed_out.message.contains("codex:spare is not signed in"),
            "{}",
            signed_out.message
        );
        assert!(signed_out.message.contains("keeps running under"));
        Ok(())
    })
}

#[tokio::test(start_paused = true)]
async fn dropping_sign_out_releases_the_account() -> TestResult {
    let fixture = Fixture::new()?;
    let service = account_service(&fixture.0).await?;
    let mut caller = session_cmds::service_caller(&service).map_err(failure)?;
    let unit = super::super::completion_tests::begin(&service, "worker", None, |spec| {
        spec["runtime"] = json!("claude");
    })
    .await?;
    let _snapshot = service
        .units
        .as_ref()
        .ok_or("context")?
        .snapshot
        .lock()
        .await;
    let mut request = Box::pin(accounts(
        &service,
        &mut caller,
        command(
            CommandId::AccountsSignOut,
            json!({"id":"claude:default","force":true}),
        ),
    ));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut request)
            .await
            .is_err()
    );
    let available = || runtime_cmds::launchable(&service, &unit.spec);
    assert!(available().is_err_and(|failure| failure.code == "busy"));
    drop(request);
    available().map_err(failure)?;
    Ok(())
}

#[test]
fn sign_out_refuses_units_and_read_only_operators_even_with_force() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut service = account_service(&fixture.0).await?;
        let tmux = fixture.0.join("tmux");
        std::fs::write(&tmux, "#!/bin/sh\n: > \"$0.called\"\nexit 1\n")?;
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o700))?;
        let context = service.units.as_mut().ok_or("missing context")?;
        context.launcher.server = Client::new(
            tmux,
            Socket::Path(fixture.0.join("private.sock")),
            Default::default(),
        )?
        .managed(Hosting::Unregistered);
        let (unit, _origin, _destination) = delegated(&fixture.0, true, Default::default()).await?;
        let mut reader = settings::service_caller(&service).await.map_err(failure)?;
        reader.narrow(&identity::CallerHints {
            restrictions: identity::Restrictions {
                read_only: true,
                ..Default::default()
            },
            ..Default::default()
        });
        for mut caller in [unit, reader] {
            let refused = accounts(
                &service,
                &mut caller,
                command(
                    CommandId::AccountsSignOut,
                    json!({"id":"claude:default","force":true}),
                ),
            )
            .await
            .err()
            .ok_or("unauthorized sign-out")?;
            assert_eq!(refused.code, "operator_only");
            assert!(!fixture.0.join("tmux.called").exists());
        }
        Ok(())
    })
}
