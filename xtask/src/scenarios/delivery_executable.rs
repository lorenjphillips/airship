use super::*;
use airship_engine::host::process::{NativeProcessInspector, ProcessInspector};

pub(super) fn run(
    root: &Path,
    executable: &Path,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let selection = std::env::var("AIRSHIP_DELIVERY_CASE").unwrap_or_default();
    for runtime in ["claude", "codex"] {
        if selection != "executable-replaced" && !selection.ends_with(runtime) {
            continue;
        }
        let name = format!("replaced-{runtime}");
        let directory = root.join(&name);
        let workspace = root.join(format!("{name}-workspace"));
        fs::create_dir_all(&workspace)?;
        let copied = root.join(format!("bin/runtime-{runtime}"));
        let shim = root.join("bin").join(runtime);
        let original = fs::read(&shim)?;
        fs::write(
            &shim,
            format!(
                "#!/bin/sh\ncase \"$1\" in auth|debug|status|models|--version|--help) exit 0;; login) [ \"$2\" = status ] && exit 0;; esac\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} --session-on-input --hooks-disabled \"$@\"\n",
                quote(&directory),
                quote(&copied)
            ),
        )?;
        cli(
            executable,
            &[
                "start",
                &name,
                "--runtime",
                runtime,
                "--idle",
                "--cwd",
                workspace
                    .to_str()
                    .ok_or_else(|| io::Error::other("workspace"))?,
            ],
        )?;
        cli(
            executable,
            &["wait", &name, "--until", "ready", "--timeout", "20"],
        )?;
        let before = cli(executable, &["show", &name])?;
        let unit = before["unit"]["unit_id"]
            .as_str()
            .ok_or_else(|| io::Error::other("unit"))?;
        let launch = before["unit"]["launch_id"]
            .as_str()
            .ok_or_else(|| io::Error::other("launch"))?;
        let home = root.join("home/.airship");
        let database = home.join("state/control.sqlite3");
        let pid: u32 = rusqlite::Connection::open_with_flags(
            &database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(io::Error::other)?
        .query_row(
            "SELECT pid FROM launch_roots WHERE launch_id=?1",
            [launch],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
        let process = NativeProcessInspector.inspect(pid)?;
        require(
            process.executable == copied,
            "runtime did not execute the owned copy",
        )?;
        drop(daemon.take());
        fs::remove_file(&copied)?;
        #[cfg(target_os = "macos")]
        require(
            libproc::proc_pid::pidpath(pid as i32).is_err(),
            "runtime fixture still has a vnode executable path",
        )?;
        require(
            NativeProcessInspector.inspect_metadata(pid)?.identity == process.identity,
            "replacement changed the live process",
        )?;
        let fake = executable
            .parent()
            .ok_or_else(|| io::Error::other("candidate directory"))?
            .join("airship-fake-runtime");
        fs::copy(fake, root.join(format!("bin/next-runtime-{runtime}")))?;
        {
            let paths = airship_engine::paths::Paths::resolve(&home, fs::metadata(&home)?.uid())
                .map_err(io::Error::other)?;
            let _owner = paths.acquire_owner().map_err(io::Error::other)?;
            let db = rusqlite::Connection::open(&database).map_err(io::Error::other)?;
            db.execute("UPDATE units SET phase='launch_unknown',diagnostic='Terminal launch evidence unavailable' WHERE id=?1", [unit]).map_err(io::Error::other)?;
        }
        restart_fixture_service(root, executable, daemon)?;
        wait(|| {
            let db = rusqlite::Connection::open_with_flags(
                &database,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(io::Error::other)?;
            let phase: String = db
                .query_row("SELECT phase FROM units WHERE id=?1", [unit], |row| {
                    row.get(0)
                })
                .map_err(io::Error::other)?;
            Ok((phase == "live").then_some(()))
        })?;
        let text = format!("@reply replaced {runtime} executable reply");
        let accepted = cli(executable, &["send", unit, "--text", &text, "--queue"])?;
        let row = idle_trust::delivered(executable, unit, &accepted, &text)?;
        require(
            NativeProcessInspector.inspect(pid)?.identity == process.identity,
            "recorded launch recovery changed process identity",
        )?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        let after = cli(executable, &["show", unit])?;
        require(
            after["unit"]["launch_id"] == before["unit"]["launch_id"]
                && after["unit"]["pane"] == before["unit"]["pane"]
                && after["unit"]["session_id"] == state["session_id"]
                && row["session_id"] == state["session_id"]
                && (before["unit"]["session_id"].is_null()
                    || before["unit"]["session_id"] == state["session_id"])
                && paste_recovery::received(&directory)?.len() == 1,
            "replaced runtime lost identity or duplicated delivery",
        )?;
        let db = rusqlite::Connection::open_with_flags(
            &database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(io::Error::other)?;
        let receipts: i64 = db
            .query_row(
                "SELECT count(*) FROM delivery_native_receipts WHERE unit=?1",
                [unit],
                |row| row.get(0),
            )
            .map_err(io::Error::other)?;
        require(receipts == 1, "replacement native receipt count")?;
        drop(db);
        restart_fixture_service(root, executable, daemon)?;
        cli(executable, &["tick", "--fast"])?;
        require(
            paste_recovery::received(&directory)?.len() == 1
                && NativeProcessInspector.inspect(pid)?.identity == process.identity,
            "replacement recovery replayed or replaced the live process",
        )?;
        cli(executable, &["close", unit])?;
        require(
            NativeProcessInspector.inspect(pid).is_err(),
            "exited runtime remained live",
        )?;
        fs::write(shim, original)?;
        println!(
            "executable replacement {runtime}: same pid/start/uid/boot and launch/pane, recorded unknown launch recovered, 1input/receipt/public reply, authentic session persisted through restart, 0replays, exited process refused"
        );
    }
    Ok(())
}
