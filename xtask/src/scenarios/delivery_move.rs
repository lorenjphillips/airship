use super::*;

pub(super) fn run(
    root: &Path,
    executable: &Path,
    runtime: &str,
    name: &str,
    shim: &Path,
    unknown: bool,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let original = fs::read_to_string(shim)?;
    let original = if std::env::var("AIRSHIP_DELIVERY_CASE").as_deref() == Ok("move-receipt") {
        original.replace("_stub-tui ", "_stub-tui --resume-context ")
    } else {
        original
    };
    let drawing = std::env::var("AIRSHIP_DELIVERY_CASE").as_deref() == Ok("move-trust-drawing");
    let original = if drawing {
        original.replace("_stub-tui ", "_stub-tui --trust-draw-delay-ms=5000 ")
    } else {
        original
    };
    let case = std::env::var("AIRSHIP_DELIVERY_CASE").unwrap_or_default();
    let restart_trust = runtime == "codex"
        && !matches!(
            case.as_str(),
            "move-admission" | "move-trust-drawing" | "move-receipt"
        );
    let original = if restart_trust {
        original.replace("_stub-tui ", "_stub-tui --header-on-trust ")
    } else {
        original
    };
    let original = original.replacen("AIRSHIP_STUB_UNIT_DIR=", &format!("if [ \"$PWD\" != {} ]; then set -- --workspace-trust \"$@\"; fi\nAIRSHIP_STUB_UNIT_DIR=", quote(&root.join("first-workspace"))), 1);
    fs::write(
        shim,
        original.replace(
            "_stub-tui ",
            &format!(
                "_stub-tui --collapse-paste --paste-render-delay-ms=1500 {} ",
                if unknown {
                    "--receipt-case=mismatch"
                } else {
                    ""
                },
            ),
        ),
    )?;
    let before = cli(executable, &["show", name])?;
    let admission_race = std::env::var("AIRSHIP_DELIVERY_CASE").as_deref() == Ok("move-admission");
    if admission_race {
        let applied = root.join("move-admission-race-applied.json");
        if applied.exists() {
            fs::remove_file(applied)?;
        }
        fs::write(
            root.join("move-admission-race.json"),
            json!({"unit":before["unit"]["unit_id"]}).to_string(),
        )?;
    }
    if runtime == "codex" {
        let applied = root.join("move-trust-race-applied.json");
        if applied.exists() {
            fs::remove_file(applied)?;
        }
        fs::write(
            root.join("move-trust-race.json"),
            json!({"unit":before["unit"]["unit_id"]}).to_string(),
        )?;
    }
    let accepted = cli(
        executable,
        &[
            "move",
            name,
            "--to",
            "local",
            "--detach",
            "--note",
            "  continuation spacing  \n\tindented continuation\n@reply moved native reply\n",
        ],
    )?;
    let id = accepted["move_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("move identity missing"))?;
    if restart_trust {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let state: Value =
                serde_json::from_slice(&fs::read(root.join("first-message/stub-state.json"))?)?;
            if state["trust_header"] == true {
                break;
            }
            require(
                Instant::now() < deadline,
                "Move trust acceptance was not observed",
            )?;
            thread::sleep(Duration::from_millis(50));
        }
        drop(daemon.take());
        fs::write(root.join("first-message/trust-header-release"), b"1")?;
        restart_fixture_service(root, executable, daemon)?;
    }
    let (moved, concurrent) = std::thread::scope(|scope| {
        let first = scope.spawn(|| cli(executable, &["move", "resume", id]));
        let second = scope.spawn(|| cli(executable, &["move", "resume", id]));
        Ok::<_, io::Error>((
            first
                .join()
                .map_err(|_| io::Error::other("Move resume worker failed"))??,
            second
                .join()
                .map_err(|_| io::Error::other("Move resume worker failed"))??,
        ))
    })?;
    require(
        concurrent["outcome"] == "moved" && concurrent["move_id"] == moved["move_id"],
        "Concurrent Move resume did not share the terminal result",
    )?;
    require(
        moved["outcome"] == "moved" && moved["session_id"] == before["unit"]["session_id"],
        format!("Move did not finish on the same conversation: {moved}"),
    )?;
    if admission_race {
        let race: Value =
            serde_json::from_slice(&fs::read(root.join("move-admission-race-applied.json"))?)?;
        require(
            race["after"].as_u64() > race["before"].as_u64(),
            "admission race did not advance unit revision",
        )?;
    }
    let inspected = cli(executable, &["move", "show", id])?;
    require(
        inspected["src_record"]["state"] == "released"
            && inspected["dst_record"]["state"] == "committed",
        "Move did not reach terminal records",
    )?;
    let destination = &inspected["dst_record"];
    require(
        destination["report"]["workspace_created"] == true
            && destination["report"]["trust_prepared"] == true,
        "Move did not record import-owned destination trust",
    )?;
    let entries = destination["report"]["created"]
        .as_array()
        .ok_or_else(|| io::Error::other("Move creation journal missing"))?;
    require(
        entries
            .iter()
            .filter(|entry| entry["kind"] == "trust")
            .count()
            == 1,
        "Move trust creation count differs from adapter semantics",
    )?;
    if runtime == "codex" {
        let races: Vec<Value> =
            serde_json::from_slice(&fs::read(root.join("move-trust-race-applied.json"))?)?;
        require(
            races.len() == 2
                && races
                    .iter()
                    .all(|race| race["after"].as_u64() > race["before"].as_u64())
                && races[1]["unit_after"].as_u64() > races[1]["unit_before"].as_u64(),
            "trust races did not advance the captured observation and unit revisions",
        )?;
        let keys: Vec<Value> =
            fs::read_to_string(root.join("first-message/stub-trust-keys.jsonl"))?
                .lines()
                .map(serde_json::from_str)
                .collect::<Result<_, _>>()?;
        require(
            keys.len() == 1 && keys[0]["choice"] == 1,
            "Move trust did not send exactly one accept key",
        )?;
        require(
            !root
                .join("first-message/stub-trust-navigation.jsonl")
                .exists(),
            "Move trust navigated the dialog",
        )?;
        require(
            entries.iter().any(|entry| {
                entry["kind"] == "trust"
                    && entry["via"] == "runtime_dialog"
                    && entry["outcome"] == "confirmed"
            }),
            "Move trust receipt missing",
        )?;
    }
    let continuation = &inspected["dst_record"]["report"]["continuation"];
    require(
        continuation["status"] == if unknown { "unknown" } else { "delivered" },
        format!("Move continuation result missing: {continuation}"),
    )?;
    require(
        if unknown {
            continuation["reason"].is_string() && continuation["receipt"].is_null()
        } else {
            continuation["receipt"].is_string()
        },
        "Move invented a continuation receipt",
    )?;
    let directory = root.join("first-message");
    let received = paste_recovery::received(&directory)?;
    require(
        received.len() == 2
            && received[1]["text"].as_str().is_some_and(|text| {
                text.contains('\n')
                    && text.contains('\t')
                    && text.contains("Continue the previous task.")
            }),
        "Move continuation input was duplicated or flattened",
    )?;
    restart_fixture_service(root, executable, daemon)?;
    for _ in 0..2 {
        let resumed = cli(executable, &["move", "resume", id])?;
        require(
            resumed["outcome"] == "moved",
            "completed Move did not remain terminal",
        )?;
    }
    require(
        paste_recovery::received(&directory)? == received,
        "Move resume replayed continuation",
    )?;
    cli(
        executable,
        &["wait", name, "--until", "ready", "--timeout", "10"],
    )?;
    let shown = cli(executable, &["show", name])?;
    require(
        shown["unit"]["session_id"] == before["unit"]["session_id"]
            && shown["unit"]["launch_id"] != before["unit"]["launch_id"],
        "Move did not preserve the native conversation across launches",
    )?;
    if unknown {
        require(
            shown["unit"]["move_notes"].as_array().is_some_and(|notes| {
                notes.iter().any(|note| {
                    note.as_str()
                        .is_some_and(|note| note.contains("Move continuation"))
                })
            }),
            "Destination unit lost its visible continuation reason",
        )?;
    }
    let session = shown["unit"]["session_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("session missing"))?;
    let connection = rusqlite::Connection::open_with_flags(
        root.join("home/.airship/state/control.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(io::Error::other)?;
    let receipts: i64 = connection.query_row("SELECT count(*) FROM delivery_receipts WHERE session=?1 AND json_extract(payload,'$.attempt.move_step.key.move_id')=?2", [session, id], |row| row.get(0)).map_err(io::Error::other)?;
    require(
        receipts == i64::from(!unknown),
        "Move receipt count differs from its outcome",
    )?;
    let transcript = complete_transcript(executable, name)?;
    require(
        transcript["events"].as_array().is_some_and(|events| {
            events
                .iter()
                .any(|event| event["kind"] == "assistant" && event["text"] == "moved native reply")
        }),
        "Move reply is absent from public transcript",
    )?;
    let sent = cli(
        executable,
        &[
            "send",
            name,
            "--text",
            "@reply usable moved conversation",
            "--queue",
        ],
    )?;
    let delivered = wait(|| {
        let queue = cli(executable, &["queue", "ls", name])?;
        Ok(queue["messages"]
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row["id"] == sent["message_id"] && row["status"] == "delivered")
            })
            .cloned())
    })?;
    require(
        delivered["session_id"] == session && delivered["native_event_id"].is_string(),
        "destination send lacks an authentic native receipt",
    )?;
    wait(|| {
        let transcript = complete_transcript(executable, name)?;
        Ok(transcript["events"]
            .as_array()
            .is_some_and(|events| {
                events.iter().any(|event| {
                    event["kind"] == "user" && event["id"] == delivered["native_event_id"]
                }) && events.iter().any(|event| {
                    event["kind"] == "assistant" && event["text"] == "usable moved conversation"
                })
            })
            .then_some(()))
    })?;
    require(
        paste_recovery::received(&directory)?.len() == 3,
        "destination input was replayed",
    )?;
    let ordinary_receipts: i64 = connection.query_row("SELECT count(*) FROM delivery_native_receipts r JOIN delivery_attempts a ON a.id=r.attempt WHERE r.session=?1 AND json_extract(a.payload,'$.message')=?2 AND a.confirmed=1", [session, sent["message_id"].as_str().unwrap_or_default()], |row| row.get(0)).map_err(io::Error::other)?;
    require(ordinary_receipts == 1, "destination receipt count differs")?;
    println!(
        "Move continuation {runtime} unknown={unknown}: terminal source/destination, same native ID, 1 continuation, {receipts} continuation receipts, 2 concurrent resumes, service restart and 2 terminal resumes with 0 replay, usable destination and visible replies"
    );
    cli(executable, &["close", name])?;
    Ok(())
}
