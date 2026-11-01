use super::*;
use airship_engine::identity::{
    ManagedRoot, ManagedRoots, PeerCredentials, Restrictions, verify_local,
};

pub(super) fn run() -> io::Result<()> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let mut fixture = Fixture::new(&[])?;
    let source = fixture.root().join("forged.swift");
    fs::write(&source, include_str!("../fixtures/identity/forged.swift"))?;
    let probe = fixture.root().join("bin/forged-process");
    let mut compile = Command::new("/usr/bin/swiftc");
    compile
        .arg("-module-cache-path")
        .arg(fixture.root().join("swift-cache"))
        .arg(source)
        .arg("-o")
        .arg(&probe)
        .env("HOME", fixture.root().join("home"))
        .stdin(Stdio::null());
    require(
        OwnedChild::spawn(&mut compile)?
            .wait(Duration::from_secs(180))?
            .success(),
        "compile forged executable fixture",
    )?;
    fixture.allow_fixture_executable(&probe)?;
    let status = fixture.run(
        probe.as_os_str(),
        &[
            executable.into_os_string(),
            fixture.root().as_os_str().to_owned(),
        ],
        Duration::from_secs(30),
    )?;
    for entry in fs::read_dir(fixture.root())? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("stdout-") || name.starts_with("stderr-"))
        {
            print!("{}", fs::read_to_string(entry.path())?);
        }
    }
    require(status.success(), "forged executable evidence was trusted")?;
    fixture.cleanup()?;
    println!(
        "forged absolute executable strings: native metadata retained, external and unrelated managed callers refused, runtime classification refused"
    );
    Ok(())
}

pub(super) fn probe(args: &[String]) -> io::Result<()> {
    let [mode, saved, pid] = args else {
        return Err(io::Error::other("forged fixture arguments"));
    };
    let pid = pid.parse().map_err(io::Error::other)?;
    let inspector = NativeProcessInspector;
    let own = inspector.inspect(std::process::id())?;
    require(own.parent_pid == pid, "forged process is not the parent")?;
    let metadata = inspector.inspect_metadata(pid)?;
    if mode == "record" {
        fs::write(saved, serde_json::to_vec(&metadata.identity)?)?;
        return Ok(());
    }
    let recorded: process::ProcessIdentity = serde_json::from_slice(&fs::read(saved)?)?;
    require(
        metadata.identity == recorded,
        "forgery changed native identity",
    )?;
    require(
        libproc::proc_pid::pidpath(pid as i32).is_err(),
        "forged process has vnode evidence",
    )?;
    let peer = PeerCredentials {
        uid: own.identity.uid,
        gid: own.gid,
        pid: Some(own.identity.pid),
    };
    let root = ManagedRoot {
        process: own.identity.clone(),
        unit_id: "fixture-unit".into(),
        launch_id: "fixture-launch".into(),
        restrictions: Restrictions::default(),
        known_descendants: vec![],
    };
    for roots in [vec![], vec![root]] {
        let caller = verify_local(
            peer,
            &inspector,
            &ManagedRoots {
                origin_host: "fixture-host",
                owner_uid: own.identity.uid,
                roots: &roots,
            },
        )
        .map_err(io::Error::other)?;
        require(
            !caller.verified(),
            "forged parent executable granted caller authority",
        )?;
        require(
            caller.unverified_reason().is_some(),
            "missing executable refusal diagnostic",
        )?;
    }
    require(
        inspector.inspect(pid)?.executable.is_none(),
        "forged string became executable evidence",
    )?;
    require(
        inspector.inspect_boundary(pid)?.executable.is_none(),
        "forged string became boundary evidence",
    )?;
    for adapter in [
        airship_engine::runtimes::ReadAdapter::Claude,
        airship_engine::runtimes::ReadAdapter::Codex,
    ] {
        require(
            !adapter.owns_process(&recorded),
            "forged string classified a runtime",
        )?;
    }
    Ok(())
}
