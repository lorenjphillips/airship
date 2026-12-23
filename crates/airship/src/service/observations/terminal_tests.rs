use super::{terminal::ScreenEvidence, *};
use airship_engine::host::{
    process::{NativeStartIdentity, ProcessIdentity},
    tmux::Pane,
};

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
