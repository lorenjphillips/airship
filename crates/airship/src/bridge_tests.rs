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
