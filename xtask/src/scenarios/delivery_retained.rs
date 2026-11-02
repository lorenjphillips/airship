use super::*;
use airship_engine::host::tmux::ManagedServer;

pub(super) fn run(
    root: &Path,
    executable: &Path,
    server: &ManagedServer,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    drop(daemon.take());
    let home = root.join("home/.airship");
    let database = home.join("state/control.sqlite3");
    {
        let paths = airship_engine::paths::Paths::resolve(&home, fs::metadata(&home)?.uid())
            .map_err(io::Error::other)?;
        let _owner = paths.acquire_owner().map_err(io::Error::other)?;
        let db = rusqlite::Connection::open(&database).map_err(io::Error::other)?;
        db.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<100000) INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) SELECT 'retained-'||x,'unit.changed','retained',x,'host','{\"unit_id\":\"retained\"}',unixepoch() FROM n",
            [],
        )
        .map_err(io::Error::other)?;
    }
    restart_fixture_service(root, executable, daemon)?;
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("candidate directory"))?
        .join("airship-fake-runtime");
    let mut failures = Vec::new();
    for retained in [false, true] {
        if retained {
            for index in 0..17 {
                server
                    .new_session(
                        &format!("retained-{index}"),
                        &format!("retained-launch-{index}"),
                        &["/bin/sh".into(), "-c".into(), "kill -KILL $$".into()],
                    )
                    .map_err(io::Error::other)?;
            }
            wait(|| {
                Ok((server
                    .read()
                    .panes()
                    .map_err(io::Error::other)?
                    .iter()
                    .filter(|pane| {
                        pane.session.starts_with("retained-")
                            && pane.dead
                            && pane.exit_status.is_none()
                    })
                    .count()
                    == 17)
                    .then_some(()))
            })?;
        }
        let begin = Instant::now();
        for _ in 0..10 {
            server.read().panes().map_err(io::Error::other)?;
        }
        let enumeration_ms = begin.elapsed().as_millis();
        println!("retained={retained} events=100000 pane_snapshots=10 elapsed_ms={enumeration_ms}");
        for runtime in ["claude", "codex"] {
            let name = format!("retained-{runtime}-{retained}");
            let directory = root.join(&name);
            let workspace = root.join(format!("{name}-workspace"));
            fs::create_dir_all(&workspace)?;
            let shim = root.join("bin").join(runtime);
            let original = fs::read(&shim)?;
            fs::write(
                &shim,
                format!(
                    "#!/bin/sh\ncase \"$1\" in auth|debug|status|models|--version|--help) exit 0;; login) [ \"$2\" = status ] && exit 0;; esac\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} --session-on-input \"$@\"\n",
                    quote(&directory),
                    quote(&fake)
                ),
            )?;
            let started = cli(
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
            let unit = started["unit"]["unit_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("unit identity"))?;
            cli(
                executable,
                &["wait", unit, "--until", "ready", "--timeout", "40"],
            )?;
            let text = format!("@reply retained {runtime} {retained}");
            let accepted_at = Instant::now();
            let accepted = cli(executable, &["send", unit, "--text", &text, "--queue"])?;
            let mut unknown = false;
            let row = loop {
                let queue = cli(executable, &["queue", "ls", unit])?;
                let row = queue["messages"]
                    .as_array()
                    .and_then(|rows| rows.iter().find(|row| row["id"] == accepted["message_id"]))
                    .ok_or_else(|| io::Error::other("accepted row missing"))?;
                unknown |= row["status"] == "delivery_unknown";
                if row["status"] == "delivered" {
                    break row.clone();
                }
                require(
                    accepted_at.elapsed() < Duration::from_secs(90),
                    "retained delivery deadline",
                )?;
                thread::sleep(Duration::from_millis(100));
            };
            let elapsed = accepted_at.elapsed();
            let confirmed = idle_trust::delivered(executable, unit, &accepted, &text)?;
            let state: Value =
                serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
            let shown = cli(executable, &["show", unit])?;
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
            require(
                row["native_event_id"] == confirmed["native_event_id"]
                    && receipts == 1
                    && paste_recovery::received(&directory)?.len() == 1
                    && state["enter_count"] == 1
                    && state["paste_count"] == 1
                    && row["session_id"] == state["session_id"]
                    && shown["unit"]["session_id"] == state["session_id"],
                "retained delivery lost native receipt, session or at-most-once input",
            )?;
            println!(
                "retained={retained} {runtime}: accepted_to_delivered_ms={} unknown={unknown} input=1 receipt=1 reply=1",
                elapsed.as_millis()
            );
            if elapsed > Duration::from_secs(5) {
                failures.push(format!(
                    "{runtime} retained={retained} unknown={unknown} elapsed_ms={}",
                    elapsed.as_millis()
                ));
            }
            drop(db);
            restart_fixture_service(root, executable, daemon)?;
            cli(executable, &["tick", "--fast"])?;
            require(
                paste_recovery::received(&directory)?.len() == 1
                    && cli(executable, &["show", unit])?["unit"]["session_id"] == row["session_id"],
                "retained recovery replayed or changed session",
            )?;
            cli(executable, &["close", unit])?;
            fs::write(shim, original)?;
        }
    }
    require(failures.is_empty(), failures.join("; "))
}
