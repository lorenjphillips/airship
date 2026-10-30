use super::*;

#[test]
fn socket_and_environment_are_explicit() -> Result<()> {
    assert_eq!(
        Socket::Name("airship".into()).args()?,
        [OsString::from("-L"), OsString::from("airship")]
    );
    assert_eq!(
        Socket::Path(PathBuf::from("/fixture/tmux.sock")).args()?,
        [OsString::from("-S"), OsString::from("/fixture/tmux.sock")]
    );
    for socket in [
        Socket::Name(String::new()),
        Socket::Name("../default".into()),
        Socket::Path(PathBuf::from("relative.sock")),
    ] {
        assert!(Client::new(PathBuf::from("/fixture/tmux"), socket, BTreeMap::new()).is_err());
    }
    for key in ["TMUX", "TMUX_PANE", "LD_PRELOAD", "DYLD_INSERT_LIBRARIES"] {
        assert!(
            Client::new(
                PathBuf::from("/fixture/tmux"),
                Socket::Name("airship".into()),
                BTreeMap::from([(key.into(), "untrusted".into())])
            )
            .is_err()
        );
    }
    assert!(
        Client::new(
            PathBuf::from("tmux"),
            Socket::Name("airship".into()),
            BTreeMap::new()
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn async_entry_uses_blocking_worker() -> Result<()> {
    let server = Client::new(
        PathBuf::from("/fixture/tmux"),
        Socket::Name("airship".into()),
        BTreeMap::new(),
    )?
    .managed(Hosting::Unregistered);
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let caller = std::thread::current().id();
    let worker = runtime.block_on(server.on_blocking_pool(|_| Ok(std::thread::current().id())))?;
    assert_ne!(caller, worker);
    let foreign = server.read();
    let worker = runtime.block_on(foreign.on_blocking_pool(|_| Ok(std::thread::current().id())))?;
    assert_ne!(caller, worker);
    Ok(())
}

#[test]
fn adopted_runtime_is_fenced_by_both_pane_and_runtime_identity() -> Result<()> {
    let root = ProcessIdentity {
        boot_id: "fixture-boot".into(),
        pid: 20,
        start: super::super::process::NativeStartIdentity::LinuxTicks(1),
        uid: 1000,
    };
    let runtime = ProcessIdentity {
        pid: 21,
        ..root.clone()
    };
    let adoption = Adoption {
        socket: Socket::Name("fixture".into()),
        pane: "%1".into(),
        pane_root: root.clone(),
        runtime: runtime.clone(),
    };
    let pane = Pane {
        id: "%1".into(),
        pid: 20,
        command: "fixture".into(),
        dead: false,
        exit_status: None,
        session: "foreign".into(),
        window: "fixture".into(),
        unit: "fixture-unit".into(),
        launch: "fixture-launch".into(),
        activity_at: None,
    };
    adoption.verify_tree(&pane, &[root.clone(), runtime.clone()])?;
    assert!(adoption.verify_tree(&pane, &[root.clone()]).is_err());
    let reused = ProcessIdentity {
        start: super::super::process::NativeStartIdentity::LinuxTicks(2),
        ..runtime
    };
    assert!(
        adoption
            .verify_tree(&pane, &[root.clone(), reused])
            .is_err()
    );
    assert!(
        adoption
            .verify_tree(&Pane { pid: 22, ..pane }, &[root])
            .is_err()
    );
    Ok(())
}
