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
