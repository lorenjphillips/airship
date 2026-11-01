use super::*;
use airship_engine::identity::{
    Coverage, ManagedRoot, ManagedRoots, PeerCredentials, Principal, Restrictions,
    inspect_ancestry, verify_local,
};
use std::os::unix::fs::PermissionsExt;

pub(super) fn run() -> io::Result<()> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let mut fixture = Fixture::new(&[])?;
    let copied = fixture.root().join("bin/replaced-process");
    fs::copy(&executable, &copied)?;
    fs::set_permissions(&copied, fs::Permissions::from_mode(0o700))?;
    fixture.allow_fixture_executable(&copied)?;
    let status = fixture.run(
        copied.as_os_str(),
        &[
            "identity-probe".into(),
            "--replaced".into(),
            executable.into_os_string(),
            fixture.root().as_os_str().to_owned(),
        ],
        Duration::from_secs(30),
    )?;
    if !status.success() {
        for entry in fs::read_dir(fixture.root())? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with("stderr-") {
                eprint!("{}", fs::read_to_string(entry.path())?);
            }
        }
        return Err(io::Error::other("replaced executable inspection failed"));
    }
    let saved: process::ProcessIdentity =
        serde_json::from_slice(&fs::read(fixture.root().join("process.json"))?)?;
    require(
        NativeProcessInspector.inspect(saved.pid).is_err(),
        "exited process remained verifiable",
    )?;
    fixture.cleanup()?;
    println!(
        "replaced executable: same pid/start/uid/boot verified, complete managed ancestry, wrong-start and exited identities refused"
    );
    Ok(())
}

pub(super) fn probe(args: &[String]) -> io::Result<()> {
    let [executable, root] = args else {
        return Err(io::Error::other("replaced process fixture arguments"));
    };
    let root = Path::new(root).canonicalize()?;
    let copied = std::env::current_exe()?.canonicalize()?;
    require(
        copied == root.join("bin/replaced-process")
            && root
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-")),
        "replaced process outside fixture",
    )?;
    let inspector = NativeProcessInspector;
    let before = inspector.inspect(std::process::id())?;
    require(
        before.executable.as_ref() == Some(&copied),
        "initial process path mismatch",
    )?;
    let saved = root.join("process.json");
    fs::write(&saved, serde_json::to_vec(&before.identity)?)?;
    fs::remove_file(&copied)?;
    #[cfg(target_os = "macos")]
    require(
        libproc::proc_pid::pidpath(before.identity.pid as i32).is_err(),
        "unlinked fixture did not lose vnode path resolution",
    )?;
    #[cfg(target_os = "linux")]
    require(
        fs::read_link(format!("/proc/{}/exe", before.identity.pid))?
            .to_string_lossy()
            .ends_with(" (deleted)"),
        "unlinked fixture did not expose the deleted executable",
    )?;
    require(
        inspector.inspect_metadata(before.identity.pid)?.identity == before.identity,
        "unlink changed live native process identity",
    )?;
    let after = inspector.inspect(before.identity.pid)?;
    require(
        after.identity == before.identity,
        "unlink lost verified process identity",
    )?;
    #[cfg(target_os = "macos")]
    require(
        after.executable.is_none(),
        "unlink invented executable evidence",
    )?;
    let mut command = Command::new(executable);
    command
        .args(["identity-probe", "--replaced-child"])
        .arg(saved)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    require(
        OwnedChild::spawn(&mut command)?
            .wait(Duration::from_secs(15))?
            .success(),
        "replaced process descendant verification failed",
    )?;
    fs::copy(executable, &copied)?;
    require(
        inspector.inspect(before.identity.pid)?.identity == before.identity,
        "replacement changed verified process identity",
    )
}

pub(super) fn child(args: &[String]) -> io::Result<()> {
    let [saved] = args else {
        return Err(io::Error::other("replaced descendant fixture arguments"));
    };
    let process: process::ProcessIdentity = serde_json::from_slice(&fs::read(saved)?)?;
    let inspector = NativeProcessInspector;
    let own = inspector.inspect(std::process::id())?;
    require(
        own.parent_pid == process.pid,
        "replaced root is not the actual parent",
    )?;
    let peer = PeerCredentials {
        uid: own.identity.uid,
        gid: own.gid,
        pid: Some(own.identity.pid),
    };
    let evidence = inspect_ancestry(peer, &inspector);
    #[cfg(target_os = "macos")]
    require(
        evidence.coverage == Coverage::Incomplete,
        "unowned replaced ancestor granted complete coverage",
    )?;
    #[cfg(target_os = "linux")]
    require(
        evidence.coverage == Coverage::Complete,
        "kernel deleted executable lost ancestry",
    )?;
    let mut root = ManagedRoot {
        process,
        unit_id: "fixture-unit".into(),
        launch_id: "fixture-launch".into(),
        restrictions: Restrictions::default(),
        known_descendants: vec![],
    };
    let verify = |root: &ManagedRoot| {
        verify_local(
            peer,
            &inspector,
            &ManagedRoots {
                origin_host: "fixture-host",
                owner_uid: own.identity.uid,
                roots: std::slice::from_ref(root),
            },
        )
        .map_err(io::Error::other)
    };
    require(
        matches!(verify(&root)?.principal(), Principal::Unit { unit_id, launch_id, .. }
        if unit_id == "fixture-unit" && launch_id == "fixture-launch"),
        "replaced root lost managed callback authority",
    )?;
    require(
        verify(&root)?
            .evidence()
            .map_err(io::Error::other)?
            .coverage
            == Coverage::Complete,
        "recorded root lost complete native ownership",
    )?;
    match &mut root.process.start {
        NativeStartIdentity::LinuxTicks(ticks) => *ticks += 1,
        NativeStartIdentity::MacOs { seconds, .. } => *seconds += 1,
    }
    require(
        matches!(verify(&root)?.principal(), Principal::Unverified { .. }),
        "wrong native start retained authority",
    )
}
