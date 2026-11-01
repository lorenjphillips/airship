use super::*;
use airship_engine::{
    decisions::DecisionLimits,
    paths::Paths,
    storage::{DbReply, DbRequest, SystemClock, Writer},
    units::{Launcher, Reply, Request, Snapshot, Unit},
};
use std::sync::{Arc, RwLock};

fn request(launcher: &Launcher, request: Request) -> io::Result<Reply> {
    match launcher
        .writer
        .submit_blocking(DbRequest::Units(request))
        .map_err(io::Error::other)?
    {
        DbReply::Units(reply) => Ok(reply),
        _ => Err(io::Error::other("launch fixture reply")),
    }
}
fn snapshot(launcher: &Launcher) -> io::Result<Snapshot> {
    match request(launcher, Request::Read)? {
        Reply::Snapshot(snapshot) => Ok(snapshot),
        _ => Err(io::Error::other("launch fixture snapshot")),
    }
}
fn unit(launcher: &Launcher, name: &str) -> io::Result<Unit> {
    snapshot(launcher)?
        .units
        .into_iter()
        .find(|unit| unit.name == name)
        .ok_or_else(|| io::Error::other("launch fixture unit"))
}
fn connection(launcher: &Launcher) -> io::Result<rusqlite::Connection> {
    rusqlite::Connection::open_with_flags(
        launcher.paths.database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(io::Error::other)
}
fn events(launcher: &Launcher, id: &str) -> io::Result<i64> {
    connection(launcher)?
        .query_row(
            "SELECT count(*) FROM events WHERE entity_id=?1 AND kind='unit.changed'",
            [id],
            |row| row.get(0),
        )
        .map_err(io::Error::other)
}
fn queue(launcher: &Launcher, id: &str) -> io::Result<String> {
    connection(launcher)?
        .query_row(
            "SELECT payload FROM delivery_queues WHERE unit=?1",
            [id],
            |row| row.get(0),
        )
        .map_err(io::Error::other)
}
fn stamp(root: &Path, tmux: &Path, pane: &str, key: &str, value: &str) -> io::Result<()> {
    let mut command = Command::new(tmux);
    command
        .arg("-S")
        .arg(root.join("run/tmux.sock"))
        .args(["set-option", "-p", "-t", pane, key, value])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    require(
        OwnedChild::spawn(&mut command)?
            .wait(Duration::from_secs(5))?
            .success(),
        "recovery fixture stamp",
    )
}

fn open(root: &Path) -> io::Result<Launcher> {
    let home = root.join("home/.airship");
    let paths = Paths::resolve(&home, fs::metadata(&home)?.uid()).map_err(io::Error::other)?;
    let identity: String = rusqlite::Connection::open_with_flags(
        paths.database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(io::Error::other)?
    .query_row("SELECT host_identity FROM meta", [], |row| row.get(0))
    .map_err(io::Error::other)?;
    let wrapper = root.join("bin/tmux");
    let server = Client::new(
        wrapper.clone(),
        Socket::Path(root.join("run/tmux.sock")),
        [
            "HOME",
            "PATH",
            "USER",
            "LOGNAME",
            "LANG",
            "TMPDIR",
            "TMUX_TMPDIR",
            "AIRSHIP_HOME",
            "AIRSHIP_TEST_NO_SERVICES",
        ]
        .iter()
        .filter_map(|key| std::env::var_os(key).map(|value| ((*key).into(), value)))
        .collect(),
    )
    .map_err(io::Error::other)?
    .managed(Hosting::Unregistered);
    Ok(Launcher {
        writer: Arc::new(
            Writer::open(
                paths.clone(),
                identity,
                Arc::new(SystemClock),
                DecisionLimits::default(),
            )
            .map_err(io::Error::other)?,
        ),
        paths,
        server,
        roots: Arc::new(RwLock::new(Vec::new())),
    })
}
fn set_start(paths: &Paths, launch: &str, start: &str) -> io::Result<()> {
    let _owner = paths.acquire_owner().map_err(io::Error::other)?;
    let connection = rusqlite::Connection::open(paths.database()).map_err(io::Error::other)?;
    require(
        connection
            .execute(
                "UPDATE launch_roots SET native_start=?1 WHERE launch_id=?2",
                [start, launch],
            )
            .map_err(io::Error::other)?
            == 1,
        "fixture start identity update",
    )
}
pub(super) fn run(root: &Path, tmux: &Path, name: &str, status: &str) -> io::Result<()> {
    let wrapper = root.join("bin/tmux");
    let saved_wrapper = fs::read(&wrapper)?;
    let mut launcher = open(root)?;
    launcher.reconcile().map_err(io::Error::other)?;
    let original = unit(&launcher, name)?;
    require(
        original.phase == "live" && original.diagnostic.is_none(),
        "fixture was not healthy before unavailable read",
    )?;
    let original_queue = queue(&launcher, &original.id)?;
    let parsed: Value = serde_json::from_str(&original_queue)?;
    require(
        parsed["messages"][0]["status"] == status,
        "recovery fixture queue state",
    )?;
    let before = events(&launcher, &original.id)?;
    let failures = root.join("launch-read-failures");
    fs::write(&failures, [])?;
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nfor arg do\ncase \"$arg\" in show-environment) printf 'failure\\n' >> {}; exit 71;; esac\ndone\nexec {} -N \"$@\"\n",
            quote(&failures),
            quote(tmux)
        ),
    )?;
    let result = launcher.reconcile().map_err(io::Error::other);
    fs::write(&wrapper, &saved_wrapper)?;
    result?;
    let unavailable = unit(&launcher, name)?;
    require(
        unavailable.phase == "live"
            && unavailable
                .diagnostic
                .as_deref()
                .is_some_and(|text| text.contains("evidence unavailable")),
        format!(
            "unavailable read changed lifecycle or hid cause: {} {:?}",
            unavailable.phase, unavailable.diagnostic
        ),
    )?;
    require(
        fs::read_to_string(&failures)?.lines().count() == 1,
        "unavailable batch retried a slow receipt effect",
    )?;
    require(
        events(&launcher, &original.id)? == before + 1,
        "unavailable read emitted duplicate events",
    )?;
    launcher.reconcile().map_err(io::Error::other)?;
    require(
        unit(&launcher, name)?.diagnostic.is_none(),
        "authentic recovery retained diagnostic",
    )?;
    let recovered_events = events(&launcher, &original.id)?;
    require(
        recovered_events == before + 2,
        "recovery did not emit exactly one transition",
    )?;
    for _ in 0..5 {
        launcher.reconcile().map_err(io::Error::other)?;
    }
    require(
        events(&launcher, &original.id)? == recovered_events,
        "healthy recovery churned events",
    )?;
    request(
        &launcher,
        Request::Transition {
            unit: original.id.clone(),
            operation: original.operation_id.clone(),
            phase: "launch_unknown".into(),
            diagnostic: Some("Launch evidence is incomplete; storage IO failure".into()),
        },
    )?;
    let unknown_events = events(&launcher, &original.id)?;
    launcher.reconcile().map_err(io::Error::other)?;
    require(
        events(&launcher, &original.id)? == unknown_events + 1,
        "legacy unknown did not recover once",
    )?;
    let pane = original
        .pane
        .as_deref()
        .ok_or_else(|| io::Error::other("recovery pane"))?;
    for (key, value) in [
        ("@airship_launch", original.launch_id.as_str()),
        ("@airship_unit", original.name.as_str()),
    ] {
        stamp(root, tmux, pane, key, "contradicted")?;
        launcher.reconcile().map_err(io::Error::other)?;
        require(
            unit(&launcher, name)?.phase == "launch_unknown",
            "contradicted stamp recovered",
        )?;
        let panes = launcher.server.read().panes().map_err(io::Error::other)?;
        let current = panes
            .iter()
            .find(|row| row.id == pane)
            .ok_or_else(|| io::Error::other("contradicted pane"))?;
        require(
            if key == "@airship_launch" {
                current.launch == "contradicted"
            } else {
                current.unit == "contradicted"
            },
            "recovery rewrote its own identity evidence",
        )?;
        let count = events(&launcher, &original.id)?;
        for _ in 0..5 {
            launcher.reconcile().map_err(io::Error::other)?;
        }
        require(
            events(&launcher, &original.id)? == count,
            "identical contradiction churned events",
        )?;
        stamp(root, tmux, pane, key, value)?;
        launcher.reconcile().map_err(io::Error::other)?;
        require(
            unit(&launcher, name)?.phase == "live" && events(&launcher, &original.id)? == count + 1,
            "restored stamp failed exact recovery",
        )?;
    }
    let native = snapshot(&launcher)?
        .launches
        .into_iter()
        .find(|launch| launch.id == original.launch_id)
        .and_then(|launch| launch.root)
        .ok_or_else(|| io::Error::other("native root"))?;
    let paths = launcher.paths.clone();
    drop(launcher);
    set_start(&paths, &original.launch_id, "ticks:1")?;
    launcher = open(root)?;
    launcher.reconcile().map_err(io::Error::other)?;
    require(
        unit(&launcher, name)?.phase == "launch_unknown",
        "same PID with wrong native start recovered",
    )?;
    require(
        queue(&launcher, &original.id)? == original_queue,
        "wrong native start changed queue",
    )?;
    drop(launcher);
    set_start(&paths, &original.launch_id, &native.native_start)?;
    launcher = open(root)?;
    launcher.reconcile().map_err(io::Error::other)?;
    require(
        unit(&launcher, name)?.phase == "live",
        "authentic native start did not recover",
    )?;
    let final_unit = unit(&launcher, name)?;
    require(
        final_unit.launch_id == original.launch_id
            && final_unit.session_id == original.session_id
            && final_unit.pane == original.pane,
        "recovery changed conversation ownership",
    )?;
    require(
        queue(&launcher, &original.id)? == original_queue,
        "recovery changed pending or unknown work",
    )?;
    println!(
        "launch recovery {name}: 1 unavailable read, 1 diagnostic transition, 1 recovery, 1 legacy recovery, 2 unchanged stamp refusals, 1 wrong native start refusal, 15 stable probes, queue {status} unchanged"
    );
    Ok(())
}

