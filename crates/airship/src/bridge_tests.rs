use super::*;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

#[test]
fn fanout_retains_answered_reports_and_transport_errors() -> TestResult {
    let mut failed = Envelope::failure(
        "doctor",
        "box-b",
        error("requirement_missing", "missing fixture"),
    );
    failed.data =
        json!({"verdict":"fail","checks":[{"id":"fixture","title":"fixture","verdict":"fail"}]});
    let report = aggregate(
        CommandId::Doctor,
        "box-a",
        vec!["box-b".into()],
        BTreeMap::from([("box-b".into(), Ok(failed.clone()))]),
    )
    .map_err(|failure| failure.message)?;
    assert_eq!(report.exit_code(), 6);
    assert_eq!(report.data["verdict"], "fail");
    assert_eq!(report.data["checks"][0]["id"], "box-b.fixture");
    assert_eq!(report.data["hosts"][0]["host"], "box-b");
    let partial = aggregate(
        CommandId::Doctor,
        "box-a",
        vec!["box-b".into(), "box-c".into()],
        BTreeMap::from([
            ("box-b".into(), Ok(failed)),
            ("box-c".into(), Err(error("unreachable", "fixture offline"))),
        ]),
    )
    .map_err(|failure| failure.message)?;
    assert_eq!(partial.exit_code(), 8);
    assert_eq!(
        partial.data["checks"]
            .as_array()
            .ok_or("missing checks")?
            .len(),
        1
    );
    let failure = partial.error.ok_or("missing partial failure")?;
    assert_eq!(failure.details["hosts"]["box-c"]["code"], "unreachable");
    assert_eq!(failure.details["unreachable"], json!(["box-c"]));
    assert!(failure.details["hosts"].get("box-b").is_none());
    Ok(())
}

#[test]
fn fanout_framework_failure_keeps_validation_exit() -> TestResult {
    let mut failed = Envelope::failure(
        "framework validate",
        "box-b",
        error("framework_checks_failed", "fixture checks failed"),
    );
    failed.data = json!({"verdict":"fail","checks":[{"id":"fixture","title":"fixture"}]});
    let report = aggregate(
        CommandId::FrameworkValidate,
        "box-a",
        vec!["box-b".into()],
        BTreeMap::from([("box-b".into(), Ok(failed))]),
    )
    .map_err(|failure| failure.message)?;
    assert_eq!(report.exit_code(), 14);
    assert_eq!(report.data["checks"][0]["title"], "box-b.fixture");
    Ok(())
}

