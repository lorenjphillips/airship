use super::*;
#[test]
fn shared_stack_severity_and_permanent_blocker_failures_follow_the_catalogue()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(stack_check(&[], false)["level"], "pass");
    assert_eq!(stack_check(&["synthetic".into()], false)["level"], "fail");
    assert_eq!(stack_check(&["synthetic".into()], true)["level"], "wait");
    let checks = blockers_checks(
        Path::new("/synthetic"),
        &json!([{"argv":"synthetic-command","status":"fail"}]),
        &[json!({"argv":["synthetic-command"]})],
        false,
        true,
    )?;
    assert_eq!(checks[0]["level"], "fail");
    Ok(())
}
#[test]
fn destination_bind_probe_detects_an_owned_disposable_listener() -> std::io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    assert!(!port_free(port));
    drop(listener);
    assert!(port_free(port));
    Ok(())
}
