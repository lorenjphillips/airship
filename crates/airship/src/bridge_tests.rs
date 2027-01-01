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

#[test]
fn sign_out_fanout_keeps_verified_results_and_reports_an_unreachable_host() -> TestResult {
    let mut failed = Envelope::failure(
        "accounts sign-out",
        "box-c",
        error("sign_out_failed", "still signed in"),
    );
    failed.data = json!({"hosts":[{"host":"box-c","runtime":"synthetic","account":"synthetic:work","state":"failed","native_exit":"success"}]});
    let report = aggregate(
        CommandId::AccountsSignOut, "box-a", vec!["box-a".into(), "box-b".into(), "box-c".into()],
        BTreeMap::from([
            ("box-a".into(), Ok(Envelope::success("accounts sign-out", "box-a",
                json!({"hosts":[{"host":"box-a","runtime":"synthetic","account":"synthetic:work","state":"signed_out","native_exit":"success"}]})))),
            ("box-b".into(), Err(error("unreachable", "synthetic host offline"))),
            ("box-c".into(), Ok(failed)),
        ]),
    ).map_err(|failure| failure.message)?;
    assert_eq!(report.exit_code(), 8);
    assert_eq!(report.data["hosts"][0]["state"], "signed_out");
    assert_eq!(report.data["hosts"][1]["host"], "box-b");
    assert_eq!(report.data["hosts"][1]["reachable"], false);
    assert_eq!(report.data["hosts"][1]["error"]["code"], "unreachable");
    assert_eq!(report.data["hosts"][2]["state"], "failed");
    assert_eq!(report.data["hosts"][2]["native_exit"], "success");
    assert_eq!(
        report.error.ok_or("missing partial")?.details["hosts"]["box-b"]["code"],
        "unreachable"
    );
    Ok(())
}
