use super::*;
use rusqlite::OptionalExtension;
use std::os::unix::process::CommandExt;

pub(super) fn transport(args: &[String]) -> io::Result<()> {
    require(args.len() >= 3, "invalid paste gate arguments")?;
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "paste gate containment guard missing",
    )?;
    let root = Path::new(&args[0]).canonicalize()?;
    let home =
        PathBuf::from(std::env::var_os("HOME").ok_or_else(|| io::Error::other("fixture home"))?)
            .canonicalize()?;
    require(
        home.parent() == Some(root.as_path())
            && root
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-")),
        "paste gate outside fixture",
    )?;
    let config = root.join("paste-gate.json");
    if config.is_file() {
        let mode: Value = serde_json::from_slice(&fs::read(&config)?)?;
        let command = if mode["mode"] == "after" {
            "load-buffer"
        } else {
            "set-option"
        };
        if args[2..].iter().any(|arg| arg == command) {
            let db = rusqlite::Connection::open_with_flags(
                home.join(".airship/state/control.sqlite3"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(io::Error::other)?;
            let payload: Option<String>=db.query_row("SELECT payload FROM delivery_attempts WHERE unit=?1 AND confirmed=0 ORDER BY rowid DESC LIMIT 1",[mode["unit"].as_str().ok_or_else(|| io::Error::other("gate unit"))?],|row|row.get(0)).optional().map_err(io::Error::other)?;
            if let Some(payload) = payload {
                let attempt: Value = serde_json::from_str(&payload)?;
                let expected = if mode["mode"] == "after" {
                    "paste_requested"
                } else {
                    "reserved"
                };
                if attempt["input_stage"] == expected || attempt["input_stage"].is_null() {
                    if fs::create_dir(root.join("paste-gate-owned")).is_ok() {
                        fs::write(
                            root.join("paste-gate-reached"),
                            serde_json::to_vec(&attempt)?,
                        )?;
                    }
                    let until = Instant::now() + Duration::from_secs(8);
                    while !root.join("paste-gate-release").exists() {
                        if root.join("paste-gate-abort").exists() {
                            fs::write(root.join("paste-gate-ended"), b"aborted")?;
                            return Err(io::Error::other("synthetic transport request aborted"));
                        }
                        require(Instant::now() < until, "synthetic paste gate deadline")?;
                        thread::sleep(Duration::from_millis(10));
                    }
                    fs::write(root.join("paste-gate-ended"), b"released")?;
                }
            }
        }
    }
    let mut command = Command::new(&args[1]);
    #[cfg(target_os = "macos")]
    command.arg("-N");
    Err(command.args(&args[2..]).exec())
}

pub(super) fn received(directory: &Path) -> io::Result<Vec<Value>> {
    match fs::read_to_string(directory.join("stub-received.jsonl")) {
        Ok(text) => text
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()
            .map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(error) => Err(error),
    }
}

fn busy(directory: &Path, value: bool) -> io::Result<()> {
    if value {
        fs::write(directory.join("prepaste-busy"), b"busy")?;
    } else {
        fs::remove_file(directory.join("prepaste-busy"))?;
    }
    wait(|| {
        Ok(fs::read(directory.join("stub-state.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(|state| state["prepaste_busy"] == value)
            .map(|_| ()))
    })
}

pub(super) fn joined(events: &[Value], id: &Value, text: &str, reply: &str) -> bool {
    let users: Vec<_> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| event["kind"] == "user" && event["id"] == *id && event["text"] == text)
        .map(|(index, _)| index)
        .collect();
    let replies: Vec<_> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| event["kind"] == "assistant" && event["text"] == reply)
        .map(|(index, _)| index)
        .collect();
    matches!((users.as_slice(),replies.as_slice()),([user],[reply]) if user<reply)
}

pub(super) fn run(
    root: &Path,
    executable: &Path,
    tmux: &Path,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let wrapper = root.join("bin/tmux");
    let saved_wrapper = fs::read(&wrapper)?;
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexec {} delivery-scenario --paste-gate {} {} \"$@\"\n",
            quote(&std::env::current_exe()?),
            quote(root),
            quote(tmux)
        ),
    )?;
    let selection = std::env::var("AIRSHIP_DELIVERY_CASE").unwrap_or_default();
    for runtime in ["claude", "codex"] {
        if selection.starts_with("paste-source-") && !selection.ends_with(runtime) {
            continue;
        }
        for mode in ["transient", "source", "before", "after"] {
            if selection.starts_with("paste-source-") && mode != "source" {
                continue;
            }
            for marker in [
                "paste-gate.json",
                "paste-gate-reached",
                "paste-gate-release",
                "paste-gate-abort",
                "paste-gate-ended",
            ] {
                let _ = fs::remove_file(root.join(marker));
            }
            let _ = fs::remove_dir(root.join("paste-gate-owned"));
            let name = format!("paste-{runtime}-{mode}");
            let directory = root.join(&name);
            let workspace = root.join(format!("{name}-workspace"));
            fs::create_dir_all(&workspace)?;
            let shim = root.join("bin").join(runtime);
            let saved = fs::read(&shim)?;
            let fake = executable
                .parent()
                .ok_or_else(|| io::Error::other("binary directory"))?
                .join("airship-fake-runtime");
            fs::write(
                &shim,
                format!(
                    "#!/bin/sh\ncase \"$1\" in auth|debug|status|models|--version|--help) exit 0;; login) [ \"$2\" = status ] && exit 0;; esac\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} --session-on-input --hooks-disabled \"$@\"\n",
                    quote(&directory),
                    quote(&fake)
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
            fs::write(
                root.join("paste-gate.json"),
                json!({"unit":unit,"mode":mode}).to_string(),
            )?;
            let text = format!("@reply original {runtime} {mode} reply");
            let attachment = workspace.join("retained.txt");
            let accepted = if mode == "transient" {
                busy(&directory, true)?;
                fs::write(&attachment, b"retained attachment bytes")?;
                cli(
                    executable,
                    &[
                        "send",
                        unit,
                        "--text",
                        "original body before edit",
                        "--attach",
                        attachment
                            .to_str()
                            .ok_or_else(|| io::Error::other("attachment"))?,
                        "--queue",
                    ],
                )?
            } else {
                cli(executable, &["send", unit, "--text", &text, "--queue"])?
            };
            let retained = if mode == "transient" {
                cli(
                    executable,
                    &[
                        "queue",
                        "edit",
                        unit,
                        accepted["message_id"]
                            .as_str()
                            .ok_or_else(|| io::Error::other("message"))?,
                        "--revision",
                        &accepted["revision"].to_string(),
                        "--text",
                        &text,
                    ],
                )?;
                let queue = cli(executable, &["queue", "ls", unit])?;
                busy(&directory, false)?;
                queue["messages"][0]["attachments"].clone()
            } else {
                json!([])
            };
            wait(|| Ok(root.join("paste-gate-reached").exists().then_some(())))?;
            let attempt: Value =
                serde_json::from_slice(&fs::read(root.join("paste-gate-reached"))?)?;
            require(
                attempt["message"] == accepted["message_id"],
                "gate paused another input",
            )?;
            require(
                received(&directory)?.is_empty()
                    && !directory.join("stub-paste.jsonl").exists()
                    && !directory.join("stub-enter.jsonl").exists(),
                "runtime input preceded paused transport gate",
            )?;
            if matches!(mode, "transient" | "source") {
                if mode == "transient" {
                    busy(&directory, true)?;
                } else {
                    fs::write(directory.join("prepaste-source"), b"partial")?;
                    wait(|| {
                        cli(executable, &["tick", "--fast"])?;
                        let db = rusqlite::Connection::open_with_flags(
                            root.join("home/.airship/state/control.sqlite3"),
                            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                        )
                        .map_err(io::Error::other)?;
                        let data: String = db
                            .query_row(
                                "SELECT data FROM runtime_observations WHERE unit=?1",
                                [unit],
                                |row| row.get(0),
                            )
                            .map_err(io::Error::other)?;
                        let data: Value = serde_json::from_str(&data)?;
                        Ok(
                            (data["source_present"] == true && data["complete"] == false)
                                .then_some(()),
                        )
                    })?;
                }
                fs::write(root.join("paste-gate-release"), b"release")?;
                wait(|| {
                    let queue = cli(executable, &["queue", "ls", unit])?;
                    Ok((queue["messages"][0]["id"] == accepted["message_id"]
                        && queue["messages"][0]["status"] == "pending"
                        && queue["messages"][0]["text"] == text
                        && queue["messages"][0]["attachments"] == retained
                        && queue["messages"][0]["error"]["details"]["input_outcome"]
                            == "not_attempted")
                        .then_some(queue)
                        .filter(|queue| {
                            mode != "source"
                                || queue["messages"][0]["error"]["message"]
                                    .as_str()
                                    .is_some_and(|reason| {
                                        reason.contains("source")
                                            && (reason.contains("incomplete")
                                                || reason.contains("reconciliation")
                                                || reason.contains("continuing"))
                                    })
                        })
                        .map(|_| ()))
                })?;
                require(
                    received(&directory)?.is_empty()
                        && !directory.join("stub-paste.jsonl").exists()
                        && !directory.join("stub-enter.jsonl").exists(),
                    "closed pre-paste gate changed runtime input",
                )?;
                restart_fixture_service(root, executable, daemon)?;
                let queue = cli(executable, &["queue", "ls", unit])?;
                require(
                    queue["messages"][0]["id"] == accepted["message_id"]
                        && queue["messages"][0]["operation"] == accepted["operation_id"]
                        && queue["messages"][0]["status"] == "pending"
                        && queue["messages"][0]["text"] == text
                        && queue["messages"][0]["attachments"] == retained,
                    "edited accepted input changed across no-effect restart",
                )?;
                if mode == "transient" {
                    busy(&directory, false)?;
                } else {
                    fs::remove_file(directory.join("prepaste-source"))?;
                }
            } else {
                drop(daemon.take());
                fs::write(root.join("paste-gate-abort"), b"abort")?;
                wait(|| Ok(root.join("paste-gate-ended").exists().then_some(())))?;
                restart_fixture_service(root, executable, daemon)?;
            }
            fs::remove_file(root.join("paste-gate.json"))?;
            if mode == "after" {
                for _ in 0..3 {
                    cli(executable, &["tick", "--fast"])?;
                }
                let queue = cli(executable, &["queue", "ls", unit])?;
                require(
                    queue["messages"][0]["id"] == accepted["message_id"]
                        && queue["messages"][0]["operation"] == accepted["operation_id"]
                        && queue["messages"][0]["status"] == "delivery_unknown"
                        && queue["messages"][0]["native_event_id"].is_null(),
                    "paste intent became retryable or falsely confirmed after restart",
                )?;
                require(
                    received(&directory)?.is_empty()
                        && !directory.join("stub-paste.jsonl").exists()
                        && !directory.join("stub-enter.jsonl").exists(),
                    "unknown paste intent was replayed",
                )?;
                cli(executable, &["close", unit])?;
                fs::write(shim, saved)?;
                println!(
                    "paste boundary {runtime} after: 0native inputs/paste/Enter/receipts, durable paste request remains unknown, same row/operation after service restart, 0replays"
                );
                continue;
            }
            let delivered = wait(|| {
                cli(executable, &["tick", "--fast"])?;
                let queue = cli(executable, &["queue", "ls", unit])?;
                Ok((queue["messages"][0]["status"] == "delivered").then_some(queue))
            })?;
            let row = &delivered["messages"][0];
            let db = rusqlite::Connection::open_with_flags(
                root.join("home/.airship/state/control.sqlite3"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(io::Error::other)?;
            let confirmed: String=db.query_row("SELECT payload FROM delivery_attempts WHERE unit=?1 AND confirmed=1 AND json_extract(payload,'$.message')=?2",rusqlite::params![unit,accepted["message_id"].as_str()],|row|row.get(0)).map_err(io::Error::other)?;
            let confirmed: Value = serde_json::from_str(&confirmed)?;
            let native_text = confirmed["text"]
                .as_str()
                .ok_or_else(|| io::Error::other("confirmed native text"))?;
            let expected_reply = native_text
                .strip_prefix("@reply ")
                .ok_or_else(|| io::Error::other("native reply directive"))?;
            if mode == "transient" {
                let descriptor = &confirmed["attachments"][0];
                require(
                    descriptor["name"] == retained[0]["name"]
                        && descriptor["sha256"] == retained[0]["sha256"]
                        && descriptor["size"] == retained[0]["size"]
                        && fs::read(
                            descriptor["host_path"]
                                .as_str()
                                .ok_or_else(|| io::Error::other("snapshot"))?,
                        )? == fs::read(&attachment)?,
                    "recovered attachment bytes or descriptor changed",
                )?;
            }
            let state: Value =
                serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
            let session = state["session_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("native session"))?;
            require(
                row["id"] == accepted["message_id"]
                    && row["operation"] == accepted["operation_id"]
                    && row["session_id"] == session
                    && row["native_event_id"].is_string(),
                "retry changed acceptance or fabricated native binding",
            )?;
            let transcript = complete_transcript(executable, unit)?;
            let events = transcript["events"]
                .as_array()
                .ok_or_else(|| io::Error::other("transcript"))?;
            require(
                joined(events, &row["native_event_id"], &text, expected_reply),
                "recovered input lacks authentic public user and reply",
            )?;
            require(
                received(&directory)?.len() == 1,
                "original input duplicated",
            )?;
            cli(executable, &["stop", unit])?;
            restart_fixture_service(root, executable, daemon)?;
            cli(executable, &["restart", unit])?;
            cli(
                executable,
                &["wait", unit, "--until", "ready", "--timeout", "20"],
            )?;
            let shown = cli(executable, &["show", unit])?;
            let argv: Vec<String> =
                serde_json::from_slice(&fs::read(directory.join("stub-argv.json"))?)?;
            require(
                shown["unit"]["session_id"] == session
                    && argv.windows(2).any(|pair| {
                        matches!(pair[0].as_str(), "resume" | "--resume") && pair[1] == session
                    }),
                "retry recovery resumed another native conversation",
            )?;
            let continued = format!("@reply continued {runtime} {mode} reply");
            cli(executable, &["send", unit, "--text", &continued, "--queue"])?;
            wait(|| {
                cli(executable, &["tick", "--fast"])?;
                let queue = cli(executable, &["queue", "ls", unit])?;
                Ok(queue["messages"]
                    .as_array()
                    .is_some_and(|rows| {
                        rows.len() == 2
                            && rows.iter().all(|row| {
                                row["status"] == "delivered"
                                    && row["native_event_id"].is_string()
                                    && row["session_id"] == session
                            })
                    })
                    .then_some(()))
            })?;
            let transcript = complete_transcript(executable, unit)?;
            let completed = cli(executable, &["queue", "ls", unit])?;
            require(
                transcript["events"].as_array().is_some_and(|events| {
                    joined(
                        events,
                        &completed["messages"][1]["native_event_id"],
                        &continued,
                        &format!("continued {runtime} {mode} reply"),
                    )
                }),
                "continued reply unavailable publicly",
            )?;
            let rows = received(&directory)?;
            require(
                rows.len() == 2
                    && rows[0]["text"] == native_text
                    && rows[1]["text"] == continued
                    && fs::read_to_string(directory.join("stub-paste.jsonl"))?
                        .lines()
                        .count()
                        == 2
                    && fs::read_to_string(directory.join("stub-enter.jsonl"))?
                        .lines()
                        .count()
                        == 2,
                "recovery changed bytes or duplicated native input",
            )?;
            cli(executable, &["close", unit])?;
            fs::write(shim, saved)?;
            println!(
                "paste boundary {runtime} {mode}: same accepted row/operation retries after proven no effect, 2native inputs/receipts/public replies including exact-session continuation, 2paste/Enter, 0duplicates"
            );
        }
    }
    fs::write(wrapper, saved_wrapper)?;
    Ok(())
}
