use super::*;

pub(super) fn run(
    root: &Path,
    executable: &Path,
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
        db.execute_batch("CREATE TABLE grace_status(unit TEXT,status TEXT); CREATE TRIGGER grace_update AFTER UPDATE ON delivery_queues BEGIN INSERT INTO grace_status SELECT NEW.unit,json_extract(value,'$.status') FROM json_each(NEW.payload,'$.messages'); END;").map_err(io::Error::other)?;
    }
    restart_fixture_service(root, executable, daemon)?;
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    let mut failures = Vec::new();
    for runtime in ["claude", "codex"] {
        for mode in ["delayed", "absent", "restart"] {
            let name = format!("grace-{runtime}-{mode}");
            let directory = root.join(&name);
            let workspace = root.join(format!("{name}-workspace"));
            fs::create_dir_all(&workspace)?;
            let shim = root.join("bin").join(runtime);
            let original = fs::read(&shim)?;
            let session = if mode == "restart" {
                ""
            } else {
                "--session-on-input"
            };
            fs::write(
                &shim,
                format!(
                    "#!/bin/sh\ncase \"$1\" in auth|debug|status|models|--version|--help) exit 0;; login) [ \"$2\" = status ] && exit 0;; esac\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} {session} --hooks-disabled --hold-receipt \"$@\"\n",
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
            let text = format!("@reply grace {runtime} {mode}");
            let accepted = cli(executable, &["send", unit, "--text", &text, "--queue"])?;
            let mut unknown = false;
            wait(|| {
                let row = row(executable, unit, &accepted)?;
                unknown |= row["status"] == "delivery_unknown";
                let state: Value = match fs::read(directory.join("stub-state.json")) {
                    Ok(bytes) => serde_json::from_slice(&bytes)?,
                    Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(failure) => return Err(failure),
                };
                Ok((state["received"] == 1 && state["status"] == "busy").then_some(()))
            })?;
            let submitted = Instant::now();
            while submitted.elapsed() < Duration::from_secs(3) {
                let row = row(executable, unit, &accepted)?;
                unknown |= row["status"] == "delivery_unknown";
                require(
                    row["status"] != "delivered",
                    "receipt grace invented delivery",
                )?;
                thread::sleep(Duration::from_millis(50));
            }
            if unknown {
                failures.push(format!(
                    "{runtime} {mode}: public unknown before receipt deadline"
                ));
            }
            if mode == "restart" {
                restart_fixture_service(root, executable, daemon)?;
                require(
                    row(executable, unit, &accepted)?["status"] == "delivery_unknown",
                    "restart restored active receipt grace",
                )?;
            }
            if mode == "absent" {
                wait(|| {
                    Ok(
                        (row(executable, unit, &accepted)?["status"] == "delivery_unknown")
                            .then_some(()),
                    )
                })?;
                let elapsed = submitted.elapsed();
                if !(Duration::from_millis(4500)..Duration::from_secs(9)).contains(&elapsed) {
                    failures.push(format!(
                        "{runtime}: unknown after {}ms instead of bounded grace",
                        elapsed.as_millis()
                    ));
                }
                restart_fixture_service(root, executable, daemon)?;
                cli(executable, &["tick", "--fast"])?;
                let row = row(executable, unit, &accepted)?;
                require(
                    row["status"] == "delivery_unknown" && row["native_event_id"].is_null(),
                    "missing record was confirmed or made replayable",
                )?;
                println!(
                    "receipt grace {runtime} absent: unknown_ms={} input=1 receipt=0 replay=0",
                    elapsed.as_millis()
                );
            } else {
                fs::write(directory.join("release-receipt"), [])?;
                wait(|| {
                    let row = row(executable, unit, &accepted)?;
                    unknown |= row["status"] == "delivery_unknown";
                    Ok((row["status"] == "delivered").then_some(()))
                })?;
                let confirmed = idle_trust::delivered(executable, unit, &accepted, &text)?;
                let state: Value =
                    serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
                require(
                    confirmed["session_id"] == state["session_id"],
                    "receipt grace changed authentic session",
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
                let published: i64 = db.query_row("SELECT count(*) FROM grace_status WHERE unit=?1 AND status='delivery_unknown'", [unit], |row| row.get(0)).map_err(io::Error::other)?;
                require(
                    receipts == 1,
                    "receipt grace did not retain exactly one native receipt",
                )?;
                if mode == "delayed" && (unknown || published != 0) {
                    failures.push(format!(
                        "{runtime}: delayed receipt published unknown {published} times"
                    ));
                }
                drop(db);
                restart_fixture_service(root, executable, daemon)?;
                cli(executable, &["tick", "--fast"])?;
                require(
                    cli(executable, &["show", unit])?["unit"]["session_id"]
                        == confirmed["session_id"],
                    "restart changed receipt session",
                )?;
                println!(
                    "receipt grace {runtime} {mode}: input=1 receipt=1 reply=1 unknown_publications={published} replay=0"
                );
            }
            let state: Value =
                serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
            require(
                paste_recovery::received(&directory)?.len() == 1
                    && state["paste_count"] == 1
                    && state["enter_count"] == 1,
                "receipt grace replayed input",
            )?;
            cli(executable, &["close", unit])?;
            fs::write(shim, original)?;
        }
    }
    require(failures.is_empty(), failures.join("; "))
}

fn row(executable: &Path, unit: &str, accepted: &Value) -> io::Result<Value> {
    cli(executable, &["queue", "ls", unit])?["messages"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == accepted["message_id"]))
        .cloned()
        .ok_or_else(|| io::Error::other("accepted row missing"))
}