#[test]
fn missed_deadline_on_a_connected_peer_is_a_timeout_not_unreachability() -> TestResult {
    let home = std::env::temp_dir().join(format!(
        "as-deadline-{}",
        airship_engine::operations::random_hex(8)?
    ));
    let runtime = crate::client::runtime().map_err(|failure| failure.message)?;
    runtime.block_on(async {
        let short = Some(Duration::from_millis(20));
        let cold = within_deadline(
            &home,
            "box-a",
            "box-b",
            CommandId::Status,
            short,
            std::future::pending(),
        )
        .await
        .err()
        .ok_or("missing deadline")?;
        assert_eq!(cold.code, "unreachable");
        assert_eq!(health::peers(&home)[0]["reachable"], false);
        let connected = within_deadline(&home, "box-a", "box-b", CommandId::Status, short, async {
            health::record(&home, "box-b", None);
            std::future::pending().await
        })
        .await
        .err()
        .ok_or("missing deadline")?;
        assert_eq!(connected.code, "timeout");
        assert_eq!(health::peers(&home)[0]["reachable"], true);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    })?;
    let spec = |id| {
        catalog::COMMANDS
            .iter()
            .find(|spec| spec.id == id)
            .ok_or("command missing")
    };
    let invocation = |command, arguments: Value| Invocation {
        command,
        arguments: arguments.as_object().cloned().unwrap_or_default(),
        options: Default::default(),
    };
    assert_eq!(
        fanout_deadline(spec(CommandId::Ls)?, &invocation(CommandId::Ls, json!({}))),
        Some(deadline::FANOUT_DEADLINE)
    );
    for command in [CommandId::Usage, CommandId::ModelsLs, CommandId::Projects] {
        assert_eq!(
            fanout_deadline(spec(command)?, &invocation(command, json!({}))),
            Some(deadline::REPORT_DEADLINE),
            "{command:?}"
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn sign_out_fanout_keeps_peer_results_while_the_local_gate_is_held() -> TestResult {
    use units::start_tests::{Fixture, failure, request_key, service};
    let fixture = Fixture::new()?;
    let service = service(&fixture.0).await?;
    let mut caller = settings::service_caller(&service).await.map_err(failure)?;
    let _guard = service.units.as_ref().ok_or("no units")?.gate.lock().await;
    let command = CommandId::AccountsSignOut;
    let invocation = Invocation {
        command,
        arguments: serde_json::Map::from_iter([("id".into(), json!("synthetic:work"))]),
        options: serde_json::Map::from_iter([("fan_out".into(), json!(true))]),
    };
    let spec = catalog::find(command.wire()).ok_or("missing sign-out")?;
    let client =
        airship_engine::moves::response_timeout(&invocation)?.unwrap_or(Duration::from_secs(30));
    let key = request_key()?;
    let local = within_deadline(
        &service.home,
        &service.host,
        &service.host,
        command,
        fanout_deadline(spec, &invocation),
        async {
            let (data, _) =
                runtime_cmds::accounts(&service, &mut caller, &invocation, Some(key)).await?;
            Ok(Envelope::success(command.wire(), &service.host, data))
        },
    );
    let stalled = tokio::time::timeout(client - Duration::from_secs(1), local).await?;
    let result = |host: &str, state: &str| json!({"hosts":[{"host":host,"runtime":"synthetic","account":"synthetic:work","state":state,"native_exit":"success"}]});
    let verified = Envelope::success(command.wire(), "box-a", result("box-a", "signed_out"));
    let offline = error("unreachable", "synthetic host offline");
    let rejection = error("sign_out_failed", "still signed in");
    let mut failed = Envelope::failure(command.wire(), "box-c", rejection);
    failed.data = result("box-c", "failed");
    let order = ["box-a", "box-b", "box-c", &service.host].map(String::from);
    let results = BTreeMap::from([
        ("box-a".into(), Ok(verified)),
        ("box-b".into(), Err(offline)),
        ("box-c".into(), Ok(failed)),
        (service.host.clone(), stalled),
    ]);
    let report = aggregate(command, &service.host, order.into(), results).map_err(failure)?;
    assert_eq!(report.exit_code(), 8);
    let rows = &report.data["hosts"];
    assert_eq!(rows[0]["state"], "signed_out");
    assert_eq!(rows[1]["host"], "box-b");
    assert_eq!(rows[1]["reachable"], false);
    assert_eq!(rows[1]["error"]["code"], "unreachable");
    assert_eq!(rows[2]["state"], "failed");
    assert_eq!(rows[2]["native_exit"], "success");
    assert_eq!(rows[2]["reachable"], true);
    assert_eq!(rows[2]["error"]["code"], "sign_out_failed");
    assert_eq!(rows[3]["host"], service.host);
    assert_eq!(rows[3]["reachable"], true);
    assert_eq!(rows[3]["error"]["code"], "timeout");
    let partial = report.error.ok_or("missing partial")?;
    assert_eq!(partial.code, "partial");
    for row in [&rows[1], &rows[2], &rows[3]] {
        assert_eq!(
            partial.details["hosts"][row["host"].as_str().ok_or("no host")?],
            row["error"]
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn sign_in_fanout_keeps_started_attempts_when_local_or_connected_hosts_stall() -> TestResult {
    let fixture = units::start_tests::Fixture::new()?;
    let command = CommandId::RuntimesSignIn;
    let spec = catalog::find(command.wire()).ok_or("missing sign-in")?;
    let mut invocation = Invocation {
        command,
        arguments: serde_json::Map::from_iter([("runtime".into(), json!("synthetic"))]),
        options: Default::default(),
    };
    for options in [json!({}), json!({"host":"box-local"})] {
        invocation.options = serde_json::from_value(options)?;
        assert_eq!(airship_engine::moves::response_timeout(&invocation)?, None);
    }
    for options in [
        json!({"host":"all"}),
        json!({"host":"box-peer","fan_out":true}),
    ] {
        invocation.options = serde_json::from_value(options)?;
        let client = airship_engine::moves::response_timeout(&invocation)?
            .unwrap_or(Duration::from_secs(30));
        if invocation.options.contains_key("fan_out") {
            assert!(client > Duration::from_secs(20));
            assert!(client <= Duration::from_secs(30));
        } else {
            assert_eq!(client, Duration::from_secs(45));
        }
        let deadline = fanout_deadline(spec, &invocation).ok_or("missing host budget")?;
        assert!(deadline > Duration::from_secs(6));
        assert!(client >= deadline + Duration::from_secs(10));
        for stalled_host in ["box-local", "box-peer"] {
            let home = &fixture.0;
            let reply = |host: &'static str| async move {
                if host == stalled_host {
                    health::record(home, host, None);
                    std::future::pending().await
                } else {
                    Ok(Envelope::success(
                        command.wire(),
                        host,
                        json!({"state":"signed_in"}),
                    ))
                }
            };
            let started = async {
                tokio::time::sleep(Duration::from_secs(12)).await;
                Ok(Envelope::success(
                    command.wire(),
                    "box-started",
                    json!({
                        "runtime":"synthetic","account":"synthetic:work","state":"starting",
                        "attempt":"synthetic-attempt","attempt_state":"starting"
                    }),
                ))
            };
            let bound = Some(deadline);
            let replies = async {
                tokio::join!(
                    within_deadline(
                        home,
                        "box-local",
                        "box-local",
                        command,
                        bound,
                        reply("box-local")
                    ),
                    within_deadline(
                        home,
                        "box-local",
                        "box-peer",
                        command,
                        bound,
                        reply("box-peer")
                    ),
                    within_deadline(home, "box-local", "box-started", command, bound, started),
                    within_deadline(
                        home,
                        "box-local",
                        "box-offline",
                        command,
                        bound,
                        std::future::pending()
                    ),
                )
            };
            let (local, peer, started, offline) =
                tokio::time::timeout(client - Duration::from_secs(5), replies).await?;
            let order = ["box-local", "box-peer", "box-started", "box-offline"].map(String::from);
            let results = order
                .iter()
                .cloned()
                .zip([local, peer, started, offline])
                .collect();
            let report = aggregate(command, "box-local", order.into(), results)
                .map_err(|failure| failure.message)?;
            assert_eq!(report.exit_code(), 8);
            let rows = report.data["hosts"].as_array().ok_or("missing rows")?;
            assert_eq!(rows.len(), 4);
            let stalled_index = usize::from(stalled_host == "box-peer");
            assert_eq!(rows[stalled_index]["error"]["code"], "timeout");
            assert_eq!(rows[stalled_index]["reachable"], true);
            assert_eq!(rows[1 - stalled_index]["state"], "signed_in");
            assert_eq!(rows[2]["attempt"], "synthetic-attempt");
            assert_eq!(rows[2]["attempt_state"], "starting");
            assert_eq!(rows[3]["error"]["code"], "unreachable");
            assert_eq!(rows[3]["reachable"], false);
            let partial = report.error.ok_or("missing partial")?;
            assert_eq!(partial.code, "partial");
            assert_eq!(
                partial.details["hosts"][stalled_host],
                rows[stalled_index]["error"]
            );
            assert_eq!(partial.details["hosts"]["box-offline"], rows[3]["error"]);
            assert_eq!(
                partial.details["hosts"]
                    .as_object()
                    .ok_or("missing errors")?
                    .len(),
                2
            );
        }
    }
    Ok(())
}
