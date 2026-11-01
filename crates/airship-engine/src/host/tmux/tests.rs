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
        width: 0,
        height: 0,
    };
    adoption.verify_tree(&pane, &[root.clone(), runtime.clone()])?;
    for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::WouldBlock] {
        assert!(
            matches!(adoption.verify_observed_tree(&pane, Err(io::Error::new(kind, "fixture inspection unavailable"))), Err(Error::Io(error)) if error.kind() == kind)
        );
        adoption.verify_observed_tree(&pane, Ok(vec![root.clone(), runtime.clone()]))?;
    }
    assert!(
        adoption
            .verify_tree(&pane, std::slice::from_ref(&root))
            .is_err()
    );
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

#[test]
fn extra_path_reloads_for_managed_commands_and_worker_publication() -> Result<()> {
    struct Home(PathBuf);
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let home = Home(std::env::temp_dir().join(format!(
        "airship-path-{}",
        crate::operations::random_hex(12).map_err(io::Error::other)?
    )));
    std::fs::create_dir(&home.0)?;
    let config = home.0.join("config.json");
    let interpreter_dir = home.0.join("interpreter bin");
    std::fs::create_dir(&interpreter_dir)?;
    let interpreter = interpreter_dir.join("synthetic-interpreter");
    std::fs::write(&interpreter, b"")?;
    std::fs::set_permissions(
        &interpreter,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )?;
    let interpreter_dir = interpreter_dir.to_string_lossy();
    let client = Client::new(
        PathBuf::from("/fixture/tmux"),
        Socket::Path(home.0.join("tmux.sock")),
        BTreeMap::from([
            ("AIRSHIP_HOME".into(), home.0.as_os_str().into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
        ]),
    )?;
    for dirs in [
        vec![interpreter_dir.as_ref(), "/fixture/tools with spaces"],
        vec!["/fixture/replacement"],
        vec![],
    ] {
        let raw = serde_json::json!({"self":"box-a","hosts":{"box-a":{"extra_path":dirs},"box-b":{"extra_path":["/fixture/other"]}}});
        std::fs::write(&config, serde_json::to_vec(&raw).map_err(io::Error::other)?)?;
        let expected = dirs
            .iter()
            .copied()
            .chain(["/usr/bin", "/bin"])
            .collect::<Vec<_>>()
            .join(":");
        let command = client.command()?;
        let path = command
            .get_envs()
            .find(|(key, _)| *key == "PATH")
            .and_then(|(_, value)| value);
        assert_eq!(path, Some(std::ffi::OsStr::new(&expected)));
        let resolved = crate::units::plain::resolve_command(
            &["synthetic-interpreter".into()],
            &home.0,
            std::ffi::OsStr::new(&expected),
        );
        assert_eq!(resolved.is_ok(), dirs.contains(&interpreter_dir.as_ref()));
        if let Ok(argv) = resolved {
            assert_eq!(Path::new(&argv[0]), interpreter);
        }
        let document = crate::config::document::Document::load(&home.0)
            .map_err(|failure| io::Error::other(failure.message))?;
        let worker = document
            .host_document("box-a", 1, "fixture", &home.0)
            .map_err(|failure| io::Error::other(failure.message))?;
        std::fs::write(
            home.0.join("host.json"),
            serde_json::to_vec(&worker).map_err(io::Error::other)?,
        )?;
        std::fs::remove_file(&config)?;
        assert_eq!(client.configured_path()?, Some(expected.into()));
    }
    Ok(())
}
