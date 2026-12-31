use super::{terminal::ScreenEvidence, *};
use airship_engine::host::{
    process::{NativeStartIdentity, ProcessIdentity},
    tmux::Pane,
};

#[tokio::test(start_paused = true)]
async fn runner_steps_need_no_screen_but_interactive_lanes_still_capture()
-> units::start_tests::TestResult {
    use airship_engine::host::tmux::{Client, Hosting, Socket};
    use std::os::unix::fs::PermissionsExt;
    use units::{
        completion_tests::launch_with,
        start_tests::{Fixture, failure, service},
    };

    let fixture = Fixture::new()?;
    let mut service = service(&fixture.0).await?;
    let tmux = fixture.0.join("tmux");
    let calls = fixture.0.join("tmux.calls");
    let context = service.units.as_mut().ok_or("context")?;
    context.launcher.server = Client::new(
        tmux.clone(),
        Socket::Path(fixture.0.join("private.sock")),
        Default::default(),
    )?
    .managed(Hosting::Unregistered);
    context
        .read_adapters
        .insert("stub".into(), airship_engine::runtimes::ReadAdapter::Claude);
    let runner = launch_with(&service, "build", Some("owner"), 41, |spec| {
        spec["launch"]["env"]["HOME"] = json!(fixture.0);
    })
    .await?;
    std::fs::write(
        &tmux,
        r#"#!/bin/sh
echo "$*" >> "$0.calls"
read -r pane < "$0.pane"
echo "$pane"
case "$*" in *capture-pane*) echo airship-screen; echo '❯ draft';; esac
"#,
    )?;
    let pane = fixture.0.join("tmux.pane");
    std::fs::write(
        &pane,
        format!(
            "%41|41|fixture|1|17|build|main|build|{}|1|80|24\n",
            runner.launch_id
        ),
    )?;
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o700))?;
    let snapshot = units::snapshot(&service).await.map_err(failure)?;
    let live = snapshot.units.first().ok_or("unit")?;
    let mut old = projection(&service, live).await.map_err(failure)?;
    old.data =
        json!({"limit":{"at":1},"observation":{"activity":"working","turn_active":true,"since":1}});
    commit_projection(&service, old, false)
        .await
        .map_err(failure)?;
    poll(&service).await.map_err(failure)?;
    assert!(!calls.exists());
    let shown = observed_unit(&service, live).await.map_err(failure)?;
    assert_eq!(shown["activity"], "working");
    assert_eq!(shown["turn_active"], false);
    assert!(shown["turn_id"].is_null());
    assert_eq!(shown["since"], live.started);
    assert!(shown["blocked"].is_null());

    airship_engine::units::request(
        &service.writer,
        airship_engine::units::Request::Transition {
            unit: runner.id,
            operation: runner.operation_id,
            phase: "stopped".into(),
            diagnostic: None,
        },
    )
    .await?;
    tokio::time::advance(Duration::from_secs(2)).await;
    poll(&service).await.map_err(failure)?;
    let snapshot = units::snapshot(&service).await.map_err(failure)?;
    let stopped = snapshot.units.first().ok_or("unit")?;
    let shown = observed_unit(&service, stopped).await.map_err(failure)?;
    assert_eq!(shown["activity"], "stopped");
    assert_eq!(shown["exit"], 17);
    assert!(shown["finished"].is_number());
    tokio::time::advance(Duration::from_secs(6)).await;
    poll(&service).await.map_err(failure)?;
    let log = std::fs::read_to_string(&calls)?;
    assert_eq!(log.lines().count(), 1);
    assert!(!log.contains("capture-pane"));

    let chat = launch_with(&service, "chat", Some("owner"), 42, |spec| {
        spec["runner"] = Value::Null;
        spec["launch"]["env"]["HOME"] = json!(fixture.0);
    })
    .await?;
    std::fs::write(
        &pane,
        format!(
            "%42|42|fixture|1|0|chat|main|chat|{}|1|80|24\n",
            chat.launch_id
        ),
    )?;
    poll(&service).await.map_err(failure)?;
    let snapshot = units::snapshot(&service).await.map_err(failure)?;
    let interactive = snapshot
        .units
        .iter()
        .find(|unit| unit.id == chat.id)
        .ok_or("chat")?;
    let shown = observed_unit(&service, interactive)
        .await
        .map_err(failure)?;
    assert_eq!(shown["exit"], 0);
    assert!(std::fs::read_to_string(&calls)?.contains("capture-pane"));
    Ok(())
}

#[test]
fn native_binding_proof_requires_the_completed_revision_and_socket() {
    use airship_engine::host::tmux::Socket;
    let socket = Socket::Name("fixture".into());
    let mut panes = PaneEvidence {
        checked: std::time::Instant::now(),
        socket: socket.clone(),
        rows: Arc::new(vec![]),
        default_revision: Some(7),
    };
    assert!(panes.default_binding(&socket, Some(7)));
    assert!(!panes.default_binding(&socket, Some(8)));
    assert!(!panes.default_binding(&socket, None));
    assert!(!panes.default_binding(&Socket::Name("replacement".into()), Some(7)));
    panes.default_revision = None;
    assert!(!panes.default_binding(&socket, Some(7)));
}

#[test]
fn screen_reuse_requires_quiet_native_identity_and_geometry() {
    let pane = Pane {
        id: "%1".into(),
        pid: 42,
        command: "fixture".into(),
        dead: false,
        exit_status: None,
        session: "fixture".into(),
        window: "fixture".into(),
        unit: "fixture".into(),
        launch: "launch".into(),
        activity_at: Some(1000),
        width: 80,
        height: 24,
    };
    let process = ProcessIdentity {
        boot_id: "fixture-boot".into(),
        pid: 42,
        uid: 1000,
        start: NativeStartIdentity::LinuxTicks(1),
    };
    let mut evidence = ScreenEvidence {
        pane: pane.clone(),
        process: process.clone(),
        frame: "fixture".into(),
        captured: 1000,
    };
    assert!(!evidence.unchanged(&pane, &process, 1001));
    evidence.captured = 1001;
    assert!(evidence.unchanged(&pane, &process, 1031));
    assert!(!evidence.unchanged(&pane, &process, 999));
    let mut changed = pane.clone();
    changed.activity_at = Some(1001);
    assert!(!evidence.unchanged(&changed, &process, 1002));
    changed = pane.clone();
    changed.width = 120;
    assert!(!evidence.unchanged(&changed, &process, 1002));
    changed = pane.clone();
    changed.dead = true;
    assert!(!evidence.unchanged(&changed, &process, 1002));
    changed = pane.clone();
    changed.launch = "replacement".into();
    assert!(!evidence.unchanged(&changed, &process, 1002));
    let mut reused = process.clone();
    reused.start = NativeStartIdentity::LinuxTicks(2);
    assert!(!evidence.unchanged(&pane, &reused, 1002));
}