pub(super) fn service_probe(
    root: &Path,
    executable: &Path,
    tmux: &Path,
    name: &str,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let database = root.join("home/.airship/state/control.sqlite3");
    let state = || -> io::Result<(String, Option<String>, i64)> {
        let connection = rusqlite::Connection::open_with_flags(
            &database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(io::Error::other)?;
        connection.query_row("SELECT phase,diagnostic,(SELECT count(*) FROM events e WHERE e.entity_id=u.id AND kind='unit.changed' AND json_extract(payload,'$.phase')='live') FROM units u WHERE name=?1 AND closed IS NULL", [name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map_err(io::Error::other)
    };
    let before = state()?;
    let wrapper = root.join("bin/tmux");
    let saved = fs::read(&wrapper)?;
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nfor arg do\ncase \"$arg\" in show-environment) exit 71;; esac\ndone\nexec {} -N \"$@\"\n",
            quote(tmux)
        ),
    )?;
    let result = (|| {
        restart_fixture_service(root, executable, daemon)?;
        wait(|| {
            let (phase, diagnostic, _) = state()?;
            Ok((phase == "live"
                && diagnostic
                    .as_deref()
                    .is_some_and(|text| text.contains("evidence unavailable")))
            .then_some(()))
        })?;
        require(
            state()?.2 == before.2 + 1,
            "service unavailable read did not emit one diagnostic transition",
        )
    })();
    fs::write(wrapper, saved)?;
    result?;
    let started = Instant::now();
    loop {
        let (phase, diagnostic, count) = state()?;
        if phase == "live" && diagnostic.is_none() {
            require(
                count == before.2 + 2,
                "periodic service recovery did not emit exactly one live transition",
            )?;
            break;
        }
        require(
            started.elapsed() < Duration::from_secs(5),
            "healthy periodic service audit retained an input-fencing diagnostic",
        )?;
        thread::sleep(Duration::from_millis(50));
    }
    println!(
        "periodic service recovery {name}: diagnostic cleared in {} ms, 1 recovery event",
        started.elapsed().as_millis()
    );
    Ok(())
}

fn set_session_state(paths: &Paths, id: &str, payload: Option<&str>) -> io::Result<()> {
    let _owner = paths.acquire_owner().map_err(io::Error::other)?;
    let connection = rusqlite::Connection::open(paths.database()).map_err(io::Error::other)?;
    if let Some(payload) = payload {
        connection.execute("INSERT INTO unit_session_state VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload", [id, payload]).map_err(io::Error::other)?;
    } else {
        connection
            .execute("DELETE FROM unit_session_state WHERE unit=?1", [id])
            .map_err(io::Error::other)?;
    }
    Ok(())
}
pub(super) fn adopted_probe(root: &Path, name: &str) -> io::Result<()> {
    use rusqlite::OptionalExtension;
    let launcher = open(root)?;
    let original = unit(&launcher, name)?;
    let original_queue = queue(&launcher, &original.id)?;
    let native = snapshot(&launcher)?
        .launches
        .into_iter()
        .find(|launch| launch.id == original.launch_id)
        .and_then(|launch| launch.root)
        .ok_or_else(|| io::Error::other("adopted native root"))?;
    let saved: Option<String> = connection(&launcher)?
        .query_row(
            "SELECT payload FROM unit_session_state WHERE unit=?1",
            [&original.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(io::Error::other)?;
    let mut state: airship_engine::units::session_ops::State = saved
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    let process = native.managed().map_err(io::Error::other)?.process;
    state.adoption = Some(airship_engine::host::tmux::Adoption {
        socket: Socket::Path(root.join("run/tmux.sock")),
        pane: original
            .pane
            .clone()
            .ok_or_else(|| io::Error::other("adopted pane"))?,
        pane_root: process.clone(),
        runtime: process,
    });
    state.origin = Some("adopted".into());
    let paths = launcher.paths.clone();
    drop(launcher);
    set_session_state(&paths, &original.id, Some(&serde_json::to_string(&state)?))?;
    let launcher = open(root)?;
    for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::WouldBlock] {
        let before = events(&launcher, &original.id)?;
        for _ in 0..3 {
            launcher
                .reconcile_with_process_check(|server, pane, identity| {
                    if Some(&pane.id) == original.pane.as_ref() {
                        Err(airship_engine::host::tmux::Error::Io(io::Error::new(
                            kind,
                            "fixture process inspection unavailable",
                        )))
                    } else {
                        server.verify_process(pane, identity)
                    }
                })
                .map_err(io::Error::other)?;
            let current = unit(&launcher, name)?;
            require(
                current.phase == "live"
                    && current.closed.is_none()
                    && current
                        .diagnostic
                        .as_deref()
                        .is_some_and(|text| text.contains("inspection unavailable")),
                "unavailable adopted process inspection closed or unfenced the conversation",
            )?;
            require(
                events(&launcher, &original.id)? == before + 1,
                "repeated adopted failure churned events",
            )?;
            require(
                queue(&launcher, &original.id)? == original_queue,
                "adopted inspection failure changed queued work",
            )?;
        }
        launcher.reconcile().map_err(io::Error::other)?;
        let current = unit(&launcher, name)?;
        require(
            current.phase == "live"
                && current.diagnostic.is_none()
                && current.session_id == original.session_id
                && current.launch_id == original.launch_id
                && current.pane == original.pane,
            "authentic adopted process did not recover original conversation",
        )?;
        require(
            events(&launcher, &original.id)? == before + 2
                && queue(&launcher, &original.id)? == original_queue,
            "adopted recovery changed queued work or duplicated transition",
        )?;
    }
    drop(launcher);
    set_session_state(&paths, &original.id, saved.as_deref())?;
    println!(
        "adopted recovery {name}: 2 injected inspection failures, 4 repeated failures without events, 2 authentic recoveries, original conversation and queue preserved"
    );
    Ok(())
}
