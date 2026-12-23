use super::*;
use serde_json::json;

#[test]
fn fresh_unit_can_retire_only_the_exact_closed_terminal_owner()
-> Result<(), Box<dyn std::error::Error>> {
    let saved: Unit = serde_json::from_value(json!({
        "id":"old-unit","name":"sample","host":"fixture-host",
        "launch_id":"old-launch","session_id":"old-session","pane":"%1",
        "phase":"closed","revision":2,"started":0,"closed":1,"operation_id":"old-operation",
        "spec":{"role":"fixture","runtime":"synthetic","cwd":"/fixture",
            "permissions":"ask","framework":"fixture","tags":{},"capabilities":[],"oneshot":false,
            "launch":{"unit":"sample","cwd":"/fixture","unit_dir":"/fixture/unit",
                "mode":"tui","permission":"ask","allow":[],"extra_dirs":[],"env":{}}}
    }))?;
    let mut current = saved.clone();
    current.id = "new-unit".into();
    current.launch_id = "new-launch".into();
    current.closed = None;
    current.phase = "launch_intent".into();
    current.pane = None;
    let root: LaunchRoot = serde_json::from_value(json!({
        "unit_id":"old-unit","launch_id":"old-launch","pid":42,
        "native_start":"ticks:1","boot_id":"fixture-boot","uid":1000,"gid":1000,
        "oneshot":false,"read_only":false,"created_at":0
    }))?;
    let mut snapshot = Snapshot {
        units: vec![saved],
        launches: vec![Launch {
            id: "old-launch".into(),
            unit_id: "old-unit".into(),
            operation_id: "old-operation".into(),
            previous: None,
            applied_spec: None,
            phase: "released".into(),
            client: None,
            root: Some(root),
        }],
        jobs: vec![],
    };
    let pane = tmux::Pane {
        id: "%1".into(),
        pid: 42,
        command: "fixture".into(),
        dead: true,
        exit_status: Some(0),
        session: "sample".into(),
        window: "sample".into(),
        unit: "sample".into(),
        launch: "old-launch".into(),
        activity_at: None,
        width: 80,
        height: 24,
    };
    assert_eq!(
        closed_pane_owner(&snapshot, &current, std::slice::from_ref(&pane))?
            .map(|(unit, _)| unit.id.as_str()),
        Some("old-unit")
    );
    assert!(closed_pane_owner(&snapshot, &current, &[])?.is_none());
    let mut live = pane.clone();
    live.dead = false;
    assert!(closed_pane_owner(&snapshot, &current, &[live]).is_err());
    let mut foreign = pane.clone();
    foreign.launch = "foreign-launch".into();
    assert!(closed_pane_owner(&snapshot, &current, &[foreign]).is_err());
    assert!(closed_pane_owner(&snapshot, &current, &[pane.clone(), pane.clone()]).is_err());
    snapshot.units[0].closed = None;
    assert!(closed_pane_owner(&snapshot, &current, std::slice::from_ref(&pane)).is_err());
    snapshot.units[0].closed = Some(1);
    snapshot.launches[0].root = None;
    assert!(closed_pane_owner(&snapshot, &current, &[pane]).is_err());
    Ok(())
}

#[test]
fn only_a_refused_terminal_read_is_tried_as_separate_commands()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let root = std::env::temp_dir().join(new_launch_id()?);
    std::fs::create_dir(&root)?;
    let uid = std::fs::metadata(&root)?.uid();
    let paths = Paths::resolve(&root.join("home"), uid)?;
    let writer = Arc::new(storage::Writer::open(
        paths.clone(),
        "fixture".into(),
        Arc::new(storage::SystemClock),
        Default::default(),
    )?);
    let snapshot = Snapshot {
        units: vec![],
        launches: vec![],
        jobs: vec![],
    };
    for (name, first, deadline, succeeds, reads) in [
        ("refused", Some("exit 1"), 10, true, 2),
        ("stuck", Some("exec /bin/sleep 60"), 2, false, 1),
        ("missing", None, 10, true, 0),
    ] {
        let log = root.join(format!("{name}.log"));
        let tmux = root.join(name);
        std::fs::write(&log, "")?;
        if let Some(first) = first {
            std::fs::write(
                &tmux,
                format!(
                    "#!/bin/sh\necho read >> '{log}'\n[ \"$(/usr/bin/wc -l < '{log}')\" -gt 1 ] || {first}\n",
                    log = log.display()
                ),
            )?;
            std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755))?;
        }
        let launcher = Launcher {
            writer: writer.clone(),
            paths: paths.clone(),
            roots: Default::default(),
            server: tmux::Client::new(
                tmux,
                tmux::Socket::Name("fixture".into()),
                Default::default(),
            )?
            .with_deadline(std::time::Duration::from_secs(deadline))
            .managed(tmux::Hosting::Unregistered)
            .with_supervisors(paths.clone()),
        };
        assert_eq!(launcher.terminals(&snapshot).is_ok(), succeeds, "{name}");
        assert_eq!(
            std::fs::read_to_string(&log)?.lines().count(),
            reads,
            "{name}"
        );
    }
    drop(writer);
    std::fs::remove_dir_all(root)?;
    Ok(())
}
